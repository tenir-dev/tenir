// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The proof of a version of a service in the changelog: one entry for each
//! time that Tenir ran the version's scenarios and learnt something, with a
//! step for each scenario. The step says how each round ended, so that the
//! pass rule can still count those rounds once the Job is gone
//! ([`super::rounds`]).

use std::collections::BTreeMap;

use tenir_record::changelog::{
    ChangelogEntry, ChangelogKind, CheckRecord, CheckResult, Outcome, Rule, Step, StepResult,
};
use tenir_record::charter::{Authority, Charter};
use tenir_record::service::{ServicePromise, ServiceVersion};
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::workload::PassRule;
use tenir_record::{ChangeClass, Id, Name, Snapshot, UndoKind, Version};

use crate::request_proof::{Runs, letters_in};
use crate::service_proof::{ScenarioSeen, Seen};

use super::short;

/// What the evidence of a step begins with, and what stands for the letters
/// where nobody read them.
const ROUNDS: &str = "rounds ";
const UNSEEN: &str = "unseen";
const BY_THE_RULE: &str = ", by the rule ";

/// The start of the ids of a version's proofs, which the number of the proof
/// ends.
pub fn stem(w: &WorkloadRef, id: &str) -> String {
    format!("prove-{}-{}-{id}-", w.team, w.name)
}

/// The name of the check by which each step says what promise it was run
/// against.
pub fn promise_check(promise: &ServicePromise) -> String {
    format!("{PROMISE}{}", promise.digest())
}

const PROMISE: &str = "promise-";

/// The rule that a promise is judged by: one round that passes, where a draft
/// names none.
pub fn rule(promise: &ServicePromise) -> PassRule {
    promise.pass.unwrap_or(PassRule { passes: 1, runs: 1 })
}

/// A proof that is over.
pub struct Ran<'a> {
    pub workload: &'a WorkloadRef,
    pub version: &'a ServiceVersion,
    /// Which one of the version's it is, from 1.
    pub number: u32,
    pub passed: bool,
    /// What its Job saw, unless its pod went before anybody read it. The Job
    /// itself still says that it passed.
    pub seen: Option<&'a Seen>,
    pub started: Timestamp,
    pub finished: Timestamp,
}

/// The changelog entry of a proof, with its id.
pub fn entry(ran: &Ran<'_>, charter: &Charter) -> Result<(Id, ChangelogEntry), String> {
    let Ran {
        workload,
        version,
        number,
        passed,
        seen,
        started,
        finished,
    } = *ran;
    let id =
        Id::new(format!("{}{number}", stem(workload, &version.id))).map_err(|e| e.to_string())?;
    let promise = &version.promise;
    let rule = rule(promise);
    let class = ChangeClass::WorkloadSameVersion;
    let authority = class
        .authority_class()
        .and_then(|c| charter.authority.get(&c).copied())
        .unwrap_or(Authority::Ask);
    let steps = promise
        .scenarios
        .keys()
        .map(|name| {
            let of = |seen: &'_ Seen| {
                let mut all = seen.scenarios.iter();
                all.find(|s| s.name == name.as_str()).cloned()
            };
            let got = seen.and_then(of);
            let step_passed = match &got {
                Some(got) => got.passed() >= rule.passes,
                None => passed,
            };
            let (summary, evidence) = words(name, got.as_ref(), rule);
            Step {
                id: name.clone(),
                summary,
                change: None,
                revision: None,
                started_at: started,
                finished_at: Some(finished),
                result: Some(if step_passed {
                    StepResult::Passed
                } else {
                    StepResult::Failed
                }),
                checks: vec![CheckRecord {
                    name: promise_check(promise),
                    result: if step_passed {
                        CheckResult::Passed
                    } else {
                        CheckResult::Failed
                    },
                    at: finished,
                    evidence,
                }],
            }
        })
        .collect();
    let entry = ChangelogEntry {
        kind: ChangelogKind::ChangelogEntry,
        version: Version::V1alpha1,
        summary: format!(
            "Prove version {} of {workload} with its scenarios",
            short(&version.id)
        ),
        reason: format!("{workload} runs {} on the platform", version.image),
        class,
        undo: UndoKind::None,
        rule: Rule {
            field: format!("authority.{}", class.as_str()),
            authority,
        },
        workloads: vec![workload.clone()],
        opened_at: started,
        steps,
        approvals: Vec::new(),
        outcome: Some(if passed {
            Outcome::Done
        } else {
            Outcome::Failed
        }),
    };
    Ok((id, entry))
}

/// What a step says of its scenario, and the evidence of its check.
fn words(name: &Name, got: Option<&ScenarioSeen>, rule: PassRule) -> (String, String) {
    let Some(got) = got else {
        return (
            format!("{name}: it passed at least {rule} rounds"),
            format!(
                "{ROUNDS}{UNSEEN}{BY_THE_RULE}{rule}; its Job passed, and the pod that counted the rounds was gone before Tenir read it"
            ),
        );
    };
    let letters = got.letters();
    let summary = format!(
        "{name}: {} of {} rounds passed, and {rule} have to",
        got.passed(),
        letters.len()
    );
    let mut evidence = format!("{ROUNDS}{letters}{BY_THE_RULE}{rule}");
    if let Some(longest) = got.longest_ms {
        evidence.push_str(&format!("; the longest answer took {longest}ms"));
    }
    for why in &got.why {
        evidence.push_str(&format!("; round {}: {}", why.round, why.words()));
    }
    if let Some(untold) = &got.untold {
        evidence.push_str(&format!("; a round that told nothing: {untold}"));
    }
    (summary, evidence)
}

/// One scenario of a proof, as the changelog has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenScenario {
    /// How each round ended, in order: as many as had to pass did, where
    /// nobody read the letters.
    pub letters: String,
    pub rule: PassRule,
    pub passed: bool,
    /// Why its first round that failed did.
    pub why: Option<String>,
}

/// A proof of a version that is over, as the changelog has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proven {
    pub number: u32,
    /// The digest of the promise that it was run against.
    pub promise: String,
    pub passed: bool,
    pub started: Timestamp,
    pub finished: Timestamp,
    pub scenarios: BTreeMap<String, ProvenScenario>,
}

impl Proven {
    /// What `entry` holds, the `number`th proof of a version.
    pub fn read(number: u32, entry: &ChangelogEntry) -> Option<Self> {
        let outcome = entry.outcome?;
        let mut promise = None;
        let mut finished = entry.opened_at;
        let mut scenarios = BTreeMap::new();
        for step in &entry.steps {
            let check = step.checks.iter().find(|c| c.name.starts_with(PROMISE))?;
            promise = check.name.strip_prefix(PROMISE).map(str::to_owned);
            finished = finished.max(check.at);
            let (letters, rule) = counted(&check.evidence)?;
            let rounds = check.evidence.split("; ");
            let why = rounds.filter_map(|part| part.strip_prefix("round "));
            scenarios.insert(
                step.id.to_string(),
                ProvenScenario {
                    letters,
                    rule,
                    passed: step.result == Some(StepResult::Passed),
                    why: why
                        .filter_map(|part| Some(part.split_once(": ")?.1.to_owned()))
                        .next(),
                },
            );
        }
        Some(Self {
            number,
            promise: promise?,
            passed: outcome == Outcome::Done,
            started: entry.opened_at,
            finished,
            scenarios,
        })
    }
}

/// The letters and the rule at the start of a check's evidence.
fn counted(evidence: &str) -> Option<(String, PassRule)> {
    let said = evidence.split("; ").next()?;
    let (letters, rule) = said.strip_prefix(ROUNDS)?.split_once(BY_THE_RULE)?;
    let rule = PassRule::parse(rule).ok()?;
    let letters = if letters == UNSEEN {
        "p".repeat(rule.passes as usize)
    } else {
        letters_in(letters)
    };
    Some((letters, rule))
}

/// The proofs of version `id` of `w` that the changelog of `cluster` holds as
/// over, the first one first. Two teams and services can share a stem, so the
/// entry says whose it is.
pub fn all(record: &Snapshot, cluster: &Name, w: &WorkloadRef, id: &str) -> Vec<Proven> {
    let stem = stem(w, id);
    let mut all: Vec<Proven> = record
        .changelog
        .iter()
        .filter(|((c, _), entry)| c == cluster && entry.workloads.contains(w))
        .filter_map(|((_, id), entry)| {
            let number = id.as_str().strip_prefix(&stem)?.parse().ok()?;
            Proven::read(number, entry)
        })
        .collect();
    all.sort_by_key(|proven| proven.number);
    all
}

/// The last of them.
pub fn last(record: &Snapshot, cluster: &Name, w: &WorkloadRef, id: &str) -> Option<Proven> {
    all(record, cluster, w, id).pop()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service_proof::{Kind, Why};

    fn version() -> ServiceVersion {
        super::super::tests::checkout().versions.remove(0)
    }

    fn at(time: &str) -> Timestamp {
        Timestamp::parse(&format!("2026-12-26T{time}Z")).unwrap()
    }

    fn proof(seen: Option<&Seen>, passed: bool) -> ChangelogEntry {
        let (record, _) = super::super::tests::record();
        let charter = record.charters.values().next().unwrap();
        let ran = Ran {
            workload: &WorkloadRef::parse("shop/checkout").unwrap(),
            version: &version(),
            number: 2,
            passed,
            seen,
            started: at("14:02:00"),
            finished: at("14:03:10"),
        };
        let (id, entry) = entry(&ran, charter).unwrap();
        assert_eq!(id.as_str(), "prove-shop-checkout-a49eb7ec-2");
        entry
    }

    #[test]
    fn a_proof_is_read_as_it_was_written() {
        let seen = Seen {
            rounds: 5,
            must_pass: 4,
            scenarios: vec![
                ScenarioSeen {
                    name: "browse".into(),
                    rounds: "ppfpp".into(),
                    longest_ms: Some(42),
                    why: vec![Why {
                        kind: Kind::Status,
                        round: 3,
                        why: "GET `/items` answered 502, and the scenario wants 200".into(),
                    }],
                    untold: None,
                },
                ScenarioSeen {
                    name: "pay".into(),
                    rounds: "ff".into(),
                    ..ScenarioSeen::default()
                },
            ],
            ..Seen::default()
        };
        let written = proof(Some(&seen), false);
        insta::assert_snapshot!(serde_saphyr::to_string(&written).unwrap());
        let read = Proven::read(2, &written).unwrap();
        assert_eq!(read.promise, version().promise.digest());
        assert!(!read.passed);
        assert_eq!(read.finished, at("14:03:10"));
        let browse = &read.scenarios["browse"];
        assert_eq!((browse.letters.as_str(), browse.passed), ("ppfpp", true));
        assert_eq!((browse.rule.passes, browse.rule.runs), (4, 5));
        assert_eq!(
            browse.why.as_deref(),
            Some("GET `/items` answered 502, and the scenario wants 200")
        );
        assert!(!read.scenarios["pay"].passed);
    }

    /// A Job that ended well says that all scenarios passed, though its pod is
    /// gone. As many rounds as had to pass are counted, and no more.
    #[test]
    fn a_proof_whose_pod_is_gone_counts_what_had_to_pass() {
        let read = Proven::read(1, &proof(None, true)).unwrap();
        assert!(read.passed);
        assert_eq!(read.scenarios["browse"].letters, "pppp");
        assert_eq!(read.scenarios["pay"].why, None);
    }
}
