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

/// alice made the branch and pushed to it.
const BY_ALICE: [Move<'_>; 2] = [
    ("push", 6, "alice", "1", "HEAD"),
    ("branch_creation", 5, "alice", "0", "1"),
];

/// The workflow waits between two reads of an activity that is not whole.
const SLEEP: &str = "#!/bin/bash\necho \"$1\" >> \"${STAND_IN}/slept\"\n";

const GH: &str = r#"#!/bin/bash
case "$*" in
  *check-runs*) cp check.json "${STAND_IN}/check.json" ;;
  *activity*) while [ "$1" != --jq ]; do shift; done; jq -r "$2" "${STAND_IN}/activity.json" ;;
  *reviews*) printf 'bob\tAPPROVED\n' ;;
  *pulls/1) echo '{"state":"open","created_at":"2026-12-01T05:30:00Z","user":{"login":"alice"},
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

/// What moved a branch: how, at which hour, by whom, and where the branch was
/// before and after, `HEAD` for the head that is judged. The pull request was
/// opened at half past five.
type Move<'a> = (&'a str, u8, &'a str, &'a str, &'a str);

/// The activity of a branch, newest first.
fn activity(moves: &[Move<'_>], head: &str) -> String {
    let at = |commit: &str| commit.replace("HEAD", head);
    let of = |(kind, hour, by, before, after): &Move<'_>| {
        serde_json::json!({
            "activity_type": kind, "actor": { "login": by },
            "before": at(before), "after": at(after),
            "timestamp": format!("2026-12-01T{hour:02}:00:00Z"),
        })
    };
    serde_json::Value::from(moves.iter().map(of).collect::<Vec<_>>()).to_string()
}

/// The check that the copy posts for a change of `path`, and the command
/// lines it ran. `loses` is the command before which the head goes away, and
/// `moves` what moved the head's branch.
fn posted(
    workflow: &Path,
    path: &str,
    change: impl Fn(String) -> String,
    loses: &str,
    moves: &[Move<'_>],
) -> (serde_json::Value, String) {
    let runner = tempfile::tempdir().unwrap();
    let at = |name: &str| runner.path().join(name);
    for dir in ["bin", "work", "stand-in", "stand-in/record"] {
        std::fs::create_dir(at(dir)).unwrap();
    }
    for (name, script) in [
        ("docker", DOCKER),
        ("git", GIT),
        ("gh", GH),
        ("sleep", SLEEP),
    ] {
        std::fs::write(at("bin").join(name), script).unwrap();
        std::fs::set_permissions(at("bin").join(name), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }
    let head = record(&at("stand-in/record"), path, change);
    std::fs::write(at("stand-in/activity.json"), activity(moves, &head)).unwrap();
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

/// Who pushed, as the copy that `init` writes tells the gate, of a branch
/// that `moves` moved: nothing when it says that it is not known.
fn told(moves: &[Move<'_>]) -> Option<Vec<String>> {
    let written = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/init/tenir-verify.yml");
    let readme = |text: String| text + "\nOur own words.\n";
    let (_, called) = posted(&written, "README.md", readme, "", moves);
    let verify = called.lines().find(|line| line.starts_with("verify "));
    let words: Vec<&str> = verify.expect("it judges").split(' ').collect();
    let pushed: Vec<String> = words
        .windows(2)
        .filter(|pair| pair[0] == "--pushed-by")
        .map(|pair| pair[1].to_owned())
        .collect();
    let is_unknown = words.contains(&"--pushers-unknown");
    assert_ne!(is_unknown, !pushed.is_empty(), "{called}");
    (!is_unknown).then_some(pushed)
}

/// Whoever moved the branch since it was made counts as one who pushed to
/// it, by a merge of another pull request into it too. The keeper reads the
/// same activity by the same rules (`pushed` in `tenir-githost`).
#[test]
fn the_copy_that_init_writes_names_everyone_who_moved_the_branch() {
    let moves = [
        ("push", 8, "tenir[bot]", "3", "HEAD"),
        ("pr_merge", 7, "mallory", "2", "3"),
        ("force_push", 6, "carol", "1", "2"),
        ("branch_creation", 5, "tenir[bot]", "0", "1"),
        ("branch_deletion", 4, "dave", "9", "0"),
        ("push", 3, "erin", "8", "9"),
    ];
    let everyone = ["carol", "mallory", "tenir[bot]"].map(str::to_owned);
    assert_eq!(told(&moves), Some(everyone.to_vec()));
    // Its creation is not there, or not yet the push of the head.
    assert_eq!(told(&moves[..3]), None);
    assert_eq!(told(&moves[1..]), None);
    assert_eq!(told(&[]), None);
}

/// Nothing that happens to a branch once its pull request is open takes away
/// who pushed to it.
#[test]
fn the_copy_that_init_writes_keeps_who_pushed_to_a_branch_made_again() {
    let first = [
        ("push", 6, "mallory", "1", "HEAD"),
        ("branch_creation", 5, "tenir[bot]", "0", "1"),
    ];
    let after = |newer: &[Move<'static>]| told(&[newer, &first[..]].concat());
    let names = |who: &[&str]| Some(who.iter().map(ToString::to_string).collect::<Vec<_>>());
    // Restored as it was, which is no push.
    let restored = after(&[
        ("branch_creation", 8, "alice", "0", "HEAD"),
        ("branch_deletion", 7, "mallory", "HEAD", "0"),
    ]);
    assert_eq!(restored, names(&["mallory", "tenir[bot]"]));
    // Made at another commit between.
    let detour = after(&[
        ("branch_creation", 10, "alice", "0", "HEAD"),
        ("branch_deletion", 9, "carol", "7", "0"),
        ("branch_creation", 8, "carol", "0", "7"),
        ("branch_deletion", 7, "mallory", "HEAD", "0"),
    ]);
    let all = names(&["alice", "carol", "mallory", "tenir[bot]"]);
    assert_eq!(detour, all);
    // The first entry of all is its creation, whatever the clocks say, and a
    // deletion before that says that more is missing.
    let mut late = [
        ("push", 7, "bob", "1", "HEAD"),
        ("branch_creation", 6, "alice", "0", "1"),
        ("branch_deletion", 4, "dave", "9", "0"),
    ];
    assert_eq!(told(&late[..2]), names(&["alice", "bob"]));
    assert_eq!(told(&late), None);
    late[1].1 = 5;
    assert_eq!(told(&late), names(&["alice", "bob"]));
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
            let (check, called) = posted(&workflow, path, change, loses, &BY_ALICE);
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
