// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a proof's Job says to the keeper: what it measured, or why there is
//! nothing to say of the model. It is the last line of the Job's log and its
//! container's termination message, JSON after [`RESULT_PREFIX`], written and
//! read here. So is the report of inference-perf that it comes from.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tenir_packs::render::model_proof::PROOF_NO_RESULT;
use tenir_packs::render::model_proof::load::{ClassPlan, Stage, micros};
use tenir_record::Name;
use tenir_record::values::Timestamp;

use super::verdict::keeps;

/// What a line for the keeper starts with. The others are for people.
pub const RESULT_PREFIX: &str = "tenir-model-proof: ";

/// The most of a termination message that Kubernetes keeps.
pub const MESSAGE_BYTES_MAX: usize = 4_096;

/// The exit status of a proof that was told to stop, as SIGTERM leaves it.
pub const EXIT_STOPPED: u8 = 143;

/// What a proof's Job ended with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Said {
    /// It measured the version.
    Done(Done),
    /// It says nothing of the version.
    Failed(Failed),
    /// Its result is too long for a termination message, and is in its log.
    InLog(InLog),
}

/// Where a result is that is too long for a termination message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InLog {
    /// How long its line in the log is, in bytes.
    #[serde(rename = "inLog")]
    pub bytes: usize,
}

impl Said {
    /// The line that a proof ends its log with.
    pub fn line(&self) -> String {
        let json = serde_json::to_string(self);
        let json = json.unwrap_or_else(|e| unreachable!("numbers and text are JSON: {e}"));
        format!("{RESULT_PREFIX}{json}")
    }

    /// Its termination message: the same line, or where to find it.
    pub fn message(&self) -> String {
        let line = self.line();
        if line.len() <= MESSAGE_BYTES_MAX {
            return line;
        }
        Self::InLog(InLog { bytes: line.len() }).line()
    }

    /// The last one in a log, or the one in a termination message.
    pub fn read(text: &str) -> Option<Self> {
        text.lines()
            .rev()
            .find_map(|l| serde_json::from_str(l.trim().strip_prefix(RESULT_PREFIX)?).ok())
    }
}

/// What a proof's Job measured.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Done {
    /// What was proven, as its plan has it. A result counts only while the
    /// record still says the same.
    pub of: String,
    /// Which proof of the version it is.
    pub number: u32,
    /// The class that was sent alone, or none when all were sent together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alone: Option<Name>,
    /// What was measured at each stage, from the lowest.
    pub stages: Vec<Sent>,
    /// Why there are no more stages.
    pub ended: Ended,
    /// The classes that promise nothing and had no result beside the others.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub without: Vec<Without>,
    /// How long it took, in seconds.
    pub seconds: u64,
    /// The digest of the raw reports, as its log has them.
    pub reports: String,
}

impl Done {
    /// Whether every class that its plan has was sent and measured, or nothing
    /// changes that when the same Job is run again.
    pub fn is_complete(&self) -> bool {
        self.without.iter().all(|w| !w.kind.can_pass())
    }
}

/// One stage: the classes that were sent at once, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sent {
    /// When its first requests could be sent, their prompts made, and when the
    /// last of its processes had ended. What the server says of itself over
    /// this time is of this load.
    pub began: Timestamp,
    pub ended: Timestamp,
    pub classes: Vec<Measured>,
}

/// A class that promises nothing and had no result beside the others.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Without {
    pub class: Name,
    pub kind: Kind,
    /// One sentence for a person.
    pub why: String,
}

/// Why a proof had no further stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Ended {
    /// It had sent all of its plan.
    Whole,
    /// A class missed its promise.
    Missed,
    /// The next stage says nothing of the model, for a reason that the log
    /// has. What came before it stands.
    NoFurther,
}

/// What one class did at one stage. Times are in millionths of a second, each
/// at the percentiles
/// [`PERCENTILES`](tenir_packs::render::model_proof::load::PERCENTILES).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Measured {
    pub class: Name,
    /// The requests that were sent, over how many seconds.
    pub sent: u64,
    pub seconds: u64,
    /// How many of them were to be in flight on average, in hundredths, and
    /// how many requests the promise asks for, where fewer fit
    /// ([`Stage::flight`], [`Stage::enough`]).
    pub flight: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enough: Option<u64>,
    /// Those that got a whole answer.
    pub answered: u64,
    /// Those that got it within both times of the promise. None for a class
    /// that promises nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<u64>,
    /// From the request to its first token, of those that were answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft: Option<[u64; 3]>,
    /// From one token to the next.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tpot: Option<[u64; 3]>,
    /// For conversations, how much later than it was due a turn was sent: it
    /// waits for the answer before it. None for the other classes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waited: Option<[u64; 3]>,
}

/// Why a proof says nothing of the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Failed {
    #[serde(rename = "failed")]
    pub kind: Kind,
    /// One sentence for a person. It holds no token.
    pub why: String,
}

impl Failed {
    pub(super) fn new(kind: Kind, why: impl Into<String>) -> Self {
        Self {
            kind,
            why: why.into(),
        }
    }

    /// It was told to stop, as when its node is drained.
    pub fn stopped() -> Self {
        Self::new(
            Kind::Stopped,
            "the proof was told to stop before it had a result, which says nothing of the model",
        )
    }
}

/// What kind of failure it is. None of them is the model's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// The command was not started as the proof's Job starts it.
    Arguments,
    /// The load generator ended with an error, was killed or never ended.
    Generator,
    /// It left no report, or one that Tenir cannot read.
    Unread,
    /// It sent another number of requests than it was told to.
    Short,
    /// It sent them later than it was told to, or stood still while a class
    /// missed its promise.
    Late,
    /// The door was never reached.
    Unreached,
    /// The door did not know the version or the account yet, as in the moments
    /// after a version came.
    Unready,
    /// The door or the server refused the request itself, such as its length.
    Refused,
    /// An answer was shorter than it was asked for.
    Cut,
    /// It was told to stop.
    Stopped,
    /// Its Job ended without a word: its time was over, or its pod was gone.
    /// Only who started the Job can say so.
    Silent,
    /// The server that it measured, or its router, did not stand from its start
    /// to its end. Only who started the Job can say so.
    Gone,
    /// A fault in Tenir itself.
    Tenir,
}

impl Kind {
    /// Whether the same proof can have a result when it is only run again.
    /// When it is false, someone has to change something first.
    pub fn can_pass(self) -> bool {
        match self {
            Self::Generator
            | Self::Unread
            | Self::Short
            | Self::Late
            | Self::Unreached
            | Self::Unready
            | Self::Cut
            | Self::Stopped
            | Self::Silent
            | Self::Gone
            | Self::Tenir => true,
            Self::Arguments | Self::Refused => false,
        }
    }

    pub fn exit(self) -> u8 {
        match self {
            Self::Stopped => EXIT_STOPPED,
            _ => PROOF_NO_RESULT,
        }
    }
}

/// The parts of inference-perf's report on one stage that Tenir reads.
#[derive(Deserialize)]
struct Report {
    load_summary: LoadSummary,
    successes: Successes,
    failures: Failures,
    #[serde(default)]
    cancelled: Option<Count>,
}

#[derive(Deserialize)]
struct LoadSummary {
    schedule_delay: Option<Percentiles>,
}

#[derive(Deserialize)]
struct Successes {
    count: u64,
    latency: Latency,
    output_tokens: Option<OutputTokens>,
    #[serde(default)]
    goodput_metrics: Option<Goodput>,
}

#[derive(Deserialize)]
struct Latency {
    time_to_first_token: Option<Percentiles>,
    time_per_output_token: Option<Percentiles>,
}

/// How many tokens the server says that the answers had.
#[derive(Deserialize)]
struct OutputTokens {
    min: Option<f64>,
    median: Option<f64>,
}

#[derive(Deserialize)]
struct Goodput {
    good_requests: u64,
}

#[derive(Deserialize)]
struct Failures {
    count: u64,
    by_label: BTreeMap<String, Count>,
}

#[derive(Deserialize)]
struct Count {
    count: u64,
}

#[derive(Deserialize)]
struct Percentiles {
    median: f64,
    p90: f64,
    p99: f64,
}

impl Percentiles {
    fn micros(&self) -> Option<[u64; 3]> {
        Some([micros(self.median)?, micros(self.p90)?, micros(self.p99)?])
    }
}

/// When one request was due, sent and done, by the generator's own clock.
#[derive(Deserialize)]
struct Times {
    scheduled_time: f64,
    start_time: f64,
    end_time: f64,
}

/// How late the generator itself was with each request, in seconds, from the
/// least. A request can be sent once it is due and, for a turn of a
/// conversation, once the turn before it has ended: the conversations take
/// turns, so that is the one as many requests before it as there are
/// conversations. What passes after that is nobody's but the generator's.
fn own_delays(times: &[u8], stage: &Stage) -> Option<Vec<f64>> {
    let mut times: Vec<Times> = serde_json::from_slice(times).ok()?;
    if u64::try_from(times.len()).ok()? != stage.requests {
        return None;
    }
    times.sort_by(|a, b| a.scheduled_time.total_cmp(&b.scheduled_time));
    let talks = stage.talks.map(usize::try_from).transpose().ok()?;
    let before = |i: usize| times.get(i.checked_sub(talks?)?).map(|turn| turn.end_time);
    let own = times.iter().enumerate().map(|(i, one)| {
        let free = before(i).map_or(one.scheduled_time, |end| end.max(one.scheduled_time));
        one.start_time - free
    });
    let mut own: Vec<f64> = own.collect();
    own.sort_by(f64::total_cmp);
    Some(own)
}

/// How late the generator may be with a request before what came of it is
/// doubted, in seconds: a tenth of the time to the first token. A generator
/// that stands still delays the requests that are due in that time as often as
/// it holds up the answers that come in it, and by as much. A tenth is too
/// little to turn an answer that keeps its promise into one that does not, but
/// for one that was at the edge of it.
///
/// Ten milliseconds are always allowed: one that keeps up is 2 ms late as a
/// rule and 4 ms with one request in a hundred, as in the reports of
/// `fixtures/model-proof`.
fn doubted(ttft_micros: u64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let tenth = ttft_micros as f64 / 10_000_000.0;
    tenth.max(0.010)
}

/// The label of a request that never reached the door, as
/// `inference_perf/reportgen/base.py` gives it.
const UNREACHED: &str = "Connection Error";
/// The statuses by which a door or a server says that it has no room or no
/// time, among those that say that the request itself is wrong.
const BUSY: [&str; 2] = ["408", "429"];
/// Those by which the door says that it does not know the version, or that
/// the proof's account may not call it. Its routes and rules come a moment
/// after the version does, and not all of its copies get them at once.
const UNREADY: [&str; 3] = ["401", "403", "404"];

/// What `report` says of a class at one stage, or why it says nothing.
///
/// Every request that was sent counts: one that failed, one that was refused
/// for want of room, one that got no whole answer in its time. The report's
/// own share of good requests leaves those out, so only its count is read.
///
/// `times` is the generator's list of when each request was due, sent and
/// done. A stage in which the class missed its promise is believed only when
/// the generator was on time: a stall of its own looks like a slow server. One
/// that kept its promise did so in spite of any.
pub fn measured(
    report: &[u8],
    times: &[u8],
    class: &ClassPlan,
    stage: &Stage,
) -> Result<Measured, Failed> {
    let name = &class.name;
    let read: Report = serde_json::from_slice(report).map_err(|e| {
        Failed::new(
            Kind::Unread,
            format!("the load generator's report on the class {name} cannot be read: {e}"),
        )
    })?;
    let answered = read.successes.count;
    let failed = read.failures.count;
    let cancelled = read.cancelled.map_or(0, |c| c.count);
    let sent = answered + failed + cancelled;

    let status = |label: &str| label.split(' ').next().unwrap_or_default().to_owned();
    let labels = || read.failures.by_label.iter();
    let refused = labels().find(|(label, _)| {
        let status = status(label);
        status.len() == 3
            && status.starts_with('4')
            && !BUSY.contains(&status.as_str())
            && !UNREADY.contains(&status.as_str())
    });
    if let Some((label, times)) = refused {
        return Err(Failed::new(
            Kind::Refused,
            format!(
                "{} of {sent} requests of the class {name} were refused as wrong, not for want of room ({label}): the proof sends what this version does not take",
                times.count
            ),
        ));
    }
    let unready = labels().find(|(label, _)| UNREADY.contains(&status(label).as_str()));
    if let Some((label, times)) = unready {
        return Err(Failed::new(
            Kind::Unready,
            format!(
                "{} of {sent} requests of the class {name} were turned away at the models' door ({label}): it did not know the version yet, or the proof's account",
                times.count
            ),
        ));
    }
    let unreached = read.failures.by_label.get(UNREACHED);
    if sent > 0 && unreached.is_some_and(|c| c.count == sent) {
        return Err(Failed::new(
            Kind::Unreached,
            format!("no request of the class {name} reached the models' door"),
        ));
    }
    if sent != stage.requests {
        return Err(Failed::new(
            Kind::Short,
            format!(
                "the load generator sent {sent} requests of the class {name}, and was told to send {}",
                stage.requests
            ),
        ));
    }
    let unread = |what: &str| {
        let why = format!("the load generator's report on the class {name} does not say {what}");
        Failed::new(Kind::Unread, why)
    };
    let delay = read.load_summary.schedule_delay;
    let delay = delay.ok_or_else(|| unread("whether it kept the rate"))?;
    let own = own_delays(times, stage).ok_or_else(|| unread("when it sent each request"))?;
    // One in ten was sent later than the next one was due.
    #[allow(clippy::cast_precision_loss)]
    let apart = stage.seconds as f64 / stage.requests as f64;
    let ninth = (own.len() * 9).div_ceil(10).saturating_sub(1);
    let late = own.get(ninth).copied().unwrap_or(0.0);
    if late > apart {
        return Err(Failed::new(
            Kind::Late,
            format!(
                "the load generator did not keep up: it sent one in ten requests of the class {name} {late:.3} seconds late or more, and they were {apart:.3} seconds apart"
            ),
        ));
    }
    let waited = stage.talks.and_then(|_| {
        // One that was sent on time may be a fraction early.
        let Percentiles { median, p90, p99 } = delay;
        let on_time = |delay: f64| delay.max(0.0);
        Percentiles {
            median: on_time(median),
            p90: on_time(p90),
            p99: on_time(p99),
        }
        .micros()
    });
    if answered > 0 {
        let tokens = read.successes.output_tokens;
        let tokens = tokens.and_then(|t| Some((t.min?, t.median?)));
        let (min, median) = tokens.ok_or_else(|| unread("how long the answers were"))?;
        let asked = f64::from(class.traffic.shape.output);
        if min < asked {
            // Most of them are cut in the same place the next time too.
            let (kind, how) = if median < asked {
                (Kind::Refused, "most answers were")
            } else {
                (Kind::Cut, "an answer was")
            };
            return Err(Failed::new(
                kind,
                format!(
                    "{how} shorter than the {asked} tokens that the class {name} asks for: one had {min}"
                ),
            ));
        }
    }
    let kept = match (class.traffic.promise.slo(), read.successes.goodput_metrics) {
        (None, _) => None,
        (Some(_), Some(goodput)) if goodput.good_requests <= answered => {
            Some(goodput.good_requests)
        }
        (Some(_), _) => return Err(unread("how many requests kept its promise")),
    };
    let latency = read.successes.latency;
    let measured = Measured {
        class: name.clone(),
        sent,
        seconds: stage.seconds,
        flight: stage.flight,
        enough: stage.enough,
        answered,
        kept,
        ttft: latency.time_to_first_token.and_then(|p| p.micros()),
        tpot: latency.time_per_output_token.and_then(|p| p.micros()),
        waited,
    };
    if let Some(slo) = class.traffic.promise.slo()
        && !keeps(&measured, slo)
    {
        let limit = doubted(slo.ttft.micros());
        let late = own.iter().filter(|delay| **delay > limit).count();
        let may_miss = sent * u64::from(10_000 - slo.goodput.hundredths()) / 10_000;
        if u64::try_from(late).unwrap_or(u64::MAX) > may_miss {
            return Err(Failed::new(
                Kind::Late,
                format!(
                    "the class {name} missed its promise, and the load generator stood still while it sent it: {late} of {sent} requests were sent more than {limit:.3} seconds late, and {may_miss} may miss the promise. So the miss may be its own"
                ),
            ));
        }
    }
    Ok(measured)
}
