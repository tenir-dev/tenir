// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the door's server does to a session's life, from what it counts of the
//! requests in flight and what it knows of each session ([`super::life`]):
//!
//! | When | What it does | What a caller sees |
//! | --- | --- | --- |
//! | A session has had no request in flight for `suspendAfter` | Suspends it, synchronously when the agent keeps files ([`Door::sweep`]) | Nothing; the next request resumes it |
//! | A session has run for `saveEvery` | Suspends it synchronously at its first moment with no request in flight: when its last request's log line comes, or at a sweep | One resume, at the next request |
//! | A session has had no request for `sessions.expireAfter` (a candidate session for 10 minutes) | Deletes it with its files, while Agent Substrate reads it suspended or crashed | A new, empty session if the caller comes back |
//! | `DELETE …/_tenir/session` | Ends the caller's own session, whatever its state | 204; then a new, empty session under the same name |
//! | A request needs a place to run and the agent runs `atOnce` sessions | Suspends the running session quiet longest with no request in flight, waits for the suspend, then lets the request in; one place for one session, however many of its requests come at once | The answer, later by the save; 503 with `Retry-After` when none can be suspended, or when the suspend outlasts [`super::WAIT_MOST`] (the place it frees is then held for the retry, [`super::HOLD_FOR`] at most) |
//! | A request for a session with a suspend under way | Waits for the suspend to end, up to [`super::WAIT_MOST`] from the question's arrival, then lets the request in, and the router resumes the session; the session keeps its place through the suspend, for [`super::HOLD_FOR`] at most | Nothing at an idle suspend, one resume at a save; 503 with `Retry-After` past the wait |
//! | A request for a session with an end under way | Lets nothing in | 503 with `Retry-After` |
//! | A session Agent Substrate reads crashed | Reverts it to its last durable save, and the request waits for the revert; with no durable save, or a crash after three restores within ten minutes (one while the replica has led for less), lets nothing in and gives back its place | The answer, with `Tenir-Session-Restored` until the next save; else 503 with a fixed sentence: end the session |
//! | A session on a worker whose pod is marked for deletion | Suspends it synchronously at its first moment without a request in flight, 2 minutes after the mark at the latest (`Door::drain`) | A request meanwhile waits up to 2 s, then 503 with `Retry-After`; the next resumes it on another worker |
//! | The door's log shows Agent Substrate's router's own `503 … connection termination` for two requests of a session in a row, a second or more apart, and no answer of the agent's own process between, while the session reads `RUNNING` | Reverts it to its last durable save after [`super::DEAD_LINES_LATE`], unless the driver's own suspend, revert, end or open of the session, or a change of leader, may have cut the requests, or a late line shows an answer of the agent's own; past the bound on reverts, or with no durable save, nothing (the module `door`, "A dead process"). From the first counted 503 until its process answers again, the line is forgotten or the revert is over, no save at `saveEvery` and no idle suspend | The router's 503 for those two, and for a request let in during the wait; a request after it waits for the revert and resumes the session at its last save, with `Tenir-Session-Restored` until the next save |
//! | The door's log shows any other 503 for a session, an agent's own among them | Nothing | The 503 |
//! | The agent's file marks a version "move everyone" | Moves each serving session on another version to it: in the same act as its suspend or revert, or at a sweep for a session suspended already, [`super::MOVES_AT_ONCE`] a sweep at most; a session that runs moves at its next suspend; a move that fails is asked again after a failed suspend's wait | A request during the move waits for it, as during a suspend, then resumes the session on the marked version with what it kept |
//!
//! **What "in flight" is.** A request counts from the moment this server
//! lets it in, under the lock that also marks a suspend, until its access-log
//! line comes, or the agent's answer limit and [`super::LOG_SLACK`] pass.
//! So a suspend never starts while a request it would cut is counted (a
//! suspend cuts a request in flight, as seen on a cluster), and the request that arrives
//! during a suspend waits until the suspend's call has returned and what
//! came of it is kept, before it is let in and counted.
//! A session's quiet time counts from when its last answer ended, by its
//! log line's own times, not from when the line came: the door sends its
//! lines in batches, a second apart and from each door pod on its own timer,
//! so they come late and in any order. Until a request's line comes it is
//! counted in flight, so for up to a second after an answer its session is
//! no victim, and a question that needs a place then may be refused 503
//! with `Retry-After`.
//!
//! **Why a request let in after a suspend keeps the save.** It reaches the
//! router only once Agent Substrate has answered the suspend. A save is a
//! synchronous suspend, which Agent Substrate answers once the snapshot is
//! made (on a cluster, 0.5 to 1.3 s with 100 MB, read back with the same hash after
//! the resume). So the router resumes the session from that snapshot, and
//! the request cannot cut the save it waited for. The wait is bounded by
//! [`super::WAIT_MOST`], a second under the door's deadline for the
//! driver's answer, so the caller gets "try again later" with
//! `Retry-After`, not the door's bare 503; a suspend that outlasts it goes
//! on.
//!
//! **What it cannot count.** The requests the other replica let in before
//! this one started to act: their log lines may go nowhere. So for the
//! agent's answer limit and [`super::LOG_SLACK`] after this replica starts
//! to act (`Door::settled`), it suspends no session of that agent, for no
//! reason, and a request that needs a place when none is free is refused.
//! Nor can it count a request's upload once the answer limit has passed: a
//! request that is still uploading its body when its answer limit and
//! [`super::LOG_SLACK`] have passed is no longer counted.

use std::sync::Arc;
use std::time::SystemTime;

use futures::StreamExt;
use tenir_record::Name;
use tenir_record::agent::{ANSWER_LIMIT_SECONDS, DriverFile};
use tenir_substrate::control::{ActorExt, ate};
use tokio::time::{Duration, Instant};

#[cfg(doc)]
use super::LOG_SLACK;
use super::life::{Busy, Left, Restored};
use super::{DEAD_LINES_LATE, Door, Flight, Refused, SWEEP_IN_FLIGHT, Sentence, lock};
use crate::ask::{Ask, OpenError, Route};
use crate::driver::{
    Deleted, EndFor, Ended, Move, RevertFor, Reverted, Seen, SuspendFor, Suspended,
};
use crate::leader::Lease;
use crate::names::{Kind, agent_of};

/// A suspend or an end marked under way for a session: the mark goes when
/// it is released, under the lock that keeps what came of the work, or when
/// this is dropped, whatever became of the work, a dropped future included.
/// Never dropped with the server's lock held.
pub(super) struct Marked<L> {
    door: Door<L>,
    actor: String,
    /// The session whose place this suspend makes, if it makes one.
    room_for: Option<String>,
    /// Why this session made the room, for the log: how long it had been
    /// quiet, and what the agent's other running sessions were doing.
    room_why: String,
    /// Whether the marks are gone already.
    released: bool,
}

/// What came of a suspend the server asked ([`Door::suspend_marked_said`]).
#[derive(Debug)]
pub(super) enum SuspendSaid {
    /// Agent Substrate reads the session in this state after the suspend:
    /// suspended by this call, or read suspended already, when no call was
    /// made.
    Done(ate::ActorState),
    /// Agent Substrate reads the session crashed.
    Crashed,
    /// No suspend: the session is between two states. It keeps its place.
    Later,
    /// No suspend: the call failed, with this error. It keeps its place.
    Failed(crate::Error),
}

impl SuspendSaid {
    /// Whether the session's place is free now.
    fn freed(&self) -> bool {
        !matches!(self, SuspendSaid::Later | SuspendSaid::Failed(_))
    }
}

impl<L> Marked<L> {
    /// Drops the marks, with the lock held: in the same step as what came
    /// of the work is kept, so that no question finds the one without the
    /// other. The questions that wait are told when this is dropped.
    fn release(&mut self, flight: &mut Flight) {
        if std::mem::replace(&mut self.released, true) {
            return;
        }
        flight.life.busy.remove(&self.actor);
        if let Some(waiting) = &self.room_for
            && flight.life.making.get(waiting) == Some(&self.actor)
        {
            flight.life.making.remove(waiting);
        }
    }
}

impl<L> Drop for Marked<L> {
    fn drop(&mut self) {
        if !self.released {
            let inner = Arc::clone(&self.door.inner);
            let mut flight = lock(&inner.flight);
            self.release(&mut flight);
        }
        // The questions that wait for this suspend or end look again.
        self.door.inner.changed.notify_waiters();
    }
}

/// A question counted as waiting for its session's suspend, under the lock
/// that found the suspend under way, until this is dropped: its session
/// keeps its place through the suspend. Never dropped with the server's
/// lock held.
pub(super) struct Waiting<L> {
    door: Door<L>,
    actor: String,
}

impl<L> Drop for Waiting<L> {
    fn drop(&mut self) {
        let mut flight = lock(&self.door.inner.flight);
        if let Some(n) = flight.life.waiting.get_mut(&self.actor) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                flight.life.waiting.remove(&self.actor);
            }
        }
    }
}

/// What a question for a session may do now, by what the server knows of
/// its life.
enum Place {
    /// Refused.
    No(Refused),
    /// The session runs, or a place is free for it.
    Free,
    /// Its place waits for a suspend under way: of the session itself, or
    /// of the one that makes it room.
    Wait,
    /// It runs only if a running session is suspended to make it room.
    Room,
    /// Agent Substrate reads it crashed, and no revert of it is under way:
    /// one is started, and the question waits for it.
    Revert,
}

/// What a question that needs a place does next, once the lock is dropped.
enum Next<L> {
    /// Waits for the suspend that makes this session's room, marked.
    Room(String, Marked<L>),
    /// Waits for what holds its place.
    Wait(Waiting<L>),
    /// Is refused: what the agent's running sessions are doing, for the log.
    Refuse(String),
}

/// What one sweep did, for a test and a log line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Swept {
    /// The sessions suspended, and why.
    pub suspended: Vec<(String, SuspendFor)>,
    /// The sessions deleted for their expiry.
    pub expired: Vec<String>,
    /// The suspended sessions moved to the version marked "move everyone".
    pub moved: Vec<String>,
}

/// One piece of a sweep's work.
enum Work<L> {
    Suspend(Arc<DriverFile>, String, SuspendFor, Marked<L>),
    Expire(Arc<DriverFile>, String, Marked<L>),
    Revert(Arc<DriverFile>, String, Marked<L>),
    Move(Arc<DriverFile>, String, Marked<L>),
}

impl<L: Lease> Door<L> {
    /// How long a request of `file`'s agent is counted in flight at most:
    /// its answer limit, at most the door's, and the time its log line
    /// takes ([`LOG_SLACK`], or less in a test).
    pub(super) fn limit_of(&self, file: &DriverFile) -> Duration {
        Duration::from_secs(match file.settings.answer_within.seconds() {
            0 => ANSWER_LIMIT_SECONDS,
            s => s.min(ANSWER_LIMIT_SECONDS),
        }) + *lock(&self.inner.slack)
    }

    /// Marks `actor` busy with `what`, with the lock held.
    fn mark(&self, flight: &mut Flight, actor: &str, what: Busy) -> Marked<L> {
        flight.life.busy.insert(actor.to_owned(), what);
        Marked {
            door: self.clone(),
            actor: actor.to_owned(),
            room_for: None,
            room_why: String::new(),
            released: false,
        }
    }

    /// Counts a question for `actor` waiting for what holds its place, with
    /// the lock held.
    fn waiting(&self, flight: &mut Flight, actor: &str) -> Waiting<L> {
        *flight.life.waiting.entry(actor.to_owned()).or_default() += 1;
        Waiting {
            door: self.clone(),
            actor: actor.to_owned(),
        }
    }

    /// How long a place freed by a suspend is held ([`super::HOLD_FOR`]).
    fn hold(&self) -> Duration {
        *lock(&self.inner.hold)
    }

    /// Marks `victim` being suspended to make room for `waiting`, with the
    /// lock held: until the mark goes, every other question for `waiting`
    /// waits for this suspend instead of making room of its own. `why` is
    /// said in the suspend's log line.
    fn mark_room(
        &self,
        flight: &mut Flight,
        victim: &str,
        waiting: &str,
        why: String,
    ) -> Marked<L> {
        flight
            .life
            .making
            .insert(waiting.to_owned(), victim.to_owned());
        let mut marked = self.mark(flight, victim, Busy::Suspending);
        marked.room_for = Some(waiting.to_owned());
        marked.room_why = why;
        marked
    }

    /// Waits until nothing under way holds `actor`'s place
    /// ([`Door::waits`]), until `deadline` at most: then a refusal that asks
    /// the caller to try again later. The question is counted waiting until
    /// this returns (`_waiting`).
    async fn wait_turn(
        &self,
        actor: &str,
        deadline: Instant,
        _waiting: Waiting<L>,
    ) -> Result<(), Refused> {
        loop {
            let notified = self.inner.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let waiting = {
                let flight = lock(&self.inner.flight);
                Self::waits(&flight, actor)
            };
            let Some(what) = waiting else {
                return Ok(());
            };
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return Err(Refused::fixed(
                    Sentence::Later,
                    format!(
                        "session {actor} waited for {what} until {} s after the question came, and it is still under way",
                        super::WAIT_MOST.as_secs()
                    ),
                ));
            }
        }
    }

    /// What `actor`'s place waits for, if anything: its own suspend, or the
    /// suspend that makes it room. An end is waited for by nobody.
    fn waits(flight: &Flight, actor: &str) -> Option<&'static str> {
        match flight.life.busy.get(actor) {
            Some(Busy::Suspending) => Some("its suspend"),
            Some(Busy::Reverting) => Some("its revert"),
            Some(Busy::Moving) => Some("its move"),
            _ if flight.life.making.contains_key(actor) => Some("the suspend that makes it room"),
            _ if flight.life.draining.contains_key(actor) => {
                Some("its suspend, since its worker is draining")
            }
            _ => None,
        }
    }

    /// What each running session of `file`'s agent is doing at `now`, as
    /// the server reckons it, for the log: why it is or is not a victim.
    fn running_said(&self, flight: &Flight, file: &DriverFile, now: Instant) -> String {
        let agent = file.agent.as_str();
        let life = &flight.life;
        let hold = self.hold();
        let mut said: Vec<String> = life
            .running
            .iter()
            .filter(|(actor, _)| agent_of(actor).is_some_and(|(a, _)| a == agent))
            .map(|(actor, run)| {
                let what = match flight.actors.get(actor.as_str()) {
                    _ if life.busy.get(actor.as_str()) == Some(&Busy::Suspending) => {
                        "being suspended".to_owned()
                    }
                    _ if life.busy.get(actor.as_str()) == Some(&Busy::Ending) => {
                        "being ended".to_owned()
                    }
                    _ if life.busy.get(actor.as_str()) == Some(&Busy::Reverting) => {
                        "being reverted".to_owned()
                    }
                    _ if life.busy.get(actor.as_str()) == Some(&Busy::Moving) => {
                        "being moved".to_owned()
                    }
                    _ if life.crashed.contains_key(actor.as_str()) => "crashed".to_owned(),
                    _ if life.held_for(actor, now, hold) => {
                        "its place held for its return".to_owned()
                    }
                    _ if life.backing_off(actor, now) => {
                        "after a failed suspend, not asked again yet".to_owned()
                    }
                    Some((n, _)) if *n > 0 => format!("{n} request(s) in flight"),
                    _ => self.idle_since(flight, actor, run.seen).map_or_else(
                        || "a request in flight".to_owned(),
                        |since| {
                            format!(
                                "quiet {:.3} s",
                                now.saturating_duration_since(since).as_secs_f64()
                            )
                        },
                    ),
                };
                format!("{actor} {what}")
            })
            .collect();
        said.sort();
        let mut said = said.join(", ");
        if !self.settled(file, now) {
            said.push_str("; this replica has acted for less than the agent's answer limit");
        }
        said
    }

    /// Why the session quiet `quiet` makes room, for the suspend's log line.
    fn room_why(
        &self,
        flight: &Flight,
        file: &DriverFile,
        now: Instant,
        quiet: Duration,
    ) -> String {
        format!(
            "quiet {:.3} s as this server reckons it; the agent's running sessions then: {}",
            quiet.as_secs_f64(),
            self.running_said(flight, file, now)
        )
    }

    /// The refusal of a question for `actor`, a session of `file`'s agent
    /// that needs a place, when every place is taken and none can be made
    /// now; `running` says why, in the log.
    fn at_once_refusal(&self, file: &DriverFile, actor: &str, running: &str) -> Refused {
        eprintln!(
            "tenir session-driver: refused session {actor} a place to run: {} sessions of {} run, its atOnce, and none can be suspended now: {running}",
            file.settings.at_once,
            file.agent.as_str()
        );
        let e = OpenError::AtOnce {
            agent: file.agent.as_str().to_owned(),
            at_once: file.settings.at_once,
        };
        self.driver().note_refusal(&e);
        Refused::from(e)
    }

    /// The file of the agent `actor` is a session of.
    pub(super) fn file_of(&self, actor: &str) -> Option<Arc<DriverFile>> {
        let (agent, _) = agent_of(actor)?;
        self.inner.agents.agent(&Name::new(agent).ok()?)
    }

    /// Whether this replica has acted long enough to know every request in
    /// flight to `file`'s agent: the requests the other replica let in are
    /// over once their answer limit has passed.
    pub(super) fn settled(&self, file: &DriverFile, now: Instant) -> bool {
        self.driver()
            .leadership()
            .term_since()
            .is_some_and(|since| now.saturating_duration_since(since) >= self.limit_of(file))
    }

    /// Since when `actor`, running as `since_seen`, has had no request in
    /// flight, and never earlier than when it was first seen running or this
    /// replica started to act. `None` while a request is in flight.
    fn idle_since(&self, flight: &Flight, actor: &str, seen: Instant) -> Option<Instant> {
        let term = self.driver().leadership().term_since();
        let floor = term.map_or(seen, |t| t.max(seen));
        match flight.actors.get(actor) {
            Some((n, _)) if *n > 0 => None,
            Some((_, last)) => Some(floor.max(*last)),
            None => Some(floor),
        }
    }

    /// Why `actor` is to be suspended now, if it is: it
    /// runs, nothing is under way for it, it has no request in flight, this
    /// replica is settled, no 503 of the router's own is held for it
    /// ([`super::dead::Dead::held`]), and it has been idle for
    /// `suspendAfter` or run for `saveEvery`.
    fn due(
        &self,
        flight: &Flight,
        actor: &str,
        file: &DriverFile,
        now: Instant,
    ) -> Option<SuspendFor> {
        let life = &flight.life;
        if life.busy.contains_key(actor)
            || life.crashed.contains_key(actor)
            || life.draining.contains_key(actor)
            || life.backing_off(actor, now)
            || life.held_for(actor, now, self.hold())
            || lock(&self.inner.dead).held(actor, now)
        {
            return None;
        }
        let run = life.running.get(actor)?;
        let idle_since = self.idle_since(flight, actor, run.seen)?;
        if !self.settled(file, now) {
            return None;
        }
        let at_least = |d: &tenir_record::values::Duration, from: Instant| {
            now.saturating_duration_since(from) >= Duration::from_secs(d.seconds())
        };
        if at_least(&file.settings.suspend_after, idle_since) {
            Some(SuspendFor::Idle)
        } else if file
            .settings
            .save_every
            .as_ref()
            .is_some_and(|every| at_least(every, run.since))
        {
            Some(SuspendFor::Save)
        } else {
            None
        }
    }

    /// The sessions among `quiet`, which just had their last request end,
    /// that are due a suspend: each marked, to be suspended by the caller
    /// once the lock is dropped.
    pub(super) fn due_saves(
        &self,
        flight: &mut Flight,
        quiet: &[String],
        now: Instant,
    ) -> Vec<(Arc<DriverFile>, String, Marked<L>)> {
        if !self.acting() || !flight.life.knows(self.driver().leadership().term()) {
            return Vec::new();
        }
        let mut due = Vec::new();
        for actor in quiet {
            let Some(file) = self.file_of(actor) else {
                continue;
            };
            if self.due(flight, actor, &file, now) == Some(SuspendFor::Save) {
                let marked = self.mark(flight, actor, Busy::Suspending);
                due.push((file, actor.clone(), marked));
            }
        }
        due
    }

    /// The running session of `file`'s agent that has been quiet longest,
    /// with no request in flight, nothing under way and no place held for
    /// it: the one that makes room, and how long it has
    /// been quiet. None while this replica is not settled. A session on a
    /// draining worker is none: its own suspend is coming, and one more
    /// beside the worker's [`super::DRAIN_AT_ONCE`] would load the node the
    /// cap spares. Nor is a session reserved to make room for another than
    /// `asking`.
    fn victim(
        &self,
        flight: &Flight,
        file: &DriverFile,
        asking: &str,
        now: Instant,
    ) -> Option<(String, Duration)> {
        if !self.settled(file, now) {
            return None;
        }
        let agent = file.agent.as_str();
        let life = &flight.life;
        let hold = self.hold();
        life.running
            .iter()
            .filter(|(actor, _)| agent_of(actor).is_some_and(|(a, _)| a == agent))
            .filter(|(actor, _)| {
                !life.busy.contains_key(*actor)
                    && !life.crashed.contains_key(*actor)
                    && !life.draining.contains_key(*actor)
                    && !life.backing_off(actor, now)
                    && !life.held_for(actor, now, hold)
                    && !life.reserved_for_other(actor, asking)
            })
            .filter_map(|(actor, run)| {
                self.idle_since(flight, actor, run.seen)
                    .map(|since| (since, actor))
            })
            .min()
            .map(|(since, actor)| (actor.clone(), now.saturating_duration_since(since)))
    }

    /// Makes sure the server's memory of the sessions' life holds a list of
    /// the present term: the first question or sweep of a term lists the
    /// team's actors once.
    pub(super) async fn ensure_listed(&self) -> Result<(), Refused> {
        let term = self.driver().leadership().term();
        if lock(&self.inner.flight).life.knows(term) {
            return Ok(());
        }
        let _listing = self.inner.listing.lock().await;
        if lock(&self.inner.flight)
            .life
            .knows(self.driver().leadership().term())
        {
            return Ok(());
        }
        let stamp = self.driver().count_stamp();
        let actors = self.driver().actors().await.map_err(|e| {
            Refused::fixed(Sentence::Later, format!("listing the team's actors: {e}"))
        })?;
        self.driver().recount(stamp, &actors);
        let seen: Vec<Seen> = actors
            .iter()
            .filter(|a| a.state() != ate::ActorState::Deleting)
            .map(Seen::of)
            .collect();
        let term = self.driver().leadership().term();
        let since = stamp_at(&stamp);
        let kept = lock(&self.inner.flight).life_listed(term, since, &seen, |actor| {
            self.driver().revert_unanswered(actor)
        });
        super::say_kept(since, &kept);
        Ok(())
    }

    /// What the server knows of `actor`'s life, before any call for the
    /// request: a crashed session, one with an end under way, and an agent
    /// that runs all it may with none to suspend are refused; a session
    /// whose place waits for a suspend under way waits for it, until
    /// `deadline`. A session that needs room has the session whose suspend
    /// would make it reserved here, before its find and its open: of two
    /// new sessions that need the one place a suspend can free, the second
    /// finds no session to suspend and is refused before anything is opened
    /// for it. A reservation suspends nothing and keeps nothing waiting: a
    /// request of the reserved session is let in, which takes the
    /// reservation away. It is kept for the session it was made for, not
    /// for this question: a find or an open goes on when the door gives up
    /// the question, and the caller's retry finds the reservation its own.
    /// It goes when that session's place is looked at ([`Door::place`]),
    /// when its find or open fails (the task that runs them drops it), or
    /// [`super::HOLD_FOR`] after they ended, as a held place does: the time
    /// counts from the end of the find and the open, however long they
    /// took, and not from the question.
    pub(super) async fn before_find(
        &self,
        file: &DriverFile,
        actor: &str,
        deadline: Instant,
    ) -> Result<(), Refused> {
        self.ensure_listed().await?;
        let hold = self.hold();
        loop {
            let waiting = {
                let mut flight = lock(&self.inner.flight);
                let now = Instant::now();
                flight.life.give_up_held(now, hold);
                match self.place_of(&flight, file, actor) {
                    Place::No(refused) => return Err(refused),
                    Place::Free => return Ok(()),
                    // Its own, made for an earlier question of it.
                    Place::Room if flight.life.reserved.contains_key(actor) => return Ok(()),
                    Place::Room => match self.victim(&flight, file, actor, now) {
                        Some((victim, _)) => {
                            flight
                                .life
                                .reserved
                                .insert(actor.to_owned(), (victim, Some(now)));
                            return Ok(());
                        }
                        None => Err(self.running_said(&flight, file, now)),
                    },
                    Place::Wait => Ok(self.waiting(&mut flight, actor)),
                    Place::Revert => {
                        self.start_revert(&mut flight, file, actor);
                        Ok(self.waiting(&mut flight, actor))
                    }
                }
            };
            match waiting {
                Ok(waiting) => self.wait_turn(actor, deadline, waiting).await?,
                Err(running) => return Err(self.at_once_refusal(file, actor, &running)),
            }
        }
    }

    /// What a question for `actor` may do now ([`Place`]).
    fn place_of(&self, flight: &Flight, file: &DriverFile, actor: &str) -> Place {
        let life = &flight.life;
        if life.crashed.contains_key(actor) && !life.busy.contains_key(actor) {
            return match life.left.get(actor) {
                Some(Left::NoSave) => Place::No(Refused::fixed(
                    Sentence::Crashed,
                    format!(
                        "session {actor} is crashed, as Agent Substrate reads it, and Agent Substrate holds no durable save of it to go back to"
                    ),
                )),
                Some(Left::TooOften) => Place::No(Refused::fixed(
                    Sentence::CrashedOften,
                    format!(
                        "session {actor} is crashed, as Agent Substrate reads it, again after the restores the driver makes within {} minutes",
                        crate::driver::CRASH_WINDOW.as_secs() / 60
                    ),
                )),
                Some(Left::NotYet { until }) => {
                    let mut refused = Refused::fixed(
                        Sentence::RestoredLater,
                        format!(
                            "session {actor} is crashed, as Agent Substrate reads it, again after a restore, and this replica restores it in {} ms, once it has led alone for {} minutes or its own restores of it have left that window, whichever comes first",
                            until.saturating_duration_since(Instant::now()).as_millis(),
                            crate::driver::CRASH_WINDOW.as_secs() / 60
                        ),
                    );
                    refused.retry_after = Some(
                        until
                            .saturating_duration_since(Instant::now())
                            .as_secs()
                            .saturating_add(1),
                    );
                    Place::No(refused)
                }
                None if !self.acting() => Place::No(Refused::fixed(
                    Sentence::Later,
                    format!("session {actor} is crashed, and this replica does not act"),
                )),
                None => Place::Revert,
            };
        }
        if life.busy.get(actor) == Some(&Busy::Ending) {
            return Place::No(Refused::fixed(
                Sentence::Later,
                format!("session {actor} has an end under way"),
            ));
        }
        if Self::waits(flight, actor).is_some() {
            return Place::Wait;
        }
        if life.running.contains_key(actor) {
            return Place::Free;
        }
        let at_once = usize::try_from(file.settings.at_once).unwrap_or(usize::MAX);
        if life.running_of(file.agent.as_str()) < at_once {
            return Place::Free;
        }
        Place::Room
    }

    /// Gives `actor` a place to run and counts the request `request_id` in
    /// flight, in one step under the server's lock. When
    /// every place of the agent is taken, the quietest running session with
    /// no request in flight is suspended first, in a task of its own, and
    /// its place given; this is tried once. While a place is being made for
    /// `actor`, its other questions wait for that suspend, until `deadline`,
    /// and make no room of their own: one place for one session.
    ///
    /// The reservation [`Door::before_find`] made for `actor` is given back
    /// in the step that looks at the place again, and the session to suspend
    /// chosen anew in that same step, by the same rules: what the find and the open took meanwhile (a new term of the
    /// lease, a place freed, a request of the reserved session, a quieter
    /// session) counts, and nothing comes between. A request let in here
    /// takes away any reservation of its own session to make room for
    /// another: it is busy now.
    pub(super) async fn place(
        &self,
        file: &Arc<DriverFile>,
        actor: &str,
        request_id: &str,
        deadline: Instant,
    ) -> Result<(), Refused> {
        let limit = self.limit_of(file);
        let hold = self.hold();
        let mut made_room = false;
        loop {
            self.ensure_listed().await?;
            let room = {
                let mut flight = lock(&self.inner.flight);
                flight.life.reserved.remove(actor);
                let now = Instant::now();
                flight.life.give_up_held(now, hold);
                match self.place_of(&flight, file, actor) {
                    Place::No(refused) => return Err(refused),
                    Place::Free => {
                        if !flight.life.running.contains_key(actor) {
                            flight.life.resumed(actor, now);
                        }
                        // It came back for a place held for it.
                        flight.life.came_back(actor);
                        // Busy now: it makes room for no one.
                        flight.life.unreserve(actor);
                        if !request_id.is_empty() {
                            flight.start(request_id, actor, now, limit);
                        }
                        return Ok(());
                    }
                    Place::Wait => Next::Wait(self.waiting(&mut flight, actor)),
                    Place::Revert => {
                        self.start_revert(&mut flight, file, actor);
                        Next::Wait(self.waiting(&mut flight, actor))
                    }
                    Place::Room if made_room => {
                        return Err(Refused::fixed(
                            Sentence::Later,
                            "no place to run was left after a suspend".to_owned(),
                        ));
                    }
                    Place::Room => match self.victim(&flight, file, actor, now) {
                        Some((victim, quiet)) => {
                            let why = self.room_why(&flight, file, now, quiet);
                            let marked = self.mark_room(&mut flight, &victim, actor, why);
                            Next::Room(victim, marked)
                        }
                        None => Next::Refuse(self.running_said(&flight, file, now)),
                    },
                }
            };
            let (victim, marked) = match room {
                Next::Room(victim, marked) => (victim, marked),
                Next::Wait(waiting) => {
                    self.wait_turn(actor, deadline, waiting).await?;
                    continue;
                }
                Next::Refuse(running) => {
                    return Err(self.at_once_refusal(file, actor, &running));
                }
            };
            made_room = true;
            let door = self.clone();
            let file = file.clone();
            let making = victim.clone();
            let suspend = tokio::spawn(async move {
                door.suspend_marked(&file, &making, SuspendFor::Room, marked)
                    .await
            });
            // The suspend goes on past the wait, in its own task, and holds
            // the place it frees for this session: the caller's retry finds it.
            match tokio::time::timeout_at(deadline, suspend).await {
                Ok(Ok(true)) => {}
                Ok(_) => {
                    return Err(Refused::fixed(
                        Sentence::Later,
                        format!(
                            "session {victim}, which was to make room for {actor}, could not be suspended"
                        ),
                    ));
                }
                Err(_) => {
                    return Err(Refused::fixed(
                        Sentence::Later,
                        format!(
                            "session {victim}, which makes room for {actor}, was still being suspended {} s after the question came; the place it frees is held for {actor}",
                            super::WAIT_MOST.as_secs()
                        ),
                    ));
                }
            }
        }
    }

    /// Suspends `actor`, marked by `marked`, for `why`, and keeps what came
    /// of it: whether its place is free now, suspended or crashed.
    pub(super) async fn suspend_marked(
        &self,
        file: &DriverFile,
        actor: &str,
        why: SuspendFor,
        marked: Marked<L>,
    ) -> bool {
        self.suspend_marked_said(file, actor, why, marked)
            .await
            .freed()
    }

    /// [`Door::suspend_marked`], saying what came of the suspend: the state
    /// Agent Substrate answered it with, a crash, or no suspend.
    pub(super) async fn suspend_marked_said(
        &self,
        file: &DriverFile,
        actor: &str,
        why: SuspendFor,
        mut marked: Marked<L>,
    ) -> SuspendSaid {
        let started = Instant::now();
        let done = self.driver().suspend(file, actor, why).await;
        let took = started.elapsed();
        // What came of the suspend, the place it frees given, and the marks
        // dropped, in one step: no question finds the place free between.
        let freed = match done {
            Ok(Suspended::Done(suspended)) => {
                let saved = self.driver().last_save(actor);
                let mut flight = lock(&self.inner.flight);
                let now = Instant::now();
                flight.life.suspended(actor, now);
                // The template it is on now, a move in the same act
                // included.
                if let Some(seen) = flight.life.listed.get_mut(actor) {
                    seen.template = Some(suspended.template().to_owned());
                }
                // Saved again since its revert: its answers say no more.
                if let Some(restored) = flight.life.restored.get(actor)
                    && saved.is_some_and(|saved| saved >= restored.at)
                {
                    flight.life.restored.remove(actor);
                }
                if marked.room_for.is_none() && flight.life.waiting.contains_key(actor) {
                    // Requests wait for this idle suspend or save: their
                    // session keeps its place, and they see nothing.
                    flight.life.hold(actor, now);
                }
                self.hold_place(&mut flight, file, marked.room_for.as_deref(), now);
                marked.release(&mut flight);
                drop(flight);
                match &marked.room_for {
                    Some(room_for) => eprintln!(
                        "tenir session-driver: suspended session {actor} ({why:?}) to make room for {room_for} in {} ms; chosen {}",
                        took.as_millis(),
                        marked.room_why
                    ),
                    None => eprintln!(
                        "tenir session-driver: suspended session {actor} ({why:?}) in {} ms",
                        took.as_millis()
                    ),
                }
                SuspendSaid::Done(suspended.state())
            }
            Ok(Suspended::Crashed { .. }) => {
                let mut flight = lock(&self.inner.flight);
                let now = Instant::now();
                flight.life.crash(actor, now);
                self.hold_place(&mut flight, file, marked.room_for.as_deref(), now);
                marked.release(&mut flight);
                drop(flight);
                lock(&self.inner.known).sessions.remove(actor);
                eprintln!("tenir session-driver: session {actor} is crashed ({why:?})");
                SuspendSaid::Crashed
            }
            Ok(Suspended::Later { state }) => {
                let mut flight = lock(&self.inner.flight);
                flight.life.suspend_failed(actor, Instant::now());
                marked.release(&mut flight);
                drop(flight);
                eprintln!(
                    "tenir session-driver: session {actor} is {state}: its suspend ({why:?}) waits for a later look"
                );
                SuspendSaid::Later
            }
            Err(e) => {
                let mut flight = lock(&self.inner.flight);
                flight.life.suspend_failed(actor, Instant::now());
                marked.release(&mut flight);
                drop(flight);
                eprintln!("tenir session-driver: suspending session {actor} ({why:?}): {e}");
                SuspendSaid::Failed(e)
            }
        };
        drop(marked);
        freed
    }

    /// Moves `actor`, suspended and marked by `marked`, to the version its
    /// agent's file marks "move everyone" ([`crate::driver::Driver::move_everyone`]),
    /// and keeps what came of it. Whether it moved. A move that failed
    /// leaves the session suspended on its version, and is asked again
    /// after the wait a failed suspend waits.
    pub(super) async fn move_marked(
        &self,
        file: &DriverFile,
        actor: &str,
        mut marked: Marked<L>,
    ) -> bool {
        let done = self.driver().move_everyone(file, actor).await;
        let mut flight = lock(&self.inner.flight);
        let moved = match &done {
            Ok(Move::Moved { actor: now, .. }) => {
                if let Some(seen) = flight.life.listed.get_mut(actor) {
                    seen.template = Some(now.template().to_owned());
                }
                true
            }
            // Not known until the next list: no move is asked meanwhile.
            Ok(Move::Stays | Move::CannotMove) => {
                if let Some(seen) = flight.life.listed.get_mut(actor) {
                    seen.template = None;
                }
                false
            }
            Err(_) => {
                flight.life.suspend_failed(actor, Instant::now());
                false
            }
        };
        marked.release(&mut flight);
        drop(flight);
        if moved {
            // Found anew at its next request, on its new template.
            lock(&self.inner.known).sessions.remove(actor);
        }
        drop(marked);
        moved
    }

    /// Marks `actor`, which Agent Substrate reads crashed, being reverted,
    /// and starts the revert in a task of its own, with the lock held: the
    /// questions for it wait for the revert ([`super::WAIT_MOST`]), and the
    /// revert goes on past them.
    fn start_revert(&self, flight: &mut Flight, file: &DriverFile, actor: &str) {
        let Some(file) = self.file_of(actor).filter(|f| f.agent == file.agent) else {
            return;
        };
        let marked = self.mark(flight, actor, Busy::Reverting);
        let door = self.clone();
        let actor = actor.to_owned();
        tokio::spawn(async move {
            door.revert_marked(&file, &actor, marked, RevertFor::Crash)
                .await
        });
    }

    /// Reverts `actor`, marked by `marked`, for `why`, and keeps what came
    /// of it: reverted, its answers carry `Tenir-Session-Restored` until it
    /// is saved again. For a crash: with no durable save, or after
    /// [`crate::driver::CRASHES_MOST`] crashes in
    /// [`crate::driver::CRASH_WINDOW`], it is left crashed, refused with a
    /// sentence, holds no place, and its caller may end it. For a dead
    /// process, a session that is not reverted is left as it was: never
    /// marked crashed, refused or out of its place.
    pub(super) async fn revert_marked(
        &self,
        file: &DriverFile,
        actor: &str,
        mut marked: Marked<L>,
        why: RevertFor,
    ) -> Option<Reverted> {
        let dead = matches!(why, RevertFor::DeadProcess { .. });
        let reason = if dead { "a dead process" } else { "a crash" };
        let done = self.driver().revert(file, actor, why).await;
        let now = Instant::now();
        let mut flight = lock(&self.inner.flight);
        match &done {
            Ok(Reverted::Done(reverted)) => {
                let at = SystemTime::now();
                // No later than the save it went back to: the last save this
                // replica made, else the session's start.
                let save = self.driver().last_save(actor).unwrap_or_else(|| {
                    reverted
                        .metadata
                        .as_ref()
                        .and_then(|m| m.create_time.as_ref())
                        .and_then(|t| {
                            let seconds = u64::try_from(t.seconds).ok()?;
                            SystemTime::UNIX_EPOCH
                                .checked_add(std::time::Duration::from_secs(seconds))
                        })
                        .unwrap_or(SystemTime::UNIX_EPOCH)
                });
                if reverted.state() == ate::ActorState::Suspended {
                    flight.life.suspended(actor, now);
                    // The template it is on now, a move in the same act
                    // included.
                    if let Some(seen) = flight.life.listed.get_mut(actor) {
                        seen.template = Some(reverted.template().to_owned());
                    }
                } else {
                    // Reverted, its answer lost, and resumed since for a
                    // request let in before the crash was known: it runs.
                    flight.life.resumed(actor, now);
                }
                flight
                    .life
                    .restored
                    .insert(actor.to_owned(), Restored { save, at });
                marked.release(&mut flight);
                drop(flight);
                lock(&self.inner.known).sessions.remove(actor);
                eprintln!(
                    "tenir session-driver: reverted session {actor} for {reason} to its last durable save"
                );
            }
            Ok(Reverted::Nothing(_)) => {
                flight.life.suspended(actor, now);
                marked.release(&mut flight);
                drop(flight);
                eprintln!(
                    "tenir session-driver: session {actor} is suspended: no revert for {reason}"
                );
            }
            Ok(
                left @ (Reverted::Explained
                | Reverted::NotRunning { .. }
                | Reverted::LeftRunning { .. }),
            ) => {
                marked.release(&mut flight);
                drop(flight);
                eprintln!(
                    "tenir session-driver: no revert of session {actor} for {reason}: {}",
                    left.said()
                );
            }
            Ok(Reverted::Later { state }) => {
                if !dead {
                    flight.life.suspend_failed(actor, now);
                }
                marked.release(&mut flight);
                drop(flight);
                eprintln!(
                    "tenir session-driver: no revert of session {actor} for {reason}: it is {state}"
                );
            }
            // Never for a dead process: the driver leaves such a session
            // running. Were one to come, the session is left as it was.
            Ok(left @ (Reverted::NoSave | Reverted::GivenUp { .. } | Reverted::NotYet { .. }))
                if dead =>
            {
                marked.release(&mut flight);
                drop(flight);
                eprintln!(
                    "tenir session-driver: no revert of session {actor} for {reason}: {left:?}"
                );
            }
            Ok(left @ (Reverted::NoSave | Reverted::GivenUp { .. } | Reverted::NotYet { .. })) => {
                flight.life.crash(actor, now);
                flight.life.left.insert(
                    actor.to_owned(),
                    match left {
                        Reverted::NoSave => Left::NoSave,
                        Reverted::NotYet { until, .. } => Left::NotYet { until: *until },
                        _ => Left::TooOften,
                    },
                );
                marked.release(&mut flight);
                drop(flight);
                lock(&self.inner.known).sessions.remove(actor);
                eprintln!("tenir session-driver: session {actor} is left crashed: {left:?}");
            }
            Err(e) => {
                if !dead {
                    flight.life.suspend_failed(actor, now);
                }
                marked.release(&mut flight);
                drop(flight);
                eprintln!("tenir session-driver: reverting session {actor} for {reason}: {e}");
            }
        }
        drop(marked);
        done.ok()
    }

    /// Reads `actor` again, in a task of its own, after the door passed on a
    /// 503 Agent Substrate's router wrote itself that is not its words for
    /// a process gone, such as its refusal of a session it reads crashed:
    /// at most once for a session every [`super::LOOK_AGAIN_EVERY`], at
    /// most [`super::LOOKS_AT_ONCE`] at once across sessions, and never in
    /// a question's path. A session read `CRASHED` is marked crashed, as a
    /// list that read it would mark it, and its revert for the crash starts:
    /// Agent Substrate's own word is the only thing acted on. A read that
    /// began before one of the driver's own suspends, reverts, ends or opens
    /// of the session ended is not acted on: the pass's list reads the
    /// session again. Any other state changes nothing. Whether a read was
    /// started.
    pub(super) fn look_again(&self, actor: &str, now: Instant) -> bool {
        if !self.acting() {
            return false;
        }
        let Some(file) = self.file_of(actor) else {
            return false;
        };
        {
            let mut looks = lock(&self.inner.looks);
            let (last, under_way) = &mut *looks;
            last.retain(|_, at| now.saturating_duration_since(*at) < super::LOOK_AGAIN_EVERY);
            if last.contains_key(actor) || *under_way >= super::LOOKS_AT_ONCE {
                return false;
            }
            last.insert(actor.to_owned(), now);
            *under_way += 1;
        }
        let door = self.clone();
        let actor = actor.to_owned();
        tokio::spawn(async move {
            let started = Instant::now();
            let read = door.driver().read_session(&file, &actor).await;
            lock(&door.inner.looks).1 -= 1;
            let state = match &read {
                Ok(session) => session.state(),
                Err(e) => {
                    eprintln!(
                        "tenir session-driver: reading session {actor} again after the router's own 503 for it: {e}"
                    );
                    return;
                }
            };
            let reverting = state == ate::ActorState::Crashed && {
                let mut flight = lock(&door.inner.flight);
                // A read answered before one of the driver's own acts on
                // the session ended is no word on it after that act.
                let free = !flight.life.busy.contains_key(&actor)
                    && !flight.life.crashed.contains_key(&actor)
                    && door.acting()
                    && !door.driver().cut_since(&actor, started, Duration::ZERO);
                if free {
                    flight.life.crash(&actor, Instant::now());
                    door.start_revert(&mut flight, &file, &actor);
                }
                free
            };
            if reverting {
                lock(&door.inner.known).sessions.remove(&actor);
            }
            eprintln!(
                "tenir session-driver: read session {actor} again after the router's own 503 for it: Agent Substrate reads it {}{}",
                crate::driver::state_text(state),
                if reverting {
                    "; reverting it for the crash"
                } else {
                    ""
                }
            );
        });
        true
    }

    /// Reverts the session of `proof`, whose process answered nothing to two
    /// requests in a row ([`super::dead`]), once [`DEAD_LINES_LATE`] has
    /// passed with no line of an answer of its own process sent at or after
    /// the first 503 (the door's lines come up to a second late, from each
    /// door pod on its own timer). The session is marked being reverted, so
    /// that a request waits for the revert instead of reaching a process
    /// that is gone; one with a suspend, an end or a revert under way, or
    /// crashed, is left to that. One proof is one ask, whatever it came to.
    pub(super) async fn revert_dead(&self, proof: super::dead::Proof) {
        let actor = proof.actor.as_str();
        tokio::time::sleep(DEAD_LINES_LATE).await;
        let lives = lock(&self.inner.dead).answered_since(actor, proof.first.sent);
        let file = self.file_of(actor);
        let marked = match (&file, lives) {
            (Some(_), false) if self.acting() => {
                let mut flight = lock(&self.inner.flight);
                if flight.life.busy.contains_key(actor) || flight.life.crashed.contains_key(actor) {
                    None
                } else {
                    Some(self.mark(&mut flight, actor, Busy::Reverting))
                }
            }
            _ => None,
        };
        match (file, marked) {
            (Some(file), Some(marked)) => {
                let why = RevertFor::DeadProcess {
                    since: proof.first.since,
                    settle: self.limit_of(&file),
                };
                self.revert_marked(&file, actor, marked, why).await;
            }
            _ => eprintln!(
                "tenir session-driver: no revert of session {actor} for a dead process: {}",
                if lives {
                    "its process answered a request since the first 503"
                } else {
                    "it has a suspend, an end or a revert under way, is crashed, or this replica does not act"
                }
            ),
        }
        lock(&self.inner.dead).answered(actor);
    }

    /// Gives the place a suspend freed to `waiting`, the session it was made
    /// for, with the lock held: it takes the place as a request let in
    /// would, so that its question, or one that stopped waiting for the
    /// suspend ([`super::WAIT_MOST`]) and retries, finds it. Until
    /// [`super::HOLD_FOR`] has passed, the session is no victim and has no
    /// idle suspend; then a place it did not come back for is given up with
    /// no call, and a list that reads the session suspended frees it too.
    fn hold_place(
        &self,
        flight: &mut Flight,
        file: &DriverFile,
        waiting: Option<&str>,
        now: Instant,
    ) {
        let Some(waiting) = waiting else {
            return;
        };
        let life = &flight.life;
        let at_once = usize::try_from(file.settings.at_once).unwrap_or(usize::MAX);
        if life.running.contains_key(waiting)
            || life.busy.contains_key(waiting)
            || life.crashed.contains_key(waiting)
            || life.running_of(file.agent.as_str()) >= at_once
        {
            return;
        }
        flight.life.hold(waiting, now);
    }

    /// One look at the sessions' life: every running
    /// session idle for `suspendAfter` is suspended, every one that has run
    /// for `saveEvery` and has no request in flight is saved, and every
    /// session that has had no request for `sessions.expireAfter` (a
    /// candidate session for 10 minutes) and is suspended or crashed is
    /// deleted. At most [`SWEEP_IN_FLIGHT`] at once. A replica that does not
    /// act does nothing, and one that has acted for less than the agent's
    /// answer limit and [`LOG_SLACK`] neither suspends nor deletes
    /// (`Door::settled`). A session whose suspend failed, or found it
    /// between two states, keeps its place and is asked again only after a
    /// wait that doubles at each failure ([`super::SUSPEND_BACKOFF_FIRST`]
    /// up to [`super::SUSPEND_BACKOFF_MOST`]).
    ///
    /// A session's time without a request is the time since its last
    /// request here, or, for one whose requests this server did not see,
    /// since Agent Substrate last changed it ([`Seen::changed`]); never
    /// longer than this replica has acted (`quiet_for` in this module).
    pub async fn sweep(&self) -> Swept {
        // The 503 lines left out in a minute that no later line told
        // (`Said503`).
        let left_out = lock(&self.inner.said_503).due(Instant::now());
        for (agent, left) in left_out {
            eprintln!(
                "tenir session-driver: {left} lines of agent {agent} for the 503s the door answered were left out in the minute before"
            );
        }
        if !self.acting() || self.ensure_listed().await.is_err() {
            return Swept::default();
        }
        self.drain().await;
        let now = Instant::now();
        let wall = SystemTime::now();
        let term_age = self
            .driver()
            .leadership()
            .term_since()
            .map(|since| now.saturating_duration_since(since));
        let mut work = Vec::new();
        let mut moves = 0;
        {
            let mut flight = lock(&self.inner.flight);
            if !flight.life.knows(self.driver().leadership().term()) {
                return Swept::default();
            }
            flight.expire(now);
            flight.life.give_up_held(now, self.hold());
            let running: Vec<String> = flight.life.running.keys().cloned().collect();
            for actor in running {
                let Some(file) = self.file_of(&actor) else {
                    continue;
                };
                if let Some(why) = self.due(&flight, &actor, &file, now) {
                    let marked = self.mark(&mut flight, &actor, Busy::Suspending);
                    work.push(Work::Suspend(file, actor, why, marked));
                }
            }
            let crashed: Vec<String> = flight.life.crashed.keys().cloned().collect();
            for actor in crashed {
                let life = &flight.life;
                // One not reverted yet is reverted once its time has come.
                let left = match life.left.get(&actor) {
                    Some(Left::NotYet { until }) => *until > now,
                    Some(_) => true,
                    None => false,
                };
                if life.busy.contains_key(&actor) || left || life.backing_off(&actor, now) {
                    continue;
                }
                flight.life.left.remove(&actor);
                let Some(file) = self.file_of(&actor) else {
                    continue;
                };
                let marked = self.mark(&mut flight, &actor, Busy::Reverting);
                work.push(Work::Revert(file, actor, marked));
            }
            let listed: Vec<(String, Seen)> = flight
                .life
                .listed
                .iter()
                .map(|(a, s)| (a.clone(), s.clone()))
                .collect();
            for (actor, seen) in listed {
                let life = &flight.life;
                if life.running.contains_key(&actor) || life.busy.contains_key(&actor) {
                    continue;
                }
                if !matches!(
                    seen.state,
                    ate::ActorState::Suspended | ate::ActorState::Crashed
                ) {
                    continue;
                }
                let Some(file) = self.file_of(&actor) else {
                    continue;
                };
                // As suspends do: after a change of leader, a request the
                // other replica let in may still be on its way to a
                // suspended session, which the router has not yet marked
                // resuming.
                if !self.settled(&file, now) {
                    continue;
                }
                let Some((_, kind)) = agent_of(&actor) else {
                    continue;
                };
                let expire = Duration::from_secs(file.settings.sessions.expire_after.seconds());
                let limit = match kind {
                    Kind::Serving => expire,
                    // Whatever expireAfter says.
                    Kind::Candidate => *lock(&self.inner.candidate_idle),
                };
                let Some(quiet) = quiet_for(&flight, &actor, &seen, term_age, now, wall) else {
                    continue;
                };
                if quiet >= limit {
                    let marked = self.mark(&mut flight, &actor, Busy::Ending);
                    work.push(Work::Expire(file, actor, marked));
                } else if seen.state == ate::ActorState::Suspended
                    && moves < super::MOVES_AT_ONCE
                    && !flight.life.backing_off(&actor, now)
                    && seen
                        .template
                        .as_deref()
                        .is_some_and(|t| self.driver().moves(&file, &actor, t))
                {
                    // Suspended when the mark came: moved now, marked, so
                    // that a request that comes meanwhile waits as during a
                    // suspend.
                    moves += 1;
                    let marked = self.mark(&mut flight, &actor, Busy::Moving);
                    work.push(Work::Move(file, actor, marked));
                }
            }
        }
        let done: Vec<Option<(String, Option<Option<SuspendFor>>)>> = futures::stream::iter(work)
            .map(|w| async move {
                match w {
                    Work::Suspend(file, actor, why, marked) => self
                        .suspend_marked(&file, &actor, why, marked)
                        .await
                        .then_some((actor, Some(Some(why)))),
                    Work::Move(file, actor, marked) => self
                        .move_marked(&file, &actor, marked)
                        .await
                        .then_some((actor, Some(None))),
                    Work::Revert(file, actor, marked) => {
                        self.revert_marked(&file, &actor, marked, RevertFor::Crash)
                            .await;
                        None
                    }
                    Work::Expire(file, actor, marked) => {
                        let ended = self
                            .end_marked(&file, &actor, EndFor::Expired, marked)
                            .await;
                        matches!(ended, Ok(Ended::Deleted(Deleted::Now | Deleted::Deleting)))
                            .then_some((actor, None))
                    }
                }
            })
            .buffer_unordered(SWEEP_IN_FLIGHT)
            .collect()
            .await;
        let mut swept = Swept::default();
        for (actor, why) in done.into_iter().flatten() {
            match why {
                Some(Some(why)) => swept.suspended.push((actor, why)),
                Some(None) => swept.moved.push(actor),
                None => swept.expired.push(actor),
            }
        }
        swept.suspended.sort_by(|a, b| a.0.cmp(&b.0));
        swept.expired.sort();
        swept.moved.sort();
        swept
    }

    /// One look at the draining workers: while the team
    /// has sessions running, the worker pods marked for deletion are read
    /// ([`crate::workers::Workers`]), and, when there are any, the team's
    /// actors, so that every session running on such a worker is known as
    /// draining, with the moment its suspend is due whatever is in flight:
    /// [`super::DRAIN_WAIT`] after the worker was marked. Then each draining
    /// session with no request in flight, or past that moment, is suspended
    /// synchronously, in a task of its own, so that a slow suspend holds no
    /// other back. New requests for a draining session wait for its suspend
    /// ([`super::WAIT_MOST`]) and are then let in, and the router resumes
    /// the session on another worker; a request still in flight at the
    /// moment is cut, as a suspend cuts one.
    ///
    /// At most [`super::DRAIN_AT_ONCE`] sessions of one worker are
    /// suspended at once, and a session past its moment is suspended
    /// whatever its backoff after a failed suspend says, at most once every
    /// [`super::DRAIN_RETRY`]. A timer starts the suspends at each moment,
    /// and a suspend that ends starts the next ([`Door::start_drains`]). The
    /// bound, from the worker's mark to the start of the last suspend of its
    /// sessions: [`super::DRAIN_WAIT`], plus the waves of
    /// [`super::DRAIN_AT_ONCE`] suspends that the sessions busy until that
    /// moment take, back to back (its docs give the worst case in numbers).
    /// A replica that has acted
    /// for less than the agent's answer limit cannot count every request in
    /// flight, and waits for that or for the moment, whichever comes first.
    pub(super) async fn drain(&self) {
        let Some(workers) = lock(&self.inner.workers).clone() else {
            return;
        };
        if lock(&self.inner.flight).life.running.is_empty() {
            return;
        }
        let draining = match workers.draining().await {
            Ok(draining) => draining,
            Err(e) => {
                eprintln!("tenir session-driver: the draining workers: {e}");
                return;
            }
        };
        if !draining.is_empty() {
            let pods: std::collections::HashMap<String, Option<SystemTime>> =
                draining.into_iter().map(|d| (d.pod, d.marked)).collect();
            let read_at = Instant::now();
            let actors = match self.driver().actors().await {
                Ok(actors) => actors,
                Err(e) => {
                    eprintln!(
                        "tenir session-driver: listing the sessions on draining workers: {e}"
                    );
                    return;
                }
            };
            let wait = *lock(&self.inner.drain_wait);
            let (now, wall) = (Instant::now(), SystemTime::now());
            let mut deadlines = std::collections::BTreeSet::new();
            let mut flight = lock(&self.inner.flight);
            for actor in &actors {
                if agent_of(actor.name()).is_none()
                    || !matches!(
                        actor.state(),
                        ate::ActorState::Running | ate::ActorState::Resuming
                    )
                    || flight.life.draining.contains_key(actor.name())
                    // Suspended by this server after the list was read, as
                    // a drain's suspend that ended meanwhile: what the list
                    // reads running is over, and brought back, it would be
                    // suspended a second time.
                    || flight
                        .life
                        .stopped
                        .get(actor.name())
                        .is_some_and(|at| *at >= read_at)
                {
                    continue;
                }
                let Some((worker, marked)) =
                    crate::workers::pod_of(actor).and_then(|p| pods.get_key_value(p))
                else {
                    continue;
                };
                // Since the mark, by the API server's clock against this
                // one's; at most the wait, and nothing for a mark ahead.
                let since = marked
                    .and_then(|m| wall.duration_since(m).ok())
                    .unwrap_or_default()
                    .min(wait);
                let by = now + (wait - since);
                deadlines.insert(by);
                eprintln!(
                    "tenir session-driver: session {} runs on worker pod {worker}, which is draining: suspended within {} ms",
                    actor.name(),
                    (wait - since).as_millis()
                );
                flight.life.draining.insert(
                    actor.name().to_owned(),
                    super::life::Draining {
                        by,
                        worker: worker.clone(),
                    },
                );
                // It runs, whatever this server knew of it.
                if !flight.life.running.contains_key(actor.name()) {
                    flight.life.resumed(actor.name(), now);
                }
            }
            drop(flight);
            // At its deadline a session's suspend starts then, not at the
            // first sweep after it.
            for by in deadlines {
                let door = self.clone();
                tokio::spawn(async move {
                    tokio::time::sleep_until(by).await;
                    door.start_drains();
                });
            }
        }
        self.start_drains();
    }

    /// Starts the drain suspends that may start now: each draining session
    /// with no request in flight, or past its deadline, up to
    /// [`super::DRAIN_AT_ONCE`] under way for its worker, earliest deadline
    /// first. Each runs in a task of its own, which calls this again when it
    /// ends, so that the worker's next ready session takes the freed slot at
    /// once, not at the next sweep. A session past its deadline whose
    /// suspend failed is tried again only [`super::DRAIN_RETRY`] after the
    /// failure: the worker is going, and asking it every second does not
    /// help. A replica that does not act starts nothing.
    pub(super) fn start_drains(&self) {
        if !self.acting() {
            return;
        }
        let now = Instant::now();
        let mut due = Vec::new();
        {
            let mut flight = lock(&self.inner.flight);
            // The drain suspends under way, by worker.
            let mut under_way: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            let mut ready = Vec::new();
            for (actor, d) in &flight.life.draining {
                let life = &flight.life;
                if life.busy.get(actor) == Some(&Busy::Suspending) {
                    *under_way.entry(d.worker.clone()).or_default() += 1;
                }
                // Past its deadline, a session is suspended whatever its
                // backoff says, but not again within DRAIN_RETRY of a
                // failure past it: the worker will not wait, and is going.
                let backing_off = if now < d.by {
                    life.backing_off(actor, now)
                } else {
                    life.failed_at(actor)
                        .is_some_and(|at| at >= d.by && now < at + super::DRAIN_RETRY)
                };
                if life.busy.contains_key(actor) || backing_off {
                    continue;
                }
                let Some(file) = self.file_of(actor) else {
                    continue;
                };
                let free = flight.actors.get(actor).is_none_or(|(n, _)| *n == 0)
                    && self.settled(&file, now);
                if free || now >= d.by {
                    ready.push((d.by, !free, actor.clone(), d.worker.clone(), file));
                }
            }
            // Earliest deadline first, a free session before a cut one.
            ready.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
            for (_, cut, actor, worker, file) in ready {
                let n = under_way.entry(worker).or_default();
                if *n >= super::DRAIN_AT_ONCE {
                    continue;
                }
                *n += 1;
                let marked = self.mark(&mut flight, &actor, Busy::Suspending);
                due.push((file, actor, marked, cut));
            }
        }
        for (file, actor, marked, cut) in due {
            if cut {
                eprintln!(
                    "tenir session-driver: session {actor}'s worker is draining and its wait is over: suspended with a request in flight, which is cut"
                );
            }
            let door = self.clone();
            tokio::spawn(async move {
                door.suspend_marked(&file, &actor, SuspendFor::Draining, marked)
                    .await;
                // Its slot is free: the worker's next ready session starts.
                door.start_drains();
            });
        }
    }

    /// Sweeps every `every` while `stop` is not done ([`Door::sweep`]).
    pub async fn run_life(&self, every: Duration, stop: impl std::future::Future<Output = ()>) {
        tokio::pin!(stop);
        loop {
            tokio::select! {
                biased;
                () = &mut stop => return,
                () = tokio::time::sleep(every) => {}
            }
            tokio::select! {
                biased;
                () = &mut stop => return,
                _ = self.sweep() => {}
            }
        }
    }

    /// Ends `actor`, marked by `marked`, for `why`, and keeps what came of
    /// it.
    async fn end_marked(
        &self,
        file: &DriverFile,
        actor: &str,
        why: EndFor,
        marked: Marked<L>,
    ) -> Result<Ended, crate::Error> {
        let ended = self.driver().end_session(file, actor, why).await;
        match &ended {
            Ok(Ended::Deleted(_)) => {
                lock(&self.inner.known).sessions.remove(actor);
                lock(&self.inner.flight).life.ended(actor, Instant::now());
                eprintln!("tenir session-driver: ended session {actor} ({why:?})");
            }
            Ok(Ended::Running { state }) => {
                eprintln!("tenir session-driver: session {actor} is {state}, not expired: kept");
            }
            Err(e) => eprintln!("tenir session-driver: ending session {actor} ({why:?}): {e}"),
        }
        drop(marked);
        ended
    }

    /// The driver's answer to a path under `_tenir/`:
    /// `DELETE …/_tenir/session` ends the caller's own session, the one the
    /// same request would reach; `POST …/_candidate/<version>/_tenir/suspend`
    /// from the team's scenario account suspends its candidate session
    /// ([`Door::scenario_suspend`]). Any other call, and the suspend from
    /// any other caller or on the serving route, is a call the driver does
    /// not offer: 501, in words that say what it offers and to whom.
    pub(super) async fn reserved(
        &self,
        file: &Arc<DriverFile>,
        ask: &Ask<'_>,
        question: &super::Question<'_>,
    ) -> Refused {
        let call = question.call.trim_end_matches('/');
        if call.eq_ignore_ascii_case(super::SUSPEND_CALL) {
            let scenario = self.driver().scenario();
            if scenario != Some(ask.caller.caller()) || !matches!(ask.route, Route::Candidate(_)) {
                return self.not_offered();
            }
            return self.scenario_suspend(file, ask, question).await;
        }
        if !call.eq_ignore_ascii_case("session") {
            return self.not_offered();
        }
        if !question.method.eq_ignore_ascii_case("DELETE") {
            return Refused::fixed(
                Sentence::OnlyDelete,
                format!("{} on {}/session", question.method, super::RESERVED),
            );
        }
        let admitted = match self.driver().admit(file, ask) {
            Ok(admitted) => admitted,
            Err(e) => return Refused::from(e),
        };
        if *ask.route == Route::Serving && ask.tenant.is_some() {
            return Refused::fixed(
                Sentence::SharedTenant,
                format!("an end of the tenant session {}", admitted.actor),
            );
        }
        let actor = admitted.actor;
        // A session that does not exist costs one read here: no lock of the
        // agent's and no task, so a caller sending fresh names queues
        // nothing. A read Envoy gives up on goes with the question.
        match self.driver().holds(&actor).await {
            Ok(true) => {}
            Ok(false) => {
                return Refused::fixed(Sentence::NoSession, format!("no session {actor} to end"));
            }
            Err(e) => return Refused::from(OpenError::from(e)),
        }
        let marked = {
            let mut flight = lock(&self.inner.flight);
            if let Some(refused) = flight.life.busy.get(&actor).map(|_| {
                Refused::fixed(
                    Sentence::Later,
                    format!("session {actor} has a suspend or an end under way"),
                )
            }) {
                return refused;
            }
            self.mark(&mut flight, &actor, Busy::Ending)
        };
        let door = self.clone();
        let file = file.clone();
        let ended =
            tokio::spawn(
                async move { door.end_marked(&file, &actor, EndFor::Caller, marked).await },
            )
            .await;
        match ended {
            Ok(Ok(Ended::Deleted(Deleted::Now | Deleted::Deleting) | Ended::Running { .. })) => {
                Refused::done(204)
            }
            Ok(Ok(Ended::Deleted(Deleted::AlreadyGone))) => {
                Refused::fixed(Sentence::NoSession, "no such session to end".to_owned())
            }
            Ok(Err(e)) => Refused::from(OpenError::from(e)),
            Err(e) => Refused::fixed(Sentence::Fault, format!("ending the session failed: {e}")),
        }
    }

    /// The refusal of a call under `_tenir/` that the driver does not
    /// offer to this caller on this route: 501, in words that say which
    /// calls there are and who may send each.
    fn not_offered(&self) -> Refused {
        let driver = self.driver();
        Refused::new(
            501,
            super::not_offered(driver.atespace(), driver.scenario()),
        )
    }

    /// A scenario's suspend of its own candidate session, `POST
    /// …/_candidate/<version>/_tenir/suspend` from the team's scenario
    /// account (the caller and the route are checked by
    /// [`Door::reserved`]). The session is the one the same request would
    /// reach. It is suspended synchronously, by the act an idle suspend
    /// is ([`Door::suspend_marked`], [`SuspendFor::Scenario`]), and the
    /// answer is 204 only once Agent Substrate has answered the suspend and
    /// reads the session `SUSPENDED`: a synchronous suspend answers once the
    /// save is in storage. The next request resumes it through the router,
    /// as any request does.
    ///
    /// | When | Status | Why that status |
    /// | --- | --- | --- |
    /// | Suspended, its save in storage | 204 | |
    /// | No such session of the caller's | 404 | nothing to suspend: the Job opened none, or it was ended |
    /// | A version the agent's file does not hold | 404 | as on any candidate request; its words name the version, where the session's 404 says there is no session to suspend |
    /// | Suspended already | 409 | nothing to do; it says nothing of storage, which only a 204 says |
    /// | Its end under way | 409 | nothing to do: it is going |
    /// | Another method | 405 | |
    /// | A suspend, a move or a revert of it under way; a state between two; the suspend failed; still saving past [`super::SUSPEND_CALL_WAIT`] | 503, `Retry-After` | a passing condition: the retry reads 204 or 409 |
    /// | Agent Substrate reads it crashed | 503 | a failure of the agent's session: the Job fails |
    ///
    /// A 409 and a 404 are no failure of the driver's or of the agent's: the
    /// Job tells them from a failure by their status and reads why in their
    /// words. No request of the session is let in while the suspend is under
    /// way: each waits for it as for an idle suspend.
    async fn scenario_suspend(
        &self,
        file: &Arc<DriverFile>,
        ask: &Ask<'_>,
        question: &super::Question<'_>,
    ) -> Refused {
        if !question.method.eq_ignore_ascii_case("POST") {
            return Refused::fixed(
                Sentence::OnlyPost,
                format!("{} on {}/suspend", question.method, super::RESERVED),
            );
        }
        let actor = match self.driver().admit(file, ask) {
            Ok(admitted) => admitted.actor,
            Err(e) => return Refused::from(e),
        };
        if let Err(refused) = self.ensure_listed().await {
            return refused;
        }
        let marked = {
            let mut flight = lock(&self.inner.flight);
            match flight.life.busy.get(&actor) {
                Some(Busy::Ending) => {
                    return Refused::new(
                        409,
                        format!(
                            "session {actor} is not running: its end is under way, so there is nothing to suspend"
                        ),
                    );
                }
                Some(_) => {
                    return Refused::fixed(
                        Sentence::Later,
                        format!("session {actor} has a suspend, a move or a revert under way"),
                    );
                }
                None => {}
            }
            self.mark(&mut flight, &actor, Busy::Suspending)
        };
        // Marked: no idle suspend, end or room is made of it from here, and
        // its requests wait. What Agent Substrate reads it in decides.
        match self.driver().state_of(&actor).await {
            Ok(Some(ate::ActorState::Running)) => {}
            Ok(None) => {
                return Refused::new(
                    404,
                    format!(
                        "there is no session {actor} of yours to suspend: none was opened under this name, or it was ended"
                    ),
                );
            }
            Ok(Some(ate::ActorState::Suspended)) => return suspended_already(&actor),
            Ok(Some(ate::ActorState::Crashed)) => return crashed_said(&actor),
            Ok(Some(state)) => {
                return Refused::fixed(
                    Sentence::Later,
                    format!("session {actor} is between two states ({state:?})"),
                );
            }
            Err(e) => return Refused::from(OpenError::from(e)),
        }
        // The time of the driver's last synchronous save of the session: it
        // changes only when a `SuspendActor` call made here waited for
        // storage, so a 204 comes from this call's own save and never from a
        // session read suspended already.
        let saved_before = self.driver().last_save(&actor);
        let door = self.clone();
        let file = file.clone();
        let suspending = actor.clone();
        // In a task of its own: Envoy giving up the question drops the wait,
        // not the suspend, and the place and marks are kept as for any.
        let suspend = tokio::spawn(async move {
            door.suspend_marked_said(&file, &suspending, SuspendFor::Scenario, marked)
                .await
        });
        let wait = *lock(&self.inner.suspend_call_wait);
        match tokio::time::timeout(wait, suspend).await {
            Ok(Ok(SuspendSaid::Done(ate::ActorState::Suspended))) => {
                let saved = self.driver().last_save(&actor);
                if saved.is_some() && saved != saved_before {
                    Refused::done(204)
                } else {
                    suspended_already(&actor)
                }
            }
            Ok(Ok(SuspendSaid::Crashed)) => crashed_said(&actor),
            Ok(Ok(SuspendSaid::Failed(e))) => Refused::from(OpenError::from(e)),
            Ok(Ok(said)) => Refused::fixed(
                Sentence::Later,
                format!("the suspend of session {actor} did not leave it suspended: {said:?}"),
            ),
            Ok(Err(e)) => Refused::fixed(
                Sentence::Fault,
                format!("suspending the session failed: {e}"),
            ),
            Err(_) => Refused::fixed(
                Sentence::Later,
                format!(
                    "session {actor} was still being saved {} ms after the suspend was asked; the suspend goes on, and a retry reads 409, suspended already, once it is suspended",
                    wait.as_millis()
                ),
            ),
        }
    }
}

/// The answer to a scenario's suspend of a session that is suspended
/// already: 409. It says nothing of storage, which only a 204 says: the
/// session may have been suspended asynchronously, for room or when idle.
fn suspended_already(actor: &str) -> Refused {
    Refused::new(
        409,
        format!(
            "session {actor} is not running: it is suspended already, so there is nothing to suspend"
        ),
    )
}

/// The answer to a scenario's suspend of a session Agent Substrate reads
/// crashed: 503 with no `Retry-After`, a failure of the agent's session.
fn crashed_said(actor: &str) -> Refused {
    Refused::new(
        503,
        format!(
            "session {actor} is not running: Agent Substrate reads it crashed, so it was not suspended, and its next request is answered as a crashed session's"
        ),
    )
}

/// How long `actor`, listed as `seen`, has had no request, for its expiry
/// (idle for `expireAfter` is no request for it). Where
/// this server saw its last request, the time since that request started
/// or ended here, whichever came last: so a session with `suspendAfter`
/// 45 s and `expireAfter` 2 m goes about 2 minutes after its last request,
/// not 2 minutes after its suspend. Where it did not, the time since Agent
/// Substrate last changed it. Either way at most `term_age`, the time since
/// this replica started to act. `None` before this replica acts.
///
/// **The floor, `term_age`.** After a restart or a change of leader, this
/// server's own count starts empty, and only Agent Substrate's
/// `update_time` (or `create_time`, when it has none) says when a session
/// last changed. That a suspend and a resume move `update_time` is what
/// the proto's words suggest; no check has read it on a cluster. If they do
/// not, a session that served requests minutes ago would read as quiet
/// since its creation, and be deleted with its files at the new leader's
/// first sweep; a Substrate clock behind this one would make every expiry
/// early by the gap. So every session counts as having had a request when
/// this replica started to act, as on a restart of the driver for
/// running sessions: a replica deletes nothing it has not itself watched
/// for `expireAfter`. What must be seen before the floor goes: a run of
/// the suite's `agent-sessions` on a real Agent Substrate that prints an
/// actor's `update_time` before and after its idle suspend and finds that
/// the suspend moved it (the scenario fails when it does not), and the
/// same for a resume; and a bound on the gap between Agent Substrate's
/// clock and the driver's.
fn quiet_for(
    flight: &Flight,
    actor: &str,
    seen: &Seen,
    term_age: Option<Duration>,
    now: Instant,
    wall: SystemTime,
) -> Option<Duration> {
    let term_age = term_age?;
    let by_memory = flight
        .actors
        .get(actor)
        .map(|(_, last)| now.saturating_duration_since(*last));
    let by_substrate = || seen.changed.and_then(|t| wall.duration_since(t).ok());
    Some(
        by_memory
            .or_else(by_substrate)
            .map_or(term_age, |quiet| quiet.min(term_age)),
    )
}

/// When a stamp was read.
fn stamp_at(stamp: &crate::driver::CountStamp) -> Instant {
    stamp.at()
}
