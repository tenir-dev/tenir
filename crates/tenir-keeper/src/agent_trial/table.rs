// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a trial is certain of, in one place.
//!
//! The trial's Job reads each answer it gets once, as it comes, and writes
//! its class into its line ([`classify`]): the agent's own answer, the
//! door's, the session driver's, the router's "still resuming" or "no
//! worker has room", a request held past its time while the router waited,
//! the router's failed resume, a connection terminated before any answer,
//! a session said to have crashed, or the transport's error. The judge
//! reads the classes and never the words again, so a cut or filtered line
//! cannot change a class; a class this release does not read tells nothing.
//!
//! **A trial refuses an image only on what it is certain of. Anything it
//! cannot attribute cleanly tells nothing, writes no mark, and leaves a
//! later trial free to run.** [`reading`] is the table every verdict
//! comes from:
//!
//! - **The reaching request** is the first request answered by the agent
//!   itself, the router's "still resuming", a hold past its time, the
//!   router's failed resume or a crash. A "no room" answer never reaches
//!   the agent, nor does an answer of the door's or the driver's: before
//!   the reaching request they are waited on. The start counts from the
//!   reaching request's sending.
//! - **A clean line** has nothing of the door's, the driver's or "no room"
//!   between the reaching request and the agent's first answer. On one that
//!   is not, the trial tells nothing.
//! - **The agent's own answer** on a clean line: 200 passes or is refused
//!   for a slow start, at the declared CPU by its CPU-seconds; anything else
//!   is refused, as the ready path's own answer.
//! - **A failed resume** on a clean line refuses ("never came up") only at
//!   or past the wakeup probe's time from the reaching request; sooner, the
//!   trial tells nothing.
//! - **A connection terminated** before the reaching request is waited on;
//!   a line made only of them tells nothing, and says the image may have
//!   exited right after it came up. After the reaching request the Job asks
//!   once more: a second termination, or a crash, refuses ("came up, then
//!   its process answered nothing"); anything else tells nothing.
//! - **A crash** alone tells nothing: the trial cannot tell it from a fault
//!   of the worker's.
//! - **No agent's answer** in the time the start had tells nothing; no
//!   request that reached the agent says so (not tried), and a pool with no
//!   room for the session says that.
//! - Where the trial ran at less than the declared size, a failed resume, a
//!   termination or a crash tells nothing of the image at that size.
//!
//! Only a pass and a refusal write a mark that a later card carries.

use serde::{Deserialize, Serialize};

use super::{
    Answer, NEVER_CAME_UP, PROBE_SECONDS, RESUME_LIMIT_SECONDS, SAID_CHARS_MAX, Seen, Size,
    Verdict, cpu_for_limit, cpu_words, expected_start, exposed_words, probe_words, seconds,
};
use crate::draft::{shown, shown_within};

/// Whose an answer to the trial's request is, as the Job reads it when it
/// comes and writes into its line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Class {
    /// The agent's own answer to its ready path.
    Agent,
    /// The door's own, certain: its refusal header, or its own answers for a
    /// route it does not hold.
    Door,
    /// The door's own answers known only by Envoy's words: no router to
    /// reach (`no healthy upstream`, a connection that failed), or the door
    /// shedding load (`envoy overloaded`). Never the agent's; but an Envoy
    /// elsewhere says the same, so no start is measured across it.
    Envoy,
    /// The team's session driver's own: a refusal, a "try later", a fixed
    /// sentence.
    Driver,
    /// Agent Substrate's router: the session still resumes.
    Resuming,
    /// The request was held past its time while the router waited: the
    /// door's own timeout on a request it passed to the router (504), or the
    /// Job's.
    TimedOut,
    /// The router: no worker has room for the session. The request did not
    /// reach the agent.
    NoRoom,
    /// The router's own words that the session's resume failed.
    ResumeFailed,
    /// Envoy's words for a connection terminated before any answer.
    Terminated,
    /// The driver's or the router's word that the session crashed.
    Crashed,
    /// The request could not be sent, or no answer came: the transport's
    /// error.
    Transport,
    /// A class this release does not read: the line tells nothing.
    #[default]
    #[serde(other)]
    Unknown,
}

/// The class of an answer of `status` that said `said`, with the door's
/// refusal header `door` when it carried one. The Job calls it once, as the
/// answer comes; nothing reads the words again.
pub fn classify(status: u16, said: &str, door: Option<&str>) -> Class {
    use tenir_packs::render::door as d;
    let text = said.trim();
    if door.is_some() {
        return Class::Door;
    }
    let own = [
        d::NO_SUCH_AGENT_BODY,
        d::NO_SUCH_VERSION_BODY,
        d::DRIVER_CALL_BODY,
    ];
    if own.iter().any(|b| text == b.trim()) {
        return Class::Door;
    }
    if status == 503 && text == CONNECTION_TERMINATION {
        return Class::Terminated;
    }
    if status == 503 && ENVOY_DOOR.iter().any(|w| text.starts_with(w)) {
        return Class::Envoy;
    }
    if status == 504 && text == "upstream request timeout" {
        return Class::TimedOut;
    }
    // The driver says a session crashed with 503, as the router does.
    if status == 503 && (text.contains("has crashed") || text.contains("ACTOR_STATE_CRASHED")) {
        return Class::Crashed;
    }
    if status == 503 && text.contains("still resuming") {
        return Class::Resuming;
    }
    if status == 503 && text.contains("no worker has room") {
        return Class::NoRoom;
    }
    if status == 500 && text.starts_with(ROUTER_RESUME_FAILED) {
        return Class::ResumeFailed;
    }
    let driver_status = matches!(status, 400 | 403 | 404 | 405 | 429 | 500 | 501 | 503);
    if driver_status && DRIVER_WORDS.iter().any(|w| text.contains(w)) {
        return Class::Driver;
    }
    Class::Agent
}

/// What the Job does after an answer of `class`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Asks again after this long.
    Again(std::time::Duration),
    /// Stops asking.
    Stop,
}

/// What the Job does after an answer of `class`, `reached` saying whether
/// a request has reached the agent since the last "no room": the agent's,
/// a failed resume, a crash or the transport's error stops it; the door's
/// and the driver's are asked again after [`ASK_AGAIN_AFTER_SECONDS`], the
/// router's waits at once; a termination before the reaching request is
/// asked again after the pause, and after it once more at once.
pub fn next(class: Class, reached: bool) -> Next {
    let pause = std::time::Duration::from_secs(ASK_AGAIN_AFTER_SECONDS);
    match class {
        Class::Agent | Class::ResumeFailed | Class::Crashed | Class::Transport | Class::Unknown => {
            Next::Stop
        }
        Class::Door | Class::Envoy | Class::Driver => Next::Again(pause),
        Class::Resuming | Class::TimedOut | Class::NoRoom => Next::Again(std::time::Duration::ZERO),
        Class::Terminated if reached => Next::Again(std::time::Duration::ZERO),
        Class::Terminated => Next::Again(pause),
    }
}

/// Whether an answer of `class` reaches the agent: the start counts from
/// the first such request after the last "no room".
pub fn reaches(class: Class) -> bool {
    matches!(
        class,
        Class::Agent | Class::Resuming | Class::TimedOut | Class::ResumeFailed | Class::Crashed
    )
}

/// How long the Job waits before it asks again after an answer of the
/// door's, the session driver's, or a termination before the reaching
/// request: long enough not to press on them, short against a pass of the
/// driver's.
pub const ASK_AGAIN_AFTER_SECONDS: u64 = 3;

/// Envoy's own answers that the door makes: no endpoint of the router's
/// Service, or none that took the connection, and its overload manager's
/// answer while it sheds load, which no local reply of the door's marks.
const ENVOY_DOOR: [&str; 3] = [
    "no healthy upstream",
    "upstream connect error or disconnect/reset before headers",
    "envoy overloaded",
];

/// Envoy's words, with 503, for a connection reset before any answer's
/// headers: Agent Substrate's router answers so for a request whose
/// actor's process exited after its wakeup probe, or closed the connection
/// without answering (`tenir_sessions`' door, whose test holds the two
/// equal, saw it on a real Agent Substrate). The door, an Envoy too, says
/// the same whoever closed the connection, so one alone is not certain.
pub const CONNECTION_TERMINATION: &str = "upstream connect error or disconnect/reset before headers. reset reason: connection termination";

/// The first words of a refusal of an agent whose session came up and
/// whose process then answered nothing.
pub const CAME_UP_THEN_NOTHING: &str =
    "The agent's session came up, then its process answered nothing";

/// The start of Agent Substrate's router's own answer, with 500, when a
/// session's resume failed. These are the router's words as a real Agent
/// Substrate wrote them through the door in a run of the suite's
/// `agent-first`, for an image built to listen on 8080:
/// `500 error resuming actor growth/notes-8080--p5a17e4c05a7288ade5f6`. The
/// door's log tells the router's answer from the agent's by the router's
/// `x-envoy-upstream-service-time`, which the door does not pass on to a
/// caller; in the trial's Job, the status and these words are what there is.
const ROUTER_RESUME_FAILED: &str = "error resuming actor ";

/// The session driver's own words in its answers through the door: each
/// refusal and each "try later" of `tenir_sessions`, its `Refusal`,
/// `BadRequest` and `OpenError` and its door server's fixed sentences, which
/// a test of the `tenir` crate lists through an exhaustive match on each
/// type. An agent's ready path says none of them; one that does is read as
/// the driver's, and the trial tells nothing.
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

/// What a trial's line shows, read by the table: the one place every
/// verdict and every measured start comes from ([`reading`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reading<'a> {
    /// The Job could not ask, or got no answer at all.
    NoAnswers,
    /// An answer of a class this release does not read.
    Unreadable(&'a Answer),
    /// The transport's error ended the asking.
    Transport(&'a Answer),
    /// No request reached the agent; every answer was a connection
    /// terminated.
    OnlyTerminations(&'a Answer),
    /// No request reached the agent; every answer was "no room".
    NoRoom(&'a Answer),
    /// No request reached the agent; the last answer was this one.
    NotReached(&'a Answer),
    /// Between the reaching request and the agent's first answer, or the
    /// end, came an answer of the door's, the driver's or "no room".
    Inside {
        reaching: &'a Answer,
        theirs: &'a Answer,
    },
    /// A request reached the agent, and no answer of the agent's came in
    /// the time the start had: the last answer was this one.
    NoAnswer { start_ms: u64, last: &'a Answer },
    /// The agent's own answer, on a clean line, `start_ms` after the
    /// reaching request's sending.
    Answered { start_ms: u64, answer: &'a Answer },
    /// The router's failed resume, on a clean line.
    ResumeFailed { start_ms: u64, answer: &'a Answer },
    /// A crash, on a clean line, with no termination before it.
    Crashed { start_ms: u64, answer: &'a Answer },
    /// A connection terminated after the reaching request, then asked once
    /// more: `again` is that answer, when one came.
    Terminated {
        start_ms: u64,
        answer: &'a Answer,
        again: Option<&'a Answer>,
    },
}

/// The table: what the line shows, from the classes alone.
pub fn reading(seen: &Seen) -> Reading<'_> {
    let answers = &seen.answers;
    if seen.error.is_some() || answers.is_empty() {
        return Reading::NoAnswers;
    }
    // The reaching request: the first that reached the agent since the last
    // "no room". What came after it of the door's, the driver's or "no room"
    // leaves the start unknown.
    let mut reaching: Option<&Answer> = None;
    let mut theirs: Option<&Answer> = None;
    for (at, answer) in answers.iter().enumerate() {
        match answer.class {
            Class::Unknown => return Reading::Unreadable(answer),
            Class::Transport => return Reading::Transport(answer),
            Class::Door | Class::Envoy | Class::Driver => {
                if reaching.is_some() {
                    theirs.get_or_insert(answer);
                }
            }
            Class::NoRoom => {
                if reaching.is_some() {
                    theirs.get_or_insert(answer);
                }
            }
            Class::Resuming | Class::TimedOut => {
                reaching.get_or_insert(answer);
            }
            Class::Terminated => {
                if let Some(reaching) = reaching {
                    if let Some(theirs) = theirs {
                        return Reading::Inside { reaching, theirs };
                    }
                    return Reading::Terminated {
                        start_ms: answer.after_ms.saturating_sub(reaching.sent_ms),
                        answer,
                        again: answers.get(at + 1),
                    };
                }
            }
            Class::Agent | Class::ResumeFailed | Class::Crashed => {
                let reaching = *reaching.get_or_insert(answer);
                if let Some(theirs) = theirs {
                    return Reading::Inside { reaching, theirs };
                }
                let start_ms = answer.after_ms.saturating_sub(reaching.sent_ms);
                return match answer.class {
                    Class::Agent => Reading::Answered { start_ms, answer },
                    Class::ResumeFailed => Reading::ResumeFailed { start_ms, answer },
                    _ => Reading::Crashed { start_ms, answer },
                };
            }
        }
    }
    let last = answers.last().unwrap_or_else(|| unreachable!("answers"));
    match (reaching, theirs) {
        (Some(reaching), Some(theirs)) => Reading::Inside { reaching, theirs },
        (Some(reaching), None) => Reading::NoAnswer {
            start_ms: last.after_ms.saturating_sub(reaching.sent_ms),
            last,
        },
        (None, _) if answers.iter().all(|a| a.class == Class::Terminated) => {
            Reading::OnlyTerminations(last)
        }
        (None, _) if answers.iter().all(|a| a.class == Class::NoRoom) => Reading::NoRoom(last),
        (None, _) => Reading::NotReached(last),
    }
}

/// The start a Job's line measured, as the table reads it: from the
/// sending of the reaching request to the agent's own first answer, on a
/// clean line.
pub fn measured_start(seen: &Seen) -> Option<u64> {
    match reading(seen) {
        Reading::Answered { start_ms, .. } => Some(start_ms),
        _ => None,
    }
}

/// Whose an answer of the door's, the driver's or "no room" is, for words.
fn whose(answer: &Answer) -> &'static str {
    match answer.class {
        Class::Door | Class::Envoy => "the door's own",
        Class::Driver => "the team's session driver's own",
        Class::NoRoom => "Agent Substrate's that no worker had room",
        _ => "not the agent's",
    }
}

/// What an answer said, as a card shows it.
fn said(answer: &Answer) -> String {
    let text = answer.said.trim();
    let door = answer
        .door
        .as_deref()
        .map_or_else(String::new, |d| format!(" ({})", shown_within(d, 40)));
    if text.is_empty() {
        format!("{}{door}", answer.status)
    } else {
        format!(
            "{} {}{door}",
            answer.status,
            shown_within(text, crate::draft::SHOWN_CHARS_MAX)
        )
    }
}

/// What the trial found, from what the Job saw, by the table ([`reading`]).
/// `ready` is the ready path, `ran` the size the session ran at, the
/// charter's draft allocation, `declared` the size the draft proposes, and
/// `exposed` the ports the image declares, which a refusal names.
pub fn judge(seen: &Seen, ready: &str, ran: &Size, declared: &Size, exposed: &[String]) -> Verdict {
    let raw_ready = ready;
    let ready = shown(ready);
    let smaller = ran.cpu < declared.cpu || ran.memory < declared.memory;
    let at_your_size = |what: String| {
        Verdict::Failed(format!(
            "{what}, at the draft allocation of {} CPU and {}, less than the {} CPU and {} you declared: an agent that needs more than that may fail there, so the trial tells nothing of the image at your size, and a later trial may run.",
            ran.cpu, ran.memory, declared.cpu, declared.memory
        ))
    };
    match reading(seen) {
        Reading::NoAnswers => Verdict::Failed(match &seen.error {
            Some(error) => format!(
                "The trial's Job could not ask the door: {}.",
                shown_within(error, SAID_CHARS_MAX)
            ),
            None => "The trial's Job got no answer from the door.".into(),
        }),
        Reading::Unreadable(answer) => Verdict::Failed(format!(
            "The trial's line holds an answer, {}, of a kind this release does not read, so the trial tells nothing of the image, and a later trial may run.",
            said(answer)
        )),
        Reading::Transport(answer) => Verdict::Failed(format!(
            "The trial's Job could not ask the door: {}. The trial tells nothing of the image, and a later trial may run.",
            said(answer)
        )),
        Reading::OnlyTerminations(last) => Verdict::Failed(format!(
            "Every answer, the last {} after the first request, was {}, Envoy's words for a connection closed before any answer, and no request was seen to reach the agent: the door says so when it reaches no router, and Agent Substrate's router when an agent's process exits right after it came up. The image may have exited right after it came up, but the trial cannot tell, so it tells nothing of the image, and a later trial may run.",
            seconds(last.after_ms),
            said(last)
        )),
        Reading::NoRoom(last) => Verdict::NoRoom(format!(
            "no worker of the pool had room for its one session at the draft allocation of {} CPU and {} for {}: Agent Substrate answered {}",
            ran.cpu,
            ran.memory,
            seconds(last.after_ms),
            said(last)
        )),
        Reading::NotReached(last) => Verdict::NotReached(format!(
            "the trial's Job did not reach the agent: after {}, the last of its {} answers was {}, {}, and the door, the driver and a pool with no room say nothing of the image",
            seconds(last.after_ms),
            seen.answers.len(),
            whose(last),
            said(last)
        )),
        Reading::Inside { reaching, theirs } => Verdict::Failed(format!(
            "Its measurement tells nothing: a request reached the agent {} after the first, and before the agent's own first answer came an answer that was {}, {}. A start counted across it could read shorter or longer than it was, so the trial tells nothing of the image, and a later trial may run.",
            seconds(reaching.sent_ms),
            whose(theirs),
            said(theirs)
        )),
        Reading::NoAnswer { start_ms, last } => Verdict::Failed(format!(
            "{} the {} its start had: {}. The trial cannot tell an agent that does not start from a router that does not answer, so it tells nothing of the image, and a later trial may run.",
            super::NO_ANSWER,
            seconds(start_ms),
            if last.class == Class::TimedOut && last.status == 0 {
                "nothing answered its last request".to_owned()
            } else {
                format!("the router still answered {} at its end", said(last))
            }
        )),
        Reading::Crashed { start_ms, answer } => Verdict::Failed(format!(
            "The agent's session was said to have crashed, {} after the first request that reached the agent: {}. The trial cannot tell a crash of the image from a fault of the worker's, so it tells nothing of the image, and a later trial may run.",
            seconds(start_ms),
            said(answer)
        )),
        Reading::ResumeFailed { start_ms, answer } => {
            if start_ms < PROBE_SECONDS * 1000 {
                Verdict::Failed(format!(
                    "Agent Substrate's router answered {} {} after the first request that reached the agent, its own words that the session's resume failed, sooner than its wakeup probe's {PROBE_SECONDS} seconds: something other than the image may have failed the resume, such as a worker that could not pull the staged image, so the trial tells nothing of the image, and a later trial may run.",
                    said(answer),
                    seconds(start_ms)
                ))
            } else if smaller {
                at_your_size(format!(
                    "{NEVER_CAME_UP}: after {}, Agent Substrate's router answered {}",
                    seconds(start_ms),
                    said(answer)
                ))
            } else {
                Verdict::Refused(format!(
                    "{NEVER_CAME_UP}: {} after the first request that reached the agent, Agent Substrate's router answered {}, its own words that the session's resume failed, not the agent's. {}, and got no 200 before it gave up: that is what an image that listens on another port, or takes longer than {PROBE_SECONDS} seconds to start, looks like.{}",
                    seconds(start_ms),
                    said(answer),
                    probe_words(raw_ready),
                    exposed_words(exposed)
                ))
            }
        }
        Reading::Terminated {
            start_ms,
            answer,
            again,
        } => match again {
            Some(again) if matches!(again.class, Class::Terminated | Class::Crashed) => {
                if smaller {
                    at_your_size(format!(
                        "{CAME_UP_THEN_NOTHING}: {} after the first request that reached the agent, its router answered {}",
                        seconds(start_ms),
                        said(answer)
                    ))
                } else {
                    Verdict::Refused(format!(
                        "{CAME_UP_THEN_NOTHING}: {} after the first request that reached the agent, its router answered {}, its words for a connection closed before any answer, and asked once more it answered {}. Agent Substrate had found the agent's ready path answering, so the session came up; then, asked {ready}, its process exited or closed the connection without answering.",
                        seconds(start_ms),
                        said(answer),
                        said(again)
                    ))
                }
            }
            _ => Verdict::Failed(format!(
                "A connection was closed before any answer, {} after the first request that reached the agent ({}), and asked once more the trial got {}: one such answer can be the router's, which a restart of it gives too, so the trial tells nothing of the image, and a later trial may run.",
                seconds(start_ms),
                said(answer),
                again.map_or_else(|| "no answer".to_owned(), said)
            )),
        },
        Reading::Answered { start_ms, answer } => {
            if answer.status != 200 {
                return Verdict::Refused(format!(
                    "Its ready path {ready} answered {} through the door, {} after the first request that reached the agent, where 200 says the agent can take requests: Agent Substrate's wakeup probe and every caller read it the same way.",
                    said(answer),
                    seconds(start_ms)
                ));
            }
            let expected = expected_start(start_ms, &ran.cpu, &declared.cpu);
            if expected <= RESUME_LIMIT_SECONDS * 1000 {
                return Verdict::Holds { start_ms };
            }
            let needed = cpu_for_limit(start_ms, &ran.cpu);
            let took = if ran.cpu == declared.cpu {
                format!(
                    "Its cold start took {}, from the first request that reached the agent, at its CPU limit of {}",
                    seconds(start_ms),
                    ran.cpu
                )
            } else {
                format!(
                    "Its cold start took {}, from the first request that reached the agent, at the draft allocation's {} CPU, the size a trial runs at before anyone approves it, and the trial expects about {} at the {} CPU you declared",
                    seconds(start_ms),
                    ran.cpu,
                    seconds(expected),
                    declared.cpu
                )
            };
            Verdict::Refused(format!(
                "{took}, and an agent must answer within {RESUME_LIMIT_SECONDS} s of a cold start: Agent Substrate's router gives up on a resume at 9 s, and every resume of a session is a cold start. At {} CPU the trial expects it to start within {RESUME_LIMIT_SECONDS} s (its start's CPU-seconds, {} at {}, over {RESUME_LIMIT_SECONDS} s, rounded up to a tenth of a CPU). This is one sample, and the worker may have pulled the image for it, which a later start does not do: Tenir cannot tell the pull apart from the start yet.",
                cpu_words(needed),
                seconds(start_ms),
                ran.cpu
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_trial::{NO_ANSWER, Outcome, card_line};
    use tenir_record::values::Quantity;

    /// An answer of `class`, its request sent at `sent` ms and answered at
    /// `after` ms.
    fn a(class: Class, status: u16, said: &str, sent: u64, after: u64) -> Answer {
        Answer {
            status,
            after_ms: after,
            sent_ms: sent,
            said: said.into(),
            door: None,
            class,
        }
    }

    fn size(cpu: &str, memory: &str) -> Size {
        Size {
            cpu: Quantity::parse(cpu).unwrap(),
            memory: Quantity::parse(memory).unwrap(),
        }
    }

    /// What a row expects.
    #[derive(Debug)]
    enum Expect {
        Holds(u64),
        Refused(&'static str),
        TellsNothing(&'static str),
        NoRoom,
        NotReached,
    }

    const RESUMING: &str = "actor growth/notes--p1 is still resuming, retry";
    const NO_ROOM: &str = "actor growth/notes--p1 unavailable: no worker has room for the actor";
    const FAILED: &str = "error resuming actor growth/notes-8080--p5a17e4c05a7288ade5f6";
    const NOT_READ: &str = "growth's session driver has not read this agent's file: try again later; the driver's log has the cause";
    const CRASHED: &str = "this session has crashed before its first save, so growth's session driver has nothing to restore it to";

    /// Every order of answers the trial has been found to read, and each cell
    /// of the rule: what the table makes of it, and why.
    #[test]
    fn the_table_refuses_only_on_what_it_is_certain_of() {
        use Class::*;
        let one = || size("1", "2Gi");
        let half = || size("500m", "2Gi");
        let four = || size("4", "2Gi");
        let small = || size("1", "1Gi");
        let door_full = Answer {
            door: Some("team-full".into()),
            ..a(
                Door,
                503,
                "this team's agents hold as many requests as the door lets one team hold; try again later",
                9_000,
                9_002,
            )
        };
        #[rustfmt::skip]
        let rows: Vec<(&str, Vec<Answer>, Size, Size, Expect)> = vec![
            ("the agent's 200 at once: the start is the answer's time (the first real run's notes-twin)",
                vec![a(Agent, 200, "ok", 0, 1_303)], one(), one(), Expect::Holds(1_303)),
            ("the router's waits, then the 200: the start counts from the first request that reached the agent",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), a(Agent, 200, "ok", 9_000, 11_200)], one(), four(), Expect::Holds(11_200)),
            ("the door's own 404 while it does not serve the route yet, waited on, then the 200: the start counts from the 200's own request (the second trial of the first real run)",
                vec![a(Door, 404, "no such agent\n", 0, 31), a(Door, 404, "no such agent\n", 3_031, 3_040), a(Agent, 200, "ok", 6_040, 7_343)], one(), one(), Expect::Holds(1_303)),
            ("the driver's \"not read yet\" before the router's wait: the start counts from the wait's request",
                vec![a(Driver, 503, NOT_READ, 0, 10), a(Resuming, 503, RESUMING, 3_010, 12_010), a(Agent, 200, "ok", 12_010, 13_310)], one(), four(), Expect::Holds(10_300)),
            ("no room, then the 200: no room never reaches the agent, so a 4 s start is a 4 s start, not 9 s",
                vec![a(NoRoom, 503, NO_ROOM, 0, 5_000), a(Agent, 200, "ok", 5_000, 9_000)], half(), half(), Expect::Holds(4_000)),
            ("no room, the router's wait, then the 200: the start counts from the wait's request",
                vec![a(NoRoom, 503, NO_ROOM, 0, 5_000), a(Resuming, 503, RESUMING, 5_000, 14_000), a(Agent, 200, "ok", 14_000, 15_000)], one(), four(), Expect::Holds(10_000)),
            ("the door's team-full inside the start: the measurement tells nothing",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), door_full.clone(), a(Agent, 200, "ok", 12_002, 12_800)], one(), one(), Expect::TellsNothing("Its measurement tells nothing")),
            ("the driver's \"try later\" inside the start: the measurement tells nothing",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), a(Driver, 503, NOT_READ, 9_000, 9_010), a(Agent, 200, "ok", 12_010, 12_800)], one(), one(), Expect::TellsNothing("Its measurement tells nothing")),
            ("no room inside the start: the measurement tells nothing",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), a(NoRoom, 503, NO_ROOM, 9_000, 14_000), a(Agent, 200, "ok", 14_000, 15_000)], one(), one(), Expect::TellsNothing("Its measurement tells nothing")),
            ("the agent's own 404 on its ready path, on a clean line: refused",
                vec![a(Agent, 404, "not found", 0, 1_000)], one(), one(), Expect::Refused("answered 404")),
            ("the agent's own 500 on its ready path, after the router's wait: refused, as its own answer",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), a(Agent, 500, "internal error", 9_000, 9_100)], one(), one(), Expect::Refused("answered 500 `internal error`")),
            ("the agent's own answer after an answer of the door's inside the start: tells nothing",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), door_full.clone(), a(Agent, 500, "internal error", 12_002, 12_100)], one(), one(), Expect::TellsNothing("Its measurement tells nothing")),
            ("an agent's 403 that says the driver's words is read as the driver's: never refused, never reached",
                vec![a(Driver, 403, "the candidate route of notes is the team's scenario account's", 0, 40)], one(), one(), Expect::NotReached),
            ("the router's failed resume past the probe's time: never came up, refused (the real runs' notes-8080, 31.1 s)",
                vec![a(Resuming, 503, RESUMING, 0, 9_010), a(Resuming, 503, RESUMING, 9_010, 18_020), a(ResumeFailed, 500, FAILED, 18_020, 31_100)], one(), one(), Expect::Refused(NEVER_CAME_UP)),
            ("the router's failed resume sooner than the probe's time, as for an image a worker cannot pull: tells nothing",
                vec![a(ResumeFailed, 500, FAILED, 0, 12_000)], one(), one(), Expect::TellsNothing("sooner than its wakeup probe's")),
            ("a failed resume past the probe's time after the driver answered inside the start: tells nothing",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), a(Driver, 503, NOT_READ, 9_000, 9_010), a(ResumeFailed, 500, FAILED, 12_010, 31_000)], one(), one(), Expect::TellsNothing("Its measurement tells nothing")),
            ("a failed resume past the probe's time at less than the declared memory: tells nothing at that size",
                vec![a(ResumeFailed, 500, FAILED, 0, 31_000)], small(), one(), Expect::TellsNothing("tells nothing of the image at your size")),
            ("only connections terminated, none past the door: the image may have exited, and the trial tells nothing",
                vec![a(Terminated, 503, CONNECTION_TERMINATION, 0, 40), a(Terminated, 503, CONNECTION_TERMINATION, 3_040, 3_080)], one(), one(), Expect::TellsNothing("may have exited right after it came up")),
            ("a termination before the reaching request, then the router's wait and the 200: the start counts from the wait",
                vec![a(Terminated, 503, CONNECTION_TERMINATION, 0, 40), a(Resuming, 503, RESUMING, 3_040, 12_040), a(Agent, 200, "ok", 12_040, 13_040)], one(), four(), Expect::Holds(10_000)),
            ("a termination after the reaching request, and a second when asked once more: came up, then answered nothing",
                vec![a(Resuming, 503, RESUMING, 0, 9_010), a(Terminated, 503, CONNECTION_TERMINATION, 9_010, 9_060), a(Terminated, 503, CONNECTION_TERMINATION, 9_060, 9_090)], one(), one(), Expect::Refused(CAME_UP_THEN_NOTHING)),
            ("a termination after the reaching request, then the word that the session crashed: refused",
                vec![a(Resuming, 503, RESUMING, 0, 9_010), a(Terminated, 503, CONNECTION_TERMINATION, 9_010, 9_060), a(Crashed, 503, CRASHED, 9_060, 9_090)], one(), one(), Expect::Refused(CAME_UP_THEN_NOTHING)),
            ("a termination after the reaching request, then the router resuming again, as after its own restart: tells nothing",
                vec![a(Resuming, 503, RESUMING, 0, 9_010), a(Terminated, 503, CONNECTION_TERMINATION, 9_010, 9_060), a(Resuming, 503, RESUMING, 9_060, 18_060)], one(), one(), Expect::TellsNothing("one such answer can be the router's")),
            ("a termination after the reaching request and nothing more: tells nothing",
                vec![a(Resuming, 503, RESUMING, 0, 9_010), a(Terminated, 503, CONNECTION_TERMINATION, 9_010, 9_060)], one(), one(), Expect::TellsNothing("one such answer can be the router's")),
            ("two terminations at less than the declared memory: tells nothing at that size",
                vec![a(Resuming, 503, RESUMING, 0, 9_010), a(Terminated, 503, CONNECTION_TERMINATION, 9_010, 9_060), a(Terminated, 503, CONNECTION_TERMINATION, 9_060, 9_090)], small(), one(), Expect::TellsNothing("tells nothing of the image at your size")),
            ("a crash alone: the trial cannot tell it from a fault of the worker's, and tells nothing",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), a(Crashed, 503, CRASHED, 9_000, 31_000)], one(), one(), Expect::TellsNothing("cannot tell a crash of the image")),
            ("the router still resuming at the end of the time the start had: tells nothing, with that time",
                vec![a(Door, 404, "no such agent\n", 0, 5), a(Resuming, 503, RESUMING, 3_005, 12_005), a(Resuming, 503, RESUMING, 12_005, 21_005)], one(), one(), Expect::TellsNothing("18.0 s its start had")),
            ("no room every time: not tried, no room",
                vec![a(NoRoom, 503, NO_ROOM, 0, 5_000), a(NoRoom, 503, NO_ROOM, 5_000, 10_000)], one(), one(), Expect::NoRoom),
            ("the door alone, every time: the trial did not reach the agent",
                vec![a(Door, 404, "no such agent\n", 0, 31), a(Door, 404, "no such agent\n", 3_031, 3_040)], one(), one(), Expect::NotReached),
            ("the transport's error: tells nothing",
                vec![a(Transport, 0, "asking the door: connection refused", 0, 3)], one(), one(), Expect::TellsNothing("could not ask the door")),
            ("an answer of a class this release does not read: tells nothing",
                vec![a(Unknown, 200, "ok", 0, 1_000)], one(), one(), Expect::TellsNothing("does not read")),
            ("a line cut to nothing keeps its classes: the router's wait with no words is still the router's",
                vec![a(Resuming, 503, "", 0, 9_000), a(Agent, 200, "", 9_000, 10_000)], one(), four(), Expect::Holds(10_000)),
            ("the door's own 504 while the router waits, for an answerWithin under 9 s: the request reached it, and the start runs on",
                vec![a(TimedOut, 504, "upstream request timeout", 0, 5_010), a(Agent, 200, "ok", 5_010, 7_200)], one(), one(), Expect::Holds(7_200)),
            ("the Job's own time out on a request the router held: the start counts from it",
                vec![a(TimedOut, 0, "", 3_000, 23_000), a(Agent, 200, "ok", 23_000, 25_000)], one(), four(), Expect::Holds(22_000)),
            ("a slow start at the declared CPU: refused for it",
                vec![a(Resuming, 503, RESUMING, 0, 9_010), a(Agent, 200, "ok", 9_010, 12_000)], one(), one(), Expect::Refused("Its cold start took 12.0 s")),
            ("a slow start at the draft allocation that holds at the declared CPU",
                vec![a(Agent, 200, "ok", 0, 12_000)], one(), four(), Expect::Holds(12_000)),
            ("a start that holds at the draft allocation and not at a lower declared CPU",
                vec![a(Agent, 200, "ok", 0, 6_000)], one(), half(), Expect::Refused("about 12.0 s at the 500m CPU you declared")),
            ("the door's own 503 while it sheds load is the door's, never the agent's own answer",
                vec![a(Envoy, 503, "envoy overloaded", 0, 3), a(Agent, 200, "ok", 3_003, 4_303)], one(), one(), Expect::Holds(1_300)),
            ("the Job's own time out ended the asking: the words say nothing answered",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), a(TimedOut, 0, "", 9_000, 29_000)], one(), one(), Expect::TellsNothing("nothing answered its last request")),
            ("a termination after the reaching request with the door's answer before it: tells nothing",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), door_full, a(Terminated, 503, CONNECTION_TERMINATION, 12_002, 12_100), a(Terminated, 503, CONNECTION_TERMINATION, 12_100, 12_150)], one(), one(), Expect::TellsNothing("Its measurement tells nothing")),
        ];
        for (why, answers, ran, declared, expect) in rows {
            let seen = Seen {
                answers,
                ended: Some(204),
                error: None,
                cut: false,
            };
            let verdict = judge(&seen, "/healthz", &ran, &declared, &[]);
            let held = match (&expect, &verdict) {
                (Expect::Holds(start), Verdict::Holds { start_ms }) => start == start_ms,
                (Expect::Refused(words), Verdict::Refused(text)) => text.contains(words),
                (Expect::TellsNothing(words), Verdict::Failed(text)) => text.contains(words),
                (Expect::NoRoom, Verdict::NoRoom(_))
                | (Expect::NotReached, Verdict::NotReached(_)) => true,
                _ => false,
            };
            assert!(held, "{why}: expected {expect:?}, got {verdict:?}");
            // A pass's start is the measured one; a start is measured only
            // from the agent's own answer on a clean line.
            match verdict {
                Verdict::Holds { start_ms } => {
                    assert_eq!(measured_start(&seen), Some(start_ms), "{why}");
                }
                _ if !matches!(reading(&seen), Reading::Answered { .. }) => {
                    assert_eq!(measured_start(&seen), None, "{why}");
                }
                _ => {}
            }
        }
        // The Job could not ask, or got nothing: tells nothing.
        let error = Seen {
            error: Some("reading the token /t: missing".into()),
            ..Seen::default()
        };
        assert!(matches!(
            judge(&error, "/r", &one(), &one(), &[]),
            Verdict::Failed(_)
        ));
        assert!(matches!(
            judge(&Seen::default(), "/r", &one(), &one(), &[]),
            Verdict::Failed(_)
        ));
        assert!(NO_ANSWER.starts_with("The agent did not answer"));
    }

    /// What the Job writes for each answer: whose it is, from its status,
    /// its words and the door's header, once, as it comes.
    #[test]
    fn each_answer_is_classified_once_by_whose_it_is() {
        use Class::*;
        #[rustfmt::skip]
        let rows: [(u16, &str, Option<&str>, Class); 20] = [
            (404, "no such agent\n", None, Door),
            (404, "no such version\n", None, Door),
            (503, "the door could not reach growth's session driver", Some("no-driver"), Door),
            (503, "no healthy upstream", None, Envoy),
            (503, "upstream connect error or disconnect/reset before headers. reset reason: connection failure", None, Envoy),
            (503, "envoy overloaded", None, Envoy),
            (200, "it has crashed, but here I am", None, Agent),
            (503, CONNECTION_TERMINATION, None, Terminated),
            (504, "upstream request timeout", None, TimedOut),
            (504, "gateway timeout from my backend", None, Agent),
            (503, RESUMING, None, Resuming),
            (503, NO_ROOM, None, NoRoom),
            (500, FAILED, None, ResumeFailed),
            (500, "internal error", None, Agent),
            (503, CRASHED, None, Crashed),
            (503, "actor growth/notes--p1 is in ACTOR_STATE_CRASHED", None, Crashed),
            (503, NOT_READ, None, Driver),
            (403, "the team's trial account calls a draft version on trial alone, on its candidate route, and notes is not one there", None, Driver),
            (200, "growth's session driver", None, Agent),
            (404, "not found", None, Agent),
        ];
        for (status, said, door, class) in rows {
            assert_eq!(classify(status, said, door), class, "{status} {said}");
        }
    }

    /// What the Job does after each class: the agent's, a failed resume, a
    /// crash and the transport's error stop it; a termination is asked
    /// again after the pause before the reaching request, at once after it.
    #[test]
    fn the_job_asks_again_on_what_does_not_decide() {
        use Class::*;
        let pause = std::time::Duration::from_secs(ASK_AGAIN_AFTER_SECONDS);
        let now = std::time::Duration::ZERO;
        for class in [Agent, ResumeFailed, Crashed, Transport, Unknown] {
            assert_eq!(next(class, false), Next::Stop, "{class:?}");
        }
        for class in [Door, Driver] {
            assert_eq!(next(class, true), Next::Again(pause), "{class:?}");
        }
        for class in [Resuming, TimedOut, NoRoom] {
            assert_eq!(next(class, false), Next::Again(now), "{class:?}");
        }
        assert_eq!(next(Terminated, false), Next::Again(pause));
        assert_eq!(next(Terminated, true), Next::Again(now));
        assert!(!reaches(NoRoom) && !reaches(Door) && !reaches(Driver) && !reaches(Terminated));
    }

    /// A card for a trial that never reached the agent says why, not the
    /// conditions of a trial.
    #[test]
    fn a_trial_not_reached_says_why_on_the_card() {
        let trial = crate::draft::Trialled {
            outcome: Outcome::NotReached("the trial's Job did not reach the agent".into()),
            ran: size("1", "2Gi"),
            declared: size("1", "2Gi"),
            outside: Vec::new(),
            run: None,
        };
        let line = card_line(
            &trial,
            &tenir_record::Name::new("growth").unwrap(),
            "/healthz",
        );
        assert_eq!(
            line,
            "not tried: the trial's Job did not reach the agent; a later trial may run"
        );
    }
}
