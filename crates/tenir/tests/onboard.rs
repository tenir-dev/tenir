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
        // What `gh secret set` reads on its standard input, kept.
        let secret = quoted(&self.path("gh-secret").display().to_string());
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
        let mut command = Command::new(env!("CARGO_BIN_EXE_tenir"));
        command
            .args(args)
            .env_clear()
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("TENIR_HOME", self.path("tenir"))
            // A test never fetches kind from GitHub, even with a step broken.
            .env("TENIR_KIND_RELEASES", "http://127.0.0.1:9");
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
    let node = r#"{"Image":"kindest/node:v1.37.0","Labels":"io.x-k8s.kind.cluster=tenir,io.x-k8s.kind.role=control-plane","Names":"tenir-control-plane","Networks":"kind","Ports":"127.0.0.1:61234->6443/tcp","State":"running"}"#;
    let ps = format!(
        r#"{node}
{{"Image":"registry:3","Labels":"","Names":"kind-registry","Networks":"bridge,kind","Ports":"127.0.0.1:{port}->5000/tcp","State":"running"}}"#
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
    assert_eq!(output.status.code(), Some(2), "{text}");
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

    // A run records the four choices, then stops at the kind cluster, which asks first.
    let output = machine.tenir(&["onboard", "--json", "--api", &api], None);
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(2), "{ran:#}");
    assert_eq!(
        ids(&ran["done"]),
        ["owner", "repository", "cluster", "team"]
    );
    assert_eq!(ran["stopped"]["step"], "kind-cluster");
    assert_eq!(ran["stopped"]["reason"], "waits");
    assert!(
        ran["stopped"]["why"]
            .as_str()
            .is_some_and(|w| w.starts_with("it asks first: Create the kind cluster tenir")),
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
    assert_eq!(report["plan"]["steps"][0]["id"], "kind-cluster");
    assert_eq!(report["plan"]["steps"][0]["number"], 5);
    assert_eq!(report["plan"]["steps"].as_array().expect("steps").len(), 15);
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
    assert!(text.contains("4 of 19 steps done"), "{text}");
    assert!(
        text.contains("Step 5 of 19, kind-cluster (by tenir): Create the kind cluster tenir"),
        "{text}"
    );
    assert!(
        text.contains(
            "It waits on you: it asks first: Create the kind cluster tenir and its registry in Docker, after fetching kind v0.33.0 from GitHub"
        ),
        "{text}"
    );
    only_reads(&github, "GitHub").await;
}

/// The kind cluster's stand-ins: `docker` and `kind` that keep what they
/// made as files in `made/`, a cluster that answers `kubeconfig` once kind
/// has written it, and a registry on `port`.
struct KindMachine {
    machine: Machine,
    kubeconfig: PathBuf,
}

const REGISTRY_IMAGE: &str =
    "registry:3@sha256:82f6ff4a7f982960c8aa51617fea3aabc485df6e55cce80d22deb1de36f1bc3c";
const NODE_IMAGE: &str =
    "kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5";
const RUNNER_IMAGE: &str = "tenir-onboard-runner:2.338.2-gh2.105.0";
/// The runner's container, as `docker ps` lists it once started.
const RUNNER_CONTAINER: &str = r#"{"Image":"tenir-onboard-runner:2.338.2-gh2.105.0","Labels":"dev.tenir.onboard.cluster=tenir","Names":"tenir-tenir-runner","Networks":"tenir","Ports":"","State":"running"}"#;
/// A container of the runner's name that onboarding did not make.
const FOREIGN_CONTAINER: &str = r#"{"Image":"ghcr.io/actions/actions-runner:2.338.2","Labels":"","Names":"tenir-tenir-runner","Networks":"bridge","Ports":"","State":"running"}"#;

impl KindMachine {
    fn new(cluster: &MockServer, port: u16) -> Self {
        let machine = Machine::new();
        let made = machine.path("made");
        std::fs::create_dir_all(&made).expect("made");
        let made = made.display().to_string();
        let kubeconfig = machine.path("kubeconfig");
        let registry = format!(
            r#"{{"Image":"{REGISTRY_IMAGE}","Labels":"dev.tenir.onboard.cluster=tenir","Names":"tenir-registry","Networks":"NETS","Ports":"127.0.0.1:{port}->5000/tcp, [::1]:{port}->5000/tcp","State":"running"}}"#
        );
        let node = r#"{"Image":"kindest/node:v1.37.0","Labels":"io.x-k8s.kind.cluster=tenir,io.x-k8s.kind.role=control-plane","Names":"tenir-control-plane","Networks":"tenir","Ports":"127.0.0.1:61234->6443/tcp","State":"running"}"#;
        let docker = r#"D=@MADE@
if [ "$1" = "--context" ]; then shift 2; fi
case "$1" in
  context) printf '%s\n' @CONTEXTS@; exit 0 ;;
  info) printf '%s\n' @INFO@; exit 0 ;;
  ps)
    if [ -f "$D/registry" ] && [ ! -f "$D/registry-removed" ]; then
      nets=bridge; [ -f "$D/connected" ] && nets=bridge,tenir
      line=@REGISTRY@
      printf '%s\n' "${line%%NETS*}$nets${line#*NETS}"
    fi
    if [ -f "$D/cluster" ] && [ ! -f "$D/deleted" ]; then printf '%s\n' @NODE@; fi
    if [ -f "$D/runner" ] && [ ! -f "$D/runner-removed" ]; then printf '%s\n' @RUNNER@; fi
    if [ -f "$D/foreign-runner" ]; then printf '%s\n' @FOREIGN@; fi
    exit 0 ;;
  image)
    if [ -f "$D/image" ]; then while IFS= read -r line; do printf '%s\n' "$line"; done < "$D/image"; exit 0; fi
    printf 'Error response from daemon: No such image\n' >&2; exit 1 ;;
  build)
    last=; for word in "$@"; do last=$word; done
    if [ -d "$last" ]; then
      while IFS= read -r line || [ -n "$line" ]; do printf '%s\n' "$line"; done < "$last/Dockerfile" > "$D/echo-Dockerfile"
      while IFS= read -r line || [ -n "$line" ]; do printf '%s\n' "$line"; done < "$last/agent" > "$D/echo-agent"
      if [ -x "$last/agent" ]; then : > "$D/echo-agent-runnable"; fi
      printf '%s\n' "$*" > "$D/echo-build"
      exit 0
    fi
    label=; take=
    for word in "$@"; do
      if [ "$take" = 1 ]; then label=$word; take=; fi
      if [ "$word" = --label ]; then take=1; fi
    done
    while IFS= read -r line || [ -n "$line" ]; do printf '%s\n' "$line"; done > "$D/dockerfile"
    printf '{"%s":"%s"}\n' "${label%%=*}" "${label#*=}" > "$D/image"
    exit 0 ;;
  run)
    case " $* " in
      *" --rm "*) printf '102\n'; exit 0 ;;
      *" --name tenir-tenir-runner "*) : > "$D/runner"; printf 'c0de\n'; exit 0 ;;
    esac
    : > "$D/registry"; printf 'f00d\n'; exit 0 ;;
  exec)
    if [ "$2" = "-i" ]; then while IFS= read -r line; do printf '%s\n' "$line" >> "$D/hosts.toml"; done; fi
    exit 0 ;;
  network)
    if [ "$2" = "connect" ]; then : > "$D/connected"; else : > "$D/network-removed"; fi
    exit 0 ;;
  rm)
    if [ "$3" = tenir-tenir-runner ]; then : > "$D/runner-removed"; else : > "$D/registry-removed"; fi
    exit 0 ;;
  start) exit 0 ;;
  push) printf '%s\n' "$2" >> "$D/pushed"; exit 0 ;;
esac
exit 2
"#
        .replace("@MADE@", &quoted(&made))
        .replace("@CONTEXTS@", &quoted(ONE_CONTEXT))
        .replace("@INFO@", &quoted(ENOUGH))
        .replace("@REGISTRY@", &quoted(&registry))
        .replace("@NODE@", &quoted(node))
        .replace("@RUNNER@", &quoted(RUNNER_CONTAINER))
        .replace("@FOREIGN@", &quoted(FOREIGN_CONTAINER));
        machine.script("docker", &docker);
        let config = json!({
            "apiVersion": "v1", "kind": "Config",
            "clusters": [{ "name": "kind-tenir", "cluster": { "server": cluster.uri() } }],
            "contexts": [{ "name": "kind-tenir", "context": { "cluster": "kind-tenir", "user": "kind-tenir" } }],
            "users": [{ "name": "kind-tenir", "user": { "token": "the-person-s-own" } }],
            "current-context": "kind-tenir",
        })
        .to_string();
        let kind = r#"D=@MADE@
printf 'env network=%s context=%s\n' "$KIND_EXPERIMENTAL_DOCKER_NETWORK" "$DOCKER_CONTEXT" >> "$D/kind-env"
case "$1" in
  version) printf 'kind v0.33.0 go1.26.7 test/arch\n'; exit 0 ;;
  create) : > "$D/cluster"; printf '%s\n' @CONFIG@ > "$KUBECONFIG"; exit 0 ;;
  get) printf 'tenir-control-plane\n'; exit 0 ;;
  delete)
    : > "$D/deleted"
    if [ -f "$D/runner-removed" ]; then : > "$D/runner-first"; fi
    exit 0 ;;
esac
exit 2
"#
        .replace("@MADE@", &quoted(&made))
        .replace("@CONFIG@", &quoted(&config));
        machine.script("kind", &kind);
        machine.gh(true);
        Self {
            machine,
            kubeconfig,
        }
    }

    fn tenir(&self, args: &[&str]) -> Output {
        self.machine.tenir(args, Some(&self.kubeconfig))
    }

    fn made(&self, name: &str) -> bool {
        self.machine.path("made").join(name).exists()
    }

    fn state(&self) -> Value {
        let text = std::fs::read_to_string(self.machine.path("tenir/onboard/tenir.json"))
            .expect("the state");
        serde_json::from_str(&text).expect("JSON")
    }
}

/// The recorded kind cluster, whose node is not Ready at first; and the
/// ConfigMap that documents the registry, applied.
async fn kind_cluster() -> MockServer {
    kind_cluster_ready(false).await
}

/// The same, with the node Ready from the start when `ready`.
async fn kind_cluster_ready(ready: bool) -> MockServer {
    let server = MockServer::start().await;
    if !ready {
        not_ready_first(&server).await;
    }
    applied(&server).await;
    recorded_nodes_ready(&server).await;
    server
}

async fn not_ready_first(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/v1/nodes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "apiVersion": "v1", "kind": "NodeList",
            "items": [{
                "metadata": { "name": "tenir-control-plane" },
                "spec": { "taints": [{ "key": "node.kubernetes.io/not-ready", "effect": "NoSchedule" }] },
                "status": { "conditions": [{ "type": "Ready", "status": "False" }] },
            }],
        })))
        .up_to_n_times(1)
        .mount(server)
        .await;
}

async fn applied(server: &MockServer) {
    Mock::given(method("PATCH"))
        .and(path(
            "/api/v1/namespaces/kube-public/configmaps/local-registry-hosting",
        ))
        .and(query_param("fieldManager", "tenir"))
        .and(query_param("force", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "apiVersion": "v1", "kind": "ConfigMap",
            "metadata": { "name": "local-registry-hosting", "namespace": "kube-public" },
        })))
        .mount(server)
        .await;
}

async fn recorded_nodes_ready(server: &MockServer) {
    let mut responses: serde_json::Map<String, Value> =
        serde_json::from_str(RECORDED_CLUSTER).expect("recorded responses");
    // The recording keeps what the collectors read; the wait reads Ready too.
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
            .mount(server)
            .await;
    }
}

fn lines_with(log: &[String], needle: &str) -> usize {
    log.iter().filter(|l| l.contains(needle)).count()
}

/// A machine with the kind cluster's stand-ins, GitHub's, the cluster's and
/// the registry's, and the run's arguments, with and without `--yes`.
struct Kind {
    host: KindMachine,
    github: MockServer,
    cluster: MockServer,
    _registry: MockServer,
    port: String,
    api: String,
}

impl Kind {
    /// Without `workflow`, so the run stops at the record, which needs it.
    async fn new() -> Self {
        let github = github_with("repo, read:org, gist").await;
        let cluster = kind_cluster().await;
        let registry = registry().await;
        let port = registry.address().port().to_string();
        let host = KindMachine::new(&cluster, registry.address().port());
        let api = github.uri();
        Self {
            host,
            github,
            cluster,
            _registry: registry,
            port,
            api,
        }
    }

    fn run(&self, yes: bool) -> Output {
        let mut args = vec![
            "onboard",
            "--json",
            "--api",
            &self.api,
            "--registry-port",
            &self.port,
        ];
        if yes {
            args.push("--yes");
        }
        self.host.tenir(&args)
    }

    /// The kind cluster made, with the person's word.
    fn made(&self) -> Value {
        let output = self.run(true);
        let ran = parsed(&output);
        assert_eq!(
            ids(&ran["done"]),
            ["owner", "repository", "cluster", "team", "kind-cluster"],
            "{ran:#}"
        );
        ran
    }
}

#[tokio::test]
async fn the_kind_cluster_waits_for_the_person_s_word() {
    let kind = Kind::new().await;
    let output = kind.run(false);
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(2), "{ran:#}");
    assert_eq!(ran["stopped"]["step"], "kind-cluster");
    assert_eq!(ran["stopped"]["reason"], "waits");
    assert!(
        ran["stopped"]["why"]
            .as_str()
            .is_some_and(|w| w.starts_with(
                "it asks first: Create the kind cluster tenir and its registry in Docker?"
            )),
        "the kind on the PATH is used, so nothing is fetched: {ran:#}"
    );
    assert!(!kind.host.made("registry") && !kind.host.made("cluster"));
    assert_eq!(lines_with(&kind.host.machine.log("kind"), "create"), 0);
    assert_eq!(lines_with(&kind.host.machine.log("docker"), " run "), 0);
}

#[tokio::test]
async fn the_kind_cluster_is_made_as_the_script_makes_it() {
    let kind = Kind::new().await;
    let port = &kind.port;
    let ran = kind.made();
    assert_eq!(ran["stopped"]["step"], "record");
    assert_eq!(ran["stopped"]["reason"], "waits");
    assert_eq!(ran["stopped"]["why"], "it needs github.scopes fixed first");
    let docker = kind.host.machine.log("docker");
    let at = |needle: &str| {
        docker
            .iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("docker {needle}: {docker:#?}"))
    };
    let started = at(&format!(
        "--context rancher-desktop run -d --restart=always --label dev.tenir.onboard.cluster=tenir -p 127.0.0.1:{port}:5000 -p [::1]:{port}:5000 --network bridge --name tenir-registry {REGISTRY_IMAGE}"
    ));
    let arp = at("exec tenir-control-plane sysctl -q net.ipv4.conf.all.proxy_arp=1");
    let ndp = at("exec tenir-control-plane sysctl -q -e net.ipv6.conf.all.proxy_ndp=1");
    let hosts = at(&format!(
        "exec -i tenir-control-plane sh -c mkdir -p \"$1\" && cp /dev/stdin \"$1/$2\" sh /etc/containerd/certs.d/localhost:{port} hosts.toml"
    ));
    let connected = at("network connect --alias kind-registry tenir tenir-registry");
    assert!(started < arp && arp < ndp && ndp < hosts && hosts < connected);
    let log = kind.host.machine.log("kind");
    let config = kind.host.machine.path("tenir/tools/kind-config.yaml");
    assert!(
        log.contains(&format!(
            "create cluster --name tenir --config {} --image {NODE_IMAGE}",
            config.display()
        )),
        "{log:#?}"
    );
    let env = std::fs::read_to_string(kind.host.machine.path("made/kind-env")).expect("kind's env");
    assert!(
        env.contains("env network=tenir context=rancher-desktop"),
        "{env}"
    );
    let written = std::fs::read_to_string(&config).expect("the config");
    for line in [
        "  ClusterTrustBundle: true",
        "  ClusterTrustBundleProjection: true",
        "  PodCertificateRequest: true",
        "  \"certificates.k8s.io/v1beta1\": \"true\"",
        "  serializeImagePulls: false",
        "  maxParallelImagePulls: 4",
    ] {
        assert!(written.contains(line), "{line} in {written}");
    }
    assert_eq!(
        std::fs::read_to_string(kind.host.machine.path("made/hosts.toml")).expect("hosts.toml"),
        "[host.\"http://tenir-registry:5000\"]\n"
    );
    let requests = kind.cluster.received_requests().await.expect("recorded");
    let applied: Vec<_> = requests
        .iter()
        .filter(|r| r.method.as_str() == "PATCH")
        .collect();
    assert_eq!(applied.len(), 1);
    let body = String::from_utf8_lossy(&applied[0].body).into_owned();
    assert!(body.contains(&format!("localhost:{port}")), "{body}");
    assert!(
        requests
            .iter()
            .filter(|r| r.url.path() == "/api/v1/nodes")
            .count()
            >= 2,
        "it waited for the node"
    );
    for r in &requests {
        assert!(
            r.method.as_str() == "GET" || r.url.path().ends_with("/local-registry-hosting"),
            "{} {}",
            r.method,
            r.url
        );
    }
    let state = kind.host.state();
    let made = &state["kind"];
    assert_eq!(made["registryPath"], format!("localhost:{port}/tenir"));
    assert_eq!(made["registry"]["name"], "tenir-registry");
    assert_eq!(made["registry"]["started"], true);
    assert_eq!(made["network"], "tenir");
    assert_eq!(made["context"], "kind-tenir");
    assert_eq!(made["nodeImage"], NODE_IMAGE);
    assert_eq!(made["kindVersion"], "v0.33.0");
    assert!(state["agreed"]["cluster"].is_string());
    let note = state["done"]["kind-cluster"]["note"]
        .as_str()
        .expect("note");
    assert!(
        note.starts_with("tenir preflight: ") && note.contains(" met, 0 not met, "),
        "{note}"
    );

    // Discover now finds the cluster, preflight's report on it, and the registry.
    let output = kind
        .host
        .tenir(&["onboard", "discover", "--json", "--api", &kind.api]);
    let report = parsed(&output);
    assert_eq!(
        finding(&report, "cluster.kind")["status"],
        "found",
        "{report:#}"
    );
    assert_eq!(finding(&report, "cluster.preflight")["status"], "found");
    assert_eq!(finding(&report, "registry.kind")["status"], "found");
    assert_eq!(finding(&report, "machine.kind")["status"], "found");
    only_reads(&kind.github, "GitHub").await;
}

#[tokio::test]
async fn a_kind_cluster_made_before_is_found_again() {
    let kind = Kind::new().await;
    kind.made();
    // A run that stopped before the state was saved.
    let path = kind.host.machine.path("tenir/onboard/tenir.json");
    let mut state = kind.host.state();
    state["done"]
        .as_object_mut()
        .expect("done")
        .remove("kind-cluster");
    state.as_object_mut().expect("state").remove("kind");
    std::fs::write(&path, serde_json::to_vec(&state).expect("JSON")).expect("state");
    let output = kind.run(true);
    let ran = parsed(&output);
    assert_eq!(ids(&ran["done"]), ["kind-cluster"], "{ran:#}");
    assert_eq!(
        (
            lines_with(&kind.host.machine.log("docker"), " run -d "),
            lines_with(&kind.host.machine.log("kind"), "create cluster"),
        ),
        (1, 1),
        "no second registry and no second cluster"
    );
    assert_eq!(
        kind.host.state()["kind"]["registry"]["started"],
        true,
        "still onboarding's own"
    );
}

#[tokio::test]
async fn down_asks_then_takes_the_cluster_down() {
    let kind = Kind::new().await;
    kind.made();
    let output = kind.host.tenir(&["onboard", "down", "--api", &kind.api]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stdout(&output).contains(
            "tenir onboard down asks first: Delete the kind cluster tenir, and the registry tenir-registry with the images in it? Nothing was deleted."
        ),
        "{}",
        stdout(&output)
    );
    assert!(!kind.host.made("deleted"));
    let output = kind
        .host
        .tenir(&["onboard", "down", "--yes", "--api", &kind.api]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout(&output).starts_with(
            "Deleted the kind cluster tenir, the registry tenir-registry, the network tenir."
        ),
        "{}",
        stdout(&output)
    );
    assert!(
        kind.host.made("deleted")
            && kind.host.made("registry-removed")
            && kind.host.made("network-removed")
    );
    assert!(
        kind.host
            .machine
            .log("kind")
            .contains(&"delete cluster --name tenir".to_owned())
    );
    let state = kind.host.state();
    assert!(state.get("kind").is_none() && state["done"].get("kind-cluster").is_none());
    assert!(state["agreed"].get("cluster").is_none());
    assert_eq!(state["chosen"]["owner"], "alice", "the choices stay");
}

#[tokio::test]
async fn a_run_after_down_starts_the_registry_again_on_the_port_it_had() {
    let kind = Kind::new().await;
    let port = &kind.port;
    let number: u16 = port.parse().expect("a port");
    kind.made();
    assert_eq!(kind.host.state()["chosen"]["registryPort"], number);

    // Another port is refused while the registry is on this one.
    let other = if number == 5999 { "5998" } else { "5999" };
    let output = kind.host.tenir(&[
        "onboard",
        "--json",
        "--api",
        &kind.api,
        "--registry-port",
        other,
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        both(&output).contains(&format!(
            "--registry-port {other}: the step kind-cluster of tenir is done with its registry on port {port}"
        )),
        "{}",
        both(&output)
    );

    let output = kind
        .host
        .tenir(&["onboard", "down", "--yes", "--api", &kind.api]);
    assert_eq!(output.status.code(), Some(0), "{}", both(&output));
    assert_eq!(
        kind.host.state()["chosen"]["registryPort"],
        number,
        "down keeps the port"
    );

    // A run again, without --registry-port.
    let output = kind
        .host
        .tenir(&["onboard", "--json", "--api", &kind.api, "--yes"]);
    let started: Vec<String> = kind
        .host
        .machine
        .log("docker")
        .into_iter()
        .filter(|l| l.contains(" run -d "))
        .collect();
    assert_eq!(started.len(), 2, "{started:#?}");
    assert!(
        started[1].contains(&format!("-p 127.0.0.1:{port}:5000 -p [::1]:{port}:5000")),
        "the registry is on the port the record names, not the first free one: {started:#?}"
    );
    let ran = parsed(&output);
    assert_eq!(ids(&ran["done"]), ["kind-cluster"], "{ran:#}");
    let state = kind.host.state();
    assert_eq!(
        state["kind"]["registryPath"],
        format!("localhost:{port}/tenir")
    );
    assert_eq!(state["chosen"]["registryPort"], number);
}

/// A kind cluster made with the registry that `--registry` names: one on
/// this machine, at the stand-in registry's port, under a path that is not
/// the cluster's name.
async fn kind_with_a_named_registry() -> (Kind, String) {
    let kind = Kind::new().await;
    let named = format!("localhost:{}/acme", kind.port);
    std::fs::write(kind.host.machine.path("made/registry"), "").expect("a registry there");
    let output = kind.host.tenir(&[
        "onboard",
        "--json",
        "--api",
        &kind.api,
        "--registry",
        &named,
        "--yes",
    ]);
    let ran = parsed(&output);
    assert_eq!(
        ids(&ran["done"]),
        ["owner", "repository", "cluster", "team", "kind-cluster"],
        "{ran:#}"
    );
    let state = kind.host.state();
    assert_eq!(state["kind"]["registryPath"], named.as_str(), "{state:#}");
    assert_eq!(state["chosen"]["registry"], named.as_str(), "{state:#}");
    (kind, named)
}

#[tokio::test]
async fn a_run_after_down_makes_the_cluster_with_the_registry_named_before() {
    let (kind, named) = kind_with_a_named_registry().await;
    let output = kind
        .host
        .tenir(&["onboard", "down", "--yes", "--api", &kind.api]);
    assert_eq!(output.status.code(), Some(0), "{}", both(&output));
    assert_eq!(
        kind.host.state()["chosen"]["registry"],
        named.as_str(),
        "down keeps the registry"
    );
    assert!(
        !kind.host.made("registry-removed"),
        "a registry onboarding did not start stays"
    );

    // A run again, without --registry.
    let output = kind
        .host
        .tenir(&["onboard", "--json", "--api", &kind.api, "--yes"]);
    let ran = parsed(&output);
    assert_eq!(ids(&ran["done"]), ["kind-cluster"], "{ran:#}");
    let state = kind.host.state();
    assert_eq!(
        state["kind"]["registryPath"],
        named.as_str(),
        "the cluster pulls from the registry the record names: {state:#}"
    );
    assert_eq!(
        lines_with(&kind.host.machine.log("docker"), " run -d "),
        0,
        "no registry of onboarding's own is started"
    );
}

#[tokio::test]
async fn the_same_registry_is_accepted_while_the_cluster_is_there() {
    let (kind, named) = kind_with_a_named_registry().await;
    let output = kind.host.tenir(&[
        "onboard",
        "--json",
        "--api",
        &kind.api,
        "--registry",
        &named,
    ]);
    assert_eq!(output.status.code(), Some(2), "{}", both(&output));
    let ran = parsed(&output);
    assert_eq!(ran["stopped"]["step"], "record", "it goes on: {ran:#}");
}

#[tokio::test]
async fn another_registry_is_refused_while_the_cluster_is_there_and_the_reason_named() {
    let (kind, named) = kind_with_a_named_registry().await;
    let other = format!("localhost:{}/other", kind.port);
    let output = kind.host.tenir(&[
        "onboard",
        "--json",
        "--api",
        &kind.api,
        "--registry",
        &other,
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        both(&output).contains(&format!(
            "--registry {other}: the step kind-cluster of tenir is done with the registry {named}; tenir onboard down takes the cluster down, to make it with another"
        )),
        "{}",
        both(&output)
    );
    assert_eq!(kind.host.state()["chosen"]["registry"], named.as_str());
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

/// Step 5 of onboarding by hand, for a self-hosted runner on kind: the job on
/// the record's runner, and `verify`'s container on Docker's host network.
fn by_hand_workflow(init: &str, label: &str) -> String {
    let verify =
        "docker run --rm \"${record[@]}\" \\\n                -v \"${HOME}/.docker/config.json";
    assert!(init.contains(verify));
    init.replace(
        "    runs-on: ubuntu-latest\n",
        &format!("    runs-on: [self-hosted, {label}]\n"),
    )
    .replace(verify, &verify.replace("--rm ", "--rm --network host "))
}

/// GitHub's stand-in that takes the record's writes.
async fn github_taking_the_record() -> MockServer {
    let server = github().await;
    let answer = |status: u16, body: Value| ResponseTemplate::new(status).set_body_json(body);
    let repo = "/repos/alice/tenir-record";
    for (verb, at, response) in [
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
    let cluster = kind_cluster_ready(true).await;
    let registry = registry().await;
    let port = registry.address().port();
    let host = KindMachine::new(&cluster, port);
    let api = github.uri();
    // The cluster's side is done, as a run with the person's word leaves it.
    for made in ["registry", "cluster", "connected"] {
        std::fs::write(host.machine.path("made").join(made), "").expect("made");
    }
    let config = json!({
        "apiVersion": "v1", "kind": "Config",
        "clusters": [{ "name": "kind-tenir", "cluster": { "server": cluster.uri() } }],
        "contexts": [{ "name": "kind-tenir", "context": { "cluster": "kind-tenir", "user": "kind-tenir" } }],
        "users": [{ "name": "kind-tenir", "user": { "token": "the-person-s-own" } }],
        "current-context": "kind-tenir",
    });
    std::fs::write(&host.kubeconfig, config.to_string()).expect("kubeconfig");
    let at = json!({ "at": "2026-11-28T00:00:00Z" });
    let state = json!({
        "version": 1, "cluster": "tenir",
        "chosen": { "owner": "alice", "repository": "tenir-record", "team": "growth" },
        "done": { "owner": at, "repository": at, "cluster": at, "team": at, "kind-cluster": at },
        "kind": {
            "kind": "kind", "kindVersion": "v0.33.0", "nodeImage": NODE_IMAGE, "context": "kind-tenir",
            "network": "tenir", "registryPath": format!("localhost:{port}/tenir"),
            "registry": { "name": "tenir-registry", "port": port, "started": true },
        },
        "agreed": { "cluster": "2026-11-28T00:00:00Z" },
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
        "onboard", "--json", "--yes", "--until", "record", "--api", &api,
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

    // By hand: tenir init from the same report, then the quickstart's edits.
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
            ".github/workflows/tenir-verify.yml" => by_hand_workflow(&init, "tenir-tenir"),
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
            "mustReuse: {{ registry: localhost:{port}/tenir }}"
        )),
        "{charter}"
    );
    assert!(charter.contains("bot: tenir-alice[bot]"));
    assert_eq!(
        mode(&host.machine.path("tenir/onboard/tenir")),
        0o700,
        "the keys' folder, where the report is kept, is the person's alone"
    );

    let state = host.state();
    assert_eq!(
        state["record"],
        json!({ "repository": "alice/tenir-record", "defaultBranch": "main", "commit": "c0ffee0c0ffee0c0ffee", "runnerLabel": "tenir-tenir" })
    );
    assert!(state["agreed"]["github"].is_string());
    assert_eq!(
        state["done"]["record"]["note"],
        "alice/tenir-record, first commit c0ffee0c0ffe"
    );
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
        "chosen": { "owner": "alice", "repository": "tenir-record", "team": "growth" },
        "done": { "owner": at, "repository": at, "cluster": at, "team": at, "kind-cluster": at, "record": at },
        "kind": {
            "kind": "kind", "kindVersion": "v0.33.0", "nodeImage": NODE_IMAGE, "context": "kind-tenir",
            "network": "tenir", "registryPath": "localhost:5002/tenir",
            "registry": { "name": "tenir-registry", "port": 5002, "started": true },
        },
        "record": { "repository": "alice/tenir-record", "defaultBranch": "main", "commit": "c0ffee", "runnerLabel": "tenir-tenir" },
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
        machine.docker(&Docker::answering(""));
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
                "--until",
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
    machine.docker(&Docker::answering(""));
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
            "--until",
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

/// The registration token the stand-in of GitHub gives, to look for.
const REGISTRATION: &str = "AABF3JGZDX3P5PMEXLND6TS6FCWO6";

/// What the stand-in of GitHub gets wrong for the runner and the gate.
#[derive(Clone, Copy, Default)]
struct GateWrong {
    /// The record repository is public.
    public: bool,
    /// The check `tenir/verify` comes from another app.
    other_app: bool,
    /// The gate's workflow run fails before it posts the check.
    run_failed: bool,
    /// GitHub refuses to remove the runner.
    removal_refused: bool,
    /// The record holds the gate's variables already.
    variables_set: bool,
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
                json!({ "id": 99, "private": !wrong.public, "default_branch": "main" }),
            ),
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
            format!("{repo}/actions/runners/registration-token"),
            answer(
                201,
                json!({ "token": REGISTRATION, "expires_at": "2026-11-28T01:00:00Z" }),
            ),
        ),
        (
            "DELETE",
            format!("{repo}/actions/runners/42"),
            if wrong.removal_refused {
                answer(
                    403,
                    json!({ "message": "Must have admin rights to Repository." }),
                )
            } else {
                ResponseTemplate::new(204)
            },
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
        ("GET", format!("{repo}/pulls"), answer(200, json!([]))),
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
                    { "path": ".github/workflows/tenir-verify.yml", "created_at": "2026-11-28T09:00:00Z", "status": "completed", "conclusion": "failure", "html_url": "https://github.com/alice/tenir-record/actions/runs/1" },
                    { "path": ".github/workflows/tenir-verify.yml", "created_at": "2026-11-28T10:00:02Z", "status": "completed", "conclusion": "failure", "html_url": "https://github.com/alice/tenir-record/actions/runs/2" },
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
    // No runner at first; online once it is started.
    Mock::given(method("GET"))
        .and(path(format!("{repo}/actions/runners")))
        .respond_with(answer(200, json!({ "total_count": 0, "runners": [] })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{repo}/actions/runners")))
        .respond_with(answer(
            200,
            json!({ "total_count": 1, "runners": [{ "id": 42, "name": "tenir-tenir-runner", "status": "online", "labels": [{ "name": "self-hosted" }, { "name": "tenir-tenir" }] }] }),
        ))
        .mount(&server)
        .await;
    server
}

/// A machine after the four clicks: the cluster's side done, the record
/// made, both apps made and installed, their keys in their files.
struct Gate {
    host: KindMachine,
    github: MockServer,
    _cluster: MockServer,
    _registry: MockServer,
    api: String,
    verify_key: String,
}

impl Gate {
    async fn new(wrong: GateWrong) -> Self {
        let github = github_for_the_gate(wrong).await;
        let cluster = kind_cluster_ready(true).await;
        let registry = registry().await;
        let port = registry.address().port();
        let host = KindMachine::new(&cluster, port);
        for made in ["registry", "cluster", "connected"] {
            std::fs::write(host.machine.path("made").join(made), "").expect("made");
        }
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
            "chosen": { "owner": "alice", "repository": "tenir-record", "team": "growth" },
            "done": {
                "owner": at, "repository": at, "cluster": at, "team": at, "kind-cluster": at,
                "record": at, "verify-app": at, "verify-install": at, "tenir-app": at, "tenir-install": at,
            },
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
            "kind": {
                "kind": "kind", "kindVersion": "v0.33.0", "nodeImage": NODE_IMAGE, "context": "kind-tenir",
                "network": "tenir", "registryPath": format!("localhost:{port}/tenir"),
                "registry": { "name": "tenir-registry", "port": port, "started": true },
            },
            "record": { "repository": "alice/tenir-record", "defaultBranch": "main", "commit": "c0ffee", "runnerLabel": "tenir-tenir" },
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
            api,
            verify_key,
        }
    }

    fn run(&self) -> Output {
        self.host
            .tenir(&["onboard", "--json", "--until", "gate", "--api", &self.api])
    }

    fn work(&self) -> PathBuf {
        self.host.machine.path("tenir/onboard/tenir/runner")
    }

    async fn requests(&self) -> Vec<wiremock::Request> {
        self.github.received_requests().await.expect("recorded")
    }
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).expect("there").permissions().mode() & 0o777
}

#[tokio::test]
async fn the_runner_and_the_gate_are_what_the_spike_and_the_gate_guide_make_by_hand() {
    use base64::Engine as _;
    use sha2::Digest as _;
    let gate = Gate::new(GateWrong::default()).await;
    let output = gate.run();
    let ran = parsed(&output);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{ran:#}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(ids(&ran["done"]), ["runner", "gate"], "{ran:#}");

    // The runner's image: GitHub's, and a gh checked by its sum, built once,
    // labelled with the sum of the file it was built from.
    let made = gate.host.machine.path("made");
    let dockerfile = std::fs::read_to_string(made.join("dockerfile")).expect("built");
    assert!(
        dockerfile.starts_with(
            "FROM ghcr.io/actions/actions-runner:2.338.2@sha256:6d0b2d80d80f143f77dcb676e50920100bbb547e39e883454d57f45ab8c31300\nUSER root\n"
        ),
        "{dockerfile}"
    );
    for sum in [
        "amd64) sum=79e7ab5db738c48777b696e374f8b428f0647debfb424f44d2f426370407fe2f",
        "arm64) sum=b1278c75107423d818f1937fd92cafc9e5e9b606631568f68d7fb816f5885a02",
        "sha256sum -c -",
        "releases/download/v2.105.0/gh_2.105.0_linux_${arch}.tar.gz",
    ] {
        assert!(dockerfile.contains(sum), "{sum} in {dockerfile}");
    }
    let built_from: String = sha2::Sha256::digest(dockerfile.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let work = gate.work().display().to_string();
    let docker: Vec<String> = gate
        .host
        .machine
        .log("docker")
        .into_iter()
        .filter(|l| {
            ["image ", " build ", " run ", " rm "]
                .iter()
                .any(|word| l.contains(word))
        })
        .collect();
    assert_eq!(docker.len(), 4, "{docker:#?}");
    let context = "--context rancher-desktop";
    assert_eq!(
        docker[0],
        format!("{context} image inspect --format {{{{json .Config.Labels}}}} {RUNNER_IMAGE}")
    );
    assert_eq!(
        docker[1],
        format!(
            "{context} build --tag {RUNNER_IMAGE} --label dev.tenir.onboard.dockerfile={built_from} -"
        )
    );
    assert_eq!(
        docker[2],
        format!(
            "{context} run --rm --volume /var/run/docker.sock:/var/run/docker.sock --entrypoint stat {RUNNER_IMAGE} -c %g /var/run/docker.sock"
        )
    );
    // The runner's container: kind's network, Docker's socket and its group,
    // the work folder at the same path, registered to the record alone.
    let start = format!(
        "{context} run -d --name tenir-tenir-runner --restart=unless-stopped --label dev.tenir.onboard.cluster=tenir --network tenir --volume /var/run/docker.sock:/var/run/docker.sock --group-add 102 --volume {work}:{work} --entrypoint sh {RUNNER_IMAGE} -c set -eu; cd /home/runner; printf 'HOME=%s\\n' '{work}/home' > .env; if [ ! -f .runner ]; then token=$(cat '{work}/.registration'); rm -f '{work}/.registration'; ./config.sh --unattended --replace --disableupdate --url 'https://github.com/alice/tenir-record' --token \"$token\" --name 'tenir-tenir-runner' --labels 'tenir-tenir' --work '{work}/_work'; fi; exec ./run.sh"
    );
    assert_eq!(docker[3], start);

    // The token, through a file of the person's alone, and nowhere else.
    for dir in [
        gate.work(),
        gate.work().join("home"),
        gate.work().join("_work"),
    ] {
        assert_eq!(mode(&dir), 0o700, "{}", dir.display());
    }
    let token = gate.work().join(".registration");
    assert_eq!(mode(&token), 0o600);
    assert_eq!(
        std::fs::read_to_string(&token).expect("token"),
        REGISTRATION
    );
    let state_text =
        std::fs::read_to_string(gate.host.machine.path("tenir/onboard/tenir.json")).expect("state");
    for (what, text) in [
        ("standard output", stdout(&output)),
        (
            "standard error",
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ),
        ("docker's arguments", docker.join("\n")),
        ("the state", state_text.clone()),
    ] {
        assert!(!text.contains(REGISTRATION), "the token in {what}: {text}");
        assert!(!text.contains("BEGIN"), "a key in {what}: {text}");
    }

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
        std::fs::read_to_string(gate.host.machine.path("gh-secret")).expect("sealed by gh"),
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
    assert_eq!(
        state["runner"],
        json!({ "name": "tenir-tenir-runner", "label": "tenir-tenir", "id": 42, "work": work })
    );
    assert_eq!(
        state["gate"],
        json!({ "ruleset": 77, "checkedWith": 3, "imageRepository": "ghcr.io/tenir-dev/tenir" })
    );
    assert_eq!(
        state["done"]["runner"]["note"],
        "tenir-tenir-runner, runner 42 with the label tenir-tenir, online on alice/tenir-record"
    );
    assert_eq!(
        state["done"]["gate"]["note"],
        "ruleset tenir-gate 77; the check tenir/verify on pull request 3 came from tenir-verify-alice and passed"
    );
}

#[tokio::test]
async fn a_public_record_gets_no_runner() {
    let gate = Gate::new(GateWrong {
        public: true,
        ..GateWrong::default()
    })
    .await;
    let output = gate.run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "alice/tenir-record is public: on kind, the gate's runner holds Docker's socket"
        ),
        "{stderr}"
    );
    let docker = gate.host.machine.log("docker");
    assert_eq!(lines_with(&docker, "build"), 0, "{docker:#?}");
    assert_eq!(lines_with(&docker, "run "), 0, "{docker:#?}");
    let requests = gate.requests().await;
    assert!(
        !requests.iter().any(|r| r.method.as_str() != "GET"),
        "GitHub saw a change"
    );
    assert!(gate.host.state()["done"].get("runner").is_none());
}

#[tokio::test]
async fn a_container_of_the_runner_s_name_that_onboarding_did_not_make_is_left_alone() {
    let gate = Gate::new(GateWrong::default()).await;
    std::fs::write(gate.host.machine.path("made/foreign-runner"), "").expect("foreign");
    let output = gate.run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "a container named tenir-tenir-runner is in Docker, and tenir onboard did not make it for tenir"
        ),
        "{stderr}"
    );
    let docker = gate.host.machine.log("docker");
    assert_eq!(lines_with(&docker, "rm "), 0, "{docker:#?}");
    assert_eq!(lines_with(&docker, "run "), 0, "{docker:#?}");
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
async fn down_removes_the_runner_from_the_record_and_docker_before_the_cluster() {
    let gate = Gate::new(GateWrong::default()).await;
    let output = gate.run();
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    let output = gate.host.tenir(&["onboard", "down", "--api", &gate.api]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stdout(&output).contains(
            "tenir onboard down asks first: Delete the gate's runner tenir-tenir-runner, from Docker and from alice/tenir-record, the kind cluster tenir, and the registry tenir-registry with the images in it? Nothing was deleted."
        ),
        "{}",
        stdout(&output)
    );
    let output = gate
        .host
        .tenir(&["onboard", "down", "--yes", "--api", &gate.api]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout(&output).starts_with(
            "Deleted the gate's runner tenir-tenir-runner, the kind cluster tenir, the registry tenir-registry, the network tenir."
        ),
        "{}",
        stdout(&output)
    );
    let requests = gate.requests().await;
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.method.as_str() == "DELETE"
                && r.url.path() == "/repos/alice/tenir-record/actions/runners/42")
            .count(),
        1
    );
    assert!(gate.host.made("runner-removed") && gate.host.made("runner-first"));
    let state = gate.host.state();
    assert!(state.get("runner").is_none() && state["done"].get("runner").is_none());
    assert!(state["done"]["gate"]["at"].is_string(), "the gate stays");
}

#[tokio::test]
async fn down_says_how_to_remove_a_runner_that_github_would_not_remove_and_exits_with_1() {
    let gate = Gate::new(GateWrong {
        removal_refused: true,
        ..GateWrong::default()
    })
    .await;
    let output = gate.run();
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    let output = gate
        .host
        .tenir(&["onboard", "down", "--yes", "--api", &gate.api]);
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(
        text.contains(
            "The runner tenir-tenir-runner is still listed on alice/tenir-record, offline, since GitHub could not be asked to remove it"
        ) && text.contains("remove it on the repository's Settings, Actions, Runners page."),
        "{text}"
    );
    assert!(
        gate.host.made("runner-removed"),
        "its container goes all the same"
    );
}

/// The requests GitHub's stand-in received from `at` on, as method and path.
async fn requests_from(gate: &Gate, at: usize) -> Vec<(String, String)> {
    gate.requests().await[at..]
        .iter()
        .map(|r| (r.method.to_string(), r.url.path().to_owned()))
        .collect()
}

#[tokio::test]
async fn down_waits_for_the_job_a_busy_runner_runs_then_removes_it() {
    let gate = Gate::new(GateWrong::default()).await;
    let output = gate.run();
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    // The gate's job on a merge runs on the runner when down is asked.
    Mock::given(method("GET"))
        .and(path("/repos/alice/tenir-record/actions/runners"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": 1,
            "runners": [{ "id": 42, "name": "tenir-tenir-runner", "status": "online", "busy": true }],
        })))
        .with_priority(1)
        .up_to_n_times(1)
        .mount(&gate.github)
        .await;
    let before = gate.requests().await.len();
    let output = gate
        .host
        .tenir(&["onboard", "down", "--yes", "--api", &gate.api]);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(
        text.contains(
            "The gate's runner tenir-tenir-runner is running a job on alice/tenir-record: waiting up to 10 minutes for it to end before removing the runner."
        ),
        "{text}"
    );
    assert!(
        stdout(&output).contains("Deleted the gate's runner tenir-tenir-runner"),
        "{text}"
    );
    let runners = "/repos/alice/tenir-record/actions/runners";
    assert_eq!(
        requests_from(&gate, before).await,
        [
            ("GET".to_owned(), runners.to_owned()),
            ("GET".to_owned(), runners.to_owned()),
            ("DELETE".to_owned(), format!("{runners}/42")),
        ],
        "read busy, read again once its job ended, then removed"
    );
    assert!(gate.host.made("runner-removed"));
}

#[tokio::test]
async fn down_removes_a_runner_that_github_refused_once_for_the_job_it_ran() {
    let gate = Gate::new(GateWrong::default()).await;
    let output = gate.run();
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    // A job starts between the wait and the removal.
    Mock::given(method("DELETE"))
        .and(path("/repos/alice/tenir-record/actions/runners/42"))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({
            "message": "Runner tenir-tenir-runner is currently running a job and cannot be deleted",
        })))
        .with_priority(1)
        .up_to_n_times(1)
        .mount(&gate.github)
        .await;
    let before = gate.requests().await.len();
    let output = gate
        .host
        .tenir(&["onboard", "down", "--yes", "--api", &gate.api]);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(!text.contains("still listed"), "{text}");
    let removals = requests_from(&gate, before)
        .await
        .into_iter()
        .filter(|(verb, at)| verb == "DELETE" && at.ends_with("/actions/runners/42"))
        .count();
    assert_eq!(removals, 2, "asked again once refused");
    let state = gate.host.state();
    assert!(state.get("runner").is_none(), "{state:#}");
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
            "the gate's workflow run https://github.com/alice/tenir-record/actions/runs/2 ended failure without posting tenir/verify on pull request 3: its log says why"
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

#[tokio::test]
async fn a_runner_image_built_from_another_file_is_built_again() {
    let gate = Gate::new(GateWrong::default()).await;
    // An image of the runner's name, from another build file.
    std::fs::write(
        gate.host.machine.path("made/image"),
        "{\"dev.tenir.onboard.dockerfile\":\"0000\"}\n",
    )
    .expect("image");
    let output = gate.run();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let docker = gate.host.machine.log("docker");
    assert_eq!(lines_with(&docker, " image inspect "), 1, "{docker:#?}");
    assert_eq!(lines_with(&docker, " build --tag "), 1, "{docker:#?}");
    let labels = std::fs::read_to_string(gate.host.machine.path("made/image")).expect("built");
    assert!(!labels.contains("\"0000\""), "{labels}");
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
                "component lab/agent-substrate installed at v1.0.0 [platform-install, undo revert]",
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
            ("DELETE", ["git", "refs", "heads", branch @ ..]) => {
                if self.branches.remove(&branch.join("/")).is_some() {
                    ResponseTemplate::new(204)
                } else {
                    ResponseTemplate::new(422)
                        .set_body_json(json!({ "message": "Reference does not exist" }))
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
    host: KindMachine,
    world: std::sync::Arc<std::sync::Mutex<World>>,
    _github: MockServer,
    _cluster: MockServer,
    _registry: MockServer,
    api: String,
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
        let cluster = kind_cluster_ready(true).await;
        let registry = registry().await;
        let host = KindMachine::new(&cluster, registry.address().port());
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
        ] {
            done.insert(step.into(), at.clone());
        }
        let state = json!({
            "version": 1, "cluster": "lab",
            "chosen": { "owner": "alice", "repository": "tenir-record", "team": "growth" },
            "done": done,
            "apps": {
                "verify": { "id": VERIFY_APP, "slug": "tenir-verify-alice", "clientId": "Iv23liVerify", "installationId": 186_604_145, "keyFile": "/nowhere/verify.pem" },
                "tenir": { "id": 5_957_378, "slug": "tenir-alice", "clientId": "Iv23liTenir", "installationId": 186_604_298, "keyFile": "/nowhere/tenir.pem", "clientSecretFile": secret_file.display().to_string() },
            },
            "kind": {
                "kind": "kind", "kindVersion": "v0.33.0", "nodeImage": NODE_IMAGE, "context": "kind-lab",
                "network": "lab", "registryPath": "localhost:5002/lab",
                "registry": { "name": "lab-registry", "port": 5002, "started": true },
            },
            "record": { "repository": "alice/tenir-record", "defaultBranch": "main", "commit": "c0ffee", "runnerLabel": "tenir-lab" },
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
        Self {
            host,
            world,
            _github: github,
            _cluster: cluster,
            _registry: registry,
            api,
        }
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
    let output = sample.run(&["--yes", "--approve", "build,placement"]);
    let text = both(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(text.contains("Every step is done."), "{text}");
    for token in [TOKEN, SIGN_IN, "ghr_"] {
        assert!(!text.contains(token), "a token was printed: {text}");
    }
    // The sample agent: the repository's echo, built from its own folder
    // and pushed to the cluster's registry, as the quickstart's step 9.
    let made = |name: &str| {
        std::fs::read_to_string(sample.host.machine.path("made").join(name)).unwrap_or_default()
    };
    assert_eq!(
        made("echo-Dockerfile"),
        include_str!("../../../fixtures/agents/echo/Dockerfile")
    );
    assert_eq!(
        made("echo-agent"),
        include_str!("../../../fixtures/agents/echo/agent")
    );
    assert!(sample.host.made("echo-agent-runnable"));
    assert!(
        made("echo-build").starts_with("build --tag localhost:5002/lab/echo:1.0 "),
        "{}",
        made("echo-build")
    );
    assert_eq!(made("pushed"), "localhost:5002/lab/echo:1.0\n");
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
        text.contains("One approval from you, as ops, covers what in it waits for ops: 2 changes: component lab/agent-substrate installed at v1.0.0 [platform-install, undo revert]; component lab/ax installed at 28c414720e32 [platform-install, undo revert]."),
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

    // The runner's registration token, which GitHub gave earlier in the same
    // run, in a later answer that the run prints.
    let gate = Gate::new(GateWrong {
        run_failed: true,
        ..GateWrong::default()
    })
    .await;
    Mock::given(method("GET"))
        .and(path("/repos/alice/tenir-record/actions/runs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": 1,
            "workflow_runs": [{
                "path": ".github/workflows/tenir-verify.yml", "created_at": "2026-11-28T10:00:02Z",
                "status": "completed", "conclusion": "failure",
                "html_url": format!("https://github.com/alice/tenir-record/actions/runs/2#{REGISTRATION}"),
            }],
        })))
        .with_priority(1)
        .mount(&gate.github)
        .await;
    let output = gate.run();
    let printed = both(&output);
    assert_eq!(output.status.code(), Some(1), "{printed}");
    assert!(!printed.contains(REGISTRATION), "{printed}");
    assert!(
        printed.contains("actions/runs/2#[REDACTED_SECRET:registration-token]"),
        "{printed}"
    );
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
        text.contains("the platform's first build build-lab-0-6-2 failed and is undone, and its decision build-lab-0-6-2-ax-server-check asks you, as ops: The server step of ax 28c414720e32 failed its checks in the platform's first build, which is undone whole. Answer it with tenir decide build-lab-0-6-2-ax-server-check <option>, one of: retry, Build the platform again whole.; leave, Leave ax out of the next build."),
        "{text}"
    );
    assert!(sample.approvals().is_empty(), "{:?}", sample.approvals());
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
    let output = sample.run(&["--until", "context"]);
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
            "record": "alice/tenir-record",
            "clientId": "Iv23liTenir",
            "clientSecretFile": secret_file.display().to_string(),
            "verifyApp": VERIFY_APP,
            "keeper": keeper.uri(),
        })
    );
    // A new shell, with no variable set.
    let whoami = sample.shell(&["whoami"]);
    assert_eq!(
        String::from_utf8_lossy(&whoami.stdout),
        "Signed in as alice.\n",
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
    let output = sample.run(&["--until", "context"]);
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
        format!(
            "tenir: the keeper's address is not known yet: tenir onboard keeps it in {} once it has installed Tenir; until then give --keeper or TENIR_KEEPER\n",
            sample.host.machine.path("tenir/context.json").display()
        )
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
    assert_eq!(
        String::from_utf8_lossy(&whoami.stdout),
        "Signed in as alice.\n",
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
        "tenir: the sign-in could not be renewed: The client_id and/or client_secret passed are incorrect.; run tenir login\n"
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
    AsksForASignIn,
    Lacks,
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
        Source::AsksForASignIn => ResponseTemplate::new(401).set_body_json(json!({
            "errors": [{ "code": "UNAUTHORIZED", "message": "authentication required" }],
        })),
        Source::Lacks => ResponseTemplate::new(404).set_body_json(json!({
            "errors": [{ "code": "MANIFEST_UNKNOWN", "message": "manifest unknown" }],
        })),
    };
    Mock::given(method("GET"))
        .and(wiremock::matchers::path_regex(
            r"^/v2/tenir-dev/tenir/manifests/[^/]+$",
        ))
        .respond_with(answer)
        .mount(&server)
        .await;
    server
}

/// A machine done up to the gate, whose cluster's registry and repository
/// of Tenir's image are stand-ins on this machine.
struct Images {
    sample: Sample,
    target: MockServer,
    _source: MockServer,
    /// The cluster's registry path.
    at: String,
    /// The repository of Tenir's image.
    repository: String,
}

impl Images {
    async fn new(source: Source) -> Self {
        let sample = Sample::new(KeepWrong::default()).await;
        let target = holding_registry().await;
        let served = tenir_source(source).await;
        let at = format!("localhost:{}/lab", target.address().port());
        let repository = format!("localhost:{}/tenir-dev/tenir", served.address().port());
        sample.change_state(|state| {
            let done = state["done"].as_object_mut().expect("done");
            for step in ["images", "install", "context"] {
                done.remove(step);
            }
            state["kind"]["registryPath"] = json!(at);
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
        self.sample.run(&["--json", "--until", "images"])
    }
}

#[tokio::test]
async fn the_step_images_asks_the_cluster_s_registry_for_every_image_of_the_release_and_keeps_tenir_s_own()
 {
    let images = Images::new(Source::Serves).await;
    let output = images.run();
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{ran:#}");
    let state = images.sample.state();
    let pinned = format!("{}/tenir@{}", images.at, tenir_digest());
    assert_eq!(state["images"]["tenirImage"], pinned.as_str(), "{state:#}");
    assert_eq!(
        state["chosen"]["imageRepository"],
        images.repository.as_str()
    );

    // Every image of the release, by its digest, at the cluster's registry:
    // what `tenir copy-images --list` names.
    let listed = images.sample.host.tenir(&[
        "copy-images",
        "--list",
        "--to",
        &images.at,
        "--image-repository",
        &images.repository,
    ]);
    assert!(listed.status.success(), "{}", both(&listed));
    let wanted: std::collections::BTreeSet<String> = stdout(&listed)
        .lines()
        .map(|line| {
            let to = line.split_whitespace().nth(1).expect("from and to");
            let (_, at) = to.split_once('/').expect("a registry");
            let (name, digest) = at
                .split_once('@')
                .map_or((at, tenir_digest()), |(n, d)| (n, d.to_owned()));
            let name = match name.rsplit_once('/') {
                Some((dir, last)) => format!("{dir}/{}", last.split(':').next().unwrap_or(last)),
                None => name.to_owned(),
            };
            format!("/v2/{name}/manifests/{digest}")
        })
        .collect();
    // Tenir's own image is asked for under the release's tag too, which the
    // copy puts it under beside its digest.
    let mut looked_up = wanted.clone();
    let list = stdout(&listed);
    let tenir_to = list
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .expect("Tenir's own image first");
    let (_, at) = tenir_to.split_once('/').expect("a registry");
    let (name, tag) = at.rsplit_once(':').expect("Tenir's own image by its tag");
    looked_up.insert(format!("/v2/{name}/manifests/{tag}"));
    let requests = images.target.received_requests().await.expect("recorded");
    let asked: std::collections::BTreeSet<String> = requests
        .iter()
        .filter(|r| r.method.as_str() == "HEAD")
        .map(|r| r.url.path().to_owned())
        .collect();
    assert!(wanted.len() > 1, "{wanted:?}");
    assert_eq!(asked, looked_up);
    // Each was there already, so nothing was written.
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
            "{n} images: 0 copied, {n} there already; Tenir's own is {pinned}",
            n = wanted.len()
        )
        .as_str(),
        "{state:#}"
    );
}

#[tokio::test]
async fn the_step_images_waits_for_a_sign_in_that_a_registry_asks_for_and_names_the_docker_login() {
    let images = Images::new(Source::AsksForASignIn).await;
    let output = images.run();
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(2), "{ran:#}");
    assert_eq!(ran["stopped"]["step"], "images", "{ran:#}");
    assert_eq!(ran["stopped"]["reason"], "waits", "{ran:#}");
    let host = images.repository.split('/').next().expect("a registry");
    let why = ran["stopped"]["why"].as_str().unwrap_or_default();
    assert!(
        why.starts_with("1 of ")
            && why.contains(&format!(
                "sign in to {host} with `docker login {host}`, then run tenir onboard again"
            )),
        "{why}"
    );
    let state = images.sample.state();
    assert!(state["done"].get("images").is_none(), "{state:#}");
    assert!(state.get("images").is_none(), "{state:#}");
}

#[tokio::test]
async fn the_step_images_fails_when_an_image_cannot_be_copied_for_another_reason() {
    let images = Images::new(Source::Lacks).await;
    let output = images.run();
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("1 of ")
            && error.contains("images could not be copied")
            && error.contains(&images.repository),
        "{error}"
    );
    assert!(!error.contains("docker login"), "{error}");
    assert!(images.sample.state()["done"].get("images").is_none());
}

#[tokio::test]
async fn another_image_repository_is_named_to_the_gate_which_is_set_up_again() {
    let gate = Gate::new(GateWrong::default()).await;
    let output = gate.run();
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    let output = gate.host.tenir(&[
        "onboard",
        "--json",
        "--until",
        "gate",
        "--api",
        &gate.api,
        "--image-repository",
        "ghcr.io/acme/tenir/",
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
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
            json!({ "name": "TENIR_IMAGE_REPOSITORY", "value": "ghcr.io/acme/tenir" }),
        ],
        "another image repository sets the gate up again with it"
    );
    let state: Value = serde_json::from_str(
        &std::fs::read_to_string(gate.host.machine.path("tenir/onboard/tenir.json"))
            .expect("the state"),
    )
    .expect("JSON");
    assert_eq!(state["chosen"]["imageRepository"], "ghcr.io/acme/tenir");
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
        requests.iter().all(|r| r.method.as_str() != "HEAD"),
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

impl wiremock::Respond for Holds {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let at = request.url.path().to_owned();
        let mut objects = self.objects.lock().expect("the objects");
        match request.method.as_str() {
            "PATCH" => {
                let mut body: Value = serde_json::from_slice(&request.body).unwrap_or(json!({}));
                body["metadata"]["resourceVersion"] = json!("1");
                objects.insert(at, body.clone());
                ResponseTemplate::new(200).set_body_json(body)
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
    let registry = state["kind"]["registryPath"]
        .as_str()
        .expect("registry")
        .to_owned();
    let port = state["kind"]["registry"]["port"].as_u64().expect("port");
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
            "--kind-cluster",
            "tenir",
            "--registry-endpoint",
            &format!("localhost:{port}=http://kind-registry:5000"),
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
    // The kubeconfig that kind wrote when it made the cluster.
    gate.host.machine.kubeconfig(&gate._cluster);

    let output = gate.host.tenir(&[
        "onboard", "--json", "--until", "install", "--api", &gate.api,
    ]);
    let ran = parsed(&output);
    assert_eq!(output.status.code(), Some(0), "{ran:#}\n{}", both(&output));

    // Every object of `tenir install`'s manifests, applied.
    assert_eq!(
        holds.all().len(),
        objects.len() + 1,
        "and the push credential"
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
    let push = holds.at("/api/v1/namespaces/tenir-system/secrets/tenir-registry-push");
    assert_eq!(push["type"], "kubernetes.io/dockerconfigjson");
    assert_eq!(push["stringData"][".dockerconfigjson"], r#"{"auths":{}}"#);
    let all = serde_json::to_string(&holds.all()).expect("JSON");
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
        json!({ "context": "kind-tenir", "namespace": "tenir-system", "service": "tenir-keeper", "port": 8080 })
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

#[tokio::test]
async fn a_new_shell_reaches_the_keeper_s_service_through_a_port_forward_of_its_own() {
    let sample = Sample::new(KeepWrong::default()).await;
    let context = sample.host.machine.path("tenir/context.json");
    std::fs::write(
        &context,
        json!({
            "record": "alice/tenir-record",
            "keeper": { "context": "kind-lab", "namespace": "tenir-system", "service": "tenir-keeper", "port": 8080 },
        })
        .to_string(),
    )
    .expect("context");
    std::fs::set_permissions(&context, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    // A new shell, without a kubeconfig of its own: the forward is asked for
    // through the context's kube context, and says why it cannot open.
    let output = sample.shell(&["status"]);
    assert_eq!(output.status.code(), Some(2), "{}", both(&output));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains(
            "a port-forward to the keeper, the Service tenir-system/tenir-keeper of the context kind-lab, port 8080"
        ) && error.contains("kind-lab"),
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
    let output = sample.run(&["--json", "--until", "sample"]);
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
    let deleted = at(
        "DELETE",
        &format!("{RECORD}/git/refs/heads/declare/growth/echo"),
    )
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
    let output = sample.run(&["--json", "--until", "sample"]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        both(&output).contains(
            "alice/tenir-record has a branch declare/growth/echo already, from no pull request: rename or delete it"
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

#[tokio::test]
async fn down_undoes_what_lived_in_the_cluster_so_that_a_run_again_copies_the_images_and_installs_tenir()
 {
    let sample = Sample::new(KeepWrong::default()).await;
    let keeper = json!({ "context": "kind-lab", "namespace": "tenir-system", "service": "tenir-keeper", "port": 8080 });
    sample.change_state(|state| {
        let at = json!({ "at": "2026-11-20T00:00:00Z" });
        for step in ["sample", "build", "placement", "kept"] {
            state["done"][step] = at.clone();
        }
        state["images"] =
            json!({ "tenirImage": format!("localhost:5002/lab/tenir@sha256:{}", "5".repeat(64)) });
        state["keeper"] = keeper.clone();
    });
    let context = sample.host.machine.path("tenir/context.json");
    std::fs::write(
        &context,
        json!({ "record": "alice/tenir-record", "keeper": keeper }).to_string(),
    )
    .expect("context");
    std::fs::set_permissions(&context, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let output = sample.run(&["down", "--yes"]);
    assert_eq!(output.status.code(), Some(0), "{}", both(&output));
    let state = sample.state();
    for step in ["kind-cluster", "images", "install", "context", "kept"] {
        assert!(
            state["done"].get(step).is_none(),
            "{step} is undone: {state:#}"
        );
    }
    for step in ["record", "gate", "sample", "build", "placement"] {
        assert!(
            state["done"].get(step).is_some(),
            "{step} stays done: {state:#}"
        );
    }
    for slot in ["kind", "images", "keeper"] {
        assert!(state.get(slot).is_none(), "{slot}: {state:#}");
    }
    let kept: Value =
        serde_json::from_str(&std::fs::read_to_string(&context).expect("context")).expect("JSON");
    assert_eq!(
        kept,
        json!({ "record": "alice/tenir-record" }),
        "the context names no keeper"
    );

    // A run again makes the cluster, copies the images and installs Tenir.
    let output = sample.run(&["discover", "--json"]);
    let report = parsed(&output);
    let steps: Vec<&str> = report["plan"]["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .filter_map(|s| s["id"].as_str())
        .collect();
    for step in ["kind-cluster", "images", "install", "context", "kept"] {
        assert!(steps.contains(&step), "{step} is in the plan: {steps:?}");
    }
    assert!(
        !steps.contains(&"sample"),
        "the declaration on the record stays done: {steps:?}"
    );
}

#[tokio::test]
async fn a_leftover_branch_that_moved_after_its_pull_request_merged_is_left_and_named() {
    let sample = Sample::new(KeepWrong {
        from: From::BranchMoved,
        ..KeepWrong::default()
    })
    .await;
    let output = sample.run(&["--json", "--until", "sample"]);
    assert_eq!(output.status.code(), Some(1), "{}", both(&output));
    assert!(
        both(&output).contains(
            "alice/tenir-record has a branch declare/growth/echo already, which holds commits that no pull request has: rename or delete it"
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
        stdout(&words).contains("Step 16 of 19, sample (by tenir)"),
        "{}",
        stdout(&words)
    );
}
