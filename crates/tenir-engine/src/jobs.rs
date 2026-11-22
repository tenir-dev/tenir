// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The four jobs: what each takes, which code has collected and filtered,
//! and the document each returns, which code validates before anything uses
//! it. Nothing an engine returns is applied directly.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The longest text an engine may put in one field.
pub const MAX_TEXT: usize = 2000;
/// The most open questions a draft may ask.
pub const MAX_QUESTIONS: usize = 8;

/// What a trial measured, as the draft's evidence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Trial {
    pub exit_code: Option<i32>,
    pub ready_after_seconds: Option<f64>,
    pub ran_for_seconds: Option<f64>,
    pub cpu_seconds: Option<f64>,
    pub peak_memory_bytes: u64,
    #[serde(default)]
    pub refused_hosts: Vec<String>,
}

/// Draft: the image's configuration, the trial's measurements, its labels
/// and any README.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DraftInput {
    pub workload: String,
    pub image: String,
    pub command: Vec<String>,
    #[serde(default)]
    pub env_names: Vec<String>,
    #[serde(default)]
    pub labels: Vec<(String, String)>,
    pub trial: Option<Trial>,
    pub readme: Option<String>,
}

/// A proposed promise, in the owner's terms, and the questions left open.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Draft {
    pub promise: String,
    pub questions: Vec<String>,
}

/// Explain: the failed checks, the task's and the platform's state, and the
/// recent changes, with where code found the failure started.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ExplainInput {
    pub workload: String,
    pub failed_checks: Vec<String>,
    #[serde(default)]
    pub task_state: Vec<String>,
    #[serde(default)]
    pub platform_state: Vec<String>,
    #[serde(default)]
    pub recent_changes: Vec<String>,
    /// Where code found the failure started.
    pub diagnosis: Option<String>,
}

/// The likely cause, in the owner's terms.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Explanation {
    pub cause: String,
    pub explanation: String,
}

/// One option as code computed it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ComputedOption {
    pub id: String,
    pub summary: String,
    pub cost: String,
}

/// Word a decision: the conflict and the options code has computed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DecisionInput {
    pub owner: String,
    pub conflict: String,
    pub options: Vec<ComputedOption>,
    pub fallback: String,
}

/// One option as the engine words it: the same id, in other words.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WordedOption {
    pub id: String,
    pub summary: String,
    pub cost: String,
}

/// The decision's text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DecisionText {
    pub question: String,
    pub options: Vec<WordedOption>,
}

/// Propose a local patch: a pack step that does not fit the cluster, with
/// the files it rendered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PatchInput {
    pub cluster: String,
    pub component: String,
    pub step: String,
    pub failure: String,
    /// The step's rendered files, by their path in the record.
    pub files: Vec<(String, String)>,
}

/// One JSON Patch operation (RFC 6902).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PatchOperation {
    /// `add`, `remove` or `replace`.
    pub op: String,
    /// A JSON pointer into the object.
    pub path: String,
    /// The new value as JSON text, for `add` and `replace`.
    pub value: Option<String>,
}

/// A local patch for ops to review, as `platform/<cluster>/patches/` holds
/// them: JSON Patch operations on one of the step's objects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PatchProposal {
    /// The object, as `<component>/<kind>/<name>`.
    pub target: String,
    pub reason: String,
    pub patch: Vec<PatchOperation>,
}

/// A job: its kind and its evidence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "job", rename_all = "camelCase")]
pub enum Job {
    Draft(DraftInput),
    Explain(ExplainInput),
    WordDecision(DecisionInput),
    ProposePatch(PatchInput),
}

/// What a job returned, once validated.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "job", rename_all = "camelCase")]
pub enum Output {
    Draft(Draft),
    Explain(Explanation),
    WordDecision(DecisionText),
    ProposePatch(PatchProposal),
}

impl Job {
    pub fn name(&self) -> &'static str {
        match self {
            Job::Draft(_) => "draft",
            Job::Explain(_) => "explain",
            Job::WordDecision(_) => "word-decision",
            Job::ProposePatch(_) => "propose-patch",
        }
    }

    /// The JSON schema of the job's output, for a provider's strict mode.
    pub fn output_schema(&self) -> schemars::Schema {
        match self {
            Job::Draft(_) => schemars::schema_for!(Draft),
            Job::Explain(_) => schemars::schema_for!(Explanation),
            Job::WordDecision(_) => schemars::schema_for!(DecisionText),
            Job::ProposePatch(_) => schemars::schema_for!(PatchProposal),
        }
    }
}
