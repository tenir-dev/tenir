// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The checks of a service: what they send, in a ConfigMap for each promise,
//! the CronJob that keeps the version that serves to its own, and the Job by
//! which the keeper proves a version, [`proof_job`]. That Job is in no file:
//! the keeper creates it, and the guard ([`super::guard`]) admits that one
//! alone.
//!
//! Every check runs Tenir's own image as [`ACCOUNT`], with no token and no
//! Secret, and calls the service as any caller does. Its Job and its pod name
//! the version and the promise that it ran against, so a round counts for
//! those and for no other.

use std::collections::BTreeMap;

use k8s_openapi::api::batch::v1::Job;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tenir_record::service::{
    CHECK_EVERY_DEFAULT, PlacedService, ServicePhase, ServicePromise, ServiceVersion,
};
use tenir_record::values::{Duration, WorkloadRef};

use super::{Of, TEAM_LABEL, VERSION_LABEL, address, candidate_name, version_name};
use crate::render::model::{cpu, memory, restricted, restricted_pod};
use crate::render::service_plan::{PLAN_DIR, PLAN_FILE, Plan, arguments};

/// The account that a check runs as. It has no right in Kubernetes.
pub const ACCOUNT: &str = "tenir-scenario";
/// The label of a check, which names the service that it calls. A check never
/// carries [`super::SERVICE_LABEL`]: that one is what callers are let in by.
pub const CHECKS_LABEL: &str = "tenir.dev/checks";
/// The digest of the promise that a check was judged by.
pub const PROMISE_LABEL: &str = "tenir.dev/promise";
/// What kind of check it is: the keeper's, or one of the schedule.
pub const JOB_LABEL: &str = "tenir.dev/job";
pub const PROOF_JOB: &str = "service-proof";
pub const SCHEDULED_JOB: &str = "service-check";

/// The container of a check, and its one volume.
pub(super) const CONTAINER: &str = "check";
pub(super) const VOLUME: &str = "plan";
/// The user of Tenir's image.
pub(super) const USER: u32 = 10_001;

/// What a check may use. It has no limit of CPU: one that is held back would
/// measure its own waiting as the service's.
pub const CPU_M: u64 = 50;
pub const MEMORY_MI: u64 = 64;
pub const LIMIT_MI: u64 = 128;
/// How many checks of a service run at once: a round of the schedule, and a
/// proof.
pub const PODS_PER_SERVICE: u64 = 2;

/// How many finished rounds of each ending stay beside those that the pass
/// rule looks back over: some rounds were for another version or promise, and
/// some told nothing.
pub const ROUNDS_BESIDE: u32 = 5;

/// While a version is held, a round runs this often at the least, so that the
/// watch over the new one is over in time.
const WATCHED_SECONDS: u64 = 600;

/// The largest file of a ConfigMap, as JSON writes it inside another text. Argo
/// CD keeps each object that it applies in an annotation of that object, and
/// Kubernetes takes 262,144 bytes of annotations: one ConfigMap that is larger
/// would hold up the sync of every service.
const PLAN_BYTES_MAX: usize = 200_000;

/// The most that Tenir numbers the proofs of one version up to.
pub const PROOFS_MAX: u32 = 999;

/// The name of the ConfigMap that holds what the checks of `promise` send.
pub fn config_map(service: &PlacedService, promise: &ServicePromise) -> String {
    format!("{}-scenarios-{}", service.workload.name, promise.digest())
}

/// The name of the CronJob that keeps the version that serves to its promise.
pub fn schedule_name(service: &PlacedService) -> String {
    format!("{}-check", service.workload.name)
}

/// The name of the `nth` Job that proves a version.
pub fn proof_name(service: &PlacedService, version: &ServiceVersion, nth: u32) -> String {
    format!("{}-proof-{nth}", version_name(service, version))
}

fn plan(promise: &ServicePromise) -> Result<Plan, String> {
    let plan = Plan::of(promise)?;
    let bytes = json!(plan.text()).to_string().len();
    if bytes > PLAN_BYTES_MAX {
        return Err(format!(
            "its scenarios take {bytes} bytes together, and {PLAN_BYTES_MAX} is the most: make a request's body shorter"
        ));
    }
    Ok(plan)
}

/// What the keeper's Job does with a version: whom it calls, for how many
/// rounds, and whether it leaves out what is for proofs only.
pub(super) struct Proof {
    pub arguments: Vec<String>,
    pub deadline_seconds: u64,
}

impl Proof {
    /// By where the version is in its life. One that is on its way in is
    /// proven where only the checks reach it. One that serves is proven at the
    /// service's own address, after its team changed what it promises. One
    /// that is held runs a single round before Tenir goes back to it, of what
    /// the schedule sends, since that is what the other one failed. No address
    /// leads to any other, and one without scenarios has nothing to prove.
    pub fn of(service: &PlacedService, version: &ServiceVersion) -> Result<Option<Self>, String> {
        if version.promise.scenarios.is_empty() {
            return Ok(None);
        }
        let plan = plan(&version.promise)?;
        let scheduled = plan.round(true).next().is_some();
        let (at, rounds, cadence) = match version.phase {
            ServicePhase::Proving => (candidate_name(service), plan.rounds, false),
            ServicePhase::Serving => (service.workload.name.to_string(), plan.rounds, false),
            ServicePhase::Held => (candidate_name(service), 1, scheduled),
            ServicePhase::Raised | ServicePhase::Leaving => return Ok(None),
        };
        Ok(Some(Self {
            arguments: arguments(&address(&service.workload.team, &at), rounds, cadence),
            deadline_seconds: plan.job_seconds(rounds, cadence),
        }))
    }
}

fn labels(service: &PlacedService, version: &ServiceVersion, job: &str) -> Value {
    json!({
        "app.kubernetes.io/managed-by": "tenir",
        TEAM_LABEL: service.workload.team.as_str(),
        CHECKS_LABEL: service.workload.name.as_str(),
        VERSION_LABEL: version.id,
        PROMISE_LABEL: version.promise.digest(),
        JOB_LABEL: job,
    })
}

/// What a Job of a check holds, the keeper's or one of the schedule: one pod,
/// once.
fn job_spec(
    service: &PlacedService,
    version: &ServiceVersion,
    job: &str,
    image: &str,
    arguments: &[String],
    deadline_seconds: u64,
) -> Value {
    let mut security = restricted_pod();
    security["runAsUser"] = json!(USER);
    security["runAsGroup"] = json!(USER);
    json!({
        "backoffLimit": 0,
        "activeDeadlineSeconds": deadline_seconds,
        "template": {
            "metadata": { "labels": labels(service, version, job) },
            "spec": {
                "serviceAccountName": ACCOUNT,
                "automountServiceAccountToken": false,
                "enableServiceLinks": false,
                "restartPolicy": "Never",
                // The Job's, once more: a pod that has one counts in the quota
                // of the checks, and any other in that of the copies.
                "activeDeadlineSeconds": deadline_seconds,
                "securityContext": security,
                "containers": [{
                    "name": CONTAINER,
                    "image": image,
                    "args": arguments,
                    "resources": {
                        "requests": { "cpu": cpu(CPU_M), "memory": memory(MEMORY_MI) },
                        "limits": { "memory": memory(LIMIT_MI) },
                    },
                    "securityContext": restricted(),
                    "volumeMounts": [{ "name": VOLUME, "mountPath": PLAN_DIR, "readOnly": true }],
                }],
                "volumes": [{
                    "name": VOLUME,
                    "configMap": { "name": config_map(service, &version.promise) },
                }],
            },
        },
    })
}

/// The `nth` Job, from 1, by which the keeper proves a version of `service`,
/// in the namespace of the team's services. It runs `tenir service-proof` with
/// Tenir's own `image`, sends the version's scenarios as many rounds as its
/// pass rule counts, one after another, and leaves what it saw in its
/// termination message. A version that is held runs one round.
pub fn proof_job(
    service: &PlacedService,
    version: &ServiceVersion,
    nth: u32,
    image: &str,
) -> Result<Job, String> {
    let of = Of::new(service);
    if !(1..=PROOFS_MAX).contains(&nth) {
        return Err(format!(
            "the proofs of a version are numbered from 1 to {PROOFS_MAX}, and this would be {nth}"
        ));
    }
    let proof = Proof::of(service, version)?.ok_or_else(|| {
        format!(
            "{} has nothing to prove: it is {}, with {} scenarios",
            version_name(service, version),
            version.phase.as_str(),
            version.promise.scenarios.len(),
        )
    })?;
    serde_json::from_value(json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": proof_name(service, version, nth),
            "namespace": of.namespace,
            "labels": labels(service, version, PROOF_JOB),
        },
        "spec": job_spec(
            service,
            version,
            PROOF_JOB,
            image,
            &proof.arguments,
            proof.deadline_seconds,
        ),
    }))
    .map_err(|e| format!("the proof's Job is none: {e}"))
}

/// A schedule that runs every `seconds`, which are one of the times that the
/// record allows: parts of an hour or of a day that leave no rest. The minute,
/// and the hour where a round is hours apart, come from the service's name: so
/// not all services start at once, and one always starts at the same.
fn schedule(workload: &WorkloadRef, seconds: u64) -> String {
    let digest = Sha256::digest(workload.to_string());
    let own = digest[..8]
        .iter()
        .fold(0_u64, |number, byte| number << 8 | u64::from(*byte));
    let (minute, hour) = (own % 60, own / 60 % 24);
    match (seconds / 60, seconds / 3_600) {
        (0 | 1, _) => "* * * * *".to_owned(),
        (every, 0) => format!("{}-59/{every} * * * *", minute % every),
        (_, 1) => format!("{minute} * * * *"),
        (_, every @ 2..=23) => format!("{minute} {}-23/{every} * * *", hour % every),
        _ => format!("{minute} {hour} * * *"),
    }
}

/// How often the checks of the version that serves run, in seconds.
fn every_seconds(of: &Of<'_>) -> Result<u64, String> {
    let every = match &of.service.check_every {
        Some(every) => every.seconds(),
        None => Duration::parse(CHECK_EVERY_DEFAULT)?.seconds(),
    };
    Ok(match of.in_phase(&[ServicePhase::Held]) {
        Some(_) => every.min(WATCHED_SECONDS),
        None => every,
    })
}

/// What the checks of a service send, for each promise that one of its
/// versions is still judged by, and their schedule against the version that
/// serves, when it has a scenario that is not for proofs only.
pub(super) fn of(of: &Of<'_>, image: &str) -> Result<Vec<Value>, String> {
    let service = of.service;
    let judged = service.versions.iter().filter(|version| {
        version.phase != ServicePhase::Leaving && !version.promise.scenarios.is_empty()
    });
    let mut plans = BTreeMap::new();
    for version in judged {
        let promise = &version.promise;
        plans.insert(config_map(service, promise), (plan(promise)?, promise));
    }
    // They can change, unlike a task's: its name says the promise, and a later
    // Tenir may write the same promise in another way.
    let mut objects: Vec<Value> = plans
        .iter()
        .map(|(name, (plan, promise))| {
            let mut metadata = of.metadata(name);
            metadata["labels"][PROMISE_LABEL] = json!(promise.digest());
            json!({
                "apiVersion": "v1",
                "kind": "ConfigMap",
                "metadata": metadata,
                "data": { PLAN_FILE: plan.text() },
            })
        })
        .collect();
    let serving = of
        .in_phase(&[ServicePhase::Serving])
        .and_then(|version| {
            let (plan, _) = plans.get(&config_map(service, &version.promise))?;
            Some((version, plan))
        })
        .filter(|(_, plan)| plan.round(true).next().is_some());
    if let Some((version, plan)) = serving {
        let every = every_seconds(of)?;
        let kept = plan.rounds + ROUNDS_BESIDE;
        let to = address(&service.workload.team, of.name());
        objects.push(json!({
            "apiVersion": "batch/v1",
            "kind": "CronJob",
            "metadata": of.metadata(&schedule_name(service)),
            "spec": {
                "schedule": schedule(&service.workload, every),
                "timeZone": "Etc/UTC",
                // Written, so that one that somebody suspended goes on again.
                "suspend": false,
                "concurrencyPolicy": "Forbid",
                // A round that could not start on time, as one that waited for
                // the last, is run late and not left out.
                "startingDeadlineSeconds": every,
                // They are what the pass rule is judged by, and Kubernetes
                // would keep three and one.
                "successfulJobsHistoryLimit": kept,
                "failedJobsHistoryLimit": kept,
                "jobTemplate": {
                    "metadata": { "labels": labels(service, version, SCHEDULED_JOB) },
                    "spec": job_spec(
                        service,
                        version,
                        SCHEDULED_JOB,
                        image,
                        &arguments(&to, 1, true),
                        plan.job_seconds(1, true),
                    ),
                },
            },
        }));
    }
    Ok(objects)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// The minutes of a day at which one of these schedules starts.
    fn starts(schedule: &str) -> Vec<u64> {
        let fields: Vec<&str> = schedule.split(' ').collect();
        assert_eq!(fields[2..], ["*", "*", "*"]);
        let values = |field: &str, below: u64| -> Vec<u64> {
            let (range, step) = field.split_once('/').unwrap_or((field, "1"));
            let (from, to) = match range {
                "*" => (0, below - 1),
                _ => range.split_once('-').map_or_else(
                    || (range.parse().unwrap(), range.parse().unwrap()),
                    |(from, to)| (from.parse().unwrap(), to.parse().unwrap()),
                ),
            };
            assert!(to < below);
            (from..=to).step_by(step.parse().unwrap()).collect()
        };
        let minutes = values(fields[0], 60);
        let hours = values(fields[1], 24);
        hours
            .iter()
            .flat_map(|hour| minutes.iter().map(move |minute| hour * 60 + minute))
            .collect()
    }

    /// Any two rounds are as far apart as `checkEvery` says, over midnight
    /// too, for every time that the record allows.
    #[test]
    fn a_schedule_is_even() {
        for name in ["checkout", "cart", "search", "stock", "a"] {
            let workload = WorkloadRef::parse(&format!("shop/{name}")).unwrap();
            for every in [
                1, 2, 3, 4, 5, 6, 10, 12, 15, 20, 30, 60, 120, 180, 240, 360, 480, 720, 1440,
            ] {
                let schedule = schedule(&workload, every * 60);
                let mut starts = starts(&schedule);
                assert_eq!(starts.len() as u64, 1440 / every, "{schedule}");
                starts.push(starts[0] + 1440);
                assert!(
                    starts.windows(2).all(|two| two[1] - two[0] == every),
                    "{every} minutes: {schedule}"
                );
            }
        }
    }

    #[test]
    fn services_start_at_minutes_of_their_own() {
        let minutes: BTreeSet<String> = (0..60)
            .map(|n| WorkloadRef::parse(&format!("shop/service-{n}")).unwrap())
            .map(|workload| schedule(&workload, 3_600))
            .collect();
        assert!(minutes.len() > 30, "{minutes:?}");
    }
}
