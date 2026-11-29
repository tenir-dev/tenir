// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A tick has an end: one that does not end within its limit stops and
//! says so, one whose keeper loses the lease meanwhile stops, and the
//! keeper's health says whether its ticks still end.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tempfile::TempDir;
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate, Revision};
use tenir_keeper::state::{Shared, Status};
use tenir_keeper::{Error, Keeper, RecordSource};
use tenir_packs::Index;
use tenir_record::{Name, RecordError, Snapshot};
use tower::ServiceExt;

/// A record that never arrives, as from a GitHub that never answers.
struct Hangs;

impl RecordSource for Hangs {
    async fn record(&self, _: &Revision) -> Result<(Snapshot, Vec<RecordError>), Error> {
        std::future::pending().await
    }
}

fn keeper(dir: &TempDir) -> Keeper<LocalHost, Hangs> {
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
        Hangs,
        Index::builtin().unwrap(),
    )
}

async fn health(shared: &Shared) -> StatusCode {
    tenir_keeper::r#loop::router(shared.clone())
        .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

/// A tick that does not end within its limit stops, says so, and the next
/// tick comes.
#[tokio::test]
async fn a_tick_ends_within_its_limit() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(&dir);
    let shared = Shared::new("lab");
    tenir_keeper::r#loop::run(
        &keeper,
        Duration::from_millis(100),
        Duration::from_millis(300),
        &shared,
        || async { Ok(None) },
        tokio::time::sleep(Duration::from_secs(2)),
    )
    .await;
    let report = shared.report().await;
    assert!(report.ticks >= 2, "ticks go on: {}", report.ticks);
    assert!(
        matches!(&report.last, Status::Failed { error } if error.contains("did not end within 0s")),
        "{:?}",
        report.last
    );
    assert_eq!(health(&shared).await, StatusCode::OK, "its ticks end");
}

/// A tick whose keeper loses the lease meanwhile stops. On tokio's clock,
/// paused: the stop at the end lets the hanging tick go on for its grace.
#[tokio::test(start_paused = true)]
async fn a_tick_stops_when_its_keeper_loses_the_lease() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(&dir);
    let shared = Shared::new("lab");
    // The keeper holds the lease when the tick starts; at the first renewal
    // another keeper has it.
    let asked = Arc::new(AtomicU32::new(0));
    tenir_keeper::r#loop::run(
        &keeper,
        Duration::from_millis(100),
        Duration::from_secs(60),
        &shared,
        || {
            let asked = asked.clone();
            async move {
                if asked.fetch_add(1, Ordering::SeqCst) == 1 {
                    Ok(Some("tenir-keeper-other".to_owned()))
                } else {
                    Ok(None)
                }
            }
        },
        tokio::time::sleep(Duration::from_millis(250)),
    )
    .await;
    let report = shared.report().await;
    assert_eq!(report.ticks, 1, "{:?}", report.last);
    assert!(
        matches!(&report.last, Status::Failed { error } if error.contains("the lease went to tenir-keeper-other")),
        "{:?}",
        report.last
    );
}

/// The keeper is unhealthy when its ticks stopped ending: when no tick has
/// ended, or the last one ended, longer ago than its ticks may take. The
/// test gives the keeper an hour, which no machine takes, or no time at all,
/// which every check overruns, so that it does not depend on how fast the
/// machine runs it.
#[tokio::test]
async fn health_says_whether_ticks_still_end() {
    let hour = Duration::from_secs(60 * 60);
    let shared = Shared::new("lab");
    shared.stale_after(hour).await;
    assert_eq!(
        health(&shared).await,
        StatusCode::OK,
        "a keeper just started"
    );
    shared.stale_after(Duration::ZERO).await;
    // Time passes between two checks, however fast the machine is.
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(health(&shared).await, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        shared
            .health()
            .await
            .unwrap_err()
            .starts_with("no tick has ended")
    );
    shared
        .record(Status::Idle {
            revision: "abc".into(),
        })
        .await;
    shared.stale_after(hour).await;
    assert_eq!(health(&shared).await, StatusCode::OK, "a tick just ended");
    shared.stale_after(Duration::ZERO).await;
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(health(&shared).await, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        shared
            .health()
            .await
            .unwrap_err()
            .starts_with("the last tick ended")
    );
}

/// Starts nothing: the runs' endpoint is only to be found.
struct NoRuns;

impl tenir_keeper::runs::Runs for NoRuns {
    fn start<'a>(
        &'a self,
        _: &'a tenir_record::values::WorkloadRef,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<String, tenir_keeper::runs::RunsError>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async { Ok("started".into()) })
    }
    fn list<'a>(
        &'a self,
        _: &'a tenir_record::values::WorkloadRef,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<
                        Vec<tenir_keeper::runs::RunSummary>,
                        tenir_keeper::runs::RunsError,
                    >,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// The engine jobs' endpoints listen apart: an engine Job's pod reaches
/// them, and not the one that starts runs.
#[tokio::test]
async fn the_engine_reaches_only_its_own_endpoints() {
    let app = tenir_keeper::r#loop::app(Shared::new("lab"), Some(Arc::new(NoRuns)));
    let engine = tenir_keeper::engine_jobs::router(tenir_keeper::engine_jobs::Pending::default());
    let call = |router: axum::Router, method: &str, path: &str| {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        async move { router.oneshot(request).await.unwrap().status() }
    };
    assert_ne!(
        call(app.clone(), "POST", "/runs/growth/notes").await,
        StatusCode::NOT_FOUND,
        "people start runs here"
    );
    assert_eq!(
        call(engine.clone(), "POST", "/runs/growth/notes").await,
        StatusCode::NOT_FOUND,
        "not from the engine's port"
    );
    assert_eq!(call(engine, "GET", "/status").await, StatusCode::NOT_FOUND);
    assert_eq!(
        call(app, "GET", "/engine/jobs/one").await,
        StatusCode::NOT_FOUND,
        "and the engine's are not on the main port"
    );
    // The engine's pods may reach the engine's port of the keeper alone.
    let policy = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packs/tenir/templates/engine.yaml"),
    )
    .unwrap();
    let egress = policy.split("kind: NetworkPolicy").nth(1).unwrap();
    let to_keeper = egress
        .split("app.kubernetes.io/name: tenir-keeper")
        .nth(1)
        .unwrap();
    let ports = &to_keeper[..to_keeper.find("- to:").unwrap()];
    assert!(ports.contains("port: 8081"), "{ports}");
    assert!(!ports.contains("port: 8080"), "{ports}");
}
