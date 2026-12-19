// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A new image version whose scenarios fail. The team
//! accepts a version of echo whose output no longer matches its scenario.
//! Tenir proves it beside the running version; its scenarios fail, the old
//! version keeps running, and the team has one decision.

use std::time::Duration;

use anyhow::{Context, ensure};
use serde_json::Value;
use tenir_githost::{Gate, GitHost, NewChange};

use super::common::lab;
use super::task::{Setup, echo, image_from, tenir};
use crate::cluster::Cluster;

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let mut setup = Setup::start(cluster).await?;
    let echo = echo()?;
    setup.kept(&[("echo", &echo)]).await?;
    let running = |setup: &Setup<'_>| -> anyhow::Result<tenir_record::platform::Placed> {
        setup.head()?.platforms[&lab()]
            .workloads
            .iter()
            .find(|p| p.workload.to_string() == "growth/echo")
            .cloned()
            .context("growth/echo is not placed")
    };
    let old = running(&setup)?.image;
    println!("  growth/echo runs {old}");

    // A version whose output no longer matches "^The goal was: …$".
    let broken = image_from(
        "echo-broken",
        &echo,
        "RUN sed -i 's/The goal was/The aim was/' /usr/local/bin/agent",
    )?;
    println!("  the new version: {broken}");
    let path = "workloads/growth/echo/workload.yaml";
    let file = String::from_utf8(
        setup
            .head()?
            .files
            .get(path)
            .context("echo's workload file")?
            .clone(),
    )?;
    ensure!(file.contains(&echo), "echo's file names another image");
    let host = &setup.keeper.host;
    let change = host.open_change_as(
        NewChange {
            branch: "update/growth/echo".into(),
            title: "Update growth/echo".into(),
            body: "A new version of echo.".into(),
            files: [(
                path.to_owned(),
                Some(file.replace(&echo, &broken).into_bytes()),
            )]
            .into(),
        },
        "alice",
    )?;
    let status = host.change(&change).await?;
    if status.gate == Gate::Pending {
        host.approve(&change, "avery")?;
    }
    let status = host.change(&change).await?;
    ensure!(
        status.gate == Gate::Passed,
        "alice's new version: {:?}",
        status.gate
    );
    host.merge(&change).await?;
    crate::record::publish(&setup.bare, cluster)?;
    println!("  alice's new version merged as #{}", change.number);

    // Tenir proves it beside the running version, and its scenarios fail.
    let decided = |setup: &Setup<'_>| -> anyhow::Result<Vec<tenir_record::decision::Decision>> {
        Ok(setup
            .head()?
            .decisions
            .into_values()
            .filter(|d| d.cause.starts_with("version/growth/echo/") && d.is_open())
            .collect())
    };
    setup
        .until(
            "the decision about echo's new version",
            Duration::from_secs(1800),
            |_| Ok(!decided(&setup)?.is_empty()),
        )
        .await?;
    for _ in 0..6 {
        setup.tick().await?;
    }
    let decisions = decided(&setup)?;
    ensure!(decisions.len() == 1, "{} decisions", decisions.len());
    let decision = &decisions[0];
    println!("  a decision for {}: {}", decision.owner, decision.question);
    for option in &decision.options {
        println!("    {}: {} ({})", option.id, option.summary, option.cost);
    }
    println!("    meanwhile: {}", decision.fallback);
    ensure!(
        decision.owner.to_string() == "team growth",
        "the decision is {}'s",
        decision.owner
    );
    let placed = running(&setup)?;
    ensure!(placed.image == old, "growth/echo now runs {}", placed.image);
    ensure!(
        placed.next.is_some(),
        "the new version is not beside the running one"
    );

    // The old version keeps running: a run on demand prints what it did.
    let started = tenir(&["run", "growth/echo", "--keeper", &setup.url])?;
    println!("  {started}");
    // The run this started, by the Job's name in `growth/echo runs as <job>;
    // …`: the namespace may hold older runs of echo from a scenario before.
    let job = started
        .split_once(" runs as ")
        .and_then(|(_, rest)| rest.split(';').next())
        .map(str::trim)
        .filter(|job| !job.is_empty())
        .with_context(|| format!("no Job named in {started:?}"))?
        .to_owned();
    let url = setup.url.clone();
    let finished = crate::cluster::wait_until(
        "the run of growth/echo on demand",
        Duration::from_secs(600),
        || async {
            let runs: Value = serde_json::from_str(&tenir(&[
                "runs",
                "growth/echo",
                "--keeper",
                &url,
                "--json",
            ])?)?;
            // `tenir runs --json` prints the workload, its runs and its proof.
            let done = runs["runs"].as_array().into_iter().flatten().find(|r| {
                r["job"] == job.as_str() && r["state"] != "running" && !r["result"].is_null()
            });
            Ok(match done {
                Some(run) => Ok(run.clone()),
                None => Err(format!("{runs}")),
            })
        },
    )
    .await?;
    let tail = finished["result"]["logTail"].as_str().unwrap_or_default();
    println!("  the run printed: {}", tail.trim());
    ensure!(
        finished["result"]["exitCode"] == 0 && tail.contains("The goal was"),
        "the run on demand: {finished}"
    );
    // Ops approve the build's steps and the first placement, which brings
    // growth's team; the new version beside it, its proof and the team's decision are Tenir's alone.
    crate::keeper::waited_for_ops(&|title| {
        super::common::a_build_step_for_ops(title) || title == "Place growth/echo on lab"
    })
}
