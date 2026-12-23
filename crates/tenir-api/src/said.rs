// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What Tenir says of an action a person took: first what is so now, then
//! what is left to do. A command, the console and Slack say it in the same
//! words.
//!
//! An action changes nothing until its pull request is merged. On GitHub the
//! person merges it; on the local host it merges by itself. So the words
//! before the merge and the words after it are two sets, and neither passes
//! for the other. They are read from the record as it was before the
//! action: a cluster held already is not "not held yet".

use tenir_record::Snapshot;
use tenir_record::values::WorkloadRef;

use crate::actions::{PinTo, charter, serves_placed};

/// The words of one action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said {
    /// What is so before the merge: "Tenir is not held on lab yet."
    now: String,
    /// What merging does, such as "To hold it". None when the pull request
    /// changes nothing, since the record says so already.
    to: Option<String>,
    /// What stays so until the merge, such as "Tenir is not held on lab".
    stays: String,
    /// What Tenir may do or does until the merge.
    meanwhile: String,
    /// What is so once it is merged: "Tenir is held on lab."
    done: String,
    /// What follows from the merge, and when.
    then: Option<String>,
    /// Whether the action leaves a placed agent serving, merged or not.
    keeps_serving: bool,
}

/// The cluster the record's charter is for, when it is held.
fn held(record: &Snapshot) -> Option<String> {
    charter(record)
        .ok()
        .filter(|c| c.is_held())
        .map(|c| c.cluster.to_string())
}

fn cluster(record: &Snapshot) -> String {
    charter(record).map_or_else(|_| "this cluster".to_owned(), |c| c.cluster.to_string())
}

impl Said {
    fn new(stays: String, to: String, meanwhile: String, done: String) -> Self {
        Self {
            now: format!("{stays} yet."),
            to: Some(to),
            stays,
            meanwhile,
            done,
            then: None,
            keeps_serving: false,
        }
    }

    /// The record says already what the action asks for.
    fn already(state: String) -> Self {
        Self {
            now: format!("{state}."),
            to: None,
            stays: state.clone(),
            meanwhile: String::new(),
            done: format!("{state}."),
            then: None,
            keeps_serving: false,
        }
    }

    pub fn hold(record: &Snapshot) -> Self {
        if let Some(cluster) = held(record) {
            return Self::already(format!("Tenir is held on {cluster} already"));
        }
        let cluster = cluster(record);
        Self {
            then: Some(
                "It changes nothing from its next pass on. Scheduled runs go on.".to_owned(),
            ),
            ..Self::new(
                format!("Tenir is not held on {cluster}"),
                "To hold it".to_owned(),
                format!("Until then Tenir can still change {cluster}."),
                format!("Tenir is held on {cluster}."),
            )
        }
    }

    pub fn release(record: &Snapshot) -> Self {
        let cluster = cluster(record);
        if held(record).is_none() {
            return Self::already(format!("Tenir is not held on {cluster}"));
        }
        Self {
            now: format!("Tenir is still held on {cluster}."),
            then: Some(
                "It goes on from its next pass. Its open pull requests are built again, and need their approvals again."
                    .to_owned(),
            ),
            ..Self::new(
                format!("Tenir stays held on {cluster}"),
                "To release it".to_owned(),
                "Until then it changes nothing there.".to_owned(),
                format!("Tenir is released on {cluster}."),
            )
        }
    }

    pub fn pin(record: &Snapshot, pin: &PinTo) -> Self {
        let component = &pin.component;
        let at = match &pin.until {
            Some(until) => format!("at {} until {until}", pin.version),
            None => format!("at {}", pin.version),
        };
        let (meanwhile, then) = match held(record) {
            Some(cluster) => (
                format!("Tenir is held on {cluster}, so it moves nothing there now."),
                format!("Tenir is held on {cluster}, and goes by the pin once ops release it."),
            ),
            None => (
                format!("Until then Tenir can still change {component}."),
                "Tenir goes by the pin from its next pass on.".to_owned(),
            ),
        };
        Self {
            then: Some(then),
            ..Self::new(
                format!("{component} is not pinned"),
                format!("To pin it {at}"),
                meanwhile,
                format!("{component} is pinned {at}."),
            )
        }
    }

    pub fn decide(record: &Snapshot, id: &str, option: &str) -> Self {
        let (meanwhile, then) = match held(record) {
            Some(cluster) => {
                let waits =
                    format!("Tenir is held on {cluster}, and acts on it only once ops release it.");
                (waits.clone(), waits)
            }
            None => (
                "Until then Tenir does not act on it.".to_owned(),
                "Tenir goes by it from its next pass on.".to_owned(),
            ),
        };
        Self {
            then: Some(then),
            ..Self::new(
                format!("{id} is not answered"),
                format!("To answer it with {option}"),
                meanwhile,
                format!("{id} is answered: {option}."),
            )
        }
    }

    pub fn retire(record: &Snapshot, workload: &WorkloadRef) -> Self {
        const NOT_YET: &str = "Tenir cannot yet take a placed agent off the platform";
        if serves_placed(record, workload) {
            return Self {
                now: format!("{workload} serves its callers, and {NOT_YET}."),
                to: Some("To delete its files".to_owned()),
                stays: format!("{workload} stays placed and keeps serving"),
                meanwhile: "Merged or not, it stays placed and keeps serving: its removal waits for retiring to be built.".to_owned(),
                done: format!(
                    "{workload} stays placed and keeps serving its callers: {NOT_YET}."
                ),
                then: Some(
                    "Its files are gone, and its status says its removal waits for retiring to be built."
                        .to_owned(),
                ),
                keeps_serving: true,
            };
        }
        let placed = record.platforms.values().any(|p| {
            p.workloads.iter().any(|w| w.workload == *workload)
                || p.agents.iter().any(|a| a.workload == *workload)
        });
        let then = placed.then(|| match held(record) {
            Some(cluster) => format!(
                "Tenir is held on {cluster}, so it stays on the platform until ops release Tenir."
            ),
            None => "It stays on the platform until Tenir takes it off.".to_owned(),
        });
        let meanwhile = match (&then, held(record)) {
            (Some(waits), Some(_)) => waits.clone(),
            _ => "Until then it stays as it is.".to_owned(),
        };
        Self {
            then,
            ..Self::new(
                format!("{workload} is not retired"),
                "To retire it".to_owned(),
                meanwhile,
                format!("{workload} is retired."),
            )
        }
    }

    /// A new version of a workload: its image.
    pub fn new_version(workload: &WorkloadRef) -> Self {
        Self {
            now: format!("{workload} has not changed yet."),
            then: Some("Tenir proves the new version before it takes over.".to_owned()),
            ..Self::new(
                format!("{workload} does not change"),
                "To change it".to_owned(),
                "Until then it stays as it is.".to_owned(),
                format!("{workload} has a new version in the record."),
            )
        }
    }

    /// What a person who merges it themselves reads, once pull request
    /// `number` is open at `url`: the state, and the link that changes it.
    pub fn asked(&self, number: u64, url: Option<&str>) -> Vec<String> {
        let at = url
            .filter(|u| !u.is_empty())
            .map(|u| format!(": {u}"))
            .unwrap_or_default();
        let Some(to) = &self.to else {
            return vec![format!(
                "{} #{number} changes nothing, so you can close it{at}",
                self.now
            )];
        };
        let link = format!("{to}, merge #{number}{at}");
        let rest = format!(
            "{} Merge #{number} yourself once the gate has passed.",
            self.meanwhile
        );
        if self.keeps_serving {
            vec![self.now.clone(), link, rest]
        } else {
            vec![format!("{} {link}", self.now), rest]
        }
    }

    /// What is so once pull request `number` is merged, and what follows.
    /// `whose` is the person it is named for, where others read it too.
    pub fn merged(&self, number: u64, whose: Option<&str>) -> Vec<String> {
        let pull = whose.map_or_else(|| format!("#{number}"), |who| format!("{who}'s #{number}"));
        if self.to.is_none() {
            return vec![format!("{} {pull} changed nothing.", self.done)];
        }
        let mut lines = vec![format!("{} {pull} is merged.", self.done)];
        lines.extend(self.then.clone());
        lines
    }

    /// What holds until pull request `number` is merged, in words that stay
    /// true on a page or in a thread that is read later.
    pub fn until(&self, number: u64) -> String {
        if self.to.is_none() {
            return format!("{}, so #{number} changes nothing.", self.stays);
        }
        if self.keeps_serving {
            return format!(
                "{}, even once #{number} is merged: Tenir cannot yet take a placed agent off the platform.",
                self.stays
            );
        }
        format!("{} until #{number} is merged.", self.stays)
    }
}

/// Who merges a pull request opened in a person's name.
pub const MERGE_IT_YOURSELF: &str = "Merge it on GitHub yourself once the gate has passed: Tenir merges only its own pull requests.";

/// What comes after a declaration: Tenir's draft, and the team's acceptance.
pub const ACCEPT_IT: &str =
    "Tenir drafts the rest of its file there. It is not placed before its team accepts that draft.";

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(name: &str) -> Snapshot {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees")
            .join(name);
        Snapshot::from_dir(&root).unwrap().0
    }

    fn lab(held: bool) -> Snapshot {
        let mut record = tree("materialised");
        if held {
            for charter in record.charters.values_mut() {
                charter.state = tenir_record::charter::CharterState::Held;
            }
        }
        record
    }

    const URL: &str = "https://github.com/acme/record/pull/12";

    fn both(said: &Said) -> (String, String) {
        (
            said.asked(12, Some(URL)).join("\n"),
            said.merged(12, None).join("\n"),
        )
    }

    /// The whole of what each action says, on GitHub before the merge and
    /// on the local host after it, held and not.
    #[test]
    fn each_action_says_first_what_is_so_and_then_what_is_left() {
        let pin = PinTo {
            component: "ax".into(),
            version: "28c414720e32".into(),
            until: Some("2027-01-31".into()),
            reason: None,
        };
        let notes = WorkloadRef::parse("growth/release-notes").unwrap();
        let (free, held) = (lab(false), lab(true));
        let cases = [
            (
                Said::hold(&free),
                "Tenir is not held on lab yet. To hold it, merge #12: https://github.com/acme/record/pull/12\nUntil then Tenir can still change lab. Merge #12 yourself once the gate has passed.",
                "Tenir is held on lab. #12 is merged.\nIt changes nothing from its next pass on. Scheduled runs go on.",
            ),
            (
                Said::hold(&held),
                "Tenir is held on lab already. #12 changes nothing, so you can close it: https://github.com/acme/record/pull/12",
                "Tenir is held on lab already. #12 changed nothing.",
            ),
            (
                Said::release(&held),
                "Tenir is still held on lab. To release it, merge #12: https://github.com/acme/record/pull/12\nUntil then it changes nothing there. Merge #12 yourself once the gate has passed.",
                "Tenir is released on lab. #12 is merged.\nIt goes on from its next pass. Its open pull requests are built again, and need their approvals again.",
            ),
            (
                Said::release(&free),
                "Tenir is not held on lab. #12 changes nothing, so you can close it: https://github.com/acme/record/pull/12",
                "Tenir is not held on lab. #12 changed nothing.",
            ),
            (
                Said::pin(&free, &pin),
                "ax is not pinned yet. To pin it at 28c414720e32 until 2027-01-31, merge #12: https://github.com/acme/record/pull/12\nUntil then Tenir can still change ax. Merge #12 yourself once the gate has passed.",
                "ax is pinned at 28c414720e32 until 2027-01-31. #12 is merged.\nTenir goes by the pin from its next pass on.",
            ),
            (
                Said::pin(&held, &pin),
                "ax is not pinned yet. To pin it at 28c414720e32 until 2027-01-31, merge #12: https://github.com/acme/record/pull/12\nTenir is held on lab, so it moves nothing there now. Merge #12 yourself once the gate has passed.",
                "ax is pinned at 28c414720e32 until 2027-01-31. #12 is merged.\nTenir is held on lab, and goes by the pin once ops release it.",
            ),
            (
                Said::decide(&free, "20261120-growth-memory", "keep-limit"),
                "20261120-growth-memory is not answered yet. To answer it with keep-limit, merge #12: https://github.com/acme/record/pull/12\nUntil then Tenir does not act on it. Merge #12 yourself once the gate has passed.",
                "20261120-growth-memory is answered: keep-limit. #12 is merged.\nTenir goes by it from its next pass on.",
            ),
            (
                Said::decide(&held, "20261120-growth-memory", "keep-limit"),
                "20261120-growth-memory is not answered yet. To answer it with keep-limit, merge #12: https://github.com/acme/record/pull/12\nTenir is held on lab, and acts on it only once ops release it. Merge #12 yourself once the gate has passed.",
                "20261120-growth-memory is answered: keep-limit. #12 is merged.\nTenir is held on lab, and acts on it only once ops release it.",
            ),
            (
                Said::retire(&free, &notes),
                "growth/release-notes is not retired yet. To retire it, merge #12: https://github.com/acme/record/pull/12\nUntil then it stays as it is. Merge #12 yourself once the gate has passed.",
                "growth/release-notes is retired. #12 is merged.\nIt stays on the platform until Tenir takes it off.",
            ),
            (
                Said::retire(&held, &notes),
                "growth/release-notes is not retired yet. To retire it, merge #12: https://github.com/acme/record/pull/12\nTenir is held on lab, so it stays on the platform until ops release Tenir. Merge #12 yourself once the gate has passed.",
                "growth/release-notes is retired. #12 is merged.\nTenir is held on lab, so it stays on the platform until ops release Tenir.",
            ),
        ];
        for (said, asked, merged) in cases {
            let read = both(&said);
            assert_eq!(read.0, asked);
            assert_eq!(read.1, merged);
        }
    }

    #[test]
    fn a_workload_with_nothing_placed_is_retired_with_nothing_left_to_take_off() {
        let mut record = lab(false);
        record.platforms.clear();
        let notes = WorkloadRef::parse("growth/release-notes").unwrap();
        assert_eq!(
            Said::retire(&record, &notes).merged(9, None),
            ["growth/release-notes is retired. #9 is merged."]
        );
    }

    #[test]
    fn an_agent_that_serves_is_never_called_retired() {
        let helper = WorkloadRef::parse("growth/release-helper").unwrap();
        let said = Said::retire(&tree("agents-placed"), &helper);
        let (asked, merged) = both(&said);
        assert_eq!(
            asked,
            "growth/release-helper serves its callers, and Tenir cannot yet take a placed agent off the platform.\nTo delete its files, merge #12: https://github.com/acme/record/pull/12\nMerged or not, it stays placed and keeps serving: its removal waits for retiring to be built. Merge #12 yourself once the gate has passed."
        );
        assert_eq!(
            merged,
            "growth/release-helper stays placed and keeps serving its callers: Tenir cannot yet take a placed agent off the platform. #12 is merged.\nIts files are gone, and its status says its removal waits for retiring to be built."
        );
        for read in [asked, merged, said.until(12)] {
            assert!(!read.contains("is retired"), "{read}");
            assert!(read.contains("keeps serving"), "{read}");
        }
    }

    /// A page or a thread is read later too: its words name the pull
    /// request that ends them, and never say "yet".
    #[test]
    fn what_holds_until_the_merge_stays_true_when_it_is_read_later() {
        let notes = WorkloadRef::parse("growth/release-notes").unwrap();
        let (free, held) = (lab(false), lab(true));
        for (said, until) in [
            (
                Said::hold(&free),
                "Tenir is not held on lab until #12 is merged.",
            ),
            (
                Said::hold(&held),
                "Tenir is held on lab already, so #12 changes nothing.",
            ),
            (
                Said::release(&held),
                "Tenir stays held on lab until #12 is merged.",
            ),
            (
                Said::decide(&free, "d-1", "raise"),
                "d-1 is not answered until #12 is merged.",
            ),
            (
                Said::retire(&free, &notes),
                "growth/release-notes is not retired until #12 is merged.",
            ),
            (
                Said::new_version(&notes),
                "growth/release-notes does not change until #12 is merged.",
            ),
        ] {
            assert_eq!(said.until(12), until);
        }
    }
}
