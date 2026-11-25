// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir accept <team>/<name>`: commits Tenir's draft to the declaration's
//! own pull request, then approves and merges it, all in the caller's name:
//! the one from `declare/<team>/<name>`, or the one named with `--pull`,
//! opened by one of the team and holding the workload's file. The draft is
//! on Tenir's latest card on the pull request, and only what the head lacks
//! is committed: a file the person changed after the card stays theirs.
//! Everyone who pushed to the pull request is then of the team. The charter
//! lets only the workload's team accept it, and the pull request merges
//! only once the gate's app has passed its head. Another pull request on the
//! same file is left alone.

use std::process::ExitCode;

use anyhow::{Context, anyhow, bail};
use tenir_githost::{Gate, GitHost, State};
use tenir_record::values::WorkloadRef;

use super::on::On;

#[derive(Debug, clap::Args)]
pub struct Accept {
    /// The workload, as <team>/<name>.
    pub workload: String,
    /// The declaration's pull request, by its number. Without it, the open
    /// pull request from declare/<team>/<name>.
    #[arg(long = "pull", value_name = "NUMBER")]
    pub number: Option<u64>,
    /// The id of the tenir-verify app, whose check is the gate's. Without it,
    /// the record repository's variable TENIR_VERIFY_APP_ID.
    #[arg(long = "verify-app", value_name = "ID", env = "TENIR_VERIFY_APP_ID")]
    pub verify_app: Option<u64>,
    #[command(flatten)]
    pub on: On,
}

pub fn run(args: &Accept) -> anyhow::Result<ExitCode> {
    let workload = WorkloadRef::parse(&args.workload).map_err(|e| anyhow!("{e}"))?;
    let session = args.on.session()?;
    let record = session.record()?;
    tenir_api::actions::accept(&record, &session.login, &workload)?;
    let path = format!(
        "workloads/{}/{}/workload.yaml",
        workload.team, workload.name
    );
    let branch = format!("declare/{}/{}", workload.team, workload.name);
    let charter = tenir_api::actions::charter(&record)?;
    let team: Vec<String> = charter
        .people
        .teams
        .get(&workload.team)
        .map(|members| members.iter().map(ToString::to_string).collect())
        .unwrap_or_default();
    let bot = charter.bot.to_string();
    let login = session.login.as_str();
    let number = if let Some(host) = session.local() {
        session
            .block_on(async {
                let found = match args.number {
                    Some(number) => host
                        .change(&tenir_githost::ChangeRef {
                            number,
                            branch: String::new(),
                        })
                        .await?,
                    None => host
                        .find_change(&branch)
                        .await?
                        .with_context(|| format!("no pull request from {branch}"))?,
                };
                let number = found.change.number;
                if found.state != State::Open {
                    bail!("pull request #{number} is not open");
                }
                if !team.iter().any(|m| m.eq_ignore_ascii_case(&found.author)) {
                    bail!(
                        "pull request #{number} was opened by {:?}, who is not on the workload's team",
                        found.author
                    );
                }
                if !found.paths.iter().any(|p| p == &path) {
                    bail!("pull request #{number} does not hold {path}");
                }
                let comments = host.comments(&found.change).await?;
                let lacking = tenir_api::host::draft_lacking(
                    host.repository(),
                    &comments,
                    &bot,
                    &found.head,
                    &path,
                )?;
                if !lacking.is_empty() {
                    let paths: Vec<&str> = lacking.keys().map(String::as_str).collect();
                    host.push_to_change_as(&found.change, lacking.clone(), login)?;
                    println!(
                        "committed Tenir's draft to pull request #{number} in your name: {}",
                        paths.join(", ")
                    );
                }
                if found.author != login {
                    host.approve(&found.change, login)?;
                }
                let status = host.change(&found.change).await?;
                if status.gate != Gate::Passed {
                    bail!(
                        "pull request #{number} is approved, and waits on the gate: {:?}",
                        status.gate
                    );
                }
                host.merge(&found.change).await?;
                Ok(number)
            })
            .with_context(|| format!("accepting {workload}"))?
    } else {
        let github = session.github().context("a record on GitHub")?;
        session
            .block_on(tenir_githost::github::accept_as_person(
                &github.api,
                &github.owner,
                &github.repo,
                &github.token,
                &tenir_githost::github::Acceptance {
                    path: &path,
                    bot: &bot,
                    branch: &branch,
                    number: args.number,
                    authors: &team,
                    check: "tenir/verify",
                    check_app: args.verify_app,
                },
            ))
            .with_context(|| format!("accepting {workload}"))?
    };
    println!("{workload} is accepted: pull request #{number} merged");
    Ok(ExitCode::SUCCESS)
}
