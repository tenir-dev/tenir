// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A run's driver is killed while its task
//! runs. The driver deletes its own task as it ends, so a killed one leaves
//! the task running with its reach; the keeper deletes it within a tick, as
//! the workload has no run Job that lives.

use std::time::{Duration, Instant};

use anyhow::ensure;
use serde_json::Value;

use super::task::{Setup, echo, image_from, tenir};
use crate::cluster::Cluster;

fn runs(url: &str) -> anyhow::Result<Vec<Value>> {
    let runs: Value =
        serde_json::from_str(&tenir(&["runs", "growth/slow", "--keeper", url, "--json"])?)?;
    Ok(runs["runs"].as_array().cloned().unwrap_or_default())
}

async fn tasks(setup: &Setup<'_>) -> anyhow::Result<Vec<String>> {
    let ax = tenir_ax::Ax::connect(&setup.ax_url()?).await?;
    Ok(tenir_ax::AxApi::list_tasks(&ax, "growth")
        .await?
        .into_iter()
        .filter(|t| tenir_keeper::run::is_run_task("slow", t))
        .collect())
}

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let mut setup = Setup::start(cluster).await?;
    let echo = echo()?;
    // Slow only in a run without a goal, the run on demand that loses its
    // driver: the scenario runs that keep the workload have one, and need
    // not wait.
    let slow = image_from(
        "slow",
        &echo,
        "RUN printf '#!/bin/sh\\n[ -n \"${TENIR_GOAL:-}\" ] || sleep 120\\nexec /usr/local/bin/agent \"$@\"\\n' > /usr/local/bin/slow && chmod 0755 /usr/local/bin/slow\nENTRYPOINT [\"/usr/local/bin/slow\"]",
    )?;
    setup.kept(&[("slow", &slow)]).await?;
    // The keeper lists runs, and so sweeps, but judges none: no repair
    // starts a driver that would delete the task itself.
    setup.sweep_only();

    println!(
        "  {}",
        tenir(&["run", "growth/slow", "--keeper", &setup.url])?
    );
    let started = Instant::now();
    let (job, task) = loop {
        let running = runs(&setup.url)?
            .into_iter()
            .find(|r| r["state"] == "running")
            .and_then(|r| r["job"].as_str().map(str::to_owned));
        let found = tasks(&setup).await?;
        if let (Some(job), Some(task)) = (running, found.first()) {
            break (job, task.clone());
        }
        ensure!(
            started.elapsed() < Duration::from_secs(300),
            "the run and its task did not start"
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    };
    println!("  {job} runs task {task}");

    // The driver is killed: its pod goes at once, and its Job, which runs
    // a driver once, fails.
    println!(
        "  {}",
        cluster.kubectl(&[
            "-n",
            "tenir-runs-growth",
            "delete",
            "pod",
            "-l",
            &format!("job-name={job}"),
            "--grace-period=0",
            "--force",
        ])?
    );
    let killed = Instant::now();
    loop {
        let live = runs(&setup.url)?.iter().any(|r| {
            r["job"] == job.as_str() && (r["state"] == "running" || r["state"] == "waiting")
        });
        if !live {
            break;
        }
        ensure!(
            killed.elapsed() < Duration::from_secs(120),
            "{job} still lives after its driver was killed"
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    ensure!(
        tasks(&setup).await?.contains(&task),
        "the task went with its driver, so nothing was left to sweep"
    );
    println!("  {job} has no live pod; its task {task} is still in AX");

    // Within a tick, the keeper deletes it.
    setup.tick().await?;
    let left = tasks(&setup).await?;
    ensure!(
        !left.contains(&task),
        "{task} is still in AX a tick after its driver died: {left:?}"
    );
    println!("  a tick later, {task} is gone");
    crate::keeper::waited_for_ops(&|title| {
        super::common::a_build_step_for_ops(title) || title == "Place growth/slow on lab"
    })
}
