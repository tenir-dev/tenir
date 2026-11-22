// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What someone asked for in Slack, as the keeper carries it out: a change
//! that Tenir prepares in its own name, as a pull request that the gate
//! judges and a person the charter names approves. A correction asked for
//! in the same way updates the same pull request.
//!
//! Tenir prepares in its own name only what changes a workload that exists:
//! a new version, or a retirement. A declaration is its team's to make,
//! and an approval, an answer or a change to the charter is a person's
//! own. The endpoints take only the Slack process's token.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tenir_chat::Request;
use tenir_githost::{ChangeRef, Gate, GitHost, NewChange, State as Landed};
use tenir_record::values::WorkloadRef;

use crate::look::digest;
use crate::state::Shared;

/// Where the keeper takes what Slack asked for.
pub struct Desk<H> {
    pub host: H,
    pub shared: Shared,
    /// The record repository's web address, for the links.
    pub record_url: Option<String>,
    /// A digest of the Slack process's token. Without one, every request
    /// is refused.
    pub token: Option<[u8; 32]>,
}

/// A change asked for in Slack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prepare {
    pub request: Request,
    /// Who asked, by Slack's id.
    pub asked_by: String,
    /// Where, by Slack's id.
    pub channel: String,
}

/// The pull request that stands for a prepared change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prepared {
    pub number: u64,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// It was there already, and the correction updated it.
    #[serde(default)]
    pub updated: bool,
}

/// Where a pull request stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    pub number: u64,
    pub title: String,
    /// `open`, `merged` or `closed`.
    pub state: String,
    /// `passed`, `pending`, or what the gate said.
    pub gate: String,
}

/// The endpoints, under `/slack`.
pub fn router<H>(desk: Arc<Desk<H>>) -> Router
where
    H: GitHost + Send + Sync + 'static,
{
    Router::new()
        .route("/slack/prepare", post(prepare::<H>))
        .route("/slack/change/{number}", get(standing::<H>))
        .with_state(desk)
}

fn allowed<H>(desk: &Desk<H>, headers: &HeaderMap) -> bool {
    let given = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    matches!((desk.token, given), (Some(token), Some(given)) if token == digest(given))
}

fn refused(status: StatusCode, why: impl Into<String>) -> Response {
    (status, axum::Json(json!({ "error": why.into() }))).into_response()
}

/// The change for a request, on a branch that stays the same for the same
/// workload and kind, so that a correction lands on the same pull request.
pub fn change_for(
    record: &tenir_record::Snapshot,
    asked: &Prepare,
) -> Result<NewChange, (StatusCode, String)> {
    let parse =
        |w: &str| WorkloadRef::parse(w).map_err(|why| (StatusCode::UNPROCESSABLE_ENTITY, why));
    let who = format!(
        "Asked for in Slack by the user {} in the channel {}",
        asked.asked_by, asked.channel
    );
    let built = match &asked.request {
        Request::NewVersion { workload, image } => {
            let w = parse(workload)?;
            tenir_api::actions::version(
                record,
                &w,
                image,
                format!("slack/version/{}/{}", w.team, w.name),
                &format!("{who}: move {w} to `{image}`"),
            )
        }
        Request::Retire { workload } => {
            let w = parse(workload)?;
            tenir_api::actions::retirement(
                record,
                &w,
                format!("slack/retire/{}/{}", w.team, w.name),
                &format!("{who}: retire {w}"),
            )
        }
        Request::Declare { .. } => {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "a declaration is its team's to make: a member of the team runs `tenir declare`, or acts from Slack in their own name where the charter allows it".into(),
            ));
        }
        Request::Run { .. } => {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "a run is started, not prepared".into(),
            ));
        }
        _ => {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "that needs a person's own approval, on GitHub or from Slack in their own name where the charter allows it".into(),
            ));
        }
    };
    let mut change = built.map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;
    change.body.push_str(
        "\n\nTenir opened this for someone in Slack. The gate judges it, and a person the charter names approves it.",
    );
    Ok(change)
}

async fn prepare<H>(
    State(desk): State<Arc<Desk<H>>>,
    headers: HeaderMap,
    axum::Json(asked): axum::Json<Prepare>,
) -> Response
where
    H: GitHost + Send + Sync + 'static,
{
    if !allowed(&desk, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(record) = desk.shared.report().await.record else {
        return refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "the keeper has not read the record yet",
        );
    };
    let change = match change_for(&record, &asked) {
        Ok(change) => change,
        Err((status, why)) => return refused(status, why),
    };
    let link = |number: u64| {
        desk.record_url
            .as_ref()
            .map(|url| format!("{}/pull/{number}", url.trim_end_matches('/')))
    };
    match desk.host.find_change(&change.branch).await {
        Ok(Some(open)) if open.state == Landed::Open => {
            let title = open.title.clone();
            match desk.host.push_to_change(&open.change, change.files).await {
                Ok(()) => axum::Json(Prepared {
                    number: open.change.number,
                    title,
                    url: link(open.change.number),
                    updated: true,
                })
                .into_response(),
                Err(e) => refused(StatusCode::BAD_GATEWAY, e.to_string()),
            }
        }
        Ok(_) => {
            let title = change.title.clone();
            match desk.host.open_change(change).await {
                Ok(opened) => axum::Json(Prepared {
                    number: opened.number,
                    title,
                    url: link(opened.number),
                    updated: false,
                })
                .into_response(),
                Err(e) => refused(StatusCode::BAD_GATEWAY, e.to_string()),
            }
        }
        Err(e) => refused(StatusCode::BAD_GATEWAY, e.to_string()),
    }
}

async fn standing<H>(
    State(desk): State<Arc<Desk<H>>>,
    headers: HeaderMap,
    Path(number): Path<u64>,
) -> Response
where
    H: GitHost + Send + Sync + 'static,
{
    if !allowed(&desk, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let change = ChangeRef {
        number,
        branch: String::new(),
    };
    match desk.host.change(&change).await {
        Ok(status) => axum::Json(Standing {
            number,
            title: status.title,
            state: match status.state {
                Landed::Open => "open",
                Landed::Merged => "merged",
                Landed::Closed => "closed",
            }
            .into(),
            gate: match status.gate {
                Gate::Passed => "passed".into(),
                Gate::Pending => "pending".into(),
                Gate::Failed { summary } => tenir_secrets::filter(&summary).text,
            },
        })
        .into_response(),
        Err(e) => refused(StatusCode::NOT_FOUND, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use tenir_githost::local::LocalHost;
    use tenir_githost::repo::Identity;
    use tenir_record::Snapshot;
    use tower::ServiceExt;

    const TOKEN: &str = "slack-to-keeper";

    fn tree() -> std::collections::BTreeMap<String, Option<Vec<u8>>> {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/built");
        let mut files = std::collections::BTreeMap::new();
        for entry in walk(&root) {
            let rel = entry
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            files.insert(rel, Some(std::fs::read(&entry).unwrap()));
        }
        files
    }

    fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                out.extend(walk(&path));
            } else {
                out.push(path);
            }
        }
        out
    }

    async fn desk(dir: &std::path::Path) -> Arc<Desk<LocalHost>> {
        let host = LocalHost::create(
            dir,
            &tree(),
            "tenir[bot]",
            Identity {
                name: "tenir[bot]".into(),
                email: "tenir@example.test".into(),
            },
            Box::new(|_| Gate::Failed {
                summary: "waits for approval from growth (alice)".into(),
            }),
        )
        .unwrap();
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/built");
        let (record, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty());
        let shared = Shared::new("lab");
        shared.record_snapshot(Arc::new(record)).await;
        Arc::new(Desk {
            host,
            shared,
            record_url: Some("https://github.com/example/record".into()),
            token: Some(digest(TOKEN)),
        })
    }

    async fn post(
        desk: Arc<Desk<LocalHost>>,
        body: serde_json::Value,
        token: Option<&str>,
    ) -> (StatusCode, serde_json::Value) {
        let mut request =
            HttpRequest::post("/slack/prepare").header("content-type", "application/json");
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let response = router(desk)
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        )
    }

    fn asked(request: serde_json::Value) -> serde_json::Value {
        json!({ "request": request, "askedBy": "U07", "channel": "C01" })
    }

    #[tokio::test]
    async fn a_new_version_is_opened_as_tenir_s_pull_request_and_a_correction_updates_it() {
        let dir = tempfile::TempDir::new().unwrap();
        let desk = desk(dir.path()).await;
        let image = format!("ghcr.io/acme/release-notes-agent@sha256:{}", "a".repeat(64));
        let (status, first) = post(
            desk.clone(),
            asked(json!({ "kind": "new-version", "workload": "growth/release-notes", "image": image })),
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{first}");
        assert_eq!(first["title"], "A new version of growth/release-notes");
        assert_eq!(first["updated"], false);
        let number = first["number"].as_u64().unwrap();
        assert_eq!(
            first["url"],
            format!("https://github.com/example/record/pull/{number}")
        );
        let opened = desk
            .host
            .change(&ChangeRef {
                number,
                branch: String::new(),
            })
            .await
            .unwrap();
        assert_eq!(opened.author, "tenir[bot]");

        let corrected = format!("ghcr.io/acme/release-notes-agent@sha256:{}", "b".repeat(64));
        let (status, second) = post(
            desk.clone(),
            asked(json!({ "kind": "new-version", "workload": "growth/release-notes", "image": corrected })),
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{second}");
        assert_eq!(second["number"], number);
        assert_eq!(second["updated"], true);
    }

    #[tokio::test]
    async fn what_is_not_tenir_s_to_prepare_opens_nothing() {
        let dir = tempfile::TempDir::new().unwrap();
        let desk = desk(dir.path()).await;
        for request in [
            json!({ "kind": "declare", "image": "ghcr.io/acme/x:1", "team": "growth", "name": "x" }),
            json!({ "kind": "hold" }),
            json!({ "kind": "decide", "decision": "d", "option": "o" }),
            json!({ "kind": "approve", "change": 3 }),
        ] {
            let (status, body) = post(desk.clone(), asked(request.clone()), Some(TOKEN)).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{request} {body}");
        }
        assert!(desk.host.all_open_changes().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn only_the_slack_process_s_token_is_taken() {
        let dir = tempfile::TempDir::new().unwrap();
        let desk = desk(dir.path()).await;
        let request = asked(json!({ "kind": "retire", "workload": "growth/triage" }));
        for token in [None, Some("wrong")] {
            assert_eq!(
                post(desk.clone(), request.clone(), token).await.0,
                StatusCode::UNAUTHORIZED
            );
        }
        let (status, body) = post(desk.clone(), request, Some(TOKEN)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let response = router(desk.clone())
            .oneshot(
                HttpRequest::get(format!("/slack/change/{}", body["number"]))
                    .header("authorization", format!("Bearer {TOKEN}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let standing: Standing = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(standing.state, "open");
        assert_eq!(standing.gate, "waits for approval from growth (alice)");
    }
}
