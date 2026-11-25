// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A matter: something Tenir speaks about first. The keeper lists the
//! matters of its cluster, and a channel shows one message for each.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What a matter is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum MatterKind {
    /// A workload no longer keeps its promise.
    Unmet,
    /// A choice that waits for someone, about nothing that is unmet.
    Decision,
    /// A change that waits for someone's approval.
    Change,
    /// A draft whose time runs out.
    Draft,
    /// A security notice: a run's log holds instructions addressed to
    /// Tenir, which it reads as data and does not follow.
    Security,
}

/// One matter, as the keeper sees it now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Matter {
    /// What stays the same for as long as the matter lasts, such as
    /// `unmet/growth/release-notes/2026-11-20T07:12:04Z`.
    pub key: String,
    pub kind: MatterKind,
    pub cluster: String,
    /// The workload it is about, as `<team>/<name>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workload: Option<String>,
    /// When it began, as an RFC 3339 time.
    pub since: String,
    /// What failed, or what is asked: a sentence or a few.
    pub what: String,
    /// The engine's reading of why. It is a reading, and a message says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub likely_cause: Option<String>,
    /// What Tenir is doing about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doing: Option<String>,
    /// What applies until the matter ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meanwhile: Option<String>,
    /// The choice that waits for someone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<Asked>,
    /// The change that waits for someone's approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Waiting>,
    /// Where to read more: a pull request, or the workload's files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// How it ended. An open matter has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<Ended>,
}

impl Matter {
    pub fn is_open(&self) -> bool {
        self.ended.is_none()
    }
}

/// A choice that waits for one owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Asked {
    /// The decision's name in the record.
    pub id: String,
    /// Who answers: `ops`, or a team's name.
    pub owner: String,
    pub question: String,
    pub options: Vec<Choice>,
    /// The answer, once it is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub given: Option<Given>,
    /// Why Tenir no longer asks, once it withdrew the choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn: Option<String>,
}

impl Asked {
    /// Neither answered nor withdrawn.
    pub fn is_open(&self) -> bool {
        self.given.is_none() && self.withdrawn.is_none()
    }
}

/// One option of a choice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Choice {
    pub id: String,
    pub summary: String,
    /// What choosing it costs, in the owner's terms.
    pub cost: String,
}

/// The answer to a choice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Given {
    /// The option's id.
    pub option: String,
    /// Who answered, by their login at the Git host.
    pub by: String,
    /// When, as an RFC 3339 time.
    pub at: String,
}

/// A change that waits for someone's approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Waiting {
    /// The pull request's number.
    pub change: u64,
    pub title: String,
    /// Whose approval it waits for, as the gate says.
    pub waits_for: String,
    /// The change's kind in words, such as "a new team", without the
    /// charter's keys. Empty from a keeper that does not say it.
    #[serde(default)]
    pub kind: String,
}

/// How a matter ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Ended {
    /// When, as an RFC 3339 time.
    pub at: String,
    pub outcome: Outcome,
    /// In a sentence, such as "Its run release-notes-29420580 kept its
    /// promise."
    pub how: String,
}

/// The ways a matter ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// The workload keeps its promise again.
    KeptAgain,
    /// The choice was answered.
    Answered,
    /// The change was approved and merged.
    Merged,
    /// The change was closed without a merge.
    Closed,
    /// The workload was retired.
    Retired,
    /// The draft got its scenarios and is a draft no longer.
    Promoted,
    /// What was asked is no longer needed.
    Withdrawn,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_matter_reads_as_the_keeper_writes_it() {
        let written = json!({
            "key": "unmet/growth/release-notes/2026-11-20T07:12:04Z",
            "kind": "unmet",
            "cluster": "lab",
            "workload": "growth/release-notes",
            "since": "2026-11-20T07:12:04Z",
            "what": "Its 07:00 run called hosts.example.com, which growth's reach does not list.",
            "likelyCause": "The version accepted yesterday calls a host the one before did not.",
            "meanwhile": "The last accepted version keeps running.",
            "asked": {
                "id": "20261120t071204-release-notes-host",
                "owner": "ops",
                "question": "Add the host to growth's reach, or keep the reach as it is?",
                "options": [
                    { "id": "allow-host", "summary": "Add it.", "cost": "Every growth workload could then reach that host." },
                    { "id": "refuse", "summary": "Keep it.", "cost": "The run keeps failing at the refused call." },
                ],
            },
            "link": "https://github.com/example/record/pull/31",
        });
        let matter: Matter = serde_json::from_value(written.clone()).unwrap();
        assert!(matter.is_open());
        assert_eq!(matter.kind, MatterKind::Unmet);
        assert_eq!(matter.asked.as_ref().unwrap().options.len(), 2);
        assert_eq!(serde_json::to_value(&matter).unwrap(), written);
    }

    #[test]
    fn an_ended_matter_says_when_and_how() {
        let matter: Matter = serde_json::from_value(json!({
            "key": "draft/growth/triage/2026-11-18T09:00:00Z",
            "kind": "draft",
            "cluster": "lab",
            "workload": "growth/triage",
            "since": "2026-11-18T09:00:00Z",
            "what": "Its draft period ends on 2026-11-25.",
            "ended": {
                "at": "2026-11-21T10:00:00Z",
                "outcome": "promoted",
                "how": "Its owner added scenarios.",
            },
        }))
        .unwrap();
        assert!(!matter.is_open());
        assert_eq!(matter.ended.unwrap().outcome, Outcome::Promoted);
    }
}
