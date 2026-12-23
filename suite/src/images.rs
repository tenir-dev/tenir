// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The pack images in the charter's registry, which in the suite is the
//! kind cluster's local registry. Tenir has no copier of its own yet, so the
//! suite copies what `tenir render --copies` lists, with crane, and leaves
//! the copies that are already there.

use std::process::Command;

use anyhow::{Context, bail};
use tenir_packs::{Index, mirror};
use tenir_record::platform::Platform;
use tenir_record::values::RegistryPath;

/// Where this machine reaches the suite's registry: `localhost:5001`, or
/// the port `KIND_REGISTRY_PORT` names, for a run beside another cluster
/// whose registry holds 5001. Pods reach it as `kind-registry` either way.
pub fn registry() -> String {
    format!(
        "localhost:{}",
        std::env::var("KIND_REGISTRY_PORT").unwrap_or_else(|_| "5001".into())
    )
}

/// The suite's registry under its address on the cluster's Docker network,
/// as `<address>:5000`: the name that what runs inside the cluster reaches
/// it by, the nodes' runtime (`suite/cluster/registry-address.sh` tells each
/// node to reach it over plain HTTP) and a worker's own image fetch alike.
/// The suite's charters name the registry so: a worker fetches an actor's
/// image from its own pod, where `localhost:5001` is the pod itself. What
/// runs on this machine reaches the same registry by [`registry`]: see
/// [`on_host`] and [`host_endpoint`].
pub fn cluster_registry() -> anyhow::Result<String> {
    static ADDRESS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if let Some(address) = ADDRESS.get() {
        return Ok(address.clone());
    }
    let network =
        std::env::var("KIND_EXPERIMENTAL_DOCKER_NETWORK").unwrap_or_else(|_| "kind".into());
    let container = if network == "kind" {
        "kind-registry".to_owned()
    } else {
        format!("{network}-registry")
    };
    let format = format!("{{{{(index .NetworkSettings.Networks \"{network}\").IPAddress}}}}");
    let out = Command::new("docker")
        .args(["inspect", "-f", &format, &container])
        .output()
        .with_context(|| format!("docker inspect {container}"))?;
    let address = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() || address.parse::<std::net::Ipv4Addr>().is_err() {
        bail!("{container} has no IPv4 address on {network}: {address:?}");
    }
    Ok(ADDRESS.get_or_init(|| format!("{address}:5000")).clone())
}

/// `reference` as this machine reaches it: an image the charters name under
/// the registry's address on the cluster's network, under this machine's
/// name for the same registry, [`registry`]; any other as it is. A machine
/// whose Docker does not route to its containers' addresses, as on macOS,
/// reaches the registry by that name alone.
pub fn on_host(reference: &str) -> anyhow::Result<String> {
    Ok(renamed(reference, &cluster_registry()?, &registry()))
}

/// `reference` with the registry `from` named `to`; any other as it is.
fn renamed(reference: &str, from: &str, to: &str) -> String {
    match reference.strip_prefix(&format!("{from}/")) {
        Some(rest) => format!("{to}/{rest}"),
        None => reference.to_owned(),
    }
}

/// The endpoint setting by which the keeper, run on this machine, reads the
/// registry that the charters name under its address on the cluster's
/// network: at this machine's name for it, over plain HTTP.
pub fn host_endpoint() -> anyhow::Result<String> {
    Ok(endpoint(&cluster_registry()?, &registry()))
}

fn endpoint(name: &str, reached_at: &str) -> String {
    format!("{name}=http://{reached_at}")
}

fn crane(args: &[&str]) -> anyhow::Result<String> {
    let out = Command::new("crane")
        .args(args)
        .output()
        .with_context(|| format!("crane {}", args.join(" ")))?;
    if !out.status.success() {
        bail!(
            "crane {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

pub fn copy(packs: &Index, platform: &Platform, registry: &RegistryPath) -> anyhow::Result<()> {
    copy_all(&mirror::copies(packs, platform, registry))
}

pub fn copy_all(copies: &[mirror::Copy]) -> anyhow::Result<()> {
    for copy in copies {
        let pinned = copy.to.rsplit_once('@').map(|(_, d)| d.to_owned());
        // This machine copies to the registry by its own name for it.
        let to = on_host(&copy.to)?;
        let present = crane(&["digest", &to]).ok();
        if present.is_some() && present == pinned {
            continue;
        }
        let sources = sources(&copy.from);
        let from = copy_from_one_of(&sources, &to)?;
        println!("  copied {from} to {}", copy.to);
    }
    Ok(())
}

/// Where an image can be read. Docker's own images stand in three public
/// registries under the same digests, each with a limit of its own on what
/// one address may read, and GitHub's machines share their addresses with
/// others. An image pinned by its digest is the same image from any of them.
fn sources(from: &str) -> Vec<String> {
    const LIBRARIES: [&str; 3] = [
        "public.ecr.aws/docker/library/",
        "mirror.gcr.io/library/",
        "docker.io/library/",
    ];
    let mut sources = vec![from.to_owned()];
    let bare = LIBRARIES
        .iter()
        .find_map(|library| from.strip_prefix(library))
        .or_else(|| (!from.contains('/')).then_some(from));
    if let Some(image) = bare
        && image.contains("@sha256:")
    {
        let others = LIBRARIES.iter().map(|library| format!("{library}{image}"));
        sources.extend(others.filter(|other| other != from));
    }
    sources
}

/// Copies the image from the first of its sources that gives it, and asks all
/// of them again after a pause. Gives the source.
fn copy_from_one_of<'a>(sources: &'a [String], to: &str) -> anyhow::Result<&'a str> {
    let mut refusals = Vec::new();
    for pause in [0, 20, 60] {
        std::thread::sleep(std::time::Duration::from_secs(pause));
        refusals.clear();
        for from in sources {
            match crane(&["copy", from, to]) {
                Ok(_) => return Ok(from),
                Err(e) => {
                    let said = format!("{e:#}");
                    let last = said.lines().last().unwrap_or_default();
                    println!("  not copied from {from}: {last}");
                    let host = from.split('/').next().unwrap_or(from);
                    // The registry's own words come last.
                    let word = last.rsplit(": ").next().unwrap_or(last);
                    refusals.push(format!("{host} says {word}"));
                }
            }
        }
    }
    let image = sources[0].split('@').next().unwrap_or(&sources[0]);
    bail!(
        "the image {image} could not be copied: {}",
        refusals.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::{endpoint, renamed, sources};

    #[test]
    fn dockers_own_images_are_read_from_three_registries() {
        assert_eq!(
            sources("public.ecr.aws/docker/library/redis:8@sha256:ef21"),
            [
                "public.ecr.aws/docker/library/redis:8@sha256:ef21",
                "mirror.gcr.io/library/redis:8@sha256:ef21",
                "docker.io/library/redis:8@sha256:ef21",
            ]
        );
        assert_eq!(sources("postgres:18@sha256:9a8a").len(), 4);
        // Without a digest another registry may hold another image, and
        // anything else stands in one place.
        for alone in ["postgres:18", "quay.io/argoproj/argocd:v3@sha256:296e"] {
            assert_eq!(sources(alone), [alone]);
        }
    }

    /// This machine copies to, and reads, the registry the charters name
    /// under its address on the cluster's network by its own name for it,
    /// and leaves any other image as it is.
    #[test]
    fn the_host_reaches_the_cluster_s_name_by_its_own() {
        assert_eq!(
            renamed(
                "172.18.0.4:5000/tenir/ax-task-runner:28c4@sha256:34b6",
                "172.18.0.4:5000",
                "localhost:5001"
            ),
            "localhost:5001/tenir/ax-task-runner:28c4@sha256:34b6"
        );
        for other in [
            "ghcr.io/tenir-dev/tenir-packs/ax-server:28c4",
            "localhost:5001/tenir/argocd:v3.6.1",
            "172.18.0.40:5000/tenir/x",
        ] {
            assert_eq!(renamed(other, "172.18.0.4:5000", "localhost:5001"), other);
        }
        let setting = endpoint("172.18.0.4:5000", "localhost:5001");
        assert_eq!(setting, "172.18.0.4:5000=http://localhost:5001");
        // The keeper's trial settings take it as their endpoint, over HTTP.
        let mut trial = tenir_keeper::trial::TrialSettings::new("", "");
        trial.endpoints = vec![setting.parse().expect("an endpoint setting")];
        assert_eq!(trial.endpoints[0].to_string(), setting);
        assert!(trial.endpoints[0].plain_http);
    }
}
