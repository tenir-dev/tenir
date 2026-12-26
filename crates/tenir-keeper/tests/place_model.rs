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
use tenir_githost::gate_run::GateRun;
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::{Identity, Workdir};
use tenir_githost::{ChangeStatus, Files, Gate, GitHost, State};
use tenir_keeper::adopt::Found as OnTheCluster;
use tenir_keeper::declare::Declaration;
use tenir_keeper::execute::{Checker, platform_files};
use tenir_keeper::for_models::ReadForModels;
use tenir_keeper::model::fetch::{Failed, Kind, Progress};
use tenir_keeper::model::on_cluster::{Answer, Fetches, OnCluster, Server, Shown};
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
    /// The API server does not say whether a node answers.
    nodes_unread: bool,
    ready: Vec<String>,
    /// What the API server says of a server that it does not let be read, and
    /// whether that is a refusal.
    unseen: Option<(bool, String)>,
    refuses: Option<String>,
    unread: bool,
    /// Every Job that was created, in order.
    started: Vec<String>,
    deleted: Vec<String>,
}

/// The time `seconds` ago, as the API server writes it.
fn ago(seconds: i64) -> k8s_openapi::apimachinery::pkg::apis::meta::v1::Time {
    let at = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(seconds);
    let at = at.round(jiff::Unit::Second).unwrap();
    serde_json::from_value(json!(at.to_string())).unwrap()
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

    /// The cluster deletes the Job's pod, and nothing says that it stopped.
    fn goes_away(&self, job: &str) {
        let mut there = self.has();
        let pod = there.pods.get_mut(&format!("{job}-0")).expect("the pod");
        pod.metadata.deletion_timestamp = Some(ago(5));
    }

    /// The Job was created `seconds` ago.
    fn is_old(&self, job: &str, seconds: i64) {
        let mut there = self.has();
        let job = there.jobs.get_mut(job).expect("the Job");
        job.metadata.creation_timestamp = Some(ago(seconds));
    }

    /// The Secret that the fetch reads its token from is not there, or has no
    /// token, as `message` says it.
    fn lacks(&self, job: &str, message: &str) {
        self.pod(
            job,
            "node-a",
            json!({ "phase": "Pending", "containerStatuses": [{
                "name": "fetch", "image": "x", "imageID": "", "ready": false, "restartCount": 0,
                "state": { "waiting": { "reason": "CreateContainerConfigError", "message": message } },
            }] }),
            "",
        );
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
                let mut job = job.clone();
                job.metadata.creation_timestamp = Some(ago(0));
                there.jobs.insert(name, job);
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
        let there = self.has();
        let answers = !there.silent.iter().any(|n| n == node);
        let unread = there.nodes_unread;
        Box::pin(async move {
            if unread {
                Err("503".to_owned())
            } else {
                Ok(Some(answers))
            }
        })
    }

    fn server<'a>(&'a self, _: &'a Name, name: &'a str, copies: u32) -> Answer<'a, Server> {
        assert_eq!(copies, 1, "as its entry says");
        let there = self.has();
        let ready = there.ready.iter().any(|r| name.starts_with(r.as_str()));
        let unseen = there.unseen.clone();
        Box::pin(async move {
            match unseen {
                Some((true, why)) => return Ok(Server::Refused(why)),
                Some((false, why)) => return Err(why),
                None => {}
            }
            Ok(if ready {
                Server::Ready
            } else {
                // KServe has it, and has made nothing yet.
                Server::Starting(Box::new(Shown {
                    kserve: Some(Vec::new()),
                    ..Shown::default()
                }))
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
            Said::Waiting | Said::Failed(_) => Gate::Failed {
                summary: report.to_text(),
            },
        }
    })
}

/// The title of the gate's check on GitHub, which is all that the status of a
/// pull request says there.
const TITLE: &str = "Not every change is allowed yet";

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
        .unwrap()
        .failing_as(TITLE);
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
        .unwrap()
        .failing_as(TITLE);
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

    /// Main moves on by something that no open change is about: the charter
    /// gets a comment.
    async fn aside(&self) {
        self.comment(CHARTER).await;
    }

    async fn comment(&self, path: &str) {
        let now = String::from_utf8(self.main().await.files[path].clone()).unwrap();
        self.commit(&text(path, format!("# Aside.\n{now}")), "Aside");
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

    /// The one open change whose title begins with `title`.
    async fn opened(&self, title: &str) -> ChangeStatus {
        let open = self.open().await;
        let found = open.iter().find(|c| c.title.starts_with(title));
        found.unwrap_or_else(|| panic!("{open:#?}")).clone()
    }

    fn approve_as(&self, change: &ChangeStatus, login: &str) {
        self.keeper.host.approve(&change.change, login).unwrap();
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
    // The pod ends a moment before its Job does.
    let ended = json!({ "phase": "Succeeded" });
    world.on.pod(FETCH, "node-a", ended, &progress.line());
    assert_eq!(&world.says().await, said.last().unwrap());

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
    assert!(matches!(status, Status::Materialising { .. }), "{status:?}");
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
    // The gate as it is: the team's first workload is for ops.
    world.lets_go();
    said.push(world.says().await);
    assert_eq!(
        world.open().await[0].gate,
        Gate::Failed {
            summary: TITLE.into()
        }
    );
    // Someone else's approval changes nothing.
    world.approve_as(&change, "alice");
    assert_eq!(world.says().await, said[1]);
    let summary = "tenir verify: failed: 1 of 3 changes are not allowed yet\n\
        author: tenir[bot]; approvals: none\n\nchanges:\n  \
        refused  model growth/answers placed on lab [allocation, undo revert]: \
        growth may hold 2 nvidia-h100-80gb and would hold 3. Ops give it more in the charter\n";
    world.hold(
        "platform/lab/models/",
        Gate::Failed {
            summary: summary.into(),
        },
    );
    said.push(world.says().await);
    insta::assert_snapshot!(said.join("\n"));
}

/// Where no verdict is coming, the status says why, of the model's own pull
/// request and of another change that the model waits for.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_whose_gate_never_ran_says_so() {
    let whole = ready(&record(true, |charter| charter));
    let mut platform = whole.platforms[&lab()].clone();
    platform.components.retain(|c| c.pack.as_str() != "ax");
    let packs = Index::builtin().unwrap();
    let files = platform_files(&whole, &lab(), &packs, &platform).unwrap();
    for (record, waits) in [
        (smallest(), "accepted: Tenir is placing it on lab in #1"),
        (
            with(&whole, &files),
            "accepted: Tenir places it on lab after #1",
        ),
    ] {
        let world = World::of(&record);
        world.hold("platform/lab/", Gate::Pending);
        let host = &world.keeper.host;
        host.gate_stands_still(Some(GateRun::NoRun));
        world.says().await;
        let says = world.says().await;
        let why = format!("{waits}, and GitHub started no run of the gate for it");
        assert!(says.starts_with(&why), "{says}");
        assert_eq!(says.matches("GitHub started").count(), 1, "{says}");
        assert!(!says.contains("has not passed yet"), "{says}");

        host.gate_stands_still(None);
        let says = world.says().await;
        assert!(says.starts_with(waits), "{says}");
        assert!(!says.contains("GitHub started"), "{says}");
    }
}

/// Without a class in the charter no Job fetches: the model is placed as
/// `proving` at once, and its server fetches for itself.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_volume_the_server_fetches_the_files_itself() {
    let mut world = World::of(&ready(&record(false, |charter| {
        charter.replace("storageClass: standard-rwx, ", "")
    })));
    world.until(Some(ModelPhase::Proving)).await;
    assert_eq!(
        world.says().await,
        "placed on lab: its server is starting, and fetches its files first"
    );
    assert!(world.placed("answers").await.unwrap().volume_size.is_none());
    assert!(world.on.started().is_empty());

    // One read that failed does not take a server that was ready back.
    world.on.has().ready.push("answers".into());
    let ready = world.says().await;
    world.on.has().unseen = Some((false, "503".into()));
    let mut said = vec![world.says().await];
    world.on.has().unseen = None;
    assert_eq!(world.says().await, ready);
    // The right to look comes with a sync. Past its time, ops read what to do.
    let why = "llminferenceservices.serving.kserve.io \"answers\" is forbidden: User \"system:serviceaccount:tenir-system:tenir-keeper\" cannot get resource";
    world.on.has().unseen = Some((true, why.into()));
    assert_eq!(world.says().await, said[0]);
    world.keeper.apply_within = Duration::ZERO;
    said.push(world.says().await);
    insta::assert_snapshot!(said.join("\n"), @r#"
    placed on lab: Tenir cannot see its server now, and asks again by itself
    placed on lab: Tenir cannot see its server, since the cluster does not let it. Ops look at whether Argo CD has applied `tenir-system`, which brings that right. The cluster says: `llminferenceservices.serving.kserve.io "answers" is forbidden: User "system:serviceaccount:tenir-system:tenir-keeper" cannot get resource`
    "#);
}

/// A fetch that failed says why and what comes next, and is started again by
/// itself: soon where a new try can work or ops can mend the cause, and seldom
/// where neither helps.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_fetch_says_why_and_is_tried_again() {
    let mut world = World::fetching().await;
    let mut said = Vec::new();
    let full = "the volume of the model's files has 1.2 GB left and is too small: 29.0 GB of the model's 29.5 GB are still to come; ask ops for more room on it, or choose a smaller version of the model";
    world.on.failed(FETCH, Kind::VolumeFull, full, 60);
    said.push(world.says().await);
    world.starts_again();
    world.says().await;
    assert_eq!(world.on.started(), [FETCH]);
    world.on.failed(FETCH, Kind::VolumeFull, full, 700);
    world.says().await;
    world.says().await;
    assert_eq!(world.on.started(), [FETCH, FETCH]);

    // No access and no volume changes this one, so it waits for an hour.
    let twice = "`model.safetensors` of `Qwen/Qwen3-8B` came twice with other content than Hugging Face lists for it: ask ops whether a proxy changes what is downloaded, or choose another version of the model";
    world.on.failed(FETCH, Kind::Mismatch, twice, 700);
    said.push(world.says().await);
    world.says().await;
    assert_eq!(world.on.started().len(), 2);
    world.on.failed(FETCH, Kind::Mismatch, twice, 3_700);
    world.says().await;
    world.says().await;
    assert_eq!(world.on.started().len(), 3);

    // Its time ran out, which leaves no pod to say why.
    world.on.over(FETCH, "DeadlineExceeded", 60);
    said.push(world.says().await);
    world.starts_again();
    world.says().await;
    assert_eq!(world.on.started().len(), 3);
    world.on.over(FETCH, "DeadlineExceeded", 700);
    world.says().await;
    world.says().await;
    assert_eq!(world.on.started().len(), 4);

    // A try failed, and the Job starts the next one by itself.
    let line = Failed {
        kind: Kind::NoAnswer,
        why: "Hugging Face gave no answer".into(),
    };
    let failed = json!({ "phase": "Failed" });
    world.on.pod(FETCH, "node-a", failed, &line.line());
    said.push(world.says().await);

    // Nobody can say why.
    world.on.has().pods.clear();
    world.on.over(FETCH, "BackoffLimitExceeded", 60);
    said.push(world.says().await);

    // By now the files ask for a sign-in, and the charter names a token.
    let why = "Qwen/Qwen3-8B asks for a sign-in.";
    world.on.failed(FETCH, Kind::TokenMissing, why, 5);
    said.push(world.says().await);
    world.says().await;
    assert_eq!(world.on.started().len(), 5);
    let job = world.on.has().jobs[FETCH].clone();
    let job = serde_json::to_value(job).unwrap();
    let env = &job["spec"]["template"]["spec"]["containers"][0]["env"];
    assert_eq!(env[0]["valueFrom"]["secretKeyRef"]["name"], "hf-token");

    // That Secret is not in the namespace, and then it lacks the key.
    for message in [
        "secret \"hf-token\" not found",
        "couldn't find key HF_TOKEN in Secret tenir-models-growth/hf-token",
    ] {
        world.on.lacks(FETCH, message);
        said.push(world.says().await);
    }
    // It waits as it is, and is made again long before its time runs out: that
    // would take its pod away, and the reason with it.
    world.on.is_old(FETCH, 3_000);
    world.says().await;
    assert_eq!(world.on.started().len(), 5);
    world.on.is_old(FETCH, 3_700);
    assert_eq!(&world.says().await, said.last().unwrap());
    assert_eq!(&world.says().await, said.last().unwrap());
    assert_eq!(world.on.started().len(), 6);
    assert_eq!(world.phase().await, Some(ModelPhase::Fetching));
    insta::assert_snapshot!(said.join("\n"));
}

/// A fetch that cannot start gives its place to the team's next model after a
/// few minutes, and comes again after it. A failed one waits for that too.
#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_that_cannot_start_does_not_hold_up_the_team_s_others() {
    const OTHER: &str = "drafts-fetch-9c925d64d727";
    let both = with(
        &record(false, |charter| charter),
        &text(SECOND, model("drafts")),
    );
    let mut world = World::of(&ready(&both));
    world.goes_on(10).await;
    assert_eq!(world.on.jobs(), [FETCH]);
    world.on.lacks(FETCH, "secret \"hf-token\" not found");
    world.on.is_old(FETCH, 200);
    world.says().await;
    assert_eq!(world.on.jobs(), [FETCH]);
    world.on.is_old(FETCH, 400);
    world.says().await;
    assert_eq!(world.on.jobs(), [OTHER]);
    let mut said = vec![world.says().await];
    world.starts_again();
    world.says().await;
    assert_eq!(world.on.jobs(), [OTHER]);

    // The keeper forgot why the first did not start, so it has its turn again.
    world.on.lacks(OTHER, "secret \"hf-token\" not found");
    world.on.is_old(OTHER, 400);
    world.says().await;
    world.says().await;
    assert_eq!(world.on.jobs(), [FETCH]);

    // It cannot start, and neither could the second: they do not take turns
    // every few minutes. The second is tried once the first is made again.
    world.on.lacks(FETCH, "secret \"hf-token\" not found");
    let started = world.on.started().len();
    world.on.is_old(FETCH, 3_000);
    world.says().await;
    world.says().await;
    assert_eq!(world.on.jobs(), [FETCH]);
    assert_eq!(world.on.started().len(), started);
    world.on.is_old(FETCH, 3_700);
    world.says().await;
    assert_eq!(world.on.jobs(), [OTHER]);
    world.on.lacks(OTHER, "secret \"hf-token\" not found");
    world.on.is_old(OTHER, 3_700);
    world.says().await;
    world.says().await;
    assert_eq!(world.on.jobs(), [FETCH]);

    // The first fails while the second has the place, and is not deleted, so
    // that its reason stays.
    world
        .on
        .failed(FETCH, Kind::NoAnswer, "Hugging Face gave no answer", 60);
    world.says().await;
    assert_eq!(world.on.jobs(), [FETCH, OTHER]);
    world
        .on
        .failed(FETCH, Kind::NoAnswer, "Hugging Face gave no answer", 700);
    said.push(world.says().await);
    assert_eq!(world.on.jobs(), [FETCH, OTHER]);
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
    // Its log cannot be read, or the cluster gives the pod up: either way the
    // fetch does not go on.
    let log = world.on.has().logs.remove(&format!("{FETCH}-0"));
    let lost = world.says().await;
    insta::assert_snapshot!(lost, @"placed on lab: the fetch of its files does not go on: its pod on the node `node-a` has not stopped, and that node does not answer. It goes on once the node is back, or once ops delete the node from the cluster");
    world
        .on
        .has()
        .logs
        .insert(format!("{FETCH}-0"), log.unwrap());
    world.on.goes_away(FETCH);
    assert_eq!(world.says().await, lost);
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
    // An answer that did not come says nothing of the node.
    world.on.has().nodes_unread = true;
    let unread = world.says().await;
    assert!(!unread.contains("does not answer"), "{unread}");
    assert!(unread.contains("does not say now whether"), "{unread}");
    assert_eq!(world.on.started(), [FETCH]);
    world.on.has().nodes_unread = false;
    world.on.has().silent.clear();
    world.says().await;
    assert_eq!(world.on.started(), [FETCH, FETCH]);
}

/// What a keeper that starts again still knows of such a pod: all of it while
/// the pod is in the cluster's list, and nothing once someone took it out of
/// there by force. The files are then safe by what the fetch itself does.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_forgets_only_a_pod_that_was_deleted_by_force() {
    let mut world = World::fetching().await;
    world.on.runs(FETCH, "node-a", "");
    world.on.has().silent.push("node-a".into());
    world.on.has().jobs.clear();
    world.starts_again();
    let says = world.says().await;
    assert!(says.contains("that node does not answer"), "{says}");
    assert_eq!(world.on.started(), [FETCH]);

    world.on.has().pods.clear();
    world.starts_again();
    world.says().await;
    assert_eq!(world.on.started(), [FETCH, FETCH]);
}

/// The cluster may refuse the Job for a moment, until Argo CD applied the
/// right to it. Past half an hour, ops read what is wrong.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_sync_brings_is_said_once_it_does_not_come() {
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
    world.keeper.apply_within = Duration::from_secs(1_800);
    let starts = world.says().await;
    assert_eq!(world.on.started(), [FETCH]);

    // The scheduler looks for a volume claim that comes with the same sync.
    let message = "0/1 nodes are available: persistentvolumeclaim \"answers-checkpoints\" not found. not found";
    let status = json!({ "phase": "Pending", "conditions": [{
        "type": "PodScheduled", "status": "False", "reason": "Unschedulable", "message": message,
    }] });
    world.on.pod(FETCH, "node-a", status, "");
    assert_eq!(world.says().await, starts);
    world.keeper.apply_within = Duration::ZERO;
    let late = world.says().await;
    insta::assert_snapshot!(late, @"placed on lab: the fetch of its files cannot start yet: the volume claim `answers-checkpoints` is not in the namespace `tenir-models-growth`. Ops look at whether Argo CD has applied `tenir-models`, which brings it");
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
    // One without a pod gives up its place after some minutes.
    while world.on.jobs().is_empty() {
        world.goes_on(1).await;
    }
    world.on.runs(FETCH, "node-a", "");
    world.goes_on(6).await;
    assert_eq!(world.on.jobs().len(), 1, "{:?}", world.on.jobs());
    let (_, waits) = world.tick("drafts").await;
    insta::assert_snapshot!(waits, @"placed on lab: its files are fetched after those of growth/answers: Tenir fetches one model of a team at a time");
    // The first one's pod still runs once its Job failed: it counts.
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
    let unread = world.says().await;
    insta::assert_snapshot!(unread, @"placed on lab: its files are being fetched. The cluster does not say now how far that is, and Tenir asks again by itself");
    assert!(world.open().await.is_empty());
    world.on.has().unread = false;

    // The change that is open by now stays open.
    world.hold("platform/lab/models/", Gate::Pending);
    world.says().await;
    let start = world.opened("Start growth/answers").await;
    world.on.has().unread = true;
    world.says().await;
    assert_eq!(world.opened("Start").await.change, start.change);
    world.on.has().unread = false;
    world.lets_go();
    world.until(Some(ModelPhase::Proving)).await;

    // So does the one that takes the model off.
    world.commit(&Files::from([(MODEL.to_owned(), None)]), "It goes");
    world.hold("platform/lab/platform.yaml", Gate::Pending);
    world.says().await;
    world.says().await;
    let off = world.opened("Take growth/answers off").await;
    world.on.has().unread = true;
    let unread = world.says().await;
    insta::assert_snapshot!(unread, @"no longer accepted: Tenir takes it off lab once it knows that no fetch of its files runs. The cluster does not say so now, and Tenir asks again by itself");
    assert_eq!(world.opened("Take").await.change, off.change);
}

/// A build that does not serve models gives the keeper neither what models run
/// on nor a cluster to place them on. It places none and starts nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_build_without_models_places_none() {
    let mut world = World::of(&smallest());
    world.keeper.for_models = None;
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

/// A person closes the change that takes a model off, and the keeper leaves it
/// at that. The model comes back and is placed otherwise. Its next retirement
/// is another change, which nobody closed.
#[tokio::test(flavor = "multi_thread")]
async fn a_closed_retirement_holds_back_no_later_one() {
    let world = World::fetching().await;
    let goes = Files::from([(MODEL.to_owned(), None)]);
    world.commit(&goes, "It goes");
    world.hold("platform/lab/platform.yaml", Gate::Pending);
    world.says().await;
    world.says().await;
    let first = world.opened("Take growth/answers off").await;
    world.keeper.host.close(&first.change).unwrap();
    let says = world.says().await;
    insta::assert_snapshot!(says, @"no longer accepted: #2, which takes it off lab, was closed without a merge. Tenir goes on once someone opens it again");
    world.says().await;
    assert!(world.open().await.is_empty());

    world.commit(&text(MODEL, model("answers")), "It stays");
    world.lets_go();
    world.says().await;
    world.on.done(FETCH);
    world.until(Some(ModelPhase::Proving)).await;
    world.commit(&goes, "It goes after all");
    world.until(None).await;
    let closed = world.keeper.host.change(&first.change).await.unwrap();
    assert_eq!(closed.state, State::Closed);
}

/// The task's placement waits for ops. A person merges something else to
/// main, and the models go on: that placement stays open under its number,
/// with its approvals, and no model's change merges that could cost it one.
#[tokio::test(flavor = "multi_thread")]
async fn a_placement_that_waits_keeps_its_approvals_while_the_models_go_on() {
    let world = World::of(&ready(&record(true, |charter| charter)));
    // The model goes first: the task has no approval to lose yet.
    for _ in 0..10 {
        world.says().await;
        for change in world.open().await {
            if change.change.branch.contains("place-model/") {
                world.approve_as(&change, "avery");
            }
        }
        if world.on.started() == [FETCH] && world.open().await.len() == 1 {
            break;
        }
    }
    let task = world.opened("Place growth/answers-eval").await;
    assert_eq!(world.on.started(), [FETCH]);

    // The team approves, which is not enough.
    world.approve_as(&task, "alice");
    world.commit(&text(SECOND, model("drafts")), "Another model");
    for _ in 0..3 {
        world.says().await;
        for change in world.open().await {
            if change.change.number != task.change.number {
                world.approve_as(&change, "avery");
            }
        }
    }
    let (_, said) = world.tick("drafts").await;
    let still = world.opened("Place growth/answers-eval").await;
    assert_eq!(still.change, task.change);
    assert_eq!(
        (&still.head, &still.approvals[..]),
        (&task.head, &["alice".to_owned()][..])
    );
    assert!(world.placed("drafts").await.is_none());
    assert_eq!(world.opened("Place growth/drafts").await.gate, Gate::Passed);
    insta::assert_snapshot!(said, @"accepted: Tenir places it on lab in #3 after #2, which waits for ops (avery) to approve it");
    // The files of the first one come all the same.
    world.on.done(FETCH);
    world.says().await;
    world.opened("Start growth/answers on lab").await;

    // With ops' approval the task is placed, and then the models move.
    world.approve_as(&still, "avery");
    world.says().await;
    assert_eq!(world.main().await.platforms[&lab()].workloads.len(), 1);
    world.goes_on(4).await;
    assert!(world.placed("drafts").await.is_some());
    assert_eq!(world.phase().await, Some(ModelPhase::Proving));
}

/// A placement that no longer merges is built again on the same pull request,
/// which says why.
#[tokio::test(flavor = "multi_thread")]
async fn a_placement_that_no_longer_merges_is_built_again_where_it_is() {
    let world = World::of(&ready(&record(true, |charter| charter)));
    world.says().await;
    world.says().await;
    let task = world.opened("Place growth/answers-eval").await;
    world.approve_as(&task, "alice");

    // Someone places another task, whose entry goes where that one's does.
    let (theirs, errors) = Snapshot::from_git(&world.bare, &task.head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let main = world.main().await;
    let mut files = Files::new();
    for (path, bytes) in &main.files {
        if let Some((_, rest)) = path.split_once("growth/answers-eval/") {
            let path = format!("workloads/growth/more-eval/{rest}");
            files.insert(path, Some(bytes.clone()));
        }
    }
    let mut placed = theirs.platforms[&lab()].workloads[0].clone();
    placed.workload = WorkloadRef::parse("growth/more-eval").unwrap();
    let mut platform = main.platforms[&lab()].clone();
    platform.workloads.push(placed);
    let more = with(&main, &files);
    files.extend(platform_files(&more, &lab(), &Index::builtin().unwrap(), &platform).unwrap());
    world.commit(&files, "Another task");
    let host = &world.keeper.host;
    let merged = |change: &ChangeStatus| {
        tenir_githost::repo::merged(&world.bare, "main", &change.head.0).unwrap()
    };
    assert_eq!(merged(&task), None);

    let (status, _) = world.tick("answers").await;
    assert!(matches!(status, Status::Rebuilt { .. }), "{status:?}");
    let again = world.opened("Place growth/answers-eval").await;
    assert_eq!(again.change, task.change);
    assert!(merged(&again).is_some());
    assert!(again.approvals.is_empty());
    world.says().await;
    let comments = host.comments(&again.change).await.unwrap();
    let comments: Vec<&str> = comments.iter().map(|c| c.body.as_str()).collect();
    insta::assert_snapshot!(comments.join("\n"), @"Main moved on and this did not fit it any more, so Tenir built it again on main as it is now, and an approval given before has to be given again.");
    world.approve_as(&again, "avery");
    world.says().await;
    assert_eq!(world.main().await.platforms[&lab()].workloads.len(), 2);
}

/// Main moves past pull requests that passed, a task's and a model's, by
/// commits that have nothing to do with them: they merge as they are, with
/// their approvals.
#[tokio::test(flavor = "multi_thread")]
async fn what_passed_merges_when_main_moved_on_elsewhere() {
    let world = World::of(&ready(&record(true, |charter| charter)));
    // Both are open, and each waits for ops.
    world.says().await;
    world.says().await;
    let model = world.opened("Place growth/answers on lab").await;
    world.aside().await;
    world.approve_as(&model, "avery");
    // A model's own merges now that the task has no approval to lose.
    let (status, _) = world.tick("answers").await;
    let change = model.change.number;
    assert!(
        matches!(status, Status::Merged { change: c, .. } if c == change),
        "{status:?}"
    );
    let merged = world.keeper.host.change(&model.change).await.unwrap();
    assert_eq!(
        (&merged.head, &merged.approvals[..]),
        (&model.head, &["avery".to_owned()][..])
    );

    // The task's was made before the model was placed. A file that Tenir
    // renders is out of date too, which is a matter of its own.
    world.says().await;
    let task = world.opened("Place growth/answers-eval").await.change;
    let before = world.keeper.host.change(&task).await.unwrap();
    world.approve_as(&before, "avery");
    world.comment("platform/lab/system/tenir/rbac.yaml").await;
    let mut did = vec![world.tick("answers").await.0];
    did.push(world.tick("answers").await.0);
    assert!(
        did.iter()
            .any(|s| matches!(s, Status::Merged { change: c, .. } if c == &task.number)),
        "{did:?}"
    );
    let merged = world.keeper.host.change(&task).await.unwrap();
    assert_eq!(merged.head, before.head);
}

/// Main moves past a model's pull request that passed, and what Tenir would
/// write now is something else: it is built again, and says why.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_s_change_that_does_not_fit_any_more_is_built_again() {
    let world = World::of(&smallest());
    world.says().await;
    let place = world.opened("Place growth/answers on lab").await;
    world.approve_as(&place, "avery");
    let charter = String::from_utf8(world.main().await.files[CHARTER].clone()).unwrap();
    let more = charter.replace("memoryPerGpu: 200Gi", "memoryPerGpu: 210Gi");
    assert_ne!(more, charter);
    world.commit(&text(CHARTER, more), "More memory");
    world.hold("platform/lab/models/", Gate::Passed);
    let (status, _) = world.tick("answers").await;
    assert!(matches!(status, Status::Rebuilt { .. }), "{status:?}");
    let again = world.opened("Place growth/answers on lab").await;
    assert_eq!(again.change, place.change);
    assert!(again.approvals.is_empty());
    let comments = world.keeper.host.comments(&again.change).await.unwrap();
    assert_eq!(comments.len(), 1, "{comments:?}");
    assert!(comments[0].body.contains("has to be given again"));
}

/// A pull request that passed, whose title begins with `title`, merges only on
/// what the gate says under main's own charter: it is built again once ops are
/// someone else, and waits for them.
async fn is_judged_by_main_s_charter(world: &World, part: &'static str, title: &str) {
    world.says().await;
    world.says().await;
    let was = world.opened(title).await;
    for who in ["alice", "avery"] {
        world.approve_as(&was, who);
    }
    let passed = world.keeper.host.change(&was.change).await.unwrap();
    assert_eq!(passed.gate, Gate::Passed);
    let charter = String::from_utf8(world.main().await.files[CHARTER].clone()).unwrap();
    let others = charter.replace("ops: [avery]", "ops: [morgan]");
    assert_ne!(others, charter);
    world.commit(&text(CHARTER, others), "Ops are someone else");

    // On GitHub it still counts as passed, by the charter it was opened under.
    world.hold(part, Gate::Passed);
    let (status, _) = world.tick("answers").await;
    let number = was.change.number;
    assert!(
        matches!(status, Status::Rebuilt { change: c, .. } if c == number),
        "{status:?}"
    );
    let comments = world.keeper.host.comments(&was.change).await.unwrap();
    assert_eq!(comments.len(), 1, "{comments:?}");
    assert!(comments[0].body.contains("built it again on main"));

    world.lets_go();
    let again = world.keeper.host.change(&was.change).await.unwrap();
    assert_ne!(again.head, was.head);
    for who in ["alice", "avery"] {
        world.approve_as(&again, who);
    }
    for _ in 0..2 {
        world.says().await;
    }
    let waits = world.keeper.host.change(&was.change).await.unwrap();
    assert_eq!((waits.state, &waits.head), (State::Open, &again.head));
    world.approve_as(&again, "morgan");
    for _ in 0..2 {
        world.says().await;
    }
    let merged = world.keeper.host.change(&was.change).await.unwrap();
    assert_eq!((merged.state, merged.head), (State::Merged, again.head));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_s_change_that_passed_is_judged_again_under_a_new_charter() {
    let world = World::of(&smallest());
    let title = "Place growth/answers on lab";
    is_judged_by_main_s_charter(&world, "platform/lab/models/", title).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_placement_that_passed_is_judged_again_under_a_new_charter() {
    let world = World::of(&ready(&record(true, |charter| charter)));
    let title = "Place growth/answers-eval";
    is_judged_by_main_s_charter(&world, "platform/lab/apps/", title).await;
}

/// A task's placement that the gate refuses holds no model, though someone
/// approved it: only another commit mends it.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_placement_with_an_approval_holds_no_model() {
    let world = World::of(&ready(&record(true, |charter| charter)));
    let summary = "tenir verify: failed\n\nchanges:\n  refused  workload growth/answers-eval placed on lab [team, undo revert]: growth may place no task\n";
    let refused = Gate::Failed {
        summary: summary.into(),
    };
    world.hold("platform/lab/apps/", refused);
    world.says().await;
    world.says().await;
    let task = world.opened("Place growth/answers-eval").await;
    world.approve_as(&task, "alice");
    let model = world.opened("Place growth/answers on lab").await;
    world.approve_as(&model, "avery");
    world.says().await;
    assert_eq!(world.phase().await, Some(ModelPhase::Fetching));
}

/// While a task's placement has one of two approvals, no change of what models
/// run on merges either.
#[tokio::test(flavor = "multi_thread")]
async fn what_models_run_on_waits_for_a_half_approved_placement_too() {
    let world = World::of(&on(&record(true, |charter| charter), None));
    for _ in 0..4 {
        world.says().await;
    }
    let task = world.opened("Place growth/answers-eval").await;
    let open = world.open().await;
    let pack = open.iter().find(|c| c.change != task.change);
    let pack = pack.expect("the first of what models run on").clone();
    world.approve_as(&task, "alice");
    world.approve_as(&pack, "avery");
    for _ in 0..2 {
        world.says().await;
    }
    let still = world.keeper.host.change(&pack.change).await.unwrap();
    assert_eq!((still.state, &still.gate), (State::Open, &Gate::Passed));
    world.approve_as(&task, "avery");
    world.goes_on(3).await;
    let then = world.keeper.host.change(&pack.change).await.unwrap();
    assert_eq!(then.state, State::Merged);
}

/// While something else of the platform changes, a model moves nothing. Its
/// fetch goes on, and its status says what it waits for.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_beside_a_component_s_change_says_what_it_waits_for() {
    let whole = ready(&record(true, |charter| charter));
    let mut platform = whole.platforms[&lab()].clone();
    platform.components.retain(|c| c.pack.as_str() != "ax");
    let packs = Index::builtin().unwrap();
    let without = with(
        &whole,
        &platform_files(&whole, &lab(), &packs, &platform).unwrap(),
    );
    let world = World::of(&without);
    let mut said = Vec::new();
    // AX's install waits for ops, and then for its steps.
    world.says().await;
    said.push(world.says().await);
    world.approve().await;
    said.push(world.says().await);
    said.push(world.says().await);
    assert!(world.titles().await.iter().all(|t| !t.contains("answers")));
    said.dedup();
    insta::assert_snapshot!(said.join("\n"));

    // One whose files are fetched meanwhile: a failed try is tried again.
    let world = World::fetching().await;
    let main = world.main().await;
    let mut files = Files::new();
    let task = "workloads/growth/answers-eval/workload.yaml";
    files.insert(task.into(), Some(whole.files[task].clone()));
    for (path, bytes) in &whole.files {
        if path.contains("/answers-eval/") {
            files.insert(path.clone(), Some(bytes.clone()));
        }
    }
    assert!(main.workloads.len() < with(&main, &files).workloads.len());
    world.commit(&files, "A task");
    world.says().await;
    let waits = world.open().await;
    assert!(!waits.is_empty(), "what the task needs is under change");
    world.on.failed(FETCH, Kind::NoAnswer, "no answer", 700);
    world.says().await;
    world.says().await;
    assert_eq!(world.on.started(), [FETCH, FETCH]);
    world.on.done(FETCH);
    let says = world.says().await;
    assert_eq!(world.phase().await, Some(ModelPhase::Fetching));
    insta::assert_snapshot!(says);
}

/// The same while the platform is built for the first time.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_beside_the_first_build_says_what_it_waits_for() {
    let world = World::of(&record(true, |charter| charter));
    let mut said = Vec::new();
    for _ in 0..3 {
        said.push(world.says().await);
    }
    world.approve().await;
    for _ in 0..3 {
        said.push(world.says().await);
    }
    said.dedup();
    insta::assert_snapshot!(said.join("\n"));
}
