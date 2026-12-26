// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the record keeps of a proof: one entry of the changelog, which the
//! gate reads before it lets a version's callers in.
//!
//! It has a step for each class, named after it, and one for all classes
//! together ([`TOGETHER`]). A step says what each stage measured, what it cost,
//! and the digest of the raw reports, which stay in the Job's log. A Job that
//! ended without a result has a step too, before the one of the Job that was
//! started in its place, and so has one whose result is of something else than
//! the record says now: the version's GPUs were held for it all the same, and
//! the week's limit counts it ([`gpu_seconds_of`]).

use tenir_packs::render::model_proof::load::{LeftOut, gpu_seconds, left_out};
use tenir_packs::render::model_proof::{TOGETHER, called};
use tenir_record::changelog::{
    ChangelogKind, CheckRecord, CheckResult, Outcome, Rule, Step, StepResult,
};
use tenir_record::charter::Authority;
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::traffic::{Slo, Traffic};
use tenir_record::values::Timestamp;
use tenir_record::{ChangeClass, ChangelogEntry, Charter, Id, Name, UndoKind, Version};

use super::report::{Done, Ended, Failed, Measured, Sent, Without};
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
    /// The GPU time that it held its version for, in seconds: [`held`] with
    /// the version as it was. The record may give it other copies, or another
    /// version its place, before the entry is written.
    pub gpu_seconds: u64,
}

/// The GPU time that a Job held `version` for, in seconds.
pub fn held(version: &ModelVersion, started: Timestamp, finished: Timestamp) -> u64 {
    let took = finished.as_jiff().duration_since(started.as_jiff());
    gpu_seconds(version, u64::try_from(took.as_secs()).unwrap_or(0))
}

/// A proof of a version: what the record says now, and the Jobs that ran.
#[derive(Debug, Clone, Copy)]
pub struct Proof<'a> {
    pub model: &'a PlacedModel,
    pub version: &'a ModelVersion,
    /// The model's classes, as its accepted file has them.
    pub traffic: &'a Traffic,
    /// What a Job's plan is of ([`Plan::of`]) that proves what the record says
    /// now, by what runs it now. A result of anything else counts for nothing.
    ///
    /// [`Plan::of`]: tenir_packs::render::model_proof::Plan
    pub of: &'a str,
    pub charter: &'a Charter,
    /// Which proof of the version it is.
    pub number: u32,
    /// Its Jobs in the order they ran, those without a result too.
    pub ran: &'a [Ran],
    /// Whether the Job of all classes together is started no more, since it
    /// had its tries. Who starts the Jobs says so ([`verdict`]).
    pub used_up: bool,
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
/// promise. An error says why there is none yet, or that the results cannot be
/// of one proof: of another number, or two of one class.
pub fn entry(proof: &Proof<'_>) -> Result<ChangelogEntry, String> {
    let model = proof.model;
    let w = model.workload();
    let called = called(model, proof.version);
    let jobs = jobs(proof)?;
    let results = results(&jobs);
    let (outcome, reason) = match verdict(model, &results, proof.used_up) {
        Verdict::Passed => {
            let promised = model.classes.iter().filter(|c| c.promise.slo().is_some());
            let promised: Vec<&Name> = promised.map(|c| &c.name).collect();
            let each = if promised.len() > 1 { "each " } else { "" };
            let mix = results.iter().rev().find(|done| done.alone.is_none());
            let beside = mix.map_or(String::new(), |mix| {
                format!(" and {}", while_sent(model, mix))
            });
            let promised = named(&promised);
            (
                Outcome::Done,
                format!(
                    "{called} keeps what {w} promises to {promised}, {each}alone at its lowest load{beside}"
                ),
            )
        }
        Verdict::Missed => {
            let at_lowest = |done: &&&Done| !missed_at_lowest(model, done).is_empty();
            let done = results.iter().find(at_lowest).ok_or("no class missed")?;
            let classes = missed_at_lowest(model, done);
            let classes: Vec<&Name> = classes.iter().map(|m| &m.class).collect();
            let when = match done.alone {
                Some(_) => "alone at its lowest load".to_owned(),
                None => while_sent(model, done),
            };
            (
                Outcome::Failed,
                format!(
                    "{called} misses what {w} promises to {}, {when}",
                    named(&classes)
                ),
            )
        }
        Verdict::Open => return Err("the proof is not over".to_owned()),
    };
    let unproven = unproven(proof, &results)?;
    written(proof, &jobs, outcome, format!("{reason}{unproven}"))
}

/// The entry of a proof that is given up without a verdict, such as after as
/// many Jobs without a result as it may have, when its version is withdrawn,
/// or when the record says something else by now than what was proven: `why`,
/// as the end of a sentence. The gate opens nothing with it, and the week's
/// limit counts what it cost.
pub fn given_up(proof: &Proof<'_>, why: &str) -> Result<ChangelogEntry, String> {
    let jobs = jobs(proof)?;
    if verdict(proof.model, &results(&jobs), proof.used_up) != Verdict::Open {
        return Err("the proof has a verdict".to_owned());
    }
    let called = called(proof.model, proof.version);
    // Of what the model promises by now, there may be nothing left to send.
    let unproven = unproven(proof, &results(&jobs)).unwrap_or_default();
    let reason = format!("The proof of {called} is given up without a verdict: {why}{unproven}");
    written(proof, &jobs, Outcome::Failed, reason)
}

/// What a Job counts for.
enum Counts<'a> {
    /// The result of a class, or of all together.
    Result(&'a Done),
    /// A result of all together that lacked a class, before the Job was run
    /// again.
    Again(&'a Done),
    /// Nothing, and why.
    Nothing(String),
}

/// What each Job of a proof counts for.
fn jobs<'a>(proof: &Proof<'a>) -> Result<Vec<(&'a Ran, Counts<'a>)>, String> {
    let of = proof.of;
    let mut jobs: Vec<(&Ran, Counts<'_>)> = Vec::new();
    for ran in proof.ran {
        let sent = |class: &Option<Name>| {
            let one = class.as_ref().map(|class| format!("the class {class}"));
            one.unwrap_or_else(|| "all classes together".to_owned())
        };
        let done = match &ran.ended {
            Ok(done) => done,
            Err(failed) => {
                jobs.push((ran, Counts::Nothing(failed.why.clone())));
                continue;
            }
        };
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
        if done.of != of {
            let why = format!(
                "it proved what the record said then ({}), and the record says something else by now ({of})",
                done.of
            );
            jobs.push((ran, Counts::Nothing(why)));
            continue;
        }
        for (_, counts) in &mut jobs {
            if let Counts::Result(other) = *counts
                && other.alone == done.alone
            {
                if other.is_complete() || !missed_at_lowest(proof.model, other).is_empty() {
                    return Err(format!("there are two results of {}", sent(&done.alone)));
                }
                *counts = Counts::Again(other);
            }
        }
        jobs.push((ran, Counts::Result(done)));
    }
    Ok(jobs)
}

/// The results that the verdict is made from.
fn results<'a>(jobs: &[(&'a Ran, Counts<'a>)]) -> Vec<&'a Done> {
    let result = |(_, counts): &(&'a Ran, Counts<'a>)| match counts {
        Counts::Result(done) => Some(*done),
        Counts::Again(_) | Counts::Nothing(_) => None,
    };
    jobs.iter().filter_map(result).collect()
}

fn missed_at_lowest<'a>(model: &PlacedModel, done: &'a Done) -> Vec<&'a Measured> {
    let lowest = done.stages.first();
    lowest.map_or(Vec::new(), |lowest| missed(model, &lowest.classes))
}

/// `the class a`, or `the classes a, b and c`.
fn named(classes: &[&Name]) -> String {
    match classes {
        [one] => format!("the class {one}"),
        [first @ .., last] => {
            let first: Vec<&str> = first.iter().map(|name| name.as_str()).collect();
            format!("the classes {} and {last}", first.join(", "))
        }
        [] => "no class".to_owned(),
    }
}

/// Which classes were sent at the same time: all of the model's, or those.
fn while_sent(model: &PlacedModel, mix: &Done) -> String {
    let sent = mix.stages.first().map(|stage| &stage.classes);
    let sent: Vec<&Name> = sent.into_iter().flatten().map(|m| &m.class).collect();
    if sent.len() == model.classes.len() {
        return "while all classes are sent".to_owned();
    }
    let are = if sent.len() == 1 { "is" } else { "are" };
    format!("while {} {are} sent", named(&sent))
}

fn written(
    proof: &Proof<'_>,
    jobs: &[(&Ran, Counts<'_>)],
    outcome: Outcome,
    reason: String,
) -> Result<ChangelogEntry, String> {
    let model = proof.model;
    let opened = proof.ran.iter().map(|r| r.started).min();
    let opened = opened.ok_or("nothing was run")?;
    // A class that the model has no more, the model's in their order, and
    // all together.
    let mut order: Vec<Option<&Name>> = Vec::new();
    for class in proof.ran.iter().filter_map(|ran| ran.class.as_ref()) {
        if !model.classes.iter().any(|c| c.name == *class) && !order.contains(&Some(class)) {
            order.push(Some(class));
        }
    }
    order.extend(model.classes.iter().map(|c| Some(&c.name)));
    order.push(None);
    let mut steps = Vec::new();
    for class in order {
        // The last step of a class is what the gate reads.
        let of = |last: bool| {
            jobs.iter().filter(move |(ran, counts)| {
                ran.class.as_ref() == class && matches!(counts, Counts::Result(_)) == last
            })
        };
        for (ran, counts) in of(false).chain(of(true)) {
            steps.push(step(proof, ran, counts)?);
        }
    }
    let class = ChangeClass::WorkloadSameVersion;
    let authority = class
        .authority_class()
        .and_then(|c| proof.charter.authority.get(&c).copied())
        .unwrap_or(Authority::Ask);
    Ok(ChangelogEntry {
        kind: ChangelogKind::ChangelogEntry,
        version: Version::V1alpha1,
        summary: format!("Prove {}", model.workload()),
        reason,
        class,
        undo: UndoKind::None,
        rule: Rule {
            field: "authority.workload-same-version".to_owned(),
            authority,
        },
        workloads: vec![model.workload()],
        opened_at: opened,
        steps,
        approvals: Vec::new(),
        outcome: Some(outcome),
    })
}

/// A sentence for each class that promises nothing and that the proof does
/// not have, or not beside the others.
fn unproven(proof: &Proof<'_>, results: &[&Done]) -> Result<String, String> {
    let left = left_out(proof.model, proof.traffic)?;
    let mut said = String::new();
    for LeftOut { class, why } in &left {
        said.push_str(&format!(
            ". The class {class} promises nothing and was not sent: {why}"
        ));
    }
    for class in &proof.model.classes {
        let ran = || {
            proof
                .ran
                .iter()
                .any(|r| r.class.as_ref() == Some(&class.name))
        };
        let left = || left.iter().any(|l| l.class == class.name);
        if class.promise.slo().is_none() && !left() && !ran() {
            said.push_str(&format!(
                ". The class {} promises nothing, and was never sent alone",
                class.name
            ));
        }
    }
    let mix = results.iter().rev().find(|done| done.alone.is_none());
    said.push_str(&without_said(mix.map_or(&[], |mix| &mix.without)));
    Ok(said)
}

fn without_said(without: &[Without]) -> String {
    let said = |Without { class, why, .. }: &Without| {
        format!(
            ". The class {class} promises nothing and had no result beside the others, so it does not count as sent: {why}"
        )
    };
    without.iter().map(said).collect()
}

/// The step of one Job.
fn step(proof: &Proof<'_>, ran: &Ran, counts: &Counts<'_>) -> Result<Step, String> {
    let id = ran.class.clone().map_or_else(|| Name::new(TOGETHER), Ok);
    let id = id.map_err(|e| e.to_string())?;
    let (summary, result, mut checks) = match counts {
        Counts::Result(done) => {
            let (summary, result, checks) = judged(proof.model, done, ran.finished)?;
            // One that lacks a class opens nothing while it can be run again.
            let counts = done.is_complete() || proof.used_up;
            let result = if counts { result } else { StepResult::Failed };
            (summary, result, checks)
        }
        Counts::Again(done) => {
            let (summary, _, checks) = judged(proof.model, done, ran.finished)?;
            let summary = format!("{summary}. So the Job was run again");
            (summary, StepResult::Failed, checks)
        }
        Counts::Nothing(why) => (
            format!("{id}: a Job without a result, which says nothing of the model"),
            StepResult::Failed,
            vec![CheckRecord {
                name: RESULT.to_owned(),
                result: CheckResult::Unknown,
                at: ran.finished,
                evidence: why.clone(),
            }],
        ),
    };
    checks.push(CheckRecord {
        name: COST.to_owned(),
        result: CheckResult::Passed,
        at: ran.finished,
        evidence: cost_said(ran.gpu_seconds),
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

/// How many requests a class was judged on, where that is fewer than it takes
/// for one of them to miss its promise, or than Tenir wants.
fn few(m: &Measured, slo: &Slo) -> String {
    if let Some(wanted) = m.enough {
        return format!(
            ", judged on {} requests since no more fit, where Tenir wants {wanted}",
            m.sent
        );
    }
    let missed = 10_000 - u64::from(slo.goodput.hundredths());
    match (missed > 0).then(|| 10_000_u64.div_ceil(missed)) {
        Some(needed) if m.sent < needed => format!(
            ", judged on {} requests, the most that Tenir asks for, where one may miss from {needed} on",
            m.sent
        ),
        _ => String::new(),
    }
}

/// What a result says: in one sentence, whether the version passes with it,
/// and each stage.
fn judged(
    model: &PlacedModel,
    done: &Done,
    at: Timestamp,
) -> Result<(String, StepResult, Vec<CheckRecord>), String> {
    let lowest = done.stages.first().ok_or("a result has no stage")?;
    let promise = |name: &Name| {
        let class = model.classes.iter().find(|c| c.name == *name);
        class.and_then(|c| c.promise.slo())
    };
    let missed_here = missed(model, &lowest.classes);
    let summary = match (&done.alone, missed_here.as_slice()) {
        (alone, missed @ [_, ..]) => {
            let when = match alone {
                Some(_) => "at its lowest load".to_owned(),
                None => while_sent(model, done),
            };
            let each = missed.iter().filter_map(|m| {
                let slo = promise(&m.class)?;
                Some(format!(
                    "{}: {} within its times {when}, {} promised{}{}",
                    m.class,
                    share(m.kept.unwrap_or(0), m.sent),
                    slo.goodput,
                    few(m, slo),
                    none_may(m, slo),
                ))
            });
            each.collect::<Vec<_>>().join("; ")
        }
        (None, []) => {
            let sent = lowest.classes.iter().map(|m| &m.class);
            let sent: Vec<&Name> = sent.filter(|name| promise(name).is_some()).collect();
            let keep = match sent.len() {
                1 => "keeps its promise",
                _ => "keep their promises",
            };
            format!("{} {keep} {}", named(&sent), while_sent(model, done))
        }
        (Some(class), []) => {
            let keeps = |stage: &&Sent| missed(model, &stage.classes).is_empty();
            let most = done.stages.iter().take_while(keeps).last();
            match (promise(class), most.and_then(|stage| stage.classes.first())) {
                (Some(slo), Some(most)) => {
                    let (up_to, few) = (load(most), few(most, slo));
                    match done.ended {
                        Ended::Missed => format!("{class}: keeps its promise up to {up_to}{few}"),
                        Ended::Whole | Ended::NoFurther => format!(
                            "{class}: keeps its promise at {up_to}, the most that was sent{few}"
                        ),
                    }
                }
                _ => format!("{class}: measured, and it promises nothing"),
            }
        }
    };
    let summary = format!("{summary}{}", without_said(&done.without));
    let mut checks = Vec::new();
    for (n, stage) in done.stages.iter().enumerate() {
        for measured in &stage.classes {
            let slo = promise(&measured.class);
            let kept = slo.is_none_or(|slo| keeps(measured, slo));
            let mut evidence = said(measured);
            if let Some(slo) = slo {
                evidence.push_str(&format!("; {} promised", slo.goodput));
            }
            // Only the lowest stage judges the version. A later one finds how
            // much it bears, and has done so when the class misses.
            if n > 0 && !kept {
                evidence.push_str(BEYOND);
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
    let result = if missed_here.is_empty() {
        StepResult::Passed
    } else {
        StepResult::Failed
    };
    Ok((summary, result, checks))
}

/// What decided a miss at a number of requests of which none may miss.
fn none_may(m: &Measured, slo: &Slo) -> String {
    let may = m.sent * u64::from(10_000 - slo.goodput.hundredths()) / 10_000;
    if may > 0 {
        return String::new();
    }
    format!(
        ": {} of {} missed, and at this number none may",
        m.sent - m.kept.unwrap_or(0).min(m.sent),
        m.sent
    )
}

/// What a stage measured, in words: `4.5 a minute, reckoned as 1 in
/// flight at most: 100 sent, 100 answered, 99 within its times (99%); first
/// token after 210, 480 and 950 ms, each next after 21, 30 and 44 ms, at p50,
/// p90 and p99`.
fn said(m: &Measured) -> String {
    let mut text = format!("{}: {} sent", load(m), m.sent);
    if let Some(enough) = m.enough {
        text.push_str(&format!(", of {enough} that Tenir wants"));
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
/// flight on average at most, while each keeps the promise. That number is
/// reckoned and not measured: sooner answers make it less.
fn load(m: &Measured) -> String {
    let (sent, seconds) = (m.sent * 60, m.seconds.max(1));
    // One of the longest answers in an hour is some rate, and not none.
    let rate = if sent < seconds {
        hundredths(sent * 100 / seconds)
    } else {
        decimal(sent, seconds)
    };
    format!(
        "{rate} a minute, reckoned as {} in flight at most",
        hundredths(m.flight)
    )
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

/// What follows the numbers of a stage at which a class missed its promise.
const BEYOND: &str = ": more than it bears";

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

/// The highest load, in hundredths of a call a minute, at which a proof's entry
/// says that `class` kept its promise, sent alone. None for an entry that does
/// not say.
pub fn carried(entry: &ChangelogEntry, class: &Name) -> Option<u64> {
    let of_class = entry.steps.iter().filter(|step| step.id == *class);
    let stages = of_class.flat_map(|step| &step.checks).filter(|check| {
        let kept = check.result == CheckResult::Passed && !check.evidence.ends_with(BEYOND);
        kept && check.name.starts_with("stage ")
    });
    let rate = stages.filter_map(|check| {
        let (rate, _) = check.evidence.split_once(" a minute")?;
        let (whole, part) = rate.split_once('.').unwrap_or((rate, ""));
        let part: u64 = format!("{part:0<2}").parse().ok()?;
        Some(whole.parse::<u64>().ok()?.saturating_mul(100) + part)
    });
    rate.max()
}

/// `7.5 calls a minute`, of a load in hundredths.
pub fn a_minute(load: u64) -> String {
    format!("{} calls a minute", hundredths(load))
}
