// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The step `kind-cluster`: the kind cluster that Agent Substrate v1.0.0's
//! `hack/create-kind-cluster.sh` makes, without a clone of Agent Substrate
//! and without Go. A released kind makes the cluster from the script's
//! config file and a node image pinned by digest; then the script's Docker
//! steps: the local registry, the two sysctls and the registry's
//! `hosts.toml` on each node, the registry on the cluster's network, and
//! the ConfigMap that documents it. The step waits until the node is Ready
//! and has no taints, and ends with what `tenir preflight` reports.
//!
//! Kind is the person's when the PATH has one from v0.33.0 on: an older kind
//! writes kubeadm's `v1beta3` config, which the pinned Kubernetes 1.37 node
//! refuses. Otherwise Tenir fetches its pinned release into its own folder
//! and checks it by its sum.

use std::path::{Path, PathBuf};
use std::time::Duration;

use k8s_openapi::api::core::v1::{ConfigMap, Node};
use kube::api::{ListParams, Patch, PatchParams};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tenir_cluster::Reader;
use tenir_oci::registry::CredentialSource;

use super::docker::{self, Container};
use super::exec::{self, Change, Read};
use super::finding::{Finding, Probe};
use crate::cmd::preflight::{self, Judged};

/// The label on what onboarding starts, with the cluster's name.
pub const LABEL: &str = "dev.tenir.onboard.cluster";
/// The kind that Agent Substrate v1.0.0 builds for its own script.
pub const VERSION: &str = "v0.33.0";
/// Kind v0.33.0's node image for Kubernetes 1.37, as its release names it.
pub const NODE_IMAGE: &str =
    "kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5";
/// The registry, as the script runs it, pinned.
pub const REGISTRY_IMAGE: &str =
    "registry:3@sha256:82f6ff4a7f982960c8aa51617fea3aabc485df6e55cce80d22deb1de36f1bc3c";
/// Where kind's releases are downloaded from.
pub const RELEASES: &str = "https://github.com/kubernetes-sigs/kind/releases/download";

/// Where kind's releases are fetched from: `TENIR_KIND_RELEASES`, a mirror
/// that holds them under the same paths, or GitHub.
pub fn releases() -> String {
    std::env::var("TENIR_KIND_RELEASES").unwrap_or_else(|_| RELEASES.to_owned())
}
/// The sums of kind v0.33.0's binaries, as its release gives them, for the
/// machines Tenir has binaries for.
const SUMS: [(&str, &str); 3] = [
    (
        "darwin-arm64",
        "0c8c7dbe5e23594a198b786c4bc13dacc101fa6196b0cb0b23a1ca44e61f4b4f",
    ),
    (
        "linux-amd64",
        "aee6151561422756b764a4ae28e7f44cda5af5a9eead3cc9985112b1de8d8e0d",
    ),
    (
        "linux-arm64",
        "20022bee6cfcd5086cb7234d218e3454e6090022f2a8f55d1fa7fcf42c3867a2",
    ),
];
/// The oldest kind that makes a cluster from this node image: kubeadm 1.37
/// refuses the `v1beta3` config that kind v0.30.0 and older write.
const OLDEST: (u32, u32, u32) = (0, 33, 0);
/// The first port tried for the registry, as the script's default.
const FIRST_PORT: u16 = 5001;
const CHANGE_LIMIT: Duration = Duration::from_secs(60);
const CREATE_LIMIT: Duration = Duration::from_secs(600);
const READY_LIMIT: Duration = Duration::from_secs(240);

/// The config file of Agent Substrate v1.0.0's script, with its defaults:
/// one node, IPv4, and no `/dev/kvm`.
pub const CONFIG: &str = "\
# The cluster that Agent Substrate v1.0.0's hack/create-kind-cluster.sh makes,
# with its defaults: one node, IPv4, and no /dev/kvm. Written by tenir onboard.
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
nodes:
- role: control-plane
featureGates:
  ClusterTrustBundle: true
  ClusterTrustBundleProjection: true
  PodCertificateRequest: true
runtimeConfig:
  \"certificates.k8s.io/v1beta1\": \"true\"
networking:
  ipFamily: ipv4
kubeadmConfigPatches:
- |
  kind: KubeletConfiguration
  serializeImagePulls: false
  maxParallelImagePulls: 4
";

/// What the step made, kept in the state, so that a run again finds it
/// and `tenir onboard down` takes it down.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Made {
    /// The kind that made the cluster, and its version.
    pub kind: PathBuf,
    pub kind_version: String,
    pub node_image: String,
    /// The cluster's kube context.
    pub context: String,
    /// The cluster's Docker network.
    pub network: String,
    /// The registry the cluster pulls from: on this machine, or one named.
    pub registry_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<LocalRegistry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalRegistry {
    pub name: String,
    pub port: u16,
    /// Whether onboarding started it, so that `down` removes it.
    pub started: bool,
}

/// Which kind, and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binary {
    pub path: PathBuf,
    pub version: String,
    pub from: From,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum From {
    /// Tenir's own copy of its pinned release, checked by its sum.
    Tenir,
    /// The person's, on the PATH.
    Path,
    /// Fetched by this run, and checked by its sum.
    Fetched,
}

/// This machine, as kind's releases name their binaries.
pub fn platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("darwin-arm64"),
        ("linux", "x86_64") => Some("linux-amd64"),
        ("linux", "aarch64") => Some("linux-arm64"),
        _ => None,
    }
}

/// The pinned release's sum for this machine.
pub fn pinned_sum() -> Option<&'static str> {
    let platform = platform()?;
    SUMS.iter().find(|(p, _)| *p == platform).map(|(_, s)| *s)
}

/// Tenir's own copy of the pinned release.
pub fn own_copy(tools: &Path) -> PathBuf {
    tools.join(format!("kind-{VERSION}"))
}

fn sum_of(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The version `kind version` prints, such as `kind v0.30.0 go1.25.1 darwin/arm64`.
pub fn version(output: &str) -> Option<(u32, u32, u32)> {
    let word = output.split_whitespace().find(|w| w.starts_with('v'))?;
    let mut parts = word
        .trim_start_matches('v')
        .split(|c: char| !c.is_ascii_digit())
        .map(str::parse::<u32>);
    Some((
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next().and_then(Result::ok).unwrap_or(0),
    ))
}

/// The kind to use without fetching one: Tenir's own copy when its sum is
/// the pinned one, or the person's from v0.33.0 on. `Err` says why there is
/// none, for the probe and for the fetch.
pub async fn present(tools: &Path) -> Result<Binary, String> {
    let own = own_copy(tools);
    if let (Ok(bytes), Some(sum)) = (std::fs::read(&own), pinned_sum())
        && sum_of(&bytes) == sum
    {
        return Ok(Binary {
            path: own,
            version: VERSION.to_owned(),
            from: From::Tenir,
        });
    }
    let read = Read::KindVersion {
        kind: PathBuf::from("kind"),
    };
    match exec::run(&read, Duration::from_secs(15)).await {
        Ok(output) if output.success => match version(&output.stdout) {
            Some(found) if found >= OLDEST => Ok(Binary {
                path: PathBuf::from("kind"),
                version: format!("v{}.{}.{}", found.0, found.1, found.2),
                from: From::Path,
            }),
            Some(found) => Err(format!(
                "the kind on the PATH is v{}.{}.{}, older than {VERSION}, which the pinned Kubernetes 1.37 node needs",
                found.0, found.1, found.2
            )),
            None => Err(format!(
                "the kind on the PATH printed no version: {}",
                output.stdout.trim()
            )),
        },
        _ => Err("this machine has no kind".to_owned()),
    }
}

/// The kind `discover` found, for its JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Seen {
    pub path: PathBuf,
    pub version: String,
    /// `tenir`, its own copy, or `path`, the person's.
    pub from: &'static str,
}

impl Seen {
    pub fn from(binary: &Binary) -> Self {
        Self {
            path: binary.path.clone(),
            version: binary.version.clone(),
            from: match binary.from {
                From::Tenir => "tenir",
                From::Path => "path",
                From::Fetched => "fetched",
            },
        }
    }
}

/// The finding `machine.kind`: the kind the step will use, or that it
/// fetches one.
pub fn finding(present: &Result<Binary, String>) -> Finding {
    let id = "machine.kind";
    match present {
        Ok(binary) if binary.from == From::Path => Finding::found(
            id,
            Probe::Machine,
            format!(
                "kind {} is on the PATH; from {VERSION} on, kind makes the cluster from the Kubernetes 1.37 node image Tenir pins.",
                binary.version
            ),
        ),
        Ok(binary) => Finding::found(
            id,
            Probe::Machine,
            format!(
                "kind {}, Tenir's own copy, checked by its sum, is at {}.",
                binary.version,
                binary.path.display()
            ),
        ),
        Err(why) if pinned_sum().is_some() => Finding::made_by_a_step(
            id,
            Probe::Machine,
            format!("{}.", capitalised(why)),
            format!(
                "the step kind-cluster fetches kind {VERSION} from GitHub, about 10 MB, and checks it by its sum"
            ),
        ),
        Err(why) => Finding::missing(
            id,
            Probe::Machine,
            format!(
                "{}, and Tenir knows no kind {VERSION} binary for this machine.",
                capitalised(why)
            ),
            format!("install kind {VERSION} or newer, then run tenir onboard discover again"),
        ),
    }
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Downloads kind's pinned release for `platform` from `releases` into
/// Tenir's folder, and keeps it only when its sum is `sum`.
pub async fn fetch(
    tools: &Path,
    releases: &str,
    platform: &str,
    sum: &str,
) -> anyhow::Result<PathBuf> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let url = format!(
        "{}/{VERSION}/kind-{platform}",
        releases.trim_end_matches('/')
    );
    let response = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .build()?
        .get(&url)
        .header("user-agent", "tenir")
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("fetching kind {VERSION} from {url}: {e}"))?;
    if !response.status().is_success() {
        anyhow::bail!(
            "fetching kind {VERSION} from {url}: it answered {}",
            response.status()
        );
    }
    let bytes = response.bytes().await?;
    let got = sum_of(&bytes);
    if got != sum {
        anyhow::bail!(
            "the file at {url} is not kind {VERSION}: its sum is {got}, where the release's is {sum}; nothing was kept"
        );
    }
    std::fs::create_dir_all(tools)?;
    let path = own_copy(tools);
    let partial = tools.join(format!(".kind-{VERSION}.partial"));
    let _ = std::fs::remove_file(&partial);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(&partial)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&partial, &path)?;
    Ok(path)
}

/// A port for the registry, from `first` on, that no container publishes
/// and nothing on this machine listens on.
pub fn free_port(containers: &[Container], first: u16) -> Option<u16> {
    (first..first.saturating_add(200)).find(|port| {
        !containers
            .iter()
            .any(|c| c.ports.iter().any(|(_, published, _)| published == port))
            && std::net::TcpListener::bind(("127.0.0.1", *port)).is_ok()
    })
}

/// The registry's `hosts.toml` on each node: pulls from `localhost:<port>`
/// go to the registry by its name on the cluster's network.
pub fn hosts_toml(registry: &str) -> String {
    format!("[host.\"http://{registry}:5000\"]\n")
}

/// What the step needs from the run.
pub struct Inputs<'a> {
    pub cluster: &'a str,
    pub docker_context: Option<&'a str>,
    /// The registry the person chose, when not one of the step's own.
    pub registry: Option<&'a str>,
    /// The port the person chose for the registry the step starts.
    pub registry_port: Option<u16>,
    pub tools: &'a Path,
    pub releases: &'a str,
    pub say: &'a dyn Fn(&str),
}

fn registry_port(path: &str) -> Option<u16> {
    let host = path.split('/').next()?;
    let port = host
        .strip_prefix("localhost:")
        .or_else(|| host.strip_prefix("127.0.0.1:"))?;
    port.parse().ok()
}

/// The kind cluster, made or found, with its registry, ready. `Ok` holds
/// what was made and preflight's judgement.
/// `slot` holds what was made, from the moment the registry is there, so
/// that a run that stops on the way keeps it, and `down` finds it.
pub async fn make(inputs: &Inputs<'_>, slot: &mut Option<Made>) -> anyhow::Result<Judged> {
    let before = slot.clone();
    let before = before.as_ref();
    let cluster = inputs.cluster;
    let context = inputs.docker_context.map(str::to_owned);
    let say = inputs.say;

    // The kind: the one that made it before, the one here, or the pinned release.
    let binary = match before {
        Some(made) if made.kind.is_file() || made.kind == Path::new("kind") => Binary {
            path: made.kind.clone(),
            version: made.kind_version.clone(),
            from: From::Tenir,
        },
        _ => match present(inputs.tools).await {
            Ok(binary) => binary,
            Err(why) => {
                let (Some(platform), Some(sum)) = (platform(), pinned_sum()) else {
                    anyhow::bail!(
                        "{why}, and kind {VERSION} has no binary for this machine that Tenir knows: install kind {VERSION} or newer"
                    );
                };
                say(&format!(
                    "Fetching kind {VERSION} for {platform}, since {why}, and checking it by its sum."
                ));
                let path = fetch(inputs.tools, inputs.releases, platform, sum).await?;
                Binary {
                    path,
                    version: VERSION.to_owned(),
                    from: From::Fetched,
                }
            }
        },
    };

    let containers = docker::containers(inputs.docker_context)
        .await
        .map_err(|why| anyhow::anyhow!("{why}"))?;

    // The registry.
    let chosen = before
        .map(|m| m.registry_path.clone())
        .or(inputs.registry.map(str::to_owned));
    let registry = local_registry(
        cluster,
        chosen.as_deref(),
        inputs.registry_port,
        before,
        &containers,
    )?;
    if let Some(registry) = &registry {
        let found = containers.iter().find(|c| c.name == registry.name);
        match found {
            None => {
                say(&format!(
                    "Starting the registry {} on localhost:{}.",
                    registry.name, registry.port
                ));
                exec::must(
                    &Change::StartRegistry {
                        context: context.clone(),
                        name: registry.name.clone(),
                        port: registry.port,
                        image: REGISTRY_IMAGE.to_owned(),
                        cluster: cluster.to_owned(),
                    },
                    CHANGE_LIMIT,
                )
                .await?;
            }
            Some(c) if !c.running => {
                exec::must(
                    &Change::Start {
                        context: context.clone(),
                        names: vec![registry.name.clone()],
                    },
                    CHANGE_LIMIT,
                )
                .await?;
            }
            Some(_) => {}
        }
    }
    let registry_path = match (&registry, chosen) {
        (_, Some(path)) => path,
        (Some(r), None) => format!("localhost:{}/{cluster}", r.port),
        (None, None) => anyhow::bail!("no registry for the cluster {cluster}"),
    };
    let kube_context = format!("kind-{cluster}");
    *slot = Some(Made {
        kind: binary.path.clone(),
        kind_version: binary.version.clone(),
        node_image: NODE_IMAGE.to_owned(),
        context: kube_context.clone(),
        network: cluster.to_owned(),
        registry_path: registry_path.clone(),
        registry: registry.clone(),
    });

    // The cluster.
    let nodes: Vec<&Container> = containers
        .iter()
        .filter(|c| c.kind_cluster.as_deref() == Some(cluster))
        .collect();
    let mut network = cluster.to_owned();
    if nodes.is_empty() {
        std::fs::create_dir_all(inputs.tools)?;
        let config = inputs.tools.join("kind-config.yaml");
        std::fs::write(&config, CONFIG)?;
        say(&format!(
            "Creating the kind cluster {cluster} with kind {} and {NODE_IMAGE}.",
            binary.version
        ));
        exec::must(
            &Change::CreateCluster {
                kind: binary.path.clone(),
                context: context.clone(),
                cluster: cluster.to_owned(),
                network: network.clone(),
                config,
                image: NODE_IMAGE.to_owned(),
            },
            CREATE_LIMIT,
        )
        .await?;
    } else {
        if let Some(other) = nodes
            .iter()
            .flat_map(|n| n.networks.iter())
            .find(|n| *n != "bridge")
        {
            network.clone_from(other);
        }
        let stopped: Vec<String> = nodes
            .iter()
            .filter(|n| !n.running)
            .map(|n| n.name.clone())
            .collect();
        if !stopped.is_empty() {
            say(&format!("Starting the kind cluster {cluster} again."));
            exec::must(
                &Change::Start {
                    context: context.clone(),
                    names: stopped,
                },
                CHANGE_LIMIT,
            )
            .await?;
        }
    }

    // On each node: proxy ARP and NDP for gVisor, and the registry's hosts.toml.
    let listed = exec::run(
        &Read::KindNodes {
            kind: binary.path.clone(),
            context: context.clone(),
            cluster: cluster.to_owned(),
        },
        CHANGE_LIMIT,
    )
    .await?;
    let node_names: Vec<String> = listed
        .stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    if node_names.is_empty() {
        anyhow::bail!("kind lists no node of the cluster {cluster}");
    }
    for node in &node_names {
        for (setting, if_there) in [
            ("net.ipv4.conf.all.proxy_arp=1", false),
            ("net.ipv6.conf.all.proxy_ndp=1", true),
        ] {
            exec::must(
                &Change::Sysctl {
                    context: context.clone(),
                    node: node.clone(),
                    setting: setting.to_owned(),
                    if_there,
                },
                CHANGE_LIMIT,
            )
            .await?;
        }
        if let Some(registry) = &registry {
            exec::must(
                &Change::NodeFile {
                    context: context.clone(),
                    node: node.clone(),
                    dir: format!("/etc/containerd/certs.d/localhost:{}", registry.port),
                    name: "hosts.toml".to_owned(),
                    contents: hosts_toml(&registry.name),
                },
                CHANGE_LIMIT,
            )
            .await?;
        }
    }

    // The registry on the cluster's network, known there as kind-registry too.
    if let Some(registry) = &registry {
        let on_network = docker::containers(inputs.docker_context)
            .await
            .map_err(|why| anyhow::anyhow!("{why}"))?
            .iter()
            .any(|c| c.name == registry.name && c.networks.contains(&network));
        if !on_network {
            exec::must(
                &Change::Connect {
                    context: context.clone(),
                    network: network.clone(),
                    container: registry.name.clone(),
                    alias: "kind-registry".to_owned(),
                },
                CHANGE_LIMIT,
            )
            .await?;
        }
    }

    if let Some(made) = slot.as_mut() {
        made.network.clone_from(&network);
    }
    if let Some(registry) = &registry {
        registry_hosting(&kube_context, registry.port).await?;
    }
    say("Waiting until the node is Ready and has no taints.");
    let reader = Reader::from_default_kubeconfig(Some(&kube_context))
        .await
        .map_err(|e| anyhow::anyhow!("reading {kube_context}: {e}"))?;
    wait_ready(&reader, READY_LIMIT, Duration::from_secs(2)).await?;
    let observed =
        preflight::collect(&reader, Some(&registry_path), CredentialSource::None, false).await?;
    preflight::judge(observed)
}

/// The registry on this machine that the cluster pulls from: the one made
/// before, one the person named by its port, or a new one of the cluster's
/// own on a free port. `None` for a registry elsewhere.
fn local_registry(
    cluster: &str,
    chosen: Option<&str>,
    port: Option<u16>,
    before: Option<&Made>,
    containers: &[Container],
) -> anyhow::Result<Option<LocalRegistry>> {
    if let Some(made) = before {
        return Ok(made.registry.clone());
    }
    if let Some(path) = chosen {
        let Some(port) = registry_port(path) else {
            return Ok(None);
        };
        let Some(container) = containers
            .iter()
            .find(|c| c.is_registry() && c.local_port() == Some(port))
        else {
            anyhow::bail!("no registry on this machine publishes the port of {path}");
        };
        return Ok(Some(LocalRegistry {
            name: container.name.clone(),
            port,
            started: false,
        }));
    }
    let name = format!("{cluster}-registry");
    if let Some(container) = containers.iter().find(|c| c.name == name) {
        let Some(port) = container.local_port() else {
            anyhow::bail!(
                "a container named {name} is there, and publishes no registry port: remove it or choose another cluster name"
            );
        };
        return Ok(Some(LocalRegistry {
            name,
            port,
            // Onboarding's own, from a run that stopped before it was recorded.
            started: container.onboard_cluster.as_deref() == Some(cluster),
        }));
    }
    let port = match port {
        Some(port) => port,
        None => free_port(containers, FIRST_PORT)
            .ok_or_else(|| anyhow::anyhow!("no free port for the registry from {FIRST_PORT} on"))?,
    };
    Ok(Some(LocalRegistry {
        name,
        port,
        started: true,
    }))
}

/// The ConfigMap that documents the local registry, applied through the
/// person's kubeconfig as the script's `kubectl apply` does.
async fn registry_hosting(context: &str, port: u16) -> anyhow::Result<()> {
    tenir_cluster::tls();
    let options = kube::config::KubeConfigOptions {
        context: Some(context.to_owned()),
        ..kube::config::KubeConfigOptions::default()
    };
    let config = kube::Config::from_kubeconfig(&options)
        .await
        .map_err(|e| anyhow::anyhow!("reading the kubeconfig's {context}: {e}"))?;
    let client = kube::Client::try_from(config)?;
    let map: ConfigMap = serde_json::from_value(serde_json::json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": { "name": "local-registry-hosting", "namespace": "kube-public" },
        "data": {
            "localRegistryHosting.v1":
                format!("host: \"localhost:{port}\"\nhelp: \"https://kind.sigs.k8s.io/docs/user/local-registry/\"\n"),
        },
    }))?;
    kube::Api::<ConfigMap>::namespaced(client, "kube-public")
        .patch(
            "local-registry-hosting",
            &PatchParams::apply("tenir").force(),
            &Patch::Apply(&map),
        )
        .await
        .map_err(|e| anyhow::anyhow!("applying kube-public/local-registry-hosting: {e}"))?;
    Ok(())
}

/// Why a node is not ready to be judged, or `None` when it is: Ready, and
/// without taints, since preflight counts a tainted node as unschedulable.
pub fn not_ready(node: &Node) -> Option<String> {
    let name = node.metadata.name.clone().unwrap_or_default();
    let ready = node
        .status
        .as_ref()
        .and_then(|s| s.conditions.as_ref())
        .and_then(|c| c.iter().find(|c| c.type_ == "Ready"))
        .is_some_and(|c| c.status == "True");
    if !ready {
        return Some(format!("{name} is not Ready"));
    }
    let taints: Vec<String> = node
        .spec
        .as_ref()
        .and_then(|s| s.taints.as_ref())
        .into_iter()
        .flatten()
        .map(|t| format!("{}:{}", t.key, t.effect))
        .collect();
    (!taints.is_empty()).then(|| format!("{name} has the taints {}", taints.join(", ")))
}

/// Waits until every node is Ready and has no taints.
pub async fn wait_ready(reader: &Reader, limit: Duration, every: Duration) -> anyhow::Result<()> {
    let start = tokio::time::Instant::now();
    loop {
        let why = match reader.list::<Node>(&ListParams::default()).await {
            Ok(nodes) if nodes.items.is_empty() => "there is no node yet".to_owned(),
            Ok(nodes) => match nodes.items.iter().find_map(not_ready) {
                None => return Ok(()),
                Some(why) => why,
            },
            Err(e) => format!("the cluster does not answer: {e}"),
        };
        if start.elapsed() >= limit {
            anyhow::bail!("the node was not ready within {} s: {why}", limit.as_secs());
        }
        tokio::time::sleep(every).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn versions_from_kind_version() {
        assert_eq!(
            version("kind v0.30.0 go1.25.1 darwin/arm64"),
            Some((0, 30, 0))
        );
        assert_eq!(
            version("kind v0.14.0 go1.18.2 linux/amd64"),
            Some((0, 14, 0))
        );
        assert_eq!(version("kind v0.33.0-alpha+abc go1.26.7"), Some((0, 33, 0)));
        assert!(version("kind v0.13.0 go1.17").is_some_and(|v| v < OLDEST));
        // kind v0.30.0 writes kubeadm's v1beta3 config, which Kubernetes 1.37 refuses.
        assert!(version("kind v0.30.0 go1.25.1 darwin/arm64").is_some_and(|v| v < OLDEST));
        assert!(version("kind v0.33.0 go1.26.7 darwin/arm64").is_some_and(|v| v >= OLDEST));
        assert_eq!(version("no version"), None);
    }

    /// The config file is the script's: its feature gates, its API and its
    /// pull settings, word for word.
    #[test]
    fn the_config_is_agent_substrate_s() {
        let config: serde_json::Value = serde_saphyr::from_str(CONFIG).expect("YAML");
        assert_eq!(
            config["featureGates"],
            serde_json::json!({ "ClusterTrustBundle": true, "ClusterTrustBundleProjection": true, "PodCertificateRequest": true })
        );
        assert_eq!(
            config["runtimeConfig"],
            serde_json::json!({ "certificates.k8s.io/v1beta1": "true" })
        );
        assert_eq!(config["networking"]["ipFamily"], "ipv4");
        assert_eq!(config["nodes"].as_array().map(Vec::len), Some(1));
        let patch = config["kubeadmConfigPatches"][0].as_str().expect("patch");
        assert!(
            patch.contains("serializeImagePulls: false")
                && patch.contains("maxParallelImagePulls: 4")
        );
        assert_eq!(
            hosts_toml("tenir-registry"),
            "[host.\"http://tenir-registry:5000\"]\n"
        );
    }

    #[test]
    fn a_free_port_is_neither_published_nor_listened_on() {
        let taken = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("listen");
        let busy = taken.local_addr().expect("addr").port();
        let published = Container {
            name: "other-registry".into(),
            image: "registry:3".into(),
            running: true,
            networks: vec![],
            ports: vec![("127.0.0.1".into(), busy + 1, 5000)],
            kind_cluster: None,
            onboard_cluster: None,
        };
        let port = free_port(&[published], busy).expect("a port");
        assert!(port != busy && port != busy + 1, "{port}");
    }

    #[test]
    fn a_registry_of_its_own_or_the_one_named() {
        let kind_registry = Container {
            name: "kind-registry".into(),
            image: "registry:2".into(),
            running: true,
            networks: vec!["kind".into()],
            ports: vec![("127.0.0.1".into(), 5001, 5000)],
            kind_cluster: None,
            onboard_cluster: None,
        };
        let own = local_registry(
            "tenir",
            None,
            None,
            None,
            std::slice::from_ref(&kind_registry),
        )
        .expect("a registry")
        .expect("local");
        assert_eq!(own.name, "tenir-registry");
        assert!(own.started);
        assert_ne!(own.port, 5001, "kind-registry has 5001");
        let named = local_registry(
            "tenir",
            Some("localhost:5001/tenir"),
            None,
            None,
            &[kind_registry],
        )
        .expect("a registry")
        .expect("local");
        assert_eq!(
            (named.name.as_str(), named.port, named.started),
            ("kind-registry", 5001, false)
        );
        assert!(local_registry("tenir", Some("localhost:5009/x"), None, None, &[]).is_err());
        assert_eq!(
            local_registry("tenir", Some("ghcr.io/acme/agents"), None, None, &[]).expect("ok"),
            None
        );
    }

    #[tokio::test]
    async fn the_fetch_keeps_kind_only_when_its_sum_is_the_release_s() {
        let server = MockServer::start().await;
        let binary = b"#!/bin/sh\necho kind v0.33.0 go1.26.7 test/arch\n".to_vec();
        Mock::given(method("GET"))
            .and(path(format!("/{VERSION}/kind-test-arch")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(binary.clone()))
            .mount(&server)
            .await;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let tools = dir.path().join("tools");
        let wrong = "0".repeat(64);
        let error = fetch(&tools, &server.uri(), "test-arch", &wrong)
            .await
            .expect_err("a file that is not the release is refused");
        assert!(error.to_string().contains("nothing was kept"), "{error}");
        assert!(!own_copy(&tools).exists(), "nothing installed");
        let path = fetch(&tools, &server.uri(), "test-arch", &sum_of(&binary))
            .await
            .expect("fetched");
        assert_eq!(path, own_copy(&tools));
        assert_eq!(std::fs::read(&path).expect("read"), binary);
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777,
            0o755
        );
        let missing = fetch(&tools, &server.uri(), "no-such-arch", &wrong).await;
        assert!(missing.is_err());
    }

    fn node(ready: &str, taints: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "apiVersion": "v1", "kind": "NodeList",
            "items": [{
                "metadata": { "name": "tenir-control-plane" },
                "spec": { "taints": taints },
                "status": { "conditions": [{ "type": "Ready", "status": ready }] },
            }],
        })
    }

    #[tokio::test]
    async fn waits_until_the_node_is_ready_and_untainted() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/nodes"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(node("False", serde_json::json!([]))),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/nodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(node(
                "True",
                serde_json::json!([{ "key": "node.kubernetes.io/not-ready", "effect": "NoSchedule" }]),
            )))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/nodes"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(node("True", serde_json::json!(null))),
            )
            .mount(&server)
            .await;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let kubeconfig = dir.path().join("kubeconfig");
        std::fs::write(
            &kubeconfig,
            serde_json::to_vec(&serde_json::json!({
                "apiVersion": "v1", "kind": "Config",
                "clusters": [{ "name": "c", "cluster": { "server": server.uri() } }],
                "contexts": [{ "name": "kind-tenir", "context": { "cluster": "c", "user": "u" } }],
                "users": [{ "name": "u", "user": { "token": "t" } }],
                "current-context": "kind-tenir",
            }))
            .expect("JSON"),
        )
        .expect("write");
        let reader = Reader::from_kubeconfig(&kubeconfig, None)
            .await
            .expect("reader");
        wait_ready(&reader, Duration::from_secs(10), Duration::from_millis(10))
            .await
            .expect("ready");
        assert_eq!(server.received_requests().await.expect("recorded").len(), 3);
        let error = wait_ready(&reader, Duration::from_millis(0), Duration::from_millis(1)).await;
        assert!(error.is_ok(), "the third answer stays ready");

        let stuck = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/nodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(node(
                "True",
                serde_json::json!([{ "key": "node.kubernetes.io/not-ready", "effect": "NoSchedule" }]),
            )))
            .mount(&stuck)
            .await;
        std::fs::write(
            &kubeconfig,
            std::fs::read_to_string(&kubeconfig)
                .expect("read")
                .replace(&server.uri(), &stuck.uri()),
        )
        .expect("write");
        let reader = Reader::from_kubeconfig(&kubeconfig, None)
            .await
            .expect("reader");
        let error = wait_ready(
            &reader,
            Duration::from_millis(50),
            Duration::from_millis(10),
        )
        .await
        .expect_err("never ready");
        assert!(
            error
                .to_string()
                .contains("has the taints node.kubernetes.io/not-ready:NoSchedule"),
            "{error}"
        );
    }
}
