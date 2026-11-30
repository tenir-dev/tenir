// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The lease passes from a keeper that stops to the one on standby within
//! seconds. The keeper that stops lets its tick end and gives the lease
//! back; the one on standby asks for it every few seconds between its
//! ticks. Told on tokio's clock, paused, with a cluster's settings: a tick
//! every 30 s and a lease of 90 s.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tempfile::TempDir;
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate, Revision};
use tenir_keeper::r#loop::{STANDBY_LOOK, STOP_GRACE, TICK_LIMIT, run};
use tenir_keeper::state::{Shared, Status};
use tenir_keeper::{Error, Keeper, RecordSource};
use tenir_packs::Index;
use tenir_record::{Name, RecordError, Snapshot};
use tokio::time::{Instant, sleep, sleep_until};

const TICK: Duration = Duration::from_secs(30);
/// Three ticks, as the keeper's command sets it.
const LEASE: Duration = Duration::from_secs(90);

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// Whether `span` is `at`, to tokio's millisecond.
fn about(span: Duration, at: Duration) -> bool {
    span >= at && span < at + Duration::from_millis(2)
}

/// A record whose reading takes a while of tokio's clock and then fails,
/// so that each tick takes that while. It counts its readings: a tick
/// reads the record once.
struct Takes {
    takes: Duration,
    read: AtomicU64,
}

impl RecordSource for Takes {
    async fn record(&self, _: &Revision) -> Result<(Snapshot, Vec<RecordError>), Error> {
        self.read.fetch_add(1, Ordering::SeqCst);
        sleep(self.takes).await;
        Err(Error::Record("no record here".into()))
    }
}

fn keeper(dir: &TempDir, takes: Duration) -> Keeper<LocalHost, Takes> {
    let files: Files = BTreeMap::from([("README.md".to_owned(), Some(b"record\n".to_vec()))]);
    let host = LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|_| Gate::Pending),
    )
    .unwrap();
    Keeper::new(
        Name::new("lab").unwrap(),
        host,
        Takes {
            takes,
            read: AtomicU64::new(0),
        },
        Index::builtin().unwrap(),
    )
}

/// The Lease as `take_lease` keeps it, on tokio's clock: its holder and
/// when the holder last renewed it. Another keeper takes it once its holder
/// has not renewed it for a whole lease, or at once once it is given back.
#[derive(Clone, Default)]
struct Lease(Arc<Mutex<Lent>>);

#[derive(Default)]
struct Lent {
    holder: Option<(String, Instant)>,
    /// When each keeper first took it.
    taken: BTreeMap<String, Instant>,
    asked: u64,
}

impl Lease {
    fn take(&self, who: &str) -> Result<Option<String>, String> {
        let mut lent = self.0.lock().unwrap();
        lent.asked += 1;
        let now = Instant::now();
        if let Some((holder, renewed)) = &lent.holder
            && holder != who
            && now.duration_since(*renewed) < LEASE
        {
            return Ok(Some(holder.clone()));
        }
        lent.holder = Some((who.to_owned(), now));
        lent.taken.entry(who.to_owned()).or_insert(now);
        Ok(None)
    }

    fn give_back(&self, who: &str) {
        let mut lent = self.0.lock().unwrap();
        if lent
            .holder
            .as_ref()
            .is_some_and(|(holder, _)| holder == who)
        {
            lent.holder = None;
        }
    }

    fn taken(&self, who: &str) -> Option<Instant> {
        self.0.lock().unwrap().taken.get(who).copied()
    }

    fn asked(&self) -> u64 {
        self.0.lock().unwrap().asked
    }

    fn lead(
        &self,
        who: &'static str,
    ) -> impl Fn() -> std::future::Ready<Result<Option<String>, String>> {
        let lease = self.clone();
        move || std::future::ready(lease.take(who))
    }
}

/// Keeper `a` holds the lease and ticks from 0 s; each of its ticks takes
/// 5 s. Keeper `b` starts at 10 s, on standby. At 62 s, 2 s into `a`'s
/// third tick, `a` is asked to stop, as Kubernetes asks the old pod once
/// the new one is ready. `a` lets that tick end at 65 s and gives the lease
/// back, and `b` takes it at its next look and ticks.
///
/// Before, `a` heard no SIGTERM and gave nothing back: `b` waited for the
/// lease to run out, 90 s after `a`'s last renewal, and then for its own
/// next tick.
#[tokio::test(start_paused = true)]
async fn the_lease_passes_within_seconds_of_a_stop() {
    let (a_dir, b_dir) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let (a, b) = (keeper(&a_dir, secs(5)), keeper(&b_dir, secs(5)));
    let lease = Lease::default();
    let start = Instant::now();
    let a_stopped = async {
        run(
            &a,
            TICK,
            TICK_LIMIT,
            &Shared::new("lab"),
            lease.lead("a"),
            sleep_until(start + secs(62)),
        )
        .await;
        let at = Instant::now();
        lease.give_back("a");
        at
    };
    let b_shared = Shared::new("lab");
    let b_runs = async {
        sleep(secs(10)).await;
        run(
            &b,
            TICK,
            TICK_LIMIT,
            &b_shared,
            lease.lead("b"),
            sleep_until(start + secs(120)),
        )
        .await;
    };
    let (a_stopped, ()) = tokio::join!(a_stopped, b_runs);
    assert!(
        about(a_stopped - start, secs(65)),
        "a's tick under way ends before a stops: {:?}",
        a_stopped - start
    );
    let taken = lease.taken("b").expect("b takes the lease") - start;
    assert!(
        taken > secs(65) && taken <= secs(65) + STANDBY_LOOK,
        "b takes the lease within a look of its return, not once it runs out at {}s: at {taken:?}",
        (secs(60) + LEASE).as_secs()
    );
    // b ticks as it takes the lease, not at its next tick at 70 s, and a
    // whole tick later, at 96 s: twice before it stops at 120 s.
    assert_eq!(b.source.read.load(Ordering::SeqCst), 2);
    assert!(
        matches!(b_shared.report().await.last, Status::Failed { .. }),
        "b ticked: {:?}",
        b_shared.report().await.last
    );
}

/// A keeper that is killed gives nothing back: the lease runs out 90 s
/// after its last renewal, and the keeper on standby takes it at its first
/// look after that, not at its next tick.
#[tokio::test(start_paused = true)]
async fn a_lease_not_given_back_is_taken_once_it_runs_out() {
    let (a_dir, b_dir) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let (a, b) = (keeper(&a_dir, secs(5)), keeper(&b_dir, secs(5)));
    let lease = Lease::default();
    let start = Instant::now();
    // a renews at 0, 30 and 60 s, and is killed at 62 s, in its tick.
    let a_shared = Shared::new("lab");
    let a_killed = tokio::time::timeout_at(
        start + secs(62),
        run(
            &a,
            TICK,
            TICK_LIMIT,
            &a_shared,
            lease.lead("a"),
            std::future::pending(),
        ),
    );
    let b_runs = async {
        sleep(secs(10)).await;
        run(
            &b,
            TICK,
            TICK_LIMIT,
            &Shared::new("lab"),
            lease.lead("b"),
            sleep_until(start + secs(200)),
        )
        .await;
    };
    let (killed, ()) = tokio::join!(a_killed, b_runs);
    assert!(killed.is_err(), "a never stopped by itself");
    let taken = lease.taken("b").expect("b takes the lease") - start;
    let runs_out = secs(60) + LEASE;
    assert!(
        taken >= runs_out && taken <= runs_out + STANDBY_LOOK,
        "b takes the lease within a look of {runs_out:?}, not at its tick at 160 s: at {taken:?}"
    );
}

/// A tick that does not end within the grace is cut there, so that the
/// lease still goes back before Kubernetes kills the pod.
#[tokio::test(start_paused = true)]
async fn a_stop_cuts_a_tick_that_goes_on_past_its_grace() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(&dir, secs(60 * 60));
    let start = Instant::now();
    run(
        &keeper,
        TICK,
        TICK_LIMIT,
        &Shared::new("lab"),
        || std::future::ready(Ok(None)),
        sleep(secs(5)),
    )
    .await;
    assert!(
        about(Instant::now() - start, secs(5) + STOP_GRACE),
        "{:?}",
        Instant::now() - start
    );
}

/// An hour of a keeper on standby asks GitHub nothing: it ticks never, and
/// its looks are at the lease alone, every 2 s, in the cluster's API. The
/// keeper that holds the lease ticks as often as before, once every 30 s,
/// so the requests GitHub counts in an hour stay what they were.
#[tokio::test(start_paused = true)]
async fn an_hour_on_standby_asks_github_nothing() {
    let (a_dir, b_dir) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let (a, b) = (keeper(&a_dir, secs(5)), keeper(&b_dir, secs(5)));
    let lease = Lease::default();
    let start = Instant::now();
    // Just before the hour's last second, away from any tick or look.
    let hour = start + secs(60 * 60) - Duration::from_millis(500);
    let (a_shared, b_shared) = (Shared::new("lab"), Shared::new("lab"));
    tokio::join!(
        run(
            &a,
            TICK,
            TICK_LIMIT,
            &a_shared,
            lease.lead("a"),
            sleep_until(hour)
        ),
        async {
            sleep(secs(1)).await;
            run(
                &b,
                TICK,
                TICK_LIMIT,
                &b_shared,
                lease.lead("b"),
                sleep_until(hour),
            )
            .await;
        },
    );
    assert_eq!(b.source.read.load(Ordering::SeqCst), 0, "b never ticked");
    assert!(matches!(
        b_shared.report().await.last,
        Status::Standby { .. }
    ));
    assert_eq!(
        a.source.read.load(Ordering::SeqCst),
        120,
        "a ticks once every 30 s"
    );
    // a asks at each of its 120 ticks; b at its 120 ticks and at 14 looks
    // between each two.
    assert_eq!(lease.asked(), 120 + 120 * 15);
}
