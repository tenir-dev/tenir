// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The checks of a service: how each answer is judged, the line that says
//! what the rounds came to, and what the keeper reads of a Job that ran them.
//!
//! `tenir service-proof` sends the requests of its plan
//! ([`tenir_packs::render::service_plan`]) to a version of the service, as any
//! caller does. A scenario passes when its answer is the one its file wants
//! and all of it came within the service's `answerWithin`. An answer that does
//! not come, or a connection that is refused, fails it: a caller would have
//! seen the same ([`judge`]).
//!
//! What it leaves is one line ([`RESULT_PREFIX`]), on its output and in its
//! container's termination message: for each scenario a letter for each round,
//! the longest answer, and the reason for the first failure of each kind.
//! Nothing of an answer's body is in it. The keeper reads it with the Job
//! ([`read_job`]).

use k8s_openapi::api::batch::v1::Job;
use serde::{Deserialize, Serialize};
use tenir_cluster::jobs::{JobState, result_of};
use tenir_packs::render::service_plan::PlanScenario;

use crate::draft::shown_within;
use crate::request_proof::{
    self, BODY_BYTES_MAX, Judged, Runs, Share, Verdict, Wanted, judge_answer, letters_in,
    request_words, share, verdict_of,
};

/// The start of the one line that a check prints with what it saw.
pub const RESULT_PREFIX: &str = "tenir-service-proof: ";

/// The most characters of one reason, and of one that was cut to fit.
const WHY_CHARS_MAX: usize = 240;
const CUT_WHY_CHARS_MAX: usize = 60;

/// The most characters of a scenario's name that are read from a line.
const NAME_CHARS_MAX: usize = 63;

/// The most scenarios that are read from a line, which holds fewer.
const SCENARIOS_MAX: usize = 200;

/// How a scenario failed a round.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Another status than the scenario's.
    Status,
    /// A body that does not match or broke off before its end, or an answer
    /// that is not HTTP and so has none.
    Body,
    /// The whole answer took longer than it may.
    Late,
    /// No answer came.
    Silent,
    /// The connection was refused.
    Refused,
}

impl Kind {
    fn words(self) -> &'static str {
        match self {
            Kind::Status => "it answered with another status",
            Kind::Body => "its answer could not be read, or its body was not as the scenario wants",
            Kind::Late => "its answer was late",
            Kind::Silent => "no answer came",
            Kind::Refused => "the connection was refused",
        }
    }
}

/// What came of one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Came {
    /// The whole answer.
    Answer {
        status: u16,
        /// Its body, or the start of it.
        body: String,
        /// Whether the body went on after what is kept of it.
        more: bool,
        /// From the start of the request to the answer's last byte.
        took_ms: u64,
    },
    /// An answer that began and was not whole when the wait was over.
    Unfinished { status: u16 },
    /// An answer whose connection ended before the answer did.
    BrokenOff { status: u16 },
    /// Something that no HTTP client can read: what is wrong with it.
    NotHttp(String),
    /// Nothing, for as long as the check waits.
    Nothing,
    /// The end of the connection, in place of an answer.
    HungUp,
    /// The service's address took no connection.
    Refused,
    /// The request could not be sent, which says nothing of the service: why.
    NotSent(String),
}

/// How long a check waited for what came.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Waited {
    pub ms: u64,
    /// For how much of it the check itself did not run, since its node or its
    /// CPU limit held it up.
    pub held_ms: u64,
}

impl Waited {
    /// Whether an answer could have been there within `within_ms`, and only
    /// the check was too late to see it.
    fn hides(self, within_ms: u64) -> bool {
        self.held_ms > 0 && self.ms.saturating_sub(self.held_ms) <= within_ms
    }
}

/// How one round of a scenario ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    Passed,
    Failed(Kind, String),
    /// It says nothing of the service: why.
    TellsNothing(String),
}

/// How what came of `scenario`'s request is judged, for a service whose
/// answers may take `within_ms`. No reason quotes an answer's body. An answer
/// that is late or missing tells nothing where the check itself was held up
/// for so long that the service may have been in time.
pub fn judge(scenario: &PlanScenario, within_ms: u64, came: &Came, waited: Waited) -> Ended {
    let timed = matches!(
        came,
        Came::Answer { .. } | Came::Unfinished { .. } | Came::Nothing
    );
    match judged(scenario, within_ms, came) {
        Ended::Failed(Kind::Late | Kind::Silent, _) if timed && waited.hides(within_ms) => {
            Ended::TellsNothing(format!(
                "the check itself was held up for {}ms while it waited for {}",
                waited.held_ms,
                request_words(scenario.method, scenario.path.as_str())
            ))
        }
        ended => ended,
    }
}

fn judged(scenario: &PlanScenario, within_ms: u64, came: &Came) -> Ended {
    let request = request_words(scenario.method, scenario.path.as_str());
    let within = time_words(within_ms);
    let wrong_status = |status: u16| {
        Ended::Failed(
            Kind::Status,
            format!(
                "{request} answered {status}, and the scenario wants {}",
                scenario.status
            ),
        )
    };
    match came {
        Came::Answer {
            status,
            body,
            more,
            took_ms,
        } => {
            let wanted = Wanted {
                status: scenario.status,
                pattern: scenario.pattern.as_deref(),
                within_ms: Some(within_ms),
            };
            let pattern = || shown_within(scenario.pattern.as_deref().unwrap_or_default(), 80);
            match judge_answer(wanted, *status, body, *more, *took_ms) {
                Judged::Passed => Ended::Passed,
                Judged::WrongStatus => wrong_status(*status),
                Judged::NoMatch => Ended::Failed(
                    Kind::Body,
                    format!(
                        "{request} answered {status}, and {} does not match {}",
                        if *more {
                            format!("the first {} KiB of its body", BODY_BYTES_MAX >> 10)
                        } else {
                            "its body".to_owned()
                        },
                        pattern()
                    ),
                ),
                Judged::Late => Ended::Failed(
                    Kind::Late,
                    format!("{request} took {took_ms}ms to answer, over {within}"),
                ),
                Judged::BadPattern(e) => Ended::TellsNothing(format!(
                    "the scenario's expression {} cannot be read: {e}",
                    pattern()
                )),
            }
        }
        Came::Unfinished { status } | Came::BrokenOff { status } if *status != scenario.status => {
            wrong_status(*status)
        }
        Came::Unfinished { .. } => Ended::Failed(
            Kind::Late,
            format!("{request} took over {within} for its whole answer"),
        ),
        Came::BrokenOff { status } => Ended::Failed(
            Kind::Body,
            format!("{request} answered {status} and broke off before the end of its answer"),
        ),
        Came::NotHttp(why) => Ended::Failed(
            Kind::Body,
            format!("{request} got something that is no HTTP answer: {why}"),
        ),
        Came::Nothing => Ended::Failed(
            Kind::Silent,
            format!("{request} got no answer, and waited over {within}"),
        ),
        Came::HungUp => Ended::Failed(
            Kind::Silent,
            format!("{request} got no answer: the service closed the connection"),
        ),
        Came::Refused => Ended::Failed(
            Kind::Refused,
            format!("{request} was refused: nothing took the connection"),
        ),
        Came::NotSent(why) => Ended::TellsNothing(format!("{request} could not be sent: {why}")),
    }
}

/// A time as a file writes it: `300ms`, `2s`.
fn time_words(ms: u64) -> String {
    if ms > 0 && ms.is_multiple_of(1_000) {
        format!("{}s", ms / 1_000)
    } else {
        format!("{ms}ms")
    }
}

/// Why a scenario failed a round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Why {
    pub kind: Kind,
    /// The round, from 1.
    pub round: u32,
    /// Left out where the line had no room for it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
}

impl Why {
    /// Why, in words, also where the line had no room for them.
    pub fn words(&self) -> &str {
        if self.why.is_empty() {
            self.kind.words()
        } else {
            &self.why
        }
    }
}

/// What the rounds of one scenario came to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScenarioSeen {
    pub name: String,
    /// One letter for each round, in order: `p` passed, `f` failed, `n` told
    /// nothing. Fewer than the rounds when they stopped for it, once it could
    /// no longer pass.
    pub rounds: String,
    /// The longest answer that came whole, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longest_ms: Option<u64>,
    /// The first failure of each kind, in the order they came.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub why: Vec<Why>,
    /// Why the first round that told nothing did not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untold: Option<String>,
}

impl Runs for ScenarioSeen {
    fn letters(&self) -> &str {
        &self.rounds
    }
}

impl ScenarioSeen {
    /// Adds the next round, `came` of which was judged as `ended`.
    pub fn add(&mut self, came: Option<&Came>, ended: Ended) {
        let round = self.letters().chars().count() as u32 + 1;
        if let Some(Came::Answer { took_ms, .. }) = came
            && !matches!(ended, Ended::TellsNothing(_))
        {
            self.longest_ms = self.longest_ms.max(Some(*took_ms));
        }
        self.rounds.push(match ended {
            Ended::Passed => 'p',
            Ended::Failed(kind, why) => {
                if self.why.iter().all(|w| w.kind != kind) {
                    self.why.push(Why { kind, round, why });
                }
                'f'
            }
            Ended::TellsNothing(why) => {
                self.untold.get_or_insert(why);
                'n'
            }
        });
    }

    /// The first failure, in words.
    fn first_failure(&self) -> Option<String> {
        let first = self.why.first();
        first.map(|w| format!("round {}: {}", w.round, w.words()))
    }
}

/// What a check saw, as it says it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Seen {
    /// How many rounds it was to run.
    pub rounds: u32,
    /// How many of them each scenario had to pass.
    pub must_pass: u32,
    #[serde(default)]
    pub scenarios: Vec<ScenarioSeen>,
    /// Why it could not try, or was not done, when it was not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// How many scenarios the line had no room for: none, of the
    /// [`tenir_record::service::SCENARIOS_MAX`] that a service may have.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unsaid: u32,
    /// Whether reasons were cut to fit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

/// `text` on one line, cut at `max` characters.
fn short(text: &str, max: usize) -> String {
    let mut chars = text.chars().map(|c| if c.is_control() { '?' } else { c });
    let mut short: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        short.push('…');
    }
    short
}

impl Seen {
    fn reasons(&mut self) -> impl Iterator<Item = &mut String> {
        self.scenarios
            .iter_mut()
            .flat_map(|s| s.why.iter_mut().map(|w| &mut w.why).chain(&mut s.untold))
            .chain(&mut self.error)
    }

    fn shorten(&mut self, max: usize) {
        for why in self.reasons() {
            *why = short(why, max);
        }
    }
}

/// The line that a check prints and leaves as its termination message, within
/// what Kubernetes keeps of one. Where it would not fit, the reasons are cut,
/// then only the kinds of the failures are left, then the first of each
/// scenario, then none. Every letter stays: they fit for as many scenarios as
/// a service may have. Should there be more all the same, whole scenarios are
/// left out and counted: those that passed first, those that failed last.
pub fn line_within(seen: &Seen) -> String {
    let mut seen = seen.clone();
    seen.shorten(WHY_CHARS_MAX);
    let cuts: [fn(&mut Seen); 4] = [
        |seen| {
            seen.cut = true;
            seen.shorten(CUT_WHY_CHARS_MAX);
        },
        |seen| {
            for s in &mut seen.scenarios {
                s.why.iter_mut().for_each(|w| w.why.clear());
                s.untold = None;
            }
        },
        |seen| seen.scenarios.iter_mut().for_each(|s| s.why.truncate(1)),
        |seen| seen.scenarios.iter_mut().for_each(|s| s.why.clear()),
    ];
    if let Some(line) = request_proof::fitted(RESULT_PREFIX, &mut seen, &cuts) {
        return line;
    }
    loop {
        let must_pass = seen.must_pass;
        let left_out = [Share::Passed, Share::Undecided, Share::Failed]
            .into_iter()
            .find_map(|one| {
                seen.scenarios
                    .iter()
                    .rposition(|s| share(s, must_pass) == one)
            });
        if let Some(left_out) = left_out {
            seen.scenarios.remove(left_out);
            seen.unsaid += 1;
        }
        if let Some(line) = request_proof::fitted(RESULT_PREFIX, &mut seen, &[]) {
            return line;
        }
    }
}

/// What a check left, from its container's termination message or its log;
/// bounded, and through Tenir's secret filter.
pub fn read(log: &str) -> Option<Seen> {
    let mut seen: Seen = request_proof::last_line(RESULT_PREFIX, log)?;
    seen.scenarios.truncate(SCENARIOS_MAX);
    for s in &mut seen.scenarios {
        s.name = short(&s.name, NAME_CHARS_MAX);
        s.rounds = letters_in(&s.rounds);
        s.why.truncate(5);
    }
    // One more character than was written, for the mark of a cut.
    seen.shorten(WHY_CHARS_MAX + 1);
    for why in seen.reasons() {
        *why = tenir_secrets::filter(why).text;
    }
    Some(seen)
}

/// What the rounds come to: kept when every scenario passed as often as it
/// had to.
pub fn verdict(seen: &Seen) -> Verdict {
    if let Some(error) = &seen.error {
        return Verdict::TellsNothing(error.clone());
    }
    if seen.scenarios.is_empty() {
        return Verdict::TellsNothing("it ran no scenario".to_owned());
    }
    let of = |s: &ScenarioSeen| {
        let ran = s.letters().chars().count();
        format!(
            "{}: {} of {ran} {} passed, {} needed",
            s.name,
            s.passed(),
            if ran == 1 { "round" } else { "rounds" },
            seen.must_pass
        )
    };
    let because = |why: Option<String>| why.map(|w| format!(" ({w})")).unwrap_or_default();
    let (mut failed, mut undecided) = (Vec::new(), Vec::new());
    for s in &seen.scenarios {
        match share(s, seen.must_pass) {
            Share::Passed => {}
            Share::Failed => failed.push(format!("{}{}", of(s), because(s.first_failure()))),
            Share::Undecided => undecided.push(format!(
                "{}, and {} told nothing{}",
                of(s),
                s.nothing(),
                because(s.untold.clone())
            )),
        }
    }
    verdict_of(&failed, &undecided)
}

/// What a Job that ran a service's checks says of the service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobSaid {
    /// It has not ended.
    NotYet,
    /// Every scenario passed as often as it had to. What it saw is missing
    /// when its pod is gone: the Job itself still says that it passed.
    Passed(Option<Seen>),
    /// A scenario did not: what it saw.
    Failed(Seen),
    /// Nothing of the service: why.
    Nothing(String),
}

/// What `job` says, with the termination message of its pod's container, if
/// the pod is still there. A Job counts only for the version and the promise
/// that its labels name, which is the caller's to compare.
///
/// A Job that its deadline ended has failed. Kubernetes tells the command to
/// stop, and what it knew by then counts if the pod is still there to be
/// read: a scenario that had failed already has failed. Without it the Job
/// says nothing of the service.
pub fn read_job(job: &Job, message: Option<&str>) -> JobSaid {
    let seen = message.and_then(read);
    let (reason, said) = match result_of(job).state {
        JobState::Running => return JobSaid::NotYet,
        JobState::Succeeded => {
            return JobSaid::Passed(seen.filter(|seen| verdict(seen) == Verdict::Kept));
        }
        JobState::Failed { reason, message } => (reason, message),
    };
    let kubernetes = [reason, said]
        .iter()
        .filter(|text| !text.is_empty())
        .map(|text| short(text, WHY_CHARS_MAX))
        .collect::<Vec<_>>()
        .join(": ");
    let ended = if kubernetes.is_empty() {
        "the check ended without a result".to_owned()
    } else {
        format!("the check ended without a result, and Kubernetes says {kubernetes}")
    };
    match seen {
        None => JobSaid::Nothing(ended),
        Some(seen) => match verdict(&seen) {
            Verdict::Unmet(_) => JobSaid::Failed(seen),
            Verdict::TellsNothing(why) => JobSaid::Nothing(why),
            // It ended badly after its last word: neither is to be believed.
            Verdict::Kept => JobSaid::Nothing(ended),
        },
    }
}

#[cfg(test)]
mod tests;
