// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a charter that allows models says of the cluster, against the
//! cluster: each type of its `gpus` against the nodes that its labels
//! select, a node for the load generator, the network plugin, and the
//! StorageClass of the models' files. A wrong label or a driver that is too
//! old is said here, and not by a pod that stays pending.

use std::collections::{BTreeMap, BTreeSet};

use tenir_cluster::collect::for_models::{NodeForModels, RunningDaemonSet};
use tenir_cluster::collect::{Collection, NodeInfo, Reading, StorageClassInfo};
use tenir_packs::requirements::{HeldBack, cpu, memory};
use tenir_packs::{Finding, Status};
use tenir_record::Name;
use tenir_record::charter::{Charter, GpuType};
use tenir_record::values::Quantity;

use super::and;

pub(crate) mod found;

const MIB: u128 = 1 << 20;

/// The oldest driver that the model server's CUDA 13.0 runs on.
const DRIVER: &str = "580.65.06";
/// The oldest compute capability that CUDA 13.0 runs on, Turing's: it
/// removed Maxwell, Pascal and Volta.
const COMPUTE: &str = "7.5";
/// The resource of a GPU, and the one taint that a model's pod tolerates.
const GPU: &str = "nvidia.com/gpu";
const GPU_MEMORY: &str = "nvidia.com/gpu.memory";
/// The labels that tell one kind of GPU node from another, the best first.
const TELLING: [&str; 4] = [
    "cloud.google.com/gke-accelerator",
    "nvidia.com/gpu.product",
    "node.kubernetes.io/instance-type",
    "kubernetes.io/hostname",
];
/// The taints of a node that is not ready yet.
const NOT_READY: [&str; 5] = [
    "node.kubernetes.io/not-ready",
    "node.kubernetes.io/unreachable",
    "node.kubernetes.io/network-unavailable",
    "node.cloudprovider.kubernetes.io/uninitialized",
    "node.cilium.io/agent-not-ready",
];

const NODES_SOURCE: &str = "Kubernetes, Schedule GPUs";
const ROOM_SOURCE: &str = "the charter's cpuPerGpu and memoryPerGpu";
const SHARE_SOURCE: &str = "the charter's allocations";
const MEMORY_SOURCE: &str = "NVIDIA, GPU feature discovery, nvidia.com/gpu.memory";
const DRIVER_SOURCE: &str = "NVIDIA, CUDA 13.0 release notes: \"CUDA 13.0 GA >=580.65.06\"";
const COMPUTE_SOURCE: &str =
    "NVIDIA, CUDA 13.0 release notes: \"Removed support for Maxwell, Pascal, and Volta GPUs\"";
const GENERATOR_SOURCE: &str = "the load generator's image in the kserve pack";
const NETWORK_SOURCE: &str = "Kubernetes, Network Policies, Prerequisites";
const CLASS_SOURCE: &str = "the charter's checkpoints.storageClass";

/// The network plugins that upstream documents as enforcing NetworkPolicy,
/// by the DaemonSet that each installs, with where upstream says so.
const ENFORCING: [(&str, &str, &str); 6] = [
    ("cilium", "Cilium", "Cilium, Network Policy"),
    ("anetd", "GKE Dataplane V2", "Google, GKE Dataplane V2"),
    ("calico-node", "Calico", "Calico, Kubernetes network policy"),
    ("canal", "Canal", "Calico, manifests/canal.yaml"),
    ("antrea-agent", "Antrea", "Antrea, Network Policy"),
    (
        "azure-npm",
        "Azure Network Policy Manager",
        "Microsoft, network policies in Azure Kubernetes Service",
    ),
];
/// kind's own plugin, and the day of the first of its images that enforces
/// NetworkPolicy: kind v0.24.0 brings `kindnetd:v20240813-c6f155d6`.
const KINDNET: (&str, &str) = ("kindnet", "20240813");
const KINDNET_SOURCE: &str = "kind, v0.24.0 release notes";

/// The provisioners whose volumes many nodes mount at once, with where
/// upstream says so. Rook's CephFS has its operator's namespace before it.
const SHARED_FILES: [(&str, &str); 5] = [
    ("filestore.csi.storage.gke.io", "Google, Filestore for GKE"),
    ("efs.csi.aws.com", "AWS, the EFS CSI driver"),
    ("file.csi.azure.com", "the Azure File CSI driver's example"),
    ("nfs.csi.k8s.io", "the NFS CSI driver's example"),
    ("cephfs.csi.ceph.com", "Rook, Filesystem Storage"),
];
/// The provisioners that give a volume of files to one node at a time, what
/// to name instead, and where upstream says so. They share a volume between
/// nodes as a raw block device at most.
const ONE_NODE: [(&str, &str, &str); 3] = [
    (
        "pd.csi.storage.gke.io",
        "Filestore",
        "Google, GKE persistent volumes, access modes",
    ),
    (
        "ebs.csi.aws.com",
        "Amazon EFS",
        "the AWS EBS CSI driver, Multi-Attach",
    ),
    (
        "disk.csi.azure.com",
        "Azure Files",
        "Microsoft, storage in Azure Kubernetes Service",
    ),
];
/// Volumes on one node, unless its settings name a file system that every
/// node mounts, which the API does not show.
const LOCAL_PATH: &str = "rancher.io/local-path";

/// Where the person says what a type of GPU has, and so what a fix names: the
/// charter, or, before there is one, the flags of onboarding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Said {
    #[default]
    InCharter,
    InFlags,
}

impl Said {
    fn says(self) -> &'static str {
        match self {
            Self::InCharter => "the charter says",
            Self::InFlags => "you said",
        }
    }

    fn set(self) -> &'static str {
        match self {
            Self::InCharter => "set",
            Self::InFlags => "give",
        }
    }

    /// One field of the type `name` with a value, such as
    /// `gpus.nvidia-l4.memory to 23034Mi` or `--gpu-memory 23034Mi`.
    fn field(self, name: &Name, field: &str, value: &str) -> String {
        let flag = match (self, field) {
            (Self::InCharter, _) => return format!("gpus.{name}.{field} to {value}"),
            (Self::InFlags, "perNode") => "--gpus-per-node",
            (Self::InFlags, "cpuPerGpu") => "--cpu-per-gpu",
            (Self::InFlags, "memoryPerGpu") => "--memory-per-gpu",
            (Self::InFlags, _) => "--gpu-memory",
        };
        format!("{flag} {value}")
    }
}

/// The findings for `charter`, which allows models, on what was collected.
pub(crate) fn judged(charter: &Charter, seen: &Collection, said: Said) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (name, gpu) in &charter.gpus {
        let mut found = Found {
            pack: name.as_str(),
            findings: &mut findings,
        };
        of_a_type(&mut found, charter, (name, gpu), &seen.nodes.reading, said);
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
        let (source, status, reason) = match &seen.storage_classes.reading {
            Reading::Unread(why) => (
                CLASS_SOURCE,
                Status::Unknown,
                format!("the storage classes could not be read: {why}"),
            ),
            Reading::Value(all) => storage_class(class.as_str(), all),
        };
        found.push("storage-class", source, status, reason);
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
    (name, gpu): (&Name, &GpuType),
    nodes: &Reading<Vec<NodeInfo>>,
    said: Said,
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
    if selected.is_empty() {
        return unknown(no_node(charter, name, gpu, &nodes, said));
    }
    let sorted = Sorted::of(&selected, u64::from(gpu.per_node));
    let (status, reason) = sorted.judged(name, gpu, said);
    found.push("gpu-nodes", NODES_SOURCE, status, reason);
    if sorted.taking.is_empty() {
        return;
    }
    let (status, reason) = room(name, gpu, &sorted.taking, said);
    found.push("gpu-room", ROOM_SOURCE, status, reason);
    // What follows is of every node that takes a model's pod, also one with
    // fewer GPUs: a server that asks for fewer lands there.
    let usable = sorted.usable();
    let (status, reason) = gpu_memory(name, gpu, &usable, said);
    found.push("gpu-memory", MEMORY_SOURCE, status, reason);
    let (source, status, reason) = driver(&usable);
    found.push("gpu-driver", source, status, reason);
    let allocated: u64 = charter
        .allocations
        .values()
        .filter_map(|a| a.gpus.get(name))
        .map(|count| u64::from(*count))
        .sum();
    if allocated > 0 {
        found.push(
            "gpu-share",
            SHARE_SOURCE,
            Status::Met,
            share(allocated, &usable),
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

/// No node has the labels of this type: they may be wrong, or its node pool
/// may be empty, and the nodes do not say which. The nodes with a GPU that
/// no type of the charter selects are named, with the labels that would.
fn no_node(
    charter: &Charter,
    name: &Name,
    gpu: &GpuType,
    nodes: &[Seen<'_>],
    said: Said,
) -> String {
    let none = format!("no node has {} now", labels(&gpu.nodes));
    let of = |found: &BTreeMap<String, String>| match said {
        Said::InCharter => format!("{{ {} }}", labels(found)),
        Said::InFlags => {
            let one = found.iter().next();
            one.map(|(k, v)| format!("{k}={v}")).unwrap_or_default()
        }
    };
    let mut others: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for (node, read) in nodes {
        if has_gpu(read) && !charter.gpus.values().any(|t| selects(&t.nodes, read)) {
            others
                .entry(of(&would_select(&gpu.nodes, read, nodes)))
                .or_default()
                .push(&node.name);
        }
    }
    if others.is_empty() {
        let none = if nodes.iter().any(|(_, read)| has_gpu(read)) {
            none
        } else {
            format!("{none}, and none reports a GPU")
        };
        return format!("{none}. Where such nodes come on demand, run preflight again with one up");
    }
    let others: Vec<String> = others
        .iter()
        .map(|(labels, nodes)| format!("{labels} for {}", names(nodes)))
        .collect();
    let field = match said {
        Said::InCharter => format!("gpus.{name}.nodes:"),
        Said::InFlags => "--gpu-nodes".to_owned(),
    };
    format!(
        "{none}. They may come on demand. If another GPU node is meant, {} {field} {}",
        said.set(),
        others.join(", or ")
    )
}

/// What kind of GPU node it is, by the best label that says so.
fn kind(node: &NodeForModels) -> Option<(&str, &str)> {
    TELLING
        .iter()
        .find_map(|key| Some((*key, node.labels.get(*key)?.as_str())))
}

/// The labels that would select `node` and no node of another kind: the
/// charter's `own` keys with the node's values, or else the best that tells
/// its kind.
fn would_select(
    own: &BTreeMap<String, String>,
    node: &NodeForModels,
    nodes: &[Seen<'_>],
) -> BTreeMap<String, String> {
    let of = |keys: &mut dyn Iterator<Item = &str>| -> BTreeMap<String, String> {
        keys.filter_map(|key| Some((key.to_owned(), node.labels.get(key)?.clone())))
            .collect()
    };
    let mut choices = vec![of(&mut own.keys().map(String::as_str))];
    choices.extend(TELLING.iter().map(|key| of(&mut [*key].into_iter())));
    choices.retain(|labels| !labels.is_empty());
    let alone = choices.iter().position(|labels| {
        nodes
            .iter()
            .filter(|(_, other)| selects(labels, other))
            .all(|(_, other)| has_gpu(other) && kind(other) == kind(node))
    });
    match alone {
        Some(at) => choices.swap_remove(at),
        None => node.labels.clone(),
    }
}

/// The nodes that a type's labels select, by whether they take a model's
/// pod, and why not.
#[derive(Default)]
struct Sorted<'a> {
    taking: Vec<Seen<'a>>,
    starting: Vec<&'a str>,
    held: Vec<HeldBack>,
    /// These take a server that asks for fewer GPUs.
    few: Vec<Seen<'a>>,
    shared: Vec<&'a str>,
    without: Vec<&'a str>,
}

impl<'a> Sorted<'a> {
    fn of(selected: &[Seen<'a>], per_node: u64) -> Self {
        let mut sorted = Self::default();
        for &(node, read) in selected {
            if node.taints.iter().any(|t| NOT_READY.contains(&key(t))) {
                sorted.starting.push(&node.name);
            } else if shares_gpus(read) {
                sorted.shared.push(&node.name);
            } else if read.gpus == 0 {
                sorted.without.push(&node.name);
            } else if let Some(back) = held_back(node) {
                sorted.held.push(back);
            } else if read.gpus < per_node {
                sorted.few.push((node, read));
            } else {
                sorted.taking.push((node, read));
            }
        }
        sorted
    }

    /// Every node that takes a model's pod.
    fn usable(&self) -> Vec<Seen<'a>> {
        self.taking.iter().chain(&self.few).copied().collect()
    }

    fn starting(&self) -> String {
        format!("{} not ready yet", many(&self.starting, "is", "are"))
    }

    fn held(&self) -> String {
        let held: Vec<String> = self.held.iter().map(ToString::to_string).collect();
        held.join("; ")
    }

    fn shared(&self) -> String {
        format!(
            "{} GPUs, and a model needs whole ones",
            many(&self.shared, "shares or splits its", "share or split their")
        )
    }

    fn without(&self) -> String {
        format!("{} no {GPU}", many(&self.without, "reports", "report"))
    }

    /// Whether the type has a node that takes a model's pod. Without one, the
    /// reason that is nearest to one, with what to do.
    fn judged(&self, name: &Name, gpu: &GpuType, said: Said) -> (Status, String) {
        if !self.taking.is_empty() {
            return (Status::Met, self.met(gpu));
        }
        let most = self.few.iter().map(|(_, n)| n.gpus).max();
        if !self.starting.is_empty() {
            (
                Status::Unknown,
                format!("{}: run preflight again in a few minutes", self.starting()),
            )
        } else if !self.held.is_empty() {
            (
                Status::NotMet,
                format!(
                    "no node can take a model's pod, which tolerates the taint {GPU} alone: {}. \
                     Free one node",
                    self.held()
                ),
            )
        } else if let Some(most) = most {
            (
                Status::NotMet,
                format!(
                    "a node has {} at most, and {} {}: {} {}",
                    gpus(most),
                    said.says(),
                    gpu.per_node,
                    said.set(),
                    said.field(name, "perNode", &most.to_string())
                ),
            )
        } else if !self.shared.is_empty() {
            (
                Status::NotMet,
                format!("{}: turn that off there", self.shared()),
            )
        } else {
            (
                Status::NotMet,
                format!(
                    "{}. A node that has just started may need a few minutes; else install \
                     NVIDIA's driver and device plugin on the cluster",
                    self.without()
                ),
            )
        }
    }

    /// The nodes that take no model's pod, by why not.
    fn not_counted(&self) -> Vec<String> {
        let mut not_counted = Vec::new();
        if !self.starting.is_empty() {
            not_counted.push(self.starting());
        }
        if !self.held.is_empty() {
            not_counted.push(self.held());
        }
        if !self.shared.is_empty() {
            not_counted.push(self.shared());
        }
        if !self.without.is_empty() {
            not_counted.push(self.without());
        }
        not_counted
    }

    fn met(&self, gpu: &GpuType) -> String {
        let taking: Vec<&str> = self.taking.iter().map(|(n, _)| n.name.as_str()).collect();
        let mut also = String::new();
        if !self.few.is_empty() {
            let few: Vec<String> = self
                .few
                .iter()
                .map(|(node, read)| format!("{} has {}", node.name, gpus(read.gpus)))
                .collect();
            also = format!("; {}, for a server that asks for no more", and(&few));
        }
        let not_counted = self.not_counted();
        if !not_counted.is_empty() {
            also.push_str(&format!("; not counted: {}", not_counted.join("; ")));
        }
        format!(
            "{} {}, with {} or more on a node{also}",
            many(&taking, "has", "have"),
            labels(&gpu.nodes),
            gpus(gpu.per_node.into()),
        )
    }
}

/// The key of a taint as kubectl shows it, `key=value:effect` or
/// `key:effect`.
fn key(taint: &str) -> &str {
    let key = taint.rsplit_once(':').map_or(taint, |(key, _)| key);
    key.split_once('=').map_or(key, |(key, _)| key)
}

/// Whether the labels of a node say that one `nvidia.com/gpu` of it is less
/// than a GPU: GKE's for time-sharing, MPS and partitions, and those of GPU
/// feature discovery. `nvidia.com/mig.strategy` does not say it: NVIDIA's
/// operator sets `single` on every node, with partitions or without.
fn shares_gpus(node: &NodeForModels) -> bool {
    let label = |key: &str| node.labels.get(key).map(String::as_str);
    let replicas = label("nvidia.com/gpu.replicas").and_then(|v| v.parse::<u32>().ok());
    ["gke-gpu-sharing-strategy", "gke-gpu-partition-size"]
        .iter()
        .any(|key| label(&format!("cloud.google.com/{key}")).is_some())
        || replicas.is_some_and(|replicas| replicas > 1)
        || label("nvidia.com/gpu.slices.gi").is_some()
        || label("nvidia.com/gpu.product").is_some_and(|product| product.contains("-MIG-"))
        // Partitions of several sizes are resources of their own.
        || node.gpus == 0
            && node.labels.keys().any(|key| key.starts_with("nvidia.com/mig-"))
}

/// Why a model's pod cannot land on `node`: it is cordoned, or has a taint
/// that the pod does not tolerate.
fn held_back(node: &NodeInfo) -> Option<HeldBack> {
    let taints: Vec<String> = node
        .taints
        .iter()
        .filter(|taint| key(taint) != GPU || !taint.ends_with(":NoSchedule"))
        .cloned()
        .collect();
    (node.cordoned || !taints.is_empty()).then(|| HeldBack {
        node: node.name.clone(),
        cordoned: node.cordoned,
        taints,
    })
}

/// Whether some node gives the CPU and memory that go with its GPUs, after
/// what its system pods request.
fn room(name: &Name, gpu: &GpuType, nodes: &[Seen<'_>], said: Said) -> (Status, String) {
    let count = u128::from(gpu.per_node);
    let needs = (
        gpu.cpu_per_gpu.millis() * count,
        bytes(&gpu.memory_per_gpu) * count,
    );
    let free = |(node, read): &Seen<'_>| {
        let system = read.system.unwrap_or_default();
        let memory = node.allocatable_memory_bytes;
        (
            u128::from(
                node.allocatable_cpu_millis
                    .saturating_sub(system.cpu_millis),
            ),
            u128::from(memory.saturating_sub(system.memory_bytes)),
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
    let asked = format!(
        "{} go with {}",
        amount(needs),
        if count == 1 {
            "a GPU".to_owned()
        } else {
            format!("a node's {count} GPUs")
        }
    );
    let given = amount((cpu_free, memory_free));
    let node_name = &node.0.name;
    let (cpu_fits, memory_fits) = fits((cpu_free, memory_free));
    let enough = cpu_fits && memory_fits;
    // Without the pods, all that the node has is known, and not what is left.
    if node.1.system.is_none() {
        let all = format!("{node_name} has {given} in all");
        return if enough {
            (
                Status::Unknown,
                format!(
                    "{asked}, and {all}, but its pods could not be read: check what its system \
                     pods request, with kubectl describe node {node_name}"
                ),
            )
        } else {
            (
                Status::NotMet,
                match said {
                    Said::InCharter => {
                        format!("{asked}, and {all}: lower what goes with a GPU under gpus.{name}")
                    }
                    Said::InFlags => {
                        format!(
                            "{asked}, and {all}: give a lower --cpu-per-gpu or --memory-per-gpu"
                        )
                    }
                },
            )
        };
    }
    let given = format!("{node_name} has {given} after its system pods");
    if enough {
        return (Status::Met, format!("{asked}, and {given}"));
    }
    let mut most = Vec::new();
    if !cpu_fits {
        let cpu = format!("{}m", cpu_free / count);
        most.push(said.field(name, "cpuPerGpu", &cpu));
    }
    if !memory_fits {
        let memory = format!("{}Mi", memory_free / count / MIB);
        most.push(said.field(name, "memoryPerGpu", &memory));
    }
    (
        Status::NotMet,
        format!(
            "{asked}, and {given}: {} {} at most",
            said.set(),
            and(&most)
        ),
    )
}

/// The GPU memory that the charter names, against what each node reports.
fn gpu_memory(name: &Name, gpu: &GpuType, nodes: &[Seen<'_>], said: Said) -> (Status, String) {
    let says = memory(bytes(&gpu.memory));
    let mut least: Option<(u64, &str)> = None;
    let mut silent = Vec::new();
    for (node, read) in nodes {
        match read.labels.get(GPU_MEMORY).and_then(|v| v.parse().ok()) {
            Some(mi) => {
                let this = (mi, node.name.as_str());
                least = Some(least.map_or(this, |least| least.min(this)));
            }
            None => silent.push(node.name.as_str()),
        }
    }
    match least {
        Some((mi, node)) if bytes(&gpu.memory) > u128::from(mi) * MIB => (
            Status::NotMet,
            format!(
                "a GPU of {node} has {}, and {} {says}: {} {}",
                memory(u128::from(mi) * MIB),
                said.says(),
                said.set(),
                said.field(name, "memory", &format!("{mi}Mi"))
            ),
        ),
        Some((mi, _)) if silent.is_empty() => (
            Status::Met,
            format!(
                "a GPU has {}, and {} {says}",
                memory(u128::from(mi) * MIB),
                said.says()
            ),
        ),
        _ => (
            Status::Unknown,
            format!(
                "{} no label {GPU_MEMORY}: check that nvidia-smi shows {says} or more. An L4, \
                 sold as 24 GB, has about 22.5 GiB. This starts a pod that reads it, and deletes \
                 it: {}",
                many(&silent, "has", "have"),
                reads_memory(silent.first().copied().unwrap_or_default())
            ),
        ),
    }
}

/// The command that reads the memory of a GPU of `node`, in a pod that has one
/// of its GPUs and is deleted after. The pod names its node, so no taint keeps
/// it away. GKE mounts the driver's tools where no image looks for them.
pub(crate) fn reads_memory(node: &str) -> String {
    format!(
        r#"kubectl run gpu-memory --rm -i --restart=Never --image=ubuntu:24.04 --override-type=strategic --overrides='{{"spec":{{"nodeName":"{node}","containers":[{{"name":"gpu-memory","resources":{{"limits":{{"{GPU}":"1"}}}}}}]}}}}' -- sh -c 'export PATH=$PATH:/usr/local/nvidia/bin LD_LIBRARY_PATH=/usr/local/nvidia/lib64; nvidia-smi --query-gpu=memory.total --format=csv,noheader'"#
    )
}

/// Whether CUDA 13.0 runs on the GPUs and the driver of each node, as far as
/// the nodes say what they are.
fn driver(nodes: &[Seen<'_>]) -> (&'static str, Status, String) {
    let mut old_gpus = Vec::new();
    let mut old = Vec::new();
    let mut silent = Vec::new();
    let mut run = BTreeSet::new();
    for (node, read) in nodes {
        if let Some(compute) = compute(&read.labels).filter(|c| at_least(c, COMPUTE) == Some(false))
        {
            old_gpus.push(format!("{} has {compute}", node.name));
        }
        let version = driver_version(read);
        match version.as_deref().and_then(|v| at_least(v, DRIVER)) {
            Some(true) => run.extend(version),
            Some(false) => old.push(format!("{} has {}", node.name, version.unwrap_or_default())),
            None => silent.push(node.name.as_str()),
        }
    }
    if !old_gpus.is_empty() {
        return (
            COMPUTE_SOURCE,
            Status::NotMet,
            format!(
                "a model's server needs a GPU of compute capability {COMPUTE} or newer, and {}: \
                 use a newer GPU",
                and(&old_gpus)
            ),
        );
    }
    let (status, reason) = if !old.is_empty() {
        (
            Status::NotMet,
            format!(
                "a model's server needs NVIDIA's driver {DRIVER} or newer, and {}: update it there",
                and(&old)
            ),
        )
    } else if let Some(first) = silent.first() {
        (
            Status::Unknown,
            format!(
                "{} not say which driver runs. A model's server needs {DRIVER} or newer, on a GPU \
                 of compute capability {COMPUTE} or newer. This shows the driver, and leaves a pod to \
                 delete: kubectl debug node/{first} -it --image=busybox -- cat \
                 /proc/driver/nvidia/version",
                many(&silent, "does", "do")
            ),
        )
    } else {
        let run: Vec<String> = run.into_iter().collect();
        (
            Status::Met,
            format!("the driver is {}, and {DRIVER} is enough", and(&run)),
        )
    };
    (DRIVER_SOURCE, status, reason)
}

/// The compute capability of a node's GPUs, such as `8.9`: as GPU feature
/// discovery says it, or by GKE's name of a GPU that is too old. GKE still
/// offers those with a driver that is new enough.
fn compute(labels: &BTreeMap<String, String>) -> Option<String> {
    let part = |part: &str| labels.get(&format!("nvidia.com/gpu.compute.{part}"));
    if let (Some(major), Some(minor)) = (part("major"), part("minor")) {
        return Some(format!("{major}.{minor}"));
    }
    let old = match labels.get(TELLING[0])?.as_str() {
        "nvidia-tesla-k80" => "3.7",
        "nvidia-tesla-p100" => "6.0",
        "nvidia-tesla-p4" => "6.1",
        "nvidia-tesla-v100" => "7.0",
        _ => return None,
    };
    Some(old.to_owned())
}

/// The driver's version: from the label that holds all of it or from its
/// parts, by GPU feature discovery's names of today, GKE's annotations of
/// the same, or the older names.
fn driver_version(node: &NodeForModels) -> Option<String> {
    let today = ["major", "minor", "revision"];
    [
        (&node.labels, "nvidia.com/cuda.driver-version", today),
        (
            &node.annotations,
            "cloud.google.com/cuda.driver-version",
            today,
        ),
        (
            &node.labels,
            "nvidia.com/cuda.driver",
            ["major", "minor", "rev"],
        ),
    ]
    .into_iter()
    .find_map(|(from, prefix, [major, minor, revision])| {
        let part = |part: &str| {
            from.get(&format!("{prefix}.{part}"))
                .filter(|value| !value.is_empty())
        };
        if let Some(full) = part("full") {
            return Some(full.clone());
        }
        let version = format!("{}.{}", part(major)?, part(minor)?);
        Some(match part(revision) {
            Some(revision) => format!("{version}.{revision}"),
            None => version,
        })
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

/// What the teams may hold of a type, against what the nodes have and what
/// pods hold of it now.
fn share(allocated: u64, nodes: &[Seen<'_>]) -> String {
    let there: u64 = nodes.iter().map(|(_, n)| n.gpus).sum();
    let taken: Option<u64> = nodes.iter().map(|(_, n)| n.gpus_taken).sum();
    let taken = taken.map_or_else(String::new, |taken| {
        format!(", {taken} of them taken by pods")
    });
    let both = format!(
        "the teams may hold {}, and the nodes have {there} now{taken}",
        gpus(allocated)
    );
    if allocated > there {
        format!("{both}. A model that needs more waits for another node")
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
                        "no amd64 node can take pods: {}. Add one for the load generator that \
                         measures a model, which tolerates no taint",
                        held.join("; ")
                    ),
                )
            }
        }
    };
    found.push("amd64-node", GENERATOR_SOURCE, status, reason);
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
    let (source, status, reason) = match enforcing {
        Some((plugin, source, set)) => (
            source,
            Status::Met,
            format!(
                "the network plugin is {plugin}, the DaemonSet {} in {}, which enforces \
                 NetworkPolicies",
                set.name, set.namespace
            ),
        ),
        None => (
            NETWORK_SOURCE,
            Status::Unknown,
            format!(
                "{}: check yours, among what kubectl get daemonsets --all-namespaces lists. Where \
                 none does, nothing keeps other pods from a model's server",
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

/// Where upstream says that many nodes can mount a volume of this class at
/// once; `None` where Tenir does not know that they can.
fn shared_files(class: &StorageClassInfo) -> Option<&'static str> {
    SHARED_FILES
        .iter()
        .find(|(provisioner, _)| {
            class.provisioner == *provisioner
                || class.provisioner.ends_with(&format!(".{provisioner}"))
        })
        .map(|(_, source)| *source)
}

/// Whether the class for the models' files is there, and whether many nodes
/// can mount its volumes at once, which only its provisioner says.
fn storage_class(name: &str, all: &[StorageClassInfo]) -> (&'static str, Status, String) {
    let another = all.iter().find(|class| shared_files(class).is_some());
    let instead = |kind: &str| match another {
        Some(class) => format!("name {} in checkpoints.storageClass", class.name),
        None => format!("name a class of {kind} in checkpoints.storageClass, or leave it out"),
    };
    let Some(class) = all.iter().find(|c| c.name == name) else {
        return (
            CLASS_SOURCE,
            Status::NotMet,
            format!(
                "the cluster has no StorageClass {name}: {}",
                instead("ReadWriteMany volumes")
            ),
        );
    };
    let provisioner = &class.provisioner;
    let there = format!("the StorageClass {name} (provisioner {provisioner})");
    if let Some(source) = shared_files(class) {
        return (
            source,
            Status::Met,
            format!("{there} makes ReadWriteMany volumes"),
        );
    }
    if let Some((_, kind, source)) = ONE_NODE.iter().find(|(one, ..)| one == provisioner) {
        return (
            source,
            Status::NotMet,
            format!(
                "{there} makes no ReadWriteMany volume of files: {}",
                instead(kind)
            ),
        );
    }
    if provisioner == LOCAL_PATH {
        return (
            "local-path-provisioner, README, sharedFileSystemPath",
            Status::Unknown,
            format!(
                "{there} makes ReadWriteMany volumes only with a sharedFileSystemPath in its \
                 settings: check that it has one"
            ),
        );
    }
    (
        CLASS_SOURCE,
        Status::Unknown,
        format!(
            "the API does not show whether {there} makes ReadWriteMany volumes: check that it does"
        ),
    )
}

fn bytes(quantity: &Quantity) -> u128 {
    quantity.millis() / 1000
}

/// `1 GPU` or `6 GPUs`.
pub(crate) fn gpus(count: u64) -> String {
    format!("{count} GPU{}", if count == 1 { "" } else { "s" })
}

/// Labels as the charter takes them, `key: value`, with quotes where YAML
/// would read something else than text.
pub(crate) fn labels(labels: &BTreeMap<String, String>) -> String {
    let text = |text: &str| {
        let plain = text.starts_with(|c: char| c.is_ascii_alphabetic())
            && !["true", "false", "null", "yes", "no", "on", "off", "y", "n"]
                .contains(&text.to_ascii_lowercase().as_str());
        if plain {
            text.to_owned()
        } else {
            format!("\"{text}\"")
        }
    };
    let each: Vec<String> = labels
        .iter()
        .map(|(k, v)| format!("{}: {}", text(k), text(v)))
        .collect();
    each.join(", ")
}

/// `gpu-1 has` or `gpu-1 and gpu-2 have`.
fn many(nodes: &[&str], one: &str, more: &str) -> String {
    format!(
        "{} {}",
        names(nodes),
        if nodes.len() == 1 { one } else { more }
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
pub(crate) mod tests;
