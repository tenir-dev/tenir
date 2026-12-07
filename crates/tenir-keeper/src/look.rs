// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The agent's questions: what the keeper sees, asked one at a time. The
//! agent answers people in Slack with a model, and this is all it can see:
//! the keeper's state, the cluster's objects and events, a workload's runs
//! with the end of their logs, and the record's files.
//!
//! Each answer is read with the keeper's own rights, which read no Secret,
//! and passes the secret filter before it leaves. Each is bounded in size.
//! Nothing here writes. The endpoints listen on the engine's port and take
//! only the agent's token.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tenir_record::values::WorkloadRef;
use tenir_record::{RecordPath, Snapshot};

use crate::runs::Runs;
use crate::state::Shared;

/// The most bytes one answer carries.
pub const LIMIT: usize = 48 * 1024;

/// The most objects or events one answer lists.
const ITEMS: usize = 100;

/// What the agent's questions are answered from.
#[derive(Clone)]
pub struct Look {
    pub shared: Shared,
    /// The keeper's read-only client of the cluster.
    pub client: Option<kube::Client>,
    pub runs: Option<Arc<dyn Runs>>,
    /// A digest of the agent's token. Without one, every question is
    /// refused.
    pub token: Option<[u8; 32]>,
}

/// A digest of a token, as [`Look::token`] keeps it.
pub fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// The agent's endpoints, under `/engine/look`.
pub fn router(look: Look) -> Router {
    Router::new()
        .route("/engine/look/state", get(state))
        .route("/engine/look/objects", get(objects))
        .route("/engine/look/events", get(events))
        .route("/engine/look/runs", get(runs))
        .route("/engine/look/record", get(record))
        .with_state(look)
}

fn allowed(look: &Look, headers: &HeaderMap) -> bool {
    let given = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    match (look.token, given) {
        (Some(token), Some(given)) => token == digest(given),
        _ => false,
    }
}

/// An answer, through the secret filter and cut to [`LIMIT`].
fn answer(value: &Value) -> Response {
    let value = crate::matters::filtered(value.clone());
    let mut body = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "null".into());
    if body.len() > LIMIT {
        let mut end = LIMIT;
        while !body.is_char_boundary(end) {
            end -= 1;
        }
        body.truncate(end);
        body.push_str("\n… cut here: the answer was longer than the agent may read at once.\n");
    }
    (
        StatusCode::OK,
        [("content-type", "text/plain; charset=utf-8")],
        body,
    )
        .into_response()
}

fn refused(status: StatusCode, why: &str) -> Response {
    (
        status,
        axum::Json(json!({ "error": tenir_secrets::filter(why).text })),
    )
        .into_response()
}

/// `GET /engine/look/state`: the keeper's own report, as the people's
/// endpoints serve it.
async fn state(State(look): State<Look>, headers: HeaderMap) -> Response {
    if !allowed(&look, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let report = look.shared.report().await;
    answer(&serde_json::to_value(&report).unwrap_or(Value::Null))
}

#[derive(Debug, Deserialize)]
struct Objects {
    /// A kind such as `Pod`, or its plural such as `pods`.
    kind: String,
    namespace: Option<String>,
    name: Option<String>,
}

/// `GET /engine/look/objects?kind=…&namespace=…&name=…`: one object, or the
/// objects of a kind, in a namespace or in the whole cluster.
async fn objects(
    State(look): State<Look>,
    headers: HeaderMap,
    Query(asked): Query<Objects>,
) -> Response {
    if !allowed(&look, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let kind = asked.kind.trim().to_ascii_lowercase();
    if matches!(kind.as_str(), "secret" | "secrets") {
        return refused(
            StatusCode::FORBIDDEN,
            "Secrets are not shown: the keeper does not read them",
        );
    }
    let Some(client) = look.client.clone() else {
        return refused(StatusCode::SERVICE_UNAVAILABLE, "the keeper has no cluster");
    };
    let discovery = match kube::Discovery::new(client.clone()).run().await {
        Ok(discovery) => discovery,
        Err(e) => return refused(StatusCode::BAD_GATEWAY, &e.to_string()),
    };
    let found = discovery
        .groups()
        .flat_map(kube::discovery::ApiGroup::recommended_resources)
        .find(|(resource, _)| {
            resource.kind.eq_ignore_ascii_case(&kind) || resource.plural.eq_ignore_ascii_case(&kind)
        });
    let Some((resource, capabilities)) = found else {
        return refused(
            StatusCode::NOT_FOUND,
            &format!("{} is not a kind this cluster serves", asked.kind),
        );
    };
    let namespaced = capabilities.scope == kube::discovery::Scope::Namespaced;
    let api: kube::Api<kube::api::DynamicObject> = match (&asked.namespace, namespaced) {
        (Some(namespace), true) => kube::Api::namespaced_with(client, namespace, &resource),
        _ => kube::Api::all_with(client, &resource),
    };
    let shown = |object: kube::api::DynamicObject| -> Value {
        let mut value = serde_json::to_value(object).unwrap_or(Value::Null);
        if let Some(metadata) = value.get_mut("metadata").and_then(Value::as_object_mut) {
            metadata.remove("managedFields");
        }
        value
    };
    match &asked.name {
        Some(name) => match api.get_opt(name).await {
            Ok(Some(object)) => answer(&shown(object)),
            Ok(None) => refused(
                StatusCode::NOT_FOUND,
                &format!("no {} named {name}", resource.kind),
            ),
            Err(e) => refused(StatusCode::BAD_GATEWAY, &e.to_string()),
        },
        None => match api
            .list(&kube::api::ListParams::default().limit(ITEMS as u32))
            .await
        {
            Ok(list) => {
                let more = list
                    .metadata
                    .continue_
                    .as_deref()
                    .is_some_and(|c| !c.is_empty());
                let items: Vec<Value> = list.items.into_iter().map(shown).collect();
                answer(&json!({ "kind": resource.kind, "items": items, "more": more }))
            }
            Err(e) => refused(StatusCode::BAD_GATEWAY, &e.to_string()),
        },
    }
}

#[derive(Debug, Deserialize)]
struct Events {
    namespace: String,
    /// The name of the object the events are about.
    object: Option<String>,
}

/// `GET /engine/look/events?namespace=…&object=…`: the latest events of a
/// namespace, or of one object in it, the latest last.
async fn events(
    State(look): State<Look>,
    headers: HeaderMap,
    Query(asked): Query<Events>,
) -> Response {
    if !allowed(&look, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(client) = look.client.clone() else {
        return refused(StatusCode::SERVICE_UNAVAILABLE, "the keeper has no cluster");
    };
    let api: kube::Api<k8s_openapi::api::core::v1::Event> =
        kube::Api::namespaced(client, &asked.namespace);
    let mut params = kube::api::ListParams::default();
    if let Some(object) = &asked.object {
        params = params.fields(&format!("involvedObject.name={object}"));
    }
    match api.list(&params).await {
        Ok(list) => {
            let mut events: Vec<Value> = list
                .items
                .into_iter()
                .map(|e| {
                    let at = e
                        .last_timestamp
                        .as_ref()
                        .map(|t| t.0.to_string())
                        .or_else(|| e.event_time.as_ref().map(|t| t.0.to_string()))
                        .unwrap_or_default();
                    json!({
                        "at": at,
                        "type": e.type_,
                        "reason": e.reason,
                        "object": format!("{}/{}",
                            e.involved_object.kind.unwrap_or_default(),
                            e.involved_object.name.unwrap_or_default()),
                        "message": e.message,
                        "count": e.count,
                    })
                })
                .collect();
            events.sort_by(|a, b| a["at"].as_str().cmp(&b["at"].as_str()));
            let skip = events.len().saturating_sub(ITEMS);
            answer(&Value::Array(events.split_off(skip)))
        }
        Err(e) => refused(StatusCode::BAD_GATEWAY, &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct RunsOf {
    workload: String,
}

/// `GET /engine/look/runs?workload=<team>/<name>`: a workload's recent
/// runs, with what each ran into and the end of its log.
async fn runs(
    State(look): State<Look>,
    headers: HeaderMap,
    Query(asked): Query<RunsOf>,
) -> Response {
    if !allowed(&look, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let workload = match WorkloadRef::parse(&asked.workload) {
        Ok(w) => w,
        Err(why) => return refused(StatusCode::BAD_REQUEST, &why),
    };
    let Some(runs) = &look.runs else {
        return refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "the keeper cannot read runs here",
        );
    };
    match runs.list(&workload).await {
        Ok(list) => answer(&serde_json::to_value(list).unwrap_or(Value::Null)),
        Err(e) => refused(StatusCode::NOT_FOUND, &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct RecordFile {
    /// A path in the record, such as `charter/lab.yaml`.
    path: Option<String>,
}

/// `GET /engine/look/record?path=…`: a file of the record, as the last tick
/// read it. Without a path, the list of the files there are.
async fn record(
    State(look): State<Look>,
    headers: HeaderMap,
    Query(asked): Query<RecordFile>,
) -> Response {
    if !allowed(&look, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(record) = look.shared.report().await.record else {
        return refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "the keeper has not read the record yet",
        );
    };
    let Some(path) = asked.path else {
        return answer(&json!(files(&record)));
    };
    match file(&record, &path) {
        Some(text) => answer(&Value::String(text)),
        None => refused(
            StatusCode::NOT_FOUND,
            &format!("the record has no file {path}"),
        ),
    }
}

/// The record's files, by path.
fn files(record: &Snapshot) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    paths.extend(
        record
            .charters
            .keys()
            .map(|c| RecordPath::Charter { cluster: c.clone() }.to_string()),
    );
    paths.extend(
        record
            .platforms
            .keys()
            .map(|c| RecordPath::Platform { cluster: c.clone() }.to_string()),
    );
    for (w, dir) in &record.workloads {
        paths.push(
            RecordPath::Workload {
                team: w.team.clone(),
                name: w.name.clone(),
            }
            .to_string(),
        );
        for scenario in dir.scenarios.keys() {
            paths.push(
                RecordPath::Scenario {
                    team: w.team.clone(),
                    workload: w.name.clone(),
                    scenario: scenario.clone(),
                }
                .to_string(),
            );
        }
    }
    paths.extend(
        record
            .decisions
            .keys()
            .map(|id| RecordPath::Decision { id: id.clone() }.to_string()),
    );
    paths.extend(record.changelog.keys().map(|(cluster, entry)| {
        RecordPath::ChangelogEntry {
            cluster: cluster.clone(),
            entry: entry.clone(),
        }
        .to_string()
    }));
    paths
}

/// One file of the record, written out again as YAML.
fn file(record: &Snapshot, path: &str) -> Option<String> {
    let yaml = |v: &dyn erased::Out| v.yaml();
    let found: Option<String> = match RecordPath::parse(path).ok()? {
        RecordPath::Charter { cluster } => record.charters.get(&cluster).map(|v| yaml(v)),
        RecordPath::Platform { cluster } => record.platforms.get(&cluster).map(|v| yaml(v)),
        RecordPath::Workload { team, name } => record
            .workloads
            .get(&WorkloadRef { team, name })
            .map(|d| yaml(&d.workload)),
        RecordPath::Scenario {
            team,
            workload,
            scenario,
        } => record
            .workloads
            .get(&WorkloadRef {
                team,
                name: workload,
            })
            .and_then(|d| d.scenarios.get(&scenario))
            .map(|v| yaml(v)),
        RecordPath::Decision { id } => record.decisions.get(&id).map(|v| yaml(v)),
        RecordPath::ChangelogEntry { cluster, entry } => {
            record.changelog.get(&(cluster, entry)).map(|v| yaml(v))
        }
        _ => None,
    };
    found
}

/// Writing a record type out, whatever its type.
mod erased {
    pub trait Out {
        fn yaml(&self) -> String;
    }

    impl<T: serde::Serialize> Out for T {
        fn yaml(&self) -> String {
            serde_saphyr::to_string(self).unwrap_or_default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    const TOKEN: &str = "agent-token-for-tests";

    fn lab() -> Snapshot {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/built");
        let (record, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        record
    }

    async fn look(token: Option<&str>) -> Look {
        let shared = Shared::new("lab");
        shared.record_snapshot(Arc::new(lab())).await;
        Look {
            shared,
            client: None,
            runs: None,
            token: token.map(digest),
        }
    }

    async fn ask(look: Look, path: &str, token: Option<&str>) -> (StatusCode, String) {
        let mut request = Request::get(path);
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let response = router(look)
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn only_the_agent_s_token_is_answered() {
        for path in [
            "/engine/look/state",
            "/engine/look/record",
            "/engine/look/events?namespace=x",
        ] {
            assert_eq!(
                ask(look(Some(TOKEN)).await, path, None).await.0,
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(
                ask(look(Some(TOKEN)).await, path, Some("wrong")).await.0,
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(
                ask(look(None).await, path, Some(TOKEN)).await.0,
                StatusCode::UNAUTHORIZED
            );
        }
        assert_eq!(
            ask(look(Some(TOKEN)).await, "/engine/look/state", Some(TOKEN))
                .await
                .0,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn a_secret_is_refused_by_its_kind() {
        for kind in ["Secret", "secrets", "SECRET"] {
            let (status, body) = ask(
                look(Some(TOKEN)).await,
                &format!("/engine/look/objects?kind={kind}"),
                Some(TOKEN),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{kind}");
            assert!(body.contains("Secrets are not shown"), "{body}");
        }
    }

    #[tokio::test]
    async fn the_record_lists_its_files_and_gives_each() {
        let (status, body) = ask(look(Some(TOKEN)).await, "/engine/look/record", Some(TOKEN)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("charter/lab.yaml"), "{body}");
        let (status, body) = ask(
            look(Some(TOKEN)).await,
            "/engine/look/record?path=charter/lab.yaml",
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("kind: Charter"), "{body}");
        let (status, _) = ask(
            look(Some(TOKEN)).await,
            "/engine/look/record?path=charter/none.yaml",
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[test]
    fn an_answer_passes_the_secret_filter_and_is_cut_to_its_limit() {
        // A made-up token, written backwards so that no scanner takes the
        // source for a leak.
        let planted: String = "4eU2aY0gP5fJ7dH3cK9bV1xT6sN2wL4qZm8R_phg"
            .chars()
            .rev()
            .collect();
        let response = answer(&json!({ "log": format!("export GITHUB_TOKEN={planted}") }));
        let body = futures_body(response);
        assert!(!body.contains(&planted), "{body}");
        let long = answer(&json!("x".repeat(LIMIT * 2)));
        let body = futures_body(long);
        assert!(body.len() < LIMIT + 200);
        assert!(body.ends_with("the answer was longer than the agent may read at once.\n"));
    }

    fn futures_body(response: Response) -> String {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let bytes = runtime
            .block_on(axum::body::to_bytes(response.into_body(), 1 << 22))
            .unwrap();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}
