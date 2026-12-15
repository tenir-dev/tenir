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
//! session is still resuming, or the door or the session driver answers
//! in the agent's stead ([`whose`]), until the agent's answer comes or
//! [`START_WITHIN_SECONDS`] pass from the first request that reached it;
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
//!   the first request that went past the door and the driver to the first
//!   answer that is not the router's "still resuming", through the door, the driver's creation of the actor and the
//!   router's resume (a new session's first request is a resume, as a real
//!   Agent Substrate showed). A resume of a suspended session restarts the
//!   image the same way at `VOLUMES` fidelity, so this is the time `resumeWithin`
//!   promises.
//! - **Port 80 and the ready path.** The router sends a request only once
//!   Agent Substrate's wakeup probe, `GET` of the ready path on port 80 with
//!   `PORT=80` set, has answered (the agent's template). The trial then reads
//!   the ready path's own answer through the door, and it must be 200. An
//!   agent that never answers the probe ends crashed after the probe's 30
//!   seconds, and the driver answers that its session has crashed.
//! - **CPU time and peak memory: not measured.** Agent Substrate's API holds
//!   no usage records at Tenir's pin, and Tenir reads no worker's usage
//!   records for an agent's actor.
//! - **Refused hosts: not measured.** Tenir reads no report of the egress
//!   gateway's of a refused host.
//!
//! The rules ([`judge`]), at the size the trial ran at beside the size the
//! draft proposes:
//!
//! - an agent whose session crashed before it answered, or that did not
//!   answer within [`START_WITHIN_SECONDS`], is not proposed: it does not
//!   listen on port 80, its ready path does not answer, or it starts in more
//!   than the probe's 30 seconds. Where the trial ran with less CPU or memory
//!   than declared, that tells nothing of the image at its size, and is no
//!   refusal;
//! - an agent whose session never came up, which Agent Substrate's router
//!   says with its own 500 that the resume failed, is not proposed: its
//!   wakeup probe got no 200 before it gave up. An agent's own 500 on its
//!   ready path is its own answer;
//! - an agent whose ready path answers anything but 200 is not proposed;
//! - an agent whose cold start, taken to the declared CPU by its CPU-seconds
//!   ([`expected_start`]), is longer than
//!   [`tenir_record::agent::RESUME_LIMIT_SECONDS`] is not proposed, and the
//!   owner reads the CPU limit at which the trial expects it to hold
//!   ([`cpu_for_limit`]);
//! - an answer of the door's or the session driver's own, a route not
//!   served yet, a file not read yet, "try later", no driver, or a refusal
//!   of the caller, says nothing of the image ([`whose`]): the Job waits and
//!   asks again within its time, and a trial that never got past them did
//!   not try the image. One whose Job failed or ran out of time, and one
//!   whose line cannot be read, tell nothing of the image; one that found no
//!   worker with room did not try it. The card says so, and the trial is not
//!   run again for that head.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use tenir_record::Name;
use tenir_record::agent::RESUME_LIMIT_SECONDS;
use tenir_record::charter::Charter;
use tenir_record::platform::PlacedAgent;
use tenir_record::values::{Duration, Host, Quantity, WorkloadRef};
use tenir_record::workload::{Sessions, Workload, WorkloadAllocation, WorkloadReach};

use crate::draft::{shown, shown_within};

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

/// The most characters the Job keeps of each answer's body.
pub const SAID_CHARS_MAX: usize = 300;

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
    /// Milliseconds from the first request's sending to the sending of the
    /// first request that got past the door and the session driver, which
    /// the start is counted from, when one did: an answer neither of theirs,
    /// or a request that timed out while the router waited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reached_ms: Option<u64>,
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

/// The start a Job's line measured, as [`judge`] reads it: from the
/// sending of the first request that got past the door and the session
/// driver to the first answer that is neither theirs nor the router's
/// "still resuming" or "no worker has room".
pub fn measured_start(seen: &Seen) -> Option<u64> {
    let at = seen
        .answers
        .iter()
        .position(|a| !goes_on(a.status, &a.said, a.door.as_deref(), after(seen, a)))?;
    let reached = reached_ms(seen).unwrap_or(seen.answers[at].sent_ms);
    Some(seen.answers[at].after_ms.saturating_sub(reached))
}

/// When the first request that got past the door and the driver was sent:
/// the Job's own, or the first answer of neither of theirs in a line that
/// does not say it. A request they answered never reached the agent.
fn reached_ms(seen: &Seen) -> Option<u64> {
    seen.reached_ms.or_else(|| {
        seen.answers
            .iter()
            .find(|a| whose(a.status, &a.said, a.door.as_deref(), false).is_none())
            .map(|a| a.sent_ms)
    })
}

/// Whether the request of `answer` was sent after one had got past the
/// door and the driver.
fn after(seen: &Seen, answer: &Answer) -> bool {
    reached_ms(seen).is_some_and(|reached| reached < answer.sent_ms)
}

/// The first answer of the door's or the driver's own, among the first
/// `upto`, to a request sent after the one that reached Agent Substrate at
/// `reached`: one that falls inside the start.
fn theirs_after(seen: &Seen, reached: u64, upto: usize) -> Option<&Answer> {
    seen.answers[..upto].iter().find(|a| {
        a.sent_ms > reached && whose(a.status, &a.said, a.door.as_deref(), true).is_some()
    })
}

/// What a trial whose start an answer of the door's or the driver's fell
/// inside says: its measurement tells nothing.
fn inside_the_start(reached: u64, theirs: &Answer) -> Verdict {
    let who = match whose(theirs.status, &theirs.said, theirs.door.as_deref(), true) {
        Some(NotTheAgent::Driver) => "the team's session driver's own",
        _ => "the door's own",
    };
    let door = theirs
        .door
        .as_deref()
        .map_or_else(String::new, |d| format!(" ({})", shown_within(d, 40)));
    Verdict::Failed(format!(
        "Its measurement tells nothing: a request reached Agent Substrate {} after the first, and before the agent's own first answer came an answer that was {who}, {}{door}. A start counted across it could read shorter or longer than it was, so the trial tells nothing of the image, and a later trial may run.",
        seconds(reached),
        said(theirs)
    ))
}

/// What the Job does with an answer: waits on, or stops. It waits while
/// the router says the session still resumes or no worker has room, and
/// on every answer of the door's or the session driver's own: none of them
/// says anything of the image.
pub fn goes_on(status: u16, said: &str, door: Option<&str>, past: bool) -> bool {
    (door.is_none()
        && ((status == 503 && (resuming(said) || no_room(said))) || door_timeout(status, said)))
        || whose(status, said, door, past).is_some()
}

/// How long the Job waits before it asks again after this answer: at once
/// after the router's, which waited itself, and [`ASK_AGAIN_AFTER_SECONDS`]
/// after the door's or the driver's own.
pub fn ask_again_after(
    status: u16,
    said: &str,
    door: Option<&str>,
    past: bool,
) -> std::time::Duration {
    if whose(status, said, door, past).is_some() {
        std::time::Duration::from_secs(ASK_AGAIN_AFTER_SECONDS)
    } else {
        std::time::Duration::ZERO
    }
}

/// How long the Job waits before it asks again after an answer of the
/// door's or the session driver's own: long enough not to press on them,
/// short against a pass of the driver's.
pub const ASK_AGAIN_AFTER_SECONDS: u64 = 3;

/// Who answered in the agent's stead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotTheAgent {
    /// The door itself.
    Door,
    /// The team's session driver, through the door.
    Driver,
}

/// Whether an answer is the door's or the session driver's own, which says
/// nothing of the image: the door's refusal header, the door's own answers
/// for a route it does not hold, Envoy's own when the door reaches no
/// router, and every refusal and "try later" of the driver, by its words.
/// A session the driver says crashed is the image's, and is not among them.
/// `past` says whether an earlier request got past the door and the
/// driver: after one did, a connection the router says was terminated
/// before any answer ([`CONNECTION_TERMINATION`]) is the image's process
/// answering nothing, not the door reaching no router.
pub fn whose(status: u16, said: &str, door: Option<&str>, past: bool) -> Option<NotTheAgent> {
    use tenir_packs::render::door as d;
    if door.is_some() {
        return Some(NotTheAgent::Door);
    }
    let text = said.trim();
    let own = [
        d::NO_SUCH_AGENT_BODY,
        d::NO_SUCH_VERSION_BODY,
        d::DRIVER_CALL_BODY,
    ];
    if own.iter().any(|b| text == b.trim())
        || (status == 503
            && ENVOY_NO_ROUTER.iter().any(|w| text.starts_with(w))
            && !(past && text == CONNECTION_TERMINATION))
    {
        return Some(NotTheAgent::Door);
    }
    let driver_status = matches!(status, 400 | 403 | 404 | 405 | 429 | 500 | 501 | 503);
    (driver_status && !crashed(text) && DRIVER_WORDS.iter().any(|w| text.contains(w)))
        .then_some(NotTheAgent::Driver)
}

/// Envoy's own answers when the door reaches no router: no endpoint of the
/// router's Service, or none that took the connection. Envoy writes them
/// itself, before any upstream answered.
const ENVOY_NO_ROUTER: [&str; 2] = [
    "no healthy upstream",
    "upstream connect error or disconnect/reset before headers",
];

/// Envoy's words, with 503, for a connection reset before any answer's
/// headers: Agent Substrate's router answers so for a request whose
/// actor's process exited after its wakeup probe, or closed the connection
/// without answering (`tenir_sessions`' door, whose test holds the two
/// equal, saw it on a real Agent Substrate). The door, an Envoy too, can
/// say the same when it reaches no router, so it is the image's only once
/// a request has got past the door ([`whose`]).
pub const CONNECTION_TERMINATION: &str = "upstream connect error or disconnect/reset before headers. reset reason: connection termination";

/// The first words of a refusal of an agent whose session came up and
/// whose process then answered nothing.
pub const CAME_UP_THEN_NOTHING: &str =
    "The agent's session came up, then its process answered nothing";

/// The session driver's own words in its answers through the door: each
/// refusal and each "try later" of `tenir_sessions`, its `Refusal`,
/// `BadRequest` and `OpenError` and its door server's fixed sentences, which
/// a test of the `tenir` crate reads every one of. An agent's ready path
/// says none of them.
const DRIVER_WORDS: [&str; 26] = [
    // Every fixed sentence, a lease, a route of another team's, and an
    // agent the driver serves no file of.
    "session driver",
    "the door named no",
    "the door handed over",
    "the door's question carries no HTTP request",
    "the path is not under the",
    "is not a subject that",
    "is no workload's",
    "token does not say when it was issued",
    "token lives ",
    "the API server's token is bound to no pod",
    "is not among the callers of",
    "names a tenant of",
    "the team's scenario account calls",
    "the candidate route of",
    "the team's trial account calls",
    "Tenir-Session: name the session",
    " and takes no ",
    "is not a name for a session or tenant",
    "which is as many as its settings allow",
    ", its atOnce)",
    " has no version ",
    "is retiring: it opens no new session",
    "the version this agent gives new sessions cannot be used now",
    "there is no session of yours under this name to end",
    "is shared by every caller trusted to name it",
    "_tenir/session path takes DELETE alone",
];

/// Agent Substrate's router answers this while the session's start goes on
/// past its wait of 9 seconds.
fn resuming(said: &str) -> bool {
    said.contains("still resuming")
}

/// Envoy's own answer, 504, when the door's route gives up waiting on the
/// router: the agent's `answerWithin`, which an owner may set below the
/// router's 9 seconds, ran out while the session still resumed. The
/// request reached the router, and the start goes on: the Job asks again at
/// once, as after "still resuming".
fn door_timeout(status: u16, said: &str) -> bool {
    status == 504 && said.trim() == "upstream request timeout"
}

/// The router answers this when no worker has room for the session after 5
/// seconds.
fn no_room(said: &str) -> bool {
    said.contains("no worker has room")
}

/// The session crashed before it answered: the driver's words for a
/// crashed session, or the router's when Agent Substrate reads it crashed
/// as a real Agent Substrate says it.
fn crashed(said: &str) -> bool {
    said.contains("has crashed") || said.contains("ACTOR_STATE_CRASHED")
}

/// The start of Agent Substrate's router's own answer, with 500, when a
/// session's resume failed: its wakeup probe got no 200 before it gave up,
/// and the router answers the caller itself. These are the router's words
/// as a real Agent Substrate wrote them through the door in a run of the
/// suite's `agent-first`, for an image built to listen on 8080:
/// `500 error resuming actor growth/notes-8080--p5a17e4c05a7288ade5f6`. The
/// door's log tells the router's answer from the agent's by the router's
/// `x-envoy-upstream-service-time`, which the door does not pass on to a
/// caller; in the trial's Job, the status and these words are what there is.
const ROUTER_RESUME_FAILED: &str = "error resuming actor ";

/// How long Agent Substrate's wakeup probe asks the ready path before it
/// gives up on a session, as the renderer writes it into every agent's
/// template: a failed resume blames the image only once the probe had that
/// long.
pub const PROBE_SECONDS: u64 = tenir_packs::render::agent::WAKEUP_SECONDS as u64;

/// The router's own answer that the session's resume failed, as against an
/// agent's own 500 on its ready path.
fn resume_failed(status: u16, said: &str) -> bool {
    status == 500 && said.trim_start().starts_with(ROUTER_RESUME_FAILED)
}

/// The first words of a refusal of an agent whose session never came up:
/// the router said its resume failed.
pub const NEVER_CAME_UP: &str = "The agent's session never came up";
/// The first words of a refusal of an agent whose session crashed before
/// it answered.
pub const CRASHED_FIRST: &str = "The agent's session crashed before it answered";
/// The first words of a refusal of an agent that did not answer in time.
pub const NO_ANSWER: &str = "The agent did not answer within";

/// What Agent Substrate asks of an agent before it sends a session a
/// request, as each refusal for a start that never came says it.
pub fn probe_words(ready: &str) -> String {
    format!(
        "Agent Substrate asks `GET` {} on port 80, with `PORT=80` set, before it sends the session a request",
        shown(ready)
    )
}

/// What the trial found.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// The agent can be proposed: it started in `start_ms` at the size the
    /// trial ran at, and its ready path answered 200.
    Holds { start_ms: u64 },
    /// The agent is not proposed as it stands: why, with the measurement.
    Refused(String),
    /// The trial tells nothing of the image: why, for the owner or ops.
    Failed(String),
    /// No worker of the pool had room for the trial's one session: why. The
    /// image was not tried.
    NoRoom(String),
    /// Every answer was the door's or the session driver's own, never the
    /// agent's: why, with what they said last. The image was not tried.
    NotReached(String),
}

/// The CPU limit, in millicores, at which a start measured at `start_ms`
/// under `cpu` is expected to take [`RESUME_LIMIT_SECONDS`]: the start's
/// CPU-seconds, its time times the limit it ran under, over that many
/// seconds, rounded up to a tenth of a CPU. A start is the image's own work
/// throttled by the limit (on a real Agent Substrate: 8.4 s at 250m, 4.2 s at 500m, 2.1 s at one
/// CPU). The sandbox's restore of 0.15 to 0.3 seconds does not shrink with
/// more CPU and is counted as if it did, so the rule asks a little more than
/// it needs, never less.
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

/// What an answer said, as a card shows it.
fn said(answer: &Answer) -> String {
    let text = answer.said.trim();
    if text.is_empty() {
        format!("{}", answer.status)
    } else {
        format!(
            "{} {}",
            answer.status,
            shown_within(text, crate::draft::SHOWN_CHARS_MAX)
        )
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

/// What the trial found, from what the Job saw. `ready` is the ready path,
/// `ran` the size the session ran at, the charter's draft allocation,
/// `declared` the size the draft proposes, and `exposed` the ports the
/// image declares, which a refusal names. Where the trial ran with less CPU
/// or memory than declared, a crash or a start that never came tells
/// nothing of the image at the declared size, and is no refusal.
pub fn judge(seen: &Seen, ready: &str, ran: &Size, declared: &Size, exposed: &[String]) -> Verdict {
    if let Some(error) = &seen.error {
        return Verdict::Failed(format!(
            "The trial's Job could not ask the door: {}.",
            shown_within(error, SAID_CHARS_MAX)
        ));
    }
    let Some(first) = seen.answers.first() else {
        return Verdict::Failed("The trial's Job got no answer from the door.".into());
    };
    let raw_ready = ready;
    let ready = shown(ready);
    let smaller = ran.cpu < declared.cpu || ran.memory < declared.memory;
    let started = seen
        .answers
        .iter()
        .position(|a| !goes_on(a.status, &a.said, a.door.as_deref(), after(seen, a)));
    let reached = reached_ms(seen);
    let Some(at) = started else {
        let last = seen.answers.last().unwrap_or(first);
        // No request got past the door and the driver: the trial did not
        // reach the agent.
        if reached.is_none()
            && let Some(who) = whose(last.status, &last.said, last.door.as_deref(), false)
        {
            let who = match who {
                NotTheAgent::Door => "the door's own",
                NotTheAgent::Driver => "the team's session driver's own",
            };
            let door = last
                .door
                .as_deref()
                .map_or_else(String::new, |d| format!(" ({})", shown_within(d, 40)));
            return Verdict::NotReached(format!(
                "the trial's Job did not reach the agent: after {}, the last of its {} answers was {who}, {}{door}, not the agent's, and the door and the driver say nothing of the image",
                seconds(last.after_ms),
                seen.answers.len(),
                said(last)
            ));
        }
        let reached = reached.unwrap_or(0);
        // The door or the driver answered after a request had reached
        // Agent Substrate: what the start came to is not known.
        if let Some(theirs) = theirs_after(seen, reached, seen.answers.len()) {
            return inside_the_start(reached, theirs);
        }
        // What the router said from the request that reached it on.
        let since: Vec<&Answer> = seen
            .answers
            .iter()
            .filter(|a| {
                a.sent_ms >= reached
                    && whose(a.status, &a.said, a.door.as_deref(), after(seen, a)).is_none()
            })
            .collect();
        let last = since.last().copied().unwrap_or(last);
        let waited = seconds(last.after_ms.saturating_sub(reached));
        if !since.is_empty() && since.iter().all(|a| no_room(&a.said)) {
            return Verdict::NoRoom(format!(
                "no worker of the pool had room for its one session at the draft allocation of {} CPU and {} for {}: Agent Substrate answered {}",
                ran.cpu,
                ran.memory,
                seconds(last.after_ms),
                said(last)
            ));
        }
        if smaller {
            return Verdict::Failed(format!(
                "{NO_ANSWER} the {waited} its start had at the draft allocation of {} CPU and {}, less than the {} CPU and {} you declared: the router still answered {} at its end. The trial tells nothing of its start at your size.",
                ran.cpu,
                ran.memory,
                declared.cpu,
                declared.memory,
                said(last)
            ));
        }
        return Verdict::Refused(format!(
            "{NO_ANSWER} the {waited} its start had: the router still answered {} at its end. {}, and gives up after {PROBE_SECONDS} seconds without a 200.{}",
            said(last),
            probe_words(raw_ready),
            exposed_words(exposed)
        ));
    };
    let answer = &seen.answers[at];
    // The start is timed from the first request that got past the door and
    // the driver: one they answered never reached the agent. An answer of
    // theirs after it, before the agent's, leaves the start unknown.
    let reached = reached.unwrap_or(answer.sent_ms);
    if let Some(theirs) = theirs_after(seen, reached, at) {
        return inside_the_start(reached, theirs);
    }
    let start = answer.after_ms.saturating_sub(reached);
    if crashed(&answer.said) {
        if smaller {
            return Verdict::Failed(format!(
                "The agent's session crashed before it answered, {} after the first request, at the draft allocation of {} CPU and {}, less than the {} CPU and {} you declared: {}. An agent that needs more than that crashes there, so the trial tells nothing of the image at your size.",
                seconds(start),
                ran.cpu,
                ran.memory,
                declared.cpu,
                declared.memory,
                said(answer)
            ));
        }
        return Verdict::Refused(format!(
            "{CRASHED_FIRST}, {} after the first request: {}. {}, and got no answer within {PROBE_SECONDS} seconds: the agent does not listen on port 80, its ready path does not answer, or it takes longer than that to start.{}",
            seconds(start),
            said(answer),
            probe_words(raw_ready),
            exposed_words(exposed)
        ));
    }
    // The router's words for a connection terminated before any answer,
    // after a request got past the door: the session came up, its wakeup
    // probe answered, and then its process answered nothing.
    if answer.status == 503 && answer.said.trim() == CONNECTION_TERMINATION {
        if smaller {
            return Verdict::Failed(format!(
                "{CAME_UP_THEN_NOTHING}, at the draft allocation of {} CPU and {}, less than the {} CPU and {} you declared: {} after the first request that reached Agent Substrate, its router answered {}, its words for a connection closed before any answer. An agent that needs more than that may exit there, so the trial tells nothing of the image at your size.",
                ran.cpu,
                ran.memory,
                declared.cpu,
                declared.memory,
                seconds(start),
                said(answer)
            ));
        }
        return Verdict::Refused(format!(
            "{CAME_UP_THEN_NOTHING}: {} after the first request that reached Agent Substrate, its router answered {}, its words for a connection closed before any answer. Agent Substrate had found the agent's ready path answering, so the session came up; then, asked {ready}, its process exited or closed the connection without answering.",
            seconds(start),
            said(answer)
        ));
    }
    // The router's own answer that the resume failed: the session never
    // came up, and its ready path never answered.
    if resume_failed(answer.status, &answer.said) {
        // Sooner than the wakeup probe's time, the resume failed for
        // something else than the probe: a worker that could not pull the
        // staged image, or a fault of Agent Substrate's own.
        if start < PROBE_SECONDS * 1000 {
            return Verdict::Failed(format!(
                "Agent Substrate's router answered {} {} after the first request that reached it, its own words that the session's resume failed, sooner than its wakeup probe's {PROBE_SECONDS} seconds: something other than the image may have failed the resume, such as a worker that could not pull the staged image, so the trial tells nothing of the image, and a later trial may run.",
                said(answer),
                seconds(start)
            ));
        }
        if smaller {
            return Verdict::Failed(format!(
                "{NEVER_CAME_UP} at the draft allocation of {} CPU and {}, less than the {} CPU and {} you declared: after {}, Agent Substrate's router answered {}, its own words that the session's resume failed. An agent that needs more than that may not start there, so the trial tells nothing of the image at your size.",
                ran.cpu,
                ran.memory,
                declared.cpu,
                declared.memory,
                seconds(start),
                said(answer)
            ));
        }
        return Verdict::Refused(format!(
            "{NEVER_CAME_UP}: after {}, Agent Substrate's router answered {}, its own words that the session's resume failed, not the agent's. {}, and got no 200 before it gave up: that is what an image that listens on another port, or takes longer than {PROBE_SECONDS} seconds to start, looks like.{}",
            seconds(start),
            said(answer),
            probe_words(raw_ready),
            exposed_words(exposed)
        ));
    }
    if answer.status != 200 {
        return Verdict::Refused(format!(
            "Its ready path {ready} answered {} through the door, where 200 says the agent can take requests: Agent Substrate's wakeup probe and every caller read it the same way.",
            said(answer)
        ));
    }
    let expected = expected_start(start, &ran.cpu, &declared.cpu);
    if expected > RESUME_LIMIT_SECONDS * 1000 {
        let needed = cpu_for_limit(start, &ran.cpu);
        let took = if ran.cpu == declared.cpu {
            format!(
                "Its cold start took {} at its CPU limit of {}",
                seconds(start),
                ran.cpu
            )
        } else {
            format!(
                "Its cold start took {} at the draft allocation's {} CPU, the size a trial runs at before anyone approves it, and the trial expects about {} at the {} CPU you declared",
                seconds(start),
                ran.cpu,
                seconds(expected),
                declared.cpu
            )
        };
        return Verdict::Refused(format!(
            "{took}, and an agent must answer within {RESUME_LIMIT_SECONDS} s of a cold start: Agent Substrate's router gives up on a resume at 9 s, and every resume of a session is a cold start. At {} CPU the trial expects it to start within {RESUME_LIMIT_SECONDS} s (its start's CPU-seconds, {} at {}, over {RESUME_LIMIT_SECONDS} s, rounded up to a tenth of a CPU). This is one sample, and the worker may have pulled the image for it, which a later start does not do: Tenir cannot tell the pull apart from the start yet.",
            cpu_words(needed),
            seconds(start),
            ran.cpu
        ));
    }
    Verdict::Holds { start_ms: start }
}

fn exposed_words(exposed: &[String]) -> String {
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
pub const WHAT_NEXT: &str = "Change the image so that it listens on `$PORT`, which Agent Substrate sets to 80, answers 200 on its ready path once it can take requests, and starts within 8 seconds at its CPU limit; or raise `allocation.cpu` in the declaration. Then push the change to this pull request: Tenir stages the image again, runs a changed image once more or judges what this trial measured again against a declaration you changed, and drafts it when it holds. Nothing of this trial is left on the platform.";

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
/// hosts alone the trial may get.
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
    /// It ran and held: the cold start measured at the size it ran at.
    Passed { start_ms: u64 },
    /// It ran, or began to, and tells nothing of the image: why.
    Failed(String),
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

/// The line a card or a refusal carries of the trial that ran for it: its
/// run's key, when it ran, and what its Job saw, the measurement, never
/// the verdict. A later card or refusal of the same run's key carries it,
/// runs no new trial, and judges what the Job saw again against the
/// declaration as it stands ([`earlier_run`]). What the agent said passes
/// Tenir's secret filter and is cut as the Job's own line is.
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

/// What the Job of the run `key` saw, and when it ran, from a card's or a
/// refusal's mark of it ([`run_mark`]).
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

/// What a card or refusal that carries a trial says of it: when it ran,
/// and that what it measured is judged again.
pub fn carried_words(at: &str) -> String {
    format!(
        "this trial ran at {at}, for an earlier card or refusal of this pull request, and is not run again: the image, its ready path and what the trial runs with are the same, and what it measured is judged again against the declaration as it stands"
    )
}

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
                "{NOT_TRIED}: {why}. {NOT_TRIED_RULE}: the platform for agents built, the team's objects on the cluster, the charter letting Tenir place the trial alone, and room for one session in the worker pool as it is"
            );
        }
        Outcome::NotReached(why) => {
            return format!("{NOT_TRIED}: {why}; a later trial may run");
        }
        Outcome::Failed(why) => format!(
            "tried once, {at}, and it tells nothing of the image: {}",
            why.trim_end_matches('.')
        ),
        Outcome::Passed { start_ms } => {
            let mut out = format!(
                "tried once, as one session of a draft version through the door's candidate route, {at} (you declared {} CPU and {}): cold start {}, one sample (measured: the first request, sent to answered) · {ready} answered 200 on port 80 with PORT=80 set (measured)",
                declared.cpu,
                declared.memory,
                seconds(*start_ms)
            );
            let expected = expected_start(*start_ms, &ran.cpu, &declared.cpu);
            if declared.cpu > ran.cpu {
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
            out.push_str(" · the worker may have pulled the image for this start, which a later start does not do: Tenir does not tell the two apart yet · CPU time and peak memory: not measured, Agent Substrate reports none Tenir reads · hosts refused: not measured");
            out
        }
    };
    if let Some(run) = trial.run.as_ref().filter(|r| r.carried) {
        let _ = write!(out, " · {}", carried_words(&run.at));
    }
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
                        "args": job_args(&url, spec.ready),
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

    #[test]
    fn a_start_through_still_resuming_answers_is_timed_to_the_first_other_answer() {
        let seen = Seen {
            answers: vec![
                answer(
                    503,
                    9_010,
                    "actor growth/notes--p1 is still resuming, retry",
                ),
                answer(200, 11_200, "ok"),
            ],
            ended: Some(204),
            error: None,
            reached_ms: None,
            cut: false,
        };
        let verdict = judge(
            &seen,
            "/healthz",
            &at("250m"),
            &at("250m"),
            &["80/tcp".into()],
        );
        let Verdict::Refused(why) = verdict else {
            panic!("{verdict:?}")
        };
        assert!(why.contains("11.2 s"), "{why}");
        assert!(why.contains("At 400m CPU"), "{why}");
        let quick = Seen {
            answers: vec![answer(200, 2_100, "ok")],
            ..seen
        };
        assert_eq!(
            judge(&quick, "/healthz", &at("1"), &at("1"), &[]),
            Verdict::Holds { start_ms: 2_100 }
        );
    }

    #[test]
    fn an_agent_that_never_answers_on_port_80_is_refused_with_its_exposed_port() {
        let seen = Seen {
            answers: vec![
                answer(503, 9_000, "still resuming"),
                answer(503, 18_000, "still resuming"),
                answer(503, 27_000, "still resuming"),
                answer(
                    503,
                    31_000,
                    "this session has crashed, and growth's session driver does not restore a crashed session yet",
                ),
            ],
            ended: Some(204),
            error: None,
            reached_ms: None,
            cut: false,
        };
        let Verdict::Refused(why) =
            judge(&seen, "/healthz", &at("1"), &at("1"), &["8080/tcp".into()])
        else {
            panic!()
        };
        assert!(why.contains("crashed"), "{why}");
        assert!(why.contains("`8080/tcp`, not port 80"), "{why}");
    }

    #[test]
    fn a_ready_path_that_answers_other_than_200_is_refused() {
        let seen = Seen {
            answers: vec![answer(404, 1_000, "<a href=x>not found</a> <!-- x -->")],
            ended: Some(204),
            error: None,
            reached_ms: None,
            cut: false,
        };
        let Verdict::Refused(why) = judge(&seen, "/healthz", &at("1"), &at("1"), &[]) else {
            panic!()
        };
        assert!(why.contains("answered 404"), "{why}");
        // What the agent said is shown in a code span, with no mark of Tenir's.
        assert!(!why.contains("<!--"), "{why}");
    }

    #[test]
    fn a_trial_the_door_or_the_driver_refused_or_that_saw_nothing_tells_nothing_of_the_image() {
        let door = Seen {
            answers: vec![Answer {
                door: Some("no-driver".into()),
                ..answer(503, 50, "no driver")
            }],
            ..Seen::default()
        };
        assert!(matches!(
            judge(&door, "/r", &at("1"), &at("1"), &[]),
            Verdict::NotReached(_)
        ));
        let driver = Seen {
            answers: vec![answer(
                403,
                40,
                "the candidate route of notes is the team's scenario account's",
            )],
            ..Seen::default()
        };
        assert!(matches!(
            judge(&driver, "/r", &at("1"), &at("1"), &[]),
            Verdict::NotReached(_)
        ));
        assert!(matches!(
            judge(&Seen::default(), "/r", &at("1"), &at("1"), &[]),
            Verdict::Failed(_)
        ));
        let full = Seen {
            answers: vec![answer(503, 5_000, "no worker has room for the actor")],
            ..Seen::default()
        };
        assert!(matches!(
            judge(&full, "/r", &at("1"), &at("1"), &[]),
            Verdict::NoRoom(_)
        ));
    }

    /// The run's second trial of notes-twin: its Job ran before the door
    /// held the draft version's route, the door answered its own 404 `no
    /// such agent`, and the keeper refused a good image for it. The door's
    /// own answer, and every other of the door's or the driver's, is waited
    /// on, and a trial that never gets past them did not try the image.
    #[test]
    fn the_door_s_no_such_agent_is_waited_on_and_never_refuses_the_image() {
        assert_eq!(
            whose(404, "no such agent\n", None, false),
            Some(NotTheAgent::Door)
        );
        assert!(goes_on(404, "no such agent\n", None, false));
        assert_eq!(
            ask_again_after(404, "no such agent\n", None, false),
            std::time::Duration::from_secs(ASK_AGAIN_AFTER_SECONDS)
        );
        // As the run saw it: one answer, and the session's end refused too.
        let seen = Seen {
            answers: vec![answer(404, 31, "no such agent\n")],
            ended: Some(404),
            error: None,
            reached_ms: None,
            cut: false,
        };
        let verdict = judge(&seen, "/healthz", &at("1"), &at("1"), &["80/tcp".into()]);
        let Verdict::NotReached(why) = verdict else {
            panic!("{verdict:?}")
        };
        assert!(why.contains("did not reach the agent"), "{why}");
        assert!(why.contains("404 `no such agent`"), "{why}");
        assert!(why.contains("the door's own"), "{why}");
        // What the Job does now: it waits, and the driver has not read the
        // file at first either; the agent then answers, and its start is
        // timed from the first request that reached it.
        let reached = Seen {
            answers: vec![
                answer(404, 31, "no such agent\n"),
                Answer {
                    sent_ms: 3_031,
                    ..answer(
                        503,
                        3_040,
                        "growth's session driver has not read this agent's file: try again later; the driver's log has the cause",
                    )
                },
                Answer {
                    sent_ms: 6_040,
                    ..answer(200, 7_343, "ok")
                },
            ],
            ended: Some(204),
            error: None,
            reached_ms: None,
            cut: false,
        };
        assert_eq!(
            judge(&reached, "/healthz", &at("1"), &at("1"), &[]),
            Verdict::Holds { start_ms: 1_303 }
        );
        assert_eq!(measured_start(&reached), Some(1_303));
        // Envoy's own answers when the door reaches no router are the
        // door's too; an agent's own 404 and 500 are the agent's.
        assert_eq!(
            whose(503, "no healthy upstream", None, false),
            Some(NotTheAgent::Door)
        );
        assert_eq!(whose(404, "not found", None, false), None);
        assert_eq!(whose(500, "internal error", None, false), None);
        assert_eq!(whose(200, "growth's session driver", None, false), None);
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
                reached_ms: Some(0),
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
            ..trialled(Outcome::Passed { start_ms: 1_303 }, "1", "1")
        };
        let line = card_line(&carried, &Name::new("growth").unwrap(), "/healthz");
        assert!(line.contains("cold start 1.3 s"), "{line}");
        assert!(
            line.contains(&carried_words("2026-12-14T20:35:43Z")),
            "{line}"
        );
        assert!(
            line.contains("judged again against the declaration as it stands"),
            "{line}"
        );
    }

    /// The run's notes-8080, an image that listens on 8080: on a real Agent
    /// Substrate its wakeup probe never answered, and the router answered
    /// its own 500 that the resume failed. The owner reads that the session
    /// never came up and why, never that the ready path answered 500; an
    /// agent's own 500 on its ready path stays its own answer.
    #[test]
    fn the_router_s_failed_resume_is_said_as_a_session_that_never_came_up() {
        let failed = "error resuming actor growth/notes-8080--p5a17e4c05a7288ade5f6";
        let seen = Seen {
            answers: vec![
                answer(
                    503,
                    9_010,
                    "actor growth/notes-8080--p5a17e4c05a7288ade5f6 is still resuming, retry",
                ),
                answer(
                    503,
                    18_020,
                    "actor growth/notes-8080--p5a17e4c05a7288ade5f6 is still resuming, retry",
                ),
                answer(
                    503,
                    27_030,
                    "actor growth/notes-8080--p5a17e4c05a7288ade5f6 is still resuming, retry",
                ),
                answer(500, 31_200, failed),
            ],
            ended: Some(204),
            error: None,
            reached_ms: None,
            cut: false,
        };
        let verdict = judge(
            &seen,
            "/healthz",
            &at("250m"),
            &at("250m"),
            &["8080/tcp".into()],
        );
        let Verdict::Refused(why) = verdict else {
            panic!("{verdict:?}")
        };
        assert!(why.starts_with(NEVER_CAME_UP), "{why}");
        assert!(why.contains(&probe_words("/healthz")), "{why}");
        assert!(why.contains("after 31.2 s"), "{why}");
        assert!(
            why.contains("its own words that the session's resume failed, not the agent's"),
            "{why}"
        );
        assert!(
            why.contains("listens on another port, or takes longer than 30 seconds to start"),
            "{why}"
        );
        assert!(why.contains("`8080/tcp`, not port 80"), "{why}");
        assert!(!why.contains("Its ready path"), "{why}");
        let refusal = refusal_text(&WorkloadRef::parse("growth/notes-8080").unwrap(), &why);
        assert!(refusal.contains(WHAT_NEXT), "{refusal}");
        // At less than the declared size, it tells nothing of the image.
        let small = Size {
            cpu: cpu("250m"),
            memory: cpu("256Mi"),
        };
        assert!(matches!(
            judge(&seen, "/healthz", &small, &at("1"), &[]),
            Verdict::Failed(_)
        ));
        // An agent's own 500 on its ready path is what it is.
        let own = Seen {
            answers: vec![answer(500, 1_200, "internal error")],
            ..seen.clone()
        };
        let Verdict::Refused(why) = judge(&own, "/healthz", &at("1"), &at("1"), &[]) else {
            panic!()
        };
        assert!(
            why.starts_with("Its ready path `/healthz` answered 500 `internal error`"),
            "{why}"
        );
        // The sentences for a start that never came all say what Agent
        // Substrate asks of the agent.
        for seen in [
            Seen {
                answers: vec![answer(503, 31_000, "this session has crashed")],
                ..seen.clone()
            },
            Seen {
                answers: vec![answer(503, 45_000, "still resuming")],
                ..seen.clone()
            },
        ] {
            let Verdict::Refused(why) = judge(&seen, "/healthz", &at("1"), &at("1"), &[]) else {
                panic!()
            };
            assert!(why.contains(&probe_words("/healthz")), "{why}");
            assert!(
                why.starts_with(CRASHED_FIRST) || why.starts_with(NO_ANSWER),
                "{why}"
            );
        }
    }

    /// A start that never came is said with the time it had, from the
    /// request that reached Agent Substrate; a trial that never reached the
    /// agent says why on the card, not the conditions of a trial.
    #[test]
    fn a_start_that_never_came_says_its_time_and_one_not_reached_says_why() {
        let seen = Seen {
            answers: vec![
                answer(404, 5, "no such agent\n"),
                Answer {
                    sent_ms: 3_005,
                    ..answer(503, 12_005, "still resuming")
                },
                Answer {
                    sent_ms: 12_005,
                    ..answer(503, 21_005, "still resuming")
                },
            ],
            ended: Some(204),
            reached_ms: Some(3_005),
            error: None,
            cut: false,
        };
        let Verdict::Refused(why) = judge(&seen, "/healthz", &at("1"), &at("1"), &[]) else {
            panic!()
        };
        assert!(
            why.starts_with("The agent did not answer within the 18.0 s its start had"),
            "{why}"
        );
        let not_reached = trialled(
            Outcome::NotReached("the trial's Job did not reach the agent".into()),
            "1",
            "1",
        );
        let line = card_line(&not_reached, &Name::new("growth").unwrap(), "/healthz");
        assert_eq!(
            line,
            "not tried: the trial's Job did not reach the agent; a later trial may run"
        );
        assert!(!line.contains(NOT_TRIED_RULE), "{line}");
    }

    /// The router's failed resume blames the image only when the wakeup
    /// probe had its 30 seconds: sooner, as when a worker cannot pull the
    /// staged image, the trial tells nothing of the image.
    #[test]
    fn a_resume_failed_sooner_than_the_probe_s_time_does_not_blame_the_image() {
        let failed = "error resuming actor growth/notes-8080--p5a17e4c05a7288ade5f6";
        let at_ms = |ms: u64| Seen {
            answers: vec![answer(500, ms, failed)],
            ended: Some(204),
            reached_ms: Some(0),
            error: None,
            cut: false,
        };
        let verdict = judge(&at_ms(12_000), "/healthz", &at("1"), &at("1"), &[]);
        let Verdict::Failed(why) = verdict else {
            panic!("{verdict:?}")
        };
        assert!(
            why.contains("sooner than its wakeup probe's 30 seconds"),
            "{why}"
        );
        assert!(why.contains("a later trial may run"), "{why}");
        // The real run's 31.1 s, past the probe's time: the image is refused.
        let verdict = judge(&at_ms(31_100), "/healthz", &at("1"), &at("1"), &[]);
        let Verdict::Refused(why) = verdict else {
            panic!("{verdict:?}")
        };
        assert!(why.starts_with(NEVER_CAME_UP), "{why}");
    }

    /// The router's 503 for a connection closed before any answer begins
    /// with the door's own words when it reaches no router. Before a
    /// request got past the door it is the door's, and waited on; after one
    /// did, it is the image's process answering nothing, and refused.
    #[test]
    fn a_connection_closed_after_a_request_reached_the_agent_is_the_image_s() {
        assert_eq!(
            whose(503, CONNECTION_TERMINATION, None, false),
            Some(NotTheAgent::Door)
        );
        assert_eq!(whose(503, CONNECTION_TERMINATION, None, true), None);
        assert!(!goes_on(503, CONNECTION_TERMINATION, None, true));
        // Another reset reason is still the door's: it reached no router.
        let failure = "upstream connect error or disconnect/reset before headers. reset reason: connection failure";
        assert_eq!(whose(503, failure, None, true), Some(NotTheAgent::Door));
        let seen = Seen {
            answers: vec![
                answer(
                    503,
                    9_010,
                    "actor growth/notes--p1 is still resuming, retry",
                ),
                Answer {
                    sent_ms: 9_010,
                    ..answer(503, 9_060, CONNECTION_TERMINATION)
                },
            ],
            ended: Some(204),
            reached_ms: Some(0),
            error: None,
            cut: false,
        };
        let verdict = judge(&seen, "/healthz", &at("1"), &at("1"), &[]);
        let Verdict::Refused(why) = verdict else {
            panic!("{verdict:?}")
        };
        assert!(why.starts_with(CAME_UP_THEN_NOTHING), "{why}");
        assert!(
            why.contains("9.0 s after the first request that reached"),
            "{why}"
        );
        assert!(
            why.contains("its process exited or closed the connection without answering"),
            "{why}"
        );
        // At less than the declared size, it tells nothing of the image.
        let small = Size {
            cpu: cpu("1"),
            memory: cpu("1Gi"),
        };
        assert!(matches!(
            judge(&seen, "/healthz", &small, &at("1"), &[]),
            Verdict::Failed(_)
        ));
        // As the first answer, before any request got past the door, it is
        // the door's: the trial did not reach the agent.
        let first = Seen {
            answers: vec![answer(503, 3, CONNECTION_TERMINATION)],
            reached_ms: None,
            ..seen
        };
        assert!(matches!(
            judge(&first, "/healthz", &at("1"), &at("1"), &[]),
            Verdict::NotReached(_)
        ));
    }

    /// The door's route gives up on the router after the agent's own
    /// `answerWithin`, which may be shorter than the router's 9 seconds, and
    /// Envoy answers 504 while the session still resumes: the Job asks
    /// again, and the start runs on from the first request.
    #[test]
    fn the_door_s_timeout_during_a_start_is_waited_through() {
        assert!(goes_on(504, "upstream request timeout", None, false));
        assert_eq!(
            ask_again_after(504, "upstream request timeout", None, false),
            std::time::Duration::ZERO
        );
        assert_eq!(whose(504, "upstream request timeout", None, false), None);
        let seen = Seen {
            answers: vec![
                answer(504, 5_010, "upstream request timeout"),
                Answer {
                    sent_ms: 5_010,
                    ..answer(200, 7_200, "ok")
                },
            ],
            ended: Some(204),
            error: None,
            reached_ms: None,
            cut: false,
        };
        assert_eq!(
            judge(&seen, "/healthz", &at("1"), &at("1"), &[]),
            Verdict::Holds { start_ms: 7_200 }
        );
        // An agent's own 504 is its answer.
        assert!(!goes_on(
            504,
            "gateway timeout from my backend",
            None,
            false
        ));
    }

    /// A trial runs at the draft allocation: a start measured there is
    /// judged at the declared CPU by its CPU-seconds, and a crash or a start
    /// that never came at less than the declared size tells nothing of the
    /// image at that size.
    #[test]
    fn a_start_at_the_draft_allocation_is_judged_at_the_declared_cpu() {
        let slow = Seen {
            answers: vec![answer(200, 12_000, "ok")],
            ended: Some(204),
            error: None,
            reached_ms: None,
            cut: false,
        };
        // 12 s at 1 CPU is 3 s at 4 CPU: it holds at the declared size.
        assert_eq!(
            judge(&slow, "/r", &at("1"), &at("4"), &[]),
            Verdict::Holds { start_ms: 12_000 }
        );
        assert_eq!(expected_start(12_000, &cpu("1"), &cpu("4")), 3_000);
        // 6 s at 1 CPU is 12 s at 500m: refused, with the measurement and
        // what it comes to at the declared CPU.
        let quick = Seen {
            answers: vec![answer(200, 6_000, "ok")],
            ..slow.clone()
        };
        let Verdict::Refused(why) = judge(&quick, "/r", &at("1"), &at("500m"), &[]) else {
            panic!()
        };
        assert!(
            why.contains("took 6.0 s at the draft allocation's 1 CPU"),
            "{why}"
        );
        assert!(
            why.contains("about 12.0 s at the 500m CPU you declared"),
            "{why}"
        );
        assert!(why.contains("one sample"), "{why}");
        let crash = Seen {
            answers: vec![answer(503, 31_000, "this session has crashed")],
            ..slow.clone()
        };
        let small = Size {
            cpu: cpu("1"),
            memory: cpu("1Gi"),
        };
        let Verdict::Failed(why) = judge(&crash, "/r", &small, &at("1"), &[]) else {
            panic!()
        };
        assert!(
            why.contains("tells nothing of the image at your size"),
            "{why}"
        );
        assert!(matches!(
            judge(&crash, "/r", &at("1"), &at("1"), &[]),
            Verdict::Refused(_)
        ));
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
            &trialled(Outcome::Passed { start_ms: 2_000 }, "1", "4"),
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
        assert!(passed.contains("may have pulled the image"), "{passed}");
        assert!(
            passed.contains(
                "`api.example.com`: declared, but outside what the charter lets growth reach"
            ),
            "{passed}"
        );
        let slower = card_line(
            &trialled(Outcome::Passed { start_ms: 2_000 }, "1", "500m"),
            &team,
            "/healthz",
        );
        assert!(
            slower.contains("should take longer, about 4.0 s"),
            "{slower}"
        );
        let failed = card_line(
            &trialled(Outcome::Failed("the door refused it".into()), "1", "1"),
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
            reached_ms: None,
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
            reached_ms: None,
            cut: false,
        };
        let log = format!("noise\n{}\n{RESULT_PREFIX}not json\n", line(&seen));
        let read = read(&log).unwrap();
        assert_eq!(read.answers[0].said.chars().count(), SAID_CHARS_MAX);
        assert_eq!(super::read("tenir-agent-trial: {"), None);
    }
}
