// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the record keeps of a proof: one entry of the changelog, which the
//! gate reads before it lets a version's callers in.
//!
//! It has a step for each class, named after it, and one for all classes
//! together ([`TOGETHER`]). A step says what each stage measured, what it cost,
//! and the digest of the raw reports, which stay in the Job's log. A Job that
//! ended without a result has a step too, before the one of the Job that was
//! started in its place: the version's GPUs were held for it all the same, and
//! the week's limit counts it ([`gpu_seconds_of`]).

use tenir_packs::render::model_proof::load::{LeftOut, gpu_seconds, left_out, proven};
use tenir_packs::render::model_proof::{TOGETHER, called};
use tenir_record::changelog::{
    ChangelogKind, CheckRecord, CheckResult, Outcome, Rule, Step, StepResult,
};
use tenir_record::charter::Authority;
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::traffic::Traffic;
use tenir_record::values::Timestamp;
use tenir_record::{ChangeClass, ChangelogEntry, Charter, Id, Name, UndoKind, Version};

use super::report::{Done, Ended, Failed, Measured};
use super::verdict::{Verdict, keeps, missed, verdict};

/// The check of a step that says what it cost.
const COST: &str = "gpu-time";
/// The one that names the raw reports.
const REPORTS: &str = "raw-reports";
/// The one that says why a Job has no result.
const RESULT: &str = "result";

/// One Job of a proof that has ended.
#[derive(Debug, Clone)]
pub struct Ran {
    /// The class that it sent alone, or none when it sent all.
    pub class: Option<Name>,
    /// What it measured, or why it says nothing of the model.
    pub ended: Result<Done, Failed>,
    /// When the Job was started, and when it ended. All of the time between
    /// is what it cost, its images and a pod that was replaced included.
    pub started: Timestamp,
    pub finished: Timestamp,
}

impl Ran {
    /// The GPU time that the Job held the version for, in seconds.
    pub fn gpu_seconds(&self, version: &ModelVersion) -> u64 {
        let took = self
            .finished
            .as_jiff()
            .duration_since(self.started.as_jiff());
        gpu_seconds(version, u64::try_from(took.as_secs()).unwrap_or(0))
    }
}

/// A proof of a version: what the record says now, and the Jobs that ran.
#[derive(Debug, Clone, Copy)]
pub struct Proof<'a> {
    pub model: &'a PlacedModel,
    pub version: &'a ModelVersion,
    /// The model's classes, as its accepted file has them.
    pub traffic: &'a Traffic,
    pub charter: &'a Charter,
    /// Which proof of the version it is.
    pub number: u32,
    /// Its Jobs, those without a result too.
    pub ran: &'a [Ran],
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
/// promise. An error says why there is none yet, or that the results are not
/// of this proof: of something else than the record says now ([`proven`]), of
/// another number, or two of one class.
pub fn entry(proof: &Proof<'_>) -> Result<ChangelogEntry, String> {
    let Proof { model, version, .. } = proof;
    let w = model.workload();
    let called = called(model, version);
    let (outcome, reason) = match verdict(model, &results(proof)?) {
        Verdict::Passed => (
            Outcome::Done,
            format!("{called} keeps what {w} promises to every class, at the lowest load of each"),
        ),
        Verdict::Missed => (
            Outcome::Failed,
            format!("{called} misses what {w} promises, at the lowest load of a class"),
        ),
        Verdict::Open => return Err("the proof is not over".to_owned()),
    };
    written(proof, outcome, reason)
}

/// The entry of a proof that is given up without a verdict, such as after as
/// many Jobs without a result as its owner allows, or when its version is
/// withdrawn: `why`, as the end of a sentence. The gate opens nothing with
/// it, and the week's limit counts what it cost.
pub fn given_up(proof: &Proof<'_>, why: &str) -> Result<ChangelogEntry, String> {
    if verdict(proof.model, &results(proof)?) != Verdict::Open {
        return Err("the proof has a verdict".to_owned());
    }
    let called = called(proof.model, proof.version);
    let reason = format!("The proof of {called} is given up without a verdict: {why}");
    written(proof, Outcome::Failed, reason)
}

/// The results among the Jobs of a proof, one for each class at most.
fn results<'a>(proof: &Proof<'a>) -> Result<Vec<&'a Done>, String> {
    let of = proven(proof.model, proof.version, proof.traffic)?;
    let mut results: Vec<&Done> = Vec::new();
    for ran in proof.ran {
        let Ok(done) = &ran.ended else { continue };
        let sent = |class: &Option<Name>| {
            let one = class.as_ref().map(|class| format!("the class {class}"));
            one.unwrap_or_else(|| "all classes together".to_owned())
        };
        if done.of != of {
            return Err(format!(
                "a result is of {}, and the record says {of} by now",
                done.of
            ));
        }
        if done.number != proof.number {
            return Err(format!(
                "a result is of the proof {} of the version, and this is its proof {}",
                done.number, proof.number
            ));
        }
        if done.alone != ran.class {
            return Err(format!(
                "the Job of {} has a result of {}",
                sent(&ran.class),
                sent(&done.alone)
            ));
        }
        if results.iter().any(|other| other.alone == done.alone) {
            return Err(format!("there are two results of {}", sent(&done.alone)));
        }
        results.push(done);
    }
    Ok(results)
}

fn written(proof: &Proof<'_>, outcome: Outcome, reason: String) -> Result<ChangelogEntry, String> {
    let model = proof.model;
    let opened = proof.ran.iter().map(|r| r.started).min();
    let opened = opened.ok_or("nothing was run")?;
    let mut steps = Vec::new();
    for class in model.classes.iter().map(|c| Some(&c.name)).chain([None]) {
        // The last step of a class is what the gate reads.
        let jobs = || proof.ran.iter().filter(|r| r.class.as_ref() == class);
        for ran in jobs().filter(|r| r.ended.is_err()) {
            steps.push(step(proof, ran)?);
        }
        for ran in jobs().filter(|r| r.ended.is_ok()) {
            steps.push(step(proof, ran)?);
        }
    }
    let class = ChangeClass::WorkloadSameVersion;
    let authority = class
        .authority_class()
        .and_then(|c| proof.charter.authority.get(&c).copied())
        .unwrap_or(Authority::Ask);
    let w = model.workload();
    let left = left_out(model, proof.traffic)?;
    let left: String = left.iter().map(|l| format!(". {}", left_said(l))).collect();
    Ok(ChangelogEntry {
        kind: ChangelogKind::ChangelogEntry,
        version: Version::V1alpha1,
        summary: format!("Prove {w}"),
        reason: format!("{reason}{left}"),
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

fn left_said(left: &LeftOut) -> String {
    format!(
        "The class {} promises nothing and was left out: {}",
        left.class, left.why
    )
}

/// The step of one Job.
fn step(proof: &Proof<'_>, ran: &Ran) -> Result<Step, String> {
    let id = ran.class.clone().map_or_else(|| Name::new(TOGETHER), Ok);
    let id = id.map_err(|e| e.to_string())?;
    let (summary, result, mut checks) = match &ran.ended {
        Ok(done) => judged(proof.model, done, ran.finished)?,
        Err(failed) => (
            format!("{id}: a Job without a result, which says nothing of the model"),
            StepResult::Failed,
            vec![CheckRecord {
                name: RESULT.to_owned(),
                result: CheckResult::Unknown,
                at: ran.finished,
                evidence: failed.why.clone(),
            }],
        ),
    };
    checks.push(CheckRecord {
        name: COST.to_owned(),
        result: CheckResult::Passed,
        at: ran.finished,
        evidence: cost_said(ran.gpu_seconds(proof.version)),
    });
    Ok(Step {
        id,
        summary,
        change: None,
        revision: None,
        started_at: ran.started,
        finished_at: Some(ran.finished),
        result: Some(result),
        checks,
    })
}

/// What a result says: in one sentence, whether the version passes with it,
/// and each stage.
fn judged(
    model: &PlacedModel,
    done: &Done,
    at: Timestamp,
) -> Result<(String, StepResult, Vec<CheckRecord>), String> {
    let lowest = done.stages.first().ok_or("a result has no stage")?;
    let missed_at_lowest = missed(model, lowest);
    let promise = |name: &Name| {
        let class = model.classes.iter().find(|c| c.name == *name);
        class.and_then(|c| c.promise.slo())
    };
    let few = |m: &Measured| {
        m.enough.map_or(String::new(), |enough| {
            format!(
                ", judged on {} requests where its promise asks for {enough}, since no more fit",
                m.sent
            )
        })
    };
    let mut summary = match (&done.alone, missed_at_lowest.as_slice()) {
        (_, missed @ [_, ..]) => {
            let each = missed.iter().map(|m| {
                let promised = promise(&m.class).map(|slo| slo.goodput.to_string());
                format!(
                    "{}: {} within its times at the lowest load, {} promised{}",
                    m.class,
                    share(m.kept.unwrap_or(0), m.sent),
                    promised.unwrap_or_default(),
                    few(m)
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
            let up_to = most.map(load).unwrap_or_default();
            let few = most.map(few).unwrap_or_default();
            match done.ended {
                Ended::Missed => format!("{class}: keeps its promise up to {up_to}{few}"),
                Ended::Whole | Ended::NoFurther => {
                    format!("{class}: keeps its promise at {up_to}, the most that was sent{few}")
                }
            }
        }
    };
    for left in &done.without {
        summary.push_str(&format!(". {}", left_said(left)));
    }
    let mut checks = Vec::new();
    for (n, stage) in done.stages.iter().enumerate() {
        for measured in stage {
            let slo = promise(&measured.class);
            let kept = slo.is_none_or(|slo| keeps(measured, slo));
            let mut evidence = said(measured);
            if let Some(slo) = slo {
                evidence.push_str(&format!("; {} promised", slo.goodput));
            }
            // Only the lowest stage judges the version. A later one finds how
            // much it bears, and has done so when the class misses.
            if n > 0 && !kept {
                evidence.push_str(": more than it bears");
            }
            checks.push(CheckRecord {
                name: match done.alone {
                    Some(_) => format!("stage {}", n + 1),
                    None => measured.class.to_string(),
                },
                result: if kept || n > 0 {
                    CheckResult::Passed
                } else {
                    CheckResult::Failed
                },
                at,
                evidence,
            });
        }
    }
    checks.push(CheckRecord {
        name: REPORTS.to_owned(),
        result: CheckResult::Passed,
        at,
        evidence: done.reports.clone(),
    });
    let result = if missed_at_lowest.is_empty() {
        StepResult::Passed
    } else {
        StepResult::Failed
    };
    Ok((summary, result, checks))
}

/// What a stage measured, in words: `4.5 a minute, 1 in flight: 100 sent, 100
/// answered, 99 within its times (99%); first token after 210, 480 and 950 ms,
/// each next after 21, 30 and 44 ms, at p50, p90 and p99`.
fn said(m: &Measured) -> String {
    let mut text = format!("{}: {} sent", load(m), m.sent);
    if let Some(enough) = m.enough {
        text.push_str(&format!(", of {enough} that the promise asks for"));
    }
    text.push_str(&format!(", {} answered", m.answered));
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
    if let Some(waited) = m.waited {
        text.push_str(&format!(
            "; sent {} after they were due, since a turn waits for the answer before it",
            times(waited)
        ));
    }
    text
}

/// The load of a stage: its rate by the minute, and how many requests are in
/// flight while each takes the longest answer that the promise allows.
fn load(m: &Measured) -> String {
    let (sent, seconds) = (m.sent * 60, m.seconds.max(1));
    // One of the longest answers in an hour is some rate, and not none.
    let rate = if sent < seconds {
        hundredths(sent * 100 / seconds)
    } else {
        decimal(sent, seconds)
    };
    format!("{rate} a minute, {} in flight", hundredths(m.flight))
}

/// A share of the requests sent, rounded down: one that is under what was
/// promised never reads as if it were not.
fn share(kept: u64, sent: u64) -> String {
    let of_them = (u128::from(kept) * 10_000).checked_div(u128::from(sent));
    let of_them = u64::try_from(of_them.unwrap_or(0)).unwrap_or(u64::MAX);
    format!("{}%", hundredths(of_them))
}

/// A number of hundredths, without zeros at its end.
fn hundredths(n: u64) -> String {
    match (n / 100, n % 100) {
        (whole, 0) => whole.to_string(),
        (whole, part) if part % 10 == 0 => format!("{whole}.{}", part / 10),
        (whole, part) => format!("{whole}.{part:02}"),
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
