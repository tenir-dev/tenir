// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Drafts: a workload accepted without scenarios runs as a draft for the
//! charter's draft period, from when Tenir placed it. Its owner hears once
//! before the period ends, a day before it or at a quarter of the period
//! when that is shorter, and when it ends Tenir retires the draft, unless its
//! owner has promoted it with scenarios by then.

use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::workload::Completeness;
use tenir_record::{Name, Snapshot};

/// What a draft's period asks for now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Due {
    /// Tell its team when it ends.
    Notice {
        workload: WorkloadRef,
        ends: Timestamp,
    },
    /// Its period is over: retire it.
    Retire {
        workload: WorkloadRef,
        ended: Timestamp,
    },
}

const DAY: i64 = 24 * 60 * 60;

/// The stem of the changelog entry that records a draft's notice, the same
/// for one placement.
pub fn notice_stem(workload: &WorkloadRef, placed_at: &Timestamp) -> String {
    format!(
        "notice-{}-{}-{}",
        workload.team,
        workload.name,
        placed_at.as_jiff().as_second()
    )
}

/// What each placed draft of `cluster` asks for at `now`.
pub fn due(record: &Snapshot, cluster: &Name, now: Timestamp) -> Vec<Due> {
    let Some(period) = record
        .charters
        .get(cluster)
        .and_then(|c| {
            c.allocations
                .get(&Name::new(tenir_record::charter::DRAFT).ok()?)
        })
        .and_then(|a| a.expires_after.as_ref())
        .map(|d| i64::try_from(d.seconds()).unwrap_or(i64::MAX))
    else {
        return Vec::new();
    };
    let Some(platform) = record.platforms.get(cluster) else {
        return Vec::new();
    };
    let window = (period / 4).min(DAY);
    let mut out = Vec::new();
    for placed in &platform.workloads {
        let Some(dir) = record.workloads.get(&placed.workload) else {
            continue;
        };
        if dir.workload.completeness(dir.scenarios.len()) != Completeness::Draft {
            continue;
        }
        let Some(placed_at) = placed.placed_at else {
            continue;
        };
        let start = placed_at.as_jiff().as_second();
        let at = |second: i64| {
            Timestamp::from_jiff(
                jiff::Timestamp::from_second(second).unwrap_or_else(|_| placed_at.as_jiff()),
            )
        };
        let ends = start.saturating_add(period);
        let now = now.as_jiff().as_second();
        if now >= ends {
            out.push(Due::Retire {
                workload: placed.workload.clone(),
                ended: at(ends),
            });
        } else if now >= ends - window {
            let noticed = record.changelog.keys().any(|(c, id)| {
                c == cluster
                    && id
                        .as_str()
                        .starts_with(&notice_stem(&placed.workload, &placed_at))
            });
            if !noticed {
                out.push(Due::Notice {
                    workload: placed.workload.clone(),
                    ends: at(ends),
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(placed_at: &str, scenarios: bool, noticed: bool) -> Snapshot {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/built");
        let (mut record, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        let lab = Name::new("lab").unwrap();
        let workload = WorkloadRef::parse("growth/triage").unwrap();
        let platform = record.platforms.get_mut(&lab).unwrap();
        let dir = record.workloads.get_mut(&workload).unwrap();
        if scenarios {
            dir.scenarios.insert(
                Name::new("weekly").unwrap(),
                tenir_record::parse::from_yaml(
                    "kind: Scenario\nversion: v1alpha1\ngoal: Triage\ncheck: { exitCode: 0 }\n",
                )
                .unwrap(),
            );
            dir.workload.pass = Some(tenir_record::workload::PassRule { passes: 1, runs: 1 });
        }
        let mut placed: tenir_record::platform::Platform = tenir_record::parse::from_yaml(&format!(
            "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.3.0\ncomponents: []\nworkloads:\n  - workload: growth/triage\n    image: ghcr.io/acme/agents/triage:wrap-1-2@sha256:{d}\n    original: ghcr.io/acme/triage@sha256:{d}\n    command: [/agent]\n    finishWithin: 5m\n    allocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\n    reach: {{}}\n    placedAt: {placed_at}\n",
            d = "d".repeat(64)
        ))
        .unwrap();
        platform.workloads = std::mem::take(&mut placed.workloads);
        if noticed {
            let at = Timestamp::parse(placed_at).unwrap();
            let entry: tenir_record::ChangelogEntry = tenir_record::parse::from_yaml(
                "kind: ChangelogEntry\nversion: v1alpha1\nsummary: growth/triage's draft period ends soon\nreason: it has no scenarios\nclass: workload-same-version\nundo: none\nrule: { field: authority.workload-same-version, authority: alone }\nopenedAt: 2026-11-20T07:00:00Z\nsteps: []\noutcome: done\n",
            )
            .unwrap();
            record.changelog.insert(
                (
                    lab.clone(),
                    tenir_record::Id::new(notice_stem(&workload, &at)).unwrap(),
                ),
                entry,
            );
        }
        record
    }

    fn now(text: &str) -> Timestamp {
        Timestamp::parse(text).unwrap()
    }

    #[test]
    fn a_draft_hears_once_and_retires_at_the_end_of_its_period() {
        let lab = Name::new("lab").unwrap();
        let workload = WorkloadRef::parse("growth/triage").unwrap();
        // The built charter's draft period is 72 hours, so its owner hears
        // 18 hours before the end, a quarter of it, which is less than a day.
        let placed = "2026-11-20T07:00:00Z";
        assert!(
            due(
                &record(placed, false, false),
                &lab,
                now("2026-11-22T12:59:59Z")
            )
            .is_empty()
        );
        assert_eq!(
            due(
                &record(placed, false, false),
                &lab,
                now("2026-11-22T13:00:00Z")
            ),
            [Due::Notice {
                workload: workload.clone(),
                ends: now("2026-11-23T07:00:00Z")
            }]
        );
        assert!(
            due(
                &record(placed, false, true),
                &lab,
                now("2026-11-22T14:00:00Z")
            )
            .is_empty(),
            "once"
        );
        assert_eq!(
            due(
                &record(placed, false, true),
                &lab,
                now("2026-11-23T07:00:00Z")
            ),
            [Due::Retire {
                workload,
                ended: now("2026-11-23T07:00:00Z")
            }]
        );
        // Promoted with scenarios, it is no draft.
        assert!(
            due(
                &record(placed, true, false),
                &lab,
                now("2026-12-01T00:00:00Z")
            )
            .is_empty()
        );
    }
}
