// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The packs the suite's keeper and gate use: those that ship with Tenir,
//! and the packs a scenario adds for a fault of its own.

use std::path::Path;
use std::sync::Mutex;

use tenir_packs::Index;

static ADDED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Adds the pack under `suite/packs/<name>` to what the keeper and the gate
/// load from now on.
pub fn add(name: &str) -> anyhow::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("packs");
    let mut files = Vec::new();
    for entry in walk(&root.join(name))? {
        let relative = entry
            .strip_prefix(&root)?
            .to_string_lossy()
            .replace('\\', "/");
        files.push((relative, std::fs::read_to_string(&entry)?));
    }
    ADDED.lock().expect("the packs").extend(files);
    Ok(())
}

fn walk(dir: &Path) -> anyhow::Result<Vec<std::path::PathBuf>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            out.extend(walk(&path)?);
        } else {
            out.push(path);
        }
    }
    Ok(out)
}

/// Puts the previous release's `name` pack, kept under
/// `suite/packs/previous/<name>`, in place of this release's, until
/// `forget(name)`.
pub fn previous(name: &str) -> anyhow::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/previous");
    let mut files = Vec::new();
    for entry in walk(&root.join(name))? {
        let relative = entry
            .strip_prefix(&root)?
            .to_string_lossy()
            .replace('\\', "/");
        files.push((relative, std::fs::read_to_string(&entry)?));
    }
    anyhow::ensure!(!files.is_empty(), "no previous {name} pack");
    ADDED.lock().expect("the packs").extend(files);
    Ok(())
}

/// Drops every pack a scenario added or put in place, so that one
/// scenario's packs, even one that failed, never reach the next.
pub fn forget_all() {
    ADDED.lock().expect("the packs").clear();
}

/// Drops what was put in place of `name`'s pack.
pub fn forget(name: &str) {
    let prefix = format!("{name}/");
    ADDED
        .lock()
        .expect("the packs")
        .retain(|(path, _)| !path.starts_with(&prefix));
}

pub fn index() -> anyhow::Result<Index> {
    Index::builtin_with(ADDED.lock().expect("the packs").clone())
        .map_err(|e| anyhow::anyhow!("the packs: {e:?}"))
}
