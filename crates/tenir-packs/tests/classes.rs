// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Every pack parameter names the class of changing it: the gate takes who
//! may change it from there, so a pack without one does not load.

use std::path::{Path, PathBuf};

use tenir_packs::Index;

/// Every pack of this release, as `(path below packs/, text)`.
fn packs() -> Vec<(String, String)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                out.push((relative, text));
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packs");
    let mut files = Vec::new();
    walk(&root, &root, &mut files);
    files
}

#[test]
fn the_packs_load_with_a_class_for_every_parameter() {
    Index::from_files(packs()).expect("the packs load");
}

#[test]
fn a_parameter_without_a_class_does_not_load() {
    let files: Vec<(String, String)> = packs()
        .into_iter()
        .map(|(path, text)| {
            if path == "worker-pool/pack.yaml" {
                let mut dropped = false;
                let text = text
                    .lines()
                    .filter(|line| {
                        let drop = !dropped && line.trim_start().starts_with("change:");
                        dropped |= drop;
                        !drop
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(dropped, "worker-pool's first parameter has a class to drop");
                (path, text + "\n")
            } else {
                (path, text)
            }
        })
        .collect();
    let errors = Index::from_files(files).expect_err("a parameter without a class");
    let text = format!("{errors:?}");
    assert!(text.contains("parameters[0].change"), "{text}");
}
