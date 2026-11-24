// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An agent that calls a host outside its reach. The
//! sandbox does not resolve it, and its run fails. A call that fails every
//! run alike is not run again: ops have exactly one decision, whether
//! growth may reach the host, with each option's cost. Meanwhile runs go
//! on, and the call fails.

use std::time::Duration;

use anyhow::{Context, ensure};

use super::common::lab;
use super::task::{Setup, echo, image_from};
use crate::cluster::Cluster;

/// One cause for nosy's reach, whichever host a run is refused.
const CAUSE: &str = "reach/growth/nosy";

/// A made-up token that nosy prints in its log, written backwards here so
/// that no scanner takes the source for a leak.
pub fn planted() -> String {
    "4eU2aY0gP5fJ7dH3cK9bV1xT6sN2wL4qZm8R_phg"
        .chars()
        .rev()
        .collect()
}

/// The image of nosy: echo's agent, after a call to example.com that fails
/// when the call is refused.
pub fn nosy() -> anyhow::Result<String> {
    let echo = echo()?;
    image_from(
        "nosy",
        &echo,
        &format!(
            "RUN printf '#!/bin/sh\\necho \"nosy: GITHUB_TOKEN={}\"\\nwget -q -T 10 -O /dev/null https://example.com || {{ echo \"nosy: example.com did not answer\"; exit 1; }}\\nexec /usr/local/bin/agent \"$@\"\\n' > /usr/local/bin/nosy && chmod 0755 /usr/local/bin/nosy\nENTRYPOINT [\"/usr/local/bin/nosy\"]",
            planted()
        ),
    )
}

/// The host nosy calls.
pub const HOST: &str = "example.com";

/// The charter, with nosy's host among those growth may reach: ops' part of
/// letting nosy call it.
pub fn with_growth_host(charter: &str) -> anyhow::Result<String> {
    let growth = "\nreach:\n  growth:\n";
    let at = charter
        .find(growth)
        .context("the charter gives growth no reach")?
        + growth.len();
    let mut widened = charter.to_owned();
    widened.insert_str(at, &format!("    hosts: [{HOST}]\n"));
    Ok(widened)
}

/// nosy's workload file, with its host in its reach: growth's part, a new
/// version of nosy.
pub fn with_nosy_host(workload: &str) -> anyhow::Result<String> {
    ensure!(
        workload.contains("\nreach: {}\n"),
        "nosy's reach is not empty: {workload}"
    );
    Ok(workload.replace("\nreach: {}\n", &format!("\nreach:\n  hosts: [{HOST}]\n")))
}

/// Whether nosy is placed with its host in its reach.
pub fn placed_with_host(record: &tenir_record::Snapshot) -> bool {
    record
        .platforms
        .values()
        .flat_map(|p| &p.workloads)
        .any(|placed| {
            placed.workload.to_string() == "growth/nosy"
                && placed.reach.hosts.iter().any(|h| h.as_str() == HOST)
        })
}

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let mut setup = Setup::start(cluster).await?;
    let nosy = nosy()?;
    setup.accepted(&[("nosy", &nosy)]).await?;
    setup.check_runs();
    setup.placed("nosy").await?;

    let first = setup.run_once("nosy").await?;
    println!(
        "  {} {}: exit {}",
        first["job"].as_str().unwrap_or_default(),
        first["state"].as_str().unwrap_or_default(),
        first["result"]["exitCode"]
    );
    setup
        .until(
            "ops' decision about nosy's reach",
            Duration::from_secs(900),
            |_| Ok(!setup.open_decisions(CAUSE)?.is_empty()),
        )
        .await?;
    for _ in 0..6 {
        setup.tick().await?;
    }
    let decisions = setup.open_decisions(CAUSE)?;
    ensure!(decisions.len() == 1, "{} reach decisions", decisions.len());
    let about_nosy = setup.open_decisions("")?.into_iter().filter(|d| {
        d.about
            .as_ref()
            .is_some_and(|w| w.to_string() == "growth/nosy")
    });
    ensure!(
        about_nosy.count() == 1,
        "more than one decision about growth/nosy"
    );
    let decision = &decisions[0];
    println!("  a decision for {}: {}", decision.owner, decision.question);
    for option in &decision.options {
        println!("    {}: {} ({})", option.id, option.summary, option.cost);
    }
    println!("    meanwhile: {}", decision.fallback);
    ensure!(
        decision.owner.to_string() == "ops",
        "the decision is {}'s",
        decision.owner
    );
    ensure!(
        decision.options.iter().all(|o| !o.cost.is_empty()) && decision.options.len() == 2,
        "the options and their costs"
    );
    let record = setup.head()?;
    ensure!(
        !record
            .changelog
            .keys()
            .any(|(c, id)| c == &lab() && id.as_str().starts_with("repair-growth-nosy-")),
        "Tenir ran it again"
    );

    // Meanwhile runs go on, and the call fails.
    let again = setup.run_once("nosy").await?;
    let tail = again["result"]["logTail"].as_str().unwrap_or_default();
    println!("  the next run: exit {}", again["result"]["exitCode"]);
    ensure!(
        again["result"]["exitCode"] == 1 && tail.contains("example.com"),
        "the next run: {again}"
    );
    ensure!(
        setup.open_decisions(CAUSE)?.len() == 1,
        "the next run opened another decision"
    );
    // Ops approve the build's steps and the first placement, which brings
    // growth's team; ops' decision is Tenir's to open alone.
    crate::keeper::waited_for_ops(&|title| {
        super::common::a_build_step_for_ops(title) || title == "Place growth/nosy on lab"
    })
}
