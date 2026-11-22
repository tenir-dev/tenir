// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A revert is judged by being the tree of the commit its change began
//! from. The gate's workflow fetches one commit deep, so it reads that
//! commit from `tenir starts` and fetches it as well.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn git(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = git(dir, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn copy_tree(from: &Path, to: &Path) {
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::write(target, std::fs::read(entry.path()).unwrap()).unwrap();
        }
    }
}

#[test]
fn a_shallow_clone_reads_the_commit_a_change_began_from_once_it_fetches_it() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin");
    std::fs::create_dir_all(&origin).unwrap();
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/built"),
        &origin,
    );
    ok(&origin, &["init", "-q", "-b", "main"]);
    ok(&origin, &["add", "-A"]);
    ok(&origin, &["commit", "-q", "-m", "built"]);
    let start = ok(&origin, &["rev-parse", "HEAD"]);
    // The change opens: Agent Substrate's removal, from the commit before.
    let path = origin.join("platform/lab/platform.yaml");
    let platform = std::fs::read_to_string(&path).unwrap().replace(
        "    reason: Tasks run in gVisor sandboxes on Agent Substrate.\n",
        &format!(
            "    reason: Tasks run in gVisor sandboxes on Agent Substrate.\n    change: {{ phase: remove, step: uninstall, entry: 20261121t050000-remove, from: {start} }}\n"
        ),
    );
    std::fs::write(&path, platform).unwrap();
    ok(&origin, &["commit", "-q", "-am", "opened"]);

    // The workflow's clone: the base alone, one commit deep.
    let clone = dir.path().join("record");
    std::fs::create_dir_all(&clone).unwrap();
    ok(&clone, &["init", "-q"]);
    let url = format!("file://{}", origin.display());
    ok(
        &clone,
        &[
            "fetch",
            "-q",
            "--no-tags",
            "--depth=1",
            &url,
            "main:refs/tenir/base",
        ],
    );
    let commit = format!("{start}^{{commit}}");
    assert!(
        !git(&clone, &["cat-file", "-e", &commit]).status.success(),
        "one commit deep, the start is not there"
    );

    let out = Command::new(env!("CARGO_BIN_EXE_tenir"))
        .args(["starts", "--repo"])
        .arg(&clone)
        .arg("refs/tenir/base")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), start);

    ok(
        &clone,
        &["fetch", "-q", "--no-tags", "--depth=1", &url, &start],
    );
    assert!(git(&clone, &["cat-file", "-e", &commit]).status.success());
}
