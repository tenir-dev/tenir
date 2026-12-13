// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Which of a team's two session drivers acts (spec section 7: "two
//! replicas, of which the one holding a lease answers the door"; design
//! 19.9).
//!
//! The lease is a Kubernetes Lease in the team's runs namespace, taken and
//! renewed with the keeper's writes ([`tenir_cluster::lease`]): every write
//! carries the version it read, so two drivers cannot both take it.
//! [`Leadership`] adds what makes it safe to act on:
//!
//! - **15 seconds, renewed every 5** ([`Timing::default`]). A replica that
//!   does not hold the lease looks every second, so a lease handed back is
//!   taken within a second or two.
//! - **Freshness by what this replica saw.** A replica judges another's
//!   lease stale by how long it has itself seen it unchanged (its
//!   `resourceVersion`, which every renewal changes), on its own monotonic
//!   clock ([`Watch`]). It never compares the holder's renewal time with its
//!   own clock, so a holder whose clock is minutes off, either way, neither
//!   loses the lease while it renews nor keeps it after it stops.
//! - **Acting ends before the lease can be taken.** A driver acts from a
//!   renewal that succeeded until `margin` before the lease would run out,
//!   counted from before the renewal was sent, so a slow answer never makes
//!   it think it holds the lease for longer. The other replica takes the
//!   lease only after it has seen it unchanged for the whole duration, which
//!   starts no sooner than the renewal was written. Between the two lies the
//!   margin.
//! - **A suspended node's lost time is counted, where its wall clock shows
//!   it.** The monotonic clock does not run while the node is suspended, and
//!   a replica that wakes would believe its lease. So it compares its own
//!   two clocks: when its wall clock has moved ahead of its monotonic clock
//!   by more than the margin since the last renewal that answered was sent,
//!   it treats its lease as lapsed until its next renewal answers. It never
//!   compares the holder's clock with its own. What this cannot see: a pause
//!   after which the wall clock does not jump ahead (a pause whose lost time
//!   the wall clock makes up later by slewing, rather than at once), and as
//!   much of a suspend as the wall clock was stepped back in the same time.
//!   What it costs: a wall clock stepped forward by more than the margin
//!   (NTP stepping a clock that was that far off) stops a healthy leader as
//!   a suspend does. Serving and acting fall together, writes in flight are
//!   given up, and it acts again, in a new term, when the renewal it sends
//!   at its next look (within a second) answers.
//! - **A failed renewal does not stop the leader.** Renewals are timed from
//!   their start, every `renew_every`. One that fails, or meets a conflict on
//!   this replica's own lease, is tried again within `look_every`. One with
//!   no answer within `attempt` is kept, and another is sent beside it;
//!   whichever answers counts, from when it was sent. [`Timing`] says how
//!   long the leader keeps acting, and serving, through each.
//! - **Writes stop when acting stops.** [`Leadership`] is the guard of the
//!   driver's client ([`tenir_substrate::control::Guard`]): every write asks
//!   it first, a repeat too, and a write in flight is given up the moment
//!   acting ends ([`Leadership::lapsed`]).
//! - **Serving only while acting** ([`Leadership::serving`]), and not for
//!   the last `serve_lead` of it, so that the door, which will ask whether a
//!   replica serves by gRPC's health check on the driver's port, stops
//!   sending to it before it stops acting. The pod's readiness does not
//!   follow the lease ([`Leadership::ready`]): the standby is ready too, so
//!   that a Deployment can roll them (design 19.9). A replica is ready once
//!   a look at the lease has **answered** (it holds the lease, or another
//!   does), and from then on, through later failures too; one that has
//!   never read the lease with an answer (a missing Role, no way to the API
//!   server) is never ready, so a rollout that ships such a fault stops
//!   before the old replicas go (S39 a).
//! - **A stop hands the lease back.** [`Leadership::run`] stops acting at
//!   once when asked to stop, even in the middle of a renewal, drops the
//!   renewals it has in flight, and then gives the lease back, within
//!   `renew_every`. A renewal dropped after its write was sent may still
//!   land: it carries the version its read saw, so it lands before the
//!   hand-back's read (which then hands back what it wrote), between the
//!   hand-back's read and write (whose conflict makes the hand-back read
//!   again and try once more), or not at all (the hand-back's write moved
//!   the version, and the late write meets a conflict). None of these makes
//!   this replica act again, since it is stopped for good (S39 c).

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use tenir_cluster::Writer;
use tenir_cluster::lease::{LeaseConfig, Taken};
use tenir_record::agent::DRIVER_SERVE_LEAD_MS;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::Error;

/// A lease that a driver takes, renews and gives back.
pub trait Lease: Send + Sync + 'static {
    /// Takes the lease, or renews it if this holder has it. A lease that
    /// this holder has seen unchanged for its whole duration is taken over.
    /// [`Taken::ByOther`] only for a lease read as another's and fresh: a
    /// write that meets a conflict is an error, which the next try decides
    /// by reading again ([`conflict`]).
    fn take(&self) -> impl Future<Output = Result<Taken, Error>> + Send;

    /// Reads the lease and writes nothing: who holds it, when another holder
    /// does and its lease is judged fresh as [`Lease::take`] would judge it;
    /// `None` when a take would write (nobody holds it, its holder stopped
    /// renewing it, or it is this holder's). For a replica that may look but
    /// not take ([`Leadership::taking_only_while`]).
    fn look(&self) -> impl Future<Output = Result<Option<String>, Error>> + Send;

    /// Gives the lease back, if this holder has it.
    fn release(&self) -> impl Future<Output = Result<(), Error>> + Send;
}

/// What a take whose write met a conflict (the API's 409) returns: another
/// write of the lease came between its read and its write. That other write
/// may be this replica's own, an earlier renewal whose answer it stopped
/// waiting for but which the API server still committed. So a conflict says
/// nothing about who holds the lease: the replica goes on as after any
/// failed renewal, and the next try reads again.
pub fn conflict() -> Error {
    Error::Invalid(
        "the lease's write met a conflict: the lease was written between this renewal's read and its write, maybe by an earlier renewal of this replica's; the next try reads it again"
            .into(),
    )
}

/// How long the lease lasts and how it is kept (design 19.9).
///
/// The seconds below are the default lease's: 15 s, renewed every 5 s, a
/// 5 s margin, a serving lead of [`DRIVER_SERVE_LEAD_MS`] (2 s: what the
/// door's health check can go on believing a replica, design 19.9), a look
/// every second, and 2.5 s before a renewal with no answer has another sent
/// beside it. With
/// `tenir session-driver --lease-seconds`, each but the look is the same
/// share of the lease as here (a renewal every third, a margin of a third,
/// a lead of 2/15, `attempt` a sixth), so the times scale with it.
///
/// Let `S` be the moment the last renewal that answered was sent. The
/// replica acts until `S + 10` and serves until `S + 8`; its next renewal
/// is sent at `S + 5`, whatever the last one took.
///
/// - **Renewals that fail at once**: the API answers an error, a conflict
///   on this replica's own lease included, or the connection is refused.
///   Each is tried again a second after it was sent: at `S + 5`, `+ 6`,
///   `+ 7`, `+ 8`, `+ 9`. Serving falls at `S + 8` when the tries at
///   `S + 5`, `+ 6` and `+ 7` have all failed; acting falls at `S + 10`
///   when all five have.
/// - **Renewals that hang.** One with no answer within `attempt` is kept,
///   and another is sent beside it at once, and so every `attempt` while
///   none has answered: at `S + 5`, `+ 7.5`, `+ 10`. Each lives until its
///   answer could no longer give any acting (`duration - margin` after it
///   was sent). When all hang, serving falls at `S + 8` and acting at
///   `S + 10`.
/// - **Renewals that are slow and answer.** Whichever answers first counts,
///   from when it was sent, so a renewal that takes `L` and answers keeps
///   the leader on whatever `L` is, as long as it answers in time. With
///   every renewal taking `L`: up to 3 s, nothing falls. Above 3 s, serving
///   falls from `S + 8` until the renewal sent at `S + 5` answers, at
///   `S + 5 + L`: `L - 3` s of every 5. Above 5 s acting falls too, from
///   `S + 10`, and each time it comes back the term moves. From 10 s on the
///   replica never acts.
/// - **Only a lease read as another's, and fresh, makes the replica a
///   standby at once.** Then serving and acting fall together, with no
///   lead, as they do when the replica is stopped and when its wall clock
///   shows its node was suspended (see the module).
///
/// What a renewal gives never goes backward: an answer from a renewal sent
/// before the last one that answered changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// How long the lease lasts without a renewal.
    pub duration: Duration,
    /// How often the holder renews it, counted from when each renewal was
    /// sent, and how long a stop may take to hand it back.
    pub renew_every: Duration,
    /// How long one renewal may go without an answer before another is
    /// sent beside it.
    pub attempt: Duration,
    /// How long before the lease runs out the holder stops acting.
    pub margin: Duration,
    /// How often a replica that does not hold the lease looks at it.
    pub look_every: Duration,
    /// How long before it stops acting a replica stops serving.
    pub serve_lead: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            duration: Duration::from_secs(15),
            renew_every: Duration::from_secs(5),
            attempt: Duration::from_millis(2500),
            margin: Duration::from_secs(5),
            look_every: Duration::from_secs(1),
            serve_lead: Duration::from_millis(DRIVER_SERVE_LEAD_MS),
        }
    }
}

/// What a renewal found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    /// This driver holds the lease and acts.
    Leading,
    /// Another driver holds it, or this driver does not act for now.
    Standby { holder: String },
    /// This driver was stopped: it acts no more, whatever the lease says.
    Stopped,
}

/// How long this replica has seen another holder's lease unchanged, on its
/// own monotonic clock: what it judges the lease's freshness by (design
/// 19.9). It never reads the holder's clock.
#[derive(Debug, Default)]
pub struct Watch(Mutex<Option<(String, Instant)>>);

impl Watch {
    /// Whether another holder's lease, last written as `version`, still
    /// holds: until this replica has seen that same version for `duration`,
    /// counted from the first time it saw it. A new version, a renewal,
    /// starts the count again.
    pub fn fresh(&self, version: &str, duration: Duration) -> bool {
        let now = Instant::now();
        let mut seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match &*seen {
            Some((v, since)) if v == version => now.duration_since(*since) < duration,
            _ => {
                *seen = Some((version.to_owned(), now));
                true
            }
        }
    }
}

/// The Kubernetes Lease of a team's session drivers.
pub struct KubeLease {
    writer: Writer,
    config: LeaseConfig,
    watch: Watch,
}

impl KubeLease {
    /// `holder` is this replica's own name, such as its pod's.
    pub fn new(writer: Writer, namespace: &str, name: &str, holder: &str, timing: Timing) -> Self {
        Self {
            writer,
            config: LeaseConfig {
                namespace: namespace.to_owned(),
                name: name.to_owned(),
                holder: holder.to_owned(),
                duration: timing.duration,
            },
            watch: Watch::default(),
        }
    }
}

impl Lease for KubeLease {
    /// The keeper's take, judged by this replica's [`Watch`]. The keeper
    /// reads a conflict as the lease taken by another; here it is an error
    /// ([`conflict`]), and only a lease read as another's and judged fresh
    /// is [`Taken::ByOther`]. The keeper's own take is unchanged.
    async fn take(&self) -> Result<Taken, Error> {
        let judged_fresh = AtomicBool::new(false);
        let taken = self
            .writer
            .take_lease_judged(&self.config, SystemTime::now(), |seen| {
                let fresh = self.watch.fresh(&seen.version, seen.duration);
                judged_fresh.store(fresh, Ordering::SeqCst);
                fresh
            })
            .await?;
        match taken {
            // Not judged fresh, yet another's: its write met a conflict.
            Taken::ByOther { .. } if !judged_fresh.load(Ordering::SeqCst) => Err(conflict()),
            taken => Ok(taken),
        }
    }

    async fn look(&self) -> Result<Option<String>, Error> {
        Ok(self
            .writer
            .look_at_lease_judged(&self.config, |seen| {
                self.watch.fresh(&seen.version, seen.duration)
            })
            .await?)
    }

    /// A hand-back that meets a renewal of this replica's still on its way
    /// reads again and tries once more, and is an error while the lease is
    /// still this replica's ([`Writer::hand_back_lease`]).
    async fn release(&self) -> Result<(), Error> {
        Ok(self.writer.hand_back_lease(&self.config).await?)
    }
}

/// This replica's wall clock: [`SystemTime::now`], or a clock a test moves.
pub type WallClock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// What the last good renewal gave.
#[derive(Debug, Clone, Copy)]
struct Until {
    /// The end of acting, on the monotonic clock.
    end: Instant,
    /// When that renewal was sent, by the monotonic clock and by the wall
    /// clock, read together.
    sent: Instant,
    sent_wall: SystemTime,
}

/// Whether this driver may act now.
pub struct Leadership<L> {
    lease: L,
    timing: Timing,
    wall: WallClock,
    state: Mutex<State>,
    /// What the last good renewal gave: `None` when this driver may not
    /// act. Watched by the writes in flight.
    until: watch::Sender<Option<Until>>,
    /// How many times the loop has looked at the lease, a failed look
    /// included.
    looks: watch::Sender<u64>,
    /// Whether a look at the lease has answered once: this replica holds it,
    /// or another does. What makes the pod ready (design 19.9).
    answered_once: AtomicBool,
    /// Whether this replica may take the lease now, when it does not act:
    /// else it only looks ([`Leadership::taking_only_while`]).
    may_take: Box<dyn Fn() -> bool + Send + Sync>,
}

#[derive(Default)]
struct State {
    /// Who held the lease when it last looked, if not this driver.
    holder: Option<String>,
    /// The stretches of acting so far: one more each time this driver
    /// starts to act after a time it did not.
    term: u64,
    /// When the present term began, by the monotonic clock.
    term_since: Option<Instant>,
    /// Who held the lease when this replica last looked before its present
    /// term began, if another did.
    took_from: Option<String>,
    /// When the stretch began in which no other replica is known to have
    /// acted ([`Leadership::alone_since`]).
    alone_since: Option<Instant>,
    /// Whether a look since this replica last acted read the lease as
    /// another holder's.
    other_seen: bool,
    /// Stopped for good: it acts no more.
    stopped: bool,
    /// When the loop that keeps the lease last went round.
    turned: Option<Instant>,
    /// When the renewal sent last, of those that answered, was sent: an
    /// answer from one sent before it says nothing newer.
    answered: Option<Instant>,
}

/// One renewal in flight in [`Leadership::run`]: when it was sent, by both
/// clocks, and its answer, or `None` when it had none in its time.
type Attempt = (Instant, SystemTime, Option<Result<Taken, Error>>);

impl<L: Lease> Leadership<L> {
    pub fn new(lease: L, timing: Timing) -> Self {
        Self {
            lease,
            timing,
            wall: Arc::new(SystemTime::now),
            state: Mutex::new(State::default()),
            until: watch::channel(None).0,
            looks: watch::channel(0).0,
            answered_once: AtomicBool::new(false),
            may_take: Box::new(|| true),
        }
    }

    /// The same, for a replica that may take the lease only while `may_take`
    /// says so (design 19.9: a replica whose port for the door cannot serve
    /// does not lead). While it says no, and this replica does not act, each
    /// renewal is a look ([`Lease::look`]): it reads the lease and writes
    /// nothing, so a look that answers still makes the replica ready, and a
    /// replica that reads a free lease does not take it. A replica that
    /// acts renews whatever `may_take` says: this does not make a leader
    /// give the lease up.
    #[must_use]
    pub fn taking_only_while(
        mut self,
        may_take: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.may_take = Box::new(may_take);
        self
    }

    /// The same, with `wall` for this replica's wall clock: for the tests
    /// that move it.
    #[must_use]
    pub fn with_wall_clock(
        mut self,
        wall: impl Fn() -> SystemTime + Send + Sync + 'static,
    ) -> Self {
        self.wall = Arc::new(wall);
        self
    }

    /// Ends once [`Leadership::run`] has looked at the lease once, whatever
    /// it found, a look that failed or had no answer included. Readiness
    /// asks more: a look that answered ([`Leadership::ready`]).
    pub async fn first_look(&self) {
        let mut looks = self.looks.subscribe();
        let _ = looks.wait_for(|n| *n > 0).await;
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn timing(&self) -> Timing {
        self.timing
    }

    /// Takes or renews the lease. An error (the API does not answer, or the
    /// write met a conflict) leaves what this driver knew as it was: it goes
    /// on acting until the margin before the lease's end, and no longer.
    pub async fn renew(&self) -> Result<Role, Error> {
        if self.state().stopped {
            return Ok(Role::Stopped);
        }
        let sent = Instant::now();
        let sent_wall = (self.wall)();
        let taken = self.take_or_look().await?;
        Ok(self.answer(sent, sent_wall, taken))
    }

    /// A take, or only a look while this replica does not act and may not
    /// take ([`Leadership::taking_only_while`]). A look's answer is as a
    /// take's that found the lease another's: this replica does not act, and
    /// the holder is empty when nobody holds it.
    async fn take_or_look(&self) -> Result<Taken, Error> {
        if self.acting() || (self.may_take)() {
            return self.lease.take().await;
        }
        let holder = self.lease.look().await?;
        Ok(Taken::ByOther {
            holder: holder.unwrap_or_default(),
        })
    }

    /// What a renewal sent at `sent` found. Only an answer from the renewal
    /// sent last, of those that answered so far, counts: an older one's is
    /// older news, and what acting it gives ends sooner.
    fn answer(&self, sent: Instant, sent_wall: SystemTime, taken: Taken) -> Role {
        let mut state = self.state();
        if state.stopped {
            return Role::Stopped;
        }
        self.answered_once.store(true, Ordering::SeqCst);
        if state.answered.is_some_and(|newer| sent < newer) {
            return if self.acting() {
                Role::Leading
            } else {
                Role::Standby {
                    holder: state.holder.clone().unwrap_or_default(),
                }
            };
        }
        state.answered = Some(sent);
        match taken {
            Taken::Held => {
                if !self.acting() {
                    let now = Instant::now();
                    state.term += 1;
                    state.term_since = Some(now);
                    state.took_from = state.holder.clone();
                    if state.term == 1 || state.other_seen {
                        state.alone_since = Some(now);
                    }
                    state.other_seen = false;
                }
                state.holder = None;
                self.until.send_replace(Some(Until {
                    end: sent + self.timing.duration.saturating_sub(self.timing.margin),
                    sent,
                    sent_wall,
                }));
                Role::Leading
            }
            Taken::ByOther { holder } => {
                state.holder = Some(holder.clone()).filter(|h| !h.is_empty());
                state.other_seen |= state.holder.is_some();
                self.until.send_replace(None);
                Role::Standby { holder }
            }
        }
    }

    /// Which stretch of acting this is: it changes each time this driver
    /// starts to act after a time it did not, when the other replica may
    /// have acted in between. What the driver keeps in memory about
    /// Substrate holds within one term.
    pub fn term(&self) -> u64 {
        self.state().term
    }

    /// When the present term began, on the monotonic clock: `None` before
    /// this replica first acted.
    pub fn term_since(&self) -> Option<Instant> {
        self.state().term_since
    }

    /// Who held the lease, as this replica last saw it, before its present
    /// term began: `None` when it saw it free, or held by nobody else.
    pub fn took_from(&self) -> Option<String> {
        self.state().took_from.clone()
    }

    /// Since when no other replica is known to have acted: the start of this
    /// replica's first term, or of the latest term it took from another
    /// holder. A term that follows a lapse of this replica's own, with no
    /// other holder seen in between (a renewal that came late, a lease it
    /// gave back and took again), keeps it: what this replica keeps in
    /// memory of its own acts still covers the stretch. `None` before it
    /// first acted.
    ///
    /// What this cannot see: another replica that took the lease and gave
    /// it back between two looks of this one (a second apart, while it does
    /// not act), or while this one's looks failed and the other's writes
    /// went through.
    pub fn alone_since(&self) -> Option<Instant> {
        self.state().alone_since
    }

    /// Whether this driver holds the lease, as far as it can tell.
    pub fn acting(&self) -> bool {
        self.holds_for(Duration::ZERO)
    }

    /// Whether the door may send this replica its questions: while it acts,
    /// except the last `serve_lead` of it, so that serving ends before
    /// acting does when a lease lapses. A stopped replica never serves. The
    /// door will ask it by gRPC's health check on the driver's port (design
    /// 19.9).
    pub fn serving(&self) -> bool {
        !self.state().stopped && self.holds_for(self.timing.serve_lead)
    }

    /// Whether the pod is ready, which says nothing of who leads: a look at
    /// the lease has answered once (this replica holds it, or another does),
    /// its loop still goes round ([`Leadership::alive`]), and it has not been
    /// stopped. The leader and the standby are ready alike, so that a
    /// Deployment can roll them (design 19.9).
    ///
    /// A look that failed or had no answer does not make it ready (S39 a):
    /// a replica that can never read the lease (a missing Role, no way to
    /// the API server, a wrong namespace) is never ready, so a rollout that
    /// ships such a fault stops before the Deployment takes the old
    /// replicas away. Once one look has answered, the replica stays ready
    /// through every later failure, an outage of the API server included,
    /// until it stops.
    pub fn ready(&self) -> bool {
        self.answered_once.load(Ordering::SeqCst) && !self.state().stopped && self.alive()
    }

    /// Whether this driver will still act `ahead` from now, by its last good
    /// renewal, and its wall clock has not run ahead of its monotonic clock
    /// by more than the margin since that renewal was sent.
    fn holds_for(&self, ahead: Duration) -> bool {
        let Some(until) = *self.until.borrow() else {
            return false;
        };
        let now = Instant::now();
        if now + ahead >= until.end {
            return false;
        }
        !self.suspended(&until, now)
    }

    /// Whether the time since `until.sent` holds a stretch the monotonic
    /// clock did not count, longer than the margin: the node was suspended,
    /// or its wall clock was stepped ahead. Either way the lease is treated
    /// as lapsed until the next renewal answers. A wall clock set back counts
    /// as nothing, and hides as much of a suspend. See the module for what
    /// this cannot see.
    fn suspended(&self, until: &Until, now: Instant) -> bool {
        let wall_gone = (self.wall)()
            .duration_since(until.sent_wall)
            .unwrap_or(Duration::ZERO);
        let counted = now.saturating_duration_since(until.sent);
        wall_gone.saturating_sub(counted) > self.timing.margin
    }

    /// Whether the loop that keeps the lease still goes round, held or not:
    /// what the pod's liveness answers. Each round is bounded (a renewal is
    /// sent at least every `renew_every`, or every `attempt` while none
    /// answers), so a loop that has not gone round in six renewal periods
    /// is stuck. Before the loop's first round it is alive.
    pub fn alive(&self) -> bool {
        self.state()
            .turned
            .is_none_or(|t| t.elapsed() < self.timing.renew_every * 6)
    }

    /// Ok while this driver acts, else why not. Everything that changes
    /// Substrate asks first.
    pub fn require(&self) -> Result<(), Error> {
        if self.acting() {
            Ok(())
        } else {
            Err(Error::NotLeader {
                holder: self.state().holder.clone(),
            })
        }
    }

    /// Ends when this driver stops acting: at once if it does not act now,
    /// else at the end of what its last renewal gave it, unless a renewal
    /// gives it more first, or when it is stopped or another holds the lease.
    /// It looks at the clocks at least every `look_every` too, so that a
    /// suspend of the node ([`Leadership::acting`]) ends it within that.
    pub async fn lapsed(&self) {
        let mut until = self.until.subscribe();
        loop {
            let end = (*until.borrow_and_update()).map(|u| u.end);
            let Some(end) = end.filter(|_| self.acting()) else {
                return;
            };
            let wake = end.min(Instant::now() + self.timing.look_every);
            tokio::select! {
                () = tokio::time::sleep_until(wake) => {}
                changed = until.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
            }
        }
    }

    /// Stops acting at once, for good: serving falls, every write in flight
    /// is given up, and no renewal makes it act again.
    pub fn stop(&self) {
        self.state().stopped = true;
        self.until.send_replace(None);
    }

    /// For the tests that take the lease from a replica: it stops acting at
    /// once and gives the lease back, and may take it again at its next
    /// renewal. Only for a replica whose [`Leadership::run`] is not running:
    /// a renewal in flight could take the lease again after the release. A
    /// running replica gives it back by its stop.
    #[cfg(test)]
    pub(crate) async fn give_back(&self) -> Result<(), Error> {
        self.until.send_replace(None);
        self.lease.release().await
    }

    /// One renewal, as [`Leadership::run`] keeps it: it lives until its
    /// answer could no longer give any acting, `duration - margin` after it
    /// was sent.
    async fn attempt(&self, sent: Instant) -> Attempt {
        let sent_wall = (self.wall)();
        let life = self.timing.duration.saturating_sub(self.timing.margin);
        let answer = tokio::time::timeout_at(sent + life, self.take_or_look())
            .await
            .ok();
        (sent, sent_wall, answer)
    }

    /// When the next renewal of a lease this driver holds is due:
    /// `renew_every` after the renewal that gave what it holds was sent.
    fn renewal_due(&self) -> Option<Instant> {
        self.acting()
            .then(|| (*self.until.borrow()).map(|u| u.sent + self.timing.renew_every))
            .flatten()
    }

    /// Renews every `renew_every` while this driver holds the lease,
    /// counted from when each renewal was sent, and looks every `look_every`
    /// while it does not, until `stop` is done.
    ///
    /// - A renewal that fails, a conflict included, is tried again
    ///   `look_every` after it was sent.
    /// - A renewal with no answer after `attempt` is kept, and another is
    ///   sent beside it, so that a slow API server still renews: whichever
    ///   answers counts, from when it was sent ([`Timing`]). Each lives until
    ///   its answer could give no acting.
    /// - Between renewals it looks at the clocks every `look_every`, and
    ///   renews at once when it finds it no longer acts (a suspend of the
    ///   node).
    /// - A stop is seen at once, in the middle of a renewal too. Then it
    ///   stops acting ([`Leadership::stop`]), drops the renewals still in
    ///   flight, and gives the lease back, within `renew_every`: the other
    ///   replica takes it at its next look, a second or two later, however
    ///   slow the renewals were. Why a dropped renewal cannot take the lease
    ///   back: see the module (S39 c).
    ///
    /// `on_error` hears every renewal that failed or had no answer within
    /// `attempt`, and a hand-back that failed or did not happen.
    pub async fn run(&self, stop: impl Future<Output = ()>, mut on_error: impl FnMut(&Error)) {
        tokio::pin!(stop);
        let late = |what: &str, limit: Duration| {
            Error::Invalid(format!(
                "the lease's {what} had no answer within {} s",
                limit.as_secs_f64()
            ))
        };
        let mut attempts = FuturesUnordered::new();
        // When the next renewal may be sent.
        let mut due = Instant::now();
        // The renewal sent last, while it has neither answered nor run out
        // of `attempt`: no other is sent meanwhile.
        let mut waiting: Option<Instant> = None;
        let mut newest = due;
        'turns: loop {
            let now = Instant::now();
            if waiting.is_some_and(|sent| now >= sent + self.timing.attempt) {
                on_error(&late("renewal", self.timing.attempt));
                self.looks.send_modify(|n| *n += 1);
                waiting = None;
            }
            if waiting.is_none() && now >= due {
                self.state().turned = Some(now);
                newest = now;
                waiting = Some(now);
                attempts.push(self.attempt(now));
                continue;
            }
            let acting = self.acting();
            let mut wake = waiting.map_or(due, |sent| sent + self.timing.attempt);
            if acting {
                wake = wake.min(now + self.timing.look_every);
            }
            tokio::select! {
                biased;
                () = &mut stop => break 'turns,
                Some((sent, sent_wall, answer)) = attempts.next(), if !attempts.is_empty() => {
                    if waiting == Some(sent) {
                        waiting = None;
                    }
                    match answer {
                        // Run out with no answer: said when it was late.
                        None => {}
                        Some(Err(e)) => {
                            on_error(&e);
                            // Tried again a look after it was sent, and not
                            // before a renewal of a lease held is due anyway.
                            if sent == newest {
                                due = (sent + self.timing.look_every)
                                    .max(self.renewal_due().unwrap_or(sent));
                            }
                        }
                        Some(Ok(taken)) => {
                            self.answer(sent, sent_wall, taken);
                            due = self
                                .renewal_due()
                                .unwrap_or(newest + self.timing.look_every);
                        }
                    }
                    self.looks.send_modify(|n| *n += 1);
                }
                () = tokio::time::sleep_until(wake) => {
                    if acting && !self.acting() {
                        due = Instant::now();
                    }
                }
            }
        }
        self.stop();
        // The renewals still in flight are dropped, not waited for: a read
        // that has not answered sends no write, and a write already sent
        // carries the version its read saw, which the hand-back's own write
        // supersedes (see the module).
        drop(attempts);
        let handed = tokio::time::timeout(self.timing.renew_every, self.lease.release()).await;
        match handed {
            Ok(Ok(())) => {}
            Ok(Err(e)) => on_error(&e),
            Err(_) => on_error(&late("release", self.timing.renew_every)),
        }
    }
}

/// The driver's writes ask its lease (design 19.9): see the module.
impl<L: Lease> tenir_substrate::control::Guard for Leadership<L> {
    fn check(&self) -> Result<(), String> {
        self.require().map_err(|e| e.to_string())
    }

    fn lapsed(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(Leadership::lapsed(self))
    }
}

/// A lease kept in memory, for the tests of this crate and of those that
/// use the driver. The holders that share one store compete for it as two
/// replicas compete for a Lease, on tokio's clock: each take reads the
/// lease, then writes it with a compare-and-swap on the version it read,
/// and a write that meets another is a [`conflict`]. They judge its
/// freshness as [`KubeLease`] does: by how long each has seen it unchanged
/// ([`Watch`]). Each holder writes its renewal time by a clock of its own,
/// which may be off ([`memory::Memory::holder_off_by`]); nobody reads it to
/// judge.
pub mod memory {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    struct Held {
        holder: String,
        /// What changes with every write, as a Lease's `resourceVersion`.
        version: u64,
        duration: Duration,
        /// The renewal time as the holder's own clock wrote it.
        renewed_by_its_clock: SystemTime,
        /// When it was written, on tokio's clock: for [`Memory::holder_now`]
        /// alone, which tells a test the truth.
        written: Instant,
    }

    #[derive(Default)]
    struct Store {
        held: Mutex<Option<Held>>,
        versions: std::sync::atomic::AtomicU64,
        broken: AtomicBool,
        /// When the store's tokio clock started, for the holders' wall
        /// clocks.
        origin: std::sync::OnceLock<Instant>,
    }

    /// The Lease that the holders compete for.
    #[derive(Clone, Default)]
    pub struct Memory(Arc<Store>);

    /// A clock off by some seconds, either way.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Off {
        Behind(Duration),
        Ahead(Duration),
    }

    impl Memory {
        pub fn new() -> Self {
            Self::default()
        }

        /// A replica named `holder`, whose clock is right.
        pub fn holder(&self, holder: &str, duration: Duration) -> MemoryLease {
            self.holder_off_by(holder, duration, Off::Ahead(Duration::ZERO))
        }

        /// A replica named `holder`, whose wall clock is `off`.
        pub fn holder_off_by(&self, holder: &str, duration: Duration, off: Off) -> MemoryLease {
            MemoryLease {
                store: self.clone(),
                holder: holder.to_owned(),
                duration,
                off,
                watch: Watch::default(),
            }
        }

        /// While broken, every call fails, as when the API does not answer.
        pub fn break_api(&self, broken: bool) {
            self.0.broken.store(broken, Ordering::SeqCst);
        }

        /// Who holds the lease, and whether it is still fresh, by the true
        /// time since it was written.
        pub fn holder_now(&self) -> Option<String> {
            let held = self.0.held.lock().expect("the lease");
            held.as_ref()
                .filter(|h| !h.holder.is_empty() && h.written.elapsed() < h.duration)
                .map(|h| h.holder.clone())
        }

        /// The renewal time the holder wrote, by its own clock.
        pub fn renewed_at(&self) -> Option<SystemTime> {
            let held = self.0.held.lock().expect("the lease");
            held.as_ref().map(|h| h.renewed_by_its_clock)
        }

        /// The lease's version, which every write changes: `None` before
        /// the first.
        pub fn version(&self) -> Option<u64> {
            let held = self.0.held.lock().expect("the lease");
            held.as_ref().map(|h| h.version)
        }
    }

    pub struct MemoryLease {
        store: Memory,
        holder: String,
        duration: Duration,
        off: Off,
        watch: Watch,
    }

    /// What a take read: the version to write over, or another's fresh
    /// lease.
    enum Read {
        Write(Option<u64>),
        Other(String),
    }

    impl MemoryLease {
        fn check(&self) -> Result<(), Error> {
            if self.store.0.broken.load(Ordering::SeqCst) {
                Err(Error::Invalid("the lease's API does not answer".into()))
            } else {
                Ok(())
            }
        }

        /// This holder's wall clock: tokio's, from the day of the cluster
        /// checks, off as it is.
        fn wall_clock(&self) -> SystemTime {
            let origin = *self.store.0.origin.get_or_init(Instant::now);
            let true_time = SystemTime::UNIX_EPOCH
                + Duration::from_secs(1_796_515_200)
                + Instant::now().duration_since(origin);
            match self.off {
                Off::Behind(by) => true_time - by,
                Off::Ahead(by) => true_time + by,
            }
        }

        /// A take's read: another's lease, judged fresh, or the version to
        /// write over.
        fn read(&self) -> Result<Read, Error> {
            self.check()?;
            let held = self.store.0.held.lock().expect("the lease");
            match held.as_ref() {
                Some(h)
                    if h.holder != self.holder
                        && !h.holder.is_empty()
                        && self.watch.fresh(&h.version.to_string(), h.duration) =>
                {
                    Ok(Read::Other(h.holder.clone()))
                }
                h => Ok(Read::Write(h.map(|h| h.version))),
            }
        }

        /// A take's write, if the lease is still at the version read: else
        /// a [`conflict`].
        fn write(&self, read: Option<u64>) -> Result<Taken, Error> {
            self.check()?;
            let mut held = self.store.0.held.lock().expect("the lease");
            if held.as_ref().map(|h| h.version) != read {
                return Err(conflict());
            }
            *held = Some(Held {
                holder: self.holder.clone(),
                version: self.store.0.versions.fetch_add(1, Ordering::SeqCst) + 1,
                duration: self.duration,
                renewed_by_its_clock: self.wall_clock(),
                written: Instant::now(),
            });
            Ok(Taken::Held)
        }

        /// A take whose write lands `after` its read, as a renewal whose
        /// write is slow at the API server: a write of the lease between the
        /// two, by either replica, makes it meet a [`conflict`].
        pub async fn take_with_write_after(&self, after: Duration) -> Result<Taken, Error> {
            match self.read()? {
                Read::Other(holder) => Ok(Taken::ByOther { holder }),
                Read::Write(version) => {
                    tokio::time::sleep(after).await;
                    self.write(version)
                }
            }
        }

        /// A take that meets a conflict on this holder's own lease: between
        /// its read and its write, an earlier write of this holder's lands,
        /// as a renewal it stopped waiting for but which the API server
        /// still committed.
        pub async fn take_meeting_own_write(&self) -> Result<Taken, Error> {
            match self.read()? {
                Read::Other(holder) => Ok(Taken::ByOther { holder }),
                Read::Write(version) => {
                    let landed = self.write(version)?;
                    debug_assert_eq!(landed, Taken::Held);
                    self.write(version)
                }
            }
        }
    }

    impl Lease for MemoryLease {
        async fn take(&self) -> Result<Taken, Error> {
            match self.read()? {
                Read::Other(holder) => Ok(Taken::ByOther { holder }),
                Read::Write(version) => self.write(version),
            }
        }

        async fn look(&self) -> Result<Option<String>, Error> {
            match self.read()? {
                Read::Other(holder) => Ok(Some(holder)),
                Read::Write(_) => Ok(None),
            }
        }

        async fn release(&self) -> Result<(), Error> {
            self.check()?;
            let mut held = self.store.0.held.lock().expect("the lease");
            if let Some(h) = held.as_mut()
                && h.holder == self.holder
            {
                h.holder.clear();
                h.version = self.store.0.versions.fetch_add(1, Ordering::SeqCst) + 1;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use tokio::time::{advance, sleep};

    use super::memory::{Memory, Off};
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn pair() -> (
        Memory,
        Leadership<memory::MemoryLease>,
        Leadership<memory::MemoryLease>,
    ) {
        let lease = Memory::new();
        let timing = Timing::default();
        let a = Leadership::new(lease.holder("driver-a", timing.duration), timing);
        let b = Leadership::new(lease.holder("driver-b", timing.duration), timing);
        (lease, a, b)
    }

    #[test]
    fn the_lease_lasts_15_seconds_and_is_renewed_every_5() {
        // Design 19.9 (S20).
        let t = Timing::default();
        assert_eq!(t.duration, secs(15));
        assert_eq!(t.renew_every, secs(5));
        assert!(t.renew_every + t.margin < t.duration);
        assert!(
            t.look_every <= secs(1),
            "a release is taken within a second or two"
        );
        assert!(t.serve_lead > Duration::ZERO && t.serve_lead < t.margin);
        // S41 c: the lead is the one the door's render holds its health
        // check to, not a number of its own.
        assert_eq!(t.serve_lead, Duration::from_millis(DRIVER_SERVE_LEAD_MS));
        // S34: a renewal with no answer has another sent beside it before serving falls,
        // and a 2 s renewal needs none.
        assert_eq!(t.attempt, Duration::from_millis(2500));
        assert!(t.renew_every + t.attempt < t.duration - t.margin - t.serve_lead);
        assert!(t.attempt > secs(2));
    }

    #[tokio::test(start_paused = true)]
    async fn only_one_of_two_drivers_acts() {
        let (_, a, b) = pair();
        assert!(
            !a.acting() && !b.acting(),
            "nobody acts before it holds the lease"
        );
        assert!(matches!(
            a.require(),
            Err(Error::NotLeader { holder: None })
        ));

        assert_eq!(a.renew().await.unwrap(), Role::Leading);
        assert_eq!(
            b.renew().await.unwrap(),
            Role::Standby {
                holder: "driver-a".into()
            }
        );
        assert!(a.acting() && !b.acting());
        assert!(a.require().is_ok());
        let refused = b.require().unwrap_err();
        assert!(
            matches!(&refused, Error::NotLeader { holder: Some(h) } if h == "driver-a"),
            "{refused:?}"
        );
        assert!(refused.to_string().contains("driver-a"));
    }

    #[tokio::test(start_paused = true)]
    async fn the_holder_goes_on_acting_while_it_renews() {
        let (_, a, b) = pair();
        a.renew().await.unwrap();
        for _ in 0..60 {
            advance(secs(5)).await;
            assert!(a.acting() && a.serving());
            assert_eq!(a.renew().await.unwrap(), Role::Leading);
            assert!(matches!(b.renew().await.unwrap(), Role::Standby { .. }));
            assert!(!b.acting() && !b.serving());
        }
    }

    /// A driver that stops renewing (killed, stalled, cut off) stops acting
    /// at the margin, and the other takes over only after it has seen the
    /// lease unchanged for the whole duration: at no second do both act.
    #[tokio::test(start_paused = true)]
    async fn a_driver_that_stops_renewing_hands_over_without_an_overlap() {
        let (_, a, b) = pair();
        let mut b_first = None;
        let mut a_last = None;
        let mut a_serving_last = None;
        for t in 0..=60u64 {
            // A renews at 0 and 5 and then goes quiet, but a zombie still
            // asks itself whether it may act. B looks every second.
            if t <= 5 && t % 5 == 0 {
                a.renew().await.unwrap();
            }
            b.renew().await.unwrap();
            assert!(!(a.acting() && b.acting()), "both act at {t} s");
            if a.acting() {
                a_last = Some(t);
            }
            if a.serving() {
                a_serving_last = Some(t);
            }
            if b.acting() && b_first.is_none() {
                b_first = Some(t);
            }
            advance(secs(1)).await;
        }
        // A's last renewal was at 5 s: it acts until 5 + 15 - 5, serves
        // until 2 s before that, and B, which first saw that renewal at 5 s,
        // takes the lease at its first look 15 s later.
        assert_eq!(a_last, Some(14));
        assert_eq!(a_serving_last, Some(12));
        assert_eq!(b_first, Some(20));
        assert!(b.acting(), "and B goes on acting once it holds the lease");
    }

    /// S3: freshness is how long a replica has itself seen the lease
    /// unchanged. The holder's clock, minutes off either way, changes
    /// nothing: it keeps the lease while it renews, and loses it 15 s after
    /// it stops, as a holder with a right clock does.
    #[tokio::test(start_paused = true)]
    async fn a_holder_whose_clock_is_off_neither_loses_the_lease_nor_keeps_it() {
        for off in [
            Off::Behind(secs(600)),
            Off::Ahead(secs(600)),
            Off::Behind(secs(16)),
            Off::Ahead(secs(16)),
        ] {
            let lease = Memory::new();
            let timing = Timing::default();
            let a = Leadership::new(
                lease.holder_off_by("driver-a", timing.duration, off),
                timing,
            );
            let b = Leadership::new(lease.holder("driver-b", timing.duration), timing);
            assert_eq!(a.renew().await.unwrap(), Role::Leading);
            let written = lease.renewed_at().unwrap();
            let truth = SystemTime::UNIX_EPOCH + secs(1_796_515_200);
            match off {
                Off::Behind(by) => assert_eq!(written, truth - by, "{off:?}"),
                Off::Ahead(by) => assert_eq!(written, truth + by, "{off:?}"),
            }
            // A renews every 5 s for two minutes; B looks every second.
            for t in 0..120u64 {
                if t % 5 == 0 {
                    assert_eq!(a.renew().await.unwrap(), Role::Leading, "{off:?} at {t}");
                }
                assert!(
                    matches!(b.renew().await.unwrap(), Role::Standby { .. }),
                    "{off:?}: B took the lease of a holder that renews, at {t} s"
                );
                assert!(a.acting(), "{off:?} at {t}");
                advance(secs(1)).await;
            }
            // A stops at 115 s, its last renewal. B takes over once it has
            // seen that renewal for 15 s, and not before.
            let mut taken = None;
            for t in 120..160u64 {
                if b.renew().await.unwrap() == Role::Leading {
                    taken = Some(t);
                    break;
                }
                advance(secs(1)).await;
            }
            assert_eq!(taken, Some(130), "{off:?}");
            assert!(!a.acting(), "{off:?}");
        }
    }

    /// S3 on the Kubernetes Lease itself: [`KubeLease`] judges by the
    /// `resourceVersion` it has seen and its own clock, never by the
    /// `renewTime` the holder wrote. A holder an hour behind that keeps
    /// renewing keeps the lease; a holder an hour ahead that stops loses it
    /// once this replica has seen it unchanged for its duration.
    ///
    /// In real time, against a mock API server: tokio's clock cannot be
    /// paused while the client waits on a real socket (a paused clock jumps
    /// to the client's own timeouts). So the windows are wide: a 4 s lease,
    /// renewed every second, and looked at 1 s and 4.5 s after it stopped.
    /// Each "still fresh" holds unless one look takes 3 s; the take after
    /// 4.5 s cannot come early.
    #[tokio::test]
    async fn a_kubernetes_lease_is_judged_by_what_this_replica_saw() {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        const AT: &str =
            "/apis/coordination.k8s.io/v1/namespaces/tenir-runs-growth/leases/tenir-session-driver";
        let lease = |version: &str, renewed: &str| {
            json!({
                "apiVersion": "coordination.k8s.io/v1", "kind": "Lease",
                "metadata": { "name": "tenir-session-driver", "namespace": "tenir-runs-growth",
                    "resourceVersion": version },
                "spec": { "holderIdentity": "driver-a", "leaseDurationSeconds": 4,
                    "renewTime": renewed, "acquireTime": renewed, "leaseTransitions": 0 },
            })
        };
        let server = MockServer::start().await;
        let serve = |version: &'static str, renewed: &'static str| {
            let server = &server;
            async move {
                server.reset().await;
                Mock::given(method("GET"))
                    .and(path(AT))
                    .respond_with(ResponseTemplate::new(200).set_body_json(lease(version, renewed)))
                    .mount(server)
                    .await;
                Mock::given(method("PUT"))
                    .and(path(AT))
                    .respond_with(ResponseTemplate::new(200).set_body_json(lease("99", renewed)))
                    .mount(server)
                    .await;
            }
        };
        let writer = mock_writer(&server).await;
        let timing = Timing {
            duration: secs(4),
            ..Timing::default()
        };
        let b = KubeLease::new(
            writer,
            "tenir-runs-growth",
            "tenir-session-driver",
            "driver-b",
            timing,
        );
        // An hour behind, and renewing: a new version every second, so
        // that over 5 s it outlives its 4 s by its own clock's word. Each
        // take finds it fresh, and writes nothing (a take that wrote would
        // answer `Held`).
        for version in ["7", "8", "9", "10", "11"] {
            serve(version, "2026-12-05T23:00:00Z").await;
            assert!(
                matches!(b.take().await.unwrap(), Taken::ByOther { .. }),
                "version {version}"
            );
            sleep(secs(1)).await;
        }
        // An hour ahead, and stopped: version 12 does not change.
        serve("12", "2026-12-06T01:00:00Z").await;
        assert!(matches!(b.take().await.unwrap(), Taken::ByOther { .. }));
        sleep(secs(1)).await;
        assert!(matches!(b.take().await.unwrap(), Taken::ByOther { .. }));
        sleep(Duration::from_millis(3500)).await;
        assert_eq!(
            b.take().await.unwrap(),
            Taken::Held,
            "seen unchanged for 4.5 s"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_driver_that_gives_the_lease_back_hands_over_at_once() {
        let (lease, a, b) = pair();
        a.renew().await.unwrap();
        b.renew().await.unwrap();
        a.give_back().await.unwrap();
        assert!(!a.acting(), "it stops acting as it gives it back");
        assert_eq!(lease.holder_now(), None);
        assert_eq!(b.renew().await.unwrap(), Role::Leading);
        assert!(b.acting());
        // A driver cannot give back what another holds.
        a.give_back().await.unwrap();
        assert_eq!(lease.holder_now().as_deref(), Some("driver-b"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_renewal_that_fails_ends_the_acting_at_the_margin() {
        let (lease, a, _) = pair();
        a.renew().await.unwrap();
        lease.break_api(true);
        assert!(a.renew().await.is_err());
        advance(secs(7)).await;
        assert!(
            a.serving(),
            "15 s lease, 5 s margin, 2 s lead: serving within 8 s"
        );
        advance(secs(2)).await;
        assert!(!a.serving(), "serving falls first");
        assert!(a.acting(), "acting goes on within 10 s");
        advance(secs(2)).await;
        assert!(!a.acting());
        // The API comes back: it takes its own lease again.
        lease.break_api(false);
        assert_eq!(a.renew().await.unwrap(), Role::Leading);
        assert!(a.acting());
    }

    #[tokio::test(start_paused = true)]
    async fn the_time_is_counted_from_before_the_renewal_was_sent() {
        // A lease whose answer takes 6 s: the driver must not count the 6 s
        // as time it still has.
        struct Slow(memory::MemoryLease);
        impl Lease for Slow {
            async fn take(&self) -> Result<Taken, Error> {
                let taken = self.0.take().await;
                sleep(secs(6)).await;
                taken
            }
            async fn look(&self) -> Result<Option<String>, Error> {
                self.0.look().await
            }
            async fn release(&self) -> Result<(), Error> {
                self.0.release().await
            }
        }
        let store = Memory::new();
        let timing = Timing::default();
        let slow = Leadership::new(Slow(store.holder("slow", timing.duration)), timing);
        assert_eq!(slow.renew().await.unwrap(), Role::Leading);
        // 6 s have passed since the renewal was sent; 10 s is what it got.
        assert!(slow.acting());
        advance(secs(3)).await;
        assert!(slow.acting());
        advance(secs(2)).await;
        assert!(!slow.acting());
    }

    #[tokio::test(start_paused = true)]
    async fn the_lapse_ends_when_acting_does_and_not_while_renewals_extend_it() {
        let (lease, a, b) = pair();
        // Not acting: at once.
        a.lapsed().await;
        a.renew().await.unwrap();
        let a = Arc::new(a);
        let watching = {
            let a = a.clone();
            tokio::spawn(async move {
                a.lapsed().await;
                Instant::now()
            })
        };
        let start = Instant::now();
        for _ in 0..4 {
            advance(secs(5)).await;
            a.renew().await.unwrap();
        }
        assert!(!watching.is_finished(), "renewals push the lapse back");
        lease.break_api(true);
        let lapsed = watching.await.unwrap();
        assert_eq!(
            lapsed - start,
            secs(30),
            "the last renewal at 20 s, plus 10"
        );
        // A stop ends it at once.
        lease.break_api(false);
        b.renew().await.unwrap();
        b.stop();
        b.lapsed().await;
    }

    #[tokio::test(start_paused = true)]
    async fn the_loop_renews_and_gives_the_lease_back_when_stopped() {
        let (lease, a, b) = pair();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let a = Arc::new(a);
        let running = {
            let a = a.clone();
            tokio::spawn(async move {
                a.run(
                    async {
                        let _ = stopped.await;
                    },
                    |_| {},
                )
                .await;
            })
        };
        a.first_look().await;
        assert!(a.acting() && a.serving());
        for _ in 0..24 {
            advance(secs(5)).await;
            assert!(a.acting(), "the loop renews every 5 s");
        }
        assert!(matches!(b.renew().await.unwrap(), Role::Standby { .. }));
        stop.send(()).unwrap();
        running.await.unwrap();
        assert!(!a.acting() && !a.serving());
        assert_eq!(lease.holder_now(), None, "the lease went back");
        assert_eq!(b.renew().await.unwrap(), Role::Leading);
        // A stopped replica does not act again, whatever it finds.
        b.give_back().await.unwrap();
        assert_eq!(a.renew().await.unwrap(), Role::Stopped);
        assert!(!a.acting());
    }

    /// S12: the other replica, looking every second, takes a lease handed
    /// back within a second or two, not after the 15 s of a crash.
    #[tokio::test(start_paused = true)]
    async fn the_other_replica_takes_a_lease_handed_back_within_a_second_or_two() {
        let (lease, a, b) = pair();
        let (a, b) = (Arc::new(a), Arc::new(b));
        let (stop_a, stopped_a) = tokio::sync::oneshot::channel::<()>();
        let (stop_b, stopped_b) = tokio::sync::oneshot::channel::<()>();
        let run = |l: Arc<Leadership<memory::MemoryLease>>,
                   stopped: tokio::sync::oneshot::Receiver<()>| {
            tokio::spawn(async move {
                l.run(
                    async {
                        let _ = stopped.await;
                    },
                    |e| panic!("the lease: {e}"),
                )
                .await;
            })
        };
        let running_a = run(a.clone(), stopped_a);
        a.first_look().await;
        let running_b = run(b.clone(), stopped_b);
        b.first_look().await;
        for _ in 0..30 {
            advance(secs(1)).await;
        }
        assert!(a.acting() && !b.acting());
        stop_a.send(()).unwrap();
        running_a.await.unwrap();
        let released = Instant::now();
        assert_eq!(lease.holder_now(), None);
        // In steps of 100 ms: B looks once a second.
        while !b.acting() {
            advance(Duration::from_millis(100)).await;
        }
        assert!(
            released.elapsed() < secs(2),
            "taken {:?} after the release",
            released.elapsed()
        );
        stop_b.send(()).unwrap();
        running_b.await.unwrap();
    }

    /// Design 19.9, S41 a: a replica that may not take the lease (its port
    /// for the door cannot serve) races another for a free lease and never
    /// holds it: it looks, writes nothing, and is ready all the same; the
    /// other takes it. A lease handed back stays free while it may not
    /// take; once it may, it takes a free lease at its next look.
    #[tokio::test(start_paused = true)]
    async fn a_replica_that_may_not_take_looks_and_never_holds_the_lease() {
        let lease = Memory::new();
        let timing = Timing::default();
        let may = Arc::new(AtomicBool::new(false));
        let a = Arc::new(
            Leadership::new(lease.holder("driver-a", timing.duration), timing).taking_only_while({
                let may = may.clone();
                move || may.load(Ordering::SeqCst)
            }),
        );
        let b = Arc::new(Leadership::new(
            lease.holder("driver-b", timing.duration),
            timing,
        ));
        // Alone, it reads the free lease and does not take it.
        assert_eq!(
            a.renew().await.unwrap(),
            Role::Standby {
                holder: String::new()
            }
        );
        assert_eq!(lease.version(), None, "a look writes nothing");
        assert!(!a.acting() && a.ready(), "it looked, with an answer");
        assert!(matches!(
            a.require(),
            Err(Error::NotLeader { holder: None })
        ));
        let (stop_a, stopped_a) = tokio::sync::oneshot::channel::<()>();
        let (stop_b, stopped_b) = tokio::sync::oneshot::channel::<()>();
        let run = |l: Arc<Leadership<memory::MemoryLease>>,
                   stopped: tokio::sync::oneshot::Receiver<()>| {
            tokio::spawn(async move {
                l.run(
                    async {
                        let _ = stopped.await;
                    },
                    |e| panic!("the lease: {e}"),
                )
                .await;
            })
        };
        // Both race for the free lease; A looks first.
        let running_a = run(a.clone(), stopped_a);
        let running_b = run(b.clone(), stopped_b);
        a.first_look().await;
        b.first_look().await;
        for _ in 0..30 {
            advance(secs(1)).await;
            assert!(!a.acting(), "A never acts");
            assert!(a.ready(), "A is ready by its looks");
        }
        assert!(b.acting());
        assert_eq!(lease.holder_now().as_deref(), Some("driver-b"));
        // B hands it back: A still may not take, and the lease stays free.
        stop_b.send(()).unwrap();
        running_b.await.unwrap();
        for _ in 0..30 {
            advance(secs(1)).await;
            assert!(!a.acting());
        }
        assert_eq!(lease.holder_now(), None);
        // Its files become usable: it takes the free lease at its next look.
        may.store(true, Ordering::SeqCst);
        let may_from = Instant::now();
        while !a.acting() {
            advance(Duration::from_millis(100)).await;
        }
        assert!(may_from.elapsed() < secs(2), "{:?}", may_from.elapsed());
        assert_eq!(lease.holder_now().as_deref(), Some("driver-a"));
        stop_a.send(()).unwrap();
        running_a.await.unwrap();
    }

    /// Design 19.9: the condition only keeps a replica from taking the
    /// lease. A leader for which it turns false goes on renewing and acting.
    #[tokio::test(start_paused = true)]
    async fn a_leader_that_may_no_longer_take_keeps_the_lease() {
        let lease = Memory::new();
        let timing = Timing::default();
        let may = Arc::new(AtomicBool::new(true));
        let a = Leadership::new(lease.holder("driver-a", timing.duration), timing)
            .taking_only_while({
                let may = may.clone();
                move || may.load(Ordering::SeqCst)
            });
        let b = Leadership::new(lease.holder("driver-b", timing.duration), timing);
        assert_eq!(a.renew().await.unwrap(), Role::Leading);
        may.store(false, Ordering::SeqCst);
        for _ in 0..30 {
            advance(secs(5)).await;
            assert_eq!(a.renew().await.unwrap(), Role::Leading);
            assert!(matches!(b.renew().await.unwrap(), Role::Standby { .. }));
            assert!(a.acting() && !b.acting());
        }
        assert_eq!(lease.holder_now().as_deref(), Some("driver-a"));
    }

    /// A look at the Kubernetes lease reads it and writes nothing: another
    /// holder's fresh lease is named, and a free one, or none at all, is
    /// `None`.
    #[tokio::test]
    async fn a_look_at_the_kubernetes_lease_writes_nothing() {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        const AT: &str =
            "/apis/coordination.k8s.io/v1/namespaces/tenir-runs-growth/leases/tenir-session-driver";
        let lease = |holder: &str| {
            json!({
                "apiVersion": "coordination.k8s.io/v1", "kind": "Lease",
                "metadata": { "name": "tenir-session-driver", "namespace": "tenir-runs-growth",
                    "resourceVersion": "7" },
                "spec": { "holderIdentity": holder, "leaseDurationSeconds": 15,
                    "renewTime": "2026-12-06T00:00:00.000000Z", "leaseTransitions": 0 },
            })
        };
        let server = MockServer::start().await;
        let b = KubeLease::new(
            mock_writer(&server).await,
            "tenir-runs-growth",
            "tenir-session-driver",
            "driver-b",
            Timing::default(),
        );
        for (served, looked) in [
            (Some("driver-a"), Some("driver-a")),
            (Some(""), None),
            (None, None),
        ] {
            server.reset().await;
            let get = Mock::given(method("GET")).and(path(AT));
            match served {
                Some(holder) => {
                    get.respond_with(ResponseTemplate::new(200).set_body_json(lease(holder)))
                }
                None => get.respond_with(ResponseTemplate::new(404).set_body_json(json!({
                    "kind": "Status", "apiVersion": "v1", "status": "Failure",
                    "reason": "NotFound", "code": 404, "message": "not found",
                }))),
            }
            .mount(&server)
            .await;
            for write in ["PUT", "POST", "PATCH", "DELETE"] {
                Mock::given(method(write))
                    .respond_with(ResponseTemplate::new(500))
                    .expect(0)
                    .mount(&server)
                    .await;
            }
            assert_eq!(b.look().await.unwrap().as_deref(), looked, "{served:?}");
            server.verify().await;
        }
    }

    /// S12: a stop is seen at once, between renewals and in the middle of
    /// one that hangs: the replica stops acting in the same instant. Then
    /// the hand-back is bounded by `renew_every`, and what it could not do is
    /// reported. Between renewals and in the middle of one alike, the
    /// release is sent and hangs: a renewal in flight is dropped, not waited
    /// for (S39 c).
    #[tokio::test(start_paused = true)]
    async fn a_stop_is_seen_in_the_middle_of_a_renewal_that_hangs() {
        struct Hangs(memory::MemoryLease, AtomicHang);
        #[derive(Default)]
        struct AtomicHang(std::sync::atomic::AtomicBool);
        impl Lease for Hangs {
            async fn take(&self) -> Result<Taken, Error> {
                if self.1.0.load(std::sync::atomic::Ordering::SeqCst) {
                    std::future::pending::<()>().await;
                }
                self.0.take().await
            }
            async fn look(&self) -> Result<Option<String>, Error> {
                self.0.look().await
            }
            async fn release(&self) -> Result<(), Error> {
                std::future::pending::<()>().await;
                Ok(())
            }
        }
        for in_a_renewal in [false, true] {
            let store = Memory::new();
            let timing = Timing::default();
            let a = Arc::new(Leadership::new(
                Hangs(store.holder("a", timing.duration), AtomicHang::default()),
                timing,
            ));
            let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
            let errors = Arc::new(Mutex::new(Vec::new()));
            let running = {
                let (a, errors) = (a.clone(), errors.clone());
                tokio::spawn(async move {
                    a.run(
                        async {
                            let _ = stopped.await;
                        },
                        move |e| errors.lock().unwrap().push(e.to_string()),
                    )
                    .await;
                })
            };
            a.first_look().await;
            assert!(a.acting());
            a.lease.1.0.store(true, std::sync::atomic::Ordering::SeqCst);
            if in_a_renewal {
                // The renewal due at 5 s is sent, and hangs.
                sleep(Duration::from_millis(5500)).await;
            } else {
                advance(Duration::from_millis(4500)).await;
            }
            let asked = Instant::now();
            stop.send(()).unwrap();
            for _ in 0..100 {
                if !a.acting() {
                    break;
                }
                tokio::task::yield_now().await;
            }
            assert_eq!(asked.elapsed(), Duration::ZERO, "{in_a_renewal}");
            assert!(
                !a.acting() && !a.serving(),
                "{in_a_renewal}: it stops acting at once"
            );
            running.await.unwrap();
            assert_eq!(
                asked.elapsed(),
                timing.renew_every,
                "{in_a_renewal}: the hand-back is given up"
            );
            assert!(
                errors
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|e| e.contains("release had no answer")),
                "{in_a_renewal}: {errors:?}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_loop_reports_a_renewal_that_failed_and_is_alive_all_the_same() {
        let (lease, a, _) = pair();
        lease.break_api(true);
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let seen = Arc::new(Mutex::new(0));
        let counted = seen.clone();
        let a = Arc::new(a);
        let running = {
            let a = a.clone();
            tokio::spawn(async move {
                a.run(
                    async {
                        let _ = stopped.await;
                    },
                    move |_| *counted.lock().unwrap() += 1,
                )
                .await;
            })
        };
        a.first_look().await;
        assert_eq!(*seen.lock().unwrap(), 1, "the first renewal");
        sleep(Duration::from_millis(1100)).await;
        assert_eq!(*seen.lock().unwrap(), 2, "the next, a look a second later");
        assert!(a.alive(), "liveness does not follow the lease");
        assert!(!a.serving());
        assert!(
            !a.ready(),
            "no look has answered, so the pod is not ready (S39 a)"
        );
        stop.send(()).unwrap();
        running.await.unwrap();
        assert_eq!(
            *seen.lock().unwrap(),
            3,
            "and the lease that could not be given back"
        );
    }

    // ---- S34: one failed renewal does not stop the leader ----

    /// What one renewal of a [`Scripted`] lease does.
    #[derive(Debug, Clone, Copy)]
    enum Step {
        Answer,
        Fail,
        Hang,
        /// Waits, then reads and writes at once.
        Slow(Duration),
        /// Reads at once, and its write lands this long after: a renewal
        /// whose write is slow at the API server, and meets a conflict when
        /// another write lands between (S36, S37).
        SlowWrite(Duration),
        /// Meets a conflict on this replica's own lease: an earlier write of
        /// its own lands between its read and its write (S36).
        Conflict,
    }

    /// A lease kept in memory whose renewals do what a script says, by
    /// their number from 0.
    struct Scripted {
        inner: memory::MemoryLease,
        takes: std::sync::atomic::AtomicU32,
        script: Box<dyn Fn(u32) -> Step + Send + Sync>,
    }

    impl Lease for Scripted {
        async fn take(&self) -> Result<Taken, Error> {
            let n = self.takes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match (self.script)(n) {
                Step::Answer => self.inner.take().await,
                Step::Fail => Err(Error::Invalid("the API answered 500".into())),
                Step::Hang => std::future::pending().await,
                Step::Slow(by) => {
                    sleep(by).await;
                    self.inner.take().await
                }
                Step::SlowWrite(after) => self.inner.take_with_write_after(after).await,
                Step::Conflict => self.inner.take_meeting_own_write().await,
            }
        }

        async fn look(&self) -> Result<Option<String>, Error> {
            self.inner.look().await
        }

        async fn release(&self) -> Result<(), Error> {
            self.inner.release().await
        }
    }

    /// A replica whose loop runs on paused time, from `t0`.
    struct Running {
        leadership: Arc<Leadership<Scripted>>,
        store: Memory,
        errors: Arc<Mutex<Vec<String>>>,
        t0: Instant,
        stop: tokio::sync::oneshot::Sender<()>,
        task: tokio::task::JoinHandle<()>,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Seen {
        acting: bool,
        serving: bool,
        term: u64,
        errors: usize,
    }

    /// What the [`Running`] replica's error reports say: that a renewal had
    /// no answer in time, or met a conflict.
    fn late_or_conflict(e: &str) -> bool {
        e.contains("no answer within 2.5 s") || e.contains("conflict")
    }

    impl Running {
        fn start(script: impl Fn(u32) -> Step + Send + Sync + 'static) -> Self {
            let timing = Timing::default();
            let store = Memory::new();
            let leadership = Arc::new(Leadership::new(
                Scripted {
                    inner: store.holder("driver-a", timing.duration),
                    takes: Default::default(),
                    script: Box::new(script),
                },
                timing,
            ));
            let errors = Arc::new(Mutex::new(Vec::new()));
            let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
            let t0 = Instant::now();
            let task = {
                let (leadership, errors) = (leadership.clone(), errors.clone());
                tokio::spawn(async move {
                    leadership
                        .run(
                            async {
                                let _ = stopped.await;
                            },
                            move |e| errors.lock().unwrap().push(e.to_string()),
                        )
                        .await;
                })
            };
            Self {
                leadership,
                store,
                errors,
                t0,
                stop,
                task,
            }
        }

        /// What the replica says `at` seconds after its loop started.
        async fn at(&self, at: f64) -> Seen {
            tokio::time::sleep_until(self.t0 + Duration::from_secs_f64(at)).await;
            Seen {
                acting: self.leadership.acting(),
                serving: self.leadership.serving(),
                term: self.leadership.term(),
                errors: self.errors.lock().unwrap().len(),
            }
        }

        /// Samples every 100 ms, 50 ms off the whole seconds, from `from`
        /// to `to` seconds, and asserts the replica acted and served at
        /// each, in its first term.
        async fn never_drops(&self, from: f64, to: f64) {
            let mut at = from + 0.05;
            while at < to {
                let seen = self.at(at).await;
                assert!(
                    seen.acting && seen.serving && seen.term == 1,
                    "at {at:.2} s: {seen:?}"
                );
                assert!(self.leadership.ready(), "at {at:.2} s");
                at += 0.1;
            }
        }

        async fn stop(self) {
            self.stop.send(()).unwrap();
            self.task.await.unwrap();
        }

        fn errors(&self) -> Vec<String> {
            self.errors.lock().unwrap().clone()
        }
    }

    /// S34: exactly one renewal fails, the one at 5 s. It is tried again
    /// at 6 s, and the replica neither stops acting nor stops being serving,
    /// and its term does not move.
    #[tokio::test(start_paused = true)]
    async fn one_failed_renewal_does_not_stop_the_leader() {
        let r = Running::start(|n| if n == 1 { Step::Fail } else { Step::Answer });
        r.leadership.first_look().await;
        r.never_drops(0.0, 60.0).await;
        assert_eq!(r.at(60.0).await.errors, 1);
        r.stop().await;
    }

    /// S34: the same, with a renewal that hangs: given up at 7.5 s, after
    /// 2.5 s, and tried again at once.
    #[tokio::test(start_paused = true)]
    async fn one_renewal_that_times_out_does_not_stop_the_leader() {
        let r = Running::start(|n| if n == 1 { Step::Hang } else { Step::Answer });
        r.leadership.first_look().await;
        r.never_drops(0.0, 60.0).await;
        assert_eq!(r.at(60.0).await.errors, 1);
        r.stop().await;
    }

    /// S34: every renewal takes 2 s and answers. They are timed from when
    /// each was sent, so the replica keeps serving and acting, for a minute.
    #[tokio::test(start_paused = true)]
    async fn renewals_that_take_2_seconds_every_time_drop_nothing() {
        let r = Running::start(|_| Step::Slow(secs(2)));
        r.leadership.first_look().await;
        r.never_drops(2.0, 62.0).await;
        assert_eq!(r.at(62.0).await.errors, 0);
        r.stop().await;
    }

    /// S34, at the times [`Timing`] states: renewals at 0, 5 and 10 s
    /// answer, so `S` is 10; from 15 s each fails at once, tried again
    /// every second. Serving falls at `S + 8` = 18 s, after the tries
    /// at 15, 16 and 17 failed; acting at `S + 10` = 20 s, after the tries
    /// at 15 to 19. The API comes back at 22 s, and the term moves.
    #[tokio::test(start_paused = true)]
    async fn renewals_that_fail_at_once_stop_serving_at_8_and_acting_at_10() {
        let r = Running::start(|n| {
            if (3..10).contains(&n) {
                Step::Fail
            } else {
                Step::Answer
            }
        });
        r.leadership.first_look().await;
        r.never_drops(0.0, 17.9).await;
        let at = |acting, serving, term, errors| Seen {
            acting,
            serving,
            term,
            errors,
        };
        assert_eq!(r.at(17.95).await, at(true, true, 1, 3));
        assert_eq!(r.at(18.05).await, at(true, false, 1, 4));
        assert_eq!(r.at(19.95).await, at(true, false, 1, 5));
        assert_eq!(r.at(20.05).await, at(false, false, 1, 6));
        // The try at 22 s answers: a new term.
        assert_eq!(r.at(22.05).await, at(true, true, 2, 7));
        r.stop().await;
    }

    /// S34, at the times [`Timing`] states: from 15 s every renewal hangs,
    /// and is given up after 2.5 s: at 17.5 and at 20 s. Serving falls at
    /// 18 s, after one given up; acting at 20 s, as the second is.
    #[tokio::test(start_paused = true)]
    async fn renewals_that_hang_stop_serving_at_8_and_acting_at_10() {
        let r = Running::start(|n| if n >= 3 { Step::Hang } else { Step::Answer });
        r.leadership.first_look().await;
        r.never_drops(0.0, 17.4).await;
        let at = |acting, serving, errors| Seen {
            acting,
            serving,
            term: 1,
            errors,
        };
        assert_eq!(r.at(17.45).await, at(true, true, 0));
        assert_eq!(r.at(17.95).await, at(true, true, 1));
        assert_eq!(r.at(18.05).await, at(true, false, 1));
        assert_eq!(r.at(19.95).await, at(true, false, 1));
        assert_eq!(r.at(20.05).await, at(false, false, 2));
        r.stop().await;
    }

    // ---- S35 b: a suspend of the node ----

    /// A wall clock that runs with tokio's and that the test can move
    /// ahead (or back) of it, as a suspend of the node does.
    fn wall_clock() -> (
        Arc<Mutex<i64>>,
        impl Fn() -> SystemTime + Send + Sync + 'static,
    ) {
        let jump = Arc::new(Mutex::new(0i64));
        let origin = Instant::now();
        let read = {
            let jump = jump.clone();
            move || {
                let base = SystemTime::UNIX_EPOCH + secs(1_796_515_200) + origin.elapsed();
                let by = *jump.lock().unwrap();
                if by >= 0 {
                    base + Duration::from_millis(by.unsigned_abs())
                } else {
                    base - Duration::from_millis(by.unsigned_abs())
                }
            }
        };
        (jump, read)
    }

    /// S35 b: the monotonic clock does not count a suspend of the node. A
    /// wall clock that moved ahead of it by more than the margin since the
    /// last good renewal makes the replica treat its lease as lapsed until
    /// its next renewal answers. Up to the margin, or a wall clock set back,
    /// changes nothing. Only this replica's two clocks are compared.
    #[tokio::test(start_paused = true)]
    async fn a_replica_whose_node_was_suspended_treats_its_lease_as_lapsed() {
        let (jump, wall) = wall_clock();
        let lease = Memory::new();
        let timing = Timing::default();
        let a = Arc::new(
            Leadership::new(lease.holder("driver-a", timing.duration), timing)
                .with_wall_clock(wall),
        );
        assert_eq!(a.renew().await.unwrap(), Role::Leading);
        // A write in flight watches for the lapse.
        let watching = {
            let a = a.clone();
            tokio::spawn(async move {
                a.lapsed().await;
                Instant::now()
            })
        };
        advance(secs(2)).await;
        assert!(a.acting() && a.serving());
        // A wall clock set back an hour: nothing.
        *jump.lock().unwrap() = -3_600_000;
        assert!(a.acting() && a.serving());
        // 5 s that the monotonic clock did not count: the margin, still
        // safe.
        *jump.lock().unwrap() = 5_000;
        assert!(a.acting() && a.serving());
        // More than the margin: lapsed, at once.
        assert!(!watching.is_finished());
        let woke = Instant::now();
        *jump.lock().unwrap() = 5_001;
        assert!(!a.acting() && !a.serving());
        assert!(matches!(a.require(), Err(Error::NotLeader { .. })));
        a.lapsed().await;
        // The write in flight is given up within a look.
        let lapsed = watching.await.unwrap();
        assert!(lapsed - woke <= timing.look_every, "{:?}", lapsed - woke);
        // Until the next renewal answers, which starts a new term (the
        // other replica may have acted meanwhile).
        assert_eq!(a.renew().await.unwrap(), Role::Leading);
        assert!(a.acting() && a.serving());
        assert_eq!(a.term(), 2);
    }

    /// S35 b, through the loop: it looks at the clocks every second between
    /// renewals, and renews as soon as it finds its node was suspended,
    /// rather than at its next renewal's time.
    #[tokio::test(start_paused = true)]
    async fn the_loop_renews_when_it_finds_its_node_was_suspended() {
        let (jump, wall) = wall_clock();
        let lease = Memory::new();
        let timing = Timing::default();
        let a = Arc::new(
            Leadership::new(lease.holder("driver-a", timing.duration), timing)
                .with_wall_clock(wall),
        );
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let running = {
            let a = a.clone();
            tokio::spawn(async move {
                a.run(
                    async {
                        let _ = stopped.await;
                    },
                    |e| panic!("the lease: {e}"),
                )
                .await;
            })
        };
        a.first_look().await;
        sleep(Duration::from_millis(1500)).await;
        // It wakes from a minute's suspend at 1.5 s; its next renewal was
        // due at 5 s.
        *jump.lock().unwrap() = 60_000;
        assert!(!a.acting());
        sleep(Duration::from_millis(600)).await;
        assert!(a.acting() && a.serving(), "renewed at its look, at 2 s");
        assert_eq!(a.term(), 2);
        stop.send(()).unwrap();
        running.await.unwrap();
    }

    // ---- S36: a conflict on the leader's own renewal ----

    /// S36: the renewal at 5 s meets a conflict on this replica's own lease
    /// (an earlier write of its own lands between its read and its write).
    /// That is an error like a 500: it is reported, tried again at 6 s, and
    /// the replica neither stops acting nor stops serving, and its term does
    /// not move.
    #[tokio::test(start_paused = true)]
    async fn a_conflict_on_its_own_renewal_does_not_stop_the_leader() {
        let r = Running::start(|n| if n == 1 { Step::Conflict } else { Step::Answer });
        r.leadership.first_look().await;
        r.never_drops(0.0, 60.0).await;
        let errors = r.errors();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("conflict"), "{errors:?}");
        r.stop().await;
    }

    /// S36 and S37, the second review's case: the renewal sent at 5 s has
    /// its write still in the API server at 7.5 s, when another is sent
    /// beside it. That one reads the lease before the first one's write
    /// lands, at 7.6 s, so its own write, at 7.7 s, meets a conflict. The
    /// first one's answer counts, from 5 s; the conflict is reported and
    /// changes nothing.
    #[tokio::test(start_paused = true)]
    async fn a_renewal_kept_beside_its_retry_counts_and_the_retry_s_conflict_changes_nothing() {
        let r = Running::start(|n| match n {
            1 => Step::SlowWrite(Duration::from_millis(2600)),
            2 => Step::SlowWrite(Duration::from_millis(200)),
            _ => Step::Answer,
        });
        r.leadership.first_look().await;
        r.never_drops(0.0, 60.0).await;
        let errors = r.errors();
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors[0].contains("no answer within 2.5 s"), "{errors:?}");
        assert!(errors[1].contains("conflict"), "{errors:?}");
        r.stop().await;
    }

    /// S36 on the Kubernetes Lease: a conflict (409) on the write of a lease
    /// read as this replica's own, or of a lease it was creating, is an
    /// error, not another holder. Only a lease read as another's and fresh
    /// is [`Taken::ByOther`]. The keeper's own take, which reads a conflict
    /// as another keeper, is not changed (its tests are in
    /// `tenir-cluster`).
    #[tokio::test]
    async fn a_conflict_on_the_kubernetes_lease_is_an_error_and_not_another_holder() {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        const LEASES: &str = "/apis/coordination.k8s.io/v1/namespaces/tenir-runs-growth/leases";
        let at = format!("{LEASES}/tenir-session-driver");
        let lease = |holder: &str| {
            json!({
                "apiVersion": "coordination.k8s.io/v1", "kind": "Lease",
                "metadata": { "name": "tenir-session-driver", "namespace": "tenir-runs-growth",
                    "resourceVersion": "7" },
                "spec": { "holderIdentity": holder, "leaseDurationSeconds": 15,
                    "renewTime": "2026-12-10T10:00:00Z", "acquireTime": "2026-12-10T10:00:00Z",
                    "leaseTransitions": 0 },
            })
        };
        let conflict = ResponseTemplate::new(409).set_body_json(json!({
            "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure",
            "message": "Operation cannot be fulfilled on leases.coordination.k8s.io \"tenir-session-driver\": the object has been modified",
            "reason": "Conflict", "code": 409,
        }));
        let server = MockServer::start().await;
        let b = KubeLease::new(
            mock_writer(&server).await,
            "tenir-runs-growth",
            "tenir-session-driver",
            "driver-b",
            Timing::default(),
        );

        // Its own lease, and the renewal's write meets a conflict.
        Mock::given(method("GET"))
            .and(path(at.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(lease("driver-b")))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path(at.as_str()))
            .respond_with(conflict.clone())
            .mount(&server)
            .await;
        let refused = b.take().await.unwrap_err().to_string();
        assert!(refused.contains("conflict"), "{refused}");

        // No lease yet, and the create meets a conflict.
        server.reset().await;
        Mock::given(method("GET"))
            .and(path(at.as_str()))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({
                "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure",
                "message": "not found", "reason": "NotFound", "code": 404,
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(LEASES))
            .respond_with(conflict)
            .mount(&server)
            .await;
        let refused = b.take().await.unwrap_err().to_string();
        assert!(refused.contains("conflict"), "{refused}");

        // Another's lease, fresh: the one way to a standby.
        server.reset().await;
        Mock::given(method("GET"))
            .and(path(at.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(lease("driver-a")))
            .mount(&server)
            .await;
        assert_eq!(
            b.take().await.unwrap(),
            Taken::ByOther {
                holder: "driver-a".into()
            }
        );
    }

    /// A [`Writer`] that talks to `server`.
    async fn mock_writer(server: &wiremock::MockServer) -> Writer {
        mock_writer_scoped(server, tenir_cluster::Scope::tenir()).await
    }

    /// A writer whose API server is `server`, acting in `scope`.
    pub(crate) async fn mock_writer_scoped(
        server: &wiremock::MockServer,
        scope: tenir_cluster::Scope,
    ) -> Writer {
        let kubeconfig: kube::config::Kubeconfig = serde_json::from_value(serde_json::json!({
            "apiVersion": "v1", "kind": "Config",
            "clusters": [{ "name": "fake", "cluster": { "server": server.uri() } }],
            "contexts": [{ "name": "fake", "context": { "cluster": "fake", "user": "driver" } }],
            "users": [{ "name": "driver", "user": { "token": "fake-token" } }],
            "current-context": "fake",
        }))
        .unwrap();
        let config = kube::Config::from_custom_kubeconfig(
            kubeconfig,
            &kube::config::KubeConfigOptions::default(),
        )
        .await
        .unwrap();
        tenir_cluster::tls();
        Writer::from_client(kube::Client::try_from(config).unwrap(), scope)
    }

    // ---- S37 a: a slow API server ----

    /// Every renewal reads at once and its write lands `l` seconds later,
    /// for a minute. While `l` is under 5 s, the replica acts at every
    /// sample from its first answer on, in one term, and its pod stays
    /// ready; it serves except from `S + 8` until the renewal sent at
    /// `S + 5` answers, `S + 5 + l`: never while `l` is 3 s or less, which
    /// [`Timing`] states. Renewals that met a conflict with the replica's
    /// own earlier ones, and renewals late at 2.5 s, are reported and
    /// change nothing.
    async fn renewals_that_each_take(l: f64) {
        let r = Running::start(move |_| Step::SlowWrite(Duration::from_secs_f64(l)));
        r.leadership.first_look().await;
        let mut at = l + 0.05;
        let mut dropped = 0;
        while at < l + 60.0 {
            let seen = r.at(at).await;
            assert!(
                seen.acting && seen.term == 1,
                "{l} s, at {at:.2} s: {seen:?}"
            );
            assert!(r.leadership.ready(), "{l} s, at {at:.2} s");
            // In each 5 s from 5 s on, serving falls at 3 s in, until the
            // renewal sent at the start answers, at `l` in.
            let phase = at % 5.0;
            let falls = at > 5.0 && phase > 3.0 && phase < l;
            assert_eq!(seen.serving, !falls, "{l} s, at {at:.2} s: {seen:?}");
            dropped += usize::from(falls);
            at += 0.1;
        }
        if l > 3.0 {
            assert!(dropped > 0, "{l} s: serving never fell");
        }
        let errors = r.errors();
        assert!(!errors.is_empty(), "{l} s");
        assert!(
            errors.iter().all(|e| late_or_conflict(e)),
            "{l} s: {errors:?}"
        );
        r.stop().await;
    }

    /// S37 a: renewals of 2.6 s, which the first form of the loop gave up
    /// every time, so that the replica never acted again: nothing falls.
    #[tokio::test(start_paused = true)]
    async fn renewals_that_take_2_6_seconds_every_time_drop_nothing() {
        renewals_that_each_take(2.6).await;
    }

    /// S37 a: up to 3 s, nothing falls.
    #[tokio::test(start_paused = true)]
    async fn renewals_that_take_2_9_seconds_every_time_drop_nothing() {
        renewals_that_each_take(2.9).await;
    }

    /// S37 a: above 3 s, serving falls for `l - 3` s of every 5, and acting
    /// does not.
    #[tokio::test(start_paused = true)]
    async fn renewals_that_take_3_5_seconds_every_time_stop_serving_for_half_a_second() {
        renewals_that_each_take(3.5).await;
    }

    /// S37 a: renewals of 4 s, every time, for a minute: acting never falls.
    #[tokio::test(start_paused = true)]
    async fn renewals_that_take_4_seconds_every_time_stop_serving_for_a_second_and_act_on() {
        renewals_that_each_take(4.0).await;
    }

    /// S37 a: just under 5 s, acting still holds.
    #[tokio::test(start_paused = true)]
    async fn renewals_that_take_4_9_seconds_every_time_still_act() {
        renewals_that_each_take(4.9).await;
    }

    /// S37 a: above 5 s, acting falls too, and each time it comes back the
    /// term moves. Serving never outlasts acting.
    #[tokio::test(start_paused = true)]
    async fn renewals_that_take_5_5_seconds_stop_acting_and_move_the_term() {
        let r = Running::start(|_| Step::SlowWrite(Duration::from_millis(5500)));
        r.leadership.first_look().await;
        let (mut acted, mut fell) = (false, false);
        let mut at = 0.05;
        while at < 60.0 {
            let seen = r.at(at).await;
            assert!(!seen.serving || seen.acting, "at {at:.2} s: {seen:?}");
            acted |= seen.acting;
            fell |= acted && !seen.acting;
            at += 0.1;
        }
        assert!(acted && fell);
        assert!(r.leadership.term() > 1);
        r.stop().await;
    }

    /// S37 a: a renewal's answer gives acting until 10 s after it was sent,
    /// so from 10 s on none gives any, and the replica never acts.
    #[tokio::test(start_paused = true)]
    async fn renewals_that_take_10_seconds_or_more_never_act() {
        let r = Running::start(|_| Step::SlowWrite(Duration::from_millis(10_500)));
        r.leadership.first_look().await;
        let mut at = 0.05;
        while at < 60.0 {
            let seen = r.at(at).await;
            assert!(
                !seen.acting && !seen.serving && seen.term == 0,
                "at {at:.2} s"
            );
            at += 0.1;
        }
        r.stop().await;
    }

    /// S39 c: a stop while a renewal is in flight drops it and hands the
    /// lease back at once. Writes: the first take (1) and the hand-back (2);
    /// the renewal sent at 5 s, whose write would land at 7 s, is dropped
    /// with its write unsent.
    #[tokio::test(start_paused = true)]
    async fn a_stop_drops_the_renewal_in_flight_and_hands_the_lease_back_at_once() {
        let r = Running::start(|n| match n {
            1 => Step::SlowWrite(secs(2)),
            _ => Step::Answer,
        });
        r.leadership.first_look().await;
        assert!(r.at(6.0).await.acting);
        let (store, t0, leadership) = (r.store.clone(), r.t0, r.leadership.clone());
        r.stop().await;
        assert_eq!(t0.elapsed(), secs(6), "it did not wait for the renewal");
        assert!(!leadership.acting() && !leadership.serving() && !leadership.ready());
        assert_eq!(store.holder_now(), None, "the lease went back");
        assert_eq!(
            store.version(),
            Some(2),
            "the renewal's write was never sent"
        );
        sleep(secs(5)).await;
        assert_eq!(store.version(), Some(2), "and never lands");
    }

    /// A lease whose takes run on a task of their own, as a request does at
    /// the API server: dropping the take does not stop its write, which
    /// lands `write_after` after its read, as a write already sent to a real
    /// API server may (S39 c). The first take answers at once.
    struct Detached {
        store: Memory,
        holder: String,
        duration: Duration,
        write_after: Duration,
        takes: std::sync::atomic::AtomicU32,
    }

    impl Lease for Detached {
        async fn take(&self) -> Result<Taken, Error> {
            let n = self.takes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let lease = self.store.holder(&self.holder, self.duration);
            let after = if n == 0 {
                Duration::ZERO
            } else {
                self.write_after
            };
            tokio::spawn(async move { lease.take_with_write_after(after).await })
                .await
                .expect("the take's task")
        }

        async fn look(&self) -> Result<Option<String>, Error> {
            self.store.holder(&self.holder, self.duration).look().await
        }

        async fn release(&self) -> Result<(), Error> {
            self.store
                .holder(&self.holder, self.duration)
                .release()
                .await
        }
    }

    /// S39 c: a stop during a slow renewal leaves the lease free within a
    /// second or two, however slow the renewal is, and the renewal's write,
    /// which still lands after the hand-back, meets a conflict: the other
    /// replica, which took the lease meanwhile, keeps it.
    #[tokio::test(start_paused = true)]
    async fn a_stop_during_a_slow_renewal_frees_the_lease_and_its_late_write_takes_nothing() {
        let store = Memory::new();
        let timing = Timing::default();
        let a = Arc::new(Leadership::new(
            Detached {
                store: store.clone(),
                holder: "driver-a".into(),
                duration: timing.duration,
                write_after: secs(4),
                takes: Default::default(),
            },
            timing,
        ));
        let b = Arc::new(Leadership::new(
            store.holder("driver-b", timing.duration),
            timing,
        ));
        let (stop_a, stopped_a) = tokio::sync::oneshot::channel::<()>();
        let (stop_b, stopped_b) = tokio::sync::oneshot::channel::<()>();
        let running_a = {
            let a = a.clone();
            tokio::spawn(async move {
                a.run(
                    async {
                        let _ = stopped_a.await;
                    },
                    |_| {},
                )
                .await;
            })
        };
        a.first_look().await;
        let running_b = {
            let b = b.clone();
            tokio::spawn(async move {
                b.run(
                    async {
                        let _ = stopped_b.await;
                    },
                    |_| {},
                )
                .await;
            })
        };
        b.first_look().await;
        assert!(a.acting() && !b.acting());
        // The renewal sent at 5 s reads at once; its write lands at 9 s.
        sleep(secs(6)).await;
        assert!(a.acting());
        let asked = Instant::now();
        stop_a.send(()).unwrap();
        running_a.await.unwrap();
        assert!(asked.elapsed() < secs(1), "the stop did not wait");
        assert_ne!(
            store.holder_now().as_deref(),
            Some("driver-a"),
            "the lease was handed back"
        );
        let mut took = None;
        for _ in 0..40 {
            sleep(Duration::from_millis(100)).await;
            if b.acting() {
                took = Some(asked.elapsed());
                break;
            }
        }
        assert!(
            took.is_some_and(|t| t <= secs(2)),
            "the other replica took it within a second or two: {took:?}"
        );
        // The late write lands at 9 s, and meets a conflict.
        sleep(secs(10)).await;
        assert_eq!(store.holder_now().as_deref(), Some("driver-b"));
        assert!(b.acting() && b.serving() && !a.acting());
        stop_b.send(()).unwrap();
        running_b.await.unwrap();
    }

    /// S39 a: a replica whose every look fails, at once or by hanging, is
    /// never ready, and is alive: a rollout with a missing Role stops before
    /// the old replicas go.
    #[tokio::test(start_paused = true)]
    async fn a_replica_that_never_reads_the_lease_with_an_answer_is_never_ready() {
        for step in [Step::Fail, Step::Hang] {
            let r = Running::start(move |_| step);
            r.leadership.first_look().await;
            let mut at = 0.05;
            while at < 60.0 {
                let seen = r.at(at).await;
                assert!(!seen.acting, "{step:?} at {at:.2} s");
                assert!(!r.leadership.ready(), "{step:?} at {at:.2} s");
                assert!(r.leadership.alive(), "{step:?} at {at:.2} s");
                at += 0.25;
            }
            r.stop().await;
        }
    }

    /// S39 a: a replica is ready from its first look that answered, not
    /// before, and from then on through every later failure, the API
    /// server's outage included, until it stops. Here the first two looks
    /// fail, the third (at 2 s) answers, and from 20 s on every look fails.
    #[tokio::test(start_paused = true)]
    async fn a_replica_is_ready_from_a_look_that_answered_and_through_an_outage() {
        let failing = Arc::new(AtomicBool::new(false));
        let r = {
            let failing = failing.clone();
            Running::start(move |n| {
                if n < 2 || failing.load(Ordering::SeqCst) {
                    Step::Fail
                } else {
                    Step::Answer
                }
            })
        };
        r.leadership.first_look().await;
        assert!(!r.leadership.ready(), "the first look failed");
        assert!(!r.at(1.5).await.acting);
        assert!(!r.leadership.ready(), "so did the second");
        assert!(r.at(2.05).await.acting);
        assert!(r.leadership.ready(), "the third answered");
        r.at(20.0).await;
        failing.store(true, Ordering::SeqCst);
        let mut at = 20.05;
        while at < 80.0 {
            r.at(at).await;
            assert!(r.leadership.ready(), "at {at:.2} s");
            at += 0.5;
        }
        assert!(!r.leadership.acting(), "the outage ended its acting");
        let leadership = r.leadership.clone();
        r.stop().await;
        assert!(!leadership.ready(), "stopped");
    }

    /// S39 a: a look that finds the lease another's answered too: the
    /// standby is ready.
    #[tokio::test(start_paused = true)]
    async fn a_standby_whose_look_found_another_holder_is_ready() {
        let (_, a, b) = pair();
        assert_eq!(a.renew().await.unwrap(), Role::Leading);
        let b = Arc::new(b);
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let running = {
            let b = b.clone();
            tokio::spawn(async move {
                b.run(
                    async {
                        let _ = stopped.await;
                    },
                    |_| {},
                )
                .await;
            })
        };
        b.first_look().await;
        assert!(b.ready() && !b.acting());
        stop.send(()).unwrap();
        running.await.unwrap();
    }

    // ---- S38: serving follows the lease; the pod's readiness does not ----

    /// S38 (design 19.9, changed): both replicas' pods are ready once their
    /// loops have looked at the lease, the standby too, and stay ready
    /// while the loops go round, through a lapse of the lease as well. Only
    /// the leader serves. A stopped replica is neither.
    #[tokio::test(start_paused = true)]
    async fn serving_follows_the_lease_and_the_pod_s_readiness_does_not() {
        let (lease, a, b) = pair();
        let (a, b) = (Arc::new(a), Arc::new(b));
        assert!(!a.ready() && !b.ready(), "before the first look");
        let (stop_a, stopped_a) = tokio::sync::oneshot::channel::<()>();
        let (stop_b, stopped_b) = tokio::sync::oneshot::channel::<()>();
        let run = |l: Arc<Leadership<memory::MemoryLease>>,
                   stopped: tokio::sync::oneshot::Receiver<()>| {
            tokio::spawn(async move {
                l.run(
                    async {
                        let _ = stopped.await;
                    },
                    |_| {},
                )
                .await;
            })
        };
        let running_a = run(a.clone(), stopped_a);
        a.first_look().await;
        let running_b = run(b.clone(), stopped_b);
        b.first_look().await;
        for _ in 0..30 {
            advance(secs(1)).await;
            assert!(a.ready() && b.ready(), "both are ready");
            assert!(a.serving() && !b.serving(), "only the leader serves");
        }
        // The API stops answering: the leader stops serving, then acting,
        // and both pods stay ready, since both loops still go round.
        lease.break_api(true);
        let broke = Instant::now();
        let mut stopped_serving = None;
        for _ in 0..200 {
            advance(Duration::from_millis(100)).await;
            assert!(a.ready() && b.ready());
            assert!(!b.serving());
            if !a.serving() && stopped_serving.is_none() {
                stopped_serving = Some(broke.elapsed());
            }
        }
        assert!(stopped_serving.is_some_and(|t| t <= secs(8)));
        assert!(!a.acting());
        // It comes back: one serves again, and both are still ready.
        lease.break_api(false);
        for _ in 0..30 {
            advance(secs(1)).await;
        }
        assert!(a.serving() ^ b.serving());
        assert!(a.ready() && b.ready());
        stop_a.send(()).unwrap();
        running_a.await.unwrap();
        assert!(!a.ready() && !a.serving(), "stopped");
        stop_b.send(()).unwrap();
        running_b.await.unwrap();
    }
}
