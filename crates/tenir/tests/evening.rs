// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One bad evening, from the commands' and the keeper's side: the minutes of
//! the record's workflows are gone while a proof waits, and a person goes on
//! working. GitHub here is an API over a real Git repository, so what it
//! holds after each step is compared with what the person reads.

use std::future::Future;
use std::pin::Pin;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hub::{DECISION, Hub, Pull, record};
use serde_json::json;
use tempfile::TempDir;
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine};
use tenir_githost::GitHost;
use tenir_githost::github::{App, Config, GitHub};
use tenir_githost::repo::Identity;
use tenir_keeper::checks::scenario::{ScenarioOutcome, ScenarioPlan, ScenarioRun, Scenarios};
use tenir_keeper::r#loop::serve;
use tenir_keeper::run::RunResult;
use tenir_keeper::state::Shared;
use tenir_keeper::{GitDir, Keeper, NoChecks};
use tenir_packs::Index;
use tenir_record::Name;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request};

mod hub;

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
        let mut hub = Hub::new(dir.path(), "acme/record", &record());
        let (bare, remote) = (hub.bare.clone(), hub.bare.display().to_string());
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
                .args(["--as", "alice", "--record", "acme/record", "--api"])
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
