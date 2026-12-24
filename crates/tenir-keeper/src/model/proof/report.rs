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
    /// What each class did at each stage, from the lowest.
    pub stages: Vec<Vec<Measured>>,
    /// Why there are no more stages.
    pub ended: Ended,
    /// How long it took, in seconds.
    pub seconds: u64,
    /// The digest of the raw reports, as its log has them.
    pub reports: String,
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
    /// It sent them later than it was told to.
    Late,
    /// The door was never reached.
    Unreached,
    /// The door or the server refused the request itself, such as its token,
    /// its path or its length.
    Refused,
    /// It was told to stop.
    Stopped,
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
            | Self::Stopped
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
    #[serde(default)]
    goodput_metrics: Option<Goodput>,
}

#[derive(Deserialize)]
struct Latency {
    time_to_first_token: Option<Percentiles>,
    time_per_output_token: Option<Percentiles>,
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

/// The label of a request that never reached the door, as
/// `inference_perf/reportgen/base.py` gives it.
const UNREACHED: &str = "Connection Error";
/// The statuses by which a door or a server says that it has no room or no
/// time, among those that say that the request itself is wrong.
const BUSY: [&str; 2] = ["408", "429"];

/// What `report` says of a class at one stage, or why it says nothing.
///
/// Every request that was sent counts: one that failed, one that was refused
/// for want of room, one that got no whole answer in its time. The report's
/// own share of good requests leaves those out, so only its count is read.
pub fn measured(report: &[u8], class: &ClassPlan, stage: &Stage) -> Result<Measured, Failed> {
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

    let refused = read.failures.by_label.iter().find(|(label, _)| {
        let status = label.split(' ').next().unwrap_or_default();
        status.len() == 3 && status.starts_with('4') && !BUSY.contains(&status)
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
    // One in ten was sent later than the next one was due.
    #[allow(clippy::cast_precision_loss)]
    let apart = stage.seconds as f64 / stage.requests as f64;
    let late = read.load_summary.schedule_delay.map(|d| d.p90);
    match late {
        Some(late) if late <= apart => {}
        Some(late) => {
            return Err(Failed::new(
                Kind::Late,
                format!(
                    "the load generator did not keep up: one in ten requests of the class {name} was sent {late:.3} seconds late or more, and they were {apart:.3} seconds apart"
                ),
            ));
        }
        None => {
            return Err(Failed::new(
                Kind::Unread,
                format!(
                    "the load generator's report on the class {name} does not say whether it kept the rate"
                ),
            ));
        }
    }
    let kept = match (class.traffic.promise.slo(), read.successes.goodput_metrics) {
        (None, _) => None,
        (Some(_), Some(goodput)) if goodput.good_requests <= answered => {
            Some(goodput.good_requests)
        }
        (Some(_), _) => {
            return Err(Failed::new(
                Kind::Unread,
                format!(
                    "the load generator's report on the class {name} does not say how many requests kept its promise"
                ),
            ));
        }
    };
    let latency = read.successes.latency;
    Ok(Measured {
        class: name.clone(),
        sent,
        seconds: stage.seconds,
        answered,
        kept,
        ttft: latency.time_to_first_token.and_then(|p| p.micros()),
        tpot: latency.time_per_output_token.and_then(|p| p.micros()),
    })
}
