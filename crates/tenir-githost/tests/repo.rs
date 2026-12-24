// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The working copy keeps its remote's credential out of every error.

use tempfile::TempDir;
use tenir_githost::repo::{Identity, Workdir, merged, run};

/// A token as GitHub gives an app's installation, and the header git sends
/// it in, as the GitHub host builds it.
// A fake token in GitHub's format, split so that secret scanners skip it.
const TOKEN: &str = concat!("ghs_", "16C7e42F292c6912E7710c838347Ae178B4a");
const HEADER: &str = "Authorization: Basic eC1hY2Nlc3MtdG9rZW46Z2hzXzE2QzdlNDJGMjkyYzY5MTJFNzcxMGM4MzgzNDdBZTE3OEI0YQ==";

#[test]
fn a_failed_git_command_names_neither_the_header_nor_the_token() {
    let dir = TempDir::new().unwrap();
    run(dir.path(), &["init", "-q", "--initial-branch", "main"]).unwrap();
    // Nothing listens there, so the fetch fails at once.
    run(
        dir.path(),
        &["remote", "add", "origin", "http://127.0.0.1:9/record.git"],
    )
    .unwrap();
    let work = Workdir::open(
        dir.path(),
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
    )
    .with_header(Some(HEADER.into()));
    let error = work.fetch().unwrap_err().to_string();
    assert!(
        error.contains("fetch"),
        "the error names the command: {error}"
    );
    for secret in [HEADER, &HEADER[22..], TOKEN, "Authorization"] {
        assert!(!error.contains(secret), "{secret:?} is in {error:?}");
    }
}

/// Two commits that change other lines give one tree. Two that change the same
/// one give none, and a commit that is not there is an error.
#[test]
fn two_commits_merge_into_a_tree_or_conflict() {
    let dir = TempDir::new().unwrap();
    let git = |args: &[&str]| run(dir.path(), args).unwrap().trim().to_owned();
    git(&["init", "-q", "--initial-branch", "main"]);
    let commit = |branch: &str, text: &str| {
        git(&["checkout", "-q", "-B", branch]);
        std::fs::write(dir.path().join("list"), text).unwrap();
        git(&["add", "list"]);
        let by = ["-c", "user.name=a", "-c", "user.email=a@example.test"];
        git(&[&by[..], &["commit", "-q", "-m", branch]].concat());
        git(&["rev-parse", "HEAD"])
    };
    let lines = "a\nb\nc\nd\ne\n";
    let base = commit("main", lines);
    let first = commit("first", &lines.replace('a', "A"));
    git(&["checkout", "-q", &base]);
    let last = commit("last", &lines.replace('e', "E"));
    git(&["checkout", "-q", &base]);
    let same = commit("same", &lines.replace('a', "Z"));
    let tree = merged(dir.path(), &first, &last).unwrap().unwrap();
    assert_eq!(git(&["show", &format!("{}:list", tree.0)]), "A\nb\nc\nd\nE");
    assert_eq!(merged(dir.path(), &first, &same).unwrap(), None);
    assert!(merged(dir.path(), &first, &"0".repeat(40)).is_err());
}
