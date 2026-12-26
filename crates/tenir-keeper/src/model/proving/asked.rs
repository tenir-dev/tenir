// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What Tenir asks about the proof of a version, and what the record says of
//! the answer.
//!
//! - `decisions/proof-<team>-<model>-<version>-<n>.yaml`: the version missed
//!   what the model promises, which its team decides about, or its proof had no
//!   result, which is Tenir's own trouble and so ops'. The change that opens it
//!   stops the server, and holds the entry of the proof `<n>`. A version that no
//!   proof can send its calls to is stopped with such a question to its team
//!   too, and has no entry. A version that was tried beside one that serves is
//!   its team's to decide about in each case: it goes, and what serves stays.
//!   The callers that are taken back from a version, which passed that proof,
//!   leave the same question.
//! - `decisions/proof-hours-<team>-<model>-<version>-<n>.yaml`: the proof `<n>`
//!   has no room in the week's GPU time. Ops are asked once for each proof. When
//!   that question was withdrawn, as when the model was placed anew, the next
//!   one ends with `-2`, and so on.
//!
//! The first one's cause holds hashes of what was proven and of what the
//! model's file set for its server. So a file that changes either starts the
//! model anew, and nothing else does.

use tenir_packs::render::model_proof::load::Unsendable;
use tenir_record::changelog::{ChangelogEntry, CheckRecord, CheckResult, Outcome, StepResult};
use tenir_record::charter::Charter;
use tenir_record::decision::{Crew, Decision, DecisionKind, DecisionOption, Withdrawn};
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::workload::Workload;
use tenir_record::{Id, Name, Snapshot, Version};

use super::super::place::{proven_of, short};
use super::super::proof::entry_id;
use super::super::stopped::set_by;
use super::week::{Room, gpu_hours};

/// The options of the decisions.
const RETRY: &str = "retry";
const LEAVE: &str = "leave";
const SPEND: &str = "spend";
const WAIT: &str = "wait";

fn cause(model: &PlacedModel, version: &ModelVersion) -> String {
    format!("proof/{}/{}/{}/", model.team, model.name, version.id)
}

fn hours_cause(model: &PlacedModel, version: &ModelVersion, number: u32) -> String {
    format!(
        "proof-hours/{}/{}/{}/{number}",
        model.team, model.name, version.id
    )
}

/// The number of the last proof of `version` that the record has, or none: by
/// its entry, or by the question after one that could not be made. Two models can share the start of such an id, and then one passes over the
/// numbers of the other.
pub(in crate::model) fn recorded(
    record: &Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> Option<u32> {
    let entry = last(record, cluster, model, version, |_| true).map(|(number, _)| number);
    let asked = questions(record, cluster, model, version);
    entry.max(asked.map(|(number, _, _)| number).max())
}

/// What was asked after the proofs of `version`, each with its number.
fn questions<'a>(
    record: &'a Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> impl Iterator<Item = (u32, &'a Id, &'a Decision)> {
    let of = cause(model, version);
    let here = move |d: &Decision| d.cluster == *cluster;
    record.decisions.iter().filter_map(move |(id, decision)| {
        let number = decision.cause.strip_prefix(&of)?.split('/').next()?;
        here(decision).then_some((number.parse().ok()?, id, decision))
    })
}

/// The last entry of a proof of `version` that `counts`, with its number.
fn last<'a>(
    record: &'a Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
    counts: impl Fn(&ChangelogEntry) -> bool,
) -> Option<(u32, &'a ChangelogEntry)> {
    let first = entry_id(model, version, 1).ok()?;
    let stem = first.as_str().strip_suffix('1')?;
    let entries = record.changelog.iter();
    entries
        .filter(|((of, _), entry)| of == cluster && counts(entry))
        .filter_map(|((_, id), entry)| Some((id.as_str().strip_prefix(stem)?.parse().ok()?, entry)))
        .max_by_key(|(number, _)| *number)
}

/// The entry of the last proof of `version`.
fn last_proof<'a>(
    record: &'a Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> Option<(u32, &'a ChangelogEntry)> {
    let of = model.workload();
    last(record, cluster, model, version, |entry| {
        entry.workloads.contains(&of)
    })
}

/// When the proof was over that let the callers of `version` in.
pub(in crate::model) fn proven_at(
    record: &Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> Option<Timestamp> {
    let (_, entry) = last_proof(record, cluster, model, version)?;
    let finished = entry.steps.iter().filter_map(|s| s.finished_at);
    finished.max_by_key(|at| at.as_jiff())
}

/// The entry of the last proof of `version`, with its number and its id.
pub(in crate::model) fn proof_of<'a>(
    record: &'a Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> Option<(u32, Id, &'a ChangelogEntry)> {
    let (number, entry) = last_proof(record, cluster, model, version)?;
    Some((number, entry_id(model, version, number).ok()?, entry))
}

/// Whether the callers of `version`, which has them again, were taken back from
/// it since its last proof, and its team did not say that it is tried again.
pub(in crate::model) fn was_taken_back(
    record: &Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> bool {
    let asked = questions(record, cluster, model, version).max_by_key(|(number, ..)| *number);
    let proven = last_proof(record, cluster, model, version).map(|(number, _)| number);
    asked.is_some_and(|(number, id, asked)| {
        let left = Left {
            asked: Some((id, asked)),
        };
        !left.goes_on() && proven.is_none_or(|proven| number >= proven)
    })
}

/// What the entry of the proof says that let the callers of `version` in: which
/// classes it did not prove, and which it judged by few requests.
pub(super) fn proven_by(
    record: &Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> Option<String> {
    let (_, entry) = last_proof(record, cluster, model, version)?;
    if entry.outcome != Some(Outcome::Done) {
        return None;
    }
    let passed = |s: &&tenir_record::changelog::Step| s.result == Some(StepResult::Passed);
    let few = entry
        .steps
        .iter()
        .filter(passed)
        .map(|s| s.summary.as_str());
    let few = few.filter(|s| s.contains(", judged on "));
    let said: Vec<&str> = [entry.reason.as_str()].into_iter().chain(few).collect();
    Some(said.join(". "))
}

/// Why the server of a version is stopped after its proof.
#[derive(Debug, Clone, Copy)]
pub(in crate::model) struct Left<'a> {
    /// What was asked, unless a person took the question away.
    pub asked: Option<(&'a Id, &'a Decision)>,
}

/// What the record says of the proof after which the server of `version` was
/// stopped, or nothing when it was stopped since it did not come up.
pub(in crate::model) fn left<'a>(
    record: &'a Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> Option<Left<'a>> {
    let here = || {
        record
            .decisions
            .iter()
            .filter(|(_, d)| d.cluster == *cluster)
    };
    let start = format!("start/{}/{}/{}/", model.team, model.name, version.id);
    let starts = here().filter(|(_, d)| d.cause.starts_with(&start));
    let start = starts.map(|(_, d)| d.opened_at.as_jiff()).max();
    let is_later = |at: Timestamp| start.is_none_or(|start| at.as_jiff() > start);
    let asked = questions(record, cluster, model, version);
    if let Some((_, id, asked)) = asked.max_by_key(|(number, _, _)| *number) {
        let asked = is_later(asked.opened_at).then_some((id, asked));
        return asked.map(|asked| Left { asked: Some(asked) });
    }
    let (_, entry) = last_proof(record, cluster, model, version)?;
    let finished = entry.steps.iter().filter_map(|s| s.finished_at);
    let finished = finished.max_by_key(|at| at.as_jiff())?;
    is_later(finished).then_some(Left { asked: None })
}

impl Left<'_> {
    /// Whether `file` sets something else than when the version was proven.
    /// Nothing when no decision tells.
    pub(in crate::model) fn has_moved(
        &self,
        model: &PlacedModel,
        version: &ModelVersion,
        file: &Workload,
    ) -> Option<bool> {
        let (_, asked) = self.asked?;
        let mut parts = asked.cause.rsplit('/');
        let (of, set) = (parts.next()?, parts.next()?);
        let now = proven_of(model, version, file);
        Some(set != set_by(file) || now.as_deref().map(hash) != Some(of))
    }

    /// Whether the version is proven again as it is.
    pub(in crate::model) fn goes_on(&self) -> bool {
        self.asked.is_none_or(|(_, asked)| {
            let answer = asked.answer.as_ref().map(|a| a.option.as_str());
            !asked.is_open() && answer != Some(LEAVE)
        })
    }

    /// What the status says, after `placed on <cluster>: `.
    pub(in crate::model) fn words(&self, model: &PlacedModel) -> String {
        let Some((id, asked)) = self.asked.filter(|_| !self.goes_on()) else {
            return "its server was stopped after its proof, and Tenir starts it again and proves it once more".to_owned();
        };
        let who = &asked.owner;
        let who = match who {
            Crew::Ops => "ops".to_owned(),
            Crew::Team(team) => team.to_string(),
        };
        let mut stopped = "its server is stopped".to_owned();
        if !asked.is_open() {
            stopped.push_str(&format!(", as {who} decided"));
        }
        stopped.push_str(", and holds no GPU");
        if let Some(version) = model.versions.first() {
            let count = version.gpu.count * version.replicas.max(1);
            let counts = if count == 1 { "counts" } else { "count" };
            stopped.push_str(&format!(
                ", though {count} `{}` still {counts} in the share of {}, so that it can come back",
                version.gpu.kind, model.team
            ));
        }
        if asked.is_open() {
            let asks = if asked.owner == Crew::Ops {
                "Ops answer".to_owned()
            } else {
                format!("Or {who} answers")
            };
            return format!(
                "{stopped}. {} {asks} with `tenir decide {id} {RETRY}`, which tries it again as it is, or `tenir decide {id} {LEAVE}`",
                asked.question
            );
        }
        format!(
            "{stopped}. Tenir proves it again once {} changes the source, the classes or the GPUs in `workloads/{}/workload.yaml`, or once someone removes `decisions/{id}.yaml`",
            model.team,
            model.workload()
        )
    }
}

/// The start of a digest, which is enough to tell two apart.
fn hash(digest: &str) -> &str {
    let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
    hex.get(..16).unwrap_or(hex)
}

/// An id that starts with `first` and that no decision about something else
/// has.
pub(in crate::model) fn id_of(
    record: &Snapshot,
    cluster: &Name,
    first: &str,
    cause: &str,
) -> Result<Id, String> {
    let id = Id::new(first.to_owned()).map_err(|e| e.to_string())?;
    let mine = |d: &Decision| d.cluster == *cluster && d.cause == cause;
    if record.decisions.get(&id).is_none_or(mine) {
        return Ok(id);
    }
    let whose = short(&(cluster, cause));
    Id::new(format!("{first}-{}", &whose[..8])).map_err(|e| e.to_string())
}

pub(in crate::model) fn option(
    id: &str,
    summary: &str,
    cost: String,
) -> Result<DecisionOption, String> {
    Ok(DecisionOption {
        id: Name::new(id).map_err(|e| e.to_string())?,
        summary: summary.to_owned(),
        cost,
    })
}

/// How a proof ended that lets nobody in, or what a version did after one that
/// let its callers in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::model) enum Ends {
    /// A class missed its promise.
    Missed,
    /// Its Jobs had no result, and why the last one had none.
    Untold(String),
    /// No Job can send the calls of a class.
    Never(Unsendable),
    /// It did not keep with its callers on it what the version before it kept,
    /// with the numbers of both.
    DidWorse(String),
    /// It answered its callers no more, and why.
    WentDown(String),
}

/// Which proof a question is about.
#[derive(Debug, Clone, Copy)]
pub(in crate::model) struct About<'a> {
    pub record: &'a Snapshot,
    pub cluster: &'a Name,
    pub charter: &'a Charter,
    pub model: &'a PlacedModel,
    pub version: &'a ModelVersion,
    pub file: &'a Workload,
    pub number: u32,
    /// The digest of what was proven.
    pub of: &'a str,
    /// The version that serves, where this one was tried beside it.
    pub serves: Option<&'a str>,
}

impl About<'_> {
    fn gpus(&self) -> String {
        let count = self.version.gpu.count * self.version.replicas.max(1);
        format!("{count} `{}`", self.version.gpu.kind)
    }

    fn decision(
        &self,
        owner: Crew,
        cause: String,
        question: String,
        options: Vec<DecisionOption>,
        fallback: String,
    ) -> Decision {
        Decision {
            kind: DecisionKind::Decision,
            version: Version::V1alpha1,
            cluster: self.cluster.clone(),
            owner,
            cause,
            about: Some(self.model.workload()),
            question,
            options,
            fallback,
            opened_at: crate::now(),
            answer: None,
            withdrawn: None,
        }
    }

    /// The question that comes with the end of the server: to the team after a
    /// miss, or where none can be made, and to ops after a proof without a
    /// result. `entry` is of the proof that was made.
    pub(in crate::model) fn after(
        &self,
        ends: &Ends,
        entry: Option<&ChangelogEntry>,
    ) -> Result<(Id, Decision), String> {
        let (model, version) = (self.model, self.version);
        let (team, name) = (&model.team, &model.name);
        let gpus = self.gpus();
        let id = &version.id;
        let on = self
            .serves
            .map(|serves| format!("its version {serves} serves on"));
        let (owner, question, again) = match (ends, &on) {
            (Ends::Missed, Some(on)) => (
                Crew::Team(team.clone()),
                format!(
                    "The new version {id} of {name} misses what it promises, so {on}: {}. {}",
                    entry.map(missed).unwrap_or_default(),
                    self.ways()
                ),
                "Try it beside the one that serves again, with the same promise.",
            ),
            (Ends::Untold(why), Some(on)) => (
                Crew::Team(team.clone()),
                format!(
                    "Tenir could not measure the new version {id} of {name}, so {on}. That is Tenir's own trouble and not the version's: {why}. {team} asks ops to look at it. {}",
                    super::super::beside::takes_it_back(model)
                ),
                "Try it beside the one that serves again, once ops have looked at that.",
            ),
            (Ends::Never(never), Some(on)) => (
                Crew::Team(team.clone()),
                format!(
                    "The new version {id} of {name} can never be proven as the model's file is, so {on}: {}. In `workloads/{}/workload.yaml`, {}, and Tenir tries it by itself. {}",
                    never.why,
                    model.workload(),
                    never.change,
                    super::super::beside::takes_it_back(model)
                ),
                "Try it again, once a release of Tenir can send such calls.",
            ),
            (Ends::DidWorse(numbers), _) => (
                Crew::Team(team.clone()),
                format!(
                    "The new version {id} of {name} passed its proof, and then did not keep with the callers on it what the version before it kept, so they are back at version {}. {numbers}. {}",
                    self.serves.unwrap_or_default(),
                    self.ways()
                ),
                "Prove it beside the one that serves again, with the same promise, and let the callers move to it.",
            ),
            (Ends::WentDown(why), _) => (
                Crew::Team(team.clone()),
                format!(
                    "The new version {id} of {name} passed its proof, and then it {why}. So the callers are back at version {}. {}",
                    self.serves.unwrap_or_default(),
                    super::super::beside::takes_it_back(model)
                ),
                "Prove it beside the one that serves again, and let the callers move to it.",
            ),
            (Ends::Missed, None) => (
                Crew::Team(team.clone()),
                format!(
                    "{name} misses what it promises, so nobody may call it: {}. {}",
                    entry.map(missed).unwrap_or_default(),
                    self.ways()
                ),
                "Start its server and prove it again, with the same promise.",
            ),
            (Ends::Untold(why), None) => (
                Crew::Ops,
                format!(
                    "Tenir could not measure {name} of {team}, and that is its own trouble and not the model's: {why}. The model is not open to its callers."
                ),
                "Start its server and prove it again, once ops have looked at that.",
            ),
            (Ends::Never(never), None) => {
                let folder = format!("workloads/{}/", model.workload());
                (
                    Crew::Team(team.clone()),
                    format!(
                        "{name} can never be proven as its file is, so nobody may call it: {}. In `{folder}workload.yaml`, {}, and Tenir proves the model by itself. Or remove `{folder}`, and Tenir takes the model off.",
                        never.why, never.change
                    ),
                    "Start its server again, once a release of Tenir can send such calls.",
                )
            }
        };
        let likely = match ends {
            Ends::Missed | Ends::DidWorse(_) => "and most likely ends the same way.",
            Ends::Untold(_) | Ends::WentDown(_) => {
                "and ends the same way while the cause is there."
            }
            Ends::Never(_) => "and ends the same way before that.",
        };
        let stays = if self.charter.fetches(&version.source) {
            ", and what was fetched of it stays"
        } else {
            ""
        };
        let options = vec![
            option(
                RETRY,
                again,
                format!("It takes {gpus} again for as long as that takes, {likely}"),
            )?,
            match self.serves {
                Some(_) => super::super::beside::leaves_it_out(LEAVE)?,
                None => option(
                    LEAVE,
                    "Leave its server stopped.",
                    format!("Nobody can call the model. Its file stays accepted{stays}."),
                )?,
            },
        ];
        let number = self.number;
        let first = format!("proof-{team}-{name}-{}-{number}", version.id);
        let cause = format!(
            "{}{number}/{}/{}",
            cause(model, version),
            set_by(self.file),
            hash(self.of)
        );
        let id = id_of(self.record, self.cluster, &first, &cause)?;
        let fallback = match self.serves {
            Some(serves) => super::super::beside::serves_on(name, serves),
            None => format!("The server of {name} stays stopped and holds no GPU."),
        };
        let asked = self.decision(owner, cause, question, options, fallback);
        Ok((id, asked))
    }

    /// What the team can do about a miss.
    fn ways(&self) -> String {
        let (team, kind) = (&self.model.team, &self.version.gpu.kind);
        let memory = |gpu: &Name| self.charter.gpus.get(gpu).map(|gpu| &gpu.memory);
        let share = self.charter.team_allocation(team);
        let others = share.iter().flat_map(|share| &share.gpus);
        let larger: Vec<String> = others
            .filter(|(gpu, count)| **count > 0 && memory(gpu) > memory(kind))
            .map(|(gpu, _)| format!("`{gpu}`"))
            .collect();
        let larger = if larger.is_empty() {
            format!(
                "asks ops for a larger GPU than `{kind}`, and names that one in `allocation.gpus` instead"
            )
        } else {
            format!(
                "names the larger GPU {} in `allocation.gpus` instead of `{kind}`",
                larger.join(" or ")
            )
        };
        let folder = format!("workloads/{}/", self.model.workload());
        if self.serves.is_some() {
            return format!(
                "{team} chooses how it goes on. It changes the promise of a class or the shape of its calls in `{folder}workload.yaml`, or it {larger}. Either way Tenir tries that beside the one that serves, by itself. {}",
                super::super::beside::takes_it_back(self.model)
            );
        }
        format!(
            "{team} chooses how it goes on. It changes the promise of a class or the shape of its calls in `{folder}workload.yaml`, or it {larger}. Either way Tenir proves the model again by itself. Or it removes `{folder}`, and Tenir takes the model off."
        )
    }

    /// The question of ops for GPU time beyond the week's limit. `whole` is
    /// what is left of the proof, in seconds of GPU time.
    pub(super) fn hours(&self, room: &Room, whole: u64) -> Result<(Id, Decision), String> {
        let (team, name) = (&self.model.team, &self.model.name);
        let options = vec![
            option(
                SPEND,
                "Prove it now, beyond the week's limit.",
                format!(
                    "About {}, for all that is left of this proof.",
                    gpu_hours(whole)
                ),
            )?,
            option(
                WAIT,
                "Wait until the week has room.",
                match self.serves {
                    Some(serves) => format!(
                        "Version {serves} serves on until then, and the new one holds {} meanwhile. {}",
                        self.gpus(),
                        room.when(team)
                    ),
                    None => format!(
                        "Nobody can call the model until then, and its server holds {} meanwhile. {}",
                        self.gpus(),
                        room.when(team)
                    ),
                },
            )?,
        ];
        let number = self.number;
        let mut first = format!("proof-hours-{team}-{name}-{}-{number}", self.version.id);
        let mut cause = hours_cause(self.model, self.version, number);
        let asked = asked_hours(self.record, self.cluster, &cause);
        if let Some((times, _, _)) = asked {
            first.push_str(&format!("-{}", times + 1));
            cause.push_str(&format!("/{}", times + 1));
        }
        let id = id_of(self.record, self.cluster, &first, &cause)?;
        let asked = self.decision(
            Crew::Ops,
            cause,
            format!(
                "The proof of {name} has no room in the week's GPU time of {team}: {}. May it run beyond that?",
                room.words(team)
            ),
            options,
            format!("The proof of {name} waits until the week has room for it."),
        );
        Ok((id, asked))
    }
}

/// Which class missed what, by how much and at what load, as the entry of the
/// proof says it.
fn missed(entry: &ChangelogEntry) -> String {
    let failed = |result: CheckResult| result == CheckResult::Failed;
    let steps = entry.steps.iter().filter_map(|step| {
        let checks = step.checks.iter().filter(|c| failed(c.result));
        let at: Vec<&str> = checks.map(|c| c.evidence.as_str()).collect();
        (!at.is_empty()).then(|| format!("{}. That was at {}", step.summary, at.join(", and at ")))
    });
    steps.collect::<Vec<_>>().join(". ")
}

/// Which class missed what and by how much, for the status.
pub(super) fn misses(entry: &ChangelogEntry) -> String {
    let failed = |c: &CheckRecord| c.result == CheckResult::Failed;
    let steps = entry.steps.iter();
    let steps = steps.filter(|step| step.checks.iter().any(failed));
    let said: Vec<&str> = steps.map(|step| step.summary.as_str()).collect();
    said.join(". ")
}

/// What ops said about the GPU time of the proof `number`.
#[derive(Debug, Clone, Copy)]
pub(super) enum Hours<'a> {
    /// They were not asked.
    Unasked,
    /// They were, and have not said yet.
    Asked(&'a Id, Timestamp),
    /// It waits for room in the week, since they said so.
    Waits(Timestamp),
    /// It may go beyond the limit.
    Spend,
}

/// The last question with `cause`, and how often it was asked by then.
fn asked_hours<'a>(
    record: &'a Snapshot,
    cluster: &Name,
    cause: &str,
) -> Option<(u32, &'a Id, &'a Decision)> {
    let asked = record.decisions.iter().filter_map(|(id, d)| {
        let times = match d.cause.strip_prefix(cause)? {
            "" => 1,
            again => again.strip_prefix('/')?.parse().ok()?,
        };
        (d.cluster == *cluster).then_some((times, id, d))
    });
    asked.max_by_key(|(times, _, _)| *times)
}

pub(super) fn about_hours<'a>(
    record: &'a Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
    number: u32,
) -> Hours<'a> {
    let cause = hours_cause(model, version, number);
    // One that was withdrawn is over, and the next is asked.
    let asked = asked_hours(record, cluster, &cause).filter(|(_, _, d)| d.withdrawn.is_none());
    let Some((_, id, asked)) = asked else {
        return Hours::Unasked;
    };
    match &asked.answer {
        Some(answer) if answer.option.as_str() == SPEND => Hours::Spend,
        Some(answer) => Hours::Waits(answer.at),
        None => Hours::Asked(id, asked.opened_at),
    }
}

/// How ops let a proof go beyond the limit.
pub(super) fn spends(id: &Id) -> String {
    format!("`tenir decide {id} {SPEND}`")
}

/// The open questions about the proofs of `workload`, withdrawn because of
/// `why`.
pub(in crate::model) fn withdrawn_of_proofs(
    record: &Snapshot,
    cluster: &Name,
    workload: &WorkloadRef,
    why: &str,
) -> Vec<(Id, Decision)> {
    let of = ["proof", "proof-hours"].map(|kind| format!("{kind}/{workload}/"));
    withdrawn_of(record, cluster, &of, why)
}

/// The open questions about the promises of `version`, which serves no longer.
pub(in crate::model) fn withdrawn_of_promises(
    record: &Snapshot,
    cluster: &Name,
    workload: &WorkloadRef,
    version: &str,
    why: &str,
) -> Vec<(Id, Decision)> {
    let of = [format!("promise/{workload}/{version}/")];
    withdrawn_of(record, cluster, &of, why)
}

/// The open questions about the proofs, the promises and the copies of
/// `workload`, and about GPUs for a version of it, withdrawn because of `why`.
pub(super) fn withdrawn(
    record: &Snapshot,
    cluster: &Name,
    workload: &WorkloadRef,
    why: &str,
) -> Vec<(Id, Decision)> {
    let of = ["proof", "proof-hours", "promise", "gpus", "scaling"];
    let of = of.map(|kind| format!("{kind}/{workload}/"));
    withdrawn_of(record, cluster, &of, why)
}

/// The open questions whose cause starts with one of `of`, withdrawn because
/// of `why`.
pub(in crate::model) fn withdrawn_of(
    record: &Snapshot,
    cluster: &Name,
    of: &[String],
    why: &str,
) -> Vec<(Id, Decision)> {
    let open = record.decisions.iter().filter(|(_, d)| {
        let about = of.iter().any(|of| d.cause.starts_with(of));
        about && d.is_open() && d.cluster == *cluster
    });
    open.map(|(id, d)| {
        let withdrawn = Some(Withdrawn {
            at: crate::now(),
            why: why.to_owned(),
        });
        let d = d.clone();
        (id.clone(), Decision { withdrawn, ..d })
    })
    .collect()
}
