// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The evidence for each of the engine's jobs, from what the keeper has: a
//! trial, a failing run, a decision, a pack step that does not fit. Every
//! bundle goes through `tenir_engine::evidence::bundle`, the secret filter
//! and the size limit, before an engine sees it.

use tenir_engine::Job;
use tenir_engine::evidence::{Bundle, LIMIT, bundle};
use tenir_engine::jobs::{
    ComputedOption, DecisionInput, DraftInput, ExplainInput, PatchInput, Trial,
};
use tenir_record::changelog::{CheckRecord, CheckResult};
use tenir_record::decision::Decision;
use tenir_record::values::WorkloadRef;

use crate::checks::run::RunCheck;
use crate::draft::Found;

/// Draft: the image's configuration and labels, the trial's measurements,
/// and the README, when there is one.
pub fn draft(workload: &WorkloadRef, found: &Found, readme: Option<&str>) -> Bundle {
    let inspection = found.inspection.as_ref();
    let job = Job::Draft(DraftInput {
        workload: workload.to_string(),
        image: inspection.map(|i| i.pinned.clone()).unwrap_or_default(),
        command: inspection.map(|i| i.argv()).unwrap_or_default(),
        env_names: inspection.map(|i| i.env_names.clone()).unwrap_or_default(),
        labels: inspection
            .map(|i| i.labels.clone().into_iter().collect())
            .unwrap_or_default(),
        trial: found.result.as_ref().map(|r| Trial {
            exit_code: r.exit_code,
            ready_after_seconds: r.ready_after_seconds,
            ran_for_seconds: r.ran_for_seconds,
            cpu_seconds: Some(r.cpu_seconds),
            peak_memory_bytes: r.peak_memory_bytes,
            refused_hosts: r.refused_hosts.clone(),
        }),
        readme: readme.map(str::to_owned),
    });
    bundle(&job, LIMIT)
}

/// Explain: the run's findings, how it ended and the end of its log, the
/// platform's failing checks, Tenir's recent changes, and where code found
/// the failure started.
pub fn explain(check: &RunCheck, platform: &[CheckRecord], recent: &[String]) -> Bundle {
    let result = &check.result;
    let mut task_state = vec![format!(
        "run {}: {:?}, exit code {}, ran {} s, peak memory {} bytes",
        check.job,
        result.outcome,
        result
            .exit_code
            .map_or_else(|| "none".to_owned(), |c| c.to_string()),
        result.ran_for_seconds.unwrap_or_default(),
        result.peak_memory_bytes
    )];
    if let Some(detail) = &result.detail {
        task_state.push(detail.clone());
    }
    if !result.log_tail.is_empty() {
        task_state.push(result.log_tail.clone());
    }
    let job = Job::Explain(ExplainInput {
        workload: check.workload.to_string(),
        failed_checks: check.findings.iter().map(|f| f.evidence.clone()).collect(),
        task_state,
        platform_state: platform
            .iter()
            .filter(|c| c.result != CheckResult::Passed)
            .map(|c| format!("{}: {}", c.name, c.evidence))
            .collect(),
        recent_changes: recent.to_vec(),
        diagnosis: check.diagnosis.as_ref().map(|d| d.because.clone()),
    });
    bundle(&job, LIMIT)
}

/// Word a decision: the conflict and the options code has computed.
pub fn word_decision(decision: &Decision) -> Bundle {
    let job = Job::WordDecision(DecisionInput {
        owner: decision.owner.to_string(),
        conflict: decision.question.clone(),
        options: decision
            .options
            .iter()
            .map(|o| ComputedOption {
                id: o.id.to_string(),
                summary: o.summary.clone(),
                cost: o.cost.clone(),
            })
            .collect(),
        fallback: decision.fallback.clone(),
    });
    bundle(&job, LIMIT)
}

/// Propose a local patch: a pack step that does not fit the cluster, with
/// its rendered files.
pub fn propose_patch(
    cluster: &str,
    component: &str,
    step: &str,
    failure: &str,
    files: &[(String, String)],
) -> Bundle {
    let job = Job::ProposePatch(PatchInput {
        cluster: cluster.to_owned(),
        component: component.to_owned(),
        step: step.to_owned(),
        failure: failure.to_owned(),
        files: files.to_vec(),
    });
    bundle(&job, LIMIT)
}
