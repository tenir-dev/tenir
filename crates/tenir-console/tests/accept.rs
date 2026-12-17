// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Accepting from the console reads Tenir's card as `tenir accept` does:
//! when main moved since the card in the team's other workloads alone, it
//! says the card again over main as it is, reading the record at main and
//! the declaration's own files at its head from GitHub, and goes on where
//! the card still holds. The keeper makes no new card for a card that
//! still holds, so stopping there would leave the person stuck.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde_json::json;
use tenir_console::acts::{GitHubHands, Hands};
use tenir_githost::Revision;
use tenir_githost::drafted::{Draft, main_mark};
use tenir_record::Snapshot;
use tenir_record::values::WorkloadRef;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REPO: &str = "/repos/acme/record";
const BOT: &str = "tenir-dev[bot]";
const SUMMARIZER: &str = "workloads/growth/summarizer/workload.yaml";

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

/// The lab record, with room for four runs at once in growth's allocation.
fn lab() -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let relative = path.strip_prefix(root).unwrap().to_string_lossy();
                out.insert(relative.replace('\\', "/"), std::fs::read(&path).unwrap());
            }
        }
    }
    let root = fixtures().join("records/trees/lab");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    let charter = String::from_utf8(files["charter/lab.yaml"].clone())
        .unwrap()
        .replace(
            "growth: { cpu: \"4\", memory: 8Gi, atOnce: 3 }",
            "growth: { cpu: \"4\", memory: 8Gi, atOnce: 4 }",
        );
    assert!(charter.contains("atOnce: 4"), "{charter}");
    files.insert("charter/lab.yaml".into(), charter.into_bytes());
    files
}

fn drafted() -> Vec<u8> {
    std::fs::read(
        fixtures().join("gate/owner-declares/head/workloads/growth/summarizer/workload.yaml"),
    )
    .unwrap()
}

/// growth/helper, a copy of growth/release-notes with `allocation`.
fn with_helper(
    mut files: BTreeMap<String, Vec<u8>>,
    allocation: &str,
) -> BTreeMap<String, Vec<u8>> {
    let helper: Vec<(String, Vec<u8>)> = files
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
            Some((format!("workloads/growth/helper/{rest}"), bytes))
        })
        .collect();
    files.extend(helper);
    files
}

/// GitHub's contents API answer for a file.
fn content(bytes: &[u8]) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "content": base64::engine::general_purpose::STANDARD.encode(bytes),
        "sha": "blob" }))
}

/// GitHub with alice's pull request #7 for growth/summarizer at `head7`,
/// Tenir's card made on main `b…` before growth/helper was accepted, and
/// main `a…` holding it now.
async fn github(server: &MockServer, now: &BTreeMap<String, Vec<u8>>) {
    let (card_main, main) = ("b".repeat(40), "a".repeat(40));
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 4242, "login": "alice", "name": "Alice Example" })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "number": 7, "node_id": "PR_seven", "state": "open",
              "head": { "sha": "head7", "ref": "declare/growth/summarizer",
                        "repo": { "id": 1, "full_name": "acme/record" } },
              "base": { "repo": { "id": 1, "full_name": "acme/record" } },
              "user": { "login": "alice" } }])))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/pulls/7/files")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{ "filename": SUMMARIZER }])))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/compare/main...head7")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "behind_by": 0, "base_commit": { "sha": main } })))
        .mount(server)
        .await;
    // The card, made on main before the helper, as the keeper makes it.
    let then = lab();
    let draft = Draft {
        on: Revision("c".repeat(40)),
        files: [(SUMMARIZER.to_owned(), drafted())].into(),
    };
    let mut with_draft = then.clone();
    with_draft.extend(draft.files.clone());
    let (then, _) = Snapshot::from_files(then);
    let (with_draft, _) = Snapshot::from_files(with_draft);
    let packs = tenir_packs::Index::builtin().unwrap();
    let needs = tenir_api::card::dry_run(&then, &with_draft, "alice", &packs);
    assert!(needs.is_empty(), "{needs:?}");
    let card = format!(
        "```text\nsummarizer · proposed\n{}```\n\n{}\n{}",
        tenir_api::card::needs_ops_lines(&needs),
        main_mark(&Revision(card_main.clone())),
        draft.section().unwrap()
    );
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/issues/7/comments")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "user": { "login": BOT }, "body": card,
              "created_at": "2026-12-15T09:00:00Z", "updated_at": "2026-12-15T09:00:00Z" }])))
        .mount(server)
        .await;
    let moved: Vec<_> = now
        .keys()
        .filter(|p| p.starts_with("workloads/growth/helper/"))
        .map(|p| json!({ "filename": p }))
        .collect();
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/compare/{card_main}...{main}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "files": moved })))
        .mount(server)
        .await;
    // The record at main, and the pull request's head, which holds the
    // draft already: nothing is committed.
    let mut head = now.clone();
    head.insert(SUMMARIZER.into(), drafted());
    for (revision, files) in [(main.as_str(), now), ("head7", &head)] {
        Mock::given(method("GET"))
            .and(path(format!("{REPO}/git/trees/{revision}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "truncated": false,
                "tree": files.keys().map(|p| json!({ "path": p, "type": "blob" }))
                    .collect::<Vec<_>>() })))
            .mount(server)
            .await;
        for (file, bytes) in files {
            Mock::given(method("GET"))
                .and(path(format!("{REPO}/contents/{file}")))
                .and(query_param("ref", revision))
                .respond_with(content(bytes))
                .mount(server)
                .await;
        }
    }
    // alice approves her own pull request: GitHub refuses, which is fine.
    Mock::given(method("POST"))
        .and(path(format!("{REPO}/pulls/7/reviews")))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({
            "message": "Unprocessable Entity",
            "errors": ["Can not approve your own pull request"] })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "{REPO}/actions/variables/TENIR_VERIFY_APP_ID"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "value": "424242" })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/commits/head7/check-runs")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "check_runs": [
            { "status": "completed", "conclusion": "success",
              "app": { "id": 424242, "slug": "tenir-verify" } }] })),
        )
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "mergePullRequest": { "pullRequest": { "number": 7 } } } })))
        .mount(server)
        .await;
}

async fn accept(server: &MockServer) -> Result<u64, String> {
    let hands = GitHubHands {
        api: server.uri(),
        owner: "acme".into(),
        repo: "record".into(),
        card_check: tenir_api::card::builtin_card_check(),
    };
    let workload = WorkloadRef::parse("growth/summarizer").unwrap();
    let team = ["alice".to_owned(), "bob".to_owned()];
    hands
        .accept("person-token-dummy", &workload, &team, BOT)
        .await
}

/// growth/helper was accepted since the card and leaves room for the
/// summarizer: the card still holds, and the console accepts.
#[tokio::test]
async fn the_console_accepts_when_a_neighbour_moved_and_the_card_still_holds() {
    let server = MockServer::start().await;
    let now = with_helper(lab(), "allocation: { cpu: \"1\", memory: 2Gi, atOnce: 1 }");
    github(&server, &now).await;
    assert_eq!(accept(&server).await, Ok(7));
}

/// growth/helper takes so much of growth's allocation that the summarizer
/// needs ops beside it: the console stops, and says what changed.
#[tokio::test]
async fn the_console_stops_when_a_neighbour_changed_what_the_card_says() {
    let server = MockServer::start().await;
    let now = with_helper(lab(), "allocation: { cpu: \"3\", memory: 4Gi, atOnce: 1 }");
    github(&server, &now).await;
    let error = accept(&server).await.unwrap_err();
    assert!(
        error.contains("what the card says no longer holds")
            && error.contains("beyond growth's allocation"),
        "{error}"
    );
}
