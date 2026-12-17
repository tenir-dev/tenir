// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An image becomes a kept task. For both sample
//! images, the echo agent and the chat agent that calls the model stand-in
//! with the key the gateway injects: `tenir declare`, the card on the pull
//! request, `tenir accept`, ops' approval of what goes to them, a run on
//! demand with `tenir run`, and the scenarios. The cluster has a charter
//! and no platform in the record, so the cards rest on inspection alone and
//! the first acceptance builds the platform.
//! Both end kept, with the evidence in the changelog. The only inputs are
//! `tenir declare`, `tenir accept` and approvals; ops also create the model
//! credential's Secret, as the charter says they do. A run of chat, as if
//! it reached an agent, holds the door's rule in Agent Substrate
//! (`task_reaches_agent.rs`). Then retiring echo takes its CronJob and its
//! AX objects away.

use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use serde_json::Value;
use tenir_record::changelog::Outcome;

use super::common::lab;
use super::task::{STANDIN_HOST, Setup, echo, image, kept, root, tenir};
use crate::cluster::Cluster;

pub async fn run_scenario(cluster: &Cluster) -> anyhow::Result<()> {
    let mut setup = Setup::start(cluster).await?;
    let echo = echo()?;
    let chat = image(
        "chat",
        &root().join("fixtures/agents/chat"),
        &[
            format!("MODEL_URL=https://{STANDIN_HOST}/v1"),
            format!("MODEL_HOST={STANDIN_HOST}"),
        ],
    )?;
    println!("  the sample images: {echo} and {chat}");

    // Declare both, in alice's name; Tenir tries each and posts its card.
    setup.declare("echo", &echo)?;
    setup.declare("chat", &chat)?;
    let cards = setup.cards(2).await?;
    for (title, card) in &cards {
        println!("  the card on \"{title}\":");
        for line in card.lines() {
            println!("    {line}");
        }
    }
    let card = |title: &str| {
        cards
            .iter()
            .find(|(t, _)| t == title)
            .map(|(_, c)| c.as_str())
            .unwrap_or_default()
    };
    let keeps = |title: &str| {
        card(title)
            .lines()
            .find(|l| l.starts_with("Keeps true:"))
            .unwrap_or_default()
            .to_owned()
    };
    ensure!(
        keeps("Declare growth/echo").ends_with("its scenarios pass, 2 of 2 runs: says-its-goal"),
        "the echo card: {}",
        keeps("Declare growth/echo")
    );
    ensure!(
        keeps("Declare growth/chat").ends_with("its scenarios pass, 1 of 1 runs: answers")
            && card("Declare growth/chat").contains("its model through growth-openai"),
        "the chat card names no model or no scenario"
    );
    for (title, _) in &cards {
        ensure!(
            card(title).contains("Needs ops:       nothing"),
            "\"{title}\" needs ops before it can be accepted"
        );
        ensure!(
            card(title).contains("the trial runs after the build"),
            "\"{title}\" was tried on a platform the record does not have"
        );
    }

    // Alice accepts both. The first acceptance builds the platform, and
    // Tenir places both; ops approve what goes to them.
    setup.accept("echo")?;
    setup.accept("chat")?;
    let opened = setup.build().await?;
    println!("  the build and the placements: {opened} pull requests");

    // A run on demand of each, once its CronJob is on the cluster; both end
    // kept.
    let mut ran = Vec::new();
    let url = setup.url.clone();
    setup
        .until(
            "keeping both and running each on demand",
            Duration::from_secs(2400),
            |report| {
                for name in ["echo", "chat"] {
                    if ran.contains(&name) {
                        continue;
                    }
                    let cronjob = cluster.kubectl(&[
                        "-n",
                        "tenir-runs-growth",
                        "get",
                        "cronjob",
                        name,
                        "--ignore-not-found",
                        "-o",
                        "name",
                    ])?;
                    if cronjob.trim().is_empty() {
                        continue;
                    }
                    println!(
                        "  {}",
                        tenir(&["run", &format!("growth/{name}"), "--keeper", &url])?
                    );
                    ran.push(name);
                }
                Ok(ran.len() == 2 && kept(&report.workloads, &["growth/echo", "growth/chat"]))
            },
        )
        .await?;

    // The runs on demand finished, each with exit code 0.
    for name in ["echo", "chat"] {
        let workload = format!("growth/{name}");
        let finished = crate::cluster::wait_until(
            &format!("the run of {workload} on demand"),
            Duration::from_secs(600),
            || async {
                let runs: Value = serde_json::from_str(&tenir(&[
                    "runs", &workload, "--keeper", &url, "--json",
                ])?)?;
                let done = runs["runs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|r| r["state"] != "running" && !r["result"].is_null());
                Ok(match done {
                    Some(run) => Ok(run.clone()),
                    None => Err(format!("{runs}")),
                })
            },
        )
        .await?;
        println!(
            "  {} {}: exit code {}, ran {} s",
            finished["job"].as_str().unwrap_or_default(),
            finished["state"].as_str().unwrap_or_default(),
            finished["result"]["exitCode"],
            finished["result"]["ranForSeconds"]
        );
        ensure!(
            finished["result"]["exitCode"] == 0,
            "{workload}'s run on demand: {finished}"
        );
    }

    // What tenir status shows, and the evidence in the changelog.
    println!("{}", tenir(&["status", "--keeper", &url])?);
    for name in ["echo", "chat"] {
        println!(
            "{}",
            tenir(&["status", &format!("growth/{name}"), "--keeper", &url])?
        );
    }
    let built = setup.head()?;
    for name in ["echo", "chat"] {
        let entry = built
            .changelog
            .iter()
            .find(|((c, id), _)| {
                c == &lab() && id.as_str().starts_with(&format!("prove-growth-{name}-"))
            })
            .map(|(_, e)| e)
            .with_context(|| format!("no proof of growth/{name} in the changelog"))?;
        ensure!(
            entry.outcome == Some(Outcome::Done),
            "growth/{name}'s proof: {:?}",
            entry.outcome
        );
        for step in &entry.steps {
            println!("  growth/{name}: {}", step.summary);
            for check in &step.checks {
                println!("    {}: {}", check.name, check.evidence);
            }
        }
    }

    // A run of a task that reaches an agent holds the door's rule in Agent
    // Substrate, from Tenir's render through AX.
    super::task_reaches_agent::run(&setup).await?;

    // Retiring a workload takes its CronJob and its AX objects away.
    println!(
        "  {}",
        tenir(&[
            "retire",
            "growth/echo",
            "--local",
            &setup.local(),
            "--as",
            "alice"
        ])?
    );
    let ax = tenir_ax::Ax::connect(&setup.ax_url()?).await?;
    let started = Instant::now();
    loop {
        setup.tick().await?;
        let cronjob = cluster.kubectl(&[
            "-n",
            "tenir-runs-growth",
            "get",
            "cronjob",
            "echo",
            "--ignore-not-found",
            "-o",
            "name",
        ])?;
        let gateways = tenir_ax::AxApi::list_gateways(&ax, "growth").await?;
        if cronjob.trim().is_empty() && !gateways.iter().any(|g| g == "echo") {
            println!("  growth/echo's CronJob and AX gateway are gone");
            break;
        }
        ensure!(
            started.elapsed() < Duration::from_secs(600),
            "growth/echo's objects stayed: cronjob {cronjob:?}, gateways {gateways:?}"
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    // Under first-task's charter, ops approve each install step and the
    // adoption, and the first placement, which brings growth's team; the
    // ends of the installs, the second placement, the proofs and taking
    // echo off are Tenir's alone.
    crate::keeper::waited_for_ops(&|title| {
        super::common::a_build_step_for_ops(title) || title == "Place growth/chat on lab"
    })
}
