// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A placed model whose server is ready: the keeper proves it with its own
//! traffic, and opens it, or stops it and asks. The keeper starts again with
//! nothing in its memory at each point.
//!
//! The proof's Jobs are ended here as a cluster ends them, and say what
//! `tenir model-proof` says of the real reports of inference-perf in
//! `fixtures/model-proof`. No model answered for those: see the README there.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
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
use tenir_keeper::model::live::{Prometheus, Why};
use tenir_keeper::model::on_cluster::{Answer, Fetches, OnCluster, Server, Shown};
use tenir_keeper::model::proof::{Done, Ended, Failed, Kind, Said as Says, Sent, report};
use tenir_keeper::model::reads::{Found, Reading, Reads, Wanted};
use tenir_keeper::model::scale::Copies;
use tenir_keeper::model::{CacheType, Checkpoint, Kept, KvCache};
use tenir_keeper::plan::{ForModels, Inputs, plan};
use tenir_keeper::state::{WorkloadState, WorkloadView};
use tenir_keeper::trial::{Progress as TrialProgress, Trials, Wrap};
use tenir_keeper::{GitDir, Keeper, Status, now};
use tenir_packs::gate::Said;
use tenir_packs::model::Step;
use tenir_packs::render::model_proof::Plan;
use tenir_packs::render::model_proof::load::sha256;
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, CheckResult};
use tenir_record::model::{ModelGpu, ModelPhase, ModelVersion, PlacedModel, Router};
use tenir_record::platform::Component;
use tenir_record::values::{Login, Timestamp, WorkloadRef};
use tenir_record::{Decision, Name, Snapshot};

mod beside;
mod numbers;
mod shape;

use numbers::Numbers;

const MODEL: &str = "workloads/growth/answers/workload.yaml";
/// Tenir's Prometheus, and one that a charter can name.
const OWN: &str = "http://prometheus.tenir-prometheus.svc:9090";
const NAMED: &str = "http://main.monitoring.svc:9090";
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

/// Every step's check passes, and that of the door's routes unless this says
/// that a pod lags.
#[derive(Default)]
struct Passes(AtomicBool);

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

    async fn door_holds(&self, _: &Name, _: &Component, _: &Pack, _: &str) -> Option<CheckRecord> {
        let lags = self.0.load(Ordering::Relaxed);
        Some(CheckRecord {
            name: "routes".into(),
            result: if lags {
                CheckResult::Failed
            } else {
                CheckResult::Passed
            },
            at: now(),
            evidence: "1 of the 2 pods behind Service tenir-models/door's port 8443 does not hold the routes of the record's head, 5f1c0e: door-7d9f-x2x4q (10.0.3.7:9901/routes/5f1c0e) answered 404".into(),
        })
    }
}

/// What the cluster has of what models run on: nothing that is not Tenir's, and
/// what scales the servers there.
struct ForThem(OnLab);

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
        let copies = self.0.has().copies.clone().into_iter();
        let scaled = copies.filter(|(_, copies)| copies.scaler.is_some());
        let scaled = scaled.map(|(name, _)| format!("tenir-models-growth/{name}"));
        let scaled = Served::Read(scaled.collect());
        Box::pin(async { Ok(Seen { scaled, ..seen() }) })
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

/// The cluster: every server is ready but those named here, and it has the
/// proofs' Jobs that the keeper started.
#[derive(Clone, Default)]
struct OnLab(Arc<Mutex<OnIt>>);

#[derive(Default)]
struct OnIt {
    /// The models whose server is not there.
    gone: Vec<String>,
    jobs: Vec<Value>,
    pods: Vec<Value>,
    /// The log of each pod.
    logs: BTreeMap<String, String>,
    /// The name of every Job that was ever started, in order.
    started: Vec<String>,
    /// Why the cluster does not let a proof start.
    refuses: Option<String>,
    /// The door has no certificate yet.
    no_door: bool,
    /// Prometheus was asked so often.
    asked: usize,
    /// It does not answer.
    no_numbers: bool,
    /// The cluster does not say which proofs there are.
    unread: bool,
    /// The one pod of each server is there since then, in place of another.
    replaced: Option<Timestamp>,
    /// The server of each model is not ready now, and this is what there is.
    away: Option<Shown>,
    /// Where the Prometheus is that has what the callers get.
    prometheus: Option<String>,
    /// The container of each router started again then.
    restarted: Option<Timestamp>,
    /// What the keeper wrote down, which outlives everything but the cluster.
    kept: BTreeMap<String, String>,
    /// The servers that Argo CD applied, where only those are there.
    applied: Option<Vec<String>>,
    /// What there is of a server that does not come up, by its name.
    fails: BTreeMap<String, Shown>,
    /// The servers that the cluster does not let the keeper see.
    hidden: Vec<String>,
    /// The fetches, each of which is over at once, where they are followed.
    fetches: Option<Vec<Value>>,
    /// How many calls the servers had at a time, where Prometheus has that.
    calls: Option<f64>,
    /// The most that they had in the last minutes.
    lately: Option<f64>,
    /// No load that a proof sends is too much for a copy.
    bears_all: bool,
    /// The copies that Prometheus does not reach.
    unreached: Vec<String>,
    /// The copies of each server, by its name.
    copies: BTreeMap<String, Copies>,
    /// The cluster does not say how many there are.
    uncounted: bool,
}

/// Ten minutes for each Job, from three hours ago on.
fn minute(n: usize) -> Timestamp {
    static BEGAN: OnceLock<Timestamp> = OnceLock::new();
    let began = BEGAN.get_or_init(|| {
        let at = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(3);
        Timestamp::from_jiff(at.round(jiff::Unit::Second).unwrap())
    });
    let after = jiff::SignedDuration::from_mins(i64::try_from(n).unwrap());
    Timestamp::from_jiff(began.as_jiff() + after)
}

impl OnLab {
    fn has(&self) -> MutexGuard<'_, OnIt> {
        self.0.lock().unwrap()
    }

    /// The Job that runs, with its plan.
    fn runs(&self) -> Option<(String, Plan)> {
        let there = self.has();
        let mut jobs = there.jobs.iter();
        let job = jobs.find(|j| j["status"].is_null())?;
        let args = &job["spec"]["template"]["spec"]["containers"][0]["args"];
        let plan = serde_json::from_str(args[4].as_str().unwrap()).unwrap();
        Some((job["metadata"]["name"].as_str().unwrap().to_owned(), plan))
    }

    /// The Job that runs ends, and says this, or nothing.
    fn ends(&self, with: Option<Says>) {
        let (name, _) = self.runs().expect("a Job runs");
        let mut there = self.has();
        let n = there.started.len();
        let pod = format!("{name}-x7k2p");
        let passed = matches!(with, Some(Says::Done(_)));
        let job = there.jobs.iter_mut();
        let job = job
            .into_iter()
            .find(|j| j["metadata"]["name"] == *name)
            .unwrap();
        job["status"] = if passed {
            json!({ "succeeded": 1, "completionTime": minute(n * 10 + 9) })
        } else {
            json!({ "conditions": [{
                "type": "Failed", "status": "True", "reason": "BackoffLimitExceeded",
                "lastTransitionTime": minute(n * 10 + 9),
            }] })
        };
        if let Some(said) = with {
            there
                .logs
                .insert(pod.clone(), format!("chat: sent\n{}\n", said.line()));
            there.pods.push(json!({
                "metadata": {
                    "name": pod, "namespace": "tenir-models-growth",
                    "labels": { "job-name": name, "tenir.dev/job": "model-proof" },
                },
                "status": {
                    "phase": if passed { "Succeeded" } else { "Failed" },
                    "containerStatuses": [{
                        "name": "proof", "image": "x", "imageID": "x", "ready": false, "restartCount": 0,
                        "state": { "terminated": { "exitCode": 0, "message": said.message() } },
                    }],
                },
            }));
        }
    }

    /// It measures what the reports of the fixture say. The class `chat` keeps
    /// its promise at `kept` of each hundred requests at the lowest load.
    fn measures(&self, kept: u64) {
        let (_, plan) = self.runs().expect("a Job runs");
        let began = self.has().started.len() * 10;
        let mut done = done(&plan, began + 1, kept);
        if self.has().bears_all {
            done.stages.truncate(1);
        }
        self.ends(Some(Says::Done(done)));
    }

    fn fails(&self, kind: Kind, why: &str) {
        let why = why.to_owned();
        self.ends(Some(Says::Failed(Failed { kind, why })));
    }

    fn started(&self) -> Vec<String> {
        self.has().started.clone()
    }

    /// The nodes of the pods that ended go, and those pods with them.
    fn drops_what_ended(&self) {
        self.has().pods.clear();
    }
}

/// What the Job of `plan` says with the fixture's reports: the class chat at
/// two loads, of which it bears one, the class batch, and both.
fn done(plan: &Plan, began: usize, kept: u64) -> Done {
    let twice = plan.at(0).any(|(class, _)| class.name.as_str() == "draft");
    let files: &[&[&str]] = match plan.alone.as_ref().map(Name::as_str) {
        Some("chat" | "draft") => &[&["chat-1"], &["chat-2"]],
        Some(_) => &[&["batch-1"]],
        None if twice => &[&["chat-1", "chat-1"]],
        None => &[&["together-chat", "together-batch"]],
    };
    let read = |name: &str| {
        let file = format!("../../fixtures/model-proof/{name}.json");
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap()
    };
    let mut stages = Vec::new();
    for (n, files) in files.iter().enumerate() {
        let classes = plan.at(n).zip(*files).map(|((class, stage), file)| {
            let (report, times) = (read(file), read(&format!("{file}-turns")));
            let mut measured = report::measured(&report, &times, class, stage).unwrap();
            if n == 0
                && kept < 100
                && let Some(had) = &mut measured.kept
            {
                *had = measured.sent * kept / 100;
            }
            measured
        });
        stages.push(Sent {
            classes: classes.collect(),
            began: minute(began + n),
            ended: minute(began + n + 1),
        });
        if kept < 100 {
            break;
        }
    }
    let raw: Vec<u8> = files
        .iter()
        .flat_map(|f| *f)
        .flat_map(|f| read(f))
        .collect();
    Done {
        of: plan.of.clone(),
        number: plan.number,
        alone: plan.alone.clone(),
        ended: if stages.len() < plan.stages() {
            Ended::Missed
        } else {
            Ended::Whole
        },
        stages,
        without: Vec::new(),
        seconds: 120,
        reports: sha256(&raw),
    }
}

impl OnCluster for OnLab {
    fn fetches<'a>(&'a self, _: &'a Name) -> Answer<'a, Fetches> {
        let jobs = self.has().fetches.clone().unwrap_or_default();
        let jobs = serde_json::from_value(Value::Array(jobs)).unwrap();
        Box::pin(async {
            Ok(Fetches {
                jobs,
                ..Fetches::default()
            })
        })
    }

    fn proofs<'a>(&'a self, _: &'a Name) -> Answer<'a, Fetches> {
        let there = self.has();
        if there.unread {
            return Box::pin(async { Err("timed out".to_owned()) });
        }
        let read = |all: &Vec<Value>| serde_json::to_value(all).unwrap();
        let jobs: Vec<Job> = serde_json::from_value(read(&there.jobs)).unwrap();
        let mut found = Fetches {
            jobs,
            ..Fetches::default()
        };
        found.there.pods = serde_json::from_value(read(&there.pods)).unwrap();
        Box::pin(async { Ok(found) })
    }

    fn pods_of<'a>(&'a self, _: &'a Name, name: &'a str) -> Answer<'a, Vec<Pod>> {
        let there = self.has();
        let pod = |name: &str, created: Timestamp, started: Timestamp| {
            json!({
                "metadata": {
                    "name": format!("{name}-0"), "creationTimestamp": created,
                    "labels": { "app.kubernetes.io/name": name, "kserve.io/component": "workload" },
                },
                "status": { "phase": "Running", "containerStatuses": [{
                    "name": "main", "image": "x", "imageID": "x", "ready": true, "restartCount": 0,
                    "state": { "running": { "startedAt": started } },
                }] },
            })
        };
        let server = there.replaced.unwrap_or(minute(0));
        let pods = json!([
            pod(name, server, server),
            pod(
                &format!("{name}-router"),
                minute(0),
                there.restarted.unwrap_or(minute(0))
            ),
        ]);
        Box::pin(async { Ok(serde_json::from_value(pods).unwrap()) })
    }

    fn kept<'a>(&'a self, _: &'a Name) -> Answer<'a, BTreeMap<String, String>> {
        let kept = self.has().kept.clone();
        Box::pin(async { Ok(kept) })
    }

    fn keep<'a>(&'a self, _: &'a Name, proofs: &'a BTreeMap<String, String>) -> Answer<'a, ()> {
        self.has().kept.clone_from(proofs);
        Box::pin(async { Ok(()) })
    }

    fn door_ca(&self) -> Answer<'_, Option<String>> {
        let pem = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n";
        let door_ca = (!self.has().no_door).then(|| pem.to_owned());
        Box::pin(async { Ok(door_ca) })
    }

    fn prometheus(&self, address: &str) -> Option<Result<Prometheus, Why>> {
        assert!([OWN, NAMED].contains(&address), "{address}");
        let there = self.has().prometheus.clone();
        there.map(|there| Prometheus::at(&there))
    }

    fn number<'a>(
        &'a self,
        address: &'a str,
        query: &'a str,
        _: Timestamp,
    ) -> Answer<'a, Option<f64>> {
        assert!([OWN, NAMED].contains(&address), "{address}");
        assert!(query.contains("namespace=\"tenir-models-growth\",version=\"answers-"));
        let mut there = self.has();
        there.asked += 1;
        let answer = if there.no_numbers {
            Err("connection refused".to_owned())
        } else if query.contains("kv_cache_usage_perc") {
            Ok(Some(0.4123))
        } else if query.contains("prefix_cache_hits") {
            Ok(Some(0.75))
        } else if query.contains("preemptions") {
            Ok(Some(0.0))
        } else if query.starts_with("max_over_time((sum(vllm:num_requests_running") {
            Ok(there.lately)
        } else if query.contains("num_requests_running") {
            Ok(there.calls)
        } else {
            Ok(None)
        };
        Box::pin(async { answer })
    }

    fn pods_in<'a>(&'a self, _: &'a str, query: &'a str, _: Timestamp) -> Answer<'a, Vec<String>> {
        assert!(query.starts_with("up{"), "{query}");
        let unreached = self.has().unreached.clone();
        Box::pin(async { Ok(unreached) })
    }

    fn copies<'a>(&'a self, _: &'a Name, name: &'a str) -> Answer<'a, Copies> {
        let there = self.has();
        let copies = there.copies.get(name).cloned().unwrap_or_default();
        let answer = if there.uncounted {
            Err("timed out".to_owned())
        } else {
            Ok(copies)
        };
        Box::pin(async { answer })
    }

    fn log<'a>(&'a self, _: &'a Name, pod: &'a str) -> Answer<'a, String> {
        let log = self.has().logs.get(pod).cloned();
        Box::pin(async { log.ok_or_else(|| "no such pod".to_owned()) })
    }

    fn start<'a>(&'a self, _: &'a Name, job: &'a Job) -> Answer<'a, ()> {
        let mut there = self.has();
        let mut job = serde_json::to_value(job).unwrap();
        let name = job["metadata"]["name"].as_str().unwrap().to_owned();
        if job["metadata"]["labels"]["tenir.dev/job"] == "model-fetch"
            && let Some(fetches) = &mut there.fetches
        {
            job["metadata"]["creationTimestamp"] = json!(minute(0));
            job["status"] = json!({ "succeeded": 1 });
            fetches.push(job);
            return Box::pin(async { Ok(()) });
        }
        let taken = there.jobs.iter().any(|j| j["metadata"]["name"] == *name);
        let refused = there.refuses.clone();
        let answer = match refused {
            Some(why) => Err(why),
            None if taken => Err(format!("jobs.batch \"{name}\" already exists")),
            None => {
                there.started.push(name);
                job["metadata"]["creationTimestamp"] = json!(minute(there.started.len() * 10));
                there.jobs.push(job);
                Ok(())
            }
        };
        Box::pin(async { answer })
    }

    fn delete<'a>(&'a self, _: &'a Name, job: &'a str) -> Answer<'a, ()> {
        let mut there = self.has();
        there.jobs.retain(|j| j["metadata"]["name"] != *job);
        if let Some(fetches) = &mut there.fetches {
            fetches.retain(|j| j["metadata"]["name"] != *job);
        }
        there
            .pods
            .retain(|p| p["metadata"]["labels"]["job-name"] != *job);
        Box::pin(async { Ok(()) })
    }

    fn node_answers<'a>(&'a self, _: &'a str) -> Answer<'a, Option<bool>> {
        Box::pin(async { Ok(Some(true)) })
    }

    fn server<'a>(&'a self, _: &'a Name, name: &'a str, _: u32) -> Answer<'a, Server> {
        let gone = self.has().gone.iter().any(|m| name.starts_with(m.as_str()));
        let away = self.has().away.clone();
        let fails = self.has().fails.get(name).cloned();
        let applied = self.has().applied.clone();
        let gone = gone || applied.is_some_and(|all| !all.iter().any(|one| one == name));
        let hidden = self.has().hidden.iter().any(|one| one == name);
        let found = match away.or(fails.filter(|_| !gone)) {
            _ if hidden => Server::Refused("no such right".into()),
            Some(shown) => Server::Starting(Box::new(shown)),
            None if gone => Server::Starting(Box::default()),
            None => Server::Ready,
        };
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

const CHAT: &str = "  chat:\n    shape: { prompt: 2000, sharedPrefix: 1500, output: 300 }\n    slo: { ttft: 1s, tpot: 50ms, goodput: 99% }\n";
const BATCH: &str =
    "  batch:\n    shape: { prompt: 4000-30000, output: 500 }\n    sheddable: true\n";

/// The file of a model named `name` with these classes, which holds one H100 at
/// most.
fn model(name: &str, classes: &str) -> String {
    format!(
        "kind: Workload\nversion: v1alpha1\ntype: model\nteam: growth\nmodel:\n  source: {SHOP}\n  name: {name}\nserve:\n  callers: [\"pod:helpdesk/web\"]\ntraffic:\n{classes}allocation: {{ gpus: {{ nvidia-h100-80gb: 1 }} }}\n"
    )
}

/// The record of a cluster that keeps the files of models in volumes, with
/// these models accepted and nothing else. Its charter goes through `edit`.
fn record(models: &[(&str, &str)], edit: impl Fn(String) -> String) -> Snapshot {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees");
    let (tree, errors) = Snapshot::from_dir(&root.join("models-with-volumes")).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let mut files = Files::new();
    for path in tree.files.keys() {
        if path.contains("/scenarios/") || path.contains("/answers-eval/") {
            files.insert(path.clone(), None);
        }
    }
    for (name, classes) in models {
        files.extend(text(
            &format!("workloads/growth/{name}/workload.yaml"),
            model(name, classes),
        ));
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
        // The longest call, rounded up as Tenir does.
        max_model_len: if file.model.as_ref().unwrap().traffic.len() > 1 {
            30_720
        } else {
            3_072
        },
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
    platform.retired_models.clear();
    let packs = packs();
    with(
        record,
        &platform_files(record, &lab(), &packs, &platform).unwrap(),
    )
}

/// These models on the platform, each with its files there and its server
/// being proven.
fn starting(models: &[(&str, &str)], edit: impl Fn(String) -> String) -> Snapshot {
    let record = ready(&record(models, edit));
    let placed = models.iter().map(|(name, _)| proving(name, &record));
    placing(&record, placed.collect())
}

/// The smallest record: one model with one class.
fn alone() -> Snapshot {
    starting(&[("answers", CHAT)], |charter| charter)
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
            .with(Applies, Passes::default(), inputs())
            .with_trials(Arc::new(Wraps))
            .with_for_models(Arc::new(ForThem(on.clone())))
            .with_models_on(Arc::new(on.clone()));
        keeper.declared.reads = Some(Arc::new(Hub));
        keeper
    }

    /// Whether a pod of the door has old routes from now on.
    fn door_lags(&self, lags: bool) {
        self.keeper.checker.0.store(lags, Ordering::Relaxed);
    }

    /// The keeper stops, and starts again with nothing in its memory.
    fn starts_again(&mut self) {
        let bot = identity("tenir[bot]");
        let host = LocalHost::open(self.dir.path(), "tenir[bot]", bot, gate(&self.held));
        self.keeper = Self::keeper(host.unwrap(), packs(), &self.bare, &self.on);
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

    /// Commits the charter with `to` in place of `from`, and nothing else, as
    /// the gate takes it: what the record renders with it comes with the next
    /// change of Tenir's.
    async fn charters(&self, from: &str, to: &str) {
        let charter = String::from_utf8(self.main().await.files[CHARTER].clone()).unwrap();
        assert!(charter.contains(from));
        self.commit(&text(CHARTER, charter.replace(from, to)), "Another charter");
    }

    /// The files that the first version of `answers` runs by, as main has them.
    async fn server(&self) -> String {
        let files = self.main().await.files.into_iter();
        let of = files.filter(|(path, _)| path.contains("/models/growth/answers/"));
        of.map(|(_, bytes)| String::from_utf8(bytes).unwrap())
            .collect()
    }

    /// The keeper of a release with `packs` takes over.
    fn moves_to(&mut self, packs: Index) {
        let bot = identity("tenir[bot]");
        let host = LocalHost::open(self.dir.path(), "tenir[bot]", bot, gate(&self.held));
        self.keeper = Self::keeper(host.unwrap(), packs, &self.bare, &self.on);
    }

    /// One tick, and what the status shows of `growth/<name>` after it.
    async fn view(&self, name: &str) -> (Status, Option<WorkloadView>) {
        let status = self.keeper.tick().await;
        assert!(
            !matches!(status, Status::Invalid { .. } | Status::Failed { .. }),
            "{status:?}"
        );
        let views = self.keeper.last_views().expect("the tick's views");
        let mut views = views.workloads.into_iter();
        let view = views.find(|v| v.workload == format!("growth/{name}"));
        (status, view)
    }

    /// The same, and what the status says of it.
    async fn tick(&self, name: &str) -> (Status, String) {
        let (status, view) = self.view(name).await;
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

    /// The entries of proofs, by their names, each step on a line of its own.
    async fn proofs(&self) -> Vec<(String, String)> {
        let entries = self.main().await.changelog.into_iter();
        let proofs = entries.filter(|((_, id), _)| id.as_str().starts_with("prove-"));
        let read = |((_, id), entry): ((Name, tenir_record::Id), tenir_record::ChangelogEntry)| {
            let mut lines = vec![entry.reason];
            for step in entry.steps {
                lines.push(format!("- {:?} {}", step.result.unwrap(), step.summary));
                for check in step.checks {
                    let CheckRecord { name, evidence, .. } = check;
                    lines.push(format!("  - {:?} {name}: {evidence}", check.result));
                }
            }
            (id.to_string(), lines.join("\n"))
        };
        proofs.map(read).collect()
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

/// The Jobs of `answers`, without the name of its version.
fn parts(world: &World) -> Vec<String> {
    let started = world.on.started();
    let of = |name: &String| {
        let mut parts = name.splitn(3, '-');
        let (model, _) = (parts.next().unwrap(), parts.next());
        format!("{model}: {}", parts.next().unwrap())
    };
    started.iter().map(of).collect()
}

/// `said` without the times, the hashes and the version of a run.
fn steady(said: &str) -> String {
    let mut out = String::new();
    for word in said.split_inclusive([' ', '\n']) {
        let bare = word.trim_end().trim_end_matches([',', ':', '.', ';']);
        if bare.len() >= 20 && Timestamp::parse(bare).is_ok() {
            out.push_str(&word.replace(bare, "<time>"));
        } else if bare.starts_with("sha256:") {
            out.push_str(&word.replace(bare, "sha256:<digest>"));
        } else {
            out.push_str(word);
        }
    }
    out
}

/// The whole way of a model that keeps its promise, with the keeper stopped at
/// each point: every part runs once, one change opens it with the evidence,
/// and nobody has to approve that.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_is_proven_and_opened_once() {
    let classes = format!("{CHAT}{BATCH}");
    let models = [("answers", classes.as_str())];
    let mut world = World::of(&starting(&models, |charter| charter));
    let mut said = Vec::new();

    // Nothing is sent before the door is there and the cluster lets it.
    world.on.has().no_door = true;
    said.push(world.says().await);
    world.on.has().no_door = false;
    world.on.has().refuses = Some("jobs.batch is forbidden: no such right".into());
    said.push(world.says().await);
    world.on.has().refuses = None;
    assert!(parts(&world).is_empty());

    for n in 1..=3 {
        said.push(world.says().await);
        world.starts_again();
        said.push(world.says().await);
        assert_eq!(world.on.started().len(), n, "none is started twice");
        assert!(world.open().await.is_empty());
        world.on.measures(100);
        world.starts_again();
    }
    let all = ["chat-1", "batch-1", "1"].map(|part| format!("answers: {part}"));
    assert_eq!(parts(&world), all);

    // Its change is open, and main moves on: it is still the one change.
    world.hold("platform/lab/platform.yaml", Gate::Pending);
    world.says().await;
    said.push(world.says().await);
    let opened = world.open().await;
    assert_eq!(opened.len(), 1);
    said.push(opened[0].title.clone());
    world.starts_again();
    let charter = String::from_utf8(world.main().await.files[CHARTER].clone()).unwrap();
    world.commit(&text(CHARTER, format!("# Aside.\n{charter}")), "Aside");
    world.goes_on_alone(2).await;
    let now = world.open().await;
    assert_eq!(now.len(), 1);
    assert_eq!(now[0].change, opened[0].change);
    // Its server is away for a moment, and the change waits.
    world.on.has().gone = vec!["answers".into()];
    world.lets_go();
    world.goes_on_alone(2).await;
    assert_eq!(world.open().await.len(), 1);
    assert_eq!(
        world.placed("answers").await.unwrap().versions[0].phase,
        ModelPhase::Proving
    );
    world.on.has().gone.clear();
    world.goes_on_alone(3).await;

    let placed = world.placed("answers").await.unwrap();
    let version = &placed.versions[0];
    assert_eq!((version.phase, version.weight), (ModelPhase::Serving, 100));
    said.push(world.says().await);
    world.starts_again();
    assert_eq!(&world.says().await, said.last().unwrap());
    assert_eq!(world.on.started().len(), 3);
    assert!(world.open().await.is_empty());
    assert!(world.decisions().await.is_empty());
    let entries = world.proofs().await;
    let [(id, entry)] = &entries[..] else {
        panic!("one entry: {entries:#?}");
    };
    said.push(format!("{id}\n{entry}"));
    insta::assert_snapshot!(steady(&said.join("\n\n")));
}

/// A model that misses its promise is not opened: its GPUs are free, and its
/// team is asked once. Another try is another proof, and a file that promises
/// something else answers the question.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_misses_its_promise_is_stopped_and_its_team_asked_once() {
    let mut world = World::of(&alone());
    world.on.has().no_numbers = true;
    world.says().await;
    world.on.measures(91);
    world.starts_again();
    world.hold("platform/lab/platform.yaml", Gate::Pending);
    world.says().await;
    let mut said = vec![world.says().await];
    world.starts_again();
    world.lets_go();
    world.goes_on_alone(2).await;
    let asked = world.decisions().await;
    let [(first, question)] = &asked.iter().collect::<Vec<_>>()[..] else {
        panic!("one question: {asked:#?}");
    };
    assert_eq!(question.owner.to_string(), "team growth");
    for option in &question.options {
        said.push(format!("{}: {} {}", option.id, option.summary, option.cost));
    }
    assert!(world.is_stopped().await);
    world.on.has().gone = vec!["answers".into()];
    said.push(world.says().await);
    world.starts_again();
    let (status, says) = world.tick("answers").await;
    assert!(matches!(status, Status::Idle { .. }), "{status:?}");
    assert_eq!(&says, said.last().unwrap());

    // Another try, which is proof 2 and starts from the first part.
    world.answers(first, "retry").await;
    world.goes_on_alone(3).await;
    assert!(!world.is_stopped().await);
    world.on.has().gone.clear();
    world.goes_on_alone(2).await;
    assert_eq!(parts(&world), ["answers: chat-1", "answers: chat-1"]);
    assert_eq!(world.on.runs().unwrap().1.number, 2);
    world.on.measures(91);
    world.goes_on_alone(3).await;
    assert!(world.is_stopped().await);
    assert_eq!(world.decisions().await.len(), 2);
    world.on.has().gone = vec!["answers".into()];

    // Another caller changes nothing of that. A looser promise does.
    let caller = model("answers", CHAT).replace("helpdesk/web", "helpdesk/chat");
    world.commit(&text(MODEL, caller), "Another caller");
    world.goes_on(3).await;
    assert!(world.is_stopped().await);
    let looser = model("answers", &CHAT.replace("99%", "90%"));
    world.commit(&text(MODEL, looser), "A looser promise");
    world.goes_on(3).await;
    assert!(!world.is_stopped().await);
    let second = world.decisions().await.into_values().next_back().unwrap();
    assert!(second.withdrawn.is_some());
    world.on.has().gone.clear();
    world.goes_on_alone(2).await;
    assert_eq!(world.on.runs().unwrap().1.number, 3);
    world.on.measures(91);
    world.goes_on_alone(3).await;
    said.push(world.says().await);
    let numbers = world.proofs().await;
    assert_eq!(numbers.len(), 3);
    insta::assert_snapshot!(steady(&said.join("\n\n")));
}

/// A Job without a result says nothing of the model. It runs again, three times
/// in all, and then ops read that it is Tenir's own trouble. What it cost
/// counts.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_without_a_result_is_tenir_s_trouble() {
    let mut world = World::of(&alone());
    world.says().await;
    world.on.fails(Kind::Late, "the load generator was held up");
    let mut said = vec![world.says().await];
    world.on.ends(None);
    said.push(world.says().await);
    world.starts_again();
    world.on.fails(Kind::Late, "the load generator was held up");
    world.goes_on_alone(3).await;
    let tries = ["chat-1", "chat-2", "chat-3"].map(|part| format!("answers: {part}"));
    assert_eq!(parts(&world), tries);
    assert!(world.is_stopped().await);
    let asked = world.decisions().await;
    assert_eq!(asked.values().next().unwrap().owner.to_string(), "ops");
    said.push(world.says().await);
    let (id, entry) = world.proofs().await.remove(0);
    said.push(format!("{id}\n{entry}"));
    insta::assert_snapshot!(steady(&said.join("\n\n")));
}

/// A proof that has no room in the week waits, and ops are asked once. The
/// team's other model is proven meanwhile, if it fits.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_without_room_in_the_week_asks_ops_once() {
    let little = |charter: String| charter.replace("gpuHoursPerWeek: 40", "gpuHoursPerWeek: 1");
    let mut world = World::of(&starting(&[("answers", CHAT)], little));
    world.hold("decisions/", Gate::Pending);
    world.says().await;
    let mut said = vec![world.says().await];
    world.starts_again();
    world.goes_on_alone(1).await;
    assert_eq!(world.open().await.len(), 1);
    world.lets_go();
    world.goes_on_alone(2).await;
    said.push(world.says().await);
    world.starts_again();
    assert_eq!(&world.says().await, said.last().unwrap());
    assert!(parts(&world).is_empty());
    let asked = world.decisions().await;
    let [(id, question)] = &asked.iter().collect::<Vec<_>>()[..] else {
        panic!("one question: {asked:#?}");
    };
    assert_eq!(question.owner.to_string(), "ops");
    said.push(question.question.clone());
    for option in &question.options {
        said.push(format!("{}: {} {}", option.id, option.summary, option.cost));
    }
    world.answers(id, "spend").await;
    world.goes_on_alone(1).await;
    assert_eq!(parts(&world), ["answers: chat-1"]);
    world.on.measures(100);
    world.goes_on_alone(3).await;
    let placed = world.placed("answers").await.unwrap();
    assert_eq!(placed.versions[0].phase, ModelPhase::Serving);
    insta::assert_snapshot!(steady(&said.join("\n\n")));
}

/// The team changes what it calls while its proof runs. What was measured no
/// longer counts, what it cost does, and the next proof is of what the file
/// says now.
#[tokio::test(flavor = "multi_thread")]
async fn a_changed_file_is_proven_again() {
    let mut world = World::of(&alone());
    world.says().await;
    world.on.measures(100);
    let shorter = CHAT.replace("sharedPrefix: 1500", "sharedPrefix: 1000");
    world.commit(&text(MODEL, model("answers", &shorter)), "Other calls");
    world.hold("changelog/", Gate::Pending);
    world.says().await;
    let mut said = vec![world.says().await];
    world.starts_again();
    world.lets_go();
    world.goes_on_alone(3).await;
    assert_eq!(world.on.runs().unwrap().1.number, 2);
    let (id, entry) = world.proofs().await.remove(0);
    said.push(format!("{id}\n{entry}"));
    let placed = world.placed("answers").await.unwrap();
    assert_eq!(placed.versions[0].phase, ModelPhase::Proving);

    // The file goes while the next one runs: the model leaves, and the entry
    // of that proof comes with the change that takes it off.
    world.commit(&Files::from([(MODEL.to_owned(), None)]), "Withdraw it");
    world.goes_on(3).await;
    assert!(world.placed("answers").await.is_none());
    let (id, entry) = world.proofs().await.remove(1);
    said.push(format!("{id}\n{}", entry.lines().next().unwrap()));
    insta::assert_snapshot!(steady(&said.join("\n\n")));
}

/// Two models of a team are proven one after the other, and one whose server
/// is not ready holds up nobody.
#[tokio::test(flavor = "multi_thread")]
async fn a_team_s_models_are_proven_one_after_the_other() {
    let models = [("answers", CHAT), ("drafts", CHAT)];
    let world = World::of(&starting(&models, |charter| charter));
    world.on.has().gone = vec!["drafts".into()];
    world.says().await;
    assert_eq!(parts(&world), ["answers: chat-1"]);
    world.on.has().gone.clear();
    let (_, waits) = world.tick("drafts").await;
    insta::assert_snapshot!(waits, @"placed on lab: its server is ready, and nobody may call it before it is proven. Tenir proves it after growth/answers: it proves one model of a team at a time");
    assert_eq!(world.on.started().len(), 1);
    // The first waits for its merge, and the second begins.
    world.hold("changelog/", Gate::Pending);
    world.on.measures(100);
    world.goes_on_alone(1).await;
    assert_eq!(parts(&world), ["answers: chat-1", "drafts: chat-1"]);
}

/// The charter changes alone, and any change of the platform would bring another
/// server than the one that was measured. So that server is written first, in a
/// change that says so, and what was measured counts for nothing: neither while
/// the proof is under way nor once the change that opens the model is there.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_opened_is_what_was_measured() {
    let classes = format!("{CHAT}{BATCH}");
    let world = World::of(&starting(&[("answers", &classes)], |charter| charter));
    world.says().await;
    world.on.measures(100);
    world.says().await;
    assert_eq!(parts(&world), ["answers: chat-1", "answers: batch-1"]);
    let first = world.server().await;
    world
        .charters("memoryPerGpu: 200Gi", "memoryPerGpu: 180Gi")
        .await;
    // The part that runs is stopped, so that its cost is known.
    let mut said = vec![world.says().await];
    assert!(world.on.runs().is_none());
    world.hold("changelog/", Gate::Pending);
    world.says().await;
    said.push(world.says().await);
    let open = world.open().await;
    assert_eq!(open.len(), 1);
    said.push(open[0].title.clone());
    assert_eq!(world.server().await, first);
    world.lets_go();
    world.goes_on_alone(3).await;
    let (_, entry) = world.proofs().await.remove(0);
    assert_eq!(entry.matches("gpu-time").count(), 2, "{entry}");
    said.push(entry.lines().next().unwrap().to_owned());
    let second = world.server().await;
    assert_ne!(second, first);
    assert_eq!(world.on.runs().unwrap().1.number, 2);

    for _ in 0..3 {
        world.on.measures(100);
        world.hold("platform/lab/platform.yaml", Gate::Pending);
        world.says().await;
    }
    world.says().await;
    let open = world.open().await;
    assert_eq!(open[0].title, "Open growth/answers on lab to its callers");
    world
        .charters("memoryPerGpu: 180Gi", "memoryPerGpu: 160Gi")
        .await;
    world.lets_go();
    world.goes_on_alone(4).await;
    let placed = world.placed("answers").await.unwrap();
    assert_eq!(placed.versions[0].phase, ModelPhase::Proving);
    let third = world.server().await;
    assert_ne!(third, second);
    assert_eq!(world.proofs().await.len(), 2);
    assert_eq!(world.on.runs().unwrap().1.number, 3);

    // Nothing else changes, and it opens with the server that was measured.
    for _ in 0..3 {
        world.on.measures(100);
        world.says().await;
    }
    world.goes_on_alone(2).await;
    let placed = world.placed("answers").await.unwrap();
    assert_eq!(placed.versions[0].phase, ModelPhase::Serving);
    assert_eq!(world.server().await, third);
    insta::assert_snapshot!(steady(&said.join("\n\n")));
}

/// The same for a release whose router has another image, and before the first
/// part: nothing starts on a server that the next change would replace. What
/// the file says of its callers follows after that, since the change of it says
/// that it changes nothing of the server.
#[tokio::test(flavor = "multi_thread")]
async fn another_router_is_there_before_a_model_is_proven_on_it() {
    let mut world = World::of(&alone());
    world.says().await;
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/kserve/pack.yaml");
    let pack = std::fs::read_to_string(file).unwrap();
    let next = pack.replace("2e516fa1310d", "3e516fa1310d");
    assert_ne!(pack, next);
    // The gate of this test has this release's packs alone.
    world.hold("platform/lab/", Gate::Passed);
    world.moves_to(Index::builtin_with([("kserve/pack.yaml".to_owned(), next)]).unwrap());
    let caller = model("answers", CHAT).replace("helpdesk/web", "helpdesk/chat");
    world.commit(&text(MODEL, caller), "Another caller");
    let mut said = vec![world.says().await];
    for _ in 0..6 {
        let router = world.server().await.contains("3e516fa1310d");
        let follows = world.placed("answers").await.unwrap().callers;
        let follows = format!("{follows:?}").contains("chat");
        assert!(router || (!follows && world.on.runs().is_none()));
        let open = world.open().await;
        assert!(
            router || !open.iter().any(|c| c.title.starts_with("Follow the file")),
            "{open:?}"
        );
        let says = world.says().await;
        if said.last() != Some(&says) {
            said.push(says);
        }
    }
    assert_eq!(world.on.runs().unwrap().1.number, 2);
    assert_eq!(world.proofs().await.len(), 1);
    insta::assert_snapshot!(steady(&said.join("\n\n")));
}

/// Before the first part there is no cost to write down, and the server comes
/// first all the same.
#[tokio::test(flavor = "multi_thread")]
async fn no_part_starts_on_a_server_that_the_charter_replaces() {
    let world = World::of(&alone());
    let first = world.server().await;
    world
        .charters("memoryPerGpu: 200Gi", "memoryPerGpu: 180Gi")
        .await;
    let says = world.says().await;
    insta::assert_snapshot!(says, @"placed on lab: it is not proven yet. The charter or a release of Tenir gives its server other settings by now, and Tenir writes them first in #1");
    assert!(world.on.started().is_empty());
    world.goes_on_alone(3).await;
    assert_ne!(world.server().await, first);
    assert!(world.proofs().await.is_empty());
    // Nobody edited a file, so ops are asked nothing.
    assert!(world.main().await.decisions.is_empty());
    assert_eq!(world.on.runs().unwrap().1.number, 1);
}

/// The class that promised something has another promise in the same edit that
/// gives the model another version: what its proof took is written down all the
/// same.
#[tokio::test(flavor = "multi_thread")]
async fn a_cost_stays_when_the_promise_and_the_version_change_at_once() {
    let classes = format!("{CHAT}{BATCH}");
    let world = World::of(&starting(&[("answers", &classes)], |charter| charter));
    world.says().await;
    world.on.measures(100);
    let other = model("answers", &classes)
        .replace("99%", "98%")
        .replace("@9c925d64", "@1c925d64");
    world.commit(&text(MODEL, other), "Another promise of another version");
    world.goes_on(5).await;
    let (_, entry) = world.proofs().await.remove(0);
    let first = entry.lines().next().unwrap();
    insta::assert_snapshot!(first, @"The proof of growth/answers@768a7493 is given up without a verdict: the model's file has other settings by now");
    assert!(
        entry.contains("Passed gpu-time: 540 GPU-seconds, 0.15 GPU-hours"),
        "{entry}"
    );
}

/// No part starts while what models run on is being changed.
#[tokio::test(flavor = "multi_thread")]
async fn no_proof_starts_while_what_models_run_on_is_changed() {
    let world = World::of(&alone());
    let main = world.main().await;
    let before = main.platforms[&lab()].clone();
    let mut platform = before.clone();
    let mut components = platform.components.iter_mut();
    let kserve = components.find(|c| c.pack.as_str() == "kserve").unwrap();
    let packs = packs();
    let step = packs.get("kserve").unwrap().steps.upgrade[0].id.clone();
    kserve.change = Some(
        serde_json::from_value(json!({
            "phase": "upgrade", "target": "99.0.0", "step": step, "entry": "upgrade-kserve-1",
        }))
        .unwrap(),
    );
    world.hold("platform/lab/platform.yaml", Gate::Pending);
    let file = |platform| serde_saphyr::to_string(platform).unwrap();
    const PLATFORM: &str = "platform/lab/platform.yaml";
    let at = now();
    let mut files = text(PLATFORM, file(&platform));
    files.extend(text(
        "changelog/lab/upgrade-kserve-1.yaml",
        format!(
            "kind: ChangelogEntry\nversion: v1alpha1\nsummary: A change of kserve\nreason: Models need it.\nclass: platform-upgrade\nundo: revert\nrule: {{ field: authority.platform-upgrade, authority: ask }}\nopenedAt: {at}\nsteps:\n  - {{ id: {step}, summary: A step, startedAt: {at} }}\n"
        ),
    ));
    world.commit(&files, "An upgrade");
    let says = world.says().await;
    insta::assert_snapshot!(says, @"placed on lab: its server is ready, and nobody may call it before it is proven. Tenir proves it once the change of what models run on is over");
    assert!(world.on.started().is_empty());
    world.commit(&text(PLATFORM, file(&before)), "It is over");
    world.goes_on_alone(2).await;
    assert_eq!(parts(&world), ["answers: chat-1"]);
}

/// A part counts only when one server and one router stood behind all of it. A
/// miss beside a pod that was replaced is no miss of the model's, and one with
/// the same pods from its start to its end is.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_went_away_is_no_miss_of_the_model_s() {
    let mut world = World::of(&alone());
    world.says().await;
    world.on.measures(98);
    world.on.has().replaced = Some(minute(15));
    let mut said = vec![world.says().await];
    world.starts_again();
    world.on.measures(98);
    world.on.has().restarted = Some(minute(25));
    said.push(world.says().await);
    // Its server is replaced once the part is over, and its result stands.
    world.on.measures(98);
    world.on.has().replaced = Some(minute(40));
    world.goes_on_alone(3).await;
    let tries = ["chat-1", "chat-2", "chat-3"].map(|part| format!("answers: {part}"));
    assert_eq!(parts(&world), tries);
    assert!(world.is_stopped().await);
    let asked = world.decisions().await;
    assert_eq!(
        asked.values().next().unwrap().owner.to_string(),
        "team growth"
    );
    let (id, entry) = world.proofs().await.remove(0);
    said.push(format!("{id}\n{entry}"));
    insta::assert_snapshot!(steady(&said.join("\n\n")));
}

/// The node of a pod that ended goes, and the pod with it, before the proof is
/// over: what it said stays, a pass as well as a miss, and so does what is
/// known of the server that it measured.
#[tokio::test(flavor = "multi_thread")]
async fn a_result_outlives_its_pod() {
    let classes = format!("{CHAT}{BATCH}");
    let mut world = World::of(&starting(&[("answers", &classes)], |charter| charter));
    for n in 1..=3 {
        world.says().await;
        assert_eq!(world.on.started().len(), n);
        world.on.drops_what_ended();
        world.on.has().replaced = Some(minute(n * 10 - 1));
        world.starts_again();
        world.on.measures(100);
    }
    world.goes_on_alone(4).await;
    assert_eq!(world.on.started().len(), 3);
    let placed = world.placed("answers").await.unwrap();
    assert_eq!(placed.versions[0].phase, ModelPhase::Serving);

    let mut world = World::of(&alone());
    world.says().await;
    world.on.measures(91);
    world.hold("platform/lab/platform.yaml", Gate::Pending);
    world.says().await;
    world.on.drops_what_ended();
    world.on.has().jobs.clear();
    world.starts_again();
    world.lets_go();
    world.goes_on_alone(3).await;
    assert_eq!(world.on.started().len(), 1);
    assert!(world.is_stopped().await);
    // Its entry has it now, so nothing else keeps it.
    world.on.has().gone = vec!["answers".into()];
    world.goes_on_alone(1).await;
    assert!(world.on.has().kept.is_empty());
}

/// Another caller is let in by the same proof: its entry follows the file, and
/// no part is run again.
#[tokio::test(flavor = "multi_thread")]
async fn another_caller_throws_no_proof_away() {
    let classes = format!("{CHAT}{BATCH}");
    let world = World::of(&starting(&[("answers", &classes)], |charter| charter));
    world.says().await;
    world.on.measures(100);
    world.says().await;
    let caller = |name: &str| model("answers", &classes).replace("helpdesk/web", name);
    world.commit(&text(MODEL, caller("helpdesk/chat")), "Another caller");
    let mut said = vec![world.says().await];
    said.push(world.open().await[0].change.number.to_string());
    world.goes_on(2).await;
    let is_called_by = async |name: &str| {
        let placed = world.placed("answers").await.unwrap();
        assert_eq!(placed.callers[0].to_string(), format!("pod:{name}"));
        placed.versions[0].phase
    };
    assert_eq!(is_called_by("helpdesk/chat").await, ModelPhase::Proving);
    world.on.measures(100);
    world.goes_on_alone(1).await;

    // One comes once all is measured, and before the change is merged.
    world.on.measures(100);
    world.hold("changelog/", Gate::Pending);
    world.goes_on_alone(2).await;
    world.commit(&text(MODEL, caller("helpdesk/bot")), "A third caller");
    world.goes_on(2).await;
    world.lets_go();
    world.goes_on(5).await;
    assert_eq!(is_called_by("helpdesk/bot").await, ModelPhase::Serving);
    let all = ["chat-1", "batch-1", "1"].map(|part| format!("answers: {part}"));
    assert_eq!(parts(&world), all);
    assert_eq!(world.proofs().await.len(), 1);
    insta::assert_snapshot!(steady(&said.join("\n\n")));
}

/// A question about hours that was withdrawn is over: the model is placed anew
/// for a file that promises something else, and ops are asked again. Another
/// caller alone withdraws nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawn_question_about_hours_is_asked_again() {
    let little = |charter: String| charter.replace("gpuHoursPerWeek: 40", "gpuHoursPerWeek: 1");
    let world = World::of(&starting(&[("answers", CHAT)], little));
    world.goes_on_alone(3).await;
    let asked = async || {
        let asked = world.decisions().await.into_iter();
        asked
            .map(|(id, d)| (id.as_str()[id.as_str().len() - 2..].to_owned(), d.is_open()))
            .collect::<Vec<_>>()
    };
    assert_eq!(asked().await, [("-1".to_owned(), true)]);
    let caller = model("answers", CHAT).replace("helpdesk/web", "helpdesk/chat");
    world.commit(&text(MODEL, &*caller), "Another caller");
    world.goes_on(3).await;
    assert_eq!(asked().await, [("-1".to_owned(), true)]);
    world.commit(
        &text(MODEL, caller.replace("99%", "98%")),
        "A looser promise",
    );
    world.goes_on(5).await;
    let twice = [("-1".to_owned(), false), ("-2".to_owned(), true)];
    assert_eq!(asked().await, twice);

    // Retired, and accepted again with the same settings.
    let placed = world.main().await.platforms[&lab()].models.clone();
    world.commit(&Files::from([(MODEL.to_owned(), None)]), "Withdraw it");
    world.goes_on(3).await;
    assert!(world.placed("answers").await.is_none());
    let main = world.main().await;
    let again = with(&main, &text(MODEL, caller.replace("99%", "98%")));
    let again = placing(&again, placed);
    let changed = again
        .files
        .iter()
        .filter(|(p, b)| main.files.get(*p) != Some(*b));
    let changed = changed.map(|(path, bytes)| (path.clone(), Some(bytes.clone())));
    world.commit(&changed.collect(), "Accept it again");
    world.goes_on_alone(3).await;
    let thrice = [("-1", false), ("-2", false), ("-3", true)];
    assert_eq!(
        asked().await,
        thrice.map(|(id, open)| (id.to_owned(), open))
    );
    assert!(parts(&world).is_empty());
}

/// The change that takes a model off waits until Tenir sees what its proof
/// took, and stops the part that runs first: the entry has all of it.
#[tokio::test(flavor = "multi_thread")]
async fn no_cost_of_a_proof_is_lost() {
    // Its first Job began then, and is stopped while this runs.
    let runs_for = || {
        let now = jiff::Timestamp::now();
        now.duration_since(minute(10).as_jiff()).as_secs()
    };
    let least = runs_for();
    let world = World::of(&alone());
    world.says().await;
    world.says().await;
    world.on.has().unread = true;
    world.commit(&Files::from([(MODEL.to_owned(), None)]), "Withdraw it");
    let mut said = vec![world.says().await];
    world.goes_on(2).await;
    assert!(world.placed("answers").await.is_some());
    assert!(world.open().await.is_empty());
    world.on.has().unread = false;
    said.push(world.says().await);
    assert!(world.on.runs().is_none());
    assert!(world.open().await.is_empty());
    world.goes_on(3).await;
    assert!(world.placed("answers").await.is_none());
    let (_, entry) = world.proofs().await.remove(0);
    let cost = entry.split("gpu-time: ").nth(1).unwrap();
    let cost: i64 = cost.split(' ').next().unwrap().parse().unwrap();
    let most = runs_for() + 1;
    assert!(
        (least..=most).contains(&cost),
        "{least} <= {cost} <= {most}"
    );
    insta::assert_snapshot!(steady(&said.join("\n\n")));
}

/// A model that no proof can send its calls to holds no GPU: its server is
/// stopped, and its team reads what to change.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_can_never_be_proven_is_stopped() {
    let long = CHAT
        .replace("output: 300", "output: 1000")
        .replace("50ms", "4s");
    let world = World::of(&starting(&[("answers", &long)], |charter| charter));
    let mut said = vec![world.says().await];
    world.goes_on_alone(2).await;
    assert!(world.is_stopped().await);
    assert!(parts(&world).is_empty());
    let asked = world.decisions().await;
    let [question] = &asked.values().collect::<Vec<_>>()[..] else {
        panic!("one question: {asked:#?}");
    };
    assert_eq!(question.owner.to_string(), "team growth");
    for option in &question.options {
        said.push(format!("{}: {} {}", option.id, option.summary, option.cost));
    }
    world.on.has().gone = vec!["answers".into()];
    said.push(world.says().await);
    // The gate refuses such a file, and this one it takes.
    world.commit(&text(MODEL, model("answers", CHAT)), "Shorter answers");
    world.goes_on(3).await;
    world.on.has().gone.clear();
    world.goes_on_alone(2).await;
    assert_eq!(parts(&world), ["answers: chat-1"]);
    insta::assert_snapshot!(steady(&said.join("\n\n")));
}

/// A model waits for the door before its first part, and once it is open: both
/// are told in the same plain words, and ops look only once that lasts. What
/// the door learns later takes nothing back from a model that serves, and
/// neither does a keeper that starts again meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_serves_once_every_pod_of_the_door_knows_it() {
    let mut world = World::of(&alone());
    let it_lasts = |world: &mut World, lasts: bool| {
        world.keeper.apply_within = Duration::from_secs(if lasts { 0 } else { 300 });
    };
    world.door_lags(true);
    let mut said = vec![world.says().await];
    it_lasts(&mut world, true);
    said.push(world.says().await);
    it_lasts(&mut world, false);
    assert!(world.on.started().is_empty());
    world.door_lags(false);
    world.says().await;
    world.on.measures(100);
    world.says().await;
    world.door_lags(true);
    world.goes_on(2).await;
    let placed = world.placed("answers").await.unwrap();
    assert_eq!(placed.versions[0].phase, ModelPhase::Serving);
    said.push(world.says().await);
    it_lasts(&mut world, true);
    said.push(world.says().await);
    world.door_lags(false);
    let serves = world.says().await;
    assert!(serves.starts_with("serves its callers on lab at `"));
    world.door_lags(true);
    assert_eq!(world.says().await, serves);
    world.starts_again();
    world.door_lags(true);
    said.push(world.says().await);
    it_lasts(&mut world, true);
    said.push(world.says().await);
    assert!(said[4..].iter().all(|says| says.starts_with(&serves)));
    world.door_lags(false);
    assert_eq!(world.says().await, serves);
    insta::assert_snapshot!(said.join("\n\n"));
}

// What the callers get.

/// `n` hours after the last full hour.
fn hour(n: i64) -> jiff::Timestamp {
    static LAST: OnceLock<jiff::Timestamp> = OnceLock::new();
    let last = LAST.get_or_init(|| {
        let now = jiff::Timestamp::now().as_second();
        jiff::Timestamp::from_second(now - now % 3_600).unwrap()
    });
    *last + jiff::SignedDuration::from_hours(n)
}

/// `13:00`, that long after.
fn clock(n: i64) -> String {
    hour(n).strftime("%H:%M").to_string()
}

/// `said` without what differs from one run to the next, the hours too.
fn timeless(said: &str) -> String {
    let is_time = |at: &str| {
        let digits = at.bytes().enumerate().all(|(n, c)| match n {
            2 => c == b':',
            _ => c.is_ascii_digit(),
        });
        at.len() == 5 && digits
    };
    let words = said.split(' ').map(|word| {
        let time = word.trim_start_matches('(');
        if is_time(time) {
            word.replace(time, "<time>")
        } else {
            word.to_owned()
        }
    });
    let said = words.collect::<Vec<_>>().join(" ");
    let mut parts = said.split(" UTC on ");
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        // The day is another than today's near midnight alone.
        out.push_str(" UTC");
        out.push_str(&part[10..]);
    }
    out
}

/// A model that is open, and a Prometheus with what its callers get.
struct Serving {
    world: World,
    numbers: Numbers,
    server: wiremock::MockServer,
}

impl Serving {
    async fn new() -> Self {
        let classes = format!("{CHAT}{BATCH}");
        let models = [("answers", classes.as_str())];
        let world = World::of(&starting(&models, |charter| charter));
        for _ in 0..3 {
            world.says().await;
            world.on.measures(100);
        }
        world.goes_on_alone(3).await;
        let numbers = Numbers::default();
        let placed = world.placed("answers").await.unwrap();
        assert_eq!(placed.versions[0].phase, ModelPhase::Serving);
        numbers.says().version.clone_from(&placed.versions[0].id);
        let server = numbers.serve().await;
        // It opened long before the hours that the tests are about.
        numbers.says().clock = Some(hour(5) + jiff::SignedDuration::from_mins(30));
        Self {
            world,
            numbers,
            server,
        }
    }

    /// The keeper starts again, and has looked.
    async fn looks(&mut self) -> WorkloadView {
        self.world.starts_again();
        self.world.on.has().prometheus = Some(self.server.uri());
        for _ in 0..500 {
            let view = self.view().await;
            if !view.because.contains("has not looked yet") {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the keeper never looked");
    }

    /// The same keeper asks again some minutes later, and says something else.
    async fn asks_again(&mut self) -> WorkloadView {
        let before = self.view().await.because;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(360)).await;
        tokio::time::resume();
        for _ in 0..500 {
            let view = self.view().await;
            if view.because != before {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("it says the same: {before}");
    }

    async fn view(&self) -> WorkloadView {
        let (_, view) = self.world.view("answers").await;
        view.expect("the model is there")
    }

    /// When its proof was over.
    async fn proven_at(&self) -> jiff::Timestamp {
        let entries = self.world.main().await.changelog.into_values();
        let steps = entries.flat_map(|entry| entry.steps);
        let over = steps.filter_map(|step| {
            let is_proof = step.checks.iter().any(|check| check.name.contains("chat"));
            step.finished_at.filter(|_| is_proof)
        });
        over.map(|at| at.as_jiff()).max().unwrap()
    }

    /// Nobody is asked anything, however long it goes on.
    async fn asks_nobody(&self) {
        self.world.goes_on_alone(3).await;
        let decisions = self.world.decisions().await;
        assert!(decisions.is_empty(), "{decisions:#?}");
        assert!(self.world.open().await.is_empty());
    }
}

/// A view as `tenir status` has it, with the numbers behind it.
fn shown(view: &WorkloadView) -> String {
    let mut said = format!("{:?}: {}", view.state, view.because);
    for line in &view.card {
        said.push_str(&format!("\n  {}: {}", line.label, line.value));
    }
    timeless(&said)
}

/// Whether a model is kept comes from the numbers of its callers, and never
/// before the keeper has looked. What says nothing of the promise takes nothing
/// from it, and raises no alarm.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_is_kept_by_what_its_callers_get() {
    let mut serving = Serving::new().await;
    let mut said = Vec::new();
    said.push(("not looked yet", shown(&serving.view().await)));

    let kept = serving.looks().await;
    assert_eq!(kept.state, WorkloadState::Kept);
    said.push(("kept", shown(&kept)));

    // The callers of one in twenty calls leave: an ordinary hour of a chat.
    serving.numbers.says().left = vec![(hour(4), hour(6))];
    let left = serving.looks().await;
    assert_eq!(left.state, WorkloadState::Kept);
    said.push(("callers left", shown(&left)));
    serving.numbers.says().left = Vec::new();

    serving.numbers.says().quiet = vec![(hour(4), hour(6))];
    let quiet = serving.looks().await;
    assert_eq!(quiet.state, WorkloadState::Kept);
    said.push(("few calls", shown(&quiet)));
    serving.numbers.says().quiet = vec![(hour(-30), hour(6))];
    let quiet = serving.looks().await;
    assert_eq!(quiet.state, WorkloadState::Kept);
    said.push(("few calls all day", shown(&quiet)));
    serving.numbers.says().quiet = Vec::new();

    // A keeper that starts again and cannot see does not say that it is kept.
    serving.numbers.says().silent = true;
    let blind = serving.looks().await;
    assert_eq!(blind.state, WorkloadState::Unmet);
    let there = serving.server.uri();
    said.push(("Tenir cannot see", shown(&blind).replace(&there, "<there>")));

    assert!(serving.world.decisions().await.is_empty());
    assert!(serving.world.open().await.is_empty());
    let said = said.iter().map(|(of, said)| format!("# {of}\n{said}"));
    insta::assert_snapshot!(said.collect::<Vec<_>>().join("\n\n"));
}

/// A promise that is not kept in two hours one after the other is one question
/// for the team, though the keeper starts again at each point. It changes
/// nothing that serves, is taken back once the promise is kept for as long, and
/// is not asked again right after an answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_promise_that_is_not_kept_is_asked_about_once() {
    let mut serving = Serving::new().await;
    let mut said = Vec::new();
    let version = serving.numbers.says().version.clone();
    let id = |n: u32| format!("promise-growth-answers-{version}-{n}");
    let steady = |text: String| timeless(&text).replace(&version, "<version>");
    let serves = serving.world.main().await.files;

    // One hour is not two.
    serving.numbers.says().slow = vec![(hour(4), hour(8))];
    let once = serving.looks().await;
    assert_eq!(once.state, WorkloadState::Unmet);
    said.push(("one hour", steady(shown(&once))));
    serving.world.goes_on_alone(2).await;
    assert!(serving.world.open().await.is_empty());

    serving.numbers.says().slow = vec![(hour(3), hour(8))];
    serving.world.hold("decisions/promise-", Gate::Pending);
    let twice = serving.looks().await;
    said.push(("two hours", steady(shown(&twice))));
    let open = serving.world.open().await;
    assert_eq!(open.len(), 1);
    // The keeper that starts again leaves it as it is, before it has looked too.
    serving.world.starts_again();
    serving.world.goes_on_alone(2).await;
    serving.looks().await;
    let still = serving.world.open().await;
    assert_eq!((still.len(), &still[0].change), (1, &open[0].change));
    serving.world.lets_go();
    serving.world.goes_on_alone(2).await;

    let decisions = serving.world.decisions().await;
    let asked = &decisions[&id(1)];
    assert_eq!(decisions.len(), 1);
    assert!(asked.is_open());
    let mut text = asked.question.clone();
    for option in &asked.options {
        text.push_str(&format!(
            "\n{}: {} {}",
            option.id, option.summary, option.cost
        ));
    }
    said.push((
        "what is asked",
        steady(format!("{text}\n{}", asked.fallback)),
    ));
    // Nothing that serves was touched.
    let mut now = serving.world.main().await.files;
    now.remove(&format!("decisions/{}.yaml", id(1)));
    assert_eq!(now, serves);
    let view = serving.looks().await;
    said.push(("the question is open", steady(shown(&view))));
    serving.world.starts_again();
    said.push((
        "the keeper starts again",
        steady(shown(&serving.view().await)),
    ));
    serving.looks().await;
    serving.world.goes_on_alone(2).await;
    assert_eq!(serving.world.decisions().await.len(), 1);
    assert!(serving.world.open().await.is_empty());

    // One hour that is kept takes nothing back, and two do.
    let half = jiff::SignedDuration::from_mins(30);
    serving.numbers.says().slow = vec![(hour(3), hour(5))];
    serving.numbers.says().clock = Some(hour(6) + half);
    let better = serving.looks().await;
    assert_eq!(better.state, WorkloadState::Unmet);
    said.push(("one hour is kept again", steady(shown(&better))));
    assert!(serving.world.open().await.is_empty());
    serving.numbers.says().clock = Some(hour(7) + half);
    let view = serving.looks().await;
    said.push(("two hours are kept again", steady(view.because)));
    serving.world.goes_on_alone(3).await;
    let withdrawn = serving.world.decisions().await[&id(1)].withdrawn.clone();
    said.push(("why it is withdrawn", steady(withdrawn.unwrap().why)));
    assert_eq!(serving.looks().await.state, WorkloadState::Kept);

    // The next time is another question, and an answer holds.
    serving.numbers.says().slow = vec![(hour(8), hour(20))];
    serving.numbers.says().clock = Some(hour(10) + half);
    serving.looks().await;
    serving.world.goes_on_alone(3).await;
    serving.world.answers(&id(2), "leave").await;
    let left = serving.looks().await;
    let today = jiff::Timestamp::now().strftime("%Y-%m-%d").to_string();
    let then = jiff::Timestamp::now() + jiff::SignedDuration::from_hours(30 * 24);
    let then = then.strftime("%Y-%m-%d").to_string();
    let left = shown(&left)
        .replace(&today, "<today>")
        .replace(&then, "<then>");
    said.push(("it is left as it is", steady(left)));
    serving.world.goes_on_alone(3).await;
    assert_eq!(serving.world.decisions().await.len(), 2);
    assert!(serving.world.open().await.is_empty());

    // What is asked about another class later takes no answer from this one.
    let mut other = serving.world.decisions().await[&id(1)].clone();
    other.cause = other.cause.replace("/1/", "/3/");
    other.cause = other.cause.replace("/chat", "/documents");
    let file = serde_saphyr::to_string(&other).unwrap();
    let path = format!("decisions/{}.yaml", id(3));
    let file = Files::from([(path, Some(file.into_bytes()))]);
    serving.world.commit(&file, "Another class");
    let left = serving.looks().await;
    serving.world.goes_on_alone(3).await;
    assert_eq!(serving.world.decisions().await.len(), 3);
    assert!(serving.world.open().await.is_empty());
    assert!(left.because.contains("growth left it so on"), "{left:?}");

    // What was asked says nothing of later hours: neither since when a promise
    // is missed, nor that it still is once it was kept.
    serving.numbers.says().slow = vec![(hour(8), hour(12)), (hour(14), hour(20))];
    serving.numbers.says().clock = Some(hour(15) + half);
    let again = serving.looks().await;
    assert_eq!(again.state, WorkloadState::Unmet);
    let since = format!("since {} UTC", clock(14));
    assert!(again.because.contains(&since), "{again:?}");
    serving.numbers.says().slow = vec![(hour(8), hour(12))];
    serving.numbers.says().quiet = vec![(hour(13), hour(50))];
    serving.numbers.says().clock = Some(hour(20) + half);
    let quiet = serving.looks().await;
    assert_eq!(quiet.state, WorkloadState::Kept, "{quiet:?}");
    let kept = format!("last judged, {} to {} UTC", clock(12), clock(13));
    assert!(quiet.because.contains(&kept), "{quiet:?}");
    // Where no hour of a day tells, what was asked is the last that is known.
    serving.numbers.says().clock = Some(hour(40) + half);
    let quiet = serving.looks().await;
    assert_eq!(quiet.state, WorkloadState::Unmet, "{quiet:?}");
    let asked = "missed its promise when growth was asked about it, on 20";
    assert!(quiet.because.contains(asked), "{quiet:?}");

    let said = said.iter().map(|(of, said)| format!("# {of}\n{said}"));
    insta::assert_snapshot!(said.collect::<Vec<_>>().join("\n\n"));
}

/// A server that is away is that, for ops, and never a promise that the team
/// did not keep: neither while it is away nor by the hours in which it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_is_away_is_no_promise_that_was_missed() {
    let mut serving = Serving::new().await;
    let version = serving.numbers.says().version.clone();
    let mut said = Vec::new();
    serving.numbers.says().slow = vec![(hour(3), hour(8))];
    // The pod that went is gone since, and the keeper never saw it.
    let half = jiff::SignedDuration::from_mins(30);
    serving.numbers.says().restarted = vec![hour(3) + jiff::SignedDuration::from_mins(40)];
    serving.numbers.says().replaced = Some(hour(4) + half);
    serving.numbers.says().clock = Some(hour(4) + half);
    let back = serving.looks().await;
    assert_eq!(back.state, WorkloadState::Kept, "{back:?}");
    said.push(("it was away in one hour", shown(&back)));
    serving.numbers.says().clock = Some(hour(5) + half);
    let back = serving.looks().await;
    assert_eq!(back.state, WorkloadState::Unmet, "{back:?}");
    serving.asks_nobody().await;
    said.push(("it was away in both hours", shown(&back)));
    serving.world.on.has().away = Some(Shown::default());
    let gone = serving.view().await;
    assert_eq!(gone.state, WorkloadState::Unmet);
    said.push(("it is gone", shown(&gone)));
    let starting = Shown {
        kserve: Some(Vec::new()),
        ..Shown::default()
    };
    serving.world.on.has().away = Some(starting);
    said.push(("it starts", shown(&serving.view().await)));
    assert!(serving.world.decisions().await.is_empty());
    assert!(serving.world.open().await.is_empty());
    let said = said.iter().map(|(of, said)| format!("# {of}\n{said}"));
    let said = said.collect::<Vec<_>>().join("\n\n");
    insta::assert_snapshot!(said.replace(&version, "<version>"));
}

/// While Prometheus does not answer, what the last hour said stands, the one
/// until then too, and with it the state: in a keeper that saw it, without a
/// start in between.
#[tokio::test]
async fn what_the_last_hour_said_stands_while_tenir_cannot_see() {
    let mut serving = Serving::new().await;
    let half = jiff::SignedDuration::from_mins(30);
    let until = |n: i64| {
        format!(
            "last judged, {0}:30 to {1}:30 UTC",
            &clock(n)[..2],
            &clock(n + 1)[..2]
        )
    };
    assert_eq!(serving.looks().await.state, WorkloadState::Kept);
    serving.numbers.says().silent = true;
    let blind = serving.asks_again().await;
    assert_eq!(blind.state, WorkloadState::Kept, "{blind:?}");
    assert!(blind.because.contains("Tenir has not seen"), "{blind:?}");
    assert!(blind.because.contains(&until(4)), "{blind:?}");

    // The last full hour was kept, and the one until now is not.
    serving.numbers.says().silent = false;
    serving.numbers.says().slow = vec![(hour(5), hour(9))];
    serving.numbers.says().clock = Some(hour(5) + half);
    let slow = serving.asks_again().await;
    assert_eq!(slow.state, WorkloadState::Unmet, "{slow:?}");
    serving.numbers.says().silent = true;
    let blind = serving.asks_again().await;
    assert_eq!(blind.state, WorkloadState::Unmet, "{blind:?}");
    let missed = format!("chat missed its promise when {}", until(4));
    assert!(blind.because.contains(&missed), "{blind:?}");
}

/// Hours in which the server went away do not hide the one before them.
#[tokio::test(flavor = "multi_thread")]
async fn a_missed_hour_stands_behind_those_that_tell_nothing() {
    let mut serving = Serving::new().await;
    serving.numbers.says().slow = vec![(hour(3), hour(8))];
    let minutes = jiff::SignedDuration::from_mins;
    serving.numbers.says().restarted = vec![hour(4) + minutes(30), hour(5) + minutes(10)];
    serving.numbers.says().clock = Some(hour(6) + minutes(5));
    let view = serving.looks().await;
    assert_eq!(view.state, WorkloadState::Unmet, "{view:?}");
    let missed = format!(
        "missed its promise when last judged, {} to {} UTC",
        clock(3),
        clock(4)
    );
    assert!(view.because.contains(&missed), "{view:?}");
    serving.asks_nobody().await;
}

/// An hour that nobody looked at is neither kept nor the middle of two that
/// were missed one after the other.
#[tokio::test(flavor = "multi_thread")]
async fn an_hour_that_nobody_looked_at_says_nothing() {
    let mut serving = Serving::new().await;
    serving.numbers.says().quiet = vec![(hour(4), hour(8))];
    serving.numbers.says().fails_for = Some(hour(5));
    let view = serving.looks().await;
    assert_eq!(view.state, WorkloadState::Unmet, "{view:?}");
    assert!(view.because.contains("has not read"), "{view:?}");

    // One whose numbers make no sense was looked at, and those before it are.
    serving.numbers.says().fails_for = None;
    serving.numbers.says().nonsense_for = Some(hour(5));
    let view = serving.looks().await;
    assert_eq!(view.state, WorkloadState::Kept, "{view:?}");
    let kept = format!("last judged, {} to {} UTC", clock(3), clock(4));
    assert!(view.because.contains(&kept), "{view:?}");
    serving.numbers.says().nonsense_for = None;

    serving.numbers.says().quiet = Vec::new();
    serving.numbers.says().slow = vec![(hour(-30), hour(8))];
    serving.numbers.says().fails_for = Some(hour(4));
    assert_eq!(serving.looks().await.state, WorkloadState::Unmet);
    serving.asks_nobody().await;
}

/// The hour in which a model was opened is no full one.
#[tokio::test(flavor = "multi_thread")]
async fn an_hour_that_began_before_a_model_was_open_does_not_count() {
    let mut serving = Serving::new().await;
    let minutes = jiff::SignedDuration::from_mins;
    serving.numbers.says().slow = vec![(hour(-30), hour(30))];
    // The first hour that began with it open, a minute after its proof.
    let open = serving.proven_at().await + minutes(1);
    let first = (-20..5).map(hour).find(|begins| *begins >= open).unwrap();
    serving.numbers.says().clock = Some(first + minutes(65));
    assert_eq!(serving.looks().await.state, WorkloadState::Unmet);
    serving.asks_nobody().await;
    serving.numbers.says().clock = Some(first + minutes(125));
    serving.looks().await;
    serving.world.goes_on_alone(3).await;
    assert_eq!(serving.world.decisions().await.len(), 1);
}

/// Before there is a time that counts, Tenir has not looked, and it does as soon
/// as there is one.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_was_opened_just_now_is_not_judged_yet() {
    let mut serving = Serving::new().await;
    let over = serving.proven_at().await;
    let seconds = jiff::SignedDuration::from_secs;
    serving.world.starts_again();
    serving.world.on.has().prometheus = Some(serving.server.uri());
    for after in [5, 47, 100] {
        serving.numbers.says().clock = Some(over + seconds(after));
        for _ in 0..10 {
            let view = serving.view().await;
            assert!(view.because.contains("has not looked yet"), "{view:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    serving.numbers.says().clock = Some(over + seconds(180));
    for _ in 0..500 {
        let view = serving.view().await;
        if !view.because.contains("has not looked yet") {
            assert!(view.because.contains("chat "), "{view:?}");
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the keeper never looked");
}

/// The last calls of its proof are none of its callers', though Prometheus reads
/// them after it.
#[tokio::test(flavor = "multi_thread")]
async fn the_calls_of_a_proof_are_not_its_callers() {
    let mut serving = Serving::new().await;
    let over = serving.proven_at().await;
    let minutes = jiff::SignedDuration::from_mins;
    serving.numbers.says().quiet = vec![(over + minutes(1), over + minutes(600))];
    serving.numbers.says().clock = Some(over + minutes(30));
    let view = serving.looks().await;
    assert!(view.because.contains("too few to tell"), "{view:?}");
}

/// Calls that fail hour after hour, because a pod of the model keeps going away
/// or while Prometheus does not read it, are no promise that the team missed,
/// and no model that is kept. Ops read why, until an hour is kept again.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_whose_pods_keep_going_away_is_for_ops() {
    let minutes = jiff::SignedDuration::from_mins;
    let mut said = Vec::new();
    let serving = &mut Serving::new().await;
    for (what, why) in [
        (
            "the server starts again",
            "a pod of the model keeps going away",
        ),
        (
            "the router starts again",
            "a pod of the model keeps going away",
        ),
        (
            "the router is down for long",
            "a pod of the model keeps going away",
        ),
        (
            "the server is not read",
            "Prometheus does not read every pod",
        ),
    ] {
        let version = serving.numbers.says().version.clone();
        let each: Vec<_> = (3..8).map(|n| hour(n) + minutes(20)).collect();
        *serving.numbers.says() = numbers::Says {
            version,
            slow: vec![(hour(3), hour(8))],
            ..numbers::Says::default()
        };
        match what {
            "the server starts again" => serving.numbers.says().restarted = each,
            "the router starts again" => serving.numbers.says().router_restarted = each,
            "the server is not read" => serving.numbers.says().no_server = true,
            _ => {
                let down = (4..9).map(|n| (hour(n) - minutes(20), hour(n) + minutes(5)));
                serving.numbers.says().router_down = down.collect();
                let back = (4..9).map(|n| hour(n) + minutes(6));
                serving.numbers.says().router_restarted = back.collect();
            }
        }
        // One such hour takes nothing from the model.
        serving.numbers.says().clock = Some(hour(4) + minutes(30));
        let once = serving.looks().await;
        assert_eq!(once.state, WorkloadState::Kept, "{what}: {once:?}");
        for n in [5, 7] {
            serving.numbers.says().clock = Some(hour(n) + minutes(30));
            let view = serving.looks().await;
            assert_eq!(view.state, WorkloadState::Unmet, "{what}: {view:?}");
            let since = format!("since {} UTC", clock(3));
            assert!(view.because.contains(&since), "{what}: {view:?}");
            assert!(view.because.contains(why), "{what}: {view:?}");
            serving.asks_nobody().await;
            if n == 5 {
                said.push(format!("# {what}\n{}", timeless(&view.because)));
            }
        }
        // The router does not answer now either.
        serving.numbers.says().clock = Some(hour(6) + minutes(2));
        let view = serving.looks().await;
        assert_eq!(view.state, WorkloadState::Unmet, "{what}: {view:?}");
        assert!(view.because.contains(why), "{what}: {view:?}");
        serving.numbers.says().no_server = false;
        serving.numbers.says().clock = Some(hour(9) + minutes(30));
        let again = serving.looks().await;
        assert_eq!(again.state, WorkloadState::Kept, "{what}: {again:?}");
    }
    let version = serving.numbers.says().version.clone();
    insta::assert_snapshot!(said.join("\n\n").replace(&version, "<version>"));
}

/// A keeper that never saw a model has nothing that could stand.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_was_never_seen_is_not_kept() {
    let mut serving = Serving::new().await;
    serving.numbers.says().empty = true;
    let view = serving.looks().await;
    assert_eq!(view.state, WorkloadState::Unmet, "{view:?}");
    let blind = "Tenir cannot see what they get: Prometheus gets no new numbers of the model";
    assert!(view.because.contains(blind), "{view:?}");
    assert!(!view.because.contains("since"), "{view:?}");
}

/// Hours that were read are not given up for older ones when the one before
/// them cannot be.
#[tokio::test]
async fn hours_that_were_read_stand() {
    let mut serving = Serving::new().await;
    let half = jiff::SignedDuration::from_mins(30);
    serving.numbers.says().clock = Some(hour(4) + half);
    assert_eq!(serving.looks().await.state, WorkloadState::Kept);
    serving.numbers.says().slow = vec![(hour(4) + half, hour(9))];
    serving.numbers.says().fails_for = Some(hour(4));
    serving.numbers.says().clock = Some(hour(5) + half);
    let slow = serving.asks_again().await;
    // From 20:00 UTC on, the day of that hour comes between the two.
    let since = format!("since {} UTC", clock(4));
    assert!(slow.because.contains(&since), "{slow:?}");
    assert!(slow.because.contains(" or earlier: "), "{slow:?}");
}
