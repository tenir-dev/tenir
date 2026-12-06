// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Run checks: every finished run is
//! judged on its time, its exit code, its memory and the hosts the egress
//! gateway refused it. The refusals are the `egress denied` lines of the
//! gateway's `ext-proc` container, by the actor's atespace and name, which is
//! the run's task. A host that no rule names fails in the sandbox's DNS and
//! is recorded nowhere, so only refusals at the gateway count.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;
use kube::api::{ListParams, LogParams};
use serde::{Deserialize, Serialize};
use tenir_cluster::Reader;
use tenir_cluster::jobs::{JobState, result_of};
use tenir_packs::render::runs_namespace;
use tenir_record::platform::Placed;
use tenir_record::values::{Quantity, WorkloadRef};

use crate::run::{Outcome, RunResult};

const MIB: u64 = 1 << 20;

/// Why a run did not keep its workload's promise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Cause {
    /// It did not finish within its finish time.
    Late,
    /// It ended with an exit code other than 0, or without one.
    Failed,
    /// Its peak memory reached its limit.
    Memory,
    /// The egress gateway refused it a host.
    Refused,
}

/// One cause, with what showed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub cause: Cause,
    pub evidence: String,
}

/// The checks of a workload's last finished run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunCheck {
    pub workload: WorkloadRef,
    /// The run's Job.
    pub job: String,
    pub result: RunResult,
    pub findings: Vec<Finding>,
    /// When its Job was made, as RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<String>,
    /// The task template its Job ran, by name: the version of the workload
    /// that ran it. A template's name carries a hash of its content, so a
    /// new version, which has a new image, has a new template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// When the workload's last run without a finding was made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_good: Option<String>,
    /// Where a failure started, once the keeper has looked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnosis: Option<crate::diagnose::Diagnosis>,
    /// The causes of the finished run before this one, as its Job shows
    /// them, the gateway's refusals aside: what the crew was told of last,
    /// for a keeper that has not judged the workload since it started.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<Cause>,
}

impl RunCheck {
    pub fn causes(&self) -> BTreeSet<Cause> {
        self.findings.iter().map(|f| f.cause).collect()
    }
}

/// Whether AX ended the run for going over its memory limit.
pub fn killed_for_memory(result: &RunResult) -> bool {
    result
        .detail
        .as_deref()
        .is_some_and(|d| d.contains("exceeding its memory limit") || d.contains("OOMKilled"))
}

/// The memory limit a run ran with, in bytes: its own, or else its
/// workload's as it is placed now, for a result that does not keep it.
pub fn limit_bytes(result: &RunResult, placed: &Placed) -> u64 {
    let limit = result
        .memory_limit
        .as_deref()
        .and_then(|q| Quantity::parse(q).ok())
        .unwrap_or_else(|| placed.allocation.memory.clone());
    u64::try_from(limit.millis() / 1000).unwrap_or(u64::MAX)
}

/// Whether a run ran with less memory than its workload has now: whatever
/// it found, the workload as it is placed has not run yet.
pub fn ran_with_less(result: &RunResult, placed: &Placed) -> bool {
    let now = u64::try_from(placed.allocation.memory.millis() / 1000).unwrap_or(u64::MAX);
    limit_bytes(result, placed) < now
}

/// The memory a run took, in MiB: its peak, or the limit it ran with when
/// it was killed there, since the usage records can stop short of the
/// limit.
pub fn used_mebibytes(result: &RunResult, placed: &Placed) -> u64 {
    let peak = result.peak_memory_bytes.div_ceil(MIB);
    if killed_for_memory(result) {
        peak.max(limit_bytes(result, placed) / MIB)
    } else {
        peak
    }
}

/// What one finished run did against its workload's promise.
pub fn judge(result: &RunResult, placed: &Placed) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut found = |cause, evidence: String| findings.push(Finding { cause, evidence });
    let limit = placed.finish_within.seconds();
    match (result.outcome, result.ran_for_seconds) {
        (Outcome::Deadline, _) => found(
            Cause::Late,
            format!("it was still running when its {limit}s were up"),
        ),
        (_, Some(ran)) if ran > limit as f64 => found(
            Cause::Late,
            format!("it ran {ran:.0}s, and it has {limit}s"),
        ),
        _ => {}
    }
    match (result.outcome, result.exit_code) {
        (Outcome::Exited, Some(0)) | (Outcome::Deadline, _) => {}
        (Outcome::Exited, Some(code)) => found(Cause::Failed, format!("it exited with {code}")),
        (outcome, _) => found(
            Cause::Failed,
            format!(
                "it did not finish ({outcome:?}){}",
                result
                    .detail
                    .as_ref()
                    .map(|d| format!(": {d}"))
                    .unwrap_or_default()
            ),
        ),
    }
    let memory = limit_bytes(result, placed);
    // The usage records can stop short of the limit that killed the run.
    let killed = killed_for_memory(result);
    if memory > 0 && (result.peak_memory_bytes >= memory || killed) {
        found(
            Cause::Memory,
            if killed {
                format!(
                    "it was killed at its {} MiB limit, at a peak of {} MiB",
                    memory / MIB,
                    result.peak_memory_bytes.div_ceil(MIB)
                )
            } else {
                format!(
                    "its peak was {} MiB of its {} MiB",
                    result.peak_memory_bytes.div_ceil(MIB),
                    memory / MIB
                )
            },
        );
    }
    if !result.refused_hosts.is_empty() {
        found(
            Cause::Refused,
            format!(
                "the egress gateway refused it {}",
                result.refused_hosts.join(", ")
            ),
        );
    }
    findings
}

/// The hosts the egress gateway refused an actor, from the `ext-proc`
/// container's JSON log. A run's actor has one of the names `actors` lists.
pub fn refusals(log: &str, atespace: &str, actors: &[String]) -> Vec<String> {
    let mut hosts = BTreeSet::new();
    for line in log.lines() {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let denied = entry["msg"]
            .as_str()
            .is_some_and(|m| m.starts_with("egress denied"));
        if !denied
            || entry["actor"]["atespace"].as_str() != Some(atespace)
            || !entry["actor"]["name"]
                .as_str()
                .is_some_and(|name| actors.iter().any(|actor| actor == name))
        {
            continue;
        }
        let host = [&entry["host"], &entry["sni"], &entry["authority"]]
            .into_iter()
            .filter_map(serde_json::Value::as_str)
            .find(|h| !h.is_empty());
        if let Some(host) = host {
            let host = host.rsplit_once(':').map_or(host, |(name, port)| {
                if port.bytes().all(|b| b.is_ascii_digit()) {
                    name
                } else {
                    host
                }
            });
            hosts.insert(host.to_owned());
        }
    }
    hosts.into_iter().collect()
}

/// What reads the placed workloads' last runs, as an object the keeper can
/// hold.
pub trait RunChecks: Send + Sync {
    fn latest<'a>(
        &'a self,
        placed: &'a [Placed],
    ) -> Pin<Box<dyn Future<Output = Vec<RunCheck>> + Send + 'a>>;
}

/// The runs on the cluster: their Jobs' results, and the egress gateway's
/// log in Agent Substrate's namespace.
pub struct ClusterRunChecks {
    pub reader: Reader,
    pub substrate_namespace: String,
}

impl ClusterRunChecks {
    async fn gateway_log(&self, since: Option<&str>) -> String {
        let client = self.reader.read_only_client();
        let pods: kube::Api<Pod> = kube::Api::namespaced(client, &self.substrate_namespace);
        let Ok(found) = pods
            .list(&ListParams::default().labels("app=atenet-egress"))
            .await
        else {
            return String::new();
        };
        let since_time = since
            .and_then(|s| s.parse::<jiff::Timestamp>().ok())
            .and_then(|t| k8s_openapi::jiff::Timestamp::from_second(t.as_second()).ok());
        let params = LogParams {
            container: Some("ext-proc".into()),
            since_time,
            ..LogParams::default()
        };
        let mut text = String::new();
        for pod in found.items {
            let Some(name) = pod.metadata.name else {
                continue;
            };
            if let Ok(log) = pods.logs(&name, &params).await {
                text.push_str(&log);
                text.push('\n');
            }
        }
        text
    }

    async fn last_run(&self, placed: &Placed) -> Option<RunCheck> {
        let w = &placed.workload;
        let jobs = self
            .reader
            .list_in::<Job>(
                &runs_namespace(&w.team),
                &ListParams::default().labels(&format!("tenir.dev/workload={}.{}", w.team, w.name)),
            )
            .await
            .ok()?
            .items;
        let mut check = last_of(&jobs, placed)?;
        // The run's actor is named after its task: with two hyphens, or with
        // one when the run started before the run driver wrote two.
        let actors = crate::run::task_names(w.name.as_str(), &check.result.run);
        let log = self.gateway_log(check.started.as_deref()).await;
        check.result.refused_hosts = refusals(&log, w.team.as_str(), &actors);
        check.findings = judge(&check.result, placed);
        Some(check)
    }
}

/// The check of the last finished run among a workload's Jobs, before the
/// gateway's refusals are read: none while a newer run is still going.
pub fn last_of(jobs: &[Job], placed: &Placed) -> Option<RunCheck> {
    let mut finished: Vec<(String, String, RunResult, Option<String>)> = jobs
        .iter()
        .filter_map(|job| {
            let found = result_of(job);
            if found.state == JobState::Running {
                return None;
            }
            let name = job.metadata.name.clone().unwrap_or_default();
            // A Job that finished without a result it can be judged by
            // failed: nothing says how its run went.
            let result = found
                .result
                .and_then(|r| serde_json::from_value::<RunResult>(r).ok())
                .unwrap_or_else(|| {
                    let ended = match &found.state {
                        JobState::Failed { reason, message } => {
                            format!("it failed ({reason}: {message})")
                        }
                        _ => "it succeeded".to_owned(),
                    };
                    RunResult::missing(
                        &placed.workload.to_string(),
                        &name,
                        format!("its Job finished without a result: {ended}"),
                    )
                });
            let created = job
                .metadata
                .creation_timestamp
                .as_ref()
                .map(|t| t.0.to_string())
                .unwrap_or_default();
            Some((created, name, result, task_of(job)))
        })
        .collect();
    finished.sort_by(|a, b| a.0.cmp(&b.0));
    let (created, job, result, task) = finished.pop()?;
    let before: Vec<Cause> = finished.last().map_or_else(Vec::new, |(_, _, r, _)| {
        judge(r, placed)
            .iter()
            .map(|f| f.cause)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    });
    // A newer run is still going, such as one Tenir started again: the
    // last finished one no longer tells how the workload does.
    let newer_running = jobs.iter().any(|job| {
        result_of(job).state == JobState::Running
            && job
                .metadata
                .creation_timestamp
                .as_ref()
                .is_some_and(|t| t.0.to_string() > created)
    });
    if newer_running {
        return None;
    }
    let findings = judge(&result, placed);
    // The refusals of earlier runs are not read again; their own
    // findings are enough to tell a good run.
    let last_good = finished
        .iter()
        .rev()
        .find(|(_, _, r, _)| judge(r, placed).is_empty())
        .map(|(created, _, _, _)| created.clone());
    Some(RunCheck {
        workload: placed.workload.clone(),
        job,
        result,
        findings,
        started: Some(created),
        task,
        last_good,
        diagnosis: None,
        before,
    })
}

/// The name of the task template that a run's Job mounts, as the
/// workload's CronJob gives it: the version of the workload that ran.
fn task_of(job: &Job) -> Option<String> {
    job.spec
        .as_ref()?
        .template
        .spec
        .as_ref()?
        .volumes
        .as_ref()?
        .iter()
        .find(|v| v.name == "task")?
        .config_map
        .as_ref()
        .map(|c| c.name.clone())
        .filter(|name| !name.is_empty())
}

impl RunChecks for ClusterRunChecks {
    fn latest<'a>(
        &'a self,
        placed: &'a [Placed],
    ) -> Pin<Box<dyn Future<Output = Vec<RunCheck>> + Send + 'a>> {
        Box::pin(async move {
            let mut checks = Vec::new();
            for p in placed {
                if let Some(check) = self.last_run(p).await {
                    checks.push(check);
                }
            }
            checks
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placed() -> Placed {
        tenir_record::parse::from_yaml::<tenir_record::platform::Platform>(&format!(
            "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.3.0\ncomponents: []\nworkloads:\n  - workload: growth/notes\n    image: ghcr.io/acme/agents/notes:wrap-1-2@sha256:{d}\n    original: ghcr.io/acme/notes@sha256:{d}\n    command: [/agent]\n    finishWithin: 5m\n    allocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\n    reach: {{ hosts: [api.github.com] }}\n",
            d = "d".repeat(64)
        ))
        .unwrap()
        .workloads
        .remove(0)
    }

    fn result(outcome: Outcome, code: Option<i32>, ran: Option<f64>, peak_mib: u64) -> RunResult {
        let mut result: RunResult = serde_json::from_value(serde_json::json!({
            "workload": "growth/notes", "run": "20261120t070003-7f3a", "outcome": "exited",
            "exitCode": null, "exitCodeFrom": crate::run::EXIT_CODE_FROM,
            "readyAfterSeconds": 1.0, "ranForSeconds": null, "cpuSeconds": 0.5,
            "peakMemoryBytes": 0, "usageComplete": true, "refusedHosts": [],
            "scenario": null, "logTail": "",
        }))
        .unwrap();
        result.outcome = outcome;
        result.exit_code = code;
        result.ran_for_seconds = ran;
        result.peak_memory_bytes = peak_mib * MIB;
        result
    }

    fn causes(findings: &[Finding]) -> Vec<Cause> {
        findings.iter().map(|f| f.cause).collect()
    }

    #[test]
    fn a_run_that_keeps_its_promise_has_no_findings() {
        assert!(
            judge(
                &result(Outcome::Exited, Some(0), Some(42.0), 120),
                &placed()
            )
            .is_empty()
        );
    }

    #[test]
    fn a_run_is_late_when_its_time_is_up_or_it_ran_longer() {
        let late = judge(&result(Outcome::Deadline, None, None, 120), &placed());
        assert_eq!(
            causes(&late),
            [Cause::Late],
            "a run stopped at its deadline is late only"
        );
        let longer = judge(
            &result(Outcome::Exited, Some(0), Some(301.0), 120),
            &placed(),
        );
        assert_eq!(causes(&longer), [Cause::Late]);
        assert!(longer[0].evidence.contains("301s"), "{longer:?}");
    }

    #[test]
    fn a_run_fails_on_its_exit_code_or_when_it_does_not_finish() {
        let exited = judge(&result(Outcome::Exited, Some(3), Some(4.0), 120), &placed());
        assert_eq!(causes(&exited), [Cause::Failed]);
        assert_eq!(exited[0].evidence, "it exited with 3");
        for outcome in [
            Outcome::NotStarted,
            Outcome::LogLost,
            Outcome::Ended,
            Outcome::NoResult,
        ] {
            assert_eq!(
                causes(&judge(&result(outcome, None, None, 0), &placed())),
                [Cause::Failed],
                "{outcome:?}"
            );
        }
    }

    #[test]
    fn a_run_killed_at_its_memory_limit_is_found_below_its_recorded_peak() {
        let mut killed = result(Outcome::Ended, None, Some(4.0), 253);
        killed.detail =
            Some("AX ended the task: failed with 0: killed for exceeding its memory limit".into());
        let findings = judge(&killed, &placed());
        assert_eq!(causes(&findings), [Cause::Failed, Cause::Memory]);
        assert!(
            findings[1].evidence.contains("killed at its 256 MiB limit"),
            "{findings:?}"
        );
        assert_eq!(
            used_mebibytes(&killed, &placed()),
            256,
            "it needed its whole limit"
        );
    }

    /// A run's Job, made at `created`, finished or not, with the result
    /// its run driver wrote when it wrote one.
    fn job(name: &str, created: &str, state: &str, result: Option<&RunResult>) -> Job {
        let mut annotations = serde_json::Map::new();
        if let Some(result) = result {
            annotations.insert(
                tenir_cluster::jobs::RESULT_ANNOTATION.into(),
                serde_json::to_string(result).unwrap().into(),
            );
        }
        let status = match state {
            "succeeded" => serde_json::json!({ "succeeded": 1 }),
            "failed" => serde_json::json!({ "failed": 1, "conditions": [
                { "type": "Failed", "status": "True", "reason": "BackoffLimitExceeded", "message": "Job has reached the specified backoff limit" }
            ] }),
            _ => serde_json::json!({ "active": 1 }),
        };
        serde_json::from_value(serde_json::json!({
            "metadata": { "name": name, "creationTimestamp": created, "annotations": annotations },
            "status": status,
        }))
        .unwrap()
    }

    #[test]
    fn a_finished_run_without_a_result_is_a_failed_run() {
        let good = result(Outcome::Exited, Some(0), Some(4.0), 120);
        let jobs = [
            job("notes-1", "2026-11-21T07:00:00Z", "succeeded", Some(&good)),
            job("notes-2", "2026-11-21T08:00:00Z", "failed", None),
        ];
        let check = last_of(&jobs, &placed()).expect("the last finished run is checked");
        assert_eq!(check.job, "notes-2");
        assert_eq!(causes(&check.findings), [Cause::Failed]);
        assert!(
            check.findings[0].evidence.contains("without a result"),
            "{:?}",
            check.findings
        );
        assert_eq!(check.last_good.as_deref(), Some("2026-11-21T07:00:00Z"));
        // One that succeeded without a result failed too: nothing says how
        // its run went.
        let jobs = [job("notes-3", "2026-11-21T09:00:00Z", "succeeded", None)];
        let check = last_of(&jobs, &placed()).expect("checked");
        assert_eq!(causes(&check.findings), [Cause::Failed]);
        // A run still going is not judged.
        let jobs = [job("notes-4", "2026-11-21T10:00:00Z", "running", None)];
        assert!(last_of(&jobs, &placed()).is_none());
    }

    #[test]
    fn a_run_is_of_the_version_whose_task_template_its_job_mounts() {
        let good = result(Outcome::Exited, Some(0), Some(4.0), 120);
        let mut ran = job("notes-1", "2026-11-21T07:00:00Z", "succeeded", Some(&good));
        // As the workload's CronJob gives it.
        ran.spec = Some(
            serde_json::from_value(serde_json::json!({ "template": { "spec": {
                "containers": [{ "name": "run-driver" }],
                "volumes": [{ "name": "task", "configMap": { "name": "notes-fc069ef709" } }],
            } } }))
            .unwrap(),
        );
        let check = last_of(std::slice::from_ref(&ran), &placed()).expect("checked");
        assert_eq!(check.task.as_deref(), Some("notes-fc069ef709"));
        // A Job with no task template says no version.
        let bare = job("notes-2", "2026-11-21T08:00:00Z", "succeeded", Some(&good));
        assert_eq!(last_of(&[bare], &placed()).expect("checked").task, None);
    }

    #[test]
    fn a_killed_run_is_judged_against_the_limit_it_ran_with() {
        let mut killed = result(Outcome::Ended, None, Some(4.0), 200);
        killed.detail = Some("killed for exceeding its memory limit".into());
        killed.memory_limit = Some("128Mi".into());
        // The workload has 256Mi now; the run had 128Mi.
        let findings = judge(&killed, &placed());
        assert!(
            findings[1].evidence.contains("killed at its 128 MiB limit"),
            "{findings:?}"
        );
        assert_eq!(used_mebibytes(&killed, &placed()), 200);
        assert!(ran_with_less(&killed, &placed()));
        killed.memory_limit = Some("256Mi".into());
        assert!(!ran_with_less(&killed, &placed()));
        // A result that does not keep its limit ran with the placed one.
        killed.memory_limit = None;
        assert!(!ran_with_less(&killed, &placed()));
        assert_eq!(used_mebibytes(&killed, &placed()), 256);
    }

    #[test]
    fn a_run_that_reaches_its_memory_limit_is_found() {
        let full = judge(&result(Outcome::Exited, Some(0), Some(4.0), 256), &placed());
        assert_eq!(causes(&full), [Cause::Memory]);
        assert_eq!(full[0].evidence, "its peak was 256 MiB of its 256 MiB");
        assert!(judge(&result(Outcome::Exited, Some(0), Some(4.0), 255), &placed()).is_empty());
    }

    #[test]
    fn a_host_the_gateway_refused_is_found() {
        let mut refused = result(Outcome::Exited, Some(0), Some(4.0), 120);
        refused.refused_hosts = vec!["example.com".into()];
        let findings = judge(&refused, &placed());
        assert_eq!(causes(&findings), [Cause::Refused]);
        assert_eq!(
            findings[0].evidence,
            "the egress gateway refused it example.com"
        );
    }

    #[test]
    fn refusals_are_the_gateway_s_denials_of_that_actor() {
        let log = [
            r#"{"time":"t","level":"INFO","msg":"Checking health"}"#,
            r#"{"time":"t","level":"WARN","msg":"egress denied: no rule allows the destination","actor":{"type":"*ateapi.Actor","atespace":"growth","name":"notes-20261120t070003-7f3a"},"leg":"egress_http","method":"GET","host":"example.com","dialedPort":80,"sni":"","rule":-1}"#,
            r#"{"time":"t","level":"WARN","msg":"egress denied: no https rule covers the connection's SNI","actor":{"type":"*ateapi.Actor","atespace":"growth","name":"notes-20261120t070003-7f3a"},"host":"","sni":"evil.example","dialedPort":443}"#,
            r#"{"time":"t","level":"WARN","msg":"egress denied: no rule allows the destination","actor":{"type":"*ateapi.Actor","atespace":"growth","name":"notes-20261120t070003-7f3a"},"host":"example.com:8080","dialedPort":8080}"#,
            r#"{"time":"t","level":"WARN","msg":"egress denied: no rule allows the destination","actor":{"type":"*ateapi.Actor","atespace":"growth","name":"notes--20261120t070003-7f3a"},"host":"two.example"}"#,
            r#"{"time":"t","level":"WARN","msg":"egress denied: no rule allows the destination","actor":{"type":"*ateapi.Actor","atespace":"growth","name":"notes--20261120t070003-0002"},"host":"another-run.example"}"#,
            r#"{"time":"t","level":"WARN","msg":"egress denied: no rule allows the destination","actor":{"type":"*ateapi.Actor","atespace":"growth","name":"other-20261120t070003-0001"},"host":"elsewhere.example"}"#,
            r#"{"time":"t","level":"WARN","msg":"egress denied: no rule allows the destination","actor":{"type":"*ateapi.Actor","atespace":"claims","name":"notes-20261120t070003-7f3a"},"host":"claims.example"}"#,
            "not JSON",
        ]
        .join("\n");
        // The run's actor is named after its task, with two hyphens, or with
        // one when the run started before the run driver wrote two.
        let actors = crate::run::task_names("notes", "20261120t070003-7f3a");
        assert_eq!(
            refusals(&log, "growth", &actors),
            ["evil.example", "example.com", "two.example"]
        );
        assert_eq!(
            refusals(&log, "growth", &actors[..1]),
            ["two.example"],
            "the current name alone"
        );
    }
}
