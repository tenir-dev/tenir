// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Whether a cluster meets a pack's requirements.
//!
//! Every requirement is met, not met or unknown, and the reason says why. A
//! fact that could not be read makes its requirements unknown, never met.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Serialize;
use tenir_record::name::Name;

use crate::index::WORKER_POOL;
use crate::model::{Architecture, Check, Claim, KernelVersion, MinorVersion, Pack};
use crate::sizing::{PoolSize, worker_pool};

/// What [`platform_room`]'s finding names as its pack: it is about the whole
/// platform, not one pack.
pub const PLATFORM: &str = "platform";

/// Where the platform's requests, the worker pool's among them, are listed.
const PLATFORM_SOURCE: &str =
    "Tenir, docs/reference/upstream.md, Agent Substrate's requests as Tenir installs it";

/// What preflight saw. `None` means the fact could not be read.
#[derive(Debug, Clone, Default)]
pub struct Observations {
    /// The API server's version, as `/version` gives it.
    pub kubernetes: Option<ServerVersion>,
    /// The resources the API server serves, by API group, in any version.
    pub api_resources: Option<BTreeMap<String, BTreeSet<String>>>,
    pub nodes: Option<Vec<Node>>,
    pub storage_classes: Option<Vec<StorageClass>>,
    /// The nodes' allocatable CPU and memory, and what pods already request.
    pub capacity: Option<Capacity>,
    /// What the platform's own pods request of that, by pack. A pack that is
    /// not named runs nothing.
    pub running: Option<BTreeMap<String, Running>>,
    /// The registry the charter names for wrapped images, and its Secrets.
    pub registry: Option<RegistryAccess>,
    /// What is given for snapshots, and whether the Secret it names is on
    /// the cluster. `None` when nothing is given.
    pub snapshot_storage: Option<SnapshotStorageSeen>,
}

#[derive(Debug, Clone)]
pub struct ServerVersion {
    pub major: u32,
    pub minor: u32,
    /// `gitVersion`, such as `v1.37.0`, for the reason.
    pub git_version: String,
}

impl ServerVersion {
    /// From `/version`'s `major` and `minor`, which some providers suffix with `+`.
    pub fn parse(major: &str, minor: &str, git_version: &str) -> Option<Self> {
        let number = |text: &str| text.trim_end_matches('+').parse().ok();
        Some(Self {
            major: number(major)?,
            minor: number(minor)?,
            git_version: git_version.to_owned(),
        })
    }
}

#[derive(Debug, Clone)]
pub struct Node {
    pub name: String,
    /// The node's `status.nodeInfo.architecture`, such as `arm64`.
    pub architecture: String,
    /// The node's `status.nodeInfo.kernelVersion`.
    pub kernel: String,
}

#[derive(Debug, Clone)]
pub struct StorageClass {
    pub name: String,
    /// The provisioner that makes this class's volumes, such as `ebs.csi.aws.com`.
    pub provisioner: String,
    pub default: bool,
}

/// CPU in millicores and memory in bytes, summed over the schedulable nodes.
#[derive(Debug, Clone)]
pub struct Capacity {
    pub allocatable_cpu_millis: u128,
    pub allocatable_memory_bytes: u128,
    pub requested_cpu_millis: u128,
    pub requested_memory_bytes: u128,
    /// How many nodes new pods can land on.
    pub taking_pods: usize,
    /// The nodes that new pods cannot land on, and why.
    pub held_back: Vec<HeldBack>,
}

/// What the pods of one part of the platform request already: a pack's, by
/// its name, the worker pool's among them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Running {
    /// What those that have a node request.
    pub cpu_millis: u128,
    pub memory_bytes: u128,
    /// Others of them wait for a node still.
    pub waiting: bool,
}

/// A node that new pods cannot land on: cordoned, or with taints that keep
/// them off, each as kubectl shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldBack {
    pub node: String,
    pub cordoned: bool,
    pub taints: Vec<String>,
}

impl std::fmt::Display for HeldBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut why = Vec::new();
        if self.cordoned {
            why.push("is cordoned".to_owned());
        }
        why.extend(self.taints.iter().map(|t| format!("has the taint {t}")));
        if why.is_empty() {
            why.push("takes no pods".to_owned());
        }
        write!(f, "{} {}", self.node, why.join(" and "))
    }
}

/// The registry where Tenir pushes wrapped images, as preflight sees it
/// without a credential of its own.
#[derive(Debug, Clone)]
pub struct RegistryAccess {
    /// The registry path, the charter's `registry.wraps`.
    pub registry: String,
    /// What a pull as anyone answered: `Ok(true)` when the registry served
    /// it, `Ok(false)` when it asked for a sign-in, and why not when it did
    /// not answer. `None` when it was not asked.
    pub anonymous_pull: Option<Result<bool, String>>,
    /// Each Secret the charter names for the registry, and whether it is in
    /// Tenir's namespace, as its metadata says.
    pub secrets: Vec<NamedObject>,
}

/// What is given for snapshots, as preflight judges it without knowing the
/// store: where Agent Substrate keeps them, and the Secret its plugin reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotStorageSeen {
    /// `storage.snapshotLocation`, when it is given.
    pub location: Option<String>,
    /// The Secret the plugin reads its keys from, by name, and whether it
    /// is there.
    pub object: Option<NamedObject>,
}

/// A Kubernetes object named for the object-store plugin, a Secret, in the
/// namespace where the plugin runs, and whether it is there: `Ok` with the
/// answer, read from its metadata alone, or why that is not known. It holds
/// the object's name, never what the object holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedObject {
    pub name: String,
    pub namespace: String,
    pub found: Result<bool, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Met,
    NotMet,
    Unknown,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Status::Met => "met",
            Status::NotMet => "not met",
            Status::Unknown => "unknown",
        })
    }
}

/// One requirement of one pack, judged, or of the whole platform.
#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    /// The pack, or [`PLATFORM`] for the requirement of the whole platform.
    pub pack: Name,
    pub id: Name,
    pub source: String,
    pub status: Status,
    pub reason: String,
}

/// Judges every requirement of `pack` against what was observed, with
/// `parameters` for the pack's parameters that are given, by name, and the
/// pack's defaults for the rest. A `room` is left out: [`platform_room`]
/// judges the rooms of every pack together, with the worker pool's.
pub fn evaluate(
    pack: &Pack,
    observed: &Observations,
    parameters: &BTreeMap<String, String>,
) -> Vec<Finding> {
    pack.requires
        .iter()
        .filter(|requirement| !matches!(requirement.check, Check::Room { .. }))
        .map(|requirement| {
            let claim = requirement
                .claims
                .as_ref()
                .map(|claims| claims.claim(pack, |name| parameters.get(name).cloned()));
            let (status, reason) = judge(&requirement.check, claim.as_ref(), observed);
            Finding {
                pack: pack.name.clone(),
                id: requirement.id.clone(),
                source: requirement.source.clone(),
                status,
                reason,
            }
        })
        .collect()
}

/// The room the whole platform needs, as one requirement: the nodes must
/// have free what the pods of `packs` request, each pack's `room`, and what
/// the worker pool's workers request. `pool` is the pool that the charter's
/// allocations make room for ([`crate::sizing::charter_pool`]), of no workers
/// when no workload that it allows runs in one. Without a
/// charter, the pool is counted at its least, one worker for AX's canary,
/// and the reason says that the allocations add more. What runs already is
/// among what the nodes hold, so only the difference is needed, and the
/// reason says what is there. That is `observed.running`; without it, the
/// packs named in `there` are taken to run whole.
pub fn platform_room<'a>(
    packs: impl IntoIterator<Item = &'a Pack>,
    there: &[&str],
    pool: Option<&PoolSize>,
    observed: &Observations,
) -> Finding {
    let pool = match pool {
        Some(size) => Pool::Charter(size),
        None => Pool::Least,
    };
    summed(packs, there, pool, &[], observed)
}

/// The same sum for a plan, before its build opens: the rooms of the packs
/// it installs, the worker pool as the plan sizes it, and `beside`, the
/// pods it installs that no pack's `room` counts: the door's, and a session
/// driver's for each team with an accepted agent
/// ([`crate::sizing::agents_parts`]).
pub fn planned_room<'a>(
    packs: impl IntoIterator<Item = &'a Pack>,
    there: &[&str],
    pool: &PoolSize,
    beside: &[Part],
    observed: &Observations,
) -> Finding {
    summed(packs, there, Pool::Planned(pool), beside, observed)
}

/// Pods that the platform runs beside the packs' rooms and the worker
/// pool, with what they request in all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// What they are, as the reason names them: `the door's 2 pods`.
    pub what: String,
    pub cpu_millis: u128,
    pub memory_bytes: u128,
}

/// Where the worker pool that the room counts comes from.
enum Pool<'p> {
    /// From the charter's allocations, before any workload is accepted.
    Charter(&'p PoolSize),
    /// As a plan sizes it.
    Planned(&'p PoolSize),
    /// At its least, one worker for AX's canary.
    Least,
}

fn summed<'a>(
    packs: impl IntoIterator<Item = &'a Pack>,
    there: &[&str],
    pool: Pool<'_>,
    beside: &[Part],
    observed: &Observations,
) -> Finding {
    let mut cpu_millis = 0;
    let mut memory_bytes = 0;
    let mut parts = Vec::new();
    let mut sources: Vec<&str> = Vec::new();
    let mut left_out = Vec::new();
    // What runs of a part, when that was read.
    let running = |name: &str| {
        observed
            .running
            .as_ref()
            .map(|running| running.get(name).copied().unwrap_or_default())
    };
    for pack in packs {
        for requirement in &pack.requires {
            let Check::Room {
                cpu: c,
                memory: m,
                largest_pod,
            } = &requirement.check
            else {
                continue;
            };
            let name = pack.name.as_str();
            let (c, m) = (c.millis(), m.millis() / 1000);
            // A pack whose largest pod runs, with none waiting, is there: a
            // room counts the pods that an option turns on too.
            let whole = match running(name) {
                None => there.contains(&name),
                Some(runs) => {
                    !runs.waiting
                        && largest_pod.as_ref().is_some_and(|pod| {
                            runs.cpu_millis >= pod.cpu.millis()
                                && runs.memory_bytes >= pod.memory.millis() / 1000
                        })
                }
            };
            let more = missing(c, m, running(name));
            if whole || more == (0, 0) {
                left_out.push(name.to_owned());
                continue;
            }
            cpu_millis += more.0;
            memory_bytes += more.1;
            parts.push(format!("{} for {name}", asked(more, (c, m))));
            if !sources.contains(&requirement.source.as_str()) {
                sources.push(&requirement.source);
            }
        }
    }
    let least = worker_pool([]);
    let size = match pool {
        Pool::Charter(size) | Pool::Planned(size) => size,
        Pool::Least => &least,
    };
    let workers = u128::from(size.replicas);
    let (worker_cpu, worker_memory) = (size.cpu.millis(), size.memory.millis() / 1000);
    let whole = (workers * worker_cpu, workers * worker_memory);
    let more = missing(whole.0, whole.1, running(WORKER_POOL));
    cpu_millis += more.0;
    memory_bytes += more.1;
    let spent = asked(more, whole);
    let workers = |by: &str| {
        format!(
            "{spent} for the worker pool, {} worker{} of {} and {}, as {by}",
            size.replicas,
            if size.replicas == 1 { "" } else { "s" },
            cpu(worker_cpu),
            memory(worker_memory)
        )
    };
    let sized = match pool {
        Pool::Charter(_) => workers("the charter's allocations size it"),
        Pool::Planned(_) => workers("the plan sizes it"),
        Pool::Least => {
            format!("{spent} for the worker pool at its least, one worker for AX's canary")
        }
    };
    // A platform whose workloads need no pool has one of no workers.
    if size.replicas > 0 && more == (0, 0) {
        left_out.push("the worker pool".to_owned());
    } else if size.replicas > 0 {
        parts.push(sized);
    }
    for part in beside {
        cpu_millis += part.cpu_millis;
        memory_bytes += part.memory_bytes;
        parts.push(format!(
            "{} and {} for {}",
            cpu(part.cpu_millis),
            memory(part.memory_bytes),
            part.what
        ));
    }
    if !sources.contains(&PLATFORM_SOURCE) {
        sources.push(PLATFORM_SOURCE);
    }
    let besides = match left_out.as_slice() {
        [] => String::new(),
        [one] => format!(" besides {one}, which is there already"),
        several => format!(" besides {}, which are there already", listed(several)),
    };
    let needs = if parts.is_empty() {
        format!("the platform needs no more{besides}")
    } else {
        format!(
            "the platform needs {} and {}{besides}: {}",
            cpu(cpu_millis),
            memory(memory_bytes),
            listed_parts(&parts)
        )
    };
    let (status, mut reason) = room(cpu_millis, memory_bytes, &needs, observed);
    if size.estimated {
        reason.push_str(
            ". The charter lets agents run, so the worker count is an estimate from the \
             charter's atOnce: the planner counts each accepted agent's own atOnce, so \
             agents with many small sessions need more workers",
        );
    }
    if matches!(pool, Pool::Least) {
        reason.push_str(
            ". The charter's allocations add a worker for each run they allow at once: \
             give the charter with --charter to count them",
        );
    }
    Finding {
        pack: Name::new(PLATFORM).expect("a valid name"),
        id: Name::new("room").expect("a valid name"),
        source: sources.join(". "),
        status,
        reason,
    }
}

/// What a part of `cpu_millis` and `memory_bytes` needs beyond what runs of
/// it.
fn missing(cpu_millis: u128, memory_bytes: u128, running: Option<Running>) -> (u128, u128) {
    let running = running.unwrap_or_default();
    (
        cpu_millis.saturating_sub(running.cpu_millis),
        memory_bytes.saturating_sub(running.memory_bytes),
    )
}

/// `750m CPU and 1.0 GiB`, and `more` after it when some of `whole` runs.
fn asked(more: (u128, u128), whole: (u128, u128)) -> String {
    let beyond = if more == whole { "" } else { " more" };
    format!("{} and {}{beyond}", cpu(more.0), memory(more.1))
}

/// Parts that each hold an "and" of their own: `a`, `a, and b`, or `a, b,
/// and c`.
pub(crate) fn listed_parts(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

/// `a`, `a and b`, or `a, b, and c`.
fn listed(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

fn judge(check: &Check, claim: Option<&Claim>, observed: &Observations) -> (Status, String) {
    match check {
        Check::Kubernetes { min, max } => kubernetes(*min, *max, observed),
        Check::ApiResources { group, resources } => api_resources(group, resources, observed),
        Check::FeatureGates(gates) => (
            Status::Unknown,
            format!(
                "the API does not show feature gates: check that {} {} on",
                gates.join(" and "),
                if gates.len() == 1 { "is" } else { "are" }
            ),
        ),
        Check::NodeArchitecture(allowed) => node_architecture(allowed, observed),
        Check::Kernel { min, backports } => kernel(min, backports, observed),
        Check::MemoryPressure => (
            Status::Unknown,
            "the API does not show whether the nodes' kernels count memory pressure (PSI): \
             check that /proc/pressure/memory exists on each node. Without it, Tenir does not \
             learn that a run was killed for memory"
                .to_owned(),
        ),
        Check::DefaultStorageClass => default_storage_class(claim, observed),
        Check::Room {
            cpu: c, memory: m, ..
        } => {
            let (c, m) = (c.millis(), m.millis() / 1000);
            room(
                c,
                m,
                &format!("it needs {} and {}", cpu(c), memory(m)),
                observed,
            )
        }
        Check::Registry => registry(observed),
        Check::SnapshotStorage => snapshot_storage(observed),
    }
}

const UNREAD: &str = "could not be read";

fn kubernetes(min: MinorVersion, max: MinorVersion, observed: &Observations) -> (Status, String) {
    let Some(server) = &observed.kubernetes else {
        return (Status::Unknown, format!("the server's version {UNREAD}"));
    };
    let found = MinorVersion {
        major: server.major,
        minor: server.minor,
    };
    let range = format!("{min} to {max}");
    if found < min {
        (
            Status::NotMet,
            format!("Kubernetes {} is older than {range}", server.git_version),
        )
    } else if found > max {
        (
            Status::Unknown,
            format!(
                "Kubernetes {} is newer than {range}, which this pack was proven on",
                server.git_version
            ),
        )
    } else {
        (
            Status::Met,
            format!("Kubernetes {} is within {range}", server.git_version),
        )
    }
}

fn api_resources(group: &str, resources: &[String], observed: &Observations) -> (Status, String) {
    let Some(served) = &observed.api_resources else {
        return (Status::Unknown, format!("the API's resources {UNREAD}"));
    };
    let in_group = served.get(group);
    let missing: Vec<&str> = resources
        .iter()
        .filter(|r| !in_group.is_some_and(|s| s.contains(r.as_str())))
        .map(String::as_str)
        .collect();
    if missing.is_empty() {
        (
            Status::Met,
            format!("{group} serves {}", resources.join(" and ")),
        )
    } else {
        (
            Status::NotMet,
            format!("{group} does not serve {}", missing.join(" or ")),
        )
    }
}

fn node_architecture(allowed: &[Architecture], observed: &Observations) -> (Status, String) {
    let Some(nodes) = &observed.nodes else {
        return (Status::Unknown, format!("the nodes {UNREAD}"));
    };
    let found: BTreeSet<&str> = nodes.iter().map(|n| n.architecture.as_str()).collect();
    let allowed_list = allowed
        .iter()
        .map(|a| a.as_str())
        .collect::<Vec<_>>()
        .join(" or ");
    match found.len() {
        0 => (Status::NotMet, "the cluster has no nodes".to_owned()),
        1 => {
            let architecture = found.iter().next().copied().unwrap_or_default();
            if allowed.iter().any(|a| a.as_str() == architecture) {
                (Status::Met, format!("every node is {architecture}"))
            } else {
                (
                    Status::NotMet,
                    format!("the nodes are {architecture}, not {allowed_list}"),
                )
            }
        }
        _ => (
            Status::NotMet,
            format!(
                "the nodes mix {}: this release runs on one architecture",
                found.into_iter().collect::<Vec<_>>().join(" and ")
            ),
        ),
    }
}

fn kernel(
    min: &KernelVersion,
    backports: &[KernelVersion],
    observed: &Observations,
) -> (Status, String) {
    let Some(nodes) = &observed.nodes else {
        return (Status::Unknown, format!("the nodes {UNREAD}"));
    };
    if nodes.is_empty() {
        return (Status::NotMet, "the cluster has no nodes".to_owned());
    }
    let series = |b: &KernelVersion| format!("{} in the {}.{} series", b, b.numbers.0, b.numbers.1);
    let mut wanted = format!("{}.{}", min.numbers.0, min.numbers.1);
    if !backports.is_empty() {
        let older: Vec<String> = backports.iter().map(series).collect();
        wanted = format!("{wanted} (or {})", older.join(", or "));
    }
    let mut old = Vec::new();
    let mut vendor = Vec::new();
    let mut unreadable = Vec::new();
    for node in nodes {
        match KernelVersion::parse(&node.kernel) {
            Err(_) => unreadable.push(format!("{} ({:?})", node.name, node.kernel)),
            Ok(found) if new_enough(&found, min, backports) => {}
            Ok(found) if !found.suffix.is_empty() => {
                vendor.push(format!("{} ({found})", node.name))
            }
            Ok(found) => old.push(format!("{} ({found})", node.name)),
        }
    }
    if !old.is_empty() {
        (
            Status::NotMet,
            format!("kernel older than {wanted} on {}", old.join(", ")),
        )
    } else if !vendor.is_empty() {
        (
            Status::Unknown,
            format!(
                "vendor kernel older than {wanted} on {}: it may carry the backport, which the API does not show",
                vendor.join(", ")
            ),
        )
    } else if !unreadable.is_empty() {
        (
            Status::Unknown,
            format!("kernel release not understood on {}", unreadable.join(", ")),
        )
    } else {
        (
            Status::Met,
            format!("every node's kernel is at least {wanted}"),
        )
    }
}

fn new_enough(found: &KernelVersion, min: &KernelVersion, backports: &[KernelVersion]) -> bool {
    found.numbers >= min.numbers
        || backports.iter().any(|b| {
            (found.numbers.0, found.numbers.1) == (b.numbers.0, b.numbers.1)
                && found.numbers.2 >= b.numbers.2
        })
}

fn default_storage_class(claim: Option<&Claim>, observed: &Observations) -> (Status, String) {
    let Some(classes) = &observed.storage_classes else {
        return (Status::Unknown, format!("the storage classes {UNREAD}"));
    };
    // A volume claimed from a class it names needs that class, not a default.
    if let Some(Claim {
        size,
        storage_class: Some(name),
        ..
    }) = claim
    {
        let Some(class) = classes.iter().find(|c| &c.name == name) else {
            return (
                Status::NotMet,
                format!(
                    "a volume of {size} is to be claimed from the StorageClass {name}, which the cluster does not have"
                ),
            );
        };
        return (
            Status::Met,
            format!(
                "A volume of {size} will be claimed from {name} (provisioner {}): {}",
                class.provisioner,
                quota(
                    size,
                    &[
                        SMALLER,
                        "name a StorageClass of a cheaper kind with --database-storage-class",
                    ]
                )
            ),
        );
    }
    let defaults: Vec<&StorageClass> = classes.iter().filter(|c| c.default).collect();
    if defaults.is_empty() {
        return (
            Status::NotMet,
            "no StorageClass is marked as the default".to_owned(),
        );
    }
    let names = defaults
        .iter()
        .map(|c| c.name.as_str())
        .collect::<Vec<_>>()
        .join(" and ");
    let Some(Claim {
        size,
        from_parameters,
        ..
    }) = claim
    else {
        return (Status::Met, format!("{names} is the default StorageClass"));
    };
    // Only a default class is read: whether the cloud's disk quota allows the
    // volume is not, so the words say what to check.
    let from = defaults
        .iter()
        .map(|c| format!("{} (provisioner {})", c.name, c.provisioner))
        .collect::<Vec<_>>()
        .join(" and ");
    let cheaper_default = "make a StorageClass of a cheaper kind the default";
    // A fixed size, such as AX's, has no smaller volume to claim.
    let ways: &[&str] = if *from_parameters {
        &[
            SMALLER,
            "claim it from a StorageClass of a cheaper kind with --database-storage-class",
            cheaper_default,
        ]
    } else {
        &[cheaper_default]
    };
    (
        Status::Met,
        format!(
            "{names} is the default StorageClass. A volume of {size} will be claimed from {from}: {}",
            quota(size, ways)
        ),
    )
}

/// The way to claim a smaller volume. Only Agent Substrate's database volume
/// is claimed through parameters, and the charter's `databaseVolume`, which
/// these flags write, sets them.
const SMALLER: &str = "claim a smaller volume with --database-volume-size";

/// What a cloud's disk quota must allow, and the `ways` to do without a
/// higher quota when it does not.
fn quota(size: &str, ways: &[&str]) -> String {
    format!(
        "on a cloud, its disk quota must allow {size}, or the volume is never made and the \
         install fails. If it does not, {}, or ask for a higher quota",
        ways.join(", ")
    )
}

/// Whether `cpu_millis` and `memory_bytes` are free on the nodes that take
/// pods, with `needs` saying what needs them.
fn room(
    cpu_millis: u128,
    memory_bytes: u128,
    needs: &str,
    observed: &Observations,
) -> (Status, String) {
    let Some(capacity) = &observed.capacity else {
        return (
            Status::Unknown,
            format!("the nodes' capacity or the pods' requests {UNREAD}; {needs}"),
        );
    };
    let free_cpu = capacity
        .allocatable_cpu_millis
        .saturating_sub(capacity.requested_cpu_millis);
    let free_memory = capacity
        .allocatable_memory_bytes
        .saturating_sub(capacity.requested_memory_bytes);
    let free = format!("{} and {} are free", cpu(free_cpu), memory(free_memory));
    if free_cpu >= cpu_millis && free_memory >= memory_bytes {
        return (Status::Met, format!("{free}, {needs}"));
    }
    let held: Vec<String> = capacity.held_back.iter().map(ToString::to_string).collect();
    if capacity.taking_pods == 0 {
        // Not that the cluster is too small: no node takes pods, such as a
        // node whose not-ready taint Kubernetes has not lifted yet.
        let why = if held.is_empty() {
            String::new()
        } else {
            format!(": {}", held.join("; "))
        };
        return (
            Status::NotMet,
            format!("no node can take pods{why}; {needs}"),
        );
    }
    let also = if held.is_empty() {
        String::new()
    } else {
        format!("; not counted: {}", held.join("; "))
    };
    (Status::NotMet, format!("only {free}, {needs}{also}"))
}

/// CPU as the room's words say it: `3 CPU`, or `3050m CPU`.
pub fn cpu(millis: u128) -> String {
    if millis.is_multiple_of(1000) {
        format!("{} CPU", millis / 1000)
    } else {
        format!("{millis}m CPU")
    }
}

/// Memory as the room's words say it: `320 MiB`, `2.25 GiB` or `4.8 GiB`.
pub fn memory(bytes: u128) -> String {
    const MIB: u128 = 1 << 20;
    const GIB: u128 = 1 << 30;
    let gib = bytes as f64 / GIB as f64;
    if bytes < GIB {
        format!("{} MiB", bytes / MIB)
    } else if bytes.is_multiple_of(GIB / 4) && !bytes.is_multiple_of(GIB / 2) {
        // A quarter shows as it is: 2304Mi is 2.25 GiB, not 2.2.
        format!("{gib:.2} GiB")
    } else {
        format!("{gib:.1} GiB")
    }
}

fn registry(observed: &Observations) -> (Status, String) {
    let Some(access) = &observed.registry else {
        return (
            Status::Unknown,
            "no registry is named for wrapped images: give the one Tenir pushes them to, and \
             the Secret that pushes there (--registry, --push-secret)"
                .to_owned(),
        );
    };
    let missing: Vec<&NamedObject> = access
        .secrets
        .iter()
        .filter(|s| matches!(s.found, Ok(false)))
        .collect();
    if let Some(first) = missing.first() {
        let names: Vec<&str> = missing.iter().map(|s| s.name.as_str()).collect();
        return (
            Status::NotMet,
            format!(
                "{} not in {}: make {} there, of type kubernetes.io/dockerconfigjson, with \
                 the rights you choose on {}",
                match names[..] {
                    [one] => format!("the Secret {one} is"),
                    _ => format!("the Secrets {} are", names.join(", ")),
                },
                first.namespace,
                if names.len() == 1 { "it" } else { "them" },
                access.registry
            ),
        );
    }
    if let Some(unread) = access.secrets.iter().find_map(|s| s.found.as_ref().err()) {
        return (
            Status::Unknown,
            format!("whether the registry's Secrets are there could not be read: {unread}"),
        );
    }
    let secrets: Vec<&str> = access.secrets.iter().map(|s| s.name.as_str()).collect();
    let named = match (&secrets[..], access.secrets.first()) {
        ([], _) | (_, None) => String::new(),
        ([one], Some(s)) => format!(", and the Secret {one} is in {}", s.namespace),
        (_, Some(s)) => format!(
            ", and the Secrets {} are in {}",
            secrets.join(", "),
            s.namespace
        ),
    };
    let answer = match &access.anonymous_pull {
        Some(Ok(true)) => "; it serves pulls without a sign-in".to_owned(),
        Some(Ok(false)) => "; it asks for a sign-in, which the Secrets give".to_owned(),
        Some(Err(why)) => {
            format!("; it did not answer from here ({why}), which says nothing of the cluster")
        }
        None => String::new(),
    };
    if secrets.is_empty() {
        return (
            Status::Unknown,
            format!(
                "wrapped images go to {}, and no Secret is named to push there{answer}",
                access.registry
            ),
        );
    }
    (
        Status::Met,
        format!("wrapped images go to {}{named}{answer}", access.registry),
    )
}

fn snapshot_storage(observed: &Observations) -> (Status, String) {
    let Some(seen) = &observed.snapshot_storage else {
        return (
            Status::Unknown,
            "nothing is given for snapshots: give Agent Substrate's storage settings, \
             storage.snapshotLocation at least (--snapshot-setting), and the Secret its \
             object-store plugin reads, if any (--snapshot-secret), or a charter that \
             names them (--charter)"
                .to_owned(),
        );
    };
    let Some(location) = &seen.location else {
        return (
            Status::NotMet,
            "storage.snapshotLocation is not given: Agent Substrate keeps snapshots under it, \
             such as <scheme>://<bucket>/"
                .to_owned(),
        );
    };
    let Some(NamedObject {
        name,
        namespace,
        found,
    }) = &seen.object
    else {
        return (
            Status::Met,
            format!("snapshots go under {location}, with no Secret named"),
        );
    };
    match found {
        Ok(true) => (
            Status::Met,
            format!("snapshots go under {location}, and the Secret {name} is in {namespace}"),
        ),
        Ok(false) => (
            Status::NotMet,
            format!(
                "the Secret {name} is not in {namespace}: make it there with the keys the \
                 object-store plugin reads"
            ),
        ),
        Err(why) => (
            Status::Unknown,
            format!("whether the Secret {name} is in {namespace} is not known: {why}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use tenir_record::values::Quantity;

    use super::*;

    fn quantity(text: &str) -> Quantity {
        Quantity::parse(text).expect(text)
    }

    fn version(text: &str) -> MinorVersion {
        MinorVersion::parse(text).expect(text)
    }

    fn kernel_version(text: &str) -> KernelVersion {
        KernelVersion::parse(text).expect(text)
    }

    fn node(name: &str, architecture: &str, kernel: &str) -> Node {
        Node {
            name: name.to_owned(),
            architecture: architecture.to_owned(),
            kernel: kernel.to_owned(),
        }
    }

    fn status(check: Check, observed: &Observations) -> (Status, String) {
        judge(&check, None, observed)
    }

    /// A volume that the pack's parameters set, as Agent Substrate's.
    fn claim(size: &str, storage_class: Option<&str>) -> Claim {
        Claim {
            size: size.to_owned(),
            storage_class: storage_class.map(str::to_owned),
            from_parameters: true,
        }
    }

    /// A volume of a fixed size, as AX's.
    fn fixed(size: &str) -> Claim {
        Claim {
            size: size.to_owned(),
            storage_class: None,
            from_parameters: false,
        }
    }

    fn server(minor: u32) -> Option<ServerVersion> {
        Some(ServerVersion {
            major: 1,
            minor,
            git_version: format!("v1.{minor}.0"),
        })
    }

    #[test]
    fn kubernetes_within_older_newer_and_unread() {
        let check = || Check::Kubernetes {
            min: version("1.36"),
            max: version("1.37"),
        };
        let at = |minor| Observations {
            kubernetes: server(minor),
            ..Observations::default()
        };
        assert_eq!(status(check(), &at(37)).0, Status::Met);
        assert_eq!(
            status(check(), &at(35)),
            (
                Status::NotMet,
                "Kubernetes v1.35.0 is older than 1.36 to 1.37".to_owned()
            )
        );
        assert_eq!(status(check(), &at(38)).0, Status::Unknown);
        assert_eq!(status(check(), &Observations::default()).0, Status::Unknown);
    }

    #[test]
    fn server_version_takes_a_vendor_suffix() {
        let parsed = ServerVersion::parse("1", "36+", "v1.36.4-vendor.1").expect("parsed");
        assert_eq!((parsed.major, parsed.minor), (1, 36));
        assert!(ServerVersion::parse("1", "x", "").is_none());
    }

    #[test]
    fn api_resources_served_missing_and_unread() {
        let check = || Check::ApiResources {
            group: "certificates.k8s.io".to_owned(),
            resources: vec![
                "clustertrustbundles".to_owned(),
                "podcertificaterequests".to_owned(),
            ],
        };
        let serving = |resources: &[&str]| Observations {
            api_resources: Some(BTreeMap::from([(
                "certificates.k8s.io".to_owned(),
                resources.iter().map(|r| (*r).to_owned()).collect(),
            )])),
            ..Observations::default()
        };
        assert_eq!(
            status(
                check(),
                &serving(&[
                    "certificatesigningrequests",
                    "clustertrustbundles",
                    "podcertificaterequests"
                ])
            )
            .0,
            Status::Met
        );
        assert_eq!(
            status(check(), &serving(&["certificatesigningrequests"])),
            (
                Status::NotMet,
                "certificates.k8s.io does not serve clustertrustbundles or podcertificaterequests"
                    .to_owned()
            )
        );
        assert_eq!(status(check(), &Observations::default()).0, Status::Unknown);
    }

    #[test]
    fn a_feature_gate_is_always_unknown() {
        let found = status(
            Check::FeatureGates(vec!["ClusterTrustBundleProjection".to_owned()]),
            &Observations::default(),
        );
        assert_eq!(
            found,
            (
                Status::Unknown,
                "the API does not show feature gates: check that ClusterTrustBundleProjection is on".to_owned()
            )
        );
    }

    #[test]
    fn memory_pressure_is_always_unknown_and_says_where_to_look() {
        // Nothing preflight reads shows it, whatever the nodes run.
        let (found, why) = status(Check::MemoryPressure, &Observations::default());
        assert_eq!(found, Status::Unknown);
        assert!(why.contains("/proc/pressure/memory"), "{why}");
        assert!(why.contains("killed for memory"), "{why}");
    }

    #[test]
    fn node_architecture_one_allowed_mixed_and_other() {
        let check = || Check::NodeArchitecture(vec![Architecture::Amd64, Architecture::Arm64]);
        let with = |nodes: Vec<Node>| Observations {
            nodes: Some(nodes),
            ..Observations::default()
        };
        assert_eq!(
            status(
                check(),
                &with(vec![
                    node("a", "arm64", "7.0.12"),
                    node("b", "arm64", "7.0.12")
                ])
            ),
            (Status::Met, "every node is arm64".to_owned())
        );
        assert_eq!(
            status(
                check(),
                &with(vec![node("a", "amd64", "6.8"), node("b", "arm64", "6.8")])
            ),
            (
                Status::NotMet,
                "the nodes mix amd64 and arm64: this release runs on one architecture".to_owned()
            )
        );
        assert_eq!(
            status(check(), &with(vec![node("a", "s390x", "6.8")])).0,
            Status::NotMet
        );
        assert_eq!(status(check(), &Observations::default()).0, Status::Unknown);
    }

    #[test]
    fn kernel_new_enough_backported_old_vendor_and_unreadable() {
        let check = || Check::Kernel {
            min: kernel_version("6.7"),
            backports: vec![kernel_version("6.6.23")],
        };
        let with = |kernels: &[&str]| Observations {
            nodes: Some(
                kernels
                    .iter()
                    .enumerate()
                    .map(|(i, k)| node(&format!("n{i}"), "arm64", k))
                    .collect(),
            ),
            ..Observations::default()
        };
        assert_eq!(
            status(check(), &with(&["7.0.12-linuxkit", "6.7.1"])).0,
            Status::Met
        );
        assert_eq!(
            status(check(), &with(&["6.6.23"])).0,
            Status::Met,
            "the 6.6 backport"
        );
        assert_eq!(
            status(check(), &with(&["6.6.22"])),
            (
                Status::NotMet,
                "kernel older than 6.7 (or 6.6.23 in the 6.6 series) on n0 (6.6.22)".to_owned()
            )
        );
        assert_eq!(
            status(check(), &with(&["5.15.0-1050-vendor"])),
            (
                Status::Unknown,
                "vendor kernel older than 6.7 (or 6.6.23 in the 6.6 series) on n0 (5.15.0-1050-vendor): it may carry the backport, which the API does not show"
                    .to_owned()
            )
        );
        assert_eq!(status(check(), &with(&["linux"])).0, Status::Unknown);
        assert_eq!(
            status(check(), &with(&["6.1.0", "6.1.112+"])).0,
            Status::NotMet,
            "a mainline node decides"
        );
        assert_eq!(status(check(), &Observations::default()).0, Status::Unknown);
    }

    #[test]
    fn default_storage_class_present_absent_and_unread() {
        let with = |classes: &[(&str, bool)]| Observations {
            storage_classes: Some(
                classes
                    .iter()
                    .map(|(name, default)| StorageClass {
                        name: (*name).to_owned(),
                        provisioner: "example.csi/disk".to_owned(),
                        default: *default,
                    })
                    .collect(),
            ),
            ..Observations::default()
        };
        assert_eq!(
            status(
                Check::DefaultStorageClass,
                &with(&[("standard", true), ("fast", false)])
            ),
            (
                Status::Met,
                "standard is the default StorageClass".to_owned()
            )
        );
        assert_eq!(
            status(Check::DefaultStorageClass, &with(&[("fast", false)])).0,
            Status::NotMet
        );
        assert_eq!(
            status(Check::DefaultStorageClass, &Observations::default()).0,
            Status::Unknown
        );
    }

    #[test]
    fn a_default_storage_class_says_what_is_claimed_from_which_class_and_about_the_quota() {
        let observed = Observations {
            storage_classes: Some(vec![
                StorageClass {
                    name: "premium-rwo".into(),
                    provisioner: "pd.csi.storage.gke.io".into(),
                    default: true,
                },
                StorageClass {
                    name: "budget-ssd".into(),
                    provisioner: "pd.csi.storage.gke.io".into(),
                    default: false,
                },
            ]),
            ..Observations::default()
        };
        let (status, why) = judge(
            &Check::DefaultStorageClass,
            Some(&claim("500Gi", None)),
            &observed,
        );
        // Met, as with no size: nothing here asks the cloud about its quota.
        assert_eq!(status, Status::Met);
        for words in [
            "premium-rwo is the default StorageClass",
            "A volume of 500Gi will be claimed from premium-rwo (provisioner pd.csi.storage.gke.io)",
            "disk quota must allow 500Gi",
            "claim a smaller volume with --database-volume-size",
            "claim it from a StorageClass of a cheaper kind with --database-storage-class",
            "make a StorageClass of a cheaper kind the default",
            "a higher quota",
        ] {
            assert!(why.contains(words), "{words:?} is not in {why:?}");
        }
        assert!(!why.contains("budget-ssd"), "{why}");
        // A fixed size has no smaller volume to claim, and no flag sets it.
        let (status, why_fixed) =
            judge(&Check::DefaultStorageClass, Some(&fixed("10Gi")), &observed);
        assert_eq!(status, Status::Met);
        assert!(
            why_fixed.ends_with(
                "disk quota must allow 10Gi, or the volume is never made and the install fails. \
                 If it does not, make a StorageClass of a cheaper kind the default, or ask for a \
                 higher quota"
            ),
            "{why_fixed}"
        );
        assert!(!why_fixed.contains("smaller"), "{why_fixed}");
        assert!(!why_fixed.contains("--database"), "{why_fixed}");
        // Without a size, the words are the short ones.
        let (_, short) = judge(&Check::DefaultStorageClass, None, &observed);
        assert_eq!(short, "premium-rwo is the default StorageClass");
        // Another size is the one told.
        let (_, smaller) = judge(
            &Check::DefaultStorageClass,
            Some(&claim("100Gi", None)),
            &observed,
        );
        assert!(
            smaller.contains("A volume of 100Gi will be claimed from premium-rwo"),
            "{smaller}"
        );
        assert!(smaller.contains("must allow 100Gi"), "{smaller}");
    }

    /// A volume claimed from a class it names needs that class, and no
    /// default.
    #[test]
    fn a_named_storage_class_is_the_one_judged() {
        let observed = Observations {
            storage_classes: Some(vec![StorageClass {
                name: "budget-ssd".into(),
                provisioner: "pd.csi.storage.gke.io".into(),
                default: false,
            }]),
            ..Observations::default()
        };
        let judged = |class| {
            judge(
                &Check::DefaultStorageClass,
                Some(&claim("100Gi", Some(class))),
                &observed,
            )
        };
        let (status, why) = judged("budget-ssd");
        assert_eq!(status, Status::Met, "{why}");
        for words in [
            "A volume of 100Gi will be claimed from budget-ssd (provisioner pd.csi.storage.gke.io)",
            "disk quota must allow 100Gi",
            "claim a smaller volume with --database-volume-size",
            "name a StorageClass of a cheaper kind with --database-storage-class",
        ] {
            assert!(why.contains(words), "{words:?} is not in {why:?}");
        }
        assert_eq!(
            judged("premium-rwo"),
            (
                Status::NotMet,
                "a volume of 100Gi is to be claimed from the StorageClass premium-rwo, which the cluster does not have".to_owned()
            )
        );
        assert_eq!(
            judge(
                &Check::DefaultStorageClass,
                Some(&claim("100Gi", Some("budget-ssd"))),
                &Observations::default()
            )
            .0,
            Status::Unknown
        );
    }

    #[test]
    fn room_enough_short_and_unread() {
        let check = || Check::Room {
            cpu: quantity("1810m"),
            memory: quantity("2626Mi"),
            largest_pod: None,
        };
        let with = |cpu_free: u128, memory_free_mib: u128| Observations {
            capacity: Some(Capacity {
                allocatable_cpu_millis: 12_000,
                allocatable_memory_bytes: 8 << 30,
                requested_cpu_millis: 12_000 - cpu_free,
                requested_memory_bytes: (8 << 30) - (memory_free_mib << 20),
                taking_pods: 1,
                held_back: Vec::new(),
            }),
            ..Observations::default()
        };
        assert_eq!(
            status(check(), &with(10_190, 5_000)),
            (
                Status::Met,
                "10190m CPU and 4.9 GiB are free, it needs 1810m CPU and 2.6 GiB".to_owned()
            )
        );
        assert_eq!(
            status(check(), &with(1_000, 5_000)).0,
            Status::NotMet,
            "too little CPU"
        );
        assert_eq!(
            status(check(), &with(4_000, 1_024)).0,
            Status::NotMet,
            "too little memory"
        );
        assert_eq!(status(check(), &Observations::default()).0, Status::Unknown);
    }

    /// A node that Kubernetes has not opened to pods yet, as right after
    /// `kind create cluster`, is no room at all, and the words say why, not
    /// that the cluster is too small.
    #[test]
    fn room_names_the_nodes_that_take_no_pods_and_why() {
        let check = || Check::Room {
            cpu: quantity("1810m"),
            memory: quantity("2626Mi"),
            largest_pod: None,
        };
        let not_ready = HeldBack {
            node: "room-control-plane".into(),
            cordoned: false,
            taints: vec!["node.kubernetes.io/not-ready:NoSchedule".into()],
        };
        let with = |taking_pods: usize, held_back: Vec<HeldBack>| Observations {
            capacity: Some(Capacity {
                allocatable_cpu_millis: if taking_pods == 0 { 0 } else { 1_000 },
                allocatable_memory_bytes: if taking_pods == 0 { 0 } else { 1 << 30 },
                requested_cpu_millis: 0,
                requested_memory_bytes: 0,
                taking_pods,
                held_back,
            }),
            ..Observations::default()
        };
        assert_eq!(
            status(check(), &with(0, vec![not_ready])),
            (
                Status::NotMet,
                "no node can take pods: room-control-plane has the taint \
                 node.kubernetes.io/not-ready:NoSchedule; it needs 1810m CPU and 2.6 GiB"
                    .to_owned()
            )
        );
        let cordoned = HeldBack {
            node: "worker-2".into(),
            cordoned: true,
            taints: vec!["dedicated=gpu:NoExecute".into()],
        };
        assert_eq!(
            status(check(), &with(1, vec![cordoned])),
            (
                Status::NotMet,
                "only 1 CPU and 1.0 GiB are free, it needs 1810m CPU and 2.6 GiB; not counted: \
                 worker-2 is cordoned and has the taint dedicated=gpu:NoExecute"
                    .to_owned()
            )
        );
        assert_eq!(
            status(check(), &with(0, Vec::new())).1,
            "no node can take pods; it needs 1810m CPU and 2.6 GiB",
            "a cluster with no node"
        );
    }

    const ROOMS: &str =
        "Tenir, docs/reference/upstream.md, Agent Substrate's requests as Tenir installs it";

    fn pack(name: &str, requires: &str) -> Pack {
        tenir_record::from_yaml(&format!(
            "kind: Pack\nname: {name}\npin: {{ release: v1.0.1 }}\n{requires}"
        ))
        .expect("a valid pack")
    }

    fn room_of(cpu: &str, memory: &str, source: &str) -> String {
        format!(
            "  - {{ id: room, source: {source:?}, check: {{ room: {{ cpu: {cpu}, memory: {memory} }} }} }}\n"
        )
    }

    /// The release's packs, with their rooms as the packs in packs/ have
    /// them, Argo CD's none, and one requirement besides.
    fn release() -> Vec<Pack> {
        vec![
            pack(
                "agent-substrate",
                &format!(
                    "requires:\n{}  - {{ id: kernel, source: imagecache, check: {{ kernel: {{ min: \"6.7\" }} }} }}\n",
                    room_of("2310m", "1824Mi", ROOMS)
                ),
            ),
            pack("argo-cd", ""),
            pack(
                "ax",
                &format!("requires:\n{}", room_of("200m", "384Mi", ROOMS)),
            ),
            pack(
                "tenir",
                &format!("requires:\n{}", room_of("190m", "576Mi", ROOMS)),
            ),
        ]
    }

    /// A cluster of 16 CPUs and 32 GiB with this much of each free.
    fn free(cpu_millis: u128, memory_mib: u128) -> Observations {
        Observations {
            capacity: Some(Capacity {
                allocatable_cpu_millis: 16_000,
                allocatable_memory_bytes: 32 << 30,
                requested_cpu_millis: 16_000 - cpu_millis,
                requested_memory_bytes: (32 << 30) - (memory_mib << 20),
                taking_pods: 3,
                held_back: Vec::new(),
            }),
            ..Observations::default()
        }
    }

    /// The worker pool of `tenir onboard`'s charter: three workers of 750m
    /// and 1Gi.
    fn onboard_pool() -> PoolSize {
        let share = |cpu: &str, memory: &str| tenir_record::charter::Allocation {
            cpu: quantity(cpu),
            memory: quantity(memory),
            at_once: 1,
            expires_after: None,
            sessions: None,
        };
        crate::sizing::charter_pool([&share("1", "1Gi")], Some(&share("500m", "512Mi")))
    }

    /// The platform's room adds up every pack's and the worker pool's: 4950m
    /// and about 5.7 GiB with `tenir onboard`'s charter. A cluster with 4 CPUs
    /// free had room for Agent Substrate alone, and not for the platform.
    #[test]
    fn the_platform_s_room_on_an_ample_and_a_short_cluster() {
        let packs = release();
        let pool = onboard_pool();
        let ample = platform_room(&packs, &[], Some(&pool), &free(12_000, 16 << 10));
        assert_eq!(
            (
                ample.pack.as_str(),
                ample.id.as_str(),
                ample.source.as_str()
            ),
            ("platform", "room", ROOMS)
        );
        assert_eq!(
            (ample.status, ample.reason.as_str()),
            (
                Status::Met,
                "12 CPU and 16.0 GiB are free, the platform needs 4950m CPU and 5.7 GiB: \
                 2310m CPU and 1.8 GiB for agent-substrate, 200m CPU and 384 MiB for ax, \
                 190m CPU and 576 MiB for tenir, and 2250m CPU and 3.0 GiB for the worker pool, \
                 3 workers of 750m CPU and 1.0 GiB, as the charter's allocations size it"
            )
        );

        let short = free(4_000, 16 << 10);
        let judged = platform_room(&packs, &[], Some(&pool), &short);
        assert_eq!(judged.status, Status::NotMet, "{}", judged.reason);
        assert!(
            judged
                .reason
                .starts_with("only 4 CPU and 16.0 GiB are free, the platform needs 4950m CPU"),
            "{}",
            judged.reason
        );
        let alone = Check::Room {
            cpu: quantity("2310m"),
            memory: quantity("1824Mi"),
            largest_pod: None,
        };
        assert_eq!(
            status(alone, &short).0,
            Status::Met,
            "Agent Substrate alone fits"
        );

        let memory_short = platform_room(&packs, &[], Some(&pool), &free(12_000, 4 << 10));
        assert_eq!(memory_short.status, Status::NotMet, "too little memory");

        let unread = platform_room(&packs, &[], Some(&pool), &Observations::default());
        assert_eq!(unread.status, Status::Unknown);
        assert!(
            unread.reason.contains("the platform needs 4950m CPU"),
            "{}",
            unread.reason
        );
    }

    /// Without a charter the worker pool is counted at its least, and the
    /// reason says that the allocations add more.
    #[test]
    fn without_a_charter_the_pool_is_counted_at_its_least() {
        let judged = platform_room(&release(), &[], None, &free(4_000, 16 << 10));
        assert_eq!(judged.status, Status::Met, "{}", judged.reason);
        for words in [
            "the platform needs 3200m CPU and 3.2 GiB",
            "and 500m CPU and 512 MiB for the worker pool at its least, one worker for AX's canary",
            ". The charter's allocations add a worker for each run they allow at once: give the charter with --charter to count them",
        ] {
            assert!(
                judged.reason.contains(words),
                "{words:?} is not in {:?}",
                judged.reason
            );
        }
        assert_eq!(
            platform_room(&release(), &[], None, &free(3_000, 16 << 10)).status,
            Status::NotMet
        );
    }

    /// The packs already on the cluster are left out: their pods' requests
    /// are among those the nodes hold already, and counting them again
    /// would refuse a cluster where the rest fits.
    #[test]
    fn the_packs_already_there_are_left_out() {
        let packs = release();
        let pool = onboard_pool();
        let observed = free(2_500, 4 << 10);
        let judged = platform_room(&packs, &["agent-substrate", "ax"], Some(&pool), &observed);
        assert_eq!(
            (judged.status, judged.reason.as_str()),
            (
                Status::Met,
                "2500m CPU and 4.0 GiB are free, the platform needs 2440m CPU and 3.6 GiB \
                 besides agent-substrate and ax, which are there already: \
                 190m CPU and 576 MiB for tenir, and 2250m CPU and 3.0 GiB for the worker pool, \
                 3 workers of 750m CPU and 1.0 GiB, as the charter's allocations size it"
            )
        );
        assert_eq!(
            platform_room(&packs, &[], Some(&pool), &observed).status,
            Status::NotMet,
            "counted twice"
        );
        let one = platform_room(&packs, &["ax"], Some(&pool), &observed);
        assert!(
            one.reason
                .contains("besides ax, which is there already: 2310m CPU"),
            "{}",
            one.reason
        );
    }

    /// The platform as it stands when Tenir alone was taken off: each pack's
    /// pods, by pack, in millicores and MiB, and whether others wait.
    fn runs(observed: Observations, parts: &[(&str, u128, u128, bool)]) -> Observations {
        let running = parts
            .iter()
            .map(|(pack, cpu_millis, mib, waiting)| {
                let runs = Running {
                    cpu_millis: *cpu_millis,
                    memory_bytes: mib << 20,
                    waiting: *waiting,
                };
                ((*pack).to_owned(), runs)
            })
            .collect();
        Observations {
            running: Some(running),
            ..observed
        }
    }

    const SUBSTRATE: (&str, u128, u128, bool) = ("agent-substrate", 2310, 1824, false);
    const AX: (&str, u128, u128, bool) = ("ax", 200, 384, false);

    /// Installing Tenir again beside the platform it left: only Tenir's own
    /// pods need room. The workers that run were counted twice, and the
    /// install stopped on a cluster it had room on.
    #[test]
    fn workers_that_run_already_are_not_counted_again() {
        let pool = onboard_pool();
        let stood = [SUBSTRATE, AX, ("worker-pool", 2250, 3072, false)];
        let judged = platform_room(
            &release(),
            &["agent-substrate", "ax"],
            Some(&pool),
            &runs(free(500, 1024), &stood),
        );
        assert_eq!(
            (judged.status, judged.reason.as_str()),
            (
                Status::Met,
                "500m CPU and 1.0 GiB are free, the platform needs 190m CPU and 576 MiB \
                 besides agent-substrate, ax, and the worker pool, which are there already: \
                 190m CPU and 576 MiB for tenir"
            )
        );
        // And with Tenir there too, whose console and Slack are off.
        let mut all = stood.to_vec();
        all.push(("tenir", 100, 256, false));
        let mut packs = release();
        packs.pop();
        packs.push(pack(
            "tenir",
            &format!(
                "requires:\n  - {{ id: room, source: {ROOMS:?}, check: {{ room: {{ cpu: 190m, memory: 576Mi, largestPod: {{ name: tenir-keeper, cpu: 100m, memory: 256Mi }} }} }} }}\n"
            ),
        ));
        let judged = platform_room(&packs, &[], Some(&pool), &runs(free(0, 0), &all));
        assert_eq!(
            (judged.status, judged.reason.as_str()),
            (
                Status::Met,
                "0 CPU and 0 MiB are free, the platform needs no more besides \
                 agent-substrate, ax, tenir, and the worker pool, which are there already"
            )
        );
    }

    /// A pool that must grow, or whose workers must, needs the difference.
    #[test]
    fn a_pool_that_must_grow_needs_the_difference() {
        let pool = onboard_pool();
        let one = [SUBSTRATE, AX, ("worker-pool", 750, 1024, false)];
        let judged = |free: Observations| platform_room(&release(), &[], Some(&pool), &free);
        let short = judged(runs(free(1_600, 4 << 10), &one));
        assert_eq!(short.status, Status::NotMet, "{}", short.reason);
        assert!(
            short.reason.contains(
                "the platform needs 1690m CPU and 2.6 GiB besides agent-substrate and ax, \
                 which are there already: 190m CPU and 576 MiB for tenir, and \
                 1500m CPU and 2.0 GiB more for the worker pool, 3 workers of 750m CPU and 1.0 GiB"
            ),
            "{}",
            short.reason
        );
        assert_eq!(judged(runs(free(1_690, 4 << 10), &one)).status, Status::Met);
    }

    /// Only what has a node is there. A half-installed pack still needs what
    /// did not start, and a pod that waits is no room taken.
    #[test]
    fn a_pack_whose_pods_wait_still_needs_their_room() {
        let half = [("agent-substrate", 300, 768, true), AX];
        let judged = platform_room(
            &release(),
            &["agent-substrate", "ax"],
            None,
            &runs(free(2_000, 8 << 10), &half),
        );
        assert_eq!(judged.status, Status::NotMet, "{}", judged.reason);
        assert!(
            judged
                .reason
                .contains("2010m CPU and 1.0 GiB more for agent-substrate"),
            "{}",
            judged.reason
        );
        // An empty cluster needs all of it, as before.
        let empty = platform_room(&release(), &[], None, &runs(free(12_000, 16 << 10), &[]));
        let before = platform_room(&release(), &[], None, &free(12_000, 16 << 10));
        assert_eq!(empty.reason, before.reason);
    }

    /// A quarter of a GiB shows as it is; anything else to a tenth.
    #[test]
    fn memory_shows_a_quarter_as_it_is() {
        assert_eq!(memory(2304 << 20), "2.25 GiB");
        assert_eq!(memory(3328 << 20), "3.25 GiB");
        assert_eq!(memory(1536 << 20), "1.5 GiB");
        assert_eq!(memory(3 << 30), "3.0 GiB");
        assert_eq!(memory(5856 << 20), "5.7 GiB");
        assert_eq!(memory(768 << 20), "768 MiB");
    }

    /// Each source is named once.
    #[test]
    fn the_platform_s_room_names_each_source_once() {
        let mut packs = release();
        packs.push(pack(
            "other",
            &format!("requires:\n{}", room_of("1", "1Gi", "Other, README.md")),
        ));
        let judged = platform_room(&packs, &[], None, &free(12_000, 16 << 10));
        assert_eq!(judged.source, format!("{ROOMS}. Other, README.md"));
        assert!(
            judged.reason.contains("1 CPU and 1.0 GiB for other"),
            "{}",
            judged.reason
        );
    }

    /// A pack's own findings leave its room to the platform's.
    #[test]
    fn a_pack_s_findings_leave_out_its_room() {
        let packs = release();
        let ids: Vec<String> = evaluate(&packs[0], &Observations::default(), &BTreeMap::new())
            .into_iter()
            .map(|f| f.id.to_string())
            .collect();
        assert_eq!(ids, ["kernel"]);
    }

    #[test]
    fn registry_met_by_its_secrets_and_never_by_its_kind() {
        let secret = |name: &str, found: Result<bool, String>| NamedObject {
            name: name.to_owned(),
            namespace: "tenir-system".to_owned(),
            found,
        };
        let with = |anonymous_pull: Option<Result<bool, String>>, secrets: Vec<NamedObject>| {
            Observations {
                registry: Some(RegistryAccess {
                    registry: "registry.example.com/acme/agents".to_owned(),
                    anonymous_pull,
                    secrets,
                }),
                ..Observations::default()
            }
        };
        assert_eq!(
            status(
                Check::Registry,
                &with(Some(Ok(false)), vec![secret("acme-registry-push", Ok(true))])
            ),
            (
                Status::Met,
                "wrapped images go to registry.example.com/acme/agents, and the Secret acme-registry-push is in tenir-system; it asks for a sign-in, which the Secrets give".to_owned()
            )
        );
        // A registry that does not answer from here is still met: the
        // cluster reaches it, not this machine.
        assert_eq!(
            status(
                Check::Registry,
                &with(
                    Some(Err("connection refused".to_owned())),
                    vec![secret("acme-registry-push", Ok(true))]
                )
            )
            .0,
            Status::Met
        );
        let (missing, why) = status(
            Check::Registry,
            &with(
                None,
                vec![
                    secret("acme-registry-push", Ok(false)),
                    secret("acme-registry-read", Ok(false)),
                ],
            ),
        );
        assert_eq!(missing, Status::NotMet);
        assert!(
            why.starts_with(
                "the Secrets acme-registry-push, acme-registry-read are not in tenir-system"
            ),
            "{why}"
        );
        assert_eq!(
            status(
                Check::Registry,
                &with(
                    None,
                    vec![secret("acme-registry-push", Err("forbidden".to_owned()))]
                )
            )
            .0,
            Status::Unknown
        );
        assert_eq!(
            status(Check::Registry, &with(Some(Ok(true)), vec![])).0,
            Status::Unknown
        );
        assert_eq!(
            status(Check::Registry, &Observations::default()).0,
            Status::Unknown
        );
    }

    #[test]
    fn snapshot_storage_given_missing_unknown_and_unnamed() {
        let with = |location: Option<&str>, found: Option<Result<bool, String>>| Observations {
            snapshot_storage: Some(SnapshotStorageSeen {
                location: location.map(str::to_owned),
                object: found.map(|found| NamedObject {
                    name: "acme-snapshot-keys".to_owned(),
                    namespace: "ate-system".to_owned(),
                    found,
                }),
            }),
            ..Observations::default()
        };
        assert_eq!(
            status(Check::SnapshotStorage, &with(Some("gs://acme/"), None)),
            (
                Status::Met,
                "snapshots go under gs://acme/, with no Secret named".to_owned()
            )
        );
        assert_eq!(
            status(
                Check::SnapshotStorage,
                &with(Some("s3://acme/"), Some(Ok(true)))
            ),
            (
                Status::Met,
                "snapshots go under s3://acme/, and the Secret acme-snapshot-keys is in ate-system"
                    .to_owned()
            )
        );
        let (missing, why) = status(
            Check::SnapshotStorage,
            &with(Some("s3://acme/"), Some(Ok(false))),
        );
        assert_eq!(missing, Status::NotMet);
        assert!(
            why.starts_with("the Secret acme-snapshot-keys is not in ate-system"),
            "{why}"
        );
        let (unknown, why) = status(
            Check::SnapshotStorage,
            &with(
                Some("s3://acme/"),
                Some(Err("secrets is forbidden".to_owned())),
            ),
        );
        assert_eq!(unknown, Status::Unknown);
        assert!(why.ends_with("secrets is forbidden"), "{why}");
        let (no_location, why) = status(Check::SnapshotStorage, &with(None, None));
        assert_eq!(no_location, Status::NotMet);
        assert!(
            why.starts_with("storage.snapshotLocation is not given"),
            "{why}"
        );
        let (unnamed, why) = status(Check::SnapshotStorage, &Observations::default());
        assert_eq!(unnamed, Status::Unknown);
        assert!(why.contains("--snapshot-setting"), "{why}");
    }

    /// The suite's case, `agent-first` on one node of 4 CPUs, of which kind's
    /// own pods request about 950m: Agent Substrate's room alone fits, and
    /// the build that also installs the worker pool of five workers of
    /// 500m and 512Mi, the door and growth's session driver does not.
    /// Argo CD and Tenir run already.
    #[test]
    fn a_plan_s_room_counts_the_pool_as_planned_the_door_and_each_team_s_driver() {
        let packs = release();
        let pool = PoolSize {
            replicas: 5,
            cpu: tenir_record::values::Quantity::parse("500m").unwrap(),
            memory: tenir_record::values::Quantity::parse("512Mi").unwrap(),
            estimated: false,
        };
        let growth = Name::new("growth").unwrap();
        let beside = crate::sizing::agents_parts(true, [&growth]);
        let built: Vec<&Pack> = packs
            .iter()
            .filter(|p| ["agent-substrate", "argo-cd", "tenir"].contains(&p.name.as_str()))
            .collect();
        let judged = |free| {
            planned_room(
                built.iter().copied(),
                &["argo-cd", "tenir"],
                &pool,
                &beside,
                &free,
            )
        };
        let short = judged(free(3_050, 8 << 10));
        assert_eq!(short.status, Status::NotMet);
        assert_eq!(
            short.reason,
            "only 3050m CPU and 8.0 GiB are free, the platform needs 5230m CPU and 4.8 GiB \
             besides tenir, which is there already: 2310m CPU and 1.8 GiB for agent-substrate, \
             2500m CPU and 2.5 GiB for the worker pool, 5 workers of 500m CPU and 512 MiB, as \
             the plan sizes it, 220m CPU and 320 MiB for the door, 2 pods of 110m and 160Mi, \
             and 200m CPU and 256 MiB for the session driver of team growth, 2 pods of 100m \
             and 128Mi"
        );
        assert_eq!(judged(free(5_230, 8 << 10)).status, Status::Met);
        // No team with an agent: the door alone, when it is in the build,
        // and nothing without it.
        let door = crate::sizing::agents_parts(true, []);
        assert_eq!(
            door.iter().map(|p| p.cpu_millis).collect::<Vec<_>>(),
            [220],
            "{door:?}"
        );
        assert!(crate::sizing::agents_parts(false, []).is_empty());
    }
}
