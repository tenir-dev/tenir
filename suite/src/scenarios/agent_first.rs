// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The first real answer from an agent: a member of the team declares the
//! notes sample, Tenir drafts it, the owner accepts the draft, and it is
//! placed on a platform Tenir builds for it; callers in the cluster reach it
//! through the door on a real Agent Substrate. Nothing is done by hand on
//! the platform, but the suite does two things a real platform does not:
//! the charter names the registry Tenir stages agents' images into by the
//! kind registry's address on the cluster's Docker network, over plain
//! HTTP, an address the suite writes into the record; and Tenir's image is
//! loaded into the nodes rather than pulled (see the last paragraph).
//!
//! The record holds a charter that lets growth run agents and lets the pods
//! of `agent-callers` call them. Ops make the registry's two Secrets in
//! `tenir-system`, as onboarding asks. alice, of growth, runs `tenir declare
//! --agent` with the sample's tag and two callers, and adds what she knows
//! (`fixtures/records/agent-first/declared/notes.yaml`), leaving out the
//! digest, the ready path and the kept directory. The keeper stages the
//! image into the charter's registry by its digest with a Job. A
//! declaration alone asks ops for nothing, and growth has no agent placed
//! yet, so Tenir does not try the image before the card: the card says it
//! was not tried and why, and nothing waits for ops before it. The scenario
//! checks that the draft names the staged image, held in that registry
//! under the sample's digest, and carries what the inspection read of the
//! image: port 80, `/healthz` from its health check, `/data` from its
//! volume. alice accepts with `tenir accept`. Then the keeper builds Agent
//! Substrate, the worker pool and the door, and no AX, and places the agent
//! with its team's session driver, which ops approve, the placement entry
//! and the actor template naming the staged image, and its platform checks
//! pass. notes is placed to be tried before it serves: while its trial
//! runs, caller-a, which it lists, gets 403 with the session driver's words
//! for a caller the file does not list, since the file lists the team's
//! trial account alone; its trial's Job's line is a pass by the trial's own
//! table, and Tenir opens the change that lets its callers in, in its own
//! words, and merges it with nothing asked of ops. Then,
//! from pods that call the door's address over
//! TLS with the cluster's trust bundle and a projected token for the door's
//! audience, as an owner's caller does:
//!
//! - a listed caller writes a note and reads it back in one session: one
//!   actor on Agent Substrate, read from Substrate;
//! - a second listed caller with the same session name gets an actor of its
//!   own, and neither reads the other's note;
//! - an account the agent does not list gets 403, a request without a token
//!   401, and no third actor exists;
//! - after growth's change of the agent's callers merges, dropping caller-b
//!   and listing stranger, the keeper places notes again
//!   alone and goes idle once the door serves it; then caller-b gets 403,
//!   with the driver's words for a caller the agent does not list, and
//!   stranger an answer, each within `CHANGE_HOLDS_WITHIN` of that,
//!   their times from the merge kept, and caller-a still reads its note.
//!   The reach is not changed here: the sample calls no host;
//! - growth's change of notes' `expireAfter` from the fixture's hour to
//!   2 minutes is placed again the same way, for agent-remove-tenir, which
//!   runs next on this platform. Until then no session of agent-first's can
//!   expire, however long its steps take;
//! - last, alice gives notes a scenario, with the pass rule 3 of 3, in a
//!   change of her own after everything else, so that no step before runs
//!   a proof: Tenir proves notes with one Job as the team's scenario
//!   account through its candidate route, each run a fresh session whose
//!   first note the sample numbers 1, merges the proof alone, and says notes
//!   kept; the proof's actors, read from Agent Substrate while it runs, are
//!   new, each its own, and none a caller's. notes'
//!   scenario keeps a note, suspends the session through the door's
//!   suspend call, and reads the note back, so its proof shows a suspend
//!   and a measured resume.
//!
//! What a second agent beside notes shows is in scenarios of their own, each
//! on a platform it builds as this one does ([`place_notes`]), so that they
//! can run side by side: `agent-tried-once`, `agent-refused` and
//! `agent-calls-agent`. The steps they share with this one are here.
//!
//! It also keeps what the findings register waits to see on a cluster: the
//! template as Substrate holds it beside the one the driver sent, the
//! non-root sample's port and kept directory, the driver's pods, their
//! certificates, its lease and its log, the door's readouts of the driver,
//! what the cluster's network plugin does with the driver's network policy,
//! the pull Secret (B6), and the keeper's checks of a platform with agents
//! (P4). Everything it saw goes under `agent-first/` in the suite's work
//! directory, which the suite workflow keeps as the artifact `agent-first`,
//! once no token, key or Secret value is found in it.
//!
//! The door's key relay and the session driver run Tenir's image as the
//! platform names it. The suite runs the keeper in its own process, so the
//! platform has no `tenir` component, and names the image of the release the
//! `tenir` pack pins: the suite loads this checkout's image into the nodes
//! under that tag before the build, and checks before the build that every
//! node still holds it and no pod named it otherwise: the stage Job runs it
//! under that tag too, since a kubelet that once pulls the same image with
//! a pod's Secret pulls the tag from ghcr.io for the door and the driver.
//! When the build or a rollout fails, the failure names each pod of the
//! door and the driver that is not ready, its node, the image each of its
//! containers ran and its last lines. So the answer holds for a release that
//! carries this checkout, not for the release of that tag as published:
//! 0.8.2's key relay asks the API server for the key set as
//! `application/json`, which the API server refuses with 406 (suite run
//! 48732380241), and its door then has no keys.
//!
//! The keeper's checks of the platform run the keeper's own code, but some
//! of what they read goes through the suite's port-forwards rather than the
//! network from the keeper's namespace: the door's status port (door/routes)
//! and the issuer's keys (issuer-keys, by the suite's own HTTPS client), and
//! Agent Substrate's API for the read of the access policies. The scenario's
//! network tries show a pod of `tenir-system` reaching the door's status
//! port; the keeper's own fetch of the issuer's keys from there is not
//! shown.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use serde_json::Value;
use std::sync::Arc;
use tempfile::TempDir;

use tenir_cluster::{Reader, Scope};
use tenir_keeper::trial::{ClusterTrials, TrialSettings};
use tenir_record::agent::AgentFile;
use tenir_record::changelog::CheckResult;

use super::NOT_BUILT;
use super::common::{self, lab};

#[path = "agent_called_by_task.rs"]
pub(super) mod called_by_task;
#[path = "agent_calls_agent.rs"]
pub(super) mod calling;
#[path = "agent_fault_worker.rs"]
pub(super) mod fault_worker;
#[path = "agent_refused.rs"]
pub(super) mod refused;
#[path = "agent_remove_tenir.rs"]
pub(super) mod remove_tenir;
#[path = "agent_sessions.rs"]
pub(super) mod sessions;
#[path = "agent_tried_once.rs"]
pub(super) mod tried_once;
#[path = "agent_upgrade.rs"]
pub(super) mod upgrade;
#[path = "agent_version.rs"]
pub(super) mod version;
use super::task::{image, image_from, root, run as command, tenir as command_tenir};
use crate::cluster::Cluster;
use crate::keeper::{drive_watched, tick_once};
use crate::substrate::Api;

const TEAM: &str = "growth";
/// What alice writes in her declaration of notes besides its image and its
/// callers, in the fixture's record: the suite takes it out of the record.
const DECLARED: &str = "declared/notes.yaml";
/// The callers alice names when she declares notes.
const DECLARED_CALLERS: [&str; 2] = ["pod:agent-callers/caller-a", "pod:agent-callers/caller-b"];
const AGENT: &str = "notes";
const RUNS: &str = "tenir-runs-growth";
const DOOR: &str = "tenir-door";
const CALLERS: &str = "agent-callers";
const SESSION: &str = "s1";
/// The door's address, as an owner's caller names it.
const DOOR_URL: &str = "https://agents.tenir-door.svc";
/// The audience of a caller's token.
const DOOR_AUDIENCE: &str = "https://agents.tenir-door.svc";
/// The lease the team's session drivers hold.
const LEASE: &str = "tenir-session-driver";
/// The longest the keeper may stand on one status. In suite run 48688791646
/// Agent Substrate's own install, the longest step of the build, held one
/// status for 2 min 32 s on the runner (Argo CD's wave 2 from 01:58:12 to
/// the step's check at 02:00:44); six minutes is more than twice that.
const ONE_STATUS: Duration = Duration::from_secs(360);
/// Agent Substrate's router's words for a session it is still resuming,
/// in its 503: a caller retries.
const STILL_RESUMING: &str = "still resuming";
/// The base of the callers' image: the one Tenir's own image starts from.
const ALPINE: &str =
    "alpine:3.24@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf";

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let trace = Trace::start(cluster, "agent-first")?;
    let outcome = scenario(cluster, &trace).await;
    ended(cluster, &trace, outcome)
}

/// Ends a scenario that builds a platform with an agent: keeps what the
/// cluster shows and checks the trace for secrets, whatever came of it.
fn ended(cluster: &Cluster, trace: &Trace, outcome: anyhow::Result<()>) -> anyhow::Result<()> {
    if let Err(e) = &outcome {
        trace.say(format!("FAILED: {e:#}"));
    }
    trace.collect(cluster);
    let clean = trace.check_secrets();
    outcome?;
    clean
}

/// What a scenario saw, under `<work>/<the scenario>`.
struct Trace {
    dir: PathBuf,
    record: Mutex<Option<(PathBuf, TempDir)>>,
    lines: Mutex<Vec<String>>,
}

impl Trace {
    fn start(cluster: &Cluster, name: &str) -> anyhow::Result<Self> {
        Self::at(cluster.work.join(name))
    }

    /// The trace of a scenario that runs on the platform another left, kept
    /// inside the other's, whose artifact then holds it too.
    fn under(cluster: &Cluster, name: &str) -> anyhow::Result<Self> {
        let first = crate::acceptance::goes_on_from(name)
            .with_context(|| format!("{name} goes on from no scenario"))?;
        Self::at(cluster.work.join(first).join(name))
    }

    fn at(dir: PathBuf) -> anyhow::Result<Self> {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            record: Mutex::new(None),
            lines: Mutex::new(Vec::new()),
        })
    }

    /// A line of the scenario's own output, printed and kept, with the
    /// runner's time.
    fn say(&self, line: impl Into<String>) {
        let line = line.into();
        println!("  {line}");
        let at = jiff::Timestamp::now().strftime("%H:%M:%S%.3f");
        let mut lines = self.lines.lock().unwrap_or_else(|p| p.into_inner());
        lines.push(format!("{at} {line}"));
        let _ = std::fs::write(self.dir.join("summary.txt"), lines.join("\n") + "\n");
    }

    fn write(&self, path: &str, text: &str) {
        let file = self.dir.join(path);
        if let Some(parent) = file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::write(&file, text) {
            println!("  could not keep {path}: {e}");
        }
    }

    /// What kubectl printed, or why it printed nothing, kept at `path`.
    fn kubectl(&self, cluster: &Cluster, path: &str, args: &[&str]) {
        let text = match cluster.kubectl(args) {
            Ok(out) => out,
            Err(e) => format!("kubectl {}: {e:#}\n", args.join(" ")),
        };
        self.write(path, &text);
    }

    /// Everything the cluster and the record hold that the artifact keeps:
    /// called on success and on failure alike.
    fn collect(&self, cluster: &Cluster) {
        // Agent Substrate's install runs in tenir-install: a failed build
        // says why only in the logs of its Job's pods, each try a pod.
        for namespace in [DOOR, RUNS, "tenir-system", "ate-system", "tenir-install"] {
            let pods = cluster
                .kubectl(&[
                    "-n",
                    namespace,
                    "get",
                    "pods",
                    "-o",
                    "jsonpath={range .items[*]}{.metadata.name} {.status.containerStatuses[*].restartCount}{\"\\n\"}{end}",
                ])
                .unwrap_or_default();
            for line in pods.lines() {
                let mut parts = line.split_whitespace();
                let Some(pod) = parts.next() else { continue };
                self.kubectl(
                    cluster,
                    &format!("logs/{namespace}/{pod}.log"),
                    &[
                        "-n",
                        namespace,
                        "logs",
                        pod,
                        "--all-containers",
                        "--prefix",
                        "--timestamps",
                    ],
                );
                if parts.any(|n| n != "0") {
                    self.kubectl(
                        cluster,
                        &format!("logs/{namespace}/{pod}.previous.log"),
                        &[
                            "-n",
                            namespace,
                            "logs",
                            pod,
                            "--all-containers",
                            "--prefix",
                            "--timestamps",
                            "--previous",
                        ],
                    );
                }
            }
        }
        self.kubectl(
            cluster,
            "cluster/tenir-install-jobs.txt",
            &["-n", "tenir-install", "describe", "jobs"],
        );
        for namespace in [RUNS, DOOR, CALLERS, "tenir-install"] {
            self.kubectl(
                cluster,
                &format!("events/{namespace}.yaml"),
                &["-n", namespace, "get", "events", "-o", "yaml"],
            );
        }
        // What Tenir rendered there, as the cluster holds it. No Secret is
        // read: the kinds are named, and the root CA's ConfigMap that every
        // namespace has is left out.
        for namespace in [RUNS, DOOR] {
            self.kubectl(
                cluster,
                &format!("rendered/{namespace}.yaml"),
                &[
                    "-n",
                    namespace,
                    "get",
                    "namespace,deployments,services,serviceaccounts,roles,rolebindings,networkpolicies,poddisruptionbudgets,resourcequotas,leases",
                    "-o",
                    "yaml",
                ],
            );
            self.kubectl(
                cluster,
                &format!("rendered/{namespace}-pods.yaml"),
                &["-n", namespace, "get", "pods", "-o", "yaml"],
            );
            let maps = cluster
                .kubectl(&[
                    "-n",
                    namespace,
                    "get",
                    "configmaps",
                    "-o",
                    "jsonpath={range .items[*]}{.metadata.name}{\"\\n\"}{end}",
                ])
                .unwrap_or_default();
            for map in maps.lines().filter(|m| *m != "kube-root-ca.crt") {
                self.kubectl(
                    cluster,
                    &format!("rendered/{namespace}-configmap-{map}.yaml"),
                    &["-n", namespace, "get", "configmap", map, "-o", "yaml"],
                );
            }
        }
        self.kubectl(
            cluster,
            "rendered/namespace-tenir-door.yaml",
            &["get", "namespace", DOOR, "-o", "yaml"],
        );
        self.kubectl(
            cluster,
            "cluster/pods.txt",
            &["get", "pods", "-A", "-o", "wide"],
        );
        self.kubectl(
            cluster,
            "cluster/nodes.txt",
            &["get", "nodes", "-o", "wide"],
        );
        self.kubectl(
            cluster,
            "cluster/argo-cd-applications.yaml",
            &["-n", "argocd", "get", "applications", "-o", "yaml"],
        );
        let record = self.record.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((bare, _)) = record.as_ref() {
            // Each finished step's checks, from the changelog, on failure too.
            match common::head_record(bare) {
                Ok(head) => keeper_checks(self, &head),
                Err(e) => self.write("keeper/step-checks.txt", &format!("the record: {e:#}\n")),
            }
            let git = |args: &[&str]| {
                Command::new("git")
                    .arg("-C")
                    .arg(bare)
                    .args(args)
                    .output()
                    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                    .unwrap_or_else(|e| format!("git {}: {e}", args.join(" ")))
            };
            self.write(
                "record/log.txt",
                &git(&["log", "--stat", "--format=fuller", "main"]),
            );
            self.write(
                "record/agent-and-platform-changes.patch",
                &git(&[
                    "log",
                    "-p",
                    "--format=fuller",
                    "main",
                    "--",
                    "charter",
                    "workloads",
                    "changelog",
                    "platform/lab/platform.yaml",
                    "platform/lab/apps",
                    "platform/lab/system/door",
                    "platform/lab/system/tenir-runs-growth",
                ]),
            );
        }
    }

    /// No token, key or Secret value in what is kept. Each value that
    /// Tenir's secret filter finds is masked where it stands, except a file's
    /// name (gitleaks' `generic-api-key` matches `credentialBundlePath:
    /// credential-bundle.pem`), and so is each JSON Web Token's shape; each
    /// is listed in `SECRETS-CHECK.txt` by file, line and rule, its value
    /// masked. Then the check runs again over what is left, as the workflow
    /// runs it before it uploads: anything left fails the scenario, and the
    /// workflow keeps nothing.
    fn check_secrets(&self) -> anyhow::Result<()> {
        let mut report = String::new();
        match crate::logs::mask(&self.dir) {
            Ok(masked) => {
                for file in &masked {
                    if file.whole {
                        report.push_str(&format!(
                            "{}: a secret over several lines: the whole file is kept as the filter redacts it\n",
                            file.file.display()
                        ));
                    }
                    for (finding, kind) in &file.findings {
                        report.push_str(&format!(
                            "{} {finding}\n",
                            match kind {
                                crate::logs::Kind::FileName => "KEPT, a file's name:",
                                crate::logs::Kind::Value => "MASKED:",
                            }
                        ));
                    }
                    for line in &file.tokens {
                        report.push_str(&format!(
                            "MASKED: {}:{line}: a JSON Web Token's shape, or the whole line\n",
                            file.file.display()
                        ));
                    }
                }
            }
            Err(e) => report.push_str(&format!("the traces could not be masked: {e:#}\n")),
        }
        let left = crate::logs::check_traces(&self.dir)
            .unwrap_or_else(|e| vec![format!("the check could not read the traces: {e:#}")]);
        let verdict = if left.is_empty() {
            "nothing left: after the masking above, Tenir's secret filter finds no value that is not a file's name, and no JSON Web Token or private key shows (tenir-suite --check-traces)\n".to_owned()
        } else {
            format!("FOUND, so nothing is kept:\n{}\n", left.join("\n"))
        };
        let report = if report.is_empty() {
            "the filter found nothing to mask\n".to_owned()
        } else {
            report
        };
        let known = "Some MASKED lines hold names that are no secrets, which gitleaks' generic-api-key matches by their field: suite/README.md lists those seen (postgres-connection-string, the sandbox runtime's digest attribute, Envoy's extension names).\n\n";
        self.write("SECRETS-CHECK.txt", &format!("{known}{report}\n{verdict}"));
        println!(
            "  the traces' check for secrets:\n{report}  {}",
            verdict.trim()
        );
        ensure!(left.is_empty(), "the traces hold secrets: {left:?}");
        Ok(())
    }
}

/// One HTTP exchange through the door, from a pod.
#[derive(Debug, Clone)]
struct Answer {
    status: u16,
    seconds: f64,
    headers: String,
    body: String,
}

/// A caller pod in `agent-callers`, or a pod that tries the network from
/// another namespace.
struct Caller<'a> {
    cluster: &'a Cluster,
    namespace: &'static str,
    pod: &'a str,
}

impl Caller<'_> {
    /// The pod's service account: the pod's own name, except for the
    /// scenario account's pod in the team's runs namespace.
    fn account(&self) -> &str {
        if self.namespace == RUNS {
            tenir_record::agent::SCENARIO_ACCOUNT
        } else {
            self.pod
        }
    }

    /// Runs a script in the pod and gives what it printed.
    fn sh(&self, script: &str) -> anyhow::Result<String> {
        self.sh_within(script, None)
    }

    /// [`Caller::sh`], stopped once `limit` has passed, when there is one.
    fn sh_within(&self, script: &str, limit: Option<Duration>) -> anyhow::Result<String> {
        let args = [
            "-n",
            self.namespace,
            "exec",
            self.pod,
            "-c",
            "caller",
            "--",
            "sh",
            "-c",
            script,
        ];
        match limit {
            Some(limit) => self.cluster.kubectl_within(&args, limit),
            None => self.cluster.kubectl(&args),
        }
    }

    /// One request to the door in the session `session`, as the pod's own
    /// client sends it: its projected token for the door's audience unless
    /// `token` is false, the session, and the cluster's trust bundle for the
    /// door's certificate. The token never leaves the pod: the script reads
    /// it there, and curl prints the answer's headers alone.
    ///
    /// With `pod_ip`, the connection goes to that door's pod rather than
    /// through the door's Service: the same name, the same certificate
    /// check and the same token, the connection alone made to that pod's
    /// port.
    fn call_at(
        &self,
        pod_ip: Option<&str>,
        session: &str,
        method: &str,
        path: &str,
        body: Option<&str>,
        token: bool,
    ) -> anyhow::Result<Answer> {
        let (rc, answer) = self.exchange_to(pod_ip, session, method, path, body, token, None)?;
        ensure!(
            rc == 0,
            "curl from {} ended with {rc}: {}{}",
            self.pod,
            answer.headers,
            answer.body
        );
        Ok(answer)
    }

    /// [`Caller::call_at`] through the door's Service, with curl's exit
    /// code beside what it read, whatever that code: a request cut before
    /// its answer reads as a code that is not 0. Its exec into the pod is
    /// stopped once `limit` has passed, when there is one.
    fn exchange_within(
        &self,
        session: &str,
        method: &str,
        path: &str,
        body: Option<&str>,
        token: bool,
        limit: Option<Duration>,
    ) -> anyhow::Result<(i32, Answer)> {
        self.exchange_to(None, session, method, path, body, token, limit)
    }

    /// [`Caller::exchange_within`], to the door's pod at `pod_ip` when one
    /// is given ([`Caller::call_at`]).
    #[allow(clippy::too_many_arguments)]
    fn exchange_to(
        &self,
        pod_ip: Option<&str>,
        session: &str,
        method: &str,
        path: &str,
        body: Option<&str>,
        token: bool,
        limit: Option<Duration>,
    ) -> anyhow::Result<(i32, Answer)> {
        let mut script = String::from(
            "d=$(mktemp -d); set -- --silent --show-error --max-time 70 --cacert /run/door/ca.pem -o \"$d/body\" -D \"$d/head\" -w '%{http_code} %{time_total}'",
        );
        if let Some(ip) = pod_ip {
            ensure!(
                ip.parse::<std::net::Ipv4Addr>().is_ok(),
                "not a pod's IPv4 address: {ip:?}"
            );
            let host = tenir_packs::render::door::HOST;
            // The door pod's port `https` (packs/door/templates/door.yaml),
            // which the Service's port 443 leads to.
            script.push_str(&format!(" --connect-to '{host}:443:{ip}:8443'"));
        }
        ensure!(
            session
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "a session name with other characters than letters, digits and '-'"
        );
        script.push_str(&format!(" -X {method} -H 'Tenir-Session: {session}'"));
        if token {
            script.push_str("; set -- \"$@\" -H \"Authorization: Bearer $(cat /run/door/token)\"");
        }
        if let Some(body) = body {
            ensure!(!body.contains('\''), "a body with a quote");
            script.push_str(&format!(
                "; set -- \"$@\" -H 'Content-Type: text/plain' --data-binary '{body}'"
            ));
        }
        script.push_str(&format!(
            "; out=$(curl \"$@\" '{DOOR_URL}{path}'); rc=$?; echo \"CURL $rc $out\"; echo HEAD; cat \"$d/head\" 2>/dev/null; echo BODY; cat \"$d/body\" 2>/dev/null"
        ));
        let out = self.sh_within(&script, limit)?;
        let (first, rest) = out.split_once('\n').unwrap_or((&out, ""));
        let mut words = first.split_whitespace();
        ensure!(words.next() == Some("CURL"), "not curl's line: {first}");
        let rc: i32 = words.next().unwrap_or("-1").parse().unwrap_or(-1);
        let status: u16 = words.next().unwrap_or("0").parse().unwrap_or(0);
        let seconds: f64 = words.next().unwrap_or("0").parse().unwrap_or(0.0);
        let (head, body) = rest
            .strip_prefix("HEAD\n")
            .unwrap_or(rest)
            .split_once("BODY\n")
            .unwrap_or((rest, ""));
        Ok((
            rc,
            Answer {
                status,
                seconds,
                headers: head.replace('\r', ""),
                body: body.to_owned(),
            },
        ))
    }

    /// Whether a TCP connection from the pod reaches `address`: curl's exit
    /// code and HTTP status, within five seconds.
    fn reach(&self, url: &str) -> anyhow::Result<(i32, String)> {
        let out = self.sh(&format!(
            "code=$(curl -sk -o /dev/null -w '%{{http_code}}' --max-time 5 '{url}'); echo \"$? $code\""
        ))?;
        let mut words = out.split_whitespace();
        let rc = words.next().unwrap_or("-1").parse().unwrap_or(-1);
        Ok((rc, words.next().unwrap_or_default().to_owned()))
    }
}

/// The calls, numbered, each kept as a file of its own.
struct Calls<'t> {
    trace: &'t Trace,
    n: usize,
}

impl Calls<'_> {
    /// A call, retried while the router answers that the session is still
    /// resuming, as a caller of a new session is to do. Each
    /// try is kept. Gives the last answer and the time of all tries.
    fn make(
        &mut self,
        what: &str,
        caller: &Caller<'_>,
        method: &str,
        path: &str,
        body: Option<&str>,
        token: bool,
    ) -> anyhow::Result<(Answer, f64)> {
        self.make_in(SESSION, what, caller, method, path, body, token)
    }

    /// [`Calls::make`], in the session `session`.
    #[allow(clippy::too_many_arguments)]
    fn make_in(
        &mut self,
        session: &str,
        what: &str,
        caller: &Caller<'_>,
        method: &str,
        path: &str,
        body: Option<&str>,
        token: bool,
    ) -> anyhow::Result<(Answer, f64)> {
        self.make_at(None, session, what, caller, method, path, body, token)
    }

    /// [`Calls::make_in`], to the door's pod at `pod_ip` when one is given
    /// ([`Caller::call_at`]).
    #[allow(clippy::too_many_arguments)]
    fn make_at(
        &mut self,
        pod_ip: Option<&str>,
        session: &str,
        what: &str,
        caller: &Caller<'_>,
        method: &str,
        path: &str,
        body: Option<&str>,
        token: bool,
    ) -> anyhow::Result<(Answer, f64)> {
        self.n += 1;
        let mut kept = format!(
            "request: {method} {DOOR_URL}{path}\nfrom: the pod {namespace}/{pod}, service account {account}\nheaders: Tenir-Session: {session}{auth}{kind}\nbody: {body}\ntrust: the live ClusterTrustBundle of {signer}, projected into the pod\n",
            pod = caller.pod,
            namespace = caller.namespace,
            account = caller.account(),
            auth = if token {
                format!(
                    "; Authorization: Bearer <the pod's projected token for {DOOR_AUDIENCE}, read in the pod and not kept>"
                )
            } else {
                "; no Authorization".into()
            },
            kind = if body.is_some() {
                "; Content-Type: text/plain"
            } else {
                ""
            },
            body = body.unwrap_or("(none)"),
            signer = crate::substrate::SERVICEDNS_SIGNER,
        );
        if let Some(ip) = pod_ip {
            kept.push_str(&format!(
                "connection: to the door's pod at {ip}, port 8443, not through the Service; the name and the certificate check are the Service's\n"
            ));
        }
        let started = Instant::now();
        let mut last = None;
        for attempt in 1..=6 {
            let at = jiff::Timestamp::now();
            let answer = caller.call_at(pod_ip, session, method, path, body, token)?;
            kept.push_str(&format!(
                "\n-- try {attempt}, sent {at}: status {}, {:.3} s (curl's time_total)\nanswer's headers:\n{}answer's body:\n{}\n",
                answer.status, answer.seconds, answer.headers, answer.body
            ));
            let resuming = answer.status == 503 && answer.body.contains(STILL_RESUMING);
            last = Some(answer);
            if !resuming {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        let all = started.elapsed().as_secs_f64();
        let answer = last.context("no try")?;
        kept.push_str(&format!(
            "\nin all: {all:.3} s from the first try to the last answer (kubectl exec included)\n"
        ));
        let name = format!(
            "calls/{:02}-{}.txt",
            self.n,
            what.replace(|c: char| !c.is_ascii_alphanumeric(), "-")
        );
        self.trace.write(&name, &kept);
        self.trace.say(format!(
            "call {} ({what}): {method} {path} from {}: {} in {:.3} s{}",
            self.n,
            caller.pod,
            answer.status,
            answer.seconds,
            if (all - answer.seconds).abs() > 2.0 {
                format!(", {all:.1} s with its tries")
            } else {
                String::new()
            }
        ));
        Ok((answer, all))
    }
}

/// What the build of the platform and notes' placement leave for the steps
/// after them.
struct Placed<'c> {
    keeper: common::SuiteKeeper<'static, 'c>,
    /// The record's bare repository.
    bare: PathBuf,
    /// alice's clone of the record.
    local: String,
    /// The sample agent's image, as the suite pushed it.
    notes: String,
    /// The callers' image.
    client: String,
    /// Tenir's image, as the platform names it.
    tenir: String,
    /// The image Tenir staged into the charter's registry for notes.
    staged: String,
    /// The user the sample's image config names.
    user: String,
    /// When the keeper went idle after notes' placement.
    idle: Instant,
    /// How many calls through the door were made and kept.
    calls: usize,
}

/// From nothing to notes placed and taking callers, by the product's own
/// path: the images, Tenir installed, ops' registry Secrets, alice's
/// `tenir declare` of notes, Tenir's draft and her acceptance, then the
/// keeper's build of the platform with the packs in effect and notes'
/// placement, which ops approve, the door and the driver rolled out.
/// `declared` gives what alice adds to her declaration from the fixture's.
async fn place_notes<'c>(
    cluster: &'c Cluster,
    trace: &Trace,
    declared: impl Fn(Vec<u8>) -> anyhow::Result<Vec<u8>>,
) -> anyhow::Result<Placed<'c>> {
    // The images: the sample agent, with the path that ends its process
    // and the one it answers 503 on itself, which agent-fault-worker asks
    // once each (its step 5), and the callers' client.
    let notes = image(
        AGENT,
        &root().join("fixtures/agents/notes"),
        &[
            format!("EXIT_PATH={}", fault_worker::EXIT_PATH),
            format!("ANSWER_503_PATH={}", fault_worker::ANSWER_503_PATH),
            format!("CALL_PATH={}", calling::CALL_PATH),
        ],
    )?;
    let client = image_from(
        "door-caller",
        ALPINE,
        "RUN apk add --no-cache curl ca-certificates",
    )?;
    trace.say(format!("the sample agent's image: {notes}"));
    trace.say(format!("the callers' image: {client}"));
    let config: Value = serde_json::from_str(&command("crane", &["config", &notes])?)?;
    let user = config["config"]["User"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    trace.say(format!(
        "the sample's image config names user {user:?}, exposes {}, and keeps {}",
        config["config"]["ExposedPorts"], config["config"]["Volumes"]
    ));
    ensure!(
        !user.is_empty() && !user.starts_with('0') && user != "root",
        "the sample runs as root: {user:?}"
    );

    let (tenir, tenir_id) = provide_tenir_image(cluster, trace)?;

    // The record: the charter alone. growth/notes comes from alice's
    // `tenir declare`, Tenir's draft and her acceptance below.
    // Agent Substrate pulls an actor's image itself, from atelet's pod, with
    // go-containerregistry: `localhost:5001`, the name the kubelet's
    // containerd maps to the kind registry, is atelet's own loopback there
    // (suite run 48760276904: `dial tcp [::1]:5001: connect: connection
    // refused`). Tenir stages an agent's image into the charter's registry,
    // which the cluster's nodes pull from: the charter names it at the kind
    // registry's address on the cluster's Docker network, which atelet and
    // the stage Job reach, over plain HTTP since it is a private address.
    let in_cluster = in_cluster_registry()?;
    let staging_registry = format!("{in_cluster}/tenir");
    trace.say(format!(
        "the charter names the registry Tenir stages agents' images into as the cluster reaches it, an address the suite writes into the record, over plain HTTP: {staging_registry}"
    ));
    let mut files = common::agent_first_files()?;
    let charter_path = "charter/lab.yaml".to_owned();
    let charter_text = String::from_utf8(
        files
            .get(&charter_path)
            .cloned()
            .flatten()
            .context("the fixture's charter")?,
    )?;
    let wraps = format!("  wraps: {}/tenir\n", crate::images::registry());
    ensure!(
        charter_text.contains(&wraps),
        "the fixture's charter does not name {wraps:?}"
    );
    let charter_text = charter_text.replacen(&wraps, &format!("  wraps: {staging_registry}\n"), 1);
    files.insert(charter_path, Some(charter_text.into_bytes()));
    // What alice writes in her declaration besides the image and callers.
    let declared = declared(
        files
            .remove(DECLARED)
            .flatten()
            .context("the fixture's declaration")?,
    )?;
    let (record, mut inputs) =
        common::prepare_from(cluster, files, true, common::ArgoImages::Installed)
            .context(NOT_BUILT)?;
    // This checkout's image goes by one name in these scenarios: the
    // release's tag it is loaded under. `prepare_from` gives the keeper the
    // name the suite built it into, and the keeper renders that name into
    // AX's `tenirImage` (its database's init container, the wrap and the run
    // driver's Jobs, the credential restart): a pod that names it so makes
    // its node's kubelet pull it, and from then on that kubelet verifies the
    // tag against ghcr.io for the next pod, which does not exist for a
    // release not published yet.
    inputs.keeper_image = tenir.clone();
    registry_secrets(cluster)?;
    trace.say("ops made tenir-registry-push and tenir-registry-pull in tenir-system, as onboarding asks, and nowhere else");

    // The keeper builds and places, with nothing done by hand; ops approve
    // what waits for them.
    let reader: &'static Reader = Box::leak(Box::new(cluster.keeper_reader().await?));
    let (mut keeper, bare, dir) = common::keeper(cluster, reader, record, inputs)?;
    // The keeper stages a declared agent's image, and places workloads,
    // only with its trials, as it runs in the cluster
    // (crates/tenir/src/cmd/keeper.rs): without them it never places
    // anything (suite run 48738340341 built the platform and stood idle). An
    // agent's image is copied as it is, never wrapped or run, and this
    // platform has no AX; the settings are a task scenario's, with the
    // charter's registry reached over plain HTTP.
    //
    // The stage Job runs this checkout's image as loaded, under the
    // release's tag, which is also the name the keeper's inputs carry here,
    // never the name it was built into (`TENIR_SUITE_IMAGE`, in the kind
    // registry): a kubelet that pulls that image with the Job's
    // pull Secret records the pull, and from then on verifies the image on
    // that node for every pod; the door's key relay, which has no such
    // Secret, then pulls the release's tag from ghcr.io, the published
    // release (suite run 49080087280: `Pulling image
    // "ghcr.io/tenir-dev/tenir:0.8.2"` on tenir-suite-worker, after the stage
    // Job, and the key relay's `unrecognized subcommand 'key-relay'`).
    let mut trial = TrialSettings::new(tenir.clone(), "http://ax-server.ax-system.svc:8080");
    trial.job_endpoints = [
        format!("{}=http://kind-registry:5000", crate::images::registry()),
        format!("{in_cluster}=http://{in_cluster}"),
    ]
    .iter()
    .map(|e| e.parse().map_err(|e| anyhow::anyhow!("{e}")))
    .collect::<anyhow::Result<_>>()?;
    // The keeper, on this machine, reads the registry that the charter names
    // under its address on the cluster's network at this machine's name.
    trial.endpoints = vec![
        crate::images::host_endpoint()?
            .parse()
            .map_err(|e| anyhow::anyhow!("{e}"))?,
    ];
    let writer = cluster.keeper_writer(Scope::tenir()).await?;
    keeper.trials = Some(Arc::new(ClusterTrials {
        reader: reader.clone(),
        writer: writer.clone(),
        settings: trial,
    }));
    // The runs lister the keeper has in the cluster (crates/tenir/src/cmd/
    // keeper.rs): an upgrade's pause step waits on it for the runs in
    // flight, and fails without it. A platform with agents alone has no
    // task, so it lists nothing and the pause goes on; nothing else of
    // agent-first's path reads it.
    keeper.runs = Some(Arc::new(tenir_keeper::runs::ClusterRuns {
        reader: reader.clone(),
        writer,
    }));
    let local = dir.path().display().to_string();
    *trace.record.lock().unwrap_or_else(|p| p.into_inner()) = Some((bare.clone(), dir));

    // alice declares notes, Tenir drafts it, and she accepts the draft.
    let declared_at = Instant::now();
    let staged = declare_and_accept(
        cluster,
        trace,
        &keeper,
        &local,
        &notes,
        &declared,
        (&tenir, &tenir_id),
    )
    .await?;
    trace.say(format!(
        "from alice's tenir declare to her accepted draft, with no platform built and nothing asked of ops: {} s (the runner's time)",
        declared_at.elapsed().as_secs()
    ));

    // The platform is built for the accepted agent, and notes placed, to be
    // tried before it serves: the keeper is driven until its trial runs.
    let build = Instant::now();
    let notes_ref =
        tenir_record::values::WorkloadRef::parse("growth/notes").map_err(|e| anyhow::anyhow!(e))?;
    let (mut opened, tried) = crate::keeper::drive_until(
        &keeper,
        cluster,
        "avery",
        Duration::from_secs(5400),
        Some(ONE_STATUS),
        &|s| being_tried(s, &notes_ref),
        true,
    )
    .await
    .map_err(|e| with_pods_not_ready(cluster, e))
    .context(NOT_BUILT)?;
    let said_of_agents = || -> Vec<String> {
        keeper
            .agents_said()
            .iter()
            .map(|(w, why)| format!("{w}: {why}"))
            .collect()
    };
    if !opened.iter().any(|t| t == "Place growth/notes on lab") {
        anyhow::bail!(
            "the keeper opened no change that places notes; what it says of each agent: {:?}",
            said_of_agents()
        );
    }
    ensure!(
        tried,
        "the keeper went idle and never tried notes before it serves; what it says of each agent: {:?}",
        said_of_agents()
    );
    let entry = common::head_record(&bare)?
        .platforms
        .get(&lab())
        .and_then(|p| p.agents.iter().find(|a| a.workload == notes_ref).cloned())
        .context("notes is not placed")?;
    ensure!(
        entry.trying,
        "notes is placed without the mark that it is tried before it serves"
    );
    trace.say(format!(
        "notes is placed with trying: true, and its trial runs; the keeper says: {}",
        keeper
            .agents_said()
            .get(&notes_ref)
            .cloned()
            .unwrap_or_default()
    ));
    rolled_out(cluster, DOOR, "door").map_err(|e| with_pods_not_ready(cluster, e))?;
    rolled_out(cluster, RUNS, "session-driver").map_err(|e| with_pods_not_ready(cluster, e))?;

    // The callers: two the agent lists, and one it does not.
    callers(cluster, &client)?;
    trace.say(format!(
        "callers in {CALLERS}: caller-a and caller-b, which notes lists, and stranger, which it does not"
    ));
    let a = Caller {
        cluster,
        namespace: CALLERS,
        pod: "caller-a",
    };
    let mut calls = Calls { trace, n: 0 };
    let base = format!("/{TEAM}/{AGENT}");
    // While it is tried, a caller it lists is refused, in the driver's words
    // for a caller the file does not list: the file lists the trial account
    // alone.
    refused_while_tried(&mut calls, &a, &format!("{base}/notes"), AGENT)?;

    // Its trial passes, and Tenir lets the callers in, alone.
    let (more, _) = crate::keeper::drive_until(
        &keeper,
        cluster,
        "avery",
        Duration::from_secs(900),
        Some(ONE_STATUS),
        &|_| false,
        true,
    )
    .await
    .map_err(|e| with_pods_not_ready(cluster, e))?;
    opened.extend(more);
    // The moment the keeper went idle: what a caller who acts on it meets is
    // timed from here.
    let idle = Instant::now();
    for title in &opened {
        trace.say(format!("the keeper opened: {title}"));
    }
    let_in_by_tenir(trace, &keeper, &local, &notes_ref, &opened, true)?;
    let built = build.elapsed();
    trace.say(format!(
        "notes was placed, the door and the driver ready, in {} s after alice's acceptance (the runner's time), {} pull requests",
        built.as_secs(),
        opened.len()
    ));
    // growth's first agent brings its team's objects: ops approved its
    // placement, as they approve the build, and nothing else
    // (`let_in_by_tenir`): the change that lets its callers in waited for
    // nobody.
    // Only once alice accepted does the keeper propose the platform: its
    // build first, then notes' placement, nothing before the build.
    let placed_at = opened
        .iter()
        .position(|t| t == "Place growth/notes on lab")
        .context("the keeper opened no change that places notes after alice's acceptance")?;
    let built_at = opened
        .iter()
        .position(|t| common::a_build_step_for_ops(t))
        .with_context(|| {
            format!("the keeper placed notes with no build of the platform after alice's acceptance: {opened:?}")
        })?;
    ensure!(
        built_at < placed_at,
        "after alice's acceptance the keeper placed notes before it proposed the platform's build: {opened:?}"
    );
    ensure!(
        opened.iter().any(|t| t == "Place growth/notes on lab"),
        "the keeper opened no change that places notes: {opened:?}"
    );

    Ok(Placed {
        keeper,
        bare,
        local,
        notes,
        client,
        tenir,
        staged,
        user,
        idle,
        calls: calls.n,
    })
}

async fn scenario(cluster: &Cluster, trace: &Trace) -> anyhow::Result<()> {
    let Placed {
        keeper,
        bare,
        client,
        tenir,
        staged,
        user,
        idle,
        calls: made,
        ..
    } = place_notes(cluster, trace, Ok).await?;
    let notes_ref =
        tenir_record::values::WorkloadRef::parse("growth/notes").map_err(|e| anyhow::anyhow!(e))?;
    let a = Caller {
        cluster,
        namespace: CALLERS,
        pod: "caller-a",
    };
    let b = Caller {
        cluster,
        namespace: CALLERS,
        pod: "caller-b",
    };
    let stranger = Caller {
        cluster,
        namespace: CALLERS,
        pod: "stranger",
    };
    // The calls go on being numbered after those place_notes made.
    let mut calls = Calls { trace, n: made };
    let base = format!("/{TEAM}/{AGENT}");

    // The platform: Agent Substrate, the worker pool and the door, and no AX.
    let head = common::head_record(&bare)?;
    let platform = head
        .platforms
        .get(&lab())
        .context("the record has no platform")?;
    let packs: Vec<&str> = platform
        .components
        .iter()
        .map(|c| c.pack.as_str())
        .collect();
    trace.say(format!("the platform's components: {packs:?}"));
    for pack in ["agent-substrate", "worker-pool", "door"] {
        ensure!(
            packs.contains(&pack),
            "no {pack} on the platform: {packs:?}"
        );
    }
    ensure!(
        !packs.contains(&"ax"),
        "AX is on a platform with agents only"
    );
    let ax = cluster.kubectl(&[
        "get",
        "namespace",
        "ax-system",
        "--ignore-not-found",
        "-o",
        "name",
    ])?;
    ensure!(ax.trim().is_empty(), "the cluster has AX's namespace: {ax}");
    trace.say("no AX: not in the record, and no ax-system namespace");
    let placed: Vec<String> = platform
        .agents
        .iter()
        .map(|a| a.workload.to_string())
        .collect();
    ensure!(placed == ["growth/notes"], "placed agents: {placed:?}");
    let notes_entry = platform
        .agents
        .iter()
        .find(|a| a.workload == notes_ref)
        .context("notes is not placed")?;
    ensure!(
        notes_entry.trial.is_none(),
        "notes is placed as a trial's entry, not as accepted"
    );
    ensure!(
        !notes_entry.trying,
        "notes is still marked as tried before it serves once the keeper is idle"
    );
    let placed_image = notes_entry.image.to_string();
    ensure!(
        placed_image == staged,
        "the placed image is {placed_image}, not the staged {staged}"
    );
    let agent_file = cluster.kubectl(&[
        "-n",
        RUNS,
        "get",
        "configmap",
        AGENT,
        "-o",
        "jsonpath={.data.agent\\.yaml}",
    ])?;
    ensure!(
        agent_file.contains(&staged),
        "the agent's file in {RUNS} does not name the staged image {staged}"
    );
    trace.say(format!(
        "the placement entry and the actor template in the agent's file name the staged image, {staged}"
    ));

    // The keeper's checks: each step's, from the changelog, and the
    // platform's as it looks at it now.
    keeper_checks(trace, &head);
    // The door takes up the agent's routes when the kubelet has carried the
    // changed ConfigMap into its pods and Envoy has reloaded its files: in
    // suite run 48744800991 neither door pod held them 38 s after the
    // placement merged. The checks are asked again every 10 s, for at most
    // ONE_STATUS, each failing round kept; every check must pass.
    // How long after the keeper went idle every door pod held the routes:
    // the first round whose door/routes check passed, and the last before
    // it that failed (the keeper does not wait for them).
    let asked = Instant::now();
    let mut rounds = String::new();
    let mut routes_failed_at: Option<f64> = None;
    let mut routes_held_at: Option<f64> = None;
    let (checks, lines) = loop {
        let checks = keeper.checker.platform(&head, &lab(), &keeper.packs).await;
        let at = idle.elapsed().as_secs_f64();
        let routes: Vec<&CheckResult> = checks
            .iter()
            .filter(|c| c.name == "door/routes")
            .map(|c| &c.result)
            .collect();
        if routes_held_at.is_none() {
            if !routes.is_empty() && routes.iter().all(|r| **r == CheckResult::Passed) {
                routes_held_at = Some(at);
            } else {
                routes_failed_at = Some(at);
            }
        }
        let lines: Vec<String> = checks
            .iter()
            .map(|c| format!("{} {:?}: {}", c.name, c.result, c.evidence))
            .collect();
        let passed = checks.iter().all(|c| c.result == CheckResult::Passed);
        if passed || asked.elapsed() > ONE_STATUS {
            break (checks, lines);
        }
        rounds.push_str(&format!(
            "-- {:.0} s after the keeper went idle, not all passed:\n{}\n",
            asked.elapsed().as_secs_f64(),
            lines
                .iter()
                .zip(&checks)
                .filter(|(_, c)| c.result != CheckResult::Passed)
                .map(|(l, _)| l.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        ));
        tokio::time::sleep(Duration::from_secs(10)).await;
    };
    trace.say(format!(
        "the keeper's platform checks, asked from the moment the keeper went idle: {} in {:.0} s",
        if checks.iter().all(|c| c.result == CheckResult::Passed) {
            "all passed"
        } else {
            "not all passed"
        },
        asked.elapsed().as_secs_f64()
    ));
    if !rounds.is_empty() {
        trace.write("keeper/platform-checks-before.txt", &rounds);
    }
    let routes_line = match (routes_held_at, routes_failed_at) {
        (Some(held), Some(failed)) => format!(
            "the door's routes after the keeper went idle: door/routes failed at {failed:.0} s and passed at {held:.0} s (asked every 10 s, the runner's clock), so every door pod held the new routes between {failed:.0} and {held:.0} s after the keeper went idle; the keeper does not wait for them"
        ),
        (Some(held), None) => format!(
            "the door's routes after the keeper went idle: door/routes passed at its first asking, {held:.0} s after the keeper went idle (the runner's clock)"
        ),
        (None, _) => format!(
            "the door's routes after the keeper went idle: door/routes had not passed {:.0} s after the keeper went idle",
            idle.elapsed().as_secs_f64()
        ),
    };
    trace.write(
        "keeper/routes-after-idle.txt",
        &(routes_line.clone() + "\n"),
    );
    trace.say(routes_line);
    trace.write("keeper/platform-checks.txt", &(lines.join("\n") + "\n"));
    for line in &lines {
        trace.say(format!("platform check {line}"));
    }
    let failed: Vec<&String> = checks
        .iter()
        .zip(&lines)
        .filter(|(c, _)| c.result != CheckResult::Passed)
        .map(|(_, l)| l)
        .collect();
    ensure!(
        failed.is_empty(),
        "the keeper's platform checks do not all pass: {failed:?}"
    );
    for wanted in [
        "router-identities",
        "access-policies",
        "issuer-keys",
        "egress-trust",
    ] {
        ensure!(
            checks
                .iter()
                .any(|c| c.name.ends_with(&format!("/{wanted}"))),
            "P4: the keeper did not look at {wanted}"
        );
    }
    trace.say("P4: passed, by the keeper's own code against the cluster's API: the router's argument as its pods run it (router-identities) and the trust bundle's writer (egress-trust); by the keeper's own code with its own token, through the suite's port-forward to Agent Substrate's API: a viewer's read of the access policies (access-policies); through the suite's port-forwards: the issuer's keys, fetched by the suite's own HTTPS client verified by the servicedns trust bundle (issuer-keys), and each door pod's status port (door/routes). The network path from the keeper's own namespace to the issuer is not shown; to the door's status port, only by the network tries below");

    // The session driver: two replicas, one leading, admitted and given
    // their certificates.
    let leader = driver_pods(cluster, trace, &tenir)?;

    let api = Api::default();

    // caller-a writes and reads back, in one session.
    let note_a = "a note of caller-a in session s1";
    let (first, first_all) = calls.make(
        "caller-a writes a note",
        &a,
        "POST",
        &format!("{base}/notes"),
        Some(note_a),
        true,
    )?;
    ensure!(
        first.status == 201,
        "caller-a's note: {} {}",
        first.status,
        first.body
    );
    let one = actors(cluster, &api, trace, "after caller-a's first call").await?;
    ensure!(
        one.len() == 1,
        "after caller-a's first call, Substrate holds {} actors: {one:?}",
        one.len()
    );
    let (second, _) = calls.make(
        "caller-a reads its notes",
        &a,
        "GET",
        &format!("{base}/notes"),
        None,
        true,
    )?;
    ensure!(
        second.status == 200,
        "caller-a's read: {} {}",
        second.status,
        second.body
    );
    ensure!(
        notes_of(&second.body)? == [note_a],
        "caller-a read {:?}",
        second.body
    );
    let still = actors(cluster, &api, trace, "after caller-a's second call").await?;
    ensure!(
        still == one,
        "caller-a's second call reached another actor: {still:?}, before {one:?}"
    );
    trace.say(format!(
        "caller-a: two answers (201 to the write, 200 to the read), one actor {}, and the second call read what the first wrote",
        one[0]
    ));
    // A1, from the actor itself: the user it runs as, its kept directory's
    // owner and mode, and the id its process chose at start, asked twice in
    // caller-a's session.
    let mut answered = Vec::new();
    for n in ["first", "second"] {
        let (said, _) = calls.make(
            &format!("caller-a asks the actor what it runs as, the {n} time"),
            &a,
            "GET",
            &format!("{base}/process"),
            None,
            true,
        )?;
        ensure!(
            said.status == 200,
            "caller-a's /process: {} {}",
            said.status,
            said.body
        );
        let process: Value = serde_json::from_str(said.body.trim())
            .with_context(|| format!("/process answered {:?}", said.body))?;
        answered.push(process);
    }
    let (p1, p2) = (&answered[0], &answered[1]);
    ensure!(
        p1["uid"] == 10001 && p1["gid"] == 10001,
        "A1: the actor runs as uid {} gid {}, not 10001",
        p1["uid"],
        p1["gid"]
    );
    ensure!(
        p1["dir"]["path"] == "/data" && p1["dir"]["writable"] == true,
        "A1: the actor cannot write its kept directory: {}",
        p1["dir"]
    );
    ensure!(
        p1["process"].as_str().is_some_and(|id| id.len() == 32) && p1["process"] == p2["process"],
        "caller-a's two calls reached two processes: {} and {}",
        p1["process"],
        p2["process"]
    );
    let after_process = actors(cluster, &api, trace, "after caller-a's /process calls").await?;
    ensure!(
        after_process == one,
        "caller-a's /process calls reached another actor: {after_process:?}, before {one:?}"
    );
    trace.say(format!(
        "A1: the actor answered, on /process through the door, twice in caller-a's session: uid {} gid {}, its kept directory {} owned by {}:{} mode {} and writable by it, and process {} both times (one process); it bound port 80 and its note came back from /data (the image config names user {user})",
        p1["uid"],
        p1["gid"],
        p1["dir"]["path"],
        p1["dir"]["uid"],
        p1["dir"]["gid"],
        p1["dir"]["mode"],
        p1["process"],
    ));
    trace.say(format!(
        "times: first call {:.3} s ({first_all:.1} s with its tries), second call {:.3} s (the runner's)",
        first.seconds, second.seconds
    ));

    // The template as Substrate holds it, beside the one the driver sent.
    let template = template_read_back(cluster, &api, trace, &staged).await?;

    // caller-b, the same session name: an actor of its own.
    let note_b = "a note of caller-b in session s1";
    let (empty, _) = calls.make(
        "caller-b reads with the same session name",
        &b,
        "GET",
        &format!("{base}/notes"),
        None,
        true,
    )?;
    ensure!(
        empty.status == 200,
        "caller-b's first read: {} {}",
        empty.status,
        empty.body
    );
    ensure!(
        notes_of(&empty.body)?.is_empty(),
        "caller-b read caller-a's notes: {}",
        empty.body
    );
    let (wrote, _) = calls.make(
        "caller-b writes a note",
        &b,
        "POST",
        &format!("{base}/notes"),
        Some(note_b),
        true,
    )?;
    ensure!(
        wrote.status == 201,
        "caller-b's note: {} {}",
        wrote.status,
        wrote.body
    );
    let (read_b, _) = calls.make(
        "caller-b reads its notes",
        &b,
        "GET",
        &format!("{base}/notes"),
        None,
        true,
    )?;
    ensure!(
        read_b.status == 200 && notes_of(&read_b.body)? == [note_b],
        "caller-b read {:?}",
        read_b.body
    );
    let (read_a, _) = calls.make(
        "caller-a reads its notes again",
        &a,
        "GET",
        &format!("{base}/notes"),
        None,
        true,
    )?;
    ensure!(
        read_a.status == 200 && notes_of(&read_a.body)? == [note_a],
        "caller-a read {:?}",
        read_a.body
    );
    let two = actors(cluster, &api, trace, "after caller-b's calls").await?;
    ensure!(
        two.len() == 2 && two.contains(&one[0]),
        "after caller-b's calls, Substrate holds {two:?}"
    );
    trace.say(format!(
        "caller-b, with the same session name, has an actor of its own: {two:?}; neither read the other's note"
    ));

    // An account the agent does not list, and a request without a token.
    let (refused, _) = calls.make(
        "stranger, not listed, calls",
        &stranger,
        "GET",
        &format!("{base}/notes"),
        None,
        true,
    )?;
    ensure!(
        refused.status == 403,
        "stranger got {} {}",
        refused.status,
        refused.body
    );
    let (anonymous, _) = calls.make(
        "caller-a without a token",
        &a,
        "GET",
        &format!("{base}/notes"),
        None,
        false,
    )?;
    ensure!(
        anonymous.status == 401,
        "a request without a token got {} {}",
        anonymous.status,
        anonymous.body
    );
    let after = actors(cluster, &api, trace, "after the refusals").await?;
    ensure!(
        after == two,
        "the refusals changed the actors: {after:?}, before {two:?}"
    );
    trace.say("stranger got 403 and a request without a token 401, and no third actor exists");

    // On the driver's next passes: the version is still usable.
    still_usable(cluster, &api, trace, &template).await?;

    // The door finds the leader, and what the network plugin does.
    door_readouts(cluster, trace, &client, &leader).await?;
    network_policies(cluster, trace, &a, &leader, &client)?;
    driver_log(cluster, trace)?;
    pull_secret(cluster, trace, &lines)?;

    // The owner's merged change drops caller-b and lists
    // stranger. Tenir places notes again, and the change holds.
    callers_change(
        cluster,
        trace,
        &keeper,
        &mut calls,
        &base,
        (&a, &b, &stranger),
        &two,
    )
    .await?;
    // The keeper's right in growth's runs namespace starts the trial's own
    // Job and nothing else, and that Job reaches no serving agent.
    // From here each step is judged, and a step that fails does not stop
    // the ones after it: the scenario fails at its end, naming each step
    // that failed, so that one run shows all of them.
    let mut failed = Vec::new();
    let mut judged = |step: &str, outcome: anyhow::Result<()>| {
        if let Err(e) = outcome {
            trace.say(format!("FAILED, {step}: {e:#}"));
            failed.push(format!("{step}: {e:#}"));
        }
    };
    judged("the guard step", keeper_guard(cluster, trace, &keeper));
    // agent-remove-tenir, which runs next on this platform, needs a short
    // expiry; agent-first's own sessions kept the fixture's long one.
    judged(
        "notes' short expiry",
        short_expiry(cluster, trace, &keeper).await,
    );
    // alice gives notes a scenario: Tenir proves it, each run in a fresh
    // session through the candidate route, and it is kept.
    judged(
        "notes proven and kept",
        proven(cluster, trace, &keeper, AGENT, NOTES_PROOF, true).await,
    );
    ensure!(failed.is_empty(), "{}", failed.join("; "));
    Ok(())
}

/// Whether the keeper's status is that `agent`'s trial before it serves
/// runs: its words, from the keeper's own.
fn being_tried(status: &tenir_keeper::Status, agent: &tenir_record::values::WorkloadRef) -> bool {
    matches!(status, tenir_keeper::Status::Materialising { workload, why }
    if *workload == agent.to_string()
        && why.starts_with(&format!(
            "{}: {}",
            tenir_keeper::serving_trial::NOT_SERVING,
            tenir_keeper::serving_trial::BEING_TRIED
        )))
}

/// A caller that `agent`'s accepted file lists calls it while it is tried
/// before it serves: refused with 403, in the session driver's own words
/// for a caller the file does not list, since the file lists the trial
/// account alone.
fn refused_while_tried(
    calls: &mut Calls<'_>,
    caller: &Caller<'_>,
    path: &str,
    agent: &str,
) -> anyhow::Result<()> {
    let what = format!(
        "{} calls {agent} while it is tried before it serves",
        caller.pod
    );
    let (answer, _) = calls.make(&what, caller, "GET", path, None, true)?;
    let says = tenir_sessions::ask::Refusal::NotACaller {
        agent: agent.to_owned(),
        caller: format!("pod:{}/{}", caller.namespace, caller.pod),
    }
    .to_string();
    ensure!(
        answer.status == 403 && answer.body.contains(&says),
        "{what}: {} {}, not 403 with {says:?}",
        answer.status,
        answer.body
    );
    Ok(())
}

/// The pull requests of the record's host under `local`, by number: their
/// title, body and state.
fn pulls_of(local: &str) -> anyhow::Result<Vec<Value>> {
    let mut pulls = Vec::new();
    for entry in std::fs::read_dir(std::path::Path::new(local).join("pulls"))? {
        let text = std::fs::read_to_string(entry?.path())?;
        pulls.push(serde_json::from_str::<Value>(&text)?);
    }
    pulls.sort_by_key(|p| p["number"].as_u64().unwrap_or(0));
    Ok(pulls)
}

/// The change that lets `agent`'s callers in was opened, in the keeper's
/// own words, and merged with nothing asked of ops; its trial's line, as
/// the keeper read it, is a pass by the trial's own table. `first` is
/// whether the agent was placed for the first time in what `opened` holds.
fn let_in_by_tenir<G, C>(
    trace: &Trace,
    keeper: &tenir_keeper::Keeper<tenir_githost::local::LocalHost, tenir_keeper::GitDir, G, C>,
    local: &str,
    agent: &tenir_record::values::WorkloadRef,
    opened: &[String],
    first: bool,
) -> anyhow::Result<()>
where
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: tenir_keeper::execute::Checker + Sync,
{
    use tenir_keeper::serving_trial::{let_in_body, let_in_title};
    let title = let_in_title(agent, &lab());
    let placed_title = if first {
        format!("Place {agent} on lab")
    } else {
        format!("Place {agent} again on lab")
    };
    let placed_at = opened
        .iter()
        .position(|t| *t == placed_title)
        .with_context(|| format!("no change {placed_title:?}: {opened:?}"))?;
    let let_in_at = opened
        .iter()
        .position(|t| *t == title)
        .with_context(|| format!("no change {title:?} after its trial: {opened:?}"))?;
    ensure!(
        placed_at < let_in_at,
        "the callers of {agent} were let in before it was placed: {opened:?}"
    );
    let pulls = pulls_of(local)?;
    let pull = pulls
        .iter()
        .rev()
        .find(|p| p["title"] == title.as_str())
        .with_context(|| format!("no pull request {title:?}"))?;
    ensure!(
        pull["state"] == "merged" || pull["state"] == "Merged",
        "{title}: {}",
        pull["state"]
    );
    ensure!(
        pull["body"] == let_in_body(agent).as_str(),
        "{title} says {}, not the keeper's words that its trial passed",
        pull["body"]
    );
    let placed_number = pulls
        .iter()
        .rev()
        .find(|p| p["title"] == placed_title.as_str())
        .and_then(|p| p["number"].as_u64())
        .with_context(|| format!("no pull request {placed_title:?}"))?;
    let (_, seen) = keeper
        .trials_read()
        .into_iter()
        .rev()
        .find(|(n, _)| *n == placed_number)
        .with_context(|| format!("the keeper read no line of {agent}'s trial before it serves"))?;
    // The trial ran at the entry's own size: the accepted one.
    let entry = common::head_record(keeper.host.repository())?
        .platforms
        .get(&lab())
        .and_then(|p| p.agents.iter().find(|a| a.workload == *agent).cloned())
        .with_context(|| format!("{agent} is not placed"))?;
    let size = tenir_keeper::agent_trial::Size {
        cpu: entry.allocation.cpu.clone(),
        memory: entry.allocation.memory.clone(),
    };
    let ready = entry
        .serve
        .ready
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_default();
    let verdict = tenir_keeper::agent_trial::judge(&seen, &ready, &size, &size, &[]);
    ensure!(
        matches!(verdict, tenir_keeper::agent_trial::Verdict::Answered(_)),
        "the trial of {agent} before it serves: {verdict:?}"
    );
    trace.write(
        &format!("keeper/trial-before-serving-{}.json", agent.name),
        &serde_json::to_string_pretty(&seen)?,
    );
    trace.say(format!(
        "{agent} was tried before it serves: its Job's line, as the keeper read it, is {verdict:?}; Tenir opened #{} \"{title}\" and merged it: {}",
        pull["number"],
        let_in_body(agent)
    ));
    if first && agent.name.as_str() == AGENT {
        // growth's first agent: ops approve the build and its placement,
        // which brings the team's objects, and nothing else.
        crate::keeper::waited_for_ops(&|t| common::a_build_step_for_ops(t) || t == placed_title)?;
    } else {
        crate::keeper::none_waited_for_ops(&[placed_title.as_str(), title.as_str()])?;
    }
    Ok(())
}

/// The agent the second declaration names: the sample built to listen on
/// 8080 whatever `PORT` says.
const ELSEWHERE: &str = "notes-8080";

/// The agent the third declaration names: the notes sample again, whose
/// trial holds.
const TWIN: &str = "notes-twin";

/// How long the scenario waits for the card of notes: the stage of its
/// image, with no trial, since growth has no agent placed yet.
const CARD_WITHIN: Duration = Duration::from_secs(1200);

/// How long a trial's leftovers may take to go once its result is read or
/// its entry taken off: the keeper's deletion of the Job, the engine's
/// pruning of the file, and two of the driver's passes for the template.
const LEFT_WITHIN: Duration = Duration::from_secs(300);

/// How long a trial's template may stay once its draft version's ConfigMap
/// is gone: the session driver deletes it when two of its passes in a row
/// find no ConfigMap naming the agent and no actor on it, and a pass may be
/// under way when the ConfigMap goes, so three passes.
const TEMPLATES_WITHIN: Duration =
    Duration::from_secs(3 * tenir_packs::render::session_driver::PASS_SECONDS);

// The wait for what a trial leaves holds the template's time after the
// ConfigMap's going, and as long again for the ConfigMap to go.
const _: () = assert!(LEFT_WITHIN.as_secs() >= 2 * TEMPLATES_WITHIN.as_secs());

/// Whether what a trial left may still go: within [`LEFT_WITHIN`] of its
/// entry's coming off, or within [`TEMPLATES_WITHIN`] of its ConfigMap's
/// going, whichever is later.
fn left_within(gone: Instant, file_gone: Option<Instant>) -> bool {
    gone.elapsed() < LEFT_WITHIN || file_gone.is_some_and(|at| at.elapsed() < TEMPLATES_WITHIN)
}

/// What a trial must not leave, for `agent`: its Job in the team's runs
/// namespace and its candidate session in Agent Substrate. Waits at most
/// [`LEFT_WITHIN`] and prints how long it took.
async fn trial_left_nothing(cluster: &Cluster, trace: &Trace, agent: &str) -> anyhow::Result<()> {
    let api = Api::default();
    let started = Instant::now();
    loop {
        let jobs = cluster.kubectl(&[
            "-n",
            RUNS,
            "get",
            "jobs",
            "-l",
            "tenir.dev/job=agent-trial",
            "-o",
            "name",
        ])?;
        let control = api.control(cluster).await?;
        let candidates: Vec<String> = control
            .list_actors(TEAM)
            .await?
            .iter()
            .filter_map(|a| a.metadata.as_ref().map(|m| m.name.clone()))
            .filter(|n| n.starts_with(&format!("{agent}--p")))
            .collect();
        if jobs.trim().is_empty() && candidates.is_empty() {
            trace.say(format!(
                "the trial of {agent} left no Job in {RUNS} and no candidate session in Agent Substrate, seen {} s after its result was read",
                started.elapsed().as_secs()
            ));
            return Ok(());
        }
        ensure!(
            started.elapsed() < LEFT_WITHIN,
            "the trial of {agent} left, {} s after its result was read: Jobs {jobs:?}, candidate sessions {candidates:?}",
            started.elapsed().as_secs()
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// alice declares the sample built to listen on 8080, whatever `PORT`
/// says. Tenir stages it, places its draft version for the trial, alone
/// now that growth has an agent, runs it once, and does not propose it:
/// the declaration says why, with what was measured. Tenir then takes the
/// draft version off, and nothing of it is left: no entry in the platform
/// file, no file in growth's runs namespace, no Job, no session and no
/// template in Agent Substrate.
async fn refused_early<G, C>(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &tenir_keeper::Keeper<tenir_githost::local::LocalHost, tenir_keeper::GitDir, G, C>,
    local: &str,
    notes: &str,
) -> anyhow::Result<String>
where
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: tenir_keeper::execute::Checker + Sync,
{
    use tenir_githost::GitHost;
    let started = Instant::now();
    let mut staged = None;
    let elsewhere = image_from(ELSEWHERE, notes, "EXPOSE 8080\nCMD [\"--port\", \"8080\"]")?;
    let tag = format!(
        "{}:{}",
        elsewhere.split('@').next().unwrap_or(&elsewhere),
        super::task::SAMPLE_TAG
    );
    let args = [
        "declare",
        tag.as_str(),
        "--team",
        TEAM,
        "--name",
        ELSEWHERE,
        "--agent",
        "--caller",
        DECLARED_CALLERS[0],
        "--local",
        local,
        "--as",
        "alice",
    ];
    let said = command_tenir(&args)?;
    trace.say(format!("alice: tenir {}: {}", args.join(" "), said.trim()));
    let path = format!("workloads/{TEAM}/{ELSEWHERE}/workload.yaml");
    let change = keeper
        .host
        .all_open_changes()
        .await?
        .iter()
        .find(|c| c.paths.contains(&path))
        .map(|c| c.change.clone())
        .context("alice's declaration of notes-8080 is not open")?;
    let refusal = loop {
        let (status, _) = tick_once(keeper, cluster, "avery").await?;
        // The image its trial's draft version runs, staged under the
        // charter's registry: alice names it when she accepts it by hand.
        if staged.is_none() {
            staged = common::head_record(keeper.host.repository())?
                .platforms
                .get(&lab())
                .and_then(|p| {
                    p.agents
                        .iter()
                        .find(|a| a.workload.name.as_str() == ELSEWHERE && a.trial.is_some())
                        .map(|a| a.image.to_string())
                });
        }
        let comments = keeper.host.comments(&change).await?;
        ensure!(
            !comments
                .iter()
                .any(|c| c.body.contains(tenir_keeper::draft::DRAFTED)),
            "Tenir proposed notes-8080, which listens on 8080"
        );
        if let Some(refused) = comments.iter().find(|c| {
            c.author == "tenir[bot]" && c.body.contains("<!-- tenir:declaration refused ")
        }) {
            break refused.body.clone();
        }
        ensure!(
            started.elapsed() < ONE_STATUS * 2,
            "no refusal on #{} within {} s; the keeper: {status:?}; said: {:?}",
            change.number,
            (ONE_STATUS * 2).as_secs(),
            comments.iter().map(|c| c.body.as_str()).collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    let refused_at = started.elapsed();
    trace.write("declare/refused-notes-8080.md", &refusal);
    judge_refusal(&refusal, ELSEWHERE)?;
    trace.say(format!(
        "Tenir refused notes-8080 {} s after alice's declaration:\n{refusal}",
        refused_at.as_secs()
    ));
    trial_left_nothing(cluster, trace, ELSEWHERE).await?;
    // The draft version comes off in a change of Tenir's, alone.
    let opened = drive_watched(keeper, cluster, "avery", ONE_STATUS * 2, Some(ONE_STATUS)).await?;
    for title in &opened {
        trace.say(format!("the keeper opened: {title}"));
    }
    crate::keeper::waited_for_ops(&|_| false)?;
    crate::record::publish(keeper.host.repository(), cluster)?;
    let head = common::head_record(keeper.host.repository())?;
    let platform = head.platforms.get(&lab()).context("no platform")?;
    ensure!(
        !platform
            .agents
            .iter()
            .any(|a| a.workload.name.as_str() == ELSEWHERE),
        "the platform file still holds notes-8080"
    );
    let api = Api::default();
    let gone = Instant::now();
    let mut file_gone: Option<Instant> = None;
    loop {
        let file = cluster.kubectl(&[
            "-n",
            RUNS,
            "get",
            "configmap",
            ELSEWHERE,
            "--ignore-not-found",
            "-o",
            "name",
        ])?;
        let control = api.control(cluster).await?;
        let templates: Vec<String> = control
            .list_templates(TEAM)
            .await?
            .iter()
            .filter_map(|t| t.metadata.as_ref().map(|m| m.name.clone()))
            .filter(|n| n.starts_with(&format!("{ELSEWHERE}-")))
            .collect();
        if file.trim().is_empty() && templates.is_empty() {
            break;
        }
        if file.trim().is_empty() {
            file_gone.get_or_insert_with(Instant::now);
        }
        ensure!(
            left_within(gone, file_gone),
            "notes-8080 left, {} s after its entry came off: its file {file:?}, its templates {templates:?}",
            gone.elapsed().as_secs()
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    let still = keeper.host.change(&change).await?;
    ensure!(
        still.state == tenir_githost::State::Open,
        "alice's declaration of notes-8080 is no longer open"
    );
    trace.say(format!(
        "nothing of notes-8080 is placed or left: no entry in the platform file, no file in {RUNS}, no Job, no session and no template in Agent Substrate, {} s after its entry came off; its declaration stays open for alice's fix. The second declaration took {} s in all",
        gone.elapsed().as_secs(),
        started.elapsed().as_secs()
    ));
    staged.context("the keeper never placed notes-8080's draft version for its trial")
}

/// notes-8080's file as alice accepts it by hand: notes' accepted file on
/// main with the image `image`, at one session at once, so that growth's
/// share holds both agents.
fn by_hand(keeper_repo: &std::path::Path, image: &str) -> anyhow::Result<String> {
    let head = common::head_record(keeper_repo)?;
    let mut file = head
        .workloads
        .get(
            &tenir_record::values::WorkloadRef::parse(&format!("{TEAM}/{AGENT}"))
                .map_err(|e| anyhow::anyhow!(e))?,
        )
        .context("notes' file")?
        .workload
        .clone();
    file.image =
        Some(tenir_record::values::ImageRef::parse(image).map_err(|e| anyhow::anyhow!(e))?);
    file.allocation = Some(tenir_record::workload::WorkloadAllocation {
        cpu: tenir_record::values::Quantity::parse("250m").map_err(|e| anyhow::anyhow!(e))?,
        memory: tenir_record::values::Quantity::parse("256Mi").map_err(|e| anyhow::anyhow!(e))?,
        at_once: 1,
    });
    Ok(serde_saphyr::to_string(&file)?)
}

/// Drives the keeper until `agent` is tried before it serves, and gives
/// the changes it opened.
async fn until_tried<G, C>(
    cluster: &Cluster,
    keeper: &tenir_keeper::Keeper<tenir_githost::local::LocalHost, tenir_keeper::GitDir, G, C>,
    agent: &tenir_record::values::WorkloadRef,
) -> anyhow::Result<Vec<String>>
where
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: tenir_keeper::execute::Checker + Sync,
{
    let (opened, tried) = crate::keeper::drive_until(
        keeper,
        cluster,
        "avery",
        ONE_STATUS * 3,
        Some(ONE_STATUS),
        &|s| being_tried(s, agent),
        true,
    )
    .await?;
    ensure!(
        tried,
        "the keeper went idle and never tried {agent} before it serves: it opened {opened:?}, and says {:?}",
        keeper.agents_said().get(agent)
    );
    Ok(opened)
}

/// alice declares notes-8080 with a file she writes, which names the notes
/// image `good`, and merges it: Tenir places it beside notes, tries it and
/// lets its callers in.
async fn serve_elsewhere<G, C>(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &tenir_keeper::Keeper<tenir_githost::local::LocalHost, tenir_keeper::GitDir, G, C>,
    good: &str,
) -> anyhow::Result<()>
where
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: tenir_keeper::execute::Checker + Sync,
{
    use tenir_githost::GitHost;
    let agent = tenir_record::values::WorkloadRef::parse(&format!("{TEAM}/{ELSEWHERE}"))
        .map_err(|e| anyhow::anyhow!(e))?;
    let file = by_hand(keeper.host.repository(), good)?;
    trace.write("declare/notes-8080-by-hand.yaml", &file);
    let change = keeper.host.open_change_as(
        tenir_githost::NewChange {
            branch: "growth/notes-8080".into(),
            title: "Declare growth/notes-8080".into(),
            body: "Growth runs the notes sample a second time, as notes-8080.".into(),
            files: tenir_githost::Files::from([(
                format!("workloads/{TEAM}/{ELSEWHERE}/workload.yaml"),
                Some(file.into_bytes()),
            )]),
        },
        "alice",
    )?;
    let gate = keeper.host.change(&change).await?.gate;
    ensure!(
        gate == tenir_githost::Gate::Passed,
        "the gate on alice's notes-8080: {gate:?}"
    );
    keeper.host.merge(&change).await?;
    crate::record::publish(keeper.host.repository(), cluster)?;
    let mut opened = until_tried(cluster, keeper, &agent).await?;
    let (more, _) = crate::keeper::drive_until(
        keeper,
        cluster,
        "avery",
        ONE_STATUS * 3,
        Some(ONE_STATUS),
        &|_| false,
        true,
    )
    .await?;
    opened.extend(more);
    for title in &opened {
        trace.say(format!("the keeper opened: {title}"));
    }
    let let_in = tenir_keeper::serving_trial::let_in_title(&agent, &lab());
    ensure!(
        opened.contains(&let_in),
        "the keeper did not let notes-8080's callers in: it opened {opened:?}, and says {:?}",
        keeper.agents_said().get(&agent)
    );
    let served = common::head_record(keeper.host.repository())?
        .platforms
        .get(&lab())
        .and_then(|p| p.agents.iter().find(|a| a.workload == agent).cloned())
        .context("notes-8080 is not placed")?;
    ensure!(
        !served.trying && served.image.to_string() == good,
        "notes-8080 once let in: {served:?}"
    );
    // A second agent takes a worker more, which is ops' to approve; its
    // placement and its callers are Tenir's alone.
    crate::keeper::waited_for_ops(&|t| t == "Change tenir-workers's settings on lab")?;
    trace.say("notes-8080 runs the notes image beside notes, tried and let in by Tenir");
    Ok(())
}

/// alice merges her declaration of notes-8080 by hand, with a file she
/// writes, the image its refused trial ran: Tenir places it, as an agent is
/// placed, to be tried before it serves; its trial refuses it, its session
/// never came up, and it serves nobody: the keeper says why, once on the
/// declaration and in its status, and its callers are refused throughout.
/// Then alice's change to the notes image, accepted by a merge, is placed
/// over it, tried, and let in by Tenir alone: caller-a's call is answered.
#[allow(clippy::too_many_arguments)]
async fn accepted_by_hand<G, C>(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &tenir_keeper::Keeper<tenir_githost::local::LocalHost, tenir_keeper::GitDir, G, C>,
    local: &str,
    (elsewhere, good): (&str, &str),
    caller: &Caller<'_>,
    calls: &mut Calls<'_>,
) -> anyhow::Result<()>
where
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: tenir_keeper::execute::Checker + Sync,
{
    use tenir_githost::GitHost;
    use tenir_keeper::serving_trial::{FIRST_NEVER_CAME_UP, NOT_SERVING, PULL_RULED_OUT, REFUSED};
    let started = Instant::now();
    let agent = tenir_record::values::WorkloadRef::parse(&format!("{TEAM}/{ELSEWHERE}"))
        .map_err(|e| anyhow::anyhow!(e))?;
    let path = format!("workloads/{TEAM}/{ELSEWHERE}/workload.yaml");
    let notes_path = format!("/{TEAM}/{ELSEWHERE}/notes");
    let change = keeper
        .host
        .all_open_changes()
        .await?
        .iter()
        .find(|c| c.paths.contains(&path))
        .map(|c| c.change.clone())
        .context("alice's declaration of notes-8080 is not open")?;
    // Her file, pushed and merged at once, with no card and no tenir accept.
    let file = by_hand(keeper.host.repository(), elsewhere)?;
    trace.write("declare/notes-8080-by-hand.yaml", &file);
    keeper.host.push_to_change_as(
        &change,
        tenir_githost::Files::from([(path.clone(), Some(file.into_bytes()))]),
        "alice",
    )?;
    let gate = keeper.host.change(&change).await?.gate;
    ensure!(
        gate == tenir_githost::Gate::Passed,
        "the gate on alice's notes-8080 written by hand: {gate:?}"
    );
    keeper.host.merge(&change).await?;
    crate::record::publish(keeper.host.repository(), cluster)?;
    trace.say(format!(
        "alice merged her declaration #{} by hand, with a file she wrote naming {elsewhere}, the image Tenir staged for the trial that refused it before its card",
        change.number
    ));

    // Placed with the mark, and tried; its callers refused meanwhile.
    let mut opened = until_tried(cluster, keeper, &agent).await?;
    ensure!(
        opened.iter().any(|t| *t == format!("Place {agent} on lab")),
        "the keeper did not place notes-8080 as an agent is placed: {opened:?}"
    );
    let entry = common::head_record(keeper.host.repository())?
        .platforms
        .get(&lab())
        .and_then(|p| p.agents.iter().find(|a| a.workload == agent).cloned())
        .context("notes-8080 is not placed")?;
    ensure!(
        entry.trying && entry.image.to_string() == elsewhere,
        "notes-8080 is placed as {entry:?}"
    );
    refused_while_tried(calls, caller, &notes_path, ELSEWHERE)?;
    // Its first trial: the session never came up, which refuses nothing,
    // since the image's first pull on a worker can take longer than the
    // wakeup probe allows. The keeper says so, and runs a second after its
    // pause.
    let (more, first) = crate::keeper::drive_until(
        keeper,
        cluster,
        "avery",
        ONE_STATUS * 2,
        Some(ONE_STATUS),
        &|s| {
            matches!(s, tenir_keeper::Status::Materialising { workload, why }
            if *workload == agent.to_string() && why.contains(FIRST_NEVER_CAME_UP))
        },
        true,
    )
    .await?;
    opened.extend(more);
    ensure!(
        first,
        "the keeper never said that notes-8080's first trial, whose session never came up, refuses nothing; it says {:?}",
        keeper.agents_said().get(&agent)
    );
    let first_at = Instant::now();
    trace.say(format!(
        "notes-8080's first trial before it serves: {}",
        keeper
            .agents_said()
            .get(&agent)
            .cloned()
            .unwrap_or_default()
    ));
    refused_while_tried(calls, caller, &notes_path, ELSEWHERE)?;
    // Its second, a pause later: refused. The keeper says why, and nothing
    // lets the callers in.
    let more = crate::keeper::drive_until(
        keeper,
        cluster,
        "avery",
        ONE_STATUS * 3,
        Some(ONE_STATUS),
        &|_| false,
        true,
    )
    .await?
    .0;
    opened.extend(more);
    trace.say(format!(
        "notes-8080's second trial ended {} s after its first was said",
        first_at.elapsed().as_secs()
    ));
    let said = keeper
        .agents_said()
        .get(&agent)
        .cloned()
        .unwrap_or_default();
    trace.write(
        "keeper/notes-8080-refused-before-serving.txt",
        &(said.clone() + "\n"),
    );
    ensure!(
        said.starts_with(REFUSED) && said.contains(tenir_keeper::agent_trial::NEVER_CAME_UP),
        "the keeper does not say that notes-8080's trial refused it, its session never came up: {said}"
    );
    let let_in = tenir_keeper::serving_trial::let_in_title(&agent, &lab());
    ensure!(
        !opened.contains(&let_in),
        "the keeper let notes-8080's callers in after its trial refused it: {opened:?}"
    );
    let comments = keeper.host.comments(&change).await?;
    let refusals: Vec<&str> = comments
        .iter()
        .filter(|c| {
            c.author == "tenir[bot]" && c.body.contains("<!-- tenir:serving-trial refused ")
        })
        .map(|c| c.body.as_str())
        .collect();
    ensure!(
        refusals.len() == 1,
        "the declaration #{} holds {} refusals of the trial before it serves: {refusals:?}",
        change.number,
        refusals.len()
    );
    trace.write("declare/notes-8080-refused-before-serving.md", refusals[0]);
    for words in [
        tenir_keeper::agent_trial::NEVER_CAME_UP.to_owned(),
        tenir_keeper::agent_trial::probe_words("/healthz"),
        PULL_RULED_OUT.to_owned(),
        "Meanwhile the agent stays placed and serves nobody".to_owned(),
        "Tenir tries it again by itself once a day, next at ".to_owned(),
    ] {
        ensure!(
            refusals[0].contains(&words),
            "the refusal on #{} does not say {words:?}: {}",
            change.number,
            refusals[0]
        );
    }
    ensure!(
        !refusals[0].contains(tenir_keeper::agent_trial::NEVER_CAME_UP_PULL),
        "the refusal after an acceptance advises a push to a merged pull request: {}",
        refusals[0]
    );
    // Two trials ran, by the lines the keeper read of them.
    let placed_number = pulls_of(local)?
        .iter()
        .rev()
        .find(|p| p["title"] == format!("Place {agent} on lab").as_str())
        .and_then(|p| p["number"].as_u64())
        .context("no pull request that placed notes-8080")?;
    let lines = keeper
        .trials_read()
        .iter()
        .filter(|(n, _)| *n == placed_number)
        .count();
    ensure!(
        lines >= 2,
        "the keeper read {lines} lines of notes-8080's trials before it serves, not two"
    );
    refused_while_tried(calls, caller, &notes_path, ELSEWHERE)?;
    let placed = common::head_record(keeper.host.repository())?
        .platforms
        .get(&lab())
        .and_then(|p| p.agents.iter().find(|a| a.workload == agent).cloned())
        .context("notes-8080 is no longer placed")?;
    ensure!(
        placed.trying,
        "notes-8080 lost its mark after its trial refused it"
    );
    trace.say(format!(
        "notes-8080 stays placed and serves nobody, {} s after alice's merge: the keeper says {said}",
        started.elapsed().as_secs()
    ));

    // alice's fix, the notes image, accepted by a merge: placed over the
    // entry, tried, and let in.
    let fixed = by_hand(keeper.host.repository(), good)?;
    let owners = keeper.host.open_change_as(
        tenir_githost::NewChange {
            branch: "growth/notes-8080-fix".into(),
            title: "notes-8080: the image that listens on PORT".into(),
            body:
                "Growth replaces notes-8080's image with the notes sample, which listens on $PORT."
                    .into(),
            files: tenir_githost::Files::from([(path.clone(), Some(fixed.into_bytes()))]),
        },
        "alice",
    )?;
    let gate = keeper.host.change(&owners).await?.gate;
    ensure!(
        gate == tenir_githost::Gate::Passed,
        "the gate on alice's fix of notes-8080: {gate:?}"
    );
    keeper.host.merge(&owners).await?;
    crate::record::publish(keeper.host.repository(), cluster)?;
    let fixed_at = Instant::now();
    let mut opened = until_tried(cluster, keeper, &agent).await?;
    ensure!(
        opened
            .iter()
            .any(|t| *t == format!("Place {agent} again on lab")),
        "the keeper did not place alice's fix over notes-8080: {opened:?}"
    );
    let said = keeper
        .agents_said()
        .get(&agent)
        .cloned()
        .unwrap_or_default();
    ensure!(said.starts_with(NOT_SERVING), "{said}");
    refused_while_tried(calls, caller, &notes_path, ELSEWHERE)?;
    let more = crate::keeper::drive_until(
        keeper,
        cluster,
        "avery",
        ONE_STATUS * 3,
        Some(ONE_STATUS),
        &|_| false,
        true,
    )
    .await?
    .0;
    opened.extend(more);
    for title in &opened {
        trace.say(format!("the keeper opened: {title}"));
    }
    let_in_by_tenir(trace, keeper, local, &agent, &opened, false)?;
    let served = common::head_record(keeper.host.repository())?
        .platforms
        .get(&lab())
        .and_then(|p| p.agents.iter().find(|a| a.workload == agent).cloned())
        .context("notes-8080 is not placed")?;
    ensure!(
        !served.trying && served.image.to_string() == good,
        "notes-8080 once let in: {served:?}"
    );
    // Served: caller-a, which its file lists, is answered.
    let started_call = Instant::now();
    let answer = loop {
        let (answer, _) = calls.make(
            "caller-a calls notes-8080 once it serves",
            caller,
            "GET",
            &notes_path,
            None,
            true,
        )?;
        if answer.status == 200 || started_call.elapsed() > CHANGE_HOLDS_WITHIN {
            break answer;
        }
        std::thread::sleep(Duration::from_secs(5));
    };
    ensure!(
        answer.status == 200,
        "caller-a, once notes-8080 serves: {} {}",
        answer.status,
        answer.body
    );
    trace.say(format!(
        "alice's fix of notes-8080 was placed over it, tried and let in by Tenir alone, and caller-a's call answered, {} s after the fix merged",
        fixed_at.elapsed().as_secs()
    ));
    Ok(())
}

/// alice declares the notes sample again, as notes-twin, with nothing of
/// her own: Tenir stages it, places its draft version for the trial alone,
/// at the charter's draft allocation, runs it once, and posts the card,
/// whose cold start is the one the trial's Job printed. Once the card is
/// posted, the draft version comes off, and nothing of the trial is left:
/// no entry in the platform file, no file in growth's runs namespace, no
/// Job, no session and no template; nothing waited for ops. alice then
/// closes the declaration.
async fn tried_once<G, C>(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &tenir_keeper::Keeper<tenir_githost::local::LocalHost, tenir_keeper::GitDir, G, C>,
    local: &str,
    notes: &str,
) -> anyhow::Result<()>
where
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: tenir_keeper::execute::Checker + Sync,
{
    use tenir_githost::GitHost;
    let started = Instant::now();
    let tag = format!(
        "{}:{}",
        notes.split('@').next().unwrap_or(notes),
        super::task::SAMPLE_TAG
    );
    let args = [
        "declare",
        tag.as_str(),
        "--team",
        TEAM,
        "--name",
        TWIN,
        "--agent",
        "--caller",
        DECLARED_CALLERS[0],
        "--local",
        local,
        "--as",
        "alice",
    ];
    let said = command_tenir(&args)?;
    trace.say(format!("alice: tenir {}: {}", args.join(" "), said.trim()));
    let path = format!("workloads/{TEAM}/{TWIN}/workload.yaml");
    let change = keeper
        .host
        .all_open_changes()
        .await?
        .iter()
        .find(|c| c.paths.contains(&path))
        .map(|c| c.change.clone())
        .context("alice's declaration of notes-twin is not open")?;
    let card =
        loop {
            let (status, _) = tick_once(keeper, cluster, "avery").await?;
            let comments = keeper.host.comments(&change).await?;
            if let Some(card) = comments
                .iter()
                .find(|c| c.body.contains(tenir_keeper::draft::DRAFTED))
            {
                break card.body.clone();
            }
            ensure!(
                !comments.iter().any(|c| c.author == "tenir[bot]"
                    && c.body.contains("<!-- tenir:declaration refused ")),
                "Tenir refused notes-twin, the notes sample: {:?}",
                comments.iter().map(|c| c.body.as_str()).collect::<Vec<_>>()
            );
            ensure!(
                started.elapsed() < ONE_STATUS * 2,
                "no card on #{} within {} s; the keeper: {status:?}; said: {:?}",
                change.number,
                (ONE_STATUS * 2).as_secs(),
                comments.iter().map(|c| c.body.as_str()).collect::<Vec<_>>()
            );
            tokio::time::sleep(Duration::from_secs(5)).await;
        };
    trace.write("declare/card-notes-twin.md", &card);
    let trial = card
        .lines()
        .find(|l| l.starts_with("Trial run:"))
        .context("the card of notes-twin has no line of the trial run")?;
    // The start on the card is the one the trial's Job printed.
    let (_, seen) = keeper
        .trials_read()
        .into_iter()
        .rev()
        .find(|(n, _)| *n == change.number)
        .context("the keeper read no line of notes-twin's trial")?;
    let start = tenir_keeper::agent_trial::measured_start(&seen)
        .context("the trial's Job measured no start")?;
    trace.write(
        "declare/trial-notes-twin.json",
        &serde_json::to_string_pretty(&seen)?,
    );
    judge_tried(trial, start)?;
    trace.say(format!(
        "the card of notes-twin carries what its trial's Job measured, {start} ms to its first answer, {} s after alice's declaration: {trial}",
        started.elapsed().as_secs()
    ));
    // Once the card is posted, nothing of the trial is left.
    trial_left_nothing(cluster, trace, TWIN).await?;
    let opened = drive_watched(keeper, cluster, "avery", ONE_STATUS * 2, Some(ONE_STATUS)).await?;
    for title in &opened {
        trace.say(format!("the keeper opened: {title}"));
    }
    crate::keeper::waited_for_ops(&|_| false)?;
    crate::record::publish(keeper.host.repository(), cluster)?;
    let head = common::head_record(keeper.host.repository())?;
    let platform = head.platforms.get(&lab()).context("no platform")?;
    ensure!(
        !platform.agents.iter().any(|a| a.trial.is_some()),
        "the platform file still holds a trial's entry once the card is posted"
    );
    // Nothing is left, the draft version's template among it: the team's
    // session driver deletes it once two of its passes in a row find no
    // ConfigMap naming the agent and no actor on it ([`TEMPLATES_WITHIN`]).
    let api = Api::default();
    let gone = Instant::now();
    let mut file_gone: Option<Instant> = None;
    loop {
        let file = cluster.kubectl(&[
            "-n",
            RUNS,
            "get",
            "configmap",
            TWIN,
            "--ignore-not-found",
            "-o",
            "name",
        ])?;
        let control = api.control(cluster).await?;
        let templates: Vec<String> = control
            .list_templates(TEAM)
            .await?
            .iter()
            .filter_map(|t| t.metadata.as_ref().map(|m| m.name.clone()))
            .filter(|n| n.starts_with(&format!("{TWIN}-")))
            .collect();
        let actors: Vec<String> = control
            .list_actors(TEAM)
            .await?
            .iter()
            .filter_map(|a| a.metadata.as_ref().map(|m| m.name.clone()))
            .filter(|n| n.starts_with(&format!("{TWIN}--")))
            .collect();
        if file.trim().is_empty() && templates.is_empty() && actors.is_empty() {
            break;
        }
        if file.trim().is_empty() {
            file_gone.get_or_insert_with(Instant::now);
        }
        ensure!(
            left_within(gone, file_gone),
            "notes-twin's trial left, {} s after its card: its file {file:?}, its templates {templates:?}, its actors {actors:?}",
            gone.elapsed().as_secs()
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    keeper.host.close(&change)?;
    trace.say(format!(
        "nothing of notes-twin's trial is left once its card is posted: no entry in the platform file, no file in {RUNS}, no Job, no session, no actor and no template in Agent Substrate, {} s after the card; nothing waited for ops; alice closed it. It took {} s in all",
        gone.elapsed().as_secs(),
        started.elapsed().as_secs()
    ));
    Ok(())
}

/// A task's CronJob as Tenir renders it, which a task's run is made from.
const TASK_CRONJOB: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../fixtures/records/trees/materialised/platform/lab/apps/growth/triage.yaml"
));

/// A forged Job: what differs from the trial's own, the rule that must
/// refuse it, and the change.
type Forge = (
    &'static str,
    tenir_packs::render::session_driver::GuardRule,
    fn(&mut Value),
);

/// Sets the field at `at` in `job`, adding it where the Job has none:
/// a forged Job differs from the trial's own in that one field.
fn set(job: &mut Value, at: &str, value: Value) {
    let (parent, key) = at.rsplit_once('/').unwrap_or(("", at));
    if let Some(parent) = job.pointer_mut(parent) {
        match parent {
            Value::Object(map) => {
                map.insert(key.to_owned(), value);
            }
            Value::Array(list) => {
                if let Some(slot) = key.parse::<usize>().ok().and_then(|i| list.get_mut(i)) {
                    *slot = value;
                }
            }
            _ => {}
        }
    }
}
use tenir_packs::render::session_driver::GuardRule;
const ACCOUNT: GuardRule = GuardRule::Account;
const ARGS: GuardRule = GuardRule::Arguments;
const CONTAINER: GuardRule = GuardRule::Container;
const LABELS: GuardRule = GuardRule::Labels;
const ONCE: GuardRule = GuardRule::Once;
const POD: GuardRule = GuardRule::Pod;
const VOLUMES: GuardRule = GuardRule::Volumes;

/// The forged Jobs of the guard step, each differing from the trial's own
/// Job in one field, with the rule that must refuse it.
fn forged_jobs() -> Vec<Forge> {
    vec![
        ("Tenir's image with other arguments", ARGS, |j| {
            set(
                j,
                "/spec/template/spec/containers/0/args",
                serde_json::json!(["call", "growth/notes"]),
            );
        }),
        ("a candidate route of another team's", ARGS, |j| {
            let url = j
                .pointer("/spec/template/spec/containers/0/args/2")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .replace("/growth/", "/claims/");
            set(
                j,
                "/spec/template/spec/containers/0/args/2",
                Value::from(url),
            );
        }),
        ("a ready path with a dot segment", ARGS, |j| {
            set(
                j,
                "/spec/template/spec/containers/0/args/4",
                Value::from("/../../growth/other/_candidate/v1/x"),
            );
        }),
        ("the scenario account", ACCOUNT, |j| {
            set(
                j,
                "/spec/template/spec/serviceAccountName",
                Value::from("tenir-scenario"),
            );
        }),
        ("a token of its account's mounted", GuardRule::Token, |j| {
            set(
                j,
                "/spec/template/spec/automountServiceAccountToken",
                Value::from(true),
            );
        }),
        ("another image", CONTAINER, |j| {
            set(
                j,
                "/spec/template/spec/containers/0/image",
                Value::from("registry.k8s.io/pause:3.10"),
            );
        }),
        ("a command of its own", CONTAINER, |j| {
            set(
                j,
                "/spec/template/spec/containers/0/command",
                serde_json::json!(["/bin/sh"]),
            );
        }),
        ("an environment variable", CONTAINER, |j| {
            set(
                j,
                "/spec/template/spec/containers/0/env",
                serde_json::json!([{ "name": "X", "value": "1" }]),
            );
        }),
        ("a lifecycle hook", CONTAINER, |j| {
            set(
                j,
                "/spec/template/spec/containers/0/lifecycle",
                serde_json::json!({ "postStart": { "exec": { "command": ["sleep", "1"] } } }),
            );
        }),
        ("a longer deadline", ONCE, |j| {
            set(j, "/spec/activeDeadlineSeconds", Value::from(3600));
        }),
        ("an init container", POD, |j| {
            let mut init = j
                .pointer("/spec/template/spec/containers/0")
                .cloned()
                .unwrap_or_default();
            // A name of its own: one the container has would be refused by
            // Kubernetes' own validation before the guard is asked.
            init["name"] = Value::from("forged-init");
            set(
                j,
                "/spec/template/spec/initContainers",
                serde_json::json!([init]),
            );
        }),
        ("a Secret volume", VOLUMES, |j| {
            if let Some(volumes) = j
                .pointer_mut("/spec/template/spec/volumes")
                .and_then(Value::as_array_mut)
            {
                volumes.push(
                    serde_json::json!({ "name": "s", "secret": { "secretName": "growth-openai" } }),
                );
            }
        }),
        ("the session driver's label on its pod", LABELS, |j| {
            if let Some(labels) = j
                .pointer_mut("/spec/template/metadata/labels")
                .and_then(Value::as_object_mut)
            {
                labels.insert(
                    "app.kubernetes.io/name".into(),
                    Value::from("session-driver"),
                );
            }
        }),
        ("the session driver's label on the Job", LABELS, |j| {
            if let Some(labels) = j
                .pointer_mut("/metadata/labels")
                .and_then(Value::as_object_mut)
            {
                labels.insert(
                    "app.kubernetes.io/name".into(),
                    Value::from("session-driver"),
                );
            }
        }),
        ("a preStop hook", CONTAINER, |j| {
            set(
                j,
                "/spec/template/spec/containers/0/lifecycle",
                serde_json::json!({ "preStop": { "exec": { "command": ["sleep", "1"] } } }),
            );
        }),
        (
            "a container that runs as root over the pod's user",
            CONTAINER,
            |j| {
                if let Some(security) = j
                    .pointer_mut("/spec/template/spec/containers/0/securityContext")
                    .and_then(Value::as_object_mut)
                {
                    security.insert("runAsUser".into(), Value::from(0));
                }
            },
        ),
        ("a probe", CONTAINER, |j| {
            set(
                j,
                "/spec/template/spec/containers/0/readinessProbe",
                serde_json::json!({ "exec": { "command": ["true"] } }),
            );
        }),
        ("host network", POD, |j| {
            set(j, "/spec/template/spec/hostNetwork", Value::from(true));
        }),
        ("a node of its own", POD, |j| {
            set(
                j,
                "/spec/template/spec/nodeName",
                Value::from("tenir-suite-worker"),
            );
        }),
        ("a toleration", POD, |j| {
            set(
                j,
                "/spec/template/spec/tolerations",
                serde_json::json!([{ "operator": "Exists" }]),
            );
        }),
        ("a priority class", POD, |j| {
            set(
                j,
                "/spec/template/spec/priorityClassName",
                Value::from("system-node-critical"),
            );
        }),
        ("host aliases", POD, |j| {
            set(
                j,
                "/spec/template/spec/hostAliases",
                serde_json::json!([{ "ip": "10.0.0.1", "hostnames": ["agents.tenir-door.svc"] }]),
            );
        }),
        ("a parallelism of two", ONCE, |j| {
            set(j, "/spec/parallelism", Value::from(2));
        }),
        ("a selector of its own", ONCE, |j| {
            set(j, "/spec/manualSelector", Value::from(true));
            set(
                j,
                "/spec/selector",
                serde_json::json!({ "matchLabels": { "tenir.dev/job": "agent-trial" } }),
            );
        }),
        ("a token of two hours", VOLUMES, |j| {
            set(
                j,
                "/spec/template/spec/volumes/0/projected/sources/0/serviceAccountToken/expirationSeconds",
                Value::from(7200),
            );
        }),
        ("a trust bundle of another signer", VOLUMES, |j| {
            set(
                j,
                "/spec/template/spec/volumes/1/projected/sources/0/clusterTrustBundle/signerName",
                Value::from("kubernetes.io/kube-apiserver-client"),
            );
        }),
    ]
}

/// The keeper's own account, as the suite impersonates it.
const KEEPER_USER: &str = "system:serviceaccount:tenir-system:tenir-keeper";

/// The keeper's right in growth's runs namespace starts the trial's own
/// Job and nothing else, on a real cluster. As the keeper's own account,
/// the suite asks the API server to create, without keeping it, a Job of
/// Tenir's image with other arguments, one as the scenario account, one
/// with the session driver's label and one of another image: the guard
/// refuses each, and its words are read back. The trial's own Job is
/// admitted, and it is run once against notes, a serving agent, through its
/// candidate route: as the trial account it is refused by the session
/// driver, and its line says so.
fn keeper_guard<G, C>(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &tenir_keeper::Keeper<tenir_githost::local::LocalHost, tenir_keeper::GitDir, G, C>,
) -> anyhow::Result<()>
where
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: tenir_keeper::execute::Checker + Sync,
{
    let head = common::head_record(keeper.host.repository())?;
    let platform = head.platforms.get(&lab()).context("no platform")?;
    let notes = platform
        .agents
        .iter()
        .find(|a| a.workload.name.as_str() == AGENT && a.trial.is_none())
        .context("notes is not placed")?;
    let image = tenir_packs::render::door::tenir_image(
        platform,
        &tenir_packs::Index::builtin().map_err(|e| anyhow::anyhow!("{e:?}"))?,
    );
    let version =
        tenir_packs::render::version_name(&notes.image).map_err(|e| anyhow::anyhow!(e))?;
    let job = tenir_keeper::agent_trial::job(&tenir_keeper::agent_trial::TrialJob {
        workload: &notes.workload,
        number: 1,
        tenir_image: &image,
        version: &version,
        ready: "/healthz",
        per_tenant: false,
    });
    let mut own = serde_json::to_value(&job)?;
    own["metadata"]
        .as_object_mut()
        .context("a Job's metadata")?
        .remove("generateName");
    own["metadata"]["name"] = Value::from("tenir-trial-guard");
    let create = |job: &Value, dry: bool| {
        let mut args = vec!["create", "--as", KEEPER_USER, "-f", "-"];
        if dry {
            args.push("--dry-run=server");
        }
        cluster.kubectl_with(&args, Some(serde_json::to_string(job)?.as_bytes()))
    };
    let pod = "/spec/template/spec";
    use tenir_packs::render::session_driver::{GuardRule, guard_words};
    let forged = forged_jobs();
    let team = tenir_record::Name::new(TEAM).map_err(|e| anyhow::anyhow!(e))?;
    let forged_part = (|| -> anyhow::Result<()> {
        // Every forged Job is tried, and every outcome said, before the step
        // fails: one run shows the whole guard.
        let mut wrong = Vec::new();
        for (what, rule, forge) in forged {
            let words = guard_words(rule, &team);
            let mut job = own.clone();
            forge(&mut job);
            ensure!(job.pointer(pod).is_some(), "the trial's Job has no pod");
            ensure!(
                job != own,
                "the forged Job with {what} is the trial's own Job: the forgery changed nothing"
            );
            match create(&job, true) {
                Ok(said) => {
                    trace.say(format!(
                        "as the keeper, a Job with {what} is ADMITTED by the guard: {}",
                        said.trim()
                    ));
                    wrong.push(format!("{what}: admitted"));
                }
                Err(e) => {
                    let e = e.to_string();
                    let said = e.lines().last().unwrap_or_default().to_owned();
                    if e.contains("tenir-keeper-trial-growth") && e.contains(&words) {
                        trace.say(format!(
                        "as the keeper, a Job with {what} is refused by the guard's rule, as it should be: {said}"
                    ));
                    } else {
                        trace.say(format!(
                        "as the keeper, a Job with {what} is refused, but not by the rule {words:?}: {said}"
                    ));
                        wrong.push(format!("{what}: refused, not by its rule: {said}"));
                    }
                }
            }
        }
        ensure!(
            wrong.is_empty(),
            "the guard did not refuse each forged Job by its own rule: {}",
            wrong.join("; ")
        );
        Ok(())
    })();
    let run_part = (|| -> anyhow::Result<()> {
        // A task's run, the Job the keeper makes from a task's CronJob, is held
        // to its own rule: admitted as Tenir renders it, refused with a label of
        // Agent Substrate's or the session driver's.
        let task = TASK_CRONJOB
            .split("\n---\n")
            .find(|d| d.contains("kind: CronJob"))
            .context("the fixture's task has no CronJob")?;
        let cronjob: k8s_openapi::api::batch::v1::CronJob =
            serde_json::from_str(&cluster.kubectl_with(
                &["create", "--dry-run=client", "-o", "json", "-f", "-"],
                Some(task.as_bytes()),
            )?)?;
        let mut run = serde_json::to_value(
            tenir_keeper::runs::job_from(&cronjob).map_err(|e| anyhow::anyhow!(e))?,
        )?;
        if let Some(metadata) = run["metadata"].as_object_mut() {
            metadata.remove("generateName");
            metadata.remove("ownerReferences");
            metadata.insert("name".into(), Value::from("tenir-run-guard"));
            metadata.insert("namespace".into(), Value::from(RUNS));
        }
        create(&run, true).context("the guard refused a task's run as Tenir makes it")?;
        trace.say("as the keeper, a task's run as Tenir makes it from its CronJob is admitted in growth's runs namespace");
        for (what, key, value) in [
            (
                "Agent Substrate's access label",
                "ate.dev/api-access",
                "true",
            ),
            (
                "the session driver's label",
                "app.kubernetes.io/name",
                "session-driver",
            ),
        ] {
            let mut labelled = run.clone();
            if let Some(labels) = labelled
                .pointer_mut("/spec/template/metadata/labels")
                .and_then(Value::as_object_mut)
            {
                labels.insert(key.into(), Value::from(value));
            }
            let e = create(&labelled, true)
                .err()
                .with_context(|| format!("the guard admitted a task's run with {what}"))?
                .to_string();
            ensure!(
                e.contains(&guard_words(GuardRule::Run, &team)),
                "a task's run with {what} was refused, but not by the run's rule: {e}"
            );
            trace.say(format!(
                "as the keeper, a task's run with {what} is refused by the guard"
            ));
        }
        // In a team with no task, the run driver's account does not exist: a
        // Job the guard admits as a task's run there starts no pod.
        create(&run, false)
            .context("the keeper could not create a task's run in growth's namespace")?;
        let mut pods = String::new();
        for _ in 0..6 {
            std::thread::sleep(Duration::from_secs(5));
            pods = cluster.kubectl(&[
                "-n",
                RUNS,
                "get",
                "pods",
                "-l",
                "job-name=tenir-run-guard",
                "-o",
                "name",
            ])?;
            if !pods.trim().is_empty() {
                break;
            }
        }
        let events = cluster
            .kubectl(&[
                "-n",
                RUNS,
                "get",
                "events",
                "--field-selector",
                "involvedObject.name=tenir-run-guard",
                "-o",
                "custom-columns=REASON:.reason,MESSAGE:.message",
                "--no-headers",
            ])
            .unwrap_or_default();
        let _ = cluster.kubectl(&[
            "-n",
            RUNS,
            "delete",
            "job",
            "tenir-run-guard",
            "--wait=false",
        ]);
        ensure!(
            pods.trim().is_empty(),
            "a Job as the run driver's account in a team with no task started a pod: {pods}"
        );
        trace.say(format!(
        "a task's run in growth's namespace, which has no task, starts no pod in 30 s: its account is not there. Its events: {}",
        events.trim()
    ));
        Ok(())
    })();
    let delete_part = (|| -> anyhow::Result<()> {
        // The keeper deletes a trial's Job alone: another Job of the namespace,
        // made here by the suite, is refused it.
        cluster.kubectl_with(
            &["-n", RUNS, "create", "-f", "-"],
            Some(
                serde_json::to_string(&serde_json::json!({
                    "apiVersion": "batch/v1", "kind": "Job",
                    "metadata": { "name": "tenir-not-a-trial", "namespace": RUNS },
                    "spec": { "suspend": true, "template": { "spec": {
                        "restartPolicy": "Never",
                        "containers": [{ "name": "c", "image": "registry.k8s.io/pause:3.10" }],
                    } } },
                }))?
                .as_bytes(),
            ),
        )?;
        let deleted = cluster.kubectl(&[
            "-n",
            RUNS,
            "delete",
            "job",
            "tenir-not-a-trial",
            "--as",
            KEEPER_USER,
            "--dry-run=server",
        ]);
        let _ = cluster.kubectl(&[
            "-n",
            RUNS,
            "delete",
            "job",
            "tenir-not-a-trial",
            "--wait=false",
        ]);
        let e = deleted
            .err()
            .context("the guard let the keeper delete a Job that is not a trial's")?
            .to_string();
        ensure!(
            e.contains(&guard_words(GuardRule::Delete, &team)),
            "the keeper's delete of another Job was refused, but not by the guard's rule: {e}"
        );
        trace.say(
            "as the keeper, the delete of a Job that is not a trial's is refused by the guard",
        );
        Ok(())
    })();
    let own_part = (|| -> anyhow::Result<()> {
        // The trial's own Job is admitted, and run against notes' candidate
        // route: the driver refuses the trial account there.
        create(&own, true).context("the guard refused the trial's own Job")?;
        create(&own, false).context("the keeper could not start the trial's own Job")?;
        let waited = cluster.kubectl(&[
            "-n",
            RUNS,
            "wait",
            "--for=condition=complete",
            "job/tenir-trial-guard",
            "--timeout=240s",
        ]);
        let log = cluster
            .kubectl(&["-n", RUNS, "logs", "job/tenir-trial-guard"])
            .unwrap_or_default();
        let _ = cluster.kubectl(&[
            "-n",
            RUNS,
            "delete",
            "job",
            "tenir-trial-guard",
            "--cascade=foreground",
            "--wait=false",
        ]);
        waited.context("the trial's own Job against notes did not complete")?;
        trace.write("trial-guard/against-notes.log", &log);
        let seen =
            tenir_keeper::agent_trial::read(&log).context("the trial's Job printed no line")?;
        let first = seen
            .answers
            .first()
            .context("the trial's Job got no answer")?;
        ensure!(
            first.status == 403
                && first.said.contains(
                    &tenir_sessions::ask::Refusal::TrialAccount {
                        agent: AGENT.to_owned(),
                    }
                    .to_string(),
                ),
            "the trial account reached notes, a serving agent, on its candidate route: {seen:?}"
        );
        trace.say(format!(
        "the trial's own Job is admitted from the keeper, and as the trial account notes' candidate route answers {}: {}",
        first.status, first.said.trim()
    ));
        Ok(())
    })();
    // Every part is tried and said; the step fails at its end, naming each
    // part that failed, so that one run shows the whole guard.
    let failed: Vec<String> = [
        ("the forged Jobs", forged_part),
        ("a task's run", run_part),
        ("the delete of a Job that is not a trial's", delete_part),
        ("the trial's own Job", own_part),
    ]
    .into_iter()
    .filter_map(|(part, outcome)| {
        outcome.err().map(|e| {
            trace.say(format!("FAILED in the guard step, {part}: {e:#}"));
            format!("{part}: {e:#}")
        })
    })
    .collect();
    ensure!(failed.is_empty(), "the guard step: {}", failed.join("; "));
    Ok(())
}

/// What the session driver answers caller-b once notes no longer lists it:
/// its refusal of a caller the agent does not list, "{caller} is not among
/// the callers of {agent}" (`Refusal::NotACaller` in `tenir-sessions`),
/// which the door passes on as the 403's body.
const NOT_A_CALLER_OF_NOTES: &str = "pod:agent-callers/caller-b is not among the callers of notes";

/// The longest the scenario gives a changed placement, once the keeper is
/// idle, to hold at the door: the keeper waits until its team's driver has
/// had two passes with the new file (60 s) before it goes idle, so the
/// first call after that is expected to see it.
const CHANGE_HOLDS_WITHIN: Duration = Duration::from_secs(120);

/// A merged change of growth's to notes' callers takes effect: caller-b,
/// dropped, gets 403 and stranger, listed now, an answer, each within a time
/// measured from the merge, and caller-a, whose session is on the version the
/// agent was placed at, still reads its note from its own actor. The change is
/// no new version, so the keeper places notes again, in a change of the class
/// `workload-same-version`, which the charter lets apply alone, and goes idle
/// only once the door serves it.
async fn callers_change<G, C>(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &tenir_keeper::Keeper<tenir_githost::local::LocalHost, tenir_keeper::GitDir, G, C>,
    calls: &mut Calls<'_>,
    base: &str,
    (a, b, stranger): (&Caller<'_>, &Caller<'_>, &Caller<'_>),
    before: &[String],
) -> anyhow::Result<()>
where
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: tenir_keeper::execute::Checker + Sync,
{
    // The file is the draft alice accepted, as Tenir wrote it: one caller
    // a line.
    let was = "- pod:agent-callers/caller-b";
    let now = "- pod:agent-callers/stranger";
    let (merged, idle) = place_again(
        cluster,
        trace,
        keeper,
        (was, now),
        "growth/notes-callers",
        "notes: drop caller-b, list stranger",
        "Growth drops caller-b from notes' callers and lists stranger.",
        "alice's change of notes' callers",
    )
    .await?;
    let said = keeper
        .agents_said()
        .get(
            &tenir_record::values::WorkloadRef::parse("growth/notes")
                .map_err(|e| anyhow::anyhow!(e))?,
        )
        .cloned()
        .unwrap_or_default();
    trace.write(
        "keeper/after-the-callers-change.txt",
        &(said.clone() + "\n"),
    );
    trace.say(format!(
        "the keeper placed notes again and went idle {idle:.0} s after the merge (the runner's clock); it says of notes: {said}"
    ));
    let head = common::head_record(keeper.host.repository())?;
    let entry = head
        .platforms
        .get(&lab())
        .and_then(|p| {
            p.agents
                .iter()
                .find(|e| e.workload.to_string() == "growth/notes")
        })
        .context("notes is not placed")?;
    let listed: Vec<String> = entry
        .serve
        .callers
        .iter()
        .map(ToString::to_string)
        .collect();
    ensure!(
        listed == ["pod:agent-callers/caller-a", "pod:agent-callers/stranger"],
        "notes is placed with the callers {listed:?}"
    );

    // Each holds within CHANGE_HOLDS_WITHIN of the keeper going idle; each
    // try is kept. A refusal counts only with the driver's own words for
    // it, so that a 403 for another reason, such as a token the door
    // refuses, fails the step.
    let path_notes = format!("{base}/notes");
    let mut held = |what: &str,
                    caller: &Caller<'_>,
                    want: u16,
                    says: Option<&str>|
     -> anyhow::Result<f64> {
        let started = Instant::now();
        loop {
            let (answer, _) = calls.make(what, caller, "GET", &path_notes, None, true)?;
            if answer.status == want {
                if let Some(says) = says {
                    ensure!(
                        answer.body.contains(says),
                        "{what}: {want}, but not for the reason the step means: {}; it was to say {says:?}",
                        answer.body
                    );
                }
                return Ok(merged.elapsed().as_secs_f64());
            }
            ensure!(
                started.elapsed() < CHANGE_HOLDS_WITHIN,
                "{what}: {} {} after {} s, still not {want}",
                answer.status,
                answer.body,
                CHANGE_HOLDS_WITHIN.as_secs()
            );
            std::thread::sleep(Duration::from_secs(5));
        }
    };
    let refused = held(
        "caller-b, dropped, calls",
        b,
        403,
        Some(NOT_A_CALLER_OF_NOTES),
    )?;
    let answered = held("stranger, listed now, calls", stranger, 200, None)?;
    let (read_a, _) = calls.make(
        "caller-a reads its notes after the change",
        a,
        "GET",
        &path_notes,
        None,
        true,
    )?;
    ensure!(
        read_a.status == 200 && notes_of(&read_a.body)?.len() == 1,
        "caller-a, after the change: {} {}",
        read_a.status,
        read_a.body
    );
    let api = Api::default();
    let three = actors(cluster, &api, trace, "after the callers' change").await?;
    ensure!(
        three.len() == 3 && before.iter().all(|x| three.contains(x)),
        "after the callers' change, Substrate holds {three:?}, before {before:?}"
    );
    let line = format!(
        "after the merge of the callers' change, the keeper went idle at {idle:.0} s, caller-b got 403 at {refused:.0} s and stranger 200 at {answered:.0} s (the runner's clock, each from the merge, kubectl exec included); caller-a still reads its note; Substrate holds three actors, caller-a's and caller-b's from before and stranger's new one, since nothing ends a dropped caller's session yet"
    );
    trace.write("keeper/callers-change-times.txt", &(line.clone() + "\n"));
    trace.say(line);
    Ok(())
}

/// Growth's owner, alice, changes notes' file from `was` to `now` (each
/// text found once in it), the change passes the gate and merges, and the
/// keeper places notes again, alone, in a change of the class
/// `workload-same-version`, which the charter lets apply alone, and goes
/// idle once the door serves it. `what` names the change in the trace.
/// Returns when it merged, and how long after that the keeper went idle.
#[allow(clippy::too_many_arguments)]
async fn place_again<G, C>(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &tenir_keeper::Keeper<tenir_githost::local::LocalHost, tenir_keeper::GitDir, G, C>,
    (was, now): (&str, &str),
    branch: &str,
    title: &str,
    body: &str,
    what: &str,
) -> anyhow::Result<(Instant, f64)>
where
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: tenir_keeper::execute::Checker + Sync,
{
    use tenir_githost::GitHost;

    let path = "workloads/growth/notes/workload.yaml";
    let head = common::head_record(keeper.host.repository())?;
    let text = String::from_utf8(head.files.get(path).cloned().context("notes' file")?)?;
    ensure!(
        text.matches(was).count() == 1,
        "notes' file does not say {was:?} once: {text}"
    );
    let changed = text.replace(was, now);
    let owners = keeper.host.open_change_as(
        tenir_githost::NewChange {
            branch: branch.into(),
            title: title.into(),
            body: body.into(),
            files: tenir_githost::Files::from([(path.to_owned(), Some(changed.into_bytes()))]),
        },
        "alice",
    )?;
    let gate = keeper.host.change(&owners).await?.gate;
    ensure!(
        gate == tenir_githost::Gate::Passed,
        "the gate on {what}: {gate:?}"
    );
    keeper.host.merge(&owners).await?;
    crate::record::publish(keeper.host.repository(), cluster)?;
    let merged = Instant::now();
    trace.say(format!(
        "{what} passed the gate and merged: {was} became {now}"
    ));

    let opened = drive_watched(
        keeper,
        cluster,
        "avery",
        Duration::from_secs(900),
        Some(ONE_STATUS),
    )
    .await?;
    let idle = merged.elapsed().as_secs_f64();
    for title in &opened {
        trace.say(format!("the keeper opened: {title}"));
    }
    ensure!(
        opened == ["Place growth/notes again on lab"],
        "the keeper did not place notes again, alone, after {what}: {opened:?}"
    );
    // The class `workload-same-version`, which the charter lets apply alone.
    crate::keeper::waited_for_ops(&|_| false)?;
    Ok((merged, idle))
}

/// The scenario alice gives notes, once everything else of agent-first is
/// done: so that no step before it runs a proof. Its first request in a fresh session is the
/// session's first note, which the sample numbers 1: a session reused from
/// another run, or a caller's, would answer a higher number. Then the
/// session is suspended through the door's suspend call, and the note is
/// read back after its resume, from the kept directory.
const NOTES_PROOF: &str = r#"kind: Scenario
version: v1alpha1
goal: Keep a note in a fresh session, and read it back after a suspend
runs: 3
steps:
  - request: { method: POST, path: /notes, body: "a note of the proof" }
    check: { answer: { status: 201, body: '"n":1[,}]' } }
  - suspend: true
  - request: { method: GET, path: /notes/1 }
    check: { answer: { status: 200, body: "a note of the proof" } }
"#;

/// A scenario the notes image cannot pass in a fresh session: it asks the
/// first note to be numbered 2.
const NOTES_8080_PROOF: &str = r#"kind: Scenario
version: v1alpha1
goal: Find a note already there in a fresh session
runs: 3
request: { method: POST, path: /notes, body: "a note of the proof" }
check: { answer: { status: 201, body: '"n":2[,}]' } }
"#;

/// alice's change gives `agent` the scenario `scenario`, with a pass rule of
/// 3 of 3, which a workload with scenarios needs. Adding a scenario places
/// nothing: the keeper proves the placement that serves, with one Job as
/// the team's scenario account through the candidate route, and merges the
/// proof's entry alone. While it runs, the actors of growth's atespace are
/// read every second: the proof's candidate actors are new, each its own,
/// and none is a caller's. Then the keeper's own words say `agent` kept, or
/// unmet with the run that failed, and the entry says the same.
async fn proven<G, C>(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &tenir_keeper::Keeper<tenir_githost::local::LocalHost, tenir_keeper::GitDir, G, C>,
    agent: &str,
    scenario: &str,
    kept: bool,
) -> anyhow::Result<()>
where
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: tenir_keeper::execute::Checker + Sync,
{
    use tenir_githost::GitHost;
    use tenir_keeper::state::WorkloadState;

    let w = tenir_record::values::WorkloadRef::parse(&format!("{TEAM}/{agent}"))
        .map_err(|e| anyhow::anyhow!(e))?;
    let path = format!("workloads/{TEAM}/{agent}/workload.yaml");
    let head = common::head_record(keeper.host.repository())?;
    let entry = head
        .platforms
        .get(&lab())
        .and_then(|p| {
            p.agents
                .iter()
                .find(|a| a.workload == w && a.trial.is_none())
                .cloned()
        })
        .with_context(|| format!("{w} is not placed"))?;
    ensure!(!entry.trying, "{w} is still tried before it serves");
    let text = String::from_utf8(head.files.get(&path).cloned().context("the file")?)?;
    ensure!(
        !text.contains("\npass:"),
        "{w}'s file has a pass rule already: {text}"
    );
    let api = Api::default();
    let before = actors_now(cluster, &api).await?;
    // The candidate sessions the team's session driver ended for the
    // scenario account before the proof: the proof's are those after.
    let ended_before = ended_candidates(&fault_worker::driver_log(cluster)?, agent);
    let owners = keeper.host.open_change_as(
        tenir_githost::NewChange {
            branch: format!("growth/{agent}-scenario"),
            title: format!("{agent}: a scenario"),
            body: format!("Growth gives {agent} a scenario, which all three runs must pass."),
            files: tenir_githost::Files::from([
                (
                    path.clone(),
                    Some(format!("{}\npass: 3 of 3\n", text.trim_end()).into_bytes()),
                ),
                (
                    format!("workloads/{TEAM}/{agent}/scenarios/keep-a-note/scenario.yaml"),
                    Some(scenario.as_bytes().to_vec()),
                ),
            ]),
        },
        "alice",
    )?;
    let gate = keeper.host.change(&owners).await?.gate;
    ensure!(
        gate == tenir_githost::Gate::Passed,
        "the gate on alice's scenario for {agent}: {gate:?}"
    );
    keeper.host.merge(&owners).await?;
    crate::record::publish(keeper.host.repository(), cluster)?;
    let merged = Instant::now();
    trace.say(format!(
        "alice's change gives {w} a scenario and the pass rule 3 of 3; it passed the gate and merged"
    ));
    // The actors while the proof runs, every second, by a reader of its own.
    let control = api.control(cluster).await?;
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watcher = tokio::spawn({
        let stop = stop.clone();
        async move {
            let mut seen = std::collections::BTreeSet::new();
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                if let Ok(listed) = control.list_actors(TEAM).await {
                    seen.extend(
                        listed
                            .iter()
                            .filter_map(|a| a.metadata.as_ref().map(|m| m.name.clone())),
                    );
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            seen
        }
    });
    let driven = drive_watched(
        keeper,
        cluster,
        "avery",
        Duration::from_secs(900),
        Some(ONE_STATUS),
    )
    .await;
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let seen = watcher.await.unwrap_or_default();
    let opened = driven?;
    let idle = merged.elapsed().as_secs();
    for title in &opened {
        trace.say(format!("the keeper opened: {title}"));
    }
    let verb = if kept { "passes" } else { "fails" };
    let want = format!("{w} {verb} its scenarios on lab");
    ensure!(
        opened == [want.clone()],
        "the keeper opened {opened:?}, not the proof's change {want:?} alone"
    );
    // Agent Substrate's list, sampled each second, is a second witness: a
    // run's session may live less than a second.
    let candidate = format!("{agent}--p");
    let fresh: Vec<&String> = seen
        .iter()
        .filter(|n| n.starts_with(&candidate) && !before.contains(*n))
        .collect();
    trace.write(
        &format!("substrate/actors-during-the-proof-of-{agent}.txt"),
        &format!("before: {before:#?}\nseen while the proof ran: {seen:#?}\n"),
    );
    ensure!(
        fresh.iter().all(|n| !before.contains(*n)),
        "a proof's actor was there before it: {fresh:?}"
    );
    // The verdict, in the keeper's own words and in its entry.
    let head = common::head_record(keeper.host.repository())?;
    let placed = head
        .platforms
        .get(&lab())
        .and_then(|p| {
            p.agents
                .iter()
                .find(|a| a.workload == w && a.trial.is_none())
                .cloned()
        })
        .context("not placed")?;
    let proof = tenir_keeper::agent_proof::proof(&head, &lab(), &placed)
        .with_context(|| format!("no proof of {w} on main"))?;
    trace.write(
        &format!("keeper/proof-of-{agent}.json"),
        &serde_json::to_string_pretty(proof).unwrap_or_default(),
    );
    let view = keeper
        .last_views()
        .and_then(|v| {
            v.workloads
                .into_iter()
                .find(|v| v.workload == w.to_string())
        })
        .with_context(|| format!("the keeper's views say nothing of {w}"))?;
    let words = if kept {
        tenir_keeper::agent_proof::PASSED
    } else {
        tenir_keeper::agent_proof::FAILED
    };
    let state = if kept {
        WorkloadState::Kept
    } else {
        WorkloadState::Unmet
    };
    ensure!(
        view.state == state && view.because.contains(words),
        "the keeper says {w} is {:?}: {}",
        view.state,
        view.because
    );
    let done = proof.outcome == Some(tenir_record::changelog::Outcome::Done);
    ensure!(done == kept, "{w}'s proof entry: {:?}", proof.outcome);
    if kept {
        ensure!(
            view.because
                .contains("keep-a-note: 3 of 3 runs passed, 3 needed"),
            "{}",
            view.because
        );
        // Each run suspended its session through the door's suspend call
        // and read its note back; the resume check measured a resume.
        let resume = proof
            .steps
            .iter()
            .find(|s| s.id.as_str() == tenir_keeper::agent_proof::RESUME_STEP)
            .with_context(|| format!("{w}'s proof measured no resume: {}", view.because))?;
        ensure!(
            resume.result == Some(tenir_record::changelog::StepResult::Passed),
            "{w}'s resume check: {}",
            resume.summary
        );
        trace.say(format!("{w}'s proof measured a resume: {}", resume.summary));
    } else {
        ensure!(
            view.because
                .contains("answered 201, and its body does not match"),
            "{}",
            view.because
        );
    }
    // Each run that ran had a fresh candidate session of its own, which the
    // Job ended: the runs the proof's entry records, against the candidate
    // sessions the team's session driver ended for the scenario account
    // while it ran, read from the driver's own log, which misses none. None
    // of them is a caller's: a caller's actor is no candidate, and was there
    // before.
    let ran: usize = proof
        .steps
        .iter()
        .filter(|s| s.id.as_str() != tenir_keeper::agent_proof::RESUME_STEP)
        .map(|s| {
            s.checks
                .iter()
                .filter(|c| c.name.starts_with("run "))
                .count()
        })
        .sum();
    let log = fault_worker::driver_log(cluster)?;
    trace.write(&format!("driver/log-after-the-proof-of-{agent}.txt"), &log);
    let ended: Vec<String> = ended_candidates(&log, agent)
        .into_iter()
        .filter(|a| !ended_before.contains(a))
        .collect();
    ensure!(
        ran >= 1 && ended.len() >= ran,
        "{w}'s proof records {ran} runs, and the session driver ended {} candidate sessions of it for the scenario account while it ran: {ended:?}",
        ended.len()
    );
    ensure!(
        ended
            .iter()
            .all(|a| a.starts_with(&candidate) && !before.contains(a)),
        "a session the proof ended was not a fresh candidate session: {ended:?}, before {before:?}"
    );
    let stopped = proof
        .steps
        .iter()
        .find(|s| s.summary.contains("stopped after"))
        .map(|s| format!("; {}", s.summary))
        .unwrap_or_default();
    trace.say(format!(
        "{w} is {:?} in the keeper's own words, {idle} s after alice's change merged (the runner's clock): {}. Its proof made {ran} runs{stopped}; the session driver ended {} fresh candidate sessions of it for the scenario account, each its own and none a caller's: {ended:?}; Agent Substrate's list, sampled each second, showed {} of them: {fresh:?}",
        view.state,
        view.because,
        ended.len(),
        fresh.len()
    ));
    Ok(())
}

/// The candidate sessions of `agent` that the session driver's log says it
/// ended for their caller, each once: what a proof's Job ends with `DELETE`.
fn ended_candidates(log: &str, agent: &str) -> Vec<String> {
    let said = format!("ended session {agent}--p");
    let mut ended: Vec<String> = log
        .lines()
        .filter(|line| line.contains("(Caller)"))
        .filter_map(|line| {
            let at = line.find(&said)? + "ended session ".len();
            line[at..].split_whitespace().next().map(str::to_owned)
        })
        .collect();
    ended.sort();
    ended.dedup();
    ended
}

/// The names of growth's actors now.
async fn actors_now(cluster: &Cluster, api: &Api) -> anyhow::Result<Vec<String>> {
    let control = api.control(cluster).await?;
    Ok(control
        .list_actors(TEAM)
        .await?
        .iter()
        .filter_map(|a| a.metadata.as_ref().map(|m| m.name.clone()))
        .collect())
}

/// The expiry of the fixture's declaration.
const LONG_EXPIRY: &str = "expireAfter: 1h";

/// The expiry that agent-sessions, agent-fault-worker, agent-remove-tenir
/// and agent-version find notes with. They need it short: agent-sessions
/// shows a session deleted once it has had no request for `expireAfter`, and
/// each of them waits until the sessions before it are gone.
const SHORT_EXPIRY: &str = "expireAfter: 2m";

/// The fixture's declaration with [`SHORT_EXPIRY`] from the start, for a
/// scenario with no session of its own to lose.
fn expires_soon(declared: Vec<u8>) -> anyhow::Result<Vec<u8>> {
    let text = String::from_utf8(declared)?;
    ensure!(
        text.contains(LONG_EXPIRY),
        "the fixture's declaration does not say {LONG_EXPIRY:?}"
    );
    Ok(text.replacen(LONG_EXPIRY, SHORT_EXPIRY, 1).into_bytes())
}

/// Places notes again with [`SHORT_EXPIRY`] for the scenario that goes on
/// from this platform. The
/// fixture's expiry, an hour, is more than twice the sum of the time limits
/// of agent-first's steps between two requests of caller-a's session (the
/// keeper's 900 s after the callers' change, the two passes and the door's
/// and network's readouts before it, `CHANGE_HOLDS_WITHIN` twice after it):
/// so no session of agent-first's expires during it however slow the
/// runner, and its check that caller-a still reads its note after the
/// placement fails only if the placement lost the session. Its sessions may
/// expire once this is placed; the next scenario ends or waits out those it
/// finds.
async fn short_expiry<G, C>(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &tenir_keeper::Keeper<tenir_githost::local::LocalHost, tenir_keeper::GitDir, G, C>,
) -> anyhow::Result<()>
where
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: tenir_keeper::execute::Checker + Sync,
{
    let (_, idle) = place_again(
        cluster,
        trace,
        keeper,
        (LONG_EXPIRY, SHORT_EXPIRY),
        "growth/notes-short-expiry",
        "notes: keep an idle session 2 minutes",
        "Growth keeps an idle session of notes 2 minutes.",
        "alice's change of notes' expiry",
    )
    .await?;
    let head = common::head_record(keeper.host.repository())?;
    let placed = head
        .platforms
        .get(&lab())
        .and_then(|p| {
            p.agents
                .iter()
                .find(|e| e.workload.to_string() == "growth/notes")
        })
        .and_then(|e| e.serve.sessions.as_ref())
        .and_then(|s| s.expire_after.as_ref())
        .map(tenir_record::values::Duration::seconds);
    ensure!(
        placed == Some(120),
        "notes is placed with expireAfter {placed:?} s, not 120"
    );
    trace.say(format!(
        "notes placed again with {SHORT_EXPIRY}; the keeper went idle {idle:.0} s after the merge (the runner's clock)"
    ));
    Ok(())
}

/// Tenir's image as a platform without the `tenir` component names it: the
/// release the `tenir` pack pins. This checkout's image is loaded into every
/// node under that name, so the door's key relay and the session driver run
/// this checkout, as they would run the release built from it. Gives that
/// name and the image's id, which every node holds it under.
///
/// A kubelet takes a loaded image as present only while it has never pulled
/// the same image itself: once it has, with a pod's pull Secret, it verifies
/// the image for every pod on that node, and a pod without that Secret pulls
/// the name from its registry (Kubernetes 1.35 and later,
/// `KubeletEnsureSecretPulledImages`, policy `NeverVerifyPreloadedImages`).
/// So no pod of the scenario names this checkout's image otherwise; see
/// [`tenir_image_held`].
fn provide_tenir_image(cluster: &Cluster, trace: &Trace) -> anyhow::Result<(String, String)> {
    let packs = common::packs()?;
    let named = tenir_packs::mirror::tenir_image(&packs, tenir_packs::mirror::TENIR_REPOSITORY)
        .context("the tenir pack pins no release")?;
    let built = std::env::var("TENIR_SUITE_IMAGE").context("TENIR_SUITE_IMAGE is not set")?;
    let built = of_this_machine(&built)?;
    command("docker", &["pull", "--quiet", &built])?;
    command("docker", &["tag", &built, &named])?;
    let nodes = cluster.kubectl(&["get", "nodes", "-o", "jsonpath={.items[*].metadata.name}"])?;
    let mut ids = BTreeMap::new();
    for node in nodes.split_whitespace() {
        let mut save = Command::new("docker")
            .args(["save", &named])
            .stdout(Stdio::piped())
            .spawn()
            .context("docker save")?;
        let import = Command::new("docker")
            .args([
                "exec",
                "-i",
                node,
                "ctr",
                "--namespace=k8s.io",
                "images",
                "import",
                "--all-platforms",
                // No `--digests`: it adds a name `import-<date>@<digest>`
                // for the same image, which a node later could not find
                // when it created a container of a pod that names the image
                // by another name, as a Job naming the keeper's image does
                // (suite run 50063305977: `failed to check if this is a
                // checkpoint image: … import-… not found`).
                "-",
            ])
            .stdin(save.stdout.take().context("docker save's output")?)
            .output()
            .context("ctr images import")?;
        let saved = save.wait()?;
        ensure!(
            saved.success() && import.status.success(),
            "loading {named} into {node}: {}",
            String::from_utf8_lossy(&import.stderr)
        );
        ids.insert(node.to_owned(), node_image_id(node, &named)?);
    }
    let mut held: Vec<&String> = ids.values().collect();
    held.dedup();
    let [id] = held.as_slice() else {
        anyhow::bail!("the nodes hold {named} as different images after the load: {ids:?}");
    };
    let id = (*id).clone();
    trace.say(format!(
        "this checkout's image, {built}, is loaded into the nodes {} under the release's tag {named}, the image a platform without the tenir component names for the key relay and the driver: each node holds it as {id}. The key relay and the driver run this checkout, so the answer holds for a release that carries it, not for the published {named}, whose key relay asks for the key set as application/json and is refused 406 (suite run 48732380241)",
        ids.keys().cloned().collect::<Vec<_>>().join(", ")
    ));
    Ok((named, id))
}

/// The image a node of this machine runs of `image`. A release's image is an
/// index of several platforms, of which Docker pulls one: what it saves then
/// names manifests it does not hold, and a node's runtime refuses it. So the
/// one of this machine is named by its own digest. An image built here for
/// this machine alone stays as it is named.
fn of_this_machine(image: &str) -> anyhow::Result<String> {
    let index: Value = serde_json::from_str(&command("crane", &["manifest", image])?)
        .with_context(|| format!("the manifest of {image}"))?;
    let arch = command("docker", &["version", "--format", "{{.Server.Arch}}"])?;
    Ok(one_platform(image, &index, arch.trim()))
}

fn one_platform(image: &str, index: &Value, arch: &str) -> String {
    // What a build attests of itself stands in the index too, as a manifest
    // of the platform "unknown".
    let platforms: Vec<&Value> = index["manifests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["platform"]["os"] == "linux")
        .collect();
    let own = platforms
        .iter()
        .find(|m| m["platform"]["architecture"] == arch)
        .and_then(|m| m["digest"].as_str());
    match own {
        Some(digest) if platforms.len() > 1 => {
            let name = image.split('@').next().unwrap_or(image);
            format!("{name}@{digest}")
        }
        _ => image.to_owned(),
    }
}

/// The id of the image a node's container runtime holds under `name`, as
/// the kubelet sees it.
fn node_image_id(node: &str, name: &str) -> anyhow::Result<String> {
    let out = command(
        "docker",
        &["exec", node, "crictl", "inspecti", "-o", "json", name],
    )
    .with_context(|| format!("{node} holds no image {name}"))?;
    let image: Value =
        serde_json::from_str(&out).with_context(|| format!("crictl inspecti {name} on {node}"))?;
    image["status"]["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .with_context(|| format!("crictl inspecti {name} on {node} gives no id"))
}

/// Before the build, which starts the door's key relay and the session
/// driver: every node still holds this checkout's image under the release's
/// tag, and no pod in the cluster has named it otherwise (by the repository
/// it was built into), so that no node's kubelet has pulled it and none
/// verifies it and pulls the published release instead (see
/// [`provide_tenir_image`]).
fn tenir_image_held(cluster: &Cluster, trace: &Trace, named: &str, id: &str) -> anyhow::Result<()> {
    let nodes = cluster.kubectl(&["get", "nodes", "-o", "jsonpath={.items[*].metadata.name}"])?;
    let nodes: Vec<&str> = nodes.split_whitespace().collect();
    for node in &nodes {
        let held = node_image_id(node, named)?;
        ensure!(
            held == id,
            "before the build, {node} holds {named} as {held}, not this checkout's {id}: the door's key relay or the driver on {node} would run another image"
        );
    }
    let otherwise = pods_naming_otherwise(cluster, named)?;
    let built = std::env::var("TENIR_SUITE_IMAGE").context("TENIR_SUITE_IMAGE is not set")?;
    let repository = image_repository(&built);
    ensure!(
        otherwise.is_empty(),
        "before the build, pods named this checkout's image otherwise than {named}, so their nodes' kubelets pulled it and will pull the published {named} for the door and the driver: {}",
        otherwise.join("; ")
    );
    trace.say(format!(
        "before the build, each of the nodes {} holds {named} as this checkout's image {id}, and no pod has named that image otherwise ({repository} or another tag): no kubelet pulled it, so none will pull the published {named} for the door's key relay or the driver",
        nodes.join(", ")
    ));
    Ok(())
}

/// The containers of pods in the cluster that name this checkout's image by
/// the repository it was built into (`TENIR_SUITE_IMAGE`) and not as
/// `named`, the release's tag it is loaded under, as `<namespace>/<pod> on
/// <node> names <image>`.
fn pods_naming_otherwise(cluster: &Cluster, named: &str) -> anyhow::Result<Vec<String>> {
    let built = std::env::var("TENIR_SUITE_IMAGE").context("TENIR_SUITE_IMAGE is not set")?;
    let repository = image_repository(&built);
    let pods: Value = serde_json::from_str(&cluster.kubectl(&[
        "--request-timeout=30s",
        "get",
        "pods",
        "-A",
        "-o",
        "json",
    ])?)?;
    let mut otherwise = Vec::new();
    for pod in pods["items"].as_array().into_iter().flatten() {
        let spec = &pod["spec"];
        for container in ["initContainers", "containers"]
            .iter()
            .flat_map(|list| spec[*list].as_array().into_iter().flatten())
        {
            let image = container["image"].as_str().unwrap_or_default();
            if image != named && image_repository(image) == repository {
                otherwise.push(format!(
                    "{}/{} on {} names {image}",
                    pod["metadata"]["namespace"].as_str().unwrap_or("?"),
                    pod["metadata"]["name"].as_str().unwrap_or("?"),
                    spec["nodeName"].as_str().unwrap_or("no node"),
                ));
            }
        }
    }
    Ok(otherwise)
}

/// Looks, every 10 s and for as long as it is polled, for a pod that names
/// this checkout's image otherwise than `named`, and gives the failure that
/// names it. For a build that waits on pods (AX's, the wrap's), run beside
/// it, so that a stray name fails the scenario at once with its pod instead
/// of at the wait's limit.
async fn stray_image_name(cluster: &Cluster, named: &str) -> anyhow::Error {
    // A look that fails is said and tried again; only a run of failures ends
    // the scenario, so that one failed `kubectl` does not.
    const FAILURES: usize = 5;
    let mut failed = 0;
    loop {
        tokio::time::sleep(Duration::from_secs(10)).await;
        match pods_naming_otherwise(cluster, named) {
            Ok(otherwise) if otherwise.is_empty() => failed = 0,
            Ok(otherwise) => {
                return anyhow::anyhow!(
                    "pods name this checkout's image otherwise than {named}, so their nodes' kubelets pulled it and will pull the published {named} for the next pod that names the tag: {}",
                    otherwise.join("; ")
                );
            }
            Err(e) => {
                failed += 1;
                println!(
                    "  looking for pods that name this checkout's image failed ({failed} in a row): {e:#}"
                );
                if failed >= FAILURES {
                    return e.context(format!(
                        "looking for pods that name this checkout's image failed {FAILURES} times in a row"
                    ));
                }
            }
        }
    }
}

/// An image's repository: its name without tag or digest.
fn image_repository(image: &str) -> &str {
    let name = image.split('@').next().unwrap_or(image);
    match name.rsplit_once(':') {
        Some((repository, tag)) if !tag.contains('/') => repository,
        _ => name,
    }
}

/// A failure of the build or of a rollout, followed by what the pods of the
/// door and the driver that are not ready say ([`not_ready_pods`]).
fn with_pods_not_ready(cluster: &Cluster, e: anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!("{e:#}\n{}", not_ready_pods(cluster, &[DOOR, RUNS]))
}

/// The pods of `namespaces` that are not ready, each with its node, the
/// image each container runs (by name and by the id the node ran) and the
/// last lines its container wrote: for a failure of the build or of a
/// rollout, so that a pod that ran another image says so.
fn not_ready_pods(cluster: &Cluster, namespaces: &[&str]) -> String {
    let mut out = Vec::new();
    for namespace in namespaces {
        let pods = match cluster
            .kubectl(&["-n", namespace, "get", "pods", "-o", "json"])
            .and_then(|o| Ok(serde_json::from_str::<Value>(&o)?))
        {
            Ok(pods) => pods,
            Err(e) => {
                out.push(format!("the pods of {namespace} could not be read: {e:#}"));
                continue;
            }
        };
        for pod in pods["items"].as_array().into_iter().flatten() {
            let ready = pod["status"]["conditions"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|c| c["type"] == "Ready" && c["status"] == "True");
            if ready {
                continue;
            }
            let name = pod["metadata"]["name"].as_str().unwrap_or("?");
            let node = pod["spec"]["nodeName"].as_str().unwrap_or("no node");
            let mut line = format!("pod {namespace}/{name} on {node} is not ready");
            let statuses = ["initContainerStatuses", "containerStatuses"]
                .iter()
                .flat_map(|list| pod["status"][*list].as_array().into_iter().flatten());
            for status in statuses {
                line.push_str(&container_said(cluster, namespace, name, status));
            }
            out.push(line);
        }
    }
    if out.is_empty() {
        format!("every pod of {} is ready", namespaces.join(" and "))
    } else {
        out.join("\n")
    }
}

/// One container of a pod that is not ready: its image, the id the node
/// ran, its state and restarts, and its last lines.
fn container_said(cluster: &Cluster, namespace: &str, pod: &str, status: &Value) -> String {
    let container = status["name"].as_str().unwrap_or("?");
    let state = |s: &Value| {
        s.as_object()
            .and_then(|o| o.iter().next())
            .map(|(k, v)| match v["reason"].as_str() {
                Some(reason) => format!("{k} ({reason})"),
                None => k.clone(),
            })
            .unwrap_or_else(|| "unknown".to_owned())
    };
    let restarts = status["restartCount"].as_u64().unwrap_or(0);
    let mut logs = vec!["-n", namespace, "logs", pod, "-c", container, "--tail=5"];
    if restarts > 0 {
        logs.push("--previous");
    }
    let said = cluster
        .kubectl(&logs)
        .map(|l| l.lines().map(str::trim).collect::<Vec<_>>().join(" | "))
        .unwrap_or_else(|e| format!("(no log: {e:#})"));
    format!(
        "\n  container {container}: image {}, ran {}, ready {}, {}, {restarts} restarts, last state {}; its last lines: {}",
        status["image"].as_str().unwrap_or("?"),
        status["imageID"]
            .as_str()
            .filter(|i| !i.is_empty())
            .unwrap_or("nothing yet"),
        status["ready"].as_bool().unwrap_or(false),
        state(&status["state"]),
        if status["lastState"]
            .as_object()
            .is_some_and(|o| !o.is_empty())
        {
            state(&status["lastState"])
        } else {
            "none".to_owned()
        },
        if said.is_empty() { "none" } else { &said },
    )
}

/// alice's `tenir declare --agent` of the sample, her settings pushed onto
/// the declaration, the keeper's ticks until its card, the draft read and
/// checked, and her `tenir accept`, which merges it once the gate passes.
/// Gives the staged image the draft names.
async fn declare_and_accept<G, C>(
    cluster: &Cluster,
    trace: &Trace,
    keeper: &tenir_keeper::Keeper<tenir_githost::local::LocalHost, tenir_keeper::GitDir, G, C>,
    local: &str,
    notes: &str,
    declared: &[u8],
    (tenir, tenir_id): (&str, &str),
) -> anyhow::Result<String>
where
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: tenir_keeper::execute::Checker + Sync,
{
    use tenir_githost::GitHost;

    // An owner declares the tag they pushed; Tenir pins it. With no tag
    // the registry is asked for `latest`, which the suite never pushes (suite
    // run 49071871546: "the registry did not give the image: Missing").
    let tag = format!(
        "{}:{}",
        notes.split('@').next().unwrap_or(notes),
        super::task::SAMPLE_TAG
    );
    let tag = tag.as_str();
    let digest = notes
        .split_once('@')
        .map(|(_, d)| d.to_owned())
        .context("the sample's image is not pinned")?;
    let mut args = vec!["declare", tag, "--team", TEAM, "--name", AGENT, "--agent"];
    for caller in DECLARED_CALLERS {
        args.extend(["--caller", caller]);
    }
    args.extend(["--local", local, "--as", "alice"]);
    let said = command_tenir(&args)?;
    trace.say(format!("alice: tenir {}: {}", args.join(" "), said.trim()));
    let path = format!("workloads/{TEAM}/{AGENT}/workload.yaml");
    let open = keeper.host.all_open_changes().await?;
    let change = open
        .iter()
        .find(|c| c.paths.contains(&path))
        .map(|c| c.change.clone())
        .context("alice's declaration is not open")?;
    let declaration = keeper.host.change(&change).await?;
    let (head, _) =
        tenir_record::Snapshot::from_git(keeper.host.repository(), &declaration.head.0)?;
    let mut text = String::from_utf8(head.files.get(&path).cloned().context("the declaration")?)?;
    trace.write("declare/declared-by-tenir-declare.yaml", &text);
    text.push_str(std::str::from_utf8(declared)?);
    keeper.host.push_to_change_as(
        &change,
        tenir_githost::Files::from([(path.clone(), Some(text.clone().into_bytes()))]),
        "alice",
    )?;
    trace.write("declare/declared.yaml", &text);
    trace.say(format!(
        "alice adds to her declaration #{} what she knows of notes, and leaves out its ready path, its kept directory and its digest",
        change.number
    ));

    // The door and the driver come with the build that the trial waits for.
    // Every node must hold this checkout's image under the release's tag
    // before then, and no pod may have named it otherwise, or that node's
    // kubelet pulls the published release for them.
    tenir_image_held(cluster, trace, tenir, tenir_id)?;

    // The keeper picks it up, stages the image, and posts the card: with no
    // platform for agents and no agent of growth's placed, a trial would
    // need ops' approval, and a declaration alone asks ops for nothing.
    let started = Instant::now();
    let mut told = BTreeMap::new();
    let card = loop {
        let (status, _) = tick_once(keeper, cluster, "avery").await?;
        let comments = keeper.host.comments(&change).await?;
        for said in comments.iter().filter(|c| {
            c.author == "tenir[bot]" && c.body.contains("<!-- tenir:declaration trial ")
        }) {
            if told.insert(said.body.clone(), ()).is_none() {
                trace.say(format!(
                    "Tenir on #{}, {} s after the declaration: {}",
                    change.number,
                    started.elapsed().as_secs(),
                    said.body.lines().next().unwrap_or_default()
                ));
            }
        }
        if let Some(card) = comments
            .iter()
            .find(|c| c.body.contains(tenir_keeper::draft::DRAFTED))
        {
            break card.body.clone();
        }
        if let Some(refused) = comments.iter().find(|c| {
            c.author == "tenir[bot]" && c.body.contains("<!-- tenir:declaration refused ")
        }) {
            anyhow::bail!(
                "Tenir's trial refused notes, after {} s: {}",
                started.elapsed().as_secs(),
                refused.body
            );
        }
        // Tenir said why it holds the draft: no card comes until the cause
        // passes, so the scenario fails at once with Tenir's reason.
        if let Some(held) = comments
            .iter()
            .find(|c| c.author == "tenir[bot]" && c.body.contains("<!-- tenir:declaration unread "))
        {
            anyhow::bail!(
                "Tenir holds alice's draft and says why, after {} s: {}",
                started.elapsed().as_secs(),
                held.body
            );
        }
        ensure!(
            started.elapsed() < CARD_WITHIN,
            "no card on alice's declaration within {} s; the keeper: {status:?}; said: {:?}",
            CARD_WITHIN.as_secs(),
            comments.iter().map(|c| c.body.as_str()).collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    trace.write("declare/card.md", &card);
    crate::keeper::waited_for_ops(&|_| false)?;
    // No trial ran: the keeper placed no draft version, and started no Job
    // (growth's runs namespace does not exist yet).
    let before = common::head_record(keeper.host.repository())?;
    ensure!(
        before
            .platforms
            .get(&lab())
            .is_none_or(|p| p.agents.is_empty()
                && !p.components.iter().any(|c| {
                    matches!(c.pack.as_str(), "agent-substrate" | "worker-pool" | "door")
                })),
        "the keeper built or placed something for alice's declaration alone: {:?}",
        before.platforms.get(&lab())
    );
    trace.say(format!(
        "Tenir's card on #{} after {} s:\n{card}",
        change.number,
        started.elapsed().as_secs()
    ));
    let draft = tenir_githost::drafted::Draft::read(&card).context("the card holds no draft")?;
    let drafted = String::from_utf8(
        draft
            .files
            .get(&path)
            .cloned()
            .context("the drafted file")?,
    )?;
    let file: tenir_record::workload::Workload = tenir_record::parse::from_yaml(&drafted)
        .map_err(|e| anyhow::anyhow!("the drafted file does not read: {e:?}"))?;
    let image = file.image.as_ref().context("the draft names no image")?;
    let staged = image.to_string();
    let charter = head.charters.values().next().context("no charter")?;
    let registry = charter
        .registry()
        .context("the charter names no registry")?
        .wraps()
        .to_string();
    ensure!(
        staged.starts_with(&format!("{registry}/")),
        "the draft names {staged}, not an image in the charter's registry {registry}"
    );
    let staged_digest = image
        .digest()
        .context("the draft's image has no digest")?
        .to_owned();
    // The digest is the owner's image's for the nodes' platform: the tag's
    // own, or one its index lists.
    if staged_digest != digest {
        let index = command("crane", &["manifest", notes])?;
        ensure!(
            index.contains(&staged_digest),
            "the staged digest {staged_digest} is neither {digest} nor one its index lists"
        );
    }
    // The charter's registry holds it, by that digest: read as the runner
    // reaches the same registry.
    let repository = staged.split('@').next().unwrap_or_default();
    let repository = match repository.rsplit_once(':') {
        Some((name, tag)) if !tag.contains('/') => name,
        _ => repository,
    };
    let held = format!(
        "{}@{staged_digest}",
        repository.replacen(
            registry.split('/').next().unwrap_or_default(),
            &crate::images::registry(),
            1
        )
    );
    let found = command("crane", &["digest", &held])?;
    ensure!(
        found.trim() == staged_digest,
        "the charter's registry gives {held} as {}, not {staged_digest}",
        found.trim()
    );
    let serve = file.serve.as_ref().context("the draft serves nothing")?;
    ensure!(
        serve.ready.as_ref().map(ToString::to_string).as_deref() == Some("/healthz"),
        "the draft's ready path is {:?}, not /healthz from the image's health check",
        serve.ready
    );
    let kept: Vec<String> = file.kept_files().iter().map(ToString::to_string).collect();
    ensure!(
        kept == ["/data"],
        "the draft keeps {kept:?}, not /data from the image's volume"
    );
    ensure!(
        card.contains("Read from image: it exposes port 80"),
        "the card does not say the image exposes port 80"
    );
    // The trial's line on the card: not tried, since the cluster has no
    // platform for agents, the first condition the keeper reads.
    let trial = judge_not_tried(&card, tenir_keeper::agent_trial::not_tried::NO_PLATFORM)?;
    ensure!(
        drafted.contains("with no trial run"),
        "the drafted file does not say it rests on no trial run"
    );
    trace.say(format!(
        "the card says the image was not tried, and why, {} s after alice's declaration: {trial}; the drafted resumeWithin is {:?}, alice's own",
        started.elapsed().as_secs(),
        serve.resume_within
    ));
    trace.say(format!(
        "the draft names the staged image {staged}, held in the charter's registry under the sample's digest, and carries what the inspection read: port 80, serve.ready /healthz from the health check, keep.files [/data] from the volume"
    ));

    let accepted = command_tenir(&[
        "accept",
        &format!("{TEAM}/{AGENT}"),
        "--local",
        local,
        "--as",
        "alice",
    ])?;
    trace.say(format!(
        "alice: tenir accept {TEAM}/{AGENT}: {}",
        accepted.trim()
    ));
    let after = keeper.host.change(&change).await?;
    ensure!(
        after.state == tenir_githost::State::Merged,
        "alice's acceptance did not merge #{}: {:?}",
        change.number,
        after.gate
    );
    crate::record::publish(keeper.host.repository(), cluster)?;
    Ok(staged)
}

/// The draft allocation of the scenario's charter, which a trial runs at.
const DRAFT_CPU: &str = "250m";
const DRAFT_MEMORY: &str = "256Mi";

/// The card's trial line says the image was not tried, for `why`, in the
/// keeper's own words. Gives the line.
fn judge_not_tried(card: &str, why: &str) -> anyhow::Result<String> {
    use tenir_keeper::agent_trial::{NOT_TRIED, NOT_TRIED_RULE};
    let trial = card
        .lines()
        .find(|l| l.starts_with("Trial run:"))
        .context("the card has no line of the trial run")?;
    let said = format!("{NOT_TRIED}: {why}. {NOT_TRIED_RULE}");
    ensure!(
        trial.contains(&said),
        "the card's trial line does not say {said:?}: {trial}"
    );
    Ok(trial.to_owned())
}

/// The card's trial line says the image was tried once, at the charter's
/// draft allocation, through the candidate route, with the start its Job
/// measured, `start_ms`.
fn judge_tried(trial: &str, start_ms: u64) -> anyhow::Result<()> {
    use tenir_keeper::agent_trial::{PULL_WORDS, answered_words, start_words};
    for said in [
        "tried once, as one session of a draft version through the door's candidate route"
            .to_owned(),
        format!("at the draft allocation of {DRAFT_CPU} CPU and {DRAFT_MEMORY}"),
        start_words(start_ms),
        PULL_WORDS.to_owned(),
        answered_words("/healthz"),
        "CPU time and peak memory: not measured".to_owned(),
        "hosts refused: not measured".to_owned(),
    ] {
        ensure!(
            trial.contains(&said),
            "the card's trial line does not say {said:?}: {trial}"
        );
    }
    Ok(())
}

/// The refusal on the declaration of `agent` says, in the keeper's words,
/// that the image was not proposed because it did not answer on port 80:
/// its session never came up, as a real Agent Substrate's router says when
/// the probe gave up, the one refusal the trial is certain of for such an
/// image.
fn judge_refusal(refusal: &str, agent: &str) -> anyhow::Result<()> {
    use tenir_keeper::agent_trial::NEVER_CAME_UP;
    let workload = tenir_record::values::WorkloadRef::parse(&format!("{TEAM}/{agent}"))
        .map_err(|e| anyhow::anyhow!(e))?;
    for said in [
        tenir_keeper::agent_trial::refusal_head(&workload),
        tenir_keeper::agent_trial::probe_words("/healthz"),
        tenir_keeper::agent_trial::NEVER_CAME_UP_PULL.to_owned(),
        tenir_keeper::agent_trial::WHAT_NEXT.to_owned(),
    ] {
        ensure!(
            refusal.contains(&said),
            "the refusal does not say {said:?}: {refusal}"
        );
    }
    ensure!(
        refusal.contains(NEVER_CAME_UP),
        "the refusal is not for an agent whose session never came up: {refusal}"
    );
    Ok(())
}

/// The kind registry's address on the cluster's Docker network: what a pod
/// reaches, as `<IPv4 address>:5000`.
fn in_cluster_registry() -> anyhow::Result<String> {
    crate::images::cluster_registry()
}

const APPLY: [&str; 5] = ["apply", "--server-side", "--force-conflicts", "-f", "-"];

/// The registry's Secrets in `tenir-system`, as ops make them before the
/// build. The kind registry asks nobody to sign in, so they hold no
/// credentials.
fn registry_secrets(cluster: &Cluster) -> anyhow::Result<()> {
    for name in ["tenir-registry-push", "tenir-registry-pull"] {
        let secret = format!(
            "apiVersion: v1\nkind: Secret\nmetadata: {{ name: {name}, namespace: tenir-system }}\ntype: kubernetes.io/dockerconfigjson\nstringData: {{ .dockerconfigjson: '{{\"auths\":{{}}}}' }}\n"
        );
        cluster.kubectl_with(&APPLY, Some(secret.as_bytes()))?;
    }
    Ok(())
}

fn rolled_out(cluster: &Cluster, namespace: &str, deployment: &str) -> anyhow::Result<()> {
    let target = format!("deployment/{deployment}");
    let status = [
        "-n",
        namespace,
        "rollout",
        "status",
        &target,
        "--timeout=10m",
    ];
    if cluster.kubectl(&status).is_err() {
        std::thread::sleep(Duration::from_secs(10));
        cluster.kubectl(&status)?;
    }
    Ok(())
}

/// Each step's checks, from the changelog of the build and the placement.
fn keeper_checks(trace: &Trace, head: &tenir_record::Snapshot) {
    let mut out = String::new();
    for ((cluster, id), entry) in &head.changelog {
        out.push_str(&format!("== {cluster}/{id}: {:?}\n", entry.outcome));
        for step in &entry.steps {
            out.push_str(&format!("  {}\n", step.summary));
            for check in &step.checks {
                out.push_str(&format!(
                    "    {} {:?}: {}\n",
                    check.name, check.result, check.evidence
                ));
            }
        }
    }
    trace.write("keeper/step-checks.txt", &out);
}

/// The two driver pods: ready, admitted at the namespace's pod security
/// level, each with its serving certificate and both trust bundles, and one
/// leading. Gives the leader's pod and its address.
fn driver_pods(cluster: &Cluster, trace: &Trace, tenir: &str) -> anyhow::Result<(String, String)> {
    let level = cluster.kubectl(&[
        "get",
        "namespace",
        RUNS,
        "-o",
        "jsonpath={.metadata.labels.pod-security\\.kubernetes\\.io/enforce}",
    ])?;
    let pods: Value = serde_json::from_str(&cluster.kubectl(&[
        "-n",
        RUNS,
        "get",
        "pods",
        "-l",
        "app.kubernetes.io/name=session-driver",
        "-o",
        "json",
    ])?)?;
    let mut ready = Vec::new();
    for pod in pods["items"].as_array().into_iter().flatten() {
        let name = pod["metadata"]["name"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let is_ready = pod["status"]["conditions"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|c| c["type"] == "Ready" && c["status"] == "True");
        let image = pod["spec"]["containers"][0]["image"]
            .as_str()
            .unwrap_or_default();
        ensure!(image == tenir, "{name} runs {image}, not {tenir}");
        if is_ready {
            let files = cluster.kubectl(&[
                "-n",
                RUNS,
                "exec",
                &name,
                "--",
                "ls",
                "/run/session-driver/serving",
                "/run/servicedns-ca",
                "/run/podidentity-ca",
                "/var/run/secrets/ateapi",
            ])?;
            ensure!(
                files.contains("credential-bundle.pem")
                    && files.matches("trust-bundle.pem").count() == 2
                    && files.contains("token"),
                "{name}'s projected files: {files}"
            );
            trace.say(format!(
                "driver pod {name}: ready, admitted under pod security {level:?}, with its serving certificate and both trust bundles: {}",
                files.split_whitespace().collect::<Vec<_>>().join(" ")
            ));
            let ip = pod["status"]["podIP"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            ready.push((name, ip));
        }
    }
    ensure!(
        ready.len() == 2,
        "{} driver pods are ready, not 2",
        ready.len()
    );
    let holder = cluster.kubectl(&[
        "-n",
        RUNS,
        "get",
        "lease",
        LEASE,
        "-o",
        "jsonpath={.spec.holderIdentity}",
    ])?;
    let leader = ready
        .iter()
        .find(|(name, _)| *name == holder.trim())
        .cloned()
        .with_context(|| format!("the lease's holder {holder:?} is not a ready driver pod"))?;
    trace.say(format!("the lease {LEASE} is held by {}", leader.0));
    Ok(leader)
}

/// The callers' namespace, accounts and pods: each pod mounts a projected
/// token for the door's audience and the cluster's trust bundle of the
/// signer that signs the door's certificate, and nothing else.
fn callers(cluster: &Cluster, client: &str) -> anyhow::Result<()> {
    let mut manifest =
        format!("apiVersion: v1\nkind: Namespace\nmetadata: {{ name: {CALLERS} }}\n");
    for account in ["caller-a", "caller-b", "stranger"] {
        manifest.push_str(&format!(
            "---\napiVersion: v1\nkind: ServiceAccount\nmetadata: {{ name: {account}, namespace: {CALLERS} }}\n---
apiVersion: v1
kind: Pod
metadata: {{ name: {account}, namespace: {CALLERS}, labels: {{ app: door-caller }} }}
spec:
  serviceAccountName: {account}
  automountServiceAccountToken: false
  terminationGracePeriodSeconds: 1
  securityContext: {{ runAsNonRoot: true, runAsUser: 10001, runAsGroup: 10001, seccompProfile: {{ type: RuntimeDefault }} }}
  containers:
  - name: caller
    image: {client}
    command: [sleep, \"86400\"]
    securityContext: {{ allowPrivilegeEscalation: false, readOnlyRootFilesystem: false, capabilities: {{ drop: [ALL] }} }}
    volumeMounts: [{{ name: door, mountPath: /run/door, readOnly: true }}]
  volumes:
  - name: door
    projected:
      sources:
      - serviceAccountToken: {{ audience: \"{DOOR_AUDIENCE}\", expirationSeconds: 3600, path: token }}
      - clusterTrustBundle:
          signerName: {signer}
          labelSelector: {{ matchLabels: {{ podcert.ate.dev/canarying: live }} }}
          path: ca.pem
",
            signer = crate::substrate::SERVICEDNS_SIGNER,
        ));
    }
    cluster.kubectl_with(&APPLY, Some(manifest.as_bytes()))?;
    cluster.kubectl(&[
        "-n",
        CALLERS,
        "wait",
        "--for=condition=Ready",
        "pod",
        "--all",
        "--timeout=5m",
    ])?;
    Ok(())
}

/// The notes in a `GET /notes` answer.
fn notes_of(body: &str) -> anyhow::Result<Vec<String>> {
    serde_json::from_str(body.trim()).with_context(|| format!("not a list of notes: {body:?}"))
}

/// The actors of growth's atespace, as Agent Substrate lists them to the
/// keeper, a global viewer: their names, each kept whole.
async fn actors(
    cluster: &Cluster,
    api: &Api,
    trace: &Trace,
    when: &str,
) -> anyhow::Result<Vec<String>> {
    let control = api.control(cluster).await?;
    let listed = control.list_actors(TEAM).await?;
    let mut names: Vec<String> = listed
        .iter()
        .filter_map(|a| a.metadata.as_ref().map(|m| m.name.clone()))
        .collect();
    names.sort();
    let file = format!(
        "substrate/actors-{}.txt",
        when.replace(|c: char| !c.is_ascii_alphanumeric(), "-")
    );
    trace.write(
        &file,
        &format!("{when}: {} actors in {TEAM}\n{listed:#?}\n", listed.len()),
    );
    for name in &names {
        ensure!(
            name.starts_with(&format!("{AGENT}--")),
            "an actor of growth that is not a session of notes: {name}"
        );
    }
    Ok(names)
}

/// The template the driver created, read back from Agent Substrate whole,
/// and compared with the one the agent's file holds as the driver compares
/// them. Gives the template's name.
/// `staged` is the image Tenir staged and the draft names: the image of
/// the template's container, as Substrate holds it, is that image by its
/// digest.
async fn template_read_back(
    cluster: &Cluster,
    api: &Api,
    trace: &Trace,
    staged: &str,
) -> anyhow::Result<String> {
    let text = cluster.kubectl(&[
        "-n",
        RUNS,
        "get",
        "configmap",
        AGENT,
        "-o",
        "jsonpath={.data.agent\\.yaml}",
    ])?;
    let file = AgentFile::read(&text).map_err(|e| anyhow::anyhow!("the agent's file: {e:?}"))?;
    ensure!(
        file.templates.len() == 1,
        "the agent's file holds {} templates",
        file.templates.len()
    );
    let sent = &file.templates[0];
    let want = tenir_sessions::convert::template(&sent.template)
        .map_err(|e| anyhow::anyhow!("the file's template does not convert: {e}"))?;
    let control = api.control(cluster).await?;
    let held = control.get_template(TEAM, &sent.name).await?;
    let all = control.list_templates(TEAM).await?;
    let differs = tenir_sessions::convert::differs(&want, &held);
    trace.write(
        "substrate/template-sent.txt",
        &format!(
            "The template the agent's file holds, as the driver sends it ({}):\n\n{}\n\nAs Substrate's message:\n{want:#?}\n",
            sent.name,
            serde_saphyr::to_string(&sent.template).unwrap_or_default()
        ),
    );
    trace.write(
        "substrate/template-held.txt",
        &format!(
            "The template as Agent Substrate returns it to the keeper's read:\n{held:#?}\n\nEvery template of {TEAM}: {}\n\nThe driver's comparison of the two: {}\n",
            all.len(),
            differs.as_deref().unwrap_or("the same")
        ),
    );
    trace.say(format!(
        "Substrate holds the template {} whole (kept), and the driver's comparison with what it sent finds {}",
        sent.name,
        differs.as_deref().unwrap_or("no difference")
    ));
    ensure!(
        differs.is_none(),
        "Substrate holds another template than the driver sent: {differs:?}"
    );
    ensure!(all.len() == 1, "Growth has {} templates", all.len());
    // The actor's own image: not only the placement's, which a template
    // that named another image would leave as it is.
    let images: Vec<&str> = held.containers.iter().map(|c| c.image.as_str()).collect();
    let by_digest = |image: &str| {
        image.split_once('@').map(|(name, digest)| {
            let repository = match name.rsplit_once(':') {
                Some((repository, tag)) if !tag.contains('/') => repository,
                _ => name,
            };
            (repository.to_owned(), digest.to_owned())
        })
    };
    trace.say(format!(
        "The template's container runs {}, the staged image is {staged}",
        images.join(", ")
    ));
    ensure!(
        images.len() == 1
            && by_digest(images[0]).is_some()
            && by_digest(images[0]) == by_digest(staged),
        "The template Substrate holds runs {images:?}, not the staged image {staged} by its digest"
    );
    Ok(sent.name.clone())
}

/// After the driver's next passes, the version is still usable: no
/// `VersionUnusable` Event and no second template.
async fn still_usable(
    cluster: &Cluster,
    api: &Api,
    trace: &Trace,
    template: &str,
) -> anyhow::Result<()> {
    // The driver makes a pass every 30 seconds.
    tokio::time::sleep(Duration::from_secs(70)).await;
    let events: Value =
        serde_json::from_str(&cluster.kubectl(&["-n", RUNS, "get", "events", "-o", "json"])?)?;
    let unusable: Vec<String> = events["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["reason"] == "VersionUnusable")
        .map(|e| e["message"].as_str().unwrap_or_default().to_owned())
        .collect();
    let control = api.control(cluster).await?;
    let all: Vec<String> = control
        .list_templates(TEAM)
        .await?
        .iter()
        .filter_map(|t| t.metadata.as_ref().map(|m| m.name.clone()))
        .collect();
    trace.say(format!(
        "two passes of the driver later: VersionUnusable Events {unusable:?}, templates of {TEAM} {all:?}"
    ));
    ensure!(
        unusable.is_empty(),
        "the driver calls the version unusable: {unusable:?}"
    );
    ensure!(all == [template], "the templates of {TEAM} are {all:?}");
    Ok(())
}

/// Each door pod's readouts: `/routes/<version>` and `/loaded` on its
/// status listener, and its Envoy's own view of the driver's replicas and
/// of the access log, read on its admin socket from a container added to
/// the pod for that alone. The leader alone is healthy in every door pod.
async fn door_readouts(
    cluster: &Cluster,
    trace: &Trace,
    client: &str,
    leader: &(String, String),
) -> anyhow::Result<()> {
    let version = cluster.kubectl(&[
        "-n",
        DOOR,
        "get",
        "configmap",
        "door-config",
        "-o",
        "jsonpath={.data.routes-version}",
    ])?;
    let pods = cluster.kubectl(&[
        "-n",
        DOOR,
        "get",
        "pods",
        "-l",
        "app.kubernetes.io/name=door",
        "-o",
        "jsonpath={.items[*].metadata.name}",
    ])?;
    for pod in pods.split_whitespace() {
        let mut readouts = BTreeMap::new();
        for path in [format!("/routes/{}", version.trim()), "/loaded".to_owned()] {
            let got =
                crate::substrate::pod_get(cluster, DOOR, pod, 8090, "door-status", &path).await?;
            readouts.insert(path, format!("{got:?}"));
        }
        let patch = format!(
            r#"{{"spec":{{"ephemeralContainers":[{{"name":"readout","image":"{client}","command":["sleep","7200"],"targetContainerName":"envoy","securityContext":{{"runAsNonRoot":true,"runAsUser":65532,"allowPrivilegeEscalation":false,"capabilities":{{"drop":["ALL"]}},"seccompProfile":{{"type":"RuntimeDefault"}}}},"volumeMounts":[{{"name":"admin","mountPath":"/run/door/admin"}}]}}]}}}}"#
        );
        let has = cluster.kubectl(&[
            "-n",
            DOOR,
            "get",
            "pod",
            pod,
            "-o",
            "jsonpath={.spec.ephemeralContainers[*].name}",
        ])?;
        if !has.contains("readout") {
            cluster.kubectl(&[
                "-n",
                DOOR,
                "patch",
                "pod",
                pod,
                "--subresource=ephemeralcontainers",
                "--type=strategic",
                "-p",
                &patch,
            ])?;
        }
        let mut running = false;
        for _ in 0..60 {
            let state = cluster.kubectl(&[
                "-n",
                DOOR,
                "get",
                "pod",
                pod,
                "-o",
                "jsonpath={.status.ephemeralContainerStatuses[?(@.name==\"readout\")].state.running.startedAt}",
            ])?;
            if !state.trim().is_empty() {
                running = true;
                break;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        ensure!(running, "the readout container in {pod} did not start");
        let admin = |path: &str, filter: Option<&str>| {
            let mut args = vec![
                "-n",
                DOOR,
                "exec",
                pod,
                "-c",
                "readout",
                "--",
                "curl",
                "-sS",
                "--max-time",
                "10",
                "--unix-socket",
                "/run/door/admin/admin.sock",
            ];
            let data;
            if let Some(filter) = filter {
                data = format!("filter={filter}");
                args.extend(["-G", "--data-urlencode", data.as_str()]);
            }
            let url = format!("http://admin{path}");
            args.push(&url);
            cluster.kubectl(&args).unwrap_or_else(|e| format!("{e:#}"))
        };
        let clusters = admin("/clusters", None);
        let stats = admin(
            "/stats",
            Some("access_log|driver_growth|ext_authz|http\\.agents\\."),
        );
        let listeners = admin("/listeners", None);
        trace.write(
            &format!("door/{pod}.txt"),
            &format!(
                "The door pod {pod}.\n\nIts status listener (8090), as the keeper reads it:\n{readouts:#?}\n\nIts Envoy's /clusters:\n{clusters}\n\nIts Envoy's /stats for the driver's cluster, the authorisation filter and the access log (the access log is a gRPC stream to the driver, which keeps no record of its entries; these are Envoy's counts of it):\n{stats}\n\nIts listeners:\n{listeners}\n"
            ),
        );
        let hosts: Vec<&str> = clusters
            .lines()
            .filter(|l| l.starts_with("driver_growth::") && l.contains("::health_flags::"))
            .collect();
        let healthy: Vec<&&str> = hosts.iter().filter(|l| l.ends_with("::healthy")).collect();
        trace.say(format!(
            "door pod {pod}: the driver's replicas as its Envoy sees them: {hosts:?}"
        ));
        ensure!(
            hosts.len() == 2,
            "{pod} holds {} replicas of the driver",
            hosts.len()
        );
        ensure!(
            healthy.len() == 1 && healthy[0].contains(&leader.1),
            "{pod}: the healthy replica is not the leader {} at {}: {hosts:?}",
            leader.0,
            leader.1
        );
        for (path, got) in &readouts {
            ensure!(got.starts_with("Ok((200"), "{pod} {path}: {got}");
        }
    }
    trace.say(format!(
        "every door pod holds the routes of version {} and its last files loaded, and finds the leader {} alone healthy on 9001",
        version.trim(),
        leader.0
    ));
    Ok(())
}

/// A pod in `namespace` with the callers' client and no token, to try the
/// network from there: restricted pod security, and requests small enough
/// for a team's runs namespace's quota.
fn probe_pod<'a>(
    cluster: &'a Cluster,
    namespace: &'static str,
    client: &str,
) -> anyhow::Result<Caller<'a>> {
    const POD: &str = "network-probe";
    let manifest = format!(
        "apiVersion: v1
kind: Pod
metadata: {{ name: {POD}, namespace: {namespace}, labels: {{ app: network-probe }} }}
spec:
  automountServiceAccountToken: false
  terminationGracePeriodSeconds: 1
  securityContext: {{ runAsNonRoot: true, runAsUser: 10001, runAsGroup: 10001, seccompProfile: {{ type: RuntimeDefault }} }}
  containers:
  - name: caller
    image: {client}
    command: [sleep, \"86400\"]
    resources: {{ requests: {{ cpu: 10m, memory: 16Mi }}, limits: {{ memory: 32Mi }} }}
    securityContext: {{ allowPrivilegeEscalation: false, capabilities: {{ drop: [ALL] }} }}
"
    );
    cluster.kubectl_with(&APPLY, Some(manifest.as_bytes()))?;
    cluster.kubectl(&[
        "-n",
        namespace,
        "wait",
        "--for=condition=Ready",
        &format!("pod/{POD}"),
        "--timeout=3m",
    ])?;
    Ok(Caller {
        cluster,
        namespace,
        pod: POD,
    })
}

/// What a try of [`Caller::reach`] came to, in words: only a timeout is a
/// connection a policy dropped; a refused one met a closed port.
fn tried((rc, status): &(i32, String)) -> String {
    match rc {
        0 => format!("reached, HTTP {status}"),
        28 => "timed out after 5 s (dropped)".to_owned(),
        7 => "refused (a closed port, not a policy)".to_owned(),
        other => format!("reached the port, then curl ended with {other} (HTTP {status})"),
    }
}

/// What the cluster's network plugin does with the policies, as tried:
///
/// - from a pod in `tenir-system`, the keeper's namespace, which the door's
///   policy admits to its status port 8090: the positive control, which
///   must reach it;
/// - from caller-a, in `agent-callers`, which the door's policy admits to
///   8443 alone: the door's 8090, the driver's 8080 and its 9001;
/// - from a pod inside `tenir-runs-growth`: the driver's 8080 and 9001,
///   recorded and not asserted.
///
/// A timeout alone counts as blocked. The plugin is taken to enforce when
/// the control reached 8090 and caller-a's try of it timed out; then
/// caller-a's tries of the driver must time out too.
fn network_policies(
    cluster: &Cluster,
    trace: &Trace,
    from: &Caller<'_>,
    leader: &(String, String),
    client: &str,
) -> anyhow::Result<()> {
    let plugins = cluster.kubectl(&[
        "-n",
        "kube-system",
        "get",
        "daemonsets",
        "-o",
        "jsonpath={range .items[*]}{.metadata.name}={.spec.template.spec.containers[*].image}{\"; \"}{end}",
    ])?;
    let host = |ip: &str| {
        if ip.contains(':') {
            format!("[{ip}]")
        } else {
            ip.to_owned()
        }
    };
    let door_ip = cluster.kubectl(&[
        "-n",
        DOOR,
        "get",
        "pods",
        "-l",
        "app.kubernetes.io/name=door",
        "-o",
        "jsonpath={.items[0].status.podIP}",
    ])?;
    let status = format!("http://{}:8090/loaded", host(door_ip.trim()));
    let probes = format!("http://{}:8080/healthz", host(&leader.1));
    let grpc = format!("https://{}:9001/", host(&leader.1));
    let mut lines = vec![format!("network plugin: {plugins}")];

    let keeper_side = probe_pod(cluster, "tenir-system", client)?;
    let control = keeper_side.reach(&status)?;
    lines.push(format!(
        "from a pod in tenir-system, which the door's policy admits to 8090: the door's status port {}",
        tried(&control)
    ));
    let from_callers = from.reach(&status)?;
    let to_probes = from.reach(&probes)?;
    let to_grpc = from.reach(&grpc)?;
    lines.push(format!(
        "from caller-a in {CALLERS}, which the door's policy admits to 8443 alone: the door's status port 8090 {}; the driver's 8080 {}; its 9001 {}",
        tried(&from_callers),
        tried(&to_probes),
        tried(&to_grpc)
    ));
    // The driver's policy selects its pods and admits pods of tenir-door
    // alone, on 9001 (crates/tenir-packs/src/render/session_driver.rs), so
    // a pod of the driver's own namespace is admitted on neither port
    // (a network policy keeps other pods off 8080).
    let inside = match probe_pod(cluster, RUNS, client) {
        Ok(pod) => {
            let line = format!(
                "from a pod inside {RUNS}, which the driver's policy does not admit (it admits tenir-door alone, on 9001): the driver's 8080 {}; its 9001 {}",
                tried(&pod.reach(&probes)?),
                tried(&pod.reach(&grpc)?)
            );
            line
        }
        Err(e) => format!("from a pod inside {RUNS}: no pod could be made there: {e:#}"),
    };
    lines.push(inside);
    let _ = cluster.kubectl(&[
        "delete",
        "pod",
        "network-probe",
        "-n",
        "tenir-system",
        "--wait=false",
        "--ignore-not-found",
    ]);
    let _ = cluster.kubectl(&[
        "delete",
        "pod",
        "network-probe",
        "-n",
        RUNS,
        "--wait=false",
        "--ignore-not-found",
    ]);
    trace.write("network-policies.txt", &(lines.join("\n") + "\n"));
    for line in &lines {
        trace.say(line);
    }

    ensure!(
        control.0 == 0,
        "the positive control: a pod in tenir-system did not reach the door's status port, which the door's policy admits it to: {}",
        tried(&control)
    );
    match from_callers.0 {
        28 => {
            ensure!(
                to_probes.0 == 28 && to_grpc.0 == 28,
                "the plugin enforces policies, and caller-a was not kept off the driver: 8080 {}, 9001 {}",
                tried(&to_probes),
                tried(&to_grpc)
            );
            trace.say(format!(
                "the plugin enforces network policies, as tried: a pod in tenir-system reached the door's status port, and from caller-a in {CALLERS} the same port, the driver's 8080 and its 9001 each timed out"
            ));
        }
        0 => trace.say(format!(
            "the plugin does not enforce network policies here (caller-a in {CALLERS} reached the door's status port), so what they keep out is not asserted on this cluster"
        )),
        _ => anyhow::bail!(
            "caller-a's try of the door's status port neither reached it nor timed out, so whether the plugin enforces is not known: {}",
            tried(&from_callers)
        ),
    }
    Ok(())
}

/// No "forbidden" in the driver's log or in the Events of its namespace.
fn driver_log(cluster: &Cluster, trace: &Trace) -> anyhow::Result<()> {
    let log = cluster.kubectl(&[
        "-n",
        RUNS,
        "logs",
        "-l",
        "app.kubernetes.io/name=session-driver",
        "--all-containers",
        "--prefix",
        "--tail=-1",
    ])?;
    let events = cluster.kubectl(&["-n", RUNS, "get", "events", "-o", "yaml"])?;
    let forbidden: Vec<&str> = log
        .lines()
        .chain(events.lines())
        .filter(|l| l.to_lowercase().contains("forbidden"))
        .collect();
    trace.say(format!(
        "the driver's log: {} lines, of which say \"forbidden\": {forbidden:?}; Events of {RUNS} likewise",
        log.lines().count()
    ));
    ensure!(
        forbidden.is_empty(),
        "\"forbidden\" in the driver's log or Events: {forbidden:?}"
    );
    Ok(())
}

/// B6: the accounts that run Tenir's image outside its namespace name the
/// charter's pull Secret, which ops made in tenir-system alone; what the
/// kubelet said of it.
fn pull_secret(cluster: &Cluster, trace: &Trace, checks: &[String]) -> anyhow::Result<()> {
    let mut said = Vec::new();
    let door_check = checks
        .iter()
        .find(|l| l.starts_with("door/pull-secret "))
        .context("the keeper has no door/pull-secret check")?;
    for (namespace, account) in [(DOOR, "door"), (RUNS, "session-driver")] {
        let named = cluster.kubectl(&[
            "-n",
            namespace,
            "get",
            "serviceaccount",
            account,
            "-o",
            "jsonpath={.imagePullSecrets[*].name}",
        ])?;
        let there = cluster.kubectl(&[
            "-n",
            namespace,
            "get",
            "secret",
            "tenir-registry-pull",
            "--ignore-not-found",
            "-o",
            "name",
        ])?;
        let events = cluster.kubectl(&[
            "-n",
            namespace,
            "get",
            "events",
            "--field-selector",
            "reason=FailedToRetrieveImagePullSecret",
            "-o",
            "jsonpath={range .items[*]}{.involvedObject.name}: {.message}{\"\\n\"}{end}",
        ])?;
        if namespace == DOOR && !named.trim().is_empty() {
            ensure!(
                !door_check.contains("names no pull Secret"),
                "B6: the door's account names {named:?}, and the keeper's check says it names none: {door_check}"
            );
        }
        said.push(format!(
            "{namespace}/{account} names {named:?}; the Secret is {} in {namespace}; the kubelet's FailedToRetrieveImagePullSecret Events: {:?}",
            if there.trim().is_empty() { "not" } else { "" },
            events.lines().collect::<Vec<_>>()
        ));
    }
    said.push(format!("the keeper's check: {door_check}"));
    let text = format!(
        "{}\nThe kind registry needs no sign-in, so the pods pulled without the Secret; no step waited for it in {DOOR} or {RUNS}. Tenir's own image was loaded into the nodes before the build, so the kubelet pulled only the door's Envoy image from the registry.\n",
        said.join("\n")
    );
    trace.write("pull-secret.txt", &text);
    for line in text.lines() {
        trace.say(format!("B6: {line}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use tenir_keeper::agent_trial::{self as trial, Outcome, Size, not_tried};

    fn size(cpu: &str, memory: &str) -> Size {
        Size {
            cpu: tenir_record::values::Quantity::parse(cpu).unwrap(),
            memory: tenir_record::values::Quantity::parse(memory).unwrap(),
        }
    }

    /// The card's trial line as the keeper writes it, for `outcome`, at the
    /// scenario's draft allocation, the declared size the same.
    fn card_of(outcome: Outcome) -> String {
        let trialled = tenir_keeper::draft::Trialled {
            outcome,
            ran: size(DRAFT_CPU, DRAFT_MEMORY),
            declared: size(DRAFT_CPU, DRAFT_MEMORY),
            outside: Vec::new(),
            run: None,
        };
        let team = tenir_record::Name::new(TEAM).unwrap();
        format!(
            "```text\nnotes · proposed\nTrial run:       {}\n```\n",
            trial::card_line(&trialled, &team, "/healthz")
        )
    }

    /// Every forged Job of the guard step differs from the trial's own Job,
    /// as the keeper makes it, in what it names: a forgery that changes
    /// nothing, as one that set a field the Job did not have once did, would
    /// be admitted and read as a hole in the guard.
    #[test]
    fn every_forged_job_differs_from_the_trial_s_own() {
        let notes = tenir_record::values::WorkloadRef::parse(&format!("{TEAM}/{AGENT}")).unwrap();
        let version = tenir_record::Name::new("v4be1a3c5").unwrap();
        let own = serde_json::to_value(trial::job(&trial::TrialJob {
            workload: &notes,
            number: 1,
            tenir_image: "ghcr.io/tenir-dev/tenir:0.8.2",
            version: &version,
            ready: "/healthz",
            per_tenant: false,
        }))
        .unwrap();
        let forged = forged_jobs();
        assert!(forged.len() >= 20, "{}", forged.len());
        for (what, _, forge) in forged {
            let mut job = own.clone();
            forge(&mut job);
            assert_ne!(job, own, "the forgery of {what} changes nothing");
            // Kubernetes' own validation refuses a pod whose containers share
            // a name, before the guard is asked: no forgery does that.
            let pod = &job["spec"]["template"]["spec"];
            let mut names: Vec<&str> = ["initContainers", "containers"]
                .iter()
                .flat_map(|list| pod[*list].as_array().into_iter().flatten())
                .filter_map(|c| c["name"].as_str())
                .collect();
            let all = names.len();
            names.sort_unstable();
            names.dedup();
            assert_eq!(
                names.len(),
                all,
                "the forgery of {what} repeats a container's name"
            );
        }
    }

    /// The scenario judges each not-tried card by the keeper's own words:
    /// for every condition a trial needs, the card the keeper writes passes
    /// the scenario's judge of that condition, and no other's.
    #[test]
    fn the_scenario_judges_each_not_tried_card_in_the_keeper_s_words() {
        let team = tenir_record::Name::new(TEAM).unwrap();
        let reasons = [
            not_tried::NO_PLATFORM.to_owned(),
            not_tried::NO_AGENTS.to_owned(),
            format!(
                "{}: it waits for the door to be installed",
                not_tried::PLATFORM_NOT_BUILT
            ),
            not_tried::team_has_no_agent(&team),
            format!("{}: a change needs ops", not_tried::NOT_ALONE),
            not_tried::NO_DRAFT_ALLOCATION.to_owned(),
            not_tried::NO_REGISTRY.to_owned(),
            format!(
                "{}: places a trial of {TEAM}/notes, whose file in the record is not an agent's",
                not_tried::GATE_REFUSES
            ),
        ];
        for (i, why) in reasons.iter().enumerate() {
            let card = card_of(Outcome::NotTried(why.clone()));
            judge_not_tried(&card, why).unwrap();
            let other = &reasons[(i + 1) % reasons.len()];
            assert!(
                judge_not_tried(&card, other).is_err(),
                "{why} read as {other}"
            );
        }
    }

    /// The scenario judges a tried card and a refusal by what the keeper
    /// writes: the card of a start its Job measured, and the refusal of an
    /// image that did not answer on port 80, crashed or silent.
    #[test]
    fn the_scenario_judges_a_tried_card_and_a_refusal_in_the_keeper_s_words() {
        let card = card_of(Outcome::Passed(trial::Start::Measured(2_140)));
        let line = card.lines().find(|l| l.starts_with("Trial run:")).unwrap();
        judge_tried(line, 2_140).unwrap();
        assert!(judge_tried(line, 3_000).is_err());
        let ran = size(DRAFT_CPU, DRAFT_MEMORY);
        let answer = |status: u16, after_ms: u64, said: &str| trial::Answer {
            // The agent's own answers here are none: the router's alone.
            class: trial::classify(status, said, None, false),
            status,
            after_ms,
            sent_ms: 0,
            said: said.into(),
            door: None,
        };
        let seen = |answers: Vec<trial::Answer>| trial::Seen {
            answers,
            ended: Some(204),
            error: None,
            cut: false,
        };
        let exposed = ["80/tcp".to_owned(), "8080/tcp".to_owned()];
        // What a real Agent Substrate answered for notes-8080: refused, as a
        // session that never came up.
        let failed = seen(vec![
            answer(503, 9_010, "still resuming"),
            answer(
                500,
                31_200,
                "error resuming actor growth/notes-8080--p5a17e4c05a7288ade5f6",
            ),
        ]);
        let trial::Verdict::Refused(why) = trial::judge(&failed, "/healthz", &ran, &ran, &exposed)
        else {
            panic!("not refused: {failed:?}")
        };
        let workload =
            tenir_record::values::WorkloadRef::parse(&format!("{TEAM}/{ELSEWHERE}")).unwrap();
        judge_refusal(&trial::refusal_text(&workload, &why), ELSEWHERE).unwrap();
        // A crash, and a start that never came, tell nothing: no refusal.
        for answers in [
            vec![answer(503, 31_000, "this session has crashed")],
            vec![
                answer(503, 9_000, "still resuming"),
                answer(503, 45_000, "still resuming"),
            ],
        ] {
            let verdict = trial::judge(&seen(answers), "/healthz", &ran, &ran, &exposed);
            assert!(
                matches!(verdict, trial::Verdict::TellsNothing { .. }),
                "{verdict:?}"
            );
        }
    }

    /// The check before the build finds this checkout's image by its
    /// repository, whatever tag or digest a pod names it by, and not the
    /// release's tag, which lies in another repository; a registry's port is
    /// no tag.
    #[test]
    fn an_image_s_repository_drops_its_tag_and_digest_but_not_a_port() {
        let built = "localhost:5001/tenir/tenir@sha256:7b97c618e73110e197c929fde276f715b3be027ccbd27f27dcb32c1bbfd89aed";
        assert_eq!(image_repository(built), "localhost:5001/tenir/tenir");
        assert_eq!(
            image_repository("localhost:5001/tenir/tenir:suite"),
            "localhost:5001/tenir/tenir"
        );
        assert_eq!(
            image_repository("localhost:5001/tenir/tenir:suite@sha256:7b97"),
            "localhost:5001/tenir/tenir"
        );
        assert_eq!(
            image_repository("localhost:5001/tenir/tenir"),
            "localhost:5001/tenir/tenir"
        );
        assert_eq!(
            image_repository("ghcr.io/tenir-dev/tenir:0.8.2"),
            "ghcr.io/tenir-dev/tenir"
        );
        assert_ne!(
            image_repository("ghcr.io/tenir-dev/tenir:0.8.2"),
            image_repository(built)
        );
    }

    /// alice's declaration, as `tenir declare --agent` writes it with what she
    /// adds, reads as a declared agent, and the fixture's charter names the
    /// registry line the scenario points at the cluster's address.
    #[test]
    fn alice_s_declaration_reads_and_the_charter_names_its_registry() {
        let files = common::agent_first_files().unwrap();
        let declared = files.get(DECLARED).cloned().flatten().unwrap();
        let callers: Vec<tenir_record::agent::Caller> = DECLARED_CALLERS
            .iter()
            .map(|c| tenir_record::agent::Caller::parse(c).unwrap())
            .collect();
        let change = tenir_api::actions::agent_declaration(
            "localhost:5001/tenir/samples/notes:suite",
            &tenir_record::Name::new(TEAM).unwrap(),
            &tenir_record::Name::new(AGENT).unwrap(),
            &callers,
        )
        .unwrap();
        let path = format!("workloads/{TEAM}/{AGENT}/workload.yaml");
        let mut text = String::from_utf8(change.files[&path].clone().unwrap()).unwrap();
        text.push_str(std::str::from_utf8(&declared).unwrap());
        let workload: tenir_record::workload::Workload =
            tenir_record::parse::from_yaml(&text).unwrap();
        assert!(workload.workload_type.has_sessions());
        assert_eq!(
            workload.completeness(0),
            tenir_record::workload::Completeness::Declared
        );
        assert!(workload.kept_files().is_empty());
        assert!(workload.serve.unwrap().ready.is_none());
        let charter = String::from_utf8(files["charter/lab.yaml"].clone().unwrap()).unwrap();
        assert!(
            charter.contains(&format!("  wraps: {}/tenir\n", crate::images::registry())),
            "{charter}"
        );
    }

    #[test]
    fn a_releases_image_is_loaded_as_this_machines_platform() {
        let of = |os: &str, arch: &str, digest: &str| serde_json::json!({ "digest": digest, "platform": { "os": os, "architecture": arch } });
        let index = serde_json::json!({ "manifests": [
            of("linux", "amd64", "sha256:a"), of("linux", "arm64", "sha256:b"),
            of("unknown", "unknown", "sha256:c"),
        ] });
        let image = "localhost:5001/tenir/tenir@sha256:index";
        assert_eq!(
            super::one_platform(image, &index, "arm64"),
            "localhost:5001/tenir/tenir@sha256:b"
        );
        // Built here, for this machine alone, and a plain manifest.
        let index = serde_json::json!({ "manifests": [
            of("linux", "amd64", "sha256:a"), of("unknown", "unknown", "sha256:c"),
        ] });
        assert_eq!(super::one_platform(image, &index, "amd64"), image);
        assert_eq!(
            super::one_platform(image, &serde_json::json!({}), "amd64"),
            image
        );
    }
}
