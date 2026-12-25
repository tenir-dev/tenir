// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a charter that allows models says of the cluster, against the
//! cluster: each type of its `gpus` against the nodes that its labels
//! select, a node for the load generator, the network plugin, and the
//! StorageClass of the models' files. A wrong label or a driver that is too
//! old is said here, and not by a pod that stays pending.

use std::collections::{BTreeMap, BTreeSet};

use tenir_cluster::collect::for_models::{NodeForModels, RunningDaemonSet};
use tenir_cluster::collect::{Collection, NodeInfo, Reading};
use tenir_packs::requirements::{HeldBack, cpu, memory};
use tenir_packs::{Finding, Status};
use tenir_record::Name;
use tenir_record::charter::{Charter, GpuType};
use tenir_record::values::Quantity;

use super::and;

const MIB: u128 = 1 << 20;

/// The oldest driver that the model server's CUDA 13.0 runs on.
const DRIVER: &str = "580.65.06";
/// The one taint that a model server's pod tolerates.
const TOLERATED: &str = "nvidia.com/gpu";
const GPU_MEMORY: &str = "nvidia.com/gpu.memory";
/// The labels that tell one kind of GPU node from another, the best first.
const TELLING: [&str; 4] = [
    "cloud.google.com/gke-accelerator",
    "nvidia.com/gpu.product",
    "node.kubernetes.io/instance-type",
    "kubernetes.io/hostname",
];

const NODES_SOURCE: &str = "the charter's gpus, and Kubernetes, Schedule GPUs: \"Once you have \
                            installed the plugin, your cluster exposes a custom schedulable \
                            resource such as amd.com/gpu or nvidia.com/gpu\"";
const ROOM_SOURCE: &str = "the charter's cpuPerGpu and memoryPerGpu, which a model's pod requests \
                           for each of its GPUs";
const SHARE_SOURCE: &str = "the gpus of the charter's allocations";
const MEMORY_SOURCE: &str = "NVIDIA, GPU feature discovery: nvidia.com/gpu.memory is the \"Memory \
                             of the GPU in mebibytes (MiB)\"";
const DRIVER_SOURCE: &str = "NVIDIA, CUDA 13.0 release notes, minimum driver on Linux: \"CUDA 13.0 \
                             GA >=580.65.06\"; GPU feature discovery: \
                             nvidia.com/cuda.driver-version.full is the \"Full version number of \
                             NVIDIA driver\"";
const NETWORK_SOURCE: &str = "Kubernetes, Network Policies: \"Creating a NetworkPolicy resource \
                              without a controller that implements it will have no effect\"";

/// The network plugins that upstream documents as enforcing NetworkPolicy,
/// by the DaemonSet that each installs, with where upstream says so.
const ENFORCING: [(&str, &str, &str); 6] = [
    (
        "cilium",
        "Cilium",
        "Cilium, Network Policy: the \"standard NetworkPolicy resource\" is supported",
    ),
    (
        "anetd",
        "GKE Dataplane V2",
        "Google, GKE Dataplane V2: \"Kubernetes NetworkPolicy is always on in clusters with GKE \
         Dataplane V2\"",
    ),
    (
        "calico-node",
        "Calico",
        "Calico, Get started with Kubernetes network policy",
    ),
    (
        "canal",
        "Canal",
        "Calico, manifests/canal.yaml: Calico's policies on Flannel's network",
    ),
    (
        "antrea-agent",
        "Antrea",
        "Antrea, Network Policy: it \"supports standard K8s NetworkPolicies\"",
    ),
    (
        "azure-npm",
        "Azure Network Policy Manager",
        "Microsoft, Azure Kubernetes Service, network policies: one of its \"network policy \
         engines for enforcing network policies\"",
    ),
];
/// kind's own plugin, and the day of the first of its images that enforces
/// NetworkPolicy: kind v0.24.0 brings `kindnetd:v20240813-c6f155d6`.
const KINDNET: (&str, &str) = ("kindnet", "20240813");
const KINDNET_SOURCE: &str =
    "kind, v0.24.0 release notes: \"Out-of-the-box support for network policy\"";

/// The findings for `charter`, which allows models, on what was collected.
pub(super) fn judged(charter: &Charter, seen: &Collection) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (name, gpu) in &charter.gpus {
        let allocated = charter
            .allocations
            .values()
            .filter_map(|a| a.gpus.get(name))
            .map(|count| u64::from(*count))
            .sum();
        let mut found = Found {
            pack: name.as_str(),
            findings: &mut findings,
        };
        of_a_type(
            &mut found,
            charter,
            name,
            gpu,
            allocated,
            &seen.nodes.reading,
        );
    }
    let mut found = Found {
        pack: "models",
        findings: &mut findings,
    };
    load_generator(&mut found, &seen.nodes.reading);
    network(&mut found, seen.daemon_sets.as_deref());
    if let Some(class) = charter
        .checkpoints
        .as_ref()
        .and_then(|c| c.storage_class.as_ref())
    {
        let (status, reason) = match &seen.storage_classes.reading {
            Reading::Unread(why) => (
                Status::Unknown,
                format!("the storage classes could not be read: {why}"),
            ),
            Reading::Value(all) => match all.iter().find(|c| c.name == class.as_str()) {
                Some(there) => (
                    Status::Met,
                    format!(
                        "the cluster has the StorageClass {class} (provisioner {}). It must make \
                         ReadWriteMany volumes, which the API does not show",
                        there.provisioner
                    ),
                ),
                None => (
                    Status::NotMet,
                    format!(
                        "the cluster has no StorageClass {class}: name one that it has in \
                         checkpoints.storageClass, or leave that out"
                    ),
                ),
            },
        };
        found.push(
            "storage-class",
            "the charter's checkpoints.storageClass",
            status,
            reason,
        );
    }
    findings
}

/// The findings on one thing, a type of GPU or the models as a whole.
struct Found<'a> {
    pack: &'a str,
    findings: &'a mut Vec<Finding>,
}

impl Found<'_> {
    fn push(&mut self, id: &str, source: &str, status: Status, reason: String) {
        self.findings.push(Finding {
            pack: Name::new(self.pack).expect("a valid name"),
            id: Name::new(id).expect("a valid name"),
            source: source.to_owned(),
            status,
            reason,
        });
    }
}

type Seen<'a> = (&'a NodeInfo, &'a NodeForModels);

fn of_a_type(
    found: &mut Found<'_>,
    charter: &Charter,
    name: &Name,
    gpu: &GpuType,
    allocated: u64,
    nodes: &Reading<Vec<NodeInfo>>,
) {
    let mut unknown = |reason: String| {
        found.push("gpu-nodes", NODES_SOURCE, Status::Unknown, reason);
    };
    let nodes = match nodes {
        Reading::Unread(why) => return unknown(format!("the nodes could not be read: {why}")),
        Reading::Value(nodes) => nodes,
    };
    let read: Option<Vec<Seen<'_>>> = nodes
        .iter()
        .map(|node| Some((node, node.for_models.as_ref()?)))
        .collect();
    let Some(nodes) = read else {
        return unknown(
            "the nodes' labels and GPUs were not read: run preflight on the cluster again"
                .to_owned(),
        );
    };
    let selected: Vec<Seen<'_>> = nodes
        .iter()
        .copied()
        .filter(|(_, node)| selects(&gpu.nodes, node))
        .collect();
    let (status, reason) = if selected.is_empty() {
        no_node(charter, name, gpu, &nodes)
    } else {
        gpus_there(name, gpu, &selected)
    };
    found.push("gpu-nodes", NODES_SOURCE, status, reason);
    let with_gpus: Vec<Seen<'_>> = selected.into_iter().filter(|(_, n)| n.gpus > 0).collect();
    let Some(most) = with_gpus.iter().map(|(_, n)| n.gpus).max() else {
        return;
    };
    let count = most.min(u64::from(gpu.per_node));
    let (status, reason) = room(name, gpu, u128::from(count), &with_gpus);
    found.push("gpu-room", ROOM_SOURCE, status, reason);
    let (status, reason) = gpu_memory(name, gpu, &with_gpus);
    found.push("gpu-memory", MEMORY_SOURCE, status, reason);
    let (status, reason) = driver(&with_gpus);
    found.push("gpu-driver", DRIVER_SOURCE, status, reason);
    if allocated > 0 {
        let there = with_gpus.iter().map(|(_, n)| n.gpus).sum();
        found.push(
            "gpu-share",
            SHARE_SOURCE,
            Status::Met,
            share(allocated, there),
        );
    }
}

fn selects(labels: &BTreeMap<String, String>, node: &NodeForModels) -> bool {
    labels.iter().all(|(k, v)| node.labels.get(k) == Some(v))
}

/// Whether a node has a GPU, as it reports it or as its labels say while its
/// driver or its device plugin is missing.
fn has_gpu(node: &NodeForModels) -> bool {
    node.gpus > 0
        || node.labels.contains_key(TELLING[0])
        || node
            .labels
            .get("nvidia.com/gpu.present")
            .is_some_and(|present| present == "true")
}

/// No node has the labels of this type. Nodes with a GPU that no type of the
/// charter selects say that the labels are wrong; without them, the nodes
/// may come on demand.
fn no_node(charter: &Charter, name: &Name, gpu: &GpuType, nodes: &[Seen<'_>]) -> (Status, String) {
    let wanted = labels(&gpu.nodes);
    let mut others: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for (node, read) in nodes {
        if has_gpu(read) && !charter.gpus.values().any(|t| selects(&t.nodes, read)) {
            others
                .entry(labels(&would_select(gpu, read, nodes)))
                .or_default()
                .push(&node.name);
        }
    }
    if !others.is_empty() {
        let others: Vec<String> = others
            .iter()
            .map(|(labels, nodes)| format!("{{ {labels} }} selects {}", names(nodes)))
            .collect();
        return (
            Status::NotMet,
            format!(
                "no node has {wanted}. Change gpus.{name}.nodes: {}",
                others.join("; ")
            ),
        );
    }
    let none = if nodes.iter().any(|(_, read)| has_gpu(read)) {
        format!("no node has {wanted} now")
    } else {
        format!("no node reports a GPU now, and none has {wanted}")
    };
    (
        Status::Unknown,
        format!("{none}. Where GPU nodes come on demand, run preflight again while one is there"),
    )
}

/// The labels that would select `node` and no node without a GPU: the
/// charter's own keys with the node's values, or else the best that tells
/// its kind.
fn would_select(
    gpu: &GpuType,
    node: &NodeForModels,
    nodes: &[Seen<'_>],
) -> BTreeMap<String, String> {
    let of = |keys: &mut dyn Iterator<Item = &str>| -> BTreeMap<String, String> {
        keys.filter_map(|key| Some((key.to_owned(), node.labels.get(key)?.clone())))
            .collect()
    };
    let mut choices = vec![of(&mut gpu.nodes.keys().map(String::as_str))];
    choices.extend(TELLING.iter().map(|key| of(&mut [*key].into_iter())));
    choices.retain(|labels| !labels.is_empty());
    let only_gpus = choices.iter().position(|labels| {
        nodes
            .iter()
            .all(|(_, other)| has_gpu(other) || !selects(labels, other))
    });
    match only_gpus {
        Some(at) => choices.swap_remove(at),
        None => node.labels.clone(),
    }
}

/// Whether the nodes that the labels select report GPUs, as many on a node
/// as the charter says, and take a model's pod.
fn gpus_there(name: &Name, gpu: &GpuType, selected: &[Seen<'_>]) -> (Status, String) {
    let without: Vec<&str> = selected
        .iter()
        .filter(|(_, n)| n.gpus == 0)
        .map(|(n, _)| n.name.as_str())
        .collect();
    let no_plugin = |nodes: &[&str]| {
        format!(
            "{} {} no {TOLERATED}",
            names(nodes),
            if nodes.len() == 1 {
                "reports"
            } else {
                "report"
            }
        )
    };
    let most = selected.iter().map(|(_, n)| n.gpus).max().unwrap_or(0);
    if most == 0 {
        return (
            Status::NotMet,
            format!(
                "{}: install NVIDIA's driver and its device plugin on the cluster, which Tenir \
                 does not do",
                no_plugin(&without)
            ),
        );
    }
    let per_node = u64::from(gpu.per_node);
    if most < per_node {
        return (
            Status::NotMet,
            format!(
                "a node has {} at most, and the charter says {per_node}: set gpus.{name}.perNode \
                 to {most}",
                gpus(most)
            ),
        );
    }
    let mut not_counted: Vec<String> = Vec::new();
    if !without.is_empty() {
        not_counted.push(no_plugin(&without));
    }
    let mut taking = Vec::new();
    let mut held = Vec::new();
    for (node, read) in selected.iter().filter(|(_, n)| n.gpus > 0) {
        if read.gpus < per_node {
            not_counted.push(format!("{} has {}", node.name, gpus(read.gpus)));
        } else if let Some(back) = held_back(node) {
            held.push(back.to_string());
        } else {
            taking.push(node.name.as_str());
        }
    }
    if taking.is_empty() {
        return (
            Status::NotMet,
            format!(
                "no node can take a model's pod: {}. Uncordon one, or take off the taint: a \
                 model's pod tolerates {TOLERATED} alone",
                held.join("; ")
            ),
        );
    }
    not_counted.append(&mut held);
    let also = if not_counted.is_empty() {
        String::new()
    } else {
        format!("; not counted: {}", not_counted.join("; "))
    };
    (
        Status::Met,
        format!(
            "{} {} {}, with {per_node} {TOLERATED} or more on a node{also}",
            names(&taking),
            if taking.len() == 1 { "has" } else { "have" },
            labels(&gpu.nodes),
        ),
    )
}

/// Why a model's pod cannot land on `node`: it is cordoned, or has a taint
/// that the pod does not tolerate.
fn held_back(node: &NodeInfo) -> Option<HeldBack> {
    let taints: Vec<String> = node
        .taints
        .iter()
        .filter(|taint| {
            let (key, effect) = taint.rsplit_once(':').unwrap_or((taint.as_str(), ""));
            let key = key.split_once('=').map_or(key, |(key, _)| key);
            key != TOLERATED || effect != "NoSchedule"
        })
        .cloned()
        .collect();
    (node.cordoned || !taints.is_empty()).then(|| HeldBack {
        node: node.name.clone(),
        cordoned: node.cordoned,
        taints,
    })
}

/// Whether some node gives the CPU and memory that go with `count` GPUs,
/// after what its system pods request.
fn room(name: &Name, gpu: &GpuType, count: u128, nodes: &[Seen<'_>]) -> (Status, String) {
    let needs = (
        gpu.cpu_per_gpu.millis() * count,
        gpu.memory_per_gpu.millis() / 1000 * count,
    );
    let free = |(node, read): &Seen<'_>| {
        let system = read.system.unwrap_or_default();
        (
            u128::from(
                node.allocatable_cpu_millis
                    .saturating_sub(system.cpu_millis),
            ),
            u128::from(
                node.allocatable_memory_bytes
                    .saturating_sub(system.memory_bytes),
            ),
        )
    };
    let fits = |(c, m): (u128, u128)| (c >= needs.0, m >= needs.1);
    let best = nodes
        .iter()
        .map(|node| (node, free(node)))
        .max_by_key(|(_, room)| {
            let (c, m) = fits(*room);
            (u8::from(c) + u8::from(m), room.1, room.0)
        });
    let Some((node, (cpu_free, memory_free))) = best else {
        return (Status::Unknown, "no node was read".to_owned());
    };
    let amount = |(c, m): (u128, u128)| format!("{} and {}", cpu(c), memory(m));
    let with = if count == 1 {
        "a GPU".to_owned()
    } else {
        format!("a node's {count} GPUs")
    };
    let asked = format!("{} go with {with}", amount(needs));
    let given = format!("{} gives {}", node.0.name, amount((cpu_free, memory_free)));
    let (cpu_fits, memory_fits) = fits((cpu_free, memory_free));
    if cpu_fits && memory_fits {
        return if node.1.system.is_some() {
            (
                Status::Met,
                format!("{asked}, and {given} after its system pods"),
            )
        } else {
            (
                Status::Unknown,
                format!(
                    "{asked}, and {given} before its system pods, whose requests could not be read"
                ),
            )
        };
    }
    let mut most = Vec::new();
    if !cpu_fits {
        most.push(format!(
            "gpus.{name}.cpuPerGpu to {}m at most",
            cpu_free / count
        ));
    }
    if !memory_fits {
        let mi = u64::try_from(memory_free / count / MIB).unwrap_or(u64::MAX);
        most.push(format!("gpus.{name}.memoryPerGpu to {mi}Mi at most"));
    }
    (
        Status::NotMet,
        format!(
            "{asked}, and no node has that: {given} after its system pods. Set {}",
            and(&most)
        ),
    )
}

/// The GPU memory that the charter names, against what each node reports.
fn gpu_memory(name: &Name, gpu: &GpuType, nodes: &[Seen<'_>]) -> (Status, String) {
    let says = memory(bytes(&gpu.memory));
    let reported: Vec<(&str, Option<u64>)> = nodes
        .iter()
        .map(|(node, read)| {
            let mi = read.labels.get(GPU_MEMORY).and_then(|v| v.parse().ok());
            (node.name.as_str(), mi)
        })
        .collect();
    let least = reported
        .iter()
        .filter_map(|(node, mi)| Some((mi.as_ref().copied()?, *node)))
        .min();
    if let Some((mi, node)) = least
        && bytes(&gpu.memory) > u128::from(mi) * MIB
    {
        return (
            Status::NotMet,
            format!(
                "a GPU of {node} has {}, and the charter says {says}: set gpus.{name}.memory to \
                 {mi}Mi",
                memory(u128::from(mi) * MIB)
            ),
        );
    }
    let silent: Vec<&str> = reported
        .iter()
        .filter(|(_, mi)| mi.is_none())
        .map(|(node, _)| *node)
        .collect();
    match (least, silent.is_empty()) {
        (Some((mi, _)), true) => (
            Status::Met,
            format!(
                "a GPU has {}, and the charter says {says}",
                memory(u128::from(mi) * MIB)
            ),
        ),
        _ => (
            Status::Unknown,
            format!(
                "{} no label {GPU_MEMORY}: check that gpus.{name}.memory, {says}, is not more \
                 than nvidia-smi shows. A GPU sold as 24 GB has about 22.5 GiB",
                have(&silent)
            ),
        ),
    }
}

/// The driver of each node, as GPU feature discovery's labels say it.
fn driver(nodes: &[Seen<'_>]) -> (Status, String) {
    let mut old = Vec::new();
    let mut silent = Vec::new();
    let mut run = BTreeSet::new();
    for (node, read) in nodes {
        match driver_version(&read.labels) {
            Some(version) if at_least(&version, DRIVER) == Some(true) => {
                run.insert(version);
            }
            Some(version) if at_least(&version, DRIVER) == Some(false) => {
                old.push(format!("{} has {version}", node.name));
            }
            _ => silent.push(node.name.as_str()),
        }
    }
    if !old.is_empty() {
        return (
            Status::NotMet,
            format!(
                "a model's server needs NVIDIA's driver {DRIVER} or newer, and {}: update it there",
                and(&old)
            ),
        );
    }
    if let Some(first) = silent.first() {
        return (
            Status::Unknown,
            format!(
                "{} no label with the driver's version, which must be {DRIVER} or newer. This \
                 shows it: kubectl debug node/{first} -it --image=busybox -- cat \
                 /proc/driver/nvidia/version",
                have(&silent)
            ),
        );
    }
    let run: Vec<String> = run.into_iter().collect();
    (
        Status::Met,
        format!("the driver is {}, and {DRIVER} is enough", and(&run)),
    )
}

/// The driver's version, from the label that holds all of it, or from its
/// parts, by today's names or the older ones.
fn driver_version(labels: &BTreeMap<String, String>) -> Option<String> {
    let label = |name: &str| {
        labels
            .get(&format!("nvidia.com/cuda.{name}"))
            .filter(|value| !value.is_empty())
    };
    if let Some(full) = label("driver-version.full") {
        return Some(full.clone());
    }
    [
        [
            "driver-version.major",
            "driver-version.minor",
            "driver-version.revision",
        ],
        ["driver.major", "driver.minor", "driver.rev"],
    ]
    .iter()
    .find_map(|[major, minor, rev]| {
        let mut version = format!("{}.{}", label(major)?, label(minor)?);
        if let Some(rev) = label(rev) {
            version = format!("{version}.{rev}");
        }
        Some(version)
    })
}

/// Whether the version `found` is `least` or newer, number by number: `06`
/// is 6, and a part that is not there is 0. `None` when `found` is no
/// version.
fn at_least(found: &str, least: &str) -> Option<bool> {
    let numbers = |text: &str| -> Option<Vec<u32>> {
        let mut parts: Vec<u32> = text
            .split('.')
            .map(|part| part.parse().ok())
            .collect::<Option<_>>()?;
        while parts.last() == Some(&0) {
            parts.pop();
        }
        Some(parts)
    };
    Some(numbers(found)? >= numbers(least)?)
}

/// What the teams may hold of a type, against what the nodes have now.
fn share(allocated: u64, there: u64) -> String {
    let both = format!(
        "the teams may hold {}, and the nodes have {there} now",
        gpus(allocated)
    );
    if allocated > there {
        format!("{both}: a model that needs more waits for another node")
    } else {
        both
    }
}

/// A node for the load generator, whose image is built for amd64 alone.
fn load_generator(found: &mut Found<'_>, nodes: &Reading<Vec<NodeInfo>>) {
    let (status, reason) = match nodes {
        Reading::Unread(why) => (
            Status::Unknown,
            format!("the nodes could not be read: {why}"),
        ),
        Reading::Value(nodes) => {
            let amd64: Vec<&NodeInfo> =
                nodes.iter().filter(|n| n.architecture == "amd64").collect();
            let taking: Vec<&str> = amd64
                .iter()
                .filter(|n| n.schedulable)
                .map(|n| n.name.as_str())
                .collect();
            if !taking.is_empty() {
                (
                    Status::Met,
                    format!("{} can run the load generator", names(&taking)),
                )
            } else if amd64.is_empty() {
                (
                    Status::NotMet,
                    "no node is amd64: add one, since the load generator that measures a model \
                     runs on amd64 alone"
                        .to_owned(),
                )
            } else {
                let held: Vec<String> = amd64
                    .iter()
                    .map(|node| {
                        HeldBack {
                            node: node.name.clone(),
                            cordoned: node.cordoned,
                            taints: node.taints.clone(),
                        }
                        .to_string()
                    })
                    .collect();
                (
                    Status::NotMet,
                    format!(
                        "no amd64 node can take pods: {}. Add one, since the load generator that \
                         measures a model runs on amd64 alone and tolerates no taint",
                        held.join("; ")
                    ),
                )
            }
        }
    };
    found.push(
        "amd64-node",
        "the load generator's image in the kserve pack, which is built for amd64 alone",
        status,
        reason,
    );
}

/// Whether the network plugin enforces NetworkPolicy, as far as the
/// DaemonSets that run say it. Nothing is tried on the cluster.
fn network(found: &mut Found<'_>, sets: Option<&[RunningDaemonSet]>) {
    let enforcing = sets.unwrap_or_default().iter().find_map(|set| {
        let known = ENFORCING.iter().find(|(name, ..)| *name == set.name);
        known
            .map(|(_, plugin, source)| (*plugin, *source, set))
            .or_else(|| kindnet_enforces(set).then_some(("kindnet", KINDNET_SOURCE, set)))
    });
    let (source, status, reason) = match (enforcing, sets) {
        (Some((plugin, source, set)), _) => (
            source,
            Status::Met,
            format!(
                "the network plugin is {plugin}, the DaemonSet {} in {}, which enforces \
                 NetworkPolicies",
                set.name, set.namespace
            ),
        ),
        (None, sets) => (
            NETWORK_SOURCE,
            Status::Unknown,
            format!(
                "{}: check yours. Where none does, nothing keeps other pods from a model's server",
                if sets.is_some() {
                    "no network plugin that Tenir knows to enforce NetworkPolicies runs here"
                } else {
                    "whether a network plugin enforces NetworkPolicies was not read"
                }
            ),
        ),
    };
    found.push("network-policy", source, status, reason);
}

fn kindnet_enforces(set: &RunningDaemonSet) -> bool {
    let (name, since) = KINDNET;
    set.name == name
        && set.images.iter().any(|image| {
            image
                .rsplit_once("/kindnetd:v")
                .and_then(|(_, tag)| tag.get(..since.len()))
                .is_some_and(|day| day.bytes().all(|b| b.is_ascii_digit()) && day >= since)
        })
}

fn bytes(quantity: &Quantity) -> u128 {
    quantity.millis() / 1000
}

/// `1 GPU` or `6 GPUs`.
fn gpus(count: u64) -> String {
    format!("{count} GPU{}", if count == 1 { "" } else { "s" })
}

/// Labels as the charter writes them, `key: value`.
fn labels(labels: &BTreeMap<String, String>) -> String {
    let each: Vec<String> = labels.iter().map(|(k, v)| format!("{k}: {v}")).collect();
    each.join(", ")
}

/// `gpu-1 has` or `gpu-1 and gpu-2 have`.
fn have(nodes: &[&str]) -> String {
    format!(
        "{} {}",
        names(nodes),
        if nodes.len() == 1 { "has" } else { "have" }
    )
}

/// The nodes by name, the first three of a long list.
fn names(nodes: &[&str]) -> String {
    let mut shown: Vec<String> = nodes.iter().map(|&n| n.to_owned()).collect();
    if shown.len() > 4 {
        let more = shown.len() - 3;
        shown.truncate(3);
        shown.push(format!("{more} more"));
    }
    and(&shown)
}

#[cfg(test)]
mod tests;
