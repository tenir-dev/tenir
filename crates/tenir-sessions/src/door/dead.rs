// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A dead process: what the door's access log must show before the driver
//! reverts a session Agent Substrate still reads `RUNNING`.
//!
//! An agent's process that exits inside a sandbox that keeps running
//! leaves the session `RUNNING` in Agent Substrate, which has no call that
//! says whether an actor's process lives, and reads the wake-up probe only
//! at a wake-up. Its router then answers every request to the session
//! itself, with `503` and Envoy's words for a connection reset before the
//! answer's headers ([`CONNECTION_TERMINATION`]). On a real Agent Substrate the
//! door's log line for that answer carried no response flag, Envoy's
//! details `via_upstream` (the door passed the router's answer on), a body
//! of 95 bytes, and no `x-envoy-upstream-service-time`: the router adds
//! that header to every answer an actor's process sends, after the process
//! has sent it, so an agent cannot take it off. An agent's own `503`
//! carries it.
//!
//! That line does not tell a dead process from a living one that closed
//! one connection without answering (a handler that panics), nor from a
//! request the driver's own suspend, revert or end cut. So:
//!
//! - **Which lines count** ([`said_of`]): status 503, details
//!   `via_upstream`, no response flag, a body as long as
//!   [`CONNECTION_TERMINATION`], and no service-time header. A line with the
//!   service-time header is an answer of the agent's own process, whatever
//!   its status, and forgets any line counted before it. Any other line
//!   changes nothing.
//! - **Two requests, not one** ([`Dead::termination`]): the session is
//!   taken as dead when the lines of two different requests count, the
//!   second let in at least [`DEAD_APART`] after the first one's 503 was
//!   sent, with no answer of the agent's own process sent at or after the
//!   first, both in one term of the lease. One line alone is forgotten
//!   after [`DEAD_KEPT`].
//! - **The guard**: no line counts whose request was let in before this
//!   replica had led for the agent's answer limit and the time a log line
//!   takes, or before the end of the driver's own last suspend, revert or
//!   end of the session, or of the open of a session under its name
//!   ([`crate::driver::Driver::cut_since`], asked by the door when the
//!   proof is complete and by the driver again under the session's lock).
//!   The driver reads the session first and reverts only one it reads
//!   `RUNNING`; one proof is one ask, never repeated.
//! - **No save meanwhile** ([`Dead::held`]): while a counted line is held
//!   for a session, until its own process answers, the line is forgotten
//!   or the revert asked is over, the session gets no save at `saveEvery`
//!   and no idle suspend: a save then would keep the files as a dying
//!   process may have left them in place of the last save taken at a quiet
//!   moment, the one a revert goes back to. A suspend to make room, a
//!   drain and an end are as ever.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use tokio::time::Instant;

use super::envoy;
use super::envoy::CONNECTION_TERMINATION;

/// How long one counted line is remembered, waiting for a second request's:
/// a minute. A caller that retries within it, after a second or more, gives
/// the proof; one that sends a request a minute or more apart never does,
/// and reads the router's 503 until it ends the session.
pub const DEAD_KEPT: Duration = Duration::from_secs(60);

/// How long after the first counted 503 was sent the second request must
/// have been let in: a second, so that two requests sent at once, which a
/// handler that panics can close together, are not two in a row.
pub const DEAD_APART: Duration = Duration::from_secs(1);

/// The most sessions whose lines this keeps at once: past it, the oldest
/// counted lines are forgotten.
const KEPT_MOST: usize = 10_000;

/// What a log line of a request this replica let in says of the agent's
/// process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Said {
    /// Agent Substrate's router answered itself: a connection terminated
    /// before the answer's headers.
    RouterTermination,
    /// The agent's own process answered (the router's service-time header).
    OwnAnswer,
    /// Agent Substrate's router answered a 503 itself with other words, such
    /// as its refusal of a session it reads crashed: no proof of anything,
    /// and a reason to read the session again (`Door::look_again`).
    RouterOther,
    /// Neither: the door's own reply, a refusal, a line with flags.
    Other,
}

/// The router's `x-envoy-upstream-service-time`, as the door's metadata
/// carries it, if the answer had it.
fn service_time(common: Option<&envoy::AccessLogCommon>) -> Option<String> {
    common
        .and_then(|c| c.metadata.as_ref())
        .and_then(|m| m.filter_metadata.get(super::ANSWER_METADATA))
        .and_then(|s| s.fields.get(super::ANSWER_SERVICE_TIME))
        .and_then(|v| match &v.kind {
            Some(prost_types::value::Kind::StringValue(text)) => Some(text.clone()),
            Some(prost_types::value::Kind::NumberValue(n)) => Some(n.to_string()),
            _ => None,
        })
}

/// What `entry` says of the agent's process ([`Said`]).
pub fn said_of(entry: &envoy::HttpAccessLogEntry) -> Said {
    let common = entry.common_properties.as_ref();
    if service_time(common).is_some() {
        return Said::OwnAnswer;
    }
    let Some(response) = entry.response.as_ref() else {
        return Said::Other;
    };
    let flagged = common
        .and_then(|c| c.response_flags.as_ref())
        .is_some_and(|f| f.codes() != "-");
    if response.response_code != Some(503)
        || response.response_code_details != "via_upstream"
        || flagged
    {
        Said::Other
    } else if response.response_body_bytes == CONNECTION_TERMINATION.len() as u64 {
        Said::RouterTermination
    } else {
        Said::RouterOther
    }
}

/// One counted line: its request, when this replica let it in, when the
/// door sent its 503, and the term it came in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counted {
    pub request: String,
    pub since: Instant,
    pub sent: Instant,
    pub term: u64,
}

/// Two counted lines of one session that make the proof.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proof {
    pub actor: String,
    pub first: Counted,
    pub second: Counted,
}

/// The lines counted for each session, and when its own process last
/// answered.
#[derive(Debug, Default)]
pub struct Dead {
    first: HashMap<String, Counted>,
    /// When each session's process last answered (the end of its answer),
    /// for [`DEAD_KEPT`].
    own: HashMap<String, Instant>,
    /// The sessions whose revert is asked and not yet answered: their lines
    /// count for nothing meanwhile.
    asking: HashSet<String>,
}

impl Dead {
    /// Forgets what is older than [`DEAD_KEPT`] at `now`.
    fn forget(&mut self, now: Instant) {
        self.first
            .retain(|_, c| now.saturating_duration_since(c.sent) < DEAD_KEPT);
        self.own
            .retain(|_, at| now.saturating_duration_since(*at) < DEAD_KEPT);
    }

    /// The agent's own process of `actor` answered a request, its answer
    /// ending at `sent`: a line counted before it is forgotten.
    pub fn own_answer(&mut self, actor: &str, sent: Instant, now: Instant) {
        self.forget(now);
        if self.first.get(actor).is_some_and(|c| c.sent <= sent) {
            self.first.remove(actor);
        }
        if self.own.len() >= KEPT_MOST && !self.own.contains_key(actor) {
            self.own.clear();
        }
        let at = self.own.entry(actor.to_owned()).or_insert(sent);
        *at = (*at).max(sent);
    }

    /// A counted line of `actor` came at `now`: the proof when it is the
    /// second of two requests in a row ([`Dead`]'s rules), and then the
    /// session is asked for; else it is kept as the first.
    pub fn termination(&mut self, actor: &str, line: Counted, now: Instant) -> Option<Proof> {
        self.forget(now);
        if self.asking.contains(actor) {
            return None;
        }
        // An answer of its own process sent at or after this 503.
        if self.own.get(actor).is_some_and(|at| *at >= line.sent) {
            return None;
        }
        if let Some(first) = self.first.get(actor)
            && first.request != line.request
            && first.term == line.term
            && line.since >= first.sent + DEAD_APART
            && self.own.get(actor).is_none_or(|at| *at < first.sent)
        {
            let first = self.first.remove(actor)?;
            self.asking.insert(actor.to_owned());
            return Some(Proof {
                actor: actor.to_owned(),
                first,
                second: line,
            });
        }
        // The same request's line again, or one that cannot be the second:
        // the later is kept as the first.
        if self
            .first
            .get(actor)
            .is_some_and(|f| f.request == line.request)
        {
            return None;
        }
        if self.first.len() >= KEPT_MOST && !self.first.contains_key(actor) {
            self.first.clear();
        }
        self.first.insert(actor.to_owned(), line);
        None
    }

    /// Whether the process of `actor` answered a request whose answer ended
    /// at or after `at`.
    pub fn answered_since(&self, actor: &str, at: Instant) -> bool {
        self.own.get(actor).is_some_and(|own| *own >= at)
    }

    /// The revert asked for `actor` was answered.
    pub fn answered(&mut self, actor: &str) {
        self.asking.remove(actor);
    }

    /// Whether a counted 503 of `actor` is held at `now`: a line kept as the
    /// first of two, not yet forgotten ([`DEAD_KEPT`]) nor cleared by an
    /// answer of its own process, or a revert asked for it and not yet
    /// answered. Meanwhile the session gets no save at `saveEvery` and no
    /// idle suspend: either would be a save of the files as a dying process
    /// may have left them, in place of the last one taken at a quiet moment.
    pub fn held(&self, actor: &str, now: Instant) -> bool {
        self.asking.contains(actor)
            || self
                .first
                .get(actor)
                .is_some_and(|c| now.saturating_duration_since(c.sent) < DEAD_KEPT)
    }

    /// Whether a line of `actor` is kept as a first one.
    #[cfg(test)]
    pub fn holds(&self, actor: &str) -> bool {
        self.first.contains_key(actor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = "notes--4ba13c78d3e344cc5f8a";

    fn counted(request: &str, since: Instant, sent: Instant) -> Counted {
        Counted {
            request: request.to_owned(),
            since,
            sent,
            term: 1,
        }
    }

    /// The router's words are the 95 bytes a real Agent Substrate gave.
    #[test]
    fn the_router_s_words_are_95_bytes() {
        assert_eq!(CONNECTION_TERMINATION.len(), 95);
    }

    /// Two requests in a row, a second apart: the proof, once.
    /// One line alone, or two lines of one request, are none.
    #[test]
    fn two_requests_in_a_row_make_the_proof_and_one_request_none() {
        let t = Instant::now();
        let mut dead = Dead::default();
        let first = counted("r1", t, t + Duration::from_millis(10));
        assert_eq!(dead.termination(S, first.clone(), t), None);
        // The same request's line again (a retry inside Envoy, a line sent
        // twice): one request, even when it says it was let in later.
        assert_eq!(dead.termination(S, first.clone(), t), None);
        let mut again = first.clone();
        again.since = t + Duration::from_millis(1100);
        again.sent = t + Duration::from_millis(1110);
        assert_eq!(dead.termination(S, again, t), None);
        assert!(dead.holds(S));
        let second = counted(
            "r2",
            t + Duration::from_millis(1100),
            t + Duration::from_millis(1110),
        );
        let proof = dead.termination(S, second.clone(), t).unwrap();
        assert_eq!(proof.first, first);
        assert_eq!(proof.second, second);
        // Asked: a third line asks nothing until the answer.
        let third = counted("r3", t + Duration::from_secs(3), t + Duration::from_secs(3));
        assert_eq!(dead.termination(S, third, t), None);
    }

    /// A second request let in less than a second after the first one's 503
    /// was sent is not the second of two in a row.
    #[test]
    fn a_second_request_let_in_within_a_second_of_the_first_s_503_is_no_proof() {
        let t = Instant::now();
        let mut dead = Dead::default();
        dead.termination(S, counted("r1", t, t + Duration::from_millis(10)), t);
        let close = counted(
            "r2",
            t + Duration::from_millis(500),
            t + Duration::from_millis(510),
        );
        assert_eq!(dead.termination(S, close, t), None);
    }

    /// One line alone is forgotten after [`DEAD_KEPT`]: a second request a
    /// minute later makes no proof with it.
    #[test]
    fn one_line_alone_is_forgotten_after_a_minute() {
        let t = Instant::now();
        let mut dead = Dead::default();
        dead.termination(S, counted("r1", t, t), t);
        let later = t + DEAD_KEPT + Duration::from_millis(1);
        assert_eq!(
            dead.termination(S, counted("r2", later, later), later),
            None
        );
        assert!(dead.holds(S), "the later is the first now");
    }

    /// An answer of the agent's own process between the two lines, or after
    /// the first, makes no proof.
    #[test]
    fn an_answer_of_the_process_between_the_two_lines_makes_no_proof() {
        let t = Instant::now();
        let mut dead = Dead::default();
        dead.termination(S, counted("r1", t, t), t);
        dead.own_answer(S, t + Duration::from_millis(500), t);
        assert!(!dead.holds(S));
        let second = counted("r2", t + Duration::from_secs(2), t + Duration::from_secs(2));
        assert_eq!(dead.termination(S, second, t), None);
    }

    /// A 503 with the router's very body that the door's own Envoy wrote,
    /// when its connection to the router dropped, counts for nothing: its
    /// line has a response flag, or Envoy's details of its own reset in
    /// place of `via_upstream`. With the router's service-time header, the
    /// line is the agent's own answer; with neither mark, the router's.
    #[test]
    fn the_door_s_own_503_counts_for_nothing() {
        let entry = |flags: Option<envoy::ResponseFlags>, details: &str, time: bool| {
            let mut common = envoy::AccessLogCommon {
                response_flags: flags,
                ..Default::default()
            };
            if time {
                common.metadata = Some(envoy::Metadata {
                    filter_metadata: [(
                        super::super::ANSWER_METADATA.to_owned(),
                        prost_types::Struct {
                            fields: [(
                                super::super::ANSWER_SERVICE_TIME.to_owned(),
                                prost_types::Value {
                                    kind: Some(prost_types::value::Kind::StringValue("4".into())),
                                },
                            )]
                            .into(),
                        },
                    )]
                    .into(),
                });
            }
            envoy::HttpAccessLogEntry {
                common_properties: Some(common),
                request: None,
                response: Some(envoy::HttpResponseProperties {
                    response_code: Some(503),
                    response_body_bytes: CONNECTION_TERMINATION.len() as u64,
                    response_code_details: details.to_owned(),
                }),
            }
        };
        let uc = envoy::ResponseFlags {
            upstream_connection_termination: true,
            ..Default::default()
        };
        assert_eq!(
            said_of(&entry(Some(uc), "via_upstream", false)),
            Said::Other,
            "a line with a flag"
        );
        assert_eq!(
            said_of(&entry(
                None,
                "upstream_reset_before_response_started{connection_termination}",
                false
            )),
            Said::Other,
            "the door's own details"
        );
        assert_eq!(said_of(&entry(None, "via_upstream", true)), Said::OwnAnswer);
        assert_eq!(
            said_of(&entry(None, "via_upstream", false)),
            Said::RouterTermination
        );
        let mut refusal = entry(None, "via_upstream", false);
        refusal.response.as_mut().unwrap().response_body_bytes = 188;
        assert_eq!(
            said_of(&refusal),
            Said::RouterOther,
            "the router's other words"
        );
        let mut own = entry(None, "via_upstream", true);
        own.response.as_mut().unwrap().response_body_bytes = 188;
        assert_eq!(
            said_of(&own),
            Said::OwnAnswer,
            "an agent's 503 of other words"
        );
    }

    /// A counted line is held, and keeps the session from a save, until its
    /// process answers, or until it is forgotten; a revert asked holds the
    /// session until it is answered.
    #[test]
    fn a_counted_line_is_held_until_an_answer_of_the_process_or_a_minute() {
        let t = Instant::now();
        let mut dead = Dead::default();
        dead.termination(S, counted("r1", t, t), t);
        assert!(dead.held(S, t));
        assert!(!dead.held(S, t + DEAD_KEPT), "forgotten after a minute");
        dead.own_answer(S, t + Duration::from_millis(10), t);
        assert!(!dead.held(S, t), "its process answered");
        dead.termination(S, counted("r2", t, t + Duration::from_millis(20)), t);
        let proof = dead.termination(
            S,
            counted("r3", t + Duration::from_secs(2), t + Duration::from_secs(2)),
            t,
        );
        assert!(proof.is_some());
        assert!(dead.held(S, t + DEAD_KEPT), "the revert is asked");
        dead.answered(S);
        assert!(!dead.held(S, t));
    }

    /// Lines of two terms of the lease make no proof together.
    #[test]
    fn two_lines_of_two_terms_make_no_proof() {
        let t = Instant::now();
        let mut dead = Dead::default();
        dead.termination(S, counted("r1", t, t), t);
        let mut second = counted("r2", t + Duration::from_secs(2), t + Duration::from_secs(2));
        second.term = 2;
        assert_eq!(dead.termination(S, second, t), None);
    }
}
