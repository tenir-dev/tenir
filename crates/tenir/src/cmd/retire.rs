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
use tenir_api::said::Said;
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
    let said = Said::retire(&record, &workload);
    println!("{}", session.open(change, &said)?);
    Ok(ExitCode::SUCCESS)
}
