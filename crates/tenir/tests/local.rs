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
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn build_record() -> Files {
    record_at("build")
}

fn record_at(name: &str) -> Files {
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
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/records")
        .join(name);
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files
}

fn tenir(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_tenir"))
        .args(args)
        // Never the context of whoever runs the tests.
        .env(
            "TENIR_HOME",
            std::env::temp_dir().join("tenir-knows-nothing"),
        )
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
    // not let it merge yet, and tenir accept ends with the gate's report.
    let out = tenir(&["accept", "growth/echo", "--local", root, "--as", "alice"]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        said.starts_with("growth/echo is not accepted: the gate failed pull request #1,"),
        "{said}"
    );

    let out = tenir(&["accept", "growth/none", "--local", root, "--as", "alice"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no pull request from declare/growth/none")
    );
    let out = tenir(&["declare", "x:1", "--team", "growth", "--as", "alice"]);
    assert!(!out.status.success(), "--as needs --dir");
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
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "20261120-growth-memory is answered: keep-limit. #1 is merged.\nTenir goes by it from its next pass on.\n"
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
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Tenir is held on lab. #1 is merged.\nIt changes nothing from its next pass on. Scheduled runs go on.\n"
    );
    // Held already: main says so, and nothing is opened.
    let out = tenir(&[&["hold"][..], &at("avery")[..]].concat());
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Tenir is held on lab already.\n"
    );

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
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "ax is pinned at 68877621f9e2 until 2027-01-31. #2 is merged.\nTenir is held on lab, and goes by the pin once ops release it.\n"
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
    assert_eq!(again.status.code(), Some(1));
    let error = String::from_utf8_lossy(&again.stderr);
    assert!(
        error.contains("ax is pinned at 68877621f9e2 until 2027-01-31, not at 1"),
        "{error}"
    );

    let out = tenir(&[&["release"][..], &at("avery")[..]].concat());
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Tenir is released on lab. #3 is merged.\nIt goes on from its next pass. Its open pull requests are built again, and need their approvals again.\n"
    );
    let released = charter_of(&host).await;
    assert!(!released.is_held());
    let out = tenir(&[&["release"][..], &at("avery")[..]].concat());
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Tenir is not held on lab, so there is nothing to release.\n"
    );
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
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .starts_with("growth/release-notes is retired. #1 is merged.\n"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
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

/// What goes with a model, and who still calls it, comes first, by the
/// keeper's answer or without one. The pull request says it too, and stays
/// open here: this build's gate refuses every record with a model.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_is_retired_with_a_card() {
    let keeps = async |cluster: &str| {
        let keeper = MockServer::start().await;
        for (at, answer) in [
            ("/status", serde_json::json!({ "cluster": cluster })),
            (
                "/workloads/growth/answers/leaving",
                serde_json::json!({ "card": ["What goes: it."] }),
            ),
        ] {
            Mock::given(path(at))
                .respond_with(ResponseTemplate::new(200).set_body_json(answer))
                .mount(&keeper)
                .await;
        }
        keeper
    };
    let (keeper, other) = (keeps("lab").await, keeps("prod").await);
    let nobody = "Who still calls it: nobody can tell: Tenir's keeper, which reads the numbers, did not answer.";
    let none = "http://127.0.0.1:1".to_owned();
    for (at, says, why) in [
        (keeper.uri(), "What goes: it.\n\n", ""),
        (none, nobody, "http://127.0.0.1:1"),
        // Its numbers are of another model of that name.
        (other.uri(), nobody, "keeps prod, not lab"),
    ] {
        let dir = tempfile::TempDir::new().unwrap();
        let identity = Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        };
        LocalHost::create(
            dir.path(),
            &record_at("trees/models-serving"),
            "tenir[bot]",
            identity,
            Box::new(|_| Gate::Pending),
        )
        .unwrap();
        let root = dir.path().to_str().unwrap();
        let retire = ["retire", "growth/answers", "--local", root, "--as", "alice"];
        let out = tenir(&[&retire[..], &["--keeper", &at]].concat());
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(said.starts_with("What goes: "), "{said}");
        assert!(said.contains(says), "{said}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(err.contains("is not known: "), !why.is_empty(), "{err}");
        assert!(err.contains(why), "{err}");
        let pull = std::fs::read_to_string(dir.path().join("pulls/1.json")).unwrap();
        assert!(pull.contains("What goes: "), "{pull}");
    }
}

/// The workload's file as Tenir drafts it from the trial: complete, and
/// within growth's part of the lab charter.
fn drafted_summarizer() -> String {
    std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
            "../../fixtures/gate/owner-declares/head/workloads/growth/summarizer/workload.yaml",
        ),
    )
    .unwrap()
}

/// alice's declaration of growth/summarizer on the local host, and Tenir's
/// card on it with the drafted file; then mallory's comment with a draft of
/// her own.
async fn declared_and_drafted(dir: &tempfile::TempDir) -> (LocalHost, tenir_githost::ChangeRef) {
    declared_and_drafted_on(dir, &lab_record()).await
}

/// The same, where main holds `record`.
async fn declared_and_drafted_on(
    dir: &tempfile::TempDir,
    record: &Files,
) -> (LocalHost, tenir_githost::ChangeRef) {
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(
        dir.path(),
        record,
        "tenir[bot]",
        identity,
        Box::new(|_| Gate::Pending),
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let out = tenir(&[
        "declare",
        "ghcr.io/acme/agents/summarizer:1",
        "--team",
        "growth",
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
    let status = host
        .find_change("declare/growth/summarizer")
        .await
        .unwrap()
        .unwrap();
    let path = "workloads/growth/summarizer/workload.yaml";
    let draft = |text: String| tenir_githost::drafted::Draft {
        on: status.head.clone(),
        files: [(path.to_owned(), text.into_bytes())].into(),
    };
    host.comment(
        &status.change,
        &format!(
            "The card.\n\n{}",
            draft(drafted_summarizer()).section().unwrap()
        ),
    )
    .await
    .unwrap();
    host.comment_as(
        &status.change,
        "mallory",
        &format!(
            "Use mine.\n\n{}",
            draft(drafted_summarizer().replace("hosts: [api.github.com]", "hosts: [evil.example]"))
                .section()
                .unwrap()
        ),
    )
    .unwrap();
    (host, status.change)
}

/// `tenir accept` commits Tenir's draft from its card onto alice's own pull
/// request, in her name, and merges it: every push is hers, so her
/// authorship meets growth's need. Mallory's comment counts for nothing.
#[tokio::test]
async fn accept_commits_tenir_s_draft_in_the_person_s_name_and_merges() {
    let dir = tempfile::TempDir::new().unwrap();
    let (host, change) = declared_and_drafted(&dir).await;
    let root = dir.path().to_str().unwrap();
    let out = tenir(&[
        "accept",
        "growth/summarizer",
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
        format!(
            "committed Tenir's draft to pull request #{0} in your name: workloads/growth/summarizer/workload.yaml\ngrowth/summarizer is accepted: pull request #{0} merged\n",
            change.number
        )
    );
    let head = host.head().await.unwrap();
    let (record, _) = tenir_record::Snapshot::from_git(host.repository(), &head.0).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&record.files["workloads/growth/summarizer/workload.yaml"]),
        drafted_summarizer()
    );
}

/// A file the person changed after Tenir's card is theirs: `tenir accept`
/// commits nothing over it.
#[tokio::test]
async fn accept_leaves_a_file_the_person_changed_after_the_card() {
    let dir = tempfile::TempDir::new().unwrap();
    let (host, change) = declared_and_drafted(&dir).await;
    let theirs = drafted_summarizer().replace("atOnce: 2", "atOnce: 1");
    host.push_to_change_as(
        &change,
        [(
            "workloads/growth/summarizer/workload.yaml".to_owned(),
            Some(theirs.clone().into_bytes()),
        )]
        .into(),
        "alice",
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let out = tenir(&[
        "accept",
        "growth/summarizer",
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
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("committed Tenir's draft"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let head = host.head().await.unwrap();
    let (record, _) = tenir_record::Snapshot::from_git(host.repository(), &head.0).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&record.files["workloads/growth/summarizer/workload.yaml"]),
        theirs
    );
}

/// A model that Tenir has just said it cannot serve is not accepted on the
/// card it had before: nothing is committed or approved, and the person is
/// told what to read.
#[tokio::test]
async fn accept_leaves_a_model_that_tenir_cannot_serve() {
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
        Box::new(|_| Gate::Passed),
    )
    .unwrap();
    let path = "workloads/growth/search/workload.yaml";
    let file = b"kind: Workload\nversion: v1alpha1\ntype: model\nteam: growth\nmodel: { source: \"hf://x/y\" }\n";
    let change = host
        .open_change_as(
            tenir_githost::NewChange {
                branch: "declare/growth/search".into(),
                title: "Declare growth/search".into(),
                body: String::new(),
                files: [(path.to_owned(), Some(file.to_vec()))].into(),
            },
            "alice",
        )
        .unwrap();
    let card = tenir_githost::drafted::Draft {
        on: host.change(&change).await.unwrap().head,
        files: [(path.to_owned(), file.to_vec())].into(),
    };
    let card = format!("The card.\n\n{}", card.section().unwrap());
    host.comment(&change, &card).await.unwrap();
    let cannot = "It does not fit.\n\n<!-- tenir:model cannot -->";
    host.comment(&change, cannot).await.unwrap();

    let root = dir.path().to_str().unwrap();
    let accept = [
        "accept",
        "growth/search",
        "--local",
        root,
        "--as",
        "alice",
        "--no-wait",
    ];
    let main = host.head().await.unwrap();
    let out = tenir(&accept);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(
        said.contains("Tenir's newest answer on the pull request is not a card, and a model is accepted on its card"),
        "{said}"
    );
    assert_eq!(host.head().await.unwrap(), main);

    // Once that is settled and its card is there, the gate has the word.
    host.comment(&change, &card).await.unwrap();
    let out = tenir(&accept);
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1));
    assert!(said.contains("is approved, and the gate failed"), "{said}");
}

/// With the gate failing the declaration, `tenir accept` ends with the
/// gate's report and status 1, and the pull request stays open. Here it has
/// no draft yet, so the gate refuses it. `--no-wait` says that it failed too: nothing waits.
#[tokio::test]
async fn accept_ends_with_the_gate_s_report_when_the_gate_fails() {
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
    let declared = tenir(&[
        "declare",
        "ghcr.io/acme/agents/summarizer:1",
        "--team",
        "growth",
        "--local",
        root,
        "--as",
        "alice",
    ]);
    assert!(
        declared.status.success(),
        "{}",
        String::from_utf8_lossy(&declared.stderr)
    );
    let number = host
        .find_change("declare/growth/summarizer")
        .await
        .unwrap()
        .unwrap()
        .change
        .number;

    let out = tenir(&[
        "accept",
        "growth/summarizer",
        "--local",
        root,
        "--as",
        "alice",
    ]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        said.starts_with(&format!(
            "growth/summarizer is not accepted: the gate failed pull request #{number}, which stays open and approved.\n\n"
        )),
        "{said}"
    );
    assert!(
        said.contains("workload growth/summarizer declared"),
        "{said}"
    );
    assert!(said.contains("refused"), "{said}");

    let out = tenir(&[
        "accept",
        "growth/summarizer",
        "--no-wait",
        "--local",
        root,
        "--as",
        "alice",
    ]);
    assert_eq!(out.status.code(), Some(1));
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains(&format!(
            "pull request #{number} is approved, and the gate failed"
        )),
        "{error}"
    );
    let open = host
        .find_change("declare/growth/summarizer")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(open.state, tenir_githost::State::Open);
}

/// alice's declaration of growth/summarizer on the local host, with room
/// for four runs at once in growth's allocation, and Tenir's card on it as
/// the keeper makes it: what needs ops from the gate's dry run over main,
/// the main it was made on, and the drafted file. Every change passes the
/// gate.
async fn declared_and_carded(dir: &tempfile::TempDir) -> (LocalHost, tenir_githost::ChangeRef) {
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let mut record = lab_record();
    let charter = "charter/lab.yaml".to_owned();
    let text = String::from_utf8(record[&charter].clone().unwrap())
        .unwrap()
        .replace(
            "growth: { cpu: \"4\", memory: 8Gi, atOnce: 3 }",
            "growth: { cpu: \"4\", memory: 8Gi, atOnce: 4 }",
        );
    assert!(text.contains("atOnce: 4"), "{text}");
    record.insert(charter, Some(text.into_bytes()));
    let host = LocalHost::create(
        dir.path(),
        &record,
        "tenir[bot]",
        identity,
        Box::new(|_| Gate::Passed),
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let out = tenir(&[
        "declare",
        "ghcr.io/acme/agents/summarizer:1",
        "--team",
        "growth",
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
    let status = host
        .find_change("declare/growth/summarizer")
        .await
        .unwrap()
        .unwrap();
    let main = host.head().await.unwrap();
    let path = "workloads/growth/summarizer/workload.yaml";
    let draft = tenir_githost::drafted::Draft {
        on: status.head.clone(),
        files: [(path.to_owned(), drafted_summarizer().into_bytes())].into(),
    };
    let (on_main, _) = tenir_record::Snapshot::from_git(host.repository(), &main.0).unwrap();
    let mut files = on_main.files.clone();
    files.extend(draft.files.clone());
    let (with_draft, _) = tenir_record::Snapshot::from_files(files);
    let packs = tenir_packs::Index::builtin().unwrap();
    let needs = tenir_keeper::draft::dry_run(&on_main, &with_draft, "alice", &packs);
    assert!(needs.is_empty(), "{needs:?}");
    host.comment(
        &status.change,
        &format!(
            "```text\nsummarizer · proposed\n{}```\n\n{}\n{}",
            tenir_keeper::draft::needs_ops_lines(&needs),
            tenir_githost::drafted::main_mark(&main),
            draft.section().unwrap()
        ),
    )
    .await
    .unwrap();
    (host, status.change)
}

/// ops' acceptance on main of growth/helper, a task of growth's beside the
/// summarizer, with `allocation` as its allocation.
async fn neighbour_accepted(host: &LocalHost, allocation: &str) {
    let head = host.head().await.unwrap();
    let (record, _) = tenir_record::Snapshot::from_git(host.repository(), &head.0).unwrap();
    let files: Files = record
        .files
        .iter()
        .filter_map(|(path, bytes)| {
            let rest = path.strip_prefix("workloads/growth/release-notes/")?;
            let bytes = if rest == "workload.yaml" {
                String::from_utf8(bytes.clone())
                    .unwrap()
                    .replace(
                        "allocation: { cpu: \"1\", memory: 2Gi, atOnce: 1 }",
                        allocation,
                    )
                    .into_bytes()
            } else {
                bytes.clone()
            };
            Some((format!("workloads/growth/helper/{rest}"), Some(bytes)))
        })
        .collect();
    assert!(files.len() > 1, "{files:?}");
    let helper = host
        .open_change(tenir_githost::NewChange {
            branch: "declare/growth/helper".into(),
            title: "Declare growth/helper".into(),
            body: String::new(),
            files,
        })
        .await
        .unwrap();
    host.approve(&helper, "avery").unwrap();
    host.merge(&helper).await.unwrap();
}

/// A neighbour of the same team was accepted since Tenir's card, and the
/// card, said again over main as it is, says the same: `tenir accept`
/// brings main in, says that the card still holds, and accepts.
#[tokio::test]
async fn accept_goes_on_when_a_neighbour_was_accepted_and_the_card_still_holds() {
    let dir = tempfile::TempDir::new().unwrap();
    let (host, change) = declared_and_carded(&dir).await;
    neighbour_accepted(&host, "allocation: { cpu: \"1\", memory: 2Gi, atOnce: 1 }").await;
    let root = dir.path().to_str().unwrap();
    let out = tenir(&[
        "accept",
        "growth/summarizer",
        "--local",
        root,
        "--as",
        "alice",
    ]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        said.contains("main moved since Tenir's card in other workloads (workloads/growth/helper/")
            && said.contains("what the card says still holds over main as it is"),
        "{said}"
    );
    assert!(said.contains("growth/summarizer is accepted"), "{said}");
    assert_eq!(
        host.change(&change).await.unwrap().state,
        tenir_githost::State::Merged
    );
}

/// A neighbour accepted since Tenir's card takes so much of growth's
/// allocation that the summarizer no longer fits beside it without ops:
/// the card's "Needs ops: nothing" no longer holds, so `tenir accept`
/// stops, says what changed, and commits and merges nothing.
#[tokio::test]
async fn accept_stops_when_a_neighbour_s_acceptance_changes_what_the_card_says() {
    let dir = tempfile::TempDir::new().unwrap();
    let (host, change) = declared_and_carded(&dir).await;
    neighbour_accepted(&host, "allocation: { cpu: \"3\", memory: 4Gi, atOnce: 1 }").await;
    let root = dir.path().to_str().unwrap();
    let out = tenir(&[
        "accept",
        "growth/summarizer",
        "--local",
        root,
        "--as",
        "alice",
    ]);
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("in other workloads (workloads/growth/helper/")
            && error.contains("what the card says no longer holds")
            && error.contains("the card says it needs of ops: nothing")
            && error.contains("beyond growth's allocation")
            && error.contains("Tenir posts a new card"),
        "{error}"
    );
    assert_eq!(
        host.change(&change).await.unwrap().state,
        tenir_githost::State::Open
    );
}

/// An agent's card proposed its sessions at once as twelve, and since then
/// a neighbour of growth's moved on main: beside growth's other workloads
/// two fit now. The card's "Proposed" row is compared whole, so the "2" that
/// fits now is not taken for the card's "12": `tenir accept` stops and says
/// what changed.
#[tokio::test]
async fn accept_stops_when_an_agent_s_proposed_sessions_at_once_no_longer_hold() {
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
        Box::new(|_| Gate::Passed),
    )
    .unwrap();
    let path = "workloads/growth/digest-bot/workload.yaml";
    let file = |allocation: &str| {
        format!(
            "kind: Workload\nversion: v1alpha1\ntype: agent\nteam: growth\nimage: ghcr.io/acme/agents/digest-bot@sha256:{}\nserve:\n  ready: /healthz\n  callers: [\"pod:helpdesk/desk\"]\n  resumeWithin: 5s\n  sessions: {{ max: 16 }}\n{allocation}",
            "61".repeat(32)
        )
    };
    let change = host
        .open_change_as(
            tenir_githost::NewChange {
                branch: "declare/growth/digest-bot".into(),
                title: "Declare growth/digest-bot".into(),
                body: String::new(),
                files: [(path.to_owned(), Some(file("").into_bytes()))].into(),
            },
            "alice",
        )
        .unwrap();
    let status = host.change(&change).await.unwrap();
    let main = host.head().await.unwrap();
    let draft = tenir_githost::drafted::Draft {
        on: status.head.clone(),
        files: [(
            path.to_owned(),
            file("allocation: { cpu: 1500m, memory: 2Gi, atOnce: 12 }\n").into_bytes(),
        )]
        .into(),
    };
    let (on_main, _) = tenir_record::Snapshot::from_git(host.repository(), &main.0).unwrap();
    let mut files = on_main.files.clone();
    files.extend(draft.files.clone());
    let (with_draft, _) = tenir_record::Snapshot::from_files(files);
    let packs = tenir_packs::Index::builtin().unwrap();
    let needs = tenir_api::card::dry_run(&on_main, &with_draft, "alice", &packs);
    host.comment(
        &change,
        &format!(
            "```text\ndigest-bot · proposed\nProposed:        1500m CPU and 2Gi for each running session, the charter's draft allocation · 12 running at once, what growth's allocation holds next to its other workloads, at most its 16 sessions · none of it measured\n{}```\n\n{}\n{}",
            tenir_api::card::needs_ops_lines(&needs),
            tenir_githost::drafted::main_mark(&main),
            draft.section().unwrap()
        ),
    )
    .await
    .unwrap();
    // A neighbour moves on main in nothing that changes what needs ops.
    let changes = "workloads/growth/release-notes/scenarios/weekly/files/CHANGES.md";
    let moved = host
        .open_change(tenir_githost::NewChange {
            branch: "release-notes-changes".into(),
            title: "release-notes' changes".into(),
            body: String::new(),
            files: [(
                changes.to_owned(),
                Some([on_main.files[changes].as_slice(), b"\n- one more\n"].concat()),
            )]
            .into(),
        })
        .await
        .unwrap();
    host.approve(&moved, "avery").unwrap();
    host.merge(&moved).await.unwrap();
    let root = dir.path().to_str().unwrap();
    let out = tenir(&[
        "accept",
        "growth/digest-bot",
        "--local",
        root,
        "--as",
        "alice",
    ]);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{error}");
    assert!(
        error.contains("what the card says no longer holds")
            && error.contains("over main as it is now: 1500m CPU and 2Gi for each running session, the charter's draft allocation · 2 running at once, what growth's allocation holds"),
        "{error}"
    );
    assert_eq!(
        host.change(&change).await.unwrap().state,
        tenir_githost::State::Open
    );
}

/// A neighbour accepted since Tenir's card holds a field this `tenir` does
/// not know, as one a newer Tenir wrote: the record on main does not read
/// whole, so `tenir accept` cannot say the card again, and stops, naming
/// the file, instead of going on without that neighbour.
#[tokio::test]
async fn accept_stops_when_it_cannot_read_a_neighbour_on_main() {
    let dir = tempfile::TempDir::new().unwrap();
    let (host, change) = declared_and_carded(&dir).await;
    neighbour_accepted(
        &host,
        "allocation: { cpu: \"1\", memory: 2Gi, atOnce: 1 }\nfromANewerTenir: true",
    )
    .await;
    let root = dir.path().to_str().unwrap();
    let out = tenir(&[
        "accept",
        "growth/summarizer",
        "--local",
        root,
        "--as",
        "alice",
    ]);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{error}");
    assert!(
        error.contains(
            "this tenir cannot read the record on main (workloads/growth/helper/workload.yaml"
        ) && error.contains("bring tenir to the keeper's version")
            && error.contains("no new card comes of this")
            && !error.contains("Tenir posts a new card"),
        "{error}"
    );
    assert_eq!(
        host.change(&change).await.unwrap().state,
        tenir_githost::State::Open
    );
}

/// The record of fixtures/records/trees/agents: growth's agent
/// release-helper lists claims/nightly-triage among its callers.
fn agents_record() -> Files {
    fn walk(root: &Path, dir: &Path, out: &mut Files) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let relative = path.strip_prefix(root).unwrap().to_string_lossy();
                out.insert(
                    relative.replace('\\', "/"),
                    Some(std::fs::read(&path).unwrap()),
                );
            }
        }
    }
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/agents");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files
}

/// carol's task claims/nightly-triage reaches growth's agent release-helper,
/// which lists it among its callers when Tenir makes the card. Then growth
/// changes its own workloads on main. Where growth drops the task from the
/// agent's callers, the gate would refuse the declaration, so the card no
/// longer holds: `tenir accept` stops with the gate's words. Where growth
/// changes a workload of its own that the declaration does not read, the
/// card still holds, and it accepts.
#[tokio::test]
async fn accept_follows_another_team_s_agent_that_the_declaration_reaches() {
    let helper = "workloads/growth/release-helper/workload.yaml";
    let notes = "workloads/growth/release-notes/workload.yaml";
    for drops in [true, false] {
        let dir = tempfile::TempDir::new().unwrap();
        let host = LocalHost::create(
            dir.path(),
            &agents_record(),
            "tenir[bot]",
            Identity {
                name: "tenir[bot]".into(),
                email: "tenir@example.test".into(),
            },
            Box::new(|_| Gate::Passed),
        )
        .unwrap();
        let path = "workloads/claims/nightly-triage/workload.yaml";
        let file = |more: &str| {
            format!(
                "kind: Workload\nversion: v1alpha1\ntype: task\nteam: claims\nimage: ghcr.io/acme/agents/nightly-triage@sha256:{}\n{more}",
                "5e".repeat(32)
            )
        };
        let change = host
            .open_change_as(
                tenir_githost::NewChange {
                    branch: "declare/claims/nightly-triage".into(),
                    title: "Declare claims/nightly-triage".into(),
                    body: String::new(),
                    files: [(path.to_owned(), Some(file("").into_bytes()))].into(),
                },
                "carol",
            )
            .unwrap();
        let status = host.change(&change).await.unwrap();
        let main = host.head().await.unwrap();
        let draft = tenir_githost::drafted::Draft {
            on: status.head.clone(),
            files: [(
                path.to_owned(),
                file("run: { schedule: \"0 2 * * *\", finishWithin: 10m }\nreach:\n  agents: [growth/release-helper]\nallocation: { cpu: 500m, memory: 1Gi, atOnce: 1 }\n")
                    .into_bytes(),
            )]
            .into(),
        };
        let (on_main, _) = tenir_record::Snapshot::from_git(host.repository(), &main.0).unwrap();
        let (with_draft, _) = tenir_api::card::over_main(
            &on_main,
            &BTreeMap::new(),
            "workloads/claims/nightly-triage",
            &draft.files,
        );
        let packs = tenir_packs::Index::builtin().unwrap();
        let needs = tenir_api::card::dry_run(&on_main, &with_draft, "carol", &packs);
        assert!(!needs.iter().any(|n| n.contains("callers")), "{needs:?}");
        host.comment(
            &change,
            &format!(
                "```text\nnightly-triage · proposed\n{}```\n\n{}\n{}",
                tenir_api::card::needs_ops_lines(&needs),
                tenir_githost::drafted::main_mark(&main),
                draft.section().unwrap()
            ),
        )
        .await
        .unwrap();
        // growth changes one of its own workloads on main.
        let (moved, text) = if drops {
            let text = String::from_utf8(on_main.files[helper].clone()).unwrap();
            let dropped = text.replace("claims/nightly-triage, ", "");
            assert_ne!(dropped, text);
            (helper, dropped)
        } else {
            let text = String::from_utf8(on_main.files[notes].clone()).unwrap();
            (notes, format!("{text}# a note\n"))
        };
        let growth = host
            .open_change(tenir_githost::NewChange {
                branch: "growth-change".into(),
                title: "A change of growth's".into(),
                body: String::new(),
                files: [(moved.to_owned(), Some(text.into_bytes()))].into(),
            })
            .await
            .unwrap();
        host.approve(&growth, "bob").unwrap();
        host.merge(&growth).await.unwrap();
        let root = dir.path().to_str().unwrap();
        let out = tenir(&[
            "accept",
            "claims/nightly-triage",
            "--local",
            root,
            "--as",
            "carol",
        ]);
        let (said, error) = (
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        if drops {
            assert!(!out.status.success(), "{said}");
            assert!(
                error.contains(&format!("in other workloads ({helper})"))
                    && error.contains("what the card says no longer holds")
                    && error.contains(
                        "it may reach agent growth/release-helper, which does not list claims/nightly-triage among its callers"
                    ),
                "{error}"
            );
            assert_eq!(
                host.change(&change).await.unwrap().state,
                tenir_githost::State::Open
            );
        } else {
            assert!(out.status.success(), "{said}{error}");
            assert!(
                said.contains(&format!(
                    "main moved since Tenir's card in other workloads ({notes}), and what the card says still holds"
                )),
                "{said}"
            );
            assert_eq!(
                host.change(&change).await.unwrap().state,
                tenir_githost::State::Merged
            );
        }
    }
}

/// Main moved since Tenir's card, in the charter: `tenir accept` brings
/// main into the declaration in alice's name and says so, in its output and
/// on the pull request, then stops, since every line of the card rests on
/// the charter: Tenir posts a new card, and she accepts that one.
#[tokio::test]
async fn accept_brings_main_in_and_stops_when_the_charter_moved_since_the_card() {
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
        // ops' change of the charter passes; alice's waits.
        Box::new(|input| {
            if input.paths.iter().any(|p| p.starts_with("charter/")) {
                Gate::Passed
            } else {
                Gate::Pending
            }
        }),
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let out = tenir(&[
        "declare",
        "ghcr.io/acme/agents/summarizer:1",
        "--team",
        "growth",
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
    let status = host
        .find_change("declare/growth/summarizer")
        .await
        .unwrap()
        .unwrap();
    let main = host.head().await.unwrap();
    let draft = tenir_githost::drafted::Draft {
        on: status.head.clone(),
        files: [(
            "workloads/growth/summarizer/workload.yaml".to_owned(),
            drafted_summarizer().into_bytes(),
        )]
        .into(),
    };
    host.comment(
        &status.change,
        &format!(
            "The card.\n\n{}\n{}",
            tenir_githost::drafted::main_mark(&main),
            draft.section().unwrap()
        ),
    )
    .await
    .unwrap();
    // ops change the charter on main after the card.
    let head = host.head().await.unwrap();
    let (record, _) = tenir_record::Snapshot::from_git(host.repository(), &head.0).unwrap();
    let charter = String::from_utf8(record.files["charter/lab.yaml"].clone()).unwrap();
    let edited = host
        .open_change(tenir_githost::NewChange {
            branch: "charter-note".into(),
            title: "A note".into(),
            body: String::new(),
            files: [(
                "charter/lab.yaml".to_owned(),
                Some(format!("{charter}# a note\n").into_bytes()),
            )]
            .into(),
        })
        .await
        .unwrap();
    host.approve(&edited, "avery").unwrap();
    host.merge(&edited).await.unwrap();
    let out = tenir(&[
        "accept",
        "growth/summarizer",
        "--local",
        root,
        "--as",
        "alice",
    ]);
    assert!(!out.status.success());
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        said.contains(&format!(
            "brought main into pull request #{} in your name",
            status.change.number
        )),
        "{said}"
    );
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("main moved since Tenir's card"), "{error}");
    assert!(error.contains("charter/lab.yaml"), "{error}");
    assert!(error.contains("Tenir posts a new card"), "{error}");
    let comments = host.comments(&status.change).await.unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.author == "alice" && c.body.contains("in alice's name")),
        "{comments:#?}"
    );
    // Nothing was committed of the draft, and nothing merged.
    assert_eq!(
        host.change(&status.change).await.unwrap().state,
        tenir_githost::State::Open
    );
}

/// What is accepted is what Tenir's card tried: a workload file that alice
/// changed after the card to name another image is hers, and `tenir accept`
/// commits nothing over it, so it stops, and says that Tenir posts a new
/// card for the image at the head.
#[tokio::test]
async fn accept_stops_when_the_image_at_the_head_is_not_the_card_s() {
    let dir = tempfile::TempDir::new().unwrap();
    let (host, change) = declared_and_drafted(&dir).await;
    let other = drafted_summarizer().replace(
        "summarizer@sha256:1111111111111111111111111111111111111111111111111111111111111111",
        "summarizer@sha256:2222222222222222222222222222222222222222222222222222222222222222",
    );
    host.push_to_change_as(
        &change,
        [(
            "workloads/growth/summarizer/workload.yaml".to_owned(),
            Some(other.into_bytes()),
        )]
        .into(),
        "alice",
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let out = tenir(&[
        "accept",
        "growth/summarizer",
        "--local",
        root,
        "--as",
        "alice",
    ]);
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("names the image ghcr.io/acme/agents/summarizer@sha256:2222"),
        "{error}"
    );
    assert!(
        error.contains("Tenir posts a new card for the image at the head"),
        "{error}"
    );
}

/// `tenir accept` reads the pull request again right before it merges: what
/// somebody pushed while it was accepted, here once the draft is committed,
/// takes a model out beside the task, and that takes a pull request of its own.
#[tokio::test]
async fn accept_reads_the_pull_request_again_before_it_merges() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::TempDir::new().unwrap();
    let model = "workloads/growth/search/workload.yaml";
    let file = b"kind: Workload\nversion: v1alpha1\ntype: model\nteam: growth\nmodel: { source: \"hf://x/y\" }\n";
    let mut record = lab_record();
    record.insert(model.to_owned(), Some(file.to_vec()));
    let (host, _) = declared_and_drafted_on(&dir, &record).await;
    let hook = host.repository().join("hooks/post-receive");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    let script = format!(
        "#!/bin/sh\nset -e\nexport GIT_WORK_TREE=\"$PWD\" GIT_INDEX_FILE=\"$PWD/of-the-hook\"\nexport GIT_AUTHOR_NAME=bob GIT_AUTHOR_EMAIL=bob@example.test GIT_COMMITTER_NAME=bob GIT_COMMITTER_EMAIL=bob@example.test\non=refs/heads/declare/growth/summarizer\ngit read-tree $on\ngit update-index --force-remove {model}\ngit update-ref $on $(git commit-tree $(git write-tree) -p $on -m 'Take it out')\n"
    );
    std::fs::write(&hook, script).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let main = host.head().await.unwrap();
    let root = dir.path().to_str().unwrap();
    let out = tenir(&[
        "accept",
        "growth/summarizer",
        "--local",
        root,
        "--as",
        "alice",
    ]);
    let (said, why) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(said.contains("committed Tenir's draft"), "{said}");
    assert!(
        why.contains("the pull request changes `growth/search` and `growth/summarizer`, and a model is answered and accepted by itself"),
        "{said}\n{why}"
    );
    assert_eq!(host.head().await.unwrap(), main);
}
