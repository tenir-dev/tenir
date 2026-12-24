// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir console` runs Tenir's console, inside the cluster, next to the
//! keeper: the pages where whoever can read the record repository signs in
//! with GitHub and sees what Tenir keeps. The `tenir` pack runs it when the
//! charter names a console, and passes it the charter's entry.
//!
//! It holds its tokens for the keeper and the agent and the `tenir` app's
//! client secret, from mounted Secrets, and nothing else of the cluster's:
//! not Tenir's key, the model key or the Slack tokens.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, bail};
use tenir_console::{Config, Repository, Secret};
use tenir_record::values::ConsoleAddress;

#[derive(Debug, clap::Args)]
pub struct Console {
    /// Where the console listens, for ops' ingress or a port-forward.
    #[arg(long, env = "TENIR_CONSOLE_LISTEN", default_value = "0.0.0.0:8070")]
    pub listen: SocketAddr,
    /// Where people open the console, as the charter's console entry names
    /// it: GitHub sends them back to its `/github/callback`.
    #[arg(long, env = "TENIR_CONSOLE_ADDRESS")]
    pub address: String,
    /// Whether people may act in their own name, as the charter's console
    /// entry says. The keeper's reading of the charter must say so too.
    #[arg(
        long,
        env = "TENIR_CONSOLE_ACT_FOR_PEOPLE",
        default_value = "false",
        action = clap::ArgAction::Set
    )]
    pub act_for_people: bool,
    /// The cluster's name, as the record names it.
    #[arg(long, env = "TENIR_CLUSTER")]
    pub cluster: String,
    /// The record repository, such as `https://github.com/acme/record`.
    /// Only a person who can read it gets a session.
    #[arg(
        long,
        value_name = "URL",
        alias = "repository",
        env = "TENIR_REPOSITORY"
    )]
    pub record: String,
    /// The keeper, inside the cluster.
    #[arg(long, env = "TENIR_KEEPER", default_value = "http://tenir-keeper:8080")]
    pub keeper: String,
    /// The agent that answers questions with a model. Without it, the ask
    /// box says that no model is set up.
    #[arg(long, env = "TENIR_AGENT")]
    pub agent: Option<String>,
    /// The directory of the mounted Secrets: `client-secret`, the `tenir`
    /// app's client secret, and `keeper-token` and `agent-token`, by which
    /// the keeper and the agent know the console. Each is also read from
    /// TENIR_CONSOLE_CLIENT_SECRET, TENIR_CONSOLE_KEEPER_TOKEN and
    /// TENIR_CONSOLE_AGENT_TOKEN when those are set.
    #[arg(
        long,
        env = "TENIR_CONSOLE_TOKENS",
        default_value = "/var/run/secrets/tenir/console"
    )]
    pub tokens: PathBuf,
    /// The client ID of the team's own `tenir` GitHub App, which signs
    /// people in.
    #[arg(long, env = "TENIR_GITHUB_CLIENT_ID")]
    pub github_client_id: String,
    /// GitHub, where people sign in.
    #[arg(long, env = "TENIR_GITHUB", default_value = "https://github.com")]
    pub github: String,
    /// GitHub's API.
    #[arg(
        long,
        env = "TENIR_GITHUB_API",
        default_value = "https://api.github.com"
    )]
    pub github_api: String,
}

/// A secret from its variable, or else from its file in the Secret.
fn secret(dir: &Path, file: &str, variable: &str) -> anyhow::Result<Option<Secret>> {
    if let Ok(value) = std::env::var(variable)
        && !value.trim().is_empty()
    {
        return Ok(Some(Secret::new(value.trim())));
    }
    let path = dir.join(file);
    match std::fs::read_to_string(&path) {
        Ok(value) if !value.trim().is_empty() => Ok(Some(Secret::new(value.trim()))),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn run(args: &Console) -> anyhow::Result<ExitCode> {
    let address = ConsoleAddress::parse(&args.address)
        .map_err(|e| anyhow::anyhow!("TENIR_CONSOLE_ADDRESS: {e}"))?;
    let repository =
        Repository::parse(&args.record).map_err(|e| anyhow::anyhow!("TENIR_REPOSITORY: {e}"))?;
    let Some(client_secret) = secret(&args.tokens, "client-secret", "TENIR_CONSOLE_CLIENT_SECRET")?
    else {
        bail!(
            "the tenir app's client secret is missing: ops put it into the Secret tenir-console, or set TENIR_CONSOLE_CLIENT_SECRET; it is mounted as {}",
            args.tokens.join("client-secret").display()
        );
    };
    let config = Config {
        cluster: args.cluster.clone(),
        address,
        act_for_people: args.act_for_people,
        keeper: args.keeper.clone(),
        keeper_token: secret(&args.tokens, "keeper-token", "TENIR_CONSOLE_KEEPER_TOKEN")?,
        agent: args.agent.clone(),
        agent_token: secret(&args.tokens, "agent-token", "TENIR_CONSOLE_AGENT_TOKEN")?,
        github: args.github.clone(),
        github_api: args.github_api.clone(),
        client_id: args.github_client_id.clone(),
        client_secret,
        repository,
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind(args.listen)
            .await
            .with_context(|| format!("listening on {}", args.listen))?;
        eprintln!(
            "tenir console {} on {}, for people who open {}",
            env!("CARGO_PKG_VERSION"),
            args.listen,
            config.address
        );
        tenir_console::serve(config, listener, super::stopped())
            .await
            .context("serving")?;
        anyhow::Ok(ExitCode::SUCCESS)
    })
}
