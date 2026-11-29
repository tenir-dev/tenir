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
        let present = crane(&["digest", &copy.to]).ok();
        if present.is_some() && present == pinned {
            continue;
        }
        crane(&["copy", &copy.from, &copy.to])?;
        println!("  copied {} to {}", copy.from, copy.to);
    }
    Ok(())
}
