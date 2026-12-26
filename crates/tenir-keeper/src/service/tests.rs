// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a service leads to, state by state, from a record and a cluster that
//! the test writes. The way from one state to the next, with the gate and the
//! pull requests, is `tests/place_service.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::{CronJob, Job};
use k8s_openapi::api::core::v1::Pod;
use serde_json::{Value, json};
use tenir_packs::render::service::checks::{
    CHECKS_LABEL, JOB_LABEL, PROMISE_LABEL, SCHEDULED_JOB, proof_job,
};
use tenir_packs::render::service::{SERVICE_LABEL, VERSION_LABEL};
use tenir_record::service::{PlacedService, Scaling, ServicePhase, ServicePromise};
use tenir_record::values::{self, AnswerTime, Timestamp, WorkloadRef};
use tenir_record::{Name, RecordError, Snapshot};

use super::Unapplied;
use super::evidence::{Ran, entry};
use super::leads::{Do, Look, Of, Remembers};
use super::on_cluster::Shown;
use crate::service_proof::{Kind, ScenarioSeen, Seen, Why, line_within};
use crate::state::WorkloadState;

/// A record whose one service, `shop/checkout`, serves its callers.
pub(super) fn record() -> (Snapshot, Vec<RecordError>) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees");
    Snapshot::from_dir(&root.join("services-serving")).unwrap()
}

pub(super) fn checkout() -> PlacedService {
    let (record, _) = record();
    let platform = record.platforms.into_values().next().unwrap();
    platform.services.into_iter().next().unwrap()
}

pub(super) fn deployment(name: &str, wanted: i32, ready: i32) -> Deployment {
    serde_json::from_value(json!({
        "metadata": { "name": name },
        "spec": { "replicas": wanted, "selector": {}, "template": {} },
        "status": { "readyReplicas": ready },
    }))
    .unwrap()
}

/// A copy of `checkout`.
pub(super) fn pod(name: &str, version: &str, status: Value) -> Pod {
    serde_json::from_value(json!({
        "metadata": { "name": name, "labels": {
            SERVICE_LABEL: "checkout", VERSION_LABEL: version,
        } },
        "status": status,
    }))
    .unwrap()
}

pub(super) fn shown(deployments: &[Deployment], jobs: &[Job]) -> Shown {
    Shown {
        deployments: deployments.to_vec(),
        jobs: jobs.to_vec(),
        ..Shown::default()
    }
}

fn at(time: &str) -> Timestamp {
    Timestamp::parse(&format!("2026-12-26T{time}:00Z")).unwrap()
}

fn seen(letters: &[(&str, &str)]) -> Seen {
    let scenarios = letters.iter().map(|(name, rounds)| ScenarioSeen {
        name: (*name).to_owned(),
        rounds: (*rounds).to_owned(),
        longest_ms: Some(42),
        why: rounds
            .find('f')
            .map(|at| Why {
                kind: Kind::Late,
                round: at as u32 + 1,
                why: "GET `/items` took 412ms to answer, over 300ms".to_owned(),
            })
            .into_iter()
            .collect(),
        untold: None,
    });
    Seen {
        rounds: letters[0].1.len() as u32,
        must_pass: if letters[0].1.len() > 1 { 4 } else { 1 },
        scenarios: scenarios.collect(),
        ..Seen::default()
    }
}

/// `shop/checkout` on a cluster that the test writes.
struct Of1 {
    record: Snapshot,
    shown: Result<Shown, String>,
    now: Timestamp,
    remembers: Remembers,
    unapplied: Option<String>,
    taken: BTreeMap<Name, Result<bool, String>>,
    scales: Result<bool, String>,
    open: BTreeMap<String, Snapshot>,
    declined: BTreeSet<String>,
    /// As long as any test goes without a look, but for the one about that.
    gap: Duration,
}

impl Of1 {
    /// It serves, two copies answer, and its proof passed at 14:05.
    fn serves() -> Self {
        let mut one = Self {
            record: record().0,
            shown: Ok(shown(&[deployment("checkout-a49eb7ec", 2, 2)], &[])),
            now: at("14:12"),
            remembers: Remembers::new("a49eb7ec", at("14:00")),
            unapplied: None,
            taken: BTreeMap::new(),
            scales: Ok(true),
            open: BTreeMap::new(),
            declined: BTreeSet::new(),
            gap: Duration::from_secs(24 * 60 * 60),
        };
        one.proven(1, "14:05", &[("browse", "ppppp"), ("pay", "ppppp")]);
        one.schedule("14:06", false);
        one
    }

    fn service(&mut self) -> &mut PlacedService {
        let platform = self.record.platforms.values_mut().next().unwrap();
        &mut platform.services[0]
    }

    fn shown(&mut self) -> &mut Shown {
        self.shown.as_mut().unwrap()
    }

    /// The changelog holds the `number`th proof, by what is promised now.
    fn proven(&mut self, number: u32, time: &str, letters: &[(&str, &str)]) {
        let service = self.service().clone();
        let charter = self.record.charters.values().next().unwrap();
        let ran = Ran {
            workload: &service.workload,
            version: &service.versions[0],
            number,
            passed: letters.iter().all(|(_, l)| l.matches('p').count() >= 4),
            seen: Some(&seen(letters)),
            started: at(time),
            finished: at(time),
        };
        let (id, entry) = entry(&ran, charter).unwrap();
        let cluster = Name::new("lab").unwrap();
        self.record.changelog.insert((cluster, id), entry);
    }

    fn schedule(&mut self, since: &str, suspend: bool) {
        let schedule: CronJob = serde_json::from_value(json!({
            "metadata": { "name": "checkout-check", "creationTimestamp": at(since).to_string() },
            "spec": { "schedule": "* * * * *", "suspend": suspend,
                      "jobTemplate": { "spec": { "template": {} } } },
        }))
        .unwrap();
        self.shown().schedules = vec![schedule];
    }

    /// A round of the schedule that ended so.
    fn round(&mut self, time: &str, letter: &str) {
        let version = self.service().versions[0].clone();
        let name = format!("checkout-check-{}", time.replace(':', ""));
        let labels = json!({
            CHECKS_LABEL: "checkout", JOB_LABEL: SCHEDULED_JOB,
            VERSION_LABEL: version.id, PROMISE_LABEL: version.promise.digest(),
        });
        let time = at(time).to_string();
        let status = if letter == "p" {
            json!({ "succeeded": 1, "completionTime": time })
        } else {
            json!({ "failed": 1, "conditions": [{
                "type": "Failed", "status": "True", "reason": "BackoffLimitExceeded",
                "lastTransitionTime": time,
            }] })
        };
        let job = json!({ "metadata": { "name": name, "labels": labels }, "status": status });
        self.shown().jobs.push(serde_json::from_value(job).unwrap());
        if letter == "n" {
            return;
        }
        let line = line_within(&seen(&[("browse", letter)]));
        let pod = json!({
            "metadata": { "name": format!("{name}-x"), "labels": { "job-name": name } },
            "status": { "phase": "Succeeded", "containerStatuses": [{
                "name": "check", "image": "", "imageID": "", "ready": false, "restartCount": 0,
                "state": { "terminated": { "exitCode": 0, "message": line } },
            }] },
        });
        self.shown().pods.push(serde_json::from_value(pod).unwrap());
    }

    fn copies(&mut self, wanted: i32, ready: i32) {
        self.shown().deployments = vec![deployment("checkout-a49eb7ec", wanted, ready)];
    }

    fn looks(&mut self) -> Of {
        let cluster = Name::new("lab").unwrap();
        let shown = [(Name::new("shop").unwrap(), self.shown.clone())].into();
        let look = Look {
            record: &self.record,
            cluster: &cluster,
            charter: &self.record.charters[&cluster],
            platform: &self.record.platforms[&cluster],
            image: "ghcr.io/tenir-dev/tenir:0.10.0",
            now: self.now,
            shown: &shown,
            prefix: "tenir/",
            scales: &self.scales,
            taken: &self.taken,
            open: &self.open,
            declined: &self.declined,
            first_seen: &BTreeMap::new(),
            gap: self.gap,
            unapplied: self.unapplied.as_deref(),
        };
        let w = WorkloadRef::parse("shop/checkout").unwrap();
        look.of(&w, &mut self.remembers)
    }

    fn says(&mut self, state: WorkloadState) -> String {
        let of = self.looks();
        assert_eq!(of.state, state, "{}", of.line);
        [vec![of.line], of.notes].concat().join(". ")
    }
}

#[test]
fn it_is_kept_by_its_last_rounds() {
    let mut one = Of1::serves();
    let mut said = vec![one.says(WorkloadState::Kept)];
    for time in ["14:16", "14:26"] {
        one.round(time, "p");
    }
    one.round("14:36", "f");
    one.now = at("14:37");
    said.push(one.says(WorkloadState::Kept));
    one.round("14:46", "f");
    one.now = at("14:47");
    said.push(one.says(WorkloadState::Unmet));
    // Once the two are out of sight, it is kept again.
    for time in ["14:56", "15:06", "15:16", "15:26"] {
        one.round(time, "p");
    }
    one.now = at("15:27");
    said.push(one.says(WorkloadState::Kept));
    let of = one.looks();
    assert!(of.leads.is_empty() && of.does.is_empty() && !of.busy);
    insta::assert_snapshot!(said.join("\n"));
}

/// A schedule that no longer says anything leaves no service kept, and the
/// reason is said where the cluster gives one.
#[test]
fn it_is_unmet_once_nothing_has_checked_it_for_long() {
    let mut one = Of1::serves();
    one.round("14:16", "p");
    one.now = at("14:45");
    let mut said = vec![one.says(WorkloadState::Kept)];
    one.now = at("14:47");
    said.push(one.says(WorkloadState::Unmet));
    one.round("14:26", "n");
    said.push(one.says(WorkloadState::Unmet));
    one.schedule("14:06", true);
    said.push(one.says(WorkloadState::Unmet));
    one.shown().schedules.clear();
    said.push(one.says(WorkloadState::Unmet));
    // One that has just come has all of its time.
    one.schedule("14:46", false);
    one.says(WorkloadState::Kept);
    insta::assert_snapshot!(said.join("\n"));
}

/// Fewer copies than the floor turn it unmet after five minutes, and not
/// because the keeper started again.
#[test]
fn copies_may_be_too_few_for_five_minutes() {
    let mut one = Of1::serves();
    one.says(WorkloadState::Kept);
    one.copies(2, 1);
    one.now = at("14:13");
    let mut said = vec![one.says(WorkloadState::Kept)];
    one.now = at("14:16");
    one.says(WorkloadState::Kept);
    one.now = at("14:17");
    said.push(one.says(WorkloadState::Unmet));
    // The keeper starts again, and has seen nothing yet.
    one.remembers = Remembers::new("", one.now);
    one.copies(2, 0);
    said.push(one.says(WorkloadState::Kept));
    one.now = at("14:23");
    said.push(one.says(WorkloadState::Unmet));
    one.copies(2, 2);
    one.says(WorkloadState::Kept);
    // A cluster that scales it up is waited for by nobody.
    one.copies(4, 3);
    said.push(one.says(WorkloadState::Kept));
    // One that may have one copy is well with it.
    let service = one.service();
    service.at_once = 1;
    (service.versions[0].at_least, service.versions[0].at_most) = (1, 1);
    one.copies(1, 1);
    one.now = at("14:35");
    one.shown().jobs.clear();
    assert!(one.says(WorkloadState::Kept).contains("with 1 copy;"));
    insta::assert_snapshot!(said.join("\n"));
}

#[test]
fn a_service_whose_scenarios_run_in_proofs_alone_is_kept_by_its_ready_path() {
    let mut one = Of1::serves();
    one.record.changelog.clear();
    let scenarios = &mut one.service().versions[0].promise.scenarios;
    scenarios.retain(|name, _| name.as_str() == "pay");
    let file = one.record.workloads.values_mut().next().unwrap();
    file.scenarios.retain(|name, _| name.as_str() == "pay");
    one.proven(1, "14:05", &[("pay", "ppppp")]);
    one.shown().schedules.clear();
    // Nothing checks it after that, and nothing has to.
    one.now = at("23:00");
    assert_eq!(
        one.says(WorkloadState::Kept),
        "serves its callers with 2 copies; no scenario runs on the cadence, so only /healthz says so"
    );
}

#[test]
fn an_open_decision_about_it_leaves_it_unmet() {
    let mut one = Of1::serves();
    let decision = json!({
        "kind": "Decision", "version": "v1alpha1", "cluster": "lab", "about": "shop/checkout",
        "owner": { "team": "shop" }, "cause": "allocation/shop/checkout/room", "question": "What now?",
        "options": [{ "id": "leave", "summary": "Leave it.", "cost": "None." }],
        "fallback": "It stays.", "openedAt": "2026-12-26T14:10:00Z",
    });
    let decision = serde_json::from_value(decision).unwrap();
    let id = tenir_record::Id::new("checkout-room").unwrap();
    one.record.decisions.insert(id, decision);
    let said = one.says(WorkloadState::Unmet);
    assert!(
        said.ends_with("The decision checkout-room waits for team shop"),
        "{said}"
    );
}

/// The cluster cannot be read: nothing of the service is taken for gone.
#[test]
fn a_cluster_that_does_not_answer_moves_nothing() {
    let mut one = Of1::serves();
    one.shown = Err("503".into());
    let of = one.looks();
    assert!(of.leads.is_empty() && of.does.is_empty() && of.busy);
    assert!(of.line.starts_with("open to its callers; "), "{}", of.line);
}

/// A new promise is proven on the version that serves, by a Job of its own
/// number, and the last verdict stands until that is over.
#[test]
fn a_new_promise_is_proven_on_the_version_that_serves() {
    let mut one = Of1::serves();
    one.round("14:10", "p");
    let answer = tenir_record::values::AnswerTime::parse("200ms").unwrap();
    let service = one.record.workloads.values_mut().next().unwrap();
    service
        .workload
        .service
        .as_mut()
        .unwrap()
        .serve
        .answer_within = Some(answer.clone());
    // The entry takes it over first, and nothing is proven until then.
    let of = one.looks();
    assert_eq!(of.leads.len(), 1);
    assert!(of.does.is_empty());
    one.service().versions[0].promise.answer_within = answer;

    let of = one.looks();
    assert_eq!(of.state, WorkloadState::Kept);
    assert!(of.leads.is_empty());
    let [Do::Start { job, .. }] = of.does.as_slice() else {
        panic!("{:?}", of.does);
    };
    assert_eq!(
        job.metadata.name.as_deref(),
        Some("checkout-a49eb7ec-proof-2")
    );
    // It runs at the address that the callers use.
    let args = &job.spec.as_ref().unwrap().template.spec.as_ref().unwrap();
    let args = args.containers[0].args.clone().unwrap();
    assert!(args.contains(&"http://checkout.tenir-services-shop.svc".to_owned()));

    let mut ran = (**job).clone();
    ran.metadata.creation_timestamp = Some(serde_json::from_value(json!(at("14:13"))).unwrap());
    one.shown().jobs.push(ran);
    one.now = at("14:14");
    let mut said = vec![one.says(WorkloadState::Kept)];

    // It fails: the team asks more of it than it does.
    one.proven(2, "14:15", &[("browse", "pff"), ("pay", "ppppp")]);
    one.now = at("14:16");
    said.push(one.says(WorkloadState::Unmet));
    let of = one.looks();
    assert!(
        matches!(of.does.as_slice(), [Do::Clean(job)] if job.metadata.name.as_deref() == Some("checkout-a49eb7ec-proof-2")),
        "{:?}",
        of.does
    );
    insta::assert_snapshot!(said.join("\n"));
}

/// While nobody is served, another version takes the place of the first. Once
/// one serves, the status says that Tenir does not bring in another yet.
#[test]
fn a_file_that_asks_for_another_version_leaves_the_one_that_serves() {
    let mut one = Of1::serves();
    let file = one.record.workloads.values_mut().next().unwrap();
    file.workload.service.as_mut().unwrap().serve.port = Some(9090);
    let of = one.looks();
    assert_eq!(of.state, WorkloadState::Kept);
    assert!(of.leads.is_empty() && of.does.is_empty() && !of.busy);
    let mut said = vec![one.says(WorkloadState::Kept)];

    one.service().versions[0].phase = ServicePhase::Proving;
    let of = one.looks();
    said.push(of.line);
    let [lead] = of.leads.as_slice() else {
        panic!("{:?}", of.leads);
    };
    said.push(format!("Tenir {}", lead.is));
    let next = lead.next.as_ref().unwrap();
    assert_eq!(next.versions.len(), 1);
    assert_eq!(next.versions[0].port, 9090);
    insta::assert_snapshot!(said.join("\n"));
}

#[test]
fn a_cluster_without_the_application_says_what_to_do() {
    let mut one = Of1::serves();
    one.service().versions[0].phase = ServicePhase::Proving;
    one.record.changelog.clear();
    one.shown().deployments.clear();
    let mut said = vec![one.says(WorkloadState::Unmet)];
    one.now = at("14:23");
    said.push(one.says(WorkloadState::Unmet));
    one.unapplied = Some("Argo CD has no application tenir-services".into());
    said.push(one.says(WorkloadState::Unmet));
    insta::assert_snapshot!(said.join("\n"));
}

/// Whoever made a namespace keeps rights in it, so nothing of a team's goes
/// there, and no Secret is asked for in it.
#[test]
fn nothing_is_placed_in_a_namespace_that_somebody_else_made() {
    let mut one = Of1::serves();
    one.record
        .platforms
        .values_mut()
        .next()
        .unwrap()
        .services
        .clear();
    let shop = Name::new("shop").unwrap();
    let mut said = Vec::new();
    for (answer, leads, holds) in [
        (Ok(true), 0, false),
        (Err("503".to_owned()), 0, true),
        (Ok(false), 1, false),
    ] {
        one.taken = [(shop.clone(), answer)].into();
        let of = one.looks();
        assert_eq!((of.leads.len(), of.holds), (leads, holds), "{}", of.line);
        said.push(of.line);
    }
    one.unapplied = Some("Argo CD has no application tenir-services".into());
    let of = one.looks();
    assert!(of.leads.is_empty() && of.holds);
    said.push(of.line);
    insta::assert_snapshot!(said.join("\n"));
}

/// What is said of the application, for an Argo CD of the cluster's own and
/// for Tenir's.
#[test]
fn the_application_that_is_missing_says_whose_turn_it_is() {
    let (mut record, _) = record();
    let cluster = Name::new("lab").unwrap();
    let packs = tenir_packs::Index::builtin().unwrap();
    let inputs = crate::plan::Inputs {
        keeper_image: String::new(),
        keeper_identity: String::new(),
        record_repository: "https://github.com/acme/record.git".into(),
        default_storage_class: None,
        gitops_present: false,
        today: None,
        also: Vec::new(),
        registry_endpoints: Vec::new(),
        registry_read: false,
        issuer: Default::default(),
        for_models: None,
    };
    let of = |record: &Snapshot, why: Unapplied| why.words(record, &cluster, &packs, &inputs);
    let mut said = vec![
        of(&record, Unapplied::Missing),
        of(&record, Unapplied::Unpinned),
    ];
    let version = packs.get("argo-cd").unwrap().pin.version();
    let argo = json!({ "name": "argo-cd", "pack": "argo-cd", "version": version, "reason": "It applies the record." });
    let argo = serde_json::from_value(argo).unwrap();
    let platform = record.platforms.get_mut(&cluster).unwrap();
    platform.components = vec![argo];
    said.push(of(&record, Unapplied::Missing));
    let platform = record.platforms.get_mut(&cluster).unwrap();
    platform.components[0].version = "v3.4.0".into();
    said.push(of(&record, Unapplied::Missing));
    insta::assert_snapshot!(said.join("\n"));
}

/// The copies of a version that was stopped are gone on purpose: nothing is
/// proven, started or called late.
#[test]
fn a_version_that_was_stopped_is_not_missing() {
    let mut one = Of1::serves();
    one.service().versions[0].phase = ServicePhase::Proving;
    one.service().versions[0].stopped = true;
    one.shown().deployments.clear();
    one.now = at("18:00");
    let of = one.looks();
    assert!(of.leads.is_empty() && of.does.is_empty());
    assert!(of.line.contains("took its copies down"), "{}", of.line);
}

impl Of1 {
    /// Its file and its entry promise something else by now.
    fn promises(&mut self, change: impl Fn(&mut ServicePromise)) {
        let promise = &mut self.service().versions[0].promise;
        change(promise);
        let promise = promise.clone();
        let dir = self.record.workloads.values_mut().next().unwrap();
        dir.scenarios
            .retain(|name, _| promise.scenarios.contains_key(name));
        let serve = &mut dir.workload.service.as_mut().unwrap().serve;
        serve.answer_within = Some(promise.answer_within);
    }

    /// The version serves nobody yet, and nothing was proven.
    fn comes_up(&mut self) {
        self.service().versions[0].phase = ServicePhase::Proving;
        self.record.changelog.clear();
        self.shown().schedules.clear();
    }

    /// The Job that Tenir would start for the `number`th proof.
    fn proof(&mut self, number: u32) -> Job {
        let service = self.service().clone();
        let image = "ghcr.io/tenir-dev/tenir:0.10.0";
        let job = proof_job(&service, &service.versions[0], number, image).unwrap();
        let mut job = serde_json::to_value(job).unwrap();
        job["metadata"]["uid"] = json!("0f1e");
        job["metadata"]["creationTimestamp"] = json!(at("14:06"));
        serde_json::from_value(job).unwrap()
    }
}

/// A Job opens a service to its callers, so one that only has the name of a
/// proof counts for nothing, is not deleted by Tenir, and stops the next.
#[test]
fn a_job_that_tenir_did_not_start_proves_nothing() {
    let change = |path: &'static str, value: Value| {
        move |job: &mut Value| *job.pointer_mut(path).unwrap() = value
    };
    let pod = "/spec/template/spec";
    let changes: Vec<Box<dyn FnOnce(&mut Value)>> = vec![
        Box::new(change(
            "/spec/template/spec/containers/0/image",
            json!("evil/true:1"),
        )),
        Box::new(change(
            "/spec/template/spec/serviceAccountName",
            json!("service"),
        )),
        Box::new(change(
            "/spec/template/spec/containers/0/args/2",
            json!("http://mine.svc"),
        )),
        Box::new(change(
            "/spec/template/spec/volumes/0/configMap/name",
            json!("mine"),
        )),
        Box::new(change("/metadata/labels/tenir.dev~1team", json!("other"))),
        Box::new(move |job| {
            job.pointer_mut(pod).unwrap()["containers"][0]["command"] = json!(["true"]);
        }),
    ];
    for change in changes {
        let mut one = Of1::serves();
        one.comes_up();
        let mut job = serde_json::to_value(one.proof(1)).unwrap();
        change(&mut job);
        job["status"] = json!({ "succeeded": 1, "completionTime": at("14:07") });
        one.shown().jobs = vec![serde_json::from_value(job).unwrap()];
        let of = one.looks();
        assert!(of.leads.is_empty() && of.does.is_empty(), "{:?}", of.does);
        assert_eq!(
            of.line,
            "placed on lab; the Job checkout-a49eb7ec-proof-1 in tenir-services-shop has the name of its next proof, and Tenir did not start it. Ops delete it, with `kubectl delete job -n tenir-services-shop checkout-a49eb7ec-proof-1`, and its scenarios run then"
        );
    }
}

/// Tenir was upgraded while the proof ran: it is still Tenir's.
#[test]
fn a_job_of_the_release_before_counts() {
    let mut one = Of1::serves();
    one.comes_up();
    let mut job = serde_json::to_value(one.proof(1)).unwrap();
    job["spec"]["template"]["spec"]["containers"][0]["image"] =
        json!("ghcr.io/tenir-dev/tenir:0.9.0@sha256:aa");
    job["status"] = json!({ "succeeded": 1, "completionTime": at("14:07") });
    one.shown().jobs = vec![serde_json::from_value(job).unwrap()];
    let of = one.looks();
    assert_eq!(of.leads.len(), 1, "{}", of.line);
    assert!(of.leads[0].entry.is_some());
}

/// One look that fails changes nothing about how the copies are scaled.
#[test]
fn a_cluster_that_does_not_say_whether_it_scales_leaves_that_as_it_is() {
    for (was, says, wanted) in [
        (None, Err("503".to_owned()), None),
        (
            Some(Scaling::Fixed),
            Err("503".to_owned()),
            Some(Scaling::Fixed),
        ),
        (None, Ok(false), Some(Scaling::Fixed)),
        (Some(Scaling::Fixed), Ok(true), None),
    ] {
        let mut one = Of1::serves();
        one.service().scaling = was;
        one.service().callers.remove(0);
        one.scales = says;
        let of = one.looks();
        assert_eq!(of.leads.len(), 1, "{}", of.line);
        assert_eq!(of.leads[0].next.as_ref().unwrap().scaling, wanted);
    }
}

/// Whatever is checked in proofs alone has nothing on a schedule that could be
/// late, before its team changes what it promises and after it.
#[test]
fn a_new_promise_of_a_service_without_a_schedule_is_not_late() {
    let mut one = Of1::serves();
    one.record.changelog.clear();
    one.promises(|promise| promise.scenarios.retain(|name, _| name.as_str() == "pay"));
    one.proven(1, "14:05", &[("pay", "ppppp")]);
    one.shown().schedules.clear();
    one.now = at("22:00");
    one.promises(|promise| promise.answer_within = AnswerTime::parse("200ms").unwrap());
    let said = one.says(WorkloadState::Kept);
    assert!(said.contains("pay passed 5 of its last 5 rounds"), "{said}");
}

/// A shorter cadence begins to count when it reached the cluster, or when this
/// keeper saw it, and not at the last round before it.
#[test]
fn a_shorter_cadence_has_its_own_time() {
    let shorter = |one: &mut Of1| {
        let every = Some(values::Duration::parse("1m").unwrap());
        one.service().check_every = every.clone();
        let dir = one.record.workloads.values_mut().next().unwrap();
        dir.workload.service.as_mut().unwrap().serve.check_every = every;
    };
    let mut one = Of1::serves();
    one.now = at("14:29");
    one.says(WorkloadState::Kept);
    shorter(&mut one);
    one.now = at("14:30");
    one.says(WorkloadState::Kept);
    one.now = at("14:39");
    one.says(WorkloadState::Kept);
    one.now = at("14:41");
    one.says(WorkloadState::Unmet);

    // The keeper started again, and the cluster says when it was written.
    let mut one = Of1::serves();
    shorter(&mut one);
    one.now = at("14:30");
    one.says(WorkloadState::Unmet);
    let schedule = &mut one.shown().schedules[0];
    let mut written = serde_json::to_value(&schedule).unwrap();
    written["metadata"]["managedFields"] = json!([
        { "manager": "argocd-controller", "operation": "Apply", "time": at("14:29") },
        { "manager": "kube-controller-manager", "operation": "Update", "subresource": "status",
          "time": at("14:29") },
    ]);
    *schedule = serde_json::from_value(written).unwrap();
    one.says(WorkloadState::Kept);
}

/// A question that the cluster does not answer is no fault of the service's.
#[test]
fn a_service_that_cannot_be_looked_at_keeps_its_state_for_five_minutes() {
    let mut one = Of1::serves();
    one.says(WorkloadState::Kept);
    one.shown = Err("503".into());
    one.now = at("14:14");
    let mut said = vec![one.says(WorkloadState::Kept)];
    let of = one.looks();
    assert!(of.holds && of.leads.is_empty() && of.does.is_empty());
    one.now = at("14:18");
    said.push(one.says(WorkloadState::Unmet));
    insta::assert_snapshot!(said.join("\n"));
}

/// Nobody knows how many copies answered while nobody looked.
#[test]
fn a_time_without_a_look_is_no_time_without_copies() {
    let mut one = Of1::serves();
    one.gap = Duration::from_secs(120);
    one.says(WorkloadState::Kept);
    one.copies(2, 1);
    one.now = at("14:20");
    one.says(WorkloadState::Kept);
    for minute in ["14:21", "14:22", "14:23", "14:24"] {
        one.now = at(minute);
        one.says(WorkloadState::Kept);
    }
    one.now = at("14:25");
    one.says(WorkloadState::Unmet);
}

/// A copy that is away for a moment takes back nothing that is open.
#[test]
fn the_change_that_opens_a_draft_stays_while_a_copy_is_away() {
    let mut one = Of1::serves();
    one.comes_up();
    one.promises(|promise| promise.scenarios.clear());
    let of = one.looks();
    let [lead] = &of.leads[..] else {
        panic!("{:?}", of.leads);
    };
    let branch = lead.branch.clone();
    one.copies(2, 1);
    one.now = at("14:13");
    assert!(
        one.looks().leads.is_empty(),
        "nothing opens before all answer"
    );
    one.open.insert(branch, one.record.clone());
    assert_eq!(one.looks().leads.len(), 1);
    one.now = at("14:18");
    assert!(one.looks().leads.is_empty(), "too few for five minutes");
}

/// While it serves nobody, its file is followed before its callers come in.
#[test]
fn a_caller_that_was_taken_out_never_comes_in() {
    let mut one = Of1::serves();
    one.comes_up();
    let mut job = serde_json::to_value(one.proof(1)).unwrap();
    job["status"] = json!({ "succeeded": 1, "completionTime": at("14:07") });
    one.shown().jobs = vec![serde_json::from_value(job).unwrap()];
    let of = one.looks();
    assert_eq!(of.leads[0].is, "is opening it to its callers");
    let dir = one.record.workloads.values_mut().next().unwrap();
    dir.workload
        .service
        .as_mut()
        .unwrap()
        .serve
        .callers
        .remove(0);
    let of = one.looks();
    let [lead] = &of.leads[..] else {
        panic!("{:?}", of.leads);
    };
    assert_eq!(lead.is, "is taking over what its file changed");
    assert_eq!(lead.next.as_ref().unwrap().callers.len(), 1);
}

/// A draft that gets scenarios stays one until they have passed.
#[test]
fn a_draft_that_gets_scenarios_says_where_they_are() {
    let mut one = Of1::serves();
    one.record.changelog.clear();
    let of = one.looks();
    assert_eq!(of.state, WorkloadState::Draft);
    assert_eq!(
        of.line,
        "serves its callers with 2 copies; its first scenarios have not passed yet"
    );
    assert!(matches!(of.does[..], [Do::Start { .. }]), "{:?}", of.does);
}

/// A proof that failed on what serves ends for a scenario with as many good
/// rounds as the rule looks back over. One that no round runs stands.
#[test]
fn a_failed_proof_of_what_serves_ends_with_good_rounds() {
    let mut one = Of1::serves();
    one.proven(2, "14:07", &[("browse", "pff"), ("pay", "ppppp")]);
    let mut said = vec![one.says(WorkloadState::Unmet)];
    for time in ["14:16", "14:26", "14:36", "14:46"] {
        one.round(time, "p");
    }
    one.now = at("14:47");
    one.says(WorkloadState::Unmet);
    one.round("14:56", "p");
    one.now = at("14:57");
    said.push(one.says(WorkloadState::Kept));
    // And it is judged as any other from then on.
    one.round("15:06", "f");
    one.round("15:16", "f");
    one.now = at("15:17");
    one.says(WorkloadState::Unmet);

    one.proven(3, "15:20", &[("browse", "ppppp"), ("pay", "ff")]);
    for minute in 21..30 {
        one.round(&format!("15:{minute}"), "p");
    }
    one.now = at("15:30");
    said.push(one.says(WorkloadState::Unmet));
    insta::assert_snapshot!(said.join("\n"));
}
