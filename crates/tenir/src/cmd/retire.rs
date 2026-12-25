// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir retire <team>/<name>`: removes a workload, in its owner's name, in
//! a pull request of theirs that deletes its files. For a task, once it
//! merges, the keeper takes the workload off the platform: its AX objects
//! and its CronJob go. Tenir cannot yet take a placed agent that serves its
//! callers off the platform: its status says that its removal waits, and it
//! keeps serving. For a model it says first what goes, what comes back and
//! who still calls it.

use std::process::ExitCode;
use std::time::Duration;

use anyhow::anyhow;
use tenir_api::leaving::{self, Leaving};
use tenir_api::said::Said;
use tenir_record::values::WorkloadRef;

use super::on::On;

/// How long the keeper has to answer who still calls a model.
const PATIENCE: Duration = Duration::from_secs(15);

#[derive(Debug, clap::Args)]
pub struct Retire {
    /// The workload, as <team>/<name>.
    pub workload: String,
    /// The keeper's address, through a port-forward, for who still calls a
    /// model. Without it, the keeper that `tenir onboard` keeps beside the
    /// sign-in, reached through a port-forward of its own, else
    /// http://127.0.0.1:8080.
    #[arg(long, env = "TENIR_KEEPER")]
    pub keeper: Option<String>,
    #[command(flatten)]
    pub on: On,
}

pub fn run(args: &Retire) -> anyhow::Result<ExitCode> {
    let workload = WorkloadRef::parse(&args.workload).map_err(|e| anyhow!("{e}"))?;
    let session = args.on.session()?;
    let record = session.record()?;
    let change = tenir_api::actions::retire(&record, &session.login, &workload)?;
    let said = Said::retire(&record, &workload);
    let mut card = Vec::new();
    if leaving::is_model(&record, &workload) {
        let asked = session.block_on(asked(args.keeper.as_deref(), &workload));
        card = leaving::told(&record, &workload, asked.ok());
        println!("{}\n", card.join("\n"));
    }
    let change = leaving::on(change, &card);
    println!("{}", session.open(change, &said)?);
    Ok(ExitCode::SUCCESS)
}

/// The card as the keeper makes it, which reads who still calls the model.
async fn asked(keeper: Option<&str>, workload: &WorkloadRef) -> anyhow::Result<Vec<String>> {
    let keeper = super::login::keeper(keeper)?;
    let ask = async {
        // Open until the answer is read.
        let reached = super::login::reach(&keeper).await?;
        let address = reached.address().trim_end_matches('/');
        let url = format!("{address}/workloads/{workload}/leaving");
        let answer = reqwest::get(&url).await?.error_for_status()?;
        anyhow::Ok(answer.json::<Leaving>().await?.card)
    };
    tokio::time::timeout(PATIENCE, ask).await?
}
