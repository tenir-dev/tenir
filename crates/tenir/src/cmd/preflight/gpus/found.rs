// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a charter for models can say of the cluster without asking anyone:
//! the types of GPU that its nodes have, and a StorageClass for the models'
//! files. It is read from the facts that [`super::judged`] judges a charter
//! by, so what is written here passes there.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use tenir_packs::Check;
use tenir_packs::needs::{KSERVE, PROMETHEUS, TENIR};
use tenir_packs::render::model::{ROUTER_CPU_M, ROUTER_MEMORY_MI};
use tenir_packs::render::model_proof::{PROOF_CPU_M, PROOF_MEMORY_MI};
use tenir_record::model::{ENGINE_MI, SHARED_MI};
use tenir_record::values::StorageClassName;

use super::*;

/// The least CPU that is written beside a GPU, in millis.
const LEAST_CPU: u64 = 100;
const GIB: u64 = 1 << 30;
const MI: u64 = 1 << 20;
/// What the two pods of the door in front of models request, in millis and
/// MiB: their pack states no room.
const DOOR: (u64, u64) = (220, 576);

/// The GPU nodes of a cluster, by type.
#[derive(Debug, Default)]
pub(crate) struct OnNodes {
    /// The types that a model can use now.
    pub types: Vec<Type>,
    /// Those whose nodes do not say how much memory a GPU has.
    pub silent: Vec<Silent>,
    /// Why the other GPU nodes take no model now, with what to do.
    pub held: Vec<String>,
    /// Every type, those that take no model now too.
    pub names: Vec<Name>,
    /// The types whose memory a person can give, since no node reports it.
    pub asked: Vec<Name>,
    /// The memory of the others, as their nodes report it.
    pub reported: BTreeMap<Name, Quantity>,
}

/// One type of GPU, as the charter describes it.
#[derive(Debug)]
pub(crate) struct Type {
    pub name: Name,
    pub gpu: GpuType,
    pub there: There,
}

/// What the cluster has for a type of GPU now.
#[derive(Debug, Default)]
pub(crate) struct There {
    /// `None` where no node of it takes a model's pod.
    pub now: Option<Now>,
    /// Why the others take none.
    pub held: Vec<String>,
    /// Tenir's own pods have room on its nodes, beside the models' servers.
    pub hosts: bool,
}

/// What the nodes have of a type now, without those that take no model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Now {
    pub nodes: u64,
    /// How many GPUs they have together.
    pub gpus: u64,
    /// How many of these no pod holds, where the pods were read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free: Option<u64>,
}

/// A type whose memory only a person can say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Silent {
    pub name: Name,
    /// One of its nodes.
    pub node: String,
}

/// How many nodes of the cluster have a GPU.
pub(crate) fn gpu_nodes(seen: &Collection) -> usize {
    let nodes = seen.nodes.value().map(Vec::as_slice).unwrap_or_default();
    nodes
        .iter()
        .filter_map(|node| node.for_models.as_ref())
        .filter(|node| has_gpu(node))
        .count()
}

/// The types of GPU that the nodes have. `told` is the memory of a type that
/// a person gave: it counts only where no node reports it.
pub(crate) fn on_nodes(
    seen: &Collection,
    told: impl Fn(&Name) -> Option<Quantity>,
) -> Result<OnNodes, String> {
    let nodes = nodes_of(seen)?;
    let mut kinds: BTreeMap<BTreeMap<String, String>, Vec<Seen<'_>>> = BTreeMap::new();
    for &(node, read) in nodes.iter().filter(|(_, read)| has_gpu(read)) {
        let labels = would_select(&BTreeMap::new(), read, &nodes);
        kinds.entry(labels).or_default().push((node, read));
    }
    let crowded = !room_elsewhere(&nodes)?;
    let mut found = OnNodes::default();
    let mut names: Vec<Name> = Vec::new();
    for (labels, nodes) in kinds {
        let name = name_of(labels.values().next().map_or("", String::as_str), &names);
        names.push(name.clone());
        let mut gpu = GpuType {
            nodes: labels,
            memory: gib(1),
            per_node: 1,
            cpu_per_gpu: quantity("1"),
            memory_per_gpu: gib(1),
        };
        // Every node of the kind that takes a model's pod counts, however many
        // GPUs it has: a server that asks for fewer lands there.
        let sorted = Sorted::of(&nodes, 1);
        let taking = &sorted.taking;
        let Some(per_node) = taking.iter().map(|(_, read)| read.gpus).max() else {
            found.held.push(sorted.judged(&name, &gpu, Said::InFlags).1);
            continue;
        };
        gpu.per_node = u32::try_from(per_node).unwrap_or(u32::MAX);
        if let (_, Status::NotMet, why) = driver(taking) {
            found.held.push(why);
            continue;
        }
        let Some((beside, hosts)) = beside_a_gpu(taking, crowded)? else {
            found.held.push(format!(
                "{} too little CPU and memory left for a model's server",
                many(&names_of(taking), "has", "have")
            ));
            continue;
        };
        (gpu.cpu_per_gpu, gpu.memory_per_gpu) = beside;
        let reported = least_reported(taking);
        match &reported {
            Some(memory) => drop(found.reported.insert(name.clone(), memory.clone())),
            None => found.asked.push(name.clone()),
        }
        let Some(memory) = reported.or_else(|| told(&name)) else {
            found.silent.push(Silent {
                name,
                node: taking[0].0.name.clone(),
            });
            continue;
        };
        gpu.memory = memory;
        found.types.push(Type {
            name,
            gpu,
            there: There {
                now: Some(now(taking)),
                held: sorted.not_counted(),
                hosts,
            },
        });
    }
    found.names = names;
    Ok(found)
}

fn nodes_of(seen: &Collection) -> Result<Vec<Seen<'_>>, String> {
    match &seen.nodes.reading {
        Reading::Unread(why) => Err(format!("the nodes could not be read: {why}")),
        Reading::Value(nodes) => Ok(nodes
            .iter()
            .filter_map(|node| Some((node, node.for_models.as_ref()?)))
            .collect()),
    }
}

fn now(taking: &[Seen<'_>]) -> Now {
    let taken: Option<u64> = taking.iter().map(|(_, read)| read.gpus_taken).sum();
    let gpus = taking.iter().map(|(_, read)| read.gpus).sum();
    Now {
        nodes: taking.len() as u64,
        gpus,
        free: taken.map(|taken| gpus.saturating_sub(taken)),
    }
}

/// What the cluster has now of a type that a person or the charter describes.
pub(crate) fn there(seen: &Collection, gpu: &GpuType) -> Result<There, String> {
    let nodes = nodes_of(seen)?;
    let selected = nodes.iter().filter(|(_, read)| selects(&gpu.nodes, read));
    let sorted = Sorted::of(&selected.copied().collect::<Vec<_>>(), 1);
    let mut hosts = false;
    for (node, read) in &sorted.taking {
        let own = tenirs_own(read.gpus)?;
        let servers = (
            u64::try_from(gpu.cpu_per_gpu.millis()).unwrap_or(u64::MAX),
            u64::try_from(bytes(&gpu.memory_per_gpu)).unwrap_or(u64::MAX),
        );
        let system = read.system.unwrap_or_default();
        let left = |all: u64, system: u64, each: u64| {
            all.saturating_sub(system)
                .saturating_sub(each.saturating_mul(read.gpus))
        };
        hosts |= takes_tenirs(node)
            && left(node.allocatable_cpu_millis, system.cpu_millis, servers.0) >= own.0
            && left(
                node.allocatable_memory_bytes,
                system.memory_bytes,
                servers.1,
            ) >= own.1 * MI;
    }
    Ok(There {
        now: (!sorted.taking.is_empty()).then(|| now(&sorted.taking)),
        held: sorted.not_counted(),
        hosts,
    })
}

/// Whether Tenir's own pods can land on `node`: the Job that proves a model
/// runs on amd64 alone, the others go where it goes, and none of them
/// tolerates a taint.
fn takes_tenirs(node: &NodeInfo) -> bool {
    node.schedulable && node.architecture == "amd64"
}

/// Whether the nodes without a GPU have room for what Tenir adds itself, since
/// the models' servers may take all that a GPU node has: one of them for the
/// Job that proves a model, and all of them together for the rest too.
pub(crate) fn elsewhere(seen: &Collection) -> Result<bool, String> {
    room_elsewhere(&nodes_of(seen)?)
}

fn room_elsewhere(nodes: &[Seen<'_>]) -> Result<bool, String> {
    let own = tenirs_own(1)?;
    let mut all = (0_u64, 0_u64);
    let mut job = false;
    for (node, read) in nodes {
        if !takes_tenirs(node) || has_gpu(read) {
            continue;
        }
        let taken = read.requested.or(read.system).unwrap_or_default();
        let cpu = node.allocatable_cpu_millis.saturating_sub(taken.cpu_millis);
        let memory = node
            .allocatable_memory_bytes
            .saturating_sub(taken.memory_bytes);
        job |= cpu >= PROOF_CPU_M && memory >= PROOF_MEMORY_MI * MI;
        all = (all.0.saturating_add(cpu), all.1.saturating_add(memory));
    }
    Ok(job && all.0 >= own.0 && all.1 >= own.1 * MI)
}

/// The room that a node without a GPU gives all of them, in words.
pub(crate) fn tenirs_room() -> Result<String, String> {
    let (cpu_m, memory_mi) = tenirs_own(1)?;
    let memory = memory(u128::from(memory_mi) * MIB);
    Ok(format!("{} and {memory} free", cpu(cpu_m.into())))
}

fn names_of<'a>(nodes: &[Seen<'a>]) -> Vec<&'a str> {
    nodes.iter().map(|(node, _)| node.name.as_str()).collect()
}

/// The memory of a GPU as the nodes report it, the least of them, and never
/// what the GPU is sold as.
fn least_reported(nodes: &[Seen<'_>]) -> Option<Quantity> {
    let least = nodes
        .iter()
        .filter_map(|(_, read)| read.labels.get(GPU_MEMORY)?.parse::<u64>().ok())
        .filter(|mi| *mi >= 1024)
        .min()?;
    Some(quantity(&format!("{least}Mi")))
}

/// What Tenir counts on for the server of a model on one GPU: for the engine's
/// processes, and for what they pass each other. It is an estimate.
pub(crate) fn a_server() -> Quantity {
    gib((ENGINE_MI + SHARED_MI) / 1024)
}

/// What Tenir puts on a cluster beside the servers of models, in millis and
/// MiB, where they serve on `gpus` GPUs: the Job that proves one, Tenir itself
/// and what models run on, and a router for each version.
fn tenirs_own(gpus: u64) -> Result<(u64, u64), String> {
    let packs = crate::cmd::packs().map_err(|e| format!("{e:#}"))?;
    let mut own = (
        PROOF_CPU_M + DOOR.0 + gpus * ROUTER_CPU_M,
        PROOF_MEMORY_MI + DOOR.1 + gpus * ROUTER_MEMORY_MI,
    );
    let packs = [TENIR, KSERVE, PROMETHEUS].map(|pack| packs.get(pack));
    for requirement in packs.into_iter().flatten().flat_map(|pack| &pack.requires) {
        if let Check::Room { cpu, memory, .. } = &requirement.check {
            own.0 += u64::try_from(cpu.millis()).unwrap_or(u64::MAX);
            own.1 += u64::try_from(bytes(memory) / MIB).unwrap_or(u64::MAX);
        }
    }
    Ok(own)
}

/// The CPU and the memory that go with a GPU.
type Beside = (Quantity, Quantity);

/// The CPU and memory that go with each GPU on every one of `nodes`: what is
/// left after its system pods and, on a `crowded` cluster, after what Tenir
/// adds itself. The second answer says whether they keep room for that: nodes
/// that are too small for it, or that it cannot land on, keep none.
fn beside_a_gpu(nodes: &[Seen<'_>], crowded: bool) -> Result<Option<(Beside, bool)>, String> {
    let least = |with_tenir: bool| -> Result<_, String> {
        let mut least = (u64::MAX, u64::MAX);
        for (node, read) in nodes {
            let system = read.system.unwrap_or_default();
            let (cpu, memory) = if with_tenir && takes_tenirs(node) {
                tenirs_own(read.gpus)?
            } else {
                (0, 0)
            };
            let left = |all: u64, system: u64, own: u64| {
                all.saturating_sub(system).saturating_sub(own) / read.gpus.max(1)
            };
            least.0 = least
                .0
                .min(left(node.allocatable_cpu_millis, system.cpu_millis, cpu));
            least.1 = least.1.min(left(
                node.allocatable_memory_bytes,
                system.memory_bytes,
                memory * MI,
            ));
        }
        Ok(round_cpu(least.0).zip(round_memory(least.1)))
    };
    if crowded
        && nodes.iter().any(|(node, _)| takes_tenirs(node))
        && let Some(beside) = least(true)?
    {
        return Ok(Some((beside, true)));
    }
    Ok(least(false)?.map(|beside| (beside, false)))
}

/// A number of a hundred or more, down to a multiple of ten.
fn round(whole: u64) -> u64 {
    if whole >= 100 { whole / 10 * 10 } else { whole }
}

fn round_cpu(millis: u64) -> Option<Quantity> {
    match millis {
        0..LEAST_CPU => None,
        LEAST_CPU..1000 => Some(quantity(&format!("{}m", millis / 100 * 100))),
        _ => Some(quantity(&round(millis / 1000).to_string())),
    }
}

fn round_memory(bytes: u64) -> Option<Quantity> {
    let whole = round(bytes / GIB);
    (whole > 0).then(|| gib(whole))
}

fn gib(count: u64) -> Quantity {
    quantity(&format!("{count}Gi"))
}

fn quantity(text: &str) -> Quantity {
    Quantity::parse(text).unwrap_or_else(|e| unreachable!("{text}: {e}"))
}

/// A name for the type whose nodes have a label of this `value`, unlike those
/// `taken`: `NVIDIA-L4` is `nvidia-l4`.
pub(crate) fn name_of(value: &str, taken: &[Name]) -> Name {
    let mut name = String::new();
    for c in value.chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c.to_ascii_lowercase());
        } else if !name.is_empty() && !name.ends_with('-') {
            name.push('-');
        }
    }
    // With room for a number after it.
    name.truncate(Name::MAX - 4);
    let name = match name.trim_matches('-') {
        "" => "gpu",
        name => name,
    };
    (1..)
        .map(|n| match n {
            1 => name.to_owned(),
            n => format!("{name}-{n}"),
        })
        .filter_map(|name| Name::new(name).ok())
        .find(|name| !taken.contains(name))
        .expect("a name that is not taken")
}

/// A StorageClass whose volumes many nodes can mount at once, where Tenir
/// knows one: the cluster's default if it is one, or else one that calls
/// itself standard before a faster one, which costs more.
pub(crate) fn shared_class(seen: &Collection) -> Option<StorageClassName> {
    let classes = seen.storage_classes.value()?;
    classes
        .iter()
        .filter(|class| shared_files(class).is_some())
        .min_by_key(|class| {
            (
                !class.default,
                !class.name.contains("standard"),
                class.name.as_str(),
            )
        })
        .and_then(|class| StorageClassName::parse(&class.name).ok())
}
