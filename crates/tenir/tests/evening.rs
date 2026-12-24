// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One bad evening, from the commands' and the keeper's side: the minutes of
//! the record's workflows are gone while a proof waits, and a person goes on
//! working. GitHub here is an API over a real Git repository, so what it
//! holds after each step is compared with what the person reads.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tempfile::TempDir;
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine};
use tenir_githost::github::{App, Config, GitHub};
use tenir_githost::repo::{Identity, Workdir, run};
use tenir_githost::{Files, GitHost};
use tenir_keeper::checks::scenario::{ScenarioOutcome, ScenarioPlan, ScenarioRun, Scenarios};
use tenir_keeper::r#loop::serve;
use tenir_keeper::run::RunResult;
use tenir_keeper::state::Shared;
use tenir_keeper::{GitDir, Keeper, NoChecks};
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, render};
use tenir_record::{Name, Snapshot};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const REPO: &str = "/repos/acme/record";
const LIMIT: &str = "The job was not started because your spending limit needs to be increased.";
const DECISION: &str = "20261120-growth-memory";

struct Applies;

impl GitOpsEngine for Applies {
    async fn applied(&self, _: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        Ok(Applied {
            revision: Some(revision.to_owned()),
            synced: true,
            healthy: true,
            message: None,
        })
    }
}

/// Every run of every scenario passes.
struct Passes;

impl Scenarios for Passes {
    fn run<'a>(
        &'a self,
        plan: &'a ScenarioPlan,
    ) -> Pin<Box<dyn Future<Output = ScenarioOutcome> + Send + 'a>> {
        Box::pin(async move {
            let at = tenir_keeper::now();
            let result = json!({
                "workload": "growth/notes", "run": "20261120t070000-7f3a",
                "outcome": "exited", "exitCode": 0, "exitCodeFrom": "the log",
                "readyAfterSeconds": 1.0, "ranForSeconds": 2.0, "cpuSeconds": 0.1,
                "peakMemoryBytes": 1, "usageComplete": true, "refusedHosts": [],
                "scenario": plan.scenario.as_str(), "logTail": "",
            });
            ScenarioOutcome {
                scenario: plan.scenario.clone(),
                runs: (0..plan.runs)
                    .map(|_| ScenarioRun {
                        result: serde_json::from_value::<RunResult>(result.clone()).unwrap(),
                        passed: true,
                        evidence: "the agent exited with 0".into(),
                        at,
                    })
                    .collect(),
                required: plan.required,
                started: at,
                finished: at,
                failed: None,
            }
        })
    }
}

/// A built platform with the task `growth/notes` placed and not proven yet,
/// and a decision that waits for growth's answer.
fn record() -> Files {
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
struct Pull {
    branch: String,
    title: String,
    by: String,
    state: &'static str,
    head: String,
}

/// GitHub: the repository on disk, and beside it what only GitHub keeps.
struct Hub {
    bare: PathBuf,
    work: Workdir,
    pulls: Vec<Pull>,
    /// Tenir's cards: the pull request's number, and the comment.
    comments: Vec<(String, Value)>,
    runs: Vec<Value>,
    passed: BTreeSet<String>,
    /// Whether the account has minutes left for the record's workflows.
    minutes: bool,
}

fn moment() -> String {
    tenir_keeper::now().to_string()
}

impl Hub {
    fn git(&self, args: &[&str]) -> Option<String> {
        run(&self.bare, args).ok()
    }

    fn sha(&self, what: &str) -> Option<String> {
        self.git(&["rev-parse", "--verify", "-q", &format!("{what}^{{commit}}")])
            .map(|sha| sha.trim().to_owned())
    }

    fn count(&self, from: &str, to: &str) -> u64 {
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

    fn file(&self, revision: &str, path: &str) -> Option<String> {
        self.git(&["show", &format!("{revision}:{path}")])
    }

    /// Starts a run of the gate. It passes the heads it is for, when the
    /// account can pay for it; else GitHub gives it no machine.
    fn runs_the_gate(&mut self, event: &str, heads: &[String]) -> u64 {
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
                "html_url": format!("https://github.com/acme/record/actions/runs/{id}"),
            }),
        );
        if self.minutes {
            self.passed.extend(heads.iter().cloned());
        }
        id
    }

    fn open_heads(&self) -> Vec<String> {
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
            "html_url": format!("https://github.com/acme/record/pull/{number}"),
            "user": { "login": pull.by },
            "head": { "ref": pull.branch, "sha": self.head(pull) },
            "base": { "ref": "main", "sha": self.sha("main"), "repo": { "node_id": "R_record" } },
        })
    }

    fn merge(&mut self, number: usize) -> String {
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

    fn answer(&mut self, request: &Request) -> ResponseTemplate {
        let verb = request.method.as_str().to_owned();
        let query: BTreeMap<String, String> = request.url.query_pairs().into_owned().collect();
        let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let alice = request
            .headers
            .get("authorization")
            .is_some_and(|by| by.to_str().is_ok_and(|by| by.ends_with("alice-token")));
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
        let path = whole.strip_prefix(REPO).unwrap_or(&whole).to_owned();
        let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        match (verb.as_str(), parts.as_slice()) {
            ("GET", ["user"]) => ok(json!({ "id": 4242, "login": "alice" })),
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
                let url = "https://github.com/acme/record";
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
                let head = query.get("head").map(|h| h.trim_start_matches("acme:"));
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
                    by: if alice { "alice" } else { "tenir[bot]" }.into(),
                    state: "open",
                    head: head.clone(),
                });
                self.runs_the_gate("pull_request_target", &[head]);
                made(self.pull(self.pulls.len()))
            }
            ("GET", ["pulls", number]) => ok(self.pull(number.parse().unwrap())),
            ("GET", ["pulls", _, "reviews"]) => ok(json!([])),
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
                let comment = json!({
                    "body": body["body"], "lastEditedAt": null, "editor": null,
                    "author": { "__typename": "Bot", "login": "tenir" },
                });
                self.comments.push(((*number).to_owned(), comment));
                made(json!({ "id": self.comments.len() }))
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

struct Evening {
    hub: Arc<Mutex<Hub>>,
    github: MockServer,
    keeper: Keeper<GitHub, GitDir, Applies, NoChecks>,
    shared: Shared,
    /// Where the keeper answers.
    at: String,
    /// What was read, in order.
    read: Mutex<String>,
}

impl Evening {
    async fn new(dir: &TempDir) -> Option<Self> {
        let key = Command::new("openssl")
            .args(["genrsa", "2048"])
            .output()
            .ok()
            .filter(|out| out.status.success())?;
        let identity = || Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        };
        let bare = dir.path().join("record.git");
        std::fs::create_dir_all(&bare).unwrap();
        run(&bare, &["init", "-q", "--bare", "--initial-branch", "main"]).unwrap();
        let seed = dir.path().join("seed");
        std::fs::create_dir_all(&seed).unwrap();
        run(&seed, &["init", "-q", "--initial-branch", "main"]).unwrap();
        let remote = bare.display().to_string();
        Workdir::open(&seed, identity())
            .commit(&record(), "The record")
            .unwrap();
        run(&seed, &["push", "-q", &remote, "main"]).unwrap();
        let work = Workdir::clone(&remote, &dir.path().join("hub"), identity()).unwrap();
        let mut hub = Hub {
            bare: bare.clone(),
            work,
            pulls: Vec::new(),
            comments: Vec::new(),
            runs: Vec::new(),
            passed: BTreeSet::new(),
            minutes: true,
        };
        // growth/echo was declared once, and its pull request was closed:
        // the branch is still there.
        hub.work.branch_from("declare/growth/echo", "main").unwrap();
        let file = "workloads/growth/echo/workload.yaml".to_owned();
        hub.work
            .commit(
                &[(file, Some(b"old".to_vec()))].into(),
                "Declare growth/echo",
            )
            .unwrap();
        hub.work.push("declare/growth/echo").unwrap();
        hub.pulls.push(Pull {
            head: hub.sha("declare/growth/echo").unwrap(),
            branch: "declare/growth/echo".into(),
            title: "Declare growth/echo".into(),
            by: "alice".into(),
            state: "closed",
        });
        let hub = Arc::new(Mutex::new(hub));
        let github = MockServer::start().await;
        let answers = hub.clone();
        Mock::given(any())
            .respond_with(move |request: &Request| answers.lock().unwrap().answer(request))
            .mount(&github)
            .await;
        let host = GitHub::new(Config {
            api: github.uri(),
            remote,
            owner: "acme".into(),
            repo: "record".into(),
            app: App {
                id: "123456".into(),
                installation: 7,
                private_key_pem: String::from_utf8(key.stdout).unwrap(),
            },
            workdir: dir.path().join("keeper"),
            identity: identity(),
            check: "tenir/verify".into(),
            check_app: 42,
            workflow: "tenir-verify.yml".into(),
        });
        let keeper = Keeper::new(
            Name::new("lab").unwrap(),
            host,
            GitDir(bare),
            Index::builtin().unwrap(),
        );
        let inputs = keeper.inputs.clone();
        let keeper = keeper
            .with(Applies, NoChecks, inputs)
            .with_scenarios(Arc::new(Passes));
        let shared = Shared::new("lab");
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let at = format!("127.0.0.1:{port}");
        tokio::spawn(serve(
            at.parse().unwrap(),
            shared.clone(),
            None,
            std::future::pending(),
        ));
        for _ in 0..100 {
            if tokio::net::TcpStream::connect(&at).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Some(Self {
            hub,
            github,
            keeper,
            shared,
            at: format!("http://{at}"),
            read: Mutex::new(String::new()),
        })
    }

    fn hub<T>(&self, look: impl FnOnce(&mut Hub) -> T) -> T {
        look(&mut self.hub.lock().unwrap())
    }

    /// One tick of the keeper, reported as its loop does.
    async fn tick(&self) {
        let status = self.keeper.tick().await;
        self.shared.record(status).await;
        if let Some(views) = self.keeper.last_views() {
            self.shared.record_views(views).await;
        }
        if let Some(changes) = self.keeper.last_changes() {
            self.shared.record_changes(changes).await;
        }
    }

    /// What a person reads who types this command.
    async fn types(&self, args: &str) -> String {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tenir"));
        command.args(args.split(' '));
        if args.starts_with("status") {
            command.args(["--keeper", &self.at]);
        } else {
            command
                .args(["--as", "alice", "--repo", "acme/record", "--api"])
                .arg(self.github.uri())
                .env("TENIR_GITHUB_TOKEN", "alice-token");
        }
        let out = tokio::task::spawn_blocking(move || command.output().unwrap())
            .await
            .unwrap();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        self.read.lock().unwrap().push_str(&format!(
            "$ tenir {args}\n{said}[exit {}]\n\n",
            out.status.code().unwrap_or(-1)
        ));
        assert!(!said.contains("422"), "{said}");
        said
    }

    /// Each open pull request's number and branch, as GitHub holds them.
    fn open(&self) -> Vec<(usize, String)> {
        self.hub(|hub| {
            (1..)
                .zip(&hub.pulls)
                .filter(|(_, p)| p.state == "open")
                .map(|(n, p)| (n, p.branch.clone()))
                .collect()
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_evening_reads_as_what_github_holds() {
    let dir = TempDir::new().unwrap();
    let Some(evening) = Evening::new(&dir).await else {
        eprintln!("no openssl here, so no key for the app");
        return;
    };
    // The minutes run out, and a proof waits.
    evening.hub(|hub| hub.minutes = false);
    evening.tick().await;
    evening.tick().await;
    let open = evening.open();
    assert_eq!(open.len(), 1, "{open:?}");
    let said = evening.types("status").await;
    assert!(said.contains("#2 is not judged yet: the gate's run never started. GitHub says: \"The job was not started"), "{said}");
    assert!(!said.contains("for the gate"), "{said}");

    // A workload whose old branch is still there.
    let old = evening.hub(|hub| hub.pulls[0].head.clone());
    evening
        .types("declare ghcr.io/acme/agents/echo:2.0 --team growth --name echo")
        .await;
    evening.hub(|hub| {
        assert_eq!(hub.pulls[2].branch, "declare/growth/echo");
        assert_eq!(hub.count(&old, "declare/growth/echo"), 1, "from main anew");
        let file = hub
            .file("declare/growth/echo", "workloads/growth/echo/workload.yaml")
            .unwrap();
        assert!(file.contains("echo:2.0"), "{file}");
    });
    evening
        .types("declare ghcr.io/acme/agents/echo:2.0 --team growth --name echo")
        .await;

    // An answer, and another one.
    evening
        .types(&format!("decide {DECISION} raise-allocation"))
        .await;
    let answer = evening.hub(|hub| hub.sha("decide/20261120-growth-memory/alice"));
    let said = evening
        .types(&format!("decide {DECISION} keep-limit"))
        .await;
    assert!(
        said.contains("it is raise-allocation, not keep-limit"),
        "{said}"
    );
    evening
        .types(&format!("decide {DECISION} raise-allocation"))
        .await;
    evening.hub(|hub| {
        assert_eq!(answer, hub.sha("decide/20261120-growth-memory/alice"));
        let file = hub
            .file(
                "decide/20261120-growth-memory/alice",
                &format!("decisions/{DECISION}.yaml"),
            )
            .unwrap();
        assert!(file.contains("option: raise-allocation"), "{file}");
    });

    // The same retirement, twice.
    evening.types("retire growth/notes").await;
    evening.types("retire growth/notes").await;
    let branches: Vec<String> = evening.open().into_iter().map(|(_, b)| b).collect();
    assert_eq!(branches.len(), 4, "{branches:?}");
    evening.tick().await;
    let said = evening.types("status").await;
    assert!(said.contains("    An answer waits in #4."), "{said}");
    assert!(
        said.contains("#2, #3, #4 and #5 are not judged yet"),
        "{said}"
    );

    // The minutes come back, and GitHub starts the gate's scheduled run.
    evening.hub(|hub| {
        hub.minutes = true;
        let heads = hub.open_heads();
        hub.runs_the_gate("schedule", &heads);
    });
    evening.tick().await;
    evening.hub(|hub| assert_eq!(hub.pulls[1].state, "merged"));
    evening.tick().await;
    let said = evening.types("status").await;
    assert!(!said.contains("not judged"), "{said}");

    // They merge the retirement, and ask for it once more.
    evening.hub(|hub| hub.merge(5));
    evening.types("retire growth/notes").await;

    let read = evening.read.lock().unwrap().clone();
    insta::with_settings!({ filters => vec![
        (r"Tenir \d+\.\d+\.\d+", "Tenir [version]"),
        (r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ", "[time]"),
        (r"next at \d\d:\d\d UTC", "next at [hour] UTC"),
        (r"\b[0-9a-f]{7}\b", "[commit]"),
    ] }, {
        insta::assert_snapshot!("evening", read);
    });
    let _ = evening.keeper.host.head().await.unwrap();
}
