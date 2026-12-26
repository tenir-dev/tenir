// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The gate's fixture matrix, run through the `tenir verify` command on real
//! Git repositories: the base tree on `main`, the change on a branch.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    base: String,
    #[serde(default)]
    head: Option<String>,
    #[serde(default)]
    remove: Vec<String>,
    author: String,
    #[serde(default)]
    pushed: Option<Vec<String>>,
    #[serde(default, rename = "pushersUnknown")]
    pushers_unknown: bool,
    #[serde(default)]
    approvals: Vec<String>,
    passes: bool,
    expect: Vec<Expect>,
    /// Errors the head must have, each found in part in one error's message.
    #[serde(default)]
    errors: Vec<String>,
    /// The case is about the rules of a model, which `tenir-charter`'s own
    /// matrix judges as if this build served one. The command has no way to:
    /// it judges each change the same, and refuses the head all the same.
    #[serde(default, rename = "modelsServed")]
    models_served: bool,
    /// The same of a service.
    #[serde(default, rename = "servicesServed")]
    services_served: bool,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct Expect {
    change: String,
    outcome: String,
    #[serde(default)]
    from: Option<Vec<String>>,
    #[serde(default)]
    class: Option<String>,
    #[serde(default)]
    why: Option<String>,
}

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn copy_tree(from: &Path, to: &Path) {
    if !from.exists() {
        return;
    }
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

/// In a case's head, this commit id stands for the base's commit, which no
/// fixture can know, as where a first build begins: the matrix writes the
/// base's commit in its place.
const BASE_COMMIT: &str = "0000000000000000000000000000000000000000";

/// Writes `commit` for `BASE_COMMIT` in the files of `overlay` as `to` holds them.
fn with_base_commit(overlay: &Path, to: &Path, commit: &str) {
    if !overlay.exists() {
        return;
    }
    for entry in std::fs::read_dir(overlay).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            with_base_commit(&entry.path(), &target, commit);
        } else if let Ok(text) = std::fs::read_to_string(&target)
            && text.contains(BASE_COMMIT)
        {
            std::fs::write(&target, text.replace(BASE_COMMIT, commit)).unwrap();
        }
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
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
}

/// `tenir verify`, with an empty Docker configuration of the test's own:
/// the developer's sign-in is not read, and no credential helper is asked.
fn verify(repo: &Path, args: &[&str]) -> Output {
    let docker = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_tenir"))
        .arg("verify")
        .arg("--repo")
        .arg(repo)
        .args(args)
        .env("DOCKER_CONFIG", docker.path())
        .output()
        .unwrap()
}

/// A repository with the case's base on `main` and its change on `change`.
/// The branch is not called `head`, which is ambiguous with `HEAD` on a
/// filesystem that ignores case.
fn repository(name: &str, case: &Case) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    copy_tree(&fixtures().join("records/trees").join(&case.base), root);
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "base"]);
    git(root, &["checkout", "-q", "-b", "change"]);
    for path in &case.remove {
        std::fs::remove_file(root.join(path)).unwrap();
    }
    let overlay = fixtures()
        .join("gate")
        .join(case.head.as_deref().unwrap_or(name))
        .join("head");
    copy_tree(&overlay, root);
    let base = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "main"])
        .output()
        .unwrap();
    with_base_commit(
        &overlay,
        root,
        String::from_utf8(base.stdout).unwrap().trim(),
    );
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "--allow-empty", "-m", "head"]);
    dir
}

#[test]
fn the_gate_matrix_holds_through_the_command() {
    let mut names: Vec<String> = std::fs::read_dir(fixtures().join("gate"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.join("case.yaml").exists())
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert!(names.len() >= 20);
    for name in names {
        let text =
            std::fs::read_to_string(fixtures().join("gate").join(&name).join("case.yaml")).unwrap();
        let mut case: Case = serde_saphyr::from_str(&text).unwrap();
        for (served, not_ready) in [
            (case.models_served, tenir_charter::models::NOT_READY),
            (case.services_served, tenir_charter::services::NOT_READY),
        ] {
            if served {
                case.passes = false;
                case.errors.push(not_ready.to_owned());
            }
        }
        let repo = repository(&name, &case);
        // The matrix judges verdicts; the wraps' registry check has tests of
        // its own, and the fixtures' images are in no registry.
        let mut args = vec![
            "--base",
            "main",
            "--head",
            "change",
            "--actor",
            case.author.as_str(),
            "--json",
            "--offline",
        ];
        for login in case.pushed.iter().flatten() {
            args.extend(["--pushed-by", login.as_str()]);
        }
        if case.pushers_unknown {
            args.push("--pushers-unknown");
        }
        for login in &case.approvals {
            args.extend(["--approved-by", login.as_str()]);
        }
        let out = verify(repo.path(), &args);
        let stdout = String::from_utf8(out.stdout).unwrap();
        let expected_code = if case.passes { 0 } else { 1 };
        assert_eq!(
            out.status.code(),
            Some(expected_code),
            "{name}: exit code\n{stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(report["passed"], case.passes, "{name}");
        for error in &case.errors {
            assert!(
                report["errors"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["revision"] == "head"
                        && e["message"].as_str().unwrap().contains(error.as_str())),
                "{name}: no head error says …{error}…\n{stdout}"
            );
        }
        let outcomes: BTreeMap<String, String> = report["verdicts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| {
                (
                    v["change"].as_str().unwrap().to_owned(),
                    v["outcome"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        let expected: BTreeMap<String, String> = case
            .expect
            .iter()
            .map(|e| (e.change.clone(), e.outcome.clone()))
            .collect();
        assert_eq!(outcomes, expected, "{name}");
    }
}

#[test]
fn a_generated_file_that_is_not_the_render_fails_and_is_named() {
    for (name, path, message) in [
        (
            "hand-edited-generated",
            "platform/lab/system/agent-substrate/installer-access.yaml",
            "differs from what its sources render to",
        ),
        (
            "added-manifest",
            "platform/lab/system/extra/debug.yaml",
            "no source renders it",
        ),
    ] {
        let text =
            std::fs::read_to_string(fixtures().join("gate").join(name).join("case.yaml")).unwrap();
        let case: Case = serde_saphyr::from_str(&text).unwrap();
        let repo = repository(name, &case);
        let mut args = vec![
            "--base",
            "main",
            "--head",
            "change",
            "--actor",
            case.author.as_str(),
            "--json",
        ];
        for approval in &case.approvals {
            args.extend(["--approved-by", approval.as_str()]);
        }
        let out = verify(repo.path(), &args);
        assert_eq!(out.status.code(), Some(1), "{name}");
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let errors = report["errors"].as_array().unwrap();
        assert!(
            errors.iter().any(|e| e["revision"] == "head"
                && e["path"] == path
                && e["message"].as_str().unwrap().contains(message)),
            "{name}: {errors:#?}"
        );
    }
}

#[test]
fn text_is_the_default_and_unknown_revisions_exit_with_two() {
    let case: Case = serde_saphyr::from_str(
        &std::fs::read_to_string(fixtures().join("gate/needs-ops/case.yaml")).unwrap(),
    )
    .unwrap();
    let repo = repository("needs-ops", &case);
    let out = verify(
        repo.path(),
        &[
            "--base",
            "main",
            "--head",
            "change",
            "--actor",
            "tenir[bot]",
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.starts_with("tenir verify: failed: 3 of 10 changes are not allowed yet\n"),
        "{text}"
    );
    assert!(text.contains("approval from ops (avery)"), "{text}");

    let out = verify(
        repo.path(),
        &[
            "--base",
            "main",
            "--head",
            "no-such-branch",
            "--actor",
            "alice",
        ],
    );
    assert_eq!(out.status.code(), Some(66));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("reading the head revision no-such-branch"),
        "{stderr}"
    );
}

/// A verdict belongs to the default branch: a change that passes against
/// main fails when its pull request merges into another branch, so a pass
/// against a side branch never counts once the pull request points at main.
#[test]
fn a_pull_request_into_a_side_branch_fails() {
    let name = "allowed-alone";
    let text =
        std::fs::read_to_string(fixtures().join("gate").join(name).join("case.yaml")).unwrap();
    let case: Case = serde_saphyr::from_str(&text).unwrap();
    assert!(case.passes, "{name} passes against main");
    let repo = repository(name, &case);
    let args = |base_branch: &'static str| {
        vec![
            "--base",
            "main",
            "--head",
            "change",
            "--actor",
            case.author.as_str(),
            "--base-branch",
            base_branch,
            "--default-branch",
            "main",
        ]
    };
    let into_main = verify(repo.path(), &args("main"));
    assert_eq!(
        into_main.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&into_main.stdout)
    );
    let aside = verify(repo.path(), &args("release-notes-draft"));
    let stdout = String::from_utf8_lossy(&aside.stdout);
    assert_eq!(aside.status.code(), Some(1), "{stdout}");
    assert!(
        stdout.contains("merges into release-notes-draft, not into the default branch main"),
        "{stdout}"
    );
}

/// Who pushed is said with --pushed-by, or not known with
/// --pushers-unknown, never both.
#[test]
fn pushers_are_named_or_unknown_not_both() {
    let name = "outsider-pushes-onto-a-declaration";
    let text =
        std::fs::read_to_string(fixtures().join("gate").join(name).join("case.yaml")).unwrap();
    let case: Case = serde_saphyr::from_str(&text).unwrap();
    let repo = repository(name, &case);
    let out = verify(
        repo.path(),
        &[
            "--base",
            "main",
            "--head",
            "change",
            "--actor",
            "alice",
            "--pushed-by",
            "alice",
            "--pushers-unknown",
            "--offline",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(64),
        "a command line that does not parse"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("cannot be used with"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Without either, the actor alone pushed, as before.
    let out = verify(
        repo.path(),
        &[
            "--base",
            "main",
            "--head",
            "change",
            "--actor",
            "alice",
            "--offline",
        ],
    );
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("\nauthor: alice; approvals: none\n"),
        "{text}"
    );
}
