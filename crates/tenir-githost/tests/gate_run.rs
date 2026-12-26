// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What `tenir accept` says and does when the gate's run comes to nothing,
//! and when the network goes while it waits, against a fake GitHub.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tenir_githost::Error;
use tenir_githost::gate_run::GateRun;
use tenir_githost::github::{
    Acceptance, Accepted, GateAt, Wait, accept_as_person_waiting, gate_stands_still,
};
use wiremock::matchers::{body_partial_json, method, path, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const REPO: &str = "/repos/acme/record";
const RUNS: &str = "/repos/acme/record/actions/workflows/tenir-verify.yml/runs";
const HEAD: &str = "draft123";
const LIMIT: &str = "The job was not started because your spending limit needs to be increased";

fn run(id: u64, event: &str, status: &str, conclusion: Option<&str>, second: u32) -> Value {
    json!({
        "id": id, "run_attempt": 1, "event": event, "head_sha": HEAD,
        "head_branch": if event == "push" { "main" } else { "declare/growth/notes" },
        "status": status, "conclusion": conclusion,
        "created_at": format!("2026-12-19T07:18:{second:02}Z"),
        "run_started_at": format!("2026-12-19T07:18:{second:02}Z"),
        "html_url": format!("https://github.com/acme/record/actions/runs/{id}"),
    })
}

async fn get(server: &MockServer, at: &str, body: Value) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

/// The declaration's pull request, #7, that alice opened, with no draft
/// left to commit. The gate's workflow is on.
async fn declared(server: &MockServer) {
    let pull = json!({
        "number": 7, "node_id": "PR_seven", "state": "open",
        "user": { "login": "alice" }, "base": { "ref": "main" },
        "head": { "ref": "declare/growth/notes", "sha": HEAD },
    });
    get(server, "/user", json!({ "id": 4242, "login": "alice" })).await;
    get(server, &format!("{REPO}/pulls/7"), pull).await;
    get(
        server,
        &format!("{REPO}/pulls/7/files"),
        json!([{ "filename": "workloads/growth/notes/workload.yaml" }]),
    )
    .await;
    get(
        server,
        &format!("{REPO}/compare/main...{HEAD}"),
        json!({ "behind_by": 0, "base_commit": { "sha": "a".repeat(40) } }),
    )
    .await;
    get(server, &format!("{REPO}/issues/7/comments"), json!([])).await;
    get(
        server,
        &format!("{REPO}/actions/workflows/tenir-verify.yml"),
        json!({ "state": "active" }),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/pulls/7/reviews")))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({ "message": "own" })))
        .mount(server)
        .await;
}

/// GitHub's answer for a job no machine took, or one that ended at a step.
async fn job(server: &MockServer, run: u64, steps: Value, note: &str) {
    get(
        server,
        &format!("{REPO}/actions/runs/{run}/jobs"),
        json!({ "jobs": [{ "id": run + 1, "conclusion": "failure", "steps": steps }] }),
    )
    .await;
    get(
        server,
        &format!("{REPO}/check-runs/{}/annotations", run + 1),
        json!([{ "annotation_level": "failure", "message": note }]),
    )
    .await;
}

/// GitHub takes a request for a run of the gate on #7, and names it.
async fn dispatches(server: &MockServer, id: u64, times: u64) {
    Mock::given(method("POST"))
        .and(path(format!(
            "{REPO}/actions/workflows/tenir-verify.yml/dispatches"
        )))
        .and(body_partial_json(json!({ "inputs": { "pr": "7" } })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "workflow_run_id": id })))
        .expect(times)
        .mount(server)
        .await;
}

async fn accept(server: &MockServer, within: Duration) -> (Result<Accepted, Error>, Vec<String>) {
    let said = Mutex::new(Vec::new());
    let say = |line: &str| said.lock().unwrap().push(line.to_owned());
    let accepted = accept_as_person_waiting(
        &server.uri(),
        "acme",
        "record",
        "a-token",
        &Acceptance {
            path: "workloads/growth/notes/workload.yaml",
            bot: "tenir[bot]",
            branch: "declare/growth/notes",
            number: Some(7),
            authors: &["alice".to_owned()],
            check: "tenir/verify",
            check_app: Some(424_242),
            card_holds: &|_| Ok(()),
        },
        &Wait {
            workflow: "tenir-verify.yml",
            within,
            every: Duration::from_millis(20),
            say: &say,
        },
    )
    .await;
    (accepted, said.into_inner().unwrap())
}

async fn no_verdict(server: &MockServer) {
    get(
        server,
        &format!("{REPO}/commits/{HEAD}/check-runs"),
        json!({ "check_runs": [] }),
    )
    .await;
}

/// The runs GitHub lists, one listing after another; the last one stays.
async fn listed(server: &MockServer, listings: Vec<Vec<Value>>) {
    let read = AtomicUsize::new(0);
    Mock::given(method("GET"))
        .and(path(RUNS))
        .respond_with(move |_: &Request| {
            let n = read.fetch_add(1, Ordering::SeqCst).min(listings.len() - 1);
            ResponseTemplate::new(200).set_body_json(json!({ "workflow_runs": listings[n] }))
        })
        .mount(server)
        .await;
}

/// The minutes ran out: the gate is asked once more, and accepting stops
/// with GitHub's own words, long before its wait is over.
#[tokio::test]
async fn accept_stops_with_github_s_words_when_no_run_starts() {
    let server = MockServer::start().await;
    declared(&server).await;
    no_verdict(&server).await;
    let own = run(10, "pull_request_target", "completed", Some("failure"), 1);
    let again = run(20, "workflow_dispatch", "completed", Some("failure"), 9);
    listed(&server, vec![vec![own.clone()], vec![again, own]]).await;
    job(&server, 10, json!([]), LIMIT).await;
    job(&server, 20, json!([]), LIMIT).await;
    dispatches(&server, 20, 1).await;
    let (accepted, said) = accept(&server, Duration::from_secs(60)).await;
    assert_eq!(
        accepted.unwrap_err().to_string(),
        format!(
            "pull request #7 is not merged yet: it is approved, and the gate's run never started. GitHub says: \"{LIMIT}\". That is to be put right on GitHub, not in Tenir. Run tenir accept again once the gate has passed"
        )
    );
    assert_eq!(
        said,
        [
            "waiting for the gate's verdict on pull request #7, for 60 seconds at most".to_owned(),
            format!(
                "the gate's run never started. GitHub says: \"{LIMIT}\". The gate is asked for another run"
            ),
        ]
    );
}

/// A workflow that is switched off takes no request for a run: accepting
/// asks for none, and says how to switch it on.
#[tokio::test]
async fn accept_says_how_to_switch_the_gate_s_workflow_on() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/actions/workflows/tenir-verify.yml")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "state": "disabled_manually" })),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    declared(&server).await;
    no_verdict(&server).await;
    listed(&server, vec![vec![]]).await;
    dispatches(&server, 20, 0).await;
    let (accepted, _) = accept(&server, Duration::from_secs(60)).await;
    assert_eq!(
        accepted.unwrap_err().to_string(),
        "pull request #7 is not merged yet: it is approved, and the gate's workflow is switched off on GitHub, so no run starts. To switch it on: gh workflow enable tenir-verify.yml --repo acme/record. Run tenir accept again once the gate has passed"
    );
}

/// The network goes while accepting only waits: it says so in one line, and
/// merges once GitHub answers and the gate has passed.
#[tokio::test]
async fn a_network_that_goes_while_accept_waits_ends_nothing() {
    let server = MockServer::start().await;
    declared(&server).await;
    listed(
        &server,
        vec![vec![run(10, "pull_request_target", "in_progress", None, 1)]],
    )
    .await;
    // octocrab makes a call four times before it gives up on it.
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    Mock::given(method("GET"))
        .and(path_regex("/check-runs$"))
        .respond_with(move |_: &Request| {
            if count.fetch_add(1, Ordering::SeqCst) < 12 {
                ResponseTemplate::new(503)
            } else {
                ResponseTemplate::new(200).set_body_json(json!({ "check_runs": [{
                    "id": 12, "status": "completed", "conclusion": "success",
                    "app": { "id": 424_242 } }] }))
            }
        })
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({ "data": { "mergePullRequest": { "pullRequest": { "number": 7 } } } }),
        ))
        .expect(1)
        .mount(&server)
        .await;
    let (accepted, said) = accept(&server, Duration::from_secs(60)).await;
    assert_eq!(accepted.unwrap(), Accepted::Merged(7));
    let lines: Vec<&String> = said
        .iter()
        .filter(|line| line.starts_with("GitHub cannot be read right now"))
        .collect();
    assert_eq!(lines.len(), 1, "{said:?}");
}

/// Before a person's request is opened, or right after, the gate can be
/// asked about on the whole: whether its latest run ever started.
#[tokio::test]
async fn the_gate_stands_still_while_its_latest_run_never_started() {
    let failed = |id, second| run(id, "push", "completed", Some("failure"), second);
    let passed = |id, second| {
        run(
            id,
            "pull_request_target",
            "completed",
            Some("success"),
            second,
        )
    };
    let skipped = |id, second| run(id, "push", "completed", Some("skipped"), second);
    for (listing, still) in [
        (vec![skipped(3, 9), failed(10, 5), passed(1, 1)], true),
        (vec![passed(2, 8), failed(10, 5)], false),
        (vec![], false),
    ] {
        let server = MockServer::start().await;
        declared(&server).await;
        listed(&server, vec![listing]).await;
        job(&server, 10, json!([]), LIMIT).await;
        let found = gate_stands_still(
            &server.uri(),
            "acme",
            "record",
            "a-token",
            &GateAt {
                check: "tenir/verify",
                workflow: "tenir-verify.yml",
            },
        )
        .await
        .unwrap();
        assert_eq!(
            matches!(found, Some(GateRun::NeverStarted { why: Some(_), .. })),
            still,
            "{found:?}"
        );
    }
}
