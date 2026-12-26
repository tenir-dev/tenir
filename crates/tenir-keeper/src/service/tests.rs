// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a service leads to, state by state, from a record and a cluster that
//! the test writes. The way from one state to the next, with the gate and the
//! pull requests, is `tests/place_service.rs`.

use std::collections::BTreeMap;
use std::path::Path;

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::{CronJob, Job};
use k8s_openapi::api::core::v1::Pod;
use serde_json::{Value, json};
use tenir_packs::render::service::checks::{CHECKS_LABEL, JOB_LABEL, PROMISE_LABEL, SCHEDULED_JOB};
use tenir_packs::render::service::{SERVICE_LABEL, VERSION_LABEL};
use tenir_record::service::{PlacedService, ServicePhase};
use tenir_record::values::{Timestamp, WorkloadRef};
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
            scales: &Ok(true),
            taken: &self.taken,
            open: &BTreeMap::new(),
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
    assert!(of.line.contains("cannot see its copies now"), "{}", of.line);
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
        matches!(of.does.as_slice(), [Do::Clean(job)] if job == "checkout-a49eb7ec-proof-2"),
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
