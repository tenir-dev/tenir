// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::path::{Path, PathBuf};

use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, Generated, NoMarks, RenderError, render};
use tenir_record::{Name, RecordPath, Snapshot};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/render")
}

fn packs() -> Index {
    Index::load(&fixtures().join("packs")).expect("the fixture packs load")
}

fn record(case: &str) -> Snapshot {
    let (snapshot, errors) = Snapshot::from_dir(&fixtures().join(case)).expect("readable");
    assert!(errors.is_empty(), "{case}: {errors:#?}");
    snapshot
}

fn lab() -> Name {
    Name::new("lab").unwrap()
}

/// The tree under `system/`, without the rebuild notes.
fn rendered(case: &str) -> Generated {
    let mut tree = render(&record(case), &lab(), &packs(), &ArgoCd)
        .unwrap_or_else(|e| panic!("{case}: {e:#?}"));
    tree.files
        .retain(|path, _| !matches!(path, RecordPath::Rebuild { .. }));
    tree
}

fn paths(tree: &Generated) -> Vec<String> {
    tree.files.keys().map(ToString::to_string).collect()
}

fn failures(case: &str) -> String {
    let errors: Vec<RenderError> =
        render(&record(case), &lab(), &packs(), &NoMarks).expect_err("errors");
    errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_built_platform() {
    insta::assert_snapshot!(rendered("built").to_text());
}

#[test]
fn a_built_platform_s_rebuild_notes() {
    let tree = render(&record("built"), &lab(), &packs(), &ArgoCd).unwrap();
    let notes = &tree.files[&RecordPath::Rebuild { cluster: lab() }];
    insta::assert_snapshot!(String::from_utf8_lossy(notes));
}

#[test]
fn an_upgrade_s_rebuild_notes_name_the_target() {
    let tree = render(&record("upgrading"), &lab(), &packs(), &ArgoCd).unwrap();
    let notes =
        String::from_utf8_lossy(&tree.files[&RecordPath::Rebuild { cluster: lab() }]).into_owned();
    assert!(notes.contains("### base v1.2.0 (base pack)"), "{notes}");
}

#[test]
fn rendering_twice_gives_identical_bytes() {
    for case in ["built", "installing", "removing", "upgrading"] {
        let packs = packs();
        let record = record(case);
        let first = render(&record, &lab(), &packs, &ArgoCd).unwrap();
        let again = render(&record, &lab(), &packs, &ArgoCd).unwrap();
        assert_eq!(first, again, "{case}");
        let mut files = record.files.clone();
        files.insert("README.md".into(), b"an unrelated file".to_vec());
        let (reloaded, _) = Snapshot::from_files(files);
        assert_eq!(
            render(&reloaded, &lab(), &packs, &ArgoCd).unwrap(),
            first,
            "{case}"
        );
    }
}

#[test]
fn an_install_renders_the_steps_so_far() {
    assert_eq!(
        paths(&rendered("installing")),
        ["platform/lab/system/base/access.yaml"]
    );
}

#[test]
fn a_removal_keeps_the_install_files_and_adds_its_own() {
    assert_eq!(
        paths(&rendered("removing")),
        [
            "platform/lab/system/base/access.yaml",
            "platform/lab/system/base/controller.yaml",
            "platform/lab/system/base/crds.yaml",
            "platform/lab/system/base/uninstall.yaml",
        ]
    );
    let text = rendered("removing").to_text();
    assert!(
        text.contains("argocd.argoproj.io/sync-wave: \"2\""),
        "{text}"
    );
}

#[test]
fn an_upgrade_renders_every_file_at_the_target() {
    let text = rendered("upgrading").to_text();
    assert!(text.contains("pack at v1.2.0"), "{text}");
    assert!(text.contains("app.kubernetes.io/version: v1.2.0"), "{text}");
    assert!(!text.contains("v1.1.0"), "{text}");
}

#[test]
fn a_cluster_without_a_platform_file_has_no_tree() {
    let tree = render(
        &record("built"),
        &Name::new("prod").unwrap(),
        &packs(),
        &ArgoCd,
    )
    .unwrap();
    assert!(tree.files.is_empty());
}

#[test]
fn every_error_names_its_file() {
    insta::assert_snapshot!(failures("broken"));
}

#[test]
fn a_patch_names_one_object() {
    assert_eq!(
        failures("ambiguous"),
        "platform/lab/patches/app.yaml: target app/app matches 2 objects (Deployment, Service): name the kind, as app/<kind>/app"
    );
}
