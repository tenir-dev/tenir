// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Another version of a model that serves: it is tried beside the one that
//! does, and the callers move to it once it is proven.
//!
//! 1. The model's file asks for another version. Tenir places it beside the
//!    one that serves, which nothing of that touches. Where the team's share
//!    has no GPU left for both, ops are asked once.
//! 2. It is fetched, started and proven as every version is
//!    ([`super::proving`]), in a view of its model as if it were the only one
//!    ([`views`]).
//! 3. When it misses, has no result or never comes up, it goes, and its team
//!    is asked once. The record holds nothing more of it then, so what was
//!    asked says why it is not tried again.
//! 4. When it passes, the callers move to it one step at a time. Which step is
//!    next is the record's to say ([`PlacedModel::next_step`]), and whether the
//!    cluster is ready for it is said here. A file that changes meanwhile
//!    waits until all of them are there.
//! 5. The older version is held for a while after that, and the callers go back
//!    to it where the new one does worse ([`super::held`]).
//!
//! All of it is worked out on each tick from the record and the cluster. The
//! keeper's memory has two things alone: since when a version gets no new call,
//! and since when one that has callers answers nobody. One that starts again
//! waits for those times once more.

use std::collections::BTreeMap;
use std::time::Duration;

use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::GitHost;
use tenir_packs::render::model_door::version_name;
use tenir_record::decision::{Crew, Decision, DecisionKind, DecisionOption};
use tenir_record::model::{
    ModelGpu, ModelPhase, ModelVersion, PlacedModel, Router, Step as SwitchStep,
};
use tenir_record::platform::Platform;
use tenir_record::snapshot::WorkloadDir;
use tenir_record::values::{ModelSource, Quantity, WorkloadRef};
use tenir_record::workload::Workload;
use tenir_record::{Id, Name, Snapshot, Version};

use super::declared::is_accepted;
use super::fetching::Files;
use super::held::{After, frees, holds};
use super::on_cluster::Server;
use super::place::{ASK, Leads, Next, Seen, Step, Stops, as_accepted, short};
use super::proving::{
    From, asks, id_of, left, option, withdrawn_of, withdrawn_of_promises, withdrawn_of_proofs,
};
use super::server::{At, Before, Of};
use super::size::Choice;
use super::stopped::{self, Answer};
use crate::execute::Checker;
use crate::{Keeper, RecordSource};

/// The kinds of the changes that try a version, or take it away, and of those
/// that move the callers.
pub(super) const TRY: &str = "try-model/";
pub(super) const SWITCH: &str = "switch-model/";

/// What the status says first of a model whose file asks for another version,
/// and of one whose file does so no more.
const ASKS: &str = "Its file asks for another version by now";
const NO_LONGER: &str = "Its file no longer asks for the new version";

/// The options of the question for GPUs.
const ALLOCATE: &str = "allocate";
const WAIT: &str = "wait";

/// Each version of the platform's models as if it were its model's only one.
pub(super) fn views(platform: &Platform) -> Vec<PlacedModel> {
    let of = |model: &PlacedModel| -> Vec<PlacedModel> {
        if model.versions.len() < 2 {
            return vec![model.clone()];
        }
        let versions = model.versions.iter();
        versions.filter_map(|v| model.only(&v.id)).collect()
    };
    platform.models.iter().flat_map(of).collect()
}

/// The version of `workload` that serves, while another is tried beside it.
pub(super) fn serves_beside<'a>(platform: &'a Platform, workload: &WorkloadRef) -> Option<&'a str> {
    let mut models = platform.models.iter();
    let model = models.find(|m| m.workload() == *workload)?;
    model.tried()?;
    Some(model.answering()?.id.as_str())
}

/// `dir` as a version beside the one that serves is made and proven by it. Its
/// callers and its name are the ones that `model` has: the callers follow the
/// file in a change of their own, and the name does not while calls send it.
pub(super) fn as_it_serves(model: &PlacedModel, dir: &WorkloadDir) -> WorkloadDir {
    let mut dir = dir.clone();
    if let Some(of) = &mut dir.workload.model {
        of.name = Some(model.served_name.clone());
        of.callers.clone_from(&model.callers);
    }
    dir
}

/// A version with the settings that a model of `source` starts with, on the
/// GPUs of `choice`.
pub(super) fn settings(source: &ModelSource, choice: &Choice) -> ModelVersion {
    let mut version = ModelVersion {
        id: String::new(),
        source: source.clone(),
        gpu: ModelGpu {
            kind: choice.gpu.clone(),
            count: choice.fit.gpus,
        },
        max_model_len: u32::try_from(choice.fit.max_model_len).unwrap_or(u32::MAX),
        router: Router::Blind,
        cpu_tier: None,
        kv_cache: None,
        mtp: None,
        classes: None,
        replicas: 1,
        weight: 0,
        phase: ModelPhase::Proving,
    };
    version.id = version.computed_id();
    version
}

/// `version` as it was when it was tried, which is with one copy. How many run
/// counts in what a proof is of, and one that callers came to has more: whether
/// its team was asked about it is found by what was tried.
pub(super) fn as_it_was_tried(version: &ModelVersion) -> ModelVersion {
    ModelVersion {
        replicas: 1,
        ..version.clone()
    }
}

/// What the card of a change to an accepted model says of the time until it
/// is there.
#[derive(Debug, Default)]
pub struct Meanwhile {
    /// A line for each thing.
    pub lines: Vec<String>,
    /// Nothing of the change is to be proven.
    pub proves_nothing: bool,
}

/// The same for one change. `placed` is what the platform has of it,
/// and `file` what it would be accepted as, on the GPUs of `choice`.
pub(super) fn meanwhile(
    placed: Option<&PlacedModel>,
    file: &Workload,
    choice: &Choice,
) -> Meanwhile {
    let serves = placed.and_then(|model| Some((model, model.answering()?)));
    let (Some((model, serves)), Some(of)) = (serves, &file.model) else {
        return Meanwhile {
            lines: vec![
                "nobody can call it yet, so Tenir places it anew by this file, and proves that"
                    .to_owned(),
            ],
            proves_nothing: false,
        };
    };
    let tried = model.tried();
    let mut asks = file.clone();
    if let Some(asks) = &mut asks.model {
        asks.name = Some(model.served_name.clone());
        asks.callers.clone_from(&model.callers);
    }
    let mut serves = serves.clone();
    let mut lines =
        vec!["what serves now serves on: its files, its server and its answers".to_owned()];
    match &model.versions[..] {
        // The callers can still go back to the one before.
        [older, newer]
            if model.taken_back().is_some() && !asks_for_another(model, older, &asks) =>
        {
            return Meanwhile {
                lines: vec![format!(
                    "this file asks for version {} again, which is still there: every call goes back to it, version {} goes, and nothing has to be proven",
                    older.id, newer.id
                )],
                proves_nothing: true,
            };
        }
        // Callers that are on their way to a newer version get there first, and
        // it has as many copies as the one before it by then.
        [older, newer] if older.phase == ModelPhase::Serving && newer.phase == older.phase => {
            serves = newer.clone();
            serves.replicas = serves.replicas.max(copies_of(model));
            lines.push(format!(
                "its callers are moving to version {}, and this change does not stop that",
                newer.id
            ));
        }
        [older, newer] if older.phase == ModelPhase::Leaving => lines.push(format!(
            "version {} is still up without callers, so that they can go back from version {}, and a new version waits until it is gone",
            older.id, newer.id
        )),
        [older, newer] if newer.phase == ModelPhase::Leaving => lines.push(format!(
            "its callers went back to version {}, and a new version waits until version {} is gone",
            older.id, newer.id
        )),
        _ => {}
    }
    let serves = &serves;
    if of.name.as_ref() != Some(&model.served_name) {
        lines.push(format!(
            "calls still have to name it {}: that name does not change while it serves",
            model.served_name
        ));
    }
    let another = asks_for_another(model, serves, &asks);
    let next = settings(&of.source, choice);
    if !another || next.id == serves.id {
        lines.push(if another {
            "its settings stay the same, and Tenir does not prove other classes or promises on what serves yet: its callers are promised what they were"
                .to_owned()
        } else if of.callers == model.callers {
            "it asks for nothing more than what serves has, so nothing has to be proven".to_owned()
        } else {
            "only who may call it changes, and nothing has to be proven for that".to_owned()
        });
        lines.extend(tried.map(|tried| {
            format!(
                "version {}, which is tried beside it, is taken away: this file no longer asks for it",
                tried.id
            )
        }));
        return Meanwhile {
            lines,
            proves_nothing: true,
        };
    }
    let goes_on = |tried: &&ModelVersion| {
        let view = model.only(&tried.id);
        view.is_some_and(|view| as_accepted(&view, &asks))
    };
    if let Some(tried) = tried.filter(goes_on) {
        lines.push(format!(
            "version {}, which is tried beside it, is what this file asks for, and goes on being tried",
            tried.id
        ));
    } else {
        let needs = next.gpu.count.saturating_mul(copies_of(model));
        lines.push(format!(
            "the new version is tried beside it, on {needs} {} more until it has taken over",
            next.gpu.kind
        ));
        lines.extend(tried.map(|tried| {
            format!(
                "version {}, which is tried beside it now, is taken away for that",
                tried.id
            )
        }));
    }
    lines.push(
        "the callers move to it once it kept every promise above; if it misses one, it goes, and what serves stays"
            .to_owned(),
    );
    let mut both = model.clone();
    both.versions = vec![serves.clone(), next];
    if let Some(beyond) = beyond_the_file(model, &with_all_copies(both), &asks) {
        lines.push(format!(
            "this file lets it hold {} {}, and both need {}: raise allocation.gpus, or it waits",
            beyond.may, beyond.kind, beyond.holds
        ));
    }
    Meanwhile {
        lines,
        proves_nothing: false,
    }
}

/// Whether `file` asks for more than `version` of `model` has, which serves or
/// did so before.
pub(super) fn asks_for_another(
    model: &PlacedModel,
    version: &ModelVersion,
    file: &Workload,
) -> bool {
    model.only(&version.id).is_some_and(|mut only| {
        let serves = |version: &mut ModelVersion| version.phase = ModelPhase::Serving;
        only.versions.iter_mut().for_each(serves);
        !as_accepted(&only, file)
    })
}

/// The option of a team that gives a version up that was tried.
pub(super) fn leaves_it_out(id: &str) -> Result<DecisionOption, String> {
    option(
        id,
        "Leave the new version out.",
        "The version that serves goes on as it is, whatever the model's file asks for.".to_owned(),
    )
}

/// What holds until a question about such a version is answered.
pub(super) fn serves_on(model: &Name, serves: &str) -> String {
    format!("Version {serves} of {model} serves on as it is, and the new one holds no GPU.")
}

/// How a team gives it up in the model's file.
pub(super) fn takes_it_back(model: &PlacedModel) -> String {
    format!(
        "To keep the version that serves as it is, take the change of `workloads/{}/workload.yaml` back.",
        model.workload()
    )
}

/// What a step of the callers of `model` to its version `id` does, once it is
/// made.
pub(super) fn moves_words(model: &PlacedModel, id: &str) -> String {
    let weight = |v: &ModelVersion| v.weight;
    let mut versions = model.versions.iter();
    let newer = versions.clone().find(|v| v.id == id).map_or(0, weight);
    let older = versions.find(|v| v.id != id);
    match older {
        Some(older) if newer >= 100 => format!(
            "This sends every new call to version {id}. Version {} ends the answers that it has begun. It stays up for a while without callers, so that they can go back, and goes after that.",
            older.id
        ),
        Some(older) => format!(
            "This sends {newer} of 100 calls to version {id}, as many as its copies carry, and the others go to version {} as before.",
            older.id
        ),
        None => String::new(),
    }
}

/// `why`, a sentence of the status, as it goes on after another.
pub(super) fn goes_on_with(why: &str) -> String {
    let mut letters = why.chars();
    let first = letters.next().map(|first| first.to_ascii_lowercase());
    first.into_iter().chain(letters).collect()
}

/// The questions about the promises of version `older` that are over in the
/// change that makes `model`: another version answers every call then.
pub(super) fn taken_over(
    record: &Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    older: &str,
    newer: &str,
) -> Vec<(Id, Decision)> {
    let mut versions = model.versions.iter();
    if versions.any(|v| v.id == older && v.phase == ModelPhase::Serving) {
        return Vec::new();
    }
    let why = format!("Version {newer} answers the model's callers now.");
    withdrawn_of_promises(record, cluster, &model.workload(), older, &why)
}

/// The open questions about versions of `workload` other than `but`, and about
/// GPUs for them, withdrawn because of `why`.
fn forgotten(
    record: &Snapshot,
    cluster: &Name,
    workload: &WorkloadRef,
    but: Option<&str>,
    why: &str,
) -> Vec<(Id, Decision)> {
    let mut all = stopped::withdrawn(record, cluster, workload, why);
    all.extend(withdrawn_of_proofs(record, cluster, workload, why));
    all.extend(withdrawn_of(
        record,
        cluster,
        &[format!("gpus/{workload}/")],
        why,
    ));
    let of = |d: &Decision, id: &str| d.cause.split('/').nth(3) == Some(id);
    all.retain(|(_, d)| but.is_none_or(|but| !of(d, but)));
    all
}

/// What the record alone tells of the version that is next, for the status of
/// a model that serves.
pub(super) fn by_the_record(record: &Snapshot, model: &PlacedModel) -> Option<String> {
    if let Some(tried) = model.tried() {
        let is = if tried.phase == ModelPhase::Fetching {
            "its files are being fetched"
        } else {
            "its server is starting"
        };
        return Some(format!("Its new version {}: {is}", tried.id));
    }
    if let [older, newer] = &model.versions[..] {
        return Some(moving(older, newer));
    }
    let dir = record.workloads.get(&model.workload())?;
    let asks = as_it_serves(model, dir);
    asks_for_another(model, model.answering()?, &asks.workload)
        .then(|| "Its file has changed since, and Tenir looks at what that takes".to_owned())
}

/// How far the callers are on their way from `older` to `newer`, or back.
fn moving(older: &ModelVersion, newer: &ModelVersion) -> String {
    if older.phase == ModelPhase::Leaving {
        return format!(
            "Its version {} answers every new call. Version {} stays up beside it without callers, so that they can go back, and still holds {}",
            newer.id,
            older.id,
            holds(older)
        );
    }
    if newer.phase == ModelPhase::Leaving {
        return format!(
            "Its version {} answers every new call again, and version {} ends those that it had begun",
            older.id, newer.id
        );
    }
    format!(
        "Its new version {} passed its proof, and answers {} of 100 calls by now. What the callers get is told of version {}, until the new one answers all",
        newer.id, newer.weight, older.id
    )
}

/// The same while `older` is held and `lacks` something, so that the callers
/// cannot go back to it.
fn not_up(older: &ModelVersion, newer: &ModelVersion, lacks: &str) -> String {
    format!(
        "Its version {} answers every new call. Version {} is held beside it without callers, and still holds {}. They cannot go back to it before all of it is up again: {lacks}",
        newer.id,
        older.id,
        holds(older)
    )
}

/// What a model holds of a type of GPU with two versions, and its file does not
/// let it.
struct Beyond {
    kind: Name,
    holds: u32,
    may: u32,
}

impl Beyond {
    /// What the team of `model` does about it.
    fn raises(&self, model: &PlacedModel) -> String {
        format!(
            "{} raises `{}` to {} under `allocation.gpus` in `workloads/{}/workload.yaml`",
            model.team,
            self.kind,
            self.holds,
            model.workload()
        )
    }
}

/// The GPUs of the type that `model` holds.
fn held_by(model: &PlacedModel, kind: &Name) -> u32 {
    let of = model.versions.iter().filter(|v| v.gpu.kind == *kind);
    of.map(|v| v.gpu.count.saturating_mul(v.replicas)).sum()
}

/// The copies that the version of `model` runs on by which it is judged, and
/// that a newer one grows to.
fn copies_of(model: &PlacedModel) -> u32 {
    model.answering().map_or(1, |v| v.replicas.max(1))
}

/// `model` once its newest version has as many copies as the one before it.
fn with_all_copies(mut model: PlacedModel) -> PlacedModel {
    let copies = copies_of(&model);
    if let [_, newer] = &mut model.versions[..] {
        newer.replicas = copies;
    }
    model
}

/// What `next` holds, and `file` does not let it, as the gate counts it. A type
/// that the file names no more stays for a version that serves on it.
fn beyond_the_file(before: &PlacedModel, next: &PlacedModel, file: &Workload) -> Option<Beyond> {
    let may = &file.model.as_ref()?.gpus;
    let served = |v: &ModelVersion| {
        let mut before = before.versions.iter();
        before.any(|b| b.id == v.id && b.phase == ModelPhase::Serving)
    };
    let runs = || next.versions.iter().filter(|v| v.replicas > 0);
    runs().map(|v| &v.gpu.kind).find_map(|kind| {
        let holds = held_by(next, kind);
        let is_let = match may.get(kind) {
            Some(may) => holds <= *may,
            None => {
                holds <= held_by(before, kind) && runs().filter(|v| v.gpu.kind == *kind).all(served)
            }
        };
        (!is_let).then(|| Beyond {
            kind: kind.clone(),
            holds,
            may: may.get(kind).copied().unwrap_or(0),
        })
    })
}

/// The GPUs that a version needs beside the one that serves, and does not get.
struct Lacks {
    needs: u32,
    /// What the team's models hold of them now.
    held: u32,
    share: u32,
    /// Whether the team's share has none for it.
    is_full: bool,
    /// What the team's own file keeps from the model with both.
    beyond: Option<Beyond>,
}

impl Lacks {
    /// What the status says of `version`, which has no room, after what serves.
    fn says(
        &self,
        cluster: &Name,
        model: &PlacedModel,
        version: &ModelVersion,
        asked: &Asked<'_>,
    ) -> String {
        let (team, kind) = (&model.team, &version.gpu.kind);
        if let Some(beyond) = self.beyond.as_ref().filter(|_| !self.is_full) {
            return format!(
                "{ASKS}. That one runs beside the one that serves until it has taken over, and both together need {} `{}`, of which the file lets the model hold {}: {}, for that time at least",
                beyond.holds,
                beyond.kind,
                beyond.may,
                beyond.raises(model)
            );
        }
        let needs = gpus(self.needs, version);
        let has = format!(
            "{ASKS}, and the share of {team} does not have {needs} free to try it beside the one that serves"
        );
        match asked {
            Asked::Not(_) => has,
            Asked::Open(id) => format!(
                "{has}. Ops say with `tenir decide {id} <option>` whether they give it more meanwhile, `{ALLOCATE}`, or it waits, `{WAIT}`"
            ),
            Asked::Answered(true) => {
                let too = self.beyond.as_ref();
                let too = too.map(|beyond| format!(", and {}", beyond.raises(model)));
                format!(
                    "{has}. As they decided, ops raise `{kind}` of {team} to {} in `charter/{cluster}.yaml` for as long as both run{}",
                    self.held + self.needs,
                    too.unwrap_or_default()
                )
            }
            Asked::Answered(false) => {
                format!("{has}. It waits for room there, as ops decided")
            }
        }
    }
}

/// What the status says where the files of `model` with another version may not
/// fit into the volume that the charter gives it.
fn no_volume(cluster: &Name, model: &PlacedModel, size: &Quantity, needs: &Quantity) -> String {
    format!(
        "{ASKS}, and the files of both versions may take {needs}, more than the {size} that the charter gives the model's volume: {} names fewer or smaller GPUs under `allocation.gpus` in `workloads/{}/workload.yaml`, or ops raise `gpus` in `charter/{cluster}.yaml` where its nodes have more",
        model.team,
        model.workload()
    )
}

/// What the status says while the file asks for the settings that serve, with
/// other classes or promises.
fn same_settings(team: &Name) -> String {
    format!(
        "Its file has other classes or promises by now, and the same settings: this build of Tenir does not prove those on the version that serves, so its callers are promised what they were, until {team} takes that back"
    )
}

/// So many of the GPUs that `version` runs on.
fn gpus(count: u32, version: &ModelVersion) -> String {
    format!("{count} `{}`", version.gpu.kind)
}

/// Why `next`, which has `version` beside the one that serves, does not get
/// the GPUs for that by `file` and the charter. It needs them for as many
/// copies as that one runs: it is proven on one, and grows to all before the
/// other goes.
fn lacks(
    from: &From<'_>,
    model: &PlacedModel,
    next: &PlacedModel,
    version: &ModelVersion,
    file: &Workload,
) -> Option<Lacks> {
    let kind = &version.gpu.kind;
    let next = with_all_copies(next.clone());
    let needs = version.gpu.count.saturating_mul(copies_of(&next));
    // One that is tried now gives its GPUs up for this one.
    let before = held_by(&next, kind).saturating_sub(needs);
    let team = &model.team;
    let others = from.platform.models.iter().filter(|m| m.team == *team);
    let others = others.filter(|m| m.name != model.name);
    let others: u32 = others.map(|m| held_by(m, kind)).sum();
    let held = others + before;
    let share = from.charter.team_allocation(team);
    let share = share.and_then(|s| s.gpus.get(kind)).copied().unwrap_or(0);
    // Ops approved files that take more than the share, where there are any.
    let files = from.record.workloads.iter();
    let files = files.filter(|(w, dir)| w.team == *team && is_accepted(dir));
    let files = files.filter_map(|(_, dir)| dir.workload.model.as_ref()?.gpus.get(kind));
    let files: u32 = files.sum();
    let is_full = held + needs > share.max(files);
    let beyond = beyond_the_file(model, &next, file);
    (is_full || beyond.is_some()).then_some(Lacks {
        needs,
        held,
        share,
        is_full,
        beyond,
    })
}

/// What the record says of the GPUs for a version.
enum Asked<'a> {
    /// Ops were not asked, or the last question was taken back: it was number
    /// so many.
    Not(u32),
    Open(&'a Id),
    /// Whether they give the team more.
    Answered(bool),
}

fn gpus_cause(workload: &WorkloadRef, version: &ModelVersion) -> String {
    format!("gpus/{workload}/{}/", version.id)
}

fn asked_for<'a>(
    record: &'a Snapshot,
    cluster: &Name,
    workload: &WorkloadRef,
    version: &ModelVersion,
) -> Asked<'a> {
    let of = gpus_cause(workload, version);
    let here = record
        .decisions
        .iter()
        .filter(|(_, d)| d.cluster == *cluster);
    let last = here
        .filter_map(|(id, d)| {
            let number: u32 = d.cause.strip_prefix(&of)?.parse().ok()?;
            Some((number, id, d))
        })
        .max_by_key(|(number, ..)| *number);
    match last {
        None => Asked::Not(0),
        Some((_, id, d)) if d.is_open() => Asked::Open(id),
        Some((number, _, d)) => match &d.answer {
            Some(answer) => Asked::Answered(answer.option.as_str() == ALLOCATE),
            None => Asked::Not(number),
        },
    }
}

/// The question to ops for the GPUs of `version` beside the one that serves.
fn asks_ops(
    from: &From<'_>,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
    lacks: &Lacks,
    number: u32,
) -> Result<(Id, Decision), String> {
    let (team, name, workload) = (&model.team, &model.name, model.workload());
    let (kind, id) = (&version.gpu.kind, &version.id);
    let free = lacks.share.saturating_sub(lacks.held);
    let all = lacks.held + lacks.needs;
    let serves = model.answering().map_or("", |v| v.id.as_str());
    let cause = format!("{}{number}", gpus_cause(&workload, version));
    let first = format!("gpus-{team}-{name}-{id}-{number}");
    let decision = Decision {
        kind: DecisionKind::Decision,
        version: Version::V1alpha1,
        cluster: cluster.clone(),
        owner: Crew::Ops,
        cause,
        about: Some(workload),
        question: format!(
            "{team} asks for another version of {name}, which is tried beside the one that serves. Until that one goes it needs {} more, and {free} of the {} in the share of {team} are free. May {team} have more for that time?",
            gpus(lacks.needs, version),
            gpus(lacks.share, version),
        ),
        options: vec![
            option(
                ALLOCATE,
                "Give the team more for as long as both run.",
                format!(
                    "Ops raise `{kind}` of {team} from {} to {all} in `charter/{cluster}.yaml`, and lower it again once version {serves} is gone.",
                    lacks.share
                ),
            )?,
            option(
                WAIT,
                "Wait until the share has room.",
                format!(
                    "Version {serves} serves on, and the new one is tried once other models of {team} leave {} free.",
                    gpus(lacks.needs, version)
                ),
            )?,
        ],
        fallback: format!("Version {serves} of {name} serves on as it is, and the new one waits."),
        opened_at: crate::now(),
        answer: None,
        withdrawn: None,
    };
    let id = id_of(from.record, cluster, &first, &decision.cause)?;
    Ok((id, decision))
}

/// Why the version of `alone` is not tried again, where its team was asked
/// about it for the same file. `image` is the model server of this release.
pub(super) fn declined(
    record: &Snapshot,
    cluster: &Name,
    alone: &PlacedModel,
    file: &Workload,
    image: &str,
) -> Option<String> {
    let version = alone.versions.first()?;
    let (team, workload) = (&alone.team, alone.workload());
    let out = format!(
        "Its new version {} is left out, as {team} decided",
        version.id
    );
    let changes = format!(
        "Tenir tries it again once {team} changes the source, the classes or the GPUs in `workloads/{workload}/workload.yaml`"
    );
    if let Some(left) = left(record, cluster, alone, version) {
        let (id, asked) = left.asked?;
        if left.goes_on() || left.has_moved(alone, version, file)? {
            return None;
        }
        return Some(if asked.is_open() {
            is_asked(team, id, asked)
        } else {
            format!("{out}. {changes}, or once someone removes `decisions/{id}.yaml`")
        });
    }
    if stopped::has_moved(record, cluster, alone, version, file)? {
        return None;
    }
    match stopped::answer(record, cluster, alone, version) {
        Answer::Asked(id, asked) => Some(is_asked(team, id, asked)),
        Answer::Left(id) => Some(format!(
            "{out}. {changes}, or once someone removes `decisions/{id}.yaml`"
        )),
        Answer::Waits(of) if of == image => Some(format!(
            "{out}, until Tenir brings another model server. {changes} before that"
        )),
        Answer::Waits(_) | Answer::Again => None,
    }
}

/// What the status says while `team` is asked about a version that was tried.
fn is_asked(team: &Name, id: &Id, asked: &Decision) -> String {
    let options = asked.options.iter().map(|option| {
        let does = match option.id.as_str() {
            "retry" => ", which tries it again as it is",
            WAIT => ", which tries it once Tenir brings another model server",
            _ => "",
        };
        format!("`tenir decide {id} {}`{does}", option.id)
    });
    let options: Vec<String> = options.collect();
    format!(
        "{} Or {team} answers with {}",
        asked.question,
        options.join(", or ")
    )
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// Carries the next version of `model`, which serves, one step on. `asks`
    /// is what it is made by ([`as_it_serves`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn carries_next(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        asks: &WorkloadDir,
        files: &Files,
        fetches: &mut BTreeMap<WorkloadRef, String>,
        left: &mut Duration,
        seen: &mut Seen,
    ) {
        let workload = model.workload();
        let Some(serves) = model.answering() else {
            return;
        };
        if let Some(tried) = model.tried() {
            seen.tries(&workload, &tried.id);
            let Some(view) = model.only(&tried.id) else {
                return;
            };
            if !asks_for_another(model, serves, &asks.workload) {
                self.drops(from, model, tried, NO_LONGER.to_owned(), seen);
            } else if let Some(beyond) =
                beyond_the_file(model, &with_all_copies(model.clone()), &asks.workload)
                    .filter(|_| as_accepted(&view, &asks.workload))
            {
                let why = format!(
                    "Its file lets it hold {} `{}` by now, and with the new version it needs {}",
                    beyond.may, beyond.kind, beyond.holds
                );
                self.drops(from, model, tried, why, seen);
            } else if as_accepted(&view, &asks.workload) {
                let says = if tried.phase == ModelPhase::Fetching {
                    self.fetching_says(from, &view, tried, files, fetches, seen)
                } else {
                    let From {
                        on,
                        record,
                        charter,
                        platform,
                        ..
                    } = *from;
                    let file = &asks.workload;
                    self.server_says(on, record, charter, platform, &view, file, seen)
                        .await
                };
                seen.says(workload, says);
            } else {
                self.tries_next(from, model, serves, asks, left, seen).await;
            }
        } else if let [older, newer] = &model.versions[..] {
            self.moves_callers(from, model, older, newer, &asks.workload, seen)
                .await;
        } else if asks_for_another(model, serves, &asks.workload) {
            self.tries_next(from, model, serves, asks, left, seen).await;
        } else {
            let why = "The model's file asks for the version that serves.";
            self.forgets(from, model, why, seen);
        }
    }

    /// A lead about the next version of `model`, for which the status says
    /// `why` first.
    pub(super) fn next_lead(
        &self,
        model: &PlacedModel,
        branch: String,
        step: Step,
        why: String,
        next: Next,
    ) -> Leads {
        Leads {
            workload: model.workload(),
            branch: format!("{}{branch}", self.branch_prefix),
            title: String::new(),
            body: String::new(),
            next,
            step,
            why: Some(why),
            decisions: Vec::new(),
            entry: None,
        }
    }

    /// `platform` with `entry` in place of the model's.
    pub(super) fn with_entry(platform: &Platform, entry: PlacedModel) -> Next {
        let mut next = platform.clone();
        let mut models = next.models.iter_mut();
        if let Some(slot) = models.find(|m| m.workload() == entry.workload()) {
            *slot = entry;
        }
        Next::Now(Box::new(next))
    }

    /// Has the model lead to `lead`, and the status say so.
    pub(super) fn leads_to(&self, lead: Leads, seen: &mut Seen) {
        seen.on_its_way.get_or_insert_with(|| lead.workload.clone());
        seen.says(lead.workload.clone(), lead.now(&self.cluster, None));
        seen.leads.push(lead);
    }

    /// Takes the version `tried` away, because of `why`.
    fn drops(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        tried: &ModelVersion,
        why: String,
        seen: &mut Seen,
    ) {
        let Some(rest) = model.without_tried() else {
            return;
        };
        let (workload, cluster) = (model.workload(), &self.cluster);
        let mut lead = self.next_lead(
            model,
            format!("{TRY}{workload}-{}-away", tried.id),
            Step::Drops,
            why,
            Self::with_entry(from.platform, rest),
        );
        lead.title = format!("Take version {} of {workload} off {cluster}", tried.id);
        lead.body = format!(
            "{}. This takes version {} of `{workload}` away, which was tried beside the one that serves. The version that serves stays as it is.",
            lead.why.as_deref().unwrap_or(NO_LONGER),
            tried.id
        );
        lead.decisions = forgotten(
            from.record,
            cluster,
            &workload,
            None,
            "The version that this is about is not tried any more.",
        );
        self.leads_to(lead, seen);
    }

    /// Takes the questions back that are open about versions which nobody wants
    /// any more, where there are any.
    fn forgets(&self, from: &From<'_>, model: &PlacedModel, why: &str, seen: &mut Seen) {
        let (workload, cluster) = (model.workload(), &self.cluster);
        let over = forgotten(from.record, cluster, &workload, None, why);
        if over.is_empty() {
            return;
        }
        let ids: Vec<&Id> = over.iter().map(|(id, _)| id).collect();
        let mut lead = self.next_lead(
            model,
            format!("{ASK}{cluster}/{workload}-{}-over", short(&ids)),
            Step::Forgets,
            NO_LONGER.to_owned(),
            Next::Now(Box::new(from.platform.clone())),
        );
        lead.title = format!("Take back what was asked about another version of {workload}");
        lead.body = format!("{why} So nothing has to be decided about another one any more.");
        lead.decisions = over;
        self.leads_to(lead, seen);
    }

    /// Has the version tried that the model's file asks for, in place of one
    /// that is tried now, or says why it is not.
    async fn tries_next(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        serves: &ModelVersion,
        asks: &WorkloadDir,
        left: &mut Duration,
        seen: &mut Seen,
    ) {
        let From {
            on,
            record,
            charter,
            head,
            platform,
            ..
        } = *from;
        let (workload, cluster, file) = (model.workload(), &self.cluster, &asks.workload);
        let mut lead = self.next_lead(
            model,
            format!("{TRY}{workload}-{}", short(file)),
            Step::Tries,
            ASKS.to_owned(),
            Next::AsItIs,
        );
        let entry = self
            .entry(record, charter, head, &workload, asks, Some(model), left)
            .await;
        let entry = match entry {
            Ok(entry) => entry,
            Err(Stops::Unread(why)) => {
                seen.on_its_way.get_or_insert_with(|| workload.clone());
                seen.says(workload, format!("{ASKS}: {why}"));
                seen.leads.push(lead);
                return;
            }
            Err(Stops::Until(why)) => {
                let says = format!("{ASKS}, and Tenir cannot try it on {cluster}: {why}");
                match model.tried() {
                    Some(tried) => self.drops(from, model, tried, says, seen),
                    None => seen.says(workload, says),
                }
                return;
            }
        };
        let Some(mut version) = entry.versions.first().cloned() else {
            return;
        };
        let tried = model.tried();
        if version.id == serves.id {
            if let Some(tried) = tried {
                self.drops(from, model, tried, NO_LONGER.to_owned(), seen);
                return;
            }
            let why = "The model's file asks for the settings of the version that serves.";
            self.forgets(from, model, why, seen);
            if !seen
                .leads
                .iter()
                .any(|l| l.workload == workload && l.step == Step::Forgets)
            {
                seen.says(workload, same_settings(&model.team));
            }
            return;
        }
        version.classes = None;
        let alone = PlacedModel {
            versions: vec![version.clone()],
            stopped: true,
            ..entry.clone()
        };
        // A version keeps the classes that it came with.
        if let Some(tried) = tried.filter(|tried| tried.id == version.id) {
            let why = "Its file holds the new version to other classes or promises by now";
            self.drops(from, model, tried, why.to_owned(), seen);
            return;
        }
        version.classes = (entry.classes != model.classes).then(|| entry.classes.clone());
        let mut next = model.clone();
        next.versions.retain(|v| !v.phase.on_trial());
        next.versions.push(version.clone());
        let volume = charter.volume_for(Some(model), &next.versions);
        let small = volume.as_ref().and_then(|volume| {
            let needs = volume.lacks()?;
            Some(no_volume(cluster, model, &volume.size, needs))
        });
        next.volume_size = volume.map(|volume| volume.size);
        let lacks = lacks(from, model, &next, &version, file);
        let stays = declined(record, cluster, &alone, file, &self.server_image()).or(small);
        if let Some(tried) = tried {
            let why = stays.clone().or_else(|| {
                let lacks = lacks.as_ref()?;
                Some(lacks.says(cluster, model, &version, &Asked::Not(0)))
            });
            if let Some(why) = why {
                self.drops(from, model, tried, why, seen);
                return;
            }
        }
        if let Some(says) = stays {
            seen.says(workload, says);
            return;
        }
        if let Some(lacks) = lacks {
            self.has_no_room(from, model, &version, &lacks, seen);
            return;
        }
        // The last one with these settings may still be on its way out.
        if let Err(then) = self.is_gone(on, &alone, &version).await {
            seen.on_its_way.get_or_insert_with(|| workload.clone());
            lead.next = Next::Later;
            seen.says(workload, lead.waits(cluster, &then));
            seen.leads.push(lead);
            return;
        }
        lead.title = format!("Try version {} of {workload} on {cluster}", version.id);
        lead.body = tried_words(model, serves, &version, &next);
        lead.next = Self::with_entry(platform, next);
        lead.decisions = forgotten(
            record,
            cluster,
            &workload,
            None,
            "The version that the model's file asks for by now is tried.",
        );
        self.leads_to(lead, seen);
    }

    /// Says that `version` has no GPUs beside the one that serves, and asks ops
    /// for them once, where the share is what lacks them.
    fn has_no_room(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        version: &ModelVersion,
        lacks: &Lacks,
        seen: &mut Seen,
    ) {
        let (workload, cluster) = (model.workload(), &self.cluster);
        let asked = asked_for(from.record, cluster, &workload, version);
        let says = lacks.says(cluster, model, version, &asked);
        let number = match asked {
            _ if !lacks.is_full => {
                let why = "The team's share has room for the new version.";
                self.forgets(from, model, why, seen);
                seen.says(workload, says);
                return;
            }
            Asked::Not(last) => last + 1,
            Asked::Open(_) | Asked::Answered(_) => {
                seen.says(workload, says);
                return;
            }
        };
        let (id, asked) = match asks_ops(from, cluster, model, version, lacks, number) {
            Ok(asked) => asked,
            Err(why) => {
                self.say_once(format!("ops cannot be asked about {workload}: {why}"));
                seen.says(workload, says);
                return;
            }
        };
        let mut lead = self.next_lead(
            model,
            format!("{ASK}{cluster}/{workload}-{}-gpus-{number}", version.id),
            Step::AsksForGpus,
            says,
            Next::Now(Box::new(from.platform.clone())),
        );
        lead.title = format!("Ask ops for the GPUs to try another version of {workload}");
        lead.body = asks(&id, &asked);
        lead.decisions = forgotten(
            from.record,
            cluster,
            &workload,
            Some(&version.id),
            "The model's file asks for another version by now.",
        );
        lead.decisions.push((id, asked));
        self.leads_to(lead, seen);
    }

    /// Moves the callers of `model` one step on from `older` to `newer`, once
    /// the cluster is ready for it.
    async fn moves_callers(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        older: &ModelVersion,
        newer: &ModelVersion,
        file: &Workload,
        seen: &mut Seen,
    ) {
        let Some((step, entry)) = model.next_step() else {
            return;
        };
        let (workload, cluster) = (model.workload(), &self.cluster);
        let mut lead = self.next_lead(
            model,
            format!("{SWITCH}{workload}-{}-{}", newer.id, short(&entry)),
            Step::Moves(step),
            moving(older, newer),
            Next::Later,
        );
        // The version that answers no new call has its own time for the others.
        let ends = match step {
            SwitchStep::Ends => self.ends_its_answers(from, model, older).await,
            SwitchStep::Clears => self.ends_its_answers(from, model, newer).await,
            SwitchStep::Opens | SwitchStep::Grows | SwitchStep::Shifts => None,
        };
        if step != SwitchStep::Clears {
            let after = self.after_the_switch(from, model, older, newer, file, seen);
            match after.await {
                After::GoesBack => return,
                After::GoesOn(None) => {}
                After::GoesOn(Some(why)) => {
                    lead.why = Some(format!("{}. {why}", moving(older, newer)));
                }
                After::IsOver(entry) => lead.entry = entry.map(|entry| *entry),
                After::IsDown(says) => {
                    seen.on_its_way.get_or_insert_with(|| workload.clone());
                    seen.says(workload, says);
                    seen.leads.push(lead);
                    return;
                }
                // The switch is over for the callers, and nobody has to wait.
                After::Holds { then, lacks } => {
                    if let Some(lacks) = lacks {
                        lead.why = Some(not_up(older, newer, &lacks));
                    }
                    seen.says(workload, lead.waits(cluster, &then));
                    seen.leads.push(lead);
                    return;
                }
            }
        }
        let beyond = beyond_the_file(model, &entry, file).filter(|_| step == SwitchStep::Grows);
        let waits = match step {
            SwitchStep::Ends | SwitchStep::Clears => ends,
            _ => match (self.lacks_copies(from, model, newer).await, beyond) {
                (Some(then), _) => Some(then),
                (None, Some(beyond)) => Some(format!("once {}", beyond.raises(model))),
                (None, None) => self.knows_the_last_step(from, &workload).await,
            },
        };
        // Why the callers went back, and what its team does about that.
        let mut tried = model.clone();
        tried.versions = vec![as_it_was_tried(newer)];
        let view = tried.only(&newer.id).filter(|_| step == SwitchStep::Clears);
        let asked =
            view.and_then(|view| declined(from.record, cluster, &view, file, &self.server_image()));
        if let Some(then) = waits {
            seen.on_its_way.get_or_insert_with(|| workload.clone());
            let says = lead.waits(cluster, &then);
            let asked = asked.map_or_else(String::new, |asked| format!(". {asked}"));
            seen.says(workload, format!("{says}{asked}"));
            seen.leads.push(lead);
            return;
        }
        (lead.title, lead.body) = match step {
            SwitchStep::Opens | SwitchStep::Shifts => (
                format!(
                    "Send more calls of {workload} on {cluster} to its version {}",
                    newer.id
                ),
                format!(
                    "All copies of version {} are ready. {}",
                    newer.id,
                    moves_words(&entry, &newer.id)
                ),
            ),
            SwitchStep::Grows => (
                format!(
                    "Give version {} of {workload} on {cluster} one copy more",
                    newer.id
                ),
                format!(
                    "Version {} of `{workload}` answers as many calls as its {} carry. This gives it one more copy, which gets calls once it is ready. Version {} keeps all of its own.",
                    newer.id,
                    if newer.replicas == 1 {
                        "copy".to_owned()
                    } else {
                        format!("{} copies", newer.replicas)
                    },
                    older.id
                ),
            ),
            SwitchStep::Ends => (
                format!("Take version {} of {workload} off {cluster}", older.id),
                format!(
                    "Version {} answers every call of `{workload}`, and version {} was held beside it without callers until now. This takes that one away, and {}. The entry of the switch in the changelog has its steps, and what the calls told meanwhile.",
                    newer.id,
                    older.id,
                    frees(older)
                ),
            ),
            SwitchStep::Clears => (
                format!("Take version {} of {workload} off {cluster}", newer.id),
                format!(
                    "Every call of `{workload}` is back at version {}, and version {} has had the time to end the answers that it had begun. This takes that one away, and {}.",
                    older.id,
                    newer.id,
                    frees(newer)
                ),
            ),
        };
        lead.decisions = taken_over(from.record, cluster, &entry, &older.id, &newer.id);
        lead.next = Self::with_entry(from.platform, entry);
        self.leads_to(lead, seen);
    }

    /// Until when `older` ends the answers that it had begun, after the door
    /// sends it no new call.
    async fn ends_its_answers(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        older: &ModelVersion,
    ) -> Option<String> {
        let workload = &model.workload();
        let version = short(&self.since_its_proof(from, model, older));
        if !self.placing.is_left(workload, &version) {
            if let Some(why) = self.models_door_lags(from.platform).await {
                let takes = self.door_takes(workload, &why);
                return Some(format!(
                    "once every pod of the door in front of models knows that. {takes}"
                ));
            }
            self.placing.door_has_come(workload);
        }
        let since = self.placing.leaves(workload, &version);
        (since < self.ends_answers_within).then(|| {
            let minutes = self.ends_answers_within.as_secs().div_ceil(60);
            format!("{minutes} minutes after the door sent it the last one")
        })
    }

    /// What more calls wait for until the door sends by the weights of the step
    /// before.
    async fn knows_the_last_step(&self, from: &From<'_>, workload: &WorkloadRef) -> Option<String> {
        let why = self.models_door_lags(from.platform).await?;
        let takes = self.door_takes(workload, &why);
        Some(format!(
            "once every pod of the door in front of models knows of the last step. {takes}"
        ))
    }

    /// The copies of `newer` that are not ready, which the next step waits for.
    async fn lacks_copies(
        &self,
        from: &From<'_>,
        model: &PlacedModel,
        newer: &ModelVersion,
    ) -> Option<String> {
        let once = format!("once all copies of version {} are ready", newer.id);
        let name = version_name(model, newer);
        let shown = match from.on.server(&model.team, &name, newer.replicas).await {
            Ok(Server::Ready) => return None,
            Ok(Server::Starting(shown)) => shown,
            Ok(Server::Refused(why)) | Err(why) => {
                let workload = model.workload();
                self.say_once(format!("the server of {workload} could not be read: {why}"));
                return Some(format!(
                    "{once}. The cluster does not say so now, and Tenir asks again by itself"
                ));
            }
        };
        let of = Of {
            cluster: &self.cluster,
            charter: from.charter,
            model,
            version: newer,
            shown: &shown,
            before: Before::default(),
            now: jiff::Timestamp::now(),
        };
        Some(match of.read() {
            At::Gone => once,
            At::Goes(says) | At::Failing(says) => format!("{once}: {says}"),
            At::Fails(fails) => {
                let ops = fails.ops.map(|ops| format!(". Ops {ops}"));
                format!("{once}: {}{}", fails.why, ops.unwrap_or_default())
            }
        })
    }
}

/// What the pull request says that places `version` beside `serves`.
fn tried_words(
    model: &PlacedModel,
    serves: &ModelVersion,
    version: &ModelVersion,
    next: &PlacedModel,
) -> String {
    let workload = model.workload();
    let mut changes = Vec::new();
    if version.source != serves.source {
        changes.push(format!("`{}`", version.source));
    }
    if version.gpu != serves.gpu {
        changes.push(format!("on {}", gpus(version.gpu.count, version)));
    }
    if version.max_model_len != serves.max_model_len {
        changes.push(format!(
            "for a prompt and its answer of {} tokens at most, together",
            version.max_model_len
        ));
    }
    if version.classes.is_some() {
        changes.push("with the classes and promises of the file by now".to_owned());
    }
    let changes = changes.join(", ");
    let comes = match (&version.phase, &next.volume_size) {
        (ModelPhase::Fetching, Some(size)) => {
            let grows = model.volume_size.as_ref().is_some_and(|had| had != size);
            let grows = if grows { ", which grows to that" } else { "" };
            format!(
                "Its files are fetched first, into the model's volume of {size}{grows}, and it holds no GPU before they are there."
            )
        }
        _ => "Its server holds the GPUs from the start.".to_owned(),
    };
    format!(
        "The file of `{workload}` asks for another version: {changes}. This has version {} tried beside version {}, which serves on as it is, with its files, its server and its callers. {comes} Nobody can call the new one before it is proven. After that the callers move to it, and version {} goes. If it misses what the file promises, it goes itself.",
        version.id, serves.id, serves.id
    )
}

#[cfg(test)]
use super::held::Back;

/// What the status can say of the next version of `model`, which is tried
/// beside the one that serves: before it is, while the callers move, and when
/// they go back.
#[cfg(test)]
pub(super) fn sayings(cluster: &Name, model: &PlacedModel) -> Vec<(&'static str, Vec<String>)> {
    let lead = |step, why: &str| Leads {
        workload: model.workload(),
        branch: String::new(),
        title: String::new(),
        body: String::new(),
        next: Next::Later,
        step,
        why: Some(why.to_owned()),
        decisions: Vec::new(),
        entry: None,
    };
    let all = |lead: Leads| {
        vec![
            lead.now(cluster, None),
            lead.now(cluster, Some("#12")),
            lead.closed(cluster, 12),
        ]
    };
    let tried = model.tried().unwrap();
    let id = Id::new("gpus-support-support-assistant-1").unwrap();
    let lacks = |is_full| Lacks {
        needs: 1,
        held: 2,
        share: 2,
        is_full,
        beyond: Some(Beyond {
            kind: tried.gpu.kind.clone(),
            holds: 2,
            may: 1,
        }),
    };
    let room = |is_full, asked: Asked<'_>| lacks(is_full).says(cluster, model, tried, &asked);
    let mut no_room = all(lead(Step::AsksForGpus, &room(true, Asked::Not(0))));
    let mi = Quantity::of_mi;
    no_room.extend([
        room(true, Asked::Open(&id)),
        room(true, Asked::Answered(true)),
        room(true, Asked::Answered(false)),
        room(false, Asked::Not(0)),
        no_volume(cluster, model, &mi(96 * 1024), &mi(144 * 1024)),
    ]);

    let (mut moves, mut back) = (Vec::new(), Vec::new());
    let mut at = model.clone();
    at.versions[0].replicas = 2;
    let newer = at.versions.last_mut().unwrap();
    newer.phase = ModelPhase::Proving;
    while let Some((step, next)) = at.next_step() {
        if let [older, newer] = &at.versions[..]
            && step != SwitchStep::Opens
        {
            moves.extend(all(lead(Step::Moves(step), &moving(older, newer))));
        }
        if let (Some(gone), SwitchStep::Ends) = (at.taken_back(), step)
            && let [older, newer] = &gone.versions[..]
        {
            let down = "has answered nobody for 5 minutes: its server is not on the cluster";
            for why in [Back::File, Back::Again, Back::Down(down.to_owned())] {
                back.extend(all(lead(Step::SendsBack, &why.says(&older.id, &newer.id))));
            }
            let clears = Step::Moves(SwitchStep::Clears);
            back.extend(all(lead(clears, &moving(older, newer))));
        }
        at = next;
    }
    vec![
        (
            "Its file asks for another version",
            all(lead(Step::Tries, ASKS)),
        ),
        ("There is no room for that", no_room),
        (
            "Its file changes again",
            [Step::Drops, Step::Forgets]
                .into_iter()
                .flat_map(|step| all(lead(step, NO_LONGER)))
                .chain([same_settings(&model.team)])
                .collect(),
        ),
        ("Its callers move to the new version", moves),
        ("Its callers go back", back),
    ]
}
