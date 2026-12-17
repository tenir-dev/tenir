// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The trial of a declared agent: its image runs once, as one fresh session
//! of a draft version that serves no caller, before Tenir proposes it.
//!
//! The draft version is a trial's entry in the platform file
//! ([`tenir_record::platform::PlacedAgent::trial`]): it renders as a placed
//! agent does, its file in the team's runs namespace, its routes in the door
//! and its team's session driver, and its one caller is the team's trial
//! account, which the driver admits on that file's candidate route alone.
//! So the trial reaches no other agent, and nothing reaches
//! it but the door's candidate route, which a Job of the keeper's calls
//! under that account.
//! No person approves the entry, so it runs small and closed ([`entry`]):
//! one session at the charter's draft allocation, whatever the declaration
//! asks, no model credential, only the declared hosts the charter already
//! lets the team reach, and no repository or other agent.
//!
//! The Job sends `GET` of the ready path on the candidate route with a new
//! session's name, and again while Agent Substrate's router answers that the
//! session is still resuming, or the door, the session driver or a pool
//! with no room answers in the agent's stead ([`next`]), until an answer
//! decides or [`START_WITHIN_SECONDS`] pass from the first request that
//! reached the agent; it writes each answer with its class ([`classify`]);
//! then it ends the session with `DELETE` on
//! its `_tenir/session` path, and prints what it saw as one line
//! ([`RESULT_PREFIX`]), to its output and to its container's termination
//! message, cut to fit ([`line_within`]). The keeper reads that line, and
//! only that, from the pod's status, where Kubernetes keeps the termination
//! message: it needs no right to read the pod's log. Everything in it that
//! came from the agent or the platform is bounded and shown escaped.
//!
//! What it measures, and from where:
//!
//! - **The cold start** at the workload's CPU limit: from the sending of
//!   the first request that reached the agent to the agent's first answer,
//!   through the door, the driver's creation of the actor and the
//!   router's resume (a new session's first request is a resume, as a real
//!   Agent Substrate showed). A resume of a suspended session restarts the
//!   image the same way at `VOLUMES` fidelity, so this is the time `resumeWithin`
//!   promises.
//! - **Port 80 and the ready path.** The router sends a request only once
//!   Agent Substrate's wakeup probe, `GET` of the ready path on port 80 with
//!   `PORT=80` set, has answered (the agent's template). The trial then reads
//!   the ready path's own answer through the door, and it must be 200. An
//!   agent that never answers the probe makes the router answer, after the
//!   probe's time, that the session's resume failed.
//! - **CPU time and peak memory: not measured.** Agent Substrate's API holds
//!   no usage records at Tenir's pin, and Tenir reads no worker's usage
//!   records for an agent's actor.
//! - **Refused hosts: not measured.** Tenir reads no report of the egress
//!   gateway's of a refused host.
//!
//! What the trial is certain of, and so every verdict, is one table
//! ([`reading`]): the Job writes each answer's class into its line
//! ([`classify`]), and the judge ([`judge`]) reads the classes alone. A
//! trial refuses an image for two things only, each on a clean line from
//! the request that reached the agent: the agent's own answer on its ready
//! path is not 200, or its session never came up (the router's failed
//! resume at or past the wakeup probe's time). Everything else is said, not
//! judged: a 200 is proposed, with the start measured where the line is
//! clean, which may include the image's pull on the worker, and is said
//! against the 8 seconds a resume may take at the declared CPU
//! ([`expected_start`], with the CPU limit at which it would hold,
//! [`cpu_for_limit`]) without refusing; anything else tells nothing, in a
//! sentence true to what was seen. Only a start measured on a clean line is
//! carried to a later card.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use tenir_record::Name;
use tenir_record::agent::RESUME_LIMIT_SECONDS;
use tenir_record::charter::Charter;
use tenir_record::platform::PlacedAgent;
use tenir_record::values::{Duration, Host, Quantity, WorkloadRef};
use tenir_record::workload::{Sessions, Workload, WorkloadAllocation, WorkloadReach};

use crate::draft::shown;

mod table;
pub use table::{
    ASK_AGAIN_AFTER_SECONDS, CONNECTION_TERMINATION, Class, NEVER_CAME_UP_PULL, Next, Reading,
    Start, classify, judge, measured_start, next, reaches, reading,
};

/// The start of the one line the trial's Job prints with what it saw.
pub const RESULT_PREFIX: &str = "tenir-agent-trial: ";

/// The session the trial opens, under the team's trial account. A
/// candidate session's actor hashes the version in its name,
/// so one name serves every trial of every agent.
pub const SESSION: &str = "tenir-trial";

/// How long the trial's requests go on before it ends without a start: the
/// wakeup probe's 30 seconds after which Agent Substrate gives up on an
/// actor, one wait of the router's 9 seconds, and room for the Job's
/// own start.
pub const START_WITHIN_SECONDS: u64 = 45;

/// How long a trial's result may take to be read, from when the keeper
/// first sees its draft version placed: the door's routes, two passes of
/// the team's driver, the Job's own [`JOB_DEADLINE_SECONDS`]
/// and the pull of Tenir's image fit in it many times over. A keeper that
/// restarts counts again from its first sight, so a trial lasts at most
/// twice this.
pub const TRIAL_READ_WITHIN: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// How long a trial's Job may run in all: its requests, the end of its
/// session, and the pull of Tenir's image.
pub const JOB_DEADLINE_SECONDS: u64 = tenir_packs::render::session_driver::TRIAL_DEADLINE_SECONDS;

/// The most answers the Job keeps: a start of 45 seconds is five of the
/// router's 9-second waits, and a full pool answers every 5.
pub const ANSWERS_MAX: usize = 20;

/// The most characters the Job keeps of each answer's body: a short
/// excerpt for the words a person reads; the answer's class says whose it
/// is ([`Class`]).
pub const SAID_CHARS_MAX: usize = 120;

/// The longest the trial's line may be, in characters: what does not fit is
/// no line of the Job's.
pub const LINE_CHARS_MAX: usize = 32 << 10;

/// One answer the Job got for the ready path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Answer {
    pub status: u16,
    /// Milliseconds from the first request's sending to this answer.
    pub after_ms: u64,
    /// Milliseconds from the first request's sending to this request's.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub sent_ms: u64,
    /// The start of its body, at most [`SAID_CHARS_MAX`] characters.
    #[serde(default)]
    pub said: String,
    /// The door's own refusal, when the answer carries the door's refusal
    /// header (`tenir-door-refusal`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub door: Option<String>,
    /// Whose answer it is, as the Job read it when it came ([`classify`]):
    /// what the judge reads, never the words. A line from a Job that wrote
    /// none, or one this release does not read, tells nothing.
    #[serde(default)]
    pub class: Class,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// What the trial's Job saw, as it prints it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Seen {
    /// The answers, in order.
    #[serde(default)]
    pub answers: Vec<Answer>,
    /// The status of the `DELETE` that ended the session, when it was sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<u16>,
    /// What stopped the Job before it could ask, when something did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Whether the line was cut to fit the container's termination
    /// message: what the answers said, never their status or time.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
}

/// The most bytes of a container's termination message that Kubernetes
/// keeps, where the trial's Job writes its line for the keeper to read
/// from the pod's status.
pub const TERMINATION_BYTES_MAX: usize = 4096;

/// The line the Job writes to its termination message: [`line()`], within
/// [`TERMINATION_BYTES_MAX`]. Where it would not fit, what each answer said
/// is cut, to 100 characters and then to nothing, and the line says it was
/// cut: every answer's status and time stay, and so does the start the
/// keeper reads from them.
pub fn line_within(seen: &Seen) -> String {
    line(&fitted(seen))
}

/// What the Job saw, cut as [`line_within`] cuts it to fit.
fn fitted(seen: &Seen) -> Seen {
    let mut seen = seen.clone();
    if let Some(error) = &mut seen.error {
        *error = error.chars().take(SAID_CHARS_MAX).collect();
    }
    for keep in [None, Some(100), Some(0)] {
        if let Some(keep) = keep {
            seen.cut = true;
            for answer in &mut seen.answers {
                answer.said = answer.said.chars().take(keep).collect();
                answer.door = answer.door.take().map(|d| d.chars().take(40).collect());
            }
        }
        if line(&seen).len() <= TERMINATION_BYTES_MAX {
            return seen;
        }
    }
    seen
}

/// The line the Job prints.
pub fn line(seen: &Seen) -> String {
    format!(
        "{RESULT_PREFIX}{}",
        serde_json::to_string(seen).unwrap_or_else(|e| unreachable!("a result is JSON: {e}"))
    )
}

/// The Job's last line that reads as its result, from its container's
/// termination message, or a log.
pub fn read(log: &str) -> Option<Seen> {
    log.lines()
        .rev()
        .filter(|l| l.chars().count() <= LINE_CHARS_MAX)
        .find_map(|l| serde_json::from_str(l.trim().strip_prefix(RESULT_PREFIX)?).ok())
        .map(|mut seen: Seen| {
            seen.answers.truncate(ANSWERS_MAX);
            for answer in &mut seen.answers {
                answer.said = answer.said.chars().take(SAID_CHARS_MAX).collect();
            }
            seen
        })
}

/// How long Agent Substrate's wakeup probe asks the ready path before it
/// gives up on a session, as the renderer writes it into every agent's
/// template: a failed resume blames the image only once the probe had that
/// long.
pub const PROBE_SECONDS: u64 = tenir_packs::render::agent::WAKEUP_SECONDS as u64;

/// The first words of a refusal of an agent whose session never came up:
/// the router said its resume failed.
pub const NEVER_CAME_UP: &str = "The agent's session never came up";
/// The first words of what a trial says, telling nothing, of an agent that
/// did not answer in the time its start had.
pub const NO_ANSWER: &str = "The agent did not answer within";

/// What Agent Substrate asks of an agent before it sends a session a
/// request, as the refusal of a session that never came up says it.
pub fn probe_words(ready: &str) -> String {
    format!(
        "Agent Substrate asks `GET` {} on port 80, with `PORT=80` set, before it sends the session a request",
        shown(ready)
    )
}

/// What the trial found.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// The agent is not proposed as it stands: its ready path answered
    /// other than 200, or its session never came up. Why, with what was
    /// seen.
    Refused(String),
    /// The agent's ready path answered 200, with the start measured or why
    /// none was. It is proposed.
    Answered(Start),
    /// The trial tells nothing of the image: why, in a sentence true to what
    /// was seen. `tried` is false where no request reached the agent.
    TellsNothing { why: String, tried: bool },
}

/// The CPU limit, in millicores, at which a start measured at `start_ms`
/// under `cpu` is expected to take [`RESUME_LIMIT_SECONDS`]: the start's
/// CPU-seconds, its time times the limit it ran under, over that many
/// seconds, rounded up to a tenth of a CPU. A start is the image's own work
/// throttled by the limit (on a real Agent Substrate: 8.4 s at 250m, 4.2 s at 500m, 2.1 s at one
/// CPU). The sandbox's restore of 0.15 to 0.3 seconds does not shrink with
/// more CPU and is counted as if it did, and so is any pull of the image the
/// start included, which no CPU shortens: what the card advises is an
/// estimate, a little more than the image needs, never less.
pub fn cpu_for_limit(start_ms: u64, cpu: &Quantity) -> u64 {
    let work = u128::from(start_ms) * cpu.millis();
    let limit = u128::from(RESUME_LIMIT_SECONDS) * 1000;
    let needed = work.div_ceil(limit);
    let tenth = needed.div_ceil(100) * 100;
    u64::try_from(tenth.max(100)).unwrap_or(u64::MAX)
}

/// The `resumeWithin` a draft proposes from a measured start: half as long
/// again as the start, in whole seconds, at least one and at most
/// [`RESUME_LIMIT_SECONDS`]. The half is for a start that runs slower than
/// the trial's: the same image moved by up to a factor of two between runs
/// on the same runner.
pub fn proposed_resume(start_ms: u64) -> u64 {
    (start_ms.saturating_mul(3) / 2)
        .div_ceil(1000)
        .clamp(1, RESUME_LIMIT_SECONDS)
}

/// Seconds, as the card says them: one decimal.
pub fn seconds(ms: u64) -> String {
    format!("{}.{} s", ms / 1000, (ms % 1000) / 100)
}

/// A quantity of millicores as the record writes a CPU: `300m`, or `2` for
/// whole CPUs.
pub fn cpu_words(millis: u64) -> String {
    if millis.is_multiple_of(1000) {
        format!("{}", millis / 1000)
    } else {
        format!("{millis}m")
    }
}

/// The start a start measured at `ran_cpu` is expected to take at
/// `declared_cpu`: its CPU-seconds over the declared CPU, rounded up to a
/// millisecond. A start is the image's own work throttled by the limit.
pub fn expected_start(start_ms: u64, ran_cpu: &Quantity, declared_cpu: &Quantity) -> u64 {
    let declared = declared_cpu.millis().max(1);
    let work = u128::from(start_ms) * ran_cpu.millis();
    u64::try_from(work.div_ceil(declared)).unwrap_or(u64::MAX)
}

pub(crate) fn exposed_words(exposed: &[String]) -> String {
    if exposed.is_empty() || exposed.iter().any(|p| p.starts_with("80/") || p == "80") {
        return String::new();
    }
    let ports: Vec<String> = exposed.iter().map(|p| shown(p)).collect();
    format!(
        " The image exposes {}, not port 80.",
        crate::build::and_list(&ports)
    )
}

/// What an owner does with a refused draft, said under the reason.
pub const WHAT_NEXT: &str = "Change the image so that it listens on `$PORT`, which Agent Substrate sets to 80, and answers 200 on its ready path once it can take requests, within the wakeup probe's 30 seconds of starting. Then push to this pull request: Tenir stages the image again, runs the trial again, and drafts it when it holds. Nothing of this trial is left on the platform.";

/// The size a trial runs at: the charter's draft allocation, whatever the
/// declaration asks, since no person approved it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Size {
    pub cpu: Quantity,
    pub memory: Quantity,
}

/// A trial's entry, with what the declaration names that the trial leaves
/// out.
#[derive(Debug, Clone, PartialEq)]
pub struct Tried {
    pub entry: PlacedAgent,
    /// The declared hosts outside what the charter lets the team reach: not
    /// reachable in the trial.
    pub outside: Vec<Host>,
}

/// The entry of a trial for the draft of `workload` on the declaration
/// `number`. No person approved it, so it runs small and closed: one session
/// at most and one at once, at the charter's draft allocation whatever the
/// declaration asks for CPU, memory or `atOnce`; no model credential; no
/// caller, so nothing reaches it but the candidate route; of the hosts its
/// owner named, only those the charter already lets the team reach; no
/// repository and no other agent. It keeps the draft's image, ready path,
/// kept directories and times. `declared` is the owner's own file, whose
/// hosts alone the trial may get. Where the charter names no registry, no
/// trial is placed: the draft's image was not staged.
pub fn entry(
    workload: &WorkloadRef,
    draft: &Workload,
    declared: &Workload,
    number: u64,
    charter: &Charter,
) -> Result<Tried, String> {
    let size = charter
        .draft_allocation()
        .ok_or(not_tried::NO_DRAFT_ALLOCATION)?;
    // The gate refuses a trial's entry on a cluster whose charter names no
    // registry: its image would come from wherever its owner keeps it.
    if charter.registry().is_none() {
        return Err(not_tried::NO_REGISTRY.into());
    }
    let allowed = charter.reach.get(&workload.team);
    let (hosts, outside): (Vec<Host>, Vec<Host>) = declared
        .reach
        .hosts
        .iter()
        .cloned()
        .partition(|h| allowed.is_some_and(|r| r.hosts.contains(h)));
    let mut form = draft.clone();
    form.reach = WorkloadReach {
        hosts,
        ..WorkloadReach::default()
    };
    if let Some(serve) = form.serve.as_mut() {
        serve.callers = Vec::new();
        serve.tenants_from = Vec::new();
        serve.move_everyone = false;
        let expire = serve.sessions.as_ref().and_then(|s| s.expire_after.clone());
        serve.sessions = Some(Sessions {
            max: Some(1),
            expire_after: expire,
        });
    }
    form.allocation = Some(WorkloadAllocation {
        cpu: size.cpu.clone(),
        memory: size.memory.clone(),
        at_once: 1,
    });
    // The door's answer time on the candidate route is the entry's
    // answerWithin: at least TRIAL_ANSWER_LEAST_SECONDS, so that the door's
    // timeout does not cut the router's holds (9 s for a resume, 5 s for
    // room) whatever the draft says.
    if let Some(serve) = form.serve.as_mut()
        && serve
            .answer_within
            .as_ref()
            .is_some_and(|a| a.seconds() < TRIAL_ANSWER_LEAST_SECONDS)
    {
        serve.answer_within = Duration::parse(&format!("{TRIAL_ANSWER_LEAST_SECONDS}s")).ok();
    }
    // The gate takes a resume time of at most 8 s; the trial measures it.
    if let Some(serve) = form.serve.as_mut()
        && serve.resume_within.is_none()
    {
        serve.resume_within = Duration::parse(&format!("{RESUME_LIMIT_SECONDS}s")).ok();
    }
    let mut entry = PlacedAgent::of(workload, &form, None)?;
    entry.trial = Some(number);
    Ok(Tried { entry, outside })
}

/// The least answer time a trial's entry gives its candidate route, in
/// seconds: more than the router's own holds of a request, 9 seconds for a
/// resume and 5 for room, so that the door's timeout never cuts one.
pub const TRIAL_ANSWER_LEAST_SECONDS: u64 = 10;

/// The path of the draft version's candidate route on the door, without
/// its host: `/<team>/<agent>/_candidate/<version>`.
pub fn candidate_path(workload: &WorkloadRef, version: &Name) -> String {
    format!(
        "/{}/{}/{}/{version}",
        workload.team,
        workload.name,
        tenir_packs::render::door::CANDIDATE
    )
}

/// What a trial came to, as its card says it.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Its ready path answered 200: the cold start measured at the size it
    /// ran at, or why none was.
    Passed(Start),
    /// It ran, or began to, and tells nothing of the image: why.
    TellsNothing(String),
    /// It did not run: why, in plain words.
    NotTried(String),
    /// Its Job never got past the door and the session driver: why, with
    /// what they said last. The image did not run for it, and none of the
    /// conditions of a trial is why.
    NotReached(String),
}

/// The words before every reason a trial was not run.
pub const NOT_TRIED: &str = "not tried";

/// The words after a reason a trial was not run, on the card.
pub const NOT_TRIED_RULE: &str =
    "Tenir tries an image before its card only where the trial needs nothing a person must approve";

/// Why a declared image was not tried, as the card says it: one sentence
/// for each condition the trial needs. The keeper writes them, and readers
/// of the card, such as the suite, take them from here.
pub mod not_tried {
    use tenir_record::Name;

    /// The cluster has no platform file yet.
    pub const NO_PLATFORM: &str =
        "the cluster has no platform for agents yet, and an open declaration asks ops for none";
    /// The charter does not allow agents.
    pub const NO_AGENTS: &str = "the charter does not allow agents (mayRun has no type agent)";
    /// The platform for agents waits for a change, or a part of it is not
    /// installed: what follows says which.
    pub const PLATFORM_NOT_BUILT: &str = "the platform for agents is not built as it stands";
    /// The charter lets Tenir place no draft version alone: what follows
    /// says what needs ops.
    pub const NOT_ALONE: &str = "the charter does not let Tenir place its draft version alone";
    /// The charter has no draft allocation.
    pub const NO_DRAFT_ALLOCATION: &str =
        "the charter has no draft allocation, the size a trial that no person approved runs at";
    /// The gate refuses the trial's entry: what follows says why, in the
    /// gate's words.
    pub const GATE_REFUSES: &str = "the gate refuses its draft version";
    /// The charter names no registry, where a trial's image is staged.
    pub const NO_REGISTRY: &str = "the charter names no registry, and a trial that no person approved runs only an image Tenir staged there";

    /// `team` has no agent placed, so its objects are not on the cluster.
    pub fn team_has_no_agent(team: &Name) -> String {
        format!(
            "{team} has no agent placed yet, so its session driver and its trial account are not on the cluster, and a trial would bring them"
        )
    }
}

/// The first words of a refusal of `workload`'s image on its declaration.
pub fn refusal_head(workload: &WorkloadRef) -> String {
    format!("Tenir does not propose `{workload}` as it stands")
}

/// The refusal of `workload`'s image on its declaration, for `why`, as
/// [`judge`] says it: what Tenir posts, before its mark.
pub fn refusal_text(workload: &WorkloadRef, why: &str) -> String {
    format!(
        "{}. It ran the image once, as one session of a draft version that serves nobody, and:\n\n{why}\n\n{WHAT_NEXT}",
        refusal_head(workload)
    )
}

/// The start of the mark a card carries of the trial that ran for it.
const RUN_MARK: &str = "<!-- tenir:trial-run ";

/// What the mark of a trial that ran says, besides its run's key.
#[derive(Serialize, Deserialize)]
struct RunMark {
    at: String,
    seen: Seen,
}

/// The line a card carries of a trial whose ready path answered 200 with a
/// start measured on a clean line, the only trial carried: its run's key,
/// when it ran, and what its Job saw, the measurement, never the verdict. A
/// later card of the same run's key carries it, runs no new trial, and says
/// again what its start comes to against the declaration as it stands
/// ([`earlier_run`]). What the agent said passes Tenir's secret filter and
/// is cut as the Job's own line is.
pub fn run_mark(run: &crate::draft::TrialRun) -> String {
    let mut seen = run.seen.clone();
    for answer in &mut seen.answers {
        answer.said = tenir_secrets::filter(&answer.said).text;
    }
    if let Some(error) = &mut seen.error {
        *error = tenir_secrets::filter(error).text;
    }
    let json = serde_json::to_string(&RunMark {
        at: run.at.clone(),
        seen: fitted(&seen),
    })
    .unwrap_or_else(|e| unreachable!("a mark is JSON: {e}"));
    // No `-` in the mark's JSON, written as JSON's own escape, so that
    // nothing in it closes the comment.
    format!(
        "{RUN_MARK}{} {} -->",
        run.hash,
        json.replace('-', "\\u002d")
    )
}

/// What the Job of the run `key` saw, and when it ran, from a card's mark
/// of it ([`run_mark`]).
pub fn earlier_run(body: &str, key: &str) -> Option<(Seen, String)> {
    body.lines().find_map(|line| {
        let rest = line.trim().strip_prefix(RUN_MARK)?.strip_suffix(" -->")?;
        let (marked, json) = rest.split_once(' ')?;
        if marked != key {
            return None;
        }
        let mark: RunMark = serde_json::from_str(json).ok()?;
        mark.at.parse::<jiff::Timestamp>().ok()?;
        Some((mark.seen, mark.at))
    })
}

/// Whether a comment carries the mark of a trial that ran.
pub fn has_run_mark(body: &str) -> bool {
    body.lines().any(|l| l.trim().starts_with(RUN_MARK))
}

/// What a card that carries a trial says of it: when it ran, and that what
/// its start comes to is said again.
pub fn carried_words(at: &str) -> String {
    format!(
        "this trial ran at {at}, for an earlier card of this pull request, and is not run again: the image, its ready path and what the trial runs with are the same, and what its start comes to is said again against the declaration as it stands"
    )
}

/// What the card says of a ready path that answered 200 in the trial.
pub fn answered_words(ready: &str) -> String {
    format!("{ready} answered 200 on port 80 with PORT=80 set (measured)")
}

/// What the card says of a start measured on a clean line.
pub fn start_words(start_ms: u64) -> String {
    format!(
        "cold start {}, one sample, from the first request that reached the agent to its answer",
        seconds(start_ms)
    )
}

/// What the card says beside every measured start: the image was just
/// staged, so the worker most likely pulled it for this start.
pub const PULL_WORDS: &str =
    "it may include the image's pull on that worker: Tenir cannot tell the two apart";

/// What the card says of a trial that gave no measured start: no mark is
/// carried, and the next card runs the trial again.
pub const RUN_AGAIN: &str = "the next card of this declaration runs the trial again";

/// What the card says of a start that comes to more than a resume may take
/// at the declared CPU.
pub fn over_the_limit() -> String {
    format!("over the {RESUME_LIMIT_SECONDS} s a resume of a session may take")
}

/// What a card that says "not tried" says of when the image is tried.
pub const TRIED_AFTER: &str =
    "the image is tried after its acceptance, at its accepted size, before it serves callers";

/// What a card with a trial says of the trial after its acceptance.
pub const TRIED_ONCE_MORE: &str =
    "once accepted, it is tried once more, at its accepted size, before it serves callers";

/// What the card says of the trial, on its `Trial run:` line.
pub fn card_line(trial: &crate::draft::Trialled, team: &Name, ready: &str) -> String {
    let (ran, declared) = (&trial.ran, &trial.declared);
    let at = format!(
        "at the draft allocation of {} CPU and {}, the size a trial runs at before anyone approves it",
        ran.cpu, ran.memory
    );
    let mut out = match &trial.outcome {
        Outcome::NotTried(why) => {
            return format!(
                "{NOT_TRIED}: {why}. {NOT_TRIED_RULE}: the platform for agents built, the team's objects on the cluster, the charter letting Tenir place the trial alone, and room for one session in the worker pool as it is. Instead, {TRIED_AFTER}"
            );
        }
        Outcome::NotReached(why) => {
            return format!("{NOT_TRIED}: {why}; {RUN_AGAIN}; {TRIED_AFTER}");
        }
        Outcome::TellsNothing(why) => format!(
            "tried once, {at}, and it tells nothing of the image: {}; {RUN_AGAIN}",
            why.trim_end_matches('.')
        ),
        Outcome::Passed(Start::NotMeasured(why)) => format!(
            "tried once, as one session of a draft version through the door's candidate route, {at} (you declared {} CPU and {}): {} · cold start: not measured, since {}; {RUN_AGAIN} · CPU time and peak memory: not measured, Agent Substrate reports none Tenir reads · hosts refused: not measured",
            declared.cpu,
            declared.memory,
            answered_words(ready),
            why.trim_end_matches('.')
        ),
        Outcome::Passed(Start::Measured(start_ms)) => {
            let mut out = format!(
                "tried once, as one session of a draft version through the door's candidate route, {at} (you declared {} CPU and {}): {} · {}; {PULL_WORDS}",
                declared.cpu,
                declared.memory,
                answered_words(ready),
                start_words(*start_ms)
            );
            let expected = expected_start(*start_ms, &ran.cpu, &declared.cpu);
            if expected > RESUME_LIMIT_SECONDS * 1000 {
                // Over what a resume may take: said, and no refusal, since
                // the start may include the pull.
                let _ = write!(
                    out,
                    " · about {} at your {} CPU, by its CPU-seconds, which counts any pull as start: {}; raise allocation.cpu to {} or more, or make the image start sooner. Tenir proposes it all the same",
                    seconds(expected),
                    declared.cpu,
                    over_the_limit(),
                    cpu_words(cpu_for_limit(*start_ms, &ran.cpu))
                );
            } else if declared.cpu > ran.cpu {
                let _ = write!(
                    out,
                    " · at your {} CPU the start should take less, about {}, by its CPU-seconds",
                    declared.cpu,
                    seconds(expected)
                );
            } else if declared.cpu < ran.cpu {
                let _ = write!(
                    out,
                    " · at your {} CPU the start should take longer, about {}, by its CPU-seconds",
                    declared.cpu,
                    seconds(expected)
                );
            }
            if declared.memory < ran.memory {
                let _ = write!(
                    out,
                    " · it ran with {} of memory, more than your {}: whether it starts within {} is not shown",
                    ran.memory, declared.memory, declared.memory
                );
            }
            out.push_str(" · CPU time and peak memory: not measured, Agent Substrate reports none Tenir reads · hosts refused: not measured");
            out
        }
    };
    if let Some(run) = trial.run.as_ref().filter(|r| r.carried) {
        let _ = write!(out, " · {}", carried_words(&run.at));
    }
    let _ = write!(out, " · {TRIED_ONCE_MORE}");
    if !trial.outside.is_empty() {
        let hosts: Vec<String> = trial.outside.iter().map(|h| shown(h.as_str())).collect();
        let _ = write!(
            out,
            " · {}: declared, but outside what the charter lets {team} reach, so not reachable in the trial",
            crate::build::and_list(&hosts)
        );
    }
    out
}

/// The label of an agent's trial Job: the declaration's pull request.
pub const JOB_LABEL: &str = crate::trial::DECLARATION_LABEL;

/// The arguments of `tenir agent-trial` that the trial's Job runs.
pub fn job_args(url: &str, ready: &str) -> Vec<String> {
    vec![
        "agent-trial".into(),
        "--url".into(),
        url.into(),
        "--ready".into(),
        ready.into(),
        "--within-seconds".into(),
        START_WITHIN_SECONDS.to_string(),
    ]
}

/// Where the trial's pod mounts its token for the door and the trust bundle
/// of the door's certificate: the command's defaults.
const DOOR_DIR: &str = "/var/run/secrets/tenir-door";
const CA_DIR: &str = "/run/tenir-door-ca";
/// The signer of the door's serving certificate (as the session driver's).
const SERVICEDNS_SIGNER: &str = tenir_packs::render::session_driver::TRIAL_CA_SIGNER;

/// What a trial's Job is made from.
pub struct TrialJob<'a> {
    pub workload: &'a WorkloadRef,
    /// The declaration's pull request.
    pub number: u64,
    /// Tenir's own image, which the Job runs.
    pub tenir_image: &'a str,
    /// The draft version's name, which its candidate route names.
    pub version: &'a Name,
    pub ready: &'a str,
    /// Whether the agent serves per tenant: the Job then names no session,
    /// so the trial account is its own tenant on the candidate route. A
    /// declared agent's draft version and an agent tried before it first
    /// serves are rendered per session; only a new version beside an agent
    /// that serves per tenant keeps that `per`.
    pub per_tenant: bool,
}

/// The trial's Job: in the team's runs namespace, under the team's trial
/// account, which holds no right in Kubernetes and calls the door as a
/// caller. Its pod mounts nothing but a token
/// for the door's audience, with the default life the door takes, and the
/// trust bundle of the door's certificate. It is never tried again: a
/// failed trial is the keeper's to say.
pub fn job(spec: &TrialJob<'_>) -> k8s_openapi::api::batch::v1::Job {
    use serde_json::json;
    let namespace = tenir_record::agent::runs_namespace(&spec.workload.team);
    let labels = json!({
        "app.kubernetes.io/managed-by": "tenir",
        JOB_LABEL: spec.number.to_string(),
        "tenir.dev/job": "agent-trial",
        "tenir.dev/team": spec.workload.team.as_str(),
    });
    let url = format!(
        "https://{}{}",
        tenir_packs::render::door::HOST,
        candidate_path(spec.workload, spec.version)
    );
    let mut args = job_args(&url, spec.ready);
    if spec.per_tenant {
        args.push(tenir_packs::render::session_driver::TRIAL_PER_TENANT.to_owned());
    }
    serde_json::from_value(json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "generateName": format!("tenir-trial-{}-", spec.number),
            "namespace": namespace,
            "labels": labels,
        },
        "spec": {
            "backoffLimit": 0,
            "activeDeadlineSeconds": JOB_DEADLINE_SECONDS,
            "ttlSecondsAfterFinished": 3600,
            "template": {
                "metadata": { "labels": labels },
                "spec": {
                    "serviceAccountName": tenir_record::agent::TRIAL_ACCOUNT,
                    "automountServiceAccountToken": false,
                    "restartPolicy": "Never",
                    "enableServiceLinks": false,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 10001,
                        "runAsGroup": 10001,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "containers": [{
                        "name": "agent-trial",
                        "image": spec.tenir_image,
                        "args": args,
                        "resources": {
                            "requests": { "cpu": format!("{TRIAL_CPU_M}m"), "memory": format!("{TRIAL_MEMORY_MI}Mi") },
                            "limits": { "memory": format!("{TRIAL_MEMORY_MI}Mi") },
                        },
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [
                            { "name": "door", "mountPath": DOOR_DIR, "readOnly": true },
                            { "name": "door-ca", "mountPath": CA_DIR, "readOnly": true },
                        ],
                    }],
                    "volumes": [
                        { "name": "door", "projected": { "sources": [
                            { "serviceAccountToken": {
                                "audience": tenir_packs::render::door::AUDIENCE,
                                "expirationSeconds": tenir_packs::render::session_driver::TRIAL_TOKEN_SECONDS,
                                "path": "token",
                            } },
                        ] } },
                        { "name": "door-ca", "projected": { "sources": [
                            { "clusterTrustBundle": {
                                "signerName": SERVICEDNS_SIGNER,
                                "labelSelector": { "matchLabels": { "podcert.ate.dev/canarying": "live" } },
                                "path": "ca.crt",
                            } },
                        ] } },
                    ],
                },
            },
        },
    }))
    .unwrap_or_else(|e| unreachable!("the trial Job's template is a Job: {e}"))
}

/// What a trial's pod asks for, and may use: the team's quota counts it
/// beside its session driver's pods.
pub const TRIAL_CPU_M: u64 = tenir_packs::render::session_driver::TRIAL_CPU_M;
pub const TRIAL_MEMORY_MI: u64 = tenir_packs::render::session_driver::TRIAL_MEMORY_MI;

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(status: u16, after_ms: u64, said: &str) -> Answer {
        Answer {
            status,
            after_ms,
            sent_ms: 0,
            said: said.into(),
            door: None,
            // A 200 here is the agent's own, as the door marks it.
            class: classify(status, said, None, status == 200),
        }
    }

    fn cpu(text: &str) -> Quantity {
        Quantity::parse(text).unwrap()
    }

    /// A size of `cpu` and 2Gi.
    fn at(text: &str) -> Size {
        Size {
            cpu: cpu(text),
            memory: cpu("2Gi"),
        }
    }

    /// The keeper's own trial Job is inside every rule of the guard on its
    /// right: what each rule reads, held here against the Job it makes.
    #[test]
    fn the_keeper_s_own_trial_job_is_inside_the_guard() {
        use tenir_packs::render::session_driver as sd;
        let workload = WorkloadRef::parse("growth/notes").unwrap();
        let version = Name::new("v4be1a3c5").unwrap();
        let job = serde_json::to_value(job(&TrialJob {
            workload: &workload,
            number: 7,
            tenir_image: "ghcr.io/tenir-dev/tenir:0.8.2",
            version: &version,
            ready: "/healthz",
            per_tenant: false,
        }))
        .unwrap();
        let spec = &job["spec"];
        let pod = &spec["template"]["spec"];
        assert_eq!(
            pod["serviceAccountName"],
            tenir_record::agent::TRIAL_ACCOUNT
        );
        assert_eq!(pod["automountServiceAccountToken"], false);
        assert_eq!(pod["restartPolicy"], "Never");
        assert_eq!(spec["backoffLimit"], 0);
        assert!(spec["activeDeadlineSeconds"].as_u64().unwrap() <= sd::TRIAL_DEADLINE_SECONDS);
        for absent in ["parallelism", "completions", "manualSelector", "selector"] {
            assert!(spec.get(absent).is_none(), "{absent}");
        }
        for absent in [
            "initContainers",
            "ephemeralContainers",
            "hostNetwork",
            "nodeName",
            "tolerations",
            "priorityClassName",
            "runtimeClassName",
            "hostAliases",
            "dnsConfig",
            "dnsPolicy",
            "nodeSelector",
            "affinity",
            "hostUsers",
        ] {
            assert!(pod.get(absent).is_none(), "{absent}");
        }
        for absent in ["managedBy", "suspend", "podFailurePolicy"] {
            assert!(spec.get(absent).is_none(), "{absent}");
        }
        // The pod's security context is the one the guard asks for, and
        // nothing beside it.
        let mut security: Vec<&String> =
            pod["securityContext"].as_object().unwrap().keys().collect();
        security.sort();
        assert_eq!(
            security,
            ["runAsGroup", "runAsNonRoot", "runAsUser", "seccompProfile"]
        );
        assert_eq!(pod["securityContext"]["runAsUser"], 10001);
        assert_eq!(
            pod["securityContext"]["seccompProfile"]["type"],
            "RuntimeDefault"
        );
        // The container's security context only drops what the pod's
        // allows: it sets no user, group or seccomp profile of its own.
        let mut container: Vec<&String> = pod["containers"][0]["securityContext"]
            .as_object()
            .unwrap()
            .keys()
            .collect();
        container.sort();
        assert_eq!(
            container,
            [
                "allowPrivilegeEscalation",
                "capabilities",
                "readOnlyRootFilesystem"
            ]
        );
        assert_eq!(
            pod["containers"][0]["securityContext"]["allowPrivilegeEscalation"],
            false
        );
        assert!(
            pod["containers"][0]["securityContext"]["capabilities"]
                .get("add")
                .is_none()
        );
        let bundle = &pod["volumes"][1]["projected"]["sources"][0]["clusterTrustBundle"];
        assert_eq!(bundle["signerName"], sd::TRIAL_CA_SIGNER);
        assert!(bundle.get("name").is_none());
        let containers = pod["containers"].as_array().unwrap();
        assert_eq!(containers.len(), 1);
        let c = &containers[0];
        for absent in [
            "command",
            "workingDir",
            "env",
            "envFrom",
            "lifecycle",
            "livenessProbe",
            "readinessProbe",
            "startupProbe",
            "ports",
        ] {
            assert!(c.get(absent).is_none(), "{absent}");
        }
        let args: Vec<&str> = c["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap())
            .collect();
        assert_eq!(args.len(), 7);
        assert_eq!(
            [args[0], args[1], args[3], args[5]],
            ["agent-trial", "--url", "--ready", "--within-seconds"]
        );
        let url = regex::Regex::new(&sd::trial_url_pattern(&workload.team)).unwrap();
        assert!(url.is_match(args[2]), "{}", args[2]);
        assert!(!url.is_match(&args[2].replace("/growth/", "/claims/")));
        assert!(!url.is_match(&args[2].replace("/_candidate/", "/")));
        let ready = regex::Regex::new(sd::TRIAL_READY_PATTERN).unwrap();
        let dots = regex::Regex::new(sd::TRIAL_DOT_SEGMENT).unwrap();
        assert!(ready.is_match(args[4]) && !dots.is_match(args[4]));
        for bad in ["/../x", "/a/./b", "/%2e%2e/x", "/x?y=1", "/x#y", "/a\\b"] {
            assert!(!ready.is_match(bad) || dots.is_match(bad), "{bad}");
        }
        assert!(regex::Regex::new("^[0-9]{1,3}$").unwrap().is_match(args[6]));
        let token = &pod["volumes"][0]["projected"]["sources"][0]["serviceAccountToken"];
        assert!(token["expirationSeconds"].as_u64().unwrap() <= sd::TRIAL_TOKEN_SECONDS);
        for at in [
            &job["metadata"]["labels"],
            &spec["template"]["metadata"]["labels"],
        ] {
            let keys: Vec<&String> = at.as_object().unwrap().keys().collect();
            assert_eq!(keys.len(), 4, "{keys:?}");
        }
        assert!(spec["template"]["metadata"].get("annotations").is_none());
    }

    #[test]
    fn the_cpu_for_eight_seconds_is_the_start_s_cpu_seconds_over_eight_rounded_up() {
        // A start seen on a real cluster: 8.4 s at 250m is 2.1 CPU-seconds,
        // 263m for 8 s.
        assert_eq!(cpu_for_limit(8_430, &cpu("250m")), 300);
        // 12 s at one CPU: 1.5 CPU.
        assert_eq!(cpu_for_limit(12_000, &cpu("1")), 1500);
        // Never below a tenth.
        assert_eq!(cpu_for_limit(10, &cpu("100m")), 100);
        assert_eq!(cpu_words(1500), "1500m");
        assert_eq!(cpu_words(2000), "2");
    }

    #[test]
    fn resume_within_is_proposed_half_again_as_the_start_within_one_and_eight_seconds() {
        assert_eq!(proposed_resume(2_140), 4);
        assert_eq!(proposed_resume(400), 1);
        assert_eq!(proposed_resume(7_900), 8);
    }

    /// A card carries what its trial found, and when it ran, in a mark that
    /// a card made again reads back for the same entry alone.
    #[test]
    fn the_card_s_mark_of_its_trial_reads_back_for_the_same_entry() {
        let run = |said: &str, carried: bool| crate::draft::TrialRun {
            hash: "a1b2c3d4e5f6".into(),
            at: "2026-12-14T20:35:43Z".into(),
            carried,
            seen: Seen {
                answers: vec![answer(200, 1_303, said)],
                ended: Some(204),
                error: None,
                cut: false,
            },
        };
        let mark = run_mark(&run("ok", false));
        // The comment's own two dashes, at its start and its end, alone.
        assert_eq!(mark.matches("--").count(), 2, "{mark}");
        let body = format!("card\n{mark}\nmore");
        assert!(has_run_mark(&body));
        assert_eq!(
            earlier_run(&body, "a1b2c3d4e5f6"),
            Some((run("ok", false).seen, "2026-12-14T20:35:43Z".into()))
        );
        assert_eq!(earlier_run(&body, "a1b2c3d4e5f7"), None);
        // What the agent said cannot close the comment, nor publish a
        // secret.
        let mark = run_mark(&run(
            "it said --> and\nmore ANTHROPIC_API_KEY=sk-ant-api03-Kx9mP2nQ8rT4vW7yZ3cF6hJ1lN5sA9bD2eG5kM8pR1tX4zB7",
            false,
        ));
        assert_eq!(mark.matches("-->").count(), 1, "{mark}");
        assert!(!mark.contains("Kx9mP2nQ8rT4"), "{mark}");
        let (seen, _) = earlier_run(&mark, "a1b2c3d4e5f6").unwrap();
        assert!(
            seen.answers[0].said.starts_with("it said --> and\nmore"),
            "{seen:?}"
        );
        // The card made again says when the trial it carries ran, and that
        // what it measured is judged again.
        let carried = crate::draft::Trialled {
            run: Some(run("ok", true)),
            ..trialled(Outcome::Passed(Start::Measured(1_303)), "1", "1")
        };
        let line = card_line(&carried, &Name::new("growth").unwrap(), "/healthz");
        assert!(line.contains("cold start 1.3 s"), "{line}");
        assert!(
            line.contains(&carried_words("2026-12-14T20:35:43Z")),
            "{line}"
        );
        assert!(
            line.contains("said again against the declaration as it stands"),
            "{line}"
        );
    }

    fn trialled(outcome: Outcome, ran: &str, declared: &str) -> crate::draft::Trialled {
        crate::draft::Trialled {
            outcome,
            ran: at(ran),
            declared: at(declared),
            outside: vec![Host::parse("api.example.com").unwrap()],
            run: None,
        }
    }

    /// The card's words for each case: tried and passed, tried and failed,
    /// and not tried.
    #[test]
    fn the_card_says_the_size_the_trial_ran_at_beside_the_declared_one() {
        let team = Name::new("growth").unwrap();
        let passed = card_line(
            &trialled(Outcome::Passed(Start::Measured(2_000)), "1", "4"),
            &team,
            "/healthz",
        );
        assert!(passed.starts_with("tried once"), "{passed}");
        assert!(
            passed.contains("at the draft allocation of 1 CPU and 2Gi"),
            "{passed}"
        );
        assert!(passed.contains("you declared 4 CPU and 2Gi"), "{passed}");
        assert!(passed.contains("cold start 2.0 s, one sample"), "{passed}");
        assert!(passed.contains("should take less, about 0.5 s"), "{passed}");
        assert!(passed.contains(PULL_WORDS), "{passed}");
        assert!(
            passed.contains(
                "`api.example.com`: declared, but outside what the charter lets growth reach"
            ),
            "{passed}"
        );
        let slower = card_line(
            &trialled(Outcome::Passed(Start::Measured(2_000)), "1", "500m"),
            &team,
            "/healthz",
        );
        assert!(
            slower.contains("should take longer, about 4.0 s"),
            "{slower}"
        );
        let failed = card_line(
            &trialled(
                Outcome::TellsNothing("the door refused it".into()),
                "1",
                "1",
            ),
            &team,
            "/healthz",
        );
        assert!(
            failed.starts_with("tried once, at the draft allocation of 1 CPU and 2Gi"),
            "{failed}"
        );
        assert!(
            failed.contains("it tells nothing of the image: the door refused it"),
            "{failed}"
        );
        let not = card_line(
            &trialled(
                Outcome::NotTried("growth has no agent placed yet".into()),
                "1",
                "1",
            ),
            &team,
            "/healthz",
        );
        assert!(
            not.starts_with("not tried: growth has no agent placed yet."),
            "{not}"
        );
        assert!(not.contains("needs nothing a person must approve"), "{not}");
    }

    /// The line fits the container's termination message: what the answers
    /// said is cut, and the line says so, but every status and time stays,
    /// and so does the start the keeper reads.
    #[test]
    fn the_line_fits_the_termination_message_and_says_when_it_is_cut() {
        let mut answers: Vec<Answer> = (0..ANSWERS_MAX as u64 - 1)
            .map(|i| answer(503, 9_000 * (i + 1), &"still resuming ".repeat(20)))
            .collect();
        answers.push(answer(200, 200_000, &"y".repeat(SAID_CHARS_MAX)));
        let seen = Seen {
            answers,
            ended: Some(204),
            error: None,
            cut: false,
        };
        assert!(line(&seen).len() > TERMINATION_BYTES_MAX);
        let fitted = line_within(&seen);
        assert!(fitted.len() <= TERMINATION_BYTES_MAX, "{}", fitted.len());
        let back = read(&fitted).unwrap();
        assert!(back.cut);
        assert_eq!(back.answers.len(), ANSWERS_MAX);
        assert_eq!(measured_start(&back), Some(200_000));
        let small = Seen {
            answers: vec![answer(200, 1_400, "ok")],
            ..Seen::default()
        };
        assert!(!read(&line_within(&small)).unwrap().cut);
    }

    #[test]
    fn the_line_reads_back_bounded_and_nothing_else_reads_as_one() {
        let seen = Seen {
            answers: vec![answer(200, 10, &"x".repeat(SAID_CHARS_MAX + 50))],
            ended: Some(204),
            error: None,
            cut: false,
        };
        let log = format!("noise\n{}\n{RESULT_PREFIX}not json\n", line(&seen));
        let read = read(&log).unwrap();
        assert_eq!(read.answers[0].said.chars().count(), SAID_CHARS_MAX);
        assert_eq!(super::read("tenir-agent-trial: {"), None);
    }
}
