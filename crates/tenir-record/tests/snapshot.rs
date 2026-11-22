// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use tenir_record::Snapshot;

fn tree(name: &str) -> PathBuf {
    common::fixtures_dir().join("trees").join(name)
}

fn copy_tree(from: &Path, to: &Path) {
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
            copy_tree(&entry.path(), &target);
        } else {
            // The bytes, not a copy: on macOS a copy keeps the source's
            // modification time, and git takes a file of the same size and
            // time for unchanged, so a change between two fixtures checked
            // out in the same second would be lost.
            std::fs::write(target, std::fs::read(entry.path()).unwrap()).unwrap();
        }
    }
}

/// Runs git in `dir` with no user or system configuration.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn repo_with(name: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    copy_tree(&tree(name), dir.path());
    git(dir.path(), &["init", "-q", "-b", "main"]);
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "record"]);
    dir
}

#[test]
fn the_lab_tree_loads_without_errors() {
    let (snapshot, errors) = Snapshot::from_dir(&tree("lab")).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    assert_eq!(snapshot.charters.len(), 1);
    assert_eq!(snapshot.workloads.len(), 2);
    assert_eq!(
        snapshot
            .workload("growth", "release-notes")
            .unwrap()
            .scenarios
            .len(),
        1
    );
    assert!(
        snapshot
            .workload("claims", "triage")
            .unwrap()
            .scenarios
            .is_empty()
    );
    assert_eq!(snapshot.decisions.len(), 1);
    assert_eq!(snapshot.changelog.len(), 1);
    assert_eq!(snapshot.platforms.len(), 1);
    assert_eq!(
        snapshot.files.len(),
        18,
        "every file is kept, record or not"
    );
    assert_eq!(snapshot.patches.len(), 1, "the local patch is read");
    assert!(snapshot.files.contains_key("docs/notes.md"));
    assert!(
        snapshot
            .files
            .contains_key("platform/lab/patches/installer-retries.yaml")
    );
}

#[test]
fn a_broken_tree_lists_every_error_with_its_path() {
    let (snapshot, errors) = Snapshot::from_dir(&tree("broken")).unwrap();
    let got: Vec<(&str, &str)> = errors
        .iter()
        .map(|e| (e.path.as_str(), e.field.as_str()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("charter/Lab2.yaml", ""),
            ("charter/lab.yaml", "cluster"),
            ("decisions/one-option.yaml", "options"),
            ("platform/lab/other/x.yaml", ""),
            ("platform/lab/platform.yaml", "cluster"),
            ("workloads/growth/agent/notes.txt", ""),
            ("workloads/growth/agent/scenarios/s2/files/input.txt", ""),
            ("workloads/growth/agent/workload.yaml", "team"),
            ("workloads/growth/bad/workload.yaml", "gpu"),
            ("workloads/growth/ghost/scenarios/s1/scenario.yaml", ""),
        ],
        "{}",
        errors
            .iter()
            .map(|e| format!("\n  {e}"))
            .collect::<String>()
    );
    let message = |path: &str| &errors.iter().find(|e| e.path == path).unwrap().message;
    assert!(message("charter/lab.yaml").contains("names cluster prod"));
    assert!(
        message("workloads/growth/ghost/scenarios/s1/scenario.yaml").contains("no workload.yaml")
    );
    assert!(
        message("workloads/growth/agent/scenarios/s2/files/input.txt").contains("no scenario.yaml")
    );
    assert!(
        snapshot.workload("growth", "agent").is_some(),
        "what could be read is kept"
    );
    assert!(snapshot.workload("growth", "bad").is_none());
}

#[test]
fn a_git_revision_reads_like_the_directory() {
    let repo = repo_with("lab");
    let (from_git, errors) = Snapshot::from_git(repo.path(), "HEAD").unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let (from_dir, _) = Snapshot::from_dir(&tree("lab")).unwrap();
    assert_eq!(from_git, from_dir);

    let (broken_git, broken_errors) =
        Snapshot::from_git(repo_with("broken").path(), "main").unwrap();
    let (broken_dir, dir_errors) = Snapshot::from_dir(&tree("broken")).unwrap();
    assert_eq!((broken_git, broken_errors), (broken_dir, dir_errors));
}

#[test]
fn an_unknown_revision_is_a_load_error() {
    let repo = repo_with("lab");
    let err = Snapshot::from_git(repo.path(), "no-such-branch").unwrap_err();
    assert!(err.to_string().contains("ls-tree"), "{err}");
}

#[cfg(unix)]
#[test]
fn links_and_submodules_inside_the_record_are_errors() {
    let repo = repo_with("lab");
    let root = repo.path();
    std::os::unix::fs::symlink(
        "../../../charter/lab.yaml",
        root.join("platform/lab/system/link.yaml"),
    )
    .unwrap();
    std::os::unix::fs::symlink("notes.md", root.join("docs/link.md")).unwrap();
    let head = git(root, &["rev-parse", "HEAD"]);
    git(
        root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{head},platform/lab/apps/vendored"),
        ],
    );
    git(
        root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{head},third_party/lib"),
        ],
    );
    git(
        root,
        &["add", "platform/lab/system/link.yaml", "docs/link.md"],
    );
    git(root, &["commit", "-q", "-m", "links"]);

    let (snapshot, errors) = Snapshot::from_git(root, "HEAD").unwrap();
    let paths: Vec<&str> = errors.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        paths,
        vec![
            "platform/lab/apps/vendored",
            "platform/lab/system/link.yaml"
        ],
        "{errors:#?}"
    );
    assert!(
        snapshot.files.contains_key("docs/link.md"),
        "a link outside the record is kept"
    );
    assert!(
        snapshot.files.contains_key("third_party/lib"),
        "a submodule outside the record is kept"
    );

    let (_, dir_errors) = Snapshot::from_dir(root).unwrap();
    let dir_paths: Vec<&str> = dir_errors.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(dir_paths, vec!["platform/lab/system/link.yaml"]);
}

/// A file larger than the limit is refused without being read: a pull
/// request cannot make the gate load a blob of any size.
#[test]
fn a_blob_over_the_limit_is_refused_unread() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "--initial-branch", "main"]);
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(
        root.join("docs/big.bin"),
        vec![b'x'; tenir_record::snapshot::MAX_FILE_BYTES + 1],
    )
    .unwrap();
    std::fs::write(root.join("README.md"), "the record\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "big"]);
    let (snapshot, errors) = Snapshot::from_git(root, "main").unwrap();
    assert!(
        errors
            .iter()
            .any(|e| e.path == "docs/big.bin" && e.message.contains("larger than")),
        "{errors:#?}"
    );
    assert!(
        snapshot
            .files
            .get("docs/big.bin")
            .is_none_or(|bytes| bytes.len() <= tenir_record::snapshot::MAX_FILE_BYTES),
        "the blob was read whole"
    );
    assert!(snapshot.files.contains_key("README.md"));
}
