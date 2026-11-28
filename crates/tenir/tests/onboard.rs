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
        steps.iter().all(|s| (s["by"] == "choose"
            || s["by"] == "click"
            || ["kind-cluster", "record", "runner", "gate"]
                .contains(&s["id"].as_str().unwrap_or_default()))
            == (s["built"] == true)),
        "the choices, the clicks, the kind cluster, the record, the runner and the gate are built, and nothing else yet"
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
        text.contains("Step 5 of 18, kind-cluster (by tenir): Create the kind cluster tenir"),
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
    assert_eq!(output.status.code(), Some(1), "{ran:#}");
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
    assert_eq!(output.status.code(), Some(1));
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

const QUICKSTART: &str = include_str!("../../../docs/quickstart.md");

/// The quickstart's step 4, by hand: the blocks of `people` and
/// `allocations` it has the person write, for a person alone, as it says:
/// "use your own login for `avery` and write `growth: [<your login>]`".
fn by_hand_charter(init: &str, login: &str) -> String {
    let at = QUICKSTART
        .find("so that `people` and `allocations` read:")
        .expect("the quickstart's step 4");
    let mut blocks = QUICKSTART[at..]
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

/// The quickstart's step 5 for a self-hosted runner on kind: the job on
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
    assert_eq!(output.status.code(), Some(2), "{stderr}");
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
            ResponseTemplate::new(204),
        ),
        (
            "POST",
            format!("{repo}/actions/variables"),
            ResponseTemplate::new(201),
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
    // The spike's container: kind's network, Docker's socket and its group,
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
    assert_eq!(state["gate"], json!({ "ruleset": 77, "checkedWith": 3 }));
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
    assert_eq!(output.status.code(), Some(2), "{stderr}");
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
    assert_eq!(output.status.code(), Some(2), "{stderr}");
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
    assert_eq!(output.status.code(), Some(2), "{stderr}");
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
    assert_eq!(state["gate"], json!({ "ruleset": 77 }), "{state:#}");
}

#[tokio::test]
async fn down_removes_the_runner_from_the_record_and_docker_before_the_cluster() {
    let gate = Gate::new(GateWrong::default()).await;
    let output = gate.run();
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    let output = gate.host.tenir(&["onboard", "down", "--api", &gate.api]);
    assert_eq!(output.status.code(), Some(1));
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
async fn a_gate_run_that_fails_before_its_check_is_named_at_once() {
    let gate = Gate::new(GateWrong {
        run_failed: true,
        ..GateWrong::default()
    })
    .await;
    let started = std::time::Instant::now();
    let output = gate.run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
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
