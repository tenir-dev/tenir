// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Which GPUs a declared model gets, and how many: the type of its team's
//! share that holds it with the fewest, and room for one version to serve
//! and one to be tried beside it, as far as the share goes.

use std::collections::BTreeMap;

use tenir_record::Name;
use tenir_record::charter::{Charter, GpuType};
use tenir_record::workload::ModelWorkload;

use super::{Checkpoint, Fit, Node, Refusal, Traffic, fit};

/// Where the GPUs of a choice come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Room {
    /// The team's share has this many left beside its other models.
    Left(u32),
    /// The share has some, and only this many are left beside the team's
    /// other models: too few for one copy.
    Taken(u32),
    /// The charter gives the team none of this type.
    NoShare,
}

/// GPUs of another type that the team wrote beside those of a choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Beside {
    pub gpu: Name,
    pub hold: u32,
    pub share: u32,
    /// They are enough for one copy.
    pub enough: bool,
}

/// The GPUs of a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub gpu: Name,
    /// How many of them the charter gives the team's models, all together.
    pub share: u32,
    pub room: Room,
    /// What the model may hold at once.
    pub hold: u32,
    pub fit: Fit,
    /// The fit leaves room to work in by all that the files say. When it is
    /// false, only a run on the GPU can tell.
    pub roomy: bool,
    /// The other types that the team wrote, which it may hold as well.
    pub beside: Vec<Beside>,
}

impl Choice {
    /// How many copies fit in what the model may hold.
    pub fn copies(&self) -> u32 {
        self.hold / self.fit.gpus.max(1)
    }
}

/// Why no GPU was chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoChoice {
    /// The charter describes no GPU at all.
    NoGpuInCharter,
    /// The team wrote GPUs that the charter does not describe.
    Unknown(Name),
    /// The team wrote fewer than one copy needs, of every type it wrote.
    TooFew { gpu: Name, wrote: u32, needs: u32 },
    /// It fits no GPU of the charter, or none of those the team wrote. The
    /// refusal is for the type that holds the most on one node.
    Refused { refusal: Refusal, gpu: Name },
}

/// The GPUs of one node of this type.
fn node(gpu: &GpuType) -> Node {
    Node {
        gpu_bytes: u64::try_from(gpu.memory.millis() / 1000).unwrap_or(u64::MAX),
        gpus: gpu.per_node,
    }
}

/// Whether the cache of the longest request fits with room to work in, by
/// the most that the files say it takes.
fn roomy(checkpoint: &Checkpoint, fit: &Fit) -> bool {
    let most = checkpoint.kv.most_bytes(fit.max_model_len, fit.gpus);
    fit.cache_bytes > 0 && fit.cache_bytes / u64::from(fit.gpus.max(1)) >= most
}

/// Chooses the GPUs of `team`'s model for its longest request. `others` are
/// the team's other accepted models, which hold some of its share. What the
/// team wrote in `wrote` is kept.
pub fn choose(
    checkpoint: &Checkpoint,
    charter: &Charter,
    team: &Name,
    others: &[&ModelWorkload],
    wrote: &BTreeMap<Name, u32>,
    longest: Traffic,
) -> Result<Choice, NoChoice> {
    if charter.gpus.is_empty() {
        return Err(NoChoice::NoGpuInCharter);
    }
    if let Some(unknown) = wrote.keys().find(|g| !charter.gpus.contains_key(*g)) {
        return Err(NoChoice::Unknown(unknown.clone()));
    }
    let shares = charter.team_allocation(team).map(|a| &a.gpus);
    let mut fits = Vec::new();
    let mut refused: Vec<(u128, Refusal, Name)> = Vec::new();
    for (name, gpu) in &charter.gpus {
        if !wrote.is_empty() && !wrote.contains_key(name) {
            continue;
        }
        let fit = match fit(checkpoint, node(gpu), longest) {
            Ok(fit) => fit,
            Err(refusal) => {
                let holds = gpu.memory.millis() * u128::from(gpu.per_node);
                refused.push((holds, refusal, name.clone()));
                continue;
            }
        };
        let share = shares.and_then(|s| s.get(name)).copied().unwrap_or(0);
        let held = others
            .iter()
            .filter_map(|model| model.gpus.get(name))
            .fold(0u32, |sum, n| sum.saturating_add(*n));
        let left = share.saturating_sub(held);
        let room = match share {
            0 => Room::NoShare,
            _ if left < fit.gpus => Room::Taken(left),
            _ => Room::Left(left),
        };
        let hold = match (wrote.get(name), room) {
            (Some(wrote), _) => *wrote,
            (None, Room::Left(left)) => (left / fit.gpus).min(2) * fit.gpus,
            (None, Room::Taken(_) | Room::NoShare) => fit.gpus,
        };
        let choice = Choice {
            gpu: name.clone(),
            share,
            room,
            hold,
            roomy: roomy(checkpoint, &fit),
            fit,
            beside: Vec::new(),
        };
        fits.push((choice, gpu.memory.millis()));
    }
    let first = |room: Room| match room {
        Room::Left(_) => 0,
        Room::Taken(_) => 1,
        Room::NoShare => 2,
    };
    let others = |chosen: &Name| -> Vec<Beside> {
        wrote
            .iter()
            .filter(|(name, _)| *name != chosen)
            .map(|(name, hold)| Beside {
                gpu: name.clone(),
                hold: *hold,
                share: shares.and_then(|s| s.get(name)).copied().unwrap_or(0),
                enough: fits
                    .iter()
                    .any(|(c, _)| c.gpu == *name && c.hold >= c.fit.gpus),
            })
            .collect()
    };
    // One that surely fits goes before one that may, whatever each takes.
    // The types come by name, and the first of equals stays.
    let best = fits
        .iter()
        .min_by_key(|(choice, memory)| {
            (
                choice.hold < choice.fit.gpus,
                first(choice.room),
                !choice.roomy,
                choice.fit.gpus,
                *memory,
            )
        })
        .map(|(choice, memory)| {
            let beside = others(&choice.gpu);
            let choice = Choice {
                beside,
                ..choice.clone()
            };
            (choice, *memory)
        });
    match best {
        Some((choice, _)) if choice.hold < choice.fit.gpus => Err(NoChoice::TooFew {
            wrote: choice.hold,
            needs: choice.fit.gpus,
            gpu: choice.gpu,
        }),
        Some((choice, _)) => Ok(choice),
        None => {
            // A prompt that is too long is so on every GPU.
            let most = refused.into_iter().max_by_key(|(holds, ..)| *holds);
            Err(most.map_or(NoChoice::NoGpuInCharter, |(_, refusal, gpu)| {
                NoChoice::Refused { refusal, gpu }
            }))
        }
    }
}
