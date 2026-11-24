// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Tenir's console: pages in the cluster, next to the keeper, where whoever
//! can read the record repository signs in with GitHub and sees what Tenir
//! keeps: first what waits for them, then every workload, the platform,
//! decisions and the changelog.
//!
//! The console keeps no copy of what it shows. Each page reads the keeper
//! when it is opened, and nothing but the sessions of the people who are
//! signed in lives in its memory. It holds its tokens for the keeper and
//! the agent and the `tenir` GitHub App's client secret, and none of
//! Tenir's key, the model key or the Slack tokens.
//!
//! Text that comes from the cluster, the record or a model is text on every
//! page: the templates escape every value, and nothing they show from
//! there can link, format or run.

pub mod acts;
pub mod ask;
pub mod charts;
pub mod keeper;
mod pages;
pub mod server;
pub mod sessions;
pub mod signin;
mod view;

use std::fmt;

use tenir_record::values::ConsoleAddress;

/// A token or a secret, which never shows in a log or a page.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The value itself, for a header or a form to GitHub. Never for a log.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// The record repository on GitHub, as `owner/name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repository {
    pub owner: String,
    pub name: String,
}

impl Repository {
    /// From an address such as `https://github.com/acme/record(.git)`.
    pub fn parse(address: &str) -> Result<Self, String> {
        let path = address
            .strip_prefix("https://github.com/")
            .ok_or_else(|| format!("{address:?} is not a repository on https://github.com/"))?
            .trim_end_matches('/')
            .trim_end_matches(".git");
        let fine = |s: &str| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        };
        match path.split_once('/') {
            Some((owner, name)) if fine(owner) && fine(name) => Ok(Self {
                owner: owner.to_owned(),
                name: name.to_owned(),
            }),
            _ => Err(format!(
                "{address:?} is not a repository's address such as https://github.com/acme/record"
            )),
        }
    }

    /// Its page on GitHub.
    pub fn url(&self) -> String {
        format!("https://github.com/{}/{}", self.owner, self.name)
    }
}

impl fmt::Display for Repository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// What the console runs with: what the `tenir` pack passes it from the
/// charter's console entry and from its Secrets.
#[derive(Debug, Clone)]
pub struct Config {
    /// The cluster's name, as the record names it.
    pub cluster: String,
    /// Where people open the console, as the charter names it.
    pub address: ConsoleAddress,
    /// The charter's switch, as the pack rendered it: whether a person who
    /// is signed in may act in their own name. The keeper's reading of the
    /// charter must say so too, at each sign-in and each action.
    pub act_for_people: bool,
    /// The keeper, inside the cluster.
    pub keeper: String,
    /// The token the keeper knows the console by.
    pub keeper_token: Option<Secret>,
    /// The agent that answers questions, inside the cluster.
    pub agent: Option<String>,
    /// The token the agent knows the console by.
    pub agent_token: Option<Secret>,
    /// Where people sign in: `https://github.com`, or a stand-in.
    pub github: String,
    /// GitHub's API: `https://api.github.com`, or a stand-in.
    pub github_api: String,
    /// The team's own `tenir` GitHub App's client ID.
    pub client_id: String,
    /// That app's client secret, for the exchange of GitHub's code.
    pub client_secret: Secret,
    /// The record repository, which a person must be able to read.
    pub repository: Repository,
}

/// Serves the console on `listener` until `stop` resolves. Meanwhile, the
/// people's GitHub sign-ins are forgotten as soon as the keeper reads the
/// charter's switch as off.
pub async fn serve(
    config: Config,
    listener: tokio::net::TcpListener,
    stop: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let console = server::Console::new(config);
    let watching = tokio::spawn(server::watch_switch(console.clone()));
    let served = axum::serve(listener, server::router(console))
        .with_graceful_shutdown(stop)
        .await;
    watching.abort();
    served
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_never_prints() {
        let secret = Secret::new("ghu_abc");
        assert_eq!(format!("{secret:?}"), "Secret(…)");
        assert_eq!(secret.expose(), "ghu_abc");
    }

    #[test]
    fn the_record_repository_is_read_from_its_address() {
        let repository = Repository::parse("https://github.com/acme/lab-record.git").unwrap();
        assert_eq!(repository.to_string(), "acme/lab-record");
        assert_eq!(repository.url(), "https://github.com/acme/lab-record");
        for bad in [
            "git@github.com:acme/record.git",
            "https://github.com/acme",
            "https://github.com/acme/record/extra",
            "https://gitlab.com/acme/record",
        ] {
            assert!(Repository::parse(bad).is_err(), "{bad}");
        }
    }
}
