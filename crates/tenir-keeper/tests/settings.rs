// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The settings changes of a platform that has or had an agent, through the
//! keeper's ticks on a local Git host: what opens first, what a decline
//! holds and says, how the record moving on lets the plan go on, a change
//! that main moved past built again, and the worker pool's change that
//! pauses the schedules and waits for the runs before it reaches the
//! cluster.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use tempfile::TempDir;
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine};
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{ChangeStatus, Files, Gate, GitHost, NewChange};
use tenir_keeper::execute::Checker;
use tenir_keeper::plan::{Inputs, plan};
use tenir_keeper::runs::{RunSummary, RunsError};
use tenir_keeper::{GitDir, Keeper, Status, now};
use tenir_packs::model::Step;
use tenir_packs::render::{ArgoCd, render};
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, CheckResult, Outcome};
use tenir_record::charter::WorkloadType;
use tenir_record::platform::{Component, Platform};
use tenir_record::values::WorkloadRef;
use tenir_record::{Name, Snapshot};

fn lab() -> Name {
    Name::new("lab").unwrap()
}

fn inputs() -> Inputs {
    Inputs {
        keeper_image: format!("ghcr.io/tenir-dev/tenir:0.4.0@sha256:{}", "1".repeat(64)),
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: "https://github.com/acme/record.git".into(),
        default_storage_class: Some("standard".into()),
        gitops_present: true,
        today: None,
        also: Vec::new(),
        registry_endpoints: Vec::new(),
        registry_read: false,
    }
}

/// Argo CD, which has applied whatever is asked.
struct Applies;

impl GitOpsEngine for Applies {
    async fn applied(&self, _: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        Ok(Applied {
            synced: true,
            revision: Some(revision.to_owned()),
            healthy: true,
            message: None,
        })
    }
}

/// Every check passes.
struct Passes;

impl Checker for Passes {
    async fn check(&self, _: &Name, _: &Component, _: &Pack, step: &Step) -> Vec<CheckRecord> {
        vec![CheckRecord {
            name: format!("{}-checks", step.id),
            result: CheckResult::Passed,
            at: now(),
            evidence: "ready".into(),
        }]
    }
}

/// A run of every workload is running while the flag holds.
#[derive(Clone, Default)]
struct Running(Arc<Mutex<bool>>);

impl tenir_keeper::runs::Runs for Running {
    fn start<'a>(
        &'a self,
        _: &'a WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<String, RunsError>> + Send + 'a>> {
        Box::pin(async { Ok("unused".into()) })
    }
    fn list<'a>(
        &'a self,
        _: &'a WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<RunSummary>, RunsError>> + Send + 'a>> {
        Box::pin(async move {
            Ok(if *self.0.lock().unwrap() {
                vec![RunSummary {
                    job: "notes-20261120t0600".into(),
                    started: None,
                    state: "running".into(),
                    result: None,
                }]
            } else {
                Vec::new()
            })
        })
    }
}

/// `growth/release-notes`, placed with its schedule.
const PLACED: &str = r#"
workload: growth/release-notes
image: ghcr.io/acme/agents/release-notes:wrap-9f2c1b7e4a3d5f60-8a9764c86e3131b2@sha256:2222222222222222222222222222222222222222222222222222222222222222
original: ghcr.io/acme/agents/release-notes@sha256:9f2c1b7e4a3d5f6081726354a5b6c7d8e9f0a1b2c3d4e5f60718293a4b5c6d7e
command: [/agent]
schedule: "0 7 * * 1-5"
finishWithin: 10m
allocation: { cpu: "1", memory: 2Gi, atOnce: 1 }
reach:
  hosts: [api.github.com]
"#;

type Keeps = Keeper<LocalHost, GitDir, Applies, Passes>;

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
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/agents");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files
}

/// The `agents` tree with its workloads as `keep` leaves them, plus a copy
/// of its agent as `claims/helper` when `second_team`, on a platform built
/// for the workloads `built_for` keeps, with the generated files as the
/// sources render them.
fn record(
    keep: impl Fn(WorkloadType) -> bool,
    second_team: bool,
    built_for: impl Fn(&WorkloadRef, WorkloadType) -> bool,
) -> Files {
    let mut files = tree();
    files.retain(|path, _| {
        !(path.starts_with("platform/lab/system/") || path == "platform/lab/REBUILD.md")
    });
    let snapshot = |files: &Files| {
        let (record, errors) = Snapshot::from_files(
            files
                .iter()
                .filter_map(|(path, bytes)| Some((path.clone(), bytes.clone()?)))
                .collect(),
        );
        assert!(errors.is_empty(), "{errors:#?}");
        record
    };
    if second_team {
        let copies: Vec<(String, Vec<u8>)> = files
            .iter()
            .filter(|(path, _)| path.starts_with("workloads/growth/release-helper/"))
            .map(|(path, bytes)| {
                let text = String::from_utf8(bytes.clone().unwrap()).unwrap();
                (
                    path.replace(
                        "workloads/growth/release-helper/",
                        "workloads/claims/helper/",
                    ),
                    text.replace("team: growth\n", "team: claims\n")
                        .into_bytes(),
                )
            })
            .collect();
        for (path, bytes) in copies {
            files.insert(path, Some(bytes));
        }
    }
    // The platform as a build for `built_for` left it.
    let mut built = snapshot(&files);
    built
        .workloads
        .retain(|workload, dir| built_for(workload, dir.workload.workload_type));
    built.platforms.get_mut(&lab()).unwrap().components.clear();
    let components: Vec<Component> = plan(&built, &lab(), &Index::builtin().unwrap(), &inputs())
        .components
        .into_iter()
        .map(|p| p.component)
        .collect();
    let mut platform: Platform = built.platforms[&lab()].clone();
    platform.components = components;
    // The task placed, with its schedule, where the build left it.
    if built_for(
        &WorkloadRef::parse("growth/release-notes").unwrap(),
        WorkloadType::Task,
    ) {
        platform.workloads = vec![serde_saphyr::from_str(PLACED).unwrap()];
    }
    files.insert(
        "platform/lab/platform.yaml".into(),
        Some(serde_saphyr::to_string(&platform).unwrap().into_bytes()),
    );
    // The workloads the record holds now.
    let now = snapshot(&files);
    for (workload, dir) in &now.workloads {
        if !keep(dir.workload.workload_type) {
            let prefix = format!("workloads/{}/{}/", workload.team, workload.name);
            files.retain(|path, _| !path.starts_with(&prefix));
        }
    }
    let generated = render(
        &snapshot(&files),
        &lab(),
        &Index::builtin().unwrap(),
        &ArgoCd,
    )
    .unwrap();
    for (path, bytes) in generated.files {
        files.insert(path.to_string(), Some(bytes));
    }
    files
}

fn keeper(dir: &TempDir, files: &Files) -> Keeps {
    keeper_running(dir, files, Running::default())
}

fn keeper_running(dir: &TempDir, files: &Files, runs: Running) -> Keeps {
    let host = LocalHost::create(
        dir.path(),
        files,
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|_| Gate::Passed),
    )
    .unwrap();
    let source = GitDir(host.repository().to_owned());
    Keeper::new(lab(), host, source, Index::builtin().unwrap())
        .with(Applies, Passes, inputs())
        .with_runs(Arc::new(runs))
}

fn all(_: WorkloadType) -> bool {
    true
}

fn built_for_all(_: &WorkloadRef, _: WorkloadType) -> bool {
    true
}

fn built_for_tasks(_: &WorkloadRef, kind: WorkloadType) -> bool {
    kind == WorkloadType::Task
}

fn tasks(kind: WorkloadType) -> bool {
    kind == WorkloadType::Task
}

async fn head(keeper: &Keeps) -> Snapshot {
    let head = keeper.host.head().await.unwrap();
    let (record, errors) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

async fn open(keeper: &Keeps) -> Vec<ChangeStatus> {
    keeper.host.all_open_changes().await.unwrap()
}

/// The open pull request titled `title`.
async fn titled(keeper: &Keeps, title: &str) -> ChangeStatus {
    let open = open(keeper).await;
    open.iter()
        .find(|c| c.title == title)
        .cloned()
        .unwrap_or_else(|| panic!("{title:?} in {open:#?}"))
}

/// A pull request's body, as the local host keeps it.
fn body(dir: &TempDir, change: &ChangeStatus) -> String {
    let file = dir
        .path()
        .join(format!("pulls/{}.json", change.change.number));
    let pull: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    pull["body"].as_str().unwrap().to_owned()
}

/// A file of an open pull request, as its branch holds it.
fn shown(keeper: &Keeps, branch: &str, path: &str) -> String {
    let shown = std::process::Command::new("git")
        .arg("-C")
        .arg(keeper.host.repository())
        .args(["show", &format!("{branch}:{path}")])
        .output()
        .unwrap();
    assert!(shown.status.success(), "{branch}:{path}");
    String::from_utf8(shown.stdout).unwrap()
}

/// Ticks until the keeper opens a pull request, and gives its title. Its
/// own pull requests merge, since the gate passes them.
async fn next_opened(keeper: &Keeps) -> String {
    for _ in 0..12 {
        match keeper.tick().await {
            Status::Opened { title, .. } => return title,
            Status::Failed { error } => panic!("{error}"),
            _ => {}
        }
    }
    panic!("nothing opened: {:#?}", open(keeper).await);
}

/// A person's commit on main: what `files` change, merged at once.
async fn person_commits(keeper: &Keeps, files: Files) {
    let change = keeper
        .host
        .open_change_as(
            NewChange {
                branch: "alice/change".into(),
                title: "A person's change".into(),
                body: String::new(),
                files,
            },
            "alice",
        )
        .unwrap();
    keeper.host.merge(&change).await.unwrap();
}

/// The files that take the agent `growth/release-helper` off the record,
/// with what renders from it.
fn retire_agent(record: &Snapshot) -> Files {
    let mut next = record.clone();
    let helper = WorkloadRef::parse("growth/release-helper").unwrap();
    next.workloads.remove(&helper);
    let mut files: Files = record
        .files
        .keys()
        .filter(|path| path.starts_with("workloads/growth/release-helper/"))
        .map(|path| (path.clone(), None))
        .collect();
    next.files
        .retain(|path, _| !path.starts_with("workloads/growth/release-helper/"));
    let tree = render(&next, &lab(), &Index::builtin().unwrap(), &ArgoCd).unwrap();
    for (path, bytes) in &tree.files {
        let path = path.to_string();
        if record.files.get(&path) != Some(bytes) {
            files.insert(path, Some(bytes.clone()));
        }
    }
    for path in record.files.keys() {
        if path.starts_with("platform/lab/")
            && !path.ends_with("platform.yaml")
            && !path.contains("/patches/")
            && !tree.files.keys().any(|p| p.to_string() == *path)
        {
            files.insert(path.clone(), None);
        }
    }
    files
}

/// The tick's status after a decline: it names the settings change and
/// says what waits behind it and why.
fn holds(status: &Status) -> String {
    match status {
        Status::Declined { way_back, .. } => way_back.clone(),
        other => panic!("{other:?}"),
    }
}

/// The first agent on a platform of tasks: Agent Substrate's settings come
/// first. Ops close them, so the record takes the decline, and the door's
/// install waits, and the status says why. Once the agent retires again,
/// the plan no longer asks those values, and nothing waits on them.
#[tokio::test]
async fn a_declined_settings_change_holds_the_door_s_install_until_the_agent_retires() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(&dir, &record(all, false, built_for_tasks));
    assert_eq!(
        next_opened(&keeper).await,
        "Change agent-substrate's settings on lab"
    );
    let change = titled(&keeper, "Change agent-substrate's settings on lab").await;
    assert!(
        change.change.branch.contains("settings-agent-substrate-"),
        "{}",
        change.change.branch
    );
    keeper.host.close(&change.change).unwrap();
    // The record takes the decline, as a component's change's.
    let status = keeper.tick().await;
    let said = holds(&status);
    for words in [
        "door's install waits on it, with every other change of the plan",
        "the router would not admit the door",
        "team growth would have no atespace for its session driver",
        "To let Tenir go on, reopen it.",
    ] {
        assert!(said.contains(words), "{words:?} in {said}");
    }
    let declined = titled(&keeper, "Change agent-substrate's settings: declined").await;
    assert!(
        declined.change.branch.ends_with("-declined"),
        "{}",
        declined.change.branch
    );
    // Merged, the decline holds the plan: no install, no other settings.
    for _ in 0..4 {
        let status = keeper.tick().await;
        assert!(
            !matches!(&status, Status::Opened { .. }),
            "{status:?} while the settings are declined"
        );
    }
    let record = head(&keeper).await;
    let entry = record
        .changelog
        .iter()
        .find(|((_, id), _)| id.as_str().starts_with("settings-agent-substrate-"))
        .map(|(_, entry)| entry)
        .expect("the decline's entry");
    assert_eq!(entry.outcome, Some(Outcome::Declined));
    let report = keeper.closed.lines();
    let line = report
        .iter()
        .find(|l| l.title == "Change agent-substrate's settings on lab")
        .unwrap_or_else(|| panic!("{report:#?}"));
    for words in [
        "door's install waits on it",
        "the router would not admit the door",
        "the record holds that decline, in changelog/lab/settings-agent-substrate-",
    ] {
        assert!(
            line.way_back.contains(words),
            "{words:?} in {}",
            line.way_back
        );
    }
    assert!(
        record.platforms[&lab()].component("door").is_none(),
        "the door waits"
    );
    // The agent retires: the plan asks nothing of the declined change.
    person_commits(&keeper, retire_agent(&record)).await;
    for _ in 0..3 {
        let status = keeper.tick().await;
        assert!(
            matches!(&status, Status::Idle { .. }),
            "{status:?}: a task-only record on a task platform"
        );
    }
    assert!(
        keeper.closed.lines().is_empty(),
        "{:#?}",
        keeper.closed.lines()
    );
}

/// The last agent retires: the door leaves the router's list before the
/// door goes. Declined, the door's removal waits, so the router never
/// lists an identity whose component is gone.
#[tokio::test]
async fn the_last_agent_s_settings_come_before_the_door_s_removal_and_a_decline_holds_it() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(&dir, &record(tasks, false, built_for_all));
    assert_eq!(
        next_opened(&keeper).await,
        "Change agent-substrate's settings on lab"
    );
    let change = titled(&keeper, "Change agent-substrate's settings on lab").await;
    let platform = shown(&keeper, &change.change.branch, "platform/lab/platform.yaml");
    assert!(!platform.contains("tenir-door/sa/door"), "{platform}");
    assert!(
        !open(&keeper)
            .await
            .iter()
            .any(|c| c.title.starts_with("Remove door")),
        "the removal waits for the settings"
    );
    keeper.host.close(&change.change).unwrap();
    let said = holds(&keeper.tick().await);
    for words in [
        "door's removal waits on it",
        "the door would stay on the router's list",
    ] {
        assert!(said.contains(words), "{words:?} in {said}");
    }
    for _ in 0..4 {
        let status = keeper.tick().await;
        assert!(!matches!(&status, Status::Opened { .. }), "{status:?}");
    }
    assert!(
        head(&keeper).await.platforms[&lab()]
            .component("door")
            .is_some()
    );
}

/// Agents alone, then the first task: AX's server joins the router's list
/// and owns Agent Substrate before AX's install opens, and the pool grows
/// for the runs, without a restart.
#[tokio::test]
async fn the_first_task_on_a_platform_of_agents_lists_ax_before_ax_installs() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(
        &dir,
        &record(all, false, |_, kind| kind == WorkloadType::Agent),
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change agent-substrate's settings on lab"
    );
    let change = titled(&keeper, "Change agent-substrate's settings on lab").await;
    assert!(
        body(&dir, &change).contains("AX's server becomes a global owner of Agent Substrate"),
        "{}",
        body(&dir, &change)
    );
    assert!(
        body(&dir, &change).contains("installed without tryAgain")
            || body(&dir, &change).contains("tried again twice"),
        "the install step's rerun, in words: {}",
        body(&dir, &change)
    );
    let pool = next_opened(&keeper).await;
    assert_eq!(pool, "Change tenir-workers's settings on lab");
    let pool = titled(&keeper, &pool).await;
    assert!(
        !body(&dir, &pool).contains("restarts"),
        "{}",
        body(&dir, &pool)
    );
    assert!(next_opened(&keeper).await.starts_with("Install ax "));
}

/// A second team's first agent: its atespace, and room for its sessions.
#[tokio::test]
async fn a_second_team_s_first_agent_gets_its_atespace_first() {
    let dir = TempDir::new().unwrap();
    // Built before claims' agent was accepted.
    let files = record(all, true, |workload, _| workload.team.as_str() != "claims");
    let keeper = keeper(&dir, &files);
    assert_eq!(
        next_opened(&keeper).await,
        "Change agent-substrate's settings on lab"
    );
    let change = titled(&keeper, "Change agent-substrate's settings on lab").await;
    let platform = shown(&keeper, &change.change.branch, "platform/lab/platform.yaml");
    assert!(platform.contains("agentTeams: claims,growth"), "{platform}");
    assert!(
        body(&dir, &change).contains(
            "Team claims gets an atespace of its own, where its session driver, system:serviceaccount:tenir-runs-claims:session-driver, is the one editor"
        ),
        "{}",
        body(&dir, &change)
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings on lab"
    );
}

/// The first agent on a platform of tasks: the pool's new hook restarts
/// every worker, so its change goes as the pool's upgrade step does for
/// tasks. The first pull request pauses the schedules and changes nothing
/// of the pool; the keeper waits for the run in flight; the next brings the
/// hook; the schedules go on once the change is done; the door installs
/// after.
#[tokio::test]
async fn the_pool_s_change_pauses_the_schedules_and_waits_for_runs_before_it_restarts_workers() {
    let dir = TempDir::new().unwrap();
    let running = Running::default();
    let keeper = keeper_running(&dir, &record(all, false, built_for_tasks), running.clone());
    assert_eq!(
        next_opened(&keeper).await,
        "Change agent-substrate's settings on lab"
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    *running.0.lock().unwrap() = true;
    let base = head(&keeper).await;
    let pause = titled(&keeper, "Change tenir-workers's settings: the pause step").await;
    // Nothing of the pool changes yet; every schedule is suspended.
    let branch = &pause.change.branch;
    for path in base
        .files
        .keys()
        .filter(|p| p.starts_with("platform/lab/system/tenir-workers/"))
    {
        assert_eq!(
            shown(&keeper, branch, path).as_bytes(),
            base.files[path].as_slice(),
            "{path}"
        );
    }
    let platform = shown(&keeper, branch, "platform/lab/platform.yaml");
    assert!(platform.contains("paused: true"), "{platform}");
    assert!(!platform.contains("preStopSeconds"), "{platform}");
    let cronjobs: Vec<&String> = base
        .files
        .iter()
        .filter(|(p, b)| {
            p.starts_with("platform/lab/apps/")
                && String::from_utf8_lossy(b).contains("kind: CronJob")
        })
        .map(|(p, _)| p)
        .collect();
    assert!(!cronjobs.is_empty(), "the task's schedule is rendered");
    for path in cronjobs {
        let cronjob = shown(&keeper, branch, path);
        assert!(cronjob.contains("suspend: true"), "{path}: {cronjob}");
    }
    assert!(
        body(&dir, &pause).contains("Every worker restarts"),
        "{}",
        body(&dir, &pause)
    );
    // The gate judges it as the pool's upgrade step, which asks ops.
    let report = tenir_packs::gate::judge(
        keeper.host.repository(),
        &keeper.host.head().await.unwrap().0,
        &pause.head.0,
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
    let text = report.to_text();
    assert!(
        text.contains("component lab/tenir-workers at step pool of its upgrade"),
        "{text}"
    );
    assert!(text.contains("authority.platform-upgrade is ask"), "{text}");
    // Merged: the keeper waits for the run in flight, then brings the hook.
    let mut waited = false;
    let title = loop {
        match keeper.tick().await {
            Status::Checking { step, why, .. } if step == "pause" => {
                assert!(why.contains("runs still running"), "{why}");
                assert!(
                    !open(&keeper)
                        .await
                        .iter()
                        .any(|c| c.title.ends_with("the pool step")),
                    "nothing of the pool before the runs end"
                );
                waited = true;
                // The run ends.
                *running.0.lock().unwrap() = false;
            }
            Status::Opened { title, .. } => break title,
            Status::Failed { error } => panic!("{error}"),
            _ => {}
        }
    };
    assert!(waited, "the keeper waited for the run");
    assert_eq!(title, "Change tenir-workers's settings: the pool step");
    let pool = titled(&keeper, &title).await;
    let platform = shown(&keeper, &pool.change.branch, "platform/lab/platform.yaml");
    assert!(
        platform.contains("preStopSeconds: '30'") || platform.contains("preStopSeconds: \"30\""),
        "{platform}"
    );
    assert!(
        platform.contains("paused: true"),
        "the schedules stay paused: {platform}"
    );
    let workers = shown(
        &keeper,
        &pool.change.branch,
        "platform/lab/system/tenir-workers/workerpool.yaml",
    );
    assert!(workers.contains("tenir-workers-hook"), "{workers}");
    // Done: the schedules go on, and the door installs next, in the same
    // pull request that ends the change.
    let next = next_opened(&keeper).await;
    assert!(next.starts_with("Install door "), "{next}");
    loop {
        match keeper.tick().await {
            Status::Merged { .. } => break,
            Status::Failed { error } => panic!("{error}"),
            _ => {}
        }
    }
    let record = head(&keeper).await;
    let workers = record.platforms[&lab()].component("tenir-workers").unwrap();
    assert!(workers.change.is_none(), "{workers:#?}");
    assert!(!record.platforms[&lab()].paused());
    let entry = record
        .changelog
        .iter()
        .find(|((_, id), _)| id.as_str().starts_with("settings-tenir-workers-"))
        .map(|(_, entry)| entry)
        .unwrap();
    assert_eq!(entry.outcome, Some(Outcome::Done));
    let steps: Vec<&str> = entry.steps.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(steps, ["pause", "pool"]);
    assert!(
        entry.steps[0]
            .checks
            .iter()
            .any(|c| c.name == "pause-runs" && c.evidence.contains("none of the")),
        "{:#?}",
        entry.steps[0]
    );
}

/// Main moves under an open settings change: it is built again on main's
/// head, as a component's change is, and does not wait for a person.
#[tokio::test]
async fn a_settings_change_whose_base_moved_is_built_again() {
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(
        dir.path(),
        &record(all, false, built_for_tasks),
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|_| Gate::Pending),
    )
    .unwrap();
    let source = GitDir(host.repository().to_owned());
    let keeper = Keeper::new(lab(), host, source, Index::builtin().unwrap())
        .with(Applies, Passes, inputs())
        .with_runs(Arc::new(Running::default()));
    let status = keeper.tick().await;
    assert!(
        matches!(&status, Status::Opened { title, .. } if title == "Change agent-substrate's settings on lab"),
        "{status:?}"
    );
    let open = keeper.host.all_open_changes().await.unwrap();
    let before = open[0].head.clone();
    // A person's note on main, which touches no platform file.
    let note = keeper
        .host
        .open_change_as(
            NewChange {
                branch: "alice/notes".into(),
                title: "Notes".into(),
                body: String::new(),
                files: BTreeMap::from([(
                    "docs/notes.md".to_owned(),
                    Some(b"Notes, again.\n".to_vec()),
                )]),
            },
            "alice",
        )
        .unwrap();
    let noted = keeper
        .host
        .all_open_changes()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.change.number == note.number)
        .unwrap();
    keeper.host.move_main(&noted.head).unwrap();
    let status = keeper.tick().await;
    assert!(
        matches!(&status, Status::Rebuilt { title, .. } if title == "Change agent-substrate's settings on lab"),
        "{status:?}"
    );
    let open = keeper.host.all_open_changes().await.unwrap();
    let rebuilt = open
        .iter()
        .find(|c| c.title == "Change agent-substrate's settings on lab")
        .unwrap();
    assert_ne!(rebuilt.head, before);
    assert!(!keeper.host.behind(&rebuilt.head).await.unwrap());
}
