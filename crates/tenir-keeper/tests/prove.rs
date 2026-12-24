// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper proves a placed workload with its scenarios once for each
//! wrapped image: the evidence is a change that holds only the changelog
//! entry, which the gate lets Tenir merge alone.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use tempfile::TempDir;
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine};
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate, GitHost};
use tenir_keeper::checks::scenario::{ScenarioOutcome, ScenarioPlan, ScenarioRun, Scenarios};
use tenir_keeper::run::RunResult;
use tenir_keeper::{GitDir, Keeper, NoChecks, Status};
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, render};
use tenir_record::changelog::{Outcome, StepResult};
use tenir_record::values::Timestamp;
use tenir_record::{Name, Snapshot};

/// An engine that has applied every revision.
struct Applies;

impl GitOpsEngine for Applies {
    async fn applied(&self, _: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        Ok(Applied {
            revision: Some(revision.to_owned()),
            synced: true,
            healthy: true,
            message: None,
        })
    }
}

/// The gate as `tenir verify` runs it.
fn gate() -> Box<GateFn> {
    Box::new(|input| {
        let packs = Index::builtin().unwrap();
        let asked = tenir_packs::gate::Asked {
            actor: input.actor,
            pushers: Some(input.pushers),
            approvals: input.approvals,
            now: tenir_keeper::now(),
        };
        let report = match tenir_packs::gate::judge(
            input.repository,
            &input.base.0,
            &input.head.0,
            asked,
            &packs,
            &|_, _| Vec::new(),
        ) {
            Ok(report) => report,
            Err(summary) => return Gate::Failed { summary },
        };
        if report.passed {
            Gate::Passed
        } else {
            Gate::Failed {
                summary: report.to_text(),
            }
        }
    })
}

/// The built tree with `growth/notes` accepted and placed, with two
/// scenarios, and its tree rendered.
fn base() -> Files {
    base_with(false, "")
}

/// As [`base`], with `growth/notes` run on a schedule when `scheduled`, and
/// `extra` at the end of its workload file.
fn base_with(scheduled: bool, extra: &str) -> Files {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(relative, std::fs::read(&path).unwrap());
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/built");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files.retain(|path, _| !path.starts_with("workloads/"));
    let original = format!("docker.io/library/python@sha256:{}", "c".repeat(64));
    let wrapped = format!(
        "ghcr.io/acme/agents/python:wrap-1-2@sha256:{}",
        "d".repeat(64)
    );
    let mut platform = String::from_utf8(files["platform/lab/platform.yaml"].clone()).unwrap();
    platform.push_str(&format!(
        "workloads:\n  - workload: growth/notes\n    image: {wrapped}\n    original: {original}\n    command: [python3]\n{}    finishWithin: 5m\n    allocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\n    reach: {{ hosts: [api.github.com] }}\n",
        if scheduled { "    schedule: \"0 6 * * *\"\n" } else { "" }
    ));
    files.insert("platform/lab/platform.yaml".into(), platform.into_bytes());
    for (path, text) in [
        (
            "workloads/growth/notes/workload.yaml",
            format!(
                "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: {original}\nrun: {{ finishWithin: 5m{} }}\nreach: {{ hosts: [api.github.com] }}\nallocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\npass: 2 of 2\n{extra}",
                if scheduled {
                    ", schedule: \"0 6 * * *\""
                } else {
                    ""
                }
            ),
        ),
        (
            "workloads/growth/notes/scenarios/writes-notes/scenario.yaml",
            "kind: Scenario\nversion: v1alpha1\ngoal: Write the release notes\ncheck: { exitCode: 0 }\n".into(),
        ),
        (
            "workloads/growth/notes/scenarios/exits-three/scenario.yaml",
            "kind: Scenario\nversion: v1alpha1\ngoal: Fail on purpose\nruns: 1\ncheck: { exitCode: 3 }\n".into(),
        ),
    ] {
        files.insert(path.into(), text.into_bytes());
    }
    files.retain(|path, _| {
        !(path.starts_with("platform/lab/") && path != "platform/lab/platform.yaml")
    });
    let (record, errors) = Snapshot::from_files(files.clone());
    assert!(errors.is_empty(), "{errors:#?}");
    let tree = render(
        &record,
        &Name::new("lab").unwrap(),
        &Index::builtin().unwrap(),
        &ArgoCd,
    )
    .unwrap();
    for (path, bytes) in tree.files {
        files.insert(path.to_string(), bytes);
    }
    files.into_iter().map(|(k, v)| (k, Some(v))).collect()
}

/// Every run of `writes-notes` passes and every other run fails.
#[derive(Default)]
struct Stand {
    ran: Mutex<Vec<String>>,
}

impl Scenarios for Stand {
    fn run<'a>(
        &'a self,
        plan: &'a ScenarioPlan,
    ) -> Pin<Box<dyn Future<Output = ScenarioOutcome> + Send + 'a>> {
        Box::pin(async move {
            self.ran.lock().unwrap().push(plan.scenario.to_string());
            let passes = plan.scenario.as_str() == "writes-notes";
            // The keeper's clock: a run ends no earlier than the entry it proves.
            let at = tenir_keeper::now();
            let runs = (0..plan.runs)
                .map(|n| ScenarioRun {
                    result: serde_json::from_value::<RunResult>(serde_json::json!({
                        "workload": "growth/notes", "run": format!("20261120t07000{n}-7f3a"),
                        "outcome": "exited", "exitCode": 0, "exitCodeFrom": "the log",
                        "readyAfterSeconds": 1.0, "ranForSeconds": 2.0, "cpuSeconds": 0.1,
                        "peakMemoryBytes": 1, "usageComplete": true, "refusedHosts": [],
                        "scenario": plan.scenario.as_str(), "logTail": "",
                    }))
                    .unwrap(),
                    passed: passes,
                    evidence: format!("the agent exited with 0 for {}", plan.scenario),
                    at,
                })
                .collect();
            ScenarioOutcome {
                scenario: plan.scenario.clone(),
                runs,
                required: plan.required,
                started: at,
                finished: at,
                failed: None,
            }
        })
    }
}

#[tokio::test]
async fn a_placed_workload_is_proven_once_for_its_image() {
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &base(), "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let stand = Arc::new(Stand::default());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    );
    let inputs = keeper.inputs.clone();
    let keeper = keeper
        .with(Applies, NoChecks, inputs)
        .with_scenarios(stand.clone());

    let opened = keeper.tick().await;
    let Status::Opened { change, title } = &opened else {
        panic!("{opened:?}");
    };
    assert_eq!(title, "growth/notes fails its scenarios on lab");
    assert_eq!(*stand.ran.lock().unwrap(), ["exits-three", "writes-notes"]);
    let merged = keeper.tick().await;
    assert!(
        matches!(&merged, Status::Merged { change: c, .. } if c == change),
        "Tenir writes the changelog alone: {merged:?}"
    );

    let head = keeper.host.head().await.unwrap();
    let (record, errors) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let ((_, id), entry) = record
        .changelog
        .iter()
        .find(|(_, e)| e.summary == "Prove growth/notes with its scenarios")
        .expect("the proof's entry");
    assert_eq!(
        id.as_str(),
        format!("prove-growth-notes-{}", "d".repeat(12))
    );
    assert_eq!(entry.outcome, Some(Outcome::Failed));
    let results: Vec<_> = entry
        .steps
        .iter()
        .map(|s| (s.id.as_str(), s.result, s.checks.len()))
        .collect();
    assert_eq!(
        results,
        [
            ("exits-three", Some(StepResult::Failed), 1),
            ("writes-notes", Some(StepResult::Passed), 2),
        ]
    );

    // Proven for this image: the keeper has nothing more to do.
    let idle = keeper.tick().await;
    assert!(matches!(idle, Status::Idle { .. }), "{idle:?}");
    assert_eq!(stand.ran.lock().unwrap().len(), 2);
}

/// A keeper that proves `growth/notes` with `Stand`, in a record under `dir`.
fn proving(dir: &TempDir) -> (Keeper<LocalHost, GitDir, Applies, NoChecks>, Arc<Stand>) {
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &base(), "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let stand = Arc::new(Stand::default());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    );
    let inputs = keeper.inputs.clone();
    let keeper = keeper
        .with(Applies, NoChecks, inputs)
        .with_scenarios(stand.clone());
    (keeper, stand)
}

/// The minutes of the record's workflows run out while a proof waits, and a
/// person's change with it. What the keeper reports of both is why, in
/// GitHub's words, and never that they wait for the gate; the proof merges
/// once the gate runs again.
#[tokio::test]
async fn a_proof_the_gate_does_not_judge_says_why_until_it_does() {
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &base(), "tenir[bot]", identity, gate())
        .unwrap()
        .judging_on_runs();
    let source = GitDir(host.repository().to_owned());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    );
    let inputs = keeper.inputs.clone();
    let keeper = keeper
        .with(Applies, NoChecks, inputs)
        .with_scenarios(Arc::new(Stand::default()));
    let why = "The job was not started because your spending limit needs to be increased";
    keeper
        .host
        .gate_stands_still(Some(tenir_githost::gate_run::GateRun::NeverStarted {
            why: Some(why.into()),
            url: "https://github.com/acme/record/actions/runs/1".into(),
        }));
    let opened = keeper.tick().await;
    let Status::Opened { change, .. } = opened else {
        panic!("{opened:?}");
    };
    let person_s = keeper
        .host
        .open_change_as(
            tenir_githost::NewChange {
                branch: "decide/x/alice".into(),
                title: "Decide x: keep".into(),
                body: String::new(),
                files: [("notes.md".to_owned(), Some(b"kept".to_vec()))].into(),
            },
            "alice",
        )
        .unwrap();
    let waiting = keeper.tick().await;
    assert!(matches!(waiting, Status::Waiting { .. }), "{waiting:?}");
    let views = keeper.last_views().unwrap();
    for number in [change, person_s.number] {
        let line = views.changes.iter().find(|c| c.number == number).unwrap();
        let said = line.gate_run.as_deref().expect("why no verdict comes");
        assert!(
            said.starts_with(&format!(
                "the gate's run never started. GitHub says: \"{}\". That is to be put right on GitHub, not in Tenir. Tenir asks for another run by itself, next at ",
                why
            )),
            "{said}"
        );
    }
    let notes = |views: &tenir_keeper::state::Views| {
        views
            .workloads
            .iter()
            .find(|w| w.workload == "growth/notes")
            .unwrap()
            .because
            .clone()
    };
    let because = notes(&views);
    assert!(
        because.contains(&format!(
            "and its proof waits in #{change}, and the gate's run never started"
        )),
        "{because}"
    );
    assert!(!because.contains("for the gate"), "{because}");
    // Nobody's approval would move them.
    assert!(views.decisions.is_empty(), "{:?}", views.decisions);

    keeper.host.gate_stands_still(None);
    keeper
        .host
        .run_gate(&tenir_githost::ChangeRef {
            number: change,
            branch: String::new(),
        })
        .await
        .unwrap();
    let merged = keeper.tick().await;
    assert!(
        matches!(&merged, Status::Merged { change: c, .. } if *c == change),
        "{merged:?}"
    );
    keeper.tick().await;
    let views = keeper.last_views().unwrap();
    assert!(views.changes.iter().all(|c| c.gate_run.is_none()));
    assert!(
        notes(&views).starts_with("its scenarios failed"),
        "{}",
        notes(&views)
    );
}

/// Passes each scenario once it may: until then its runs go on.
#[derive(Default)]
struct Slow {
    stand: Stand,
    may_end: tokio::sync::Notify,
    stopped: Arc<Mutex<u32>>,
}

impl Scenarios for Slow {
    fn run<'a>(
        &'a self,
        plan: &'a ScenarioPlan,
    ) -> Pin<Box<dyn Future<Output = ScenarioOutcome> + Send + 'a>> {
        /// Counts the runs that were stopped or that ended.
        struct Ended(Arc<Mutex<u32>>);
        impl Drop for Ended {
            fn drop(&mut self) {
                *self.0.lock().unwrap() += 1;
            }
        }
        Box::pin(async move {
            let _ended = Ended(self.stopped.clone());
            self.may_end.notified().await;
            self.stand.run(plan).await
        })
    }
}

/// A proof that takes long does not hold the keeper's tick: each tick ends
/// and says how it goes, the proof runs once, and its evidence is written
/// when it has ended.
#[tokio::test]
async fn a_long_proof_runs_beside_the_ticks() {
    let dir = TempDir::new().unwrap();
    let (keeper, _) = proving(&dir);
    let slow = Arc::new(Slow::default());
    let mut keeper = keeper.with_scenarios(slow.clone());
    keeper.proofs.wait = std::time::Duration::from_millis(50);
    for _ in 0..3 {
        let status = keeper.tick().await;
        let Status::Proving { workload, why } = &status else {
            panic!("{status:?}");
        };
        assert_eq!(workload, "growth/notes");
        assert!(
            why.starts_with("its scenario exits-three runs; the proof has taken "),
            "{why}"
        );
    }
    slow.may_end.notify_one();
    let status = loop {
        let status = keeper.tick().await;
        match &status {
            Status::Proving { why, .. } if why.contains("writes-notes") => {
                slow.may_end.notify_one();
            }
            Status::Proving { .. } => {}
            _ => break status,
        }
    };
    assert!(matches!(status, Status::Opened { .. }), "{status:?}");
    assert_eq!(
        *slow.stand.ran.lock().unwrap(),
        ["exits-three", "writes-notes"],
        "each scenario ran once"
    );
}

/// A pull request waits for its verdict also while a proof runs: how the
/// gate's run on it stands is read, said and asked for all the same.
#[tokio::test]
async fn a_long_proof_does_not_hide_that_the_gate_judges_nothing() {
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &base(), "tenir[bot]", identity, gate())
        .unwrap()
        .judging_on_runs();
    let source = GitDir(host.repository().to_owned());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    );
    let inputs = keeper.inputs.clone();
    let mut keeper = keeper
        .with(Applies, NoChecks, inputs)
        .with_scenarios(Arc::new(Slow::default()));
    keeper.proofs.wait = std::time::Duration::from_millis(50);
    assert!(matches!(keeper.tick().await, Status::Proving { .. }));
    keeper
        .host
        .gate_stands_still(Some(tenir_githost::gate_run::GateRun::NoRun));
    let opened = keeper
        .host
        .open_change_as(
            tenir_githost::NewChange {
                branch: "decide/x/alice".into(),
                title: "Decide x: keep".into(),
                body: String::new(),
                files: [("notes.md".to_owned(), Some(b"kept".to_vec()))].into(),
            },
            "alice",
        )
        .unwrap();
    assert!(matches!(keeper.tick().await, Status::Proving { .. }));
    let changes = keeper.last_changes().expect("the pull requests were read");
    let line = changes.iter().find(|c| c.number == opened.number).unwrap();
    assert!(
        line.gate_run
            .as_deref()
            .is_some_and(|said| said.starts_with("GitHub started no run of the gate for it")),
        "{line:?}"
    );
}

/// A keeper that no longer leads stops its proof, and makes it again once
/// it leads.
#[tokio::test]
async fn a_proof_stops_with_the_keeper_s_lead() {
    let dir = TempDir::new().unwrap();
    let (keeper, _) = proving(&dir);
    let slow = Arc::new(Slow::default());
    let mut keeper = keeper.with_scenarios(slow.clone());
    keeper.proofs.wait = std::time::Duration::from_millis(50);
    let status = keeper.tick().await;
    assert!(matches!(status, Status::Proving { .. }), "{status:?}");
    keeper.stop_proof().await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert_eq!(*slow.stopped.lock().unwrap(), 1, "the run stopped");
    let status = keeper.tick().await;
    assert!(matches!(status, Status::Proving { .. }), "{status:?}");
}

/// Never ends.
struct Stuck;

impl Scenarios for Stuck {
    fn run<'a>(
        &'a self,
        _: &'a ScenarioPlan,
    ) -> Pin<Box<dyn Future<Output = ScenarioOutcome> + Send + 'a>> {
        Box::pin(std::future::pending())
    }
}

/// A scenario whose runs never end is stopped at its limit, and its
/// evidence and its workload's state say why.
#[tokio::test]
async fn a_proof_that_never_ends_fails_at_its_limit() {
    let dir = TempDir::new().unwrap();
    let (keeper, _) = proving(&dir);
    let mut keeper = keeper.with_scenarios(Arc::new(Stuck));
    keeper.proofs.wait = std::time::Duration::from_millis(50);
    let status = keeper.tick().await;
    assert!(matches!(status, Status::Proving { .. }), "{status:?}");
    // The two scenarios' limits pass.
    tokio::time::pause();
    for _ in 0..2 {
        tokio::time::advance(std::time::Duration::from_secs(24 * 60 * 60)).await;
        tokio::task::yield_now().await;
    }
    tokio::time::resume();
    let status = keeper.tick().await;
    let Status::Opened { title, .. } = &status else {
        panic!("{status:?}");
    };
    assert_eq!(title, "growth/notes fails its scenarios on lab");
    let merged = keeper.tick().await;
    assert!(matches!(merged, Status::Merged { .. }), "{merged:?}");
    let head = keeper.host.head().await.unwrap();
    let (record, errors) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let views = tenir_keeper::state::workload_views(&record, &Name::new("lab").unwrap(), &[], &[]);
    let notes = views.iter().find(|v| v.workload == "growth/notes").unwrap();
    assert!(
        notes.because.contains("its runs did not end within ")
            && notes.because.contains("so Tenir stopped them"),
        "{}",
        notes.because
    );
}

/// Takes a merged change off main, as a person's `git revert` of its merge
/// does, pushed to main: the record is then as a reset of main to before
/// the change leaves it.
fn revert_on_main(bare: &Path, revision: &str) {
    let work = TempDir::new().unwrap();
    let run = |dir: &Path, args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    run(work.path(), &["clone", "-q", bare.to_str().unwrap(), "w"]);
    let w = work.path().join("w");
    let parents = run(&w, &["rev-list", "--parents", "-n", "1", revision]);
    let mut args = vec![
        "-c",
        "user.name=someone",
        "-c",
        "user.email=someone@example.test",
        "revert",
        "--no-edit",
    ];
    if parents.split_whitespace().count() > 2 {
        args.extend(["-m", "1"]);
    }
    args.push(revision);
    run(&w, &args);
    run(&w, &["push", "-q", "origin", "HEAD:main"]);
}

/// A proof merged, then taken off main, since main was reset or the proof
/// reverted, is made again in a new pull request: the merged pull request
/// on its branch is not a proof the record holds.
#[tokio::test]
async fn a_proof_taken_off_main_after_its_merge_is_made_again() {
    let dir = TempDir::new().unwrap();
    let (keeper, stand) = proving(&dir);
    let opened = keeper.tick().await;
    let Status::Opened { change: first, .. } = opened else {
        panic!("{opened:?}");
    };
    let merged = keeper.tick().await;
    let Status::Merged { change, revision } = &merged else {
        panic!("{merged:?}");
    };
    assert_eq!(*change, first);
    revert_on_main(keeper.host.repository(), revision);

    let again = keeper.tick().await;
    let Status::Opened {
        change: second,
        title,
    } = &again
    else {
        panic!("proven again: {again:?}");
    };
    assert_ne!(*second, first, "in a new pull request");
    assert_eq!(title, "growth/notes fails its scenarios on lab");
    assert_eq!(
        stand.ran.lock().unwrap().len(),
        4,
        "its scenarios ran again"
    );
    let merged = keeper.tick().await;
    assert!(
        matches!(&merged, Status::Merged { change, .. } if change == second),
        "{merged:?}"
    );
    let idle = keeper.tick().await;
    assert!(matches!(idle, Status::Idle { .. }), "{idle:?}");
}

/// A proof's pull request that a person closed stays closed: the keeper
/// neither opens it again nor runs the scenarios again.
#[tokio::test]
async fn a_proof_a_person_closed_stays_closed() {
    let dir = TempDir::new().unwrap();
    let (keeper, stand) = proving(&dir);
    let opened = keeper.tick().await;
    let Status::Opened { change, .. } = opened else {
        panic!("{opened:?}");
    };
    let branch = format!("tenir/prove/growth/notes-{}", "d".repeat(12));
    let found = keeper.host.find_change(&branch).await.unwrap().unwrap();
    assert_eq!(found.change.number, change);
    keeper.host.close(&found.change).unwrap();
    for _ in 0..3 {
        let status = keeper.tick().await;
        assert!(
            !matches!(status, Status::Failed { .. } | Status::Opened { .. }),
            "{status:?}"
        );
    }
    assert_eq!(stand.ran.lock().unwrap().len(), 2, "not run again");
    let again = keeper.host.find_change(&branch).await.unwrap().unwrap();
    assert_eq!(again.change.number, change, "not opened again");
}

/// A person's pull request on the branch a proof would use is theirs:
/// Tenir does not merge it.
#[tokio::test]
async fn a_person_s_pull_request_on_a_proof_s_branch_is_not_merged() {
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(
        dir.path(),
        &base(),
        "tenir[bot]",
        identity,
        Box::new(|_| Gate::Passed),
    )
    .unwrap();
    let theirs = host
        .open_change_as(
            tenir_githost::NewChange {
                branch: format!("tenir/prove/growth/notes-{}", "d".repeat(12)),
                title: "alice's change".into(),
                body: String::new(),
                files: [("notes.txt".to_owned(), Some(b"mine\n".to_vec()))].into(),
            },
            "alice",
        )
        .unwrap();
    let source = GitDir(host.repository().to_owned());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    );
    let inputs = keeper.inputs.clone();
    let keeper = keeper
        .with(Applies, NoChecks, inputs)
        .with_scenarios(Arc::new(Stand::default()));
    for _ in 0..2 {
        let status = keeper.tick().await;
        assert!(
            !matches!(&status, Status::Merged { change, .. } if *change == theirs.number),
            "{status:?}"
        );
    }
    let state = keeper.host.change(&theirs).await.unwrap().state;
    assert_eq!(state, tenir_githost::State::Open);
}

/// A workload is still proven while a decision holds a change of the
/// platform back, and nothing changes the platform's files meanwhile.
#[tokio::test]
async fn a_workload_is_proven_while_a_decision_holds_the_platform_back() {
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    // tenir-workers' removal failed its pool step, and ops have not
    // answered yet.
    let mut files = base();
    let path = "platform/lab/platform.yaml".to_owned();
    let platform = String::from_utf8(files[&path].clone().unwrap()).unwrap();
    let reason = "    reason: The accepted workloads' runs, and AX's canary task.\n";
    assert!(platform.contains(reason));
    let platform = platform.replacen(
        reason,
        &format!(
            "{reason}    change: {{ phase: remove, step: pool, entry: remove-tenir-workers-v1-0-1, from: {} }}\n",
            "a".repeat(40)
        ),
        1,
    );
    files.insert(path, Some(platform.into_bytes()));
    files.insert(
        "decisions/20261121t080000-remove-tenir-workers-pool.yaml".into(),
        Some(
            "kind: Decision\nversion: v1alpha1\ncluster: lab\nowner: ops\ncause: check/tenir-workers/v1.0.1/pool\nquestion: The pool step of tenir-workers v1.0.1 failed its checks.\noptions:\n  - { id: retry, summary: Try the step again., cost: None. }\n  - { id: leave, summary: Keep it for now., cost: It goes on taking the cluster's resources. }\nfallback: tenir-workers stays as it is.\nopenedAt: 2026-11-21T08:00:00Z\n"
                .as_bytes()
                .to_vec(),
        ),
    );
    let (record, errors) = Snapshot::from_files(
        files
            .iter()
            .filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v)))
            .collect(),
    );
    assert!(errors.is_empty(), "{errors:#?}");
    let tree = render(
        &record,
        &Name::new("lab").unwrap(),
        &Index::builtin().unwrap(),
        &ArgoCd,
    )
    .unwrap();
    files.retain(|p, _| !(p.starts_with("platform/lab/") && p != "platform/lab/platform.yaml"));
    for (path, bytes) in tree.files {
        files.insert(path.to_string(), Some(bytes));
    }
    let host = LocalHost::create(dir.path(), &files, "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let stand = Arc::new(Stand::default());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    );
    let inputs = keeper.inputs.clone();
    let keeper = keeper
        .with(Applies, NoChecks, inputs)
        .with_scenarios(stand.clone());
    let proven = keeper.tick().await;
    assert!(
        matches!(&proven, Status::Opened { title, .. } if title == "growth/notes fails its scenarios on lab"),
        "{proven:?}"
    );
    assert!(matches!(keeper.tick().await, Status::Merged { .. }));
    let after = keeper.tick().await;
    assert!(
        matches!(&after, Status::HeldBack { component } if component == "tenir-workers"),
        "the platform still waits for ops: {after:?}"
    );
    assert!(
        keeper.host.all_open_changes().await.unwrap().is_empty(),
        "and nothing else opened"
    );
}

/// Has applied every revision to `system/`, and none to `apps/`.
struct AppsBehind;

impl GitOpsEngine for AppsBehind {
    async fn applied(&self, app: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        let applied = app.name != "tenir-apps";
        Ok(Applied {
            revision: Some(revision.to_owned()),
            synced: applied,
            healthy: applied,
            message: (!applied).then(|| format!("{} is OutOfSync", app.name)),
        })
    }
}

/// A proof runs against the workload as the record placed it, so it waits
/// for the application that applies `apps/` too.
#[tokio::test]
async fn a_proof_waits_for_the_workloads_application() {
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &base(), "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let stand = Arc::new(Stand::default());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    );
    let inputs = keeper.inputs.clone();
    let keeper = keeper
        .with(AppsBehind, NoChecks, inputs)
        .with_scenarios(stand.clone());
    let waiting = keeper.tick().await;
    assert!(
        matches!(&waiting, Status::Applying { why, .. } if why.contains("tenir-apps")),
        "{waiting:?}"
    );
    assert!(stand.ran.lock().unwrap().is_empty(), "no scenario ran");
}

/// Reports a created gateway on its first sync only.
struct AxOnce(Mutex<bool>);

impl tenir_keeper::ax_sync::AxSync for AxOnce {
    fn sync<'a>(
        &'a self,
        _: &'a Snapshot,
        _: &'a Name,
    ) -> Pin<Box<dyn Future<Output = tenir_keeper::ax_sync::Synced> + Send + 'a>> {
        Box::pin(async move {
            let mut first = self.0.lock().unwrap();
            let ensured = if *first {
                vec!["gateway growth/notes".to_owned()]
            } else {
                Vec::new()
            };
            *first = false;
            tenir_keeper::ax_sync::Synced {
                ensured,
                ..Default::default()
            }
        })
    }
}

#[tokio::test]
async fn a_proof_waits_for_the_engine_and_for_ax_to_take_its_objects_up() {
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &base(), "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let stand = Arc::new(Stand::default());
    // Without an engine that applied the head, nothing runs.
    let unapplied = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source.clone(),
        Index::builtin().unwrap(),
    )
    .with_scenarios(stand.clone());
    let waiting = unapplied.tick().await;
    assert!(
        matches!(&waiting, Status::Applying { why, .. } if why.contains("no GitOps engine")),
        "{waiting:?}"
    );
    assert!(stand.ran.lock().unwrap().is_empty());

    let host = unapplied.host;
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    );
    let inputs = keeper.inputs.clone();
    let keeper = keeper
        .with(Applies, NoChecks, inputs)
        .with_ax(Arc::new(AxOnce(Mutex::new(true))))
        .with_scenarios(stand.clone());
    let settling = keeper.tick().await;
    assert!(
        matches!(&settling, Status::Applying { why, .. } if why.contains("AX's objects changed")),
        "{settling:?}"
    );
    assert!(stand.ran.lock().unwrap().is_empty());
    let opened = keeper.tick().await;
    assert!(matches!(opened, Status::Opened { .. }), "{opened:?}");
    assert_eq!(stand.ran.lock().unwrap().len(), 2);
}

/// Gives the runs it was last given.
struct Runs(Mutex<Vec<tenir_keeper::checks::run::RunCheck>>);

impl tenir_keeper::checks::run::RunChecks for Runs {
    fn latest<'a>(
        &'a self,
        _: &'a [tenir_record::platform::Placed],
    ) -> Pin<Box<dyn Future<Output = Vec<tenir_keeper::checks::run::RunCheck>> + Send + 'a>> {
        Box::pin(async move { self.0.lock().unwrap().clone() })
    }
}

#[tokio::test]
async fn a_workload_moves_between_kept_and_unmet_once_for_each_cause() {
    use tenir_keeper::checks::run::{Cause, Finding, RunCheck};
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &base(), "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let runs = Arc::new(Runs(Mutex::new(Vec::new())));
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with_run_checks(runs.clone());
    let result: RunResult = serde_json::from_value(serde_json::json!({
        "workload": "growth/notes", "run": "20261120t070003-7f3a", "outcome": "exited",
        "exitCode": 3, "exitCodeFrom": "the log", "readyAfterSeconds": 1.0,
        "ranForSeconds": 2.0, "cpuSeconds": 0.1, "peakMemoryBytes": 1,
        "usageComplete": true, "refusedHosts": [], "scenario": null, "logTail": "",
    }))
    .unwrap();
    let run = |job: &str, findings: Vec<Finding>| RunCheck {
        workload: tenir_record::values::WorkloadRef::parse("growth/notes").unwrap(),
        job: job.into(),
        result: result.clone(),
        findings,
        started: None,
        task: None,
        last_good: None,
        diagnosis: None,
        before: Vec::new(),
    };
    let finding = |cause, evidence: &str| Finding {
        cause,
        evidence: evidence.into(),
    };
    let moves = |keeper: &Keeper<LocalHost, GitDir>| keeper.last_views().map(|v| v.moves);

    *runs.0.lock().unwrap() = vec![run(
        "notes-1",
        vec![
            finding(Cause::Failed, "it exited with 3"),
            finding(Cause::Refused, "the egress gateway refused it example.com"),
        ],
    )];
    keeper.tick().await;
    assert_eq!(
        moves(&keeper).unwrap(),
        [
            "growth/notes is unmet: its run notes-1: it exited with 3",
            "growth/notes is unmet: its run notes-1: the egress gateway refused it example.com",
        ]
    );
    // The same causes again: no move.
    *runs.0.lock().unwrap() = vec![run(
        "notes-2",
        vec![finding(Cause::Failed, "it exited with 3")],
    )];
    keeper.tick().await;
    assert_eq!(moves(&keeper).unwrap(), Vec::<String>::new());
    *runs.0.lock().unwrap() = vec![run("notes-3", Vec::new())];
    keeper.tick().await;
    assert_eq!(
        moves(&keeper).unwrap(),
        ["growth/notes is kept again: its run notes-3 kept its promise"]
    );
}

/// Counts the runs started.
#[derive(Default)]
struct Starts(Mutex<u32>);

impl tenir_keeper::runs::Runs for Starts {
    fn start<'a>(
        &'a self,
        _: &'a tenir_record::values::WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<String, tenir_keeper::runs::RunsError>> + Send + 'a>>
    {
        Box::pin(async move {
            let mut n = self.0.lock().unwrap();
            *n += 1;
            Ok(format!("notes-again-{n}"))
        })
    }

    fn list<'a>(
        &'a self,
        _: &'a tenir_record::values::WorkloadRef,
    ) -> Pin<
        Box<
            dyn Future<
                    Output = Result<
                        Vec<tenir_keeper::runs::RunSummary>,
                        tenir_keeper::runs::RunsError,
                    >,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async { Ok(Vec::new()) })
    }
}

#[tokio::test]
async fn a_failing_workload_runs_again_twice_and_each_time_is_recorded() {
    use tenir_keeper::checks::run::{Cause, Finding, RunCheck};
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &base(), "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let runs = Arc::new(Runs(Mutex::new(Vec::new())));
    let starts = Arc::new(Starts::default());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with_run_checks(runs.clone())
    .with_runs(starts.clone());
    let result: RunResult = serde_json::from_value(serde_json::json!({
        "workload": "growth/notes", "run": "20261120t070003-7f3a", "outcome": "exited",
        "exitCode": 3, "exitCodeFrom": "the log", "readyAfterSeconds": 1.0,
        "ranForSeconds": 2.0, "cpuSeconds": 0.1, "peakMemoryBytes": 1,
        "usageComplete": true, "refusedHosts": [], "scenario": null, "logTail": "",
    }))
    .unwrap();
    let failing = |job: &str| RunCheck {
        workload: tenir_record::values::WorkloadRef::parse("growth/notes").unwrap(),
        job: job.into(),
        result: result.clone(),
        findings: vec![Finding {
            cause: Cause::Failed,
            evidence: "it exited with 3".into(),
        }],
        started: None,
        task: None,
        last_good: None,
        diagnosis: None,
        before: Vec::new(),
    };
    let mut titles = Vec::new();
    for job in ["notes-1", "notes-again-1", "notes-again-2"] {
        *runs.0.lock().unwrap() = vec![failing(job)];
        // Opens the repair's change, then merges it.
        for _ in 0..2 {
            match keeper.tick().await {
                Status::Opened { title, .. } => titles.push(title),
                Status::Merged { .. } | Status::Idle { .. } => {}
                other => panic!("{other:?}"),
            }
        }
    }
    // After the tries, the failure is the team's to decide.
    assert_eq!(
        titles,
        [
            "Run growth/notes again, 1 of 2",
            "Run growth/notes again, 2 of 2",
            "A decision for team growth: The runs of notes keep failing after 2 more tries: it exited with 3. Where it started: nothing else fails, and nothing changed since its last good run."
        ]
    );
    assert_eq!(*starts.0.lock().unwrap(), 2, "no third run");
    let head = keeper.host.head().await.unwrap();
    let (record, errors) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let repairs: Vec<&str> = record
        .changelog
        .values()
        .filter(|e| e.summary.starts_with("Run growth/notes again"))
        .map(|e| e.reason.as_str())
        .collect();
    assert_eq!(repairs.len(), 2, "each run again is in the changelog");
    assert!(
        repairs
            .iter()
            .all(|r| r.ends_with("broke its promise: it exited with 3"))
    );
}

/// One run killed at its memory limit raises the limit once, however many
/// ticks see that run: it ran with the old limit, not the raised one.
#[tokio::test]
async fn a_run_killed_for_memory_raises_its_limit_once() {
    use tenir_keeper::checks::run::{Cause, Finding, RunCheck};
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &base(), "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let runs = Arc::new(Runs(Mutex::new(Vec::new())));
    let starts = Arc::new(Starts::default());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with_run_checks(runs.clone())
    .with_runs(starts.clone());
    let result: RunResult = serde_json::from_value(serde_json::json!({
        "workload": "growth/notes", "run": "20261120t070003-7f3a", "outcome": "ended",
        "exitCode": null, "exitCodeFrom": "the log", "readyAfterSeconds": 1.0,
        "ranForSeconds": 2.0, "cpuSeconds": 0.1, "peakMemoryBytes": 200 * 1024 * 1024,
        "usageComplete": false, "refusedHosts": [], "scenario": null, "logTail": "",
        "detail": "the task was ended for exceeding its memory limit",
    }))
    .unwrap();
    *runs.0.lock().unwrap() = vec![RunCheck {
        workload: tenir_record::values::WorkloadRef::parse("growth/notes").unwrap(),
        job: "notes-1".into(),
        result,
        findings: vec![Finding {
            cause: Cause::Memory,
            evidence: "it was killed at its 256 MiB limit, at a peak of 200 MiB".into(),
        }],
        started: None,
        task: None,
        last_good: None,
        diagnosis: None,
        before: Vec::new(),
    }];
    let mut titles = Vec::new();
    for _ in 0..8 {
        match keeper.tick().await {
            Status::Opened { title, .. } => titles.push(title),
            Status::Merged { .. } | Status::Idle { .. } => {}
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(
        titles,
        ["Raise growth/notes's memory from 256Mi to 384Mi"],
        "one run, one raise"
    );
    assert_eq!(*starts.0.lock().unwrap(), 0);
    let head = keeper.host.head().await.unwrap();
    let (record, errors) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let placed = record.platforms[&Name::new("lab").unwrap()]
        .workloads
        .iter()
        .find(|p| p.workload.to_string() == "growth/notes")
        .unwrap()
        .allocation
        .memory
        .clone();
    assert_eq!(placed.to_string(), "384Mi");
}

/// A keeper whose workload `growth/notes` keeps failing, ticked until the
/// team's decision about it is on main; and the decision's path.
async fn failing_until_decided(
    dir: &TempDir,
    placed_extra: &str,
) -> (Keeper<LocalHost, GitDir>, Arc<Runs>, Arc<Starts>, String) {
    use tenir_keeper::checks::run::{Cause, Finding, RunCheck};
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let files = base_with(true, placed_extra);
    let host = LocalHost::create(dir.path(), &files, "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let runs = Arc::new(Runs(Mutex::new(Vec::new())));
    let starts = Arc::new(Starts::default());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with_run_checks(runs.clone())
    .with_runs(starts.clone());
    let result: RunResult = serde_json::from_value(serde_json::json!({
        "workload": "growth/notes", "run": "20261120t070003-7f3a", "outcome": "exited",
        "exitCode": 3, "exitCodeFrom": "the log", "readyAfterSeconds": 1.0,
        "ranForSeconds": 2.0, "cpuSeconds": 0.1, "peakMemoryBytes": 1,
        "usageComplete": true, "refusedHosts": [], "scenario": null, "logTail": "",
    }))
    .unwrap();
    for job in ["notes-1", "notes-again-1", "notes-again-2"] {
        *runs.0.lock().unwrap() = vec![RunCheck {
            workload: tenir_record::values::WorkloadRef::parse("growth/notes").unwrap(),
            job: job.into(),
            result: result.clone(),
            findings: vec![Finding {
                cause: Cause::Failed,
                evidence: "it exited with 3".into(),
            }],
            started: None,
            task: None,
            last_good: None,
            diagnosis: None,
            before: Vec::new(),
        }];
        for _ in 0..2 {
            keeper.tick().await;
        }
    }
    let head = keeper.host.head().await.unwrap();
    let (record, _) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    let (id, _) = record
        .decisions
        .iter()
        .find(|(_, d)| d.cause == "run/growth/notes/failing")
        .expect("the team's decision is on main");
    let path = format!("decisions/{id}.yaml");
    (keeper, runs, starts, path)
}

/// Writes the team's answer into a decision on main.
fn answer(bare: &Path, path: &str, option: &str) {
    let text = std::process::Command::new("git")
        .arg("-C")
        .arg(bare)
        .args(["show", &format!("main:{path}")])
        .output()
        .unwrap();
    let text = String::from_utf8(text.stdout).unwrap();
    commit_to_main(
        bare,
        path,
        &format!(
            "{text}answer: {{ option: {option}, by: alice, at: {} }}\n",
            tenir_keeper::now()
        ),
    );
}

/// Opened pull requests' titles over `n` ticks.
async fn opened_over(keeper: &Keeper<LocalHost, GitDir>, n: usize) -> Vec<String> {
    let mut titles = Vec::new();
    for _ in 0..n {
        match keeper.tick().await {
            Status::Opened { title, .. } => titles.push(title),
            Status::Failed { error } => panic!("{error}"),
            _ => {}
        }
    }
    titles
}

fn placed_notes(keeper: &Keeper<LocalHost, GitDir>) -> (tenir_record::platform::Placed, String) {
    let head = std::process::Command::new("git")
        .arg("-C")
        .arg(keeper.host.repository())
        .args(["rev-parse", "main"])
        .output()
        .unwrap();
    let head = String::from_utf8(head.stdout).unwrap();
    let (record, errors) = Snapshot::from_git(keeper.host.repository(), head.trim()).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let placed = record.platforms[&Name::new("lab").unwrap()]
        .workloads
        .iter()
        .find(|p| p.workload.to_string() == "growth/notes")
        .unwrap()
        .clone();
    let cronjob = record
        .files
        .iter()
        .find(|(path, text)| {
            path.starts_with("platform/lab/apps/growth/")
                && String::from_utf8_lossy(text).contains("kind: CronJob")
        })
        .map(|(_, text)| String::from_utf8_lossy(text).into_owned())
        .expect("the workload's CronJob");
    (placed, cronjob)
}

/// An answer settles its cause: the team that keeps a failing workload as
/// it is is not asked again.
#[tokio::test]
async fn an_answer_settles_its_cause() {
    let dir = TempDir::new().unwrap();
    let (keeper, _, starts, path) = failing_until_decided(&dir, "").await;
    answer(keeper.host.repository(), &path, "keep");
    let opened = opened_over(&keeper, 4).await;
    assert!(opened.is_empty(), "no new decision: {opened:?}");
    assert_eq!(*starts.0.lock().unwrap(), 2, "and no more runs");
    let (placed, cronjob) = placed_notes(&keeper);
    assert!(!placed.paused);
    assert!(cronjob.contains("suspend: false"), "{cronjob}");
}

/// Answering pause pauses: the workload's schedule is suspended.
#[tokio::test]
async fn an_answer_to_pause_pauses_the_workload() {
    let dir = TempDir::new().unwrap();
    let (keeper, _, _, path) = failing_until_decided(&dir, "").await;
    answer(keeper.host.repository(), &path, "pause");
    let opened = opened_over(&keeper, 4).await;
    assert_eq!(opened, ["Pause growth/notes on lab"], "{opened:?}");
    let (placed, cronjob) = placed_notes(&keeper);
    assert!(placed.paused, "{placed:?}");
    assert!(cronjob.contains("suspend: true"), "{cronjob}");
}

/// A workload whose `whileOpen` is pause runs nothing while its decision
/// is open, and runs again when its team keeps it.
#[tokio::test]
async fn while_open_pause_pauses_until_the_answer() {
    let dir = TempDir::new().unwrap();
    let (keeper, _, _, path) = failing_until_decided(&dir, "whileOpen: pause\n").await;
    let opened = opened_over(&keeper, 4).await;
    assert_eq!(opened, ["Pause growth/notes on lab"], "{opened:?}");
    assert!(placed_notes(&keeper).0.paused);
    answer(keeper.host.repository(), &path, "keep");
    let opened = opened_over(&keeper, 4).await;
    assert_eq!(opened, ["Resume growth/notes on lab"], "{opened:?}");
    let (placed, cronjob) = placed_notes(&keeper);
    assert!(!placed.paused);
    assert!(cronjob.contains("suspend: false"), "{cronjob}");
}

#[tokio::test]
async fn a_refused_host_opens_one_decision_for_ops_until_a_run_is_not_refused() {
    use tenir_keeper::checks::run::{Cause, Finding, RunCheck};
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &base(), "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let runs = Arc::new(Runs(Mutex::new(Vec::new())));
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with_run_checks(runs.clone())
    .with_runs(Arc::new(Starts::default()));
    let mut result: RunResult = serde_json::from_value(serde_json::json!({
        "workload": "growth/notes", "run": "20261120t070003-7f3a", "outcome": "exited",
        "exitCode": 0, "exitCodeFrom": "the log", "readyAfterSeconds": 1.0,
        "ranForSeconds": 2.0, "cpuSeconds": 0.1, "peakMemoryBytes": 1,
        "usageComplete": true, "refusedHosts": [], "scenario": null, "logTail": "",
    }))
    .unwrap();
    result.refused_hosts = vec!["example.com".into()];
    *runs.0.lock().unwrap() = vec![RunCheck {
        workload: tenir_record::values::WorkloadRef::parse("growth/notes").unwrap(),
        job: "notes-1".into(),
        result,
        findings: vec![Finding {
            cause: Cause::Refused,
            evidence: "the egress gateway refused it example.com".into(),
        }],
        started: None,
        task: None,
        last_good: None,
        diagnosis: None,
        before: Vec::new(),
    }];
    let mut titles = Vec::new();
    for _ in 0..5 {
        if let Status::Opened { title, .. } = keeper.tick().await {
            titles.push(title);
        }
    }
    assert_eq!(
        titles,
        [
            "A decision for ops: notes calls example.com, which growth's reach does not list. Ops can add it to the reach in the charter."
        ]
    );
    let head = keeper.host.head().await.unwrap();
    let (record, errors) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let decision = record
        .decisions
        .values()
        .find(|d| d.cause == "reach/growth/notes")
        .expect("the decision is in the record");
    assert_eq!(
        decision.fallback,
        "Runs continue, and the reach still does not name example.com."
    );
    let views = keeper.last_views().unwrap();
    assert!(
        views.decisions.iter().any(
            |d| matches!(d, tenir_keeper::decisions::Item::Choice { owner, .. } if owner == "ops")
        ),
        "{:#?}",
        views.decisions
    );
    // The next run is refused another host: the decision about the reach
    // is open already, so nothing new is asked.
    let mut next = runs.0.lock().unwrap()[0].clone();
    next.job = "notes-2".into();
    next.result.refused_hosts = vec!["elsewhere.example".into()];
    next.findings[0].evidence = "the egress gateway refused it elsewhere.example".into();
    *runs.0.lock().unwrap() = vec![next.clone()];
    for _ in 0..3 {
        if let Status::Opened { title, .. } = keeper.tick().await {
            panic!("asked again: {title}");
        }
    }

    // Ops add the host and growth names it: a later run is not refused, so
    // the question no longer stands, and Tenir withdraws it, saying why.
    let mut kept = next;
    kept.job = "notes-3".into();
    kept.result.refused_hosts.clear();
    kept.findings.clear();
    kept.started = Some(tenir_record::values::Timestamp::now().to_string());
    *runs.0.lock().unwrap() = vec![kept];
    let mut titles = Vec::new();
    for _ in 0..4 {
        if let Status::Opened { title, .. } = keeper.tick().await {
            titles.push(title);
        }
    }
    let why = "The run notes-3 of growth/notes was not refused a host.";
    assert_eq!(titles, [format!("Withdraw the decision for ops: {why}")]);
    let head = keeper.host.head().await.unwrap();
    let (record, errors) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let decision = record
        .decisions
        .values()
        .find(|d| d.cause == "reach/growth/notes")
        .expect("the decision stays in the record");
    assert!(!decision.is_open());
    assert_eq!(decision.answer, None);
    assert_eq!(
        decision.withdrawn.as_ref().map(|w| w.why.as_str()),
        Some(why)
    );
    for _ in 0..3 {
        if let Status::Opened { title, .. } = keeper.tick().await {
            panic!("nothing more to do: {title}");
        }
    }
}

/// A decision that a person closed without a merge stays closed: its
/// fallback holds, and Tenir neither opens it again nor fails on it.
#[tokio::test]
async fn a_decision_a_person_closed_stays_closed() {
    use tenir_keeper::checks::run::{Cause, Finding, RunCheck};
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &base(), "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let runs = Arc::new(Runs(Mutex::new(Vec::new())));
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with_run_checks(runs.clone())
    .with_runs(Arc::new(Starts::default()));
    let mut result: RunResult = serde_json::from_value(serde_json::json!({
        "workload": "growth/notes", "run": "20261120t070003-7f3a", "outcome": "exited",
        "exitCode": 0, "exitCodeFrom": "the log", "readyAfterSeconds": 1.0,
        "ranForSeconds": 2.0, "cpuSeconds": 0.1, "peakMemoryBytes": 1,
        "usageComplete": true, "refusedHosts": [], "scenario": null, "logTail": "",
    }))
    .unwrap();
    result.refused_hosts = vec!["example.com".into()];
    *runs.0.lock().unwrap() = vec![RunCheck {
        workload: tenir_record::values::WorkloadRef::parse("growth/notes").unwrap(),
        job: "notes-1".into(),
        result,
        findings: vec![Finding {
            cause: Cause::Refused,
            evidence: "the egress gateway refused it example.com".into(),
        }],
        started: None,
        task: None,
        last_good: None,
        diagnosis: None,
        before: Vec::new(),
    }];
    let opened = keeper.tick().await;
    let Status::Opened { change, .. } = opened else {
        panic!("{opened:?}");
    };
    let branch = "tenir/repair/decide-growth-notes-reach";
    let found = keeper.host.find_change(branch).await.unwrap().unwrap();
    assert_eq!(found.change.number, change);
    keeper.host.close(&found.change).unwrap();
    for _ in 0..3 {
        let status = keeper.tick().await;
        assert!(
            !matches!(status, Status::Failed { .. } | Status::Opened { .. }),
            "{status:?}"
        );
    }
    let again = keeper.host.find_change(branch).await.unwrap().unwrap();
    assert_eq!(again.change.number, change, "not opened again");
}

/// The webhooks' addresses, by Secret.
struct Hooks(std::collections::BTreeMap<String, String>);

impl tenir_keeper::notify::Webhooks for Hooks {
    fn url<'a>(
        &'a self,
        secret: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>> {
        Box::pin(async move { self.0.get(secret).cloned() })
    }
}

#[tokio::test]
async fn the_crews_hear_when_a_promise_becomes_unmet_or_a_decision_opens_and_not_otherwise() {
    use tenir_keeper::checks::run::{Cause, Finding, RunCheck};
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    // A mock webhook that keeps what it is sent, by path.
    let heard: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let kept = heard.clone();
    let app = axum::Router::new().route(
        "/{crew}",
        axum::routing::post(
            move |axum::extract::Path(crew): axum::extract::Path<String>,
                  axum::Json(body): axum::Json<serde_json::Value>| {
                let kept = kept.clone();
                async move {
                    kept.lock()
                        .unwrap()
                        .push((crew, body["text"].as_str().unwrap_or_default().to_owned()));
                    "ok"
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mut files = base();
    let charter = String::from_utf8(files["charter/lab.yaml"].clone().unwrap()).unwrap()
        + "notify:\n  ops: tenir-notify-ops\n  teams:\n    growth: tenir-notify-growth\n";
    files.insert("charter/lab.yaml".into(), Some(charter.into_bytes()));
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &files, "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let runs = Arc::new(Runs(Mutex::new(Vec::new())));
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with_run_checks(runs.clone())
    .with_runs(Arc::new(Starts::default()))
    .with_notifier(Arc::new(tenir_keeper::notify::Notifier {
        webhooks: Box::new(Hooks(
            [
                (
                    "tenir-notify-ops".to_owned(),
                    format!("http://{address}/ops"),
                ),
                (
                    "tenir-notify-growth".to_owned(),
                    format!("http://{address}/growth"),
                ),
            ]
            .into(),
        )),
        http: reqwest::Client::new(),
        record_url: "https://github.com/acme/record".into(),
    }));
    let mut result: RunResult = serde_json::from_value(serde_json::json!({
        "workload": "growth/notes", "run": "20261120t070003-7f3a", "outcome": "exited",
        "exitCode": 0, "exitCodeFrom": "the log", "readyAfterSeconds": 1.0,
        "ranForSeconds": 2.0, "cpuSeconds": 0.1, "peakMemoryBytes": 1,
        "usageComplete": true, "refusedHosts": [], "scenario": null, "logTail": "",
    }))
    .unwrap();
    let workload = tenir_record::values::WorkloadRef::parse("growth/notes").unwrap();
    let run = |job: &str, result: RunResult, findings: Vec<Finding>| RunCheck {
        workload: workload.clone(),
        job: job.into(),
        result,
        findings,
        started: None,
        task: None,
        last_good: None,
        diagnosis: None,
        before: Vec::new(),
    };

    // A kept workload: nothing.
    *runs.0.lock().unwrap() = vec![run("notes-0", result.clone(), Vec::new())];
    for _ in 0..2 {
        keeper.tick().await;
    }
    assert!(
        heard.lock().unwrap().is_empty(),
        "{:?}",
        heard.lock().unwrap()
    );

    // It becomes unmet: growth hears once, and not about the repair.
    *runs.0.lock().unwrap() = vec![run(
        "notes-1",
        result.clone(),
        vec![Finding {
            cause: Cause::Failed,
            evidence: "it exited with 3".into(),
        }],
    )];
    for _ in 0..3 {
        keeper.tick().await;
    }
    assert_eq!(
        *heard.lock().unwrap(),
        [(
            "growth".to_owned(),
            "growth/notes is unmet: its run notes-1: it exited with 3 https://github.com/acme/record/tree/main/workloads/growth/notes".to_owned()
        )]
    );

    // A refused host opens a decision for ops: ops hear once, with its link.
    heard.lock().unwrap().clear();
    result.refused_hosts = vec!["example.com".into()];
    *runs.0.lock().unwrap() = vec![run(
        "notes-2",
        result.clone(),
        vec![Finding {
            cause: Cause::Refused,
            evidence: "the egress gateway refused it example.com".into(),
        }],
    )];
    for _ in 0..4 {
        keeper.tick().await;
    }
    let heard = heard.lock().unwrap().clone();
    assert_eq!(heard.len(), 2, "{heard:#?}");
    assert_eq!(heard[0].0, "growth", "the new cause makes it unmet again");
    assert_eq!(heard[1].0, "ops");
    assert!(
        heard[1].1.starts_with("A decision for ops: notes calls example.com, which growth's reach does not list. Ops can add it to the reach in the charter. https://github.com/acme/record/pull/"),
        "{heard:#?}"
    );
}

/// Commits straight to the bare repository's main, as someone who bypasses
/// the gate would.
fn commit_to_main(bare: &Path, path: &str, text: &str) {
    let work = TempDir::new().unwrap();
    let run = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(work.path(), &["clone", "-q", bare.to_str().unwrap(), "w"]);
    let w = work.path().join("w");
    std::fs::write(w.join(path), text).unwrap();
    run(
        &w,
        &[
            "-c",
            "user.name=someone",
            "-c",
            "user.email=someone@example.test",
            "commit",
            "-qam",
            "a quick fix",
        ],
    );
    run(&w, &["push", "-q", "origin", "HEAD:main"]);
}

#[tokio::test]
async fn an_edit_outside_the_gate_is_one_decision_for_ops_and_its_answer_is_carried_out() {
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &base(), "tenir[bot]", identity, gate()).unwrap();
    let path = "platform/lab/system/tenir-workers/trial-access.yaml";
    let head = host.head().await.unwrap();
    let (record, _) = Snapshot::from_git(host.repository(), &head.0).unwrap();
    let edited = String::from_utf8(record.files[path].clone())
        .unwrap()
        .replacen(
            "  name: tenir-trial\n",
            "  name: tenir-trial\n  labels: { fixed-by: someone }\n",
            1,
        );
    commit_to_main(host.repository(), path, &edited);
    let source = GitDir(host.repository().to_owned());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    );
    let inputs = keeper.inputs.clone();
    let keeper = keeper.with(Applies, NoChecks, inputs);

    let mut titles = Vec::new();
    for _ in 0..4 {
        if let Status::Opened { title, .. } = keeper.tick().await {
            titles.push(title);
        }
    }
    assert_eq!(titles.len(), 1, "one decision: {titles:#?}");
    assert!(
        titles[0].starts_with(
            "A decision for ops: platform/lab/system/tenir-workers/trial-access.yaml on main is not what its sources render to"
        ),
        "{titles:#?}"
    );
    // Ops answer it: revert.
    let head = keeper.host.head().await.unwrap();
    let (record, _) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    let (id, decision) = record
        .decisions
        .iter()
        .find(|(_, d)| d.cause == format!("generated/{path}"))
        .expect("the decision is in the record");
    let mut answered = decision.clone();
    answered.answer = Some(tenir_record::decision::Answer {
        option: Name::new("revert").unwrap(),
        by: tenir_record::values::Login::parse("avery").unwrap(),
        at: Timestamp::now(),
    });
    let change = keeper
        .host
        .open_change_as(
            tenir_githost::NewChange {
                branch: format!("decide/{id}"),
                title: format!("Decide {id}: revert"),
                body: String::new(),
                files: [(
                    format!("decisions/{id}.yaml"),
                    Some(serde_saphyr::to_string(&answered).unwrap().into_bytes()),
                )]
                .into(),
            },
            "avery",
        )
        .unwrap();
    assert_eq!(
        keeper.host.change(&change).await.unwrap().gate,
        Gate::Passed
    );
    keeper.host.merge(&change).await.unwrap();

    let mut after = Vec::new();
    for _ in 0..4 {
        if let Status::Opened { title, .. } = keeper.tick().await {
            after.push(title);
        }
    }
    assert_eq!(after, [format!("Render {path} from its sources again")]);
    let head = keeper.host.head().await.unwrap();
    let (record, errors) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(
        tenir_packs::render::check(&record, &Index::builtin().unwrap(), &ArgoCd).is_empty(),
        "main renders from its sources again"
    );
    assert!(!String::from_utf8_lossy(&record.files[path]).contains("fixed-by"));
}

#[tokio::test]
async fn a_draft_is_retired_when_its_period_ends() {
    let mut files = base();
    let draft = "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: docker.io/library/python@sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc\nrun: { finishWithin: 5m }\nreach: { hosts: [api.github.com] }\nallocation: { cpu: 250m, memory: 256Mi, atOnce: 1 }\n";
    files.insert(
        "workloads/growth/drafty/workload.yaml".into(),
        Some(draft.as_bytes().to_vec()),
    );
    let platform = String::from_utf8(files["platform/lab/platform.yaml"].clone().unwrap()).unwrap()
        + &format!(
            "  - workload: growth/drafty\n    image: ghcr.io/acme/agents/python:wrap-1-3@sha256:{d}\n    original: docker.io/library/python@sha256:{c}\n    command: [python3]\n    finishWithin: 5m\n    allocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\n    reach: {{ hosts: [api.github.com] }}\n    placedAt: 2026-01-01T00:00:00Z\n",
            d = "e".repeat(64),
            c = "c".repeat(64)
        );
    files.insert(
        "platform/lab/platform.yaml".into(),
        Some(platform.into_bytes()),
    );
    // The tree as the placement rendered it.
    let sources: BTreeMap<String, Vec<u8>> = files
        .iter()
        .filter(|(p, _)| {
            !(p.starts_with("platform/lab/") && p.as_str() != "platform/lab/platform.yaml")
        })
        .filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v)))
        .collect();
    let (record, errors) = Snapshot::from_files(sources);
    assert!(errors.is_empty(), "{errors:#?}");
    let tree = render(
        &record,
        &Name::new("lab").unwrap(),
        &Index::builtin().unwrap(),
        &ArgoCd,
    )
    .unwrap();
    files.retain(|p, _| {
        !(p.starts_with("platform/lab/") && p.as_str() != "platform/lab/platform.yaml")
    });
    for (path, bytes) in tree.files {
        files.insert(path.to_string(), Some(bytes));
    }
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &files, "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    );
    let inputs = keeper.inputs.clone();
    let keeper = keeper.with(Applies, NoChecks, inputs);
    let mut titles = Vec::new();
    for _ in 0..4 {
        match keeper.tick().await {
            Status::Opened { title, .. } => titles.push(title),
            Status::Waiting { title, gate, .. } => panic!("{title}: {gate:?}"),
            _ => {}
        }
    }
    assert_eq!(
        titles,
        ["Retire growth/drafty: its draft period ended at 2026-01-04T00:00:00Z"],
        "the built charter's draft period is 72 hours"
    );
    let head = keeper.host.head().await.unwrap();
    let (record, errors) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(record.workload("growth", "drafty").is_none());
    let lab = Name::new("lab").unwrap();
    assert!(
        record.platforms[&lab]
            .workloads
            .iter()
            .all(|p| p.workload.name.as_str() != "drafty"),
        "and it is off the platform"
    );
}

/// Passes every run of an image whose reference holds `passing`, and fails
/// every other.
struct ByImage(Mutex<String>);

impl Scenarios for ByImage {
    fn run<'a>(
        &'a self,
        plan: &'a ScenarioPlan,
    ) -> Pin<Box<dyn Future<Output = ScenarioOutcome> + Send + 'a>> {
        Box::pin(async move {
            let passes = plan
                .template
                .image
                .contains(self.0.lock().unwrap().as_str());
            // The keeper's clock: a run ends no earlier than the entry it proves.
            let at = tenir_keeper::now();
            let runs = (0..plan.runs)
                .map(|n| ScenarioRun {
                    result: serde_json::from_value::<RunResult>(serde_json::json!({
                        "workload": "growth/notes", "run": format!("20261120t07000{n}-7f3a"),
                        "outcome": "exited", "exitCode": 0, "exitCodeFrom": "the log",
                        "readyAfterSeconds": 1.0, "ranForSeconds": 2.0, "cpuSeconds": 0.1,
                        "peakMemoryBytes": 1, "usageComplete": true, "refusedHosts": [],
                        "scenario": plan.scenario.as_str(), "logTail": "",
                    }))
                    .unwrap(),
                    passed: passes,
                    evidence: format!(
                        "{} for {}",
                        if passes { "passed" } else { "failed" },
                        plan.scenario
                    ),
                    at,
                })
                .collect();
            ScenarioOutcome {
                scenario: plan.scenario.clone(),
                runs,
                required: plan.required,
                started: at,
                finished: at,
                failed: None,
            }
        })
    }
}

/// Wraps every image as the `e…` digest.
struct Wraps;

impl tenir_keeper::trial::Trials for Wraps {
    fn wrap<'a>(
        &'a self,
        _key: &'a str,
        image: &'a str,
        _record: &'a Snapshot,
        _cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = tenir_keeper::trial::Wrap> + Send + 'a>> {
        Box::pin(async move {
            tenir_keeper::trial::Wrap::Wrapped(Box::new(tenir_oci::Wrapped {
                original: image.into(),
                layer: format!("sha256:{}", "1".repeat(64)),
                wrapped: format!("ghcr.io/acme/agents/python:wrap-2-2@sha256:{}", "e".repeat(64)),
                digest: format!("sha256:{}", "e".repeat(64)),
                copied: 0,
                inspection: serde_json::from_value(serde_json::json!({
                    "reference": image, "pinned": image, "digest": format!("sha256:{}", "f".repeat(64)),
                    "os": "linux", "architecture": "arm64", "command": ["python3"], "layers": 1, "size": 1,
                }))
                .unwrap(),
            }))
        })
    }
    fn clean_wrap<'a>(&'a self, _key: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
    fn advance<'a>(
        &'a self,
        _declaration: &'a tenir_keeper::declare::Declaration,
        _record: &'a Snapshot,
        _cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = tenir_keeper::trial::Progress> + Send + 'a>> {
        Box::pin(async { tenir_keeper::trial::Progress::Running })
    }
    fn clean<'a>(
        &'a self,
        _declaration: &'a tenir_keeper::declare::Declaration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
}

#[tokio::test]
async fn a_new_version_that_fails_its_scenarios_waits_beside_the_running_one_for_one_decision() {
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &base(), "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let scenarios = Arc::new(ByImage(Mutex::new("d".repeat(64))));
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    );
    let inputs = keeper.inputs.clone();
    let keeper = keeper
        .with(Applies, NoChecks, inputs)
        .with_scenarios(scenarios.clone())
        .with_trials(Arc::new(Wraps));
    let lab = Name::new("lab").unwrap();
    macro_rules! ticks {
        ($n:expr) => {{
            let mut titles: Vec<String> = Vec::new();
            for _ in 0..$n {
                match keeper.tick().await {
                    Status::Opened { title, .. } => titles.push(title),
                    Status::Waiting { title, gate, .. } => panic!("{title}: {gate:?}"),
                    Status::Invalid { errors, .. } => panic!("{errors:#?}"),
                    _ => {}
                }
            }
            titles
        }};
    }
    macro_rules! head {
        () => {{
            let head = keeper.host.head().await.unwrap();
            let (record, errors) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
            assert!(errors.is_empty(), "{errors:#?}");
            record
        }};
    }
    macro_rules! as_alice {
        ($branch:expr, $path:expr, $text:expr) => {{
            let opened = keeper
                .host
                .open_change_as(
                    tenir_githost::NewChange {
                        branch: $branch.into(),
                        title: $branch.into(),
                        body: String::new(),
                        files: [($path.to_owned(), Some($text.into_bytes()))].into(),
                    },
                    "alice",
                )
                .unwrap();
            let status = keeper.host.change(&opened).await.unwrap();
            assert_eq!(status.gate, Gate::Passed, "{}", $branch);
            keeper.host.merge(&opened).await.unwrap();
        }};
    }
    assert_eq!(ticks!(3), ["growth/notes passes its scenarios on lab"]);

    // The team accepts a new version of the image.
    let path = "workloads/growth/notes/workload.yaml";
    let file = String::from_utf8(head!().files[path].clone()).unwrap();
    as_alice!(
        "new-notes",
        path,
        file.replace(&"c".repeat(64), &"f".repeat(64))
    );
    let titles = ticks!(8);
    assert_eq!(titles.len(), 3, "{titles:#?}");
    assert_eq!(titles[0], "Prove growth/notes's new version on lab");
    assert_eq!(titles[1], "growth/notes fails its scenarios on lab");
    assert!(
        titles[2].starts_with(
            "A decision for team growth: The new version of notes (eeeeeeeeeeee) fails its scenarios"
        ),
        "{}",
        titles[2]
    );
    let record = head!();
    let running = &record.platforms[&lab].workloads[0];
    assert!(
        running.image.as_str().ends_with(&"d".repeat(64)),
        "the old version keeps running"
    );
    assert!(
        running
            .next
            .as_ref()
            .is_some_and(|n| n.image.as_str().ends_with(&"e".repeat(64))),
        "the new one waits beside it"
    );
    let open: Vec<_> = record
        .decisions
        .iter()
        .filter(|(_, d)| d.is_open())
        .collect();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].1.owner.to_string(), "team growth");
    assert!(ticks!(3).is_empty(), "one decision, once");

    // The team switches anyway.
    let (id, decision) = open[0];
    let mut answered = decision.clone();
    answered.answer = Some(tenir_record::decision::Answer {
        option: Name::new("use-new-version").unwrap(),
        by: tenir_record::values::Login::parse("alice").unwrap(),
        // Answered now: an answer cannot come before its decision opened.
        at: tenir_keeper::now(),
    });
    let decision_path = tenir_record::RecordPath::Decision { id: id.clone() }.to_string();
    as_alice!(
        "answer-notes",
        decision_path.as_str(),
        serde_saphyr::to_string(&answered).unwrap()
    );
    assert_eq!(ticks!(3), ["Switch growth/notes to its new version on lab"]);
    let record = head!();
    let running = &record.platforms[&lab].workloads[0];
    assert!(running.image.as_str().ends_with(&"e".repeat(64)));
    assert!(running.next.is_none());
}

#[tokio::test]
async fn a_new_version_that_passes_its_scenarios_takes_over() {
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &base(), "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let scenarios = Arc::new(ByImage(Mutex::new("python".into())));
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    );
    let inputs = keeper.inputs.clone();
    let keeper = keeper
        .with(Applies, NoChecks, inputs)
        .with_scenarios(scenarios)
        .with_trials(Arc::new(Wraps));
    let mut titles = Vec::new();
    let tick = async || match keeper.tick().await {
        Status::Opened { title, .. } => Some(title),
        Status::Waiting { title, gate, .. } => panic!("{title}: {gate:?}"),
        _ => None,
    };
    for _ in 0..3 {
        titles.extend(tick().await);
    }
    let head = keeper.host.head().await.unwrap();
    let (record, _) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    let path = "workloads/growth/notes/workload.yaml";
    let file = String::from_utf8(record.files[path].clone()).unwrap();
    let opened = keeper
        .host
        .open_change_as(
            tenir_githost::NewChange {
                branch: "new-notes".into(),
                title: "new-notes".into(),
                body: String::new(),
                files: [(
                    path.to_owned(),
                    Some(file.replace(&"c".repeat(64), &"f".repeat(64)).into_bytes()),
                )]
                .into(),
            },
            "alice",
        )
        .unwrap();
    keeper.host.merge(&opened).await.unwrap();
    for _ in 0..8 {
        titles.extend(tick().await);
    }
    assert_eq!(
        titles,
        [
            "growth/notes passes its scenarios on lab",
            "Prove growth/notes's new version on lab",
            "growth/notes passes its scenarios on lab",
            "Switch growth/notes to its new version on lab",
        ]
    );
}

/// The title of the switch of `growth/notes` to its new version.
const SWITCH: &str = "Switch growth/notes to its new version on lab";

/// A keeper whose `growth/notes` has a new version that passes its
/// scenarios, ticked until the switch to it is opened: the keeper, and the
/// switch's pull request.
async fn switching(dir: &TempDir) -> (Keeper<LocalHost, GitDir, Applies, NoChecks>, u64) {
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &base(), "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    );
    let inputs = keeper.inputs.clone();
    let keeper = keeper
        .with(Applies, NoChecks, inputs)
        .with_scenarios(Arc::new(ByImage(Mutex::new("python".into()))))
        .with_trials(Arc::new(Wraps));
    for _ in 0..3 {
        keeper.tick().await;
    }
    let head = keeper.host.head().await.unwrap();
    let (record, _) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    let path = "workloads/growth/notes/workload.yaml";
    let file = String::from_utf8(record.files[path].clone()).unwrap();
    let opened = keeper
        .host
        .open_change_as(
            tenir_githost::NewChange {
                branch: "new-notes".into(),
                title: "new-notes".into(),
                body: String::new(),
                files: [(
                    path.to_owned(),
                    Some(file.replace(&"c".repeat(64), &"f".repeat(64)).into_bytes()),
                )]
                .into(),
            },
            "alice",
        )
        .unwrap();
    keeper.host.merge(&opened).await.unwrap();
    for _ in 0..8 {
        match keeper.tick().await {
            Status::Opened { change, title } if title == SWITCH => return (keeper, change),
            Status::Waiting { title, gate, .. } => panic!("{title}: {gate:?}"),
            _ => {}
        }
    }
    panic!("no switch was opened");
}

/// A switch merged, then taken off main, since main was reset or the
/// switch reverted, is opened again in a new pull request while the new
/// version still waits beside the running one.
#[tokio::test]
async fn a_switch_taken_off_main_after_its_merge_is_opened_again() {
    let dir = TempDir::new().unwrap();
    let (keeper, first) = switching(&dir).await;
    let merged = keeper.tick().await;
    let Status::Merged { change, revision } = &merged else {
        panic!("{merged:?}");
    };
    assert_eq!(*change, first);
    revert_on_main(keeper.host.repository(), revision);
    let head = keeper.host.head().await.unwrap();
    let (record, _) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    let lab = Name::new("lab").unwrap();
    assert!(
        record.platforms[&lab].workloads[0].next.is_some(),
        "the new version waits beside the running one again"
    );

    let mut opened = Vec::new();
    for _ in 0..3 {
        if let Status::Opened { change, title } = keeper.tick().await {
            opened.push((change, title));
        }
    }
    assert_eq!(opened.len(), 1, "{opened:?}");
    assert_ne!(opened[0].0, first, "in a new pull request");
    assert_eq!(opened[0].1, SWITCH);
}

/// A switch's pull request that a person closed stays closed.
#[tokio::test]
async fn a_switch_a_person_closed_stays_closed() {
    let dir = TempDir::new().unwrap();
    let (keeper, change) = switching(&dir).await;
    let branch = format!("tenir/switch/growth/notes-{}", "e".repeat(12));
    let found = keeper.host.find_change(&branch).await.unwrap().unwrap();
    assert_eq!(found.change.number, change);
    keeper.host.close(&found.change).unwrap();
    for _ in 0..3 {
        let status = keeper.tick().await;
        assert!(
            !matches!(status, Status::Failed { .. } | Status::Opened { .. }),
            "{status:?}"
        );
    }
    let again = keeper.host.find_change(&branch).await.unwrap().unwrap();
    assert_eq!(again.change.number, change, "not opened again");
}

/// An engine that words every job the same plain way.
struct Words;

impl tenir_engine::Engine for Words {
    fn run<'a>(
        &'a self,
        job: &'a tenir_engine::Job,
        _limits: tenir_engine::Limits,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Option<tenir_engine::Output>, tenir_engine::Error>>
                + Send
                + 'a,
        >,
    > {
        use tenir_engine::jobs::{DecisionText, Explanation, WordedOption};
        use tenir_engine::{Job, Output};
        Box::pin(async move {
            Ok(match job {
                Job::WordDecision(input) => Some(Output::WordDecision(DecisionText {
                    question: "In plain words: may growth reach example.com?".into(),
                    options: input
                        .options
                        .iter()
                        .map(|o| WordedOption {
                            id: o.id.clone(),
                            summary: format!("Worded: {}", o.summary),
                            cost: o.cost.clone(),
                        })
                        .collect(),
                })),
                Job::Explain(_) => Some(Output::Explain(Explanation {
                    cause: "Its agent stops with 3.".into(),
                    explanation: "The run asked for a file it does not have.".into(),
                })),
                _ => None,
            })
        })
    }
}

#[tokio::test]
async fn the_engine_words_a_decision_and_explains_an_unmet_promise() {
    use tenir_keeper::checks::run::{Cause, Finding, RunCheck};
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let heard: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let kept = heard.clone();
    let app = axum::Router::new().route(
        "/{crew}",
        axum::routing::post(
            move |axum::extract::Path(crew): axum::extract::Path<String>,
                  axum::Json(body): axum::Json<serde_json::Value>| {
                let kept = kept.clone();
                async move {
                    kept.lock()
                        .unwrap()
                        .push((crew, body["text"].as_str().unwrap_or_default().to_owned()));
                    "ok"
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut files = base();
    let charter = String::from_utf8(files["charter/lab.yaml"].clone().unwrap()).unwrap()
        + "notify:\n  ops: tenir-notify-ops\n  teams:\n    growth: tenir-notify-growth\n";
    files.insert("charter/lab.yaml".into(), Some(charter.into_bytes()));
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &files, "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let runs = Arc::new(Runs(Mutex::new(Vec::new())));
    let mut keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with_run_checks(runs.clone())
    .with_runs(Arc::new(Starts::default()))
    .with_notifier(Arc::new(tenir_keeper::notify::Notifier {
        webhooks: Box::new(Hooks(
            [
                (
                    "tenir-notify-ops".to_owned(),
                    format!("http://{address}/ops"),
                ),
                (
                    "tenir-notify-growth".to_owned(),
                    format!("http://{address}/growth"),
                ),
            ]
            .into(),
        )),
        http: reqwest::Client::new(),
        record_url: "https://github.com/acme/record".into(),
    }));
    keeper.engine = Arc::new(Words);
    let mut result: RunResult = serde_json::from_value(serde_json::json!({
        "workload": "growth/notes", "run": "20261120t070003-7f3a", "outcome": "exited",
        "exitCode": 3, "exitCodeFrom": "the log", "readyAfterSeconds": 1.0,
        "ranForSeconds": 2.0, "cpuSeconds": 0.1, "peakMemoryBytes": 1,
        "usageComplete": true, "refusedHosts": [], "scenario": null, "logTail": "",
    }))
    .unwrap();
    let workload = tenir_record::values::WorkloadRef::parse("growth/notes").unwrap();
    let run = |job: &str, result: RunResult, findings: Vec<Finding>| RunCheck {
        workload: workload.clone(),
        job: job.into(),
        result,
        findings,
        started: None,
        task: None,
        last_good: None,
        diagnosis: None,
        before: Vec::new(),
    };
    *runs.0.lock().unwrap() = vec![run(
        "notes-1",
        result.clone(),
        vec![Finding {
            cause: Cause::Failed,
            evidence: "it exited with 3".into(),
        }],
    )];
    keeper.tick().await;
    let told = heard.lock().unwrap().clone();
    assert_eq!(told.len(), 1, "{told:#?}");
    assert!(
        told[0].1.starts_with("growth/notes is unmet: its run notes-1: it exited with 3. Likely cause: Its agent stops with 3. The run asked for a file it does not have."),
        "{told:#?}"
    );

    heard.lock().unwrap().clear();
    result.refused_hosts = vec!["example.com".into()];
    *runs.0.lock().unwrap() = vec![run(
        "notes-2",
        result,
        vec![Finding {
            cause: Cause::Refused,
            evidence: "the egress gateway refused it example.com".into(),
        }],
    )];
    for _ in 0..4 {
        keeper.tick().await;
    }
    let told = heard.lock().unwrap().clone();
    assert!(
        told.iter().any(|(crew, line)| crew == "ops"
            && line
                .starts_with("A decision for ops: In plain words: may growth reach example.com?")),
        "{told:#?}"
    );
    let head = keeper.host.head().await.unwrap();
    let (record, _) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    let decision = record
        .decisions
        .values()
        .find(|d| d.cause == "reach/growth/notes")
        .expect("the decision");
    let ids: Vec<&str> = decision.options.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(ids, ["refuse", "pause"], "code's options, in code's order");
    assert!(
        decision
            .options
            .iter()
            .all(|o| o.summary.starts_with("Worded: "))
    );
    assert_eq!(
        decision.fallback, "Runs continue, and the reach still does not name example.com.",
        "the fallback stays code's"
    );
}

/// A keeper restarted in the middle of a failure remembers it from the
/// record and the cluster: its team is not told again, and the workload
/// runs no more than its tries.
#[tokio::test]
async fn a_restart_in_the_middle_of_a_failure_tells_no_one_again_and_runs_nothing_more() {
    use tenir_keeper::checks::run::{Cause, Finding, RunCheck};
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let heard: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let kept = heard.clone();
    let app = axum::Router::new().route(
        "/{crew}",
        axum::routing::post(
            move |axum::extract::Path(crew): axum::extract::Path<String>,
                  axum::Json(body): axum::Json<serde_json::Value>| {
                let kept = kept.clone();
                async move {
                    kept.lock()
                        .unwrap()
                        .push((crew, body["text"].as_str().unwrap_or_default().to_owned()));
                    "ok"
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut files = base();
    let charter = String::from_utf8(files["charter/lab.yaml"].clone().unwrap()).unwrap()
        + "notify:\n  ops: tenir-notify-ops\n  teams:\n    growth: tenir-notify-growth\n";
    files.insert("charter/lab.yaml".into(), Some(charter.into_bytes()));
    let dir = TempDir::new().unwrap();
    let identity = || Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let runs = Arc::new(Runs(Mutex::new(Vec::new())));
    let starts = Arc::new(Starts::default());
    let keeper_on = |host: LocalHost| {
        let source = GitDir(host.repository().to_owned());
        Keeper::new(
            Name::new("lab").unwrap(),
            host,
            source,
            Index::builtin().unwrap(),
        )
        .with_run_checks(runs.clone())
        .with_runs(starts.clone())
        .with_notifier(Arc::new(tenir_keeper::notify::Notifier {
            webhooks: Box::new(Hooks(
                [(
                    "tenir-notify-growth".to_owned(),
                    format!("http://{address}/growth"),
                )]
                .into(),
            )),
            http: reqwest::Client::new(),
            record_url: "https://github.com/acme/record".into(),
        }))
    };
    let result: RunResult = serde_json::from_value(serde_json::json!({
        "workload": "growth/notes", "run": "20261120t070003-7f3a", "outcome": "exited",
        "exitCode": 3, "exitCodeFrom": "the log", "readyAfterSeconds": 1.0,
        "ranForSeconds": 2.0, "cpuSeconds": 0.1, "peakMemoryBytes": 1,
        "usageComplete": true, "refusedHosts": [], "scenario": null, "logTail": "",
    }))
    .unwrap();
    let failing = |job: &str, before: bool| RunCheck {
        workload: tenir_record::values::WorkloadRef::parse("growth/notes").unwrap(),
        job: job.into(),
        result: result.clone(),
        findings: vec![Finding {
            cause: Cause::Failed,
            evidence: "it exited with 3".into(),
        }],
        started: None,
        task: None,
        last_good: None,
        diagnosis: None,
        before: if before {
            vec![Cause::Failed]
        } else {
            Vec::new()
        },
    };
    let host = LocalHost::create(dir.path(), &files, "tenir[bot]", identity(), gate()).unwrap();
    let first = keeper_on(host);
    for (job, before) in [("notes-1", false), ("notes-again-1", true)] {
        *runs.0.lock().unwrap() = vec![failing(job, before)];
        for _ in 0..2 {
            first.tick().await;
        }
    }
    assert_eq!(*starts.0.lock().unwrap(), 2, "its two tries");
    drop(first);
    // The keeper restarts while the second try fails too.
    let host = LocalHost::open(dir.path(), "tenir[bot]", identity(), gate()).unwrap();
    let again = keeper_on(host);
    *runs.0.lock().unwrap() = vec![failing("notes-again-2", true)];
    for _ in 0..3 {
        again.tick().await;
    }
    let heard = heard.lock().unwrap().clone();
    let unmet: Vec<&String> = heard
        .iter()
        .map(|(_, line)| line)
        .filter(|line| line.contains("is unmet"))
        .collect();
    assert_eq!(unmet.len(), 1, "growth hears once: {heard:#?}");
    assert_eq!(*starts.0.lock().unwrap(), 2, "and no third run");
}

/// Records which workloads the keeper sweeps.
#[derive(Default)]
struct SweepSpy(Mutex<Vec<Vec<String>>>);

impl tenir_keeper::ax_sync::AxSync for SweepSpy {
    fn sync<'a>(
        &'a self,
        _: &'a Snapshot,
        _: &'a Name,
    ) -> Pin<Box<dyn Future<Output = tenir_keeper::ax_sync::Synced> + Send + 'a>> {
        Box::pin(async { tenir_keeper::ax_sync::Synced::default() })
    }
    fn sweep<'a>(
        &'a self,
        _: &'a Snapshot,
        _: &'a Name,
        idle: &'a [tenir_record::values::WorkloadRef],
    ) -> Pin<Box<dyn Future<Output = tenir_keeper::ax_sync::Synced> + Send + 'a>> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap()
                .push(idle.iter().map(ToString::to_string).collect());
            tenir_keeper::ax_sync::Synced::default()
        })
    }
}

/// Lists one run of each workload, in `state`.
struct Listed(&'static str);

impl tenir_keeper::runs::Runs for Listed {
    fn start<'a>(
        &'a self,
        _: &'a tenir_record::values::WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<String, tenir_keeper::runs::RunsError>> + Send + 'a>>
    {
        Box::pin(async { Ok("notes-again".into()) })
    }
    fn list<'a>(
        &'a self,
        _: &'a tenir_record::values::WorkloadRef,
    ) -> Pin<
        Box<
            dyn Future<
                    Output = Result<
                        Vec<tenir_keeper::runs::RunSummary>,
                        tenir_keeper::runs::RunsError,
                    >,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            Ok(vec![tenir_keeper::runs::RunSummary {
                job: "notes-1".into(),
                started: None,
                state: self.0.into(),
                result: None,
            }])
        })
    }
}

/// A placed workload without a run Job that lives has its left tasks
/// swept; one whose run is under way does not.
#[tokio::test]
async fn the_keeper_sweeps_the_tasks_of_workloads_without_a_live_run() {
    for (state, swept) in [("failed", true), ("running", false), ("waiting", false)] {
        let dir = TempDir::new().unwrap();
        let identity = Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        };
        let host = LocalHost::create(dir.path(), &base(), "tenir[bot]", identity, gate()).unwrap();
        let source = GitDir(host.repository().to_owned());
        let spy = Arc::new(SweepSpy::default());
        let keeper = Keeper::new(
            Name::new("lab").unwrap(),
            host,
            source,
            Index::builtin().unwrap(),
        )
        .with_ax(spy.clone())
        .with_runs(Arc::new(Listed(state)));
        keeper.tick().await;
        let seen = spy.0.lock().unwrap().clone();
        let expected: Vec<Vec<String>> = if swept {
            vec![vec!["growth/notes".to_owned()]]
        } else {
            vec![Vec::new()]
        };
        assert_eq!(seen, expected, "{state}");
    }
}
