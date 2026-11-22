// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The working copy keeps its remote's credential out of every error.

use tempfile::TempDir;
use tenir_githost::repo::{Identity, Workdir, run};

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
