// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The charter: one cluster's limits, written by ops.
//!
//! ```yaml
//! kind: Charter
//! version: v1alpha1
//! cluster: lab
//! state: active                 # active | held
//! bot: tenir[bot]               # the identity Tenir's changes come from
//! people:
//!   ops: [avery]
//!   teams: { growth: [alice, bob] }
//! mayRun: [{ type: task, sandbox: gvisor }, { type: agent, sandbox: gvisor }]
//! allocations:
//!   growth: { cpu: "4", memory: 8Gi, atOnce: 3, sessions: 1000 }
//!   draft:  { cpu: "1", memory: 2Gi, atOnce: 1, expiresAfter: 72h }
//! callers:
//!   growth:                       # who may be named as a caller of growth's agents,
//!     teams: [support]            # besides growth's own tasks and agents: tasks and agents of these teams
//!     namespaces: [helpdesk]      # pods in these namespaces
//! reach:
//!   growth: { credentials: [growth-openai], hosts: [api.github.com] }
//! mustReuse: { gitops: argo-cd }
//! registry: { wraps: registry.example.com/acme/agents, pushSecret: acme-registry-push }
//! authority: { workload-same-version: alone, platform-patch: alone, ... }
//! pins: [{ component: ax, version: 68877621f9e2, until: 2027-01-31 }]
//! notify: { ops: tenir-notify-ops, teams: { growth: tenir-notify-growth } }
//! slack: { channels: [C0123456789], actForPeople: false }
//! console: { address: https://tenir.example.com, actForPeople: false }
//! snapshotStorage: { settings: { storage.snapshotLocation: "s3://acme-snapshots/" }, plugin: { ATE_STORAGE_BACKEND: s3 }, secret: acme-snapshot-keys }
//! imageCredentialProvider: { config: /etc/kubelet/credential-providers.yaml, binDir: /usr/libexec/kubelet-plugins }
//! databaseVolume: { size: 100Gi, storageClass: standard-rwo }
//! ```
//!
//! A charter that lets a team serve models says so, describes the cluster's
//! GPUs and gives the team some of them:
//!
//! ```yaml
//! mayRun: [{ type: model, sandbox: none }]
//! gpus:
//!   nvidia-h100-80gb:
//!     nodes: { cloud.google.com/gke-accelerator: nvidia-h100-80gb }
//!     memory: 79Gi               # of one GPU, as the node reports it
//!     perNode: 1
//!     cpuPerGpu: "20"            # what of the node goes with each GPU
//!     memoryPerGpu: 200Gi
//! allocations:
//!   support:
//!     { cpu: "4", memory: 8Gi, atOnce: 2, gpus: { nvidia-h100-80gb: 6 }, proofs: { gpuHoursPerWeek: 12 } }
//! checkpoints: { storageClass: standard-rwx, readSecret: hf-token }
//! mustReuse: { prometheus: http://prometheus.monitoring.svc:9090 }
//! authority: { model-climb: alone, model-expose: ask, ... }
//! ```
//!
//! A charter that lets teams run services says so. Where the registry of
//! their images asks for a sign-in, it names the Secret that ops made for it:
//!
//! ```yaml
//! mayRun: [{ type: service, sandbox: none }]
//! services: { pullSecret: shop-registry }
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

use crate::Version;
use crate::agent::Caller;
use crate::model::{ModelVersion, PlacedModel};
use crate::name::Name;
use crate::parse::{Errors, FieldError, Validate};
use crate::values::{
    BucketName, ConsoleAddress, Date, Duration, Host, Login, ModelSource, NodePath,
    PrometheusAddress, Quantity, RegistryPath, SlackChannel, StorageClassName, StorageEndpoint,
    StorageRegion, is_label_key, is_label_value, is_secret_key,
};

/// The key under `allocations` that holds the allocation for draft
/// workloads and trial runs. It cannot be a team's name.
pub const DRAFT: &str = "draft";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Charter {
    pub kind: CharterKind,
    pub version: Version,
    /// The cluster this charter governs. It names the file:
    /// `charter/<cluster>.yaml`.
    pub cluster: Name,
    /// `held` stops every change from Tenir until ops sets `active` again.
    #[serde(default)]
    pub state: CharterState,
    /// The login that Tenir's pull requests come from.
    pub bot: Login,
    pub people: People,
    /// The kinds of workload that may run on the cluster.
    pub may_run: Vec<MayRun>,
    /// What each type of GPU on the cluster is, by the name that the
    /// allocations and the models use for it. A model runs on a type that is
    /// described here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gpus: BTreeMap<Name, GpuType>,
    /// Each team's share of the cluster, and the `draft` allocation.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub allocations: BTreeMap<Name, Allocation>,
    /// Who may be named as a caller of each team's agents, models and
    /// services, besides the team's own workloads. A caller outside it is a
    /// change of the class `reach`, which goes to ops.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub callers: BTreeMap<Name, Callers>,
    /// What each team's workloads may reach.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reach: BTreeMap<Name, Reach>,
    /// What each credential named under `reach` is, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub credentials: BTreeMap<Name, Credential>,
    /// What the services of every team share. Without it, the nodes pull
    /// their images as they are set up to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services: Option<Services>,
    /// Where the models' files are kept on the cluster, and what reads them
    /// where they are published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoints: Option<Checkpoints>,
    /// What Tenir must reuse instead of installing its own.
    #[serde(default)]
    pub must_reuse: MustReuse,
    /// The registry Tenir pushes the images it builds to, the Secrets it
    /// uses there, and where pack images are pulled from. Without it, Tenir
    /// wraps no team's image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<Registry>,
    /// For every class of change, whether Tenir may make it alone, must ask
    /// the owning crew, or must never make it. `model-climb` and
    /// `model-expose` may be left out, and are then read as `ask`.
    pub authority: BTreeMap<AuthorityClass, Authority>,
    /// Components that must stay where they are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pins: Vec<Pin>,
    /// The secrets that hold each crew's webhook address.
    #[serde(default)]
    pub notify: Notify,
    /// Tenir in Slack. Without it, Tenir is in no channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slack: Option<Slack>,
    /// Tenir's console, in this cluster. Without it, no console runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console: Option<Console>,
    /// Where Agent Substrate keeps sandbox snapshots: its own storage
    /// settings and its object-store plugin's environment, which Tenir
    /// passes on unchanged. Its keys are not in the record: ops make them
    /// where the plugin reads them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_storage: Option<SnapshotStorage>,
    /// The nodes' image credential provider, for a registry that asks the
    /// nodes to sign in. Without it, Agent Substrate pulls sandbox images
    /// anonymously.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_credential_provider: Option<ImageCredentialProvider>,
    /// The volume of Agent Substrate's database, which its installer makes
    /// once, on a new install. Without it, 500Gi from the cluster's default
    /// StorageClass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_volume: Option<DatabaseVolume>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum CharterKind {
    Charter,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CharterState {
    #[default]
    Active,
    Held,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct People {
    /// The ops crew. At least one person.
    pub ops: Vec<Login>,
    /// The AI crew, by team.
    #[serde(default)]
    pub teams: BTreeMap<Name, Vec<Login>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MayRun {
    #[serde(rename = "type")]
    pub kind: WorkloadType,
    pub sandbox: Sandbox,
}

/// The kinds of workload: a task runs to its end, an agent serves HTTP until
/// it is retired, a model answers prompts until it is retired, and a service
/// answers HTTP requests until it is retired.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum WorkloadType {
    /// An image that runs to its end, on a schedule or on demand.
    Task,
    /// An image that serves HTTP, run as one actor for each session or
    /// tenant.
    Agent,
    /// A model that Tenir serves on the team's GPUs. The team brings no
    /// image: it names the model, and Tenir runs it.
    Model,
    /// An image that serves HTTP, run as copies of one another: any of them
    /// answers any request, and none keeps anything between two.
    Service,
}

impl WorkloadType {
    /// The type as it is written, and as a message names it: `task`.
    pub fn as_str(self) -> &'static str {
        match self {
            WorkloadType::Task => "task",
            WorkloadType::Agent => "agent",
            WorkloadType::Model => "model",
            WorkloadType::Service => "service",
        }
    }

    /// The one sandbox this type of workload runs in. A task and an agent
    /// are a team's own code, and run in gVisor. A model server and a service
    /// run outside a sandbox, for two reasons that are not alike: a model
    /// server runs none of the team's code, and a service runs the team's
    /// code with no sandbox around it.
    pub fn sandbox(self) -> Sandbox {
        match self {
            WorkloadType::Task | WorkloadType::Agent => Sandbox::Gvisor,
            WorkloadType::Model | WorkloadType::Service => Sandbox::None,
        }
    }

    /// Whether it is placed as an agent of the platform file: one Agent
    /// Substrate actor for each session or tenant, named after the workload.
    pub fn has_sessions(self) -> bool {
        match self {
            WorkloadType::Agent => true,
            WorkloadType::Task | WorkloadType::Model | WorkloadType::Service => false,
        }
    }

    /// Whether it is placed as a task of the platform file: runs that end,
    /// which its `atOnce` and its team's limit on runs at once count.
    pub fn has_runs(self) -> bool {
        match self {
            WorkloadType::Task => true,
            WorkloadType::Agent | WorkloadType::Model | WorkloadType::Service => false,
        }
    }
}

impl fmt::Display for WorkloadType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a workload runs in: `gvisor` for a task and an agent, which are a
/// team's own code, and `none` for a model and a service. For a model, `none`
/// means that no code of the team's runs there. For a service it means that
/// the team's code runs there with no sandbox around it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Sandbox {
    /// A gVisor sandbox.
    Gvisor,
    /// No sandbox: a plain pod. A model's runs none of the team's code, and
    /// a service's runs the team's code.
    None,
}

impl Sandbox {
    /// The sandbox as the charter writes it: `gvisor`.
    pub fn as_str(self) -> &'static str {
        match self {
            Sandbox::Gvisor => "gvisor",
            Sandbox::None => "none",
        }
    }
}

/// One type of GPU on the cluster, as ops describe it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct GpuType {
    /// The labels of the nodes that have this GPU: a node with all of them
    /// is one.
    #[serde(deserialize_with = "labels")]
    pub nodes: BTreeMap<String, String>,
    /// The memory of one GPU.
    pub memory: Quantity,
    /// How many of these GPUs one node has.
    pub per_node: u32,
    /// How much of the node's CPU goes with each GPU.
    pub cpu_per_gpu: Quantity,
    /// How much of the node's memory goes with each GPU.
    pub memory_per_gpu: Quantity,
}

/// The labels of a node. `nvidia.com/gpu.present: true`, as people copy it
/// from the cluster, is a boolean to YAML and not the text that a label
/// holds, so the answer says to quote it.
fn labels<'de, D: serde::Deserializer<'de>>(from: D) -> Result<BTreeMap<String, String>, D::Error> {
    struct Value(String);
    impl<'de> Deserialize<'de> for Value {
        fn deserialize<D: serde::Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
            struct Quoted;
            impl serde::de::Visitor<'_> for Quoted {
                type Value = Value;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("a label's value, in quotes")
                }
                fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Value, E> {
                    Ok(Value(v.to_owned()))
                }
                fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Value, E> {
                    Err(E::custom(unquoted(v)))
                }
                fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Value, E> {
                    Err(E::custom(unquoted(v)))
                }
                fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Value, E> {
                    Err(E::custom(unquoted(v)))
                }
                fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Value, E> {
                    Err(E::custom(unquoted(v)))
                }
            }
            from.deserialize_any(Quoted)
        }
    }
    fn unquoted(value: impl std::fmt::Display) -> String {
        format!("a label's value is text: write it in quotes, as \"{value}\"")
    }
    let read = BTreeMap::<String, Value>::deserialize(from)?;
    Ok(read.into_iter().map(|(key, Value(v))| (key, v)).collect())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Allocation {
    pub cpu: Quantity,
    pub memory: Quantity,
    /// How many runs of tasks may exist at once. Nothing else counts here: an
    /// agent's sessions and a service's copies count by their CPU and memory.
    pub at_once: u32,
    /// How long a draft workload lives. Only the `draft` allocation has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_after: Option<Duration>,
    /// The most sessions that the team's agents may have at once, running or
    /// suspended, all together. Without it, the charter sets no cap. Only a
    /// team's allocation has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<u32>,
    /// The GPUs that the team's models may hold at once, all together, by
    /// type. A model takes its CPU and memory from what the charter's `gpus`
    /// give with each GPU, not from `cpu` and `memory` here. Only a team's
    /// allocation has it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gpus: BTreeMap<Name, u32>,
    /// What proving the team's models may cost. Without it, ops approve what
    /// is proven: each version, more copies of one on trial, and other
    /// classes for it. Another try of the same asks nobody. Only a team's
    /// allocation has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proofs: Option<Proofs>,
}

/// What proving a team's models may cost.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Proofs {
    /// The most hours of GPU time that proofs may take in a week, all of the
    /// team's models together. One GPU for one hour is one.
    pub gpu_hours_per_week: u32,
}

/// Where the files of the models are kept on the cluster, and what reads
/// them where they are published. Without it, each copy of a model downloads
/// its own files, from places that ask for no sign-in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Checkpoints {
    /// A StorageClass whose volumes many nodes can mount at once
    /// (ReadWriteMany). With it, Tenir downloads a model once into a volume
    /// of its team's, and the pods that serve it reach no network of their
    /// own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class: Option<StorageClassName>,
    /// The Secret that reads a model whose files ask for a sign-in. Ops make
    /// it, in `tenir-system` and in each `tenir-models-<team>`. Tenir never
    /// copies it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_secret: Option<Name>,
}

/// Who may be named as a caller of one team's agents and models, besides the
/// team's own tasks and agents, which need no entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Callers {
    /// Tenir tasks and agents of these teams.
    #[serde(default)]
    pub teams: Vec<Name>,
    /// Pods in these namespaces, whatever service account they run as.
    #[serde(default)]
    pub namespaces: Vec<Name>,
}

/// What the services of every team share.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Services {
    /// The Secret that pulls the services' images, of type
    /// `kubernetes.io/dockerconfigjson`, for a registry that asks for a
    /// sign-in. Ops make it in `tenir-trials`, in the `tenir-services-<team>`
    /// of each team, and in `tenir-system`, where the keeper reads the
    /// images' configurations with it. Without it, the nodes pull as they are
    /// set up to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_secret: Option<Name>,
}

impl Callers {
    /// Whether `caller` is one of the teams' workloads, one of the
    /// namespaces' pods or one of the namespaces.
    pub fn allow(&self, caller: &Caller) -> bool {
        match caller {
            Caller::Workload(w) => self.teams.contains(&w.team),
            Caller::Pod { namespace, .. } | Caller::Namespace(namespace) => {
                self.namespaces.contains(namespace)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Reach {
    /// Credentials the team's workloads may have injected, by name.
    #[serde(default)]
    pub credentials: Vec<Name>,
    /// Hosts the team's workloads may call.
    #[serde(default)]
    pub hosts: Vec<Host>,
}

/// A credential: a Secret of its name in each team's runs namespace,
/// `tenir-runs-<team>`, labelled `ax.io/credential: "true"`, which ops
/// create. The egress gateway puts its value into one header of the
/// requests to one host, so the task never holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Credential {
    /// The host whose requests get it, named without a wildcard.
    pub host: Host,
    /// The header it replaces.
    #[serde(default = "Credential::default_header")]
    pub header: String,
    /// What goes before the value, such as `Bearer` and a space for `Authorization`.
    #[serde(default = "Credential::default_prefix")]
    pub prefix: String,
    /// The Secret's key that holds the value.
    #[serde(default = "Credential::default_key")]
    pub key: String,
    /// The environment variable that the agent reads its key from. It gets
    /// a placeholder, so that the agent sends the header at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
}

impl Credential {
    fn default_header() -> String {
        "Authorization".into()
    }

    fn default_prefix() -> String {
        "Bearer ".into()
    }

    fn default_key() -> String {
        "token".into()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MustReuse {
    /// The GitOps engine already on the cluster. Without it, Tenir installs
    /// Argo CD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gitops: Option<GitOps>,
    /// The older form of `registry`: one registry that Tenir pushes the
    /// images it wraps to and pulls every pack image from, with the Secrets
    /// tenir-registry-push and tenir-registry-read. A charter names the
    /// registry here or under `registry`, not both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<RegistryPath>,
    /// The Prometheus already on the cluster, by its address. Tenir reads
    /// how fast the models answer from it. Without it, Tenir installs a
    /// small one with the first model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prometheus: Option<PrometheusAddress>,
}

/// The registry, as the user set it up: Tenir pushes what it builds there,
/// with a Secret the user made, and pulls pack images from a mirror only
/// when the charter names one. The Secrets are in Tenir's namespace,
/// `tenir-system`, of type `kubernetes.io/dockerconfigjson`. Tenir reads
/// none of their values itself: the pods that use them mount them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Registry {
    /// Where Tenir pushes the images it builds: each team's wrapped image.
    pub wraps: RegistryPath,
    /// Where every pack image is pulled from, under the digest the release
    /// pins. The user copies the images in, with `tenir copy-images` if
    /// they like. Without it, each image is pulled from where the release
    /// pins it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror: Option<RegistryPath>,
    /// The Secret that the wrap Jobs push to `wraps` with.
    pub push_secret: Name,
    /// The Secret that the keeper reads `wraps`, the declared images and
    /// Tenir's releases with. Without it, `pushSecret`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_secret: Option<Name>,
    /// The Secret that Tenir's service accounts name for kubelet's pulls.
    /// Without it, the nodes pull as they are set up to.
    /// With agents, the user makes this Secret in `tenir-door` and in each
    /// team's `tenir-runs-<team>` too, since the door's key relay and each
    /// team's session driver run Tenir's image there; Tenir writes none and
    /// copies none, and says where a pod cannot pull Tenir's image. With
    /// models whose files are fetched into volumes
    /// (`checkpoints.storageClass`), in each `tenir-models-<team>` too, where
    /// the fetch runs Tenir's image.
    /// A failed step's evidence can hold the kubelet's message about such a
    /// pull, with the image and the registry's answer, scrubbed of
    /// credentials, and that evidence is written into the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_secret: Option<Name>,
}

/// The registry a charter names, in either form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryUse<'a> {
    /// `registry`, with the Secrets the user named.
    Named(&'a Registry),
    /// `mustReuse.registry`: one registry for the wraps and the pack
    /// images, with the fixed Secrets that onboarding used to write. It
    /// means what it did before `registry` came: the keeper reads with
    /// [`RegistryUse::OLDER_READ_SECRET`] while that Secret is there.
    Older(&'a RegistryPath),
}

impl<'a> RegistryUse<'a> {
    /// The push Secret of `mustReuse.registry`.
    pub const OLDER_PUSH_SECRET: &'static str = "tenir-registry-push";
    /// The read Secret of `mustReuse.registry`.
    pub const OLDER_READ_SECRET: &'static str = "tenir-registry-read";

    /// Where Tenir pushes the images it wraps.
    pub fn wraps(self) -> &'a RegistryPath {
        match self {
            RegistryUse::Named(registry) => &registry.wraps,
            RegistryUse::Older(path) => path,
        }
    }

    /// Where pack images are pulled from, when not from where the release
    /// pins them.
    pub fn mirror(self) -> Option<&'a RegistryPath> {
        match self {
            RegistryUse::Named(registry) => registry.mirror.as_ref(),
            RegistryUse::Older(path) => Some(path),
        }
    }

    /// The Secret the wrap Jobs push with.
    pub fn push_secret(self) -> &'a str {
        match self {
            RegistryUse::Named(registry) => registry.push_secret.as_str(),
            RegistryUse::Older(_) => Self::OLDER_PUSH_SECRET,
        }
    }

    /// The Secret the keeper reads the registry with.
    pub fn read_secret(self) -> &'a str {
        match self {
            RegistryUse::Named(registry) => registry
                .read_secret
                .as_ref()
                .unwrap_or(&registry.push_secret)
                .as_str(),
            RegistryUse::Older(_) => Self::OLDER_READ_SECRET,
        }
    }

    /// The Secret Tenir's service accounts and Jobs name for kubelet's
    /// pulls. `mustReuse.registry` names none in what Tenir renders: a pull
    /// secret that onboarding wrote stays where it put it.
    pub fn pull_secret(self) -> Option<&'a str> {
        match self {
            RegistryUse::Named(registry) => registry.pull_secret.as_ref().map(Name::as_str),
            RegistryUse::Older(_) => None,
        }
    }

    /// The Secrets the charter names, each once, in the order push, read,
    /// pull. `mustReuse.registry` names none.
    pub fn named_secrets(self) -> Vec<&'a str> {
        let RegistryUse::Named(registry) = self else {
            return Vec::new();
        };
        let mut secrets = vec![registry.push_secret.as_str()];
        for secret in [&registry.read_secret, &registry.pull_secret]
            .into_iter()
            .flatten()
        {
            if !secrets.contains(&secret.as_str()) {
                secrets.push(secret.as_str());
            }
        }
        secrets
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum GitOps {
    ArgoCd,
}

/// The classes of change whose authority the charter sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AuthorityClass {
    /// Recreate or resize a workload inside its allocation.
    WorkloadSameVersion,
    /// A patch release of a component.
    PlatformPatch,
    /// A minor release, a new AX commit, anything with a data migration.
    PlatformUpgrade,
    /// The first install of a component.
    PlatformInstall,
    /// Replacing one component with another.
    PlatformSwap,
    /// Removing a component.
    PlatformRemove,
    /// A new host or credential.
    Reach,
    /// More than a team's share.
    Allocation,
    /// A new team on the cluster.
    Team,
    /// A better way to run a model that serves, inside its team's GPUs, once
    /// it is proven. A charter may leave it out: Tenir then asks.
    ModelClimb,
    /// A model that callers outside the cluster may reach. A charter may
    /// leave it out: Tenir then asks.
    ModelExpose,
}

impl AuthorityClass {
    pub const ALL: [AuthorityClass; 11] = [
        AuthorityClass::WorkloadSameVersion,
        AuthorityClass::PlatformPatch,
        AuthorityClass::PlatformUpgrade,
        AuthorityClass::PlatformInstall,
        AuthorityClass::PlatformSwap,
        AuthorityClass::PlatformRemove,
        AuthorityClass::Reach,
        AuthorityClass::Allocation,
        AuthorityClass::Team,
        AuthorityClass::ModelClimb,
        AuthorityClass::ModelExpose,
    ];

    /// Whether a charter must name the class. The two about models came
    /// later: a charter written before them stays valid.
    pub fn is_required(self) -> bool {
        !self.is_about_models()
    }

    /// Whether the class says something only of models.
    pub fn is_about_models(self) -> bool {
        match self {
            AuthorityClass::ModelClimb | AuthorityClass::ModelExpose => true,
            AuthorityClass::WorkloadSameVersion
            | AuthorityClass::PlatformPatch
            | AuthorityClass::PlatformUpgrade
            | AuthorityClass::PlatformInstall
            | AuthorityClass::PlatformSwap
            | AuthorityClass::PlatformRemove
            | AuthorityClass::Reach
            | AuthorityClass::Allocation
            | AuthorityClass::Team => false,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            AuthorityClass::WorkloadSameVersion => "workload-same-version",
            AuthorityClass::PlatformPatch => "platform-patch",
            AuthorityClass::PlatformUpgrade => "platform-upgrade",
            AuthorityClass::PlatformInstall => "platform-install",
            AuthorityClass::PlatformSwap => "platform-swap",
            AuthorityClass::PlatformRemove => "platform-remove",
            AuthorityClass::Reach => "reach",
            AuthorityClass::Allocation => "allocation",
            AuthorityClass::Team => "team",
            AuthorityClass::ModelClimb => "model-climb",
            AuthorityClass::ModelExpose => "model-expose",
        }
    }
}

impl fmt::Display for AuthorityClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Read from a plain string so that an error under `authority` names the
/// class it is about.
impl<'de> Deserialize<'de> for AuthorityClass {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        const NAMES: &[&str] = &[
            "workload-same-version",
            "platform-patch",
            "platform-upgrade",
            "platform-install",
            "platform-swap",
            "platform-remove",
            "reach",
            "allocation",
            "team",
            "model-climb",
            "model-expose",
        ];
        let text = String::deserialize(d)?;
        Self::ALL
            .into_iter()
            .find(|class| class.as_str() == text)
            .ok_or_else(|| serde::de::Error::unknown_variant(&text, NAMES))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Authority {
    /// Tenir may make the change alone, once its checks pass.
    Alone,
    /// Tenir must ask the crew that owns the change.
    Ask,
    /// Tenir must never make the change.
    Never,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    /// The component, by the name of its pack.
    pub component: Name,
    /// The version or commit it stays at.
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Date>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Notify {
    /// The secret that holds the ops crew's webhook address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ops: Option<Name>,
    /// For each team, the secret that holds its webhook address.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub teams: BTreeMap<Name, Name>,
}

/// Tenir in Slack, for a cluster whose team created Tenir's Slack app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Slack {
    /// The channels Tenir speaks and answers in. Everyone in them reads
    /// what Tenir says about this cluster.
    pub channels: Vec<SlackChannel>,
    /// Whether a person who connected their account at the Git host may act
    /// from Slack, in their own name. Without it, Tenir only tells, answers
    /// and prepares there.
    #[serde(default)]
    pub act_for_people: bool,
}

/// Tenir's console: pages in the cluster where whoever can read the record
/// repository signs in with GitHub, sees what Tenir keeps, asks it, starts
/// runs and has Tenir prepare changes. Ops make its address reachable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Console {
    /// Where people open it, and where GitHub sends them back once they
    /// have signed in: HTTPS, or HTTP on the machine's own address for a
    /// port-forward.
    pub address: ConsoleAddress,
    /// Whether a person who is signed in may act there in their own name,
    /// as the CLI would: answer, accept, approve, pin, hold, release and
    /// retire what the charter lets them. Without it, the console keeps no
    /// one's GitHub sign-in.
    #[serde(default)]
    pub act_for_people: bool,
}

/// Where Agent Substrate keeps sandbox snapshots, in one of two forms:
/// Agent Substrate's own settings, passed on unchanged, or the bucket of an
/// S3-compatible store that Tenir 0.8.0 and 0.8.1 write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum SnapshotStorage {
    Settings(SnapshotSettings),
    Bucket(SnapshotBucket),
}

/// Agent Substrate's storage settings and the environment of its
/// object-store plugin, under their own names, which Tenir passes on
/// unchanged and keeps no list of: which stores the plugin speaks is
/// upstream's to say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SnapshotSettings {
    /// The installer's storage settings: `storage.snapshotLocation`, which
    /// is needed, such as `s3://acme-snapshots/`,
    /// and the others of the `storage.` group, such as `storage.bucketName`
    /// and `storage.transferGSAName`, and `gcp.projectID`.
    #[schemars(extend("propertyNames" = { "pattern": "^(storage\\.[A-Za-z][A-Za-z0-9]*|gcp\\.projectID)$" }))]
    pub settings: BTreeMap<String, String>,
    /// The environment of both object-store plugin sidecars, such as
    /// `ATE_STORAGE_BACKEND` and the variables its backend reads. Without
    /// it, the plugin's default backend, with the pods' own identity.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(extend("propertyNames" = { "pattern": "^[A-Za-z_][A-Za-z0-9_]*$" }))]
    pub plugin: BTreeMap<String, String>,
    /// A Secret that ops made in `ate-system`, whose keys become the
    /// plugin's environment too, such as an S3 store's
    /// `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`. Tenir checks that it
    /// is there and never reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<Name>,
}

/// The setting that says where Agent Substrate keeps snapshots, and which
/// every [`SnapshotSettings`] gives.
pub const SNAPSHOT_LOCATION: &str = "storage.snapshotLocation";

impl SnapshotSettings {
    /// What is wrong with these settings, each as the path of its field
    /// under `snapshotStorage` and why.
    pub fn problems(&self) -> Vec<(String, String)> {
        let mut problems = Vec::new();
        if self
            .settings
            .get(SNAPSHOT_LOCATION)
            .is_none_or(|location| location.is_empty())
        {
            problems.push((
                "settings".to_owned(),
                format!(
                    "{SNAPSHOT_LOCATION} is missing: Agent Substrate keeps snapshots under it, such as <scheme>://<bucket>/"
                ),
            ));
        }
        for (key, value) in &self.settings {
            if !crate::values::is_storage_setting(key) {
                problems.push((
                    format!("settings.{key}"),
                    "is not one of Agent Substrate's storage settings: storage.<name> or gcp.projectID".to_owned(),
                ));
            }
            if !crate::values::is_plain_quoted(value) {
                problems.push((format!("settings.{key}"), PLAIN.to_owned()));
            }
        }
        for (name, value) in &self.plugin {
            if !crate::values::is_environment_name(name) {
                problems.push((
                    format!("plugin.{name}"),
                    "is not an environment variable's name: letters, digits and _, not starting with a digit".to_owned(),
                ));
            } else if let Some(problem) = crate::values::plugin_variable_problem(name) {
                problems.push((format!("plugin.{name}"), problem.to_owned()));
            }
            if !crate::values::is_plain_quoted(value) {
                problems.push((format!("plugin.{name}"), PLAIN.to_owned()));
            }
        }
        problems
    }

    /// Where Agent Substrate keeps snapshots, `storage.snapshotLocation`.
    pub fn location(&self) -> Option<&str> {
        self.settings.get(SNAPSHOT_LOCATION).map(String::as_str)
    }
}

const PLAIN: &str =
    "holds a line break or a character YAML reads as its own, which a value passed on may not";

/// A bucket in an S3-compatible object store, the form that Tenir 0.8.0 and 0.8.1 write.
/// The cluster's object-store sidecars reach it at the endpoint, with the
/// keys of the Secret `ate-snapshot-store-keys`. Tenir passes it on as the
/// settings `storage.bucketName` and `storage.snapshotLocation`, and the
/// plugin's environment `ATE_STORAGE_BACKEND=s3`, `AWS_ENDPOINT_URL`,
/// `AWS_REGION` and `AWS_S3_USE_PATH_STYLE=true`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SnapshotBucket {
    /// Where the object store answers, such as
    /// `https://objects.example.com`.
    pub endpoint: StorageEndpoint,
    /// The bucket, which must exist.
    pub bucket: BucketName,
    /// The store's region. Without it, `us-east-1`, which stores with no
    /// regions of their own accept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<StorageRegion>,
}

impl SnapshotBucket {
    /// The Secret whose keys the sidecars read beside the bucket.
    pub const SECRET: &'static str = "ate-snapshot-store-keys";

    /// The region the store is asked in.
    pub fn region(&self) -> &str {
        self.region
            .as_ref()
            .map_or("us-east-1", StorageRegion::as_str)
    }
}

impl SnapshotStorage {
    /// The Secret in `ate-system` whose keys the plugin reads, if any.
    pub fn secret(&self) -> Option<&str> {
        match self {
            Self::Settings(settings) => settings.secret.as_ref().map(Name::as_str),
            Self::Bucket(_) => Some(SnapshotBucket::SECRET),
        }
    }

    /// Where Agent Substrate keeps snapshots, as `storage.snapshotLocation`.
    pub fn location(&self) -> Option<String> {
        match self {
            Self::Settings(settings) => settings.location().map(str::to_owned),
            Self::Bucket(bucket) => Some(format!("s3://{}/", bucket.bucket)),
        }
    }
}

/// Either form, as written: `settings` with `plugin` and `secret`, or
/// `endpoint` and `bucket` with `region`, never fields of both.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct EitherForm {
    #[serde(default)]
    settings: Option<BTreeMap<String, String>>,
    #[serde(default)]
    plugin: Option<BTreeMap<String, String>>,
    #[serde(default)]
    secret: Option<Name>,
    #[serde(default)]
    endpoint: Option<StorageEndpoint>,
    #[serde(default)]
    bucket: Option<BucketName>,
    #[serde(default)]
    region: Option<StorageRegion>,
}

impl<'de> Deserialize<'de> for SnapshotStorage {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let form = EitherForm::deserialize(d)?;
        let passed = form.settings.is_some() || form.plugin.is_some() || form.secret.is_some();
        let bucket = form.endpoint.is_some() || form.bucket.is_some() || form.region.is_some();
        match (passed, bucket) {
            (true, true) => Err(D::Error::custom(
                "give Agent Substrate's settings (settings, plugin, secret) or a bucket (endpoint, bucket, region), not both",
            )),
            (true, false) => Ok(Self::Settings(SnapshotSettings {
                settings: form.settings.ok_or_else(|| {
                    D::Error::custom(format!(
                        "settings is missing: give Agent Substrate's storage settings, {SNAPSHOT_LOCATION} at least"
                    ))
                })?,
                plugin: form.plugin.unwrap_or_default(),
                secret: form.secret,
            })),
            (false, _) => match (form.endpoint, form.bucket) {
                (Some(endpoint), Some(bucket)) => Ok(Self::Bucket(SnapshotBucket {
                    endpoint,
                    bucket,
                    region: form.region,
                })),
                _ => Err(D::Error::custom(format!(
                    "give Agent Substrate's storage settings, {SNAPSHOT_LOCATION} at least, under settings"
                ))),
            },
        }
    }
}

/// The kubelet's image credential provider, as it is set up on the nodes.
/// Agent Substrate's `atelet` uses it to pull sandbox images.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ImageCredentialProvider {
    /// The provider's config file on the nodes.
    pub config: NodePath,
    /// The folder of the provider's plugins on the nodes.
    pub bin_dir: NodePath,
}

/// The volume of Agent Substrate's bundled PostgreSQL. The installer makes
/// it on a new install, and an installed platform keeps it as it was made.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DatabaseVolume {
    /// Its size, at least 1Gi. Without it, upstream's 500Gi.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<Quantity>,
    /// The StorageClass it is made from. Without it, the cluster's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class: Option<StorageClassName>,
}

impl DatabaseVolume {
    /// The smallest volume the database is given.
    pub const MIN_SIZE: &'static str = "1Gi";

    /// Why `size` cannot be the database's volume, if it cannot.
    pub fn size_problem(size: &Quantity) -> Option<String> {
        let least = Quantity::parse(Self::MIN_SIZE).expect("a quantity");
        if !size.millis().is_multiple_of(1000) {
            Some(format!("{} is not a whole number of bytes", size.as_str()))
        } else if size < &least {
            Some(format!(
                "{} is smaller than {}, too small for the database",
                size.as_str(),
                Self::MIN_SIZE
            ))
        } else {
            None
        }
    }
}

/// The volume for a model's files, by [`Charter::volume_for`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeFor {
    pub size: Quantity,
    /// The room that all the files may take, where a version brings some into a
    /// volume that is there.
    pub needs: Option<Quantity>,
}

impl VolumeFor {
    /// What the files may take, where the charter gives the volume less.
    pub fn lacks(&self) -> Option<&Quantity> {
        self.needs.as_ref().filter(|needs| **needs > self.size)
    }
}

impl Charter {
    pub fn is_held(&self) -> bool {
        self.state == CharterState::Held
    }

    /// The registry the charter names, under `registry` or in the older
    /// `mustReuse.registry`.
    pub fn registry(&self) -> Option<RegistryUse<'_>> {
        match (&self.registry, &self.must_reuse.registry) {
            (Some(registry), _) => Some(RegistryUse::Named(registry)),
            (None, Some(path)) => Some(RegistryUse::Older(path)),
            (None, None) => None,
        }
    }

    /// The class of the volumes that hold the models' files, when the
    /// charter names one.
    pub fn checkpoint_class(&self) -> Option<&StorageClassName> {
        self.checkpoints.as_ref()?.storage_class.as_ref()
    }

    /// Whether Tenir fetches the files of `source` once, before a version of
    /// it holds a GPU: the charter names a class for the volume they go to,
    /// and they are not in a volume already.
    pub fn fetches(&self, source: &ModelSource) -> bool {
        self.checkpoint_class().is_some() && !source.is_a_volume()
    }

    /// The size that the volume of a model's files has when the model comes,
    /// written into its entry: none when Tenir fetches no file of these
    /// versions. A version that comes later may raise it to what this gives
    /// then, and nothing else moves it.
    pub fn volume_size<'a>(
        &self,
        versions: impl IntoIterator<Item = &'a ModelVersion>,
    ) -> Option<Quantity> {
        let mut versions = versions.into_iter();
        versions
            .any(|v| self.fetches(&v.source))
            .then(|| Quantity::of_mi(self.checkpoints_mi()))
    }

    /// The volume for the files of `versions`, which the entry of a model has
    /// after a change, and `was` is that entry before it. A volume that is there
    /// never gets smaller, and gets larger only with a version whose files may
    /// not fit into it beside the others.
    ///
    /// Tenir sizes the volume by this, and the gate holds every entry to it.
    pub fn volume_for(
        &self,
        was: Option<&PlacedModel>,
        versions: &[ModelVersion],
    ) -> Option<VolumeFor> {
        let given = self.volume_size(versions)?;
        let Some((was, had)) = was.and_then(|was| Some((was, was.volume_size.clone()?))) else {
            let needs = None;
            return Some(VolumeFor { size: given, needs });
        };
        // Files that are in the volume already need no more room.
        let comes = |v: &ModelVersion| was.versions.iter().all(|b| b.source != v.source);
        let brings = versions.iter().any(|v| self.fetches(&v.source) && comes(v));
        let needs = Quantity::of_mi(self.files_mi(versions));
        let grows = brings && needs > had && given > had;
        Some(VolumeFor {
            size: if grows { given } else { had },
            needs: brings.then_some(needs),
        })
    }

    /// The room that the files of `versions` may take in the model's volume, in
    /// MiB: for each source, the memory of the GPUs of one copy, which hold its
    /// weights. Two versions with the same files share them, and the smaller
    /// copy holds them.
    fn files_mi(&self, versions: &[ModelVersion]) -> u64 {
        let mut sources: Vec<(&ModelSource, u64)> = Vec::new();
        for v in versions.iter().filter(|v| self.fetches(&v.source)) {
            let Some(gpu) = self.gpus.get(&v.gpu.kind) else {
                continue;
            };
            let holds = gpu.memory.whole_mi().saturating_mul(v.gpu.count.into());
            match sources.iter_mut().find(|(of, _)| **of == v.source) {
                Some((_, least)) => *least = holds.min(*least),
                None => sources.push((&v.source, holds)),
            }
        }
        let each = sources.iter().map(|(_, holds)| *holds);
        each.fold(0, u64::saturating_add)
    }

    /// The size that these GPUs give a model's volume of files, in whole MiB:
    /// two of the largest that one node's GPUs hold, the one that serves and
    /// the one that takes over.
    pub fn checkpoints_mi(&self) -> u64 {
        let largest = self
            .gpus
            .values()
            .map(|gpu| {
                gpu.memory
                    .whole_mi()
                    .saturating_mul(u64::from(gpu.per_node))
            })
            .max()
            .unwrap_or_default();
        largest.saturating_mul(2)
    }

    pub fn is_ops(&self, login: &str) -> bool {
        self.people.ops.iter().any(|l| l.matches(login))
    }

    pub fn is_member(&self, team: &Name, login: &str) -> bool {
        self.people
            .teams
            .get(team)
            .is_some_and(|members| members.iter().any(|l| l.matches(login)))
    }

    pub fn is_bot(&self, login: &str) -> bool {
        self.bot.matches(login)
    }

    /// The authority for a class. A valid charter covers every class but the
    /// two about models; a missing entry means Tenir must ask.
    pub fn authority(&self, class: AuthorityClass) -> Authority {
        self.authority
            .get(&class)
            .copied()
            .unwrap_or(Authority::Ask)
    }

    /// The classes of change that this charter speaks about, in the order of
    /// [`AuthorityClass::ALL`]: a class about models only when the charter
    /// names it or lets models run.
    pub fn classes(&self) -> impl Iterator<Item = AuthorityClass> + '_ {
        let models = self.may_run.iter().any(|m| m.kind == WorkloadType::Model);
        AuthorityClass::ALL
            .into_iter()
            .filter(move |c| c.is_required() || models || self.authority.contains_key(c))
    }

    pub fn draft_allocation(&self) -> Option<&Allocation> {
        self.allocations
            .iter()
            .find(|(k, _)| k.as_str() == DRAFT)
            .map(|(_, a)| a)
    }

    pub fn team_allocation(&self, team: &Name) -> Option<&Allocation> {
        if team.as_str() == DRAFT {
            return None;
        }
        self.allocations.get(team)
    }

    /// The credential of the model `model` names, or the words for a charter
    /// that does not define it. The renderer and the gate both ask it here,
    /// so that they say the same.
    pub fn credential_of(&self, model: &Name) -> Result<&Credential, String> {
        self.credentials.get(model).ok_or_else(|| {
            format!("reach.model names {model}, which the charter's credentials do not define")
        })
    }

    pub fn allows(&self, kind: WorkloadType, sandbox: Sandbox) -> bool {
        self.may_run
            .iter()
            .any(|m| m.kind == kind && m.sandbox == sandbox)
    }

    /// Whether the charter lets `caller` be named as a caller of `team`'s
    /// agents, models and services: a workload of the team itself, with no
    /// entry in `callers`; otherwise one the team's entry names.
    pub fn lets_call(&self, team: &Name, caller: &Caller) -> bool {
        caller.team() == Some(team) || self.callers.get(team).is_some_and(|c| c.allow(caller))
    }
}

impl Validate for Charter {
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Errors::default();
        let is_team = |name: &Name| self.people.teams.contains_key(name);

        if self.people.ops.is_empty() {
            errors.push("people.ops", "at least one person must be ops");
        }
        let mut bot_check = |field: String, login: &Login| {
            if login.matches(self.bot.as_str()) {
                errors.push(
                    field,
                    format!("{login} is the bot, and Tenir cannot approve its own changes"),
                );
            }
        };
        for (i, login) in self.people.ops.iter().enumerate() {
            bot_check(format!("people.ops[{i}]"), login);
        }
        for (team, members) in &self.people.teams {
            for (i, login) in members.iter().enumerate() {
                bot_check(format!("people.teams.{team}[{i}]"), login);
            }
        }
        duplicates(&mut errors, "people.ops", &self.people.ops);
        for (team, members) in &self.people.teams {
            let field = format!("people.teams.{team}");
            if team.as_str() == DRAFT {
                errors.push(
                    &field,
                    "draft names the draft allocation and cannot be a team",
                );
            }
            if members.is_empty() {
                errors.push(&field, "a team needs at least one member");
            }
            duplicates(&mut errors, &field, members);
        }

        if self.may_run.is_empty() {
            errors.push("mayRun", "at least one kind of workload must be allowed");
        }
        let kinds: Vec<_> = self.may_run.iter().map(|m| (m.kind, m.sandbox)).collect();
        duplicates(&mut errors, "mayRun", &kinds);
        for (i, entry) in self.may_run.iter().enumerate() {
            let sandbox = entry.kind.sandbox();
            if entry.sandbox != sandbox {
                errors.push(
                    format!("mayRun[{i}].sandbox"),
                    format!(
                        "{}: write {{ type: {}, sandbox: {} }}",
                        match entry.kind {
                            WorkloadType::Task =>
                                "a task runs a team's code, and only in a gVisor sandbox",
                            WorkloadType::Agent =>
                                "an agent runs a team's code, and only in a gVisor sandbox",
                            WorkloadType::Model =>
                                "a model's server runs none of the team's code, and runs outside a sandbox",
                            WorkloadType::Service =>
                                "a service runs a team's code with no sandbox around it, and in no other way",
                        },
                        entry.kind,
                        sandbox.as_str()
                    ),
                );
            }
        }
        self.validate_gpus(&mut errors);

        for (key, allocation) in &self.allocations {
            let field = format!("allocations.{key}");
            let draft = key.as_str() == DRAFT;
            if !draft && !is_team(key) {
                errors.push(&field, format!("{key} is not a team under people.teams"));
            }
            if allocation.cpu.millis() == 0 {
                errors.push(format!("{field}.cpu"), "must be more than zero");
            }
            if allocation.memory.millis() == 0 {
                errors.push(format!("{field}.memory"), "must be more than zero");
            }
            if allocation.at_once == 0 {
                errors.push(format!("{field}.atOnce"), "must be at least 1");
            }
            match &allocation.expires_after {
                Some(_) if !draft => errors.push(
                    format!("{field}.expiresAfter"),
                    "only the draft allocation expires",
                ),
                Some(d) if d.seconds() == 0 => {
                    errors.push(format!("{field}.expiresAfter"), "must be longer than zero");
                }
                _ => {}
            }
            match allocation.sessions {
                Some(_) if draft => errors.push(
                    format!("{field}.sessions"),
                    "only a team's allocation caps sessions",
                ),
                Some(0) => errors.push(format!("{field}.sessions"), "must be at least 1"),
                _ => {}
            }
            self.validate_gpu_share(&mut errors, &field, draft, allocation);
        }

        for (team, callers) in &self.callers {
            let field = format!("callers.{team}");
            if !is_team(team) {
                errors.push(&field, format!("{team} is not a team under people.teams"));
            }
            for (i, other) in callers.teams.iter().enumerate() {
                if !is_team(other) {
                    errors.push(
                        format!("{field}.teams[{i}]"),
                        format!("{other} is not a team under people.teams"),
                    );
                }
            }
            duplicates(&mut errors, &format!("{field}.teams"), &callers.teams);
            duplicates(
                &mut errors,
                &format!("{field}.namespaces"),
                &callers.namespaces,
            );
        }

        for (team, reach) in &self.reach {
            let field = format!("reach.{team}");
            if !is_team(team) {
                errors.push(&field, format!("{team} is not a team under people.teams"));
            }
            duplicates(
                &mut errors,
                &format!("{field}.credentials"),
                &reach.credentials,
            );
            duplicates(&mut errors, &format!("{field}.hosts"), &reach.hosts);
        }

        for (name, credential) in &self.credentials {
            let field = format!("credentials.{name}");
            let token = |s: &str| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            };
            if !token(&credential.header) {
                errors.push(format!("{field}.header"), "must be an HTTP header name");
            }
            if !is_secret_key(&credential.key) {
                errors.push(format!("{field}.key"), "must be a Secret key");
            }
            if credential.prefix.chars().any(char::is_control) {
                errors.push(
                    format!("{field}.prefix"),
                    "must not hold control characters",
                );
            }
            if let Some(env) = &credential.env {
                let valid = env.bytes().enumerate().all(|(i, b)| {
                    b.is_ascii_uppercase() || b == b'_' || (i > 0 && b.is_ascii_digit())
                });
                if env.is_empty() || !valid {
                    errors.push(
                        format!("{field}.env"),
                        "must be an environment variable such as OPENAI_API_KEY",
                    );
                }
            }
        }

        for class in AuthorityClass::ALL {
            if class.is_required() && !self.authority.contains_key(&class) {
                errors.push(
                    format!("authority.{class}"),
                    "missing: the authority table must cover every class",
                );
            }
        }

        let mut pinned = BTreeSet::new();
        for (i, pin) in self.pins.iter().enumerate() {
            if pin.version.trim().is_empty() {
                errors.push(format!("pins[{i}].version"), "must not be empty");
            }
            if !pinned.insert(&pin.component) {
                errors.push(
                    format!("pins[{i}].component"),
                    format!("{} is pinned more than once", pin.component),
                );
            }
        }

        for team in self.notify.teams.keys() {
            if !is_team(team) {
                errors.push(
                    format!("notify.teams.{team}"),
                    format!("{team} is not a team under people.teams"),
                );
            }
        }

        if let Some(slack) = &self.slack {
            if slack.channels.is_empty() {
                errors.push("slack.channels", "at least one channel must be named");
            }
            duplicates(&mut errors, "slack.channels", &slack.channels);
        }

        if let Some(SnapshotStorage::Settings(settings)) = &self.snapshot_storage {
            for (field, problem) in settings.problems() {
                errors.push(format!("snapshotStorage.{field}"), problem);
            }
        }

        if self.registry.is_some() && self.must_reuse.registry.is_some() {
            errors.push(
                "mustReuse.registry",
                "is the older form of registry: name the registry under registry alone",
            );
        }

        if let Some(size) = self.database_volume.as_ref().and_then(|v| v.size.as_ref())
            && let Some(problem) = DatabaseVolume::size_problem(size)
        {
            errors.push("databaseVolume.size", problem);
        }

        errors.into_vec()
    }
}

impl Charter {
    /// What is wrong with the types of GPU that the charter describes.
    fn validate_gpus(&self, errors: &mut Errors) {
        for (name, gpu) in &self.gpus {
            let field = format!("gpus.{name}");
            if gpu.nodes.is_empty() {
                errors.push(
                    format!("{field}.nodes"),
                    "must name at least one label of the nodes that have this GPU, such as cloud.google.com/gke-accelerator: nvidia-h100-80gb",
                );
            }
            for (key, value) in &gpu.nodes {
                if !is_label_key(key) {
                    errors.push(
                        format!("{field}.nodes.{key}"),
                        format!("{key:?} is not the name of a node's label, such as cloud.google.com/gke-accelerator"),
                    );
                } else if !is_label_value(value) {
                    errors.push(
                        format!("{field}.nodes.{key}"),
                        format!("{value:?} is not a label's value: at most 63 letters, digits, '-', '_' and '.', starting and ending with a letter or a digit"),
                    );
                }
            }
            // Two types on the same nodes would count one GPU twice.
            if let Some((other, _)) = self
                .gpus
                .iter()
                .take_while(|(other, _)| *other != name)
                .find(|(_, other)| !gpu.nodes.is_empty() && other.nodes == gpu.nodes)
            {
                errors.push(
                    format!("{field}.nodes"),
                    format!("are the nodes of {other} too: give each type a label that only its own nodes have"),
                );
            }
            // An amount with its unit forgotten, or with another one's.
            for (key, amount) in [
                ("memory", &gpu.memory),
                ("memoryPerGpu", &gpu.memory_per_gpu),
            ] {
                if amount < &Quantity::parse("1Gi").expect("a quantity") {
                    errors.push(
                        format!("{field}.{key}"),
                        format!(
                            "{} is less than 1Gi: write the unit too, such as 79Gi",
                            amount.as_str()
                        ),
                    );
                }
            }
            let cpu = &gpu.cpu_per_gpu;
            if cpu.millis() == 0 {
                errors.push(format!("{field}.cpuPerGpu"), "must be more than zero");
            } else if cpu >= &Quantity::parse("1k").expect("a quantity") {
                errors.push(
                    format!("{field}.cpuPerGpu"),
                    format!(
                        "{} is an amount of memory: CPU is counted in cores, such as \"20\"",
                        cpu.as_str()
                    ),
                );
            }
            if gpu.per_node == 0 {
                errors.push(format!("{field}.perNode"), "must be at least 1");
            }
        }
    }

    /// What is wrong with the GPUs of one allocation, at `field`, and with
    /// what its proofs may cost.
    fn validate_gpu_share(
        &self,
        errors: &mut Errors,
        field: &str,
        draft: bool,
        allocation: &Allocation,
    ) {
        if draft {
            if !allocation.gpus.is_empty() {
                errors.push(
                    format!("{field}.gpus"),
                    "only a team's allocation has GPUs: a draft holds none",
                );
            }
            if allocation.proofs.is_some() {
                errors.push(
                    format!("{field}.proofs"),
                    "only a team's allocation says what proofs may cost",
                );
            }
            return;
        }
        for (gpu, count) in &allocation.gpus {
            let field = format!("{field}.gpus.{gpu}");
            if !self.gpus.contains_key(gpu) {
                errors.push(
                    &field,
                    format!(
                        "the charter does not say what {gpu} is: describe it under gpus, {}",
                        match self.gpus.keys().map(Name::as_str).collect::<Vec<_>>() {
                            known if known.is_empty() => "which has none yet".to_owned(),
                            known => format!("or use one that is there: {}", known.join(", ")),
                        }
                    ),
                );
            }
            if *count == 0 {
                errors.push(
                    &field,
                    "must be at least 1: leave out a type the team has none of",
                );
            }
        }
        if let Some(proofs) = &allocation.proofs {
            if allocation.gpus.is_empty() {
                errors.push(
                    format!("{field}.proofs"),
                    "only a team with GPUs has models to prove: give it some under gpus, or remove proofs",
                );
            }
            if proofs.gpu_hours_per_week == 0 {
                errors.push(
                    format!("{field}.proofs.gpuHoursPerWeek"),
                    "must be at least 1: no model is kept without a proof",
                );
            }
        }
    }
}

fn duplicates<T: Ord + fmt::Debug>(errors: &mut Errors, field: &str, items: &[T]) {
    let mut seen = BTreeSet::new();
    for (i, item) in items.iter().enumerate() {
        if !seen.insert(item) {
            errors.push(
                format!("{field}[{i}]"),
                format!("{item:?} appears more than once"),
            );
        }
    }
}
