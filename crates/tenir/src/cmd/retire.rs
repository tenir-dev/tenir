// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir retire <team>/<name>`: removes a workload, in its owner's name, in
//! a pull request of theirs that deletes its files. For a task, once it
//! merges, the keeper takes the workload off the platform: its AX objects
//! and its CronJob go. Tenir cannot yet take a placed agent that serves its
//! callers off the platform: its status says that its removal waits, and it
//! keeps serving.

use std::process::ExitCode;

use anyhow::anyhow;
use tenir_record::values::WorkloadRef;

use super::on::On;

#[derive(Debug, clap::Args)]
pub struct Retire {
    /// The workload, as <team>/<name>.
    pub workload: String,
    #[command(flatten)]
    pub on: On,
}

pub fn run(args: &Retire) -> anyhow::Result<ExitCode> {
    let workload = WorkloadRef::parse(&args.workload).map_err(|e| anyhow!("{e}"))?;
    let session = args.on.session()?;
    let record = session.record()?;
    let change = tenir_api::actions::retire(&record, &session.login, &workload)?;
    let opened = session.open(change)?;
    if tenir_api::actions::serves_placed(&record, &workload) {
        println!(
            "{workload} is an agent that serves its callers, and Tenir cannot yet take a placed agent off the platform: once this merges it stays placed and keeps serving, and its status says its removal waits for retiring to be built: {opened}"
        );
    } else {
        println!("{workload} is retired: {opened}");
    }
    Ok(ExitCode::SUCCESS)
}
