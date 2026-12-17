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
/// as `<address>:5000`: the one name that this machine, the nodes' runtime
/// (`suite/cluster/registry-address.sh` tells each node to reach it over
/// plain HTTP) and a worker's own image fetch all reach. The suite's
/// charters name the registry so: a worker fetches an actor's image from
/// its own pod, where `localhost:5001` is the pod itself.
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

/// Whether `reference` names an image on this machine's loopback, which
/// crane reaches over plain HTTP by itself.
fn on_loopback(reference: &str) -> bool {
    reference.starts_with("localhost:") || reference.starts_with("127.0.0.1:")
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
        // The registry under its address on the cluster's network speaks
        // plain HTTP, as it does on the loopback.
        let insecure: &[&str] = if on_loopback(&copy.to) {
            &[]
        } else {
            &["--insecure"]
        };
        let present = crane(&[&["digest"], insecure, &[copy.to.as_str()]].concat()).ok();
        if present.is_some() && present == pinned {
            continue;
        }
        crane(&[&["copy"], insecure, &[copy.from.as_str(), copy.to.as_str()]].concat())?;
        println!("  copied {} to {}", copy.from, copy.to);
    }
    Ok(())
}
