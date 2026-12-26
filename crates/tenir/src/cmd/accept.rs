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
//! only once the gate's app has passed its head. On GitHub it waits for the
//! gate's verdict on the head it leaves, unless `--no-wait` says not to.
//! Another pull request on the same file is left alone.

use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use tenir_githost::github::{Accepted, Wait};
use tenir_githost::{Gate, GitHost, State};
use tenir_record::values::WorkloadRef;

use super::on::Anywhere;

#[derive(Debug, clap::Args)]
pub struct Accept {
    /// The workload, as <team>/<name>.
    pub workload: String,
    /// The declaration's pull request, by its number. Without it, the open
    /// pull request from declare/<team>/<name>.
    #[arg(long = "pull", value_name = "NUMBER")]
    pub number: Option<u64>,
    /// The id of the tenir-verify app, whose check is the gate's. Without it,
    /// TENIR_VERIFY_APP_ID, else the one that `tenir onboard` keeps for the
    /// cluster, else the record repository's variable of the same name. With
    /// --cluster, the cluster's own comes before the shell's variable.
    #[arg(long = "verify-app", value_name = "ID")]
    pub verify_app: Option<u64>,
    /// Do not wait for the gate's verdict: leave the pull request approved
    /// and open when the gate has not passed it yet, and run tenir accept
    /// again once it has.
    #[arg(long)]
    pub no_wait: bool,
    #[command(flatten)]
    pub at: Anywhere,
}

impl Accept {
    /// The gate's app: the one given, or the one `known` for the cluster.
    fn gate_app(&self, known: Option<u64>) -> anyhow::Result<Option<u64>> {
        if self.verify_app.is_some() || (self.at.cluster.is_some() && known.is_some()) {
            return Ok(self.verify_app.or(known));
        }
        let Some(set) = super::known::variable(VERIFY_APP) else {
            return Ok(known);
        };
        let id = set
            .trim()
            .parse()
            .map_err(|_| anyhow!("{VERIFY_APP} is {set:?}, and an app's ID is a number"))?;
        Ok(Some(id))
    }
}

/// The variable that names the gate's app.
pub const VERIFY_APP: &str = "TENIR_VERIFY_APP_ID";

/// How long `tenir accept` waits for the gate's verdict at most. A run of
/// the gate takes under a minute, and its job may take fifteen.
const WAIT: Duration = Duration::from_secs(20 * 60);

/// How often it reads the gate's check while it waits.
const EVERY: Duration = Duration::from_secs(5);

/// Exits with 0 when the pull request is merged, with 1 when the gate
/// failed it or it cannot be accepted, and with 2 when it is approved and
/// the gate gave no verdict in time.
pub fn run(args: &Accept) -> anyhow::Result<ExitCode> {
    let workload = WorkloadRef::parse(&args.workload).map_err(|e| anyhow!("{e}"))?;
    let session = args.at.session()?;
    let record = &session.record;
    tenir_api::actions::accept(record, &session.login, &workload)?;
    let path = format!(
        "workloads/{}/{}/workload.yaml",
        workload.team, workload.name
    );
    let branch = format!("declare/{}/{}", workload.team, workload.name);
    let charter = tenir_api::actions::charter(record)?;
    let team: Vec<String> = charter
        .people
        .teams
        .get(&workload.team)
        .map(|members| members.iter().map(ToString::to_string).collect())
        .unwrap_or_default();
    let bot = charter.bot.to_string();
    let login = session.login.as_str();
    let folder = format!("workloads/{}/{}", workload.team, workload.name);
    let check = tenir_api::card::card_check(super::packs()?);
    // Says again over main as it is what the card says that rests on the
    // other workloads, and says so when it still holds.
    let holds = |on: &tenir_githost::drafted::CardOnMain<'_>| -> Result<(), tenir_githost::drafted::NotSaid> {
        check(on)?;
        println!("{}", tenir_githost::drafted::card_holds_words(on.moved));
        Ok(())
    };
    let accepted = if let Some(host) = session.local() {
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
                // Main may have moved since the declaration: main is brought
                // into it first, in the person's name, so that the gate
                // judges the declaration's own changes over main as it is,
                // and not their undoing. A conflict stops here, with the
                // checkout as it was.
                let found = if host.bring_main_as(&found.change, login)? {
                    host.comment_as(
                        &found.change,
                        login,
                        &tenir_githost::drafted::brought_main_words(login),
                    )?;
                    println!("brought main into pull request #{number} in your name");
                    host.change(&found.change).await?
                } else {
                    found
                };
                let comments = host.comments(&found.change).await?;
                // What the card says was made on main as it was then: where
                // main moved since in the charter, or in the team's other
                // workloads so that the card no longer says the truth,
                // Tenir posts a new card, and the person accepts that one.
                let main = host.head().await?;
                let (at_head, _) =
                    tenir_record::Snapshot::from_git(host.repository(), &found.head.0)?;
                let answers = tenir_githost::drafted::Answers {
                    comments: &comments,
                    bot: &bot,
                };
                let card = answers.card(&folder, at_head.files.get(&path).map(Vec::as_slice));
                if let Some((card, card_main)) = card
                    .and_then(|c| Some((c, tenir_githost::drafted::card_main(&c.body)?)))
                    .filter(|(_, card_main)| *card_main != main)
                {
                    let moved = tenir_githost::repo::run(
                        host.repository(),
                        &["diff", "--name-only", &card_main.0, &main.0],
                    )?;
                    let paths: Vec<String> = moved
                        .lines()
                        .filter(|p| tenir_githost::drafted::card_reads(p, &path))
                        .map(str::to_owned)
                        .collect();
                    if tenir_githost::drafted::charter_moved(&paths) {
                        bail!(tenir_githost::drafted::card_moved_words(number, &paths));
                    }
                    if !paths.is_empty() {
                        let (on_main, _) =
                            tenir_record::Snapshot::from_git(host.repository(), &main.0)?;
                        holds(&tenir_githost::drafted::CardOnMain {
                            card: &card.body,
                            main: &on_main.files,
                            head: &at_head.files,
                            folder: &folder,
                            author: &found.author,
                            moved: &paths,
                        })
                        .map_err(|what| anyhow!(what.words(number, &paths)))?;
                    }
                }
                let lacking = tenir_api::host::draft_lacking(
                    host.repository(),
                    &comments,
                    &bot,
                    &found.head,
                    &path,
                )?;
                if !lacking.is_empty() {
                    let paths: Vec<&str> = lacking.keys().map(String::as_str).collect();
                    host.push_to_change_on(&found.change, lacking.clone(), login, &found.head)?;
                    println!(
                        "committed Tenir's draft to pull request #{number} in your name: {}",
                        paths.join(", ")
                    );
                }
                if found.author != login {
                    host.approve(&found.change, login)?;
                }
                // The gate here judges as the pull request is read, so
                // there is nothing to wait for.
                let status = host.change(&found.change).await?;
                match status.gate {
                    Gate::Passed => {}
                    Gate::Failed { summary } if !args.no_wait => {
                        return Ok(Accepted::Failed {
                            number,
                            report: summary,
                        });
                    }
                    Gate::Failed { summary } => bail!(
                        "pull request #{number} is approved, and the gate failed: {summary}"
                    ),
                    Gate::Pending => {
                        return Err(tenir_api::Waits(format!(
                            "pull request #{number} is approved, and waits on the gate"
                        ))
                        .into());
                    }
                }
                // Tenir may have answered again since the draft was read.
                tenir_api::host::still_accepted(
                    host.repository(),
                    &comments,
                    &host.comments(&found.change).await?,
                    &bot,
                    &status.head,
                    &path,
                )?;
                host.merge(&found.change).await?;
                Ok(Accepted::Merged(number))
            })
            .with_context(|| format!("accepting {workload}"))?
    } else {
        let github = session.github().context("a record on GitHub")?;
        let acceptance = tenir_githost::github::Acceptance {
            path: &path,
            bot: &bot,
            branch: &branch,
            number: args.number,
            authors: &team,
            check: "tenir/verify",
            check_app: args.gate_app(session.verify_app)?,
            card_holds: &holds,
        };
        let accepted = if args.no_wait {
            session
                .block_on(tenir_githost::github::accept_as_person(
                    &github.api,
                    &github.owner,
                    &github.repo,
                    &github.token,
                    &acceptance,
                ))
                .map(Accepted::Merged)
        } else {
            session.block_on(tenir_githost::github::accept_as_person_waiting(
                &github.api,
                &github.owner,
                &github.repo,
                &github.token,
                &acceptance,
                &Wait {
                    workflow: "tenir-verify.yml",
                    within: WAIT,
                    every: EVERY,
                    say: &|line| eprintln!("{line}"),
                },
            ))
        };
        accepted.with_context(|| format!("accepting {workload}"))?
    };
    match accepted {
        Accepted::Merged(number) => {
            println!("{workload} is accepted: pull request #{number} merged");
            Ok(ExitCode::SUCCESS)
        }
        Accepted::Failed { number, report } => {
            println!(
                "{workload} is not accepted: the gate failed pull request #{number}, which stays open and approved.\n\n{report}"
            );
            Ok(ExitCode::from(super::exit::FAILED))
        }
    }
}
