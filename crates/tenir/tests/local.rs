// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir declare` and `tenir accept` on Tenir's local Git host, as the
//! suite keeps a record: the declaration is a pull request in the caller's
//! name, and accepting it waits for the gate.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate, GitHost};

fn build_record() -> Files {
    fn walk(root: &Path, dir: &Path, out: &mut Files) {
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
                out.insert(relative, Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/build");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files
}

fn tenir(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_tenir"))
        .args(args)
        .output()
        .unwrap()
}

#[tokio::test]
async fn a_declaration_on_the_local_host_is_alice_s_and_waits_for_its_draft() {
    let dir = tempfile::TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(
        dir.path(),
        &build_record(),
        "tenir[bot]",
        identity,
        Box::new(|_| Gate::Pending),
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();

    let out = tenir(&[
        "declare",
        "localhost:5001/tenir/samples/echo:1",
        "--team",
        "growth",
        "--name",
        "echo",
        "--local",
        root,
        "--as",
        "alice",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Declare growth/echo is pull request #1\n"
    );
    let open = host.all_open_changes().await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].author, "alice");
    assert_eq!(open[0].paths, ["workloads/growth/echo/workload.yaml"]);

    // Its file is only declared, so the gate as tenir verify runs it does
    // not let it merge yet.
    let out = tenir(&["accept", "growth/echo", "--local", root, "--as", "alice"]);
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("pull request #1 is approved, and waits on the gate"),
        "{error}"
    );

    let out = tenir(&["accept", "growth/none", "--local", root, "--as", "alice"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no pull request from declare/growth/none")
    );
    let out = tenir(&["declare", "x:1", "--team", "growth", "--as", "alice"]);
    assert!(!out.status.success(), "--as needs --local");
}

fn lab_record() -> Files {
    fn walk(root: &Path, dir: &Path, out: &mut Files) {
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
                out.insert(relative, Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/lab");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    // Opened before today, as a decision always is when it is answered.
    let path = "decisions/20261120-growth-memory.yaml".to_owned();
    let text = String::from_utf8(files[&path].clone().unwrap())
        .unwrap()
        .replace(
            "openedAt: 2026-11-20T07:00:03Z",
            "openedAt: 2026-01-01T00:00:00Z",
        );
    assert!(text.contains("2026-01-01"), "{text}");
    files.insert(path, Some(text.into_bytes()));
    files
}

#[tokio::test]
async fn a_decision_is_answered_once_by_its_crew() {
    let dir = tempfile::TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    LocalHost::create(
        dir.path(),
        &lab_record(),
        "tenir[bot]",
        identity,
        Box::new(|_| Gate::Pending),
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let decide = |option: &str, login: &str| {
        tenir(&[
            "decide",
            "20261120-growth-memory",
            option,
            "--local",
            root,
            "--as",
            login,
        ])
    };

    let out = decide("raise-everything", "alice");
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("has no option raise-everything; it has raise-allocation, keep-limit")
    );
    // carol is in claims, not growth, so the charter does not let her
    // answer, and nothing is opened.
    let out = decide("keep-limit", "carol");
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("carol may not answer 20261120-growth-memory: only team growth may"),
        "{error}"
    );

    let out = decide("keep-limit", "alice");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .starts_with("20261120-growth-memory is answered: keep-limit, in pull request #")
    );
    let out = decide("raise-allocation", "bob");
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("is answered already: keep-limit by alice")
    );
}

async fn charter_of(host: &LocalHost) -> tenir_record::Charter {
    let head = host.head().await.unwrap();
    let (record, errors) = tenir_record::Snapshot::from_git(host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    record.charters[&tenir_record::Name::new("lab").unwrap()].clone()
}

#[tokio::test]
async fn ops_hold_pin_and_release_a_charter_in_their_name() {
    let dir = tempfile::TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(
        dir.path(),
        &lab_record(),
        "tenir[bot]",
        identity,
        Box::new(|_| Gate::Pending),
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let at = |login: &'static str| ["--cluster", "lab", "--local", root, "--as", login];
    // Only ops change the charter: alice is in growth.
    let out = tenir(&[&["hold"][..], &at("alice")[..]].concat());
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("alice may not hold lab: only ops may"),
        "{error}"
    );

    let out = tenir(&[&["hold"][..], &at("avery")[..]].concat());
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(charter_of(&host).await.is_held());

    let out = tenir(
        &[
            &[
                "pin",
                "ax",
                "68877621f9e2",
                "--until",
                "2027-01-31",
                "--reason",
                "stay on the commit the suite proved",
            ][..],
            &at("avery")[..],
        ]
        .concat(),
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let pins = charter_of(&host).await.pins;
    assert_eq!(pins.len(), 1);
    assert_eq!(pins[0].component.as_str(), "ax");
    assert_eq!(pins[0].version, "68877621f9e2");
    assert_eq!(
        pins[0].until.as_ref().map(|d| d.as_str()),
        Some("2027-01-31")
    );
    let again = tenir(&[&["pin", "ax", "1"][..], &at("avery")[..]].concat());
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("ax is pinned already"));

    let out = tenir(&[&["release"][..], &at("avery")[..]].concat());
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let released = charter_of(&host).await;
    assert!(!released.is_held());
    assert_eq!(released.pins.len(), 1, "the pin stays");
    // What ops wrote stays as they wrote it.
    let head = host.head().await.unwrap();
    let text = std::process::Command::new("git")
        .arg("-C")
        .arg(host.repository())
        .args(["show", &format!("{}:charter/lab.yaml", head.0)])
        .output()
        .unwrap()
        .stdout;
    let original = String::from_utf8(lab_record()["charter/lab.yaml"].clone().unwrap()).unwrap();
    let first_comment = original.lines().find(|l| l.starts_with('#'));
    if let Some(comment) = first_comment {
        assert!(String::from_utf8_lossy(&text).contains(comment));
    }
}

#[tokio::test]
async fn a_workload_is_retired_by_its_team() {
    let dir = tempfile::TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(
        dir.path(),
        &lab_record(),
        "tenir[bot]",
        identity,
        Box::new(|_| Gate::Pending),
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let out = tenir(&[
        "retire",
        "growth/release-notes",
        "--local",
        root,
        "--as",
        "carol",
    ]);
    assert!(!out.status.success(), "carol is in claims");
    let out = tenir(&[
        "retire",
        "growth/release-notes",
        "--local",
        root,
        "--as",
        "alice",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let head = host.head().await.unwrap();
    let (record, errors) = tenir_record::Snapshot::from_git(host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(record.workload("growth", "release-notes").is_none());
    assert!(
        record
            .files
            .keys()
            .all(|p| !p.starts_with("workloads/growth/release-notes/")),
        "its scenarios go with it"
    );
}
