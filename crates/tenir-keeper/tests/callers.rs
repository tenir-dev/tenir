// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper's endpoints for the Slack process and the console, each with
//! a token of its own: the matters as each caller draws them, one run's log
//! read through the secret filter, the record's files for the console's
//! pages, and a run that notes who asked for it.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use tenir_keeper::callers::Callers;
use tenir_keeper::r#loop::app_with;
use tenir_keeper::run::RunResult;
use tenir_keeper::runs::{RunSummary, Runs, RunsError};
use tenir_keeper::state::{Shared, Views};
use tenir_record::Snapshot;
use tenir_record::charter::{Console, Slack};
use tenir_record::values::{ConsoleAddress, SlackChannel, WorkloadRef};
use tower::ServiceExt;

const SLACK: &str = "slack-to-keeper";
const CONSOLE: &str = "console-to-keeper";
const AGENT: &str = "agent-to-keeper";

fn root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every secret of `fixtures/secrets/planted.txt`, with the text before it,
/// one per line. The file keeps each line reversed, so that no scanner
/// finds the secrets in the repository itself.
fn planted() -> String {
    let text = std::fs::read_to_string(root().join("fixtures/secrets/planted.txt")).unwrap();
    text.lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let line: String = l.chars().rev().collect();
            let mut fields = line.splitn(3, '\t');
            let _rule = fields.next().unwrap();
            let before = fields.next().unwrap().replace("\\n", "\n");
            let secret = fields.next().unwrap().replace("\\n", "\n");
            format!("{before}{secret}\n")
        })
        .collect()
}

fn secrets() -> Vec<String> {
    let text = std::fs::read_to_string(root().join("fixtures/secrets/planted.txt")).unwrap();
    text.lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let line: String = l.chars().rev().collect();
            line.splitn(3, '\t').nth(2).unwrap().replace("\\n", "\n")
        })
        .collect()
}

/// Two runs of growth/release-notes: one going, one that ended with a log
/// full of secrets. It keeps what was done.
#[derive(Default)]
struct Two {
    done: Mutex<Vec<String>>,
}

impl Runs for Two {
    fn start<'a>(
        &'a self,
        workload: &'a WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<String, RunsError>> + Send + 'a>> {
        self.done.lock().unwrap().push(format!("start {workload}"));
        Box::pin(async { Ok("release-notes-manual-1".to_owned()) })
    }

    fn start_asked<'a>(
        &'a self,
        workload: &'a WorkloadRef,
        asked: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, RunsError>> + Send + 'a>> {
        self.done
            .lock()
            .unwrap()
            .push(format!("start {workload}, asked for by {asked}"));
        Box::pin(async { Ok("release-notes-manual-2".to_owned()) })
    }

    fn list<'a>(
        &'a self,
        _: &'a WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<RunSummary>, RunsError>> + Send + 'a>> {
        self.done.lock().unwrap().push("list".into());
        let result: RunResult = serde_json::from_value(json!({
            "workload": "growth/release-notes", "run": "20261120t070003-7f3a",
            "outcome": "exited", "exitCode": 1, "exitCodeFrom": "the task's own log",
            "readyAfterSeconds": 1.2, "ranForSeconds": 41.7, "cpuSeconds": 3.1,
            "peakMemoryBytes": 314572800u64, "usageComplete": true, "refusedHosts": [],
            "scenario": null, "detail": format!("driver failed: {}", planted()),
            "logTail": format!("writing the release notes\n{}the next line stays\n", planted()),
        }))
        .unwrap();
        Box::pin(async move {
            Ok(vec![
                RunSummary {
                    job: "release-notes-29420580".into(),
                    started: Some("2026-11-21T07:00:00Z".into()),
                    state: "running".into(),
                    result: None,
                },
                RunSummary {
                    job: "release-notes-29419140".into(),
                    started: Some("2026-11-20T07:00:00Z".into()),
                    state: "failed".into(),
                    result: Some(result),
                },
            ])
        })
    }
}

impl Two {
    fn done(&self) -> Vec<String> {
        self.done.lock().unwrap().clone()
    }
}

async fn keeper() -> (Router, Arc<Two>) {
    let shared = Shared::new("lab");
    let (record, errors) =
        Snapshot::from_dir(&root().join("fixtures/records/trees/built")).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    shared.record_snapshot(Arc::new(record)).await;
    let matter = serde_json::from_value(json!({
        "key": "unmet/growth/release-notes/2026-11-20T07:12:04Z",
        "kind": "unmet",
        "cluster": "lab",
        "workload": "growth/release-notes",
        "since": "2026-11-20T07:12:04Z",
        "what": format!("Its 07:00 run printed {}", secrets()[0]),
    }))
    .unwrap();
    shared
        .record_views(Views {
            matters: vec![matter],
            slack: Some(Slack {
                channels: vec![SlackChannel::parse("C0123456789").unwrap()],
                act_for_people: true,
            }),
            console: Some(Console {
                address: ConsoleAddress::parse("https://tenir.example.com").unwrap(),
                act_for_people: false,
            }),
            workloads: vec![serde_json::from_value(json!({"workload":"growth/release-notes","state":"unmet","because":format!("previous failure: {}", planted())})).unwrap()],
            components: Vec::new(),
            moves: Vec::new(),
            decisions: Vec::new(),
            blocked: Vec::new(),
            changes: Vec::new(),
            changelog: Vec::new(),
        })
        .await;
    let runs = Arc::new(Two::default());
    let app = app_with(
        shared,
        Some(runs.clone()),
        Callers::new(Some(SLACK), Some(CONSOLE)),
    );
    (app, runs)
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let body = match body {
        Some(body) => {
            request = request.header("content-type", "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 22)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn each_caller_reads_the_matters_with_its_own_switch() {
    let (app, _) = keeper().await;
    let (status, slack) = call(&app, "GET", "/matters", Some(SLACK), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(slack["channels"], json!(["C0123456789"]));
    assert_eq!(slack["actForPeople"], true);
    let (status, console) = call(&app, "GET", "/matters", Some(CONSOLE), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(console["channels"], json!([]));
    assert_eq!(console["actForPeople"], false);
    assert_eq!(
        console["matters"], slack["matters"],
        "one list, one wording"
    );
    for token in [None, Some(AGENT), Some("wrong")] {
        let (status, _) = call(&app, "GET", "/matters", token, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{token:?}");
    }
    let (status, old) = call(&app, "GET", "/slack/matters", Some(SLACK), None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the name 0.5.0's Slack process calls"
    );
    assert_eq!(old, slack);
}

#[tokio::test]
async fn a_matter_passes_the_secret_filter() {
    let (app, _) = keeper().await;
    let (_, listing) = call(&app, "GET", "/matters", Some(CONSOLE), None).await;
    let what = listing["matters"][0]["what"].as_str().unwrap();
    assert!(what.starts_with("Its 07:00 run printed "), "{what}");
    assert!(!what.contains(&secrets()[0]), "{what}");
}

#[tokio::test]
async fn public_responses_filter_nested_results_even_when_the_source_is_unfiltered() {
    let (app, _) = keeper().await;
    for route in ["runs", "workloads"] {
        let (status, body) = call(
            &app,
            "GET",
            &format!("/{route}/growth/release-notes"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let runs = if route == "workloads" {
            assert!(
                body["workload"]["because"]
                    .as_str()
                    .unwrap()
                    .contains("[REDACTED_SECRET:")
            );
            &body["runs"]
        } else {
            &body
        };
        let result = &runs[1]["result"];
        assert_eq!(result["exitCode"], 1);
        let tail = result["logTail"].as_str().unwrap();
        assert!(
            tail.starts_with("writing the release notes\n")
                && tail.ends_with("the next line stays\n")
        );
        assert!(
            result["detail"]
                .as_str()
                .unwrap()
                .starts_with("driver failed:")
        );
        for secret in secrets() {
            for field in ["logTail", "detail"] {
                assert!(!result[field].as_str().unwrap().contains(&secret));
            }
        }
    }
}

#[tokio::test]
async fn a_run_s_log_comes_through_the_filter_and_only_to_the_console() {
    let (app, runs) = keeper().await;
    for token in [None, Some(SLACK), Some(AGENT), Some("wrong")] {
        let (status, _) = call(
            &app,
            "GET",
            "/runs/growth/release-notes/release-notes-29419140/log",
            token,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{token:?}");
    }
    assert!(runs.done().is_empty(), "nothing is read without the token");
    let (status, body) = call(
        &app,
        "GET",
        "/runs/growth/release-notes/release-notes-29419140/log",
        Some(CONSOLE),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "failed");
    let log = body["log"].as_str().unwrap();
    assert!(log.starts_with("writing the release notes\n"), "{log}");
    assert!(log.ends_with("the next line stays\n"), "{log}");
    for secret in secrets() {
        assert!(!log.contains(&secret), "{secret} came through: {log}");
    }
    assert!(log.contains("[REDACTED_SECRET:"), "{log}");
    assert_eq!(runs.done(), ["list"], "read from the cluster when asked");
}

#[tokio::test]
async fn a_log_that_is_gone_says_so_and_one_still_going_has_none_yet() {
    let (app, _) = keeper().await;
    let (status, body) = call(
        &app,
        "GET",
        "/runs/growth/release-notes/release-notes-28000000/log",
        Some(CONSOLE),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("gone from the cluster"),
        "{body}"
    );
    let (status, body) = call(
        &app,
        "GET",
        "/runs/growth/release-notes/release-notes-29420580/log",
        Some(CONSOLE),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "running");
    assert!(body.get("log").is_none(), "{body}");
}

#[tokio::test]
async fn the_record_holds_what_the_pages_show_and_no_generated_tree() {
    let (app, _) = keeper().await;
    let (status, body) = call(&app, "GET", "/record", Some(CONSOLE), None).await;
    assert_eq!(status, StatusCode::OK);
    let files = body["files"].as_object().unwrap();
    for path in [
        "charter/lab.yaml",
        "workloads/growth/triage/workload.yaml",
        "platform/lab/platform.yaml",
    ] {
        assert!(files.contains_key(path), "{path}");
    }
    for path in files.keys() {
        assert!(
            !path.starts_with("platform/lab/system/") && !path.starts_with(".github/"),
            "{path}"
        );
    }
    assert!(!files.contains_key("README.md"));
    for token in [None, Some(SLACK), Some(AGENT), Some("wrong")] {
        let (status, _) = call(&app, "GET", "/record", token, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{token:?}");
    }
}

#[tokio::test]
async fn a_run_notes_who_asked_only_when_a_known_caller_says_so() {
    let (app, runs) = keeper().await;
    let asked = json!({ "askedBy": "alice" });
    let (status, body) = call(
        &app,
        "POST",
        "/runs/growth/release-notes",
        Some(CONSOLE),
        Some(asked.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let (status, _) = call(
        &app,
        "POST",
        "/runs/growth/release-notes",
        None,
        Some(asked),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "the CLI's runs stay as they were"
    );
    assert_eq!(
        runs.done(),
        [
            "start growth/release-notes, asked for by alice, in the console",
            "start growth/release-notes",
        ]
    );
    let (status, body) = call(
        &app,
        "POST",
        "/runs/growth/release-notes",
        Some(CONSOLE),
        Some(json!({ "askedBy": "alice <b>" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(runs.done().len(), 2, "nothing started");
}
