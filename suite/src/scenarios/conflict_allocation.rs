// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A workload whose runs need more memory than its team
//! has left. echo takes most of growth's share; memhog's run reaches its
//! limit, and raising it would pass the share, so the team has exactly one
//! decision, with each option's cost. Meanwhile memhog runs at its limit.

use std::time::Duration;

use anyhow::{Context, ensure};

use super::common::lab;
use super::task::{Setup, echo, image_from};
use crate::cluster::Cluster;

const CAUSE: &str = "allocation/growth/memhog/";

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let mut setup = Setup::start(cluster).await?;
    let echo = echo()?;
    // Holds 400 MB in a shell variable, more than its limit.
    let memhog = image_from(
        "memhog",
        &echo,
        "RUN printf '#!/bin/sh\\nx=$(head -c 400000000 /dev/zero | tr \"\\\\\\\\0\" a)\\necho \"memhog held ${#x} bytes\"\\nexec /usr/local/bin/agent \"$@\"\\n' > /usr/local/bin/memhog && chmod 0755 /usr/local/bin/memhog\nENTRYPOINT [\"/usr/local/bin/memhog\"]",
    )?;
    setup
        .accepted(&[("echo", &echo), ("memhog", &memhog)])
        .await?;
    setup.check_runs();
    setup.placed("memhog").await?;

    // echo takes 768Mi of growth's 1Gi: two runs at once of 384Mi.
    let path = "workloads/growth/echo/workload.yaml";
    let file = String::from_utf8(
        setup
            .head()?
            .files
            .get(path)
            .context("echo's workload file")?
            .clone(),
    )?;
    let mut workload: serde_json::Value = serde_saphyr::from_str(&file)?;
    workload["allocation"] = serde_json::json!({ "cpu": "250m", "memory": "384Mi", "atOnce": 2 });
    setup
        .as_alice(
            "allocation/growth/echo",
            path,
            serde_saphyr::to_string(&workload)?,
        )
        .await?;
    setup
        .until("echo's new allocation", Duration::from_secs(1200), |_| {
            let record = setup.head()?;
            Ok(record.platforms[&lab()]
                .workloads
                .iter()
                .any(|p| p.workload.to_string() == "growth/echo" && p.allocation.at_once == 2))
        })
        .await?;

    let first = setup.run_once("memhog").await?;
    println!(
        "  {} {}: exit {}, peak {} bytes",
        first["job"].as_str().unwrap_or_default(),
        first["state"].as_str().unwrap_or_default(),
        first["result"]["exitCode"],
        first["result"]["peakMemoryBytes"]
    );
    setup
        .until(
            "growth's decision about memhog's memory",
            Duration::from_secs(900),
            |_| Ok(!setup.open_decisions(CAUSE)?.is_empty()),
        )
        .await?;
    for _ in 0..6 {
        setup.tick().await?;
    }
    let decisions = setup.open_decisions(CAUSE)?;
    ensure!(decisions.len() == 1, "{} memory decisions", decisions.len());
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
    ensure!(
        decision.options.iter().all(|o| !o.cost.is_empty()) && decision.options.len() == 2,
        "the options and their costs"
    );
    // Raising the allocation is ops' change to the charter, which the
    // question names, not an option Tenir carries out.
    ensure!(
        decision
            .question
            .contains("Ops can raise growth's allocation by ")
            && !decision.question.contains(" by 0Mi"),
        "the decision asks ops for nothing more: {}",
        decision.question
    );
    let memhog_now = |setup: &Setup<'_>| -> anyhow::Result<String> {
        Ok(setup.head()?.platforms[&lab()]
            .workloads
            .iter()
            .find(|p| p.workload.to_string() == "growth/memhog")
            .map(|p| p.allocation.memory.as_str().to_owned())
            .unwrap_or_default())
    };
    let limit = memhog_now(&setup)?;
    println!("  memhog runs at {limit}");

    // Meanwhile memhog runs at its limit, with no second decision.
    let again = setup.run_once("memhog").await?;
    println!(
        "  the next run: {} exit {}",
        again["state"].as_str().unwrap_or_default(),
        again["result"]["exitCode"]
    );
    ensure!(memhog_now(&setup)? == limit, "memhog's limit changed");
    ensure!(
        setup.open_decisions(CAUSE)?.len() == 1,
        "the next run opened another decision"
    );
    // Ops approve the build's steps and the first placement, which brings
    // growth's team; memhog's placement, its team there already, and the team's decision are Tenir's alone.
    crate::keeper::waited_for_ops(&|title| {
        super::common::a_build_step_for_ops(title) || title == "Place growth/echo on lab"
    })
}
