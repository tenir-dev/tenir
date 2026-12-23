// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir render`: a cluster's generated tree from a record, through the one
//! renderer that the keeper and the gate use.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use tenir_packs::mirror;
use tenir_packs::render::{ArgoCd, render};
use tenir_record::{Name, RecordPath, Snapshot};

#[derive(Debug, clap::Args)]
pub struct Render {
    /// The record repository.
    #[arg(long, default_value = ".")]
    pub repo: PathBuf,
    /// The cluster whose tree to render.
    #[arg(long)]
    pub cluster: String,
    /// Write the tree under this directory instead of into the record, where
    /// it replaces the generated files that are there.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Print the images to copy into the charter's mirror, `from to` on
    /// each line, instead of rendering. Without a mirror, nothing.
    #[arg(long)]
    pub copies: bool,
}

/// Exits with 0 when the tree is written, 1 when it cannot be rendered, and
/// 2 when the record cannot be read.
pub fn run(args: &Render) -> anyhow::Result<ExitCode> {
    let cluster =
        Name::new(args.cluster.as_str()).map_err(|e| anyhow::anyhow!("--cluster: {e}"))?;
    let (record, errors) = Snapshot::from_dir(&args.repo)
        .with_context(|| format!("reading the record at {}", args.repo.display()))?;
    if !errors.is_empty() {
        for error in &errors {
            eprintln!("{error}");
        }
        return Ok(ExitCode::from(2));
    }
    let packs = super::packs()?;
    if args.copies {
        let registry = record
            .charters
            .get(&cluster)
            .and_then(|c| c.registry())
            .and_then(|registry| registry.mirror());
        if let (Some(registry), Some(platform)) = (registry, record.platforms.get(&cluster)) {
            for copy in mirror::copies(&packs, platform, registry) {
                println!("{} {}", copy.from, copy.to);
            }
        }
        return Ok(ExitCode::SUCCESS);
    }
    let tree = match render(&record, &cluster, &packs, &ArgoCd) {
        Ok(tree) => tree,
        Err(errors) => {
            for error in &errors {
                eprintln!("{error}");
            }
            return Ok(ExitCode::from(1));
        }
    };
    let root = args.out.as_deref().unwrap_or(&args.repo);
    if args.out.is_none() {
        remove_stale(&record, &cluster, &tree.files, root)?;
    }
    for (path, bytes) in &tree.files {
        let file = root.join(path.to_string());
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        std::fs::write(&file, bytes).with_context(|| format!("writing {}", file.display()))?;
    }
    eprintln!("{} files under {}", tree.files.len(), root.display());
    Ok(ExitCode::SUCCESS)
}

/// Removes the record's generated files of `cluster` under `system/`,
/// `serving/`, `apps/`, `ax/` and `models/`, which the renderer produces,
/// that the tree no longer has.
fn remove_stale(
    record: &Snapshot,
    cluster: &Name,
    keep: &std::collections::BTreeMap<RecordPath, Vec<u8>>,
    root: &Path,
) -> anyhow::Result<()> {
    for path in record.files.keys() {
        let Ok(parsed) = RecordPath::parse(path) else {
            continue;
        };
        if matches!(&parsed, RecordPath::Generated { cluster: c, .. } if c == cluster)
            && !keep.contains_key(&parsed)
        {
            let file = root.join(path);
            std::fs::remove_file(&file).with_context(|| format!("removing {}", file.display()))?;
        }
    }
    Ok(())
}
