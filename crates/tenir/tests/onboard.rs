// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir onboard` against stand-ins: of `gh` on the PATH, and of no
//! other program but the one that opens a page, of GitHub's API, of a cluster that answers a read-only account, and of a
//! registry. `discover` sends no request that writes, runs no program but
//! the reads, and leaves nothing on the machine; the plan lists every step,
//! and a run records the choices and goes on from where it stopped.

#[path = "../../tenir-oci/tests/support/mod.rs"]
mod support;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use support::Served;
use tempfile::TempDir;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The token the stand-in `gh` gives, shaped as GitHub's are.
const TOKEN: &str = "gho_StandInTokenNeverToBePrinted000000000";
const RECORDED_CLUSTER: &str =
    include_str!("../../tenir-cluster/tests/fixtures/ax-e2e/responses.json");

/// A machine: a PATH holding stand-ins alone, a HOME, and Tenir's folder.
struct Machine {
    dir: TempDir,
    /// Where the step `sample` reaches registries, as
    /// `TENIR_SAMPLE_ENDPOINTS` says.
    endpoints: std::sync::Mutex<String>,
    /// Whether onboarding opens for models, whatever this build serves.
    models: bool,
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

impl Machine {
    fn new() -> Self {
        let dir = TempDir::new().expect("temp dir");
        for sub in ["bin", "home", "tenir"] {
            std::fs::create_dir_all(dir.path().join(sub)).expect("folder");
        }
        Self {
            dir,
            endpoints: std::sync::Mutex::default(),
            models: false,
        }
    }

    fn path(&self, sub: &str) -> PathBuf {
        self.dir.path().join(sub)
    }

    fn script(&self, name: &str, body: &str) {
        let file = self.path("bin").join(name);
        let log = quoted(&self.path(&format!("{name}.log")).display().to_string());
        // Shell built-ins alone: the PATH holds nothing else.
        std::fs::write(
            &file,
            format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> {log}\n{body}"),
        )
        .expect("script");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    fn gh(&self, signed_in: bool) {
        let token = if signed_in {
            format!("printf '%s\\n' {}; exit 0", quoted(TOKEN))
        } else {
            "printf 'no oauth token found for github.com\\n' >&2; exit 1".to_owned()
        };
        // What `gh secret set NAME` reads on its standard input, kept as
        // gh-secret-NAME.
        let secret = format!(
            "{}-\"$3\"",
            quoted(&self.path("gh-secret").display().to_string())
        );
        self.script(
            "gh",
            &format!(
                "case \"$1\" in\n  --version) printf 'gh version 2.105.0 (stand-in)\\n'; exit 0 ;;\n  auth) {token} ;;\n  secret) while IFS= read -r line || [ -n \"$line\" ]; do printf '%s\\n' \"$line\"; done > {secret}; exit 0 ;;\nesac\nexit 2\n"
            ),
        );
    }

    fn kubeconfig(&self, server: &MockServer) -> PathBuf {
        let file = self.path("kubeconfig");
        let config = json!({
            "apiVersion": "v1", "kind": "Config",
            "clusters": [{ "name": "kind-tenir", "cluster": { "server": server.uri() } }],
            "contexts": [
                { "name": "kind-tenir", "context": { "cluster": "kind-tenir", "user": "reader" } },
                { "name": "gke_acme_prod", "context": { "cluster": "kind-tenir", "user": "reader" } },
            ],
            "users": [{ "name": "reader", "user": { "token": "read-only-account" } }],
            "current-context": "kind-tenir",
        });
        std::fs::write(&file, serde_json::to_vec(&config).expect("JSON")).expect("kubeconfig");
        file
    }

    fn tenir(&self, args: &[&str], kubeconfig: Option<&Path>) -> Output {
        self.command(args, kubeconfig).output().expect("tenir runs")
    }

    fn command(&self, args: &[&str], kubeconfig: Option<&Path>) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tenir"));
        command
            .args(args)
            .env_clear()
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("TENIR_HOME", self.path("tenir"));
        let endpoints = self.endpoints.lock().expect("the endpoints").clone();
        if !endpoints.is_empty() {
            command.env("TENIR_SAMPLE_ENDPOINTS", endpoints);
        }
        if let Some(kubeconfig) = kubeconfig {
            command.env("KUBECONFIG", kubeconfig);
        }
        if self.models {
            command.env("TENIR_TEST_MODELS", "1");
        }
        command
    }

    fn log(&self, program: &str) -> Vec<String> {
        std::fs::read_to_string(self.path(&format!("{program}.log")))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Every file under Tenir's folder.
    fn written(&self) -> Vec<PathBuf> {
        fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("read dir").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, found);
                }
                found.push(path);
            }
        }
        let mut found = Vec::new();
        walk(&self.path("tenir"), &mut found);
        found
    }
}

/// A stand-in of GitHub for alice: a plain `gh auth login`, GitHub Pro,
/// no organisation, no record and no apps yet.
async fn github() -> MockServer {
    github_with("repo, read:org, gist, workflow").await
}

/// The same, with the token's scopes as given.
async fn github_with(scopes: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-oauth-scopes", scopes)
                .set_body_json(json!({ "login": "alice", "plan": null })),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/user/memberships/orgs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/user/repos"))
        .and(query_param("visibility", "private"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "full_name": "alice/notes", "fork": false, "private": true, "owner": { "login": "alice" }, "default_branch": "main" },
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/alice/notes/rules/branches/main"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    // Anything else, the record and the apps' bots, is not there: 404.
    server
}

/// The recorded responses, with none of the workloads and the pods of Agent
/// Substrate and AX that ran on the cluster recorded: onboarding starts
/// without them.
fn responses_without_the_platform() -> serde_json::Map<String, Value> {
    let mut responses: serde_json::Map<String, Value> =
        serde_json::from_str(RECORDED_CLUSTER).expect("recorded responses");
    let theirs = ["ate-system", "ax-system"];
    for (at, body) in &mut responses {
        if theirs
            .iter()
            .any(|ns| at.starts_with(&format!("/apis/apps/v1/namespaces/{ns}/")))
        {
            body["items"] = json!([]);
        } else if at.starts_with("/api/v1/pods?") {
            body["items"].as_array_mut().expect("pods").retain(|pod| {
                !theirs.contains(&pod["metadata"]["namespace"].as_str().expect("a namespace"))
            });
        }
    }
    responses
}

/// A cluster that answers the recorded responses of a kind cluster, to
/// GETs alone.
async fn cluster() -> MockServer {
    let server = MockServer::start().await;
    let responses = responses_without_the_platform();
    for (key, body) in responses {
        if key.starts_with('_') {
            continue;
        }
        let (at, query) = key.split_once('?').unwrap_or((key.as_str(), ""));
        let mut mock = Mock::given(method("GET")).and(path(at));
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (name, value) = pair.split_once('=').expect("name=value");
            mock = mock.and(query_param(name, value));
        }
        mock.respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
    }
    push_secret_there(&server).await;
    server
}

/// The registry's push Secret, by the name onboarding takes by default.
const PUSH_SECRET_PATH: &str = "/api/v1/namespaces/tenir-system/secrets/tenir-registry-push";

/// The push Secret the person made for the registry before onboarding,
/// which the cluster serves by its metadata alone.
async fn push_secret_there(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path(PUSH_SECRET_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "apiVersion": "meta.k8s.io/v1",
            "kind": "PartialObjectMetadata",
            "metadata": { "name": "tenir-registry-push", "namespace": "tenir-system" },
        })))
        .mount(server)
        .await;
}

/// A registry that has no image yet and lets anyone pull.
async fn registry() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "errors": [{ "code": "MANIFEST_UNKNOWN", "message": "manifest unknown" }],
        })))
        .mount(&server)
        .await;
    server
}

async fn only_reads(server: &MockServer, what: &str) {
    let requests = server.received_requests().await.expect("recorded");
    assert!(!requests.is_empty(), "{what} was read");
    for r in requests {
        assert!(
            matches!(r.method.as_str(), "GET" | "HEAD"),
            "{what} saw {} {}",
            r.method,
            r.url
        );
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("UTF-8")
}

fn parsed(output: &Output) -> Value {
    serde_json::from_str(&stdout(output)).unwrap_or_else(|e| {
        panic!(
            "{e}: {}\n{}",
            stdout(output),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn finding<'a>(report: &'a Value, id: &str) -> &'a Value {
    report["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .find(|f| f["id"] == id)
        .unwrap_or_else(|| panic!("no finding {id}: {report:#}"))
}

fn ids(values: &Value) -> Vec<String> {
    values
        .as_array()
        .expect("a list")
        .iter()
        .map(|v| {
            v.as_str()
                .map_or_else(|| v["id"].as_str().expect("id").to_owned(), str::to_owned)
        })
        .collect()
}

#[tokio::test]
async fn discover_only_reads_and_writes_nothing() {
    let github = github().await;
    let cluster = cluster().await;
    let registry = registry().await;
    let machine = Machine::new();
    let named = format!("localhost:{}/acme", registry.address().port());
    machine.gh(true);
    let kubeconfig = machine.kubeconfig(&cluster);
    // A GKE cluster's context is a context like any other.
    let args = [
        "onboard",
        "discover",
        "--context",
        "gke_acme_prod",
        "--registry",
        &named,
        "--api",
        &github.uri(),
    ];

    let mut json = args.to_vec();
    json.push("--json");
    let output = machine.tenir(&json, Some(&kubeconfig));
    let report = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{report:#}");
    for id in [
        "github.cli",
        "github.scopes",
        "github.owner",
        "github.rulesets",
        "cluster.context",
    ] {
        assert_eq!(finding(&report, id)["status"], "found", "{id}: {report:#}");
    }
    // What preflight could not check is no pass, and holds no step back.
    let preflight = finding(&report, "cluster.preflight");
    assert_eq!(preflight["status"], "unknown", "{report:#}");
    // The database's volume is a choice, with its size and its flag.
    let volume = finding(&report, "cluster.database-volume");
    assert_eq!(volume["status"], "choose", "{report:#}");
    assert_eq!(
        volume["choice"],
        json!({ "flag": "--database-volume-size", "default": "500Gi", "options": [] })
    );
    // The stand-in registry is on this machine, which GitHub's runners
    // cannot reach and need not: the keeper reads the images.
    let named = finding(&report, "registry.named");
    assert_eq!(named["status"], "found", "{report:#}");
    for id in ["github.record", "github.apps"] {
        assert_eq!(finding(&report, id)["status"], "missing");
        assert_eq!(finding(&report, id)["fixBy"], "onboard");
    }
    assert_eq!(report["summary"]["blocking"], 0);
    assert_eq!(report["observed"]["cluster"]["preflight"]["notMet"], 0);
    assert_eq!(
        ids(&report["observed"]["cluster"]["contexts"]
            .as_array()
            .expect("contexts")
            .iter()
            .map(|c| c["name"].clone())
            .collect()),
        ["kind-tenir", "gke_acme_prod"]
    );
    assert_eq!(report["observed"]["cluster"]["context"], "gke_acme_prod");

    // No request that writes reached GitHub, the cluster or the registry.
    only_reads(&github, "GitHub").await;
    only_reads(&cluster, "the cluster").await;
    only_reads(&registry, "the registry").await;
    // The programs ran their reads alone.
    for line in machine.log("gh") {
        assert!(
            ["--version", "auth token --hostname github.com"].contains(&line.as_str()),
            "gh {line}"
        );
    }
    assert!(machine.log("gh").len() == 2);
    // And nothing was written on the machine: no state, no folder.
    assert_eq!(machine.written(), Vec::<PathBuf>::new());
    assert_eq!(report["state"]["exists"], false);
    assert!(
        !stdout(&output).contains(TOKEN),
        "the token is never printed"
    );

    // The text says the same.
    let output = machine.tenir(&args, Some(&kubeconfig));
    let text = stdout(&output);
    assert!(
        text.contains("  unknown  tenir preflight on gke_acme_prod: ")
            && text.contains(" unknown: Tenir could not check ")
            && text.contains("agent-substrate/default-storage-class")
            && text.contains("\n           next: tenir preflight --context gke_acme_prod says how to check each; onboarding goes on without it\n"),
        "{text}"
    );
    assert!(
        text.contains("  choose   Agent Substrate's database will ask for a volume of 500Gi. Tenir cannot know whether the quota on the cluster's disks allows it.\n           --database-volume-size: 500Gi by default\n"),
        "{text}"
    );
    // A size given is told as the one chosen.
    let mut sized = args.to_vec();
    sized.extend(["--database-volume-size", "100Gi"]);
    let text = stdout(&machine.tenir(&sized, Some(&kubeconfig)));
    assert!(
        text.contains("  found    Agent Substrate's database will ask for a volume of 100Gi. Tenir cannot know whether the quota on the cluster's disks allows it. You chose this size.\n"),
        "{text}"
    );
    assert!(text.contains("  missing  alice/tenir-record is not there yet.\n           next: the step record creates it, private\n"), "{text}");
    assert!(!text.contains(TOKEN));
    assert_eq!(machine.written(), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn gh_signed_out_is_named_with_its_fix() {
    let machine = Machine::new();
    machine.gh(false);
    let output = machine.tenir(
        &[
            "onboard",
            "discover",
            "--json",
            "--api",
            "http://127.0.0.1:9",
        ],
        None,
    );
    let report = parsed(&output);
    assert_eq!(output.status.code(), Some(2));
    let cli = finding(&report, "github.cli");
    assert_eq!(cli["status"], "missing");
    assert_eq!(cli["fix"], "gh auth login");
    std::fs::remove_file(machine.path("bin/gh")).expect("remove gh");
    let output = machine.tenir(&["onboard", "discover", "--json"], None);
    let report = parsed(&output);
    assert!(
        finding(&report, "github.cli")["fix"]
            .as_str()
            .expect("fix")
            .starts_with("install gh")
    );
}

#[tokio::test]
async fn with_only_gh_every_step_is_planned_and_a_run_goes_on_from_where_it_stopped() {
    let github = github().await;
    let machine = Machine::new();
    machine.gh(true);
    let api = github.uri();

    let output = machine.tenir(&["onboard", "discover", "--json", "--api", &api], None);
    let report = parsed(&output);
    // No kubeconfig and no registry: both are the person's to give.
    assert_eq!(output.status.code(), Some(2), "{report:#}");
    let steps = report["plan"]["steps"].as_array().expect("steps");
    assert_eq!(
        ids(&report["plan"]["steps"]),
        [
            "owner",
            "repository",
            "cluster",
            "team",
            "preflight",
            "record",
            "verify-app",
            "verify-install",
            "tenir-app",
            "tenir-install",
            "images",
            "gate",
            "install",
            "context",
            "sample",
            "build",
            "placement",
            "kept",
        ]
    );
    assert_eq!(steps.iter().filter(|s| s["by"] == "click").count(), 4);
    assert_eq!(steps.iter().filter(|s| s["by"] == "choose").count(), 4);
    assert!(
        steps.iter().all(|s| s["built"] == true),
        "every step is built"
    );
    assert_eq!(report["plan"]["chosen"]["owner"], "alice");
    assert_eq!(report["plan"]["chosen"]["repository"], "tenir-record");
    assert_eq!(report["plan"]["chosen"]["cluster"], "tenir");
    assert_eq!(report["plan"]["chosen"]["team"], "growth");
    assert_eq!(machine.written(), Vec::<PathBuf>::new());

    // A run records the four choices, then stops at preflight, which waits
    // for a context of the person's cluster and a registry: there is none.
    let output = machine.tenir(&["onboard", "--json", "--api", &api], None);
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(2), "{ran:#}");
    assert_eq!(
        ids(&ran["done"]),
        ["owner", "repository", "cluster", "team"]
    );
    assert_eq!(ran["stopped"]["step"], "preflight");
    assert_eq!(ran["stopped"]["reason"], "waits");
    assert_eq!(
        ids(&ran["stopped"]["fixes"]),
        ["cluster.context", "registry.named"],
        "{ran:#}"
    );
    let state_path = machine.path("tenir/onboard/tenir.json");
    assert_eq!(ran["state"]["path"], state_path.display().to_string());
    let mode = |p: &Path| std::fs::metadata(p).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode(&state_path), 0o600);
    assert_eq!(mode(&machine.path("tenir/onboard")), 0o700);
    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_path).expect("state")).expect("JSON");
    assert_eq!(
        state["chosen"],
        json!({ "owner": "alice", "repository": "tenir-record", "team": "growth" })
    );
    assert!(
        !std::fs::read_to_string(&state_path)
            .expect("state")
            .contains(TOKEN)
    );

    // Run again, the plan leaves the done steps out.
    let output = machine.tenir(&["onboard", "discover", "--json", "--api", &api], None);
    let report = parsed(&output);
    assert_eq!(
        ids(&report["plan"]["done"]),
        ["owner", "repository", "cluster", "team"]
    );
    assert_eq!(report["plan"]["steps"][0]["id"], "preflight");
    assert_eq!(report["plan"]["steps"][0]["number"], 5);
    assert_eq!(report["plan"]["steps"].as_array().expect("steps").len(), 14);
    // And a run goes on from there, doing nothing again.
    let output = machine.tenir(&["onboard", "--json", "--api", &api], None);
    let ran = parsed(&output);
    assert_eq!(ids(&ran["done"]), Vec::<String>::new());
    assert_eq!(ran["stopped"]["step"], "preflight");

    // A choice changed before the record is made is made again, alone.
    let output = machine.tenir(
        &["onboard", "--json", "--team", "search", "--api", &api],
        None,
    );
    let ran = parsed(&output);
    assert_eq!(ids(&ran["done"]), ["team"]);
    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_path).expect("state")).expect("JSON");
    assert_eq!(state["chosen"]["team"], "search");
    let output = machine.tenir(&["onboard", "--api", &api], None);
    let text = stdout(&output);
    assert!(text.contains("4 of 18 steps done"), "{text}");
    assert!(
        text.contains(
            "Step 5 of 18, preflight (by tenir): Read the cluster tenir through its context"
        ),
        "{text}"
    );
    assert!(
        text.contains("then name its context with --context"),
        "{text}"
    );
    only_reads(&github, "GitHub").await;
}

/// The person's machine, with a cluster of their own: `gh`, and a
/// kubeconfig whose context `k3s-lab` reaches the cluster's stand-in, while
/// its current context, `minikube`, reaches nothing. No `docker` and no
/// `kind` is on the PATH: onboarding runs neither.
struct Host {
    machine: Machine,
    kubeconfig: PathBuf,
}

/// The context of the person's cluster, as the tests name it.
const CONTEXT: &str = "k3s-lab";

impl Host {
    fn new(cluster: &MockServer) -> Self {
        let machine = Machine::new();
        machine.gh(true);
        let kubeconfig = machine.path("kubeconfig");
        let config = json!({
            "apiVersion": "v1", "kind": "Config",
            "clusters": [
                { "name": "lab", "cluster": { "server": cluster.uri() } },
                { "name": "minikube", "cluster": { "server": "http://127.0.0.1:9" } },
            ],
            "contexts": [
                { "name": CONTEXT, "context": { "cluster": "lab", "user": "lab" } },
                { "name": "minikube", "context": { "cluster": "minikube", "user": "lab" } },
            ],
            "users": [{ "name": "lab", "user": { "token": "the-person-s-own" } }],
            "current-context": "minikube",
        });
        std::fs::write(&kubeconfig, config.to_string()).expect("kubeconfig");
        Self {
            machine,
            kubeconfig,
        }
    }

    fn tenir(&self, args: &[&str]) -> Output {
        self.machine.tenir(args, Some(&self.kubeconfig))
    }

    fn state(&self) -> Value {
        let text = std::fs::read_to_string(self.machine.path("tenir/onboard/tenir.json"))
            .expect("the state");
        serde_json::from_str(&text).expect("JSON")
    }
}

/// A cluster that answers the recorded responses of a cluster to GETs, its
/// nodes Ready.
async fn cluster_stand_in() -> MockServer {
    cluster_answering(responses_without_the_platform()).await
}

async fn cluster_answering(mut responses: serde_json::Map<String, Value>) -> MockServer {
    let server = MockServer::start().await;
    for node in responses["/api/v1/nodes"]["items"]
        .as_array_mut()
        .expect("nodes")
    {
        node["status"]["conditions"] = json!([{ "type": "Ready", "status": "True" }]);
    }
    for (key, body) in responses {
        if key.starts_with('_') {
            continue;
        }
        let (at, query) = key.split_once('?').unwrap_or((key.as_str(), ""));
        let mut mock = Mock::given(method("GET")).and(path(at));
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (name, value) = pair.split_once('=').expect("name=value");
            mock = mock.and(query_param(name, value));
        }
        mock.respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
    }
    push_secret_there(&server).await;
    server
}

/// The person's machine and cluster, GitHub's stand-in, a registry, and
/// the run's arguments.
struct Own {
    host: Host,
    github: MockServer,
    cluster: MockServer,
    _registry: MockServer,
    /// The registry path the person names.
    registry: String,
    api: String,
}

impl Own {
    /// Without `workflow`, so the run stops at the record, which needs it.
    async fn new() -> Self {
        let github = github_with("repo, read:org, gist").await;
        let cluster = cluster_stand_in().await;
        let registry = registry().await;
        let host = Host::new(&cluster);
        let api = github.uri();
        Self {
            host,
            github,
            cluster,
            registry: format!("localhost:{}/acme", registry.address().port()),
            _registry: registry,
            api,
        }
    }

    /// `tenir onboard --json`, with `extra`.
    fn run(&self, extra: &[&str]) -> Output {
        let mut args = vec!["onboard", "--json", "--api", &self.api];
        args.extend(extra);
        self.host.tenir(&args)
    }

    /// The cluster read through the context, and the registry named.
    fn read(&self) -> Value {
        let output = self.run(&["--context", CONTEXT, "--registry", &self.registry]);
        let ran = parsed(&output);
        assert_eq!(
            ids(&ran["done"]).last().map(String::as_str),
            Some("preflight"),
            "{ran:#}\n{}",
            both(&output)
        );
        ran
    }
}

#[tokio::test]
async fn the_context_named_is_taken_and_no_cluster_is_made() {
    let own = Own::new().await;
    let ran = own.read();
    // It goes on to the record, which needs the workflow scope.
    assert_eq!(ran["stopped"]["step"], "record", "{ran:#}");
    assert_eq!(ran["stopped"]["why"], "it needs github.scopes fixed first");
    let state = own.host.state();
    assert_eq!(state["chosen"]["context"], CONTEXT, "{state:#}");
    assert_eq!(state["chosen"]["registry"], own.registry.as_str());
    let note = state["done"]["preflight"]["note"].as_str().expect("note");
    assert!(
        note.starts_with(&format!("tenir preflight on {CONTEXT}: "))
            && note.contains(" met, 0 not met, ")
            && note.contains("agent-substrate/default-storage-class"),
        "{note}"
    );
    // Reading the cluster asks nothing, and agrees to nothing.
    assert!(state["agreed"].get("cluster").is_none(), "{state:#}");
    // The cluster was only read, through the context named, not the current one.
    only_reads(&own.cluster, "the cluster").await;
    // No cluster, registry or runner was made: no docker, no kind.
    assert!(own.host.machine.log("kind").is_empty());
    assert!(!own.host.machine.path("tenir/tools").exists());
    only_reads(&own.github, "GitHub").await;

    // Discover reads the context, and names no provider.
    let output = own
        .host
        .tenir(&["onboard", "discover", "--json", "--api", &own.api]);
    let report = parsed(&output);
    assert_eq!(
        finding(&report, "cluster.context")["status"],
        "found",
        "{report:#}"
    );
    assert_eq!(finding(&report, "cluster.preflight")["status"], "unknown");
    assert_eq!(finding(&report, "registry.named")["status"], "found");
    assert_eq!(report["observed"]["cluster"]["context"], CONTEXT);
    assert!(report["observed"].get("kind").is_none(), "{report:#}");
    for f in report["findings"].as_array().expect("findings") {
        let id = f["id"].as_str().expect("id");
        assert!(!id.ends_with(".kind"), "a provider's finding: {id}");
    }
}

#[tokio::test]
async fn without_a_context_the_kubeconfig_s_current_one_is_read() {
    let own = Own::new().await;
    let output = own.run(&["--registry", &own.registry]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        both(&output).contains("tenir preflight could not read minikube: it does not answer"),
        "{}",
        both(&output)
    );
    // The run says which step failed, and why.
    let ran = parsed(&output);
    assert_eq!(ran["stopped"]["step"], "preflight", "{ran:#}");
    assert_eq!(ran["stopped"]["reason"], "failed", "{ran:#}");
    assert!(
        ran["stopped"]["why"]
            .as_str()
            .is_some_and(|why| why.contains("could not read minikube")),
        "{ran:#}"
    );
    assert!(own.host.state()["chosen"].get("context").is_none());
    // Named, the context is read, and the run goes on.
    own.read();
}

/// A step that fails tells its error, then says which step it was and where
/// the steps done are kept, as a step that waits does.
#[tokio::test]
async fn a_step_that_fails_says_where_the_steps_done_are_kept() {
    let own = Own::new().await;
    let output = own
        .host
        .tenir(&["onboard", "--api", &own.api, "--registry", &own.registry]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("tenir: tenir preflight could not read minikube: it does not answer"),
        "{stderr}"
    );
    let printed = stdout(&output);
    assert!(printed.contains(", preflight (by tenir): "), "{printed}");
    assert!(
        printed.contains(
            "\n  It failed, with the error above. Once that is fixed, run tenir onboard again.\n"
        ),
        "{printed}"
    );
    let kept = own.host.machine.path("tenir/onboard/tenir.json");
    assert!(
        printed.ends_with(&format!(
            "The steps done are kept in {}; tenir onboard goes on from there.\n",
            kept.display()
        )),
        "{printed}"
    );
    // The steps before it are kept.
    assert!(own.host.state()["done"]["team"].is_object());
}

/// A requirement of the cluster not met is the person's to meet: the step
/// `preflight` waits on them, with exit status 2, and keeps what was given,
/// so that a run again with no flags reads the cluster again.
#[tokio::test]
async fn a_requirement_not_met_waits_on_the_person() {
    let own = Own::new().await;
    // certificates.k8s.io serves certificate signing requests alone, while
    // `lacking` holds. (A scoped mock of another priority cannot stand in:
    // wiremock sorts its mocks by priority, and the guard's drop then
    // takes another mock out.)
    let lacking = Arc::new(AtomicBool::new(true));
    let mut responses: Value = serde_json::from_str(RECORDED_CLUSTER).expect("recorded responses");
    for at in [
        "/apis/certificates.k8s.io/v1",
        "/apis/certificates.k8s.io/v1beta1",
    ] {
        let served = responses[at].take();
        let mut short = served.clone();
        short["resources"]
            .as_array_mut()
            .expect("resources")
            .retain(|r| r["name"] == "certificatesigningrequests");
        let lacking = Arc::clone(&lacking);
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(move |_: &wiremock::Request| {
                let list = if lacking.load(Ordering::SeqCst) {
                    &short
                } else {
                    &served
                };
                ResponseTemplate::new(200).set_body_json(list)
            })
            .with_priority(1)
            .mount(&own.cluster)
            .await;
    }
    let output = own.run(&["--context", CONTEXT, "--registry", &own.registry]);
    assert_eq!(output.status.code(), Some(2), "{}", both(&output));
    let ran = parsed(&output);
    assert_eq!(ran["stopped"]["step"], "preflight", "{ran:#}");
    assert_eq!(ran["stopped"]["reason"], "waits", "{ran:#}");
    let why = ran["stopped"]["why"].as_str().expect("why");
    assert!(
        why.contains(&format!(
            "requirement(s) of the cluster tenir not met, through the context {CONTEXT}: "
        )) && why.contains("agent-substrate/certificate-apis: ")
            && why.ends_with(&format!(
                "; tenir preflight --context {CONTEXT} says what each needs"
            )),
        "{why}"
    );
    let state = own.host.state();
    assert!(state["done"].get("preflight").is_none(), "{state:#}");
    assert_eq!(state["chosen"]["context"], CONTEXT, "{state:#}");
    assert_eq!(state["chosen"]["registry"], own.registry.as_str());
    // Once it is met, a run again with no flags reads the cluster through
    // the context kept, and goes on.
    lacking.store(false, Ordering::SeqCst);
    let output = own.run(&[]);
    let ran = parsed(&output);
    assert_eq!(ids(&ran["done"]), ["preflight"], "{ran:#}");
    assert_eq!(ran["stopped"]["step"], "record", "{ran:#}");
}

#[tokio::test]
async fn a_context_the_kubeconfig_lacks_and_a_registry_not_named_wait_on_the_person() {
    let own = Own::new().await;
    let output = own.run(&["--context", "gke_acme_prod"]);
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(2), "{ran:#}");
    assert_eq!(ran["stopped"]["step"], "preflight");
    assert_eq!(ran["stopped"]["reason"], "waits");
    let fixes = ids(&ran["stopped"]["fixes"]);
    assert_eq!(fixes, ["cluster.context", "registry.named"], "{ran:#}");
    let text = stdout(&own.host.tenir(&[
        "onboard",
        "discover",
        "--context",
        "gke_acme_prod",
        "--api",
        &own.api,
    ]));
    assert!(
        text.contains("The kubeconfig has no context gke_acme_prod; it has k3s-lab, minikube."),
        "{text}"
    );
    assert!(text.contains("fix: name it with --registry"), "{text}");
}

#[tokio::test]
async fn a_state_from_a_release_that_made_a_kind_cluster_is_refused_with_what_to_do() {
    let own = Own::new().await;
    let at = json!({ "at": "2026-11-28T00:00:00Z" });
    let state = json!({
        "version": 1, "cluster": "tenir",
        "chosen": { "owner": "alice", "repository": "tenir-record", "team": "growth", "registryPort": 5001 },
        "done": { "owner": at, "repository": at, "cluster": at, "team": at, "kind-cluster": at },
        "kind": { "kind": "kind", "context": "kind-tenir", "network": "tenir", "registryPath": "localhost:5001/tenir" },
    });
    std::fs::create_dir_all(own.host.machine.path("tenir/onboard")).expect("onboard");
    let path = own.host.machine.path("tenir/onboard/tenir.json");
    std::fs::write(&path, state.to_string()).expect("state");
    for args in [
        vec!["onboard", "--yes", "--context", CONTEXT, "--api", &own.api],
        vec!["onboard", "down", "--yes", "--api", &own.api],
    ] {
        let output = own.host.tenir(&args);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {}", both(&output));
        let said = both(&output);
        assert!(
            said.contains(&format!(
                "{} was made by an earlier tenir onboard, which made a kind cluster and the gate's runner on this machine: take them down with that release's tenir onboard down, then move {} away",
                path.display(),
                path.display()
            )),
            "{args:?}: {said}"
        );
    }
    assert!(
        own.cluster
            .received_requests()
            .await
            .expect("recorded")
            .is_empty()
    );
    assert!(own.host.machine.log("kind").is_empty());
}

#[tokio::test]
async fn another_registry_is_refused_once_the_record_names_one() {
    let own = Own::new().await;
    own.read();
    // Before the record, another registry is read again by preflight.
    let other = own.registry.replace("/acme", "/other");
    let output = own.run(&["--registry", &other]);
    let ran = parsed(&output);
    assert_eq!(ids(&ran["done"]), ["preflight"], "{ran:#}");
    assert_eq!(own.host.state()["chosen"]["registry"], other.as_str());
    // Once the record names it, it is refused, with the reason.
    let path = own.host.machine.path("tenir/onboard/tenir.json");
    let mut state = own.host.state();
    state["done"]["record"] = json!({ "at": "2026-11-28T00:00:00Z" });
    std::fs::write(&path, state.to_string()).expect("state");
    let output = own.run(&["--registry", &own.registry]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        both(&output).contains(&format!(
            "--registry {}: the record's charter of tenir names the registry {other}, which Tenir pushes wrapped images to: change it in a pull request to the charter",
            own.registry
        )),
        "{}",
        both(&output)
    );
}

/// The Secret the settings for snapshots name, which the person makes.
const SNAPSHOT_SECRET: &str = "snapshot-keys";
const SNAPSHOT_SECRET_PATH: &str = "/api/v1/namespaces/ate-system/secrets/snapshot-keys";

/// The flags of Agent Substrate's settings for snapshots, an S3 store's,
/// and the Secret they name.
fn storage_flags(location: &str) -> Vec<String> {
    [
        "--snapshot-setting",
        &format!("storage.snapshotLocation={location}"),
        "--snapshot-plugin-env",
        "ATE_STORAGE_BACKEND=s3",
        "--snapshot-plugin-env",
        "AWS_ENDPOINT_URL=https://objects.example.com",
        "--snapshot-secret",
        SNAPSHOT_SECRET,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The cluster answers that the Secret is there, with its metadata alone.
async fn secret_there(cluster: &MockServer) {
    Mock::given(method("GET"))
        .and(path(SNAPSHOT_SECRET_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "apiVersion": "meta.k8s.io/v1",
            "kind": "PartialObjectMetadata",
            "metadata": { "name": SNAPSHOT_SECRET, "namespace": "ate-system" },
        })))
        .mount(cluster)
        .await;
}

#[tokio::test]
async fn the_settings_for_snapshots_are_judged_and_kept_and_the_secret_read_by_its_metadata() {
    let own = Own::new().await;
    secret_there(&own.cluster).await;
    let flags = storage_flags("s3://snapshots/");
    let mut args = vec!["--context", CONTEXT, "--registry", own.registry.as_str()];
    args.extend(flags.iter().map(String::as_str));
    let output = own.run(&args);
    let ran = parsed(&output);
    assert_eq!(
        ids(&ran["done"]).last().map(String::as_str),
        Some("preflight"),
        "{ran:#}\n{}",
        both(&output)
    );
    let state = own.host.state();
    assert_eq!(
        state["chosen"]["snapshotStorage"],
        json!({
            "settings": { "storage.snapshotLocation": "s3://snapshots/" },
            "plugin": {
                "ATE_STORAGE_BACKEND": "s3",
                "AWS_ENDPOINT_URL": "https://objects.example.com",
            },
            "secret": SNAPSHOT_SECRET,
        }),
        "{state:#}"
    );
    // The Secret was asked for its metadata alone, never its data.
    let asked: Vec<_> = own
        .cluster
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.url.path() == SNAPSHOT_SECRET_PATH)
        .collect();
    assert!(!asked.is_empty());
    for request in &asked {
        let accept = request
            .headers
            .get("accept")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(accept.contains("as=PartialObjectMetadata"), "{accept}");
    }
    only_reads(&own.cluster, "the cluster").await;
    // Once the record's charter names the storage, other settings are refused.
    let path = own.host.machine.path("tenir/onboard/tenir.json");
    let mut state = own.host.state();
    state["done"]["record"] = json!({ "at": "2026-11-28T00:00:00Z" });
    std::fs::write(&path, state.to_string()).expect("state");
    let other = storage_flags("s3://other-snapshots/");
    let output = own.run(&other.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        both(&output).contains(
            "--snapshot-setting: the record's charter of tenir names the snapshot storage"
        ),
        "{}",
        both(&output)
    );
}

#[tokio::test]
async fn a_secret_not_there_waits_with_the_commands_that_make_it_and_wrong_settings_stop_all() {
    let own = Own::new().await;
    let flags = storage_flags("s3://snapshots/");
    let mut args = vec!["--context", CONTEXT, "--registry", own.registry.as_str()];
    args.extend(flags.iter().map(String::as_str));
    let output = own.run(&args);
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(2), "{ran:#}\n{}", both(&output));
    assert_eq!(ran["stopped"]["step"], "preflight", "{ran:#}");
    assert_eq!(ran["stopped"]["reason"], "waits", "{ran:#}");
    let why = ran["stopped"]["why"].as_str().unwrap_or_default();
    assert!(
        why.starts_with("the Secret snapshot-keys that the settings for snapshots name is not in ate-system yet")
            && why.contains(&format!(
                "kubectl --context {CONTEXT} -n ate-system create secret generic snapshot-keys --from-env-file=<your file>"
            )),
        "{why}"
    );
    only_reads(&own.cluster, "the cluster").await;

    assert!(
        why.contains("plain NAME=value lines, with no quotes and no export"),
        "{why}"
    );
    // The settings given are kept, so that the run again with no flags, as
    // the wait says, goes on with them once the Secret is there.
    assert_eq!(
        own.host.state()["chosen"]["snapshotStorage"]["secret"],
        SNAPSHOT_SECRET
    );
    secret_there(&own.cluster).await;
    let output = own.run(&[]);
    let ran = parsed(&output);
    assert_eq!(
        ids(&ran["done"]).last().map(String::as_str),
        Some("preflight"),
        "{ran:#}\n{}",
        both(&output)
    );
    assert_eq!(
        own.host.state()["chosen"]["snapshotStorage"]["settings"]["storage.snapshotLocation"],
        "s3://snapshots/"
    );

    // Settings without where snapshots go are refused before any step.
    let output = own.run(&["--snapshot-setting", "storage.bucketName=snapshots"]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        both(&output).contains("--snapshot-setting: storage.snapshotLocation is missing"),
        "{}",
        both(&output)
    );
}

/// The state that the `tenir onboard` of 0.8.0 or 0.8.1 left after its step preflight,
/// with a bucket and its keys' file, and the step record done or not.
fn as_0_8_0_left_it(own: &Own, recorded: bool) {
    let path = own.host.machine.path("tenir/onboard/tenir.json");
    let mut state = own.host.state();
    state["chosen"]["snapshot"] = json!({
        "endpoint": "https://objects.example.com",
        "bucket": "acme-snapshots",
        "region": "us-east-1",
        "keys": "/home/alice/snapshot-keys.env",
    });
    if recorded {
        state["done"]["record"] = json!({ "at": "2026-11-28T00:00:00Z" });
    }
    std::fs::write(&path, state.to_string()).expect("state");
}

#[tokio::test]
async fn a_bucket_kept_by_0_8_0_stops_onboarding_with_what_to_give_instead() {
    let own = Own::new().await;
    own.read();
    as_0_8_0_left_it(&own, false);
    let output = own.run(&[]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    let said = both(&output);
    for line in [
        "keeps the bucket acme-snapshots at https://objects.example.com and its keys' file /home/alice/snapshot-keys.env, which this release no longer reads",
        &format!(
            "kubectl --context {CONTEXT} -n ate-system create secret generic snapshot-keys --from-env-file=/home/alice/snapshot-keys.env"
        ),
        "tenir onboard --snapshot-setting storage.snapshotLocation=s3://acme-snapshots/ --snapshot-setting storage.bucketName=acme-snapshots --snapshot-plugin-env ATE_STORAGE_BACKEND=s3 --snapshot-plugin-env AWS_ENDPOINT_URL=https://objects.example.com --snapshot-plugin-env AWS_REGION=us-east-1 --snapshot-plugin-env AWS_S3_USE_PATH_STYLE=true --snapshot-secret snapshot-keys",
    ] {
        assert!(said.contains(line), "{line}\n{said}");
    }
    // Given the settings, it goes on, and the bucket of 0.8.0 or 0.8.1 is gone.
    secret_there(&own.cluster).await;
    let flags = storage_flags("s3://acme-snapshots/");
    let output = own.run(&flags.iter().map(String::as_str).collect::<Vec<_>>());
    let ran = parsed(&output);
    assert_eq!(
        ids(&ran["done"]).last().map(String::as_str),
        Some("preflight"),
        "{ran:#}\n{}",
        both(&output)
    );
    let state = own.host.state();
    assert!(state["chosen"].get("snapshot").is_none(), "{state:#}");
    assert!(
        state["chosen"].get("snapshotStorage").is_some(),
        "{state:#}"
    );
}

#[tokio::test]
async fn a_bucket_that_a_charter_of_0_8_0_names_is_checked_for_its_secret() {
    let own = Own::new().await;
    own.read();
    as_0_8_0_left_it(&own, true);
    let output = own.run(&[]);
    let said = both(&output);
    assert!(!said.contains("no longer reads"), "{said}");
    // Preflight asked for that form's Secret, by its metadata alone.
    let asked: Vec<_> = own
        .cluster
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.url.path() == "/api/v1/namespaces/ate-system/secrets/ate-snapshot-store-keys")
        .collect();
    assert!(!asked.is_empty(), "{said}");
    for request in &asked {
        let accept = request
            .headers
            .get("accept")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(accept.contains("as=PartialObjectMetadata"), "{accept}");
    }
    only_reads(&own.cluster, "the cluster").await;
}

#[tokio::test]
async fn the_nodes_image_credential_provider_is_kept_and_takes_both_paths_or_neither() {
    const CONFIG: &str = "--image-credential-provider-config";
    const BIN_DIR: &str = "--image-credential-provider-bin-dir";
    let own = Own::new().await;
    // One path without the other, or one that is not a path on the nodes,
    // is refused before any step.
    for (args, why) in [
        (&[CONFIG, "/etc/providers.yaml"][..], BIN_DIR),
        (&[BIN_DIR, "/opt/bin"][..], CONFIG),
        (
            &[CONFIG, "/etc/providers.yaml", BIN_DIR, "opt/bin"][..],
            "--image-credential-provider-bin-dir: \"opt/bin\" is not a path on the nodes",
        ),
    ] {
        let output = own.run(args);
        assert!(!output.status.success(), "{args:?}");
        assert!(both(&output).contains(why), "{args:?}: {}", both(&output));
        assert!(!own.host.machine.path("tenir/onboard/tenir.json").exists());
    }

    let given = [CONFIG, "/etc/providers.yaml", BIN_DIR, "/opt/bin"];
    let mut args = vec!["--context", CONTEXT, "--registry", own.registry.as_str()];
    let ran = parsed(&own.run(&args));
    assert_eq!(
        ids(&ran["done"]).last().map(String::as_str),
        Some("preflight"),
        "{ran:#}"
    );
    assert!(
        own.host.state()["chosen"]
            .get("imageCredentialProvider")
            .is_none()
    );
    // Given later, the step preflight is done again and keeps it, and a run
    // without the flags does not lose it.
    args.extend(given);
    own.run(&args);
    own.run(&[]);
    assert_eq!(
        own.host.state()["chosen"]["imageCredentialProvider"],
        json!({ "config": "/etc/providers.yaml", "binDir": "/opt/bin" })
    );
    // Once the record's charter is written, another is refused.
    let path = own.host.machine.path("tenir/onboard/tenir.json");
    let mut state = own.host.state();
    state["done"]["record"] = json!({ "at": "2026-11-28T00:00:00Z" });
    std::fs::write(&path, state.to_string()).expect("state");
    let output = own.run(&[CONFIG, "/etc/other.yaml", BIN_DIR, "/opt/bin"]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        both(&output).contains(
            "--image-credential-provider-config /etc/other.yaml: the record's charter of tenir is written already"
        ),
        "{}",
        both(&output)
    );
}

#[tokio::test]
async fn another_context_is_refused_once_tenir_is_installed_through_one() {
    let own = Own::new().await;
    own.read();
    let path = own.host.machine.path("tenir/onboard/tenir.json");
    let mut state = own.host.state();
    state["done"]["install"] = json!({ "at": "2026-11-28T00:00:00Z" });
    std::fs::write(&path, state.to_string()).expect("state");
    let output = own.run(&["--context", "minikube"]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        both(&output).contains(&format!(
            "--context minikube: Tenir is installed on tenir through the context {CONTEXT}; to install it through another, take it off first: tenir onboard down --cluster tenir. Another cluster has a name of its own: tenir onboard --cluster <name> --context <context>"
        )),
        "{}",
        both(&output)
    );
    assert_eq!(own.host.state()["chosen"]["context"], CONTEXT);
}

const BY_HAND: &str = include_str!("../../../docs/guides/onboarding-by-hand.md");

/// Step 4 of onboarding by hand: the blocks of `people` and
/// `allocations` it has the person write, for a person alone, as it says:
/// "use your own login for `avery` and write `growth: [<your login>]`".
fn by_hand_charter(init: &str, login: &str) -> String {
    let at = BY_HAND
        .find("so that `people` and `allocations` read:")
        .expect("step 4 of onboarding by hand");
    let mut blocks = BY_HAND[at..]
        .split("```yaml\n")
        .skip(1)
        .map(|b| b.split("```").next().expect("a block").to_owned());
    let people = blocks
        .next()
        .expect("people")
        .replace("avery", login)
        .replace("[alice, bob]", &format!("[{login}]"));
    let allocations = blocks.next().expect("allocations");
    let replace = |text: &str, from: &str, to: &str, with: &str| {
        let start = text.find(from).expect("from");
        let end = start + text[start..].find(to).expect("to");
        format!("{}{with}{}", &text[..start], &text[end..])
    };
    let charter = replace(init, "people:\n", "mayRun:\n", &people);
    replace(
        &charter,
        "allocations:\n",
        "# What each team's",
        &allocations,
    )
}

/// GitHub's stand-in that takes the record's writes.
async fn github_taking_the_record() -> MockServer {
    github_taking_the_record_on(true).await
}

/// The same, on a plan with rulesets and environments on a private
/// repository, or on a free one without.
async fn github_taking_the_record_on(pro: bool) -> MockServer {
    let server = github().await;
    let answer = |status: u16, body: Value| ResponseTemplate::new(status).set_body_json(body);
    let repo = "/repos/alice/tenir-record";
    for (verb, at, response) in [
        (
            "GET",
            format!("{repo}/rules/branches/main"),
            if pro {
                answer(200, json!([]))
            } else {
                answer(
                    403,
                    json!({ "message": "Upgrade to GitHub Pro or make this repository public to enable this feature." }),
                )
            },
        ),
        (
            "GET",
            "/users/alice".to_owned(),
            answer(200, json!({ "login": "alice", "type": "User" })),
        ),
        (
            "POST",
            "/user/repos".to_owned(),
            answer(
                201,
                json!({ "full_name": "alice/tenir-record", "private": true, "default_branch": "main" }),
            ),
        ),
        (
            "GET",
            format!("{repo}/git/ref/heads/main"),
            answer(200, json!({ "object": { "sha": "init0" } })),
        ),
        (
            "POST",
            format!("{repo}/git/blobs"),
            answer(201, json!({ "sha": "blob0" })),
        ),
        (
            "POST",
            format!("{repo}/git/trees"),
            answer(201, json!({ "sha": "tree1" })),
        ),
        (
            "POST",
            format!("{repo}/git/commits"),
            answer(201, json!({ "sha": "c0ffee0c0ffee0c0ffee" })),
        ),
        (
            "PATCH",
            format!("{repo}/git/refs/heads/main"),
            answer(200, json!({ "ref": "refs/heads/main" })),
        ),
    ] {
        Mock::given(method(verb))
            .and(path(at))
            .respond_with(response)
            .mount(&server)
            .await;
    }
    server
}

fn bodies(requests: &[wiremock::Request], verb: &str, at: &str) -> Vec<Value> {
    requests
        .iter()
        .filter(|r| r.method.as_str() == verb && r.url.path() == at)
        .map(|r| serde_json::from_slice(&r.body).expect("a JSON body"))
        .collect()
}

#[tokio::test]
async fn the_record_asks_first_then_is_what_the_quickstart_makes_by_hand() {
    let github = github_taking_the_record().await;
    let cluster = cluster_stand_in().await;
    let registry = registry().await;
    let port = registry.address().port();
    let host = Host::new(&cluster);
    let api = github.uri();
    // Preflight read the person's cluster through their context.
    let at = json!({ "at": "2026-11-28T00:00:00Z" });
    let state = json!({
        "version": 1, "cluster": "tenir",
        "chosen": {
            "owner": "alice", "repository": "tenir-record", "team": "growth",
            "context": CONTEXT, "registry": format!("localhost:{port}/tenir"),
            "imageCredentialProvider": { "config": "/etc/providers.yaml", "binDir": "/opt/bin" },
        },
        "done": { "owner": at, "repository": at, "cluster": at, "team": at, "preflight": at },
    });
    std::fs::create_dir_all(host.machine.path("tenir/onboard")).expect("onboard");
    std::fs::write(
        host.machine.path("tenir/onboard/tenir.json"),
        state.to_string(),
    )
    .expect("state");

    // Before its first change on GitHub, it asks.
    let output = host.tenir(&["onboard", "--json", "--api", &api]);
    let ran = parsed(&output);
    assert_eq!(ran["stopped"]["step"], "record", "{ran:#}");
    assert_eq!(
        ran["stopped"]["why"],
        "it asks first: Create the private repository alice/tenir-record on GitHub, with the charter of tenir as its first commit? Run tenir onboard --yes once you agree"
    );
    only_reads(&github, "GitHub").await;

    // With the person's word, the record.
    let output = host.tenir(&[
        "onboard",
        "--json",
        "--yes",
        "--stop-after",
        "record",
        "--api",
        &api,
    ]);
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{ran:#}");
    assert_eq!(ids(&ran["done"]), ["record"], "{ran:#}");
    assert!(
        ran["stopped"].is_null(),
        "it stops where it was asked: {ran:#}"
    );
    let requests = github.received_requests().await.expect("recorded");
    let created = bodies(&requests, "POST", "/user/repos");
    assert_eq!(created.len(), 1);
    assert_eq!(created[0]["name"], "tenir-record");
    assert_eq!(created[0]["private"], true);
    assert_eq!(created[0]["auto_init"], true);
    let blobs = bodies(&requests, "POST", "/repos/alice/tenir-record/git/blobs");
    let trees = bodies(&requests, "POST", "/repos/alice/tenir-record/git/trees");
    assert_eq!(trees.len(), 1);
    let entries = trees[0]["tree"].as_array().expect("entries");
    assert_eq!(entries.len(), blobs.len());
    let committed: Vec<(String, String)> = entries
        .iter()
        .zip(&blobs)
        .map(|(e, b)| {
            assert_eq!(
                (e["mode"].as_str(), e["type"].as_str()),
                (Some("100644"), Some("blob"))
            );
            assert_eq!(b["encoding"], "utf-8");
            (
                e["path"].as_str().expect("path").to_owned(),
                b["content"].as_str().expect("content").to_owned(),
            )
        })
        .collect();
    let commits = bodies(&requests, "POST", "/repos/alice/tenir-record/git/commits");
    assert_eq!(
        commits,
        [json!({ "message": "The charter of tenir", "tree": "tree1", "parents": ["init0"] })]
    );
    assert_eq!(
        bodies(
            &requests,
            "PATCH",
            "/repos/alice/tenir-record/git/refs/heads/main"
        ),
        [json!({ "sha": "c0ffee0c0ffee0c0ffee", "force": false })]
    );

    // By hand: tenir init from the same report, then the quickstart's edit
    // of the charter. The gate's workflow is init's: it runs on GitHub's runners.
    let report = host.machine.path("tenir/onboard/tenir/preflight.json");
    let by_hand = host.machine.path("by-hand");
    let output = Command::new(env!("CARGO_BIN_EXE_tenir"))
        .args(["init", "--repo"])
        .arg(&by_hand)
        .args([
            "--cluster",
            "tenir",
            "--ops",
            "alice",
            "--bot",
            "tenir-alice[bot]",
            "--from-preflight",
        ])
        .arg(&report)
        .args(["--image-credential-provider-config", "/etc/providers.yaml"])
        .args(["--image-credential-provider-bin-dir", "/opt/bin"])
        .output()
        .expect("tenir init");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut expected = Vec::new();
    for path in [
        "charter/tenir.yaml",
        ".github/workflows/tenir-verify.yml",
        "CODEOWNERS",
        "README.md",
    ] {
        let init = std::fs::read_to_string(by_hand.join(path)).expect("init's file");
        let content = match path {
            "charter/tenir.yaml" => by_hand_charter(&init, "alice"),
            _ => init,
        };
        expected.push((path.to_owned(), content));
    }
    let mut committed = committed;
    committed.sort();
    expected.sort();
    for ((path, got), (want_path, want)) in committed.iter().zip(&expected) {
        assert_eq!(path, want_path);
        assert_eq!(got, want, "{path}");
    }
    assert_eq!(committed.len(), expected.len());
    let charter = &committed
        .iter()
        .find(|(p, _)| p == "charter/tenir.yaml")
        .expect("charter")
        .1;
    assert!(
        charter.contains(&format!(
            "registry: {{ wraps: localhost:{port}/tenir, pushSecret: tenir-registry-push }}"
        )) && charter.contains("mustReuse: {}"),
        "{charter}"
    );
    assert!(
        charter.contains(
            "\nimageCredentialProvider: { config: \"/etc/providers.yaml\", binDir: \"/opt/bin\" }\n"
        ),
        "{charter}"
    );
    assert!(charter.contains("bot: tenir-alice[bot]"));
    let workflow = &committed
        .iter()
        .find(|(p, _)| p == ".github/workflows/tenir-verify.yml")
        .expect("workflow")
        .1;
    assert!(
        workflow.contains("    runs-on: ubuntu-latest\n"),
        "{workflow}"
    );
    assert!(!workflow.contains("self-hosted"), "{workflow}");
    // Preflight read the cluster through the context named, not the current one.
    only_reads(&cluster, "the cluster").await;
    assert_eq!(
        mode(&host.machine.path("tenir/onboard/tenir")),
        0o700,
        "the keys' folder, where the report is kept, is the person's alone"
    );

    let state = host.state();
    assert_eq!(
        state["record"],
        json!({ "repository": "alice/tenir-record", "defaultBranch": "main", "commit": "c0ffee0c0ffee0c0ffee" })
    );
    assert!(state["agreed"]["github"].is_string());
    assert_eq!(
        state["done"]["record"]["note"],
        "alice/tenir-record, first commit c0ffee0c0ffe"
    );
}

/// The record repository as a run that stopped left it on GitHub: its files
/// on `main`, in so many commits, and no charter.
async fn record_begun(github: &MockServer, files: &[&str], commits: usize, readme: &str) {
    use base64::Engine as _;
    let repo = "/repos/alice/tenir-record";
    let tree: Vec<Value> = files
        .iter()
        .map(|path| json!({ "path": path, "type": "blob" }))
        .collect();
    let commits: Vec<Value> = (0..commits)
        .map(|i| json!({ "sha": format!("init{i}") }))
        .collect();
    let readme = base64::engine::general_purpose::STANDARD.encode(readme);
    for (at, body) in [
        (
            repo.to_owned(),
            json!({ "private": true, "default_branch": "main", "permissions": { "admin": true } }),
        ),
        (format!("{repo}/commits"), json!(commits)),
        (format!("{repo}/git/trees/init0"), json!({ "tree": tree })),
        (
            format!("{repo}/contents/README.md"),
            json!({ "content": readme }),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(github)
            .await;
    }
}

/// GitHub's README of the record it makes for Tenir.
const INITIAL_README: &str = "# tenir-record\nThe record of the cluster tenir, kept by Tenir";

/// The state before the step `record`, with the record a run before made.
fn begin_the_record(host: &Host, port: u16, record: Option<Value>) {
    let mut state = state_after_the_record();
    state["chosen"]["registry"] = json!(format!("localhost:{port}/tenir"));
    state["done"]
        .as_object_mut()
        .expect("done")
        .remove("record");
    state["record"] = record.unwrap_or_default();
    std::fs::create_dir_all(host.machine.path("tenir/onboard")).expect("onboard");
    std::fs::write(
        host.machine.path("tenir/onboard/tenir.json"),
        state.to_string(),
    )
    .expect("state");
}

#[tokio::test]
async fn a_run_stopped_before_the_record_s_first_commit_resumes() {
    let github = github_taking_the_record().await;
    let cluster = cluster_stand_in().await;
    let registry = registry().await;
    let host = Host::new(&cluster);
    begin_the_record(&host, registry.address().port(), None);
    // The first run makes the repository, and fails at its first file. The
    // state on the disk names the repository by then.
    let file = host.machine.path("tenir/onboard/tenir.json");
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let kept = seen.clone();
    Mock::given(method("POST"))
        .and(path("/repos/alice/tenir-record/git/blobs"))
        .respond_with(move |_: &wiremock::Request| {
            *kept.lock().expect("lock") = std::fs::read_to_string(&file).expect("the state");
            ResponseTemplate::new(502)
        })
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&github)
        .await;
    let api = github.uri();
    let args = [
        "onboard",
        "--json",
        "--yes",
        "--stop-after",
        "record",
        "--api",
        &api,
    ];
    let output = host.tenir(&args);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    let made = json!({ "repository": "alice/tenir-record", "defaultBranch": "main" });
    let seen: Value = serde_json::from_str(&seen.lock().expect("lock")).expect("JSON");
    assert_eq!(seen["record"], made);
    assert_eq!(host.state()["record"], made);

    record_begun(&github, &["README.md"], 1, INITIAL_README).await;
    let output = host.tenir(&args);
    assert_eq!(output.status.code(), Some(0), "{}", both(&output));
    assert_eq!(ids(&parsed(&output)["done"]), ["record"]);
    let requests = github.received_requests().await.expect("recorded");
    assert_eq!(bodies(&requests, "POST", "/user/repos").len(), 1);
    assert_eq!(
        bodies(&requests, "POST", "/repos/alice/tenir-record/git/commits"),
        [json!({ "message": "The charter of tenir", "tree": "tree1", "parents": ["init0"] })]
    );
    assert_eq!(host.state()["record"]["commit"], "c0ffee0c0ffee0c0ffee");
}

#[tokio::test]
async fn a_repository_with_anything_but_tenir_s_beginning_is_refused_and_left() {
    let made = |name: &str| {
        Some(json!({ "repository": format!("alice/{name}"), "defaultBranch": "main" }))
    };
    let written =
        json!({ "repository": "alice/tenir-record", "defaultBranch": "main", "commit": "c0ffee" });
    let edited = format!("{INITIAL_README}\nMy own notes");
    // wiremock's MockServer verifies on drop by blocking on its tokio lock.
    // Once this task has spent tokio's budget, that lock leaves its wake-up
    // to the scheduler, which a blocked thread never returns to, and the drop
    // hangs. Six cases in one task spend it: run them outside the budget.
    tokio::task::unconstrained(async {
        for (what, record, files, commits, readme) in [
            ("no state", None, &["README.md"][..], 1, INITIAL_README),
            (
                "another repository",
                made("other"),
                &["README.md"],
                1,
                INITIAL_README,
            ),
            (
                "written before",
                Some(written),
                &["README.md"],
                1,
                INITIAL_README,
            ),
            (
                "a file more",
                made("tenir-record"),
                &["README.md", "notes.txt"],
                1,
                INITIAL_README,
            ),
            (
                "a commit more",
                made("tenir-record"),
                &["README.md"],
                2,
                INITIAL_README,
            ),
            (
                "another README",
                made("tenir-record"),
                &["README.md"],
                1,
                &edited,
            ),
        ] {
            let github = github_taking_the_record().await;
            let cluster = cluster_stand_in().await;
            let registry = registry().await;
            let host = Host::new(&cluster);
            begin_the_record(&host, registry.address().port(), record);
            record_begun(&github, files, commits, readme).await;
            let output = host.tenir(&[
                "onboard",
                "--yes",
                "--stop-after",
                "record",
                "--api",
                &github.uri(),
            ]);
            assert_eq!(output.status.code(), Some(2), "{what}: {}", both(&output));
            for words in [
                "alice/tenir-record is there and holds no charter of tenir.",
                "choose another name with --record: onboarding writes a new record, never into a repository that holds other files",
            ] {
                assert!(both(&output).contains(words), "{what}: {}", both(&output));
            }
            only_reads(&github, "GitHub").await;
        }
    })
    .await;
}

/// A throwaway RSA key, as GitHub gives an app's: `openssl genrsa`, as the
/// Git host's tests make theirs.
fn test_key() -> String {
    let out = Command::new("openssl")
        .args(["genrsa", "2048"])
        .output()
        .expect("openssl genrsa");
    assert!(out.status.success());
    String::from_utf8(out.stdout).expect("PEM")
}

/// What the stand-in of GitHub hands out, so that the test can look for it.
struct Planted {
    keys: [String; 2],
    secrets: Vec<String>,
}

/// What the stand-in of GitHub gets wrong, to see onboarding refuse it.
#[derive(Clone, Copy, Default)]
struct Wrong {
    /// The installation the app reads is not the one the redirect claims.
    installation: bool,
    /// The app is installed on more than the record.
    repositories: bool,
    /// The gate's app has other permissions than the gate guide's.
    permissions: bool,
}

async fn github_for_the_apps(planted: &Planted) -> MockServer {
    github_for_the_apps_wrong(planted, Wrong::default()).await
}

async fn github_for_the_apps_wrong(planted: &Planted, wrong: Wrong) -> MockServer {
    let server = github().await;
    let repo = "/repos/alice/tenir-record";
    let answer = |status: u16, body: Value| ResponseTemplate::new(status).set_body_json(body);
    let mounts = [
        (
            "GET",
            repo.to_owned(),
            answer(
                200,
                json!({ "id": 99, "private": true, "default_branch": "main", "permissions": { "admin": true } }),
            ),
        ),
        (
            "GET",
            format!("{repo}/contents/charter/tenir.yaml"),
            answer(200, json!({ "type": "file" })),
        ),
        (
            "GET",
            format!("{repo}/rules/branches/main"),
            answer(200, json!([])),
        ),
        (
            "GET",
            "/users/alice".to_owned(),
            answer(200, json!({ "login": "alice", "id": 7, "type": "User" })),
        ),
        (
            "POST",
            "/app-manifests/c1/conversions".to_owned(),
            answer(
                201,
                json!({
                    "id": 5_957_373, "slug": "tenir-verify-alice", "client_id": "Iv23liVerify",
                    "client_secret": planted.secrets[0], "webhook_secret": planted.secrets[1], "pem": planted.keys[0],
                }),
            ),
        ),
        (
            "POST",
            "/app-manifests/c2/conversions".to_owned(),
            answer(
                201,
                json!({
                    "id": 5_957_378, "slug": "tenir-alice", "client_id": "Iv23liTenir",
                    "client_secret": planted.secrets[2], "webhook_secret": planted.secrets[3], "pem": planted.keys[1],
                }),
            ),
        ),
        (
            "POST",
            "/app/installations/186604145/access_tokens".to_owned(),
            answer(201, json!({ "token": planted.secrets[4] })),
        ),
        (
            "POST",
            "/app/installations/186604298/access_tokens".to_owned(),
            answer(201, json!({ "token": planted.secrets[5] })),
        ),
        (
            "GET",
            "/installation/repositories".to_owned(),
            if wrong.repositories {
                answer(
                    200,
                    json!({ "total_count": 2, "repositories": [{ "full_name": "alice/tenir-record" }, { "full_name": "alice/notes" }] }),
                )
            } else {
                answer(
                    200,
                    json!({ "total_count": 1, "repositories": [{ "full_name": "alice/tenir-record" }] }),
                )
            },
        ),
        (
            "POST",
            "/login/oauth/access_token".to_owned(),
            answer(
                200,
                json!({ "access_token": planted.secrets[6], "refresh_token": planted.secrets[7], "expires_in": 28_800, "token_type": "bearer" }),
            ),
        ),
    ];
    for (verb, at, response) in mounts {
        Mock::given(method(verb))
            .and(path(at))
            .respond_with(response)
            .mount(&server)
            .await;
    }
    // Each app reads its installation with its own key: the gate's first.
    Mock::given(method("GET"))
        .and(path(format!("{repo}/installation")))
        .respond_with(answer(
            200,
            json!({ "id": if wrong.installation { 111 } else { 186_604_145 } }),
        ))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{repo}/installation")))
        .respond_with(answer(200, json!({ "id": 186_604_298 })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/app"))
        .respond_with(answer(
            200,
            json!({ "permissions": { "checks": if wrong.permissions { "read" } else { "write" }, "contents": "read", "metadata": "read", "pull_requests": "read" } }),
        ))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/app"))
        .respond_with(answer(200, json!({ "permissions": { "actions": "write", "checks": "read", "contents": "write", "metadata": "read", "pull_requests": "write" } })))
        .mount(&server)
        .await;
    server
}

fn state_after_the_record() -> Value {
    let at = json!({ "at": "2026-11-28T00:00:00Z" });
    json!({
        "version": 1, "cluster": "tenir",
        "chosen": {
            "owner": "alice", "repository": "tenir-record", "team": "growth",
            "context": CONTEXT, "registry": "localhost:5002/tenir",
        },
        "done": { "owner": at, "repository": at, "cluster": at, "team": at, "preflight": at, "record": at },
        "record": { "repository": "alice/tenir-record", "defaultBranch": "main", "commit": "c0ffee" },
        "agreed": { "cluster": "2026-11-28T00:00:00Z", "github": "2026-11-28T00:00:00Z" },
    })
}

/// The state's `state` in a page's form, or in an address.
fn state_in(text: &str) -> String {
    let at = text.find("state=").expect("a state") + "state=".len();
    text[at..]
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect()
}

/// A run of `tenir onboard` up to the four clicks' end, and the browser
/// that makes the visits GitHub's pages would send it on.
struct Clicks {
    machine: Machine,
    address: String,
    child: std::process::Child,
    told: std::thread::JoinHandle<(String, Vec<String>)>,
    browser: reqwest::Client,
}

impl Clicks {
    async fn start(github: &MockServer) -> Self {
        let machine = Machine::new();
        machine.gh(true);
        std::fs::create_dir_all(machine.path("tenir/onboard")).expect("onboard");
        std::fs::write(
            machine.path("tenir/onboard/tenir.json"),
            state_after_the_record().to_string(),
        )
        .expect("state");
        // The keys' folder as a step before may leave it, open to others.
        let keys = machine.path("tenir/onboard/tenir");
        std::fs::create_dir_all(&keys).expect("keys' folder");
        std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let uri = github.uri();
        let mut child = Command::new(env!("CARGO_BIN_EXE_tenir"))
            .args([
                "onboard",
                "--json",
                "--yes",
                "--stop-after",
                "tenir-install",
                "--api",
                &uri,
                "--github",
                &uri,
            ])
            .env_clear()
            .env("PATH", machine.path("bin"))
            .env("HOME", machine.path("home"))
            .env("TENIR_HOME", machine.path("tenir"))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("tenir onboard");
        let stderr = child.stderr.take().expect("stderr");
        let told = std::thread::spawn(move || {
            use std::io::BufRead as _;
            let mut lines = std::io::BufReader::new(stderr).lines();
            let first = lines.next().and_then(Result::ok).unwrap_or_default();
            let rest: Vec<String> = lines.map_while(Result::ok).collect();
            (first, rest)
        });
        // The listener's address, which the state keeps before the person is told it.
        let address = loop {
            let state = std::fs::read_to_string(machine.path("tenir/onboard/tenir.json"))
                .unwrap_or_default();
            if let Some(port) = serde_json::from_str::<Value>(&state)
                .ok()
                .and_then(|s| s["apps"]["port"].as_u64())
            {
                break format!("http://127.0.0.1:{port}/");
            }
            assert!(
                !told.is_finished(),
                "tenir onboard ended without an address"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        Self {
            machine,
            address,
            child,
            told,
            browser: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("a browser"),
        }
    }

    async fn visit(&self, at: &str) -> reqwest::Response {
        self.browser
            .get(format!("{}{at}", self.address))
            .send()
            .await
            .expect("the listener answers")
    }

    /// GitHub's answer once an app is made from the page it was sent.
    async fn created(&self, code: &str) -> String {
        let page = self.visit("").await.text().await.expect("page");
        let created = self
            .visit(&format!("created?code={code}&state={}", state_in(&page)))
            .await;
        assert_eq!(created.status().as_u16(), 303, "{page}");
        location(&created)
    }

    fn finish(self) -> (Output, String, Vec<String>) {
        let output = self.child.wait_with_output().expect("tenir onboard ends");
        let (first, rest) = self.told.join().expect("stderr");
        (output, first, rest)
    }

    fn state(&self) -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(self.machine.path("tenir/onboard/tenir.json")).expect("state"),
        )
        .expect("JSON")
    }
}

fn location(response: &reqwest::Response) -> String {
    response.headers()["location"]
        .to_str()
        .expect("a location")
        .to_owned()
}

fn planted() -> Planted {
    Planted {
        keys: [test_key(), test_key()],
        secrets: vec![
            "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c".to_owned(),
            "whsecVerifyStandIn0000000000000000000000".to_owned(),
            "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4".to_owned(),
            "whsecTenirStandIn00000000000000000000000".to_owned(),
            "ghs_VerifyInstallationTokenStandIn000000".to_owned(),
            "ghs_TenirInstallationTokenStandIn0000000".to_owned(),
            "ghu_PersonsUserTokenStandIn0000000000000".to_owned(),
            "ghr_PersonsRefreshTokenStandIn00000000000000000000000000000000000000000000".to_owned(),
        ],
    }
}

/// A refusal: the run stops on the visit that GitHub's wrong answer makes,
/// says why, and the state keeps no installation it did not check.
async fn refused(wrong: Wrong, why: &str) {
    let planted = planted();
    let github = github_for_the_apps_wrong(&planted, wrong).await;
    let clicks = Clicks::start(&github).await;
    let install = clicks.created("c1").await;
    let installed = clicks
        .visit(&format!(
            "installed?installation_id=186604145&setup_action=install&state={}",
            state_in(&install)
        ))
        .await;
    if wrong.permissions {
        assert_eq!(installed.status().as_u16(), 303);
        clicks.created("c2").await;
        clicks
            .visit("callback?code=u1&installation_id=186604298&setup_action=install")
            .await;
    } else {
        let page = installed.text().await.expect("page");
        assert!(page.contains("Onboarding stopped"), "{page}");
    }
    let state = clicks.state();
    let (output, first, rest) = clicks.finish();
    let stderr = format!("{first}\n{}", rest.join("\n"));
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(why), "{why} in {stderr}");
    if !wrong.permissions {
        assert!(
            state["apps"]["verify"]["installationId"].is_null(),
            "{state:#}"
        );
        assert!(state["done"].get("verify-install").is_none());
    }
}

#[tokio::test]
async fn an_installation_that_is_not_the_app_s_is_refused() {
    refused(
        Wrong {
            installation: true,
            ..Wrong::default()
        },
        "the app tenir-verify-alice is not installed on alice/tenir-record as GitHub's answer said",
    )
    .await;
}

#[tokio::test]
async fn an_app_installed_on_more_than_the_record_is_refused() {
    refused(
        Wrong {
            repositories: true,
            ..Wrong::default()
        },
        "the app tenir-verify-alice is installed on more than alice/tenir-record",
    )
    .await;
}

#[tokio::test]
async fn an_app_without_the_gate_guide_s_permissions_is_refused() {
    refused(
        Wrong {
            permissions: true,
            ..Wrong::default()
        },
        "the app tenir-verify-alice has the permissions",
    )
    .await;
}

#[tokio::test]
async fn four_clicks_make_and_install_both_apps_with_nothing_copied() {
    let planted = Planted {
        keys: [test_key(), test_key()],
        secrets: vec![
            "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c".to_owned(),
            "whsecVerifyStandIn0000000000000000000000".to_owned(),
            "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4".to_owned(),
            "whsecTenirStandIn00000000000000000000000".to_owned(),
            "ghs_VerifyInstallationTokenStandIn000000".to_owned(),
            "ghs_TenirInstallationTokenStandIn0000000".to_owned(),
            "ghu_PersonsUserTokenStandIn0000000000000".to_owned(),
            "ghr_PersonsRefreshTokenStandIn00000000000000000000000000000000000000000000".to_owned(),
        ],
    };
    let github = github_for_the_apps(&planted).await;
    let machine = Machine::new();
    machine.gh(true);
    std::fs::create_dir_all(machine.path("tenir/onboard")).expect("onboard");
    std::fs::write(
        machine.path("tenir/onboard/tenir.json"),
        state_after_the_record().to_string(),
    )
    .expect("state");
    let uri = github.uri();

    let mut child = Command::new(env!("CARGO_BIN_EXE_tenir"))
        .args([
            "onboard",
            "--json",
            "--yes",
            "--stop-after",
            "tenir-install",
            "--api",
            &uri,
            "--github",
            &uri,
        ])
        .env_clear()
        .env("PATH", machine.path("bin"))
        .env("HOME", machine.path("home"))
        .env("TENIR_HOME", machine.path("tenir"))
        .env("TENIR_KIND_RELEASES", "http://127.0.0.1:9")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("tenir onboard");
    let stderr = child.stderr.take().expect("stderr");
    let told = std::thread::spawn(move || {
        use std::io::BufRead as _;
        let mut lines = std::io::BufReader::new(stderr).lines();
        let first = lines.next().expect("a line").expect("text");
        let rest: Vec<String> = lines.map_while(Result::ok).collect();
        (first, rest)
    });
    // The listener's address, which the state keeps before the person is told it.
    let address = loop {
        let state =
            std::fs::read_to_string(machine.path("tenir/onboard/tenir.json")).unwrap_or_default();
        if let Some(port) = serde_json::from_str::<Value>(&state)
            .ok()
            .and_then(|s| s["apps"]["port"].as_u64())
        {
            break format!("http://127.0.0.1:{port}/");
        }
        assert!(
            !told.is_finished(),
            "tenir onboard ended without an address"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    let browser = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("a browser");
    let visit = |at: String| {
        let browser = browser.clone();
        async move { browser.get(&at).send().await.expect("the listener answers") }
    };
    let location = |r: &reqwest::Response| {
        r.headers()["location"]
            .to_str()
            .expect("a location")
            .to_owned()
    };

    // 1. The gate's app: its manifest, sent to GitHub's page.
    let page = visit(address.clone()).await.text().await.expect("page");
    assert!(
        page.contains(&format!("action=\"{uri}/settings/apps/new?state=")),
        "{page}"
    );
    for needle in [
        "\"name\":\"tenir-verify-alice\"",
        &format!("\"redirect_url\":\"{address}created\""),
        &format!("\"setup_url\":\"{address}installed\""),
        "\"public\":false",
        "\"active\":false",
        "\"checks\":\"write\"",
        "\"pull_requests\":\"read\"",
    ] {
        assert!(page.contains(needle), "{needle} in {page}");
    }
    // 2. GitHub's answer once created: the code, then the install page.
    let created = visit(format!(
        "{address}created?code=c1&state={}",
        state_in(&page)
    ))
    .await;
    assert_eq!(created.status().as_u16(), 303);
    let install = location(&created);
    assert!(
        install.starts_with(&format!(
            "{uri}/apps/tenir-verify-alice/installations/new?state="
        )) && install.ends_with("&suggested_target_id=7&repository_ids%5B%5D=99"),
        "{install}"
    );
    // 3. GitHub's answer once installed, with the installation's ID.
    let installed = visit(format!(
        "{address}installed?installation_id=186604145&setup_action=install&state={}",
        state_in(&install)
    ))
    .await;
    assert_eq!(
        (installed.status().as_u16(), location(&installed)),
        (303, "/".to_owned())
    );
    // 4. Tenir's app: made to sign the person in with its install.
    let page = visit(address.clone()).await.text().await.expect("page");
    for needle in [
        "\"name\":\"tenir-alice\"",
        &format!("\"callback_urls\":[\"{address}callback\"]"),
        "\"request_oauth_on_install\":true",
        "\"actions\":\"write\"",
        "\"contents\":\"write\"",
    ] {
        assert!(page.contains(needle), "{needle} in {page}");
    }
    let created = visit(format!(
        "{address}created?code=c2&state={}",
        state_in(&page)
    ))
    .await;
    assert!(
        location(&created).starts_with(&format!("{uri}/apps/tenir-alice/installations/new?state="))
    );
    let done = visit(format!(
        "{address}callback?code=u1&installation_id=186604298&setup_action=install"
    ))
    .await
    .text()
    .await
    .expect("page");
    assert!(done.contains("you are signed in as alice"), "{done}");

    let output = child.wait_with_output().expect("tenir onboard ends");
    let (first, rest) = told.join().expect("stderr");
    assert!(
        first.starts_with(&format!("Open {address} in your browser.")),
        "{first} {rest:?}"
    );
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{ran:#}");
    assert_eq!(
        ids(&ran["done"]),
        ["verify-app", "verify-install", "tenir-app", "tenir-install"],
        "{ran:#}"
    );

    // What the state keeps: IDs and the paths of files the person alone reads.
    let text = std::fs::read_to_string(machine.path("tenir/onboard/tenir.json")).expect("state");
    for secret in planted.secrets.iter().chain(planted.keys.iter()) {
        assert!(
            !text.contains(secret.trim()),
            "a secret is in the state: {text}"
        );
    }
    assert!(!text.contains("BEGIN"));
    let state: Value = serde_json::from_str(&text).expect("JSON");
    let mode = |p: &str| std::fs::metadata(p).expect("metadata").permissions().mode() & 0o777;
    for (which, id, client, installation, key, secret, webhook) in [
        (
            "verify",
            5_957_373,
            "Iv23liVerify",
            186_604_145,
            &planted.keys[0],
            &planted.secrets[0],
            &planted.secrets[1],
        ),
        (
            "tenir",
            5_957_378,
            "Iv23liTenir",
            186_604_298,
            &planted.keys[1],
            &planted.secrets[2],
            &planted.secrets[3],
        ),
    ] {
        let app = &state["apps"][which];
        assert_eq!(
            (
                app["id"].as_u64(),
                app["clientId"].as_str(),
                app["installationId"].as_u64()
            ),
            (Some(id), Some(client), Some(installation))
        );
        for (field, content) in [
            ("keyFile", key),
            ("clientSecretFile", secret),
            ("webhookSecretFile", webhook),
        ] {
            let file = app[field].as_str().expect(field);
            assert_eq!(&std::fs::read_to_string(file).expect(field), content);
            assert_eq!(mode(file), 0o600, "{field}");
            assert!(file.starts_with(&machine.path("tenir/onboard/tenir").display().to_string()));
        }
    }
    assert_eq!(
        mode(&machine.path("tenir/onboard/tenir").display().to_string()),
        0o700,
        "the keys' folder is the person's alone"
    );
    assert_eq!(
        state["done"]["tenir-install"]["note"],
        "installation 186604298 on alice/tenir-record alone; signed in as alice; both apps have the gate guide's permissions"
    );
    // The person is signed in, as tenir login keeps it.
    let login: Value = serde_json::from_str(
        &std::fs::read_to_string(machine.path("tenir/login.json")).expect("login.json"),
    )
    .expect("JSON");
    assert_eq!(
        (login["login"].as_str(), login["clientId"].as_str()),
        (Some("alice"), Some("Iv23liTenir"))
    );
    assert_eq!(login["token"], planted.secrets[6]);
    assert_eq!(
        mode(&machine.path("tenir/login.json").display().to_string()),
        0o600
    );
    // Nothing secret was printed.
    let printed = format!("{}{first}{rest:?}", stdout(&output));
    for secret in &planted.secrets {
        assert!(!printed.contains(secret.as_str()), "printed: {printed}");
    }
}

/// What the stand-in of GitHub gets wrong, or lacks, for the gate.
#[derive(Clone, Copy, Default)]
struct GateWrong {
    /// The owner's plan allows no ruleset on a private repository, as
    /// GitHub Free's on a personal account.
    no_rulesets: bool,
    /// The check `tenir/verify` comes from another app.
    other_app: bool,
    /// The gate's workflow run fails before it posts the check.
    run_failed: bool,
    /// The record holds the gate's variables already.
    variables_set: bool,
    /// GitHub gave the failed run no machine, as its job and its note say.
    never_started: bool,
    /// The failed run's step that pulls Tenir's image failed, as its jobs say.
    image_not_pulled: bool,
    /// A run before left a test pull request open, whose gate run failed.
    left_open: bool,
    /// The person's registry lacks Tenir's image.
    registry_lacks_tenir: bool,
}

async fn github_for_the_gate(wrong: GateWrong) -> MockServer {
    use base64::Engine as _;
    let server = github().await;
    let repo = "/repos/alice/tenir-record";
    let answer = |status: u16, body: Value| ResponseTemplate::new(status).set_body_json(body);
    // GitHub's contents API breaks its base64 into lines.
    let readme = base64::engine::general_purpose::STANDARD.encode("# tenir-record\n");
    let readme = format!("{}\n{}", &readme[..8], &readme[8..]);
    let from = if wrong.other_app {
        json!({ "id": 15_368, "slug": "github-actions" })
    } else {
        json!({ "id": 5_957_373, "slug": "tenir-verify-alice" })
    };
    let policies = format!("{repo}/environments/tenir-verify/deployment-branch-policies");
    let mounts = [
        (
            "GET",
            repo.to_owned(),
            answer(
                200,
                json!({ "id": 99, "private": true, "default_branch": "main" }),
            ),
        ),
        (
            "GET",
            format!("{repo}/rules/branches/main"),
            if wrong.no_rulesets {
                answer(
                    403,
                    json!({ "message": "Upgrade to GitHub Pro or make this repository public to enable this feature." }),
                )
            } else {
                answer(200, json!([]))
            },
        ),
        (
            "GET",
            "/users/alice".to_owned(),
            answer(200, json!({ "login": "alice", "id": 7, "type": "User" })),
        ),
        (
            "POST",
            format!("{repo}/actions/variables"),
            if wrong.variables_set {
                answer(
                    409,
                    json!({ "message": "Already exists - Variable already exists" }),
                )
            } else {
                ResponseTemplate::new(201)
            },
        ),
        (
            "PATCH",
            format!("{repo}/actions/variables/TENIR_VERIFY_APP_ID"),
            ResponseTemplate::new(204),
        ),
        (
            "PATCH",
            format!("{repo}/actions/variables/TENIR_VERIFY_CLIENT_ID"),
            ResponseTemplate::new(204),
        ),
        (
            "PATCH",
            format!("{repo}/actions/variables/TENIR_IMAGE_REPOSITORY"),
            ResponseTemplate::new(204),
        ),
        (
            "PUT",
            format!("{repo}/environments/tenir-verify"),
            answer(200, json!({ "name": "tenir-verify" })),
        ),
        (
            "GET",
            policies.clone(),
            answer(200, json!({ "total_count": 0, "branch_policies": [] })),
        ),
        (
            "POST",
            policies,
            answer(200, json!({ "id": 1, "name": "main", "type": "branch" })),
        ),
        (
            "GET",
            format!("{repo}/environments/tenir-verify/secrets/TENIR_VERIFY_PRIVATE_KEY"),
            answer(200, json!({ "name": "TENIR_VERIFY_PRIVATE_KEY" })),
        ),
        (
            "GET",
            format!("{repo}/actions/secrets/TENIR_VERIFY_PRIVATE_KEY"),
            answer(200, json!({ "name": "TENIR_VERIFY_PRIVATE_KEY" })),
        ),
        (
            "PUT",
            format!("{repo}/actions/permissions/workflow"),
            ResponseTemplate::new(204),
        ),
        ("GET", format!("{repo}/rulesets"), answer(200, json!([]))),
        (
            "POST",
            format!("{repo}/rulesets"),
            answer(201, json!({ "id": 77, "name": "tenir-gate" })),
        ),
        (
            "GET",
            format!("{repo}/pulls"),
            if wrong.left_open {
                answer(
                    200,
                    json!([{ "number": 2, "head": { "sha": "beef" }, "created_at": "2026-11-28T08:00:00Z" }]),
                )
            } else {
                answer(200, json!([]))
            },
        ),
        (
            "GET",
            format!("{repo}/commits/beef/check-runs"),
            answer(200, json!({ "total_count": 0, "check_runs": [] })),
        ),
        (
            "PATCH",
            format!("{repo}/pulls/2"),
            answer(200, json!({ "number": 2, "state": "closed" })),
        ),
        (
            "GET",
            format!("{repo}/actions/runs/2/jobs"),
            if wrong.never_started {
                answer(
                    200,
                    json!({ "total_count": 1, "jobs": [
                        { "id": 77, "name": "verify", "status": "completed", "conclusion": "failure", "runner_id": 0, "steps": [] },
                    ] }),
                )
            } else if wrong.image_not_pulled {
                answer(
                    200,
                    json!({ "total_count": 1, "jobs": [{ "name": "verify", "conclusion": "failure", "steps": [
                        { "name": "A token of the tenir-verify app, for checks only", "conclusion": "success" },
                        { "name": "The Tenir image", "conclusion": "failure" },
                        { "name": "Check each pull request and post tenir/verify", "conclusion": "skipped" },
                    ] }] }),
                )
            } else {
                ResponseTemplate::new(404)
            },
        ),
        (
            "GET",
            format!("{repo}/check-runs/77/annotations"),
            answer(
                200,
                json!([{ "annotation_level": "failure", "message": "The job was not started because your spending limit needs to be increased." }]),
            ),
        ),
        (
            "GET",
            format!("{repo}/git/ref/heads/main"),
            answer(200, json!({ "object": { "sha": "c0ffee" } })),
        ),
        (
            "POST",
            format!("{repo}/git/refs"),
            answer(201, json!({ "ref": "refs/heads/tenir-onboard-check" })),
        ),
        (
            "GET",
            format!("{repo}/contents/README.md"),
            answer(
                200,
                json!({ "content": readme, "sha": "readme0", "encoding": "base64" }),
            ),
        ),
        (
            "PUT",
            format!("{repo}/contents/README.md"),
            answer(200, json!({ "commit": { "sha": "d00d" } })),
        ),
        (
            "POST",
            format!("{repo}/pulls"),
            answer(
                201,
                json!({ "number": 3, "created_at": "2026-11-28T10:00:00Z" }),
            ),
        ),
        (
            "GET",
            format!("{repo}/commits/d00d/check-runs"),
            if wrong.run_failed {
                answer(200, json!({ "total_count": 0, "check_runs": [] }))
            } else {
                answer(
                    200,
                    json!({ "total_count": 1, "check_runs": [{ "name": "tenir/verify", "status": "completed", "conclusion": "success", "app": from }] }),
                )
            },
        ),
        (
            "GET",
            format!("{repo}/actions/runs"),
            answer(
                200,
                json!({ "total_count": 2, "workflow_runs": [
                    { "id": 1, "path": ".github/workflows/tenir-verify.yml", "created_at": "2026-11-28T09:00:00Z", "status": "completed", "conclusion": "failure", "html_url": "https://github.com/alice/tenir-record/actions/runs/1" },
                    { "id": 2, "path": ".github/workflows/tenir-verify.yml", "created_at": "2026-11-28T10:00:02Z", "status": "completed", "conclusion": "failure", "html_url": "https://github.com/alice/tenir-record/actions/runs/2" },
                ] }),
            ),
        ),
        (
            "PATCH",
            format!("{repo}/pulls/3"),
            answer(200, json!({ "number": 3, "state": "closed" })),
        ),
        (
            "DELETE",
            format!("{repo}/git/refs/heads/tenir-onboard-check"),
            ResponseTemplate::new(204),
        ),
    ];
    for (verb, at, response) in mounts {
        Mock::given(method(verb))
            .and(path(at))
            .respond_with(response)
            .mount(&server)
            .await;
    }
    server
}

/// A machine after the four clicks and the images: preflight done on the
/// person's cluster, the record made, both apps made and installed, their
/// keys in their files, and the release's images in the person's registry.
struct Gate {
    host: Host,
    github: MockServer,
    _cluster: MockServer,
    _registry: MockServer,
    /// A repository of Tenir's image that serves it.
    _source: MockServer,
    source: String,
    api: String,
    verify_key: String,
}

/// A token for the stand-in registry, which nothing may print.
const REGISTRY_TOKEN: &str = "registry-push-token-never-to-be-printed-0001";

impl Gate {
    async fn new(wrong: GateWrong) -> Self {
        Self::with_names(wrong, json!({})).await
    }

    /// With the mirror and the registry's Secrets, by their names, as the
    /// state keeps them.
    async fn with_names(wrong: GateWrong, names: Value) -> Self {
        let lacks_tenir = wrong.registry_lacks_tenir;
        let github = github_for_the_gate(wrong).await;
        let cluster = cluster_stand_in().await;
        let registry = if lacks_tenir {
            registry().await
        } else {
            holding_registry().await
        };
        let port = registry.address().port();
        let served = tenir_source(Source::Serves).await;
        let source = format!("localhost:{}/tenir-dev/tenir", served.address().port());
        let host = Host::new(&cluster);
        let keys = host.machine.path("tenir/onboard/tenir");
        std::fs::create_dir_all(&keys).expect("keys' folder");
        std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        let verify_key = test_key();
        let key_file = |slug: &str, key: &str| {
            let file = keys.join(format!("{slug}.private-key.pem"));
            std::fs::write(&file, key).expect("key");
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
            file.display().to_string()
        };
        let at = json!({ "at": "2026-11-28T00:00:00Z" });
        let state = json!({
            "version": 1, "cluster": "tenir",
            "chosen": {
                "owner": "alice", "repository": "tenir-record", "team": "growth",
                "context": CONTEXT, "registry": format!("localhost:{port}/tenir"),
                "registryNames": names,
            },
            "done": {
                "owner": at, "repository": at, "cluster": at, "team": at, "preflight": at,
                "record": at, "verify-app": at, "verify-install": at, "tenir-app": at, "tenir-install": at,
                "images": at,
            },
            "images": { "tenirImage": format!("localhost:{port}/tenir/tenir@{}", tenir_digest()) },
            "apps": {
                "verify": {
                    "id": 5_957_373, "slug": "tenir-verify-alice", "clientId": "Iv23liVerify",
                    "installationId": 186_604_145, "keyFile": key_file("tenir-verify-alice", &verify_key),
                },
                "tenir": {
                    "id": 5_957_378, "slug": "tenir-alice", "clientId": "Iv23liTenir",
                    "installationId": 186_604_298, "keyFile": key_file("tenir-alice", &test_key()),
                },
            },
            "record": { "repository": "alice/tenir-record", "defaultBranch": "main", "commit": "c0ffee" },
            "agreed": { "cluster": "2026-11-28T00:00:00Z", "github": "2026-11-28T00:00:00Z" },
        });
        std::fs::write(
            host.machine.path("tenir/onboard/tenir.json"),
            state.to_string(),
        )
        .expect("state");
        let api = github.uri();
        Self {
            host,
            github,
            _cluster: cluster,
            _registry: registry,
            _source: served,
            source,
            api,
            verify_key,
        }
    }

    fn run(&self) -> Output {
        self.host.tenir(&[
            "onboard",
            "--json",
            "--stop-after",
            "gate",
            "--api",
            &self.api,
        ])
    }

    /// The state, changed by `change`.
    fn change_state(&self, change: impl FnOnce(&mut Value)) {
        let mut state = self.host.state();
        change(&mut state);
        std::fs::write(
            self.host.machine.path("tenir/onboard/tenir.json"),
            state.to_string(),
        )
        .expect("state");
    }

    async fn requests(&self) -> Vec<wiremock::Request> {
        self.github.received_requests().await.expect("recorded")
    }
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).expect("there").permissions().mode() & 0o777
}

#[tokio::test]
async fn the_gate_is_what_the_gate_guide_makes_by_hand_on_github_s_runners() {
    use base64::Engine as _;
    let gate = Gate::new(GateWrong::default()).await;
    let output = gate.run();
    let ran = parsed(&output);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{ran:#}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(ids(&ran["done"]), ["gate"], "{ran:#}");

    let state_text =
        std::fs::read_to_string(gate.host.machine.path("tenir/onboard/tenir.json")).expect("state");
    for (what, text) in [
        ("standard output", stdout(&output)),
        (
            "standard error",
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ),
        ("the state", state_text.clone()),
    ] {
        assert!(!text.contains("BEGIN"), "a key in {what}: {text}");
    }
    // No runner, no container, no image: the workflow runs on GitHub's runners.

    // The gate guide's steps 2, 3, 6 and 7.
    let requests = gate.requests().await;
    let repo = "/repos/alice/tenir-record";
    assert_eq!(
        bodies(&requests, "POST", &format!("{repo}/actions/variables")),
        [
            json!({ "name": "TENIR_VERIFY_APP_ID", "value": "5957373" }),
            json!({ "name": "TENIR_VERIFY_CLIENT_ID", "value": "Iv23liVerify" }),
            json!({ "name": "TENIR_IMAGE_REPOSITORY", "value": "ghcr.io/tenir-dev/tenir" }),
        ]
    );
    assert_eq!(
        bodies(
            &requests,
            "PUT",
            &format!("{repo}/environments/tenir-verify")
        ),
        [
            json!({ "deployment_branch_policy": { "protected_branches": false, "custom_branch_policies": true } })
        ]
    );
    assert_eq!(
        bodies(
            &requests,
            "POST",
            &format!("{repo}/environments/tenir-verify/deployment-branch-policies")
        ),
        [json!({ "name": "main", "type": "branch" })]
    );
    assert_eq!(
        gate.host.machine.log("gh").last().map(String::as_str),
        Some("secret set TENIR_VERIFY_PRIVATE_KEY --repo alice/tenir-record --env tenir-verify")
    );
    assert_eq!(
        std::fs::read_to_string(gate.host.machine.path("gh-secret-TENIR_VERIFY_PRIVATE_KEY"))
            .expect("sealed by gh"),
        gate.verify_key,
        "the gate's app's key, from its file"
    );
    assert_eq!(
        bodies(
            &requests,
            "PUT",
            &format!("{repo}/actions/permissions/workflow")
        ),
        [
            json!({ "default_workflow_permissions": "read", "can_approve_pull_request_reviews": false })
        ]
    );
    assert_eq!(
        bodies(&requests, "POST", &format!("{repo}/rulesets")),
        [json!({
            "name": "tenir-gate", "target": "branch", "enforcement": "active",
            "conditions": { "ref_name": { "include": ["~DEFAULT_BRANCH"], "exclude": [] } },
            "bypass_actors": [],
            "rules": [
                { "type": "deletion" },
                { "type": "non_fast_forward" },
                { "type": "pull_request", "parameters": {
                    "required_approving_review_count": 0, "dismiss_stale_reviews_on_push": false,
                    "require_code_owner_review": false, "require_last_push_approval": false,
                    "required_review_thread_resolution": false } },
                { "type": "required_status_checks", "parameters": {
                    "strict_required_status_checks_policy": false,
                    "required_status_checks": [ { "context": "tenir/verify", "integration_id": 5_957_373 } ] } },
            ],
        })]
    );

    // Step 8: a pull request that changes only the README, opened once the
    // ruleset requires the check, and closed once the check is posted.
    let put = bodies(&requests, "PUT", &format!("{repo}/contents/README.md"));
    assert_eq!(put.len(), 1);
    let readme = base64::engine::general_purpose::STANDARD
        .decode(put[0]["content"].as_str().expect("content"))
        .expect("base64");
    assert_eq!(
        String::from_utf8(readme).expect("UTF-8"),
        "# tenir-record\n\nA first change, to try the gate.\n"
    );
    assert_eq!(
        (&put[0]["branch"], &put[0]["sha"]),
        (&json!("tenir-onboard-check"), &json!("readme0"))
    );
    let pulls = bodies(&requests, "POST", &format!("{repo}/pulls"));
    assert_eq!(
        (&pulls[0]["head"], &pulls[0]["base"]),
        (&json!("tenir-onboard-check"), &json!("main"))
    );
    let index = |verb: &str, at: &str| {
        requests
            .iter()
            .position(|r| r.method.as_str() == verb && r.url.path() == at)
            .unwrap_or_else(|| panic!("no {verb} {at}"))
    };
    assert!(index("POST", &format!("{repo}/rulesets")) < index("POST", &format!("{repo}/pulls")));
    assert_eq!(
        bodies(&requests, "PATCH", &format!("{repo}/pulls/3")),
        [json!({ "state": "closed" })]
    );
    index(
        "DELETE",
        &format!("{repo}/git/refs/heads/tenir-onboard-check"),
    );

    let state = gate.host.state();
    assert!(state.get("runner").is_none(), "{state:#}");
    assert_eq!(
        state["gate"],
        json!({ "ruleset": 77, "checkedWith": 3, "imageRepository": "ghcr.io/tenir-dev/tenir" })
    );
    assert_eq!(
        state["done"]["gate"]["note"],
        "ruleset tenir-gate 77; the check tenir/verify on pull request 3 came from tenir-verify-alice and passed"
    );
}

#[tokio::test]
async fn a_check_from_another_app_is_refused_and_the_pull_request_closed() {
    let gate = Gate::new(GateWrong {
        other_app: true,
        ..GateWrong::default()
    })
    .await;
    let output = gate.run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "the check tenir/verify on pull request 3 came from github-actions, not from the app tenir-verify-alice"
        ),
        "{stderr}"
    );
    let requests = gate.requests().await;
    let repo = "/repos/alice/tenir-record";
    assert_eq!(
        bodies(&requests, "PATCH", &format!("{repo}/pulls/3")),
        [json!({ "state": "closed" })]
    );
    let state = gate.host.state();
    assert!(state["done"].get("gate").is_none(), "{state:#}");
    assert_eq!(
        state["gate"],
        json!({ "ruleset": 77, "imageRepository": "ghcr.io/tenir-dev/tenir" }),
        "{state:#}"
    );
}

#[tokio::test]
async fn a_gate_run_that_fails_before_its_check_is_named_at_once() {
    let gate = Gate::new(GateWrong {
        run_failed: true,
        ..GateWrong::default()
    })
    .await;
    let started = std::time::Instant::now();
    let output = gate.run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "the gate's workflow run https://github.com/alice/tenir-record/actions/runs/2 ended failure without posting tenir/verify on pull request 3: its page says why"
        ),
        "the run after the pull request, not the one before: {stderr}"
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(60));
    let requests = gate.requests().await;
    assert!(
        bodies(&requests, "PATCH", "/repos/alice/tenir-record/pulls/3").is_empty(),
        "it stays open, for a run again"
    );
    assert!(gate.host.state()["done"].get("gate").is_none());
}

/// A fresh run from the four clicks: Tenir's image is in the person's
/// registry before the gate's first trial, whose workflow pulls it from
/// The step `images` runs before the gate's first trial: it pins Tenir's
/// own image by the digest its repository gives, and copies nothing into
/// the person's registry.
#[tokio::test]
async fn the_step_images_pins_tenir_s_image_before_the_gate_and_copies_nothing() {
    let gate = Gate::new(GateWrong::default()).await;
    gate.change_state(|state| {
        state["done"]
            .as_object_mut()
            .expect("done")
            .remove("images");
        state.as_object_mut().expect("state").remove("images");
        state["chosen"]["imageRepository"] = json!(gate.source);
    });
    let output = gate.run();
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{ran:#}\n{}", both(&output));
    assert_eq!(ids(&ran["done"]), ["images", "gate"], "{ran:#}");
    let state = gate.host.state();
    assert_eq!(
        state["images"]["tenirImage"],
        format!(
            "{}:{}@{}",
            gate.source,
            env!("CARGO_PKG_VERSION"),
            tenir_digest()
        )
        .as_str(),
        "{state:#}"
    );
    // Nothing was written to the person's registry.
    let asked = gate._registry.received_requests().await.expect("recorded");
    assert!(
        asked
            .iter()
            .all(|r| matches!(r.method.as_str(), "GET" | "HEAD")),
        "{:?}",
        asked
            .iter()
            .map(|r| (r.method.to_string(), r.url.path().to_owned()))
            .collect::<Vec<_>>()
    );
    assert!(state["done"]["gate"].is_object(), "{state:#}");
}

/// A test pull request left open by a run before, whose gate run ended
/// without the check, is closed and a new one tries the gate again.
#[tokio::test]
async fn a_test_pull_request_whose_gate_run_failed_is_replaced_by_a_new_one() {
    let gate = Gate::new(GateWrong {
        left_open: true,
        ..GateWrong::default()
    })
    .await;
    let output = gate.run();
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{ran:#}\n{}", both(&output));
    let requests = gate.requests().await;
    let repo = "/repos/alice/tenir-record";
    assert_eq!(
        bodies(&requests, "PATCH", &format!("{repo}/pulls/2")),
        [json!({ "state": "closed" })]
    );
    assert_eq!(bodies(&requests, "POST", &format!("{repo}/pulls")).len(), 1);
    assert_eq!(gate.host.state()["gate"]["checkedWith"], 3);
}

/// GitHub gave the run no machine: there is no log to look at, and what
/// stands in the way is GitHub's to say.
#[tokio::test]
async fn a_gate_run_that_never_started_is_told_in_github_s_words() {
    let gate = Gate::new(GateWrong {
        run_failed: true,
        never_started: true,
        ..GateWrong::default()
    })
    .await;
    let output = gate.run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "the gate posted no tenir/verify on pull request 3: the gate's run never started. GitHub says: \"The job was not started because your spending limit needs to be increased\". That is to be put right on GitHub, not in Tenir. The pull request stays open; run tenir onboard again to try the gate again"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("log says"), "{stderr}");
}

/// The gate's workflow could not pull Tenir's image from the person's
/// registry, which lacks it: onboarding says so, and a run again copies it
/// before it tries the gate again.
#[tokio::test]
async fn a_gate_run_that_could_not_pull_tenir_s_image_from_the_registry_says_so() {
    let gate = Gate::new(GateWrong {
        run_failed: true,
        image_not_pulled: true,
        registry_lacks_tenir: true,
        ..GateWrong::default()
    })
    .await;
    let registry = gate.host.state()["chosen"]["registry"]
        .as_str()
        .expect("registry")
        .to_owned();
    let repository = format!("{registry}/tenir");
    gate.change_state(|state| state["chosen"]["imageRepository"] = json!(repository));
    let output = gate.run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        stderr.contains(&format!(
            "Tenir's image {repository}:{} is not there yet, so the gate's workflow run https://github.com/alice/tenir-record/actions/runs/2 could not pull it",
            env!("CARGO_PKG_VERSION")
        )),
        "{stderr}"
    );
    let state = gate.host.state();
    assert!(state["done"].get("gate").is_none(), "{state:#}");
    assert!(
        state["done"].get("images").is_none(),
        "a run again reads the image first: {state:#}"
    );
}

/// Where the registry holds Tenir's image, or the image is elsewhere, the
/// step that could not pull it is named, without a cause onboarding cannot
/// tell.
#[tokio::test]
async fn a_gate_run_that_could_not_pull_tenir_s_image_names_the_step() {
    let gate = Gate::new(GateWrong {
        run_failed: true,
        image_not_pulled: true,
        ..GateWrong::default()
    })
    .await;
    // Tenir's image is in a stand-in of where the release publishes it, so
    // the test asks no registry outside this machine, whatever the version.
    gate.change_state(|state| state["chosen"]["imageRepository"] = json!(gate.source));
    let output = gate.run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        stderr.contains(&format!(
            "the gate's workflow run https://github.com/alice/tenir-record/actions/runs/2 could not pull Tenir's image {}:{}",
            gate.source,
            env!("CARGO_PKG_VERSION")
        )),
        "{stderr}"
    );
    assert!(!stderr.contains("is not there yet"), "{stderr}");
    let state = gate.host.state();
    assert!(state["done"].get("images").is_some(), "{state:#}");
}

#[tokio::test]
async fn where_the_plan_allows_no_ruleset_the_gate_is_set_up_and_the_keeper_enforces_it() {
    let gate = Gate::new(GateWrong {
        no_rulesets: true,
        ..GateWrong::default()
    })
    .await;
    let output = gate.run();
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{ran:#}\n{}", both(&output));
    assert_eq!(ids(&ran["done"]), ["gate"], "{ran:#}");
    let requests = gate.requests().await;
    let repo = "/repos/alice/tenir-record";
    assert!(
        bodies(&requests, "POST", &format!("{repo}/rulesets")).is_empty(),
        "no ruleset is asked for"
    );
    // No environment either, which the plan allows none of: the gate's key
    // is the repository's secret, sealed by gh from its file.
    assert!(
        !requests
            .iter()
            .any(|r| r.url.path().contains("/environments/")),
        "no environment is asked for"
    );
    assert_eq!(
        gate.host.machine.log("gh").last().map(String::as_str),
        Some("secret set TENIR_VERIFY_PRIVATE_KEY --repo alice/tenir-record")
    );
    assert_eq!(
        std::fs::read_to_string(gate.host.machine.path("gh-secret-TENIR_VERIFY_PRIVATE_KEY"))
            .expect("sealed by gh"),
        gate.verify_key,
        "the gate's app's key, from its file"
    );
    // The rest of the gate is set up, and checked on GitHub's runners.
    assert_eq!(
        bodies(&requests, "POST", &format!("{repo}/actions/variables")).len(),
        3
    );
    assert_eq!(
        bodies(&requests, "PATCH", &format!("{repo}/pulls/3")),
        [json!({ "state": "closed" })]
    );
    let state = gate.host.state();
    assert_eq!(
        state["gate"],
        json!({ "checkedWith": 3, "imageRepository": "ghcr.io/tenir-dev/tenir" }),
        "{state:#}"
    );
    let note = state["done"]["gate"]["note"].as_str().expect("note");
    assert!(note.contains("the keeper enforces the gate"), "{note}");
    // The person is told, in the step's note that status gives.
    let status = gate
        .host
        .tenir(&["onboard", "status", "--json", "--api", &gate.api]);
    let report = parsed(&status);
    let gate_step = report["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|s| s["id"] == "gate")
        .expect("gate");
    assert!(
        gate_step["note"].as_str().is_some_and(|n| n.starts_with(
            "no environment and no ruleset, which alice's plan allows none of on a private repository: the keeper enforces the gate; "
        )),
        "{gate_step:#}"
    );
    let said = format!("{}{}", both(&output), stdout(&status));
    for paid in ["GitHub Pro", "GitHub Team", "upgrade"] {
        assert!(!said.contains(paid), "{paid}: {said}");
    }
}

// From the sample task to "kept": a stand-in of the record on GitHub whose
// keeper answers as the real one does, each move a reaction to the person's:
// a card on the declaration, the first build once it is accepted, the end of
// the build once its approval is in, the placement, and the proof.

/// The token of the person's own sign-in, as `tenir login` keeps it.
const SIGN_IN: &str = "ghu_SignInTokenNeverToBePrinted00000000000";
/// Tenir's app's client secret, as its file holds it.
const CLIENT_SECRET: &str = "the-tenir-app-s-client-secret-0123456789abcdef";
const RECORD: &str = "/repos/alice/tenir-record";
const BOT: &str = "tenir-alice[bot]";
const VERIFY_APP: u64 = 5_957_373;
const BUILT: &str =
    include_str!("../../../fixtures/records/trees/built/platform/lab/platform.yaml");
const BUILDING: &str =
    include_str!("../../../fixtures/records/trees/building/platform/lab/platform.yaml");
const BUILD_ENTRY: &str =
    include_str!("../../../fixtures/records/trees/building/changelog/lab/build-lab-0-6-2.yaml");
const CHARTER: &str = include_str!("../../../fixtures/records/trees/built/charter/lab.yaml");

/// The echo the person declared, with Tenir's draft from its card.
fn echo_image() -> String {
    format!("localhost:5002/lab/echo@sha256:{}", "e".repeat(64))
}

fn echo_complete() -> String {
    format!(
        "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: {}\nrun: {{ finishWithin: 5m }}\nallocation: {{ cpu: 500m, memory: 512Mi, atOnce: 1 }}\npass: 2 of 2\n",
        echo_image()
    )
}

const ECHO_SCENARIO: &str = "kind: Scenario\nversion: v1alpha1\ngoal: Write the release notes\ncheck: { output: \"^The goal was: Write the release notes$\" }\n";

fn echo_placed() -> String {
    format!(
        "{BUILT}workloads:\n  - workload: growth/echo\n    image: localhost:5002/lab/echo:wrap-1-2@sha256:{}\n    original: {}\n    command: [/usr/local/bin/agent]\n    finishWithin: 5m\n    allocation: {{ cpu: 500m, memory: 512Mi, atOnce: 1 }}\n",
        "f".repeat(64),
        echo_image()
    )
}

fn echo_proof(outcome: &str) -> String {
    format!(
        "kind: ChangelogEntry\nversion: v1alpha1\nsummary: Prove growth/echo with its scenarios\nreason: growth/echo runs on the platform\nclass: workload-same-version\nundo: none\nrule: {{ field: authority.workload-same-version, authority: alone }}\nworkloads: [growth/echo]\nopenedAt: 2026-11-28T01:00:00Z\nsteps:\n  - id: says-its-goal\n    summary: \"says-its-goal: {} of 2 runs passed, 2 needed\"\n    startedAt: 2026-11-28T01:00:00Z\n    finishedAt: 2026-11-28T01:02:00Z\n    result: {}\noutcome: {outcome}\n",
        if outcome == "done" { 2 } else { 0 },
        if outcome == "done" {
            "passed"
        } else {
            "failed"
        }
    )
}

/// The build's entry once every step has passed and the build is done.
fn build_done() -> String {
    let started = "  startedAt: '2026-11-21T09:00:00Z'\n";
    assert!(BUILD_ENTRY.contains(started));
    let mut done = BUILD_ENTRY.replace(
        started,
        &format!("{started}  finishedAt: '2026-11-21T09:30:00Z'\n  result: passed\n"),
    );
    done.push_str("outcome: done\n");
    done
}

/// The build's entry once a step has failed and the build is undone whole.
fn build_undone() -> String {
    let started = "  startedAt: '2026-11-21T09:00:00Z'\n";
    let mut undone = BUILD_ENTRY.replace(
        started,
        &format!("{started}  finishedAt: '2026-11-21T09:45:00Z'\n  result: undone\n"),
    );
    undone.push_str("outcome: undone\n");
    undone
}

const UNDO_DECISION: &str = "kind: Decision\nversion: v1alpha1\ncluster: lab\nowner: ops\ncause: build/lab/ax/server\nquestion: The server step of ax 28c414720e32 failed its checks in the platform's first build, which is undone whole.\noptions:\n  - { id: retry, summary: Build the platform again whole., cost: The build runs again from its first step. }\n  - { id: leave, summary: Leave ax out of the next build., cost: No workload that needs ax runs. }\nfallback: Nothing is built until ops answer.\nopenedAt: 2026-11-21T10:00:00Z\n";

/// Tenir's card on the declaration, with its draft of `echo`'s files.
fn card(on: &str) -> Value {
    let draft = tenir_githost::drafted::Draft {
        on: tenir_githost::Revision(on.to_owned()),
        files: [
            (
                "workloads/growth/echo/workload.yaml".to_owned(),
                echo_complete().into_bytes(),
            ),
            (
                "workloads/growth/echo/scenarios/says-its-goal/scenario.yaml".to_owned(),
                ECHO_SCENARIO.as_bytes().to_vec(),
            ),
        ]
        .into(),
    };
    json!({
        "id": 501, "user": { "login": BOT },
        "body": format!("growth/echo, as Tenir drafts it.\n\n{}", draft.section().expect("a card")),
        "created_at": "2026-11-28T00:10:00Z", "updated_at": "2026-11-28T00:10:00Z",
    })
}

/// The charter of `lab` with alice as its ops and its team growth's one
/// member, as onboarding writes it for one person.
fn lab_charter() -> String {
    let charter = CHARTER
        .replace("bot: tenir[bot]", &format!("bot: {BOT}"))
        .replace("ops: [avery]", "ops: [alice]")
        .replace("growth: [alice, bob]", "growth: [alice]");
    assert!(charter.contains(BOT) && charter.contains("ops: [alice]"));
    charter
}

/// A report of `tenir verify` in which `waiting` waits for ops.
fn needs_ops(waiting: &[&str]) -> String {
    let mut report = format!(
        "tenir verify: failed: {} of {} changes are not allowed yet\nauthor: {BOT}; approvals: none\n\nchanges:\n  allowed  changelog lab/an-entry added: Tenir writes the changelog\n",
        waiting.len(),
        waiting.len() + 1
    );
    for w in waiting {
        report.push_str(&format!(
            "  waiting  {w}:\n             approval from ops (alice): the charter's authority is ask\n"
        ));
    }
    report
}

/// A head's commit, as GitHub names one.
fn sha(n: u32) -> String {
    format!("{n:040x}")
}

/// Where the stand-in's story starts, and what it gets wrong.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum From {
    /// Nothing of the sample task yet.
    #[default]
    Start,
    /// The declaration is open, with Tenir's card on it.
    Declared,
    /// The build merged and failed, and its undo is open.
    /// The first build has merged, and its steps are under way.
    Building,
    Undoing,
    /// The undo merged, and its decision is open.
    Undone,
    /// The sample task is placed, and its proof failed.
    ProofFailed,
    /// A declaration merged before, its branch left, and the record's main
    /// reset to its base since: nothing of it on main.
    AcceptedBefore,
    /// A branch of the declaration's name that no pull request came from.
    BranchLeft,
    /// As `AcceptedBefore`, with a commit pushed to the branch after its
    /// pull request merged.
    BranchMoved,
}

#[derive(Clone, Copy, Default)]
struct KeepWrong {
    from: From,
    /// The build's pull request changes the charter too.
    outside: bool,
}

#[derive(Clone)]
struct Pr {
    number: u64,
    title: String,
    branch: String,
    head: String,
    author: String,
    open: bool,
    merged: bool,
    /// The files at its head.
    files: std::collections::BTreeMap<String, String>,
    /// The latest run of the gate's check on its head: conclusion, report.
    check: Option<(&'static str, String)>,
    comments: Vec<Value>,
    /// Tenir's card, which comes on the keeper's next tick.
    card: Option<Value>,
    body: String,
}

impl Pr {
    fn new(number: u64, title: &str, branch: &str, author: &str, head: String) -> Self {
        Self {
            number,
            title: title.into(),
            branch: branch.into(),
            head,
            author: author.into(),
            open: true,
            merged: false,
            files: Default::default(),
            check: None,
            comments: Vec::new(),
            card: None,
            body: String::new(),
        }
    }

    fn json(&self) -> Value {
        json!({
            "number": self.number, "title": self.title, "body": self.body,
            "state": if self.open { "open" } else { "closed" },
            "merged": self.merged,
            "merged_at": if self.merged { json!("2026-11-28T00:30:00Z") } else { Value::Null },
            "user": { "login": self.author },
            "head": { "ref": self.branch, "sha": self.head, "repo": { "id": 99, "full_name": "alice/tenir-record" } },
            "base": { "ref": "main", "repo": { "id": 99, "full_name": "alice/tenir-record" } },
            "html_url": format!("https://github.com/alice/tenir-record/pull/{}", self.number),
            "node_id": format!("PR_{}", self.number),
        })
    }
}

/// What the stand-in record holds and has seen.
struct World {
    wrong: KeepWrong,
    pulls: std::collections::BTreeMap<u64, Pr>,
    /// The record on main, by path.
    main: std::collections::BTreeMap<String, String>,
    /// Files committed to a branch before its pull request is opened.
    pending: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    /// Each request: method, path and query, token, body.
    seen: Vec<(String, String, String, Value)>,
    commits: u32,
    /// The files of each tree made for a commit.
    trees: Vec<Value>,
    /// The branches other than main, with their heads.
    branches: std::collections::BTreeMap<String, String>,
    /// The record's variables for its workflows.
    variables: std::collections::BTreeMap<String, String>,
    /// GitHub refuses a change of the record's variables.
    variables_refused: bool,
    /// The title of Tenir's build pull request.
    build_title: String,
}

impl World {
    fn new(wrong: KeepWrong) -> Self {
        let mut world = Self {
            wrong,
            pulls: Default::default(),
            main: Default::default(),
            pending: Default::default(),
            seen: Vec::new(),
            commits: 0,
            trees: Vec::new(),
            branches: Default::default(),
            variables: Default::default(),
            variables_refused: false,
            build_title: "Build the platform on lab: 9 steps of 5 components".into(),
        };
        world.main.insert("charter/lab.yaml".into(), lab_charter());
        // Ops' change of the charter, made during the run: it waits for ops,
        // and it is not onboarding's to approve.
        let mut charter = Pr::new(
            1,
            "The charter: a second team",
            "charter/teams",
            "alice",
            sha(1),
        );
        charter
            .files
            .insert("charter/lab.yaml".into(), lab_charter());
        charter.check = Some(("failure", needs_ops(&["charter lab changed"])));
        world.pulls.insert(1, charter);
        match wrong.from {
            From::Start => {}
            From::Declared => {
                let mut declared = Pr::new(
                    2,
                    "Declare growth/echo",
                    "declare/growth/echo",
                    "alice",
                    sha(0xd002),
                );
                declared.files.insert(
                    "workloads/growth/echo/workload.yaml".into(),
                    "# Declared with tenir declare.\nkind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: localhost:5002/lab/echo:1.0\n".into(),
                );
                declared.comments.push(card(&declared.head));
                world.pulls.insert(2, declared);
                world
                    .branches
                    .insert("declare/growth/echo".into(), sha(0xd002));
            }
            From::AcceptedBefore | From::BranchMoved => {
                // A head of its own: the stand-in names new commits from 0xd001.
                let mut declared = Pr::new(
                    2,
                    "Declare growth/echo",
                    "declare/growth/echo",
                    "alice",
                    sha(0xa002),
                );
                declared.files.insert(
                    "workloads/growth/echo/workload.yaml".into(),
                    echo_complete(),
                );
                declared.open = false;
                declared.merged = true;
                world.pulls.insert(2, declared);
                // The branch is where its pull request left it, or one
                // commit on.
                let head = if wrong.from == From::BranchMoved {
                    sha(0xa003)
                } else {
                    sha(0xa002)
                };
                world.branches.insert("declare/growth/echo".into(), head);
            }
            From::BranchLeft => {
                world
                    .branches
                    .insert("declare/growth/echo".into(), sha(0xb4a));
            }
            From::Undoing => {
                world.accepted();
                world
                    .main
                    .insert("platform/lab/platform.yaml".into(), BUILDING.into());
                world.main.insert(
                    "changelog/lab/build-lab-0-6-2.yaml".into(),
                    BUILD_ENTRY.into(),
                );
                let mut undo = Pr::new(
                    3,
                    "Build the platform on lab: the ax-server step failed its checks",
                    "tenir/build-lab-0-6-2-undo",
                    BOT,
                    sha(0xb3),
                );
                undo.body = "The server step of ax 28c414720e32 failed its checks: ax-server is not ready after 30 minutes\n\nThis pull request undoes the build whole.".into();
                for f in [
                    "platform/lab/platform.yaml",
                    "changelog/lab/build-lab-0-6-2.yaml",
                    "decisions/build-lab-0-6-2-ax-server-check.yaml",
                ] {
                    undo.files.insert(f.into(), String::new());
                }
                undo.check = Some((
                    "failure",
                    needs_ops(&["component lab/ax removed [platform-remove, undo none]"]),
                ));
                world.pulls.insert(3, undo);
            }
            From::Building => {
                world.accepted();
                world
                    .main
                    .insert("platform/lab/platform.yaml".into(), BUILDING.into());
                world.main.insert(
                    "changelog/lab/build-lab-0-6-2.yaml".into(),
                    BUILD_ENTRY.into(),
                );
            }
            From::Undone => {
                world.accepted();
                world.undone();
            }
            From::ProofFailed => {
                world.accepted();
                world
                    .main
                    .insert("changelog/lab/build-lab-0-6-2.yaml".into(), build_done());
                world
                    .main
                    .insert("platform/lab/platform.yaml".into(), echo_placed());
                world.main.insert(
                    format!("changelog/lab/prove-growth-echo-{}.yaml", "f".repeat(12)),
                    echo_proof("failed"),
                );
            }
        }
        world
    }

    /// The declaration, accepted and merged before the run.
    fn accepted(&mut self) {
        let mut declared = Pr::new(
            2,
            "Declare growth/echo",
            "declare/growth/echo",
            "alice",
            sha(0xd9),
        );
        declared.open = false;
        declared.merged = true;
        self.pulls.insert(2, declared);
        self.main.insert(
            "workloads/growth/echo/workload.yaml".into(),
            echo_complete(),
        );
        self.main.insert(
            "workloads/growth/echo/scenarios/says-its-goal/scenario.yaml".into(),
            ECHO_SCENARIO.into(),
        );
    }

    /// The build undone whole, and the decision that asks ops whether to
    /// build again.
    fn undone(&mut self) {
        self.main.remove("platform/lab/platform.yaml");
        self.main
            .insert("changelog/lab/build-lab-0-6-2.yaml".into(), build_undone());
        self.main.insert(
            "decisions/build-lab-0-6-2-ax-server-check.yaml".into(),
            UNDO_DECISION.into(),
        );
    }

    fn next(&self) -> u64 {
        self.pulls.keys().max().copied().unwrap_or(0) + 1
    }

    /// The keeper's move once the declaration has merged: the first build.
    fn open_build(&mut self) {
        let n = self.next();
        let title = self.build_title.clone();
        let mut build = Pr::new(n, &title, "tenir/build-lab-0-6-2", BOT, sha(0xb1));
        for f in [
            "platform/lab/platform.yaml",
            "platform/lab/system/ax/server.yaml",
            "changelog/lab/build-lab-0-6-2.yaml",
        ] {
            build.files.insert(f.into(), String::new());
        }
        if self.wrong.outside {
            build.files.insert("charter/lab.yaml".into(), String::new());
        }
        build.check = Some((
            "failure",
            needs_ops(&[
                "component lab/agent-substrate installed at v1.0.1 [platform-install, undo revert]",
                "component lab/ax installed at 28c414720e32 [platform-install, undo revert]",
            ]),
        ));
        self.pulls.insert(n, build);
    }

    /// What the keeper does once a pull request of its own is approved at
    /// its head: the gate passes it and the keeper merges it, then takes
    /// the next step.
    fn approved(&mut self, number: u64) {
        let Some(pr) = self.pulls.get_mut(&number) else {
            return;
        };
        pr.check = Some(("success", "tenir verify: passed".into()));
        pr.open = false;
        pr.merged = true;
        let title = pr.title.clone();
        if title.starts_with("Build the platform on lab: 9 steps") {
            self.main
                .insert("platform/lab/platform.yaml".into(), BUILDING.into());
            self.main.insert(
                "changelog/lab/build-lab-0-6-2.yaml".into(),
                BUILD_ENTRY.into(),
            );
            let n = self.next();
            let mut done = Pr::new(
                n,
                "Build the platform on lab: done",
                "tenir/build-lab-0-6-2-done",
                BOT,
                sha(0xe1),
            );
            for f in [
                "platform/lab/platform.yaml",
                "changelog/lab/build-lab-0-6-2.yaml",
            ] {
                done.files.insert(f.into(), String::new());
            }
            done.check = Some(("success", "tenir verify: passed".into()));
            self.pulls.insert(n, done);
        } else if title.starts_with("Build the platform on lab: the ") {
            self.undone();
        } else if title == "Place growth/echo on lab" {
            self.main
                .insert("platform/lab/platform.yaml".into(), echo_placed());
            self.main.insert(
                format!("changelog/lab/prove-growth-echo-{}.yaml", "f".repeat(12)),
                echo_proof("done"),
            );
        }
    }

    /// The keeper merges the end of the build once its gate has passed,
    /// and then opens the placement.
    fn ended(&mut self, number: u64) {
        let Some(pr) = self.pulls.get_mut(&number) else {
            return;
        };
        if !pr.open {
            return;
        }
        pr.open = false;
        pr.merged = true;
        self.main
            .insert("platform/lab/platform.yaml".into(), BUILT.into());
        self.main
            .insert("changelog/lab/build-lab-0-6-2.yaml".into(), build_done());
        let n = self.next();
        let mut place = Pr::new(
            n,
            "Place growth/echo on lab",
            "tenir/place/growth/echo-ffffffffffff",
            BOT,
            sha(0x91),
        );
        for f in [
            "platform/lab/platform.yaml",
            "platform/lab/apps/growth/echo/cronjob.yaml",
        ] {
            place.files.insert(f.into(), String::new());
        }
        place.check = Some((
            "failure",
            needs_ops(&["workload lab/growth/echo placed [team]"]),
        ));
        self.pulls.insert(n, place);
    }

    fn blob(text: &str) -> String {
        use sha2::Digest as _;
        let hex: String = sha2::Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        hex[..40].to_owned()
    }

    fn content(path: &str, text: &str) -> Value {
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode(text);
        json!({
            "type": "file", "encoding": "base64", "content": encoded, "size": text.len(),
            "name": path.rsplit('/').next().unwrap_or(path), "path": path, "sha": Self::blob(text),
            "url": format!("https://api.github.com{RECORD}/contents/{path}"),
            "html_url": format!("https://github.com/alice/tenir-record/blob/main/{path}"),
            "git_url": format!("https://api.github.com{RECORD}/git/blobs/{}", Self::blob(text)),
            "download_url": Value::Null,
            "_links": {
                "self": format!("https://api.github.com{RECORD}/contents/{path}"),
                "git": format!("https://api.github.com{RECORD}/git/blobs/{}", Self::blob(text)),
                "html": format!("https://github.com/alice/tenir-record/blob/main/{path}"),
            },
        })
    }

    fn answer(
        &mut self,
        verb: &str,
        at: &str,
        query: &std::collections::BTreeMap<String, String>,
        body: &Value,
    ) -> ResponseTemplate {
        let ok = |body: Value| ResponseTemplate::new(200).set_body_json(body);
        let missing =
            || ResponseTemplate::new(404).set_body_json(json!({ "message": "Not Found" }));
        let rest = at.strip_prefix(RECORD).unwrap_or(at);
        let parts: Vec<&str> = rest.trim_start_matches('/').split('/').collect();
        match (verb, parts.as_slice()) {
            ("POST", ["graphql"]) if body["variables"]["gone"].is_string() => {
                let name = body["variables"]["name"].as_str().unwrap_or_default();
                self.branches
                    .remove(name.trim_start_matches("refs/heads/"))
                    .expect("the branch that goes is there");
                ok(json!({ "data": { "updateRefs": { "clientMutationId": null } } }))
            }
            ("POST", ["graphql"]) if at == "/graphql" => {
                let id = body["variables"]["id"].as_str().unwrap_or_default();
                let number: u64 = id.trim_start_matches("PR_").parse().unwrap_or_default();
                let Some(pr) = self.pulls.get_mut(&number) else {
                    return ok(json!({ "errors": [{ "message": "no such pull request" }] }));
                };
                pr.open = false;
                pr.merged = true;
                let files = pr.files.clone();
                for (path, text) in files {
                    self.main.insert(path, text);
                }
                if number == 2 {
                    self.open_build();
                }
                ok(
                    json!({ "data": { "mergePullRequest": { "pullRequest": { "number": number } } } }),
                )
            }
            ("GET", [""]) => ok(
                json!({ "id": 99, "private": true, "default_branch": "main", "full_name": "alice/tenir-record" }),
            ),
            ("GET", ["rules", "branches", "main"]) => ok(json!([])),
            ("GET", ["pulls"]) => {
                let state = query.get("state").map_or("open", String::as_str);
                let head = query
                    .get("head")
                    .map(|h| h.trim_start_matches("alice:").to_owned());
                let pulls: Vec<Value> = self
                    .pulls
                    .values()
                    .filter(|p| state == "all" || p.open == (state == "open"))
                    .filter(|p| head.as_ref().is_none_or(|h| *h == p.branch))
                    .map(Pr::json)
                    .collect();
                ok(json!(pulls))
            }
            ("POST", ["pulls"]) => {
                let branch = body["head"].as_str().unwrap_or_default().to_owned();
                let n = self.next();
                self.commits += 1;
                let mut pr = Pr::new(
                    n,
                    body["title"].as_str().unwrap_or_default(),
                    &branch,
                    "alice",
                    sha(0xd000 + self.commits),
                );
                pr.files = self.pending.remove(&branch).unwrap_or_default();
                pr.body = body["body"].as_str().unwrap_or_default().to_owned();
                // The keeper picks the declaration up and posts its card.
                pr.card = Some(card(&pr.head));
                pr.check = Some(("success", "tenir verify: passed".into()));
                let json = pr.json();
                self.pulls.insert(n, pr);
                ResponseTemplate::new(201).set_body_json(json)
            }
            ("GET", ["pulls", n]) => match self.pulls.get(&n.parse().unwrap_or_default()) {
                Some(pr) => ok(pr.json()),
                None => missing(),
            },
            // Main has not moved past a pull request here, and what a branch
            // alone holds is one commit of somebody else's.
            ("GET", ["compare", range]) => {
                let tip = range.rsplit("...").next().unwrap_or_default();
                let alone = [sha(0xa003), sha(0xb4a)].contains(&tip.to_owned());
                let commits = if alone {
                    json!([{ "author": { "login": "bob" }, "commit": { "message": "A try" } }])
                } else {
                    json!([])
                };
                ok(json!({
                    "ahead_by": u8::from(alone), "behind_by": 0, "commits": commits,
                    "base_commit": { "sha": sha(0) }, "files": [{ "filename": "notes.md" }],
                    "html_url": format!("https://github.com/alice/tenir-record/compare/{range}"),
                }))
            }
            ("GET", ["pulls", n, "files"]) => {
                match self.pulls.get(&n.parse().unwrap_or_default()) {
                    Some(pr) => ok(json!(
                        pr.files
                            .keys()
                            .map(|f| json!({ "filename": f }))
                            .collect::<Vec<_>>()
                    )),
                    None => missing(),
                }
            }
            ("GET", ["pulls", n, "reviews"]) => {
                let number: u64 = n.parse().unwrap_or_default();
                let reviews: Vec<Value> = self
                    .seen
                    .iter()
                    .filter(|(v, p, _, _)| v == "POST" && p == &format!("{RECORD}/pulls/{number}/reviews"))
                    .map(|(_, _, _, b)| json!({ "user": { "login": "alice" }, "commit_id": b["commit_id"], "state": "APPROVED" }))
                    .collect();
                ok(json!(reviews))
            }
            ("POST", ["pulls", n, "reviews"]) => {
                let number: u64 = n.parse().unwrap_or_default();
                let Some(pr) = self.pulls.get(&number) else {
                    return missing();
                };
                if pr.author == "alice" {
                    // GitHub takes no approval of one's own pull request.
                    return ResponseTemplate::new(422).set_body_json(
                        json!({ "message": "Can not approve your own pull request" }),
                    );
                }
                // A review that names no commit is on the latest head.
                if body["commit_id"].as_str().is_none_or(|c| c == pr.head) {
                    self.approved(number);
                }
                ok(json!({ "id": 7, "state": "APPROVED" }))
            }
            ("GET", ["issues", n, "comments"]) => {
                match self.pulls.get_mut(&n.parse().unwrap_or_default()) {
                    Some(pr) => {
                        // The keeper posts its card on its next tick: after the
                        // first read.
                        let comments = json!(pr.comments);
                        if let Some(card) = pr.card.take() {
                            pr.comments.push(card);
                        }
                        ok(comments)
                    }
                    None => missing(),
                }
            }
            ("GET", ["commits", head, "check-runs"]) => {
                let Some(mut pr) = self.pulls.values().find(|p| p.head == *head).cloned() else {
                    return ok(json!({ "total_count": 0, "check_runs": [] }));
                };
                if pr.branch == "declare/growth/echo" {
                    // The gate judges the declaration by its file: without
                    // Tenir's draft, it is not complete.
                    let complete = pr.files.get("workloads/growth/echo/workload.yaml")
                        == Some(&echo_complete());
                    pr.check = Some(if complete {
                        ("success", "tenir verify: passed".to_owned())
                    } else {
                        (
                            "failure",
                            "tenir verify: failed: 1 of 1 changes is not allowed\n\nchanges:\n  refused  workload growth/echo added: its file misses its run, its allocation and its pass rule\n".to_owned(),
                        )
                    });
                }
                if pr.title == "Build the platform on lab: done" {
                    // Once the gate has passed it, the keeper merges it.
                    self.ended(pr.number);
                }
                let runs: Vec<Value> = pr
                    .check
                    .iter()
                    .map(|(conclusion, report)| {
                        json!({
                            "id": 900 + pr.number, "name": "tenir/verify", "status": "completed", "conclusion": conclusion,
                            "app": { "id": VERIFY_APP, "slug": "tenir-verify-alice" },
                            "output": { "title": "Not every change is allowed yet", "summary": format!("```\n{report}\n```") },
                        })
                    })
                    .collect();
                ok(json!({ "total_count": runs.len(), "check_runs": runs }))
            }
            ("POST", ["actions", "workflows", _, "dispatches"]) => ResponseTemplate::new(204),
            ("POST" | "PATCH", ["actions", "variables", ..]) if self.variables_refused => {
                ResponseTemplate::new(403)
                    .set_body_json(json!({ "message": "Resource not accessible by integration" }))
            }
            ("POST", ["actions", "variables"]) => {
                let name = body["name"].as_str().unwrap_or_default().to_owned();
                let value = body["value"].as_str().unwrap_or_default().to_owned();
                match self.variables.entry(name) {
                    std::collections::btree_map::Entry::Occupied(_) => ResponseTemplate::new(409)
                        .set_body_json(json!({ "message": "Already exists" })),
                    std::collections::btree_map::Entry::Vacant(free) => {
                        free.insert(value);
                        ResponseTemplate::new(201)
                    }
                }
            }
            ("PATCH", ["actions", "variables", name]) => {
                let value = body["value"].as_str().unwrap_or_default().to_owned();
                match self.variables.get_mut(*name) {
                    Some(kept) => {
                        *kept = value;
                        ResponseTemplate::new(204)
                    }
                    None => missing(),
                }
            }
            ("GET", ["git", "ref", "heads", "main"]) => {
                ok(json!({ "object": { "sha": sha(0x3a1) } }))
            }
            ("GET", ["git", "ref", "heads", branch @ ..]) => {
                match self.branches.get(&branch.join("/")) {
                    Some(head) => ok(json!({ "object": { "sha": head } })),
                    None => missing(),
                }
            }
            ("POST", ["git", "refs"]) => {
                let name = body["ref"]
                    .as_str()
                    .unwrap_or_default()
                    .trim_start_matches("refs/heads/")
                    .to_owned();
                let head = body["sha"].as_str().unwrap_or_default().to_owned();
                // GitHub refuses a branch that is there already.
                match self.branches.entry(name) {
                    std::collections::btree_map::Entry::Occupied(_) => ResponseTemplate::new(422)
                        .set_body_json(json!({ "message": "Reference already exists" })),
                    std::collections::btree_map::Entry::Vacant(free) => {
                        free.insert(head);
                        ResponseTemplate::new(201).set_body_json(json!({ "ref": body["ref"] }))
                    }
                }
            }
            ("GET", ["git", "trees", "main"]) => {
                let tree: Vec<Value> = self
                    .main
                    .iter()
                    .map(|(path, text)| json!({ "path": path, "type": "blob", "sha": Self::blob(text) }))
                    .collect();
                ok(json!({ "sha": sha(0x3a1), "tree": tree, "truncated": false }))
            }
            ("GET", ["git", "blobs", blob]) => {
                match self.main.values().find(|t| Self::blob(t) == *blob) {
                    Some(text) => {
                        use base64::Engine as _;
                        let encoded = base64::engine::general_purpose::STANDARD.encode(text);
                        ok(json!({ "sha": blob, "encoding": "base64", "content": encoded }))
                    }
                    None => missing(),
                }
            }
            ("GET", ["contents", ..]) => {
                let path = parts[1..].join("/");
                let reference = query.get("ref").cloned().unwrap_or_else(|| "main".into());
                let text = if reference == "main" {
                    self.main.get(&path).cloned()
                } else {
                    self.pulls
                        .values()
                        .find(|p| p.head == reference || (p.branch == reference && p.open))
                        .and_then(|p| p.files.get(&path).cloned())
                };
                match text {
                    Some(text) => ok(Self::content(&path, &text)),
                    None => missing(),
                }
            }
            ("GET", ["git", "commits", on]) => ok(json!({ "tree": { "sha": on } })),
            ("POST", ["git", "trees"]) => {
                self.trees.push(body["tree"].clone());
                let tree = sha(0xe000 + self.commits);
                ResponseTemplate::new(201).set_body_json(json!({ "sha": tree }))
            }
            // Its files are those of the last tree.
            ("POST", ["git", "commits"]) => {
                self.commits += 1;
                let head = sha(0xd000 + self.commits);
                ResponseTemplate::new(201).set_body_json(json!({ "sha": head }))
            }
            ("PATCH", ["git", "refs", "heads", branch @ ..]) => {
                let branch = branch.join("/");
                let files = self.trees.last().cloned().unwrap_or_default();
                let mut pulls = self.pulls.values_mut();
                let Some(pr) = pulls.find(|p| p.branch == branch && p.open) else {
                    return missing();
                };
                for file in files.as_array().into_iter().flatten() {
                    let text = |field: &str| file[field].as_str().unwrap_or_default().to_owned();
                    pr.files.insert(text("path"), text("content"));
                }
                pr.head = body["sha"].as_str().unwrap_or_default().to_owned();
                ok(json!({}))
            }
            ("PUT", ["contents", ..]) => {
                use base64::Engine as _;
                let path = parts[1..].join("/");
                let branch = body["branch"].as_str().unwrap_or_default().to_owned();
                let text = base64::engine::general_purpose::STANDARD
                    .decode(body["content"].as_str().unwrap_or_default())
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                self.commits += 1;
                let head = sha(0xd000 + self.commits);
                match self
                    .pulls
                    .values_mut()
                    .find(|p| p.branch == branch && p.open)
                {
                    Some(pr) => {
                        pr.files.insert(path, text);
                        pr.head.clone_from(&head);
                    }
                    None => {
                        self.pending.entry(branch).or_default().insert(path, text);
                    }
                }
                ResponseTemplate::new(201).set_body_json(json!({ "commit": { "sha": head } }))
            }
            _ => missing(),
        }
    }
}

/// The stand-in's answers, from the world it holds.
#[derive(Clone)]
struct Keeper(std::sync::Arc<std::sync::Mutex<World>>);

impl wiremock::Respond for Keeper {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let mut world = self.0.lock().expect("the world");
        let query: std::collections::BTreeMap<String, String> = request
            .url
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        let token = request
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.rsplit(' ').next().unwrap_or(v).to_owned())
            .unwrap_or_default();
        let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        let at = request.url.path().to_owned();
        let answer = world.answer(request.method.as_str(), &at, &query, &body);
        let shown = match request.url.query() {
            Some(q) => format!("{at}?{q}"),
            None => at,
        };
        world
            .seen
            .push((request.method.to_string(), shown, token, body));
        answer
    }
}

/// A machine whose onboarding is done up to the sample task, with the
/// person signed in, and the stand-in record.
struct Sample {
    host: Host,
    world: std::sync::Arc<std::sync::Mutex<World>>,
    _github: MockServer,
    _cluster: MockServer,
    _registry: MockServer,
    /// Docker Hub, with the sample's base image.
    hub: Served,
    /// The person's registry, `localhost:5002`, with the base's layers.
    pushed: Served,
    /// The Jobs the cluster ran: the sample's.
    jobs: Jobs,
    api: String,
}

/// The cluster runs its Jobs: the stand-in runs a Job's container as
/// `tenir` on this machine, with its arguments, and with an empty Docker
/// configuration in place of the push Secret, since the stand-in registries
/// let anyone push. What it printed is the pod's log.
#[derive(Clone, Default)]
struct Jobs(
    std::sync::Arc<std::sync::Mutex<Vec<JobRan>>>,
    /// What the mounted Secret holds on the cluster: an empty Docker
    /// configuration unless a test puts credentials in it.
    std::sync::Arc<std::sync::Mutex<Option<String>>>,
    /// What kubelet says when a test has it fail to pull the Job's image:
    /// the Job then never runs, and its pod waits.
    std::sync::Arc<std::sync::Mutex<Option<String>>>,
);

#[derive(Clone, Debug)]
struct JobRan {
    spec: Value,
    succeeded: bool,
    log: String,
    /// Kubelet's message, when it could not pull the Job's image.
    not_pulled: Option<String>,
}

impl Jobs {
    async fn mount(&self, cluster: &MockServer) {
        Mock::given(wiremock::matchers::path_regex(
            r"^/apis/batch/v1/namespaces/tenir-system/jobs(/.*)?$|^/api/v1/namespaces/tenir-system/pods(/.*)?$",
        ))
        .respond_with(self.clone())
        .mount(cluster)
        .await;
    }

    /// The Jobs the cluster was asked to run.
    fn ran(&self) -> Vec<JobRan> {
        self.0.lock().expect("the Jobs").clone()
    }
}

impl wiremock::Respond for Jobs {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let at = request.url.path().to_owned();
        let mut ran = self.0.lock().expect("the Jobs");
        let index = |name: &str| {
            name.trim_start_matches("tenir-sample-")
                .split('-')
                .next()
                .and_then(|n| n.parse::<usize>().ok())
                .and_then(|n| n.checked_sub(1))
        };
        match request.method.as_str() {
            "POST" if at.ends_with("/jobs") => {
                let spec: Value = serde_json::from_slice(&request.body).expect("a Job");
                if let Some(message) = self.2.lock().expect("the pull").clone() {
                    ran.push(JobRan {
                        spec,
                        succeeded: false,
                        log: String::new(),
                        not_pulled: Some(message),
                    });
                    return ResponseTemplate::new(201).set_body_json(json!({
                        "apiVersion": "batch/v1", "kind": "Job",
                        "metadata": { "name": format!("tenir-sample-{}", ran.len()), "namespace": "tenir-system" },
                    }));
                }
                let mut args: Vec<String> =
                    spec["spec"]["template"]["spec"]["containers"][0]["args"]
                        .as_array()
                        .expect("args")
                        .iter()
                        .map(|a| a.as_str().expect("an argument").to_owned())
                        .collect();
                // The mounted Secret, in a file of this Job's own, gone
                // once the Job ran.
                let config = tempfile::Builder::new()
                    .prefix("tenir-sample-config-")
                    .suffix(".json")
                    .tempfile()
                    .expect("config");
                let secret = self.1.lock().expect("the Secret").clone();
                std::fs::write(
                    config.path(),
                    secret.as_deref().unwrap_or(r#"{"auths":{}}"#),
                )
                .expect("config");
                if let Some(at) = args.iter().position(|a| a == "--registry-config") {
                    args[at + 1] = config.path().display().to_string();
                }
                let output = Command::new(env!("CARGO_BIN_EXE_tenir"))
                    .args(&args)
                    .env_clear()
                    .output()
                    .expect("tenir");
                ran.push(JobRan {
                    spec,
                    succeeded: output.status.success(),
                    log: format!(
                        "{}{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    ),
                    not_pulled: None,
                });
                ResponseTemplate::new(201).set_body_json(json!({
                    "apiVersion": "batch/v1", "kind": "Job",
                    "metadata": { "name": format!("tenir-sample-{}", ran.len()), "namespace": "tenir-system" },
                }))
            }
            "GET" if at.contains("/jobs/") => {
                let name = at.rsplit('/').next().unwrap_or_default();
                let Some(job) = index(name).and_then(|i| ran.get(i)) else {
                    return ResponseTemplate::new(404);
                };
                let status = if job.not_pulled.is_some() {
                    json!({ "active": 1 })
                } else if job.succeeded {
                    json!({ "succeeded": 1 })
                } else {
                    json!({ "failed": 1 })
                };
                ResponseTemplate::new(200).set_body_json(json!({
                    "apiVersion": "batch/v1", "kind": "Job",
                    "metadata": { "name": name, "namespace": "tenir-system" },
                    "status": status,
                }))
            }
            "GET" if at.ends_with("/pods") => {
                let selector = request
                    .url
                    .query_pairs()
                    .find(|(k, _)| k == "labelSelector")
                    .map(|(_, v)| v.to_string())
                    .unwrap_or_default();
                let job = selector.trim_start_matches("job-name=");
                let mut pod = json!({ "metadata": { "name": format!("{job}-pod"), "namespace": "tenir-system" } });
                if let Some(message) = index(job)
                    .and_then(|i| ran.get(i))
                    .and_then(|j| j.not_pulled.clone())
                {
                    pod["status"] = json!({ "containerStatuses": [{
                        "name": "job", "image": "", "imageID": "", "ready": false, "restartCount": 0,
                        "state": { "waiting": { "reason": "ErrImagePull", "message": message } },
                    }] });
                }
                ResponseTemplate::new(200).set_body_json(json!({
                    "apiVersion": "v1", "kind": "PodList", "metadata": {},
                    "items": [pod],
                }))
            }
            "GET" if at.ends_with("/log") => {
                let pod = at
                    .trim_end_matches("/log")
                    .rsplit('/')
                    .next()
                    .unwrap_or_default();
                let job = pod.trim_end_matches("-pod");
                match index(job).and_then(|i| ran.get(i)) {
                    Some(job) => ResponseTemplate::new(200).set_body_string(job.log.clone()),
                    None => ResponseTemplate::new(404),
                }
            }
            "DELETE" => ResponseTemplate::new(200).set_body_json(json!({
                "apiVersion": "v1", "kind": "Status", "status": "Success", "metadata": {},
            })),
            _ => ResponseTemplate::new(405),
        }
    }
}

/// A file of the sample's base image, as Docker Hub serves it.
macro_rules! alpine {
    ($file:literal) => {
        &include_bytes!(concat!("fixtures/alpine/", $file))[..]
    };
}

/// Docker Hub's answer for the sample's base image, whose layers it lacks.
async fn docker_hub() -> Served {
    let hub = Served::open().await;
    {
        let mut holds = hub.holds();
        let index = holds.put_manifest(
            "library/alpine",
            "application/vnd.oci.image.index.v1+json",
            alpine!("index.json"),
        );
        assert!(
            include_str!("../../../fixtures/agents/echo/Dockerfile").contains(&index),
            "the sample's base image is not the one in fixtures/alpine"
        );
        for manifest in [
            alpine!("amd64-manifest.json"),
            alpine!("arm64-manifest.json"),
        ] {
            let media_type = "application/vnd.oci.image.manifest.v1+json";
            holds.put_manifest("library/alpine", media_type, manifest);
        }
        for config in [alpine!("amd64-config.json"), alpine!("arm64-config.json")] {
            holds.put_blob(config);
        }
    }
    hub
}

/// Puts the base's layers into the person's registry, as a push of it did.
fn holding_the_base(registry: Served) -> Served {
    for manifest in [
        alpine!("amd64-manifest.json"),
        alpine!("arm64-manifest.json"),
    ] {
        let manifest: Value = serde_json::from_slice(manifest).expect("JSON");
        for layer in manifest["layers"].as_array().expect("layers") {
            let digest = layer["digest"].as_str().expect("digest").to_owned();
            registry.holds().blobs.insert(digest, Vec::new());
        }
    }
    registry
}

impl Sample {
    async fn new(wrong: KeepWrong) -> Self {
        let github = github().await;
        let world = std::sync::Arc::new(std::sync::Mutex::new(World::new(wrong)));
        Mock::given(wiremock::matchers::path_regex(
            r"^(/repos/alice/tenir-record(/.*)?|/graphql)$",
        ))
        .respond_with(Keeper(world.clone()))
        .mount(&github)
        .await;
        let cluster = cluster_stand_in().await;
        let jobs = Jobs::default();
        jobs.mount(&cluster).await;
        let registry = registry().await;
        let host = Host::new(&cluster);
        let keys = host.machine.path("tenir/onboard/lab");
        std::fs::create_dir_all(&keys).expect("keys' folder");
        let secret_file = keys.join("tenir-alice.client-secret");
        std::fs::write(&secret_file, format!("{CLIENT_SECRET}\n")).expect("secret");
        std::fs::set_permissions(&secret_file, std::fs::Permissions::from_mode(0o600))
            .expect("chmod");
        let at = json!({ "at": "2026-11-20T00:00:00Z" });
        let mut done = serde_json::Map::new();
        for step in [
            "owner",
            "repository",
            "cluster",
            "team",
            "preflight",
            "record",
            "verify-app",
            "verify-install",
            "tenir-app",
            "tenir-install",
            "images",
            "gate",
            "install",
            "context",
        ] {
            done.insert(step.into(), at.clone());
        }
        let state = json!({
            "version": 1, "cluster": "lab",
            "chosen": {
                "owner": "alice", "repository": "tenir-record", "team": "growth",
                "context": CONTEXT, "registry": "localhost:5002/lab",
            },
            "done": done,
            "apps": {
                "verify": { "id": VERIFY_APP, "slug": "tenir-verify-alice", "clientId": "Iv23liVerify", "installationId": 186_604_145, "keyFile": "/nowhere/verify.pem" },
                "tenir": { "id": 5_957_378, "slug": "tenir-alice", "clientId": "Iv23liTenir", "installationId": 186_604_298, "keyFile": "/nowhere/tenir.pem", "clientSecretFile": secret_file.display().to_string() },
            },
            "record": { "repository": "alice/tenir-record", "defaultBranch": "main", "commit": "c0ffee" },
            "agreed": { "cluster": "2026-11-20T00:00:00Z", "github": "2026-11-20T00:00:00Z" },
        });
        std::fs::create_dir_all(host.machine.path("tenir/onboard")).expect("onboard's folder");
        std::fs::write(
            host.machine.path("tenir/onboard/lab.json"),
            state.to_string(),
        )
        .expect("state");
        let sign_in = json!({
            "login": "alice", "clientId": "Iv23liTenir", "github": "https://github.com",
            "token": SIGN_IN, "refreshToken": "ghr_RefreshNeverToBePrinted000000000000000", "expiresAt": 4_102_444_800_i64,
        });
        std::fs::write(host.machine.path("tenir/login.json"), sign_in.to_string())
            .expect("sign-in");
        let api = github.uri();
        let sample = Self {
            host,
            world,
            _github: github,
            _cluster: cluster,
            _registry: registry,
            hub: docker_hub().await,
            pushed: holding_the_base(Served::open().await),
            jobs,
            api,
        };
        sample.reach();
        sample
    }

    /// Has the step `sample` reach Docker Hub and the person's registry at
    /// their stand-ins.
    fn reach(&self) {
        *self.host.machine.endpoints.lock().expect("the endpoints") = format!(
            "docker.io=http://{},localhost:5002=http://{}",
            self.hub.host(),
            self.pushed.host()
        );
    }

    /// The image pushed as `lab/echo:1.0`: its manifest, its digest and its
    /// config.
    fn image(&self) -> (Value, String, Value) {
        let holds = self.pushed.holds();
        let (manifest, digest) = holds.manifest("lab/echo", "1.0");
        let config = &holds.blobs[manifest["config"]["digest"].as_str().expect("digest")];
        let config = serde_json::from_slice(config).expect("JSON");
        (manifest, digest, config)
    }

    /// The cluster's nodes, of these architectures, in place of its own.
    async fn nodes(&self, architectures: &[&str]) {
        let items: Vec<Value> = architectures
            .iter()
            .enumerate()
            .map(|(n, architecture)| {
                let mut node = json!({
                    "metadata": { "name": format!("node-{n}") },
                    "status": { "conditions": [{ "type": "Ready", "status": "True" }] },
                });
                let mut responses: Value =
                    serde_json::from_str(RECORDED_CLUSTER).expect("recorded responses");
                node["status"]["nodeInfo"] =
                    responses["/api/v1/nodes"]["items"][0]["status"]["nodeInfo"].take();
                node["status"]["nodeInfo"]["architecture"] = json!(architecture);
                node
            })
            .collect();
        Mock::given(method("GET"))
            .and(path("/api/v1/nodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({ "kind": "NodeList", "apiVersion": "v1", "metadata": {}, "items": items }),
            ))
            .with_priority(1)
            .mount(&self._cluster)
            .await;
    }

    fn run(&self, flags: &[&str]) -> Output {
        let mut args = vec!["onboard", "--cluster", "lab", "--api", &self.api];
        args.extend_from_slice(flags);
        self.host.tenir(&args)
    }

    /// The approvals posted by anyone but `tenir accept`: number, head, token.
    fn approvals(&self) -> Vec<(u64, String, String)> {
        let world = self.world.lock().expect("the world");
        world
            .seen
            .iter()
            .filter(|(verb, at, _, body)| {
                verb == "POST"
                    && at.ends_with("/reviews")
                    && body["event"] == "APPROVE"
                    && body["body"] != "Accepted with tenir accept."
            })
            .map(|(_, at, token, body)| {
                let number = at
                    .trim_end_matches("/reviews")
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .parse()
                    .unwrap_or_default();
                (
                    number,
                    body["commit_id"].as_str().unwrap_or_default().to_owned(),
                    token.clone(),
                )
            })
            .collect()
    }

    fn state(&self) -> Value {
        let text = std::fs::read_to_string(self.host.machine.path("tenir/onboard/lab.json"))
            .expect("the state");
        serde_json::from_str(&text).expect("JSON")
    }

    /// The state, changed by `change`.
    fn change_state(&self, change: impl FnOnce(&mut Value)) {
        let mut state = self.state();
        change(&mut state);
        std::fs::write(
            self.host.machine.path("tenir/onboard/lab.json"),
            state.to_string(),
        )
        .expect("state");
    }

    /// A command in a new shell: nothing set but the PATH, HOME and Tenir's
    /// folder.
    fn shell(&self, args: &[&str]) -> Output {
        self.host.machine.tenir(args, None)
    }
}

fn both(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[tokio::test]
async fn the_sample_task_is_kept_with_the_two_approvals_alone_and_the_charter_s_change_named() {
    let sample = Sample::new(KeepWrong::default()).await;
    sample.host.machine.script("docker", "exit 1\n");
    let output = sample.run(&["--yes", "--approve", "build,placement"]);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(text.contains("Every step is done."), "{text}");
    for token in [TOKEN, SIGN_IN, "ghr_"] {
        assert!(!text.contains(token), "a token was printed: {text}");
    }
    // The sample agent: the repository's echo, made as its build file says
    // and pushed to the cluster's registry, as the quickstart's step 9.
    assert!(
        sample.host.machine.log("docker").is_empty(),
        "Tenir runs no docker, even where there is one"
    );
    let (manifest, digest, config) = sample.image();
    assert!(
        text.contains(&format!("pushed localhost:5002/lab/echo:1.0@{digest}")),
        "{text}"
    );
    // Made on the cluster: one Job of Tenir's image, which pushes with the
    // push Secret the person made, and holds no service account token.
    let jobs = sample.jobs.ran();
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    let pod = &jobs[0].spec["spec"]["template"]["spec"];
    assert_eq!(pod["containers"][0]["args"][0], "sample-image");
    assert_eq!(
        pod["volumes"][0]["secret"]["secretName"],
        "tenir-registry-push"
    );
    assert_eq!(pod["automountServiceAccountToken"], false);
    assert_eq!(jobs[0].spec["metadata"]["namespace"], "tenir-system");
    let agent = {
        let holds = sample.pushed.holds();
        assert_eq!(holds.manifest("lab/echo", &digest).1, digest);
        let layers = manifest["layers"].as_array().expect("layers");
        assert_eq!(layers.len(), 2, "the base's one and the agent's");
        holds.blobs[layers[1]["digest"].as_str().expect("digest")].clone()
    };
    let archive = sample.host.machine.path("layer.tar.gz");
    std::fs::write(&archive, agent).expect("layer");
    let tar = |args: &[&str]| {
        let output = Command::new("tar").args(args).arg(&archive).output();
        String::from_utf8(output.expect("tar").stdout).expect("UTF-8")
    };
    let listed = tar(&["-tvzf"]);
    assert!(
        listed
            .lines()
            .any(|l| l.starts_with("-rwxr-xr-x") && l.ends_with(" usr/local/bin/agent")),
        "{listed}"
    );
    let file = Command::new("tar")
        .arg("-xzOf")
        .arg(&archive)
        .arg("usr/local/bin/agent")
        .output()
        .expect("tar");
    assert_eq!(
        String::from_utf8(file.stdout).expect("UTF-8"),
        include_str!("../../../fixtures/agents/echo/agent")
    );
    // As the build file says, over alpine's own config.
    assert_eq!(config["architecture"], "arm64");
    assert_eq!(
        config["config"],
        json!({
            "Env": ["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"],
            "WorkingDir": "/",
            "Entrypoint": ["/usr/local/bin/agent"],
            "Labels": {
                "dev.tenir.scenario.says-its-goal": r#"{ goal: "Write the release notes", check: { output: "^The goal was: Write the release notes$" } }"#,
                "dev.tenir.pass": "2 of 2",
            },
        })
    );
    let world = sample.world.lock().expect("the world").pulls.clone();
    // Declared in the person's name with the pushed image, the card's draft
    // committed, and merged: tenir declare and tenir accept, in one run.
    let declared = &world[&2];
    assert_eq!(
        (
            declared.author.as_str(),
            declared.branch.as_str(),
            declared.merged
        ),
        ("alice", "declare/growth/echo", true)
    );
    assert_eq!(
        declared.files["workloads/growth/echo/workload.yaml"],
        echo_complete()
    );
    // Exactly two approvals, each at the head that was read, with the
    // person's own sign-in: the build's and the placement's.
    assert_eq!(
        sample.approvals(),
        [
            (3, sha(0xb1), SIGN_IN.to_owned()),
            (5, sha(0x91), SIGN_IN.to_owned())
        ],
        "{text}"
    );
    assert_eq!(
        world[&3].title,
        "Build the platform on lab: 9 steps of 5 components"
    );
    assert!(world[&4].merged, "the build's end merged alone");
    assert_eq!(world[&5].title, "Place growth/echo on lab");
    // Ops' change of the charter is left waiting, and named once.
    assert!(world[&1].open);
    assert_eq!(
        text.matches("Not approved: #1 \"The charter: a second team\" waits for ops")
            .count(),
        1,
        "{text}"
    );
    let state = sample.state();
    for step in ["sample", "build", "placement", "kept"] {
        assert!(state["done"][step].is_object(), "{step}: {state}");
    }
    let kept = state["done"]["kept"]["note"].as_str().unwrap_or_default();
    assert!(
        kept.starts_with("growth/echo is kept: its scenarios passed"),
        "{kept}"
    );
    assert!(
        kept.contains("left waiting for ops, not onboarding's to approve: #1"),
        "{kept}"
    );
}

#[tokio::test]
async fn the_sample_is_made_for_the_nodes_architecture_not_the_machine_s() {
    let sample = Sample::new(KeepWrong::default()).await;
    sample.nodes(&["amd64", "amd64"]).await;
    let text = both(&sample.run(&["--yes"]));
    assert!(
        text.contains("for linux/amd64, the cluster's nodes"),
        "{text}"
    );
    assert_eq!(sample.image().2["architecture"], "amd64");
}

#[tokio::test]
async fn no_sample_is_made_when_the_nodes_name_no_single_architecture_the_base_has() {
    for (nodes, said) in [
        (&["arm64", "amd64"][..], "2 architectures, amd64 and arm64"),
        (&[][..], "report no architecture"),
        (&[""][..], "report no architecture"),
        (
            &["loong64"][..],
            "has no image for linux/loong64, the architecture of the cluster's nodes; it has linux/amd64, linux/arm, linux/arm64, linux/386, linux/ppc64le, linux/riscv64, linux/s390x: onboard a cluster whose nodes are of one of those",
        ),
    ] {
        let sample = Sample::new(KeepWrong::default()).await;
        sample.nodes(nodes).await;
        let output = sample.run(&["--yes"]);
        let text = both(&output);
        assert_ne!(output.status.code(), Some(0), "{text}");
        assert!(text.contains(said), "{text}");
        assert_eq!(sample.pushed.writes().await, Vec::<String>::new(), "{text}");
        assert!(sample.state()["done"]["sample"].is_null());
    }
}

#[tokio::test]
async fn a_base_image_that_is_not_its_digest_is_refused_before_a_push() {
    let sample = Sample::new(KeepWrong::default()).await;
    for (_, bytes) in sample.hub.holds().manifests.values_mut() {
        bytes.push(b' ');
    }
    let output = sample.run(&["--yes"]);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(
        text.contains("making the sample agent's image") && text.contains("alpine:3.22@sha256:"),
        "{text}"
    );
    assert_eq!(sample.pushed.writes().await, Vec::<String>::new());
    assert!(sample.state()["done"]["sample"].is_null());
}

#[tokio::test]
async fn yes_gives_neither_approval_and_each_is_asked_once_its_pull_request_is_there() {
    let sample = Sample::new(KeepWrong::default()).await;
    let output = sample.run(&["--yes"]);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(2), "{text}");
    assert!(
        text.contains("The keeper opened the platform's first build, #3 \"Build the platform on lab: 9 steps of 5 components\": https://github.com/alice/tenir-record/pull/3"),
        "{text}"
    );
    assert!(
        text.contains("One approval from you, as ops, covers what in it waits for ops: 2 changes: component lab/agent-substrate installed at v1.0.1 [platform-install, undo revert]; component lab/ax installed at 28c414720e32 [platform-install, undo revert]."),
        "{text}"
    );
    assert!(
        text.contains("It asks first: Approve #3 \"Build the platform on lab: 9 steps of 5 components\" in your name, as ops? Run tenir onboard --approve build once you agree, or approve it on GitHub yourself"),
        "{text}"
    );
    assert!(sample.approvals().is_empty(), "{:?}", sample.approvals());
    // The build's approval alone takes the run to the placement, which asks.
    let output = sample.run(&["--approve", "build"]);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(2), "{text}");
    assert!(
        text.contains("The keeper opened the placement of growth/echo, #5 \"Place growth/echo on lab\": https://github.com/alice/tenir-record/pull/5"),
        "{text}"
    );
    assert!(
        text.contains("Run tenir onboard --approve placement once you agree"),
        "{text}"
    );
    assert_eq!(sample.approvals(), [(3, sha(0xb1), SIGN_IN.to_owned())]);
    let state = sample.state();
    assert!(
        state["done"]["build"].is_object() && state["done"]["placement"].is_null(),
        "{state}"
    );
}

#[tokio::test]
async fn the_undo_of_a_failed_build_is_shown_and_never_approved_beforehand() {
    let sample = Sample::new(KeepWrong {
        from: From::Undoing,
        ..KeepWrong::default()
    })
    .await;
    let output = sample.run(&["--yes", "--approve", "build,placement"]);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(2), "{text}");
    assert!(
        text.contains("A step of the platform's first build failed, and the keeper undoes the build in #3 \"Build the platform on lab: the ax-server step failed its checks\": https://github.com/alice/tenir-record/pull/3 The server step of ax 28c414720e32 failed its checks: ax-server is not ready after 30 minutes"),
        "{text}"
    );
    assert!(
        text.contains("It is asked at a prompt alone: Approve #3 \"Build the platform on lab: the ax-server step failed its checks\" in your name, as ops? Run tenir onboard in a terminal, or approve it on GitHub yourself"),
        "{text}"
    );
    assert!(sample.approvals().is_empty(), "{:?}", sample.approvals());
}

#[tokio::test]
async fn a_build_that_changes_a_file_outside_the_platform_is_not_approved() {
    let sample = Sample::new(KeepWrong {
        outside: true,
        ..KeepWrong::default()
    })
    .await;
    let output = sample.run(&["--yes", "--approve", "build,placement"]);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(2), "{text}");
    assert!(
        text.contains("#3 \"Build the platform on lab: 9 steps of 5 components\" waits for ops, and it changes files outside platform/lab/ and changelog/lab/, so onboarding does not approve it: charter/lab.yaml."),
        "{text}"
    );
    assert!(sample.approvals().is_empty(), "{:?}", sample.approvals());
}

/// A GitHub token of a shape the secret filter knows, planted.
const PLANTED_TOKEN: &str = "ghp_PlantedTokenThatMustNeverBePrinted12";
/// A GitHub app's client secret: 40 hex digits, a shape no rule tells from
/// a commit.
const PLANTED_CLIENT_SECRET: &str = "4f1e2d3c4b5a69788796a5b4c3d2e1f0a9b8c7d6";

/// A key, a token and a client secret: the key and the client secret are
/// the gate's app's, in the files onboarding keeps beside its state, and
/// the token is one onboarding never held.
struct ThreeSecrets {
    key_line: String,
}

impl ThreeSecrets {
    fn plant(sample: &Sample) -> Self {
        let key = test_key();
        let key_line = key.lines().nth(1).expect("a line of the key").to_owned();
        let keys = sample.host.machine.path("tenir/onboard/lab");
        let key_file = keys.join("tenir-verify-alice.private-key.pem");
        let secret_file = keys.join("tenir-verify-alice.client-secret");
        for (file, text) in [
            (&key_file, key),
            (&secret_file, format!("{PLANTED_CLIENT_SECRET}\n")),
        ] {
            std::fs::write(file, text).expect("a secret's file");
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        }
        sample.change_state(|state| {
            state["apps"]["verify"]["keyFile"] = json!(key_file);
            state["apps"]["verify"]["clientSecretFile"] = json!(secret_file);
        });
        Self { key_line }
    }

    /// The three, as text that GitHub's answers carry.
    fn words(&self) -> String {
        format!("{} {PLANTED_TOKEN} {PLANTED_CLIENT_SECRET}", self.key_line)
    }

    /// `printed` holds none of the three.
    fn none_in(&self, printed: &str) {
        for value in [self.key_line.as_str(), PLANTED_TOKEN, PLANTED_CLIENT_SECRET] {
            assert!(!printed.contains(value), "{value} is printed: {printed}");
        }
    }

    /// `printed` shows each of the three redacted, and none of them.
    fn hidden_in(&self, printed: &str) {
        self.none_in(printed);
        for marker in [
            "[REDACTED_SECRET:private-key]",
            "[REDACTED_SECRET:github-pat:",
            "[REDACTED_SECRET:client-secret]",
        ] {
            assert!(
                printed.contains(marker),
                "{marker} is not printed: {printed}"
            );
        }
    }
}

#[tokio::test]
async fn nothing_a_run_to_kept_prints_holds_a_key_a_token_or_a_client_secret() {
    for json in [false, true] {
        let sample = Sample::new(KeepWrong::default()).await;
        let planted = ThreeSecrets::plant(&sample);
        // Ops' change of the charter, which the run names, titled with them.
        sample
            .world
            .lock()
            .expect("the world")
            .pulls
            .get_mut(&1)
            .expect("ops' change")
            .title = format!("The charter: a second team {}", planted.words());
        let mut flags = vec!["--yes", "--approve", "build,placement"];
        if json {
            flags.push("--json");
        }
        let output = sample.run(&flags);
        let printed = both(&output);
        assert_eq!(output.status.code(), Some(0), "{printed}");
        assert!(printed.contains("Every step is done.") || json, "{printed}");
        assert!(
            printed.contains("The charter: a second team"),
            "the title is printed: {printed}"
        );
        planted.hidden_in(&printed);
        if json {
            let ran: Value = serde_json::from_slice(&output.stdout).expect("the JSON");
            planted.none_in(&ran.to_string());
        }
    }
}

#[tokio::test]
async fn nothing_a_run_that_waits_prints_in_json_holds_a_key_a_token_or_a_client_secret() {
    let sample = Sample::new(KeepWrong::default()).await;
    let planted = ThreeSecrets::plant(&sample);
    // Tenir's build pull request, titled with them: without --approve, the
    // run stops at it and says why in its JSON, which quotes the title.
    sample.world.lock().expect("the world").build_title = format!(
        "Build the platform on lab: 9 steps of 5 components {}",
        planted.words()
    );
    let output = sample.run(&["--yes", "--json"]);
    assert_eq!(output.status.code(), Some(2), "{}", both(&output));
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    let ran: Value = serde_json::from_str(&printed).expect("the JSON");
    assert_eq!(ran["stopped"]["step"], "build", "{ran:#}");
    assert!(
        ran["stopped"]["why"]
            .as_str()
            .is_some_and(|why| why.contains("Build the platform on lab: 9 steps of 5 components")),
        "the title is in the JSON: {ran:#}"
    );
    planted.hidden_in(&printed);
    planted.none_in(&both(&output));
}

#[tokio::test]
async fn no_error_a_run_prints_holds_a_key_a_token_or_a_client_secret() {
    // The keeper's reason for a failed proof, as the record words it.
    let sample = Sample::new(KeepWrong {
        from: From::ProofFailed,
        ..KeepWrong::default()
    })
    .await;
    let planted = ThreeSecrets::plant(&sample);
    {
        let mut world = sample.world.lock().expect("the world");
        let at = format!("changelog/lab/prove-growth-echo-{}.yaml", "f".repeat(12));
        let entry = world.main.get_mut(&at).expect("the proof");
        *entry = entry.replace(
            "0 of 2 runs passed, 2 needed",
            &format!("0 of 2 runs passed, 2 needed, {}", planted.words()),
        );
    }
    let output = sample.run(&["--yes", "--approve", "build,placement", "--json"]);
    let printed = both(&output);
    assert_eq!(output.status.code(), Some(1), "{printed}");
    assert!(printed.contains("its scenarios failed at"), "{printed}");
    planted.hidden_in(&printed);
}

#[tokio::test]
async fn a_failed_proof_ends_the_run_with_the_keeper_s_reason() {
    let sample = Sample::new(KeepWrong {
        from: From::ProofFailed,
        ..KeepWrong::default()
    })
    .await;
    let output = sample.run(&["--yes", "--approve", "build,placement"]);
    let text = both(&output);
    // A step that fails exits with 1, as a failure.
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(
        text.contains("growth/echo is not kept: its scenarios failed at"),
        "{text}"
    );
    assert!(sample.approvals().is_empty(), "{:?}", sample.approvals());
    let state = sample.state();
    assert!(
        state["done"]["placement"].is_object() && state["done"]["kept"].is_null(),
        "{state}"
    );
}

#[test]
fn the_stand_in_s_record_reads_as_the_keeper_reads_it() {
    use tenir_keeper::state::{WorkloadState, workload_views};
    let lab = tenir_record::Name::new("lab").expect("a name");
    let read = |phase: &[(&str, String)]| {
        let files = phase
            .iter()
            .map(|(path, text)| ((*path).to_owned(), text.clone().into_bytes()))
            .collect();
        let (record, errors) = tenir_record::Snapshot::from_files(files);
        assert!(errors.is_empty(), "{errors:#?}");
        record
    };
    let done = build_done();
    let proof = format!("changelog/lab/prove-growth-echo-{}.yaml", "f".repeat(12));
    let base = [
        ("charter/lab.yaml", lab_charter()),
        ("workloads/growth/echo/workload.yaml", echo_complete()),
        (
            "workloads/growth/echo/scenarios/says-its-goal/scenario.yaml",
            ECHO_SCENARIO.to_owned(),
        ),
    ];
    let undone = read(&[
        base[0].clone(),
        base[1].clone(),
        base[2].clone(),
        ("changelog/lab/build-lab-0-6-2.yaml", build_undone()),
        (
            "decisions/build-lab-0-6-2-ax-server-check.yaml",
            UNDO_DECISION.to_owned(),
        ),
    ]);
    assert!(
        undone
            .decisions
            .values()
            .all(tenir_record::Decision::is_open)
    );
    let building = read(&[
        base[0].clone(),
        base[1].clone(),
        base[2].clone(),
        ("platform/lab/platform.yaml", BUILDING.to_owned()),
        ("changelog/lab/build-lab-0-6-2.yaml", BUILD_ENTRY.to_owned()),
    ]);
    assert!(building.platforms[&lab].build.is_some());
    for (outcome, state) in [
        ("done", WorkloadState::Kept),
        ("failed", WorkloadState::Unmet),
    ] {
        let record = read(&[
            base[0].clone(),
            base[1].clone(),
            base[2].clone(),
            ("platform/lab/platform.yaml", echo_placed()),
            ("changelog/lab/build-lab-0-6-2.yaml", done.clone()),
            (proof.as_str(), echo_proof(outcome)),
        ]);
        let views = workload_views(&record, &lab, &[], &[]);
        let echo = views
            .iter()
            .find(|v| v.workload == "growth/echo")
            .expect("echo");
        assert_eq!(echo.state, state, "{echo:?}");
    }
}

#[tokio::test]
async fn once_the_undo_has_merged_the_run_stops_at_its_decision() {
    let sample = Sample::new(KeepWrong {
        from: From::Undone,
        ..KeepWrong::default()
    })
    .await;
    let output = sample.run(&["--yes", "--approve", "build,placement"]);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(2), "{text}");
    assert!(
        text.contains("the platform's first build build-lab-0-6-2 is undone, and its decision build-lab-0-6-2-ax-server-check asks you, as ops: The server step of ax 28c414720e32 failed its checks in the platform's first build, which is undone whole. Answer it with tenir decide build-lab-0-6-2-ax-server-check <option> --cluster lab, one of: retry, Build the platform again whole.; leave, Leave ax out of the next build."),
        "{text}"
    );
    assert!(sample.approvals().is_empty(), "{:?}", sample.approvals());
}

/// While the build waits for something that waiting does not cure, the run
/// says what, in the keeper's words, before any time is up.
#[tokio::test]
async fn a_build_that_needs_the_person_says_so_while_it_waits() {
    let sample = Sample::new(KeepWrong {
        from: From::Building,
        ..KeepWrong::default()
    })
    .await;
    let keeper = MockServer::start().await;
    let world = sample.world.clone();
    Mock::given(method("GET"))
        .and(path("/status"))
        .respond_with(move |_: &wiremock::Request| {
            // The build is undone by the time onboarding reads the record next.
            world.lock().expect("the world").undone();
            ResponseTemplate::new(200).set_body_json(json!({
                "cluster": "lab", "version": "0.9.1", "ticks": 3, "at": "2026-12-22T17:40:00Z",
                "last": { "status": "applying", "revision": "c0ffee", "why": "it waits" },
                "buildWaits": {
                    "step": "agent-substrate-install",
                    "about": "volume claim ate-system/data-postgres-0 was refused",
                    "why": "volume claim ate-system/data-postgres-0 asks for 500Gi, and was refused. The cluster says: `Quota 'SSD_TOTAL_GB' exceeded`",
                    "toDo": "Have the quota raised: the cluster tries again by itself, and the build goes on",
                    "cure": "someone",
                    "until": "2026-12-22T18:04:11Z",
                },
            }))
        })
        .mount(&keeper)
        .await;
    sample.change_state(|state| state["keeper"] = json!(keeper.uri()));
    let output = sample.run(&["--yes", "--approve", "build,placement"]);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(2), "{text}");
    let line = "The build needs you, at its step agent-substrate-install: volume claim ate-system/data-postgres-0 asks for 500Gi, and was refused. The cluster says: `Quota 'SSD_TOTAL_GB' exceeded`. Have the quota raised: the cluster tries again by itself, and the build goes on. Waiting alone does not cure it: at 18:04 UTC Tenir undoes the build and asks ops what to do.";
    assert_eq!(text.matches(line).count(), 1, "{text}");
}

// The context beside the sign-in: what onboarding keeps so that the other
// commands need no variable.

/// A keeper that answers `/status` for the cluster lab.
async fn keeper_of_lab() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "cluster": "lab", "version": "0.6.2", "ticks": 3, "at": "2026-11-28T23:00:00Z",
        })))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn after_onboarding_whoami_status_and_accept_need_no_variable_in_a_new_shell() {
    let keeper = keeper_of_lab().await;
    let sample = Sample::new(KeepWrong {
        from: From::Declared,
        ..KeepWrong::default()
    })
    .await;
    // Done up to the install, which keeps the keeper's address.
    sample.change_state(|state| {
        state["done"]
            .as_object_mut()
            .expect("done")
            .remove("context");
        state["keeper"] = json!(keeper.uri());
    });
    let output = sample.run(&["--stop-after", "context"]);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(
        text.contains("Anyone else on the record signs in with tenir login once Enable Device Flow is ticked for tenir-alice on https://github.com/settings/apps/tenir-alice."),
        "{text}"
    );
    let path = sample.host.machine.path("tenir/context.json");
    assert_eq!(mode(&path), 0o600);
    let kept = std::fs::read_to_string(&path).expect("the context");
    assert!(
        !kept.contains(CLIENT_SECRET) && !kept.contains("ghu_"),
        "{kept}"
    );
    let context: Value = serde_json::from_str(&kept).expect("JSON");
    let secret_file = sample
        .host
        .machine
        .path("tenir/onboard/lab/tenir-alice.client-secret");
    assert_eq!(
        context,
        json!({
            "cluster": "lab",
            "record": "alice/tenir-record",
            "clientId": "Iv23liTenir",
            "clientSecretFile": secret_file.display().to_string(),
            "verifyApp": VERIFY_APP,
            "keeper": keeper.uri(),
        })
    );
    // A new shell, with no variable set.
    let whoami = sample.shell(&["whoami"]);
    assert!(
        String::from_utf8_lossy(&whoami.stdout).starts_with("Signed in as alice.\n"),
        "{}",
        both(&whoami)
    );
    let status = sample.shell(&["status"]);
    assert!(status.status.success(), "{}", both(&status));
    assert!(
        String::from_utf8_lossy(&status.stdout).starts_with("lab: Tenir 0.6.2"),
        "{}",
        both(&status)
    );
    let accept = sample.shell(&["accept", "growth/echo", "--api", &sample.api]);
    let text = both(&accept);
    assert_eq!(accept.status.code(), Some(0), "{text}");
    assert!(
        text.contains("growth/echo is accepted: pull request #2 merged"),
        "{text}"
    );
    // The record and the gate's app came from the context, and the calls
    // were made with the person's own sign-in.
    let world = sample.world.lock().expect("the world");
    assert!(world.pulls[&2].merged);
    let checks: Vec<&(String, String, String, Value)> = world
        .seen
        .iter()
        .filter(|(_, at, _, _)| at.contains("/check-runs"))
        .collect();
    assert!(!checks.is_empty());
    for (_, at, token, _) in &checks {
        assert!(
            at.starts_with(RECORD) && at.contains(&format!("app_id={VERIFY_APP}")),
            "{at}"
        );
        assert_eq!(token, SIGN_IN);
    }
}

/// A second cluster onboarded beside a first one leaves the commands where
/// they were, says so, and gives the line that moves them and the one that
/// goes back.
#[tokio::test]
async fn a_second_cluster_leaves_the_commands_on_the_first_and_says_so() {
    let keeper = keeper_of_lab().await;
    let sample = Sample::new(KeepWrong {
        from: From::Declared,
        ..KeepWrong::default()
    })
    .await;
    sample.change_state(|state| {
        state["done"]
            .as_object_mut()
            .expect("done")
            .remove("context");
        state["keeper"] = json!(keeper.uri());
    });
    let first = json!({
        "cluster": "home", "record": "alice/home-record", "clientId": "Iv23liHome",
        "keeper": "http://127.0.0.1:9",
    });
    let machine = &sample.host.machine;
    std::fs::write(machine.path("tenir/context.json"), first.to_string()).expect("context");
    let output = sample.run(&["--stop-after", "context"]);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    for line in [
        "A command that names no cluster still goes to home. For lab, name it: tenir status --cluster lab.",
        "To make lab that one: tenir use lab. To go back: tenir use home.",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
    let kept = || -> Value {
        let text = std::fs::read_to_string(machine.path("tenir/context.json")).expect("context");
        serde_json::from_str(&text).expect("JSON")
    };
    assert_eq!(kept(), first, "untouched");
    let status = sample.shell(&["status", "--cluster", "lab"]);
    assert!(
        stdout(&status).starts_with("lab: Tenir"),
        "{}",
        both(&status)
    );

    // Each has its own sign-in, through its own app.
    let moved = sample.shell(&["use", "lab"]);
    assert_eq!(
        stdout(&moved),
        "A command that names no cluster goes to lab now, with the record alice/tenir-record.\nTo go back: tenir use home\n"
    );
    assert_eq!(kept()["record"], "alice/tenir-record");
    let whoami = sample.shell(&["whoami"]);
    assert!(
        stdout(&whoami).starts_with("Signed in as alice.\n"),
        "{}",
        both(&whoami)
    );
    let back = sample.shell(&["use", "home"]);
    assert_eq!(back.status.code(), Some(0), "{}", both(&back));
    assert_eq!(kept(), first, "as it was");
}

/// A cluster that Tenir was taken off gets it back only by its name, on a
/// machine that has onboarded another: 0.9.0's `down` left no word of it but
/// the steps undone.
#[test]
fn a_run_that_names_no_cluster_puts_tenir_back_on_none() {
    let machine = Machine::new();
    std::fs::create_dir_all(machine.path("tenir/onboard")).expect("folder");
    let state = |cluster: &str, done: &[&str], more: Value| {
        let done: serde_json::Map<String, Value> = done
            .iter()
            .map(|step| ((*step).to_owned(), json!({ "at": "2026-11-28T00:00:00Z" })))
            .collect();
        let mut state = json!({
            "version": 1, "cluster": cluster, "done": done,
            "chosen": { "owner": "alice", "context": format!("kind-{cluster}") },
        });
        let more = more.as_object().expect("an object").clone();
        state.as_object_mut().expect("an object").extend(more);
        let file = machine.path(&format!("tenir/onboard/{cluster}.json"));
        std::fs::write(file, state.to_string()).expect("state");
    };
    let before = ["record", "tenir-install"];
    let whole = [
        &before[..],
        &["images", "gate", "install", "context", "kept"],
    ]
    .concat();
    let off = [&before[..], &["gate", "sample", "build", "placement"]].concat();
    let picked = || stdout(&machine.tenir(&["onboard", "status"], None));

    state("lab", &whole, json!({}));
    state("prod", &off, json!({}));
    assert!(picked().starts_with("Onboarding lab:"), "{}", picked());
    // Neither is it once it is the current one.
    let context = json!({ "cluster": "prod", "record": "alice/prod" });
    std::fs::write(machine.path("tenir/context.json"), context.to_string()).expect("context");
    assert!(picked().starts_with("Onboarding lab:"), "{}", picked());

    // One that has not come so far goes on, as one whose images are there.
    let paused = [&before[..], &["images", "gate"]].concat();
    state("staging", &paused, json!({}));
    assert!(picked().starts_with("Onboarding staging:"), "{}", picked());
    std::fs::remove_file(machine.path("tenir/onboard/staging.json")).expect("removed");

    // Taken off both, by this release and by the one before.
    state("lab", &off, json!({ "takenOff": "2026-12-24T18:00:00Z" }));
    let output = machine.tenir(&["onboard", "--yes"], None);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(text.contains("nothing was changed"), "{text}");
    assert!(text.contains("tenir onboard --cluster prod"), "{text}");
}

#[tokio::test]
async fn status_says_in_one_line_that_the_keeper_s_address_is_missing_until_it_is_kept() {
    let keeper = keeper_of_lab().await;
    let sample = Sample::new(KeepWrong {
        from: From::Declared,
        ..KeepWrong::default()
    })
    .await;
    sample.change_state(|state| {
        state["done"]
            .as_object_mut()
            .expect("done")
            .remove("context");
    });
    let output = sample.run(&["--stop-after", "context"]);
    assert_eq!(output.status.code(), Some(0), "{}", both(&output));
    let note = sample.state()["done"]["context"]["note"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(
        note.ends_with("no keeper's address yet, since Tenir is not installed"),
        "{note}"
    );
    let status = sample.shell(&["status"]);
    assert_eq!(
        String::from_utf8_lossy(&status.stderr),
        "tenir: Tenir is not installed on lab yet, so its keeper's address is not known: tenir onboard --cluster lab goes on with it, or give --keeper or TENIR_KEEPER\n"
    );
    assert!(!status.status.success());
    // A flag still comes first.
    let status = sample.shell(&["status", "--keeper", &keeper.uri()]);
    assert!(status.status.success(), "{}", both(&status));
}

#[tokio::test]
async fn an_expired_sign_in_is_renewed_with_the_app_s_client_secret_read_from_its_file() {
    use wiremock::matchers::body_string_contains;
    let github = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains(
            "refresh_token=ghr_RefreshNeverToBePrinted000000000000000",
        ))
        .and(body_string_contains(format!(
            "client_secret={CLIENT_SECRET}"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "ghu_RenewedNeverToBePrinted0000000000000", "expires_in": 28_800,
            "refresh_token": "ghr_RenewedRefreshNeverToBePrinted0000000000",
        })))
        .up_to_n_times(1)
        .mount(&github)
        .await;
    let machine = Machine::new();
    let secret = machine.path("tenir/tenir-alice.client-secret");
    std::fs::write(&secret, format!("{CLIENT_SECRET}\n")).expect("secret");
    let sign_in = |client: &str| {
        json!({
            "login": "alice", "clientId": client, "github": github.uri(), "token": SIGN_IN,
            "refreshToken": "ghr_RefreshNeverToBePrinted000000000000000", "expiresAt": 1,
        })
        .to_string()
    };
    std::fs::write(machine.path("tenir/login.json"), sign_in("Iv23liTenir")).expect("sign-in");
    std::fs::write(
        machine.path("tenir/context.json"),
        json!({ "clientId": "Iv23liTenir", "clientSecretFile": secret.display().to_string() })
            .to_string(),
    )
    .expect("context");
    let whoami = machine.tenir(&["whoami"], None);
    let text = both(&whoami);
    assert!(
        String::from_utf8_lossy(&whoami.stdout).starts_with("Signed in as alice.\n"),
        "{text}"
    );
    for secret in [CLIENT_SECRET, "ghu_", "ghr_"] {
        assert!(!text.contains(secret), "{text}");
    }
    let kept: Value = serde_json::from_str(
        &std::fs::read_to_string(machine.path("tenir/login.json")).expect("the sign-in"),
    )
    .expect("JSON");
    assert_eq!(kept["token"], "ghu_RenewedNeverToBePrinted0000000000000");
    assert_eq!(
        kept["refreshToken"],
        "ghr_RenewedRefreshNeverToBePrinted0000000000"
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after 1970")
        .as_secs();
    assert!(
        kept["expiresAt"]
            .as_u64()
            .is_some_and(|at| at > now + 28_000),
        "the renewed token's expiry"
    );
    assert_eq!(mode(&machine.path("tenir/login.json")), 0o600);
    // A sign-in made with another app's Client ID gets no secret: GitHub
    // refuses its renewal here, and only GitHub's words are told.
    std::fs::write(machine.path("tenir/login.json"), sign_in("Iv23liAnother")).expect("sign-in");
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "error": "incorrect_client_credentials",
            "error_description": "The client_id and/or client_secret passed are incorrect.",
        })))
        .mount(&github)
        .await;
    let whoami = machine.tenir(&["whoami"], None);
    assert_eq!(
        String::from_utf8_lossy(&whoami.stderr),
        "tenir: the sign-in ended and could not be renewed (GitHub said: The client_id and/or client_secret passed are incorrect.); run tenir login, or the onboard step tenir-install\n"
    );
    let forms: Vec<String> = github
        .received_requests()
        .await
        .expect("recorded")
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .collect();
    assert_eq!(forms.len(), 2, "{forms:?}");
    assert!(
        forms[0].contains("client_secret=") && !forms[1].contains("client_secret="),
        "{forms:?}"
    );
}

/// A sign-in that has ended, kept in a machine's `login.json`.
fn ended_sign_in(machine: &Machine, github: &MockServer, refresh: bool) {
    let mut sign_in = json!({
        "login": "alice", "clientId": "Iv23liTenir", "github": github.uri(), "token": SIGN_IN,
        "expiresAt": 1,
    });
    if refresh {
        sign_in["refreshToken"] = json!("ghr_RefreshNeverToBePrinted000000000000000");
    }
    std::fs::write(machine.path("tenir/login.json"), sign_in.to_string()).expect("sign-in");
}

async fn renewing_stand_in() -> MockServer {
    let github = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "ghu_RenewedNeverToBePrinted0000000000000", "expires_in": 28_800,
            "refresh_token": "ghr_RenewedRefreshNeverToBePrinted0000000000",
        })))
        .mount(&github)
        .await;
    github
}

#[tokio::test]
async fn an_ended_sign_in_is_renewed_once_and_two_commands_after_each_other_do_not_renew_twice() {
    let github = renewing_stand_in().await;
    let machine = Machine::new();
    ended_sign_in(&machine, &github, true);
    for _ in 0..2 {
        let whoami = machine.tenir(&["whoami"], None);
        assert!(
            String::from_utf8_lossy(&whoami.stdout).starts_with("Signed in as alice.\n"),
            "{}",
            both(&whoami)
        );
    }
    let renewals = github.received_requests().await.expect("recorded").len();
    assert_eq!(renewals, 1, "a refresh token works once");
    // The new one is kept whole, readable by the person alone, and no
    // half-written file is left beside it.
    let kept: Value = serde_json::from_str(
        &std::fs::read_to_string(machine.path("tenir/login.json")).expect("the sign-in"),
    )
    .expect("JSON");
    assert_eq!(
        kept["refreshToken"],
        "ghr_RenewedRefreshNeverToBePrinted0000000000"
    );
    assert_eq!(mode(&machine.path("tenir/login.json")), 0o600);
    let beside: Vec<_> = std::fs::read_dir(machine.path("tenir"))
        .expect("the folder")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".login.json"))
        .collect();
    assert!(beside.is_empty(), "{beside:?}");
}

#[tokio::test]
async fn a_refused_renewal_says_the_sign_in_ended_and_what_to_run_and_never_a_token() {
    let github = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .respond_with(ResponseTemplate::new(401).set_body_string("Bad credentials"))
        .mount(&github)
        .await;
    let machine = Machine::new();
    ended_sign_in(&machine, &github, true);
    let whoami = machine.tenir(&["whoami"], None);
    assert!(!whoami.status.success());
    let text = String::from_utf8_lossy(&whoami.stderr).into_owned();
    assert_eq!(
        text,
        "tenir: the sign-in ended and could not be renewed (GitHub said: answer 401); run tenir login, or the onboard step tenir-install\n"
    );
    assert!(!text.contains("ghu_") && !text.contains("ghr_"), "{text}");
}

fn now_plus(seconds: i64) -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after 1970")
        .as_secs();
    i64::try_from(now).expect("a time") + seconds
}

fn sign_in_ending_at(machine: &Machine, github: &MockServer, token: &str, at: i64) {
    let sign_in = json!({
        "login": "alice", "clientId": "Iv23liTenir", "github": github.uri(), "token": token,
        "refreshToken": "ghr_RefreshNeverToBePrinted000000000000000", "expiresAt": at,
    });
    std::fs::write(machine.path("tenir/login.json"), sign_in.to_string()).expect("sign-in");
}

async fn refusing_stand_in() -> MockServer {
    let github = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .respond_with(ResponseTemplate::new(401).set_body_string("Bad credentials"))
        .mount(&github)
        .await;
    github
}

#[tokio::test]
async fn a_renewal_that_is_refused_before_the_token_ends_goes_on_with_the_token() {
    let github = refusing_stand_in().await;
    let machine = Machine::new();
    sign_in_ending_at(&machine, &github, SIGN_IN, now_plus(600));
    let whoami = machine.tenir(&["whoami"], None);
    assert!(
        String::from_utf8_lossy(&whoami.stdout).starts_with("Signed in as alice.\n"),
        "{}",
        both(&whoami)
    );
    let kept: Value = serde_json::from_str(
        &std::fs::read_to_string(machine.path("tenir/login.json")).expect("the sign-in"),
    )
    .expect("JSON");
    assert_eq!(kept["token"], SIGN_IN);
}

/// Answers the renewal as another tenir that renewed first: its new sign-in
/// is in the file, and GitHub refuses this one's old refresh token.
struct RenewedElsewhere {
    file: std::path::PathBuf,
    sign_in: String,
}

impl wiremock::Respond for RenewedElsewhere {
    fn respond(&self, _: &wiremock::Request) -> ResponseTemplate {
        std::fs::write(&self.file, &self.sign_in).expect("the other tenir's sign-in");
        ResponseTemplate::new(401).set_body_string("Bad credentials")
    }
}

#[tokio::test]
async fn a_refused_renewal_after_another_tenir_renewed_uses_the_sign_in_in_the_file() {
    let github = MockServer::start().await;
    let machine = Machine::new();
    let other = json!({
        "login": "alice", "clientId": "Iv23liTenir", "github": github.uri(),
        "token": "ghu_RenewedElsewhereNeverToBePrinted000000",
        "refreshToken": "ghr_RenewedElsewhereNeverToBePrinted00000", "expiresAt": now_plus(28_000),
    });
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .respond_with(RenewedElsewhere {
            file: machine.path("tenir/login.json"),
            sign_in: other.to_string(),
        })
        .mount(&github)
        .await;
    sign_in_ending_at(&machine, &github, SIGN_IN, 1);
    let whoami = machine.tenir(&["whoami"], None);
    assert!(
        String::from_utf8_lossy(&whoami.stdout).starts_with("Signed in as alice.\n"),
        "{}",
        both(&whoami)
    );
    let kept: Value = serde_json::from_str(
        &std::fs::read_to_string(machine.path("tenir/login.json")).expect("the sign-in"),
    )
    .expect("JSON");
    assert_eq!(kept["token"], "ghu_RenewedElsewhereNeverToBePrinted000000");
}

#[tokio::test]
async fn a_sign_in_without_a_refresh_token_is_used_as_it_is() {
    let github = renewing_stand_in().await;
    let machine = Machine::new();
    ended_sign_in(&machine, &github, false);
    let whoami = machine.tenir(&["whoami"], None);
    assert!(
        String::from_utf8_lossy(&whoami.stdout).starts_with("Signed in as alice.\n"),
        "{}",
        both(&whoami)
    );
    assert!(
        github
            .received_requests()
            .await
            .expect("recorded")
            .is_empty()
    );
}

/// The cluster's registry once the release is in it: it holds every image
/// under the digest it is asked for.
struct Holding;

impl wiremock::Respond for Holding {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let digest = request.url.path().rsplit('/').next().unwrap_or_default();
        ResponseTemplate::new(200)
            .insert_header("Docker-Content-Digest", digest)
            .insert_header("Content-Type", "application/vnd.oci.image.manifest.v1+json")
    }
}

async fn holding_registry() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v2/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    Mock::given(method("HEAD"))
        .and(wiremock::matchers::path_regex(
            r"^/v2/.+/manifests/sha256:[0-9a-f]{64}$",
        ))
        .respond_with(Holding)
        .mount(&server)
        .await;
    // Tenir's own image under the release's tag, where the copy puts it.
    Mock::given(method("HEAD"))
        .and(wiremock::matchers::path_regex(
            r"^/v2/.+/tenir/manifests/[0-9]+\.[0-9]+\.[0-9]+$",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Docker-Content-Digest", tenir_digest().as_str()),
        )
        .mount(&server)
        .await;
    server
}

/// Tenir's own image, as the repository that `--image-repository` names
/// serves it under the release's tag.
const TENIR_MANIFEST: &str = r#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.manifest.v1+json","config":{"mediaType":"application/vnd.oci.image.config.v1+json","digest":"sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a","size":2},"layers":[]}"#;

fn tenir_digest() -> String {
    use sha2::Digest as _;
    let hash = sha2::Sha256::digest(TENIR_MANIFEST.as_bytes());
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// How the repository of Tenir's image answers for it.
#[derive(Clone, Copy)]
enum Source {
    Serves,
}

async fn tenir_source(source: Source) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v2/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    let answer = match source {
        Source::Serves => ResponseTemplate::new(200)
            .insert_header("Docker-Content-Digest", tenir_digest().as_str())
            .set_body_raw(TENIR_MANIFEST, "application/vnd.oci.image.manifest.v1+json"),
    };
    Mock::given(wiremock::matchers::path_regex(
        r"^/v2/tenir-dev/tenir/manifests/[^/]+$",
    ))
    .respond_with(answer)
    .mount(&server)
    .await;
    server
}

/// A machine done up to the gate, whose mirror and repository of Tenir's
/// image are stand-ins on this machine.
struct Images {
    sample: Sample,
    target: MockServer,
    _source: MockServer,
    /// The mirror's registry path.
    at: String,
    /// The repository of Tenir's image.
    repository: String,
}

impl Images {
    async fn new(source: Source) -> Self {
        Self::with_mirror(source, holding_registry().await).await
    }

    async fn with_mirror(source: Source, target: MockServer) -> Self {
        let sample = Sample::new(KeepWrong::default()).await;
        let served = tenir_source(source).await;
        let at = format!("localhost:{}/lab", target.address().port());
        let repository = format!("localhost:{}/tenir-dev/tenir", served.address().port());
        sample.change_state(|state| {
            let done = state["done"].as_object_mut().expect("done");
            for step in ["images", "install", "context"] {
                done.remove(step);
            }
            state["chosen"]["registryNames"] = json!({ "mirror": at });
            state["chosen"]["imageRepository"] = json!(repository);
        });
        Self {
            sample,
            target,
            _source: served,
            at,
            repository,
        }
    }

    fn run(&self) -> Output {
        self.sample.run(&["--json", "--stop-after", "images"])
    }
}

#[tokio::test]
async fn the_step_images_reads_the_mirror_for_every_image_of_the_release_and_pins_tenir_s_own() {
    let images = Images::new(Source::Serves).await;
    let output = images.run();
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{ran:#}");
    let state = images.sample.state();
    let pinned = format!(
        "{}/tenir:{}@{}",
        images.at,
        env!("CARGO_PKG_VERSION"),
        tenir_digest()
    );
    assert_eq!(state["images"]["tenirImage"], pinned.as_str(), "{state:#}");
    assert_eq!(
        state["chosen"]["imageRepository"],
        images.repository.as_str()
    );

    // Every image of the release, by its digest, in the mirror: what
    // `tenir copy-images --list` names, and Tenir's own under its tag.
    let listed = images.sample.host.tenir(&[
        "copy-images",
        "--list",
        "--to",
        &images.at,
        "--image-repository",
        &images.repository,
    ]);
    assert!(listed.status.success(), "{}", both(&listed));
    let list = stdout(&listed);
    let lines: Vec<&str> = list.lines().collect();
    let (tenir_line, others) = lines.split_last().expect("Tenir's own image last");
    let mut looked_up: std::collections::BTreeSet<String> = others
        .iter()
        .map(|line| {
            let to = line.split_whitespace().nth(1).expect("from and to");
            let (_, at) = to.split_once('/').expect("a registry");
            let (name, digest) = at.split_once('@').expect("by digest");
            let name = match name.rsplit_once('/') {
                Some((dir, last)) => format!("{dir}/{}", last.split(':').next().unwrap_or(last)),
                None => name.to_owned(),
            };
            format!("/v2/{name}/manifests/{digest}")
        })
        .collect();
    let tenir_to = tenir_line.split_whitespace().nth(1).expect("from and to");
    let (_, at) = tenir_to.split_once('/').expect("a registry");
    let (name, tag) = at.rsplit_once(':').expect("Tenir's own image by its tag");
    looked_up.insert(format!("/v2/{name}/manifests/{tag}"));
    let requests = images.target.received_requests().await.expect("recorded");
    let asked: std::collections::BTreeSet<String> = requests
        .iter()
        .filter(|r| r.method.as_str() == "HEAD")
        .map(|r| r.url.path().to_owned())
        .collect();
    assert!(looked_up.len() > 1, "{looked_up:?}");
    assert_eq!(asked, looked_up);
    // A mirror anyone may read needs no Job on the cluster.
    assert!(images.sample.jobs.ran().is_empty());
    // Onboarding copies nothing: it only read.
    assert!(
        requests
            .iter()
            .all(|r| matches!(r.method.as_str(), "GET" | "HEAD")),
        "{:?}",
        requests
            .iter()
            .map(|r| format!("{} {}", r.method, r.url.path()))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        state["done"]["images"]["note"],
        format!(
            "all {n} images are in the mirror {}; Tenir's own is {pinned}",
            images.at,
            n = lines.len()
        )
        .as_str(),
        "{state:#}"
    );
}

/// A release before this one tried the gate before the images: a state it
/// saved with the gate done and the images not goes on with the images, and
/// the gate is not tried again.
#[tokio::test]
async fn a_state_saved_after_the_gate_and_before_the_images_goes_on() {
    let images = Images::new(Source::Serves).await;
    let state = images.sample.state();
    assert!(state["done"]["gate"].is_object(), "{state:#}");
    assert!(state["done"].get("images").is_none(), "{state:#}");
    let status = parsed(&images.sample.run(&["status", "--json"]));
    assert_eq!(status["next"]["id"], "images", "{status:#}");
    let output = images.run();
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{ran:#}\n{}", both(&output));
    assert_eq!(ids(&ran["done"]), ["images"], "{ran:#}");
    // The gate stays done: the next step is the install.
    let status = parsed(&images.sample.run(&["status", "--json"]));
    assert_eq!(status["next"]["id"], "install", "{status:#}");
    let world = images.sample.world.lock().expect("the world");
    assert!(
        !world
            .seen
            .iter()
            .any(|(verb, at, _, _)| verb == "POST" && at.ends_with("/pulls")),
        "no test pull request again"
    );
}

/// A mirror that lacks images waits for the person's copy, and onboarding
/// copies none itself.
#[tokio::test]
async fn the_step_images_waits_for_the_person_to_copy_what_the_mirror_lacks() {
    let images = Images::with_mirror(Source::Serves, registry().await).await;
    let output = images.run();
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(2), "{ran:#}");
    assert_eq!(ran["stopped"]["step"], "images", "{ran:#}");
    assert_eq!(ran["stopped"]["reason"], "waits", "{ran:#}");
    let why = ran["stopped"]["why"].as_str().unwrap_or_default();
    assert!(
        why.contains("images this release runs are not in the mirror")
            && why.contains(&format!(
                "`tenir copy-images --to {} --image-repository {}`",
                images.at, images.repository
            )),
        "{why}"
    );
    let requests = images.target.received_requests().await.expect("recorded");
    assert!(
        requests
            .iter()
            .all(|r| matches!(r.method.as_str(), "GET" | "HEAD")),
        "onboarding copied nothing"
    );
    let state = images.sample.state();
    assert!(state["done"].get("images").is_none(), "{state:#}");
    assert!(state.get("images").is_none(), "{state:#}");
}

/// A mirror that asks for a sign-in: it answers only `reader`, and then
/// holds every image of the release, or none.
async fn signed_in_registry(holds: bool) -> MockServer {
    let server = MockServer::start().await;
    let signed = format!("Basic {}", base64_of("reader:token"));
    let signed_in = || wiremock::matchers::header("Authorization", signed.as_str());
    Mock::given(method("GET"))
        .and(path("/v2/"))
        .and(signed_in())
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .with_priority(1)
        .mount(&server)
        .await;
    if holds {
        Mock::given(method("HEAD"))
            .and(wiremock::matchers::path_regex(
                r"^/v2/.+/manifests/sha256:[0-9a-f]{64}$",
            ))
            .and(signed_in())
            .respond_with(Holding)
            .with_priority(1)
            .mount(&server)
            .await;
    } else {
        Mock::given(wiremock::matchers::path_regex(r"^/v2/.+/manifests/.+$"))
            .and(signed_in())
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({
                "errors": [{ "code": "MANIFEST_UNKNOWN", "message": "manifest unknown" }],
            })))
            .with_priority(1)
            .mount(&server)
            .await;
    }
    Mock::given(wiremock::matchers::path_regex(r"^/v2/.*$"))
        .respond_with(
            ResponseTemplate::new(401)
                .insert_header("WWW-Authenticate", r#"Basic realm="stand-in""#)
                .set_body_json(json!({
                    "errors": [{ "code": "UNAUTHORIZED", "message": "authentication required" }],
                })),
        )
        .mount(&server)
        .await;
    server
}

impl Images {
    /// The read Secret named, and holding `reader`'s credentials for the
    /// mirror on the cluster.
    fn read_secret_signs_in(&self) {
        let at = self.at.clone();
        self.sample.change_state(|state| {
            state["chosen"]["registryNames"] =
                json!({ "mirror": at, "read": "tenir-registry-read" });
        });
        let host = self.at.split('/').next().expect("a host").to_owned();
        *self.sample.jobs.1.lock().expect("the Secret") =
            Some(json!({ "auths": { host: { "auth": base64_of("reader:token") } } }).to_string());
    }

    /// Tenir's image in the mirror, pinned by its published digest.
    fn pinned(&self) -> String {
        format!(
            "{}/tenir:{}@{}",
            self.at,
            env!("CARGO_PKG_VERSION"),
            tenir_digest()
        )
    }
}

/// A mirror that asks this machine for a sign-in is read on the cluster, with
/// the read Secret: a Job of Tenir's image, pulled from the mirror and pinned
/// by the digest its release publishes, which the copy keeps.
#[tokio::test]
async fn a_mirror_that_asks_for_a_sign_in_is_read_on_the_cluster_with_the_read_secret() {
    let images = Images::with_mirror(Source::Serves, signed_in_registry(true).await).await;
    images.read_secret_signs_in();
    let output = images.run();
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{ran:#}\n{}", both(&output));
    let state = images.sample.state();
    let pinned = images.pinned();
    assert_eq!(state["images"]["tenirImage"], pinned.as_str(), "{state:#}");
    let note = state["done"]["images"]["note"].as_str().unwrap_or_default();
    assert!(
        note.starts_with("all ")
            && note.ends_with(&format!(
                "images are in the mirror {}, as the cluster reads it with the Secret tenir-registry-read; Tenir's own is {pinned}",
                images.at
            )),
        "{note}"
    );
    let jobs = images.sample.jobs.ran();
    let [job] = &jobs[..] else {
        panic!("one Job: {jobs:?}")
    };
    assert!(job.succeeded, "{}", job.log);
    let pod = &job.spec["spec"]["template"]["spec"];
    assert_eq!(pod["containers"][0]["image"], pinned.as_str());
    assert_eq!(pod["automountServiceAccountToken"], false);
    assert_eq!(
        pod["volumes"][0]["secret"]["secretName"],
        "tenir-registry-read"
    );
    let args: Vec<&str> = pod["containers"][0]["args"]
        .as_array()
        .expect("args")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(args[0], "held-images");
    // Every pack image, by digest; Tenir's own is the Job's image.
    let read: Vec<&&str> = args
        .iter()
        .filter(|a| a.starts_with(&format!("{}/", images.at)))
        .collect();
    assert!(read.len() > 1, "{args:?}");
    assert!(read.iter().all(|a| a.contains("@sha256:")), "{args:?}");
    assert!(!read.iter().any(|a| a.contains("/tenir:")), "{args:?}");
    // This machine held no credential of the mirror's.
    let requests = images.target.received_requests().await.expect("recorded");
    assert!(
        requests
            .iter()
            .all(|r| matches!(r.method.as_str(), "GET" | "HEAD")),
        "onboarding copied nothing"
    );
}

/// The cluster finds the mirror lacking: the step waits for the copy.
#[tokio::test]
async fn a_mirror_that_asks_for_a_sign_in_and_lacks_images_waits_for_the_copy() {
    let images = Images::with_mirror(Source::Serves, signed_in_registry(false).await).await;
    images.read_secret_signs_in();
    let output = images.run();
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(2), "{ran:#}\n{}", both(&output));
    assert_eq!(ran["stopped"]["step"], "images", "{ran:#}");
    assert_eq!(ran["stopped"]["reason"], "waits", "{ran:#}");
    let why = ran["stopped"]["why"].as_str().unwrap_or_default();
    assert!(
        why.contains("images this release runs are not in the mirror")
            && why.contains(&format!(
                "`tenir copy-images --to {} --image-repository {}`",
                images.at, images.repository
            )),
        "{why}"
    );
    let state = images.sample.state();
    assert!(state["done"].get("images").is_none(), "{state:#}");
}

/// A read Secret that cannot read the mirror: the keeper could not either,
/// so the step waits, and names the Secret.
#[tokio::test]
async fn a_read_secret_that_cannot_read_the_mirror_waits() {
    let images = Images::with_mirror(Source::Serves, signed_in_registry(true).await).await;
    let output = images.run();
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(2), "{ran:#}\n{}", both(&output));
    let why = ran["stopped"]["why"].as_str().unwrap_or_default();
    assert!(
        why.starts_with("The Secret tenir-registry-push could not read ")
            && why.contains("give it credentials that may read the mirror"),
        "{why}"
    );
}

/// The cluster cannot pull Tenir's image from the mirror, which an empty
/// mirror does first: the step waits, with kubelet's words and the copy.
#[tokio::test]
async fn a_mirror_the_cluster_cannot_pull_tenir_s_image_from_waits() {
    let images = Images::with_mirror(Source::Serves, signed_in_registry(true).await).await;
    images.read_secret_signs_in();
    *images.sample.jobs.2.lock().expect("the pull") =
        Some("failed to resolve reference: not found".to_owned());
    let output = images.run();
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(2), "{ran:#}\n{}", both(&output));
    let why = ran["stopped"]["why"].as_str().unwrap_or_default();
    assert!(
        why.starts_with(&format!(
            "The cluster could not pull Tenir's own image {} from the mirror {}",
            images.pinned(),
            images.at
        )) && why.contains("ErrImagePull: failed to resolve reference: not found")
            && why.contains("`tenir copy-images --to "),
        "{why}"
    );
    let state = images.sample.state();
    assert!(state["done"].get("images").is_none(), "{state:#}");
}

#[tokio::test]
async fn another_image_repository_is_named_to_the_gate_which_is_set_up_again() {
    let gate = Gate::new(GateWrong::default()).await;
    let output = gate.run();
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    let output = gate.host.tenir(&[
        "onboard",
        "--json",
        "--stop-after",
        "gate",
        "--api",
        &gate.api,
        "--image-repository",
        &format!("{}/", gate.source),
    ]);
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{ran:#}\n{}", both(&output));
    assert_eq!(
        ids(&ran["done"]),
        ["images", "gate"],
        "the images from it are copied, then the gate is tried: {ran:#}"
    );
    let requests = gate.requests().await;
    let variables = bodies(
        &requests,
        "POST",
        "/repos/alice/tenir-record/actions/variables",
    );
    assert_eq!(
        variables,
        [
            json!({ "name": "TENIR_VERIFY_APP_ID", "value": "5957373" }),
            json!({ "name": "TENIR_VERIFY_CLIENT_ID", "value": "Iv23liVerify" }),
            json!({ "name": "TENIR_IMAGE_REPOSITORY", "value": "ghcr.io/tenir-dev/tenir" }),
            json!({ "name": "TENIR_VERIFY_APP_ID", "value": "5957373" }),
            json!({ "name": "TENIR_VERIFY_CLIENT_ID", "value": "Iv23liVerify" }),
            json!({ "name": "TENIR_IMAGE_REPOSITORY", "value": gate.source }),
        ],
        "another image repository sets the gate up again with it"
    );
    let state: Value = serde_json::from_str(
        &std::fs::read_to_string(gate.host.machine.path("tenir/onboard/tenir.json"))
            .expect("the state"),
    )
    .expect("JSON");
    assert_eq!(state["chosen"]["imageRepository"], gate.source.as_str());
}

#[tokio::test]
async fn a_record_that_names_another_image_repository_is_told_tenir_dev_s_when_a_run_uses_it() {
    let gate = Gate::new(GateWrong {
        variables_set: true,
        ..GateWrong::default()
    })
    .await;
    let output = gate.run();
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    let requests = gate.requests().await;
    assert_eq!(
        bodies(
            &requests,
            "PATCH",
            "/repos/alice/tenir-record/actions/variables/TENIR_IMAGE_REPOSITORY",
        ),
        [json!({ "name": "TENIR_IMAGE_REPOSITORY", "value": "ghcr.io/tenir-dev/tenir" })],
        "the record's variable is changed to the repository the cluster's image comes from"
    );
}

/// The writes of the record's variable `TENIR_IMAGE_REPOSITORY` that the
/// stand-in record has seen: method and value.
fn image_variable_writes(sample: &Sample) -> Vec<(String, String)> {
    let world = sample.world.lock().expect("the world");
    world
        .seen
        .iter()
        .filter(|(verb, at, _, body)| {
            at.contains("/actions/variables")
                && body["name"] == "TENIR_IMAGE_REPOSITORY"
                && matches!(verb.as_str(), "POST" | "PATCH")
        })
        .map(|(verb, _, _, body)| {
            (
                verb.clone(),
                body["value"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_gate_that_named_another_image_repository_is_told_the_cluster_s_before_the_images() {
    let images = Images::new(Source::Serves).await;
    // A gate set up before onboarding kept what it named, on a record that
    // names another repository.
    images.sample.change_state(|state| {
        state["gate"] = json!({ "ruleset": 77, "checkedWith": 3 });
    });
    images
        .sample
        .world
        .lock()
        .expect("the world")
        .variables
        .insert(
            "TENIR_IMAGE_REPOSITORY".into(),
            "ghcr.io/tenir-dev/tenir".into(),
        );
    let output = images.run();
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{ran:#}");
    assert_eq!(ids(&ran["done"]), ["images"], "{ran:#}");
    assert_eq!(
        images.sample.world.lock().expect("the world").variables["TENIR_IMAGE_REPOSITORY"],
        images.repository,
        "the gate judges with the image the cluster runs"
    );
    let state = images.sample.state();
    assert_eq!(
        state["gate"],
        json!({ "ruleset": 77, "checkedWith": 3, "imageRepository": images.repository }),
        "{state:#}"
    );
    assert_eq!(
        image_variable_writes(&images.sample).len(),
        2,
        "a POST, then its PATCH"
    );

    // Once the gate was told, a run that copies the images again does not tell it again.
    images.sample.change_state(|state| {
        state["done"]
            .as_object_mut()
            .expect("done")
            .remove("images");
    });
    let output = images.run();
    assert_eq!(output.status.code(), Some(0), "{}", both(&output));
    assert_eq!(
        image_variable_writes(&images.sample).len(),
        2,
        "no write again"
    );
}

#[tokio::test]
async fn the_images_wait_for_the_gate_to_be_told_the_cluster_s_image_repository() {
    let images = Images::new(Source::Serves).await;
    images.sample.change_state(|state| {
        state["gate"] =
            json!({ "ruleset": 77, "checkedWith": 3, "imageRepository": "ghcr.io/acme/tenir" });
    });
    // GitHub refuses to change the record's variable.
    images
        .sample
        .world
        .lock()
        .expect("the world")
        .variables_refused = true;
    let output = images.run();
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("/actions/variables"),
        "{}",
        both(&output)
    );
    let state = images.sample.state();
    assert!(state["done"].get("images").is_none(), "{state:#}");
    assert_eq!(state["gate"]["imageRepository"], "ghcr.io/acme/tenir");
    let requests = images.target.received_requests().await.expect("recorded");
    assert!(
        requests
            .iter()
            .all(|r| r.method.as_str() != "HEAD" || r.url.path().contains("/tenir-probe/")),
        "no image is copied before the gate is told"
    );
}

#[tokio::test]
async fn another_image_repository_is_refused_once_tenir_is_installed_or_when_it_names_an_image() {
    let sample = Sample::new(KeepWrong::default()).await;
    let output = sample.run(&["--image-repository", "ghcr.io/acme/tenir"]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        both(&output).contains(
            "--image-repository ghcr.io/acme/tenir: Tenir is installed on lab with its image from ghcr.io/tenir-dev/tenir"
        ),
        "{}",
        both(&output)
    );
    let output = sample.run(&["--image-repository", "ghcr.io/acme/tenir:0.6.2"]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        both(&output).contains("names an image; give its repository alone"),
        "{}",
        both(&output)
    );
}

/// A kind cluster's API server once Tenir's bootstrap manifests are applied
/// to it: it holds each object applied, server-side, with its definitions
/// established and the keeper's Deployment available.
#[derive(Clone, Default)]
struct Holds {
    objects: std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<String, Value>>>,
}

impl Holds {
    fn at(&self, at: &str) -> Value {
        self.objects
            .lock()
            .expect("the objects")
            .get(at)
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn all(&self) -> Vec<Value> {
        self.objects
            .lock()
            .expect("the objects")
            .values()
            .cloned()
            .collect()
    }
}

/// As the API server gives a value of a Secret.
fn base64(text: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(text)
}

impl wiremock::Respond for Holds {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let at = request.url.path().to_owned();
        let mut objects = self.objects.lock().expect("the objects");
        match request.method.as_str() {
            "PATCH" => {
                let mut body: Value = serde_json::from_slice(&request.body).unwrap_or(json!({}));
                body["metadata"]["resourceVersion"] = json!("1");
                if let Some(text) = body["stringData"].as_object() {
                    let data: serde_json::Map<String, Value> = text
                        .iter()
                        .map(|(k, v)| (k.clone(), json!(base64(v.as_str().unwrap_or_default()))))
                        .collect();
                    body["data"] = data.into();
                }
                objects.insert(at, body.clone());
                ResponseTemplate::new(200).set_body_json(body)
            }
            // A namespace takes what is in it along.
            "DELETE" => {
                let within = format!("{}/", at.trim_start_matches("/api/v1"));
                let found = objects.remove(&at).is_some();
                if at.starts_with("/api/v1/namespaces/") {
                    objects.retain(|path, _| !path.contains(&within));
                }
                ResponseTemplate::new(if found { 200 } else { 404 }).set_body_json(json!({
                    "kind": "Status", "apiVersion": "v1", "metadata": {},
                    "status": if found { "Success" } else { "Failure" },
                    "reason": if found { "" } else { "NotFound" },
                    "code": if found { 200 } else { 404 }, "message": "",
                }))
            }
            "GET" if LISTS.iter().any(|(list, _)| at == *list) => {
                let kind = LISTS
                    .iter()
                    .find(|(list, _)| at == *list)
                    .map(|(_, kind)| *kind)
                    .unwrap_or_default();
                let items: Vec<Value> = objects
                    .values()
                    .filter(|o| o["kind"] == kind)
                    .map(|o| {
                        let mut object = o.clone();
                        object["status"] = json!({ "replicas": 1, "readyReplicas": 1 });
                        object
                    })
                    .collect();
                ResponseTemplate::new(200).set_body_json(json!({
                    "kind": format!("{kind}List"), "apiVersion": "v1", "metadata": {}, "items": items,
                }))
            }
            "GET" => match objects.get(&at) {
                Some(object) => {
                    let mut object = object.clone();
                    if object["kind"] == "CustomResourceDefinition" {
                        object["status"] =
                            json!({ "conditions": [{ "type": "Established", "status": "True" }] });
                    }
                    if object["kind"] == "Deployment" {
                        object["metadata"]["generation"] = json!(1);
                        object["status"] = json!({
                            "observedGeneration": 1, "replicas": 1, "updatedReplicas": 1,
                            "readyReplicas": 1, "availableReplicas": 1,
                        });
                    }
                    ResponseTemplate::new(200).set_body_json(object)
                }
                None => ResponseTemplate::new(404).set_body_json(json!({
                    "kind": "Status", "apiVersion": "v1", "metadata": {},
                    "status": "Failure", "reason": "NotFound", "code": 404, "message": "not found",
                })),
            },
            _ => ResponseTemplate::new(405),
        }
    }
}

/// The lists that `down` reads, with the kind in each.
const LISTS: [(&str, &str); 4] = [
    ("/apis/apps/v1/deployments", "Deployment"),
    ("/apis/apps/v1/statefulsets", "StatefulSet"),
    ("/apis/apps/v1/daemonsets", "DaemonSet"),
    ("/apis/batch/v1/cronjobs", "CronJob"),
];

/// Mounts on `server` the discovery of every kind among `objects`, and
/// `holds` for the objects themselves.
async fn holding_the_install(server: &MockServer, holds: &Holds, objects: &[Value]) {
    let mut kinds: std::collections::BTreeMap<String, Vec<(String, String, bool)>> =
        std::collections::BTreeMap::new();
    for object in objects {
        let version = object["apiVersion"]
            .as_str()
            .expect("apiVersion")
            .to_owned();
        let kind = object["kind"].as_str().expect("kind").to_owned();
        let namespaced = object["metadata"]["namespace"].is_string();
        let listed = kinds.entry(version).or_default();
        if !listed.iter().any(|(_, k, _)| *k == kind) {
            listed.push((format!("{}s", kind.to_lowercase()), kind, namespaced));
        }
    }
    for (version, list) in kinds {
        let at = if version.contains('/') {
            format!("/apis/{version}")
        } else {
            format!("/api/{version}")
        };
        Mock::given(method("GET"))
            .and(path(at.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "kind": "APIResourceList", "apiVersion": "v1", "groupVersion": version,
                "resources": list.iter().map(|(name, kind, namespaced)| json!({
                    "name": name, "singularName": "", "namespaced": namespaced, "kind": kind,
                    "verbs": ["create", "delete", "get", "list", "patch", "update", "watch"],
                })).collect::<Vec<_>>(),
            })))
            .mount(server)
            .await;
    }
    Mock::given(wiremock::matchers::any())
        .respond_with(holds.clone())
        .mount(server)
        .await;
}

#[tokio::test]
async fn the_step_install_applies_tenir_with_the_keeper_s_real_secrets_and_keeps_its_service() {
    let gate = Gate::new(GateWrong::default()).await;
    let output = gate.run();
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    let state_file = gate.host.machine.path("tenir/onboard/tenir.json");
    let mut state: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_file).expect("the state"))
            .expect("JSON");
    let registry = state["chosen"]["registry"]
        .as_str()
        .expect("registry")
        .to_owned();
    let image = format!("{registry}/tenir@sha256:{}", "5".repeat(64));
    // The release's images are in the cluster's registry.
    state["done"]["images"] = json!({ "at": "2026-11-28T00:00:00Z" });
    state["images"] = json!({ "tenirImage": image });
    std::fs::write(&state_file, state.to_string()).expect("state");

    let printed = gate.host.machine.tenir(
        &[
            "install",
            "--cluster",
            "tenir",
            "--repository",
            "https://github.com/alice/tenir-record.git",
            "--image",
            &image,
        ],
        None,
    );
    assert!(printed.status.success(), "{}", both(&printed));
    let objects: Vec<Value> = serde_saphyr::from_multiple(&stdout(&printed)).expect("manifests");
    let objects: Vec<Value> = objects.into_iter().filter(Value::is_object).collect();
    let holds = Holds::default();
    holding_the_install(&gate._cluster, &holds, &objects).await;

    let output = gate.host.tenir(&[
        "onboard",
        "--json",
        "--stop-after",
        "install",
        "--api",
        &gate.api,
    ]);
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{ran:#}\n{}", both(&output));

    // Every object of `tenir install`'s manifests, applied.
    assert_eq!(
        holds.all().len(),
        objects.len(),
        "and no registry credential"
    );
    // The keeper starts on its real credentials: no placeholder is applied.
    let key = std::fs::read_to_string(
        gate.host
            .machine
            .path("tenir/onboard/tenir/tenir-alice.private-key.pem"),
    )
    .expect("Tenir's key");
    let keeper = holds.at("/api/v1/namespaces/tenir-system/secrets/tenir-github-app");
    assert_eq!(
        keeper["stringData"],
        json!({
            "app-id": "5957378", "installation-id": "186604298",
            "private-key.pem": key, "verify-app-id": "5957373",
        })
    );
    let argo_cd = holds.at("/api/v1/namespaces/argocd/secrets/tenir-record-repository");
    assert_eq!(
        argo_cd["stringData"],
        json!({
            "type": "git", "url": "https://github.com/alice/tenir-record.git",
            "githubAppID": "5957378", "githubAppInstallationID": "186604298",
            "githubAppPrivateKey": key,
        })
    );
    assert_eq!(
        argo_cd["metadata"]["labels"]["argocd.argoproj.io/secret-type"],
        "repository"
    );
    // Tenir writes no registry credential: the keeper reads with the push
    // Secret the person made, as the charter's registry names it.
    let all = serde_json::to_string(&holds.all()).expect("JSON");
    assert!(
        !all.contains("kubernetes.io/dockerconfigjson"),
        "a registry Secret was written"
    );
    let keeper_pod = &holds.at("/apis/apps/v1/namespaces/tenir-system/deployments/tenir-keeper")["spec"]
        ["template"]["spec"];
    assert!(
        keeper_pod["volumes"]
            .as_array()
            .expect("volumes")
            .iter()
            .any(|v| v["secret"]["secretName"] == "tenir-registry-push"),
        "{keeper_pod:#}"
    );
    assert!(!all.contains("REPLACE-ME"), "a placeholder was applied");
    // The keeper runs Tenir's own image from the cluster's registry.
    let deployment = holds.at("/apis/apps/v1/namespaces/tenir-system/deployments/tenir-keeper");
    assert_eq!(
        deployment["spec"]["template"]["spec"]["containers"][0]["image"],
        image.as_str()
    );
    // And the step waited for it: the keeper's Deployment is read after it
    // is applied, since the apply reads each object before it applies it.
    let requests = gate._cluster.received_requests().await.expect("recorded");
    let at = "/apis/apps/v1/namespaces/tenir-system/deployments/tenir-keeper";
    let applied = requests
        .iter()
        .position(|r| r.method.as_str() == "PATCH" && r.url.path() == at)
        .expect("the keeper's Deployment applied");
    assert!(
        requests[applied..]
            .iter()
            .any(|r| r.method.as_str() == "GET" && r.url.path() == at),
        "the keeper's readiness was read after it was applied"
    );

    // Where the keeper answers, for a new shell: its Service.
    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_file).expect("the state"))
            .expect("JSON");
    assert!(state["done"].get("install").is_some(), "{state:#}");
    assert_eq!(
        state["keeper"],
        json!({ "context": CONTEXT, "namespace": "tenir-system", "service": "tenir-keeper", "port": 8080 })
    );
    // The key is in no output and not in the state.
    let pem_line = key.lines().nth(1).expect("a line of the key");
    for (what, text) in [
        ("the output", both(&output)),
        ("the state", state.to_string()),
    ] {
        assert!(!text.contains(pem_line), "the key in {what}");
    }
}

/// The whole circle on one cluster: installed, down, installed again, down.
/// Every object of the bootstrap is removed or is Argo CD's own, the key of
/// Tenir's GitHub App included: one that is added to the bootstrap and not to
/// the removal fails here.
#[tokio::test]
async fn tenir_is_installed_taken_off_and_installed_again() {
    let gate = Gate::new(GateWrong::default()).await;
    let output = gate.run();
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    let state_file = gate.host.machine.path("tenir/onboard/tenir.json");
    let read = || -> Value {
        serde_json::from_str(&std::fs::read_to_string(&state_file).expect("the state"))
            .expect("JSON")
    };
    let registry = read()["chosen"]["registry"]
        .as_str()
        .expect("registry")
        .to_owned();
    let image = format!("{registry}/tenir@sha256:{}", "5".repeat(64));
    // The step `images` found the release's images, which stay in the
    // registry.
    let with_images = || {
        let mut state = read();
        state["done"]["images"] = json!({ "at": "2026-11-28T00:00:00Z" });
        state["images"] = json!({ "tenirImage": image });
        std::fs::write(&state_file, state.to_string()).expect("state");
    };
    let install = |more: &[&str]| -> String {
        let mut args = vec!["install", "--cluster", "tenir"];
        args.extend_from_slice(more);
        let output = gate.host.machine.tenir(&args, None);
        assert!(output.status.success(), "{}", both(&output));
        stdout(&output)
    };
    let repository = "https://github.com/alice/tenir-record.git";
    let manifests = |more: &[&str]| -> Vec<Value> {
        let mut args = vec!["--repository", repository, "--image", &image];
        args.extend_from_slice(more);
        let objects: Vec<Value> = serde_saphyr::from_multiple(&install(&args)).expect("manifests");
        objects.into_iter().filter(Value::is_object).collect()
    };
    let name = |o: &Value| {
        format!(
            "{} {}/{}",
            o["kind"].as_str().unwrap_or_default(),
            o["metadata"]["namespace"].as_str().unwrap_or_default(),
            o["metadata"]["name"].as_str().unwrap_or_default()
        )
    };
    let all = manifests(&[]);
    // What is left of the manifests for a cluster that has Argo CD.
    let tenir_s: Vec<String> = manifests(&["--gitops", "argo-cd"])
        .iter()
        .map(name)
        .collect();
    let holds = Holds::default();
    holding_the_install(&gate._cluster, &holds, &all).await;
    let tenir = |args: &[&str]| {
        let mut args = args.to_vec();
        args.extend_from_slice(&["--api", &gate.api]);
        gate.host.tenir(&args)
    };

    for time in ["first", "second"] {
        with_images();
        let output = tenir(&["onboard", "--yes", "--stop-after", "install"]);
        assert_eq!(output.status.code(), Some(0), "{time}: {}", both(&output));
        assert_eq!(holds.all().len(), all.len(), "{time}: all of it is there");
        assert!(read()["done"].get("install").is_some(), "{time}");

        let output = tenir(&["onboard", "down", "--yes"]);
        let said = stdout(&output);
        assert_eq!(output.status.code(), Some(0), "{time}: {}", both(&output));
        assert!(said.contains("\nTenir is off tenir.\n"), "{time}: {said}");
        let left: Vec<String> = holds
            .all()
            .iter()
            .map(name)
            .filter(|object| tenir_s.contains(object))
            .collect();
        assert_eq!(left, Vec::<String>::new(), "{time}");
        let all = serde_json::to_string(&holds.all()).expect("JSON");
        assert!(!all.contains("PRIVATE KEY"), "{time}: a key was left");
        assert!(
            said.contains("; the Secret tenir-record-repository in argocd, with the key of Tenir's GitHub App.\n"),
            "{time}: {said}"
        );
    }
}

#[tokio::test]
async fn a_new_shell_reaches_the_keeper_s_service_through_a_port_forward_of_its_own() {
    let sample = Sample::new(KeepWrong::default()).await;
    let context = sample.host.machine.path("tenir/context.json");
    std::fs::write(
        &context,
        json!({
            "record": "alice/tenir-record",
            "keeper": { "context": "k3s-lab", "namespace": "tenir-system", "service": "tenir-keeper", "port": 8080 },
        })
        .to_string(),
    )
    .expect("context");
    std::fs::set_permissions(&context, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    // A new shell, without a kubeconfig of its own: the forward is asked for
    // through the context's kube context, and says why it cannot open.
    let output = sample.shell(&["status"]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains(
            "a port-forward to the keeper, the Service tenir-system/tenir-keeper of the context k3s-lab, port 8080"
        ) && error.contains("k3s-lab"),
        "{error}"
    );
    // --keeper still comes first, and needs no forward.
    let output = sample.shell(&["status", "--keeper", "http://127.0.0.1:9"]);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("reaching the keeper at http://127.0.0.1:9")
            && !error.contains("port-forward"),
        "{error}"
    );
}

#[tokio::test]
async fn a_declaration_merged_before_on_a_record_reset_since_is_declared_again() {
    let sample = Sample::new(KeepWrong {
        from: From::AcceptedBefore,
        ..KeepWrong::default()
    })
    .await;
    let output = sample.run(&["--json", "--stop-after", "sample"]);
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{ran:#}\n{}", both(&output));
    let state = sample.state();
    assert_eq!(
        state["done"]["sample"]["note"],
        "growth/echo declared and accepted in your name: pull request #3 merged",
        "{state:#}"
    );
    let world = sample.world.lock().expect("the world");
    let at = |verb: &str, path: &str| {
        world
            .seen
            .iter()
            .position(|(v, p, _, _)| v == verb && p == path)
    };
    let deleted = world
        .seen
        .iter()
        .position(|(_, _, _, body)| {
            body["variables"]["name"] == "refs/heads/declare/growth/echo"
                && body["variables"]["gone"].is_string()
        })
        .expect("the branch left from #2 is deleted");
    let made = at("POST", &format!("{RECORD}/git/refs")).expect("the declaration's branch is made");
    assert!(deleted < made, "deleted before it is made again");
    assert!(
        world
            .main
            .contains_key("workloads/growth/echo/workload.yaml"),
        "accepted on main"
    );
}

#[tokio::test]
async fn a_branch_of_the_declaration_s_name_from_no_pull_request_is_left_and_named() {
    let sample = Sample::new(KeepWrong {
        from: From::BranchLeft,
        ..KeepWrong::default()
    })
    .await;
    let output = sample.run(&["--json", "--stop-after", "sample"]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        both(&output).contains(
            "the branch declare/growth/echo holds commits that are in no pull request, so it was left as it is ("
        ),
        "{}",
        both(&output)
    );
    let world = sample.world.lock().expect("the world");
    assert!(
        world.branches.contains_key("declare/growth/echo"),
        "the branch stays"
    );
    assert!(
        !world.seen.iter().any(|(v, _, _, _)| v == "DELETE"),
        "nothing is deleted"
    );
}

/// The cluster that `tenir onboard down` finds: Tenir on it or not, what
/// the record built beside it, and each request that changed anything.
#[derive(Clone)]
struct Stood(std::sync::Arc<std::sync::Mutex<Standing>>);

struct Standing {
    /// Tenir's namespace: `Active`, `Terminating`, or gone.
    tenir: Option<&'static str>,
    /// How many more times a namespace on its way out is still read.
    terminating_for: usize,
    keeper: bool,
    /// The Deployments and the StatefulSets: namespace, name, pods wanted
    /// and ready.
    deployments: Vec<(&'static str, &'static str, i32, i32)>,
    stateful_sets: Vec<(&'static str, &'static str, i32, i32)>,
    /// The scheduled tasks, and whether each is paused.
    tasks: Vec<(&'static str, bool)>,
    /// The Secrets in Tenir's namespace, and whether Tenir made each.
    secrets: Vec<(&'static str, bool)>,
    /// The objects a DELETE does not find, by their names.
    missing: Vec<&'static str>,
    /// The object whose DELETE is refused.
    refused: Option<&'static str>,
    /// The address in Argo CD's Secret for the record, and whether reading
    /// that Secret is refused.
    key: Option<&'static str>,
    key_unread: bool,
    deleted: Vec<String>,
}

const TENIR_NAMESPACE: &str = "/api/v1/namespaces/tenir-system";
const RECORD_KEY: &str = "/api/v1/namespaces/argocd/secrets/tenir-record-repository";

impl Stood {
    /// Tenir, and nothing it built yet.
    fn bare() -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(Standing {
            tenir: Some("Active"),
            terminating_for: 0,
            keeper: true,
            deployments: vec![("argocd", "argocd-server", 1, 1)],
            stateful_sets: vec![("argocd", "argocd-application-controller", 1, 1)],
            tasks: Vec::new(),
            secrets: vec![("tenir-github-app", true), ("tenir-registry-push", false)],
            missing: Vec::new(),
            refused: None,
            key: Some("https://github.com/alice/tenir-record.git"),
            key_unread: false,
            deleted: Vec::new(),
        })))
    }

    /// Tenir, and the platform it built with the sample task on it, whole.
    fn built() -> Self {
        let stood = Self::bare();
        stood.change(|s| {
            s.deployments.extend([
                ("ate-system", "ate-api-server", 2, 2),
                ("ax-system", "ax-server", 1, 1),
                ("tenir-workers", "tenir-workers", 3, 3),
            ]);
            s.stateful_sets.extend([
                ("ate-system", "postgres", 1, 1),
                ("ax-system", "ax-postgres", 1, 1),
            ]);
            s.tasks.push(("echo", false));
        });
        stood
    }

    fn change<T>(&self, change: impl FnOnce(&mut Standing) -> T) -> T {
        change(&mut self.0.lock().expect("the cluster"))
    }

    fn deleted(&self) -> Vec<String> {
        self.change(|s| s.deleted.clone())
    }

    /// Answers in place of what the recorded cluster says of the same.
    async fn on(self, sample: &Sample) -> Self {
        Mock::given(wiremock::matchers::path_regex(concat!(
            "^/apis/apps/v1/(deployments|statefulsets|daemonsets)$",
            "|^/apis/batch/v1/cronjobs$",
            "|^/api/v1/namespaces/tenir-system(/secrets)?$",
            "|^/api/v1/namespaces/argocd/secrets/tenir-record-repository$",
        )))
        .respond_with(self.clone())
        .with_priority(1)
        .mount(&sample._cluster)
        .await;
        Mock::given(method("DELETE"))
            .respond_with(self.clone())
            .with_priority(1)
            .mount(&sample._cluster)
            .await;
        self
    }
}

impl wiremock::Respond for Stood {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let at = request.url.path().to_owned();
        let status = |code: u16, reason: &str| {
            ResponseTemplate::new(code).set_body_json(json!({
                "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure",
                "reason": reason, "code": code, "message": format!("{at}: {reason}"),
            }))
        };
        let list = |kind: &str, version: &str, items: Vec<Value>| {
            ResponseTemplate::new(200).set_body_json(json!({
                "kind": kind, "apiVersion": version, "metadata": {}, "items": items,
            }))
        };
        let workloads = |of: &[(&str, &str, i32, i32)]| -> Vec<Value> {
            of.iter()
                .map(|(namespace, name, wanted, ready)| {
                    // What the cluster had before Tenir says so by its name here.
                    let app = match *name {
                        theirs if theirs.starts_with("their-") => "own",
                        _ => "tenir-serving",
                    };
                    let labels = json!({ "app.kubernetes.io/instance": app });
                    json!({
                        "metadata": { "namespace": namespace, "name": name, "labels": labels },
                        "spec": {
                            "replicas": wanted, "selector": {}, "serviceName": name,
                            "template": { "spec": { "containers": [] } },
                        },
                        "status": { "replicas": wanted, "readyReplicas": ready },
                    })
                })
                .collect()
        };
        self.change(|s| {
            if request.method.as_str() == "DELETE" {
                let name = at.rsplit('/').next().unwrap_or_default().to_owned();
                if s.refused == Some(name.as_str()) {
                    return status(403, "Forbidden");
                }
                let missing = if at == TENIR_NAMESPACE {
                    s.tenir.is_none()
                } else if at == RECORD_KEY {
                    s.key.take().is_none()
                } else {
                    s.missing.contains(&name.as_str())
                };
                if missing {
                    return status(404, "NotFound");
                }
                if at == TENIR_NAMESPACE {
                    s.tenir = Some("Terminating");
                    s.keeper = false;
                }
                s.deleted.push(at.clone());
                return ResponseTemplate::new(200).set_body_json(json!({
                    "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Success",
                }));
            }
            match at.rsplit('/').next().unwrap_or_default() {
                "tenir-record-repository" => match s.key {
                    _ if s.key_unread => status(403, "Forbidden"),
                    Some(url) => ResponseTemplate::new(200).set_body_json(json!({
                        "kind": "Secret", "apiVersion": "v1",
                        "metadata": { "name": "tenir-record-repository", "namespace": "argocd" },
                        "data": { "url": base64(url), "githubAppPrivateKey": base64("the key itself") },
                    })),
                    None => status(404, "NotFound"),
                },
                "tenir-system" => {
                    if s.tenir == Some("Terminating") {
                        if s.terminating_for == 0 {
                            s.tenir = None;
                        } else {
                            s.terminating_for -= 1;
                        }
                    }
                    let Some(phase) = s.tenir else {
                        return status(404, "NotFound");
                    };
                    let mut namespace = json!({
                        "kind": "Namespace", "apiVersion": "v1",
                        "metadata": { "name": "tenir-system" }, "status": { "phase": phase },
                    });
                    if phase == "Terminating" {
                        namespace["metadata"]["deletionTimestamp"] = json!("2026-12-22T00:00:00Z");
                    }
                    ResponseTemplate::new(200).set_body_json(namespace)
                }
                "deployments" => {
                    let mut all = workloads(&s.deployments);
                    if s.keeper {
                        all.extend(workloads(&[("tenir-system", "tenir-keeper", 1, 1)]));
                    }
                    list("DeploymentList", "apps/v1", all)
                }
                "statefulsets" => {
                    list("StatefulSetList", "apps/v1", workloads(&s.stateful_sets))
                }
                "daemonsets" => list("DaemonSetList", "apps/v1", Vec::new()),
                "cronjobs" => {
                    let tasks = s.tasks.iter().map(|(name, paused)| {
                        json!({
                            "metadata": { "namespace": "tenir-runs-growth", "name": name },
                            "spec": {
                                "schedule": "0 8 * * *", "suspend": paused,
                                "jobTemplate": { "spec": { "template": { "spec": { "containers": [] } } } },
                            },
                        })
                    });
                    list("CronJobList", "batch/v1", tasks.collect())
                }
                _ => {
                    let secrets = s.secrets.iter().map(|(name, made)| {
                        let labels = if *made {
                            json!({ "app.kubernetes.io/managed-by": "tenir" })
                        } else {
                            json!({})
                        };
                        json!({
                            "kind": "PartialObjectMetadata", "apiVersion": "meta.k8s.io/v1",
                            "metadata": { "name": name, "namespace": "tenir-system", "labels": labels },
                        })
                    });
                    list("PartialObjectMetadataList", "meta.k8s.io/v1", secrets.collect())
                }
            }
        })
    }
}

/// Where the guide to an empty cluster is.
const EMPTY: &str = "https://github.com/tenir-dev/tenir/blob/main/docs/guides/uninstalling.md";

/// What Tenir goes with, in the order it goes.
fn everything_of_tenir_s() -> Vec<String> {
    let argo = "/apis/argoproj.io/v1alpha1/namespaces/argocd";
    let rbac = "/apis/rbac.authorization.k8s.io/v1";
    vec![
        format!("{argo}/applications/tenir-system"),
        format!("{argo}/applications/tenir-apps"),
        format!("{argo}/applications/tenir-serving"),
        format!("{argo}/applications/tenir-models"),
        format!("{argo}/applications/tenir-services"),
        format!("{argo}/appprojects/tenir-system"),
        format!("{argo}/appprojects/tenir-apps"),
        format!("{argo}/appprojects/tenir-serving"),
        format!("{argo}/appprojects/tenir-models"),
        format!("{argo}/appprojects/tenir-services"),
        RECORD_KEY.to_owned(),
        format!("{rbac}/namespaces/argocd/rolebindings/tenir-keeper-pin"),
        format!("{rbac}/namespaces/argocd/roles/tenir-keeper-pin"),
        TENIR_NAMESPACE.to_owned(),
        format!("{rbac}/clusterrolebindings/tenir-reader"),
        format!("{rbac}/clusterroles/tenir-reader"),
    ]
}

impl Sample {
    /// Its steps done up to "kept", with Tenir installed.
    fn kept(&self) {
        let keeper = json!({ "context": CONTEXT, "namespace": "tenir-system", "service": "tenir-keeper", "port": 8080 });
        self.change_state(|state| {
            let at = json!({ "at": "2026-11-20T00:00:00Z" });
            for step in ["sample", "build", "placement", "kept"] {
                state["done"][step] = at.clone();
            }
            state["images"] = json!({ "tenirImage": format!("localhost:5002/lab/tenir@sha256:{}", "5".repeat(64)) });
            state["keeper"] = keeper.clone();
        });
        let context = self.host.machine.path("tenir/context.json");
        std::fs::write(
            &context,
            json!({ "record": "alice/tenir-record", "keeper": keeper }).to_string(),
        )
        .expect("context");
        std::fs::set_permissions(&context, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }

    /// Puts `platform` on the record's main.
    fn record_holds(&self, platform: &str) {
        let mut world = self.world.lock().expect("the world");
        world
            .main
            .insert("platform/lab/platform.yaml".into(), platform.to_owned());
    }

    /// `down --yes`, which exits with 0: what it said.
    fn taken_down(&self) -> String {
        let output = self.run(&["down", "--yes"]);
        assert_eq!(output.status.code(), Some(0), "{}", both(&output));
        stdout(&output)
    }

    /// The steps that a run now would do.
    fn steps_left(&self) -> Vec<String> {
        let output = self.run(&["discover", "--json"]);
        parsed(&output)["plan"]["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .filter_map(|s| s["id"].as_str().map(str::to_owned))
            .collect()
    }
}

/// What `down` says once it is done, from its first line on.
fn told(said: &str) -> &str {
    said.split_once("through the context k3s-lab.\n")
        .map(|(_, told)| told)
        .unwrap_or_else(|| panic!("nothing was removed: {said}"))
}

#[tokio::test]
async fn down_removes_only_what_tenir_installed_and_a_run_again_installs_it() {
    let sample = Sample::new(KeepWrong::default()).await;
    sample.kept();
    sample.record_holds(&echo_placed());
    let stood = Stood::built().on(&sample).await;

    // It asks first, and removes nothing without the person's word. On a
    // healthy cluster there is nothing to know before the answer.
    let output = sample.run(&["down"]);
    assert_eq!(output.status.code(), Some(2), "{}", both(&output));
    assert_eq!(
        stdout(&output),
        format!(
            "Remove Tenir from lab, through the context {CONTEXT}? The keeper goes, with its namespace tenir-system and the Secret you made there, tenir-registry-push. So does the Secret tenir-record-repository in argocd, with the key of Tenir's GitHub App. What it built, the registry and the record stay.\n\
             Nothing was removed yet: run tenir onboard down --yes once you agree.\n"
        )
    );
    assert_eq!(stood.deleted(), Vec::<String>::new());

    // Then it removes what `tenir install --uninstall` lists, in its order,
    // and nothing else: not Argo CD, not what the record built.
    let said = sample.taken_down();
    assert_eq!(stood.deleted(), everything_of_tenir_s());
    assert_eq!(
        told(&said),
        format!(
            "Tenir is off lab.\n\
             Removed: the keeper, with its namespace tenir-system and the Secrets in it; its rights on the cluster; Argo CD's applications and projects of the record; the Secret tenir-record-repository in argocd, with the key of Tenir's GitHub App.\n\
             Stays: Agent Substrate, AX, the workers and Argo CD, all ready. The registry and the record stay too. 1 scheduled task goes on as before.\n\
             Next: nothing needs doing. tenir onboard puts Tenir back. It gives the command that makes the registry's Secret tenir-registry-push again. To remove what stays too: {EMPTY}\n"
        )
    );
    // No program made or removed anything on the machine, and GitHub's
    // record and apps were left as they are.
    assert!(sample.host.machine.log("kind").is_empty());
    assert!(
        !sample
            .world
            .lock()
            .expect("world")
            .seen
            .iter()
            .any(|(v, _, _, _)| v != "GET"),
        "nothing is changed on GitHub"
    );

    let state = sample.state();
    for step in ["images", "install", "context", "kept"] {
        assert!(
            state["done"].get(step).is_none(),
            "{step} is undone: {state:#}"
        );
    }
    for step in [
        "preflight",
        "record",
        "gate",
        "sample",
        "build",
        "placement",
    ] {
        assert!(
            state["done"].get(step).is_some(),
            "{step} stays done: {state:#}"
        );
    }
    for slot in ["images", "keeper"] {
        assert!(state.get(slot).is_none(), "{slot}: {state:#}");
    }
    assert!(state["agreed"].get("cluster").is_none(), "{state:#}");
    assert_eq!(state["chosen"]["context"], CONTEXT, "the choices stay");
    let context = sample.host.machine.path("tenir/context.json");
    let kept: Value =
        serde_json::from_str(&std::fs::read_to_string(&context).expect("context")).expect("JSON");
    assert_eq!(
        kept,
        json!({ "cluster": "lab", "record": "alice/tenir-record" }),
        "the context names no keeper"
    );

    // A run again copies the images and installs Tenir on the same cluster.
    let steps = sample.steps_left();
    assert_eq!(steps, ["images", "install", "context", "kept"]);

    // Down again finds that Tenir is off, and removes nothing.
    stood.change(|s| s.deleted.clear());
    let output = sample.run(&["down", "--yes"]);
    assert_eq!(output.status.code(), Some(0), "{}", both(&output));
    assert_eq!(
        stdout(&output),
        format!(
            "Nothing was removed: Tenir is not on lab.\n\
             Stays: Agent Substrate, AX, the workers and Argo CD, all ready. The registry and the record stay too. 1 scheduled task goes on as before.\n\
             Next: tenir onboard puts Tenir back. To remove what stays too: {EMPTY}\n"
        )
    );
    assert_eq!(stood.deleted(), Vec::<String>::new());
}

/// Before anything is built, there is nothing of a platform to speak of.
#[tokio::test]
async fn down_before_anything_is_built_says_that_nothing_is() {
    let sample = Sample::new(KeepWrong::default()).await;
    let stood = Stood::bare().on(&sample).await;
    let said = sample.taken_down();
    assert_eq!(stood.deleted(), everything_of_tenir_s());
    assert!(
        told(&said).ends_with(
            "Stays: Argo CD, the registry and the record. Nothing of the platform is on lab.\n\
             Next: nothing needs doing. tenir onboard puts Tenir back. It gives the command that makes the registry's Secret tenir-registry-push again.\n"
        ),
        "{said}"
    );
    assert!(sample.steps_left().contains(&"build".to_owned()));
}

/// An install that stopped part way, such as before the keeper was ready,
/// is on the cluster all the same. And one that applied little says no more
/// than went.
#[tokio::test]
async fn down_takes_off_an_install_that_stopped_part_way() {
    let sample = Sample::new(KeepWrong::default()).await;
    sample.change_state(|state| {
        state["done"]
            .as_object_mut()
            .expect("the steps")
            .retain(|step, _| step != "install" && step != "context");
    });
    let stood = Stood::bare().on(&sample).await;
    stood.change(|s| {
        s.key = None;
        s.missing = vec![
            "tenir-apps",
            "tenir-serving",
            "tenir-models",
            "tenir-services",
            "tenir-keeper-pin",
            "tenir-reader",
        ];
    });
    let said = sample.taken_down();
    assert_eq!(stood.deleted().len(), 3, "{:?}", stood.deleted());
    assert!(
        told(&said).starts_with(
            "Tenir is off lab.\n\
             Removed: the keeper, with its namespace tenir-system and the Secrets in it; Argo CD's applications and projects of the record.\n"
        ),
        "{said}"
    );
}

/// A failed first build: the keeper's undo waits for an approval, and only
/// the keeper can carry it out. The person knows before they answer, and
/// after, what to do.
#[tokio::test]
async fn down_says_that_a_failed_build_s_undo_waits() {
    let sample = Sample::new(KeepWrong {
        from: From::Undoing,
        ..KeepWrong::default()
    })
    .await;
    let stood = Stood::built().on(&sample).await;
    stood.change(|s| {
        s.deployments
            .retain(|(_, name, _, _)| *name != "tenir-workers");
        s.deployments
            .iter_mut()
            .filter(|(_, name, _, _)| *name == "ax-server")
            .for_each(|d| d.3 = 0);
        s.tasks.clear();
    });
    let first = "Before you take Tenir off lab:\n\
         - The platform's first build failed, and #3, which undoes it, has not merged: https://github.com/alice/tenir-record/pull/3. Without Tenir nothing undoes it, and what was built stays, half installed. To have it undone first: run tenir onboard, approve #3, and come back once it has merged.\n";
    let output = sample.run(&["down"]);
    assert_eq!(output.status.code(), Some(2), "{}", both(&output));
    assert!(
        stdout(&output).starts_with(&format!("{first}Remove Tenir from lab, ")),
        "{}",
        stdout(&output)
    );
    assert_eq!(stood.deleted(), Vec::<String>::new());

    // With --yes it says the same, then goes on.
    let said = sample.taken_down();
    assert!(said.starts_with(first), "{said}");
    assert_eq!(stood.deleted(), everything_of_tenir_s());
    assert!(
        told(&said).ends_with(&format!(
            "Stays: Agent Substrate, AX and Argo CD. The registry and the record stay too. Not ready: Deployment ax-server in ax-system, 0 of 1 pods ready.\n\
             Next: run tenir onboard. It puts Tenir back, and asks you to approve #3, which undoes the failed build. It gives the command that makes the registry's Secret tenir-registry-push again. To remove what stays too: {EMPTY}\n"
        )),
        "{said}"
    );
    // And it does: with Tenir there again, the run shows the undo.
    let at = json!({ "at": "2026-12-01T00:00:00Z" });
    sample.change_state(|state| {
        for step in ["images", "install", "context"] {
            state["done"][step] = at.clone();
        }
    });
    let output = sample.run(&["--yes"]);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(2), "{text}");
    assert!(
        text.contains("the keeper undoes the build in #3") && text.contains("Approve #3"),
        "{text}"
    );
}

/// In the middle of the first build, nothing says that what is there works.
#[tokio::test]
async fn down_in_the_middle_of_a_build_says_that_it_stops() {
    let sample = Sample::new(KeepWrong::default()).await;
    sample.record_holds(BUILDING);
    Stood::built()
        .on(&sample)
        .await
        .change(|s| s.stateful_sets[2].3 = 0);
    let said = sample.taken_down();
    assert!(
        said.starts_with(
            "Before you take Tenir off lab:\n\
             - The platform's first build is under way. Without Tenir it stops where it is: nothing finishes it, checks it or undoes it. To have it finished first: run tenir onboard, and come back once the build is done.\n\
             Removing Tenir from "
        ),
        "{said}"
    );
    let told = told(&said);
    assert!(
        told.contains("Not ready: StatefulSet ax-postgres in ax-system, 0 of 1 pods ready. 1 scheduled task stays, but may fail until that is ready.\n")
            && told.contains("Next: run tenir onboard. It puts Tenir back, which goes on with the build."),
        "{told}"
    );
}

/// With a change under way that paused the schedules, no task runs until
/// Tenir is back: it does not say that they go on.
#[tokio::test]
async fn down_in_the_middle_of_an_upgrade_says_that_the_tasks_stay_paused() {
    let sample = Sample::new(KeepWrong::default()).await;
    sample.kept();
    sample.record_holds(&echo_placed().replace(
        "    reason: Tasks are AX tasks.\n",
        "    reason: Tasks are AX tasks.\n    change: { phase: upgrade, target: 3b1f0a9c2d4e, step: server, entry: upgrade-ax-3b1f0a9c2d4e, paused: true }\n",
    ));
    Stood::built()
        .on(&sample)
        .await
        .change(|s| s.tasks[0].1 = true);
    let said = sample.taken_down();
    assert!(
        said.starts_with(
            "Before you take Tenir off lab:\n\
             - The upgrade of ax to 3b1f0a9c2d4e is under way. Without Tenir it stops where it is: nothing finishes it, checks it or undoes it. To have it finished first, come back once tenir status no longer shows it.\n\
             - The scheduled tasks are paused for it, and stay paused until Tenir is back.\n"
        ),
        "{said}"
    );
    let told = told(&said);
    assert!(
        told.contains(" 1 scheduled task is paused, and stays so.\n")
            && !told.contains("as before")
            && told.contains("Next: run tenir onboard. It puts Tenir back, which goes on with what was under way."),
        "{told}"
    );
}

/// The agents that answer callers go on, and one still tried serves nobody.
#[tokio::test]
async fn down_says_which_agents_go_on() {
    for (platform, first, stays) in [
        (
            include_str!(
                "../../../fixtures/records/trees/agents-placed/platform/lab/platform.yaml"
            ),
            "",
            "The agent growth/release-helper goes on as before.\n",
        ),
        (
            include_str!("../../../fixtures/records/trees/agents-tried/platform/lab/platform.yaml"),
            "- growth/release-helper is still being tried, and serves nobody until Tenir is back.\n",
            "",
        ),
    ] {
        let sample = Sample::new(KeepWrong::default()).await;
        sample.kept();
        sample.record_holds(platform);
        Stood::built().on(&sample).await.change(|s| {
            s.tasks.clear();
            s.deployments.extend([
                ("tenir-door", "door", 2, 2),
                ("tenir-runs-growth", "session-driver", 2, 2),
            ]);
        });
        let said = sample.taken_down();
        assert!(said.contains(first) && said.contains(stays), "{said}");
        assert!(
            said.contains("Stays: Agent Substrate, AX, the workers, the door, the session drivers and Argo CD, all ready."),
            "{said}"
        );
    }
}

/// The record that cannot be read is said, and holds nothing back.
#[tokio::test]
async fn down_says_what_it_could_not_read() {
    let sample = Sample::new(KeepWrong::default()).await;
    sample.kept();
    std::fs::remove_file(sample.host.machine.path("tenir/login.json")).expect("the sign-in");
    let stood = Stood::built().on(&sample).await;
    let said = sample.taken_down();
    assert!(
        said.starts_with(
            "Before you take Tenir off lab:\n\
             - The record could not be read, so whether a build or an upgrade is under way is not known: you are not signed in for lab: run tenir login --cluster lab.\n"
        ),
        "{said}"
    );
    assert_eq!(stood.deleted(), everything_of_tenir_s());
}

/// A deletion that is refused part way says what went, and a run again
/// takes the rest.
#[tokio::test]
async fn down_that_is_refused_part_way_says_what_went() {
    let sample = Sample::new(KeepWrong::default()).await;
    sample.kept();
    let stood = Stood::built().on(&sample).await;
    stood.change(|s| s.refused = Some("tenir-keeper-pin"));
    let output = sample.run(&["down", "--yes"]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    let text = both(&output);
    assert!(
        text.contains("Tenir is only partly removed: Application argocd/tenir-system, Application argocd/tenir-apps, Application argocd/tenir-serving, Application argocd/tenir-models, Application argocd/tenir-services, AppProject argocd/tenir-system, AppProject argocd/tenir-apps, AppProject argocd/tenir-serving, AppProject argocd/tenir-models, AppProject argocd/tenir-services, Secret argocd/tenir-record-repository went. Once the cause is fixed, run tenir onboard down again")
            && !text.contains("Tenir is off lab"),
        "{text}"
    );
    assert!(sample.state()["done"].get("install").is_some());
    stood.change(|s| {
        s.refused = None;
        s.missing = vec![
            "tenir-system",
            "tenir-apps",
            "tenir-serving",
            "tenir-models",
            "tenir-services",
        ];
    });
    let said = sample.taken_down();
    assert!(
        said.contains("\nTenir is off lab.\nRemoved: the keeper, "),
        "{said}"
    );
}

/// Argo CD's Secret for the record goes only when it is for this record,
/// however its address is written. Any other stays, and `down` says so
/// without a word of what it holds.
#[tokio::test]
async fn down_leaves_a_secret_that_is_for_another_repository() {
    let sample = Sample::new(KeepWrong::default()).await;
    let stood = Stood::built().on(&sample).await;
    for (url, ours) in [
        ("https://github.com/Alice/tenir-record", true),
        ("https://github.com/alice/tenir-record/", true),
        ("https://github.com/alice/tenir-record-2.git", false),
        ("https://git.example.com/alice/tenir-record.git", false),
        ("", false),
    ] {
        // Tenir is on the cluster again.
        sample.kept();
        sample.change_state(|state| {
            state["done"]["install"] = json!({ "at": "2026-11-20T00:00:00Z" });
        });
        stood.change(|s| {
            s.tenir = Some("Active");
            s.keeper = true;
            s.key = Some(url);
            s.deleted.clear();
        });
        let asked = stdout(&sample.run(&["down"]));
        assert_eq!(asked.contains("tenir-record-repository"), ours, "{asked}");
        let said = sample.taken_down();
        assert_eq!(
            stood.deleted().contains(&RECORD_KEY.to_owned()),
            ours,
            "{url}"
        );
        assert_eq!(stood.change(|s| s.key.is_none()), ours, "{url}");
        let stays = "\nThe Secret tenir-record-repository in argocd stays too: it is not for this record.\nNext: ";
        assert_eq!(told(&said).contains(stays), !ours, "{said}");
        assert_eq!(
            told(&said).contains("; the Secret tenir-record-"),
            ours,
            "{said}"
        );
        assert!(!said.contains("example.com"), "{said}");
        assert!(!said.contains("the key itself"), "{said}");
    }
}

/// Without a word on whose the Secret is, nothing goes: `down` would leave
/// the key behind, or take another's.
#[tokio::test]
async fn down_that_cannot_read_the_record_s_secret_removes_nothing() {
    let sample = Sample::new(KeepWrong::default()).await;
    sample.kept();
    let stood = Stood::built().on(&sample).await;
    stood.change(|s| s.key_unread = true);
    let output = sample.run(&["down", "--yes"]);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(
        text.contains("nothing was removed: reading the Secret argocd/tenir-record-repository"),
        "{text}"
    );
    assert_eq!(stood.deleted(), Vec::<String>::new());
    let asked = stdout(&sample.run(&["down"]));
    assert!(
        asked.contains(
            " So does the Secret tenir-record-repository in argocd, if it is there for this record."
        ),
        "{asked}"
    );
    stood.change(|s| s.key_unread = false);
    sample.taken_down();
    assert_eq!(stood.deleted(), everything_of_tenir_s());
}

/// A deletion of that Secret that is refused leaves the keeper there, and a
/// run again takes both. And where an earlier `down` left the Secret, `down`
/// says so once Tenir is gone.
#[tokio::test]
async fn a_secret_of_the_record_left_behind_is_said() {
    let sample = Sample::new(KeepWrong::default()).await;
    sample.kept();
    let stood = Stood::built().on(&sample).await;
    stood.change(|s| s.refused = Some("tenir-record-repository"));
    let output = sample.run(&["down", "--yes"]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(!stood.deleted().contains(&TENIR_NAMESPACE.to_owned()));
    stood.change(|s| {
        s.refused = None;
        s.missing = vec![
            "tenir-system",
            "tenir-apps",
            "tenir-serving",
            "tenir-models",
            "tenir-services",
        ];
    });
    let said = sample.taken_down();
    assert!(
        said.contains("; its rights on the cluster; the Secret tenir-record-repository in argocd, with the key of Tenir's GitHub App.\n"),
        "{said}"
    );
    let left = "The Secret tenir-record-repository in argocd is still there, with the key of Tenir's GitHub App. To delete it: kubectl --context k3s-lab -n argocd delete secret tenir-record-repository\n";
    let again = stdout(&sample.run(&["down", "--yes"]));
    assert!(!again.contains("tenir-record-repository"), "{again}");
    stood.change(|s| s.key = Some("https://github.com/alice/tenir-record.git"));
    let again = stdout(&sample.run(&["down", "--yes"]));
    assert!(again.ends_with(left), "{again}");
}

/// What serves models stays too, by its parts. A KServe, a cert-manager or a
/// KEDA that Tenir did not bring is the cluster's own, and none of `down`'s to
/// speak of.
#[tokio::test]
async fn down_names_what_serves_models() {
    for (tenirs, stays) in [
        (
            true,
            "Stays: Agent Substrate, AX, the workers, KServe, the models, the models' door, Prometheus, KEDA, cert-manager and Argo CD. ",
        ),
        (
            false,
            "Stays: Agent Substrate, AX, the workers, the models, the models' door, Prometheus and Argo CD, all ready. ",
        ),
    ] {
        let sample = Sample::new(KeepWrong::default()).await;
        sample.kept();
        Stood::built().on(&sample).await.change(|s| {
            s.deployments.extend([
                ("keda", "their-keda", 1, 0),
                ("tenir-models", "door", 2, 2),
                ("tenir-models-growth", "chat-1", 1, 1),
            ]);
            s.stateful_sets
                .push(("tenir-prometheus", "prometheus", 1, 1));
            s.deployments.extend(if tenirs {
                [
                    ("kserve", "llmisvc-controller-manager", 1, 1),
                    ("cert-manager", "cert-manager", 1, 0),
                    ("keda", "keda-operator", 1, 1),
                ]
            } else {
                [
                    ("kserve", "their-llmisvc-controller-manager", 1, 0),
                    ("cert-manager", "their-cert-manager", 1, 0),
                    ("keda", "their-keda-operator", 1, 0),
                ]
            });
        });
        let said = sample.taken_down();
        assert!(told(&said).contains(stays), "{said}");
        assert_eq!(
            said.contains("Deployment cert-manager in cert-manager, 0 of 1 pods ready"),
            tenirs,
            "{said}"
        );
    }
}

#[tokio::test]
async fn down_names_the_services_that_stay() {
    let sample = Sample::new(KeepWrong::default()).await;
    sample.kept();
    Stood::built().on(&sample).await.change(|s| {
        s.deployments
            .push(("tenir-services-growth", "shop-3fa9c1d2", 2, 1));
    });
    let said = sample.taken_down();
    assert!(
        told(&said).contains("Stays: Agent Substrate, AX, the workers, the services and Argo CD. "),
        "{said}"
    );
    assert!(
        said.contains("Deployment shop-3fa9c1d2 in tenir-services-growth, 1 of 2 pods ready"),
        "{said}"
    );
}

/// Kubernetes takes its time to delete a namespace: `down` waits for it, a
/// second `down` says that it is still going, and the step `install` waits
/// for it too, since nothing new can be made in it.
#[tokio::test]
async fn a_namespace_on_its_way_out_is_waited_for() {
    let sample = Sample::new(KeepWrong::default()).await;
    sample.kept();
    let stood = Stood::built().on(&sample).await;
    stood.change(|s| s.terminating_for = 2);
    let said = sample.taken_down();
    assert!(
        said.contains(
            "Waiting for Kubernetes to delete the namespace tenir-system.\nTenir is off lab.\n"
        ),
        "{said}"
    );

    stood.change(|s| {
        s.tenir = Some("Terminating");
        s.terminating_for = 1;
    });
    let said = stdout(&sample.run(&["down", "--yes"]));
    assert_eq!(
        said,
        "Tenir no longer runs on lab, and Kubernetes is still deleting its namespace tenir-system. Nothing else was removed.\n\
         Next: wait until it is gone; kubectl --context k3s-lab get namespace tenir-system -o yaml says what holds it.\n"
    );
}

/// A Tenir that this onboarding did not install is not taken off.
#[tokio::test]
async fn down_leaves_a_tenir_that_this_onboarding_did_not_install() {
    let sample = Sample::new(KeepWrong::default()).await;
    sample.change_state(|state| {
        state["done"]
            .as_object_mut()
            .expect("the steps")
            .retain(|step, _| step != "install" && step != "context");
        state["agreed"]
            .as_object_mut()
            .expect("the word")
            .remove("cluster");
    });
    let stood = Stood::built().on(&sample).await;
    let said = stdout(&sample.run(&["down", "--yes"]));
    assert_eq!(
        said,
        "Nothing was removed: Tenir is on lab, but this onboarding did not install it.\n\
         Next: tenir install --cluster lab --uninstall prints the commands that remove it.\n"
    );
    assert_eq!(stood.deleted(), Vec::<String>::new());
}

#[tokio::test]
async fn a_leftover_branch_that_moved_after_its_pull_request_merged_is_left_and_named() {
    let sample = Sample::new(KeepWrong {
        from: From::BranchMoved,
        ..KeepWrong::default()
    })
    .await;
    let output = sample.run(&["--json", "--stop-after", "sample"]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        both(&output).contains(
            "the branch declare/growth/echo holds commits that are in no pull request, so it was left as it is ("
        ),
        "{}",
        both(&output)
    );
    let world = sample.world.lock().expect("the world");
    assert_eq!(
        world.branches.get("declare/growth/echo"),
        Some(&sha(0xa003)),
        "the branch stays where it was"
    );
    assert!(
        !world.seen.iter().any(|(v, _, _, _)| v == "DELETE"),
        "nothing is deleted"
    );
}

#[test]
fn a_command_line_that_does_not_parse_exits_with_64_and_help_with_0() {
    let machine = Machine::new();
    let refused = machine.tenir(&["onboard", "--no-such-flag"], None);
    assert_eq!(refused.status.code(), Some(64), "{}", both(&refused));
    assert!(
        both(&refused).contains("unexpected argument"),
        "{}",
        both(&refused)
    );
    for args in [
        &["onboard", "--help"][..],
        &["onboard", "next", "--help"],
        &["--version"],
    ] {
        let output = machine.tenir(args, None);
        assert_eq!(output.status.code(), Some(0), "{args:?}: {}", both(&output));
    }
}

#[tokio::test]
async fn an_agent_reaches_kept_by_doing_what_next_says_with_nothing_remembered() {
    let sample = Sample::new(KeepWrong::default()).await;
    // Each call stands alone: the agent reads `next`, and runs the command it
    // gives, or the one that the person's word gives when it waits on them.
    let mut done = Vec::new();
    for _ in 0..8 {
        let output = sample.run(&["next", "--json"]);
        let told = parsed(&output);
        if told["done"] == true {
            assert_eq!(output.status.code(), Some(0), "{told:#}");
            assert_eq!(told["left"], 0, "{told:#}");
            break;
        }
        let step = &told["step"];
        let command = match step.get("waits") {
            Some(wait) => {
                assert_eq!(output.status.code(), Some(2), "{told:#}");
                wait["then"].as_str()
            }
            None => {
                assert_eq!(output.status.code(), Some(0), "{told:#}");
                step["command"].as_str()
            }
        }
        .expect("a command")
        .to_owned();
        done.push(format!(
            "{}: {command}",
            step["id"].as_str().unwrap_or_default()
        ));
        let flags: Vec<&str> = command
            .strip_prefix("tenir onboard")
            .expect("a command of tenir onboard")
            .split_whitespace()
            .collect();
        let output = sample.run(&flags);
        assert!(
            matches!(output.status.code(), Some(0 | 2)),
            "{command}: {}",
            both(&output)
        );
    }
    assert_eq!(
        done,
        [
            "sample: tenir onboard",
            "build: tenir onboard --approve build",
            "placement: tenir onboard --approve placement",
        ]
    );
    let state = sample.state();
    assert!(state["done"].get("kept").is_some(), "{state:#}");
    assert_eq!(
        sample.approvals().len(),
        2,
        "the build's and the placement's"
    );
}

#[tokio::test]
async fn status_gives_every_step_done_or_not_and_the_next_one() {
    let sample = Sample::new(KeepWrong::default()).await;
    let output = sample.run(&["status", "--json"]);
    let report = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{report:#}");
    let steps = report["steps"].as_array().expect("steps");
    assert_eq!(report["total"], steps.len());
    let state = |id: &str| {
        steps
            .iter()
            .find(|s| s["id"] == id)
            .map(|s| s["state"].as_str().unwrap_or_default().to_owned())
    };
    assert_eq!(state("context").as_deref(), Some("done"));
    assert_eq!(state("sample").as_deref(), Some("next"));
    assert_eq!(state("kept").as_deref(), Some("to do"));
    let context = steps
        .iter()
        .find(|s| s["id"] == "context")
        .expect("context");
    assert_eq!(context["at"], "2026-11-20T00:00:00Z", "{context:#}");
    assert_eq!(report["next"]["id"], "sample");
    assert_eq!(report["next"]["by"], "tenir");
    assert!(report["next"].get("waits").is_none(), "{report:#}");
    let words = sample.run(&["status"]);
    assert!(
        stdout(&words).contains("Step 15 of 18, sample (by tenir)"),
        "{}",
        stdout(&words)
    );
}

// The registry's credentials, from the files the person gives alone.

/// The stand-in registry's host, as the gate's state names it.
fn registry_host(gate: &Gate) -> String {
    format!("localhost:{}", gate._registry.address().port())
}

/// The cluster serves each of `names` as a Secret in tenir-system, by
/// its metadata alone, as the person made them.
async fn secrets_there(cluster: &MockServer, names: &[&str]) {
    for name in names {
        Mock::given(method("GET"))
            .and(path(format!(
                "/api/v1/namespaces/tenir-system/secrets/{name}"
            )))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "apiVersion": "meta.k8s.io/v1",
                "kind": "PartialObjectMetadata",
                "metadata": { "name": name, "namespace": "tenir-system" },
            })))
            // Before any responder that holds what is applied.
            .with_priority(1)
            .mount(cluster)
            .await;
    }
}

/// When a registry asks for a sign-in, the gate's workflow needs the
/// record's secret TENIR_REGISTRY_AUTH: onboarding says how to set it and
/// waits, and sets nothing from a file of its own.
#[tokio::test]
async fn the_gate_waits_for_the_person_s_sign_in_secret_when_a_registry_asks_for_one() {
    let gate = Gate::new(GateWrong::default()).await;
    let asking = Served::asking("robot", REGISTRY_TOKEN).await;
    let registry = format!("{}/tenir", asking.host());
    gate.change_state(|state| state["chosen"]["registry"] = json!(registry));
    let output = gate.run();
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(2), "{ran:#}\n{}", both(&output));
    assert_eq!(ran["stopped"]["step"], "gate", "{ran:#}");
    let why = ran["stopped"]["why"].as_str().unwrap_or_default();
    assert!(
        why.starts_with(&format!("the registry {registry} asks for a sign-in"))
            && why.ends_with("gh secret set TENIR_REGISTRY_AUTH --repo alice/tenir-record --env tenir-verify < <your read-only Docker configuration>"),
        "{why}"
    );
    assert!(
        gate.host
            .machine
            .log("gh")
            .iter()
            .all(|l| !l.contains("TENIR_REGISTRY_AUTH")),
        "Tenir sets no sign-in of its own"
    );
    // Once the person set it, the gate goes on.
    Mock::given(method("GET"))
        .and(path(
            "/repos/alice/tenir-record/environments/tenir-verify/secrets/TENIR_REGISTRY_AUTH",
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "name": "TENIR_REGISTRY_AUTH" })),
        )
        .with_priority(1)
        .mount(&gate.github)
        .await;
    let output = gate.run();
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{ran:#}\n{}", both(&output));
    assert_eq!(ids(&ran["done"]), ["gate"], "{ran:#}");
}

/// A registry anyone reads needs no sign-in on GitHub: nothing is asked of
/// the person, and nothing is set.
#[tokio::test]
async fn a_registry_anyone_reads_asks_for_no_sign_in_on_github() {
    let gate = Gate::new(GateWrong::default()).await;
    let output = gate.run();
    assert_eq!(output.status.code(), Some(0), "{}", both(&output));
    assert!(
        gate.host
            .machine
            .log("gh")
            .iter()
            .all(|l| !l.contains("TENIR_REGISTRY_AUTH"))
    );
}

/// The flags of 0.8.x that took credentials' files are gone, and a
/// Secret's name is held to its shape before any step.
#[tokio::test]
async fn the_credential_files_flags_are_gone_and_a_secret_s_name_is_held_to_its_shape() {
    let gate = Gate::new(GateWrong::default()).await;
    for flag in ["--registry-auth", "--registry-read-auth"] {
        let output = gate.host.tenir(&[
            "onboard",
            "--json",
            "--stop-after",
            "gate",
            "--api",
            &gate.api,
            flag,
            "/home/me/auth.json",
        ]);
        assert_eq!(output.status.code(), Some(64), "{}", both(&output));
        assert!(both(&output).contains(&format!("unexpected argument '{flag}'")));
    }
    let output = gate.host.tenir(&[
        "onboard",
        "--json",
        "--stop-after",
        "gate",
        "--api",
        &gate.api,
        "--push-secret",
        "Acme_Push",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        both(&output).contains("--push-secret names a Secret"),
        "{}",
        both(&output)
    );
    assert!(
        gate.requests()
            .await
            .iter()
            .all(|r| r.method.as_str() == "GET")
    );
}

/// The Secrets the person names for the registry and has not made yet:
/// the step preflight waits for them with the commands that make them,
/// each from the person's own Docker configuration, and goes on once they
/// are there.
#[tokio::test]
async fn the_step_preflight_waits_for_the_named_registry_secrets_with_the_commands_that_make_them()
{
    let own = Own::new().await;
    let names = [
        "acme-registry-push",
        "acme-registry-read",
        "acme-registry-pull",
    ];
    let args = [
        "--context",
        CONTEXT,
        "--registry",
        own.registry.as_str(),
        "--push-secret",
        names[0],
        "--read-secret",
        names[1],
        "--pull-secret",
        names[2],
    ];
    let output = own.run(&args);
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(2), "{ran:#}\n{}", both(&output));
    assert_eq!(ran["stopped"]["step"], "preflight", "{ran:#}");
    assert_eq!(ran["stopped"]["reason"], "waits", "{ran:#}");
    let why = ran["stopped"]["why"].as_str().unwrap_or_default();
    assert!(
        why.starts_with(&format!(
            "The Secrets {} for the registry {} are not in tenir-system yet. Tenir writes no registry credential",
            names.join(", "),
            own.registry
        )),
        "{why}"
    );
    for name in names {
        assert!(
            why.contains(&format!(
                "kubectl --context {CONTEXT} -n tenir-system create secret generic {name} --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=<your Docker configuration>"
            )),
            "{why}"
        );
    }
    let writes: Vec<String> = own
        .cluster
        .received_requests()
        .await
        .expect("recorded")
        .iter()
        .filter(|r| r.method.as_str() != "GET")
        .map(|r| format!("{} {}", r.method, r.url.path()))
        .collect();
    assert!(writes.is_empty(), "{writes:#?}");

    // Run again with no flags once they are there: the names were kept.
    secrets_there(&own.cluster, &names).await;
    let output = own.run(&[]);
    let ran = parsed(&output);
    assert!(
        ids(&ran["done"]).iter().any(|id| id == "preflight"),
        "{ran:#}\n{}",
        both(&output)
    );
    assert_eq!(
        own.host.state()["chosen"]["registryNames"],
        json!({ "push": names[0], "read": names[1], "pull": names[2] })
    );
}

/// The step install names the Secrets the person made and writes none:
/// it is held back until each is there, then the keeper reads with the one named
/// and Tenir's service accounts name the pull secret.
#[tokio::test]
async fn the_step_install_names_the_person_s_registry_secrets_and_writes_none() {
    let names = [
        "acme-registry-push",
        "acme-registry-read",
        "acme-registry-pull",
    ];
    let gate = Gate::with_names(
        GateWrong::default(),
        json!({ "push": names[0], "read": names[1], "pull": names[2] }),
    )
    .await;
    let output = gate.run();
    assert_eq!(output.status.code(), Some(0), "{}", both(&output));
    let host = registry_host(&gate);
    let image = format!("{host}/tenir/tenir@sha256:{}", "5".repeat(64));
    gate.change_state(|state| {
        state["done"]["images"] = json!({ "at": "2026-11-28T00:00:00Z" });
        state["images"] = json!({ "tenirImage": image });
    });
    let printed = gate.host.machine.tenir(
        &[
            "install",
            "--cluster",
            "tenir",
            "--repository",
            "https://github.com/alice/tenir-record.git",
            "--image",
            &image,
        ],
        None,
    );
    assert!(printed.status.success(), "{}", both(&printed));
    let objects: Vec<Value> = serde_saphyr::from_multiple(&stdout(&printed)).expect("manifests");
    let objects: Vec<Value> = objects.into_iter().filter(Value::is_object).collect();
    let holds = Holds::default();
    holding_the_install(&gate._cluster, &holds, &objects).await;

    // Not there yet: preflight, judged again on each run, holds the step
    // install back and names them; nothing is applied.
    let output = gate.host.tenir(&[
        "onboard",
        "--json",
        "--stop-after",
        "install",
        "--api",
        &gate.api,
    ]);
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(2), "{ran:#}\n{}", both(&output));
    assert_eq!(ran["stopped"]["step"], "install", "{ran:#}");
    assert_eq!(ran["stopped"]["reason"], "waits", "{ran:#}");
    let fix = &ran["stopped"]["fixes"][0];
    assert_eq!(fix["id"], "cluster.preflight", "{ran:#}");
    assert!(
        fix["what"].as_str().unwrap_or_default().contains(&format!(
            "the Secrets {} are not in tenir-system",
            names.join(", ")
        )),
        "{ran:#}"
    );
    // Its fix is the commands that make each, the namespace first, and
    // nothing else, since nothing else is not met.
    let commands = fix["fix"].as_str().unwrap_or_default();
    let lines: Vec<&str> = commands.lines().collect();
    assert_eq!(lines.len(), 1 + names.len(), "{commands}");
    assert_eq!(
        lines[0],
        format!("kubectl --context {CONTEXT} create namespace tenir-system"),
        "{ran:#}"
    );
    for (name, line) in names.iter().zip(&lines[1..]) {
        assert_eq!(
            *line,
            format!(
                "kubectl --context {CONTEXT} -n tenir-system create secret generic {name} --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=<your Docker configuration>"
            ),
            "{ran:#}"
        );
    }
    // Printed, each command starts under the first.
    let output = gate
        .host
        .tenir(&["onboard", "--stop-after", "install", "--api", &gate.api]);
    assert_eq!(output.status.code(), Some(2), "{}", both(&output));
    assert!(
        stdout(&output).contains(&format!(
            "    fix: kubectl --context {CONTEXT} create namespace tenir-system\n         kubectl --context {CONTEXT} -n tenir-system create secret generic {} ",
            names[0]
        )),
        "{}",
        both(&output)
    );
    assert!(
        holds.all().is_empty(),
        "nothing applied before they are there"
    );

    secrets_there(&gate._cluster, &names).await;
    let output = gate.host.tenir(&[
        "onboard",
        "--json",
        "--stop-after",
        "install",
        "--api",
        &gate.api,
    ]);
    let printed = both(&output);
    assert_eq!(output.status.code(), Some(0), "{printed}");
    let applied: Vec<String> = gate
        ._cluster
        .received_requests()
        .await
        .expect("recorded")
        .iter()
        .filter(|r| r.method.as_str() == "PATCH")
        .map(|r| r.url.path().to_owned())
        .collect();
    assert!(
        applied
            .iter()
            .all(|p| !p.contains("/secrets/acme-registry-")
                && !p.contains("/secrets/tenir-registry-")),
        "{applied:#?}"
    );
    let settings = holds.at("/api/v1/namespaces/tenir-system/configmaps/tenir-keeper");
    assert_eq!(settings["data"]["TENIR_REGISTRY_READ"], "required");
    assert_eq!(settings["data"]["TENIR_REGISTRY_READ_SECRET"], names[1]);
    let keeper_pod = &holds.at("/apis/apps/v1/namespaces/tenir-system/deployments/tenir-keeper")["spec"]
        ["template"]["spec"];
    assert!(
        keeper_pod["volumes"]
            .as_array()
            .expect("volumes")
            .iter()
            .any(|v| v["secret"]["secretName"] == names[1]),
        "{keeper_pod:#}"
    );
    let keeper = holds.at("/api/v1/namespaces/tenir-system/serviceaccounts/tenir-keeper");
    assert_eq!(keeper["imagePullSecrets"], json!([{ "name": names[2] }]));
}

#[tokio::test]
async fn the_sample_is_pushed_on_the_cluster_with_the_person_s_secret_and_no_credential_reaches_the_machine()
 {
    let mut sample = Sample::new(KeepWrong::default()).await;
    sample.pushed = holding_the_base(Served::asking("robot", REGISTRY_TOKEN).await);
    sample.reach();
    // The push Secret on the cluster does not sign in: nothing is pushed,
    // and the Secret to fix is named.
    let output = sample.run(&["--yes", "--approve", "build,placement"]);
    let printed = both(&output);
    assert_eq!(output.status.code(), Some(1), "{printed}");
    assert!(
        printed.contains("the Secret tenir-registry-push may push to localhost:5002/lab"),
        "{printed}"
    );
    assert!(
        printed.contains("the push Secret must hold credentials that may push"),
        "{printed}"
    );
    assert!(sample.pushed.holds().manifests.is_empty());
    // Once the person put credentials that push in their Secret, the Job
    // pushes with them. Tenir never held them on this machine.
    let auth = base64_of(&format!("robot:{REGISTRY_TOKEN}"));
    *sample.jobs.1.lock().expect("the Secret") =
        Some(json!({ "auths": { "localhost:5002": { "auth": auth } } }).to_string());
    let output = sample.run(&["--yes", "--approve", "build,placement"]);
    let printed = both(&output);
    assert_eq!(output.status.code(), Some(0), "{printed}");
    sample.image();
    // Docker Hub got no credentials of the registry's.
    for request in sample.hub.requests().await {
        assert!(request.headers.get("authorization").is_none());
    }
    assert!(!printed.contains(REGISTRY_TOKEN), "{printed}");
    assert!(!printed.contains(&auth), "{printed}");
    let state = std::fs::read_to_string(sample.host.machine.path("tenir/onboard/lab.json"))
        .expect("the state");
    assert!(
        !state.contains(REGISTRY_TOKEN) && !state.contains(&auth),
        "{state}"
    );
}

/// `text` in standard base64, as a Docker configuration's `auth` holds it.
fn base64_of(text: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(text)
}

#[tokio::test]
async fn on_a_free_plan_the_record_s_workflow_names_no_environment() {
    let github = github_taking_the_record_on(false).await;
    let cluster = cluster_stand_in().await;
    let registry = registry().await;
    let port = registry.address().port();
    let host = Host::new(&cluster);
    let at = json!({ "at": "2026-11-28T00:00:00Z" });
    let state = json!({
        "version": 1, "cluster": "tenir",
        "chosen": {
            "owner": "alice", "repository": "tenir-record", "team": "growth",
            "context": CONTEXT, "registry": format!("localhost:{port}/tenir"),
        },
        "done": { "owner": at, "repository": at, "cluster": at, "team": at, "preflight": at },
    });
    std::fs::create_dir_all(host.machine.path("tenir/onboard")).expect("onboard");
    std::fs::write(
        host.machine.path("tenir/onboard/tenir.json"),
        state.to_string(),
    )
    .expect("state");
    let output = host.tenir(&[
        "onboard",
        "--json",
        "--yes",
        "--stop-after",
        "record",
        "--api",
        &github.uri(),
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", both(&output));
    let requests = github.received_requests().await.expect("recorded");
    let workflow = bodies(&requests, "POST", "/repos/alice/tenir-record/git/blobs")
        .into_iter()
        .filter_map(|b| b["content"].as_str().map(str::to_owned))
        .find(|c| c.starts_with("# The gate."))
        .expect("the workflow");
    assert!(!workflow.contains("environment:"), "{workflow}");
    assert!(
        workflow.contains("    runs-on: ubuntu-latest\n"),
        "{workflow}"
    );
    assert!(
        workflow.contains("secrets.TENIR_REGISTRY_AUTH"),
        "{workflow}"
    );
}

/// While this release serves no model, a cluster for models is refused in
/// one sentence, whatever is asked for it, before anything is read.
#[tokio::test]
async fn a_cluster_for_models_is_refused_until_they_are_served() {
    if tenir_charter::models::SERVED {
        return;
    }
    let github = github().await;
    let cluster = cluster().await;
    let machine = Machine::new();
    machine.gh(true);
    let kubeconfig = machine.kubeconfig(&cluster);
    let api = github.uri();
    let why = format!(
        "Tenir {} does not serve models yet, so nothing was changed",
        env!("CARGO_PKG_VERSION")
    );
    for args in [
        &["onboard"][..],
        &["onboard", "--yes"],
        &["onboard", "discover"],
        &["onboard", "next"],
    ] {
        let args = [args, &["--for", "models", "--api", &api]].concat();
        let output = machine.tenir(&args, Some(&kubeconfig));
        let text = both(&output);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {text}");
        assert_eq!(text.trim(), format!("tenir: {why}"), "{args:?}");
    }
    assert_eq!(machine.written(), Vec::<PathBuf>::new());
    assert_eq!(machine.log("gh"), Vec::<String>::new());
    for server in [&github, &cluster] {
        let requests = server.received_requests().await.expect("recorded");
        assert_eq!(requests.len(), 0);
    }
}

/// A cluster with one node for pods and one with an L4.
async fn cluster_with_a_gpu() -> MockServer {
    cluster_with_nodes(|_| {}).await
}

/// The same, with its nodes changed: the first is for pods, the second has the
/// GPU.
async fn cluster_with_nodes(change: impl FnOnce(&mut Vec<Value>)) -> MockServer {
    let mut responses = responses_without_the_platform();
    let nodes = &mut responses["/api/v1/nodes"]["items"];
    nodes[0]["status"]["nodeInfo"]["architecture"] = json!("amd64");
    nodes[0]["status"]["allocatable"] = json!({ "cpu": "7910m", "memory": "30Gi" });
    let mut gpu = nodes[0].clone();
    gpu["metadata"] = json!({ "name": "gpu-1", "labels": {
        "cloud.google.com/gke-accelerator": "nvidia-l4",
        "nvidia.com/gpu.memory": "23034",
        "nvidia.com/cuda.driver-version.full": "580.95.05",
    }});
    gpu["spec"]["taints"] =
        json!([{ "key": "nvidia.com/gpu", "value": "present", "effect": "NoSchedule" }]);
    gpu["status"]["allocatable"] =
        json!({ "cpu": "7910m", "memory": "30Gi", "nvidia.com/gpu": "1" });
    let nodes = nodes.as_array_mut().expect("nodes");
    nodes.push(gpu);
    change(nodes);
    for (path, kind) in [
        ("validatingwebhookconfigurations", "Validating"),
        ("mutatingwebhookconfigurations", "Mutating"),
    ] {
        let none = json!({
            "apiVersion": "admissionregistration.k8s.io/v1",
            "kind": format!("{kind}WebhookConfigurationList"),
            "metadata": {},
            "items": [],
        });
        responses.insert(
            format!("/apis/admissionregistration.k8s.io/v1/{path}"),
            none,
        );
    }
    cluster_answering(responses).await
}

/// The charter that a run wrote into the record.
async fn charter_written(github: &MockServer) -> String {
    let requests = github.received_requests().await.expect("recorded");
    let blobs = bodies(&requests, "POST", "/repos/alice/tenir-record/git/blobs");
    let mut texts = blobs.iter().filter_map(|b| b["content"].as_str());
    let charter = texts.find(|text| text.contains("mayRun:"));
    charter.expect("the charter").to_owned()
}

fn is_for_models(charter: &str) {
    for line in ["type: model", "gpus: { nvidia-l4: 1 }", "memory: 23034Mi"] {
        assert!(charter.contains(line), "{line}: {charter}");
    }
    for word in ["snapshotStorage", "databaseVolume", "type: task"] {
        assert!(!charter.contains(word), "{word}: {charter}");
    }
}

/// From the first line to the record, with nothing of tasks and no registry
/// asked for, and the choices kept for the run after.
#[tokio::test]
async fn a_cluster_for_models_ends_in_a_charter_of_its_gpus() {
    let github = github_taking_the_record().await;
    let cluster = cluster_with_a_gpu().await;
    let mut host = Host::new(&cluster);
    host.machine.models = true;
    let api = github.uri();
    let seen = |args: &[&str]| {
        let output = host.tenir(&[args, &["--api", &api]].concat());
        let text = format!(
            "$ tenir {}\nexit {:?}\n{}",
            args.join(" "),
            output.status.code(),
            both(&output)
        );
        text.replace(&api, "<api>")
            .replace(&host.machine.dir.path().display().to_string(), "<machine>")
            .replace(env!("CARGO_PKG_VERSION"), "<version>")
    };
    let first = ["onboard", "--for", "models", "--context", CONTEXT];
    let mut screens = seen(&[&["onboard", "discover"], &first[1..]].concat());
    // It asks before its first change on GitHub, then is told to go on, with
    // nothing said again.
    for args in [
        &first[..],
        &["onboard", "next"],
        &["onboard", "--yes", "--stop-after", "record"],
        &["onboard", "status"],
    ] {
        screens += "\n";
        screens += &seen(args);
    }
    insta::assert_snapshot!(screens);
    let charter = charter_written(&github).await;
    is_for_models(&charter);
    assert!(
        !charter.lines().any(|l| l.starts_with("registry:")),
        "{charter}"
    );
}

/// Runs `tenir` at a terminal, where `answers` are typed, and gives what the
/// terminal shows.
fn at_a_terminal(mut command: Command, answers: &str) -> (Output, String) {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    use std::io::{Read as _, Write as _};
    use std::os::unix::ffi::OsStrExt as _;
    let ours = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("a terminal");
    grantpt(&ours).expect("granted");
    unlockpt(&ours).expect("unlocked");
    let name = ptsname(&ours, Vec::new()).expect("a name");
    let theirs = std::fs::File::options()
        .read(true)
        .write(true)
        .open(std::ffi::OsStr::from_bytes(name.as_bytes()))
        .expect("the other end");
    let mut ours = std::fs::File::from(ours);
    ours.write_all(answers.as_bytes()).expect("typed");
    command
        .stdin(theirs.try_clone().expect("a copy"))
        .stdout(theirs);
    let child = command
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("tenir runs");
    // The command holds the other end too, until it is dropped.
    drop(command);
    let shown = std::thread::spawn(move || {
        let mut shown = Vec::new();
        let mut part = [0; 4096];
        // Linux ends a terminal nobody holds with an error, macOS with nothing.
        while let Ok(read @ 1..) = ours.read(&mut part) {
            shown.extend_from_slice(&part[..read]);
        }
        String::from_utf8_lossy(&shown).into_owned()
    });
    let output = child.wait_with_output().expect("tenir ends");
    (output, shown.join().expect("what is shown"))
}

/// A run that nobody could answer goes by tasks. A person who then answers
/// `models` gets what the flag gives: the cluster is read again, for models,
/// and the record is written for them. `--yes` asks nothing.
#[tokio::test]
async fn a_purpose_answered_after_a_run_for_tasks_reads_the_cluster_again() {
    let question = "This cluster has GPU nodes. What is it for, tasks or models?";
    let github = github_taking_the_record().await;
    let registry = registry().await;
    let cluster = cluster_with_a_gpu().await;
    let mut host = Host::new(&cluster);
    host.machine.models = true;
    let api = github.uri();
    let named = format!("localhost:{}/tenir", registry.address().port());
    let run = |args: &[&str], answers: &str| {
        let args = [&["onboard", "--api", &api], args].concat();
        let command = host.machine.command(&args, Some(&host.kubeconfig));
        let (output, shown) = at_a_terminal(command, answers);
        (output.status.code(), format!("{shown}{}", both(&output)))
    };
    let (_, said) = run(
        &[
            "--yes",
            "--context",
            CONTEXT,
            "--registry",
            &named,
            "--stop-after",
            "team",
        ],
        "",
    );
    assert!(!said.contains(question), "{said}");
    let mut state = host.state();
    assert_eq!(state["chosen"].get("purpose"), None, "{state:#}");
    // As a run for tasks leaves it once it read the cluster.
    state["done"]["preflight"] = json!({ "at": "2026-11-20T00:00:00Z" });
    state["chosen"]["context"] = json!(CONTEXT);
    state["chosen"]["databaseVolume"] = json!({ "size": "10Gi" });
    // The registry of tasks, whose Secret is not there: models need neither.
    state["chosen"]["registry"] = json!(named);
    state["chosen"]["registryNames"] = json!({ "push": "acme-push" });
    let file = host.machine.path("tenir/onboard/tenir.json");
    std::fs::write(file, state.to_string()).expect("the state");

    let (code, said) = run(&["--stop-after", "record"], "models\ny\n");
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(said.matches(question).count(), 1, "{said}");
    assert!(said.contains("nvidia-l4: 1 node with 1 GPU."), "{said}");
    is_for_models(&charter_written(&github).await);
    let state = host.state();
    assert_eq!(state["chosen"]["purpose"], "models");
    for of_tasks in ["databaseVolume", "registry", "registryNames"] {
        assert_eq!(state["chosen"].get(of_tasks), None, "{state:#}");
    }
}

/// The purpose changes by its flag until the record is written, both ways, and
/// what was read for one is not kept for the other.
#[tokio::test]
async fn a_purpose_changes_by_its_flag_until_the_record_is_there() {
    let github = github_taking_the_record().await;
    let cluster = cluster_with_a_gpu().await;
    let mut host = Host::new(&cluster);
    host.machine.models = true;
    let api = github.uri();
    let run = |args: &[&str]| host.tenir(&[&["onboard", "--yes", "--api", &api], args].concat());
    let models = ["--for", "models", "--context", CONTEXT, "--stop-after"];
    let output = run(&[&models[..], &["preflight"]].concat());
    assert_eq!(output.status.code(), Some(0), "{}", both(&output));
    assert_eq!(
        host.state()["chosen"]["models"]["now"]["nvidia-l4"]["gpus"],
        1
    );
    // Tasks need a registry, so this run waits for one, and the next one, with
    // no flag, still goes on for tasks.
    for args in [&["--for", "tasks"][..], &[]] {
        let output = run(args);
        let text = both(&output);
        assert_eq!(output.status.code(), Some(2), "{text}");
        assert!(text.contains("it needs registry.named"), "{text}");
    }
    let state = host.state();
    assert_eq!(state["chosen"].get("models"), None, "{state:#}");
    assert_eq!(state["done"].get("preflight"), None, "{state:#}");
    let output = run(&[&models[..], &["record"]].concat());
    assert_eq!(output.status.code(), Some(0), "{}", both(&output));
    is_for_models(&charter_written(&github).await);
    let refused = both(&run(&["--for", "tasks"]));
    assert!(
        refused.contains("says what the cluster is for already"),
        "{refused}"
    );
}

/// What `--for` says is kept also where the first step waits already.
#[tokio::test]
async fn what_the_cluster_is_for_is_kept_before_any_step_is_done() {
    let cluster = cluster_with_a_gpu().await;
    let mut host = Host::new(&cluster);
    host.machine.models = true;
    host.machine.gh(false);
    for args in [&["--for", "models"][..], &[]] {
        let api = ["--yes", "--api", "http://127.0.0.1:9"];
        let output = host.tenir(&[&["onboard"][..], &api, args].concat());
        let text = both(&output);
        assert_eq!(output.status.code(), Some(2), "{text}");
        assert!(text.contains("0 of 15 steps done"), "{args:?}: {text}");
        assert!(text.contains("gh auth login"), "{text}");
    }
}

/// Where the nodes leave something open, the last line but one is the command
/// that goes on, ready to paste, and no other is named.
#[tokio::test]
async fn a_run_that_waits_for_the_gpus_says_what_to_run() {
    let github = github().await;
    let label = |node: &mut Value, label: &str| {
        let labels = node["metadata"]["labels"].as_object_mut();
        labels.expect("labels").remove(label);
    };
    let clusters = [
        cluster_with_nodes(|nodes| nodes.truncate(1)).await,
        cluster_with_nodes(|nodes| label(&mut nodes[1], "nvidia.com/gpu.memory")).await,
        cluster_with_nodes(|nodes| {
            let taints = nodes[1]["spec"]["taints"].as_array_mut().expect("taints");
            taints.push(json!({ "key": "dedicated", "value": "ml", "effect": "NoSchedule" }));
        })
        .await,
    ];
    let mut screens = Vec::new();
    for cluster in &clusters {
        let mut host = Host::new(cluster);
        host.machine.models = true;
        let output = host.tenir(&[
            "onboard",
            "--for",
            "models",
            "--yes",
            "--context",
            CONTEXT,
            "--api",
            &github.uri(),
        ]);
        let text = both(&output);
        assert_eq!(output.status.code(), Some(2), "{text}");
        let from = text.find("Step 5 of 14").expect("the step");
        let folder = host.machine.dir.path().display().to_string();
        screens.push(text[from..].replace(&folder, "<machine>"));
    }
    insta::assert_snapshot!(screens.join("\n"));
}

/// A record that holds a charter for tasks is not taken for one for models.
#[tokio::test]
async fn a_charter_of_the_other_purpose_is_refused_with_what_to_do() {
    let github = github_taking_the_record().await;
    let cluster = cluster_with_a_gpu().await;
    let mut host = Host::new(&cluster);
    host.machine.models = true;
    let there = host.machine.path("there");
    let init = ["init", "--cluster", "tenir", "--ops", "alice", "--dir"];
    let output = host.tenir(&[&init[..], &[there.to_str().expect("a path")]].concat());
    assert!(output.status.success(), "{}", both(&output));
    let charter = std::fs::read_to_string(there.join("charter/tenir.yaml")).expect("the charter");
    for (at, body) in [
        (
            "",
            json!({ "private": true, "default_branch": "main", "permissions": { "admin": true } }),
        ),
        (
            "/contents/charter/tenir.yaml",
            json!({ "content": base64_of(&charter) }),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/repos/alice/tenir-record{at}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&github)
            .await;
    }
    let args = ["--for", "models", "--yes", "--context", CONTEXT];
    let to = ["--stop-after", "record", "--api", &github.uri()];
    let output = host.tenir(&[&["onboard"][..], &args, &to].concat());
    let text = both(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(
        text.contains("alice/tenir-record holds a charter of tenir for tasks: run again with --for tasks, or choose another name with --record"),
        "{text}"
    );
    assert_eq!(host.state()["done"].get("record"), None);
}

/// The last screen, after the steps that need clicks and a keeper, where the
/// node without a GPU is a small one.
#[tokio::test]
async fn a_cluster_for_models_ends_with_what_comes_next() {
    let github = github_taking_the_record().await;
    let cluster = cluster_with_nodes(|nodes| {
        nodes[0]["status"]["allocatable"] = json!({ "cpu": "1930m", "memory": "4Gi" });
    })
    .await;
    let mut host = Host::new(&cluster);
    host.machine.models = true;
    let api = github.uri();
    let run = |args: &[&str]| host.tenir(&[&["onboard", "--yes", "--api", &api], args].concat());
    let first = ["--for", "models", "--context", CONTEXT];
    let output = run(&[&first[..], &["--stop-after", "record"]].concat());
    assert_eq!(output.status.code(), Some(0), "{}", both(&output));
    let mut state = host.state();
    let at = json!({ "at": "2026-11-28T00:00:00Z" });
    for step in [
        "verify-app",
        "verify-install",
        "tenir-app",
        "tenir-install",
        "images",
        "gate",
        "install",
    ] {
        state["done"][step] = at.clone();
    }
    let app = |id: u64, slug: &str| json!({ "id": id, "slug": slug, "clientId": format!("Iv23li{id}"), "installationId": 186_604_145, "keyFile": "/nowhere/key.pem" });
    state["apps"] = json!({
        "verify": app(VERIFY_APP, "tenir-verify-alice"),
        "tenir": app(5_957_378, "tenir-alice"),
    });
    let file = host.machine.path("tenir/onboard/tenir.json");
    std::fs::write(file, state.to_string()).expect("the state");
    let output = run(&[]);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    let from = text.find("Every step is done.").expect("the end");
    insta::assert_snapshot!(&text[from..]);
}

/// The step `images` of a cluster for models waits for what models run on.
#[tokio::test]
async fn the_step_images_of_a_cluster_for_models_asks_for_its_own() {
    let mut images = Images::with_mirror(Source::Serves, registry().await).await;
    images.sample.host.machine.models = true;
    images.sample.change_state(|state| {
        state["chosen"]["purpose"] = json!("models");
        state["chosen"]["models"] = json!({ "gpus": { "nvidia-l4": {
            "nodes": { "cloud.google.com/gke-accelerator": "nvidia-l4" },
            "memory": "23034Mi", "perNode": 1, "cpuPerGpu": "6", "memoryPerGpu": "19Gi",
        }}});
    });
    let ran = parsed(&images.run());
    assert_eq!(ran["stopped"]["step"], "images", "{ran:#}");
    let why = ran["stopped"]["why"].as_str().unwrap_or_default();
    assert!(
        why.contains("/llmisvc-controller:") && !why.contains("/atelet:"),
        "{why}"
    );
    assert!(why.contains(" --charter lab.yaml"), "{why}");
}

/// `tenir init` says which of the nodes in the report its charter leaves out.
#[tokio::test]
async fn an_init_from_a_report_says_what_it_leaves_out() {
    let cluster = cluster_with_nodes(|nodes| {
        let mut held = nodes[1].clone();
        held["metadata"]["name"] = json!("gpu-2");
        held["spec"]["unschedulable"] = json!(true);
        nodes.push(held);
    })
    .await;
    let mut host = Host::new(&cluster);
    host.machine.models = true;
    let report = host.tenir(&["preflight", "--json", "--context", CONTEXT]);
    let file = host.machine.path("report.json");
    std::fs::write(&file, &report.stdout).expect("the report");
    let file = file.to_str().expect("a path");
    let into = host.machine.path("record");
    let into = into.to_str().expect("a path");
    let output = host.tenir(&[
        "init",
        "--cluster",
        "lab",
        "--ops",
        "alice",
        "--for",
        "models",
        "--from-preflight",
        file,
        "--dir",
        into,
    ]);
    let text = both(&output);
    assert!(output.status.success(), "{text}\n{}", both(&report));
    assert!(text.contains("\nnvidia-l4: 1 node with 1 GPU"), "{text}");
    assert!(text.contains("\nLeft out: gpu-2 is cordoned."), "{text}");
}
