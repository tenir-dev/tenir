// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the door's server knows of each session's life:
//! which sessions run, which Agent Substrate reads crashed, which have a
//! suspend or an end under way, and what the last pass listed. It lives
//! beside the requests in flight, under the same lock ([`super::Flight`]), so
//! that the check "no request in flight, so suspend" and the check "no
//! suspend under way, so let the request in" are one step each and never
//! interleave: a suspend never starts while a request it would cut is
//! counted, and no request is let in while a suspend of its session is under
//! way.
//!
//! **Running.** A session runs, as the server reckons it, from the moment it
//! lets a request in for it (the router resumes it) or a pass lists it
//! `RUNNING` or `RESUMING`, until the server suspends or ends it, or a list
//! read after the server's last word on it no longer says so. A new term of
//! the lease forgets it all: the other replica may have acted meanwhile, so
//! the first question of a term lists the team's actors before it gives a
//! place to run ([`super::Door`]'s `relist`).
//!
//! The server's memory wins over a list read before its last change of a
//! session, as with the sessions it found whole ([`super::Known`]): a list
//! that was read before a request resumed a session still says
//! `SUSPENDED`, and one read before the server suspended a session still
//! says `RUNNING`. A pass lists while questions are answered, and the
//! server takes the list when it comes, after any suspend that ended
//! meanwhile.

use std::collections::HashMap;

use tenir_substrate::control::ate;
use tokio::time::Instant;

use crate::driver::Seen;
use crate::names::agent_of;

/// A session the server takes to be running.
#[derive(Debug, Clone, Copy)]
pub(super) struct Run {
    /// Since when it runs, as far as the server can tell: when it let a
    /// request resume it, or, for a session first seen running in a list,
    /// the earlier of that list's time and when Agent Substrate last changed
    /// the actor. A save comes `saveEvery` after it; an earlier time only
    /// makes a save come sooner.
    pub since: Instant,
    /// When the server first took it to be running: its idle time counts
    /// from no earlier (on the driver's restart, every running session
    /// counts as having had a request just now).
    pub seen: Instant,
    /// When the server's memory of it last changed.
    pub changed: Instant,
}

/// What is under way for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Busy {
    Suspending,
    Ending,
    /// A revert to the last durable save: a crash, or a
    /// dead process.
    Reverting,
    /// A suspended session pointed at the template of the version marked
    /// "move everyone".
    Moving,
}

/// Why a crashed session is left crashed, and refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Left {
    /// Agent Substrate holds no durable save of it.
    NoSave,
    /// It crashed again after the restores the driver makes within ten
    /// minutes ([`crate::driver::CRASHES_MOST`]).
    TooOften,
    /// Not reverted before `until` ([`crate::driver::Reverted::NotYet`]):
    /// the sweep reverts it then, when the driver's count allows it.
    NotYet { until: Instant },
}

/// A session reverted, whose answers carry `Tenir-Session-Restored` until it
/// is saved again.
#[derive(Debug, Clone, Copy)]
pub(super) struct Restored {
    /// What the header says: no later than the save it went back to.
    pub save: std::time::SystemTime,
    /// When it was reverted: a save made after this ends the header.
    pub at: std::time::SystemTime,
}

/// A session on a worker Agent Substrate drains.
#[derive(Debug, Clone)]
pub(super) struct Draining {
    /// When its suspend is due whatever is in flight: 2 minutes after the
    /// worker was marked, on this replica's clock.
    pub by: Instant,
    /// The worker's pod: at most [`super::DRAIN_AT_ONCE`] of its sessions
    /// are suspended at once.
    pub worker: String,
}

/// The sessions' life, as the server knows it, in one term of the lease.
#[derive(Debug, Default)]
pub(super) struct Life {
    /// The term the memory below holds for.
    pub term: u64,
    /// When the last list applied in this term was read: `None` until one is.
    pub listed_at: Option<Instant>,
    pub running: HashMap<String, Run>,
    /// The sessions Agent Substrate reads crashed, and when the server
    /// learned it.
    pub crashed: HashMap<String, Instant>,
    /// The suspends and ends under way. Kept across terms: each ends with
    /// the task that marked it.
    pub busy: HashMap<String, Busy>,
    /// The sessions a place is being made for, each with the session whose
    /// suspend makes it: one place for one session, however many of its
    /// requests come at once. Kept across terms, as `busy` is.
    pub making: HashMap<String, String>,
    /// The sessions reserved to make room, by the session each would make
    /// room for: the session to suspend, and when it was reserved. A
    /// reserved session is not being suspended: its requests are let in at
    /// once, which takes the reservation away, its caller may end it, a
    /// drain suspends it as any other, and no other session takes it to make
    /// room. Only the suspend that makes the room, once the session it is
    /// for has been found or opened, marks it busy. A reservation is kept
    /// for the session it is for, not for one question, until that
    /// session's place is looked at, its find or open fails, or
    /// [`super::HOLD_FOR`] has passed since that find and open ended
    /// (`Life::give_up_held`): `None` while they run, which the task that
    /// runs them sets back to the moment they end. Of this term, as
    /// `running` is.
    pub reserved: HashMap<String, (String, Option<Instant>)>,
    /// The places held for a session that has not come back for them yet,
    /// each with the moment it was held, which is also its `Run::changed`:
    /// the place a suspend made for it, or its own place kept through its
    /// idle suspend or save for the requests that waited for it. Such a
    /// session is no victim and has no idle suspend until it has had the
    /// time to come back ([`super::HOLD_FOR`]); then the place is given up.
    pub held: HashMap<String, Instant>,
    /// How many questions wait now for each session's suspend: their
    /// session keeps its place through the suspend. Kept across terms, as
    /// `busy` is.
    pub waiting: HashMap<String, usize>,
    /// What the last list said of each actor, for expiry.
    pub listed: HashMap<String, Seen>,
    /// The crashed sessions the server leaves crashed, and why. Of this
    /// term, as `crashed` is.
    pub left: HashMap<String, Left>,
    /// The sessions reverted, until each is saved again. Kept across terms:
    /// what this replica did, which a change of leader does not undo; the
    /// other replica does not know it.
    pub restored: HashMap<String, Restored>,
    /// The sessions on a draining worker, until each is suspended. Of this
    /// term: the next leader finds them again from the workers.
    pub draining: HashMap<String, Draining>,
    /// The sessions this server ended or saw deleted, and when: a list read
    /// before that does not bring them back.
    pub gone: HashMap<String, Instant>,
    /// The sessions this server suspended, and when: a list read before
    /// that, which still reads one running, does not bring it back among the
    /// running ones. Brought back, it would count as one more place taken
    /// than Agent Substrate runs, and be chosen again to make room, with no
    /// place freed (CI's job `door`, run 49072530550). An entry stays until
    /// the session is let in for a request (resumed, or come back to a place
    /// held for it), ended, or the term ends, or until a list read after the
    /// suspend no longer names it, as for a session someone else deleted;
    /// not merely until a later list is applied: so the rule holds whatever
    /// order the lists are applied in, and the entries are bounded by the
    /// team's sessions.
    pub stopped: HashMap<String, Instant>,
    /// The sessions whose last suspend failed or found them between two
    /// states: no suspend is asked of them before the time kept, and the
    /// wait doubles at each failure ([`super::SUSPEND_BACKOFF_FIRST`],
    /// [`super::SUSPEND_BACKOFF_MOST`]).
    pub backoff: HashMap<String, (Instant, std::time::Duration)>,
}

impl Life {
    /// The memory of `term`: that of an older term is dropped, the suspends
    /// and ends under way excepted.
    pub fn of(&mut self, term: u64) -> &mut Self {
        if self.term != term {
            self.term = term;
            self.listed_at = None;
            self.running.clear();
            self.held.clear();
            self.reserved.clear();
            self.crashed.clear();
            self.listed.clear();
            self.left.clear();
            self.draining.clear();
            self.gone.clear();
            self.stopped.clear();
            self.backoff.clear();
        }
        self
    }

    /// Whether `victim` is reserved to make room for a session other than
    /// `actor`.
    pub fn reserved_for_other(&self, victim: &str, actor: &str) -> bool {
        self.reserved
            .iter()
            .any(|(waiting, (v, _))| v == victim && waiting != actor)
    }

    /// `victim` is no longer reserved to make room for anyone: a request of
    /// its own was let in, or it was suspended, ended or crashed.
    pub fn unreserve(&mut self, victim: &str) {
        self.reserved.retain(|_, (v, _)| v != victim);
    }

    /// Whether a list of this term has been applied.
    pub fn knows(&self, term: u64) -> bool {
        self.term == term && self.listed_at.is_some()
    }

    /// How many sessions of `agent` run, serving and candidate together.
    pub fn running_of(&self, agent: &str) -> usize {
        self.running
            .keys()
            .filter(|actor| agent_of(actor).is_some_and(|(a, _)| a == agent))
            .count()
    }

    /// The server lets a request resume `actor`, or reads it running after
    /// its own last word on it: a list read before then no longer counts
    /// against it.
    pub fn resumed(&mut self, actor: &str, now: Instant) {
        self.stopped.remove(actor);
        self.runs(actor, now);
    }

    /// `actor` runs from `now`, as far as the server can tell.
    fn runs(&mut self, actor: &str, now: Instant) {
        self.crashed.remove(actor);
        self.gone.remove(actor);
        self.running.insert(
            actor.to_owned(),
            Run {
                since: now,
                seen: now,
                changed: now,
            },
        );
    }

    /// The server holds a place for `actor` at `now`: it takes it as a
    /// request let in would, though Agent Substrate reads it suspended, and
    /// keeps it until it comes back or the hold is given up
    /// ([`Life::give_up_held`]). Nothing resumed it: a list read before the
    /// server last suspended it still counts for nothing once the place is
    /// given up.
    pub fn hold(&mut self, actor: &str, now: Instant) {
        self.runs(actor, now);
        self.held.insert(actor.to_owned(), now);
    }

    /// A request for `actor` is let into the place held for it: the place is
    /// taken, and a list read before its suspend no longer counts against it.
    pub fn came_back(&mut self, actor: &str) {
        if self.held.remove(actor).is_some() {
            self.stopped.remove(actor);
        }
    }

    /// Whether a place is held for `actor` at `now`, less than `hold` ago,
    /// and nothing changed its memory since.
    pub fn held_for(&self, actor: &str, now: Instant, hold: std::time::Duration) -> bool {
        self.held.get(actor).is_some_and(|at| {
            self.running.get(actor).is_some_and(|r| r.changed == *at)
                && now.saturating_duration_since(*at) < hold
        })
    }

    /// Gives up every place held `hold` ago or longer that its session did
    /// not come back for: the session is suspended, as Agent Substrate
    /// reads it, so its place is free with no call. A hold whose session's
    /// memory changed since is dropped and frees nothing. A reservation to
    /// make room goes too once `hold` has passed since it was made, or
    /// since the find and the open of its session ended; never while they
    /// run.
    pub fn give_up_held(&mut self, now: Instant, hold: std::time::Duration) {
        self.reserved
            .retain(|_, (_, at)| at.is_none_or(|at| now.saturating_duration_since(at) < hold));
        let running = &mut self.running;
        self.held.retain(|actor, at| {
            if !running.get(actor).is_some_and(|r| r.changed == *at) {
                return false;
            }
            if now.saturating_duration_since(*at) < hold {
                return true;
            }
            running.remove(actor);
            false
        });
    }

    /// A suspend of `actor` failed, or found it between two states, at
    /// `now`: the next waits longer than the last.
    pub fn suspend_failed(&mut self, actor: &str, now: Instant) {
        let wait = self
            .backoff
            .get(actor)
            .map_or(super::SUSPEND_BACKOFF_FIRST, |(_, last)| {
                (*last * 2).min(super::SUSPEND_BACKOFF_MOST)
            });
        self.backoff.insert(actor.to_owned(), (now + wait, wait));
    }

    /// Whether a suspend of `actor` waits at `now` for an earlier one that
    /// failed.
    pub fn backing_off(&self, actor: &str, now: Instant) -> bool {
        self.backoff
            .get(actor)
            .is_some_and(|(until, _)| *until > now)
    }

    /// When the last suspend of `actor` failed, if one did and it has not
    /// been suspended since.
    pub fn failed_at(&self, actor: &str) -> Option<Instant> {
        self.backoff
            .get(actor)
            .and_then(|(until, wait)| until.checked_sub(*wait))
    }

    /// The server suspended `actor`, or found it suspended, at `now`.
    pub fn suspended(&mut self, actor: &str, now: Instant) {
        self.unreserve(actor);
        self.backoff.remove(actor);
        self.running.remove(actor);
        self.stopped.insert(actor.to_owned(), now);
        // Known suspended from now, for its expiry, without waiting for the
        // next pass's list.
        let seen = self.listed.entry(actor.to_owned()).or_insert_with(|| Seen {
            actor: actor.to_owned(),
            state: ate::ActorState::Suspended,
            changed: None,
            template: None,
        });
        seen.state = ate::ActorState::Suspended;
        seen.changed = Some(std::time::SystemTime::now());
        self.gone.remove(actor);
        // A suspended session is no longer crashed, whatever a list said,
        // and no longer on a draining worker.
        self.crashed.remove(actor);
        self.left.remove(actor);
        self.draining.remove(actor);
    }

    /// Agent Substrate reads `actor` crashed: it runs no more, and holds no
    /// place of `atOnce`.
    pub fn crash(&mut self, actor: &str, now: Instant) {
        self.unreserve(actor);
        self.backoff.remove(actor);
        self.running.remove(actor);
        self.draining.remove(actor);
        self.crashed.insert(actor.to_owned(), now);
    }

    /// `actor` was ended or deleted.
    pub fn ended(&mut self, actor: &str, now: Instant) {
        self.unreserve(actor);
        self.reserved.remove(actor);
        self.backoff.remove(actor);
        self.running.remove(actor);
        self.crashed.remove(actor);
        self.left.remove(actor);
        self.restored.remove(actor);
        self.draining.remove(actor);
        self.listed.remove(actor);
        self.stopped.remove(actor);
        self.gone.insert(actor.to_owned(), now);
    }

    /// A pass of `term` listed `seen`, after `since`: what changed since the
    /// server's last word on a session is taken from it. A session with a
    /// request in flight (`in_flight`) stays running whatever the list says:
    /// the list may have been read between the moment the server let the
    /// request in and the router's resume. A session the server suspended
    /// after `since` stays suspended whatever the list says; those the list
    /// reads running are returned, for the log. A crashed session whose
    /// revert the driver sent without getting its answer (`unanswered`)
    /// stays crashed whatever the list says, while the list has it: what
    /// the list reads may be that revert's end, which only the next revert
    /// the server asks counts and says (`Tenir-Session-Restored`).
    pub fn listed(
        &mut self,
        term: u64,
        since: Instant,
        seen: &[Seen],
        in_flight: impl Fn(&str) -> bool,
        unanswered: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        let mut kept = Vec::new();
        if term < self.term {
            return kept;
        }
        let life = self.of(term);
        let now = Instant::now();
        let wall = std::time::SystemTime::now();
        let older = |changed: Instant| changed < since;
        let mut listed = HashMap::with_capacity(seen.len());
        for s in seen {
            if agent_of(&s.actor).is_none() {
                continue;
            }
            if life.gone.get(&s.actor).is_some_and(|at| !older(*at)) {
                continue;
            }
            if matches!(
                s.state,
                ate::ActorState::Running | ate::ActorState::Resuming
            ) && !life.running.contains_key(&s.actor)
                && life.stopped.get(&s.actor).is_some_and(|at| !older(*at))
            {
                // Suspended after the list was read: what the server knows
                // of it since stays, for its expiry too.
                if let Some(word) = life.listed.get(&s.actor) {
                    listed.insert(s.actor.clone(), word.clone());
                }
                kept.push(s.actor.clone());
                continue;
            }
            listed.insert(s.actor.clone(), s.clone());
            if life.crashed.contains_key(&s.actor) && unanswered(&s.actor) {
                continue;
            }
            match s.state {
                ate::ActorState::Running | ate::ActorState::Resuming => {
                    if !life.running.contains_key(&s.actor)
                        && life.crashed.get(&s.actor).is_none_or(|at| older(*at))
                    {
                        life.crashed.remove(&s.actor);
                        // The earlier of the list's time and the actor's last
                        // change, for a save; now, for its idle time.
                        let changed = s
                            .changed
                            .and_then(|t| wall.duration_since(t).ok())
                            .and_then(|age| since.checked_sub(age))
                            .unwrap_or(since);
                        life.running.insert(
                            s.actor.clone(),
                            Run {
                                since: changed.min(since),
                                seen: now,
                                changed: since,
                            },
                        );
                    }
                }
                ate::ActorState::Crashed => {
                    // Reverted or suspended after the list was read: the
                    // crash it reads is over.
                    if life.stopped.get(&s.actor).is_some_and(|at| !older(*at)) {
                        continue;
                    }
                    if life.running.get(&s.actor).is_none_or(|r| older(r.changed)) {
                        life.running.remove(&s.actor);
                        life.crashed.entry(s.actor.clone()).or_insert(since);
                    }
                }
                _ => {
                    if life.running.get(&s.actor).is_some_and(|r| older(r.changed))
                        && !in_flight(&s.actor)
                    {
                        life.running.remove(&s.actor);
                    }
                    if life.crashed.get(&s.actor).is_some_and(|at| older(*at)) {
                        life.crashed.remove(&s.actor);
                    }
                }
            }
        }
        // A session the list lacks is gone, unless the server's word on it
        // is newer than the list.
        life.running.retain(|actor, run| {
            listed.contains_key(actor) || !older(run.changed) || in_flight(actor)
        });
        life.crashed
            .retain(|actor, at| listed.contains_key(actor) || !older(*at));
        let crashed = &life.crashed;
        life.left.retain(|actor, _| crashed.contains_key(actor));
        life.gone.retain(|_, at| !older(*at));
        // A session a list read after its suspend no longer names is gone:
        // its mark goes with it, and it is put among the gone with this
        // list's time, so that a list read before this one, applied after
        // it, does not bring it back as the mark did not.
        let named: std::collections::HashSet<&str> =
            seen.iter().map(|s| s.actor.as_str()).collect();
        let mut unnamed = Vec::new();
        life.stopped.retain(|actor, at| {
            let keep = named.contains(actor.as_str()) || !older(*at);
            if !keep {
                unnamed.push(actor.clone());
            }
            keep
        });
        for actor in unnamed {
            let at = life.gone.entry(actor).or_insert(since);
            *at = (*at).max(since);
        }
        life.listed = listed;
        life.listed_at = Some(life.listed_at.map_or(since, |at| at.max(since)));
        kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const ONE: &str = "notes--4ba13c78d3e344cc5f8a";

    fn seen(state: ate::ActorState) -> Vec<Seen> {
        vec![Seen {
            actor: ONE.to_owned(),
            state,
            changed: None,
            template: None,
        }]
    }

    fn nothing(_: &str) -> bool {
        false
    }

    /// The server suspends "one" to make room. Two lists come: one read
    /// before the suspend, which reads it running, and one read after it,
    /// which reads it suspended; the later is applied first. The earlier,
    /// applied last, does not bring "one" back among the running sessions.
    /// Fails when the server forgets its suspend once a list read after it
    /// is applied.
    #[test]
    fn a_list_read_before_a_suspend_and_applied_after_a_later_list_does_not_bring_the_session_back()
    {
        assert!(agent_of(ONE).is_some());
        let mut life = Life::default();
        let start = Instant::now();
        life.listed(1, start, &seen(ate::ActorState::Running), nothing, nothing);
        assert!(life.running.contains_key(ONE));
        let before = start + Duration::from_millis(10);
        let suspended = start + Duration::from_millis(20);
        let after = start + Duration::from_millis(30);
        life.suspended(ONE, suspended);
        life.listed(
            1,
            after,
            &seen(ate::ActorState::Suspended),
            nothing,
            nothing,
        );
        assert!(!life.running.contains_key(ONE));
        let kept = life.listed(1, before, &seen(ate::ActorState::Running), nothing, nothing);
        assert_eq!(kept, [ONE.to_owned()]);
        assert!(
            !life.running.contains_key(ONE),
            "a list read before the suspend brought it back"
        );
    }

    /// A session let into the place held for it after the server
    /// suspended it loses the suspend's mark, as one resumed for a request
    /// does. Fails when only a resume drops the mark.
    #[test]
    fn a_session_let_into_its_held_place_loses_the_suspend_s_mark() {
        let mut life = Life::default();
        let start = Instant::now();
        life.listed(1, start, &[], nothing, nothing);
        life.suspended(ONE, start + Duration::from_millis(10));
        life.hold(ONE, start + Duration::from_millis(20));
        life.came_back(ONE);
        assert!(!life.held.contains_key(ONE));
        assert!(!life.stopped.contains_key(ONE));
    }

    /// The mark of a session the server suspended goes once a list read
    /// after the suspend no longer names it, as when someone else deleted
    /// it; a list read before the suspend that lacks it changes nothing.
    /// Fails when the marks of sessions gone stay for the term.
    #[test]
    fn the_mark_of_a_session_a_later_list_does_not_name_goes() {
        let mut life = Life::default();
        let start = Instant::now();
        life.listed(1, start, &seen(ate::ActorState::Running), nothing, nothing);
        life.suspended(ONE, start + Duration::from_millis(20));
        life.listed(1, start + Duration::from_millis(10), &[], nothing, nothing);
        assert!(
            life.stopped.contains_key(ONE),
            "a list read before the suspend"
        );
        life.listed(1, start + Duration::from_millis(30), &[], nothing, nothing);
        assert!(!life.stopped.contains_key(ONE));
    }

    /// The server suspends "one"; a list read after the suspend no longer
    /// names it (someone else deleted it); then a list read before the
    /// suspend, which reads it running, is applied last. It does not bring
    /// "one" back among the running sessions. Fails when the mark goes with
    /// no word that the session is gone.
    #[test]
    fn a_list_read_before_a_suspend_applied_after_one_that_lacks_the_session_does_not_bring_it_back()
     {
        let mut life = Life::default();
        let start = Instant::now();
        life.listed(1, start, &seen(ate::ActorState::Running), nothing, nothing);
        let before = start + Duration::from_millis(10);
        life.suspended(ONE, start + Duration::from_millis(20));
        life.listed(1, start + Duration::from_millis(30), &[], nothing, nothing);
        assert!(!life.stopped.contains_key(ONE));
        life.listed(1, before, &seen(ate::ActorState::Running), nothing, nothing);
        assert!(
            !life.running.contains_key(ONE),
            "a list read before the suspend brought back a session a later list lacked"
        );
        // A list read later than the one that lacked it, which names it
        // running, is the server's to take: it runs again.
        life.listed(
            1,
            start + Duration::from_millis(40),
            &seen(ate::ActorState::Running),
            nothing,
            nothing,
        );
        assert!(life.running.contains_key(ONE));
    }

    /// A session resumed for a request after the server suspended it is
    /// read running again by a later list, as before; a place held for it
    /// keeps the server's word on its suspend.
    #[test]
    fn a_resume_for_a_request_drops_the_suspend_s_mark_and_a_hold_does_not() {
        let mut life = Life::default();
        let start = Instant::now();
        life.listed(1, start, &[], nothing, nothing);
        life.suspended(ONE, start + Duration::from_millis(10));
        life.hold(ONE, start + Duration::from_millis(20));
        assert!(life.stopped.contains_key(ONE), "a hold is no resume");
        life.resumed(ONE, start + Duration::from_millis(30));
        assert!(!life.stopped.contains_key(ONE));
        life.running.clear();
        life.listed(
            1,
            start + Duration::from_millis(5),
            &seen(ate::ActorState::Running),
            nothing,
            nothing,
        );
        assert!(life.running.contains_key(ONE));
    }
}
