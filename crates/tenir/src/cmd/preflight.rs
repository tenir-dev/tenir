// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir preflight`: what the cluster offers, against what every pack needs,
//! and against the room the whole platform needs, the worker pool that the
//! charter's allocations make room for included. It reads the cluster
//! through a client that can only read, and the registry with a pull, or a
//! push of a probe image when asked. Of the store for snapshots it checks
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
use tenir_cluster::collect::{Collection, Installed};
use tenir_cluster::{Ask, Collector, Reader};
use tenir_oci::registry::{CredentialSource, Probe, ProbeReport};
use tenir_packs::requirements::{
    Capacity, HeldBack, NamedObject, Node, RegistryAccess, ServerVersion, SnapshotStorageSeen,
    StorageClass,
};
use tenir_packs::sizing::{self, PoolSize};
use tenir_packs::{Finding, Index, Observations, Status, evaluate, platform_room};
use tenir_record::charter::{Charter, DRAFT, DatabaseVolume, SnapshotStorage, WorkloadType};

use super::snapshot_storage::SnapshotStorageArgs;

#[derive(Debug, clap::Args)]
pub struct Preflight {
    /// The kubeconfig to read the cluster through. Without it, the one kubectl would use.
    #[arg(long)]
    pub kubeconfig: Option<PathBuf>,
    /// The context in the kubeconfig. Without it, its current context.
    #[arg(long)]
    pub context: Option<String>,
    /// The charter's registry path to probe, such as ghcr.io/acme/agents.
    #[arg(long)]
    pub registry: Option<String>,
    /// Also push a small probe image to the registry path.
    #[arg(long, requires = "registry")]
    pub push: bool,
    /// The file of credentials the registry is read, and with --push
    /// pushed, with: a Docker configuration whose "auths" hold them, or a
    /// token file, one line <user>:<token>. Read as a file alone: an entry
    /// left to a credential helper is refused. Without it, the probe reads
    /// as anyone.
    #[arg(long, value_name = "FILE", requires = "registry")]
    pub registry_auth: Option<PathBuf>,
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
    /// The charter to judge with, such as charter/lab.yaml. Preflight counts
    /// the worker pool that its allocations make room for, in the room the
    /// platform needs, and judges its databaseVolume and its
    /// snapshotStorage, in either form. Without it, the pool is counted at
    /// its least, one worker for AX's canary.
    #[arg(
        long,
        value_name = "FILE",
        conflicts_with_all = [
            "database_volume_size",
            "database_storage_class",
            "snapshot_setting",
            "snapshot_plugin_env",
            "snapshot_secret",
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

/// What preflight read: the cluster's facts, the registry's answers, and
/// what is given for snapshots.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Observed {
    pub collection: Collection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<ProbeReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_storage: Option<StorageSeen>,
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

/// A Secret named for the object-store plugin, and whether it is there, as
/// its metadata says; never what it holds.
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

/// Exits with 0 when nothing is not met, 1 when something is, and 2 when the
/// cluster or the observations cannot be read.
pub fn run(args: &Preflight) -> anyhow::Result<ExitCode> {
    let charter = args.charter.as_deref().map(read_charter).transpose()?;
    let volume = match &charter {
        Some(charter) => charter.database_volume.clone(),
        None => super::init::database_volume(
            args.database_volume_size.as_deref(),
            args.database_storage_class.as_deref(),
        )?,
    };
    let pool = charter.as_ref().map(pool_of);
    let storage = storage_of(charter.as_ref(), &args.snapshot_storage)?;
    let judging = Judging {
        volume: volume.as_ref(),
        pool: pool.as_ref(),
    };
    let observed = match &args.observations {
        Some(file) => {
            let text = std::fs::read_to_string(file)
                .with_context(|| format!("reading {}", file.display()))?;
            serde_json::from_str(&text)
                .with_context(|| format!("reading observations from {}", file.display()))?
        }
        None => tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("starting the async runtime")?
            .block_on(observe(args, storage.as_ref()))?,
    };
    let index = super::packs()?;
    let report = report(&index, observed, judging);
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", text(&report));
    }
    Ok(if report.summary.not_met > 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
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
fn read_charter(file: &Path) -> anyhow::Result<Charter> {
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
/// teams' and its draft's. A charter that lets no task run has none built
/// from them, as the planner builds none: the pool's least.
fn pool_of(charter: &Charter) -> PoolSize {
    if !charter.may_run.iter().any(|m| m.kind == WorkloadType::Task) {
        return sizing::charter_pool([], None);
    }
    sizing::charter_pool(
        charter
            .allocations
            .iter()
            .filter(|(name, _)| name.as_str() != DRAFT)
            .map(|(_, allocation)| allocation),
        charter.draft_allocation(),
    )
}

/// What preflight judges with, from the charter: Agent Substrate's database
/// volume, and the worker pool that its allocations make room for. Without
/// a pool, the pool is counted at its least.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Judging<'a> {
    pub volume: Option<&'a DatabaseVolume>,
    pub pool: Option<&'a PoolSize>,
}

async fn observe(args: &Preflight, storage: Option<&SnapshotStorage>) -> anyhow::Result<Observed> {
    let reader = match (&args.kubeconfig, &args.context) {
        (Some(path), context) => Reader::from_kubeconfig(path, context.as_deref()).await?,
        (None, Some(context)) => Reader::from_default_kubeconfig(Some(context)).await?,
        (None, None) => Reader::infer().await?,
    };
    let credentials = match (&args.registry_auth, &args.registry) {
        (Some(path), Some(registry)) => CredentialSource::Registry {
            path: path.clone(),
            host: registry.split('/').next().unwrap_or(registry).to_owned(),
        },
        _ => CredentialSource::None,
    };
    collect(
        &reader,
        args.registry.as_deref(),
        credentials,
        args.push,
        storage,
    )
    .await
}

/// What a cluster offers, read through `reader`, the registry path's
/// answers when one is given, with the credentials of `credentials`, and
/// what `storage` gives for snapshots, in either of the charter's forms,
/// with whether the Secret its plugin reads is in Agent Substrate's
/// namespace: the one it names, or `ate-snapshot-store-keys` for the
/// bucket of 0.8.0 and 0.8.1.
pub(crate) async fn collect(
    reader: &Reader,
    registry: Option<&str>,
    credentials: CredentialSource,
    push: bool,
    storage: Option<&SnapshotStorage>,
) -> anyhow::Result<Observed> {
    let index = super::packs()?;
    let mut ask = Ask::default();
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
        Some(repository) => Some(
            tenir_oci::probe(&Probe {
                repository: repository.to_owned(),
                image: None,
                push,
                credentials,
            })
            .await?,
        ),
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
    })
}

fn default_namespace() -> String {
    "ate-system".to_owned()
}

/// What preflight judged, in short, for a command that reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Judged {
    pub met: usize,
    pub not_met: usize,
    pub unknown: usize,
    /// Each requirement not met, as `<pack>/<id>: <reason>`.
    pub not_met_reasons: Vec<String>,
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
    let report = report(&index, observed, judging);
    Ok(Judged {
        met: report.summary.met,
        not_met: report.summary.not_met,
        unknown: report.summary.unknown,
        not_met_reasons: report
            .findings
            .iter()
            .filter(|f| f.status == Status::NotMet)
            .map(|f| format!("{}/{}: {}", f.pack, f.id, f.reason))
            .collect(),
    })
}

fn report(index: &Index, observed: Observed, judging: Judging<'_>) -> Report {
    let observations = observations(&observed);
    let parameters = parameters(judging.volume);
    let none = BTreeMap::new();
    let mut findings: Vec<Finding> = index
        .packs()
        .flat_map(|pack| {
            evaluate(
                pack,
                &observations,
                parameters.get(pack.name.as_str()).unwrap_or(&none),
            )
        })
        .collect();
    let installed: Vec<&Installed> = observed
        .collection
        .installed
        .iter()
        .filter_map(|f| f.value())
        .collect();
    let platform = platform(&installed);
    // What is on the cluster already requests its room there already.
    let there: Vec<&str> = platform.iter().map(|c| c.name).collect();
    findings.push(platform_room(
        index.packs(),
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
        observed,
    }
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

fn observations(observed: &Observed) -> Observations {
    let collection = &observed.collection;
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
                requested_cpu_millis: requests.cpu_millis.into(),
                requested_memory_bytes: requests.memory_bytes.into(),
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
        registry: observed.registry.as_ref().map(|probe| RegistryAccess {
            registry: probe.repository.clone(),
            anonymous_pull: probe.anonymous_pull_allowed(),
            signed_pull: signed_pull(probe),
        }),
        snapshot_storage: observed
            .snapshot_storage
            .as_ref()
            .map(|seen| SnapshotStorageSeen {
                location: seen.location.clone(),
                object: seen.secret.as_ref().map(|named| NamedObject {
                    name: named.name.clone(),
                    namespace: named.namespace.clone(),
                    found: named.found.ok_or_else(|| {
                        named
                            .unknown
                            .clone()
                            .unwrap_or_else(|| "it was not read".to_owned())
                    }),
                }),
            }),
    }
}

/// What the pull signed with the credentials given answered, if any were.
fn signed_pull(probe: &ProbeReport) -> Option<Result<(), String>> {
    use tenir_oci::registry::{Access, Credentials};
    match (&probe.credentials, &probe.pull) {
        (Credentials::Unusable { reason }, _) => Some(Err(reason.clone())),
        (_, Some(Access::Allowed { .. } | Access::Missing)) => Some(Ok(())),
        (
            _,
            Some(
                Access::Denied { reason }
                | Access::Unreachable { reason }
                | Access::Failed { reason },
            ),
        ) => Some(Err(reason.clone())),
        (_, None) => None,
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
    let s = &report.summary;
    let _ = writeln!(
        out,
        "\n{} met, {} not met, {} unknown.",
        s.met, s.not_met, s.unknown
    );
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
}
