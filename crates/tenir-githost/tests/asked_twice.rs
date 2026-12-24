// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A person's request whose branch is on GitHub already, against a GitHub
//! that keeps its branches, commits and pull requests: what it holds after
//! each request is what counts.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tenir_githost::github::{make_way_as_person, open_as_person};
use tenir_githost::{ChangeRef, Error, NewChange};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate, matchers::any};

const BRANCH: &str = "declare/growth/notes";
const FILE: &str = "workloads/growth/notes/workload.yaml";

#[derive(Debug, Clone, Default)]
struct Commit {
    message: String,
    by: String,
    files: BTreeMap<String, String>,
    parents: Vec<String>,
}

#[derive(Debug, Clone)]
struct Pull {
    branch: String,
    head: String,
    title: String,
    by: String,
    open: bool,
}

/// GitHub, as far as a person's request sees it. Alice asks.
#[derive(Debug, Default)]
struct Held {
    commits: BTreeMap<String, Commit>,
    refs: BTreeMap<String, String>,
    pulls: Vec<Pull>,
    deleted: Vec<String>,
    /// Refuses the next `POST /pulls`, as if the request stopped before it.
    fails_to_open: bool,
    /// Someone pushes to the branch just before it would be deleted.
    pushed_meanwhile: bool,
    /// The same request, sent at the same time, makes the branch anew just
    /// before it would be deleted.
    remade_meanwhile: bool,
    /// Does what the next `POST /pulls` asks, and answers with an error.
    loses_the_answer: bool,
    /// How many times a pull request was asked for.
    asked_to_open: usize,
}

impl Held {
    fn commit(&mut self, branch: &str, by: &str, message: &str, file: &str, text: &str) -> String {
        let parent = self.refs.get(branch).cloned();
        let mut files = parent
            .as_ref()
            .map(|p| self.commits[p].files.clone())
            .unwrap_or_default();
        files.insert(file.to_owned(), text.to_owned());
        let sha = format!("c{:039}", self.commits.len());
        self.commits.insert(
            sha.clone(),
            Commit {
                message: message.to_owned(),
                by: by.to_owned(),
                files,
                parents: parent.into_iter().collect(),
            },
        );
        self.refs.insert(branch.to_owned(), sha.clone());
        sha
    }

    fn held_by(&self, sha: &str) -> Vec<String> {
        let mut all = Vec::new();
        let mut next = vec![sha.to_owned()];
        while let Some(sha) = next.pop() {
            if !all.contains(&sha) {
                next.extend(self.commits[&sha].parents.clone());
                all.push(sha);
            }
        }
        all
    }

    fn sha(&self, revision: &str) -> Option<String> {
        self.refs
            .get(revision)
            .cloned()
            .or_else(|| self.commits.contains_key(revision).then(|| revision.into()))
    }

    fn answer(&mut self, request: &Request) -> ResponseTemplate {
        let path = request
            .url
            .path()
            .trim_start_matches("/repos/acme/record")
            .to_owned();
        let query: BTreeMap<String, String> = request.url.query_pairs().into_owned().collect();
        let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let ok = |body: Value| ResponseTemplate::new(200).set_body_json(body);
        let missing =
            || ResponseTemplate::new(404).set_body_json(json!({ "message": "Not Found" }));
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let method = request.method.as_str();
        if path == "/user" {
            return ok(json!({ "id": 4242, "login": "alice", "name": null }));
        }
        if path == "/graphql" {
            let asked = &body["variables"];
            assert_eq!(asked["repository"], "R_record");
            assert_eq!(asked["gone"], "0".repeat(40));
            let branch = text(&asked["name"]).replace("refs/heads/", "");
            if std::mem::take(&mut self.pushed_meanwhile) {
                self.commit(&branch, "bob", "One more thing", "notes.md", "new");
            }
            if std::mem::take(&mut self.remade_meanwhile) {
                let main = self.refs["main"].clone();
                self.refs.insert(branch.clone(), main);
            }
            if self.refs.get(&branch).map(String::as_str) != asked["tip"].as_str() {
                return ok(json!({ "errors": [{ "message": "the ref is not at that commit" }] }));
            }
            self.refs.remove(&branch);
            self.deleted.push(branch);
            return ok(json!({ "data": { "updateRefs": { "clientMutationId": null } } }));
        }
        if let Some(branch) = path
            .strip_prefix("/git/ref/heads/")
            .or_else(|| path.strip_prefix("/git/refs/heads/"))
        {
            return match (method, self.refs.get(branch).cloned()) {
                (_, None) => missing(),
                ("GET", Some(sha)) => ok(json!({ "object": { "sha": sha } })),
                ("PATCH", Some(old)) => {
                    let to = text(&body["sha"]);
                    assert!(self.held_by(&to).contains(&old), "only forward");
                    self.refs.insert(branch.to_owned(), to);
                    ok(json!({}))
                }
                other => panic!("{other:?} {path}"),
            };
        }
        if path == "/git/refs" {
            let name = text(&body["ref"]).replace("refs/heads/", "");
            if self.refs.contains_key(&name) {
                return ResponseTemplate::new(422)
                    .set_body_json(json!({ "message": "Reference already exists" }));
            }
            self.refs.insert(name, text(&body["sha"]));
            return ResponseTemplate::new(201).set_body_json(json!({}));
        }
        if let Some(file) = path.strip_prefix("/contents/") {
            if method == "GET" {
                let at = self.sha(&query["ref"]).unwrap();
                return match self.commits[&at].files.get(file) {
                    Some(held) => ok(json!({
                        "sha": format!("blob-{}", held.len()),
                        "content": base64::Engine::encode(
                            &base64::engine::general_purpose::STANDARD, held),
                    })),
                    None => missing(),
                };
            }
            let content = base64::Engine::decode(
                &base64::engine::general_purpose::STANDARD,
                text(&body["content"]),
            )
            .unwrap();
            self.commit(
                &text(&body["branch"]),
                "alice",
                &text(&body["message"]),
                file,
                &String::from_utf8(content).unwrap(),
            );
            return ResponseTemplate::new(201).set_body_json(json!({}));
        }
        if let Some(range) = path.strip_prefix("/compare/") {
            let (_, tip) = range.split_once("...").unwrap();
            let main = self.refs["main"].clone();
            let held = self.held_by(&main);
            let ahead: Vec<String> = self
                .held_by(tip)
                .into_iter()
                .filter(|c| !held.contains(c))
                .collect();
            let before = &self.commits[&main].files;
            let files: Vec<Value> = self.commits[tip]
                .files
                .iter()
                .filter(|(name, text)| !ahead.is_empty() && before.get(*name) != Some(text))
                .map(|(name, _)| json!({ "filename": name }))
                .collect();
            return ok(json!({
                "ahead_by": ahead.len(),
                "base_commit": { "sha": main },
                "html_url": format!("https://github.com/acme/record/compare/main...{tip}"),
                "commits": ahead.iter().map(|sha| json!({
                    "author": { "login": self.commits[sha].by },
                    "commit": { "message": self.commits[sha].message } })).collect::<Vec<_>>(),
                "files": files,
            }));
        }
        assert_eq!(path, "/pulls", "{method}");
        let listed = |number: usize, p: &Pull| {
            json!({
                "number": number, "state": if p.open { "open" } else { "closed" },
                "title": p.title, "user": { "login": p.by },
                "html_url": format!("https://github.com/acme/record/pull/{number}"),
                "head": { "ref": p.branch, "sha": p.head },
                "base": { "ref": "main", "repo": { "node_id": "R_record" } },
            })
        };
        if method == "GET" {
            let branch = query["head"].trim_start_matches("acme:");
            return ok(self
                .pulls
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, p)| p.branch == branch)
                .map(|(n, p)| listed(n + 1, p))
                .collect());
        }
        self.asked_to_open += 1;
        if std::mem::take(&mut self.fails_to_open) {
            return ResponseTemplate::new(403).set_body_json(json!({ "message": "Try later" }));
        }
        let branch = text(&body["head"]);
        self.pulls.push(Pull {
            head: self.refs[&branch].clone(),
            branch,
            title: text(&body["title"]),
            by: "alice".into(),
            open: true,
        });
        let number = self.pulls.len();
        if std::mem::take(&mut self.loses_the_answer) {
            return ResponseTemplate::new(502);
        }
        ResponseTemplate::new(201).set_body_json(listed(number, &self.pulls[number - 1]))
    }
}

#[derive(Clone)]
struct GitHub(Arc<Mutex<Held>>);

impl Respond for GitHub {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        self.0.lock().unwrap().answer(request)
    }
}

async fn world() -> (MockServer, GitHub) {
    let github = GitHub(Arc::default());
    github
        .0
        .lock()
        .unwrap()
        .commit("main", "alice", "The record", "charter/lab.yaml", "lab");
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(github.clone())
        .mount(&server)
        .await;
    (server, github)
}

fn declares(image: &str) -> NewChange {
    NewChange {
        branch: BRANCH.into(),
        title: "Declare growth/notes".into(),
        body: String::new(),
        files: [(FILE.to_owned(), Some(image.as_bytes().to_vec()))].into(),
    }
}

async fn open(server: &MockServer, change: &NewChange) -> Result<(ChangeRef, String), Error> {
    open_as_person(&server.uri(), "acme", "record", "a-token", change).await
}

impl GitHub {
    fn with<T>(&self, act: impl FnOnce(&mut Held) -> T) -> T {
        act(&mut self.0.lock().unwrap())
    }

    /// What pull request `number` holds in the workload's file.
    fn holds(&self, number: usize) -> String {
        self.with(|held| held.commits[&held.pulls[number - 1].head].files[FILE].clone())
    }
}

/// The workload was here once: its pull request merged or was closed, and
/// its branch stayed. The declaration opens from main as it is now.
#[tokio::test]
async fn a_branch_whose_pull_request_is_over_makes_way() {
    for merged in [true, false] {
        let (server, github) = world().await;
        open(&server, &declares("notes:1.0")).await.unwrap();
        let main = github.with(|held| {
            held.pulls[0].open = false;
            if merged {
                let head = held.pulls[0].head.clone();
                held.refs.insert("main".into(), head);
            }
            held.commit("main", "bob", "Main moves on", "charter/lab.yaml", "lab 2")
        });
        let (opened, url) = open(&server, &declares("notes:2.0")).await.unwrap();
        assert_eq!(opened.number, 2);
        assert_eq!(url, "https://github.com/acme/record/pull/2");
        assert_eq!(github.holds(2), "notes:2.0");
        github.with(|held| {
            assert_eq!(held.deleted, [BRANCH]);
            let head = held.pulls[1].head.clone();
            assert_eq!(held.commits[&head].parents, [main]);
        });
    }
}

/// Asked again while the first is open: nothing is opened, nothing changes,
/// and the pull request that waits is named with what it holds.
#[tokio::test]
async fn an_open_pull_request_answers_the_second_request() {
    let (server, github) = world().await;
    open(&server, &declares("notes:1.0")).await.unwrap();
    let before = github.with(|held| (held.refs.clone(), held.commits.len()));
    for image in ["notes:1.0", "notes:2.0"] {
        let error = open(&server, &declares(image)).await.unwrap_err();
        let Error::AlreadyOpen(open) = &error else {
            panic!("{error}");
        };
        assert_eq!((open.number, open.author.as_str()), (1, "alice"));
        assert_eq!(open.files[FILE].as_deref(), Some(&b"notes:1.0"[..]));
        assert_eq!(
            error.to_string(),
            "#1, Declare growth/notes, is open already: https://github.com/acme/record/pull/1"
        );
    }
    assert_eq!(
        github.with(|held| (held.refs.clone(), held.commits.len())),
        before
    );
}

/// Commits that no pull request has are on that branch alone: it is left as
/// it is, and named.
#[tokio::test]
async fn work_that_is_only_on_the_branch_is_never_deleted() {
    let (server, github) = world().await;
    open(&server, &declares("notes:1.0")).await.unwrap();
    // The pull request closed, and someone went on on its branch.
    let tip = github.with(|held| {
        held.pulls[0].open = false;
        held.commit(BRANCH, "alice", "Try another prompt", "notes.md", "mine")
    });
    let error = open(&server, &declares("notes:2.0")).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "the branch {BRANCH} holds commits that are in no pull request, so it was left as it is (https://github.com/acme/record/compare/main...{tip}). Open a pull request from it, or rename or delete it, then ask again"
        )
    );
    // The same request half made by someone else is theirs.
    github.with(|held| {
        let main = held.refs["main"].clone();
        held.refs.insert(BRANCH.into(), main);
        held.commit(BRANCH, "bob", "Declare growth/notes", FILE, "notes:0.9")
    });
    let error = open(&server, &declares("notes:2.0")).await.unwrap_err();
    assert!(matches!(error, Error::HoldsWork { .. }), "{error}");
    github.with(|held| {
        assert!(held.deleted.is_empty());
        assert_eq!(held.pulls.len(), 1);
    });
}

/// A commit that reaches the branch after it was read is not lost either:
/// the branch goes only while it is what was read.
#[tokio::test]
async fn work_that_arrives_meanwhile_is_not_deleted() {
    let (server, github) = world().await;
    open(&server, &declares("notes:1.0")).await.unwrap();
    github.with(|held| {
        held.pulls[0].open = false;
        held.pushed_meanwhile = true;
    });
    let error = open(&server, &declares("notes:2.0")).await.unwrap_err();
    assert!(matches!(error, Error::HoldsWork { .. }), "{error}");
    github.with(|held| {
        assert!(held.deleted.is_empty());
        let tip = &held.refs[BRANCH];
        assert_eq!(held.commits[tip].files["notes.md"], "new");
    });
}

/// The same request twice at once, over an old branch: the one that finds
/// the branch made anew goes by what it holds now.
#[tokio::test]
async fn a_branch_made_anew_meanwhile_is_looked_at_again() {
    let (server, github) = world().await;
    open(&server, &declares("notes:1.0")).await.unwrap();
    github.with(|held| {
        held.pulls[0].open = false;
        held.remade_meanwhile = true;
    });
    let (opened, _) = open(&server, &declares("notes:2.0")).await.unwrap();
    assert_eq!(opened.number, 2);
    assert_eq!(github.holds(2), "notes:2.0");
}

/// GitHub opened the pull request and its answer was lost: it is not asked
/// for a second time, and the person who asks again is told where it is.
#[tokio::test]
async fn a_request_without_an_answer_is_not_sent_twice() {
    let (server, github) = world().await;
    github.with(|held| held.loses_the_answer = true);
    open(&server, &declares("notes:1.0")).await.unwrap_err();
    assert_eq!(github.with(|held| held.asked_to_open), 1);
    let error = open(&server, &declares("notes:1.0")).await.unwrap_err();
    assert!(matches!(error, Error::AlreadyOpen(_)), "{error}");
}

/// The request ended between the commit and the pull request: asked again,
/// the person's own request is finished, with one commit when it asks the
/// same.
#[tokio::test]
async fn a_request_that_stopped_halfway_is_finished() {
    for (image, commits) in [("notes:1.0", 2), ("notes:2.0", 3)] {
        let (server, github) = world().await;
        github.with(|held| held.fails_to_open = true);
        open(&server, &declares("notes:1.0")).await.unwrap_err();
        assert_eq!(github.with(|held| held.pulls.len()), 0);
        let (opened, _) = open(&server, &declares(image)).await.unwrap();
        assert_eq!(opened.number, 1);
        assert_eq!(github.holds(1), image);
        github.with(|held| {
            assert_eq!(held.commits.len(), commits);
            assert!(held.deleted.is_empty());
        });
    }
}

/// A branch that was made and got no commit is taken as it is, forward to
/// main where main moved.
#[tokio::test]
async fn a_branch_with_nothing_of_its_own_is_taken() {
    let (server, github) = world().await;
    let main = github.with(|held| {
        let main = held.refs["main"].clone();
        held.refs.insert(BRANCH.into(), main);
        held.commit("main", "bob", "Main moves on", "charter/lab.yaml", "lab 2")
    });
    open(&server, &declares("notes:1.0")).await.unwrap();
    github.with(|held| {
        assert!(held.deleted.is_empty());
        let head = held.pulls[0].head.clone();
        assert_eq!(held.commits[&head].parents, [main]);
    });
}

/// A caller with long work before it opens learns first what opening would
/// refuse, and writes nothing.
#[tokio::test]
async fn the_way_can_be_made_before_the_request_is_opened() {
    let (server, github) = world().await;
    let make = || async {
        make_way_as_person(
            &server.uri(),
            "acme",
            "record",
            "a-token",
            &declares("notes:1.0"),
        )
        .await
    };
    make().await.unwrap();
    assert_eq!(github.with(|held| held.refs.len()), 1);
    open(&server, &declares("notes:1.0")).await.unwrap();
    assert!(matches!(make().await, Err(Error::AlreadyOpen(_))));
    github.with(|held| held.pulls[0].open = false);
    make().await.unwrap();
    assert_eq!(github.with(|held| held.deleted.clone()), [BRANCH]);
}
