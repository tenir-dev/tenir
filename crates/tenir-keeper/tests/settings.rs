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
use tenir_keeper::checks::platform::{
    ArgsRolled, JobState, LiveObject, PlatformChecks, PodAddress, PoolState, Probe, PullWait,
    RollState, Workload,
};
use tenir_keeper::execute::Checker;
use tenir_keeper::plan::{Inputs, plan};
use tenir_keeper::runs::{RunSummary, RunsError};
use tenir_keeper::{GitDir, Keeper, Status, now};
use tenir_packs::model::{Step, WorkloadKind};
use tenir_packs::render::{ArgoCd, render};
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, CheckResult, Outcome};
use tenir_record::charter::WorkloadType;
use tenir_record::platform::{Component, Parameter, Platform};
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
        issuer: Default::default(),
        for_models: None,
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
    /// The teams whose session driver has no replica that leads, and why.
    down: Arc<Mutex<BTreeMap<String, String>>>,
    /// How many times the drivers were asked about.
    drivers_asked: Arc<Mutex<usize>>,
}

impl Checks {
    fn set(&self, roll: Roll) {
        *self.roll.lock().unwrap() = roll;
    }

    /// The team's driver holds no fresh lease, for `why`.
    fn driver_down(&self, team: &str, why: &str) {
        self.down
            .lock()
            .unwrap()
            .insert(team.to_owned(), why.to_owned());
    }

    /// The team's driver has a replica that leads.
    fn driver_leads(&self, team: &str) {
        self.down.lock().unwrap().remove(team);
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
    fn reads_drivers(&self) -> bool {
        true
    }

    async fn drivers_down(&self, teams: &[Name]) -> Vec<tenir_keeper::execute::DriverDown> {
        *self.drivers_asked.lock().unwrap() += 1;
        let down = self.down.lock().unwrap();
        teams
            .iter()
            .filter_map(|team| {
                down.get(team.as_str())
                    .map(|why| tenir_keeper::execute::DriverDown {
                        team: team.clone(),
                        why: why.clone(),
                    })
            })
            .collect()
    }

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

type Keeps<C = Checks> = Keeper<LocalHost, GitDir, Applies, C>;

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
    record_in(tree(), keep, second_team, built_for)
}

/// The same, from `files` in place of the `agents` tree.
fn record_in(
    mut files: Files,
    keep: impl Fn(WorkloadType) -> bool,
    second_team: bool,
    built_for: impl Fn(&WorkloadRef, WorkloadType) -> bool,
) -> Files {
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
fn keeper_with<C>(
    dir: &TempDir,
    files: &Files,
    runs: Option<Running>,
    checks: C,
    applies: Applies,
) -> Keeps<C> {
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
    let mut keeper =
        Keeper::new(lab(), host, source, Index::builtin().unwrap()).with(applies, checks, inputs());
    // A driver that leads again counts at once, unless a test says otherwise.
    keeper.drivers_lead_for = std::time::Duration::ZERO;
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

async fn head(keeper: &Keeps<impl Checker + Sync>) -> Snapshot {
    let head = keeper.host.head().await.unwrap();
    let (record, errors) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

async fn open(keeper: &Keeps<impl Checker + Sync>) -> Vec<ChangeStatus> {
    keeper.host.all_open_changes().await.unwrap()
}

/// The open pull request titled `title`.
async fn titled(keeper: &Keeps<impl Checker + Sync>, title: &str) -> ChangeStatus {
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
async fn next_opened(keeper: &Keeps<impl Checker + Sync>) -> String {
    let mut last = None;
    for _ in 0..12 {
        match keeper.tick().await {
            Status::Opened { title, .. } => return title,
            Status::Failed { error } => panic!("{error}"),
            status => last = Some(status),
        }
    }
    panic!("nothing opened: {last:?}, {:#?}", open(keeper).await);
}

/// A person's commit on main: what `files` change, merged at once.
async fn person_commits(keeper: &Keeps<impl Checker + Sync>, files: Files) {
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
async fn through_the_pool(keeper: &Keeps<impl Checker + Sync>) {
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
async fn answer(keeper: &Keeps<impl Checker + Sync>, step: &str, option: &str) {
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
        "It holds SIGTERM back 150 seconds.",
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
        platform.contains("preStopSeconds: '150'") || platform.contains("preStopSeconds: \"150\""),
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
        "`preStopSeconds` (none) to 150",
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

/// Ops take `leave` back by removing the decision's file, which the gate
/// lets them do and Tenir not. The keeper acts as if the question had never
/// been answered: it pauses again for the same values, the pause fails
/// again, it asks again, and ops' `retry` pauses once more.
#[tokio::test]
async fn a_left_pause_taken_back_is_planned_and_asked_again() {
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
    let before = head(&keeper).await;
    let left = pool_asked(&before).stem();
    assert!(tenir_keeper::execute::left_settings(&before, &lab(), &left).is_some());
    let (id, _) = before
        .decisions
        .iter()
        .find(|(_, d)| {
            d.answer
                .as_ref()
                .is_some_and(|a| a.option.as_str() == "leave")
        })
        .expect("the decision ops answered leave");
    let path = format!("decisions/{id}.yaml");
    let removal = keeper
        .host
        .open_change_as(
            NewChange {
                branch: "avery/take-back".into(),
                title: "Take the leave back".into(),
                body: String::new(),
                files: BTreeMap::from([(path, None)]),
            },
            "avery",
        )
        .unwrap();
    keeper.host.merge(&removal).await.unwrap();
    let after = head(&keeper).await;
    // The gate lets ops take the leave back and not Tenir.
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
    assert!(tenir_keeper::execute::left_settings(&after, &lab(), &left).is_none());
    // The values are planned again, and the failed pause asks again.
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step failed its checks"
    );
    let mut asked = false;
    for _ in 0..4 {
        if let Status::HeldBack { .. } = keeper.tick().await {
            asked = true;
            break;
        }
    }
    assert!(asked, "ops are asked again");
    assert!(
        head(&keeper)
            .await
            .decisions
            .values()
            .any(|d| d.is_open() && d.cause.starts_with("check/tenir-workers/")),
        "a decision is open again"
    );
    answer(&keeper, "pause", "retry").await;
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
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
async fn waits(keeper: &Keeps<impl Checker + Sync>, ticks: usize) -> Vec<Status> {
    let mut said = Vec::new();
    for _ in 0..ticks {
        let status = keeper.tick().await;
        assert!(!matches!(&status, Status::Opened { .. }), "{status:?}");
        said.push(status);
    }
    said
}

/// The door's identity on the router's list.
const DOOR: &str = "spiffe://cluster.local/ns/tenir-door/sa/door";

/// Agent Substrate's router as the cluster runs it: the list in its
/// Deployment's template, the list each of its pods runs, and its roll.
#[derive(Clone, Default)]
struct Router {
    template: String,
    pods: Vec<(String, String)>,
    rolling: Option<String>,
}

/// A cluster as the keeper's real platform checks see it, through their
/// probe: every workload ready, every Job complete, the worker pool rolled
/// with its hook, and Agent Substrate's router as a test sets it. Whether
/// the router was asked at all is kept.
#[derive(Clone, Default)]
struct Cluster {
    router: Arc<Mutex<Router>>,
    asked: Arc<AtomicBool>,
    pulls: Arc<Mutex<Pulls>>,
}

/// The door's pulls as the cluster has them.
#[derive(Clone, Default)]
struct Pulls {
    /// The door's account names the charter's pull Secret.
    secret: bool,
    /// The door's new pod waits to pull Tenir's image for its key relay,
    /// with this reason and the kubelet's message.
    waiting: bool,
    reason: String,
    message: String,
    /// How many lists of the door's pods fail before one answers: an API
    /// server that did not answer.
    failing: usize,
}

/// The door's routes' version, as its ConfigMap and its Envoy hold it.
const ROUTES: &str = "routes-1";

impl Cluster {
    /// The router's template and both its pods list `list`, its roll done.
    fn router_runs(&self, list: &str) {
        *self.router.lock().unwrap() = Router {
            template: list.to_owned(),
            pods: vec![
                ("atenet-router-5c8d-a".into(), list.to_owned()),
                ("atenet-router-5c8d-b".into(), list.to_owned()),
            ],
            rolling: None,
        };
    }

    fn set_router(&self, change: impl FnOnce(&mut Router)) {
        change(&mut self.router.lock().unwrap());
    }

    fn set_pulls(&self, change: impl FnOnce(&mut Pulls)) {
        change(&mut self.pulls.lock().unwrap());
    }
}

/// The router's container's arguments, with `list` as its allowed identities.
fn router_args(list: &str) -> Vec<String> {
    vec![
        "router".into(),
        format!("--ingress-allowed-spiffe-ids={list}"),
    ]
}

impl Probe for Cluster {
    async fn workload(
        &self,
        _: WorkloadKind,
        _: &str,
        _: &str,
    ) -> Result<Option<Workload>, String> {
        Ok(Some(Workload {
            wanted: 1,
            ready: 1,
            images: Vec::new(),
            pre_stop_sleeps: BTreeMap::from([("worker".into(), 150)]),
        }))
    }
    async fn for_models(
        &self,
        _: &tenir_cluster::for_models::Asked,
    ) -> Result<tenir_cluster::for_models::Seen, String> {
        Err("no model is planned here".into())
    }
    async fn missing_crds(&self, _: &[String]) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    async fn trust_bundles(&self, _: &str) -> Result<usize, String> {
        Ok(1)
    }
    async fn http(
        &self,
        _: &str,
        _: &str,
        _: u16,
        _: &str,
    ) -> Result<Result<(u16, String), String>, String> {
        Ok(Ok((200, String::new())))
    }
    async fn deployment_args(
        &self,
        namespace: &str,
        deployment: &str,
        container: &str,
    ) -> Result<Option<ArgsRolled>, String> {
        assert_eq!(
            (namespace, deployment, container),
            ("ate-system", "atenet-router", "atenet-router")
        );
        self.asked.store(true, Ordering::SeqCst);
        let router = self.router.lock().unwrap().clone();
        Ok(Some(ArgsRolled {
            template: Some(router_args(&router.template)),
            pods: router
                .pods
                .iter()
                .map(|(pod, list)| (pod.clone(), Some(router_args(list))))
                .collect(),
            rolling: router.rolling,
            stalled: None,
        }))
    }
    async fn job(&self, _: &str, _: &str) -> Result<Option<JobState>, String> {
        Ok(Some(JobState::Complete))
    }
    async fn canary(&self) -> Result<Result<String, String>, String> {
        Ok(Ok("the canary started".into()))
    }
    async fn objects(&self, _: &str) -> Result<Vec<LiveObject>, String> {
        Ok(Vec::new())
    }
    async fn pools(&self, _: &str) -> Result<Vec<PoolState>, String> {
        Ok(Vec::new())
    }
    async fn rolls(&self, _: &str) -> Result<Vec<(String, RollState)>, String> {
        Ok(vec![(
            "tenir-workers/tenir-workers".into(),
            RollState::Done { workers: 2 },
        )])
    }
    async fn account_pull_secrets(
        &self,
        namespace: &str,
        account: &str,
    ) -> Result<Vec<String>, String> {
        let named =
            (namespace, account) == ("tenir-door", "door") && self.pulls.lock().unwrap().secret;
        Ok(if named {
            vec!["acme-registry-pull".into()]
        } else {
            Vec::new()
        })
    }
    async fn pull_waits(&self, namespace: &str, _: Option<&str>) -> Result<Vec<PullWait>, String> {
        if namespace != "tenir-door" {
            return Ok(Vec::new());
        }
        let mut pulls = self.pulls.lock().unwrap();
        if pulls.failing > 0 {
            pulls.failing -= 1;
            return Err("the API server did not answer".into());
        }
        Ok(if pulls.waiting {
            vec![PullWait {
                pod: "door-7d9f-a".into(),
                container: "key-relay".into(),
                image: inputs().keeper_image,
                reason: pulls.reason.clone(),
                message: pulls.message.clone(),
            }]
        } else {
            Vec::new()
        })
    }
    async fn config_value(&self, _: &str, _: &str, _: &str) -> Result<Option<String>, String> {
        Ok(Some(ROUTES.into()))
    }
    async fn endpoints(&self, _: &str, _: &str, port: u16) -> Result<Vec<PodAddress>, String> {
        Ok(vec![PodAddress {
            pod: "door-7d9f-a".into(),
            address: "10.0.0.9".into(),
            port,
        }])
    }
    async fn http_at(
        &self,
        _: &str,
        _: &PodAddress,
        _: &str,
    ) -> Result<Result<(u16, String), String>, String> {
        Ok(Ok((
            200,
            format!(
                "{}: \"{ROUTES}\"\n{}: \"{ROUTES}\"\n",
                tenir_packs::render::door::LISTENERS_READOUT,
                tenir_packs::render::door::CLUSTERS_READOUT
            ),
        )))
    }
}

type Real = Keeps<PlatformChecks<Cluster>>;

/// A keeper whose checker is the keeper's own platform checks, on `cluster`,
/// each check looked at once.
fn keeper_real(dir: &TempDir, files: &Files, cluster: &Cluster) -> Real {
    keeper_real_with(dir, files, cluster, Applies::default())
}

/// The same, with `applies` as the GitOps engine.
fn keeper_real_with(dir: &TempDir, files: &Files, cluster: &Cluster, applies: Applies) -> Real {
    let mut checks = PlatformChecks::new(cluster.clone());
    checks.attempts = 1;
    checks.pause = std::time::Duration::ZERO;
    keeper_with(dir, files, Some(Running::default()), checks, applies)
}

/// A parameter of Agent Substrate in the record: empty when it is not set.
fn substrate_text(record: &Snapshot, name: &str) -> String {
    match record.platforms[&lab()]
        .component("agent-substrate")
        .unwrap()
        .parameters
        .get(name)
    {
        Some(Parameter::Text(t)) => t.clone(),
        None => String::new(),
        other => panic!("{name}: {other:?}"),
    }
}

/// What the ticks said while they waited, when they said why.
fn applying(said: &[Status]) -> Vec<String> {
    said.iter()
        .filter_map(|s| match s {
            Status::Applying { why, .. } => Some(why.clone()),
            _ => None,
        })
        .collect()
}

/// The last agent retires, the router's pods still list the door, and the
/// keeper's real checks with the pack's real condition judge it. Agent
/// Substrate's settings change merges: the record's router list no longer
/// has the door, and the condition of `router-identities`
/// (`globalViewers`) is empty, so no sweep asks it. The door's removal
/// asks it all the same, and does not open while a router pod lists the
/// door; it opens once none does and the roll is done.
async fn last_agent_retires(cluster: &Cluster) -> (TempDir, Real, String) {
    let dir = TempDir::new().unwrap();
    let keeper = keeper_real(&dir, &record(tasks, false, built_for_all), cluster);
    let with_door = substrate_text(&head(&keeper).await, "routerIdentities");
    assert!(with_door.contains(DOOR), "{with_door}");
    cluster.router_runs(&with_door);
    assert_eq!(
        next_opened(&keeper).await,
        "Change agent-substrate's settings on lab"
    );
    (dir, keeper, with_door)
}

#[tokio::test]
async fn the_door_s_removal_waits_until_no_router_pod_lists_it() {
    let cluster = Cluster::default();
    let (_dir, keeper, _) = last_agent_retires(&cluster).await;
    let said = waits(&keeper, 6).await;
    let record = head(&keeper).await;
    let without = substrate_text(&record, "routerIdentities");
    assert!(!without.contains(DOOR), "the settings merged: {without}");
    assert_eq!(
        substrate_text(&record, "globalViewers"),
        "",
        "the check's condition is empty now"
    );
    let why = applying(&said);
    assert!(
        !why.is_empty(),
        "the status says what it waits for: {said:?}"
    );
    for why in &why {
        assert!(
            why.contains(
                "the door's removal waits until agent-substrate's router no longer lists the door, for 60m from "
            ) && why.contains(&format!("has {DOOR} more than rendered"))
                && why.contains("pod atenet-router-5c8d-a's"),
            "{why}"
        );
    }
    assert!(record.platforms[&lab()].component("door").is_some());
    assert!(
        !open(&keeper)
            .await
            .iter()
            .any(|c| c.title.starts_with("Remove door")),
        "{:#?}",
        open(&keeper).await
    );
    // The installer's Job takes the door off, and the roll is done.
    cluster.router_runs(&without);
    let removal = next_opened(&keeper).await;
    assert!(removal.starts_with("Remove door"), "{removal}");
}

/// The same, with the router's Deployment already changed and an old pod
/// still serving the door: the removal does not open until that pod is
/// gone and the roll is done.
#[tokio::test]
async fn the_door_s_removal_waits_while_an_old_router_pod_still_lists_it() {
    let cluster = Cluster::default();
    let (_dir, keeper, with_door) = last_agent_retires(&cluster).await;
    waits(&keeper, 2).await;
    let without = substrate_text(&head(&keeper).await, "routerIdentities");
    cluster.set_router(|r| {
        r.template = without.clone();
        r.pods = vec![
            ("atenet-router-7f2a-a".into(), without.clone()),
            ("atenet-router-5c8d-b".into(), with_door.clone()),
        ];
        r.rolling = Some("1 old pods are left".into());
    });
    let why = applying(&waits(&keeper, 4).await);
    assert!(!why.is_empty());
    for why in &why {
        assert!(
            why.contains("its roll is not done: 1 old pods are left")
                && why.contains(&format!(
                    "pod atenet-router-5c8d-b's --ingress-allowed-spiffe-ids has {DOOR} more than rendered"
                ))
                && !why.contains("atenet-router-7f2a-a"),
            "{why}"
        );
    }
    // Every pod listed is new, but the roll is not done: still no.
    cluster.set_router(|r| {
        r.pods = vec![
            ("atenet-router-7f2a-a".into(), without.clone()),
            ("atenet-router-7f2a-b".into(), without.clone()),
        ];
        r.rolling = Some("1 of 2 new pods are available".into());
    });
    let why = applying(&waits(&keeper, 2).await);
    assert!(
        why.iter()
            .all(|w| w.contains("1 of 2 new pods are available")),
        "{why:?}"
    );
    cluster.set_router(|r| r.rolling = None);
    assert!(next_opened(&keeper).await.starts_with("Remove door"));
}

/// The first agent: the door's install waits until the router's template
/// and every pod list the door, and opens then.
#[tokio::test]
async fn the_door_s_install_waits_until_every_router_pod_lists_it() {
    let dir = TempDir::new().unwrap();
    let cluster = Cluster::default();
    let keeper = keeper_real(&dir, &record(all, false, built_for_tasks), &cluster);
    let without = substrate_text(&head(&keeper).await, "routerIdentities");
    assert!(!without.contains(DOOR));
    cluster.router_runs(&without);
    through_the_pool(&keeper).await;
    assert_eq!(
        next_opened(&keeper).await,
        "Change agent-substrate's settings on lab"
    );
    let said = waits(&keeper, 6).await;
    let with_door = substrate_text(&head(&keeper).await, "routerIdentities");
    assert!(with_door.contains(DOOR));
    let why = applying(&said);
    assert!(
        !why.is_empty()
            && why.iter().all(|w| w.contains(
                "the door's install waits until agent-substrate's router lists the door"
            ) && w.contains(&format!(
                "the template's --ingress-allowed-spiffe-ids lacks {DOOR}"
            ))),
        "{said:?}"
    );
    assert!(
        head(&keeper).await.platforms[&lab()]
            .component("door")
            .is_none()
    );
    // The template lists it, one pod does not yet.
    cluster.set_router(|r| {
        r.template = with_door.clone();
        r.pods = vec![
            ("atenet-router-7f2a-a".into(), with_door.clone()),
            ("atenet-router-5c8d-b".into(), without.clone()),
        ];
        r.rolling = Some("1 old pods are left".into());
    });
    let why = applying(&waits(&keeper, 3).await);
    assert!(
        !why.is_empty()
            && why.iter().all(|w| w.contains(&format!(
                "pod atenet-router-5c8d-b's --ingress-allowed-spiffe-ids lacks {DOOR}"
            ))),
        "{why:?}"
    );
    cluster.router_runs(&with_door);
    assert!(next_opened(&keeper).await.starts_with("Install door "));
}

/// The wait has an end. Past it, the door's removal fails as a step that
/// fails its checks does: a pull request records the change, its first step
/// failed with the router's check as evidence, naming the pods that still
/// list the door, and a decision asks ops. While it is open, the door's
/// removal does not open; ops' `retry` waits for the router again.
#[tokio::test]
async fn the_door_s_change_fails_and_asks_ops_once_the_router_wait_passes_its_time() {
    let cluster = Cluster::default();
    let dir = TempDir::new().unwrap();
    let mut keeper = keeper_real(&dir, &record(tasks, false, built_for_all), &cluster);
    keeper.router_within = std::time::Duration::ZERO;
    let with_door = substrate_text(&head(&keeper).await, "routerIdentities");
    cluster.router_runs(&with_door);
    assert_eq!(
        next_opened(&keeper).await,
        "Change agent-substrate's settings on lab"
    );
    let failed = next_opened(&keeper).await;
    assert!(
        failed.starts_with("Remove door") && failed.ends_with(": the router does not follow"),
        "{failed}"
    );
    let change = titled(&keeper, &failed).await;
    let said = body(&dir, &change);
    assert!(
        said.contains("The door's removal waited 0m")
            && said.contains(&format!(
                "pod atenet-router-5c8d-a's --ingress-allowed-spiffe-ids has {DOOR} more than rendered"
            ))
            && said.contains("Nothing of the door's removal reached the cluster"),
        "{said}"
    );
    // It merges: the decision is open, the entry says the step failed and
    // was undone, and the door stays.
    let first = Index::builtin().unwrap().get("door").unwrap().steps.remove[0]
        .id
        .to_string();
    let mut opened = Vec::new();
    for _ in 0..4 {
        opened.push(keeper.tick().await);
    }
    assert!(
        !opened
            .iter()
            .any(|s| matches!(s, Status::Opened { title, .. } if title.starts_with("Remove door"))),
        "{opened:?}"
    );
    let record = head(&keeper).await;
    let decision = record
        .decisions
        .values()
        .find(|d| d.is_open() && d.cause.starts_with("check/door/"))
        .unwrap_or_else(|| panic!("an open decision: {:#?}", record.decisions));
    assert!(
        decision.cause.ends_with(&format!("/{first}")),
        "{}",
        decision.cause
    );
    assert!(
        decision
            .question
            .starts_with("The door's removal did not open: Agent Substrate's router did not come to list exactly what the record renders within 0m of ")
            && decision.question.contains("atenet-router-5c8d-b"),
        "{}",
        decision.question
    );
    let options: Vec<&str> = decision.options.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(options, ["retry", "leave"]);
    // What `leave` costs on a removal: the pool's hook stays with the door.
    assert!(
        decision.options[1]
            .cost
            .contains("the worker pool's drain hook Job and its Role"),
        "{}",
        decision.options[1].cost
    );
    let entry = record
        .changelog
        .values()
        .find(|e| e.summary.starts_with("Remove door"))
        .unwrap();
    assert_eq!(entry.outcome, Some(Outcome::Undone));
    let step = &entry.steps[0];
    assert_eq!(
        step.result,
        Some(tenir_record::changelog::StepResult::Failed)
    );
    assert!(step.revision.is_none(), "no revision carried it");
    assert!(
        step.checks
            .iter()
            .any(|c| c.name == "router-identities" && c.result != CheckResult::Passed)
    );
    assert!(record.platforms[&lab()].component("door").is_some());
    // Ops answer `retry`: the wait starts again, from their answer.
    answer(&keeper, &first, "retry").await;
    keeper.router_within = tenir_keeper::ROUTER_WITHIN;
    let why = applying(&waits(&keeper, 3).await);
    assert!(
        !why.is_empty()
            && why
                .iter()
                .all(|w| w.contains("the door's removal waits until")),
        "{why:?}"
    );
    let without = substrate_text(&head(&keeper).await, "routerIdentities");
    cluster.router_runs(&without);
    let removal = next_opened(&keeper).await;
    assert!(
        removal.starts_with("Remove door") && !removal.ends_with("does not follow"),
        "{removal}"
    );
}

/// Every workload retires, and nothing is placed: the planner wants no
/// Agent Substrate at all, yet the door's removal does not come while the
/// router lists the door. Agent Substrate's settings change
/// takes the door off the router's list first; the door's removal then
/// waits, through the keeper's real checks and the pack's real condition,
/// until no router pod lists the door, and the hour it waits runs from when
/// that change merged.
#[tokio::test]
async fn when_every_workload_retires_the_door_s_removal_waits_until_no_router_pod_lists_it() {
    let cluster = Cluster::default();
    let dir = TempDir::new().unwrap();
    let agents_only = |_: &WorkloadRef, kind: WorkloadType| kind == WorkloadType::Agent;
    let keeper = keeper_real(&dir, &record(|_| false, false, agents_only), &cluster);
    let before = head(&keeper).await;
    assert!(before.workloads.is_empty());
    assert!(before.platforms[&lab()].agents.is_empty(), "nothing placed");
    let with_door = substrate_text(&before, "routerIdentities");
    assert!(with_door.contains(DOOR), "{with_door}");
    cluster.router_runs(&with_door);
    let planned = plan(&before, &lab(), &Index::builtin().unwrap(), &inputs());
    let removed: Vec<&str> = planned
        .components
        .iter()
        .map(|p| p.component.name.as_str())
        .collect();
    assert_eq!(removed, ["door", "tenir-workers", "agent-substrate"]);
    assert_eq!(
        planned
            .settings
            .iter()
            .map(|s| s.component.name.as_str())
            .collect::<Vec<_>>(),
        ["agent-substrate"],
        "the router drops the door first"
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change agent-substrate's settings on lab"
    );
    let said = waits(&keeper, 6).await;
    let record = head(&keeper).await;
    let without = substrate_text(&record, "routerIdentities");
    assert!(!without.contains(DOOR), "the settings merged: {without}");
    let why = applying(&said);
    assert!(
        !why.is_empty(),
        "the status says what it waits for: {said:?}"
    );
    for why in &why {
        assert!(
            why.contains("the door's removal waits until agent-substrate's router no longer lists the door, for 60m from ")
                && why.contains("(when the merge that last changed the router's list in the record reached main)")
                && why.contains(&format!("has {DOOR} more than rendered")),
            "{why}"
        );
    }
    assert!(record.platforms[&lab()].component("door").is_some());
    assert!(
        !open(&keeper)
            .await
            .iter()
            .any(|c| c.title.starts_with("Remove door")),
        "{:#?}",
        open(&keeper).await
    );
    cluster.router_runs(&without);
    let removal = next_opened(&keeper).await;
    assert!(removal.starts_with("Remove door"), "{removal}");
}

/// Every workload retires while Agent Substrate is at the version of the
/// release before this one. This release renders Agent Substrate's files
/// only at the version it pins, so it cannot change that version's router
/// list: no settings change opens, and the door's removal waits, through
/// the keeper's real checks, with a status that says why. The router's
/// hour does not run: with no time at all for the router, nothing goes to
/// ops, and the router is not asked.
#[tokio::test]
async fn on_an_older_agent_substrate_the_door_s_removal_waits_and_says_why() {
    let cluster = Cluster::default();
    let dir = TempDir::new().unwrap();
    let agents_only = |_: &WorkloadRef, kind: WorkloadType| kind == WorkloadType::Agent;
    let mut files = record(|_| false, false, agents_only);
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
    // Agent Substrate as the release before left it: at v1.0.0, its files
    // rendered at v1.0.0.
    let mut platform: Platform = snapshot(&files).platforms[&lab()].clone();
    for c in platform
        .components
        .iter_mut()
        .filter(|c| c.name.as_str() == "agent-substrate")
    {
        assert_eq!(c.version, "v1.0.1");
        c.version = "v1.0.0".into();
    }
    files.insert(
        "platform/lab/platform.yaml".into(),
        Some(serde_saphyr::to_string(&platform).unwrap().into_bytes()),
    );
    for (_, bytes) in files
        .iter_mut()
        .filter(|(path, _)| path.starts_with("platform/lab/system/agent-substrate/"))
    {
        let text = String::from_utf8(bytes.clone().unwrap()).unwrap();
        *bytes = Some(
            text.replace(
                "from the agent-substrate pack at v1.0.1.",
                "from the agent-substrate pack at v1.0.0.",
            )
            .into_bytes(),
        );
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
    let mut keeper = keeper_real(&dir, &files, &cluster);
    keeper.router_within = std::time::Duration::ZERO;
    let before = head(&keeper).await;
    assert_eq!(
        before.platforms[&lab()]
            .component("agent-substrate")
            .unwrap()
            .version,
        "v1.0.0"
    );
    let with_door = substrate_text(&before, "routerIdentities");
    assert!(with_door.contains(DOOR), "{with_door}");
    cluster.router_runs(&with_door);
    let why = applying(&waits(&keeper, 4).await);
    assert!(!why.is_empty(), "the status says what it waits for");
    for why in &why {
        assert!(
            why.starts_with("the door's removal waits: agent-substrate is at v1.0.0, and this release changes its settings only at v1.0.1")
                && why.contains("the router's hour does not run"),
            "{why}"
        );
    }
    let record = head(&keeper).await;
    assert!(open(&keeper).await.is_empty(), "{:#?}", open(&keeper).await);
    assert!(
        !record
            .decisions
            .values()
            .any(|d| d.cause.starts_with("check/door/")),
        "{:#?}",
        record.decisions
    );
    assert!(record.platforms[&lab()].component("door").is_some());
    assert!(
        !cluster.asked.load(Ordering::SeqCst),
        "the router is not asked"
    );
}

/// The hour that the door's change waits for the router runs from when
/// the record's platform file last changed, not from when this keeper
/// started: a keeper that restarts does not wait it again.
#[tokio::test]
async fn a_restarted_keeper_does_not_start_the_router_s_hour_again() {
    let cluster = Cluster::default();
    let (dir, keeper, _) = last_agent_retires(&cluster).await;
    let why = applying(&waits(&keeper, 2).await);
    assert!(!why.is_empty());
    drop(keeper);
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    // The keeper starts again, on the same record, and the hour is a
    // second long: with its start counted from the merge, it is past.
    let host = LocalHost::open(
        dir.path(),
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|_| Gate::Passed),
    )
    .unwrap();
    let source = GitDir(host.repository().to_owned());
    let mut checks = PlatformChecks::new(cluster.clone());
    checks.attempts = 1;
    checks.pause = std::time::Duration::ZERO;
    let mut again: Real = Keeper::new(lab(), host, source, Index::builtin().unwrap())
        .with(Applies::default(), checks, inputs())
        .with_runs(Arc::new(Running::default()));
    again.router_within = std::time::Duration::from_secs(1);
    // Its first tick, by itself: the hour is past at once. Counted from
    // when this keeper first saw the wait, it would only start now, and
    // the tick would say that it waits.
    let first = again.tick().await;
    let Status::Opened { title, .. } = &first else {
        panic!("the restarted keeper's first tick: {first:?}");
    };
    assert!(
        title.starts_with("Remove door") && title.ends_with(": the router does not follow"),
        "{title}"
    );
    let said = body(&dir, &titled(&again, title).await);
    assert!(said.contains("The door's removal waited 0m"), "{said}");
}

/// A platform with tasks alone has no door, so its ticks never ask the
/// router.
#[tokio::test]
async fn a_platform_with_tasks_alone_never_asks_the_router() {
    let dir = TempDir::new().unwrap();
    let cluster = Cluster::default();
    let keeper = keeper_real(&dir, &record(tasks, false, built_for_tasks), &cluster);
    for _ in 0..4 {
        let status = keeper.tick().await;
        assert!(!matches!(&status, Status::Applying { .. }), "{status:?}");
    }
    assert!(!cluster.asked.load(Ordering::SeqCst));
}

/// The `agents` tree whose charter names a pull Secret for Tenir's image.
fn tree_with_a_pull_secret() -> Files {
    let mut files = tree();
    let charter = files.get_mut("charter/lab.yaml").unwrap().as_mut().unwrap();
    let text = String::from_utf8(charter.clone()).unwrap();
    let edited = text.replace(
        "mustReuse:\n  registry: ghcr.io/acme/agents\n",
        "registry:\n  wraps: ghcr.io/acme/agents\n  pushSecret: acme-registry-push\n  pullSecret: acme-registry-pull\n",
    );
    assert_ne!(edited, text);
    *charter = edited.into_bytes();
    files
}

/// containerd's words, as the kubelet gives them, when ghcr.io refuses
/// a pull without credentials.
fn refused_by_the_registry() -> String {
    let image = inputs().keeper_image;
    format!(
        "rpc error: code = Unknown desc = failed to pull and unpack image \"{image}\": failed to resolve reference \"{image}\": failed to authorize: failed to fetch anonymous token: unexpected status from GET request to https://ghcr.io/token?scope=repository%3Atenir-dev%2Ftenir%3Apull&service=ghcr.io: 401 Unauthorized"
    )
}

/// containerd's words when the registry has no such tag.
fn not_found_in_the_registry() -> String {
    let image = inputs().keeper_image;
    format!(
        "rpc error: code = NotFound desc = failed to pull and unpack image \"{image}\": failed to resolve reference \"{image}\": {image}: not found"
    )
}

/// The door's account names the pull Secret, and its new pod's key relay
/// waits to pull with `message`.
fn door_pull_fails(cluster: &Cluster, message: String) {
    cluster.set_pulls(|p| {
        p.secret = true;
        p.waiting = true;
        p.reason = "ErrImagePull".into();
        p.message = message;
    });
}

/// What the pull check says while the door's new pod cannot pull Tenir's
/// image for its key relay because the registry refuses the caller: the
/// end of containerd's words, its cause.
fn door_waits_evidence() -> String {
    let image = inputs().keeper_image;
    format!(
        "waits until no pod of tenir-door waits to pull Tenir's image: pod door-7d9f-a (key-relay) in namespace tenir-door cannot pull {image}: …failed to resolve reference \"{image}\": failed to authorize: failed to fetch anonymous token: unexpected status from GET request to https://ghcr.io/token?scope=…&service=…: 401 Unauthorized. The charter's registry.pullSecret names the Secret acme-registry-pull: if it is not in namespace tenir-door, the user makes it there (Tenir writes none); the pull is retried by itself"
    )
}

/// What an operator reads in the status meanwhile: the pull's words, then
/// the engine's.
fn door_waits() -> String {
    format!(
        "pull-secret: {}; the GitOps engine: the application does not sync",
        door_waits_evidence()
    )
}

/// The first agent, under a charter that names a pull Secret: the ticks up
/// to the door's install merged, its pods not yet applied and healthy
/// (the engine says Progressing), with the keeper's own platform checks.
async fn door_install_merged(dir: &TempDir, cluster: &Cluster, applies: &Applies) -> Real {
    let keeper = keeper_real_with(
        dir,
        &record_in(tree_with_a_pull_secret(), all, false, built_for_tasks),
        cluster,
        applies.clone(),
    );
    let without = substrate_text(&head(&keeper).await, "routerIdentities");
    cluster.router_runs(&without);
    through_the_pool(&keeper).await;
    assert_eq!(
        next_opened(&keeper).await,
        "Change agent-substrate's settings on lab"
    );
    waits(&keeper, 6).await;
    let with_door = substrate_text(&head(&keeper).await, "routerIdentities");
    assert!(with_door.contains(DOOR));
    cluster.router_runs(&with_door);
    let install = next_opened(&keeper).await;
    assert!(install.starts_with("Install door "), "{install}");
    // From here the engine does not report the door healthy.
    applies.stuck.store(true, Ordering::SeqCst);
    let merged = keeper.tick().await;
    assert!(matches!(merged, Status::Merged { .. }), "{merged:?}");
    keeper
}

/// Through the keeper's tick: while the door's step is not applied and a
/// pod of the door waits to pull Tenir's image, the status says the wait,
/// the Secret and the namespace; past the time to apply the step still
/// waits and does not fail, and nothing goes to ops; once the pod runs and
/// the engine reports the door healthy, the step goes on and passes.
#[tokio::test]
async fn the_door_s_install_waits_while_its_relay_cannot_pull_and_goes_on_once_it_can() {
    let dir = TempDir::new().unwrap();
    let cluster = Cluster::default();
    door_pull_fails(&cluster, refused_by_the_registry());
    let applies = Applies::default();
    let mut keeper = door_install_merged(&dir, &cluster, &applies).await;
    let why = applying(&waits(&keeper, 3).await);
    assert_eq!(why, vec![door_waits(); 3]);
    // Its time to apply is up: the wait has no end of its own.
    keeper.apply_within = std::time::Duration::ZERO;
    let why = applying(&waits(&keeper, 3).await);
    assert_eq!(why, vec![door_waits(); 3]);
    let record = head(&keeper).await;
    assert!(
        !record
            .decisions
            .values()
            .any(|d| d.cause.starts_with("check/door/")),
        "nothing goes to ops for the wait"
    );
    assert!(open(&keeper).await.is_empty(), "{:#?}", open(&keeper).await);
    // The user made the Secret: the kubelet's retry pulled, and the engine
    // reports the door healthy.
    cluster.set_pulls(|p| p.waiting = false);
    applies.stuck.store(false, Ordering::SeqCst);
    let done = next_opened(&keeper).await;
    assert!(
        done.starts_with("Install door ") && done.ends_with(": done"),
        "{done}"
    );
    let merged = keeper.tick().await;
    assert!(matches!(merged, Status::Merged { .. }), "{merged:?}");
    let record = head(&keeper).await;
    let entry = record
        .changelog
        .iter()
        .find(|((_, id), _)| id.as_str().starts_with("install-door"))
        .map(|(_, e)| e)
        .expect("the door's entry");
    let step = &entry.steps[0];
    assert!(
        step.checks
            .iter()
            .any(|c| c.name == "pull-secret" && c.result == CheckResult::Passed),
        "{step:#?}"
    );
}

/// Through the keeper's tick: the door's step is late for another reason
/// (the look at its pods before the time check got no answer), and a pod of
/// the door waits to pull all the same: the step fails, and its evidence
/// names the wait beside the engine's words.
#[tokio::test]
async fn a_door_step_late_for_another_reason_names_the_pull_wait_in_its_evidence() {
    let dir = TempDir::new().unwrap();
    let cluster = Cluster::default();
    door_pull_fails(&cluster, refused_by_the_registry());
    let applies = Applies::default();
    let mut keeper = door_install_merged(&dir, &cluster, &applies).await;
    keeper.apply_within = std::time::Duration::ZERO;
    cluster.set_pulls(|p| p.failing = 1);
    let failed = next_opened(&keeper).await;
    assert!(
        failed.starts_with("Install door ") && failed.ends_with("the door step failed its checks"),
        "{failed}"
    );
    waits(&keeper, 1).await;
    let record = head(&keeper).await;
    let entry = record
        .changelog
        .iter()
        .find(|((_, id), _)| id.as_str().starts_with("install-door"))
        .map(|(_, e)| e)
        .expect("the door's entry");
    let checks = &entry.steps[0].checks;
    let named: Vec<(&str, CheckResult, &str)> = checks
        .iter()
        .map(|c| (c.name.as_str(), c.result, c.evidence.as_str()))
        .collect();
    assert!(
        named
            .iter()
            .any(|(name, result, evidence)| *name == "applied"
                && *result == CheckResult::Failed
                && evidence.contains("the application does not sync")),
        "{named:#?}"
    );
    assert!(
        named
            .iter()
            .any(|(name, result, evidence)| *name == "pull-secret"
                && *result == CheckResult::Unknown
                && *evidence == door_waits_evidence()),
        "{named:#?}"
    );
}

/// The door's install entry and its first step's checks, by name, result
/// and evidence.
fn door_checks(record: &Snapshot) -> Vec<(String, CheckResult, String)> {
    let entry = record
        .changelog
        .iter()
        .find(|((_, id), _)| id.as_str().starts_with("install-door"))
        .map(|(_, e)| e)
        .expect("the door's entry");
    entry.steps[0]
        .checks
        .iter()
        .map(|c| (c.name.clone(), c.result, c.evidence.clone()))
        .collect()
}

/// Through the keeper's tick: the registry has no such tag, which no pull
/// Secret answers. The status says the cause where the wait's words go,
/// names no Secret as the fix, and the step's time to apply runs: past
/// it, the step fails, goes to ops, and its evidence holds the cause.
#[tokio::test]
async fn a_door_step_whose_relay_pull_is_not_found_goes_to_ops_after_its_time() {
    let dir = TempDir::new().unwrap();
    let cluster = Cluster::default();
    door_pull_fails(&cluster, not_found_in_the_registry());
    let applies = Applies::default();
    let mut keeper = door_install_merged(&dir, &cluster, &applies).await;
    let image = inputs().keeper_image;
    let evidence = format!(
        "a pod of tenir-door cannot pull Tenir's image for a cause no pull Secret answers, and the step's time to apply runs: pod door-7d9f-a (key-relay) in namespace tenir-door cannot pull {image}: …failed to resolve reference \"{image}\": {image}: not found. The registry did not refuse the caller, so the pull Secret acme-registry-pull is not the cause: the image's name or tag, or the registry, is; the pull is retried by itself"
    );
    let why = applying(&waits(&keeper, 2).await);
    assert_eq!(
        why,
        vec![
            format!("pull-secret: {evidence}; the GitOps engine: the application does not sync");
            2
        ]
    );
    keeper.apply_within = std::time::Duration::ZERO;
    let failed = next_opened(&keeper).await;
    assert!(
        failed.starts_with("Install door ") && failed.ends_with("the door step failed its checks"),
        "{failed}"
    );
    // Its pull request merges: the decision is open.
    for _ in 0..4 {
        keeper.tick().await;
    }
    let record = head(&keeper).await;
    assert!(
        record
            .decisions
            .values()
            .any(|d| d.is_open() && d.cause.starts_with("check/door/")),
        "the failed step goes to ops: {:#?}",
        record.decisions
    );
    let checks = door_checks(&record);
    assert!(
        checks.iter().any(|(name, result, said)| name == "applied"
            && *result == CheckResult::Failed
            && said.contains("the application does not sync")),
        "{checks:#?}"
    );
    assert!(
        checks
            .iter()
            .any(|(name, result, said)| name == "pull-secret"
                && *result == CheckResult::Failed
                && *said == evidence
                && said.contains(": not found.")),
        "{checks:#?}"
    );
}

/// Through the keeper's tick, with a time to apply of a few seconds and a
/// step merged long before: the step waits for the pull Secret; the wait
/// clears while the engine still reports the door progressing, and the
/// step is still applying, nothing to ops, since its time runs again from
/// the last wait; once that time is up with no wait seen, the step fails.
#[tokio::test]
async fn the_door_s_time_to_apply_runs_again_from_the_last_wait() {
    let within = std::time::Duration::from_secs(4);
    let past_it = within + std::time::Duration::from_secs(2);
    let dir = TempDir::new().unwrap();
    let cluster = Cluster::default();
    door_pull_fails(&cluster, refused_by_the_registry());
    let applies = Applies::default();
    let mut keeper = door_install_merged(&dir, &cluster, &applies).await;
    keeper.apply_within = within;
    // The merge is long ago: the time to apply from it is up.
    tokio::time::sleep(past_it).await;
    let why = applying(&waits(&keeper, 1).await);
    assert_eq!(why, vec![door_waits()]);
    // The user made the Secret: the pull succeeds, and the door is not yet
    // available.
    cluster.set_pulls(|p| p.waiting = false);
    let said = waits(&keeper, 2).await;
    assert_eq!(
        applying(&said),
        vec!["the application does not sync".to_owned(); 2],
        "{said:?}"
    );
    assert!(open(&keeper).await.is_empty(), "{:#?}", open(&keeper).await);
    assert!(
        !head(&keeper)
            .await
            .decisions
            .values()
            .any(|d| d.cause.starts_with("check/door/")),
        "nothing goes to ops"
    );
    // The time from the last wait is up.
    tokio::time::sleep(past_it).await;
    let failed = next_opened(&keeper).await;
    assert!(
        failed.starts_with("Install door ") && failed.ends_with("the door step failed its checks"),
        "{failed}"
    );
}

/// The record `files` with its agent `growth/release-helper` placed, and the
/// worker pool's drain hook at 10 seconds where the plan asks 30: the pool's
/// change restarts every worker, and the platform has a team with a driver.
fn with_a_placed_agent(files: Files) -> Files {
    let packs = Index::builtin().unwrap();
    let (record, errors) = Snapshot::from_files(
        files
            .iter()
            .filter_map(|(path, bytes)| Some((path.clone(), bytes.clone()?)))
            .collect(),
    );
    assert!(errors.is_empty(), "{errors:#?}");
    let mut platform = record.platforms[&lab()].clone();
    let agent = WorkloadRef::parse("growth/release-helper").unwrap();
    platform.agents.push(
        tenir_record::platform::PlacedAgent::of(&agent, &record.workloads[&agent].workload, None)
            .unwrap(),
    );
    platform
        .components
        .iter_mut()
        .find(|c| c.name.as_str() == "tenir-workers")
        .unwrap()
        .parameters
        .insert("preStopSeconds".into(), Parameter::Text("10".into()));
    let mut files = files;
    for (path, bytes) in
        tenir_keeper::execute::platform_files(&record, &lab(), &packs, &platform).unwrap()
    {
        files.insert(path.to_string(), bytes);
    }
    files
}

/// A pool change that restarts workers goes on as it does today while every
/// team's session driver has a replica that leads: no word of the drivers.
#[tokio::test]
async fn a_pool_change_with_every_driver_leading_goes_on_as_today() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let keeper = keeper_with(
        &dir,
        &with_a_placed_agent(record(all, false, built_for_all)),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    assert!(*checks.drivers_asked.lock().unwrap() > 0, "asked");
    let pause = titled(&keeper, "Change tenir-workers's settings: the pause step").await;
    let said = body(&dir, &pause);
    assert!(
        said.contains("While a team has a placed agent, the change waits until every such team's session driver leads"),
        "{said}"
    );
}

/// With a team whose driver holds no fresh lease the pool's change does not
/// start: nothing opens, the status names the team and since when, and
/// the step goes on by itself once the driver leads. The pool's step that
/// brings the new settings waits the same way, with the schedules paused.
#[tokio::test]
async fn a_pool_change_waits_for_a_team_whose_driver_does_not_lead_and_says_which() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver, held by session-driver-0, was last renewed at 2026-12-13T08:00:00Z, 90 s ago, and lasts 15 s",
    );
    let keeper = keeper_with(
        &dir,
        &with_a_placed_agent(record(all, false, built_for_all)),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    for _ in 0..3 {
        match keeper.tick().await {
            Status::AwaitingDrivers {
                step,
                teams,
                late,
                why,
                since,
            } => {
                assert_eq!(teams, ["growth"]);
                assert!(!late, "{why}");
                assert!(!since.is_empty());
                assert!(step.contains("tenir-workers"), "{step}");
                for words in [
                    "the session driver of growth does not lead",
                    "growth since ",
                    "90 s ago",
                    "does not start until every team's driver does",
                    "Nothing of the change has begun and nothing is paused",
                    "A release of Tenir and a workload's coming-off still move meanwhile.",
                ] {
                    assert!(why.contains(words), "{words:?} in {why}");
                }
            }
            other => panic!("{other:?}"),
        }
        assert!(open(&keeper).await.is_empty(), "nothing opened while held");
    }
    checks.driver_leads("growth");
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    // The pause merges while the driver leads.
    let mut merged = false;
    for _ in 0..6 {
        match keeper.tick().await {
            Status::Merged { .. } => {
                merged = true;
                break;
            }
            Status::Failed { error } => panic!("{error}"),
            _ => {}
        }
    }
    assert!(merged, "the pause merged");
    // The runs ended: the step that brings the settings waits when the
    // driver fails again, and says the schedules are paused.
    checks.driver_down(
        "growth",
        "Deployment tenir-runs-growth/session-driver has 0 of 2 replicas ready",
    );
    let mut said = None;
    for _ in 0..6 {
        match keeper.tick().await {
            Status::AwaitingDrivers { why, .. } => {
                said = Some(why);
                break;
            }
            Status::Failed { error } => panic!("{error}"),
            _ => {}
        }
    }
    let why = said.expect("the pool step is held");
    assert!(why.contains("pool step"), "{why}");
    assert!(
        why.contains("If they do not lead within 60m, the pause step of tenir-workers's settings change fails: Tenir closes the open pull request of the step that waits, if there is one,"),
        "{why}"
    );
    assert!(why.contains("0 of 2 replicas ready"), "{why}");
    assert!(
        why.contains("Every task's schedule is paused since #"),
        "{why}"
    );
    assert!(
        !open(&keeper)
            .await
            .iter()
            .any(|c| c.title.ends_with("the pool step")),
        "nothing of the pool while held"
    );
    checks.driver_leads("growth");
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pool step"
    );
}

/// A platform with tasks alone has no team with a driver: the keeper never
/// asks about drivers, the pool's change plans what it planned, and its
/// words for ops say nothing of drivers.
#[tokio::test]
async fn a_platform_with_tasks_alone_never_asks_about_drivers() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    checks.driver_down("growth", "must not be asked");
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
    let pause = titled(&keeper, "Change tenir-workers's settings: the pause step").await;
    let said = body(&dir, &pause);
    assert!(said.contains("For ops:"), "{said}");
    assert!(!said.contains("While a team has a placed agent"), "{said}");
    for title in [
        "Change tenir-workers's settings: the pool step",
        "Change tenir-workers's settings: done",
    ] {
        assert_eq!(next_opened(&keeper).await, title);
    }
    assert_eq!(*checks.drivers_asked.lock().unwrap(), 0);
}

/// A pull request whose merge would restart the workers, open and approved
/// when a team's driver stops leading, is not merged and not closed: Tenir
/// says once on it why its merge waits, it keeps its approval, and the same
/// pull request merges once the driver leads again.
#[tokio::test]
async fn an_approved_pull_request_that_restarts_workers_keeps_its_approval_through_a_hold() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let keeper = keeper_with(
        &dir,
        &with_a_placed_agent(record(all, false, built_for_all)),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    let pause = titled(&keeper, "Change tenir-workers's settings: the pause step").await;
    assert_eq!(pause.gate, Gate::Passed, "approved");
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
    );
    for _ in 0..3 {
        match keeper.tick().await {
            Status::AwaitingDrivers { teams, why, .. } => {
                assert_eq!(teams, ["growth"]);
                assert!(why.contains("has no holder"), "{why}");
            }
            other => panic!("{other:?}"),
        }
        let still = titled(&keeper, "Change tenir-workers's settings: the pause step").await;
        assert_eq!(
            still.change.number, pause.change.number,
            "the same pull request"
        );
        assert_eq!(still.gate, Gate::Passed, "it keeps its approval");
    }
    let said = keeper.host.comments(&pause.change).await.unwrap();
    assert_eq!(said.len(), 1, "said once: {said:#?}");
    assert!(
        said[0].body.starts_with("Tenir holds the merge of this pull request: it pauses every task's schedule for a change of the worker pool's settings that restarts its workers, and it must not be merged while a team's session driver does not lead."),
        "{}",
        said[0].body
    );
    for words in [
        "The pull request stays open, and keeps its approval: Tenir merges it once every team's driver leads.",
        "It merges only on the main it was made on, and while it is the plan's step: if main moves past it meanwhile, as a release of Tenir or a workload's coming-off can move it, Tenir closes it and opens the step again from main as it is, and if the plan no longer leads to it, Tenir closes it and opens it again only if the record leads to it again. The approval given to it does not carry over.",
        "A person can still merge it by hand: it keeps its approval and its gate passed, since the gate does not read the cluster. Merged by hand, it pauses every task's schedule while the pull request that brings the new settings is still held until every team's driver has led for a minute; if a team's driver does not lead within an hour of when Tenir first saw it down, the pause step fails and its undo lifts the pause.",
    ] {
        assert!(
            said[0].body.contains(words),
            "{words:?} in {}",
            said[0].body
        );
    }
    checks.driver_leads("growth");
    match keeper.tick().await {
        Status::Merged { change, .. } => assert_eq!(change, pause.change.number),
        other => panic!("{other:?}"),
    }
}

/// A driver that leads on every other tick does not count as leading: the
/// pull request that restarts the workers stays open and unmerged, nothing
/// is closed, and the wait keeps the time it began, so it becomes overdue.
#[tokio::test]
async fn a_driver_that_leads_on_every_other_tick_closes_nothing_and_becomes_overdue() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let mut keeper = keeper_with(
        &dir,
        &with_a_placed_agent(record(all, false, built_for_all)),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    keeper.drivers_lead_for = tenir_keeper::DRIVERS_LEAD_FOR;
    keeper.drivers_within = std::time::Duration::from_secs(2);
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    let pause = titled(&keeper, "Change tenir-workers's settings: the pause step").await;
    let mut since = None;
    let mut late = false;
    for tick in 0..10 {
        if tick % 2 == 0 {
            checks.driver_down(
                "growth",
                "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
            );
        } else {
            checks.driver_leads("growth");
        }
        match keeper.tick().await {
            Status::AwaitingDrivers {
                since: now_since,
                late: now_late,
                why,
                ..
            } => {
                assert_eq!(since.get_or_insert(now_since.clone()), &now_since, "{why}");
                if tick % 2 == 1 {
                    assert!(why.contains("its driver leads again since"), "{why}");
                }
                late = now_late;
            }
            other => panic!("tick {tick}: {other:?}"),
        }
        let open = open(&keeper).await;
        assert_eq!(open.len(), 1, "{open:#?}");
        assert_eq!(open[0].change.number, pause.change.number, "nothing closed");
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    }
    assert!(late, "overdue after its time");
}

/// The webhooks' addresses: every Secret's is `url`.
struct Hook(String);

impl tenir_keeper::notify::Webhooks for Hook {
    fn url<'a>(&'a self, _: &'a str) -> Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>> {
        Box::pin(async move { Some(self.0.clone()) })
    }
}

/// A wait for the drivers past its time rolls nothing: the status says it
/// is overdue and the ways out, and the charter's ops are told once, with
/// the step, the team, since when and what the keeper read, however many
/// ticks it lasts.
#[tokio::test]
async fn an_overdue_wait_for_the_drivers_tells_ops_once_and_rolls_nothing() {
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    checks.driver_down(
        "growth",
        "Deployment tenir-runs-growth/session-driver has 0 of 2 replicas ready",
    );
    let mut keeper = keeper_with(
        &dir,
        &with_a_placed_agent(record(all, false, built_for_all)),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    )
    .with_notifier(Arc::new(tenir_keeper::notify::Notifier {
        webhooks: Box::new(Hook(server.uri())),
        http: reqwest::Client::new(),
        record_url: "https://github.com/acme/record".into(),
    }));
    keeper.drivers_within = std::time::Duration::ZERO;
    for _ in 0..3 {
        match keeper.tick().await {
            Status::AwaitingDrivers { late, why, .. } => {
                assert!(late, "{why}");
                for words in [
                    "This has lasted over 0m: ops were told at ",
                    "Nothing of the change has begun and nothing is paused: it waits until every team's driver leads, whatever time passes",
                    "A release of Tenir and a workload's coming-off still move meanwhile.",
                    "An agent cannot be taken off yet, so for a team whose driver cannot be brought back the way out is to mend the driver",
                ] {
                    assert!(why.contains(words), "{words:?} in {why}");
                }
            }
            other => panic!("{other:?}"),
        }
        assert!(open(&keeper).await.is_empty(), "nothing opened while held");
    }
    let posts = server.received_requests().await.unwrap();
    assert_eq!(posts.len(), 1, "told once");
    let body = String::from_utf8_lossy(&posts[0].body);
    for words in [
        "The change of tenir-workers's settings has waited since ",
        "for the session driver of growth to lead (growth since ",
        "0 of 2 replicas ready",
        "the way out is to mend the driver",
        "https://github.com/acme/record/tree/main/platform/lab",
    ] {
        assert!(body.contains(words), "{words:?} in {body}");
    }
}

/// A keeper whose pool change waits, overdue, for a team's driver, and that
/// tells ops by a webhook at `url`.
fn keeper_told_at(dir: &TempDir, checks: &Checks, url: String) -> Keeps {
    checks.driver_down(
        "growth",
        "Deployment tenir-runs-growth/session-driver has 0 of 2 replicas ready",
    );
    let mut keeper = keeper_with(
        dir,
        &with_a_placed_agent(record(all, false, built_for_all)),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    )
    .with_notifier(Arc::new(tenir_keeper::notify::Notifier {
        webhooks: Box::new(Hook(url)),
        http: reqwest::Client::new(),
        record_url: "https://github.com/acme/record".into(),
    }));
    keeper.drivers_within = std::time::Duration::ZERO;
    keeper
}

/// The overdue wait counts as told only once ops' webhook took the post: a
/// post that fails is tried again at the next tick, and once one is taken
/// the keeper posts no more.
#[tokio::test]
async fn an_overdue_wait_whose_post_fails_is_told_again_at_the_next_tick() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(500))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&server)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();
    let keeper = keeper_told_at(&dir, &Checks::default(), server.uri());
    let mut said = Vec::new();
    for _ in 0..5 {
        match keeper.tick().await {
            Status::AwaitingDrivers { why, .. } => said.push(why),
            other => panic!("{other:?}"),
        }
    }
    assert!(
        said[0].contains("ops are not told yet: the post failed ("),
        "{}",
        said[0]
    );
    assert!(said[0].contains("4 more times"), "{}", said[0]);
    assert!(said[1].contains("3 more times"), "{}", said[1]);
    for why in &said[2..] {
        assert!(why.contains("ops were told at "), "{why}");
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

/// A webhook that keeps failing is tried a bounded number of times for one
/// wait, and the status then says that ops are not told, and why.
#[tokio::test]
async fn an_overdue_wait_stops_posting_after_its_tries() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();
    let keeper = keeper_told_at(&dir, &Checks::default(), server.uri());
    let mut last = String::new();
    for _ in 0..8 {
        match keeper.tick().await {
            Status::AwaitingDrivers { why, .. } => last = why,
            other => panic!("{other:?}"),
        }
    }
    assert!(
        last.contains("ops are not told: the keeper tried 5 times, and the last post failed ("),
        "{last}"
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 5);
}

/// While a pool change waits for the drivers, a task that the record no
/// longer accepts still comes off: the wait holds the roll, not that.
#[tokio::test]
async fn a_task_no_longer_accepted_comes_off_while_a_pool_change_waits_for_the_drivers() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
    );
    let keeper = keeper_with(
        &dir,
        &with_a_placed_agent(record(
            |kind| kind == WorkloadType::Agent,
            false,
            built_for_all,
        )),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Take growth/release-notes off lab"
    );
}

struct Out(Vec<tenir_keeper::self_update::Release>);

impl tenir_keeper::self_update::Releases for Out {
    fn list(
        &self,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Vec<tenir_keeper::self_update::Release>, String>>
                + Send
                + '_,
        >,
    > {
        let listed = self.0.clone();
        Box::pin(async move { Ok(listed) })
    }
}

/// The record `files` with Tenir itself placed, as the plan with Tenir in
/// it places it, rendered by `packs`.
fn with_tenir(files: Files, packs: &Index) -> Files {
    let mut files = files;
    let (snapshot, errors) = Snapshot::from_files(
        files
            .iter()
            .filter_map(|(path, bytes)| Some((path.clone(), bytes.clone()?)))
            .collect(),
    );
    assert!(errors.is_empty(), "{errors:#?}");
    let tenir = plan(&snapshot, &lab(), packs, &inputs_with_tenir())
        .components
        .into_iter()
        .find(|p| p.component.pack.as_str() == "tenir")
        .expect("Tenir in the plan")
        .component;
    let mut platform = snapshot.platforms[&lab()].clone();
    platform.components.push(tenir);
    for (path, bytes) in
        tenir_keeper::execute::platform_files(&snapshot, &lab(), packs, &platform).unwrap()
    {
        files.insert(path.to_string(), bytes);
    }
    files
}

fn inputs_with_tenir() -> Inputs {
    Inputs {
        also: vec!["tenir".into()],
        ..inputs()
    }
}

/// A keeper of `files`, which place Tenir itself, that sees a newer release
/// of Tenir listed, and that release's version.
fn keeper_with_a_release(dir: &TempDir, files: &Files, checks: Checks) -> (Keeps, String) {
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
    let mut parts = env!("CARGO_PKG_VERSION").split('.');
    let major: u64 = parts.next().unwrap().parse().unwrap();
    let minor: u64 = parts.next().unwrap().parse().unwrap();
    let next = format!("{major}.{}.0", minor + 1);
    let mut keeper = Keeper::new(lab(), host, source, Index::builtin().unwrap())
        .with(Applies::default(), checks, inputs_with_tenir())
        .with_runs(Arc::new(Running::default()))
        .with_releases(Arc::new(Out(vec![tenir_keeper::self_update::Release {
            version: next.clone(),
            image: format!("ghcr.io/tenir-dev/tenir:{next}@sha256:{}", "2".repeat(64)),
        }])));
    keeper.drivers_lead_for = std::time::Duration::ZERO;
    (keeper, next)
}

/// While a pool change waits for the drivers, Tenir's own release still
/// moves: it may bring the driver that leads again.
#[tokio::test]
async fn tenir_s_release_moves_while_a_pool_change_waits_for_the_drivers() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
    );
    let files = with_tenir(
        with_a_placed_agent(record(all, false, built_for_all)),
        &Index::builtin().unwrap(),
    );
    let (keeper, next) = keeper_with_a_release(&dir, &files, checks);
    let opened = next_opened(&keeper).await;
    assert!(
        opened.starts_with(&format!("Move tenir v{next}: ")),
        "{opened}"
    );
}

/// A repair of Tenir's that renders the pool's workers as they were
/// restarts them: open while a team's driver does not lead, it is not
/// merged, and stays open with why on it, and the status names the repair.
#[tokio::test]
async fn a_repair_that_restarts_the_pool_s_workers_waits_for_the_drivers() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
    );
    let files = with_a_placed_agent(record(all, false, built_for_all));
    let keeper = keeper_with(
        &dir,
        &files,
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    let (snapshot, errors) = Snapshot::from_files(
        files
            .iter()
            .filter_map(|(path, bytes)| Some((path.clone(), bytes.clone()?)))
            .collect(),
    );
    assert!(errors.is_empty(), "{errors:#?}");
    let mut before = snapshot.platforms[&lab()].clone();
    before
        .components
        .iter_mut()
        .find(|c| c.name.as_str() == "tenir-workers")
        .unwrap()
        .parameters
        .insert("workerCpu".into(), Parameter::Text("750m".into()));
    let reverted = tenir_keeper::execute::platform_files(
        &snapshot,
        &lab(),
        &Index::builtin().unwrap(),
        &before,
    )
    .unwrap();
    let repair = keeper
        .host
        .open_change(NewChange {
            branch: "tenir/repair/repair-growth-release-notes-1".into(),
            title: "Revert Tenir's change settings-tenir-workers-1".into(),
            body: "A repair.".into(),
            files: reverted,
        })
        .await
        .unwrap();
    match keeper.tick().await {
        Status::AwaitingDrivers { step, .. } => assert_eq!(
            step,
            "The repair \"Revert Tenir's change settings-tenir-workers-1\""
        ),
        other => panic!("{other:?}"),
    }
    let open = open(&keeper).await;
    assert_eq!(open.len(), 1, "open, not merged: {open:#?}");
    assert_eq!(open[0].change.number, repair.number);
    let said = keeper.host.comments(&repair).await.unwrap();
    assert!(
        said.last().unwrap().body.starts_with(
            "Tenir holds the merge of this pull request: it restarts the worker pool's workers"
        ),
        "{said:?}"
    );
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

/// A task whose runs fail since the pool's change, which a revert undoes:
/// the repair that would open that revert renders the pool's workers as
/// they were, so with a team's driver down it opens nothing, and it opens
/// once the driver leads.
#[tokio::test]
async fn a_repair_that_would_revert_the_pool_s_change_opens_nothing_while_a_driver_does_not_lead() {
    use tenir_keeper::checks::run::{Cause, Finding, RunCheck};
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let runs = Arc::new(Runs(Mutex::new(Vec::new())));
    let keeper = keeper_with(
        &dir,
        &with_a_placed_agent(record(all, false, built_for_all)),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    )
    .with_run_checks(runs.clone());
    through_the_pool(&keeper).await;
    tick_until(&keeper, |s| matches!(s, Status::Merged { .. })).await;
    let record = head(&keeper).await;
    let (id, entry) = pool_entries(&record).pop().expect("the pool's change");
    assert_eq!(entry.outcome, Some(Outcome::Done), "{id}");
    let result: tenir_keeper::run::RunResult = serde_json::from_value(serde_json::json!({
        "workload": "growth/release-notes", "run": "20261213t070003-7f3a", "outcome": "exited",
        "exitCode": 3, "exitCodeFrom": "the log", "readyAfterSeconds": 1.0,
        "ranForSeconds": 2.0, "cpuSeconds": 0.1, "peakMemoryBytes": 1,
        "usageComplete": true, "refusedHosts": [], "scenario": null, "logTail": "",
    }))
    .unwrap();
    *runs.0.lock().unwrap() = vec![RunCheck {
        workload: WorkloadRef::parse("growth/release-notes").unwrap(),
        job: "release-notes-1".into(),
        result,
        findings: vec![Finding {
            cause: Cause::Failed,
            evidence: "it exited with 3".into(),
        }],
        started: Some(now().to_string()),
        task: None,
        last_good: Some("2026-01-01T00:00:00Z".into()),
        diagnosis: None,
        before: Vec::new(),
    }];
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
    );
    for _ in 0..3 {
        match keeper.tick().await {
            Status::AwaitingDrivers { step, why, .. } => {
                assert_eq!(step, format!("The repair that reverts {id}"), "{why}");
            }
            other => panic!("{other:?}"),
        }
        assert!(open(&keeper).await.is_empty(), "nothing opened while held");
    }
    checks.driver_leads("growth");
    assert_eq!(
        next_opened(&keeper).await,
        format!("Revert Tenir's change {id}")
    );
}

/// The previous release's packs: Agent Substrate and the worker pool one
/// patch behind this release's.
fn previous_release() -> Index {
    let pack = |name: &str| {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        (
            format!("{name}/pack.yaml"),
            std::fs::read_to_string(root.join(format!("suite/packs/previous/{name}/pack.yaml")))
                .unwrap(),
        )
    };
    Index::builtin_with([pack("agent-substrate"), pack("worker-pool")]).unwrap()
}

/// The record `files` with an agent placed, and `components` at the
/// previous release's versions, as that release renders them.
fn built_before(components: &[&str]) -> Files {
    built_before_keeping(all, components)
}

/// The same, with a charter that keeps what `keep` says.
fn built_before_keeping(keep: impl Fn(WorkloadType) -> bool, components: &[&str]) -> Files {
    built_before_placing(keep, components, true)
}

/// The same, with the agent placed only when `agent` says so.
fn built_before_placing(
    keep: impl Fn(WorkloadType) -> bool,
    components: &[&str],
    agent: bool,
) -> Files {
    let mut files = record(keep, false, built_for_all);
    let previous = previous_release();
    let (record, errors) = Snapshot::from_files(
        files
            .iter()
            .filter_map(|(path, bytes)| Some((path.clone(), bytes.clone()?)))
            .collect(),
    );
    assert!(errors.is_empty(), "{errors:#?}");
    let mut platform = record.platforms[&lab()].clone();
    if agent {
        let agent = WorkloadRef::parse("growth/release-helper").unwrap();
        platform.agents.push(
            tenir_record::platform::PlacedAgent::of(
                &agent,
                &record.workloads[&agent].workload,
                None,
            )
            .unwrap(),
        );
    }
    for component in platform
        .components
        .iter_mut()
        .filter(|c| components.contains(&c.name.as_str()))
    {
        component.version = previous
            .get(component.pack.as_str())
            .unwrap()
            .pin
            .version()
            .to_owned();
    }
    for (path, bytes) in
        tenir_keeper::execute::platform_files(&record, &lab(), &previous, &platform).unwrap()
    {
        files.insert(path.to_string(), bytes);
    }
    files
}

/// Ticks, and gives the titles opened, until `until` says so of a status.
async fn tick_until(keeper: &Keeps, until: impl Fn(&Status) -> bool) -> (Vec<String>, Status) {
    let mut opened = Vec::new();
    for _ in 0..40 {
        let status = keeper.tick().await;
        match &status {
            Status::Opened { title, .. } => opened.push(title.clone()),
            Status::Failed { error } => panic!("after {opened:#?}: {error}"),
            _ => {}
        }
        if until(&status) {
            return (opened, status);
        }
    }
    panic!("not yet: {opened:#?}");
}

/// Agent Substrate's upgrade rolls the pools at one of its steps, so it
/// asks the drivers before its first step opens: with a team's driver down
/// nothing of it begins, nothing is paused and no entry is opened, and it
/// starts, its first step on, once the driver leads.
#[tokio::test]
async fn an_agent_substrate_upgrade_waits_for_the_drivers_before_its_first_step() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
    );
    let keeper = keeper_with(
        &dir,
        &built_before(&["agent-substrate", "tenir-workers"]),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    let (opened, held) = tick_until(&keeper, |s| matches!(s, Status::AwaitingDrivers { .. })).await;
    assert!(opened.is_empty(), "nothing opened while held: {opened:#?}");
    let Status::AwaitingDrivers { step, why, .. } = held else {
        unreachable!()
    };
    assert_eq!(step, "The upgrade of agent-substrate");
    assert!(!why.contains("schedule is paused"), "nothing paused: {why}");
    for _ in 0..3 {
        assert!(matches!(
            keeper.tick().await,
            Status::AwaitingDrivers { .. }
        ));
    }
    assert!(open(&keeper).await.is_empty(), "nothing opened while held");
    let record = head(&keeper).await;
    assert!(
        record.platforms[&lab()]
            .component("agent-substrate")
            .unwrap()
            .change
            .is_none(),
        "nothing of the upgrade has begun"
    );
    checks.driver_leads("growth");
    let (opened, _) = tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the worker-pools step")),
    )
    .await;
    assert_eq!(
        opened
            .iter()
            .map(|t| t.rsplit(": ").next().unwrap())
            .collect::<Vec<_>>(),
        [
            "the certificates step",
            "the node-agent step",
            "the pause step",
            "the worker-pools step"
        ]
    );
}

/// The drivers' check of each step after which Agent Substrate's upgrade
/// pauses the schedules or rolls the pools, as the changelog holds it.
fn drivers_checks(record: &Snapshot) -> Vec<(String, CheckRecord)> {
    let entry = record
        .changelog
        .iter()
        .find(|((_, id), _)| id.as_str().starts_with("upgrade-agent-substrate"))
        .map(|(_, entry)| entry)
        .expect("the upgrade's entry");
    entry
        .steps
        .iter()
        .flat_map(|s| {
            s.checks
                .iter()
                .filter(|c| c.name == tenir_keeper::DRIVERS_CHECK)
                .map(|c| (s.id.to_string(), c.clone()))
        })
        .collect()
}

/// With every team's driver leading, the steps before Agent Substrate's
/// pause and its roll each say so in their evidence, naming the team and
/// the step that opens: the change itself shows that neither opened while
/// a driver did not lead. A step's evidence reaches main with the pull
/// request of the step after it, so the roll's is read once the backup
/// step has opened.
#[tokio::test]
async fn an_agent_substrate_upgrade_says_the_drivers_led_as_its_pause_and_its_roll_opened() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper_with(
        &dir,
        &built_before(&["agent-substrate", "tenir-workers"]),
        Some(Running::default()),
        Checks::default(),
        Applies::default(),
    );
    tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the backup step")),
    )
    .await;
    let said = drivers_checks(&head(&keeper).await);
    assert_eq!(
        said.iter()
            .map(|(step, _)| step.as_str())
            .collect::<Vec<_>>(),
        ["node-agent", "pause"],
        "{said:#?}"
    );
    for ((_, check), opens) in said.iter().zip(["pause", "worker-pools"]) {
        assert_eq!(check.result, CheckResult::Passed, "{check:?}");
        assert_eq!(
            check.evidence,
            format!(
                "{} growth, so the {opens} step of agent-substrate opens",
                tenir_keeper::DRIVERS_LED
            )
        );
    }
}

/// [`Checks`] for the steps, with the trait's own answer about the drivers,
/// which asks nothing.
struct Unasked(Checks);

impl Checker for Unasked {
    async fn check(
        &self,
        cluster: &Name,
        c: &Component,
        pack: &Pack,
        step: &Step,
    ) -> Vec<CheckRecord> {
        self.0.check(cluster, c, pack, step).await
    }
}

/// A checker that does not read the drivers lets the upgrade go, as before,
/// but the keeper writes no passed drivers' check from it: it would say a
/// driver leads from no read at all.
#[tokio::test]
async fn an_agent_substrate_upgrade_says_nothing_of_drivers_it_did_not_read() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper_with(
        &dir,
        &built_before(&["agent-substrate", "tenir-workers"]),
        Some(Running::default()),
        Unasked(Checks::default()),
        Applies::default(),
    );
    let mut opened = Vec::new();
    for _ in 0..40 {
        if let Status::Opened { title, .. } = keeper.tick().await {
            let backup = title.ends_with("the backup step");
            opened.push(title);
            if backup {
                break;
            }
        }
    }
    assert!(
        opened
            .last()
            .is_some_and(|t| t.ends_with("the backup step")),
        "{opened:#?}"
    );
    assert!(drivers_checks(&head(&keeper).await).is_empty());
}

/// On a platform with no placed agent, Agent Substrate's upgrade asks
/// nothing about the drivers and its evidence says nothing of them.
#[tokio::test]
async fn an_agent_substrate_upgrade_without_agents_says_nothing_of_drivers() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let keeper = keeper_with(
        &dir,
        &built_before_placing(tasks, &["agent-substrate", "tenir-workers"], false),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the worker-pools step")),
    )
    .await;
    assert!(drivers_checks(&head(&keeper).await).is_empty());
    assert_eq!(*checks.drivers_asked.lock().unwrap(), 0);
}

/// While Agent Substrate's upgrade waits for the drivers before it starts,
/// Tenir's own release still moves: nothing of the upgrade has begun.
#[tokio::test]
async fn tenir_s_release_moves_while_agent_substrate_s_upgrade_waits_for_the_drivers() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
    );
    let files = with_tenir(
        built_before(&["agent-substrate", "tenir-workers"]),
        &previous_release(),
    );
    let (keeper, next) = keeper_with_a_release(&dir, &files, checks);
    let opened = next_opened(&keeper).await;
    assert!(
        opened.starts_with(&format!("Move tenir v{next}: ")),
        "{opened}"
    );
}

/// While Agent Substrate's upgrade waits for the drivers before it starts,
/// a task that the record no longer accepts still comes off.
#[tokio::test]
async fn a_task_no_longer_accepted_comes_off_while_agent_substrate_s_upgrade_waits_for_the_drivers()
{
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
    );
    let keeper = keeper_with(
        &dir,
        &built_before_keeping(
            |kind| kind == WorkloadType::Agent,
            &["agent-substrate", "tenir-workers"],
        ),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    let (opened, _) = tick_until(&keeper, |s| matches!(s, Status::Opened { .. })).await;
    assert_eq!(opened, ["Take growth/release-notes off lab"]);
    assert!(
        head(&keeper).await.platforms[&lab()]
            .component("agent-substrate")
            .unwrap()
            .change
            .is_none(),
        "nothing of the upgrade has begun"
    );
}

/// A driver lost after Agent Substrate's upgrade started holds it before its
/// pause step opens: nothing is paused, and it goes on, pause then roll,
/// once the driver leads.
#[tokio::test]
async fn a_driver_lost_before_agent_substrate_s_pause_holds_it_with_nothing_paused() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let keeper = keeper_with(
        &dir,
        &built_before(&["agent-substrate", "tenir-workers"]),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    let (opened, _) = tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the node-agent step")),
    )
    .await;
    assert!(
        opened.iter().all(|t| t.contains("agent-substrate")),
        "{opened:#?}"
    );
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
    );
    let (opened, held) = tick_until(&keeper, |s| matches!(s, Status::AwaitingDrivers { .. })).await;
    assert!(opened.is_empty(), "nothing opened while held: {opened:#?}");
    let Status::AwaitingDrivers { step, why, .. } = held else {
        unreachable!()
    };
    assert_eq!(step, "The pause step of agent-substrate");
    assert!(!why.contains("schedule is paused"), "nothing paused: {why}");
    // The step that fails is the one the upgrade is at, before the pause.
    assert!(
        why.contains(
            "If they do not lead within 60m, the node-agent step of agent-substrate fails: Tenir closes the open pull request of the step that waits, if there is one,"
        ),
        "{why}"
    );
    for _ in 0..3 {
        assert!(matches!(
            keeper.tick().await,
            Status::AwaitingDrivers { .. }
        ));
    }
    checks.driver_leads("growth");
    let (opened, _) = tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the worker-pools step")),
    )
    .await;
    assert_eq!(
        opened
            .iter()
            .map(|t| t.rsplit(": ").next().unwrap())
            .collect::<Vec<_>>(),
        ["the pause step", "the worker-pools step"]
    );
}

/// A driver lost after the pause merged holds the roll, with the schedules
/// paused: the status says so, and since when.
#[tokio::test]
async fn a_driver_lost_after_the_pause_holds_the_roll_and_says_the_schedules_are_paused() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let keeper = keeper_with(
        &dir,
        &built_before(&["agent-substrate", "tenir-workers"]),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the pause step")),
    )
    .await;
    tick_until(&keeper, |s| matches!(s, Status::Merged { .. })).await;
    checks.driver_down(
        "growth",
        "Deployment tenir-runs-growth/session-driver has 0 of 2 replicas ready",
    );
    let (opened, held) = tick_until(&keeper, |s| matches!(s, Status::AwaitingDrivers { .. })).await;
    assert!(opened.is_empty(), "{opened:#?}");
    let Status::AwaitingDrivers { step, why, .. } = held else {
        unreachable!()
    };
    assert_eq!(step, "The worker-pools step of agent-substrate");
    assert!(
        why.contains("Every task's schedule is paused since #")
            && why.contains("for this upgrade: they go on once the move is done."),
        "{why}"
    );
    for words in [
        "This change is under way, so nothing else of the platform moves while it waits, neither a release of Tenir nor a workload's coming-off.",
        "If they do not lead within 60m, the pause step of agent-substrate fails: Tenir closes the open pull request of the step that waits, if there is one, and the decision for a failed step asks ops what to do.",
    ] {
        assert!(why.contains(words), "{words:?} in {why}");
    }
    checks.driver_leads("growth");
    tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the worker-pools step")),
    )
    .await;
}

/// A driver lost after a pool change paused the schedules, and not back
/// within its time: the pause step fails as one whose wait for the runs
/// fails, with the drivers' check as its reason, and a decision asks ops.
/// Its undo lifts the pause, so the schedules go on, and nothing of the
/// pool was rolled.
#[tokio::test]
async fn a_driver_lost_after_the_pause_past_its_time_fails_the_step_and_the_undo_resumes_the_schedules()
 {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let mut keeper = keeper_with(
        &dir,
        &with_a_placed_agent(record(all, false, built_for_all)),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    keeper.drivers_within = std::time::Duration::ZERO;
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    tick_until(&keeper, |s| matches!(s, Status::Merged { .. })).await;
    assert!(head(&keeper).await.platforms[&lab()].paused());
    checks.driver_down(
        "growth",
        "Deployment tenir-runs-growth/session-driver has 0 of 2 replicas ready",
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
        "session-drivers: the session driver of growth has not led since ",
        "0 of 2 replicas ready",
        "The pause step's undo lifts the pause, so every task's schedule goes on and the workers keep their settings. An agent cannot be taken off yet, so the way on is to mend the driver, its pods and the Lease tenir-session-driver in the team's runs namespace, and then answer retry, which pauses them again",
        "This pull request lifts the pause",
    ] {
        assert!(said.contains(words), "{words:?} in {said}");
    }
    tick_until(&keeper, |s| matches!(s, Status::HeldBack { .. })).await;
    let record = head(&keeper).await;
    let platform = &record.platforms[&lab()];
    assert!(!platform.paused(), "the schedules go on");
    assert_eq!(
        platform.component("tenir-workers").unwrap().parameters["preStopSeconds"],
        Parameter::Text("10".into()),
        "nothing of the pool rolled"
    );
    assert_eq!(pool_entry(&record).outcome, Some(Outcome::Undone));
    let decision = record
        .decisions
        .values()
        .find(|d| d.is_open() && d.cause.starts_with("check/tenir-workers/"))
        .expect("ops' decision");
    assert!(
        decision.options[0].cost.contains("Answer retry only once every team's session driver has led again for a minute: the keeper counts a driver seen without a leader again only then, so a retry before then fails again as soon as the step's checks run."),
        "{:#?}",
        decision.options
    );
    assert!(
        decision
            .question
            .contains("session-drivers: the session driver of growth"),
        "{}",
        decision.question
    );
    assert!(
        !open(&keeper)
            .await
            .iter()
            .any(|c| c.title.ends_with("the pool step")),
        "nothing of the pool opened"
    );
}

/// After Agent Substrate's pause failed for the drivers: the pause step's
/// try failed, its undo lifted the pause, and the upgrade stays open at its
/// pause step, with one decision for ops that says so and when to answer
/// `retry`. Nothing of the pools rolled.
fn pause_failed_for_the_drivers(record: &Snapshot) {
    let platform = &record.platforms[&lab()];
    assert!(!platform.paused(), "the undo lifts the pause");
    let change = platform
        .component("agent-substrate")
        .unwrap()
        .change
        .clone()
        .expect("the upgrade stays under way");
    assert_eq!(change.step.as_str(), "pause");
    let entry = record
        .changelog
        .iter()
        .filter(|((_, id), _)| id.as_str().starts_with("upgrade-agent-substrate-"))
        .map(|(_, entry)| entry)
        .max_by_key(|entry| entry.opened_at.as_jiff())
        .expect("the upgrade's entry");
    assert_eq!(entry.outcome, None, "the entry stays open");
    assert!(
        !entry.steps.iter().any(|s| s.id.as_str() == "worker-pools"),
        "nothing of the pools rolled"
    );
    let decision = record
        .decisions
        .values()
        .find(|d| d.is_open() && d.cause.starts_with("check/agent-substrate/"))
        .expect("ops' decision");
    assert!(decision.cause.ends_with("/pause"), "{}", decision.cause);
    for words in [
        "session-drivers: the session driver of growth has not led since ",
        "The pause step's undo lifts the pause, so every task's schedule goes on while ops decide, and nothing of the pools has rolled. An agent cannot be taken off yet, so the way on is to mend the driver, its pods and the Lease tenir-session-driver in the team's runs namespace, and then answer retry, which pauses them again",
        "This pull request lifts that pause, so the schedules go on while ops decide, and agent-substrate's upgrade stays at its pause step.",
    ] {
        assert!(
            decision.question.contains(words),
            "{words:?} in {}",
            decision.question
        );
    }
    let ids: Vec<&str> = decision.options.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(ids, ["retry", "leave"]);
    assert!(
        decision.options[0].cost.contains(
            "A retry waits, opening nothing and pausing nothing, until every team's session driver has led again for a minute; mend the driver first."
        ),
        "{:#?}",
        decision.options
    );
}

/// A driver lost after Agent Substrate's pause merged, and not back within
/// the real hour on the keeper's clock: the pause fails as any step does,
/// with the drivers' check as its reason, and its undo lifts the pause, so
/// the schedules go on while ops decide. Once the driver has led for its
/// minute, `retry` pauses again and the upgrade goes on from there; the
/// schedules resume at its end.
#[tokio::test]
async fn a_driver_lost_after_agent_substrate_s_pause_past_its_time_fails_the_pause_and_retry_goes_on()
 {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let mut keeper = keeper_with(
        &dir,
        &built_before(&["agent-substrate", "tenir-workers"]),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    substrate_paused(&mut keeper).await;
    checks.driver_down("growth", DOWN);
    match keeper.tick().await {
        Status::AwaitingDrivers { late, why, .. } => assert!(!late, "{why}"),
        other => panic!("{other:?}"),
    }
    keeper.move_drivers_clock(std::time::Duration::from_secs(61 * 60));
    let (opened, _) = tick_until(&keeper, |s| matches!(s, Status::Opened { .. })).await;
    assert_eq!(
        opened,
        ["Move agent-substrate v1.0.1: the pause step failed its checks"]
    );
    tick_until(&keeper, |s| matches!(s, Status::HeldBack { .. })).await;
    pause_failed_for_the_drivers(&head(&keeper).await);
    checks.driver_leads("growth");
    // While ops decide, the keeper reads the drivers: the driver's minute
    // runs from then, so a retry answered once it has gone by opens at
    // once.
    match keeper.tick().await {
        Status::HeldBack { component } => assert_eq!(component, "agent-substrate"),
        other => panic!("{other:?}"),
    }
    keeper.move_drivers_clock(std::time::Duration::from_secs(61));
    answer(&keeper, "pause", "retry").await;
    match keeper.tick().await {
        Status::Opened { title, .. } => {
            assert_eq!(title, "Move agent-substrate v1.0.1: the pause step, try 2");
        }
        other => panic!("the driver has led for its minute: {other:?}"),
    }
    let (opened, _) = tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the worker-pools step")),
    )
    .await;
    assert_eq!(
        opened,
        ["Move agent-substrate v1.0.1: the worker-pools step"]
    );
    assert!(
        head(&keeper).await.platforms[&lab()].paused(),
        "the try pauses the schedules again"
    );
    tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with(": done")),
    )
    .await;
    tick_until(&keeper, |s| matches!(s, Status::Merged { .. })).await;
    assert!(
        !head(&keeper).await.platforms[&lab()].paused(),
        "the schedules resume at the upgrade's end"
    );
}

/// A `retry` of Agent Substrate's failed pause, answered while a team's
/// driver does not lead, and then before it has led for its minute: the
/// try opens nothing and pauses nothing, and the status says what waits
/// and why. Once the driver has led for its minute the try opens; held
/// again while a driver is lost, it does not merge, and Tenir says why on
/// it. It merges once the driver leads again, and the upgrade goes on.
#[tokio::test]
async fn a_retry_of_agent_substrate_s_pause_waits_for_the_drivers_like_the_first_pause() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let mut keeper = keeper_with(
        &dir,
        &built_before(&["agent-substrate", "tenir-workers"]),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    substrate_paused(&mut keeper).await;
    checks.driver_down("growth", DOWN);
    keeper.tick().await;
    keeper.move_drivers_clock(std::time::Duration::from_secs(61 * 60));
    tick_until(&keeper, |s| matches!(s, Status::HeldBack { .. })).await;
    pause_failed_for_the_drivers(&head(&keeper).await);
    answer(&keeper, "pause", "retry").await;
    let waits = |why: &str| {
        for words in [
            "The try of the pause step of agent-substrate that ops asked for waits: the session driver of growth does not lead",
            "Ops answered retry, so the step's try waits until every team's driver has led for a minute, whatever time passes: until then its pull request does not open, or does not merge if it is open, and nothing else of the platform moves.",
            "Nothing is paused.",
        ] {
            assert!(why.contains(words), "{words:?} in {why}");
        }
    };
    for _ in 0..3 {
        match keeper.tick().await {
            Status::AwaitingDrivers { why, .. } => waits(&why),
            other => panic!("nothing opens while the driver is down: {other:?}"),
        }
    }
    checks.driver_leads("growth");
    for _ in 0..2 {
        match keeper.tick().await {
            Status::AwaitingDrivers { why, .. } => {
                waits(&why);
                assert!(why.contains("counts once it has led for 60s"), "{why}");
            }
            other => panic!("nothing opens before the minute: {other:?}"),
        }
    }
    assert!(open(&keeper).await.is_empty(), "nothing opened");
    assert!(
        !head(&keeper).await.platforms[&lab()].paused(),
        "nothing paused"
    );
    keeper.move_drivers_clock(std::time::Duration::from_secs(61));
    match keeper.tick().await {
        Status::Opened { title, .. } => {
            assert_eq!(title, "Move agent-substrate v1.0.1: the pause step, try 2");
        }
        other => panic!("{other:?}"),
    }
    let try_2 = titled(
        &keeper,
        "Move agent-substrate v1.0.1: the pause step, try 2",
    )
    .await;
    checks.driver_down("growth", DOWN);
    for _ in 0..3 {
        match keeper.tick().await {
            Status::AwaitingDrivers { step, why, .. } => {
                assert_eq!(
                    step,
                    "The try of the pause step of agent-substrate that ops asked for"
                );
                // Its merge held, the try says what its wait before it
                // opened said: nothing is paused.
                waits(&why);
            }
            other => panic!("the try does not merge: {other:?}"),
        }
    }
    assert!(
        !head(&keeper).await.platforms[&lab()].paused(),
        "nothing paused"
    );
    let said = keeper.host.comments(&try_2.change).await.unwrap();
    assert_eq!(said.len(), 1, "{said:#?}");
    for words in [
        "Tenir holds the merge of this pull request: it pauses every task's schedule for the upgrade's roll of the worker pool's workers, which follows it,",
        "Ops answered retry to this step. The pull request stays open, and keeps its approval, whatever time passes: Tenir merges it once every team's driver has led for a minute.",
    ] {
        assert!(
            said[0].body.contains(words),
            "{words:?} in {}",
            said[0].body
        );
    }
    checks.driver_leads("growth");
    keeper.tick().await;
    keeper.move_drivers_clock(std::time::Duration::from_secs(61));
    match keeper.tick().await {
        Status::Merged { change, .. } => assert_eq!(change, try_2.change.number),
        other => panic!("{other:?}"),
    }
    assert!(head(&keeper).await.platforms[&lab()].paused());
    tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the worker-pools step")),
    )
    .await;
}

/// Ops close the pull request that records Agent Substrate's failed pause,
/// which is also the one that lifts the pause: the schedules stay paused,
/// and the status names that pull request, says so, and what to do.
#[tokio::test]
async fn closing_the_pull_request_that_lifts_a_failed_pause_says_the_schedules_stay_paused() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let mut keeper = keeper_with(
        &dir,
        &built_before(&["agent-substrate", "tenir-workers"]),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    substrate_paused(&mut keeper).await;
    checks.driver_down("growth", DOWN);
    keeper.tick().await;
    keeper.move_drivers_clock(std::time::Duration::from_secs(61 * 60));
    let (opened, _) = tick_until(&keeper, |s| matches!(s, Status::Opened { .. })).await;
    assert_eq!(
        opened,
        ["Move agent-substrate v1.0.1: the pause step failed its checks"]
    );
    let undo = titled(
        &keeper,
        "Move agent-substrate v1.0.1: the pause step failed its checks",
    )
    .await;
    keeper.host.close_change(&undo.change).await.unwrap();
    let n = undo.change.number;
    for _ in 0..3 {
        match keeper.tick().await {
            Status::Declined { way_back, .. } => {
                for words in [
                    "Every task's schedule is paused since #".to_owned(),
                    format!(
                        "#{n} records the failed pause step, lifts that pause and asks ops what to do, and it was closed without a merge, so the schedules stay paused and agent-substrate's upgrade stays at its pause step: reopen #{n}. Once it merges, the schedules go on, and ops' answer either pauses them again or ends the upgrade there."
                    ),
                ] {
                    assert!(way_back.contains(&words), "{words:?} in {way_back}");
                }
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(head(&keeper).await.platforms[&lab()].paused());
    // Reopened, it merges, and the pause is lifted while ops decide.
    keeper.host.reopen(&undo.change).unwrap();
    let mut merged = false;
    for _ in 0..6 {
        if matches!(keeper.tick().await, Status::Merged { change, .. } if change == n) {
            merged = true;
            break;
        }
    }
    assert!(merged, "#{n} merges once it is reopened");
    assert!(!head(&keeper).await.platforms[&lab()].paused());
}

/// The roll's pull request open when a driver is lost, and the driver not
/// back within the real hour: Tenir closes it, with its own mark, and the
/// pause fails, whose undo lifts the pause. `leave` then ends the upgrade
/// at its pause step: the marker goes, the schedules go on, and the keeper
/// does not try the move again.
#[tokio::test]
async fn an_open_roll_whose_driver_is_lost_past_its_time_is_closed_and_leave_ends_the_upgrade() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let mut keeper = keeper_with(
        &dir,
        &built_before(&["agent-substrate", "tenir-workers"]),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    keeper.drivers_lead_for = tenir_keeper::DRIVERS_LEAD_FOR;
    tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the worker-pools step")),
    )
    .await;
    let roll = open(&keeper)
        .await
        .into_iter()
        .find(|c| c.title.ends_with("the worker-pools step"))
        .expect("the roll's pull request");
    checks.driver_down("growth", DOWN);
    match keeper.tick().await {
        Status::AwaitingDrivers { late, why, .. } => assert!(!late, "{why}"),
        other => panic!("{other:?}"),
    }
    let said = keeper.host.comments(&roll.change).await.unwrap();
    assert_eq!(said.len(), 1, "{said:#?}");
    assert!(
        said[0].body.contains("If they do not lead within 60m, Tenir closes it, the pause step of agent-substrate fails, and the decision for a failed step asks ops what to do."),
        "{}",
        said[0].body
    );
    keeper.move_drivers_clock(std::time::Duration::from_secs(61 * 60));
    let (opened, _) = tick_until(&keeper, |s| matches!(s, Status::HeldBack { .. })).await;
    assert_eq!(
        opened,
        ["Move agent-substrate v1.0.1: the pause step failed its checks"]
    );
    assert!(
        !open(&keeper)
            .await
            .iter()
            .any(|c| c.change.number == roll.change.number),
        "the roll is closed"
    );
    let said = keeper.host.comments(&roll.change).await.unwrap();
    assert!(
        said.last()
            .unwrap()
            .body
            .starts_with(tenir_keeper::branch::CLOSED_BY_TENIR),
        "{said:#?}"
    );
    pause_failed_for_the_drivers(&head(&keeper).await);
    answer(&keeper, "pause", "leave").await;
    let (opened, _) = tick_until(&keeper, |s| matches!(s, Status::Merged { .. })).await;
    assert_eq!(
        opened,
        ["Move agent-substrate v1.0.1: left at the pause step"]
    );
    let record = head(&keeper).await;
    let substrate = record.platforms[&lab()]
        .component("agent-substrate")
        .unwrap();
    assert!(substrate.change.is_none(), "the upgrade ends");
    assert_ne!(substrate.version, "v1.0.1", "it stays at its version");
    assert!(!record.platforms[&lab()].paused());
    for _ in 0..4 {
        match keeper.tick().await {
            Status::Opened { title, .. } => panic!("the keeper tries again: {title}"),
            Status::Failed { error } => panic!("{error}"),
            _ => {}
        }
    }
    assert!(open(&keeper).await.is_empty(), "{:#?}", open(&keeper).await);
}

/// Inside a paused settings change, Tenir's comment on its held pull
/// request says what becomes of it there: it stays open while the wait
/// lasts, and once the wait is overdue Tenir closes it and the pause step
/// fails, whose undo lifts the pause.
#[tokio::test]
async fn a_pool_step_held_inside_a_change_says_that_it_is_closed_once_the_wait_is_overdue() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let keeper = keeper_with(
        &dir,
        &with_a_placed_agent(record(all, false, built_for_all)),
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
    let pool = titled(&keeper, "Change tenir-workers's settings: the pool step").await;
    checks.driver_down("growth", DOWN);
    match keeper.tick().await {
        Status::AwaitingDrivers { late, why, .. } => assert!(!late, "{why}"),
        other => panic!("{other:?}"),
    }
    let said = keeper.host.comments(&pool.change).await.unwrap();
    assert_eq!(said.len(), 1, "{said:#?}");
    for words in [
        "This change is under way. The pull request stays open, and keeps its approval, while the wait lasts: Tenir merges it once every team's driver leads.",
        "If they do not lead within 60m, Tenir closes it, the pause step of tenir-workers's settings change fails, and the decision for a failed step asks ops what to do.",
        "It merges only on the main it was made on: if a person's merge moves main past it meanwhile, Tenir closes it and opens the step again from main as it is once every team's driver leads, and the approval given to it does not carry over.",
        "Tenir holds the merge of this pull request: it restarts the worker pool's workers,",
        "Merged by hand, it restarts the workers while a team's session driver does not lead, and the sessions of that team lose what they wrote since their last save.",
    ] {
        assert!(
            said[0].body.contains(words),
            "{words:?} in {}",
            said[0].body
        );
    }
}

/// The worker pool's own upgrade restarts every worker: with a team's
/// driver down it does not open, and it opens once the driver leads.
#[tokio::test]
async fn the_worker_pool_s_upgrade_waits_for_the_drivers() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
    );
    let keeper = keeper_with(
        &dir,
        &built_before(&["tenir-workers"]),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    let (opened, held) = tick_until(&keeper, |s| matches!(s, Status::AwaitingDrivers { .. })).await;
    assert!(opened.is_empty(), "{opened:#?}");
    let Status::AwaitingDrivers { step, .. } = held else {
        unreachable!()
    };
    assert_eq!(step, "The upgrade of tenir-workers");
    checks.driver_leads("growth");
    let (opened, _) = tick_until(&keeper, |s| matches!(s, Status::Opened { .. })).await;
    assert!(
        opened[0].contains("tenir-workers") && opened[0].ends_with("the pool step"),
        "{opened:#?}"
    );
}

/// A keeper over the host that `keeper_with_a_release` made in `dir`, run
/// by the release `next`: its `tenir` pack pins that release, as the keeper
/// that the first step of Tenir's move starts carries it.
fn the_release_s_keeper(dir: &TempDir, next: &str, checks: Checks) -> Keeps {
    let host = LocalHost::open(
        dir.path(),
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|_| Gate::Passed),
    )
    .unwrap();
    let source = GitDir(host.repository().to_owned());
    let this = Index::builtin()
        .unwrap()
        .get("tenir")
        .unwrap()
        .pin
        .version()
        .to_owned();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let text = std::fs::read_to_string(root.join("packs/tenir/pack.yaml"))
        .unwrap()
        .replacen(&format!("release: {this}"), &format!("release: v{next}"), 1);
    let packs = Index::builtin_with([("tenir/pack.yaml".to_owned(), text)]).unwrap();
    let mut keeper = Keeper::new(lab(), host, source, packs)
        .with(Applies::default(), checks, inputs_with_tenir())
        .with_runs(Arc::new(Running::default()));
    keeper.drivers_lead_for = std::time::Duration::ZERO;
    keeper
}

/// Ticks `ticks` times, and fails if `held` merges meanwhile.
async fn never_merges(keeper: &Keeps, held: &ChangeStatus, ticks: usize) -> Vec<Status> {
    let mut said = Vec::new();
    for _ in 0..ticks {
        let status = keeper.tick().await;
        match &status {
            Status::Merged { change, .. } => assert_ne!(
                *change, held.change.number,
                "the held pull request must not merge: {said:#?}"
            ),
            Status::Failed { error } => panic!("{error}"),
            _ => {}
        }
        said.push(status);
    }
    said
}

/// Whether `branch` holds the commit `revision`: made on a main that had it.
fn made_on(keeper: &Keeps, revision: &str, branch: &str) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(keeper.host.repository())
        .args(["merge-base", "--is-ancestor", revision, branch])
        .status()
        .unwrap()
        .success()
}

/// `held`, whose merge was held for the drivers, was closed by Tenir with
/// its own mark: not merged, recorded as no decline, and its comment says
/// that its approval does not carry over.
async fn closed_by_tenir(keeper: &Keeps, held: &ChangeStatus) {
    assert!(
        !open(keeper)
            .await
            .iter()
            .any(|c| c.change.number == held.change.number),
        "closed"
    );
    let found = keeper.host.change(&held.change).await.unwrap();
    assert_eq!(
        found.state,
        tenir_githost::State::Closed,
        "closed, not merged"
    );
    let said = keeper.host.comments(&held.change).await.unwrap();
    let last = &said.last().expect("a comment").body;
    assert!(
        last.starts_with(tenir_keeper::branch::CLOSED_BY_TENIR),
        "{said:#?}"
    );
    for words in [
        "The approval given to this pull request does not carry over",
        "Nobody declined it, so the record holds no decline.",
    ] {
        assert!(last.contains(words), "{words:?} in {last}");
    }
    let branch = tenir_keeper::branch::branch(&keeper.host, &held.change.branch)
        .await
        .unwrap();
    assert!(
        !matches!(branch, tenir_keeper::branch::Branch::Closed(_)),
        "no decline: {branch:?}"
    );
}

/// A pull request held for the drivers stays open while Tenir's release
/// merges beside it. Main moved under it, so it never merges as it stands:
/// Tenir closes it with its own mark, which records no decline, and once
/// the driver leads it opens the step again from main as the release left
/// it.
#[tokio::test]
async fn a_held_pull_request_is_closed_and_opened_again_from_main_once_tenir_s_release_merges_beside_it()
 {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let files = with_tenir(
        with_a_placed_agent(record(all, false, built_for_all)),
        &Index::builtin().unwrap(),
    );
    let (keeper, next) = keeper_with_a_release(&dir, &files, checks.clone());
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    let held = titled(&keeper, "Change tenir-workers's settings: the pause step").await;
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
    );
    let said = never_merges(&keeper, &held, 8).await;
    assert!(
        said.iter().any(|s| matches!(s, Status::Opened { title, .. } if title.starts_with(&format!("Move tenir v{next}: ")))),
        "{said:#?}"
    );
    assert!(
        head(&keeper).await.platforms[&lab()]
            .component("tenir")
            .unwrap()
            .change
            .is_some(),
        "the release merged beside it: {said:#?}"
    );
    closed_by_tenir(&keeper, &held).await;
    // The release's own keeper ends the move, and the pool's change waits
    // for the driver before it opens again.
    let keeper = the_release_s_keeper(&dir, &next, checks.clone());
    tick_until(&keeper, |s| matches!(s, Status::AwaitingDrivers { .. })).await;
    assert!(open(&keeper).await.is_empty(), "nothing open while held");
    checks.driver_leads("growth");
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    let again = titled(&keeper, "Change tenir-workers's settings: the pause step").await;
    assert_ne!(
        again.change.number, held.change.number,
        "a new pull request"
    );
    assert!(
        shown(&keeper, &again.change.branch, "platform/lab/platform.yaml")
            .contains(&format!("tenir:{next}@")),
        "made on main as the release left it"
    );
}

/// A step of a pack that only models need is under way beside it, which the
/// pool's change does not wait for. Its merge waits for the drivers all the
/// same.
#[tokio::test]
async fn a_held_pull_request_waits_for_the_drivers_while_a_change_for_models_is_under_way() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let mut files = with_a_placed_agent(record(all, false, built_for_all));
    let platform = "platform/lab/platform.yaml";
    let text = String::from_utf8(files[platform].clone().unwrap()).unwrap();
    let packs = Index::builtin().unwrap();
    let version = packs.get("cert-manager").unwrap().pin.version();
    let with = text.replacen(
        "components:\n",
        &format!(
            "components:\n- name: cert-manager\n  pack: cert-manager\n  version: {version}\n  reason: Models need it.\n  change: {{ phase: install, step: cert-manager, entry: install-cert-manager }}\n"
        ),
        1,
    );
    assert_ne!(with, text);
    files.insert(platform.into(), Some(with.into_bytes()));
    let (record, errors) = Snapshot::from_files(
        files
            .iter()
            .filter_map(|(path, bytes)| Some((path.clone(), bytes.clone()?)))
            .collect(),
    );
    assert!(errors.is_empty(), "{errors:#?}");
    for (path, bytes) in
        tenir_keeper::execute::platform_files(&record, &lab(), &packs, &record.platforms[&lab()])
            .unwrap()
    {
        files.insert(path, bytes);
    }
    let keeper = keeper_with(
        &dir,
        &files,
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    let held = titled(&keeper, "Change tenir-workers's settings: the pause step").await;
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
    );
    let said = never_merges(&keeper, &held, 4).await;
    assert!(
        said.iter()
            .all(|s| matches!(s, Status::AwaitingDrivers { .. })),
        "{said:#?}"
    );
}

/// The same with a workload's coming-off: Agent Substrate's upgrade, whose
/// first pull request is held, and the task that the record no longer
/// accepts comes off beside it. That pull request is then closed with
/// Tenir's mark, and the step opens again from main once the driver leads.
#[tokio::test]
async fn a_held_pull_request_is_closed_and_opened_again_from_main_once_a_workload_comes_off_beside_it()
 {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let keeper = keeper_with(
        &dir,
        &built_before_keeping(
            |kind| kind == WorkloadType::Agent,
            &["agent-substrate", "tenir-workers"],
        ),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    let take_off = "Take growth/release-notes off lab";
    let (opened, _) = tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the certificates step")),
    )
    .await;
    assert!(!opened.iter().any(|t| t == take_off), "{opened:#?}");
    let held = titled(&keeper, opened.last().unwrap()).await;
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
    );
    let said = never_merges(&keeper, &held, 6).await;
    assert!(
        said.iter()
            .any(|s| matches!(s, Status::Opened { title, .. } if title == take_off)),
        "{said:#?}"
    );
    let release_notes = WorkloadRef::parse("growth/release-notes").unwrap();
    assert!(
        !head(&keeper).await.platforms[&lab()]
            .workloads
            .iter()
            .any(|w| w.workload == release_notes),
        "the task came off beside it: {said:#?}"
    );
    let moved = keeper.host.head().await.unwrap();
    checks.driver_leads("growth");
    let said = never_merges(&keeper, &held, 6).await;
    closed_by_tenir(&keeper, &held).await;
    let again = said
        .iter()
        .find_map(|s| match s {
            Status::Opened { title, change } if title.ends_with("the certificates step") => {
                Some(*change)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("{said:#?}"));
    assert_ne!(again, held.change.number, "a new pull request");
    let found = keeper
        .host
        .find_change(&held.change.branch)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.change.number, again, "the same step, opened again");
    assert!(
        made_on(&keeper, &moved.0, &found.change.branch),
        "made on main as the coming-off left it"
    );
}

/// Agent Substrate's pack at `release`: the current pack with its pin
/// moved, as a later release of Tenir would bring it.
fn agent_substrate_at(release: &str) -> Index {
    let this = Index::builtin()
        .unwrap()
        .get("agent-substrate")
        .unwrap()
        .pin
        .version()
        .to_owned();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let text = std::fs::read_to_string(root.join("packs/agent-substrate/pack.yaml"))
        .unwrap()
        .replacen(
            &format!("release: {this}"),
            &format!("release: {release}"),
            1,
        );
    Index::builtin_with([("agent-substrate/pack.yaml".to_owned(), text)]).unwrap()
}

/// A release that plans another version of Agent Substrate while the old
/// upgrade's first pull request is held for a driver: that pull request is
/// no longer the plan's step, so it never merges, with the driver down or
/// once it leads. Tenir closes it with its own mark, and the new upgrade
/// opens once the driver leads.
#[tokio::test]
async fn a_held_first_step_that_a_release_planned_away_never_merges() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let files = built_before(&["agent-substrate", "tenir-workers"]);
    let keeper = keeper_with(
        &dir,
        &files,
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    let (opened, _) = tick_until(&keeper, |s| matches!(s, Status::Opened { .. })).await;
    assert!(
        opened[0].contains("agent-substrate") && opened[0].ends_with("the certificates step"),
        "{opened:#?}"
    );
    let held = titled(&keeper, &opened[0]).await;
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
    );
    assert!(matches!(
        keeper.tick().await,
        Status::AwaitingDrivers { .. }
    ));
    // The keeper of a release that pins Agent Substrate at another version.
    let host = LocalHost::open(
        dir.path(),
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|_| Gate::Passed),
    )
    .unwrap();
    let source = GitDir(host.repository().to_owned());
    let mut keeper = Keeper::new(lab(), host, source, agent_substrate_at("v1.0.9"))
        .with(Applies::default(), checks.clone(), inputs())
        .with_runs(Arc::new(Running::default()));
    keeper.drivers_lead_for = std::time::Duration::ZERO;
    let said = never_merges(&keeper, &held, 4).await;
    assert!(
        said.iter()
            .all(|s| matches!(s, Status::AwaitingDrivers { .. })),
        "{said:#?}"
    );
    closed_by_tenir(&keeper, &held).await;
    let said = keeper.host.comments(&held.change).await.unwrap();
    let last = &said.last().unwrap().body;
    assert!(
        last.contains("the record no longer leads to it")
            && last.contains("this step opens again only if the record leads to it again")
            && !last.contains("Tenir opens the step again"),
        "no promise that it opens again: {last}"
    );
    checks.driver_leads("growth");
    let (opened, _) = tick_until(&keeper, |s| matches!(s, Status::Opened { .. })).await;
    assert!(opened[0].ends_with("the certificates step"), "{opened:#?}");
    let new = titled(&keeper, &opened[0]).await;
    assert_ne!(new.change.number, held.change.number);
    assert_ne!(new.change.branch, held.change.branch, "{new:#?}");
    assert!(new.change.branch.contains("v1-0-9"), "{new:#?}");
    assert_eq!(
        keeper
            .host
            .find_change(&held.change.branch)
            .await
            .unwrap()
            .unwrap()
            .state,
        tenir_githost::State::Closed,
        "never merged"
    );
}

/// Before Agent Substrate's upgrade starts, a pin of it in the charter at
/// the version it runs is a way out of the wait for the drivers: the plan
/// no longer leads to the upgrade, so nothing waits.
#[tokio::test]
async fn a_pin_takes_an_upgrade_that_waits_for_the_drivers_away() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
    );
    let keeper = keeper_with(
        &dir,
        &built_before(&["agent-substrate"]),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    let (_, held) = tick_until(&keeper, |s| matches!(s, Status::AwaitingDrivers { .. })).await;
    let Status::AwaitingDrivers { step, why, .. } = held else {
        unreachable!()
    };
    assert_eq!(step, "The upgrade of agent-substrate");
    assert!(
        why.contains("Ops can also take the change away: if its first pull request is open, closing it declines the change, and for an upgrade, a pin of the component in the charter at the version it runs holds the upgrade back; a settings change of the pool has no pin."),
        "{why}"
    );
    let record = head(&keeper).await;
    let runs = record.platforms[&lab()]
        .component("agent-substrate")
        .unwrap()
        .version
        .clone();
    let path = "charter/lab.yaml".to_owned();
    let text = String::from_utf8(record.files[&path].clone()).unwrap();
    assert!(!text.contains("\npins:"), "{text}");
    let pinned = format!("{text}pins:\n  - {{ component: agent-substrate, version: {runs} }}\n");
    person_commits(&keeper, BTreeMap::from([(path, Some(pinned.into_bytes()))])).await;
    for status in waits(&keeper, 4).await {
        assert!(
            !matches!(
                status,
                Status::AwaitingDrivers { .. } | Status::Opened { .. }
            ),
            "{status:?}"
        );
    }
    assert!(open(&keeper).await.is_empty());
}

/// Before Agent Substrate's upgrade starts, its first pull request open and
/// held for a driver: closing it is a way out, which declines the change.
#[tokio::test]
async fn closing_a_held_first_pull_request_declines_the_change() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let keeper = keeper_with(
        &dir,
        &built_before(&["agent-substrate"]),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    let (opened, _) = tick_until(&keeper, |s| matches!(s, Status::Opened { .. })).await;
    assert!(opened[0].ends_with("the certificates step"), "{opened:#?}");
    let held = titled(&keeper, &opened[0]).await;
    checks.driver_down(
        "growth",
        "Lease tenir-runs-growth/tenir-session-driver has no holder: no replica leads",
    );
    assert!(matches!(
        keeper.tick().await,
        Status::AwaitingDrivers { .. }
    ));
    let comments = keeper.host.comments(&held.change).await.unwrap();
    for words in [
        "Tenir holds the merge of this pull request: it starts a change that restarts the worker pool's workers at a later step,",
        "Merged by hand, it starts the change: its steps go on until the one that pauses the schedules for its roll, which waits for every team's driver to lead; if a team's driver does not lead within an hour of when Tenir first saw it down, the step before that one fails, and the decision for a failed step asks ops what to do.",
    ] {
        assert!(
            comments[0].body.contains(words),
            "{words:?} in {}",
            comments[0].body
        );
    }
    keeper.host.close_change(&held.change).await.unwrap();
    let said = never_merges(&keeper, &held, 6).await;
    assert!(
        !matches!(said.last(), Some(Status::AwaitingDrivers { .. })),
        "{said:#?}"
    );
    let record = head(&keeper).await;
    assert!(
        record
            .changelog
            .values()
            .any(|e| e.summary.contains("agent-substrate") && e.outcome == Some(Outcome::Declined)),
        "{said:#?}"
    );
}

/// Agent Substrate's upgrade, through its pause, on a keeper that waits for
/// the drivers with the real lead of a minute and the real hour, timed on
/// its own clock, which the tests move on.
async fn substrate_paused(keeper: &mut Keeps) {
    keeper.drivers_lead_for = tenir_keeper::DRIVERS_LEAD_FOR;
    keeper.drivers_within = tenir_keeper::DRIVERS_WITHIN;
    tick_until(
        keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the pause step")),
    )
    .await;
    tick_until(keeper, |s| matches!(s, Status::Merged { .. })).await;
    assert!(head(keeper).await.platforms[&lab()].paused());
}

const DOWN: &str = "Deployment tenir-runs-growth/session-driver has 0 of 2 replicas ready";

/// Inside Agent Substrate's upgrade, with the schedules paused and a driver
/// down, nothing else of the platform moves while the roll waits: neither
/// Tenir's release nor a task that the record no longer accepts.
#[tokio::test]
async fn inside_a_change_neither_tenir_s_release_nor_a_coming_off_moves_while_the_drivers_wait() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let files = with_tenir(
        built_before_keeping(
            |kind| kind == WorkloadType::Agent,
            &["agent-substrate", "tenir-workers"],
        ),
        &previous_release(),
    );
    let (mut keeper, _) = keeper_with_a_release(&dir, &files, checks.clone());
    substrate_paused(&mut keeper).await;
    checks.driver_down("growth", DOWN);
    for _ in 0..6 {
        match keeper.tick().await {
            Status::AwaitingDrivers {
                step, late, why, ..
            } => {
                assert_eq!(step, "The worker-pools step of agent-substrate");
                assert!(!late, "{why}");
            }
            other => panic!("{other:?}"),
        }
    }
    let record = head(&keeper).await;
    let platform = &record.platforms[&lab()];
    assert!(
        platform.component("tenir").unwrap().change.is_none(),
        "Tenir's release did not move"
    );
    let release_notes = WorkloadRef::parse("growth/release-notes").unwrap();
    assert!(
        platform
            .workloads
            .iter()
            .any(|w| w.workload == release_notes),
        "the task did not come off"
    );
    assert!(
        !open(&keeper)
            .await
            .iter()
            .any(|c| c.title.starts_with("Move tenir") || c.title.starts_with("Take ")),
        "{:#?}",
        open(&keeper).await
    );
}

/// A driver that leads again inside a change holds the roll for the real
/// minute, on the keeper's clock, and the roll opens once it has led that
/// long.
#[tokio::test]
async fn a_driver_back_inside_a_change_holds_the_roll_for_its_minute() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let mut keeper = keeper_with(
        &dir,
        &built_before(&["agent-substrate", "tenir-workers"]),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    substrate_paused(&mut keeper).await;
    checks.driver_down("growth", DOWN);
    tick_until(&keeper, |s| matches!(s, Status::AwaitingDrivers { .. })).await;
    checks.driver_leads("growth");
    for _ in 0..3 {
        match keeper.tick().await {
            Status::AwaitingDrivers { why, late, .. } => {
                assert!(!late, "{why}");
                assert!(
                    why.contains("its driver leads again since")
                        && why.contains("counts once it has led for 60s"),
                    "{why}"
                );
            }
            other => panic!("{other:?}"),
        }
    }
    keeper.move_drivers_clock(std::time::Duration::from_secs(61));
    tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the worker-pools step")),
    )
    .await;
}

/// A driver lost before Agent Substrate's pause, past the real hour on the
/// keeper's clock: the step the upgrade is at, `node-agent`, fails for the
/// drivers with nothing paused, and `retry` is the way on once the driver
/// has led again for its minute. A retry before then fails again at once,
/// and one after it goes on to the pause.
#[tokio::test]
async fn after_a_step_failed_for_the_drivers_retry_goes_on_once_the_driver_has_led_a_minute() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let mut keeper = keeper_with(
        &dir,
        &built_before(&["agent-substrate", "tenir-workers"]),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    keeper.drivers_lead_for = tenir_keeper::DRIVERS_LEAD_FOR;
    keeper.drivers_within = tenir_keeper::DRIVERS_WITHIN;
    tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the node-agent step")),
    )
    .await;
    checks.driver_down("growth", DOWN);
    tick_until(&keeper, |s| matches!(s, Status::AwaitingDrivers { .. })).await;
    keeper.move_drivers_clock(std::time::Duration::from_secs(61 * 60));
    let (opened, _) = tick_until(&keeper, |s| matches!(s, Status::Opened { .. })).await;
    assert!(
        opened[0].ends_with("the node-agent step failed its checks"),
        "{opened:#?}"
    );
    tick_until(&keeper, |s| matches!(s, Status::HeldBack { .. })).await;
    let record = head(&keeper).await;
    assert!(!record.platforms[&lab()].paused(), "nothing paused");
    let decision = record
        .decisions
        .values()
        .find(|d| d.is_open() && d.cause.starts_with("check/agent-substrate/"))
        .expect("ops' decision");
    for words in [
        "Nothing is paused.",
        "the way on is to mend the driver, its pods and the Lease tenir-session-driver in the team's runs namespace, and then answer retry",
    ] {
        assert!(
            decision.question.contains(words),
            "{words:?} in {}",
            decision.question
        );
    }
    assert!(
        decision.options[0].cost.contains(
            "Answer retry only once every team's session driver has led again for a minute"
        ),
        "{:#?}",
        decision.options
    );
    checks.driver_leads("growth");
    answer(&keeper, "node-agent", "retry").await;
    let (opened, _) = tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("failed its checks")),
    )
    .await;
    assert!(
        !opened.iter().any(|t| t.ends_with("the pause step")),
        "a retry before the minute fails again: {opened:#?}"
    );
    tick_until(&keeper, |s| matches!(s, Status::HeldBack { .. })).await;
    keeper.move_drivers_clock(std::time::Duration::from_secs(61));
    answer(&keeper, "node-agent", "retry").await;
    tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the pause step")),
    )
    .await;
}

/// Agent Substrate's pause pull request, open when a driver is lost while
/// the upgrade is at the step before it, is held, and Tenir says what it
/// does and what a merge by hand does: every task's schedule pauses, and the
/// roll is still held.
#[tokio::test]
async fn a_held_pause_says_that_a_merge_by_hand_pauses_the_schedules_and_the_roll_still_waits() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let keeper = keeper_with(
        &dir,
        &built_before(&["agent-substrate", "tenir-workers"]),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the pause step")),
    )
    .await;
    let pause = open(&keeper)
        .await
        .into_iter()
        .find(|c| c.title.ends_with("the pause step"))
        .expect("the pause's pull request");
    checks.driver_down("growth", DOWN);
    match keeper.tick().await {
        Status::AwaitingDrivers { step, .. } => {
            assert_eq!(step, "The pause step of agent-substrate");
        }
        other => panic!("{other:?}"),
    }
    let said = keeper.host.comments(&pause.change).await.unwrap();
    assert_eq!(said.len(), 1, "{said:#?}");
    for words in [
        "Tenir holds the merge of this pull request: it pauses every task's schedule for the upgrade's roll of the worker pool's workers, which follows it,",
        "If they do not lead within 60m, Tenir closes it, the node-agent step of agent-substrate fails",
        "Merged by hand, it pauses every task's schedule while the roll after it is still held until every team's driver has led for a minute; if a team's driver does not lead within an hour of when Tenir first saw it down, the pause step fails and its undo lifts the pause.",
    ] {
        assert!(
            said[0].body.contains(words),
            "{words:?} in {}",
            said[0].body
        );
    }
    assert!(
        !said[0].body.contains("it restarts the workers while"),
        "{}",
        said[0].body
    );
}

/// Tenir's closes on the pull requests from `branch`, and how many of them
/// were opened: each counted once.
async fn closes_and_opens(keeper: &Keeps, branch: &str, numbers: &[u64]) -> (usize, usize) {
    let mut closes = 0;
    for number in numbers {
        let said = keeper
            .host
            .comments(&tenir_githost::ChangeRef {
                number: *number,
                branch: branch.to_owned(),
            })
            .await
            .unwrap();
        closes += said
            .iter()
            .filter(|c| c.body.starts_with(tenir_keeper::branch::CLOSED_BY_TENIR))
            .count();
    }
    (closes, numbers.len())
}

/// Ticks `ticks` times, and gives the numbers of the pull requests opened
/// from `branch`.
async fn opened_from(keeper: &Keeps, branch: &str, ticks: usize) -> Vec<u64> {
    let mut opened = Vec::new();
    for _ in 0..ticks {
        match keeper.tick().await {
            Status::Opened { change, .. } => {
                let found = keeper.host.find_change(branch).await.unwrap();
                if found.is_some_and(|f| f.change.number == change) {
                    opened.push(change);
                }
            }
            Status::Failed { error } => panic!("{error}"),
            _ => {}
        }
    }
    opened
}

/// A person's own merge beside a pull request held before its change
/// starts: Tenir closes the held one with its own mark, and opens the step
/// again only once the driver leads. With main standing still after that,
/// one close and one open, no more.
#[tokio::test]
async fn a_person_s_merge_beside_a_held_first_pull_request_closes_it_once_and_opens_it_once() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let keeper = keeper_with(
        &dir,
        &with_a_placed_agent(record(all, false, built_for_all)),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    let held = titled(&keeper, "Change tenir-workers's settings: the pause step").await;
    let branch = held.change.branch.clone();
    checks.driver_down("growth", DOWN);
    assert!(matches!(
        keeper.tick().await,
        Status::AwaitingDrivers { .. }
    ));
    move_main_by_a_note(&keeper).await;
    let opened = opened_from(&keeper, &branch, 4).await;
    assert!(opened.is_empty(), "nothing opens while the driver is down");
    closed_by_tenir(&keeper, &held).await;
    checks.driver_leads("growth");
    let opened = opened_from(&keeper, &branch, 1).await;
    assert_eq!(opened.len(), 1, "opened again once the driver leads");
    // Held again, with main standing still: no close, no open.
    checks.driver_down("growth", DOWN);
    let more = opened_from(&keeper, &branch, 6).await;
    assert!(more.is_empty(), "{more:?}");
    let mut numbers = vec![held.change.number];
    numbers.extend(&opened);
    assert_eq!(closes_and_opens(&keeper, &branch, &numbers).await, (1, 2));
    assert_eq!(
        open(&keeper)
            .await
            .iter()
            .filter(|c| c.change.branch == branch)
            .count(),
        1,
        "the step opened again is open and held"
    );
}

/// A held pull request that is not the first of Tenir's open ones is asked
/// too when main moves: an older pull request of Tenir's that waits for its
/// gate comes first, and the held one, behind it, is closed with Tenir's
/// own mark in the same tick.
#[tokio::test]
async fn a_held_pull_request_behind_another_open_one_is_closed_once_main_moves() {
    const STRAY: &str = "docs/stray.md";
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let files = with_a_placed_agent(record(all, false, built_for_all));
    let host = LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|input| {
            if input.paths.iter().any(|p| p == STRAY) {
                Gate::Pending
            } else {
                Gate::Passed
            }
        }),
    )
    .unwrap();
    let source = GitDir(host.repository().to_owned());
    let mut keeper = Keeper::new(lab(), host, source, Index::builtin().unwrap())
        .with(Applies::default(), checks.clone(), inputs())
        .with_runs(Arc::new(Running::default()));
    keeper.drivers_lead_for = std::time::Duration::ZERO;
    // An older pull request of Tenir's on the platform, closed while the
    // pause opens and reopened once it is held, so that it comes first.
    let platform = files["platform/lab/platform.yaml"].clone().unwrap();
    let older = keeper
        .host
        .open_change_as(
            NewChange {
                branch: "tenir/older".into(),
                title: "An older change".into(),
                body: String::new(),
                files: BTreeMap::from([
                    (
                        "platform/lab/platform.yaml".to_owned(),
                        Some([platform, b"# older\n".to_vec()].concat()),
                    ),
                    (STRAY.to_owned(), Some(b"Older.\n".to_vec())),
                ]),
            },
            "tenir[bot]",
        )
        .unwrap();
    keeper.host.close(&older).unwrap();
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    let held = titled(&keeper, "Change tenir-workers's settings: the pause step").await;
    checks.driver_down("growth", DOWN);
    assert!(matches!(
        keeper.tick().await,
        Status::AwaitingDrivers { .. }
    ));
    keeper.host.reopen(&older).unwrap();
    let both = open(&keeper).await;
    assert_eq!(
        both.iter().map(|c| c.change.number).collect::<Vec<_>>(),
        [older.number, held.change.number],
        "the held one comes second"
    );
    move_main_by_a_note(&keeper).await;
    keeper.tick().await;
    let still = open(&keeper).await;
    assert!(
        !still.iter().any(|c| c.change.number == held.change.number),
        "closed in the same tick: {still:#?}"
    );
    closed_by_tenir(&keeper, &held).await;
    assert!(
        still.iter().any(|c| c.change.number == older.number),
        "the older one is not Tenir's to close here: {still:#?}"
    );
}

/// A person's own merge beside the roll's pull request held inside Agent
/// Substrate's upgrade, the only way main moves beside it there: Tenir
/// closes it with its own mark, and opens the step again only once the
/// driver leads. With main standing still after that, one close and one
/// open, no more.
#[tokio::test]
async fn a_person_s_merge_beside_a_held_roll_inside_a_change_closes_it_once_and_opens_it_once() {
    let dir = TempDir::new().unwrap();
    let checks = Checks::default();
    let keeper = keeper_with(
        &dir,
        &built_before(&["agent-substrate", "tenir-workers"]),
        Some(Running::default()),
        checks.clone(),
        Applies::default(),
    );
    tick_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the worker-pools step")),
    )
    .await;
    let held = open(&keeper)
        .await
        .into_iter()
        .find(|c| c.title.ends_with("the worker-pools step"))
        .expect("the roll's pull request");
    let branch = held.change.branch.clone();
    checks.driver_down("growth", DOWN);
    assert!(matches!(
        keeper.tick().await,
        Status::AwaitingDrivers { .. }
    ));
    move_main_by_a_note(&keeper).await;
    let opened = opened_from(&keeper, &branch, 4).await;
    assert!(opened.is_empty(), "nothing opens while the driver is down");
    closed_by_tenir(&keeper, &held).await;
    assert!(head(&keeper).await.platforms[&lab()].paused());
    checks.driver_leads("growth");
    let opened = opened_from(&keeper, &branch, 2).await;
    assert_eq!(opened.len(), 1, "opened again once the driver leads");
    checks.driver_down("growth", DOWN);
    let more = opened_from(&keeper, &branch, 6).await;
    assert!(more.is_empty(), "{more:?}");
    let mut numbers = vec![held.change.number];
    numbers.extend(&opened);
    assert_eq!(closes_and_opens(&keeper, &branch, &numbers).await, (1, 2));
}

/// A platform with tasks alone has no session driver: while the pool's
/// change waits for its gate, the keeper reads nothing of its pull request
/// that it read before the wait for the drivers came in, and the comments
/// least of all.
#[tokio::test]
async fn a_platform_with_tasks_alone_reads_no_comment_of_an_open_pull_request() {
    let dir = TempDir::new().unwrap();
    let files = record(all, false, built_for_tasks);
    let host = LocalHost::create(
        dir.path(),
        &files,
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
    assert_eq!(
        next_opened(&keeper).await,
        "Change tenir-workers's settings: the pause step"
    );
    let pause = titled(&keeper, "Change tenir-workers's settings: the pause step").await;
    let before = keeper.host.comments_read(&pause.change);
    for _ in 0..4 {
        keeper.tick().await;
    }
    assert_eq!(open(&keeper).await.len(), 1, "it waits for its gate, open");
    assert_eq!(
        keeper.host.comments_read(&pause.change),
        before,
        "no comment read"
    );
}
