// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the read endpoints give of a service, beside its state: the numbers
//! that the command, the console and Slack show. The names are the endpoint's.

use serde::{Deserialize, Serialize};

use super::copies::Waits;

/// A service on the platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceView {
    /// How many copies answer, and how many there should be now, of the
    /// version that serves, or of the first one while none does.
    pub ready: u32,
    pub wanted: u32,
    /// The bounds of its copies.
    pub at_least: u32,
    pub at_most: u32,
    pub versions: Vec<VersionView>,
    /// Where each scenario stands by the last rounds against the version that
    /// serves.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rounds: Vec<RoundsView>,
    /// When the last round of the schedule that told something ended, as RFC
    /// 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_round: Option<String>,
    /// What it waits for, and who can end that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waits: Option<Waits>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionView {
    pub id: String,
    /// `proving`, `raised`, `serving`, `held` or `leaving`.
    pub phase: String,
    pub ready: u32,
    pub wanted: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoundsView {
    pub scenario: String,
    pub passed: u32,
    pub of: u32,
    /// How many of its last rounds have to pass.
    pub needed: u32,
}
