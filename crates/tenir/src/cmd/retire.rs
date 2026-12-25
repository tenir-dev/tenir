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

use anyhow::{Context as _, anyhow, bail};
use tenir_api::leaving::{self, Leaving};
use tenir_api::said::Said;
use tenir_record::values::WorkloadRef;

use super::on::Anywhere;
use super::reach::At;

/// How long the keeper has to answer who still calls a model.
const PATIENCE: Duration = Duration::from_secs(15);

#[derive(Debug, clap::Args)]
pub struct Retire {
    /// The workload, as <team>/<name>.
    pub workload: String,
    /// The keeper's address, through a port-forward of yours, for who still
    /// calls a model. Without it, TENIR_KEEPER, else the cluster's keeper
    /// through a port-forward of the command's own, else
    /// http://127.0.0.1:8080.
    #[arg(long, value_name = "URL")]
    pub keeper: Option<String>,
    #[command(flatten)]
    pub at: Anywhere,
}

pub fn run(args: &Retire) -> anyhow::Result<ExitCode> {
    let workload = WorkloadRef::parse(&args.workload).map_err(|e| anyhow!("{e}"))?;
    let session = args.at.session()?;
    let change = tenir_api::actions::retire(&session.record, &session.login, &workload)?;
    let said = Said::retire(&session.record, &workload);
    let mut card = Vec::new();
    if leaving::is_model(&session.record, &workload) {
        let asked = session.block_on(asked(args, session.cluster(), &workload));
        if let Err(why) = &asked {
            eprintln!("Who still calls {workload} is not known: {why:#}.");
        }
        card = leaving::told(&session.record, &workload, asked.ok());
        println!("{}\n", card.join("\n"));
    }
    session.open(leaving::on(change, &card), &said)
}

/// The card as the keeper of the record's cluster makes it, which reads who
/// still calls the model. Another cluster's keeper would count the calls of
/// another model of that name.
async fn asked(
    args: &Retire,
    cluster: Option<&str>,
    workload: &WorkloadRef,
) -> anyhow::Result<Vec<String>> {
    let at = At {
        cluster: args.at.cluster.clone(),
        keeper: args.keeper.clone(),
    };
    let meant = at.meant_for(cluster.context("the record has no charter")?)?;
    let ask = async {
        // Open until the answer is read.
        let keeper = meant.reach().await?;
        let at = format!("/workloads/{workload}/leaving");
        let (status, answer) = keeper.ask(reqwest::Method::GET, &at).await?;
        if !status.is_success() {
            bail!("the keeper answered {status}");
        }
        anyhow::Ok(serde_json::from_value::<Leaving>(answer)?.card)
    };
    tokio::time::timeout(PATIENCE, ask).await.map_err(|_| {
        anyhow!(
            "the keeper gave no answer in {} seconds",
            PATIENCE.as_secs()
        )
    })?
}
