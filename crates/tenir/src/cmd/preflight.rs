// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir preflight`: what the cluster offers, against what every pack needs.
//! It only reads: the cluster through a client that can only read, and the
//! registry with a pull, or a push of a probe image when asked.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use tenir_cluster::collect::{Collection, Installed};
use tenir_cluster::{Ask, Collector, Reader};
use tenir_oci::registry::{CredentialSource, Probe, ProbeReport};
use tenir_packs::requirements::{
    Capacity, HeldBack, Node, Provider, RegistryAccess, ServerVersion, SnapshotStore, StorageClass,
};
use tenir_packs::{Finding, Index, Observations, Status, evaluate};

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
    /// The GCS bucket for snapshots, the installer's storage.bucketName.
    #[arg(long)]
    pub snapshot_bucket: Option<String>,
    /// The snapshot location, the installer's storage.snapshotLocation, such as gs://bucket/.
    #[arg(long)]
    pub snapshot_location: Option<String>,
    /// The Google service account for snapshot transfers, the installer's storage.transferGSAName.
    #[arg(long)]
    pub snapshot_transfer_account: Option<String>,
    /// An S3-compatible endpoint for snapshots, which this release cannot use yet.
    #[arg(long, conflicts_with_all = ["snapshot_bucket", "snapshot_location", "snapshot_transfer_account"])]
    pub snapshot_s3: Option<String>,
    /// Judge observations saved from an earlier run instead of reading the cluster.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["kubeconfig", "context", "registry"])]
    pub observations: Option<PathBuf>,
    /// Print the report as JSON.
    #[arg(long)]
    pub json: bool,
}

/// What preflight read: the cluster's facts and the registry probe's answers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Observed {
    pub collection: Collection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<ProbeReport>,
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
            .block_on(observe(args))?,
    };
    let index = super::packs()?;
    let report = report(&index, observed, snapshot_store(args));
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

async fn observe(args: &Preflight) -> anyhow::Result<Observed> {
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
    collect(&reader, args.registry.as_deref(), credentials, args.push).await
}

/// What a cluster offers, read through `reader`, and the registry path's
/// answers when one is given, with the credentials of `credentials`.
pub(crate) async fn collect(
    reader: &Reader,
    registry: Option<&str>,
    credentials: CredentialSource,
    push: bool,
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
    Ok(Observed {
        collection,
        registry,
    })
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

/// The report of `tenir preflight --json` on what was observed, with no
/// snapshot storage named, as on kind.
pub(crate) fn report_json(observed: Observed) -> anyhow::Result<String> {
    let index = super::packs()?;
    Ok(serde_json::to_string_pretty(&report(
        &index,
        observed,
        SnapshotStore::NotSet,
    ))?)
}

/// The judgement of what was observed, with no snapshot storage named, as
/// on kind.
pub(crate) fn judge(observed: Observed) -> anyhow::Result<Judged> {
    let index = super::packs()?;
    let report = report(&index, observed, SnapshotStore::NotSet);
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

fn snapshot_store(args: &Preflight) -> SnapshotStore {
    if let Some(endpoint) = &args.snapshot_s3 {
        return SnapshotStore::S3 {
            endpoint: endpoint.clone(),
        };
    }
    if args.snapshot_bucket.is_none()
        && args.snapshot_location.is_none()
        && args.snapshot_transfer_account.is_none()
    {
        return SnapshotStore::NotSet;
    }
    SnapshotStore::Gcs {
        bucket: args.snapshot_bucket.clone(),
        location: args.snapshot_location.clone(),
        transfer_account: args.snapshot_transfer_account.clone(),
    }
}

fn report(index: &Index, observed: Observed, snapshot_storage: SnapshotStore) -> Report {
    let observations = observations(&observed, snapshot_storage);
    let findings: Vec<Finding> = index
        .packs()
        .flat_map(|pack| evaluate(pack, &observations))
        .collect();
    let mut summary = Summary::default();
    for finding in &findings {
        match finding.status {
            Status::Met => summary.met += 1,
            Status::NotMet => summary.not_met += 1,
            Status::Unknown => summary.unknown += 1,
        }
    }
    let installed: Vec<&Installed> = observed
        .collection
        .installed
        .iter()
        .filter_map(|f| f.value())
        .collect();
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
        platform: platform(&installed),
        observed,
    }
}

fn observations(observed: &Observed, snapshot_storage: SnapshotStore) -> Observations {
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
                    default: c.default,
                })
                .collect()
        }),
        capacity,
        provider: nodes
            .and_then(|nodes| provider(nodes.iter().filter_map(|n| n.provider_id.as_deref()))),
        registry: observed.registry.as_ref().map(|probe| RegistryAccess {
            registry: probe.repository.clone(),
            anonymous_pull: probe.anonymous_pull_allowed(),
            signed_pull: signed_pull(probe),
        }),
        snapshot_storage,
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

/// Kind or GKE when every node says so in its provider ID.
fn provider<'a>(ids: impl Iterator<Item = &'a str>) -> Option<Provider> {
    let kinds: BTreeSet<Provider> = ids
        .map(|id| {
            if id.starts_with("kind://") {
                Provider::Kind
            } else if id.starts_with("gce://") {
                Provider::Gke
            } else {
                Provider::Other
            }
        })
        .collect();
    match kinds.len() {
        0 => Some(Provider::Other),
        1 => kinds.into_iter().next(),
        _ => Some(Provider::Other),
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
