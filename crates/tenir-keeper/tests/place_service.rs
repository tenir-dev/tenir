// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An accepted service on its way from its merge to kept, and what may happen
//! to it meanwhile: a proof that fails, a Job that is gone, a file that
//! changes, a pull request that somebody closes, a keeper that starts again.
//! The gate is the one of `tenir verify` over what the renderer writes. The
//! cluster is what the test makes of the record's files, and nothing here runs
//! on one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::{CronJob, Job};
use k8s_openapi::api::core::v1::{Pod, Service};
use serde_json::{Value, json};
use tempfile::TempDir;
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine, Target};
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::{Identity, Workdir};
use tenir_githost::{ChangeStatus, Files, Gate, GitHost};
use tenir_keeper::adopt::Found as OnTheCluster;
use tenir_keeper::checks::scenario::{ScenarioOutcome, ScenarioPlan, Scenarios};
use tenir_keeper::declare::Declaration;
use tenir_keeper::execute::{Checker, platform_files};
use tenir_keeper::plan::{Inputs, plan};
use tenir_keeper::service::on_cluster::{Answer, OnCluster, Shown};
use tenir_keeper::service_proof::{Kind, ScenarioSeen, Seen, Why, line_within};
use tenir_keeper::state::{WorkloadState, WorkloadView};
use tenir_keeper::trial::{Progress as TrialProgress, Trials, Wrap};
use tenir_keeper::{GitDir, Keeper, Status};
use tenir_packs::gate::Said;
use tenir_packs::model::Step;
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, CheckResult};
use tenir_record::platform::Component;
use tenir_record::service::{PlacedService, ServicePhase};
use tenir_record::values::Timestamp;
use tenir_record::{Name, Snapshot};

const CHARTER: &str = "charter/lab.yaml";
const CHECKOUT: &str = "workloads/shop/checkout/workload.yaml";
const BROWSE: &str = "workloads/shop/checkout/scenarios/browse/scenario.yaml";
const REPORT: &str = "workloads/shop/report/workload.yaml";
const PROOF: &str = "checkout-a49eb7ec-proof-1";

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

struct Passes;

impl Checker for Passes {
    async fn check(&self, _: &Name, _: &Component, _: &Pack, step: &Step) -> Vec<CheckRecord> {
        vec![CheckRecord {
            name: step.id.to_string(),
            result: CheckResult::Passed,
            at: Timestamp::now(),
            evidence: "ready".into(),
        }]
    }

    async fn survey(&self, _: &Name, _: &Component, _: &Pack) -> OnTheCluster {
        OnTheCluster::Nothing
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
                wrapped: format!("ghcr.io/acme/agents/report:wrap-2-2@sha256:{}", "e".repeat(64)),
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

/// The namespace of the shop's services, and a clock.
struct InTheShop {
    now: Timestamp,
    shown: Shown,
    /// The guard as Argo CD applied it last.
    guard: String,
    unread: bool,
    /// Somebody else made the namespace.
    taken: bool,
    /// Every proof that was started, in order.
    started: Vec<String>,
}

#[derive(Clone)]
struct OnLab(Arc<Mutex<InTheShop>>);

impl OnLab {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(InTheShop {
            now: Timestamp::parse("2026-12-26T14:00:00Z").unwrap(),
            shown: Shown::default(),
            guard: String::new(),
            unread: false,
            taken: false,
            started: Vec::new(),
        })))
    }

    fn has(&self) -> MutexGuard<'_, InTheShop> {
        self.0.lock().unwrap()
    }

    fn later(&self, minutes: i64) {
        let mut there = self.has();
        let now = there.now.as_jiff() + jiff::SignedDuration::from_mins(minutes);
        there.now = Timestamp::from_jiff(now);
    }

    /// Argo CD applies what `record` has of services.
    fn applies(&self, record: &Snapshot) {
        let mut there = self.has();
        let now = there.now.to_string();
        let (mut deployments, mut schedules) = (Vec::new(), Vec::new());
        let mut addresses = Vec::new();
        let created: k8s_openapi::apimachinery::pkg::apis::meta::v1::Time =
            serde_json::from_value(json!(now)).unwrap();
        there.guard = String::new();
        for (path, bytes) in &record.files {
            let text = std::str::from_utf8(bytes).unwrap_or_default();
            if path == "platform/lab/system/tenir-services-shop/guard.yaml" {
                text.clone_into(&mut there.guard);
            }
            if !path.starts_with("platform/lab/services/") {
                continue;
            }
            for object in serde_saphyr::from_multiple::<Value>(text).unwrap() {
                let called = object["metadata"]["name"].as_str().unwrap().to_owned();
                if object["kind"] == "Deployment" {
                    let mut new: Deployment = serde_json::from_value(object).unwrap();
                    let mut old = there.shown.deployments.iter();
                    let old = old.find(|d| d.metadata.name.as_deref() == Some(&called));
                    new.metadata.creation_timestamp = match old {
                        Some(old) => old.metadata.creation_timestamp.clone(),
                        None => Some(created.clone()),
                    };
                    new.status = old.and_then(|d| d.status.clone());
                    deployments.push(new);
                } else if object["kind"] == "CronJob" {
                    let mut new: CronJob = serde_json::from_value(object).unwrap();
                    let mut old = there.shown.schedules.iter();
                    let old = old.find(|s| s.metadata.name.as_deref() == Some(&called));
                    new.metadata.creation_timestamp = match old {
                        Some(old) => old.metadata.creation_timestamp.clone(),
                        None => Some(created.clone()),
                    };
                    schedules.push(new);
                } else if object["kind"] == "Service" {
                    let mut new: Service = serde_json::from_value(object).unwrap();
                    let mut old = there.shown.addresses.iter();
                    let old = old.find(|s| s.metadata.name.as_deref() == Some(&called));
                    new.metadata.creation_timestamp = match old {
                        Some(old) => old.metadata.creation_timestamp.clone(),
                        None => Some(created.clone()),
                    };
                    addresses.push(new);
                }
            }
        }
        there.shown.deployments = deployments;
        there.shown.schedules = schedules;
        there.shown.addresses = addresses;
    }

    /// So many copies of every version answer.
    fn answer(&self, ready: i32) {
        for deployment in &mut self.has().shown.deployments {
            let status = json!({ "readyReplicas": ready });
            deployment.status = Some(serde_json::from_value(status).unwrap());
        }
    }

    /// So many copies of `service` alone.
    fn answers(&self, service: &str, ready: i32) {
        for deployment in &mut self.has().shown.deployments {
            let called = deployment.metadata.name.as_deref().unwrap_or_default();
            if called.starts_with(&format!("{service}-")) {
                let status = json!({ "readyReplicas": ready });
                deployment.status = Some(serde_json::from_value(status).unwrap());
            }
        }
    }

    /// The copies of `shop/checkout` wait for a Secret, or no longer.
    fn lacks_its_secret(&self, lacks: bool) {
        let mut there = self.has();
        there.shown.pods.clear();
        if lacks {
            let pod = json!({
                "metadata": { "name": "checkout-a49eb7ec-7d9-x", "labels": {
                    "tenir.dev/service": "checkout", "tenir.dev/version": "a49eb7ec",
                } },
                "status": { "phase": "Pending", "containerStatuses": [{
                    "name": "service", "image": "", "imageID": "", "ready": false, "restartCount": 0,
                    "state": { "waiting": {
                        "reason": "CreateContainerConfigError",
                        "message": "secret \"shop-stripe\" not found",
                    } },
                }] },
            });
            let pod = serde_json::from_value(pod).unwrap();
            there.shown.pods.push(pod);
        }
    }

    fn jobs(&self) -> Vec<String> {
        let there = self.has();
        let names = there.shown.jobs.iter();
        names.filter_map(|j| j.metadata.name.clone()).collect()
    }

    fn started(&self) -> Vec<String> {
        self.has().started.clone()
    }

    /// The Job ends, and its pod left these letters for each scenario.
    fn ends(&self, job: &str, letters: &[(&str, &str)]) {
        let runs = letters.iter().map(|(_, l)| l.len()).max().unwrap_or(0) as u32;
        let must_pass = if runs > 1 { 4 } else { 1 };
        let passes = |l: &str| l.matches('p').count() as u32 >= must_pass;
        let seen = Seen {
            rounds: runs,
            must_pass,
            scenarios: letters
                .iter()
                .map(|(name, letters)| ScenarioSeen {
                    name: (*name).to_owned(),
                    rounds: (*letters).to_owned(),
                    longest_ms: Some(42),
                    why: letters
                        .find('f')
                        .map(|at| Why {
                            kind: Kind::Status,
                            round: at as u32 + 1,
                            why: "GET `/items` answered 502, and the scenario wants 200".into(),
                        })
                        .into_iter()
                        .collect(),
                    untold: None,
                })
                .collect(),
            ..Seen::default()
        };
        self.over(
            job,
            letters.iter().all(|(_, l)| passes(l)),
            &line_within(&seen),
        );
    }

    fn over(&self, called: &str, passed: bool, message: &str) {
        let mut there = self.has();
        let now = there.now.to_string();
        let mut jobs = there.shown.jobs.iter_mut();
        let job = jobs
            .find(|j| j.metadata.name.as_deref() == Some(called))
            .unwrap_or_else(|| panic!("no Job {called}"));
        let status = if passed {
            json!({ "succeeded": 1, "completionTime": now })
        } else {
            json!({ "failed": 1, "conditions": [{
                "type": "Failed", "status": "True", "reason": "BackoffLimitExceeded",
                "message": "Job has reached the specified backoff limit", "lastTransitionTime": now,
            }] })
        };
        job.status = Some(serde_json::from_value(status).unwrap());
        let pod: Pod = serde_json::from_value(json!({
            "metadata": { "name": format!("{called}-x"), "labels": { "job-name": called } },
            "status": { "phase": "Succeeded", "containerStatuses": [{
                "name": "check", "image": "", "imageID": "", "ready": false, "restartCount": 0,
                "state": { "terminated": { "exitCode": i32::from(!passed), "message": message } },
            }] },
        }))
        .unwrap();
        there.shown.pods.push(pod);
    }

    /// Kubernetes runs a round of the schedule of `service`, which ends so.
    fn round(&self, service: &str, letters: &[(&str, &str)]) {
        let called = {
            let mut there = self.has();
            let mut schedules = there.shown.schedules.iter();
            let schedule = format!("{service}-check");
            let schedule = schedules
                .find(|s| s.metadata.name.as_deref() == Some(&schedule))
                .expect("the schedule");
            let template = schedule.spec.job_template.clone();
            let called = format!("{service}-check-{}", there.now.as_jiff().as_second() / 60);
            let mut job = Job {
                metadata: template.metadata.unwrap(),
                spec: template.spec,
                status: None,
            };
            job.metadata.name = Some(called.clone());
            there.shown.jobs.push(job);
            called
        };
        self.ends(&called, letters);
    }
}

impl OnCluster for OnLab {
    fn now(&self) -> Timestamp {
        self.has().now
    }

    fn shown<'a>(&'a self, team: &'a Name) -> Answer<'a, Shown> {
        assert_eq!(team.as_str(), "shop");
        let there = self.has();
        let shown = if there.unread {
            Err("503".to_owned())
        } else {
            Ok(there.shown.clone())
        };
        Box::pin(async move { shown })
    }

    fn is_taken<'a>(&'a self, _: &'a Name) -> Answer<'a, bool> {
        let theirs = self.has().taken;
        Box::pin(async move { Ok(theirs) })
    }

    fn scales(&self) -> Answer<'_, bool> {
        Box::pin(async { Ok(true) })
    }

    fn guarded<'a>(&'a self, _: &'a Name) -> Answer<'a, ()> {
        let there = !self.has().guard.is_empty();
        Box::pin(async move { there.then_some(()).ok_or_else(|| "no guard".to_owned()) })
    }

    /// As the API server does behind the guard: only for a version and a
    /// promise that the guard names.
    fn start<'a>(&'a self, _: &'a Name, job: &'a Job) -> Answer<'a, ()> {
        let mut there = self.has();
        let called = job.metadata.name.clone().unwrap();
        assert!(
            !there
                .shown
                .jobs
                .iter()
                .any(|j| j.metadata.name.as_ref() == Some(&called))
        );
        let labels = job.metadata.labels.as_ref().unwrap();
        let named = ["tenir.dev/version", "tenir.dev/promise"];
        let named = named.iter().all(|l| there.guard.contains(&labels[*l]));
        let started = if named {
            let mut job = job.clone();
            let now = json!(there.now.to_string());
            job.metadata.creation_timestamp = Some(serde_json::from_value(now).unwrap());
            there.started.push(called);
            there.shown.jobs.push(job);
            Ok(())
        } else {
            Err("the guard refuses it".to_owned())
        };
        Box::pin(async move { started })
    }

    fn delete<'a>(&'a self, _: &'a Name, job: &'a Job) -> Answer<'a, ()> {
        let job = job.metadata.name.as_deref().unwrap();
        assert!(job.contains("-proof-"), "{job} is no proof of the keeper's");
        let mut there = self.has();
        let of = |pod: &Pod| {
            let labels = pod.metadata.labels.as_ref();
            labels.and_then(|l| l.get("job-name")).map(String::as_str) == Some(job)
        };
        there
            .shown
            .jobs
            .retain(|j| j.metadata.name.as_deref() != Some(job));
        there.shown.pods.retain(|pod| !of(pod));
        Box::pin(async { Ok(()) })
    }
}

fn inputs() -> Inputs {
    Inputs {
        keeper_image: "ghcr.io/tenir-dev/tenir:0.10.0".into(),
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: "https://github.com/acme/record.git".into(),
        default_storage_class: Some("standard".into()),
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

/// The record of a cluster with nothing but its own Argo CD and Tenir, whose
/// one workload, the service `shop/checkout`, was just accepted. With a task beside
/// it, the cluster has what tasks run on too, and the task is accepted as well.
fn record(task: bool) -> Snapshot {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees");
    let (mut record, errors) = Snapshot::from_dir(&root.join("services-serving")).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    // Tenir's own Argo CD gets the services' application by a change of its
    // settings, which this build does not plan before a service is placed.
    let charter = String::from_utf8(record.files[CHARTER].clone()).unwrap();
    let charter = charter.replace("mayRun: [", "mustReuse: { gitops: argo-cd }\nmayRun: [");
    record = with(&record, &text(CHARTER, charter.clone()));
    record.platforms.get_mut(&lab()).unwrap().services.clear();
    if task {
        let charter = charter
            .replace("gitops: argo-cd }", "gitops: argo-cd, registry: ghcr.io/acme/agents }")
            .replace("mayRun: [", "mayRun: [{ type: task, sandbox: gvisor }, ")
            .replace(
                "allocations:\n",
                "allocations:\n  draft: { cpu: \"1\", memory: 2Gi, atOnce: 1, expiresAfter: 72h }\n",
            );
        let mut files = text(CHARTER, charter);
        files.extend(text(REPORT, task_file()));
        record = with(&record, &files);
        record.platforms.get_mut(&lab()).unwrap().services.clear();
    }
    let packs = Index::builtin().unwrap();
    let mut platform = record.platforms[&lab()].clone();
    platform.services.clear();
    platform.components = plan(&record, &lab(), &packs, &inputs())
        .components
        .into_iter()
        .map(|p| p.component)
        .collect();
    let files = platform_files(&record, &lab(), &packs, &platform).unwrap();
    with(&record, &files)
}

fn task_file() -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees");
    let file = root.join("models-with-volumes/workloads/growth/answers-eval/workload.yaml");
    std::fs::read_to_string(file)
        .unwrap()
        .replace("team: growth", "team: shop")
}

fn identity(name: &str) -> Identity {
    Identity {
        name: name.into(),
        email: format!("{name}@example.test"),
    }
}

/// What the gate does with a change that touches a path, where it is not what
/// `tenir verify` says.
type Held = Arc<Mutex<BTreeMap<&'static str, Gate>>>;

/// The gate as `tenir verify` runs it, in a build that runs services.
fn gate(held: &Held) -> Box<GateFn> {
    let held = held.clone();
    let packs = Index::builtin().unwrap();
    Box::new(move |input| {
        let held = held.lock().unwrap();
        let mut held = held.iter();
        let kept = held.find(|(part, _)| input.paths.iter().any(|p| p.contains(**part)));
        if let Some((_, gate)) = kept {
            return gate.clone();
        }
        let asked = tenir_packs::gate::Asked {
            actor: input.actor,
            pushers: Some(input.pushers),
            approvals: input.approvals,
            now: Timestamp::now(),
        };
        let (base, head) = (&input.base.0, &input.head.0);
        let none = |_: &Snapshot, _: &Snapshot| Vec::new();
        let judged = tenir_packs::gate::judge(input.repository, base, head, asked, &packs, &none);
        let mut report = match judged {
            Ok(report) => report,
            Err(summary) => return Gate::Failed { summary },
        };
        // This build refuses every service, and that alone is not judged here.
        report
            .errors
            .retain(|e| !e.message.starts_with("services are not ready"));
        report.passed = report.errors.is_empty() && report.verdicts.iter().all(|v| v.allowed());
        match tenir_packs::gate::said(&report) {
            Said::Passed => Gate::Passed,
            Said::Waiting | Said::Failed(_) => Gate::Failed {
                summary: report.to_text(),
            },
        }
    })
}

struct World {
    dir: TempDir,
    bare: PathBuf,
    held: Held,
    on: OnLab,
    keeper: Keeper<LocalHost, GitDir, Applies, Passes>,
    /// Whether the keeper starts again before each tick.
    forgets: bool,
    /// What the last tick showed.
    views: Vec<WorkloadView>,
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
        let on = OnLab::new();
        let keeper = Self::keeper(host, &bare, &on);
        Self {
            dir,
            bare,
            held,
            on,
            keeper,
            forgets: false,
            views: Vec::new(),
        }
    }

    fn keeper(
        host: LocalHost,
        bare: &Path,
        on: &OnLab,
    ) -> Keeper<LocalHost, GitDir, Applies, Passes> {
        let packs = Index::builtin().unwrap();
        Keeper::new(lab(), host, GitDir(bare.to_owned()), packs)
            .with(Applies, Passes, inputs())
            .with_trials(Arc::new(Wraps))
            .with_services_on(Arc::new(on.clone()))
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
        self.keeper = Self::keeper(host, &self.bare, &self.on);
    }

    async fn main(&self) -> Snapshot {
        let head = self.keeper.host.head().await.unwrap();
        let (record, errors) = Snapshot::from_git(&self.bare, &head.0).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        record
    }

    async fn placed(&self, name: &str) -> Option<PlacedService> {
        let record = self.main().await;
        let mut services = record.platforms[&lab()].services.iter();
        services.find(|s| s.workload.name.as_str() == name).cloned()
    }

    async fn phase(&self, name: &str) -> Option<ServicePhase> {
        Some(self.placed(name).await?.versions[0].phase)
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

    /// The team changes a file of its own.
    async fn edits(&self, path: &str, from: &str, to: &str) {
        let now = String::from_utf8(self.main().await.files[path].clone()).unwrap();
        assert!(now.contains(from), "{now}");
        self.commit(&text(path, now.replace(from, to)), "The team's change");
    }

    /// One tick, after Argo CD applied what main has.
    async fn tick(&mut self) -> Status {
        if self.forgets {
            self.starts_again();
        }
        self.on.applies(&self.main().await);
        let status = self.keeper.tick().await;
        assert!(
            !matches!(status, Status::Invalid { .. } | Status::Failed { .. }),
            "{status:?}"
        );
        self.views = self.keeper.last_views().expect("its views").workloads;
        status
    }

    fn view(&self, name: &str) -> WorkloadView {
        let mut views = self.views.iter();
        let name = format!("shop/{name}");
        let view = views.find(|v| v.workload == name);
        view.expect("its view").clone()
    }

    /// What the status says of `shop/checkout` after one tick more.
    async fn says(&mut self) -> String {
        self.tick().await;
        self.line("checkout")
    }

    fn line(&self, name: &str) -> String {
        let view = self.view(name);
        let state = match view.state {
            WorkloadState::Proposed => "proposed",
            WorkloadState::Draft => "a draft",
            WorkloadState::Kept => "kept",
            WorkloadState::Unmet => "unmet",
            WorkloadState::Retired => "retired",
        };
        format!("{state}: {}", view.because)
    }

    async fn open(&self) -> Vec<ChangeStatus> {
        self.keeper.host.all_open_changes().await.unwrap()
    }

    async fn titles(&self) -> Vec<String> {
        self.open().await.into_iter().map(|c| c.title).collect()
    }

    /// Everyone who may approves what is open.
    async fn approve(&self) {
        for change in self.open().await {
            for login in ["avery", "alice"] {
                self.keeper.host.approve(&change.change, login).unwrap();
            }
        }
    }

    /// Ticks, with every approval, until `name` is in `phase`.
    async fn until(&mut self, name: &str, phase: ServicePhase) {
        let mut all = Vec::new();
        for _ in 0..12 {
            if self.phase(name).await == Some(phase) {
                self.on.applies(&self.main().await);
                return;
            }
            all.push((self.tick().await, self.line(name)));
            self.approve().await;
        }
        let open = self.open().await;
        panic!("{name} is not {phase:?}: {all:#?}\n{open:#?}");
    }

    fn hold(&self, part: &'static str, gate: Gate) {
        self.held.lock().unwrap().insert(part, gate);
    }

    fn lets_go(&self) {
        self.held.lock().unwrap().clear();
    }

    /// `shop/checkout` is placed, its copies answer, and its proof runs.
    async fn proving() -> Self {
        let mut world = Self::of(&record(false));
        world.until("checkout", ServicePhase::Proving).await;
        world.on.answer(2);
        world.on.later(2);
        world.says().await;
        assert_eq!(world.on.jobs(), [PROOF]);
        world.on.later(1);
        world
    }

    /// It serves its callers.
    async fn serving() -> Self {
        let mut world = Self::proving().await;
        world.on.ends(PROOF, WELL);
        world.until("checkout", ServicePhase::Serving).await;
        world.on.later(1);
        world
    }
}

const WELL: &[(&str, &str)] = &[("browse", "ppppp"), ("pay", "ppppp")];

/// The whole way from its merge to kept, and what a person reads at each
/// moment of it. With `forgets`, the keeper starts again before every tick, and
/// neither says anything else nor does anything twice.
async fn a_life(forgets: bool) -> Vec<String> {
    let mut world = World::of(&record(false));
    world.forgets = forgets;
    let mut said = Vec::new();

    // Its pull request opens, and the gate takes its time. Then ops are asked,
    // since it is the team's first.
    world.hold("platform/lab/services/", Gate::Pending);
    said.push(world.says().await);
    assert_eq!(world.titles().await, ["Place shop/checkout on lab"]);
    world.lets_go();
    said.push(world.says().await);
    world.approve().await;
    world.tick().await;
    world.tick().await;
    assert_eq!(world.phase("checkout").await, Some(ServicePhase::Proving));

    // Its copies wait for a Secret of ops', and come one after another.
    said.push(world.says().await);
    world.on.lacks_its_secret(true);
    said.push(world.says().await);
    world.on.lacks_its_secret(false);
    world.on.later(1);
    world.on.answer(1);
    said.push(world.says().await);
    world.on.answer(2);
    said.push(world.says().await);
    world.on.later(1);
    said.push(world.says().await);
    assert_eq!(world.on.started(), [PROOF]);

    // They pass, and the callers come in.
    world.on.later(1);
    world.on.ends(PROOF, WELL);
    world.hold("platform/lab/services/", Gate::Pending);
    said.push(world.says().await);
    world.says().await;
    assert_eq!(
        world.titles().await,
        ["Open shop/checkout to its callers on lab"]
    );
    world.lets_go();
    world.until("checkout", ServicePhase::Serving).await;
    said.push(world.says().await);
    assert!(world.on.jobs().is_empty(), "the proof is over");

    // Kubernetes checks it from now on.
    world.on.later(10);
    world.on.round("checkout", &[("browse", "p")]);
    said.push(world.says().await);
    for letter in ["f", "f"] {
        world.on.later(10);
        world.on.round("checkout", &[("browse", letter)]);
        said.push(world.says().await);
    }
    world.on.later(31);
    said.push(world.says().await);
    for _ in 0..4 {
        world.on.round("checkout", &[("browse", "p")]);
        world.on.later(10);
    }
    said.push(world.says().await);

    // Its schedule stops, and goes on.
    world.on.later(31);
    said.push(world.says().await);
    world.on.round("checkout", &[("browse", "p")]);
    world.says().await;

    // Its team accepts another image, and at last retires it.
    world.edits(CHECKOUT, "9f2c1b7e", "7be17be1").await;
    said.push(world.says().await);
    world.commit(&retired(&world.main().await), "Retire it");
    said.push(world.says().await);
    assert!(world.titles().await.is_empty());
    assert_eq!(world.on.started(), [PROOF], "it was proven once");
    assert_eq!(world.phase("checkout").await, Some(ServicePhase::Serving));
    said
}

/// The files of `shop/checkout`, taken away.
fn retired(main: &Snapshot) -> Files {
    let paths = main.files.keys();
    let paths = paths.filter(|p| p.starts_with("workloads/shop/checkout/"));
    paths.map(|path| (path.clone(), None)).collect()
}

/// The same of a service without scenarios, which opens once its copies answer
/// and is a draft.
async fn a_draft_s_life() -> Vec<String> {
    let base = record(false);
    let scenarios = base.files.keys().filter(|p| p.contains("/scenarios/"));
    let files: Files = scenarios.map(|path| (path.clone(), None)).collect();
    let mut world = World::of(&with(&base, &files));
    world.until("checkout", ServicePhase::Proving).await;
    let mut said = vec![world.says().await];
    world.on.answer(2);
    world.hold("platform/lab/services/", Gate::Pending);
    said.push(world.says().await);
    world.lets_go();
    world.until("checkout", ServicePhase::Serving).await;
    said.push(world.says().await);
    assert!(world.on.started().is_empty());
    said
}

/// The end of the way of one whose scenarios run in proofs alone.
async fn a_life_without_a_schedule() -> Vec<String> {
    let base = record(false);
    let mut world = World::of(&with(&base, &Files::from([(BROWSE.to_owned(), None)])));
    world.until("checkout", ServicePhase::Proving).await;
    world.on.answer(2);
    world.says().await;
    world.on.later(1);
    world.on.ends(PROOF, &[("pay", "ppppp")]);
    world.until("checkout", ServicePhase::Serving).await;
    // Nothing checks it after that, and nothing has to.
    world.on.later(600);
    vec![world.says().await]
}

/// Every line that the status says of a service, in the order of its life, so
/// that neighbours can be read together. A new state belongs here.
#[tokio::test(flavor = "multi_thread")]
async fn the_life_of_a_service() {
    let mut said = String::new();
    for (title, lines) in [
        ("With scenarios", a_life(false).await),
        ("Without a scenario", a_draft_s_life().await),
        (
            "With scenarios for proofs alone",
            a_life_without_a_schedule().await,
        ),
    ] {
        said.push_str(&format!("# {title}\n\n{}\n\n", lines.join("\n")));
    }
    insta::assert_snapshot!(said);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_keeper_that_starts_again_at_every_step_does_nothing_twice() {
    assert_eq!(a_life(true).await, a_life(false).await);
}

/// What the gate judged is what the record holds then: the entry of the proof
/// beside the version that it opened.
#[tokio::test(flavor = "multi_thread")]
async fn the_change_that_opens_a_version_records_its_proof() {
    let world = World::serving().await;
    let main = world.main().await;
    let id = tenir_record::Id::new("prove-shop-checkout-a49eb7ec-1").unwrap();
    let entry = &main.changelog[&(lab(), id)];
    assert_eq!(entry.outcome, Some(tenir_record::changelog::Outcome::Done));
    let steps: Vec<&str> = entry.steps.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(steps, ["browse", "pay"]);
    let placed = world.placed("checkout").await.unwrap();
    assert_eq!(placed.at_once, 6);
    assert_eq!(
        (placed.versions[0].at_least, placed.versions[0].at_most),
        (2, 6)
    );
}

/// A proof that fails is written down once, and the version serves nobody. The
/// team mends its image, and the next version takes the place of the first.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_that_fails_opens_nothing() {
    let mut world = World::proving().await;
    world.on.ends(PROOF, &[("browse", "pff"), ("pay", "ppppp")]);
    let mut said = vec![world.says().await];
    assert_eq!(
        world.titles().await,
        ["Record what the scenarios of shop/checkout came to"]
    );
    for _ in 0..3 {
        world.approve().await;
        world.says().await;
    }
    said.push(world.says().await);
    assert_eq!(world.phase("checkout").await, Some(ServicePhase::Proving));
    assert!(world.titles().await.is_empty() && world.on.jobs().is_empty());
    world.on.later(300);
    assert_eq!(&world.says().await, said.last().unwrap());

    world.edits(CHECKOUT, "9f2c1b7e", "7be17be1").await;
    said.push(world.says().await);
    for _ in 0..3 {
        world.approve().await;
        world.says().await;
    }
    let placed = world.placed("checkout").await.unwrap();
    assert_eq!(placed.versions.len(), 1);
    assert_ne!(placed.versions[0].id, "a49eb7ec");
    world.on.answer(2);
    world.says().await;
    let proof = format!("checkout-{}-proof-1", placed.versions[0].id);
    assert_eq!(world.on.jobs(), [proof.as_str()]);
    world.on.ends(&proof, WELL);
    world.until("checkout", ServicePhase::Serving).await;
    assert!(world.says().await.starts_with("kept: "));
    insta::assert_snapshot!(said.join("\n"));
}

/// The team mends a scenario and not its image: the version stays, and is
/// proven again under the next number.
#[tokio::test(flavor = "multi_thread")]
async fn a_scenario_that_was_wrong_is_mended_and_run_again() {
    let mut world = World::proving().await;
    world.on.ends(PROOF, &[("browse", "ff"), ("pay", "ppppp")]);
    for _ in 0..3 {
        world.says().await;
        world.approve().await;
    }
    world.edits(BROWSE, "status: 200", "status: 204").await;
    let said = world.says().await;
    assert_eq!(
        world.titles().await,
        ["Follow the file of shop/checkout on lab"]
    );
    for _ in 0..3 {
        world.approve().await;
        world.says().await;
    }
    let second = "checkout-a49eb7ec-proof-2";
    assert_eq!(world.on.jobs(), [second]);
    world.on.ends(second, WELL);
    world.until("checkout", ServicePhase::Serving).await;
    assert!(world.says().await.starts_with("kept: "));
    insta::assert_snapshot!(said);
}

/// Somebody deletes the Job while it runs, and later one that ended while the
/// change that records it is open.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_is_gone_is_run_again_unless_a_change_has_what_it_said() {
    let mut world = World::proving().await;
    world.on.has().shown.jobs.clear();
    world.says().await;
    assert_eq!(world.on.started(), [PROOF, PROOF]);

    world.on.ends(PROOF, WELL);
    world.hold("platform/lab/services/", Gate::Pending);
    let said = world.says().await;
    {
        let mut there = world.on.has();
        there.shown.jobs.clear();
        there.shown.pods.clear();
    }
    world.starts_again();
    assert_eq!(world.says().await, said);
    assert_eq!(world.on.started().len(), 2);
    world.lets_go();
    world.until("checkout", ServicePhase::Serving).await;
}

/// A Job that told nothing runs again, later each time.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_that_told_nothing_runs_again() {
    let mut world = World::proving().await;
    world.on.over(PROOF, false, "");
    let mut said = vec![world.says().await];
    assert!(world.titles().await.is_empty());
    world.on.later(2);
    said.push(world.says().await);
    world.says().await;
    assert_eq!(world.on.started(), [PROOF, PROOF]);
    world.on.over(PROOF, false, "");
    world.on.later(2);
    said.push(world.says().await);
    assert_eq!(world.on.started().len(), 2);
    world.on.later(2);
    world.says().await;
    world.says().await;
    assert_eq!(world.on.started().len(), 3);
    insta::assert_snapshot!(said.join("\n"));
}

/// The file asks for another version while the first is being proven: what that
/// proof came to is nobody's any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_changes_during_the_proof_starts_over() {
    let mut world = World::proving().await;
    world
        .edits(CHECKOUT, "LOG_LEVEL: info", "LOG_LEVEL: warn")
        .await;
    world.on.ends(PROOF, WELL);
    let said = world.says().await;
    assert_eq!(world.titles().await.len(), 1);
    assert!(world.titles().await[0].starts_with("Place version "));
    for _ in 0..3 {
        world.approve().await;
        world.says().await;
    }
    let placed = world.placed("checkout").await.unwrap();
    assert_eq!(placed.versions[0].phase, ServicePhase::Proving);
    assert_eq!(placed.versions[0].settings["LOG_LEVEL"], "warn");
    assert!(world.on.jobs().is_empty(), "{:?}", world.on.jobs());
    insta::assert_snapshot!(said);
}

/// While it serves, its callers and its cadence follow the file in one change,
/// and another version does not come.
#[tokio::test(flavor = "multi_thread")]
async fn what_serves_follows_its_file_in_place() {
    let mut world = World::serving().await;
    world.edits(CHECKOUT, "shop/cart, ", "").await;
    world
        .edits(CHECKOUT, "checkEvery: 10m", "checkEvery: 5m")
        .await;
    let mut said = vec![world.says().await];
    let body = world.open().await[0].change.clone();
    said.push(world.keeper.host.change(&body).await.unwrap().title);
    for _ in 0..3 {
        world.approve().await;
        world.says().await;
    }
    let placed = world.placed("checkout").await.unwrap();
    assert_eq!(placed.callers.len(), 1);
    assert_eq!(placed.check_every.unwrap().to_string(), "5m");
    assert_eq!(placed.versions[0].phase, ServicePhase::Serving);
    said.push(world.says().await);

    world.edits(CHECKOUT, "9f2c1b7e", "7be17be1").await;
    said.push(world.says().await);
    assert!(world.titles().await.is_empty());
    assert_eq!(world.placed("checkout").await.unwrap().versions.len(), 1);
    insta::assert_snapshot!(said.join("\n"));
}

/// A new promise is taken over in one change, and proven on what serves.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_promise_is_proven_on_what_serves() {
    let mut world = World::serving().await;
    world
        .edits(CHECKOUT, "answerWithin: 300ms", "answerWithin: 200ms")
        .await;
    let mut said = Vec::new();
    said.push(world.says().await);
    for _ in 0..2 {
        world.approve().await;
        world.says().await;
    }
    let second = "checkout-a49eb7ec-proof-2";
    said.push(world.says().await);
    assert_eq!(world.on.jobs(), [second]);
    world.on.later(1);
    world.on.ends(second, WELL);
    said.push(world.says().await);
    for _ in 0..3 {
        world.approve().await;
        world.says().await;
    }
    said.push(world.says().await);
    assert_eq!(world.on.started(), [PROOF, second]);
    assert!(world.titles().await.is_empty() && world.on.jobs().is_empty());
    insta::assert_snapshot!(said.join("\n"));
}

/// A pull request that somebody closes stays closed, and the status says whose
/// turn it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_somebody_closes_waits_for_them() {
    let mut world = World::of(&record(false));
    world.hold("platform/lab/services/", Gate::Pending);
    world.says().await;
    let place = world.open().await.remove(0);
    world.keeper.host.close_change(&place.change).await.unwrap();
    let mut said = vec![world.says().await];
    world.starts_again();
    world.says().await;
    assert!(world.titles().await.is_empty());
    // Another file is another question.
    world
        .edits(CHECKOUT, "LOG_LEVEL: info", "LOG_LEVEL: warn")
        .await;
    said.push(world.says().await);
    assert_eq!(world.titles().await, ["Place shop/checkout on lab"]);
    insta::assert_snapshot!(said.join("\n"));
}

/// The change that places a service is not made again while nothing that it was
/// made from changed, and keeps its approvals when main moves on elsewhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_placement_keeps_its_approvals_when_main_moves_on_elsewhere() {
    let mut world = World::of(&record(false));
    world.hold("platform/lab/services/", Gate::Pending);
    world.says().await;
    let place = world.open().await.remove(0);
    world.keeper.host.approve(&place.change, "alice").unwrap();
    world.on.later(7);
    let readme = String::from_utf8(world.main().await.files["README.md"].clone()).unwrap();
    world.commit(&text("README.md", format!("{readme}\nMore.\n")), "Aside");
    world.says().await;
    let now = world.open().await.remove(0);
    assert_eq!(
        (now.head, now.approvals),
        (place.head, vec!["alice".to_owned()])
    );
}

/// The files of `shop/cart`, which lets these callers in. `shop/checkout` lets
/// it in, so cart may call checkout.
fn cart(callers: &str) -> Files {
    let mut files = Files::new();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/records/trees/services-serving/workloads/shop/checkout");
    let file = std::fs::read_to_string(root.join("workload.yaml")).unwrap();
    let file = file
        .replace("[shop/cart, \"namespace:web\"]", callers)
        .replace("atOnce: 6", "atOnce: 2");
    assert!(file.contains(callers), "{file}");
    files.extend(text("workloads/shop/cart/workload.yaml", file));
    let browse = std::fs::read_to_string(root.join("scenarios/browse/scenario.yaml")).unwrap();
    files.extend(text(
        "workloads/shop/cart/scenarios/browse/scenario.yaml",
        browse,
    ));
    files
}

const BY_CHECKOUT: &str = "[shop/checkout]";
const BY_WEB: &str = "[\"namespace:web\"]";

impl World {
    /// The name of the `nth` proof of the version of `name` that is placed.
    async fn proof_of(&self, name: &str, nth: u32) -> String {
        let placed = self.placed(name).await.expect("it is placed");
        format!("{name}-{}-proof-{nth}", placed.versions[0].id)
    }

    /// `n` ticks, with every approval that a change waits for, and a keeper
    /// that starts again before each.
    async fn goes_on(&mut self, n: usize) {
        for _ in 0..n {
            self.approve().await;
            self.starts_again();
            self.tick().await;
        }
    }
}

/// Two services of one team are accepted in one change, and cart calls
/// checkout. Ops are asked once whether the team may have services, and cart is
/// proven once checkout is open.
#[tokio::test(flavor = "multi_thread")]
async fn a_service_is_proven_once_the_one_that_it_calls_is_open() {
    let mut world = World::of(&with(&record(false), &cart(BY_WEB)));
    world.hold("platform/lab/services/", Gate::Pending);
    world.tick().await;
    let mut said = vec![world.line("checkout")];
    for _ in 0..3 {
        world.starts_again();
        world.tick().await;
    }
    assert_eq!(world.titles().await, ["Place shop/cart on lab"]);
    said.push(world.line("checkout"));
    world.lets_go();
    world.until("checkout", ServicePhase::Proving).await;
    assert_eq!(world.phase("cart").await, Some(ServicePhase::Proving));

    // Checkout's copies wait for something, and cart's answer.
    world.on.answers("cart", 2);
    world.goes_on(2).await;
    said.push(world.line("cart"));
    assert!(world.on.started().is_empty());
    world.on.answers("checkout", 2);
    world.goes_on(2).await;
    assert_eq!(world.on.started(), [PROOF]);
    said.push(world.line("cart"));
    world.on.later(1);
    world.on.ends(PROOF, WELL);
    world.until("checkout", ServicePhase::Serving).await;
    // Its address is there, and what lets cart in may not be yet.
    world.goes_on(2).await;
    assert_eq!(world.on.started(), [PROOF]);
    world.on.later(1);
    world.goes_on(1).await;
    let of_cart = world.proof_of("cart", 1).await;
    assert_eq!(world.on.started(), [PROOF, &of_cart]);
    world.on.later(1);
    world.on.ends(&of_cart, &[("browse", "ppppp")]);
    world.until("cart", ServicePhase::Serving).await;
    world.tick().await;
    said.push(world.line("cart"));
    insta::assert_snapshot!(said.join("\n"));
}

/// Checkout does not pass its own scenarios, so nothing is gained by waiting
/// for it.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_waits_for_a_service_that_failed() {
    let mut world = World::of(&with(&record(false), &cart(BY_WEB)));
    world.until("cart", ServicePhase::Proving).await;
    world.until("checkout", ServicePhase::Proving).await;
    world.on.answer(2);
    world.goes_on(1).await;
    assert_eq!(world.on.started(), [PROOF]);
    world.on.later(1);
    world.on.ends(PROOF, &[("browse", "ff"), ("pay", "ppppp")]);
    world.goes_on(4).await;
    let of_cart = world.proof_of("cart", 1).await;
    assert_eq!(world.on.started(), [PROOF, &of_cart]);
}

/// Cart was accepted first, and failed without checkout. Once checkout is open
/// its scenarios run again, and only once for that.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_that_failed_runs_again_once_a_service_that_it_calls_opens() {
    let base = record(false);
    let checkout: Files = base
        .files
        .iter()
        .filter(|(path, _)| path.starts_with("workloads/shop/checkout/"))
        .map(|(path, bytes)| (path.clone(), Some(bytes.clone())))
        .collect();
    let mut files = cart(BY_WEB);
    files.extend(checkout.keys().map(|path| (path.clone(), None)));
    let mut world = World::of(&with(&base, &files));
    world.until("cart", ServicePhase::Proving).await;
    world.on.answer(2);
    world.goes_on(1).await;
    let first = world.proof_of("cart", 1).await;
    world.on.later(1);
    world.on.ends(&first, &[("browse", "ff")]);
    world.goes_on(4).await;
    assert_eq!(world.on.started(), [first.as_str()]);
    let mut said = vec![world.line("cart")];

    world.commit(&checkout, "Accept checkout");
    world.on.later(10);
    world.until("checkout", ServicePhase::Proving).await;
    said.push(world.line("cart"));
    world.on.answers("checkout", 2);
    world.goes_on(1).await;
    world.on.later(1);
    world.on.ends(PROOF, WELL);
    world.until("checkout", ServicePhase::Serving).await;
    world.on.later(1);
    world.goes_on(2).await;
    let second = world.proof_of("cart", 2).await;
    assert_eq!(world.on.started(), [&first, PROOF, &second]);
    world.on.later(1);
    world.on.ends(&second, &[("browse", "ff")]);
    world.goes_on(6).await;
    assert_eq!(world.on.started().len(), 3, "{:?}", world.on.started());
    assert!(world.titles().await.is_empty());
    insta::assert_snapshot!(said.join("\n"));
}

/// Two services that call each other do not wait for each other. The one that
/// failed since the other was not open yet runs again once it is.
#[tokio::test(flavor = "multi_thread")]
async fn two_services_that_call_each_other_do_not_wait_for_each_other() {
    let mut world = World::of(&with(&record(false), &cart(BY_CHECKOUT)));
    world.until("cart", ServicePhase::Proving).await;
    world.until("checkout", ServicePhase::Proving).await;
    world.on.answer(2);
    world.goes_on(1).await;
    let of_cart = world.proof_of("cart", 1).await;
    let mut jobs = world.on.jobs();
    jobs.sort();
    assert_eq!(jobs, [&of_cart, PROOF]);
    world.on.later(1);
    world.on.ends(PROOF, WELL);
    world.on.ends(&of_cart, &[("browse", "ff")]);
    // Nobody lets cart's change through, and that holds up nothing of
    // checkout.
    world.hold("prove-shop-cart-", Gate::Pending);
    world.until("checkout", ServicePhase::Serving).await;
    world.on.later(1);
    world.tick().await;
    let said = format!("{}\n{}", world.line("cart"), world.line("checkout"));
    world.lets_go();
    world.goes_on(4).await;
    let again = world.proof_of("cart", 2).await;
    assert_eq!(world.on.jobs(), [again.as_str()]);
    world.on.later(1);
    world.on.ends(&again, &[("browse", "ppppp")]);
    world.until("cart", ServicePhase::Serving).await;
    insta::assert_snapshot!(said);
}

/// The change that brings a team its first service is closed without a merge:
/// the next one goes on by itself, and asks on its own.
#[tokio::test(flavor = "multi_thread")]
async fn the_second_service_goes_on_when_the_first_is_declined() {
    let mut world = World::of(&with(&record(false), &cart(BY_WEB)));
    world.hold("platform/lab/services/", Gate::Pending);
    world.tick().await;
    world.tick().await;
    assert_eq!(world.titles().await, ["Place shop/cart on lab"]);
    let first = world.open().await.remove(0);
    world.keeper.host.close_change(&first.change).await.unwrap();
    world.starts_again();
    world.tick().await;
    assert_eq!(world.titles().await, ["Place shop/checkout on lab"]);
    world.lets_go();
    world.until("checkout", ServicePhase::Proving).await;
    assert!(world.placed("cart").await.is_none());
}

/// A task's placement that waits for a person holds up no service, and the
/// service's changes cost it no approval.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_that_waits_for_approval_does_not_stop_a_service() {
    let mut world = World::of(&record(true));
    let summary = "tenir verify: failed\n\nchanges:\n  waiting  workload shop/report placed on lab [workload-same-version, undo revert]:\n             approval from ops (avery): authority.team is ask\n";
    let waits = Gate::Failed {
        summary: summary.into(),
    };
    world.hold("platform/lab/apps/", waits);
    for _ in 0..3 {
        world.tick().await;
    }
    let titles = world.titles().await;
    assert!(
        titles.iter().any(|t| t.starts_with("Place shop/report")),
        "{titles:?}"
    );
    for _ in 0..8 {
        for change in world.open().await {
            if change.title.contains("checkout") {
                world.keeper.host.approve(&change.change, "avery").unwrap();
                world.keeper.host.approve(&change.change, "alice").unwrap();
            }
        }
        world.tick().await;
    }
    assert_eq!(world.phase("checkout").await, Some(ServicePhase::Proving));
    world.on.answer(2);
    world.says().await;
    assert_eq!(world.on.started(), [PROOF]);

    // The task's change has an approval to lose now: the service is opened
    // once that is over.
    let report = world.open().await.remove(0);
    assert!(
        report.title.starts_with("Place shop/report"),
        "{}",
        report.title
    );
    world.keeper.host.approve(&report.change, "alice").unwrap();
    world.on.later(1);
    world.on.ends(PROOF, WELL);
    world.says().await;
    world.approve_only("checkout").await;
    let said = world.says().await;
    assert_eq!(world.phase("checkout").await, Some(ServicePhase::Proving));
    world.lets_go();
    for _ in 0..12 {
        world.approve().await;
        world.tick().await;
    }
    assert_eq!(world.phase("checkout").await, Some(ServicePhase::Serving));
    let tasks = &world.main().await.platforms[&lab()].workloads;
    assert_eq!(tasks.len(), 1);
    insta::assert_snapshot!(said);
}

impl World {
    async fn approve_only(&self, part: &str) {
        for change in self.open().await {
            if change.title.contains(part) {
                for login in ["avery", "alice"] {
                    self.keeper.host.approve(&change.change, login).unwrap();
                }
            }
        }
    }
}

/// While ops hold Tenir nothing is started, opened or merged, and the status
/// still says how the service does.
#[tokio::test(flavor = "multi_thread")]
async fn a_hold_stops_every_change_and_the_status_goes_on() {
    let hold = |world: &World, held: bool| {
        let main = futures_lite(world.main());
        let charter = String::from_utf8(main.files[CHARTER].clone()).unwrap();
        let charter = if held {
            charter.replace("bot: tenir[bot]", "state: held\nbot: tenir[bot]")
        } else {
            charter.replace("state: held\n", "")
        };
        world.commit(&text(CHARTER, charter), "Hold");
    };
    let mut world = World::proving().await;
    world.on.ends(PROOF, WELL);
    hold(&world, true);
    let mut said = vec![world.says().await];
    assert!(matches!(world.tick().await, Status::Held { .. }));
    assert!(world.titles().await.is_empty());
    hold(&world, false);
    world.until("checkout", ServicePhase::Serving).await;
    hold(&world, true);
    world.on.later(10);
    world.on.round("checkout", &[("browse", "p")]);
    said.push(world.says().await);
    insta::assert_snapshot!(said.join("\n"));
}

/// Waits for `future` inside a test that has several threads.
fn futures_lite<T>(future: impl Future<Output = T>) -> T {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(future))
}

/// The scenarios of a task, whose runs never end.
struct Stuck;

impl Scenarios for Stuck {
    fn run<'a>(
        &'a self,
        _: &'a ScenarioPlan,
    ) -> Pin<Box<dyn Future<Output = ScenarioOutcome> + Send + 'a>> {
        Box::pin(std::future::pending())
    }
}

/// While the scenarios of a task run, the keeper reads nothing of the record.
/// It still says how the service does, and changes nothing about it.
#[tokio::test(flavor = "multi_thread")]
async fn the_status_goes_on_while_the_scenarios_of_a_task_run() {
    let scenario = "kind: Scenario\nversion: v1alpha1\ngoal: It writes the report\ncheck: { output: \"Report\" }\n";
    let path = "workloads/shop/report/scenarios/writes/scenario.yaml";
    let mut files = text(path, scenario);
    files.extend(text(REPORT, format!("{}pass: 1 of 1\n", task_file())));
    let mut world = World::of(&with(&record(true), &files));
    world.keeper.scenarios = Some(Arc::new(Stuck));
    world.keeper.proofs.wait = std::time::Duration::from_millis(10);
    world.hold("platform/lab/apps/", Gate::Pending);
    // Nothing goes on beside a change that the gate still judges.
    for _ in 0..12 {
        world.approve_only("checkout").await;
        world.tick().await;
        world.on.answer(2);
        if world.on.jobs() == [PROOF] && world.phase("checkout").await.is_some() {
            world.on.ends(PROOF, WELL);
        }
        if world.phase("checkout").await == Some(ServicePhase::Serving) {
            break;
        }
        if world.titles().await.iter().any(|t| t.contains("report")) {
            let refused = Gate::Failed {
                summary: "Not every change is allowed yet".into(),
            };
            world.hold("platform/lab/apps/", refused);
        }
    }
    world.until("checkout", ServicePhase::Serving).await;
    // GitHub's gate judges a change against the main that it was made on, and
    // the local one against main as it is now, where it lacks the service.
    world.hold("platform/lab/apps/", Gate::Passed);
    let mut status = world.tick().await;
    for _ in 0..12 {
        if matches!(status, Status::Proving { .. }) {
            break;
        }
        world.approve().await;
        status = world.tick().await;
    }
    assert!(matches!(status, Status::Proving { .. }), "{status:?}");

    world.on.later(10);
    world.on.round("checkout", &[("browse", "p")]);
    let status = world.tick().await;
    assert!(matches!(status, Status::Proving { .. }), "{status:?}");
    let said = world.line("checkout");
    world
        .edits(CHECKOUT, "checkEvery: 10m", "checkEvery: 5m")
        .await;
    world.tick().await;
    assert!(!world.titles().await.iter().any(|t| t.contains("checkout")));
    insta::assert_snapshot!(said);
}

/// A cluster that does not answer closes no pull request and turns nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_cluster_that_does_not_answer_closes_nothing() {
    let mut world = World::proving().await;
    world.on.ends(PROOF, WELL);
    world.hold("platform/lab/services/", Gate::Pending);
    world.says().await;
    let open = world.titles().await;
    assert_eq!(open.len(), 1);
    world.on.has().unread = true;
    world.says().await;
    world.starts_again();
    let said = world.says().await;
    assert_eq!(world.titles().await, open);
    world.on.has().unread = false;
    world.lets_go();
    world.until("checkout", ServicePhase::Serving).await;
    insta::assert_snapshot!(said);
}

/// The view that the command, the console and Slack read.
#[tokio::test(flavor = "multi_thread")]
async fn the_view_has_its_copies_its_version_and_its_rounds() {
    let mut world = World::serving().await;
    world.on.later(9);
    world.on.round("checkout", &[("browse", "f")]);
    world.says().await;
    let view = world.view("checkout").service.expect("a service's view");
    insta::assert_snapshot!(serde_saphyr::to_string(&view).unwrap());
}

/// Somebody made the team's namespace before Tenir did: nothing is placed, and
/// an open placement is taken back. It comes once the namespace is gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_namespace_that_somebody_else_made_gets_nothing() {
    let mut world = World::of(&record(false));
    world.hold("platform/lab/services/", Gate::Pending);
    world.says().await;
    assert_eq!(world.titles().await.len(), 1);
    world.on.has().taken = true;
    let said = world.says().await;
    assert!(said.contains("which somebody else made"), "{said}");
    assert!(world.titles().await.is_empty());
    world.on.has().taken = false;
    world.lets_go();
    world.until("checkout", ServicePhase::Proving).await;
}

/// Somebody pushes a proof of their own to the branch of an open change. It is
/// not taken for Tenir's: that change is closed, and the service is opened by
/// what the Job said.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_that_somebody_else_wrote_opens_nothing() {
    let mut world = World::proving().await;
    world.on.ends(PROOF, &[("browse", "ff"), ("pay", "ppppp")]);
    world.hold("changelog/", Gate::Pending);
    world.says().await;
    let change = world.open().await.remove(0);
    let path = "changelog/lab/prove-shop-checkout-a49eb7ec-1.yaml";
    let (record, _) = Snapshot::from_git(&world.bare, &change.head.0).unwrap();
    let forged = String::from_utf8(record.files[path].clone()).unwrap();
    let forged = forged
        .replace("result: failed", "result: passed")
        .replace("outcome: failed", "outcome: done")
        .replace("rounds ff", "rounds ppppp");
    let host = &world.keeper.host;
    host.push_to_change_as(&change.change, text(path, forged), "mallory")
        .unwrap();
    world.on.has().shown.jobs.clear();
    world.starts_again();
    world.says().await;
    let was = world.keeper.host.change(&change.change).await.unwrap();
    assert_eq!(was.state, tenir_githost::State::Closed);
    assert!(
        world.titles().await.is_empty(),
        "{:?}",
        world.titles().await
    );
    assert_eq!(world.phase("checkout").await, Some(ServicePhase::Proving));
    // What it said is gone with the Job, so it runs again.
    assert_eq!(world.on.started(), [PROOF, PROOF]);
}

/// Checkout's copies never come up, for want of a Secret. Cart waits for a
/// quarter of an hour, says what checkout waits for, and is proven then.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_waits_for_ever_for_copies_that_do_not_come() {
    let mut world = World::of(&with(&record(false), &cart(BY_WEB)));
    world.until("cart", ServicePhase::Proving).await;
    world.until("checkout", ServicePhase::Proving).await;
    world.on.answers("cart", 2);
    world.on.lacks_its_secret(true);
    world.on.later(14);
    world.goes_on(1).await;
    let said = world.line("cart");
    assert!(world.on.started().is_empty());
    world.on.later(2);
    world.goes_on(1).await;
    let of_cart = world.proof_of("cart", 1).await;
    assert_eq!(world.on.started(), [of_cart.as_str()]);
    insta::assert_snapshot!(said);
}

/// The gate refuses the change that brings the first service, so it asks ops
/// for nothing, and the next goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_service_that_the_gate_refuses_holds_up_no_other() {
    let mut world = World::of(&with(&record(false), &cart(BY_WEB)));
    let summary = "tenir verify: failed\n\nchanges:\n  refused  workload shop/cart placed on lab [team, undo revert]: shop may not\n";
    let refused = Gate::Failed {
        summary: summary.into(),
    };
    world.hold("platform/lab/services/shop/cart/", refused);
    for _ in 0..3 {
        world.tick().await;
    }
    world.until("checkout", ServicePhase::Proving).await;
    assert!(world.placed("cart").await.is_none());
}
