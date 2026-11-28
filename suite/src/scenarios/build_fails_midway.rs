// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A first build that fails midway. With the suite's pack whose check never
//! passes among the components, the build's step of that pack fails after
//! Agent Substrate's have passed. Tenir checks no later step, and undoes the
//! build whole in one pull request with one decision for ops: every
//! component the build added comes out, Argo CD stays as `tenir install`
//! applied it, and Argo CD prunes the rest.

use std::time::Duration;

use anyhow::{Context, bail, ensure};
use tenir_keeper::Status;
use tenir_record::changelog::{Outcome, StepResult};

use super::common::{self, lab};
use crate::cluster::{Cluster, wait_until};

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    crate::packs::add("suite-fault")?;
    let (record, mut inputs) = common::prepare(cluster, true)?;
    inputs.also = vec!["suite-fault".into()];
    println!("  ops set the keeper up to carry the suite-fault pack");
    let reader = cluster.keeper_reader().await?;
    let (mut keeper, bare, _dir) = common::keeper(cluster, &reader, record, inputs)?;
    keeper.packs = common::packs()?;

    // The keeper builds, the fault step fails, and the undo merges; the
    // decision then holds the next build back.
    let undone = |record: &tenir_record::Snapshot| {
        record.changelog.iter().any(|((c, id), e)| {
            c == &lab()
                && id.as_str().starts_with("build-lab-")
                && e.outcome == Some(Outcome::Undone)
        })
    };
    let started = std::time::Instant::now();
    loop {
        if undone(&common::head_record(&bare)?) {
            break;
        }
        let (status, pause) = crate::keeper::tick_once(&keeper, cluster, "avery").await?;
        if let Status::Failed { error } = &status {
            println!("  {error}");
        }
        if started.elapsed() > Duration::from_secs(3600) {
            bail!("the build was not undone within an hour; last: {status:?}");
        }
        if pause {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }

    let record = common::head_record(&bare)?;
    let platform = &record.platforms[&lab()];
    ensure!(platform.build.is_none(), "the build is still under way");
    let names: Vec<&str> = platform
        .components
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    ensure!(names == ["argo-cd"], "Argo CD alone stays: {names:?}");
    let (id, entry) = record
        .changelog
        .iter()
        .find(|((c, id), _)| c == &lab() && id.as_str().starts_with("build-lab-"))
        .context("the build's entry")?;
    ensure!(
        entry.outcome == Some(Outcome::Undone),
        "{:?}",
        entry.outcome
    );
    let failed = entry
        .steps
        .iter()
        .position(|s| s.id.as_str() == "suite-fault-fault")
        .context("the fault step in the build")?;
    for (k, step) in entry.steps.iter().enumerate() {
        println!("    {}: {:?}", step.id, step.result);
        for check in &step.checks {
            println!("      {}: {}", check.name, check.evidence);
        }
        let want = match k.cmp(&failed) {
            std::cmp::Ordering::Less => StepResult::Passed,
            std::cmp::Ordering::Equal => StepResult::Failed,
            std::cmp::Ordering::Greater => StepResult::Undone,
        };
        ensure!(step.result == Some(want), "{}: {:?}", step.id, step.result);
        // Nothing after the failed step was checked.
        if k > failed {
            ensure!(step.checks.is_empty(), "{} was checked", step.id);
        }
    }
    ensure!(failed > 0, "the fault step is the build's first");
    let decisions: Vec<_> = record.decisions.values().filter(|d| d.is_open()).collect();
    ensure!(decisions.len() == 1, "{} decisions", decisions.len());
    ensure!(
        decisions[0].cause.starts_with("check/suite-fault/"),
        "{}",
        decisions[0].cause
    );
    println!(
        "  {}: a decision for {}: {}",
        id.1, decisions[0].owner, decisions[0].question
    );

    // Argo CD prunes what the build applied of the other components.
    wait_until(
        "Argo CD to prune AX and the worker pool",
        Duration::from_secs(900),
        || async {
            let left = cluster.kubectl(&[
                "get",
                "namespace",
                "ax-system",
                "tenir-workers",
                "--ignore-not-found",
                "-o",
                "name",
            ])?;
            Ok(if left.trim().is_empty() {
                Ok(())
            } else {
                Err(left)
            })
        },
    )
    .await?;
    println!("  AX and the worker pool are pruned; Argo CD stays");
    let argo = cluster.kubectl(&[
        "-n",
        "argocd",
        "get",
        "deployment",
        "argocd-server",
        "-o",
        "name",
    ])?;
    ensure!(!argo.trim().is_empty(), "Argo CD's server is gone");

    // Ops approve the build and its undo, and nothing else.
    crate::keeper::waited_for_ops(&common::a_build_step_for_ops)
}
