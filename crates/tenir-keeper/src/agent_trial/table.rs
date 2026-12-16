// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a trial is certain of, in one place.
//!
//! The trial's Job reads each answer it gets once, as it comes, and writes
//! its class into its line ([`classify`]): the agent's own answer, the
//! door's (by its header or its own bodies, or only by Envoy's words), the
//! session driver's, the router's "still resuming" or "no worker has
//! room", a request held past its time, the router's failed resume, a
//! connection terminated before any answer, a session said to have
//! crashed, or the transport's error. The judge reads the classes and never
//! the words again, so a cut or filtered line cannot change a class; a
//! class this release does not read tells nothing.
//!
//! **A trial refuses an image for two things only, and says everything
//! else.** [`reading`] is the table every verdict comes from:
//!
//! - **The reaching request** is the first request answered by the agent
//!   itself, the router's "still resuming" or the router's failed resume.
//!   Nothing else reaches the agent; "no room" never does, so a start
//!   counts from the first request after the last one.
//! - **Refused: the agent's own answer is not 200,** with nothing but the
//!   router's "still resuming" between the reaching request and it.
//! - **Refused: the session never came up,** the router's failed resume at
//!   or past the wakeup probe's time from the reaching request, on the same
//!   clean line, at the size declared or more; sooner, or at less, the
//!   trial tells nothing.
//! - **Answered, with its start:** the agent's 200, with nothing but the
//!   router's "still resuming" between the reaching request and it, and
//!   nothing but the door's certain answers, the driver's or "no room"
//!   before the reaching request. The start may include the image's pull on
//!   the worker, which the trial cannot tell apart, so a start over what a
//!   resume may take is said on the card and refuses nothing.
//! - **Answered, with no start:** the agent's 200 on any other line.
//! - **Tells nothing,** with a sentence true to what was seen: a line that
//!   reaches no decision, or reaches one across anything else (a
//!   termination, a crash, a request held past its time, an answer of the
//!   door's, the driver's or "no room" inside the start, the door's Envoy
//!   words), the transport's error, a line that cannot be read; and, not
//!   tried, a line that never reached the agent, or that found no room.
//!
//! Only an answer with its start writes a mark that a later card carries.

use serde::{Deserialize, Serialize};

use super::{
    Answer, NEVER_CAME_UP, PROBE_SECONDS, SAID_CHARS_MAX, Seen, Size, Verdict, exposed_words,
    probe_words, seconds,
};
use crate::draft::{shown, shown_within};

/// Whose an answer to the trial's request is, as the Job reads it when it
/// comes and writes into its line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Class {
    /// The agent's own answer to its ready path: one the door marked so, and
    /// no other ([`classify`]).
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
    /// An answer the door did not mark as the agent's own and that is none
    /// the trial knows, or a class this release does not read: the line
    /// tells nothing.
    #[default]
    #[serde(other)]
    Unknown,
}

/// The class of an answer of `status` that said `said`, with the door's
/// refusal header `door` when it carried one, and `own` when it carried the
/// door's mark of an agent's own answer
/// ([`tenir_packs::render::door::AGENT_ANSWER_HEADER`]). The Job calls it
/// once, as the answer comes; nothing reads the words again.
///
/// **An answer is the agent's own only when the door marked it so**, here
/// and nowhere else: the door marks, on a candidate route, an answer that
/// carried Agent Substrate's router's `x-envoy-upstream-service-time`,
/// which the router adds to every answer an actor sends and to none of its
/// own replies. An answer with no mark is the door's, the driver's or the
/// router's by the door's header and their known words, for the sentences a
/// person reads, or unknown: never the agent's.
///
/// The door's own refusal header is read before the mark: the door works
/// its mark out after a driver's headers are on the answer, so a driver's
/// answer can carry both (one that set the mark on its allow keeps it on the
/// door's own refusal for a full budget, which the door does not strip), and
/// the door's refusal is the door's whatever else it carries.
pub fn classify(status: u16, said: &str, door: Option<&str>, own: bool) -> Class {
    use tenir_packs::render::door as d;
    if door.is_some() {
        return Class::Door;
    }
    if own {
        return Class::Agent;
    }
    let text = said.trim();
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
    if ENVOY_DOOR.iter().any(|w| text.starts_with(w)) {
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
    Class::Unknown
}

/// What the Job does after an answer of `class`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Asks again after this long.
    Again(std::time::Duration),
    /// Stops asking.
    Stop,
}

/// What the Job does after an answer of `class`: the agent's, a failed
/// resume, a crash or the transport's error stops it; the door's, the
/// driver's and a connection terminated are asked again after
/// [`ASK_AGAIN_AFTER_SECONDS`]; the router's waits, and a request held past
/// its time, are asked again at once.
pub fn next(class: Class) -> Next {
    let pause = std::time::Duration::from_secs(ASK_AGAIN_AFTER_SECONDS);
    match class {
        Class::Agent | Class::ResumeFailed | Class::Crashed | Class::Transport | Class::Unknown => {
            Next::Stop
        }
        Class::Door | Class::Envoy | Class::Driver | Class::Terminated => Next::Again(pause),
        Class::Resuming | Class::TimedOut | Class::NoRoom => Next::Again(std::time::Duration::ZERO),
    }
}

/// Whether an answer of `class` reaches the agent: the agent's own, the
/// router's wait for its resume, or the router's failed resume. The Job's
/// time for the start counts from the first such request after the last
/// "no room".
pub fn reaches(class: Class) -> bool {
    matches!(class, Class::Agent | Class::Resuming | Class::ResumeFailed)
}

/// How long the Job waits before it asks again after an answer of the
/// door's, the session driver's, or a connection terminated: long enough
/// not to press on them, short against a pass of the driver's.
pub const ASK_AGAIN_AFTER_SECONDS: u64 = 3;

/// Envoy's own answers, at any status: no endpoint of the router's Service,
/// none that took the connection or a fault towards it (502 among them),
/// and its overload manager's answer while it sheds load, which no local
/// reply of the door's marks.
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
const DRIVER_WORDS: [&str; 27] = [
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
    "_tenir/suspend path takes POST alone",
];

/// Whether a measured start was taken, and if not, why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    /// From the reaching request's sending to the agent's 200, on a clean
    /// line, in milliseconds.
    Measured(u64),
    /// Why no start was measured.
    NotMeasured(String),
}

/// What a trial's line shows, read by the table: the one place every
/// verdict and every measured start comes from ([`reading`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Reading<'a> {
    /// The Job could not ask, or got no answer at all.
    NoAnswers,
    /// An answer of a class this release does not read.
    Unreadable(&'a Answer),
    /// The transport's error ended the asking.
    Transport(&'a Answer),
    /// A session said to have crashed.
    Crashed(&'a Answer),
    /// No request reached the agent; every answer was a connection
    /// terminated.
    OnlyTerminations(&'a Answer),
    /// No request reached the agent; every answer was "no room".
    NoRoom(&'a Answer),
    /// No answer reached a decision, and a request was held past its time:
    /// most likely by the router while the image started, but the last
    /// request before the time ran out had only what was left of it, so a
    /// slow answer of the door's or the driver's is held past its time too.
    /// The last such answer.
    HeldOnly(&'a Answer),
    /// No request reached the agent; the last answer was this one.
    NotReached(&'a Answer),
    /// After the reaching request came an answer that was not the router's
    /// "still resuming" (`theirs`), and then the agent's own answer other
    /// than 200, or the router's failed resume (`then`), or nothing more.
    Inside {
        reaching: &'a Answer,
        theirs: &'a Answer,
        then: Option<&'a Answer>,
    },
    /// A request reached the agent, nothing else came between, and no
    /// answer of the agent's came in the time the start had.
    NoAnswer { start_ms: u64, last: &'a Answer },
    /// The agent's own answer, not 200, on a clean line from the reaching
    /// request.
    OwnAnswer { start_ms: u64, answer: &'a Answer },
    /// The router's failed resume, on a clean line from the reaching
    /// request.
    ResumeFailed { start_ms: u64, answer: &'a Answer },
    /// The agent's 200, with its start or why none was measured.
    Answered { answer: &'a Answer, start: Start },
}

/// What a refusal for a session that never came up says of what it cannot
/// tell, and how to try again.
pub const NEVER_CAME_UP_PULL: &str = "That time may include the image's pull on that worker, which Tenir cannot tell apart from its start; a push to this pull request, even with the image unchanged, runs the trial again, by when the image is on the worker.";

/// Whose an answer that is not the agent's or the router's wait is, for
/// words.
fn whose(answer: &Answer) -> &'static str {
    match answer.class {
        Class::Door => "the door's own",
        Class::Envoy => "the door's own, known only by Envoy's words",
        Class::Driver => "the team's session driver's own",
        Class::NoRoom => "Agent Substrate's that no worker had room",
        Class::Terminated => {
            "a connection closed before any answer, which an image that exits right after it comes up gives, and a router that restarts too"
        }
        Class::TimedOut => "a request held past its time",
        _ => "not the agent's",
    }
}

/// The table: what the line shows, from the classes alone.
pub fn reading(seen: &Seen) -> Reading<'_> {
    let answers = &seen.answers;
    if seen.error.is_some() || answers.is_empty() {
        return Reading::NoAnswers;
    }
    // What came before the reaching request that is neither the door's
    // certain answer, the driver's, nor "no room": it may hide a start.
    let mut before: Option<&Answer> = None;
    let mut reaching: Option<&Answer> = None;
    // What came after it that is not the router's "still resuming".
    let mut theirs: Option<&Answer> = None;
    for answer in answers {
        match answer.class {
            Class::Unknown => return Reading::Unreadable(answer),
            Class::Transport => return Reading::Transport(answer),
            Class::Crashed => return Reading::Crashed(answer),
            Class::Resuming => {
                reaching.get_or_insert(answer);
            }
            Class::Door | Class::Driver | Class::NoRoom => {
                if reaching.is_some() {
                    theirs.get_or_insert(answer);
                }
            }
            Class::Envoy | Class::Terminated | Class::TimedOut => {
                if reaching.is_some() {
                    theirs.get_or_insert(answer);
                } else {
                    before.get_or_insert(answer);
                }
            }
            Class::Agent | Class::ResumeFailed => {
                let reaching = *reaching.get_or_insert(answer);
                let start_ms = answer.after_ms.saturating_sub(reaching.sent_ms);
                if answer.class == Class::Agent && answer.status == 200 {
                    let start = match theirs.or(before) {
                        None => Start::Measured(start_ms),
                        Some(unclean) => Start::NotMeasured(format!(
                            "{} the first request that reached the agent came an answer that was {}, {}, which a start counted across may misread",
                            if theirs.is_some() { "after" } else { "before" },
                            whose(unclean),
                            said(unclean)
                        )),
                    };
                    return Reading::Answered { answer, start };
                }
                if let Some(theirs) = theirs {
                    return Reading::Inside {
                        reaching,
                        theirs,
                        then: Some(answer),
                    };
                }
                return match answer.class {
                    Class::Agent => Reading::OwnAnswer { start_ms, answer },
                    _ => Reading::ResumeFailed { start_ms, answer },
                };
            }
        }
    }
    let last = answers.last().unwrap_or_else(|| unreachable!("answers"));
    match (reaching, theirs) {
        (Some(reaching), Some(theirs)) => Reading::Inside {
            reaching,
            theirs,
            then: None,
        },
        (Some(reaching), None) => Reading::NoAnswer {
            start_ms: last.after_ms.saturating_sub(reaching.sent_ms),
            last,
        },
        (None, _) if answers.iter().all(|a| a.class == Class::Terminated) => {
            Reading::OnlyTerminations(last)
        }
        (None, _) if answers.iter().all(|a| a.class == Class::NoRoom) => Reading::NoRoom(last),
        (None, _) => match answers.iter().rev().find(|a| a.class == Class::TimedOut) {
            Some(held) => Reading::HeldOnly(held),
            None => Reading::NotReached(last),
        },
    }
}

/// The start a Job's line measured, as the table reads it: from the
/// sending of the reaching request to the agent's 200, on a clean line.
pub fn measured_start(seen: &Seen) -> Option<u64> {
    match reading(seen) {
        Reading::Answered {
            start: Start::Measured(start_ms),
            ..
        } => Some(start_ms),
        _ => None,
    }
}

/// What an answer said, as a card shows it.
fn said(answer: &Answer) -> String {
    if answer.class == Class::TimedOut && answer.status == 0 {
        return "no answer before the Job's own time ran out".to_owned();
    }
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
    let nothing = |why: String| Verdict::TellsNothing { why, tried: true };
    match reading(seen) {
        Reading::NoAnswers => nothing(match &seen.error {
            Some(error) => format!(
                "The trial's Job could not ask the door: {}.",
                shown_within(error, SAID_CHARS_MAX)
            ),
            None => "The trial's Job got no answer from the door.".into(),
        }),
        Reading::Unreadable(answer) => nothing(format!(
            "An answer came, {}, that the door did not mark as the agent's own and that is none the trial knows as the door's, the driver's or the router's: this cluster's door does not say which answers are an agent's (one rendered before this release does not), or the answer is not the agent's. The trial tells nothing of the image.",
            said(answer)
        )),
        Reading::Transport(answer) => nothing(format!(
            "The trial's Job could not ask the door: {}. The trial tells nothing of the image.",
            said(answer)
        )),
        Reading::Crashed(answer) => nothing(format!(
            "The agent's session was said to have crashed, {} after the first request: {}. The trial cannot tell a crash of the image from a fault of the worker's, so it tells nothing of the image.",
            seconds(answer.after_ms),
            said(answer)
        )),
        Reading::OnlyTerminations(last) => nothing(format!(
            "Every answer, the last {} after the first request, was {}, Envoy's words for a connection closed before any answer, and no request was seen to reach the agent: the door says so when it reaches no router, and Agent Substrate's router when an agent's process exits right after it came up. The image may exit right after it comes up, but the trial cannot tell, so it tells nothing of the image.",
            seconds(last.after_ms),
            said(last)
        )),
        Reading::HeldOnly(held) => nothing(format!(
            "No answer decided anything, and a request was held past its time ({}, {} after the first request): the router may have held it while the image started, or, for the last request before the time ran out, which had only what was left of it, the door or the session driver may have been slower than that. The trial tells nothing of the image.",
            said(held),
            seconds(held.after_ms)
        )),
        Reading::NoRoom(last) => Verdict::TellsNothing {
            why: format!(
                "no worker of the pool had room for its one session at the draft allocation of {} CPU and {} for {}: Agent Substrate answered {}",
                ran.cpu,
                ran.memory,
                seconds(last.after_ms),
                said(last)
            ),
            tried: false,
        },
        Reading::NotReached(last) => Verdict::TellsNothing {
            why: format!(
                "the trial's Job did not reach the agent: after {}, the last of its {} answers was {}, {}, and the door, the driver and a pool with no room say nothing of the image",
                seconds(last.after_ms),
                seen.answers.len(),
                whose(last),
                said(last)
            ),
            tried: false,
        },
        Reading::Inside {
            reaching,
            theirs,
            then,
        } => nothing(match then {
            Some(then) => format!(
                "Its line tells nothing: a request reached the agent {} after the first, and before the answer it ended on ({}) came one that was {}, {}. The trial tells nothing of the image.",
                seconds(reaching.sent_ms),
                said(then),
                whose(theirs),
                said(theirs)
            ),
            None => format!(
                "Its line tells nothing: a request reached the agent {} after the first, then came an answer that was {}, {}, and the agent's own answer never came. The trial tells nothing of the image.",
                seconds(reaching.sent_ms),
                whose(theirs),
                said(theirs)
            ),
        }),
        Reading::NoAnswer { start_ms, last } => nothing(format!(
            "{} the {} its start had: the router still answered {} at its end. Nothing of the agent's answered, which the trial cannot tell from a router that does not answer, so it tells nothing of the image.",
            super::NO_ANSWER,
            seconds(start_ms),
            said(last)
        )),
        Reading::ResumeFailed { start_ms, answer } => {
            if start_ms < PROBE_SECONDS * 1000 {
                nothing(format!(
                    "Agent Substrate's router answered {} {} after the first request that reached the agent, its own words that the session's resume failed, sooner than its wakeup probe's {PROBE_SECONDS} seconds: something other than the image may have failed the resume, such as a worker that could not pull the staged image, so the trial tells nothing of the image.",
                    said(answer),
                    seconds(start_ms)
                ))
            } else if smaller {
                nothing(format!(
                    "{NEVER_CAME_UP}: after {}, Agent Substrate's router answered {}, at the draft allocation of {} CPU and {}, less than the {} CPU and {} you declared: an agent that needs more than that may not come up there, so the trial tells nothing of the image at your size.",
                    seconds(start_ms),
                    said(answer),
                    ran.cpu,
                    ran.memory,
                    declared.cpu,
                    declared.memory
                ))
            } else {
                Verdict::Refused(format!(
                    "{NEVER_CAME_UP}: {} after the first request that reached the agent, Agent Substrate's router answered {}, its own words that the session's resume failed, not the agent's. {}, and got no 200 before it gave up: that is what an image that listens on another port, or takes longer than {PROBE_SECONDS} seconds to start, looks like.{} {NEVER_CAME_UP_PULL}",
                    seconds(start_ms),
                    said(answer),
                    probe_words(raw_ready),
                    exposed_words(exposed)
                ))
            }
        }
        Reading::OwnAnswer { start_ms, answer } => Verdict::Refused(format!(
            "Its ready path {ready} answered {} through the door, {} after the first request that reached the agent, where 200 says the agent can take requests: Agent Substrate's wakeup probe and every caller read it the same way.",
            said(answer),
            seconds(start_ms)
        )),
        Reading::Answered { start, .. } => Verdict::Answered(start),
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

    /// What a row expects the card to read.
    #[derive(Debug)]
    enum Expect {
        /// Refused, with these words.
        Refused(&'static str),
        /// Proposed, with this measured start.
        Measured(u64),
        /// Proposed, with no start, for this reason.
        NotMeasured(&'static str),
        /// The trial tells nothing, in these words; tried or not.
        TellsNothing(&'static str, bool),
    }

    const RESUMING: &str = "actor growth/notes--p1 is still resuming, retry";
    const NO_ROOM: &str = "actor growth/notes--p1 unavailable: no worker has room for the actor";
    const FAILED: &str = "error resuming actor growth/notes-8080--p5a17e4c05a7288ade5f6";
    const NOT_READ: &str = "growth's session driver has not read this agent's file: try again later; the driver's log has the cause";
    const CRASHED: &str = "this session has crashed before its first save, so growth's session driver has nothing to restore it to";

    /// Every order of answers the trial has been found to read, and each cell
    /// of the rule: what the card reads now, and why. Two refusals only.
    #[test]
    fn the_table_refuses_for_two_things_only_and_says_the_rest() {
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
        let term = |sent: u64, after: u64| a(Terminated, 503, CONNECTION_TERMINATION, sent, after);
        #[rustfmt::skip]
        let rows: Vec<(&str, Vec<Answer>, Size, Size, Expect)> = vec![
            // The two refusals.
            ("the agent's own 404 on its ready path: refused",
                vec![a(Agent, 404, "not found", 0, 1_000)], one(), one(), Expect::Refused("answered 404")),
            ("the agent's own 500 after the router's wait: refused, as its own answer",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), a(Agent, 500, "internal error", 9_000, 9_100)], one(), one(), Expect::Refused("answered 500 `internal error`")),
            ("the router's failed resume past the probe's time: never came up, refused (the real runs' notes-8080, 31.1 s)",
                vec![a(Resuming, 503, RESUMING, 0, 9_010), a(Resuming, 503, RESUMING, 9_010, 18_020), a(ResumeFailed, 500, FAILED, 18_020, 31_100)], one(), one(), Expect::Refused(NEVER_CAME_UP)),
            ("never came up says that its time may include the pull, and that a push runs the trial again",
                vec![a(ResumeFailed, 500, FAILED, 0, 31_100)], one(), one(), Expect::Refused(NEVER_CAME_UP_PULL)),
            // A 200, with its start.
            ("the agent's 200 at once (the first real run's notes-twin)",
                vec![a(Agent, 200, "ok", 0, 1_303)], one(), one(), Expect::Measured(1_303)),
            ("the router's wait, then the 200: from the first request that reached the agent",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), a(Agent, 200, "ok", 9_000, 11_200)], one(), four(), Expect::Measured(11_200)),
            ("the door's own 404 while it does not serve the route yet, then the 200 (the second trial of the first real run)",
                vec![a(Door, 404, "no such agent\n", 0, 31), a(Door, 404, "no such agent\n", 3_031, 3_040), a(Agent, 200, "ok", 6_040, 7_343)], one(), one(), Expect::Measured(1_303)),
            ("the driver's \"not read yet\" before the router's wait",
                vec![a(Driver, 503, NOT_READ, 0, 10), a(Resuming, 503, RESUMING, 3_010, 12_010), a(Agent, 200, "ok", 12_010, 13_310)], one(), four(), Expect::Measured(10_300)),
            ("no room, then the 200: no room never reaches the agent, so a 4 s start is a 4 s start, not 9 s",
                vec![a(NoRoom, 503, NO_ROOM, 0, 5_000), a(Agent, 200, "ok", 5_000, 9_000)], half(), half(), Expect::Measured(4_000)),
            ("no room, the router's wait, then the 200",
                vec![a(NoRoom, 503, NO_ROOM, 0, 5_000), a(Resuming, 503, RESUMING, 5_000, 14_000), a(Agent, 200, "ok", 14_000, 15_000)], one(), four(), Expect::Measured(10_000)),
            ("a line cut to nothing keeps its classes",
                vec![a(Resuming, 503, "", 0, 9_000), a(Agent, 200, "", 9_000, 10_000)], one(), four(), Expect::Measured(10_000)),
            ("a slow start is measured and said, never refused: 12 s at the declared CPU",
                vec![a(Resuming, 503, RESUMING, 0, 9_010), a(Agent, 200, "ok", 9_010, 12_000)], one(), one(), Expect::Measured(12_000)),
            ("a slow start at the draft allocation that holds at the declared CPU",
                vec![a(Agent, 200, "ok", 0, 12_000)], one(), four(), Expect::Measured(12_000)),
            ("a start that holds at the draft allocation and not at a lower declared CPU: measured, said, proposed",
                vec![a(Agent, 200, "ok", 0, 6_000)], one(), half(), Expect::Measured(6_000)),
            ("a slow start at less memory than declared: measured, proposed",
                vec![a(Agent, 200, "ok", 0, 12_000)], small(), one(), Expect::Measured(12_000)),
            ("an agent's 200 that says the session crashed is the agent's 200",
                vec![a(Agent, 200, "it has crashed, but here I am", 0, 900)], one(), one(), Expect::Measured(900)),
            // A 200 with no start.
            ("the door's team-full inside the start",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), door_full.clone(), a(Agent, 200, "ok", 12_002, 12_800)], one(), one(), Expect::NotMeasured("after the first request")),
            ("the driver's \"try later\" inside the start",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), a(Driver, 503, NOT_READ, 9_000, 9_010), a(Agent, 200, "ok", 12_010, 12_800)], one(), one(), Expect::NotMeasured("after the first request")),
            ("no room inside the start",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), a(NoRoom, 503, NO_ROOM, 9_000, 14_000), a(Agent, 200, "ok", 14_000, 15_000)], one(), one(), Expect::NotMeasured("after the first request")),
            ("the door's overload answer before the 200: the door's, never the agent's, but Envoy-worded, so no start",
                vec![a(Envoy, 503, "envoy overloaded", 0, 3), a(Agent, 200, "ok", 3_003, 4_303)], one(), one(), Expect::NotMeasured("known only by Envoy's words")),
            ("a termination before the reaching request, then a fast 200: it may hide an earlier start",
                vec![term(0, 40), a(Agent, 200, "ok", 3_040, 3_300)], one(), one(), Expect::NotMeasured("before the first request")),
            ("a termination before the router's wait and the 200",
                vec![term(0, 40), a(Resuming, 503, RESUMING, 3_040, 12_040), a(Agent, 200, "ok", 12_040, 13_040)], one(), four(), Expect::NotMeasured("before the first request")),
            ("a 200 as the answer after a termination past the reaching request",
                vec![a(Resuming, 503, RESUMING, 0, 9_010), term(9_010, 9_060), a(Agent, 200, "ok", 12_060, 12_500)], one(), one(), Expect::NotMeasured("after the first request")),
            ("the door's own 504 while the router waits: a request held past its time, so no start",
                vec![a(TimedOut, 504, "upstream request timeout", 0, 5_010), a(Agent, 200, "ok", 5_010, 7_200)], one(), one(), Expect::NotMeasured("held past its time")),
            ("a timeout that cuts a \"no room\" hold, then the 200",
                vec![a(TimedOut, 504, "upstream request timeout", 0, 2_000), a(Agent, 200, "ok", 2_000, 6_000)], one(), one(), Expect::NotMeasured("held past its time")),
            ("the Job's own time out on a request, then the 200",
                vec![a(TimedOut, 0, "", 3_000, 23_000), a(Agent, 200, "ok", 23_000, 25_000)], one(), four(), Expect::NotMeasured("held past its time")),
            // Tells nothing.
            ("the agent's own 500 after the door's answer inside the start: tells nothing",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), door_full.clone(), a(Agent, 500, "internal error", 12_002, 12_100)], one(), one(), Expect::TellsNothing("Its line tells nothing", true)),
            ("an agent's 403 that says the driver's words is the driver's: not tried, never refused",
                vec![a(Driver, 403, "the candidate route of notes is the team's scenario account's", 0, 40)], one(), one(), Expect::TellsNothing("did not reach the agent", false)),
            ("a failed resume sooner than the probe's time, as for an image a worker cannot pull",
                vec![a(ResumeFailed, 500, FAILED, 0, 12_000)], one(), one(), Expect::TellsNothing("sooner than its wakeup probe's", true)),
            ("a failed resume past the probe's time after the driver answered inside the start",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), a(Driver, 503, NOT_READ, 9_000, 9_010), a(ResumeFailed, 500, FAILED, 12_010, 31_000)], one(), one(), Expect::TellsNothing("Its line tells nothing", true)),
            ("a failed resume past the probe's time at less memory than declared",
                vec![a(ResumeFailed, 500, FAILED, 0, 31_000)], small(), one(), Expect::TellsNothing("at your size", true)),
            ("only connections terminated: the image may exit right after it comes up",
                vec![term(0, 40), term(3_040, 3_080)], one(), one(), Expect::TellsNothing("may exit right after it comes up", true)),
            ("two terminations after the reaching request, as a router restart gives too",
                vec![a(Resuming, 503, RESUMING, 0, 9_010), term(9_010, 9_060), term(12_060, 12_090)], one(), one(), Expect::TellsNothing("Its line tells nothing", true)),
            ("a termination, then the word that the session crashed",
                vec![a(Resuming, 503, RESUMING, 0, 9_010), term(9_010, 9_060), a(Crashed, 503, CRASHED, 12_060, 12_090)], one(), one(), Expect::TellsNothing("said to have crashed", true)),
            ("a termination, then the router resuming again",
                vec![a(Resuming, 503, RESUMING, 0, 9_010), term(9_010, 9_060), a(Resuming, 503, RESUMING, 12_060, 21_060)], one(), one(), Expect::TellsNothing("Its line tells nothing", true)),
            ("a termination after the reaching request, then the door's answer",
                vec![a(Resuming, 503, RESUMING, 0, 9_010), term(9_010, 9_060), a(Door, 404, "no such agent\n", 12_060, 12_070)], one(), one(), Expect::TellsNothing("Its line tells nothing", true)),
            ("a crash alone",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), a(Crashed, 503, CRASHED, 9_000, 31_000)], one(), one(), Expect::TellsNothing("cannot tell a crash of the image", true)),
            ("the router still resuming at the end of the time the start had: nothing answered",
                vec![a(Door, 404, "no such agent\n", 0, 5), a(Resuming, 503, RESUMING, 3_005, 12_005), a(Resuming, 503, RESUMING, 12_005, 21_005)], one(), one(), Expect::TellsNothing("18.0 s its start had", true)),
            ("the Job's own time out ended the asking: nothing answered",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), a(TimedOut, 0, "", 9_000, 29_000)], one(), one(), Expect::TellsNothing("held past its time", true)),
            ("no room every time: not tried",
                vec![a(NoRoom, 503, NO_ROOM, 0, 5_000), a(NoRoom, 503, NO_ROOM, 5_000, 10_000)], one(), one(), Expect::TellsNothing("no worker of the pool had room", false)),
            ("the door alone, every time: not tried",
                vec![a(Door, 404, "no such agent\n", 0, 31), a(Door, 404, "no such agent\n", 3_031, 3_040)], one(), one(), Expect::TellsNothing("did not reach the agent", false)),
            ("the door's overload answer alone: not tried",
                vec![a(Envoy, 503, "envoy overloaded", 0, 3)], one(), one(), Expect::TellsNothing("did not reach the agent", false)),
            ("only requests held past their time: tried, and tells nothing",
                vec![a(TimedOut, 504, "upstream request timeout", 0, 2_000), a(TimedOut, 504, "upstream request timeout", 2_000, 4_000)], one(), one(), Expect::TellsNothing("held past its time", true)),
            ("the door's answer, then a request held past its time: tried, and tells nothing",
                vec![a(Door, 404, "no such agent\n", 0, 31), a(TimedOut, 0, "", 3_031, 23_031)], one(), one(), Expect::TellsNothing("the router may have held it while the image started", true)),
            ("the transport's error",
                vec![a(Transport, 0, "asking the door: connection refused", 0, 3)], one(), one(), Expect::TellsNothing("could not ask the door", true)),
            ("Envoy's answer inside the start, then the agent's own 500: tells nothing, and says the answer it ended on",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), a(Envoy, 503, "envoy overloaded", 9_000, 9_002), a(Agent, 500, "internal error", 12_002, 12_100)], one(), one(), Expect::TellsNothing("before the answer it ended on (500 `internal error`)", true)),
            ("a termination before the reaching request, then the agent's own 404: refused, as the line after the reaching request is clean",
                vec![term(0, 40), a(Agent, 404, "not found", 3_040, 3_300)], one(), one(), Expect::Refused("answered 404")),
            ("the door's answer inside the start, and the agent's own answer never came",
                vec![a(Resuming, 503, RESUMING, 0, 9_000), door_full.clone(), a(Resuming, 503, RESUMING, 12_002, 21_002)], one(), one(), Expect::TellsNothing("and the agent's own answer never came", true)),
            ("an answer the door did not mark as the agent's own: an older door says nothing of whose an answer is, so a 200 is no pass",
                vec![a(Unknown, 200, "ok", 0, 1_000)], one(), one(), Expect::TellsNothing("does not say which answers are an agent's", true)),
            ("an empty-body 404 with no mark, as Envoy's when it finds no route, is no refusal",
                vec![a(Unknown, 404, "", 0, 20)], one(), one(), Expect::TellsNothing("did not mark as the agent's own", true)),
            ("Envoy's 502 for a fault towards the router is the door's, never the agent's: not tried",
                vec![a(Envoy, 502, "upstream connect error or disconnect/reset before headers. reset reason: protocol error", 0, 20)], one(), one(), Expect::TellsNothing("did not reach the agent", false)),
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
                (Expect::Refused(words), Verdict::Refused(text)) => text.contains(words),
                (Expect::Measured(start), Verdict::Answered(Start::Measured(ms))) => start == ms,
                (Expect::NotMeasured(words), Verdict::Answered(Start::NotMeasured(text))) => {
                    text.contains(words)
                }
                (Expect::TellsNothing(words, tried), Verdict::TellsNothing { why, tried: was }) => {
                    why.contains(words) && tried == was
                }
                _ => false,
            };
            assert!(held, "{why}: expected {expect:?}, got {verdict:?}");
            let measured = match &verdict {
                Verdict::Answered(Start::Measured(ms)) => Some(*ms),
                _ => None,
            };
            assert_eq!(measured_start(&seen), measured, "{why}");
        }
        // The Job could not ask, or got nothing: tells nothing.
        let error = Seen {
            error: Some("reading the token /t: missing".into()),
            ..Seen::default()
        };
        assert!(matches!(
            judge(&error, "/r", &one(), &one(), &[]),
            Verdict::TellsNothing { tried: true, .. }
        ));
        assert!(matches!(
            judge(&Seen::default(), "/r", &one(), &one(), &[]),
            Verdict::TellsNothing { tried: true, .. }
        ));
        assert!(NO_ANSWER.starts_with("The agent did not answer"));
        // What an owner does after a refusal says the probe's own time, and
        // nothing of a start's 8 seconds.
        assert!(
            crate::agent_trial::WHAT_NEXT.contains(&format!("{PROBE_SECONDS} seconds")),
            "{}",
            crate::agent_trial::WHAT_NEXT
        );
        assert!(!crate::agent_trial::WHAT_NEXT.contains("8 seconds"));
    }

    /// The card for a slow start: the start, that it may include the pull,
    /// that it is over what a resume may take at the declared CPU and what
    /// to do; and that the image is proposed all the same.
    #[test]
    fn a_slow_start_is_said_on_the_card_and_proposed() {
        let trial = crate::draft::Trialled {
            outcome: Outcome::Passed(Start::Measured(6_000)),
            ran: size("1", "2Gi"),
            declared: size("500m", "2Gi"),
            outside: Vec::new(),
            run: None,
        };
        let line = card_line(
            &trial,
            &tenir_record::Name::new("growth").unwrap(),
            "/healthz",
        );
        for words in [
            crate::agent_trial::answered_words("/healthz"),
            crate::agent_trial::start_words(6_000),
            crate::agent_trial::PULL_WORDS.to_owned(),
            format!(
                "about 12.0 s at your 500m CPU, by its CPU-seconds, which counts any pull as start: {}",
                crate::agent_trial::over_the_limit()
            ),
            "raise allocation.cpu to 800m or more, or make the image start sooner".to_owned(),
            "Tenir proposes it all the same".to_owned(),
        ] {
            assert!(line.contains(&words), "{words}: {line}");
        }
        // A pass with no start says why.
        let unmeasured = crate::draft::Trialled {
            outcome: Outcome::Passed(Start::NotMeasured(
                "a request was held past its time".into(),
            )),
            ..trial
        };
        let line = card_line(
            &unmeasured,
            &tenir_record::Name::new("growth").unwrap(),
            "/healthz",
        );
        assert!(
            line.contains("cold start: not measured, since a request was held past its time"),
            "{line}"
        );
        assert!(!line.contains(crate::agent_trial::PULL_WORDS), "{line}");
        assert!(line.contains(crate::agent_trial::RUN_AGAIN), "{line}");
        // So does a trial that tells nothing.
        let nothing = crate::draft::Trialled {
            outcome: Outcome::TellsNothing("a crash".into()),
            ..unmeasured
        };
        let line = card_line(
            &nothing,
            &tenir_record::Name::new("growth").unwrap(),
            "/healthz",
        );
        assert!(
            line.ends_with(&format!(
                "{} · {}",
                crate::agent_trial::RUN_AGAIN,
                crate::agent_trial::TRIED_ONCE_MORE
            )),
            "{line}"
        );
    }

    /// What the Job writes for each answer: whose it is, from its status,
    /// its words and the door's header, once, as it comes.
    #[test]
    fn each_answer_is_classified_once_by_whose_it_is() {
        use Class::*;
        let terminated = CONNECTION_TERMINATION;
        let protocol = "upstream connect error or disconnect/reset before headers. reset reason: protocol error";
        // Status, words, the door's header, the door's mark, and the class.
        #[rustfmt::skip]
        let rows: [(u16, &str, Option<&str>, bool, Class); 29] = [
            // The agent's own: the door's mark, whatever the words.
            (200, "ok", None, true, Agent),
            (404, "not found", None, true, Agent),
            (404, "", None, true, Agent),
            (500, "internal error", None, true, Agent),
            (503, RESUMING, None, true, Agent),
            (503, terminated, None, true, Agent),
            (200, "it has crashed, but here I am", None, true, Agent),
            // No mark: never the agent's.
            (200, "ok", None, false, Unknown),
            (404, "not found", None, false, Unknown),
            (404, "", None, false, Unknown),
            (500, "internal error", None, false, Unknown),
            (504, "gateway timeout from my backend", None, false, Unknown),
            (200, "growth's session driver", None, false, Unknown),
            (404, "no such agent\n", None, false, Door),
            (404, "no such version\n", None, false, Door),
            (503, "the door could not reach growth's session driver", Some("no-driver"), false, Door),
            // The door's own refusal is the door's, whatever mark a
            // driver's answer brought onto it.
            (503, "growth's budget at the door is full", Some("team-full"), true, Door),
            (200, "ok", Some("team-full"), true, Door),
            (503, "no healthy upstream", None, false, Envoy),
            (503, "upstream connect error or disconnect/reset before headers. reset reason: connection failure", None, false, Envoy),
            (502, protocol, None, false, Envoy),
            (503, "envoy overloaded", None, false, Envoy),
            (503, terminated, None, false, Terminated),
            (504, "upstream request timeout", None, false, TimedOut),
            (503, NO_ROOM, None, false, NoRoom),
            (500, FAILED, None, false, ResumeFailed),
            (503, CRASHED, None, false, Crashed),
            (503, NOT_READ, None, false, Driver),
            (403, "the team's trial account calls a draft version on trial alone, on its candidate route, and notes is not one there", None, false, Driver),
        ];
        for (status, said, door, own, class) in rows {
            assert_eq!(
                classify(status, said, door, own),
                class,
                "{status} {said} {own}"
            );
        }
        assert_eq!(classify(503, RESUMING, None, false), Resuming);
    }

    /// What the Job does after each class: the agent's, a failed resume, a
    /// crash and the transport's error stop it; the door's, the driver's and
    /// a termination are asked again after the pause, the router's at once.
    #[test]
    fn the_job_asks_again_on_what_does_not_decide() {
        use Class::*;
        let pause = std::time::Duration::from_secs(ASK_AGAIN_AFTER_SECONDS);
        let now = std::time::Duration::ZERO;
        for class in [Agent, ResumeFailed, Crashed, Transport, Unknown] {
            assert_eq!(next(class), Next::Stop, "{class:?}");
        }
        for class in [Door, Envoy, Driver, Terminated] {
            assert_eq!(next(class), Next::Again(pause), "{class:?}");
        }
        for class in [Resuming, TimedOut, NoRoom] {
            assert_eq!(next(class), Next::Again(now), "{class:?}");
        }
        for class in [NoRoom, Door, Envoy, Driver, Terminated, TimedOut, Crashed] {
            assert!(!reaches(class), "{class:?}");
        }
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
            format!(
                "not tried: the trial's Job did not reach the agent; the next card of this declaration runs the trial again; {}",
                crate::agent_trial::TRIED_AFTER
            )
        );
    }
}
