// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The settings changes of a platform that has or had an agent, through the
//! keeper's ticks on a local Git host: what opens first (grants last: the
//! pool's change, then Agent Substrate's, then the install that needs them;
//! on a removal the reverse), what a decline holds and says, how the record
//! moving on lets the plan go on, a change that main moved past built
//! again, and the worker pool's change that pauses the schedules, waits for
//! the runs before it reaches the cluster, and ends only once every worker
//! is the new one; a decline, a failure and a retry of that change.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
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

/// Argo CD, which has applied whatever is asked, but while `stuck` holds.
#[derive(Clone, Default)]
struct Applies {
    stuck: Arc<AtomicBool>,
}

impl GitOpsEngine for Applies {
    async fn applied(&self, _: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        let stuck = self.stuck.load(Ordering::SeqCst);
        Ok(Applied {
            synced: !stuck,
            revision: Some(revision.to_owned()),
            healthy: !stuck,
            message: stuck.then(|| "the application does not sync".into()),
        })
    }
}

/// The workers' roll, as the check `workers-rolled` finds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Roll {
    #[default]
    Done,
    /// Under way: old workers are still ready.
    Rolling,
    Failed,
}

/// A step, and the checks it was asked with.
type Asked = (String, Vec<String>);

/// Every check a step names passes, but `workers-rolled`, which reports the
/// roll as `roll` holds it. The checks each step asked are kept.
#[derive(Clone, Default)]
struct Checks {
    roll: Arc<Mutex<Roll>>,
    asked: Arc<Mutex<Vec<Asked>>>,
    /// Whether the router lists exactly what the record renders, as the
    /// pack's check `router-identities` finds it. It does, unless a test
    /// says otherwise.
    router: Arc<Mutex<Option<CheckResult>>>,
}

impl Checks {
    fn set(&self, roll: Roll) {
        *self.roll.lock().unwrap() = roll;
    }

    /// The router's list is not what the record renders: `None` for it is.
    fn set_router(&self, found: Option<CheckResult>) {
        *self.router.lock().unwrap() = found;
    }

    /// The checks the step `step` was last asked with.
    fn asked_of(&self, step: &str) -> Vec<String> {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(s, _)| s == step)
            .map(|(_, checks)| checks.clone())
            .unwrap_or_default()
    }
}

impl Checker for Checks {
    async fn check(&self, _: &Name, _: &Component, _: &Pack, step: &Step) -> Vec<CheckRecord> {
        let names: Vec<String> = step.checks.iter().map(ToString::to_string).collect();
        self.asked
            .lock()
            .unwrap()
            .push((step.id.to_string(), names.clone()));
        let mut out = vec![CheckRecord {
            name: format!("{}-checks", step.id),
            result: CheckResult::Passed,
            at: now(),
            evidence: "ready".into(),
        }];
        if names.iter().any(|n| n == "router-identities") {
            let found = *self.router.lock().unwrap();
            out.push(CheckRecord {
                name: "router-identities".into(),
                result: found.unwrap_or(CheckResult::Passed),
                at: now(),
                evidence: match found {
                    None => "the router lists the rendered identities".into(),
                    Some(_) => "--ingress-allowed-spiffe-ids has spiffe://cluster.local/ns/tenir-door/sa/door more than rendered".into(),
                },
            });
        }
        if names.iter().any(|n| n == "workers-rolled") {
            let (result, evidence) = match *self.roll.lock().unwrap() {
                Roll::Done => (
                    CheckResult::Passed,
                    "2 of 2 workers run the template for agent-substrate, and no old one is left",
                ),
                Roll::Rolling => (
                    CheckResult::Unknown,
                    "1 of 2 workers are new, and the roll has 120m from its start",
                ),
                Roll::Failed => (
                    CheckResult::Failed,
                    "Kubernetes says that its roll failed: ProgressDeadlineExceeded",
                ),
            };
            out.push(CheckRecord {
                name: "workers-rolled".into(),
                result,
                at: now(),
                evidence: evidence.into(),
            });
        }
        out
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

type Keeps = Keeper<LocalHost, GitDir, Applies, Checks>;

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
    keeper_with(
        dir,
        files,
        Some(runs),
        Checks::default(),
        Applies::default(),
    )
}

/// A keeper on a local host whose gate passes every change, with `runs`
/// (none: it cannot list runs), `checks` and `applies` as its stand-ins.
fn keeper_with(
    dir: &TempDir,
    files: &Files,
    runs: Option<Running>,
    checks: Checks,
    applies: Applies,
) -> Keeps {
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
    let keeper =
        Keeper::new(lab(), host, source, Index::builtin().unwrap()).with(applies, checks, inputs());
    match runs {
        Some(runs) => keeper.with_runs(Arc::new(runs)),
        None => keeper,
    }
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

/// The pool's settings change, from its pause to its end, with no run in
/// flight and the workers rolled: the titles it opens, in order.
async fn through_the_pool(keeper: &Keeps) {
    for title in [
        "Change tenir-workers's settings: the pause step",
        "Change tenir-workers's settings: the pool step",
        "Change tenir-workers's settings: done",
    ] {
        assert_eq!(next_opened(keeper).await, title);
    }
}

/// Ticks until ops' decision about the step `step` is open, and answers it
/// with `option` on main, as ops do.
async fn answer(keeper: &Keeps, step: &str, option: &str) {
    let record = head(keeper).await;
    let (id, _) = record
        .decisions
        .iter()
        .find(|(_, d)| d.is_open() && d.cause.ends_with(&format!("/{step}")))
        .unwrap_or_else(|| panic!("an open decision about the {step} step"));
    let path = format!("decisions/{id}.yaml");
    let text = String::from_utf8(record.files[&path].clone()).unwrap();
    let answered = format!(
        "{text}answer: {{ option: {option}, by: avery, at: {} }}\n",
        now()
    );
    person_commits(
        keeper,
        BTreeMap::from([(path, Some(answered.into_bytes()))]),
    )
    .await;
}

/// The changelog entry of the pool's settings change, the last one opened.
fn pool_entry(record: &Snapshot) -> &tenir_record::ChangelogEntry {
    record
        .changelog
        .iter()
        .filter(|((_, id), _)| id.as_str().starts_with("settings-tenir-workers-"))
        .max_by_key(|(_, entry)| entry.opened_at.as_jiff())
        .map(|(_, entry)| entry)
        .expect("the pool's settings entry")
}

/// What Agent Substrate grants on the record's head: its router's list,
/// global viewers and agent teams.
fn granted(record: &Snapshot) -> String {
    let substrate = record.platforms[&lab()]
        .component("agent-substrate")
        .unwrap();
    format!("{:?}", substrate.parameters)
}

/// The first agent on a platform of tasks: grants come last. The pool's
/// change goes first, then Agent Substrate's, which ops close, so the
/// record takes the decline, and the door's install waits, and the status
/// says why. Once the agent retires again, the plan no longer asks those
/// values, nothing waits on them, and the pool loses the hook it gained.
#[tokio::test]
async fn a_declined_settings_change_holds_the_door_s_install_until_the_agent_retires() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(&dir, &record(all, false, built_for_tasks));
    through_the_pool(&keeper).await;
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
    // The words for ops say what comes next, and it is true.
    assert!(
        body(&dir, &change).contains(
            "the door's install comes next, and nothing else of the plan opens before it"
        ),
        "{}",
        body(&dir, &change)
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
    assert_eq!(line.number, Some(change.change.number), "{line:#?}");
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
    // The agent retires: the plan asks nothing of the declined change, and
    // the pool loses its hook.
    person_commits(&keeper, retire_agent(&record)).await;
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings on lab"
    );
    let pool = titled(&keeper, "Change tenir-workers's settings on lab").await;
    let platform = shown(&keeper, &pool.change.branch, "platform/lab/platform.yaml");
    assert!(!platform.contains("preStopSeconds"), "{platform}");
    for _ in 0..3 {
        let status = keeper.tick().await;
        assert!(!matches!(&status, Status::Opened { .. }), "{status:?}");
    }
    assert!(
        keeper.closed.lines().is_empty(),
        "{:#?}",
        keeper.closed.lines()
    );
}

/// The first agent on a platform of tasks, and ops close the pool's change,
/// which comes first: nothing is granted yet. The router does not list the
/// door, the keeper is no global viewer, no team has an atespace, and the
/// door is not installed, while the decline holds the plan.
#[tokio::test]
async fn a_declined_pool_change_leaves_nothing_granted() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(&dir, &record(all, false, built_for_tasks));
    let before = granted(&head(&keeper).await);
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    let pause = titled(&keeper, "Change tenir-workers's settings: the pause step").await;
    assert!(
        pause.change.branch.ends_with("-pause"),
        "{}",
        pause.change.branch
    );
    keeper.host.close(&pause.change).unwrap();
    let said = holds(&keeper.tick().await);
    for words in [
        "door's install waits on it, with every other change of the plan",
        "the workers would end without holding SIGTERM back for the sessions",
    ] {
        assert!(said.contains(words), "{words:?} in {said}");
    }
    for _ in 0..4 {
        let status = keeper.tick().await;
        assert!(!matches!(&status, Status::Opened { .. }), "{status:?}");
    }
    let record = head(&keeper).await;
    assert_eq!(granted(&record), before, "nothing granted");
    assert!(!granted(&record).contains("tenir-door"));
    let platform = &record.platforms[&lab()];
    assert!(platform.component("door").is_none());
    assert!(!platform.paused());
    let workers = platform.component("tenir-workers").unwrap();
    assert!(workers.change.is_none(), "{workers:#?}");
    assert!(!workers.parameters.contains_key("preStopSeconds"));
    let entry = pool_entry(&record);
    assert_eq!(entry.outcome, Some(Outcome::Declined));
    let line = keeper
        .closed
        .lines()
        .into_iter()
        .find(|l| l.title == "Change tenir-workers's settings on lab")
        .unwrap();
    assert_eq!(line.number, Some(pause.change.number), "{line:#?}");
}

/// The last agent retires: the router drops the door, then the door goes,
/// then the pool loses its hook. Declined, Agent Substrate's change holds
/// the door's removal, so the router never lists an identity whose
/// component is gone.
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
            .any(|c| c.title.starts_with("Remove door")
                || c.title.starts_with("Change tenir-workers")),
        "the removal and the pool wait for the settings"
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

/// The last agent retires, and ops let each change through: the router
/// drops the door, then the door goes, then the pool loses its hook, which
/// restarts no worker and pauses nothing.
#[tokio::test]
async fn the_last_agent_s_changes_go_router_then_door_then_pool() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(&dir, &record(tasks, false, built_for_all));
    assert_eq!(
        next_opened(&keeper).await,
        "Change agent-substrate's settings on lab"
    );
    let removal = next_opened(&keeper).await;
    assert!(removal.starts_with("Remove door"), "{removal}");
    let pool = loop {
        let title = next_opened(&keeper).await;
        if title.starts_with("Change tenir-workers") {
            break title;
        }
        assert!(
            title.starts_with("Remove door") || title.contains("door"),
            "{title}: only the door's removal before the pool"
        );
    };
    assert_eq!(pool, "Change tenir-workers's settings on lab");
    let record = head(&keeper).await;
    assert!(record.platforms[&lab()].component("door").is_none());
    assert!(!granted(&record).contains("tenir-door"));
    let pool = titled(&keeper, &pool).await;
    assert!(
        !body(&dir, &pool).contains("Every worker restarts"),
        "{}",
        body(&dir, &pool)
    );
    // What stays of the hook is said: the field on the Deployment, for how
    // long a worker's end takes, and that the Role is gone with the Job.
    for words in [
        "with the Role goes the right to patch the workers' Deployment",
        "The hook that the Job applied stays on atecontroller's Deployment, on purpose",
        "It holds SIGTERM back 30 seconds.",
        "each worker takes that long longer to end",
    ] {
        assert!(
            body(&dir, &pool).contains(words),
            "{words:?} in {}",
            body(&dir, &pool)
        );
    }
}

/// Agents alone, then the first task: the pool grows for the runs without
/// a restart, first; then AX's server joins the router's list and owns
/// Agent Substrate; then AX's install opens.
#[tokio::test]
async fn the_first_task_on_a_platform_of_agents_lists_ax_before_ax_installs() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(
        &dir,
        &record(all, false, |_, kind| kind == WorkloadType::Agent),
    );
    let pool = next_opened(&keeper).await;
    assert_eq!(pool, "Change tenir-workers's settings on lab");
    let pool = titled(&keeper, &pool).await;
    assert!(
        !body(&dir, &pool).contains("restarts"),
        "{}",
        body(&dir, &pool)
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
    assert!(next_opened(&keeper).await.starts_with("Install ax "));
}

/// A second team's first agent: room for its sessions first, then its
/// atespace.
#[tokio::test]
async fn a_second_team_s_first_agent_gets_its_atespace_first() {
    let dir = TempDir::new().unwrap();
    // Built before claims' agent was accepted.
    let files = record(all, true, |workload, _| workload.team.as_str() != "claims");
    let keeper = keeper(&dir, &files);
    let pool = next_opened(&keeper).await;
    assert!(
        pool.starts_with("Change tenir-workers's settings"),
        "{pool}"
    );
    let substrate = loop {
        let title = next_opened(&keeper).await;
        if !title.starts_with("Change tenir-workers's settings") {
            break title;
        }
    };
    assert_eq!(substrate, "Change agent-substrate's settings on lab");
    let change = titled(&keeper, &substrate).await;
    let platform = shown(&keeper, &change.change.branch, "platform/lab/platform.yaml");
    assert!(platform.contains("agentTeams: claims,growth"), "{platform}");
    assert!(
        body(&dir, &change).contains(
            "Team claims gets an atespace of its own, where its session driver, system:serviceaccount:tenir-runs-claims:session-driver, is the one editor"
        ),
        "{}",
        body(&dir, &change)
    );
}

/// The first agent on a platform of tasks: the pool's new hook restarts
/// every worker, so its change goes as the pool's upgrade step does for
/// tasks. The first pull request pauses the schedules and changes nothing
/// of the pool; the keeper waits for the run in flight, and says since
/// when the schedules are paused; the next brings the hook. While the
/// workers roll, old ones still ready, the change does not end and the
/// schedules stay paused; once every worker is the new one, the change
/// ends and the schedules go on. A record that changed during the wait does
/// not let the door's install start before Agent Substrate's settings.
#[tokio::test]
async fn the_pool_s_change_pauses_the_schedules_and_waits_for_runs_and_the_roll() {
    let dir = TempDir::new().unwrap();
    let running = Running::default();
    let checks = Checks::default();
    let keeper = keeper_with(
        &dir,
        &record(all, false, built_for_tasks),
        Some(running.clone()),
        checks.clone(),
        Applies::default(),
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
    for path in &cronjobs {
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
    assert!(report.errors.is_empty(), "{text}");
    assert!(
        text.contains("component lab/tenir-workers at step pool of its upgrade"),
        "{text}"
    );
    assert!(text.contains("authority.platform-upgrade is ask"), "{text}");
    // Merged: the keeper waits for the run in flight, and says since when
    // the schedules are paused. Meanwhile a second team's agent is
    // accepted.
    let mut waited = false;
    let title = loop {
        match keeper.tick().await {
            Status::Checking { step, why, .. } if step == "pause" => {
                assert!(why.contains("runs still running"), "{why}");
                assert!(
                    why.contains("Every task's schedule is paused since #"),
                    "{why}"
                );
                assert!(
                    !open(&keeper)
                        .await
                        .iter()
                        .any(|c| c.title.ends_with("the pool step")),
                    "nothing of the pool before the runs end"
                );
                if !waited {
                    person_commits(&keeper, second_team(&head(&keeper).await)).await;
                }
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
    // Merged, the workers roll: old ones are still ready, so the change
    // does not end and the schedules stay paused.
    checks.set(Roll::Rolling);
    let mut rolling = 0;
    for _ in 0..6 {
        match keeper.tick().await {
            Status::Checking { step, why, .. } if step == "pool" => {
                assert!(
                    why.contains("workers-rolled: 1 of 2 workers are new"),
                    "{why}"
                );
                assert!(
                    why.contains("Every task's schedule is paused since #"),
                    "{why}"
                );
                rolling += 1;
            }
            Status::Merged { .. } => {}
            other => panic!("{other:?} while the workers roll"),
        }
    }
    assert!(rolling >= 4, "{rolling}");
    let asked = checks.asked_of("pool");
    for check in ["workers", "hook-applied", "workers-rolled"] {
        assert!(asked.iter().any(|c| c == check), "{check} in {asked:?}");
    }
    let record = head(&keeper).await;
    assert!(record.platforms[&lab()].paused(), "paused mid-roll");
    assert!(open(&keeper).await.is_empty(), "{:#?}", open(&keeper).await);
    // Every worker is the new one: the change ends alone, and Agent
    // Substrate's settings come next, with the new team's atespace, before
    // the door's install.
    checks.set(Roll::Done);
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: done"
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change agent-substrate's settings on lab"
    );
    let record = head(&keeper).await;
    let workers = record.platforms[&lab()].component("tenir-workers").unwrap();
    assert!(workers.change.is_none(), "{workers:#?}");
    assert!(!record.platforms[&lab()].paused());
    let entry = pool_entry(&record);
    assert_eq!(entry.outcome, Some(Outcome::Done));
    assert_eq!(entry.undo, tenir_record::UndoKind::Revert);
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
    assert!(
        entry.steps[1]
            .checks
            .iter()
            .any(|c| c.name == "workers-rolled" && c.result == CheckResult::Passed),
        "{:#?}",
        entry.steps[1]
    );
    let substrate = titled(&keeper, "Change agent-substrate's settings on lab").await;
    let platform = shown(
        &keeper,
        &substrate.change.branch,
        "platform/lab/platform.yaml",
    );
    assert!(platform.contains("agentTeams: claims,growth"), "{platform}");
    assert!(next_opened(&keeper).await.starts_with("Install door "));
}

/// Ops close the pull request that brings the pool's new settings, after
/// the pause: the pause is lifted, so the schedules go on, the record takes
/// the decline, the status says the schedules were paused and since when,
/// and the plan waits on the decline.
#[tokio::test]
async fn a_pool_change_declined_after_its_pause_lifts_the_pause() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(&dir, &record(all, false, built_for_tasks));
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pool step"
    );
    let pool = titled(&keeper, "Change tenir-workers's settings: the pool step").await;
    keeper.host.close(&pool.change).unwrap();
    let status = keeper.tick().await;
    let said = holds(&status);
    for words in [
        "Every task's schedule is paused since #",
        "The decline's pull request lifts that pause when it merges.",
    ] {
        assert!(said.contains(words), "{words:?} in {said}");
    }
    let declined = titled(&keeper, "Change tenir-workers's settings: declined").await;
    let platform = shown(
        &keeper,
        &declined.change.branch,
        "platform/lab/platform.yaml",
    );
    assert!(!platform.contains("paused"), "{platform}");
    // Merged: the schedules go on, and the decline holds the plan.
    let mut merged = false;
    for _ in 0..4 {
        match keeper.tick().await {
            Status::Merged { .. } => merged = true,
            Status::Opened { title, .. } => panic!("{title} while the pool's change is declined"),
            _ => {}
        }
    }
    assert!(merged);
    let record = head(&keeper).await;
    let platform = &record.platforms[&lab()];
    assert!(!platform.paused());
    let workers = platform.component("tenir-workers").unwrap();
    assert!(workers.change.is_none(), "{workers:#?}");
    assert!(!workers.parameters.contains_key("preStopSeconds"));
    assert!(!granted(&record).contains("tenir-door"));
    let entry = pool_entry(&record);
    assert_eq!(entry.outcome, Some(Outcome::Declined));
    let steps: Vec<(&str, Option<tenir_record::changelog::StepResult>)> = entry
        .steps
        .iter()
        .map(|s| (s.id.as_str(), s.result))
        .collect();
    assert_eq!(
        steps,
        [
            ("pause", Some(tenir_record::changelog::StepResult::Passed)),
            ("pool", Some(tenir_record::changelog::StepResult::Declined)),
        ]
    );
    let line = keeper
        .closed
        .lines()
        .into_iter()
        .find(|l| l.title == "Change tenir-workers's settings on lab")
        .unwrap();
    assert_eq!(line.number, Some(pool.change.number), "{line:#?}");
    assert!(
        line.way_back.contains("door's install waits on it"),
        "{line:#?}"
    );
}

/// Ops take a declined pool change back as they take a component's: they
/// remove the decline's file from main and reopen the pull request. Tenir
/// builds it again on main's head and goes on with the change.
#[tokio::test]
async fn a_declined_pool_change_is_taken_back_by_its_file_and_reopening() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(&dir, &record(all, false, built_for_tasks));
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    let pause = titled(&keeper, "Change tenir-workers's settings: the pause step").await;
    keeper.host.close(&pause.change).unwrap();
    holds(&keeper.tick().await);
    assert!(matches!(keeper.tick().await, Status::Merged { .. }));
    keeper.tick().await;
    let line = keeper
        .closed
        .lines()
        .into_iter()
        .find(|l| l.title == "Change tenir-workers's settings on lab")
        .unwrap();
    let record = head(&keeper).await;
    let (_, id) = record
        .changelog
        .keys()
        .find(|(_, id)| id.as_str().starts_with("settings-tenir-workers-"))
        .unwrap();
    let file = format!("changelog/lab/{id}.yaml");
    assert!(line.way_back.contains(&file), "{line:#?}");
    assert!(
        line.way_back
            .contains(&format!("then reopen #{}", pause.change.number)),
        "{line:#?}"
    );
    person_commits(&keeper, BTreeMap::from([(file, None)])).await;
    keeper.host.reopen(&pause.change).unwrap();
    let mut merged = false;
    let next = loop {
        match keeper.tick().await {
            Status::Merged { change, .. } if change == pause.change.number => merged = true,
            Status::Opened { title, .. } => break title,
            Status::Failed { error } => panic!("{error}"),
            _ => {}
        }
    };
    assert!(merged, "the reopened pause merged");
    assert_eq!(next, "Change tenir-workers's settings: the pool step");
}

/// The keeper cannot tell that the runs ended: it has no way to list them.
/// As an upgrade's pause step, the pause fails, reaches ops and is undone:
/// the schedules go on, nothing of the pool changed, and the plan waits on
/// ops' answer. `retry` pauses again.
#[tokio::test]
async fn a_pool_change_whose_wait_fails_reaches_ops_and_lifts_the_pause() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper_with(
        &dir,
        &record(all, false, built_for_tasks),
        None,
        Checks::default(),
        Applies::default(),
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step failed its checks"
    );
    let undo = titled(
        &keeper,
        "Change tenir-workers's settings: the pause step failed its checks",
    )
    .await;
    let said = body(&dir, &undo);
    for words in [
        "this keeper cannot list runs",
        "Every task's schedule is paused since #",
        "This pull request lifts the pause",
    ] {
        assert!(said.contains(words), "{words:?} in {said}");
    }
    let mut held = false;
    for _ in 0..4 {
        match keeper.tick().await {
            Status::HeldBack { component } => {
                assert_eq!(component, "tenir-workers");
                held = true;
            }
            Status::Opened { title, .. } => panic!("{title} while ops decide"),
            _ => {}
        }
    }
    assert!(held);
    let record = head(&keeper).await;
    assert!(!record.platforms[&lab()].paused());
    let entry = pool_entry(&record);
    assert_eq!(entry.outcome, Some(Outcome::Undone));
    let decision = record
        .decisions
        .values()
        .find(|d| d.is_open() && d.cause.starts_with("check/tenir-workers/"))
        .expect("ops' decision");
    assert!(
        decision
            .question
            .contains("Every task's schedule is paused since"),
        "{}",
        decision.question
    );
    // Ops answer `retry`: the pause opens again, as a change of its own.
    answer(&keeper, "pause", "retry").await;
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    let again = titled(&keeper, "Change tenir-workers's settings: the pause step").await;
    assert!(
        again.change.branch.contains("-2-pause"),
        "{}",
        again.change.branch
    );
}

/// Argo CD does not apply the pause within the time a step has: the pause
/// fails as an upgrade's step does, rather than wait for ever.
#[tokio::test]
async fn a_pause_argo_cd_does_not_apply_in_time_fails() {
    let dir = TempDir::new().unwrap();
    let applies = Applies::default();
    let mut keeper = keeper_with(
        &dir,
        &record(all, false, built_for_tasks),
        Some(Running::default()),
        Checks::default(),
        applies.clone(),
    );
    keeper.apply_within = std::time::Duration::ZERO;
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    applies.stuck.store(true, Ordering::SeqCst);
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step failed its checks"
    );
    let undo = titled(
        &keeper,
        "Change tenir-workers's settings: the pause step failed its checks",
    )
    .await;
    assert!(
        body(&dir, &undo).contains("did not report"),
        "{}",
        body(&dir, &undo)
    );
}

/// The workers' roll fails: the pool step fails, its decision says the
/// schedules are paused and since when, and ops' `retry` checks the step
/// again, which then passes and ends the change.
#[tokio::test]
async fn a_pool_step_that_fails_says_the_schedules_are_paused_and_runs_again_on_retry() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let keeper = keeper_with(
        &dir,
        &record(all, false, built_for_tasks),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pool step"
    );
    checks.set(Roll::Failed);
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pool step failed its checks"
    );
    let failed = titled(
        &keeper,
        "Change tenir-workers's settings: the pool step failed its checks",
    )
    .await;
    assert!(
        body(&dir, &failed).contains("Every task's schedule is paused since #"),
        "{}",
        body(&dir, &failed)
    );
    let mut held = false;
    for _ in 0..3 {
        if let Status::HeldBack { component } = keeper.tick().await {
            assert_eq!(component, "tenir-workers");
            held = true;
        }
    }
    assert!(held);
    let record = head(&keeper).await;
    assert!(record.platforms[&lab()].paused(), "paused while ops decide");
    let decision = record
        .decisions
        .values()
        .find(|d| d.is_open() && d.cause.starts_with("check/tenir-workers/"))
        .expect("ops' decision");
    assert!(
        decision
            .question
            .contains("Every task's schedule is paused since"),
        "{}",
        decision.question
    );
    // Ops answer `retry`, and the workers have rolled meanwhile.
    checks.set(Roll::Done);
    answer(&keeper, "pool", "retry").await;
    let done = loop {
        let title = next_opened(&keeper).await;
        if title.ends_with(": done") {
            break title;
        }
    };
    assert_eq!(done, "Change tenir-workers's settings: done");
    assert!(matches!(keeper.tick().await, Status::Merged { .. }));
    let record = head(&keeper).await;
    assert!(!record.platforms[&lab()].paused(), "the schedules go on");
    let entry = pool_entry(&record);
    assert_eq!(entry.outcome, Some(Outcome::Done));
    let pools = entry
        .steps
        .iter()
        .filter(|s| s.id.as_str() == "pool")
        .count();
    assert_eq!(pools, 2, "{:#?}", entry.steps);
}

/// Main moves under the pool's open pause: it is built again on main's
/// head, as a component's change is.
#[tokio::test]
async fn a_pause_whose_base_moved_is_built_again() {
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
        .with(Applies::default(), Checks::default(), inputs())
        .with_runs(Arc::new(Running::default()));
    let status = keeper.tick().await;
    assert!(
        matches!(&status, Status::Opened { title, .. } if title == "Change tenir-workers's settings: the pause step"),
        "{status:?}"
    );
    move_main_by_a_note(&keeper).await;
    let status = keeper.tick().await;
    assert!(
        matches!(&status, Status::Rebuilt { title, .. } if title == "Change tenir-workers's settings: the pause step"),
        "{status:?}"
    );
    let open = keeper.host.all_open_changes().await.unwrap();
    let rebuilt = open
        .iter()
        .find(|c| c.title == "Change tenir-workers's settings: the pause step")
        .unwrap();
    assert!(!keeper.host.behind(&rebuilt.head).await.unwrap());
}

/// A person's note on main, which touches no platform file, moves main
/// under Tenir's open pull request.
async fn move_main_by_a_note(keeper: &Keeps) {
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
}

/// The files that add the agent `claims/helper`, a second team's, to the
/// record, with what renders from it.
fn second_team(now: &Snapshot) -> Files {
    let with = record(all, true, built_for_tasks);
    let mut files: Files = with
        .iter()
        .filter(|(path, _)| path.starts_with("workloads/claims/"))
        .map(|(path, bytes)| (path.clone(), bytes.clone()))
        .collect();
    let mut sources = now.files.clone();
    for (path, bytes) in &files {
        sources.insert(path.clone(), bytes.clone().unwrap());
    }
    let (next, errors) = Snapshot::from_files(sources.into_iter().collect());
    assert!(errors.is_empty(), "{errors:#?}");
    let tree = render(&next, &lab(), &Index::builtin().unwrap(), &ArgoCd).unwrap();
    for (path, bytes) in &tree.files {
        let path = path.to_string();
        if now.files.get(&path) != Some(bytes) {
            files.insert(path, Some(bytes.clone()));
        }
    }
    files
}

/// Main moves under an open settings change: it is built again on main's
/// head, as a component's change is, and does not wait for a person.
#[tokio::test]
async fn a_settings_change_whose_base_moved_is_built_again() {
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(
        dir.path(),
        &record(all, false, |_, kind| kind == WorkloadType::Agent),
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
        .with(Applies::default(), Checks::default(), inputs())
        .with_runs(Arc::new(Running::default()));
    let status = keeper.tick().await;
    assert!(
        matches!(&status, Status::Opened { title, .. } if title == "Change tenir-workers's settings on lab"),
        "{status:?}"
    );
    let open = keeper.host.all_open_changes().await.unwrap();
    let before = open[0].head.clone();
    move_main_by_a_note(&keeper).await;
    let status = keeper.tick().await;
    assert!(
        matches!(&status, Status::Rebuilt { title, .. } if title == "Change tenir-workers's settings on lab"),
        "{status:?}"
    );
    let open = keeper.host.all_open_changes().await.unwrap();
    let rebuilt = open
        .iter()
        .find(|c| c.title == "Change tenir-workers's settings on lab")
        .unwrap();
    assert_ne!(rebuilt.head, before);
    assert!(!keeper.host.behind(&rebuilt.head).await.unwrap());
}

/// A decline lapses when Tenir moves to a new release: the pool is no
/// longer at the release's version, so its settings change leaves the plan
/// and its upgrade brings the values ops declined. The upgrade's words for
/// ops say so, and name the decline's entry.
#[test]
fn an_upgrade_that_brings_declined_values_says_so() {
    let files = record(all, false, built_for_tasks);
    let (mut snapshot, errors) = Snapshot::from_files(
        files
            .iter()
            .filter_map(|(path, bytes)| Some((path.clone(), bytes.clone()?)))
            .collect(),
    );
    assert!(errors.is_empty(), "{errors:#?}");
    let packs = Index::builtin().unwrap();
    let asked = plan(&snapshot, &lab(), &packs, &inputs());
    let stem = asked
        .settings
        .iter()
        .find(|s| s.component.name.as_str() == "tenir-workers")
        .expect("the pool's settings change")
        .stem();
    assert!(asked.declined_before.is_empty());
    let declined: tenir_record::ChangelogEntry = serde_saphyr::from_str(
        r#"
kind: ChangelogEntry
version: v1alpha1
summary: Change tenir-workers's settings
reason: The accepted workloads' runs, and AX's canary task.
class: platform-upgrade
undo: revert
rule: { field: authority.platform-upgrade, authority: ask }
openedAt: 2026-11-21T05:00:00Z
steps:
  - { id: pause, summary: The pause step, startedAt: 2026-11-21T05:00:00Z, finishedAt: 2026-11-21T05:00:00Z, result: declined }
outcome: declined
"#,
    )
    .unwrap();
    snapshot.changelog.insert(
        (lab(), tenir_record::Id::new(stem.as_str()).unwrap()),
        declined,
    );
    // As the release before left it.
    for component in &mut snapshot.platforms.get_mut(&lab()).unwrap().components {
        if component.name.as_str() == "tenir-workers" {
            component.version = "v1.0.0".into();
        }
    }
    let moved = plan(&snapshot, &lab(), &packs, &inputs());
    assert!(
        moved
            .components
            .iter()
            .any(|p| p.component.name.as_str() == "tenir-workers"
                && p.phase == tenir_record::platform::Phase::Upgrade),
        "{:#?}",
        moved.components
    );
    let words = moved
        .declined_before
        .get("tenir-workers")
        .expect("the upgrade's words about the decline");
    for part in [
        "Ops declined these values of tenir-workers before",
        &format!("changelog/lab/{stem}.yaml"),
        "`preStopSeconds` (none) to 30",
        "This upgrade brings them all the same",
    ] {
        assert!(words.contains(part), "{part:?} in {words}");
    }
}

/// The ids of the pool's settings entries on the record, oldest first.
fn pool_entries(record: &Snapshot) -> Vec<(String, &tenir_record::ChangelogEntry)> {
    let mut found: Vec<_> = record
        .changelog
        .iter()
        .filter(|((_, id), _)| id.as_str().starts_with("settings-tenir-workers-"))
        .map(|((_, id), entry)| (id.to_string(), entry))
        .collect();
    found.sort_by_key(|(_, entry)| entry.opened_at.as_jiff());
    found
}

/// The pool's settings change that the plan asks on `record`, also while
/// the pool is under that change.
fn pool_asked(record: &Snapshot) -> tenir_keeper::plan::Settings {
    tenir_keeper::plan::settings_for(
        record,
        &lab(),
        &Index::builtin().unwrap(),
        &inputs(),
        "tenir-workers",
    )
    .expect("the pool's settings change")
}

/// Ticks `n` times, and fails if the keeper opens anything.
async fn opens_nothing(keeper: &Keeps, n: usize, why: &str) {
    for _ in 0..n {
        match keeper.tick().await {
            Status::Opened { title, .. } => panic!("{title} while {why}"),
            Status::Failed { error } => panic!("{error}"),
            _ => {}
        }
    }
}

/// Ops answer `leave` to a failed pause: the plan waits on the values ops
/// left, and the status says which settings change, what waits behind it
/// and why, and what lets Tenir go on. When the record asks other values,
/// the plan asks again: a new pause opens, for those values.
#[tokio::test]
async fn a_left_pause_holds_its_values_and_says_so_until_the_record_asks_others() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper_with(
        &dir,
        &record(all, false, built_for_tasks),
        None,
        Checks::default(),
        Applies::default(),
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step failed its checks"
    );
    let mut held = false;
    for _ in 0..4 {
        if let Status::HeldBack { .. } = keeper.tick().await {
            held = true;
            break;
        }
    }
    assert!(held, "ops' decision is on main");
    answer(&keeper, "pause", "leave").await;
    opens_nothing(&keeper, 4, "ops left the pool's change").await;
    let record = head(&keeper).await;
    assert!(!record.platforms[&lab()].paused());
    let left = pool_asked(&record).stem();
    assert!(
        tenir_keeper::execute::left_settings(&record, &lab(), &left).is_some(),
        "the values ops left are held"
    );
    let line = keeper
        .closed
        .lines()
        .into_iter()
        .find(|l| l.title == "Change tenir-workers's settings on lab")
        .unwrap_or_else(|| panic!("{:#?}", keeper.closed.lines()));
    for words in [
        &format!(
            "Ops answered leave in `decisions/{left}-pause-check.yaml` after the pause step of this change failed"
        ),
        "tenir-workers keeps the settings it has, and Tenir does not ask these values again.",
        "door's install waits on it",
        "the workers would end without holding SIGTERM back for the sessions",
        "as soon as the record asks other values of tenir-workers",
    ] {
        assert!(line.way_back.contains(words), "{words:?} in {line:#?}");
    }
    // The record asks other values: a second team's agent is accepted.
    person_commits(&keeper, second_team(&head(&keeper).await)).await;
    let other = pool_asked(&head(&keeper).await).stem();
    assert_ne!(other, left, "a second agent moves the pool's size");
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    let again = titled(&keeper, "Change tenir-workers's settings: the pause step").await;
    assert!(
        again.change.branch.ends_with(&format!("{other}-pause")),
        "{}",
        again.change.branch
    );
}

/// A workload accepted during the pause's wait moves the values that the
/// pool step brings. Ops close that pull request: the record declines what
/// it brought, not what the pause was opened for, so the next ticks hold
/// the plan rather than open a new pause for the same values.
#[tokio::test]
async fn a_decline_is_recorded_against_what_the_closed_pull_request_brought() {
    let dir = TempDir::new().unwrap();
    let running = Running::default();
    *running.0.lock().unwrap() = true;
    let keeper = keeper_running(&dir, &record(all, false, built_for_tasks), running.clone());
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    let paused_for = pool_asked(&head(&keeper).await).stem();
    let mut accepted = false;
    let title = loop {
        match keeper.tick().await {
            Status::Checking { step, .. } if step == "pause" => {
                if !accepted {
                    person_commits(&keeper, second_team(&head(&keeper).await)).await;
                    accepted = true;
                }
                *running.0.lock().unwrap() = false;
            }
            Status::Opened { title, .. } => break title,
            Status::Failed { error } => panic!("{error}"),
            _ => {}
        }
    };
    assert!(accepted);
    assert_eq!(title, "Change tenir-workers's settings: the pool step");
    let brought = pool_asked(&head(&keeper).await).stem();
    assert_ne!(
        brought, paused_for,
        "the second agent moved the pool's size"
    );
    let pool = titled(&keeper, &title).await;
    keeper.host.close(&pool.change).unwrap();
    let said = holds(&keeper.tick().await);
    assert!(
        said.contains("The decline's pull request lifts that pause when it merges."),
        "{said}"
    );
    let declined = titled(&keeper, "Change tenir-workers's settings: declined").await;
    assert!(
        shown(
            &keeper,
            &declined.change.branch,
            &format!("changelog/lab/{brought}.yaml")
        )
        .contains("outcome: declined"),
        "the decline is recorded against what #{} brought",
        pool.change.number
    );
    opens_nothing(&keeper, 4, "the values ops declined are asked").await;
    let record = head(&keeper).await;
    assert!(!record.platforms[&lab()].paused(), "the pause is lifted");
    assert!(tenir_keeper::execute::declined(&record, &lab(), &brought));
    assert!(!tenir_keeper::execute::declined(
        &record,
        &lab(),
        &paused_for
    ));
    let entries = pool_entries(&record);
    let results: Vec<(&str, Option<Outcome>)> = entries
        .iter()
        .map(|(id, entry)| (id.as_str(), entry.outcome))
        .collect();
    assert_eq!(
        results,
        [
            (paused_for.as_str(), Some(Outcome::Undone)),
            (brought.as_str(), Some(Outcome::Declined)),
        ]
    );
}

/// The pull request that undoes a failed pause, which lifts it, is closed:
/// the schedules stay paused, and the status says so, since when, and
/// which pull request lifts the pause.
#[tokio::test]
async fn a_closed_undo_of_a_failed_pause_says_the_schedules_are_paused() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper_with(
        &dir,
        &record(all, false, built_for_tasks),
        None,
        Checks::default(),
        Applies::default(),
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step failed its checks"
    );
    let undo = titled(
        &keeper,
        "Change tenir-workers's settings: the pause step failed its checks",
    )
    .await;
    keeper.host.close(&undo.change).unwrap();
    let said = holds(&keeper.tick().await);
    let n = undo.change.number;
    for words in [
        "Every task's schedule is paused since #".to_owned(),
        format!(
            "#{n} lifts that pause, and it was closed without a merge, so the schedules stay paused: reopen #{n}"
        ),
    ] {
        assert!(said.contains(&words), "{words:?} in {said}");
    }
    assert!(head(&keeper).await.platforms[&lab()].paused());
}

/// The workers' roll fails, and ops close the pull request that reports it
/// and carries their decision: the schedules stay paused, and the status
/// says so. Reopened and answered `leave`, the pause is lifted, as after a
/// failed pause, and the pool stays as the change left it. The decision
/// speaks of the settings change, not of a new version.
#[tokio::test]
async fn a_failed_pool_step_closed_says_the_pause_and_leave_lifts_it() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let keeper = keeper_with(
        &dir,
        &record(all, false, built_for_tasks),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pool step"
    );
    checks.set(Roll::Failed);
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pool step failed its checks"
    );
    let failed = titled(
        &keeper,
        "Change tenir-workers's settings: the pool step failed its checks",
    )
    .await;
    keeper.host.close(&failed.change).unwrap();
    let said = holds(&keeper.tick().await);
    let n = failed.change.number;
    for words in [
        "Every task's schedule is paused since #".to_owned(),
        format!(
            "#{n} records the failed pool step and asks ops what to do, and it was closed without a merge, so the schedules stay paused: reopen #{n}."
        ),
    ] {
        assert!(said.contains(&words), "{words:?} in {said}");
    }
    // Reopened, it merges, and ops answer `leave`.
    keeper.host.reopen(&failed.change).unwrap();
    let mut held = false;
    for _ in 0..4 {
        if let Status::HeldBack { .. } = keeper.tick().await {
            held = true;
            break;
        }
    }
    assert!(held);
    let record = head(&keeper).await;
    let decision = record
        .decisions
        .values()
        .find(|d| d.is_open() && d.cause.starts_with("check/tenir-workers/"))
        .expect("ops' decision");
    let text = format!("{decision:?}");
    assert!(!text.contains("new version"), "{text}");
    assert!(
        text.contains("Lift the pause, and leave tenir-workers as it is now."),
        "{text}"
    );
    answer(&keeper, "pool", "leave").await;
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause lifted"
    );
    let lifted = titled(&keeper, "Change tenir-workers's settings: the pause lifted").await;
    let body = body(&dir, &lifted);
    assert!(
        body.contains("Ops answered leave to the failed pool step.")
            && body.contains("This pull request lifts that pause"),
        "{body}"
    );
    assert!(matches!(keeper.tick().await, Status::Merged { .. }));
    let record = head(&keeper).await;
    assert!(!record.platforms[&lab()].paused(), "the schedules go on");
    let workers = record.platforms[&lab()].component("tenir-workers").unwrap();
    assert!(workers.change.is_none(), "{workers:#?}");
    assert!(
        workers.parameters.contains_key("preStopSeconds"),
        "the pool keeps what the change brought: {workers:#?}"
    );
    assert_eq!(pool_entry(&record).outcome, Some(Outcome::Failed));
}

/// Ops close the pool step's pull request, and then the decline's own,
/// which lifts the pause: the status says the schedules stay paused, and
/// which pull request lifts the pause.
#[tokio::test]
async fn a_closed_decline_of_a_pool_change_says_the_schedules_stay_paused() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(&dir, &record(all, false, built_for_tasks));
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pool step"
    );
    let pool = titled(&keeper, "Change tenir-workers's settings: the pool step").await;
    keeper.host.close(&pool.change).unwrap();
    holds(&keeper.tick().await);
    let declined = titled(&keeper, "Change tenir-workers's settings: declined").await;
    keeper.host.close(&declined.change).unwrap();
    let said = holds(&keeper.tick().await);
    let n = declined.change.number;
    for words in [
        "Every task's schedule is paused since #".to_owned(),
        format!(
            "#{n}, the decline's pull request, which lifts that pause, was closed without a merge too, so the schedules stay paused: reopen #{n}"
        ),
    ] {
        assert!(said.contains(&words), "{words:?} in {said}");
    }
    assert!(
        !said.contains("lifts that pause when it merges. "),
        "{said}"
    );
    assert!(head(&keeper).await.platforms[&lab()].paused());
}

/// Ticks while nothing opens, and gives what the tick said each time.
async fn waits(keeper: &Keeps, ticks: usize) -> Vec<Status> {
    let mut said = Vec::new();
    for _ in 0..ticks {
        let status = keeper.tick().await;
        assert!(!matches!(&status, Status::Opened { .. }), "{status:?}");
        said.push(status);
    }
    said
}

/// The last agent retires: Agent Substrate's settings change merges, which
/// takes the door off the router's list in the record, but the installer's
/// Job has not changed the router on the cluster, or failed to. The door's
/// removal does not open while the router still lists it; once it does not,
/// it opens.
#[tokio::test]
async fn the_door_s_removal_waits_until_the_router_no_longer_lists_it() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let keeper = keeper_with(
        &dir,
        &record(tasks, false, built_for_all),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change agent-substrate's settings on lab"
    );
    checks.set_router(Some(CheckResult::Failed));
    let said = waits(&keeper, 6).await;
    let why: Vec<&String> = said
        .iter()
        .filter_map(|s| match s {
            Status::Applying { why, .. } => Some(why),
            _ => None,
        })
        .collect();
    assert!(
        !why.is_empty(),
        "the status says what it waits for: {said:?}"
    );
    for why in &why {
        assert!(
            why.contains(
                "the door's removal waits until agent-substrate's router no longer lists the door"
            ) && why.contains("tenir-door/sa/door more than rendered"),
            "{why}"
        );
    }
    assert!(
        head(&keeper).await.platforms[&lab()]
            .component("door")
            .is_some(),
        "the door stays while the router lists it"
    );
    assert!(
        !open(&keeper)
            .await
            .iter()
            .any(|c| c.title.starts_with("Remove door")),
        "{:#?}",
        open(&keeper).await
    );
    // The router is as rendered now, or the check cannot say: unknown holds too.
    checks.set_router(Some(CheckResult::Unknown));
    waits(&keeper, 2).await;
    checks.set_router(None);
    let removal = next_opened(&keeper).await;
    assert!(removal.starts_with("Remove door"), "{removal}");
    // The check that held it is Agent Substrate's `router-identities`.
    assert!(
        checks
            .asked_of("installer-access")
            .iter()
            .any(|c| c == "router-identities"),
        "{:?}",
        checks.asked_of("installer-access")
    );
}

/// The first agent: Agent Substrate's settings change lists the door, and
/// the door's install waits until the router does.
#[tokio::test]
async fn the_door_s_install_waits_until_the_router_lists_it() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let keeper = keeper_with(
        &dir,
        &record(all, false, built_for_tasks),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    through_the_pool(&keeper).await;
    assert_eq!(
        next_opened(&keeper).await,
        "Change agent-substrate's settings on lab"
    );
    checks.set_router(Some(CheckResult::Failed));
    let said = waits(&keeper, 6).await;
    assert!(
        said.iter().any(|s| matches!(s, Status::Applying { why, .. }
            if why.contains("the door's install waits until agent-substrate's router lists the door"))),
        "{said:?}"
    );
    assert!(
        head(&keeper).await.platforms[&lab()]
            .component("door")
            .is_none()
    );
    checks.set_router(None);
    assert!(next_opened(&keeper).await.starts_with("Install door "));
}

/// A platform with tasks alone has no door, so its ticks never ask the
/// router.
#[tokio::test]
async fn a_platform_with_tasks_alone_never_asks_the_router() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    checks.set_router(Some(CheckResult::Failed));
    let keeper = keeper_with(
        &dir,
        &record(tasks, false, built_for_tasks),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    for _ in 0..4 {
        let status = keeper.tick().await;
        assert!(!matches!(&status, Status::Applying { .. }), "{status:?}");
    }
    assert!(
        checks
            .asked
            .lock()
            .unwrap()
            .iter()
            .all(|(_, c)| !c.iter().any(|c| c == "router-identities")),
        "{:?}",
        checks.asked.lock().unwrap()
    );
}
