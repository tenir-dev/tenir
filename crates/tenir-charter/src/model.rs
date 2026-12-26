// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the gate asks of a model: of its accepted file, of a charter that
//! changes under it, and of its entry in `models` of the platform file.
//!
//! **The entry is the acceptance.** The name that callers send, the callers,
//! the classes and what each is promised, and the source are the accepted
//! file's. All its versions together, with every copy, hold no more GPUs
//! than the file allows, and only of the types it names, and one copy fits on
//! a node. The version that the file asks for reads the longest call of its
//! classes whole.
//!
//! **A team's models share its GPUs.** An entry that takes more of them waits
//! until those of the team's other models, retired ones too, leave room.
//!
//! **A proof that no budget pays for asks ops.** The charter's
//! `allocations.<team>.proofs` is that budget.
//!
//! **A version moves one way.** Where the charter names a class for the
//! volumes of the models' files, it comes as `fetching`, and goes to `proving`
//! in a change that does nothing else. Elsewhere it comes as `proving`. It
//! holds no GPU while it is fetched, and is held to all that a version on
//! trial is, so nothing is fetched that could not be placed. Either way it
//! answers nobody. The first one of a model becomes `serving` in the change that records its
//! passed proof, and that change does nothing else. A version that is proven
//! beside the one that serves comes and goes. Whatever would move callers
//! from one version to another is refused: nothing judges it yet.
//!
//! **An id is no proof of what it names.** It is short, and whoever writes the
//! entry picks the settings that give it. Two versions are the same only when
//! every setting is.
//!
//! **What a team promises is proven before it counts.** The classes of a model
//! that answers its callers stay as they are.
//!
//! **A volume of files stays as it is.** Its class never changes, so a charter
//! that says otherwise waits until the model is off. Its size is the entry's:
//! the one that the charter gives when the model comes. Nothing of the
//! charter moves it after that. A version that comes may raise it to what the
//! charter gives then, and it never gets smaller.
//!
//! **A copy keeps room for what it holds in memory.** A charter that gives a
//! GPU less memory than the CPU tier of a placed version needs is refused.
//!
//! **Tenir's own volumes hold only what Tenir fetches.** No model is served
//! from a volume that another model's fetch clears.
//!
//! **A model leaves the platform** once the record no longer accepts it, and
//! not before. The note that stays of it names the callers it had and no
//! other, so nobody reaches the door by it who did not before, and it never
//! changes.

use std::collections::{BTreeMap, BTreeSet};

use tenir_record::agent::Caller;
use tenir_record::charter::{Authority, AuthorityClass, Charter, WorkloadType};
use tenir_record::model::{
    FormerCaller, ModelGpu, ModelPhase, ModelVersion, PlacedModel, RetiredModel, Router, Step,
    claimed_from, scaling,
};
use tenir_record::scenario::Check;
use tenir_record::snapshot::{RecordError, Snapshot, WorkloadDir};
use tenir_record::traffic::{CLASSES_TOGETHER, PlacedClass};
use tenir_record::values::{ModelSource, Quantity, WorkloadRef};
use tenir_record::workload::{Completeness, ModelWorkload, Workload};
use tenir_record::{ChangeClass, Id, Name, Platform, changelog};

use crate::change::{Change, changed_fields};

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
                WorkloadType::Service => return Some(format!(
                    "scenario {name} has {task} put its questions to the model, and {task} is a service: name a task, which ends with 0 when the answers are good"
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

/// Why no model has this source, if it names a volume that Tenir makes for
/// the files of a model: each fetch into one removes the folders that the
/// model's own versions do not have.
pub(crate) fn from_a_volume_of_tenir(source: &ModelSource) -> Option<String> {
    let other = claimed_from(source)?;
    Some(format!(
        "{source} is in {other}-checkpoints, the volume that Tenir makes for a model named {other}, and a later fetch for {other} can remove these files"
    ))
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
        // A form to fill in, and no caller that may not exist.
        lines.push("serve: { callers: [\"pod:<namespace>/<service account>\"] }".to_owned());
    }
    if model.traffic.is_empty() {
        lines.push(
            "traffic: { chat: { shape: { prompt: 2000, output: 300 }, slo: { ttft: 1s, tpot: 50ms, goodput: 99% } } }"
                .to_owned(),
        );
    }
    // One that the team has a share of, when there is one.
    let share = charter.team_allocation(&w.team);
    let mine = share.and_then(|a| a.gpus.keys().find(|g| charter.gpus.contains_key(*g)));
    let gpu = mine.or_else(|| charter.gpus.keys().next());
    if let Some(gpu) = gpu.filter(|_| model.gpus.is_empty()) {
        lines.push(format!("allocation: {{ gpus: {{ {gpu}: 1 }} }}"));
    }
    let lines: Vec<String> = lines.iter().map(|line| format!("`{line}`")).collect();
    if let Some((last, before)) = lines.split_last() {
        let lines = match before {
            [] => last.clone(),
            _ => format!("{} and {last}", before.join(", ")),
        };
        out.push_str(&format!(
            ". Write it in workloads/{w}/workload.yaml, such as {lines}"
        ));
    }
    if model.gpus.is_empty() && gpu.is_none() {
        let cluster = &charter.cluster;
        out.push_str(&format!(
            ". The charter of {cluster} describes no GPU to ask for: ask ops to describe one under gpus in charter/{cluster}.yaml first"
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
    // What is left to do when nothing of the share is.
    let give = |amount: &str| match charter.authority(AuthorityClass::Allocation) {
        Authority::Never => format!("ask ops to give {team} {amount} in the charter"),
        Authority::Alone | Authority::Ask => format!(
            "ops can approve it in this pull request, or give {team} {amount} in the charter"
        ),
    };
    model
        .gpus
        .iter()
        .filter_map(|(gpu, count)| {
            let share = share_of(charter, team, gpu);
            let alone = u64::from(*count);
            let others = beside.get(gpu).copied().unwrap_or(0);
            let together = alone + others;
            let inside = match (share, share.saturating_sub(others)) {
                (0, _) => give("some"),
                (_, 0) => format!("none is left for this one, so {}", give("more")),
                (_, n) => format!("write {n} or fewer under allocation.gpus to stay inside it"),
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

/// Why a change of the charter of `cluster` is refused: it would break the
/// models that the record accepts, or one that is retired and still on the
/// platform. It has one sentence for each model, and one for each team and
/// type of GPU whose share no longer holds the team's models. What the base
/// already lacked is not this change's doing, and is not told. Each part ends
/// with who acts first: the team, or Tenir.
///
/// Where the record has several charters, nothing says which of them an
/// accepted file is held to. What the platform places is this charter's all
/// the same: its files are written from it, whether or not the model is still
/// accepted, and a cluster whose files cannot be written stands still for
/// tasks and agents too.
pub(crate) fn broken_by_charter(
    base: &Snapshot,
    head: &Snapshot,
    cluster: &Name,
) -> Option<String> {
    let (was, now) = (base.charters.get(cluster)?, head.charters.get(cluster)?);
    let alone = base.charters.len() == 1;
    let accepted = if alone {
        accepted_models(head)
    } else {
        Vec::new()
    };
    let placed = placed_models(head, cluster);
    let models: BTreeSet<WorkloadRef> = accepted
        .iter()
        .map(|(w, _)| (*w).clone())
        // A model that was retired stays on the platform until Tenir takes
        // it off, and is rendered until then.
        .chain(placed.iter().map(PlacedModel::workload))
        .collect();

    let kind = WorkloadType::Model;
    let forbids = alone && was.allows(kind, kind.sandbox()) && !now.allows(kind, kind.sandbox());
    let gone = |gpu: &Name| was.gpus.contains_key(gpu) && !now.gpus.contains_key(gpu);
    let has_gpus =
        |c: &Charter, team: &Name| c.team_allocation(team).is_some_and(|a| !a.gpus.is_empty());
    // Whether the end of a team's share is told below, for its files.
    let told_by_share = |team: &Name| {
        let files = accepted.iter().filter(|(w, _)| w.team == *team);
        files
            .flat_map(|(_, m)| m.gpus.keys())
            .any(|gpu| share_of(was, team, gpu) > 0)
    };
    let (mut broken, mut retired) = (Vec::new(), Vec::new());
    // What only a version that runs asks for, on trial and answering.
    let (mut trying, mut serving) = (Vec::new(), Vec::new());
    for w in &models {
        let still = head.workloads.get(w).and_then(accepted_model);
        let file = still.filter(|_| alone);
        // What the file asks for, and what only a version that runs does.
        let (mut asked, mut runs) = (Vec::new(), Vec::new());
        if forbids {
            asked.push("mayRun no longer allows models".to_owned());
        }
        for gpu in file.iter().flat_map(|m| m.gpus.keys()) {
            if gone(gpu) {
                asked.push(format!(
                    "gpus no longer describes {gpu}, which its file asks for"
                ));
            }
        }
        for version in find(placed, w).iter().flat_map(|m| &m.versions) {
            let (id, gpu, count) = (&version.id, &version.gpu.kind, version.gpu.count);
            let fits = |c: &Charter| c.gpus.get(gpu).is_none_or(|g| count <= g.per_node);
            let allowed = file.and_then(|m| m.gpus.get(gpu)).copied();
            if gone(gpu) && allowed.is_none() {
                let runs_on = match version.phase {
                    ModelPhase::Fetching => "is to run on",
                    ModelPhase::Proving | ModelPhase::Serving | ModelPhase::Leaving => "runs on",
                };
                runs.push(format!(
                    "gpus no longer describes {gpu}, which its version {id} {runs_on}"
                ));
            } else if fits(was) && !fits(now) {
                // A file that allows fewer than one copy has asks for
                // another version already.
                let into = if allowed.is_some_and(|n| n >= count) {
                    &mut asked
                } else {
                    &mut runs
                };
                into.push(format!(
                    "gpus.{gpu}.perNode is less than the {count} that one copy of its version {id} has"
                ));
            }
        }
        // The quota of a team's models is written from its share.
        let (team, on) = (&w.team, find(placed, w).is_some());
        let ends = on && has_gpus(was, team) && !has_gpus(now, team);
        if ends && !(file.is_some() && told_by_share(team)) {
            asked.push(format!(
                "allocations.{team}.gpus would give its team no GPU"
            ));
        }
        let tell = |into: &mut Vec<String>, why: Vec<String>| {
            if !why.is_empty() {
                into.push(format!("model {w}: {}", why.join("; ")));
            }
        };
        let accepted_before = base.workloads.get(w).and_then(accepted_model).is_some();
        match (still, accepted_before) {
            (Some(_), _) if alone => {
                tell(&mut broken, asked);
                let open = find(placed, w).is_some_and(PlacedModel::answers);
                tell(if open { &mut serving } else { &mut trying }, runs);
            }
            // One that this same change retires is still its team's to
            // retire first.
            (Some(_), _) | (None, true) => tell(&mut broken, [asked, runs].concat()),
            (None, false) => tell(&mut retired, [asked, runs].concat()),
        }
    }

    let mut teams: BTreeMap<&Name, Vec<&ModelWorkload>> = BTreeMap::new();
    for (w, model) in accepted {
        teams.entry(&w.team).or_default().push(model);
    }
    for (team, models) in teams {
        for (gpu, hold) in gpus_of(models) {
            let (before, after) = (share_of(was, team, gpu), share_of(now, team, gpu));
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

    let mut said: Vec<String> = Vec::new();
    let mut say = |what: &str, models: &[String], then: &dyn Fn(&str) -> String| {
        if !models.is_empty() {
            let it = if said.is_empty() { "the change" } else { "It" };
            let them = if models.len() == 1 { "it" } else { "them" };
            said.push(format!(
                "{it} would break {what}: {}. {}",
                models.join(". "),
                then(them)
            ));
        }
    };
    say("what the record accepts", &broken, &|_| {
        "Ops can keep what the charter says there, or the team changes or retires the model first"
            .to_owned()
    });
    const RUNS: &str = "what is placed, and no file asks for it";
    say(RUNS, &trying, &|them| {
        format!(
            "Tenir has to move {them} to another version first: make this change again after that"
        )
    });
    // Both versions run while callers move, and the file is held to both.
    say(RUNS, &serving, &|them| {
        let (files_have, teams_retire) = match them {
            "it" => ("its file has", "its team retires it"),
            _ => ("their files have", "their teams retire them"),
        };
        format!(
            "Tenir has to move {them} to another version first: make this change again after that. Both versions run while the callers move, so {files_have} to allow the GPUs of both until then, or {teams_retire}"
        )
    });
    say(
        "what is retired and still on the platform",
        &retired,
        &|them| format!("Tenir takes {them} off first: make this change again after that"),
    );
    (!said.is_empty()).then(|| said.join(". "))
}

/// The callers that a change of the charter of `cluster` no longer lets
/// call, for each model that names some, accepted or still answering, and
/// what becomes of them. Nothing but the model's own file ends their access:
/// ops may have approved a caller for one model without giving it to the team
/// in the charter, so the charter alone does not say who calls.
pub(crate) fn callers_kept(base: &Snapshot, head: &Snapshot, cluster: &Name) -> Vec<String> {
    let (Some(was), Some(now)) = (base.charters.get(cluster), head.charters.get(cluster)) else {
        return Vec::new();
    };
    let names = |w: &WorkloadRef, callers: &[&Caller]| {
        let names: Vec<String> = callers.iter().map(ToString::to_string).collect();
        format!(
            "callers.{} no longer lets {} call model {w}",
            w.team,
            names.join(", ")
        )
    };
    let mut told = Vec::new();
    for (w, model) in accepted_models(head) {
        let team = &w.team;
        let file = format!("workloads/{w}/workload.yaml");
        let open = find(placed_models(head, cluster), w).filter(|m| serves(m));
        // A caller has access once the model serves and its entry names it.
        let (call, wait): (Vec<&Caller>, Vec<&Caller>) = model
            .callers
            .iter()
            .filter(|c| was.lets_call(team, c) && !now.lets_call(team, c))
            .partition(|c| open.is_some_and(|m| m.callers.contains(c)));
        if !call.is_empty() {
            let keep = match call.len() {
                1 => format!("that caller keeps its access until {team} takes it"),
                _ => format!("those callers keep their access until {team} takes them"),
            };
            told.push(format!(
                "{}, and {keep} out of serve.callers in {file}",
                names(w, &call)
            ));
        }
        if !wait.is_empty() {
            let them = if wait.len() == 1 { "it" } else { "them" };
            let when = match open {
                None => "when the model opens",
                Some(_) => "with a change of its own",
            };
            told.push(format!(
                "{}, and {file} still names {them}: Tenir lets {them} in {when}, unless {team} takes {them} out of serve.callers, which ops can ask for",
                names(w, &wait)
            ));
        }
    }
    // Those that only the entry still has: its file is gone, or names them no
    // more, and they call until Tenir's own change.
    for entry in placed_models(head, cluster).iter().filter(|m| serves(m)) {
        let (w, team) = (entry.workload(), &entry.team);
        let file = head.workloads.get(&w).and_then(accepted_model);
        let left: Vec<&Caller> = entry
            .callers
            .iter()
            .filter(|c| was.lets_call(team, c) && !now.lets_call(team, c))
            .filter(|c| file.is_none_or(|f| !f.callers.contains(c)))
            .collect();
        if left.is_empty() {
            continue;
        }
        let (keep, them) = match left.len() {
            1 => ("that caller keeps its access", "it"),
            _ => ("those callers keep their access", "them"),
        };
        let until = match file {
            None => "Tenir takes the model off, which its team retired".to_owned(),
            Some(_) => {
                format!("Tenir takes {them} out too: the model's file no longer names {them}")
            }
        };
        told.push(format!("{}, and {keep} until {until}", names(&w, &left)));
    }
    told
}

/// Why a change of the charter of `cluster` is refused for the volumes that
/// hold the files of the placed models. The cluster changes no volume's
/// class, and a volume that comes under a model that runs holds nothing that
/// its copies could start with. How large they are is the entries' to say, so
/// no charter moves that.
pub(crate) fn volumes_broken(base: &Snapshot, head: &Snapshot, cluster: &Name) -> Option<String> {
    let (was, now) = (base.charters.get(cluster)?, head.charters.get(cluster)?);
    let models = with_files(placed_models(head, cluster));
    if models.is_empty() {
        return None;
    }
    let one = models.len() == 1;
    let names = listed(&models);
    let or = |keep: &str| ways_out(base, head, &models, keep);
    // What stands still when the cluster refuses one file of the models.
    const STUCK: &str =
        "the cluster would refuse the change, and Argo CD would apply no team's models any more";
    let volumes = if one { "The volume" } else { "The volumes" };
    let have = if one { "has" } else { "have" };
    match (was.checkpoint_class(), now.checkpoint_class()) {
        (None, None) => None,
        (Some(old), Some(new)) if old != new => Some(format!(
            "checkpoints.storageClass would become {new}. {volumes} with the files of {names} {have} the class {old}, and a volume keeps the class it came with: {STUCK}. {}",
            or(&format!("keep {old} there"))
        )),
        (Some(old), None) => Some(format!(
            "checkpoints.storageClass would go. {volumes} with the files of {names} {have} the class {old}, and without a class Tenir keeps no volume: each copy would download its own files, while it holds its GPUs. {}",
            or(&format!("keep {old} there"))
        )),
        (None, Some(new)) => Some(format!(
            "checkpoints.storageClass would come, as {new}. The copies of {names} downloaded their own files, and with a class each would start again and wait for a volume that nothing filled. {}",
            or("leave the class out")
        )),
        (Some(_), Some(_)) => None,
    }
}

/// The names of these models, as a sentence lists them.
fn listed(models: &[WorkloadRef]) -> String {
    let names: Vec<String> = models.iter().map(ToString::to_string).collect();
    names.join(", ")
}

/// What ops can do where the charter cannot change under these placed models:
/// `keep` what they need, or wait until they are off. One that is retired
/// already, before this change, is Tenir's to take off.
fn ways_out(base: &Snapshot, head: &Snapshot, models: &[WorkloadRef], keep: &str) -> String {
    let accepts = |record: &Snapshot, w: &WorkloadRef| {
        record.workloads.get(w).and_then(accepted_model).is_some()
    };
    let (stay, retired): (Vec<WorkloadRef>, Vec<WorkloadRef>) = models
        .iter()
        .cloned()
        .partition(|w| accepts(head, w) || accepts(base, w));
    match (stay.as_slice(), retired.as_slice()) {
        ([_], []) => format!(
            "Ops can {keep}, or make this change once its team has retired the model and Tenir has taken it off"
        ),
        (_, []) => format!(
            "Ops can {keep}, or make this change once their teams have retired these models and Tenir has taken them off"
        ),
        ([], _) => {
            let (is, them) = match retired.len() {
                1 => ("is", "it"),
                _ => ("are", "them"),
            };
            format!(
                "Ops can {keep}. {} {is} retired already, and Tenir takes {them} off first: make this change again after that",
                listed(&retired)
            )
        }
        _ => format!(
            "Ops can {keep}, or make this change once {} {} retired too and Tenir has taken all of them off",
            listed(&stay),
            if stay.len() == 1 { "is" } else { "are" }
        ),
    }
}

/// Why the charter of `cluster` stays while a model is placed there: the
/// model's files are written from it.
pub(crate) fn charter_needed(base: &Snapshot, head: &Snapshot, cluster: &Name) -> Option<String> {
    let placed = placed_models(head, cluster);
    let models: Vec<WorkloadRef> = placed.iter().map(PlacedModel::workload).collect();
    (!models.is_empty()).then(|| {
        format!(
            "{cluster} has models placed, and what they run on is written from its charter: {}. {}",
            listed(&models),
            ways_out(base, head, &models, "keep the charter")
        )
    })
}

/// Why a change of the charter of `cluster` is refused for the CPU tiers of
/// the placed versions: with less memory for each GPU, a copy has no room for
/// its tier, and Tenir writes no server for it. A version whose files are
/// fetched counts too, since its server comes next. A tier that had no room
/// before is not this change's doing.
pub(crate) fn tiers_broken(base: &Snapshot, head: &Snapshot, cluster: &Name) -> Option<String> {
    let (was, now) = (base.charters.get(cluster)?, head.charters.get(cluster)?);
    let placed = placed_models(head, cluster);
    let mut said = Vec::new();
    for (gpu, new) in &now.gpus {
        let Some(old) = was.gpus.get(gpu) else {
            continue;
        };
        let (had, has) = (old.memory_per_gpu.whole_mi(), new.memory_per_gpu.whole_mi());
        let holds = |v: &ModelVersion, each: u64| {
            let copy = each.saturating_mul(v.gpu.count.into());
            v.cpu_tier_mi()
                .is_none_or(|tier| tier <= v.cpu_tier_most_mi(copy))
        };
        let (mut versions, mut models, mut least) = (Vec::new(), Vec::new(), 0);
        for m in placed {
            let on = m.versions.iter().filter(|v| v.gpu.kind == *gpu);
            for v in on.filter(|v| holds(v, had) && !holds(v, has)) {
                versions.push(format!("version {} of {}", v.id, m.workload()));
                models.push(m.workload());
                least = v.memory_per_gpu_least_mi().unwrap_or_default().max(least);
            }
        }
        if versions.is_empty() {
            continue;
        }
        // What the charter gives now is enough, whatever the whole Gi above.
        let least = if least < had {
            Quantity::of_mi(least)
        } else {
            old.memory_per_gpu.clone()
        };
        models.dedup();
        said.push(format!(
            "gpus.{gpu}.memoryPerGpu would become {}, and that leaves a copy of {} no room for its cpuTier beside the engine. {}",
            new.memory_per_gpu,
            versions.join(", or of "),
            ways_out(base, head, &models, &format!("give {least} or more there"))
        ));
    }
    (!said.is_empty()).then(|| said.join(". "))
}

/// What a change of the charter of `cluster` does to the placed models that
/// ops read before they approve it: which start again, and which answer
/// nobody meanwhile. Whatever of the charter ends in the pod of a model
/// server is here: a test of the renderer changes each of its fields and
/// compares.
pub(crate) fn moved_by_charter(base: &Snapshot, head: &Snapshot, cluster: &Name) -> Vec<String> {
    let (Some(was), Some(now)) = (base.charters.get(cluster), head.charters.get(cluster)) else {
        return Vec::new();
    };
    let placed = placed_models(head, cluster);
    let mut told = Vec::new();
    for (gpu, new) in &now.gpus {
        let Some(old) = was.gpus.get(gpu) else {
            continue;
        };
        // What the pods of a copy are given or where they may run.
        let changed: Vec<String> = [
            ("cpuPerGpu", old.cpu_per_gpu != new.cpu_per_gpu),
            ("memoryPerGpu", old.memory_per_gpu != new.memory_per_gpu),
            ("nodes", old.nodes != new.nodes),
        ]
        .into_iter()
        .filter(|(_, changed)| *changed)
        .map(|(field, _)| format!("gpus.{gpu}.{field}"))
        .collect();
        let on = format!(" on {gpu}");
        told.extend(start_again(placed, &changed, &on, |v| v.gpu.kind == *gpu));
        let less: Vec<String> = [
            ("cpuPerGpu", new.cpu_per_gpu < old.cpu_per_gpu),
            ("memoryPerGpu", new.memory_per_gpu < old.memory_per_gpu),
        ]
        .into_iter()
        .filter(|(_, less)| *less)
        .map(|(field, _)| format!("gpus.{gpu}.{field}"))
        .collect();
        told.extend(may_wait(placed, &less, gpu));
    }
    // Where the nodes pull the server's image and the ones beside it from.
    let mirror = |c: &Charter| c.registry().and_then(|r| r.mirror().cloned());
    if mirror(was) != mirror(now) {
        let field = if was.registry == now.registry {
            "mustReuse.registry"
        } else {
            "registry.mirror"
        };
        told.extend(start_again(placed, &[field.to_owned()], "", |_| true));
    }
    // What KServe reads the files with, where each copy downloads its own.
    let secret = |c: &Charter| c.checkpoints.as_ref().and_then(|c| c.read_secret.clone());
    if now.checkpoint_class().is_none() && secret(was) != secret(now) {
        let field = "checkpoints.readSecret".to_owned();
        told.extend(start_again(placed, &[field], "", |v| {
            !v.source.is_a_volume()
        }));
    }
    told
}

/// What ops read of the models that start again when these fields of the
/// charter change, `of` telling the versions whose pods they are in and `on`
/// ending the names. None when no copy of such a version is there.
fn start_again(
    placed: &[PlacedModel],
    changed: &[String],
    on: &str,
    of: impl Fn(&ModelVersion) -> bool,
) -> Option<String> {
    // One whose files are fetched has no copy yet, and one that is stopped has
    // none now.
    let runs = |m: &PlacedModel, v: &ModelVersion| m.runs(v) && of(v) && v.replicas > 0;
    let restart: Vec<&PlacedModel> = placed
        .iter()
        .filter(|m| m.versions.iter().any(|v| runs(m, v)))
        .collect();
    if changed.is_empty() || restart.is_empty() {
        return None;
    }
    let names = |models: &[&PlacedModel]| {
        let names: Vec<String> = models.iter().map(|m| m.workload().to_string()).collect();
        names.join(", ")
    };
    let mut said = format!(
        "{} {}, so every copy of {}{on} starts again, one at a time for each version",
        changed.join(" and "),
        if changed.len() == 1 {
            "changes"
        } else {
            "change"
        },
        names(&restart)
    );
    // The only copy that answers is one of those.
    let alone: Vec<&PlacedModel> = restart
        .into_iter()
        .filter(|m| {
            let mut answering = m.versions.iter().filter(|v| v.weight > 0 && v.replicas > 0);
            let only = answering.next().filter(|_| answering.next().is_none());
            only.is_some_and(|v| v.replicas == 1 && runs(m, v))
        })
        .collect();
    if !alone.is_empty() {
        let has = match alone.len() {
            1 => "has a single copy, and answers",
            _ => "have a single copy each, and answer",
        };
        said.push_str(&format!(
            ": {} {has} nobody until it runs again",
            names(&alone)
        ));
    }
    Some(said)
}

/// What ops read when these fields give a copy less: the team's quota gets
/// smaller at once, and the copies that were there still count at their old
/// size. With two copies or more of a version, the first new one may then be
/// refused, and its Deployment stops no other old one before that one is
/// ready. A pod of the old ReplicaSet that somebody deletes comes back at its
/// old size, so it is the ReplicaSet that has to go.
fn may_wait(placed: &[PlacedModel], less: &[String], gpu: &Name) -> Option<String> {
    let waits: Vec<String> = placed
        .iter()
        .filter(|m| {
            m.versions
                .iter()
                .any(|v| v.gpu.kind == *gpu && m.runs(v) && v.replicas > 1)
        })
        .map(|m| m.workload().to_string())
        .collect();
    (!less.is_empty() && !waits.is_empty()).then(|| {
        format!(
            "{} {} down, and the quota of each team's models with it, while the old copies still count in full: a new copy of {} may wait for ever beside an old one. If it does, ops put the old value back, or delete the version's old ReplicaSet in tenir-models-<team>: its last copies stop, and that version answers nobody until a new copy runs",
            less.join(" and "),
            if less.len() == 1 { "goes" } else { "go" },
            waits.join(", ")
        )
    })
}

/// The placed models whose files Tenir keeps in a volume, where the charter
/// names a class for it: those with a version whose files come from
/// elsewhere.
fn with_files(models: &[PlacedModel]) -> Vec<WorkloadRef> {
    models
        .iter()
        .filter(|m| m.has_files_to_keep())
        .map(PlacedModel::workload)
        .collect()
}

/// Whether a version answers the model's callers.
fn serves(model: &PlacedModel) -> bool {
    model
        .versions
        .iter()
        .any(|v| v.phase == ModelPhase::Serving)
}

/// Why ops are asked for a proof: the change brings something new to prove,
/// and the base's charter gives the model's team no budget for its proofs.
/// New is a version that comes, more copies of one on trial, and other
/// classes while one is on trial. The gate does not see each try, so another
/// one of the same asks nobody. Nor does the move from `fetching` to
/// `proving`: the version was approved when it came.
pub(crate) fn proof_without_budget(
    charter: &Charter,
    base: &Snapshot,
    head: &Snapshot,
    change: &Change,
) -> Option<String> {
    let (Change::WorkloadPlaced {
        cluster, workload, ..
    }
    | Change::WorkloadReplaced {
        cluster, workload, ..
    }) = change
    else {
        return None;
    };
    let team = &workload.team;
    if charter
        .team_allocation(team)
        .is_some_and(|a| a.proofs.is_some())
    {
        return None;
    }
    let was = find(placed_models(base, cluster), workload);
    let entry = find(placed_models(head, cluster), workload)?;
    let proven = entry.versions.iter().find_map(|v| {
        let old = was.and_then(|was| was.versions.iter().find(|b| same_version(b, v)));
        let Some(old) = old else {
            // One that comes is one to prove: any other is refused.
            return Some(format!("version {}", v.id));
        };
        if !v.phase.on_trial() {
            return None;
        }
        if v.replicas > old.replicas {
            return Some(format!("version {} with {} copies", v.id, v.replicas));
        }
        was.is_some_and(|was| was.classes_for(old) != entry.classes_for(v))
            .then(|| format!("version {} for other classes", v.id))
    })?;
    Some(format!(
        "proving {proven} takes GPU time, and the charter gives {team} no budget for it (allocations.{team}.proofs), so ops approve what is proven: each version, more copies of one on trial, and other classes for it. Another try of the same asks nobody"
    ))
}

/// Why ops are asked for a change that makes the volume of a model's files
/// larger: only its class can let that happen, and the class is theirs.
pub(crate) fn volume_grows(
    charter: &Charter,
    base: &Snapshot,
    head: &Snapshot,
    change: &Change,
) -> Option<String> {
    let Change::WorkloadReplaced {
        cluster, workload, ..
    } = change
    else {
        return None;
    };
    let size = |record| {
        find(placed_models(record, cluster), workload).and_then(|m| m.volume_size.as_ref())
    };
    let (before, after) = (size(base)?, size(head)?);
    let class = charter.checkpoint_class()?;
    (before < after).then(|| {
        format!(
            "the volume with the files of {workload} grows from {before} to {after}: the StorageClass {class} has to allow it, with allowVolumeExpansion: true, or the cluster refuses the change and Argo CD applies no team's models any more. A volume never gets smaller, so this cannot be taken back"
        )
    })
}

/// What the entries of `models` in the head may not be, against the base.
pub(crate) fn placements(base: &Snapshot, head: &Snapshot) -> Vec<RecordError> {
    let mut errors = Vec::new();
    for (cluster, platform) in &head.platforms {
        // The charter of the base, as for every rule of the gate.
        let charter = base.charters.get(cluster);
        for (i, entry) in platform.models.iter().enumerate() {
            let was = find(placed_models(base, cluster), &entry.workload());
            if was == Some(entry) {
                continue;
            }
            let mut faults = entry_faults(entry, was, charter, head, |id| {
                proof(base, head, cluster, entry, id)
            });
            faults.extend(charter.map_or_else(Vec::new, |c| node_faults(entry, was, c)));
            faults.extend(team_faults(entry, was, charter, head, cluster));
            faults.extend(copies_faults(entry, was, charter, head, cluster));
            errors.extend(faults.into_iter().map(|message| RecordError {
                path: format!("platform/{cluster}/platform.yaml"),
                field: format!("models[{i}]"),
                message,
            }));
        }
    }
    for (cluster, platform) in &head.platforms {
        let before = base.platforms.get(cluster);
        let was = before.map_or(&[][..], |p| p.retired_models.as_slice());
        for (i, note) in platform.retired_models.iter().enumerate() {
            let left = find(placed_models(base, cluster), &note.workload());
            errors.extend(note_fault(note, was, left).map(|message| RecordError {
                path: format!("platform/{cluster}/platform.yaml"),
                field: format!("retiredModels[{i}]"),
                message,
            }));
        }
        for (i, note) in platform.former_callers.iter().enumerate() {
            errors.extend(former_fault(note, before).map(|message| RecordError {
                path: format!("platform/{cluster}/platform.yaml"),
                field: format!("formerCallers[{i}]"),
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
            if !stays && !accepted && was.scaling.is_some() {
                errors.push(RecordError {
                    path: format!("platform/{cluster}/platform.yaml"),
                    field: format!("models[{i}]"),
                    message: format!(
                        "takes {w} off while its copies follow its callers: their number is fixed first, in a change of its own, since what scales them has to be gone before the namespace of {}'s models may go",
                        was.team
                    ),
                });
            }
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

/// What is wrong with the note of a retired model: `was` are the notes of the
/// base, and `left` is the entry that the model had there.
fn note_fault(
    note: &RetiredModel,
    was: &[RetiredModel],
    left: Option<&PlacedModel>,
) -> Option<String> {
    let w = note.workload();
    if let Some(was) = was.iter().find(|r| r.workload() == w) {
        return (was != note).then(|| {
            format!(
                "changes the note of {w}, which was retired: it stays as Tenir wrote it until Tenir drops it"
            )
        });
    }
    match left {
        None => Some(format!(
            "notes {w} as retired, and no such model was on the platform: Tenir writes the note as it takes a model off"
        )),
        Some(left) if left.callers != note.callers => Some(format!(
            "notes {w} as retired with other callers than it had: the note is for those who could call it, and lets nobody else reach the door"
        )),
        Some(_) => None,
    }
}

/// What is wrong with the note of a caller that a model dropped, by the
/// platform of the base. The door lets its namespace in, so it has to be one
/// that the door let in for that model already.
fn former_fault(note: &FormerCaller, before: Option<&Platform>) -> Option<String> {
    let (w, caller) = (note.workload(), &note.caller);
    let models = before.map_or(&[][..], |p| p.models.as_slice());
    let mut retired = before.into_iter().flat_map(|p| &p.retired_models);
    let mut former = before.into_iter().flat_map(|p| &p.former_callers);
    if let Some(was) = former.find(|f| f.is_of(note)) {
        return (was != note).then(|| {
            format!(
                "changes the note of {caller}, which {w} dropped: it stays as Tenir wrote it until Tenir drops it"
            )
        });
    }
    if find(models, &w).is_some_and(|m| m.callers.contains(caller)) {
        return None;
    }
    match retired.find(|r| r.workload() == w && r.callers.contains(caller)) {
        Some(retired) if retired.retired == note.dropped => None,
        Some(retired) => Some(format!(
            "notes {caller} as dropped on another day than {w} was retired on, {}: its 30 days are those of that model's note",
            retired.retired.as_str()
        )),
        None => Some(format!(
            "notes {caller} as a former caller of {w}, which it could not call: the note is for one that could, and lets nobody else reach the door"
        )),
    }
}

/// The version whose move from `proving` to `serving` is the whole change
/// from `was` to `entry`: the model lets its callers in.
pub(crate) fn opened(was: &PlacedModel, entry: &PlacedModel) -> Option<String> {
    let [version] = was.versions.as_slice() else {
        return None;
    };
    (version.phase == ModelPhase::Proving && opening(was) == *entry).then(|| version.id.clone())
}

/// The newer version that a change moves the callers on to, or takes away
/// after they were taken back from it, and does nothing else, with the step
/// that the change is.
pub(crate) fn moved_on(was: &PlacedModel, entry: &PlacedModel) -> Option<(String, Step)> {
    let step = step(was, entry)?;
    Some((was.versions.last()?.id.clone(), step))
}

/// The older version that a change gives every caller back to, and does
/// nothing else: it answered them all before the newer one came.
pub(crate) fn taken_back(was: &PlacedModel, entry: &PlacedModel) -> Option<String> {
    (was.taken_back().as_ref() == Some(entry)).then(|| was.versions[0].id.clone())
}

/// The version whose number of copies, or by what they follow the callers, is
/// the whole change from `was` to `entry`.
pub(crate) fn copied(was: &PlacedModel, entry: &PlacedModel) -> Option<String> {
    was.copies_changed(entry).map(|v| v.id.clone())
}

/// The version whose move from `fetching` to `proving` is the whole change
/// from `was` to `entry`: its files are in the volume, and its proof begins.
pub(crate) fn fetched(was: &PlacedModel, entry: &PlacedModel) -> Option<String> {
    let fetching = |v: &&ModelVersion| v.phase == ModelPhase::Fetching;
    let id = &was.versions.iter().find(fetching)?.id;
    (beginning(was, id) == *entry).then(|| id.clone())
}

/// `was` with version `id` no longer fetched but proven.
fn beginning(was: &PlacedModel, id: &str) -> PlacedModel {
    let mut begun = was.clone();
    for version in begun.versions.iter_mut().filter(|v| v.id == id) {
        version.phase = ModelPhase::Proving;
    }
    begun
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

/// The models that the record places on `cluster`.
fn placed_models<'a>(record: &'a Snapshot, cluster: &Name) -> &'a [PlacedModel] {
    record
        .platforms
        .get(cluster)
        .map_or(&[], |p| p.models.as_slice())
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

/// Every model whose file the record accepts.
fn accepted_models(record: &Snapshot) -> Vec<(&WorkloadRef, &ModelWorkload)> {
    record
        .workloads
        .iter()
        .filter_map(|(w, dir)| Some((w, accepted_model(dir)?)))
        .collect()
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
    charter: Option<&Charter>,
    head: &Snapshot,
    proof: impl Fn(&str) -> Proof,
) -> Vec<String> {
    let w = entry.workload();
    // Before a model goes, or its callers move, its copies follow them no more.
    // Nothing else changes, whatever the record holds of it by then.
    if was.is_some_and(|was| was.is_fixed_by(entry)) {
        return Vec::new();
    }
    let Some(dir) = head.workloads.get(&w) else {
        return vec![format!("places {w}, which the record does not hold")];
    };
    let accepted = &dir.workload;
    let list = match accepted.workload_type {
        WorkloadType::Model => None,
        WorkloadType::Task => Some("a task's: a task is placed under workloads"),
        WorkloadType::Agent => Some("an agent's: an agent is placed under agents"),
        WorkloadType::Service => Some("a service's: a service is placed under services"),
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
    let sizes = charter.and_then(|c| volume_fault(entry, was, c));
    let mut faults = match was {
        None => first_faults(entry, charter),
        // The version on trial goes alone: nothing that stays changes, so
        // there is nothing to hold to the accepted file, which may still
        // ask for the version that failed.
        Some(was) if was.without_tried().as_ref() == Some(entry) => return Vec::new(),
        // So do the callers that are taken back to the version that answered
        // them before: it has its proof, and nothing more runs.
        Some(was) if taken_back(was, entry).is_some() => return Vec::new(),
        // So does a step of the callers to a newer version. The file may ask
        // for the next one by then, which waits until they are all there.
        Some(was) if step(was, entry).is_some() => {
            let mut faults = step_faults(entry, was, proof);
            if !holds_no_more(was, entry) {
                faults.extend(gpu_faults(Some(was), entry, model));
            }
            return faults;
        }
        Some(was) => move_faults(entry, was, charter, proof),
    };
    faults.extend(sizes);
    // The versions stay as they are, so what the file asks of a version is
    // not this change's to meet: the file may ask for one that failed its
    // proof, and what it says of the callers is placed all the same.
    let stays = was.is_some_and(|was| same_versions(was, entry));
    // The file may promise by now what nothing proved: each version that stays
    // keeps the classes it has.
    let keeps = stays && was.is_some_and(|was| same_classes(was, entry));
    let mut differs = entry.differs(accepted);
    // A model that answers keeps the name that its callers send.
    let named = was.is_some_and(|was| was.served_name == entry.served_name && was.answers());
    // Its callers follow the file in a change of their own, which may wait for
    // a person: until then every other change leaves them as they are.
    let admits = was.is_some_and(|was| was.callers == entry.callers && was.answers());
    differs.retain(|field| match *field {
        "serve.callers" => !admits,
        "model.source" => !stays,
        "model.name" => !named,
        "traffic" => !keeps,
        _ => true,
    });
    if !differs.is_empty() {
        faults.push(format!(
            "places {w} with another {} than its accepted file",
            differs.join(", ")
        ));
    }
    if !was.is_some_and(|was| takes_no_more(was, entry)) {
        faults.extend(gpu_faults(was, entry, model));
    }
    if !stays {
        faults.extend(length_faults(entry, model));
    }
    faults
}

/// Whether the two are one version: every setting is the same. The id alone
/// does not say so, since other settings can be found that give it.
fn same_version(a: &ModelVersion, b: &ModelVersion) -> bool {
    // Each field is named, so that one that is added later does not build
    // before someone says here whether it makes another version.
    let ModelVersion {
        id,
        source,
        gpu: ModelGpu { kind, count },
        max_model_len,
        router,
        cpu_tier,
        kv_cache,
        mtp,
        // What it is held to is told apart where it counts.
        classes: _,
        replicas: _,
        weight: _,
        phase: _,
    } = a;
    *id == b.id
        && *source == b.source
        && *kind == b.gpu.kind
        && *count == b.gpu.count
        && *max_model_len == b.max_model_len
        && *router == b.router
        && *cpu_tier == b.cpu_tier
        && *kv_cache == b.kv_cache
        && *mtp == b.mtp
}

/// Whether each version of the entry was there, in its phase and with its
/// weight.
fn none_moves(was: &PlacedModel, entry: &PlacedModel) -> bool {
    entry.versions.iter().all(|v| {
        was.versions
            .iter()
            .any(|b| same_version(b, v) && b.phase == v.phase && b.weight == v.weight)
    })
}

/// Whether the entry has the versions it had, each in its phase and with its
/// weight. The number of copies may differ.
fn same_versions(was: &PlacedModel, entry: &PlacedModel) -> bool {
    was.versions.len() == entry.versions.len() && none_moves(was, entry)
}

/// Whether each version that was there is held to the classes it had.
fn same_classes(was: &PlacedModel, entry: &PlacedModel) -> bool {
    entry.versions.iter().all(|v| {
        let mut before = was.versions.iter().filter(|b| same_version(b, v));
        before.all(|b| was.classes_for(b) == entry.classes_for(v))
    })
}

/// Whether the entry has only versions that were there and did not move, and
/// takes no more GPUs of any type than it did. What the file says of the GPUs
/// by now does not hold back what else changes, such as a caller that goes.
fn takes_no_more(was: &PlacedModel, entry: &PlacedModel) -> bool {
    none_moves(was, entry) && holds_no_more(was, entry)
}

/// Whether the entry holds no more GPUs of any type than it did.
fn holds_no_more(was: &PlacedModel, entry: &PlacedModel) -> bool {
    let before = held_by_entry(was);
    held_by_entry(entry)
        .iter()
        .all(|(gpu, held)| before.get(gpu).is_some_and(|b| held <= b))
}

/// The step that the change is, when it moves the callers one step on to a
/// newer version, or takes away the one that answers none of them any more,
/// and does nothing else.
fn step(was: &PlacedModel, entry: &PlacedModel) -> Option<Step> {
    let (step, next) = was.next_step()?;
    (next == *entry).then_some(step)
}

/// What is wrong with such a step, by the record alone: no caller gets to a
/// version whose proof did not pass.
fn step_faults(
    entry: &PlacedModel,
    was: &PlacedModel,
    proof: impl Fn(&str) -> Proof,
) -> Vec<String> {
    let opens = was.next_step().filter(|(step, _)| *step == Step::Opens);
    let newer = opens.and_then(|_| was.versions.last());
    newer
        .and_then(|v| proof_fault(&entry.workload(), &v.id, proof(&v.id)))
        .into_iter()
        .collect()
}

/// Why the callers of the model may not get to version `id`: it does not
/// have the proof that lets them in.
fn proof_fault(w: &WorkloadRef, id: &str, proof: Proof) -> Option<String> {
    let Proof::Missing(why) = proof else {
        return None;
    };
    Some(format!(
        "lets the callers of {w} in to version {id}, {why}: a version serves from the change that records its passed proof, the changelog entry {}<number> with the outcome done and passed steps: one for each class with an slo, named after the class, and for a model with several classes the step {CLASSES_TOGETHER}",
        proof_stem(w, id)
    ))
}

/// The change that moves the callers of the model on, as a sentence ends that
/// refused another one.
fn step_to_come(was: &PlacedModel) -> String {
    let rule = "the callers of a model move to a newer version in steps, each a change that does nothing else";
    let (Some((step, next)), Some(newer)) = (was.next_step(), was.versions.last()) else {
        return format!(
            "{rule}, and no version of it is proven beside the one that serves. A newer one is placed beside it first, as proving or fetching, with a weight of 0"
        );
    };
    let id = &newer.id;
    let weights = || {
        let each = next.versions.iter();
        let each = each.map(|v| format!("{} for {}", v.weight, v.id));
        each.collect::<Vec<_>>().join(" and ")
    };
    match step {
        Step::Opens => format!(
            "{rule}. The next one lets them in to version {id}, with its passed proof and the weights {}",
            weights()
        ),
        Step::Grows => format!("{rule}. The next one gives version {id} one copy more"),
        Step::Shifts => format!("{rule}. The next one sets the weights {}", weights()),
        Step::Ends => format!(
            "{rule}. The next one takes version {} away, which is leaving",
            was.versions[0].id
        ),
        Step::Clears => format!(
            "{rule}, and those of this one were taken back to version {}. The next change takes version {id} away, which is leaving",
            was.versions[0].id
        ),
    }
}

/// A model comes with one version, which answers nobody until it is proven.
fn first_faults(entry: &PlacedModel, charter: Option<&Charter>) -> Vec<String> {
    let w = entry.workload();
    let mut faults = comes_faults(&w, charter, &entry.versions);
    faults.extend(later_settings(&w, &entry.versions));
    if entry.versions.len() > 1 {
        faults.push(format!(
            "places {w} for the first time with {} versions: a model comes with one, and another is proven beside it once it serves",
            entry.versions.len()
        ));
    }
    faults
}

/// A version that comes is proven first, and its files are fetched before
/// that where the charter keeps them in a volume. They are in no volume that
/// Tenir makes for a model.
fn comes_faults<'a>(
    w: &WorkloadRef,
    charter: Option<&Charter>,
    versions: impl IntoIterator<Item = &'a ModelVersion>,
) -> Vec<String> {
    let versions: Vec<&ModelVersion> = versions.into_iter().collect();
    let cleared = versions.iter().filter_map(|v| {
        let why = from_a_volume_of_tenir(&v.source)?;
        Some(format!(
            "brings version {} of {w}, whose source {why}: its team changes model.source in workloads/{w}/workload.yaml first",
            v.id
        ))
    });
    versions
        .iter()
        .filter_map(|v| {
            let brings = format!("brings version {} of {w} as {}", v.id, v.phase.as_str());
            let fetches = charter.is_some_and(|c| c.fetches(&v.source));
            match (v.phase, fetches) {
                (ModelPhase::Fetching, true) | (ModelPhase::Proving, false) => None,
                (ModelPhase::Proving | ModelPhase::Serving | ModelPhase::Leaving, true) => {
                    Some(format!(
                        "{brings}: the charter keeps the models' files in a volume (checkpoints.storageClass), so a version comes as fetching, with a weight of 0, and is proven in a second change, once its files are there"
                    ))
                }
                (ModelPhase::Fetching, false) if v.source.is_a_volume() => Some(format!(
                    "{brings}, and its files are in a volume already, {}, so nothing would be fetched: it comes as proving, with a weight of 0",
                    v.source
                )),
                (ModelPhase::Fetching, false) => Some(format!(
                    "{brings}, and the charter names no class for a volume of files (checkpoints.storageClass), so nothing would be fetched: a version comes as proving there, with a weight of 0, and each copy fetches its own files"
                )),
                (ModelPhase::Serving | ModelPhase::Leaving, false) => Some(format!(
                    "{brings}: a version comes as proving, with a weight of 0, and answers no caller until its proof passes"
                )),
            }
        })
        .chain(cleared)
        .collect()
}

/// What is wrong with the size of the volume that Tenir fetches the model's
/// files into. A model comes with the one that the charter gives. After that
/// it is the model's: a charter that changes, up or down, moves no volume.
fn volume_fault(
    entry: &PlacedModel,
    was: Option<&PlacedModel>,
    charter: &Charter,
) -> Option<String> {
    let w = entry.workload();
    let had = was.and_then(|was| was.volume_size.as_ref());
    let given = charter.volume_size(&entry.versions);
    let from = format!(
        "two of the largest model that one node's GPUs hold (gpus.<type>.memory times perNode in charter/{}.yaml)",
        charter.cluster
    );
    let (size, given): (&Quantity, Quantity) = match (&entry.volume_size, given) {
        (None, None) => return None,
        (None, Some(given)) => {
            return Some(match had {
                Some(had) => format!(
                    "takes the volumeSize of {w} out, and its files are in that volume: it stays {had}"
                ),
                None => format!(
                    "places {w} without a volumeSize, and Tenir fetches its files into a volume: the entry says how large it is, {given}, which is {from}"
                ),
            });
        }
        // That it is fetched for nothing is told already.
        (Some(_), None)
            if entry
                .versions
                .iter()
                .any(|v| v.phase == ModelPhase::Fetching) =>
        {
            return None;
        }
        (Some(_), None) => {
            return Some(format!(
                "places {w} with a volumeSize, and Tenir fetches none of its files into a volume: leave it out"
            ));
        }
        (Some(size), Some(given)) => (size, given),
    };
    let Some(had) = had else {
        return (*size != given).then(|| {
            format!(
                "places {w} with a volume of {size}, and the charter gives it {given}: a model comes with {from}"
            )
        });
    };
    if size < had {
        return Some(format!(
            "makes the volume of {w} smaller, {size} instead of {had}: a volume never gets smaller, whatever the charter gives by now, so its size stays. If the cluster refused to make it that large, ops set allowVolumeExpansion: true on its StorageClass. For a smaller one, the team retires {w}, and declares it again once Tenir has taken it off"
        ));
    }
    let comes = entry.versions.iter().any(|v| {
        charter.fetches(&v.source)
            && was.is_some_and(|was| was.versions.iter().all(|b| !same_version(b, v)))
    });
    if size > had && !comes {
        return Some(format!(
            "makes the volume of {w} larger, {size} instead of {had}, and brings no version whose files go there: its size stays until one comes"
        ));
    }
    if size > had && given <= *had {
        return Some(format!(
            "makes the volume of {w} larger, {size} instead of {had}, and the charter gives no more than {given}: its size stays"
        ));
    }
    if size > had && *size != given {
        return Some(format!(
            "makes the volume of {w} larger, {size} instead of {had}, and the charter gives {given}: a version that comes keeps the size, or raises it to what the charter gives, {from}"
        ));
    }
    // The charter had smaller GPUs when the model came, or said too little of
    // them.
    let least = charter.volume_for(was, &entry.versions)?;
    let needs = least.needs?;
    (*size < least.size).then(|| {
        format!(
            "brings a version of {w} into its volume of {size}, and the files of its versions may take {needs}, the memory of the GPUs that they run on: raise its volumeSize to what the charter gives, {given}. Where its StorageClass lets no volume grow, bring a version on fewer or smaller GPUs, or retire {w} and declare it again once Tenir has taken it off"
        )
    })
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
    charter: Option<&Charter>,
    proof: impl Fn(&str) -> Proof,
) -> Vec<String> {
    let w = entry.workload();
    let before = |v: &ModelVersion| was.versions.iter().find(|b| same_version(b, v));
    let swapped: Vec<String> = entry
        .versions
        .iter()
        .filter_map(|v| {
            let old = was.versions.iter().find(|b| b.id == v.id)?;
            let changed: Vec<String> = changed_fields(old, v, &["gpu"])
                .into_iter()
                .filter(|f| !matches!(f.as_str(), "replicas" | "weight" | "phase"))
                .collect();
            (!same_version(old, v)).then(|| {
                format!(
                    "changes the {} of version {} of {w} and keeps its id: an id stands for the settings that its version came with. Other settings are another version, which is proven first, under an id of its own",
                    changed.join(", "),
                    v.id
                )
            })
        })
        .collect();
    if !swapped.is_empty() {
        return swapped;
    }
    let come = || entry.versions.iter().filter(|v| before(v).is_none());
    let mut faults = comes_faults(&w, charter, come());
    let first = !was.answers();
    if first {
        faults.extend(later_settings(&w, come()));
    }
    if was.answers() && was.classes != entry.classes {
        faults.push(format!(
            "changes the classes of {w} while it answers its callers: a new class or promise needs a proof first. A version that is tried beside the one that serves has it as classes of its own, and the callers get it once that version answers all of them"
        ));
    }
    for (version, old) in entry.versions.iter().filter_map(|v| Some((v, before(v)?))) {
        let id = &version.id;
        if old.classes != version.classes {
            faults.push(format!(
                "changes the classes of version {id} of {w}: a version keeps the ones that it came with, as it keeps its settings. One that is held to others is tried anew, once this one is gone"
            ));
        }
        if old.phase == version.phase && old.weight == version.weight {
            continue;
        }
        let (from, to) = (old.phase.as_str(), version.phase.as_str());
        match (old.phase, version.phase) {
            (ModelPhase::Fetching, ModelPhase::Proving) => {
                let more = changed_beside(&beginning(was, id), entry);
                if !more.is_empty() {
                    faults.push(format!(
                        "makes version {id} of {w} proving, now that its files are fetched, and changes its {} too: that change moves the version from fetching to proving, and does nothing else",
                        more.join(", ")
                    ));
                }
            }
            (ModelPhase::Fetching, ModelPhase::Serving | ModelPhase::Leaving) => {
                faults.push(format!(
                    "makes version {id} of {w} {to}, and it is fetching: a version is proven once its files are there, and answers no caller until its proof passes"
                ));
            }
            (
                ModelPhase::Proving | ModelPhase::Serving | ModelPhase::Leaving,
                ModelPhase::Fetching,
            ) => faults.push(format!(
                "makes version {id} of {w} fetching, and it is {from}: the files of a version are fetched once, before it is proven, and no phase leads back to that"
            )),
            (ModelPhase::Proving, ModelPhase::Serving) if first => {
                faults.extend(proof_fault(&w, id, proof(id)));
                let more = changed_beside(&opening(was), entry);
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
            (ModelPhase::Fetching, ModelPhase::Fetching)
            | (
                ModelPhase::Proving,
                ModelPhase::Proving | ModelPhase::Serving | ModelPhase::Leaving,
            )
            | (
                ModelPhase::Serving,
                ModelPhase::Proving | ModelPhase::Serving | ModelPhase::Leaving,
            )
            | (ModelPhase::Leaving, ModelPhase::Serving | ModelPhase::Leaving) => {
                faults.push(format!(
                    "moves version {id} of {w} from {from}, with a weight of {}, to {to}, with a weight of {}: {}",
                    old.weight,
                    version.weight,
                    step_to_come(was)
                ));
            }
        }
    }
    for gone in was
        .versions
        .iter()
        .filter(|v| !v.phase.on_trial())
        .filter(|v| entry.versions.iter().all(|e| !same_version(e, v)))
    {
        faults.push(format!(
            "removes version {} of {w}, which is {}: {}. To take the whole model off, its team retires it, by removing workloads/{w}/",
            gone.id,
            gone.phase.as_str(),
            step_to_come(was)
        ));
    }
    if entry.versions.len() > 1 && !entry.answers() {
        faults.push(format!(
            "proves {} versions of {w} at once, and none serves: the new one takes the place of the one before it",
            entry.versions.len()
        ));
    }
    // By that order the record tells which of two takes over from the other.
    let came = |v: &ModelVersion| match v.phase {
        ModelPhase::Leaving => 0,
        ModelPhase::Serving => 1,
        ModelPhase::Proving | ModelPhase::Fetching => 2,
    };
    let at = |v: &ModelVersion| was.versions.iter().position(|b| same_version(b, v));
    let stay: Vec<usize> = entry.versions.iter().filter_map(at).collect();
    // A version whose callers were taken back leaves, and stays where it was.
    let sorted = entry.versions.is_sorted_by_key(came) || same_versions(was, entry);
    let in_order = sorted && stay.is_sorted();
    if faults.is_empty() && !in_order {
        faults.push(format!(
            "lists the versions of {w} in another order than they came: the one that leaves is first, then the one that serves, then the one that is tried"
        ));
    }
    faults
}

/// What a change that moves one version and does nothing else changes
/// besides, by the names in the entry. `moved` is the entry as that change
/// alone makes it.
fn changed_beside(moved: &PlacedModel, entry: &PlacedModel) -> Vec<String> {
    if moved == entry {
        return Vec::new();
    }
    let mut more: Vec<String> = changed_fields(moved, entry, &[])
        .into_iter()
        .filter(|f| f != "versions")
        .collect();
    if moved.versions != entry.versions {
        let same = moved.versions.len() == entry.versions.len();
        let inside = moved.versions.iter().zip(&entry.versions);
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
/// file allows, and only the types it names. A type that it names no more may
/// stay for a version that already serves on it, while another one is tried.
fn gpu_faults(
    was: Option<&PlacedModel>,
    entry: &PlacedModel,
    model: &ModelWorkload,
) -> Vec<String> {
    let w = entry.workload();
    let before = was.map(held_by_entry).unwrap_or_default();
    let served = |v: &ModelVersion| {
        let mut before = was.into_iter().flat_map(|was| &was.versions);
        before.any(|b| b.phase == ModelPhase::Serving && same_version(b, v))
    };
    held_by_entry(entry)
        .into_iter()
        .filter_map(|(gpu, count)| match model.gpus.get(gpu) {
            None if before.get(gpu).is_some_and(|held| count <= *held)
                && running_on(&entry.versions, gpu).all(served) =>
            {
                None
            }
            None => Some(format!(
                "places {w} on {count} {gpu}, a type that its accepted file does not name: as long as a version runs on {gpu}, the file names it under allocation.gpus"
            )),
            Some(allowed) if count > u128::from(*allowed) => {
                let allowed = u128::from(*allowed);
                let least = least_of(&entry.versions, gpu);
                // What was there takes this much already, whatever comes.
                let stays = |v: &&ModelVersion| {
                    was.is_some_and(|was| was.versions.iter().any(|b| same_version(b, v)))
                };
                let kept = least_of(entry.versions.iter().filter(stays), gpu);
                let on: Vec<&ModelVersion> = running_on(&entry.versions, gpu).collect();
                let accept = "or have its team accept more under allocation.gpus";
                let how = match on.as_slice() {
                    _ if least <= allowed => format!("run fewer copies, {accept}"),
                    _ if kept > allowed => format!(
                        "what it had there takes {kept} with one copy of each version, so leave its versions and copies as they are, {accept}"
                    ),
                    [v] => format!(
                        "one copy of its version {} takes {least}, so it needs a version with fewer in each copy, {accept}",
                        v.id
                    ),
                    _ => format!(
                        "one copy of each of its {} versions there takes {least}, so it needs one version less there, {accept}",
                        on.len()
                    ),
                };
                Some(format!(
                    "places {w} on {count} {gpu}, all its versions and copies together, and its accepted file allows {allowed}: {how}"
                ))
            }
            Some(_) => None,
        })
        .collect()
}

/// One copy runs on one node, so it has no more GPUs than a node does.
fn node_faults(entry: &PlacedModel, was: Option<&PlacedModel>, charter: &Charter) -> Vec<String> {
    let w = entry.workload();
    let cluster = &charter.cluster;
    entry
        .versions
        .iter()
        // The ones that stay were held to it when they came.
        .filter(|v| was.is_none_or(|was| was.versions.iter().all(|b| !same_version(b, v))))
        .filter_map(|v| {
            let (gpu, count) = (&v.gpu.kind, v.gpu.count);
            let node = charter.gpus.get(gpu)?.per_node;
            (count > node).then(|| {
                format!(
                    "places {w} with version {}, one copy of which has {count} {gpu}, and a node of {cluster} has {node} (gpus.{gpu}.perNode in charter/{cluster}.yaml): a copy runs on one node, so it needs a version with {node} or fewer in each copy",
                    v.id
                )
            })
        })
        .collect()
}

/// An entry that takes more GPUs of a type than it did leaves the team's
/// models, all that are on the cluster together, inside the team's share, or
/// inside what its accepted files allow: ops approve a file beyond the share.
/// A model holds more than its file allows while it is retired and not yet
/// off, and after its team lowered it.
fn team_faults(
    entry: &PlacedModel,
    was: Option<&PlacedModel>,
    charter: Option<&Charter>,
    head: &Snapshot,
    cluster: &Name,
) -> Vec<String> {
    let (w, team) = (entry.workload(), &entry.team);
    let before = was.map(held_by_entry).unwrap_or_default();
    let mine: Vec<&PlacedModel> = placed_models(head, cluster)
        .iter()
        .filter(|m| m.team == *team)
        .collect();
    let files = accepted_models(head).into_iter();
    let files = gpus_of(
        files
            .filter(|(f, _)| f.team == *team)
            .map(|(_, model)| model),
    );
    let allowed_to = |w: &WorkloadRef, gpu: &Name| {
        let model = head.workloads.get(w).and_then(accepted_model);
        model.map(|m| m.gpus.get(gpu).copied().map_or(0, u128::from))
    };
    let mut faults = Vec::new();
    for (gpu, held) in held_by_entry(entry) {
        // An entry beyond its own file is told so, and has to shrink itself.
        let itself = allowed_to(&w, gpu).is_none_or(|allowed| held > allowed);
        if itself || held <= before.get(gpu).copied().unwrap_or(0) {
            continue;
        }
        let of = |m: &PlacedModel| held_by_entry(m).get(gpu).copied().unwrap_or(0);
        let together: u128 = mine.iter().map(|m| of(m)).sum();
        let share = charter.map_or(0, |c| share_of(c, team, gpu));
        let files = files.get(gpu).copied().unwrap_or(0);
        if together <= u128::from(share.max(files)) {
            continue;
        }
        let first: Vec<String> = mine
            .iter()
            .filter_map(|m| {
                let (other, holds) = (m.workload(), of(m));
                // One whose files are fetched has no copy yet.
                let mut on = running_on(&m.versions, gpu);
                let runs = if on.all(|v| v.phase == ModelPhase::Fetching) {
                    "is to run"
                } else {
                    "still runs"
                };
                let Some(allowed) = allowed_to(&other, gpu) else {
                    return (holds > 0).then(|| format!(
                        "{other} {runs} on {holds}, and the record no longer accepts it: Tenir takes it off first"
                    ));
                };
                let least = least_of(&m.versions, gpu);
                (holds > allowed).then(|| {
                    let how = if least <= allowed {
                        "Tenir runs fewer copies of it first".to_owned()
                    } else {
                        format!("it has to come down to {allowed} first, and one copy of each of its versions takes {least}")
                    };
                    format!("{other} {runs} on {holds}, and its accepted file allows {allowed}: {how}")
                })
            })
            .collect();
        faults.push(format!(
            "places {w} on {held} {gpu}, which makes {together} for all of {team}'s models on {cluster}: the charter gives them {share} (allocations.{team}.gpus), and their accepted files allow {files}. {}",
            first.join(". ")
        ));
    }
    faults
}

/// How many copies serve, and by what they follow the callers, is worked out
/// from what the record accepts and from the proof of the version, and no
/// change says anything else. An entry that leaves both as they were is not
/// held to it: its file or the share may have changed since.
fn copies_faults(
    entry: &PlacedModel,
    was: Option<&PlacedModel>,
    charter: Option<&Charter>,
    head: &Snapshot,
    cluster: &Name,
) -> Vec<String> {
    // A way back is urgent, and drops what scales the version that the callers
    // leave: what it is to be is told by the entry alone.
    if was.is_some_and(|was| taken_back(was, entry).is_some()) {
        return Vec::new();
    }
    let w = entry.workload();
    let same = was.map_or(&None, |was| &was.scaling) == &entry.scaling;
    let alone = was.is_some_and(|was| was.copies_changed(entry).is_some());
    if !same && !alone {
        return vec![format!(
            "changes by what the copies of {w} follow its callers, and more of it: that change does nothing else"
        )];
    }
    let serves = was.and_then(PlacedModel::answers_all);
    let (Some(was), Some(version), Some(charter)) = (was, serves, charter) else {
        return Vec::new();
    };
    // A step of the callers to another version is told apart by itself.
    let stays = |v: &&ModelVersion| v.id == version.id && v.phase == version.phase;
    let Some(now) = entry.versions.iter().find(stays) else {
        return Vec::new();
    };
    let runs = now.replicas;
    if same && runs == version.replicas {
        return Vec::new();
    }
    let gpu = &version.gpu;
    let room = scaling::room(head, cluster, charter, was, version);
    let copies = scaling::due(head, cluster, charter, was, version);
    let before = was.held_before(version);
    // Before it goes, or its callers move, its number is fixed at what runs.
    let least = was.scaling.as_ref().map(|scaling| scaling.least);
    if was.is_fixed_by(entry) && least.is_some_and(|least| runs >= least) {
        return Vec::new();
    }
    let Some(copies) = copies else {
        // What it holds beyond its file is told as such.
        return least
            .filter(|least| was.is_fixed_by(entry) && runs < *least)
            .map(|least| {
                format!("fixes the copies of {w} at {runs}, and {least} run at least until it goes")
            })
            .into_iter()
            .collect();
    };
    let free = match before {
        Some(before) => format!(
            ", and version {} keeps its {} until it goes",
            before.id, before.replicas
        ),
        None if copies.keeps_one_free => {
            ", and the GPUs of one more stay free to try a new version".to_owned()
        }
        None => String::new(),
    };
    let why = format!(
        "its accepted file and the share of {} leave it {} {}, a copy takes {}{free}",
        entry.team, room.kept, gpu.kind, gpu.count
    );
    let Some(scaling) = &entry.scaling else {
        // Its callers are about to move: both versions run as many copies as
        // the calls need then, and fewer than usual where only that fits.
        let newer = entry.tried().filter(|v| v.phase == ModelPhase::Proving);
        let both = newer.map(|newer| {
            let fit = scaling::fit_both(head, cluster, charter, entry, version, newer);
            fit.max(1)
        });
        let least = both.map_or(copies.least, |both| copies.least.min(both));
        return if runs > copies.most {
            vec![format!(
                "runs {runs} copies of {w}, and {} at most may run: {why}",
                copies.most
            )]
        } else if runs < least && runs < version.replicas {
            vec![format!(
                "runs {runs} of the {} copies of {w}, and {least} run at least: {why}",
                version.replicas
            )]
        } else {
            Vec::new()
        };
    };
    let mut faults = Vec::new();
    if (scaling.least, runs) != (copies.least, copies.most) {
        faults.push(format!(
            "runs between {} and {runs} copies of {w}, and it is between {} and {}: {why}",
            scaling.least, copies.least, copies.most
        ));
    }
    let measured = scaling::measured(head, cluster, entry, version);
    match scaling::threshold(measured) {
        None => faults.push(format!(
            "has the copies of {w} follow its callers, and the last proof of version {} that passed does not say the most calls that one copy holds at a time (the check {}): a number that nobody measured is not written",
            version.id,
            scaling::IN_FLIGHT
        )),
        Some(calls) if calls != scaling.calls_per_copy => faults.push(format!(
            "has one more copy of {w} come with {} calls at a time on each, and it is {calls}: {} out of 100 of what one copy held in the proof of version {}",
            scaling.calls_per_copy,
            scaling::HEADROOM,
            version.id
        )),
        Some(_) => {}
    }
    faults
}

/// Those of the versions that have a copy on GPUs of the type.
fn running_on<'a>(
    versions: impl IntoIterator<Item = &'a ModelVersion>,
    gpu: &Name,
) -> impl Iterator<Item = &'a ModelVersion> {
    versions
        .into_iter()
        .filter(move |v| v.gpu.kind == *gpu && v.replicas > 0)
}

/// The least GPUs of the type that these versions of a model can come down
/// to: one copy of each that runs.
fn least_of<'a>(versions: impl IntoIterator<Item = &'a ModelVersion>, gpu: &Name) -> u128 {
    running_on(versions, gpu)
        .map(|v| u128::from(v.gpu.count))
        .sum()
}

/// The GPUs that a placed model holds, by type, all its versions and copies
/// together.
fn held_by_entry(entry: &PlacedModel) -> BTreeMap<&Name, u128> {
    let mut held = BTreeMap::new();
    for (gpu, count) in entry.versions.iter().map(held_by) {
        *held.entry(gpu).or_insert(0) += count;
    }
    held
}

/// The GPUs that a version holds, with all its copies. One whose files are
/// fetched holds none yet, and counts for what it will: nothing is fetched
/// that could not be placed.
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
        classes: _,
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
    let Some((class, shape)) = model
        .traffic
        .iter()
        .map(|(name, class)| (name, &class.shape))
        .max_by_key(|(_, shape)| shape.longest_call())
    else {
        return Vec::new();
    };
    let longest = shape.longest_call();
    let takes = if shape.conversation.is_some() {
        format!(
            "the last call of a conversation of its class {class} takes {longest} tokens at least, the prompt, the answer and what was said before together"
        )
    } else {
        format!(
            "a call of its class {class} takes up to {longest} tokens, the prompt and the answer together"
        )
    };
    let on_trial = entry.versions.iter().any(|v| v.phase.on_trial());
    let asked = |v: &&ModelVersion| match v.phase {
        ModelPhase::Fetching | ModelPhase::Proving => true,
        ModelPhase::Serving => !on_trial,
        ModelPhase::Leaving => false,
    };
    entry.versions.iter().filter(asked)
    .filter(|v| u128::from(v.max_model_len) < longest)
    .map(|v| {
        format!(
            "places {w} with version {}, whose maxModelLen is {}, and {takes}: it needs a version with a maxModelLen of {longest} at least, or a shorter shape in its accepted file",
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

/// What the change says of the proof of version `id`: the last one of them
/// decides. The proof is recorded by the change itself: one that `main` holds
/// already was made for what the record said then. It has a step for each
/// class that is promised something, named after the class, and one for all
/// classes together where the model has more than one: each may keep its
/// promise alone and miss it beside the others. Any other step says what else
/// the proof cost, and decides nothing. That those steps measured
/// the promises that the entry has now is not in the entry of the changelog:
/// the keeper that proves a model has to see to it, as it does for the proof
/// of an agent.
fn proof(base: &Snapshot, head: &Snapshot, cluster: &Name, entry: &PlacedModel, id: &str) -> Proof {
    let w = entry.workload();
    let stem = proof_stem(&w, id);
    let number = |key: &(Name, Id)| {
        let n = key.1.as_str().strip_prefix(&stem)?;
        let digits = !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        // Without a leading zero, the longer number is the higher one.
        (digits && !n.starts_with('0')).then(|| (n.len(), n.to_owned()))
    };
    let last = head
        .changelog
        .iter()
        // Two teams and models can share a stem: the entry says whose it is.
        .filter(|(key, recorded)| key.0 == *cluster && recorded.workloads.contains(&w))
        .filter_map(|(key, recorded)| Some((number(key)?, key, recorded)))
        .max_by(|a, b| a.0.cmp(&b.0));
    let Some((_, key, recorded)) = last else {
        return Proof::Missing("with no proof of it".to_owned());
    };
    let name = &key.1;
    let earlier = base.changelog.get(key).is_some_and(|b| b.outcome.is_some());
    // The steps of the classes that are promised something, and of all
    // together. Another is of a class that is not judged, or of one that the
    // model had when its Job ran and has no more.
    let classes = version_classes(entry, id);
    let mut steps = last_results(recorded);
    let passed = |r: &Option<changelog::StepResult>| *r == Some(changelog::StepResult::Passed);
    let promised = |c: &&PlacedClass| c.promise.slo().is_some();
    let several = classes.len() > 1;
    steps.retain(|id, _| {
        let of_a_class = |c: &PlacedClass| c.name == **id;
        let mut judged = classes.iter().filter(promised);
        judged.any(of_a_class) || (several && id.as_str() == CLASSES_TOGETHER)
    });
    let mut unproven: Vec<String> = Vec::new();
    let without = |c: &&PlacedClass| !steps.contains_key(&c.name);
    for class in classes.iter().filter(promised).filter(without) {
        unproven.push(format!("for its class {}", class.name));
    }
    if several && !steps.keys().any(|id| id.as_str() == CLASSES_TOGETHER) {
        unproven.push(format!("called {CLASSES_TOGETHER}"));
    }
    Proof::Missing(if recorded.outcome.is_none() {
        format!("and its proof {name} is not over")
    } else if recorded.outcome != Some(changelog::Outcome::Done) || !steps.values().all(passed) {
        format!("and its proof {name} did not pass")
    } else if earlier {
        format!("and its proof {name} was recorded by an earlier change")
    } else if !unproven.is_empty() {
        format!(
            "and its proof {name} has no step {}",
            unproven.join(" and none ")
        )
    } else {
        return Proof::Passed;
    })
}

/// The classes that version `id` was to be proven for.
fn version_classes<'a>(entry: &'a PlacedModel, id: &str) -> &'a [PlacedClass] {
    let version = entry.versions.iter().find(|v| v.id == id);
    version.map_or(&entry.classes, |v| entry.classes_for(v))
}

/// The result of each step of a proof, at its last try.
fn last_results(
    entry: &changelog::ChangelogEntry,
) -> BTreeMap<&Name, Option<changelog::StepResult>> {
    entry.steps.iter().map(|s| (&s.id, s.result)).collect()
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

    /// Has the file of `answers` and the share of its team give it three GPUs, so
    /// that two copies run and the third stays free.
    fn for_two_copies(record: &mut Snapshot) {
        let gpu = Name::new("nvidia-h100-80gb").unwrap();
        accepted(record).gpus = BTreeMap::from([(gpu.clone(), 3)]);
        let charter = record.charters.get_mut(&lab()).unwrap();
        let growth = Name::new("growth").unwrap();
        let share = charter.allocations.get_mut(&growth).unwrap();
        share.gpus.insert(gpu, 3);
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

        // A class that is promised nothing stops nobody, whatever its step
        // says, and neither does one that the model has no more.
        for class in ["batch", "notes"] {
            let other = PROOF.replace(
                "outcome: done",
                &format!("  - id: {class}\n    summary: no result\n    startedAt: 2026-11-21T08:30:00Z\n    finishedAt: 2026-11-21T08:40:00Z\n    result: failed\noutcome: done"),
            );
            let (base, head, _) = opened_with(id, &other);
            assert_eq!(faults(&base, &head), Vec::<String>::new());
        }

        // Its two classes were never sent together, or did not pass so.
        let (alone, both) = PROOF.split_at(PROOF.find("  - id: all-classes").unwrap());
        let (base, head, _) = opened_with(id, &format!("{alone}outcome: done\n"));
        let said = faults(&base, &head);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(
            said[0].contains("has no step called all-classes-at-the-same-time:"),
            "{said:#?}"
        );
        let missed = both.replace("result: passed", "result: failed");
        let (base, head, _) = opened_with(id, &format!("{alone}{missed}"));
        assert!(faults(&base, &head)[0].contains("did not pass"));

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
        assert!(faults(&base, &head)[0].contains(
            "has no step for its class chat and none called all-classes-at-the-same-time:"
        ));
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
        // With none on trial, the one that serves is held to it, in a change
        // that does more than drop the one that was.
        let mut fewer = head.clone();
        entry(&mut fewer).versions.truncate(1);
        entry(&mut fewer).versions[0].replicas = 2;
        let mut beside = tree("models-beside");
        for record in [&mut beside, &mut fewer] {
            for_two_copies(record);
        }
        let said = faults(&beside, &fewer);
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
        // So it does where more copies serve than its GPUs give by now, and so
        // does a caller.
        let (mut more, mut gone) = (base.clone(), head.clone());
        for record in [&mut more, &mut gone] {
            entry(record).versions[0].replicas = 2;
        }
        assert_eq!(faults(&more, &gone), Vec::<String>::new());
        let mut without = more.clone();
        entry(&mut without).callers.pop();
        accepted(&mut without).callers.pop();
        assert_eq!(faults(&more, &without), Vec::<String>::new());
        // With anything else, the entry is held to the file.
        for record in [&mut base, &mut head] {
            for_two_copies(record);
        }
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

    /// The file asks for a checkpoint that failed its proof, and the version
    /// of the one before serves: what the file says of the callers, and a
    /// copy more, are placed all the same. A change of the versions is held
    /// to the file's source and to its longest call.
    #[test]
    fn a_caller_goes_though_the_file_asks_for_a_checkpoint_that_failed() {
        let mut base = tree("models-serving");
        let longer = include_str!(
            "../../../fixtures/records/trees/models-accepted/workloads/growth/answers/workload.yaml"
        )
        .replace(
            "9c925d64d72725edaf899c6cb9c377fd0709d9c5",
            "1111111111111111111111111111111111111111",
        )
        .replace("4000-30000", "4000-200000");
        base.workloads.get_mut(&answers()).unwrap().workload =
            tenir_record::parse::from_yaml(&longer).unwrap();
        accepted(&mut base).callers.pop();
        let mut head = base.clone();
        entry(&mut head).callers.pop();
        assert_eq!(faults(&base, &head), Vec::<String>::new());
        for record in [&mut base, &mut head] {
            for_two_copies(record);
        }
        entry(&mut head).versions[0].replicas = 2;
        assert_eq!(faults(&base, &head), Vec::<String>::new());

        // Its server goes by the name that it was started with, and only what
        // serves keeps one that its file no longer has.
        let another = Some(Name::new("another").unwrap());
        let (mut was, mut renamed) = (base.clone(), head.clone());
        accepted(&mut was).name.clone_from(&another);
        accepted(&mut renamed).name.clone_from(&another);
        assert_eq!(faults(&was, &renamed), Vec::<String>::new());
        entry(&mut renamed).served_name = Name::new("a-third").unwrap();
        assert_eq!(
            faults(&was, &renamed),
            ["places growth/answers with another model.name than its accepted file"]
        );

        // Everything else of the entry is held as ever.
        let mut other = head.clone();
        entry(&mut other).callers.pop();
        assert_eq!(
            faults(&base, &other),
            ["places growth/answers with another serve.callers than its accepted file"]
        );
        entry(&mut head).versions[0].replicas = 3;
        assert_eq!(faults(&base, &head).len(), 1);

        // One that opens the model to its callers is held to all of it.
        let mut proving = base.clone();
        let version = &mut entry(&mut proving).versions[0];
        (version.phase, version.weight) = (ModelPhase::Proving, 0);
        let mut open = proving.clone();
        *entry(&mut open) = opening(entry(&mut open));
        let said = faults(&proving, &open).join("\n");
        assert!(said.contains("with another model.source"), "{said}");
        assert!(said.contains("whose maxModelLen is 131072"), "{said}");
    }

    /// A conversation says again what was said before, so its last call is
    /// longer than one prompt and one answer.
    #[test]
    fn a_version_reads_the_last_call_of_a_conversation() {
        let base = tree("models-accepted");
        let mut head = base.clone();
        let placed = tree("models-proving").platforms[&lab()].clone();
        head.platforms.insert(lab(), placed);
        let long = include_str!(
            "../../../fixtures/records/trees/models-accepted/workloads/growth/answers/workload.yaml"
        )
        .replace("output: 300 }", "output: 300, turns: 100, gap: 60s }");
        head.workloads.get_mut(&answers()).unwrap().workload =
            tenir_record::parse::from_yaml(&long).unwrap();
        let length = |head: &mut Snapshot, tokens| {
            let version = &mut entry(head).versions[0];
            version.max_model_len = tokens;
            version.id = version.computed_id();
        };
        // 2000 at first, 100 answers of 300, and 99 times 500 more.
        length(&mut head, 81_500);
        assert_eq!(faults(&base, &head), Vec::<String>::new());
        length(&mut head, 81_499);
        let said = faults(&base, &head);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(
            said[0].contains("whose maxModelLen is 81499, and the last call of a conversation of its class chat takes 81500 tokens at least"),
            "{said:#?}"
        );
    }

    /// The models of a team are counted together when one of them takes more.
    #[test]
    fn a_team_s_models_share_its_gpus_on_the_cluster() {
        let h100 = Name::new("nvidia-h100-80gb").unwrap();
        // Growth's share is two. `answers` runs on `runs` of them and its
        // file allows `allows`; `notes` comes on one, as its file allows.
        let placed = |runs: u32, allows: u32| {
            let mut base = tree("models-serving");
            entry(&mut base).versions[0].replicas = runs;
            accepted(&mut base).gpus = BTreeMap::from([(h100.clone(), allows)]);
            let notes = WorkloadRef::parse("growth/notes").unwrap();
            let file = base.workloads.get_mut(&notes).unwrap();
            let file = file.workload.model.as_mut().unwrap();
            file.gpus = BTreeMap::from([(h100.clone(), 1)]);
            let (callers, classes) = (file.callers.clone(), {
                let versions = Vec::new();
                PlacedModel::of(&notes, &base.workloads[&notes].workload, versions, None)
                    .unwrap()
                    .classes
            });
            let mut head = base.clone();
            let version = tree("models-proving").platforms[&lab()].models[0].versions[0].clone();
            let models = &mut head.platforms.get_mut(&lab()).unwrap().models;
            models.push(PlacedModel {
                team: notes.team,
                served_name: notes.name.clone(),
                name: notes.name,
                callers,
                classes,
                volume_size: None,
                stopped: false,
                scaling: None,
                versions: vec![version],
            });
            (base, head)
        };
        let (base, head) = placed(1, 1);
        assert_eq!(faults(&base, &head), Vec::<String>::new());
        // Lowered, and still on both.
        let (base, head) = placed(2, 1);
        assert_eq!(
            faults(&base, &head),
            [
                "places growth/notes on 1 nvidia-h100-80gb, which makes 3 for all of growth's models on lab: the charter gives them 2 (allocations.growth.gpus), and their accepted files allow 2. growth/answers still runs on 2, and its accepted file allows 1: Tenir runs fewer copies of it first"
            ]
        );
        // Another team's models count on that team.
        let mut others = head.clone();
        entry(&mut others).team = Name::new("claims").unwrap();
        let said = faults(&base, &others).join("\n");
        assert!(!said.contains("for all of growth's models"), "{said}");
        // And what another team's files allow is not this team's.
        let (base, mut head) = placed(2, 1);
        let mut file = head.workloads[&answers()].clone();
        file.workload.team = Name::new("claims").unwrap();
        head.workloads
            .insert(WorkloadRef::parse("claims/answers").unwrap(), file);
        let said = faults(&base, &head);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(
            said[0].contains("and their accepted files allow 2."),
            "{said:#?}"
        );
        // One copy has both: no copy less helps.
        let (mut base, mut head) = placed(1, 1);
        for record in [&mut base, &mut head] {
            entry(record).versions[0].gpu.count = 2;
        }
        let said = faults(&base, &head);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(
            said[0].ends_with(
                "it has to come down to 1 first, and one copy of each of its versions takes 2"
            ),
            "{said:#?}"
        );
        // Ops approved two files that allow three together.
        let (base, head) = placed(2, 2);
        assert_eq!(faults(&base, &head), Vec::<String>::new());
        // Or the share has room, whatever the files say.
        let (mut base, head) = placed(2, 1);
        let charter = base.charters.get_mut(&lab()).unwrap();
        let growth = Name::new("growth").unwrap();
        let share = &mut charter.allocations.get_mut(&growth).unwrap().gpus;
        share.insert(h100.clone(), 3);
        assert_eq!(faults(&base, &head), Vec::<String>::new());
        // An entry that takes no more than it did waits for nothing: here it
        // loses a caller that its file no longer names.
        let (mut base, head) = placed(2, 1);
        base.platforms = head.platforms.clone();
        let models = &mut base.platforms.get_mut(&lab()).unwrap().models;
        let gone = tenir_record::agent::Caller::parse("support/desk").unwrap();
        models[1].callers.push(gone);
        assert_eq!(faults(&base, &head), Vec::<String>::new());
    }

    /// A version that comes onto a model that is placed already is on trial,
    /// whatever its weight.
    #[test]
    fn a_version_comes_onto_a_placed_model_on_trial_only() {
        for (phase, weight) in [
            (ModelPhase::Serving, 0),
            (ModelPhase::Serving, 50),
            (ModelPhase::Leaving, 0),
        ] {
            for (base, mut head, first) in [
                (
                    tree("models-serving"),
                    tree("models-beside"),
                    "a version comes as proving",
                ),
                (
                    on_volumes("models-serving"),
                    on_volumes("models-beside"),
                    "the charter keeps the models' files in a volume (checkpoints.storageClass), so a version comes as fetching",
                ),
            ] {
                let version = &mut entry(&mut head).versions[1];
                (version.phase, version.weight) = (phase, weight);
                let said = faults(&base, &head);
                assert_eq!(said.len(), 1, "{said:#?}");
                let start = format!(
                    "brings version 34942485 of growth/answers as {}: {first}",
                    phase.as_str()
                );
                assert!(said[0].starts_with(&start), "{said:#?}");
            }
        }
    }

    /// The record of `name` with volumes for the models' files.
    fn on_volumes(name: &str) -> Snapshot {
        let mut record = tree(name);
        let charter = record.charters.get_mut(&lab()).unwrap();
        charter.checkpoints = tree("models-with-volumes").charters[&lab()]
            .checkpoints
            .clone();
        let size = charter.volume_size(&entry(&mut tree(name)).versions);
        entry(&mut record).volume_size = size;
        record
    }

    /// Only `fetching` leads to `proving`, no phase leads back to it, and it
    /// leads nowhere else.
    #[test]
    fn the_files_of_a_version_are_fetched_once_and_first() {
        use ModelPhase::{Fetching, Leaving, Proving, Serving};
        let moves = |from: ModelPhase, to: ModelPhase| {
            let mut base = on_volumes("models-beside");
            entry(&mut base).versions[1].phase = from;
            let mut head = base.clone();
            entry(&mut head).versions[1].phase = to;
            faults(&base, &head)
        };
        assert_eq!(moves(Fetching, Fetching), Vec::<String>::new());
        assert_eq!(moves(Fetching, Proving), Vec::<String>::new());
        for from in [Proving, Serving, Leaving] {
            assert_eq!(
                moves(from, Fetching),
                [format!(
                    "makes version 34942485 of growth/answers fetching, and it is {}: the files of a version are fetched once, before it is proven, and no phase leads back to that",
                    from.as_str()
                )]
            );
        }
        for to in [Serving, Leaving] {
            assert_eq!(
                moves(Fetching, to),
                [format!(
                    "makes version 34942485 of growth/answers {}, and it is fetching: a version is proven once its files are there, and answers no caller until its proof passes",
                    to.as_str()
                )]
            );
        }
    }

    /// The change that begins a proof does nothing else, and one that does no
    /// more is Tenir's own note.
    #[test]
    fn a_proof_begins_in_a_change_of_its_own() {
        let base = tree("models-fetching");
        let begun = |edit: &dyn Fn(&mut PlacedModel)| {
            let mut head = base.clone();
            entry(&mut head).versions[0].phase = ModelPhase::Proving;
            edit(entry(&mut head));
            let change = changes(&base, &head).pop().unwrap().to_string();
            (faults(&base, &head), change)
        };
        let (said, change) = begun(&|_| {});
        assert_eq!(said, Vec::<String>::new());
        assert_eq!(
            change,
            "model growth/answers has the files of its version 5e4673b0 on lab, and proves it"
        );
        let (said, change) = begun(&|m| {
            m.callers.pop();
        });
        assert_eq!(
            said[0],
            "makes version 5e4673b0 of growth/answers proving, now that its files are fetched, and changes its callers too: that change moves the version from fetching to proving, and does nothing else"
        );
        assert_eq!(
            change,
            "workload growth/answers replaced on lab: callers, versions"
        );
        let (said, _) = begun(&|m| m.versions[0].replicas = 2);
        assert!(
            said[0].contains("and changes its replicas too"),
            "{said:#?}"
        );
    }

    /// A version whose files are fetched goes, and gives its place to
    /// another, as one that is proven does.
    #[test]
    fn a_version_that_is_fetched_is_replaced_or_dropped() {
        let base = tree("models-fetching");
        let mut head = base.clone();
        let version = &mut entry(&mut head).versions[0];
        version.max_model_len += 1;
        version.id = version.computed_id();
        assert_eq!(faults(&base, &head), Vec::<String>::new());
        // Not beside it, while none serves.
        let other = entry(&mut head).versions[0].clone();
        let mut two = base.clone();
        entry(&mut two).versions.push(other);
        assert_eq!(
            faults(&base, &two),
            [
                "proves 2 versions of growth/answers at once, and none serves: the new one takes the place of the one before it"
            ]
        );
        // Beside one that serves.
        let mut beside = on_volumes("models-beside");
        entry(&mut beside).versions[1].phase = ModelPhase::Fetching;
        let mut alone = on_volumes("models-serving");
        assert_eq!(faults(&alone, &beside), Vec::<String>::new());
        assert_eq!(faults(&beside, &alone), Vec::<String>::new());
        // The file may still ask for what the one that goes was to read.
        for record in [&mut beside, &mut alone] {
            let serves = &mut entry(record).versions[0];
            serves.max_model_len = 10;
            serves.id = serves.computed_id();
        }
        assert_eq!(faults(&beside, &alone), Vec::<String>::new());
    }

    /// What will hold a GPU is held to all that a version on trial is, before
    /// its files are fetched.
    #[test]
    fn nothing_is_fetched_that_could_not_be_placed() {
        let base = tree("models-with-volumes");
        let comes = |edit: &dyn Fn(&mut ModelVersion)| {
            let mut head = tree("models-fetching");
            let version = &mut entry(&mut head).versions[0];
            edit(version);
            version.id = version.computed_id();
            faults(&base, &head).join("\n")
        };
        assert_eq!(comes(&|_| {}), "");
        // The file, a node, the shape of its longest call, and the settings
        // of a model that nothing serves yet.
        assert!(comes(&|v| v.replicas = 3).contains("and its accepted file allows 2"));
        assert!(comes(&|v| v.gpu.count = 2).contains("and a node of lab has 1"));
        assert!(comes(&|v| v.max_model_len = 10).contains("whose maxModelLen is 10"));
        assert!(comes(&|v| v.router = Router::CacheAware).contains("with router cacheAware"));
        // And the team's share, with its other models.
        let mut base = on_volumes("models-serving");
        entry(&mut base).versions[0].replicas = 2;
        accepted(&mut base).gpus.insert(gpu("nvidia-h100-80gb"), 1);
        let notes = WorkloadRef::parse("growth/notes").unwrap();
        let file = base.workloads.get_mut(&notes).unwrap();
        let model = file.workload.model.as_mut().unwrap();
        model.gpus = BTreeMap::from([(gpu("nvidia-h100-80gb"), 1)]);
        let version = tree("models-fetching").platforms[&lab()].models[0].versions[0].clone();
        let placed = PlacedModel::of(
            &notes,
            &base.workloads[&notes].workload,
            vec![version],
            Some(quantity("160Gi")),
        );
        let mut head = base.clone();
        let models = &mut head.platforms.get_mut(&lab()).unwrap().models;
        models.push(placed.unwrap());
        let said = faults(&base, &head).join("\n");
        assert!(
            said.contains(
                "which makes 3 for all of growth's models on lab: the charter gives them 2"
            ),
            "{said}"
        );
        assert!(said.contains("growth/answers still runs on 2,"), "{said}");
        entry(&mut base).versions[0].phase = ModelPhase::Fetching;
        entry(&mut head).versions[0].phase = ModelPhase::Fetching;
        let said = faults(&base, &head).join("\n");
        assert!(said.contains("growth/answers is to run on 2,"), "{said}");
    }

    /// Files that are in a volume of the team's own already are not fetched,
    /// whatever the charter names.
    #[test]
    fn files_in_a_volume_are_not_fetched() {
        let volume = ModelSource::parse("pvc://acme-models/qwen3-8b").unwrap();
        let comes = |phase| {
            let mut base = tree("models-with-volumes");
            accepted(&mut base).source = volume.clone();
            let mut head = tree("models-fetching");
            accepted(&mut head).source = volume.clone();
            let version = &mut entry(&mut head).versions[0];
            (version.source, version.phase) = (volume.clone(), phase);
            version.id = version.computed_id();
            entry(&mut head).volume_size = None;
            faults(&base, &head)
        };
        assert_eq!(comes(ModelPhase::Proving), Vec::<String>::new());
        let said = comes(ModelPhase::Fetching);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(
            said[0].ends_with("of growth/answers as fetching, and its files are in a volume already, pvc://acme-models/qwen3-8b, so nothing would be fetched: it comes as proving, with a weight of 0"),
            "{said:#?}"
        );
    }

    /// The version that takes the place of the only one on trial starts
    /// plain too: nothing serves yet to prove a setting against.
    #[test]
    fn a_later_setting_waits_until_a_version_serves() {
        let base = tree("models-proving");
        let mut head = tree("models-beside");
        entry(&mut head).versions.remove(0);
        let said = faults(&base, &head);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(
            said[0].starts_with("brings version 34942485 of growth/answers with router cacheAware, and no version of it serves"),
            "{said:#?}"
        );
    }

    #[test]
    fn only_an_accepted_file_of_a_model_is_placed_under_models() {
        let base = tree("models-accepted");
        let mut head = tree("models-proving");
        accepted(&mut head).callers.clear();
        assert_eq!(
            faults(&base, &head),
            ["places growth/answers, which is not accepted: it lacks a caller (serve.callers)"]
        );
        let (_, agent) = an_agent();
        head.workloads.insert(answers(), agent);
        assert_eq!(
            faults(&base, &head),
            [
                "places growth/answers under models, and its file is an agent's: an agent is placed under agents"
            ]
        );
    }

    fn an_agent() -> (WorkloadRef, WorkloadDir) {
        tree("agents-accepted")
            .workloads
            .into_iter()
            .find(|(_, dir)| dir.workload.workload_type == WorkloadType::Agent)
            .expect("the tree has an agent")
    }

    #[test]
    fn a_proof_on_another_cluster_lets_nobody_in() {
        let (base, mut head, key) = opened_with("prove-growth-answers-5e4673b0-1", PROOF);
        let proof = head.changelog.remove(&key).unwrap();
        let other = Name::new("prod").unwrap();
        head.changelog.insert((other, key.1), proof);
        let said = faults(&base, &head);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(said[0].contains("with no proof of it"), "{said:#?}");
    }

    #[test]
    fn a_scenario_s_check_is_a_task_and_no_agent() {
        let mut head = tree("models-accepted");
        let (w, agent) = an_agent();
        let model = head.workloads.get_mut(&answers()).unwrap();
        for scenario in model.scenarios.values_mut() {
            scenario.check = Some(Check::Task(w.clone()));
        }
        head.workloads.insert(w.clone(), agent);
        let why = misplaced(&head.charters[&lab()], &head, &head.workloads[&answers()]).unwrap();
        assert!(
            why.contains(&format!("and {w} is an agent: name a task")),
            "{why}"
        );
    }

    /// A team cannot ask for a GPU that nobody described: ops come first.
    #[test]
    fn a_charter_without_a_gpu_sends_the_team_to_ops() {
        let mut head = tree("models-accepted");
        let charter = head.charters.get_mut(&lab()).unwrap();
        charter.gpus.clear();
        let charter = charter.clone();
        assert_eq!(
            misplaced(&charter, &head, &head.workloads[&answers()]).unwrap(),
            "allocation.gpus names nvidia-h100-80gb, and the charter of lab describes no GPU: ask ops to describe nvidia-h100-80gb under gpus in charter/lab.yaml first"
        );
        accepted(&mut head).gpus.clear();
        assert_eq!(
            how_to_complete(&answers(), accepted(&mut head), &charter),
            ". The charter of lab describes no GPU to ask for: ask ops to describe one under gpus in charter/lab.yaml first"
        );
    }

    /// Beyond the share, a team reads what is left to do; where the charter
    /// lets nobody go beyond it, that is not an approval.
    #[test]
    fn a_team_without_a_share_reads_who_can_give_one() {
        let record = tree("models-accepted");
        let model = record.workloads[&answers()]
            .workload
            .model
            .as_ref()
            .unwrap();
        let mut charter = record.charters[&lab()].clone();
        let growth = Name::new("growth").unwrap();
        charter.allocations.remove(&growth);
        let said = |charter: &Charter| beyond_share(charter, &growth, model, &[]).remove(0).1;
        assert!(said(&charter).ends_with(
            "gives growth's models none (allocations.growth.gpus): ops can approve it in this pull request, or give growth some in the charter"
        ));
        charter
            .authority
            .insert(AuthorityClass::Allocation, Authority::Never);
        assert!(said(&charter).ends_with(
            "gives growth's models none (allocations.growth.gpus): ask ops to give growth some in the charter"
        ));
    }

    /// The record of `models-serving` before and after a change of its
    /// charter.
    fn charters(
        was: impl Fn(&mut Charter),
        now: impl Fn(&mut Charter),
        record: &Snapshot,
    ) -> (Snapshot, Snapshot) {
        let (mut base, mut head) = (record.clone(), record.clone());
        was(base.charters.get_mut(&lab()).unwrap());
        now(head.charters.get_mut(&lab()).unwrap());
        (base, head)
    }

    /// A share that did not hold the models before the change is not the
    /// change's doing, unless it takes more away.
    #[test]
    fn a_charter_is_judged_for_what_it_takes_away() {
        let share = |h100: Option<u32>| {
            move |charter: &mut Charter| {
                let growth = Name::new("growth").unwrap();
                let gpus = &mut charter.allocations.get_mut(&growth).unwrap().gpus;
                let gpu = Name::new("nvidia-h100-80gb").unwrap();
                match h100 {
                    Some(n) => gpus.insert(gpu, n),
                    None => gpus.remove(&gpu),
                };
            }
        };
        let record = tree("models-serving");
        let breaks = |from, to| {
            let (base, head) = charters(share(from), share(to), &record);
            broken_by_charter(&base, &head, &lab()).is_some()
        };
        assert!(!breaks(Some(2), Some(4)));
        assert!(!breaks(Some(4), Some(2)));
        assert!(!breaks(Some(1), Some(1)));
        assert!(breaks(Some(4), Some(1)));
        assert!(breaks(Some(1), None));
    }

    /// A retired model runs on until Tenir takes it off, and its team has
    /// nothing left to do.
    #[test]
    fn a_charter_waits_for_a_retired_model_to_be_off() {
        let no_gpu = |charter: &mut Charter| {
            charter.gpus.remove(&Name::new("nvidia-h100-80gb").unwrap());
        };
        let accepted = tree("models-serving");
        let mut retired = accepted.clone();
        retired.workloads.remove(&answers());
        let (base, head) = charters(|_| {}, no_gpu, &retired);
        assert_eq!(
            broken_by_charter(&base, &head, &lab()).unwrap(),
            "the change would break what is retired and still on the platform: model growth/answers: gpus no longer describes nvidia-h100-80gb, which its version 5e4673b0 runs on. Tenir takes it off first: make this change again after that"
        );
        // One that this same change retires is not retired yet.
        let (base, _) = charters(|_| {}, |_| {}, &accepted);
        let said = broken_by_charter(&base, &head, &lab()).unwrap();
        assert!(
            said.ends_with("the team changes or retires the model first"),
            "{said}"
        );
        // Once it is off, nothing holds the change.
        retired.platforms.get_mut(&lab()).unwrap().models.clear();
        let (base, head) = charters(|_| {}, no_gpu, &retired);
        assert_eq!(broken_by_charter(&base, &head, &lab()), None);
    }

    /// The quota of a team's models is written from its share, so the share
    /// does not end under a model that is placed, whether or not a file still
    /// asks for it, nor where another charter is there.
    #[test]
    fn a_charter_leaves_the_team_of_a_placed_model_a_gpu() {
        let growth = Name::new("growth").unwrap();
        let share = |gpus: &'static [&'static str]| {
            let growth = growth.clone();
            move |charter: &mut Charter| {
                let allocation = charter.allocations.get_mut(&growth).unwrap();
                allocation.gpus = gpus.iter().map(|g| (gpu(g), 4)).collect();
            }
        };
        let judged = |from, to, record: &Snapshot| {
            let (base, head) = charters(share(from), share(to), record);
            broken_by_charter(&base, &head, &lab())
        };
        // Another model of the team is accepted, and would be told too.
        let mut retired = tree("models-retired");
        let notes = WorkloadRef::parse("growth/notes").unwrap();
        assert!(retired.workloads.remove(&notes).is_some());
        let off = "the change would break what is retired and still on the platform: model growth/answers: allocations.growth.gpus would give its team no GPU. Tenir takes it off first: make this change again after that";
        assert_eq!(judged(&[H100, L4], &[], &retired).unwrap(), off);
        assert_eq!(judged(&[H100, L4], &[L4], &retired), None);
        assert_eq!(judged(&[], &[], &retired), None);
        let (base, mut head) = charters(|_| {}, |_| {}, &retired);
        let charter = head.charters.get_mut(&lab()).unwrap();
        charter.allocations.remove(&growth);
        assert_eq!(broken_by_charter(&base, &head, &lab()).unwrap(), off);

        // Ops approved the file beyond the share, which had none of its GPU.
        let mut serving = tree("models-serving");
        assert!(serving.workloads.remove(&notes).is_some());
        let said = judged(&[L4], &[], &serving).unwrap();
        assert_eq!(
            said,
            "the change would break what the record accepts: model growth/answers: allocations.growth.gpus would give its team no GPU. Ops can keep what the charter says there, or the team changes or retires the model first"
        );
        // Where the share had it, that is said once.
        let said = judged(&[H100], &[], &serving).unwrap();
        assert!(said.contains("would give them none"), "{said}");
        assert!(!said.contains("give its team no GPU"), "{said}");

        let mut other = serving.charters[&lab()].clone();
        other.cluster = Name::new("prod").unwrap();
        serving.charters.insert(other.cluster.clone(), other);
        let said = judged(&[H100], &[], &serving).unwrap();
        assert!(said.contains("give its team no GPU"), "{said}");
        serving.platforms.get_mut(&lab()).unwrap().models.clear();
        assert_eq!(judged(&[H100], &[], &serving), None);
    }

    /// A model that is retired already is Tenir's to take off, and one that
    /// this same change retires is not that yet.
    #[test]
    fn a_way_out_says_who_acts_first() {
        let accepted = tree("models-serving");
        let retired = tree("models-retired");
        let notes = WorkloadRef::parse("growth/notes-model").unwrap();
        let out = |base: &Snapshot, head: &Snapshot, models: &[WorkloadRef]| {
            ways_out(base, head, models, "keep it")
        };
        let once = "Ops can keep it, or make this change once its team has retired the model and Tenir has taken it off";
        assert_eq!(out(&accepted, &accepted, &[answers()]), once);
        assert_eq!(out(&accepted, &retired, &[answers()]), once);
        assert_eq!(
            out(&retired, &retired, &[answers()]),
            "Ops can keep it. growth/answers is retired already, and Tenir takes it off first: make this change again after that"
        );
        assert_eq!(
            out(&retired, &retired, &[answers(), notes.clone()]),
            "Ops can keep it. growth/answers, growth/notes-model are retired already, and Tenir takes them off first: make this change again after that"
        );
        assert_eq!(
            out(&accepted, &accepted, &[answers(), notes]),
            "Ops can keep it, or make this change once growth/answers is retired too and Tenir has taken all of them off"
        );

        // So it is for a volume, for a tier and for the whole charter.
        let mut record = on_volumes("models-retired");
        entry(&mut record).versions[0].cpu_tier = Some(quantity("60Gi"));
        let (base, head) = charters(
            |_| {},
            |charter| {
                charter.checkpoints = None;
                charter.gpus.get_mut(&gpu(H100)).unwrap().memory_per_gpu = quantity("50Gi");
            },
            &record,
        );
        let mut gone = base.clone();
        gone.charters.clear();
        for said in [
            volumes_broken(&base, &head, &lab()),
            tiers_broken(&base, &head, &lab()),
            charter_needed(&base, &gone, &lab()),
        ] {
            let said = said.unwrap();
            assert!(
                said.contains("growth/answers is retired already, and Tenir takes it off first"),
                "{said}"
            );
        }
        gone.platforms.get_mut(&lab()).unwrap().models.clear();
        assert_eq!(charter_needed(&base, &gone, &lab()), None);
    }

    /// A version whose files are fetched does not run yet, and its place is
    /// kept all the same.
    #[test]
    fn a_charter_keeps_the_place_of_a_version_that_is_fetched() {
        let mut record = tree("models-fetching");
        accepted(&mut record).gpus = BTreeMap::from([(gpu("nvidia-l4"), 1)]);
        let no_gpu = |charter: &mut Charter| {
            charter.gpus.remove(&gpu("nvidia-h100-80gb"));
        };
        let (base, head) = charters(|_| {}, no_gpu, &record);
        let said = broken_by_charter(&base, &head, &lab()).unwrap();
        assert!(
            said.starts_with("the change would break what is placed, and no file asks for it: model growth/answers: gpus no longer describes nvidia-h100-80gb, which its version 5e4673b0 is to run on."),
            "{said}"
        );
    }

    /// The volume of a placed model's files stays as it is until the model is
    /// off, and one whose files are in a volume of its team's has none.
    #[test]
    fn a_charter_leaves_the_volumes_of_placed_models_alone() {
        let class = |name: Option<&'static str>| {
            move |charter: &mut Charter| {
                charter.checkpoints = name.map(|n| tenir_record::charter::Checkpoints {
                    storage_class: Some(tenir_record::values::StorageClassName::parse(n).unwrap()),
                    read_secret: None,
                });
            }
        };
        let judged = |from, to, record: &Snapshot| {
            let (base, head) = charters(class(from), class(to), record);
            volumes_broken(&base, &head, &lab())
        };
        let serving = tree("models-serving");
        assert_eq!(judged(Some("a"), Some("a"), &serving), None);
        assert_eq!(judged(None, None, &serving), None);
        assert_eq!(
            judged(Some("a"), Some("b"), &serving).unwrap(),
            "checkpoints.storageClass would become b. The volume with the files of growth/answers has the class a, and a volume keeps the class it came with: the cluster would refuse the change, and Argo CD would apply no team's models any more. Ops can keep a there, or make this change once its team has retired the model and Tenir has taken it off"
        );
        assert_eq!(
            judged(Some("a"), None, &serving).unwrap(),
            "checkpoints.storageClass would go. The volume with the files of growth/answers has the class a, and without a class Tenir keeps no volume: each copy would download its own files, while it holds its GPUs. Ops can keep a there, or make this change once its team has retired the model and Tenir has taken it off"
        );
        assert_eq!(
            judged(None, Some("b"), &serving).unwrap(),
            "checkpoints.storageClass would come, as b. The copies of growth/answers downloaded their own files, and with a class each would start again and wait for a volume that nothing filled. Ops can leave the class out, or make this change once its team has retired the model and Tenir has taken it off"
        );
        // A model whose files are in its team's own volume, and none at all.
        let mut volume = serving.clone();
        entry(&mut volume).versions[0].source = ModelSource::parse("pvc://acme/qwen").unwrap();
        let mut none = serving.clone();
        none.platforms.get_mut(&lab()).unwrap().models.clear();
        for record in [&volume, &none] {
            assert_eq!(judged(Some("a"), Some("b"), record), None);
            assert_eq!(judged(Some("a"), None, record), None);
        }
        // Two models are told together.
        let mut two = serving.clone();
        let mut other = entry(&mut two).clone();
        other.name = Name::new("notes").unwrap();
        let models = &mut two.platforms.get_mut(&lab()).unwrap().models;
        models.push(other);
        let said = judged(Some("a"), Some("b"), &two).unwrap();
        assert!(
            said.contains(
                "The volumes with the files of growth/answers, growth/notes have the class a"
            ) && said.contains("or make this change once their teams have retired these models and Tenir has taken them off"),
            "{said}"
        );
    }

    /// A placed version keeps the room for its CPU tier, on trial and while
    /// its files are fetched too, and ops read the least that leaves it.
    #[test]
    fn a_charter_leaves_a_cpu_tier_its_room() {
        let h100 = gpu(H100);
        let memory = |each: &'static str| {
            let h100 = h100.clone();
            move |charter: &mut Charter| {
                charter.gpus.get_mut(&h100).unwrap().memory_per_gpu = quantity(each);
            }
        };
        let judged = |from, to, record: &Snapshot| {
            let (base, head) = charters(memory(from), memory(to), record);
            tiers_broken(&base, &head, &lab())
        };
        let mut record = tree("models-beside");
        assert_eq!(judged("200Gi", "1Gi", &record), None, "there is no tier");
        entry(&mut record).versions[1].cpu_tier = Some(quantity("60Gi"));
        assert_eq!(judged("200Gi", "78Gi", &record), None);
        let said = "gpus.nvidia-h100-80gb.memoryPerGpu would become 77Gi, and that leaves a copy of version 34942485 of growth/answers no room for its cpuTier beside the engine. Ops can give 78Gi or more there, or make this change once its team has retired the model and Tenir has taken it off";
        assert_eq!(judged("200Gi", "77Gi", &record).unwrap(), said);
        entry(&mut record).versions[1].phase = ModelPhase::Fetching;
        assert_eq!(judged("200Gi", "77Gi", &record).unwrap(), said);
        // The memory that the charter gives now is never too little to name.
        let said = judged("79300Mi", "77Gi", &record).unwrap();
        assert!(said.contains("Ops can give 79300Mi or more"), "{said}");
        // What had no room before is not this change's doing.
        assert_eq!(judged("70Gi", "60Gi", &record), None);
        assert_eq!(judged("70Gi", "77Gi", &record), None);

        // Two models are told together, with what is enough for both.
        let mut other = entry(&mut record).clone();
        other.name = Name::new("notes").unwrap();
        other.versions[1].cpu_tier = Some(quantity("100Gi"));
        let models = &mut record.platforms.get_mut(&lab()).unwrap().models;
        models.push(other);
        let said = judged("200Gi", "50Gi", &record).unwrap();
        assert!(
            said.contains("a copy of version 34942485 of growth/answers, or of version 34942485 of growth/notes no room")
                && said.contains("Ops can give 118Gi or more there, or make this change once their teams have retired these models"),
            "{said}"
        );
        // One of another GPU has the memory of its own.
        for model in &mut record.platforms.get_mut(&lab()).unwrap().models {
            model.versions[1].gpu.kind = gpu(L4);
        }
        assert_eq!(judged("200Gi", "50Gi", &record), None);
    }

    /// No model is served from a volume whose folders another model's fetch
    /// removes, whoever wrote its file.
    #[test]
    fn a_version_comes_from_no_volume_of_tenir() {
        let base = tree("models-accepted");
        let comes = |source: &str| {
            let (mut base, mut head) = (base.clone(), tree("models-proving"));
            let source = ModelSource::parse(source).unwrap();
            accepted(&mut base).source = source.clone();
            accepted(&mut head).source = source.clone();
            entry(&mut head).versions[0].source = source;
            faults(&base, &head)
        };
        assert_eq!(comes("pvc://acme-models/qwen3-8b"), Vec::<String>::new());
        let said = comes("pvc://notes-checkpoints/9c925d64d727");
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(
            said[0].ends_with("of growth/answers, whose source pvc://notes-checkpoints/9c925d64d727 is in notes-checkpoints, the volume that Tenir makes for a model named notes, and a later fetch for notes can remove these files: its team changes model.source in workloads/growth/answers/workload.yaml first"),
            "{said:#?}"
        );
    }

    /// The charter of `record` with other GPUs, whose largest node holds
    /// `memory` in all.
    fn with_gpus(record: &Snapshot, memory: &str) -> Snapshot {
        let mut record = record.clone();
        let charter = record.charters.get_mut(&lab()).unwrap();
        let h100 = charter.gpus.get_mut(&gpu("nvidia-h100-80gb")).unwrap();
        h100.memory = quantity(memory);
        record
    }

    /// A charter that makes the volumes larger or smaller moves none that is
    /// there, so a mistake is taken back as it was made.
    #[test]
    fn a_charter_moves_no_volume() {
        let record = tree("models-serving-from-volumes");
        let (up, down) = (with_gpus(&record, "6400Gi"), with_gpus(&record, "40Gi"));
        for (base, head) in [(&record, &up), (&up, &record), (&record, &down)] {
            assert_eq!(broken_by_charter(base, head, &lab()), None);
            assert_eq!(volumes_broken(base, head, &lab()), None);
            assert_eq!(moved_by_charter(base, head, &lab()), Vec::<String>::new());
            assert_eq!(faults(base, head), Vec::<String>::new());
        }
    }

    /// A model comes with the volume that the charter gives, and with one
    /// only when its files are fetched into it.
    #[test]
    fn a_model_comes_with_the_volume_of_the_charter() {
        let base = tree("models-with-volumes");
        let comes = |size: Option<&str>| {
            let mut head = tree("models-fetching");
            entry(&mut head).volume_size = size.map(quantity);
            faults(&base, &head)
        };
        assert_eq!(comes(Some("160Gi")), Vec::<String>::new());
        assert_eq!(comes(Some("163840Mi")), Vec::<String>::new());
        const FROM: &str = "two of the largest model that one node's GPUs hold (gpus.<type>.memory times perNode in charter/lab.yaml)";
        for other in ["80Gi", "192Gi"] {
            assert_eq!(
                comes(Some(other)),
                [format!(
                    "places growth/answers with a volume of {other}, and the charter gives it 160Gi: a model comes with {FROM}"
                )]
            );
        }
        assert_eq!(
            comes(None),
            [format!(
                "places growth/answers without a volumeSize, and Tenir fetches its files into a volume: the entry says how large it is, 160Gi, which is {FROM}"
            )]
        );
        // Where the charter names no class, nothing is fetched into one.
        let mut head = tree("models-proving");
        assert_eq!(
            faults(&tree("models-accepted"), &head),
            Vec::<String>::new()
        );
        entry(&mut head).volume_size = Some(quantity("160Gi"));
        assert_eq!(
            faults(&tree("models-accepted"), &head),
            [
                "places growth/answers with a volumeSize, and Tenir fetches none of its files into a volume: leave it out"
            ]
        );
        // A version that would be fetched for nothing is told that alone.
        let said = faults(&tree("models-accepted"), &tree("models-fetching"));
        assert!(
            said.iter()
                .any(|f| f.contains("so nothing would be fetched")),
            "{said:#?}"
        );
        assert!(!said.iter().any(|f| f.contains("volumeSize")), "{said:#?}");
    }

    /// The volume of a model that is there keeps its size. Only a version
    /// that comes raises it, and to what the charter gives by then alone.
    #[test]
    fn a_volume_grows_with_a_version_and_never_shrinks() {
        let sized = |name: &str, size: Option<&str>| {
            let mut record = with_gpus(&on_volumes(name), "96Gi");
            entry(&mut record).volume_size = size.map(quantity);
            record
        };
        let serving = sized("models-serving", Some("160Gi"));
        let beside = |size| {
            let mut head = sized("models-beside", size);
            entry(&mut head).versions[1].phase = ModelPhase::Fetching;
            head
        };
        let nothing = Vec::<String>::new();
        // With a version: as it was, or raised to what the charter gives.
        assert_eq!(faults(&serving, &beside(Some("160Gi"))), nothing);
        assert_eq!(faults(&serving, &beside(Some("192Gi"))), nothing);
        for other in ["176Gi", "200Gi"] {
            assert_eq!(
                faults(&serving, &beside(Some(other))),
                [format!(
                    "makes the volume of growth/answers larger, {other} instead of 160Gi, and the charter gives 192Gi: a version that comes keeps the size, or raises it to what the charter gives, two of the largest model that one node's GPUs hold (gpus.<type>.memory times perNode in charter/lab.yaml)"
                )]
            );
        }
        let smaller = "makes the volume of growth/answers smaller, 80Gi instead of 160Gi: a volume never gets smaller, whatever the charter gives by now, so its size stays. If the cluster refused to make it that large, ops set allowVolumeExpansion: true on its StorageClass. For a smaller one, the team retires growth/answers, and declares it again once Tenir has taken it off";
        assert_eq!(faults(&serving, &beside(Some("80Gi"))), [smaller]);
        // And without one.
        let alone = |size| faults(&serving, &sized("models-serving", size));
        assert_eq!(alone(Some("160Gi")), nothing);
        assert_eq!(alone(Some("80Gi")), [smaller]);
        assert_eq!(
            alone(Some("192Gi")),
            [
                "makes the volume of growth/answers larger, 192Gi instead of 160Gi, and brings no version whose files go there: its size stays until one comes"
            ]
        );
        assert_eq!(
            alone(None),
            [
                "takes the volumeSize of growth/answers out, and its files are in that volume: it stays 160Gi"
            ]
        );
        // A version whose files are in a volume of the team's own puts none there.
        let mut own = beside(Some("192Gi"));
        entry(&mut own).versions[1].source = ModelSource::parse("pvc://acme/qwen").unwrap();
        assert!(faults(&serving, &own).contains(
            &"makes the volume of growth/answers larger, 192Gi instead of 160Gi, and brings no version whose files go there: its size stays until one comes".to_owned()
        ));
        // The move to the proof leaves it, as every move does.
        let (mut base, mut head) = (beside(Some("160Gi")), beside(Some("192Gi")));
        entry(&mut head).versions[1].phase = ModelPhase::Proving;
        assert!(
            faults(&base, &head)
                .iter()
                .any(|f| f.contains("and changes its volumeSize too"))
        );
        // It goes with the only version whose files were fetched.
        let volume = ModelSource::parse("pvc://acme/qwen").unwrap();
        for record in [&mut base, &mut head] {
            let serves = &mut entry(record).versions[0];
            serves.source = volume.clone();
            serves.id = serves.computed_id();
        }
        entry(&mut head).versions.pop();
        entry(&mut head).volume_size = None;
        assert_eq!(faults(&base, &head), nothing);
    }

    /// A model that came while the charter said too little of its GPUs has a
    /// volume that a second version may not fit into beside the first.
    #[test]
    fn a_version_comes_into_a_volume_that_holds_it() {
        let sized = |name: &str, size: &str| {
            let mut record = on_volumes(name);
            entry(&mut record).volume_size = Some(quantity(size));
            record
        };
        let serving = sized("models-serving", "100Gi");
        let beside = |size, other: &str| {
            let mut head = sized("models-beside", size);
            let comes = &mut entry(&mut head).versions[1];
            comes.phase = ModelPhase::Fetching;
            comes.source = ModelSource::parse(other).unwrap();
            comes.id = comes.computed_id();
            head
        };
        const OTHER: &str = "hf://Qwen/Qwen3-8B:2222222222222222222222222222222222222222";
        let of_volumes = |base: &Snapshot, head: &Snapshot| -> Vec<String> {
            let said = faults(base, head).into_iter();
            said.filter(|f| f.contains("volume")).collect()
        };
        assert_eq!(
            of_volumes(&serving, &beside("100Gi", OTHER)),
            [
                "brings a version of growth/answers into its volume of 100Gi, and the files of its versions may take 160Gi, the memory of the GPUs that they run on: raise its volumeSize to what the charter gives, 160Gi. Where its StorageClass lets no volume grow, bring a version on fewer or smaller GPUs, or retire growth/answers and declare it again once Tenir has taken it off"
            ]
        );
        assert_eq!(
            of_volumes(&serving, &beside("160Gi", OTHER)),
            Vec::<String>::new()
        );
        // The same files with other settings are there already, also in a
        // volume that is smaller than the GPUs by now.
        let same = entry(&mut serving.clone()).versions[0].source.to_string();
        assert_eq!(
            of_volumes(&serving, &beside("100Gi", &same)),
            Vec::<String>::new()
        );
        let mut smaller = serving.clone();
        entry(&mut smaller).volume_size = Some(quantity("60Gi"));
        assert_eq!(
            of_volumes(&smaller, &beside("60Gi", &same)),
            Vec::<String>::new()
        );
        assert_eq!(of_volumes(&smaller, &beside("60Gi", OTHER)).len(), 1);

        // Files of 24Gi leave no room for others of 48Gi in 48Gi. What the
        // charter's own count gives is what is asked for.
        let on_smaller = |mut record: Snapshot| {
            let charter = record.charters.get_mut(&lab()).unwrap();
            charter.gpus.get_mut(&gpu(H100)).unwrap().memory = quantity("48Gi");
            let serves = &mut entry(&mut record).versions[0];
            serves.gpu.kind = gpu("nvidia-l4");
            serves.id = serves.computed_id();
            record
        };
        let mut serving = on_smaller(serving);
        entry(&mut serving).volume_size = Some(quantity("48Gi"));
        let mut next = on_smaller(beside("48Gi", OTHER));
        let said = of_volumes(&serving, &next);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(said[0].contains("may take 72Gi"), "{said:#?}");
        let versions = entry(&mut next).versions.clone();
        let was = &serving.platforms[&lab()].models[0];
        let given = serving.charters[&lab()].volume_for(Some(was), &versions);
        let given = given.unwrap().size;
        assert_eq!(given, quantity("96Gi"));
        entry(&mut next).volume_size = Some(given);
        assert_eq!(of_volumes(&serving, &next), Vec::<String>::new());
        // A copy on more GPUs than a node has by now may leave too little.
        let mut versions = versions;
        versions[0].gpu.count = 4;
        let given = serving.charters[&lab()].volume_for(Some(was), &versions);
        let given = given.unwrap();
        assert_eq!(given.size, quantity("96Gi"));
        assert_eq!(given.lacks(), Some(&quantity("144Gi")));
    }

    /// Ops approve a volume that grows, whoever makes the change and whatever
    /// the charter lets Tenir do alone.
    #[test]
    fn ops_read_that_a_volume_grows() {
        let base = on_volumes("models-serving");
        let mut head = on_volumes("models-beside");
        let said = |head: &Snapshot| {
            let charter = &base.charters[&lab()];
            let change = changes(&base, head).pop().unwrap();
            volume_grows(charter, &base, head, &change)
        };
        assert_eq!(said(&head), None);
        entry(&mut head).volume_size = Some(quantity("192Gi"));
        assert_eq!(
            said(&head).unwrap(),
            "the volume with the files of growth/answers grows from 160Gi to 192Gi: the StorageClass standard-rwx has to allow it, with allowVolumeExpansion: true, or the cluster refuses the change and Argo CD applies no team's models any more. A volume never gets smaller, so this cannot be taken back"
        );
    }

    /// Ops read which models start again when what goes with a GPU changes,
    /// and which of them answer nobody meanwhile.
    #[test]
    fn a_charter_tells_which_models_start_again() {
        let h100 = |edit: &'static dyn Fn(&mut tenir_record::charter::GpuType)| {
            move |charter: &mut Charter| {
                edit(charter.gpus.get_mut(&gpu("nvidia-h100-80gb")).unwrap());
            }
        };
        let told = |to: &dyn Fn(&mut Charter), record: &Snapshot| {
            let (base, head) = charters(|_| {}, to, record);
            assert_eq!(broken_by_charter(&base, &head, &lab()), None);
            assert_eq!(volumes_broken(&base, &head, &lab()), None);
            moved_by_charter(&base, &head, &lab())
        };
        let record = tree("models-serving");
        let more = h100(&|g| g.memory_per_gpu = quantity("220Gi"));
        assert_eq!(
            told(&more, &record),
            [
                "gpus.nvidia-h100-80gb.memoryPerGpu changes, so every copy of growth/answers on nvidia-h100-80gb starts again, one at a time for each version: growth/answers has a single copy, and answers nobody until it runs again"
            ]
        );
        let both = h100(&|g| {
            g.cpu_per_gpu = quantity("24");
            g.nodes.insert("pool".into(), "models".into());
        });
        assert!(told(&both, &record)[0].starts_with(
            "gpus.nvidia-h100-80gb.cpuPerGpu and gpus.nvidia-h100-80gb.nodes change, so"
        ));
        // The same amount in other words, and a type that no model is on.
        let same = h100(&|g| g.memory_per_gpu = quantity("204800Mi"));
        assert_eq!(told(&same, &record), Vec::<String>::new());
        let other = |charter: &mut Charter| {
            charter.gpus.get_mut(&gpu("nvidia-l4")).unwrap().cpu_per_gpu = quantity("6");
        };
        assert_eq!(told(&other, &record), Vec::<String>::new());
        // With a second copy, one answers while the other starts.
        let mut two = record.clone();
        entry(&mut two).versions[0].replicas = 2;
        let said = told(&more, &two);
        assert!(
            said[0].ends_with("one at a time for each version"),
            "{said:#?}"
        );
        // With less for each copy, the quota that got smaller may refuse the
        // new one while the other old one stands.
        let less = h100(&|g| g.cpu_per_gpu = quantity("10"));
        assert_eq!(told(&less, &record).len(), 1);
        assert_eq!(
            told(&less, &two)[1..],
            [
                "gpus.nvidia-h100-80gb.cpuPerGpu goes down, and the quota of each team's models with it, while the old copies still count in full: a new copy of growth/answers may wait for ever beside an old one. If it does, ops put the old value back, or delete the version's old ReplicaSet in tenir-models-<team>: its last copies stop, and that version answers nobody until a new copy runs"
            ]
        );
        // One that is proven answers nobody anyway, and one whose files are
        // fetched has no copy.
        let said = told(&more, &tree("models-proving"));
        assert!(
            said[0].ends_with("one at a time for each version"),
            "{said:#?}"
        );
        assert_eq!(told(&more, &tree("models-fetching")), Vec::<String>::new());
        // Nor has one that is stopped, and with less for each copy none of it
        // waits either.
        let mut stopped = tree("models-proving");
        entry(&mut stopped).versions[0].replicas = 2;
        assert_eq!(told(&less, &stopped).len(), 2);
        entry(&mut stopped).stopped = true;
        assert_eq!(told(&less, &stopped), Vec::<String>::new());
        // The only copy that answers is on GPUs that did not change: the ones
        // that start again are those of the version that is proven.
        let mut beside = tree("models-beside");
        entry(&mut beside).versions[0].gpu.kind = gpu("nvidia-l4");
        let said = told(&more, &beside);
        assert!(
            said[0].ends_with("one at a time for each version"),
            "{said:#?}"
        );
    }

    /// What is not a GPU's and ends in the server's pod restarts models too:
    /// where the nodes pull its image from, and what KServe reads the files
    /// with.
    #[test]
    fn a_charter_tells_who_starts_again_for_an_image_or_a_secret() {
        let told = |was: &dyn Fn(&mut Charter), now: &dyn Fn(&mut Charter), record: &Snapshot| {
            let (base, head) = charters(was, now, record);
            moved_by_charter(&base, &head, &lab())
        };
        let nothing = Vec::<String>::new();
        let same = |_: &mut Charter| {};
        let older = |charter: &mut Charter| {
            charter.must_reuse.registry =
                Some(tenir_record::values::RegistryPath::parse("registry.acme.dev/tenir").unwrap());
        };
        let named = |text: &'static str| {
            move |charter: &mut Charter| {
                charter.registry = Some(serde_saphyr::from_str(text).unwrap());
            }
        };
        let mirrored = named(
            "{ wraps: registry.acme.dev/agents, mirror: registry.acme.dev/tenir, pushSecret: push }",
        );
        let serving = tree("models-serving");
        let restarts = |field: &str| {
            [format!(
                "{field} changes, so every copy of growth/answers starts again, one at a time for each version: growth/answers has a single copy, and answers nobody until it runs again"
            )]
        };
        assert_eq!(
            told(&same, &mirrored, &serving),
            restarts("registry.mirror")
        );
        assert_eq!(
            told(&same, &older, &serving),
            restarts("mustReuse.registry")
        );
        assert_eq!(told(&older, &mirrored, &serving), nothing);
        let pull = named(
            "{ wraps: registry.acme.dev/agents, mirror: registry.acme.dev/tenir, pushSecret: push, pullSecret: pull }",
        );
        assert_eq!(told(&mirrored, &pull, &serving), nothing);
        assert_eq!(told(&same, &mirrored, &tree("models-fetching")), nothing);

        let secret = |charter: &mut Charter| {
            let checkpoints = charter.checkpoints.get_or_insert_default();
            checkpoints.read_secret = Some(Name::new("other").unwrap());
        };
        assert_eq!(
            told(&same, &secret, &serving),
            restarts("checkpoints.readSecret")
        );
        // With a volume the servers read no Secret, and files in a volume of
        // the team's own ask for none.
        assert_eq!(
            told(&same, &secret, &tree("models-serving-from-volumes")),
            nothing
        );
        let mut volume = serving.clone();
        entry(&mut volume).versions[0].source = ModelSource::parse("pvc://acme/qwen").unwrap();
        assert_eq!(told(&same, &secret, &volume), nothing);
    }

    /// A node with fewer GPUs than one copy has takes the model's place away,
    /// as a type that goes does.
    #[test]
    fn a_charter_keeps_the_nodes_that_a_copy_fits_on() {
        let mut record = tree("models-serving");
        entry(&mut record).versions[0].gpu.count = 2;
        let per_node = |n: u32| {
            move |charter: &mut Charter| {
                let gpu = Name::new("nvidia-h100-80gb").unwrap();
                charter.gpus.get_mut(&gpu).unwrap().per_node = n;
            }
        };
        let broken = |from, to| {
            let (base, head) = charters(per_node(from), per_node(to), &record);
            broken_by_charter(&base, &head, &lab())
        };
        assert_eq!(broken(4, 2), None);
        assert_eq!(broken(1, 1), None);
        let said = broken(4, 1).unwrap();
        assert!(
            said.contains("model growth/answers: gpus.nvidia-h100-80gb.perNode is less than the 2 that one copy of its version 5e4673b0 has. Ops can keep"),
            "{said}"
        );
    }

    /// Ops read what becomes of each caller that a charter drops: one of a
    /// model that serves keeps its access, and one of a model that is not
    /// open yet has none.
    #[test]
    fn a_dropped_caller_keeps_its_access_until_the_file_drops_it() {
        let record = tree("models-serving");
        let (base, head) = charters(|_| {}, |charter| charter.callers.clear(), &record);
        assert_eq!(broken_by_charter(&base, &head, &lab()), None);
        assert_eq!(
            callers_kept(&base, &head, &lab()),
            [
                "callers.growth no longer lets support/triage, pod:helpdesk/web call model growth/answers, and those callers keep their access until growth takes them out of serve.callers in workloads/growth/answers/workload.yaml",
                "callers.growth no longer lets pod:helpdesk/web call model growth/notes, and workloads/growth/notes/workload.yaml still names it: Tenir lets it in when the model opens, unless growth takes it out of serve.callers, which ops can ask for"
            ]
        );
        assert_eq!(callers_kept(&head, &head, &lab()), Vec::<String>::new());

        // On trial, it answers nobody.
        let record = tree("models-proving");
        let (base, head) = charters(|_| {}, |charter| charter.callers.clear(), &record);
        let said = callers_kept(&base, &head, &lab());
        assert!(
            said[0].ends_with("workloads/growth/answers/workload.yaml still names them: Tenir lets them in when the model opens, unless growth takes them out of serve.callers, which ops can ask for"),
            "{said:#?}"
        );

        // It serves, and one caller of its file is not in its entry yet.
        let mut record = tree("models-serving");
        let web = Caller::parse("pod:helpdesk/web").unwrap();
        entry(&mut record).callers.retain(|c| *c != web);
        let (base, head) = charters(|_| {}, |charter| charter.callers.clear(), &record);
        let said = callers_kept(&base, &head, &lab());
        assert_eq!(said.len(), 3, "{said:#?}");
        assert!(
            said[0].contains("support/triage call model growth/answers, and that caller keeps"),
            "{said:#?}"
        );
        assert_eq!(
            said[1],
            "callers.growth no longer lets pod:helpdesk/web call model growth/answers, and workloads/growth/answers/workload.yaml still names it: Tenir lets it in with a change of its own, unless growth takes it out of serve.callers, which ops can ask for"
        );
    }

    /// A caller that only the entry still has calls until Tenir's change: of
    /// a model that was retired, and of one whose file dropped the caller.
    #[test]
    fn a_dropped_caller_is_told_while_only_the_entry_has_it() {
        let none = |charter: &mut Charter| charter.callers.clear();
        let mut record = tree("models-serving");
        record.workloads.remove(&answers());
        let (base, head) = charters(|_| {}, none, &record);
        const RETIRED: &str = "callers.growth no longer lets support/triage, pod:helpdesk/web call model growth/answers, and those callers keep their access until Tenir takes the model off, which its team retired";
        let said = callers_kept(&base, &head, &lab());
        assert!(said.contains(&RETIRED.to_owned()), "{said:#?}");

        let mut record = tree("models-serving");
        let web = Caller::parse("pod:helpdesk/web").unwrap();
        accepted(&mut record).callers.retain(|c| *c != web);
        let (base, head) = charters(|_| {}, none, &record);
        const DROPPED: &str = "callers.growth no longer lets pod:helpdesk/web call model growth/answers, and that caller keeps its access until Tenir takes it out too: the model's file no longer names it";
        let said = callers_kept(&base, &head, &lab());
        assert!(said.contains(&DROPPED.to_owned()), "{said:#?}");

        // On trial, it answers nobody, and nobody keeps anything.
        let mut record = tree("models-proving");
        record.workloads.remove(&answers());
        let (base, head) = charters(|_| {}, none, &record);
        let said = callers_kept(&base, &head, &lab()).join(" ");
        assert!(!said.contains("growth/answers"), "{said}");
    }

    fn gpu(name: &str) -> Name {
        Name::new(name).unwrap()
    }

    const H100: &str = "nvidia-h100-80gb";
    const L4: &str = "nvidia-l4";

    /// The team moved its file to another GPU, and the version that runs is
    /// still on the one before: Tenir acts next, not the team.
    #[test]
    fn a_charter_waits_for_tenir_to_move_a_model_that_its_team_moved() {
        let no_h100 = |charter: &mut Charter| {
            charter.gpus.remove(&gpu(H100));
        };
        let mut record = tree("models-serving");
        accepted(&mut record).gpus = BTreeMap::from([(gpu(L4), 2)]);
        let (base, head) = charters(|_| {}, no_h100, &record);
        assert_eq!(
            broken_by_charter(&base, &head, &lab()).unwrap(),
            "the change would break what is placed, and no file asks for it: model growth/answers: gpus no longer describes nvidia-h100-80gb, which its version 5e4673b0 runs on. Tenir has to move it to another version first: make this change again after that. Both versions run while the callers move, so its file has to allow the GPUs of both until then, or its team retires it"
        );
        // So it is for a copy that is larger than what the file allows.
        let mut record = tree("models-serving");
        entry(&mut record).versions[0].gpu.count = 2;
        accepted(&mut record).gpus = BTreeMap::from([(gpu(H100), 1)]);
        let per_node = |n: u32| {
            move |charter: &mut Charter| {
                charter.gpus.get_mut(&gpu(H100)).unwrap().per_node = n;
            }
        };
        let (base, head) = charters(per_node(2), per_node(1), &record);
        assert_eq!(
            broken_by_charter(&base, &head, &lab()).unwrap(),
            "the change would break what is placed, and no file asks for it: model growth/answers: gpus.nvidia-h100-80gb.perNode is less than the 2 that one copy of its version 5e4673b0 has. Tenir has to move it to another version first: make this change again after that. Both versions run while the callers move, so its file has to allow the GPUs of both until then, or its team retires it"
        );
    }

    /// One on trial answers nobody, so another version just takes its place.
    /// And one whose file asks for what it runs on is its team's to change:
    /// the type that goes is said once.
    #[test]
    fn a_charter_says_who_acts_first() {
        let no_h100 = |charter: &mut Charter| {
            charter.gpus.remove(&gpu(H100));
        };
        let mut record = tree("models-proving");
        accepted(&mut record).gpus = BTreeMap::from([(gpu(L4), 2)]);
        let (base, head) = charters(|_| {}, no_h100, &record);
        let said = broken_by_charter(&base, &head, &lab()).unwrap();
        assert!(
            said.ends_with(
                "Tenir has to move it to another version first: make this change again after that"
            ),
            "{said}"
        );
        let (base, head) = charters(|_| {}, no_h100, &tree("models-serving"));
        let said = broken_by_charter(&base, &head, &lab()).unwrap();
        assert!(!said.contains("runs on"), "{said}");
        assert!(said.contains("which its file asks for"), "{said}");
    }

    /// What the base's charter lacks already is not told of a change that
    /// leaves it so.
    #[test]
    fn a_charter_is_not_judged_for_what_it_lacked() {
        let record = tree("models-serving");
        let no_models = |charter: &mut Charter| {
            charter.may_run.retain(|m| m.kind != WorkloadType::Model);
        };
        let no_h100 = |charter: &mut Charter| {
            charter.gpus.remove(&gpu(H100));
        };
        let broken = |was: &dyn Fn(&mut Charter), now: &dyn Fn(&mut Charter)| {
            let (base, head) = charters(was, now, &record);
            broken_by_charter(&base, &head, &lab())
        };
        assert!(broken(&|_| {}, &no_models).is_some());
        assert_eq!(broken(&no_models, &no_models), None);
        assert!(broken(&|_| {}, &no_h100).is_some());
        assert_eq!(broken(&no_h100, &no_h100), None);
    }

    /// A model whose accepted file is another type's by now is on its way
    /// off, as one that was retired.
    #[test]
    fn a_model_whose_file_became_another_type_goes_off() {
        let mut record = tree("models-serving");
        record.workloads.insert(answers(), an_agent().1);
        let (base, head) = charters(
            |_| {},
            |charter| {
                charter.gpus.remove(&gpu(H100));
            },
            &record,
        );
        let said = broken_by_charter(&base, &head, &lab()).unwrap();
        assert!(
            said.starts_with("the change would break what is retired and still on the platform: model growth/answers: gpus no longer describes nvidia-h100-80gb"),
            "{said}"
        );
        let mut off = record.clone();
        off.platforms.get_mut(&lab()).unwrap().models.clear();
        assert_eq!(faults(&record, &off), Vec::<String>::new());
    }

    /// The mirror whose version 5e4673b0 the settings of `models-serving`
    /// share the id with.
    fn mirror() -> ModelSource {
        ModelSource::parse("s3://acme-mirror/m-1453966002").unwrap()
    }

    /// An id is short, and other settings are found that give it: they are
    /// another version all the same.
    #[test]
    fn an_id_that_stays_keeps_its_settings() {
        for phase in [
            ModelPhase::Serving,
            ModelPhase::Proving,
            ModelPhase::Leaving,
        ] {
            let mut base = tree("models-serving");
            let version = &mut entry(&mut base).versions[0];
            version.phase = phase;
            version.weight = if phase == ModelPhase::Serving { 100 } else { 0 };
            accepted(&mut base).source = mirror();
            let mut head = base.clone();
            let version = &mut entry(&mut head).versions[0];
            version.source = mirror();
            assert_eq!(version.id, version.computed_id());
            assert_eq!(
                faults(&base, &head)[0],
                "changes the source of version 5e4673b0 of growth/answers and keeps its id: an id stands for the settings that its version came with. Other settings are another version, which is proven first, under an id of its own",
                "{phase:?}"
            );
        }
        // Nor does a proof of the one open the model with the other.
        let (mut base, mut head, _) = opened_with("prove-growth-answers-5e4673b0-1", PROOF);
        accepted(&mut base).source = mirror();
        accepted(&mut head).source = mirror();
        entry(&mut head).versions[0].source = mirror();
        let said = faults(&base, &head);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(said[0].starts_with("changes the source of version 5e4673b0"));
    }

    /// Every setting makes another version, and what moves with the load
    /// makes none.
    #[test]
    fn a_version_is_the_same_only_with_every_setting() {
        let was = entry(&mut tree("models-serving")).versions[0].clone();
        let changed = |change: &dyn Fn(&mut ModelVersion)| {
            let mut version = was.clone();
            change(&mut version);
            assert_ne!(version, was);
            same_version(&was, &version) && same_version(&version, &was)
        };
        assert!(!changed(&|v| v.id = "00000000".to_owned()));
        assert!(!changed(&|v| v.source = mirror()));
        assert!(!changed(&|v| v.gpu.kind = gpu(L4)));
        assert!(!changed(&|v| v.gpu.count = 2));
        assert!(!changed(&|v| v.max_model_len = 4096));
        assert!(!changed(&|v| v.router = Router::CacheAware));
        assert!(!changed(&|v| v.cpu_tier = Some(quantity("8Gi"))));
        assert!(!changed(
            &|v| v.kv_cache = Some(tenir_record::model::KvCache::Fp8)
        ));
        assert!(!changed(&|v| v.mtp = Some(1)));
        assert!(changed(&|v| v.replicas = 2));
        assert!(changed(&|v| v.weight = 50));
        assert!(changed(&|v| v.phase = ModelPhase::Leaving));
    }

    fn quantity(text: &str) -> tenir_record::values::Quantity {
        tenir_record::values::Quantity::parse(text).unwrap()
    }

    /// The settings that are added to a version that serves are not in the
    /// first one, each on its own.
    #[test]
    fn a_first_version_has_no_later_setting() {
        let base = tree("models-accepted");
        type Setting = (&'static str, fn(&mut ModelVersion));
        let settings: [Setting; 4] = [
            ("router cacheAware", |v| v.router = Router::CacheAware),
            ("cpuTier 8Gi", |v| v.cpu_tier = Some(quantity("8Gi"))),
            ("kvCache fp8", |v| {
                v.kv_cache = Some(tenir_record::model::KvCache::Fp8);
            }),
            ("mtp 1", |v| v.mtp = Some(1)),
        ];
        for (words, set) in settings {
            let mut head = tree("models-proving");
            let version = &mut entry(&mut head).versions[0];
            set(version);
            version.id = version.computed_id();
            let said = faults(&base, &head);
            assert_eq!(said.len(), 1, "{words}: {said:#?}");
            assert!(
                said[0].contains(&format!(
                    "of growth/answers with {words}, and no version of it serves"
                )),
                "{words}: {said:#?}"
            );
        }
    }

    const BATCH: &str =
        "  batch:\n    shape: { prompt: 4000-30000, output: 500 }\n    sheddable: true\n";

    /// The classes of the file of `growth/answers`, with `from` as `to`.
    fn traffic(from: &str, to: &str) -> tenir_record::traffic::Traffic {
        let file = include_str!(
            "../../../fixtures/records/trees/models-accepted/workloads/growth/answers/workload.yaml"
        );
        assert!(file.contains(from));
        let file: Workload = tenir_record::parse::from_yaml(&file.replace(from, to)).unwrap();
        file.model.unwrap().traffic
    }

    /// The change that opens a model does nothing else, though the accepted
    /// file asks for it.
    #[test]
    fn a_model_opens_with_the_words_it_was_proven_with() {
        let id = "prove-growth-answers-5e4673b0-1";
        let asks = |words: &str, change: &dyn Fn(&mut ModelWorkload)| {
            let (mut base, mut head, _) = opened_with(id, PROOF);
            change(accepted(&mut base));
            change(accepted(&mut head));
            let file = &head.workloads[&answers()].workload;
            let versions = entry(&mut head.clone()).versions.clone();
            *entry(&mut head) = PlacedModel::of(&answers(), file, versions, None).unwrap();
            let said = faults(&base, &head);
            assert_eq!(
                said,
                [format!(
                    "lets the callers of growth/answers in and changes its {words} too: that change makes the version serve, with a weight of 100, and does nothing else"
                )]
            );
        };
        asks("callers", &|m| {
            m.callers.pop();
        });
        asks("classes", &|m| {
            m.traffic = traffic(BATCH, "");
        });
        asks("servedName", &|m| m.name = Some(gpu("other")));
    }

    /// Each class that is promised something has its own step in the proof,
    /// and one that is promised nothing needs none.
    #[test]
    fn a_proof_has_a_step_for_each_class_with_an_slo() {
        let id = "prove-growth-answers-5e4673b0-1";
        let (mut base, mut head, _) = opened_with(id, PROOF);
        for record in [&mut base, &mut head] {
            accepted(record).traffic = traffic(
                "  batch:",
                "  documents:\n    shape: { prompt: 2000, output: 300 }\n    slo: { ttft: 5s, tpot: 80ms, goodput: 95% }\n  batch:",
            );
            let file = record.workloads[&answers()].workload.clone();
            let versions = entry(record).versions.clone();
            *entry(record) = PlacedModel::of(&answers(), &file, versions, None).unwrap();
        }
        assert_eq!(
            faults(&base, &head),
            [
                "lets the callers of growth/answers in to version 5e4673b0, and its proof prove-growth-answers-5e4673b0-1 has no step for its class documents: a version serves from the change that records its passed proof, the changelog entry prove-growth-answers-5e4673b0-<number> with the outcome done and passed steps: one for each class with an slo, named after the class, and for a model with several classes the step all-classes-at-the-same-time"
            ]
        );
        let both = PROOF.replace(
            "outcome: done",
            "  - id: documents\n    summary: s\n    startedAt: 2026-11-21T08:30:00Z\n    finishedAt: 2026-11-21T08:40:00Z\n    result: passed\noutcome: done",
        );
        let (_, other, key) = opened_with(id, &both);
        head.changelog
            .insert(key.clone(), other.changelog[&key].clone());
        assert_eq!(faults(&base, &head), Vec::<String>::new());
    }

    /// A proof is one that ended well, and the last one of a version says
    /// whether it is proven.
    #[test]
    fn the_last_proof_of_a_version_decides() {
        let id = |n: u32| format!("prove-growth-answers-5e4673b0-{n}");
        for outcome in ["undone", "declined", "failed"] {
            let text = PROOF.replace("outcome: done", &format!("outcome: {outcome}"));
            let (base, head, _) = opened_with(&id(1), &text);
            let said = faults(&base, &head);
            assert_eq!(said.len(), 1, "{said:#?}");
            assert!(said[0].contains("-5e4673b0-1 did not pass"), "{said:#?}");
        }
        let failed = PROOF
            .replace("result: passed", "result: failed")
            .replace("outcome: done", "outcome: failed");
        // A step that failed is not mended by an outcome that says done.
        let bad = PROOF.replace("result: passed", "result: failed");
        let (base, head, _) = opened_with(&id(1), &bad);
        let said = faults(&base, &head);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(said[0].contains("-1 did not pass"), "{said:#?}");
        let open = PROOF.replace("outcome: done\n", "");
        // (the number and text of one, the ones of another, what is said)
        for (one, two, why) in [
            ((1, PROOF), (2, failed.as_str()), Some("-2 did not pass")),
            ((9, PROOF), (10, failed.as_str()), Some("-10 did not pass")),
            ((1, PROOF), (2, open.as_str()), Some("-2 is not over")),
            ((9, failed.as_str()), (10, PROOF), None),
        ] {
            let (base, mut head, _) = opened_with(&id(one.0), one.1);
            let (_, other, key) = opened_with(&id(two.0), two.1);
            head.changelog
                .insert(key.clone(), other.changelog[&key].clone());
            let said = faults(&base, &head);
            match why {
                None => assert_eq!(said, Vec::<String>::new()),
                Some(why) => {
                    assert_eq!(said.len(), 1, "{said:#?}");
                    assert!(said[0].contains(why), "{said:#?}");
                }
            }
        }
    }

    /// The team lowered its file, or moved it to another GPU, and took a
    /// caller out: the caller goes, whatever the version that serves holds.
    #[test]
    fn a_caller_goes_though_the_file_allows_less_than_what_runs() {
        for gpus in [
            BTreeMap::from([(gpu(H100), 1)]),
            BTreeMap::from([(gpu(L4), 2)]),
        ] {
            let mut base = tree("models-serving");
            entry(&mut base).versions[0].gpu.count = 2;
            accepted(&mut base).gpus = gpus.clone();
            accepted(&mut base).callers.pop();
            let mut head = base.clone();
            entry(&mut head).callers.pop();
            assert_eq!(faults(&base, &head), Vec::<String>::new());
            // One that takes more is held to the file.
            entry(&mut head).versions[0].replicas = 2;
            let said = faults(&base, &head);
            assert_eq!(said.len(), 1, "{said:#?}");
            assert_eq!(
                said[0],
                if gpus.contains_key(&gpu(H100)) {
                    "places growth/answers on 4 nvidia-h100-80gb, all its versions and copies together, and its accepted file allows 1: what it had there takes 2 with one copy of each version, so leave its versions and copies as they are, or have its team accept more under allocation.gpus"
                } else {
                    "places growth/answers on 4 nvidia-h100-80gb, a type that its accepted file does not name: as long as a version runs on nvidia-h100-80gb, the file names it under allocation.gpus"
                }
            );
        }
        // So is a version that comes, or that opens, though the entry takes
        // no more than it did: that is not what the team accepts by now.
        let (mut base, mut open, _) = opened_with("prove-growth-answers-5e4673b0-1", PROOF);
        let mut comes = base.clone();
        let version = &mut entry(&mut comes).versions[0];
        version.max_model_len = 65_536;
        version.id = version.computed_id();
        accepted(&mut base).gpus = BTreeMap::from([(gpu(L4), 2)]);
        for head in [&mut comes, &mut open] {
            accepted(head).gpus = BTreeMap::from([(gpu(L4), 2)]);
            let said = faults(&base, head);
            assert_eq!(said.len(), 1, "{said:#?}");
            assert!(
                said[0]
                    .contains("on 1 nvidia-h100-80gb, a type that its accepted file does not name"),
                "{said:#?}"
            );
        }
        // Two versions of one GPU each, where the file allows one.
        let mut base = tree("models-serving");
        let mut head = tree("models-beside");
        for record in [&mut base, &mut head] {
            accepted(record).gpus = BTreeMap::from([(gpu(H100), 1)]);
        }
        let said = faults(&base, &head);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(
            said[0].contains("allows 1: one copy of each of its 2 versions there takes 2, so it needs one version less there, or have its team accept more"),
            "{said:#?}"
        );
    }

    /// The file names another GPU in place of the one of the version that
    /// serves: that one stays on it while one on the other is tried, and no
    /// version comes to it any more.
    #[test]
    fn a_version_that_serves_stays_on_a_gpu_that_the_file_no_longer_names() {
        let mut base = tree("models-serving");
        accepted(&mut base).gpus = BTreeMap::from([(gpu(L4), 2)]);
        let beside = |kind: &str| {
            let mut head = base.clone();
            let mut version = tree("models-beside").platforms[&lab()].models[0].versions[1].clone();
            version.gpu.kind = gpu(kind);
            version.id = version.computed_id();
            entry(&mut head).versions.push(version);
            faults(&base, &head).join("\n")
        };
        let unnamed = "nvidia-h100-80gb, a type that its accepted file does not name";
        assert!(!beside(L4).contains("does not name"), "{}", beside(L4));
        assert!(beside(H100).contains(unnamed), "{}", beside(H100));
    }

    /// What a refusal for the GPUs says to do is something the gate then lets
    /// through.
    #[test]
    fn a_refusal_for_the_gpus_names_a_way_out() {
        // One that serves on more than its lowered file allows, and another
        // type beside it: less of the other one is no help.
        let two = BTreeMap::from([(gpu(H100), 1), (gpu(L4), 2)]);
        let mut base = tree("models-serving");
        entry(&mut base).versions[0].gpu.count = 2;
        accepted(&mut base).gpus = two;
        let mut head = base.clone();
        let mut beside = tree("models-beside").platforms[&lab()].models[0].versions[1].clone();
        beside.gpu.kind = gpu(L4);
        beside.id = beside.computed_id();
        entry(&mut head).versions.push(beside);
        let said = faults(&base, &head).join("\n");
        assert!(
            said.contains("on 2 nvidia-h100-80gb, all its versions and copies together, and its accepted file allows 1: what it had there takes 2 with one copy of each version, so leave its versions"),
            "{said}"
        );
        assert_eq!(faults(&base, &base), Vec::<String>::new());

        // A first version with more in a copy than the file allows.
        let mut head = tree("models-proving");
        entry(&mut head).versions[0].gpu.count = 3;
        let id = entry(&mut head).versions[0].computed_id();
        entry(&mut head).versions[0].id = id.clone();
        accepted(&mut head).gpus = BTreeMap::from([(gpu(H100), 2)]);
        let mut base = head.clone();
        base.platforms.get_mut(&lab()).unwrap().models.clear();
        let said = faults(&base, &head).join("\n");
        assert!(
            said.contains(&format!("allows 2: one copy of its version {id} takes 3, so it needs a version with fewer in each copy, or have")),
            "{said}"
        );
    }

    /// A model that answers its callers keeps its classes: the file may
    /// promise something else by now, and everything but that is placed.
    #[test]
    fn a_model_that_serves_keeps_the_classes_it_had() {
        let mut base = tree("models-serving");
        accepted(&mut base).traffic = traffic(BATCH, "");
        let placed = |record: &mut Snapshot| {
            let file = record.workloads[&answers()].workload.clone();
            let versions = entry(record).versions.clone();
            PlacedModel::of(&answers(), &file, versions, None).unwrap()
        };
        let mut head = base.clone();
        *entry(&mut head) = placed(&mut head);
        const REFUSED: &str = "changes the classes of growth/answers while it answers its callers: a new class or promise needs a proof first. A version that is tried beside the one that serves has it as classes of its own, and the callers get it once that version answers all of them";
        assert_eq!(faults(&base, &head), [REFUSED]);
        // Not with a new version beside it either, which comes with classes
        // of its own.
        let mut beside = head.clone();
        let version = tree("models-beside").platforms[&lab()].models[0].versions[1].clone();
        entry(&mut beside).versions.push(version);
        assert_eq!(faults(&base, &beside), [REFUSED]);
        let promised = entry(&mut beside).classes.clone();
        entry(&mut beside).classes = entry(&mut base).classes.clone();
        const UNTOLD: &str = "places growth/answers with another traffic than its accepted file";
        assert_eq!(faults(&base, &beside), [UNTOLD]);
        entry(&mut beside).versions[1].classes = Some(promised);
        assert_eq!(faults(&base, &beside), Vec::<String>::new());
        // It keeps the one that it came with, whatever the file asks for next.
        let mut asks = beside.clone();
        accepted(&mut asks).traffic = traffic("ttft: 1s", "ttft: 2s");
        let mut noted = asks.clone();
        entry(&mut noted).callers.pop();
        accepted(&mut noted).callers.pop();
        assert_eq!(faults(&asks, &noted), Vec::<String>::new());
        let mut follows = asks.clone();
        let classes = tenir_record::model::classes_of(accepted(&mut asks));
        entry(&mut follows).versions[1].classes = Some(classes);
        const HELD: &str = "changes the classes of version 34942485 of growth/answers: a version keeps the ones that it came with, as it keeps its settings. One that is held to others is tried anew, once this one is gone";
        assert_eq!(faults(&asks, &follows), [HELD]);
        entry(&mut follows).versions[1].classes = None;
        assert_eq!(faults(&asks, &follows), [HELD, UNTOLD]);
        // Nor does one that answers some of the calls, or all of them.
        for steps in 1..=2 {
            let mut answers = asks.clone();
            entry(&mut answers).versions[0].replicas = 2;
            for _ in 0..steps {
                let (_, next) = entry(&mut answers).next_step().unwrap();
                *entry(&mut answers) = next;
            }
            let mut eased = answers.clone();
            let classes = tenir_record::model::classes_of(accepted(&mut eased));
            entry(&mut eased).versions[1].classes = Some(classes);
            assert!(
                faults(&answers, &eased).contains(&HELD.to_owned()),
                "{steps}"
            );
        }
        // A caller and a copy need no proof, and come and go.
        accepted(&mut base).callers.pop();
        let mut head = base.clone();
        entry(&mut head).callers.pop();
        entry(&mut head).versions[0].replicas = 2;
        for record in [&mut base, &mut head] {
            for_two_copies(record);
        }
        assert_eq!(faults(&base, &head), Vec::<String>::new());

        // One on trial follows its file, and may be changed without it too.
        let mut base = tree("models-proving");
        accepted(&mut base).traffic = traffic(BATCH, "");
        accepted(&mut base).callers.pop();
        let mut head = base.clone();
        *entry(&mut head) = placed(&mut head);
        assert_eq!(faults(&base, &head), Vec::<String>::new());
        entry(&mut head).classes = entry(&mut base).classes.clone();
        assert_eq!(faults(&base, &head), Vec::<String>::new());
        // Its first version comes with what the file promises, and so does
        // another that takes its place.
        let nothing = {
            let mut nothing = base.clone();
            nothing.platforms.get_mut(&lab()).unwrap().models.clear();
            nothing
        };
        const OTHER: &str = "places growth/answers with another traffic than its accepted file";
        assert_eq!(faults(&nothing, &head), [OTHER]);
        let version = &mut entry(&mut head).versions[0];
        version.max_model_len = 65_536;
        version.id = version.computed_id();
        assert_eq!(faults(&base, &head), [OTHER]);
    }

    /// The callers move to a newer version one step at a time, whatever the
    /// file asks for by then, and nothing else moves them.
    #[test]
    fn the_callers_move_to_a_newer_version_in_steps() {
        let mut base = tree("models-beside");
        entry(&mut base).versions[0].replicas = 3;
        accepted(&mut base).gpus = BTreeMap::from([(gpu(H100), 6)]);
        let charter = base.charters.get_mut(&lab()).unwrap();
        let team = charter
            .allocations
            .values_mut()
            .filter_map(|a| a.gpus.get_mut(&gpu(H100)));
        team.for_each(|share| *share = 6);
        let id = "prove-growth-answers-34942485-1";
        let (_, proven, key) = opened_with(id, PROOF);
        let mut told = Vec::new();
        while let Some((step, next)) = entry(&mut base).next_step() {
            let mut head = base.clone();
            *entry(&mut head) = next.clone();
            if step == Step::Opens {
                let said = faults(&base, &head);
                assert_eq!(said.len(), 1, "{said:#?}");
                assert!(
                    said[0].contains("34942485, with no proof of it"),
                    "{said:#?}"
                );
                let entry = proven.changelog[&key].clone();
                head.changelog.insert(key.clone(), entry);
            }
            assert_eq!(faults(&base, &head), Vec::<String>::new(), "{step:?}");
            // The file may ask for something else by now.
            let mut asks = (base.clone(), head.clone());
            for record in [&mut asks.0, &mut asks.1] {
                accepted(record).traffic = traffic(BATCH, "");
                accepted(record).callers.pop();
            }
            assert_eq!(faults(&asks.0, &asks.1), Vec::<String>::new(), "{step:?}");
            // With a caller beside it, it is no step. A copy and a caller
            // come together, as they do for a version alone.
            let mut more = asks.1.clone();
            entry(&mut more).callers.pop();
            let refused = !faults(&asks.0, &more).is_empty();
            assert_eq!(refused, step != Step::Grows, "{step:?}");
            // Nor is a weight that goes back, or the version that answers
            // most of the calls that goes.
            if step == Step::Shifts {
                let mut back = base.clone();
                let versions = &mut entry(&mut back).versions;
                (versions[0].weight, versions[1].weight) = (100, 0);
                versions[1].phase = ModelPhase::Proving;
                let said = faults(&base, &back).join("\n");
                assert!(said.contains("The next one sets the weights"), "{said}");
                let mut gone = base.clone();
                entry(&mut gone).versions.remove(0);
                entry(&mut gone).versions[0].weight = 100;
                let said = faults(&base, &gone).join("\n");
                assert!(said.contains("removes version 5e4673b0"), "{said}");
            }
            // More copies than the file allows are no step either.
            if step == Step::Grows {
                let mut tight = (base.clone(), head.clone());
                for record in [&mut tight.0, &mut tight.1] {
                    accepted(record).gpus = BTreeMap::from([(gpu(H100), 1)]);
                }
                assert_eq!(faults(&tight.0, &tight.1).len(), 1);
            }
            told.push(step);
            base = head;
        }
        use Step::{Ends, Grows, Opens, Shifts};
        assert_eq!(told, [Opens, Grows, Shifts, Grows, Shifts, Ends]);
    }

    /// A model that serves, whose file and share have `gpus` of its GPUs and
    /// whose proof measured this many calls at a time on one copy.
    fn measured_at(calls: &str, gpus: u32) -> Snapshot {
        let mut base = tree("models-serving");
        entry(&mut base).versions[0].replicas = 1;
        accepted(&mut base).gpus = BTreeMap::from([(gpu(H100), gpus)]);
        let charter = base.charters.get_mut(&lab()).unwrap();
        let growth = Name::new("growth").unwrap();
        let share = &mut charter.allocations.get_mut(&growth).unwrap().gpus;
        share.insert(gpu(H100), gpus);
        // Its other models hold nothing.
        base.workloads
            .remove(&WorkloadRef::parse("growth/notes").unwrap());
        let version = entry(&mut base).versions[0].id.clone();
        let id = format!("prove-growth-answers-{version}-1");
        let (_, proven, key) = opened_with(&id, PROOF);
        let mut proof = proven.changelog[&key].clone();
        let step = proof.steps.iter_mut().find(|s| s.id.as_str() == "chat");
        let step = step.expect("the proof of its class");
        step.checks.push(tenir_record::changelog::CheckRecord {
            name: scaling::IN_FLIGHT.to_owned(),
            result: tenir_record::changelog::CheckResult::Passed,
            at: step.finished_at.unwrap(),
            evidence: scaling::in_flight(scaling::Held::Most(calls.parse().unwrap()), 1),
        });
        base.changelog.insert(key, proof);
        base
    }

    /// `base` with between `least` and `most` copies, by `calls`.
    fn scaled(base: &Snapshot, least: u32, most: u32, calls_per_copy: u32) -> Snapshot {
        let mut head = base.clone();
        let model = entry(&mut head);
        model.versions[0].replicas = most;
        model.scaling = Some(scaling::ModelScaling {
            least,
            calls_per_copy,
        });
        head
    }

    /// The numbers between which the copies follow their callers, and by what,
    /// are those of the record: its file, the share and the proof.
    #[test]
    fn copies_follow_the_callers_by_what_the_record_says_alone() {
        let base = measured_at("40", 4);
        let good = scaled(&base, 2, 3, 32);
        assert_eq!(faults(&base, &good), Vec::<String>::new());
        let said = changes(&base, &good);
        assert!(
            matches!(&said[..], [Change::ModelCopies { .. }]),
            "{said:#?}"
        );
        for (least, most, calls, why) in [
            (2, 4, 32, "runs between 2 and 4 copies"),
            (1, 3, 32, "runs between 1 and 3 copies"),
            (2, 3, 40, "with 40 calls at a time on each, and it is 32"),
        ] {
            let said = faults(&base, &scaled(&base, least, most, calls));
            assert_eq!(said.len(), 1, "{said:#?}");
            assert!(said[0].contains(why), "{said:#?}");
        }
        // Nobody measured it: there is no such number.
        let mut old = base.clone();
        for proof in old.changelog.values_mut() {
            for step in &mut proof.steps {
                step.checks.retain(|c| c.name != scaling::IN_FLIGHT);
            }
        }
        let said = faults(&old, &scaled(&old, 2, 3, 32));
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(said[0].contains("nobody measured"), "{said:#?}");
        // The share has less than the file asks for.
        let mut tight = base.clone();
        let charter = tight.charters.get_mut(&lab()).unwrap();
        for team in charter.allocations.values_mut() {
            for share in team.gpus.values_mut() {
                *share = 3;
            }
        }
        let said = faults(&tight, &scaled(&tight, 2, 3, 32)).join("\n");
        assert!(said.contains("leave it 3 nvidia-h100-80gb"), "{said}");
    }

    /// The numbers hold where something else changes with them too.
    #[test]
    fn a_caller_that_goes_brings_no_copy_beyond_the_most() {
        let base = scaled(&measured_at("40", 4), 2, 3, 32);
        let mut head = scaled(&base, 2, 4, 32);
        let gone = tenir_record::agent::Caller::parse("support/desk").unwrap();
        let mut base = base;
        entry(&mut base).callers.push(gone);
        let said = faults(&base, &head).join("\n");
        assert!(said.contains("runs between 2 and 4 copies"), "{said}");
        entry(&mut head).versions[0].replicas = 3;
        assert_eq!(faults(&base, &head), Vec::<String>::new());
    }

    /// Where no class found the most that one copy holds, there is no number to
    /// scale by. The smallest of those that did counts, and not that of a class
    /// that would hold more than was sent.
    #[test]
    fn a_limit_that_no_class_found_is_no_number() {
        let evidence = |base: &mut Snapshot, held, stage| {
            for proof in base.changelog.values_mut() {
                let checks = proof.steps.iter_mut().flat_map(|s| &mut s.checks);
                for check in checks.filter(|c| c.name == scaling::IN_FLIGHT) {
                    check.evidence = scaling::in_flight(held, stage);
                }
            }
        };
        let mut base = measured_at("40", 4);
        evidence(&mut base, scaling::Held::AtLeast(40.0), 8);
        let said = faults(&base, &scaled(&base, 2, 3, 32));
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(said[0].contains("nobody measured"), "{said:#?}");
        evidence(&mut base, scaling::Held::Most(40.0), 8);
        assert_eq!(
            faults(&base, &scaled(&base, 2, 3, 32)),
            Vec::<String>::new()
        );
    }

    /// Of several classes the smallest number counts, of those that found their
    /// limit. A class without any number leaves the others without one too.
    #[test]
    fn the_smallest_limit_of_a_class_counts() {
        use scaling::Held::{AtLeast, Most};
        let measured = |held: [Option<scaling::Held>; 3]| {
            let mut base = measured_at("40", 4);
            let class = entry(&mut base).classes[0].clone();
            let version = entry(&mut base).versions[0].clone();
            let id = format!("prove-growth-answers-{}-1", version.id);
            let key = (lab(), tenir_record::Id::new(id).unwrap());
            let proof = base.changelog.get_mut(&key).unwrap();
            let step = proof.steps.iter().find(|s| s.id.as_str() == "chat");
            let step = step.unwrap().clone();
            proof.steps.retain(|s| s.id.as_str() != "chat");
            let mut classes = Vec::new();
            for (name, held) in ["first", "second", "third"].into_iter().zip(held) {
                let mut class = class.clone();
                class.name = gpu(name);
                classes.push(class);
                let mut step = step.clone();
                step.id = gpu(name);
                match held {
                    Some(held) => step.checks[0].evidence = scaling::in_flight(held, 2),
                    None => step.checks.clear(),
                }
                proof.steps.push(step);
            }
            let model = entry(&mut base);
            model.classes = classes;
            let model = model.clone();
            scaling::measured(&base, &lab(), &model, &version)
        };
        let of = |a, b, c| measured([Some(a), Some(b), Some(c)]);
        assert_eq!(of(Most(40.0), Most(12.5), Most(90.0)), Some(Most(12.5)));
        assert_eq!(of(AtLeast(3.0), Most(40.0), Most(20.0)), Some(Most(20.0)));
        assert_eq!(
            of(AtLeast(9.0), AtLeast(3.0), AtLeast(5.0)),
            Some(AtLeast(3.0))
        );
        assert_eq!(measured([Some(Most(1.0)), None, Some(Most(2.0))]), None);
    }

    /// A version that another model of the team tries takes the GPU that was
    /// free, and none of a copy that serves here. That one's room is less too.
    #[test]
    fn a_trial_elsewhere_takes_no_copy_that_serves() {
        let mut base = scaled(&measured_at("40", 4), 2, 3, 32);
        let charter = base.charters.get_mut(&lab()).unwrap();
        let growth = Name::new("growth").unwrap();
        let share = &mut charter.allocations.get_mut(&growth).unwrap().gpus;
        share.insert(gpu(H100), 7);
        let mut other = entry(&mut base).clone();
        other.name = Name::new("others").unwrap();
        base.platforms
            .get_mut(&lab())
            .unwrap()
            .models
            .push(other.clone());
        let room = |record: &Snapshot| {
            let model = &record.platforms[&lab()].models[0];
            let version = &model.versions[0];
            let charter = &record.charters[&lab()];
            let room = scaling::room(record, &lab(), charter, model, version);
            (room, room.copies(1, 3).unwrap().most)
        };
        let of = |free, kept| scaling::Room { free, kept };
        assert_eq!(room(&base), (of(4, 4), 3));
        let mut tried = base.clone();
        let newer = entry(&mut tree("models-beside")).versions[1].clone();
        let models = &mut tried.platforms.get_mut(&lab()).unwrap().models;
        models[1].versions.push(newer);
        assert_eq!(room(&tried), (of(3, 4), 3));
        // Once it serves, its copies are its own.
        let models = &mut tried.platforms.get_mut(&lab()).unwrap().models;
        models[1].versions.pop();
        models[1].versions[0].replicas = 4;
        assert_eq!(room(&tried), (of(3, 3), 2));
    }

    /// With room for three copies two run. A new version is tried on the third,
    /// and only while it is there may one copy alone carry the callers.
    #[test]
    fn one_copy_alone_carries_the_callers_only_while_a_new_version_is_there() {
        let mut base = measured_at("40", 3);
        entry(&mut base).versions[0].replicas = 2;
        let mut alone = base.clone();
        entry(&mut alone).versions[0].replicas = 1;
        let said = faults(&base, &alone);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(said[0].contains("and 2 run at least"), "{said:#?}");

        let newer = entry(&mut tree("models-beside")).versions[1].clone();
        assert_eq!(newer.phase, ModelPhase::Proving);
        let beside = |record: &Snapshot| {
            let mut record = record.clone();
            entry(&mut record).versions.push(newer.clone());
            record
        };
        let (two, one) = (beside(&base), beside(&alone));
        assert_eq!(faults(&two, &one), Vec::<String>::new());
        // And back, where the calls need both after all.
        assert_eq!(faults(&one, &two), Vec::<String>::new());
        // Its files are still fetched: nobody is about to call it.
        let (mut two, mut one) = (two, one);
        for record in [&mut two, &mut one] {
            entry(record).versions[1].phase = ModelPhase::Fetching;
        }
        assert_eq!(faults(&two, &one).len(), 1);
    }

    /// The version that took over follows its callers while the one before it is
    /// held, on the GPUs that this one leaves. Whatever its numbers are, the
    /// callers can go back in one change.
    #[test]
    fn a_new_version_follows_its_callers_beside_the_one_that_is_held() {
        let mut base = measured_at("40", 5);
        entry(&mut base).versions[0].replicas = 2;
        let newer = entry(&mut tree("models-beside")).versions[1].clone();
        let proof = base.changelog.values().next_back().unwrap().clone();
        let id = format!("prove-growth-answers-{}-1", newer.id);
        let key = (lab(), tenir_record::Id::new(id).unwrap());
        base.changelog.insert(key, proof);
        entry(&mut base).versions.push(newer);
        while entry(&mut base).versions[0].phase != ModelPhase::Leaving {
            let (_, next) = entry(&mut base).next_step().unwrap();
            *entry(&mut base) = next;
        }
        let follows = |least, most, calls_per_copy| {
            let mut head = base.clone();
            let model = entry(&mut head);
            model.versions[1].replicas = most;
            model.scaling = Some(scaling::ModelScaling {
                least,
                calls_per_copy,
            });
            head
        };
        let head = follows(2, 3, 32);
        assert_eq!(faults(&base, &head), Vec::<String>::new());
        let said = changes(&base, &head);
        assert!(
            matches!(&said[..], [Change::ModelCopies { version, .. }] if version == "34942485"),
            "{said:#?}"
        );
        for (least, most) in [(1, 3), (2, 4)] {
            let said = faults(&base, &follows(least, most, 32)).join("\n");
            assert!(said.contains("it is between 2 and 3"), "{said}");
            assert!(
                said.contains("version 5e4673b0 keeps its 2 until it goes"),
                "{said}"
            );
        }
        // Without a count of its calls it has all of them.
        let mut all = head.clone();
        entry(&mut all).scaling = None;
        assert_eq!(faults(&base, &all), Vec::<String>::new());

        let mut back = head.clone();
        *entry(&mut back) = entry(&mut head.clone()).taken_back().unwrap();
        assert_eq!(entry(&mut back).scaling, None);
        assert_eq!(faults(&head, &back), Vec::<String>::new());
        let said = changes(&head, &back);
        assert!(
            matches!(&said[..], [Change::ModelTakenBack { .. }]),
            "{said:#?}"
        );
    }

    /// Before the callers of a scaled model move, or it goes, its number is
    /// fixed in a change of its own.
    #[test]
    fn a_scaled_model_goes_only_after_its_number_is_fixed() {
        let base = scaled(&measured_at("40", 4), 2, 3, 32);
        for count in [2, 3] {
            let mut fixed = base.clone();
            let model = entry(&mut fixed);
            (model.scaling, model.versions[0].replicas) = (None, count);
            assert_eq!(faults(&base, &fixed), Vec::<String>::new(), "{count}");
            // Not so with a number below the least.
            let mut fewer = fixed.clone();
            entry(&mut fewer).versions[0].replicas = 1;
            let said = faults(&base, &fewer);
            assert_eq!(said.len(), 1, "{said:#?}");
            assert!(said[0].contains("and 2 run at least"), "{said:#?}");
            // It goes from there.
            let mut gone = fixed.clone();
            gone.workloads.remove(&answers());
            gone.platforms.get_mut(&lab()).unwrap().models.clear();
            let said = faults(&fixed, &gone).join("\n");
            assert!(!said.contains("is fixed first"), "{said}");
        }
        let mut gone = base.clone();
        gone.workloads.remove(&answers());
        gone.platforms.get_mut(&lab()).unwrap().models.clear();
        let said = faults(&base, &gone).join("\n");
        assert!(said.contains("their number is fixed first"), "{said}");
        // Its file may be gone by the time its number is fixed.
        let mut fixed = base.clone();
        fixed.workloads.remove(&answers());
        let mut without = base.clone();
        without.workloads.remove(&answers());
        entry(&mut fixed).scaling = None;
        assert_eq!(faults(&without, &fixed), Vec::<String>::new());
    }

    /// From any step the callers go back in one change that needs no proof,
    /// whatever the file asks for by then. The version that they come from
    /// leaves after that, and the entry can change meanwhile.
    #[test]
    fn the_callers_go_back_from_any_step() {
        let mut base = tree("models-beside");
        entry(&mut base).versions[0].replicas = 2;
        accepted(&mut base).traffic = traffic(BATCH, "");
        assert_eq!(entry(&mut base).taken_back(), None);
        // One copy, the other one, and the last of the calls.
        for _ in 0..3 {
            let (_, next) = entry(&mut base).next_step().unwrap();
            *entry(&mut base) = next;
            let mut head = base.clone();
            *entry(&mut head) = entry(&mut base).taken_back().unwrap();
            assert_eq!(faults(&base, &head), Vec::<String>::new());
            let (was, back) = (entry(&mut base).clone(), entry(&mut head).clone());
            assert_eq!(taken_back(&was, &back).as_deref(), Some("5e4673b0"));
            assert_eq!(moved_on(&was, &back), None);
            // Nothing else goes with it: the change is another one then.
            let mut more = head.clone();
            entry(&mut more).callers.pop();
            assert!(!faults(&base, &more).is_empty());
            // A caller goes while the newer version ends its answers.
            let mut drops = head.clone();
            entry(&mut drops).callers.pop();
            accepted(&mut drops).callers.pop();
            assert_eq!(faults(&head, &drops), Vec::<String>::new());
            // The version that serves does not go in its place.
            let mut wrong = head.clone();
            entry(&mut wrong).versions.remove(0);
            let said = faults(&head, &wrong).join("\n");
            assert!(
                said.contains("were taken back to version 5e4673b0. The next change takes version 34942485 away"),
                "{said}"
            );
            let mut cleared = head.clone();
            entry(&mut cleared).versions.pop();
            assert_eq!(faults(&head, &cleared), Vec::<String>::new());
            let was = entry(&mut head).clone();
            assert_eq!(
                moved_on(&was, entry(&mut cleared)),
                Some(("34942485".to_owned(), Step::Clears))
            );
        }
    }

    /// The one that takes over is the last of the two.
    #[test]
    fn a_new_version_comes_after_the_one_that_serves() {
        let (base, mut head) = (tree("models-serving"), tree("models-beside"));
        assert_eq!(faults(&base, &head), Vec::<String>::new());
        entry(&mut head).versions.reverse();
        let said = faults(&base, &head);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(
            said[0].contains("in another order than they came"),
            "{said:#?}"
        );
        // Two that both serve do not change places: the calls would go back.
        let mut base = tree("models-beside");
        entry(&mut base).versions[0].replicas = 2;
        let (_, next) = entry(&mut base).next_step().unwrap();
        *entry(&mut base) = next;
        let mut head = base.clone();
        entry(&mut head).versions.reverse();
        let said = faults(&base, &head);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(
            said[0].contains("in another order than they came"),
            "{said:#?}"
        );
    }

    /// Another caller may wait for a person, and the new version that the same
    /// file asks for does not wait with it. A change of the callers is still
    /// what the file says.
    #[test]
    fn a_new_version_comes_before_a_caller_that_the_file_names() {
        let (mut base, mut head) = (tree("models-serving"), tree("models-beside"));
        for record in [&mut base, &mut head] {
            accepted(record).callers.pop();
        }
        assert_eq!(faults(&base, &head), Vec::<String>::new());
        entry(&mut head).callers.remove(0);
        assert_eq!(
            faults(&base, &head),
            ["places growth/answers with another serve.callers than its accepted file"]
        );
    }

    /// The versions that stay are not held to the size of a node again: a
    /// charter may have changed since, and a caller comes and goes anyway.
    #[test]
    fn a_version_that_stays_is_not_held_to_a_node_again() {
        let mut base = tree("models-serving");
        entry(&mut base).versions[0].gpu.count = 2;
        accepted(&mut base).callers.pop();
        let mut head = base.clone();
        entry(&mut head).callers.pop();
        assert_eq!(base.charters[&lab()].gpus[&gpu(H100)].per_node, 1);
        assert_eq!(faults(&base, &head), Vec::<String>::new());
        // One that comes is.
        base.platforms.get_mut(&lab()).unwrap().models.clear();
        let version = &mut entry(&mut head).versions[0];
        (version.phase, version.weight) = (ModelPhase::Proving, 0);
        let said = faults(&base, &head);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(said[0].contains("and a node of lab has 1"), "{said:#?}");
    }

    /// The example that a team reads has a GPU that the team may use.
    #[test]
    fn a_team_reads_an_example_with_a_gpu_it_has() {
        let mut record = tree("models-accepted");
        let mut charter = record.charters[&lab()].clone();
        let model = accepted(&mut record);
        model.gpus.clear();
        let growth = gpu("growth");
        let shares = &mut charter.allocations.get_mut(&growth).unwrap().gpus;
        shares.remove(&gpu(H100));
        let said = how_to_complete(&answers(), model, &charter);
        assert!(said.contains(L4) && !said.contains(H100), "{said}");
        // Without a share, any that the charter describes.
        charter.allocations.remove(&growth);
        let said = how_to_complete(&answers(), model, &charter);
        assert!(said.contains(H100), "{said}");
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
