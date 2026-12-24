// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The gate's render check and a revert: a change that brings the cluster's
//! tree back to the revision where the change under way began is judged by
//! being that revision's, byte for byte, since this release cannot render
//! the older version.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, check_change, check_change_reverting};
use tenir_record::Snapshot;

const OLD_AX: &str = "0123456789ab";
const NEW_AX: &str = "28c414720e32";

/// The commit the change began from, as the keeper writes it.
const START: &str = "0123456789abcdef0123456789abcdef01234567";

fn built() -> BTreeMap<String, Vec<u8>> {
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
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/built");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files
}

fn with_platform(mut files: BTreeMap<String, Vec<u8>>, edit: &dyn Fn(&str) -> String) -> Snapshot {
    let path = "platform/lab/platform.yaml";
    let text = edit(&String::from_utf8(files[path].clone()).unwrap());
    files.insert(path.into(), text.into_bytes());
    Snapshot::from_files(files).0
}

/// The record before the upgrade, with AX at its old commit, and the
/// record while the upgrade is under way, which names that revision.
fn records() -> (Snapshot, Snapshot) {
    let before = with_platform(built(), &|text| {
        text.replace(&format!("version: {NEW_AX}"), &format!("version: {OLD_AX}"))
    });
    let under_way = with_platform(built(), &|text| {
        text.replace(
            &format!("    version: {NEW_AX}\n"),
            &format!(
                "    version: {OLD_AX}\n    change: {{ phase: upgrade, target: {NEW_AX}, step: prove, entry: 20261201t090000-upgrade-ax, from: {START} }}\n"
            ),
        )
    });
    (before, under_way)
}

#[test]
fn a_revert_to_where_the_change_began_is_judged_by_being_that_revision() {
    let (before, base) = records();
    let packs = Index::builtin().unwrap();
    let earlier = |revision: &str| (revision == START).then(|| before.clone());

    let plain = check_change(&base, &before, &packs, &ArgoCd);
    assert!(
        plain
            .iter()
            .any(|m| m.message.contains("cannot be rendered")),
        "this release cannot render the old commit: {plain:#?}"
    );
    let reverting = check_change_reverting(&base, &before, &packs, &ArgoCd, &earlier);
    assert!(reverting.is_empty(), "{reverting:#?}");
}

/// A change of what only models need goes on beside AX's, and began earlier.
#[test]
fn a_revert_is_judged_so_beside_a_change_of_what_only_models_need() {
    const EARLIER: &str = "89abcdef0123456789abcdef0123456789abcdef";
    let beside = |record: &Snapshot| {
        with_platform(record.files.clone(), &|text| {
            text.replacen(
                "components:\n",
                &format!(
                    "components:\n  - name: prometheus\n    pack: prometheus\n    version: v98.0.0\n    reason: Models need it.\n    change: {{ phase: remove, step: remove, entry: 20261201t080000-remove-prometheus, from: {EARLIER} }}\n"
                ),
                1,
            )
        })
    };
    let (alone, under_way) = records();
    let (before, base) = (beside(&alone), beside(&under_way));
    assert_eq!(
        base.platforms.values().next().unwrap().components[0]
            .name
            .as_str(),
        "prometheus"
    );
    let packs = Index::builtin().unwrap();
    let earlier = |revision: &str| match revision {
        START => Some(before.clone()),
        EARLIER => Some(alone.clone()),
        _ => None,
    };
    let plain = check_change(&base, &before, &packs, &ArgoCd);
    assert!(
        !plain.is_empty(),
        "this release cannot render the old commit"
    );
    let reverting = check_change_reverting(&base, &before, &packs, &ArgoCd, &earlier);
    assert!(reverting.is_empty(), "{reverting:#?}");
}

#[test]
fn a_revert_that_differs_by_one_file_or_names_no_revision_is_not_one() {
    let (before, base) = records();
    let packs = Index::builtin().unwrap();
    let earlier = |revision: &str| (revision == START).then(|| before.clone());

    let mut files = before.files.clone();
    let server = files
        .keys()
        .find(|p| p.starts_with("platform/lab/system/ax/"))
        .cloned()
        .unwrap();
    files
        .get_mut(&server)
        .unwrap()
        .extend_from_slice(b"# changed\n");
    let (tampered, _) = Snapshot::from_files(files);
    let mismatches = check_change_reverting(&base, &tampered, &packs, &ArgoCd, &earlier);
    assert!(!mismatches.is_empty(), "a tampered revert is no revert");

    let nothing = |_: &str| None;
    let mismatches = check_change_reverting(&base, &before, &packs, &ArgoCd, &nothing);
    assert!(
        !mismatches.is_empty(),
        "without the revision there is nothing to compare"
    );
}
