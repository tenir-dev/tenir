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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// How long the lease lasts without a renewal.
    pub duration: Duration,
    /// How often the holder renews it, and how long a renewal or a release
    /// may take before it is given up.
    pub renew_every: Duration,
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

    async fn release(&self) -> Result<(), Error> {
        Ok(self.writer.release_lease(&self.config).await?)
    }
}

/// Whether this driver may act now.
pub struct Leadership<L> {
    lease: L,
    timing: Timing,
    state: Mutex<State>,
    /// Until when this driver may act, from its last good renewal: `None`
    /// when it may not. Watched by the writes in flight.
    until: watch::Sender<Option<Instant>>,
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
            state: Mutex::new(State::default()),
            until: watch::channel(None).0,
            looks: watch::channel(0).0,
        }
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
                self.until.send_replace(Some(
                    sent + self.timing.duration.saturating_sub(self.timing.margin),
                ));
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
        self.until
            .borrow()
            .is_some_and(|until| Instant::now() < until)
    }

    /// Whether the door may send this replica its questions: while it acts,
    /// except the last `ready_lead` of it, so that readiness falls before
    /// acting does. A stopped replica is never ready.
    pub fn ready(&self) -> bool {
        !self.state().stopped
            && self
                .until
                .borrow()
                .is_some_and(|until| Instant::now() + self.timing.ready_lead < until)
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
    pub async fn lapsed(&self) {
        let mut until = self.until.subscribe();
        loop {
            let end = *until.borrow_and_update();
            match end {
                Some(end) if Instant::now() < end => {
                    tokio::select! {
                        () = tokio::time::sleep_until(end) => {}
                        changed = until.changed() => {
                            if changed.is_err() {
                                return;
                            }
                        }
                    }
                }
                _ => return,
            }
        }
    }

    /// Stops acting at once, for good: readiness falls, every write in flight
    /// is given up, and no renewal makes it act again.
    pub fn stop(&self) {
        self.state().stopped = true;
        self.until.send_replace(None);
    }

    /// Stops acting at once and gives the lease back, so that the other
    /// driver need not wait for it to run out.
    pub async fn give_back(&self) -> Result<(), Error> {
        self.until.send_replace(None);
        self.lease.release().await
    }

    /// Renews every `renew_every` while this driver holds the lease, and
    /// looks every `look_every` while it does not, until `stop` is done. A
    /// stop is seen at once, in the middle of a renewal too. Then it stops
    /// acting ([`Leadership::stop`]) and gives the lease back. A renewal or
    /// a release that takes longer than `renew_every` is given up. `on_error`
    /// hears every renewal that failed, and a release that did.
    pub async fn run(&self, stop: impl Future<Output = ()>, mut on_error: impl FnMut(&Error)) {
        tokio::pin!(stop);
        let limit = self.timing.renew_every;
        let late = |what: &str| {
            Error::Invalid(format!(
                "the lease's {what} had no answer within {} s",
                limit.as_secs_f64()
            ))
        };
        loop {
            self.state().turned = Some(Instant::now());
            tokio::select! {
                biased;
                () = &mut stop => break,
                renewed = tokio::time::timeout(limit, self.renew()) => match renewed {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => on_error(&e),
                    Err(_) => on_error(&late("renewal")),
                },
            }
            self.looks.send_modify(|n| *n += 1);
            let wait = if self.acting() {
                self.timing.renew_every
            } else {
                self.timing.look_every
            };
            tokio::select! {
                biased;
                () = &mut stop => break,
                () = tokio::time::sleep(wait) => {}
            }
        }
        self.stop();
        match tokio::time::timeout(limit, self.lease.release()).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => on_error(&e),
            Err(_) => on_error(&late("release")),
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
    /// once this replica has seen it unchanged for its duration (1 s here,
    /// in real time, against a mock API server).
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
                "spec": { "holderIdentity": "driver-a", "leaseDurationSeconds": 1,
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
            duration: secs(1),
            ..Timing::default()
        };
        let b = KubeLease::new(
            writer,
            "tenir-runs-growth",
            "tenir-session-driver",
            "driver-b",
            timing,
        );
        // An hour behind, and renewing: a new version every 600 ms. Each
        // take finds it fresh, and writes nothing (a take that wrote would
        // answer `Held`).
        for version in ["7", "8", "9", "10"] {
            serve(version, "2026-12-05T23:00:00Z").await;
            assert!(
                matches!(b.take().await.unwrap(), Taken::ByOther { .. }),
                "version {version}"
            );
            sleep(Duration::from_millis(600)).await;
        }
        // An hour ahead, and stopped: version 11 does not change.
        serve("11", "2026-12-06T01:00:00Z").await;
        assert!(matches!(b.take().await.unwrap(), Taken::ByOther { .. }));
        sleep(Duration::from_millis(500)).await;
        assert!(matches!(b.take().await.unwrap(), Taken::ByOther { .. }));
        sleep(Duration::from_millis(600)).await;
        assert_eq!(
            b.take().await.unwrap(),
            Taken::Held,
            "seen unchanged for 1.1 s"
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
}
