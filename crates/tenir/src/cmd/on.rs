// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Where a command acts and who acts: on the record repository on GitHub,
//! as the person `tenir login` signed in, or on a record on this machine,
//! as Tenir's local Git host keeps it for the suite, as `--as` names them.

use std::path::PathBuf;

use anyhow::Context;
use tenir_api::host::{self, GitHub};
use tenir_api::said::Said;
use tenir_githost::NewChange;
use tenir_githost::local::LocalHost;
use tenir_record::Snapshot;
use tenir_record::values::Login;

#[derive(Debug, Clone, clap::Args)]
pub struct On {
    /// Who you are, on a record on this machine, or with a token set on
    /// purpose for automation. Otherwise, the person `tenir login` signed in.
    #[arg(long = "as", value_name = "LOGIN")]
    pub login: Option<String>,
    /// The record repository on GitHub, as owner/name. Without it, the one
    /// that `tenir onboard` keeps beside the sign-in.
    #[arg(long, env = "TENIR_RECORD_REPOSITORY")]
    pub repo: Option<String>,
    /// GitHub's API.
    #[arg(long, default_value = "https://api.github.com")]
    pub api: String,
    /// A GitHub token set on purpose, for automation, with --as.
    #[arg(long, env = "TENIR_GITHUB_TOKEN", hide_env_values = true)]
    pub token: Option<String>,
    /// A record repository on this machine, as Tenir's local Git host keeps
    /// it for the suite, instead of one on GitHub.
    #[arg(long, value_name = "DIR", conflicts_with = "repo")]
    pub local: Option<PathBuf>,
}

enum Host {
    Local(Box<LocalHost>),
    GitHub(GitHub),
}

pub struct Session {
    pub login: Login,
    host: Host,
    runtime: tokio::runtime::Runtime,
}

impl On {
    pub fn session(&self) -> anyhow::Result<Session> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("starting the async runtime")?;
        if let Some(root) = &self.local {
            let login = super::person::local(self.login.as_deref())?;
            let host = super::declare::local_host(root, login.as_str())?;
            return Ok(Session {
                login,
                host: Host::Local(Box::new(host)),
                runtime,
            });
        }
        let repo = super::login::record(self.repo.as_deref())?;
        let (login, token) = runtime.block_on(super::person::github(
            &self.api,
            self.login.as_deref(),
            self.token.as_deref(),
        ))?;
        let host = GitHub::new(&self.api, &repo, &token)?;
        Ok(Session {
            login,
            host: Host::GitHub(host),
            runtime,
        })
    }
}

impl Session {
    pub fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    /// The record on main, as far as the actions read it.
    pub fn record(&self) -> anyhow::Result<Snapshot> {
        match &self.host {
            Host::Local(local) => self.block_on(host::local_record(local)),
            Host::GitHub(github) => self.block_on(github.record()),
        }
    }

    /// Opens the change in the person's name, and says what is so then. On
    /// this machine it merges once the gate has passed, so it is done. On
    /// GitHub nothing has changed yet: the person merges it once the gate
    /// has passed, since Tenir merges only its own pull requests.
    pub fn open(&self, change: NewChange, said: &Said) -> anyhow::Result<String> {
        let lines = match &self.host {
            Host::Local(local) => {
                let opened = self.block_on(host::open_local(local, self.login.as_str(), change))?;
                said.merged(opened.number, None)
            }
            Host::GitHub(github) => {
                let opened = self.block_on(github.open(self.login.as_str(), &change))?;
                let mut lines = said.asked(opened.number, opened.url.as_deref());
                lines.extend(self.block_on(github.gate_stands_still()));
                lines
            }
        };
        Ok(lines.join("\n"))
    }

    /// Opens the change in the person's name, and leaves it open.
    pub fn open_only(&self, change: NewChange) -> anyhow::Result<String> {
        match &self.host {
            Host::Local(local) => {
                let number = host::open_only_local(local, self.login.as_str(), change)?;
                Ok(format!("pull request #{number}"))
            }
            Host::GitHub(github) => {
                let opened = self.block_on(github.open(self.login.as_str(), &change))?;
                let still = self
                    .block_on(github.gate_stands_still())
                    .map(|why| format!("\n{why}"))
                    .unwrap_or_default();
                Ok(format!(
                    "pull request #{}: {}{still}",
                    opened.number,
                    opened.url.unwrap_or_default()
                ))
            }
        }
    }

    /// The local host, for what only it does.
    pub fn local(&self) -> Option<&LocalHost> {
        match &self.host {
            Host::Local(local) => Some(local),
            Host::GitHub(_) => None,
        }
    }

    pub fn github(&self) -> Option<&GitHub> {
        match &self.host {
            Host::GitHub(github) => Some(github),
            Host::Local(_) => None,
        }
    }
}
