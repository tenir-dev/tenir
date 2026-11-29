// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir run <workload>` asks the keeper to start a run of the workload
//! from its CronJob, and `tenir runs <workload>` lists its recent runs with
//! their results. Both reach the keeper through a port-forward, such as
//! `kubectl -n tenir-system port-forward deploy/tenir-keeper 8080`. Until
//! Tenir signs people in, whoever may port-forward to the keeper may use them.

use std::process::ExitCode;

use anyhow::{Context, anyhow};
use serde_json::Value;
use tenir_keeper::runs::RunSummary;
use tenir_record::values::WorkloadRef;

#[derive(Debug, clap::Args)]
pub struct Run {
    /// The workload, as <team>/<name>.
    pub workload: String,
    /// The keeper's address, through a port-forward. Without it, the keeper
    /// that `tenir onboard` keeps beside the sign-in, reached through a
    /// port-forward of its own, else http://127.0.0.1:8080.
    #[arg(long, env = "TENIR_KEEPER")]
    pub keeper: Option<String>,
}

#[derive(Debug, clap::Args)]
pub struct Runs {
    /// The workload, as <team>/<name>.
    pub workload: String,
    /// The keeper's address, through a port-forward. Without it, the keeper
    /// that `tenir onboard` keeps beside the sign-in, reached through a
    /// port-forward of its own, else http://127.0.0.1:8080.
    #[arg(long, env = "TENIR_KEEPER")]
    pub keeper: Option<String>,
    /// Print the runs as JSON.
    #[arg(long)]
    pub json: bool,
}

/// The workload's runs, under the keeper's address.
fn at(workload: &str) -> anyhow::Result<String> {
    let workload = WorkloadRef::parse(workload).map_err(|e| anyhow!("{e}"))?;
    Ok(format!("/runs/{}/{}", workload.team, workload.name))
}

/// Asks the keeper, reached for as long as the answer is read.
async fn ask(
    keeper: &super::login::Keeper,
    at: &str,
    method: reqwest::Method,
) -> anyhow::Result<(reqwest::StatusCode, Value)> {
    let reached = super::login::reach(keeper).await?;
    let url = format!("{}{at}", reached.address().trim_end_matches('/'));
    let answer = reqwest::Client::new()
        .request(method, &url)
        .send()
        .await
        .with_context(|| super::login::unreached(keeper, &reached))?;
    let status = answer.status();
    Ok((status, answer.json().await.unwrap_or(Value::Null)))
}

fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")
}

/// The keeper's error, from its answer.
fn refused(status: reqwest::StatusCode, body: &Value) -> anyhow::Error {
    let why = body["error"].as_str().unwrap_or("no reason given");
    anyhow!("the keeper refused it ({status}): {why}")
}

pub fn run(args: &Run) -> anyhow::Result<ExitCode> {
    let keeper = super::login::keeper(args.keeper.as_deref())?;
    let at = at(&args.workload)?;
    let (status, body) = runtime()?.block_on(ask(&keeper, &at, reqwest::Method::POST))?;
    if !status.is_success() {
        return Err(refused(status, &body));
    }
    println!(
        "{} runs as {}; see it with tenir runs {}",
        args.workload,
        body["job"].as_str().unwrap_or("a new Job"),
        args.workload
    );
    Ok(ExitCode::SUCCESS)
}

pub fn runs(args: &Runs) -> anyhow::Result<ExitCode> {
    let keeper = super::login::keeper(args.keeper.as_deref())?;
    let at = at(&args.workload)?;
    let (status, body) = runtime()?.block_on(ask(&keeper, &at, reqwest::Method::GET))?;
    if !status.is_success() {
        return Err(refused(status, &body));
    }
    if args.json {
        println!("{}", serde_json::to_string_pretty(&body)?);
        return Ok(ExitCode::SUCCESS);
    }
    let runs: Vec<RunSummary> = serde_json::from_value(body).context("the keeper's answer")?;
    if runs.is_empty() {
        println!("{} has not run yet", args.workload);
        return Ok(ExitCode::SUCCESS);
    }
    println!(
        "{:<36} {:<26} {:<10} {:>4}  RAN FOR",
        "RUN", "STARTED", "STATE", "EXIT"
    );
    for run in &runs {
        let (exit, ran) = match &run.result {
            Some(r) => (
                r.exit_code.map_or("-".to_owned(), |c| c.to_string()),
                r.ran_for_seconds
                    .map_or(format!("{:?}", r.outcome), |s| format!("{s:.1} s")),
            ),
            None => ("-".to_owned(), String::new()),
        };
        println!(
            "{:<36} {:<26} {:<10} {exit:>4}  {ran}",
            run.job,
            run.started.as_deref().unwrap_or("-"),
            run.state
        );
    }
    Ok(ExitCode::SUCCESS)
}
