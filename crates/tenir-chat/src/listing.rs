// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the keeper hands the Slack process and the console in one call: the
//! matters to show, where Tenir lives in Slack, as the charter says, and
//! whether people act in their own name where the caller is.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Matter;

/// The answer of the keeper's `GET /matters`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    pub cluster: String,
    /// The channels the charter names, by Slack's ids, for the Slack
    /// process. Empty when the charter has no slack entry, and for the
    /// console.
    pub channels: Vec<String>,
    /// Whether a person may act in their own name where the caller is:
    /// from Slack for the Slack process, in the console for the console.
    #[serde(default)]
    pub act_for_people: bool,
    /// The open matters, and those that ended in the last day.
    pub matters: Vec<Matter>,
}

/// A workload as the keeper's `GET /workloads` lists it, as far as a plain
/// status needs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkloadLine {
    /// As `<team>/<name>`.
    pub workload: String,
    /// `proposed`, `draft`, `kept`, `unmet` or `retired`.
    pub state: String,
    /// Why, in its owner's terms.
    pub because: String,
}
