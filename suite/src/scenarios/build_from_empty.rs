// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! From an approved charter and one accepted workload, with Tenir
//! installed, two merged pull requests build the platform (Argo CD, Agent
//! Substrate, the worker pool and AX): the first build, which ops approve
//! once, and its end. It ends in a passing canary task, with every step's
//! evidence in the build's one changelog entry. Afterwards every platform
//! check passes, and deleting AX's server fails the check that looks at it,
//! until Argo CD puts it back.

use std::time::Duration;

use anyhow::{Context, bail, ensure};
use tenir_packs::render::checks;
use tenir_record::changelog::{CheckResult, Outcome, StepResult};

use super::NOT_BUILT;
use super::common::{self, BUILD, lab};
use crate::cluster::{Cluster, wait_until};
use crate::keeper::drive;

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let (record, inputs) = common::prepare(cluster, true).context(NOT_BUILT)?;
    let reader = cluster.keeper_reader().await?;
    let (keeper, bare, _dir) = common::keeper(cluster, &reader, record, inputs)?;
    let opened = drive(&keeper, cluster, "avery", Duration::from_secs(3600))
        .await
        .context(NOT_BUILT)?;
    println!("  {} pull requests", opened.len());

    let built = common::head_record(&bare)?;
    for (id, decision) in &built.decisions {
        println!("  decision {id}: {}", decision.question);
    }
    let platform = &built.platforms[&lab()];
    ensure!(platform.build.is_none(), "the build is still under way");
    for name in BUILD {
        let component = platform
            .component(name)
            .with_context(|| format!("{name} is not in platform.yaml"))?;
        ensure!(component.change.is_none(), "{name} is still under change");
    }
    let packs = common::packs()?;
    let steps: usize = BUILD
        .iter()
        .filter_map(|name| platform.component(name))
        .filter_map(|c| packs.get(c.pack.as_str()))
        .map(|pack| pack.steps.install.len())
        .sum();
    let title = format!(
        "Build the platform on lab: {steps} steps of {} components",
        BUILD.len()
    );
    ensure!(
        opened == [title.as_str(), "Build the platform on lab: done"],
        "{opened:#?}"
    );
    // One changelog entry: the build, every step passed with its evidence,
    // Argo CD's application first.
    let entries: Vec<_> = built
        .changelog
        .iter()
        .filter(|((c, _), _)| c == &lab())
        .collect();
    ensure!(entries.len() == 1, "{} changelog entries", entries.len());
    let ((_, id), entry) = entries[0];
    ensure!(id.as_str().starts_with("build-lab-"), "{id}");
    ensure!(
        entry.outcome == Some(Outcome::Done),
        "{id}: {:?}",
        entry.outcome
    );
    ensure!(entry.steps.len() == steps, "{} steps", entry.steps.len());
    for step in &entry.steps {
        ensure!(
            step.result == Some(StepResult::Passed)
                && step.checks.first().is_some_and(|c| c.name == "applied"),
            "{id}/{}: {:?} with {} checks",
            step.id,
            step.result,
            step.checks.len()
        );
        println!("  {id}/{}: passed", step.id);
        for check in &step.checks {
            println!("    {}: {}", check.name, check.evidence);
        }
    }

    // Every platform check, the canary task among them.
    let row = keeper.checker.platform(&built, &lab(), &packs).await;
    for check in &row {
        println!("  {}: {:?}: {}", check.name, check.result, check.evidence);
    }
    let failing: Vec<&str> = row
        .iter()
        .filter(|c| c.result != CheckResult::Passed)
        .map(|c| c.name.as_str())
        .collect();
    ensure!(failing.is_empty(), "failing platform checks: {failing:?}");
    ensure!(
        row.iter().any(|c| c.name == "canary-task"),
        "no canary task"
    );

    // Deleting AX's server fails the check that looks at it.
    let ax = platform.component("ax").context("ax")?;
    let server = checks(&lab(), ax, packs.get("ax").context("the ax pack")?)
        .map_err(|e| anyhow::anyhow!("{e:?}"))?
        .into_iter()
        .find(|c| c.id.as_str() == "server")
        .context("the ax pack's server check")?;
    cluster.kubectl(&[
        "-n",
        "ax-system",
        "delete",
        "deployment",
        "ax-server",
        "--wait=false",
    ])?;
    let gone = keeper.checker.look(&server).await;
    println!(
        "  after the deletion, ax/server: {:?}: {}",
        gone.result, gone.evidence
    );
    if gone.result != CheckResult::Failed {
        bail!(
            "ax/server did not fail after the deletion: {}",
            gone.evidence
        );
    }
    let back = wait_until(
        "Argo CD puts AX's server back",
        Duration::from_secs(600),
        || async {
            let found = keeper.checker.look(&server).await;
            Ok(if found.result == CheckResult::Passed {
                Ok(found)
            } else {
                Err(found.evidence)
            })
        },
    )
    .await?;
    println!("  ax/server: {:?}: {}", back.result, back.evidence);
    // Ops approve the build and nothing else.
    crate::keeper::waited_for_ops(&super::common::a_build_step_for_ops)
}
