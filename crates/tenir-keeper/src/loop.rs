// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper's loop and its endpoints: `/healthz`, `/metrics` in
//! Prometheus' text format, `/status`, the last tick as JSON with the
//! platform's components and the workloads' states, and
//! `/workloads/<team>/<name>`, one workload with its recent runs.

use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use serde_json::json;
use tenir_githost::GitHost;
use tenir_record::values::WorkloadRef;

use crate::runs::{Runs, RunsError};

use crate::execute::Checker;
use crate::state::{Shared, Status};
use crate::{Keeper, RecordSource};
use tenir_cluster::gitops::GitOpsEngine;

/// How long one tick may take, by default: past it, the tick stops and
/// says so. A proof's runs are within it.
pub const TICK_LIMIT: Duration = Duration::from_secs(2 * 60 * 60);

/// Ticks every `every` until `stop` resolves, each tick within `limit`.
/// Before each tick, and every `every` while it runs, `lead` says whether
/// this keeper holds the lease: `Ok(None)` when it does, the other holder
/// when it does not. A tick whose keeper loses the lease stops, and so
/// does one that `stop` comes during.
pub async fn run<H, S, G, C, L, F>(
    keeper: &Keeper<H, S, G, C>,
    every: Duration,
    limit: Duration,
    shared: &Shared,
    lead: L,
    stop: impl Future<Output = ()>,
) where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
    L: Fn() -> F,
    F: Future<Output = Result<Option<String>, String>>,
{
    tokio::pin!(stop);
    shared.stale_after(limit + every * 2).await;
    let mut ticker = tokio::time::interval(every);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = &mut stop => return,
            _ = ticker.tick() => {}
        }
        let status = match lead().await {
            Ok(None) => {
                let renew = async {
                    loop {
                        tokio::time::sleep(every).await;
                        if let Ok(Some(holder)) = lead().await {
                            return holder;
                        }
                    }
                };
                tokio::select! {
                    () = &mut stop => return,
                    ended = tokio::time::timeout(limit, keeper.tick()) => {
                        ended.unwrap_or_else(|_| Status::Failed {
                            error: format!(
                                "the tick did not end within {}s, so it stopped",
                                limit.as_secs()
                            ),
                        })
                    }
                    holder = renew => Status::Failed {
                        error: format!("the lease went to {holder} during the tick, so the tick stopped"),
                    },
                }
            }
            Ok(Some(holder)) => Status::Standby { holder },
            Err(error) => Status::Failed { error },
        };
        shared.record(status).await;
        if let Some(synced) = keeper.last_ax_sync() {
            shared.record_ax(synced).await;
        }
        shared.record_declarations(&keeper.picked_up()).await;
        if let Some(views) = keeper.last_views() {
            shared.record_views(views).await;
        }
        if let Some(record) = keeper.last_record() {
            shared.record_snapshot(record).await;
        }
    }
}

/// `/healthz`: 200 while the keeper's ticks end, 503 with why when they
/// stopped ending.
async fn healthz(State(shared): State<Shared>) -> axum::response::Response {
    match shared.health().await {
        Ok(()) => (StatusCode::OK, "ok\n").into_response(),
        Err(why) => (StatusCode::SERVICE_UNAVAILABLE, format!("{why}\n")).into_response(),
    }
}

pub fn router(shared: Shared) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/status", get(status))
        .route("/metrics", get(metrics))
        .route("/workloads", get(workloads))
        .route("/platform", get(platform))
        .route("/decisions", get(decisions))
        .route("/changelog", get(changelog))
        .route("/changes", get(changes))
        .route("/slack/matters", get(matters))
        .with_state(shared)
}

/// `POST /runs/<team>/<name>` starts a run of the workload, and `GET` lists
/// its runs, the latest first.
pub fn runs_router(runs: Arc<dyn Runs>) -> Router {
    Router::new()
        .route("/runs/{team}/{name}", get(list_runs).post(start_run))
        .with_state(runs)
}

fn not_a_workload(why: &str) -> axum::response::Response {
    (StatusCode::BAD_REQUEST, axum::Json(json!({ "error": why }))).into_response()
}

fn failed(e: &RunsError) -> axum::response::Response {
    let status = match e {
        RunsError::NoWorkload(_) => StatusCode::NOT_FOUND,
        RunsError::Busy { .. } => StatusCode::CONFLICT,
        RunsError::Cluster(_) => StatusCode::BAD_GATEWAY,
    };
    (status, axum::Json(json!({ "error": e.to_string() }))).into_response()
}

async fn start_run(
    State(runs): State<Arc<dyn Runs>>,
    Path((team, name)): Path<(String, String)>,
) -> axum::response::Response {
    let workload = match WorkloadRef::parse(&format!("{team}/{name}")) {
        Ok(w) => w,
        Err(why) => return not_a_workload(&why),
    };
    match runs.start(&workload).await {
        Ok(job) => (StatusCode::ACCEPTED, axum::Json(json!({ "job": job }))).into_response(),
        Err(e) => failed(&e),
    }
}

async fn list_runs(
    State(runs): State<Arc<dyn Runs>>,
    Path((team, name)): Path<(String, String)>,
) -> axum::response::Response {
    let workload = match WorkloadRef::parse(&format!("{team}/{name}")) {
        Ok(w) => w,
        Err(why) => return not_a_workload(&why),
    };
    match runs.list(&workload).await {
        Ok(list) => axum::Json(list).into_response(),
        Err(e) => failed(&e),
    }
}

/// `GET /workloads/<team>/<name>`: the workload as the last tick saw it,
/// with its recent runs when the keeper can list them.
pub fn workload_router(shared: Shared, runs: Option<Arc<dyn Runs>>) -> Router {
    Router::new()
        .route("/workloads/{team}/{name}", get(workload))
        .with_state((shared, runs))
}

async fn workload(
    State((shared, runs)): State<(Shared, Option<Arc<dyn Runs>>)>,
    Path((team, name)): Path<(String, String)>,
) -> axum::response::Response {
    let workload = match WorkloadRef::parse(&format!("{team}/{name}")) {
        Ok(w) => w,
        Err(why) => return not_a_workload(&why),
    };
    let report = shared.report().await;
    let Some(view) = report
        .workloads
        .into_iter()
        .find(|v| v.workload == workload.to_string())
    else {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(
                json!({ "error": format!("{workload} is not a workload of {}", report.cluster) }),
            ),
        )
            .into_response();
    };
    let mut body = json!({ "workload": view });
    if let Some(runs) = runs {
        match runs.list(&workload).await {
            Ok(list) => body["runs"] = json!(list),
            Err(e) => body["runsError"] = json!(e.to_string()),
        }
    }
    axum::Json(body).into_response()
}

/// Serves the endpoints on `address` until `stop` resolves, with the runs'
/// endpoints when the keeper can start runs.
pub async fn serve(
    address: SocketAddr,
    shared: Shared,
    runs: Option<Arc<dyn Runs>>,
    stop: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    serve_with(address, shared, runs, stop).await
}

/// The keeper's endpoints for people and the cluster: its state, and the
/// runs' when the keeper can start runs. The engine jobs' are not among
/// them: they listen apart, see [`serve_engine`].
pub fn app(shared: Shared, runs: Option<Arc<dyn Runs>>) -> Router {
    let mut app = router(shared.clone()).merge(workload_router(shared, runs.clone()));
    if let Some(runs) = runs {
        app = app.merge(runs_router(runs));
    }
    app
}

/// As [`serve`].
pub async fn serve_with(
    address: SocketAddr,
    shared: Shared,
    runs: Option<Arc<dyn Runs>>,
    stop: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(address).await?;
    axum::serve(listener, app(shared, runs))
        .with_graceful_shutdown(stop)
        .await
}

/// Serves the engine jobs' endpoints alone on `address`, which is all an
/// engine Job's pod may reach of the keeper: it starts no run and reads
/// nothing else.
pub async fn serve_engine(
    address: SocketAddr,
    pending: crate::engine_jobs::Pending,
    stop: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(address).await?;
    axum::serve(listener, crate::engine_jobs::router(pending))
        .with_graceful_shutdown(stop)
        .await
}

/// Serves `app` on `address`: the engine's port, where the engine jobs'
/// endpoints and the agent's questions listen apart from the rest.
pub async fn serve_router(
    address: SocketAddr,
    app: Router,
    stop: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(address).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(stop)
        .await
}

/// The keeper's report, through the secret filter: this endpoint asks for no
/// sign-in, and a tick's error can quote what a command or a server answered.
async fn status(State(shared): State<Shared>) -> impl IntoResponse {
    let text = serde_json::to_string(&shared.report().await).unwrap_or_else(|_| "{}".into());
    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        tenir_secrets::filter(&text).text,
    )
}

async fn workloads(State(shared): State<Shared>) -> impl IntoResponse {
    axum::Json(shared.report().await.workloads)
}

async fn platform(State(shared): State<Shared>) -> impl IntoResponse {
    let report = shared.report().await;
    axum::Json(
        json!({ "cluster": report.cluster, "components": report.components, "blocked": report.blocked }),
    )
}

async fn decisions(State(shared): State<Shared>) -> impl IntoResponse {
    axum::Json(shared.report().await.decisions)
}

async fn changelog(State(shared): State<Shared>) -> impl IntoResponse {
    axum::Json(shared.report().await.changelog)
}

async fn changes(State(shared): State<Shared>) -> impl IntoResponse {
    axum::Json(shared.report().await.changes)
}

/// `GET /slack/matters`: where Tenir lives in Slack, as the charter says,
/// and what those channels should show now: the open matters and those that
/// ended in the last day.
async fn matters(State(shared): State<Shared>) -> impl IntoResponse {
    let report = shared.report().await;
    axum::Json(tenir_chat::Listing {
        cluster: report.cluster.clone(),
        channels: report
            .slack
            .as_ref()
            .map(|s| s.channels.iter().map(ToString::to_string).collect())
            .unwrap_or_default(),
        act_for_people: report.slack.as_ref().is_some_and(|s| s.act_for_people),
        matters: report.matters,
    })
}

async fn metrics(State(shared): State<Shared>) -> impl IntoResponse {
    let report = shared.report().await;
    let state = match &report.last {
        Status::Starting => "starting",
        Status::Invalid { .. } => "invalid",
        Status::NoCharter { .. } => "no_charter",
        Status::Held { .. } => "held",
        Status::Standby { .. } => "standby",
        Status::Idle { .. } => "idle",
        Status::Waiting { .. } => "waiting",
        Status::Opened { .. } => "opened",
        Status::Rebuilt { .. } => "rebuilt",
        Status::Merged { .. } => "merged",
        Status::Materialising { .. } => "materialising",
        Status::Applying { .. } => "applying",
        Status::Checking { .. } => "checking",
        Status::Declined { .. } => "declined",
        Status::HeldBack { .. } => "held_back",
        Status::Foreign { .. } => "foreign",
        Status::Failed { .. } => "failed",
    };
    let body = format!(
        "# HELP tenir_keeper_ticks_total Ticks since the keeper started.\n\
         # TYPE tenir_keeper_ticks_total counter\n\
         tenir_keeper_ticks_total {}\n\
         # HELP tenir_keeper_state The outcome of the last tick.\n\
         # TYPE tenir_keeper_state gauge\n\
         tenir_keeper_state{{cluster=\"{}\",state=\"{state}\"}} 1\n",
        report.ticks, report.cluster
    );
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], body)
}
