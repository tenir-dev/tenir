// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The GitHub host against a fake GitHub API and a local bare repository.

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::json;
use tempfile::TempDir;
use tenir_githost::github::{App, Config, GitHub};
use tenir_githost::repo::{Identity, Workdir, run};
use tenir_githost::{ChangeRef, Error, Gate, GitHost, NewChange, Revision, State};
use wiremock::matchers::{body_partial_json, header, header_regex, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REPO: &str = "/repos/acme/record";

fn test_key() -> Option<String> {
    let out = std::process::Command::new("openssl")
        .args(["genrsa", "2048"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn identity() -> Identity {
    Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    }
}

/// A bare repository with a main branch, as the remote.
fn remote(dir: &TempDir) -> String {
    let bare = dir.path().join("record.git");
    std::fs::create_dir_all(&bare).unwrap();
    run(&bare, &["init", "-q", "--bare", "--initial-branch", "main"]).unwrap();
    let seed = dir.path().join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    run(&seed, &["init", "-q", "--initial-branch", "main"]).unwrap();
    let files = BTreeMap::from([(
        "charter/lab.yaml".to_owned(),
        Some(b"kind: Charter\n".to_vec()),
    )]);
    Workdir::open(&seed, identity())
        .commit(&files, "The record")
        .unwrap();
    run(&seed, &["push", "-q", &bare.display().to_string(), "main"]).unwrap();
    bare.display().to_string()
}

async fn github(server: &MockServer, dir: &TempDir) -> Option<GitHub> {
    let pem = test_key()?;
    Mock::given(method("POST"))
        .and(path("/app/installations/7/access_tokens"))
        .and(header_regex(
            "authorization",
            r"^Bearer [\w-]+\.[\w-]+\.[\w-]+$",
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "token": "ghs_test", "expires_at": "2099-01-01T00:00:00Z",
        })))
        .mount(server)
        .await;
    Some(GitHub::new(Config {
        api: server.uri(),
        remote: remote(dir),
        owner: "acme".into(),
        repo: "record".into(),
        app: App {
            id: "123456".into(),
            installation: 7,
            private_key_pem: pem,
        },
        workdir: dir.path().join("work"),
        identity: identity(),
        check: "tenir/verify".into(),
        check_app: 424242,
        workflow: "tenir-verify.yml".into(),
    }))
}

async fn pull_request(server: &MockServer, conclusion: &str) {
    pull_request_as(
        server,
        conclusion,
        json!({
            "number": 3, "state": "open", "merged": false, "title": "Install AX",
            "head": { "sha": "abc123", "ref": "tenir/ax" },
        }),
    )
    .await;
}

/// Pull request #3 as GitHub gives `pull`, with the gate's check, an
/// approval and the file it touches.
async fn pull_request_as(server: &MockServer, conclusion: &str, pull: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls/3")))
        .and(header("authorization", "Bearer ghs_test"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pull))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/commits/abc123/check-runs")))
        .and(query_param("check_name", "tenir/verify"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": 1,
            "check_runs": [{ "status": "completed", "conclusion": conclusion,
                "app": { "id": 424242, "slug": "tenir-verify" },
                "output": { "title": "1 of 2 changes are not allowed yet" } }],
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls/3/reviews")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "user": { "login": "early" }, "state": "APPROVED", "commit_id": "0000000" },
            { "user": { "login": "avery" }, "state": "APPROVED", "commit_id": "abc123" },
        ])))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls/3/files")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "filename": "platform/lab/platform.yaml" },
        ])))
        .mount(server)
        .await;
}

fn three() -> ChangeRef {
    ChangeRef {
        number: 3,
        branch: "tenir/ax".into(),
    }
}

/// A file that moved is under its new path, as everything else that reads the
/// paths takes it, and where it was is beside that.
#[tokio::test]
async fn a_file_that_moved_is_under_its_new_path() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let host = github(&server, &dir)
        .await
        .expect("openssl makes the app's key");
    pull_request(&server, "success").await;
    let (new, old) = (
        "workloads/growth/notes/workload.yaml",
        "workloads/growth/memo/workload.yaml",
    );
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls/3/files")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "filename": new, "previous_filename": old, "status": "renamed" },
            { "filename": "README.md", "previous_filename": "docs/README.md",
              "status": "copied" } ])))
        .with_priority(1)
        .mount(&server)
        .await;
    let status = host.change(&three()).await.unwrap();
    assert_eq!(status.paths, [new, "README.md"]);
    assert_eq!(status.moved_from, [old]);
    let folders = ["workloads/growth/memo", "workloads/growth/notes"];
    assert_eq!(status.folders().into_iter().collect::<Vec<_>>(), folders);
}

#[tokio::test]
async fn reads_a_change_with_its_gate_and_approvals() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let Some(host) = github(&server, &dir).await else {
        return;
    };
    pull_request(&server, "failure").await;
    let status = host.change(&three()).await.unwrap();
    assert_eq!(status.state, State::Open);
    assert_eq!(status.head.0, "abc123");
    assert_eq!(status.approvals, ["avery"], "of the head alone");
    assert_eq!(status.paths, ["platform/lab/platform.yaml"]);
    assert_eq!(
        status.gate,
        Gate::Failed {
            summary: "1 of 2 changes are not allowed yet".into()
        }
    );
    assert_eq!(status.merged_at, None, "an open change has not merged");
}

/// A merged change says when it merged: when its change reached main.
#[tokio::test]
async fn reads_when_a_merged_change_merged() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let Some(host) = github(&server, &dir).await else {
        return;
    };
    pull_request_as(
        &server,
        "success",
        json!({
            "number": 3, "state": "closed", "merged": true,
            "merged_at": "2026-11-25T13:40:14Z", "title": "Install AX",
            "head": { "sha": "abc123", "ref": "tenir/ax" },
        }),
    )
    .await;
    let status = host.change(&three()).await.unwrap();
    assert_eq!(status.state, State::Merged);
    assert_eq!(
        status.merged_at.map(|at| at.to_string()).as_deref(),
        Some("2026-11-25T13:40:14Z")
    );
}

#[tokio::test]
async fn merges_only_when_the_gate_passed() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let Some(host) = github(&server, &dir).await else {
        return;
    };
    pull_request(&server, "failure").await;
    Mock::given(method("PUT"))
        .and(path(format!("{REPO}/pulls/3/merge")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "sha": "def456", "merged": true })),
        )
        .expect(0)
        .mount(&server)
        .await;
    let error = host.merge(&three()).await.unwrap_err();
    assert!(
        matches!(error, Error::NotMergeable { number: 3, .. }),
        "{error}"
    );

    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let host = github(&server, &dir).await.unwrap();
    pull_request(&server, "success").await;
    Mock::given(method("PUT"))
        .and(path(format!("{REPO}/pulls/3/merge")))
        .and(body_partial_json(
            json!({ "sha": "abc123", "merge_method": "merge" }),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "sha": "def456", "merged": true })),
        )
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(host.merge(&three()).await.unwrap().0, "def456");
}

#[tokio::test]
async fn closes_a_change_without_a_merge() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let Some(host) = github(&server, &dir).await else {
        return;
    };
    Mock::given(method("PATCH"))
        .and(path(format!("{REPO}/pulls/3")))
        .and(header("authorization", "Bearer ghs_test"))
        .and(body_partial_json(json!({ "state": "closed" })))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "number": 3, "state": "closed" })),
        )
        .expect(1)
        .mount(&server)
        .await;
    host.close_change(&three()).await.unwrap();
}

#[tokio::test]
async fn opens_a_change_from_a_pushed_branch_comments_and_runs_the_gate() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let Some(host) = github(&server, &dir).await else {
        return;
    };
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/pulls")))
        .and(body_partial_json(
            json!({ "head": "tenir/ax", "base": "main", "title": "Install AX" }),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "number": 3 })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/issues/3/comments")))
        .and(body_partial_json(json!({ "body": "Waiting for ops." })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": 1 })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!(
            "{REPO}/actions/workflows/tenir-verify.yml/dispatches"
        )))
        .and(body_partial_json(
            json!({ "ref": "main", "inputs": { "pr": "3" } }),
        ))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let opened = host
        .open_change(NewChange {
            branch: "tenir/ax".into(),
            title: "Install AX".into(),
            body: "The build's AX step.".into(),
            files: BTreeMap::from([(
                "platform/lab/system/ax/server.yaml".to_owned(),
                Some(b"generated\n".to_vec()),
            )]),
        })
        .await
        .unwrap();
    assert_eq!(opened, three());
    let pushed = run(
        &dir.path().join("record.git"),
        &["show", "tenir/ax:platform/lab/system/ax/server.yaml"],
    )
    .unwrap();
    assert_eq!(pushed, "generated\n");
    host.comment(&opened, "Waiting for ops.").await.unwrap();
    host.run_gate(&opened).await.unwrap();
}

/// A push of what a pull request already holds, as a keeper that restarts
/// halfway through a draft makes it again, adds no commit: each one would
/// run the gate again.
#[tokio::test]
async fn a_push_that_changes_nothing_adds_no_commit() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let Some(host) = github(&server, &dir).await else {
        return;
    };
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/pulls")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "number": 3 })))
        .mount(&server)
        .await;
    let server_yaml = "platform/lab/system/ax/server.yaml".to_owned();
    let opened = host
        .open_change(NewChange {
            branch: "tenir/ax".into(),
            title: "Install AX".into(),
            body: String::new(),
            files: BTreeMap::from([(server_yaml.clone(), Some(b"generated\n".to_vec()))]),
        })
        .await
        .unwrap();
    let remote = dir.path().join("record.git");
    let head = || run(&remote, &["rev-parse", "refs/heads/tenir/ax"]).unwrap();
    let opened_at = head();

    host.push_to_change(
        &opened,
        BTreeMap::from([(server_yaml.clone(), Some(b"generated\n".to_vec()))]),
    )
    .await
    .unwrap();
    assert_eq!(head(), opened_at, "the file is as it was");
    host.push_to_change(
        &opened,
        BTreeMap::from([("platform/lab/system/ax/absent.yaml".to_owned(), None)]),
    )
    .await
    .unwrap();
    assert_eq!(head(), opened_at, "there was no file to delete");

    let more = BTreeMap::from([(server_yaml, Some(b"drafted\n".to_vec()))]);
    host.push_to_change(&opened, more.clone()).await.unwrap();
    let pushed_at = head();
    assert_ne!(pushed_at, opened_at, "a change is pushed");
    host.push_to_change(&opened, more).await.unwrap();
    assert_eq!(head(), pushed_at, "the same change again adds nothing");
}

/// The person behind the dummy token, as GitHub's `/user` names her.
async fn whoami(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/user"))
        .and(header("authorization", "Bearer person-token-dummy"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 4242, "login": "alice", "name": "Alice Example" })))
        .mount(server)
        .await;
}

/// Whom a commit in alice's name names: her, at her private address.
fn alice() -> serde_json::Value {
    json!({ "name": "Alice Example", "email": "4242+alice@users.noreply.github.com" })
}

#[tokio::test]
async fn builds_a_change_main_moved_past_again_on_main() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let Some(host) = github(&server, &dir).await else {
        return;
    };
    let (seed, bare) = (dir.path().join("seed"), dir.path().join("record.git"));
    let bare = bare.display().to_string();
    let write = |branch: &str, path: &str, text: &str| {
        run(&seed, &["checkout", "-q", branch]).unwrap();
        Workdir::open(&seed, identity())
            .commit(
                &BTreeMap::from([(path.to_owned(), Some(text.as_bytes().to_vec()))]),
                "A commit",
            )
            .unwrap();
        run(&seed, &["push", "-q", &bare, branch]).unwrap();
        Revision(
            run(&seed, &["rev-parse", "HEAD"])
                .unwrap()
                .trim()
                .to_owned(),
        )
    };
    run(&seed, &["branch", "tenir/ax", "main"]).unwrap();
    let old = write("tenir/ax", "platform/lab/system/ax/server.yaml", "old\n");
    let main = write("main", "charter/lab.yaml", "kind: Charter\nstate: held\n");
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/compare/main...{}", old.0)))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "ahead_by": 1, "behind_by": 1 })),
        )
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(format!("{REPO}/pulls/3")))
        .and(body_partial_json(
            json!({ "title": "Install AX again", "body": "On main's head." }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "number": 3 })))
        .expect(1)
        .mount(&server)
        .await;
    assert!(host.behind(&old).await.unwrap());

    let again = NewChange {
        branch: "tenir/ax".into(),
        title: "Install AX again".into(),
        body: "On main's head.".into(),
        files: BTreeMap::from([(
            "platform/lab/system/ax/server.yaml".to_owned(),
            Some(b"new\n".to_vec()),
        )]),
    };
    host.rebuild_change(&three(), &old, again.clone())
        .await
        .unwrap();
    let bare = std::path::Path::new(&bare);
    assert_eq!(
        run(bare, &["rev-parse", "tenir/ax^"]).unwrap().trim(),
        main.0,
        "one commit on main's head"
    );
    assert_eq!(
        run(
            bare,
            &["show", "tenir/ax:platform/lab/system/ax/server.yaml"]
        )
        .unwrap(),
        "new\n"
    );
    // A branch no longer at the head it was built from is not replaced.
    let mut other = again;
    other.files = BTreeMap::from([(
        "platform/lab/system/ax/other.yaml".to_owned(),
        Some(b"other\n".to_vec()),
    )]);
    let refused = host.rebuild_change(&three(), &old, other).await;
    assert!(matches!(refused, Err(Error::Git { .. })), "{refused:?}");
}

#[tokio::test]
async fn opens_a_pull_request_in_a_person_s_name_with_their_token() {
    let server = MockServer::start().await;
    whoami(&server).await;
    let token = || header("authorization", "Bearer person-token-dummy");
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/git/ref/heads/main")))
        .and(token())
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "object": { "sha": "abc123" } })),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/git/refs")))
        .and(token())
        .and(body_partial_json(
            json!({ "ref": "refs/heads/declare/growth/notes", "sha": "abc123" }),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    let file = "kind: Workload\n";
    Mock::given(method("PUT"))
        .and(path(format!(
            "{REPO}/contents/workloads/growth/notes/workload.yaml"
        )))
        .and(token())
        .and(body_partial_json(json!({
            "branch": "declare/growth/notes",
            "content": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, file),
            "author": alice(),
            "committer": alice(),
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/pulls")))
        .and(token())
        .and(body_partial_json(
            json!({ "head": "declare/growth/notes", "base": "main" }),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "number": 7, "html_url": "https://github.com/acme/record/pull/7" })))
        .expect(1)
        .mount(&server)
        .await;
    let change = NewChange {
        branch: "declare/growth/notes".into(),
        title: "Declare growth/notes".into(),
        body: "Declared with tenir declare.".into(),
        files: BTreeMap::from([(
            "workloads/growth/notes/workload.yaml".to_owned(),
            Some(file.as_bytes().to_vec()),
        )]),
    };
    let (opened, url) = tenir_githost::github::open_as_person(
        &server.uri(),
        "acme",
        "record",
        "person-token-dummy",
        &change,
    )
    .await
    .expect("the pull request");
    assert_eq!(opened.number, 7);
    assert_eq!(url, "https://github.com/acme/record/pull/7");
}

/// A token that is no person's, such as a workflow's, names nobody in its
/// commits: GitHub signs them as it does for that token.
#[tokio::test]
async fn a_token_that_is_no_person_s_leaves_its_commit_to_github() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "message": "Resource not accessible by integration" })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/git/ref/heads/main")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "object": { "sha": "abc123" } })),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/git/refs")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(format!("{REPO}/contents/charter/lab.yaml")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/pulls")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "number": 9, "html_url": "https://github.com/acme/record/pull/9" })))
        .mount(&server)
        .await;
    let change = NewChange {
        branch: "hold/avery".into(),
        title: "Hold lab".into(),
        body: String::new(),
        files: BTreeMap::from([(
            "charter/lab.yaml".to_owned(),
            Some(b"state: held\n".to_vec()),
        )]),
    };
    tenir_githost::github::open_as_person(
        &server.uri(),
        "acme",
        "record",
        "workflow-token",
        &change,
    )
    .await
    .unwrap();
    let requests = server.received_requests().await.unwrap();
    let put = requests
        .iter()
        .find(|r| r.method.as_str() == "PUT")
        .expect("the file's commit");
    let body: serde_json::Value = serde_json::from_slice(&put.body).unwrap();
    assert!(
        body.get("author").is_none() && body.get("committer").is_none(),
        "{body}"
    );
}

/// GitHub refuses a person's branch with this answer.
async fn refused_with(answer: ResponseTemplate) -> String {
    let server = MockServer::start().await;
    whoami(&server).await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/git/ref/heads/main")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "object": { "sha": "abc123" } })),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/git/refs")))
        .respond_with(answer)
        .expect(1)
        .mount(&server)
        .await;
    let change = NewChange {
        branch: "hold/avery/1".into(),
        title: "Hold lab".into(),
        body: String::new(),
        files: BTreeMap::from([(
            "charter/lab.yaml".to_owned(),
            Some(b"state: held\n".to_vec()),
        )]),
    };
    tenir_githost::github::open_as_person(
        &server.uri(),
        "acme",
        "record",
        "person-token-dummy",
        &change,
    )
    .await
    .expect_err("GitHub refused the branch")
    .to_string()
}

/// What a person reads when GitHub refuses their change: GitHub's status,
/// its message and the details it lists, not only the word "GitHub".
#[tokio::test]
async fn a_refusal_says_what_github_answered() {
    let forbidden = refused_with(ResponseTemplate::new(403).set_body_json(json!({
        "message": "Resource not accessible by integration",
        "documentation_url": "https://docs.github.com/rest/git/refs#create-a-reference",
        "status": "403" })))
    .await;
    assert_eq!(
        forbidden,
        "GitHub answered 403 Forbidden: Resource not accessible by integration"
    );
    let invalid = refused_with(ResponseTemplate::new(422).set_body_json(json!({
        "message": "Validation Failed",
        "errors": [{ "resource": "Reference", "code": "custom",
                     "message": "Reference name is not valid" }],
        "documentation_url": "https://docs.github.com/rest/git/refs#create-a-reference" })))
    .await;
    assert_eq!(
        invalid,
        "GitHub answered 422 Unprocessable Entity: Validation Failed; Reference name is not valid"
    );
}

#[tokio::test]
async fn a_person_s_change_updates_and_deletes_files_by_their_sha() {
    let server = MockServer::start().await;
    whoami(&server).await;
    let token = || header("authorization", "Bearer person-token-dummy");
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/git/ref/heads/main")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "object": { "sha": "abc123" } })),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/git/refs")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .mount(&server)
        .await;
    for (file, sha) in [
        ("charter/lab.yaml", "sha-charter"),
        ("workloads/growth/notes/workload.yaml", "sha-notes"),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("{REPO}/contents/{file}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "sha": sha })))
            .mount(&server)
            .await;
    }
    Mock::given(method("PUT"))
        .and(path(format!("{REPO}/contents/charter/lab.yaml")))
        .and(token())
        .and(body_partial_json(
            json!({ "branch": "hold/avery", "sha": "sha-charter", "author": alice(), "committer": alice() }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!(
            "{REPO}/contents/workloads/growth/notes/workload.yaml"
        )))
        .and(token())
        .and(body_partial_json(
            json!({ "branch": "hold/avery", "sha": "sha-notes", "author": alice(), "committer": alice() }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/pulls")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "number": 8, "html_url": "https://github.com/acme/record/pull/8" })))
        .mount(&server)
        .await;
    let change = tenir_githost::NewChange {
        branch: "hold/avery".into(),
        title: "Hold lab".into(),
        body: String::new(),
        files: [
            (
                "charter/lab.yaml".to_owned(),
                Some(b"state: held\n".to_vec()),
            ),
            ("workloads/growth/notes/workload.yaml".to_owned(), None),
        ]
        .into(),
    };
    let (opened, _) = tenir_githost::github::open_as_person(
        &server.uri(),
        "acme",
        "record",
        "person-token-dummy",
        &change,
    )
    .await
    .unwrap();
    assert_eq!(opened.number, 8);
}

/// A check named `tenir/verify` that another app posted, such as a workflow
/// job of that name in a pushed branch, is not the gate's.
#[tokio::test]
async fn a_check_of_the_gate_s_name_from_another_app_leaves_the_gate_pending() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let host = github(&server, &dir)
        .await
        .expect("openssl makes the app's key");
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls/3")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 3, "state": "open", "merged": false, "title": "Install AX",
            "user": { "login": "tenir[bot]" },
            "head": { "sha": "abc123", "ref": "tenir/ax" },
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/commits/abc123/check-runs")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": 1,
            "check_runs": [{ "status": "completed", "conclusion": "success",
                "app": { "id": 15368, "slug": "github-actions" },
                "output": { "title": "every change is allowed" } }],
        })))
        .mount(&server)
        .await;
    for (route, body) in [("reviews", json!([])), ("files", json!([]))] {
        Mock::given(method("GET"))
            .and(path(format!("{REPO}/pulls/3/{route}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
    }
    assert_eq!(host.change(&three()).await.unwrap().gate, Gate::Pending);
}

/// The declaration's pull request on the fake GitHub: number 7, from
/// `declare/growth/notes`, opened by alice, holding the workload's file,
/// with the gate's check as given. Number 6, someone else's pull request on
/// the same file, is listed first.
async fn declarations(server: &MockServer, check_runs: serde_json::Value) {
    whoami(server).await;
    // Main has not moved past the declaration.
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/compare/main...draft123")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "behind_by": 0, "base_commit": { "sha": "a".repeat(40) } })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls")))
        .and(header("authorization", "Bearer person-token-dummy"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "number": 6, "node_id": "PR_six", "state": "open",
              "head": { "sha": "sneaky6", "ref": "notes-by-mallory" }, "user": { "login": "mallory" } },
            { "number": 7, "node_id": "PR_seven", "state": "open",
              "head": { "sha": "draft123", "ref": "declare/growth/notes",
                        "repo": { "id": 1, "full_name": "acme/record" } },
              "base": { "repo": { "id": 1, "full_name": "acme/record" } },
              "user": { "login": "alice" } },
        ])))
        .mount(server)
        .await;
    // No card from Tenir yet: nothing to commit.
    for number in [6, 7] {
        Mock::given(method("GET"))
            .and(path(format!("{REPO}/issues/{number}/comments")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(server)
            .await;
    }
    for number in [6, 7] {
        Mock::given(method("GET"))
            .and(path(format!("{REPO}/pulls/{number}/files")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "filename": "workloads/growth/notes/workload.yaml" }])))
            .mount(server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/commits/draft123/check-runs")))
        .and(query_param("check_name", "tenir/verify"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "check_runs": check_runs })))
        .mount(server)
        .await;
    // alice approves her own pull request: GitHub refuses, which is fine.
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/pulls/7/reviews")))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({
            "message": "Unprocessable Entity",
            "errors": ["Can not approve your own pull request"] })))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/pulls/6/reviews")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(0)
        .named("approving pull request #6")
        .mount(server)
        .await;
    no_merge(server, "PR_six", "merging pull request #6").await;
}

/// GitHub's GraphQL answer to a merge that went through.
fn merged(number: u64) -> serde_json::Value {
    json!({ "data": { "mergePullRequest": { "pullRequest": { "number": number } } } })
}

/// That pull request `id` is not merged.
async fn no_merge(server: &MockServer, id: &str, named: &str) {
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_partial_json(json!({ "variables": { "id": id } })))
        .respond_with(ResponseTemplate::new(200).set_body_json(merged(0)))
        .expect(0)
        .named(named)
        .mount(server)
        .await;
}

fn notes(check_app: Option<u64>) -> tenir_githost::github::Acceptance<'static> {
    static ALICE: std::sync::LazyLock<Vec<String>> =
        std::sync::LazyLock::new(|| vec!["alice".to_owned(), "bob".to_owned()]);
    tenir_githost::github::Acceptance {
        path: "workloads/growth/notes/workload.yaml",
        bot: "tenir-dev[bot]",
        branch: "declare/growth/notes",
        number: None,
        authors: &ALICE,
        check: "tenir/verify",
        check_app,
        card_holds: &no_check,
    }
}

/// The check of a card where a test expects none: main moved in nothing
/// but the charter, or not at all.
fn no_check(
    _: &tenir_githost::drafted::CardOnMain<'_>,
) -> Result<(), tenir_githost::drafted::NotSaid> {
    Err(tenir_githost::drafted::NotSaid::Differs(
        "no check in this test".into(),
    ))
}

async fn accept(
    server: &MockServer,
    acceptance: &tenir_githost::github::Acceptance<'_>,
) -> Result<u64, Error> {
    tenir_githost::github::accept_as_person(
        &server.uri(),
        "acme",
        "record",
        "person-token-dummy",
        acceptance,
    )
    .await
}

#[tokio::test]
async fn accepts_a_person_s_own_declaration_once_the_gate_passed() {
    let server = MockServer::start().await;
    declarations(
        &server,
        json!([{ "status": "completed", "conclusion": "success",
            "app": { "id": 424242, "slug": "tenir-verify" } }]),
    )
    .await;
    // A merge commit, at alice's private address, of the head the gate
    // passed and no other.
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(header("authorization", "Bearer person-token-dummy"))
        .and(body_partial_json(json!({ "variables": {
            "id": "PR_seven", "method": "MERGE", "head": "draft123",
            "email": "4242+alice@users.noreply.github.com" } })))
        .respond_with(ResponseTemplate::new(200).set_body_json(merged(7)))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(accept(&server, &notes(Some(424242))).await.unwrap(), 7);
}

/// `tenir accept` merges the declaration's own pull request and nothing
/// else, and only once the gate's app has passed it.
#[tokio::test]
async fn accept_leaves_another_pull_request_on_the_file_and_a_failed_gate() {
    let server = MockServer::start().await;
    declarations(
        &server,
        json!([
            { "status": "completed", "conclusion": "success",
              "app": { "id": 15368, "slug": "github-actions" } },
            { "status": "completed", "conclusion": "failure",
              "app": { "id": 424242, "slug": "tenir-verify" },
              "output": { "title": "reach is beyond the team's share" } }]),
    )
    .await;
    no_merge(&server, "PR_seven", "merging pull request #7").await;
    let error = accept(&server, &notes(Some(424242))).await.unwrap_err();
    assert!(
        matches!(&error, Error::NotMergeable { number: 7, why } if why.contains("beyond the team's share")),
        "{error}"
    );
}

/// With no check from the gate's app, nothing merges. The app's id comes
/// from the record repository's variable when the person does not name it.
#[tokio::test]
async fn accept_waits_while_the_gate_s_check_is_missing() {
    let server = MockServer::start().await;
    declarations(&server, json!([])).await;
    Mock::given(method("GET"))
        .and(path(format!(
            "{REPO}/actions/variables/TENIR_VERIFY_APP_ID"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "TENIR_VERIFY_APP_ID", "value": "424242" })))
        .expect(1)
        .mount(&server)
        .await;
    no_merge(&server, "PR_seven", "merging pull request #7").await;
    let error = accept(&server, &notes(None)).await.unwrap_err();
    assert!(
        matches!(&error, Error::Waits { number: 7, why } if why.contains("waits on the gate")),
        "{error}"
    );
}

/// A pull request on the declaration's branch that someone outside the
/// team opened is not accepted.
#[tokio::test]
async fn accept_refuses_a_declaration_branch_opened_outside_the_team() {
    let server = MockServer::start().await;
    declarations(&server, json!([])).await;
    let mut acceptance = notes(Some(424242));
    acceptance.authors = &[];
    let error = accept(&server, &acceptance).await.unwrap_err();
    assert!(
        error.to_string().contains("not on the workload's team"),
        "{error}"
    );
}

/// Tenir's card on a declaration, as the charter's bot posted it, with its
/// draft of the workload's file and of one scenario.
fn card(author: &str, edited: bool) -> serde_json::Value {
    card_saying(author, edited, "goal: Say it\n")
}

/// A card as [`card`] makes it, whose scenario is `goal`.
fn card_saying(author: &str, edited: bool, goal: &str) -> serde_json::Value {
    let draft = tenir_githost::drafted::Draft {
        on: Revision("a".repeat(40)),
        files: [
            (
                "workloads/growth/notes/workload.yaml".to_owned(),
                b"kind: Workload\nteam: growth\n# drafted\n".to_vec(),
            ),
            (
                "workloads/growth/notes/scenarios/says/scenario.yaml".to_owned(),
                goal.as_bytes().to_vec(),
            ),
        ]
        .into(),
    };
    let body = format!("The card.\n\n{}", draft.section().unwrap());
    let at = "2026-11-21T09:00:00Z";
    json!({ "user": { "login": author }, "body": body, "created_at": at,
        "updated_at": if edited { "2026-11-21T10:00:00Z" } else { at } })
}

/// The workload's file as alice declared it, at the head Tenir drafted from
/// and at the pull request's head.
async fn declared(server: &MockServer) {
    use base64::Engine as _;
    let file = base64::engine::general_purpose::STANDARD.encode("kind: Workload\nteam: growth\n");
    for at in ["a".repeat(40), "draft123".to_owned()] {
        Mock::given(method("GET"))
            .and(path(format!(
                "{REPO}/contents/workloads/growth/notes/workload.yaml"
            )))
            .and(query_param("ref", at.as_str()))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "content": file, "sha": "declared-blob" })),
            )
            .mount(server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(format!(
            "{REPO}/contents/workloads/growth/notes/scenarios/says/scenario.yaml"
        )))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({ "message": "Not Found" })))
        .mount(server)
        .await;
}

/// What becomes of the branch of #7 once Tenir's draft is committed.
#[derive(Clone, Copy, PartialEq)]
enum Then {
    /// It moves to the commit.
    Lands,
    /// It moves, and the pull request only after GitHub showed the old head
    /// twice, with failed reads in between.
    LandsSlowly,
    /// It moves, and GitHub's answer to it is lost.
    LandsUnsaid,
    /// Somebody pushed before the commit was made.
    PushedBefore,
    /// Somebody pushed as it was about to move.
    PushedMeanwhile,
    /// GitHub fails, and the branch stays where it is.
    Fails,
    /// GitHub fails from then on.
    Gone,
}

/// What #7's branch is at.
#[derive(Clone)]
struct Branch(std::sync::Arc<std::sync::Mutex<&'static str>>, Then);

/// What a read of #7 meets, one after another, once its branch moved slowly:
/// the old head, one failure with each of the client's own tries, and the old
/// head again.
const SLOWLY: [&str; 6] = ["slow", "bad 1", "bad 2", "bad 3", "bad 4", "slow again"];

impl wiremock::Respond for Branch {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let mut head = self.0.lock().unwrap();
        let bad = || ResponseTemplate::new(502).set_body_string("<html>Bad Gateway</html>");
        if request.method.as_str() == "GET" {
            let shown = *head;
            if let Some(at) = SLOWLY.iter().position(|step| *step == shown) {
                *head = SLOWLY.get(at + 1).copied().unwrap_or("accepted1");
            }
            let shown = match shown {
                shown if shown.is_empty() || shown.starts_with("bad") => return bad(),
                shown if shown.starts_with("slow") => "draft123",
                shown => shown,
            };
            return ResponseTemplate::new(200)
                .set_body_json(json!({ "number": 7, "state": "open", "head": { "sha": shown } }));
        }
        match self.1 {
            Then::Lands => {
                *head = "accepted1";
                ResponseTemplate::new(200).set_body_json(json!({}))
            }
            Then::LandsSlowly => {
                *head = SLOWLY[0];
                ResponseTemplate::new(200).set_body_json(json!({}))
            }
            Then::LandsUnsaid => {
                *head = "accepted1";
                bad()
            }
            Then::PushedBefore | Then::PushedMeanwhile => {
                *head = "pushed1";
                ResponseTemplate::new(422)
                    .set_body_json(json!({ "message": "Update is not a fast forward" }))
            }
            Then::Fails => bad(),
            Then::Gone => {
                *head = "";
                bad()
            }
        }
    }
}

/// GitHub takes `files` as one commit, `accepted1`, in alice's name on the
/// head `draft123` and nothing else, and moves the branch only on from there.
async fn takes_a_draft(server: &MockServer, files: &[(&str, &str)], then: Then) {
    let token = || header("authorization", "Bearer person-token-dummy");
    let made = |sha: &str| ResponseTemplate::new(201).set_body_json(json!({ "sha": sha }));
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/git/commits/draft123")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "tree": { "sha": "tree-of-head" } })),
        )
        .mount(server)
        .await;
    let tree: Vec<_> = files
        .iter()
        .map(|(path, text)| {
            json!({ "path": path, "mode": "100644", "type": "blob", "content": text })
        })
        .collect();
    let mut tree = tree;
    tree.sort_by_key(|file| file["path"].as_str().map(str::to_owned));
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/git/trees")))
        .and(token())
        .and(wiremock::matchers::body_json(
            json!({ "base_tree": "tree-of-head", "tree": tree }),
        ))
        .respond_with(made("tree-of-draft"))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/git/commits")))
        .and(token())
        .and(wiremock::matchers::body_json(json!({
            "message": "Tenir's draft of workloads/growth/notes, accepted with tenir accept",
            "tree": "tree-of-draft", "parents": ["draft123"],
            "author": alice(), "committer": alice() })))
        .respond_with(made("accepted1"))
        .expect(1)
        .mount(server)
        .await;
    let head = if then == Then::PushedBefore {
        "pushed1"
    } else {
        "draft123"
    };
    let branch = Branch(std::sync::Arc::new(std::sync::Mutex::new(head)), then);
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls/7")))
        .respond_with(branch.clone())
        .with_priority(1)
        .mount(server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(format!("{REPO}/git/refs/heads/declare/growth/notes")))
        .and(token())
        .and(wiremock::matchers::body_json(
            json!({ "sha": "accepted1", "force": false }),
        ))
        .respond_with(branch)
        // What fails is asked for again.
        .expect(if then == Then::PushedBefore {
            0..=0
        } else {
            1..=4
        })
        .named("moving the branch")
        .mount(server)
        .await;
}

/// No draft is committed.
async fn no_commit(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/git/commits")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "sha": "x" })))
        .expect(0)
        .named("committing a draft")
        .mount(server)
        .await;
}

/// The draft is committed on the head that was read and checked, or not at
/// all: a push in between stops `tenir accept`, for a task too.
#[tokio::test]
async fn accept_commits_the_draft_only_on_the_head_that_it_read() {
    let files = [
        (NOTES, "kind: Workload\nteam: growth\n# drafted\n"),
        (SAYS, "goal: Say it\n"),
    ];
    for then in [
        Then::PushedBefore,
        Then::PushedMeanwhile,
        Then::LandsUnsaid,
        Then::Fails,
        Then::Gone,
    ] {
        let server = MockServer::start().await;
        declarations(&server, json!([])).await;
        declared(&server).await;
        let comments = json!([card("tenir-dev[bot]", false)]);
        Mock::given(method("GET"))
            .and(path(format!("{REPO}/issues/7/comments")))
            .respond_with(ResponseTemplate::new(200).set_body_json(comments))
            .with_priority(1)
            .mount(&server)
            .await;
        takes_a_draft(&server, &files, then).await;
        Mock::given(method("GET"))
            .and(path(format!("{REPO}/commits/accepted1/check-runs")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "check_runs": [] })))
            .mount(&server)
            .await;
        no_merge(&server, "PR_seven", "merging pull request #7").await;
        let said = accept(&server, &notes(Some(424242))).await.unwrap_err();
        let words = match then {
            Then::Lands | Then::LandsSlowly => unreachable!(),
            Then::PushedBefore | Then::PushedMeanwhile => {
                "pull request #7 changed while it was being accepted, so nothing is merged: read what changed there and what Tenir says of it now, then accept again"
            }
            // It landed all the same.
            Then::LandsUnsaid => {
                "pull request #7 is not merged yet: Tenir's draft is committed to it in your name, it is approved, and waits on the gate: run tenir accept again once the gate has passed"
            }
            Then::Fails => {
                "GitHub answered 502 Bad Gateway. Nothing is committed, approved or merged: accept again, and it goes on from there"
            }
            Then::Gone => {
                "GitHub answered 502 Bad Gateway, so whether Tenir's draft is committed to pull request #7 is not known: accept again, and it goes on from there"
            }
        };
        assert_eq!(said.to_string(), words);
    }
}

/// The approval names the head that was read. Where somebody pushed since,
/// GitHub refuses it or keeps it on that commit, and `tenir accept` stops.
#[tokio::test]
async fn accept_approves_only_the_head_that_it_read() {
    for answer in [
        ResponseTemplate::new(422).set_body_json(json!({ "message": "Unprocessable Entity",
            "errors": ["Commit is not part of the pull request"] })),
        ResponseTemplate::new(200).set_body_json(json!({ "commit_id": "draft123" })),
    ] {
        let server = MockServer::start().await;
        let passed = json!([{ "status": "completed", "conclusion": "success",
            "app": { "id": 424242, "slug": "tenir-verify" } }]);
        declarations(&server, passed).await;
        Mock::given(method("POST"))
            .and(path(format!("{REPO}/pulls/7/reviews")))
            .and(body_partial_json(
                json!({ "commit_id": "draft123", "event": "APPROVE" }),
            ))
            .respond_with(answer)
            .with_priority(1)
            .expect(1)
            .named("approving the head that was read")
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{REPO}/pulls/7")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "number": 7, "state": "open", "head": { "sha": "pushed1" } })))
            .mount(&server)
            .await;
        no_merge(&server, "PR_seven", "merging pull request #7").await;
        let said = accept(&server, &notes(Some(424242))).await.unwrap_err();
        assert!(
            said.to_string()
                .starts_with("pull request #7 changed while it was being accepted"),
            "{said}"
        );
    }
}

/// A card of another workload says nothing of this one: nothing is committed
/// nor approved on it, where the folder of a carded task got another name and
/// where the pull request holds two tasks.
#[tokio::test]
async fn accept_takes_no_card_of_another_workload() {
    let (new, other) = (
        "workloads/growth/notes/workload.yaml",
        "workloads/growth/memo/workload.yaml",
    );
    let file = "kind: Workload\nteam: growth\ntype: task\n";
    for changed in [
        json!([{ "filename": new, "previous_filename": other, "status": "renamed" }]),
        json!([{ "filename": other }, { "filename": new }]),
    ] {
        let server = MockServer::start().await;
        declarations(&server, json!([])).await;
        declared(&server).await;
        let draft = tenir_githost::drafted::Draft {
            on: Revision("a".repeat(40)),
            files: [(other.to_owned(), file.into())].into(),
        };
        let body = format!("The card.\n\n{}", draft.section().unwrap());
        let card = comment(1, "tenir-dev[bot]", &body, false);
        for (at, answer) in [
            ("/issues/7/comments", json!([card])),
            ("/pulls/7/files", changed),
        ] {
            Mock::given(method("GET"))
                .and(path(format!("{REPO}{at}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(answer))
                .with_priority(1)
                .mount(&server)
                .await;
        }
        no_commit(&server).await;
        Mock::given(method("POST"))
            .and(path(format!("{REPO}/pulls/7/reviews")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .with_priority(1)
            .expect(0)
            .named("approving pull request #7")
            .mount(&server)
            .await;
        let said = accept(&server, &notes(Some(424242))).await.unwrap_err();
        assert_eq!(
            said.to_string(),
            "Tenir's card on pull request #7 is of another workload, not of `growth/notes` with the folder and the type that it has now, and nothing is accepted on it. Tenir posts a card for one workload of a pull request: wait for the one of this, read it, then accept again, or give this one a pull request of its own"
        );
    }
}

/// `tenir accept` commits Tenir's draft, in alice's name, onto her own
/// pull request, from the latest card that the charter's bot wrote and
/// nobody edited; then the new head waits on the gate.
#[tokio::test]
async fn accept_commits_tenir_s_draft_in_the_person_s_name() {
    let server = MockServer::start().await;
    declarations(&server, json!([])).await;
    declared(&server).await;
    // After Tenir's card, a newer card of Tenir's that someone edited to
    // hold another draft, and Mallory's comment with a draft of her own.
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/issues/7/comments")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            card("tenir-dev[bot]", false),
            card_saying("tenir-dev[bot]", true, "goal: Say what mallory says\n"),
            card("mallory", false)
        ])))
        .with_priority(1)
        .mount(&server)
        .await;
    let files = [
        (NOTES, "kind: Workload\nteam: growth\n# drafted\n"),
        (SAYS, "goal: Say it\n"),
    ];
    takes_a_draft(&server, &files, Then::Lands).await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/commits/accepted1/check-runs")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "check_runs": [] })))
        .expect(1)
        .mount(&server)
        .await;
    no_merge(&server, "PR_seven", "merging pull request #7").await;
    let error = accept(&server, &notes(Some(424242))).await.unwrap_err();
    assert!(
        matches!(&error, Error::Waits { number: 7, why }
            if why.starts_with("Tenir's draft is committed to it in your name") && why.contains("waits on the gate")),
        "{error}"
    );
}

/// What is accepted is what Tenir's card tried: a workload file that alice
/// changed after the card to name another image is hers, and `tenir accept`
/// on GitHub commits nothing over it and merges nothing: it stops, and says
/// that Tenir posts a new card for the image at the head.
#[tokio::test]
async fn accept_stops_when_the_image_at_the_head_is_not_the_card_s() {
    use base64::Engine as _;
    let server = MockServer::start().await;
    declarations(&server, json!([])).await;
    declared(&server).await;
    let file = |digest: char| {
        format!(
            "kind: Workload\nversion: v1alpha1\ntype: agent\nteam: growth\nimage: ghcr.io/acme/agents/notes@sha256:{}\nserve:\n  per: session\n  ready: /healthz\n",
            digest.to_string().repeat(64)
        )
    };
    let draft = tenir_githost::drafted::Draft {
        on: Revision("a".repeat(40)),
        files: [(
            "workloads/growth/notes/workload.yaml".to_owned(),
            file('1').into_bytes(),
        )]
        .into(),
    };
    let at = "2026-11-21T09:00:00Z";
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/issues/7/comments")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "user": { "login": "tenir-dev[bot]" },
            "body": format!("The card.\n\n{}", draft.section().unwrap()),
            "created_at": at, "updated_at": at }])))
        .with_priority(1)
        .mount(&server)
        .await;
    // Alice's file at the head names another image than the card's draft.
    Mock::given(method("GET"))
        .and(path(format!(
            "{REPO}/contents/workloads/growth/notes/workload.yaml"
        )))
        .and(query_param("ref", "draft123"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "content": base64::engine::general_purpose::STANDARD.encode(file('2')),
            "sha": "alices-blob" })))
        .with_priority(1)
        .mount(&server)
        .await;
    no_commit(&server).await;
    no_merge(&server, "PR_seven", "merging pull request #7").await;
    let error = accept(&server, &notes(Some(424242)))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(&format!(
            "names the image ghcr.io/acme/agents/notes@sha256:{}",
            "2".repeat(64)
        )),
        "{error}"
    );
    assert!(
        error.contains("Tenir posts a new card for the image at the head"),
        "{error}"
    );
}

const NOTES: &str = "workloads/growth/notes/workload.yaml";
const SAYS: &str = "workloads/growth/notes/scenarios/says/scenario.yaml";
const HELPER: &str = "workloads/growth/helper/workload.yaml";
const TASK: &str =
    "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/helper:1.0\n";

/// A model's file whose longest prompt has so many tokens.
fn model(prompt: u32) -> String {
    format!(
        "kind: Workload\nversion: v1alpha1\ntype: model\nteam: growth\nmodel:\n  source: hf://x/y\nserve:\n  callers: [growth/triage]\ntraffic:\n  chat:\n    shape: {{ prompt: {prompt}, output: 300 }}\n    slo: {{ ttft: 1s, tpot: 50ms, goodput: 99% }}\n"
    )
}

fn scenario(says: &str) -> String {
    format!(
        "kind: Scenario\nversion: v1alpha1\nmessages:\n  - {{ role: user, content: \"{says}\" }}\ncheck: {{ output: \"(?i)token\" }}\n"
    )
}

/// A comment of `by`, edited since or not.
fn comment(id: u64, by: &str, body: &str, edited: bool) -> serde_json::Value {
    let at = "2026-11-21T09:00:00Z";
    json!({ "id": id, "user": { "login": by }, "body": body, "created_at": at,
        "updated_at": if edited { "2026-11-21T10:00:00Z" } else { at } })
}

/// Tenir's card of `file`, made from the head `aaaa…`.
fn model_card(id: u64, file: &str) -> serde_json::Value {
    let draft = tenir_githost::drafted::Draft {
        on: Revision("a".repeat(40)),
        files: [(NOTES.to_owned(), file.as_bytes().to_vec())].into(),
    };
    let body = format!("The card.\n\n{}", draft.section().unwrap());
    comment(id, "tenir-dev[bot]", &body, false)
}

/// alice's pull request #7 with a model, whose gate has passed.
struct Declares {
    /// The comments as `tenir accept` first reads them, and then again.
    comments: serde_json::Value,
    again: Option<serde_json::Value>,
    /// The files that it changes, as GitHub lists them.
    changed: Vec<serde_json::Value>,
    /// What each revision holds.
    draft_on: Vec<(&'static str, String)>,
    head: Vec<(&'static str, String)>,
    main: Vec<(&'static str, String)>,
    /// The head as it is read right before the merge.
    head_then: &'static str,
}

impl Declares {
    /// With `comments`, the file that the card drafted, and one scenario.
    fn new(comments: serde_json::Value) -> Self {
        let files = |prompt| vec![(NOTES, model(prompt)), (SAYS, scenario("Reset it"))];
        Self {
            comments,
            again: None,
            changed: vec![json!({ "filename": NOTES }), json!({ "filename": SAYS })],
            draft_on: files(1000),
            head: files(2000),
            main: Vec::new(),
            head_then: "draft123",
        }
    }

    async fn mount(&self, server: &MockServer) {
        use base64::Engine as _;
        declarations(
            server,
            json!([{ "status": "completed", "conclusion": "success",
                "app": { "id": 424242, "slug": "tenir-verify" } }]),
        )
        .await;
        let comments = |comments: &serde_json::Value| {
            Mock::given(method("GET"))
                .and(path(format!("{REPO}/issues/7/comments")))
                .respond_with(ResponseTemplate::new(200).set_body_json(comments))
        };
        if let Some(again) = &self.again {
            let first = comments(&self.comments).with_priority(1);
            first.up_to_n_times(1).mount(server).await;
            comments(again).with_priority(2).mount(server).await;
        } else {
            let all = comments(&self.comments).with_priority(1);
            all.mount(server).await;
        }
        // In pages of a hundred.
        for (n, page) in self.changed.chunks(100).enumerate() {
            Mock::given(method("GET"))
                .and(path(format!("{REPO}/pulls/7/files")))
                .and(query_param("page", (n + 1).to_string()))
                .respond_with(ResponseTemplate::new(200).set_body_json(page))
                .with_priority(1)
                .mount(server)
                .await;
        }
        // At the approval, and then before the merge.
        for (head, times) in [("draft123", 1), (self.head_then, u64::MAX)] {
            Mock::given(method("GET"))
                .and(path(format!("{REPO}/pulls/7")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "number": 7, "state": "open", "head": { "sha": head } })))
                .up_to_n_times(times)
                .mount(server)
                .await;
        }
        for (at, files) in [
            ("a".repeat(40), &self.draft_on),
            ("draft123".to_owned(), &self.head),
            ("main".to_owned(), &self.main),
        ] {
            let tree: Vec<_> = files
                .iter()
                .map(|(path, text)| json!({ "path": path, "type": "blob", "size": text.len() }))
                .collect();
            Mock::given(method("GET"))
                .and(path(format!("{REPO}/git/trees/{at}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "tree": tree })))
                .mount(server)
                .await;
            for (file, text) in files {
                Mock::given(method("GET"))
                    .and(path(format!("{REPO}/contents/{file}")))
                    .and(query_param("ref", at.as_str()))
                    .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                        "content": base64::engine::general_purpose::STANDARD.encode(text),
                        "sha": "blob" })))
                    .mount(server)
                    .await;
            }
        }
        no_commit(server).await;
    }

    async fn is_accepted(&self) {
        let server = MockServer::start().await;
        self.mount(&server).await;
        merge_at(&server, "draft123").await;
        assert_eq!(accept(&server, &notes(Some(424242))).await.unwrap(), 7);
        let said = std::sync::Mutex::new(Vec::new());
        let server = MockServer::start().await;
        self.mount(&server).await;
        merge_at(&server, "draft123").await;
        accept_waiting(&server, &said, std::time::Duration::from_secs(5))
            .await
            .unwrap();
    }

    /// It commits nothing and merges nothing, though the gate has passed,
    /// whether or not it waits for the gate, and says `why`.
    async fn is_refused(&self, why: &str) {
        for waits in [false, true] {
            let server = MockServer::start().await;
            self.mount(&server).await;
            no_merge(&server, "PR_seven", "merging pull request #7").await;
            let refused = if waits {
                let said = std::sync::Mutex::new(Vec::new());
                accept_waiting(&server, &said, std::time::Duration::from_secs(5))
                    .await
                    .unwrap_err()
            } else {
                accept(&server, &notes(Some(424242))).await.unwrap_err()
            };
            assert!(refused.to_string().contains(why), "{refused}");
        }
    }
}

const TENIR: &str = "tenir-dev[bot]";
const CANNOT: &str = "It does not fit.\n\n<!-- tenir:model cannot -->";

/// A model is accepted only on Tenir's newest answer, which is a card that
/// nobody edited.
#[tokio::test]
async fn accept_takes_a_model_only_on_the_newest_answer() {
    let card = model_card(1, &model(2000));
    Declares::new(json!([card])).is_accepted().await;
    // What anyone else says of it stops nothing.
    Declares::new(json!([card, comment(2, "mallory", CANNOT, false)]))
        .is_accepted()
        .await;

    let asks = "Only your team can say the rest.\n\n<!-- tenir:model asks traffic -->";
    let not_a_card = "Tenir's newest answer on pull request #7 is not a card";
    for answer in [CANNOT, asks] {
        let answer = comment(2, TENIR, answer, false);
        let after = Declares::new(json!([card, answer]));
        after.is_refused(not_a_card).await;
        Declares::new(json!([answer])).is_refused(not_a_card).await;
    }
    Declares::new(json!([]))
        .is_refused("Tenir has posted no card on pull request #7 yet")
        .await;

    // Whatever somebody made of the refusal after the card, its marks too.
    let edited = "Tenir's newest answer on pull request #7 was edited after Tenir posted it";
    for body in [CANNOT, "All fine."] {
        Declares::new(json!([card, comment(2, TENIR, body, true)]))
            .is_refused(edited)
            .await;
    }
    let mut touched = card.clone();
    touched["updated_at"] = json!("2026-11-21T10:00:00Z");
    Declares::new(json!([touched])).is_refused(edited).await;
    // An older one that was edited says nothing of the card after it.
    let after = model_card(2, &model(2000));
    Declares::new(json!([comment(1, TENIR, CANNOT, true), after]))
        .is_accepted()
        .await;

    // A card whose draft cannot be read back holds nothing to accept.
    let none = "The card.\n\n<!-- tenir:declaration drafted -->\n";
    Declares::new(json!([comment(1, TENIR, none, false)]))
        .is_refused("Tenir's card on pull request #7 holds no draft that can be read back")
        .await;
}

/// The card is of every file in the model's folder.
#[tokio::test]
async fn accept_takes_a_model_only_with_the_files_of_its_card() {
    let declares = || Declares::new(json!([model_card(1, &model(2000))]));
    let changed = |path: &str| format!("{path} changed after the card. Wait for Tenir's answer");

    let mut other = declares();
    other.head[0].1 = model(300_000);
    other.is_refused(&changed(NOTES)).await;
    let mut other = declares();
    other.head[1].1 = scenario("Something else");
    other.is_refused(&changed(SAYS)).await;
    let mut added = declares();
    added.draft_on.pop();
    added.is_refused(&changed(SAYS)).await;
    let mut removed = declares();
    removed.head.pop();
    removed.is_refused(&changed(SAYS)).await;

    // One that cannot be read promises no answer.
    let mut broken = declares();
    broken.head[0].1 = model(2000).replace("prompt: 2000", "prompt: many");
    broken
        .is_refused("a file on pull request #7 does not read: workloads/growth/notes/workload.yaml: traffic.chat.shape.prompt:")
        .await;
    // By its line `type: model`, or by what Tenir said of it before.
    for text in ["type: model\n: [\n", "type model\n: [\n"] {
        broken.head[0].1 = text.to_owned();
        broken
            .is_refused("Tenir makes none while one does not read: mend it in the pull request")
            .await;
    }
}

/// A model comes alone, whichever workload is named and whatever Tenir said
/// of it.
#[tokio::test]
async fn accept_takes_a_model_only_by_itself() {
    let card = json!([model_card(1, &model(2000))]);
    let words = "pull request #7 changes `growth/notes` and `growth/helper`, and a model is answered and accepted by itself, on a card of its own: give each of them its own pull request";
    let beside = |text: &str| {
        let mut two = Declares::new(card.clone());
        two.head.push((HELPER, text.to_owned()));
        two.changed.push(json!({ "filename": HELPER }));
        two
    };
    beside(TASK).is_refused(words).await;
    // The model is the other one.
    let mut two = beside(&model(2000));
    two.head[0].1 = TASK.to_owned();
    let words = "pull request #7 changes `growth/helper` and `growth/notes`, and a model";
    two.is_refused(words).await;
    // It is taken out, or it moved out of its folder.
    let mut gone = Declares::new(json!([]));
    gone.head[0].1 = TASK.to_owned();
    gone.main = vec![(HELPER, model(2000))];
    gone.changed.push(json!({ "filename": HELPER }));
    gone.is_refused(words).await;
    gone.changed.pop();
    gone.changed[0] = json!({ "filename": NOTES, "previous_filename": HELPER });
    gone.is_refused(words).await;
    // It is on the second page of what the pull request changes.
    let mut far = beside(&model(2000));
    far.head[0].1 = TASK.to_owned();
    let docs = (0..150).map(|n| json!({ "filename": format!("docs/{n}.md") }));
    far.changed.splice(1..1, docs);
    far.is_refused(words).await;

    // GitHub lists no more than three thousand of them.
    let docs = (0..2999).map(|n| json!({ "filename": format!("docs/{n}.md") }));
    let mut many = Declares::new(card.clone());
    many.changed.splice(1.., docs);
    many.is_refused("pull request #7 changes 3000 files or more, more than GitHub lists")
        .await;

    // Two tasks are none of this.
    let mut tasks = Declares::new(json!([]));
    tasks.head[0].1 = TASK.to_owned();
    tasks.head.push((HELPER, TASK.to_owned()));
    tasks.changed.push(json!({ "filename": HELPER }));
    tasks.is_accepted().await;
}

/// While the gate judged it, Tenir found that it cannot be served, or
/// somebody pushed: nothing is merged.
#[tokio::test]
async fn accept_reads_the_newest_answer_and_the_head_again_before_it_merges() {
    let card = model_card(1, &model(2000));
    let again =
        "Tenir answered again on pull request #7 while it was being accepted, so nothing is merged";
    let mut edited = card.clone();
    edited["updated_at"] = json!("2026-11-21T10:00:00Z");
    for now in [
        json!([card, comment(2, TENIR, CANNOT, false)]),
        json!([card, model_card(2, &model(3000))]),
        json!([edited]),
    ] {
        let mut answered = Declares::new(json!([card]));
        answered.again = Some(now);
        answered.is_refused(again).await;
    }
    // The same card once more says nothing new.
    let mut same = Declares::new(json!([card]));
    same.again = Some(json!([card, model_card(2, &model(2000))]));
    same.is_accepted().await;
    let mut pushed = Declares::new(json!([card]));
    pushed.head_then = "pushed1";
    pushed
        .is_refused("pull request #7 changed while it was being accepted, so nothing is merged")
        .await;
}

/// A card that only someone other than the charter's bot wrote gives
/// nothing to commit, and neither does a card of Tenir's edited since.
#[tokio::test]
async fn accept_takes_no_draft_from_anyone_else_s_comment_or_an_edited_card() {
    for (comments, refused) in [
        (json!([card("mallory", false)]), false),
        (json!([card("tenir-dev[bot]", true)]), true),
    ] {
        let server = MockServer::start().await;
        declarations(
            &server,
            json!([{ "status": "completed", "conclusion": "failure",
                "app": { "id": 424242, "slug": "tenir-verify" },
                "output": { "title": "not ready to accept" } }]),
        )
        .await;
        declared(&server).await;
        Mock::given(method("GET"))
            .and(path(format!("{REPO}/issues/7/comments")))
            .respond_with(ResponseTemplate::new(200).set_body_json(comments))
            .with_priority(1)
            .mount(&server)
            .await;
        no_commit(&server).await;
        no_merge(&server, "PR_seven", "merging pull request #7").await;
        let error = accept(&server, &notes(Some(424242))).await.unwrap_err();
        if refused {
            assert!(
                error
                    .to_string()
                    .contains("was edited after Tenir posted it"),
                "{error}"
            );
        } else {
            assert!(
                matches!(&error, Error::NotMergeable { number: 7, why } if why.contains("not ready to accept")),
                "{error}"
            );
        }
    }
}

/// Every page of reviews counts: an approval past the first hundred is read.
#[tokio::test]
async fn an_approval_on_the_second_page_of_reviews_counts() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let host = github(&server, &dir)
        .await
        .expect("openssl makes the app's key");
    pull_request(&server, "success").await;
    let comments: Vec<_> = (0..100)
        .map(|n| json!({ "user": { "login": format!("reader-{n}") }, "state": "COMMENTED" }))
        .collect();
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls/3/reviews")))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "user": { "login": "ops-two" }, "state": "APPROVED", "commit_id": "abc123" },
        ])))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls/3/reviews")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!(comments)))
        .with_priority(2)
        .mount(&server)
        .await;
    let status = host.change(&three()).await.unwrap();
    assert!(
        status.approvals.iter().any(|a| a == "ops-two"),
        "{:?}",
        status.approvals
    );
}

/// A comment as GitHub's GraphQL API gives it: `edited` names who last
/// edited it, `Some(None)` an editor GitHub no longer names.
fn graphql_comment(
    author: (&str, &str),
    edited: Option<Option<(&str, &str)>>,
    body: &str,
) -> serde_json::Value {
    let actor = |(kind, login): (&str, &str)| json!({ "__typename": kind, "login": login });
    json!({
        "body": body,
        "author": actor(author),
        "lastEditedAt": edited.map(|_| "2026-12-15T09:00:00Z"),
        "editor": edited.flatten().map(actor),
    })
}

/// GitHub's GraphQL answer with a page of pull request 3's comments, and
/// the cursor of the next page.
fn comments_answer(nodes: Vec<serde_json::Value>, next: Option<&str>) -> serde_json::Value {
    json!({ "data": { "repository": { "pullRequest": { "comments": {
        "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
        "nodes": nodes,
    } } } } })
}

const BOT: (&str, &str) = ("Bot", "tenir-dev");
const MALLORY: (&str, &str) = ("User", "mallory");

/// A comment comes with the login that wrote it as it stands: its author
/// while nobody else edited it, else its last editor, and nobody when
/// GitHub no longer names the editor. The bot is named as GitHub's REST
/// API names it, which is how the charter names it.
#[tokio::test]
async fn comments_say_who_wrote_them_as_they_stand() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let host = github(&server, &dir)
        .await
        .expect("openssl makes the app's key");
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_partial_json(json!({
            "variables": { "owner": "acme", "repo": "record", "number": 3 },
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(comments_answer(
            vec![
                graphql_comment(MALLORY, None, "<!-- tenir:declaration drafting -->"),
                graphql_comment(BOT, None, "Tenir is drafting."),
                graphql_comment(BOT, Some(Some(BOT)), "Tenir edited this."),
                graphql_comment(MALLORY, Some(Some(MALLORY)), "Mallory edited this."),
                graphql_comment(BOT, Some(Some(MALLORY)), "<!-- tenir:trial-run passed -->"),
                graphql_comment(BOT, Some(None), "<!-- tenir:declaration drafted -->"),
                graphql_comment(("User", "avery"), Some(Some(BOT)), "Tenir wrote this."),
            ],
            None,
        )))
        .expect(1)
        .mount(&server)
        .await;
    let comments = host.comments(&three()).await.unwrap();
    let read: Vec<(&str, &str)> = comments
        .iter()
        .map(|c| (c.author.as_str(), c.body.as_str()))
        .collect();
    assert_eq!(
        read,
        [
            ("mallory", "<!-- tenir:declaration drafting -->"),
            ("tenir-dev[bot]", "Tenir is drafting."),
            ("tenir-dev[bot]", "Tenir edited this."),
            ("mallory", "Mallory edited this."),
            ("mallory", "<!-- tenir:trial-run passed -->"),
            ("", "<!-- tenir:declaration drafted -->"),
            ("tenir-dev[bot]", "Tenir wrote this."),
        ]
    );
    let posted: Vec<_> = comments.iter().map(|c| c.posted_by.as_deref()).collect();
    let bot = Some("tenir-dev[bot]");
    assert_eq!(posted, [None, None, None, None, bot, bot, Some("avery")]);
}

/// Every page of comments is read, one request for each hundred: 250
/// comments take three requests.
#[tokio::test]
async fn comments_are_read_a_page_of_a_hundred_at_a_time() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let host = github(&server, &dir)
        .await
        .expect("openssl makes the app's key");
    let page = |from: usize, count: usize| -> Vec<serde_json::Value> {
        (from..from + count)
            .map(|n| graphql_comment(BOT, None, &format!("comment {n}")))
            .collect()
    };
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_partial_json(
            json!({ "variables": { "after": "first" } }),
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(comments_answer(page(100, 100), Some("second"))),
        )
        .with_priority(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_partial_json(
            json!({ "variables": { "after": "second" } }),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(comments_answer(page(200, 50), None)),
        )
        .with_priority(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(comments_answer(page(0, 100), Some("first"))),
        )
        .with_priority(2)
        .expect(1)
        .mount(&server)
        .await;
    let comments = host.comments(&three()).await.unwrap();
    assert_eq!(comments.len(), 250);
    assert_eq!(comments[0].body, "comment 0");
    assert_eq!(comments[249].body, "comment 249");
    assert!(comments.iter().all(|c| c.author == "tenir-dev[bot]"));
    server.verify().await;
}

/// Comments that GitHub could not read whole fail to read, rather than
/// give some of them: a mark is read only from every comment.
#[tokio::test]
async fn comments_fail_when_github_names_an_error() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let host = github(&server, &dir)
        .await
        .expect("openssl makes the app's key");
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "repository": { "pullRequest": null } },
            "errors": [{ "type": "NOT_FOUND", "message": "Could not resolve to a PullRequest with the number of 3." }],
        })))
        .mount(&server)
        .await;
    let error = host.comments(&three()).await.unwrap_err().to_string();
    assert!(error.contains("Could not resolve"), "{error}");
}

/// An answer that cannot be the whole list fails to read, though GitHub
/// names no error: a next page without its cursor, or no pull request.
#[tokio::test]
async fn comments_fail_when_github_gives_part_of_them() {
    let mut wrong = Vec::new();
    for (answer, says) in [
        (
            comments_answer(vec![graphql_comment(BOT, None, "first")], None),
            None,
        ),
        (
            json!({ "data": { "repository": null } }),
            Some("GitHub gave no comments for pull request #3"),
        ),
        (
            json!({ "data": { "repository": { "pullRequest": null } } }),
            Some("GitHub gave no comments for pull request #3"),
        ),
    ] {
        let mut answer = answer;
        let says = says.unwrap_or_else(|| {
            // A next page that GitHub names no cursor for.
            answer["data"]["repository"]["pullRequest"]["comments"]["pageInfo"] =
                json!({ "hasNextPage": true, "endCursor": null });
            "GitHub named no next page of the comments of pull request #3"
        });
        let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
        let host = github(&server, &dir)
            .await
            .expect("openssl makes the app's key");
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(answer))
            .expect(1)
            .mount(&server)
            .await;
        match host.comments(&three()).await {
            Err(error) if error.to_string().contains(says) => {}
            read => wrong.push(format!("{says}: {read:?}")),
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A comment GitHub gives as `null` is left out, and the others are read.
#[tokio::test]
async fn comments_leave_out_a_comment_github_gives_as_null() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let host = github(&server, &dir)
        .await
        .expect("openssl makes the app's key");
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(comments_answer(
            vec![
                graphql_comment(BOT, None, "first"),
                serde_json::Value::Null,
                graphql_comment(MALLORY, None, "third"),
            ],
            None,
        )))
        .mount(&server)
        .await;
    let comments = host.comments(&three()).await.unwrap();
    let read: Vec<(&str, &str)> = comments
        .iter()
        .map(|c| (c.author.as_str(), c.body.as_str()))
        .collect();
    assert_eq!(read, [("tenir-dev[bot]", "first"), ("mallory", "third")]);
}

/// A TCP server that accepts and never says a word.
async fn silent() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            if let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        }
    });
    format!("http://{address}")
}

/// A GitHub that never answers ends in an error, within the limit.
#[tokio::test]
async fn a_silent_github_ends_in_an_error() {
    let Some(pem) = test_key() else {
        eprintln!("skipped: no openssl to make the app's key");
        return;
    };
    let dir = TempDir::new().unwrap();
    let host = GitHub::new(Config {
        api: silent().await,
        remote: remote(&dir),
        owner: "acme".into(),
        repo: "record".into(),
        app: App {
            id: "123456".into(),
            installation: 7,
            private_key_pem: pem,
        },
        workdir: dir.path().join("work"),
        identity: identity(),
        check: "tenir/verify".into(),
        check_app: 424242,
        workflow: "tenir-verify.yml".into(),
    })
    .within(std::time::Duration::from_secs(2));
    let ended =
        tokio::time::timeout(std::time::Duration::from_secs(20), host.change(&three())).await;
    assert!(
        matches!(ended, Ok(Err(_))),
        "the call ends in an error before 20s: {:?}",
        ended.map(|r| r.map(drop))
    );
}

/// A merge that GitHub refuses comes back with GitHub's reason, and the
/// declaration stays approved and open.
#[tokio::test]
async fn accept_says_why_github_refused_the_merge() {
    let server = MockServer::start().await;
    declarations(
        &server,
        json!([{ "status": "completed", "conclusion": "success",
            "app": { "id": 424242, "slug": "tenir-verify" } }]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_partial_json(
            json!({ "variables": { "id": "PR_seven" } }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "mergePullRequest": null },
            "errors": [{ "message": "Pull Request is not mergeable" }] })))
        .mount(&server)
        .await;
    let error = accept(&server, &notes(Some(424242))).await.unwrap_err();
    assert!(
        matches!(&error, Error::NotMergeable { number: 7, why } if why.contains("not mergeable")),
        "{error}"
    );
}

/// A merge in a person's name squashes, and its commit carries their
/// private address: through GraphQL, since GitHub's REST merge cannot name
/// one.
#[tokio::test]
async fn merges_in_a_person_s_name_at_their_private_address() {
    let server = MockServer::start().await;
    whoami(&server).await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls/9")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "number": 9, "node_id": "PR_nine" })),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(header("authorization", "Bearer person-token-dummy"))
        .and(body_partial_json(json!({ "variables": {
            "id": "PR_nine", "method": "SQUASH",
            "email": "4242+alice@users.noreply.github.com" } })))
        .respond_with(ResponseTemplate::new(200).set_body_json(merged(9)))
        .expect(1)
        .mount(&server)
        .await;
    tenir_githost::github::merge_as_person(
        &server.uri(),
        "acme",
        "record",
        "person-token-dummy",
        9,
    )
    .await
    .unwrap();
}

/// `tenir accept`'s wait in these tests: five seconds at most, looking every
/// twenty milliseconds. What it says is kept in `said`.
fn briefly(said: &std::sync::Mutex<Vec<String>>) -> impl Fn(&str) + Sync + '_ {
    move |line: &str| said.lock().unwrap().push(line.to_owned())
}

async fn accept_waiting(
    server: &MockServer,
    said: &std::sync::Mutex<Vec<String>>,
    within: std::time::Duration,
) -> Result<tenir_githost::github::Accepted, Error> {
    let say = briefly(said);
    tenir_githost::github::accept_as_person_waiting(
        &server.uri(),
        "acme",
        "record",
        "person-token-dummy",
        &notes(Some(424242)),
        &tenir_githost::github::Wait {
            workflow: "tenir-verify.yml",
            within,
            every: std::time::Duration::from_millis(20),
            say: &say,
        },
    )
    .await
}

/// Tenir's card on #7 and the two files of its draft, committed in alice's
/// name: the new head is `accepted1`, whose checks are `runs` in turn, the
/// last of them from then on.
async fn drafted(server: &MockServer, runs: &[serde_json::Value]) {
    drafted_and(server, runs, Then::Lands).await;
}

/// [`drafted`], with what becomes of the branch then.
async fn drafted_and(server: &MockServer, runs: &[serde_json::Value], then: Then) {
    declarations(server, json!([])).await;
    declared(server).await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/issues/7/comments")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([card("tenir-dev[bot]", false)])),
        )
        .with_priority(1)
        .mount(server)
        .await;
    let files = [
        (NOTES, "kind: Workload\nteam: growth\n# drafted\n"),
        (SAYS, "goal: Say it\n"),
    ];
    takes_a_draft(server, &files, then).await;
    checks_in_turn(server, "accepted1", runs).await;
}

/// The gate's checks on `head`, one answer of `runs` after another, the last
/// from then on.
async fn checks_in_turn(server: &MockServer, head: &str, runs: &[serde_json::Value]) {
    for (n, run) in runs.iter().enumerate() {
        let mock = Mock::given(method("GET"))
            .and(path(format!("{REPO}/commits/{head}/check-runs")))
            .and(query_param("app_id", "424242"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "check_runs": run })))
            .with_priority(u8::try_from(n + 1).unwrap());
        if n + 1 < runs.len() {
            mock.up_to_n_times(1).mount(server).await;
        } else {
            mock.mount(server).await;
        }
    }
}

/// That the gate's workflow is asked to run for #7 `times` times.
async fn gate_runs(server: &MockServer, times: u64) {
    Mock::given(method("POST"))
        .and(path(format!(
            "{REPO}/actions/workflows/tenir-verify.yml/dispatches"
        )))
        .and(body_partial_json(
            json!({ "ref": "main", "inputs": { "pr": "7" } }),
        ))
        .respond_with(ResponseTemplate::new(204))
        .expect(times)
        .named("asking the gate's workflow to run")
        .mount(server)
        .await;
}

/// A merge of #7 at `head`, in alice's name.
async fn merge_at(server: &MockServer, head: &str) {
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_partial_json(json!({ "variables": {
            "id": "PR_seven", "method": "MERGE", "head": head,
            "email": "4242+alice@users.noreply.github.com" } })))
        .respond_with(ResponseTemplate::new(200).set_body_json(merged(7)))
        .expect(1)
        .mount(server)
        .await;
}

fn passed(id: u64) -> serde_json::Value {
    json!([{ "id": id, "status": "completed", "conclusion": "success",
        "app": { "id": 424242, "slug": "tenir-verify" },
        "output": { "title": "Every change is allowed" } }])
}

fn failed(id: u64, report: &str) -> serde_json::Value {
    json!([{ "id": id, "status": "completed", "conclusion": "failure",
        "app": { "id": 424242, "slug": "tenir-verify" },
        "output": { "title": "Not every change is allowed yet",
                    "summary": format!("```\n{report}\n```") } }])
}

/// One `tenir accept` on a drafted declaration commits the draft, waits
/// while the gate judges the new head, and merges once it has passed it.
#[tokio::test]
async fn accept_waits_for_the_gate_on_the_draft_s_commit_and_merges() {
    let server = MockServer::start().await;
    drafted(&server, &[json!([]), json!([]), passed(12)]).await;
    merge_at(&server, "accepted1").await;
    // alice's own pull request: GitHub took no approval, so the verdict on
    // the new head is the gate's last word.
    gate_runs(&server, 0).await;
    let said = std::sync::Mutex::new(Vec::new());
    let accepted = accept_waiting(&server, &said, std::time::Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(accepted, tenir_githost::github::Accepted::Merged(7));
    assert_eq!(
        said.into_inner().unwrap(),
        [
            "committed Tenir's draft to pull request #7 in your name",
            "waiting for the gate's verdict on pull request #7, for 5 seconds at most",
        ]
    );
}

/// With the gate failing the new head, it ends with the gate's report, and
/// merges nothing.
#[tokio::test]
async fn accept_ends_with_the_gate_s_report_when_the_gate_fails_the_draft() {
    let server = MockServer::start().await;
    let report =
        "lab: 1 of 2 changes are not allowed yet\n  workload growth/notes declared: refused";
    drafted(&server, &[json!([]), failed(12, report)]).await;
    no_merge(&server, "PR_seven", "merging pull request #7").await;
    gate_runs(&server, 0).await;
    let said = std::sync::Mutex::new(Vec::new());
    let accepted = accept_waiting(&server, &said, std::time::Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(
        accepted,
        tenir_githost::github::Accepted::Failed {
            number: 7,
            report: report.to_owned()
        }
    );
}

/// When GitHub took the approval and nothing was committed, the gate's
/// failing verdict is from before it: the gate is asked once to judge the
/// pull request again, and its next verdict counts.
#[tokio::test]
async fn a_verdict_from_before_the_approval_is_judged_again_once() {
    for (after, merges) in [(passed(12), true), (failed(12, "still not allowed"), false)] {
        let server = MockServer::start().await;
        declarations(&server, json!([])).await;
        Mock::given(method("POST"))
            .and(path(format!("{REPO}/pulls/7/reviews")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": 1 })))
            .with_priority(1)
            .mount(&server)
            .await;
        checks_in_turn(
            &server,
            "draft123",
            &[failed(11, "an approval from growth is missing"), after],
        )
        .await;
        gate_runs(&server, 1).await;
        if merges {
            merge_at(&server, "draft123").await;
        } else {
            no_merge(&server, "PR_seven", "merging pull request #7").await;
        }
        let said = std::sync::Mutex::new(Vec::new());
        let accepted = accept_waiting(&server, &said, std::time::Duration::from_secs(5))
            .await
            .unwrap();
        if merges {
            assert_eq!(accepted, tenir_githost::github::Accepted::Merged(7));
        } else {
            assert_eq!(
                accepted,
                tenir_githost::github::Accepted::Failed {
                    number: 7,
                    report: "still not allowed".into()
                }
            );
        }
        assert!(
            said.into_inner()
                .unwrap()
                .iter()
                .any(|line| line.contains("asked to judge the pull request again")),
            "it says why it asked"
        );
    }
}

/// A gate that gives no verdict within the wait leaves the pull request
/// approved and open, and says so.
#[tokio::test]
async fn accept_stops_waiting_when_the_gate_gives_no_verdict_in_time() {
    let server = MockServer::start().await;
    declarations(&server, json!([])).await;
    no_merge(&server, "PR_seven", "merging pull request #7").await;
    gate_runs(&server, 0).await;
    let said = std::sync::Mutex::new(Vec::new());
    let error = accept_waiting(&server, &said, std::time::Duration::from_millis(100))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::Waits { number: 7, why }
            if why.contains("the gate gave no verdict on its head within 1 second")),
        "{error}"
    );
}

/// Past GitHub's rate limit, a request waits for the reset that GitHub
/// names, and is made again, where it failed at once.
#[tokio::test]
async fn a_request_past_the_rate_limit_waits_for_the_reset() {
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let Some(github) = github(&server, &dir).await else {
        return;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let main = format!("{REPO}/git/ref/heads/main");
    Mock::given(method("GET"))
        .and(path(main.as_str()))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("x-ratelimit-reset", now.to_string().as_str())
                .set_body_json(json!({
                    "message": "API rate limit exceeded for installation ID 7.",
                })),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(main.as_str()))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "object": { "sha": "abc123" } })),
        )
        .mount(&server)
        .await;
    let asked = Instant::now();
    let rate_limit = github.rate_limit();
    let (head, waiting) = tokio::join!(github.head(), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        rate_limit.until()
    });
    assert_eq!(head.unwrap(), Revision("abc123".into()));
    // The reset is now, so the wait is octocrab's shortest, 5 s.
    assert!(
        asked.elapsed() >= Duration::from_secs(5),
        "it waited for the reset: {:?}",
        asked.elapsed()
    );
    // While it waited, the client said until when, as the keeper's status
    // shows it; once it has passed, it says nothing.
    let until = waiting.expect("the wait is known while it lasts");
    assert!(
        until <= SystemTime::now() + Duration::from_secs(1),
        "{until:?}"
    );
    assert_eq!(rate_limit.until(), None);
    let made = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == main)
        .count();
    assert_eq!(made, 2, "made once more after the wait");
}

/// A pull request of alice's, merged into main by bob, as GitHub lists it.
fn merged_pull() -> serde_json::Value {
    json!({
        "number": 30, "state": "closed", "merged_at": "2026-12-02T13:23:43Z",
        "merge_commit_sha": "cfdac0b", "user": { "login": "alice" },
        "head": { "sha": "681e5db", "ref": "declare/growth/echo", "repo": { "id": 1 } },
        "base": { "ref": "main", "sha": "1111111", "repo": { "id": 1 } },
    })
}

/// What GitHub answers of who brought `cfdac0b`: the pull requests it ties
/// the commit to, those closed last, and main's activity.
async fn brought(
    server: &MockServer,
    tied: serde_json::Value,
    closed: serde_json::Value,
    activity: serde_json::Value,
) {
    let answers = [
        (format!("{REPO}/commits/cfdac0b/pulls"), None, tied),
        (
            format!("{REPO}/pulls"),
            Some([("state", "closed"), ("base", "main")]),
            closed,
        ),
        (
            format!("{REPO}/pulls/30/reviews"),
            None,
            json!([
                { "user": { "login": "early" }, "state": "APPROVED", "commit_id": "0000000" },
                { "user": { "login": "avery" }, "state": "APPROVED", "commit_id": "681e5db" },
            ]),
        ),
        (
            format!("{REPO}/activity"),
            Some([("ref", "refs/heads/main"), ("direction", "desc")]),
            activity,
        ),
        (
            format!("{REPO}/activity"),
            Some([
                ("ref", "refs/heads/declare/growth/echo"),
                ("direction", "desc"),
            ]),
            json!([
                { "activity_type": "push", "after": "681e5db", "timestamp": "2026-12-02T13:23:07Z", "actor": { "login": "alice" } },
                { "activity_type": "branch_creation", "after": "1111111", "timestamp": "2026-12-02T13:22:32Z", "actor": { "login": "alice" } },
            ]),
        ),
    ];
    for (route, query, body) in answers {
        let mut mock = Mock::given(method("GET")).and(path(route));
        for (key, value) in query.into_iter().flatten() {
            mock = mock.and(query_param(key, value));
        }
        mock.respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }
}

/// How main came to `cfdac0b`, as its activity says it.
fn moved(kind: &str, by: &str) -> serde_json::Value {
    json!({
        "activity_type": kind, "before": "65f771d", "after": "cfdac0b",
        "timestamp": "2026-12-02T13:23:43Z", "actor": { "login": by },
    })
}

/// The merge's own entry, which names bob, who merged it.
fn merge() -> serde_json::Value {
    json!([moved("pr_merge", "bob")])
}

async fn asked(
    tied: serde_json::Value,
    closed: serde_json::Value,
    activity: serde_json::Value,
) -> Option<tenir_githost::Brought> {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let host = github(&server, &dir)
        .await
        .expect("openssl makes the app's key");
    brought(&server, tied, closed, activity).await;
    host.brought(&Revision("cfdac0b".into())).await.unwrap()
}

/// GitHub ties a commit to its pull request only some time after the merge:
/// until then the pull requests closed last hold it, with the same answer.
#[tokio::test]
async fn a_merge_is_found_before_github_ties_it_to_its_pull_request() {
    let tied = asked(json!([merged_pull()]), json!([]), merge()).await;
    let found = tied.clone().expect("who brought it");
    assert_eq!(found.actor, "alice", "its author, not who merged it");
    assert_eq!(found.pushers, Some(vec!["alice".to_owned()]));
    assert_eq!(found.approvals, ["avery"], "of the head alone");
    assert_eq!(found.change, Some(30));
    assert_eq!(found.from.as_deref(), Some("65f771d"), "where main was");
    assert_eq!(found.made_on.as_deref(), Some("1111111"));
    assert!(found.is_complete());

    // Closed without a merge, or merged as another commit: not this one's.
    let mut unmerged = merged_pull();
    unmerged["merged_at"] = json!(null);
    let mut other = merged_pull();
    other["merge_commit_sha"] = json!("fffffff");
    other["user"]["login"] = json!("mallory");
    let late = asked(json!([]), json!([unmerged, other, merged_pull()]), merge()).await;
    assert_eq!(late, tied);
}

/// A merge whose pull request GitHub does not show yet is nobody's: who
/// merged it, which the activity says, is nobody the gate judges by.
#[tokio::test]
async fn a_merge_without_its_pull_request_yet_names_nobody() {
    assert_eq!(asked(json!([]), json!([]), merge()).await, None);
}

/// Nor is a commit its pull request's where GitHub did not merge it: the
/// activity does not have it, or main was forced to it since.
#[tokio::test]
async fn a_pull_request_that_github_did_not_merge_names_nobody() {
    for activity in [
        json!([]),
        json!([moved("force_push", "mallory"), moved("pr_merge", "bob")]),
        json!([moved("branch_creation", "mallory")]),
    ] {
        let found = asked(json!([merged_pull()]), json!([]), activity).await;
        assert_eq!(found, None);
    }
}

#[tokio::test]
async fn a_push_to_main_is_its_pusher_s() {
    let pushes = json!([moved("push", "mallory")]);
    // Also when GitHub takes it for the merge of a pull request.
    for tied in [json!([]), json!([merged_pull()])] {
        let found = asked(tied, json!([]), pushes.clone())
            .await
            .expect("who pushed it");
        assert_eq!(found.actor, "mallory");
        assert_eq!(found.change, None);
        assert_eq!(found.from.as_deref(), Some("65f771d"));
        assert!(found.approvals.is_empty());
        assert!(found.is_complete());
    }
}

/// A pull request at `head`, opened when main was at `base`.
fn made(base: &str) -> tenir_githost::ChangeStatus {
    tenir_githost::ChangeStatus {
        change: three(),
        title: "Install AX".into(),
        author: "tenir[bot]".into(),
        state: State::Closed,
        head: Revision("head".into()),
        base: Revision(base.into()),
        gate: Gate::Pending,
        approvals: Vec::new(),
        paths: Vec::new(),
        moved_from: Vec::new(),
        merged_at: None,
    }
}

/// GitHub's answer to one comparison.
async fn compares(server: &MockServer, what: &str, status: u16, body: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/compare/{what}")))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(server)
        .await;
}

/// GitHub compares main with what it keeps of a pull request: main's head
/// at its last push, and else the commit it was made on.
#[tokio::test]
async fn says_whether_main_holds_the_commit_a_change_was_made_on() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let Some(host) = github(&server, &dir).await else {
        return;
    };
    // Main holds its base: one request.
    compares(&server, "main...held", 200, json!({ "ahead_by": 0 })).await;
    assert_eq!(host.made_on_main(&made("held")).await.unwrap(), Some(true));

    // Main was moved back past its base, and still holds the commit it was
    // made on.
    compares(&server, "main...later", 200, json!({ "ahead_by": 2 })).await;
    let made_on = |sha: &str| json!({ "ahead_by": 1, "merge_base_commit": { "sha": sha } });
    compares(&server, "later...head", 200, made_on("held")).await;
    assert_eq!(host.made_on_main(&made("later")).await.unwrap(), Some(true));

    // Main holds neither.
    compares(&server, "main...past", 200, json!({ "ahead_by": 3 })).await;
    compares(&server, "past...head", 200, made_on("past")).await;
    assert_eq!(host.made_on_main(&made("past")).await.unwrap(), Some(false));

    // Main was replaced: the two have nothing in common.
    let nothing = json!({ "message": "No common ancestor between main and other." });
    compares(&server, "main...other", 404, nothing).await;
    compares(&server, "other...head", 200, made_on("other")).await;
    assert_eq!(
        host.made_on_main(&made("other")).await.unwrap(),
        Some(false)
    );

    // GitHub does not know the commit, names no base, or answers without
    // the count: nothing is said.
    assert_eq!(host.made_on_main(&made("")).await.unwrap(), None);
    compares(
        &server,
        "main...lost",
        404,
        json!({ "message": "Not Found" }),
    )
    .await;
    compares(
        &server,
        "lost...head",
        404,
        json!({ "message": "Not Found" }),
    )
    .await;
    assert_eq!(host.made_on_main(&made("lost")).await.unwrap(), None);
    compares(&server, "main...odd", 200, json!({})).await;
    compares(&server, "odd...head", 200, made_on("odd")).await;
    assert_eq!(host.made_on_main(&made("odd")).await.unwrap(), None);

    // A refusal is an error, not an answer.
    compares(
        &server,
        "main...refused",
        403,
        json!({ "message": "Resource not accessible" }),
    )
    .await;
    assert!(host.made_on_main(&made("refused")).await.is_err());
}

/// The status of a pull request has the title of the gate's check alone. The
/// report says who has to approve, or what is refused.
#[tokio::test]
async fn the_gate_s_report_is_read_whole() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let host = github(&server, &dir)
        .await
        .expect("openssl makes the app's key");
    pull_request(&server, "failure").await;
    let status = host.change(&three()).await.unwrap();
    let says = |runs: serde_json::Value| {
        Mock::given(method("GET"))
            .and(path(format!("{REPO}/commits/abc123/check-runs")))
            .and(query_param("check_name", "tenir/verify"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "check_runs": runs })))
            .with_priority(1)
            .up_to_n_times(1)
            .mount(&server)
    };
    let report = "tenir verify: failed: 1 of 1 changes are not allowed yet\n\nchanges:\n  waiting  team growth's first model on lab [team, undo revert]:\n             approval from ops (avery): authority.team is ask";
    says(failed(11, report)).await;
    assert_eq!(
        host.gate_report(&status).await.unwrap().as_deref(),
        Some(report)
    );
    // It passed since, or it runs again.
    says(passed(12)).await;
    assert_eq!(host.gate_report(&status).await.unwrap(), None);
    says(json!([])).await;
    assert_eq!(host.gate_report(&status).await.unwrap(), None);
}

/// That main is `behind` commits past the declaration, as GitHub's
/// comparison with its base says, whatever GitHub's own word for the pull
/// request's state.
async fn behind(server: &MockServer, behind: u64) {
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/compare/main...draft123")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "behind_by": behind, "base_commit": { "sha": "a".repeat(40) } })))
        .with_priority(1)
        .mount(server)
        .await;
}

/// Main moved past the declaration, and GitHub reads its state as `blocked`
/// (a review waits): `tenir accept` brings main in from the comparison with
/// the base, in alice's name, says so on the pull request, and goes on
/// with the head that holds main.
#[tokio::test]
async fn accept_brings_main_in_when_the_comparison_says_it_is_behind() {
    let server = MockServer::start().await;
    declarations(
        &server,
        json!([{ "status": "completed", "conclusion": "success",
            "app": { "id": 424242, "slug": "tenir-verify" } }]),
    )
    .await;
    behind(&server, 2).await;
    Mock::given(method("PUT"))
        .and(path(format!("{REPO}/pulls/7/update-branch")))
        .and(header("authorization", "Bearer person-token-dummy"))
        .and(body_partial_json(
            json!({ "expected_head_sha": "draft123" }),
        ))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls/7")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 7, "node_id": "PR_seven", "state": "open", "mergeable_state": "blocked",
            "head": { "sha": "merged456", "ref": "declare/growth/notes" },
            "user": { "login": "alice" } })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/issues/7/comments")))
        .and(body_partial_json(json!({ "body":
            tenir_githost::drafted::brought_main_words("alice") })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/commits/merged456/check-runs")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "check_runs": [
            { "status": "completed", "conclusion": "success",
              "app": { "id": 424242, "slug": "tenir-verify" } }] })),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_partial_json(
            json!({ "variables": { "id": "PR_seven", "head": "merged456" } }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(merged(7)))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(accept(&server, &notes(Some(424242))).await.unwrap(), 7);
}

/// GitHub cannot bring main in: a conflict and a fork that does not allow
/// edits by maintainers are told apart, each in words that say what to do.
#[tokio::test]
async fn accept_tells_a_conflict_from_a_fork_that_allows_no_edits() {
    for (fork, said, words) in [
        (
            false,
            "merge conflict between base and head",
            "its changes and main's conflict",
        ),
        (
            true,
            "Resource not accessible",
            "comes from a fork that does not allow edits by maintainers",
        ),
    ] {
        let server = MockServer::start().await;
        declarations(&server, json!([])).await;
        behind(&server, 3).await;
        if fork {
            Mock::given(method("GET"))
                .and(path(format!("{REPO}/pulls")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                    { "number": 7, "node_id": "PR_seven", "state": "open",
                      "maintainer_can_modify": false,
                      "head": { "sha": "draft123", "ref": "declare/growth/notes",
                                "repo": { "id": 2, "full_name": "alice/record" } },
                      "base": { "repo": { "id": 1, "full_name": "acme/record" } },
                      "user": { "login": "alice" } },
                ])))
                .with_priority(1)
                .mount(&server)
                .await;
        }
        Mock::given(method("PUT"))
            .and(path(format!("{REPO}/pulls/7/update-branch")))
            .respond_with(ResponseTemplate::new(422).set_body_json(json!({ "message": said })))
            .mount(&server)
            .await;
        let error = accept(&server, &notes(Some(424242))).await.unwrap_err();
        assert!(error.to_string().contains(words), "{fork}: {error}");
    }
}

/// Main moved since Tenir's card in what the card reads. A move of the
/// charter stops `tenir accept`, and says that Tenir posts a new card,
/// without saying the card again. A move of other workloads
/// alone asks the check that says the card again over main as it is, with
/// the record at main and the declaration's own files at its head: it goes
/// on where the card still holds, and stops, saying what changed, where it
/// does not. A move elsewhere, such as the
/// platform file, does not stop it. The card is Tenir's latest that nobody
/// edited: a newer one that someone edited is not read, and when every card
/// was edited, accepting stops and says so.
#[tokio::test]
async fn accept_stops_when_main_moved_in_the_charter_or_in_what_the_card_says() {
    // Which cards the bot posted: "one" untouched; "edited", that one card
    // edited since; "older", an untouched card made on the main the test
    // compares, then a newer one edited to name main as it is now. The
    // check's answer, where there is a check. How main's files read: "ok";
    // "truncated", a tree GitHub lists in part; "fails", a file GitHub
    // answers with an error; "missing", one it lists and does not give;
    // "empty", one it gives empty though its size is not zero, as for a file
    // too large for its contents API: the record at main cannot be read
    // whole, so it stops before asking the check.
    let helper = "workloads/growth/helper/workload.yaml";
    for (moved, stops, cards, check, read) in [
        ("charter/lab.yaml", true, "one", Some(Ok(())), "ok"),
        (helper, false, "one", Some(Ok(())), "ok"),
        (helper, true, "one", Some(Err("the needs differ")), "ok"),
        (helper, true, "one", Some(Ok(())), "truncated"),
        (helper, true, "one", Some(Ok(())), "fails"),
        (helper, true, "one", Some(Ok(())), "missing"),
        (helper, true, "one", Some(Ok(())), "empty"),
        (
            "platform/lab/platform.yaml",
            false,
            "one",
            Some(Ok(())),
            "ok",
        ),
        // More files than GitHub lists of a comparison: what moved cannot
        // be read whole, so it stops, and says so.
        ("many", true, "one", Some(Ok(())), "ok"),
        ("charter/lab.yaml", true, "edited", None, "ok"),
        ("charter/lab.yaml", true, "older", None, "ok"),
    ] {
        let server = MockServer::start().await;
        declarations(
            &server,
            json!([{ "status": "completed", "conclusion": "success",
                "app": { "id": 424242, "slug": "tenir-verify" } }]),
        )
        .await;
        let made_on = |main: &str, edited: bool| {
            json!({ "user": { "login": "tenir-dev[bot]" }, "body": format!(
                "the card\n\n{}\n\n{}\n",
                tenir_githost::drafted::main_mark(&tenir_githost::Revision(main.repeat(40))),
                tenir_githost::drafted::MARK),
              "created_at": "2026-12-15T09:00:00Z",
              "updated_at": if edited { "2026-12-15T09:05:00Z" } else { "2026-12-15T09:00:00Z" } })
        };
        let said = match cards {
            "one" => json!([made_on("b", false)]),
            "edited" => json!([made_on("b", true)]),
            _ => json!([made_on("b", false), made_on("a", true)]),
        };
        Mock::given(method("GET"))
            .and(path(format!("{REPO}/issues/7/comments")))
            .respond_with(ResponseTemplate::new(200).set_body_json(said))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!(
                "{REPO}/compare/{}...{}",
                "b".repeat(40),
                "a".repeat(40)
            )))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(if moved == "many" {
                    json!({ "files": (0..300)
                    .map(|i| json!({ "filename": format!("platform/lab/f{i}.yaml") }))
                    .collect::<Vec<_>>() })
                } else {
                    json!({ "files": [{ "filename": moved }] })
                }),
            )
            .expect(if cards == "edited" {
                0..=0
            } else {
                1..=u64::MAX
            })
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(merged(7)))
            .mount(&server)
            .await;
        // The record at main, and the declaration's head.
        let file = |at: &str, revision: &str, text: &str| {
            Mock::given(method("GET"))
                .and(path(format!("{REPO}/contents/{at}")))
                .and(query_param("ref", revision))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "content": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, text),
                    "sha": "blob" })))
        };
        let tree = |revision: &str, paths: &[&str]| {
            Mock::given(method("GET"))
                .and(path(format!("{REPO}/git/trees/{revision}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "truncated": read == "truncated" && revision != "draft123",
                    "tree": paths.iter().map(|p| json!({ "path": p, "type": "blob", "size": 10 }))
                        .collect::<Vec<_>>() })))
        };
        let main = "a".repeat(40);
        tree(
            &main,
            &[
                "charter/lab.yaml",
                helper,
                "platform/lab/system/argocd.yaml",
                "README.md",
            ],
        )
        .mount(&server)
        .await;
        file("charter/lab.yaml", &main, "the charter")
            .mount(&server)
            .await;
        file(helper, &main, "the helper").mount(&server).await;
        let gives = match read {
            "fails" => Some(ResponseTemplate::new(500).set_body_json(json!({
                "message": "Server Error" }))),
            "missing" => Some(ResponseTemplate::new(404).set_body_json(json!({
                "message": "Not Found" }))),
            // As GitHub answers for a file too large for the contents API.
            "empty" => Some(ResponseTemplate::new(200).set_body_json(json!({
                "content": "", "encoding": "none", "sha": "blob" }))),
            _ => None,
        };
        if let Some(gives) = gives {
            Mock::given(method("GET"))
                .and(path(format!("{REPO}/contents/{helper}")))
                .respond_with(gives)
                .with_priority(1)
                .mount(&server)
                .await;
        }
        tree(
            "draft123",
            &[helper, "workloads/growth/notes/workload.yaml"],
        )
        .mount(&server)
        .await;
        file(
            "workloads/growth/notes/workload.yaml",
            "draft123",
            "the notes",
        )
        .mount(&server)
        .await;
        let asked = std::sync::Mutex::new(Vec::new());
        let holds = |on: &tenir_githost::drafted::CardOnMain<'_>| {
            asked.lock().unwrap().push((
                on.main.keys().cloned().collect::<Vec<_>>(),
                on.head.keys().cloned().collect::<Vec<_>>(),
                on.folder.to_owned(),
                on.author.to_owned(),
                on.moved.to_vec(),
            ));
            check
                .unwrap()
                .map_err(|what| tenir_githost::drafted::NotSaid::Differs(what.to_owned()))
        };
        let mut acceptance = notes(Some(424242));
        if check.is_some() {
            acceptance.card_holds = &holds;
        }
        let accepted = accept(&server, &acceptance).await;
        let asked = asked.into_inner().unwrap();
        if read != "ok" {
            assert!(asked.is_empty(), "{read}: {asked:?}");
            let error = accepted.unwrap_err().to_string();
            match read {
                "truncated" => assert!(error.contains("only in part"), "{error}"),
                "missing" => assert!(error.contains("did not give it"), "{error}"),
                "empty" => assert!(error.contains("empty, though it holds 10 bytes"), "{error}"),
                _ => {}
            }
            continue;
        }
        if moved == helper && check.is_some() {
            assert_eq!(
                asked,
                [(
                    vec!["charter/lab.yaml".to_owned(), helper.to_owned()],
                    vec!["workloads/growth/notes/workload.yaml".to_owned()],
                    "workloads/growth/notes".to_owned(),
                    "alice".to_owned(),
                    vec![helper.to_owned()],
                )]
            );
        } else {
            assert!(asked.is_empty(), "{moved}: {asked:?}");
        }
        if cards == "edited" {
            let error = accepted.unwrap_err().to_string();
            assert!(
                error.contains("was edited after Tenir posted it")
                    && error.contains("commits nothing"),
                "{error}"
            );
        } else if stops {
            let error = accepted.unwrap_err().to_string();
            assert!(error.contains("main moved since Tenir's card"), "{error}");
            if let Some(Err(what)) = check {
                assert!(
                    error.contains("in other workloads")
                        && error.contains(&format!("no longer holds: {what}"))
                        && error.contains("If no new card comes otherwise, this tenir and Tenir's keeper read the card differently: update tenir to the keeper's version")
                        && error.contains("Tenir drafts nothing over a change of yours: if you changed the workload's files since the card, it posts a new card once each is again as the card drafted it"),
                    "{error}"
                );
            }
            if moved == "many" {
                assert!(error.contains("300 files or more"), "{error}");
            } else {
                assert!(error.contains(moved), "{error}");
                assert!(error.contains("Tenir posts a new card"), "{error}");
            }
        } else {
            assert_eq!(accepted.unwrap(), 7, "{moved}");
        }
    }
}

/// A name in the record goes into a URL part by part, as it is written.
#[tokio::test]
async fn a_path_is_read_whatever_is_in_its_name() {
    for name in ["le café", "a b", "c#", "why?", "50%", "a%20b", "a&b=c+d"] {
        let server = MockServer::start().await;
        whoami(&server).await;
        let file = format!("workloads/growth/notes/scenarios/{name}/scenario.yaml");
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "content": base64::Engine::encode(
                    &base64::engine::general_purpose::STANDARD, name), "sha": "blob" })),
            )
            .mount(&server)
            .await;
        let api = server.uri();
        let read = tenir_githost::github::read_as_person(
            &api,
            "acme",
            "record",
            "person-token-dummy",
            &file,
        );
        assert_eq!(read.await.unwrap(), Some(name.into()));
        let asked = server.received_requests().await.unwrap();
        let url = &asked[0].url;
        assert_eq!(url.query(), Some("ref=main"), "{url}");
        assert_eq!(url.fragment(), None, "{url}");
        let parts: Vec<_> = url.path_segments().unwrap().collect();
        assert_eq!(parts.len(), 10, "{url}");
        let mut encoded = String::new();
        for byte in name.bytes() {
            if byte.is_ascii_alphanumeric() {
                encoded.push(char::from(byte));
            } else {
                encoded.push_str(&format!("%{byte:02X}"));
            }
        }
        assert_eq!(parts[8], encoded);
    }
}

/// An error of GitHub's in the middle of accepting says what is done already
/// and what to do, and quotes no page of a server's.
#[tokio::test]
async fn accept_says_what_is_done_when_github_fails() {
    let page = "<html>\n<h1>Bad Gateway</h1>\n</html>";
    let bad = || ResponseTemplate::new(502).set_body_string(page);
    let forbids = || {
        ResponseTemplate::new(403)
            .set_body_json(json!({ "message": "Resource not accessible by personal access token" }))
    };
    let none = "Nothing is committed, approved or merged";
    let committed = "On pull request #7, Tenir's draft is committed to it in your name";
    let again = "accept again, and it goes on from there";
    let first = "GitHub refuses it as it is, so put that right first, then accept again";
    let no = "GitHub answered 403 Forbidden: Resource not accessible by personal access token";
    let gone = "GitHub answered 502 Bad Gateway";
    let checks = "/commits/accepted1/check-runs";
    for (fails, answer, approved, words) in [
        (
            "/issues/7/comments",
            bad(),
            false,
            format!("{gone}. {none}: {again}"),
        ),
        (
            "/issues/7/comments",
            forbids(),
            false,
            format!("{no}. {none}: {first}"),
        ),
        (
            "/pulls/7/reviews",
            bad(),
            false,
            format!(
                "{gone}. {committed}, whether your approval is given is not known, and nothing is merged: {again}"
            ),
        ),
        (
            "/pulls/7/reviews",
            forbids(),
            false,
            format!("{no}. {committed}, and nothing is merged: {first}"),
        ),
        (
            checks,
            bad(),
            true,
            format!("{gone}. {committed}, your approval is given, and nothing is merged: {again}"),
        ),
    ] {
        for waits in [false, true] {
            let server = MockServer::start().await;
            drafted_but(&server, fails).await;
            if approved {
                Mock::given(method("POST"))
                    .and(path(format!("{REPO}/pulls/7/reviews")))
                    .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
                    .with_priority(1)
                    .mount(&server)
                    .await;
            }
            Mock::given(path(format!("{REPO}{fails}")))
                .respond_with(answer.clone())
                .with_priority(1)
                .mount(&server)
                .await;
            let refused = if waits {
                let said = std::sync::Mutex::new(Vec::new());
                accept_waiting(&server, &said, std::time::Duration::from_secs(5))
                    .await
                    .unwrap_err()
            } else {
                accept(&server, &notes(Some(424242))).await.unwrap_err()
            };
            assert_eq!(refused.to_string(), words);
        }
    }
    // The gate's app is read before anything is committed.
    let server = MockServer::start().await;
    declarations(&server, json!([])).await;
    Mock::given(path(format!(
        "{REPO}/actions/variables/TENIR_VERIFY_APP_ID"
    )))
    .respond_with(bad())
    .mount(&server)
    .await;
    let said = accept(&server, &notes(None)).await.unwrap_err();
    assert_eq!(said.to_string(), format!("{gone}. {none}: {again}"));

    // Main is brought in already.
    let server = MockServer::start().await;
    declarations(&server, json!([])).await;
    behind(&server, 2).await;
    let brought = json!({ "number": 7, "state": "open", "head": { "sha": "merged456" } });
    for (asked, at, answer) in [
        ("PUT", "/pulls/7/update-branch", json!({})),
        ("GET", "/pulls/7", brought),
        ("POST", "/issues/7/comments", json!({})),
    ] {
        Mock::given(method(asked))
            .and(path(format!("{REPO}{at}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(answer))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/issues/7/comments")))
        .respond_with(bad())
        .with_priority(1)
        .mount(&server)
        .await;
    let said = accept(&server, &notes(Some(424242))).await.unwrap_err();
    assert_eq!(
        said.to_string(),
        format!(
            "{gone}. On pull request #7, main is brought into it, and nothing is merged: {again}"
        )
    );

    // GitHub took it on, and fails before it shows it.
    let server = MockServer::start().await;
    declarations(&server, json!([])).await;
    behind(&server, 2).await;
    Mock::given(method("PUT"))
        .and(path(format!("{REPO}/pulls/7/update-branch")))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls/7")))
        .respond_with(bad())
        .with_priority(1)
        .mount(&server)
        .await;
    let said = accept(&server, &notes(Some(424242))).await.unwrap_err();
    assert_eq!(
        said.to_string(),
        format!(
            "{gone}. On pull request #7, whether main is brought into it is not known, and nothing is merged: {again}"
        )
    );

    // The answer to that was lost.
    let server = MockServer::start().await;
    declarations(&server, json!([])).await;
    behind(&server, 2).await;
    Mock::given(path(format!("{REPO}/pulls/7/update-branch")))
        .respond_with(bad())
        .mount(&server)
        .await;
    let said = accept(&server, &notes(Some(424242))).await.unwrap_err();
    assert_eq!(
        said.to_string(),
        format!("{gone}, so whether main is brought into pull request #7 is not known: {again}")
    );

    // GitHub's own commands never answer.
    let acceptance = notes(Some(424242));
    let gone = tenir_githost::github::accept_as_person(
        "http://127.0.0.1:1",
        "acme",
        "record",
        "person-token-dummy",
        &acceptance,
    );
    let said = gone.await.unwrap_err().to_string();
    assert!(said.starts_with("GitHub gave no answer: "), "{said}");
    assert!(said.ends_with(&format!(". {none}: {again}")), "{said}");
}

/// The approval waits until the pull request shows the draft's commit: a read
/// that fails before that does not stand for it.
#[tokio::test]
async fn the_approval_waits_for_the_draft_on_the_pull_request() {
    let server = MockServer::start().await;
    drafted_and(&server, &[json!([])], Then::LandsSlowly).await;
    let refused = accept(&server, &notes(Some(424242))).await.unwrap_err();
    assert!(refused.to_string().contains("it is approved"), "{refused}");
    let asked = server.received_requests().await.unwrap();
    let at = |verb: &str, end: &str| {
        let is = |r: &wiremock::Request| r.method.as_str() == verb && r.url.path().ends_with(end);
        asked.iter().position(is).unwrap()
    };
    let (committed, approved) = (
        at("PATCH", "/heads/declare/growth/notes"),
        at("POST", "/pulls/7/reviews"),
    );
    let reads = asked[committed..approved]
        .iter()
        .filter(|r| r.url.path().ends_with("/pulls/7"))
        .count();
    assert_eq!(reads, SLOWLY.len() + 1);
}

/// [`drafted`], where `path` is left for the test to answer.
async fn drafted_but(server: &MockServer, path_of_the_test: &str) {
    let checks = path_of_the_test.ends_with("/check-runs");
    let runs = if checks { vec![] } else { vec![json!([])] };
    drafted(server, &runs).await;
    if path_of_the_test == "/issues/7/comments" {
        // Nothing gets as far as a commit.
        server.reset().await;
        declarations(server, json!([])).await;
    }
}

/// A merge that GitHub gave no answer to may have been made.
#[tokio::test]
async fn accept_does_not_say_that_nothing_is_merged_when_it_cannot_know() {
    let passed = json!([{ "status": "completed", "conclusion": "success",
        "app": { "id": 424242, "slug": "tenir-verify" } }]);
    let server = MockServer::start().await;
    declarations(&server, passed.clone()).await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(504).set_body_string("<html></html>"))
        .mount(&server)
        .await;
    let said = accept(&server, &notes(Some(424242))).await.unwrap_err();
    assert_eq!(
        said.to_string(),
        "GitHub answered 504 Gateway Timeout, so whether pull request #7 is merged is not known: look at it there, and accept again if it is still open"
    );

    // Where it was made, it is accepted.
    let server = MockServer::start().await;
    declarations(&server, passed.clone()).await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls/7")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 7, "state": "closed", "merged": true, "head": { "sha": "draft123" } })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(504).set_body_string("<html></html>"))
        .mount(&server)
        .await;
    accept(&server, &notes(Some(424242))).await.unwrap();

    // One that it refuses since the head moved says so, for a task too.
    let server = MockServer::start().await;
    declarations(&server, passed).await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls/7")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 7, "state": "open", "head": { "sha": "pushed1" } })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "mergePullRequest": null },
            "errors": [{ "message": "Head branch was modified. Review and try the merge again." }] })))
        .mount(&server)
        .await;
    let said = accept(&server, &notes(Some(424242))).await.unwrap_err();
    assert!(
        said.to_string()
            .contains("pull request #7 changed while it was being accepted"),
        "{said}"
    );
}

/// A model that became a task in the same pull request is accepted as any
/// task: the card of the model that it was holds nothing of it.
#[tokio::test]
async fn accept_takes_a_task_that_was_a_model_on_its_own_card() {
    let other = "Tenir's card on pull request #7 is of another workload, not of `growth/notes`";
    let refusal = comment(2, TENIR, CANNOT, false);
    let mut was = Declares::new(json!([model_card(1, &model(2000)), refusal]));
    was.head[0].1 = TASK.to_owned();
    was.is_refused(other).await;
    was.comments = json!([model_card(1, &model(2000)), refusal, model_card(3, TASK)]);
    was.is_accepted().await;
    // And a model is not accepted on the card of the task that it was.
    let mut was = Declares::new(json!([model_card(1, TASK)]));
    was.head[0].1 = model(2000);
    was.is_refused("Tenir has posted no card on pull request #7 yet")
        .await;
}

/// Those that were closed without a merge since then, with their last head,
/// which GitHub keeps when the branch is gone.
#[tokio::test]
async fn what_was_declined_is_there_without_its_branch() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let host = github(&server, &dir)
        .await
        .expect("openssl makes the app's key");
    let bare = dir.path().join("record.git");
    let theirs = dir.path().join("theirs");
    let work = Workdir::clone(bare.to_str().unwrap(), &theirs, identity()).unwrap();
    work.branch_from("theirs", "main").unwrap();
    let files = [("README.md".to_owned(), Some(b"Theirs\n".to_vec()))];
    let head = work.commit(&files.into(), "Theirs").unwrap();
    let push = ["push", "-q", "origin", "HEAD:refs/pull/7/head"];
    run(work.dir(), &push).unwrap();
    let pull = |number: u64, closed: &str, merged: Option<&str>| {
        json!({ "number": number, "state": "closed", "closed_at": closed, "merged_at": merged,
            "user": { "login": "tenir[bot]" }, "head": { "sha": head.0, "ref": "tenir/ax" } })
    };
    let late = "2026-12-20T00:00:00Z";
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls")))
        .and(query_param("state", "closed"))
        .and(query_param("head", "acme:tenir/ax"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            pull(7, late, None),
            pull(6, late, Some(late)),
            pull(5, "2026-11-01T00:00:00Z", None),
        ])))
        .mount(&server)
        .await;
    let since = tenir_record::values::Timestamp::parse("2026-12-01T00:00:00Z").unwrap();
    let declined = host.declined_since("tenir/ax", &since).await.unwrap();
    let [one] = &declined[..] else {
        panic!("{declined:?}")
    };
    assert_eq!((one.change.number, &one.head), (7, &head));
    assert_eq!(one.author, "tenir[bot]");
    let show = ["show", &format!("{}:README.md", head.0)];
    let text = run(host.workdir_path(), &show).unwrap();
    assert_eq!(text, "Theirs\n");
}

/// Everybody who pushed to an open one, a push that took the place of another
/// too.
#[tokio::test]
async fn says_who_pushed_to_an_open_change() {
    let (server, dir) = (MockServer::start().await, TempDir::new().unwrap());
    let host = github(&server, &dir)
        .await
        .expect("openssl makes the app's key");
    let of = |kind: &str, by: &str| json!({ "activity_type": kind, "timestamp": "2026-12-20T00:00:00Z", "actor": { "login": by } });
    // The creation is on the second page, which only its cursor leads to.
    let next = format!(
        "<{}{REPO}/activity?after=cursor>; rel=\"next\"",
        server.uri()
    );
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/activity")))
        .and(query_param("ref", "refs/heads/tenir/ax"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("link", next.as_str())
                .set_body_json(json!([of("force_push", "alice")])),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/activity")))
        .and(query_param("after", "cursor"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([of("branch_creation", "tenir[bot]")])),
        )
        .mount(&server)
        .await;
    let pushers = host.pushers(&three()).await.unwrap().unwrap();
    assert_eq!(pushers, ["alice", "tenir[bot]"]);
}
