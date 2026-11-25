// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A run that someone asks for, through `tenir run`, Slack or the console,
//! does not start while the charter is held or the workload's runs are
//! paused, in the record as the keeper's last tick read it. Each comes
//! through `POST /runs/<team>/<name>`.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use tenir_keeper::callers::Callers;
use tenir_keeper::r#loop::app_with;
use tenir_keeper::runs::{RunSummary, Runs, RunsError};
use tenir_keeper::state::Shared;
use tenir_record::Snapshot;
use tenir_record::charter::CharterState;
use tenir_record::values::WorkloadRef;
use tower::ServiceExt;

fn root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Runs that start whenever they are asked, and keep what they started.
#[derive(Default)]
struct Started(Mutex<Vec<String>>);

impl Runs for Started {
    fn start<'a>(
        &'a self,
        workload: &'a WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<String, RunsError>> + Send + 'a>> {
        self.0.lock().unwrap().push(workload.to_string());
        Box::pin(async { Ok("release-notes-manual-1".to_owned()) })
    }

    fn list<'a>(
        &'a self,
        _: &'a WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<RunSummary>, RunsError>> + Send + 'a>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// The record with growth's two workloads placed on lab, as `edit` leaves it.
fn record(edit: impl FnOnce(&mut Snapshot)) -> Arc<Snapshot> {
    let (mut record, errors) =
        Snapshot::from_dir(&root().join("fixtures/records/trees/materialised")).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    edit(&mut record);
    Arc::new(record)
}

/// Asks the keeper, whose last tick read `record`, for a run of
/// growth/release-notes, and gives its answer and the runs that started.
async fn ask(record: Option<Arc<Snapshot>>) -> (StatusCode, Value, Vec<String>) {
    let shared = Shared::new("lab");
    if let Some(record) = record {
        shared.record_snapshot(record).await;
    }
    let runs = Arc::new(Started::default());
    let app = app_with(shared, Some(runs.clone()), Callers::default());
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/runs/growth/release-notes")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let started = runs.0.lock().unwrap().clone();
    (status, body, started)
}

#[tokio::test]
async fn a_run_starts_when_nothing_holds_it_back() {
    let (status, body, started) = ask(Some(record(|_| {}))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(started, ["growth/release-notes"]);
}

#[tokio::test]
async fn a_run_does_not_start_while_the_charter_is_held() {
    let held = record(|r| {
        for charter in r.charters.values_mut() {
            charter.state = CharterState::Held;
        }
    });
    let (status, body, started) = ask(Some(held)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body,
        json!({ "error": "the charter of lab is held: no run starts until ops release it" })
    );
    assert!(started.is_empty(), "{started:?}");
}

#[tokio::test]
async fn a_run_does_not_start_while_the_workload_is_paused() {
    let paused = record(|r| {
        for platform in r.platforms.values_mut() {
            for placed in &mut platform.workloads {
                placed.paused = placed.workload.to_string() == "growth/release-notes";
            }
        }
    });
    let (status, body, started) = ask(Some(paused)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body,
        json!({ "error": "growth/release-notes is paused: no run starts until it is resumed" })
    );
    assert!(started.is_empty(), "{started:?}");
}

#[tokio::test]
async fn a_run_does_not_start_while_a_change_pauses_every_run() {
    let pausing = record(|r| {
        for platform in r.platforms.values_mut() {
            let ax = platform
                .components
                .iter_mut()
                .find(|c| c.name.as_str() == "ax")
                .unwrap();
            ax.change = Some(
                serde_json::from_value(json!({
                    "phase": "upgrade", "step": "pause",
                    "entry": "20261121t030000-upgrade", "paused": true,
                }))
                .unwrap(),
            );
        }
    });
    let (status, body, started) = ask(Some(pausing)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body,
        json!({ "error": "the platform's runs are paused while ax changes: no run starts until the change resumes them" })
    );
    assert!(started.is_empty(), "{started:?}");
}

/// Before its first tick has read the record, the keeper cannot tell whether
/// the charter is held, so no run starts yet.
#[tokio::test]
async fn a_run_does_not_start_before_the_record_is_read() {
    let (status, body, started) = ask(None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(
        body,
        json!({ "error": "the keeper has not read the record yet: ask again once it has" })
    );
    assert!(started.is_empty(), "{started:?}");
}
