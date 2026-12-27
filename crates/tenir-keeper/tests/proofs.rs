// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A workload's latest proof, as the keeper gives it beside the workload:
//! the runs of its scenarios, from the newest changelog entry that proves
//! it. And the wait for GitHub's reset, as the keeper's status gives it.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::http::Request;
use tenir_githost::github::RateLimit;
use tenir_keeper::runs::latest_proof;
use tenir_keeper::state::{Shared, WorkloadState, WorkloadView};
use tenir_record::Snapshot;
use tenir_record::values::WorkloadRef;
use tower::ServiceExt;

/// A proof's changelog entry: a step for each scenario, a check for each run.
fn proof(workload: &str, opened: &str, outcome: &str, runs: &[(&str, &str, &str)]) -> String {
    let passed = runs.iter().filter(|(_, _, r)| *r == "passed").count();
    let checks: String = runs
        .iter()
        .map(|(run, at, result)| {
            format!(
                "      - name: run {run}\n        result: {result}\n        at: \"{at}\"\n        evidence: \"the agent's output matched\"\n"
            )
        })
        .collect();
    let finished = runs.last().map_or(opened, |(_, at, _)| at);
    format!(
        "kind: ChangelogEntry\nversion: v1alpha1\nsummary: Prove {workload} with its scenarios\nreason: {workload} runs on the platform\nclass: workload-same-version\nundo: none\nrule: {{ field: authority.workload-same-version, authority: alone }}\nworkloads: [{workload}]\nopenedAt: \"{opened}\"\nsteps:\n  - id: says-its-goal\n    summary: \"says-its-goal: {passed} of {} runs passed, 2 needed\"\n    startedAt: \"{opened}\"\n    finishedAt: \"{finished}\"\n    result: {}\n    checks:\n{checks}outcome: {outcome}\n",
        runs.len(),
        if outcome == "done" {
            "passed"
        } else {
            "failed"
        },
    )
}

/// Two proofs of growth/echo, an older one that failed and the latest that
/// passed, and a later proof of another workload.
fn record() -> Snapshot {
    let files = BTreeMap::from([
        (
            "changelog/lab/prove-growth-echo-111111111111.yaml".to_owned(),
            proof(
                "growth/echo",
                "2026-11-27T18:08:26Z",
                "failed",
                &[
                    ("20261127t180826-b837", "2026-11-27T18:08:29Z", "passed"),
                    ("20261127t180829-48d3", "2026-11-27T18:08:31Z", "failed"),
                ],
            ),
        ),
        (
            "changelog/lab/prove-growth-echo-222222222222.yaml".to_owned(),
            proof(
                "growth/echo",
                "2026-11-30T09:28:58Z",
                "done",
                &[
                    ("20261130t092858-a1b2", "2026-11-30T09:29:10Z", "passed"),
                    ("20261130t092910-c3d4", "2026-11-30T09:29:21Z", "passed"),
                ],
            ),
        ),
        (
            "changelog/lab/prove-growth-notes-333333333333.yaml".to_owned(),
            proof(
                "growth/notes",
                "2026-11-30T10:00:00Z",
                "done",
                &[("20261130t100000-e5f6", "2026-11-30T10:00:12Z", "passed")],
            ),
        ),
    ]);
    let (record, _) = Snapshot::from_files(
        files
            .into_iter()
            .map(|(path, text)| (path, text.into_bytes()))
            .collect(),
    );
    record
}

fn echo() -> WorkloadRef {
    WorkloadRef::parse("growth/echo").unwrap()
}

/// The latest proof is the newest entry of the workload's, with each run
/// of each scenario; another workload's proof is not its.
#[test]
fn the_latest_proof_is_the_newest_of_the_workload_s() {
    let record = record();
    let proof = latest_proof(&record, "lab", &echo()).expect("growth/echo's proof");
    assert_eq!(proof.entry, "prove-growth-echo-222222222222");
    assert!(proof.passed);
    assert_eq!(proof.finished_at.as_deref(), Some("2026-11-30T09:29:21Z"));
    let [scenario] = proof.scenarios.as_slice() else {
        panic!("{:?}", proof.scenarios)
    };
    assert_eq!(scenario.scenario, "says-its-goal");
    assert!(scenario.passed);
    let runs: Vec<(&str, bool)> = scenario
        .runs
        .iter()
        .map(|r| (r.run.as_str(), r.passed))
        .collect();
    assert_eq!(
        runs,
        [
            ("20261130t092858-a1b2", true),
            ("20261130t092910-c3d4", true)
        ]
    );
    assert_eq!(
        latest_proof(&record, "lab", &WorkloadRef::parse("growth/notes").unwrap())
            .unwrap()
            .entry,
        "prove-growth-notes-333333333333"
    );
    assert_eq!(
        latest_proof(&record, "lab", &WorkloadRef::parse("growth/other").unwrap()),
        None
    );
    assert_eq!(latest_proof(&record, "elsewhere", &echo()), None);
}

/// The keeper gives the latest proof beside the workload, where `tenir
/// runs` and `tenir status` read it.
#[tokio::test]
async fn the_keeper_gives_the_latest_proof_beside_the_workload() {
    let shared = Shared::new("lab");
    {
        let mut report = shared.0.write().await;
        report.workloads = vec![WorkloadView {
            workload: "growth/echo".into(),
            state: WorkloadState::Kept,
            because: "its scenarios passed".into(),
            card: Vec::new(),
            change: None,
            decisions: Vec::new(),
            service: None,
        }];
        report.record = Some(std::sync::Arc::new(record()));
    }
    let answer = tenir_keeper::r#loop::workload_router(shared, None)
        .oneshot(
            Request::get("/workloads/growth/echo")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(answer.status().is_success());
    let body: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(answer.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["proof"]["entry"], "prove-growth-echo-222222222222");
    assert_eq!(body["proof"]["passed"], true);
    assert_eq!(
        body["proof"]["scenarios"][0]["runs"][1]["run"],
        "20261130t092910-c3d4"
    );
}

/// While the keeper's requests wait for GitHub's reset, its status says
/// until when; once the reset has passed, it says nothing of it.
#[tokio::test]
async fn the_status_says_until_when_the_keeper_waits_for_github() {
    let shared = Shared::new("lab");
    let rate_limit = RateLimit::default();
    shared.watch_github(rate_limit.clone()).await;
    let status = || async { serde_json::to_value(shared.report().await).unwrap() };
    assert!(status().await.get("githubWaitsUntil").is_none());
    let reset = SystemTime::now() + Duration::from_secs(600);
    rate_limit.waits_until(reset);
    let until = status().await["githubWaitsUntil"]
        .as_str()
        .expect("the wait")
        .parse::<jiff::Timestamp>()
        .unwrap();
    let reset = jiff::Timestamp::try_from(reset).unwrap();
    assert!(
        until.duration_since(reset).abs() <= jiff::SignedDuration::from_secs(1),
        "{until} for {reset}"
    );
    rate_limit.waits_until(SystemTime::now() - Duration::from_secs(1));
    assert!(status().await.get("githubWaitsUntil").is_none());
}
