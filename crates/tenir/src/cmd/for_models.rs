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

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};
use tenir_cluster::collect::Collection;
use tenir_record::Name;
use tenir_record::charter::{Charter, GpuType};
use tenir_record::values::{Quantity, StorageClassName};

use super::preflight::gpus::found::{self, Silent};
use super::preflight::gpus::{gpus, labels};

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

/// Refuses a cluster for models while this build serves none, in one
/// sentence and before anything is read.
pub fn open(purpose: Purpose) -> anyhow::Result<()> {
    if purpose == Purpose::Models && !tenir_charter::models::SERVED {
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

/// What a person says of GPUs that the cluster cannot.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct GpuArgs {
    /// With `--for models`, where no node has a GPU yet: the label of the
    /// nodes that will, such as
    /// `cloud.google.com/gke-accelerator=nvidia-l4`. It goes with the four
    /// flags below, and stands for what the nodes say.
    #[arg(
        long,
        global = true,
        value_name = "KEY=VALUE",
        requires_all = ["gpu_memory", "gpus_per_node", "cpu_per_gpu", "memory_per_gpu"]
    )]
    pub gpu_nodes: Option<String>,
    /// The memory of one GPU as `nvidia-smi` shows it, never as it is sold,
    /// such as `23034Mi`: with `--gpu-nodes`, or where a node does not report
    /// it. Of several types, name each: `nvidia-l4=23034Mi`.
    #[arg(long, global = true, value_name = "[TYPE=]SIZE")]
    pub gpu_memory: Vec<String>,
    /// With `--gpu-nodes`, how many GPUs one node will have.
    #[arg(long, global = true, value_name = "COUNT", requires = "gpu_nodes")]
    pub gpus_per_node: Option<u32>,
    /// With `--gpu-nodes`, the CPU that goes with each GPU, such as `6`.
    #[arg(long, global = true, value_name = "CPU", requires = "gpu_nodes")]
    pub cpu_per_gpu: Option<String>,
    /// With `--gpu-nodes`, the node's memory that goes with each GPU, such as
    /// `19Gi`.
    #[arg(long, global = true, value_name = "SIZE", requires = "gpu_nodes")]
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

    pub fn of(args: &GpuArgs) -> anyhow::Result<Self> {
        let mut given = Self::default();
        for memory in &args.gpu_memory {
            let (name, size) = match memory.split_once('=') {
                Some((name, size)) => (Some(Name::new(name).context("--gpu-memory")?), size),
                None => (None, memory.as_str()),
            };
            let size = size_of(size).context("--gpu-memory")?;
            match name {
                Some(name) => {
                    given.memory_of.insert(name, size);
                }
                None => given.memory = Some(size),
            }
        }
        let (Some(nodes), Some(per_node), Some(cpu), Some(memory)) = (
            &args.gpu_nodes,
            args.gpus_per_node,
            &args.cpu_per_gpu,
            &args.memory_per_gpu,
        ) else {
            return Ok(given);
        };
        let Some(size) = given.memory.take() else {
            bail!("--gpu-memory: --gpu-nodes describes one type, so give its memory alone");
        };
        given.described = Some(GpuType {
            nodes: label(nodes).context("--gpu-nodes")?,
            memory: size,
            per_node: some(per_node).context("--gpus-per-node")?,
            cpu_per_gpu: cpu_of(cpu).context("--cpu-per-gpu")?,
            memory_per_gpu: size_of(memory).context("--memory-per-gpu")?,
        });
        Ok(given)
    }

    /// The same, with what was `kept` where these say nothing.
    pub fn or(self, kept: &Self) -> Self {
        if self.is_empty() { kept.clone() } else { self }
    }

    fn memory_of(&self, name: &Name) -> Option<Quantity> {
        self.memory_of.get(name).or(self.memory.as_ref()).cloned()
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

/// An amount of memory, with its unit, as the charter takes it.
fn size_of(text: &str) -> anyhow::Result<Quantity> {
    let size = Quantity::parse(text.trim()).map_err(anyhow::Error::msg)?;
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
    /// How many nodes have each type now, and how many GPUs of it.
    #[serde(default)]
    pub now: BTreeMap<Name, (u64, u64)>,
    /// Why the other GPU nodes take no model now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class: Option<StorageClassName>,
    /// What preflight could not check, each with why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_checked: Vec<String>,
}

/// What the cluster and the person say together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Settled {
    Ready(Models),
    /// No node has a GPU now, and nobody described the ones that will.
    NoNode,
    /// The nodes of these types do not say how much memory a GPU has.
    Silent(Vec<Silent>),
    /// No GPU node takes a model now, for these reasons.
    Held(Vec<String>),
}

pub(crate) fn settle(seen: &Collection, given: &Given) -> Result<Settled, String> {
    let storage_class = found::shared_class(seen);
    if let Some(gpu) = &given.described {
        return Ok(Settled::Ready(Models {
            storage_class,
            ..Models::described(gpu)
        }));
    }
    let on_nodes = found::on_nodes(seen, |name| given.memory_of(name))?;
    if !on_nodes.silent.is_empty() {
        return Ok(Settled::Silent(on_nodes.silent));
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
        storage_class,
        ..Models::default()
    };
    for found in on_nodes.types {
        models
            .now
            .insert(found.name.clone(), (found.nodes, found.gpus));
        models.gpus.insert(found.name, found.gpu);
    }
    Ok(Settled::Ready(models))
}

impl Settled {
    /// Why the run waits for the person, with what to do; `None` when nothing
    /// is missing. `again` is the command that goes on.
    pub fn waits(&self, again: &str, context: &str) -> Option<String> {
        Some(match self {
            Self::Ready(_) => return None,
            Self::NoNode => format!(
                "{NO_NODE}. Where they come on demand, describe them, such as nodes with one L4 each on GKE: {again} --for models {EXAMPLE}"
            ),
            Self::Silent(silent) => {
                let flags: Vec<String> = silent
                    .iter()
                    .map(|one| match silent.len() {
                        1 => "--gpu-memory <size>".to_owned(),
                        _ => format!("--gpu-memory {}=<size>", one.name),
                    })
                    .collect();
                format!(
                    "{}. Then run {again} --for models {}",
                    silent
                        .iter()
                        .map(|one| memory_unknown(one, context))
                        .collect::<Vec<_>>()
                        .join(". "),
                    flags.join(" ")
                )
            }
            Self::Held(why) => why.join(". "),
        })
    }
}

/// What a cluster with no GPU node says of itself.
pub(crate) const NO_NODE: &str = "no node has a GPU now";

/// Where to read the memory that a node does not report.
fn memory_unknown(silent: &Silent, context: &str) -> String {
    format!(
        "the node {} does not say how much memory a GPU of type {} has. nvidia-smi shows it on the node, or in a pod there that has a GPU: kubectl --context {context} -n <namespace> exec <pod> -- nvidia-smi --query-gpu=memory.total --format=csv",
        silent.node,
        silent.name,
        context = super::snapshot_storage::shell_word(context)
    )
}

/// Asks for what is missing, at a prompt: `ask` shows its text and gives the
/// answer. An answer that does not read is asked again, twice at most.
pub(crate) fn ask(
    settled: &Settled,
    given: &mut Given,
    context: &str,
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
        Settled::Silent(silent) => {
            for one in silent {
                let mut question = format!(
                    "{}\nThe memory of one GPU of type {}, such as 23034Mi:",
                    memory_unknown(one, context),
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
         # atOnce count for tasks and agents, and for no model.\n",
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
        let value = gpu.nodes.values().next().map_or("", String::as_str);
        Self {
            gpus: [(found::name_of(value, &[]), gpu.clone())].into(),
            ..Self::default()
        }
    }

    /// What the first team gets: all the GPUs that are there, or one node's
    /// where none is yet.
    fn shares(&self) -> impl Iterator<Item = (&Name, u64)> {
        self.gpus.iter().map(|(name, gpu)| {
            let there = self.now.get(name).map(|(_, gpus)| *gpus);
            (name, there.unwrap_or_else(|| gpu.per_node.into()))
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
        let mut lines = Vec::new();
        for (name, gpu) in &self.gpus {
            let there = match self.now.get(name) {
                Some((nodes, _)) => format!(
                    "{nodes} node{} with {}{}",
                    if *nodes == 1 { "" } else { "s" },
                    gpus(gpu.per_node.into()),
                    if *nodes == 1 { "" } else { " each" }
                ),
                None => format!("no node now, {} on each to come", gpus(gpu.per_node.into())),
            };
            lines.push(format!(
                "{name}: {there}. A GPU has {}, and {} CPU and {} of memory go with it.",
                gpu.memory, gpu.cpu_per_gpu, gpu.memory_per_gpu
            ));
        }
        lines.extend(self.held.iter().map(|why| format!("Left out: {why}.")));
        lines
    }

    /// What onboarding says of them before it writes the charter.
    pub fn told(&self, cluster: &str, team: &str) -> Vec<String> {
        let mut lines = self.types();
        lines.push(format!(
            "Team {team}'s models may hold {}. To change that: allocations.{team}.gpus in charter/{cluster}.yaml.",
            self.share()
        ));
        lines.push(match &self.storage_class {
            Some(class) => format!("Models' files go into volumes of the StorageClass {class}."),
            None => "Tenir knows no StorageClass here whose volumes many nodes can mount, so a model's server downloads the model itself, while it holds its GPU.".to_owned(),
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

    /// The command that declares a first model, on one GPU of the type with
    /// the most memory, and that type; `None` where none that Tenir names
    /// fits.
    fn first_model(&self) -> Option<(&'static str, &Name)> {
        let (name, gpu) = self.gpus.iter().max_by_key(|(_, gpu)| &gpu.memory)?;
        let has = gpu.memory.millis() / 1000;
        FIRST
            .iter()
            .find(|(_, gib)| has >= u128::from(*gib) << 30)
            .map(|(model, _)| (*model, name))
    }

    /// The line that declares a first model.
    pub fn declare(&self, team: &str, flag: &str) -> String {
        let model = self
            .first_model()
            .map_or("<owner>/<model>", |(model, _)| model);
        format!("tenir declare --model hf://{model} --team {team}{flag}")
    }

    /// The last words of an onboarding for models: what is ready, what was
    /// not checked, and the next line to run.
    pub fn end(&self, cluster: &str, team: &str, flag: &str) -> String {
        let mut out = format!(
            "Ready: Tenir runs on {cluster}, and team {team}'s models may hold {}.\n",
            self.share()
        );
        if !self.not_checked.is_empty() {
            out.push_str("Not checked, so check each yourself:\n");
            for one in &self.not_checked {
                let _ = writeln!(out, "  {one}");
            }
        }
        let which = match self.first_model() {
            Some((_, gpu)) => format!("an open one that fits one {gpu}"),
            None => "one that fits your GPUs".to_owned(),
        };
        let _ = write!(
            out,
            "Next, declare a model, such as {which}:\n  {}\nWhat models run on, KServe first, is built once you accept it. A model that asks for a sign-in needs checkpoints.readSecret in the charter first.\n",
            self.declare(team, flag)
        );
        out
    }
}

/// Open models, the largest first, with the least memory of one GPU, in GiB,
/// that is known to hold each with a request of 8,000 tokens and an answer of
/// 1,000. The test judges each as Tenir judges a declared one.
const FIRST: [(&str, u64); 2] = [("Qwen/Qwen2.5-7B-Instruct", 21), ("Qwen/Qwen3-1.7B", 10)];

#[cfg(test)]
mod tests;
