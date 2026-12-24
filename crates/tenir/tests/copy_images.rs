// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir copy-images --list`: the images a release runs, as the packs pin
//! them, and Tenir's own last, in the order the copy goes. The copy itself
//! is tested in tenir-oci, against a registry.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

fn copy_images(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tenir"))
        .arg("copy-images")
        .args(args)
        .env_remove("TENIR_IMAGE_REPOSITORY")
        .output()
        .expect("tenir runs")
}

/// Every image under `images:` in the packs' files, as the quickstart read
/// them with `sed`, but those of the packs that only models need.
fn pinned_in_the_packs() -> BTreeSet<String> {
    let packs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs");
    let index = tenir_packs::Index::load(&packs).expect("the index");
    let only_models = tenir_packs::needs::only_for_models(&index);
    let mut found = BTreeSet::new();
    for entry in std::fs::read_dir(&packs).expect("the packs") {
        let entry = entry.expect("an entry");
        let name = entry.file_name();
        if only_models.contains(&name.to_str().expect("a name")) {
            continue;
        }
        let file = entry.path().join("pack.yaml");
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let pack: Value = serde_saphyr::from_str(&text).expect("a pack");
        for image in pack["images"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
        {
            found.insert(image.as_str().expect("an image").to_owned());
        }
    }
    found
}

/// Tenir's own image goes last: the keeper finds a new release by its tag,
/// and must not start the upgrade before the other images are in.
#[test]
fn the_list_is_every_image_the_packs_pin_and_tenir_s_own_last() {
    let output = copy_images(&["--to", "localhost:5001/acme", "--list"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).expect("text");
    let lines: Vec<(&str, &str)> = text
        .lines()
        .map(|line| line.split_once(' ').expect("from to"))
        .collect();
    let version = env!("CARGO_PKG_VERSION");
    let (tenir, pinned) = lines.split_last().expect("lines");
    assert_eq!(
        tenir,
        &(
            format!("ghcr.io/tenir-dev/tenir:{version}").as_str(),
            format!("localhost:5001/acme/tenir:{version}").as_str()
        )
    );
    let listed: BTreeSet<String> = pinned.iter().map(|(from, _)| (*from).to_owned()).collect();
    assert_eq!(listed.len(), pinned.len(), "each image once");
    assert_eq!(listed, pinned_in_the_packs());
    for (from, to) in pinned {
        let (name, digest) = from.split_once('@').expect("pinned by digest");
        let last = name.rsplit('/').next().expect("a name");
        let last = last.split(':').next().expect("a name");
        assert!(
            to.starts_with(&format!("localhost:5001/acme/{last}")) && to.ends_with(digest),
            "{from} goes to {to}"
        );
    }
}

/// This release serves no model yet, so a charter changes nothing in the
/// list; one that cannot be read is an error, never an empty list.
#[test]
fn a_charter_without_models_copies_the_same_images() {
    let charter = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/records/trees/lab/charter/lab.yaml");
    let charter = charter.to_str().expect("a path");
    let to = ["--to", "localhost:5001/acme", "--list"];
    let without = copy_images(&to);
    let with = copy_images(&[&to[..], &["--charter", charter]].concat());
    assert!(
        with.status.success(),
        "{}",
        String::from_utf8_lossy(&with.stderr)
    );
    assert_eq!(with.stdout, without.stdout);
    let missing = copy_images(&[&to[..], &["--charter", "charter/none.yaml"]].concat());
    assert!(!missing.status.success());
    assert!(missing.stdout.is_empty());
}

#[test]
fn a_registry_path_that_is_not_one_is_refused() {
    let output = copy_images(&["--to", "Not A Registry", "--list"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--to"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn tenir_s_own_image_comes_from_the_repository_named_under_this_release_s_tag() {
    let version = env!("CARGO_PKG_VERSION");
    let last = |output: Output| {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("text")
            .lines()
            .last()
            .expect("a line")
            .to_owned()
    };
    let wanted = format!("ghcr.io/avery/tenir:{version} localhost:5001/acme/tenir:{version}");
    assert_eq!(
        last(copy_images(&[
            "--to",
            "localhost:5001/acme",
            "--list",
            "--image-repository",
            "ghcr.io/avery/tenir"
        ])),
        wanted
    );
    let by_variable = Command::new(env!("CARGO_BIN_EXE_tenir"))
        .args(["copy-images", "--to", "localhost:5001/acme", "--list"])
        .env("TENIR_IMAGE_REPOSITORY", "ghcr.io/avery/tenir")
        .output()
        .expect("tenir runs");
    assert_eq!(
        last(by_variable),
        wanted,
        "TENIR_IMAGE_REPOSITORY names it too"
    );
    for image in [
        "ghcr.io/avery/tenir:0.6.900",
        "ghcr.io/avery/tenir@sha256:0",
    ] {
        let output = copy_images(&[
            "--to",
            "localhost:5001/acme",
            "--list",
            "--image-repository",
            image,
        ]);
        assert!(
            !output.status.success(),
            "{image} is an image, not a repository"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("--image-repository"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
