// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An accepted model on its way: what the keeper opens, starts and says at
//! each step, on the smallest record that holds one. The keeper stops and
//! starts again at every step, and does nothing twice. The cluster is a list
//! of Jobs and pods that the test writes; nothing here runs on one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;
use serde_json::{Value, json};
use tempfile::TempDir;
use tenir_cluster::for_models::{Seen, Served, There};
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine, Target};
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::{Identity, Workdir};
use tenir_githost::{ChangeStatus, Files, Gate, GitHost};
use tenir_keeper::adopt::Found as OnTheCluster;
use tenir_keeper::declare::Declaration;
use tenir_keeper::execute::{Checker, platform_files};
use tenir_keeper::for_models::ReadForModels;
use tenir_keeper::model::fetch::{Failed, Kind, Progress};
use tenir_keeper::model::on_cluster::{Answer, Fetches, OnCluster, Server};
use tenir_keeper::model::reads::{CannotRead, Found, Reading, Reads, Wanted};
use tenir_keeper::model::{CacheType, Checkpoint, Kept, KvCache, Refusal};
use tenir_keeper::plan::{ForModels, Inputs, plan};
use tenir_keeper::trial::{Progress as TrialProgress, Trials, Wrap};
use tenir_keeper::{GitDir, Keeper, Status, now};
use tenir_packs::gate::Said;
use tenir_packs::model::Step;
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, CheckResult};
use tenir_record::model::{ModelPhase, PlacedModel};
use tenir_record::platform::Component;
use tenir_record::values::WorkloadRef;
use tenir_record::{Name, Snapshot};

const MODEL: &str = "workloads/growth/answers/workload.yaml";
const SECOND: &str = "workloads/growth/drafts/workload.yaml";
const CHARTER: &str = "charter/lab.yaml";
const SHOP: &str = "hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5";
/// The folder that the files of that commit go into.
const FETCH: &str = "answers-fetch-9c925d64d727";

fn lab() -> Name {
    Name::new("lab").unwrap()
}

/// Argo CD, which applies every commit at once.
#[derive(Clone)]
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

    async fn target(&self, _: &AppRef) -> Result<Target, tenir_cluster::Error> {
        Ok(Target {
            revision: "main".into(),
            keeps_a_pin: true,
            synced: None,
        })
    }

    async fn pin(&self, _: &AppRef, _: &str) -> Result<(), tenir_cluster::Error> {
        Ok(())
    }
}

/// Every step's check passes.
struct Passes;

impl Checker for Passes {
    async fn check(&self, _: &Name, _: &Component, _: &Pack, step: &Step) -> Vec<CheckRecord> {
        vec![CheckRecord {
            name: step.id.to_string(),
            result: CheckResult::Passed,
            at: now(),
            evidence: "ready".into(),
        }]
    }

    async fn survey(&self, _: &Name, _: &Component, _: &Pack) -> OnTheCluster {
        OnTheCluster::Nothing
    }
}

/// What the cluster has of what models run on: nothing that is not Tenir's.
struct ForThem;

fn seen() -> Seen {
    Seen {
        cert_manager: There::Nothing,
        kserve: There::Nothing,
        router_kinds: Vec::new(),
        default_storage_class: Some("standard".into()),
        no_application: Vec::new(),
        unpinned: Vec::new(),
        namespaces: Vec::new(),
        served: Served::Read(Vec::new()),
    }
}

impl ReadForModels for ForThem {
    fn read(&self) -> Pin<Box<dyn Future<Output = Result<Seen, String>> + Send + '_>> {
        Box::pin(async { Ok(seen()) })
    }
}

/// Hugging Face: every model there is the same small one.
struct Hub {
    answer: Mutex<Result<(), CannotRead>>,
    signed_in: Mutex<bool>,
}

impl Default for Hub {
    fn default() -> Self {
        Self {
            answer: Mutex::new(Ok(())),
            signed_in: Mutex::new(false),
        }
    }
}

impl Reads for Hub {
    fn read<'a>(&'a self, wanted: &'a Wanted) -> Reading<'a> {
        let answer = self.answer.lock().unwrap().clone();
        let signed_in = *self.signed_in.lock().unwrap();
        let kept = vec![Kept {
            layers: 36,
            heads: 8,
            head_bytes: 512,
            last: None,
        }];
        Box::pin(async move {
            answer.map(|()| Found {
                checkpoint: Checkpoint {
                    model: wanted.model.clone(),
                    commit: wanted.revision.clone(),
                    files: Vec::new(),
                    weight_files: Vec::new(),
                    only_safetensors: true,
                    weights_bytes: 16_381_516_776,
                    least_weights_bytes: 16_381_516_776,
                    stored_bytes: 16_381_516_776,
                    architecture: "Qwen3ForCausalLM".into(),
                    layer_types: Vec::new(),
                    heads: 32,
                    kv_heads: 8,
                    head_dim: 128,
                    longest_context: 40_960,
                    mtp_layers: 0,
                    quantization: None,
                    kv: KvCache {
                        of_layers: 36,
                        of_type: Some(CacheType::Bits16),
                        most: kept.clone(),
                        least: kept,
                        state: false,
                        unsure: None,
                    },
                },
                signed_in,
            })
        })
    }
}

/// The namespaces of the teams' models, as far as fetches and servers go.
#[derive(Default)]
struct InTheTeams {
    jobs: BTreeMap<String, Job>,
    pods: BTreeMap<String, Pod>,
    logs: BTreeMap<String, String>,
    /// The nodes that do not answer.
    silent: Vec<String>,
    ready: Vec<String>,
    refuses: Option<String>,
    unread: bool,
    /// Every Job that was created, in order.
    started: Vec<String>,
    deleted: Vec<String>,
}

#[derive(Clone, Default)]
struct OnLab(Arc<Mutex<InTheTeams>>);

impl OnLab {
    fn has(&self) -> MutexGuard<'_, InTheTeams> {
        self.0.lock().unwrap()
    }

    /// The Job has a pod that runs on `node`, and whose log says `log`.
    fn runs(&self, job: &str, node: &str, log: &str) {
        self.pod(job, node, json!({ "phase": "Running" }), log);
    }

    fn pod(&self, job: &str, node: &str, status: Value, log: &str) {
        let mut there = self.has();
        let labels = &there.jobs[job].metadata.labels;
        let mut labels = labels.clone().unwrap_or_default();
        labels.insert("job-name".into(), job.into());
        let name = format!("{job}-0");
        let pod = json!({
            "metadata": { "name": name, "labels": labels },
            "spec": { "nodeName": node, "containers": [] },
            "status": status,
        });
        there
            .pods
            .insert(name.clone(), serde_json::from_value(pod).unwrap());
        there.logs.insert(name, log.to_owned());
    }

    fn job(&self, job: &str, status: Value) {
        let mut there = self.has();
        let job = there.jobs.get_mut(job).expect("the Job");
        job.status = Some(serde_json::from_value(status).unwrap());
    }

    /// Every file is there: the pod has ended, and so has its Job.
    fn done(&self, job: &str) {
        self.pod(job, "node-a", json!({ "phase": "Succeeded" }), "");
        self.job(job, json!({ "succeeded": 1 }));
    }

    /// The fetch failed `ago` seconds ago with `why`, and its pod has ended.
    fn failed(&self, job: &str, kind: Kind, why: &str, ago: i64) {
        let line = Failed {
            kind,
            why: why.into(),
        }
        .line();
        self.pod(job, "node-a", json!({ "phase": "Failed" }), &line);
        self.over(job, "PodFailurePolicy", ago);
    }

    fn over(&self, job: &str, reason: &str, ago: i64) {
        let at = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(ago);
        let at = at.round(jiff::Unit::Second).unwrap().to_string();
        self.job(
            job,
            json!({ "conditions": [
                { "type": "FailureTarget", "status": "True", "reason": reason, "lastTransitionTime": at },
            ] }),
        );
    }

    fn jobs(&self) -> Vec<String> {
        self.has().jobs.keys().cloned().collect()
    }

    fn started(&self) -> Vec<String> {
        self.has().started.clone()
    }
}

impl OnCluster for OnLab {
    fn fetches<'a>(&'a self, _: &'a Name) -> Answer<'a, Fetches> {
        let there = self.has();
        let found = if there.unread {
            Err("503".to_owned())
        } else {
            Ok(Fetches {
                jobs: there.jobs.values().cloned().collect(),
                there: tenir_keeper::checks::waits::Seen {
                    pods: there.pods.values().cloned().collect(),
                    ..Default::default()
                },
            })
        };
        Box::pin(async move { found })
    }

    fn log<'a>(&'a self, _: &'a Name, pod: &'a str) -> Answer<'a, String> {
        let log = self.has().logs.get(pod).cloned();
        Box::pin(async move { log.ok_or_else(|| "no such pod".to_owned()) })
    }

    fn start<'a>(&'a self, _: &'a Name, job: &'a Job) -> Answer<'a, ()> {
        let mut there = self.has();
        let started = match there.refuses.clone() {
            Some(why) => Err(why),
            None => {
                let name = job.metadata.name.clone().unwrap();
                assert!(!there.jobs.contains_key(&name), "{name} is there already");
                there.started.push(name.clone());
                there.jobs.insert(name, job.clone());
                Ok(())
            }
        };
        Box::pin(async move { started })
    }

    /// As Kubernetes deletes a Job with its pods, but for a pod on a node that
    /// does not answer, which stays.
    fn delete<'a>(&'a self, _: &'a Name, job: &'a str) -> Answer<'a, ()> {
        let mut there = self.has();
        there.jobs.remove(job);
        there.deleted.push(job.to_owned());
        let silent = there.silent.clone();
        there.pods.retain(|_, pod| {
            let of = pod.metadata.labels.as_ref().and_then(|l| l.get("job-name"));
            let node = pod.spec.as_ref().and_then(|s| s.node_name.clone());
            of.map(String::as_str) != Some(job) || node.is_some_and(|n| silent.contains(&n))
        });
        Box::pin(async { Ok(()) })
    }

    fn node_answers<'a>(&'a self, node: &'a str) -> Answer<'a, Option<bool>> {
        let answers = !self.has().silent.iter().any(|n| n == node);
        Box::pin(async move { Ok(Some(answers)) })
    }

    fn server<'a>(&'a self, _: &'a Name, name: &'a str) -> Answer<'a, Server> {
        let ready = self
            .has()
            .ready
            .iter()
            .any(|r| name.starts_with(r.as_str()));
        Box::pin(async move {
            Ok(if ready {
                Server::Ready
            } else {
                Server::Starting(None)
            })
        })
    }
}

/// Wraps a task's image at once.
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
                wrapped: format!("ghcr.io/acme/agents/eval:wrap-2-2@sha256:{}", "e".repeat(64)),
                digest: format!("sha256:{}", "e".repeat(64)),
                copied: 0,
                inspection: serde_json::from_value(json!({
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
    ) -> Pin<Box<dyn Future<Output = TrialProgress> + Send + 'a>> {
        Box::pin(async { TrialProgress::Running })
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
        gitops_present: false,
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

fn text(path: &str, text: impl Into<String>) -> Files {
    Files::from([(path.to_owned(), Some(text.into().into_bytes()))])
}

/// The file of a model named `name`, which holds one H100 at most.
fn model(name: &str) -> String {
    format!(
        "kind: Workload\nversion: v1alpha1\ntype: model\nteam: growth\nmodel:\n  source: {SHOP}\n  name: {name}\nserve:\n  callers: [\"pod:helpdesk/web\"]\ntraffic:\n  chat:\n    shape: {{ prompt: 2000, output: 300 }}\n    slo: {{ ttft: 1s, tpot: 50ms, goodput: 99% }}\nallocation: {{ gpus: {{ nvidia-h100-80gb: 1 }} }}\n"
    )
}

/// The record of a cluster that keeps the files of models in volumes, with
/// one model accepted and nothing else but a task where `task` says so. Its
/// charter goes through `edit`.
fn record(task: bool, edit: impl Fn(String) -> String) -> Snapshot {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees");
    let (tree, errors) = Snapshot::from_dir(&root.join("models-with-volumes")).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let mut files = text(MODEL, model("answers"));
    for path in tree.files.keys() {
        if path.contains("/scenarios/") || (!task && path.contains("/answers-eval/")) {
            files.insert(path.clone(), None);
        }
    }
    let charter = String::from_utf8(tree.files[CHARTER].clone()).unwrap();
    files.extend(text(CHARTER, edit(charter)));
    with(&tree, &files)
}

/// `record` with everything on the platform that its workloads run on.
fn ready(record: &Snapshot) -> Snapshot {
    on(record, Some(ForModels::Read(Box::new(seen()))))
}

/// `record` with the platform that the planner gives it for `for_models`.
fn on(record: &Snapshot, for_models: Option<ForModels>) -> Snapshot {
    let packs = Index::builtin().unwrap();
    let inputs = Inputs {
        for_models,
        ..inputs()
    };
    let mut platform = record.platforms[&lab()].clone();
    platform.components = plan(record, &lab(), &packs, &inputs)
        .components
        .into_iter()
        .map(|p| p.component)
        .collect();
    with(
        record,
        &platform_files(record, &lab(), &packs, &platform).unwrap(),
    )
}

fn smallest() -> Snapshot {
    ready(&record(false, |charter| charter))
}

fn identity(name: &str) -> Identity {
    Identity {
        name: name.into(),
        email: format!("{name}@example.test"),
    }
}

/// What the gate does with the changes of a kind, where it is not what
/// `tenir verify` says.
type Held = Arc<Mutex<BTreeMap<&'static str, Gate>>>;

/// The gate as `tenir verify` runs it, in a build that serves models.
fn gate(held: &Held) -> Box<GateFn> {
    let held = held.clone();
    let packs = Index::builtin().unwrap();
    Box::new(move |input| {
        let held = held.lock().unwrap();
        let kept = held
            .iter()
            .find(|(part, _)| input.paths.iter().any(|p| p.contains(**part)));
        if let Some((_, gate)) = kept {
            return gate.clone();
        }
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
            .retain(|e| !e.message.starts_with("models are not ready"));
        report.passed = report.errors.is_empty() && report.verdicts.iter().all(|v| v.allowed());
        match tenir_packs::gate::said(&report) {
            Said::Passed => Gate::Passed,
            Said::Waiting => Gate::Pending,
            Said::Failed(summary) => Gate::Failed { summary },
        }
    })
}

struct World {
    dir: TempDir,
    bare: PathBuf,
    held: Held,
    hub: Arc<Hub>,
    on: OnLab,
    keeper: Keeper<LocalHost, GitDir, Applies, Passes>,
}

impl World {
    fn of(record: &Snapshot) -> Self {
        let dir = TempDir::new().unwrap();
        let files = record.files.iter();
        let files = files.map(|(path, bytes)| (path.clone(), Some(bytes.clone())));
        let held = Held::default();
        let host = LocalHost::create(
            dir.path(),
            &files.collect(),
            "tenir[bot]",
            identity("tenir[bot]"),
            gate(&held),
        )
        .unwrap();
        let bare = host.repository().to_owned();
        let (hub, on) = (Arc::new(Hub::default()), OnLab::default());
        let keeper = Self::keeper(host, &bare, &hub, &on);
        Self {
            dir,
            bare,
            held,
            hub,
            on,
            keeper,
        }
    }

    fn keeper(
        host: LocalHost,
        bare: &Path,
        hub: &Arc<Hub>,
        on: &OnLab,
    ) -> Keeper<LocalHost, GitDir, Applies, Passes> {
        let packs = Index::builtin().unwrap();
        let mut keeper = Keeper::new(lab(), host, GitDir(bare.to_owned()), packs)
            .with(Applies, Passes, inputs())
            .with_trials(Arc::new(Wraps))
            .with_for_models(Arc::new(ForThem))
            .with_models_on(Arc::new(on.clone()));
        keeper.declared.reads = Some(hub.clone());
        keeper
    }

    /// The keeper stops, and starts again with nothing in its memory.
    fn starts_again(&mut self) {
        let host = LocalHost::open(
            self.dir.path(),
            "tenir[bot]",
            identity("tenir[bot]"),
            gate(&self.held),
        )
        .unwrap();
        self.keeper = Self::keeper(host, &self.bare, &self.hub, &self.on);
    }

    async fn main(&self) -> Snapshot {
        let head = self.keeper.host.head().await.unwrap();
        let (record, errors) = Snapshot::from_git(&self.bare, &head.0).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        record
    }

    /// The model that main places as `growth/<name>`.
    async fn placed(&self, name: &str) -> Option<PlacedModel> {
        let record = self.main().await;
        let mut models = record.platforms[&lab()].models.iter();
        models.find(|m| m.name.as_str() == name).cloned()
    }

    async fn phase(&self) -> Option<ModelPhase> {
        let placed = self.placed("answers").await?;
        assert_eq!(placed.versions.len(), 1, "{placed:#?}");
        Some(placed.versions[0].phase)
    }

    /// Commits `files` straight to main.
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

    /// `n` ticks, with every approval that a change waits for.
    async fn goes_on(&self, n: usize) {
        for _ in 0..n {
            self.tick("answers").await;
            self.approve().await;
        }
    }

    /// Ops approve what is open.
    async fn approve(&self) {
        for change in self.open().await {
            self.keeper.host.approve(&change.change, "avery").unwrap();
        }
    }

    /// One tick, and what the status says of `growth/<name>` after it.
    async fn tick(&self, name: &str) -> (Status, String) {
        let status = self.keeper.tick().await;
        assert!(
            !matches!(status, Status::Invalid { .. } | Status::Failed { .. }),
            "{status:?}"
        );
        let views = self.keeper.last_views().expect("the tick's views");
        let mut views = views.workloads.into_iter();
        let view = views.find(|v| v.workload == format!("growth/{name}"));
        (status, view.map_or_else(String::new, |v| v.because))
    }

    /// What the status says of the model after one tick more.
    async fn says(&self) -> String {
        self.tick("answers").await.1
    }

    /// Ticks until main has the model at `phase`.
    async fn until(&self, phase: Option<ModelPhase>) {
        let mut all = Vec::new();
        for _ in 0..12 {
            if self.phase().await == phase {
                return;
            }
            all.push(self.tick("answers").await);
            self.approve().await;
        }
        let open = self.open().await;
        panic!("it is not {phase:?}: {all:#?}\n{open:#?}");
    }

    async fn open(&self) -> Vec<ChangeStatus> {
        self.keeper.host.all_open_changes().await.unwrap()
    }

    async fn titles(&self) -> Vec<String> {
        self.open().await.into_iter().map(|c| c.title).collect()
    }

    fn hold(&self, part: &'static str, gate: Gate) {
        self.held.lock().unwrap().insert(part, gate);
    }

    fn lets_go(&self) {
        self.held.lock().unwrap().clear();
    }

    /// The model is placed, and its fetch has started.
    async fn fetching() -> Self {
        let world = Self::of(&smallest());
        world.until(Some(ModelPhase::Fetching)).await;
        world.says().await;
        assert_eq!(world.on.jobs(), [FETCH]);
        world
    }
}

/// The whole way, with the keeper stopped at each point. No two neighbouring
/// steps read the same, and nothing is opened or started twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_is_placed_fetched_and_started_once() {
    let mut world = World::of(&smallest());
    let mut said = Vec::new();

    // A pull request of its own places it, and the gate takes its time.
    world.hold("platform/lab/models/", Gate::Pending);
    let (status, _) = world.tick("answers").await;
    assert!(matches!(status, Status::Opened { .. }), "{status:?}");
    said.push(world.says().await);
    world.starts_again();
    world.says().await;
    assert_eq!(world.titles().await, ["Place growth/answers on lab"]);
    world.lets_go();
    world.until(Some(ModelPhase::Fetching)).await;

    let placed = world.placed("answers").await.unwrap();
    let version = &placed.versions[0];
    assert_eq!((version.weight, version.replicas), (0, 1));
    assert_eq!(version.gpu.count, 1);
    assert_eq!(version.gpu.kind.to_string(), "nvidia-h100-80gb");
    let charter = &world.main().await.charters[&lab()];
    assert_eq!(placed.volume_size, charter.volume_size(&placed.versions));
    assert!(placed.volume_size.is_some());

    said.push(world.says().await);
    world.starts_again();
    world.says().await;
    assert_eq!(world.on.started(), [FETCH]);
    let progress = Progress {
        there: 12_300_000_000,
        total: 16_400_000_000,
    };
    world.on.runs(FETCH, "node-a", &progress.line());
    said.push(world.says().await);
    world.starts_again();
    world.says().await;

    // The files are all there: the next change moves the phase alone.
    world.on.done(FETCH);
    world.starts_again();
    world.hold("platform/lab/models/", Gate::Pending);
    let before = world.placed("answers").await.unwrap();
    let (status, now) = world.tick("answers").await;
    assert!(matches!(status, Status::Opened { .. }), "{status:?}");
    said.push(now);
    world.starts_again();
    world.says().await;
    assert_eq!(world.titles().await.len(), 1);
    world.lets_go();
    world.until(Some(ModelPhase::Proving)).await;
    let mut after = world.placed("answers").await.unwrap();
    after.versions[0].phase = ModelPhase::Fetching;
    assert_eq!(after, before);

    said.push(world.says().await);
    world.starts_again();
    world.says().await;
    assert_eq!(world.on.started(), [FETCH], "it was fetched once");
    assert!(world.on.jobs().is_empty(), "its Job is gone");
    world.on.has().ready.push("answers".into());
    let (status, now) = world.tick("answers").await;
    assert!(matches!(status, Status::Idle { .. }), "{status:?}");
    said.push(now);
    assert!(world.titles().await.is_empty());
    insta::assert_snapshot!(said.join("\n"));
}

/// What holds a model back before its placement, and that it goes on once it
/// may.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_cannot_be_placed_says_what_it_waits_for() {
    let mut said = Vec::new();
    // Nothing of the platform is there yet, and then all but what only models
    // need, to which ops have not agreed.
    let bare = record(false, |charter| charter);
    said.push(waits(&bare).await);
    said.push(waits(&on(&bare, None)).await);

    // The charter's GPUs are too small for the calls that the file names.
    let long = model("answers").replace("prompt: 2000", "prompt: 200000");
    said.push(waits(&ready(&with(&bare, &text(MODEL, long)))).await);

    // Hugging Face does not answer.
    let world = World::of(&smallest());
    *world.hub.answer.lock().unwrap() = Err(CannotRead::Refused(Refusal::NoAnswer {
        model: "Qwen/Qwen3-8B".into(),
        detail: "503".into(),
    }));
    said.push(world.says().await);
    assert!(world.open().await.is_empty());

    // The files ask for a sign-in, and there is no volume to fetch them into.
    let world = World::of(&ready(&record(false, |charter| {
        charter.replace("storageClass: standard-rwx, ", "")
    })));
    *world.hub.signed_in.lock().unwrap() = true;
    said.push(world.says().await);
    assert!(world.open().await.is_empty());
    insta::assert_snapshot!(said.join("\n"));
}

/// What the status says once a few ticks could not place the model of
/// `record`.
async fn waits(record: &Snapshot) -> String {
    let world = World::of(record);
    for _ in 0..3 {
        world.says().await;
    }
    let says = world.says().await;
    assert!(world.placed("answers").await.is_none());
    assert!(world.on.started().is_empty());
    says
}

/// What the status says of a placement that does not merge.
#[tokio::test(flavor = "multi_thread")]
async fn a_placement_that_waits_says_for_whom() {
    let world = World::of(&smallest());
    let mut said = Vec::new();
    world.hold("platform/lab/models/", Gate::Pending);
    world.tick("answers").await;
    // Closed by hand, it holds until someone reopens it.
    let change = world.open().await.remove(0);
    world.keeper.host.close(&change.change).unwrap();
    said.push(world.says().await);
    assert!(world.open().await.is_empty());
    world.keeper.host.reopen(&change.change).unwrap();
    for summary in ["it needs approval from ops", "it is not in the charter"] {
        let summary = summary.into();
        world.hold("platform/lab/models/", Gate::Failed { summary });
        world.approve().await;
        said.push(world.says().await);
    }
    insta::assert_snapshot!(said.join("\n"));
}

/// Without a class in the charter no Job fetches: the model is placed as
/// `proving` at once, and its server fetches for itself.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_volume_the_server_fetches_the_files_itself() {
    let world = World::of(&ready(&record(false, |charter| {
        charter.replace("storageClass: standard-rwx, ", "")
    })));
    world.until(Some(ModelPhase::Proving)).await;
    assert_eq!(
        world.says().await,
        "placed on lab: its server is starting, and fetches its files first"
    );
    assert!(world.placed("answers").await.unwrap().volume_size.is_none());
    assert!(world.on.started().is_empty());
}

/// A fetch that failed says why and what comes next, and is started again by
/// itself: soon where a new try can work, and seldom where it cannot.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_fetch_says_why_and_is_tried_again() {
    let mut world = World::fetching().await;
    let mut said = Vec::new();
    let full = "The volume is full: it has 1.0 GB left, and 4.1 GB are missing.";
    world.on.failed(FETCH, Kind::VolumeFull, full, 60);
    said.push(world.says().await);
    // After ten minutes this one is still not tried again. After an hour it is.
    world.starts_again();
    world.on.failed(FETCH, Kind::VolumeFull, full, 700);
    world.says().await;
    assert_eq!(world.on.started(), [FETCH]);
    world.on.failed(FETCH, Kind::VolumeFull, full, 3_700);
    world.says().await;
    world.says().await;
    assert_eq!(world.on.started(), [FETCH, FETCH]);

    // Its time ran out, which leaves no pod to say why.
    world.on.over(FETCH, "DeadlineExceeded", 60);
    said.push(world.says().await);
    world.starts_again();
    world.says().await;
    assert_eq!(world.on.started().len(), 2);
    world.on.over(FETCH, "DeadlineExceeded", 700);
    world.says().await;
    world.says().await;
    assert_eq!(world.on.started().len(), 3);

    // Nobody can say why.
    world.on.over(FETCH, "BackoffLimitExceeded", 60);
    said.push(world.says().await);

    // By now the files ask for a sign-in, and the charter names a token.
    let why = "Qwen/Qwen3-8B asks for a sign-in.";
    world.on.failed(FETCH, Kind::TokenMissing, why, 5);
    said.push(world.says().await);
    world.says().await;
    assert_eq!(world.on.started().len(), 4);
    let job = world.on.has().jobs[FETCH].clone();
    let job = serde_json::to_value(job).unwrap();
    let env = &job["spec"]["template"]["spec"]["containers"][0]["env"];
    assert_eq!(env[0]["valueFrom"]["secretKeyRef"]["name"], "hf-token");

    // That Secret is not in the namespace.
    world.on.pod(
        FETCH,
        "node-a",
        json!({ "phase": "Pending", "containerStatuses": [{
            "name": "fetch", "image": "x", "imageID": "", "ready": false, "restartCount": 0,
            "state": { "waiting": { "reason": "CreateContainerConfigError", "message": "secret \"hf-token\" not found" } },
        }] }),
        "",
    );
    said.push(world.says().await);
    assert_eq!(world.phase().await, Some(ModelPhase::Fetching));
    insta::assert_snapshot!(said.join("\n"));
}

/// The pod of a fetch that is over may still write where its node does not
/// answer: nothing else is fetched into that volume until it is gone.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_fetched_beside_a_pod_that_has_not_stopped() {
    let world = World::fetching().await;
    world.on.runs(FETCH, "node-a", "");
    world.says().await;
    world.on.has().silent.push("node-a".into());
    world.on.over(FETCH, "DeadlineExceeded", 7_200);
    let stuck = world.says().await;
    assert!(
        stuck.contains("node `node-a` has not stopped, and that node does not answer"),
        "{stuck}"
    );
    // The Job goes, and then the pod by force: it may run on that node still.
    world.on.has().jobs.clear();
    world.says().await;
    world.on.has().pods.clear();
    let still = world.says().await;
    assert!(still.contains("once an earlier fetch"), "{still}");
    assert_eq!(world.on.started(), [FETCH]);
    world.on.has().silent.clear();
    world.says().await;
    assert_eq!(world.on.started(), [FETCH, FETCH]);
}

/// The cluster may refuse the Job for a moment, until Argo CD applied the
/// right to it. Past half an hour, ops read what is wrong.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_fetch_is_said_once_it_lasts() {
    let mut world = World::of(&smallest());
    world.on.has().refuses = Some("jobs.batch is forbidden".into());
    world.until(Some(ModelPhase::Fetching)).await;
    let first = world.says().await;
    assert!(!first.contains("refuses"), "{first}");
    world.keeper.apply_within = Duration::ZERO;
    let later = world.says().await;
    assert!(
        later.contains("the cluster refuses the fetch of its files"),
        "{later}"
    );
    world.on.has().refuses = None;
    world.says().await;
    assert_eq!(world.on.started(), [FETCH]);
}

/// A team's quota holds one fetch, so its second model waits for the first,
/// and says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_team_s_models_are_fetched_one_after_the_other() {
    let both = with(
        &record(false, |charter| charter),
        &text(SECOND, model("drafts")),
    );
    let world = World::of(&ready(&both));
    world.goes_on(10).await;
    assert_eq!(world.on.jobs().len(), 1, "{:?}", world.on.jobs());
    let (_, waits) = world.tick("drafts").await;
    insta::assert_snapshot!(waits, @"placed on lab: its files are fetched after those of growth/answers: Tenir fetches one model of a team at a time");
    // The first one's pod still runs once its Job failed: it counts.
    world.on.runs(FETCH, "node-a", "");
    world.on.over(FETCH, "DeadlineExceeded", 60);
    world.tick("answers").await;
    assert_eq!(world.on.jobs().len(), 1);
    world.on.done(FETCH);
    world.goes_on(4).await;
    assert_eq!(world.on.started().len(), 2, "{:?}", world.on.started());
}

/// A model whose file is gone leaves in one change, and before that its fetch
/// is stopped and its pod is gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_is_no_longer_accepted_leaves_after_its_fetch() {
    let mut world = World::fetching().await;
    world.on.runs(FETCH, "node-a", "");
    world.on.has().silent.push("node-a".into());
    world.commit(&Files::from([(MODEL.to_owned(), None)]), "It goes");
    let mut said = vec![world.says().await];
    world.starts_again();
    world.says().await;
    assert!(world.on.jobs().is_empty());
    assert!(world.open().await.is_empty(), "its pod is there still");
    assert!(world.placed("answers").await.is_some());

    world.on.has().pods.clear();
    world.on.has().silent.clear();
    world.hold("platform/lab/platform.yaml", Gate::Pending);
    world.says().await;
    said.push(world.says().await);
    assert_eq!(world.titles().await, ["Take growth/answers off lab"]);
    world.starts_again();
    world.lets_go();
    world.until(None).await;
    assert_eq!(world.on.started(), [FETCH]);
    assert_eq!(world.says().await, "");
    insta::assert_snapshot!(said.join("\n"));
}

/// A model that has not served yet follows its file. Its volume never gets
/// smaller.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_on_its_way_is_placed_again_when_its_file_changes() {
    let world = World::fetching().await;
    let before = world.placed("answers").await.unwrap();
    let longer = model("answers").replace("prompt: 2000", "prompt: 20000");
    world.commit(&text(MODEL, longer), "Longer calls");
    world.hold("platform/lab/models/", Gate::Pending);
    world.says().await;
    let says = world.says().await;
    insta::assert_snapshot!(says, @"accepted as changed: Tenir is placing it on lab again in #2");
    world.lets_go();
    world.goes_on(3).await;
    let after = world.placed("answers").await.unwrap();
    assert!(after.versions[0].max_model_len >= 20_300, "{after:#?}");
    assert_eq!(after.versions.len(), 1);
    assert_eq!(after.volume_size, before.volume_size);
    // The files are the same ones, so the same fetch goes on.
    assert_eq!(world.on.started(), [FETCH]);
}

/// Models and tasks do not wait for one another.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_and_a_task_do_not_wait_for_each_other() {
    let world = World::of(&ready(&record(true, |charter| charter)));
    let refused = Gate::Failed {
        summary: "it needs approval from ops".into(),
    };
    let task = |record: &Snapshot| !record.platforms[&lab()].workloads.is_empty();
    // Argo CD cannot compare an application whose path is missing, and only
    // a task brings `apps/` here.
    let reads_apps = |record: &Snapshot| {
        let file = &record.files["platform/lab/system/argo-cd/applications.yaml"];
        String::from_utf8_lossy(file).contains("path: platform/lab/apps\n")
    };
    assert!(!reads_apps(&world.main().await));

    // The model's change is refused, and the task is placed.
    world.hold("platform/lab/models/", refused.clone());
    world.goes_on(8).await;
    assert!(task(&world.main().await));
    assert!(reads_apps(&world.main().await));
    assert_eq!(world.phase().await, None);

    // The task's change waits for ops, and the model is placed and fetched.
    // What the task's change was made on is gone by then, so Tenir makes it
    // again.
    let world = World::of(&ready(&record(true, |charter| charter)));
    world.hold("platform/lab/apps/", refused);
    world.goes_on(10).await;
    assert_eq!(world.phase().await, Some(ModelPhase::Fetching));
    assert_eq!(world.on.started(), [FETCH]);
    assert!(!task(&world.main().await));
    assert_eq!(world.open().await.len(), 1);
    world.lets_go();
    world.goes_on(6).await;
    assert!(task(&world.main().await));
    assert_eq!(world.phase().await, Some(ModelPhase::Fetching));
}

/// The API server does not answer: nothing is started and nothing is moved.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_moves_on_what_was_not_read() {
    let world = World::fetching().await;
    world.on.done(FETCH);
    world.on.has().unread = true;
    assert_eq!(
        world.says().await,
        "placed on lab: its files are being fetched, and the cluster does not say now how far that is"
    );
    assert!(world.open().await.is_empty());
    world.on.has().unread = false;
    world.until(Some(ModelPhase::Proving)).await;
}

/// A build that does not serve models gives the keeper no cluster to place
/// them on, and it places none and starts nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_build_without_models_places_none() {
    assert!(!tenir_charter::models::SERVED, "this build serves none");
    let mut world = World::of(&smallest());
    world.keeper.placing.on = None;
    let said = world.says().await;
    for _ in 0..3 {
        world.says().await;
    }
    assert!(said.contains("models are not ready"), "{said}");
    assert!(world.placed("answers").await.is_none());
    assert!(world.open().await.is_empty());
    assert!(world.on.started().is_empty());
}

/// A placement that a person closed holds back no later file of the model.
#[test]
fn a_model_s_changes_are_told_by_their_branches() {
    let record = record(false, |charter| charter);
    let workload = WorkloadRef::parse("growth/answers").unwrap();
    let file = &record.workloads[&workload].workload;
    let branch = tenir_keeper::model::place::branch("tenir/", &workload, file);
    assert!(
        branch.starts_with("tenir/place-model/growth/answers-"),
        "{branch}"
    );
    let mut other = file.clone();
    other.model.as_mut().unwrap().gpus.clear();
    assert_ne!(
        branch,
        tenir_keeper::model::place::branch("tenir/", &workload, &other)
    );
}
