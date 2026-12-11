// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The scenarios, by name.

mod adopt_existing;
mod agent_first;
mod argo_cd_reads;
mod build_fails_midway;
mod build_from_empty;
mod common;
mod conflict_allocation;
mod conflict_reach;
mod console;
mod console_live;
mod engine_eval;
mod fault_step;
mod fault_version;
mod fault_worker;
mod first_task;
mod hold;
mod killed_driver;
mod reach_widened;
mod rebuild_from_record;
mod remove_keeper;
mod remove_tenir;
mod slack_live;
mod substrate_upgrade;
mod task;
mod upgrade;

use anyhow::bail;

use crate::cluster::Cluster;

/// In the order a fresh cluster needs them: the hold before anything is
/// built, the removal after the build, the adoption over the Agent
/// Substrate the build left, and the first task on the platform.
pub const ALL: &[&str] = &[
    "argo-cd-reads-the-record",
    "hold",
    "build-from-empty",
    "build-fails-midway",
    "remove-keeper",
    "adopt-existing",
    "first-task",
    "fault-version",
    "fault-step",
    "fault-worker",
    "killed-driver",
    "conflict-allocation",
    "conflict-reach",
    "reach-widened",
    "substrate-upgrade",
    "upgrade",
    "remove-tenir",
    "rebuild-from-record",
    "engine-eval",
    "agent-first",
];

pub async fn run(name: &str, cluster: &Cluster) -> anyhow::Result<()> {
    crate::keeper::forget();
    crate::packs::forget_all();
    match name {
        "argo-cd-reads-the-record" => argo_cd_reads::run(cluster).await,
        "build-from-empty" => build_from_empty::run(cluster).await,
        "build-fails-midway" => build_fails_midway::run(cluster).await,
        "hold" => hold::run(cluster).await,
        "remove-keeper" => remove_keeper::run(cluster).await,
        "adopt-existing" => adopt_existing::run(cluster).await,
        "first-task" => first_task::run_scenario(cluster).await,
        "fault-version" => fault_version::run(cluster).await,
        "fault-step" => fault_step::run(cluster).await,
        "fault-worker" => fault_worker::run(cluster).await,
        "killed-driver" => killed_driver::run(cluster).await,
        "conflict-allocation" => conflict_allocation::run(cluster).await,
        "conflict-reach" => conflict_reach::run(cluster).await,
        "reach-widened" => reach_widened::run(cluster).await,
        "remove-tenir" => remove_tenir::run(cluster).await,
        "substrate-upgrade" => substrate_upgrade::run(cluster).await,
        "upgrade" => upgrade::run(cluster).await,
        "rebuild-from-record" => rebuild_from_record::run_scenario(cluster).await,
        "engine-eval" => engine_eval::run(cluster).await,
        "agent-first" => agent_first::run(cluster).await,
        // Not among ALL: it needs a person in a Slack channel.
        "slack-live" => slack_live::run(cluster).await,
        // Not among ALL, so that a full run needs no Chrome: a release's
        // acceptance run (suite/acceptance.sh) names it after the live tests.
        "console" => console::run(cluster).await,
        // Not among ALL: it needs a person at a browser, the team's own
        // GitHub App and a model key.
        "console-live" => console_live::run(cluster).await,
        other => bail!("no scenario {other}; the scenarios are {}", ALL.join(", ")),
    }
}
