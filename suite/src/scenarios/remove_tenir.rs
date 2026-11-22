// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Tenir leaves the cluster as `tenir install
//! --uninstall` says, and the next scheduled run succeeds without it.
//! Removing Tenir stops the keeping, not the work.

use std::time::Duration;

use anyhow::{Context, ensure};
use serde_json::Value;

use super::task::{Setup, echo, tenir};
use crate::cluster::Cluster;

pub const SCHEDULE: &str = "*/2 * * * *";

/// alice runs echo on a schedule; Tenir places it.
pub async fn scheduled(setup: &Setup<'_>) -> anyhow::Result<()> {
    let path = "workloads/growth/echo/workload.yaml";
    let file = String::from_utf8(
        setup
            .head()?
            .files
            .get(path)
            .context("echo's workload file")?
            .clone(),
    )?;
    let mut workload: Value = serde_saphyr::from_str(&file)?;
    workload["run"]["schedule"] = Value::String(SCHEDULE.into());
    setup
        .as_alice(
            "schedule/growth/echo",
            path,
            serde_saphyr::to_string(&workload)?,
        )
        .await?;
    let cluster = setup.cluster;
    setup
        .until(
            "echo's schedule on the cluster",
            Duration::from_secs(1200),
            |_| {
                let found = cluster.kubectl(&[
                    "-n",
                    "tenir-runs-growth",
                    "get",
                    "cronjob",
                    "echo",
                    "-o",
                    "jsonpath={.spec.schedule} {.spec.suspend}",
                ])?;
                Ok(found.trim() == format!("{SCHEDULE} false"))
            },
        )
        .await
}

/// The Jobs of echo's CronJob, by name, with whether each succeeded.
pub fn scheduled_jobs(cluster: &Cluster) -> anyhow::Result<Vec<(String, String, bool)>> {
    let jobs: Value = serde_json::from_str(&cluster.kubectl(&[
        "-n",
        "tenir-runs-growth",
        "get",
        "jobs",
        "-o",
        "json",
    ])?)?;
    Ok(jobs["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|j| {
            j["metadata"]["ownerReferences"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|o| o["kind"] == "CronJob" && o["name"] == "echo")
        })
        .map(|j| {
            (
                j["metadata"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                j["metadata"]["creationTimestamp"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                j["status"]["succeeded"].as_u64().unwrap_or(0) > 0,
            )
        })
        .collect())
}

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let mut setup = Setup::start(cluster).await?;
    let echo = echo()?;
    setup.kept(&[("echo", &echo)]).await?;
    scheduled(&setup).await?;
    println!("  echo runs at {SCHEDULE}");

    // Tenir leaves, as `tenir install --uninstall` says.
    let steps = tenir(&["install", "--cluster", "lab", "--uninstall"])?;
    for line in steps.lines().filter(|l| l.starts_with("kubectl ")) {
        let args: Vec<&str> = line["kubectl ".len()..].split_whitespace().collect();
        println!("  kubectl {}", args.join(" "));
        let out = cluster.kubectl(&args)?;
        if !out.trim().is_empty() {
            println!("    {}", out.trim().replace('\n', "\n    "));
        }
    }
    let left = jiff::Timestamp::now().to_string();
    let keeper = cluster.kubectl(&[
        "get",
        "namespace",
        "tenir-system",
        "--ignore-not-found",
        "-o",
        "name",
    ])?;
    ensure!(keeper.trim().is_empty(), "tenir-system is still there");
    println!("  Tenir left at {left}");

    // The next scheduled run succeeds without it.
    let (job, created) = crate::cluster::wait_until(
        "a scheduled run of echo after Tenir left",
        Duration::from_secs(600),
        || async {
            let jobs = scheduled_jobs(cluster)?;
            let after: Vec<_> = jobs
                .iter()
                .filter(|(_, at, _)| at.as_str() > left.as_str())
                .collect();
            Ok(match after.iter().find(|(_, _, ok)| *ok) {
                Some((name, at, _)) => Ok((name.clone(), at.clone())),
                None => Err(format!("{after:?}")),
            })
        },
    )
    .await?;
    let result = cluster.kubectl(&[
        "-n",
        "tenir-runs-growth",
        "get",
        "job",
        &job,
        "-o",
        "jsonpath={.metadata.annotations.tenir\\.dev/result}",
    ])?;
    println!("  {job}, made by the CronJob at {created}, succeeded: {result}");
    // A result that does not read fails the check: it does not skip it.
    let result: Value = serde_json::from_str(&result)
        .with_context(|| format!("the scheduled run's result does not read: {result:?}"))?;
    ensure!(result["exitCode"] == 0, "the scheduled run: {result}");
    // Ops approve the build's steps and echo's placement, which brings
    // growth's team; Tenir's leaving is ops' own kubectl.
    crate::keeper::waited_for_ops(&|title| {
        super::common::a_build_step_for_ops(title) || title == "Place growth/echo on lab"
    })
}
