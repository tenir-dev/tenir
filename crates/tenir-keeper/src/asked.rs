// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What someone asked for in Slack or in the console, as the keeper carries
//! it out: a change that Tenir prepares in its own name, as a pull request
//! that the gate judges and a person the charter names approves. A
//! correction asked for in the same way updates the same pull request,
//! wherever it was asked.
//!
//! Tenir prepares in its own name only what changes a workload that exists:
//! a new version, or a retirement. A declaration is its team's to make,
//! and an approval, an answer or a change to the charter is a person's
//! own. The endpoints take the Slack process's token and the console's,
//! and the pull request says which one asked, and for whom.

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

use crate::callers::{Caller, Callers};
use crate::state::Shared;

/// Where the keeper takes what people asked for.
pub struct Desk<H> {
    pub host: H,
    pub shared: Shared,
    /// The record repository's web address, for the links.
    pub record_url: Option<String>,
    /// The Slack process's and the console's tokens. A request with
    /// neither is refused.
    pub callers: Callers,
}

/// A change someone asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prepare {
    pub request: Request,
    /// Who asked: by Slack's id from Slack, by their login at the Git host
    /// from the console.
    pub asked_by: String,
    /// Where, by Slack's id, when it was asked in Slack.
    #[serde(default, skip_serializing_if = "String::is_empty")]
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
    /// What goes with it, for the retirement of a model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub card: Vec<String>,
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
    /// While no verdict is coming: how the gate's run stands, and what
    /// follows, as the keeper's last tick saw it. It has no full stop.
    #[serde(default, rename = "gateRun", skip_serializing_if = "Option::is_none")]
    pub gate_run: Option<String>,
}

/// The endpoints: `POST /prepare` and `GET /change/<number>`.
pub fn router<H>(desk: Arc<Desk<H>>) -> Router
where
    H: GitHost + Send + Sync + 'static,
{
    Router::new()
        .route("/prepare", post(prepare::<H>))
        .route("/change/{number}", get(standing::<H>))
        // The names the Slack process of 0.5.0 calls, for an upgrade from
        // it: the new keeper starts before the Slack process moves too.
        .route("/slack/prepare", post(prepare::<H>))
        .route("/slack/change/{number}", get(standing::<H>))
        .with_state(desk)
}

fn refused(status: StatusCode, why: impl Into<String>) -> Response {
    (status, axum::Json(json!({ "error": why.into() }))).into_response()
}

/// Who asked, in the words of the pull request.
fn who(asked: &Prepare, caller: Caller) -> String {
    match caller {
        Caller::Slack => format!(
            "Asked for in Slack by the user {} in the channel {}",
            asked.asked_by, asked.channel
        ),
        Caller::Console => format!("Asked for in the console by {}", asked.asked_by),
    }
}

/// The change for a request, on a branch that stays the same for the same
/// workload and kind, wherever it was asked for, so that a correction lands
/// on the same pull request.
pub fn change_for(
    record: &tenir_record::Snapshot,
    asked: &Prepare,
    caller: Caller,
) -> Result<NewChange, (StatusCode, String)> {
    let parse =
        |w: &str| WorkloadRef::parse(w).map_err(|why| (StatusCode::UNPROCESSABLE_ENTITY, why));
    let who = who(asked, caller);
    let built = match &asked.request {
        Request::NewVersion { workload, image } => {
            let w = parse(workload)?;
            tenir_api::actions::version(
                record,
                &w,
                image,
                format!("asked/version/{}/{}", w.team, w.name),
                &format!("{who}: move {w} to `{image}`"),
            )
        }
        Request::Retire { workload } => {
            let w = parse(workload)?;
            tenir_api::actions::retirement(
                record,
                &w,
                format!("asked/retire/{}/{}", w.team, w.name),
                &format!("{who}: retire {w}"),
            )
        }
        Request::Declare { .. } => {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "a declaration is its team's to make: a member of the team runs `tenir declare`, or acts {} in their own name where the charter allows it",
                    caller.from_here()
                ),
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
                format!(
                    "that needs a person's own approval, on GitHub or {} in their own name where the charter allows it",
                    caller.from_here()
                ),
            ));
        }
    };
    let mut change = built.map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;
    change.body.push_str(&format!(
        "\n\nTenir opened this for someone {}. The gate judges it, and a person the charter names approves it.",
        caller.place()
    ));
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
    let Some(caller) = desk.callers.who(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if caller == Caller::Console && tenir_record::values::Login::parse(&asked.asked_by).is_err() {
        return refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the console names who asked by their login at the Git host",
        );
    }
    let Some(record) = desk.shared.report().await.record else {
        return refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "the keeper has not read the record yet",
        );
    };
    let change = match change_for(&record, &asked, caller) {
        Ok(change) => change,
        Err((status, why)) => return refused(status, why),
    };
    let card = match &asked.request {
        Request::Retire { workload } => match WorkloadRef::parse(workload) {
            Ok(w) => crate::model::live::day::card(&desk.shared, &record, &w).await,
            Err(_) => Vec::new(),
        },
        _ => Vec::new(),
    };
    let change = tenir_api::leaving::on(change, &card);
    let link = |number: u64| {
        desk.record_url
            .as_ref()
            .map(|url| format!("{}/pull/{number}", url.trim_end_matches('/')))
    };
    let prepared = match desk.host.find_change(&change.branch).await {
        // Tenir pushes only onto a pull request of its own: a change it
        // pushed to would be judged as Tenir's, with whatever its opener put
        // in it.
        Ok(Some(open))
            if open.state == Landed::Open
                && !record.charters.values().any(|c| c.is_bot(&open.author)) =>
        {
            return refused(
                StatusCode::CONFLICT,
                format!(
                    "pull request #{} from {} was opened by {}, and Tenir pushes only onto its own pull requests: close it, and ask again",
                    open.change.number, open.change.branch, open.author
                ),
            );
        }
        Ok(Some(open)) if open.state == Landed::Open => {
            let title = open.title.clone();
            match desk.host.push_to_change(&open.change, change.files).await {
                Ok(()) => Prepared {
                    number: open.change.number,
                    title,
                    url: link(open.change.number),
                    updated: true,
                    card,
                },
                Err(e) => return refused(StatusCode::BAD_GATEWAY, e.to_string()),
            }
        }
        Ok(_) => {
            let title = change.title.clone();
            match desk.host.open_change(change).await {
                Ok(opened) => Prepared {
                    number: opened.number,
                    title,
                    url: link(opened.number),
                    updated: false,
                    card,
                },
                Err(e) => return refused(StatusCode::BAD_GATEWAY, e.to_string()),
            }
        }
        Err(e) => return refused(StatusCode::BAD_GATEWAY, e.to_string()),
    };
    eprintln!(
        "tenir keeper: {} #{} {}, asked for {} by {}",
        if prepared.updated {
            "updated"
        } else {
            "opened"
        },
        prepared.number,
        prepared.title,
        caller.place(),
        asked.asked_by
    );
    axum::Json(prepared).into_response()
}

async fn standing<H>(
    State(desk): State<Arc<Desk<H>>>,
    headers: HeaderMap,
    Path(number): Path<u64>,
) -> Response
where
    H: GitHost + Send + Sync + 'static,
{
    if desk.callers.who(&headers).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let change = ChangeRef {
        number,
        branch: String::new(),
    };
    // The keeper's tick reads the gate's runs, so this asks GitHub for none.
    let gate_run = desk
        .shared
        .0
        .read()
        .await
        .changes
        .iter()
        .find(|c| c.number == number)
        .and_then(|c| c.gate_run.clone());
    match desk.host.change(&change).await {
        Ok(status) => axum::Json(Standing {
            number,
            gate_run: gate_run
                .filter(|_| status.state == Landed::Open && crate::gate_watch::waits(&status)),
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
    const CONSOLE: &str = "console-to-keeper";

    fn root(tree: &str) -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees")
            .join(tree)
    }

    fn tree(name: &str) -> std::collections::BTreeMap<String, Option<Vec<u8>>> {
        let root = root(name);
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
        desk_on(dir, "built").await
    }

    async fn desk_on(dir: &std::path::Path, name: &str) -> Arc<Desk<LocalHost>> {
        let host = LocalHost::create(
            dir,
            &tree(name),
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
        let (record, errors) = Snapshot::from_dir(&root(name)).unwrap();
        assert!(errors.is_empty());
        let shared = Shared::new("lab");
        shared.record_snapshot(Arc::new(record)).await;
        Arc::new(Desk {
            host,
            shared,
            record_url: Some("https://github.com/example/record".into()),
            callers: Callers::new(Some(TOKEN), Some(CONSOLE)),
        })
    }

    async fn post(
        desk: Arc<Desk<LocalHost>>,
        body: serde_json::Value,
        token: Option<&str>,
    ) -> (StatusCode, serde_json::Value) {
        let mut request = HttpRequest::post("/prepare").header("content-type", "application/json");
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

    /// The retirement of a model says what goes with it, to whoever asked and
    /// to whoever approves it. A task's has no such card.
    #[tokio::test]
    async fn a_model_s_retirement_says_what_goes() {
        for (tree, workload, says) in [
            ("models-serving", "growth/answers", true),
            ("built", "growth/release-notes", false),
        ] {
            let dir = tempfile::TempDir::new().unwrap();
            let desk = desk_on(dir.path(), tree).await;
            let request = asked(json!({ "kind": "retire", "workload": workload }));
            let (status, opened) = post(desk, request, Some(TOKEN)).await;
            assert_eq!(status, StatusCode::OK, "{opened}");
            assert_eq!(opened.get("card").is_some(), says, "{opened}");
            let pull = std::fs::read(dir.path().join("pulls/1.json")).unwrap();
            let pull: serde_json::Value = serde_json::from_slice(&pull).unwrap();
            let body = pull["body"].as_str().unwrap();
            assert_eq!(body.contains("- Who still calls it: "), says, "{body}");
        }
    }

    /// A pull request that someone else opened from the branch Tenir would
    /// use stays theirs: Tenir does not push onto it.
    #[tokio::test]
    async fn tenir_pushes_onto_no_one_else_s_pull_request() {
        let dir = tempfile::tempdir().unwrap();
        let desk = desk(dir.path()).await;
        let theirs = desk
            .host
            .open_change_as(
                NewChange {
                    branch: "asked/version/growth/release-notes".into(),
                    title: "Mine".into(),
                    body: String::new(),
                    files: [("README.md".to_owned(), Some(b"mine\n".to_vec()))].into(),
                },
                "mallory",
            )
            .unwrap();
        let image = format!("ghcr.io/acme/release-notes-agent@sha256:{}", "a".repeat(64));
        let (status, body) = post(
            desk.clone(),
            asked(json!({ "kind": "new-version", "workload": "growth/release-notes", "image": image })),
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(
            desk.host.change(&theirs).await.unwrap().paths,
            ["README.md"],
            "nothing pushed onto mallory's pull request"
        );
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
    async fn only_the_slack_process_s_and_the_console_s_tokens_are_taken() {
        let dir = tempfile::TempDir::new().unwrap();
        let desk = desk(dir.path()).await;
        let request = asked(json!({ "kind": "retire", "workload": "growth/triage" }));
        // The agent's token is another caller's: it asks questions and
        // prepares nothing.
        for token in [None, Some("wrong"), Some("agent-to-keeper")] {
            assert_eq!(
                post(desk.clone(), request.clone(), token).await.0,
                StatusCode::UNAUTHORIZED
            );
        }
        let (status, body) = post(desk.clone(), request, Some(TOKEN)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let response = router(desk.clone())
            .oneshot(
                HttpRequest::get(format!("/change/{}", body["number"]))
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

    #[tokio::test]
    async fn the_console_asks_for_a_person_and_the_pull_request_says_so() {
        let dir = tempfile::TempDir::new().unwrap();
        let desk = desk(dir.path()).await;
        let (status, body) = post(
            desk.clone(),
            json!({ "request": { "kind": "retire", "workload": "growth/triage" }, "askedBy": "alice" }),
            Some(CONSOLE),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let opened = desk
            .host
            .find_change("asked/retire/growth/triage")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(opened.change.number, body["number"].as_u64().unwrap());
        assert_eq!(opened.author, "tenir[bot]");
        assert_eq!(desk.host.all_open_changes().await.unwrap().len(), 1);
        let record = desk.shared.report().await.record.unwrap();
        let change = change_for(
            &record,
            &Prepare {
                request: Request::Retire {
                    workload: "growth/triage".into(),
                },
                asked_by: "alice".into(),
                channel: String::new(),
            },
            Caller::Console,
        )
        .unwrap();
        assert!(
            change
                .body
                .starts_with("Asked for in the console by alice: retire growth/triage"),
            "{}",
            change.body
        );
        assert!(
            change
                .body
                .ends_with("Tenir opened this for someone in the console. The gate judges it, and a person the charter names approves it.")
        );
    }

    #[tokio::test]
    async fn a_correction_from_the_other_place_updates_the_same_pull_request() {
        let dir = tempfile::TempDir::new().unwrap();
        let desk = desk(dir.path()).await;
        let image = |c: char| {
            format!(
                "ghcr.io/acme/release-notes-agent@sha256:{}",
                c.to_string().repeat(64)
            )
        };
        let (_, first) = post(
            desk.clone(),
            asked(json!({ "kind": "new-version", "workload": "growth/release-notes", "image": image('a') })),
            Some(TOKEN),
        )
        .await;
        let (status, second) = post(
            desk.clone(),
            json!({ "request": { "kind": "new-version", "workload": "growth/release-notes", "image": image('c') }, "askedBy": "bob" }),
            Some(CONSOLE),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{second}");
        assert_eq!(second["number"], first["number"]);
        assert_eq!(second["updated"], true);
    }

    #[tokio::test]
    async fn the_console_names_who_asked_by_a_login() {
        let dir = tempfile::TempDir::new().unwrap();
        let desk = desk(dir.path()).await;
        let (status, body) = post(
            desk.clone(),
            json!({ "request": { "kind": "retire", "workload": "growth/triage" }, "askedBy": "U07 <script>" }),
            Some(CONSOLE),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert!(desk.host.all_open_changes().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_refusal_names_where_the_person_acts_instead() {
        let dir = tempfile::TempDir::new().unwrap();
        let desk = desk(dir.path()).await;
        let (status, body) = post(
            desk.clone(),
            json!({ "request": { "kind": "decide", "decision": "d", "option": "o" }, "askedBy": "alice" }),
            Some(CONSOLE),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("from the console in their own name"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn the_names_of_0_5_0_still_answer_the_slack_process() {
        let dir = tempfile::TempDir::new().unwrap();
        let desk = desk(dir.path()).await;
        let response = router(desk)
            .oneshot(
                HttpRequest::post("/slack/prepare")
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {TOKEN}"))
                    .body(Body::from(
                        asked(json!({ "kind": "retire", "workload": "growth/triage" })).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
}
