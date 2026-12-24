// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The gate's workflow as released, run with this build. Each record holds a
//! copy of its own, which no release changes, and that copy judges with the
//! newest release's image. So this build has to answer the command lines of
//! every copy there is, with statuses that the copy reads right.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The copies that `tenir init` has written so far, each under the first
/// release that wrote it. A file here never changes; one that `tenir init`
/// writes anew comes beside them when it is released.
const COPIES: [&str; 4] = ["0.4.1", "0.6.0", "0.7.0", "0.8.0"];

/// `docker run` as the workflow calls it, with this build in the image's
/// place, on the record where the workflow made it.
const DOCKER: &str = r#"#!/bin/bash
set -euo pipefail
[ "$1" = run ] || exit 0
shift
while [ $# -gt 0 ]; do
  case "$1" in
    --rm) shift ;;
    -e) export "$2"; shift 2 ;;
    -v) shift 2 ;;
    *) break ;;
  esac
done
shift
echo "$*" >> "${STAND_IN}/called"
[ "$1" != "${LOSES}" ] || "${GIT}" -C record update-ref -d refs/tenir/head
exec "${TENIR}" "${@/#\/record/${PWD}/record}"
"#;

/// The record is there already, as GitHub would give it.
const GIT: &str = r#"#!/bin/bash
case "$*" in
  "init -q record") cp -R "${STAND_IN}/record" record ;;
  *" fetch "*) ;;
  *) exec "${GIT}" "$@" ;;
esac
"#;

const GH: &str = r#"#!/bin/bash
case "$*" in
  *check-runs*) cp check.json "${STAND_IN}/check.json" ;;
  *activity*) printf 'push\talice\nbranch_creation\talice\n' ;;
  *reviews*) printf 'bob\tAPPROVED\n' ;;
  *pulls/1) echo '{"state":"open","user":{"login":"alice"},
    "base":{"sha":"1111","ref":"main","repo":{"id":1,"default_branch":"main"}},
    "head":{"sha":"'"${HEAD_SHA}"'","ref":"change","repo":{"id":1}}}' ;;
  *) echo "unknown: gh $*" >&2; exit 1 ;;
esac
"#;

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=alice",
            "-c",
            "user.email=alice@example.test",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A record with a change of `path` under `refs/tenir/head`, and that
/// commit.
fn record(at: &Path, path: &str, change: impl Fn(String) -> String) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_tenir"))
        .args(["init", "--cluster", "lab", "--ops", "avery", "--dir"])
        .arg(at)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    git(at, &["init", "-q", "--initial-branch", "main"]);
    git(at, &["add", "."]);
    git(at, &["commit", "-q", "-m", "The record"]);
    git(at, &["update-ref", "refs/tenir/base", "HEAD"]);
    let file = at.join(path);
    let text = std::fs::read_to_string(&file).unwrap();
    let changed = change(text.clone());
    assert_ne!(changed, text, "the change changes {path}");
    std::fs::write(&file, changed).unwrap();
    git(at, &["commit", "-q", "-a", "-m", "A change"]);
    git(at, &["update-ref", "refs/tenir/head", "HEAD"]);
    git(at, &["rev-parse", "HEAD"])
}

/// The script of the workflow's step that judges.
fn script(workflow: &str) -> String {
    let mut lines = workflow
        .lines()
        .skip_while(|l| !l.ends_with("- name: Check each pull request and post tenir/verify"))
        .skip_while(|l| *l != "        run: |");
    assert!(lines.next().is_some(), "the step has a script");
    lines
        .take_while(|l| l.is_empty() || l.starts_with("          "))
        .map(|l| format!("{}\n", l.trim_start_matches("          ")))
        .collect()
}

/// The check that the copy posts for a change of `path`, and the command
/// lines it ran. `loses` is the command before which the head goes away.
fn posted(
    workflow: &Path,
    path: &str,
    change: impl Fn(String) -> String,
    loses: &str,
) -> (serde_json::Value, String) {
    let runner = tempfile::tempdir().unwrap();
    let at = |name: &str| runner.path().join(name);
    for dir in ["bin", "work", "stand-in", "stand-in/record"] {
        std::fs::create_dir(at(dir)).unwrap();
    }
    for (name, script) in [("docker", DOCKER), ("git", GIT), ("gh", GH)] {
        std::fs::write(at("bin").join(name), script).unwrap();
        std::fs::set_permissions(at("bin").join(name), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }
    let head = record(&at("stand-in/record"), path, change);
    let real_git = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .unwrap();
    let shell_path = std::env::var("PATH").unwrap_or_default();
    let out = Command::new("bash")
        .args(["-c", &script(&std::fs::read_to_string(workflow).unwrap())])
        .current_dir(at("work"))
        .env("PATH", format!("{}:{shell_path}", at("bin").display()))
        .env("HOME", runner.path())
        .env("STAND_IN", at("stand-in"))
        .env("GIT", String::from_utf8(real_git.stdout).unwrap().trim())
        .env("TENIR", env!("CARGO_BIN_EXE_tenir"))
        .env("HEAD_SHA", head)
        .env("LOSES", loses)
        .env("GH_TOKEN", "stand-in")
        .env("CHECKS_TOKEN", "stand-in")
        .env("GITHUB_REPOSITORY", "acme/record")
        .env("TENIR_IMAGE", "ghcr.io/tenir-dev/tenir:0.4.1")
        .env("TENIR_IMAGE_REPOSITORY", "ghcr.io/tenir-dev/tenir")
        .env("TENIR_RELEASE", "0.4.1")
        .env("ONLY", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}: {}{}",
        workflow.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let check = std::fs::read_to_string(at("stand-in/check.json")).unwrap();
    (
        serde_json::from_str(&check).unwrap(),
        std::fs::read_to_string(at("stand-in/called")).unwrap(),
    )
}

fn copies() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gate-workflows")
}

#[test]
fn every_copy_of_the_gate_s_workflow_reads_this_build_right() {
    let readme = |text: String| text + "\nOur own words.\n";
    let held = |text: String| text.replace("state: active", "state: held");
    for release in COPIES {
        let workflow = copies().join(format!("{release}.yml"));
        for (path, change, loses, conclusion, title) in [
            (
                "README.md",
                &readme as &dyn Fn(String) -> String,
                "",
                "success",
                "Every change is allowed",
            ),
            (
                "charter/lab.yaml",
                &held,
                "",
                "failure",
                "Not every change is allowed yet",
            ),
            (
                "README.md",
                &readme,
                "verify",
                "failure",
                "tenir verify could not read the pull request",
            ),
        ] {
            let (check, called) = posted(&workflow, path, change, loses);
            assert_eq!(check["conclusion"], conclusion, "{release}: {check:#}");
            assert_eq!(check["output"]["title"], title, "{release}: {check:#}");
            // The copy posts what the command says, on both outputs: an old
            // name of a flag is no news to who reads a check.
            let report = check["output"]["summary"].as_str().unwrap();
            assert!(!report.contains("--dir"), "{release}: {report}");
            for command in ["starts", "follows", "verify"] {
                assert!(
                    called
                        .lines()
                        .any(|line| line.starts_with(&format!("{command} --repo /record "))),
                    "{release}: {called}"
                );
            }
        }
    }
}

/// The other way round: a copy that this release writes can start with an
/// image of an earlier one, so it uses the names that one knows.
#[test]
fn the_copy_that_init_writes_uses_the_names_every_release_knows() {
    let written = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/init/tenir-verify.yml");
    let written = std::fs::read_to_string(written).unwrap();
    for command in ["starts", "follows", "verify"] {
        assert!(
            written.contains(&format!(" {command} --repo /record ")),
            "{command}"
        );
    }
    assert!(!written.contains("--dir"), "{written}");
}
