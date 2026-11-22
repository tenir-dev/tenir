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
    }
    errors
}
