// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper's loop and its endpoints: `/healthz`, `/metrics` in
//! Prometheus' text format, `/status`, the last tick as JSON with the
//! platform's components and the workloads' states, and
//! `/workloads/<team>/<name>`, one workload with its recent runs. The
//! console's own two, with its token alone: one run's log, and the record
//! as the last tick read it.

use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use serde_json::json;
use tenir_api::leaving::Leaving;
use tenir_githost::GitHost;
use tenir_record::charter::WorkloadType;
use tenir_record::values::WorkloadRef;

use crate::callers::{Caller, Callers};
use crate::runs::{Runs, RunsError};

use crate::execute::Checker;
use crate::state::{Shared, Status};
use crate::{Keeper, RecordSource};
use tenir_cluster::gitops::GitOpsEngine;

/// How long one tick may take, by default: past it, the tick stops and
/// says so. A workload's proof runs beside the ticks, within its own limit;
/// the runs that prove AX's upgrade are within the tick.
pub const TICK_LIMIT: Duration = Duration::from_secs(2 * 60 * 60);

/// How often a keeper on standby asks for the lease between two ticks, as
/// Kubernetes' own leader election asks: the keeper before it gives the
/// lease back as it stops, and this one takes it within seconds.
pub const STANDBY_LOOK: Duration = Duration::from_secs(2);

/// How long a tick under way may go on once the keeper is asked to stop,
/// so that what it began is done before the lease goes back: well within
/// the 30 seconds Kubernetes leaves between asking a pod to stop and
/// killing it.
pub const STOP_GRACE: Duration = Duration::from_secs(20);

/// Ticks every `every` until `stop` resolves, each tick within `limit`.
/// Before each tick, and every `every` while it runs, `lead` says whether
/// this keeper holds the lease: `Ok(None)` when it does, the other holder
/// when it does not. A tick whose keeper loses the lease stops. A keeper on
/// standby asks again every [`STANDBY_LOOK`] until its next tick, and
/// ticks as soon as the lease is its own. When `stop` comes during a tick,
/// the tick may end first, within [`STOP_GRACE`]; the caller gives the
/// lease back once this returns.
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
    let look = STANDBY_LOOK.min(every);
    loop {
        tokio::select! {
            () = &mut stop => return,
            _ = ticker.tick() => {}
        }
        let next = tokio::time::Instant::now() + every;
        let mut led = lead().await;
        while matches!(led, Ok(Some(_))) && tokio::time::Instant::now() + look < next {
            tokio::select! {
                () = &mut stop => return,
                () = tokio::time::sleep(look) => {}
            }
            led = lead().await;
            if matches!(led, Ok(None)) {
                // This tick comes now, and the next one a whole tick later.
                ticker.reset();
            }
        }
        let mut lost = false;
        let status = match led {
            Ok(None) => {
                let renew = async {
                    loop {
                        tokio::time::sleep(every).await;
                        if let Ok(Some(holder)) = lead().await {
                            return holder;
                        }
                    }
                };
                let tick = tokio::time::timeout(limit, keeper.tick());
                tokio::pin!(tick);
                tokio::select! {
                    () = &mut stop => {
                        let _ = tokio::time::timeout(STOP_GRACE, &mut tick).await;
                        return;
                    }
                    ended = &mut tick => {
                        ended.unwrap_or_else(|_| Status::Failed {
                            error: format!(
                                "the tick did not end within {}s, so it stopped",
                                limit.as_secs()
                            ),
                        })
                    }
                    holder = renew => {
                        lost = true;
                        Status::Failed {
                            error: format!("the lease went to {holder} during the tick, so the tick stopped"),
                        }
                    }
                }
            }
            Ok(Some(holder)) => Status::Standby { holder },
            Err(error) => Status::Failed { error },
        };
        if lost || matches!(status, Status::Standby { .. }) {
            keeper.stop_proof().await;
        }
        shared.record(status).await;
        shared
            .record_sign_in(keeper.sign_in.as_ref().and_then(|s| s.missing()))
            .await;
        shared.record_room(keeper.room_said()).await;
        shared.record_build_waits(keeper.build_waits()).await;
        if let Some(synced) = keeper.last_ax_sync() {
            shared.record_ax(synced).await;
        }
        shared.record_closed(keeper.closed.lines()).await;
        shared.record_declarations(&keeper.picked_up()).await;
        if let Some(views) = keeper.last_views() {
            shared.record_views(views).await;
        }
        if let Some(changes) = keeper.last_changes() {
            shared.record_changes(changes).await;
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
        .with_state(shared)
}

/// `POST /runs/<team>/<name>` starts a run of the workload, and `GET` lists
/// its runs, the latest first. A caller that `callers` knows may say who
/// asked for the run, as `{"askedBy": "<login>"}`, and the run's Job notes
/// it. No run starts while the record that `shared` holds, as the last tick
/// read it, holds the charter or pauses the workload's runs.
pub fn runs_router(runs: Arc<dyn Runs>, callers: Callers, shared: Shared) -> Router {
    Router::new()
        .route("/runs/{team}/{name}", get(list_runs).post(start_run))
        .with_state((runs, callers, shared))
}

/// Why a run that someone asks for now does not start: the charter is held,
/// the workload is placed paused, by a decision answered `pause` or opened
/// with `whileOpen: pause`, or a change under way pauses every run, as AX's
/// upgrade does. Each is read from the record as the keeper's last tick read
/// it, so it holds once its change has merged. The status says whether to
/// ask again later.
async fn held_back(shared: &Shared, workload: &WorkloadRef) -> Option<(StatusCode, String)> {
    let report = shared.report().await;
    let Some(record) = report.record.as_ref() else {
        return Some((
            StatusCode::SERVICE_UNAVAILABLE,
            "the keeper has not read the record yet: ask again once it has".into(),
        ));
    };
    let cluster = report.cluster.as_str();
    if record
        .charters
        .iter()
        .any(|(name, charter)| name.as_str() == cluster && charter.is_held())
    {
        return Some((
            StatusCode::CONFLICT,
            format!("the charter of {cluster} is held: no run starts until ops release it"),
        ));
    }
    let platform = record
        .platforms
        .iter()
        .find(|(name, _)| name.as_str() == cluster)
        .map(|(_, platform)| platform)?;
    if let Some(changing) = platform
        .components
        .iter()
        .find(|c| c.change.as_ref().is_some_and(|change| change.paused))
    {
        return Some((
            StatusCode::CONFLICT,
            format!(
                "the platform's runs are paused while {} changes: no run starts until the change resumes them",
                changing.name
            ),
        ));
    }
    platform
        .workloads
        .iter()
        .any(|placed| &placed.workload == workload && placed.paused)
        .then(|| {
            (
                StatusCode::CONFLICT,
                format!("{workload} is paused: no run starts until it is resumed"),
            )
        })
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
    (status, published(json!({ "error": e.to_string() }))).into_response()
}

/// Who asked for a run, as a caller that the keeper knows says it: the
/// login, or Slack's id, and where. Nothing for anyone else, whatever the
/// body says.
fn asked_by(caller: Option<Caller>, body: &[u8]) -> Result<Option<String>, String> {
    let Some(caller) = caller else {
        return Ok(None);
    };
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    let asked: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| format!("not a request for a run: {e}"))?;
    let Some(who) = asked["askedBy"].as_str() else {
        return Ok(None);
    };
    let plain = !who.is_empty()
        && who.len() <= 64
        && who
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'[' | b']'));
    if !plain {
        return Err("askedBy names a person by a login or an id".into());
    }
    Ok(Some(format!("{who}, {}", caller.place())))
}

async fn start_run(
    State((runs, callers, shared)): State<(Arc<dyn Runs>, Callers, Shared)>,
    Path((team, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    let workload = match WorkloadRef::parse(&format!("{team}/{name}")) {
        Ok(w) => w,
        Err(why) => return not_a_workload(&why),
    };
    let asked = match asked_by(callers.who(&headers), &body) {
        Ok(asked) => asked,
        Err(why) => return not_a_workload(&why),
    };
    if let Some((status, why)) = held_back(&shared, &workload).await {
        return (status, axum::Json(json!({ "error": why }))).into_response();
    }
    let started = match &asked {
        Some(asked) => runs.start_asked(&workload, asked).await,
        None => runs.start(&workload).await,
    };
    match started {
        Ok(job) => {
            if let Some(asked) = &asked {
                eprintln!("tenir keeper: started {job} of {workload}, asked for by {asked}");
            }
            (StatusCode::ACCEPTED, axum::Json(json!({ "job": job }))).into_response()
        }
        Err(e) => failed(&e),
    }
}

/// Filter the published fields, not serialized JSON or the data used by the tick.
fn published(value: serde_json::Value) -> axum::Json<serde_json::Value> {
    axum::Json(crate::matters::filtered(value))
}

async fn list_runs(
    State((runs, _, _)): State<(Arc<dyn Runs>, Callers, Shared)>,
    Path((team, name)): Path<(String, String)>,
) -> axum::response::Response {
    let workload = match WorkloadRef::parse(&format!("{team}/{name}")) {
        Ok(w) => w,
        Err(why) => return not_a_workload(&why),
    };
    match runs.list(&workload).await {
        Ok(list) => published(json!(list)).into_response(),
        Err(e) => failed(&e),
    }
}

/// `GET /workloads/<team>/<name>`: the workload as the last tick saw it,
/// with its latest proof from the record, and its recent runs when the
/// keeper can list them. `GET /workloads/<team>/<name>/leaving`: the card of
/// its retirement, asked of Prometheus then.
pub fn workload_router(shared: Shared, runs: Option<Arc<dyn Runs>>) -> Router {
    Router::new()
        .route("/workloads/{team}/{name}", get(workload))
        .route("/workloads/{team}/{name}/leaving", get(leaving))
        .with_state((shared, runs))
}

async fn leaving(
    State((shared, _)): State<(Shared, Option<Arc<dyn Runs>>)>,
    Path((team, name)): Path<(String, String)>,
) -> axum::response::Response {
    let workload = match WorkloadRef::parse(&format!("{team}/{name}")) {
        Ok(w) => w,
        Err(why) => return not_a_workload(&why),
    };
    let report = shared.report().await;
    let Some(record) = report.record else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(json!({ "error": "the keeper has not read the record yet" })),
        )
            .into_response();
    };
    let card = crate::model::live::day::card(&shared, &record, &workload).await;
    published(json!(Leaving { card })).into_response()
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
    if let Some(proof) = report
        .record
        .as_deref()
        .and_then(|record| crate::runs::latest_proof(record, &report.cluster, &workload))
    {
        body["proof"] = json!(proof);
    }
    // A model serves callers all the time, and has no run of its own.
    let record = report.record.as_deref();
    let file = record.and_then(|record| record.workloads.get(&workload));
    let is_model = file.is_some_and(|dir| dir.workload.workload_type == WorkloadType::Model);
    if is_model {
        body["model"] = json!(true);
    } else if let Some(runs) = runs {
        match runs.list(&workload).await {
            Ok(list) => body["runs"] = json!(list),
            Err(e) => body["runsError"] = json!(e.to_string()),
        }
    }
    published(body).into_response()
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
    app_with(shared, runs, Callers::default())
}

/// As [`app`], with the callers that the keeper knows by their tokens: the
/// matters for them, and the console's own endpoints.
pub fn app_with(shared: Shared, runs: Option<Arc<dyn Runs>>, callers: Callers) -> Router {
    let mut app = router(shared.clone())
        .merge(workload_router(shared.clone(), runs.clone()))
        .merge(crate::matters::router(shared.clone(), callers.clone()))
        .merge(console_router(
            shared.clone(),
            runs.clone(),
            callers.clone(),
        ));
    if let Some(runs) = runs {
        app = app.merge(runs_router(runs, callers, shared));
    }
    app
}

/// The console's own endpoints, with its token alone, each answer through
/// the secret filter: `GET /runs/<team>/<name>/<run>/log`, the end of one
/// run's log, read from the cluster when it is asked and kept nowhere; and
/// `GET /record`, the files of the record that the console's pages show,
/// as the keeper's last tick read them.
pub fn console_router(shared: Shared, runs: Option<Arc<dyn Runs>>, callers: Callers) -> Router {
    Router::new()
        .route("/runs/{team}/{name}/{run}/log", get(run_log))
        .route("/record", get(record))
        .with_state(Console {
            shared,
            runs,
            callers,
        })
}

#[derive(Clone)]
struct Console {
    shared: Shared,
    runs: Option<Arc<dyn Runs>>,
    callers: Callers,
}

impl Console {
    fn allowed(&self, headers: &HeaderMap) -> bool {
        self.callers.who(headers) == Some(Caller::Console)
    }
}

async fn run_log(
    State(console): State<Console>,
    Path((team, name, run)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> axum::response::Response {
    if !console.allowed(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let workload = match WorkloadRef::parse(&format!("{team}/{name}")) {
        Ok(w) => w,
        Err(why) => return not_a_workload(&why),
    };
    let Some(runs) = &console.runs else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(json!({ "error": "the keeper cannot read runs here" })),
        )
            .into_response();
    };
    match runs.log(&workload, &run).await {
        Ok(Some(log)) => published(json!(log)).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            axum::Json(json!({
                "error": format!("{run} is gone from the cluster, and its log with it: the cluster keeps a workload's last runs for a while")
            })),
        )
            .into_response(),
        Err(e) => failed(&e),
    }
}

/// Whether the console's pages read a file of the record: the charter, the
/// decisions, the workloads, the changelog and the platforms' files, and
/// none of the generated trees.
fn shown(path: &str) -> bool {
    let mut parts = path.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some("charter" | "decisions"), Some(_), None, None)
            | (Some("workloads" | "changelog"), Some(_), Some(_), _)
            | (Some("platform"), Some(_), Some("platform.yaml"), None)
    )
}

async fn record(State(console): State<Console>, headers: HeaderMap) -> axum::response::Response {
    if !console.allowed(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(record) = console.shared.report().await.record else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(json!({ "error": "the keeper has not read the record yet" })),
        )
            .into_response();
    };
    let files: serde_json::Map<String, serde_json::Value> = record
        .files
        .iter()
        .filter(|(path, _)| shown(path))
        .filter_map(|(path, bytes)| {
            let text = std::str::from_utf8(bytes).ok()?;
            Some((
                path.clone(),
                serde_json::Value::String(tenir_secrets::filter(text).text),
            ))
        })
        .collect();
    axum::Json(json!({ "files": files })).into_response()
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
    published(json!(shared.report().await))
}

async fn workloads(State(shared): State<Shared>) -> impl IntoResponse {
    published(json!(shared.report().await.workloads))
}

async fn platform(State(shared): State<Shared>) -> impl IntoResponse {
    let report = shared.report().await;
    axum::Json(
        json!({ "cluster": report.cluster, "components": report.components, "blocked": report.blocked }),
    )
}

async fn decisions(State(shared): State<Shared>) -> impl IntoResponse {
    published(json!(shared.report().await.decisions))
}

async fn changelog(State(shared): State<Shared>) -> impl IntoResponse {
    published(json!(shared.report().await.changelog))
}

async fn changes(State(shared): State<Shared>) -> impl IntoResponse {
    published(json!(shared.report().await.changes))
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
        Status::Proving { .. } => "proving",
        Status::Applying { .. } => "applying",
        Status::Checking { .. } => "checking",
        Status::AwaitingDrivers { .. } => "awaiting_drivers",
        Status::AwaitingIssuer { .. } => "awaiting_issuer",
        Status::Declined { .. } => "declined",
        Status::HeldBack { .. } => "held_back",
        Status::Refused { .. } => "refused",
        Status::Unnamed { .. } => "unnamed",
        Status::AwaitingSignIn { .. } => "awaiting_sign_in",
        Status::AwaitingImages { .. } => "awaiting_images",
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
