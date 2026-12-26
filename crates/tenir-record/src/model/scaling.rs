// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How many copies of a model run, and by what they follow its callers.
//!
//! Both come from what the record holds already, so that Tenir and the gate
//! work them out alike, and nobody is asked anything new:
//!
//! - **Between which numbers** ([`copies`]). The accepted file and the team's
//!   share say how many GPUs the model may hold ([`room`]). One copy of
//!   those is kept free, so that a new version can be tried while the model
//!   runs as many as it may. Two run at least, so that a node that is lost
//!   does not leave the model without one. While the callers move to a new
//!   version, both run as many as the calls need, and fewer than two where only
//!   that fits ([`fit_both`]). While the one before is held after that, it keeps
//!   its copies, and the new one has all other GPUs ([`due`]).
//! - **When one more comes** ([`calls_per_copy`]). The proof that let the
//!   callers in sent each class alone at a load that rose, and measured how many
//!   calls one copy had at a time under the highest load at which the class kept
//!   its promise. That is what a copy holds only where the class missed it at
//!   the next load: a class that kept it to the end holds that many at least,
//!   and how many more is not known. The smallest number of a class that found
//!   its limit counts ([`measured`]), since nobody says which classes call next,
//!   and a copy more comes at 80% of it. Where none did, nothing scales the
//!   model.
//!
//! The number of calls at a time is what the model server itself says: those
//! that it works on and those that wait in it. The proof and what scales the
//! model read the same two numbers from the same Prometheus. How full a
//! server's cache is says less: it stays full of prompts that were read
//! before, whether or not anybody calls.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{ModelPhase, ModelVersion, PlacedModel};
use crate::changelog::{ChangelogEntry, Outcome};
use crate::charter::Charter;
use crate::name::Name;
use crate::parse::Errors;
use crate::snapshot::Snapshot;
use crate::values::WorkloadRef;
use crate::workload::Completeness;

/// Out of 100 calls that a copy was measured to hold at a time, how many it
/// has when one more copy comes.
pub const HEADROOM: u32 = 80;

/// The copies that run at least, where the GPUs are there for them.
const LEAST: u32 = 2;

/// The check of a proof's step that says how many calls one copy had at a time.
pub const IN_FLIGHT: &str = "calls-at-a-time";

/// What its evidence says after the number: of a class that found its limit, and
/// of one that did not.
const ON_ONE_COPY: &str = " calls at a time on one copy, ";
const AT_LEAST: &str = " calls at a time on one copy at least, ";

/// By what the copies of a model follow its callers. The most that run are the
/// `replicas` of the version that serves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ModelScaling {
    /// How many copies run at least.
    pub least: u32,
    /// With how many calls at a time on each copy one more copy comes: 80% of
    /// what one was measured to hold in the proof that let the callers in.
    pub calls_per_copy: u32,
}

/// Between which numbers of copies a model runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Copies {
    pub least: u32,
    pub most: u32,
    /// Whether the GPUs of one copy more are kept free, to try a new version.
    pub keeps_one_free: bool,
}

/// The copies of `per_copy` GPUs each that a model runs which may hold
/// `may_hold` of them. None where not one fits.
pub fn copies(per_copy: u32, may_hold: u32) -> Option<Copies> {
    let fit = may_hold.checked_div(per_copy).filter(|fit| *fit > 0)?;
    let keeps_one_free = fit > 1;
    let most = if keeps_one_free { fit - 1 } else { fit };
    Some(Copies {
        least: LEAST.min(most),
        most,
        keeps_one_free,
    })
}

/// How many GPUs of one type all versions of a model together may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Room {
    /// What nothing else of the team has, or is to have: the model grows no
    /// further.
    pub free: u32,
    /// The same where only what serves in the team's other models counts. A
    /// version that is tried there, or a model that is to come, takes none of
    /// the copies that serve here: it waits for its room.
    pub kept: u32,
}

impl Room {
    /// The copies of `version`, which answers every call, while `before` is held
    /// beside it without callers: no fewer than those with which it took over,
    /// and as many as the GPUs give that `before` does not hold. No other
    /// version is tried meanwhile, so none are kept for that.
    fn beside(self, version: &ModelVersion, before: &ModelVersion) -> Copies {
        let least = before.replicas.max(1);
        let held = if before.gpu.kind == version.gpu.kind {
            before.gpu.count.saturating_mul(before.replicas)
        } else {
            0
        };
        let left = |all: u32| all.saturating_sub(held) / version.gpu.count.max(1);
        let kept = left(self.kept).max(least);
        let free = left(self.free).clamp(least, kept);
        Copies {
            least,
            most: version.replicas.clamp(free, kept),
            keeps_one_free: false,
        }
    }

    /// The copies of `per_copy` GPUs each that a model runs in it, which may run
    /// `had` now. None where not one fits.
    pub fn copies(self, per_copy: u32, had: u32) -> Option<Copies> {
        let kept = copies(per_copy, self.kept)?;
        let free = copies(per_copy, self.free).map_or(0, |free| free.most);
        let most = had.clamp(free.min(kept.most), kept.most).max(1);
        let all = u64::from(per_copy) * (u64::from(most) + 1);
        Some(Copies {
            least: LEAST.min(most),
            most,
            keeps_one_free: all <= u64::from(self.free),
        })
    }
}

/// The room for the GPUs of the type of `version` that `model` has: what its
/// accepted file allows, as far as the team's share leaves it. Files that take
/// more than the share make it no larger: the quota of the team's namespace is
/// the share.
pub fn room(
    record: &Snapshot,
    cluster: &Name,
    charter: &Charter,
    model: &PlacedModel,
    version: &ModelVersion,
) -> Room {
    let (team, kind) = (&model.team, &version.gpu.kind);
    let accepted = |w: &WorkloadRef| {
        let dir = record.workloads.get(w)?;
        let is = dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared;
        let gpus = &dir.workload.model.as_ref().filter(|_| is)?.gpus;
        gpus.get(kind).copied()
    };
    let itself = model.workload();
    let Some(file) = accepted(&itself) else {
        return Room { free: 0, kept: 0 };
    };
    let share = charter.team_allocation(team);
    let share = share.and_then(|share| share.gpus.get(kind)).copied();
    let share = u64::from(share.unwrap_or(0));
    let placed = record.platforms.get(cluster);
    let placed = placed.map_or(&[][..], |platform| platform.models.as_slice());
    let others = || {
        placed
            .iter()
            .filter(|m| m.team == *team && m.name != model.name)
    };
    let holds = |v: &ModelVersion| {
        let of = u64::from(v.gpu.count) * u64::from(v.replicas);
        if v.gpu.kind == *kind { of } else { 0 }
    };
    let all: u64 = others().flat_map(|m| &m.versions).map(holds).sum();
    let serves: u64 = others().filter_map(PlacedModel::answering).map(holds).sum();
    let comes = record.workloads.keys().filter(|w| w.team == *team);
    let comes = comes.filter(|w| **w != itself && placed.iter().all(|m| m.workload() != **w));
    let comes: u64 = comes.filter_map(accepted).map(u64::from).sum();
    let left =
        |taken: u64| file.min(u32::try_from(share.saturating_sub(taken)).unwrap_or(u32::MAX));
    Room {
        free: left(all + comes),
        kept: left(serves),
    }
}

/// The copies of `version` of `model`, which answers every call, that are due by
/// what the record says. None where not one fits.
pub fn due(
    record: &Snapshot,
    cluster: &Name,
    charter: &Charter,
    model: &PlacedModel,
    version: &ModelVersion,
) -> Option<Copies> {
    let room = room(record, cluster, charter, model, version);
    match model.held_before(version) {
        Some(before) => Some(room.beside(version, before)),
        None => room.copies(version.gpu.count, version.replicas),
    }
}

/// With how many copies each both `serves` and `newer`, two versions of `model`,
/// fit into its room.
pub fn fit_both(
    record: &Snapshot,
    cluster: &Name,
    charter: &Charter,
    model: &PlacedModel,
    serves: &ModelVersion,
    newer: &ModelVersion,
) -> u32 {
    let free = room(record, cluster, charter, model, newer).free;
    let of_each = if serves.gpu.kind == newer.gpu.kind {
        serves.gpu.count.saturating_add(newer.gpu.count)
    } else {
        // What serves on another type of GPU keeps what it has.
        newer.gpu.count
    };
    free / of_each.max(1)
}

/// What a proof says that one copy holds at a time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Held {
    /// So many calls: with twice the load, a promise was missed.
    Most(f64),
    /// So many at least: no load that was sent was too much.
    AtLeast(f64),
}

/// The evidence of [`IN_FLIGHT`]: what one copy held on average over the stage
/// number `stage` of a class that was sent alone.
pub fn in_flight(held: Held, stage: usize) -> String {
    match held {
        Held::Most(calls) => format!(
            "{calls:.2}{ON_ONE_COPY}on average over stage {stage}, the highest load at which the class kept its promise"
        ),
        Held::AtLeast(calls) => format!(
            "{calls:.2}{AT_LEAST}on average over stage {stage}, the last one: the class kept its promise at every load that was sent, so the most that one copy holds was not found"
        ),
    }
}

/// With how many calls at a time on each copy one more comes, by the number
/// that one copy was measured to hold. One at least: a call runs on one copy,
/// and a second one makes it no faster. None for what is no number of calls.
pub fn calls_per_copy(measured: f64) -> Option<u32> {
    if !measured.is_finite() || measured <= 0.0 {
        return None;
    }
    let kept = (measured * f64::from(HEADROOM) / 100.0).floor();
    // A number of calls that no server has at a time is no measurement.
    (kept <= f64::from(u16::MAX)).then_some(kept.max(1.0) as u32)
}

/// How many calls one copy of `version` of `model` was measured to hold at a
/// time, by the last proof of the version that passed: the smallest number of a
/// class that found its limit, whichever of the classes call. Where none did,
/// the smallest that one holds at least. None where the proof has no number for
/// one of the classes with a promise.
pub fn measured(
    record: &Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> Option<Held> {
    let workload = model.workload();
    let stem = format!("prove-{}-{}-{}-", model.team, model.name, version.id);
    let proofs = record.changelog.iter().filter_map(|((at, name), entry)| {
        let number: u32 = name.as_str().strip_prefix(&stem)?.parse().ok()?;
        // Two teams and models can share a stem: the entry says whose it is.
        let is = at == cluster && entry.workloads.contains(&workload);
        (is && entry.outcome == Some(Outcome::Done)).then_some((number, entry))
    });
    let (_, last) = proofs.max_by_key(|(number, _)| *number)?;
    let promised = model.classes_for(version).iter();
    let promised = promised.filter(|class| class.promise.slo().is_some());
    let each: Option<Vec<Held>> = promised.map(|class| of_class(last, &class.name)).collect();
    each?.into_iter().reduce(|a, b| match (a, b) {
        (Held::Most(a), Held::Most(b)) => Held::Most(a.min(b)),
        (most @ Held::Most(_), _) | (_, most @ Held::Most(_)) => most,
        (Held::AtLeast(a), Held::AtLeast(b)) => Held::AtLeast(a.min(b)),
    })
}

/// The number that the entry of a proof has for a class.
fn of_class(entry: &ChangelogEntry, class: &Name) -> Option<Held> {
    let steps = entry.steps.iter();
    let checks = steps
        .filter(|step| step.id.as_str() == class.as_str())
        .flat_map(|step| &step.checks);
    let last = checks.filter(|check| check.name == IN_FLIGHT);
    let last = last.max_by_key(|check| check.at)?;
    let read = |after: &str| {
        let (number, _) = last.evidence.split_once(after)?;
        let number: f64 = number.parse().ok()?;
        (number.is_finite() && number > 0.0).then_some(number)
    };
    let most = read(ON_ONE_COPY).map(Held::Most);
    most.or_else(|| read(AT_LEAST).map(Held::AtLeast))
}

/// With how many calls at a time on each copy one more comes, by what a proof
/// `measured`. None where it did not find the most that one holds.
pub fn threshold(measured: Option<Held>) -> Option<u32> {
    match measured? {
        Held::Most(calls) => calls_per_copy(calls),
        Held::AtLeast(_) => None,
    }
}

/// How many copies `calls` at a time need, by what a proof `measured`. What one
/// holds at least is enough to say so.
pub fn needed(measured: Option<Held>, calls: f64) -> Option<u32> {
    let (Held::Most(held) | Held::AtLeast(held)) = measured?;
    let per_copy = f64::from(calls_per_copy(held)?);
    let needed = (calls / per_copy).ceil();
    let is_one = needed.is_finite() && (0.0..=f64::from(u16::MAX)).contains(&needed);
    is_one.then_some((needed as u32).max(1))
}

impl PlacedModel {
    /// By what the copies of `version`, one of this model's, follow its
    /// callers. None where their number is fixed.
    pub fn scales(&self, version: &ModelVersion) -> Option<&ModelScaling> {
        let serves = version.phase == ModelPhase::Serving;
        self.scaling.as_ref().filter(|_| serves)
    }

    /// The copies of `version`, one of this model's, that run at any time.
    pub fn least_copies(&self, version: &ModelVersion) -> u32 {
        let least = self.scales(version).map(|scaling| scaling.least);
        least.unwrap_or(version.replicas).max(1)
    }

    /// The model with `count` copies of the version that serves, one at least and
    /// no more than it may run: they follow its callers no more. None where they
    /// do not follow them.
    pub fn fixed_at(&self, count: u32) -> Option<Self> {
        self.scaling.as_ref()?;
        let mut fixed = self.clone();
        fixed.scaling = None;
        let mut versions = fixed.versions.iter_mut();
        let serves = versions.find(|v| v.phase == ModelPhase::Serving)?;
        serves.replicas = count.min(serves.replicas).max(1);
        Some(fixed)
    }

    /// Whether `next` is this model with its copies fixed at a number that is no
    /// more than it may run, and nothing else is another.
    pub fn is_fixed_by(&self, next: &Self) -> bool {
        let serves = next.answering().map_or(0, |v| v.replicas);
        self.fixed_at(serves).as_ref() == Some(next)
    }

    /// The version that answers every call, and whose copies can follow them. The
    /// one before it may still be held. Not so while the callers move: both
    /// numbers are the steps' to change then. Nor once they were taken back,
    /// until the version that they came from is gone.
    pub fn answers_all(&self) -> Option<&ModelVersion> {
        let mut stand = self.versions.iter().filter(|v| !v.phase.on_trial());
        let last = stand.next_back()?;
        let is = last.phase == ModelPhase::Serving
            && last.weight == 100
            && stand.all(|v| v.phase == ModelPhase::Leaving);
        is.then_some(last)
    }

    /// The version that is held beside `version`, which took its callers over.
    pub fn held_before(&self, version: &ModelVersion) -> Option<&ModelVersion> {
        let is_it = self.answers_all().is_some_and(|v| v.id == version.id);
        let before = self.versions.first().filter(|_| is_it);
        before.filter(|v| v.phase == ModelPhase::Leaving)
    }

    /// The version whose copies are all that is another in `next`: how many
    /// there are, or by what they follow the callers.
    pub fn copies_changed(&self, next: &Self) -> Option<&ModelVersion> {
        let serves = self.answers_all()?;
        let mut same = next.clone();
        same.scaling.clone_from(&self.scaling);
        let mut versions = same.versions.iter_mut();
        versions.find(|v| v.id == serves.id)?.replicas = serves.replicas;
        (same == *self && next != self).then_some(serves)
    }

    /// What is wrong with the scaling, as far as the entry alone can say.
    pub(super) fn validate_scaling(&self, errors: &mut Errors, field: &str) {
        let Some(scaling) = &self.scaling else {
            return;
        };
        let field = format!("{field}.scaling");
        let Some(serves) = self.answers_all() else {
            errors.push(
                field,
                "is there, and no version answers every call: the copies of a model follow its callers while one version serves them all, and their number is fixed before the callers move to another",
            );
            return;
        };
        if scaling.least == 0 {
            errors.push(format!("{field}.least"), "must be 1 or more");
        }
        if scaling.least >= serves.replicas {
            errors.push(
                format!("{field}.least"),
                format!(
                    "is {}, and {} copies run at most (replicas): leave scaling out where their number never changes",
                    scaling.least, serves.replicas
                ),
            );
        }
        if scaling.calls_per_copy == 0 {
            errors.push(format!("{field}.callsPerCopy"), "must be 1 or more");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shares of 1, 2, 3 and 6 GPUs, in copies of 1 and of 2.
    #[test]
    fn a_copy_is_kept_free_and_two_run_where_the_gpus_are_there() {
        let of = |per_copy, may_hold| {
            copies(per_copy, may_hold).map(|c| (c.least, c.most, c.keeps_one_free))
        };
        assert_eq!(of(1, 1), Some((1, 1, false)));
        assert_eq!(of(1, 2), Some((1, 1, true)));
        assert_eq!(of(1, 3), Some((2, 2, true)));
        assert_eq!(of(1, 6), Some((2, 5, true)));
        assert_eq!(of(2, 1), None);
        assert_eq!(of(2, 2), Some((1, 1, false)));
        assert_eq!(of(2, 3), Some((1, 1, false)));
        assert_eq!(of(2, 6), Some((2, 2, true)));
        assert_eq!(of(0, 6), None);
        for (per_copy, may_hold) in (1..5).flat_map(|c| (0..40).map(move |n| (c, n))) {
            let Some(copies) = copies(per_copy, may_hold) else {
                assert!(may_hold < per_copy);
                continue;
            };
            assert!(1 <= copies.least && copies.least <= copies.most);
            let kept = u32::from(copies.keeps_one_free);
            assert!((copies.most + kept) * per_copy <= may_hold);
        }
    }

    /// Another model's trial, or one that is to come, takes no copy that serves,
    /// and this one grows into nothing that they have.
    #[test]
    fn a_copy_that_serves_stays_while_another_model_takes_what_is_free() {
        let of = |free, kept, had| {
            let copies = Room { free, kept }.copies(1, had).unwrap();
            (copies.least, copies.most, copies.keeps_one_free)
        };
        assert_eq!(of(4, 4, 1), (2, 3, true));
        // The other one has the GPU that was free.
        assert_eq!(of(3, 4, 3), (2, 3, false));
        assert_eq!(of(3, 4, 2), (2, 2, true));
        assert_eq!(of(0, 4, 3), (2, 3, false));
        // A share that shrinks takes copies all the same.
        assert_eq!(of(2, 3, 5), (2, 2, false));
        assert_eq!(of(0, 1, 3), (1, 1, false));
        assert_eq!(Room { free: 0, kept: 0 }.copies(1, 3), None);
        for n in 1..40 {
            let same = Room { free: n, kept: n };
            assert_eq!(same.copies(2, 7), copies(2, n), "{n}");
        }
    }

    /// While the version before is held, the new one has every GPU that this one
    /// does not hold, and never fewer copies than it took over with.
    #[test]
    fn the_new_version_has_what_the_one_that_is_held_leaves() {
        let of = |per_copy: u32, replicas: u32| -> ModelVersion {
            serde_json::from_value(serde_json::json!({
                "id": "00000001", "source": "hf://acme/one:9c925d64d72725edaf899c6cb9c377fd0709d9c5",
                "gpu": { "type": "l4", "count": per_copy }, "maxModelLen": 4096,
                "router": "blind", "replicas": replicas, "weight": 100, "phase": "serving",
            }))
            .unwrap()
        };
        let copies = |free, kept, version: &ModelVersion, before: &ModelVersion| {
            let copies = Room { free, kept }.beside(version, before);
            (copies.least, copies.most)
        };
        assert_eq!(copies(3, 3, &of(1, 1), &of(1, 1)), (1, 2));
        assert_eq!(copies(5, 5, &of(1, 2), &of(1, 2)), (2, 3));
        assert_eq!(copies(4, 4, &of(1, 2), &of(1, 2)), (2, 2));
        assert_eq!(copies(9, 9, &of(2, 2), &of(1, 2)), (2, 3));
        // Another model tries a version meanwhile: no copy goes, and none comes.
        assert_eq!(copies(5, 6, &of(1, 4), &of(1, 2)), (2, 4));
        assert_eq!(copies(5, 6, &of(1, 2), &of(1, 2)), (2, 3));
        // A share that shrank leaves those with which it took over.
        assert_eq!(copies(1, 1, &of(1, 4), &of(1, 2)), (2, 2));
    }

    #[test]
    fn what_was_not_found_is_no_threshold_and_says_what_is_enough() {
        let (most, least) = (Some(Held::Most(10.0)), Some(Held::AtLeast(10.0)));
        assert_eq!((threshold(most), threshold(least)), (Some(8), None));
        assert_eq!(threshold(None), None);
        for held in [most, least] {
            let of = |calls| needed(held, calls);
            assert_eq!((of(0.0), of(8.0), of(8.1)), (Some(1), Some(1), Some(2)));
            assert_eq!((of(f64::NAN), of(f64::INFINITY)), (None, None));
        }
        assert_eq!(needed(None, 3.0), None);
    }

    #[test]
    fn a_copy_more_comes_at_eight_tenths_of_what_one_held() {
        assert_eq!(calls_per_copy(10.0), Some(8));
        assert_eq!(calls_per_copy(9.99), Some(7));
        // One call alone runs on one copy, however many there are.
        assert_eq!(calls_per_copy(0.3), Some(1));
        for none in [0.0, -1.0, f64::NAN, f64::INFINITY, 1e12] {
            assert_eq!(calls_per_copy(none), None, "{none}");
        }
    }
}
