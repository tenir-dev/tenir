// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The worker pod is deleted during a run. The run
//! fails; the keeper runs it again within its authority, and that run
//! passes.

use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use serde_json::Value;

use super::common::lab;
use super::task::{Setup, echo, image_from, tenir};
use crate::cluster::Cluster;

fn runs(url: &str) -> anyhow::Result<Vec<Value>> {
    let runs: Value =
        serde_json::from_str(&tenir(&["runs", "growth/slow", "--keeper", url, "--json"])?)?;
    Ok(runs["runs"].as_array().cloned().unwrap_or_default())
}

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let mut setup = Setup::start(cluster).await?;
    let echo = echo()?;
    // A run that lasts long enough to lose its worker. Only a run without
    // a goal is slow, as the run on demand is: the scenario runs that keep
    // the workload have one, and need not wait.
    let slow = image_from(
        "slow",
        &echo,
        "RUN printf '#!/bin/sh\\n[ -n \"${TENIR_GOAL:-}\" ] || sleep 40\\nexec /usr/local/bin/agent \"$@\"\\n' > /usr/local/bin/slow && chmod 0755 /usr/local/bin/slow\nENTRYPOINT [\"/usr/local/bin/slow\"]",
    )?;
    setup.kept(&[("slow", &slow)]).await?;
    setup.check_runs();

    println!(
        "  {}",
        tenir(&["run", "growth/slow", "--keeper", &setup.url])?
    );
    let started = Instant::now();
    let job = loop {
        setup.tick().await?;
        if let Some(run) = runs(&setup.url)?
            .into_iter()
            .find(|r| r["state"] == "running")
        {
            break run["job"].as_str().unwrap_or_default().to_owned();
        }
        ensure!(
            started.elapsed() < Duration::from_secs(300),
            "the run did not start"
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    };
    // The sandbox starts a little after the Job's pod.
    tokio::time::sleep(Duration::from_secs(15)).await;
    let selector: Value = serde_json::from_str(&cluster.kubectl(&[
        "-n",
        "tenir-workers",
        "get",
        "deployment",
        "tenir-workers",
        "-o",
        "jsonpath={.spec.selector.matchLabels}",
    ])?)?;
    let selector: Vec<String> = selector
        .as_object()
        .context("the pool's selector")?
        .iter()
        .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
        .collect();
    println!(
        "  {}",
        cluster.kubectl(&[
            "-n",
            "tenir-workers",
            "delete",
            "pod",
            "-l",
            &selector.join(","),
            "--wait=false",
        ])?
    );
    println!("  the worker pods went during {job}");

    // The run fails, the keeper runs it again, and that run passes.
    let url = setup.url.clone();
    setup
        .until(
            "a repeated run that passes",
            Duration::from_secs(1800),
            |_| {
                let all = runs(&url)?;
                let lost = all.iter().any(|r| {
                    r["job"] == job.as_str() && r["state"] != "running" && r["state"] != "succeeded"
                });
                let passed = all
                    .iter()
                    .any(|r| r["job"] != job.as_str() && r["state"] == "succeeded");
                Ok(lost && passed)
            },
        )
        .await?;
    for run in runs(&setup.url)? {
        println!(
            "  {} {} exit {}",
            run["job"].as_str().unwrap_or_default(),
            run["state"].as_str().unwrap_or_default(),
            run["result"]["exitCode"]
        );
    }
    // Once a run passes again, there is nothing more to repair.
    for _ in 0..6 {
        setup.tick().await?;
    }
    let record = setup.head()?;
    let repairs: Vec<_> = record
        .changelog
        .iter()
        .filter(|((c, id), _)| c == &lab() && id.as_str().starts_with("repair-growth-slow-"))
        .map(|(_, e)| e)
        .collect();
    let repair = repairs
        .first()
        .context("no repair of growth/slow in the changelog")?;
    println!("  {}: {}", repair.summary, repair.reason);
    ensure!(
        repairs.len() == 1,
        "{} repairs of growth/slow",
        repairs.len()
    );
    // Ops approve the build's steps and the first placement, which brings
    // growth's team; its run again is Tenir's alone.
    crate::keeper::waited_for_ops(&|title| {
        super::common::a_build_step_for_ops(title) || title == "Place growth/slow on lab"
    })
}
