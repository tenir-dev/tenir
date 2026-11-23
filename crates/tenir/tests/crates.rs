// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The crate diagram in the architecture's building block view is generated
//! from the workspace's manifests. This test fails when the page differs
//! from them; with `TENIR_UPDATE_CRATES=1` it writes the page instead. It
//! reads the manifests as files and never runs cargo, so it behaves the same
//! under the clock job's moved clock.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const PAGE: &str = "docs/architecture/05-building-block-view.md";
const BEGIN: &str = "<!-- The crate diagram starts here. TENIR_UPDATE_CRATES=1 cargo test -p tenir --test crates writes it. -->";
const END: &str = "<!-- The crate diagram ends here. -->";

/// A member of the workspace: whether it builds a binary, and the members
/// its `[dependencies]` name. Dev-dependencies are left out.
struct Crate {
    binary: bool,
    uses: BTreeSet<String>,
}

fn manifest(path: &Path) -> toml::Table {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.parse()
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Every member the root manifest names, by package name.
fn workspace(root: &Path) -> BTreeMap<String, Crate> {
    let top = manifest(&root.join("Cargo.toml"));
    let mut dirs = Vec::new();
    for member in top["workspace"]["members"]
        .as_array()
        .expect("a list of members")
    {
        let member = member.as_str().expect("a member is a path");
        match member.strip_suffix("/*") {
            Some(parent) => {
                let mut found: Vec<PathBuf> = std::fs::read_dir(root.join(parent))
                    .expect("the members' folder")
                    .map(|entry| entry.expect("a folder entry").path())
                    .filter(|dir| dir.join("Cargo.toml").is_file())
                    .collect();
                found.sort();
                dirs.extend(found);
            }
            None => dirs.push(root.join(member)),
        }
    }
    let read: Vec<(String, bool, Vec<String>)> = dirs
        .iter()
        .map(|dir| {
            let toml = manifest(&dir.join("Cargo.toml"));
            let name = toml["package"]["name"].as_str().expect("a package name");
            let binary = dir.join("src/main.rs").is_file() || toml.contains_key("bin");
            let uses = toml
                .get("dependencies")
                .and_then(toml::Value::as_table)
                .map(|deps| {
                    deps.iter()
                        .map(|(key, value)| {
                            let renamed = value.get("package").and_then(toml::Value::as_str);
                            renamed.unwrap_or(key).to_owned()
                        })
                        .collect()
                })
                .unwrap_or_default();
            (name.to_owned(), binary, uses)
        })
        .collect();
    let names: BTreeSet<String> = read.iter().map(|(name, ..)| name.clone()).collect();
    read.into_iter()
        .map(|(name, binary, uses)| {
            let uses = uses.into_iter().filter(|dep| names.contains(dep)).collect();
            (name, Crate { binary, uses })
        })
        .collect()
}

/// Every crate that `from` reaches through its dependencies.
fn reaches(crates: &BTreeMap<String, Crate>, from: &str) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut next: Vec<&String> = crates[from].uses.iter().collect();
    while let Some(name) = next.pop() {
        if seen.insert(name.clone()) {
            next.extend(crates[name].uses.iter());
        }
    }
    seen
}

/// The dependencies of `name` that none of its other dependencies reaches:
/// an arrow that another path already implies is left out.
fn drawn<'a>(crates: &'a BTreeMap<String, Crate>, name: &str) -> Vec<&'a str> {
    let uses = &crates[name].uses;
    uses.iter()
        .filter(|dep| {
            !uses
                .iter()
                .any(|other| other != *dep && reaches(crates, other).contains(*dep))
        })
        .map(String::as_str)
        .collect()
}

fn listed(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// What goes between the page's two markers.
fn block(crates: &BTreeMap<String, Crate>) -> String {
    let id = |name: &str| name.replace('-', "_");
    let (mut nodes, mut arrows, mut said, mut rows) =
        (String::new(), String::new(), Vec::new(), String::new());
    for (name, krate) in crates {
        let shape = if krate.binary {
            format!("[[{name}]]")
        } else {
            format!("[{name}]")
        };
        nodes.push_str(&format!("  {}{shape}\n", id(name)));
        let to = drawn(crates, name);
        for dep in &to {
            arrows.push_str(&format!("  {} --> {}\n", id(name), id(dep)));
        }
        if !to.is_empty() {
            said.push(format!("{name} depends on {}", listed(&to)));
        }
        let all: Vec<String> = krate.uses.iter().map(|dep| format!("`{dep}`")).collect();
        let all = if all.is_empty() {
            "No other crate of the workspace".to_owned()
        } else {
            all.join(", ")
        };
        rows.push_str(&format!("| `{name}` | {all} |\n"));
    }
    format!(
        "```mermaid\nflowchart TB\n  accTitle: The crates\n  accDescr: Generated from the workspace's manifests. {}.\n\n{nodes}\n{arrows}```\n\nEvery direct dependency between the workspace's crates, the ones the diagram leaves out included:\n\n| Crate | Depends on |\n| --- | --- |\n{rows}",
        said.join(". ")
    )
}

#[test]
fn the_crate_diagram_is_the_one_the_manifests_give() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = root.join(PAGE);
    let page = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let (before, rest) = page
        .split_once(BEGIN)
        .unwrap_or_else(|| panic!("{} has no line {BEGIN}", path.display()));
    let (_, after) = rest
        .split_once(END)
        .unwrap_or_else(|| panic!("{} has no line {END}", path.display()));
    let generated = format!(
        "{before}{BEGIN}\n\n{}\n{END}{after}",
        block(&workspace(&root))
    );
    if std::env::var_os("TENIR_UPDATE_CRATES").is_some() {
        std::fs::write(&path, generated).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        return;
    }
    assert!(
        page == generated,
        "{} is out of date: run TENIR_UPDATE_CRATES=1 cargo test -p tenir --test crates",
        path.display()
    );
}

#[test]
fn an_arrow_another_path_implies_is_left_out() {
    let krate = |uses: &[&str]| Crate {
        binary: false,
        uses: uses.iter().map(|dep| (*dep).to_owned()).collect(),
    };
    let crates = BTreeMap::from([
        ("a".to_owned(), krate(&["b", "c", "d"])),
        ("b".to_owned(), krate(&["c"])),
        ("c".to_owned(), krate(&[])),
        ("d".to_owned(), krate(&[])),
    ]);
    assert_eq!(drawn(&crates, "a"), ["b", "d"]);
    assert_eq!(drawn(&crates, "b"), ["c"]);
}
