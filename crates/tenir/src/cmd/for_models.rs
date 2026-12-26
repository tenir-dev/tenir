// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A cluster for models, as `tenir onboard --for models` and `tenir init
//! --for models` set it up: the charter's `gpus` from the cluster's nodes or
//! from the flags, the first team's share of them, where the models' files
//! go, and a first model that fits. Nothing of tasks is in such a charter.
//!
//! Whether this build serves models is asked at one place, [`open`], before
//! anything is read or changed.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};
use tenir_cluster::collect::Collection;
use tenir_record::Name;
use tenir_record::charter::{Charter, GpuType};
use tenir_record::values::{Quantity, StorageClassName};

use super::preflight::gpus::found::{self, Now, OnNodes, Silent, There, Type};
use super::preflight::gpus::{gpus, labels, reads_memory};
use super::snapshot_storage::shell_word;

/// What a cluster is set up for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Purpose {
    /// Tasks, which Tenir runs in sandboxes.
    #[default]
    Tasks,
    /// Models, which Tenir serves on the cluster's GPUs.
    Models,
}

impl Purpose {
    pub fn is_tasks(&self) -> bool {
        *self == Self::Tasks
    }
}

/// Whether a cluster can be set up for models: once this build serves them, or
/// in a test of this crate, which sets a variable that no release reads. The
/// gate and the keeper go by [`tenir_charter::models::SERVED`] alone.
pub fn served() -> bool {
    tenir_charter::models::SERVED
        || cfg!(debug_assertions) && std::env::var_os("TENIR_TEST_MODELS").is_some()
}

/// Refuses a cluster for models while this build serves none, in one
/// sentence and before anything is read.
pub fn open(purpose: Purpose) -> anyhow::Result<()> {
    if purpose == Purpose::Models && !served() {
        bail!(
            "{} does not serve models yet, so nothing was changed",
            concat!("Tenir ", env!("CARGO_PKG_VERSION"))
        );
    }
    Ok(())
}

/// Why a flag of tasks is refused for a cluster for models, and one of
/// models for a cluster for tasks.
pub const OF_TASKS: &str = "--snapshot-*, --image-credential-provider-* and --database-* are for tasks: leave them out of --for models";
pub const OF_MODELS: &str =
    "--gpu-*, --gpus-per-node, --cpu-per-gpu and --memory-per-gpu go with --for models";

/// Why the name of a first team is refused on a cluster for models: a longer
/// one is good for tasks alone.
pub fn team_fits(team: &str) -> anyhow::Result<()> {
    let name = Name::new(team).context("--team")?;
    match tenir_record::model::team_problem(&name) {
        Some(why) => bail!("--team {team}: {why}"),
        None => Ok(()),
    }
}

/// `command` with the charter of `cluster`, which is in the record on GitHub
/// and on no disk yet: a file of its name takes it first.
pub fn with_the_charter(record: &str, cluster: &str, command: &str) -> String {
    format!(
        "gh api repos/{record}/contents/charter/{cluster}.yaml -H 'Accept: application/vnd.github.raw' > {cluster}.yaml && {command} --charter {cluster}.yaml"
    )
}

/// `kubectl` as it reaches the cluster that is set up.
pub fn kubectl(kubeconfig: Option<&Path>, context: &str) -> String {
    let kubeconfig = kubeconfig
        .map(|path| format!(" --kubeconfig {}", shell_word(&path.display().to_string())))
        .unwrap_or_default();
    format!("kubectl{kubeconfig} --context {}", shell_word(context))
}

/// A person says these again to correct them, each alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, clap::Args)]
pub struct GpuArgs {
    /// With `--for models`, where no node has a GPU yet: the label of the
    /// nodes that will, such as
    /// `cloud.google.com/gke-accelerator=nvidia-l4`. It goes with the four
    /// flags below, and stands for what the nodes say.
    #[arg(long, global = true, value_name = "KEY=VALUE")]
    pub gpu_nodes: Option<String>,
    /// The memory of one GPU as `nvidia-smi` shows it, never as it is sold,
    /// such as `23034Mi`: with `--gpu-nodes`, or where a node does not report
    /// it. Of several types, name each: `nvidia-l4=23034Mi`.
    #[arg(long, global = true, value_name = "[TYPE=]SIZE")]
    pub gpu_memory: Vec<String>,
    /// With `--gpu-nodes`, how many GPUs one node will have.
    #[arg(long, global = true, value_name = "COUNT")]
    pub gpus_per_node: Option<u32>,
    /// With `--gpu-nodes`, the CPU that goes with each GPU, such as `6`.
    #[arg(long, global = true, value_name = "CPU")]
    pub cpu_per_gpu: Option<String>,
    /// With `--gpu-nodes`, the node's memory that goes with each GPU, such as
    /// `19Gi`.
    #[arg(long, global = true, value_name = "SIZE")]
    pub memory_per_gpu: Option<String>,
}

/// The flags that describe GPU nodes, as an example of one L4 on GKE.
const EXAMPLE: &str = "--gpu-nodes cloud.google.com/gke-accelerator=nvidia-l4 --gpu-memory 23034Mi --gpus-per-node 1 --cpu-per-gpu 6 --memory-per-gpu 19Gi";

/// What a person said of the cluster's GPUs, in flags or at a prompt.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Given {
    /// The one type of GPU, as the person describes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub described: Option<GpuType>,
    /// The memory of a GPU that no node reports, for every such type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<Quantity>,
    /// The same, for one type by its name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub memory_of: BTreeMap<Name, Quantity>,
}

impl Given {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// What is given now, over what was `kept`: a flag that is said again
    /// changes what it says alone.
    pub fn of(args: &GpuArgs, kept: &Self) -> anyhow::Result<Self> {
        let mut given = kept.clone();
        let mut alone = None;
        let mut named = BTreeMap::new();
        for memory in &args.gpu_memory {
            let (name, size) = match memory.split_once('=') {
                Some((name, size)) => (Some(Name::new(name).context("--gpu-memory")?), size),
                None => (None, memory.as_str()),
            };
            let size = size_of(size).context("--gpu-memory")?;
            match name {
                Some(name) => {
                    named.insert(name, size);
                }
                None => alone = Some(size),
            }
        }
        let nodes = args.gpu_nodes.as_deref().map(label).transpose();
        let nodes = nodes.context("--gpu-nodes")?;
        let per_node = args.gpus_per_node.map(some).transpose();
        let per_node = per_node.context("--gpus-per-node")?;
        let cpu = args.cpu_per_gpu.as_deref().map(cpu_of).transpose();
        let cpu = cpu.context("--cpu-per-gpu")?;
        let beside = args.memory_per_gpu.as_deref().map(size_of).transpose();
        let beside = beside.context("--memory-per-gpu")?;
        let old = given.described.take();
        let of_nodes = nodes.is_some() || per_node.is_some() || cpu.is_some() || beside.is_some();
        if old.is_none() && !of_nodes {
            if alone.is_some() {
                given.memory = alone;
                given.memory_of.clear();
            }
            given.memory_of.extend(named);
            return Ok(given);
        }
        let old = old.as_ref();
        let nodes = nodes.or(old.map(|gpu| gpu.nodes.clone()));
        if let Some(nodes) = &nodes {
            let name = name_by(nodes);
            alone = alone.or(named.remove(&name));
            if let Some(other) = named.keys().next() {
                bail!("--gpu-memory {other}=: --gpu-nodes describes one type, {name}");
            }
        }
        let memory = alone.or(old.map(|gpu| gpu.memory.clone()));
        let per_node = per_node.or(old.map(|gpu| gpu.per_node));
        let cpu = cpu.or(old.map(|gpu| gpu.cpu_per_gpu.clone()));
        let beside = beside.or(old.map(|gpu| gpu.memory_per_gpu.clone()));
        let lacks: Vec<String> = [
            ("--gpu-nodes", nodes.is_none()),
            ("--gpu-memory", memory.is_none()),
            ("--gpus-per-node", per_node.is_none()),
            ("--cpu-per-gpu", cpu.is_none()),
            ("--memory-per-gpu", beside.is_none()),
        ]
        .into_iter()
        .filter(|(_, lacks)| *lacks)
        .map(|(flag, _)| flag.to_owned())
        .collect();
        let (Some(nodes), Some(memory), Some(per_node), Some(cpu_per_gpu), Some(memory_per_gpu)) =
            (nodes, memory, per_node, cpu, beside)
        else {
            bail!(
                "nodes with GPUs that are not there yet are described whole: add {}",
                super::preflight::and(&lacks)
            );
        };
        given.described = Some(GpuType {
            nodes,
            memory,
            per_node,
            cpu_per_gpu,
            memory_per_gpu,
        });
        Ok(given)
    }

    fn memory_of(&self, name: &Name) -> Option<Quantity> {
        self.memory_of.get(name).or(self.memory.as_ref()).cloned()
    }

    /// Each memory that was given and is not used, with why.
    fn unused(&self, on_nodes: &OnNodes) -> Vec<String> {
        let (asked, reported) = (&on_nodes.asked, &on_nodes.reported);
        let names: Vec<String> = on_nodes.names.iter().map(ToString::to_string).collect();
        let mut unused = Vec::new();
        if self.memory.is_some() && asked.is_empty() && !reported.is_empty() {
            unused.push(
                "--gpu-memory is not used: the nodes report the memory themselves.".to_owned(),
            );
        }
        for name in self.memory_of.keys().filter(|name| !asked.contains(name)) {
            if let Some(memory) = reported.get(name) {
                unused.push(format!(
                    "--gpu-memory {name}= is not used: its nodes report {memory}."
                ));
            } else if !names.is_empty() && !on_nodes.names.contains(name) {
                unused.push(format!(
                    "--gpu-memory {name}= is not used: the nodes have {}.",
                    super::preflight::and(&names)
                ));
            }
        }
        unused
    }
}

fn label(text: &str) -> anyhow::Result<BTreeMap<String, String>> {
    match text.trim().split_once('=') {
        Some((key, value)) if !key.is_empty() && !value.is_empty() => {
            Ok([(key.to_owned(), value.to_owned())].into())
        }
        _ => bail!("{text:?} is not a node's label, KEY=VALUE"),
    }
}

/// The name of the type whose nodes a person describes by their label.
fn name_by(nodes: &BTreeMap<String, String>) -> Name {
    found::name_of(nodes.values().next().map_or("", String::as_str), &[])
}

/// An amount of memory, with its unit, as the charter takes it or as
/// `nvidia-smi` prints it: `23034 MiB`.
fn size_of(text: &str) -> anyhow::Result<Quantity> {
    let text = text.trim();
    let text = match text.strip_suffix("MiB") {
        Some(count) => format!("{}Mi", count.trim_end()),
        None => text.to_owned(),
    };
    let size = Quantity::parse(&text).map_err(anyhow::Error::msg)?;
    if size < Quantity::parse("1Gi").map_err(anyhow::Error::msg)? {
        bail!("{size} is less than 1Gi: write the unit too, such as 23034Mi");
    }
    Ok(size)
}

fn cpu_of(text: &str) -> anyhow::Result<Quantity> {
    let cpu = Quantity::parse(text.trim()).map_err(anyhow::Error::msg)?;
    if cpu.millis() == 0 || cpu >= Quantity::parse("1k").map_err(anyhow::Error::msg)? {
        bail!("{cpu} is no number of CPUs, such as 6");
    }
    Ok(cpu)
}

fn some(count: u32) -> anyhow::Result<u32> {
    if count == 0 {
        bail!("a node with GPUs has at least 1");
    }
    Ok(count)
}

/// What the charter says of the cluster's GPUs and of the models' files,
/// kept from the step that read them to the one that writes them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Models {
    pub gpus: BTreeMap<Name, GpuType>,
    /// How many of each the first team's models may hold: all that were there,
    /// or one node's where none was.
    #[serde(default)]
    pub share: BTreeMap<Name, u64>,
    /// What the nodes have of each type now; none for a type to come.
    #[serde(default)]
    pub now: BTreeMap<Name, Now>,
    /// Tenir's own pods share the GPU nodes, since no other has room for them.
    #[serde(default)]
    pub crowded: bool,
    /// No node has room for them beside the models' servers.
    #[serde(default)]
    pub no_room: bool,
    /// Why the other GPU nodes take no model now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<String>,
    /// What a person gave that the nodes make useless, a sentence each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unused: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class: Option<StorageClassName>,
    /// What preflight could not check, each with why and how to check it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_checked: Vec<String>,
}

/// What the cluster and the person say together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Settled {
    Ready(Models),
    /// No node has a GPU now, and nobody described the ones that will.
    NoNode,
    /// The nodes of these types do not say how much memory a GPU has; and what
    /// a person gave to no use.
    Silent(Vec<Silent>, Vec<String>),
    /// No GPU node takes a model now, for these reasons.
    Held(Vec<String>),
}

pub(crate) fn settle(seen: &Collection, given: &Given) -> Result<Settled, String> {
    let storage_class = found::shared_class(seen);
    if let Some(gpu) = &given.described {
        let mut models = Models {
            storage_class,
            ..Models::described(gpu)
        };
        models.look(seen)?;
        for (name, now) in &models.now {
            models.share.insert(name.clone(), now.gpus);
        }
        return Ok(Settled::Ready(models));
    }
    let on_nodes = found::on_nodes(seen, |name| given.memory_of(name))?;
    let unused = given.unused(&on_nodes);
    if !on_nodes.silent.is_empty() {
        return Ok(Settled::Silent(on_nodes.silent, unused));
    }
    if on_nodes.types.is_empty() {
        return Ok(if on_nodes.held.is_empty() {
            Settled::NoNode
        } else {
            Settled::Held(on_nodes.held)
        });
    }
    let mut models = Models {
        held: on_nodes.held,
        unused,
        storage_class,
        no_room: true,
        ..Models::default()
    };
    for Type { name, gpu, there } in on_nodes.types {
        models.gpus.insert(name.clone(), gpu);
        if let Some(now) = &there.now {
            models.share.insert(name.clone(), now.gpus);
        }
        models.add(name, there);
    }
    models.crowded = !found::elsewhere(seen)?;
    models.no_room &= models.crowded;
    Ok(Settled::Ready(models))
}

/// What a run waits for: why, and the command that goes on, where there is
/// another than the same again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wait {
    pub why: String,
    pub run: Option<String>,
}

impl std::fmt::Display for Wait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)?;
        match &self.run {
            Some(run) => write!(f, "\n{run}"),
            None => Ok(()),
        }
    }
}

/// What the charter that is written already says of the cluster's GPUs, with
/// what the nodes have of them now.
pub(crate) fn kept(seen: &Collection, written: &Models) -> Result<Settled, String> {
    let mut models = written.clone();
    models.look(seen)?;
    Ok(Settled::Ready(models))
}

impl Settled {
    /// Why the run waits for the person, with what to do; `None` when nothing
    /// is missing. `again` is the command that goes on, and `kubectl` reaches the
    /// cluster.
    pub fn waits(&self, again: &str, kubectl: &str) -> Option<Wait> {
        Some(match self {
            Self::Ready(_) => return None,
            Self::NoNode => Wait {
                why: format!(
                    "{NO_NODE}. Where they come on demand, describe them, such as nodes with one L4 each on GKE:"
                ),
                run: Some(format!("{again} --for models {EXAMPLE}")),
            },
            Self::Silent(silent, unused) => {
                let flags: Vec<String> = silent
                    .iter()
                    .map(|one| match silent.len() {
                        1 => "--gpu-memory <size>".to_owned(),
                        _ => format!("--gpu-memory {}=<size>", one.name),
                    })
                    .collect();
                let mut why: Vec<String> = silent
                    .iter()
                    .map(|one| memory_unknown(one, kubectl))
                    .collect();
                why.extend(unused.iter().cloned());
                why.push("Then give the size that it prints:".to_owned());
                Wait {
                    why: why.join("\n"),
                    run: Some(format!("{again} --for models {}", flags.join(" "))),
                }
            }
            Self::Held(why) => Wait {
                why: why.join(". "),
                run: None,
            },
        })
    }
}

/// What a cluster with no GPU node says of itself.
pub(crate) const NO_NODE: &str = "no node has a GPU now";

/// How to read the memory that a node does not report.
fn memory_unknown(silent: &Silent, kubectl: &str) -> String {
    format!(
        "the node {} does not say how much memory a GPU of type {} has. This starts a pod that reads it, and deletes it:\n{}",
        silent.node,
        silent.name,
        through(kubectl, &reads_memory(&silent.node))
    )
}

/// The same words, with `kubectl` as it reaches the cluster.
pub fn through(kubectl: &str, text: &str) -> String {
    text.replace("kubectl ", &format!("{kubectl} "))
}

/// Asks for what is missing, at a prompt: `ask` shows its text and gives the
/// answer. An answer that does not read is asked again, twice at most.
pub(crate) fn ask(
    settled: &Settled,
    given: &mut Given,
    kubectl: &str,
    ask: &mut dyn FnMut(&str) -> anyhow::Result<String>,
) -> anyhow::Result<()> {
    match settled {
        Settled::Ready(_) | Settled::Held(_) => {}
        Settled::NoNode => {
            given.described = Some(GpuType {
                nodes: answer(
                    ask,
                    "No node has a GPU now, so describe the nodes that will.\nTheir label, such as cloud.google.com/gke-accelerator=nvidia-l4:",
                    label,
                )?,
                memory: answer(
                    ask,
                    "The memory of one GPU as nvidia-smi shows it, such as 23034Mi for an L4:",
                    size_of,
                )?,
                per_node: answer(ask, "How many GPUs a node has, such as 1:", |text| {
                    some(text.trim().parse()?)
                })?,
                cpu_per_gpu: answer(ask, "The CPUs that go with each GPU, such as 6:", cpu_of)?,
                memory_per_gpu: answer(
                    ask,
                    "The node's memory that goes with each GPU, such as 19Gi:",
                    size_of,
                )?,
            });
        }
        Settled::Silent(silent, _) => {
            for one in silent {
                let mut question = format!(
                    "{}\nThe memory of one GPU of type {}, such as 23034Mi:",
                    memory_unknown(one, kubectl),
                    one.name
                );
                question[..1].make_ascii_uppercase();
                let memory = answer(ask, &question, size_of)?;
                given.memory_of.insert(one.name.clone(), memory);
            }
        }
    }
    Ok(())
}

fn answer<T>(
    ask: &mut dyn FnMut(&str) -> anyhow::Result<String>,
    question: &str,
    read: impl Fn(&str) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let mut asked = question.to_owned();
    for _ in 0..2 {
        match read(&ask(&asked)?) {
            Ok(answer) => return Ok(answer),
            Err(why) => {
                let last = question.lines().last().unwrap_or_default();
                asked = format!("{why:#}.\n{last}");
            }
        }
    }
    read(&ask(&asked)?)
}

/// The parts of the charter's template that are of tasks, by their first
/// line and the line after them.
const RUNS: (&str, &str) = ("mayRun:\n", "# What each team's workloads may reach");
const STORES: &str = "# Where Agent Substrate keeps sandbox snapshots";

/// The charter of `tenir init`, for models in place of tasks, with what
/// `models` says of the cluster, and `team`'s share of all the GPUs that are
/// there. Without `models`, or without a team, it holds examples instead.
pub fn charter(
    template: &str,
    models: Option<&Models>,
    team: Option<&str>,
) -> anyhow::Result<String> {
    let changed = "the charter template no longer has the parts that --for models fills";
    let from = template.find(RUNS.0).context(changed)?;
    let to = from + template[from..].find(RUNS.1).context(changed)?;
    let stores = template.find(STORES).context(changed)?;
    let mut out = template[..from].to_owned();
    out.push_str("mayRun:\n  - { type: model, sandbox: none }\n");
    out.push_str(
        "# The cluster's GPUs, by type: the label of their nodes, the memory of one GPU\n\
         # as the node reports it, how many a node has, and the CPU and memory that go\n\
         # with each.\n",
    );
    match models {
        Some(models) => {
            out.push_str("gpus:\n");
            for (name, gpu) in &models.gpus {
                let _ = write!(
                    out,
                    "  {name}:\n    nodes: {{ {} }}\n    memory: {}\n    perNode: {}\n    cpuPerGpu: \"{}\"\n    memoryPerGpu: {}\n",
                    labels(&gpu.nodes),
                    gpu.memory,
                    gpu.per_node,
                    gpu.cpu_per_gpu,
                    gpu.memory_per_gpu
                );
            }
        }
        None => out.push_str(
            "# For example, nodes with one L4 each on GKE:\n\
             # gpus:\n\
             #   nvidia-l4:\n\
             #     nodes: { cloud.google.com/gke-accelerator: nvidia-l4 }\n\
             #     memory: 23034Mi\n\
             #     perNode: 1\n\
             #     cpuPerGpu: \"6\"\n\
             #     memoryPerGpu: 19Gi\n\
             gpus: {}\n",
        ),
    }
    let share = |models: &Models| {
        let each: Vec<String> = models
            .shares()
            .map(|(name, count)| format!("{name}: {count}"))
            .collect();
        each.join(", ")
    };
    out.push_str(
        "# Each team's share: the GPUs that its models may hold at once. cpu, memory and\n\
         # atOnce count for tasks and agents, and for no model: raise them when a team\n\
         # gets tasks.\n",
    );
    match (models, team) {
        (Some(models), Some(team)) => {
            let _ = write!(
                out,
                "allocations:\n  {team}: {{ {NO_TASKS}, gpus: {{ {} }} }}\n",
                share(models)
            );
        }
        (models, _) => {
            let gpus = models.map_or_else(|| "nvidia-l4: 1".to_owned(), share);
            let _ = write!(
                out,
                "# For example:\n# allocations:\n#   growth: {{ {NO_TASKS}, gpus: {{ {gpus} }} }}\nallocations: {{}}\n"
            );
        }
    }
    out.push_str(&template[to..stores]);
    out.push_str(
        "# Where models' files are kept: volumes of a StorageClass that many nodes can\n\
         # mount. Without one, a model's server downloads the model itself, while it holds\n\
         # its GPU. readSecret names the Secret, which you make, for models that ask for\n\
         # a sign-in.\n",
    );
    match models.and_then(|m| m.storage_class.as_ref()) {
        Some(class) => {
            let _ = writeln!(out, "checkpoints: {{ storageClass: {class} }}");
        }
        None => out
            .push_str("# checkpoints: { storageClass: standard-rwx, readSecret: hugging-face }\n"),
    }
    if !out.contains(super::init::MODEL_CLASSES) {
        out = out.replacen(
            super::init::LAST_CLASS,
            &format!("{}{}", super::init::LAST_CLASS, super::init::MODEL_CLASSES),
            1,
        );
    }
    // As the gate reads it: what a person said may still be wrong.
    read(&out)?;
    Ok(out)
}

/// The least that an allocation says of tasks, of which there are none.
const NO_TASKS: &str = "cpu: \"1\", memory: 1Gi, atOnce: 1";

fn read(text: &str) -> anyhow::Result<Charter> {
    tenir_record::parse::from_yaml(text).map_err(|errors| {
        let why: Vec<String> = errors.iter().map(ToString::to_string).collect();
        anyhow::anyhow!("the charter for models: {}", why.join("; "))
    })
}

impl Models {
    /// Of nodes that a person described and that are not there yet.
    pub fn described(gpu: &GpuType) -> Self {
        Self {
            gpus: [(name_by(&gpu.nodes), gpu.clone())].into(),
            ..Self::default()
        }
    }

    /// What the nodes of `seen` have of these types now, in place of what was
    /// read before. What the charter says stays.
    pub fn look(&mut self, seen: &Collection) -> Result<(), String> {
        self.now.clear();
        self.held.clear();
        self.unused.clear();
        self.no_room = true;
        for (name, gpu) in self.gpus.clone() {
            self.add(name, found::there(seen, &gpu)?);
        }
        self.crowded = !found::elsewhere(seen)?;
        self.no_room &= self.crowded;
        Ok(())
    }

    fn add(&mut self, name: Name, there: There) {
        self.held.extend(there.held);
        self.no_room &= !there.hosts;
        if let Some(now) = there.now {
            self.now.insert(name, now);
        }
    }

    /// What the first team gets.
    fn shares(&self) -> impl Iterator<Item = (&Name, u64)> {
        self.gpus.iter().map(|(name, gpu)| {
            let share = self.share.get(name).copied();
            (name, share.unwrap_or_else(|| gpu.per_node.into()))
        })
    }

    /// The charter that preflight judges the cluster by, before the record
    /// has one.
    pub fn judged_by(&self, cluster: &str, team: &str) -> anyhow::Result<Charter> {
        // With no GPU known yet, the rest of the cluster is still judged.
        let known = (!self.gpus.is_empty()).then_some((self, team));
        let args = super::init::Init {
            dir: ".".into(),
            cluster: cluster.to_owned(),
            ops: vec!["ops".to_owned()],
            bot: "tenir[bot]".to_owned(),
            from_preflight: None,
        };
        let files = super::init::files_with_report(&args, None)?;
        let (_, template) = files.first().context("the charter")?;
        let template = template.replacen(
            "  teams: {}\n",
            &format!("  teams: {{ \"{team}\": [ops] }}\n"),
            1,
        );
        read(&charter(
            &template,
            known.map(|(models, _)| models),
            known.map(|(_, team)| team),
        )?)
    }

    /// Each type of GPU, and why other nodes are left out, a sentence each.
    pub fn types(&self) -> Vec<String> {
        // The packs say it, and reading the nodes read them already.
        let room = found::tenirs_room().unwrap_or_default();
        let mut lines = Vec::new();
        for (name, gpu) in &self.gpus {
            let each = u64::from(gpu.per_node);
            let there = match self.now.get(name) {
                Some(now) => {
                    let nodes = format!(
                        "{} node{}",
                        now.nodes,
                        if now.nodes == 1 { "" } else { "s" }
                    );
                    // A person may describe fewer than a node has.
                    let with = if now.nodes == 1 || now.gpus > now.nodes * each {
                        gpus(now.gpus)
                    } else if now.gpus != now.nodes * each {
                        format!("{}, {each} at most on one", gpus(now.gpus))
                    } else {
                        format!("{} each", gpus(each))
                    };
                    let free = match now.free {
                        Some(0) => ", none free now".to_owned(),
                        Some(free) if free < now.gpus => format!(", {free} free now"),
                        _ => String::new(),
                    };
                    format!("{nodes} with {with}{free}")
                }
                None => format!("no node now, {} on each to come", gpus(each)),
            };
            let mut line = format!(
                "{name}: {there}. A GPU has {}, and {} CPU and {} of memory go with it.",
                gpu.memory, gpu.cpu_per_gpu, gpu.memory_per_gpu
            );
            if gpu.memory_per_gpu < found::a_server() {
                let _ = write!(
                    line,
                    " That is tight: Tenir counts on {} for a model's server.",
                    found::a_server()
                );
                if self.crowded && !self.no_room {
                    let _ = write!(
                        line,
                        " A node without a GPU that has {room} would take Tenir's own pods off these."
                    );
                }
            }
            lines.push(line);
        }
        lines.extend(self.no_room_said());
        if !self.held.is_empty() {
            lines.push(format!("Left out: {}.", self.held.join("; ")));
        }
        lines.extend(self.unused.iter().cloned());
        lines
    }

    /// Where no node has room for what proves a model, that and what to add.
    fn no_room_said(&self) -> Option<String> {
        let room = found::tenirs_room().unwrap_or_default();
        self.no_room.then(|| format!(
            "No node has room for Tenir's own pods, and the one that proves a model waits while the model holds its GPU: add a node without a GPU that has {room}."
        ))
    }

    /// What onboarding says of them before it writes the charter.
    pub fn told(&self, team: &str) -> Vec<String> {
        let mut lines = self.types();
        lines.push(format!(
            "Team {team}'s models may hold {}. To change that later: allocations.{team}.gpus in the charter.",
            self.share()
        ));
        lines.push(match &self.storage_class {
            Some(class) => format!("Models' files go into volumes of the StorageClass {class}: checkpoints.storageClass in the charter."),
            None => "Tenir knows no StorageClass here whose volumes many nodes can mount, so a model's server downloads the model itself, while it holds its GPU. To name one later: checkpoints.storageClass in the charter.".to_owned(),
        });
        lines
    }

    /// `2 GPUs of nvidia-l4`.
    fn share(&self) -> String {
        let each: Vec<String> = self
            .shares()
            .map(|(name, count)| format!("{} of {name}", gpus(count)))
            .collect();
        super::preflight::and(&each)
    }

    /// The largest model that Tenir names which one GPU here holds with room,
    /// and the type of GPU that it gets once it is declared: of those that
    /// hold it, the one with the least memory. `None` where none fits.
    fn first_model(&self) -> Option<(&'static str, &Name)> {
        FIRST.iter().find_map(|(model, gib)| {
            let holds = |gpu: &GpuType| gpu.memory.millis() / 1000 >= u128::from(*gib) << 30;
            let types = self.gpus.iter().filter(|(_, gpu)| holds(gpu));
            let (name, _) = types.min_by_key(|(_, gpu)| gpu.memory.millis())?;
            Some((*model, name))
        })
    }

    /// The line that declares a first model.
    pub fn declare(&self, team: &str, flag: &str) -> String {
        let model = self
            .first_model()
            .map_or("<owner>/<model>", |(model, _)| model);
        format!("tenir declare --model hf://{model} --team {team}{flag}")
    }

    /// The last words of an onboarding for models: what is ready, what was
    /// not checked and how to check it, the next line to run, and who acts
    /// after it. `preflight` checks the cluster by the record's charter.
    pub fn end(&self, cluster: &str, team: &str, flag: &str, preflight: &str) -> String {
        let mut out = format!(
            "Ready: Tenir runs on {cluster}, and team {team}'s models may hold {}.\n",
            self.share()
        );
        if let Some(line) = self.no_room_said() {
            let _ = writeln!(out, "{line}");
        }
        if !self.not_checked.is_empty() {
            out.push_str("Not checked, so check each yourself:\n");
            for one in &self.not_checked {
                let _ = writeln!(out, "  - {one}");
            }
            let _ = writeln!(out, "To judge the cluster again:\n  {preflight}");
        }
        let which = match self.first_model() {
            Some((_, gpu)) => format!("an open one that fits one {gpu}"),
            None => "one that fits your GPUs".to_owned(),
        };
        let _ = write!(
            out,
            "Next, declare a model, such as {which}:\n  {}\nIt gets a card on its pull request. Team {team} says there who calls it and how much, and accepts it. Ops then approves the pull request that builds what models run on.\nA model that asks for a sign-in needs checkpoints.readSecret in the charter first.\n",
            self.declare(team, flag)
        );
        out
    }
}

/// Open models, the largest first, with the least memory of one GPU, in GiB,
/// that holds each with room to work in, for a request of 8,000 tokens and an
/// answer of 1,000. The test judges each as Tenir chooses the GPUs of a
/// declared one.
const FIRST: [(&str, u64); 3] = [
    ("Qwen/Qwen3.6-27B-FP8", 37),
    ("Qwen/Qwen2.5-7B-Instruct", 21),
    ("Qwen/Qwen3-1.7B", 10),
];

#[cfg(test)]
mod tests;
