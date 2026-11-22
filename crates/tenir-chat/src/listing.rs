// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the keeper hands the Slack process in one call: where Tenir lives in
//! Slack, as the charter says, and the matters to show there.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Matter;

/// The answer of the keeper's `GET /slack/matters`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    pub cluster: String,
    /// The channels the charter names, by Slack's ids. Empty when the
    /// charter has no slack entry: Tenir is then in no channel.
    pub channels: Vec<String>,
    /// Whether a person may act from Slack in their own name.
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
