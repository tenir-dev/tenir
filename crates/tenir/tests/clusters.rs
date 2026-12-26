// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One day with two clusters, on a machine that an earlier release onboarded
//! `lab` on: what a person reads at each step, and the status it ends with.
//! GitHub here is an API over a real Git repository for each record.

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use hub::Hub;
use serde_json::{Value, json};
use tempfile::TempDir;
use tenir_githost::Files;
use tenir_githost::drafted::Draft;
use wiremock::matchers::{any, method, path, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

mod hub;

/// The record of `cluster`, whose ops, avery, is in the team too.
fn record(cluster: &str) -> Files {
    hub::record()
        .into_iter()
        .map(|(path, bytes)| {
            let path = path.replace("/lab/", &format!("/{cluster}/"));
            let path = path.replace("charter/lab.yaml", &format!("charter/{cluster}.yaml"));
            let bytes = bytes.map(|bytes| match String::from_utf8(bytes) {
                Ok(text) if path.starts_with("charter/") => text
                    .replace("cluster: lab", &format!("cluster: {cluster}"))
                    .replace("growth: [alice, bob]", "growth: [alice, bob, avery]")
                    .into_bytes(),
                Ok(text) => text.into_bytes(),
                Err(other) => other.into_bytes(),
            });
            (path, bytes)
        })
        .collect()
}

/// A cluster with Tenir on it: its record on GitHub, and its keeper.
struct Cluster {
    hub: Arc<Mutex<Hub>>,
    github: MockServer,
    keeper: MockServer,
}

impl Cluster {
    async fn new(dir: &Path, cluster: &str, repo: &str) -> Self {
        Self::with(dir, cluster, repo, &record(cluster)).await
    }

    /// As [`Self::new`], with what its record holds.
    async fn with(dir: &Path, cluster: &str, repo: &str, record: &Files) -> Self {
        let dir = dir.join(cluster);
        std::fs::create_dir_all(&dir).unwrap();
        let hub = Arc::new(Mutex::new(Hub::new(&dir, repo, record)));
        let github = MockServer::start().await;
        let answers = hub.clone();
        Mock::given(any())
            .respond_with(move |request: &Request| answers.lock().unwrap().answer(request))
            .mount(&github)
            .await;
        Self {
            hub,
            github,
            keeper: keeper(cluster).await,
        }
    }

    fn hub<T>(&self, look: impl FnOnce(&mut Hub) -> T) -> T {
        look(&mut self.hub.lock().unwrap())
    }

    /// Tenir's card on the declaration, with its draft of the file.
    fn drafts(&self, number: usize) {
        self.hub(|hub| {
            let file =
                "../../fixtures/gate/owner-declares/head/workloads/growth/summarizer/workload.yaml";
            let file = Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
            let draft = Draft {
                on: tenir_githost::Revision(hub.sha("declare/growth/summarizer").unwrap()),
                files: [(
                    "workloads/growth/summarizer/workload.yaml".to_owned(),
                    std::fs::read(file).unwrap(),
                )]
                .into(),
            };
            hub.comment(
                number,
                &format!("The card.\n\n{}", draft.section().unwrap()),
            );
        });
    }
}

async fn keeper(cluster: &str) -> MockServer {
    let server = MockServer::start().await;
    let answers = [
        (
            "GET",
            "/status",
            json!({ "cluster": cluster, "version": "0.9.0", "ticks": 3,
                    "last": { "status": "idle", "revision": "3f9c2e1d0b5a" }, "at": "2026-12-24T09:00:00Z" }),
        ),
        (
            "GET",
            "/workloads/growth/notes",
            json!({
                "workload": {
                    "workload": "growth/notes", "state": "kept",
                    "because": format!("its latest proof on {cluster} passed"),
                },
                "runs": [],
            }),
        ),
        ("GET", "/runs/growth/notes", json!([])),
        (
            "POST",
            "/runs/growth/notes",
            json!({ "job": format!("notes-manual-{cluster}") }),
        ),
    ];
    for (verb, at, body) in answers {
        Mock::given(method(verb))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
    }
    server
}

/// The state of an onboarding, as it is once Tenir keeps its sample.
fn onboarded(home: &Path, cluster: &str, repo: &str, on: &Cluster) -> Value {
    let at = json!({ "at": "2026-11-28T00:00:00Z" });
    let app = |id: u64, name: &str| {
        json!({
            "id": id, "slug": name, "clientId": format!("Iv1.{name}"), "installationId": 7,
            "keyFile": home.join("onboard").join(cluster).join(format!("{name}.pem")),
        })
    };
    let state = json!({
        "version": 1, "cluster": cluster,
        "chosen": { "owner": "acme", "repository": repo.split_once('/').unwrap().1, "team": "growth",
                    "context": format!("kind-{cluster}"), "registry": "registry.example.com/acme" },
        "done": { "record": at, "install": at, "context": at, "kept": at },
        "apps": { "verify": app(42, &format!("verify-{cluster}")), "tenir": app(43, &format!("tenir-{cluster}")) },
        "record": { "repository": repo, "defaultBranch": "main", "commit": "c0ffee" },
        "keeper": on.keeper.uri(),
        "agreed": { "cluster": "2026-11-28T00:00:00Z", "github": "2026-11-28T00:00:00Z" },
    });
    std::fs::create_dir_all(home.join("onboard")).unwrap();
    std::fs::write(
        home.join("onboard").join(format!("{cluster}.json")),
        state.to_string(),
    )
    .unwrap();
    state
}

fn sign_in(cluster: &str) -> String {
    json!({ "login": "avery", "clientId": format!("Iv1.tenir-{cluster}"),
            "github": "https://github.com", "token": "avery-token" })
    .to_string()
}

struct Machine {
    home: TempDir,
    /// What was read, in order.
    read: Mutex<String>,
}

/// What a command ended with.
struct Said {
    status: i32,
    out: String,
    err: String,
}

impl Machine {
    fn path(&self, file: &str) -> std::path::PathBuf {
        self.home.path().join(file)
    }

    fn read(&self, file: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.path(file)).unwrap()).unwrap()
    }

    /// Types a command, with GitHub at `github` for one that asks it.
    async fn types(&self, args: &str, github: Option<&Cluster>) -> Said {
        self.types_with(args, github, &[]).await
    }

    async fn types_with(
        &self,
        args: &str,
        github: Option<&Cluster>,
        shell: &[(&str, &str)],
    ) -> Said {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tenir"));
        command
            .args(args.split(' '))
            .env("TENIR_HOME", self.home.path())
            .env_remove("TENIR_RECORD_REPOSITORY")
            .env_remove("TENIR_KEEPER")
            .env_remove("TENIR_GITHUB_TOKEN")
            .env_remove("TENIR_GITHUB_CLIENT_ID")
            .envs(shell.iter().copied());
        if let Some(on) = github {
            command.args(["--api", &on.github.uri()]);
        }
        let out = tokio::task::spawn_blocking(move || command.output().unwrap())
            .await
            .unwrap();
        let said = Said {
            status: out.status.code().unwrap(),
            out: String::from_utf8(out.stdout).unwrap(),
            err: String::from_utf8(out.stderr).unwrap(),
        };
        // The two outputs one after the other: a person sees them mixed.
        let set: String = shell.iter().map(|(k, v)| format!("{k}={v} ")).collect();
        self.read.lock().unwrap().push_str(&format!(
            "$ {set}tenir {args}\n{}{}[{}]\n\n",
            said.err, said.out, said.status
        ));
        said
    }

    fn note(&self, what: &str) {
        self.read.lock().unwrap().push_str(&format!("# {what}\n\n"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_day_with_two_clusters() {
    let dir = TempDir::new().unwrap();
    let lab = Cluster::new(dir.path(), "lab", "acme/record").await;
    let prod = Cluster::new(dir.path(), "prod", "acme/prod").await;
    let machine = Machine {
        home: TempDir::new().unwrap(),
        read: Mutex::default(),
    };
    let home = machine.home.path().to_owned();

    machine.note("One cluster, which an earlier release onboarded.");
    onboarded(&home, "lab", "acme/record", &lab);
    let earlier = json!({
        "record": "acme/record", "clientId": "Iv1.tenir-lab", "verifyApp": 42,
        "keeper": lab.keeper.uri(),
    });
    std::fs::write(machine.path("context.json"), earlier.to_string()).unwrap();
    std::fs::write(machine.path("login.json"), sign_in("lab")).unwrap();
    assert_eq!(machine.types("whoami", None).await.status, 0);
    assert!(
        machine
            .types("status", None)
            .await
            .out
            .starts_with("lab: Tenir")
    );
    // Reading changed nothing: the earlier release goes on from here.
    assert_eq!(machine.read("context.json"), earlier);

    machine.note("A second one is onboarded.");
    onboarded(&home, "prod", "acme/prod", &prod);
    let whoami = machine.types("whoami", None).await;
    assert!(
        whoami.out.contains("no: tenir login --cluster prod"),
        "{}",
        whoami.out
    );
    std::fs::create_dir_all(machine.path("sign-ins")).unwrap();
    std::fs::write(
        machine.path("sign-ins/Iv1.tenir-prod.json"),
        sign_in("prod"),
    )
    .unwrap();
    machine.types("whoami", None).await;

    machine.note("A bare status, and one of each.");
    for (typed, starts) in [
        ("status", "lab: Tenir"),
        ("status --cluster lab", "lab: Tenir"),
        ("status --cluster prod", "prod: Tenir"),
    ] {
        let said = machine.types(typed, None).await;
        assert!(said.out.starts_with(starts), "{}", said.out);
    }
    machine
        .types("status growth/notes --cluster prod", None)
        .await;
    let other = machine.types("status --cluster staging", None).await;
    assert_eq!((other.status, other.out.as_str()), (1, ""));

    machine.note("A run on each.");
    let run = machine.types("run growth/notes", None).await;
    assert!(run.out.contains("notes-manual-lab"), "{}", run.out);
    let run = machine.types("run growth/notes --cluster prod", None).await;
    assert!(run.out.contains("notes-manual-prod"), "{}", run.out);
    machine.types("runs growth/notes", None).await;

    machine.note("A declaration and an accept on each.");
    for (on, flag) in [(&lab, ""), (&prod, " --cluster prod")] {
        let declare = format!("declare ghcr.io/acme/agents/summarizer:1 --team growth{flag}");
        let said = machine.types(&declare, Some(on)).await;
        assert_eq!(said.status, 0, "{}", said.err);
        on.drafts(1);
        let accept = format!("accept growth/summarizer{flag}");
        let said = machine.types(&accept, Some(on)).await;
        assert_eq!(said.status, 0, "{}", said.err);
        on.hub(|hub| assert_eq!(hub.pulls[0].state, "merged"));
    }

    machine.note("A hold, asked twice while it waits, then once it is merged.");
    for _ in 0..2 {
        let said = machine.types("hold --cluster lab", Some(&lab)).await;
        assert_eq!(said.status, 2, "{}", said.err);
        lab.hub(|hub| assert_eq!(hub.pulls.len(), 2));
    }
    lab.hub(|hub| hub.merge(2));
    let said = machine.types("hold --cluster lab", Some(&lab)).await;
    assert_eq!(said.status, 0, "{}", said.err);
    assert_eq!(said.out, "Tenir is held on lab already.\n");

    machine.note("A release of a cluster that is not held.");
    let said = machine.types("release --cluster prod", Some(&prod)).await;
    assert_eq!(said.status, 0, "{}", said.err);
    lab.hub(|hub| assert_eq!(hub.pulls.len(), 2));
    prod.hub(|hub| assert_eq!(hub.pulls.len(), 1));

    machine.note("A pin, then another version of it, then the same once it is merged.");
    let pin = |version: &str| format!("pin ax {version} --cluster prod --until 2027-01-31");
    let said = machine.types(&pin("28c414720e32"), Some(&prod)).await;
    assert_eq!(said.status, 2, "{}", said.err);
    let said = machine.types(&pin("68877621f9e2"), Some(&prod)).await;
    assert_eq!(said.status, 1, "{}", said.err);
    prod.hub(|hub| hub.merge(2));
    let said = machine.types(&pin("28c414720e32"), Some(&prod)).await;
    assert_eq!(said.status, 0, "{}", said.err);
    prod.hub(|hub| assert_eq!(hub.pulls.len(), 2));

    machine.note("A script with last month's flags.");
    let old = "release --cluster lab --repo acme/record --as avery";
    let said = machine
        .types_with(old, Some(&lab), &[("TENIR_GITHUB_TOKEN", "avery-token")])
        .await;
    assert_eq!(said.status, 2, "{}", said.err);
    assert_eq!(said.err.matches("--repo is --record now").count(), 1);

    machine.note("Never on a cluster that was not meant.");
    let said = machine
        .types("hold --cluster prod --record acme/record", Some(&lab))
        .await;
    assert_eq!(said.status, 1);
    let uri = lab.keeper.uri();
    let said = machine
        .types(
            &format!("run growth/notes --cluster prod --keeper {uri}"),
            None,
        )
        .await;
    assert_eq!((said.status, said.out.as_str()), (1, ""));
    let runs = lab.keeper.received_requests().await.unwrap();
    let asked = runs.iter().filter(|r| r.method.as_str() == "POST").count();
    assert_eq!(asked, 1, "the run of before alone");
    let said = machine
        .types_with("status", None, &[("TENIR_KEEPER", &prod.keeper.uri())])
        .await;
    assert!(said.out.starts_with("prod: Tenir"), "{}", said.out);

    machine.note("prod is made the one that a command goes to, and back.");
    machine.types("use prod", None).await;
    let said = machine.types("status", None).await;
    assert!(said.out.starts_with("prod: Tenir"), "{}", said.out);
    // Each keeps its own sign-in, and the earlier release's files are those
    // of the current cluster.
    assert_eq!(machine.read("context.json")["record"], "acme/prod");
    assert_eq!(machine.read("login.json")["clientId"], "Iv1.tenir-prod");
    assert_eq!(
        machine.read("sign-ins/Iv1.tenir-lab.json")["clientId"],
        "Iv1.tenir-lab"
    );
    machine.types("use lab", None).await;
    for (key, value) in earlier.as_object().unwrap() {
        assert_eq!(&machine.read("context.json")[key], value, "{key}");
    }
    assert_eq!(machine.read("login.json")["clientId"], "Iv1.tenir-lab");

    machine.note("Tenir is taken off lab, and a bare command after that.");
    let mut state = machine.read("onboard/lab.json");
    let left = state.as_object_mut().unwrap();
    left.remove("keeper");
    left.insert("takenOff".into(), json!("2026-12-24T18:00:00Z"));
    std::fs::write(machine.path("onboard/lab.json"), state.to_string()).unwrap();
    let mut context = machine.read("context.json");
    context.as_object_mut().unwrap().remove("keeper");
    std::fs::write(machine.path("context.json"), context.to_string()).unwrap();
    let said = machine.types("status", None).await;
    assert_eq!((said.status, said.out.as_str()), (1, ""));
    machine.types("whoami", None).await;
    let said = machine.types("onboard down", None).await;
    assert_eq!(said.status, 1, "which one is not picked");

    machine.note("Signed out of one, then of all.");
    machine.types("logout --cluster prod", None).await;
    let said = machine.types("whoami", None).await;
    assert_eq!(said.status, 0);
    machine.types("logout", None).await;
    let said = machine.types("whoami", None).await;
    assert_eq!(said.status, 1);
    assert!(said.out.contains("prod"), "{}", said.out);

    let read = machine.read.lock().unwrap().clone();
    insta::with_settings!({ filters => vec![
        (r"http://127\.0\.0\.1:\d+", "http://[address]"),
        (r"--api http://\S+", ""),
        (r"\b[0-9a-f]{7}\b", "[commit]"),
    ] }, {
        insta::assert_snapshot!("day", read);
    });
}

/// `context.json` as an earlier release leaves it, where nothing else says
/// which cluster it is for: the first keeper that answers names it.
#[tokio::test(flavor = "multi_thread")]
async fn a_context_without_a_name_takes_it_from_its_keeper() {
    let keeper = keeper("lab").await;
    let machine = Machine {
        home: TempDir::new().unwrap(),
        read: Mutex::default(),
    };
    let earlier = json!({ "record": "acme/record", "clientId": "Iv1.lab", "keeper": keeper.uri() });
    std::fs::write(machine.path("context.json"), earlier.to_string()).unwrap();
    let said = machine.types("whoami", None).await;
    assert_eq!(said.status, 1, "not signed in");
    assert!(said.out.contains("acme/record"), "{}", said.out);
    let said = machine.types("status --cluster lab", None).await;
    assert_eq!(said.status, 0, "{}", said.err);
    let said = machine.types("status --cluster prod", None).await;
    assert_eq!((said.status, said.out.as_str()), (1, ""));
    assert!(said.err.contains("keeps lab, not prod"), "{}", said.err);
    assert_eq!(machine.types("status", None).await.status, 0);
    assert_eq!(machine.read("context.json")["cluster"], "lab");
}

/// A sign-in through an app that no cluster here has, such as for a
/// colleague's record, takes no cluster's place, and is not lost to one.
#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_for_another_record_leaves_the_cluster_s_own() {
    let dir = TempDir::new().unwrap();
    let lab = Cluster::new(dir.path(), "lab", "acme/record").await;
    let prod = Cluster::new(dir.path(), "prod", "acme/prod").await;
    let machine = Machine {
        home: TempDir::new().unwrap(),
        read: Mutex::default(),
    };
    let home = machine.home.path().to_owned();
    onboarded(&home, "lab", "acme/record", &lab);
    onboarded(&home, "prod", "acme/prod", &prod);
    let context = json!({ "cluster": "lab", "record": "acme/record", "clientId": "Iv1.tenir-lab" });
    std::fs::write(machine.path("context.json"), context.to_string()).unwrap();
    // The colleague's, through a link to a folder of the person's own.
    std::fs::create_dir_all(machine.path("own")).unwrap();
    let theirs = json!({ "login": "alice", "clientId": "Iv1.elsewhere",
                         "github": "https://github.com", "token": "alice-token" });
    std::fs::write(machine.path("own/login.json"), theirs.to_string()).unwrap();
    std::os::unix::fs::symlink("own/login.json", machine.path("login.json")).unwrap();
    std::fs::create_dir_all(machine.path("sign-ins")).unwrap();
    std::fs::write(machine.path("sign-ins/Iv1.tenir-lab.json"), sign_in("lab")).unwrap();

    let said = machine.types("hold --cluster lab", Some(&lab)).await;
    assert_eq!(said.status, 2, "{}", said.err);
    assert!(said.err.contains("as avery."), "{}", said.err);

    let said = machine.types("use prod", None).await;
    assert_eq!(said.status, 0, "{}", said.err);
    assert_eq!(machine.read("sign-ins/Iv1.elsewhere.json"), theirs);
    assert_eq!(machine.types("use lab", None).await.status, 0);
    assert_eq!(machine.read("login.json")["clientId"], "Iv1.tenir-lab");
}

/// The record that a variable names may be the cluster's as long as it was
/// not read: a failure there never sends the command to another record.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_that_cannot_be_read_sends_the_command_nowhere_else() {
    let dir = TempDir::new().unwrap();
    let lab = Cluster::new(dir.path(), "lab", "acme/record").await;
    Mock::given(path_regex("^/repos/acme/other(/|$)"))
        .respond_with(ResponseTemplate::new(502))
        .with_priority(1)
        .mount(&lab.github)
        .await;
    let machine = Machine {
        home: TempDir::new().unwrap(),
        read: Mutex::default(),
    };
    onboarded(machine.home.path(), "lab", "acme/record", &lab);
    let context = json!({ "cluster": "lab", "record": "acme/record", "clientId": "Iv1.tenir-lab" });
    std::fs::write(machine.path("context.json"), context.to_string()).unwrap();
    std::fs::write(machine.path("login.json"), sign_in("lab")).unwrap();
    let shell = [("TENIR_RECORD_REPOSITORY", "acme/other")];
    for typed in [
        "hold --cluster lab".to_owned(),
        format!("decide {} keep-limit --cluster lab", hub::DECISION),
        "retire growth/notes --cluster lab".to_owned(),
    ] {
        let said = machine.types_with(&typed, Some(&lab), &shell).await;
        assert_eq!(said.status, 1, "{typed}: {}", said.err);
        assert!(
            said.err
                .contains("TENIR_RECORD_REPOSITORY names acme/other")
                && said.err.contains("--record acme/record"),
            "{typed}: {}",
            said.err
        );
        lab.hub(|hub| assert_eq!(hub.pulls.len(), 0, "{typed}"));
    }
    // The way out that it names.
    let typed = "hold --cluster lab --record acme/record";
    let said = machine.types_with(typed, Some(&lab), &shell).await;
    assert_eq!(said.status, 2, "{}", said.err);
}

/// A context with no name takes none from `--cluster`: its record may hold
/// another cluster's charter too.
#[tokio::test(flavor = "multi_thread")]
async fn a_cluster_named_once_is_not_the_current_one_from_then_on() {
    let dir = TempDir::new().unwrap();
    let mut both = record("lab");
    let of_prod = |path: &String| path.starts_with("charter/prod");
    both.extend(record("prod").into_iter().filter(|(path, _)| of_prod(path)));
    let lab = Cluster::with(dir.path(), "lab", "acme/record", &both).await;
    let machine = Machine {
        home: TempDir::new().unwrap(),
        read: Mutex::default(),
    };
    let earlier = json!({
        "record": "acme/record", "clientId": "Iv1.tenir-lab", "keeper": lab.keeper.uri(),
    });
    std::fs::write(machine.path("context.json"), earlier.to_string()).unwrap();
    std::fs::write(machine.path("login.json"), sign_in("lab")).unwrap();
    let said = machine.types("hold --cluster prod", Some(&lab)).await;
    assert_eq!(said.status, 2, "{}", said.err);
    assert!(said.err.contains("On prod,"), "{}", said.err);
    assert_eq!(machine.read("context.json"), earlier);
    // The keeper says whose the context is.
    let said = machine.types("status", None).await;
    assert!(said.out.starts_with("lab: Tenir"), "{}", said.out);
    assert_eq!(machine.read("context.json")["cluster"], "lab");
}

/// A record set up by hand, with its variables and no context, goes on
/// beside a cluster that `tenir onboard` made after it: each has the sign-in
/// through its own app, and a new one for either leaves the other's.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_set_up_by_hand_keeps_its_sign_in_beside_an_onboarded_cluster() {
    let dir = TempDir::new().unwrap();
    let by_hand = Cluster::new(dir.path(), "lab", "acme/record").await;
    let prod = Cluster::new(dir.path(), "prod", "acme/prod").await;
    let machine = Machine {
        home: TempDir::new().unwrap(),
        read: Mutex::default(),
    };
    // As the onboarding of prod leaves it.
    onboarded(machine.home.path(), "prod", "acme/prod", &prod);
    let context = json!({ "cluster": "prod", "record": "acme/prod", "clientId": "Iv1.tenir-prod" });
    std::fs::write(machine.path("context.json"), context.to_string()).unwrap();
    let of_prod = sign_in("prod").replace("avery", "bob");
    std::fs::write(machine.path("login.json"), &of_prod).unwrap();
    std::fs::create_dir_all(machine.path("sign-ins")).unwrap();
    let aside = machine.path("sign-ins/Iv1.tenir-lab.json");
    std::fs::write(&aside, sign_in("lab")).unwrap();

    let shell = [
        ("TENIR_GITHUB_CLIENT_ID", "Iv1.tenir-lab"),
        ("TENIR_RECORD_REPOSITORY", "acme/record"),
    ];
    let hold = "hold --cluster lab";
    let said = machine.types_with(hold, Some(&by_hand), &shell).await;
    assert_eq!(said.status, 2, "{}", said.err);
    assert!(said.err.contains("as avery."), "{}", said.err);

    // Without one, the command that gets it is named, and prod's is not used.
    std::fs::remove_file(&aside).unwrap();
    let said = machine.types_with(hold, Some(&by_hand), &shell).await;
    assert_eq!(said.status, 1);
    assert!(
        said.err.contains(
            "not signed in through the app that TENIR_GITHUB_CLIENT_ID names: run tenir login"
        ),
        "{}",
        said.err
    );

    Mock::given(path("/login/device/code"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "device_code": "device-1", "user_code": "ABCD-1234",
            "verification_uri": "https://github.com/login/device", "expires_in": 900, "interval": 0,
        })))
        .with_priority(1)
        .mount(&by_hand.github)
        .await;
    Mock::given(path("/login/oauth/access_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "avery-token", "token_type": "bearer",
        })))
        .with_priority(1)
        .mount(&by_hand.github)
        .await;
    let login = format!("login --github {}", by_hand.github.uri());
    let said = machine.types_with(&login, Some(&by_hand), &shell).await;
    assert_eq!(said.status, 0, "{}", said.err);
    assert_eq!(machine.read("login.json")["login"], "bob", "prod's");
    let said = machine.types_with(hold, Some(&by_hand), &shell).await;
    assert!(said.err.contains("as avery."), "{}", said.err);

    // And one for prod leaves the other one's.
    let login = format!("{login} --cluster prod");
    let said = machine.types_with(&login, Some(&by_hand), &shell).await;
    assert_eq!(said.status, 0, "{}", said.err);
    assert_eq!(machine.read("login.json")["clientId"], "Iv1.tenir-prod");
    let said = machine.types_with(hold, Some(&by_hand), &shell).await;
    assert!(said.err.contains("as avery."), "{}", said.err);

    // A shell that names the record alone goes with prod's sign-in, and a
    // record that it cannot read says how to get one of its own.
    let shell = [("TENIR_RECORD_REPOSITORY", "acme/elsewhere")];
    let said = machine
        .types_with("retire growth/notes", Some(&by_hand), &shell)
        .await;
    assert_eq!(said.status, 1);
    assert!(
        said.err
            .contains("acme/elsewhere was asked for with your sign-in for prod")
            && said.err.contains("TENIR_GITHUB_CLIENT_ID"),
        "{}",
        said.err
    );
}

/// Signed out of a cluster, no command acts on it in the person's name: not
/// with a sign-in through an app that this machine does not know either.
#[tokio::test(flavor = "multi_thread")]
async fn signed_out_of_a_cluster_no_sign_in_is_left_for_it() {
    let dir = TempDir::new().unwrap();
    let lab = Cluster::new(dir.path(), "lab", "acme/record").await;
    let prod = Cluster::new(dir.path(), "prod", "acme/prod").await;
    let machine = Machine {
        home: TempDir::new().unwrap(),
        read: Mutex::default(),
    };
    onboarded(machine.home.path(), "lab", "acme/record", &lab);
    onboarded(machine.home.path(), "prod", "acme/prod", &prod);
    let context = json!({ "cluster": "lab", "record": "acme/record", "clientId": "Iv1.tenir-lab" });
    std::fs::write(machine.path("context.json"), context.to_string()).unwrap();
    std::fs::write(machine.path("login.json"), sign_in("another")).unwrap();
    std::fs::create_dir_all(machine.path("sign-ins")).unwrap();
    for cluster in ["lab", "prod"] {
        std::fs::write(
            machine.path(&format!("sign-ins/Iv1.tenir-{cluster}.json")),
            sign_in(cluster),
        )
        .unwrap();
    }
    // Another cluster's leaves the current one's.
    let said = machine.types("logout --cluster prod", None).await;
    assert_eq!(said.out, "Signed out of prod.\n");
    assert!(machine.path("login.json").exists());

    let said = machine.types("logout --cluster lab", None).await;
    assert_eq!(said.out, "Signed out of lab.\n");
    let said = machine.types("hold --cluster lab", Some(&lab)).await;
    assert_eq!(said.status, 1, "{}", said.err);
    assert!(
        said.err.contains("you are not signed in for lab"),
        "{}",
        said.err
    );
    lab.hub(|hub| assert_eq!(hub.pulls.len(), 0));

    // Nor does one through another app pass for the cluster's.
    let typed = "login --cluster lab --client-id Iv1.other";
    let said = machine.types(typed, None).await;
    assert_eq!((said.status, said.out.as_str()), (1, ""));
    assert!(
        said.err.contains("lab's app is Iv1.tenir-lab"),
        "{}",
        said.err
    );
}

/// Automation that says all of it on the command line needs no home.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_line_that_says_everything_needs_no_home() {
    let dir = TempDir::new().unwrap();
    let lab = Cluster::new(dir.path(), "lab", "acme/record").await;
    let (keeper, github) = (lab.keeper.uri(), lab.github.uri());
    for (args, status) in [
        (format!("status --keeper {keeper}"), 0),
        (
            format!("hold --cluster lab --repo acme/record --as avery --api {github}"),
            2,
        ),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tenir"));
        command
            .args(args.split(' '))
            .env_clear()
            .env("TENIR_GITHUB_TOKEN", "avery-token");
        let out = tokio::task::spawn_blocking(move || command.output().unwrap())
            .await
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(status), "{args}: {said}");
    }
}
