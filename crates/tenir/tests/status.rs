// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir status` against the keeper's own endpoints: the platform, and one
//! workload with its card, recent runs and open decision.

use std::future::Future;
use std::pin::Pin;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use tenir_keeper::branch::ClosedLine;
use tenir_keeper::r#loop::serve;
use tenir_keeper::run::RunResult;
use tenir_keeper::runs::{RunSummary, Runs, RunsError};
use tenir_keeper::state::{
    CardLine, ComponentView, DecisionView, Shared, Status, Views, WorkloadState, WorkloadView,
};
use tenir_record::values::WorkloadRef;

struct TwoRuns;

impl Runs for TwoRuns {
    fn start<'a>(
        &'a self,
        _: &'a WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<String, RunsError>> + Send + 'a>> {
        Box::pin(async { Ok("unused".to_owned()) })
    }

    fn list<'a>(
        &'a self,
        _: &'a WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<RunSummary>, RunsError>> + Send + 'a>> {
        let result: RunResult = serde_json::from_value(serde_json::json!({
            "workload": "growth/release-notes", "run": "20261120t070003-7f3a",
            "outcome": "exited", "exitCode": 0, "exitCodeFrom": "the task's own log",
            "readyAfterSeconds": 1.2, "ranForSeconds": 41.7, "cpuSeconds": 3.1,
            "peakMemoryBytes": 314572800u64, "usageComplete": true, "refusedHosts": [],
            "scenario": null, "logTail": "",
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
                    state: "succeeded".into(),
                    result: Some(result),
                },
            ])
        })
    }
}

fn line(label: &str, value: &str) -> CardLine {
    CardLine {
        label: label.into(),
        value: value.into(),
    }
}

fn views() -> Views {
    Views {
        matters: Vec::new(),
        slack: None,
        console: None,
        components: vec![
            ComponentView {
                name: "agent-substrate".into(),
                version: "v1.0.1".into(),
                reason: "growth/release-notes needs a sandbox platform".into(),
                workloads: vec!["growth/release-notes".into()],
                pin: None,
                changing: None,
            },
            ComponentView {
                name: "ax".into(),
                version: "sha256:c6299c34b8fc0a1e2d3f4a5b6c7d8e9f00112233445566778899aabbccddeeff".into(),
                reason: "growth/release-notes runs as AX tasks".into(),
                workloads: vec!["growth/release-notes".into()],
                pin: Some("sha256:c6299c34b8fc until 2026-12-31".into()),
                changing: None,
            },
            ComponentView {
                name: "worker-pool".into(),
                version: "0.3.0".into(),
                reason: "growth/release-notes needs workers".into(),
                workloads: vec![],
                pin: None,
                changing: Some("upgrade to 0.4.0, at its step resize (upgrade-worker-pool-0-4-0)".into()),
            },
        ],
        workloads: vec![
            WorkloadView {
                workload: "growth/release-notes".into(),
                state: WorkloadState::Unmet,
                because: "a decision is open: release-notes ends close to its memory limit. Raise it?".into(),
                card: vec![
                    line("image", "ghcr.io/acme/release-notes-agent@sha256:9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c"),
                    line("wrapped", "ghcr.io/acme/agents/release-notes-agent:wrap-9f2c9f2c9f2c9f2c-8a9764c86e3131b2@sha256:d1ddf0cc2913f02cb4492637991924f7363687c3e6caa5d86b54642e1fa0b43c"),
                    line("command", "/agent --notes"),
                    line("runs", "on 0 7 * * 1-5, within 10m"),
                    line("model", "growth-openai"),
                    line("hosts", "api.github.com"),
                    line("repositories", "https://github.com/acme/app.git"),
                    line("allocation", "1 CPU, 2Gi memory, 1 at once"),
                    line("pass", "4 of 5"),
                    line("scenarios", "weekly"),
                    line("ask first", "image, model, tools, hosts, repositories"),
                    line("while open", "keep-last-version"),
                ],
                change: Some(14),
                decisions: vec![DecisionView {
                    id: "20261120t070003-release-notes-memory".into(),
                    owner: "team growth".into(),
                    question: "release-notes ends close to its memory limit. Raise it?".into(),
                    fallback: "Runs continue at 2Gi.".into(),
                    opened_at: "2026-11-20T07:00:03Z".into(),
                }],
                service: None,
            },
            WorkloadView {
                workload: "growth/triage".into(),
                state: WorkloadState::Draft,
                because: "accepted without scenarios: it runs on best effort and expires unless its owner adds scenarios".into(),
                card: vec![],
                change: None,
                decisions: vec![],
                service: None,
            },
            WorkloadView {
                workload: "growth/weekly-digest".into(),
                state: WorkloadState::Proposed,
                because: "Tenir drafted it in #15; nobody has accepted it".into(),
                card: vec![],
                change: Some(15),
                decisions: vec![],
                service: None,
            },
        ],
        moves: vec![],
        blocked: vec!["ax stays at 68877621f9e2 by the charter's pin at 68877621f9e2 until 2027-01-31: stay on the commit the suite proved; this release carries c6299c34b8fc".into()],
        decisions: vec![
            tenir_keeper::decisions::Item::Change {
                change: 16,
                title: "Place growth/weekly-digest on lab".into(),
                waits_for: "approval from ops (avery): authority.team is ask".into(),
                kind: "a new team".into(),
            },
            tenir_keeper::decisions::Item::Choice {
                id: "20261120t070003-release-notes-memory".into(),
                owner: "team growth".into(),
                question: "release-notes ends close to its memory limit. Raise it?".into(),
                options: vec![
                    "raise: Raise it to 3Gi. (1Gi more of growth's share.)".into(),
                    "keep: Keep it. (Runs may end out of memory.)".into(),
                ],
                fallback: "Runs continue at 2Gi.".into(),
                opened_at: "2026-11-20T07:00:03Z".into(),
                answered_in: Vec::new(),
            },
        ],
        changes: Vec::new(),
        changelog: Vec::new(),
    }
}

async fn keeper() -> String {
    let shared = Shared::new("lab");
    shared
        .record(Status::Idle {
            revision: "3f9c2e1d0b5a".into(),
        })
        .await;
    shared.record_views(views()).await;
    {
        let mut report = shared.0.write().await;
        report.ticks = 412;
        report.at = Some("2026-11-21T07:00:31Z".into());
    }
    serving(shared).await
}

/// The keeper's endpoints over `shared`.
async fn serving(shared: Shared) -> String {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let address = format!("127.0.0.1:{port}");
    tokio::spawn(serve(
        address.parse().unwrap(),
        shared,
        Some(Arc::new(TwoRuns)),
        std::future::pending(),
    ));
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(&address).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    format!("http://{address}")
}

async fn status(keeper: &str, args: &[&str]) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tenir"));
    command.arg("status").args(args).args(["--keeper", keeper]);
    let out = tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_platform_and_one_workload() {
    let keeper = keeper().await;
    let platform = status(&keeper, &[]).await;
    insta::with_settings!({ filters => vec![(r"Tenir \d+\.\d+\.\d+", "Tenir [version]")] }, {
        insta::assert_snapshot!("platform", platform);
    });
    insta::assert_snapshot!("workload", status(&keeper, &["growth/release-notes"]).await);

    let mut command = Command::new(env!("CARGO_BIN_EXE_tenir"));
    command.args(["status", "growth/nothing", "--keeper", &keeper]);
    let out = tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap();
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("growth/nothing is not a workload of lab"),
        "{error}"
    );
}

/// growth/echo, accepted, while Tenir places it: its placement waits for
/// ops, then ops close it without a merge. The keeper waits on them, and
/// the workload's line names the pull request as the closed list does.
#[tokio::test(flavor = "multi_thread")]
async fn a_placement_open_and_then_closed_without_a_merge() {
    let echo = |because: &str| Views {
        workloads: vec![WorkloadView {
            workload: "growth/echo".into(),
            state: WorkloadState::Unmet,
            because: because.into(),
            card: vec![],
            change: None,
            decisions: vec![],
            service: None,
        }],
        decisions: Vec::new(),
        blocked: Vec::new(),
        ..views()
    };
    let shared = Shared::new("lab");
    let keeper = serving(shared.clone()).await;
    let snapshot = |name: &'static str, platform: String| {
        insta::with_settings!({ filters => vec![(r"Tenir \d+\.\d+\.\d+", "Tenir [version]")] }, {
            insta::assert_snapshot!(name, platform);
        });
    };
    // The keeper's tick, at a time of its own.
    let tick = |status: Status, ticks: u64, at: &'static str| {
        let shared = shared.clone();
        async move {
            shared.record(status).await;
            let mut report = shared.0.write().await;
            report.ticks = ticks;
            report.at = Some(at.into());
        }
    };

    tick(
        Status::Waiting {
            change: 79,
            title: "Place growth/echo on lab".into(),
            gate: tenir_githost::Gate::Pending,
        },
        7,
        "2026-12-04T21:40:12Z",
    )
    .await;
    shared
        .record_views(Views {
            decisions: vec![tenir_keeper::decisions::Item::Change {
                change: 79,
                title: "Place growth/echo on lab".into(),
                waits_for: "approval from ops (avery): authority.team is ask".into(),
                kind: "a new team".into(),
            }],
            ..echo("accepted: Tenir is placing it on lab in #79")
        })
        .await;
    snapshot("placement_open", status(&keeper, &[]).await);

    tick(
        Status::Idle {
            revision: "aa5236b1c9d0".into(),
        },
        8,
        "2026-12-04T21:41:12Z",
    )
    .await;
    shared
        .record_closed(vec![ClosedLine {
            number: Some(79),
            title: "Place growth/echo on lab".into(),
            way_back: tenir_keeper::branch::way_back(79),
            workload: Some(WorkloadRef::parse("growth/echo").unwrap()),
        }])
        .await;
    shared
        .record_views(echo(
            "accepted: #79, its placement on lab, was closed without a merge; to let Tenir go on, reopen it",
        ))
        .await;
    snapshot("placement_closed", status(&keeper, &[]).await);
    let one = status(&keeper, &["growth/echo"]).await;
    assert_eq!(
        one.lines().next(),
        Some(
            "growth/echo is unmet: accepted: #79, its placement on lab, was closed without a merge; to let Tenir go on, reopen it"
        ),
        "{one}"
    );
}
