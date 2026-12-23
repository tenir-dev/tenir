// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine};
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::Identity;
use tenir_githost::{ChangeStatus, Files, Gate, GitHost, Revision};
use tenir_keeper::execute::Checker;
use tenir_keeper::plan::Inputs;
use tenir_keeper::{GitDir, Keeper, Status, now};
use tenir_packs::model::Step;
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, CheckResult, Outcome, StepResult};
use tenir_record::platform::Component;
use tenir_record::values::Timestamp;
use tenir_record::{Name, RecordPath, Snapshot};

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

/// Passes every check but the one step named, as `component/step`.
struct Checks(Option<&'static str>);

impl Checker for Checks {
    async fn check(
        &self,
        _: &Name,
        component: &Component,
        _: &Pack,
        step: &Step,
    ) -> Vec<CheckRecord> {
        let failing = self.0 == Some(format!("{}/{}", component.name, step.id).as_str());
        vec![CheckRecord {
            name: format!("{}-ready", step.id),
            result: if failing {
                CheckResult::Failed
            } else {
                CheckResult::Passed
            },
            at: now(),
            evidence: if failing {
                "the pods are not ready".into()
            } else {
                "ready".into()
            },
        }]
    }
}

fn tree() -> Files {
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
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/lab");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files
}

fn identity() -> Identity {
    Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    }
}

fn inputs() -> Inputs {
    Inputs {
        keeper_image: "ghcr.io/tenir-dev/tenir:0.3.0".into(),
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: "https://github.com/acme/record.git".into(),
        default_storage_class: Some("standard".into()),
        gitops_present: true,
        today: None,
        also: Vec::new(),
        registry_endpoints: Vec::new(),
        registry_read: false,
        issuer: Default::default(),
        for_models: None,
    }
}

fn gate(passes: bool) -> Box<GateFn> {
    Box::new(move |_| if passes { Gate::Passed } else { Gate::Pending })
}

fn keeper(
    host: LocalHost,
    failing: Option<&'static str>,
) -> Keeper<LocalHost, GitDir, Applies, Checks> {
    let source = GitDir(host.repository().to_owned());
    Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with(Applies, Checks(failing), inputs())
}

async fn main_record(host: &LocalHost) -> Snapshot {
    record_at(host, &host.head().await.unwrap())
}

/// The record at `head`, such as a pull request's.
fn record_at(host: &LocalHost, head: &Revision) -> Snapshot {
    let (snapshot, errors) = Snapshot::from_git(host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    snapshot
}

/// The open pull request numbered `number`.
async fn open_change(host: &LocalHost, number: u64) -> ChangeStatus {
    host.all_open_changes()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.change.number == number)
        .unwrap()
}

/// Ticks until the keeper has nothing to do, and returns every status.
async fn until_settled<H, S, G, C>(keeper: &Keeper<H, S, G, C>) -> Vec<Status>
where
    H: GitHost + Sync,
    S: tenir_keeper::RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    let mut seen = Vec::new();
    for _ in 0..30 {
        let status = keeper.tick().await;
        let done = matches!(
            status,
            Status::Idle { .. } | Status::HeldBack { .. } | Status::Failed { .. }
        );
        seen.push(status);
        if done {
            return seen;
        }
    }
    panic!("the keeper did not settle: {seen:#?}");
}

#[tokio::test]
async fn builds_the_worker_pool_and_ax_step_by_step() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &tree(), "tenir[bot]", identity(), gate(true)).unwrap();
    let keeper = keeper(host, None);
    let seen = until_settled(&keeper).await;
    assert!(
        matches!(seen.last(), Some(Status::Idle { .. })),
        "{seen:#?}"
    );
    let opened: Vec<String> = seen
        .iter()
        .filter_map(|s| match s {
            Status::Opened { title, .. } => Some(title.clone()),
            _ => None,
        })
        .collect();
    // The worker pool's end is in AX's first step: no pull request between
    // the two components only says that the worker pool is done. AX's end
    // has nothing after it, so it is a pull request of its own.
    assert_eq!(
        opened,
        [
            "Install tenir-workers v1.0.1: the pool step",
            "Install ax 28c414720e32: the database step",
            "Install ax 28c414720e32: the server step",
            "Install ax 28c414720e32: done",
        ]
    );
    // AX's first step, merged: its one commit holds the worker pool's entry.
    let database = tenir_githost::repo::run(
        keeper.host.repository(),
        &[
            "show",
            "--name-only",
            "--format=",
            "tenir/install-ax-28c414720e32-database",
        ],
    )
    .unwrap();
    assert!(
        database
            .lines()
            .any(|p| p == "changelog/lab/install-tenir-workers-v1-0-1.yaml"),
        "{database}"
    );
    assert!(
        keeper
            .host
            .find_change("tenir/install-tenir-workers-v1-0-1-done")
            .await
            .unwrap()
            .is_none()
    );
    let record = main_record(&keeper.host).await;
    let lab = Name::new("lab").unwrap();
    let workers = &record.changelog[&(
        lab.clone(),
        tenir_record::Id::new("install-tenir-workers-v1-0-1").unwrap(),
    )];
    assert_eq!(workers.outcome, Some(Outcome::Done));
    assert!(
        workers
            .steps
            .iter()
            .all(|s| s.result == Some(StepResult::Passed) && !s.checks.is_empty())
    );
    let platform = &record.platforms[&lab];
    for name in ["agent-substrate", "tenir-workers", "ax"] {
        let component = platform.component(name).unwrap_or_else(|| panic!("{name}"));
        assert!(component.change.is_none(), "{name} is done");
    }
    let ax = record
        .changelog
        .iter()
        .find(|((_, id), _)| id.as_str().starts_with("install-ax"))
        .map(|(_, e)| e)
        .unwrap();
    assert_eq!(ax.outcome, Some(Outcome::Done));
    assert!(
        ax.steps
            .iter()
            .all(|s| s.result == Some(StepResult::Passed) && !s.checks.is_empty())
    );
    assert!(
        record
            .files
            .contains_key("platform/lab/system/ax/server.yaml")
    );
    let mismatches = tenir_packs::render::check(
        &record,
        &Index::builtin().unwrap(),
        &tenir_packs::render::ArgoCd,
    );
    assert!(
        mismatches.is_empty(),
        "the gate's render check holds: {mismatches:#?}"
    );
}

#[tokio::test]
async fn a_failed_check_undoes_the_install_and_asks_ops() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &tree(), "tenir[bot]", identity(), gate(true)).unwrap();
    let keeper = keeper(host, Some("ax/database"));
    let seen = until_settled(&keeper).await;
    assert!(
        seen.iter().any(|s| matches!(s, Status::Opened { title, .. } if title.ends_with("the database step failed its checks"))),
        "{seen:#?}"
    );
    let record = main_record(&keeper.host).await;
    let lab = Name::new("lab").unwrap();
    assert!(
        record.platforms[&lab].component("ax").is_none(),
        "AX is undone"
    );
    assert!(
        !record
            .files
            .keys()
            .any(|p| p.starts_with("platform/lab/system/ax/"))
    );
    let decision = record
        .decisions
        .values()
        .find(|d| d.cause == "check/ax/28c414720e32/database")
        .expect("a decision for ops");
    assert!(
        decision.question.contains("the pods are not ready"),
        "{}",
        decision.question
    );
    let again = keeper.tick().await;
    assert!(
        matches!(again, Status::Idle { .. }),
        "AX waits for the decision: {again:?}"
    );
}

#[tokio::test]
async fn a_declined_change_is_not_opened_again() {
    let dir = TempDir::new().unwrap();
    let changelog_only: Box<GateFn> = Box::new(|input| {
        if input.paths.iter().all(|p| p.starts_with("changelog/")) {
            Gate::Passed
        } else {
            Gate::Pending
        }
    });
    let host = LocalHost::create(
        dir.path(),
        &tree(),
        "tenir[bot]",
        identity(),
        changelog_only,
    )
    .unwrap();
    let keeper = keeper(host, None);
    let Status::Opened { change, .. } = keeper.tick().await else {
        panic!("the first step opens");
    };
    let opened = keeper
        .host
        .find_change("tenir/install-tenir-workers-v1-0-1-pool")
        .await
        .unwrap()
        .expect("the change");
    assert_eq!(opened.change.number, change);
    keeper.host.close(&opened.change).unwrap();
    assert!(matches!(keeper.tick().await, Status::Declined { .. }));
    let merged = keeper.tick().await;
    assert!(matches!(merged, Status::Merged { .. }), "{merged:?}");
    let record = main_record(&keeper.host).await;
    let lab = Name::new("lab").unwrap();
    let entry = &record.changelog[&(
        lab.clone(),
        tenir_record::Id::new("install-tenir-workers-v1-0-1").unwrap(),
    )];
    assert_eq!(entry.outcome, Some(Outcome::Declined));
    assert_eq!(entry.steps[0].result, Some(StepResult::Declined));
    assert!(record.platforms[&lab].component("tenir-workers").is_none());
    let next = keeper.tick().await;
    assert!(
        matches!(&next, Status::Opened { title, .. } if title.starts_with("Install ax")),
        "the planner moves past the declined change: {next:?}"
    );
}

/// A gate that passes what touches the changelog alone, and everything once
/// `all` is set.
fn changelog_first(all: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Box<GateFn> {
    Box::new(move |input| {
        if all.load(std::sync::atomic::Ordering::SeqCst)
            || input.paths.iter().all(|p| p.starts_with("changelog/"))
        {
            Gate::Passed
        } else {
            Gate::Pending
        }
    })
}

/// Removes `path` from main in a person's pull request.
async fn remove_from_main(host: &LocalHost, path: &str) {
    let change = host
        .open_change_as(
            tenir_githost::NewChange {
                branch: "avery/take-back".into(),
                title: "Take the decline back".into(),
                body: String::new(),
                files: BTreeMap::from([(path.to_owned(), None)]),
            },
            "avery",
        )
        .unwrap();
    host.merge(&change).await.unwrap();
}

/// A declined first step is in the record. The status names the pull
/// request and the file; once a person removes the file and reopens the
/// pull request, Tenir goes on with it.
#[tokio::test]
async fn a_recorded_decline_is_taken_back_by_its_file_and_reopening() {
    use std::sync::atomic::Ordering;
    let dir = TempDir::new().unwrap();
    let all = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let host = LocalHost::create(
        dir.path(),
        &tree(),
        "tenir[bot]",
        identity(),
        changelog_first(all.clone()),
    )
    .unwrap();
    let keeper = keeper(host, None);
    let Status::Opened { change, .. } = keeper.tick().await else {
        panic!("the first step opens");
    };
    let first = open_change(&keeper.host, change).await.change;
    keeper.host.close(&first).unwrap();
    assert!(matches!(keeper.tick().await, Status::Declined { .. }));
    assert!(matches!(keeper.tick().await, Status::Merged { .. }));
    // The planner moves past it, and the status says how to take it back.
    keeper.tick().await;
    let closed = keeper.closed.lines();
    let entry = "changelog/lab/install-tenir-workers-v1-0-1.yaml";
    assert!(
        closed.iter().any(|l| l.number == Some(change)
            && l.way_back.contains(entry)
            && l.way_back.contains(&format!("then reopen #{change}"))),
        "{closed:#?}"
    );
    // Install ax waits on its gate; out of the way for this test.
    for open in keeper.host.all_open_changes().await.unwrap() {
        keeper.host.close(&open.change).unwrap();
    }

    let before = main_record(&keeper.host).await;
    remove_from_main(&keeper.host, entry).await;
    let after = main_record(&keeper.host).await;
    // The gate lets ops take the decline back by removing its file, and
    // Tenir does not take it back itself.
    for (actor, passes) in [("avery", true), ("tenir[bot]", false)] {
        let pushers = [actor.to_owned()];
        let report = tenir_charter::verdict(
            tenir_charter::Revision {
                snapshot: &before,
                errors: &[],
            },
            tenir_charter::Revision {
                snapshot: &after,
                errors: &[],
            },
            tenir_charter::Request {
                actor,
                pushers: Some(&pushers),
                approvals: &[],
                rendered: true,
                now: now(),
            },
            &Index::builtin().unwrap(),
        );
        assert_eq!(report.passed, passes, "{actor}: {}", report.to_text());
    }
    keeper.host.reopen(&first).unwrap();
    all.store(true, Ordering::SeqCst);
    let next = keeper.tick().await;
    assert!(
        matches!(next, Status::Merged { change: merged, .. } if merged == change),
        "{next:?}"
    );
}

/// Reopened while the record still holds its decline, it cannot merge: the
/// keeper withdraws it, says which file to remove, and opens it again by
/// itself once the file is gone.
#[tokio::test]
async fn a_change_reopened_under_its_recorded_decline_says_what_to_remove() {
    let dir = TempDir::new().unwrap();
    let all = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let host = LocalHost::create(
        dir.path(),
        &tree(),
        "tenir[bot]",
        identity(),
        changelog_first(all),
    )
    .unwrap();
    let keeper = keeper(host, None);
    let Status::Opened { change, title } = keeper.tick().await else {
        panic!("the first step opens");
    };
    let first = open_change(&keeper.host, change).await.change;
    keeper.host.close(&first).unwrap();
    assert!(matches!(keeper.tick().await, Status::Declined { .. }));
    assert!(matches!(keeper.tick().await, Status::Merged { .. }));
    keeper.host.reopen(&first).unwrap();
    let next = keeper.tick().await;
    assert!(
        !matches!(next, Status::Failed { .. } | Status::Waiting { .. }),
        "{next:?}"
    );
    let entry = "changelog/lab/install-tenir-workers-v1-0-1.yaml";
    let comments = keeper.host.comments(&first).await.unwrap();
    assert!(
        comments.iter().any(|c| c.body.contains(entry)),
        "{comments:#?}"
    );
    assert!(open_changes_have_no(&keeper.host, change).await);
    for open in keeper.host.all_open_changes().await.unwrap() {
        keeper.host.close(&open.change).unwrap();
    }
    remove_from_main(&keeper.host, entry).await;
    let again = keeper.tick().await;
    assert!(
        matches!(&again, Status::Opened { change: opened, title: t } if *opened != change && *t == title),
        "{again:?}"
    );
}

async fn open_changes_have_no(host: &LocalHost, number: u64) -> bool {
    host.all_open_changes()
        .await
        .unwrap()
        .iter()
        .all(|c| c.change.number != number)
}

/// Reopened before the record took its decline, it goes on, and the pull
/// request that would record the decline is withdrawn.
#[tokio::test]
async fn a_change_reopened_before_its_decline_is_recorded_goes_on() {
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(
        dir.path(),
        &tree(),
        "tenir[bot]",
        identity(),
        Box::new(|_| Gate::Pending),
    )
    .unwrap();
    let keeper = keeper(host, None);
    let Status::Opened { change, .. } = keeper.tick().await else {
        panic!("the first step opens");
    };
    let first = open_change(&keeper.host, change).await.change;
    keeper.host.close(&first).unwrap();
    assert!(matches!(keeper.tick().await, Status::Declined { .. }));
    assert_eq!(keeper.host.all_open_changes().await.unwrap().len(), 1);
    keeper.host.reopen(&first).unwrap();
    let next = keeper.tick().await;
    assert!(
        matches!(next, Status::Waiting { change: waiting, .. } if waiting == change),
        "{next:?}"
    );
    let open = keeper.host.all_open_changes().await.unwrap();
    assert_eq!(open.len(), 1, "{open:#?}");
    assert_eq!(open[0].change.number, change);
}

#[tokio::test]
async fn a_restart_between_two_steps_carries_on() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &tree(), "tenir[bot]", identity(), gate(true)).unwrap();
    let first = keeper(host, None);
    assert!(matches!(first.tick().await, Status::Opened { .. }));
    assert!(matches!(first.tick().await, Status::Merged { .. }));
    drop(first);
    let again = LocalHost::open(dir.path(), "tenir[bot]", identity(), gate(true)).unwrap();
    let restarted = keeper(again, None);
    let seen = until_settled(&restarted).await;
    assert!(
        matches!(seen.last(), Some(Status::Idle { .. })),
        "{seen:#?}"
    );
    let record = main_record(&restarted.host).await;
    assert!(
        record.platforms[&Name::new("lab").unwrap()]
            .component("ax")
            .is_some()
    );
}

/// Passes every check, and finds `found` where Agent Substrate would go.
struct Surveys(tenir_keeper::adopt::Found);

impl Checker for Surveys {
    async fn check(&self, _: &Name, _: &Component, _: &Pack, step: &Step) -> Vec<CheckRecord> {
        vec![CheckRecord {
            name: format!("{}-ready", step.id),
            result: CheckResult::Passed,
            at: now(),
            evidence: "ready".into(),
        }]
    }
    async fn survey(
        &self,
        _: &Name,
        component: &Component,
        _: &Pack,
    ) -> tenir_keeper::adopt::Found {
        if component.pack.as_str() == "agent-substrate" {
            self.0.clone()
        } else {
            tenir_keeper::adopt::Found::Nothing
        }
    }
}

/// The lab tree before anything is installed.
fn empty_platform() -> Files {
    let mut files = tree();
    let path = "platform/lab/platform.yaml".to_owned();
    let text = String::from_utf8(files[&path].clone().unwrap()).unwrap();
    let head = text.split("components:").next().unwrap();
    files.insert(path, Some(format!("{head}components: []\n").into_bytes()));
    files
}

/// The lab tree's charter and the rest of its record, with no component and
/// none of their generated files.
fn nothing_built() -> Files {
    let mut files = empty_platform();
    files.retain(|path, _| {
        !path.starts_with("platform/lab/system/")
            && !path.starts_with("platform/lab/patches/")
            && path != "platform/lab/REBUILD.md"
    });
    files
}

/// Builds the platform from `files` with Tenir among the components, and
/// checks every revision of main: the keeper's Deployment mounts the
/// certificate for Agent Substrate's router and the router's authority
/// exactly when Agent Substrate's install is done. Where a pull request
/// gives the keeper both, the gate allows the change as what its sources
/// render to. Returns how many revisions had the keeper without them, and
/// with them.
async fn keeper_through_a_build(files: &Files) -> (usize, usize) {
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(dir.path(), files, "tenir[bot]", identity(), gate(true)).unwrap();
    let source = GitDir(host.repository().to_owned());
    let mut inputs = inputs();
    inputs.also = vec!["tenir".into()];
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with(Applies, Checks(None), inputs);
    let mut seen = Vec::new();
    for _ in 0..60 {
        let status = keeper.tick().await;
        let idle = matches!(status, Status::Idle { .. });
        seen.push(status);
        if idle {
            break;
        }
    }
    assert!(
        matches!(seen.last(), Some(Status::Idle { .. })),
        "{seen:#?}"
    );

    let lab = Name::new("lab").unwrap();
    let repository = keeper.host.repository();
    let revisions =
        tenir_githost::repo::run(repository, &["rev-list", "--first-parent", "main"]).unwrap();
    let (mut without, mut with) = (0, 0);
    // From the newest revision to the oldest.
    let mut later: Option<(Snapshot, bool)> = None;
    for revision in revisions.lines() {
        let (record, _) = Snapshot::from_git(repository, revision).unwrap();
        let installed = record.platforms[&lab]
            .component("agent-substrate")
            .is_some_and(|c| c.change.is_none());
        let deployment = record
            .files
            .get("platform/lab/system/tenir/keeper.yaml")
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned());
        for signer in [
            "podidentity.podcert.ate.dev/identity",
            "servicedns.podcert.ate.dev/identity",
        ] {
            let mounts = deployment.as_ref().map(|d| d.contains(signer));
            assert!(
                mounts.is_none_or(|mounts| mounts == installed),
                "at {revision}, with Agent Substrate installed: {installed}, the keeper mounts {signer}: {mounts:?}"
            );
        }
        if let Some((next, true)) = &later
            && (!installed || deployment.is_none())
        {
            let approvals = ["avery".to_owned()];
            let pushers = ["tenir[bot]".to_owned()];
            let report = tenir_charter::verdict(
                tenir_charter::Revision {
                    snapshot: &record,
                    errors: &[],
                },
                tenir_charter::Revision {
                    snapshot: next,
                    errors: &[],
                },
                tenir_charter::Request {
                    actor: "tenir[bot]",
                    pushers: Some(&pushers),
                    approvals: &approvals,
                    rendered: true,
                    now: now(),
                },
                &Index::builtin().unwrap(),
            );
            let keeper = report
                .verdicts
                .iter()
                .find(|v| v.change.contains("platform/lab/system/tenir/keeper.yaml"))
                .unwrap_or_else(|| {
                    panic!("the change brings the keeper's Deployment: {report:#?}")
                });
            assert!(
                matches!(keeper.outcome, tenir_charter::Outcome::Allowed { .. }),
                "{keeper:#?}"
            );
        }
        if deployment.is_none() {
            later = None;
            continue;
        }
        if installed {
            with += 1;
        } else {
            without += 1;
        }
        later = Some((record, installed));
    }
    (without, with)
}

/// On a fresh record the keeper installs Agent Substrate before it takes
/// Tenir into the record, so the keeper's Deployment lands there with the
/// certificate. The keeper that `tenir install` deployed runs without it
/// until then.
#[tokio::test]
async fn on_a_fresh_record_the_keeper_lands_in_it_with_agent_substrate_s_certificate() {
    let (without, with) = keeper_through_a_build(&nothing_built()).await;
    assert_eq!(
        without, 0,
        "no revision has the keeper before Agent Substrate"
    );
    assert!(with > 0, "the record holds the keeper");
}

/// With Tenir in the record before Agent Substrate, the keeper's Deployment
/// gains the certificate in the pull request that ends Agent Substrate's
/// install.
#[tokio::test]
async fn the_keeper_mounts_agent_substrate_s_certificate_once_the_install_is_done() {
    let mut files = nothing_built();
    let platform = "platform/lab/platform.yaml".to_owned();
    let text = String::from_utf8(files[&platform].clone().unwrap()).unwrap();
    let tenir = format!(
        "{}components:\n  - name: tenir\n    pack: tenir\n    version: {}\n    parameters:\n      image: {}\n      recordRepository: {}\n    reason: Ops set the keeper up to carry it.\n",
        text.split("components:").next().unwrap(),
        Index::builtin()
            .unwrap()
            .get("tenir")
            .unwrap()
            .pin
            .version(),
        inputs().keeper_image,
        inputs().record_repository,
    );
    files.insert(platform, Some(tenir.into_bytes()));
    let (record, errors) = Snapshot::from_files(
        files
            .iter()
            .filter_map(|(path, bytes)| bytes.clone().map(|b| (path.clone(), b)))
            .collect(),
    );
    assert!(errors.is_empty(), "{errors:#?}");
    let tree = tenir_packs::render::render(
        &record,
        &Name::new("lab").unwrap(),
        &Index::builtin().unwrap(),
        &tenir_packs::render::ArgoCd,
    )
    .unwrap();
    for (path, bytes) in tree.files {
        files.insert(path.to_string(), Some(bytes));
    }
    let (without, with) = keeper_through_a_build(&files).await;
    assert!(
        without > 0 && with > 0,
        "the keeper ran both before and after Agent Substrate: {without} and {with} revisions"
    );
}

/// On an empty cluster, an Agent Substrate at the pinned release that the
/// cluster runs already is built like the other components, in the first
/// build: what the survey saw is the first evidence of its first step.
#[tokio::test]
async fn a_substrate_at_the_pinned_release_is_built_with_what_the_survey_saw() {
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(
        dir.path(),
        &empty_platform(),
        "tenir[bot]",
        identity(),
        gate(true),
    )
    .unwrap();
    let source = GitDir(host.repository().to_owned());
    let evidence = vec![CheckRecord {
        name: "api-server".into(),
        result: CheckResult::Passed,
        at: now(),
        evidence: "Deployment ate-system/ate-api-server: 2 of 2 ready".into(),
    }];
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with(
        Applies,
        Surveys(tenir_keeper::adopt::Found::Adoptable { evidence }),
        inputs(),
    );
    let seen = until_settled(&keeper).await;
    let opened: Vec<String> = seen
        .iter()
        .filter_map(|s| match s {
            Status::Opened { title, .. } => Some(title.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        opened,
        [
            "Build the platform on lab: 6 steps of 3 components",
            "Build the platform on lab: done",
        ],
        "{seen:#?}"
    );
    let record = main_record(&keeper.host).await;
    let lab = Name::new("lab").unwrap();
    assert!(
        record.platforms[&lab]
            .component("agent-substrate")
            .is_some()
    );
    let entry = record
        .changelog
        .iter()
        .find(|((_, id), _)| id.as_str().starts_with("build-lab-"))
        .map(|(_, e)| e)
        .unwrap();
    assert_eq!(entry.outcome, Some(Outcome::Done));
    let first = &entry.steps[0];
    assert_eq!(first.id.as_str(), "agent-substrate-installer-access");
    assert_eq!(first.checks[0].name, "api-server");
    assert_eq!(first.checks[1].name, "applied");
}

#[tokio::test]
async fn anything_else_found_is_reported_and_tenir_stops() {
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(
        dir.path(),
        &empty_platform(),
        "tenir[bot]",
        identity(),
        gate(true),
    )
    .unwrap();
    let source = GitDir(host.repository().to_owned());
    let difference =
        "Agent Substrate v1.0.0 runs in ate-system, and this release's pack pins v1.0.1".to_owned();
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with(
        Applies,
        Surveys(tenir_keeper::adopt::Found::Foreign {
            difference: difference.clone(),
        }),
        inputs(),
    );
    for _ in 0..2 {
        assert_eq!(
            keeper.tick().await,
            Status::Foreign {
                component: "agent-substrate".into(),
                difference: difference.clone()
            }
        );
    }
    assert!(
        keeper
            .host
            .find_change("tenir/install-agent-substrate-v1-0-1-installer-access")
            .await
            .unwrap()
            .is_none()
    );
}

/// An engine that proposes one patch to AX's PostgreSQL, which renders
/// when it is `true`.
struct Patcher(bool);

impl tenir_engine::Engine for Patcher {
    fn run<'a>(
        &'a self,
        job: &'a tenir_engine::Job,
        _limits: tenir_engine::Limits,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<Option<tenir_engine::Output>, tenir_engine::Error>,
                > + Send
                + 'a,
        >,
    > {
        use tenir_engine::jobs::{PatchOperation, PatchProposal};
        Box::pin(async move {
            Ok(match job {
                tenir_engine::Job::ProposePatch(_) => {
                    Some(tenir_engine::Output::ProposePatch(PatchProposal {
                        target: "ax/StatefulSet/ax-postgres".into(),
                        reason: "the database needs more time to start on this cluster".into(),
                        patch: vec![PatchOperation {
                            op: "add".into(),
                            path: if self.0 {
                                "/metadata/annotations".into()
                            } else {
                                "/metadata/nowhere/at-all".into()
                            },
                            value: Some("{\"tenir.dev/patched\": \"slow-start\"}".into()),
                        }],
                    }))
                }
                _ => None,
            })
        })
    }
}

#[tokio::test]
async fn a_failed_step_brings_the_engine_s_patch_for_ops_to_review() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &tree(), "tenir[bot]", identity(), gate(true)).unwrap();
    let mut keeper = keeper(host, Some("ax/database"));
    keeper.engine = std::sync::Arc::new(Patcher(true));
    let seen = until_settled(&keeper).await;
    let proposed: Vec<String> = keeper
        .host
        .all_open_changes()
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.title)
        .collect();
    assert_eq!(
        proposed,
        ["A patch for ops to review: ax's database step"],
        "it waits for ops: {seen:#?}"
    );
    let change = keeper
        .host
        .find_change("tenir/propose/ax-database")
        .await
        .unwrap()
        .expect("the proposal");
    assert_eq!(
        change.state,
        tenir_githost::State::Open,
        "Tenir does not merge it"
    );
    let record = main_record(&keeper.host).await;
    assert!(
        !record
            .files
            .contains_key("platform/lab/patches/ax-database.yaml"),
        "main has no patch until ops merge it"
    );
}

#[tokio::test]
async fn a_patch_that_does_not_render_is_dropped_and_the_keeper_goes_on() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &tree(), "tenir[bot]", identity(), gate(true)).unwrap();
    let mut keeper = keeper(host, Some("ax/database"));
    keeper.engine = std::sync::Arc::new(Patcher(false));
    let seen = until_settled(&keeper).await;
    assert!(
        matches!(seen.last(), Some(Status::Idle { .. })),
        "{seen:#?}"
    );
    assert!(
        seen.iter().any(|s| matches!(s, Status::Opened { title, .. } if title.ends_with("the database step failed its checks"))),
        "{seen:#?}"
    );
    assert!(keeper.host.all_open_changes().await.unwrap().is_empty());
}

/// Pushes `branch` to the bare repository with one commit on main and no
/// pull request, as a keeper stopped between the push and the pull request
/// leaves it.
fn orphan(bare: &Path, branch: &str) {
    let work = TempDir::new().unwrap();
    let run = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=tenir",
                "-c",
                "user.email=tenir@example.test",
            ])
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
    std::fs::write(w.join("left-behind.txt"), "a push cut short\n").unwrap();
    run(&w, &["add", "-A"]);
    run(&w, &["commit", "-qm", "cut short"]);
    run(
        &w,
        &["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")],
    );
}

/// A branch that a stop between the push and the pull request left is
/// removed, and the change opens.
#[tokio::test]
async fn a_branch_left_without_a_pull_request_does_not_stop_the_change() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &tree(), "tenir[bot]", identity(), gate(false)).unwrap();
    orphan(host.repository(), "tenir/install-tenir-workers-v1-0-1-pool");
    let keeper = keeper(host, None);
    let opened = keeper.tick().await;
    assert!(
        matches!(&opened, Status::Opened { title, .. } if title == "Install tenir-workers v1.0.1: the pool step"),
        "{opened:?}"
    );
    let change = keeper
        .host
        .find_change("tenir/install-tenir-workers-v1-0-1-pool")
        .await
        .unwrap()
        .expect("its pull request");
    assert_eq!(
        change
            .paths
            .iter()
            .filter(|p| *p == "left-behind.txt")
            .count(),
        0,
        "the change holds its own files: {:?}",
        change.paths
    );
}

/// A later step that a person closed without a merge stays closed: Tenir
/// does not push it again. Here it is AX's end, a pull request of its own
/// since nothing starts after it.
#[tokio::test]
async fn a_later_step_a_person_closed_stays_closed() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = TempDir::new().unwrap();
    let passes = Arc::new(AtomicBool::new(true));
    let gate: Box<GateFn> = {
        let passes = passes.clone();
        Box::new(move |_| {
            if passes.load(Ordering::SeqCst) {
                Gate::Passed
            } else {
                Gate::Pending
            }
        })
    };
    let host = LocalHost::create(dir.path(), &tree(), "tenir[bot]", identity(), gate).unwrap();
    let keeper = keeper(host, None);
    for _ in 0..10 {
        if matches!(keeper.tick().await, Status::Opened { title, .. } if title == "Install ax 28c414720e32: the server step")
        {
            break;
        }
    }
    assert!(matches!(keeper.tick().await, Status::Merged { .. }));
    passes.store(false, Ordering::SeqCst);
    let next = keeper.tick().await;
    assert!(
        matches!(&next, Status::Opened { title, .. } if title == "Install ax 28c414720e32: done"),
        "{next:?}"
    );
    let done = keeper
        .host
        .find_change("tenir/install-ax-28c414720e32-done")
        .await
        .unwrap()
        .expect("the later step");
    keeper.host.close(&done.change).unwrap();
    for _ in 0..3 {
        let status = keeper.tick().await;
        assert!(
            matches!(&status, Status::Declined { title, change, way_back } if title == "Install ax 28c414720e32: done" && *change == Some(done.change.number) && way_back.contains(&format!("#{} was closed without a merge", done.change.number)) && way_back.contains("reopen it")),
            "{status:?}"
        );
    }
    let again = keeper
        .host
        .find_change("tenir/install-ax-28c414720e32-done")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.change.number, done.change.number, "not opened again");

    // Reopened, it goes on.
    keeper.host.reopen(&done.change).unwrap();
    let waiting = keeper.tick().await;
    assert!(
        matches!(waiting, Status::Waiting { change, .. } if change == done.change.number),
        "{waiting:?}"
    );
    passes.store(true, Ordering::SeqCst);
    let merged = keeper.tick().await;
    assert!(
        matches!(merged, Status::Merged { change, .. } if change == done.change.number),
        "{merged:?}"
    );
}

/// Writes ops' answer into the decision about `cause` on main.
async fn answer(host: &LocalHost, cause: &str, option: &str) {
    let record = main_record(host).await;
    let (id, _) = record
        .decisions
        .iter()
        .find(|(_, d)| d.cause == cause)
        .unwrap_or_else(|| panic!("a decision about {cause}"));
    let path = format!("decisions/{id}.yaml");
    let text = String::from_utf8(record.files[&path].clone()).unwrap();
    let work = TempDir::new().unwrap();
    let run = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=ops", "-c", "user.email=ops@example.test"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(
        work.path(),
        &["clone", "-q", host.repository().to_str().unwrap(), "w"],
    );
    let w = work.path().join("w");
    std::fs::write(
        w.join(&path),
        format!(
            "{text}answer: {{ option: {option}, by: avery, at: {} }}\n",
            now()
        ),
    )
    .unwrap();
    run(&w, &["commit", "-qam", "ops answer"]);
    run(&w, &["push", "-q", "origin", "HEAD:main"]);
}

/// Ops who leave a failed install out for now see it left out; ops who
/// ask for a retry see the install again.
#[tokio::test]
async fn ops_leave_a_failed_install_out_or_retry_it() {
    for (option, again) in [("leave", false), ("retry", true)] {
        let dir = TempDir::new().unwrap();
        let host =
            LocalHost::create(dir.path(), &tree(), "tenir[bot]", identity(), gate(true)).unwrap();
        let keeper = keeper(host, Some("ax/database"));
        until_settled(&keeper).await;
        let cause = main_record(&keeper.host)
            .await
            .decisions
            .values()
            .find(|d| d.cause.starts_with("check/ax/"))
            .expect("a decision for ops")
            .cause
            .clone();
        answer(&keeper.host, &cause, option).await;
        let mut installs = Vec::new();
        for _ in 0..3 {
            if let Status::Opened { title, .. } = keeper.tick().await {
                installs.push(title);
            }
        }
        assert_eq!(
            installs.iter().any(|t| t.starts_with("Install ax")),
            again,
            "{option}: {installs:?}"
        );
    }
}

/// On an empty cluster whose Argo CD's own step fails, the build is undone
/// whole, and Argo CD stays as `tenir install` applied it. While the failed
/// build waits for ops, nothing is built; once ops answer, the keeper goes
/// on as they said: nothing for now, or the whole build again, Argo CD's
/// steps checked anew.
#[tokio::test]
async fn nothing_is_built_on_a_failed_install_that_waits_for_ops() {
    // A platform with nothing built yet: none of the lab's built files, nor
    // its patch on Agent Substrate's install.
    let mut files = empty_platform();
    files.retain(|path, _| {
        !path.starts_with("platform/lab/system/")
            && !path.starts_with("platform/lab/patches/")
            && path != "platform/lab/REBUILD.md"
    });
    for (option, again) in [("leave", false), ("retry", true)] {
        let dir = TempDir::new().unwrap();
        let host =
            LocalHost::create(dir.path(), &files, "tenir[bot]", identity(), gate(true)).unwrap();
        let source = GitDir(host.repository().to_owned());
        let keeper = Keeper::new(
            Name::new("lab").unwrap(),
            host,
            source,
            Index::builtin().unwrap(),
        )
        .with(
            Applies,
            Checks(Some("argo-cd/argo-cd")),
            Inputs {
                gitops_present: false,
                ..inputs()
            },
        );
        let seen = until_settled(&keeper).await;
        // The lab's built files that an empty platform no longer renders
        // bring decisions of their own; the build's changes are these.
        let build = |t: &String| t.starts_with("Build the platform");
        let opened: Vec<String> = seen
            .iter()
            .filter_map(|s| match s {
                Status::Opened { title, .. } => Some(title.clone()),
                _ => None,
            })
            .filter(build)
            .collect();
        assert_eq!(
            opened,
            [
                "Build the platform on lab: 8 steps of 4 components",
                "Build the platform on lab: the argo-cd-argo-cd step failed its checks",
            ],
            "{seen:#?}"
        );
        let record = main_record(&keeper.host).await;
        let lab = Name::new("lab").unwrap();
        let names: Vec<&str> = record.platforms[&lab]
            .components
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(
            names,
            ["argo-cd"],
            "Argo CD stays as tenir install applied it"
        );
        let waits = keeper.tick().await;
        assert!(
            matches!(waits, Status::HeldBack { .. }),
            "the platform waits for the decision: {waits:?}"
        );
        answer(&keeper.host, "check/argo-cd/v3.6.1/argo-cd", option).await;
        let mut next = Vec::new();
        for _ in 0..3 {
            if let Status::Opened { title, .. } = keeper.tick().await
                && build(&title)
            {
                next.push(title);
            }
        }
        assert_eq!(
            next.first()
                .is_some_and(|t| t == "Build the platform on lab: 8 steps of 4 components"),
            again,
            "{option}: {next:?}"
        );
    }
}

/// The built tree, with no workload left: its components are removed.
fn built_without_workloads() -> Files {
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
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/built");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files.retain(|path, _| !path.starts_with("workloads/"));
    files
}

/// Fails the step named, as `component/step`, the first `times` it is
/// checked, and passes it after.
struct FailsAtFirst {
    step: &'static str,
    times: std::sync::Mutex<u32>,
}

impl Checker for FailsAtFirst {
    async fn check(
        &self,
        _: &Name,
        component: &Component,
        _: &Pack,
        step: &Step,
    ) -> Vec<CheckRecord> {
        let mut left = self.times.lock().unwrap();
        let failing = self.step == format!("{}/{}", component.name, step.id) && *left > 0;
        if failing {
            *left -= 1;
        }
        vec![CheckRecord {
            name: format!("{}-ready", step.id),
            result: if failing {
                CheckResult::Failed
            } else {
                CheckResult::Passed
            },
            at: now(),
            evidence: if failing {
                "the pods are not gone".into()
            } else {
                "gone".into()
            },
        }]
    }
}

/// A failed step whose undo leaves platform.yaml as it is still reaches
/// ops: its change merges before the change goes on, even when the step
/// would pass when checked again.
#[tokio::test]
async fn a_failed_step_that_leaves_the_platform_as_it_is_reaches_ops() {
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(
        dir.path(),
        &built_without_workloads(),
        "tenir[bot]",
        identity(),
        gate(true),
    )
    .unwrap();
    let source = GitDir(host.repository().to_owned());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with(
        Applies,
        FailsAtFirst {
            step: "ax/remove",
            times: std::sync::Mutex::new(1),
        },
        inputs(),
    );
    let seen = until_settled(&keeper).await;
    let titles: Vec<&str> = seen
        .iter()
        .filter_map(|s| match s {
            Status::Opened { title, .. } => Some(title.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        titles
            .iter()
            .any(|t| t.ends_with("the remove step failed its checks")),
        "{seen:#?}"
    );
    assert!(
        !titles
            .iter()
            .any(|t| t.starts_with("Remove ax") && t.ends_with(": done")),
        "the removal does not go on past its failure: {seen:#?}"
    );
    assert!(
        keeper.host.all_open_changes().await.unwrap().is_empty(),
        "nothing is left open: {seen:#?}"
    );
    let record = main_record(&keeper.host).await;
    assert!(
        record
            .decisions
            .values()
            .any(|d| d.cause.starts_with("check/ax/") && d.is_open()),
        "ops have the decision"
    );
    // Nor does it end with the next change: AX's removal is not done.
    assert!(
        record
            .changelog
            .iter()
            .filter(|((_, id), _)| id.as_str().starts_with("remove-ax"))
            .all(|(_, entry)| entry.outcome != Some(Outcome::Done)),
        "{:#?}",
        record.changelog.keys()
    );
}

/// The engine never reports the head applied and healthy.
struct NeverHealthy;

impl GitOpsEngine for NeverHealthy {
    async fn applied(&self, _: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        Ok(Applied {
            revision: Some(revision.to_owned()),
            synced: true,
            healthy: false,
            message: Some("Deployment tenir-workers is Progressing".into()),
        })
    }
}

/// A step whose objects never become healthy fails its checks once its
/// time is up, and is undone, with a decision for ops.
#[tokio::test]
async fn a_step_whose_objects_stay_unhealthy_fails_when_its_time_is_up() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &tree(), "tenir[bot]", identity(), gate(true)).unwrap();
    let source = GitDir(host.repository().to_owned());
    let mut keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with(NeverHealthy, Checks(None), inputs());
    // Within its time, it waits.
    assert!(matches!(keeper.tick().await, Status::Opened { .. }));
    assert!(matches!(keeper.tick().await, Status::Merged { .. }));
    let waiting = keeper.tick().await;
    assert!(
        matches!(&waiting, Status::Applying { why, .. } if why.contains("Progressing")),
        "{waiting:?}"
    );
    // Its time is up.
    keeper.apply_within = std::time::Duration::ZERO;
    let failed = keeper.tick().await;
    assert!(
        matches!(&failed, Status::Opened { title, .. } if title == "Install tenir-workers v1.0.1: the pool step failed its checks"),
        "{failed:?}"
    );
    assert!(matches!(keeper.tick().await, Status::Merged { .. }));
    let record = main_record(&keeper.host).await;
    let lab = Name::new("lab").unwrap();
    assert!(
        record.platforms[&lab].component("tenir-workers").is_none(),
        "the install is undone"
    );
    let decision = record
        .decisions
        .values()
        .find(|d| d.cause.starts_with("check/tenir-workers/"))
        .expect("a decision for ops");
    assert!(
        decision.question.contains("did not report")
            && decision
                .question
                .contains("synced and healthy within 0m of the step's merge (#"),
        "{}",
        decision.question
    );
}

/// Passes every check, and says that the step's Job was tried.
struct Tried;

impl Checker for Tried {
    async fn check(
        &self,
        cluster: &Name,
        component: &Component,
        pack: &Pack,
        step: &Step,
    ) -> Vec<CheckRecord> {
        Checks(None).check(cluster, component, pack, step).await
    }

    async fn tried(&self, _: &Name, _: &Component, _: &Pack, _: &Step) -> Vec<CheckRecord> {
        vec![CheckRecord {
            name: "installed".into(),
            result: CheckResult::Failed,
            at: now(),
            evidence: "the Job failed after 3 tries".into(),
        }]
    }
}

/// A step that was not applied in its time says how often its Job was tried.
#[tokio::test]
async fn a_step_not_applied_in_its_time_says_how_often_its_job_was_tried() {
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(
        dir.path(),
        &tree(),
        "tenir[bot]",
        identity(),
        Box::new(|_| Gate::Passed),
    )
    .unwrap();
    let source = GitDir(host.repository().to_owned());
    let mut keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with(NeverHealthy, Tried, inputs());
    assert!(matches!(keeper.tick().await, Status::Opened { .. }));
    assert!(matches!(keeper.tick().await, Status::Merged { .. }));
    keeper.apply_within = std::time::Duration::ZERO;
    assert!(matches!(keeper.tick().await, Status::Opened { .. }));
    assert!(matches!(keeper.tick().await, Status::Merged { .. }));
    let record = main_record(&keeper.host).await;
    let decision = record
        .decisions
        .values()
        .find(|d| d.cause.starts_with("check/tenir-workers/"))
        .expect("a decision for ops");
    assert!(
        decision.question.contains("the Job failed after 3 tries"),
        "{}",
        decision.question
    );
}

/// Argo CD got the application again only now, as when Tenir was taken off
/// in the middle of a change and installed again.
struct FollowedSince(jiff::Timestamp);

impl GitOpsEngine for FollowedSince {
    async fn applied(&self, app: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        NeverHealthy.applied(app, revision).await
    }

    async fn since(&self, _: &AppRef) -> Result<Option<jiff::Timestamp>, tenir_cluster::Error> {
        Ok(Some(self.0))
    }
}

/// A change that Tenir was taken off in the middle of is not undone the
/// moment Tenir is back.
#[tokio::test]
async fn a_change_goes_on_when_tenir_is_installed_again_long_after() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &tree(), "tenir[bot]", identity(), gate(true)).unwrap();
    let source = GitDir(host.repository().to_owned());
    let followed = FollowedSince(jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1));
    let mut keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with(followed, Checks(None), inputs());
    assert!(matches!(keeper.tick().await, Status::Opened { .. }));
    assert!(matches!(keeper.tick().await, Status::Merged { .. }));
    // The step's own time is up.
    keeper.apply_within = std::time::Duration::ZERO;
    let waiting = keeper.tick().await;
    assert!(matches!(&waiting, Status::Applying { .. }), "{waiting:?}");
}

/// A step that waits for ops' approval has all of its time to be applied
/// once it merges: approved an hour after Tenir opened it, it waits for its
/// objects rather than failing at the first look. Its time is up only from
/// the merge, and its evidence says so.
#[tokio::test]
async fn a_step_merged_an_hour_after_it_started_still_gets_its_time() {
    let dir = TempDir::new().unwrap();
    // The gate passes once someone has approved, as a charter that asks would.
    let host = LocalHost::create(
        dir.path(),
        &tree(),
        "tenir[bot]",
        identity(),
        Box::new(|input| {
            if input.approvals.is_empty() {
                Gate::Pending
            } else {
                Gate::Passed
            }
        }),
    )
    .unwrap();
    let source = GitDir(host.repository().to_owned());
    let mut keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with(NeverHealthy, Checks(None), inputs());
    let opened = keeper.tick().await;
    let Status::Opened { change, .. } = opened else {
        panic!("{opened:?}");
    };
    assert!(matches!(keeper.tick().await, Status::Waiting { .. }));

    // Ops approve an hour after Tenir opened the step: its changelog entry
    // says it started an hour before.
    let step = open_change(&keeper.host, change).await;
    let path = step
        .paths
        .iter()
        .find(|p| p.starts_with("changelog/"))
        .unwrap()
        .clone();
    let Ok(RecordPath::ChangelogEntry { cluster, entry: id }) = RecordPath::parse(&path) else {
        panic!("{path}");
    };
    let key = (cluster, id);
    let mut entry = record_at(&keeper.host, &step.head).changelog[&key].clone();
    let hour_before = Timestamp::from_jiff(
        entry
            .opened_at
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(1))
            .unwrap(),
    );
    entry.opened_at = hour_before;
    entry.steps[0].started_at = hour_before;
    let rewritten = serde_saphyr::to_string(&entry).unwrap().into_bytes();
    keeper
        .host
        .push_to_change(&step.change, BTreeMap::from([(path, Some(rewritten))]))
        .await
        .unwrap();
    keeper.host.approve(&step.change, "avery").unwrap();
    assert!(matches!(keeper.tick().await, Status::Merged { .. }));

    // Its time runs from the merge, just now, so it waits for its objects.
    let waiting = keeper.tick().await;
    assert!(
        matches!(&waiting, Status::Applying { why, .. } if why.contains("Progressing")),
        "{waiting:?}"
    );

    // Its time from the merge is up: it fails, naming the merge.
    keeper.apply_within = std::time::Duration::ZERO;
    let failed = keeper.tick().await;
    let Status::Opened {
        change: undo,
        title,
    } = &failed
    else {
        panic!("{failed:?}");
    };
    assert_eq!(
        title,
        "Install tenir-workers v1.0.1: the pool step failed its checks"
    );
    let undoing = record_at(&keeper.host, &open_change(&keeper.host, *undo).await.head);
    let checks = &undoing.changelog[&key].steps[0].checks;
    assert!(
        checks.iter().any(|c| c.name == "applied"
            && c.result == CheckResult::Failed
            && c.evidence.contains(&format!(
                "synced and healthy within 0m of the step's merge (#{change} at "
            ))),
        "{checks:#?}"
    );
}

/// A revert goes back to where the change began, though something else
/// landed on main before its step was checked, and reverts only what the
/// change moved.
#[tokio::test]
async fn a_revert_goes_back_to_where_the_change_began() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &tree(), "tenir[bot]", identity(), gate(true)).unwrap();
    let keeper = keeper(host, None);
    assert!(matches!(keeper.tick().await, Status::Opened { .. }));
    assert!(matches!(keeper.tick().await, Status::Merged { .. }));
    // Something else lands on main before the step is checked.
    let work = TempDir::new().unwrap();
    let git = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=ops", "-c", "user.email=ops@example.test"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(
        work.path(),
        &[
            "clone",
            "-q",
            keeper.host.repository().to_str().unwrap(),
            "w",
        ],
    );
    let w = work.path().join("w");
    std::fs::write(w.join("README.md"), "the lab\n").unwrap();
    git(&w, &["add", "-A"]);
    git(&w, &["commit", "-qm", "a note"]);
    git(&w, &["push", "-q", "origin", "HEAD:main"]);
    until_settled(&keeper).await;
    let record = main_record(&keeper.host).await;
    let lab = Name::new("lab").unwrap();
    assert!(record.platforms[&lab].component("ax").is_some());
    let source = GitDir(keeper.host.repository().to_owned());
    let reverted =
        tenir_keeper::execute::reverting(&source, &record, &lab, "install-tenir-workers-v1-0-1")
            .await
            .unwrap()
            .expect("a revert");
    assert!(
        reverted.component("tenir-workers").is_none(),
        "the install's revert takes the component out: {reverted:#?}"
    );
    assert!(
        reverted.component("ax").is_some(),
        "and leaves what came after it"
    );
}

/// On GitHub an approval starts no run of the gate, so the verdict that a
/// step of Tenir's waits on stands until something runs it. Once the step
/// gains an approval, the keeper asks the gate to judge it again: once for
/// the head and the approvals it sees, never while nobody has approved, and
/// not again on the next ticks.
#[tokio::test]
async fn an_approval_on_a_waiting_step_asks_the_gate_to_run_once() {
    let dir = TempDir::new().unwrap();
    // The gate passes once ops' avery has approved, as the charter asks.
    let host = LocalHost::create(
        dir.path(),
        &tree(),
        "tenir[bot]",
        identity(),
        Box::new(|input| {
            if input.approvals.iter().any(|a| a == "avery") {
                Gate::Passed
            } else {
                Gate::Failed {
                    summary: "Not every change is allowed yet".into(),
                }
            }
        }),
    )
    .unwrap()
    .judging_on_runs();
    let keeper = keeper(host, None);
    let opened = keeper.tick().await;
    let Status::Opened { change, .. } = opened else {
        panic!("{opened:?}");
    };
    let step = open_change(&keeper.host, change).await;
    let runs = || keeper.host.gate_runs(&step.change).unwrap();

    // Nobody has approved: the step waits, and the gate is not asked.
    for _ in 0..3 {
        let waiting = keeper.tick().await;
        assert!(matches!(waiting, Status::Waiting { .. }), "{waiting:?}");
    }
    assert!(runs().is_empty());

    // An approval that the gate does not count: one request, and no second
    // one for the same head on the ticks after it.
    keeper.host.approve(&step.change, "blake").unwrap();
    for _ in 0..3 {
        let waiting = keeper.tick().await;
        assert!(matches!(waiting, Status::Waiting { .. }), "{waiting:?}");
    }
    assert_eq!(runs(), vec![step.head.clone()]);

    // Ops approve. The approval alone leaves the verdict as it was.
    keeper.host.approve(&step.change, "avery").unwrap();
    assert!(matches!(
        open_change(&keeper.host, change).await.gate,
        Gate::Failed { .. }
    ));
    let asked = keeper.tick().await;
    assert!(matches!(asked, Status::Waiting { .. }), "{asked:?}");
    assert_eq!(runs(), vec![step.head.clone(), step.head.clone()]);

    // The gate's new verdict passes the step, and the keeper merges it.
    let merged = keeper.tick().await;
    assert!(
        matches!(merged, Status::Merged { change: c, .. } if c == change),
        "{merged:?}"
    );
    assert_eq!(runs().len(), 2);
}

/// The gate as `tenir verify` runs it, with the approvals given.
fn judged() -> Box<GateFn> {
    Box::new(|input| {
        let asked = tenir_packs::gate::Asked {
            actor: input.actor,
            pushers: Some(input.pushers),
            approvals: input.approvals,
            now: now(),
        };
        match tenir_packs::gate::judge(
            input.repository,
            &input.base.0,
            &input.head.0,
            asked,
            &Index::builtin().unwrap(),
            &|_, _| Vec::new(),
        ) {
            Ok(report) if report.passed => Gate::Passed,
            Ok(report) => Gate::Failed {
                summary: report.to_text(),
            },
            Err(summary) => Gate::Failed { summary },
        }
    })
}

/// A build step by step on a cluster that runs Agent Substrate already,
/// judged by the gate as `tenir verify` judges it, with ops approving what
/// waits for them: no pull request between the worker pool and AX only says
/// that the worker pool is done. The one that closes its entry, AX's first
/// step, waits for ops for AX's install alone: the worker pool's end in it
/// is Tenir's own note and changelog, as in a pull request of its own.
#[tokio::test]
async fn a_build_opens_no_pull_request_only_to_say_done_between_two_components() {
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(dir.path(), &tree(), "tenir[bot]", identity(), judged()).unwrap();
    let keeper = keeper(host, None);
    let mut opened = Vec::new();
    let mut approved = Vec::new();
    for _ in 0..60 {
        match keeper.tick().await {
            Status::Opened { title, .. } => opened.push(title),
            Status::Waiting {
                change,
                title,
                gate,
            } => {
                let Gate::Failed { summary } = &gate else {
                    panic!("{title}: {gate:?}");
                };
                assert!(summary.contains("approval from ops"), "{title}: {summary}");
                if title == "Install ax 28c414720e32: the database step" {
                    let step = open_change(&keeper.host, change).await;
                    let base = keeper.host.head().await.unwrap();
                    let report = tenir_packs::gate::judge(
                        keeper.host.repository(),
                        &base.0,
                        &step.head.0,
                        tenir_packs::gate::Asked {
                            actor: "tenir[bot]",
                            pushers: Some(&["tenir[bot]".to_owned()]),
                            approvals: &[],
                            now: now(),
                        },
                        &Index::builtin().unwrap(),
                        &|_, _| Vec::new(),
                    )
                    .unwrap();
                    let outcome = |change: &str| {
                        report
                            .verdicts
                            .iter()
                            .find(|v| v.change == change)
                            .map(|v| v.outcome.clone())
                            .unwrap_or_else(|| panic!("{change}: {}", report.to_text()))
                    };
                    assert!(matches!(
                        outcome("component lab/tenir-workers noted: change"),
                        tenir_charter::Outcome::Allowed { .. }
                    ));
                    assert!(matches!(
                        outcome("changelog lab/install-tenir-workers-v1-0-1 grew"),
                        tenir_charter::Outcome::Allowed { .. }
                    ));
                    for waiting in report
                        .verdicts
                        .iter()
                        .filter(|v| matches!(v.outcome, tenir_charter::Outcome::Needs { .. }))
                    {
                        assert!(
                            waiting.change.starts_with("component lab/ax "),
                            "{}",
                            report.to_text()
                        );
                    }
                }
                keeper
                    .host
                    .approve(&open_change(&keeper.host, change).await.change, "avery")
                    .unwrap();
                approved.push(title);
            }
            Status::Idle { .. } => break,
            Status::Failed { error } => panic!("{error}"),
            _ => {}
        }
    }
    assert_eq!(
        opened,
        [
            "Install tenir-workers v1.0.1: the pool step",
            "Install ax 28c414720e32: the database step",
            "Install ax 28c414720e32: the server step",
            "Install ax 28c414720e32: done",
        ]
    );
    // AX's end needs nobody: it changes no class.
    assert_eq!(
        approved,
        [
            "Install tenir-workers v1.0.1: the pool step",
            "Install ax 28c414720e32: the database step",
            "Install ax 28c414720e32: the server step",
        ]
    );
    let record = main_record(&keeper.host).await;
    let lab = Name::new("lab").unwrap();
    for name in ["tenir-workers", "ax"] {
        assert!(
            record.platforms[&lab]
                .component(name)
                .unwrap()
                .change
                .is_none()
        );
    }
}

/// A person who closes the pull request that ends one change and starts the
/// next declines the next one alone: the end then goes in a pull request of
/// its own, as before, and the next change is recorded as declined.
#[tokio::test]
async fn closing_the_pull_request_that_ends_a_change_declines_only_the_next() {
    let dir = TempDir::new().unwrap();
    // AX's files wait for a person; everything else passes.
    let holds_ax: Box<GateFn> = Box::new(|input| {
        if input
            .paths
            .iter()
            .any(|p| p.starts_with("platform/lab/system/ax/"))
        {
            Gate::Pending
        } else {
            Gate::Passed
        }
    });
    let host = LocalHost::create(dir.path(), &tree(), "tenir[bot]", identity(), holds_ax).unwrap();
    let keeper = keeper(host, None);
    let mut first = None;
    for _ in 0..20 {
        if let Status::Waiting { change, title, .. } = keeper.tick().await {
            assert_eq!(title, "Install ax 28c414720e32: the database step");
            first = Some(change);
            break;
        }
    }
    let first = open_change(&keeper.host, first.expect("AX's first step waits")).await;
    keeper.host.close(&first.change).unwrap();
    let seen = until_settled(&keeper).await;
    let opened: Vec<&str> = seen
        .iter()
        .filter_map(|s| match s {
            Status::Opened { title, .. } => Some(title.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(opened, ["Install tenir-workers v1.0.1: done"], "{seen:#?}");
    let record = main_record(&keeper.host).await;
    let lab = Name::new("lab").unwrap();
    let entry = |id: &str| &record.changelog[&(lab.clone(), tenir_record::Id::new(id).unwrap())];
    assert_eq!(
        entry("install-tenir-workers-v1-0-1").outcome,
        Some(Outcome::Done)
    );
    assert_eq!(
        entry("install-ax-28c414720e32").outcome,
        Some(Outcome::Declined)
    );
    let platform = &record.platforms[&lab];
    assert!(
        platform
            .component("tenir-workers")
            .unwrap()
            .change
            .is_none()
    );
    assert!(platform.component("ax").is_none());
}
