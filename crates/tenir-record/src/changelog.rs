// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A changelog entry: one change Tenir made, at
//! `changelog/<cluster>/<entry>.yaml`.
//!
//! ```yaml
//! kind: ChangelogEntry
//! version: v1alpha1
//! summary: Build the sandbox platform
//! reason: growth/release-notes needs a sandbox platform
//! class: platform-install
//! undo: revert
//! rule: { field: authority.platform-install, authority: ask }
//! workloads: [growth/release-notes]
//! openedAt: 2026-11-20T07:00:03Z
//! steps:
//!   - id: agent-substrate
//!     summary: Install Agent Substrate v1.0.1 with its installer
//!     change: acme/record#12
//!     revision: 3f9c2e1
//!     startedAt: 2026-11-20T07:00:03Z
//!     finishedAt: 2026-11-20T07:06:40Z
//!     result: passed
//!     checks:
//!       - { name: control-plane-ready, result: passed, at: 2026-11-20T07:06:39Z, evidence: 9 of 9 deployments ready }
//! approvals: [{ by: avery, at: 2026-11-20T07:01:10Z, change: acme/record#12 }]
//! outcome: done
//! ```
//!
//! An entry only grows: steps, checks and approvals are added, a field that
//! is not set yet is set once, and nothing already written changes.
//!
//! The first build of an empty cluster has one entry for all its steps, the
//! one its platform's `build.entry` names, such as `build-lab-0-7-0`. Each
//! of its steps is one step of one component's pack, named
//! `<component>-<step>`, such as `agent-substrate-access-policy`, in the
//! build's order.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Version;
use crate::charter::Authority;
use crate::class::{ChangeClass, UndoKind};
use crate::name::Name;
use crate::parse::{Errors, FieldError, Validate};
use crate::values::{Login, Timestamp, WorkloadRef};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ChangelogEntry {
    pub kind: ChangelogKind,
    pub version: Version,
    pub summary: String,
    /// Why Tenir made the change, in the terms of the workloads it serves.
    pub reason: String,
    pub class: ChangeClass,
    pub undo: UndoKind,
    /// The charter rule that allowed the change.
    pub rule: Rule,
    /// The workloads the change touches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workloads: Vec<WorkloadRef>,
    pub opened_at: Timestamp,
    /// The change's steps in the order they started. A step appears again
    /// only as its next try, once its last try failed.
    #[serde(default)]
    pub steps: Vec<Step>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approvals: Vec<Approval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ChangelogKind {
    ChangelogEntry,
}

/// A rule of the charter, by its field, and what it said at the base of the
/// change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// The charter field, such as `authority.platform-install`.
    pub field: String,
    pub authority: Authority,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Step {
    pub id: Name,
    pub summary: String,
    /// The pull request that carried the step, such as `acme/record#12`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    /// The commit the step merged as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub started_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<StepResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<CheckRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum StepResult {
    /// The step merged, applied and its checks passed.
    Passed,
    /// A check failed.
    Failed,
    /// The step was undone after a failed check.
    Undone,
    /// The crew closed the step's pull request without merging it.
    Declined,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckRecord {
    pub name: String,
    pub result: CheckResult,
    pub at: Timestamp,
    /// What the check saw, filtered for secrets and cut to size.
    pub evidence: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CheckResult {
    Passed,
    Failed,
    /// The check could not be run, with the reason in the evidence.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub by: Login,
    pub at: Timestamp,
    /// The pull request the approval was given on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// Every step passed.
    Done,
    /// A step failed and the change was undone.
    Undone,
    /// A crew declined a step.
    Declined,
    /// A step failed and could not be undone. A decision is open.
    Failed,
}

impl ChangelogEntry {
    /// Every way in which `after` rewrites what this entry already says.
    pub fn check_edit(&self, after: &ChangelogEntry) -> Vec<FieldError> {
        let mut errors = Errors::default();
        let mut fixed = |field: &str, same: bool| {
            if !same {
                errors.push(field, "cannot change once the entry is written");
            }
        };
        fixed("summary", self.summary == after.summary);
        fixed("reason", self.reason == after.reason);
        fixed("class", self.class == after.class);
        fixed("undo", self.undo == after.undo);
        fixed("rule", self.rule == after.rule);
        fixed("workloads", self.workloads == after.workloads);
        fixed("openedAt", self.opened_at == after.opened_at);

        if after.steps.len() < self.steps.len() {
            errors.push("steps", "steps cannot be removed");
        }
        for (i, (before, now)) in self.steps.iter().zip(&after.steps).enumerate() {
            check_step_edit(&mut errors, &format!("steps[{i}]"), before, now);
        }
        grows_by_appending(&mut errors, "approvals", &self.approvals, &after.approvals);
        set_once(&mut errors, "outcome", &self.outcome, &after.outcome);
        errors.into_vec()
    }
}

fn check_step_edit(errors: &mut Errors, field: &str, before: &Step, now: &Step) {
    for (name, same) in [
        ("id", before.id == now.id),
        ("summary", before.summary == now.summary),
        ("startedAt", before.started_at == now.started_at),
    ] {
        if !same {
            errors.push(
                format!("{field}.{name}"),
                "cannot change once the step is written",
            );
        }
    }
    set_once(
        errors,
        &format!("{field}.change"),
        &before.change,
        &now.change,
    );
    set_once(
        errors,
        &format!("{field}.revision"),
        &before.revision,
        &now.revision,
    );
    set_once(
        errors,
        &format!("{field}.finishedAt"),
        &before.finished_at,
        &now.finished_at,
    );
    set_once(
        errors,
        &format!("{field}.result"),
        &before.result,
        &now.result,
    );
    grows_by_appending(
        errors,
        &format!("{field}.checks"),
        &before.checks,
        &now.checks,
    );
}

fn set_once<T: PartialEq>(errors: &mut Errors, field: &str, before: &Option<T>, now: &Option<T>) {
    if before.is_some() && before != now {
        errors.push(field, "is already written and cannot change");
    }
}

fn grows_by_appending<T: PartialEq>(errors: &mut Errors, field: &str, before: &[T], now: &[T]) {
    if now.len() < before.len() || before.iter().zip(now).any(|(a, b)| a != b) {
        errors.push(
            field,
            "may only grow: what is written cannot change or be removed",
        );
    }
}

impl Validate for ChangelogEntry {
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Errors::default();
        for (field, text) in [("summary", &self.summary), ("reason", &self.reason)] {
            if text.trim().is_empty() {
                errors.push(field, "must not be empty");
            }
        }
        const RULES: [&str; 6] = [
            "authority.",
            "allocations.",
            "reach.",
            "gpus.",
            "checkpoints.",
            "mustReuse.",
        ];
        if !RULES.iter().any(|r| self.rule.field.starts_with(r)) {
            errors.push(
                "rule.field",
                "must name a charter field under authority, allocations, reach, gpus, checkpoints or mustReuse",
            );
        }
        // A step appears again only as its next try, once its last try
        // failed: ops answered `retry`, and it runs again.
        let mut ids = BTreeSet::new();
        for (i, step) in self.steps.iter().enumerate() {
            let field = format!("steps[{i}]");
            let again = self.steps[..i]
                .iter()
                .rev()
                .find(|s| s.id == step.id)
                .is_some_and(|last| last.result == Some(StepResult::Failed));
            if !ids.insert(&step.id) && !again {
                errors.push(
                    format!("{field}.id"),
                    format!("{} appears more than once", step.id),
                );
            }
            if step.started_at < self.opened_at {
                errors.push(
                    format!("{field}.startedAt"),
                    "a step cannot start before its entry was opened",
                );
            }
            if let Some(finished) = step.finished_at
                && finished < step.started_at
            {
                errors.push(
                    format!("{field}.finishedAt"),
                    "a step cannot finish before it started",
                );
            }
            if step.result.is_some() != step.finished_at.is_some() {
                errors.push(
                    format!("{field}.result"),
                    "a finished step has a result, and only a finished one",
                );
            }
        }
        if self.outcome.is_some() && self.steps.iter().any(|s| s.result.is_none()) {
            errors.push(
                "outcome",
                "an entry has an outcome only when every step has a result",
            );
        }
        errors.into_vec()
    }
}
