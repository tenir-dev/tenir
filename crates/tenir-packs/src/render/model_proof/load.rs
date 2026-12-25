// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a proof sends to a version: for each class of the model's calls, how
//! many requests over how long, at a load that rises stage by stage, and the
//! configuration of inference-perf that sends one class at one stage.
//!
//! # How the load is made
//!
//! The record says what a class promises and what its calls look like. It says
//! nothing of how many there are, so the load comes from the promise. An
//! answer that only just keeps it takes `ttft + (output - 1) * tpot`: the
//! *longest answer* below. At one request in each such time, a version that
//! keeps its promise has one request in flight on average. That is the lowest
//! stage, however long the answers are: the promise says nothing of how many
//! at once, and the version's GPUs were chosen for one request of the longest
//! length. Each stage after it doubles the load. For conversations, which are
//! mostly pauses, the lowest is the load of as few of them as have enough
//! requests, and of [`TALKS_IN_FLIGHT`] at most.
//!
//! - **How many requests make a stage worth judging.** A promise of 99% can be
//!   told from a broken one only where a request may fail: with 100 requests,
//!   one may. So a stage asks for `1 / (1 - goodput)` requests at least, and
//!   never for fewer than [`REQUESTS_LEAST`], as Tenir asks of a class before
//!   it judges an hour of its live calls. That least is Tenir's own, and not
//!   the promise's. A promise that needs more than [`REQUESTS_ENOUGH`] gets no
//!   more of them, and then no request may miss, which is stricter than what
//!   was promised and never looser.
//! - **How long a stage takes.** The time that those requests take at its
//!   load, and [`STAGE_SECONDS_LEAST`] and [`ANSWERS_LONG`] longest answers at
//!   least, so that its start and its end, when fewer requests are in flight,
//!   weigh little. It takes [`STAGE_SECONDS_MOST`] at most. Where the answers
//!   are so long that fewer requests fit, or the prompts so long that one
//!   process cannot hold more, the stage has those that fit
//!   ([`Stage::enough`]). It is judged on them by the same rule: of 36
//!   requests that are promised at 99%, none may miss.
//! - **When it ends.** After the first stage in which the class misses its
//!   promise, or after [`STAGES`], or before the stage that would need more
//!   than one load generator ([`RATE_MOST`], [`REQUESTS_MOST`], [`MEMORY`])
//!   or more time than one Job has ([`JOB_SECONDS_MOST`]). No
//!   stage above the lowest is cut short for it: one that ends before its
//!   requests pile up says that a version bears more than it does.
//! - **A class that promises nothing** has no longest answer of its own. It
//!   gets the loosest promise of the model's other classes, for its load and
//!   for nothing else, and one stage: it is measured, never judged. One that
//!   cannot be sent is left out ([`LeftOut`]) and stops nobody's proof.
//! - **All classes together** are sent at the lowest load of each, for the
//!   time of the longest of their lowest stages. One with short answers sends
//!   [`REQUESTS_MOST`] at most in that time, and so at a lower load. A model
//!   with one class has no such run: it would be the class's own again.
//!
//! The times double as the cost: a version's copies hold their GPUs for as
//! long as a proof runs ([`Plan::gpu_seconds`]).
//!
//! # How inference-perf is used
//!
//! - One process sends one class at one stage. Its stages of one run would
//!   send the same prompts again, which the server has in its cache by then.
//!   Every process has a seed of its own.
//! - A stage of the type `constant` sends its requests at random times of an
//!   even rate, whether or not earlier ones were answered. A slow server gets
//!   no fewer of them.
//! - A turn of a conversation is the exception: it waits for the answer
//!   before it, whose words it carries. So a slow server gets those requests
//!   later than they were due, and that wait is in the generator's own
//!   `schedule_delay` (`apis/user_session.py`: `get_context`, before
//!   `client/modelserver/openai_client.py` starts the request's clock). It is
//!   the version's delay and not the generator's.
//! - So what the generator itself is late by is counted from when a request
//!   was due or, for a turn that waited, from the end of the turn before it.
//!   For that it writes down when each request was due, sent and done
//!   (`per_request_lifecycle_metrics.json`, without its text).
//! - A conversation is the generator `shared_prefix` with
//!   `enable_multi_turn_chat`, and not `conversation_replay`, which opens
//!   every conversation in the same instant and has no time at which a turn is
//!   due. That would fail a version for a burst that no caller makes.
//! - Every other class is `shared_prefix` too, since it makes its prompts
//!   before the first is sent. `random` makes each one as it sends it, on the
//!   one thread that also reads the answers: 25 ms for 2,000 tokens and two
//!   seconds for 128,000, which would count as the version's.
//! - The completions API, since the lengths of its prompts are exact: no
//!   template adds to them. With `return_token_ids`, which vLLM takes there, a
//!   first token has its time when it has no text yet, as half a character
//!   has none.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tenir_record::Name;
use tenir_record::model::{ModelPhase, ModelVersion, PlacedModel};
use tenir_record::traffic::{
    Conversation, Promise, SLO_CLASSES_MAX, Shape, Slo, Tokens, Traffic, TrafficClass,
};

use super::super::model_door::{CLASS_HEADER, HOST};

/// The fewest requests that a stage is judged by.
pub const REQUESTS_LEAST: u64 = 100;
/// The most that a strict promise asks for.
pub const REQUESTS_ENOUGH: u64 = 1_000;
/// The most that one process sends.
pub const REQUESTS_MOST: u64 = 3_000;
/// The memory of the load generator's container, which the processes of a
/// stage share.
pub const MEMORY: u64 = 8 << 30;
/// How many classes it has the memory to send at once: as many as may have a
/// promise.
pub const CLASSES_MOST: usize = SLO_CLASSES_MAX;
/// The memory of one process before it sends anything.
const PROCESS_BYTES: u64 = 600_000_000;
/// What each token of a prompt and of an answer adds: a process keeps every
/// request and every piece of its answer, some of them several times, until it
/// has written its report.
///
/// These three were measured with v0.7.1 and the tokenizer of Qwen2.5, on
/// macOS and not in its image: 578 MB of its own for one process with its
/// worker, and beyond that 0.6 GB for 3,000 requests of 2,000 tokens with
/// answers of 100, 1 GB for 100 of 128,000, and 0.8 GB for 400 with answers of
/// 4,000. Conversations are reckoned by what each turn carries, and were not
/// measured.
const PROMPT_TOKEN_BYTES: u64 = 80;
const OUTPUT_TOKEN_BYTES: u64 = 500;
/// The most requests in a second that one process is asked for: with 50 of
/// them it was 2 ms late at most and used a sixth of a processor, measured
/// with v0.7.1 on a MacBook Pro of 2023, with prompts of 2,000 tokens and
/// answers of one. Longer ones were not measured at that rate: a process that does not
/// keep up is told by its delay.
pub const RATE_MOST: u64 = 50;
/// The shortest stage.
pub const STAGE_SECONDS_LEAST: u64 = 60;
/// How many longest answers a stage lasts.
pub const ANSWERS_LONG: u64 = 5;
/// The longest that a stage sends for. A class whose longest answer takes more
/// has no proof.
pub const STAGE_SECONDS_MOST: u64 = 3_600;
/// The most stages of a class: the last one is 128 times the first.
pub const STAGES: usize = 8;
/// The most requests of a conversation in flight at the lowest stage. The
/// turns of a conversation come one after the other, so its requests take the
/// more time the longer it is, and more conversations are open at once. Past
/// this, the time between two turns is longer than the class says.
pub const TALKS_IN_FLIGHT: u64 = 4;

/// What one process needs before its first request beside its prompts, and what
/// Tenir reckons with.
const START_SECONDS: u64 = 30;
/// The most it may need before it counts as stuck.
pub const START_SECONDS_MOST: u64 = 300;
/// How many tokens of prompts one processor makes in a second, each prompt at
/// its exact length: 60,000 to 88,000 for prompts of 2,000 to 128,000 tokens,
/// measured with v0.7.1 and the tokenizer of Qwen2.5 (151,643 words) on a
/// MacBook Pro of 2023. One of 32,000 words made twice as many. No processor of a
/// cluster was measured.
const MADE_A_SECOND: u64 = 60_000;
/// The fewest before it counts as stuck: a sixth of that.
const MADE_A_SECOND_LEAST: u64 = 10_000;
/// The longest that one Job runs, whatever its classes are.
pub const JOB_SECONDS_MOST: u64 = 12 * 3_600;
/// What a Job needs beside its stages: its images, and its last words.
const JOB_SECONDS_BESIDE: u64 = 600;

/// How long a request may take beyond its longest answer before it is given
/// up. It has missed its promise by then, and what is left to learn is by how
/// much.
const WAIT_LEAST: u64 = 10;
const WAIT_MOST: u64 = 600;

/// The fewest tokens of a prompt. The generator makes one of an exact length
/// from two tokens that all share and at least one of its own: a tokenizer
/// that begins every text with a token of its own has no text of one token.
const PROMPT_LEAST: u32 = 3;
const SHARED_LEAST: u32 = 2;
/// What the generator keeps free of a model's length in a conversation, as
/// `PROMPT_TOKEN_BUFFER` in `apis/user_session.py`. It drops what was said
/// first to keep it.
const KEPT_BACK: u32 = 200;

/// The percentiles that a report gives.
pub const PERCENTILES: [u8; 3] = [50, 90, 99];

const MICROS: u64 = 1_000_000;
/// One request in flight. The load is counted in millionths of it.
const ONE: u64 = 1_000_000;

/// What one Job of a proof sends. The keeper makes it from the record and
/// hands it to the Job, which sends it stage by stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Plan {
    /// What is proven ([`proven`]), and what runs it ([`Self::run_by`]).
    pub of: String,
    /// Which proof of the version it is, as in the name of its entry in the
    /// changelog.
    pub number: u32,
    /// The name by which the model is called.
    pub model: Name,
    /// The most tokens that the version reads and writes for one request.
    pub max_model_len: u32,
    /// The class that is sent alone, or none when all are sent together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alone: Option<Name>,
    /// What is sent, class by class. All have the same number of stages.
    pub classes: Vec<ClassPlan>,
}

/// What is sent of one class.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ClassPlan {
    pub name: Name,
    pub traffic: TrafficClass,
    pub stages: Vec<Stage>,
}

/// One class at one load.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Stage {
    /// How many requests are sent.
    pub requests: u64,
    /// The time they are sent over.
    pub seconds: u64,
    /// How many conversations take turns, for a class whose calls are some.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub talks: Option<u64>,
    /// How long one request may take before it is given up, in seconds.
    pub within: u64,
    /// How many requests are in flight on average while each takes the longest
    /// answer that keeps the promise, in hundredths. Nobody measures it, and a
    /// version that answers sooner has fewer.
    pub flight: u64,
    /// How many requests Tenir wants to judge the promise by, where fewer
    /// fit: as many as let one of them miss, [`REQUESTS_LEAST`] at least and
    /// [`REQUESTS_ENOUGH`] at most.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enough: Option<u64>,
    /// How many tokens of prompts are made before the first request.
    pub tokens: u64,
}

impl Stage {
    /// The requests in a second, such that inference-perf, which takes the
    /// whole part of `rate * seconds`, sends exactly [`Self::requests`].
    fn rate(&self) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        let (requests, seconds) = (self.requests as f64, self.seconds as f64);
        let mut rate = requests / seconds;
        while rate * seconds < requests {
            rate = rate.next_up();
        }
        rate
    }

    /// The longest from its first request to the end of its last. The turns of
    /// a conversation may be given up one after another.
    fn most_seconds(&self) -> u64 {
        let turns = self.talks.map_or(1, |talks| self.requests / talks.max(1));
        self.seconds + self.within * turns
    }
}

/// What a class is sent with, as far as its load goes.
struct Sending {
    /// The longest answer that keeps the promise, in microseconds.
    answer: u64,
    /// How many requests a stage asks for at least.
    enough: u64,
    talk: Option<Talk>,
    /// The tokens of a prompt, on average, and the bytes that a request takes
    /// of its process, also on average.
    prompt: u64,
    memory: u64,
}

/// A conversation: how many turns it has, and how long passes from one to the
/// next, the answer included, in microseconds.
struct Talk {
    turns: u64,
    turn: u64,
}

/// Why a proof cannot send the calls of a class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsendable {
    /// One sentence for a person.
    pub why: String,
    /// What makes it one that a proof can send, as in `give it an slo`.
    pub change: String,
}

impl From<Unsendable> for String {
    fn from(unsendable: Unsendable) -> Self {
        unsendable.why
    }
}

impl std::fmt::Display for Unsendable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.why, self.change)
    }
}

impl Sending {
    fn new(name: &Name, shape: &Shape, slo: &Slo) -> Result<Self, Unsendable> {
        let answer = longest_answer(shape.output, slo);
        let most = STAGE_SECONDS_MOST * MICROS;
        if answer > most {
            return Err(Unsendable {
                why: format!(
                    "an answer of the class {name} takes up to {} and keeps its promise, and a proof sends no class whose answers take more than an hour",
                    hours(answer / MICROS)
                ),
                change: format!("give {name} a shorter `output` or a shorter `tpot`"),
            });
        }
        let talk = match &shape.conversation {
            None => None,
            Some(Conversation { turns, gap }) => {
                let turns = u64::from(*turns);
                if answer.saturating_mul(turns) > most {
                    return Err(Unsendable {
                        why: format!(
                            "a conversation of the class {name} takes up to {} without a pause and keeps its promise, and a proof sends no conversation that takes more than an hour",
                            hours(answer.saturating_mul(turns) / MICROS)
                        ),
                        change: format!(
                            "give {name} fewer `turns`, a shorter `output` or a shorter `tpot`"
                        ),
                    });
                }
                if turns > REQUESTS_MOST {
                    return Err(Unsendable {
                        why: format!(
                            "a conversation of the class {name} has {turns} turns, and a proof sends none of more than {REQUESTS_MOST}"
                        ),
                        change: format!("give {name} fewer `turns`"),
                    });
                }
                let turn = answer.saturating_add(gap.seconds().saturating_mul(MICROS));
                // A whole conversation fits into a stage, with shorter pauses
                // where it has to.
                Some(Talk {
                    turns,
                    turn: turn.min(most / turns).max(answer),
                })
            }
        };
        let missed = 10_000 - u64::from(slo.goodput.hundredths());
        let enough = 10_000_u64
            .checked_div(missed)
            .map_or(REQUESTS_ENOUGH, |n| n + u64::from(10_000 % missed != 0))
            .clamp(REQUESTS_LEAST, REQUESTS_ENOUGH);

        let tokens = |t: &Tokens| u64::midpoint(t.shortest().into(), t.longest().into());
        let (prompt, output) = (tokens(&shape.prompt), u64::from(shape.output));
        // A later turn carries what was said before it.
        let added = shape
            .shared_prefix
            .map_or(1, |s| prompt.saturating_sub(s.into()));
        let before = talk.as_ref().map_or(0, |talk| talk.turns - 1);
        let whole = prompt + before * (output + added) / 2;
        Ok(Self {
            answer,
            enough,
            talk,
            prompt,
            memory: whole * PROMPT_TOKEN_BYTES + output * OUTPUT_TOKEN_BYTES,
        })
    }

    /// Whether one request, or one whole conversation, fits into the memory of
    /// a process that has `memory` bytes for them.
    fn fits(&self, name: &Name, memory: u64) -> Result<(), Unsendable> {
        let turns = self.talk.as_ref().map_or(1, |talk| talk.turns);
        let needed = self.memory.saturating_mul(turns);
        if needed <= memory {
            return Ok(());
        }
        let (what, less) = match self.talk {
            None => ("request", "a shorter `prompt` or `output`"),
            Some(_) => ("conversation", "fewer `turns` or a shorter `prompt`"),
        };
        Err(Unsendable {
            why: format!(
                "one {what} of the class {name} takes {} MB of the load generator's memory, and it has {} MB for the class",
                needed.div_ceil(1_000_000),
                memory / 1_000_000
            ),
            change: format!("give {name} {less}"),
        })
    }

    /// The most in flight that one process is asked for, in millionths.
    fn most(&self) -> u64 {
        RATE_MOST * self.answer * ONE / MICROS
    }

    /// How many are in flight at the lowest stage, in millionths.
    fn lowest(&self) -> u64 {
        // As many conversations as have enough turns, each at its own pace.
        let flight = self.talk.as_ref().map_or(ONE, |talk| {
            let talks = self.enough.div_ceil(talk.turns);
            (talks * self.answer * ONE)
                .div_ceil(talk.turn)
                .min(TALKS_IN_FLIGHT * ONE)
        });
        flight.min(self.most()).max(1)
    }

    /// The stage that has `flight` in flight, in millionths, for `seconds` at
    /// least, in a process that has `memory` bytes for its requests. Beside
    /// it, whether it has: it has fewer in flight where one process cannot
    /// send enough for that time.
    fn stage(&self, flight: u64, seconds: u64, memory: u64) -> (Stage, bool) {
        let answer = u128::from(self.answer) * u128::from(ONE);
        let in_time = |micros: u64| u128::from(flight) * u128::from(micros);
        let whole = |n: u128| u64::try_from(n).unwrap_or(u64::MAX);
        let turns = self.talk.as_ref().map_or(1, |talk| talk.turns);

        // A conversation has its pauses, so all of its turns take their time.
        let talking = self.talk.as_ref().map_or(0, |t| t.turns * t.turn);
        let least = STAGE_SECONDS_LEAST
            .max((ANSWERS_LONG * self.answer).max(talking).div_ceil(MICROS))
            .min(STAGE_SECONDS_MOST)
            .max(seconds);
        let asked = whole(in_time(least * MICROS) / answer).max(self.enough);
        let most = whole(in_time(STAGE_SECONDS_MOST * MICROS) / answer)
            .min(REQUESTS_MOST)
            .min(memory / self.memory);
        let talks = asked.div_ceil(turns).min((most / turns).max(1));
        let requests = talks * turns;
        let taken = whole((u128::from(requests) * answer).div_ceil(in_time(MICROS)));
        // The last of the few that fit may end well before the hour does.
        let seconds = if requests < self.enough {
            taken.max(STAGE_SECONDS_LEAST).max(seconds)
        } else {
            taken.max(least)
        };

        let flown = u128::from(requests) * u128::from(self.answer) * 100;
        let within = self.answer.div_ceil(MICROS);
        let stage = Stage {
            requests,
            seconds,
            talks: self.talk.as_ref().map(|_| talks),
            within: within + within.clamp(WAIT_LEAST, WAIT_MOST),
            flight: whole(flown.div_ceil(u128::from(seconds) * u128::from(MICROS))),
            enough: (requests < self.enough).then_some(self.enough),
            tokens: talks * self.prompt,
        };
        (stage, taken >= least)
    }
}

/// The memory that each of so many processes has for its requests, in bytes.
fn room(processes: usize) -> u64 {
    let processes = u64::try_from(processes).unwrap_or(u64::MAX).max(1);
    (MEMORY / processes).saturating_sub(PROCESS_BYTES)
}

/// The time of an answer of `output` tokens that only just keeps the promise,
/// in microseconds.
fn longest_answer(output: u32, slo: &Slo) -> u64 {
    let after = u64::from(output.saturating_sub(1)).saturating_mul(slo.tpot.micros());
    slo.ttft.micros().saturating_add(after).max(1)
}

fn hours(seconds: u64) -> String {
    format!("{}h {}m", seconds / 3_600, seconds % 3_600 / 60)
}

/// The classes that the record places for the model, in their order, each
/// with the shape that its accepted file gives it.
fn placed(model: &PlacedModel, traffic: &Traffic) -> Result<Vec<(Name, TrafficClass)>, String> {
    let of = |name: &Name| {
        traffic
            .get(name.as_str())
            .ok_or_else(|| format!("the accepted file has no class {name}, and the model has"))
    };
    let mut classes = Vec::new();
    for class in &model.classes {
        let accepted = of(&class.name)?;
        if accepted.promise != class.promise {
            return Err(format!(
                "the accepted file promises something else for the class {} than the model's entry",
                class.name
            ));
        }
        classes.push((class.name.clone(), accepted.clone()));
    }
    Ok(classes)
}

/// The promise by which a class is sent: its own, or for one without any, the
/// loosest of each time that another class of the model has.
fn paced(class: &TrafficClass, classes: &[(Name, TrafficClass)]) -> Result<Slo, Unsendable> {
    if let Promise::Slo(slo) = &class.promise {
        return Ok(slo.clone());
    }
    let mut promised = classes.iter().filter_map(|(_, c)| c.promise.slo());
    let first = promised.next().ok_or_else(|| Unsendable {
        why: "no class of the model promises anything, so a proof has nothing to judge".to_owned(),
        change: "give one an `slo`".to_owned(),
    })?;
    Ok(promised.fold(first.clone(), |loosest, slo| Slo {
        ttft: std::cmp::max_by_key(loosest.ttft, slo.ttft.clone(), |t| t.micros()),
        tpot: std::cmp::max_by_key(loosest.tpot, slo.tpot.clone(), |t| t.micros()),
        goodput: std::cmp::min_by_key(loosest.goodput, slo.goodput.clone(), |g| g.hundredths()),
    }))
}

/// What a proof is of: every setting of the version and how many copies of it
/// run, and the model's classes, each with what it promises and what its
/// calls look like. The Job carries it, and a result counts only while the
/// record still says the same. The version's id would not do: it is 32 bits
/// long, and leaves out the classes.
pub fn proven(
    model: &PlacedModel,
    version: &ModelVersion,
    traffic: &Traffic,
) -> Result<String, String> {
    // What the version is, and not how far it has come. The classes that it is
    // held to are below.
    let settings = ModelVersion {
        classes: None,
        weight: 0,
        phase: ModelPhase::Proving,
        ..version.clone()
    };
    let classes = placed(model, traffic)?;
    let what = json!({
        "team": model.team,
        "model": model.name,
        "servedName": model.served_name,
        "version": settings,
        "classes": classes,
    });
    Ok(sha256(what.to_string().as_bytes()))
}

/// What a Job of [`proven`] proves that a version of the digest `runs_on` runs.
pub fn run_by(proven: &str, runs_on: &str) -> String {
    sha256(format!("{proven}\n{runs_on}").as_bytes())
}

/// Why no proof of a model with `traffic` can ever send its calls, whatever
/// GPU it has: a class that promises something and that the load generator
/// cannot send. Nothing for a model that can be proven.
pub fn unprovable(traffic: &Traffic) -> Option<Unsendable> {
    let classes = traffic
        .iter()
        .map(|(name, class)| (name.clone(), class.clone()));
    sendable(&classes.collect::<Vec<_>>()).err()
}

fn sendable(classes: &[(Name, TrafficClass)]) -> Result<(), Unsendable> {
    let without = left_out_of(classes)?;
    let sent = |name: &Name| without.iter().all(|left| left.class != *name);
    let sent: Vec<_> = classes.iter().filter(|(name, _)| sent(name)).collect();
    for (name, class) in &sent {
        // Beside the others it has the least memory.
        Sending::new(name, &class.shape, &paced(class, classes)?)?.fits(name, room(sent.len()))?;
    }
    Ok(())
}

/// The digest of `bytes`, as an image's is written.
pub fn sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("sha256:{hex}")
}

impl Plan {
    fn new(
        model: &PlacedModel,
        version: &ModelVersion,
        traffic: &Traffic,
        number: u32,
    ) -> Result<Self, String> {
        Ok(Self {
            of: proven(model, version, traffic)?,
            number,
            model: model.served_name.clone(),
            max_model_len: version.max_model_len,
            alone: None,
            classes: Vec::new(),
        })
    }

    /// The same, on what the cluster has of the version, by the digest
    /// [`runs_on`](super::super::model::runs_on). A result counts only while
    /// both are what they were, so none is taken for what other images, or a
    /// server with other CPU and memory, would have done.
    #[must_use]
    pub fn run_by(self, runs_on: &str) -> Self {
        Self {
            of: run_by(&self.of, runs_on),
            ..self
        }
    }

    /// What proves one class of a version: its stages, from the lowest.
    pub fn alone(
        model: &PlacedModel,
        version: &ModelVersion,
        traffic: &Traffic,
        class: &Name,
        number: u32,
    ) -> Result<Self, String> {
        let classes = placed(model, traffic)?;
        let (name, sent) = classes
            .iter()
            .find(|(name, _)| name == class)
            .ok_or_else(|| format!("the model has no class {class}"))?;
        let sending = Sending::new(name, &sent.shape, &paced(sent, &classes)?)?;
        sending.fits(name, room(1))?;
        let mut stages: Vec<Stage> = Vec::new();
        let mut flight = sending.lowest();
        let mut seconds = JOB_SECONDS_BESIDE;
        while stages.is_empty() || (stages.len() < STAGES && flight <= sending.most()) {
            let (stage, whole) = sending.stage(flight, 0, room(1));
            seconds += most_seconds(&[&stage]);
            if !stages.is_empty() && (seconds > JOB_SECONDS_MOST || !whole) {
                break;
            }
            stages.push(stage);
            if sent.promise.slo().is_none() {
                break;
            }
            flight *= 2;
        }
        Ok(Self {
            alone: Some(name.clone()),
            classes: vec![ClassPlan {
                name: name.clone(),
                traffic: sent.clone(),
                stages,
            }],
            ..Self::new(model, version, traffic, number)?
        })
    }

    /// What proves all classes of a version together. None for a model with
    /// one class. A class that promises nothing and cannot be sent is left
    /// out ([`left_out`]).
    pub fn together(
        model: &PlacedModel,
        version: &ModelVersion,
        traffic: &Traffic,
        number: u32,
    ) -> Result<Option<Self>, String> {
        let mut classes = placed(model, traffic)?;
        if classes.len() < 2 {
            return Ok(None);
        }
        let without = left_out(model, traffic)?;
        let mut sendings = Vec::new();
        for (name, class) in &classes {
            if without.iter().all(|left| left.class != *name) {
                sendings.push(Sending::new(name, &class.shape, &paced(class, &classes)?)?);
            }
        }
        classes.retain(|(name, _)| without.iter().all(|left| left.class != *name));
        let memory = room(sendings.len());
        for ((name, _), sending) in classes.iter().zip(&sendings) {
            sending.fits(name, memory)?;
        }
        let lowest = |s: &Sending| s.stage(s.lowest(), 0, memory).0.seconds;
        let seconds = sendings.iter().map(lowest).max().unwrap_or(0);
        let classes = classes
            .into_iter()
            .zip(&sendings)
            .map(|((name, traffic), sending)| ClassPlan {
                name,
                traffic,
                stages: vec![sending.stage(sending.lowest(), seconds, memory).0],
            })
            .collect();
        Ok(Some(Self {
            classes,
            ..Self::new(model, version, traffic, number)?
        }))
    }

    /// Every Job of a version's proof, in the order they run: each class
    /// alone, then all together. The classes of [`left_out`] have none.
    pub fn all(
        model: &PlacedModel,
        version: &ModelVersion,
        traffic: &Traffic,
        number: u32,
    ) -> Result<Vec<Self>, String> {
        let without = left_out(model, traffic)?;
        let mut plans = Vec::new();
        for class in &model.classes {
            if without.iter().any(|left| left.class == class.name) {
                continue;
            }
            plans.push(Self::alone(model, version, traffic, &class.name, number)?);
        }
        plans.extend(Self::together(model, version, traffic, number)?);
        Ok(plans)
    }

    /// How many stages it has.
    pub fn stages(&self) -> usize {
        self.classes
            .iter()
            .map(|c| c.stages.len())
            .min()
            .unwrap_or(0)
    }

    /// The classes at one stage.
    pub fn at(&self, stage: usize) -> impl Iterator<Item = (&ClassPlan, &Stage)> {
        self.classes
            .iter()
            .filter_map(move |class| Some((class, class.stages.get(stage)?)))
    }

    /// How long it takes when every stage runs, in seconds.
    pub fn seconds(&self) -> u64 {
        let taken = |(class, stage): (&ClassPlan, &Stage)| {
            // Its last requests are answered after they were all sent.
            let answer = class.traffic.promise.slo().map_or(stage.within / 2, |slo| {
                longest_answer(class.traffic.shape.output, slo).div_ceil(MICROS)
            });
            stage.seconds + answer
        };
        let stage = |n: usize| {
            let tokens: u64 = self.at(n).map(|(_, s)| s.tokens).sum();
            START_SECONDS + tokens / MADE_A_SECOND + self.at(n).map(taken).max().unwrap_or(0)
        };
        (0..self.stages()).map(stage).sum()
    }

    /// The longest that the processes of a stage may take before they send, in
    /// seconds: they start, and make their prompts beside each other on one
    /// processor. One that is not ready by then is ended, and the others begin.
    pub fn ready_within(&self, stage: usize) -> u64 {
        ready_within(self.at(stage).map(|(_, stage)| stage))
    }

    /// The longest that a stage may take, in seconds: from the start of its
    /// processes, which make their prompts first, to the end of the last.
    pub fn stage_most_seconds(&self, stage: usize) -> u64 {
        let stages: Vec<&Stage> = self.at(stage).map(|(_, stage)| stage).collect();
        most_seconds(&stages)
    }

    /// The longest that its Job may take, in seconds.
    pub fn most_seconds(&self) -> u64 {
        let stages = (0..self.stages()).map(|n| self.stage_most_seconds(n));
        let all = JOB_SECONDS_BESIDE + stages.sum::<u64>();
        all.min(JOB_SECONDS_MOST)
    }

    /// The seconds of GPU time it costs when every stage runs.
    pub fn gpu_seconds(&self, version: &ModelVersion) -> u64 {
        gpu_seconds(version, self.seconds())
    }

    /// The seed of one class at one stage. No other process sends the same
    /// prompts to this version, so none finds them in a cache: not in another
    /// Job, not in another proof, and not in a pod that replaces this one.
    fn seed(&self, class: &Name, stage: usize, start: &str) -> u32 {
        let run = self.alone.as_ref().map_or("together", |_| "alone");
        let digest = Sha256::digest(format!("{start}\n{run}\n{class}\n{stage}"));
        u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]])
    }
}

fn ready_within<'a>(stages: impl Iterator<Item = &'a Stage>) -> u64 {
    START_SECONDS_MOST + stages.map(|stage| stage.tokens).sum::<u64>() / MADE_A_SECOND_LEAST
}

/// The longest that these stages take when they are sent at once: none sends
/// before all are ready.
fn most_seconds(stages: &[&Stage]) -> u64 {
    let sent = stages.iter().map(|stage| stage.most_seconds()).max();
    ready_within(stages.iter().copied()) + sent.unwrap_or(0)
}

/// A class that a proof does not send, and why. It promises nothing: one that
/// does and cannot be sent stops the proof.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOut {
    pub class: Name,
    /// One sentence for a person.
    pub why: String,
}

/// The classes that promise nothing and that a proof does not send.
pub fn left_out(model: &PlacedModel, traffic: &Traffic) -> Result<Vec<LeftOut>, String> {
    Ok(left_out_of(&placed(model, traffic)?)?)
}

fn left_out_of(classes: &[(Name, TrafficClass)]) -> Result<Vec<LeftOut>, Unsendable> {
    let promised = |class: &TrafficClass| class.promise.slo().is_some();
    let mut free = CLASSES_MOST.saturating_sub(classes.iter().filter(|(_, c)| promised(c)).count());
    // What each has when as many as possible are sent at once.
    let memory = room(classes.len().min(CLASSES_MOST));
    let mut left = Vec::new();
    for (name, class) in classes.iter().filter(|(_, c)| !promised(c)) {
        let sending = Sending::new(name, &class.shape, &paced(class, classes)?);
        let why = match sending.and_then(|sending| sending.fits(name, memory)) {
            Err(unsendable) => unsendable.why,
            Ok(()) if free == 0 => {
                format!("one load generator has room for {CLASSES_MOST} classes at the same time")
            }
            Ok(()) => {
                free -= 1;
                continue;
            }
        };
        left.push(LeftOut {
            class: name.clone(),
            why,
        });
    }
    Ok(left)
}

/// The seconds of GPU time that a version's copies take in `seconds`.
pub fn gpu_seconds(version: &ModelVersion, seconds: u64) -> u64 {
    let gpus = u64::from(version.gpu.count) * u64::from(version.replicas);
    gpus.saturating_mul(seconds)
}

/// Where a process finds what is not in the plan.
pub struct Here<'a> {
    /// The path of the version at the door, without `/v1`.
    pub path: &'a str,
    /// The token that the door takes.
    pub token: &'a str,
    /// The folder with the model's tokenizer.
    pub tokenizer: &'a str,
    /// The folder that the report goes to.
    pub reports: &'a str,
    /// Text that no other start of a proof has: its prompts come from it.
    pub start: &'a str,
}

/// The configuration of inference-perf v0.7.1 that sends one class at one
/// stage. Its keys are those of `inference_perf/config`, which refuses any
/// other. None for a class or a stage that the plan does not have.
pub fn configuration(plan: &Plan, class: &str, stage: usize, here: &Here<'_>) -> Option<Value> {
    let (sent, load) = plan.at(stage).find(|(c, _)| c.name.as_str() == class)?;
    let shape = &sent.traffic.shape;
    let seed = plan.seed(&sent.name, stage, here.start);
    let mut constraints = json!({});
    if let Some(slo) = sent.traffic.promise.slo() {
        constraints["ttft"] = seconds(slo.ttft.micros());
        // An answer of one token has no time between two, and would count as
        // a miss.
        if shape.output > 1 {
            constraints["tpot"] = seconds(slo.tpot.micros());
        }
    }
    Some(json!({
        "api": {
            "type": "completion",
            "streaming": true,
            "headers": { CLASS_HEADER: sent.name },
            // Each token of an answer has its time, and not each piece of its
            // text. A server that does not know this leaves it out.
            "return_token_ids": true,
        },
        "server": {
            "type": "vllm",
            "model_name": plan.model,
            "base_url": format!("https://{HOST}{}", here.path),
            // An answer has the length that its shape says.
            "ignore_eos": true,
            "api_key": here.token,
            // The door has no list of models that says whether one is ready.
            "wait_for": "none",
        },
        "tokenizer": {
            "pretrained_model_name_or_path": here.tokenizer,
            "trust_remote_code": false,
        },
        "data": data(plan, shape, load, seed),
        "load": {
            "type": "constant",
            "interval": 0,
            "stages": [{ "rate": load.rate(), "duration": load.seconds }],
            "num_workers": 1,
            // By default no more than 100 are in flight, and the others wait
            // without a word.
            "worker_max_concurrency": load.requests,
            "worker_max_tcp_connections": load.requests,
            "request_timeout": load.within,
            "request_retries": 0,
            "stage_teardown_grace_seconds": load.within,
            "base_seed": seed,
        },
        "report": {
            "request_lifecycle": {
                "summary": false,
                "per_stage": true,
                // When each request was due, sent and done, and nothing else
                // of it.
                "per_request": true,
                "per_request_fields": {
                    "request": false,
                    "response": false,
                    "info": false,
                    "response_chunks": false,
                    "computed_metrics": false,
                },
                "per_adapter": false,
                "percentiles": PERCENTILES,
                // The server's count of an answer's tokens, not one made by
                // reading its text again.
                "use_server_output_tokens": true,
                "max_error_messages": 1,
            },
            "session_lifecycle": { "summary": false, "per_stage": false, "per_session": false },
            "prometheus": null,
            "goodput": { "constraints": constraints },
        },
        "storage": { "local_storage": { "path": here.reports } },
    }))
}

/// What the prompts are made of, by the shape of the class. All are made
/// before the first is sent, and each has exactly the length it is told, as
/// the model's own tokenizer counts it.
fn data(plan: &Plan, shape: &Shape, load: &Stage, seed: u32) -> Value {
    // What all prompts begin with.
    let shared = shape.shared_prefix.unwrap_or(0).max(SHARED_LEAST);
    let mut prefix = json!({
        "num_groups": 1,
        "num_prompts_per_group": load.talks.unwrap_or(load.requests),
        "system_prompt_len": shared,
        "question_len": lengths(&shape.prompt, shared),
        "output_len": shape.output,
        "seed": seed,
    });
    if let Some(talks) = load.talks {
        prefix["enable_multi_turn_chat"] = json!(true);
        prefix["max_model_len"] = json!(plan.max_model_len.saturating_add(KEPT_BACK));
        // Each turn adds as much of its own as the first. Where the
        // conversations share nothing, each begins with a prompt of its own,
        // and a later turn adds one token, the fewest there are, to what was
        // said before.
        if shape.shared_prefix.is_none() {
            prefix["num_groups"] = json!(talks);
            prefix["num_prompts_per_group"] = json!(1);
            prefix["system_prompt_len"] = lengths(&shape.prompt, 1);
            prefix["question_len"] = json!(1);
        }
    }
    json!({ "type": "shared_prefix", "shared_prefix": prefix })
}

/// A number of tokens with `less` taken off, as a distribution: every length
/// of a range is as likely as any other. A prompt has [`PROMPT_LEAST`] tokens
/// and one more than what all share, or more.
fn lengths(tokens: &Tokens, less: u32) -> Value {
    let own = |n: u32| n.max(PROMPT_LEAST).saturating_sub(less).max(1);
    let (min, max) = (own(tokens.shortest()), own(tokens.longest()));
    let kind = if min == max { "fixed" } else { "uniform" };
    json!({ "type": kind, "min": min, "max": max, "mean": f64::midpoint(min.into(), max.into()) })
}

/// A time in seconds, as inference-perf takes it.
fn seconds(micros: u64) -> Value {
    #[allow(clippy::cast_precision_loss)]
    let seconds = micros as f64 / 1_000_000.0;
    json!(seconds)
}

/// Whether a time that inference-perf measured is read as a number of
/// microseconds, for the reader of its report.
pub fn micros(seconds: f64) -> Option<u64> {
    let micros = (seconds * 1_000_000.0).round();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (micros.is_finite() && (0.0..9.0e15).contains(&micros)).then_some(micros as u64)
}
