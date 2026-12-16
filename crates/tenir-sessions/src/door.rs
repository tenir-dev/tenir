// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The driver's answer to the door: the gRPC server on the driver's one port,
//! 9001, over TLS ([`tls`]), which serves three services and nothing else.
//!
//! - **Envoy's external authorisation** (`envoy.service.auth.v3.Authorization`):
//!   may this caller call, and which actor serves it.
//! - **Envoy's gRPC access log** (`envoy.service.accesslog.v3.AccessLogService`):
//!   each finished request of the team's routes, from which the driver counts
//!   the requests in flight for each actor.
//! - **gRPC's health check** (`grpc.health.v1.Health/Check`) for
//!   [`DRIVER_HEALTH_SERVICE`]: whether this replica leads. The door sends
//!   its questions and its log only to a replica that answers `SERVING`.
//!
//! Envoy's messages are written by hand in [`envoy`], with Envoy's field
//! numbers, and the stubs are generated for them by `build.rs`.
//!
//! # The answer to a question, in order
//!
//! 1. **Not acting: refuse.** A replica that does not act answers every
//!    question 503 with `Retry-After`, whatever the door believes about who
//!    leads. It looks again after anything that waits: a find, an
//!    open, the lock of a session.
//! 2. **Whose route.** The team and the agent come from the route the door
//!    puts in the check's context (`route`: `<team>/<agent>`, or
//!    `<team>/<agent>/_candidate`), never from a header or the path. A route
//!    of another team is refused (403); an agent this driver does not hold is
//!    404 only when the driver knows it does not exist, and otherwise 503
//!    with `Retry-After` ([`Missing`]). The candidate route's version is the path's segment after
//!    `_candidate/`, which the door's route requires; the agent's file must
//!    hold it ([`Driver::admit`]).
//! 3. **Who asks.** [`VerifiedCaller::from_door`], from the verified claims
//!    the door puts in the check's metadata under [`crate::POD_CLAIMS`] or
//!    [`crate::ACTOR_CLAIMS`], and nothing else: exactly one issuer's key, whose
//!    claims carry a `sub`. Both keys, neither, or a key whose claims carry no
//!    `sub` are refused, 403. So is a token that lives longer
//!    than its issuer's bound or does not say how long, and a pod's token
//!    bound to no pod ([`crate::caller`]). No header and no token is read
//!    for identity: the door sends neither `authorization` nor a cookie.
//! 4. **Which session.** `Tenir-Session` and `Tenir-Tenant`, through
//!    [`Ask`].
//! 5. **Paths under `_tenir/`**, the driver's own calls, never get
//!    `ate-target-actor`; the driver answers them itself. `DELETE` on
//!    `_tenir/session` ends the caller's own session. `POST` on
//!    `_candidate/<version>/_tenir/suspend`, from the team's scenario account
//!    alone, suspends its candidate session synchronously and answers 204
//!    once the save is in storage (`Door::scenario_suspend`); the door waits
//!    for that answer longer than for any other ([`SUSPEND_CALL_WAIT`]).
//!    Any other call, and the suspend from any other caller or on the
//!    serving route, is a call the driver does not offer: 501, in words
//!    that say which calls there are and who may send each. The path's
//!    segments are compared in any case and with `%XX` decoded, as the
//!    door's own route matches `_tenir`.
//! 6. **May it call, and the actor.** [`Driver::admit`]. A session Agent
//!    Substrate reads crashed is refused with a fixed sentence, and one with
//!    an end under way is "try again later"; one with a suspend under way,
//!    or whose place is being made, waits for that suspend, up to
//!    [`WAIT_MOST`] from the question's arrival, and is then let in. A
//!    session this server found whole, in this term of the lease, is
//!    answered from memory with no call to Substrate. Any other is looked
//!    for with [`Driver::find_session`], and kept when found whole; a
//!    session that is not there is opened with [`Driver::open_session`]. The
//!    find and the open run as one task, one at a time for one session, so
//!    that a caller's ten requests for a new session make one actor, and the
//!    door's deadline drops neither (`Door::find_or_open`).
//! 7. **A place to run**. A session that does not run
//!    takes a place of the agent's `atOnce` when its request is let in, and
//!    the router resumes it. With every place taken, the running session
//!    that has been quiet longest and has no request in flight is suspended
//!    first, and its place given; with none such, 503 and `Retry-After`.
//!    The question waits for that suspend up to [`WAIT_MOST`] from its
//!    arrival; past it, 503 and `Retry-After`, and the place the suspend
//!    frees is held for the session's retry.
//! 8. **The answer.** Allowed: the one request header
//!    `ate-target-actor: <atespace>/<actor>`, and nothing else on the
//!    request or the response. Refused: the status, the body and, for 503
//!    of a passing condition, `Retry-After`, which [`Answer`] gives for each
//!    typed refusal, never a redirect. An error of the driver's own is a
//!    refusal: a task that fails or panics is 500, and a handler that panics
//!    fails the gRPC call, which the door answers 503 (`status_on_error`).
//!
//! | When | Status | Body | Headers |
//! | --- | --- | --- | --- |
//! | Allowed | (the door passes it on) | | request: `ate-target-actor`; response, after a revert until the next save: `Tenir-Session-Restored` |
//! | Not acting | 503 | this replica does not lead | `Retry-After`, `content-type` |
//! | Another team's route, no route, a path not under the route | 403 | why | `content-type` |
//! | An agent no ConfigMap names, in a read begun at most [`READ_FRESH`] before the question | 404 | why | `content-type` |
//! | An agent the driver serves no file of and that may exist: no read yet, a file not taken yet or that cannot be read, a read that failed or ran out of time | 503 | a fixed sentence ([`Sentence::NotRead`]) | `Retry-After`, `content-type` |
//! | A caller refused: both keys, neither, no `sub`, not a subject, not listed, the candidate route | 403 ([`Answer::Refuse`]) | the rule | `content-type` |
//! | No `Tenir-Session`, a header the agent does not take, a bad name | 400 ([`Answer::BadRequest`]) | why | `content-type` |
//! | `DELETE …/_tenir/session`: the session ended | 204 | | |
//! | `DELETE …/_tenir/session`: no such session of the caller's; a tenant named in `Tenir-Tenant` on the serving route; another method | 404, 403, 405 | a fixed sentence ([`Sentence`]) | `content-type` |
//! | `DELETE …/_candidate/<version>/_tenir/session` from the team's scenario account, with `Tenir-Session` or, for an agent that serves per tenant, `Tenir-Tenant`: its own candidate session or tenant ended | 204 | | |
//! | `POST …/_candidate/<version>/_tenir/suspend` from the team's scenario account: the session suspended by this call, synchronously, its save in storage; only a 204 says the save is in storage | 204 | | |
//! | The same: no such session, or a version the agent's file does not hold, both 404 and told apart by their words; suspended already, or its end under way, which says nothing of storage; another method | 404, 409, 405 | why ([`Sentence::OnlyPost`] for 405) | `content-type` |
//! | The same: Agent Substrate reads the session crashed | 503 | why | `content-type` |
//! | The same: a suspend, a move or a revert of it under way, a state between two, a suspend that failed, or a save still under way past [`SUSPEND_CALL_WAIT`] | 503 ([`Sentence::Later`]) | a fixed sentence | `Retry-After`, `content-type` |
//! | Another call under `_tenir/`; `_tenir/suspend` from another caller or on the serving route | 501 | the calls there are, and who may send each | `content-type` |
//! | A session Agent Substrate reads crashed with no durable save, or crashed again after three reverts in ten minutes | 503 | a fixed sentence ([`Sentence::Crashed`], [`Sentence::CrashedOften`]) | `content-type` |
//! | A session that crashed again after one revert by a replica that has not led alone for ten minutes: reverted when it has, or sooner, once that revert is ten minutes old | 503 | a fixed sentence ([`Sentence::RestoredLater`]) | `Retry-After` (the seconds until then), `content-type` |
//! | A session with an end under way; one with a suspend under way, or a place being made for it, past [`WAIT_MOST`] | 503 ([`Answer::TryLater`]) | a fixed sentence | `Retry-After`, `content-type` |
//! | `sessions.max` | 429 ([`Answer::Full`]) | why | `content-type` |
//! | `atOnce`: a session that does not run, of an agent with `atOnce` sessions running and none of them free to suspend | 503 ([`Answer::AtOnce`]) | why | `Retry-After` ([`AT_ONCE_RETRY_AFTER_SECONDS`]), `content-type` |
//! | A version the file does not hold, a retiring agent | 404 ([`Answer::NotFound`]) | why | `content-type` |
//! | A version that cannot be used | 503 ([`Answer::VersionUnusable`]) | a fixed sentence ([`Sentence`]) | `content-type` |
//! | Substrate unreachable or busy, the lease lost, a session between two states | 503 ([`Answer::TryLater`]) | a fixed sentence ([`Sentence`]) | `Retry-After`, `content-type` |
//! | A fault of the driver or of Substrate's answer | 500 ([`Answer::Fault`]) | a fixed sentence ([`Sentence`]) | `content-type` |
//!
//! A fixed sentence names the request's id, the door's `x-request-id`, and
//! the driver's log holds the cause under the same id:
//! the cause may hold Agent Substrate's error text, which no caller reads.
//!
//! # Envoy's deadline
//!
//! The door gives up on a question after its filter's timeout, 3 s
//! (`DRIVER_ANSWER_TIMEOUT` in the door's render), and refuses the request
//! 503 with `Retry-After` and a sentence of its own (`status_on_error` and
//! the door's mapping of its local replies). The find of a session
//! this server does not hold in memory, and the open after it when the
//! session is not there, run as one task of their own, which the handler
//! only waits for (`Door::find_or_open`): Envoy dropping the
//! handler drops the wait and not the reads or the open. When they end the
//! session is kept as found, so the caller's retry is answered from memory,
//! and a retry that comes while they run waits on the same task. So a
//! caller of a session that is slow to find or to make, a new one or any
//! one after a change of the leading replica, sees one 503 and gets the
//! session on its retry; a caller of a new session is told to retry on
//! 503.
//!
//! # What the server keeps in memory, and what bounds it
//!
//! - **The sessions found whole**, by actor, with the term of the lease they
//!   were found in and when. An entry is used only in that term: a change of
//!   leader, even back to this replica, drops them all. An entry is dropped
//!   when this driver starts to delete its actor ([`SessionNews::Deleting`]),
//!   when a pass's list, read after the entry was made, no longer holds the
//!   actor ([`SessionNews::Listed`]), and all of them when the news channel
//!   fell behind. They are bounded by the team's sessions that exist, which
//!   a pass's list prunes to, plus those opened within one pass; past
//!   [`KNOWN_MOST`] they are all dropped, which costs one find each.
//! - **A session deleted by anyone but this driver** (Substrate itself, a
//!   person with `kubectl`) is still answered from memory until the next
//!   pass lists the team's actors without it: up to one pass, `--tick`
//!   (30 s by default). Until then the door sends its requests to an actor
//!   that is gone, and the router refuses them. A later release may drop the
//!   entry when the access log shows the router's 404 or 503 for that actor.
//! - **The opens under way**, one lock for each session being opened:
//!   removed when its open ends, so bounded by the opens in flight.
//! - **The requests in flight**: see [`Door::in_flight`].
//!   Bounded by the requests allowed within one answer limit, and by
//!   [`IN_FLIGHT_MOST`], past which the oldest is given up. They are not
//!   reset at a new term of the lease: a request this replica allowed in an
//!   earlier term stays counted until its log line comes or its answer limit
//!   and [`LOG_SLACK`] pass (up to 305 s), even if its line went to the
//!   other replica meanwhile. That is the safe side: a session counted busy
//!   for a while longer is suspended later, never while a request is still
//!   being answered.
//! - **The marks of the sessions this server suspended**, by actor, with
//!   when, so that a list read before a suspend does not bring the session
//!   back as running: dropped when the session is let in for a request,
//!   ended, or a list read after the suspend no longer names it, and all of
//!   them at a new term. So they are bounded by the team's sessions that
//!   exist, as the sessions found whole are.
//! - **The reservations to make room**, one for each new session that
//!   needs a place, with the session to suspend for it: dropped when that
//!   session's place is looked at, when its find or open fails,
//!   [`HOLD_FOR`] after the find and the open ended (or after it was made,
//!   when no find or open ran), or at a new term. So they are bounded by
//!   the new sessions asked for within [`HOLD_FOR`] and those whose find
//!   or open runs, at most one for each name, and each holds one session
//!   that no other takes.
//!
//! # What a listed caller can cost
//!
//! Every question for a session this server does not hold in memory asks
//! Substrate (a find, at least one `GetActor`), and nothing remembers a name
//! that was not found. So a caller the agent lists can make the driver ask
//! Substrate once for every request it sends with a new session name, an
//! agent at `sessions.max` or `atOnce` included (each then ends in 429 or
//! 503). The sessions it can make are bounded by `atOnce`. That is bounded
//! by the caller's own request rate. The finds and opens it starts run one
//! at a time for one session name, under that name's lock. A question takes
//! the lock in its own handler and starts a task only once it holds it, so
//! the tasks that outlive their questions are at most one for each name,
//! and never more than the questions that started them
//! ([`Door::detached`]); a question waiting for the lock is the handler's
//! own wait, bounded by the requests the door has in flight, and goes with
//! the handler. Envoy gives up a question after its 3 s; the find goes on,
//! so the name's next request finds it done, or waits for it.
//!
//! # `atOnce` at run time
//!
//! `atOnce` bounds the sessions that run, serving and candidate together.
//! A new session starts suspended, so an open
//! counts it towards `sessions.max` alone ([`Driver::open_session`]); a
//! request that would resume a session needs a place to run, which this
//! server gives under its one lock , so two requests that race
//! for the last place get one. When every place is taken, it suspends the
//! quietest running session with no request in flight and gives its place.
//! When none can be suspended, the request is refused with 503 and
//! `Retry-After`, from memory and before any call or lock of the driver's:
//! a caller that sends new names to an agent that runs all it may
//! queues nothing. The session to suspend is reserved for the request
//! before its session is found or opened, so of two new sessions that need
//! the one place a suspend can free, the second is refused before an actor
//! is opened for it, and leaves nothing that counts towards
//! `sessions.max`. A full `sessions.max` is refused as before.
//!
//! # A session's life
//!
//! The server times each session from the requests in flight it counts
//! ([`Door::sweep`]): it suspends a session idle for
//! `suspendAfter`, saves one that has run for `saveEvery` at its first
//! moment with no request in flight, deletes one idle for
//! `sessions.expireAfter` (a candidate session after 10 minutes), and ends
//! a session at its caller's `DELETE`. A suspend never starts while a
//! request of its session is counted in flight, and no request of a session
//! is let in while a suspend or an end of it is under way: during a suspend
//! it waits for the suspend's answer, up to [`WAIT_MOST`], and is then let
//! in; during an end, or past the wait, it gets "try again later", 503 with
//! `Retry-After`. For the agent's answer limit after
//! this replica starts to act, it suspends nothing: the requests the other
//! replica let in may still be in flight, and their log lines may never
//! come here.
//!
//! When the agent's file marks a version "move everyone", each suspend
//! moves its session to it in the same act, and the sweep moves the
//! sessions that were suspended already, [`MOVES_AT_ONCE`] at a time, each
//! marked as a suspend is: a request that comes meanwhile waits for the
//! move as for a suspend, then resumes the session on the marked version.
//!
//! # What goes wrong
//!
//! - **A worker that drains.** The sweep lists the worker pods marked for
//!   deletion ([`crate::workers`]) while sessions run, and suspends each
//!   session on such a worker synchronously at its first moment without a
//!   request in flight, [`DRAIN_WAIT`] after the mark at the latest; its
//!   requests wait for that suspend meanwhile.
//! - **A crash.** A session Agent Substrate reads crashed is reverted to
//!   its last durable save ([`Driver::revert`]), by the sweep or by the
//!   question that finds it. A session this server takes as running is let
//!   in from memory, so the first request after its crash reaches the
//!   router and reads the router's own 503 with Agent Substrate's words; the
//!   door's log line for that 503 makes the server read the session at
//!   once (`Door::look_again`, [`LOOK_AGAIN_EVERY`], [`LOOKS_AT_ONCE`]),
//!   and one read `CRASHED` is then reverted as a list's would be; with no
//!   request, the pass's list finds the crash within half a minute. Its
//!   allowed answers then carry
//!   `Tenir-Session-Restored` until it is saved again. One with no durable
//!   save, or that crashed [`crate::driver::CRASHES_MOST`] times within
//!   [`crate::driver::CRASH_WINDOW`], is refused with a fixed sentence,
//!   holds no place, and its caller may end it. One that a replica will
//!   not revert yet ([`crate::driver::Reverted::NotYet`]) is refused the same way, with
//!   its own sentence and a `Retry-After`, and reverted once the replica
//!   may. Each signal is Agent
//!   Substrate's own word: a list, a read, a suspend's answer.
//!
//! # A dead process
//!
//! A session whose agent's process exited inside a sandbox that runs stays
//! `RUNNING` in Agent Substrate, and its requests get the router's own
//! `503 … connection termination` ([`envoy::CONNECTION_TERMINATION`]).
//! Once the door's log shows that answer, written by the router itself and
//! not by the agent, for two requests in a row, a second or more apart, the
//! session is reverted to its last durable save, as after a crash. The
//! request that completed the proof has had the router's 503, and so does
//! one let in during the [`DEAD_LINES_LATE`] the server waits for a late
//! line of an answer of the agent's own before it asks the revert: the
//! session is not marked until then. A request that comes once the revert
//! is under way waits for it, is let in once it is over, the router
//! resumes the session, and its answers carry `Tenir-Session-Restored`.
//! While a counted 503 is held for the session, until its process answers
//! again, the line is forgotten or the revert is over, the session gets no
//! save at `saveEvery` and no idle suspend: a save then would keep its
//! files as the dying process may have left them in place of the last save
//! taken at a quiet moment. What counts, and the guard that keeps a request
//! the driver's own act cut from counting, are in the module `dead`. The
//! revert counts in the same bound as a crash's; past
//! it, or with no durable save, nothing is done: the session is not marked
//! crashed, not refused, and keeps its place, and its caller reads the 503
//! and may end it. A 503 of that body alone is no proof: the door's own
//! Envoy writes the same one when its connection to the router drops (its
//! line then has a flag, or details of its own), and an agent can answer it
//! itself (its answer then carries the router's
//! `x-envoy-upstream-service-time`).

mod acts;
mod dead;
pub use acts::Swept;
pub mod envoy;
mod life;
pub mod tls;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll};
use std::time::Duration;

use tenir_record::Name;
use tenir_record::agent::{DRIVER_HEALTH_SERVICE, DriverFile};
use tenir_substrate::control::{ActorExt, ate};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;
use tonic::{Request, Response, Status, Streaming};

use crate::ask::{Answer, Ask, OpenError, Refusal, Route};
use crate::caller::{DoorClaims, Issuer, TokenClaims, VerifiedCaller};
use crate::driver::{Driver, SessionNews, SuspendFor};
use crate::leader::Lease;
use envoy::access_log::access_log_service_server::{AccessLogService, AccessLogServiceServer};
use envoy::authorization::authorization_server::{Authorization, AuthorizationServer};
use envoy::health::health_server::{Health, HealthServer};
use tls::Tls;

/// The namespace of Envoy's dynamic metadata that holds a verified token's
/// claims, as the door's render names it.
pub const CLAIMS_NAMESPACE: &str = "envoy.filters.http.jwt_authn";
/// The key of the check's context that names the route: `<team>/<agent>`, or
/// `<team>/<agent>/_candidate`.
pub const ROUTE_CONTEXT: &str = "route";
/// The path segment of the candidate route.
pub const CANDIDATE: &str = "_candidate";
/// The path segment of the driver's own calls.
pub const RESERVED: &str = "_tenir";
/// The driver's call, under [`RESERVED`], that suspends a candidate session
/// for its scenario: `POST …/_candidate/<version>/_tenir/suspend`.
pub const SUSPEND_CALL: &str = "suspend";
/// What the driver answers, 501, to a call under [`RESERVED`] that it does
/// not offer to this caller on this route: which calls there are, and who
/// may send each. `scenario` is the team's scenario account.
pub fn not_offered(team: &str, scenario: Option<&tenir_record::agent::Caller>) -> String {
    let scenario = scenario.map_or_else(
        || "the team's scenario account".to_owned(),
        |c| format!("the team's scenario account, {c}"),
    );
    format!(
        "{team}'s session driver offers no such call to this caller on this route: DELETE on {RESERVED}/session ends the caller's own session, and POST on {RESERVED}/{SUSPEND_CALL} suspends a candidate session, sent by {scenario} alone, on the candidate route {CANDIDATE}/<version>/ alone"
    )
}
/// The one header an allowed answer sets.
pub const TARGET_HEADER: &str = "ate-target-actor";
/// The headers that name a session and a tenant.
pub const SESSION_HEADER: &str = "tenir-session";
pub const TENANT_HEADER: &str = "tenir-tenant";
/// The header the door makes its own request id in.
pub const REQUEST_ID_HEADER: &str = "x-request-id";
/// The header of an answer from a session reverted to its last save, until
/// it is saved again.
pub const RESTORED_HEADER: &str = "tenir-session-restored";
/// The namespace of the door's metadata in which it notes, for its access
/// log, what the router's own Envoy said of an answer.
pub const ANSWER_METADATA: &str = "tenir.door.answer";
/// The key, in [`ANSWER_METADATA`], of the router's
/// `x-envoy-upstream-service-time`.
pub const ANSWER_SERVICE_TIME: &str = "upstream_service_time";

/// What `Tenir-Session-Restored` says for a save at `save`: the time in
/// RFC 3339, UTC, to the second, rounded down, so never later than the save.
pub fn restored_value(save: std::time::SystemTime) -> String {
    let second = save
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    k8s_openapi::jiff::Timestamp::from_second(second)
        .unwrap_or(k8s_openapi::jiff::Timestamp::UNIX_EPOCH)
        .to_string()
}

/// What a refusal of a passing condition asks the caller to wait, in
/// seconds: about the time a new leader takes to be found by the door.
pub const RETRY_AFTER_SECONDS: u64 = 2;
/// What a refusal for `atOnce` asks the caller to wait, in seconds: a place
/// frees as soon as one of the running sessions has no request in flight
/// and can be suspended, which a short request gives within seconds.
pub const AT_ONCE_RETRY_AFTER_SECONDS: u64 = 5;
/// How long a question may wait, from when the server gets it, for a
/// suspend that frees its session's place or that makes it room: a second
/// under the door's 3-second deadline for the driver's answer
/// (`DRIVER_ANSWER_TIMEOUT`), which leaves the rest of the answer a second.
pub const WAIT_MOST: Duration = Duration::from_secs(2);
/// How long a scenario's suspend (`POST …/_tenir/suspend`) waits for the
/// suspend's answer before it answers 503 with `Retry-After`: three seconds
/// under the door's deadline for the driver's answer on that route alone,
/// 30 s (`SUSPEND_ANSWER_TIMEOUT` in the door's render), as [`WAIT_MOST`]
/// is under the 3 s of every other route. A synchronous suspend answers
/// once the session's save is in storage, and a save takes longer the more
/// the session keeps: on a real Agent Substrate, synchronous suspends took
/// 0.05 to 0.26 s with a few files, 1.3 to 1.6 s with 100 MB kept, and
/// 3.3 s when one cut a request in flight, past the 3 s of the other routes.
/// The suspend goes on past the wait, and is never answered 204 before it
/// is done.
pub const SUSPEND_CALL_WAIT: Duration = Duration::from_secs(27);
/// How long a place a suspend frees is held for the session it was freed
/// for, from the suspend's answer: the question's wait ([`WAIT_MOST`]), the
/// `Retry-After` it is answered with ([`RETRY_AFTER_SECONDS`]) and a margin
/// of two seconds. Until then the session is no victim and has no idle
/// suspend; after, a place it did not come back for is given up.
pub const HOLD_FOR: Duration = Duration::from_secs(WAIT_MOST.as_secs() + RETRY_AFTER_SECONDS + 2);
/// How often the server looks at its sessions' life: idle suspends, saves
/// and expiry ([`Door::sweep`]).
pub const SWEEP_EVERY: Duration = Duration::from_secs(1);
/// How long after its worker was marked for deletion a session's suspend
/// waits for its requests in flight at most: then it is
/// suspended, and a request still in flight is cut. The worker pods hold
/// `SIGTERM` back longer than this and the time to see the mark and make
/// the suspends (`preStopSeconds`, 150 s).
pub const DRAIN_WAIT: Duration = Duration::from_secs(120);
/// How many sessions of one draining worker are suspended at once: the others wait for a place, earliest deadline first, a
/// session with no request in flight before one whose request is cut.
///
/// Runs on a real Agent Substrate timed one synchronous suspend at a time: 0.5 s with
/// a few files, 1.3 to 1.6 s with 100 MB kept, 3.3 s when it cut
/// a request in flight; suspends in parallel on one worker were not
/// tried, and five session starts at once on the workers took 11.4 s where
/// one took 8.4 s: they share the node's CPU and disk. Four at once
/// keeps that sharing small, and is the number to measure on a cluster.
///
/// The worst case is every session on the worker busy until its deadline,
/// [`DRAIN_WAIT`] after the mark. From the code: the sweep that first sees
/// the mark (within a second of it, [`SWEEP_EVERY`], and its two reads)
/// keeps each session's deadline by the mark's time and starts a timer for
/// it; at the deadline the timer starts the first four suspends, and each
/// suspend that ends starts the worker's next session from its own task,
/// so the slots stay full with no wait for a sweep. The worker gets
/// `SIGTERM` no sooner than the pool's `preStopSeconds`, 150 s, after the
/// mark, so 30 s are left after the deadline, less the offset between this
/// replica's clock and the API server's. At 3.3 s for each suspend, nine
/// waves of four fit: 36 such sessions (72 at 1.6 s), if four take no
/// longer than one, which no run has measured. Sessions that become free
/// before their deadline are suspended as they do, at the next sweep or as
/// a slot frees, four at a time, so a worker of sessions that are not all
/// busy for 2 minutes drains far more. Past the bound, a suspend still to
/// run when the worker gets `SIGTERM` fails (the worker is unavailable):
/// Agent Substrate reads the session crashed, and the driver reverts
/// it to its last durable save, losing what it wrote since; one with no
/// durable save is refused, and its caller ends it. After a change of the
/// leading driver, a session with no request in flight is taken as free
/// only once the new leader has led for the agent's answer limit and
/// [`LOG_SLACK`]; before that it waits for that moment or its deadline,
/// whichever comes first.
pub const DRAIN_AT_ONCE: usize = 4;
/// How long after a failed suspend of a session past its drain deadline
/// the server asks it again: not at every sweep, since the worker is going
/// and a failure says it is gone or busy; until a list reads the session
/// crashed, or the suspend succeeds.
pub const DRAIN_RETRY: Duration = Duration::from_secs(3);
/// How long the server waits before it asks again a suspend that failed or
/// found its session between two states; the wait doubles at each failure
/// in a row, up to [`SUSPEND_BACKOFF_MOST`]. The session keeps its place
/// meanwhile, and is no session to make room with.
pub const SUSPEND_BACKOFF_FIRST: Duration = Duration::from_secs(2);
/// The longest wait before a failed suspend is asked again.
pub const SUSPEND_BACKOFF_MOST: Duration = Duration::from_secs(60);
/// How many suspends and ends one sweep runs at once.
pub const SWEEP_IN_FLIGHT: usize = 16;
/// How many sessions, suspended when their agent's file marked a version
/// "move everyone", one sweep moves at most: each a read, a template read
/// and an `UpdateActor` under the session's lock, a second apart from the
/// next sweep's, so that a mark on an agent with thousands of suspended
/// sessions is a bounded load on Agent Substrate.
pub const MOVES_AT_ONCE: usize = 8;
/// How often an access-log stream looks whether this replica still serves:
/// a stream ends within this of the replica no longer serving (about
/// 100 ms is the aim).
pub const STREAM_LOOK: Duration = Duration::from_millis(50);
/// How long a client has to finish its TLS handshake.
pub const HANDSHAKE_TIME: Duration = Duration::from_secs(10);
/// How many sessions found whole the server keeps before it drops them all.
pub const KNOWN_MOST: usize = 100_000;
/// How many requests in flight the server keeps before it gives up the
/// oldest.
pub const IN_FLIGHT_MOST: usize = 100_000;
/// How long after a route's answer limit a request still counted in flight
/// is given up: the time its log line takes to arrive.
pub const LOG_SLACK: Duration = Duration::from_secs(5);

/// How long the server waits, once two requests in a row of a session got
/// the router's own 503, before it asks the revert: the door sends its log
/// lines a second apart from each door pod, so a line of an answer the
/// agent's own process sent between the two may come up to a second after
/// the second 503's; one that comes in this time means the process lives,
/// and nothing is reverted.
pub const DEAD_LINES_LATE: Duration = Duration::from_secs(2);

/// How long after the server read a session again, for the router's own
/// 503 that was not its words for a process gone (`Door::look_again`),
/// it reads that session again for the same reason: 5 seconds. A caller
/// that retries faster costs no more reads.
pub const LOOK_AGAIN_EVERY: Duration = Duration::from_secs(5);

/// How many such reads run at once, across sessions: more are not made,
/// and the pass's list finds a crash within half a minute.
pub const LOOKS_AT_ONCE: usize = 4;

/// How recent a read of the team's agent ConfigMaps must be for the driver
/// to answer that an agent it does not serve does not exist: one
/// that began at most this long before the question arrived. An older read
/// is made again, at most one at a time, so a caller that asks for an agent
/// that is gone costs at most about one list of the ConfigMaps a second.
pub const READ_FRESH: Duration = Duration::from_secs(1);

/// Why a driver serves no file of an agent the door asks about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Missing {
    /// The driver knows the agent does not exist: a read of the team's
    /// agent ConfigMaps that began at most [`READ_FRESH`] before the
    /// question arrived found none that names it, by its label or by its
    /// file. 404.
    Gone,
    /// The agent may exist, and the driver has no file of it to serve from:
    /// no read has ended since this replica started; a ConfigMap names the
    /// agent and its file is not taken yet (a new agent before the next
    /// pass, or a file that cannot be read after a restart); or
    /// the driver could not read the ConfigMaps in time to tell. The words
    /// are the cause, for the driver's log: 503 with `Retry-After` and a
    /// fixed sentence ([`Sentence::NotRead`]).
    NotRead(String),
}

/// The agents a driver serves, as the server asks for them.
pub trait Agents: Send + Sync + 'static {
    /// The file `agent` is served from, if the driver holds one.
    fn agent(&self, agent: &Name) -> Option<Arc<DriverFile>>;
    /// Why the driver serves no file of `agent`, for a question that
    /// arrived at `asked`. It may read the team's agent ConfigMaps; the
    /// server bounds its wait.
    fn missing<'a>(
        &'a self,
        agent: &'a Name,
        asked: Instant,
    ) -> Pin<Box<dyn Future<Output = Missing> + Send + 'a>>;
}

/// A fixed set of agents, for a harness and the tests.
#[derive(Debug, Clone, Default)]
pub struct Fixed(pub BTreeMap<Name, Arc<DriverFile>>);

impl Fixed {
    pub fn of(files: impl IntoIterator<Item = DriverFile>) -> Self {
        Self(
            files
                .into_iter()
                .map(|f| (f.agent.clone(), Arc::new(f)))
                .collect(),
        )
    }
}

impl Agents for Fixed {
    fn agent(&self, agent: &Name) -> Option<Arc<DriverFile>> {
        self.0.get(agent).cloned()
    }

    /// A fixed set names every agent there is.
    fn missing<'a>(
        &'a self,
        _agent: &'a Name,
        _asked: Instant,
    ) -> Pin<Box<dyn Future<Output = Missing> + Send + 'a>> {
        Box::pin(std::future::ready(Missing::Gone))
    }
}

/// What the server has done since it started, for a harness, the tests and
/// a log line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// Questions answered.
    pub checks: u64,
    /// Of which allowed.
    pub allowed: u64,
    /// Of which answered from memory, with no call to Substrate.
    pub from_memory: u64,
    /// Sessions opened by this server (found by the open or made by it).
    pub opened: u64,
    /// Access-log lines received.
    pub log_lines: u64,
    /// Lines that matched no request in flight.
    pub unmatched: u64,
    /// Requests given up as in flight after their answer limit.
    pub given_up: u64,
    /// Requests in flight now.
    pub in_flight: u64,
    /// The most requests in flight at once since the server started.
    pub peak_in_flight: u64,
    /// Access-log streams ended because this replica no longer serves.
    pub streams_ended: u64,
    /// Health checks answered `SERVING`, and `NOT_SERVING`.
    pub health_serving: u64,
    pub health_not_serving: u64,
}

#[derive(Default)]
struct Counters {
    checks: AtomicU64,
    allowed: AtomicU64,
    from_memory: AtomicU64,
    opened: AtomicU64,
    log_lines: AtomicU64,
    streams_ended: AtomicU64,
    health_serving: AtomicU64,
    health_not_serving: AtomicU64,
}

fn bump(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

/// One question's part in a session's lock ([`Door::find_or_open`]): its
/// share of the lock while it waits, the lock once it holds it, and, once
/// detached, the task that outlives the question. Dropped, it lets the lock
/// go and takes the session's entry out of the map when nobody else holds
/// or waits for it.
struct Opening<L> {
    door: Door<L>,
    actor: String,
    gate: Option<Arc<tokio::sync::Mutex<()>>>,
    held: Option<tokio::sync::OwnedMutexGuard<()>>,
    detached: bool,
}

impl<L> Opening<L> {
    fn of(door: &Door<L>, actor: &str) -> Self {
        let gate = lock(&door.inner.opening)
            .entry(actor.to_owned())
            .or_default()
            .clone();
        Self {
            door: door.clone(),
            actor: actor.to_owned(),
            gate: Some(gate),
            held: None,
            detached: false,
        }
    }

    /// Waits for the session's lock, and holds it.
    async fn wait(&mut self) {
        if let Some(gate) = &self.gate {
            self.held = Some(gate.clone().lock_owned().await);
        }
    }

    /// Counted from now on as a task that may outlive its question.
    fn detach(&mut self) {
        self.detached = true;
        self.door.inner.detached.fetch_add(1, Ordering::Relaxed);
    }
}

impl<L> Drop for Opening<L> {
    fn drop(&mut self) {
        if self.detached {
            self.door.inner.detached.fetch_sub(1, Ordering::Relaxed);
        }
        self.held.take();
        self.gate.take();
        // The map's is then the one clone left.
        let mut opening = lock(&self.door.inner.opening);
        if opening
            .get(&self.actor)
            .is_some_and(|g| Arc::strong_count(g) == 1)
        {
            opening.remove(&self.actor);
        }
    }
}

/// The reservation to make room for a session, while the task of
/// [`Door::find_or_open`] finds or opens it: kept with no time while the
/// task runs, so that [`HOLD_FOR`] counts from the moment the find and the
/// open end, however long they take; dropped by the task when they fail
/// (or the task panics), and timed from then when they succeed. The
/// question that started the task has no part in it: the door may have
/// given that question up.
struct Reserving<'a, L> {
    door: &'a Door<L>,
    actor: &'a str,
    found: bool,
}

impl<'a, L> Reserving<'a, L> {
    fn start(door: &'a Door<L>, actor: &'a str) -> Self {
        if let Some((_, at)) = lock(&door.inner.flight).life.reserved.get_mut(actor) {
            *at = None;
        }
        Self {
            door,
            actor,
            found: false,
        }
    }
}

impl<L> Drop for Reserving<'_, L> {
    fn drop(&mut self) {
        let mut flight = lock(&self.door.inner.flight);
        if !self.found {
            flight.life.reserved.remove(self.actor);
        } else if let Some((_, at)) = flight.life.reserved.get_mut(self.actor) {
            *at = Some(Instant::now());
        }
    }
}

/// The sessions this server found whole, in one term of the lease.
#[derive(Default)]
struct Known {
    term: u64,
    /// Each actor, and when it was found.
    sessions: HashMap<String, Instant>,
}

impl Known {
    /// The entries of `term`: those of an older term are dropped.
    fn of(&mut self, term: u64) -> &mut Self {
        if self.term != term {
            self.term = term;
            self.sessions.clear();
        }
        self
    }

    fn holds(&mut self, term: u64, actor: &str) -> bool {
        self.of(term).sessions.contains_key(actor)
    }

    /// Keeps `actor`, found whole in `term` at `at`. A finding of an older
    /// term is not kept: the other replica may have acted since.
    fn keep(&mut self, term: u64, actor: &str, at: Instant) {
        if term < self.term {
            return;
        }
        let known = self.of(term);
        if known.sessions.len() >= KNOWN_MOST {
            known.sessions.clear();
        }
        known.sessions.insert(actor.to_owned(), at);
    }

    /// A pass of `term` listed `actors` after `since`: an entry made before
    /// `since` whose actor the list lacks is gone.
    fn listed(&mut self, term: u64, since: Instant, actors: &BTreeSet<String>) {
        if term == self.term {
            self.sessions
                .retain(|actor, at| *at >= since || actors.contains(actor));
        }
    }
}

/// One request in flight.
struct Open {
    actor: String,
    /// When this server let it in.
    since: Instant,
    until: Instant,
}

/// The requests in flight, for each actor: one more when
/// a question is allowed, one fewer when its log line arrives, matched by
/// the request id the door makes. A request whose line never comes is given
/// up after the route's answer limit and [`LOG_SLACK`]. A line for a request
/// this replica never allowed (another replica's, a refused request's) is
/// counted as unmatched and changes nothing.
///
/// A request ends when its answer ended, by its line's own times
/// ([`line_age`]), not when the line arrives: the door sends its lines in
/// batches, a second apart by default and from each door pod on its own
/// timer, so lines come up to a second late and in any order, and the
/// session quiet longest is the one whose last answer ended first.
#[derive(Default)]
struct Flight {
    open: HashMap<String, Open>,
    /// The same requests, by when each is given up.
    expiry: BTreeSet<(Instant, String)>,
    /// Each actor's requests in flight, and when one last started or ended.
    actors: HashMap<String, (usize, Instant)>,
    unmatched: u64,
    given_up: u64,
    /// The most requests in flight at once.
    peak: usize,
    /// The sessions' life, under the same lock ([`life`]).
    life: life::Life,
}

impl Flight {
    fn start(&mut self, id: &str, actor: &str, now: Instant, limit: Duration) {
        self.expire(now);
        if self.open.contains_key(id) {
            return;
        }
        if self.open.len() >= IN_FLIGHT_MOST
            && let Some((_, oldest)) = self.expiry.first().cloned()
        {
            self.end_of(&oldest, now, Duration::ZERO);
            self.given_up += 1;
        }
        let until = now + limit;
        self.open.insert(
            id.to_owned(),
            Open {
                actor: actor.to_owned(),
                since: now,
                until,
            },
        );
        self.expiry.insert((until, id.to_owned()));
        self.peak = self.peak.max(self.open.len());
        let entry = self.actors.entry(actor.to_owned()).or_insert((0, now));
        entry.0 += 1;
        entry.1 = now;
    }

    /// The request `id` ended `age` before `now`, and never before this
    /// server let it in: false when it was not in flight here. Its actor's
    /// last start or end is the later of the two.
    fn end_of(&mut self, id: &str, now: Instant, age: Duration) -> bool {
        let Some(open) = self.open.remove(id) else {
            return false;
        };
        self.expiry.remove(&(open.until, id.to_owned()));
        let at = now
            .checked_sub(age)
            .map_or(open.since, |at| at.max(open.since));
        if let Some(entry) = self.actors.get_mut(&open.actor) {
            entry.0 = entry.0.saturating_sub(1);
            entry.1 = entry.1.max(at);
        }
        true
    }

    /// The line of request `id` came at `now`, and says its answer ended
    /// `age` before.
    fn end(&mut self, id: &str, now: Instant, age: Duration) {
        if !self.end_of(id, now, age) {
            self.unmatched += 1;
        }
        self.expire(now);
    }

    /// Gives up the requests whose answer limit has passed.
    fn expire(&mut self, now: Instant) {
        while let Some((until, id)) = self.expiry.first().cloned() {
            if until > now {
                break;
            }
            self.end_of(&id, now, Duration::ZERO);
            self.given_up += 1;
        }
    }

    /// A pass of `term` listed `seen` after `since`: the sessions' life
    /// takes it, a session with a request in flight staying running, and a
    /// crashed one whose revert is `unanswered` staying crashed.
    /// The sessions the list read running that this server suspended
    /// after the list was read, which stay suspended, are returned, for
    /// [`say_kept`].
    fn life_listed(
        &mut self,
        term: u64,
        since: Instant,
        seen: &[crate::driver::Seen],
        unanswered: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        let actors = &self.actors;
        self.life.listed(
            term,
            since,
            seen,
            |actor| actors.get(actor).is_some_and(|(n, _)| *n > 0),
            unanswered,
        )
    }

    /// A pass listed `actors` after `since`: an actor with nothing in
    /// flight that the list lacks is forgotten, unless a request of it
    /// started or ended here since. A list read before a session was opened
    /// lacks it, and the server may take that list after the session's
    /// first answer ended: forgotten then, the session would count as quiet
    /// since it was let in, not since its answer ended, and room would go to
    /// it before a session whose last answer ended earlier.
    fn listed(&mut self, since: Instant, actors: &BTreeSet<String>) {
        self.actors
            .retain(|actor, (open, last)| *open > 0 || actors.contains(actor) || *last >= since);
    }
}

/// Says, with no lock held, which sessions a list read after `since` read
/// running though this server suspended them after it: the line that tells
/// such a list from a session Agent Substrate runs again.
fn say_kept(since: Instant, kept: &[String]) {
    for actor in kept {
        eprintln!(
            "tenir session-driver: a list read {} ms ago reads session {actor} running; this server suspended it after the list was read, and keeps it suspended",
            Instant::now().saturating_duration_since(since).as_millis()
        );
    }
}

/// How long before `wall` the answer of a log line ended, by the line's own
/// times: when the door got the request, and how long until the answer's
/// last byte left (or the stream ended). Zero when the line does not say,
/// or says a time after `wall` (the door's clock ahead of this one's).
fn line_age(common: Option<&envoy::AccessLogCommon>, wall: std::time::SystemTime) -> Duration {
    let Some(common) = common else {
        return Duration::ZERO;
    };
    let Some(start) = common
        .start_time
        .and_then(|t| std::time::SystemTime::try_from(t).ok())
    else {
        return Duration::ZERO;
    };
    let Some(took) = common
        .time_to_last_downstream_tx_byte
        .or(common.duration)
        .and_then(|d| Duration::try_from(d).ok())
    else {
        return Duration::ZERO;
    };
    start
        .checked_add(took)
        .and_then(|end| wall.duration_since(end).ok())
        .unwrap_or(Duration::ZERO)
}

/// What one log line comes to towards a dead process ([`Door::weigh`]).
enum Weighed {
    /// Neither the router's own answer nor the agent's.
    Other,
    /// An answer of the agent's own process: it lives.
    Own,
    /// The router's own 503 with other words: the session is read again
    /// (`Door::look_again`).
    Look,
    /// The router's own answer, to a request the driver's own act may have
    /// cut: it counts for nothing.
    Cut,
    /// The router's own answer, counted: the first of two.
    Counted,
    /// The second of two requests in a row: the session is asked for.
    Proof(dead::Proof),
}

impl Weighed {
    /// What the driver's log says of the line.
    fn said(&self) -> String {
        match self {
            Self::Other => "not the router's answer to a process that closed the connection: no revert".to_owned(),
            Self::Own => "an answer of the agent's own process: no revert".to_owned(),
            Self::Look => "the router's own answer with other words: the driver reads the session again, and reverts it for a crash if Agent Substrate reads it crashed".to_owned(),
            Self::Cut => "the router's own answer to a request the driver's own suspend, revert, end or open, or a change of leader, may have cut: counted for nothing".to_owned(),
            Self::Counted => format!(
                "the router's own answer: counted, and a second request in a row, let in {} s or more after it, reverts the session to its last durable save",
                dead::DEAD_APART.as_secs()
            ),
            Self::Proof(proof) => format!(
                "the router's own answer to a second request in a row (the first, {}, sent {} ms before): the session's process answers nothing, and the driver reverts it to its last durable save",
                proof.first.request,
                proof.second.sent.saturating_duration_since(proof.first.sent).as_millis()
            ),
        }
    }
}

/// How many lines for a 503 the driver writes for each agent in a minute
/// (`Said503`).
pub const LINES_503_PER_MINUTE: usize = 10;

/// The bound on the driver's lines for the 503s the door answered: at most
/// [`LINES_503_PER_MINUTE`] for each agent in a minute, a minute that
/// starts with the agent's first line after the last one ended. The lines
/// left out are counted, and the first line of the next minute says how
/// many; with no such line, the sweep writes the count once the minute has
/// ended ([`Said503::due`]), so an agent's count is written at most once a
/// minute and none is kept for ever. Each line says what the 503 came to
/// towards a dead process ([`dead`]); the bound is on the log alone, and
/// every line is weighed. Without the bound, a caller or an agent that
/// answers 503 sets the rate of the driver's log.
#[derive(Debug, Default)]
struct Said503 {
    /// By agent: when its minute began, the lines written in it, and the
    /// lines left out.
    agents: HashMap<String, (Instant, usize, usize)>,
}

/// A minute of [`Said503`].
const MINUTE: Duration = Duration::from_secs(60);

impl Said503 {
    /// The agents whose minute has ended at `now` with lines left out, each
    /// with how many, for the sweep to write: they are forgotten, so the
    /// agent's next line starts a new minute and says nothing of them.
    fn due(&mut self, now: Instant) -> Vec<(String, usize)> {
        let mut due = Vec::new();
        self.agents.retain(|agent, (began, _, left)| {
            if now.saturating_duration_since(*began) < MINUTE {
                return true;
            }
            if *left > 0 {
                due.push((agent.clone(), *left));
            }
            false
        });
        due.sort();
        due
    }

    /// Whether a line for a 503 of `agent` at `now` is written: `Some`
    /// with the lines left out in the minute before, which it says, or
    /// `None` when it is left out.
    fn admit(&mut self, agent: &str, now: Instant) -> Option<usize> {
        self.agents.retain(|_, (began, _, left)| {
            now.saturating_duration_since(*began) < MINUTE || *left > 0
        });
        let entry = self.agents.entry(agent.to_owned()).or_insert((now, 0, 0));
        let (began, written, left) = entry;
        if now.saturating_duration_since(*began) >= MINUTE {
            let before = *left;
            *entry = (now, 1, 0);
            return Some(before);
        }
        if *written < LINES_503_PER_MINUTE {
            *written += 1;
            Some(0)
        } else {
            *left += 1;
            None
        }
    }
}

/// What the door's log line says of a 503 it answered for a request this
/// server let in, for the driver's log: its response flags, Envoy's details
/// of the status (`via_upstream`: the router's answer, passed on), the
/// body's length, whether the answer carried the router's
/// `x-envoy-upstream-service-time` (in the door's metadata,
/// `tenir.door.answer`), when the router's first byte came, and why the
/// connection to the router failed. No header of the request, no body, no
/// claim. `None` for another status. The suite's `agent-fault-worker` keeps
/// these lines as what a real Agent Substrate gave.
fn facts_of_503(entry: &envoy::HttpAccessLogEntry) -> Option<String> {
    let response = entry.response.as_ref()?;
    if response.response_code != Some(503) {
        return None;
    }
    let common = entry.common_properties.as_ref();
    let flags = common
        .and_then(|c| c.response_flags.as_ref())
        .map_or_else(|| "-".to_owned(), envoy::ResponseFlags::codes);
    let service_time = common
        .and_then(|c| c.metadata.as_ref())
        .and_then(|m| m.filter_metadata.get(ANSWER_METADATA))
        .and_then(|s| s.fields.get(ANSWER_SERVICE_TIME))
        .and_then(|v| match &v.kind {
            Some(prost_types::value::Kind::StringValue(text)) => Some(format!("{text:?}")),
            Some(prost_types::value::Kind::NumberValue(n)) => Some(n.to_string()),
            _ => None,
        })
        .unwrap_or_else(|| "none".to_owned());
    let first_byte = common
        .and_then(|c| c.time_to_first_upstream_rx_byte.as_ref())
        .map_or_else(
            || "none".to_owned(),
            |d| format!("{} ms", d.seconds * 1000 + i64::from(d.nanos / 1_000_000)),
        );
    let failure = common
        .map(|c| c.upstream_transport_failure_reason.as_str())
        .filter(|r| !r.is_empty())
        .unwrap_or("none");
    Some(format!(
        "response flags {flags}, details {:?}, body {} bytes, x-envoy-upstream-service-time {service_time}, router's first byte after {first_byte}, connection failure {failure:?}",
        response.response_code_details, response.response_body_bytes
    ))
}

/// A refusal, as the door gets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub status: u16,
    pub body: String,
    /// `Retry-After`, in seconds.
    pub retry_after: Option<u64>,
    /// For a refusal that says a fixed sentence ([`Sentence`]): the cause,
    /// which goes to the driver's log with the request's id and never to
    /// the caller.
    pub cause: Option<(Sentence, String)>,
}

/// The kinds of refusal whose words are a fixed sentence, not their cause:
/// a cause may hold Agent Substrate's error
/// text, a holder's pod name or a panic's message, which no caller reads.
/// The caller gets the sentence, with the request's id when the door gave
/// one; the driver's log gets the cause, with the same id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sentence {
    /// A fault of the driver or of Substrate's answer: 500.
    Fault,
    /// A passing condition: 503 with `Retry-After`.
    Later,
    /// An agent whose file the driver has not read, or cannot take yet,
    /// and which may exist ([`Missing::NotRead`]): 503 with
    /// `Retry-After`.
    NotRead,
    /// A version that cannot be used: 503 without `Retry-After`; its owner
    /// reads why in the agent's `VersionUnusable` Event.
    VersionUnusable,
    /// A session Agent Substrate reads crashed and holds no durable save
    /// of: 503 without `Retry-After`. The caller ends it and starts again.
    Crashed,
    /// A session that crashed again after three reverts in ten minutes:
    /// 503 without `Retry-After`. The caller ends it and starts again.
    CrashedOften,
    /// A session that crashed again after a revert by a replica that has
    /// not yet led alone for ten minutes ([`crate::driver::Reverted::NotYet`]): 503 with
    /// `Retry-After`, the seconds until that replica may revert it: the
    /// sooner of its having led alone for ten minutes and its own reverts of
    /// the session leaving that window.
    RestoredLater,
    /// `DELETE …/_tenir/session` for a session of the caller's that does
    /// not exist: 404.
    NoSession,
    /// `DELETE …/_tenir/session` with a tenant named in `Tenir-Tenant`, on
    /// the serving route: a tenant is shared by every caller trusted to name
    /// it, so none ends it: 403. On the candidate route the tenant is the
    /// scenario account's own candidate actor, which it ends.
    SharedTenant,
    /// Another method than `DELETE` on `…/_tenir/session`: 405.
    OnlyDelete,
    /// Another method than `POST` on `…/_tenir/suspend`, from the team's
    /// scenario account on the candidate route: 405.
    OnlyPost,
}

impl Sentence {
    /// What the caller reads, for `team`'s driver and the request `id`.
    pub fn sentence(self, team: &str, id: &str) -> String {
        let id = if id.is_empty() {
            "; the driver's log has the cause".to_owned()
        } else {
            format!("; the driver's log has the cause under the request id {id}")
        };
        match self {
            Sentence::Fault => format!("{team}'s session driver could not answer this request{id}"),
            Sentence::Later => {
                format!("{team}'s session driver cannot answer now: try again later{id}")
            }
            Sentence::NotRead => format!(
                "{team}'s session driver has not read this agent's file: try again later{id}"
            ),
            Sentence::VersionUnusable => format!(
                "the version this agent gives new sessions cannot be used now, and its owner sees why in the agent's events{id}"
            ),
            Sentence::Crashed => format!(
                "this session has crashed before its first save, so {team}'s session driver has nothing to restore it to: end it with DELETE on its _tenir/session path, and the same name then opens a new, empty session{id}"
            ),
            Sentence::CrashedOften => format!(
                "this session has crashed again soon after it was restored, and {team}'s session driver restores it no more: end it with DELETE on its _tenir/session path, and the same name then opens a new, empty session{id}"
            ),
            Sentence::RestoredLater => format!(
                "this session has crashed again soon after it was restored, and {team}'s session driver, which began to lead lately and cannot know every restore of it, restores it once it may, in the seconds Retry-After gives: try again then, or end it with DELETE on its _tenir/session path to start a new, empty session at once{id}"
            ),
            Sentence::NoSession => {
                format!("there is no session of yours under this name to end{id}")
            }
            Sentence::SharedTenant => format!(
                "a tenant named in Tenir-Tenant is shared by every caller trusted to name it, and no caller ends it{id}"
            ),
            Sentence::OnlyDelete => format!(
                "a session's _tenir/session path takes DELETE alone, which ends the session{id}"
            ),
            Sentence::OnlyPost => format!(
                "a candidate session's _tenir/suspend path takes POST alone, which suspends the session{id}"
            ),
        }
    }
}

impl Refused {
    fn new(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
            retry_after: None,
            cause: None,
        }
    }

    /// The driver's own answer to a call under `_tenir/` that it did:
    /// `status` with no body.
    fn done(status: u16) -> Self {
        Self::new(status, "")
    }

    fn later(body: impl Into<String>) -> Self {
        Self {
            status: 503,
            body: body.into(),
            retry_after: Some(RETRY_AFTER_SECONDS),
            cause: None,
        }
    }

    /// A refusal of `kind` for `cause`: its words are written when the
    /// request's id is known ([`Door::decide`]).
    fn fixed(kind: Sentence, cause: String) -> Self {
        let (status, retry_after) = match kind {
            Sentence::Fault => (500, None),
            Sentence::Later | Sentence::NotRead | Sentence::RestoredLater => {
                (503, Some(RETRY_AFTER_SECONDS))
            }
            Sentence::VersionUnusable | Sentence::Crashed | Sentence::CrashedOften => (503, None),
            Sentence::NoSession => (404, None),
            Sentence::SharedTenant => (403, None),
            Sentence::OnlyDelete | Sentence::OnlyPost => (405, None),
        };
        Self {
            status,
            body: String::new(),
            retry_after,
            cause: Some((kind, cause)),
        }
    }

    /// The refusal of a typed failure: its [`Answer`]'s status, its words or
    /// a fixed sentence, and `Retry-After` for a passing condition and for
    /// `atOnce` alone.
    fn of(e: &OpenError) -> Self {
        let answer = e.answer();
        let sentence = match answer {
            Answer::Fault => Some(Sentence::Fault),
            Answer::TryLater => Some(Sentence::Later),
            Answer::VersionUnusable => Some(Sentence::VersionUnusable),
            _ => None,
        };
        if let Some(kind) = sentence {
            return Self::fixed(kind, e.to_string());
        }
        let mut refused = Self::new(answer.status(), e.to_string());
        if answer == Answer::AtOnce {
            refused.retry_after = Some(AT_ONCE_RETRY_AFTER_SECONDS);
        }
        refused
    }
}

impl From<Refusal> for Refused {
    fn from(r: Refusal) -> Self {
        Self::of(&OpenError::Refused(r))
    }
}

impl From<OpenError> for Refused {
    fn from(e: OpenError) -> Self {
        Self::of(&e)
    }
}

/// The answer the server decided on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Allowed, to this actor of the team's atespace. After a revert, until
    /// the session is saved again, `restored` is what
    /// `Tenir-Session-Restored` says: a time no later than the save the
    /// session went back to.
    Allowed {
        actor: String,
        restored: Option<std::time::SystemTime>,
    },
    Refused(Refused),
}

/// The server on the driver's port. Clones share everything.
pub struct Door<L> {
    inner: Arc<Inner<L>>,
}

impl<L> Clone for Door<L> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

struct Inner<L> {
    driver: Arc<Driver<L>>,
    agents: Arc<dyn Agents>,
    known: Mutex<Known>,
    /// One lock for each session being opened, by actor.
    opening: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// The finds and opens running as tasks: at most one for each name in
    /// `opening`.
    detached: AtomicUsize,
    flight: Mutex<Flight>,
    /// Held while the team's actors are listed for a term that has no list
    /// yet, so that the first questions of a term make one list.
    listing: tokio::sync::Mutex<()>,
    /// [`LOG_SLACK`], or less in a test.
    slack: Mutex<Duration>,
    /// [`crate::CANDIDATE_IDLE`], or less in a test.
    candidate_idle: Mutex<Duration>,
    /// [`HOLD_FOR`], or less in a test.
    hold: Mutex<Duration>,
    /// [`SUSPEND_CALL_WAIT`], or less in a test.
    suspend_call_wait: Mutex<Duration>,
    /// Where the server learns which workers drain, if it does.
    workers: Mutex<Option<Arc<dyn crate::workers::Workers>>>,
    /// [`DRAIN_WAIT`], or less in a test.
    drain_wait: Mutex<Duration>,
    /// How many lines for a 503 the driver wrote and left out, by agent, in
    /// the present minute ([`Said503`]).
    said_503: Mutex<Said503>,
    /// The lines that count towards a dead process, by session
    /// ([`dead::Dead`]).
    dead: Mutex<dead::Dead>,
    /// The reads of a session after the router's own 503 for it
    /// ([`Door::look_again`]): when each session was last read so, and how
    /// many reads are under way.
    looks: Mutex<(HashMap<String, Instant>, usize)>,
    /// Woken each time a suspend or an end under way ends, for the
    /// questions that wait for one ([`WAIT_MOST`]).
    changed: tokio::sync::Notify,
    counters: Counters,
    /// The task that hears the driver's news.
    news: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// When the last list the server took from the news was read, for a
    /// test to know that a list it sent has been taken.
    #[cfg(test)]
    heard: Mutex<Option<Instant>>,
}

impl<L> Drop for Inner<L> {
    fn drop(&mut self) {
        if let Some(task) = self
            .news
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            task.abort();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a question names, before the caller is read.
struct Question<'a> {
    agent: Name,
    route: Route,
    reserved: bool,
    /// For a path under `_tenir/`: what follows it, `%XX` decoded.
    call: String,
    method: &'a str,
    headers: &'a HashMap<String, String>,
    request_id: &'a str,
}

/// The route's mark, as the door's route names it under [`ROUTE_CONTEXT`]:
/// its team, its agent, and whether it is the candidate route
/// (`<team>/<agent>` or `<team>/<agent>/_candidate`). `None` for any other
/// shape.
pub fn route_mark(mark: &str) -> Option<(&str, &str, bool)> {
    let mut parts = mark.split('/');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(t), Some(a), None, None) => Some((t, a, false)),
        (Some(t), Some(a), Some(CANDIDATE), None) => Some((t, a, true)),
        _ => None,
    }
}

/// The request's id: the one the door makes in `x-request-id`, else Envoy's
/// own, else empty.
fn request_id_in(http: &envoy::HttpRequest) -> &str {
    http.headers
        .get(REQUEST_ID_HEADER)
        .map(String::as_str)
        .filter(|id| !id.is_empty())
        .unwrap_or(http.id.as_str())
}

/// [`request_id_in`] the question's request, if it carries one.
fn request_id_of(request: &envoy::CheckRequest) -> &str {
    request
        .attributes
        .as_ref()
        .and_then(|a| a.request.as_ref())
        .and_then(|r| r.http.as_ref())
        .map_or("", request_id_in)
}

/// `text` with each `%XX` decoded, where `XX` is hexadecimal.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (
                char::from(bytes[i + 1]).to_digit(16),
                char::from(bytes[i + 2]).to_digit(16),
            )
        {
            out.push(u8::try_from(h * 16 + l).unwrap_or(b'%'));
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether `segment`, a path segment, is `_tenir` in any spelling the door's
/// route matches: any case, any character `%XX`-encoded.
pub fn is_reserved(segment: &str) -> bool {
    percent_decoded(segment).eq_ignore_ascii_case(RESERVED)
}

/// The claims the driver reads of one issuer's token, from the door's
/// metadata: `Ok(None)` when the door handed over no claims under `issuer`'s
/// key, a refusal when it handed over claims with no `sub`. Envoy hands the
/// token's payload over whole, its numbers as doubles: `iat` and `exp` are
/// read when they are whole numbers, and `kubernetes.io.pod` when it names a
/// pod by a `name` and a `uid` ([`TokenClaims`]).
fn token_of(
    claims: Option<&prost_types::Struct>,
    issuer: Issuer,
) -> Result<Option<TokenClaims<'_>>, Refusal> {
    use prost_types::value::Kind;
    let Some(value) = claims.and_then(|c| c.fields.get(issuer.key())) else {
        return Ok(None);
    };
    let Some(Kind::StructValue(fields)) = &value.kind else {
        return Err(Refusal::NoSubject { issuer });
    };
    fn get<'s>(s: &'s prost_types::Struct, key: &str) -> Option<&'s Kind> {
        s.fields.get(key).and_then(|v| v.kind.as_ref())
    }
    fn text<'s>(s: &'s prost_types::Struct, key: &str) -> Option<&'s str> {
        match get(s, key) {
            Some(Kind::StringValue(t)) if !t.is_empty() => Some(t.as_str()),
            _ => None,
        }
    }
    let time = |key| match get(fields, key) {
        Some(Kind::NumberValue(n)) if n.is_finite() && n.fract() == 0.0 && n.abs() < 1e15 =>
        {
            #[allow(clippy::cast_possible_truncation)]
            Some(*n as i64)
        }
        _ => None,
    };
    let sub = text(fields, "sub").ok_or(Refusal::NoSubject { issuer })?;
    let pod_bound = match get(fields, "kubernetes.io") {
        Some(Kind::StructValue(k8s)) => match get(k8s, "pod") {
            Some(Kind::StructValue(pod)) => {
                text(pod, "name").is_some() && text(pod, "uid").is_some()
            }
            _ => false,
        },
        _ => false,
    };
    Ok(Some(TokenClaims {
        sub,
        iat: time("iat"),
        exp: time("exp"),
        pod_bound,
    }))
}

impl<L: Lease> Door<L> {
    /// The server of `driver`, for the agents `agents` holds. It hears the
    /// driver's news about its sessions from now on, in a task of the
    /// current runtime.
    pub fn new(driver: Arc<Driver<L>>, agents: Arc<dyn Agents>) -> Self {
        let mut news = driver.news();
        let inner = Arc::new(Inner {
            driver,
            agents,
            known: Mutex::new(Known::default()),
            opening: Mutex::new(HashMap::new()),
            detached: AtomicUsize::new(0),
            flight: Mutex::new(Flight::default()),
            listing: tokio::sync::Mutex::new(()),
            slack: Mutex::new(LOG_SLACK),
            candidate_idle: Mutex::new(crate::driver::CANDIDATE_IDLE),
            hold: Mutex::new(HOLD_FOR),
            suspend_call_wait: Mutex::new(SUSPEND_CALL_WAIT),
            workers: Mutex::new(None),
            drain_wait: Mutex::new(DRAIN_WAIT),
            said_503: Mutex::new(Said503::default()),
            dead: Mutex::new(dead::Dead::default()),
            looks: Mutex::new((HashMap::new(), 0)),
            changed: tokio::sync::Notify::new(),
            counters: Counters::default(),
            news: Mutex::new(None),
            #[cfg(test)]
            heard: Mutex::new(None),
        });
        let weak: Weak<Inner<L>> = Arc::downgrade(&inner);
        let task = tokio::spawn(async move {
            loop {
                let heard = news.recv().await;
                let Some(inner) = weak.upgrade() else { return };
                match heard {
                    Ok(SessionNews::Deleting { actor }) => {
                        lock(&inner.known).sessions.remove(&actor);
                        lock(&inner.flight).life.ended(&actor, Instant::now());
                    }
                    Ok(SessionNews::Listed {
                        term,
                        since,
                        actors,
                        seen,
                    }) => {
                        lock(&inner.known).listed(term, since, &actors);
                        let mut flight = lock(&inner.flight);
                        flight.listed(since, &actors);
                        let kept = flight.life_listed(term, since, &seen, |actor| {
                            inner.driver.revert_unanswered(actor)
                        });
                        drop(flight);
                        say_kept(since, &kept);
                        #[cfg(test)]
                        {
                            *lock(&inner.heard) = Some(since);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        lock(&inner.known).sessions.clear();
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        *lock(&inner.news) = Some(task);
        Self { inner }
    }

    /// Another slack than [`LOG_SLACK`], for the tests that run in real
    /// time.
    #[cfg(test)]
    pub(crate) fn set_slack(&self, slack: Duration) {
        *lock(&self.inner.slack) = slack;
    }

    /// Another idle time for candidate sessions than
    /// [`crate::CANDIDATE_IDLE`], for the tests that run in real time.
    #[cfg(test)]
    pub(crate) fn set_candidate_idle(&self, idle: Duration) {
        *lock(&self.inner.candidate_idle) = idle;
    }

    /// Another hold than [`HOLD_FOR`], for the tests that run in real time.
    #[cfg(test)]
    pub(crate) fn set_hold(&self, hold: Duration) {
        *lock(&self.inner.hold) = hold;
    }

    /// Another wait for a scenario's suspend than [`SUSPEND_CALL_WAIT`], for
    /// the tests that run in real time.
    #[cfg(test)]
    pub(crate) fn set_suspend_call_wait(&self, wait: Duration) {
        *lock(&self.inner.suspend_call_wait) = wait;
    }

    /// Another wait for a draining worker than [`DRAIN_WAIT`], for the tests
    /// that run in real time.
    #[cfg(test)]
    pub(crate) fn set_drain_wait(&self, wait: Duration) {
        *lock(&self.inner.drain_wait) = wait;
    }

    /// The server, learning from `workers` which workers drain: its sweep
    /// then suspends the sessions on them.
    pub fn with_workers(self, workers: Arc<dyn crate::workers::Workers>) -> Self {
        *lock(&self.inner.workers) = Some(workers);
        self
    }

    fn driver(&self) -> &Driver<L> {
        &self.inner.driver
    }

    fn acting(&self) -> bool {
        self.driver().leadership().acting()
    }

    /// What the server has done since it started.
    pub fn stats(&self) -> Stats {
        let c = &self.inner.counters;
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let flight = lock(&self.inner.flight);
        Stats {
            checks: get(&c.checks),
            allowed: get(&c.allowed),
            from_memory: get(&c.from_memory),
            opened: get(&c.opened),
            log_lines: get(&c.log_lines),
            unmatched: flight.unmatched,
            given_up: flight.given_up,
            in_flight: u64::try_from(flight.open.len()).unwrap_or(u64::MAX),
            peak_in_flight: u64::try_from(flight.peak).unwrap_or(u64::MAX),
            streams_ended: get(&c.streams_ended),
            health_serving: get(&c.health_serving),
            health_not_serving: get(&c.health_not_serving),
        }
    }

    /// The requests in flight to `actor` now, for what will act on them
    /// (the idle suspend). Nothing acts on it here. A new term of
    /// the lease does not reset them (the module's "What the server keeps in
    /// memory"): the count errs on the busy side.
    pub fn in_flight(&self, actor: &str) -> usize {
        let mut flight = lock(&self.inner.flight);
        flight.expire(Instant::now());
        flight.actors.get(actor).map_or(0, |(n, _)| *n)
    }

    /// Since when `actor` has had no request in flight: `None` while it has
    /// one. A replica that took the lease treats every session as having
    /// had a request when its term began, since the requests the previous leader let through
    /// may still be in flight: so the answer is never earlier than that.
    pub fn quiet_since(&self, actor: &str) -> Option<Instant> {
        let mut flight = lock(&self.inner.flight);
        flight.expire(Instant::now());
        let term = self.driver().leadership().term_since();
        match flight.actors.get(actor) {
            Some((n, _)) if *n > 0 => None,
            Some((_, last)) => Some(term.map_or(*last, |t| t.max(*last))),
            None => Some(term.unwrap_or_else(Instant::now)),
        }
    }

    /// The sessions this server takes to be running, with no suspend or end
    /// under way, in the order of their names: for a test, and a log line.
    pub fn running(&self) -> Vec<String> {
        let flight = lock(&self.inner.flight);
        let mut running: Vec<String> = flight
            .life
            .running
            .keys()
            .filter(|a| !flight.life.busy.contains_key(*a))
            .cloned()
            .collect();
        running.sort();
        running
    }

    /// How many sessions are being opened now: their locks are kept until
    /// their opens end.
    pub fn opening(&self) -> usize {
        lock(&self.inner.opening).len()
    }

    /// How many finds and opens run now as tasks, each of which may outlive
    /// the question that started it: at most one for each session's name.
    pub fn detached(&self) -> usize {
        self.inner.detached.load(Ordering::Relaxed)
    }

    /// Whether this server answers `actor` from memory now.
    pub fn knows(&self, actor: &str) -> bool {
        let term = self.driver().leadership().term();
        lock(&self.inner.known).holds(term, actor)
    }

    /// The question's route, agent and path, or why it is refused.
    fn read_route<'a>(
        &self,
        http: &'a envoy::HttpRequest,
        context: &HashMap<String, String>,
    ) -> Result<Question<'a>, Refused> {
        let team = self.driver().atespace();
        let mark = context.get(ROUTE_CONTEXT).map(String::as_str).unwrap_or("");
        let Some((route_team, agent, candidate)) = route_mark(mark) else {
            return Err(Refused::new(
                403,
                format!("the door named no route of {team}'s agents ({mark:?})"),
            ));
        };
        if route_team != team {
            return Err(Refused::new(
                403,
                format!("this is {team}'s session driver, and the route is {route_team}'s"),
            ));
        }
        let agent = Name::new(agent).map_err(|_| {
            Refused::new(403, format!("the door named no agent of {team} ({mark:?})"))
        })?;
        let path = http.path.split(['?', '#']).next().unwrap_or("");
        let prefix = format!("/{team}/{agent}/");
        let rest = path.strip_prefix(&prefix).ok_or_else(|| {
            Refused::new(
                403,
                format!("the path is not under the route {team}/{agent}"),
            )
        })?;
        let (route, rest) = if candidate {
            let rest = rest.strip_prefix(&format!("{CANDIDATE}/")).ok_or_else(|| {
                Refused::new(
                    403,
                    format!("the path is not under the candidate route of {team}/{agent}"),
                )
            })?;
            let (version, rest) = rest.split_once('/').unwrap_or((rest, ""));
            let version = Name::new(version)
                .map_err(|_| Refused::new(404, format!("{agent} has no version {version:?}")))?;
            (Route::Candidate(version), rest)
        } else {
            (Route::Serving, rest)
        };
        let (first, call) = rest.split_once('/').unwrap_or((rest, ""));
        let request_id = request_id_in(http);
        Ok(Question {
            agent,
            route,
            reserved: is_reserved(first),
            call: percent_decoded(call),
            method: http.method.as_str(),
            headers: &http.headers,
            request_id,
        })
    }

    /// The answer to one question (the module's order). A refusal of a
    /// [`Sentence`] kind gets its sentence here, and its cause goes to the
    /// driver's log, both with the request's id.
    pub async fn decide(&self, request: &envoy::CheckRequest) -> Decision {
        match self.decision(request).await {
            Ok(actor) => {
                let restored = lock(&self.inner.flight)
                    .life
                    .restored
                    .get(&actor)
                    .map(|r| r.save);
                Decision::Allowed { actor, restored }
            }
            Err(mut refused) => {
                if let Some((kind, cause)) = &refused.cause {
                    let id = request_id_of(request);
                    let team = self.driver().atespace();
                    eprintln!(
                        "tenir session-driver: refused request {} {}: {cause}",
                        if id.is_empty() { "(no id)" } else { id },
                        refused.status
                    );
                    refused.body = kind.sentence(team, id);
                }
                Decision::Refused(refused)
            }
        }
    }

    async fn decision(&self, request: &envoy::CheckRequest) -> Result<String, Refused> {
        let asked = Instant::now();
        let deadline = asked + WAIT_MOST;
        let team = self.driver().atespace().to_owned();
        let not_acting = || {
            Refused::later(format!(
                "this replica of {team}'s session driver does not lead now: try again"
            ))
        };
        if !self.acting() {
            return Err(not_acting());
        }
        let attributes = request.attributes.as_ref();
        let Some(http) = attributes
            .and_then(|a| a.request.as_ref())
            .and_then(|r| r.http.as_ref())
        else {
            return Err(Refused::new(
                500,
                "the door's question carries no HTTP request",
            ));
        };
        let empty = HashMap::new();
        let context = attributes.map_or(&empty, |a| &a.context_extensions);
        let question = self.read_route(http, context)?;
        let Some(file) = self.inner.agents.agent(&question.agent) else {
            // 404 only for an agent the driver knows not to exist; "try
            // later" for one it may not have read yet.
            let missing = tokio::time::timeout_at(
                deadline,
                self.inner.agents.missing(&question.agent, asked),
            )
            .await
            .unwrap_or_else(|_| {
                Missing::NotRead(format!(
                    "the read of the agents' ConfigMaps took longer than {} s",
                    WAIT_MOST.as_secs()
                ))
            });
            return Err(match missing {
                Missing::Gone => Refused::new(
                    404,
                    format!("{team}'s session driver serves no agent {}", question.agent),
                ),
                Missing::NotRead(cause) => Refused::fixed(
                    Sentence::NotRead,
                    format!("agent {}: {cause}", question.agent),
                ),
            });
        };
        // Who asks: the door's verified claims, and nothing else.
        let claims = attributes
            .and_then(|a| a.metadata_context.as_ref())
            .and_then(|m| m.filter_metadata.get(CLAIMS_NAMESPACE));
        let caller = VerifiedCaller::from_door(DoorClaims {
            pod: token_of(claims, Issuer::ApiServer)?,
            actor: token_of(claims, Issuer::Substrate)?,
        })?;
        let ask = Ask {
            caller: &caller,
            route: &question.route,
            session: question.headers.get(SESSION_HEADER).map(String::as_str),
            tenant: question.headers.get(TENANT_HEADER).map(String::as_str),
        };
        if question.reserved {
            return Err(self.reserved(&file, &ask, &question).await);
        }
        let admitted = self.driver().admit(&file, &ask)?;
        let actor = admitted.actor;
        // What this server knows of the session's life, before any call: a
        // crashed session, one being suspended or ended, and an agent that
        // runs all it may with none to suspend are refused here.
        self.before_find(&file, &actor, deadline).await?;
        let term = self.driver().leadership().term();
        if lock(&self.inner.known).holds(term, &actor) {
            bump(&self.inner.counters.from_memory);
        } else {
            // The session reserved to make its room is given back by the
            // task when its find or open fails (`Reserving`).
            self.find_or_open(&file, &caller, &question.route, &ask, &actor, term)
                .await?;
        }
        // Anything above may have waited: a replica that stopped acting
        // meanwhile refuses.
        if !self.acting() {
            lock(&self.inner.flight).life.reserved.remove(&actor);
            return Err(not_acting());
        }
        // A place to run, and the request counted in flight, in one step.
        self.place(&file, &actor, question.request_id, deadline)
            .await?;
        Ok(actor)
    }

    /// Finds the session `actor`, and opens it when it is not there, as one
    /// task of its own, one at a time for one session. The question
    /// takes the session's lock itself, looks again whether the session is
    /// known, and only then starts the task, with the lock moved into it. A
    /// question that waits for the lock waits in its own handler, and goes
    /// with it when Envoy gives up. Envoy giving up on the question that
    /// started the task drops the handler's wait and not the task: the reads
    /// of the find, `GetActor` and `GetActorEgressPolicy`, and the open after
    /// them go on, and the session is kept as found when they end. So a
    /// caller's retry finds the session in memory, or waits on the task's
    /// lock while the work is under way and then finds it there, however
    /// slow Agent Substrate is: no retry starts the find again from nothing
    /// while one runs, and at most one task outlives its question for one
    /// session's name ([`Door::detached`]).
    ///
    /// What holds the bounds is where it was: `sessions.max` is checked by
    /// the open under the agent's lock, a full agent is refused from memory
    /// before that lock by the find ([`Driver::find_session`]), and a place
    /// to run is given after this, by [`Door::place`], under the server's
    /// one lock. The task's lock is the session's own, not the agent's.
    async fn find_or_open(
        &self,
        file: &Arc<DriverFile>,
        caller: &VerifiedCaller,
        route: &Route,
        ask: &Ask<'_>,
        actor: &str,
        term: u64,
    ) -> Result<(), Refused> {
        let mut opening = Opening::of(self, actor);
        // While it waits here, the question has started nothing: dropped by
        // Envoy, it leaves nothing behind.
        opening.wait().await;
        if lock(&self.inner.known).holds(term, actor) {
            return Ok(());
        }
        opening.detach();
        let door = self.clone();
        let file = file.clone();
        let caller = caller.clone();
        let route = route.clone();
        let session = ask.session.map(str::to_owned);
        let tenant = ask.tenant.map(str::to_owned);
        let actor = actor.to_owned();
        let task = tokio::spawn(async move {
            let ask = Ask {
                caller: &caller,
                route: &route,
                session: session.as_deref(),
                tenant: tenant.as_deref(),
            };
            let mut reserving = Reserving::start(&door, &actor);
            let done = door.find_else_open(&file, &ask, &actor, term).await;
            reserving.found = done.is_ok();
            drop(reserving);
            drop(opening);
            done
        });
        match task.await {
            Ok(opened) => opened,
            Err(e) => Err(Refused::fixed(
                Sentence::Fault,
                format!("finding or opening the session failed: {e}"),
            )),
        }
    }

    /// The work of [`Door::find_or_open`], with the session's lock held: a
    /// session Substrate holds whole is kept, a crashed one refused, and one
    /// that is not there opened.
    async fn find_else_open(
        &self,
        file: &DriverFile,
        ask: &Ask<'_>,
        actor: &str,
        term: u64,
    ) -> Result<(), Refused> {
        match self.driver().find_session(file, ask).await? {
            // Crashed: the place to run starts its revert (`Door::place`).
            Some(whole) if whole.actor.state() == ate::ActorState::Crashed => {
                lock(&self.inner.flight).life.crash(actor, Instant::now());
                lock(&self.inner.known).keep(term, actor, Instant::now());
                Ok(())
            }
            Some(_whole) => {
                lock(&self.inner.known).keep(term, actor, Instant::now());
                Ok(())
            }
            None => {
                self.driver().open_session(file, ask).await?;
                bump(&self.inner.counters.opened);
                lock(&self.inner.known).keep(term, actor, Instant::now());
                Ok(())
            }
        }
    }

    /// The answer to the door, as Envoy's message.
    fn answer(&self, decision: Decision) -> envoy::CheckResponse {
        use envoy::{
            CheckResponse, DeniedHttpResponse, HeaderValue, HeaderValueOption, HttpResponse,
            HttpStatus, OVERWRITE_IF_EXISTS_OR_ADD, OkHttpResponse, RPC_OK, RPC_PERMISSION_DENIED,
            RpcStatus,
        };
        let header = |key: &str, value: String| HeaderValueOption {
            header: Some(HeaderValue {
                key: key.to_owned(),
                value,
            }),
            append_action: OVERWRITE_IF_EXISTS_OR_ADD,
        };
        match decision {
            Decision::Allowed { actor, restored } => CheckResponse {
                status: Some(RpcStatus {
                    code: RPC_OK,
                    message: String::new(),
                }),
                http_response: Some(HttpResponse::OkResponse(OkHttpResponse {
                    headers: vec![header(
                        TARGET_HEADER,
                        format!("{}/{actor}", self.driver().atespace()),
                    )],
                    response_headers_to_add: restored
                        .map(|save| header(RESTORED_HEADER, restored_value(save)))
                        .into_iter()
                        .collect(),
                })),
            },
            Decision::Refused(refused) => {
                let mut headers = Vec::new();
                if !refused.body.is_empty() {
                    headers.push(header(
                        "content-type",
                        "text/plain; charset=utf-8".to_owned(),
                    ));
                }
                if let Some(seconds) = refused.retry_after {
                    headers.push(header("retry-after", seconds.to_string()));
                }
                CheckResponse {
                    status: Some(RpcStatus {
                        code: RPC_PERMISSION_DENIED,
                        message: refused.body.clone(),
                    }),
                    http_response: Some(HttpResponse::DeniedResponse(DeniedHttpResponse {
                        status: Some(HttpStatus {
                            code: i32::from(refused.status),
                        }),
                        headers,
                        body: if refused.body.is_empty() {
                            String::new()
                        } else {
                            format!("{}\n", refused.body)
                        },
                    })),
                }
            }
        }
    }

    /// Takes one access-log message: each line ends its request in flight,
    /// and a line of a request this replica let in may count towards a dead
    /// process ([`dead`]).
    fn logged(&self, message: &envoy::StreamAccessLogsMessage) {
        let Some(logs) = &message.http_logs else {
            return;
        };
        let now = Instant::now();
        let wall = std::time::SystemTime::now();
        let term = self.driver().leadership().term();
        let mut flight = lock(&self.inner.flight);
        let mut quiet = Vec::new();
        let mut said = Vec::new();
        let mut lines = Vec::new();
        for entry in &logs.log_entry {
            bump(&self.inner.counters.log_lines);
            let id = entry.request.as_ref().map_or("", |r| r.request_id.as_str());
            let age = line_age(entry.common_properties.as_ref(), wall);
            if id.is_empty() {
                flight.unmatched += 1;
            } else if let Some((actor, since)) =
                flight.open.get(id).map(|o| (o.actor.clone(), o.since))
            {
                flight.end(id, now, age);
                // When the door sent the answer, by the line's own times,
                // on this replica's clock: never before the request was let
                // in.
                let sent = now.checked_sub(age).map_or(since, |at| at.max(since));
                lines.push((
                    actor.clone(),
                    dead::said_of(entry),
                    dead::Counted {
                        request: id.to_owned(),
                        since,
                        sent,
                        term,
                    },
                    facts_of_503(entry),
                ));
                if flight.actors.get(&actor).is_some_and(|(n, _)| *n == 0) {
                    quiet.push(actor);
                }
            } else {
                flight.end(id, now, age);
            }
        }
        drop(flight);
        for (actor, what, line, facts) in lines {
            let verdict = self.weigh(&actor, what, line.clone(), now);
            // One line for each 503, within a bound for each agent
            // (`Said503`).
            if let Some(facts) = facts {
                let agent = crate::names::agent_of(&actor).map_or("", |(a, _)| a);
                if let Some(before) = lock(&self.inner.said_503).admit(agent, now) {
                    let before = if before == 0 {
                        String::new()
                    } else {
                        format!(
                            " ({before} such lines of agent {agent} left out in the minute before)"
                        )
                    };
                    said.push(format!(
                        "tenir session-driver: the door answered 503 for session {actor}, request {}, {} ms after this replica let it in: {facts}; {}{before}",
                        line.request,
                        line.sent.saturating_duration_since(line.since).as_millis(),
                        verdict.said()
                    ));
                }
            }
            if let Weighed::Proof(proof) = verdict {
                let door = self.clone();
                tokio::spawn(async move { door.revert_dead(proof).await });
            }
        }
        for line in said {
            eprintln!("{line}");
        }
        // A session that runs past `saveEvery` is saved at its first moment
        // with no request in flight: this one, once its lines are weighed,
        // so that one whose 503 was just counted is not saved
        // (`Door::due`).
        let due = self.due_saves(&mut lock(&self.inner.flight), &quiet, now);
        for (file, actor, busy) in due {
            let door = self.clone();
            tokio::spawn(async move {
                door.suspend_marked(&file, &actor, SuspendFor::Save, busy)
                    .await
            });
        }
    }

    /// What one log line of `actor`'s, of a request this replica let in,
    /// comes to towards a dead process ([`dead`]).
    fn weigh(&self, actor: &str, what: dead::Said, line: dead::Counted, now: Instant) -> Weighed {
        match what {
            dead::Said::Other => Weighed::Other,
            dead::Said::RouterOther => {
                if self.look_again(actor, now) {
                    Weighed::Look
                } else {
                    Weighed::Other
                }
            }
            dead::Said::OwnAnswer => {
                lock(&self.inner.dead).own_answer(actor, line.sent, now);
                Weighed::Own
            }
            dead::Said::RouterTermination => {
                let Some(file) = self.file_of(actor) else {
                    return Weighed::Cut;
                };
                // A request let in before this replica had led for the
                // agent's answer limit and the time a log line takes, or
                // before the end of the driver's own last suspend, revert
                // or end of the session, or the open of a session under its
                // name, may have been cut by it: it counts for nothing.
                if self
                    .driver()
                    .cut_since(actor, line.since, self.limit_of(&file))
                {
                    return Weighed::Cut;
                }
                match lock(&self.inner.dead).termination(actor, line, now) {
                    Some(proof) => Weighed::Proof(proof),
                    None => Weighed::Counted,
                }
            }
        }
    }

    /// Serves the three services on `listener`, with `tls` read again every
    /// [`tls::RELOAD_EVERY`], until `stop` ends. A connection that comes
    /// before the files could be read once is closed; the files are tried
    /// again on that schedule, and each failure is said once.
    ///
    /// The tasks that accept connections and read the files again end with
    /// this future, however it ends: when `stop` ends, when the server
    /// fails, and when the task it runs in is aborted or dropped.
    /// The listener goes with them, so a port whose server is gone refuses
    /// connections instead of finishing handshakes that nobody serves.
    pub async fn serve(
        self,
        listener: TcpListener,
        tls: Arc<Tls>,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), tonic::transport::Error> {
        let reload = {
            let tls = tls.clone();
            tokio::spawn(async move {
                let mut said = String::new();
                loop {
                    match tls.reload() {
                        Ok(true) => {
                            said.clear();
                            eprintln!(
                                "tenir session-driver: serving the door with {}",
                                tls.files().bundle.display()
                            );
                        }
                        Ok(false) => {}
                        Err(e) => {
                            let line = e.to_string();
                            if line != said {
                                eprintln!("tenir session-driver: the door's port: {line}");
                                said = line;
                            }
                        }
                    }
                    tokio::time::sleep(tls::RELOAD_EVERY).await;
                }
            })
        };
        let (sender, receiver) = tokio::sync::mpsc::channel::<Conn>(64);
        let accept = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let Some(config) = tls.config() else { continue };
                let sender = sender.clone();
                tokio::spawn(async move {
                    let acceptor = tokio_rustls::TlsAcceptor::from(config);
                    if let Ok(Ok(stream)) =
                        tokio::time::timeout(HANDSHAKE_TIME, acceptor.accept(socket)).await
                    {
                        let _ = sender.send(Conn(stream)).await;
                    }
                });
            }
        });
        let _tasks = Aborted([reload.abort_handle(), accept.abort_handle()]);
        let incoming = futures::stream::unfold(receiver, |mut receiver| async move {
            receiver
                .recv()
                .await
                .map(|conn| (Ok::<_, io::Error>(conn), receiver))
        });
        tonic::transport::Server::builder()
            .add_service(AuthorizationServer::new(self.clone()))
            .add_service(AccessLogServiceServer::new(self.clone()))
            .add_service(HealthServer::new(self))
            .serve_with_incoming_shutdown(incoming, stop)
            .await
    }
}

/// Tasks aborted when this is dropped, as the future that holds it is.
struct Aborted<const N: usize>([tokio::task::AbortHandle; N]);

impl<const N: usize> Drop for Aborted<N> {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

#[tonic::async_trait]
impl<L: Lease> Authorization for Door<L> {
    async fn check(
        &self,
        request: Request<envoy::CheckRequest>,
    ) -> Result<Response<envoy::CheckResponse>, Status> {
        bump(&self.inner.counters.checks);
        let decision = self.decide(request.get_ref()).await;
        if matches!(decision, Decision::Allowed { .. }) {
            bump(&self.inner.counters.allowed);
        }
        Ok(Response::new(self.answer(decision)))
    }
}

#[tonic::async_trait]
impl<L: Lease> AccessLogService for Door<L> {
    /// Taken only while this replica serves, and ended within
    /// [`STREAM_LOOK`] of its no longer serving: Envoy keeps a stream on the
    /// replica it opened it on, and opens the next on the leader.
    async fn stream_access_logs(
        &self,
        request: Request<Streaming<envoy::StreamAccessLogsMessage>>,
    ) -> Result<Response<envoy::StreamAccessLogsResponse>, Status> {
        let leadership = self.driver().leadership().clone();
        let not_serving = || {
            Status::unavailable(format!(
                "this replica of {}'s session driver does not lead",
                self.driver().atespace()
            ))
        };
        if !leadership.serving() {
            return Err(not_serving());
        }
        let mut stream = request.into_inner();
        let mut look = tokio::time::interval(STREAM_LOOK);
        look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                message = stream.message() => match message {
                    Ok(Some(message)) => self.logged(&message),
                    Ok(None) => return Ok(Response::new(envoy::StreamAccessLogsResponse {})),
                    Err(status) => return Err(status),
                },
                _ = look.tick() => {
                    if !leadership.serving() {
                        bump(&self.inner.counters.streams_ended);
                        return Err(not_serving());
                    }
                }
            }
        }
    }
}

#[tonic::async_trait]
impl<L: Lease> Health for Door<L> {
    /// `SERVING` exactly when [`crate::Leadership::serving`] is true at the
    /// moment of asking, `NOT_SERVING` at every other time; any other
    /// service is unknown (`NOT_FOUND`). It takes no lock that an open holds.
    async fn check(
        &self,
        request: Request<envoy::HealthCheckRequest>,
    ) -> Result<Response<envoy::HealthCheckResponse>, Status> {
        let service = &request.get_ref().service;
        if service != DRIVER_HEALTH_SERVICE {
            return Err(Status::not_found(format!("no service {service:?}")));
        }
        let status = if self.driver().leadership().serving() {
            bump(&self.inner.counters.health_serving);
            envoy::SERVING
        } else {
            bump(&self.inner.counters.health_not_serving);
            envoy::NOT_SERVING
        };
        Ok(Response::new(envoy::HealthCheckResponse { status }))
    }
}

/// A connection whose TLS handshake is done.
struct Conn(tokio_rustls::server::TlsStream<TcpStream>);

impl tonic::transport::server::Connected for Conn {
    type ConnectInfo = ();

    fn connect_info(&self) -> Self::ConnectInfo {}
}

impl AsyncRead for Conn {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for Conn {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.0.is_write_vectored()
    }
}
