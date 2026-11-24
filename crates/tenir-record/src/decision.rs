// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A decision: a question that belongs to exactly one crew, opened by Tenir
//! at `decisions/<id>.yaml` and answered by that crew.
//!
//! ```yaml
//! kind: Decision
//! version: v1alpha1
//! cluster: lab
//! owner: { team: growth }          # or: ops
//! cause: allocation/growth/release-notes/memory
//! about: growth/release-notes
//! question: release-notes needs 3Gi per run and growth has 1Gi left.
//! options:
//!   - { id: raise-allocation, summary: Give growth 2Gi more, cost: 2Gi of the cluster }
//!   - { id: lower-limit, summary: Keep 1Gi per run, cost: runs may run out of memory }
//! fallback: The last accepted version keeps running.
//! openedAt: 2026-11-20T07:00:03Z
//! answer: { option: raise-allocation, by: avery, at: 2026-11-20T09:12:00Z }
//! ```
//!
//! Once opened, only the answer may be written, once, by its crew. Or Tenir
//! withdraws an open decision whose cause has gone, once, saying why:
//!
//! ```yaml
//! withdrawn: { at: 2026-11-20T09:40:00Z, why: "The run nosy-dkrkx was not refused a host." }
//! ```

use std::collections::BTreeSet;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Version;
use crate::name::Name;
use crate::parse::{Errors, FieldError, Validate};
use crate::values::{Login, Timestamp, WorkloadRef};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Decision {
    pub kind: DecisionKind,
    pub version: Version,
    pub cluster: Name,
    /// The one crew that answers.
    pub owner: Crew,
    /// What the decision is about, as a stable key, so that the same
    /// question is opened once.
    pub cause: String,
    /// The workload it concerns, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<WorkloadRef>,
    pub question: String,
    pub options: Vec<DecisionOption>,
    /// What applies while the decision is open.
    pub fallback: String,
    pub opened_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Answer>,
    /// Written by Tenir instead of an answer, once the cause has gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn: Option<Withdrawn>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum DecisionKind {
    Decision,
}

/// A crew: ops, or one team of the AI crew.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Crew {
    Ops,
    Team(Name),
}

impl fmt::Display for Crew {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Crew::Ops => f.write_str("ops"),
            Crew::Team(team) => write!(f, "team {team}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecisionOption {
    pub id: Name,
    pub summary: String,
    /// What choosing it costs, in the owner's terms.
    pub cost: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    /// The id of the chosen option.
    pub option: Name,
    pub by: Login,
    pub at: Timestamp,
}

/// Why Tenir no longer asks: the decision's cause has gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Withdrawn {
    pub at: Timestamp,
    /// What made the cause go, in a sentence.
    pub why: String,
}

impl Decision {
    /// Neither answered nor withdrawn.
    pub fn is_open(&self) -> bool {
        self.answer.is_none() && self.withdrawn.is_none()
    }

    /// Every way in which `after` changes something that may not change
    /// once the decision is opened. Only the answer may be written, once,
    /// or else the withdrawal, once.
    pub fn check_edit(&self, after: &Decision) -> Vec<FieldError> {
        let mut errors = Errors::default();
        let fixed = |field: &str, same: bool, errors: &mut Errors| {
            if !same {
                errors.push(field, "cannot change once the decision is opened");
            }
        };
        fixed("cluster", self.cluster == after.cluster, &mut errors);
        fixed("owner", self.owner == after.owner, &mut errors);
        fixed("cause", self.cause == after.cause, &mut errors);
        fixed("about", self.about == after.about, &mut errors);
        fixed("question", self.question == after.question, &mut errors);
        fixed("options", self.options == after.options, &mut errors);
        fixed("fallback", self.fallback == after.fallback, &mut errors);
        fixed("openedAt", self.opened_at == after.opened_at, &mut errors);
        match (&self.answer, &after.answer) {
            (None, _) => {}
            (Some(_), None) => errors.push("answer", "an answer cannot be withdrawn"),
            (Some(before), Some(now)) if before != now => {
                errors.push(
                    "answer",
                    "an answer cannot change; open a new decision instead",
                );
            }
            _ => {}
        }
        match (&self.withdrawn, &after.withdrawn) {
            (None, Some(_)) if self.answer.is_some() || after.answer.is_some() => {
                errors.push("withdrawn", "an answered decision cannot be withdrawn");
            }
            (None, _) => {}
            (Some(_), None) => errors.push("withdrawn", "a withdrawal cannot be taken back"),
            (Some(before), Some(now)) if before != now => {
                errors.push("withdrawn", "a withdrawal cannot change");
            }
            _ => {}
        }
        if self.withdrawn.is_some() && self.answer.is_none() && after.answer.is_some() {
            errors.push("answer", "a withdrawn decision cannot be answered");
        }
        errors.into_vec()
    }

    /// Whether `after` writes the withdrawal into this decision, and
    /// nothing else.
    pub fn withdraws(&self, after: &Decision) -> bool {
        self.withdrawn.is_none() && after.withdrawn.is_some() && self.check_edit(after).is_empty()
    }
}

impl Validate for Decision {
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Errors::default();
        for (field, text) in [
            ("cause", &self.cause),
            ("question", &self.question),
            ("fallback", &self.fallback),
        ] {
            if text.trim().is_empty() {
                errors.push(field, "must not be empty");
            }
        }
        if self.options.len() < 2 {
            errors.push("options", "a decision offers at least two options");
        }
        let mut ids = BTreeSet::new();
        for (i, option) in self.options.iter().enumerate() {
            if !ids.insert(&option.id) {
                errors.push(
                    format!("options[{i}].id"),
                    format!("{} appears more than once", option.id),
                );
            }
            if option.summary.trim().is_empty() {
                errors.push(format!("options[{i}].summary"), "must not be empty");
            }
            if option.cost.trim().is_empty() {
                errors.push(
                    format!("options[{i}].cost"),
                    "must say what the option costs",
                );
            }
        }
        if let Some(answer) = &self.answer {
            if !ids.contains(&answer.option) {
                errors.push(
                    "answer.option",
                    format!("{} is not one of the options", answer.option),
                );
            }
            if answer.at < self.opened_at {
                errors.push(
                    "answer.at",
                    "the answer cannot come before the decision was opened",
                );
            }
        }
        if let Some(withdrawn) = &self.withdrawn {
            if self.answer.is_some() {
                errors.push("withdrawn", "a decision is answered or withdrawn, not both");
            }
            if withdrawn.why.trim().is_empty() {
                errors.push("withdrawn.why", "must say why the cause has gone");
            }
            if withdrawn.at < self.opened_at {
                errors.push(
                    "withdrawn.at",
                    "the withdrawal cannot come before the decision was opened",
                );
            }
        }
        errors.into_vec()
    }
}
