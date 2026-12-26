// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A stand-in keeper for the pages: the keeper's own endpoints, as
//! `tenir_keeper::r#loop::app_with` serves them, over the record in
//! `fixtures/console/record` and the views a tick would have seen, with
//! runs of the stand-in's making.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use serde_json::json;
use tenir_keeper::callers::Callers;
use tenir_keeper::run::RunResult;
use tenir_keeper::runs::{RunSummary, Runs, RunsError};
use tenir_keeper::state::{
    CardLine, ChangeLine, ChangelogLine, ComponentView, Shared, Status, Views, WorkloadState,
    WorkloadView,
};
use tenir_record::Snapshot;
use tenir_record::values::WorkloadRef;

use super::{KEEPER_TOKEN, root};

/// The runs the stand-in lists, by workload, the latest first.
#[derive(Default)]
pub struct StandinRuns {
    pub by: Mutex<std::collections::BTreeMap<String, Vec<RunSummary>>>,
    pub started: Mutex<Vec<String>>,
}

impl Runs for StandinRuns {
    fn start<'a>(
        &'a self,
        workload: &'a WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<String, RunsError>> + Send + 'a>> {
        self.start_asked(workload, "someone")
    }

    fn start_asked<'a>(
        &'a self,
        workload: &'a WorkloadRef,
        asked: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, RunsError>> + Send + 'a>> {
        Box::pin(async move {
            let going = self
                .by
                .lock()
                .unwrap()
                .get(&workload.to_string())
                .and_then(|runs| {
                    runs.iter()
                        .find(|r| r.state == "running")
                        .map(|r| r.job.clone())
                });
            if let Some(job) = going {
                return Err(RunsError::Busy {
                    workload: workload.to_string(),
                    job,
                });
            }
            let job = format!("{}-manual", workload.name);
            self.started
                .lock()
                .unwrap()
                .push(format!("{workload}, asked for by {asked}"));
            self.by
                .lock()
                .unwrap()
                .entry(workload.to_string())
                .or_default()
                .insert(
                    0,
                    RunSummary {
                        job: job.clone(),
                        started: Some(jiff::Timestamp::now().to_string()),
                        state: "running".into(),
                        result: None,
                    },
                );
            Ok(job)
        })
    }

    fn list<'a>(
        &'a self,
        workload: &'a WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<RunSummary>, RunsError>> + Send + 'a>> {
        let runs = self
            .by
            .lock()
            .unwrap()
            .get(&workload.to_string())
            .cloned()
            .unwrap_or_default();
        Box::pin(async move { Ok(runs) })
    }
}

/// Every secret of `fixtures/secrets/planted.txt`, each with the text
/// before it, one per line. The file keeps each line reversed, so that no
/// scanner finds the secrets in the repository itself.
pub fn planted() -> String {
    secrets()
        .into_iter()
        .map(|(before, secret)| format!("{before}{secret}\n"))
        .collect()
}

/// The planted secrets alone, with the text before each.
pub fn secrets() -> Vec<(String, String)> {
    let text = std::fs::read_to_string(root().join("fixtures/secrets/planted.txt")).unwrap();
    text.lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let line: String = l.chars().rev().collect();
            let mut fields = line.splitn(3, '\t');
            let _rule = fields.next().unwrap();
            let before = fields.next().unwrap().replace("\\n", "\n");
            let secret = fields.next().unwrap().replace("\\n", "\n");
            (before, secret)
        })
        .collect()
}

/// A run that ended, with its figures and the end of its log.
pub fn ended(job: &str, at: &str, failed: bool, log: &str) -> RunSummary {
    let result: RunResult = serde_json::from_value(json!({
        "workload": "growth/release-notes", "run": job,
        "outcome": "exited", "exitCode": if failed { 137 } else { 0 },
        "exitCodeFrom": "the task's own log",
        "readyAfterSeconds": 1.2, "ranForSeconds": if failed { 9.8 } else { 41.7 }, "cpuSeconds": 3.1,
        "peakMemoryBytes": if failed { 2_147_000_000u64 } else { 612_000_000u64 },
        "usageComplete": true, "refusedHosts": [], "scenario": null,
        "logTail": log, "memoryLimit": "2Gi",
    }))
    .unwrap();
    RunSummary {
        job: job.to_owned(),
        started: Some(at.to_owned()),
        state: if failed { "failed" } else { "succeeded" }.into(),
        result: Some(result),
    }
}

pub fn record() -> Snapshot {
    record_of("fixtures/console/record")
}

/// A record tree of the repository's fixtures.
pub fn record_of(tree: &str) -> Snapshot {
    let (record, errors) = Snapshot::from_dir(&root().join(tree)).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

fn view(workload: &str, state: WorkloadState, because: &str) -> WorkloadView {
    WorkloadView {
        workload: workload.into(),
        kind: None,
        state,
        because: because.into(),
        card: Vec::new(),
        change: None,
        decisions: Vec::new(),
    }
}

/// The views of a tick over the fixture record.
pub fn views() -> Views {
    let matters = serde_json::from_value(json!([
        {
            "key": "unmet/claims/intake/2026-11-21T07:12:04Z", "kind": "unmet", "cluster": "lab",
            "workload": "claims/intake", "since": "2026-11-21T07:12:04Z",
            "what": "Its 06:30 run ended out of memory.",
            "asked": {
                "id": "20261121t071204-intake-memory", "owner": "ops",
                "question": "intake needs 3Gi per run, and claims has 2Gi of its 4Gi left. Raise claims' share?",
                "options": [
                    { "id": "raise", "summary": "Raise claims' memory to 5Gi.", "cost": "1Gi more of the cluster." },
                    { "id": "keep", "summary": "Keep claims' share.", "cost": "intake keeps ending out of memory." },
                ],
            },
        },
        {
            "key": "change/16", "kind": "change", "cluster": "lab", "since": "2026-11-22T09:00:00Z",
            "what": "Placing growth/weekly-digest needs ops' approval.",
            "waiting": { "change": 16, "title": "Place growth/weekly-digest on lab", "waitsFor": "waits for approval from ops (avery): authority.team is ask", "kind": "a new team" },
        },
        {
            "key": "decision/20261120t070003-release-notes-memory", "kind": "decision", "cluster": "lab",
            "workload": "growth/release-notes", "since": "2026-11-20T07:00:03Z",
            "what": "release-notes ends close to its memory limit.",
            "meanwhile": "Runs continue at 2Gi.",
            "asked": {
                "id": "20261120t070003-release-notes-memory", "owner": "growth",
                "question": "release-notes ends close to its memory limit. Raise it?",
                "options": [
                    { "id": "raise", "summary": "Raise it to 3Gi.", "cost": "1Gi more of growth's share." },
                    { "id": "keep", "summary": "Keep it.", "cost": "Runs may end out of memory." },
                ],
            },
        },
        {
            "key": "draft/growth/triage/2026-11-23T09:00:00Z", "kind": "draft", "cluster": "lab",
            "workload": "growth/triage", "since": "2026-11-23T09:00:00Z",
            "what": "Its draft period ends on 2026-11-26.",
        },
    ]))
    .unwrap();
    let mut proposed = view(
        "growth/weekly-digest",
        WorkloadState::Proposed,
        "Tenir drafted it in #15; nobody has accepted it",
    );
    proposed.change = Some(15);
    proposed.card = [
        ("Runs", "ghcr.io/acme/weekly-digest:1 as a task, on demand"),
        ("Keeps true", "no finish time yet · no scenarios yet, so it runs as a draft for 72h unless you add some"),
        ("May reach", "api.github.com · nothing else"),
        ("May use", "500m CPU, 1Gi per run, 1 at once, from the growth allocation"),
        ("Asks you first", "a new image, model, tool, host or repository"),
        ("While a decision is open", "keep the last accepted version running"),
        ("Not covered", "what it produces beyond your scenarios · token spend, which is not capped"),
        ("Still to prove", "scenarios in the sandbox · the finish time, measured once"),
        ("Needs ops", "a new team: growth places its first workload"),
        ("Runs on", "AX task · Agent Substrate · gVisor"),
    ]
    .iter()
    .map(|(label, value)| CardLine {
        label: (*label).into(),
        value: (*value).into(),
    })
    .collect();
    Views {
        matters,
        slack: None,
        console: None,
        workloads: vec![
            view(
                "claims/intake",
                WorkloadState::Unmet,
                "its last run, intake-29421000: ended out of memory <script>alert(1)</script>",
            ),
            view(
                "growth/release-notes",
                WorkloadState::Kept,
                "its scenarios passed at 222222222222: weekly: 4 of 5 runs passed, 4 needed",
            ),
            view(
                "growth/triage",
                WorkloadState::Draft,
                "accepted without scenarios: it runs on best effort and expires unless its owner adds scenarios",
            ),
            proposed,
            view(
                "growth/old-digest",
                WorkloadState::Retired,
                "its file is gone from the record; Tenir is taking it off the cluster",
            ),
        ],
        components: vec![
            ComponentView {
                name: "agent-substrate".into(),
                version: "v1.0.1".into(),
                reason: "Tasks run in gVisor sandboxes on Agent Substrate.".into(),
                workloads: vec!["growth/release-notes".into()],
                pin: None,
                changing: None,
            },
            ComponentView {
                name: "ax".into(),
                version: "28c414720e32".into(),
                reason: "Tasks are AX tasks.".into(),
                workloads: vec!["growth/release-notes".into()],
                pin: Some("28c414720e32 until 2026-12-31".into()),
                changing: Some("upgrade to c6299c34b8fc, at its step server".into()),
            },
        ],
        moves: Vec::new(),
        decisions: serde_json::from_value(json!([
            { "form": "change", "change": 16, "title": "Place growth/weekly-digest on lab", "waits_for": "waits for approval from ops (avery): authority.team is ask", "kind": "a new team" },
        ]))
        .unwrap(),
        blocked: vec!["ax stays at 68877621f9e2 by the charter's pin until 2027-01-31".into()],
        changes: vec![ChangeLine {
            number: 16,
            title: "Place growth/weekly-digest on lab".into(),
            author: "tenir[bot]".into(),
            gate: "waits for approval from ops (avery)".into(),
            gate_run: None,
        }],
        changelog: vec![ChangelogLine {
            id: "20261120t070003-build".into(),
            summary: "Build the sandbox platform".into(),
            opened_at: "2026-11-20T07:00:03Z".into(),
            outcome: None,
        }],
    }
}

/// The runs of the fixture's workloads: 34 of release-notes, one of them
/// failed; one failed run of intake; none of triage.
pub fn runs() -> Arc<StandinRuns> {
    let runs = StandinRuns::default();
    let mut notes = Vec::new();
    for n in (0..34).rev() {
        let at = jiff::Timestamp::from_second(1_795_158_000 - (33 - n) * 86_400)
            .unwrap()
            .to_string();
        notes.push(ended(
            &format!("release-notes-{}", 29_400_000 + n),
            &at,
            n == 30,
            "writing the release notes\ndone\n",
        ));
    }
    runs.by
        .lock()
        .unwrap()
        .insert("growth/release-notes".into(), notes);
    runs.by.lock().unwrap().insert(
        "claims/intake".into(),
        vec![ended(
            "intake-29421000",
            "2026-11-21T06:30:00Z",
            true,
            &format!("sorting the claims\n{}out of memory\n", planted()),
        )],
    );
    Arc::new(runs)
}

/// The stand-in keeper's address: the keeper's own endpoints over the
/// fixture record and the views, with these runs.
pub async fn serve(runs: Arc<StandinRuns>, views: Views, status: Status) -> String {
    serve_with(runs, views, status, record(), Vec::new()).await
}

/// As [`serve`], with these changes that people closed without a merge.
pub async fn serve_closed(
    runs: Arc<StandinRuns>,
    views: Views,
    status: Status,
    closed: Vec<tenir_keeper::branch::ClosedLine>,
) -> String {
    serve_with(runs, views, status, record(), closed).await
}

/// As [`serve`], with the keeper's endpoints for what people ask for
/// preparing changes on `host`.
pub async fn serve_preparing(
    runs: Arc<StandinRuns>,
    views: Views,
    status: Status,
    host: tenir_githost::local::LocalHost,
) -> String {
    warm();
    let shared = Shared::new("lab");
    shared.record_snapshot(Arc::new(record())).await;
    shared.record_views(views).await;
    shared.record(status).await;
    let callers = Callers::new(None, Some(KEEPER_TOKEN));
    let desk = Arc::new(tenir_keeper::asked::Desk {
        host,
        shared: shared.clone(),
        record_url: Some("https://github.com/acme/record".into()),
        callers: callers.clone(),
    });
    let app = tenir_keeper::r#loop::app_with(shared, Some(runs), callers)
        .merge(tenir_keeper::asked::router(desk));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{address}")
}

/// As [`serve`], over another record tree, with the keeper idle.
pub async fn serve_record(runs: Arc<StandinRuns>, views: Views, tree: &str) -> String {
    serve_with(runs, views, idle(), record_of(tree), Vec::new()).await
}

/// The same over a record that a test made.
pub async fn serve_snapshot(runs: Arc<StandinRuns>, views: Views, record: Snapshot) -> String {
    serve_with(runs, views, idle(), record, Vec::new()).await
}

/// The filter reads its rules on its first use, and compiles each rule's
/// regex when a text first names one of its keywords. Both happen here,
/// once, for every planted secret, before any page waits on the filter: a
/// page that filters the planted secrets would otherwise compile their
/// rules within the console's patience, which a debug build on CI does not
/// keep.
fn warm() {
    static WARM: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    WARM.get_or_init(|| {
        for (before, secret) in secrets() {
            tenir_secrets::filter(&format!("{before}{secret}"));
        }
    });
}

async fn serve_with(
    runs: Arc<StandinRuns>,
    views: Views,
    status: Status,
    record: Snapshot,
    closed: Vec<tenir_keeper::branch::ClosedLine>,
) -> String {
    warm();
    let shared = Shared::new("lab");
    shared.record_snapshot(Arc::new(record)).await;
    shared.record_views(views).await;
    shared.record(status).await;
    shared.record_closed(closed).await;
    let app =
        tenir_keeper::r#loop::app_with(shared, Some(runs), Callers::new(None, Some(KEEPER_TOKEN)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{address}")
}

/// The keeper's last tick: idle.
pub fn idle() -> Status {
    Status::Idle {
        revision: "3f9c2e1d".into(),
    }
}
