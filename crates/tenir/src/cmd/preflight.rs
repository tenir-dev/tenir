// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir preflight`: what the cluster offers, against what the platform
//! needs, and against the room it needs as a whole, the worker pool that the
//! charter's allocations make room for included. It reads the cluster
//! through a client that can only read. Of the registry it checks what it
//! can judge without a credential of its own: that one is named for wrapped
//! images, that each Secret the charter names for it is in Tenir's
//! namespace, from its metadata alone, and what a pull as anyone answers,
//! which never decides. Of the store for snapshots it checks
//! what it can judge without knowing the store: that the settings say where
//! snapshots go, and that the Secret its plugin reads is in Agent
//! Substrate's namespace, from its metadata alone. The first snapshot that
//! Agent Substrate writes proves the store works.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use tenir_cluster::collect::{Collection, Installed, Reading};
use tenir_cluster::for_models::{Seen as SeenForModels, There};
use tenir_cluster::{Ask, Collector, Reader};
use tenir_oci::registry::{Access, CredentialSource, Probe, ProbeReport};
use tenir_packs::index::WORKER_POOL;
use tenir_packs::needs::{
    CERT_MANAGER, KEDA, KSERVE, MODEL_DOOR, Needs, PROMETHEUS, only_for_models,
};
use tenir_packs::requirements::{
    Capacity, HeldBack, NamedObject, Node, RegistryAccess, Running, ServerVersion,
    SnapshotStorageSeen, StorageClass,
};
use tenir_packs::sizing::{self, PoolSize};
use tenir_packs::{Finding, Index, Observations, Pack, Status, evaluate, platform_room};
use tenir_record::Name;
use tenir_record::charter::{Charter, DRAFT, DatabaseVolume, SnapshotStorage, WorkloadType};

use super::exit::OrUnread as _;
use super::snapshot_storage::SnapshotStorageArgs;
use gpus::Said;

pub(crate) mod gpus;

#[derive(Debug, clap::Args)]
pub struct Preflight {
    /// The kubeconfig to read the cluster through. Without it, the one kubectl would use.
    #[arg(long)]
    pub kubeconfig: Option<PathBuf>,
    /// The context in the kubeconfig. Without it, its current context.
    #[arg(long)]
    pub context: Option<String>,
    /// The registry path Tenir pushes wrapped images to, as the charter's
    /// registry.wraps names it, such as registry.example.com/acme/agents.
    /// Preflight asks it for a pull as anyone, which never decides.
    #[arg(long, value_name = "PATH")]
    pub registry: Option<String>,
    /// The Secret in Tenir's namespace that the wrap Jobs push with, as the
    /// charter's registry.pushSecret names it. Preflight checks that it is
    /// there and never reads it. Default: tenir-registry-push.
    #[arg(long, value_name = "NAME", requires = "registry")]
    pub push_secret: Option<String>,
    /// The Secret the keeper reads the registry with, as registry.readSecret
    /// names it, checked in the same way.
    #[arg(long, value_name = "NAME", requires = "registry")]
    pub read_secret: Option<String>,
    /// The pull secret that Tenir's service accounts name, as
    /// registry.pullSecret names it, checked in the same way.
    #[arg(long, value_name = "NAME", requires = "registry")]
    pub pull_secret: Option<String>,
    /// Agent Substrate's storage settings, its object-store plugin's
    /// environment and the Secret it reads, as the charter's
    /// snapshotStorage names them. Preflight checks that
    /// storage.snapshotLocation is given and that the Secret is in
    /// ate-system, and nothing more.
    #[command(flatten)]
    pub snapshot_storage: SnapshotStorageArgs,
    /// The size of Agent Substrate's database volume, such as 100Gi, as the
    /// charter's databaseVolume names it. Preflight tells it, since a
    /// cloud's disk quota must allow it. Without it, 500Gi.
    #[arg(long, value_name = "SIZE")]
    pub database_volume_size: Option<String>,
    /// The StorageClass of Agent Substrate's database volume, as the
    /// charter's databaseVolume names it: preflight checks that the cluster
    /// has it. Without it, the cluster's default.
    #[arg(long, value_name = "CLASS")]
    pub database_storage_class: Option<String>,
    /// The charter to judge with, such as charter/lab.yaml. Preflight judges
    /// the packs that the workload types in its mayRun need, counts the
    /// worker pool that its allocations make room for, in the room the
    /// platform needs, and judges its databaseVolume, its registry and its
    /// snapshotStorage, each in either form. Without it, every pack is judged
    /// but those that only models need, and the pool is counted at its least,
    /// one worker for AX's canary.
    #[arg(
        long,
        value_name = "FILE",
        conflicts_with_all = [
            "database_volume_size",
            "database_storage_class",
            "snapshot_setting",
            "snapshot_plugin_env",
            "snapshot_secret",
            "registry",
        ]
    )]
    pub charter: Option<PathBuf>,
    /// Judge observations saved from an earlier run instead of reading the cluster.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["kubeconfig", "context", "registry", "snapshot_setting", "snapshot_plugin_env", "snapshot_secret"])]
    pub observations: Option<PathBuf>,
    /// Print the report as JSON.
    #[arg(long)]
    pub json: bool,
}

/// What preflight read: the cluster's facts, the registry and its Secrets,
/// and what is given for snapshots.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Observed {
    pub collection: Collection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<RegistrySeen>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_storage: Option<StorageSeen>,
    /// What the cluster has of what models run on, or why it could not be
    /// read, where the charter allows models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_models: Option<Reading<SeenForModels>>,
}

/// What is given for snapshots: where they go, and the Secret named, with
/// whether it is in `ate-system`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageSeen {
    /// `storage.snapshotLocation`, when it is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<SecretSeen>,
}

/// The registry named for wrapped images: what a pull as anyone answered,
/// and the Secrets the charter names for it, each with whether it is there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistrySeen {
    /// The registry path, the charter's `registry.wraps`.
    pub wraps: String,
    /// The charter's `registry.mirror`, which preflight passes on to the
    /// charter and does not read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror: Option<String>,
    /// The Secrets as the charter's `registry` names them, by their roles;
    /// none for the older `mustReuse.registry`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_secret: Option<String>,
    /// What the pull as anyone answered, when it answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<ProbeReport>,
    /// Why the pull as anyone got no answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unanswered: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<SecretSeen>,
}

/// What preflight asks of the registry: where wrapped images go, and the
/// Secrets the charter names for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RegistryAsk {
    pub wraps: String,
    /// The charter's `registry`, when it names its Secrets.
    pub named: Option<tenir_record::charter::Registry>,
}

impl RegistryAsk {
    /// What the charter's registry asks: the Secrets of its `registry`, and
    /// none for the older `mustReuse.registry`, whose Secrets were
    /// onboarding's own.
    pub fn of(registry: tenir_record::charter::RegistryUse<'_>) -> Self {
        use tenir_record::charter::RegistryUse;
        Self {
            wraps: registry.wraps().to_string(),
            named: match registry {
                RegistryUse::Named(named) => Some(named.clone()),
                RegistryUse::Older(_) => None,
            },
        }
    }

    /// The Secrets to look for, each once: those the charter's `registry`
    /// names, or for the older `mustReuse.registry` the one the wrap Jobs
    /// push with, which onboarding wrote then.
    fn secrets(&self) -> Vec<String> {
        use tenir_record::charter::RegistryUse;
        match &self.named {
            Some(named) => RegistryUse::Named(named)
                .named_secrets()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            None => vec![RegistryUse::OLDER_PUSH_SECRET.to_owned()],
        }
    }
}

/// A Secret named for the object-store plugin or the registry, and whether
/// it is there, as its metadata says; never what it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretSeen {
    pub name: String,
    /// Agent Substrate's namespace, where the plugin reads it.
    #[serde(default = "default_namespace")]
    pub namespace: String,
    /// Whether it is there; `None` when that could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found: Option<bool>,
    /// Why whether it is there is not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unknown: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    summary: Summary,
    findings: Vec<Finding>,
    gitops: GitOps,
    platform: Vec<Component>,
    /// What models bring to the cluster, in one line, where the charter
    /// allows them.
    #[serde(skip_serializing_if = "Option::is_none")]
    models: Option<String>,
    observed: Observed,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    met: usize,
    not_met: usize,
    unknown: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitOps {
    /// `argo-cd`, `flux`, `argo-cd-and-flux` or `none`.
    engine: &'static str,
    found: Vec<Component>,
    note: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Component {
    name: &'static str,
    namespace: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    workloads: usize,
    ready: usize,
}

/// Exits with 0 when nothing is not met, 1 when something is, and 66 when
/// the cluster or the observations cannot be read.
pub fn run(args: &Preflight) -> anyhow::Result<ExitCode> {
    let charter = args
        .charter
        .as_deref()
        .map(read_charter)
        .transpose()
        .or_unread()?;
    let volume = match &charter {
        Some(charter) => charter.database_volume.clone(),
        None => super::init::database_volume(
            args.database_volume_size.as_deref(),
            args.database_storage_class.as_deref(),
        )?,
    };
    let needs = charter.as_ref().map(|charter| needs_of(charter, Needs::of));
    let pool = charter
        .as_ref()
        .zip(needs.as_ref())
        .map(|(charter, needs)| pool_of(charter, needs));
    let storage = storage_of(charter.as_ref(), &args.snapshot_storage)?;
    // The registry named for wrapped images: the charter's, in either
    // form, or the flags'.
    let registry = match &charter {
        Some(charter) => charter.registry().map(RegistryAsk::of),
        None => super::registry_secrets::registry(
            args.registry.as_deref(),
            None,
            args.push_secret.as_deref(),
            args.read_secret.as_deref(),
            args.pull_secret.as_deref(),
        )?
        .as_ref()
        .map(|registry| RegistryAsk::of(tenir_record::charter::RegistryUse::Named(registry))),
    };
    let judging = Judging {
        volume: volume.as_ref(),
        pool: pool.as_ref(),
        needs: needs.as_ref(),
        charter: charter.as_ref(),
        said: Said::InCharter,
    };
    let observed = match &args.observations {
        Some(file) => {
            let text = std::fs::read_to_string(file)
                .with_context(|| format!("reading {}", file.display()))
                .or_unread()?;
            serde_json::from_str(&text)
                .with_context(|| format!("reading observations from {}", file.display()))
                .or_unread()?
        }
        None => tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("starting the async runtime")?
            .block_on(observe(
                args,
                registry.as_ref(),
                storage.as_ref(),
                judging.models(),
            ))
            .or_unread()?,
    };
    let index = super::packs()?;
    let report = report(&index, observed, judging);
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", text(&report));
    }
    Ok(if report.summary.not_met > 0 {
        ExitCode::from(super::exit::FAILED)
    } else {
        ExitCode::SUCCESS
    })
}

/// What the types that `charter` allows need, by `table`: a Prometheus of the
/// cluster's that it names stands in for Tenir's.
fn needs_of(charter: &Charter, table: impl Fn(Vec<WorkloadType>) -> Needs) -> Needs {
    let needs = table(charter.may_run.iter().map(|m| m.kind).collect());
    if charter.must_reuse.prometheus.is_some() {
        needs.but(PROMETHEUS)
    } else {
        needs
    }
}

/// Where snapshots go: the charter's, in either form, or else the flags'.
fn storage_of(
    charter: Option<&Charter>,
    flags: &SnapshotStorageArgs,
) -> anyhow::Result<Option<SnapshotStorage>> {
    Ok(match charter {
        Some(charter) => charter.snapshot_storage.clone(),
        None => flags.storage()?.map(SnapshotStorage::Settings),
    })
}

/// The charter in `file`, read as the gate reads it.
pub(crate) fn read_charter(file: &Path) -> anyhow::Result<Charter> {
    let text =
        std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    tenir_record::parse::from_yaml(&text).map_err(|errors| {
        anyhow::anyhow!(
            "{} is not a charter: {}",
            file.display(),
            errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        )
    })
}

/// The worker pool that the charter's allocations make room for: its
/// teams' and its draft's. It follows the planner's rule (`tenir-keeper`'s
/// `plan`): the planner builds a pool when the record holds a workload of a
/// type that runs in one, as `needs` says, and counts every accepted
/// workload's allocation in it, an agent's `atOnce` sessions as a task's
/// runs. Preflight judges before any workload is accepted, so it reads what
/// the charter allows instead: a charter that lets such a type run is
/// counted from its teams' allocations and its draft's, as a charter of
/// tasks has always been, because a team's
/// allocation is the share that its agents' running sessions are counted
/// against, as its tasks' runs are. A charter that lets no such type run has
/// no pool: one of no workers.
///
/// For a charter that lets agents run the count is an estimate, and the pool
/// says so: a team's `atOnce` counts its tasks' runs, and the planner
/// counts each accepted agent's own `atOnce`, which the gate holds to the
/// team's CPU and memory alone. Agents with many small sessions need more
/// workers than the charter's `atOnce` says. The count is the same as for
/// tasks; the pool carries only the words.
pub(crate) fn pool_of(charter: &Charter, needs: &Needs) -> PoolSize {
    if !needs.contains(WORKER_POOL) {
        return PoolSize {
            replicas: 0,
            ..sizing::charter_pool([], None)
        };
    }
    let mut size = sizing::charter_pool(
        charter
            .allocations
            .iter()
            .filter(|(name, _)| name.as_str() != DRAFT)
            .map(|(_, allocation)| allocation),
        charter.draft_allocation(),
    );
    size.estimated = charter
        .may_run
        .iter()
        .any(|m| matches!(m.kind, WorkloadType::Agent));
    size
}

/// What preflight judges with, from the charter: Agent Substrate's database
/// volume, the worker pool that its allocations make room for, and what the
/// types in its `mayRun` need. Without a pool, the pool is counted at its
/// least; without needs, every pack of the release is judged.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Judging<'a> {
    pub volume: Option<&'a DatabaseVolume>,
    pub pool: Option<&'a PoolSize>,
    pub needs: Option<&'a Needs>,
    /// The charter itself, for what it says of the packs that models run on.
    pub charter: Option<&'a Charter>,
    /// Where the person says what the charter has of GPUs.
    pub said: Said,
}

impl Judging<'_> {
    /// Whether the platform will hold `pack`.
    fn needs(&self, pack: &Pack) -> bool {
        self.needs
            .is_none_or(|needs| needs.contains(pack.name.as_str()))
    }

    /// Whether the charter allows models, in a build that serves them.
    fn models(&self) -> bool {
        self.needs.is_some_and(|needs| needs.contains(KSERVE))
    }
}

async fn observe(
    args: &Preflight,
    registry: Option<&RegistryAsk>,
    storage: Option<&SnapshotStorage>,
    models: bool,
) -> anyhow::Result<Observed> {
    let reader = match (&args.kubeconfig, &args.context) {
        (Some(path), context) => Reader::from_kubeconfig(path, context.as_deref()).await?,
        (None, Some(context)) => Reader::from_default_kubeconfig(Some(context)).await?,
        (None, None) => Reader::infer().await?,
    };
    // A report without a charter is what a charter for models is drafted from.
    let nodes = models || tenir_charter::models::SERVED;
    let mut observed = collected(&reader, registry, storage, nodes).await?;
    if models {
        observed.for_models = Some(for_models(&reader).await?);
    }
    Ok(observed)
}

/// What the cluster has of what models run on, read as the keeper reads it.
async fn for_models(reader: &Reader) -> anyhow::Result<Reading<SeenForModels>> {
    let asked = tenir_keeper::for_models::asked(&super::packs()?, "argocd");
    Ok(
        match tenir_cluster::for_models::read(reader, &asked).await {
            Ok(seen) => Reading::Value(seen),
            Err(why) => Reading::Unread(why),
        },
    )
}

/// What a cluster offers, read through `reader`; the registry named for
/// wrapped images, when one is, as a pull as anyone answers, with whether
/// each Secret named for it is in Tenir's namespace; and what `storage`
/// gives for snapshots, in either of the charter's forms, with whether the
/// Secret its plugin reads is in Agent Substrate's namespace: the one it
/// names, or `ate-snapshot-store-keys` for the bucket of 0.8.0 and 0.8.1.
pub(crate) async fn collect(
    reader: &Reader,
    registry: Option<&RegistryAsk>,
    storage: Option<&SnapshotStorage>,
) -> anyhow::Result<Observed> {
    collected(reader, registry, storage, false).await
}

/// The same for a cluster for models: what a model asks of the nodes, and what
/// the cluster has of what models run on.
pub(crate) async fn collect_for_models(
    reader: &Reader,
    registry: Option<&RegistryAsk>,
) -> anyhow::Result<Observed> {
    let mut observed = collected(reader, registry, None, true).await?;
    observed.for_models = Some(for_models(reader).await?);
    Ok(observed)
}

/// The same for a cluster whose purpose is not known yet, with its GPU nodes.
pub(crate) async fn collect_with_gpus(
    reader: &Reader,
    registry: Option<&RegistryAsk>,
    storage: Option<&SnapshotStorage>,
) -> anyhow::Result<Observed> {
    collected(reader, registry, storage, true).await
}

/// What a charter for models needs, whether this build serves them or not:
/// onboarding asks that once, before it reads anything.
pub(crate) fn needs_of_models(charter: &Charter) -> Needs {
    needs_of(charter, |kinds| {
        Needs::by(tenir_packs::needs::as_if_models_were_served, kinds)
    })
}

/// What preflight judges a cluster for models with.
pub(crate) fn judging_models<'a>(
    charter: &'a Charter,
    needs: &'a Needs,
    pool: &'a PoolSize,
    said: Said,
) -> Judging<'a> {
    Judging {
        volume: None,
        pool: Some(pool),
        needs: Some(needs),
        charter: Some(charter),
        said,
    }
}

/// The same, with what a model asks of the nodes where `models` are allowed.
async fn collected(
    reader: &Reader,
    registry: Option<&RegistryAsk>,
    storage: Option<&SnapshotStorage>,
    models: bool,
) -> anyhow::Result<Observed> {
    let index = super::packs()?;
    let mut ask = Ask {
        pods_in: pack_namespaces(&index).into_keys().collect(),
        for_models: models,
        ..Ask::default()
    };
    for pack in index.packs() {
        for requirement in &pack.requires {
            if let tenir_packs::Check::ApiResources { group, .. } = &requirement.check
                && !ask.api_groups.contains(group)
            {
                ask.api_groups.push(group.clone());
            }
        }
    }
    let collection = Collector::new(reader).collect(&ask).await;
    let registry = match registry {
        Some(ask) => {
            let probe = tenir_oci::probe(&Probe {
                repository: ask.wraps.clone(),
                image: None,
                push: false,
                credentials: CredentialSource::None,
            })
            .await;
            let mut secrets = Vec::new();
            for name in &ask.secrets() {
                let found = super::registry_secrets::secret_there(reader, name).await;
                secrets.push(SecretSeen {
                    name: name.clone(),
                    namespace: super::registry_secrets::namespace(),
                    found: found.as_ref().ok().copied(),
                    unknown: found.err(),
                });
            }
            let named = ask.named.as_ref();
            Some(RegistrySeen {
                wraps: ask.wraps.clone(),
                mirror: named.and_then(|n| n.mirror.as_ref().map(ToString::to_string)),
                push_secret: named.map(|n| n.push_secret.to_string()),
                read_secret: named.and_then(|n| n.read_secret.as_ref().map(ToString::to_string)),
                pull_secret: named.and_then(|n| n.pull_secret.as_ref().map(ToString::to_string)),
                unanswered: probe.as_ref().err().map(|e| format!("{e:#}")),
                probe: probe.ok(),
                secrets,
            })
        }
        None => None,
    };
    let snapshot_storage = match storage {
        Some(storage) => Some(StorageSeen {
            location: storage.location(),
            secret: match storage.secret() {
                Some(name) => {
                    let found = super::snapshot_storage::secret_there(reader, name).await;
                    Some(SecretSeen {
                        name: name.to_owned(),
                        namespace: super::snapshot_storage::namespace(),
                        found: found.as_ref().ok().copied(),
                        unknown: found.err(),
                    })
                }
                None => None,
            },
        }),
        None => None,
    };
    Ok(Observed {
        collection,
        registry,
        snapshot_storage,
        for_models: None,
    })
}

fn default_namespace() -> String {
    "ate-system".to_owned()
}

/// What preflight judged, in short, for a command that reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Judged {
    pub met: usize,
    pub not_met: usize,
    pub unknown: usize,
    /// Each requirement not met, as `<pack>/<id>: <reason>`.
    pub not_met_reasons: Vec<String>,
    /// Each requirement that preflight could not check, as `<pack>/<id>`.
    pub not_checked: Vec<String>,
    /// The same, each with why.
    #[serde(skip)]
    pub not_checked_reasons: Vec<String>,
    /// Agent Substrate runs on the cluster already, so the volume of its
    /// database is made, and no size of it is left to choose.
    #[serde(skip)]
    pub database_runs: bool,
    /// The Secrets found missing that make a requirement not met, for the
    /// commands that make them.
    #[serde(skip)]
    pub missing_secrets: MissingSecrets,
}

impl Judged {
    /// The verdict in one line, with no full stop.
    pub fn line(&self) -> String {
        counts(self.met, self.not_met, &self.not_checked)
    }
}

/// How many requirements are met and not met, and which of them preflight
/// could not check: a number alone would read as a pass.
fn counts(met: usize, not_met: usize, not_checked: &[String]) -> String {
    let counts = format!(
        "{met} met, {not_met} not met, {} unknown",
        not_checked.len()
    );
    match not_checked {
        [] => counts,
        [one] => format!("{counts}: Tenir could not check {one}, so check it yourself"),
        [rest @ .., last] => format!(
            "{counts}: Tenir could not check {} and {last}, so check each yourself",
            rest.join(", ")
        ),
    }
}

/// The findings that preflight could not check, as `<pack>/<id>`.
fn not_checked(findings: &[Finding]) -> Vec<String> {
    findings
        .iter()
        .filter(|f| f.status == Status::Unknown)
        .map(|f| format!("{}/{}", f.pack, f.id))
        .collect()
}

/// The Secrets that preflight found missing, each of which alone makes a
/// requirement not met: those named for the registry, not in Tenir's
/// namespace, and the one the snapshot store's plugin reads, not in Agent
/// Substrate's. A Secret whose presence could not be read is not among
/// them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MissingSecrets {
    pub registry: Vec<String>,
    pub snapshot: Option<String>,
    /// How many of the requirements not met they make so: once they are
    /// made, these are met.
    pub not_met: usize,
}

impl MissingSecrets {
    /// The Secrets found missing in what was observed. The snapshot
    /// store's counts only when its location is given: without it, the
    /// requirement is not met for that.
    fn of(observed: &Observed) -> Self {
        let missing = |seen: &&SecretSeen| seen.found == Some(false);
        Self {
            registry: observed
                .registry
                .iter()
                .flat_map(|registry| &registry.secrets)
                .filter(missing)
                .map(|seen| seen.name.clone())
                .collect(),
            snapshot: observed
                .snapshot_storage
                .as_ref()
                .filter(|storage| storage.location.is_some())
                .and_then(|storage| storage.secret.as_ref())
                .filter(missing)
                .map(|seen| seen.name.clone()),
            not_met: 0,
        }
    }

    /// Whether the requirement of `check`, not met, is so for these
    /// Secrets alone.
    fn make_not_met(&self, check: &tenir_packs::Check) -> bool {
        match check {
            tenir_packs::Check::Registry => !self.registry.is_empty(),
            tenir_packs::Check::SnapshotStorage => self.snapshot.is_some(),
            _ => false,
        }
    }
}

/// The report of `tenir preflight --json` on what was observed, for the
/// charter's database volume and worker pool.
pub(crate) fn report_json(observed: Observed, judging: Judging<'_>) -> anyhow::Result<String> {
    let index = super::packs()?;
    Ok(serde_json::to_string_pretty(&report(
        &index, observed, judging,
    ))?)
}

/// The judgement of what was observed, for the charter's database volume
/// and worker pool.
pub(crate) fn judge(observed: Observed, judging: Judging<'_>) -> anyhow::Result<Judged> {
    let index = super::packs()?;
    let mut missing_secrets = MissingSecrets::of(&observed);
    let report = report(&index, observed, judging);
    let not_met: Vec<&Finding> = report
        .findings
        .iter()
        .filter(|f| f.status == Status::NotMet)
        .collect();
    missing_secrets.not_met = not_met
        .iter()
        .filter(|f| {
            index
                .packs()
                .filter(|pack| pack.name == f.pack)
                .flat_map(|pack| &pack.requires)
                .find(|requirement| requirement.id == f.id)
                .is_some_and(|requirement| missing_secrets.make_not_met(&requirement.check))
        })
        .count();
    Ok(Judged {
        met: report.summary.met,
        not_met: report.summary.not_met,
        unknown: report.summary.unknown,
        not_met_reasons: not_met
            .iter()
            .map(|f| format!("{}/{}: {}", f.pack, f.id, f.reason))
            .collect(),
        not_checked: not_checked(&report.findings),
        not_checked_reasons: report
            .findings
            .iter()
            .filter(|f| f.status == Status::Unknown)
            .map(|f| format!("{}/{}: {}", f.pack, f.id, f.reason))
            .collect(),
        database_runs: runs(&report.platform).any(|name| name == "agent-substrate"),
        missing_secrets,
    })
}

/// Judges the packs that the charter's workloads need. The registry is
/// judged whichever pack asks for it: Tenir copies the images of every type
/// there.
fn report(index: &Index, observed: Observed, judging: Judging<'_>) -> Report {
    // What the cluster has already of what models run on is used, so it has
    // nothing to meet. A charter that allows no model needs none of it.
    let models = judging
        .models()
        .then(|| for_models_judged(index, &observed, judging));
    // Models push no image and pull none that a registry of the person's has to
    // hold, so where only they run, a registry is judged once it is named.
    let no_registry = models.is_some() && observed.registry.is_none();
    let left_out = match &models {
        // KEDA comes later, and its line says so: what it needs is not judged
        // for the first model.
        Some(models) => models.theirs.iter().copied().chain([KEDA]).collect(),
        None => only_for_models(index),
    };
    let whole = index;
    let index = &index.without(&left_out);
    let observations = observations(index, &observed);
    let parameters = parameters(judging.volume);
    let none = BTreeMap::new();
    let mut findings: Vec<Finding> = index
        .packs()
        .flat_map(|pack| {
            let needed = judging.needs(pack);
            let registry = |id: &Name| {
                pack.requires
                    .iter()
                    .any(|r| r.id == *id && matches!(r.check, tenir_packs::Check::Registry))
            };
            evaluate(
                pack,
                &observations,
                parameters.get(pack.name.as_str()).unwrap_or(&none),
            )
            .into_iter()
            .filter(move |finding| needed || !no_registry && registry(&finding.id))
        })
        .collect();
    let installed: Vec<&Installed> = observed
        .collection
        .installed
        .iter()
        .filter_map(|f| f.value())
        .collect();
    let platform = platform(&installed);
    // A pack that runs has its database, so nothing is left to know of its
    // volume.
    for pack in index
        .packs()
        .filter(|p| runs(&platform).any(|name| name == p.name.as_str()))
    {
        for requirement in pack.requires.iter().filter(|r| r.claims.is_some()) {
            for finding in &mut findings {
                if finding.pack == pack.name && finding.id == requirement.id {
                    finding.status = Status::Met;
                    finding.reason = format!(
                        "{} runs already, and its database has its volume",
                        pack.name
                    );
                }
            }
        }
    }
    for finding in &mut findings {
        if finding.pack.as_str() == PROMETHEUS
            && finding.id.as_str() == "default-storage-class"
            && finding.status == Status::NotMet
        {
            finding.reason = tenir_keeper::plan::NO_STORAGE_CLASS.to_owned();
        }
    }
    let models = models.map(|mut models| {
        findings.append(&mut models.findings);
        if let Some(charter) = judging.charter {
            findings.extend(gpus::judged(charter, &observed.collection, judging.said));
        }
        let line = models_line(whole, &models, &findings, judging);
        match keda_line(whole, &observed, &observations) {
            Some(keda) => format!("{line}. {keda}"),
            None => line,
        }
    });
    // What is on the cluster already requests its room there already, in
    // observations that do not tell its pods apart.
    let there: Vec<&str> = platform.iter().map(|c| c.name).collect();
    findings.push(platform_room(
        index.packs().filter(|pack| judging.needs(pack)),
        &there,
        judging.pool,
        &observations,
    ));
    let mut summary = Summary::default();
    for finding in &findings {
        match finding.status {
            Status::Met => summary.met += 1,
            Status::NotMet => summary.not_met += 1,
            Status::Unknown => summary.unknown += 1,
        }
    }
    let crds: BTreeSet<&str> = observed
        .collection
        .crds
        .value()
        .map(|names| names.iter().map(String::as_str).collect())
        .unwrap_or_default();
    Report {
        summary,
        findings,
        gitops: gitops(&installed, &crds),
        platform,
        models,
        observed,
    }
}

/// What models run on, against what the cluster has of it.
struct ForModelsJudged {
    /// The packs that Tenir leaves out, since the cluster has its own.
    theirs: Vec<&'static str>,
    /// One for each that can neither be used nor installed.
    findings: Vec<Finding>,
    /// What of it the cluster has already.
    there: Vec<String>,
    /// Why Tenir installs nothing of it here, beyond the findings.
    also: Vec<String>,
}

/// The packs that models run on whose namespace goes with them, each with
/// that namespace. A cert-manager and a KServe are looked for on the whole
/// cluster too.
const OWN_NAMESPACES: [(&str, &str, &str); 3] = [
    (KSERVE, "kserve", "KServe"),
    (
        MODEL_DOOR,
        "tenir-models",
        "Tenir's door in front of models",
    ),
    (PROMETHEUS, "tenir-prometheus", "Tenir's Prometheus"),
];

fn for_models_judged(index: &Index, observed: &Observed, judging: Judging<'_>) -> ForModelsJudged {
    let mut judged = ForModelsJudged {
        theirs: Vec::new(),
        findings: Vec::new(),
        there: Vec::new(),
        also: Vec::new(),
    };
    let mut finding = |pack: &'static str, status: Status, reason: String| {
        judged.findings.push(Finding {
            pack: Name::new(pack).expect("a pack's name"),
            id: Name::new("one-there").expect("a valid name"),
            source: format!("the {pack} on the cluster, and what models need of it"),
            status,
            reason,
        });
    };
    match &observed.for_models {
        Some(Reading::Value(seen)) => {
            for (pack, what, there) in [
                (CERT_MANAGER, "cert-manager", &seen.cert_manager),
                (KSERVE, "KServe", &seen.kserve),
            ] {
                match there {
                    There::Nothing => {}
                    There::Tenirs => {
                        judged.theirs.push(pack);
                        judged.there.push(format!("Tenir's own {what}"));
                    }
                    There::Usable { version, namespace } => {
                        judged.theirs.push(pack);
                        judged
                            .there
                            .push(format!("{what} {version}, in namespace {namespace}"));
                        finding(
                            pack,
                            Status::Met,
                            format!(
                                "the cluster has {what} {version}, in namespace {namespace}, and Tenir uses it"
                            ),
                        );
                    }
                    There::Unusable(why) => {
                        judged.theirs.push(pack);
                        finding(pack, Status::NotMet, why.clone());
                    }
                }
            }
            for (pack, namespace, _) in OWN_NAMESPACES {
                if seen.namespaces.iter().any(|n| n == namespace)
                    && !judged.theirs.contains(&pack)
                    && judging.needs.is_none_or(|needs| needs.contains(pack))
                {
                    judged.theirs.push(pack);
                    finding(
                        pack,
                        Status::NotMet,
                        tenir_keeper::plan::taken_namespace(pack, namespace),
                    );
                }
            }
            if !seen.no_application.is_empty()
                && judging
                    .charter
                    .is_some_and(|charter| charter.must_reuse.gitops.is_some())
            {
                judged.also.push(format!(
                    "the cluster's own Argo CD has no {} {}, which `tenir install` prints for you to apply",
                    if seen.no_application.len() == 1 {
                        "application"
                    } else {
                        "applications"
                    },
                    seen.no_application.join(" and ")
                ));
            }
        }
        Some(Reading::Unread(why)) => finding(
            KSERVE,
            Status::Unknown,
            format!("whether the cluster has a cert-manager or a KServe could not be read: {why}"),
        ),
        None => finding(
            KSERVE,
            Status::Unknown,
            "whether the cluster has a cert-manager or a KServe was not read".to_owned(),
        ),
    }
    let namespaces = observed.collection.namespaces.value();
    let needed = |pack: &str| judging.needs.is_none_or(|needs| needs.contains(pack));
    for (pack, namespace, what) in OWN_NAMESPACES {
        if !needed(pack) || pack == KSERVE || judged.theirs.contains(&pack) {
            continue;
        }
        if namespaces.is_some_and(|all| all.iter().any(|n| n.name == namespace)) {
            judged.theirs.push(pack);
            judged.there.push(what.to_owned());
        }
    }
    // A pin counts for what Tenir would install, not for what is used.
    let today = jiff::Timestamp::now().strftime("%Y-%m-%d").to_string();
    let pins = judging.charter.iter().flat_map(|charter| &charter.pins);
    for pin in pins.filter(|p| {
        p.until
            .as_ref()
            .is_none_or(|u| u.as_str() >= today.as_str())
    }) {
        let pack = only_for_models(index)
            .into_iter()
            .filter(|pack| *pack == pin.component.as_str() && *pack != KEDA)
            .filter(|pack| needed(pack) && !judged.theirs.contains(pack))
            .find_map(|pack| index.get(pack));
        if let Some(pack) = pack.filter(|pack| pack.pin.version() != pin.version) {
            judged.also.push(format!(
                "the charter pins {} at {}, and this release serves models with {} alone",
                pack.name,
                pin.version,
                pack.pin.version()
            ));
        }
    }
    judged
}

/// What models bring to this cluster, in one line: what Tenir installs, and
/// what it finds there. Where one of the packs can neither be used nor
/// installed, `findings` or the judgement say why, and Tenir installs none.
fn models_line(
    index: &Index,
    judged: &ForModelsJudged,
    findings: &[Finding],
    judging: Judging<'_>,
) -> String {
    let mut packs = only_for_models(index);
    packs.retain(|pack| *pack != KEDA);
    let held: Vec<String> = findings
        .iter()
        .filter(|f| packs.contains(&f.pack.as_str()))
        // What the plan holds back too: one that is in the way or could not
        // be read, and no default StorageClass. That one is there and its
        // quota is not known keeps nothing back, nor does any other
        // requirement of these packs.
        .filter(|f| match f.id.as_str() {
            "one-there" => f.status != Status::Met,
            "default-storage-class" => f.status == Status::NotMet,
            _ => false,
        })
        .map(|f| format!("{}/{}", f.pack, f.id))
        .collect();
    let brought: Vec<String> = packs
        .into_iter()
        .filter(|pack| !judged.theirs.contains(pack))
        .filter_map(|name| index.get(name))
        .filter(|pack| judging.needs(pack))
        .map(|pack| {
            let what = match pack.name.as_str() {
                CERT_MANAGER => "cert-manager",
                KSERVE => "KServe",
                PROMETHEUS => "Prometheus",
                _ => "a door in front of models, Envoy",
            };
            let brings = match pack.name.as_str() {
                CERT_MANAGER => {
                    "kinds and a webhook for the whole cluster, and rights on every Secret"
                }
                KSERVE => {
                    "kinds and a webhook for the whole cluster, and a controller that reads every Secret"
                }
                PROMETHEUS => "a volume of 10Gi",
                _ => "the one address of every model",
            };
            format!("{what} {} ({brings})", pack.pin.version())
        })
        .collect();
    let there = (!judged.there.is_empty()).then(|| and(&judged.there));
    if !held.is_empty() || !judged.also.is_empty() {
        let mut why = judged.also.clone();
        if !held.is_empty() {
            why.push(format!("the reasons are above, at {}", and(&held)));
        }
        let mut line = format!(
            "Tenir installs nothing on this cluster as it is: {}",
            why.join("; ")
        );
        if let Some(there) = there {
            let _ = write!(line, ". There already: {there}");
        }
        return line;
    }
    match (brought.is_empty(), there) {
        (false, Some(there)) => format!(
            "Tenir installs {}, and uses what is there already: {there}",
            and(&brought)
        ),
        (false, None) => format!("Tenir installs {}", and(&brought)),
        (true, Some(there)) => {
            format!("Tenir installs nothing: what they run on is there already, {there}")
        }
        (true, None) => "Tenir installs nothing".to_owned(),
    }
}

/// What a model that may have more than one copy brings besides, and when, or
/// why it cannot. Nothing where the cluster could not be read: the findings say
/// that. It is no finding of its own, since a model with one copy needs none of
/// it.
fn keda_line(index: &Index, observed: &Observed, observations: &Observations) -> Option<String> {
    let Some(Reading::Value(seen)) = &observed.for_models else {
        return None;
    };
    let pack = index.get(KEDA)?;
    let taken = seen
        .namespaces
        .iter()
        .find(|namespace| namespace.as_str() == KEDA)
        .map(|namespace| tenir_keeper::plan::taken_namespace(KEDA, namespace));
    let findings = evaluate(pack, observations, &BTreeMap::new());
    // One that upstream has not tested it on yet does not stop it.
    let untested = findings
        .iter()
        .find(|f| f.id.as_str() == "kubernetes-version" && f.status == Status::Unknown)
        .map(|f| format!(". {}", f.reason))
        .unwrap_or_default();
    let unmet = || {
        let reasons: Vec<String> = findings
            .into_iter()
            .filter(|finding| finding.status == Status::NotMet)
            .map(|finding| finding.reason)
            .collect();
        (!reasons.is_empty()).then(|| {
            format!(
                "KEDA {} cannot be installed: {}",
                pack.pin.version(),
                reasons.join("; ")
            )
        })
    };
    let why = match &seen.keda {
        There::Usable { version, namespace } => {
            return Some(format!(
                "The first model that may have more than one copy is scaled by the cluster's own KEDA {version}, in namespace {namespace}"
            ));
        }
        There::Tenirs => return None,
        There::Unusable(why) => Some(why.clone()),
        There::Nothing => taken.or_else(unmet),
    };
    Some(match why {
        Some(why) => {
            format!("On this cluster as it is, no model may have more than one copy: {why}")
        }
        None => format!(
            "KEDA {} comes with the first model that may have more than one copy, and not before (kinds for the whole cluster, and the one API of its external metrics){untested}",
            pack.pin.version()
        ),
    })
}

/// `a, b and c`.
pub(crate) fn and(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The size of the volume that Agent Substrate's database asks for: the
/// one `volume` names, or the pack's default.
pub(crate) fn database_volume_size(volume: Option<&DatabaseVolume>) -> anyhow::Result<String> {
    let index = super::packs()?;
    let given = parameters(volume);
    index
        .packs()
        .filter(|pack| pack.name.as_str() == "agent-substrate")
        .flat_map(|pack| pack.requires.iter().map(move |r| (pack, r)))
        .find_map(|(pack, requirement)| {
            let claims = requirement.claims.as_ref()?;
            let given = given.get(pack.name.as_str());
            Some(claims.claim(pack, |name| given?.get(name).cloned()).size)
        })
        .context("the agent-substrate pack claims no volume")
}

/// The packs' parameters that the requirements are judged with, by pack,
/// as the keeper fills them from the charter: Agent Substrate's database
/// volume. The packs' defaults hold for the rest.
fn parameters(volume: Option<&DatabaseVolume>) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut substrate = BTreeMap::new();
    if let Some(volume) = volume {
        if let Some(size) = &volume.size {
            substrate.insert("databaseVolumeSize".to_owned(), size.to_string());
        }
        if let Some(class) = &volume.storage_class {
            substrate.insert("databaseStorageClass".to_owned(), class.to_string());
        }
    }
    BTreeMap::from([("agent-substrate".to_owned(), substrate)])
}

/// The namespaces that the packs' pods run in, each with its pack: the one
/// its parameter names by default, Agent Substrate's second one, which its
/// installer makes, and those of the packs whose namespace is fixed.
fn pack_namespaces(index: &Index) -> BTreeMap<String, String> {
    let named = index.packs().filter_map(|pack| {
        let namespace = super::install::namespace(index, pack.name.as_str());
        (!namespace.is_empty()).then(|| (namespace, pack.name.to_string()))
    });
    named
        .chain(
            [
                (super::install::POD_CERTIFICATES, "agent-substrate"),
                ("kserve", "kserve"),
                ("tenir-prometheus", "prometheus"),
            ]
            .map(|(namespace, pack)| (namespace.to_owned(), pack.to_owned())),
        )
        .collect()
}

/// What each pack's pods request already, by pack, and what those of them
/// that wait for a node ask in all.
fn running(
    index: &Index,
    collection: &Collection,
) -> Option<(BTreeMap<String, Running>, (u64, u64))> {
    let packs = pack_namespaces(index);
    let mut running: BTreeMap<String, Running> = BTreeMap::new();
    let mut waiting = (0, 0);
    for pods in collection.pods_in.as_ref()? {
        let Some(pack) = packs.get(&pods.namespace) else {
            continue;
        };
        let runs = running.entry(pack.clone()).or_default();
        runs.cpu_millis += u128::from(pods.running.cpu_millis);
        runs.memory_bytes += u128::from(pods.running.memory_bytes);
        runs.waiting |= pods.waiting.pods > 0;
        waiting.0 += pods.waiting.cpu_millis;
        waiting.1 += pods.waiting.memory_bytes;
    }
    Some((running, waiting))
}

fn observations(index: &Index, observed: &Observed) -> Observations {
    let collection = &observed.collection;
    let running = running(index, collection);
    // A platform's pod that waits for a node holds nothing yet: what it
    // asks is in the room its pack needs, and counts once.
    let waiting = running
        .as_ref()
        .map(|(_, asked)| *asked)
        .unwrap_or_default();
    let nodes = collection.nodes.value();
    let api_resources = collection.api_groups.value().and_then(|_| {
        let mut served: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for fact in &collection.api_resources {
            let resources = fact.value()?;
            served
                .entry(resources.group.clone())
                .or_default()
                .extend(resources.resources.iter().cloned());
        }
        Some(served)
    });
    let capacity = match (nodes, collection.pod_requests.value()) {
        (Some(nodes), Some(requests)) => {
            let schedulable = nodes.iter().filter(|n| n.schedulable);
            let (cpu, memory) = schedulable.fold((0u128, 0u128), |(cpu, memory), n| {
                (
                    cpu + u128::from(n.allocatable_cpu_millis),
                    memory + u128::from(n.allocatable_memory_bytes),
                )
            });
            Some(Capacity {
                allocatable_cpu_millis: cpu,
                allocatable_memory_bytes: memory,
                requested_cpu_millis: requests.cpu_millis.saturating_sub(waiting.0).into(),
                requested_memory_bytes: requests.memory_bytes.saturating_sub(waiting.1).into(),
                taking_pods: nodes.iter().filter(|n| n.schedulable).count(),
                held_back: nodes
                    .iter()
                    .filter(|n| !n.schedulable)
                    .map(|n| HeldBack {
                        node: n.name.clone(),
                        cordoned: n.cordoned,
                        taints: n.taints.clone(),
                    })
                    .collect(),
            })
        }
        _ => None,
    };
    Observations {
        kubernetes: collection
            .server
            .value()
            .and_then(|s| ServerVersion::parse(&s.major, &s.minor, &s.git_version)),
        api_resources,
        nodes: nodes.map(|nodes| {
            nodes
                .iter()
                .map(|n| Node {
                    name: n.name.clone(),
                    architecture: n.architecture.clone(),
                    kernel: n.kernel.clone(),
                })
                .collect()
        }),
        storage_classes: collection.storage_classes.value().map(|classes| {
            classes
                .iter()
                .map(|c| StorageClass {
                    name: c.name.clone(),
                    provisioner: c.provisioner.clone(),
                    default: c.default,
                })
                .collect()
        }),
        capacity,
        running: running.map(|(running, _)| running),
        registry: observed.registry.as_ref().map(|seen| RegistryAccess {
            registry: seen.wraps.clone(),
            anonymous_pull: match (&seen.probe, &seen.unanswered) {
                (Some(probe), _) => Some(anonymous_pull(probe)),
                (None, Some(why)) => Some(Err(why.clone())),
                (None, None) => None,
            },
            secrets: seen.secrets.iter().map(named_object).collect(),
        }),
        snapshot_storage: observed
            .snapshot_storage
            .as_ref()
            .map(|seen| SnapshotStorageSeen {
                location: seen.location.clone(),
                object: seen.secret.as_ref().map(named_object),
            }),
    }
}

/// A Secret as preflight saw it, as the requirements judge it.
fn named_object(named: &SecretSeen) -> NamedObject {
    NamedObject {
        name: named.name.clone(),
        namespace: named.namespace.clone(),
        found: named.found.ok_or_else(|| {
            named
                .unknown
                .clone()
                .unwrap_or_else(|| "it was not read".to_owned())
        }),
    }
}

/// What the pull as anyone answered: served, or a sign-in asked for, or why
/// there was no answer.
fn anonymous_pull(probe: &ProbeReport) -> Result<bool, String> {
    match &probe.anonymous_pull {
        Access::Allowed { .. } | Access::Missing => Ok(true),
        Access::Denied { .. } => Ok(false),
        Access::Unreachable { reason } | Access::Failed { reason } => Err(reason.clone()),
    }
}

fn component(
    name: &'static str,
    installed: &Installed,
    image: impl Fn(&str) -> bool,
) -> Option<Component> {
    let matching: Vec<_> = installed
        .workloads
        .iter()
        .filter(|w| w.images.iter().any(|i| image(&i.reference)))
        .collect();
    if matching.is_empty() {
        return None;
    }
    let mut versions: BTreeMap<&str, usize> = BTreeMap::new();
    for workload in &matching {
        for found in workload.images.iter().filter(|i| image(&i.reference)) {
            if let Some(version) = &found.version {
                *versions.entry(version.as_str()).or_default() += 1;
            }
        }
    }
    let version = versions
        .into_iter()
        .max_by_key(|(_, count)| *count)
        .map(|(v, _)| v.to_owned());
    Some(Component {
        name,
        namespace: installed.namespace.clone(),
        version,
        workloads: matching.len(),
        ready: matching
            .iter()
            .filter(|w| w.desired > 0 && w.ready >= w.desired)
            .count(),
    })
}

/// The components of the platform whose every workload is ready.
fn runs(platform: &[Component]) -> impl Iterator<Item = &'static str> {
    platform
        .iter()
        .filter(|c| c.workloads > 0 && c.ready == c.workloads)
        .map(|c| c.name)
}

fn platform(installed: &[&Installed]) -> Vec<Component> {
    let mut found = Vec::new();
    for namespace in installed {
        if namespace.namespace == "ate-system"
            && let Some(substrate) = component("agent-substrate", namespace, |r| {
                r.contains("/agent-substrate/substrate/")
            })
        {
            found.push(substrate);
        }
        if namespace.namespace == "ax-system"
            && let Some(ax) = component("ax", namespace, |r| r.contains("ax-server"))
        {
            found.push(ax);
        }
    }
    found
}

fn gitops(installed: &[&Installed], crds: &BTreeSet<&str>) -> GitOps {
    let in_namespace = |namespace: &str, name: &'static str, image: &dyn Fn(&str) -> bool| {
        installed
            .iter()
            .find(|i| i.namespace == namespace)
            .and_then(|i| component(name, i, image))
    };
    let argo = in_namespace("argocd", "argo-cd", &|r| r.contains("argoproj/argocd"));
    let flux = in_namespace("flux-system", "flux", &|r| r.contains("fluxcd/"));
    let argo_found = argo.is_some() || crds.contains("applications.argoproj.io");
    let flux_found = flux.is_some() || crds.contains("kustomizations.kustomize.toolkit.fluxcd.io");
    let found: Vec<Component> = argo.into_iter().chain(flux).collect();
    let (engine, note) = match (argo_found, flux_found) {
        (true, false) => ("argo-cd", "Tenir drives the Argo CD that is there.".to_owned()),
        (true, true) => ("argo-cd-and-flux", "Tenir drives Argo CD, and leaves Flux alone.".to_owned()),
        (false, true) => (
            "flux",
            "Tenir drives Argo CD only for now. Options: install Argo CD next to Flux for the paths Tenir writes, \
             or wait for a Flux adapter."
                .to_owned(),
        ),
        (false, false) => ("none", "No GitOps engine found: the platform build installs Argo CD.".to_owned()),
    };
    GitOps {
        engine,
        found,
        note,
    }
}

fn text(report: &Report) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Requirements");
    for f in &report.findings {
        let _ = writeln!(
            out,
            "  {:<8} {}/{}: {}. Source: {}",
            f.status, f.pack, f.id, f.reason, f.source
        );
    }
    let _ = writeln!(
        out,
        "\nGitOps engine: {}",
        described(&report.gitops.found, "none found")
    );
    let _ = writeln!(out, "  {}", report.gitops.note);
    let _ = writeln!(
        out,
        "\nPlatform already there: {}",
        described(&report.platform, "none")
    );
    if let Some(models) = &report.models {
        let _ = writeln!(out, "\nFor models: {models}.");
    }
    let s = &report.summary;
    let not_checked = not_checked(&report.findings);
    let line = counts(s.met, s.not_met, &not_checked);
    let _ = if not_checked.is_empty() {
        writeln!(out, "\n{line}.")
    } else {
        writeln!(out, "\n{line}, as its line above says.")
    };
    out
}

fn described(components: &[Component], none: &str) -> String {
    if components.is_empty() {
        return none.to_owned();
    }
    components
        .iter()
        .map(|c| {
            let version = c
                .version
                .as_deref()
                .map(|v| format!(" {}", super::short_version(v)))
                .unwrap_or_default();
            format!(
                "{}{version} in {} ({} of {} workloads ready)",
                c.name, c.namespace, c.ready, c.workloads
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn charter(storage: &str) -> Charter {
        let text = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/records/trees/lab/charter/lab.yaml"),
        )
        .expect("the lab's charter");
        tenir_record::parse::from_yaml(&format!("{text}{storage}")).expect("a charter")
    }

    /// The charter's snapshotStorage, in either form, is what preflight
    /// judges; without a charter, the flags.
    #[test]
    fn the_charter_s_snapshot_storage_is_judged_in_either_form() {
        let none = SnapshotStorageArgs::default();
        let old = charter(
            "snapshotStorage: { endpoint: https://objects.example.com, bucket: acme-snapshots }\n",
        );
        let storage = storage_of(Some(&old), &none).unwrap().expect("the bucket");
        assert_eq!(storage.secret(), Some("ate-snapshot-store-keys"));
        assert_eq!(storage.location().as_deref(), Some("s3://acme-snapshots/"));
        let new = charter(
            "snapshotStorage: { settings: { storage.snapshotLocation: \"s3://acme/\" }, secret: acme-keys }\n",
        );
        let storage = storage_of(Some(&new), &none)
            .unwrap()
            .expect("the settings");
        assert_eq!(storage.secret(), Some("acme-keys"));
        assert_eq!(storage.location().as_deref(), Some("s3://acme/"));
        let flags = SnapshotStorageArgs {
            snapshot_setting: vec!["storage.snapshotLocation=s3://flags/".into()],
            ..SnapshotStorageArgs::default()
        };
        let storage = storage_of(None, &flags).unwrap().expect("the flags'");
        assert_eq!(storage.location().as_deref(), Some("s3://flags/"));
        assert_eq!(storage_of(None, &none).unwrap(), None);
    }

    fn secret(name: &str, namespace: &str, found: Option<bool>) -> SecretSeen {
        SecretSeen {
            name: name.into(),
            namespace: namespace.into(),
            found,
            unknown: found.is_none().then(|| "forbidden".to_owned()),
        }
    }

    /// The Secrets found missing are told from the rest of what is not
    /// met, so that onboarding gives the commands that make them; one whose
    /// presence could not be read is not among them.
    #[test]
    fn the_secrets_found_missing_are_told_from_the_rest_of_what_is_not_met() {
        let text = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/preflight/ax-e2e.json"),
        )
        .expect("the observations");
        let mut observed: Observed = serde_json::from_str(&text).expect("observed");
        let registry = observed.registry.as_mut().expect("a registry");
        registry.secrets = vec![
            secret("acme-registry-push", "tenir-system", Some(false)),
            secret("acme-registry-read", "tenir-system", Some(true)),
            secret("acme-registry-pull", "tenir-system", None),
        ];
        observed.snapshot_storage = Some(StorageSeen {
            location: Some("s3://acme-snapshots/".into()),
            secret: Some(secret("acme-snapshot-keys", "ate-system", Some(false))),
        });
        let judged = judge(observed.clone(), Judging::default()).expect("judged");
        let missing = &judged.missing_secrets;
        assert_eq!(missing.registry, ["acme-registry-push"]);
        assert_eq!(missing.snapshot.as_deref(), Some("acme-snapshot-keys"));
        assert_eq!(missing.not_met, 2, "{:#?}", judged.not_met_reasons);
        assert!(judged.not_met >= 2, "{judged:#?}");

        // Without a location, the snapshot store's requirement is not met
        // for that: its Secret alone would not meet it.
        observed.snapshot_storage = Some(StorageSeen {
            location: None,
            secret: Some(secret("acme-snapshot-keys", "ate-system", Some(false))),
        });
        let judged = judge(observed.clone(), Judging::default()).expect("judged");
        assert_eq!(judged.missing_secrets.snapshot, None);
        assert_eq!(judged.missing_secrets.not_met, 1, "{judged:#?}");

        // Every Secret there: none is missing, and none counts.
        observed.registry.as_mut().expect("a registry").secrets =
            vec![secret("acme-registry-push", "tenir-system", Some(true))];
        observed.snapshot_storage = None;
        let judged = judge(observed, Judging::default()).expect("judged");
        assert_eq!(judged.missing_secrets, MissingSecrets::default());
    }

    /// The lab's charter, with only the workload types named allowed. A
    /// charter that allows none is not valid, but `pool_of` still answers.
    fn allowing(types: &str) -> Charter {
        let mut charter = charter("");
        charter.may_run.clear();
        for (kind, name) in [(WorkloadType::Task, "task"), (WorkloadType::Agent, "agent")] {
            if types.split_whitespace().any(|t| t == name) {
                let mut allowed = self::charter("").may_run[0].clone();
                allowed.kind = kind;
                charter.may_run.push(allowed);
            }
        }
        charter
    }

    fn pool_of_types(types: &str) -> PoolSize {
        let charter = allowing(types);
        pool_of(&charter, &Needs::of(charter.may_run.iter().map(|m| m.kind)))
    }

    fn pool(types: &str) -> (u32, String, String) {
        let size = pool_of_types(types);
        (
            size.replicas,
            size.cpu.as_str().to_owned(),
            size.memory.as_str().to_owned(),
        )
    }

    /// A charter that lets agents run and no task has its pool counted from
    /// its allocations, as the planner builds one for an agent alone; one
    /// that lets tasks run counts exactly as before; one that lets neither
    /// run has no worker.
    #[test]
    fn the_pool_is_counted_for_a_charter_that_allows_agents() {
        let least = (1, "500m".to_owned(), "512Mi".to_owned());
        assert_eq!(pool("").0, 0, "neither");
        let tasks = pool("task");
        assert_eq!(
            tasks,
            (6, "1250m".to_owned(), "3328Mi".to_owned()),
            "tasks only"
        );
        assert!(tasks.0 > 1, "tasks have room counted: {tasks:?}");
        assert_eq!(
            pool("agent"),
            tasks,
            "agents alone are counted as tasks are"
        );
        assert_eq!(pool("task agent"), tasks, "both");
        assert_ne!(pool("agent"), least);
    }

    /// Row B8's example: an agent of sixteen small sessions in a team with
    /// `atOnce: 3`. The planner builds a worker for each session; preflight
    /// counts the team's `atOnce`, as it counts for tasks, so it does not
    /// know the sixteen. It says so: the count is an estimate from the
    /// charter's `atOnce`, and agents with many small sessions need more.
    #[test]
    fn the_count_for_agents_is_the_charters_and_says_it_is_an_estimate() {
        let words = |types: &str| {
            let pool = pool_of_types(types);
            platform_room([], &[], Some(&pool), &Observations::default()).reason
        };
        // The count is what the charter's atOnce gives, for agents as for
        // tasks: the lab charter asks room for 6 workers.
        assert_eq!(pool("agent").0, 6);
        assert_eq!(pool("agent"), pool("task"));
        let said = words("agent");
        assert!(
            said.contains(
                "the worker count is an estimate from the charter's atOnce: the planner counts \
                 each accepted agent's own atOnce, so agents with many small sessions need more workers"
            ),
            "{said}"
        );
        // A charter with tasks only gets the words it always got.
        assert!(!words("task").contains("estimate"));
        assert!(!pool_of_types("task").estimated);
    }

    /// What is judged of the recorded cluster, with nothing of the platform
    /// on it, for a charter whose workloads have `needs`: the requirements,
    /// by pack and id, and the reason of the platform's room.
    fn judged_for(needs: Option<&Needs>) -> (Vec<String>, String) {
        let text = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/preflight/ax-e2e.json"),
        )
        .expect("the observations");
        let mut observed: Observed = serde_json::from_str(&text).expect("observed");
        observed.collection.installed.clear();
        let pool = needs.map(|needs| pool_of(&allowing("task agent"), needs));
        let judging = Judging {
            pool: pool.as_ref(),
            needs,
            ..Judging::default()
        };
        let findings = report(&super::super::packs().unwrap(), observed, judging).findings;
        let room = findings.last().expect("the room").reason.clone();
        let ids = findings
            .iter()
            .map(|f| format!("{}/{}", f.pack, f.id))
            .collect();
        (ids, room)
    }

    #[test]
    fn only_the_packs_that_the_charter_s_types_need_are_judged() {
        let (every, _) = judged_for(None);
        let (tasks, _) = judged_for(Some(&Needs::of([WorkloadType::Task])));
        assert_eq!(tasks, every, "the door asks nothing of a cluster");

        let (agents, room) = judged_for(Some(&Needs::of([WorkloadType::Agent])));
        let ax: Vec<&String> = agents.iter().filter(|id| id.starts_with("ax/")).collect();
        assert_eq!(ax, ["ax/registry"], "an agent's image goes there too");
        assert!(agents.contains(&"agent-substrate/kubernetes-version".to_owned()));
        assert!(!room.contains(" for ax"), "{room}");
        assert!(room.contains(" for the worker pool"), "{room}");
    }

    /// A made-up type that needs no pack of its own: Argo CD's and Tenir's
    /// requirements alone, and no worker in the room.
    #[test]
    fn a_type_that_needs_no_agent_substrate_is_not_judged_for_it() {
        let (ids, room) = judged_for(Some(&Needs::by(|_| &[], [WorkloadType::Task])));
        assert_eq!(ids, ["ax/registry", "platform/room"]);
        assert!(
            room.contains(
                "the platform needs 190m CPU and 576 MiB: 190m CPU and 576 MiB for tenir"
            ),
            "{room}"
        );
        assert!(!room.contains("worker"), "{room}");
    }

    fn nothing_for_models() -> SeenForModels {
        SeenForModels {
            cert_manager: There::Nothing,
            kserve: There::Nothing,
            keda: There::Nothing,
            router_kinds: Vec::new(),
            default_storage_class: Some("standard".into()),
            no_application: tenir_keeper::plan::FOR_MODELS.map(str::to_owned).to_vec(),
            unpinned: Vec::new(),
            namespaces: Vec::new(),
            served: tenir_cluster::for_models::Served::Read(Vec::new()),
            scaled: tenir_cluster::for_models::Served::default(),
        }
    }

    fn recorded() -> Observed {
        let text = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/preflight/ax-e2e.json"),
        )
        .expect("the observations");
        serde_json::from_str(&text).expect("observed")
    }

    /// The report on the recorded cluster, for a charter that allows models
    /// alone, in a build that serves them.
    fn for_a_model(charter: &Charter, seen: Option<Reading<SeenForModels>>) -> Report {
        let mut observed = recorded();
        observed.collection.installed.clear();
        observed.for_models = seen;
        let needs = needs_of(charter, |kinds| {
            Needs::by(tenir_packs::needs::as_if_models_were_served, kinds)
        });
        let judging = Judging {
            needs: Some(&needs),
            charter: Some(charter),
            ..Judging::default()
        };
        report(&super::super::packs().unwrap(), observed, judging)
    }

    fn a_model_s_charter() -> Charter {
        let mut charter = charter("");
        charter.may_run.truncate(1);
        charter.may_run[0].kind = WorkloadType::Model;
        charter
    }

    fn of<'a>(report: &'a Report, pack: &str, id: &str) -> Option<&'a Finding> {
        report
            .findings
            .iter()
            .find(|f| f.pack.as_str() == pack && f.id.as_str() == id)
    }

    /// The line on models up to what it says of KEDA.
    fn before_keda(line: &str) -> &str {
        let (before, keda) = line.split_once(". KEDA v").expect("a word on KEDA");
        assert!(keda.contains("comes with the first model that may have more than one copy"));
        before
    }

    #[test]
    fn a_charter_that_allows_models_is_judged_for_their_packs_and_told_what_they_bring() {
        let report = for_a_model(
            &a_model_s_charter(),
            Some(Reading::Value(nothing_for_models())),
        );
        assert!(of(&report, "prometheus", "default-storage-class").is_some());
        for finding in &report.findings {
            assert!(
                !["agent-substrate", "agents-door"].contains(&finding.pack.as_str()),
                "{finding:?}"
            );
        }
        let line = report.models.as_deref().expect("a line on models");
        assert_eq!(
            line,
            "Tenir installs cert-manager v1.21.4 (kinds and a webhook for the whole cluster, and \
             rights on every Secret), KServe v0.21.0 (kinds and a webhook for the whole cluster, \
             and a controller that reads every Secret), a door in front of models, Envoy v1.38.9 \
             (the one address of every model) and Prometheus v3.17.0 (a volume of 10Gi). KEDA \
             v2.21.2 comes with the first model that may have more than one copy, and not before \
             (kinds for the whole cluster, and the one API of its external metrics). Kubernetes \
             v1.37.0 is newer than 1.34 to 1.36, which this pack was proven on"
        );
        assert!(
            !report.findings.iter().any(|f| f.pack.as_str() == KEDA),
            "what it needs is not judged for the first model"
        );
        assert!(text(&report).contains(&format!("\nFor models: {line}.\n")));
    }

    #[test]
    fn what_the_cluster_has_of_what_models_run_on_is_used_or_said_not_to_be_usable() {
        let mut seen = nothing_for_models();
        seen.cert_manager = There::Usable {
            version: "v1.16.2".into(),
            namespace: "cert-manager".into(),
        };
        seen.kserve = There::Unusable("the cluster's KServe is too old".into());
        let mut charter = a_model_s_charter();
        charter.must_reuse.prometheus = Some(
            tenir_record::values::PrometheusAddress::parse("http://prometheus.monitoring:9090")
                .expect("an address"),
        );
        let report = for_a_model(&charter, Some(Reading::Value(seen)));
        let used = of(&report, "cert-manager", "one-there").expect("a finding");
        assert_eq!(used.status, Status::Met);
        assert_eq!(
            used.reason,
            "the cluster has cert-manager v1.16.2, in namespace cert-manager, and Tenir uses it"
        );
        let kserve = of(&report, "kserve", "one-there").expect("a finding");
        assert_eq!(kserve.status, Status::NotMet);
        assert_eq!(kserve.reason, "the cluster's KServe is too old");
        assert!(
            of(&report, "prometheus", "default-storage-class").is_none(),
            "the charter names the cluster's Prometheus"
        );
        assert_eq!(
            report.models.as_deref().map(before_keda),
            Some(
                "Tenir installs nothing on this cluster as it is: the reasons are above, at \
                 kserve/one-there. There already: cert-manager v1.16.2, in namespace cert-manager"
            )
        );
    }

    /// The line says what the plan does on this cluster, and never that
    /// Tenir installs what it does not.
    #[test]
    fn the_line_on_models_says_what_tenir_installs_on_this_cluster() {
        let usable = |version: &str, namespace: &str| There::Usable {
            version: version.into(),
            namespace: namespace.into(),
        };
        let line = |charter: &Charter, change: fn(&mut SeenForModels)| {
            let mut seen = nothing_for_models();
            change(&mut seen);
            let report = for_a_model(charter, Some(Reading::Value(seen)));
            before_keda(report.models.as_deref().expect("a line")).to_owned()
        };
        let mut charter = a_model_s_charter();
        let used = line(&charter, |seen| {
            seen.cert_manager = There::Tenirs;
        });
        assert!(
            used.starts_with("Tenir installs KServe v0.21.0")
                && used.ends_with("and uses what is there already: Tenir's own cert-manager"),
            "{used}"
        );
        // Everything runs: Tenir's own door and Prometheus are told by their
        // namespaces.
        let mut seen = nothing_for_models();
        seen.cert_manager = usable("v1.16.2", "certs");
        seen.kserve = There::Tenirs;
        let all = with_namespaces(&charter, seen, &["tenir-models", "tenir-prometheus"]);
        assert_eq!(
            all,
            "Tenir installs nothing: what they run on is there already, cert-manager v1.16.2, in \
             namespace certs, Tenir's own KServe, Tenir's door in front of models and Tenir's \
             Prometheus"
        );
        // A pin of one holds all of them, and so does an Argo CD that lacks
        // the application.
        charter.pins = vec![
            serde_json::from_value(serde_json::json!({
                "component": "kserve", "version": "v0.20.0",
            }))
            .expect("a pin"),
        ];
        assert_eq!(
            line(&charter, |_| {}),
            "Tenir installs nothing on this cluster as it is: the charter pins kserve at v0.20.0, \
             and this release serves models with v0.21.0 alone"
        );
        // One that ran out holds nothing.
        charter.pins[0].until =
            Some(serde_json::from_value(serde_json::json!("2026-01-31")).expect("a date"));
        assert!(line(&charter, |_| {}).starts_with("Tenir installs cert-manager"));
        // A Prometheus of Tenir's that the charter no longer asks for is none
        // that Tenir uses.
        let mut named = charter.clone();
        named.must_reuse.prometheus = Some(
            tenir_record::values::PrometheusAddress::parse("http://prometheus.monitoring:9090")
                .expect("an address"),
        );
        let mut seen = nothing_for_models();
        seen.no_application.clear();
        let left = with_namespaces(&named, seen, &["tenir-prometheus"]);
        assert!(
            left.starts_with("Tenir installs cert-manager") && !left.contains("Prometheus"),
            "{left}"
        );
        charter.pins.clear();
        charter.must_reuse.gitops =
            Some(serde_json::from_value(serde_json::json!("argo-cd")).expect("an engine"));
        let reused = line(&charter, |_| {});
        assert!(
            reused.starts_with(
                "Tenir installs nothing on this cluster as it is: the cluster's own Argo CD has no \
                 applications tenir-serving and tenir-models, which"
            ),
            "{reused}"
        );
        let applied = line(&charter, |seen| seen.no_application.clear());
        assert!(
            applied.starts_with("Tenir installs cert-manager"),
            "{applied}"
        );
    }

    /// KEDA comes later, and the line says so, or what is in its way: no finding
    /// does, since a model with one copy does without it.
    #[test]
    fn the_line_on_models_says_when_keda_comes_and_what_is_in_its_way() {
        let judged = |observed: Observed| {
            let charter = a_model_s_charter();
            let needs = needs_of(&charter, |kinds| {
                Needs::by(tenir_packs::needs::as_if_models_were_served, kinds)
            });
            let judging = Judging {
                needs: Some(&needs),
                charter: Some(&charter),
                ..Judging::default()
            };
            let report = report(&super::super::packs().unwrap(), observed, judging);
            assert!(
                !report.findings.iter().any(|f| f.pack.as_str() == KEDA),
                "{:#?}",
                report.findings
            );
            let line = report.models.expect("a line");
            assert!(line.starts_with("Tenir installs cert-manager"), "{line}");
            line
        };
        let with = |change: fn(&mut SeenForModels)| {
            let mut seen = nothing_for_models();
            change(&mut seen);
            let mut observed = recorded();
            observed.for_models = Some(Reading::Value(seen));
            judged(observed)
        };
        let used = with(|seen| {
            seen.keda = There::Usable {
                version: "2.17.2".into(),
                namespace: "keda".into(),
            };
            seen.namespaces = vec!["keda".into()];
        });
        assert!(
            used.ends_with(
                ". The first model that may have more than one copy is scaled by the cluster's own \
                 KEDA 2.17.2, in namespace keda"
            ),
            "{used}"
        );
        const NO: &str = ". On this cluster as it is, no model may have more than one copy: ";
        let held = with(|seen| {
            seen.keda = There::Unusable("another answers for the external metrics".into());
        });
        assert!(
            held.ends_with(&format!("{NO}another answers for the external metrics")),
            "{held}"
        );
        let taken = with(|seen| seen.namespaces = vec!["keda".into()]);
        assert!(
            taken.contains(&format!(
                "{NO}the cluster has a namespace keda that Tenir did not make"
            )),
            "{taken}"
        );
    }

    fn with_namespaces(charter: &Charter, seen: SeenForModels, names: &[&str]) -> String {
        let needs = needs_of(charter, |kinds| {
            Needs::by(tenir_packs::needs::as_if_models_were_served, kinds)
        });
        let mut observed = recorded();
        observed.for_models = Some(Reading::Value(seen));
        observed.collection.namespaces.reading = Reading::Value(
            names
                .iter()
                .map(|name| tenir_cluster::collect::NamespaceInfo {
                    name: name.to_string(),
                    pod_security: BTreeMap::new(),
                })
                .collect(),
        );
        let judging = Judging {
            needs: Some(&needs),
            charter: Some(charter),
            ..Judging::default()
        };
        let report = report(&super::super::packs().unwrap(), observed, judging);
        before_keda(report.models.as_deref().expect("a line")).to_owned()
    }

    #[test]
    fn what_could_not_be_read_is_unknown_and_never_taken_for_nothing() {
        for seen in [Some(Reading::Unread("forbidden".into())), None] {
            let report = for_a_model(&a_model_s_charter(), seen);
            let finding = of(&report, "kserve", "one-there").expect("a finding");
            assert_eq!(finding.status, Status::Unknown, "{finding:?}");
        }
    }

    #[test]
    fn without_a_default_storage_class_the_charter_can_name_a_prometheus() {
        let observed = recorded();
        assert!(observed.for_models.is_none(), "read only for models");
        let needs = Needs::by(
            tenir_packs::needs::as_if_models_were_served,
            [WorkloadType::Model],
        );
        let mut without = observed;
        without.for_models = Some(Reading::Value(nothing_for_models()));
        without.collection.storage_classes.reading = Reading::Value(Vec::new());
        let judging = Judging {
            needs: Some(&needs),
            ..Judging::default()
        };
        let report = report(&super::super::packs().unwrap(), without, judging);
        let finding = of(&report, "prometheus", "default-storage-class").expect("a finding");
        assert_eq!(finding.status, Status::NotMet);
        assert_eq!(finding.reason, tenir_keeper::plan::NO_STORAGE_CLASS);
        assert_eq!(
            report.models.as_deref().map(before_keda),
            Some(
                "Tenir installs nothing on this cluster as it is: the reasons are above, at \
                 prometheus/default-storage-class"
            )
        );
    }

    /// A charter that allows no model, or no charter, is judged and told
    /// nothing of what models run on.
    #[test]
    fn no_model_no_word_of_what_they_run_on() {
        let (ids, _) = judged_for(None);
        let index = super::super::packs().unwrap();
        for pack in only_for_models(&index) {
            assert!(
                !ids.iter().any(|id| id.starts_with(&format!("{pack}/"))),
                "{pack}: {ids:?}"
            );
        }
    }
}
