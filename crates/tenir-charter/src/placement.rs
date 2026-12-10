// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the platform places is what was accepted. Tenir may place and
//! replace workloads alone, so a change that does must carry each one as
//! its accepted file says: the same image, schedule, finish time,
//! allocation and reach. Entries the change leaves alone are not checked:
//! an owner's later edit waits there until Tenir places it again. When a
//! change only puts a new version beside the running one, the new version
//! is what it must carry as accepted.

use tenir_record::platform::Placed;
use tenir_record::workload::Completeness;
use tenir_record::{RecordError, Snapshot};

pub fn placements(base: &Snapshot, head: &Snapshot) -> Vec<RecordError> {
    let mut errors = Vec::new();
    for (cluster, platform) in &head.platforms {
        let before = base.platforms.get(cluster);
        for (i, entry) in platform.workloads.iter().enumerate() {
            if before.is_some_and(|b| b.workloads.contains(entry)) {
                continue;
            }
            let running = |p: &Placed| Placed {
                next: None,
                ..p.clone()
            };
            let beside =
                before.is_some_and(|b| b.workloads.iter().any(|p| running(p) == running(entry)));
            let placed = match (beside, entry.next.as_deref()) {
                (true, Some(next)) => next,
                (true, None) => continue,
                (false, _) => entry,
            };
            let mut wrong = |message: String| {
                errors.push(RecordError {
                    path: format!("platform/{cluster}/platform.yaml"),
                    field: format!("workloads[{i}]"),
                    message,
                });
            };
            let w = &placed.workload;
            let Some(dir) = head.workload(w.team.as_str(), w.name.as_str()) else {
                wrong(format!("places {w}, which the record does not hold"));
                continue;
            };
            let accepted = &dir.workload;
            if accepted.completeness(dir.scenarios.len()) == Completeness::Declared {
                wrong(format!(
                    "places {w}, which is not accepted: it lacks {}",
                    accepted.missing(dir.scenarios.len()).join(", ")
                ));
                continue;
            }
            let mut differs = Vec::new();
            if placed.original != accepted.image {
                differs.push("image");
            }
            if placed.schedule != accepted.run.schedule {
                differs.push("schedule");
            }
            if Some(&placed.finish_within) != accepted.run.finish_within.as_ref() {
                differs.push("finishWithin");
            }
            if Some(&placed.allocation) != accepted.allocation.as_ref() {
                differs.push("allocation");
            }
            if placed.reach != accepted.reach {
                differs.push("reach");
            }
            if !differs.is_empty() {
                wrong(format!(
                    "places {w} with another {} than its accepted file",
                    differs.join(", ")
                ));
            }
        }
        for (i, entry) in platform.agents.iter().enumerate() {
            if before.is_some_and(|b| b.agents.contains(entry)) {
                continue;
            }
            let mut wrong = |message: String| {
                errors.push(RecordError {
                    path: format!("platform/{cluster}/platform.yaml"),
                    field: format!("agents[{i}]"),
                    message,
                });
            };
            let w = &entry.workload;
            let Some(dir) = head.workload(w.team.as_str(), w.name.as_str()) else {
                wrong(format!("places {w}, which the record does not hold"));
                continue;
            };
            let accepted = &dir.workload;
            if !accepted.is_agent() {
                wrong(format!("places {w} as an agent, and its file is not one"));
                continue;
            }
            if accepted.completeness(dir.scenarios.len()) == Completeness::Declared {
                wrong(format!(
                    "places {w}, which is not accepted: it lacks {}",
                    accepted.missing(dir.scenarios.len()).join(", ")
                ));
                continue;
            }
            // An agent's image is not wrapped: it is placed as it was accepted.
            if entry.image != accepted.image {
                wrong(format!(
                    "places {w} with another image than its accepted file"
                ));
            }
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use tenir_record::Snapshot;

    use super::placements;
    use crate::change::{Change, changes};

    const NOTES: &str = "ghcr.io/acme/agents/notes@sha256:7a1c3e5f90b2d4f6a8c0e1b3d5f7092a4c6e8f0b1d3f5a7c9e0b2d4f6a8c1e3f";
    const HELPER: &str = "ghcr.io/acme/agents/release-helper@sha256:4be1a3c5d7e9f0b2c4d6e8f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e3f5a7b9";

    /// The record of `fixtures/records/trees/agents-placed`, with the platform
    /// file's `agents` replaced by `agents`.
    fn record(agents: &str) -> Snapshot {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/agents-placed");
        let (record, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        let mut files = record.files.clone();
        let platform = files.get_mut("platform/lab/platform.yaml").unwrap();
        let text = String::from_utf8(platform.clone()).unwrap();
        let head = text.split("agents:").next().unwrap();
        *platform = format!("{head}{agents}").into_bytes();
        let (record, errors) = Snapshot::from_files(files);
        assert!(errors.is_empty(), "{errors:#?}");
        record
    }

    fn entry(workload: &str, image: &str) -> String {
        format!("  - workload: {workload}\n    image: {image}\n")
    }

    #[test]
    fn an_agent_is_placed_as_it_was_accepted_and_the_gate_sees_the_placement() {
        let none = record("");
        let helper = record(&format!(
            "agents:\n{}",
            entry("growth/release-helper", HELPER)
        ));
        assert!(placements(&none, &helper).is_empty());
        let seen = changes(&none, &helper);
        assert!(
            seen.iter().any(|c| matches!(c,
                Change::WorkloadPlaced { workload, new_team: true, .. }
                    if workload.to_string() == "growth/release-helper")),
            "{seen:#?}"
        );
        // A second agent of the team: its team is not new.
        let both = record(&format!(
            "agents:\n{}{}",
            entry("growth/notes", NOTES),
            entry("growth/release-helper", HELPER)
        ));
        let seen = changes(&helper, &both);
        assert!(
            seen.iter().any(|c| matches!(c,
                Change::WorkloadPlaced { workload, new_team: false, .. }
                    if workload.to_string() == "growth/notes")),
            "{seen:#?}"
        );
        // And taken off again.
        let seen = changes(&both, &helper);
        assert!(
            seen.iter()
                .any(|c| matches!(c, Change::WorkloadUnplaced { .. }))
        );
    }

    #[test]
    fn a_placement_of_another_image_or_of_a_file_that_is_no_agent_is_refused() {
        let none = record("");
        let other = record(&format!(
            "agents:\n{}",
            entry("growth/notes", &NOTES.replace("7a1c", "7a1d"))
        ));
        let errors = placements(&none, &other);
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert!(errors[0].message.contains("another image"), "{errors:#?}");
        let missing = record(&format!("agents:\n{}", entry("growth/gone", NOTES)));
        assert!(
            placements(&none, &missing)[0]
                .message
                .contains("does not hold")
        );
        // An entry the change leaves alone is not judged again.
        assert!(placements(&other, &other).is_empty());
    }
}
