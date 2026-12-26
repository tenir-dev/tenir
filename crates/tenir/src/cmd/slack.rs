// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir slack` runs Tenir's Slack process, inside the cluster: it keeps a
//! socket to the team's own Slack app, posts the keeper's matters in the
//! channels the charter names, and answers mentions there. `tenir slack
//! manifest` prints the manifest that the team creates its Slack app from.
//!
//! It holds the Slack app's two tokens and nothing else of the cluster's:
//! not Tenir's key, and not the model key.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use tenir_slack::answers::{Agent, Answers, NoModel};
use tenir_slack::api::{Slack as SlackApi, Token};
use tenir_slack::keeper::Keeper;
use tenir_slack::ledger::InFile;
use tenir_slack::mention::Mentions;
use tenir_slack::process::Process;
use tenir_slack::socket::Stopped;

const MANIFEST: &str = include_str!("../../assets/slack/manifest.yaml");

#[derive(Debug, clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct Slack {
    #[command(subcommand)]
    pub command: Option<SlackCommand>,
    #[command(flatten)]
    pub run: Run,
}

#[derive(Debug, clap::Subcommand)]
pub enum SlackCommand {
    /// Print the manifest to create Tenir's Slack app from.
    Manifest,
}

#[derive(Debug, clap::Args)]
pub struct Run {
    /// The keeper, inside the cluster.
    #[arg(long, env = "TENIR_KEEPER", default_value = "http://tenir-keeper:8080")]
    pub keeper: String,
    /// The agent that answers with a model. Without it, a mention gets the
    /// plain status.
    #[arg(long, env = "TENIR_AGENT")]
    pub agent: Option<String>,
    /// The directory of the mounted Secret that holds `bot-token` and
    /// `app-token`, and optionally `keeper-token` and `agent-token`. Each
    /// is also read from TENIR_SLACK_BOT_TOKEN, TENIR_SLACK_APP_TOKEN,
    /// TENIR_SLACK_KEEPER_TOKEN and TENIR_AGENT_TOKEN when those are set.
    #[arg(
        long,
        env = "TENIR_SLACK_TOKENS",
        default_value = "/var/run/secrets/tenir/slack"
    )]
    pub tokens: PathBuf,
    /// Where the ledger of posted messages is kept.
    #[arg(
        long,
        env = "TENIR_SLACK_LEDGER",
        default_value = "/var/lib/tenir/slack/ledger.json"
    )]
    pub ledger: PathBuf,
    /// How often the channels are brought in step with the keeper.
    #[arg(long, env = "TENIR_SLACK_SECONDS", default_value_t = 10)]
    pub every: u64,
    /// The client ID of the team's own `tenir` GitHub App, for people who
    /// act from Slack in their own name where the charter allows it.
    /// Without it, nobody acts from Slack.
    #[arg(long, env = "TENIR_GITHUB_CLIENT_ID")]
    pub github_client_id: Option<String>,
    /// The record repository, such as `https://github.com/acme/record`.
    #[arg(
        long,
        value_name = "URL",
        alias = "repository",
        env = "TENIR_REPOSITORY"
    )]
    pub record: Option<String>,
    /// GitHub, where people sign in.
    #[arg(long, default_value = "https://github.com")]
    pub github: String,
    /// GitHub's API, where people act.
    #[arg(long, default_value = "https://api.github.com")]
    pub github_api: String,
}

/// `owner` and `name` from a repository's address.
fn owner_and_name(repository: &str) -> anyhow::Result<(String, String)> {
    let path = repository
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .rsplitn(3, '/')
        .take(2)
        .collect::<Vec<_>>();
    match path.as_slice() {
        [name, owner] if !name.is_empty() && !owner.is_empty() && !owner.contains(':') => {
            Ok(((*owner).to_owned(), (*name).to_owned()))
        }
        _ => bail!(
            "{repository:?} is not a repository's address such as https://github.com/acme/record"
        ),
    }
}

pub fn run(args: &Slack) -> anyhow::Result<ExitCode> {
    match args.command {
        Some(SlackCommand::Manifest) => {
            print!("{MANIFEST}");
            Ok(ExitCode::SUCCESS)
        }
        None => serve(&args.run),
    }
}

/// A token from its variable, or else from its file in the Secret.
fn token(dir: &Path, file: &str, variable: &str) -> anyhow::Result<Option<Token>> {
    if let Ok(value) = std::env::var(variable)
        && !value.trim().is_empty()
    {
        return Ok(Some(Token::new(value.trim())));
    }
    let path = dir.join(file);
    match std::fs::read_to_string(&path) {
        Ok(value) if !value.trim().is_empty() => Ok(Some(Token::new(value.trim()))),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

fn serve(args: &Run) -> anyhow::Result<ExitCode> {
    let Some(bot) = token(&args.tokens, "bot-token", "TENIR_SLACK_BOT_TOKEN")? else {
        bail!(
            "the Slack app's bot token is missing: set TENIR_SLACK_BOT_TOKEN, or mount it as {}",
            args.tokens.join("bot-token").display()
        );
    };
    let Some(app) = token(&args.tokens, "app-token", "TENIR_SLACK_APP_TOKEN")? else {
        bail!(
            "the Slack app's app-level token is missing: set TENIR_SLACK_APP_TOKEN, or mount it as {}",
            args.tokens.join("app-token").display()
        );
    };
    let keeper_token = token(&args.tokens, "keeper-token", "TENIR_SLACK_KEEPER_TOKEN")?;
    let agent_token = token(&args.tokens, "agent-token", "TENIR_AGENT_TOKEN")?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let stopped = runtime.block_on(async {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
            .context("the HTTP client")?;
        let slack = SlackApi::new(http.clone(), bot, Some(app));
        let me = slack
            .who_am_i()
            .await
            .context("asking Slack who the app is")?;
        eprintln!(
            "tenir slack {} listens as {} in team {}, with the keeper at {} and {}",
            env!("CARGO_PKG_VERSION"),
            me.user_id,
            me.team,
            args.keeper,
            args.agent.as_deref().map_or_else(
                || "no model".to_owned(),
                |agent| format!("the agent at {agent}")
            )
        );
        let keeper = Keeper::new(http.clone(), &args.keeper, keeper_token);
        let answers: Arc<dyn Answers> = match &args.agent {
            // An answer can take minutes: the agent gets its own client.
            Some(agent) => Arc::new(Agent::new(
                reqwest::Client::builder()
                    .connect_timeout(Duration::from_secs(10))
                    .timeout(Duration::from_secs(600))
                    .build()
                    .context("the agent's HTTP client")?,
                agent,
                agent_token,
            )),
            None => Arc::new(NoModel {
                keeper: keeper.clone(),
            }),
        };
        if let Some(dir) = args.ledger.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
        }
        let people = match (&args.github_client_id, &args.record) {
            (Some(client_id), Some(repository)) => {
                let (owner, repo) = owner_and_name(repository)?;
                Some(tenir_slack::people::People::new(
                    slack.clone(),
                    keeper.clone(),
                    Arc::new(tenir_slack::people::GitHubHands {
                        api: args.github_api.clone(),
                        owner,
                        repo,
                        card_check: tenir_api::card::card_check(super::packs()?),
                    }),
                    tenir_slack::people::SignInAt {
                        github: args.github.clone(),
                        api: args.github_api.clone(),
                        client_id: client_id.clone(),
                    },
                    Duration::from_secs(180),
                ))
            }
            _ => None,
        };
        let inbox = Arc::new(std::sync::Mutex::new(Vec::new()));
        let desk = Arc::new(tenir_slack::asks::Desk {
            keeper: keeper.clone(),
            inbox: inbox.clone(),
            people: people
                .clone()
                .map(|p| p as Arc<dyn tenir_slack::asks::ActsForPeople>),
        });
        let mentions = Arc::new(Mentions::new(
            slack.clone(),
            me,
            answers,
            Some(desk),
            Arc::new(tokio::sync::RwLock::new(Default::default())),
        ));
        let process = Process {
            slack,
            keeper,
            keep: Arc::new(InFile {
                path: args.ledger.clone(),
            }),
            mentions,
            clicks: people.map(|p| p as Arc<dyn tenir_slack::process::Clicks>),
            inbox,
            every: Duration::from_secs(args.every.max(1)),
        };
        anyhow::Ok(process.run().await)
    })?;
    match stopped {
        Stopped::Disabled => bail!("Socket Mode was switched off in the Slack app's settings"),
        Stopped::TokenRevoked => bail!("Slack no longer accepts the app's tokens"),
        Stopped::Unheard => bail!("the Slack process stopped taking events"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repository_s_address_gives_its_owner_and_name() {
        for address in [
            "https://github.com/acme/record",
            "https://github.com/acme/record.git",
            "https://github.com/acme/record/",
        ] {
            assert_eq!(
                owner_and_name(address).unwrap(),
                ("acme".into(), "record".into()),
                "{address}"
            );
        }
        assert!(owner_and_name("record").is_err());
    }

    #[test]
    fn the_manifest_asks_for_four_permissions_and_a_socket() {
        let manifest: serde_json::Value = serde_saphyr::from_str(MANIFEST).unwrap();
        let scopes = &manifest["oauth_config"]["scopes"]["bot"];
        assert_eq!(
            scopes,
            &serde_json::json!([
                "app_mentions:read",
                "chat:write",
                "channels:history",
                "groups:history"
            ])
        );
        assert_eq!(manifest["settings"]["socket_mode_enabled"], true);
        assert_eq!(
            manifest["settings"]["event_subscriptions"]["bot_events"],
            serde_json::json!(["app_mention"])
        );
        assert_eq!(manifest["features"]["app_home"]["home_tab_enabled"], false);
        assert_eq!(manifest["display_information"]["name"], "tenir-dev");
    }
}
