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
//! - **A suspended node's lost time is counted.** The monotonic clock does
//!   not run while the node (or its VM) is suspended, and a replica that
//!   wakes would believe its lease. So it compares its own two clocks: when
//!   its wall clock has moved ahead of its monotonic clock by more than the
//!   margin since the last renewal that worked, it treats its lease as
//!   lapsed until its next renewal answers. It never compares the holder's
//!   clock with its own.
//! - **One failed renewal does not stop the leader.** Renewals are timed
//!   from their start, every `renew_every`, and one that fails or takes
//!   longer than `attempt` is tried again within `look_every`. [`Timing`]
//!   says how many in a row it survives.
//! - **Writes stop when acting stops.** [`Leadership`] is the guard of the
//!   driver's client ([`tenir_substrate::control::Guard`]): every write asks
//!   it first, a repeat too, and a write in flight is given up the moment
//!   acting ends ([`Leadership::lapsed`]).
//! - **Ready only while acting** ([`Leadership::ready`]), and not for the
//!   last `ready_lead` of it, so that readiness falls before the replica
//!   stops acting and the door's Service stops sending to it first.
//! - **A stop hands the lease back.** [`Leadership::run`] stops acting at
//!   once when asked to stop, even in the middle of a renewal, and then gives
//!   the lease back, within a bounded time.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tenir_cluster::Writer;
use tenir_cluster::lease::{LeaseConfig, Taken};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::Error;

/// A lease that a driver takes, renews and gives back.
pub trait Lease: Send + Sync + 'static {
    /// Takes the lease, or renews it if this holder has it. A lease that
    /// this holder has seen unchanged for its whole duration is taken over.
    fn take(&self) -> impl Future<Output = Result<Taken, Error>> + Send;

    /// Gives the lease back, if this holder has it.
    fn release(&self) -> impl Future<Output = Result<(), Error>> + Send;
}

/// How long the lease lasts and how it is kept (design 19.9).
///
/// **What the leader survives**, with the defaults: a 15-second lease,
/// renewed every 5 s, a 5 s margin, a 2 s readiness lead, a look every
/// second and 2.5 s for one renewal. Let `S` be the moment the last renewal
/// that answered was sent. The replica acts until `S + 10` and is ready
/// until `S + 8`; its next renewal is sent at `S + 5`, whatever the last one
/// took.
///
/// - **Renewals that fail at once** (the API answers 500 or 409, or the
///   connection is refused) are tried again a second after each was sent:
///   at `S + 5`, `+ 6`, `+ 7`, `+ 8`, `+ 9`. Two failed in a row leave it
///   ready, if the third, sent at `S + 7`, answers within a second.
///   Readiness falls at `S + 8`, after three failed tries; acting falls at
///   `S + 10`, after five.
/// - **A renewal that hangs** is given up after `attempt`, 2.5 s, and tried
///   again at once: at `S + 5` and `S + 7.5`. One given up leaves it ready
///   if the next answers within 0.5 s, and acting if it answers at all
///   (within its 2.5 s). Two given up in a row: readiness falls at `S + 8`
///   and acting at `S + 10`.
/// - **A slow renewal that answers.** Each may take up to `attempt`, every
///   time, with no drop: answered by `S + 7.5`, before readiness would fall.
///   One that takes longer is given up and tried again, as above.
///
/// `attempt` was `renew_every`, 5 s: then a single renewal that hung took
/// both readiness and acting down. At 2.5 s one hung renewal is survived,
/// and a renewal that takes 2 s still counts. Readiness cannot survive two
/// hung renewals while a 2 s renewal still counts: the two would need
/// `2 × attempt` plus the answer within the 3 s between `S + 5` and
/// `S + 8`, so `attempt` under 1.5 s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// How long the lease lasts without a renewal.
    pub duration: Duration,
    /// How often the holder renews it, counted from when each renewal was
    /// sent, and how long a release may take before it is given up.
    pub renew_every: Duration,
    /// How long one renewal may take before it is given up and tried again.
    pub attempt: Duration,
    /// How long before the lease runs out the holder stops acting.
    pub margin: Duration,
    /// How often a replica that does not hold the lease looks at it.
    pub look_every: Duration,
    /// How long before it stops acting a replica stops being ready.
    pub ready_lead: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            duration: Duration::from_secs(15),
            renew_every: Duration::from_secs(5),
            attempt: Duration::from_millis(2500),
            margin: Duration::from_secs(5),
            look_every: Duration::from_secs(1),
            ready_lead: Duration::from_secs(2),
        }
    }
}

/// What a renewal found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    /// This driver holds the lease and acts.
    Leading,
    /// Another driver holds it.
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
    async fn take(&self) -> Result<Taken, Error> {
        Ok(self
            .writer
            .take_lease_judged(&self.config, SystemTime::now(), |seen| {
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
}

#[derive(Default)]
struct State {
    /// Who held the lease when it last looked, if not this driver.
    holder: Option<String>,
    /// The stretches of acting so far: one more each time this driver
    /// starts to act after a time it did not.
    term: u64,
    /// Stopped for good: it acts no more.
    stopped: bool,
    /// When the loop that keeps the lease last went round.
    turned: Option<Instant>,
}

impl<L: Lease> Leadership<L> {
    pub fn new(lease: L, timing: Timing) -> Self {
        Self {
            lease,
            timing,
            wall: Arc::new(SystemTime::now),
            state: Mutex::new(State::default()),
            until: watch::channel(None).0,
            looks: watch::channel(0).0,
        }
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
    /// it found.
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

    /// Takes or renews the lease. An error (the API does not answer) leaves
    /// what this driver knew as it was: it goes on acting until the margin
    /// before the lease's end, and no longer.
    pub async fn renew(&self) -> Result<Role, Error> {
        if self.state().stopped {
            return Ok(Role::Stopped);
        }
        let sent = Instant::now();
        let sent_wall = (self.wall)();
        let taken = self.lease.take().await?;
        let mut state = self.state();
        if state.stopped {
            return Ok(Role::Stopped);
        }
        match taken {
            Taken::Held => {
                if !self.acting() {
                    state.term += 1;
                }
                state.holder = None;
                self.until.send_replace(Some(Until {
                    end: sent + self.timing.duration.saturating_sub(self.timing.margin),
                    sent,
                    sent_wall,
                }));
                Ok(Role::Leading)
            }
            Taken::ByOther { holder } => {
                state.holder = Some(holder.clone());
                self.until.send_replace(None);
                Ok(Role::Standby { holder })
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

    /// Whether this driver holds the lease, as far as it can tell.
    pub fn acting(&self) -> bool {
        self.holds_for(Duration::ZERO)
    }

    /// Whether the door may send this replica its questions: while it acts,
    /// except the last `ready_lead` of it, so that readiness falls before
    /// acting does when a lease lapses. A stopped replica is never ready.
    pub fn ready(&self) -> bool {
        !self.state().stopped && self.holds_for(self.timing.ready_lead)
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
    /// as lapsed until the next renewal answers. A wall clock stepped back
    /// counts as nothing.
    fn suspended(&self, until: &Until, now: Instant) -> bool {
        let wall_gone = (self.wall)()
            .duration_since(until.sent_wall)
            .unwrap_or(Duration::ZERO);
        let counted = now.saturating_duration_since(until.sent);
        wall_gone.saturating_sub(counted) > self.timing.margin
    }

    /// Whether the loop that keeps the lease still goes round, held or not:
    /// what the pod's liveness answers. Each round is bounded (a renewal and
    /// a wait), so a loop that has not gone round in six renewal periods is
    /// stuck. Before the loop's first round it is alive.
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

    /// Stops acting at once, for good: readiness falls, every write in flight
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

    /// Renews every `renew_every` while this driver holds the lease,
    /// counted from when each renewal was sent, and looks every `look_every`
    /// while it does not, until `stop` is done. A renewal that fails, or that
    /// takes longer than `attempt` and is given up, is tried again
    /// `look_every` after it was sent, or at once if that has passed. Between
    /// renewals it looks at the clocks every `look_every`, and renews at once
    /// when it finds it no longer acts (a suspend of the node). A stop is
    /// seen at once, in the middle of a renewal too. Then it stops acting
    /// ([`Leadership::stop`]) and gives the lease back, within
    /// `renew_every`. `on_error` hears every renewal that failed or was given
    /// up, and a release that failed.
    pub async fn run(&self, stop: impl Future<Output = ()>, mut on_error: impl FnMut(&Error)) {
        tokio::pin!(stop);
        let late = |what: &str, limit: Duration| {
            Error::Invalid(format!(
                "the lease's {what} had no answer within {} s",
                limit.as_secs_f64()
            ))
        };
        let mut due = Instant::now();
        'turns: loop {
            while Instant::now() < due {
                let acting = self.acting();
                let wake = if acting {
                    due.min(Instant::now() + self.timing.look_every)
                } else {
                    due
                };
                tokio::select! {
                    biased;
                    () = &mut stop => break 'turns,
                    () = tokio::time::sleep_until(wake) => {}
                }
                if acting && !self.acting() {
                    break;
                }
            }
            let sent = Instant::now();
            self.state().turned = Some(sent);
            let renewed = tokio::select! {
                biased;
                () = &mut stop => break 'turns,
                renewed = tokio::time::timeout(self.timing.attempt, self.renew()) => renewed,
            };
            let failed = match renewed {
                Ok(Ok(_)) => false,
                Ok(Err(e)) => {
                    on_error(&e);
                    true
                }
                Err(_) => {
                    on_error(&late("renewal", self.timing.attempt));
                    true
                }
            };
            self.looks.send_modify(|n| *n += 1);
            due = if !failed && self.acting() {
                sent + self.timing.renew_every
            } else {
                sent + self.timing.look_every
            };
        }
        self.stop();
        match tokio::time::timeout(self.timing.renew_every, self.lease.release()).await {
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
/// replicas compete for a Lease, on tokio's clock, and judge its freshness
/// as [`KubeLease`] does: by how long each has seen it unchanged
/// ([`Watch`]). Each holder writes its renewal time by a clock of its own,
/// which may be off ([`memory::Memory::holder_off_by`]); nobody reads it to judge.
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
    }

    pub struct MemoryLease {
        store: Memory,
        holder: String,
        duration: Duration,
        off: Off,
        watch: Watch,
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
    }

    impl Lease for MemoryLease {
        async fn take(&self) -> Result<Taken, Error> {
            self.check()?;
            let mut held = self.store.0.held.lock().expect("the lease");
            if let Some(h) = held.as_ref()
                && h.holder != self.holder
                && !h.holder.is_empty()
                && self.watch.fresh(&h.version.to_string(), h.duration)
            {
                return Ok(Taken::ByOther {
                    holder: h.holder.clone(),
                });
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
mod tests {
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
        assert!(t.ready_lead > Duration::ZERO && t.ready_lead < t.margin);
        // S34: a renewal given up is tried again before readiness falls,
        // and a 2 s renewal is not given up.
        assert_eq!(t.attempt, Duration::from_millis(2500));
        assert!(t.renew_every + t.attempt < t.duration - t.margin - t.ready_lead);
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
            assert!(a.acting() && a.ready());
            assert_eq!(a.renew().await.unwrap(), Role::Leading);
            assert!(matches!(b.renew().await.unwrap(), Role::Standby { .. }));
            assert!(!b.acting() && !b.ready());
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
        let mut a_ready_last = None;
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
            if a.ready() {
                a_ready_last = Some(t);
            }
            if b.acting() && b_first.is_none() {
                b_first = Some(t);
            }
            advance(secs(1)).await;
        }
        // A's last renewal was at 5 s: it acts until 5 + 15 - 5, is ready
        // until 2 s before that, and B, which first saw that renewal at 5 s,
        // takes the lease at its first look 15 s later.
        assert_eq!(a_last, Some(14));
        assert_eq!(a_ready_last, Some(12));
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
        let kubeconfig: kube::config::Kubeconfig = serde_json::from_value(json!({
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
        let writer = Writer::from_client(
            kube::Client::try_from(config).unwrap(),
            tenir_cluster::Scope::tenir(),
        );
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
            a.ready(),
            "15 s lease, 5 s margin, 2 s lead: ready within 8 s"
        );
        advance(secs(2)).await;
        assert!(!a.ready(), "readiness falls first");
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
        assert!(a.acting() && a.ready());
        for _ in 0..24 {
            advance(secs(5)).await;
            assert!(a.acting(), "the loop renews every 5 s");
        }
        assert!(matches!(b.renew().await.unwrap(), Role::Standby { .. }));
        stop.send(()).unwrap();
        running.await.unwrap();
        assert!(!a.acting() && !a.ready());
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

    /// S12: a stop in the middle of a renewal that hangs is seen at once: the
    /// replica stops acting, and the release is given up after `renew_every`
    /// rather than waited for.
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
            async fn release(&self) -> Result<(), Error> {
                std::future::pending::<()>().await;
                Ok(())
            }
        }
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
        advance(secs(6)).await;
        // The renewal now hangs; the stop comes in the middle of it.
        let asked = Instant::now();
        stop.send(()).unwrap();
        for _ in 0..100 {
            if !a.acting() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(asked.elapsed(), Duration::ZERO);
        assert!(!a.acting() && !a.ready(), "it stops acting at once");
        running.await.unwrap();
        assert_eq!(
            asked.elapsed(),
            timing.renew_every,
            "the release is given up"
        );
        assert!(
            errors.lock().unwrap().iter().any(|e| e.contains("release")),
            "{errors:?}"
        );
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
        assert!(!a.ready());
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
        Slow(Duration),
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
            }
        }

        async fn release(&self) -> Result<(), Error> {
            self.inner.release().await
        }
    }

    /// A replica whose loop runs on paused time, from `t0`.
    struct Running {
        leadership: Arc<Leadership<Scripted>>,
        errors: Arc<std::sync::atomic::AtomicUsize>,
        t0: Instant,
        stop: tokio::sync::oneshot::Sender<()>,
        task: tokio::task::JoinHandle<()>,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Seen {
        acting: bool,
        ready: bool,
        term: u64,
        errors: usize,
    }

    impl Running {
        fn start(script: impl Fn(u32) -> Step + Send + Sync + 'static) -> Self {
            let timing = Timing::default();
            let leadership = Arc::new(Leadership::new(
                Scripted {
                    inner: Memory::new().holder("driver-a", timing.duration),
                    takes: Default::default(),
                    script: Box::new(script),
                },
                timing,
            ));
            let errors = Arc::new(std::sync::atomic::AtomicUsize::new(0));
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
                            move |_| {
                                errors.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            },
                        )
                        .await;
                })
            };
            Self {
                leadership,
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
                ready: self.leadership.ready(),
                term: self.leadership.term(),
                errors: self.errors.load(std::sync::atomic::Ordering::SeqCst),
            }
        }

        /// Samples every 100 ms, 50 ms off the whole seconds, from `from`
        /// to `to` seconds, and asserts the replica acted and was ready at
        /// each, in its first term.
        async fn never_drops(&self, from: f64, to: f64) {
            let mut at = from + 0.05;
            while at < to {
                let seen = self.at(at).await;
                assert!(
                    seen.acting && seen.ready && seen.term == 1,
                    "at {at:.2} s: {seen:?}"
                );
                at += 0.1;
            }
        }

        async fn stop(self) {
            self.stop.send(()).unwrap();
            self.task.await.unwrap();
        }
    }

    /// S34: exactly one renewal fails, the one at 5 s. It is tried again
    /// at 6 s, and the replica neither stops acting nor stops being ready,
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
    /// each was sent, so the replica stays ready and acting, for a minute.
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
    /// every second. Readiness falls at `S + 8` = 18 s, after the tries
    /// at 15, 16 and 17 failed; acting at `S + 10` = 20 s, after the tries
    /// at 15 to 19. The API comes back at 22 s, and the term moves.
    #[tokio::test(start_paused = true)]
    async fn renewals_that_fail_at_once_drop_readiness_at_8_and_acting_at_10() {
        let r = Running::start(|n| {
            if (3..10).contains(&n) {
                Step::Fail
            } else {
                Step::Answer
            }
        });
        r.leadership.first_look().await;
        r.never_drops(0.0, 17.9).await;
        let at = |acting, ready, term, errors| Seen {
            acting,
            ready,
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
    /// and is given up after 2.5 s: at 17.5 and at 20 s. Readiness falls at
    /// 18 s, after one given up; acting at 20 s, as the second is.
    #[tokio::test(start_paused = true)]
    async fn renewals_that_hang_drop_readiness_at_8_and_acting_at_10() {
        let r = Running::start(|n| if n >= 3 { Step::Hang } else { Step::Answer });
        r.leadership.first_look().await;
        r.never_drops(0.0, 17.4).await;
        let at = |acting, ready, errors| Seen {
            acting,
            ready,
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
        assert!(a.acting() && a.ready());
        // A wall clock set back an hour: nothing.
        *jump.lock().unwrap() = -3_600_000;
        assert!(a.acting() && a.ready());
        // 5 s that the monotonic clock did not count: the margin, still
        // safe.
        *jump.lock().unwrap() = 5_000;
        assert!(a.acting() && a.ready());
        // More than the margin: lapsed, at once.
        assert!(!watching.is_finished());
        let woke = Instant::now();
        *jump.lock().unwrap() = 5_001;
        assert!(!a.acting() && !a.ready());
        assert!(matches!(a.require(), Err(Error::NotLeader { .. })));
        a.lapsed().await;
        // The write in flight is given up within a look.
        let lapsed = watching.await.unwrap();
        assert!(lapsed - woke <= timing.look_every, "{:?}", lapsed - woke);
        // Until the next renewal answers, which starts a new term (the
        // other replica may have acted meanwhile).
        assert_eq!(a.renew().await.unwrap(), Role::Leading);
        assert!(a.acting() && a.ready());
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
        assert!(a.acting() && a.ready(), "renewed at its look, at 2 s");
        assert_eq!(a.term(), 2);
        stop.send(()).unwrap();
        running.await.unwrap();
    }
}
