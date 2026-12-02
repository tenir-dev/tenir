// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The gate's answer: a verdict for each change, and the whole as text for
//! people and as JSON for machines.

use std::fmt::Write as _;

use serde::Serialize;
use tenir_record::{ChangeClass, UndoKind};

/// What the gate decided about one change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "lowercase")]
pub enum Outcome {
    /// The change may merge.
    Allowed { why: String },
    /// The change may merge once these crews have approved it.
    Needs { from: Vec<Requirement> },
    /// The change may not merge, whoever approves it.
    Refused { why: String },
}

/// An approval the change still waits for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Requirement {
    /// `ops`, or `team <name>`.
    pub crew: String,
    /// Who in that crew may approve, as the base charter names them.
    pub members: Vec<String>,
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Verdict {
    pub change: String,
    pub class: Option<ChangeClass>,
    pub undo: Option<UndoKind>,
    #[serde(flatten)]
    pub outcome: Outcome,
}

impl Verdict {
    pub fn allowed(&self) -> bool {
        matches!(self.outcome, Outcome::Allowed { .. })
    }
}

/// An error in one of the two revisions' records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RevisionError {
    /// `base` or `head`.
    pub revision: &'static str,
    pub path: String,
    pub field: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    /// True only when there is no error and every change is allowed.
    pub passed: bool,
    pub actor: String,
    /// Everyone who pushed to the change, when someone other than the actor
    /// did; empty otherwise.
    #[serde(rename = "pushedBy", skip_serializing_if = "Vec::is_empty")]
    pub pushed_by: Vec<String>,
    /// The Git host could not say who pushed, as for a pull request from a
    /// fork: being the author met no need.
    #[serde(rename = "pushersUnknown", skip_serializing_if = "std::ops::Not::not")]
    pub pushers_unknown: bool,
    pub approvals: Vec<String>,
    /// What the report leaves to another check, in one line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub errors: Vec<RevisionError>,
    pub verdicts: Vec<Verdict>,
}

impl Report {
    pub fn to_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).expect("a report is valid JSON");
        text.push('\n');
        text
    }

    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let refused = self.verdicts.iter().filter(|v| !v.allowed()).count();
        let _ = writeln!(
            out,
            "tenir verify: {}",
            if self.passed {
                "passed".to_owned()
            } else if !self.errors.is_empty() {
                "failed: the record has errors".to_owned()
            } else {
                format!(
                    "failed: {refused} of {} changes are not allowed yet",
                    self.verdicts.len()
                )
            }
        );
        let approvals = if self.approvals.is_empty() {
            "none".to_owned()
        } else {
            self.approvals.join(", ")
        };
        let pushed = if self.pushers_unknown {
            "; pushed by: not known".to_owned()
        } else if self.pushed_by.is_empty() {
            String::new()
        } else {
            format!("; pushed by: {}", self.pushed_by.join(", "))
        };
        let _ = writeln!(
            out,
            "author: {}{pushed}; approvals: {approvals}",
            self.actor
        );
        if let Some(note) = &self.note {
            let _ = writeln!(out, "{note}");
        }
        if !self.errors.is_empty() {
            let _ = writeln!(out, "\nerrors:");
            for e in &self.errors {
                let field = if e.field.is_empty() {
                    String::new()
                } else {
                    format!("{}: ", e.field)
                };
                let _ = writeln!(out, "  {} {}: {field}{}", e.revision, e.path, e.message);
            }
        }
        if self.verdicts.is_empty() {
            let _ = writeln!(out, "\nno change to the record");
            return out;
        }
        let _ = writeln!(out, "\nchanges:");
        for v in &self.verdicts {
            let class = match (v.class, v.undo) {
                (Some(class), Some(undo)) => format!(" [{class}, undo {undo}]"),
                (Some(class), None) => format!(" [{class}]"),
                _ => String::new(),
            };
            match &v.outcome {
                Outcome::Allowed { why } => {
                    let _ = writeln!(out, "  allowed  {}{class}: {why}", v.change);
                }
                Outcome::Refused { why } => {
                    let _ = writeln!(out, "  refused  {}{class}: {why}", v.change);
                }
                Outcome::Needs { from } => {
                    let _ = writeln!(out, "  waiting  {}{class}:", v.change);
                    for r in from {
                        let who = if r.members.is_empty() {
                            "nobody can approve it".to_owned()
                        } else {
                            r.members.join(", ")
                        };
                        let _ = writeln!(
                            out,
                            "             approval from {} ({who}): {}",
                            r.crew, r.why
                        );
                    }
                }
            }
        }
        out
    }
}
