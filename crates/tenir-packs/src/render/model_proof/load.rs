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
//! stage, and each stage after it doubles the load. For conversations, which
//! are mostly pauses, it is the load of as few of them as have enough requests.
//!
//! - **How many requests make a stage worth judging.** A promise of 99% can be
//!   told from a broken one only where a request may fail: with 100 requests,
//!   one may. So a stage has `1 / (1 - goodput)` requests at least, and never
//!   fewer than [`REQUESTS_LEAST`], as Tenir asks of a class before it judges
//!   an hour of its live calls. Beyond [`REQUESTS_ENOUGH`] a stricter promise
//!   asks for no more of them, and then no request may miss, which is stricter
//!   than what was promised and never looser.
//! - **How long a stage takes.** The time that those requests take at its
//!   load, and [`STAGE_SECONDS_LEAST`] and [`ANSWERS_LONG`] longest answers at
//!   least, so that its start and its end, when fewer requests are in flight,
//!   weigh little. The lowest stage holds the version's GPUs the longest, so
//!   it takes [`LOWEST_SECONDS`] at most: a class with long answers starts at
//!   the load that has its requests answered within that time, which is a few
//!   in flight and not one.
//! - **When it ends.** After the first stage in which the class misses its
//!   promise, or after [`STAGES`], or before the stage that would need more
//!   than one load generator ([`RATE_MOST`], [`REQUESTS_MOST`]) or more time
//!   than one Job has ([`JOB_SECONDS_MOST`]). No stage is cut short for it: one
//!   that ends before its requests pile up says that a version bears more than
//!   it does.
//! - **A class that promises nothing** has no longest answer of its own. It
//!   gets the loosest promise of the model's other classes, for its load and
//!   for nothing else, and one stage: it is measured, never judged.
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
//! - A stage of the type `constant` sends exactly its requests, at random
//!   times of an even rate, whether or not earlier ones were answered. A slow
//!   server gets no fewer of them.
//! - A conversation is the generator `shared_prefix` with
//!   `enable_multi_turn_chat`, and not `conversation_replay`, which opens
//!   every conversation in the same instant and sends the next request only
//!   after an answer. The first would fail a version for a burst that no
//!   caller makes, and the second would spare a slow one.
//! - The completions API, since the lengths of its prompts are exact: no
//!   template adds to them.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tenir_record::Name;
use tenir_record::model::{ModelPhase, ModelVersion, PlacedModel};
use tenir_record::traffic::{Conversation, Promise, Shape, Slo, Tokens, Traffic, TrafficClass};

use super::super::model_door::{CLASS_HEADER, HOST};

/// The fewest requests that a stage is judged by.
pub const REQUESTS_LEAST: u64 = 100;
/// The most that a strict promise asks for.
pub const REQUESTS_ENOUGH: u64 = 1_000;
/// The most that one process sends. It keeps every answer until it writes its
/// report: about 100 KB for each, measured with prompts of 2,000 tokens.
pub const REQUESTS_MOST: u64 = 3_000;
/// The most requests in a second that one process is asked for: with 50 of
/// them it was 2 ms late at most and used a sixth of a processor, measured
/// with prompts of 2,000 tokens and answers of one.
pub const RATE_MOST: u64 = 50;
/// The shortest stage.
pub const STAGE_SECONDS_LEAST: u64 = 60;
/// How many longest answers a stage lasts.
pub const ANSWERS_LONG: u64 = 5;
/// The longest that the lowest stage takes, where the answers allow it.
pub const LOWEST_SECONDS: u64 = 1_800;
/// The longest that any stage sends for. A class whose longest answer takes
/// more has no proof.
pub const STAGE_SECONDS_MOST: u64 = 3_600;
/// The most stages of a class: the last one is 128 times the first.
pub const STAGES: usize = 8;
/// The most requests of a conversation in flight at the lowest stage. The
/// turns of a conversation come one after the other, so its requests take the
/// more time the longer it is, and more conversations are open at once. Past
/// this, the time between two turns is longer than the class says.
pub const TALKS_IN_FLIGHT: u64 = 4;

/// What one process needs before its first request, and what Tenir reckons
/// with: it reads the tokenizer and writes the prompts of its stage.
const START_SECONDS: u64 = 30;
/// The most it may need before it counts as stuck.
pub const START_SECONDS_MOST: u64 = 300;
/// The longest that one Job runs, whatever its classes are.
pub const JOB_SECONDS_MOST: u64 = 12 * 3_600;
/// What a Job needs beside its stages: its images, and its last words.
const JOB_SECONDS_BESIDE: u64 = 600;

/// How long a request may take beyond its longest answer before it is given
/// up. It has missed its promise by then, and what is left to learn is by how
/// much.
const WAIT_LEAST: u64 = 10;
const WAIT_MOST: u64 = 600;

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
    /// What is proven ([`proven`]).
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

    /// The longest that the stage may take, from the start of its process.
    pub fn most_seconds(&self) -> u64 {
        START_SECONDS_MOST + self.seconds + self.within
    }
}

/// What a class is sent with, as far as its load goes.
struct Sending {
    /// The longest answer that keeps the promise, in microseconds.
    answer: u64,
    /// How many requests a stage has at least.
    enough: u64,
    talk: Option<Talk>,
}

/// A conversation: how many turns it has, and how long passes from one to the
/// next, the answer included, in microseconds.
struct Talk {
    turns: u64,
    turn: u64,
}

impl Sending {
    fn new(name: &Name, shape: &Shape, slo: &Slo) -> Result<Self, String> {
        let answer = longest_answer(shape.output, slo);
        let most = STAGE_SECONDS_MOST * MICROS;
        if answer > most {
            return Err(format!(
                "an answer of the class {name} takes up to {} and keeps its promise, and a proof sends no class whose answers take more than an hour",
                hours(answer / MICROS)
            ));
        }
        let talk = match &shape.conversation {
            None => None,
            Some(Conversation { turns, gap }) => {
                let turns = u64::from(*turns);
                if answer.saturating_mul(turns) > most {
                    return Err(format!(
                        "a conversation of the class {name} takes up to {} without a pause and keeps its promise, and a proof sends no conversation that takes more than an hour",
                        hours(answer.saturating_mul(turns) / MICROS)
                    ));
                }
                let turn = answer.saturating_add(gap.seconds().saturating_mul(MICROS));
                // A whole conversation fits into the lowest stage, with
                // shorter pauses where it has to.
                let turn = turn.min(LOWEST_SECONDS * MICROS / turns).max(answer);
                Some(Talk { turns, turn })
            }
        };
        let missed = 10_000 - u64::from(slo.goodput.hundredths());
        let enough = 10_000_u64
            .checked_div(missed)
            .map_or(REQUESTS_ENOUGH, |n| n + u64::from(10_000 % missed != 0))
            .clamp(REQUESTS_LEAST, REQUESTS_ENOUGH);
        Ok(Self {
            answer,
            enough,
            talk,
        })
    }

    /// The most in flight that one process is asked for, in millionths.
    fn most(&self) -> u64 {
        RATE_MOST * self.answer * ONE / MICROS
    }

    /// How many are in flight at the lowest stage, in millionths.
    fn lowest(&self) -> u64 {
        // The requests answered within the time of a lowest stage.
        let in_time = (self.enough * self.answer * ONE).div_ceil(LOWEST_SECONDS * MICROS);
        // As many conversations as have enough turns, each at its own pace.
        let talking = self.talk.as_ref().map_or(ONE, |talk| {
            let talks = self.enough.div_ceil(talk.turns);
            (talks * self.answer * ONE / talk.turn).min(TALKS_IN_FLIGHT * ONE)
        });
        in_time.max(talking).min(self.most()).max(1)
    }

    /// The most in flight for `seconds` that one process has the memory for.
    fn for_long(&self, seconds: u64) -> u64 {
        let all = u128::from(REQUESTS_MOST) * u128::from(self.answer) * u128::from(ONE);
        let time = u128::from(seconds.max(1)) * u128::from(MICROS);
        u64::try_from(all / time).unwrap_or(u64::MAX).max(1)
    }

    /// The stage that has `flight` in flight, in millionths, for `seconds` at
    /// least.
    fn stage(&self, flight: u64, seconds: u64) -> Stage {
        let least = STAGE_SECONDS_LEAST
            .max((ANSWERS_LONG * self.answer).div_ceil(MICROS))
            .min(STAGE_SECONDS_MOST)
            .max(seconds);
        let over = |micros: u64| {
            let all = u128::from(flight) * u128::from(micros);
            let one = u128::from(self.answer) * u128::from(ONE);
            u64::try_from(all.div_ceil(one)).unwrap_or(u64::MAX)
        };
        let mut requests = self.enough.max(over(least * MICROS));
        let talks = self.talk.as_ref().map(|talk| {
            let talks = requests.div_ceil(talk.turns).max(over(talk.turn));
            requests = talks * talk.turns;
            talks
        });
        let taken = u128::from(requests) * u128::from(self.answer) * u128::from(ONE);
        let taken = taken.div_ceil(u128::from(flight) * u128::from(MICROS));
        let answer = self.answer.div_ceil(MICROS);
        Stage {
            requests,
            seconds: u64::try_from(taken).unwrap_or(u64::MAX).max(seconds),
            talks,
            within: answer + answer.clamp(WAIT_LEAST, WAIT_MOST),
        }
    }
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
fn paced(class: &TrafficClass, classes: &[(Name, TrafficClass)]) -> Result<Slo, String> {
    if let Promise::Slo(slo) = &class.promise {
        return Ok(slo.clone());
    }
    let mut promised = classes.iter().filter_map(|(_, c)| c.promise.slo());
    let first = promised
        .next()
        .ok_or("no class of the model promises anything, so a proof has nothing to judge")?;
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
    // What the version is, and not how far it has come.
    let settings = ModelVersion {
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
        let mut stages: Vec<Stage> = Vec::new();
        let mut flight = sending.lowest();
        let mut seconds = JOB_SECONDS_BESIDE;
        while stages.is_empty() || (stages.len() < STAGES && flight <= sending.most()) {
            let stage = sending.stage(flight, 0);
            seconds += stage.most_seconds();
            let too_much = seconds > JOB_SECONDS_MOST || stage.requests > REQUESTS_MOST;
            if !stages.is_empty() && too_much {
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
    /// one class.
    pub fn together(
        model: &PlacedModel,
        version: &ModelVersion,
        traffic: &Traffic,
        number: u32,
    ) -> Result<Option<Self>, String> {
        let classes = placed(model, traffic)?;
        if classes.len() < 2 {
            return Ok(None);
        }
        let mut sendings = Vec::new();
        for (name, class) in &classes {
            sendings.push(Sending::new(name, &class.shape, &paced(class, &classes)?)?);
        }
        let lowest = |s: &Sending| s.stage(s.lowest(), 0).seconds;
        let seconds = sendings.iter().map(lowest).max().unwrap_or(0);
        let classes = classes
            .into_iter()
            .zip(&sendings)
            .map(|((name, traffic), sending)| ClassPlan {
                name,
                traffic,
                stages: vec![
                    sending.stage(sending.lowest().min(sending.for_long(seconds)), seconds),
                ],
            })
            .collect();
        Ok(Some(Self {
            classes,
            ..Self::new(model, version, traffic, number)?
        }))
    }

    /// Every Job of a version's proof, in the order they run: each class
    /// alone, then all together.
    pub fn all(
        model: &PlacedModel,
        version: &ModelVersion,
        traffic: &Traffic,
        number: u32,
    ) -> Result<Vec<Self>, String> {
        let mut plans = Vec::new();
        for class in &model.classes {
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
            START_SECONDS + stage.seconds + answer
        };
        (0..self.stages())
            .map(|stage| self.at(stage).map(taken).max().unwrap_or(0))
            .sum()
    }

    /// The longest that its Job may take, in seconds.
    pub fn most_seconds(&self) -> u64 {
        let stages = (0..self.stages()).map(|stage| {
            let most = self.at(stage).map(|(_, stage)| stage.most_seconds());
            most.max().unwrap_or(0)
        });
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
                "per_request": false,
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

/// What the prompts are made of, by the shape of the class.
fn data(plan: &Plan, shape: &Shape, load: &Stage, seed: u32) -> Value {
    let shared = shape.shared_prefix.unwrap_or(0);
    let own = |less: u32| lengths(&shape.prompt, less);
    let mut prefix = json!({
        "num_groups": 1,
        "num_prompts_per_group": load.requests,
        "system_prompt_len": shared,
        "question_len": own(shared),
        "output_len": shape.output,
        "seed": seed,
    });
    match (&load.talks, shape.shared_prefix) {
        (None, None) => {
            return json!({
                "type": "random",
                "input_distribution": own(0),
                "output_distribution": lengths(&Tokens::Exactly(shape.output), 0),
            });
        }
        (None, Some(_)) => {}
        // Each conversation begins with what all share. Each turn adds as
        // much of its own as the first.
        (Some(talks), Some(_)) => {
            prefix["num_prompts_per_group"] = json!(talks);
            prefix["enable_multi_turn_chat"] = json!(true);
            prefix["max_model_len"] = json!(plan.max_model_len);
        }
        // Each begins with a prompt of its own. A later turn adds one token,
        // the fewest there are, to what was said before.
        (Some(talks), None) => {
            prefix["num_groups"] = json!(talks);
            prefix["num_prompts_per_group"] = json!(1);
            prefix["system_prompt_len"] = own(1);
            prefix["question_len"] = json!(1);
            prefix["enable_multi_turn_chat"] = json!(true);
            prefix["max_model_len"] = json!(plan.max_model_len);
        }
    }
    json!({ "type": "shared_prefix", "shared_prefix": prefix })
}

/// A number of tokens with `less` taken off, as a distribution: every length
/// of a range is as likely as any other.
fn lengths(tokens: &Tokens, less: u32) -> Value {
    let (min, max) = (
        tokens.shortest().saturating_sub(less),
        tokens.longest().saturating_sub(less),
    );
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
