// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Which of a team's two session drivers acts (spec section 7: "two
//! replicas, of which the one holding a lease answers the door").
//!
//! The lease is a Kubernetes Lease in the team's runs namespace, taken and
//! renewed as the keeper's is ([`tenir_cluster::lease`]): every write carries
//! the version it read, so two drivers cannot both take it. [`Leadership`]
//! adds what makes it safe to act on:
//!
//! - A driver acts only while it knows it holds the lease: from a renewal
//!   that succeeded until `margin` before the lease would run out. A driver
//!   that cannot reach the API, or that was stopped for a while, stops acting
//!   before another can take the lease, because the other waits for the whole
//!   duration to pass without a renewal.
//! - The time is measured from before the renewal was sent, so a slow
//!   answer never makes the driver think it holds the lease for longer.
//! - A driver that stops cleanly gives the lease back, and the other takes it
//!   at its next renewal.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tenir_cluster::Writer;
use tenir_cluster::lease::{LeaseConfig, Taken};
use tokio::time::Instant;

use crate::Error;

/// A lease that a driver takes, renews and gives back.
pub trait Lease {
    /// Takes the lease, or renews it if this holder has it. A lease whose
    /// holder stopped renewing for its whole duration is taken over.
    fn take(&self) -> impl Future<Output = Result<Taken, Error>> + Send;

    /// Gives the lease back, if this holder has it.
    fn release(&self) -> impl Future<Output = Result<(), Error>> + Send;
}

/// How long the lease lasts and how it is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// How long the lease lasts without a renewal.
    pub duration: Duration,
    /// How often the holder renews it.
    pub renew_every: Duration,
    /// How long before the lease runs out the holder stops acting.
    pub margin: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            duration: Duration::from_secs(30),
            renew_every: Duration::from_secs(10),
            margin: Duration::from_secs(5),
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
}

/// The Kubernetes Lease of a team's session drivers.
pub struct KubeLease {
    writer: Writer,
    config: LeaseConfig,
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
        }
    }
}

impl Lease for KubeLease {
    async fn take(&self) -> Result<Taken, Error> {
        Ok(self
            .writer
            .take_lease(&self.config, SystemTime::now())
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
}

#[derive(Default)]
struct State {
    /// Until when this driver may act, from its last good renewal.
    until: Option<Instant>,
    /// Who held the lease when it last looked, if not this driver.
    holder: Option<String>,
    /// The stretches of acting so far: one more each time this driver
    /// starts to act after a time it did not.
    term: u64,
}

impl<L: Lease> Leadership<L> {
    pub fn new(lease: L, timing: Timing) -> Self {
        Self {
            lease,
            timing,
            state: Mutex::new(State::default()),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("the leadership's state")
    }

    /// Takes or renews the lease. An error (the API does not answer) leaves
    /// what this driver knew as it was: it goes on acting until the margin
    /// before the lease's end, and no longer.
    pub async fn renew(&self) -> Result<Role, Error> {
        let sent = Instant::now();
        match self.lease.take().await? {
            Taken::Held => {
                let mut state = self.state();
                if !state.until.is_some_and(|until| Instant::now() < until) {
                    state.term += 1;
                }
                state.until = Some(sent + self.timing.duration.saturating_sub(self.timing.margin));
                state.holder = None;
                Ok(Role::Leading)
            }
            Taken::ByOther { holder } => {
                let mut state = self.state();
                state.until = None;
                state.holder = Some(holder.clone());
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
        self.state()
            .until
            .is_some_and(|until| Instant::now() < until)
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

    /// Stops acting at once and gives the lease back, so that the other
    /// driver need not wait for it to run out.
    pub async fn give_back(&self) -> Result<(), Error> {
        {
            let mut state = self.state();
            state.until = None;
        }
        self.lease.release().await
    }

    /// Renews every `renew_every` until `stop` is done, then gives the lease
    /// back. `on_error` hears every renewal that failed.
    pub async fn run(&self, stop: impl Future<Output = ()>, mut on_error: impl FnMut(&Error)) {
        tokio::pin!(stop);
        loop {
            if let Err(e) = self.renew().await {
                on_error(&e);
            }
            tokio::select! {
                () = &mut stop => break,
                () = tokio::time::sleep(self.timing.renew_every) => {}
            }
        }
        if let Err(e) = self.give_back().await {
            on_error(&e);
        }
    }
}

/// A lease kept in memory, for the tests of this crate and of those that
/// use the driver. The holders that share one store compete for it as two
/// replicas compete for a Lease, on tokio's clock.
pub mod memory {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    struct Held {
        holder: String,
        renewed: Instant,
        duration: Duration,
    }

    #[derive(Default)]
    struct Store {
        held: Mutex<Option<Held>>,
        broken: AtomicBool,
    }

    /// The Lease that the holders compete for.
    #[derive(Clone, Default)]
    pub struct Memory(Arc<Store>);

    impl Memory {
        pub fn new() -> Self {
            Self::default()
        }

        /// A replica named `holder`.
        pub fn holder(&self, holder: &str, duration: Duration) -> MemoryLease {
            MemoryLease {
                store: self.clone(),
                holder: holder.to_owned(),
                duration,
            }
        }

        /// While broken, every call fails, as when the API does not answer.
        pub fn break_api(&self, broken: bool) {
            self.0.broken.store(broken, Ordering::SeqCst);
        }

        /// Who holds the lease, and whether it is still fresh.
        pub fn holder_now(&self) -> Option<String> {
            let held = self.0.held.lock().expect("the lease");
            held.as_ref()
                .filter(|h| h.renewed.elapsed() < h.duration)
                .map(|h| h.holder.clone())
        }
    }

    pub struct MemoryLease {
        store: Memory,
        holder: String,
        duration: Duration,
    }

    impl MemoryLease {
        fn check(&self) -> Result<(), Error> {
            if self.store.0.broken.load(Ordering::SeqCst) {
                Err(Error::Invalid("the lease's API does not answer".into()))
            } else {
                Ok(())
            }
        }
    }

    impl Lease for MemoryLease {
        async fn take(&self) -> Result<Taken, Error> {
            self.check()?;
            let mut held = self.store.0.held.lock().expect("the lease");
            if let Some(h) = held.as_ref()
                && h.holder != self.holder
                && h.renewed.elapsed() < h.duration
            {
                return Ok(Taken::ByOther {
                    holder: h.holder.clone(),
                });
            }
            *held = Some(Held {
                holder: self.holder.clone(),
                renewed: Instant::now(),
                duration: self.duration,
            });
            Ok(Taken::Held)
        }

        async fn release(&self) -> Result<(), Error> {
            self.check()?;
            let mut held = self.store.0.held.lock().expect("the lease");
            if held.as_ref().is_some_and(|h| h.holder == self.holder) {
                *held = None;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::{advance, sleep};

    use super::memory::Memory;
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
        for _ in 0..30 {
            advance(secs(10)).await;
            assert!(a.acting());
            assert_eq!(a.renew().await.unwrap(), Role::Leading);
            assert!(matches!(b.renew().await.unwrap(), Role::Standby { .. }));
            assert!(!b.acting());
        }
    }

    /// A driver that stops renewing (killed, stalled, cut off) stops acting
    /// at the margin, and the other takes over only after the whole
    /// duration: at no second do both act.
    #[tokio::test(start_paused = true)]
    async fn a_driver_that_stops_renewing_hands_over_without_an_overlap() {
        let (_, a, b) = pair();
        let mut b_first = None;
        let mut a_last = None;
        for t in 0..=120u64 {
            // A renews at 0 and 10 and then goes quiet, but a zombie still
            // asks itself whether it may act. B looks every 5 s.
            if t <= 10 && t % 10 == 0 {
                a.renew().await.unwrap();
            }
            if t % 5 == 0 {
                b.renew().await.unwrap();
            }
            assert!(!(a.acting() && b.acting()), "both act at {t} s");
            if a.acting() {
                a_last = Some(t);
            }
            if b.acting() && b_first.is_none() {
                b_first = Some(t);
            }
            advance(secs(1)).await;
        }
        // A's last renewal was at 10 s: it acts until 10 + 30 - 5, and B can
        // take the lease at the first look after 10 + 30.
        assert_eq!(a_last, Some(34));
        assert_eq!(b_first, Some(40));
        assert!(b.acting(), "and B goes on acting once it holds the lease");
    }

    #[tokio::test(start_paused = true)]
    async fn a_driver_that_gives_the_lease_back_hands_over_at_once() {
        let (lease, a, b) = pair();
        a.renew().await.unwrap();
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
        advance(secs(24)).await;
        assert!(a.acting(), "30 s lease, 5 s margin: still within 25 s");
        advance(secs(2)).await;
        assert!(!a.acting());
        // The API comes back: it takes its own lease again.
        lease.break_api(false);
        assert_eq!(a.renew().await.unwrap(), Role::Leading);
        assert!(a.acting());
    }

    #[tokio::test(start_paused = true)]
    async fn the_time_is_counted_from_before_the_renewal_was_sent() {
        // A lease whose answer takes 20 s: the driver must not count the 20
        // s as time it still has.
        struct Slow(memory::MemoryLease);
        impl Lease for Slow {
            async fn take(&self) -> Result<Taken, Error> {
                let taken = self.0.take().await;
                sleep(secs(20)).await;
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
        // 20 s have passed since the renewal was sent; 25 s is what it got.
        assert!(slow.acting());
        advance(secs(4)).await;
        assert!(slow.acting());
        advance(secs(2)).await;
        assert!(!slow.acting());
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
        advance(secs(1)).await;
        assert!(a.acting());
        for _ in 0..12 {
            advance(secs(10)).await;
            assert!(a.acting(), "the loop renews every 10 s");
        }
        assert!(matches!(b.renew().await.unwrap(), Role::Standby { .. }));
        stop.send(()).unwrap();
        running.await.unwrap();
        assert!(!a.acting());
        assert_eq!(lease.holder_now(), None, "the lease went back");
        assert_eq!(b.renew().await.unwrap(), Role::Leading);
    }

    #[tokio::test(start_paused = true)]
    async fn the_loop_reports_a_renewal_that_failed() {
        let (lease, a, _) = pair();
        lease.break_api(true);
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let seen = Arc::new(Mutex::new(0));
        let counted = seen.clone();
        let running = tokio::spawn(async move {
            a.run(
                async {
                    let _ = stopped.await;
                },
                move |_| *counted.lock().unwrap() += 1,
            )
            .await;
        });
        sleep(Duration::from_millis(1)).await;
        assert_eq!(*seen.lock().unwrap(), 1, "the first renewal");
        sleep(secs(11)).await;
        assert_eq!(*seen.lock().unwrap(), 2, "the next, 10 s later");
        stop.send(()).unwrap();
        running.await.unwrap();
        assert_eq!(
            *seen.lock().unwrap(),
            3,
            "and the lease that could not be given back"
        );
    }
}
