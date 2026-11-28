// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the keeper hands the Slack process and the console in one call: the
//! matters to show, where Tenir lives in Slack, as the charter says, and
//! whether people act in their own name where the caller is.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Asked, Matter};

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

impl Listing {
    /// The matter with the open decision about a workload, as a request
    /// names the workload: as `<team>/<name>` or its label `<team>.<name>`,
    /// or by its name alone, in any case, quoted or not. A name alone that
    /// two teams' workloads share names neither.
    pub fn open_decision(&self, workload: &str) -> Option<&Matter> {
        let wanted = named(workload)?;
        let mut open = self
            .matters
            .iter()
            .filter(|m| m.asked.as_ref().is_some_and(Asked::is_open))
            .filter(|m| {
                m.workload.as_deref().is_some_and(|w| {
                    if wanted.contains('/') {
                        w == wanted
                    } else {
                        w.split_once('/').is_some_and(|(_, name)| name == wanted)
                    }
                })
            });
        let first = open.next()?;
        if open.any(|m| m.workload != first.workload) {
            return None;
        }
        Some(first)
    }
}

/// A team, a workload or a workload's name as the model may write it, the
/// way the record writes it: without quotes or spaces around it, in lower
/// case, and `<team>/<name>` for a workload's label `<team>.<name>`. None
/// when it is not a name.
pub(crate) fn named(said: &str) -> Option<String> {
    let said = said
        .trim()
        .trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '*' | '<' | '>'))
        .trim()
        .to_ascii_lowercase();
    let said = match said.split_once('.') {
        Some((team, name)) if !said.contains('/') => format!("{team}/{name}"),
        _ => said,
    };
    let part = |p: &str| {
        !p.is_empty()
            && p.len() <= 63
            && !p.starts_with('-')
            && !p.ends_with('-')
            && p.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    };
    let fits = match said.split_once('/') {
        Some((team, name)) => part(team) && part(name),
        None => part(&said),
    };
    fits.then_some(said)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Choice, MatterKind};

    fn deciding(workload: &str) -> Matter {
        Matter {
            key: format!("unmet/{workload}"),
            kind: MatterKind::Unmet,
            cluster: "lab".into(),
            workload: Some(workload.into()),
            since: "2026-11-24T11:38:00Z".into(),
            what: "Its run failed.".into(),
            likely_cause: None,
            doing: None,
            meanwhile: None,
            asked: Some(Asked {
                id: format!("reach-{}", workload.replace('/', "-")),
                owner: "ops".into(),
                question: "It calls a host its reach does not list.".into(),
                options: vec![Choice {
                    id: "refuse".into(),
                    summary: "Keep the reach as it is.".into(),
                    cost: "Its runs keep failing.".into(),
                }],
                given: None,
                withdrawn: None,
            }),
            waiting: None,
            link: None,
            ended: None,
        }
    }

    #[test]
    fn a_workload_s_open_decision_is_found_however_the_request_names_it() {
        let listing = Listing {
            matters: vec![deciding("growth/nosy"), deciding("ops/probe")],
            ..Listing::default()
        };
        for said in [
            "growth/nosy",
            "nosy",
            "Growth/Nosy",
            " `growth/nosy` ",
            "\"nosy\"",
            "growth.nosy",
        ] {
            let found = listing.open_decision(said).map(|m| m.key.as_str());
            assert_eq!(found, Some("unmet/growth/nosy"), "{said}");
        }
        for said in [
            "growth/probe",
            "notes",
            "add example.com to nosy's reach",
            "",
        ] {
            assert_eq!(listing.open_decision(said), None, "{said}");
        }
    }

    #[test]
    fn a_name_that_two_teams_share_finds_no_decision() {
        let mut answered = deciding("growth/notes");
        answered.asked.as_mut().unwrap().withdrawn = Some("It no longer calls it.".into());
        let listing = Listing {
            matters: vec![deciding("ops/nosy"), deciding("growth/nosy"), answered],
            ..Listing::default()
        };
        assert_eq!(listing.open_decision("nosy"), None);
        assert!(listing.open_decision("ops/nosy").is_some());
        // Only an open decision counts.
        assert_eq!(listing.open_decision("notes"), None);
    }
}
