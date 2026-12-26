// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What follows the last step of a switch: the version before it is held for a
//! while, and the callers go back to it where the new one does worse.
//!
//! - **The hold.** The older version stays up without callers, and its GPUs
//!   count in the team's share. It ends [`HOLDS_FOR`] after the last step was
//!   merged. That moment is read from main's history, so a keeper that starts
//!   again goes on with the same hold.
//! - **The judgment** is of the callers' own calls ([`super::live::hold`]). A
//!   class that misses with the new version what the older one kept sends the
//!   callers back. What could not be judged is no reason to, and the entry of the
//!   changelog says that it could not.
//! - **A new version that answers nobody** sends them back too, during the hold
//!   and while the callers move, once that has lasted [`COMES_BACK_WITHIN`] in
//!   all: one that comes and goes has no more time than one that stays away. So
//!   does one whose next copy never comes up ([`COPY_COMES_WITHIN`]). A router
//!   that is down is no such reason: the door sends each call past it.
//! - **A file that asks for the older version again** does so as well, for as
//!   long as that one is there.
//! - **The copies.** The older version keeps those with which it carried the
//!   callers. The new one follows them from as many up to what the GPUs give
//!   beside that (`super::scale`).
//! - **The way back** is one change that touches the weights and the phases of
//!   the two versions alone, and drops what scales the new one
//!   ([`PlacedModel::taken_back`]). It is the one change
//!   of a model that waits behind no other (`May` in `in_turn.rs`). It is made
//!   once all copies of the older version are ready, or any one of them where
//!   the new version answers nobody. A person who closes it wants the new
//!   version: it is not opened again, and the hold ends by its time. A file that
//!   asks for the older version is heard all the same, by a change of its own.
//! - **What was taken back is not tried again by itself.** The question to the
//!   team that comes with it says so in the record, as after a proof that missed.
//!
//! The entry of a switch is written once, by the change that ends it. All of its
//! steps are merges of main by then, and that is where their times come from.

use std::time::Duration;

use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::GitHost;
use tenir_packs::render::model_door::{models_namespace, version_name};
use tenir_packs::render::model_fetch::FETCH_DEADLINE_SECONDS;
use tenir_record::changelog::{
    ChangelogKind, CheckRecord, CheckResult, Outcome, Rule, Step as Made, StepResult,
};
use tenir_record::charter::{Authority, Charter};
use tenir_record::model::{ModelPhase, ModelVersion, PlacedModel};
use tenir_record::platform::Platform;
use tenir_record::traffic::Slo;
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::workload::Workload;
use tenir_record::{ChangeClass, ChangelogEntry, Id, Name, RecordPath, UndoKind, Version};

use super::live::hold::{Comes, Hold, Miss, Part, promise};
use super::live::{ENOUGH, Seen as Hour, Stood, Target, Verdict};
use super::on_cluster::Server;
use super::place::{Next, Seen, Step, proven_of, short};
use super::proof::{a_minute, carried};
use super::proving::{
    About, Ends, From, asks, got, long, prometheus, proof_of, recorded, was_taken_back,
    withdrawn_of_promises,
};
use super::server::{At, Before, NOBODY, Of};
use crate::branch::Branch;
use crate::execute::Checker;
use crate::{Keeper, RecordSource};

/// How long the version before is held once another answers every call. This is
/// the one place that says it: a keeper can be told another time, and the
/// entry of the switch says so then.
pub const HOLDS_FOR: Duration = Duration::from_secs(2 * 60 * 60);
/// How long in all a new version may answer nobody before its callers go back.
pub const COMES_BACK_WITHIN: Duration = Duration::from_secs(5 * 60);
/// How long a new version may lack a copy while its callers come, before they go
/// back.
pub const COPY_COMES_WITHIN: Duration = super::server::START;
/// How much of a hold passes at most before the first part that is judged.
const SETTLES_IN: u32 = 4;
/// How long the hold waits at its end for a Prometheus that does not answer.
const TOLD_WITHIN: Duration = Duration::from_secs(5 * 60);

/// The kind of the change that sends the callers back.
pub(super) const BACK: &str = "take-back-model/";
/// What the id of a switch's entry starts with.
const ENTRY: &str = "switch-";

/// Whether `id` is of the entry of a switch. One in an open pull request stays
/// as people read it there: made again, it would have other times.
pub(super) fn is_of_a_switch(id: &Id) -> bool {
    id.as_str().starts_with(ENTRY)
}

/// One step of a switch, as main has it.
#[derive(Debug, Clone)]
pub(super) struct Merged {
    at: Timestamp,
    commit: String,
    /// The model's entry from then on.
    entry: PlacedModel,
}

/// Whether a version gives its callers answers.
pub(super) enum Up {
    /// Every copy is ready.
    All,
    /// So it is, and its router is not, with what that is at. The door sends
    /// the calls past it.
    PastItsRouter(String),
    /// Some are, and what the others are at.
    Some(String),
    /// None is, and why.
    No(String),
    /// The cluster does not say, or the door in front of all models is what
    /// answers nobody.
    Unknown,
}

/// Why the callers go back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Back {
    /// The model's file asks for the older version again.
    File,
    /// They were taken back once already.
    Again,
    /// The new version answers nobody, and what the cluster says of that.
    Down(String),
    /// It misses what the older one kept, with the numbers of both.
    Worse(String),
}

/// `13:00 to 14:00 UTC on 2026-12-26`.
fn span(from: &Timestamp, to: &Timestamp) -> String {
    let from = from.as_jiff().strftime("%H:%M");
    format!(
        "{from} to {}",
        to.as_jiff().strftime("%H:%M UTC on %Y-%m-%d")
    )
}

/// `14:00 UTC`, with the day when it is another than today.
fn time(at: &Timestamp, now: &Timestamp) -> String {
    let day = |at: &Timestamp| at.as_jiff().strftime("%Y-%m-%d").to_string();
    let format = if day(at) == day(now) {
        "%H:%M UTC"
    } else {
        "%H:%M UTC on %Y-%m-%d"
    };
    at.as_jiff().strftime(format).to_string()
}

fn later(a: Timestamp, b: Timestamp) -> Timestamp {
    if a.as_jiff() < b.as_jiff() { b } else { a }
}

fn passed(from: &Timestamp, now: &Timestamp) -> Duration {
    Duration::try_from(now.as_jiff().duration_since(from.as_jiff())).unwrap_or_default()
}

/// `2 `nvidia-h100-80gb``: the GPUs of all copies of `version`.
pub(super) fn holds(version: &ModelVersion) -> String {
    format!("{} `{}`", all_gpus(version), version.gpu.kind)
}

fn all_gpus(version: &ModelVersion) -> u32 {
    version.gpu.count.saturating_mul(version.replicas.max(1))
}

/// `2 `nvidia-h100-80gb` are free again`, once `version` is gone.
pub(super) fn frees(version: &ModelVersion) -> String {
    let are = if all_gpus(version) == 1 { "is" } else { "are" };
    format!("{} {are} free again", holds(version))
}

/// `says`, of what is not up, with whose turn it is where it does not say so.
fn with_ops(says: &str, model: &PlacedModel, version: &ModelVersion) -> String {
    if says.contains("Ops ") || says.contains(" ops ") {
        return says.to_owned();
    }
    format!(
        "{says}. If that lasts, ops look at `{}` in the namespace `{}`",
        version_name(model, version),
        models_namespace(&model.team)
    )
}

/// Why `seen` does not tell of a class.
fn untold(seen: &Hour, class: &Name) -> String {
    let of = seen.of(class);
    let calls = of.map_or(0, |of| of.gets.calls.most);
    says_nothing(of.and_then(|of| of.verdict.as_ref()), calls, seen.stood)
}

fn says_nothing(verdict: Option<&Verdict>, calls: u64, stood: Stood) -> String {
    let ended = "the answers that ended were what it is promised, and";
    match verdict {
        None | Some(Verdict::TooFew) => match calls {
            0 => "it had no calls".to_owned(),
            calls => format!("it had {calls} calls, and it takes {ENOUGH} to tell"),
        },
        Some(Verdict::TooClose(_)) => {
            "what its calls got is too close to what is promised".to_owned()
        }
        Some(Verdict::BrokeOff(calls)) => {
            format!("{ended} up to {calls} broke off, and nothing tells why")
        }
        Some(Verdict::Left(calls)) => {
            format!("{ended} {calls} callers left before theirs did")
        }
        Some(Verdict::Past(calls)) => format!(
            "up to {calls} calls went past a router that did not answer, and nobody counted how they did"
        ),
        Some(Verdict::Kept | Verdict::Missed(_) | Verdict::Unseen(_))
            if stood == Stood::No =>
        {
            "a pod of the model went away or started again".to_owned()
        }
        Some(Verdict::Unseen(hole)) => format!(
            "Prometheus lacks some of the numbers, from {}",
            span(&hole.from, &hole.to)
        ),
        Some(Verdict::Kept | Verdict::Missed(_)) => {
            "calls were late or failed, and Tenir cannot tell whether that was the model or a pod of it that went away".to_owned()
        }
    }
}

/// What the calls of `class` got in `seen`, against `slo`.
fn numbers(slo: &Slo, class: &Name, seen: &Hour) -> Option<String> {
    let both = [Target::First, Target::Each];
    Some(got(seen.of(class)?, slo, &both))
}

/// The ids of the newer and the older version.
fn ids(hold: &Hold) -> (&str, &str) {
    fn id(model: &PlacedModel) -> &str {
        model.versions.first().map_or("", |v| &v.id)
    }
    (id(&hold.newer), id(&hold.older))
}

/// By which promise both versions are judged for a class that misses its own.
fn promised(hold: &Hold, miss: &Miss) -> String {
    let (class, share) = (&miss.class, &miss.by.goodput);
    let (newer, older) = ids(hold);
    if promise(&hold.newer, class) == promise(&hold.older, class) {
        return format!("{class} is promised its times for {share} of its calls");
    }
    format!(
        "Version {newer} promises {class} something else than version {older} did, so both are judged by the looser of the two: its times for {share} of its calls"
    )
}

/// The numbers of both versions for a class that does worse.
fn compared(hold: &Hold, part: &Part, miss: &Miss, before: Option<&Hour>) -> String {
    let class = &miss.class;
    let (newer, older) = ids(hold);
    let before = before.and_then(|hour| {
        let got = numbers(&miss.by, class, hour)?;
        let when = span(&hour.from, &hour.to);
        Some(format!("With version {older}, {got}, from {when}"))
    });
    format!(
        "{}. With version {newer}, {}, from {}. {}",
        promised(hold, miss),
        numbers(&miss.by, class, &miss.seen).unwrap_or_default(),
        span(&part.from, &part.to),
        before.unwrap_or_else(|| format!(
            "Version {older} kept the promise in its proof. The calls that it had before the switch could not be judged, so there are no numbers of them to compare"
        ))
    )
}

/// What a miss is, after the numbers that say so, where it sends nobody back.
fn spared(hold: &Hold, miss: &Miss) -> String {
    let (newer, older) = ids(hold);
    match &miss.comes {
        Comes::Worse(_) | Comes::AsBefore => {
            "That misses the promise, as the version before did".to_owned()
        }
        Comes::New => format!("That misses the promise, and version {older} promised it nothing"),
        Comes::Stricter => format!(
            "That misses the promise, which is stricter than that of version {older}, and nothing says that it misses that one"
        ),
        Comes::Beyond {
            class,
            had,
            carries,
        } => format!(
            "That misses the promise. {class} had {} meanwhile, version {newer} was proven to carry {}, and nothing says that version {older} kept the promise with as many, so it is not held against it",
            a_minute(*had),
            a_minute(*carries)
        ),
    }
}

/// What a part of the hold says of each class with a promise, as a check.
fn check(hold: &Hold, part: &Part) -> CheckRecord {
    let when = span(&part.from, &part.to);
    let mut tells = false;
    let evidence = match &part.judged {
        Err(blind) => format!("Tenir could not see what the callers got: {}", blind.why),
        Ok(seen) => {
            let classes = hold.newer.classes.iter();
            let promised = classes.filter_map(|c| Some((&c.name, c.promise.slo()?)));
            let says = promised.map(|(class, slo)| {
                let miss = part.missed.iter().find(|miss| miss.class == *class);
                if let Some(miss) = miss
                    && let Comes::Worse(before) = &miss.comes
                {
                    return compared(hold, part, miss, before.as_ref());
                }
                if seen.says(class).is_none() {
                    return format!("{class} could not be judged: {}", untold(seen, class));
                }
                tells = true;
                let got = numbers(slo, class, seen).unwrap_or_default();
                let but = miss.map(|miss| format!(". {}", spared(hold, miss)));
                format!("{class}: {got}{}", but.unwrap_or_default())
            });
            says.collect::<Vec<_>>().join(". ")
        }
    };
    CheckRecord {
        name: "promises".to_owned(),
        result: match (part.worse().next(), tells) {
            (Some(_), _) => CheckResult::Failed,
            (None, true) => CheckResult::Passed,
            (None, false) => CheckResult::Unknown,
        },
        at: part.to,
        evidence: format!("From {when}. {evidence}"),
    }
}

impl Back {
    /// What the status says first, and the pull request.
    pub(super) fn says(&self, older: &str, newer: &str) -> String {
        match self {
            Self::File => {
                format!("Its file asks for version {older} again, which is still there")
            }
            Self::Again => format!(
                "Its new version {newer} was taken back before, and a change that was undone put it in again"
            ),
            Self::Down(why) => format!("Its new version {newer} {why}"),
            Self::Worse(numbers) => format!(
                "Its new version {newer} does not keep what version {older} kept. {numbers}"
            ),
        }
    }

    /// Why the version was taken back, for the question to the team. Nothing
    /// where the team did so itself, or was asked already.
    fn asks(&self) -> Option<Ends> {
        match self {
            Self::File | Self::Again => None,
            Self::Down(why) => Some(Ends::WentDown(why.clone())),
            Self::Worse(numbers) => Some(Ends::DidWorse(numbers.clone())),
        }
    }
}

/// What is known of a hold in a tick.
pub(super) struct Judgment {
    hold: Hold,
    parts: Vec<Part>,
    /// Why nothing more is known, where that is so.
    blind: Option<String>,
    /// There is a Prometheus to ask.
    asks: bool,
}

impl Judgment {
    /// The numbers of the classes that do worse, where one does.
    fn worse(&self) -> Option<String> {
        let did = |part: &&Part| part.worse().next().is_some();
        let part = self.parts.iter().find(did)?;
        let said = part.worse().map(|miss| {
            let before = match &miss.comes {
                Comes::Worse(before) => before.as_ref(),
                _ => None,
            };
            compared(&self.hold, part, miss, before)
        });
        Some(said.collect::<Vec<_>>().join(". "))
    }

    /// Whether an answer about the hold, which was over that long ago, is still
    /// to come: one about a part of it may take a moment, or this keeper
    /// started just now. Prometheus is not waited for where it does not answer.
    fn is_to_come(&self, over: Duration) -> bool {
        let lacks = self.parts.len() < self.hold.parts();
        self.asks && lacks && (self.blind.is_none() || over < TOLD_WITHIN)
    }

    /// The hold as a step of the changelog, over at `now`: by its time, or
    /// since the callers go back.
    fn step(&self, now: Timestamp, ended: &Ended<'_>) -> Option<Made> {
        let back = matches!(ended, Ended::Back(_));
        let Hold { newer, older, .. } = &self.hold;
        let (newer, older) = (newer.versions.first()?, older.versions.first()?);
        let held = passed(&self.hold.since, &now);
        let mut checks: Vec<CheckRecord> = self
            .parts
            .iter()
            .map(|part| check(&self.hold, part))
            .collect();
        let of = |result| checks.iter().any(|c| c.result == result);
        let (failed, tells) = (of(CheckResult::Failed), of(CheckResult::Passed));
        let promised = self.hold.newer.classes.iter();
        let promised = promised.filter(|c| c.promise.slo().is_some()).count();
        let missed = self.parts.iter().any(|part| !part.missed.is_empty());
        let says = match (promised, failed, tells) {
            (_, true, _) => format!(". Version {} did worse than it", newer.id),
            (_, _, true) if missed => format!(
                ". Version {} missed a promise in it, and nothing says that it did worse",
                newer.id
            ),
            (_, _, true) => format!(
                ". Version {} kept its promises where they could be judged",
                newer.id
            ),
            _ if back => String::new(),
            (0, ..) => {
                ". Nothing is promised to the callers, so there was nothing to judge".to_owned()
            }
            _ => format!(
                ". Whether version {} keeps its promises could not be judged, so the hold ended by its time",
                newer.id
            ),
        };
        if checks.is_empty() && promised > 0 && !back {
            let why = self.blind.clone();
            checks.push(CheckRecord {
                name: "promises".to_owned(),
                result: CheckResult::Unknown,
                at: now,
                evidence: why.unwrap_or_else(|| "no part of the hold was judged".to_owned()),
            });
        }
        let stays = match ended {
            Ended::Done {
                closed: Some(number),
                ..
            } => Some(format!(
                ". #{number}, which was to send the callers back, was closed without a merge, so version {} stays",
                newer.id
            )),
            _ => None,
        };
        let other = (self.hold.lasts != HOLDS_FOR).then(|| {
            format!(
                ". This keeper was told to hold it for {}, where Tenir holds one for {}",
                long(self.hold.lasts.as_secs()),
                long(HOLDS_FOR.as_secs())
            )
        });
        Some(Made {
            id: Name::new("hold").ok()?,
            summary: format!(
                "Version {} stayed up without callers for {}, on {}{says}{}{}",
                older.id,
                long(held.as_secs()),
                holds(older),
                stays.unwrap_or_default(),
                other.unwrap_or_default()
            ),
            change: None,
            revision: None,
            started_at: self.hold.since,
            finished_at: Some(now),
            result: Some(match (failed, back) {
                (true, true) => StepResult::Undone,
                (true, false) => StepResult::Failed,
                (false, _) => StepResult::Passed,
            }),
            checks,
        })
    }
}

/// How a switch ended.
enum Ended<'a> {
    /// The older version goes. What of the newer one is not up, if anything, and
    /// the change by which the callers were to go back, where a person closed it.
    Done {
        lacks: Option<&'a str>,
        closed: Option<u64>,
    },
    Back(&'a Back),
}

/// A step of a switch that was over the moment it was merged.
fn made(id: &str, summary: String, at: Timestamp, until: Timestamp) -> Option<Made> {
    Some(Made {
        id: Name::new(id).ok()?,
        summary,
        change: None,
        revision: None,
        started_at: at,
        finished_at: Some(until),
        result: Some(StepResult::Passed),
        checks: Vec::new(),
    })
}

/// The entry of the switch of `model` from `older` to `newer`, which ends now.
/// `merged` are its steps, from the first.
fn entry(
    from: &From<'_>,
    cluster: &Name,
    model: &PlacedModel,
    (older, newer): (&ModelVersion, &ModelVersion),
    merged: &[Merged],
    judgment: Option<&Judgment>,
    ended: &Ended<'_>,
) -> Option<(Id, ChangelogEntry)> {
    let now = crate::now();
    let workload = model.workload();
    let view = model.only(&newer.id)?;
    let mut steps = Vec::new();
    let mut number = 1;
    if let Some((n, id, proof)) = proof_of(from.record, cluster, &view, newer) {
        number = n;
        let finished = proof.steps.iter().filter_map(|s| s.finished_at);
        let finished = finished.max_by_key(|at| at.as_jiff());
        steps.push(made(
            "proof",
            format!("{}, as the entry {id} has it", proof.reason),
            proof.opened_at,
            finished.unwrap_or(proof.opened_at),
        )?);
    }
    let mut weight = 0;
    for (n, step) in merged.iter().enumerate() {
        let [_, of] = &step.entry.versions[..] else {
            continue;
        };
        let scales = step.entry.scales(of);
        let copies = match (scales, of.replicas) {
            (Some(scaling), most) => format!("{} to {most} copies", scaling.least),
            (None, 1) => "1 copy".to_owned(),
            (None, n) => format!("{n} copies"),
        };
        let (id, summary) = if scales.is_some() {
            (
                "follows".to_owned(),
                format!(
                    "Version {} follows its callers while version {} is held, on {copies}",
                    of.id, older.id
                ),
            )
        } else if of.weight == weight {
            (
                format!("copies-{}", of.replicas),
                format!("Version {} gets another copy, and has {copies}", of.id),
            )
        } else {
            (
                format!("calls-{}", of.weight),
                format!(
                    "{} of 100 calls go to version {}, which has {copies}",
                    of.weight, of.id
                ),
            )
        };
        weight = of.weight;
        // A platform that was put back as it was makes a step twice.
        let is_there = |id: &str| steps.iter().any(|s: &Made| s.id.as_str() == id);
        let mut names = (2..).map(|n| format!("{id}-{n}"));
        let id = if is_there(&id) {
            names.find(|id| !is_there(id))?
        } else {
            id
        };
        let next = merged.get(n + 1).map_or(step.at, |next| next.at);
        let mut made = made(&id, summary, step.at, later(next, step.at))?;
        made.revision = Some(step.commit.clone());
        steps.push(made);
    }
    let hold = judgment.and_then(|of| of.step(now, ended));
    let held = hold.as_ref().map(|step| step.summary.clone());
    steps.extend(hold);
    let (reason, outcome) = match ended {
        Ended::Done { lacks, .. } => {
            let lacks = lacks.map_or_else(String::new, |lacks| format!(". {lacks}"));
            let summary = format!("Version {} goes, and {}{lacks}", older.id, frees(older));
            steps.push(made("away", summary, now, now)?);
            let judged = held.map_or_else(String::new, |held| format!(". {held}"));
            let reason = format!(
                "The file of {workload} asked for version {}, and it answers every call by now{judged}",
                newer.id
            );
            (reason, Outcome::Done)
        }
        Ended::Back(back) => {
            let why = back.says(&older.id, &newer.id);
            // What the last step came to: it was undone.
            if let (Back::Down(_) | Back::Worse(_), Some(last)) = (back, steps.last_mut())
                && last.id.as_str() != "proof"
            {
                last.result = Some(StepResult::Undone);
                if let Back::Down(why) = back {
                    last.checks.push(CheckRecord {
                        name: "answers".to_owned(),
                        result: CheckResult::Failed,
                        at: now,
                        evidence: format!("Version {} {why}", newer.id),
                    });
                }
            }
            let summary = format!(
                "Every call goes back to version {}, and version {} goes once it has ended the answers that it began",
                older.id, newer.id
            );
            steps.push(made("back", summary, now, now)?);
            (why, Outcome::Undone)
        }
    };
    let class = ChangeClass::WorkloadSameVersion;
    let authority = class.authority_class();
    let authority = authority.and_then(|c| from.charter.authority.get(&c).copied());
    let first = format!("{ENTRY}{}-{}-{}-{number}", model.team, model.name, newer.id);
    let mut names = std::iter::once(first.clone()).chain((2..).map(|n| format!("{first}-{n}")));
    let is_free = |id: &Id| {
        let key = (cluster.clone(), id.clone());
        !from.record.changelog.contains_key(&key)
    };
    let id = names.find_map(|id| match Id::new(id) {
        Ok(id) => is_free(&id).then_some(Some(id)),
        Err(_) => Some(None),
    })??;
    let opened = steps.iter().map(|s| s.started_at);
    let opened = opened.min_by_key(|at| at.as_jiff())?;
    Some((
        id,
        ChangelogEntry {
            kind: ChangelogKind::ChangelogEntry,
            version: Version::V1alpha1,
            summary: format!(
                "Move the callers of {} from version {} to version {}",
                workload, older.id, newer.id
            ),
            reason,
            class,
            undo: UndoKind::None,
            rule: Rule {
                field: "authority.workload-same-version".to_owned(),
                authority: authority.unwrap_or(Authority::Ask),
            },
            workloads: vec![workload],
            opened_at: opened,
            steps,
            approvals: Vec::new(),
            outcome: Some(outcome),
        },
    ))
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// Whether `version` of `model` gives its callers answers.
    pub(super) async fn is_up(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        version: &ModelVersion,
    ) -> Up {
        let name = version_name(model, version);
        // As many as it has at least: others come and go with its callers.
        let version = &ModelVersion {
            replicas: model.least_copies(version),
            ..version.clone()
        };
        let shown = match from.on.server(&model.team, &name, version.replicas).await {
            Ok(Server::Ready) => return Up::All,
            Ok(Server::Starting(shown)) => shown,
            Ok(Server::Refused(why)) | Err(why) => {
                self.say_once(format!("the server {name} could not be read: {why}"));
                return Up::Unknown;
            }
        };
        let of = Of {
            cluster: &self.cluster,
            charter: from.charter,
            model,
            version,
            shown: &shown,
            before: Before::default(),
            now: jiff::Timestamp::now(),
        };
        if of.answers() {
            return Up::All;
        }
        if shown.door.is_some() {
            return Up::Unknown;
        }
        let says = match of.read() {
            At::Gone => "its server is not on the cluster".to_owned(),
            At::Goes(says) | At::Failing(says) => says,
            At::Fails(fails) => {
                let ops = fails.ops.map(|ops| format!(". Ops {ops}"));
                format!("{}{}", fails.why, ops.unwrap_or_default())
            }
        };
        // That is said of a first start, which nobody waits for.
        let says = says.replace(&format!(". {NOBODY}"), "");
        if of.has_all() {
            Up::PastItsRouter(says)
        } else if of.answers_at_all() {
            Up::Some(says)
        } else {
            Up::No(says)
        }
    }

    /// `version` of `model` since its last proof: what is remembered of it is
    /// over once it is proven again.
    pub(super) fn since_its_proof(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        version: &ModelVersion,
    ) -> (String, Option<u32>) {
        let view = model.only(&version.id);
        let number = view.and_then(|v| recorded(from.record, &self.cluster, &v, version));
        (version.id.clone(), number)
    }

    /// The branch of the change that sends the callers of `model` back from
    /// `newer`, because of `back`. It is one for all of the switch, so that a
    /// person who closed it is not asked twice. Only the model's file has one of
    /// its own: that is the team's word, and says more than a change that was
    /// closed before.
    fn way_back(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        newer: &ModelVersion,
        back: Option<&Back>,
    ) -> String {
        let (id, number) = self.since_its_proof(from, model, newer);
        let of = match back {
            Some(Back::File) => "-file",
            _ => "",
        };
        let number = number.unwrap_or(1);
        format!("{BACK}{}-{id}-{number}{of}", model.workload())
    }

    /// What `older` lacks before the callers of `model` can go back to it, and
    /// that ops look. Any copy of it will do where `nobody` gets an answer now.
    /// One that lacks its router alone answers through the door.
    async fn lacks_to_go_back(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        older: &ModelVersion,
        nobody: bool,
    ) -> Option<String> {
        match self.is_up(from, model, older).await {
            Up::All | Up::PastItsRouter(_) => None,
            Up::Some(_) if nobody => None,
            Up::Some(says) | Up::No(says) => Some(with_ops(&says, model, older)),
            Up::Unknown => Some("the cluster does not say now what it is at".to_owned()),
        }
    }

    /// The steps by which the callers of `model` got where they are on the way
    /// to `newer`, as main's history has them, from the first. Nothing where
    /// that cannot be read.
    pub(super) async fn merged(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        newer: &ModelVersion,
    ) -> Option<Vec<Merged>> {
        let workload = model.workload();
        let key = short(&(&model.versions, self.since_its_proof(from, model, newer)));
        if let Some(merged) = self.placing.merged(&workload, &key) {
            return Some(merged);
        }
        let history = self.source.history().await.ok()?;
        let cluster = self.cluster.clone();
        let path = RecordPath::Platform { cluster }.to_string();
        // Each step is a merge, and none is left out: what else changed the
        // platform meanwhile has the same versions.
        let log = ["log", "--first-parent", "--format=%H %ct", &from.head.0];
        let log = tenir_githost::repo::run(&history, &[&log[..], &["--", &path]].concat()).ok()?;
        let mut merged: Vec<Merged> = Vec::new();
        for line in log.lines() {
            let (commit, at) = line.split_once(' ')?;
            let text = tenir_githost::repo::run(&history, &["show", &format!("{commit}:{path}")]);
            let platform: Option<Platform> =
                text.ok().and_then(|t| tenir_record::from_yaml(&t).ok());
            let mut models = platform.into_iter().flat_map(|p| p.models);
            let entry = models.find(|m| m.workload() == workload).filter(|m| {
                let last = m.versions.last();
                m.versions.len() == 2
                    && last.is_some_and(|v| v.id == newer.id && v.phase == ModelPhase::Serving)
            });
            let Some(entry) = entry else {
                break;
            };
            let at = jiff::Timestamp::from_second(at.parse().ok()?).ok()?;
            let (at, commit) = (Timestamp::from_jiff(at), commit.to_owned());
            match merged.last_mut() {
                Some(last) if last.entry.versions == entry.versions => {
                    (last.at, last.commit) = (at, commit);
                }
                _ => merged.push(Merged { at, commit, entry }),
            }
        }
        if merged.is_empty() {
            return None;
        }
        merged.reverse();
        self.placing.has_merged(&workload, key, merged.clone());
        Some(merged)
    }

    /// The hold of `older`, with what is known of `newer` by now.
    async fn judgment(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        (older, newer): (&ModelVersion, &ModelVersion),
        merged: &[Merged],
        now: Timestamp,
    ) -> Option<Judgment> {
        let leaving = |m: &&Merged| {
            let first = m.entry.versions.first();
            first.is_some_and(|v| v.phase == ModelPhase::Leaving)
        };
        let workload = model.workload();
        let since = merged.iter().rev().take_while(leaving).last();
        let since = since.map_or_else(
            || {
                // Main's history cannot be read: this keeper's own time counts.
                let of_it = short(&self.since_its_proof(from, model, older));
                let ago = self.placing.leaves(&workload, &of_it);
                let ago = jiff::SignedDuration::try_from(ago).unwrap_or_default();
                Timestamp::from_jiff(now.as_jiff() - ago)
            },
            |m| m.at,
        );
        let (before, after) = (model.only(&older.id)?, model.only(&newer.id)?);
        // It was proven with the copies that its first callers came to.
        let first = merged.first().and_then(|m| m.entry.versions.last());
        let first = u64::from(first.unwrap_or(newer).replicas.max(1));
        // One more may be there, or be about to come: that is not counted on.
        let has = u64::from(model.least_copies(newer));
        let proof = proof_of(from.record, &self.cluster, &after, newer);
        let carries = after.classes.iter().filter_map(|class| {
            let (_, _, proof) = proof.as_ref()?;
            let load = carried(proof, &class.name)?.saturating_mul(has);
            Some((class.name.clone(), load / first))
        });
        let hold = Hold {
            carries: carries.collect(),
            newer: after,
            open: super::proving::open_since(from.record, &self.cluster, &before, older),
            older: before,
            opened: merged.first().map_or(since, |m| m.at),
            since,
            lasts: self.holds_for,
            settles: self.ends_answers_within.min(self.holds_for / SETTLES_IN),
        };
        let address = prometheus(from.charter, from.platform);
        let on = address.and_then(|address| from.on.prometheus(&address));
        let asks = matches!(on, Some(Ok(_)));
        let (parts, blind) = match on {
            None => (Vec::new(), Some("there is no Prometheus".to_owned())),
            Some(Err(why)) => (Vec::new(), Some(why.to_string())),
            Some(Ok(prometheus)) => {
                let mut held = self.placing.takes_hold(&workload);
                let (parts, why) = held.look(&prometheus, &hold, now).await;
                let known = (parts.to_vec(), why.map(ToString::to_string));
                self.placing.keeps_hold(&workload, held);
                known
            }
        };
        Some(Judgment {
            hold,
            parts,
            blind,
            asks,
        })
    }

    /// What `newer` came to once it had callers: why they go back, or until when
    /// `older` is held, with the words of that. `file` is what the model is to
    /// be.
    pub(super) async fn after_the_switch(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        older: &ModelVersion,
        newer: &ModelVersion,
        file: &Workload,
        seen: &mut Seen,
    ) -> After {
        let (workload, now) = (model.workload(), crate::now());
        let merged = self.merged(from, model, newer).await.unwrap_or_default();
        let judgment = if older.phase == ModelPhase::Leaving {
            let of = (older, newer);
            self.judgment(from, model, of, &merged, now).await
        } else {
            None
        };
        let up = self.is_up(from, model, newer).await;
        let of_it = short(&self.since_its_proof(from, model, newer));
        let nobody = matches!(up, Up::No(_));
        let down = if nobody {
            Some(self.placing.is_down(&workload, &of_it, self.ticks_every))
        } else {
            self.placing.is_not_down(&workload, &of_it)
        };
        let lacks = match &up {
            // While it is held, what a missing copy costs the callers is judged.
            Up::Some(_) if judgment.is_none() => {
                let next = format!("{of_it}-{}", newer.replicas);
                Some(
                    self.placing
                        .lacks_a_copy(&workload, &next, self.ticks_every),
                )
            }
            Up::All | Up::PastItsRouter(_) | Up::Some(_) => {
                self.placing.has_its_copies(&workload);
                None
            }
            Up::No(_) | Up::Unknown => None,
        };
        let view = model.only(&newer.id);
        let is_asked_for = !super::beside::asks_for_another(model, older, file);
        let was_taken_back = view
            .as_ref()
            .is_some_and(|view| was_taken_back(from.record, &self.cluster, view, newer));
        let worse = judgment.as_ref().and_then(Judgment::worse);
        let comes_within = starts_within(from.charter, newer, self.copy_comes_within);
        let back = if is_asked_for {
            Some(Back::File)
        } else if was_taken_back {
            Some(Back::Again)
        } else if let Some(worse) = worse {
            Some(Back::Worse(worse))
        } else if down.is_some_and(|down| down >= self.comes_back_within) {
            let within = long(self.comes_back_within.as_secs());
            let now = match &up {
                Up::No(says) => format!(": {says}"),
                _ => ", and comes and goes".to_owned(),
            };
            Some(Back::Down(format!(
                "has answered nobody for {within} in all{now}"
            )))
        } else if let (Up::Some(says), Some(lacks)) = (&up, lacks)
            && lacks >= comes_within
        {
            let within = long(comes_within.as_secs());
            Some(Back::Down(format!(
                "has lacked one of its copies for {within}: {says}"
            )))
        } else {
            None
        };
        let closed = if back.is_some() || nobody {
            self.closed_way_back(from, model, newer, back.as_ref())
                .await
        } else {
            None
        };
        if let Some(back) = back.as_ref().filter(|_| closed.is_none()) {
            let of = (older, newer);
            let judgment = judgment.as_ref();
            self.sends_back(from, model, of, &merged, judgment, back, nobody, file, seen)
                .await;
            return After::GoesBack;
        }
        let left = down.map(|down| self.comes_back_within.saturating_sub(down));
        if let (Up::No(says), Some(left), None) = (&up, left, closed) {
            let left = long(left.as_secs().max(1));
            // While it is held, what the callers get is told of the new version,
            // so that nobody gets an answer is said already.
            let down = if judgment.is_some() {
                String::new()
            } else {
                format!(
                    "Its new version {} gives nobody an answer now: {says}. ",
                    newer.id
                )
            };
            let goes = match self.lacks_to_go_back(from, model, older, true).await {
                Some(lacks) => format!(
                    "Version {} is not up either, and Tenir sends every call back to it once it is, if that lasts {left} more: {lacks}",
                    older.id
                ),
                None if judgment.is_some() => format!(
                    "Version {} is still up beside version {}, and Tenir sends every call back to it if that lasts {left} more",
                    older.id, newer.id
                ),
                None => format!(
                    "Tenir sends every call back to version {} if that lasts {left} more",
                    older.id
                ),
            };
            return After::IsDown(format!("{down}{goes}"));
        }
        let lacks = match &up {
            Up::All | Up::Unknown => None,
            Up::PastItsRouter(says) => Some(format!(
                "Version {} answers without its router: {says}",
                newer.id
            )),
            Up::Some(says) => Some(format!(
                "Not every copy of version {} is up: {says}",
                newer.id
            )),
            Up::No(says) => Some(format!("Version {} answers nobody now: {says}", newer.id)),
        };
        // Why the callers were to go back, and that a person did not want that.
        let stays = closed.map(|number| {
            let why = back.map(|back| back.says(&older.id, &newer.id));
            let why = match (why, &lacks) {
                (Some(why), None) => why,
                (Some(why), Some(_)) => with_ops(&why, model, newer),
                (None, lacks) => with_ops(lacks.as_deref().unwrap_or_default(), model, newer),
            };
            format!(
                "{why}. #{number}, which sends every call back to version {}, was closed without a merge, so version {} stays",
                older.id, newer.id
            )
        });
        let Some(judgment) = judgment else {
            return match stays {
                Some(stays) if lacks.is_some() => After::IsDown(stays),
                stays => After::GoesOn(stays),
            };
        };
        let before = self.lacks_to_go_back(from, model, older, false).await;
        let holds = |then: String| After::Holds {
            then,
            lacks: before.clone(),
        };
        let until = judgment.hold.until();
        let over = passed(&until, &now);
        let is_over = until.as_jiff() <= now.as_jiff();
        if !is_over {
            let at = time(&until, &now);
            return holds(match stays {
                Some(stays) => {
                    format!("at {at}. {stays}. Until then someone can still open it again")
                }
                None => format!(
                    "at {at}, and sends the calls back to it before that if version {} does worse",
                    newer.id
                ),
            });
        }
        if judgment.is_to_come(over) {
            return holds(format!(
                "once it has judged the last calls of version {}",
                newer.id
            ));
        }
        if let Up::Unknown = up {
            return holds(format!(
                "once the cluster says that version {} answers",
                newer.id
            ));
        }
        let ended = Ended::Done {
            lacks: lacks.as_deref(),
            closed,
        };
        let of = (older, newer);
        let entry = entry(
            from,
            &self.cluster,
            model,
            of,
            &merged,
            Some(&judgment),
            &ended,
        );
        After::IsOver(entry.map(Box::new))
    }

    /// The number of the change that sends the callers of `model` back from
    /// `newer`, because of `back`, where a person closed it.
    async fn closed_way_back(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        newer: &ModelVersion,
        back: Option<&Back>,
    ) -> Option<u64> {
        let branch = self.way_back(from, model, newer, back);
        let branch = format!("{}{branch}", self.branch_prefix);
        match self.closed.branch(&self.host, &branch).await {
            Ok(Branch::Closed(found)) => Some(found.change.number),
            Ok(Branch::Free | Branch::Orphan | Branch::Merged(_) | Branch::Open(_)) => None,
            Err(why) => {
                self.say_once(format!("the branch {branch} could not be looked up: {why}"));
                None
            }
        }
    }

    /// Sends every caller of `model` back to `older`, because of `back`, once
    /// all copies of that one are ready, or any where `nobody` gets an answer from
    /// `newer`.
    #[allow(clippy::too_many_arguments)]
    async fn sends_back(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        (older, newer): (&ModelVersion, &ModelVersion),
        merged: &[Merged],
        judgment: Option<&Judgment>,
        back: &Back,
        nobody: bool,
        file: &Workload,
        seen: &mut Seen,
    ) {
        let (Some(entry_back), Some(view)) = (model.taken_back(), model.only(&newer.id)) else {
            return;
        };
        let (workload, cluster) = (model.workload(), &self.cluster);
        let number = recorded(from.record, cluster, &view, newer).unwrap_or(1);
        let says = back.says(&older.id, &newer.id);
        let mut lead = self.next_lead(
            model,
            self.way_back(from, model, newer, Some(back)),
            Step::SendsBack,
            says.clone(),
            Next::Later,
        );
        let lacks = self.lacks_to_go_back(from, model, older, nobody).await;
        if let Some(lacks) = lacks {
            seen.on_its_way.get_or_insert_with(|| workload.clone());
            let which = if nobody { "a copy" } else { "every copy" };
            let then = format!("once {which} of version {} is ready: {lacks}", older.id);
            seen.says(workload, lead.waits(cluster, &then));
            seen.leads.push(lead);
            return;
        }
        let tried = super::beside::as_it_was_tried(newer);
        let of = proven_of(&view, &tried, file).unwrap_or_default();
        let about = About {
            record: from.record,
            cluster,
            charter: from.charter,
            model: &view,
            version: newer,
            file,
            number,
            of: &of,
            serves: Some(&older.id),
        };
        let asked = back.asks().map(|ends| about.after(&ends, None));
        let asked = match asked.transpose() {
            Ok(asked) => asked,
            Err(why) => {
                self.say_once(format!(
                    "{} cannot be asked about {workload}: {why}",
                    model.team
                ));
                None
            }
        };
        lead.title = format!(
            "Send the callers of {workload} on {cluster} back to its version {}",
            older.id
        );
        let question = asked
            .as_ref()
            .map(|(id, asked)| format!("\n\n{}", asks(id, asked)));
        let scaled = model.scaling.as_ref();
        let scaled = scaled.map_or_else(String::new, |_| {
            format!(", and nothing scales version {} any more", newer.id)
        });
        lead.body = format!(
            "{says}. This sends every call of `{workload}` back to version {}, which answered them before. Version {} ends the answers that it has begun, and goes after that.\n\nOnly the weights and the phases of these two versions change{scaled}, so this does not wait behind other changes that are open.{}",
            older.id,
            newer.id,
            question.unwrap_or_default()
        );
        let why = format!("Version {} answers the model's callers again.", older.id);
        lead.decisions = withdrawn_of_promises(from.record, cluster, &workload, &newer.id, &why);
        lead.decisions.extend(asked);
        let of = (older, newer);
        let ended = Ended::Back(back);
        lead.entry = entry(from, cluster, model, of, merged, judgment, &ended);
        lead.next = Self::with_entry(from.platform, entry_back);
        self.leads_to(lead, seen);
    }
}

/// How long `version` may lack a copy that comes up, where a start has `start`.
fn starts_within(charter: &Charter, version: &ModelVersion, start: Duration) -> Duration {
    if version.source.is_a_volume() || charter.fetches(&version.source) {
        start
    } else {
        // The files come to each copy first.
        start + Duration::from_secs(FETCH_DEADLINE_SECONDS)
    }
}

/// What a newer version with callers leads to.
pub(super) enum After {
    /// Its callers go back, and what the model leads to says so.
    GoesBack,
    /// It answers nobody now, and what the status says of that.
    IsDown(String),
    /// The older version is held, until when it is: `at 15:04 UTC`, and what it
    /// lacks for the callers to go back to it.
    Holds { then: String, lacks: Option<String> },
    /// The hold is over, with the entry of the switch.
    IsOver(Option<Box<(Id, ChangelogEntry)>>),
    /// Not every caller is there yet. Why they go on although something says that
    /// they go back, where a person did not want that.
    GoesOn(Option<String>),
}

/// Whether the callers of `workload` are at a version while the one before it is
/// held: Tenir asks its team nothing about a promise then, since a version that
/// misses one goes by itself.
pub(super) fn is_held(platform: &Platform, workload: &WorkloadRef) -> bool {
    let mut models = platform.models.iter();
    let model = models.find(|m| m.workload() == *workload);
    model.is_some_and(|m| {
        let first = m.versions.first();
        first.is_some_and(|v| v.phase == ModelPhase::Leaving) && m.taken_back().is_some()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::live::{Hole, Pods};

    /// What tells nothing says why, and only a read that failed is Prometheus's.
    #[test]
    fn what_could_not_be_judged_says_why() {
        let at = |text: &str| Timestamp::parse(text).unwrap();
        let hole = Hole {
            of: Pods::Routers,
            from: at("2026-12-24T13:10:00Z"),
            to: at("2026-12-24T13:20:00Z"),
        };
        let missed = Verdict::Missed(vec![Target::First]);
        let all = [
            (None, 0, Stood::Yes),
            (Some(Verdict::TooFew), 40, Stood::Yes),
            (
                Some(Verdict::TooClose(vec![Target::First])),
                400,
                Stood::Yes,
            ),
            (Some(Verdict::BrokeOff(21)), 400, Stood::Yes),
            (Some(Verdict::Left(37)), 400, Stood::Yes),
            (Some(Verdict::Past(60)), 400, Stood::Yes),
            (Some(Verdict::Unseen(hole)), 400, Stood::Yes),
            (Some(Verdict::Unseen(hole)), 400, Stood::No),
            (Some(missed.clone()), 400, Stood::No),
            (Some(missed), 400, Stood::Unknown),
        ];
        let said = all.map(|(verdict, calls, stood)| says_nothing(verdict.as_ref(), calls, stood));
        let went = "a pod of the model went away or started again";
        assert_eq!(
            said,
            [
                "it had no calls",
                "it had 40 calls, and it takes 100 to tell",
                "what its calls got is too close to what is promised",
                "the answers that ended were what it is promised, and up to 21 broke off, and nothing tells why",
                "the answers that ended were what it is promised, and 37 callers left before theirs did",
                "up to 60 calls went past a router that did not answer, and nobody counted how they did",
                "Prometheus lacks some of the numbers, from 13:10 to 13:20 UTC on 2026-12-24",
                went,
                went,
                "calls were late or failed, and Tenir cannot tell whether that was the model or a pod of it that went away",
            ]
        );
    }
}
