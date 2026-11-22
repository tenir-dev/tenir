// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A scenario: an example that must keep passing. It lives at
//! `workloads/<team>/<name>/scenarios/<scenario>/scenario.yaml`, and the
//! files it starts with under `files/` next to it.
//!
//! ```yaml
//! kind: Scenario
//! version: v1alpha1
//! goal: Write release notes for the changes in CHANGES.md
//! settings: { LANGUAGE: en }      # environment of the run
//! runs: 5                         # defaults to the workload's pass rule
//! check: { output: "^## Release" }   # or { exitCode: 0 } or { command: [...] }
//! ```

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Version;
use crate::parse::{Errors, FieldError, Validate};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Scenario {
    pub kind: ScenarioKind,
    pub version: Version,
    /// What the agent is asked to achieve.
    pub goal: String,
    /// Environment variables for the run.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, String>,
    /// How many times the scenario runs. Without it, the workload's pass
    /// rule gives the number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs: Option<u32>,
    pub check: Check,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ScenarioKind {
    Scenario,
}

/// How a run of the scenario is judged. Exactly one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub enum Check {
    /// The agent's exit code.
    ExitCode(u8),
    /// A regular expression that the agent's output must match.
    Output(String),
    /// A command that runs inside the sandbox when the run ends and must
    /// exit with 0.
    Command(Vec<String>),
}

impl Validate for Scenario {
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Errors::default();
        if self.goal.trim().is_empty() {
            errors.push("goal", "must not be empty");
        }
        for name in self.settings.keys() {
            let ok = name
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_uppercase() || b == b'_')
                && name
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
            if !ok {
                errors.push(
                    format!("settings.{name}"),
                    "an environment variable name is upper-case letters, digits and _",
                );
            }
        }
        if let Some(runs) = self.runs
            && !(1..=100).contains(&runs)
        {
            errors.push("runs", "must be between 1 and 100");
        }
        match &self.check {
            Check::Output(pattern) => {
                if let Err(e) = regex::Regex::new(pattern) {
                    errors.push("check.output", format!("not a valid pattern: {e}"));
                }
            }
            Check::Command(argv) => {
                if argv.first().is_none_or(|program| program.trim().is_empty()) {
                    errors.push("check.command", "must name a program to run");
                }
            }
            Check::ExitCode(_) => {}
        }
        errors.into_vec()
    }
}
