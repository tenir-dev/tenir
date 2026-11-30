// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Runs on demand: a Job started from the workload's CronJob in its team's
//! runs namespace, made as `kubectl create job --from=cronjob/<name>` makes
//! it, so both give the same result; and the recent runs with their results.
//! A workload's runs must not overlap, so a run is refused while another is
//! under way. Until Tenir signs people in, whoever may port-forward to the
//! keeper may use them.

use std::future::Future;
use std::pin::Pin;

use k8s_openapi::api::batch::v1::{CronJob, Job};
use kube::api::ListParams;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tenir_cluster::jobs::{JobState, result_of};
use tenir_cluster::{Reader, Writer};
use tenir_packs::render::runs_namespace;
use tenir_record::values::WorkloadRef;

use crate::run::RunResult;

/// The label that the workload's objects, its runs among them, carry.
pub const WORKLOAD_LABEL: &str = "tenir.dev/workload";

/// A workload's latest proof, as its changelog entry in the record holds
/// it: the runs of its scenarios, which are not the workload's own runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Proof {
    /// The changelog entry, such as `prove-growth-echo-44852950159c`.
    pub entry: String,
    pub opened_at: String,
    /// When its last scenario ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// Whether every scenario passed, so the workload is kept.
    pub passed: bool,
    pub scenarios: Vec<ProofScenario>,
}

/// One scenario of a proof, and its runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProofScenario {
    pub scenario: String,
    pub passed: bool,
    /// As the entry says it, such as `says-its-goal: 2 of 2 runs passed, 2
    /// needed`.
    pub summary: String,
    pub runs: Vec<ProofRun>,
    /// Why its runs did not all run, when they did not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
}

/// One run of a scenario.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProofRun {
    pub run: String,
    /// When its result was judged.
    pub at: String,
    pub passed: bool,
    pub evidence: String,
}

/// The latest proof of `workload` on `cluster` that the record holds: the
/// newest changelog entry that proves it, whatever version it proved.
pub fn latest_proof(
    record: &tenir_record::Snapshot,
    cluster: &str,
    workload: &WorkloadRef,
) -> Option<Proof> {
    use tenir_record::changelog::{CheckResult, Outcome, StepResult};
    let stem = format!("prove-{}-{}-", workload.team, workload.name);
    let (id, entry) = record
        .changelog
        .iter()
        .filter(|((c, id), entry)| {
            c.as_str() == cluster
                && id.as_str().starts_with(&stem)
                && entry.workloads.contains(workload)
        })
        .max_by_key(|(_, entry)| entry.opened_at)?;
    let scenarios = entry
        .steps
        .iter()
        .map(|step| ProofScenario {
            scenario: step.id.to_string(),
            passed: step.result == Some(StepResult::Passed),
            summary: step.summary.clone(),
            runs: step
                .checks
                .iter()
                .filter_map(|check| {
                    Some(ProofRun {
                        run: check.name.strip_prefix("run ")?.to_owned(),
                        at: check.at.to_string(),
                        passed: check.result == CheckResult::Passed,
                        evidence: check.evidence.clone(),
                    })
                })
                .collect(),
            failed: step
                .checks
                .iter()
                .find(|check| !check.name.starts_with("run "))
                .map(|check| check.evidence.clone()),
        })
        .collect();
    Some(Proof {
        entry: id.1.as_str().to_owned(),
        opened_at: entry.opened_at.to_string(),
        finished_at: entry
            .steps
            .iter()
            .filter_map(|step| step.finished_at)
            .max()
            .map(|at| at.to_string()),
        passed: entry.outcome == Some(Outcome::Done),
        scenarios,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSummary {
    pub job: String,
    /// When the Job was made, as RFC 3339.
    pub started: Option<String>,
    /// `waiting` while the runs namespace's quota leaves its pod no room,
    /// `running`, `succeeded` or `failed`.
    pub state: String,
    /// What the run driver wrote onto the Job, once it has.
    pub result: Option<RunResult>,
}

#[derive(Debug, thiserror::Error)]
pub enum RunsError {
    #[error("{0} is not placed on this cluster")]
    NoWorkload(String),
    #[error("{workload} has a run under way, {job}; its runs do not overlap")]
    Busy { workload: String, job: String },
    #[error("the cluster: {0}")]
    Cluster(String),
}

fn label(workload: &WorkloadRef) -> String {
    format!("{WORKLOAD_LABEL}={}.{}", workload.team, workload.name)
}

/// The Job that `kubectl create job --from=cronjob` makes from `cronjob`.
pub fn job_from(cronjob: &CronJob) -> Result<Job, String> {
    let name = cronjob.metadata.name.clone().unwrap_or_default();
    let template = cronjob.spec.job_template.clone();
    let uid = cronjob.metadata.uid.clone().unwrap_or_default();
    let labels = template.metadata.as_ref().and_then(|m| m.labels.clone());
    serde_json::from_value(json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "generateName": format!("{name}-"),
            "namespace": cronjob.metadata.namespace,
            "labels": labels,
            "annotations": { "cronjob.kubernetes.io/instantiate": "manual" },
            "ownerReferences": [{
                "apiVersion": "batch/v1", "kind": "CronJob", "name": name, "uid": uid,
                "controller": true, "blockOwnerDeletion": true,
            }],
        },
        "spec": template.spec,
    }))
    .map_err(|e| e.to_string())
}

/// The annotation on a run's Job that says who asked for it, and where, when
/// someone asked for it in Slack or in the console.
pub const ASKED_BY: &str = "tenir.dev/asked-by";

/// Starts a run of `workload`, and gives its Job's name. `asked` says who
/// asked for it and where, such as "alice, in the console", when someone
/// did.
pub async fn start(
    reader: &Reader,
    writer: &Writer,
    workload: &WorkloadRef,
    asked: Option<&str>,
) -> Result<String, RunsError> {
    let namespace = runs_namespace(&workload.team);
    let cronjob: CronJob = reader
        .get_in(&namespace, workload.name.as_str())
        .await
        .map_err(|e| RunsError::Cluster(e.to_string()))?
        .ok_or_else(|| RunsError::NoWorkload(workload.to_string()))?;
    let jobs = reader
        .list_in::<Job>(&namespace, &ListParams::default().labels(&label(workload)))
        .await
        .map_err(|e| RunsError::Cluster(e.to_string()))?;
    if let Some(running) = jobs
        .items
        .iter()
        .find(|j| result_of(j).state == JobState::Running)
    {
        return Err(RunsError::Busy {
            workload: workload.to_string(),
            job: running.metadata.name.clone().unwrap_or_default(),
        });
    }
    let mut job = job_from(&cronjob).map_err(RunsError::Cluster)?;
    if let Some(asked) = asked {
        job.metadata
            .annotations
            .get_or_insert_with(Default::default)
            .insert(ASKED_BY.into(), asked.to_owned());
    }
    writer
        .start_job(&namespace, &job)
        .await
        .map_err(|e| RunsError::Cluster(e.to_string()))
}

/// The workload's runs, the latest first.
pub async fn list(reader: &Reader, workload: &WorkloadRef) -> Result<Vec<RunSummary>, RunsError> {
    let namespace = runs_namespace(&workload.team);
    let mut jobs = reader
        .list_in::<Job>(&namespace, &ListParams::default().labels(&label(workload)))
        .await
        .map_err(|e| RunsError::Cluster(e.to_string()))?
        .items;
    jobs.sort_by(|a, b| {
        b.metadata
            .creation_timestamp
            .cmp(&a.metadata.creation_timestamp)
    });
    Ok(jobs
        .iter()
        .map(|job| {
            let found = result_of(job);
            RunSummary {
                job: job.metadata.name.clone().unwrap_or_default(),
                started: job
                    .metadata
                    .creation_timestamp
                    .as_ref()
                    .map(|t| t.0.to_string()),
                state: match found.state {
                    // A run that has no pod yet waits for room under the
                    // quota; it has not failed.
                    JobState::Running
                        if job.status.as_ref().and_then(|s| s.active).unwrap_or(0) == 0 =>
                    {
                        "waiting"
                    }
                    JobState::Running => "running",
                    JobState::Succeeded => "succeeded",
                    JobState::Failed { .. } => "failed",
                }
                .into(),
                result: found.result.and_then(|v| serde_json::from_value(v).ok()),
            }
        })
        .collect())
}

/// The end of one run's log, as the keeper reads it from the cluster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunLog {
    pub run: String,
    /// `waiting`, `running`, `succeeded` or `failed`.
    pub state: String,
    /// The end of the log, once the run has ended: what its driver kept of
    /// the agent's own lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
}

/// What the keeper's endpoints use to start and list runs.
pub trait Runs: Send + Sync {
    fn start<'a>(
        &'a self,
        workload: &'a WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<String, RunsError>> + Send + 'a>>;
    fn list<'a>(
        &'a self,
        workload: &'a WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<RunSummary>, RunsError>> + Send + 'a>>;

    /// Starts a run that someone asked for, and notes on its Job who asked
    /// and where, such as "alice, in the console".
    fn start_asked<'a>(
        &'a self,
        workload: &'a WorkloadRef,
        asked: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, RunsError>> + Send + 'a>> {
        let _ = asked;
        self.start(workload)
    }

    /// The end of one run's log, read from the cluster now; `None` when the
    /// run is gone from it.
    fn log<'a>(
        &'a self,
        workload: &'a WorkloadRef,
        run: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<RunLog>, RunsError>> + Send + 'a>> {
        Box::pin(async move {
            Ok(self
                .list(workload)
                .await?
                .into_iter()
                .find(|r| r.job == run)
                .map(|r| RunLog {
                    run: r.job,
                    state: r.state,
                    log: r.result.map(|result| result.log_tail),
                }))
        })
    }
}

/// Runs on the cluster the keeper runs in.
#[derive(Clone)]
pub struct ClusterRuns {
    pub reader: Reader,
    pub writer: Writer,
}

impl Runs for ClusterRuns {
    fn start<'a>(
        &'a self,
        workload: &'a WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<String, RunsError>> + Send + 'a>> {
        Box::pin(start(&self.reader, &self.writer, workload, None))
    }

    fn start_asked<'a>(
        &'a self,
        workload: &'a WorkloadRef,
        asked: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, RunsError>> + Send + 'a>> {
        Box::pin(start(&self.reader, &self.writer, workload, Some(asked)))
    }

    fn list<'a>(
        &'a self,
        workload: &'a WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<RunSummary>, RunsError>> + Send + 'a>> {
        Box::pin(list(&self.reader, workload))
    }
}
