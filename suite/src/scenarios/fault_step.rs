// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A pack step whose check fails, from a pack that exists
//! only in the suite. Ops set the keeper up to carry it; Tenir installs it,
//! its check fails, Tenir reverts the step, ops have one decision, and the
//! platform's checks pass again.

use std::time::Duration;

use anyhow::{Context, ensure};
use tenir_keeper::execute::Checker;
use tenir_record::changelog::Outcome;
use tenir_record::platform::Phase;

use super::common::{self, lab};
use super::task::{Setup, echo};
use crate::cluster::Cluster;

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let mut setup = Setup::start(cluster).await?;
    let echo = echo()?;
    setup.kept(&[("echo", &echo)]).await?;

    crate::packs::add("suite-fault")?;
    setup.keeper.packs = common::packs()?;
    setup.keeper.inputs.also = vec!["suite-fault".into()];
    println!("  ops set the keeper up to carry the suite-fault pack");

    // The fault step's check never passes, so each look after the first
    // only waits: three looks, not the thirty that give the build's
    // components time to start. The platform is up, so nothing else the
    // keeper checks meanwhile needs more.
    let attempts = setup.keeper.checker.attempts;
    setup.keeper.checker.attempts = 3;
    let undone = |setup: &Setup<'_>| -> anyhow::Result<bool> {
        Ok(setup.head()?.changelog.iter().any(|((c, id), e)| {
            c == &lab()
                && id.as_str().starts_with("install-suite-fault-")
                && e.outcome == Some(Outcome::Undone)
        }))
    };
    setup
        .until(
            "the revert of the suite-fault step",
            Duration::from_secs(1800),
            |_| undone(&setup),
        )
        .await?;
    setup.keeper.checker.attempts = attempts;
    let record = setup.head()?;
    let (id, entry) = record
        .changelog
        .iter()
        .find(|((_, id), _)| id.as_str().starts_with("install-suite-fault-"))
        .context("the install's entry")?;
    println!("  {}: {:?}", id.1, entry.outcome);
    for step in &entry.steps {
        println!("    {}: {}", step.id, step.summary);
        for check in &step.checks {
            println!("      {}: {}", check.name, check.evidence);
        }
    }
    let platform = &record.platforms[&lab()];
    ensure!(
        platform.component("suite-fault").is_none(),
        "suite-fault is still on the platform"
    );
    let decisions: Vec<_> = record
        .decisions
        .values()
        .filter(|d| d.cause.starts_with("check/suite-fault/") && d.is_open())
        .collect();
    ensure!(
        decisions.len() == 1,
        "{} decisions for ops",
        decisions.len()
    );
    println!(
        "  a decision for {}: {}",
        decisions[0].owner, decisions[0].question
    );

    // The step's ConfigMap goes once the engine applies the revert.
    crate::cluster::wait_until(
        "the step's ConfigMap to go",
        Duration::from_secs(600),
        || async {
            setup.tick().await?;
            let found = cluster.kubectl(&[
                "-n",
                "tenir-system",
                "get",
                "configmap",
                "suite-fault",
                "--ignore-not-found",
                "-o",
                "name",
            ])?;
            Ok(if found.trim().is_empty() {
                Ok(())
            } else {
                Err(found)
            })
        },
    )
    .await?;
    println!("  the step's ConfigMap is gone");

    // Every component's checks pass again.
    let packs = common::packs()?;
    for component in &platform.components {
        let pack = packs
            .get(component.pack.as_str())
            .with_context(|| format!("the {} pack", component.pack))?;
        let steps = tenir_keeper::execute::phase_steps(pack, Phase::Install, "");
        let Some(last) = steps.last() else {
            continue;
        };
        let checks = setup
            .keeper
            .checker
            .check(&lab(), component, pack, last)
            .await;
        for check in &checks {
            println!(
                "  {}: {} {:?}: {}",
                component.name, check.name, check.result, check.evidence
            );
        }
        ensure!(
            checks
                .iter()
                .all(|c| c.result == tenir_record::changelog::CheckResult::Passed),
            "{}'s checks do not pass",
            component.name
        );
    }
    // Ops approve the build's steps and the first placement, which brings
    // growth's team; the suite pack's install step and its undo, which removes it, are ops'; the decision is Tenir's alone.
    crate::keeper::waited_for_ops(&|title| {
        super::common::a_build_step_for_ops(title) || title == "Place growth/echo on lab"
    })
}
