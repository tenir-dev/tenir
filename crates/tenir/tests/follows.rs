// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir follows`: the release the gate judges with, from the record's
//! platform files alone, never older than the base's.

use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn platform(dir: &Path, release: &str) {
    std::fs::create_dir_all(dir.join("platform/lab")).unwrap();
    std::fs::write(
        dir.join("platform/lab/platform.yaml"),
        format!("kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: {release}\ncomponents: []\nworkloads: []\n"),
    )
    .unwrap();
}

fn follows(dir: &Path, at_least: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_tenir"))
        .args(["follows", "--repo"])
        .arg(dir)
        .args(["--at-least", at_least, "base", "head"])
        .output()
        .unwrap()
}

#[test]
fn the_judge_comes_from_platform_files_alone_and_never_moves_back() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "-b", "base"]);
    // The base's release is quoted, as YAML allows.
    platform(root, "\"0.5.0\"");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "base"]);
    git(root, &["checkout", "-q", "-b", "head"]);
    // The head moves back, and a file that is not a platform file names a
    // release of its own.
    platform(root, "0.4.1");
    std::fs::create_dir_all(root.join("platform/lab/notes")).unwrap();
    std::fs::write(
        root.join("platform/lab/notes/platform.yaml"),
        "release: 9.9.9\n",
    )
    .unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "head"]);

    let out = follows(root, "0.4.0");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "0.5.0\n");
    // The workflow's own release is a floor too.
    let out = follows(root, "0.6.0");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "0.6.0\n");
}

/// A release before this one cannot read a platform file with a first build
/// under way, and so cannot name its release; this one can.
#[test]
fn a_platform_with_a_first_build_names_its_release() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "-b", "base"]);
    git(root, &["commit", "-q", "--allow-empty", "-m", "base"]);
    git(root, &["checkout", "-q", "-b", "head"]);
    std::fs::create_dir_all(root.join("platform/lab")).unwrap();
    std::fs::write(
        root.join("platform/lab/platform.yaml"),
        "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.9.0\n\
         build: { entry: build-lab-0-9-0, from: 06da3b73fc9aacf144a061f1c9beb110949f1814 }\n\
         components:\n  - { name: argo-cd, pack: argo-cd, version: v3.6.1, reason: The cluster has no GitOps engine. }\n",
    )
    .unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "head"]);
    let out = follows(root, "0.4.0");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "0.9.0\n");
}

#[test]
fn a_release_that_is_not_a_version_fails() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "-b", "base"]);
    platform(root, "latest");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "base"]);
    git(root, &["branch", "head"]);
    let out = follows(root, "0.4.0");
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("platform/lab/platform.yaml at base"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
