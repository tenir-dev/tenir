// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! GitHub as the tests of a person's day need it: an API over a real Git
//! repository, so that what it holds after each step can be compared with
//! what the person reads.

// Each test uses its own part of it.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tenir_githost::Files;
use tenir_githost::repo::{Identity, Workdir, run};
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, render};
use tenir_record::{Name, Snapshot};
use wiremock::{Request, ResponseTemplate};

const LIMIT: &str = "The job was not started because your spending limit needs to be increased.";
pub const DECISION: &str = "20261120-growth-memory";

/// A built platform with the task `growth/notes` placed and not proven yet,
/// and a decision that waits for growth's answer.
pub fn record() -> Files {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let name = path.strip_prefix(root).unwrap().to_string_lossy();
                out.insert(name.replace('\\', "/"), std::fs::read(&path).unwrap());
            }
        }
    }
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records");
    let root = fixtures.join("trees/built");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files.retain(|path, _| {
        !path.starts_with("workloads/")
            && (!path.starts_with("platform/lab/") || path == "platform/lab/platform.yaml")
    });
    let original = format!("docker.io/library/python@sha256:{}", "c".repeat(64));
    let wrapped = format!(
        "ghcr.io/acme/agents/python:wrap-1-2@sha256:{}",
        "d".repeat(64)
    );
    let mut platform = String::from_utf8(files["platform/lab/platform.yaml"].clone()).unwrap();
    platform.push_str(&format!(
        "workloads:\n  - workload: growth/notes\n    image: {wrapped}\n    original: {original}\n    command: [python3]\n    finishWithin: 5m\n    allocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\n    reach: {{ hosts: [api.github.com] }}\n"
    ));
    files.insert("platform/lab/platform.yaml".into(), platform.into_bytes());
    files.insert(
        "workloads/growth/notes/workload.yaml".into(),
        format!("kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: {original}\nrun: {{ finishWithin: 5m }}\nreach: {{ hosts: [api.github.com] }}\nallocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\npass: 1 of 1\n").into_bytes(),
    );
    files.insert(
        "workloads/growth/notes/scenarios/writes-notes/scenario.yaml".into(),
        b"kind: Scenario\nversion: v1alpha1\ngoal: Write the release notes\ncheck: { exitCode: 0 }\n".to_vec(),
    );
    let decision = std::fs::read_to_string(fixtures.join("decisions/valid/open.yaml"))
        .unwrap()
        .replace("growth/release-notes", "growth/notes");
    files.insert(format!("decisions/{DECISION}.yaml"), decision.into_bytes());
    let (record, errors) = Snapshot::from_files(files.clone());
    assert!(errors.is_empty(), "{errors:#?}");
    let lab = Name::new("lab").unwrap();
    let tree = render(&record, &lab, &Index::builtin().unwrap(), &ArgoCd).unwrap();
    for (path, bytes) in tree.files {
        files.insert(path.to_string(), bytes);
    }
    files.into_iter().map(|(k, v)| (k, Some(v))).collect()
}

#[derive(Debug, Clone)]
pub struct Pull {
    pub branch: String,
    pub title: String,
    pub by: String,
    pub state: &'static str,
    pub head: String,
}

/// GitHub: the repository on disk, and beside it what only GitHub keeps.
pub struct Hub {
    /// The repository, as `owner/name`.
    repo: String,
    pub bare: PathBuf,
    pub work: Workdir,
    pub pulls: Vec<Pull>,
    /// Tenir's cards: the pull request's number, and the comment.
    comments: Vec<(String, Value)>,
    runs: Vec<Value>,
    passed: BTreeSet<String>,
    /// The files of the tree that was made last, for the commit of it.
    tree: Files,
    /// Whether the account has minutes left for the record's workflows.
    pub minutes: bool,
}

fn moment() -> String {
    tenir_keeper::now().to_string()
}

impl Hub {
    /// A repository on GitHub, on disk under `dir`, whose `main` holds
    /// `files`.
    pub fn new(dir: &Path, repo: &str, files: &Files) -> Self {
        let identity = || Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        };
        let bare = dir.join("record.git");
        std::fs::create_dir_all(&bare).unwrap();
        run(&bare, &["init", "-q", "--bare", "--initial-branch", "main"]).unwrap();
        let seed = dir.join("seed");
        std::fs::create_dir_all(&seed).unwrap();
        run(&seed, &["init", "-q", "--initial-branch", "main"]).unwrap();
        let remote = bare.display().to_string();
        Workdir::open(&seed, identity())
            .commit(files, "The record")
            .unwrap();
        run(&seed, &["push", "-q", &remote, "main"]).unwrap();
        let work = Workdir::clone(&remote, &dir.join("hub"), identity()).unwrap();
        Self {
            repo: repo.to_owned(),
            bare,
            work,
            pulls: Vec::new(),
            comments: Vec::new(),
            runs: Vec::new(),
            passed: BTreeSet::new(),
            tree: Files::new(),
            minutes: true,
        }
    }

    fn git(&self, args: &[&str]) -> Option<String> {
        run(&self.bare, args).ok()
    }

    pub fn sha(&self, what: &str) -> Option<String> {
        self.git(&["rev-parse", "--verify", "-q", &format!("{what}^{{commit}}")])
            .map(|sha| sha.trim().to_owned())
    }

    pub fn count(&self, from: &str, to: &str) -> u64 {
        self.git(&["rev-list", "--count", &format!("{from}..{to}")])
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn head(&self, pull: &Pull) -> String {
        if pull.state == "open" {
            self.sha(&pull.branch).unwrap()
        } else {
            pull.head.clone()
        }
    }

    pub fn file(&self, revision: &str, path: &str) -> Option<String> {
        self.git(&["show", &format!("{revision}:{path}")])
    }

    /// Starts a run of the gate. It passes the heads it is for, when the
    /// account can pay for it; else GitHub gives it no machine.
    pub fn runs_the_gate(&mut self, event: &str, heads: &[String]) -> u64 {
        let id = 100 + 2 * self.runs.len() as u64;
        let own = event == "pull_request_target";
        let head = if own {
            heads[0].clone()
        } else {
            self.sha("main").unwrap()
        };
        let at = moment();
        self.runs.insert(
            0,
            json!({
                "id": id, "run_attempt": 1, "event": event, "head_sha": head,
                "head_branch": if own { "a-branch" } else { "main" },
                "status": "completed",
                "conclusion": if self.minutes { "success" } else { "failure" },
                "created_at": at, "run_started_at": at, "updated_at": at,
                "html_url": format!("https://github.com/{}/actions/runs/{id}", self.repo),
            }),
        );
        if self.minutes {
            self.passed.extend(heads.iter().cloned());
        }
        id
    }

    pub fn open_heads(&self) -> Vec<String> {
        self.pulls
            .iter()
            .filter(|p| p.state == "open")
            .map(|p| self.head(p))
            .collect()
    }

    fn pull(&self, number: usize) -> Value {
        let pull = &self.pulls[number - 1];
        json!({
            "number": number, "node_id": format!("PR_{number}"), "title": pull.title,
            "state": if pull.state == "open" { "open" } else { "closed" },
            "merged": pull.state == "merged",
            "html_url": format!("https://github.com/{}/pull/{number}", self.repo),
            "user": { "login": pull.by },
            "head": { "ref": pull.branch, "sha": self.head(pull), "repo": { "full_name": self.repo } },
            "base": { "ref": "main", "sha": self.sha("main"),
                      "repo": { "node_id": "R_record", "full_name": self.repo } },
        })
    }

    /// Tenir's comment on a pull request.
    pub fn comment(&mut self, number: usize, body: &str) {
        let comment = json!({
            "body": body, "lastEditedAt": null, "editor": null,
            "author": { "__typename": "Bot", "login": "tenir" },
            "user": { "login": "tenir[bot]" },
            "created_at": "2026-12-24T09:00:00Z", "updated_at": "2026-12-24T09:00:00Z",
        });
        self.comments.push((number.to_string(), comment));
    }

    pub fn merge(&mut self, number: usize) -> String {
        let pull = self.pulls[number - 1].clone();
        let head = self.head(&pull);
        self.work.fetch().unwrap();
        self.work.checkout("main").unwrap();
        let merged = self.work.merge(&pull.branch, &pull.title).unwrap();
        self.work.push("main").unwrap();
        let pull = &mut self.pulls[number - 1];
        pull.state = "merged";
        pull.head = head;
        let mut heads = self.open_heads();
        heads.push(merged.0.clone());
        self.runs_the_gate("push", &heads);
        merged.0
    }

    pub fn answer(&mut self, request: &Request) -> ResponseTemplate {
        let verb = request.method.as_str().to_owned();
        let query: BTreeMap<String, String> = request.url.query_pairs().into_owned().collect();
        let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
        // A person's token is their login and `-token`; any other is the app's.
        let person = request
            .headers
            .get("authorization")
            .and_then(|by| by.to_str().ok()?.strip_suffix("-token"))
            .and_then(|by| by.split(' ').next_back())
            .filter(|by| *by != "app")
            .map(str::to_owned);
        let ok = |body: Value| ResponseTemplate::new(200).set_body_json(body);
        let made = |body: Value| ResponseTemplate::new(201).set_body_json(body);
        let missing =
            || ResponseTemplate::new(404).set_body_json(json!({ "message": "Not Found" }));
        let there = |what: &str| {
            ResponseTemplate::new(422)
                .set_body_json(json!({ "message": format!("{what} already exists") }))
        };
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let whole = request.url.path().to_owned();
        let path = whole
            .strip_prefix(&format!("/repos/{}", self.repo))
            .unwrap_or(&whole)
            .to_owned();
        let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        match (verb.as_str(), parts.as_slice()) {
            ("GET", ["user"]) => ok(json!({ "id": 4242, "login": person })),
            ("POST", ["app", "installations", ..]) => {
                made(json!({ "token": "app-token", "expires_at": "2099-01-01T00:00:00Z" }))
            }
            ("GET", ["git", "ref", "heads", branch @ ..]) => self
                .sha(&format!("refs/heads/{}", branch.join("/")))
                .map_or_else(missing, |sha| ok(json!({ "object": { "sha": sha } }))),
            ("POST", ["git", "refs"]) => {
                let name = text(&body["ref"]);
                if self.sha(&name).is_some() {
                    return there("Reference");
                }
                self.git(&["update-ref", &name, &text(&body["sha"])])
                    .unwrap();
                made(json!({}))
            }
            ("GET", ["git", "commits", sha]) => {
                let tree = self.git(&["rev-parse", &format!("{sha}^{{tree}}")]);
                ok(json!({ "sha": sha, "tree": { "sha": tree.unwrap().trim() } }))
            }
            ("POST", ["git", "trees"]) => {
                self.tree = body["tree"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|f| (text(&f["path"]), Some(text(&f["content"]).into_bytes())))
                    .collect();
                made(json!({ "sha": "a-tree" }))
            }
            // On no branch of GitHub's until the branch is moved to it.
            ("POST", ["git", "commits"]) => {
                let on = text(&body["parents"][0]);
                let open = |p: &&Pull| p.state == "open" && self.head(p) == on;
                let branch = self.pulls.iter().find(open).unwrap().branch.clone();
                self.work.fetch().unwrap();
                self.work.checkout(&branch).unwrap();
                let commit = self
                    .work
                    .commit(&self.tree, &text(&body["message"]))
                    .unwrap();
                made(json!({ "sha": commit.0 }))
            }
            ("PATCH", ["git", "refs", "heads", branch @ ..]) => {
                let branch = branch.join("/");
                self.work.push(&branch).unwrap();
                let sha = text(&body["sha"]);
                assert_eq!(self.sha(&branch).as_deref(), Some(sha.as_str()));
                self.runs_the_gate("pull_request_target", std::slice::from_ref(&sha));
                ok(json!({ "object": { "sha": sha } }))
            }
            ("GET", ["git", "trees", "main"]) => {
                let listed = self.git(&["ls-tree", "-r", "--name-only", "main"]).unwrap();
                let tree: Vec<Value> = listed
                    .lines()
                    .map(|path| json!({ "path": path, "type": "blob" }))
                    .collect();
                ok(json!({ "tree": tree, "truncated": false }))
            }
            ("GET", ["contents", file @ ..]) => {
                let file = file.join("/");
                let at = query.get("ref").map_or("main", String::as_str);
                let Some(held) = self.file(at, &file) else {
                    return missing();
                };
                let blob = self.git(&["rev-parse", &format!("{at}:{file}")]).unwrap();
                let url = format!("https://github.com/{}", self.repo);
                ok(json!({
                    "type": "file", "encoding": "base64", "size": held.len(),
                    "name": file.rsplit('/').next(), "path": file, "sha": blob.trim(),
                    "content": STANDARD.encode(held), "url": url, "html_url": url,
                    "git_url": url, "download_url": url,
                    "_links": { "self": url, "git": url, "html": url },
                }))
            }
            ("PUT" | "DELETE", ["contents", file @ ..]) => {
                let branch = text(&body["branch"]);
                let bytes =
                    (verb == "PUT").then(|| STANDARD.decode(text(&body["content"])).unwrap());
                self.work.fetch().unwrap();
                self.work.checkout(&branch).unwrap();
                self.work
                    .commit(&[(file.join("/"), bytes)].into(), &text(&body["message"]))
                    .unwrap();
                self.work.push(&branch).unwrap();
                ok(json!({ "commit": { "sha": self.sha(&branch) } }))
            }
            ("GET", ["pulls"]) => {
                let head = query
                    .get("head")
                    .map(|h| h.split_once(':').map_or(h.as_str(), |(_, b)| b));
                let state = query.get("state").map_or("open", String::as_str);
                let listed: Vec<Value> = (1..=self.pulls.len())
                    .rev()
                    .filter(|n| {
                        let pull = &self.pulls[n - 1];
                        head.is_none_or(|h| h == pull.branch)
                            && (state == "all" || (state == "open") == (pull.state == "open"))
                    })
                    .map(|n| self.pull(n))
                    .collect();
                ok(json!(listed))
            }
            ("POST", ["pulls"]) => {
                let branch = text(&body["head"]);
                if self
                    .pulls
                    .iter()
                    .any(|p| p.state == "open" && p.branch == branch)
                {
                    return there("A pull request");
                }
                let head = self.sha(&branch).unwrap();
                self.pulls.push(Pull {
                    branch,
                    title: text(&body["title"]),
                    by: person.unwrap_or_else(|| "tenir[bot]".into()),
                    state: "open",
                    head: head.clone(),
                });
                self.runs_the_gate("pull_request_target", &[head]);
                made(self.pull(self.pulls.len()))
            }
            ("GET", ["pulls", number]) => ok(self.pull(number.parse().unwrap())),
            ("GET", ["pulls", _, "reviews"]) => ok(json!([])),
            ("POST", ["pulls", _, "reviews"]) => ok(json!({ "id": 1, "state": "APPROVED" })),
            ("GET", ["pulls", number, "files"]) => {
                let pull = &self.pulls[number.parse::<usize>().unwrap() - 1];
                let range = format!("main...{}", self.head(pull));
                let changed = self.git(&["diff", "--name-only", &range]).unwrap();
                let files: Vec<Value> = changed.lines().map(|f| json!({ "filename": f })).collect();
                ok(json!(files))
            }
            ("PUT", ["pulls", number, "merge"]) => {
                ok(json!({ "sha": self.merge(number.parse().unwrap()) }))
            }
            ("POST", ["issues", number, "comments"]) => {
                self.comment(number.parse().unwrap(), &text(&body["body"]));
                made(json!({ "id": self.comments.len() }))
            }
            ("GET", ["issues", number, "comments"]) => {
                let on = self.comments.iter().filter(|(on, _)| on == number);
                ok(json!(on.map(|(_, c)| c).collect::<Vec<_>>()))
            }
            ("GET", ["commits", sha, "check-runs"]) => {
                let checks = self.passed.contains(*sha).then(|| {
                    json!({
                        "id": 1, "name": "tenir/verify", "status": "completed",
                        "conclusion": "success", "app": { "id": 42 },
                        "output": { "title": "passed" } })
                });
                ok(json!({ "check_runs": checks.into_iter().collect::<Vec<_>>() }))
            }
            ("GET", ["compare", range]) => {
                let (from, to) = range.split_once("...").unwrap();
                ok(json!({
                    "ahead_by": self.count(from, to), "behind_by": self.count(to, from),
                    "base_commit": { "sha": self.sha(from) },
                    "merge_base_commit": { "sha": self.sha(from) },
                    "commits": [], "files": [],
                }))
            }
            ("GET", ["actions", "workflows", "tenir-verify.yml"]) => {
                ok(json!({ "state": "active" }))
            }
            ("GET", ["actions", "workflows", "tenir-verify.yml", "runs"]) => {
                ok(json!({ "workflow_runs": self.runs }))
            }
            ("GET", ["actions", "runs", run, "jobs"]) => {
                let job = run.parse::<u64>().unwrap() + 1;
                ok(json!({ "jobs": [{ "id": job, "conclusion": "failure", "steps": [] }] }))
            }
            ("GET", ["check-runs", _, "annotations"]) => {
                ok(json!([{ "annotation_level": "failure", "message": LIMIT }]))
            }
            ("POST", ["graphql"]) => {
                let asked = &body["variables"];
                if let Some(name) = asked["name"].as_str() {
                    let tip = text(&asked["tip"]);
                    assert_eq!(self.sha(name).as_deref(), Some(tip.as_str()));
                    self.git(&["update-ref", "-d", name, &tip]).unwrap();
                    return ok(json!({ "data": { "updateRefs": {} } }));
                }
                if let Some(id) = asked["id"].as_str() {
                    let number = id.trim_start_matches("PR_").parse().unwrap();
                    self.merge(number);
                    return ok(json!({ "data": {} }));
                }
                let number = asked["number"].to_string();
                let nodes: Vec<&Value> = self
                    .comments
                    .iter()
                    .filter(|(on, _)| *on == number)
                    .map(|(_, comment)| comment)
                    .collect();
                ok(
                    json!({ "data": { "repository": { "pullRequest": { "comments": {
                    "nodes": nodes, "pageInfo": { "hasNextPage": false } } } } } }),
                )
            }
            other => panic!("GitHub is asked for {other:?}"),
        }
    }
}
