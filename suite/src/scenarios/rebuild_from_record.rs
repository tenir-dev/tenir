// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The record rebuilds the platform without Tenir. Once
//! echo is kept, the commands of `platform/lab/REBUILD.md` run in order,
//! from a checkout of the record, on an empty cluster that Agent
//! Substrate's own script makes. The rebuilt platform passes the canary and
//! a run started by hand. The suite's own node stops meanwhile, to leave the
//! machine room for the second cluster, and starts again at the end.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use serde_json::Value;
use tempfile::TempDir;
use tenir_keeper::checks::platform::Probe;
use tenir_keeper::checks::probe::{Canary, KubeProbe};

use super::task::{Setup, echo, run};
use crate::cluster::Cluster;
use crate::keeper::SuiteProbe;

const REBUILT: &str = "tenir-rebuild";

/// The commands of REBUILD.md's Build and Workloads, in order, with a line
/// that ends in `\` joined to the next. The credentials the record does not
/// hold are ops' to fill in, and stay out.
pub fn commands(rebuild: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut inside = false;
    let mut runs = false;
    let mut pending = String::new();
    for line in rebuild.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            runs = heading == "Build" || heading == "Workloads";
            continue;
        }
        match line.trim() {
            "```sh" => inside = true,
            "```" => inside = false,
            command if inside && runs && !command.is_empty() && !command.starts_with('#') => {
                match command.strip_suffix('\\') {
                    Some(start) => {
                        pending.push_str(start.trim_end());
                        pending.push(' ');
                    }
                    None => {
                        pending.push_str(command);
                        out.push(std::mem::take(&mut pending));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn sh(dir: &Path, command: &str, env: &[(&str, String)]) -> anyhow::Result<String> {
    let out = Command::new("bash")
        .args(["-euo", "pipefail", "-c", command])
        .current_dir(dir)
        .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
        .output()
        .with_context(|| command.to_owned())?;
    if !out.status.success() {
        bail!(
            "{command}: {}{}",
            String::from_utf8_lossy(&out.stdout).trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

pub async fn run_scenario(cluster: &Cluster) -> anyhow::Result<()> {
    let mut setup = Setup::start(cluster).await?;
    let echo = echo()?;
    setup.kept(&[("echo", &echo)]).await?;
    let checkout = TempDir::new()?;
    run(
        "git",
        &[
            "clone",
            "-q",
            &setup.bare.display().to_string(),
            &checkout.path().display().to_string(),
        ],
    )?;
    let rebuild = std::fs::read_to_string(checkout.path().join("platform/lab/REBUILD.md"))?;
    let steps = commands(&rebuild);
    ensure!(!steps.is_empty(), "REBUILD.md holds no commands");
    println!("  REBUILD.md holds {} commands", steps.len());

    let node = format!(
        "{}-control-plane",
        cluster.context.trim_start_matches("kind-")
    );
    run("docker", &["stop", &node])?;
    println!("  the suite's node {node} stops meanwhile");
    let outcome = rebuild_and_check(cluster, checkout.path(), &steps).await;
    let _ = run(
        "kind",
        &[
            "delete",
            "cluster",
            "--name",
            REBUILT,
            "--kubeconfig",
            &rebuilt_kubeconfig(cluster),
        ],
    );
    run("docker", &["start", &node])?;
    crate::cluster::wait_until("the suite's node", Duration::from_secs(600), || async {
        Ok(match cluster.kubectl(&["get", "--raw", "/readyz"]) {
            Ok(_) => Ok(()),
            Err(e) => Err(e.to_string()),
        })
    })
    .await?;
    println!("  the suite's node is back");
    outcome?;
    // Ops approve the build's steps and echo's placement, which brings
    // growth's team; the rebuild is the guide's commands, not the keeper's.
    crate::keeper::waited_for_ops(&|title| {
        super::common::a_build_step_for_ops(title) || title == "Place growth/echo on lab"
    })
}

fn rebuilt_kubeconfig(cluster: &Cluster) -> String {
    cluster
        .work
        .join("rebuild-kubeconfig")
        .display()
        .to_string()
}

/// What the rebuilt cluster looks like when a step fails: the pods that
/// are not ready, the installer's log and the latest events.
fn diagnose(rebuilt: &Cluster) {
    for args in [
        vec!["get", "pods", "-A", "-o", "wide"],
        vec![
            "-n",
            "tenir-install",
            "logs",
            "job/agent-substrate-install",
            "--tail=40",
        ],
        vec!["get", "events", "-A", "--sort-by=.lastTimestamp"],
    ] {
        match rebuilt.kubectl(&args) {
            Ok(out) => {
                let lines: Vec<&str> = out
                    .lines()
                    .filter(|l| !l.contains(" Running ") && !l.contains(" Completed "))
                    .collect();
                let tail = &lines[lines.len().saturating_sub(40)..];
                println!("  kubectl {}:\n    {}", args.join(" "), tail.join("\n    "));
            }
            Err(e) => println!("  kubectl {}: {e}", args.join(" ")),
        }
    }
}

async fn rebuild_and_check(
    suite: &Cluster,
    checkout: &Path,
    steps: &[String],
) -> anyhow::Result<()> {
    let kubeconfig = rebuilt_kubeconfig(suite);
    let pack =
        std::fs::read_to_string(super::task::root().join("packs/agent-substrate/pack.yaml"))?;
    let release = pack
        .lines()
        .find_map(|l| l.strip_prefix("  release: "))
        .context("the agent-substrate pack names no release")?
        .trim()
        .to_owned();
    let substrate = suite.work.join(format!("substrate-{release}"));
    sh(
        &substrate,
        "hack/create-kind-cluster.sh",
        &[
            ("KIND_CLUSTER_NAME", REBUILT.to_owned()),
            ("KUBECONFIG", kubeconfig.clone()),
        ],
    )?;
    let rebuilt = Cluster {
        work: suite.work.clone(),
        kubeconfig: kubeconfig.clone().into(),
        context: format!("kind-{REBUILT}"),
    };
    println!("  an empty cluster: {}", rebuilt.context);

    // REBUILD.md's commands, with kubectl and AX's CLI pointed at it.
    let ax_home = TempDir::new()?;
    let mut ax: Option<crate::cluster::PortForward> = None;
    for step in steps {
        if step.starts_with("ax ") && ax.is_none() {
            ax = Some(rebuilt.port_forward("ax-system", "svc/ax-server", 8080)?);
        }
        let mut env = vec![
            ("KUBECONFIG", kubeconfig.clone()),
            ("AX_HOME", ax_home.path().display().to_string()),
        ];
        if let Some(forward) = &ax {
            env.push(("AX_SERVER", format!("http://127.0.0.1:{}", forward.port)));
        }
        println!("  $ {step}");
        let command = format!(
            "kubectl config use-context {} >/dev/null && {step}",
            rebuilt.context
        );
        if let Err(e) = sh(checkout, &command, &env) {
            diagnose(&rebuilt);
            return Err(e);
        }
    }

    // The canary, through the rebuilt AX.
    let reader = rebuilt.reader().await?;
    let probe = SuiteProbe {
        kube: KubeProbe {
            reader: reader.clone(),
            canary: Canary::new(String::new()),
        },
        cluster: &rebuilt,
    };
    match probe.canary().await {
        Ok(Ok(evidence)) => println!("  canary-task: {evidence}"),
        Ok(Err(why)) => bail!("the canary failed on the rebuilt platform: {why}"),
        Err(e) => bail!("the rebuilt cluster could not be asked: {e}"),
    }

    // A run started by hand, as the uninstall guide says.
    rebuilt.kubectl(&[
        "-n",
        "tenir-runs-growth",
        "create",
        "job",
        "echo-by-hand",
        "--from=cronjob/echo",
    ])?;
    let result = crate::cluster::wait_until(
        "the run started by hand",
        Duration::from_secs(600),
        || async {
            let job: Value = serde_json::from_str(&rebuilt.kubectl(&[
                "-n",
                "tenir-runs-growth",
                "get",
                "job",
                "echo-by-hand",
                "-o",
                "json",
            ])?)?;
            let result = job["metadata"]["annotations"]["tenir.dev/result"]
                .as_str()
                .map(str::to_owned);
            Ok(match (job["status"]["succeeded"].as_u64(), result) {
                (Some(n), Some(result)) if n > 0 => Ok(result),
                _ => Err(format!("{}", job["status"])),
            })
        },
    )
    .await?;
    let result: Value = serde_json::from_str(&result)?;
    println!(
        "  echo-by-hand: exit {}, ran {} s",
        result["exitCode"], result["ranForSeconds"]
    );
    ensure!(result["exitCode"] == 0, "the run by hand: {result}");
    Ok(())
}
