// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Agent Substrate's upgrade on the suite cluster, in upstream's
//! order. Upstream has no release after v1.0.0 yet, so the record says the
//! cluster is at v0.9.0, as it would before a release that moves it, and the
//! keeper moves it to the v1.0.0 it carries. Every step's Job runs, the
//! pools roll and the database is backed up first, but no version really
//! changes. A new install's Job has tries, which an upgrade drops, so the
//! Job does change, and the scenario sees that it ran after the backup.

use std::time::Duration;

use anyhow::{Context, ensure};
use tenir_record::changelog::Outcome;

use super::common::lab;
use super::task::{Setup, echo};
use crate::cluster::Cluster;

const OLDER: &str = "v0.9.0";
const STEPS: &[&str] = &[
    "certificates",
    "node-agent",
    "pause",
    "worker-pools",
    "backup",
    "api-server",
    "controller",
    "network",
    "sandbox-config",
    "rest",
    "installer",
];

/// When the install's Job was made: a changed Job is made again.
const INSTALL_JOB: &[&str] = &[
    "-n",
    "tenir-install",
    "get",
    "job",
    "agent-substrate-install",
    "-o",
    "jsonpath={.metadata.creationTimestamp}",
];

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let mut setup = Setup::start(cluster).await?;
    let echo = echo()?;
    setup.kept(&[("echo", &echo)]).await?;
    setup.check_runs();

    let path = "platform/lab/platform.yaml";
    let text = String::from_utf8(setup.head()?.files[path].clone())?;
    let entry = text
        .find("name: agent-substrate\n")
        .context("Agent Substrate's entry")?;
    let version = "version: v1.0.0";
    let at = entry + text[entry..].find(version).context("its version")?;
    let older = format!(
        "{}version: {OLDER}{}",
        &text[..at],
        &text[at + version.len()..]
    );
    crate::record::commit(
        &setup.bare,
        &[(path.to_owned(), Some(older.into_bytes()))].into(),
        "Agent Substrate is at an older release",
    )?;
    println!("  the record says Agent Substrate is at {OLDER}");
    let installed = cluster.kubectl(INSTALL_JOB)?;

    let opened =
        crate::keeper::drive(&setup.keeper, cluster, "avery", Duration::from_secs(5400)).await?;
    let steps: Vec<&str> = opened
        .iter()
        .filter(|t| t.contains("agent-substrate"))
        .filter_map(|t| t.rsplit(": the ").next())
        .filter_map(|t| t.strip_suffix(" step"))
        .collect();
    ensure!(steps == STEPS, "the steps: {opened:#?}");
    println!("  the steps, in upstream's order: {}", steps.join(", "));

    let record = setup.head()?;
    let substrate = record.platforms[&lab()]
        .component("agent-substrate")
        .context("Agent Substrate")?;
    ensure!(
        substrate.version == "v1.0.0" && substrate.change.is_none(),
        "Agent Substrate ends at v1.0.0: {substrate:?}"
    );
    let upgrade = record
        .changelog
        .iter()
        .find(|((c, id), _)| c == &lab() && id.as_str().starts_with("upgrade-agent-substrate"))
        .map(|(_, e)| e)
        .context("the upgrade's changelog entry")?;
    ensure!(
        upgrade.outcome == Some(Outcome::Done),
        "the upgrade is done: {:?}",
        upgrade.outcome
    );
    let checks: Vec<&str> = upgrade
        .steps
        .iter()
        .flat_map(|s| s.checks.iter().map(|c| c.name.as_str()))
        .collect();
    for check in [
        "pause-runs",
        "roll-pools",
        "workers-rolled",
        "backup-database",
        "backup-done",
    ] {
        ensure!(
            checks.contains(&check),
            "{check} is in the evidence: {checks:?}"
        );
    }
    // Times as Kubernetes writes them compare as text.
    let backup = cluster.kubectl(&[
        "-n",
        "ate-system",
        "get",
        "pvc",
        "agent-substrate-backup",
        "-o",
        "jsonpath={.metadata.creationTimestamp}",
    ])?;
    println!("  the database's backup stays in ate-system/agent-substrate-backup");
    let again = cluster.kubectl(INSTALL_JOB)?;
    ensure!(
        again != installed && again.trim() > backup.trim(),
        "the install's Job ran again, after the backup step of {backup}: made at {installed}, then at {again}"
    );
    println!("  the install's Job ran again only after the backup: {again}");

    let run = setup.run_once("echo").await?;
    ensure!(
        run["result"]["exitCode"] == 0,
        "echo still runs after the upgrade: {run}"
    );
    println!("  echo still runs: exit 0");
    println!("  no version really changed: upstream has no release after v1.0.0 yet");
    // Ops approve the build's steps, echo's placement, which brings
    // growth's team, and every step of Agent Substrate's move, each
    // platform-upgrade, its end too.
    crate::keeper::waited_for_ops(&|title| {
        super::common::a_build_step_for_ops(title)
            || title == "Place growth/echo on lab"
            || title.starts_with("Move agent-substrate ")
    })
}
