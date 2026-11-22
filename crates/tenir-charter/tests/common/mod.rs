// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Pairs of snapshots built from fixtures: a base tree under
//! `fixtures/records/trees/`, and a head made by removing the files a case
//! lists and laying the case's `head/` directory over the rest.

// Each test binary compiles this module and uses only some of it.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

pub fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

/// Every file under `dir`, by its path relative to `dir`.
pub fn read_tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(relative, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    if dir.exists() {
        walk(dir, dir, &mut out);
    }
    out
}

pub struct Pair<C> {
    pub name: String,
    pub case: C,
    pub base: BTreeMap<String, Vec<u8>>,
    pub head: BTreeMap<String, Vec<u8>>,
}

/// The cases under `fixtures/<dir>/`, each with its `case.yaml` read as `C`,
/// which names the base tree and the files to remove.
pub fn pairs<C: DeserializeOwned>(
    dir: &str,
    base_of: impl Fn(&C) -> &str,
    removed: impl Fn(&C) -> &[String],
) -> Vec<Pair<C>> {
    let root = fixtures().join(dir);
    let mut cases: Vec<PathBuf> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.join("case.yaml").exists())
        .collect();
    cases.sort();
    assert!(!cases.is_empty(), "no cases under {}", root.display());
    cases
        .into_iter()
        .map(|dir| {
            let name = dir.file_name().unwrap().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(dir.join("case.yaml")).unwrap();
            let case: C =
                serde_saphyr::from_str(&text).unwrap_or_else(|e| panic!("{name}/case.yaml: {e}"));
            let base = read_tree(&fixtures().join("records/trees").join(base_of(&case)));
            let mut head = base.clone();
            for path in removed(&case) {
                assert!(
                    head.remove(path).is_some(),
                    "{name}: {path} is not in the base"
                );
            }
            head.extend(read_tree(&dir.join("head")));
            Pair {
                name,
                case,
                base,
                head,
            }
        })
        .collect()
}
