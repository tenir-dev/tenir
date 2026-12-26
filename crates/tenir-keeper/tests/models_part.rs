// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper's tick with models on: it brings what models run on, one
//! change at a time, and what holds that holds models alone. In each case
//! here the charter also has a task and an agent that are accepted and not
//! placed yet, and both are placed whatever becomes of the models.
//! Nothing here runs on a cluster.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tempfile::TempDir;
use tenir_cluster::for_models::{Seen, Served, There};
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine, Target};
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::{Identity, Workdir};
use tenir_githost::{ChangeStatus, Files, Gate, GitHost, State};
use tenir_keeper::adopt::Found;
use tenir_keeper::checks::scenario::{ScenarioOutcome, ScenarioPlan, Scenarios};
use tenir_keeper::declare::Declaration;
use tenir_keeper::execute::Checker;
use tenir_keeper::for_models::ReadForModels;
use tenir_keeper::images::{Held, Images};
use tenir_keeper::plan::{Inputs, plan};
use tenir_keeper::runs::{RunSummary, Runs, RunsError};
use tenir_keeper::self_update::{Release, Releases};
use tenir_keeper::trial::{Progress, Trials, Wrap};
use tenir_keeper::{GitDir, Keeper, Status, now};
use tenir_packs::gate::Said;
use tenir_packs::model::Step;
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, CheckResult, Outcome};
use tenir_record::platform::{Component, Parameter, PlacedAgent};
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::{Name, Snapshot};

const POOLS: &str = "inferencepools.inference.networking.k8s.io";
const CHARTER: &str = "charter/lab.yaml";
const MODEL: &str = "workloads/growth/answers/workload.yaml";
const MODELS: [&str; 4] = ["cert-manager", "kserve", "model-door", "prometheus"];

fn lab() -> Name {
    Name::new("lab").unwrap()
}

/// What is wrong with an application of Argo CD's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sick {
    /// It is applied, and something of it is not healthy.
    Unhealthy,
    /// Its sync failed, or has something left to delete.
    NotSynced,
}

/// Argo CD, which applies each commit at once, but for the applications that
/// the test names.
#[derive(Clone, Default)]
struct Applies {
    sick: Arc<Mutex<BTreeMap<&'static str, Sick>>>,
    /// The application that the keeper may not pin.
    may_not_pin: Arc<Mutex<Option<&'static str>>>,
}

impl Applies {
    fn is(&self, app: &'static str, sick: Sick) {
        self.sick.lock().unwrap().insert(app, sick);
    }

    fn heals(&self) {
        self.sick.lock().unwrap().clear();
    }
}

impl GitOpsEngine for Applies {
    async fn applied(&self, app: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        let sick = self.sick.lock().unwrap().get(app.name.as_str()).copied();
        Ok(Applied {
            synced: sick != Some(Sick::NotSynced),
            revision: Some(revision.to_owned()),
            healthy: sick != Some(Sick::Unhealthy),
            message: sick.map(|sick| format!("{} is {sick:?}", app.name)),
        })
    }

    async fn target(&self, _: &AppRef) -> Result<Target, tenir_cluster::Error> {
        Ok(Target {
            revision: "main".into(),
            keeps_a_pin: true,
            synced: None,
        })
    }

    async fn pin(&self, app: &AppRef, _: &str) -> Result<(), tenir_cluster::Error> {
        if *self.may_not_pin.lock().unwrap() == Some(app.name.as_str()) {
            let why = format!("applications \"{}\" is forbidden", app.name);
            let status = kube::core::Status::failure(&why, "Forbidden").with_code(403);
            return Err(kube::Error::Api(Box::new(status)).into());
        }
        Ok(())
    }
}

/// Every step's check passes, but for the component it names, whose checks
/// cannot be looked at. The cluster runs none of the components, but for the
/// one it names, which is someone else's.
#[derive(Default)]
struct Passes {
    unknown: Option<&'static str>,
    foreign: Option<&'static str>,
}

impl Checker for Passes {
    async fn check(&self, _: &Name, c: &Component, _: &Pack, step: &Step) -> Vec<CheckRecord> {
        let unknown = self.unknown == Some(c.name.as_str());
        vec![CheckRecord {
            name: step.id.to_string(),
            result: if unknown {
                CheckResult::Unknown
            } else {
                CheckResult::Passed
            },
            at: now(),
            evidence: if unknown { "no answer" } else { "ready" }.into(),
        }]
    }

    async fn survey(&self, _: &Name, component: &Component, _: &Pack) -> Found {
        if self.foreign == Some(component.name.as_str()) {
            Found::Foreign {
                difference: "someone else runs one".into(),
            }
        } else {
            Found::Nothing
        }
    }
}

/// What the cluster has of what models run on, as the test says it now, and
/// what it has once it was read again.
#[derive(Clone)]
struct Cluster {
    now: Arc<Mutex<Result<Seen, String>>>,
    then: Arc<Mutex<Option<Seen>>>,
}

impl Cluster {
    fn has(&self, edit: impl FnOnce(&mut Seen)) {
        let mut next = seen();
        edit(&mut next);
        *self.now.lock().unwrap() = Ok(next);
    }

    /// What it has after the next read.
    fn has_after_a_read(&self, edit: impl FnOnce(&mut Seen)) {
        let mut next = seen();
        edit(&mut next);
        *self.then.lock().unwrap() = Some(next);
    }

    fn fails(&self, why: &str) {
        *self.now.lock().unwrap() = Err(why.into());
    }
}

impl ReadForModels for Cluster {
    fn read(&self) -> Pin<Box<dyn Future<Output = Result<Seen, String>> + Send + '_>> {
        let now = self.now.lock().unwrap().clone();
        if let Some(then) = self.then.lock().unwrap().take() {
            *self.now.lock().unwrap() = Ok(then);
        }
        Box::pin(async move { now })
    }
}

/// A cluster with nothing that models run on, and an Argo CD of its own that
/// applies them.
fn seen() -> Seen {
    Seen {
        cert_manager: There::Nothing,
        kserve: There::Nothing,
        keda: There::Nothing,
        router_kinds: Vec::new(),
        default_storage_class: Some("standard".into()),
        no_application: Vec::new(),
        unpinned: Vec::new(),
        namespaces: Vec::new(),
        served: Served::Read(Vec::new()),
        scaled: Served::default(),
    }
}

/// A registry that lacks each image whose name holds one of these.
struct Lacks(&'static [&'static str]);

impl Images for Lacks {
    fn held<'a>(&'a self, image: &'a str) -> Pin<Box<dyn Future<Output = Held> + Send + 'a>> {
        let missing = self.0.iter().any(|part| image.contains(part));
        Box::pin(async move { if missing { Held::Missing } else { Held::There } })
    }
}

/// The releases of Tenir that are out.
struct Out(Vec<Release>);

impl Releases for Out {
    fn list(&self) -> Pin<Box<dyn Future<Output = Result<Vec<Release>, String>> + Send + '_>> {
        let listed = self.0.clone();
        Box::pin(async move { Ok(listed) })
    }
}

/// No workload runs, so a step that waits for the runs goes on.
struct NoRuns;

impl Runs for NoRuns {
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
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// No workload of the records here has a scenario.
impl Scenarios for NoRuns {
    fn run<'a>(
        &'a self,
        plan: &'a ScenarioPlan,
    ) -> Pin<Box<dyn Future<Output = ScenarioOutcome> + Send + 'a>> {
        panic!("a scenario is run: {plan:?}")
    }
}

/// The keeper with what an upgrade of AX asks for.
fn upgrades(
    keeper: Keeper<LocalHost, GitDir, Applies, Passes>,
) -> Keeper<LocalHost, GitDir, Applies, Passes> {
    let runs = Arc::new(NoRuns);
    keeper.with_runs(runs.clone()).with_scenarios(runs)
}

/// Wraps a task's image at once, as the cluster's Job does.
struct Wraps;

impl Trials for Wraps {
    fn wrap<'a>(
        &'a self,
        _: &'a str,
        image: &'a str,
        _: &'a Snapshot,
        _: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Wrap> + Send + 'a>> {
        Box::pin(async move {
            Wrap::Wrapped(Box::new(tenir_oci::Wrapped {
                original: image.into(),
                layer: format!("sha256:{}", "1".repeat(64)),
                wrapped: format!("ghcr.io/acme/agents/triage:wrap-2-2@sha256:{}", "e".repeat(64)),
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

    fn clean_wrap<'a>(&'a self, _: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }

    fn advance<'a>(
        &'a self,
        _: &'a Declaration,
        _: &'a Snapshot,
        _: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Progress> + Send + 'a>> {
        Box::pin(async { Progress::Running })
    }

    fn clean<'a>(&'a self, _: &'a Declaration) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
}

fn inputs() -> Inputs {
    Inputs {
        keeper_image: "ghcr.io/tenir-dev/tenir:0.9.0".into(),
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: "https://github.com/acme/record.git".into(),
        default_storage_class: None,
        gitops_present: true,
        today: None,
        also: vec!["tenir".into()],
        registry_endpoints: Vec::new(),
        registry_read: false,
        issuer: Default::default(),
        for_models: None,
    }
}

/// `record` with `files` laid over it.
fn with(record: &Snapshot, files: &Files) -> Snapshot {
    let mut all = record.files.clone();
    for (path, bytes) in files {
        match bytes {
            Some(bytes) => all.insert(path.clone(), bytes.clone()),
            None => all.remove(path),
        };
    }
    let (record, errors) = Snapshot::from_files(all);
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

/// `record` with its platform as the planner builds it with `inputs`, and
/// two of its agents placed.
fn built(record: &Snapshot, inputs: &Inputs) -> Snapshot {
    let packs = Index::builtin().unwrap();
    let mut bare = record.clone();
    let platform = bare.platforms.get_mut(&lab()).unwrap();
    platform.components.clear();
    platform.agents.clear();
    platform.workloads.clear();
    let mut platform = platform.clone();
    platform.components = plan(&bare, &lab(), &packs, inputs)
        .components
        .into_iter()
        .map(|p| p.component)
        .collect();
    for name in ["claims/intake", "growth/notes"] {
        let agent = WorkloadRef::parse(name).unwrap();
        let accepted = &record.workloads[&agent].workload;
        let at = Timestamp::parse("2026-12-10T09:00:00Z").unwrap();
        platform
            .agents
            .push(PlacedAgent::of(&agent, accepted, Some(at)).unwrap());
    }
    let files = tenir_keeper::execute::platform_files(record, &lab(), &packs, &platform).unwrap();
    with(record, &files)
}

/// A platform that serves two agents, with one more agent, one task and one
/// model accepted, and nothing yet of what models run on.
fn accepted() -> Snapshot {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees");
    let (record, errors) = Snapshot::from_dir(&root.join("agents-placed")).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let charter = String::from_utf8(record.files[CHARTER].clone()).unwrap();
    let edited = charter
        .replace(
            "  - { type: agent, sandbox: gvisor }\n",
            "  - { type: agent, sandbox: gvisor }\n  - { type: task, sandbox: gvisor }\n  - { type: model, sandbox: none }\n",
        )
        .replace(
            "allocations:\n",
            "gpus:\n  nvidia-h100-80gb:\n    nodes: { cloud.google.com/gke-accelerator: nvidia-h100-80gb }\n    memory: 80Gi\n    perNode: 1\n    cpuPerGpu: \"20\"\n    memoryPerGpu: 200Gi\nallocations:\n",
        )
        .replace(
            "sessions: 300 }",
            "sessions: 300, gpus: { nvidia-h100-80gb: 2 }, proofs: { gpuHoursPerWeek: 40 } }",
        );
    let task = "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/triage@sha256:3333333333333333333333333333333333333333333333333333333333333333\nrun: { finishWithin: 5m }\nallocation: { cpu: 500m, memory: 1Gi, atOnce: 1 }\n";
    let model = "kind: Workload\nversion: v1alpha1\ntype: model\nteam: growth\nmodel:\n  source: hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5\n  name: answers\nserve:\n  callers: [\"pod:helpdesk/web\"]\ntraffic:\n  chat:\n    shape: { prompt: 2000, sharedPrefix: 1500, output: 300 }\n    slo: { ttft: 1s, tpot: 50ms, goodput: 99% }\nallocation: { gpus: { nvidia-h100-80gb: 2 } }\n";
    let record = with(
        &record,
        &Files::from([
            (CHARTER.to_owned(), Some(edited.into_bytes())),
            (
                "workloads/growth/triage/workload.yaml".to_owned(),
                Some(task.as_bytes().to_vec()),
            ),
            (MODEL.to_owned(), Some(model.as_bytes().to_vec())),
        ]),
    );
    built(&record, &inputs())
}

/// The same with everything that models run on in place.
fn in_place() -> Snapshot {
    with_models(&accepted())
}

/// `record` with everything that models run on in place.
fn with_models(record: &Snapshot) -> Snapshot {
    let with_models = Inputs {
        for_models: Some(tenir_keeper::plan::ForModels::Read(Box::new(seen()))),
        ..inputs()
    };
    let record = built(record, &with_models);
    for pack in MODELS {
        assert!(record.platforms[&lab()].component(pack).is_some(), "{pack}");
    }
    record
}

/// `record` without the task and the agent that are not placed yet: the
/// tick's status then says what the models wait for, where it would name an
/// agent that waits for its trial.
fn alone(record: &Snapshot) -> Snapshot {
    let waits = ["growth/triage/", "growth/release-helper/"];
    let gone = |path: &&String| {
        waits
            .iter()
            .any(|w| path.starts_with(&format!("workloads/{w}")))
    };
    let files = record.files.keys().filter(gone);
    let without = with(record, &files.map(|path| (path.clone(), None)).collect());
    built(&without, &inputs())
}

/// `record` with the last model gone from the charter's workloads.
fn without_its_model(record: &Snapshot) -> Snapshot {
    with(record, &Files::from([(MODEL.to_owned(), None)]))
}

fn identity(name: &str) -> Identity {
    Identity {
        name: name.into(),
        email: format!("{name}@example.test"),
    }
}

/// Whether a file is the changelog entry of a change for models.
fn of_models(path: &str) -> bool {
    ["install", "upgrade", "remove", "settings"]
        .iter()
        .flat_map(|verb| MODELS.map(|pack| format!("changelog/lab/{verb}-{pack}-")))
        .any(|entry| path.starts_with(&entry))
}

/// A gate that passes what is not of models, and that once someone has
/// approved it.
fn approved() -> Box<GateFn> {
    Box::new(|input| {
        if input.approvals.is_empty() && input.paths.iter().any(|p| of_models(p)) {
            Gate::Pending
        } else {
            Gate::Passed
        }
    })
}

/// The gate as `tenir verify` runs it, with the packs of one release that
/// serves models.
fn verified(packs: Index) -> Box<GateFn> {
    Box::new(move |input| {
        let asked = tenir_packs::gate::Asked {
            actor: input.actor,
            pushers: Some(input.pushers),
            approvals: input.approvals,
            now: now(),
        };
        let (base, head) = (&input.base.0, &input.head.0);
        let judged =
            tenir_packs::gate::judge(input.repository, base, head, asked, &packs, &|_, _| {
                Vec::new()
            });
        let mut report = match judged {
            Ok(report) => report,
            Err(summary) => return Gate::Failed { summary },
        };
        // This build refuses every model, and that alone is not judged here.
        report
            .errors
            .retain(|e| !(e.path == MODEL && e.message.starts_with("models are not ready")));
        report.passed = report.errors.is_empty() && report.verdicts.iter().all(|v| v.allowed());
        match tenir_packs::gate::said(&report) {
            Said::Passed => Gate::Passed,
            Said::Waiting => Gate::Pending,
            Said::Failed(summary) => Gate::Failed { summary },
        }
    })
}

/// This release's packs, with these at other versions.
fn moved(versions: &[(&str, &str)]) -> Index {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs");
    let packs = Index::builtin().unwrap();
    let texts = versions.iter().map(|(pack, version)| {
        let path = format!("{pack}/pack.yaml");
        let text = std::fs::read_to_string(root.join(&path)).unwrap();
        let from = packs.get(pack).unwrap().pin.version();
        let release = format!("release: {from}");
        let text = if text.contains(&release) {
            text.replacen(&release, &format!("release: {version}"), 1)
        } else {
            text.replace(from, version)
        };
        (path, text)
    });
    Index::builtin_with(texts.collect::<Vec<_>>()).unwrap()
}

struct World {
    dir: TempDir,
    bare: PathBuf,
    argo: Applies,
    cluster: Cluster,
    keeper: Keeper<LocalHost, GitDir, Applies, Passes>,
    said: Mutex<String>,
}

impl World {
    fn of(record: &Snapshot) -> Self {
        Self::with(record, Passes::default())
    }

    fn with(record: &Snapshot, checks: Passes) -> Self {
        Self::judged(record, checks, Index::builtin().unwrap(), approved())
    }

    /// A keeper of the release with `packs` over `record`, whose pull
    /// requests `gate` judges.
    fn judged(record: &Snapshot, checks: Passes, packs: Index, gate: Box<GateFn>) -> Self {
        let dir = TempDir::new().unwrap();
        let files: Files = record
            .files
            .iter()
            .map(|(path, bytes)| (path.clone(), Some(bytes.clone())))
            .collect();
        let host = LocalHost::create(
            dir.path(),
            &files,
            "tenir[bot]",
            identity("tenir[bot]"),
            gate,
        )
        .unwrap();
        let bare = host.repository().to_owned();
        let cluster = Cluster {
            now: Arc::new(Mutex::new(Ok(seen()))),
            then: Arc::default(),
        };
        let argo = Applies::default();
        let keeper = Self::keeper(host, &bare, packs, &argo, checks, &cluster);
        Self {
            dir,
            bare,
            argo,
            cluster,
            keeper,
            said: Mutex::new(String::new()),
        }
    }

    fn keeper(
        host: LocalHost,
        bare: &Path,
        packs: Index,
        argo: &Applies,
        checks: Passes,
        cluster: &Cluster,
    ) -> Keeper<LocalHost, GitDir, Applies, Passes> {
        Keeper::new(lab(), host, GitDir(bare.to_owned()), packs)
            .with(argo.clone(), checks, inputs())
            .with_trials(Arc::new(Wraps))
            .with_for_models(Arc::new(cluster.clone()))
    }

    /// The keeper stops, and one of the release with `packs` starts on the
    /// same record, whose pull requests `gate` judges.
    fn starts_again(&mut self, checks: Passes, packs: Index, gate: Box<GateFn>) {
        let host =
            LocalHost::open(self.dir.path(), "tenir[bot]", identity("tenir[bot]"), gate).unwrap();
        self.keeper = Self::keeper(host, &self.bare, packs, &self.argo, checks, &self.cluster);
    }

    /// The version of a component on main, and its change's step.
    async fn at(&self, component: &str) -> Option<(String, Option<String>)> {
        let record = self.main().await;
        let found = record.platforms[&lab()].component(component)?;
        let step = found.change.as_ref().map(|c| c.step.to_string());
        Some((found.version.clone(), step))
    }

    /// Ticks and approves until `done` says so of a component on main.
    async fn until(
        &self,
        component: &str,
        done: impl Fn(Option<&(String, Option<String>)>) -> bool,
    ) {
        let mut all = Vec::new();
        for _ in 0..60 {
            if done(self.at(component).await.as_ref()) {
                return;
            }
            all.extend(self.ticks(1).await);
            for change in self.for_models().await {
                self.keeper.host.approve(&change.change, "avery").unwrap();
            }
        }
        let at = self.at(component).await;
        panic!("{component} is at {at:?}: {all:#?}\n{}", self.held().await);
    }

    /// Ticks and approves until ops are asked something.
    async fn until_asked(&self) {
        let mut all = Vec::new();
        for _ in 0..60 {
            if self.main().await.decisions.values().any(|d| d.is_open()) {
                return;
            }
            all.extend(self.ticks(1).await);
            for change in self.for_models().await {
                self.keeper.host.approve(&change.change, "avery").unwrap();
            }
        }
        panic!("nobody is asked: {all:#?}");
    }

    /// Answers the one decision that is open, as ops do on main.
    async fn answer(&self, option: &str) {
        let record = self.main().await;
        let mut open = record.decisions.iter().filter(|(_, d)| d.is_open());
        let (id, decision) = open.next().expect("an open decision");
        assert!(open.next().is_none());
        let mut decision = decision.clone();
        decision.answer = Some(tenir_record::decision::Answer {
            option: Name::new(option).unwrap(),
            by: tenir_record::values::Login::parse("avery").unwrap(),
            at: now(),
        });
        let text = serde_json::to_string(&decision).unwrap();
        self.commit(
            &Files::from([(format!("decisions/{id}.yaml"), Some(text.into_bytes()))]),
            "An answer",
        );
    }

    /// Says on main that every step under way began on another day.
    async fn long_ago(&self) {
        let record = self.main().await;
        let mut files = Files::new();
        for ((_, id), entry) in &record.changelog {
            let mut entry = entry.clone();
            entry.opened_at = Timestamp::parse("2026-12-10T09:00:00Z").unwrap();
            for step in entry.steps.iter_mut().filter(|s| s.finished_at.is_none()) {
                step.started_at = Timestamp::parse("2026-12-10T09:00:00Z").unwrap();
            }
            let text = serde_json::to_string(&entry).unwrap();
            files.insert(format!("changelog/lab/{id}.yaml"), Some(text.into_bytes()));
        }
        self.commit(&files, "Long ago");
    }

    /// The record on main.
    async fn main(&self) -> Snapshot {
        let head = self.keeper.host.head().await.unwrap();
        let (record, errors) = Snapshot::from_git(&self.bare, &head.0).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        record
    }

    /// Commits `files` straight to main, as ops do by hand.
    fn commit(&self, files: &Files, message: &str) {
        let dir = TempDir::new().unwrap();
        let work = Workdir::clone(
            self.bare.to_str().unwrap(),
            &dir.path().join("work"),
            identity("avery"),
        )
        .unwrap();
        work.checkout("main").unwrap();
        work.commit(files, message).unwrap();
        work.push("main").unwrap();
    }

    async fn ticks(&self, n: usize) -> Vec<Status> {
        let mut all = Vec::new();
        for _ in 0..n {
            let status = self.keeper.tick().await;
            assert!(!matches!(status, Status::Invalid { .. }), "{status:?}");
            all.push(status);
        }
        all
    }

    /// The open pull requests for models.
    async fn for_models(&self) -> Vec<ChangeStatus> {
        self.keeper
            .host
            .all_open_changes()
            .await
            .unwrap()
            .into_iter()
            .filter(|c| c.paths.iter().any(|p| of_models(p)))
            .collect()
    }

    /// The one open pull request for models.
    async fn one(&self) -> ChangeStatus {
        let mut open = self.for_models().await;
        assert_eq!(open.len(), 1, "{open:#?}");
        open.remove(0)
    }

    /// What the pull request says.
    fn body(&self, change: &ChangeStatus) -> String {
        let file = format!("pulls/{}.json", change.change.number);
        let pull = std::fs::read(self.dir.path().join(file)).unwrap();
        let pull: serde_json::Value = serde_json::from_slice(&pull).unwrap();
        pull["body"].as_str().unwrap().to_owned()
    }

    /// The task and the agent that were not placed are placed on main, by a
    /// few ticks more.
    async fn a_task_and_an_agent_go_on(&self) {
        let mut all = Vec::new();
        for _ in 0..30 {
            all.extend(self.ticks(1).await);
            let record = self.main().await;
            let platform = &record.platforms[&lab()];
            let task = platform
                .workloads
                .iter()
                .any(|w| w.workload.to_string() == "growth/triage");
            let agent = platform
                .agents
                .iter()
                .any(|a| a.workload.to_string() == "growth/release-helper");
            if task && agent {
                return;
            }
        }
        panic!("the task and the agent are not both placed: {all:#?}");
    }

    /// What holds the record up, for a test that fails: each open pull
    /// request with its gate, and the checks that failed.
    async fn held(&self) -> String {
        let mut said = vec![self.blocked()];
        for change in self.for_models().await {
            said.push(format!("{}: {:?}", change.title, change.gate));
        }
        let record = self.main().await;
        for step in record.changelog.values().flat_map(|e| &e.steps) {
            let failed = step.checks.iter();
            let failed = failed.filter(|c| c.result == CheckResult::Failed);
            said.extend(failed.map(|c| format!("{}: {}", c.name, c.evidence)));
        }
        said.join("\n")
    }

    /// What the platform has on main of what models run on.
    async fn has(&self) -> Vec<String> {
        self.main().await.platforms[&lab()]
            .components
            .iter()
            .map(|c| c.name.to_string())
            .filter(|name| MODELS.contains(&name.as_str()))
            .collect()
    }

    /// What the status says that holds something up.
    fn blocked(&self) -> String {
        let mut said = self.said.lock().unwrap();
        // The keeper gives the views of a tick once.
        if let Some(views) = self.keeper.last_views() {
            *said = views.blocked.join("\n");
        }
        said.clone()
    }

    /// Ticks and approves until nothing for models is left to do, and gives
    /// the titles of the pull requests for models in the order they opened.
    async fn to_the_end(&self) -> Vec<String> {
        let mut titles: Vec<String> = Vec::new();
        let mut quiet = 0;
        for _ in 0..80 {
            let status = self.keeper.tick().await;
            let open = self.for_models().await;
            for change in &open {
                if titles.last() != Some(&change.title) {
                    titles.push(change.title.clone());
                }
                self.keeper.host.approve(&change.change, "avery").unwrap();
            }
            quiet = match status {
                Status::Opened { .. } | Status::Rebuilt { .. } | Status::Merged { .. } => 0,
                _ if open.is_empty() => quiet + 1,
                _ => 0,
            };
            if quiet == 3 {
                return titles;
            }
        }
        panic!("it never ends: {titles:#?}\n{}", self.held().await);
    }
}

/// Every step of the four, in the order they build on each other, and a task
/// and an agent placed while the first of them waits for ops.
#[tokio::test]
async fn the_four_are_installed_in_order_and_a_task_and_an_agent_do_not_wait_for_them() {
    let world = World::of(&accepted());
    world.a_task_and_an_agent_go_on().await;
    assert_eq!(
        world.one().await.title,
        "Install cert-manager v1.21.4: the cert-manager step"
    );
    assert_eq!(world.has().await, Vec::<String>::new());
    let titles = world.to_the_end().await;
    let mut packs: Vec<&str> = titles
        .iter()
        .filter_map(|t| t.strip_prefix("Install "))
        .filter_map(|t| t.split(' ').next())
        .collect();
    packs.dedup();
    assert_eq!(packs, MODELS, "{titles:#?}");
    assert_eq!(world.has().await, MODELS);
}

/// While a step is applied and its checks cannot be looked at, a task and an
/// agent are placed.
#[tokio::test]
async fn a_step_whose_checks_do_not_answer_holds_no_task_and_no_agent() {
    let unknown = || Passes {
        unknown: Some("cert-manager"),
        ..Passes::default()
    };
    let world = World::with(&accepted(), unknown());
    world.ticks(1).await;
    let first = world.one().await;
    world.keeper.host.approve(&first.change, "avery").unwrap();
    world.a_task_and_an_agent_go_on().await;
    assert_eq!(world.has().await, ["cert-manager"]);
    let world = World::with(&alone(&accepted()), unknown());
    world.ticks(1).await;
    let first = world.one().await;
    world.keeper.host.approve(&first.change, "avery").unwrap();
    let last = world.ticks(4).await.pop().unwrap();
    assert!(
        matches!(&last, Status::Checking { component, .. } if component == "cert-manager"),
        "{last:?}"
    );
}

/// Ops close the first pull request. The record takes the decline, nothing
/// else for models opens, and the rest goes on, Tenir's own move too.
#[tokio::test]
async fn a_no_from_ops_stops_models_alone() {
    let mut world = World::of(&accepted());
    world.ticks(1).await;
    let first = world.one().await;
    world.keeper.host.close(&first.change).unwrap();
    world.a_task_and_an_agent_go_on().await;
    let titles = world.to_the_end().await;
    assert!(
        titles.iter().all(|t| t.ends_with(": declined")),
        "{titles:#?}"
    );
    let record = world.main().await;
    assert!(
        record.changelog.iter().any(|((_, id), e)| id
            .as_str()
            .starts_with("install-cert-manager-")
            && e.outcome == Some(Outcome::Declined)),
        "{:#?}",
        record.changelog.keys()
    );
    assert_eq!(world.has().await, Vec::<String>::new());
    assert!(
        world
            .blocked()
            .contains("Ops declined the install of cert-manager v1.21.4"),
        "{}",
        world.blocked()
    );
    // A newer release of Tenir moves it as ever.
    world.keeper = world.keeper.with_releases(Arc::new(Out(vec![Release {
        version: "0.99.0".into(),
        image: format!("ghcr.io/tenir-dev/tenir@sha256:{}", "9".repeat(64)),
    }])));
    let moved = world.ticks(1).await;
    assert!(
        matches!(&moved[0], Status::Opened { title, .. } if title.contains("tenir v0.99.0")),
        "{moved:?}"
    );
}

/// Tenir moves itself while a pull request for models waits for ops.
#[tokio::test]
async fn tenir_s_own_move_does_not_wait_for_a_pull_request_for_models() {
    let mut world = World::of(&accepted());
    world.a_task_and_an_agent_go_on().await;
    let waits = world.one().await;
    world.keeper = world.keeper.with_releases(Arc::new(Out(vec![Release {
        version: "0.99.0".into(),
        image: format!("ghcr.io/tenir-dev/tenir@sha256:{}", "9".repeat(64)),
    }])));
    let moved = world.ticks(1).await;
    assert!(
        matches!(&moved[0], Status::Opened { title, .. } if title.contains("tenir v0.99.0")),
        "{moved:?}"
    );
    assert_eq!(world.one().await.change.number, waits.change.number);
}

/// The charter pins one of the four at another version.
#[tokio::test]
async fn a_pin_stops_models_alone() {
    let record = accepted();
    let charter = format!(
        "{}pins:\n  - {{ component: prometheus, version: v3.16.0, reason: a change freeze }}\n",
        String::from_utf8(record.files[CHARTER].clone()).unwrap()
    );
    let world = World::of(&with(
        &record,
        &Files::from([(CHARTER.to_owned(), Some(charter.into_bytes()))]),
    ));
    world.a_task_and_an_agent_go_on().await;
    world.ticks(3).await;
    assert!(world.for_models().await.is_empty());
    assert_eq!(world.has().await, Vec::<String>::new());
    assert!(
        world
            .blocked()
            .contains("The charter pins Tenir's Prometheus at v3.16.0 (a change freeze)"),
        "{}",
        world.blocked()
    );
}

/// The API server does not answer what the cluster has. Nothing is
/// installed, and ops hear why.
#[tokio::test]
async fn a_read_that_fails_stops_models_alone() {
    let world = World::of(&accepted());
    world.cluster.fails("the API server answered 503");
    world.a_task_and_an_agent_go_on().await;
    assert!(world.for_models().await.is_empty());
    assert!(
        world.blocked().contains("the API server answered 503"),
        "{}",
        world.blocked()
    );
    // It installs once the cluster can be read.
    world.cluster.has(|_| {});
    world.to_the_end().await;
    assert_eq!(world.has().await, MODELS);
}

/// With all of it in place, a read that fails for longer than a few ticks
/// reaches ops, and one or two do not.
#[tokio::test]
async fn a_read_that_goes_on_failing_reaches_ops() {
    let world = World::of(&in_place());
    world.ticks(1).await;
    world.cluster.fails("the API server answered 503");
    world.ticks(2).await;
    assert_eq!(world.blocked(), "");
    world.ticks(1).await;
    assert!(
        world.blocked().contains(
            "The keeper cannot read any more what the cluster has of what models run on (the API server answered 503)"
        ),
        "{}",
        world.blocked()
    );
    world.a_task_and_an_agent_go_on().await;
    world.cluster.has(|_| {});
    world.ticks(1).await;
    assert_eq!(world.blocked(), "");
}

/// The registry lacks cert-manager's images: its install waits, and names them.
#[tokio::test]
async fn an_image_that_only_models_need_stops_models_alone() {
    let mut world = World::of(&accepted());
    world.keeper = world.keeper.with_images(Arc::new(Lacks(&["cert-manager"])));
    world.a_task_and_an_agent_go_on().await;
    assert!(world.for_models().await.is_empty());
    let mut world = World::of(&alone(&accepted()));
    world.keeper = world.keeper.with_images(Arc::new(Lacks(&["cert-manager"])));
    let last = world.ticks(3).await.pop().unwrap();
    assert!(
        matches!(&last, Status::AwaitingImages { change, .. } if change.starts_with("cert-manager")),
        "{last:?}"
    );
    assert!(world.for_models().await.is_empty());
}

/// A change of the platform asks for the platform's images alone.
#[tokio::test]
async fn a_change_of_the_platform_does_not_wait_for_the_images_of_models() {
    let record = accepted();
    let mut platform = record.platforms[&lab()].clone();
    platform.components.retain(|c| c.name.as_str() != "ax");
    let files = tenir_keeper::execute::platform_files(
        &record,
        &lab(),
        &Index::builtin().unwrap(),
        &platform,
    )
    .unwrap();
    let mut world = World::of(&with(&record, &files));
    world.keeper =
        world
            .keeper
            .with_images(Arc::new(Lacks(&["cert-manager", "kserve", "llmisvc"])));
    let first = world.ticks(1).await.pop().unwrap();
    assert!(
        matches!(&first, Status::Opened { title, .. } if title.starts_with("Install ax ")),
        "{first:?}"
    );
}

/// The cluster runs a component that Tenir may not take over, and it stays.
#[tokio::test]
async fn one_that_someone_else_runs_stops_models_alone() {
    let foreign = |pack| Passes {
        foreign: Some(pack),
        ..Passes::default()
    };
    let world = World::with(&accepted(), foreign("cert-manager"));
    world.a_task_and_an_agent_go_on().await;
    assert!(world.for_models().await.is_empty());
    let world = World::with(&alone(&accepted()), foreign("model-door"));
    world.to_the_end().await;
    assert_eq!(world.has().await, ["cert-manager", "kserve"]);
    let last = world.ticks(1).await.pop().unwrap();
    assert!(
        matches!(&last, Status::Foreign { component, .. } if component == "model-door"),
        "{last:?}"
    );
}

/// A cert-manager that came while its install waited for ops: the install
/// does not merge, and the plan is made again without it.
#[tokio::test]
async fn an_install_of_what_came_meanwhile_does_not_merge() {
    let world = World::of(&accepted());
    world.a_task_and_an_agent_go_on().await;
    // Main moved past the pull request: it is built again first.
    world.ticks(2).await;
    let first = world.one().await;
    world.keeper.host.approve(&first.change, "avery").unwrap();
    world.cluster.has(|seen| {
        seen.cert_manager = There::Usable {
            version: "v1.12.0".into(),
            namespace: "certs".into(),
        };
    });
    world.ticks(2).await;
    let closed = world.keeper.host.change(&first.change).await.unwrap();
    assert_eq!(closed.state, State::Closed);
    let said = world.keeper.host.comments(&first.change).await.unwrap();
    assert!(
        said.iter().any(|c| c
            .body
            .contains("The cluster or the record changed since, and the plan does without it.")),
        "{said:#?}"
    );
    assert!(world.one().await.title.starts_with("Install kserve "));
    assert!(
        world
            .main()
            .await
            .changelog
            .values()
            .all(|e| e.outcome != Some(Outcome::Declined))
    );
    assert!(!world.has().await.contains(&"cert-manager".to_owned()));
}

/// The same of a KServe, whose install would also bring other settings where
/// a kind of the router came meanwhile.
#[tokio::test]
async fn an_install_of_kserve_is_made_again_where_a_kind_came_meanwhile() {
    let world = World::of(&accepted());
    let theirs = |seen: &mut Seen| {
        seen.cert_manager = There::Usable {
            version: "v1.12.0".into(),
            namespace: "certs".into(),
        };
    };
    world.cluster.has(theirs);
    world.a_task_and_an_agent_go_on().await;
    world.ticks(2).await;
    let first = world.one().await;
    assert!(first.title.starts_with("Install kserve "), "{first:?}");
    world.keeper.host.approve(&first.change, "avery").unwrap();
    world.cluster.has(|seen| {
        theirs(seen);
        seen.router_kinds = vec![POOLS.into()];
    });
    world.ticks(2).await;
    assert_eq!(world.has().await, Vec::<String>::new());
    let again = world.one().await;
    world.keeper.host.approve(&again.change, "avery").unwrap();
    world.ticks(1).await;
    let record = world.main().await;
    let kserve = record.platforms[&lab()].component("kserve").unwrap();
    assert_eq!(
        kserve.parameters,
        BTreeMap::from([("crdsInCluster".to_owned(), Parameter::Text(POOLS.into()))])
    );
}

/// While the cluster cannot be read again, an approved install waits, and a
/// task and an agent do not. It merges once the read works.
#[tokio::test]
async fn an_approved_install_waits_for_the_look_before_its_merge() {
    let world = World::of(&accepted());
    world.ticks(1).await;
    let first = world.one().await;
    world.keeper.host.approve(&first.change, "avery").unwrap();
    world.cluster.fails("the API server answered 503");
    world.a_task_and_an_agent_go_on().await;
    assert_eq!(world.has().await, Vec::<String>::new());

    let world = World::of(&alone(&accepted()));
    world.ticks(1).await;
    world.cluster.fails("the API server answered 503");
    let first = world.one().await;
    world.keeper.host.approve(&first.change, "avery").unwrap();
    let last = world.ticks(3).await.pop().unwrap();
    assert!(
        matches!(&last, Status::Checking { why, .. } if why.contains("does not merge before the keeper has looked once more")),
        "{last:?}"
    );
    assert_eq!(world.one().await.change.number, first.change.number);
    world.cluster.has(|_| {});
    let merged = world.ticks(1).await.pop().unwrap();
    assert!(
        matches!(merged, Status::Merged { change, .. } if change == first.change.number),
        "{merged:?}"
    );
}

/// The last model left the record. What it ran on leaves in the order that
/// lets KServe delete it, waits while someone's model is there, and does
/// not merge where one came meanwhile.
#[tokio::test]
async fn a_removal_waits_for_the_last_model_and_for_one_that_came_meanwhile() {
    let world = World::of(&without_its_model(&in_place()));
    let serving = |seen: &mut Seen| seen.served = Served::Read(vec!["research/theirs".into()]);
    world.cluster.has(serving);
    world.a_task_and_an_agent_go_on().await;
    let titles = world.to_the_end().await;
    let mut gone: Vec<&str> = titles
        .iter()
        .filter_map(|t| t.strip_prefix("Remove "))
        .filter_map(|t| t.split(' ').next())
        .collect();
    gone.dedup();
    assert_eq!(gone, ["prometheus", "model-door"], "{titles:#?}");
    assert_eq!(world.has().await, ["cert-manager", "kserve"]);
    assert!(
        world
            .blocked()
            .contains("The removal of KServe waits until research/theirs"),
        "{}",
        world.blocked()
    );
    // It is gone, so KServe's removal opens. Ops approve it, and a model
    // comes.
    world.cluster.has(|_| {});
    world.ticks(1).await;
    let removal = world.one().await;
    assert!(removal.title.starts_with("Remove kserve "), "{removal:?}");
    world.keeper.host.approve(&removal.change, "avery").unwrap();
    world.cluster.has(serving);
    world.ticks(2).await;
    let closed = world.keeper.host.change(&removal.change).await.unwrap();
    assert_eq!(closed.state, State::Closed);
    assert_eq!(world.has().await, ["cert-manager", "kserve"]);
    // And once that is gone, both leave, KServe first.
    world.cluster.has(|_| {});
    let titles = world.to_the_end().await;
    assert!(titles[0].starts_with("Remove kserve "), "{titles:#?}");
    assert!(
        titles.iter().any(|t| t.starts_with("Remove cert-manager ")),
        "{titles:#?}"
    );
    assert_eq!(world.has().await, Vec::<String>::new());
}

/// The note of the last model holds nothing of the platform, and goes with
/// the door that tells of it.
#[tokio::test]
async fn the_notes_of_retired_models_go_with_the_door() {
    let record = without_its_model(&in_place());
    let mut platform = record.platforms[&lab()].clone();
    platform.retired_models = serde_saphyr::from_str(
        "- { team: growth, name: drafts, callers: [\"pod:helpdesk/web\"], retired: 2026-12-20 }",
    )
    .unwrap();
    let files = tenir_keeper::execute::platform_files(
        &record,
        &lab(),
        &Index::builtin().unwrap(),
        &platform,
    )
    .unwrap();
    let world = World::of(&with(&record, &files));
    let titles = world.to_the_end().await;
    assert!(
        titles.iter().any(|t| t.starts_with("Remove model-door ")),
        "{titles:#?}"
    );
    assert_eq!(world.has().await, Vec::<String>::new());
    let platform = world.main().await.platforms[&lab()].clone();
    assert!(platform.retired_models.is_empty(), "{platform:#?}");
}

/// The removal of cert-manager says in its pull request what it ends for
/// others.
#[tokio::test]
async fn the_removal_of_cert_manager_says_that_nothing_renews_certificates_any_more() {
    let world = World::of(&without_its_model(&in_place()));
    for _ in 0..40 {
        world.ticks(1).await;
        for change in world.for_models().await {
            if change.title.starts_with("Remove cert-manager ") {
                let body = world.body(&change);
                assert!(
                    body.contains("Nothing renews a certificate on this cluster once cert-manager is gone, whoever asked for it"),
                    "{body}"
                );
                return;
            }
            world.keeper.host.approve(&change.change, "avery").unwrap();
        }
    }
    panic!("no removal of cert-manager opened");
}

/// A pull request for models that main moved past is built again before it
/// merges, though it was approved: what it was judged against may be gone.
#[tokio::test]
async fn an_approved_change_that_main_moved_past_is_built_again_first() {
    let world = World::of(&accepted());
    world.a_task_and_an_agent_go_on().await;
    world.ticks(2).await;
    let first = world.one().await;
    world.keeper.host.approve(&first.change, "avery").unwrap();
    world.commit(
        &Files::from([("docs/notes.md".to_owned(), Some(b"A note.\n".to_vec()))]),
        "A note",
    );
    let status = world.ticks(1).await.pop().unwrap();
    assert!(
        matches!(&status, Status::Rebuilt { change, .. } if *change == first.change.number),
        "{status:?}"
    );
    assert_eq!(world.has().await, Vec::<String>::new());
}

/// The cluster's own Argo CD lacks the application for models: none is
/// placed, ops hear how to add it, and the rest goes on.
#[tokio::test]
async fn an_argo_cd_without_the_models_application_stops_models_alone() {
    let world = World::of(&accepted());
    world
        .cluster
        .has(|seen| seen.no_application = vec!["tenir-models".into()]);
    world.a_task_and_an_agent_go_on().await;
    assert!(world.for_models().await.is_empty());
    assert!(
        world
            .blocked()
            .contains("Argo CD has no application tenir-models, so no model can be placed."),
        "{}",
        world.blocked()
    );
}

/// The application goes while an install waits for ops: the pull request is
/// closed, and says what to run and to apply.
#[tokio::test]
async fn a_pull_request_that_closes_says_what_to_run_and_to_apply() {
    let world = World::of(&alone(&accepted()));
    world.ticks(1).await;
    let first = world.one().await;
    world
        .cluster
        .has(|seen| seen.no_application = vec!["tenir-serving".into()]);
    world.ticks(2).await;
    let closed = world.keeper.host.change(&first.change).await.unwrap();
    assert_eq!(closed.state, State::Closed);
    let said = world.keeper.host.comments(&first.change).await.unwrap();
    assert!(
        said.iter().any(|c| c.body.contains("Argo CD has no application tenir-serving")
            && c.body.contains("Run `tenir install")
            && c.body.contains("apply the project, the application and the Role tenir-keeper-pin that it prints")),
        "{said:#?}"
    );
}

/// The first build of an empty cluster has none of the four, so that a no
/// from ops to one of them, or a failure of one, undoes nothing else of it.
/// They come after it.
#[tokio::test]
async fn the_first_build_holds_nothing_that_only_models_need() {
    let record = accepted();
    let mut platform = record.platforms[&lab()].clone();
    platform.components.retain(|c| c.pack.as_str() == "tenir");
    platform.agents.clear();
    let files = tenir_keeper::execute::platform_files(
        &record,
        &lab(),
        &Index::builtin().unwrap(),
        &platform,
    )
    .unwrap();
    let record = with(&record, &files);
    assert!(tenir_charter::build::empty(record.platforms.get(&lab())));
    let world = World::of(&record);
    let first = world.ticks(1).await.pop().unwrap();
    assert!(
        matches!(&first, Status::Opened { title, .. } if title.starts_with("Build ")),
        "{first:?}"
    );
    assert!(world.for_models().await.is_empty());
    world.ticks(1).await;
    let build = world.main().await.platforms[&lab()].clone();
    assert!(build.build.is_some());
    assert!(build.component("agent-substrate").is_some(), "{build:#?}");
    assert_eq!(world.has().await, Vec::<String>::new());
    world.a_task_and_an_agent_go_on().await;
    assert!(world.one().await.title.starts_with("Install cert-manager "));
}

/// The next version of AX, which no release has.
const NEXT_AX: &str = "abcdef012345";

/// Weeks after models came, something that they run on is not healthy, or its
/// sync fails: AX is upgraded, and a task and an agent are placed and proven,
/// as they are where all is well.
#[tokio::test]
async fn what_models_run_on_in_a_bad_state_holds_nothing_else_of_the_platform() {
    for sick in [None, Some(Sick::Unhealthy), Some(Sick::NotSynced)] {
        let packs = moved(&[("ax", NEXT_AX)]);
        let mut world = World::judged(&in_place(), Passes::default(), packs, approved());
        world.keeper = upgrades(world.keeper);
        if let Some(sick) = sick {
            world.argo.is("tenir-serving", sick);
            world.argo.is("tenir-models", sick);
        }
        let there = (NEXT_AX.to_owned(), None);
        world.until("ax", |at| at == Some(&there)).await;
        world.a_task_and_an_agent_go_on().await;
    }
    // The platform's own application holds the same upgrade.
    let packs = moved(&[("ax", NEXT_AX)]);
    let mut world = World::judged(&in_place(), Passes::default(), packs, approved());
    world.keeper = upgrades(world.keeper);
    world.argo.is("tenir-system", Sick::Unhealthy);
    world.ticks(20).await;
    let (version, step) = world.at("ax").await.unwrap();
    assert_ne!(version, NEXT_AX);
    assert!(step.is_some());
}

/// The step of an install whose sync fails is undone and asked about, while a
/// task and an agent are placed; `retry` installs it.
#[tokio::test]
async fn a_failed_install_for_models_is_undone_and_asked_about_beside_the_rest() {
    let mut world = World::of(&accepted());
    world.keeper.apply_within = Duration::ZERO;
    world.argo.is("tenir-serving", Sick::NotSynced);
    world.until_asked().await;
    world.a_task_and_an_agent_go_on().await;
    world.argo.heals();
    world.answer("retry").await;
    world.to_the_end().await;
    assert_eq!(world.has().await, MODELS);
}

/// What was under way when Tenir's next release started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Moment {
    /// The step's commit is on main, and not applied yet.
    Applying,
    /// It failed, and the decision is open.
    Asked,
    /// Ops answered it, and the keeper has not read the answer.
    Answered,
}

/// A keeper of a release that pins another cert-manager starts while one is
/// installed, or upgraded, whose version it does not have.
async fn overtaken(installs: bool, moment: Moment, real: bool) {
    let case = format!("installs {installs}, {moment:?}, real gate {real}");
    let (now, next) = (
        if installs {
            Index::builtin().unwrap()
        } else {
            moved(&[("cert-manager", "v98.0.0")])
        },
        moved(&[("cert-manager", "v99.0.0")]),
    );
    let gate = |packs: &Index| {
        if real {
            verified(packs.clone())
        } else {
            approved()
        }
    };
    let record = if real { alone(&accepted()) } else { accepted() };
    let record = if installs {
        record
    } else {
        with_models(&record)
    };
    let mut world = World::judged(&record, Passes::default(), now.clone(), gate(&now));
    world.argo.is("tenir-serving", Sick::NotSynced);
    if moment == Moment::Applying {
        let moves = |at: Option<&(String, Option<String>)>| at.is_some_and(|(_, s)| s.is_some());
        world.until("cert-manager", moves).await;
    } else {
        world.keeper.apply_within = Duration::ZERO;
        world.until_asked().await;
        if moment == Moment::Answered {
            world.answer("retry").await;
        }
    }
    world.starts_again(Passes::default(), next.clone(), gate(&next));
    if !real {
        world.a_task_and_an_agent_go_on().await;
    }
    if installs && moment != Moment::Applying {
        // The install went back when it failed, so nothing is under way, and
        // ops' answer is all that the next one waits for.
        assert_eq!(world.has().await, Vec::<String>::new(), "{case}");
        if moment == Moment::Asked {
            assert!(world.for_models().await.is_empty(), "{case}");
            world.answer("retry").await;
        }
    } else {
        world.ticks(3).await;
        let ends = world.one().await;
        let was = if installs { "v1.21.4" } else { "v98.0.0" };
        let why = format!("brings cert-manager v99.0.0, and not {was}");
        let body = world.body(&ends);
        assert!(body.contains(&why), "{case}: {}: {body}", ends.title);
    }
    world.argo.heals();
    world.to_the_end().await;
    let mut has = world.has().await;
    has.sort();
    assert_eq!(has, MODELS, "{case}");
    let at = world.at("cert-manager").await;
    assert_eq!(at, Some(("v99.0.0".to_owned(), None)), "{case}");
    let record = world.main().await;
    assert!(record.decisions.values().all(|d| !d.is_open()), "{case}");
    let ended = record.changelog.values().filter(|e| e.outcome.is_none());
    assert_eq!(ended.count(), 0, "{case}");
}

/// The keeper of such a release places a task and an agent, ends the install
/// that it cannot go on with, and installs its own version after it.
#[tokio::test]
async fn an_install_that_the_next_release_does_not_have_ends_and_its_own_follows() {
    for moment in [Moment::Applying, Moment::Asked, Moment::Answered] {
        overtaken(true, moment, false).await;
    }
}

/// The same of an upgrade, which goes on to that release's version.
#[tokio::test]
async fn an_upgrade_that_the_next_release_does_not_have_goes_on_to_its_own() {
    for moment in [Moment::Applying, Moment::Asked, Moment::Answered] {
        overtaken(false, moment, false).await;
    }
}

/// And the gate, as `tenir verify` runs it, passes each pull request of both,
/// once ops approved those that ask for it.
#[tokio::test]
async fn the_gate_passes_what_ends_a_change_that_the_next_release_does_not_have() {
    for moment in [Moment::Applying, Moment::Asked, Moment::Answered] {
        overtaken(true, moment, true).await;
        overtaken(false, moment, true).await;
    }
}

/// The gate passes the installs of all four and their removals.
#[tokio::test]
async fn the_gate_passes_what_brings_and_removes_the_four() {
    let packs = || Index::builtin().unwrap();
    let record = alone(&accepted());
    let world = World::judged(&record, Passes::default(), packs(), verified(packs()));
    world.to_the_end().await;
    assert_eq!(world.has().await, MODELS);
    let record = without_its_model(&with_models(&record));
    let world = World::judged(&record, Passes::default(), packs(), verified(packs()));
    world.to_the_end().await;
    assert_eq!(world.has().await, Vec::<String>::new());
}

/// The last model leaves while the first of the four is installed, and one
/// comes back while the last of them leaves: the same component's next change
/// begins once its first one has ended, and the gate passes both.
#[tokio::test]
async fn a_component_s_next_change_begins_after_the_end_of_its_first() {
    let packs = || Index::builtin().unwrap();
    let record = alone(&accepted());
    let model = record.files[MODEL].clone();
    let world = World::judged(&record, Passes::default(), packs(), verified(packs()));
    let moves = |at: Option<&(String, Option<String>)>| at.is_some_and(|(_, s)| s.is_some());
    world.until("cert-manager", moves).await;
    world.commit(&Files::from([(MODEL.to_owned(), None)]), "No model");
    world.until("cert-manager", |at| at.is_none()).await;
    world.to_the_end().await;
    assert_eq!(world.has().await, Vec::<String>::new());

    let record = without_its_model(&with_models(&record));
    let world = World::judged(&record, Passes::default(), packs(), verified(packs()));
    world.until("cert-manager", moves).await;
    let back = Files::from([(MODEL.to_owned(), Some(model))]);
    world.commit(&back, "A model");
    world.to_the_end().await;
    let mut has = world.has().await;
    has.sort();
    assert_eq!(has, MODELS);
}

/// A removal that Argo CD cannot end holds nothing else: AX is upgraded, and
/// a task and an agent are placed, also by a release that pins another version
/// of what leaves. After `wait` nobody is asked again, and it ends once all
/// is gone.
#[tokio::test]
async fn a_removal_that_does_not_end_holds_nothing_else_of_the_platform() {
    let mut world = World::of(&without_its_model(&with_models(&accepted())));
    world.keeper.apply_within = Duration::ZERO;
    world.argo.is("tenir-serving", Sick::NotSynced);
    world.until_asked().await;
    world.a_task_and_an_agent_go_on().await;

    let packs = moved(&[("ax", NEXT_AX), ("prometheus", "v99.0.0")]);
    world.starts_again(Passes::default(), packs, approved());
    world.keeper.apply_within = Duration::ZERO;
    world.keeper = upgrades(world.keeper);
    let there = (NEXT_AX.to_owned(), None);
    world.until("ax", |at| at == Some(&there)).await;
    world.answer("wait").await;
    world.ticks(5).await;
    let record = world.main().await;
    assert!(record.decisions.values().all(|d| !d.is_open()));
    let (_, step) = world.at("prometheus").await.unwrap();
    assert!(step.is_some());
    world.argo.heals();
    world.to_the_end().await;
    assert_eq!(world.has().await, Vec::<String>::new());
}

/// A removal that ops let go on keeps no later install of the same version
/// out, and a second one that does not end asks ops again.
#[tokio::test]
async fn what_ops_let_go_comes_back_with_the_next_model() {
    let accepted = alone(&accepted());
    let mut world = World::of(&without_its_model(&with_models(&accepted)));
    world.keeper.apply_within = Duration::ZERO;
    for _ in 0..2 {
        world.argo.is("tenir-serving", Sick::NotSynced);
        world.until_asked().await;
        world.answer("wait").await;
        world.argo.heals();
        world.to_the_end().await;
        assert_eq!(world.has().await, Vec::<String>::new());

        let model = Some(accepted.files[MODEL].clone());
        world.commit(&Files::from([(MODEL.to_owned(), model)]), "A model");
        world.to_the_end().await;
        assert_eq!(world.has().await, MODELS);
        world.commit(&Files::from([(MODEL.to_owned(), None)]), "No model");
    }
}

/// The door's routes are applied by the models' application, so its removal
/// ends once that one has deleted them.
#[tokio::test]
async fn the_door_s_removal_waits_for_its_routes() {
    let world = World::of(&without_its_model(&in_place()));
    let leaves = |at: Option<&(String, Option<String>)>| at.is_some_and(|(_, s)| s.is_some());
    world.argo.is("tenir-models", Sick::NotSynced);
    world.until("model-door", leaves).await;
    world.ticks(5).await;
    assert_eq!(world.has().await, ["cert-manager", "kserve", "model-door"]);
    // A model of someone else's that is not healthy is none of its routes.
    world.argo.heals();
    world.argo.is("tenir-models", Sick::Unhealthy);
    world.to_the_end().await;
    assert_eq!(world.has().await, Vec::<String>::new());
}

/// A cert-manager comes in the moment between the tick's look and the merge
/// of its approved install: the look just before the merge sees it.
#[tokio::test]
async fn what_came_in_the_tick_of_the_merge_stops_the_merge() {
    let world = World::of(&alone(&accepted()));
    world.ticks(1).await;
    let first = world.one().await;
    world.keeper.host.approve(&first.change, "avery").unwrap();
    world.cluster.has_after_a_read(|seen| {
        seen.cert_manager = There::Usable {
            version: "v1.12.0".into(),
            namespace: "certs".into(),
        };
    });
    world.ticks(1).await;
    let closed = world.keeper.host.change(&first.change).await.unwrap();
    assert_eq!(closed.state, State::Closed);
    assert_eq!(world.has().await, Vec::<String>::new());
}

/// The pull request that records a no from ops stays open until its gate
/// passes, whatever the cluster has meanwhile.
#[tokio::test]
async fn the_record_of_a_no_is_not_closed_when_the_cluster_changes() {
    let world = World::of(&alone(&accepted()));
    world.ticks(1).await;
    let first = world.one().await;
    world.keeper.host.close(&first.change).unwrap();
    world.ticks(1).await;
    let declined = world.one().await;
    assert!(declined.title.ends_with(": declined"), "{declined:?}");
    world.cluster.has(|seen| {
        seen.cert_manager = There::Usable {
            version: "v1.12.0".into(),
            namespace: "certs".into(),
        };
    });
    world.ticks(3).await;
    let open = world.keeper.host.change(&declined.change).await.unwrap();
    assert_eq!(open.state, State::Open);
}

/// A keeper that starts, or that comes back to a step for models after a long
/// change of the platform, gives it its whole time again.
#[tokio::test]
async fn a_step_for_models_that_nobody_looked_at_has_its_time_again() {
    let mut world = World::of(&alone(&accepted()));
    world.argo.is("tenir-serving", Sick::NotSynced);
    let moves = |at: Option<&(String, Option<String>)>| at.is_some_and(|(_, s)| s.is_some());
    world.until("cert-manager", moves).await;
    world.long_ago().await;
    world.starts_again(Passes::default(), Index::builtin().unwrap(), approved());
    let last = world.ticks(3).await.pop().unwrap();
    assert!(matches!(last, Status::Applying { .. }), "{last:?}");
    assert!(world.for_models().await.is_empty());
}

/// The keeper lacks the right to pin one of the two applications: models
/// alone wait for it, and ops hear which Role to apply.
#[tokio::test]
async fn an_application_that_the_keeper_may_not_pin_stops_models_alone() {
    for app in ["tenir-serving", "tenir-models"] {
        let mut world = World::of(&accepted());
        world.keeper.judge = Some(tenir_keeper::accepted::Judge::offline());
        *world.argo.may_not_pin.lock().unwrap() = Some(app);
        world.a_task_and_an_agent_go_on().await;
        assert!(world.for_models().await.is_empty());
        let blocked = world.blocked();
        assert!(
            blocked.contains(&format!("Tenir may not pin Argo CD's application {app}"))
                && blocked.contains("the Role tenir-keeper-pin"),
            "{blocked}"
        );
        *world.argo.may_not_pin.lock().unwrap() = None;
        world.to_the_end().await;
        assert_eq!(world.has().await, MODELS);
    }
}
