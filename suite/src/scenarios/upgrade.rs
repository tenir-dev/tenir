// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The platform built with the previous release, whose
//! AX is at an older commit, keeps the two sample workloads. Then the new
//! release, whose AX pack moves to a newer commit, becomes available, and
//! the keeper upgrades AX: it pauses the schedules and waits for running
//! runs, backs the database up, moves the database and the server, wraps both images again with the new runner,
//! applies AX's objects again, proves both workloads, switches them and
//! removes what is old. The cluster ends on the new commit with both kept,
//! and the changelog entry holds every step with its evidence, for ops to
//! read.

use std::time::Duration;

use anyhow::{Context, ensure};
use tenir_record::changelog::Outcome;

use super::common::{self, lab};
use super::task::{STANDIN_HOST, Setup, echo, image, kept, root};
use crate::cluster::Cluster;

/// The release that the platform is built with.
const PREVIOUS: &str = "v0.3.0";
const STEPS: &[&str] = &[
    "pause",
    "backup-database",
    "database",
    "server",
    "wrap",
    "objects",
    "prove",
    "switch",
    "clean",
];

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    crate::packs::previous("ax")?;
    let previous = common::packs()?;
    let old = previous.get("ax").context("the previous AX pack")?;
    let (old_commit, old_runner) = (
        old.pin.version().to_owned(),
        old.images.get("runnerLayer").cloned(),
    );
    println!("  the previous release, {PREVIOUS}, carries AX {old_commit}");

    let mut setup = Setup::start(cluster).await?;
    setup.wrap_with(old_runner);
    let echo = echo()?;
    let chat = image(
        "chat",
        &root().join("fixtures/agents/chat"),
        &[
            format!("MODEL_URL=https://{STANDIN_HOST}/v1"),
            format!("MODEL_HOST={STANDIN_HOST}"),
        ],
    )?;
    setup.kept(&[("echo", &echo), ("chat", &chat)]).await?;
    setup.check_runs();
    let built = setup.head()?;
    let ax = built.platforms[&lab()]
        .component("ax")
        .context("AX on the platform")?;
    ensure!(
        ax.version == old_commit,
        "AX is at {old_commit}: {}",
        ax.version
    );
    println!("  both workloads are kept with AX {old_commit}");

    // The new release is out: the keeper runs with its packs from now on, and
    // its images are in the registry first.
    crate::packs::forget("ax");
    setup.keeper.packs = common::packs()?;
    super::substrate_upgrade::copy_release(&setup.keeper.packs, &built)?;
    setup.wrap_with(None);
    let new_commit = setup
        .keeper
        .packs
        .get("ax")
        .context("the new AX pack")?
        .pin
        .version()
        .to_owned();
    ensure!(new_commit != old_commit, "the new release moves AX");
    println!("  the new release is available: AX moves from {old_commit} to {new_commit}");

    // AX's server moves at the server step, and the keeper's port-forward
    // stays with the old pod, so the keeper connects again once it has.
    let started = std::time::Instant::now();
    let mut opened = Vec::new();
    let mut connected = false;
    loop {
        let (status, pause) = crate::keeper::tick_once(&setup.keeper, cluster, "avery").await?;
        match &status {
            tenir_keeper::Status::Idle { .. } => break,
            tenir_keeper::Status::Opened { title, .. } => opened.push(title.clone()),
            _ => {}
        }
        if !connected {
            let moved = setup.head()?.platforms[&lab()]
                .component("ax")
                .and_then(|c| c.change.as_ref())
                .is_some_and(|c| {
                    !["pause", "backup-database", "database", "server"].contains(&c.step.as_str())
                });
            if moved {
                setup.connect_ax()?;
                connected = true;
                println!("  the keeper reaches AX's new server");
            }
        }
        ensure!(
            started.elapsed() < Duration::from_secs(7200),
            "AX's upgrade did not finish within two hours: {opened:#?}"
        );
        if pause {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }
    let steps: Vec<&str> = opened
        .iter()
        .filter(|t| t.starts_with("Move ax "))
        .filter_map(|t| t.rsplit(": the ").next())
        .filter_map(|t| t.strip_suffix(" step"))
        .collect();
    if steps != STEPS {
        let record = setup.head()?;
        if let Some((_, entry)) = record
            .changelog
            .iter()
            .find(|((c, id), _)| c == &lab() && id.as_str().contains("upgrade-ax"))
        {
            for step in &entry.steps {
                for check in step
                    .checks
                    .iter()
                    .filter(|c| c.result != tenir_record::changelog::CheckResult::Passed)
                {
                    println!("  {} {}: {}", step.id, check.name, check.evidence);
                }
            }
        }
    }
    ensure!(steps == STEPS, "AX's steps: {opened:#?}");
    println!("  AX's steps: {}", steps.join(", "));

    let record = setup.head()?;
    let platform = &record.platforms[&lab()];
    let ax = platform.component("ax").context("AX")?;
    ensure!(
        ax.version == new_commit && ax.change.is_none(),
        "AX ends on {new_commit}: {ax:?}"
    );
    let upgrade = record
        .changelog
        .iter()
        .find(|((c, id), _)| c == &lab() && id.as_str().contains("upgrade-ax"))
        .map(|(_, e)| e)
        .context("the upgrade's changelog entry")?;
    ensure!(
        upgrade.outcome == Some(Outcome::Done),
        "the upgrade is done: {:?}",
        upgrade.outcome
    );
    let checks: Vec<&str> = upgrade
        .steps
        .iter()
        .flat_map(|s| s.checks.iter().map(|c| c.name.as_str()))
        .collect();
    for check in ["backup-database", "backup-done"] {
        ensure!(
            checks.contains(&check),
            "{check} is in the evidence: {checks:?}"
        );
    }
    cluster.kubectl(&["-n", "ax-system", "get", "pvc", "ax-backup", "-o", "name"])?;
    println!("  the database's backup stays in ax-system/ax-backup");
    println!("  the changelog entry, as ops read it:");
    for step in &upgrade.steps {
        println!("    {}: {:?}", step.id, step.result);
        for check in &step.checks {
            println!(
                "      {} {:?}: {}",
                check.name, check.result, check.evidence
            );
        }
    }
    setup
        .until(
            "both kept on the new commit",
            Duration::from_secs(2400),
            |report| Ok(kept(&report.workloads, &["growth/echo", "growth/chat"])),
        )
        .await?;
    for name in ["echo", "chat"] {
        let run = setup.run_once(name).await?;
        ensure!(
            run["result"]["exitCode"] == 0,
            "{name} runs on {new_commit}: {run}"
        );
    }
    println!("  both workloads are kept and run on AX {new_commit}");
    // Ops approve the build's steps, chat's placement, which brings
    // growth's team, and every step of AX's move, each platform-upgrade,
    // its end too, which moves AX's version.
    crate::keeper::waited_for_ops(&|title| {
        super::common::a_build_step_for_ops(title)
            || title == "Place growth/chat on lab"
            || title.starts_with("Move ax ")
    })
}
