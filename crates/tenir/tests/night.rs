// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One bad night, in order, with the record on GitHub: a decision opens on
//! a workload that is unmet, ops read the status, a person answers, ops
//! hold Tenir, merge, and release it. At each step, what the command says
//! is read beside what the record's main branch holds at that moment, which
//! is all the keeper goes by.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tenir_keeper::state::{Shared, Status, Views};
use tenir_record::{Name, Snapshot};

use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

type Tree = BTreeMap<String, Vec<u8>>;

const DECISION: &str = "decisions/20261120-growth-memory.yaml";

/// GitHub as the commands use it: a main branch, branches made from it, and
/// pull requests that nobody but the test merges.
#[derive(Default)]
struct Repository {
    main: Tree,
    branches: BTreeMap<String, Tree>,
    pulls: Vec<String>,
}

#[derive(Clone)]
struct GitHub {
    at: Arc<Mutex<Repository>>,
    url: String,
}

fn found(path: &str, bytes: &[u8]) -> Value {
    let url = "https://example.test/x";
    json!({
        "name": path.rsplit('/').next(), "path": path, "sha": "f00d", "size": bytes.len(),
        "url": url, "html_url": url, "git_url": url, "download_url": url, "type": "file",
        "encoding": "base64", "content": STANDARD.encode(bytes),
        "_links": { "self": url, "git": url, "html": url },
    })
}

impl Repository {
    fn answer(&mut self, request: &Request) -> ResponseTemplate {
        let ok = |body: Value| ResponseTemplate::new(200).set_body_json(body);
        let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        let path = request.url.path().to_owned();
        if path == "/user" {
            // The token names whose it is.
            let login = request.headers["authorization"]
                .to_str()
                .unwrap()
                .trim_start_matches("Bearer ")
                .to_owned();
            return ok(json!({ "id": 7, "login": login }));
        }
        let at = path.strip_prefix("/repos/acme/record/").unwrap();
        match (request.method.as_str(), at) {
            ("GET", "git/trees/main") => ok(json!({ "tree": self.main.keys()
                .map(|p| json!({ "type": "blob", "path": p })).collect::<Vec<_>>() })),
            ("GET", "git/ref/heads/main") => ok(json!({ "object": { "sha": "c0ffee" } })),
            ("POST", "git/refs") => {
                let branch = body["ref"].as_str().unwrap().replace("refs/heads/", "");
                self.branches.insert(branch, self.main.clone());
                ok(json!({}))
            }
            ("POST", "pulls") => {
                self.pulls.push(body["head"].as_str().unwrap().to_owned());
                let number = self.pulls.len();
                ok(json!({
                    "number": number,
                    "html_url": format!("https://github.com/acme/record/pull/{number}"),
                    "head": { "sha": "beef" },
                }))
            }
            // The gate goes about its work.
            ("GET", "actions/workflows/tenir-verify.yml") => ok(json!({ "state": "active" })),
            ("GET", "actions/workflows/tenir-verify.yml/runs") => {
                ok(json!({ "workflow_runs": [] }))
            }
            (method, at) => {
                let file = at
                    .strip_prefix("contents/")
                    .unwrap_or_else(|| panic!("{at}"));
                let branch = body["branch"].as_str().map(str::to_owned).or_else(|| {
                    let mut pairs = request.url.query_pairs();
                    pairs.find(|(k, _)| k == "ref").map(|(_, v)| v.into_owned())
                });
                let tree = match branch.as_deref() {
                    None | Some("main") => &mut self.main,
                    Some(branch) => self.branches.get_mut(branch).unwrap(),
                };
                match method {
                    "GET" => match tree.get(file) {
                        Some(bytes) => ok(found(file, bytes)),
                        None => ResponseTemplate::new(404)
                            .set_body_json(json!({ "message": "Not Found" })),
                    },
                    "PUT" => {
                        let content = STANDARD.decode(body["content"].as_str().unwrap());
                        tree.insert(file.to_owned(), content.unwrap());
                        ok(json!({}))
                    }
                    "DELETE" => {
                        tree.remove(file);
                        ok(json!({}))
                    }
                    other => panic!("{other} {at}"),
                }
            }
        }
    }
}

impl GitHub {
    /// The person merges their pull request.
    fn merge(&self, number: usize) {
        let mut at = self.at.lock().unwrap();
        let branch = at.pulls[number - 1].clone();
        at.main = at.branches[&branch].clone();
    }

    fn main(&self) -> Snapshot {
        let (record, errors) = Snapshot::from_files(self.at.lock().unwrap().main.clone());
        assert!(errors.is_empty(), "{errors:#?}");
        record
    }

    fn held(&self) -> bool {
        self.main().charters.values().next().unwrap().is_held()
    }

    fn answered(&self) -> bool {
        self.main().decisions.values().all(|d| !d.is_open())
    }

    /// What the command prints, run by `login` with a token of theirs.
    async fn tenir(&self, login: &str, args: &[&str]) -> String {
        let on = ["--repo", "acme/record", "--api", &self.url];
        run([args, &on, &["--as", login, "--token", login]].concat()).await
    }
}

async fn run(args: Vec<&str>) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tenir"));
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("night");
    command.args(&args).env("TENIR_HOME", home);
    let out = tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap();
    // Done, or a pull request that waits on the person who asked.
    assert!(
        matches!(out.status.code(), Some(0 | 2)),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn read(root: &Path, dir: &Path, out: &mut Tree) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            read(root, &path, out);
        } else {
            let name = path.strip_prefix(root).unwrap().to_string_lossy();
            out.insert(name.replace('\\', "/"), std::fs::read(&path).unwrap());
        }
    }
}

async fn github() -> (GitHub, MockServer) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/lab");
    let mut main = Tree::new();
    read(&root, &root, &mut main);
    // Opened before today, as a decision always is when it is answered.
    let decision = String::from_utf8(main[DECISION].clone()).unwrap();
    let decision = decision.replace("2026-11-20T07:00:03Z", "2026-01-01T00:00:00Z");
    main.insert(DECISION.to_owned(), decision.into_bytes());
    let at = Arc::new(Mutex::new(Repository {
        main,
        ..Repository::default()
    }));
    let server = MockServer::start().await;
    let answers = at.clone();
    Mock::given(any())
        .respond_with(move |request: &Request| answers.lock().unwrap().answer(request))
        .mount(&server)
        .await;
    let url = server.uri();
    (GitHub { at, url }, server)
}

/// The keeper's endpoints, and its pass over the record's main branch: held
/// before anything else, and otherwise with nothing to do on its own.
struct Keeper {
    shared: Shared,
    url: String,
}

impl Keeper {
    async fn start() -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let address = format!("127.0.0.1:{port}");
        let shared = Shared::new("lab");
        tokio::spawn(tenir_keeper::r#loop::serve(
            address.parse().unwrap(),
            shared.clone(),
            None,
            std::future::pending(),
        ));
        for _ in 0..50 {
            if tokio::net::TcpStream::connect(&address).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Self {
            shared,
            url: format!("http://{address}"),
        }
    }

    async fn pass(&self, record: &Snapshot) {
        let lab = Name::new("lab").unwrap();
        let status = if record.charters[&lab].is_held() {
            Status::Held {
                cluster: "lab".into(),
            }
        } else {
            Status::Idle {
                revision: "3f9c2e1d0b5a".into(),
            }
        };
        self.shared.record(status).await;
        self.shared
            .record_views(Views {
                matters: Vec::new(),
                slack: None,
                console: None,
                components: tenir_keeper::state::component_views(record, &lab),
                workloads: tenir_keeper::state::workload_views(record, &lab, &[], &[]),
                moves: Vec::new(),
                blocked: Vec::new(),
                decisions: tenir_keeper::decisions::list(record, &lab, &[]),
                changes: Vec::new(),
                changelog: Vec::new(),
            })
            .await;
        let mut report = self.shared.0.write().await;
        report.at = Some("2026-11-21T02:14:31.123456789Z".into());
    }

    /// The lines of `tenir status` above its tables, without the version.
    async fn top(&self) -> String {
        let said = run(vec!["status", "--keeper", &self.url]).await;
        let top = said.split("\n\n").next().unwrap();
        top.replace(env!("CARGO_PKG_VERSION"), "X")
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_bad_night_is_told_as_it_is() {
    let (github, _server) = github().await;
    let keeper = Keeper::start().await;

    // A decision is open: the status counts it, and gives each answer as a
    // command to paste.
    keeper.pass(&github.main()).await;
    let top = keeper.top().await;
    insta::assert_snapshot!("night_open", top);
    let said = run(vec!["status", "--keeper", &keeper.url]).await;
    let answers: Vec<&str> = said
        .lines()
        .filter_map(|l| l.trim().strip_prefix("tenir decide "))
        .collect();
    assert_eq!(
        answers,
        [
            "20261120-growth-memory raise-allocation",
            "20261120-growth-memory keep-limit"
        ],
        "{said}"
    );

    // The command as printed answers it, once its pull request is merged.
    let words: Vec<&str> = answers[1].split(' ').collect();
    let said = github.tenir("alice", &["decide", words[0], words[1]]).await;
    assert!(!github.answered(), "nobody has merged it");
    insta::assert_snapshot!("night_decide", said);
    keeper.pass(&github.main()).await;
    assert_eq!(keeper.top().await, top.replace("1 ticks", "2 ticks"));
    github.merge(1);
    assert!(github.answered());
    keeper.pass(&github.main()).await;
    insta::assert_snapshot!("night_answered", keeper.top().await);

    // Something looks wrong: ops ask for the hold, and it is not one yet.
    let said = github.tenir("avery", &["hold", "--cluster", "lab"]).await;
    assert!(!github.held(), "nobody has merged it");
    insta::assert_snapshot!("night_hold", said);
    github.merge(2);
    assert!(github.held());
    keeper.pass(&github.main()).await;
    insta::assert_snapshot!("night_held", keeper.top().await);

    // Asked again, the record is held already, and the words say that.
    let said = github.tenir("avery", &["hold", "--cluster", "lab"]).await;
    assert!(github.held());
    insta::assert_snapshot!("night_hold_again", said);

    // A pin while held moves nothing before the release.
    let pin = ["pin", "agent-substrate", "v1.0.1", "--cluster", "lab"];
    let said = github.tenir("avery", &pin).await;
    assert!(github.held());
    insta::assert_snapshot!("night_pin", said);

    // In the morning ops release it, and it is held until they merge.
    let said = github
        .tenir("avery", &["release", "--cluster", "lab"])
        .await;
    assert!(github.held(), "nobody has merged it");
    insta::assert_snapshot!("night_release", said);
    github.merge(4);
    assert!(!github.held());

    // The team takes its workload off, once it merges that.
    let said = github
        .tenir("alice", &["retire", "growth/release-notes"])
        .await;
    assert_eq!(github.main().workloads.len(), 2, "nobody has merged it");
    insta::assert_snapshot!("night_retire", said);
    github.merge(5);
    assert_eq!(github.main().workloads.len(), 1);
}
