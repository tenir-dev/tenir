// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Main moves while a change of Tenir's waits for ops: ops hold the
//! platform, approve the change while it is held, and release the hold.
//! The gate judges a change against main as it is, so the keeper builds
//! its change again on main's head. What ops approved before is not what
//! is open now, so the change waits for them again, and merges once they
//! approve it. When main moves so that the record no longer leads to the
//! change, the keeper closes it, says why, and goes on. A placement that a
//! person closes instead holds its workload until they reopen it.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use tempfile::TempDir;
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::{Identity, Workdir};
use tenir_githost::{ChangeRef, Files, Gate, GitHost, State};
use tenir_keeper::{GitDir, Keeper, Status};
use tenir_packs::Index;
use tenir_record::changelog::Outcome;
use tenir_record::{Name, Snapshot};

const CHARTER: &str = "charter/lab.yaml";

fn tree(name: &str) -> Files {
    fn walk(root: &Path, dir: &Path, out: &mut Files) {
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
                out.insert(relative, Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/records/trees")
        .join(name);
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files
}

/// The gate as `tenir verify` runs it: it passes when every change is
/// allowed, waits while changes need approvals, and fails otherwise.
fn gate() -> Box<GateFn> {
    Box::new(|input| {
        let packs = Index::builtin().unwrap();
        let asked = tenir_packs::gate::Asked {
            actor: input.actor,
            pushers: Some(input.pushers),
            approvals: input.approvals,
            now: tenir_keeper::now(),
        };
        let judged = tenir_packs::gate::judge(
            input.repository,
            &input.base.0,
            &input.head.0,
            asked,
            &packs,
            &|_, _| Vec::new(),
        );
        match judged.as_ref().map(tenir_packs::gate::said) {
            Ok(tenir_packs::gate::Said::Passed) => Gate::Passed,
            Ok(tenir_packs::gate::Said::Waiting) => Gate::Pending,
            Ok(tenir_packs::gate::Said::Failed(summary)) => Gate::Failed { summary },
            Err(summary) => Gate::Failed {
                summary: summary.clone(),
            },
        }
    })
}

fn identity(name: &str) -> Identity {
    Identity {
        name: name.into(),
        email: format!("{name}@example.test"),
    }
}

/// Commits `files` straight to main, as ops do by hand.
fn commit(bare: &Path, files: &Files, message: &str) {
    let dir = TempDir::new().unwrap();
    let work = Workdir::clone(
        bare.to_str().unwrap(),
        &dir.path().join("work"),
        identity("avery"),
    )
    .unwrap();
    work.checkout("main").unwrap();
    work.commit(files, message).unwrap();
    work.push("main").unwrap();
}

/// Commits the charter straight to main, as ops do by hand.
fn commit_charter(bare: &Path, charter: &str, message: &str) {
    let files = BTreeMap::from([(CHARTER.to_owned(), Some(charter.as_bytes().to_vec()))]);
    commit(bare, &files, message);
}

#[tokio::test]
async fn a_change_main_moved_past_is_built_again_on_main_and_waits_for_ops_again() {
    let dir = TempDir::new().unwrap();
    let files = tree("lab");
    let charter = String::from_utf8(files[CHARTER].clone().unwrap()).unwrap();
    let held = charter.replacen("cluster: lab\n", "cluster: lab\nstate: held\n", 1);
    assert_ne!(held, charter);
    let host = LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        identity("tenir[bot]"),
        gate(),
    )
    .unwrap();
    let bare = host.repository().to_owned();
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        GitDir(bare.clone()),
        Index::builtin().unwrap(),
    );

    let Status::Opened { change, title } = keeper.tick().await else {
        panic!("the keeper opened nothing");
    };
    let reference = ChangeRef {
        number: change,
        branch: String::new(),
    };
    assert_eq!(
        keeper.host.change(&reference).await.unwrap().gate,
        Gate::Pending
    );

    commit_charter(&bare, &held, "Ops hold the platform");
    assert!(matches!(keeper.tick().await, Status::Held { .. }));
    keeper.host.approve(&reference, "avery").unwrap();
    commit_charter(&bare, &charter, "Ops release the hold");

    let before = keeper.host.change(&reference).await.unwrap().head;
    let status = keeper.tick().await;
    assert_eq!(
        status,
        Status::Rebuilt {
            change,
            title: title.clone()
        },
        "the change fails the gate once main moved"
    );
    let rebuilt = keeper.host.change(&reference).await.unwrap();
    assert_ne!(rebuilt.head, before);
    assert!(!keeper.host.behind(&rebuilt.head).await.unwrap());
    assert!(rebuilt.approvals.is_empty(), "{:?}", rebuilt.approvals);
    assert_eq!(rebuilt.gate, Gate::Pending, "{:?}", rebuilt.gate);
    assert_eq!(
        keeper.tick().await,
        Status::Waiting {
            change,
            title,
            gate: Gate::Pending
        }
    );

    keeper.host.approve(&reference, "avery").unwrap();
    assert!(
        matches!(keeper.tick().await, Status::Merged { change: merged, .. } if merged == change)
    );
}

#[tokio::test]
async fn a_change_main_has_not_moved_past_stays_as_it_is() {
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(
        dir.path(),
        &tree("lab"),
        "tenir[bot]",
        identity("tenir[bot]"),
        gate(),
    )
    .unwrap();
    let bare = host.repository().to_owned();
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        GitDir(bare),
        Index::builtin().unwrap(),
    );
    let Status::Opened { change, .. } = keeper.tick().await else {
        panic!("the keeper opened nothing");
    };
    let reference = ChangeRef {
        number: change,
        branch: String::new(),
    };
    keeper.host.approve(&reference, "avery").unwrap();
    let head = keeper.host.change(&reference).await.unwrap().head;
    assert!(!keeper.host.behind(&head).await.unwrap());
    assert!(
        matches!(keeper.tick().await, Status::Merged { change: merged, .. } if merged == change)
    );
}

const NOSY: &str = "workloads/growth/nosy/workload.yaml";

/// The built tree with its last task workloads retired: the keeper's plan
/// removes AX, the worker pool and Agent Substrate, AX first.
fn retired() -> Files {
    let mut files = tree("built");
    files.retain(|path, _| !path.starts_with("workloads/"));
    files
}

/// A task workload of growth's, declared and accepted: the file the gate
/// merged once ops accepted it.
fn nosy() -> Files {
    let accepted = tree("built")["workloads/growth/triage/workload.yaml"].clone();
    BTreeMap::from([(NOSY.to_owned(), accepted)])
}

/// The record on main.
async fn main_record<H: GitHost>(host: &H, bare: &Path) -> Snapshot {
    let head = host.head().await.unwrap();
    let (record, errors) = Snapshot::from_git(bare, &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

/// Whether the record or an open pull request holds a decline.
async fn declined<H: GitHost>(host: &H, bare: &Path) -> bool {
    let record = main_record(host, bare).await;
    record
        .changelog
        .values()
        .any(|e| e.outcome == Some(Outcome::Declined))
        || host
            .all_open_changes()
            .await
            .unwrap()
            .iter()
            .any(|c| c.title.ends_with(": declined"))
}

/// Wraps every image at once, as the cluster's wrap Job does.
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
                wrapped: format!("ghcr.io/acme/agents/nosy:wrap-2-2@sha256:{}", "e".repeat(64)),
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

/// The last task workload is retired, and the keeper opens AX's remove
/// step, which waits for ops. Before ops answer, a task workload is
/// declared and accepted. Main moved, and the record no longer leads to
/// the removal: the keeper closes the step's pull request, says why on it,
/// and places the new workload. Nobody declined the removal, so the record
/// holds no decline.
#[tokio::test]
async fn a_step_the_record_no_longer_leads_to_is_closed_and_the_keeper_goes_on() {
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(
        dir.path(),
        &retired(),
        "tenir[bot]",
        identity("tenir[bot]"),
        gate(),
    )
    .unwrap();
    let bare = host.repository().to_owned();
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        GitDir(bare.clone()),
        Index::builtin().unwrap(),
    )
    .with_trials(Arc::new(Wraps));

    let Status::Opened { change, title } = keeper.tick().await else {
        panic!("the keeper opened nothing");
    };
    assert_eq!(title, "Remove ax 28c414720e32: the remove step");
    assert!(
        matches!(keeper.tick().await, Status::Waiting { change: waiting, .. } if waiting == change),
        "the removal waits for ops"
    );

    commit(&bare, &nosy(), "Accept growth/nosy");
    let reference = ChangeRef {
        number: change,
        branch: String::new(),
    };
    let mut seen = Vec::new();
    for _ in 0..3 {
        let status = keeper.tick().await;
        let placed =
            matches!(&status, Status::Opened { title, .. } if title == "Place growth/nosy on lab");
        seen.push(status);
        if placed {
            break;
        }
    }
    assert!(
        !seen
            .iter()
            .any(|s| matches!(s, Status::Waiting { change: waiting, .. } if *waiting == change)),
        "the keeper waits on a step the record no longer leads to: {seen:#?}"
    );
    assert_eq!(
        keeper.host.change(&reference).await.unwrap().state,
        State::Closed,
        "{seen:#?}"
    );
    let comments = keeper.host.comments(&reference).await.unwrap();
    assert!(
        comments.iter().any(
            |c| c.author == "tenir[bot]" && c.body.contains("the record no longer leads to it")
        ),
        "the keeper says why it closes the step: {comments:#?}"
    );
    assert!(
        matches!(seen.last(), Some(Status::Opened { title, .. }) if title == "Place growth/nosy on lab"),
        "the keeper places the accepted workload: {seen:#?}"
    );
    assert!(
        !declined(&keeper.host, &bare).await,
        "nobody declined the removal"
    );
}

/// A person closes the placement of an accepted workload without a merge.
/// The keeper does not place it: it has nothing else to do, and the closed
/// list and the workload's state both name the pull request, which waits on
/// that person. Once they reopen it, the workload's state names it as open.
#[tokio::test]
async fn a_placement_a_person_closed_is_what_its_workload_waits_on() {
    let dir = TempDir::new().unwrap();
    let mut files = retired();
    // nosy with a scenario, so that it is unmet until it is placed and
    // proven, not a draft.
    let mut accepted = nosy()[NOSY].clone().unwrap();
    accepted.extend_from_slice(b"pass: 1 of 1\n");
    files.insert(NOSY.to_owned(), Some(accepted));
    files.insert(
        "workloads/growth/nosy/scenarios/says-hello/scenario.yaml".to_owned(),
        Some(
            b"kind: Scenario\nversion: v1alpha1\ngoal: Say hello\ncheck: { exitCode: 0 }\n"
                .to_vec(),
        ),
    );
    let host = LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        identity("tenir[bot]"),
        gate(),
    )
    .unwrap();
    let bare = host.repository().to_owned();
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        GitDir(bare),
        Index::builtin().unwrap(),
    )
    .with_trials(Arc::new(Wraps));
    let nosy = tenir_record::values::WorkloadRef::parse("growth/nosy").unwrap();
    let why = |keeper: &Keeper<_, _, _, _>| {
        keeper
            .last_views()
            .and_then(|v| {
                v.workloads
                    .into_iter()
                    .find(|w| w.workload == "growth/nosy")
            })
            .map(|w| (w.state, w.because))
    };

    let mut seen = Vec::new();
    let change = loop {
        let status = keeper.tick().await;
        if let Status::Opened { change, title } = &status
            && title == "Place growth/nosy on lab"
        {
            break *change;
        }
        seen.push(status);
        assert!(seen.len() < 4, "the keeper places nothing: {seen:#?}");
    };
    let reference = ChangeRef {
        number: change,
        branch: String::new(),
    };
    keeper.last_views();

    keeper.host.close(&reference).unwrap();
    let status = keeper.tick().await;
    assert!(matches!(status, Status::Idle { .. }), "{status:?}");
    let closed = keeper.closed.lines();
    assert_eq!(closed.len(), 1, "{closed:#?}");
    assert_eq!(
        (
            closed[0].number,
            closed[0].title.as_str(),
            closed[0].workload.as_ref()
        ),
        (Some(change), "Place growth/nosy on lab", Some(&nosy))
    );
    assert_eq!(
        why(&keeper),
        Some((
            tenir_keeper::state::WorkloadState::Unmet,
            format!(
                "accepted: #{change}, its placement on lab, was closed without a merge; to let Tenir go on, reopen it"
            )
        ))
    );

    keeper.host.reopen(&reference).unwrap();
    let status = keeper.tick().await;
    assert!(
        matches!(&status, Status::Waiting { change: c, .. } | Status::Merged { change: c, .. } if *c == change),
        "{status:?}"
    );
    assert!(keeper.closed.lines().is_empty());
    assert_eq!(
        why(&keeper),
        Some((
            tenir_keeper::state::WorkloadState::Unmet,
            format!("accepted: Tenir is placing it on lab in #{change}")
        ))
    );
}

/// A step the keeper closed because the record no longer led to it was
/// declined by nobody: when the record leads to it again, it opens again.
#[tokio::test]
async fn a_step_the_keeper_closed_opens_again_when_the_record_leads_to_it_again() {
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(
        dir.path(),
        &retired(),
        "tenir[bot]",
        identity("tenir[bot]"),
        gate(),
    )
    .unwrap();
    let bare = host.repository().to_owned();
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        GitDir(bare.clone()),
        Index::builtin().unwrap(),
    );
    let Status::Opened { change, title } = keeper.tick().await else {
        panic!("the keeper opened nothing");
    };
    commit(&bare, &nosy(), "Accept growth/nosy");
    let moved = keeper.tick().await;
    let reference = ChangeRef {
        number: change,
        branch: String::new(),
    };
    assert_eq!(
        keeper.host.change(&reference).await.unwrap().state,
        State::Closed,
        "{moved:?}"
    );

    commit(
        &bare,
        &BTreeMap::from([(NOSY.to_owned(), None)]),
        "Retire growth/nosy",
    );
    let again = keeper.tick().await;
    assert!(
        matches!(&again, Status::Opened { change: opened, title: t } if *opened != change && *t == title),
        "the removal opens again: {again:?}"
    );
    assert!(
        !declined(&keeper.host, &bare).await,
        "nobody declined the removal"
    );
}
