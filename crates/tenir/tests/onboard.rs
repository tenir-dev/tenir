// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir onboard` against stand-ins: of `docker` and `gh` on the PATH, of
//! GitHub's API, of a cluster that answers a read-only account, and of a
//! registry. `discover` sends no request that writes, runs no program but
//! the reads, and leaves nothing on the machine; the plan lists every step,
//! and a run records the choices and goes on from where it stopped.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The token the stand-in `gh` gives, shaped as GitHub's are.
const TOKEN: &str = "gho_StandInTokenNeverToBePrinted000000000";
const RECORDED_CLUSTER: &str =
    include_str!("../../tenir-cluster/tests/fixtures/ax-e2e/responses.json");

const ENOUGH: &str = r#"{"ServerVersion":"29.9.2","MemTotal":25159090176,"NCPU":10,"KernelVersion":"6.18.60-0-virt","Architecture":"aarch64","OperatingSystem":"Alpine Linux v3.24"}"#;
const ONE_CONTEXT: &str = r#"{"Current":true,"Description":"Rancher Desktop moby context","DockerEndpoint":"unix:///nowhere/docker.sock","Error":"","Name":"rancher-desktop"}"#;

/// What the stand-in `docker` answers: (stdout, stderr, exit status).
struct Docker {
    contexts: String,
    info: (String, String, i32),
    ps: (String, String, i32),
}

impl Docker {
    fn answering(ps: &str) -> Self {
        Self {
            contexts: ONE_CONTEXT.to_owned(),
            info: (ENOUGH.to_owned(), String::new(), 0),
            ps: (ps.to_owned(), String::new(), 0),
        }
    }
}

/// A machine: a PATH holding stand-ins alone, a HOME, and Tenir's folder.
struct Machine {
    dir: TempDir,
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
        Self { dir }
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

    fn docker(&self, docker: &Docker) {
        let answer = |(out, err, code): &(String, String, i32)| {
            format!(
                "printf '%s\\n' {} ; printf '%s\\n' {} >&2 ; exit {code}",
                quoted(out),
                quoted(err)
            )
        };
        self.script(
            "docker",
            &format!(
                "for word in \"$@\"; do\n  case \"$word\" in\n    ls) printf '%s\\n' {} ; exit 0 ;;\n    info) {} ;;\n    ps) {} ;;\n  esac\ndone\nexit 2\n",
                quoted(&docker.contexts),
                answer(&docker.info),
                answer(&docker.ps)
            ),
        );
    }

    fn gh(&self, signed_in: bool) {
        let token = if signed_in {
            format!("printf '%s\\n' {}; exit 0", quoted(TOKEN))
        } else {
            "printf 'no oauth token found for github.com\\n' >&2; exit 1".to_owned()
        };
        self.script(
            "gh",
            &format!(
                "case \"$1\" in\n  --version) printf 'gh version 2.105.0 (stand-in)\\n'; exit 0 ;;\n  auth) {token} ;;\nesac\nexit 2\n"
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
        let mut command = Command::new(env!("CARGO_BIN_EXE_tenir"));
        command
            .args(args)
            .env_clear()
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("TENIR_HOME", self.path("tenir"));
        if let Some(kubeconfig) = kubeconfig {
            command.env("KUBECONFIG", kubeconfig);
        }
        command.output().expect("tenir runs")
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
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-oauth-scopes", "repo, read:org, gist, workflow")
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

/// A cluster that answers the recorded responses of a kind cluster, to
/// GETs alone.
async fn cluster() -> MockServer {
    let server = MockServer::start().await;
    let responses: serde_json::Map<String, Value> =
        serde_json::from_str(RECORDED_CLUSTER).expect("recorded responses");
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
    server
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
    let port = registry.address().port();
    let ps = format!(
        "{}\n{}",
        r#"{"Image":"kindest/node:v1.37.0","Labels":"io.x-k8s.kind.cluster=tenir,io.x-k8s.kind.role=control-plane","Names":"tenir-control-plane","Networks":"kind","Ports":"127.0.0.1:61234->6443/tcp","State":"running"}"#,
        format!(
            r#"{{"Image":"registry:3","Labels":"","Names":"kind-registry","Networks":"bridge,kind","Ports":"127.0.0.1:{port}->5000/tcp","State":"running"}}"#
        )
    );
    machine.docker(&Docker::answering(&ps));
    machine.gh(true);
    let kubeconfig = machine.kubeconfig(&cluster);

    let output = machine.tenir(
        &["onboard", "discover", "--json", "--api", &github.uri()],
        Some(&kubeconfig),
    );
    let report = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{report:#}");
    for id in [
        "machine.docker",
        "machine.memory",
        "machine.cpus",
        "machine.kernel",
        "machine.architecture",
        "github.cli",
        "github.scopes",
        "github.owner",
        "github.rulesets",
        "cluster.kind",
        "cluster.preflight",
        "registry.kind",
    ] {
        assert_eq!(finding(&report, id)["status"], "found", "{id}: {report:#}");
    }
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

    // No request that writes reached GitHub, the cluster or the registry.
    only_reads(&github, "GitHub").await;
    only_reads(&cluster, "the cluster").await;
    only_reads(&registry, "the registry").await;
    // The programs ran their reads alone.
    for line in machine.log("docker") {
        assert!(
            [
                "context ls --format {{json .}}",
                "info --format {{json .}}",
                "ps -a --no-trunc --format {{json .}}"
            ]
            .contains(&line.as_str()),
            "docker {line}"
        );
    }
    for line in machine.log("gh") {
        assert!(
            ["--version", "auth token --hostname github.com"].contains(&line.as_str()),
            "gh {line}"
        );
    }
    assert!(machine.log("docker").len() >= 3 && machine.log("gh").len() == 2);
    // And nothing was written on the machine: no state, no folder.
    assert_eq!(machine.written(), Vec::<PathBuf>::new());
    assert_eq!(report["state"]["exists"], false);
    assert!(
        !stdout(&output).contains(TOKEN),
        "the token is never printed"
    );

    // The text says the same.
    let output = machine.tenir(
        &["onboard", "discover", "--api", &github.uri()],
        Some(&kubeconfig),
    );
    let text = stdout(&output);
    assert!(
        text.contains("  found    tenir preflight on kind-tenir: "),
        "{text}"
    );
    assert!(text.contains("  missing  alice/tenir-record is not there yet.\n           next: the step record creates it, private\n"), "{text}");
    assert!(!text.contains(TOKEN));
    assert_eq!(machine.written(), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn docker_stopped_is_named_with_its_fix() {
    let github = github().await;
    let machine = Machine::new();
    let refused = "Cannot connect to the Docker daemon at unix:///nowhere/docker.sock. Is the docker daemon running?";
    machine.docker(&Docker {
        contexts: ONE_CONTEXT.to_owned(),
        info: (
            r#"{"ServerVersion":"","ServerErrors":null}"#.to_owned(),
            refused.to_owned(),
            1,
        ),
        ps: (String::new(), refused.to_owned(), 1),
    });
    machine.gh(true);
    let output = machine.tenir(&["onboard", "discover", "--api", &github.uri()], None);
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(
        text.contains(&format!(
            "  missing  Docker does not answer through the context rancher-desktop: {refused}\n           fix: start Rancher Desktop, then run tenir onboard discover again\n"
        )),
        "{text}"
    );
    assert!(
        text.contains("Fix first:\n  machine.docker: start Rancher Desktop"),
        "{text}"
    );
    assert!(text.contains("Waits on machine.docker"), "{text}");

    let output = machine.tenir(
        &["onboard", "discover", "--json", "--api", &github.uri()],
        None,
    );
    let report = parsed(&output);
    let docker = finding(&report, "machine.docker");
    assert_eq!(docker["status"], "missing");
    assert_eq!(docker["fixBy"], "person");
    assert_eq!(finding(&report, "machine.memory")["status"], "unknown");
}

#[tokio::test]
async fn gh_signed_out_is_named_with_its_fix() {
    let machine = Machine::new();
    machine.docker(&Docker::answering(""));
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
    assert_eq!(output.status.code(), Some(1));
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
async fn with_only_docker_and_gh_every_step_is_planned_and_a_run_goes_on_from_where_it_stopped() {
    let github = github().await;
    let machine = Machine::new();
    machine.docker(&Docker::answering(""));
    machine.gh(true);
    let api = github.uri();

    let output = machine.tenir(&["onboard", "discover", "--json", "--api", &api], None);
    let report = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{report:#}");
    let steps = report["plan"]["steps"].as_array().expect("steps");
    assert_eq!(
        ids(&report["plan"]["steps"]),
        [
            "owner",
            "repository",
            "cluster",
            "team",
            "kind-cluster",
            "record",
            "verify-app",
            "verify-install",
            "tenir-app",
            "tenir-install",
            "runner",
            "gate",
            "images",
            "install",
            "context",
            "sample",
            "build",
            "kept",
        ]
    );
    assert_eq!(steps.iter().filter(|s| s["by"] == "click").count(), 4);
    assert_eq!(steps.iter().filter(|s| s["by"] == "choose").count(), 4);
    assert!(
        steps
            .iter()
            .all(|s| s["by"] == "choose" || s["built"] == false)
    );
    assert_eq!(report["plan"]["chosen"]["owner"], "alice");
    assert_eq!(report["plan"]["chosen"]["repository"], "tenir-record");
    assert_eq!(report["plan"]["chosen"]["cluster"], "tenir");
    assert_eq!(report["plan"]["chosen"]["team"], "growth");
    assert_eq!(machine.written(), Vec::<PathBuf>::new());

    // A run records the four choices, then stops at the first step this release cannot run.
    let output = machine.tenir(&["onboard", "--json", "--api", &api], None);
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(1), "{ran:#}");
    assert_eq!(
        ids(&ran["done"]),
        ["owner", "repository", "cluster", "team"]
    );
    assert_eq!(ran["stopped"]["step"], "kind-cluster");
    assert_eq!(ran["stopped"]["reason"], "not-built");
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
    assert_eq!(report["plan"]["steps"][0]["id"], "kind-cluster");
    assert_eq!(report["plan"]["steps"][0]["number"], 5);
    assert_eq!(report["plan"]["steps"].as_array().expect("steps").len(), 14);
    // And a run goes on from there, doing nothing again.
    let output = machine.tenir(&["onboard", "--json", "--api", &api], None);
    let ran = parsed(&output);
    assert_eq!(ids(&ran["done"]), Vec::<String>::new());
    assert_eq!(ran["stopped"]["step"], "kind-cluster");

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
        text.contains("Step 5 of 18, kind-cluster (tenir): Create the kind cluster tenir"),
        "{text}"
    );
    assert!(
        text.contains("This release of tenir cannot run this step yet"),
        "{text}"
    );
    only_reads(&github, "GitHub").await;
}
