// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How many copies of a model run, and by what they follow its callers.
//!
//! Both come from what the record holds already, so that Tenir and the gate
//! work them out alike, and nobody is asked anything new:
//!
//! - **Between which numbers** ([`copies`]). The accepted file and the team's
//!   share say how many GPUs the model may hold ([`may_hold`]). One copy of
//!   those is kept free, so that a new version can be tried while the model
//!   runs as many as it may. Two run at least, so that a node that is lost
//!   does not leave the model without one.
//! - **When one more comes** ([`calls_per_copy`]). The proof that let the
//!   callers in sent each class alone at a load that rose, and measured how many
//!   calls one copy had at a time under the highest load at which the class kept
//!   its promise. The smallest of these numbers counts ([`measured`]), since
//!   nobody says which classes call next, and a copy more comes at 80% of it. A
//!   proof that did not measure it says nothing, and then nothing scales the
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

/// What its evidence says after the number.
const ON_ONE_COPY: &str = " calls at a time on one copy";

/// By what the copies of a model follow its callers. The most that run are the
/// `replicas` of the version that serves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Scaling {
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

/// The GPUs of the type of `version` that all versions of `model` together may
/// hold: what its accepted file allows, as far as the team's share leaves it. The
/// team's other models have what they hold, and one that is accepted and not
/// placed yet has what its file allows. Files that take more than the share make
/// it no larger: the quota of the team's namespace is the share.
pub fn may_hold(
    record: &Snapshot,
    cluster: &Name,
    charter: &Charter,
    model: &PlacedModel,
    version: &ModelVersion,
) -> u32 {
    let (team, kind) = (&model.team, &version.gpu.kind);
    let accepted = |w: &WorkloadRef| {
        let dir = record.workloads.get(w)?;
        let is = dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared;
        let gpus = &dir.workload.model.as_ref().filter(|_| is)?.gpus;
        gpus.get(kind).copied()
    };
    let itself = model.workload();
    let Some(file) = accepted(&itself) else {
        return 0;
    };
    let share = charter.team_allocation(team);
    let share = share.and_then(|share| share.gpus.get(kind)).copied();
    let placed = record.platforms.get(cluster);
    let placed = placed.map_or(&[][..], |platform| platform.models.as_slice());
    let others = placed.iter().filter(|m| m.team == *team);
    let others = others.filter(|m| m.name != model.name);
    let held = others.flat_map(|m| &m.versions);
    let held = held.filter(|v| v.gpu.kind == *kind);
    let held = held.map(|v| u64::from(v.gpu.count) * u64::from(v.replicas));
    let comes = record.workloads.keys().filter(|w| w.team == *team);
    let comes = comes.filter(|w| **w != itself && placed.iter().all(|m| m.workload() != **w));
    let comes = comes.filter_map(accepted).map(u64::from);
    let left = u64::from(share.unwrap_or(0)).saturating_sub(held.chain(comes).sum());
    file.min(u32::try_from(left).unwrap_or(u32::MAX))
}

/// The evidence of [`IN_FLIGHT`]: `calls` at a time on one copy, on average
/// over the stage number `stage` of a class that was sent alone.
pub fn in_flight(calls: f64, stage: usize) -> String {
    format!(
        "{calls:.2}{ON_ONE_COPY}, on average over stage {stage}, the highest load at which the class kept its promise"
    )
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
/// time, whichever of its classes they are of: the smallest number of a class
/// with a promise, by the last proof of the version that passed. None where it
/// lacks one of them.
pub fn measured(
    record: &Snapshot,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> Option<f64> {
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
    let each: Option<Vec<f64>> = promised.map(|class| of_class(last, &class.name)).collect();
    each?.into_iter().reduce(f64::min)
}

/// The number that the entry of a proof has for a class.
fn of_class(entry: &ChangelogEntry, class: &Name) -> Option<f64> {
    let steps = entry.steps.iter();
    let checks = steps
        .filter(|step| step.id.as_str() == class.as_str())
        .flat_map(|step| &step.checks);
    let last = checks.filter(|check| check.name == IN_FLIGHT);
    let last = last.max_by_key(|check| check.at)?;
    let (number, _) = last.evidence.split_once(ON_ONE_COPY)?;
    let number: f64 = number.parse().ok()?;
    (number.is_finite() && number > 0.0).then_some(number)
}

impl PlacedModel {
    /// By what the copies of `version`, one of this model's, follow its
    /// callers. None where their number is fixed.
    pub fn scales(&self, version: &ModelVersion) -> Option<&Scaling> {
        let serves = version.phase == ModelPhase::Serving;
        self.scaling.as_ref().filter(|_| serves)
    }

    /// The copies of `version`, one of this model's, that run at any time.
    pub fn least_copies(&self, version: &ModelVersion) -> u32 {
        let least = self.scales(version).map(|scaling| scaling.least);
        least.unwrap_or(version.replicas).max(1)
    }

    /// The model with `count` copies of the version that serves, or as near to
    /// that as the numbers allow that it ran between: they follow its callers no
    /// more. None where they do not follow them.
    pub fn fixed_at(&self, count: u32) -> Option<Self> {
        let scaling = self.scaling.as_ref()?;
        let mut fixed = self.clone();
        fixed.scaling = None;
        let mut versions = fixed.versions.iter_mut();
        let serves = versions.find(|v| v.phase == ModelPhase::Serving)?;
        serves.replicas = count.max(scaling.least).min(serves.replicas);
        Some(fixed)
    }

    /// Whether `next` is this model with its copies fixed at a number that it
    /// ran between, and nothing else is another.
    pub fn is_fixed_by(&self, next: &Self) -> bool {
        let serves = next.answering().map_or(0, |v| v.replicas);
        self.fixed_at(serves).as_ref() == Some(next)
    }

    /// The version whose copies are all that is another in `next`: how many
    /// there are, or by what they follow the callers.
    pub fn copies_changed(&self, next: &Self) -> Option<&ModelVersion> {
        // While the callers move, both numbers are the steps' to change.
        let mut stand = self.versions.iter().filter(|v| !v.phase.on_trial());
        let serves = self.answering().filter(|v| stand.all(|s| s.id == v.id))?;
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
        let serves = self.answering().filter(|v| v.weight == 100);
        let others = self.versions.iter().filter(|v| !v.phase.on_trial());
        let Some(serves) = serves.filter(|_| others.count() == 1) else {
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
