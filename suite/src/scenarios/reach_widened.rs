// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A host outside a workload's reach, which ops then let it reach. nosy's
//! run is refused example.com, and ops get their decision, as in
//! conflict-reach. Ops add the host to growth's reach and growth names it in
//! nosy's, a new version that Tenir places. The next run is not refused, so
//! the question no longer stands: Tenir withdraws the decision in a change
//! of its own, saying why, and asks nothing more.

use std::time::{Duration, Instant};

use anyhow::{Context, ensure};

use super::conflict_reach::{nosy, placed_with_host, with_growth_host, with_nosy_host};
use super::task::Setup;
use crate::cluster::Cluster;

/// One cause for nosy's reach, whichever host a run is refused.
const CAUSE: &str = "reach/growth/nosy";

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let mut setup = Setup::start(cluster).await?;
    let nosy = nosy()?;
    setup.accepted(&[("nosy", &nosy)]).await?;
    setup.check_runs();
    setup.placed("nosy").await?;

    let first = setup.run_once("nosy").await?;
    ensure!(first["result"]["exitCode"] == 1, "the first run: {first}");
    setup
        .until(
            "ops' decision about nosy's reach",
            Duration::from_secs(900),
            |_| Ok(!setup.open_decisions(CAUSE)?.is_empty()),
        )
        .await?;
    let record = setup.head()?;
    let (id, _) = record
        .decisions
        .iter()
        .find(|(_, d)| d.cause == CAUSE && d.is_open())
        .context("ops' decision about nosy's reach")?;
    let id = id.clone();
    println!("  ops' decision: {id}");

    // Ops add the host, and growth names it, each while Tenir has nothing
    // under way.
    let charter = "charter/lab.yaml";
    setup.until_idle().await?;
    let text = text_of(&setup.head()?, charter)?;
    setup
        .as_person(
            "avery",
            "growth-reaches-example-com",
            charter,
            with_growth_host(&text)?,
        )
        .await?;
    let workload = "workloads/growth/nosy/workload.yaml";
    setup.until_idle().await?;
    let text = text_of(&setup.head()?, workload)?;
    setup
        .as_alice("nosy-reaches-example-com", workload, with_nosy_host(&text)?)
        .await?;
    setup
        .until(
            "nosy placed with example.com in its reach",
            Duration::from_secs(1200),
            |_| Ok(placed_with_host(&setup.head()?)),
        )
        .await?;
    ensure!(
        setup.head()?.decisions[&id].is_open(),
        "the decision stays open until a run is not refused"
    );

    // A run that is not refused, and then the withdrawal.
    let started = Instant::now();
    loop {
        let run = setup.run_once("nosy").await?;
        println!(
            "  {}: exit {}",
            run["job"].as_str().unwrap_or_default(),
            run["result"]["exitCode"]
        );
        if run["result"]["exitCode"] == 0 {
            break;
        }
        ensure!(
            started.elapsed() < Duration::from_secs(1200),
            "no run of nosy kept its promise within 20 minutes of its placement"
        );
        tokio::time::sleep(Duration::from_secs(20)).await;
    }
    setup
        .until(
            "Tenir withdraws ops' decision",
            Duration::from_secs(600),
            |_| Ok(setup.head()?.decisions[&id].withdrawn.is_some()),
        )
        .await?;
    let decision = setup.head()?.decisions[&id].clone();
    let withdrawn = decision.withdrawn.context("the withdrawal")?;
    println!("  Tenir withdrew {id}: {}", withdrawn.why);
    ensure!(decision.answer.is_none(), "nobody answered it");
    ensure!(
        withdrawn
            .why
            .ends_with("of growth/nosy was not refused a host."),
        "why: {}",
        withdrawn.why
    );

    // Nothing is asked again.
    for _ in 0..6 {
        setup.tick().await?;
    }
    ensure!(
        setup.open_decisions(CAUSE)?.is_empty(),
        "a decision about nosy's reach opened again"
    );
    Ok(())
}

/// A file of the record, as text.
fn text_of(record: &tenir_record::Snapshot, path: &str) -> anyhow::Result<String> {
    let bytes = record
        .files
        .get(path)
        .with_context(|| format!("the record has no {path}"))?;
    Ok(String::from_utf8_lossy(bytes).into_owned())
}
