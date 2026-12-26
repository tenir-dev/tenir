// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The server of an accepted model that is not ready: what `tenir status` says
//! it waits for and whose turn it is, when Tenir stops waiting, and how it goes
//! on once the team was asked. The keeper starts again with nothing in its
//! memory at each point.
//!
//! The pods are written as an API server writes them. Their names, their labels
//! and the state of a container that runs are those of a server that KServe
//! v0.21.0 made on a cluster of Kubernetes 1.36. What a cluster says of one that
//! does not start is from the source of Kubernetes v1.34, named at each.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{Event, Node, Pod};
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
use tenir_keeper::model::on_cluster::{Answer, Fetches, OnCluster, Server, Shown};
use tenir_keeper::model::reads::{Found, Reading, Reads, Wanted};
use tenir_keeper::model::{CacheType, Checkpoint, Kept, KvCache};
use tenir_keeper::plan::{ForModels, Inputs, plan};
use tenir_keeper::trial::{Progress as TrialProgress, Trials, Wrap};
use tenir_keeper::{GitDir, Keeper, Status, now};
use tenir_packs::gate::Said;
use tenir_packs::model::Step;
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, CheckResult};
use tenir_record::model::{ModelGpu, ModelPhase, ModelVersion, PlacedModel, Router};
use tenir_record::platform::Component;
use tenir_record::values::{Login, WorkloadRef};
use tenir_record::{Decision, Name, Snapshot};

const MODEL: &str = "workloads/growth/answers/workload.yaml";
const SECOND: &str = "workloads/growth/drafts/workload.yaml";
const CHARTER: &str = "charter/lab.yaml";
const SHOP: &str = "hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5";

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

impl ReadForModels for ForThem {
    fn read(&self) -> Pin<Box<dyn Future<Output = Result<Seen, String>> + Send + '_>> {
        Box::pin(async { Ok(seen()) })
    }
}

/// Hugging Face: every model there is the same small one.
struct Hub;

impl Reads for Hub {
    fn read<'a>(&'a self, wanted: &'a Wanted) -> Reading<'a> {
        let kept = vec![Kept {
            layers: 36,
            heads: 8,
            head_bytes: 512,
            last: None,
        }];
        Box::pin(async move {
            Ok(Found {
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
                signed_in: false,
            })
        })
    }
}

/// The time `seconds` ago, as the API server writes it.
fn ago(seconds: i64) -> String {
    let at = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(seconds);
    at.round(jiff::Unit::Second).unwrap().to_string()
}

/// The servers of the teams' models, by the name of the model: one that is not
/// here is not on the cluster. Fetches start and never end.
#[derive(Clone, Default)]
struct OnLab(Arc<Mutex<BTreeMap<String, Server>>>);

impl OnLab {
    fn has(&self) -> MutexGuard<'_, BTreeMap<String, Server>> {
        self.0.lock().unwrap()
    }

    fn shows(&self, model: &str, shown: Shown) {
        let starting = Server::Starting(Box::new(shown));
        self.has().insert(model.to_owned(), starting);
    }

    /// Argo CD took the server away, and its pods are gone.
    fn goes(&self, model: &str) {
        self.has().remove(model);
    }
}

impl OnCluster for OnLab {
    fn fetches<'a>(&'a self, _: &'a Name) -> Answer<'a, Fetches> {
        Box::pin(async { Ok(Fetches::default()) })
    }

    fn log<'a>(&'a self, _: &'a Name, _: &'a str) -> Answer<'a, String> {
        Box::pin(async { Err("no such pod".to_owned()) })
    }

    fn start<'a>(&'a self, _: &'a Name, _: &'a Job) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn delete<'a>(&'a self, _: &'a Name, _: &'a str) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn node_answers<'a>(&'a self, _: &'a str) -> Answer<'a, Option<bool>> {
        Box::pin(async { Ok(Some(true)) })
    }

    fn server<'a>(&'a self, _: &'a Name, name: &'a str, copies: u32) -> Answer<'a, Server> {
        assert_eq!(copies, 1, "as its entry says");
        let there = self.has();
        let (model, _) = name.rsplit_once('-').unwrap();
        let found = there.get(model).cloned();
        let found = found.unwrap_or_else(|| Server::Starting(Box::default()));
        Box::pin(async { Ok(found) })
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

/// This release's packs. The objects of their upstream manifests are megabytes,
/// and every copy of one index reads them once.
fn packs() -> Index {
    static PACKS: OnceLock<Index> = OnceLock::new();
    PACKS.get_or_init(|| Index::builtin().unwrap()).clone()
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
    let packs = packs();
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
    let packs = packs();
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
            Said::Waiting | Said::Failed(_) => Gate::Failed {
                summary: report.to_text(),
            },
        }
    })
}

/// The model `name` as Tenir placed it for its file, with its files fetched.
fn proving(name: &str, record: &Snapshot) -> PlacedModel {
    let workload = WorkloadRef::parse(&format!("growth/{name}")).unwrap();
    let file = &record.workloads[&workload].workload;
    let mut version = ModelVersion {
        id: String::new(),
        source: file.model.as_ref().unwrap().source.clone(),
        gpu: ModelGpu {
            kind: Name::new("nvidia-h100-80gb").unwrap(),
            count: 1,
        },
        // 2300 tokens, rounded up as Tenir does.
        max_model_len: 3072,
        router: Router::Blind,
        cpu_tier: None,
        kv_cache: None,
        mtp: None,
        classes: None,
        replicas: 1,
        weight: 0,
        phase: ModelPhase::Proving,
    };
    version.id = version.computed_id();
    let size = record.charters[&lab()].volume_size([&version]);
    PlacedModel::of(&workload, file, vec![version], size).unwrap()
}

/// `record` with `models` on its platform.
fn placing(record: &Snapshot, models: Vec<PlacedModel>) -> Snapshot {
    let mut platform = record.platforms[&lab()].clone();
    platform.models = models;
    let packs = packs();
    with(
        record,
        &platform_files(record, &lab(), &packs, &platform).unwrap(),
    )
}

/// The smallest record, whose one model has its files and starts its server.
fn starting() -> Snapshot {
    let record = ready(&record(false, |charter| charter));
    let answers = proving("answers", &record);
    placing(&record, vec![answers])
}

struct World {
    dir: TempDir,
    bare: PathBuf,
    held: Held,
    on: OnLab,
    keeper: Keeper<LocalHost, GitDir, Applies, Passes>,
}

impl World {
    fn of(record: &Snapshot) -> Self {
        let dir = TempDir::new().unwrap();
        let files = record.files.iter();
        let files = files.map(|(path, bytes)| (path.clone(), Some(bytes.clone())));
        let (held, on) = (Held::default(), OnLab::default());
        let bot = identity("tenir[bot]");
        let host = LocalHost::create(dir.path(), &files.collect(), "tenir[bot]", bot, gate(&held));
        let host = host.unwrap();
        let bare = host.repository().to_owned();
        let keeper = Self::keeper(host, packs(), &bare, &on);
        Self {
            dir,
            bare,
            held,
            on,
            keeper,
        }
    }

    fn keeper(
        host: LocalHost,
        packs: Index,
        bare: &Path,
        on: &OnLab,
    ) -> Keeper<LocalHost, GitDir, Applies, Passes> {
        let mut keeper = Keeper::new(lab(), host, GitDir(bare.to_owned()), packs)
            .with(Applies, Passes, inputs())
            .with_trials(Arc::new(Wraps))
            .with_for_models(Arc::new(ForThem))
            .with_models_on(Arc::new(on.clone()));
        keeper.declared.reads = Some(Arc::new(Hub));
        keeper
    }

    /// The keeper stops, and starts again with nothing in its memory.
    fn starts_again(&mut self) {
        self.moves_to(packs());
    }

    /// The keeper of a release with `packs` takes over.
    fn moves_to(&mut self, packs: Index) {
        let bot = identity("tenir[bot]");
        let host = LocalHost::open(self.dir.path(), "tenir[bot]", bot, gate(&self.held));
        self.keeper = Self::keeper(host.unwrap(), packs, &self.bare, &self.on);
    }

    async fn main(&self) -> Snapshot {
        let head = self.keeper.host.head().await.unwrap();
        let (record, errors) = Snapshot::from_git(&self.bare, &head.0).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        record
    }

    async fn placed(&self, name: &str) -> Option<PlacedModel> {
        let record = self.main().await;
        let mut models = record.platforms[&lab()].models.iter();
        models.find(|m| m.name.as_str() == name).cloned()
    }

    async fn is_stopped(&self) -> bool {
        self.placed("answers").await.unwrap().stopped
    }

    /// The files that run something of the model.
    async fn runs(&self) -> Vec<String> {
        let files = self.main().await.files;
        let of = files.into_keys();
        of.filter(|f| f.contains("/models/growth/answers/") && !f.ends_with("checkpoints.yaml"))
            .collect()
    }

    /// Commits `files` straight to main.
    fn commit(&self, files: &Files, message: &str) {
        let dir = TempDir::new().unwrap();
        let work = Workdir::clone(
            self.bare.to_str().unwrap(),
            &dir.path().join("work"),
            identity("alice"),
        )
        .unwrap();
        work.checkout("main").unwrap();
        work.commit(files, message).unwrap();
        work.push("main").unwrap();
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

    async fn says(&self) -> String {
        self.tick("answers").await.1
    }

    /// `n` ticks, with every approval that a change waits for.
    async fn goes_on(&self, n: usize) {
        for _ in 0..n {
            self.tick("answers").await;
            for change in self.open().await {
                self.keeper.host.approve(&change.change, "avery").unwrap();
            }
        }
    }

    /// `n` ticks in which nobody approves anything.
    async fn goes_on_alone(&self, n: usize) {
        for _ in 0..n {
            self.tick("answers").await;
        }
    }

    async fn open(&self) -> Vec<ChangeStatus> {
        self.keeper.host.all_open_changes().await.unwrap()
    }

    /// What the only open change asks the team.
    async fn asks(&self) -> String {
        let open = self.open().await;
        assert_eq!(open.len(), 1);
        let (record, _) = Snapshot::from_git(&self.bare, &open[0].head.0).unwrap();
        let asked = record.decisions.values().next().unwrap();
        let options = asked
            .options
            .iter()
            .map(|o| format!("{}: {} {}", o.id, o.summary, o.cost));
        let options: Vec<String> = options.collect();
        format!("{}\n{}", asked.question, options.join("\n"))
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

    /// The decisions of the record, by the name of their file.
    async fn decisions(&self) -> BTreeMap<String, Decision> {
        let decisions = self.main().await.decisions.into_iter();
        decisions.map(|(id, d)| (id.to_string(), d)).collect()
    }

    /// The team answers the decision `id`, in a change of its own.
    async fn answers(&self, id: &str, option: &str) {
        let mut decision = self.decisions().await[id].clone();
        decision.answer = Some(tenir_record::decision::Answer {
            option: Name::new(option).unwrap(),
            by: Login::parse("alice").unwrap(),
            at: now(),
        });
        let file = serde_saphyr::to_string(&decision).unwrap();
        self.commit(&text(&format!("decisions/{id}.yaml"), file), "An answer");
    }
}

/// The name of the server, read once: to render the record takes long, and
/// every pod and event has the name.
fn name() -> String {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let record = starting();
        let model = &record.platforms[&lab()].models[0];
        tenir_packs::render::model_door::version_name(model, &model.versions[0])
    })
    .clone()
}

const HASH: &str = "668c84f669";

/// A pod of the server, as KServe's Deployment names and labels it.
fn server(status: Value) -> Pod {
    let name = name();
    serde_json::from_value(json!({
        "metadata": {
            "name": format!("{name}-kserve-{HASH}-5bt8x"),
            "namespace": "tenir-models-growth",
            "labels": {
                "app.kubernetes.io/component": "llminferenceservice-workload",
                "app.kubernetes.io/name": name,
                "app.kubernetes.io/part-of": "llminferenceservice",
                "kserve.io/component": "workload",
                "llm-d.ai/role": "both",
                "pod-template-hash": HASH,
            },
        },
        "spec": { "containers": [{ "name": "main", "image": "ghcr.io/llm-d/llm-d-cuda:v0.9.0" }] },
        "status": status,
    }))
    .unwrap()
}

/// A pod of the version's router, or of the door.
fn beside(name: &str, namespace: &str, status: Value) -> Pod {
    serde_json::from_value(json!({
        "metadata": {
            "name": format!("{name}-5c67947669-zc5vd"),
            "namespace": namespace,
            "labels": { "app.kubernetes.io/name": name, "pod-template-hash": "5c67947669" },
        },
        "spec": { "containers": [{ "name": "router", "image": "x" }] },
        "status": status,
    }))
    .unwrap()
}

fn is(ready: bool) -> Value {
    let ready = if ready { "True" } else { "False" };
    json!({ "phase": "Running", "conditions": [
        { "type": "PodScheduled", "status": "True" },
        { "type": "Ready", "status": ready },
    ] })
}

/// What `kind/<name>` had happen to it, as `kubectl get events` shows it.
fn event(kind: &str, name: &str, reason: &str, message: &str) -> Event {
    let usual = matches!(
        reason,
        "Pulling" | "Pulled" | "Killing" | "TriggeredScaleUp"
    );
    serde_json::from_value(json!({
        "metadata": { "name": format!("{name}.18f42c27a34cf295") },
        "involvedObject": { "kind": kind, "name": name, "namespace": "tenir-models-growth" },
        "type": if usual { "Normal" } else { "Warning" },
        "reason": reason,
        "message": message,
        "lastTimestamp": ago(20),
    }))
    .unwrap()
}

fn of_pod(reason: &str, message: &str) -> Event {
    let pod = format!("{}-kserve-{HASH}-5bt8x", name());
    event("Pod", &pod, reason, message)
}

/// The conditions of the LLMInferenceService, with KServe's `reason` for the
/// one that is not met (pkg/controller/v1alpha2/llmisvc/config_merge.go:261,
/// workload.go:88).
fn kserve(kind: &str, reason: &str, message: &str) -> Option<Vec<Value>> {
    Some(vec![
        json!({ "type": kind, "status": "False", "reason": reason, "message": message }),
        json!({ "type": "Ready", "status": "False", "reason": reason, "message": message }),
    ])
}

/// KServe has the server, which has this pod.
fn with_pod(status: Value) -> Shown {
    let mut shown = Shown {
        // workload_single_node.go:337 copies the Deployment's.
        kserve: kserve(
            "MainWorkloadReady",
            "MinimumReplicasUnavailable",
            "Deployment does not have minimum availability.",
        ),
        ..Shown::default()
    };
    let router = beside(
        &format!("{}-router", name()),
        "tenir-models-growth",
        is(true),
    );
    shown.there.pods = vec![server(status), router];
    shown
}

/// The scheduler finds no node: `UpdatePodCondition` in
/// pkg/scheduler/schedule_one.go, with the message of `FitError`.
fn unplaced(message: &str) -> Shown {
    with_pod(json!({ "phase": "Pending", "conditions": [{
        "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
        "message": message, "lastTransitionTime": ago(600),
    }] }))
}

fn node(gpus: Option<&str>) -> Node {
    let mut allocatable = json!({ "cpu": "25", "memory": "230Gi" });
    if let Some(gpus) = gpus {
        allocatable["nvidia.com/gpu"] = json!(gpus);
    }
    serde_json::from_value(json!({
        "metadata": { "name": "gpu-1", "labels": { "cloud.google.com/gke-accelerator": "nvidia-h100-80gb" } },
        "status": { "allocatable": allocatable, "conditions": [{ "type": "Ready", "status": "True" }] },
    }))
    .unwrap()
}

/// The state of a pod whose container `name` is in `state`, before any end. The
/// kubelet calls one that runs started where it has no startup probe, and only
/// the server's own has one (pkg/kubelet/prober/prober_manager.go).
fn container(name: &str, state: Value) -> Value {
    let started = name != "main" && !state["running"].is_null();
    json!({
        "name": name, "image": "x", "imageID": "", "ready": false, "started": started,
        "restartCount": 0, "state": state, "lastState": {},
    })
}

/// The pod of a server that has its node, with its init container and its own.
fn on_a_node(first: Value, main: Value) -> Shown {
    let phase = if main["state"]["running"].is_null() {
        "Pending"
    } else {
        "Running"
    };
    with_pod(json!({
        "phase": phase,
        "conditions": [
            { "type": "PodScheduled", "status": "True" },
            { "type": "Ready", "status": "False", "reason": "ContainersNotReady" },
        ],
        "initContainerStatuses": [first],
        "containerStatuses": [main],
    }))
}

fn found_its_files() -> Value {
    let ended =
        json!({ "terminated": { "exitCode": 0, "reason": "Completed", "finishedAt": ago(60) } });
    container("wait-for-checkpoint", ended)
}

fn initializing() -> Value {
    container(
        "main",
        json!({ "waiting": { "reason": "PodInitializing" } }),
    )
}

/// The server runs since `seconds` ago, and has not started.
fn reads_the_model(seconds: i64) -> Shown {
    on_a_node(
        found_its_files(),
        container("main", json!({ "running": { "startedAt": ago(seconds) } })),
    )
}

/// A node was found for the server a moment ago, and has not let it in yet.
fn has_its_node() -> Shown {
    with_pod(json!({ "phase": "Pending", "conditions": [
        { "type": "PodScheduled", "status": "True" },
    ] }))
}

/// The server ended `times` times, last with `log`, and the kubelet waits
/// before it starts it again (pkg/kubelet/kuberuntime/kuberuntime_manager.go,
/// `doBackOff`).
fn ended(times: u32, reason: &str, log: &str) -> Shown {
    let mut main = container(
        "main",
        json!({ "waiting": {
            "reason": "CrashLoopBackOff",
            "message": "back-off 20s restarting failed container=main",
        } }),
    );
    main["restartCount"] = json!(times - 1);
    main["lastState"] = json!({ "terminated": {
        "exitCode": 1, "reason": reason, "startedAt": ago(90), "finishedAt": ago(30),
    } });
    let mut shown = on_a_node(found_its_files(), main);
    shown.log = Some(log.to_owned());
    shown
}

/// The log of an engine that ended with `line`, as vLLM v0.26.0 ends it.
fn log(line: &str) -> String {
    format!(
        "(EngineCore pid=271) ERROR 12-24 11:12:13 [core.py:1330] {line}\n(APIServer pid=1) RuntimeError: Engine core initialization failed. See root cause above. Failed core proc(s): {{'EngineCore': 1}}\n"
    )
}

const UNKNOWN_ARCHITECTURE: &str = "ValueError: Model architectures ['Qwen9ForCausalLM'] are not supported for now. Supported architectures: dict_keys(['AfmoeForCausalLM'])";
const TOO_LARGE: &str = "torch.OutOfMemoryError: CUDA out of memory. Tried to allocate 594.00 MiB. GPU 0 has a total capacity of 79.11 GiB of which 465.00 MiB is free.";
const TAKEN: &str = "0/3 nodes are available: 1 Insufficient nvidia.com/gpu, 2 node(s) didn't match Pod's node affinity/selector. preemption: 0/3 nodes are available: 1 No preemption victims found for incoming pod, 2 Preemption is not helpful for scheduling.";

/// Everything a server waits for that may still end well, in an order in which
/// one may follow the other.
fn waits() -> Vec<Shown> {
    let (name, mut all) = (name(), Vec::new());
    // KServe has made nothing yet, and then could not.
    all.push(Shown {
        kserve: Some(Vec::new()),
        ..Shown::default()
    });
    all.push(Shown {
        kserve: kserve("PresetsCombined", "ConfigNotFound", "config \"kserve-config-llm-template\" not found in namespaces [tenir-models-growth kserve]"),
        ..Shown::default()
    });
    all.push(Shown {
        kserve: kserve(
            "MainWorkloadReady",
            "ReconcileSingleNodeWorkloadError",
            "failed to attach storage: secrets \"hf-token\" not found",
        ),
        ..Shown::default()
    });
    // staging/src/k8s.io/apiserver/pkg/admission/plugin/resourcequota/controller.go:622
    let set = format!("{name}-kserve-{HASH}");
    let mut quota = Shown {
        kserve: with_pod(json!({})).kserve,
        ..Shown::default()
    };
    quota.there.events = vec![event(
        "ReplicaSet",
        &set,
        "FailedCreate",
        &format!(
            "Error creating: pods \"{set}-x7x2p\" is forbidden: exceeded quota: tenir-models, requested: requests.nvidia.com/gpu=1, used: requests.nvidia.com/gpu=2, limited: requests.nvidia.com/gpu=2"
        ),
    )];
    all.push(quota);

    // No node at all, one that shows no GPU, one that is taken, one with too
    // little beside its GPU, and one on its way.
    let elsewhere = "0/2 nodes are available: 2 node(s) didn't match Pod's node affinity/selector.";
    let mut none = unplaced(elsewhere);
    none.nodes = Some(Vec::new());
    all.push(none);
    let mut no_plugin = unplaced("0/3 nodes are available: 3 Insufficient nvidia.com/gpu.");
    no_plugin.nodes = Some(vec![node(None)]);
    all.push(no_plugin);
    let mut taken = unplaced(TAKEN);
    taken.nodes = Some(vec![node(Some("1"))]);
    all.push(taken.clone());
    let mut short = unplaced("0/1 nodes are available: 1 Insufficient memory.");
    short.nodes = Some(vec![node(Some("1"))]);
    all.push(short);
    // cluster-autoscaler/processors/status/eventing_scale_up_processor.go
    taken.there.events = vec![of_pod(
        "TriggeredScaleUp",
        "pod triggered scale-up: [{gpu-pool 0->1 (max: 3)}]",
    )];
    all.push(taken);

    // A cluster that adds nodes has not had the time to say so.
    let mut new = unplaced(elsewhere);
    new.nodes = Some(Vec::new());
    new.there.pods[0]
        .status
        .as_mut()
        .unwrap()
        .conditions
        .as_mut()
        .unwrap()[0]
        .last_transition_time = serde_json::from_value(json!(ago(30))).unwrap();
    all.push(new);

    // Its volume: none, and one that another node still has
    // (pkg/controller/volume/attachdetach/reconciler/reconciler.go:396).
    let mut unbound =
        unplaced("0/3 nodes are available: pod has unbound immediate PersistentVolumeClaims.");
    unbound.there.claims = vec![
        serde_json::from_value(json!({
            "metadata": { "name": "answers-checkpoints" },
            "spec": { "storageClassName": "standard-rwx", "resources": { "requests": { "storage": "100Gi" } } },
            "status": { "phase": "Pending" },
        }))
        .unwrap(),
    ];
    unbound.there.events = vec![event(
        "PersistentVolumeClaim",
        "answers-checkpoints",
        "ProvisioningFailed",
        "storageclass.storage.k8s.io \"standard-rwx\" not found",
    )];
    all.push(unbound);
    let mut attached = on_a_node(
        container(
            "wait-for-checkpoint",
            json!({ "waiting": { "reason": "PodInitializing" } }),
        ),
        initializing(),
    );
    attached.there.events = vec![of_pod(
        "FailedAttachVolume",
        "Multi-Attach error for volume \"pvc-0b7c\" Volume is already exclusively attached to one node and can't be attached to another",
    )];
    all.push(attached);
    // The same warning once a container ran, or an image was pulled after it:
    // the volume came.
    let mut attached = reads_the_model(60);
    attached.there.pods[0].status.as_mut().unwrap().phase = Some("Pending".into());
    attached.there.events = vec![of_pod("FailedMount", "MountVolume.SetUp failed")];
    all.push(attached);
    // The files that the fetch had put there.
    let since = json!({ "running": { "startedAt": ago(900) } });
    all.push(on_a_node(
        container("wait-for-checkpoint", since),
        initializing(),
    ));

    // Its image: on its way, and refused
    // (pkg/kubelet/images/image_manager.go).
    let mut pulls = on_a_node(found_its_files(), initializing());
    pulls.there.events = vec![of_pod(
        "Pulling",
        "Pulling image \"ghcr.io/llm-d/llm-d-cuda:v0.9.0\"",
    )];
    all.push(pulls);
    let image = "ghcr.io/llm-d/llm-d-cuda:v0.9.0";
    let refused = json!({ "waiting": { "reason": "ErrImagePull", "message": format!("failed to pull and unpack image \"{image}\": failed to resolve reference \"{image}\": failed to authorize: failed to fetch anonymous token: unexpected status: 403 Forbidden") } });
    all.push(on_a_node(found_its_files(), container("main", refused)));

    // Its node put its pod away, and the next one is there.
    all.push(put_away(
        &[(600, "Evicted", LOW_ON_DISK)],
        reads_the_model(60),
    ));
    all.push(put_away(&[(600, REFUSED, NO_GPU)], has_its_node()));

    // It had come up before it ended, and does that again and again. It ended
    // once while it started, and has started and does not answer yet.
    for times in [2, 3] {
        all.push(ended(
            times,
            "Error",
            "(APIServer pid=1) INFO:     Application startup complete.\n(APIServer pid=1) KeyError: 'x'\n",
        ));
    }
    all.push(ended(
        1,
        "Error",
        &log("RuntimeError: NCCL error: unhandled system error"),
    ));
    let mut started = container("main", json!({ "running": { "startedAt": ago(4000) } }));
    started["started"] = json!(true);
    all.push(on_a_node(found_its_files(), started));

    // What is not the server's.
    let mut router = with_pod(is(true));
    router.there.pods[1] = beside(&format!("{name}-router"), "tenir-models-growth", is(false));
    all.push(router);
    let mut door = with_pod(is(true));
    door.door = Some(vec![beside("door", "tenir-models", is(false))]);
    all.push(door);
    let mut unsaid = with_pod(is(true));
    unsaid.kserve = kserve("Ready", "HTTPRoutesNotReady", "waiting");
    all.push(unsaid.clone());
    for pod in &mut unsaid.there.pods {
        let conditions = pod.status.as_mut().unwrap().conditions.as_mut().unwrap();
        conditions[1].last_transition_time = serde_json::from_value(json!(ago(1210))).unwrap();
    }
    all.push(unsaid);
    all
}

/// The kubelet's reason and message for a pod that its node puts out
/// (pkg/kubelet/eviction/helpers.go:46), and for one whose GPU the plugin does
/// not give (pkg/kubelet/cm/devicemanager/manager.go:666, and kubelet.go:2402).
const LOW_ON_DISK: &str = "The node was low on resource: ephemeral-storage. Threshold quantity: 10Gi, available: 8Gi. Container storage-initializer was using 131Gi, request is 0, has larger consumption of ephemeral-storage. ";
const REFUSED: &str = "UnexpectedAdmissionError";
const NO_GPU: &str = "Pod was rejected: Allocate failed due to requested number of devices unavailable for nvidia.com/gpu. Requested: 1, Available: 0, which is unexpected";

/// `now` with the pods that failed before it, each since so many seconds, with
/// its reason and its message.
fn put_away(before: &[(i64, &str, &str)], mut now: Shown) -> Shown {
    now.there.pods[0].metadata.creation_timestamp = serde_json::from_value(json!(ago(60))).unwrap();
    for (i, (since, reason, message)) in before.iter().enumerate() {
        let mut pod = server(json!({ "phase": "Failed", "reason": reason, "message": message }));
        pod.metadata.name = Some(format!("{}-kserve-{HASH}-{i}", name()));
        pod.metadata.creation_timestamp = serde_json::from_value(json!(ago(*since))).unwrap();
        pod.spec.as_mut().unwrap().node_name = Some("gpu-1".into());
        now.there.pods.push(pod);
    }
    now
}

/// One line for each cause, which says whose turn it is. No two that may follow
/// each other read the same, a keeper that starts again says the same, and none
/// of them stops the server.
#[tokio::test(flavor = "multi_thread")]
async fn each_cause_says_whose_turn_it_is() {
    let mut world = World::of(&starting());
    let mut said: Vec<String> = Vec::new();
    for shown in waits() {
        world.on.shows("answers", shown);
        let says = world.says().await;
        assert!(!said.contains(&says), "{says}");
        said.push(says);
    }
    world.starts_again();
    assert_eq!(&world.says().await, said.last().unwrap());
    let said = said.join("\n\n");
    for word in [
        "CrashLoop",
        "FailedScheduling",
        "ErrImage",
        "Insufficient cpu",
    ] {
        assert!(!said.contains(word), "{said}");
    }
    assert!(world.titles().await.is_empty());
    assert!(!world.is_stopped().await);
    insta::assert_snapshot!(said);
}

/// Where the charter keeps no files in volumes, the server's own container
/// fetches them. That is said as fetching, however long it takes.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_fetches_its_files_says_so() {
    let record = record(false, |charter| {
        charter.replace("storageClass: standard-rwx, ", "")
    });
    let record = ready(&record);
    let world = World::of(&placing(&record, vec![proving("answers", &record)]));
    let mut said = Vec::new();
    let mut none =
        unplaced("0/2 nodes are available: 2 node(s) didn't match Pod's node affinity/selector.");
    none.nodes = Some(Vec::new());
    world.on.shows("answers", none);
    said.push(world.says().await);
    let since = json!({ "running": { "startedAt": ago(5 * 3600) } });
    let fetches = on_a_node(container("storage-initializer", since), initializing());
    world.on.shows("answers", fetches);
    said.push(world.says().await);
    let done = json!({ "terminated": { "exitCode": 0, "reason": "Completed" } });
    let runs = container("main", json!({ "running": { "startedAt": ago(60) } }));
    world.on.shows(
        "answers",
        on_a_node(container("storage-initializer", done), runs),
    );
    said.push(world.says().await);
    // The fetch ended, however often, a moment ago: only what it says decides
    // who acts, and nothing stops the server.
    for (times, hub) in [
        (
            40,
            "An error happened while trying to locate the files on the Hub",
        ),
        (
            3,
            "Cannot access gated repo for url https://huggingface.co/x.",
        ),
        (3, "Invalid credentials in Authorization header"),
        (3, "Repository Not Found for url: https://huggingface.co/x."),
        (3, "Revision Not Found for url: https://huggingface.co/x."),
        (3, "Access to this resource is disabled."),
        (3, "OSError: [Errno 28] No space left on device"),
    ] {
        world.on.shows("answers", fetch_ended(times, (90, 60), hub));
        said.push(world.says().await);
    }
    // One that got on for an hour, and then ended, has an hour from there.
    world.on.shows("answers", fetch_ended(2, (9000, 1800), ""));
    world.says().await;
    assert!(world.titles().await.is_empty(), "{said:#?}");
    insta::assert_snapshot!(said.join("\n\n"));
}

/// The fetch in the server's pod ended so often, last with the answer `hub`;
/// that run began and ended so many seconds ago.
fn fetch_ended(times: u32, (began, finished): (i64, i64), hub: &str) -> Shown {
    let mut first = container(
        "storage-initializer",
        json!({ "waiting": { "reason": "CrashLoopBackOff", "message": "back-off" } }),
    );
    first["restartCount"] = json!(times - 1);
    first["lastState"] = json!({ "terminated": {
        "exitCode": 1, "reason": "Error", "startedAt": ago(began), "finishedAt": ago(finished),
    } });
    let mut shown = on_a_node(first, initializing());
    // python/storage/kserve_storage/storage_errors.py:43
    shown.log = Some(format!(
        "2026-12-24 11:12:13.123 1 storage.initializer ERROR [storage_errors.py:raise_storage_error():43] HuggingFace error for hf://Qwen/Qwen3-8B: 404 Client Error.\n\n{hub}\nRuntimeError: Failed to connect to HuggingFace endpoint 'Qwen/Qwen3-8B'.\n"
    ));
    shown
}

/// A fetch in the pod holds its GPUs, so it is given up once it has failed for
/// an hour, or took twelve in one run. Another try downloads everything again.
#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_that_fails_for_an_hour_is_stopped() {
    let record = record(false, |charter| {
        charter.replace("storageClass: standard-rwx, ", "")
    });
    let record = ready(&record);
    let world = World::of(&placing(&record, vec![proving("answers", &record)]));
    world.hold("platform/lab/platform.yaml", Gate::Pending);
    let since = json!({ "running": { "startedAt": ago(12 * 3600 + 60) } });
    let whole = on_a_node(container("storage-initializer", since), initializing());
    let runs_again = |ended: (i64, i64)| {
        let mut again = fetch_ended(10, ended, "An error happened");
        let status = again.there.pods[0].status.as_mut().unwrap();
        let first = &mut status.init_container_statuses.as_mut().unwrap()[0];
        first.state =
            serde_json::from_value(json!({ "running": { "startedAt": ago(20) } })).unwrap();
        first.started = Some(true);
        again
    };
    // It has failed for less than an hour, and runs again for a moment: it
    // fails still.
    world
        .on
        .shows("answers", fetch_ended(8, (3000, 2990), "An error happened"));
    world.says().await;
    world.on.shows("answers", runs_again((90, 60)));
    let says = world.says().await;
    assert!(says.contains("do not come from Hugging Face"), "{says}");
    assert!(world.titles().await.is_empty(), "{says}");
    // Its memory was too little, whatever it wrote before.
    let mut killed = fetch_ended(9, (3700, 3690), "An error happened");
    let status = killed.there.pods[0].status.as_mut().unwrap();
    let first = &mut status.init_container_statuses.as_mut().unwrap()[0];
    let last = first.last_state.as_mut().unwrap().terminated.as_mut();
    last.unwrap().reason = Some("OOMKilled".into());
    let mut said = Vec::new();
    for shown in [
        whole,
        fetch_ended(9, (3700, 3690), "An error happened"),
        fetch_ended(
            9,
            (3700, 3690),
            "Cannot access gated repo for url https://x.",
        ),
        fetch_ended(9, (3700, 3690), "Revision Not Found for url: https://x."),
        killed,
    ] {
        world.on.shows("answers", shown);
        world.says().await;
        said.push(world.asks().await);
        let opened = world.open().await[0].change.clone();
        // It is running again for a moment, and has not got on by that.
        world.on.shows("answers", runs_again((90, 60)));
        world.says().await;
        assert_eq!(world.open().await[0].change, opened);
        // It gets on: the change goes.
        let since = json!({ "running": { "startedAt": ago(400) } });
        world.on.shows(
            "answers",
            on_a_node(container("storage-initializer", since), initializing()),
        );
        world.says().await;
        assert!(world.titles().await.is_empty());
    }
    insta::assert_snapshot!(said.join("\n\n"));
}

/// A node that puts the pod out, or a plugin that gives it no GPU, ends a start
/// like any other: three times for one reason, over ten minutes. What came
/// before the server was up, or before the charter gave it something else,
/// does not count.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_whose_pods_are_put_away_is_stopped() {
    let world = World::of(&starting());
    world.hold("platform/lab/platform.yaml", Gate::Pending);
    let disk = |since| (since, "Evicted", LOW_ON_DISK);
    let gpu = |since| (since, REFUSED, NO_GPU);
    let now = || reads_the_model(30);
    let pulls = json!({ "waiting": { "reason": "PodInitializing" } });
    // Each was put out ten minutes after it was made, and the next one was made
    // `made` seconds ago, and runs since `runs`.
    let since = |made: i64, runs: i64| {
        let before = [disk(made + 1800), disk(made + 1200), disk(made + 600)];
        let mut shown = put_away(&before, reads_the_model(runs));
        shown.there.pods[0].metadata.creation_timestamp =
            serde_json::from_value(json!(ago(made))).unwrap();
        shown
    };
    let mut was_up = put_away(&[disk(9000), disk(8000), disk(7000)], now());
    // The pod that is there was up until a moment ago.
    let up = was_up.there.pods[0].status.as_mut().unwrap();
    up.start_time = serde_json::from_value(json!(ago(6000))).unwrap();
    up.conditions.as_mut().unwrap()[1].last_transition_time =
        serde_json::from_value(json!(ago(50))).unwrap();
    let mut other = put_away(&[disk(9000), disk(8000), disk(7000)], now());
    let labels = other.there.pods[0].metadata.labels.as_mut().unwrap();
    labels.insert("pod-template-hash".into(), "7d4b9c".into());
    for (case, shown) in [
        ("twice", put_away(&[disk(9000), disk(8000)], now())),
        // As a plugin that starts again does.
        ("in seconds", put_away(&[gpu(70), gpu(69), gpu(68)], now())),
        (
            "for other reasons",
            put_away(&[disk(9000), disk(8000), gpu(7000)], now()),
        ),
        // It has its GPU by now, however long that took.
        (
            "it runs after a hiccup",
            put_away(&[gpu(670), gpu(669), gpu(668)], reads_the_model(660)),
        ),
        (
            "it still runs",
            put_away(&[gpu(3010), gpu(3009), gpu(3008)], reads_the_model(3000)),
        ),
        (
            "it has its GPU",
            put_away(
                &[gpu(9000), gpu(8000), gpu(7000)],
                on_a_node(container("wait-for-checkpoint", pulls), initializing()),
            ),
        ),
        ("it runs for longer than they did", since(3200, 700)),
        ("it was up", was_up),
        ("the charter changed", other),
    ] {
        world.on.shows("answers", shown);
        let says = world.says().await;
        assert!(world.titles().await.is_empty(), "{case}: {says}");
    }
    let mut said = Vec::new();
    for shown in [
        put_away(&[disk(9000), disk(8000), disk(7000)], now()),
        // They ran before they were put out, so the next one that runs tells
        // nothing yet.
        since(550, 500),
        // Eleven minutes, and none that runs.
        put_away(&[gpu(760), gpu(430), gpu(90)], has_its_node()),
    ] {
        world.on.shows("answers", shown);
        world.says().await;
        said.push(world.asks().await);
        world.on.shows("answers", now());
        world.says().await;
        assert!(world.titles().await.is_empty());
    }
    insta::assert_snapshot!(said.join("\n\n"));
}

/// The server's own time is an hour, from when its container started. What ops
/// cure uses none of it, and a server that came up once is no slow one.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_server_that_cannot_come_up_is_stopped() {
    let mut world = World::of(&starting());
    world.hold("platform/lab/platform.yaml", Gate::Pending);
    let stays = async |shown: Shown| {
        world.on.shows("answers", shown);
        let says = world.says().await;
        assert!(world.titles().await.is_empty(), "{says}");
    };
    // Five hours without a node, and nearly an hour of reading.
    let mut taken = unplaced(TAKEN);
    taken.there.pods[0].metadata.creation_timestamp =
        serde_json::from_value(json!(ago(5 * 3600))).unwrap();
    stays(taken).await;
    stays(reads_the_model(57 * 60)).await;
    // The last tenant of a GPU may still be leaving it, and any other end may
    // pass.
    stays(ended(1, "Error", &log(TOO_LARGE))).await;
    stays(ended(1, "OOMKilled", "")).await;
    // The second end, and the first for this cause.
    stays(ended(2, "Error", &log(TOO_LARGE))).await;
    stays(ended(2, "Error", &log("RuntimeError: NCCL error"))).await;
    // It had come up, by its log or by its hours, however often it ended.
    let log_of_one_up = "INFO:     Application startup complete.\nKeyError: 'x'";
    stays(ended(9, "Error", log_of_one_up)).await;
    let mut long = ended(9, "Error", &log("KeyError: 'x'"));
    let status = long.there.pods[0].status.as_mut().unwrap();
    let last = status.container_statuses.as_mut().unwrap()[0]
        .last_state
        .as_mut();
    last.unwrap().terminated.as_mut().unwrap().started_at =
        serde_json::from_value(json!(ago(9000))).unwrap();
    stays(long).await;
    // It was up until half an hour ago, and then until more than one.
    let was_up = |until: i64| {
        let mut shown = ended(9, "Error", &log("KeyError: 'x'"));
        let status = shown.there.pods[0].status.as_mut().unwrap();
        status.start_time = serde_json::from_value(json!(ago(20_000))).unwrap();
        status.conditions.as_mut().unwrap()[1].last_transition_time =
            serde_json::from_value(json!(ago(until))).unwrap();
        shown
    };
    stays(was_up(1800)).await;
    // The hour is the cluster's, where the keeper's clock is ahead of it.
    let mut ahead = reads_the_model(59 * 60);
    let mut probe = of_pod("Unhealthy", "Startup probe failed: connection refused");
    probe.last_timestamp = serde_json::from_value(json!(ago(20 * 60))).unwrap();
    ahead.there.events = vec![probe];
    stays(ahead).await;
    // Up for hours, and not ready for a moment.
    let mut up = container("main", json!({ "running": { "startedAt": ago(3 * 3600) } }));
    up["started"] = json!(true);
    up["lastState"] = json!({ "terminated": { "exitCode": 1, "reason": "Error" } });
    up["restartCount"] = json!(4);
    stays(on_a_node(found_its_files(), up)).await;

    // The kubelet started it again after the hour
    // (pkg/kubelet/kuberuntime/kuberuntime_manager.go:1157).
    let mut again = ended(1, "Error", "");
    again.there.events = vec![of_pod(
        "Killing",
        "Container main failed startup probe, will be restarted",
    )];
    let missing = "FileNotFoundError: Weight files referenced in index but missing: {'/mnt/models/model-00002-of-00005.safetensors'}";
    let mut said = Vec::new();
    for shown in [
        reads_the_model(59 * 60),
        again,
        was_up(3700),
        ended(2, "Error", &log("RuntimeError: No CUDA GPUs are available")),
        ended(1, "Error", &log(UNKNOWN_ARCHITECTURE)),
        ended(2, "Error", &log(TOO_LARGE)),
        ended(2, "Error", &log(missing)),
        ended(2, "OOMKilled", ""),
        // A token that the server printed is not repeated.
        ended(
            3,
            "Error",
            &log("OSError: 401 for https://avery:s3cr3tpassw0rd@huggingface.co/x"),
        ),
    ] {
        // What it saw of an earlier end would count as another cause.
        world.starts_again();
        world.on.shows("answers", shown);
        said.push(world.says().await);
        assert_eq!(world.open().await.len(), 1);
    }
    let said = said.join("\n\n");
    assert!(!said.contains("s3cr3tpassw0rd"), "{said}");
    insta::assert_snapshot!(said);

    // It came up after all: the change goes, and nobody is asked.
    world.on.has().insert("answers".into(), Server::Ready);
    world.says().await;
    assert!(world.titles().await.is_empty());
    assert!(world.decisions().await.is_empty());
}

/// The whole way of a server that does not come up, with the keeper stopped at
/// each point: its GPUs are given back, its team is asked once, a second try is
/// told from the first, and `leave` holds until the team takes it back.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_does_not_come_up_is_stopped_and_its_team_asked_once() {
    let mut world = World::of(&starting());
    let before = world.placed("answers").await.unwrap();
    assert_eq!(world.runs().await.len(), 2);
    let first = format!("start-growth-{}-1", name());
    let second = format!("start-growth-{}-2", name());
    let mut said = Vec::new();

    // One change stops it and asks. Main moves on meanwhile, and what the team
    // reads there stays.
    world.hold("platform/lab/platform.yaml", Gate::Pending);
    world
        .on
        .shows("answers", ended(2, "Error", &log(TOO_LARGE)));
    let (status, _) = world.tick("answers").await;
    assert!(matches!(status, Status::Opened { .. }), "{status:?}");
    said.push(world.says().await);
    let body = world.open().await[0].clone();
    world.starts_again();
    let charter = String::from_utf8(world.main().await.files[CHARTER].clone()).unwrap();
    world.commit(&text(CHARTER, format!("# Aside.\n{charter}")), "Aside");
    world.goes_on(3).await;
    assert_eq!(world.open().await.len(), 1);
    assert_eq!(world.open().await[0].change, body.change);
    world.lets_go();
    world.goes_on(3).await;
    assert!(world.is_stopped().await);
    assert!(world.runs().await.is_empty(), "{:?}", world.runs().await);
    let mut stopped = world.placed("answers").await.unwrap();
    stopped.stopped = false;
    assert_eq!(stopped, before, "nothing else of it moved");

    // The question stands, whatever is left on the cluster, and is asked once.
    let asked = world.decisions().await;
    assert_eq!(asked.keys().collect::<Vec<_>>(), [&first]);
    assert_eq!(asked[&first].owner.to_string(), "team growth");
    said.push(world.says().await);
    world.starts_again();
    assert_eq!(&world.says().await, said.last().unwrap());
    world.on.goes("answers");
    let (status, now) = world.tick("answers").await;
    assert!(matches!(status, Status::Idle { .. }), "{status:?}");
    assert_eq!(&now, said.last().unwrap());

    // The team wants another try, which waits until the last one is gone.
    world
        .on
        .shows("answers", ended(2, "Error", &log(TOO_LARGE)));
    world.answers(&first, "retry").await;
    said.push(world.says().await);
    world.starts_again();
    world.says().await;
    assert!(world.titles().await.is_empty());
    world.on.goes("answers");
    world.hold("platform/lab/platform.yaml", Gate::Pending);
    world.says().await;
    said.push(world.says().await);
    world.starts_again();
    world.lets_go();
    // Neither change asks ops for anything.
    world.goes_on_alone(2).await;
    assert_eq!(world.placed("answers").await.unwrap(), before);
    assert_eq!(world.runs().await.len(), 2);

    // The second try ends too: another question, of the same version.
    world
        .on
        .shows("answers", ended(2, "Error", &log(TOO_LARGE)));
    world.goes_on_alone(3).await;
    assert!(world.is_stopped().await);
    let asked = world.decisions().await;
    assert_eq!(asked.keys().collect::<Vec<_>>(), [&first, &second]);
    world.on.goes("answers");
    world.answers(&second, "leave").await;
    said.push(world.says().await);
    world.starts_again();
    world.goes_on(2).await;
    assert!(world.is_stopped().await);
    assert!(world.titles().await.is_empty());

    // The team takes that back.
    let gone = Files::from([(format!("decisions/{second}.yaml"), None)]);
    world.commit(&gone, "Take it back");
    world.goes_on(3).await;
    assert!(!world.is_stopped().await);
    assert_eq!(world.decisions().await.len(), 1);
    insta::assert_snapshot!(said.join("\n\n"));
}

/// The model's file answers the question too: with other settings the model is
/// placed anew, and without the file it goes. The question is withdrawn in the
/// same change.
#[tokio::test(flavor = "multi_thread")]
async fn a_changed_file_answers_the_question() {
    let stopped = async || {
        let world = World::of(&starting());
        world
            .on
            .shows("answers", ended(1, "Error", &log(UNKNOWN_ARCHITECTURE)));
        world.goes_on_alone(3).await;
        assert!(world.is_stopped().await);
        world.on.goes("answers");
        world
    };
    let withdrawn = async |world: &World| {
        let decisions = world.decisions().await;
        let withdrawn = decisions.values().next().unwrap().withdrawn.clone();
        assert_eq!(decisions.len(), 1);
        withdrawn.map(|w| w.why)
    };

    // Another caller moves nothing of the server, which stays stopped.
    let mut world = stopped().await;
    let asks = world.says().await;
    let caller = model("answers").replace("[\"pod:helpdesk/web\"]", "[\"pod:helpdesk/chat\"]");
    world.commit(&text(MODEL, caller), "Another caller");
    world.hold("platform/lab/platform.yaml", Gate::Pending);
    world.says().await;
    assert_eq!(
        world.says().await,
        "placed on lab: its server stays stopped, and Tenir writes what changed in its file into the platform in #2"
    );
    world.lets_go();
    world.goes_on(3).await;
    assert_eq!(world.says().await, asks);
    assert!(world.is_stopped().await);
    assert_eq!(withdrawn(&world).await, None);
    // A shorter prompt is another version, though the old one would hold it.
    let shorter = model("answers").replace("prompt: 2000", "prompt: 500");
    world.commit(&text(MODEL, shorter), "Shorter prompts");
    world.hold("platform/lab/platform.yaml", Gate::Pending);
    world.says().await;
    let says = world.says().await;
    assert_eq!(
        says,
        "accepted as changed: Tenir is placing it on lab again in #3"
    );
    assert_eq!(world.titles().await, ["Place growth/answers on lab"]);
    world.starts_again();
    world.lets_go();
    world.goes_on(3).await;
    let placed = world.placed("answers").await.unwrap();
    assert!(!placed.stopped);
    assert_eq!(placed.versions[0].phase, ModelPhase::Fetching);
    assert_eq!(
        withdrawn(&world).await.unwrap(),
        "The model's file has other settings now, and Tenir places it anew."
    );

    let world = stopped().await;
    world.commit(&Files::from([(MODEL.to_owned(), None)]), "It goes");
    world.goes_on(3).await;
    assert!(world.placed("answers").await.is_none());
    assert_eq!(
        withdrawn(&world).await.unwrap(),
        "The model is no longer accepted, and Tenir takes it off."
    );
}

/// One model that cannot start, and whose change waits for ops for good, holds
/// back no other model, no task, and no change of what models run on.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_cannot_start_holds_nothing_else_back() {
    let task = record(true, |charter| charter);
    let second = model("drafts").replace(SHOP, &SHOP.replace("Qwen3-8B", "Qwen3-4B"));
    let both = ready(&with(&task, &text(SECOND, second)));
    let world = World::of(&placing(&both, vec![proving("answers", &both)]));
    world
        .on
        .shows("answers", ended(1, "Error", &log(UNKNOWN_ARCHITECTURE)));
    world.tick("answers").await;
    let titles = world.titles().await;
    assert!(
        titles.iter().any(|t| t.starts_with("Stop the server")),
        "{titles:?}"
    );
    world.hold(
        "decisions/start-",
        Gate::Failed {
            summary: "it needs approval from ops".into(),
        },
    );
    world.goes_on(10).await;
    let main = world.main().await;
    let platform = &main.platforms[&lab()];
    assert!(!world.is_stopped().await);
    assert!(world.placed("drafts").await.is_some());
    assert_eq!(platform.workloads.len(), 1, "the task");
    let titles = world.titles().await;
    assert_eq!(titles.len(), 1, "{titles:?}");
}

/// Nor does it hold back a change of what models run on: Tenir's next release
/// brings another Prometheus while the model waits for ops, and while the
/// change that would stop it waits for its approval.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_cannot_start_holds_no_change_of_what_models_run_on() {
    for (case, shown) in [
        ("waits", unplaced(TAKEN)),
        ("ended", ended(1, "Error", &log(UNKNOWN_ARCHITECTURE))),
    ] {
        let mut world = World::of(&starting());
        world.on.shows("answers", shown);
        // The gate of this test has this release's packs alone.
        world.hold("platform/lab/", Gate::Passed);
        world.hold(
            "decisions/start-",
            Gate::Failed {
                summary: "it needs approval from ops".into(),
            },
        );
        world.says().await;
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/prometheus/pack.yaml");
        let packs = packs();
        let version = packs.get("prometheus").unwrap().pin.version().to_owned();
        let next = std::fs::read_to_string(file).unwrap();
        let next = next.replacen(&version, "v99.0.0", 1);
        world.moves_to(Index::builtin_with([("prometheus/pack.yaml".to_owned(), next)]).unwrap());
        world.goes_on(12).await;
        let platform = &world.main().await.platforms[&lab()];
        let prometheus = platform.component("prometheus").unwrap();
        assert_eq!(prometheus.version, "v99.0.0", "{case}");
        assert!(prometheus.change.is_none(), "{case}");
        let titles = world.titles().await;
        assert_eq!(titles.len(), usize::from(case == "ended"), "{titles:?}");
        assert!(!world.is_stopped().await, "{case}");
    }
}

/// A model that answers its callers is never stopped, whatever its pods say.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_serves_is_never_stopped() {
    let record = ready(&record(false, |charter| charter));
    let mut serves = proving("answers", &record);
    serves.versions[0].phase = ModelPhase::Serving;
    serves.versions[0].weight = 100;
    let world = World::of(&placing(&record, vec![serves.clone()]));
    world
        .on
        .shows("answers", ended(5, "Error", &log(UNKNOWN_ARCHITECTURE)));
    let says = world.says().await;
    world.goes_on(2).await;
    assert!(
        says.starts_with("it is open to its callers on lab"),
        "{says}"
    );
    assert!(world.titles().await.is_empty());
    // Nor can the record say so.
    serves.stopped = true;
    let mut platform = record.platforms[&lab()].clone();
    platform.models = vec![serves];
    let file = serde_saphyr::to_string(&platform).unwrap();
    let mut files = record.files.clone();
    files.insert("platform/lab/platform.yaml".into(), file.into_bytes());
    let (_, errors) = Snapshot::from_files(files);
    let errors: Vec<_> = errors.iter().map(ToString::to_string).collect();
    assert!(
        errors
            .iter()
            .any(|e| e.contains("only a model whose every version is proving can be stopped")),
        "{errors:?}"
    );
}

/// Of a version that serves and one on trial beside it, neither is stopped when
/// the second does not come up: `stopped` would take away the first too.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_serves_keeps_the_one_beside_it_from_being_stopped() {
    let record = ready(&record(false, |charter| charter));
    let mut both = proving("answers", &record);
    let mut serves = both.versions[0].clone();
    serves.max_model_len = 4096;
    serves.id = serves.computed_id();
    serves.phase = ModelPhase::Serving;
    serves.weight = 100;
    both.versions.insert(0, serves);
    let world = World::of(&placing(&record, vec![both]));
    world
        .on
        .shows("answers", ended(5, "Error", &log(UNKNOWN_ARCHITECTURE)));
    let says = world.says().await;
    assert!(
        says.starts_with("it is open to its callers on lab"),
        "{says}"
    );
    world.goes_on(2).await;
    assert!(world.titles().await.is_empty());
    assert!(!world.is_stopped().await);
}

/// A tick that cannot read the server knows nothing new of it, so the change
/// that stops it stays as people approved it, and is not merged by that tick.
#[tokio::test(flavor = "multi_thread")]
async fn a_tick_that_cannot_read_holds_an_open_stop() {
    let world = World::of(&starting());
    world.hold("platform/lab/platform.yaml", Gate::Pending);
    let ends = || ended(3, "Error", &log(TOO_LARGE));
    world.on.shows("answers", ends());
    world.says().await;
    let opened = world.open().await[0].clone();
    world.keeper.host.approve(&opened.change, "avery").unwrap();
    world.lets_go();
    let mut half = ended(1, "Error", "");
    half.unread = true;
    for unread in [
        Server::Refused("pods is forbidden".into()),
        Server::Starting(Box::new(half)),
    ] {
        world.on.has().insert("answers".into(), unread);
        world.goes_on_alone(2).await;
        let open = world.open().await;
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].change, opened.change);
        assert_eq!(open[0].head, opened.head);
        assert_eq!(open[0].approvals.len(), 1);
        assert!(!world.is_stopped().await);
    }
    world.on.shows("answers", ends());
    world.goes_on_alone(1).await;
    assert!(world.is_stopped().await);
}

/// What the team left stopped stays so until it changes something itself: no
/// change of the charter and no other model's leaving starts it, though Tenir
/// would choose another GPU for the same file by then. An open question is not
/// withdrawn by either.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_team_starts_a_stopped_model_again() {
    let l4 = "allocation: { gpus: { nvidia-h100-80gb: 1, nvidia-l4: 4 } }";
    let file = model("answers").replace("allocation: { gpus: { nvidia-h100-80gb: 1 } }", l4);
    let base = with(
        &record(false, |charter| charter),
        &text(MODEL, file.clone()),
    );
    let second = model("drafts").replace(SHOP, &SHOP.replace("Qwen3-8B", "Qwen3-4B"));
    let both = ready(&with(&base, &text(SECOND, second)));
    let models = vec![proving("answers", &both), proving("drafts", &both)];
    let world = World::of(&placing(&both, models));
    world.on.has().insert("drafts".into(), Server::Ready);
    world
        .on
        .shows("answers", ended(2, "Error", &log(TOO_LARGE)));
    world.goes_on(3).await;
    assert!(world.is_stopped().await);
    world.on.goes("answers");
    let first = format!("start-growth-{}-1", name());

    let stays = async |what: &str| {
        let before = world.placed("answers").await.unwrap();
        world.goes_on(3).await;
        assert_eq!(world.placed("answers").await.unwrap(), before, "{what}");
        let asked = world.decisions().await;
        assert_eq!(asked.len(), 1, "{what}");
        assert_eq!(asked[&first].withdrawn, None, "{what}");
    };
    let charter = async |edit: &dyn Fn(String) -> String| {
        let file = String::from_utf8(world.main().await.files[CHARTER].clone()).unwrap();
        let edited = edit(file.clone());
        assert_ne!(file, edited);
        world.commit(&text(CHARTER, edited), "Ops change the charter");
    };
    // Another memory of the GPU, by which Tenir chooses among the types.
    charter(&|c| c.replacen("memory: 80Gi", "memory: 20Gi", 1)).await;
    stays("the charter changed while the team is asked").await;
    world.answers(&first, "leave").await;
    stays("the team left it").await;
    charter(&|c| c.replacen("memory: 20Gi", "memory: 80Gi", 1)).await;
    stays("the charter changed").await;
    world.commit(&Files::from([(SECOND.to_owned(), None)]), "It goes");
    stays("another model left").await;
    // The team lets it hold more: that is its own change.
    let more = file.replace("nvidia-l4: 4", "nvidia-l4: 3");
    world.commit(&text(MODEL, more), "Fewer of the small ones");
    world.goes_on(3).await;
    assert!(!world.is_stopped().await);
}

/// The model server that does not know a model does not know it the next time,
/// so no `retry` is offered: `wait` starts it once a release brings another.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_its_server_does_not_know_waits_for_another_server() {
    let mut world = World::of(&starting());
    world
        .on
        .shows("answers", ended(1, "Error", &log(UNKNOWN_ARCHITECTURE)));
    world.goes_on_alone(3).await;
    assert!(world.is_stopped().await);
    world.on.goes("answers");
    let first = format!("start-growth-{}-1", name());
    let options = &world.decisions().await[&first].options;
    let options: Vec<&str> = options.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(options, ["wait", "leave"]);
    let mut said = vec![world.says().await];
    world.answers(&first, "wait").await;
    said.push(world.says().await);
    world.goes_on(2).await;
    assert!(world.is_stopped().await);

    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/kserve/pack.yaml");
    let pack = std::fs::read_to_string(file).unwrap();
    let next = pack.replace("094fb7bc", "194fb7bc");
    assert_ne!(pack, next);
    // The gate of this test has this release's packs alone.
    world.hold("platform/lab/", Gate::Passed);
    world.moves_to(Index::builtin_with([("kserve/pack.yaml".to_owned(), next)]).unwrap());
    world.goes_on(6).await;
    assert!(!world.is_stopped().await);
    insta::assert_snapshot!(said.join("\n\n"));
}

/// The stop of a server goes only once the new placement is there: a model
/// whose file moved on keeps it while that placement is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_goes_only_for_a_placement_that_comes() {
    let world = World::of(&starting());
    world.hold("platform/lab/platform.yaml", Gate::Pending);
    world
        .on
        .shows("answers", ended(2, "Error", &log(TOO_LARGE)));
    world.says().await;
    let stop = world.open().await[0].change.clone();
    let shorter = model("answers").replace("prompt: 2000", "prompt: 500");
    world.commit(&text(MODEL, shorter), "Shorter prompts");
    world.goes_on_alone(2).await;
    let open = world.open().await;
    assert_eq!(open.len(), 2, "{open:#?}");
    // The placement is closed: the stop goes on, and the model is placed by its
    // file from there.
    let place = open.iter().find(|c| c.change != stop).unwrap();
    world.keeper.host.close(&place.change).unwrap();
    world.lets_go();
    world.goes_on_alone(3).await;
    assert!(world.is_stopped().await);
    let says = world.says().await;
    assert!(says.contains("was closed without a merge"), "{says}");
    world.keeper.host.reopen(&place.change).unwrap();
    world.on.goes("answers");
    world.goes_on_alone(3).await;
    let placed = world.placed("answers").await.unwrap();
    assert!(!placed.stopped);
    assert_eq!(placed.versions[0].max_model_len, 1024);
}
