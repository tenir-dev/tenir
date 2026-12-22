// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the gate asks of a model: of its accepted file, of a charter that
//! changes under it, and of its entry in `models` of the platform file.
//!
//! **The entry is the acceptance.** The name that callers send, the callers,
//! the classes and what each is promised, and the source are the accepted
//! file's. All its versions together, with every copy, hold no more GPUs
//! than the file allows, and only of the types it names. The version that
//! the file asks for reads the longest call of its classes whole.
//!
//! **A version moves one way.** It comes as `proving`, and answers nobody. The
//! first one of a model becomes `serving` in the change that records its
//! passed proof, and that change does nothing else. A version that is proven
//! beside the one that serves comes and goes. Whatever would move callers
//! from one version to another is refused: nothing judges it yet.
//!
//! **A model leaves the platform** once the record no longer accepts it, and
//! not before.

use std::collections::BTreeMap;

use tenir_record::charter::{Charter, WorkloadType};
use tenir_record::model::{ModelPhase, ModelVersion, PlacedModel, Router};
use tenir_record::scenario::Check;
use tenir_record::snapshot::{RecordError, Snapshot, WorkloadDir};
use tenir_record::values::WorkloadRef;
use tenir_record::workload::{Completeness, ModelWorkload, Workload};
use tenir_record::{ChangeClass, Name, changelog};

use crate::change::changed_fields;

/// What is wrong with the file of a model that no one's approval mends: a
/// GPU that the charter does not describe, which nothing could be placed
/// on, and a scenario that a task puts to the model when the record has no
/// such task.
pub(crate) fn misplaced(charter: &Charter, head: &Snapshot, dir: &WorkloadDir) -> Option<String> {
    let model = dir.workload.model.as_ref()?;
    if let Some(unknown) = model.gpus.keys().find(|g| !charter.gpus.contains_key(*g)) {
        let known: Vec<&str> = charter.gpus.keys().map(Name::as_str).collect();
        let cluster = &charter.cluster;
        return Some(if known.is_empty() {
            format!(
                "allocation.gpus names {unknown}, and the charter of {cluster} describes no GPU: ask ops to describe {unknown} under gpus in charter/{cluster}.yaml first"
            )
        } else {
            format!(
                "allocation.gpus names {unknown}, which the charter of {cluster} does not describe: name a GPU that it does ({}), or ask ops to describe {unknown} under gpus in charter/{cluster}.yaml first",
                known.join(", ")
            )
        });
    }
    dir.scenarios.iter().find_map(|(name, scenario)| {
        let Some(Check::Task(task)) = &scenario.check else {
            return None;
        };
        let lacks = match head.workloads.get(task) {
            None => format!("the record has no {task}"),
            Some(named) => match named.workload.workload_type {
                WorkloadType::Agent => return Some(format!(
                    "scenario {name} has {task} put its questions to the model, and {task} is an agent: name a task, which ends with 0 when the answers are good"
                )),
                WorkloadType::Model => return Some(format!(
                    "scenario {name} has {task} put its questions to the model, and {task} is a model: name a task, which ends with 0 when the answers are good"
                )),
                WorkloadType::Task
                    if named.workload.completeness(named.scenarios.len())
                        == Completeness::Declared =>
                {
                    format!("{task} is only declared")
                }
                WorkloadType::Task => return None,
            },
        };
        Some(format!(
            "scenario {name} has the task {task} put its questions to the model, and {lacks}: the task comes first. Have {task} accepted, then accept the model, or write messages in the scenario instead of check.task"
        ))
    })
}

/// What a model that is not complete lacks, as a team writes it: the words
/// that end the sentence about what is missing.
pub(crate) fn how_to_complete(w: &WorkloadRef, model: &ModelWorkload, charter: &Charter) -> String {
    let mut out = String::new();
    // A branch or a tag is there, and is not enough.
    if let Some(why) = model.source.unpinned() {
        out.push_str(&format!(". {} {why}", model.source));
    }
    let mut lines = Vec::new();
    if model.name.is_none() {
        lines.push(format!("model.name: {}", w.name));
    }
    if model.callers.is_empty() {
        lines.push(format!("serve: {{ callers: [{}/triage] }}", w.team));
    }
    if model.traffic.is_empty() {
        lines.push(
            "traffic: { chat: { shape: { prompt: 2000, output: 300 }, slo: { ttft: 1s, tpot: 50ms, goodput: 99% } } }"
                .to_owned(),
        );
    }
    if let Some(gpu) = charter.gpus.keys().next().filter(|_| model.gpus.is_empty()) {
        lines.push(format!("allocation: {{ gpus: {{ {gpu}: 1 }} }}"));
    }
    if !lines.is_empty() {
        out.push_str(&format!(
            ". Write it in workloads/{w}/workload.yaml, such as {}",
            lines.join("; ")
        ));
    }
    out
}

/// The GPUs that a team's models ask for beyond its share, one entry for
/// each type. `others` are the team's other accepted workloads: its models
/// share the GPUs, and nothing else of a model counts on the team.
pub(crate) fn beyond_share(
    charter: &Charter,
    team: &Name,
    model: &ModelWorkload,
    others: &[&Workload],
) -> Vec<(ChangeClass, String)> {
    let beside = gpus_of(others.iter().filter_map(|o| o.model.as_ref()));
    model
        .gpus
        .iter()
        .filter_map(|(gpu, count)| {
            let share = share_of(charter, team, gpu);
            let alone = u64::from(*count);
            let others = beside.get(gpu).copied().unwrap_or(0);
            let together = alone + others;
            let inside = match share.saturating_sub(others) {
                0 => "none is left for this one".to_owned(),
                n => format!("write {n} or fewer under allocation.gpus to stay inside it"),
            };
            let asks = if alone > share {
                format!("it may hold {alone} {gpu}")
            } else if together > share {
                format!("with {team}'s other models it may hold {together} {gpu}")
            } else {
                return None;
            };
            let gives = match share {
                0 => "none".to_owned(),
                n => format!("{n} for all of them"),
            };
            Some((
                ChangeClass::Allocation,
                format!(
                    "{asks}, and the charter gives {team}'s models {gives} (allocations.{team}.gpus): {inside}"
                ),
            ))
        })
        .collect()
}

/// The accepted models that a change of the charter would break, one
/// sentence for each model, and one for each team and type of GPU whose
/// share no longer holds the team's models. What the base already lacked is
/// not this change's doing, and is not told.
pub(crate) fn broken_by_charter(base: &Charter, head: &Charter, record: &Snapshot) -> Vec<String> {
    let accepted: Vec<(&WorkloadRef, &ModelWorkload)> = record
        .workloads
        .iter()
        .filter_map(|(w, dir)| Some((w, accepted_model(dir)?)))
        .collect();
    let placed: Vec<&PlacedModel> = record
        .platforms
        .get(&head.cluster)
        .map(|p| p.models.iter().collect())
        .unwrap_or_default();
    // A model that was retired stays on the platform until Tenir takes it
    // off, and is rendered until then.
    let mut held: BTreeMap<WorkloadRef, Vec<&Name>> = BTreeMap::new();
    for (w, model) in &accepted {
        held.entry((*w).clone())
            .or_default()
            .extend(model.gpus.keys());
    }
    for entry in &placed {
        let types = held.entry(entry.workload()).or_default();
        for version in &entry.versions {
            if !types.contains(&&version.gpu.kind) {
                types.push(&version.gpu.kind);
            }
        }
    }

    let kind = WorkloadType::Model;
    let forbids = base.allows(kind, kind.sandbox()) && !head.allows(kind, kind.sandbox());
    let mut broken = Vec::new();
    for (w, types) in &held {
        let mut why = Vec::new();
        if forbids {
            why.push("mayRun no longer allows models".to_owned());
        }
        for gpu in types {
            if base.gpus.contains_key(*gpu) && !head.gpus.contains_key(*gpu) {
                why.push(format!(
                    "gpus no longer describes {gpu}, which it runs on or may run on"
                ));
            }
        }
        if let Some((_, model)) = accepted.iter().find(|(a, _)| *a == w) {
            let dropped: Vec<String> = model
                .callers
                .iter()
                .filter(|c| base.lets_call(&w.team, c) && !head.lets_call(&w.team, c))
                .map(ToString::to_string)
                .collect();
            if !dropped.is_empty() {
                why.push(format!(
                    "callers.{} no longer lets {} call it",
                    w.team,
                    dropped.join(", ")
                ));
            }
        }
        if !why.is_empty() {
            broken.push(format!("model {w}: {}", why.join("; ")));
        }
    }

    let mut teams: BTreeMap<&Name, Vec<&ModelWorkload>> = BTreeMap::new();
    for (w, model) in accepted {
        teams.entry(&w.team).or_default().push(model);
    }
    for (team, models) in teams {
        for (gpu, hold) in gpus_of(models) {
            let (before, after) = (share_of(base, team, gpu), share_of(head, team, gpu));
            if after < before && after < hold {
                broken.push(format!(
                    "{team}'s models may hold {hold} {gpu}, and allocations.{team}.gpus would give them {}",
                    match after {
                        0 => "none".to_owned(),
                        n => n.to_string(),
                    }
                ));
            }
        }
    }
    broken
}

/// What the entries of `models` in the head may not be, against the base.
pub(crate) fn placements(base: &Snapshot, head: &Snapshot) -> Vec<RecordError> {
    let mut errors = Vec::new();
    for (cluster, platform) in &head.platforms {
        let before = base.platforms.get(cluster);
        for (i, entry) in platform.models.iter().enumerate() {
            let was = before.and_then(|b| find(&b.models, &entry.workload()));
            if was == Some(entry) {
                continue;
            }
            let faults = entry_faults(entry, was, head, |id| proof(base, head, cluster, entry, id));
            errors.extend(faults.into_iter().map(|message| RecordError {
                path: format!("platform/{cluster}/platform.yaml"),
                field: format!("models[{i}]"),
                message,
            }));
        }
    }
    for (cluster, before) in &base.platforms {
        let after = head.platforms.get(cluster);
        for (i, was) in before.models.iter().enumerate() {
            let w = was.workload();
            let stays = after.is_some_and(|a| find(&a.models, &w).is_some());
            let accepted = head.workloads.get(&w).and_then(accepted_model).is_some();
            if !stays && accepted {
                errors.push(RecordError {
                    path: format!("platform/{cluster}/platform.yaml"),
                    field: format!("models[{i}]"),
                    message: format!(
                        "takes {w} off, and the record still accepts it: its team retires it first, by removing workloads/{w}/, and then Tenir takes it off"
                    ),
                });
            }
        }
    }
    errors
}

/// The version whose move from `proving` to `serving` is the whole change
/// from `was` to `entry`: the model lets its callers in.
pub(crate) fn opened(was: &PlacedModel, entry: &PlacedModel) -> Option<String> {
    let [version] = was.versions.as_slice() else {
        return None;
    };
    (version.phase == ModelPhase::Proving && opening(was) == *entry).then(|| version.id.clone())
}

/// `was` with its one version answering every call.
fn opening(was: &PlacedModel) -> PlacedModel {
    let mut open = was.clone();
    for version in &mut open.versions {
        version.phase = ModelPhase::Serving;
        version.weight = 100;
    }
    open
}

/// The words for an entry of `workloads` or of `agents` whose accepted file
/// is a model's.
pub(crate) fn listed_elsewhere(w: &WorkloadRef, list: &str) -> String {
    format!("places {w} under {list}, and its file is a model's: a model is placed under models")
}

fn find<'a>(models: &'a [PlacedModel], w: &WorkloadRef) -> Option<&'a PlacedModel> {
    models.iter().find(|m| m.workload() == *w)
}

/// The model of an accepted file, or nothing for one that is only declared
/// or is no model.
fn accepted_model(dir: &WorkloadDir) -> Option<&ModelWorkload> {
    let model = dir.workload.model.as_ref()?;
    (dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared).then_some(model)
}

/// The GPUs that these models may hold, all together, by type.
fn gpus_of<'a>(models: impl IntoIterator<Item = &'a ModelWorkload>) -> BTreeMap<&'a Name, u64> {
    let mut held = BTreeMap::new();
    for (gpu, count) in models.into_iter().flat_map(|m| &m.gpus) {
        *held.entry(gpu).or_insert(0) += u64::from(*count);
    }
    held
}

/// How many GPUs of the type the charter gives the team's models.
fn share_of(charter: &Charter, team: &Name, gpu: &Name) -> u64 {
    charter
        .team_allocation(team)
        .and_then(|a| a.gpus.get(gpu))
        .copied()
        .map_or(0, u64::from)
}

/// What is wrong with the entry of a model that changed, or that is new.
fn entry_faults(
    entry: &PlacedModel,
    was: Option<&PlacedModel>,
    head: &Snapshot,
    proof: impl Fn(&str) -> Proof,
) -> Vec<String> {
    let w = entry.workload();
    let Some(dir) = head.workloads.get(&w) else {
        return vec![format!("places {w}, which the record does not hold")];
    };
    let accepted = &dir.workload;
    let list = match accepted.workload_type {
        WorkloadType::Model => None,
        WorkloadType::Task => Some("a task's: a task is placed under workloads"),
        WorkloadType::Agent => Some("an agent's: an agent is placed under agents"),
    };
    if let Some(list) = list {
        return vec![format!("places {w} under models, and its file is {list}")];
    }
    let Some(model) = accepted_model(dir) else {
        return vec![format!(
            "places {w}, which is not accepted: it lacks {}",
            accepted.missing(dir.scenarios.len()).join(", ")
        )];
    };
    let mut faults = match was {
        None => first_faults(entry),
        // The version on trial goes alone: nothing that stays changes, so
        // there is nothing to hold to the accepted file, which may still
        // ask for the version that failed.
        Some(was) if without_proving(was).as_ref() == Some(entry) => return Vec::new(),
        Some(was) => move_faults(entry, was, proof),
    };
    let differs = entry.differs(accepted);
    if !differs.is_empty() {
        faults.push(format!(
            "places {w} with another {} than its accepted file",
            differs.join(", ")
        ));
    }
    faults.extend(gpu_faults(entry, model));
    faults.extend(length_faults(entry, model));
    faults
}

/// `was` without the version on trial beside the one that serves, if it has
/// both.
fn without_proving(was: &PlacedModel) -> Option<PlacedModel> {
    let mut rest = was.clone();
    rest.versions.retain(|v| v.phase != ModelPhase::Proving);
    (!rest.versions.is_empty() && rest.versions.len() < was.versions.len()).then_some(rest)
}

/// A model comes with one version, which answers nobody until it is proven.
fn first_faults(entry: &PlacedModel) -> Vec<String> {
    let w = entry.workload();
    let mut faults = comes_faults(&w, &entry.versions);
    faults.extend(later_settings(&w, &entry.versions));
    if entry.versions.len() > 1 {
        faults.push(format!(
            "places {w} for the first time with {} versions: a model comes with one, and another is proven beside it once it serves",
            entry.versions.len()
        ));
    }
    faults
}

/// A version that comes is proven first.
fn comes_faults<'a>(
    w: &WorkloadRef,
    versions: impl IntoIterator<Item = &'a ModelVersion>,
) -> Vec<String> {
    versions
        .into_iter()
        .filter(|v| v.phase != ModelPhase::Proving)
        .map(|v| {
            format!(
                "brings version {} of {w} as {}: a version comes as proving, with a weight of 0, and answers no caller until its proof passes",
                v.id,
                word(v.phase)
            )
        })
        .collect()
}

/// A model starts with none of the settings that are added to one that
/// serves, each once it is measured to be better: nothing measured it yet.
fn later_settings<'a>(
    w: &WorkloadRef,
    versions: impl IntoIterator<Item = &'a ModelVersion>,
) -> Vec<String> {
    versions
        .into_iter()
        .filter_map(|v| {
            let mut later = Vec::new();
            if v.router != Router::Blind {
                later.push(format!("router {}", v.router.as_str()));
            }
            if let Some(memory) = &v.cpu_tier {
                later.push(format!("cpuTier {memory}"));
            }
            if let Some(stored) = v.kv_cache {
                later.push(format!("kvCache {}", stored.as_str()));
            }
            if let Some(ahead) = v.mtp {
                later.push(format!("mtp {ahead}"));
            }
            (!later.is_empty()).then(|| {
                format!(
                    "brings version {} of {w} with {}, and no version of it serves: a model starts with router blind and without cpuTier, kvCache and mtp, and each of them is proven later, beside the version that serves",
                    v.id,
                    later.join(", ")
                )
            })
        })
        .collect()
}

/// What is wrong with how the versions of a model on the platform moved.
fn move_faults(
    entry: &PlacedModel,
    was: &PlacedModel,
    proof: impl Fn(&str) -> Proof,
) -> Vec<String> {
    let w = entry.workload();
    let before = |id: &str| was.versions.iter().find(|v| v.id == id);
    let come = || entry.versions.iter().filter(|v| before(&v.id).is_none());
    let mut faults = comes_faults(&w, come());
    // What nothing judges yet: the end of every sentence about it.
    const NOT_YET: &str = "this build of Tenir does not move callers from one version of a model to another, so the versions that answer them keep their phase and their weight";
    let first = was.versions.iter().all(|v| v.phase == ModelPhase::Proving);
    if first {
        faults.extend(later_settings(&w, come()));
    }
    for (version, old) in entry
        .versions
        .iter()
        .filter_map(|v| Some((v, before(&v.id)?)))
    {
        let id = &version.id;
        match (old.phase, version.phase) {
            (from, to) if from == to && old.weight == version.weight => {}
            (ModelPhase::Proving, ModelPhase::Serving) if first => {
                match proof(id) {
                    Proof::Passed => {}
                    Proof::Missing(why) => faults.push(format!(
                        "lets the callers of {w} in to version {id}, {why}: a version serves from the change that records its passed proof, the changelog entry {}<number> with the outcome done",
                        proof_stem(&w, id)
                    )),
                }
                let more = changed_beside_opening(entry, was);
                if !more.is_empty() {
                    faults.push(format!(
                        "lets the callers of {w} in and changes its {} too: that change makes the version serve, with a weight of 100, and does nothing else",
                        more.join(", ")
                    ));
                }
            }
            (ModelPhase::Leaving, ModelPhase::Proving) => faults.push(format!(
                "makes version {id} of {w} proving again, and it is leaving: a version that served its callers is not put on trial again"
            )),
            (from, to) => faults.push(format!(
                "moves version {id} of {w} from {}, with a weight of {}, to {}, with a weight of {}: {NOT_YET}",
                word(from),
                old.weight,
                word(to),
                version.weight
            )),
        }
    }
    for gone in was
        .versions
        .iter()
        .filter(|v| v.phase != ModelPhase::Proving)
        .filter(|v| entry.versions.iter().all(|e| e.id != v.id))
    {
        faults.push(format!(
            "removes version {} of {w}, which is {}: {NOT_YET}. To take the whole model off, its team retires it, by removing workloads/{w}/",
            gone.id,
            word(gone.phase)
        ));
    }
    if entry.versions.len() > 1
        && entry
            .versions
            .iter()
            .all(|v| v.phase == ModelPhase::Proving)
    {
        faults.push(format!(
            "proves {} versions of {w} at once, and none serves: the new one takes the place of the one before it",
            entry.versions.len()
        ));
    }
    faults
}

/// What the change that lets the callers in changes besides, by the names
/// in the entry.
fn changed_beside_opening(entry: &PlacedModel, was: &PlacedModel) -> Vec<String> {
    let open = opening(was);
    if open == *entry {
        return Vec::new();
    }
    let mut more: Vec<String> = changed_fields(&open, entry, &[])
        .into_iter()
        .filter(|f| f != "versions")
        .collect();
    if open.versions != entry.versions {
        let same = open.versions.len() == entry.versions.len();
        let inside = open.versions.iter().zip(&entry.versions);
        let mut fields: Vec<String> = inside
            .flat_map(|(a, b)| changed_fields(a, b, &[]))
            .filter(|_| same)
            .collect();
        fields.dedup();
        if fields.is_empty() {
            fields.push("versions".to_owned());
        }
        more.extend(fields);
    }
    more
}

/// Every version and every copy together hold no more than the accepted
/// file allows, and only the types it names.
fn gpu_faults(entry: &PlacedModel, model: &ModelWorkload) -> Vec<String> {
    let w = entry.workload();
    let mut held: BTreeMap<&Name, u128> = BTreeMap::new();
    for (gpu, count) in entry.versions.iter().map(held_by) {
        *held.entry(gpu).or_insert(0) += count;
    }
    held.into_iter()
        .filter_map(|(gpu, count)| match model.gpus.get(gpu) {
            None => Some(format!(
                "places {w} on {count} {gpu}, a type that its accepted file does not name: as long as a version runs on {gpu}, the file names it under allocation.gpus"
            )),
            Some(allowed) if count > u128::from(*allowed) => Some(format!(
                "places {w} on {count} {gpu}, all its versions and copies together, and its accepted file allows {allowed}: run fewer copies, or have its team accept more under allocation.gpus"
            )),
            Some(_) => None,
        })
        .collect()
}

/// The GPUs that a version holds, with all its copies.
fn held_by(version: &ModelVersion) -> (&Name, u128) {
    // Each field is named, so that one that is added later does not build
    // before someone says here whether it holds GPUs.
    let ModelVersion {
        id: _,
        source: _,
        gpu,
        max_model_len: _,
        router: _,
        cpu_tier: _,
        kv_cache: _,
        mtp: _,
        replicas,
        weight: _,
        phase: _,
    } = version;
    (&gpu.kind, u128::from(gpu.count) * u128::from(*replicas))
}

/// The version that the accepted file asks for, which is the one on trial
/// when there is one, reads the longest call of every class whole.
fn length_faults(entry: &PlacedModel, model: &ModelWorkload) -> Vec<String> {
    let w = entry.workload();
    let Some((class, longest)) = model
        .traffic
        .iter()
        .map(|(name, class)| {
            let shape = &class.shape;
            let tokens = u64::from(shape.prompt.longest()) + u64::from(shape.output);
            (name, tokens)
        })
        .max_by_key(|(_, tokens)| *tokens)
    else {
        return Vec::new();
    };
    let asked = |phase| entry.versions.iter().filter(move |v| v.phase == phase);
    let proving = asked(ModelPhase::Proving).next().is_some();
    asked(if proving {
        ModelPhase::Proving
    } else {
        ModelPhase::Serving
    })
    .filter(|v| u64::from(v.max_model_len) < longest)
    .map(|v| {
        format!(
            "places {w} with version {}, whose maxModelLen is {}, and a call of its class {class} takes up to {longest} tokens, the prompt and the answer together: it needs a version with a maxModelLen of {longest} at least, or a shorter shape in its accepted file",
            v.id, v.max_model_len
        )
    })
    .collect()
}

/// Whether the change records that a version passed its proof.
enum Proof {
    Passed,
    /// It does not, and what it has instead.
    Missing(String),
}

/// The start of the ids of a version's proofs in the changelog, which its
/// number ends.
fn proof_stem(w: &WorkloadRef, id: &str) -> String {
    format!("prove-{}-{}-{id}-", w.team, w.name)
}

/// What the change says of the proof of version `id`. The proof is recorded
/// by the change itself: one that `main` holds already was made for what the
/// record said then.
fn proof(base: &Snapshot, head: &Snapshot, cluster: &Name, entry: &PlacedModel, id: &str) -> Proof {
    let w = entry.workload();
    let stem = proof_stem(&w, id);
    let mut missing = "with no proof of it".to_owned();
    for (key, recorded) in &head.changelog {
        let numbered = key.1.as_str().strip_prefix(&stem).is_some_and(|n| {
            !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && !n.starts_with('0')
        });
        // Two teams and models can share a stem: the entry says whose it is.
        if key.0 != *cluster || !numbered || !recorded.workloads.contains(&w) {
            continue;
        }
        let name = &key.1;
        if !passed(recorded) {
            missing = format!("and its proof {name} did not pass");
        } else if base
            .changelog
            .get(key)
            .is_some_and(|before| before.outcome.is_some())
        {
            missing = format!("and its proof {name} was recorded by an earlier change");
        } else {
            return Proof::Passed;
        }
    }
    Proof::Missing(missing)
}

/// Whether a proof is over and every step of it passed, at its last try.
fn passed(entry: &changelog::ChangelogEntry) -> bool {
    let last: BTreeMap<&Name, Option<changelog::StepResult>> =
        entry.steps.iter().map(|s| (&s.id, s.result)).collect();
    entry.outcome == Some(changelog::Outcome::Done)
        && !last.is_empty()
        && last
            .values()
            .all(|r| *r == Some(changelog::StepResult::Passed))
}

fn word(phase: ModelPhase) -> &'static str {
    match phase {
        ModelPhase::Proving => "proving",
        ModelPhase::Serving => "serving",
        ModelPhase::Leaving => "leaving",
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use tenir_record::values::ModelSource;

    use super::*;
    use crate::change::{Change, changes};

    fn tree(name: &str) -> Snapshot {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees")
            .join(name);
        let (record, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{name}: {errors:#?}");
        record
    }

    fn lab() -> Name {
        Name::new("lab").unwrap()
    }

    fn answers() -> WorkloadRef {
        WorkloadRef::parse("growth/answers").unwrap()
    }

    fn entry(record: &mut Snapshot) -> &mut PlacedModel {
        &mut record.platforms.get_mut(&lab()).unwrap().models[0]
    }

    fn accepted(record: &mut Snapshot) -> &mut ModelWorkload {
        let dir = record.workloads.get_mut(&answers()).unwrap();
        dir.workload.model.as_mut().unwrap()
    }

    fn faults(base: &Snapshot, head: &Snapshot) -> Vec<String> {
        placements(base, head)
            .into_iter()
            .map(|e| e.message)
            .collect()
    }

    /// The model of `models-proving` with its version serving, and its proof
    /// recorded as `text` under `id`.
    fn opened_with(id: &str, text: &str) -> (Snapshot, Snapshot, (Name, tenir_record::Id)) {
        let base = tree("models-proving");
        let mut head = base.clone();
        *entry(&mut head) = opening(entry(&mut head));
        let key = (lab(), tenir_record::Id::new(id).unwrap());
        let proof = tenir_record::parse::from_yaml(text).expect("the entry reads");
        head.changelog.insert(key.clone(), proof);
        (base, head, key)
    }

    const PROOF: &str = include_str!(
        "../../../fixtures/gate/model-lets-its-callers-in/head/changelog/lab/prove-growth-answers-5e4673b0-1.yaml"
    );

    /// A team's first model brings a namespace and GPUs, though the team has
    /// a task on the platform; its second brings neither.
    #[test]
    fn a_team_s_first_model_brings_a_team_though_it_has_a_task() {
        let mut base = tree("models-accepted");
        base.platforms.get_mut(&lab()).unwrap().workloads.push(
            tenir_record::parse::from_yaml::<tenir_record::Platform>(
                "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.9.0\nworkloads:\n  - workload: growth/answers-eval\n    image: ghcr.io/acme/eval@sha256:4be1a3c5d7e9f0b2c4d6e8f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e3f5a7b9\n    original: ghcr.io/acme/eval@sha256:4be1a3c5d7e9f0b2c4d6e8f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e3f5a7b9\n    command: [/eval]\n    finishWithin: 10m\n    allocation: { cpu: \"1\", memory: 2Gi, atOnce: 1 }\n",
            )
            .unwrap()
            .workloads
            .remove(0),
        );
        let model = tree("models-proving").platforms[&lab()].models[0].clone();
        let mut head = base.clone();
        head.platforms
            .get_mut(&lab())
            .unwrap()
            .models
            .push(model.clone());
        let new_team = |base: &Snapshot, head: &Snapshot| {
            changes(base, head)
                .into_iter()
                .find_map(|c| match c {
                    Change::WorkloadPlaced { new_team, .. } => Some(new_team),
                    _ => None,
                })
                .expect("a placement")
        };
        assert!(new_team(&base, &head));
        let mut two = head.clone();
        two.platforms
            .get_mut(&lab())
            .unwrap()
            .models
            .push(PlacedModel {
                name: Name::new("notes").unwrap(),
                ..model
            });
        assert!(!new_team(&head, &two));
    }

    /// The proof that lets callers in is this version's of this model, new
    /// in the change, and each of its steps passed at its last try.
    #[test]
    fn callers_come_in_on_this_change_s_own_proof_of_this_version() {
        let id = "prove-growth-answers-5e4673b0-1";
        let (base, head, key) = opened_with(id, PROOF);
        assert_eq!(faults(&base, &head), Vec::<String>::new());

        // A step that failed and passed when it ran again.
        let again = PROOF.replace(
            "outcome: done",
            "  - id: chat\n    summary: again\n    startedAt: 2026-11-21T08:30:00Z\n    finishedAt: 2026-11-21T08:40:00Z\n    result: passed\noutcome: done",
        );
        let failed_first = again.replacen("result: passed", "result: failed", 1);
        let (base, head, _) = opened_with(id, &failed_first);
        assert_eq!(faults(&base, &head), Vec::<String>::new());

        // One that main holds already, though it passed.
        let (mut base, head, _) = opened_with(id, PROOF);
        base.changelog
            .insert(key.clone(), head.changelog[&key].clone());
        let said = faults(&base, &head);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(
            said[0].contains("was recorded by an earlier change"),
            "{said:#?}"
        );
        // One that main holds open, and that this change ends.
        base.changelog.get_mut(&key).unwrap().outcome = None;
        assert_eq!(faults(&base, &head), Vec::<String>::new());

        // Another version's, a number that is none, and the proof of a model
        // whose team and name make the same words.
        for (id, text) in [
            ("prove-growth-answers-34942485-1", PROOF.to_owned()),
            ("prove-growth-answers-5e4673b0-01", PROOF.to_owned()),
            ("prove-growth-answers-5e4673b0-1-2", PROOF.to_owned()),
            (
                "prove-growth-answers-5e4673b0-1",
                PROOF.replace("workloads: [growth/answers]", "workloads: [other/answers]"),
            ),
        ] {
            let (base, head, _) = opened_with(id, &text);
            let said = faults(&base, &head);
            assert_eq!(said.len(), 1, "{id}: {said:#?}");
            assert!(said[0].contains("with no proof of it"), "{id}: {said:#?}");
        }
        // A proof without a step proves nothing.
        let empty = format!("{}outcome: done\n", PROOF.split("steps:").next().unwrap());
        let (base, head, _) = opened_with(id, &empty);
        assert!(faults(&base, &head)[0].contains("did not pass"));
    }

    /// The version on trial is the one that the accepted file asks for: a
    /// longer call holds it, and not the version that serves beside it.
    #[test]
    fn the_version_on_trial_reads_the_longest_call_and_the_other_need_not() {
        let base = tree("models-serving");
        let mut head = tree("models-beside");
        let longer = tenir_record::parse::from_yaml::<Workload>(
            &include_str!(
                "../../../fixtures/records/trees/models-accepted/workloads/growth/answers/workload.yaml"
            )
            .replace("4000-30000", "4000-200000"),
        )
        .unwrap();
        head.workloads.get_mut(&answers()).unwrap().workload = longer;
        let versions = &mut entry(&mut head).versions;
        versions[1].max_model_len = 200_500;
        versions[1].id = versions[1].computed_id();
        assert_eq!(faults(&base, &head), Vec::<String>::new());
        let versions = &mut entry(&mut head).versions;
        versions[1].max_model_len = 200_499;
        versions[1].id = versions[1].computed_id();
        assert_eq!(faults(&base, &head).len(), 1);
        // With none on trial, the one that serves is held to it.
        let mut fewer = head.clone();
        entry(&mut fewer).versions.truncate(1);
        entry(&mut fewer).versions[0].replicas = 2;
        let said = faults(&base, &fewer);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(said[0].contains("whose maxModelLen is 131072"), "{said:#?}");
    }

    /// The version that failed goes, though the accepted file still asks
    /// for it: the one that serves has another commit, and stays.
    #[test]
    fn a_version_on_trial_goes_though_the_accepted_file_still_asks_for_it() {
        let commit = "1111111111111111111111111111111111111111";
        let source = ModelSource::parse(&format!("hf://Qwen/Qwen3-8B:{commit}")).unwrap();
        let mut base = tree("models-beside");
        accepted(&mut base).source = source.clone();
        let versions = &mut entry(&mut base).versions;
        versions[1].source = source;
        versions[1].id = versions[1].computed_id();
        let mut head = base.clone();
        entry(&mut head).versions.truncate(1);
        assert_eq!(faults(&base, &head), Vec::<String>::new());
        // With anything else, the entry is held to the file.
        entry(&mut head).versions[0].replicas = 2;
        assert_eq!(
            faults(&base, &head),
            ["places growth/answers with another model.source than its accepted file"]
        );
    }

    /// A caller that the team accepted comes in with no new version.
    #[test]
    fn a_new_caller_is_placed_as_it_was_accepted() {
        let base = tree("models-serving");
        let mut head = base.clone();
        let caller = tenir_record::agent::Caller::parse("support/desk").unwrap();
        entry(&mut head).callers.push(caller.clone());
        assert_eq!(
            faults(&base, &head),
            ["places growth/answers with another serve.callers than its accepted file"]
        );
        accepted(&mut head).callers.push(caller);
        assert_eq!(faults(&base, &head), Vec::<String>::new());
    }

    #[test]
    fn the_gpus_of_absurd_copies_are_counted_and_not_wrapped() {
        let base = tree("models-serving");
        let mut head = tree("models-beside");
        for version in &mut entry(&mut head).versions {
            version.gpu.count = u32::MAX;
            version.replicas = u32::MAX;
        }
        let total = 2 * u128::from(u32::MAX) * u128::from(u32::MAX);
        let said = faults(&base, &head);
        assert!(
            said.iter().any(|s| s.contains(&total.to_string())),
            "{said:#?}"
        );
    }

    /// A share that did not hold the models before the change is not the
    /// change's doing, unless it takes more away; and a type of GPU stays
    /// described while a retired model still runs on it.
    #[test]
    fn a_charter_is_judged_for_what_it_takes_away() {
        let record = tree("models-serving");
        let charter = |h100: Option<u32>| {
            let mut charter = record.charters[&lab()].clone();
            let growth = Name::new("growth").unwrap();
            let gpus = &mut charter.allocations.get_mut(&growth).unwrap().gpus;
            let gpu = Name::new("nvidia-h100-80gb").unwrap();
            match h100 {
                Some(n) => gpus.insert(gpu, n),
                None => gpus.remove(&gpu),
            };
            charter
        };
        let broken = |from, to| broken_by_charter(&charter(from), &charter(to), &record).len();
        assert_eq!(broken(Some(2), Some(4)), 0);
        assert_eq!(broken(Some(4), Some(2)), 0);
        assert_eq!(broken(Some(1), Some(1)), 0);
        assert_eq!(broken(Some(4), Some(1)), 1);
        assert_eq!(broken(Some(1), None), 1);

        let mut retired = record.clone();
        retired.workloads.remove(&answers());
        let base = charter(None);
        let mut head = base.clone();
        head.gpus.remove(&Name::new("nvidia-h100-80gb").unwrap());
        assert_eq!(
            broken_by_charter(&base, &head, &retired),
            [
                "model growth/answers: gpus no longer describes nvidia-h100-80gb, which it runs on or may run on"
            ]
        );
        retired.platforms.get_mut(&lab()).unwrap().models.clear();
        assert_eq!(
            broken_by_charter(&base, &head, &retired),
            Vec::<String>::new()
        );
    }

    /// The gate as people meet it refuses the head of every model, whatever
    /// its rules say.
    #[test]
    fn the_gate_that_people_meet_refuses_every_model() {
        for name in ["models-accepted", "models-proving", "models-serving"] {
            assert!(!crate::models::refusals(&tree(name)).is_empty(), "{name}");
        }
        assert!(crate::models::refusals(&tree("models")).is_empty());
    }
}
