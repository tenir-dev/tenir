// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Where a command acts and who acts: on the record repository on GitHub,
//! as the person `tenir login` signed in, or on a record in a folder, as
//! Tenir's local Git host keeps it for the suite, as `--as` names them.
//!
//! A command that changes something says which record and which cluster it
//! acts on before it does, and stops when the record's charter is another
//! cluster's than the one meant.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, bail};
use tenir_api::host::{self, GitHub};
use tenir_api::said::Said;
use tenir_githost::NewChange;
use tenir_githost::local::LocalHost;
use tenir_record::Snapshot;
use tenir_record::values::Login;

use super::known::{self, Clusters, Known};
use super::login::Whose;

/// The variable that names the record repository.
pub const RECORD: &str = "TENIR_RECORD_REPOSITORY";

#[derive(Debug, Clone, clap::Args)]
pub struct On {
    /// Who you are, on a record in a folder, or with a token set on
    /// purpose for automation. Otherwise, the person `tenir login` signed in.
    #[arg(long = "as", value_name = "LOGIN")]
    pub login: Option<String>,
    /// The record repository on GitHub. Without it, TENIR_RECORD_REPOSITORY,
    /// else the cluster's, which `tenir onboard` keeps beside the sign-in.
    #[arg(long, value_name = "OWNER/NAME", alias = "repo")]
    pub record: Option<String>,
    /// GitHub's API.
    #[arg(long, default_value = "https://api.github.com")]
    pub api: String,
    /// A GitHub token set on purpose, for automation, with --as.
    #[arg(long, env = "TENIR_GITHUB_TOKEN", hide_env_values = true)]
    pub token: Option<String>,
    /// A folder that holds the record, as Tenir's local Git host keeps it
    /// for the suite, instead of one on GitHub.
    #[arg(
        long,
        value_name = "FOLDER",
        alias = "local",
        conflicts_with = "record"
    )]
    pub dir: Option<PathBuf>,
}

/// As [`On`], for a command that can leave the cluster out.
#[derive(Debug, Clone, clap::Args)]
pub struct Anywhere {
    /// The cluster, by its name in the record: one that this machine knows,
    /// as tenir whoami lists them. Without it, the one that a command goes
    /// to when it names none.
    #[arg(long)]
    pub cluster: Option<String>,
    #[command(flatten)]
    pub on: On,
}

impl Anywhere {
    pub fn session(&self) -> anyhow::Result<Session> {
        self.on.session(self.cluster.as_deref())
    }
}

enum Host {
    Local(Box<LocalHost>),
    GitHub(GitHub),
}

/// A person at work on one cluster's part of a record.
pub struct Session {
    pub login: Login,
    /// The record on main, as far as the actions read it, with the charter
    /// of the cluster that is meant and no other.
    pub record: Snapshot,
    /// The `tenir-verify` app's ID, when this machine knows it.
    pub verify_app: Option<u64>,
    host: Host,
    runtime: tokio::runtime::Runtime,
}

/// The record repository as `owner/name`, from that or from its address on
/// GitHub.
pub fn repository(given: &str) -> anyhow::Result<String> {
    let trimmed = given.trim_end_matches('/').trim_end_matches(".git");
    let name = trimmed.split_once("://").map_or(trimmed, |(_, rest)| {
        rest.split_once('/').map_or(rest, |(_, name)| name)
    });
    let is_name = |part: &str| {
        !part.is_empty()
            && !part.starts_with('.')
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    match name.split_once('/') {
        Some((owner, repo)) if is_name(owner) && is_name(repo) => Ok(name.to_owned()),
        _ if std::path::Path::new(given).is_dir() => {
            bail!(
                "{given} is a folder: --dir names a folder that holds a record, and --record the repository on GitHub, as owner/name"
            )
        }
        _ => bail!("{given:?} is no repository on GitHub: --record takes it as owner/name"),
    }
}

/// That `dir` is a folder, for a command that reads the record in one.
pub fn folder(dir: &std::path::Path) -> anyhow::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let given = dir.display();
    if repository(&given.to_string()).is_ok() {
        bail!(
            "there is no folder {given}: --dir names a folder that holds the record, such as a clone of the repository"
        );
    }
    bail!("there is no folder {given}")
}

/// A record that may be the one meant.
struct Place {
    record: String,
    /// The cluster this machine knows it by.
    known: Option<Known>,
    /// The variable that named it.
    from: Option<&'static str>,
}

/// The record was read, and its charters are other clusters' than the one
/// meant.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct OtherClusters(String);

/// The charter meant in `record`, alone in it; else why there is none.
fn only(record: &mut Snapshot, meant: Option<&str>, whose: &str) -> anyhow::Result<String> {
    let there: Vec<String> = record.charters.keys().map(ToString::to_string).collect();
    let cluster = match (meant, there.as_slice()) {
        (Some(meant), there) if there.iter().any(|c| c == meant) => meant.to_owned(),
        (Some(meant), [one]) => bail!(OtherClusters(format!(
            "{whose} holds {one}'s charter, not {meant}'s"
        ))),
        (Some(meant), []) => bail!("{whose} holds no charter, so none for {meant}"),
        (Some(meant), several) => bail!(OtherClusters(format!(
            "{whose} holds the charters of {}, and none for {meant}",
            several.join(" and ")
        ))),
        (None, [one]) => one.clone(),
        (None, []) => bail!("{whose} holds no charter, and an action needs one"),
        (None, several) => bail!(
            "{whose} holds the charters of {}: say which with --cluster",
            several.join(" and ")
        ),
    };
    record.charters.retain(|name, _| name.as_str() == cluster);
    Ok(cluster)
}

impl On {
    /// The person, and the record of the cluster meant: the one named, else
    /// the one of the record named, else the current one. It says on the
    /// standard error where it acts, before anything is changed.
    pub fn session(&self, cluster: Option<&str>) -> anyhow::Result<Session> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("starting the async runtime")?;
        if let Some(root) = &self.dir {
            let login = super::person::local(self.login.as_deref())?;
            let host = super::declare::local_host(root, login.as_str())?;
            let mut record = runtime.block_on(host::local_record(&host))?;
            let place = format!("the record in {}", root.display());
            let cluster = only(&mut record, cluster, &place)?;
            eprintln!("On {cluster}, in {place}, as {login}.");
            return Ok(Session {
                login,
                record,
                verify_app: None,
                host: Host::Local(Box::new(host)),
                runtime,
            });
        }
        let clusters = Clusters::read_unless(self.record.is_some() && self.token.is_some())?;
        let mut places = self.places(cluster, &clusters)?.into_iter().peekable();
        while let Some(place) = places.next() {
            match self.at(&runtime, &place, cluster, &clusters) {
                Ok((login, record, host)) => {
                    return Ok(Session {
                        login,
                        record,
                        verify_app: place
                            .known
                            .as_ref()
                            .or_else(|| clusters.of_record(&place.record))
                            .and_then(|k| k.context.verify_app),
                        host: Host::GitHub(host),
                        runtime,
                    });
                }
                // The variable's record was read, and is another cluster's:
                // the one this machine knows for the cluster is meant. One
                // that was not read may be the cluster's all the same.
                Err(e) if places.peek().is_some() => {
                    if !e.is::<OtherClusters>() {
                        let next = places.next().map(|p| p.record).unwrap_or_default();
                        return Err(e.context(format!(
                            "nothing was done: {RECORD} names {}, and whether that is {}'s record is not known (--record {next} goes to the other one this machine knows)",
                            place.record,
                            cluster.unwrap_or("the cluster")
                        )));
                    }
                }
                Err(e) => {
                    let unknown = cluster.filter(|c| clusters.find(c).is_none());
                    return Err(match unknown {
                        Some(cluster) if clusters.all().next().is_some() => e.context(format!(
                            "this machine does not know the cluster {cluster}: {}",
                            clusters.names()
                        )),
                        _ => e,
                    });
                }
            }
        }
        bail!("--record or {RECORD} names the record repository, as owner/name")
    }

    /// The records that may be the one meant, the likeliest first.
    fn places(&self, cluster: Option<&str>, clusters: &Clusters) -> anyhow::Result<Vec<Place>> {
        if let Some(given) = &self.record {
            return Ok(vec![Place {
                record: repository(given)?,
                known: None,
                from: None,
            }]);
        }
        let mut places = Vec::new();
        if let Some(given) = known::variable(RECORD) {
            places.push(Place {
                record: repository(&given).context(RECORD)?,
                known: None,
                from: Some(RECORD),
            });
        }
        let known = match cluster {
            // A record may hold a second cluster's charter.
            Some(cluster) => clusters.find(cluster).or(clusters.current()),
            None if places.is_empty() => clusters.current(),
            None => None,
        };
        if let Some(known) = known
            && let Some(record) = &known.context.record
            && !places.iter().any(|p| p.record.eq_ignore_ascii_case(record))
        {
            places.push(Place {
                record: record.clone(),
                known: Some(known.clone()),
                from: None,
            });
        }
        if places.is_empty() {
            let names = match clusters.all().next() {
                Some(_) => format!(", or --cluster the cluster: {}", clusters.names()),
                None => String::new(),
            };
            bail!("--record or {RECORD} names the record repository, as owner/name{names}");
        }
        Ok(places)
    }

    /// The person and the record at `place`, once its charter is the
    /// cluster's that is meant.
    fn at(
        &self,
        runtime: &tokio::runtime::Runtime,
        place: &Place,
        cluster: Option<&str>,
        clusters: &Clusters,
    ) -> anyhow::Result<(Login, Snapshot, GitHub)> {
        let whose = place
            .known
            .as_ref()
            .or_else(|| {
                let named = cluster.and_then(|c| clusters.find(c));
                named
                    .filter(|k| k.context.record.as_deref() == Some(place.record.as_str()))
                    .or_else(|| clusters.of_record(&place.record))
            })
            .map_or(Whose::Unknown, Whose::of);
        let (login, token) = runtime.block_on(super::person::github(
            &self.api,
            self.login.as_deref(),
            self.token.as_deref(),
            &whose,
        ))?;
        let host = GitHub::new(&self.api, &place.record, &token)?;
        let mut record = runtime.block_on(host.record()).map_err(|e| {
            let hint = match self.token {
                None => whose.may_be_another_s(&place.record),
                Some(_) => None,
            };
            let e = anyhow::Error::from(e);
            match hint {
                Some(hint) => e.context(hint),
                None => e,
            }
        })?;
        // Without a flag, the current cluster is the one meant.
        let meant = cluster.or(place.known.as_ref().and_then(|k| k.cluster.as_deref()));
        let words = format!("the record {}", place.record);
        let found = only(&mut record, meant, &words)?;
        // The record's one charter names the current cluster. A name that was
        // given need not be its: its record may hold several.
        if cluster.is_none() && place.known.as_ref().is_some_and(|k| k.cluster.is_none()) {
            known::learned(&found);
        }
        let from = place
            .from
            .map(|name| format!(", which {name} names"))
            .unwrap_or_default();
        eprintln!("On {found}, in {words}{from}, as {login}.");
        Ok((login, record, host))
    }
}

impl Session {
    pub fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    /// Opens the change in the person's name, and says what is so then. On
    /// a record in a folder it merges once the gate has passed, so it is
    /// done. On GitHub nothing has changed yet: it waits on the person, who
    /// merges it once the gate has passed, since Tenir merges only its own
    /// pull requests.
    pub fn open(&self, change: NewChange, said: &Said) -> anyhow::Result<ExitCode> {
        match &self.host {
            Host::Local(local) => {
                let opened = self.block_on(host::open_local(local, self.login.as_str(), change))?;
                println!("{}", said.merged(opened.number, None).join("\n"));
                Ok(ExitCode::SUCCESS)
            }
            Host::GitHub(github) => {
                let opened = self.block_on(github.open(self.login.as_str(), &change))?;
                let mut lines = said.asked(opened.number, opened.url.as_deref());
                lines.extend(self.block_on(github.gate_stands_still()));
                println!("{}", lines.join("\n"));
                Ok(ExitCode::from(super::exit::WAITS))
            }
        }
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

    /// The cluster it is about: the record has its charter alone.
    pub fn cluster(&self) -> Option<&str> {
        self.record.charters.keys().next().map(|name| name.as_str())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repository_is_read_from_its_name_or_its_address() {
        for given in [
            "acme/record",
            "acme/record/",
            "acme/record.git",
            "https://github.com/acme/record",
            "https://github.com/acme/record.git/",
        ] {
            assert_eq!(repository(given).unwrap(), "acme/record", "{given}");
        }
        for given in ["record", "acme/record/more", "/srv/record", "../record", ""] {
            repository(given).expect_err(given);
        }
    }
}
