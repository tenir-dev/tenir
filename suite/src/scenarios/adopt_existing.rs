// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Tenir starts on a cluster where upstream's installer has
//! already installed Agent Substrate v1.0.0, which no record knows. Merged
//! pull requests take it over, recorded "found at adoption" and not
//! installed again, install AX next to it, and end in a passing canary.

use std::time::Duration;

use anyhow::{Context, ensure};
use k8s_openapi::api::apps::v1::Deployment;
use tenir_keeper::checks::platform::Probe;
use tenir_keeper::plan::plan;
use tenir_packs::render::{ArgoCd, render};
use tenir_record::changelog::Outcome;
use tenir_record::platform::Platform;

use super::common::{self, lab};
use crate::cluster::Cluster;
use crate::keeper::drive;

/// Agent Substrate as upstream's installer leaves it: the pack's installer
/// Job, applied by hand, outside any record.
async fn install_substrate_by_hand(cluster: &Cluster) -> anyhow::Result<()> {
    let files = common::build_files()?;
    let sources = files
        .iter()
        .filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v)))
        .collect();
    let (mut record, _) = tenir_record::Snapshot::from_files(sources);
    let packs = common::packs()?;
    let planned = plan(&record, &lab(), &packs, &common::inputs()?);
    let substrate = planned
        .components
        .iter()
        .find(|p| p.component.name.as_str() == "agent-substrate")
        .context("Agent Substrate in the plan")?;
    record.platforms.insert(
        lab(),
        Platform {
            kind: tenir_record::platform::PlatformKind::Platform,
            version: tenir_record::Version::V1alpha1,
            cluster: lab(),
            release: env!("CARGO_PKG_VERSION").into(),
            build: None,
            components: vec![substrate.component.clone()],
            workloads: Vec::new(),
        },
    );
    let tree = render(&record, &lab(), &packs, &ArgoCd).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let dir = tempfile::TempDir::new()?;
    for name in ["installer-access.yaml", "install.yaml"] {
        let key = format!("platform/lab/system/agent-substrate/{name}");
        let bytes = tree
            .files
            .iter()
            .find(|(p, _)| p.to_string() == key)
            .map(|(_, b)| b.clone())
            .context(key)?;
        let path = dir.path().join(name);
        std::fs::write(&path, bytes)?;
        cluster.apply(&path)?;
    }
    cluster.kubectl(&[
        "-n",
        "tenir-install",
        "wait",
        "--for=condition=Complete",
        "--timeout=20m",
        "job/agent-substrate-install",
    ])?;
    Ok(())
}

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let reader = cluster.reader().await?;
    if reader
        .get_in::<Deployment>("ate-system", "ate-api-server")
        .await?
        .is_none()
    {
        install_substrate_by_hand(cluster).await?;
        println!("  Agent Substrate installed by hand");
    }
    let (record, inputs) = common::prepare(cluster, true)?;
    // Nothing else that Tenir would find: the published record holds no
    // platform, so Argo CD does not put these back.
    cluster.kubectl(&[
        "delete",
        "namespace",
        "ax-system",
        "tenir-workers",
        "--ignore-not-found",
        "--timeout=10m",
    ])?;
    println!("  no AX and no worker pool on the cluster");

    let reader = cluster.keeper_reader().await?;
    let (keeper, bare, _dir) = common::keeper(cluster, &reader, record, inputs)?;
    let opened = drive(&keeper, cluster, "avery", Duration::from_secs(3600)).await?;
    ensure!(
        opened
            .iter()
            .any(|t| t == "Adopt agent-substrate v1.0.0: found at adoption"),
        "no adoption among {opened:#?}"
    );
    ensure!(
        !opened
            .iter()
            .any(|t| t.starts_with("Install agent-substrate")),
        "Agent Substrate was installed again: {opened:#?}"
    );
    ensure!(
        opened.iter().any(|t| t
            == &format!(
                "Install ax {}: done",
                super::common::packs()
                    .ok()
                    .and_then(|p| p.get("ax").map(|a| a.pin.version().to_owned()))
                    .unwrap_or_default()
            )),
        "AX is not installed: {opened:#?}"
    );
    let record = common::head_record(&bare)?;
    let substrate = record.platforms[&lab()]
        .component("agent-substrate")
        .context("Agent Substrate in platform.yaml")?;
    ensure!(
        substrate.reason == "found at adoption",
        "the reason is {:?}",
        substrate.reason
    );
    let adoption = record
        .changelog
        .iter()
        .find(|((_, id), _)| id.as_str().starts_with("adopt-agent-substrate"))
        .map(|(_, e)| e)
        .context("the adoption's changelog entry")?;
    ensure!(
        adoption.outcome == Some(Outcome::Done),
        "{:?}",
        adoption.outcome
    );
    for check in &adoption.steps[0].checks {
        println!("  adopt/{}: {}", check.name, check.evidence);
    }
    match keeper.checker.probe.canary().await {
        Ok(Ok(evidence)) => println!("  canary-task: {evidence}"),
        Ok(Err(why)) => anyhow::bail!("the canary failed: {why}"),
        Err(e) => anyhow::bail!("the cluster could not be asked: {e}"),
    }
    // Ops approve the adoption and each install step, and nothing else.
    crate::keeper::waited_for_ops(&super::common::a_build_step_for_ops)
}
