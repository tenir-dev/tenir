// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Embeds the packs under `packs/`, so that the binary carries them: each
//! pack's `pack.yaml`, `templates/` and `upstream/`. The rest of a pack's
//! directory, such as its protos and licence, is for building and reading.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let root = manifest.join("../../packs");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut files = Vec::new();
    walk(&root, &root, &mut files);
    files.sort();
    let mut out = String::from("&[\n");
    for relative in &files {
        let absolute = root.join(relative);
        writeln!(
            out,
            "    ({relative:?}, include_str!({:?})),",
            absolute.display().to_string()
        )
        .expect("writing to a string");
    }
    out.push_str("]\n");
    let dest = PathBuf::from(std::env::var("OUT_DIR").expect("set by cargo")).join("packs.rs");
    std::fs::write(dest, out).expect("writing the embedded pack list");
}

fn walk(root: &Path, dir: &Path, files: &mut Vec<String>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            walk(root, &path, files);
        } else {
            let relative = path.strip_prefix(root).expect("under the root");
            let parts: Vec<String> = relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            let carried = match parts.as_slice() {
                [_, file] => file == "pack.yaml",
                [_, dir, ..] => dir == "templates" || dir == "upstream",
                _ => false,
            };
            if carried {
                files.push(parts.join("/"));
            }
        }
    }
}
