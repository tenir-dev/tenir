// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a team's session driver does in Substrate, one operation at a time:
//! create the templates the agent's file
//! holds and Substrate lacks, open a session's actor with its egress policy,
//! suspend, revert, and move an actor to another version.
//!
//! The driver builds no template. The renderer wrote each
//! version's template, whole and named, into the agent's file, and the driver
//! creates exactly that. What a version keeps, runs and may use, it takes
//! from that template, never from `settings.versions`: a template's name
//! carries no version, so only the template says what it is. A session's
//! version is the one whose template the session's actor names.
//!
//! **A session stays on its version.** A new session gets the version the
//! file gives new sessions; every other session keeps the template its actor
//! names through suspends, resumes, saves, drains and reverts, and a session
//! whose version the file no longer names goes on as it is. Three things the
//! file says change that:
//!
//! - **A version marked "move everyone"** (`settings.moveEveryone`): each
//!   serving session on another template is pointed at the marked version's
//!   while it is suspended ([`Driver::move_everyone`]), so it resumes there
//!   with the directories it kept. A suspend and a revert move their session
//!   in the same act, under its lock, before they answer; a session that was
//!   suspended already is moved by the door's sweep, marked as a suspend is.
//!   A session that runs is not cut for it: its next suspend moves it. Only
//!   a session whose kept directories are those of the marked version moves;
//!   one that cannot stays, said once for that session and version. A move
//!   that fails leaves the session suspended on its version, is said, and is
//!   tried again. Candidate sessions never move.
//! - **A version no session is left on**: its template goes, once the file
//!   no longer names it and no actor is on it ([`Driver::versions_pass`]).
//! - **A retiring agent** (`retire`): no new session and no new template;
//!   every session ends, then every template goes, and the driver says once
//!   that nothing is left ([`Driver::versions_pass`]).
//!
//! A version the driver cannot use costs that version alone:
//! its template could not be read whole, it is for another atespace than the
//! team's, or Substrate holds another template under its name, which the
//! driver does not replace, because a template never changes. The driver
//! creates nothing for that version and opens no new session on it, and its
//! sessions that exist go on.
//!
//! The driver keeps nothing of its own: it asks Substrate for what exists, so
//! every operation can be run again, by this replica or by the other one
//! after a handover, and finds the work done.
//!
//! **The lease is checked immediately before each write**: the
//! creates of an open (the template, the actor, the policy), each write of a
//! repair and of bringing a policy to the file's rules, each delete, a
//! suspend, a revert and a move. An open checks it after it takes the lock,
//! and again before each write, so a lease lost while an open counts the
//! sessions or reads a template stops it before it creates anything. Reads
//! do not ask.
//!
//! **The client asks the lease too** ([`Driver::new`] makes it the client's
//! guard, [`tenir_substrate::control::Guard`]): before every attempt of a
//! write, so a write repeated on `UNAVAILABLE` is not repeated once the lease
//! has lapsed, and while the write is in flight, so a call that is still
//! waiting when this replica stops acting (a synchronous suspend can take
//! minutes) is given up then, not when it answers. A write so stopped is
//! [`Error::NotLeader`].
//!
//! What that bounds. [`Leadership`] stops acting `margin` before the lease
//! could run out, and the other replica takes it only after it has seen the
//! lease unchanged for a whole `duration`, each on its own monotonic clock.
//! A pause of the process or its container is counted by that clock. A
//! suspend of the whole node is not, and a replica that wakes from one finds
//! its wall clock ahead of its monotonic clock: by more than the margin, and
//! it treats its lease as lapsed until its next renewal answers. So no write
//! *passes its check* after the other replica may act. What is left is a
//! stall between the check and the bytes leaving, longer than the margin: a
//! thread not scheduled, or the node suspended, at that moment. The write
//! then leaves late, one for each call that was between the two, however
//! late it is. What a check cannot undo either is a write Substrate already
//! received: giving a call up resets its stream, and Substrate may still
//! carry it out, during the margin or after. So the harm is bounded by the
//! writes in flight at the moment this replica stopped acting, one for each
//! operation then under way, and for the cap by one create for each agent,
//! because a replica opens one session of an agent at a time under that
//! agent's lock. What the next leader finds: a create that landed finds
//! `ALREADY_EXISTS` at its own open, and its count lists afresh in its new
//! term; a policy write that landed late is brought back to the file's rules
//! by its passes; a suspend that went on is `SUSPENDED`, or `SUSPENDING`,
//! which it leaves for a later pass; a delete that landed is gone.
//!
//! What the door asks comes through
//! [`Driver::admit`], [`Driver::find_session`] and [`Driver::open_session`],
//! with the caller made from the door's verified claims
//! ([`crate::caller::VerifiedCaller`]). The door's server ([`crate::door`])
//! times a session's life from the requests in flight it counts: it
//! suspends an idle session and saves one that runs long with
//! [`Driver::suspend`], and ends a session on its caller's request or once
//! it has expired with [`Driver::end_session`], suspends the sessions of a
//! draining worker, and reverts with [`Driver::revert`] a crashed session
//! and one whose process answered nothing to two requests in a row
//! ([`RevertFor::DeadProcess`]). A pass ([`crate::service`]) deletes the
//! templates no session is left on and ends a retiring agent's sessions.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use prost::Message;
use tenir_record::Name;
use tenir_record::agent::template::{ActorTemplate, SESSION_DIR, TEMPLATE_HASH_DIGITS};
use tenir_record::agent::{Caller, DriverFile, SessionVersion, VersionTemplate, scenario_caller};
use tenir_record::parse::FieldError;
use tenir_substrate::ControlError;
use tenir_substrate::control::{ActorExt, Control, Durability, ate};

use crate::Error;
use crate::ask::{self, Admitted, Ask, OpenError};
use crate::config::said;
use crate::convert::{self, same_files};
use crate::events::{Events, Reason};
use crate::leader::{Leadership, Lease};
use crate::names::{Kind, Route, actor_name, agent_of, is_session_of, kind_of};

/// How many sessions a pass brings to the file's rules at once
/// ([`Driver::bring_reach`]): enough that 5,000 sessions at 10 ms a call
/// take about 3 s of a 30 s pass, few enough that Substrate sees a bounded
/// load from one team.
pub const REACH_IN_FLIGHT: usize = 16;

/// How many sessions of a retiring agent one pass ends at most, one at a
/// time under the agent's lock: a pass of a retiring agent with many
/// sessions stays short, and the next pass ends the next ones.
pub const RETIRE_ENDS_A_PASS: usize = 16;

/// How many templates of one agent one pass deletes at most.
pub const TEMPLATE_DELETES_A_PASS: usize = 4;

/// What a look at a suspended session for the version marked "move
/// everyone" came to ([`Driver::move_everyone`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Move {
    /// Pointed now at the marked version's template, from `from` (a
    /// version, or the template of one the file no longer names).
    Moved {
        actor: Box<ate::Actor>,
        from: String,
        to: Name,
    },
    /// Nothing to do: no mark, a retiring agent, a candidate session, one
    /// not suspended, or one on the marked version already.
    Stays,
    /// It keeps other directories than the marked version: it stays on its
    /// version, said once for that session and version.
    CannotMove,
}

/// What a pass did for a retiring agent ([`Driver::versions_pass`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Retiring {
    /// The sessions this pass ended.
    pub ended: Vec<String>,
    /// The sessions left after them, that the next pass ends.
    pub left: usize,
    /// Nothing is left of the agent in Agent Substrate: no session, no
    /// template.
    pub done: bool,
}

/// What a pass did about an agent's versions ([`Driver::versions_pass`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VersionsPass {
    /// The templates deleted: of versions the file no longer names that no
    /// session is on, or all of a retiring agent's once its sessions are
    /// gone.
    pub deleted: Vec<String>,
    /// What became of a retiring agent; `None` for one that is not.
    pub retiring: Option<Retiring>,
}

/// Whether something was made now or was there already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Made {
    Created,
    Existed,
}

/// Why the driver cannot use a version. Each is a verdict for that version
/// alone, which a pass writes as a `VersionUnusable` Event.
#[derive(Debug, Clone, PartialEq)]
pub enum Unusable {
    /// The driver's read of the file refused the version's template. Each
    /// error's field is a path in the file.
    InFile(Vec<FieldError>),
    /// The template is for another atespace than the team's, and the driver
    /// creates only in its own.
    OtherAtespace { atespace: String },
    /// Substrate holds a template under this name with other content. A
    /// template never changes, so the driver does not replace it.
    Differs { what: String },
    /// The driver cannot write the template as Substrate's message: a value
    /// Substrate's API cannot hold. The driver's read of the file refuses
    /// such a template already, so this is a version this driver cannot use,
    /// not a fault of the request.
    Unconvertible { why: String },
    /// Substrate refused to create the template (`InvalidArgument` or
    /// `FailedPrecondition`), with its message. The file and Substrate
    /// disagree on what a template may hold; the next pass asks again.
    Refused { message: String },
}

impl fmt::Display for Unusable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unusable::InFile(errors) => write!(f, "its template in the file: {}", said(errors)),
            Unusable::OtherAtespace { atespace } => write!(
                f,
                "its template is for atespace {atespace:?}, and the driver creates only in its team's"
            ),
            Unusable::Differs { what } => write!(
                f,
                "Agent Substrate holds another template under its name ({what}), and a template is never replaced"
            ),
            Unusable::Unconvertible { why } => {
                write!(
                    f,
                    "its template cannot be written for Agent Substrate: {why}"
                )
            }
            Unusable::Refused { message } => {
                write!(f, "Agent Substrate refused its template: {message}")
            }
        }
    }
}

/// Something about a version that the driver serves all the same. Each is a
/// verdict for that version, which a pass logs.
#[derive(Debug, Clone, PartialEq)]
pub enum Warning {
    /// The version's template and its entry in `settings.versions` disagree
    /// on the image, the kept directories, the ready path, or the CPU or
    /// memory limit: every field the two both hold. The environment is the
    /// template's alone (the entry has none), so it is not compared. The
    /// driver goes by the template, which is what Substrate runs; the
    /// renderer and the gate would have refused such a file.
    NotAsSettings { what: String },
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Warning::NotAsSettings { what } => write!(
                f,
                "its template {what}, not what settings.versions says; the driver goes by the template"
            ),
        }
    }
}

/// What became of one version's template.
#[derive(Debug, Clone, PartialEq)]
pub struct TemplateOutcome {
    pub version: Name,
    /// The template's name, when the file gives one.
    pub template: Option<String>,
    /// Made now or there already, or why the version cannot be used.
    pub made: Result<Made, Unusable>,
    /// What the driver serves the version with all the same.
    pub warnings: Vec<Warning>,
}

/// What became of a session's egress policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EgressOutcome {
    Created,
    /// It held other rules than the agent's file gives.
    Replaced,
    Unchanged,
}

/// A whole session, as [`Driver::find_session`] finds it: its actor, which
/// Substrate is not deleting, and its egress policy, equal to the agent's
/// file's rules as a set. Only a whole session may be sent a request: the
/// door must never forward to an actor without its policy, since nothing
/// shows what Substrate does with one.
#[derive(Debug, Clone, PartialEq)]
pub struct Whole {
    pub actor: ate::Actor,
    pub kind: Kind,
}

/// A session, as [`Driver::open_session`] opened it: whole, like a
/// [`Whole`] one, its actor there and its egress policy equal to the file's
/// rules, or the open failed and left nothing half made that it could undo.
#[derive(Debug, Clone, PartialEq)]
pub struct Opened {
    pub actor: ate::Actor,
    pub kind: Kind,
    /// False when the session existed.
    pub created: bool,
    pub egress: EgressOutcome,
}

/// A candidate session, with what a later pass needs to decide whether it has
/// been idle for 10 minutes. Substrate's times are the last
/// changes it made; the requests in flight are the door's, which the driver
/// does not keep in memory yet.
#[derive(Debug, Clone, PartialEq)]
pub struct CandidateSession {
    pub actor: ate::Actor,
    /// The version whose template the actor names, when the file holds it.
    pub version: Option<Name>,
    pub created: Option<SystemTime>,
    /// When Substrate last changed the actor: a create, a resume, a suspend.
    pub changed: Option<SystemTime>,
}

/// What became of one session's egress policy in a pass.
#[derive(Debug)]
pub struct Reach {
    pub actor: String,
    /// What was done, or why it could not be.
    pub outcome: Result<ReachOutcome, Error>,
}

/// What the pass did to one session's egress policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReachOutcome {
    /// As the file says, or brought to it.
    Policy(EgressOutcome),
    /// A half-made session that never ran, whose policy Substrate refused:
    /// removed, so that an open leaves a whole session or nothing.
    Removed,
    /// The session went during the pass: an open undid it, or it was
    /// deleted.
    Gone,
}

/// What a delete came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deleted {
    /// This call deleted it.
    Now,
    /// It was gone: a repeat after a lost answer finds it so, and so does a
    /// delete that finds a later session under the same name, which it
    /// leaves alone.
    AlreadyGone,
    /// Substrate took the delete and still holds the actor, `DELETING`. The
    /// agent's count is forgotten, so the next open lists; an open of the
    /// same session waits until the actor is gone ([`Error::Deleting`]). No
    /// pass looks again for a policy that Substrate may leave behind once
    /// the actor goes: an open that later uses the name replaces it.
    Deleting,
}

/// Why a session ends ([`Driver::end_session`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndFor {
    /// Its caller asked, with `DELETE …/_tenir/session`.
    Caller,
    /// It had no request for `sessions.expireAfter`, or a candidate session
    /// for [`CANDIDATE_IDLE`].
    Expired,
    /// Its agent is retiring: every session ends, running ones too.
    Retiring,
}

/// What an end came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// What the delete came to.
    Deleted(Deleted),
    /// An expiry found the session running, or between two states: kept.
    Running { state: String },
}

/// How long a candidate session may go without a request before it is
/// deleted, whatever `expireAfter` says, shorter or longer:
/// a scenario Job that died leaves nothing behind.
pub const CANDIDATE_IDLE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// What a suspend came to.
#[derive(Debug, Clone, PartialEq)]
pub enum Suspended {
    /// Suspended, or it was already.
    Done(ate::Actor),
    /// The session crashed, before the suspend or during it: Substrate's
    /// answer is a crash, not a suspend. The door's server reverts it.
    Crashed { actor: ate::Actor, message: String },
    /// The session is between two states, such as `SUSPENDING` after a
    /// suspend that failed on a worker that got `SIGTERM`: nothing was asked,
    /// and a later pass looks again.
    Later { state: String },
}

/// Why the driver suspends a session. The reason decides how
/// ([`durability_for`]), in one place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuspendFor {
    /// No request in flight for `suspendAfter`: synchronously when the
    /// agent keeps files, else asynchronously.
    Idle,
    /// The agent runs `atOnce` sessions and a request opens or resumes
    /// another: the quietest running session with no request in flight
    /// makes room, suspended as an idle one is.
    Room,
    /// The session has run longer than `saveEvery`: synchronously, at its
    /// next moment with no request in flight.
    Save,
    /// The session's worker is `DRAINING`: synchronously, kept files or
    /// not, because the worker is about to go and a snapshot still on its
    /// node would go with it.
    Draining,
    /// A scenario's `suspend` step, or the resume check: synchronously,
    /// answered once the save is in storage.
    Scenario,
}

/// The words of the agent's `Saved` Event for a synchronous suspend of
/// `actor` for `why`: its files are in storage. A scenario's suspend
/// writes its own series of that Event, at once.
pub fn saved_said(actor: &str, why: SuspendFor) -> String {
    format!("saved session {actor} to storage, synchronously ({why:?})")
}

/// Why the driver reverts a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevertFor {
    /// Substrate reports a crash: a dead sandbox, a failed resume, a lost
    /// node. Only a session Substrate reads `CRASHED` is reverted for it;
    /// one it still reads `RUNNING` (a memory kill was reported 2.9 s late on
    /// a cluster) is looked at again by a later pass.
    Crash,
    /// The session's process answered nothing to two requests in a row,
    /// while Agent Substrate went on reading the session `RUNNING`: the
    /// door's access log showed Agent Substrate's router answering both
    /// itself, `503 … connection termination` with no
    /// `x-envoy-upstream-service-time`, which is what a process that exited
    /// inside a sandbox that runs gives on a real Agent Substrate. The door
    /// decides that ([`crate::door`], "A dead process"); `since` is when
    /// this replica let in the first of the two requests, on its clock, and
    /// `settle` the agent's answer limit and the time a log line takes.
    ///
    /// The same answer is what a request gets when the driver's own
    /// suspend, revert or end cuts it, so the driver reverts nothing when
    /// one of those, or the open of a session under the same name, was
    /// under way at `since` or ended at or after it, nor when this replica
    /// had acted for less than `settle` at `since` ([`Driver::cut_since`]).
    /// It reverts only a session it reads `RUNNING`, and one with no durable
    /// save, or past the bound on reverts, it leaves as it is
    /// ([`Reverted::LeftRunning`]): Agent Substrate runs it.
    DeadProcess {
        since: tokio::time::Instant,
        settle: Duration,
    },
}

/// Why a session was reverted for a dead process, in the driver's
/// `Reverted` Event.
pub const DEAD_PROCESS_SAID: &str = "its process answered nothing to two requests in a row: Agent Substrate's router answered both itself, 503 connection termination, while Agent Substrate still read the session running";

/// How many crashes of one session the driver reverts within
/// [`CRASH_WINDOW`]: the next is left crashed. A revert
/// counts once it has succeeded.
pub const CRASHES_MOST: usize = 3;

/// How many crashes of one session a replica reverts at once while it has
/// not known the team's driver alone for [`CRASH_WINDOW`]
/// ([`crate::leader::Leadership::alone_since`]): the reverts another replica
/// made before this one took the lease are known to neither, and the
/// driver's `Reverted` Events cannot rebuild the count (they are kept for
/// each agent and reason, one series with a count and the last message, not
/// for each session, and a write that fails is not tried again). A session
/// that crashes again after these is not left crashed: it is reverted late
/// ([`Reverted::NotYet`]), once the replica has known the driver alone for
/// the window, when its own count then allows it, or sooner, once its own
/// reverts of the session have left the window. So a session that
/// crash-loops is reverted at most [`CRASHES_MOST`] times within the window
/// by a replica that led alone through it, and at most once by each replica
/// that has not: a replica that takes the lease back remembers its own
/// reverts, and a lease that lapses and comes back to the same replica with
/// no other holder seen in between starts no new memory
/// ([`crate::leader::Leadership::alone_since`]).
pub const CRASHES_MOST_NEW_LEADER: usize = 1;

/// The window [`CRASHES_MOST`] counts in.
pub const CRASH_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Whether a replica may revert one more crash of a session
/// (`Driver::crashes_spent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Spent {
    May,
    /// [`CRASHES_MOST`] reverted within [`CRASH_WINDOW`], or more.
    All(usize),
    /// [`Reverted::NotYet`].
    NotYet {
        crashes: usize,
        until: tokio::time::Instant,
    },
}

/// What a revert came to.
#[derive(Debug, Clone, PartialEq)]
pub enum Reverted {
    /// Back at its last durable snapshot, suspended.
    Done(ate::Actor),
    /// It is suspended already, so the driver reverts nothing: a fresh
    /// session, one reverted before (a retry after a lost answer), or one
    /// suspended since. Substrate would refuse such a revert, or, while the
    /// actor holds a node-local snapshot, throw that work away.
    Nothing(ate::Actor),
    /// The session is between two states (`SUSPENDING`, `RESUMING`,
    /// `REVERTING`), or Substrate does not read it crashed yet for a revert
    /// asked for a crash: no failure to count, and a later pass looks again.
    Later { state: String },
    /// Not reverted, for a dead process: the driver's own suspend, revert
    /// or end of the session, or the open of a session under its name, may
    /// have cut the requests whose 503s were taken as the proof, or this
    /// replica had acted for less than its settle time when the first was
    /// let in ([`Driver::cut_since`]). A revert would drop a save under way, or
    /// throw away a session that answers.
    Explained,
    /// Not reverted, for a dead process: Agent Substrate does not read the
    /// session `RUNNING` (`state`). A crash is the list's to find, and
    /// reverted for that; a suspended session is not reverted at all.
    NotRunning { state: String },
    /// Not reverted, for a dead process: Agent Substrate holds no durable
    /// save of the session, or this replica has reverted it as often as it
    /// may ([`CRASHES_MOST`], [`CRASHES_MOST_NEW_LEADER`]). Agent Substrate
    /// reads it running, so it is left as it is: not marked crashed, not
    /// refused, and it keeps its place. Its caller reads the router's 503,
    /// and may end it. `why` is for the log.
    LeftRunning { why: String },
    /// Not reverted: Agent Substrate holds no durable snapshot of the
    /// session (it crashed before its first save, or every save of it is
    /// still on its node), so a revert has nothing to go back to. No run on
    /// a real Agent Substrate reverted such a session (it reverted sessions
    /// saved synchronously first), and the driver asks none: the session is left crashed.
    NoSave,
    /// Not reverted: this replica reverted the session [`CRASHES_MOST`]
    /// times within [`CRASH_WINDOW`], and it is left crashed.
    GivenUp { crashes: usize },
    /// Not reverted yet: this replica reverted the session `crashes` times,
    /// [`CRASHES_MOST_NEW_LEADER`] or more and fewer than [`CRASHES_MOST`],
    /// while it has not known the team's driver alone for [`CRASH_WINDOW`].
    /// It is reverted at `until` or later, when this replica's own count
    /// then allows it: late, never left for good on this account.
    NotYet {
        crashes: usize,
        until: tokio::time::Instant,
    },
}

impl Reverted {
    /// Why a session was not reverted, for the log, when this is one of the
    /// answers for a dead process that leave it as it was.
    #[must_use]
    pub fn said(&self) -> String {
        match self {
            Self::Explained => "the driver's own suspend, revert, end or open of it, or a change of leader, may have cut the requests whose 503s were the proof".to_owned(),
            Self::NotRunning { state } => format!("Agent Substrate reads it {state}, not running"),
            Self::LeftRunning { why } => format!(
                "it is left running, as Agent Substrate runs it, and keeps its place: {why}"
            ),
            other => format!("{other:?}"),
        }
    }
}

/// How long the driver keeps when it last cut each session
/// ([`Driver::cut_since`]): longer than the door counts any request in
/// flight (its answer limit, 5 minutes at most, and the time its log line
/// takes), so that no line of a request the cut may have reached is
/// compared with a record already forgotten.
pub const CUTS_KEPT: Duration = Duration::from_secs(10 * 60);

/// What this replica did to a session that cuts the requests in flight to
/// it, or makes a new session of its name: a suspend, a revert, an end (a
/// delete), and the create of a session. Those under way, and when the last
/// of each session ended: what [`Driver::cut_since`] answers from.
#[derive(Debug, Default)]
struct Cuts {
    /// The cuts under way, by actor.
    under_way: BTreeMap<String, usize>,
    /// When the last cut of each actor ended, for [`CUTS_KEPT`].
    ended: BTreeMap<String, tokio::time::Instant>,
}

/// A cut under way: marked when this is made, and ended when it is
/// dropped, whatever became of the call, a future dropped half-way
/// included.
struct Cutting<'a> {
    cuts: &'a std::sync::Mutex<Cuts>,
    actor: String,
}

impl<'a> Cutting<'a> {
    fn start(cuts: &'a std::sync::Mutex<Cuts>, actor: &str) -> Self {
        let mut c = cuts.lock().unwrap_or_else(|e| e.into_inner());
        *c.under_way.entry(actor.to_owned()).or_default() += 1;
        Self {
            cuts,
            actor: actor.to_owned(),
        }
    }
}

impl Drop for Cutting<'_> {
    fn drop(&mut self) {
        let mut c = self.cuts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = c.under_way.get_mut(&self.actor) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                c.under_way.remove(&self.actor);
            }
        }
        let now = tokio::time::Instant::now();
        c.ended
            .retain(|_, at| now.saturating_duration_since(*at) < CUTS_KEPT);
        c.ended.insert(self.actor.clone(), now);
    }
}

/// A session's lock for a suspend or a revert ([`Driver::act_on`]): the
/// map's entry goes with the last holder.
struct Acting<'a> {
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
    acts: &'a std::sync::Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
    actor: String,
}

impl Drop for Acting<'_> {
    fn drop(&mut self) {
        drop(self.guard.take());
        let mut acts = self.acts.lock().unwrap_or_else(|e| e.into_inner());
        if acts
            .get(&self.actor)
            .is_some_and(|lock| Arc::strong_count(lock) == 1)
        {
            acts.remove(&self.actor);
        }
    }
}

/// What the driver tells the door's server ([`crate::door`]) about the
/// sessions it knows, so that the server's memory of whole sessions drops
/// what may no longer hold. Sent on [`Driver::news`]; a receiver that falls
/// behind is told so by the channel, and forgets everything it kept.
#[derive(Debug, Clone)]
pub enum SessionNews {
    /// This driver is deleting a session's actor, or trying to.
    Deleting { actor: String },
    /// A pass listed the team's actors, in `term`, after `since`: every actor
    /// Substrate held then and was not deleting. A session the server found
    /// before `since` and that the list lacks is gone.
    Listed {
        term: u64,
        since: tokio::time::Instant,
        actors: Arc<BTreeSet<String>>,
        /// The same actors, with their states and times: what the door's
        /// server times a session's life from ([`crate::door`]).
        seen: Arc<Vec<Seen>>,
    },
}

/// One actor as a pass listed it.
#[derive(Debug, Clone, PartialEq)]
pub struct Seen {
    pub actor: String,
    pub state: ate::ActorState,
    /// When Substrate last changed the actor (its `update_time`, else its
    /// `create_time`): a create, a resume, a suspend. The proto calls it the
    /// time the resource was last updated; that a suspend moves it is
    /// assumed, not seen on a cluster (the checks saw the version move at
    /// each transition, and read no time). The suite's `agent-sessions`
    /// reads it before and after an idle suspend, and fails when the suspend
    /// did not move it. Until a run has shown it, the door's expiry never
    /// counts a session quiet for longer than this replica has acted (the
    /// floor in `door::acts`).
    pub changed: Option<SystemTime>,
    /// The template the actor names; `None` when not known, as for a
    /// session the door's server suspended before a list read it.
    pub template: Option<String>,
}

impl Seen {
    pub fn of(actor: &ate::Actor) -> Self {
        let meta = actor.metadata.as_ref();
        Self {
            actor: actor.name().to_owned(),
            state: actor.state(),
            changed: meta
                .and_then(|m| m.update_time.as_ref().or(m.create_time.as_ref()))
                .and_then(time),
            template: Some(actor.template().to_owned()),
        }
    }
}

/// How many pieces of news wait for a slow receiver before it is told it
/// fell behind.
const NEWS: usize = 256;

/// A team's session driver.
pub struct Driver<L> {
    control: Control,
    atespace: String,
    leadership: Arc<Leadership<L>>,
    /// The team's scenario account.
    scenario: Option<Caller>,
    /// One lock for each agent, held while a session of it is made, repaired
    /// or undone. Only the replica that holds the lease opens sessions,
    /// so a lock in this process makes the check of
    /// `sessions.max` and `atOnce` and the create one step.
    opening: std::sync::Mutex<BTreeMap<Name, Arc<tokio::sync::Mutex<()>>>>,
    /// Each agent's sessions, serving and candidate, counted in memory, so
    /// that opening a session does not list the atespace.
    counts: std::sync::Mutex<Counts>,
    /// The suspends, reverts, ends and opens under way, and when each
    /// session's last one ended ([`Driver::cut_since`]).
    cuts: std::sync::Mutex<Cuts>,
    /// One lock for each session a suspend or a revert is acting on: a
    /// suspend and a revert of one session never run at once.
    acts: std::sync::Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// When each session's last save that this replica made began, by the
    /// wall clock: what `Tenir-Session-Restored` says after a revert.
    saves: std::sync::Mutex<BTreeMap<String, SystemTime>>,
    /// The crashes this replica reverted, by session, within
    /// [`CRASH_WINDOW`]: each once its revert succeeded.
    crashes: std::sync::Mutex<BTreeMap<String, Vec<tokio::time::Instant>>>,
    /// The sessions whose revert this replica sent, after it read them
    /// crashed (or running, for [`RevertFor::DeadProcess`]) with
    /// their lock held, and whose answer was lost (a timeout, a dropped
    /// connection), with Agent Substrate's message of the crash: the next
    /// read that finds one suspended finds that revert's end
    /// ([`Unanswered`]). The door keeps such a session crashed in its memory
    /// until a revert of it is answered ([`Driver::revert_unanswered`]).
    unanswered: std::sync::Mutex<BTreeMap<String, Unanswered>>,
    /// [`CRASH_WINDOW`], or less in a test.
    crash_window: Duration,
    /// Where the driver's Events go, when it writes them.
    events: Option<Events>,
    /// The templates Substrate refused, by name, and when to ask again.
    refused_templates: std::sync::Mutex<BTreeMap<String, RefusedTemplate>>,
    /// [`TEMPLATE_RETRY_FIRST`], or less in a test.
    template_retry: Duration,
    /// [`RETIRE_WAIT_SAID_AFTER`], or less in a test.
    retire_wait_after: Duration,
    /// The sessions that cannot move to the version marked "move
    /// everyone", by session and the marked version's template: said once,
    /// and not tried again while the mark stays.
    unmovable: std::sync::Mutex<BTreeSet<(String, String)>>,
    /// What each agent's file says, as a pass was served it last, and the
    /// term that pass read it in: a move and the open of a new session are
    /// held to it.
    files_held: std::sync::Mutex<Served>,
    /// What this replica ended and deleted of each retiring agent in the
    /// present term, and whether it said the agent retired.
    retired: std::sync::Mutex<RetiredIn>,
    /// What the door's server hears about the sessions ([`SessionNews`]).
    news: tokio::sync::broadcast::Sender<SessionNews>,
}

/// The agents' files as a pass was served them last, and when that pass
/// read them.
#[derive(Debug, Default)]
struct Served {
    /// Whether a pass serves this driver its files ([`Driver::served`]).
    /// A driver that no pass serves (the door's harness) holds a new session
    /// and a move only to the file each is handed and to what
    /// [`Driver::note_file`] kept.
    by_passes: bool,
    /// The term of the lease the read of these files began in, when this
    /// replica acted as it began; `None` when it did not act.
    read_in: Option<u64>,
    files: BTreeMap<Name, HeldFile>,
}

/// What the driver keeps of an agent's file as a pass was served it last.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HeldFile {
    /// The templates it holds; `None` when it holds a template entry the
    /// driver cannot name.
    names: Option<BTreeSet<String>>,
    /// Whether it carries the retire mark.
    retire: bool,
}

/// What this replica ended and deleted of the retiring agents, in one term
/// of the lease: a new term starts from nothing, since the other replica
/// may have acted meanwhile (ended sessions, said an agent retired, or
/// seen it come back and retire again).
#[derive(Debug, Default)]
struct RetiredIn {
    term: u64,
    agents: BTreeMap<Name, RetireCount>,
}

/// What this replica ended and deleted of a retiring agent.
#[derive(Debug, Default)]
struct RetireCount {
    sessions: usize,
    templates: usize,
    said: bool,
    /// The agent's sessions that Agent Substrate was deleting as the last
    /// pass listed them, and since when this replica's passes have seen
    /// each so: at most the agent's sessions.
    deleting: BTreeMap<String, tokio::time::Instant>,
    /// When the sessions still deleting past [`RETIRE_WAIT_SAID_AFTER`]
    /// were last said.
    waits_said: Option<tokio::time::Instant>,
}

/// How long a retiring agent's session may stay `DELETING` in Agent
/// Substrate before the driver says that its retire waits for it. Agent
/// Substrate deletes an actor within seconds, a slow worker's teardown
/// within a minute or two; a session left deleting holds `Retired` back for
/// as long, and nothing else would say why.
pub const RETIRE_WAIT_SAID_AFTER: Duration = Duration::from_secs(5 * 60);

/// How often, at most, the driver says again that a retire waits for
/// sessions kept deleting: the time between two passes.
pub const RETIRE_WAIT_SAID_EVERY: Duration = Duration::from_secs(30);

/// How many of the sessions a retire waits for are named in what the
/// driver says; the rest are counted.
const RETIRE_WAIT_NAMED: usize = 10;

/// A revert this replica sent whose answer it did not get.
#[derive(Debug, Clone)]
struct Unanswered {
    /// Why it was reverted, for the Event that says it.
    said: String,
    /// For a crash or for a dead process: the Event's series.
    dead: bool,
    /// Whether the read before it found the session crashed. Agent Substrate
    /// leaves a crashed actor crashed until a revert, so any later read
    /// that is not `CRASHED` is that revert's end: a session read running
    /// was reverted and then resumed for a request let in before the crash
    /// was known. A session read running before its revert (a dead
    /// process) proves nothing when it is read running again.
    from_crash: bool,
}

/// How long the driver waits before it asks Substrate again for a template
/// it refused: this, doubled at each refusal of the same content, up to
/// [`TEMPLATE_RETRY_LONGEST`]. A refusal is a disagreement between the file
/// and Substrate that the next pass would not settle, so the driver does not
/// send the same template every half minute; the version's verdict and its
/// `VersionUnusable` Event stand meanwhile.
pub const TEMPLATE_RETRY_FIRST: Duration = Duration::from_secs(60);

/// The longest wait between two asks for a template Substrate refused.
pub const TEMPLATE_RETRY_LONGEST: Duration = Duration::from_secs(30 * 60);

/// A template Substrate refused.
#[derive(Debug, Clone)]
struct RefusedTemplate {
    /// The content refused: another content is asked at once.
    content: Vec<u8>,
    message: String,
    wait: Duration,
    again: tokio::time::Instant,
}

/// The number of each agent's sessions, serving and candidate apart, kept in
/// memory so that an open checks `sessions.max` (serving sessions) and
/// `atOnce` (both kinds) without listing the atespace's actors.
///
/// **The list is the source of truth.** A count is taken from a list the
/// first time an agent opens a session in a term of the lease
/// ([`Leadership::term`]): at start, and after any time this replica did not
/// act, when the other replica may have opened or deleted sessions. Within a
/// term only this replica changes the agent's sessions, each change under the
/// agent's lock, and the count follows each create and delete it makes. A
/// change whose outcome is unknown (an answer lost, a delete that Substrate
/// still works on) forgets the agent's count, and the next open lists again.
///
/// Every pass sets the counts again from its own list, except an agent's
/// whose sessions this replica changed since the pass read its
/// [`CountStamp`], or is changing now: that list may hold the change or not,
/// and the count follows the change itself. A counted create or delete is
/// marked when it **starts** and again when it ends: a delete that
/// lands while a pass lists, and ends after, would otherwise be counted
/// twice, once by the list and once by its own end, and leave the count one
/// low and the cap one over.
#[derive(Debug, Default)]
struct Counts {
    /// The term of the lease the counts hold for.
    term: u64,
    /// One more for each mark, so that a pass can tell whether its list is
    /// older than a change.
    changes: u64,
    /// Sessions by agent.
    held: BTreeMap<String, Held>,
    /// The value of `changes` at each agent's last mark.
    marked: BTreeMap<String, u64>,
    /// Each agent's counted creates and deletes under way.
    pending: BTreeMap<String, usize>,
}

/// An agent's sessions that exist, of each kind: an actor being deleted is
/// counted until it is gone, on the safe side.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Held {
    serving: usize,
    candidate: usize,
}

impl Held {
    fn of_kind(&mut self, kind: Kind) -> &mut usize {
        match kind {
            Kind::Serving => &mut self.serving,
            Kind::Candidate => &mut self.candidate,
        }
    }

    /// `agent`'s sessions in `actors`.
    fn listed(agent: &Name, actors: &[ate::Actor]) -> Self {
        let mut held = Held::default();
        for actor in actors {
            if let Some(kind) = kind_of(agent, actor.name()) {
                *held.of_kind(kind) += 1;
            }
        }
        held
    }
}

/// A counted create or delete of one of an agent's sessions, under way: it
/// is marked when this is made ([`Counts::start`]) and ends when this is
/// dropped ([`Counts::end`]), with the outcome [`Counting::ends`] gave, or as
/// an outcome nobody knows. So a create or delete whose future is dropped
/// half-way (the door's check times out and drops its handler) forgets the
/// agent's count, and the next pass or open lists it again; it never leaves
/// the change under way for the life of the process, which would keep every
/// pass from correcting the count.
struct Counting<'a> {
    counts: &'a std::sync::Mutex<Counts>,
    term: u64,
    agent: String,
    kind: Kind,
    by: Option<isize>,
}

impl<'a> Counting<'a> {
    fn start(counts: &'a std::sync::Mutex<Counts>, term: u64, agent: &str, kind: Kind) -> Self {
        counts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .start(agent);
        Self {
            counts,
            term,
            agent: agent.to_owned(),
            kind,
            by: None,
        }
    }

    /// The change ends: one session of its kind more (`Some(1)`), fewer
    /// (`Some(-1)`), or nobody knows (`None`).
    fn ends(mut self, by: Option<isize>) {
        self.by = by;
    }
}

impl Drop for Counting<'_> {
    fn drop(&mut self) {
        self.counts.lock().unwrap_or_else(|e| e.into_inner()).end(
            self.term,
            &self.agent,
            self.kind,
            self.by,
        );
    }
}

/// What a pass read of the counts before it listed the actors: its list
/// corrects the counts only if nothing changed meanwhile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CountStamp {
    term: u64,
    changes: u64,
    /// When it was read: the list that follows is newer.
    at: tokio::time::Instant,
}

impl CountStamp {
    /// When it was read: a list that follows it is newer.
    pub fn at(&self) -> tokio::time::Instant {
        self.at
    }
}

impl Counts {
    /// The counts of `term`: those of an older term are dropped.
    fn of(&mut self, term: u64) -> &mut Self {
        if self.term != term {
            self.term = term;
            self.held.clear();
            self.changes += 1;
        }
        self
    }

    /// Marks a change of `agent`'s sessions: a list read before it is not
    /// used for `agent`.
    fn mark(&mut self, agent: &str) {
        self.changes += 1;
        self.marked.insert(agent.to_owned(), self.changes);
    }

    /// A counted create or delete of one of `agent`'s sessions starts.
    fn start(&mut self, agent: &str) {
        *self.pending.entry(agent.to_owned()).or_default() += 1;
        self.mark(agent);
    }

    /// A counted change of `agent`'s sessions of `kind`, started in `term`,
    /// ends: one session more (`Some(1)`) or fewer (`Some(-1)`) when its
    /// count is known, or an outcome nobody knows (`None`), which forgets the
    /// agent's counts, so that the next open lists. A change of an older term
    /// moves no count: the counts of a new term come from a list.
    fn end(&mut self, term: u64, agent: &str, kind: Kind, by: Option<isize>) {
        if let Some(n) = self.pending.get_mut(agent) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                self.pending.remove(agent);
            }
        }
        if self.term == term {
            match by {
                Some(by) => {
                    if let Some(held) = self.held.get_mut(agent) {
                        let n = held.of_kind(kind);
                        *n = n.saturating_add_signed(by);
                    }
                }
                None => {
                    self.held.remove(agent);
                }
            }
        }
        self.mark(agent);
    }

    /// Whether a list read after `changes` still tells `agent`'s count: no
    /// change of its sessions was marked since, and none is under way.
    fn listed_holds(&self, agent: &str, changes: u64) -> bool {
        !self.pending.contains_key(agent) && self.marked.get(agent).is_none_or(|m| *m <= changes)
    }
}

impl HeldFile {
    fn of(agent: &DriverFile) -> Self {
        Self {
            names: (agent.stray.is_empty() && agent.versions.iter().all(|v| v.name.is_some()))
                .then(|| {
                    agent
                        .versions
                        .iter()
                        .filter_map(|v| v.name.clone())
                        .collect()
                }),
            retire: agent.retire,
        }
    }
}

impl<L: Lease> Driver<L> {
    /// The driver of `team`, whose atespace is named for it. Its client's
    /// writes ask `leadership` first, before each repeat too, and are given
    /// up in flight when this replica stops acting.
    pub fn new(control: Control, team: &Name, leadership: Arc<Leadership<L>>) -> Self {
        Self {
            control: control.guarded(leadership.clone()),
            atespace: team.as_str().to_owned(),
            leadership,
            scenario: scenario_caller(team),
            opening: std::sync::Mutex::new(BTreeMap::new()),
            counts: std::sync::Mutex::new(Counts::default()),
            cuts: std::sync::Mutex::new(Cuts::default()),
            acts: std::sync::Mutex::new(BTreeMap::new()),
            saves: std::sync::Mutex::new(BTreeMap::new()),
            crashes: std::sync::Mutex::new(BTreeMap::new()),
            unanswered: std::sync::Mutex::new(BTreeMap::new()),
            crash_window: CRASH_WINDOW,
            events: None,
            refused_templates: std::sync::Mutex::new(BTreeMap::new()),
            template_retry: TEMPLATE_RETRY_FIRST,
            retire_wait_after: RETIRE_WAIT_SAID_AFTER,
            unmovable: std::sync::Mutex::new(BTreeSet::new()),
            files_held: std::sync::Mutex::new(Served::default()),
            retired: std::sync::Mutex::new(RetiredIn::default()),
            news: tokio::sync::broadcast::channel(NEWS).0,
        }
    }

    /// What the driver will tell the door's server about its sessions from
    /// now on: each delete it starts, and each list of a pass.
    pub fn news(&self) -> tokio::sync::broadcast::Receiver<SessionNews> {
        self.news.subscribe()
    }

    /// Another first wait than [`TEMPLATE_RETRY_FIRST`], for the tests that
    /// run in real time.
    #[cfg(test)]
    pub(crate) fn set_template_retry(&mut self, first: Duration) {
        self.template_retry = first;
    }

    fn refused_templates(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, RefusedTemplate>> {
        self.refused_templates
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// The same driver, writing its Events to `events`.
    #[must_use]
    pub fn with_events(mut self, events: Events) -> Self {
        self.events = Some(events);
        self
    }

    /// Where the driver's Events go, when it writes them.
    pub fn events(&self) -> Option<&Events> {
        self.events.as_ref()
    }

    /// Records an Event about `agent`, on its ConfigMap.
    fn note(&self, agent: &str, reason: Reason, message: String) {
        self.note_of(agent, reason, "", message);
    }

    /// [`Driver::note`], in the series of `subject`.
    fn note_of(&self, agent: &str, reason: Reason, subject: &str, message: String) {
        if let Some(events) = &self.events {
            events.record_of(events.agent(agent), reason, subject, message);
        }
    }

    /// Another window than [`CRASH_WINDOW`], for the tests that run in
    /// real time.
    #[cfg(test)]
    pub(crate) fn set_crash_window(&mut self, window: Duration) {
        self.crash_window = window;
    }

    /// Whether the driver itself may have cut a request to `actor` that
    /// this replica let in at `since`, on its clock, or made the session it
    /// reached gone: a suspend, a revert or an end of the session (each cuts
    /// the requests in flight, with the router's
    /// `503 … connection termination`), or the open of a session under the
    /// same name (a request let in before it reached the session before),
    /// is under way now, or ended at or after `since`. True as well when
    /// this replica does not act, or had acted in its present term for less
    /// than `settle` at `since`: what the other replica did before this one
    /// took the lease (a suspend, a revert, an end, or a late call of it)
    /// may have cut a request let in then, which this one cannot know.
    /// `settle` is the agent's answer limit and the time a log line takes,
    /// as for the door's other rules after a change of leader.
    ///
    /// The door lets no request in while a suspend, a revert or an end of
    /// its session is under way, so a request let in after the last one
    /// ended cannot have been cut by it. The records are kept for
    /// [`CUTS_KEPT`].
    pub fn cut_since(&self, actor: &str, since: tokio::time::Instant, settle: Duration) -> bool {
        let Some(term) = self.leadership.term_since() else {
            return true;
        };
        if since < term + settle {
            return true;
        }
        let c = self.cuts.lock().unwrap_or_else(|e| e.into_inner());
        c.under_way.contains_key(actor) || c.ended.get(actor).is_some_and(|ended| *ended >= since)
    }

    /// The lock of the session `actor`'s suspends and reverts.
    async fn act_on(&self, actor: &str) -> Acting<'_> {
        let lock = self
            .acts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(actor.to_owned())
            .or_default()
            .clone();
        Acting {
            guard: Some(lock.lock_owned().await),
            acts: &self.acts,
            actor: actor.to_owned(),
        }
    }

    /// When the last save of `actor` that this replica made began, by the
    /// wall clock: no later than the snapshot a revert goes back to, since
    /// that is the last durable one. `None` when this replica made none,
    /// as after a change of leader.
    pub fn last_save(&self, actor: &str) -> Option<SystemTime> {
        self.saves
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(actor)
            .copied()
    }

    /// Whether this replica may revert one more crash of `actor` at `now`,
    /// by the crashes of it that it reverted within [`CRASH_WINDOW`] before
    /// `now`: up to [`CRASHES_MOST`] once it has known the team's driver
    /// alone for the window, and up to [`CRASHES_MOST_NEW_LEADER`] before,
    /// after which the next is reverted late ([`Spent::NotYet`]).
    fn crashes_spent(&self, actor: &str, now: tokio::time::Instant) -> Spent {
        let window = self.crash_window;
        let mut crashes = self.crashes.lock().unwrap_or_else(|e| e.into_inner());
        crashes.retain(|_, at| {
            at.retain(|t| now.saturating_duration_since(*t) < window);
            !at.is_empty()
        });
        let own = crashes.get(actor).map_or(&[][..], Vec::as_slice);
        let reverted = own.len();
        if reverted >= CRASHES_MOST {
            return Spent::All(reverted);
        }
        let alone_since = self.leadership.alone_since();
        let known = alone_since.is_some_and(|since| now.saturating_duration_since(since) >= window);
        if !known && reverted >= CRASHES_MOST_NEW_LEADER {
            // The sooner of two moments: the replica has led alone for the
            // window, or enough of its own reverts of the session have left
            // the window for one more (its oldest, with one). A replica
            // that reverted before it lost the lease and took it back may
            // revert again well before it has led alone for the window.
            let own_free = own[reverted - CRASHES_MOST_NEW_LEADER] + window;
            let until = alone_since.map_or(own_free, |since| own_free.min(since + window));
            return Spent::NotYet {
                crashes: reverted,
                until,
            };
        }
        Spent::May
    }

    /// Counts a revert of `actor`'s crash that succeeded at `now`.
    fn count_revert(&self, actor: &str, now: tokio::time::Instant) {
        self.crashes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(actor.to_owned())
            .or_default()
            .push(now);
    }

    /// Forgets what this replica keeps of `actor`, which is gone or going:
    /// a session opened again under the same name is a new one, with no
    /// crash and no save of the old one's.
    fn forget(&self, actor: &str) {
        self.saves
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(actor);
        self.crashes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(actor);
        self.unanswered().remove(actor);
        self.unmovable().retain(|(a, _)| a != actor);
    }

    fn unmovable(&self) -> std::sync::MutexGuard<'_, BTreeSet<(String, String)>> {
        self.unmovable.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn unanswered(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Unanswered>> {
        self.unanswered.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether this replica holds a revert of `actor` whose answer it did
    /// not get: the session was reverted, or may have been, and that is
    /// neither counted nor said yet. The door keeps it crashed in its memory
    /// meanwhile, whatever a list reads, so that a later revert asks again
    /// and finds that revert's end.
    pub fn revert_unanswered(&self, actor: &str) -> bool {
        self.unanswered().contains_key(actor)
    }

    /// How many reverts of `actor` this replica counts within
    /// [`CRASH_WINDOW`].
    #[cfg(test)]
    pub(crate) fn reverts_counted(&self, actor: &str) -> usize {
        self.crashes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(actor)
            .map_or(0, Vec::len)
    }

    /// Counts a revert of `actor` that Agent Substrate made, and says it in
    /// an Event: `dead` is whether it was for a dead process (else for a
    /// crash), `said` why it was reverted.
    fn reverted(&self, agent: &DriverFile, actor: &str, dead: bool, said: &str) {
        self.count_revert(actor, tokio::time::Instant::now());
        // One series for each session and cause: two sessions' reverts, or
        // one session's for two causes, do not hide each other.
        let cause = if dead { "a dead process" } else { "a crash" };
        if let Some(events) = &self.events {
            events.record_of(
                events.agent(agent.agent.as_str()),
                Reason::Reverted,
                &format!("{actor} for {cause}"),
                format!("reverted session {actor} to its last durable save: {said}"),
            );
        }
    }

    fn counts(&self) -> std::sync::MutexGuard<'_, Counts> {
        self.counts.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What a pass reads before it lists the team's actors, to hand to
    /// [`Driver::recount`] with that list.
    pub fn count_stamp(&self) -> CountStamp {
        let term = self.leadership.term();
        let mut counts = self.counts();
        let counts = counts.of(term);
        CountStamp {
            term,
            changes: counts.changes,
            at: tokio::time::Instant::now(),
        }
    }

    /// Sets every agent's counts of sessions from `actors`, the
    /// team's, as a pass listed them after it read `stamp`. The list is not
    /// used for an agent whose sessions this replica changed since `stamp`,
    /// or is changing now: the count it has follows that change. A list of
    /// another term is not used at all.
    pub fn recount(&self, stamp: CountStamp, actors: &[ate::Actor]) {
        let live = || {
            actors
                .iter()
                .filter(|a| a.state() != ate::ActorState::Deleting)
        };
        let listed = live().map(|a| a.name().to_owned()).collect();
        let seen = live().map(Seen::of).collect();
        // Nobody listening is no fault.
        let _ = self.news.send(SessionNews::Listed {
            term: stamp.term,
            since: stamp.at,
            actors: Arc::new(listed),
            seen: Arc::new(seen),
        });
        let mut counts = self.counts();
        if counts.term != stamp.term {
            return;
        }
        let mut listed: BTreeMap<String, Held> = BTreeMap::new();
        for actor in actors {
            if let Some((agent, kind)) = agent_of(actor.name()) {
                *listed.entry(agent.to_owned()).or_default().of_kind(kind) += 1;
            }
        }
        let agents: BTreeSet<String> = counts.held.keys().chain(listed.keys()).cloned().collect();
        for agent in agents {
            if counts.listed_holds(&agent, stamp.changes) {
                let held = listed.get(&agent).copied().unwrap_or_default();
                counts.held.insert(agent, held);
            }
        }
    }

    /// `agent`'s sessions of each kind: from memory within a term, else from
    /// a list of the atespace's actors, which then becomes the count. With
    /// the agent's lock held.
    async fn held(&self, agent: &Name) -> Result<Held, Error> {
        let term = self.leadership.term();
        if let Some(held) = self.counts().of(term).held.get(agent.as_str()) {
            return Ok(*held);
        }
        let stamp = self.counts().of(term).changes;
        let n = Held::listed(agent, &self.control.list_actors(&self.atespace).await?);
        let mut counts = self.counts();
        let counts = counts.of(term);
        // Nothing changed this agent's sessions while it listed, unless a
        // change marked one: it holds the lock, and a change of term clears
        // the counts.
        if counts.term == term && counts.listed_holds(agent.as_str(), stamp) {
            counts.held.insert(agent.as_str().to_owned(), n);
        }
        Ok(n)
    }

    /// The lock of `agent`'s sessions.
    async fn lock(&self, agent: &Name) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self
            .opening
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(agent.clone())
            .or_default()
            .clone();
        lock.lock_owned().await
    }

    /// Holds `agent`'s lock, as an open or a delete does, for a test.
    #[cfg(test)]
    pub(crate) async fn hold_lock(&self, agent: &Name) -> tokio::sync::OwnedMutexGuard<()> {
        self.lock(agent).await
    }

    /// Forgets `agent`'s lock when nobody holds it or waits for it: for an
    /// agent that went, so that the locks are those of agents that exist.
    pub fn forget_lock(&self, agent: &Name) {
        let mut opening = self.opening.lock().unwrap_or_else(|e| e.into_inner());
        if opening
            .get(agent)
            .is_some_and(|lock| Arc::strong_count(lock) == 1)
        {
            opening.remove(agent);
        }
    }

    /// Whether the driver keeps a lock for `agent`, for a test.
    #[cfg(test)]
    pub(crate) fn has_lock(&self, agent: &Name) -> bool {
        self.opening
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(agent)
    }

    /// How many hold or wait for `agent`'s lock now, for a test.
    #[cfg(test)]
    pub(crate) fn lock_users(&self, agent: &Name) -> usize {
        self.opening
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent)
            .map_or(0, |lock| Arc::strong_count(lock) - 1)
    }

    pub fn atespace(&self) -> &str {
        &self.atespace
    }

    /// The team's scenario account, the one caller of the candidate route
    /// and of a candidate session's suspend. `None` for a team whose runs
    /// namespace would not be a name.
    pub fn scenario(&self) -> Option<&Caller> {
        self.scenario.as_ref()
    }

    pub fn leadership(&self) -> &Arc<Leadership<L>> {
        &self.leadership
    }

    /// Makes sure Substrate holds the template of every version that the
    /// file gives as usable, creating the ones it lacks, and says for each
    /// version what became of it. A version that cannot be used is a verdict
    /// in the list, not an error: the others are served. A retiring agent
    /// gets no template.
    pub async fn ensure_templates(
        &self,
        agent: &DriverFile,
    ) -> Result<Vec<TemplateOutcome>, Error> {
        self.ensure_templates_in(agent, self.leadership.term())
            .await
    }

    /// [`Driver::ensure_templates`] from a file read in `term`: no template
    /// is written once the term is another, since the other replica may
    /// have acted on a newer file in between.
    pub async fn ensure_templates_in(
        &self,
        agent: &DriverFile,
        term: u64,
    ) -> Result<Vec<TemplateOutcome>, Error> {
        self.require_in(term)?;
        self.note_file(agent);
        let mut done = Vec::new();
        if agent.retire {
            return Ok(done);
        }
        for v in &agent.versions {
            let (made, warnings) = match &v.template {
                Err(errors) => (Err(Unusable::InFile(errors.clone())), Vec::new()),
                Ok(t) => {
                    let made = self.ensure_template(t, None, term).await?;
                    let settings = agent.settings.versions.iter().find(|s| s.name == v.version);
                    (
                        made,
                        settings.map(|s| not_as_settings(s, t)).unwrap_or_default(),
                    )
                }
            };
            done.push(TemplateOutcome {
                version: v.version.clone(),
                template: v.name.clone(),
                made,
                warnings,
            });
        }
        Ok(done)
    }

    /// Makes sure Substrate holds `t` under its name, creating it when it
    /// lacks it, unless the agent is `retiring`: a retiring agent gets no
    /// new template, and its lack is [`Error::Retiring`]. A template
    /// Substrate refuses is a verdict for its version; a transport fault, a
    /// lost lease or a right the driver lacks is an error of the whole call.
    ///
    /// A template Substrate refused is not sent again with the same content
    /// before its wait has passed ([`TEMPLATE_RETRY_FIRST`]): until then the
    /// same verdict is given with no create.
    ///
    /// The create is sent only in `term`, the term in which the caller read
    /// or checked the file `t` comes from ([`Driver::require_in`]).
    async fn ensure_template(
        &self,
        t: &VersionTemplate,
        retiring: Option<&Name>,
        term: u64,
    ) -> Result<Result<Made, Unusable>, Error> {
        let atespace = &t.template.metadata.atespace;
        if *atespace != self.atespace {
            return Ok(Err(Unusable::OtherAtespace {
                atespace: atespace.clone(),
            }));
        }
        let want = match convert::template(&t.template) {
            Ok(want) => want,
            Err(why) => return Ok(Err(Unusable::Unconvertible { why })),
        };
        let same = |held: &ate::ActorTemplate| match convert::differs(&want, held) {
            None => Ok(Made::Existed),
            Some(what) => Err(Unusable::Differs { what }),
        };
        match self.control.get_template(&self.atespace, &t.name).await {
            Ok(held) => return Ok(same(&held)),
            Err(ControlError::NotFound(_)) => {
                if let Some(agent) = retiring {
                    return Err(Error::Retiring {
                        agent: agent.as_str().to_owned(),
                    });
                }
            }
            Err(e) => return Err(e.into()),
        }
        let content = want.encode_to_vec();
        let now = tokio::time::Instant::now();
        if let Some(r) = self.refused_templates().get(&t.name)
            && r.content == content
            && now < r.again
        {
            return Ok(Err(Unusable::Refused {
                message: r.message.clone(),
            }));
        }
        self.require_in(term)?;
        let created = self.control.create_template(&want).await;
        match &created {
            Err(ControlError::Invalid(message) | ControlError::FailedPrecondition(message)) => {
                let mut refused = self.refused_templates();
                let wait = match refused.get(&t.name) {
                    Some(r) if r.content == content => (r.wait * 2).min(TEMPLATE_RETRY_LONGEST),
                    _ => self.template_retry,
                };
                refused.insert(
                    t.name.clone(),
                    RefusedTemplate {
                        content,
                        message: message.clone(),
                        wait,
                        again: now + wait,
                    },
                );
            }
            Err(_) => {}
            Ok(_) => {
                self.refused_templates().remove(&t.name);
            }
        }
        match created {
            Ok(_) => Ok(Ok(Made::Created)),
            // Another request made it first.
            Err(ControlError::AlreadyExists(_)) => {
                let held = self.control.get_template(&self.atespace, &t.name).await?;
                Ok(same(&held))
            }
            Err(ControlError::Invalid(message) | ControlError::FailedPrecondition(message)) => {
                Ok(Err(Unusable::Refused { message }))
            }
            Err(e) => Err(e.into()),
        }
    }

    /// The usable template of `version`, from the file alone, with no call.
    fn usable<'a>(
        &self,
        agent: &'a DriverFile,
        version: &Name,
    ) -> Result<&'a VersionTemplate, Error> {
        let v = agent
            .versions
            .iter()
            .find(|v| &v.version == version)
            .ok_or_else(|| Error::UnknownVersion {
                agent: agent.agent.as_str().to_owned(),
                version: version.as_str().to_owned(),
            })?;
        v.template
            .as_ref()
            .map_err(|errors| Error::VersionUnusable {
                agent: agent.agent.as_str().to_owned(),
                version: version.as_str().to_owned(),
                why: Unusable::InFile(errors.clone()),
            })
    }

    /// The template of `version`, held by Substrate as the file has it. A
    /// retiring agent gets no new template: its version is ready only when
    /// Substrate holds the template already.
    async fn ready<'a>(
        &self,
        agent: &'a DriverFile,
        version: &Name,
        term: u64,
    ) -> Result<&'a VersionTemplate, Error> {
        let t = self.usable(agent, version)?;
        self.ensure_template(t, agent.retire.then_some(&agent.agent), term)
            .await?
            .map_err(|why| Error::VersionUnusable {
                agent: agent.agent.as_str().to_owned(),
                version: version.as_str().to_owned(),
                why,
            })?;
        Ok(t)
    }

    /// The actors that are sessions of `agent`, serving and candidate. A
    /// read: it needs no lease.
    pub async fn sessions(&self, agent: &Name) -> Result<Vec<ate::Actor>, Error> {
        Ok(self
            .control
            .list_actors(&self.atespace)
            .await?
            .into_iter()
            .filter(|a| is_session_of(agent, a.name()))
            .collect())
    }

    /// Every actor of the team's atespace, for a pass. A read.
    pub async fn actors(&self) -> Result<Vec<ate::Actor>, Error> {
        Ok(self.control.list_actors(&self.atespace).await?)
    }

    /// Admits a request, from the file alone and with no call: the rules of
    /// [`crate::ask`], and the actor that serves it.
    pub fn admit(&self, agent: &DriverFile, ask: &Ask<'_>) -> Result<Admitted, OpenError> {
        let (subject, version) = ask::rules(agent, self.scenario.as_ref(), ask)?;
        let actor = actor_name(&agent.agent, &subject, ask.route)?;
        let kind = match ask.route {
            Route::Serving => Kind::Serving,
            Route::Candidate(_) => Kind::Candidate,
        };
        Ok(Admitted {
            actor,
            kind,
            version,
        })
    }

    /// The session a request is for, when Substrate holds it whole: its
    /// actor, not being deleted, and its egress policy equal to the agent's
    /// file's rules as a set. A session that is not whole (no policy yet, a
    /// policy of other rules, an actor being deleted) is "not there yet",
    /// `None`, like a session that does not exist: only
    /// [`Driver::open_session`], which makes it whole or fails, may come
    /// before the first request the door forwards to it.
    ///
    /// A read: it needs no lease, and makes no actor; a refusal writes its
    /// Event. Its cost is bounded: at most two calls, `GetActor` and, when
    /// the actor is there, `GetActorEgressPolicy`.
    ///
    /// A session whose actor is not there at all, of an agent this replica
    /// knows to be full, is refused here, with the answer of the bound that
    /// refuses it and its Event, before any lock (`full_from_memory`):
    /// so a caller that sends new names to a full agent costs one
    /// `GetActor` each, and queues nothing on the agent's lock.
    pub async fn find_session(
        &self,
        agent: &DriverFile,
        ask: &Ask<'_>,
    ) -> Result<Option<Whole>, OpenError> {
        let admitted = self.admit(agent, ask)?;
        let actor = match self
            .control
            .get_actor(&self.atespace, &admitted.actor)
            .await
        {
            Ok(actor) if actor.state() == ate::ActorState::Deleting => return Ok(None),
            Ok(actor) => actor,
            Err(ControlError::NotFound(_)) => {
                return match self.full_from_memory(agent, &admitted) {
                    Ok(()) => Ok(None),
                    Err(e) => {
                        self.note_refusal(&e);
                        Err(e)
                    }
                };
            }
            Err(e) => return Err(Error::from(e).into()),
        };
        let rules = convert::egress_rules(&agent.egress);
        match self
            .control
            .get_egress_policy(&self.atespace, &admitted.actor)
            .await
        {
            Ok(policy) if same_rules(&policy.rules, &rules) => Ok(Some(Whole {
                actor,
                kind: admitted.kind,
            })),
            Ok(_) | Err(ControlError::NotFound(_)) => Ok(None),
            Err(e) => Err(Error::from(e).into()),
        }
    }

    /// Opens the session a request is for, and returns it whole: its actor,
    /// which starts suspended, and its egress policy equal to the file's
    /// rules, or nothing. It is the only call that may come before the
    /// first request the door forwards to a session. A session that exists is found;
    /// its egress policy is brought to the file's rules, or made if it is not
    /// there, as after a driver that died between the two calls. The door
    /// calls it once for each session it has not seen, so the reads it makes
    /// are not on the path of every request.
    ///
    /// A new session is refused when the agent is retiring, when the version
    /// it would get cannot be used, and when the agent has `sessions.max`
    /// sessions of its kind (serving sessions on the serving
    /// route, candidate ones on the candidate route). A new
    /// session starts suspended, so it takes no place of `atOnce` here: the
    /// door's server gives it one when a request would resume it. The counts
    /// are of what Substrate holds, and they and the create are one step:
    /// the agent's lock is held from the count until the session is whole or
    /// undone, so two opens that race for the last place make one session. A
    /// full agent whose count this replica knows refuses before that lock,
    /// once the actor is found not to be there; a count it does not
    /// know is read under the lock as before.
    ///
    /// A session refused for `sessions.max` is written as a
    /// `SessionRefused` Event on the agent's ConfigMap.
    pub async fn open_session(
        &self,
        agent: &DriverFile,
        ask: &Ask<'_>,
    ) -> Result<Opened, OpenError> {
        let opened = self.open(agent, ask).await;
        if let Err(e) = &opened {
            self.note_refusal(e);
        }
        opened
    }

    /// Writes the `SessionRefused` Event of a session refused for
    /// `sessions.max` or `atOnce`; any other failure writes none.
    pub(crate) fn note_refusal(&self, e: &OpenError) {
        match e {
            OpenError::Full { agent: name, max } => self.note(
                name,
                Reason::SessionRefused,
                format!(
                    "a new session of {name} was refused: it has {max} sessions of that kind, its sessions.max"
                ),
            ),
            OpenError::AtOnce {
                agent: name,
                at_once,
            } => self.note(
                name,
                Reason::SessionRefused,
                format!(
                    "a session of {name} was refused a place to run: {at_once} of its sessions run, serving and candidate, its atOnce, and none of them could be suspended to make room (each had a request in flight or was being suspended, or the driver's term was younger than the agent's answer limit)"
                ),
            ),
            _ => {}
        }
    }

    /// Refuses a new session of `agent` from memory alone, with no call and
    /// no lock, when this replica acts and knows the agent's count in the
    /// present term, no change of its sessions is under way, and the count
    /// is already at `sessions.max`: with the answer
    /// [`Driver::create`] gives under the lock. Anything it does not
    /// know goes on to the lock as before: a new term, a count forgotten
    /// after an outcome nobody knows, a create or delete under way, a
    /// retiring agent, whose answer is that it retires. It only refuses
    /// early: the check under the lock is what holds the bound.
    fn full_from_memory(&self, agent: &DriverFile, admitted: &Admitted) -> Result<(), OpenError> {
        if agent.retire || !self.leadership.acting() {
            return Ok(());
        }
        let term = self.leadership.term();
        let held = {
            let counts = self.counts();
            let name = agent.agent.as_str();
            if counts.term != term || counts.pending.contains_key(name) {
                return Ok(());
            }
            match counts.held.get(name) {
                Some(held) => *held,
                None => return Ok(()),
            }
        };
        bounds(agent, admitted.kind, held)
    }

    /// [`Driver::open_session`]'s work.
    async fn open(&self, agent: &DriverFile, ask: &Ask<'_>) -> Result<Opened, OpenError> {
        self.leadership.require()?;
        let admitted = self.admit(agent, ask)?;
        let rules = convert::egress_rules(&agent.egress);
        // A session that is there and whole needs no lock.
        let found = match self
            .control
            .get_actor(&self.atespace, &admitted.actor)
            .await
        {
            Ok(actor) => Some(not_deleting(actor)?),
            Err(ControlError::NotFound(_)) => None,
            Err(e) => return Err(Error::from(e).into()),
        };
        if let Some(actor) = &found
            && let Some(egress) = self.bring_policy(&admitted.actor, &rules).await?
        {
            return Ok(Opened {
                actor: actor.clone(),
                kind: admitted.kind,
                created: false,
                egress,
            });
        }
        // No such actor: a full agent refuses before its lock.
        if found.is_none() {
            self.full_from_memory(agent, &admitted)?;
        }

        let _held = self.lock(&agent.agent).await;
        // The lease may have gone while this waited.
        self.leadership.require()?;
        let (actor, created) = match self
            .control
            .get_actor(&self.atespace, &admitted.actor)
            .await
        {
            Ok(actor) => (not_deleting(actor)?, false),
            Err(ControlError::NotFound(_)) => self.create(agent, &admitted).await?,
            Err(e) => return Err(Error::from(e).into()),
        };
        let egress = self.complete(&actor, &rules).await?;
        Ok(Opened {
            actor,
            kind: admitted.kind,
            created,
            egress,
        })
    }

    /// Creates the actor of a new session, with the agent's lock held.
    async fn create(
        &self,
        agent: &DriverFile,
        admitted: &Admitted,
    ) -> Result<(ate::Actor, bool), OpenError> {
        if agent.retire {
            return Err(OpenError::Retiring {
                agent: agent.agent.as_str().to_owned(),
            });
        }
        // The request's file may be older than the one the driver was
        // served last, or than the present term.
        self.may_make(&agent.agent)?;
        self.file_still_holds(agent, &admitted.version)?;
        let term = self.leadership.term();
        let held = self.held(&agent.agent).await?;
        bounds(agent, admitted.kind, held)?;
        let template = self.ready(agent, &admitted.version, term).await?;
        self.leadership.require()?;
        // Once more, after the calls above: the term or the file served may
        // have changed.
        self.may_make(&agent.agent)?;
        self.file_still_holds(agent, &admitted.version)?;
        let counting = Counting::start(&self.counts, term, agent.agent.as_str(), admitted.kind);
        // A request let in before this create reached another session of
        // the same name: its 503 is no proof against this one.
        let cutting = Cutting::start(&self.cuts, &admitted.actor);
        let made = self
            .control
            .create_actor(&self.atespace, &admitted.actor, &template.name)
            .await;
        drop(cutting);
        // The actor was not there when this looked, under the lock: a create
        // that answers, or a repeat that finds it, made one session more. An
        // answer that says neither leaves the count unknown.
        counting.ends(match &made {
            Ok(_) | Err(ControlError::AlreadyExists(_)) => Some(1),
            Err(_) => None,
        });
        match made {
            Ok(actor) => Ok((actor, true)),
            // A repeat of a create whose answer was lost, or the other
            // replica's before a handover.
            Err(ControlError::AlreadyExists(_)) => Ok((
                self.control
                    .get_actor(&self.atespace, &admitted.actor)
                    .await
                    .map_err(Error::from)?,
                false,
            )),
            Err(e) => Err(Error::from(e).into()),
        }
    }

    /// The policy of `actor` brought to `rules`, when it exists: `None` when
    /// it does not, which only the agent's lock may repair.
    async fn bring_policy(
        &self,
        actor: &str,
        rules: &[ate::EgressRule],
    ) -> Result<Option<EgressOutcome>, Error> {
        match self.control.get_egress_policy(&self.atespace, actor).await {
            Ok(policy) if same_rules(&policy.rules, rules) => Ok(Some(EgressOutcome::Unchanged)),
            Ok(_) => {
                self.leadership.require()?;
                self.control
                    .replace_egress_policy(&self.atespace, actor, rules)
                    .await?;
                Ok(Some(EgressOutcome::Replaced))
            }
            Err(ControlError::NotFound(_)) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Makes a session whole, with the agent's lock held: its policy brought
    /// to `rules`, or made. When the policy cannot be made and the session
    /// never ran, the actor is deleted and the error returned: an open leaves
    /// a whole session or nothing. A session that ran keeps its actor, and
    /// the error is returned; the next pass tries again.
    async fn complete(
        &self,
        actor: &ate::Actor,
        rules: &[ate::EgressRule],
    ) -> Result<EgressOutcome, Error> {
        let name = actor.name();
        if let Some(egress) = self.bring_policy(name, rules).await? {
            return Ok(egress);
        }
        self.leadership.require()?;
        let made = match self
            .control
            .create_egress_policy(&self.atespace, name, rules)
            .await
        {
            Ok(_) => return Ok(EgressOutcome::Created),
            Err(ControlError::AlreadyExists(_)) => match self.leadership.require() {
                Ok(()) => {
                    self.control
                        .replace_egress_policy(&self.atespace, name, rules)
                        .await
                }
                Err(e) => return Err(e),
            },
            Err(e) => Err(e),
        };
        match made {
            Ok(_) => Ok(EgressOutcome::Replaced),
            Err(e) => {
                if never_ran(actor) {
                    // If this fails too, the actor stays half made, and the
                    // next open of the session or the next pass comes here
                    // again.
                    let _ = self.delete_session(actor).await;
                }
                Err(e.into())
            }
        }
    }

    /// Brings every session's egress policy of `agent` to the file's rules,
    /// compared as a set, so that a changed reach, a narrowed
    /// one included, holds for every session, running or suspended, within
    /// one pass. `actors` is the team's, as one pass lists them. A session
    /// whose policy is missing is repaired, or removed when it never ran and
    /// Substrate refuses the policy. One session's failure does not stop
    /// the others. The sessions are reported in the order of `actors`.
    ///
    /// At most [`REACH_IN_FLIGHT`] sessions are worked on at once, so that a
    /// pass holds at a few thousand sessions. Each checks the lease before
    /// each write. When the lease is lost, the pass starts no further
    /// session: those it did not reach are left out of the report, and the
    /// ones in flight report the lost lease.
    ///
    /// The cost, for `N` sessions: one `GetActorEgressPolicy` each, and for
    /// each one that differs, a read and an `UpdateActorEgressPolicy`; for
    /// each one missing, a `CreateActorEgressPolicy`. With the pass's one
    /// `ListActors`, `N + 1` calls when nothing changed: at 5,000 sessions
    /// and 10 ms a call, about 50 s one after another, and about 3 s with 16
    /// in flight.
    pub async fn bring_reach(&self, agent: &DriverFile, actors: &[ate::Actor]) -> Vec<Reach> {
        use futures::StreamExt;

        let rules = convert::egress_rules(&agent.egress);
        let mut each = Vec::new();
        for actor in actors {
            if is_session_of(&agent.agent, actor.name()) {
                each.push(self.reach_of(agent, actor, &rules));
            }
        }
        futures::stream::iter(each)
            .buffered(REACH_IN_FLIGHT)
            .filter_map(std::future::ready)
            .collect()
            .await
    }

    /// One session's part of [`Driver::bring_reach`]: `None` when the lease
    /// was lost before it started, so that a pass stops cleanly.
    async fn reach_of(
        &self,
        agent: &DriverFile,
        actor: &ate::Actor,
        rules: &[ate::EgressRule],
    ) -> Option<Reach> {
        if !self.leadership.acting() {
            return None;
        }
        Some(Reach {
            actor: actor.name().to_owned(),
            outcome: self.reach_one(agent, actor, rules).await,
        })
    }

    async fn reach_one(
        &self,
        agent: &DriverFile,
        actor: &ate::Actor,
        rules: &[ate::EgressRule],
    ) -> Result<ReachOutcome, Error> {
        self.leadership.require()?;
        if let Some(egress) = self.bring_policy(actor.name(), rules).await? {
            return Ok(ReachOutcome::Policy(egress));
        }
        let _held = self.lock(&agent.agent).await;
        self.leadership.require()?;
        let actor = match self.control.get_actor(&self.atespace, actor.name()).await {
            Ok(actor) => actor,
            // An open undid it meanwhile.
            Err(ControlError::NotFound(_)) => return Ok(ReachOutcome::Gone),
            Err(e) => return Err(e.into()),
        };
        match self.complete(&actor, rules).await {
            Ok(egress) => Ok(ReachOutcome::Policy(egress)),
            Err(e) if never_ran(&actor) && refused(&e) => {
                match self.control.get_actor(&self.atespace, actor.name()).await {
                    Err(ControlError::NotFound(_)) => Ok(ReachOutcome::Removed),
                    _ => Err(e),
                }
            }
            Err(e) => Err(e),
        }
    }

    /// The candidate sessions of `agent`, with their versions and times. A
    /// read. Nothing deletes one that has been idle for 10 minutes yet;
    /// [`Driver::delete_candidate`] is the call that will.
    pub async fn candidate_sessions(
        &self,
        agent: &DriverFile,
    ) -> Result<Vec<CandidateSession>, Error> {
        Ok(self
            .sessions(&agent.agent)
            .await?
            .into_iter()
            .filter(|a| kind_of(&agent.agent, a.name()) == Some(Kind::Candidate))
            .map(|actor| {
                let meta = actor.metadata.as_ref();
                CandidateSession {
                    version: version_of(agent, &actor).map(|t| t.version.clone()),
                    created: meta.and_then(|m| m.create_time.as_ref()).and_then(time),
                    changed: meta.and_then(|m| m.update_time.as_ref()).and_then(time),
                    actor,
                }
            })
            .collect())
    }

    /// Ends one of `agent`'s sessions, of either kind, with its files and
    /// egress policy: for `why`, which the
    /// `SessionRemoved` Event says. It holds the agent's lock, like every
    /// other change of that agent's sessions, reads the session, and deletes
    /// the actor it read, by its uid, as the driver's every delete does.
    ///
    /// A session that expired is deleted only while Substrate reads it
    /// suspended or crashed: one that runs again, a request having resumed
    /// it since the door's server last looked, is kept
    /// ([`Ended::Running`]), and so is one between two states. A caller's
    /// end deletes the session whatever its state: its requests in flight
    /// are cut, at the caller's own word.
    pub async fn end_session(
        &self,
        agent: &DriverFile,
        actor: &str,
        why: EndFor,
    ) -> Result<Ended, Error> {
        self.leadership.require()?;
        if !is_session_of(&agent.agent, actor) {
            return Err(Error::NotASession {
                agent: agent.agent.as_str().to_owned(),
                actor: actor.to_owned(),
            });
        }
        // A retiring agent's end waits for a suspend, revert or move of the
        // session under way, so that it never deletes one in the middle.
        let _acting = match why {
            EndFor::Retiring => Some(self.act_on(actor).await),
            EndFor::Caller | EndFor::Expired => None,
        };
        let _held = self.lock(&agent.agent).await;
        self.leadership.require()?;
        let session = match self.control.get_actor(&self.atespace, actor).await {
            Ok(session) => session,
            Err(ControlError::NotFound(_)) => return Ok(Ended::Deleted(Deleted::AlreadyGone)),
            Err(e) => return Err(e.into()),
        };
        let state = session.state();
        if why == EndFor::Expired
            && !matches!(state, ate::ActorState::Suspended | ate::ActorState::Crashed)
        {
            return Ok(Ended::Running {
                state: state_text(state),
            });
        }
        if state == ate::ActorState::Deleting {
            return Ok(Ended::Deleted(Deleted::Deleting));
        }
        let said = match why {
            EndFor::Caller => format!("ended session {actor} at its caller's request"),
            EndFor::Retiring => format!(
                "ended session {actor}: its agent {} is retiring",
                agent.agent
            ),
            EndFor::Expired => format!(
                "removed session {actor}: it had no request for {}, its {}",
                if kind_of(&agent.agent, actor) == Some(Kind::Candidate) {
                    "10m".to_owned()
                } else {
                    agent.settings.sessions.expire_after.to_string()
                },
                if kind_of(&agent.agent, actor) == Some(Kind::Candidate) {
                    "candidate session's idle time"
                } else {
                    "sessions.expireAfter"
                }
            ),
        };
        Ok(Ended::Deleted(
            self.delete_session_said(&session, said).await?,
        ))
    }

    /// The state Agent Substrate reads `actor` in now: `None` when it does
    /// not hold the actor. One `GetActor`.
    pub async fn state_of(&self, actor: &str) -> Result<Option<ate::ActorState>, Error> {
        match self.control.get_actor(&self.atespace, actor).await {
            Ok(found) => Ok(Some(found.state())),
            Err(ControlError::NotFound(_)) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Whether Agent Substrate holds `actor`, in any state: one read, with
    /// no lock, for an end asked of a session that may not exist
    /// (`DELETE …/_tenir/session`), so that a caller sending fresh names
    /// queues nothing on the agent's lock.
    pub async fn holds(&self, actor: &str) -> Result<bool, Error> {
        match self.control.get_actor(&self.atespace, actor).await {
            Ok(_) => Ok(true),
            Err(ControlError::NotFound(_)) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Deletes a candidate session, with its files and egress policy. A
    /// serving session is refused without a call. It holds the agent's lock,
    /// like every other change of that agent's sessions, and deletes the
    /// actor it read, by its uid, and reads back what is left.
    pub async fn delete_candidate(
        &self,
        agent: &DriverFile,
        actor: &str,
    ) -> Result<Deleted, Error> {
        self.leadership.require()?;
        if kind_of(&agent.agent, actor) != Some(Kind::Candidate) {
            return Err(Error::NotACandidate {
                agent: agent.agent.as_str().to_owned(),
                actor: actor.to_owned(),
            });
        }
        let _held = self.lock(&agent.agent).await;
        let session = match self.control.get_actor(&self.atespace, actor).await {
            Ok(session) => session,
            Err(ControlError::NotFound(_)) => return Ok(Deleted::AlreadyGone),
            Err(e) => return Err(e.into()),
        };
        self.delete_session(&session).await
    }

    /// Deletes `actor`, the session as it was read, with the agent's lock
    /// held, and makes sure nothing of it is left:
    ///
    /// - **By its uid.** The delete names the uid that was read, so a repeat
    ///   of it after a lost answer, or a delete that comes after a concurrent
    ///   open made a new actor under the same name, leaves that actor alone.
    ///   After a failed delete the driver reads the name: gone, or held by an
    ///   actor of another uid, is "already gone"; the code of Substrate's
    ///   refusal is not relied on.
    /// - **Read back.** The proto says a delete takes the actor at once, with
    ///   its egress policy; the driver does not rely on it. When the actor is
    ///   still there afterwards (Substrate is still deleting it), the answer
    ///   is [`Deleted::Deleting`]. When the actor is gone and a policy is
    ///   still held under its name, that policy is deleted too, by its own
    ///   uid, so that a later session under the name does not inherit it.
    /// - **What nobody looks at again.** After [`Deleted::Deleting`], a
    ///   policy that Substrate leaves behind once the actor goes is not
    ///   looked for: a pass works from the actors it lists, and that one is
    ///   no longer listed. It does no harm to a session: an open that later
    ///   uses the name finds `ALREADY_EXISTS` when it creates the policy, and
    ///   replaces it with the file's rules before the session is whole. Until
    ///   then the policy is an orphan that a check of the platform would
    ///   report.
    ///
    /// The lease is checked before each write. Its cost: one `DeleteActor`,
    /// one `GetActor`, one `GetActorEgressPolicy`, and a
    /// `DeleteActorEgressPolicy` only for a policy left behind.
    async fn delete_session(&self, actor: &ate::Actor) -> Result<Deleted, Error> {
        self.delete_session_said(actor, format!("removed session {}", actor.name()))
            .await
    }

    /// [`Driver::delete_session`], whose Event says `said`.
    async fn delete_session_said(
        &self,
        actor: &ate::Actor,
        said: String,
    ) -> Result<Deleted, Error> {
        // The door's server answers no request from memory for this session
        // from now on, whatever the delete comes to.
        let _ = self.news.send(SessionNews::Deleting {
            actor: actor.name().to_owned(),
        });
        let term = self.leadership.term();
        let counting = agent_of(actor.name())
            .map(|(agent, kind)| Counting::start(&self.counts, term, agent, kind));
        // A delete cuts the requests in flight to the session.
        let cutting = Cutting::start(&self.cuts, actor.name());
        let done = self.delete_whole(actor).await;
        drop(cutting);
        if matches!(done, Ok(Deleted::Now | Deleted::Deleting)) {
            self.forget(actor.name());
        }
        if let (Ok(Deleted::Now | Deleted::Deleting), Some((agent, _))) =
            (&done, agent_of(actor.name()))
        {
            self.note(agent, Reason::SessionRemoved, said);
        }
        if let Some(counting) = counting {
            counting.ends(match done {
                Ok(Deleted::Now) => Some(-1),
                _ => None,
            });
        }
        done
    }

    /// [`Driver::delete_session`]'s calls.
    async fn delete_whole(&self, actor: &ate::Actor) -> Result<Deleted, Error> {
        let (name, uid) = (actor.name(), actor.uid());
        self.leadership.require()?;
        let deleted = match self.control.delete_actor(&self.atespace, name, uid).await {
            Ok(_) => Deleted::Now,
            Err(ControlError::NotFound(_)) => Deleted::AlreadyGone,
            Err(e) => match self.control.get_actor(&self.atespace, name).await {
                Err(ControlError::NotFound(_)) => Deleted::AlreadyGone,
                Ok(now) if now.uid() != uid => Deleted::AlreadyGone,
                _ => return Err(e.into()),
            },
        };
        match self.control.get_actor(&self.atespace, name).await {
            Ok(now) if now.uid() == uid => return Ok(Deleted::Deleting),
            // A later session under the name: its policy is its own.
            Ok(_) => return Ok(deleted),
            Err(ControlError::NotFound(_)) => {}
            Err(e) => return Err(e.into()),
        }
        match self.control.get_egress_policy(&self.atespace, name).await {
            Ok(policy) => {
                let policy_uid = policy.metadata.as_ref().map_or("", |m| m.uid.as_str());
                self.leadership.require()?;
                match self
                    .control
                    .delete_egress_policy(&self.atespace, name, policy_uid)
                    .await
                {
                    Ok(_) | Err(ControlError::NotFound(_)) => Ok(deleted),
                    Err(e) => Err(e.into()),
                }
            }
            Err(ControlError::NotFound(_)) => Ok(deleted),
            Err(e) => Err(e.into()),
        }
    }

    /// One of `agent`'s sessions, as Substrate holds it. Another agent's
    /// actor, or one that is not a session, is refused without a call.
    /// The session `actor` of `agent`, as Agent Substrate holds it now. A
    /// read.
    pub async fn read_session(&self, agent: &DriverFile, actor: &str) -> Result<ate::Actor, Error> {
        self.session(agent, actor).await
    }

    async fn session(&self, agent: &DriverFile, actor: &str) -> Result<ate::Actor, Error> {
        if !is_session_of(&agent.agent, actor) {
            return Err(Error::NotASession {
                agent: agent.agent.as_str().to_owned(),
                actor: actor.to_owned(),
            });
        }
        Ok(self.control.get_actor(&self.atespace, actor).await?)
    }

    /// Suspends a session, for `why`, synchronously or not as
    /// [`durability_for`] decides: synchronously for every reason but an
    /// idle session's or a room's, and for those when its template keeps
    /// files or it is a candidate session, so that what it keeps is in
    /// storage when it returns. A
    /// session whose template the file no longer names is suspended
    /// synchronously too, and so is one whose template Substrate holds with
    /// other content than the file's: what it keeps is what Substrate holds.
    /// A request in flight is cut, so callers suspend a session only when
    /// none is, or, for a draining worker, after 2 minutes.
    ///
    /// The suspend is a cut ([`Driver::cut_since`]): no 503 of a request
    /// let in before it ended is taken as a dead process.
    ///
    /// The session is read first. A suspended one is done, with no call: the
    /// proto calls a suspend of a suspended actor a success, which no check
    /// saw, and the driver does not rely on it. A crashed one is reported as
    /// a crash, with no call; one between two states is left for a later
    /// pass. When the suspend fails or its answer is a crashed actor, the
    /// session is read again: a crash is reported as a crash, not as a
    /// suspend, and a session left between two states (`SUSPENDING` after a
    /// suspend on a worker that got `SIGTERM`) as "look again later".
    pub async fn suspend(
        &self,
        agent: &DriverFile,
        actor: &str,
        why: SuspendFor,
    ) -> Result<Suspended, Error> {
        self.leadership.require()?;
        let _cutting =
            is_session_of(&agent.agent, actor).then(|| Cutting::start(&self.cuts, actor));
        // After the mark, so that a revert that waits for this lock finds
        // the suspend and reverts nothing.
        let _acting = self.act_on(actor).await;
        self.leadership.require()?;
        let session = self.session(agent, actor).await?;
        match session.state() {
            ate::ActorState::Crashed => {
                let found = crashed(session);
                if let Suspended::Crashed { message, .. } = &found {
                    self.note(
                        agent.agent.as_str(),
                        Reason::Crashed,
                        format!("session {actor} is crashed: {message}"),
                    );
                }
                return Ok(found);
            }
            ate::ActorState::Suspended => {
                return Ok(Suspended::Done(self.moved_or(agent, actor, session).await));
            }
            ate::ActorState::Running => {}
            state => {
                return Ok(Suspended::Later {
                    state: state_text(state),
                });
            }
        }
        let durability = self.durability(agent, &session, why).await;
        self.leadership.require()?;
        let began = SystemTime::now();
        let done = match self
            .control
            .suspend_actor(&self.atespace, actor, durability)
            .await
        {
            Ok(done) if done.state() == ate::ActorState::Crashed => Ok(crashed(done)),
            Ok(done) => Ok(Suspended::Done(done)),
            Err(e) => match self.control.get_actor(&self.atespace, actor).await {
                Ok(now) if now.state() == ate::ActorState::Crashed => Ok(crashed(now)),
                Ok(now) if between(now.state()) => Ok(Suspended::Later {
                    state: state_text(now.state()),
                }),
                _ => Err(e.into()),
            },
        };
        match &done {
            Ok(Suspended::Done(_)) if durability == Durability::Synchronous => {
                self.saves
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(actor.to_owned(), began);
                // A scenario's save is a series of its own, written at once,
                // which the scenario reads; the others share one series.
                let subject = if why == SuspendFor::Scenario {
                    actor
                } else {
                    ""
                };
                self.note_of(
                    agent.agent.as_str(),
                    Reason::Saved,
                    subject,
                    saved_said(actor, why),
                );
            }
            Ok(Suspended::Crashed { message, .. }) => self.note(
                agent.agent.as_str(),
                Reason::Crashed,
                format!("session {actor} is crashed: {message}"),
            ),
            _ => {}
        }
        // Suspended: moved in the same act to the version marked "move
        // everyone", so that the request that waits for this suspend
        // resumes it there.
        match done {
            Ok(Suspended::Done(now)) if now.state() == ate::ActorState::Suspended => {
                Ok(Suspended::Done(self.moved_or(agent, actor, now).await))
            }
            done => done,
        }
    }

    /// Returns a session to its last durable snapshot, suspended, for
    /// `why`: a crash, or a dead process. It needs no version, so a session whose
    /// template the file no longer names is reverted too. This is the one
    /// path in the driver that reverts.
    ///
    /// A suspend and a revert of one session never run at once: each holds
    /// the session's lock (`Driver::act_on`), and a suspend is marked
    /// before it waits for it, so a revert that waited for a suspend finds
    /// it.
    ///
    /// The proto reverts a crashed or running actor, and a suspended one
    /// only while it holds a node-local snapshot, which a revert throws away
    /// for the last durable one. The driver reads the session, with the lock
    /// held, and decides:
    ///
    /// - for [`RevertFor::Crash`], a crashed one is reverted; a running one
    ///   is not (Substrate does not read it crashed yet, and a later pass
    ///   looks again);
    /// - for [`RevertFor::DeadProcess`], a running one only, and only when
    ///   none of the driver's own cuts explains the 503s
    ///   ([`Driver::cut_since`]), else [`Reverted::Explained`]; one in any
    ///   other state is not ([`Reverted::NotRunning`]), whatever is asked
    ///   after: a crash is the list's to find;
    /// - a suspended one is never reverted (a fresh session, a retry after a
    ///   lost answer, or one suspended since, whose node-local snapshot is
    ///   work to keep), and neither is one suspending, resuming or
    ///   reverting;
    /// - one with no durable snapshot is not reverted: left crashed for a
    ///   crash ([`Reverted::NoSave`]), left running for a dead process
    ///   ([`Reverted::LeftRunning`]);
    /// - one reverted [`CRASHES_MOST`] times within [`CRASH_WINDOW`], for
    ///   either reason, is not reverted again: left crashed for a crash
    ///   ([`Reverted::GivenUp`]), left running for a dead process;
    /// - one this replica reverted [`CRASHES_MOST_NEW_LEADER`] times before
    ///   it has known the team's driver alone for [`CRASH_WINDOW`] is
    ///   reverted later for a crash ([`Reverted::NotYet`]), and left
    ///   running for a dead process.
    ///
    /// A revert is a cut ([`Driver::cut_since`]), whatever its reason. Any
    /// other state is an error that names it. The guard is asked again
    /// right before the revert is sent.
    pub async fn revert(
        &self,
        agent: &DriverFile,
        actor: &str,
        why: RevertFor,
    ) -> Result<Reverted, Error> {
        self.leadership.require()?;
        let explained = |since, settle| self.cut_since(actor, since, settle);
        // A report the guard already explains costs no read and no wait.
        if let RevertFor::DeadProcess { since, settle } = why
            && explained(since, settle)
        {
            return Ok(Reverted::Explained);
        }
        let _acting = self.act_on(actor).await;
        // Back at a save, suspended: moved in the same act to the version
        // marked "move everyone", as after a suspend.
        match self.revert_acting(agent, actor, why).await {
            Ok(Reverted::Done(session)) if session.state() == ate::ActorState::Suspended => {
                Ok(Reverted::Done(self.moved_or(agent, actor, session).await))
            }
            done => done,
        }
    }

    /// [`Driver::revert`], with the session's lock held.
    async fn revert_acting(
        &self,
        agent: &DriverFile,
        actor: &str,
        why: RevertFor,
    ) -> Result<Reverted, Error> {
        let explained = |since, settle| self.cut_since(actor, since, settle);
        self.leadership.require()?;
        let session = self.session(agent, actor).await?;
        // A revert sent before whose answer was lost: what this read finds
        // is its end, or it was not made. A session between two states is
        // read again later, and the revert kept until then.
        let unanswered = if between(session.state()) {
            None
        } else {
            self.unanswered().remove(actor)
        };
        match (session.state(), why) {
            (ate::ActorState::Suspended, _) if let Some(lost) = &unanswered => {
                self.reverted(agent, actor, lost.dead, &lost.said);
                return Ok(Reverted::Done(session));
            }
            // Reverted, then resumed for a request let in before the crash
            // was known.
            (ate::ActorState::Running, _)
                if let Some(lost) = unanswered.as_ref().filter(|u| u.from_crash) =>
            {
                self.reverted(agent, actor, lost.dead, &lost.said);
                return Ok(Reverted::Done(session));
            }
            (ate::ActorState::Crashed, RevertFor::Crash) => {}
            (ate::ActorState::Running, RevertFor::DeadProcess { since, settle }) => {
                if explained(since, settle) {
                    return Ok(Reverted::Explained);
                }
            }
            (ate::ActorState::Running, RevertFor::Crash) => {
                return Ok(Reverted::Later {
                    state: state_text(ate::ActorState::Running),
                });
            }
            (ate::ActorState::Suspended, _) => return Ok(Reverted::Nothing(session)),
            // Only a session Agent Substrate runs is reverted for a dead
            // process.
            (state, RevertFor::DeadProcess { .. }) => {
                return Ok(Reverted::NotRunning {
                    state: state_text(state),
                });
            }
            (
                state @ (ate::ActorState::Suspending
                | ate::ActorState::Resuming
                | ate::ActorState::Reverting),
                _,
            ) => {
                return Ok(Reverted::Later {
                    state: state_text(state),
                });
            }
            (state, _) => {
                return Err(Error::CannotRevert {
                    actor: actor.to_owned(),
                    state: state_text(state),
                });
            }
        }
        let crash = session
            .crash_message()
            .filter(|m| !m.is_empty())
            .map_or_else(
                || "Agent Substrate gave no crash message".to_owned(),
                |m| format!("Agent Substrate's crash message: {m}"),
            );
        let dead = matches!(why, RevertFor::DeadProcess { .. });
        if dead && !has_durable_save(&session) {
            return Ok(Reverted::LeftRunning {
                why: "Agent Substrate holds no durable save of it to go back to".to_owned(),
            });
        }
        if !has_durable_save(&session) {
            self.note(
                agent.agent.as_str(),
                Reason::Crashed,
                format!(
                    "session {actor} is left crashed: Agent Substrate holds no durable save of it to go back to ({crash})"
                ),
            );
            return Ok(Reverted::NoSave);
        }
        let now = tokio::time::Instant::now();
        match self.crashes_spent(actor, now) {
            Spent::May => {}
            Spent::All(crashes) if dead => {
                return Ok(Reverted::LeftRunning {
                    why: format!(
                        "it was reverted {crashes} times within {} minutes",
                        self.crash_window.as_secs() / 60
                    ),
                });
            }
            Spent::NotYet { crashes, .. } if dead => {
                return Ok(Reverted::LeftRunning {
                    why: format!(
                        "this replica reverted it {crashes} times and has not yet led alone for {} minutes, so it cannot know the reverts another made",
                        self.crash_window.as_secs() / 60
                    ),
                });
            }
            Spent::All(crashes) => {
                self.note(
                    agent.agent.as_str(),
                    Reason::Crashed,
                    format!(
                        "session {actor} is left crashed: it crashed again after {crashes} restores within {} minutes ({crash})",
                        CRASH_WINDOW.as_secs() / 60
                    ),
                );
                return Ok(Reverted::GivenUp { crashes });
            }
            Spent::NotYet { crashes, until } => {
                self.note(
                    agent.agent.as_str(),
                    Reason::Crashed,
                    format!(
                        "session {actor} is restored in {} s: it crashed again after {crashes} restores by this replica of the session driver, which has not yet led alone for {} minutes and cannot know the restores another made ({crash})",
                        until.saturating_duration_since(now).as_secs(),
                        CRASH_WINDOW.as_secs() / 60
                    ),
                );
                return Ok(Reverted::NotYet { crashes, until });
            }
        }
        self.leadership.require()?;
        if let RevertFor::DeadProcess { since, settle } = why
            && explained(since, settle)
        {
            return Ok(Reverted::Explained);
        }
        let dead = matches!(why, RevertFor::DeadProcess { .. });
        let said = match (why, session.crash_message()) {
            (RevertFor::DeadProcess { .. }, _) => DEAD_PROCESS_SAID.to_owned(),
            (_, Some(message)) if !message.is_empty() => {
                format!("Agent Substrate's crash message: {message}")
            }
            (RevertFor::Crash, _) => "Agent Substrate gave no crash message".to_owned(),
        };
        // A revert cuts the requests in flight to the session, a dead
        // process's included.
        let _cutting = Cutting::start(&self.cuts, actor);
        match self.control.revert_actor(&self.atespace, actor).await {
            Ok(done) => {
                self.reverted(agent, actor, dead, &said);
                Ok(Reverted::Done(done))
            }
            // The revert failed, or it was made and its answer lost (a
            // timeout, a dropped connection). Under the session's lock,
            // after a read of it crashed or running, nothing but this revert
            // makes it suspended: a read of it suspended is this revert's
            // end, counted and said as one. A read of it reverting, or none,
            // and after a read of it crashed one of it running (reverted,
            // then resumed for a request let in before the crash was known),
            // keep the revert unanswered: the door keeps the session crashed
            // meanwhile, and the next revert it asks reads the end.
            Err(e) => {
                let from_crash = session.state() == ate::ActorState::Crashed;
                let lost = || Unanswered {
                    said: said.clone(),
                    dead,
                    from_crash,
                };
                match self.control.get_actor(&self.atespace, actor).await {
                    Ok(now) if now.state() == ate::ActorState::Suspended => {
                        self.reverted(agent, actor, dead, &said);
                        Ok(Reverted::Done(now))
                    }
                    Ok(now) if now.state() == ate::ActorState::Crashed => Err(e.into()),
                    Ok(now)
                        if between(now.state())
                            || (from_crash && now.state() == ate::ActorState::Running) =>
                    {
                        self.unanswered().insert(actor.to_owned(), lost());
                        Ok(Reverted::Later {
                            state: state_text(now.state()),
                        })
                    }
                    Ok(_) => Err(e.into()),
                    Err(_) => {
                        self.unanswered().insert(actor.to_owned(), lost());
                        Err(e.into())
                    }
                }
            }
        }
    }

    /// Points a suspended session at `version`'s template. Substrate keeps its
    /// durable directories and starts its processes again at the next
    /// resume. It refuses unless the session is suspended and the
    /// template has the same volumes and the same volume mounts, and so does
    /// the driver, before it asks and before it creates anything: it compares
    /// the template the session has in Substrate with the one the file holds
    /// for `version`, and only then makes sure Substrate holds the target
    /// (a refused move leaves nothing behind). It holds the session's lock,
    /// as a suspend and a revert do.
    pub async fn move_to(
        &self,
        agent: &DriverFile,
        actor: &str,
        version: &Name,
    ) -> Result<ate::Actor, Error> {
        self.leadership.require()?;
        self.usable(agent, version)?;
        let _acting = self.act_on(actor).await;
        self.leadership.require()?;
        let session = self.session(agent, actor).await?;
        self.point(agent, actor, session, version).await
    }

    /// [`Driver::move_to`] of `session`, read with its lock held.
    async fn point(
        &self,
        agent: &DriverFile,
        actor: &str,
        session: ate::Actor,
        version: &Name,
    ) -> Result<ate::Actor, Error> {
        let target = self.usable(agent, version)?;
        if session.template() == target.name {
            return Ok(session);
        }
        let state = session.state();
        if state != ate::ActorState::Suspended {
            return Err(Error::NotSuspended {
                actor: actor.to_owned(),
                state: state_text(state),
            });
        }
        let want = convert::template(&target.template).map_err(|why| Error::VersionUnusable {
            agent: agent.agent.as_str().to_owned(),
            version: version.as_str().to_owned(),
            why: Unusable::Unconvertible { why },
        })?;
        let current = self
            .control
            .get_template(&self.atespace, session.template())
            .await?;
        if !same_files(&current, &want) {
            return Err(Error::OtherFiles {
                actor: actor.to_owned(),
                template: target.name.clone(),
            });
        }
        // The template is made sure of and the actor pointed at it under
        // the agent's lock, taken after the session's, as a retire's end
        // takes them: a pass's delete of a template, which holds the same
        // lock, comes before (the template is made again, or the move is
        // refused below) or after (its fresh list sees the actor on it).
        let _held = self.lock(&agent.agent).await;
        self.leadership.require()?;
        // `agent` may be older than the file the driver was served last (a
        // sweep or a request holds the file it took): no move for an agent
        // that file retires, and none to a version that file no longer
        // names, so that no session is pointed at a template the agent's
        // file does not hold, or that a retire has deleted.
        self.may_make(&agent.agent)?;
        let term = self.leadership.term();
        if !self.file_holds(&agent.agent, &target.name) {
            return Err(Error::UnknownVersion {
                agent: agent.agent.as_str().to_owned(),
                version: version.as_str().to_owned(),
            });
        }
        let target = self.ready(agent, version, term).await?;
        self.leadership.require()?;
        // Once more, after the calls above: the term may have changed.
        self.may_make(&agent.agent)?;
        Ok(self
            .control
            .point_actor_at(&self.atespace, actor, &target.name)
            .await?)
    }

    /// Keeps which templates `agent`'s file holds, as a pass was served it:
    /// what a move with an older file is held to ([`Driver::file_holds`]).
    fn note_file(&self, agent: &DriverFile) {
        self.files_held()
            .files
            .insert(agent.agent.clone(), HeldFile::of(agent));
    }

    /// The files a pass serves the agents from, in place of the last ones:
    /// what moves and opens are held to from now on. A pass calls it where
    /// it takes the files, on every replica and before it acts, so that a
    /// replica that leads again holds no file of its earlier lead.
    /// `read_in` is the term of the lease the pass's read of the files
    /// began in, when this replica acted as it began, and `None` when it did
    /// not: from then on, a new session and a move wait for files read in
    /// the present term.
    pub fn served<'a>(
        &self,
        files: impl IntoIterator<Item = &'a DriverFile>,
        read_in: Option<u64>,
    ) {
        let files = files
            .into_iter()
            .map(|f| (f.agent.clone(), HeldFile::of(f)))
            .collect();
        *self.files_held() = Served {
            by_passes: true,
            read_in,
            files,
        };
    }

    /// That this replica acts, and in `term`: what was read or checked in
    /// one term is not written in a later one. Between the two the lease
    /// lapsed, and the other replica may have acted meanwhile (read a
    /// retire mark, deleted the agent's templates and said it retired). A
    /// write already in flight when acting ends is given up by the client's
    /// guard, and a term changes only after acting has ended, so a check
    /// right before a write holds it to one term.
    fn require_in(&self, term: u64) -> Result<(), Error> {
        self.leadership.require()?;
        if self.leadership.term() != term {
            return Err(Error::NotLeader { holder: None });
        }
        Ok(())
    }

    /// Whether a pass whose read of the agents' files began in the present
    /// term has served them: until one has, this replica makes no new
    /// session and moves none ([`crate::service::Service::run`] tries such a
    /// pass again, after [`crate::service::PASS_RETRY`] at first).
    pub fn files_of_term(&self) -> bool {
        self.files_held().read_in == Some(self.leadership.term())
    }

    /// Whether this replica may make a new session of `agent`, or point a
    /// session of it at a template, by the files a pass served it last; with
    /// the agent's lock held.
    ///
    /// **Only from files read in the present term.** A replica that takes
    /// the lease may hold files it read before, as a standby or in an
    /// earlier term: the other replica may have read a retire mark since,
    /// ended the agent's sessions, deleted its templates and said it
    /// retired, and then handed the lease back. A session made from the
    /// older file would be left behind an agent said retired, and nothing
    /// would end it once its ConfigMap is gone. So until a pass whose read
    /// began in the present term has served the files, a new session and a
    /// move are refused as a passing condition, as when no replica leads,
    /// and the caller tries again. A session that exists, and needs nothing
    /// made, is not held back: the open finds it, and a request reaches it,
    /// as before. The pass that ends this wait runs as soon as a term
    /// begins, and while its read fails it is tried again after
    /// [`crate::service::PASS_RETRY`], then after twice as long each time
    /// up to the time between passes ([`crate::service::Service::run`]):
    /// the wait lasts until a read of the agents' ConfigMaps in the present
    /// term succeeds, and a caller of a new session is answered 503 with
    /// `Retry-After` meanwhile.
    ///
    /// **Not for an agent those files retire.**
    ///
    /// **Not for an agent those files do not name.** Once its ConfigMap
    /// goes (the keeper takes a retired agent's), the next pass is served no
    /// file of the agent; a request that took the file before the retire
    /// mark, and reaches the agent's lock only after that pass, would make a
    /// session that no pass ever ends, since no pass serves the agent any
    /// more. It is refused as a passing condition: the caller's next
    /// request finds no file of the agent, and is answered as the door
    /// answers an agent it does not serve. This keeps nothing for an agent
    /// that went, so a team that retires many agents costs nothing here, and
    /// it holds too on a replica that never read the mark, when the mark
    /// and the ConfigMap's delete both came between two of its passes.
    fn may_make(&self, agent: &Name) -> Result<(), Error> {
        let held = self.files_held();
        if held.by_passes {
            let term = self.leadership.term();
            if held.read_in != Some(term) {
                return Err(Error::FilesNotRead { term });
            }
        }
        match held.files.get(agent) {
            Some(f) if f.retire => Err(Error::Retiring {
                agent: agent.as_str().to_owned(),
            }),
            None if held.by_passes => Err(Error::NotServed {
                agent: agent.as_str().to_owned(),
            }),
            Some(_) | None => Ok(()),
        }
    }

    /// That the file the driver was served last for `agent` still holds the
    /// template of `version` in the request's file `agent`: an open makes
    /// neither a template nor a session of a version the present file no
    /// longer names, as a move does not. The caller is told to try again,
    /// and its next request takes the present file.
    fn file_still_holds(&self, agent: &DriverFile, version: &Name) -> Result<(), Error> {
        let target = self.usable(agent, version)?;
        if self.file_holds(&agent.agent, &target.name) {
            Ok(())
        } else {
            Err(Error::FileChanged {
                agent: agent.agent.as_str().to_owned(),
            })
        }
    }

    /// Whether the agent's file, as a pass was served it last, holds the
    /// template `name`: true when no pass has been served a file of it yet,
    /// or when the file holds a template entry the driver cannot name.
    fn file_holds(&self, agent: &Name, name: &str) -> bool {
        match self.files_held().files.get(agent).map(|f| &f.names) {
            Some(Some(names)) => names.contains(name),
            Some(None) | None => true,
        }
    }

    fn files_held(&self) -> std::sync::MutexGuard<'_, Served> {
        self.files_held.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the session `actor` of `agent`, whose actor names
    /// `template`, is one to move to the version marked "move everyone": a
    /// serving session of an agent that is not retiring, on another
    /// template than the marked version's, and not one found unable to
    /// move to it. From memory, with no call.
    pub fn moves(&self, agent: &DriverFile, actor: &str, template: &str) -> bool {
        move_target(agent, actor).is_some_and(|t| {
            t.name != template
                && !self
                    .unmovable()
                    .contains(&(actor.to_owned(), t.name.clone()))
        })
    }

    /// Moves a suspended session of `agent` to the version its file marks
    /// "move everyone", with the session's lock held, as a suspend holds
    /// it: what a later look does for a session that was suspended already
    /// when the mark came. A session that runs, or is between two states,
    /// stays: it moves at its next suspend.
    pub async fn move_everyone(&self, agent: &DriverFile, actor: &str) -> Result<Move, Error> {
        self.leadership.require()?;
        if move_target(agent, actor).is_none() {
            return Ok(Move::Stays);
        }
        let _acting = self.act_on(actor).await;
        self.leadership.require()?;
        let session = self.session(agent, actor).await?;
        self.move_held(agent, actor, session).await
    }

    /// `session`, moved to the version marked "move everyone" when it is
    /// one to move, else as it is: what a suspend and a revert answer, with
    /// the session's lock held. A move that fails leaves the session
    /// suspended on its version, and is said; a later look tries again.
    async fn moved_or(&self, agent: &DriverFile, actor: &str, session: ate::Actor) -> ate::Actor {
        if !self.moves(agent, actor, session.template()) {
            return session;
        }
        match self.move_held(agent, actor, session.clone()).await {
            Ok(Move::Moved { actor, .. }) => *actor,
            Ok(Move::Stays | Move::CannotMove) | Err(_) => session,
        }
    }

    /// Moves `session`, read with its lock held, to the version marked
    /// "move everyone", and says what came of it: a move in an Event of
    /// its pair of versions, a session that keeps other directories once,
    /// and a move that failed.
    async fn move_held(
        &self,
        agent: &DriverFile,
        actor: &str,
        session: ate::Actor,
    ) -> Result<Move, Error> {
        let Some(target) = move_target(agent, actor) else {
            return Ok(Move::Stays);
        };
        if session.state() != ate::ActorState::Suspended || session.template() == target.name {
            return Ok(Move::Stays);
        }
        let key = (actor.to_owned(), target.name.clone());
        if self.unmovable().contains(&key) {
            return Ok(Move::CannotMove);
        }
        let from = version_of(agent, &session).map_or_else(
            || format!("template {}", session.template()),
            |t| format!("version {}", t.version),
        );
        let to = target.version.clone();
        let name = agent.agent.as_str();
        match self.point(agent, actor, session, &to).await {
            Ok(moved) => {
                eprintln!(
                    "tenir session-driver: moved session {actor} from {from} to version {to}, which is marked to move everyone"
                );
                if let Some(events) = &self.events {
                    events.record_of(
                        events.agent(name),
                        Reason::Moved,
                        &format!("{from} to {to}"),
                        format!("moved session {actor} from {from} to version {to}, which is marked to move everyone: it resumes there with the files it kept"),
                    );
                }
                Ok(Move::Moved {
                    actor: Box::new(moved),
                    from,
                    to,
                })
            }
            Err(Error::OtherFiles { .. }) => {
                self.unmovable().insert(key);
                let said = format!(
                    "session {actor} stays on {from}: version {to}, marked to move everyone, keeps other directories, and a session moves only between versions that keep the same ones"
                );
                eprintln!("tenir session-driver: {said}");
                if let Some(events) = &self.events {
                    events.record_of(
                        events.agent(name),
                        Reason::NotMoved,
                        &format!("{actor} to {to}"),
                        said,
                    );
                }
                Ok(Move::CannotMove)
            }
            // The agent's file, as the driver was served it last, no longer
            // names the marked version, or retires the agent: no move, and
            // nothing to try again.
            // No pass of the present term has read the files yet: a later
            // look tries again, as after a lease lost.
            Err(e @ Error::FilesNotRead { .. }) => Err(e),
            Err(
                Error::UnknownVersion { .. } | Error::Retiring { .. } | Error::NotServed { .. },
            ) => {
                eprintln!(
                    "tenir session-driver: session {actor} stays on {from}: the agent's file no longer names version {to}, marked to move everyone in the file this move began with, or retires the agent, or no ConfigMap names the agent any more"
                );
                Ok(Move::Stays)
            }
            Err(e) => {
                let said = format!(
                    "moving session {actor} from {from} to version {to} failed, and it stays suspended on {from} until a later look tries again: {e}"
                );
                eprintln!("tenir session-driver: {said}");
                self.note(name, Reason::MoveFailed, said);
                Err(e)
            }
        }
    }

    /// Every template of the team's atespace. A read, one for each pass.
    pub async fn templates(&self) -> Result<Vec<ate::ActorTemplate>, Error> {
        Ok(self.control.list_templates(&self.atespace).await?)
    }

    /// What a pass does about `agent`'s versions, from the team's `actors`
    /// and `templates` as the pass listed them, for an agent whose file the
    /// pass read (never one served from its last file):
    ///
    /// - **A version no session is left on.** A template of this agent
    ///   ([`is_template_of`]) that no version of the file names and no actor
    ///   of the team names, in any state, is deleted: at most
    ///   [`TEMPLATE_DELETES_A_PASS`] a pass, each read first and deleted
    ///   under the agent's lock after a fresh list of the actors finds none
    ///   on it. Nothing is deleted while the file holds a template entry the
    ///   driver cannot name (one for no version, or a version with more than
    ///   one): the driver could not tell that the file does not hold it.
    /// - **A retiring agent.** Every session ends, running ones too, its
    ///   requests cut, at most [`RETIRE_ENDS_A_PASS`] a pass, each as an end
    ///   ([`Driver::end_session`] for [`EndFor::Retiring`]); one Agent
    ///   Substrate is deleting already is left to go. Once none is left, its
    ///   templates are deleted, the ones the file names too. When lists
    ///   taken under the agent's lock find nothing left, a `Retired` Event
    ///   says so: once in each term of the lease in which a replica finds
    ///   it, so once more after a change of leader, or after this replica's
    ///   lease lapsed and came back. A session that Agent Substrate keeps deleting
    ///   holds that back: once this replica's passes have seen one so for
    ///   [`RETIRE_WAIT_SAID_AFTER`], the driver says which sessions the
    ///   retire still waits for, in its log and in one `RetireWaits` Event
    ///   series for the agent, at most once every
    ///   [`RETIRE_WAIT_SAID_EVERY`].
    ///
    /// It keeps nothing but what it says: a new leader, or a pass after a
    /// restart, goes on from what Agent Substrate holds.
    pub async fn versions_pass(
        &self,
        agent: &DriverFile,
        actors: &[ate::Actor],
        templates: &[ate::ActorTemplate],
    ) -> Result<VersionsPass, Error> {
        self.leadership.require()?;
        self.note_file(agent);
        if !agent.retire {
            self.retired().agents.remove(&agent.agent);
            return Ok(VersionsPass {
                deleted: self.delete_unused(agent, actors, templates, false).await?,
                retiring: None,
            });
        }
        let sessions: Vec<&ate::Actor> = actors
            .iter()
            .filter(|a| is_session_of(&agent.agent, a.name()))
            .collect();
        let mut retiring = Retiring::default();
        // A session Agent Substrate is deleting already was ended by an
        // earlier pass, and counted then: it is left, not ended again.
        for session in sessions
            .iter()
            .filter(|s| s.state() != ate::ActorState::Deleting)
            .take(RETIRE_ENDS_A_PASS)
        {
            match self
                .end_session(agent, session.name(), EndFor::Retiring)
                .await
            {
                Ok(Ended::Deleted(Deleted::Now | Deleted::Deleting)) => {
                    retiring.ended.push(session.name().to_owned());
                }
                Ok(_) => {}
                Err(e @ Error::NotLeader { .. }) => return Err(e),
                Err(e) => eprintln!(
                    "tenir session-driver: ending session {} of retiring agent {}: {e}",
                    session.name(),
                    agent.agent
                ),
            }
        }
        retiring.left = sessions.len() - retiring.ended.len();
        let waits = self.retire_waits(agent, &sessions, retiring.ended.len());
        if let Some(said) = waits {
            eprintln!("tenir session-driver: {said}");
            self.note(agent.agent.as_str(), Reason::RetireWaits, said);
        }
        let mut deleted = Vec::new();
        if sessions.is_empty() {
            deleted = self.delete_unused(agent, actors, templates, true).await?;
            // Nothing left, as a list taken once more under the agent's lock
            // reads it: an open that took the file before the retire mark,
            // and waited for the lock a delete held, has made its template
            // and its session by then, or makes them after this list, under
            // the lock, and the next pass ends them.
            retiring.done = self.nothing_left(agent).await?;
        }
        let mut retired = self.retired();
        let count = retired.agents.entry(agent.agent.clone()).or_default();
        count.templates += deleted.len();
        if retiring.done && !count.said {
            count.said = true;
            let said = format!(
                "agent {} is retired: no session and no template of it is left in Agent Substrate ({} session(s) and {} template(s) went by this replica's count since it began to act this time); its ConfigMap may go",
                agent.agent, count.sessions, count.templates
            );
            drop(retired);
            eprintln!("tenir session-driver: {said}");
            self.note(agent.agent.as_str(), Reason::Retired, said);
        }
        Ok(VersionsPass {
            deleted,
            retiring: Some(retiring),
        })
    }

    /// Counts the `ended` sessions of retiring `agent`, keeps since when
    /// each of its `sessions` (as the pass listed them) has been seen
    /// deleting, and says which the retire still waits for, when one has
    /// been deleting for [`RETIRE_WAIT_SAID_AFTER`] and nothing was said
    /// within [`RETIRE_WAIT_SAID_EVERY`].
    fn retire_waits(
        &self,
        agent: &DriverFile,
        sessions: &[&ate::Actor],
        ended: usize,
    ) -> Option<String> {
        let now = tokio::time::Instant::now();
        let deleting: BTreeSet<&str> = sessions
            .iter()
            .filter(|s| s.state() == ate::ActorState::Deleting)
            .map(|s| s.name())
            .collect();
        let mut retired = self.retired();
        let count = retired.agents.entry(agent.agent.clone()).or_default();
        count.sessions += ended;
        count
            .deleting
            .retain(|name, _| deleting.contains(name.as_str()));
        for name in deleting {
            count.deleting.entry(name.to_owned()).or_insert(now);
        }
        let long: Vec<&str> = count
            .deleting
            .iter()
            .filter(|(_, since)| now.duration_since(**since) >= self.retire_wait_after)
            .map(|(name, _)| name.as_str())
            .collect();
        if long.is_empty()
            || count
                .waits_said
                .is_some_and(|t| now.duration_since(t) < RETIRE_WAIT_SAID_EVERY)
        {
            return None;
        }
        let named: Vec<&str> = long.iter().take(RETIRE_WAIT_NAMED).copied().collect();
        let said = format!(
            "agent {} is retiring, and is not retired yet: Agent Substrate has kept {} of its session(s) deleting for {} s or more, and the driver waits for them to go before it deletes the agent's templates: {}{}",
            agent.agent,
            long.len(),
            self.retire_wait_after.as_secs(),
            named.join(", "),
            if long.len() > named.len() {
                format!(" and {} more", long.len() - named.len())
            } else {
                String::new()
            }
        );
        count.waits_said = Some(now);
        Some(said)
    }

    /// Whether Agent Substrate holds no session and no template of
    /// `agent`, as lists taken under the agent's lock read it.
    async fn nothing_left(&self, agent: &DriverFile) -> Result<bool, Error> {
        let _held = self.lock(&agent.agent).await;
        self.leadership.require()?;
        let actors = self.control.list_actors(&self.atespace).await?;
        if actors.iter().any(|a| is_session_of(&agent.agent, a.name())) {
            return Ok(false);
        }
        let templates = self.control.list_templates(&self.atespace).await?;
        Ok(!templates.iter().any(|t| self.ours(agent, t)))
    }

    /// What this replica ended and deleted of the retiring agents in the
    /// present term: what was kept in an earlier term is dropped.
    fn retired(&self) -> std::sync::MutexGuard<'_, RetiredIn> {
        let term = self.leadership.term();
        let mut retired = self.retired.lock().unwrap_or_else(|e| e.into_inner());
        if retired.term != term {
            *retired = RetiredIn {
                term,
                agents: BTreeMap::new(),
            };
        }
        retired
    }

    /// Whether `t` is a template of `agent` in the team's atespace.
    fn ours(&self, agent: &DriverFile, t: &ate::ActorTemplate) -> bool {
        t.metadata
            .as_ref()
            .is_some_and(|m| m.atespace == self.atespace && is_template_of(&agent.agent, &m.name))
    }

    /// Deletes the templates of `agent` that no actor names and, unless
    /// `retiring`, that the file does not name: [`Driver::versions_pass`].
    async fn delete_unused(
        &self,
        agent: &DriverFile,
        actors: &[ate::Actor],
        templates: &[ate::ActorTemplate],
        retiring: bool,
    ) -> Result<Vec<String>, Error> {
        if !retiring && (!agent.stray.is_empty() || agent.versions.iter().any(|v| v.name.is_none()))
        {
            return Ok(Vec::new());
        }
        let held: BTreeSet<&str> = agent
            .versions
            .iter()
            .filter_map(|v| v.name.as_deref())
            .collect();
        let unused: Vec<&str> = templates
            .iter()
            .filter(|t| self.ours(agent, t))
            .map(template_name)
            .filter(|name| retiring || !held.contains(name))
            .filter(|name| !actors.iter().any(|a| a.template() == *name))
            .take(TEMPLATE_DELETES_A_PASS)
            .collect();
        let mut deleted = Vec::new();
        for name in unused {
            if self.delete_unused_template(agent, name, retiring).await? {
                deleted.push(name.to_owned());
            }
        }
        Ok(deleted)
    }

    /// Deletes the template `name` of `agent` under the agent's lock, once
    /// a fresh list finds no actor on it and a read finds it there. Whether
    /// it was deleted now.
    async fn delete_unused_template(
        &self,
        agent: &DriverFile,
        name: &str,
        retiring: bool,
    ) -> Result<bool, Error> {
        let _held = self.lock(&agent.agent).await;
        self.leadership.require()?;
        let actors = self.control.list_actors(&self.atespace).await?;
        if actors.iter().any(|a| a.template() == name) {
            return Ok(false);
        }
        match self.control.get_template(&self.atespace, name).await {
            Ok(_) => {}
            Err(ControlError::NotFound(_)) => return Ok(false),
            Err(e) => return Err(e.into()),
        }
        self.leadership.require()?;
        match self.control.delete_template(&self.atespace, name).await {
            Ok(_) => {
                self.refused_templates().remove(name);
                let said = if retiring {
                    format!(
                        "deleted template {name}: agent {} is retiring and no session is left",
                        agent.agent
                    )
                } else {
                    format!(
                        "deleted template {name} of agent {}: its file names it no longer and no session is on it",
                        agent.agent
                    )
                };
                eprintln!("tenir session-driver: {said}");
                self.note(agent.agent.as_str(), Reason::TemplateDeleted, said);
                Ok(true)
            }
            Err(ControlError::NotFound(_)) => Ok(false),
            // Agent Substrate refuses it, as for a template it holds an
            // actor on: kept, said, and a later pass looks again.
            Err(ControlError::FailedPrecondition(message)) => {
                let said = format!(
                    "kept template {name} of agent {}: Agent Substrate refused its delete ({message}); a later pass looks again",
                    agent.agent
                );
                eprintln!("tenir session-driver: {said}");
                self.note(agent.agent.as_str(), Reason::TemplateKept, said);
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }
}

impl<L: Lease> Driver<L> {
    /// Deletes the template `name` of `agent`, an agent that no ConfigMap
    /// names any more (a trial's draft version, or an agent whose file was
    /// taken away), in `term`, the term of the pass that found it so: under
    /// the agent's lock, once the files a pass served last still name no
    /// such agent, a fresh list finds no actor on it, and a read finds it
    /// there. Whether it was deleted now.
    ///
    /// Nothing can be put on it meanwhile: an open of a new session and a
    /// move of a session of `agent` take the same lock, and under it each is
    /// refused while no file served names the agent. A session left on the
    /// template keeps it; this ends no session.
    ///
    /// The agent's ConfigMap is gone, so the delete is said in the log and
    /// in a `TemplateDeleted` Event on the driver's Lease, one series for
    /// each template; a delete Agent Substrate refuses is a `TemplateKept`
    /// Event there, and a later pass looks again.
    pub async fn delete_left_template(
        &self,
        agent: &Name,
        name: &str,
        term: u64,
    ) -> Result<bool, Error> {
        let _held = self.lock(agent).await;
        self.require_in(term)?;
        if self.files_held().files.contains_key(agent) {
            return Ok(false);
        }
        let actors = self.control.list_actors(&self.atespace).await?;
        if actors.iter().any(|a| a.template() == name) {
            return Ok(false);
        }
        match self.control.get_template(&self.atespace, name).await {
            Ok(_) => {}
            Err(ControlError::NotFound(_)) => return Ok(false),
            Err(e) => return Err(e.into()),
        }
        self.require_in(term)?;
        let said = |reason: Reason, said: String| {
            eprintln!("tenir session-driver: {said}");
            if let Some(events) = &self.events {
                events.record_of(events.lease(), reason, name, said);
            }
        };
        match self.control.delete_template(&self.atespace, name).await {
            Ok(_) => {
                self.refused_templates().remove(name);
                said(
                    Reason::TemplateDeleted,
                    format!(
                        "deleted template {name} of agent {agent}: no ConfigMap names the agent any more, and no session is on the template"
                    ),
                );
                Ok(true)
            }
            Err(ControlError::NotFound(_)) => Ok(false),
            Err(ControlError::FailedPrecondition(message)) => {
                said(
                    Reason::TemplateKept,
                    format!(
                        "kept template {name} of agent {agent}, which no ConfigMap names any more: Agent Substrate refused its delete ({message}); a later pass looks again"
                    ),
                );
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }
}

/// The version a session `actor` of `agent` moves to: the one the file
/// marks "move everyone", when it can be used, for a serving session of an
/// agent that is not retiring. The mark holds for the version it names: a
/// file that names another version for new sessions without the mark
/// moves nobody. A candidate session is never moved.
fn move_target<'a>(agent: &'a DriverFile, actor: &str) -> Option<&'a VersionTemplate> {
    if agent.retire || kind_of(&agent.agent, actor) != Some(Kind::Serving) {
        return None;
    }
    agent.usable(agent.settings.move_everyone.as_ref()?)
}

/// A template's name, as Agent Substrate holds it.
fn template_name(t: &ate::ActorTemplate) -> &str {
    t.metadata.as_ref().map_or("", |m| m.name.as_str())
}

/// Whether `name` is the name of a template of `agent`, as the renderer
/// names one: exactly `<agent>-` and [`TEMPLATE_HASH_DIGITS`] lowercase hex
/// digits. So an agent whose name starts with another's (`notes` and
/// `notes-a`) never takes the other's templates.
pub fn is_template_of(agent: &Name, name: &str) -> bool {
    name.strip_prefix(agent.as_str())
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|hex| {
            hex.len() == TEMPLATE_HASH_DIGITS
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

/// Whether `agent`, holding `held`, may have one session more of `kind`:
/// `sessions.max` bounds the sessions that exist, which
/// only an end or an expiry frees. Serving sessions count alone, since
/// candidate sessions do not count towards it; candidate
/// sessions are bounded apart, by the same number of their own, so that no
/// caller makes them without bound (the design is silent on it), and they
/// go after 10 idle minutes.
///
/// `atOnce` bounds the sessions that **run**, serving and candidate
/// together, and a new session starts suspended: the door's server holds
/// that bound when a request would resume a session, and makes room by
/// suspending the quietest running one ([`crate::door`]).
fn bounds(agent: &DriverFile, kind: Kind, held: Held) -> Result<(), OpenError> {
    let bound = |n: u32| usize::try_from(n).unwrap_or(usize::MAX);
    let max = agent.settings.sessions.max;
    let of_kind = match kind {
        Kind::Serving => held.serving,
        Kind::Candidate => held.candidate,
    };
    if of_kind >= bound(max) {
        return Err(OpenError::Full {
            agent: agent.agent.as_str().to_owned(),
            max,
        });
    }
    Ok(())
}

/// `actor`, unless Substrate is deleting it: a session being deleted is
/// neither found nor opened, and a request for it tries again later.
fn not_deleting(actor: ate::Actor) -> Result<ate::Actor, Error> {
    if actor.state() == ate::ActorState::Deleting {
        return Err(Error::Deleting {
            actor: actor.name().to_owned(),
        });
    }
    Ok(actor)
}

/// Whether a session is between two states: a later pass looks again.
fn between(state: ate::ActorState) -> bool {
    matches!(
        state,
        ate::ActorState::Suspending | ate::ActorState::Resuming | ate::ActorState::Reverting
    )
}

/// A crashed session's report.
fn crashed(actor: ate::Actor) -> Suspended {
    let message = actor.crash_message().unwrap_or_default().to_owned();
    Suspended::Crashed { actor, message }
}

/// Whether Agent Substrate holds a durable snapshot of `actor`, one whose
/// upload is complete: what a revert goes back to.
fn has_durable_save(actor: &ate::Actor) -> bool {
    actor.status.as_ref().is_some_and(|s| {
        s.snapshots.iter().any(|snapshot| {
            snapshot
                .durable_snapshot
                .as_ref()
                .is_some_and(|d| d.state == ate::SnapshotStorageState::Completed as i32)
        })
    })
}

/// Whether a session never ran: suspended, with no snapshot and no
/// generation assigned. Its actor holds nothing of a caller's, so a session
/// half made can be removed.
fn never_ran(actor: &ate::Actor) -> bool {
    actor.state() == ate::ActorState::Suspended
        && actor
            .status
            .as_ref()
            .is_none_or(|s| s.snapshots.is_empty() && s.last_assigned_generation == 0)
}

/// Whether Substrate refused what it was asked for good, rather than not
/// answering.
fn refused(e: &Error) -> bool {
    matches!(
        e,
        Error::Substrate(ControlError::Invalid(_) | ControlError::FailedPrecondition(_))
    )
}

/// Whether two lists of egress rules are the same set: the
/// proto calls rules, and each rule's hostnames, ports and audiences, sets,
/// and Substrate does not keep their order.
pub fn same_rules(a: &[ate::EgressRule], b: &[ate::EgressRule]) -> bool {
    fn set(rules: &[ate::EgressRule]) -> BTreeSet<Vec<u8>> {
        rules.iter().map(|r| normal(r).encode_to_vec()).collect()
    }
    set(a) == set(b)
}

/// A rule with every set in it sorted and without repeats.
fn normal(rule: &ate::EgressRule) -> ate::EgressRule {
    fn sorted<T: Ord + Clone>(v: &[T]) -> Vec<T> {
        let mut v = v.to_vec();
        v.sort();
        v.dedup();
        v
    }
    fn ports(p: &Option<ate::Ports>) -> Option<ate::Ports> {
        p.as_ref().map(|p| ate::Ports {
            all: p.all,
            numbers: sorted(&p.numbers),
        })
    }
    fn effects(e: &Option<ate::HttpRuleEffects>) -> Option<ate::HttpRuleEffects> {
        e.as_ref().map(|e| {
            let mut headers: Vec<ate::CredentialHeader> = e
                .replace_headers
                .iter()
                .map(|h| {
                    let mut h = h.clone();
                    if let Some(jwt) = &mut h.actor_jwt {
                        jwt.audiences = sorted(&jwt.audiences);
                    }
                    h
                })
                .collect();
            headers.sort_by_key(|h| h.encode_to_vec());
            ate::HttpRuleEffects {
                replace_headers: headers,
            }
        })
    }
    ate::EgressRule {
        http: rule.http.as_ref().map(|r| ate::HttpRule {
            hostnames: sorted(&r.hostnames),
            ports: ports(&r.ports),
            effects: effects(&r.effects),
        }),
        https: rule.https.as_ref().map(|r| ate::HttpsRule {
            hostnames: sorted(&r.hostnames),
            ports: ports(&r.ports),
            effects: effects(&r.effects),
        }),
        tls_passthrough: rule
            .tls_passthrough
            .as_ref()
            .map(|r| ate::TlsPassthroughRule {
                hostnames: sorted(&r.hostnames),
                ports: ports(&r.ports),
            }),
    }
}

/// A time of Substrate's.
fn time(t: &prost_types::Timestamp) -> Option<SystemTime> {
    let seconds = u64::try_from(t.seconds).ok()?;
    let nanos = u32::try_from(t.nanos).ok()?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::new(seconds, nanos))
}

impl<L: Lease> Driver<L> {
    /// How `session` is suspended for `why`: as [`durability_for`] says
    /// from the file, and synchronously when Substrate holds the session's
    /// template with other content than the file's, or cannot say what it
    /// holds.
    async fn durability(
        &self,
        agent: &DriverFile,
        session: &ate::Actor,
        why: SuspendFor,
    ) -> Durability {
        let durability = durability_for(agent, session, why);
        if durability == Durability::Synchronous {
            return durability;
        }
        let Some(t) = version_of(agent, session) else {
            return Durability::Synchronous;
        };
        let Ok(want) = convert::template(&t.template) else {
            return Durability::Synchronous;
        };
        match self.control.get_template(&self.atespace, &t.name).await {
            Ok(held) if convert::differs(&want, &held).is_none() => durability,
            _ => Durability::Synchronous,
        }
    }
}

/// Where `t` disagrees with its version's entry in `settings.versions`: the
/// image, the kept directories in the order of their paths, the ready path,
/// and the CPU and memory limits. The environment is not in the
/// entry, so it is not compared.
fn not_as_settings(settings: &SessionVersion, t: &VersionTemplate) -> Vec<Warning> {
    use tenir_record::agent::template::{cpu_millicores, memory_bytes};

    let mut warnings = Vec::new();
    let container = t.template.containers.first();
    let image = container.map(|c| c.image.as_str());
    if image != Some(settings.image.as_str()) {
        warnings.push(Warning::NotAsSettings {
            what: format!("runs the image {}", image.unwrap_or("of no container")),
        });
    }
    let ready = container.map(|c| c.wakeup_probe.http_get.path.as_str());
    if ready != settings.ready.as_ref().map(|r| r.as_str()) {
        warnings.push(Warning::NotAsSettings {
            what: format!(
                "answers ready on {}",
                ready.unwrap_or("no path, having no container")
            ),
        });
    }
    let limits = &t.template.resources.limits;
    if cpu_millicores(&settings.cpu).ok() != Some(limits.cpu_millicores) {
        warnings.push(Warning::NotAsSettings {
            what: format!("has a CPU limit of {}m", limits.cpu_millicores),
        });
    }
    if memory_bytes(&settings.memory).ok() != Some(limits.memory_bytes) {
        warnings.push(Warning::NotAsSettings {
            what: format!("has a memory limit of {} bytes", limits.memory_bytes),
        });
    }
    let mut kept: Vec<&str> = settings.files.iter().map(|f| f.as_str()).collect();
    kept.sort_unstable();
    if kept.is_empty() {
        kept.push(SESSION_DIR);
    }
    let paths = t.template.durable_paths();
    if paths != kept {
        warnings.push(Warning::NotAsSettings {
            what: format!("keeps {paths:?}"),
        });
    }
    warnings
}

/// The version of `session`: the usable template of the file that the
/// session's actor names. None when the file names no usable template of
/// that name, for a version it no longer holds or one it cannot use.
pub fn version_of<'a>(agent: &'a DriverFile, session: &ate::Actor) -> Option<&'a VersionTemplate> {
    agent
        .versions
        .iter()
        .filter_map(|v| v.template.as_ref().ok())
        .find(|t| t.name == session.template())
}

/// How `session` is suspended for `why`, from the file alone: the one
/// place that decides.
///
/// | Why | Keeps files | Keeps none, a serving session | Keeps none, a candidate session |
/// | --- | --- | --- | --- |
/// | [`SuspendFor::Idle`] | synchronously | asynchronously | synchronously |
/// | [`SuspendFor::Room`] | synchronously | asynchronously | synchronously |
/// | [`SuspendFor::Save`] | synchronously | synchronously | synchronously |
/// | [`SuspendFor::Draining`] | synchronously | synchronously | synchronously |
/// | [`SuspendFor::Scenario`] | synchronously | synchronously | synchronously |
///
/// A candidate session is suspended synchronously for every reason: a
/// scenario's suspend call answers that a candidate session suspended
/// already has its last save in storage, and that is true only when every
/// suspend of it waited for storage. Candidate sessions are few and short
/// lived, so the wait costs little. A session whose version is not known
/// is suspended synchronously. The driver also asks Substrate what it
/// holds before it suspends asynchronously.
pub fn durability_for(agent: &DriverFile, session: &ate::Actor, why: SuspendFor) -> Durability {
    let candidate = crate::names::agent_of(session.name())
        .is_some_and(|(_, kind)| kind == crate::names::Kind::Candidate);
    match why {
        SuspendFor::Save | SuspendFor::Draining | SuspendFor::Scenario => Durability::Synchronous,
        SuspendFor::Idle | SuspendFor::Room if candidate => Durability::Synchronous,
        SuspendFor::Idle | SuspendFor::Room => match version_of(agent, session) {
            Some(t) if !keeps_files(&t.template) => Durability::Asynchronous,
            _ => Durability::Synchronous,
        },
    }
}

/// Whether a template keeps files: a durable directory other than the empty
/// one that a template of an agent without kept files has.
pub fn keeps_files(t: &ActorTemplate) -> bool {
    t.durable_paths() != [SESSION_DIR]
}

pub(crate) fn state_text(state: ate::ActorState) -> String {
    state
        .as_str_name()
        .trim_start_matches("ACTOR_STATE_")
        .to_ascii_lowercase()
}

#[cfg(test)]
pub(crate) mod tests;

#[cfg(test)]
mod safety;

#[cfg(test)]
mod versions;
