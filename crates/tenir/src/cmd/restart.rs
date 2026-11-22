// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir restart-deployment`: run by the Job that follows a change of the
//! credential provider's policy, inside the cluster, with an account that may
//! get and patch that one Deployment.

use std::process::ExitCode;

use anyhow::Context;
use tenir_cluster::restart::{Restart, restart_in_cluster};

#[derive(Debug, clap::Args)]
pub struct RestartDeployment {
    #[arg(long)]
    pub namespace: String,
    #[arg(long)]
    pub name: String,
    /// Why, such as the policy's hash; stamped on the pod template.
    #[arg(long)]
    pub reason: String,
}

pub fn run(args: &RestartDeployment) -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let done = runtime
        .block_on(restart_in_cluster(
            &args.namespace,
            &args.name,
            &args.reason,
        ))
        .with_context(|| format!("restarting {}/{}", args.namespace, args.name))?;
    let what = match done {
        Restart::Restarted => "restarted",
        Restart::AlreadyFor => "already restarted",
    };
    println!(
        "deployment {}/{} {what} for {}",
        args.namespace, args.name, args.reason
    );
    Ok(ExitCode::SUCCESS)
}
