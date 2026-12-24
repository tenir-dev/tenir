// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the record keeps of a proof: one entry of the changelog, which the
//! gate reads before it lets a version's callers in.
//!
//! It has a step for each class, named after it, and one for all classes
//! together ([`TOGETHER`]). A step says what each stage measured, what it cost,
//! and the digest of the raw reports, which stay in the Job's log.

use tenir_packs::render::model_proof::load::gpu_seconds;
use tenir_packs::render::model_proof::{TOGETHER, called};
use tenir_record::changelog::{
    ChangelogKind, CheckRecord, CheckResult, Outcome, Rule, Step, StepResult,
};
use tenir_record::charter::Authority;
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::values::Timestamp;
use tenir_record::{ChangeClass, ChangelogEntry, Charter, Id, Name, UndoKind, Version};

use super::report::{Done, Ended, Measured};
use super::verdict::{Verdict, keeps, missed, verdict};

/// The check of a step that says what it cost.
const COST: &str = "gpu-time";
/// The one that names the raw reports.
const REPORTS: &str = "raw-reports";

/// One Job of a proof that has a result.
#[derive(Debug, Clone)]
pub struct Ran {
    pub done: Done,
    pub started: Timestamp,
    pub finished: Timestamp,
}

/// The name of a proof's entry in the changelog:
/// `prove-<team>-<model>-<id>-<number>`.
pub fn entry_id(model: &PlacedModel, version: &ModelVersion, number: u32) -> Result<Id, String> {
    Id::new(format!(
        "prove-{}-{}-{}-{number}",
        model.team, model.name, version.id
    ))
    .map_err(|e| e.to_string())
}

/// The entry of a proof that is over: it passed, or a class missed its
/// promise. An error says why there is none yet, or that the results are of
/// something else than `of`, what the record says now
/// ([`tenir_packs::render::model_proof::load::proven`]).
pub fn entry(
    model: &PlacedModel,
    version: &ModelVersion,
    charter: &Charter,
    of: &str,
    ran: &[Ran],
) -> Result<ChangelogEntry, String> {
    if let Some(other) = ran.iter().find(|r| r.done.of != of) {
        return Err(format!(
            "a result is of {}, and the record says {of} by now",
            other.done.of
        ));
    }
    let results: Vec<&Done> = ran.iter().map(|r| &r.done).collect();
    let outcome = match verdict(model, &results) {
        Verdict::Passed => Outcome::Done,
        Verdict::Missed => Outcome::Failed,
        Verdict::Open => return Err("the proof is not over".to_owned()),
    };
    let opened = ran.iter().map(|r| r.started).min();
    let opened = opened.ok_or("nothing was run")?;
    let mut steps = Vec::new();
    for name in model.classes.iter().map(|c| Some(&c.name)).chain([None]) {
        for ran in ran.iter().filter(|r| r.done.alone.as_ref() == name) {
            steps.push(step(model, version, ran)?);
        }
    }
    let class = ChangeClass::WorkloadSameVersion;
    let authority = class
        .authority_class()
        .and_then(|c| charter.authority.get(&c).copied())
        .unwrap_or(Authority::Ask);
    let w = model.workload();
    Ok(ChangelogEntry {
        kind: ChangelogKind::ChangelogEntry,
        version: Version::V1alpha1,
        summary: format!("Prove {w}"),
        reason: match outcome {
            Outcome::Done => format!(
                "{} keeps what {w} promises to every class, at the lowest load of each",
                called(model, version)
            ),
            _ => format!(
                "{} misses what {w} promises, at the lowest load there is",
                called(model, version)
            ),
        },
        class,
        undo: UndoKind::None,
        rule: Rule {
            field: "authority.workload-same-version".to_owned(),
            authority,
        },
        workloads: vec![w],
        opened_at: opened,
        steps,
        approvals: Vec::new(),
        outcome: Some(outcome),
    })
}

/// The step of one Job.
fn step(model: &PlacedModel, version: &ModelVersion, ran: &Ran) -> Result<Step, String> {
    let Ran {
        done,
        started,
        finished,
    } = ran;
    let lowest = done.stages.first().ok_or("a result has no stage")?;
    let missed_at_lowest = missed(model, lowest);
    let id = done.alone.clone().map_or_else(|| Name::new(TOGETHER), Ok);
    let id = id.map_err(|e| e.to_string())?;
    let promise = |name: &Name| {
        let class = model.classes.iter().find(|c| c.name == *name);
        class.and_then(|c| c.promise.slo())
    };
    let summary = match (&done.alone, missed_at_lowest.as_slice()) {
        (_, missed @ [_, ..]) => {
            let each = missed.iter().map(|m| {
                let promised = promise(&m.class).map(|slo| slo.goodput.to_string());
                format!(
                    "{}: {} within its times at the lowest load, {} promised",
                    m.class,
                    share(m.kept.unwrap_or(0), m.sent),
                    promised.unwrap_or_default()
                )
            });
            each.collect::<Vec<_>>().join("; ")
        }
        (None, []) => "every class keeps its promise while all are sent".to_owned(),
        (Some(class), []) if promise(class).is_none() => {
            format!("{class}: measured, and it promises nothing")
        }
        (Some(class), []) => {
            let keeps = done
                .stages
                .iter()
                .take_while(|s| missed(model, s).is_empty());
            let most = keeps.last().and_then(|s| s.first());
            let up_to = most.map(rate).unwrap_or_default();
            match done.ended {
                Ended::Missed => format!("{class}: keeps its promise up to {up_to}"),
                Ended::Whole | Ended::NoFurther => {
                    format!("{class}: keeps its promise at {up_to}, the most that was sent")
                }
            }
        }
    };
    let check = |name: String, passed: bool, evidence: String| CheckRecord {
        name,
        result: if passed {
            CheckResult::Passed
        } else {
            CheckResult::Failed
        },
        at: *finished,
        evidence,
    };
    let mut checks = Vec::new();
    for (n, stage) in done.stages.iter().enumerate() {
        for measured in stage {
            let slo = promise(&measured.class);
            let kept = slo.is_none_or(|slo| keeps(measured, slo));
            let name = match done.alone {
                Some(_) => format!("stage {}", n + 1),
                None => measured.class.to_string(),
            };
            let mut evidence = said(measured);
            if let Some(slo) = slo {
                evidence.push_str(&format!("; {} promised", slo.goodput));
            }
            // Only the lowest stage judges the version. A later one finds how
            // much it bears, and has done so when the class misses.
            if n > 0 && !kept {
                evidence.push_str(": more than it bears");
            }
            checks.push(check(name, kept || n > 0, evidence));
        }
    }
    let cost = gpu_seconds(version, done.seconds);
    checks.push(check(COST.to_owned(), true, cost_said(cost)));
    checks.push(check(REPORTS.to_owned(), true, done.reports.clone()));
    Ok(Step {
        id,
        summary,
        change: None,
        revision: None,
        started_at: *started,
        finished_at: Some(*finished),
        result: Some(if missed_at_lowest.is_empty() {
            StepResult::Passed
        } else {
            StepResult::Failed
        }),
        checks,
    })
}

/// What a stage measured, in words: `4.5 a minute: 100 sent, 100 answered, 99
/// within both times (99%); first token 210 ms, 480 ms and 950 ms, each next
/// 21 ms, 30 ms and 44 ms at p50, p90 and p99`.
fn said(m: &Measured) -> String {
    let mut text = format!("{}: {} sent, {} answered", rate(m), m.sent, m.answered);
    if let Some(kept) = m.kept {
        text.push_str(&format!(
            ", {kept} within its times ({})",
            share(kept, m.sent)
        ));
    }
    let times = |[p50, p90, p99]: [u64; 3]| {
        let ms = |micros: u64| decimal(micros, 1_000);
        format!("{}, {} and {} ms", ms(p50), ms(p90), ms(p99))
    };
    match (m.ttft, m.tpot) {
        (Some(ttft), Some(tpot)) => text.push_str(&format!(
            "; first token after {}, each next after {}, at p50, p90 and p99",
            times(ttft),
            times(tpot)
        )),
        (Some(ttft), None) => text.push_str(&format!(
            "; first token after {}, at p50, p90 and p99",
            times(ttft)
        )),
        (None, _) => {}
    }
    text
}

/// The rate of a stage, by the minute.
fn rate(m: &Measured) -> String {
    format!("{} a minute", decimal(m.sent * 60, m.seconds.max(1)))
}

/// A share of the requests sent, rounded down: one that is under what was
/// promised never reads as if it were not.
fn share(kept: u64, sent: u64) -> String {
    let hundredths = (u128::from(kept) * 10_000)
        .checked_div(u128::from(sent))
        .unwrap_or(0);
    match (hundredths / 100, hundredths % 100) {
        (whole, 0) => format!("{whole}%"),
        (whole, part) => format!("{whole}.{part:02}%"),
    }
}

/// `n / by` with one digit after the point, rounded down, and none for a
/// whole number.
fn decimal(n: u64, by: u64) -> String {
    let tenths = u128::from(n) * 10 / u128::from(by);
    match tenths % 10 {
        0 => (tenths / 10).to_string(),
        part => format!("{}.{part}", tenths / 10),
    }
}

fn cost_said(gpu_seconds: u64) -> String {
    let hundredths = gpu_seconds.div_ceil(36);
    format!(
        "{gpu_seconds} GPU-seconds, {}.{:02} GPU-hours",
        hundredths / 100,
        hundredths % 100
    )
}

/// The GPU time that a proof's entry says it cost, in seconds: what the
/// week's limit counts. None for an entry that does not say.
pub fn gpu_seconds_of(entry: &ChangelogEntry) -> Option<u64> {
    let mut all = None;
    for check in entry.steps.iter().flat_map(|s| &s.checks) {
        if check.name == COST {
            let (seconds, _) = check.evidence.split_once(" GPU-seconds")?;
            all = Some(all.unwrap_or(0) + seconds.parse::<u64>().ok()?);
        }
    }
    all
}
