// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Repair and undo, inside the charter's authority: run a workload again, a
//! bounded number of times; revert Tenir's own last change; raise a memory
//! limit inside the team's allocation when runs end close to it. Each repair
//! is a changelog entry. What the charter keeps for a crew is not repaired
//! here: it becomes a decision.

use serde::{Deserialize, Serialize};
use tenir_record::changelog::{
    ChangelogKind, CheckRecord, CheckResult, Outcome, Rule, Step, StepResult,
};
use tenir_record::charter::{Authority, AuthorityClass, Charter};
use tenir_record::platform::Placed;
use tenir_record::values::{Quantity, Timestamp};
use tenir_record::{ChangeClass, ChangelogEntry, Name, Snapshot, UndoKind, Version};

use crate::checks::run::{Cause, RunCheck};
use crate::diagnose::{Diagnosis, Origin};

/// How many times a failing workload runs again for one cause.
pub const RUNS_AGAIN: u32 = 2;
/// A run that peaks at this share of its memory limit ends close to it.
const CLOSE: f64 = 0.9;
const MIB: u64 = 1 << 20;
const MEMORY_STEP: u64 = 64 * MIB;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "repair")]
pub enum Repair {
    /// Start the workload again: the `attempt`th of [`RUNS_AGAIN`].
    RunAgain { attempt: u32 },
    /// Revert Tenir's own change, by its changelog entry.
    Revert { entry: String },
    /// Raise the workload's memory limit, in MiB.
    RaiseMemory { from: u64, to: u64 },
}

fn authority(charter: &Charter, class: AuthorityClass) -> Authority {
    charter
        .authority
        .get(&class)
        .copied()
        .unwrap_or(Authority::Ask)
}

fn mebibytes(q: &Quantity) -> u64 {
    u64::try_from(q.millis() / 1000).unwrap_or(u64::MAX) / MIB
}

/// The memory the team has left for this workload: its allocation, less what
/// its other placed workloads take at once.
fn team_room(charter: &Charter, placed: &Placed, platform: &[Placed]) -> Option<u64> {
    let team = charter.allocations.get(&placed.workload.team)?;
    let taken: u64 = platform
        .iter()
        .filter(|p| p.workload.team == placed.workload.team && p.workload != placed.workload)
        .map(|p| mebibytes(&p.allocation.memory) * u64::from(p.allocation.at_once))
        .sum();
    Some(mebibytes(&team.memory).saturating_sub(taken))
}

/// What to do about a workload whose last run broke its promise, if
/// anything Tenir may do alone or propose for the gate.
pub fn choose(
    check: &RunCheck,
    diagnosis: &Diagnosis,
    placed: &Placed,
    platform: &[Placed],
    record: &Snapshot,
    charter: &Charter,
    attempts: u32,
) -> Option<Repair> {
    let causes = check.causes();
    if causes.is_empty() {
        return None;
    }
    // A host outside the reach fails every run alike; it is a decision.
    if let Origin::Reach { .. } = &diagnosis.origin {
        return None;
    }
    if let Origin::TenirChange { entry } = &diagnosis.origin {
        let undo = record
            .changelog
            .iter()
            .find(|((_, id), _)| id.as_str() == entry)
            .map(|(_, e)| e.undo);
        if undo == Some(UndoKind::Revert) {
            return Some(Repair::Revert {
                entry: entry.clone(),
            });
        }
    }
    let limit = mebibytes(&placed.allocation.memory);
    let peak = crate::checks::run::used_mebibytes(&check.result, placed);
    let close = limit > 0 && peak as f64 >= limit as f64 * CLOSE;
    // Resizing a workload inside its team's share is the charter's
    // workload-same-version; changing the share is a decision.
    if (causes.contains(&Cause::Memory) || close)
        && authority(charter, AuthorityClass::WorkloadSameVersion) == Authority::Alone
    {
        let wanted =
            ((peak as f64 * 1.5).ceil() as u64 * MIB).div_ceil(MEMORY_STEP) * MEMORY_STEP / MIB;
        let to = wanted.max(limit + MEMORY_STEP / MIB);
        let fits = team_room(charter, placed, platform)
            .is_some_and(|room| to * u64::from(placed.allocation.at_once) <= room);
        if fits {
            return Some(Repair::RaiseMemory { from: limit, to });
        }
    }
    let transient = causes
        .iter()
        .all(|c| matches!(c, Cause::Failed | Cause::Late));
    if transient && attempts < RUNS_AGAIN {
        return Some(Repair::RunAgain {
            attempt: attempts + 1,
        });
    }
    None
}

/// How a repair's entry names the run it answers.
fn broke(job: &str) -> String {
    format!("its run {job} broke its promise")
}

/// Whether a repair of `check`'s run is already in the record on
/// `cluster`: each run is repaired once.
pub fn repaired(record: &Snapshot, cluster: &Name, check: &RunCheck) -> bool {
    let named = format!("{}: ", broke(&check.job));
    record.changelog.iter().any(|((c, _), e)| {
        c == cluster && e.workloads.contains(&check.workload) && e.reason.starts_with(&named)
    })
}

/// How many times `check`'s workload ran again since its last good run, by
/// the repairs the record holds on `cluster`: a restarted keeper counts the
/// same.
pub fn tries(record: &Snapshot, cluster: &Name, check: &RunCheck) -> u32 {
    let again = format!("Run {} again, ", check.workload);
    let since = check
        .last_good
        .as_deref()
        .and_then(|t| t.parse::<jiff::Timestamp>().ok());
    let n = record
        .changelog
        .iter()
        .filter(|((c, _), e)| {
            c == cluster
                && e.workloads.contains(&check.workload)
                && e.summary.starts_with(&again)
                && since.is_none_or(|good| e.opened_at.as_jiff() > good)
        })
        .count();
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The changelog entry that records a repair.
pub fn entry(
    repair: &Repair,
    check: &RunCheck,
    diagnosis: &Diagnosis,
    charter: &Charter,
    at: Timestamp,
) -> ChangelogEntry {
    let workload = &check.workload;
    let (summary, class, undo) = match repair {
        Repair::RunAgain { attempt } => (
            format!("Run {workload} again, {attempt} of {RUNS_AGAIN}"),
            ChangeClass::WorkloadSameVersion,
            UndoKind::None,
        ),
        Repair::Revert { entry } => (
            format!("Revert Tenir's change {entry}"),
            ChangeClass::PlatformUpgrade,
            UndoKind::Revert,
        ),
        Repair::RaiseMemory { from, to } => (
            format!("Raise {workload}'s memory from {from}Mi to {to}Mi"),
            ChangeClass::WorkloadSameVersion,
            UndoKind::Revert,
        ),
    };
    let authority = class
        .authority_class()
        .map_or(Authority::Ask, |c| authority(charter, c));
    let id = Name::new("repair").unwrap_or_else(|e| unreachable!("{e}"));
    let mut checks: Vec<CheckRecord> = diagnosis
        .evidence
        .iter()
        .map(|e| CheckRecord {
            name: "evidence".into(),
            result: CheckResult::Failed,
            at,
            evidence: e.clone(),
        })
        .collect();
    checks.push(CheckRecord {
        name: "origin".into(),
        result: CheckResult::Unknown,
        at,
        evidence: diagnosis.because.clone(),
    });
    ChangelogEntry {
        kind: ChangelogKind::ChangelogEntry,
        version: Version::V1alpha1,
        summary,
        reason: format!(
            "{}: {}",
            broke(&check.job),
            check
                .findings
                .iter()
                .map(|f| f.evidence.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        ),
        class,
        undo,
        rule: Rule {
            field: format!("authority.{}", class.as_str()),
            authority,
        },
        workloads: vec![workload.clone()],
        opened_at: at,
        steps: vec![Step {
            id,
            summary: diagnosis.because.clone(),
            change: None,
            revision: None,
            started_at: at,
            finished_at: Some(at),
            result: Some(StepResult::Passed),
            checks,
        }],
        approvals: Vec::new(),
        outcome: Some(Outcome::Done),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checks::run::judge;
    use crate::run::RunResult;

    fn record() -> Snapshot {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/built");
        let (mut record, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        let entry: ChangelogEntry = tenir_record::parse::from_yaml(
            "kind: ChangelogEntry\nversion: v1alpha1\nsummary: Move ax 68877621f9e2\nreason: a newer AX commit\nclass: platform-upgrade\nundo: revert\nrule: { field: authority.platform-upgrade, authority: ask }\nopenedAt: 2026-11-18T13:00:00Z\nsteps: []\noutcome: done\n",
        )
        .unwrap();
        record.changelog.insert(
            (
                Name::new("lab").unwrap(),
                tenir_record::Id::new("upgrade-ax-68877621f9e2").unwrap(),
            ),
            entry,
        );
        record
    }

    fn placed(memory: &str) -> Placed {
        tenir_record::parse::from_yaml::<tenir_record::platform::Platform>(&format!(
            "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.3.0\ncomponents: []\nworkloads:\n  - workload: growth/notes\n    image: ghcr.io/acme/agents/notes:wrap-1-2@sha256:{d}\n    original: ghcr.io/acme/notes@sha256:{d}\n    command: [/agent]\n    finishWithin: 5m\n    allocation: {{ cpu: 250m, memory: {memory}, atOnce: 1 }}\n    reach: {{ hosts: [api.github.com] }}\n",
            d = "d".repeat(64)
        ))
        .unwrap()
        .workloads
        .remove(0)
    }

    fn check(placed: &Placed, code: Option<i32>, peak_mib: u64, refused: &[&str]) -> RunCheck {
        let result: RunResult = serde_json::from_value(serde_json::json!({
            "workload": "growth/notes", "run": "20261120t070003-7f3a",
            "outcome": if code.is_some() { "exited" } else { "deadline" }, "exitCode": code,
            "exitCodeFrom": "the log", "readyAfterSeconds": 1.0, "ranForSeconds": 2.0,
            "cpuSeconds": 0.1, "peakMemoryBytes": peak_mib * MIB, "usageComplete": true,
            "refusedHosts": refused, "scenario": null, "logTail": "",
        }))
        .unwrap();
        RunCheck {
            workload: placed.workload.clone(),
            job: "notes-29420580".into(),
            findings: judge(&result, placed),
            result,
            started: None,
            task: None,
            last_good: None,
            diagnosis: None,
            before: Vec::new(),
        }
    }

    fn diagnosis(origin: Origin) -> Diagnosis {
        Diagnosis {
            origin,
            because: "nothing else fails".into(),
            evidence: vec!["run notes-29420580: it exited with 3".into()],
        }
    }

    #[test]
    fn each_repair_and_when_there_is_none() {
        let record = record();
        let charter = &record.charters[&Name::new("lab").unwrap()];
        let small = placed("256Mi");
        let workload = diagnosis(Origin::Workload);
        let choose = |check: &RunCheck, d: &Diagnosis, p: &Placed, attempts| {
            choose(
                check,
                d,
                p,
                std::slice::from_ref(p),
                &record,
                charter,
                attempts,
            )
        };

        // Tenir's change, which a revert undoes.
        let revert = diagnosis(Origin::TenirChange {
            entry: "upgrade-ax-68877621f9e2".into(),
        });
        assert_eq!(
            choose(&check(&small, Some(3), 100, &[]), &revert, &small, 0),
            Some(Repair::Revert {
                entry: "upgrade-ax-68877621f9e2".into()
            })
        );
        // A run at its memory limit gets half again, inside growth's 8Gi.
        assert_eq!(
            choose(&check(&small, Some(137), 256, &[]), &workload, &small, 0),
            Some(Repair::RaiseMemory { from: 256, to: 384 })
        );
        // Close to it, at 90%, too.
        assert_eq!(
            choose(&check(&small, Some(1), 231, &[]), &workload, &small, 0),
            Some(Repair::RaiseMemory { from: 256, to: 384 })
        );
        // More than the team has left is not Tenir's to give.
        let big = placed("6Gi");
        assert_eq!(
            choose(&check(&big, Some(0), 6144, &[]), &workload, &big, 0),
            None
        );
        // A failed or late run runs again, at most twice.
        let failed = check(&small, Some(3), 100, &[]);
        assert_eq!(
            choose(&failed, &workload, &small, 0),
            Some(Repair::RunAgain { attempt: 1 })
        );
        assert_eq!(
            choose(&failed, &workload, &small, 1),
            Some(Repair::RunAgain { attempt: 2 })
        );
        assert_eq!(choose(&failed, &workload, &small, RUNS_AGAIN), None);
        assert_eq!(
            choose(&check(&small, None, 100, &[]), &workload, &small, 0),
            Some(Repair::RunAgain { attempt: 1 })
        );
        // A refused host is the reach's: a decision, not a repair.
        assert_eq!(
            choose(
                &check(&small, Some(0), 100, &["example.com"]),
                &workload,
                &small,
                0
            ),
            None
        );
        // A run that kept its promise needs nothing.
        assert_eq!(
            choose(&check(&small, Some(0), 100, &[]), &workload, &small, 0),
            None
        );
    }

    #[test]
    fn a_repair_is_a_changelog_entry_with_its_evidence() {
        let record = record();
        let charter = &record.charters[&Name::new("lab").unwrap()];
        let small = placed("256Mi");
        let failed = check(&small, Some(3), 100, &[]);
        let at = Timestamp::parse("2026-11-20T07:05:00Z").unwrap();
        let entry = entry(
            &Repair::RunAgain { attempt: 1 },
            &failed,
            &diagnosis(Origin::Workload),
            charter,
            at,
        );
        assert_eq!(entry.summary, "Run growth/notes again, 1 of 2");
        assert_eq!(
            entry.reason,
            "its run notes-29420580 broke its promise: it exited with 3"
        );
        assert_eq!(entry.class, ChangeClass::WorkloadSameVersion);
        assert_eq!(entry.rule.authority, Authority::Alone);
        assert_eq!(entry.outcome, Some(Outcome::Done));
        let evidence: Vec<&str> = entry.steps[0]
            .checks
            .iter()
            .map(|c| c.evidence.as_str())
            .collect();
        assert_eq!(
            evidence,
            ["run notes-29420580: it exited with 3", "nothing else fails"]
        );
    }
}
