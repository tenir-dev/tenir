// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Which cluster's keeper a command asks, for `tenir status`, `tenir run`,
//! `tenir runs` and a model's `tenir retire`: the one `--cluster` names, else the address given, else the
//! current cluster's. The keeper says which cluster it keeps, so a command
//! that means one cluster stops when another one's keeper answers.

use anyhow::{Context as _, bail};
use serde_json::Value;

use super::known::{Clusters, Known};
use super::login::{self, DEFAULT_KEEPER, Keeper, Reached};

/// The variable that names the keeper's address.
pub const KEEPER: &str = "TENIR_KEEPER";

#[derive(Debug, Clone, Default, clap::Args)]
pub struct At {
    /// The cluster, by its name in the record: one that this machine knows,
    /// as tenir whoami lists them. Without it, the current one, which tenir
    /// whoami names and tenir use changes.
    #[arg(long)]
    pub cluster: Option<String>,
    /// The keeper's address, through a port-forward of yours. Without it,
    /// TENIR_KEEPER, else the cluster's keeper through a port-forward of the
    /// command's own, else http://127.0.0.1:8080.
    #[arg(long, value_name = "URL")]
    pub keeper: Option<String>,
}

/// The keeper a command asks, and the cluster it is meant to keep.
#[derive(Debug, Clone)]
pub struct Meant {
    pub keeper: Keeper,
    /// The cluster meant, when a flag or this machine names it.
    pub cluster: Option<String>,
    /// Whether nothing on the command line or in the shell said which.
    bare: bool,
    others: Vec<String>,
}

impl At {
    pub fn meant(&self) -> anyhow::Result<Meant> {
        let clusters = Clusters::read_unless(self.keeper.is_some())?;
        self.with(super::known::variable(KEEPER), &clusters)
    }

    /// As [`Self::meant`], for a command whose record says which cluster it
    /// is about: only the keeper that keeps `cluster` is asked.
    pub fn meant_for(&self, cluster: &str) -> anyhow::Result<Meant> {
        let clusters = Clusters::read_unless(self.keeper.is_some())?;
        let variable = super::known::variable(KEEPER);
        let nothing_known = clusters.all().next().is_none();
        let shell = match self.cluster {
            Some(_) => None,
            None => variable
                .clone()
                .or_else(|| nothing_known.then(|| DEFAULT_KEEPER.to_owned())),
        };
        let at = Self {
            cluster: Some(cluster.to_owned()),
            keeper: self.keeper.clone().or(shell),
        };
        at.with(variable, &clusters)
    }

    fn with(&self, variable: Option<String>, clusters: &Clusters) -> anyhow::Result<Meant> {
        let named = |keeper: Keeper, cluster: Option<String>| Meant {
            keeper,
            cluster,
            bare: false,
            others: Vec::new(),
        };
        if let Some(address) = &self.keeper {
            return Ok(named(
                Keeper::Address(address.clone()),
                self.cluster.clone(),
            ));
        }
        if let Some(cluster) = &self.cluster {
            // One this machine does not know may be the one the shell's own
            // address leads to, or the one its nameless context is of: its
            // keeper says so.
            return match (clusters.find(cluster), variable, clusters.current()) {
                (Some(known), ..) => Ok(named(keeper_of(known, clusters)?, Some(cluster.clone()))),
                (None, Some(address), _) => {
                    Ok(named(Keeper::Address(address), Some(cluster.clone())))
                }
                (None, None, Some(known)) if known.cluster.is_none() => {
                    Ok(named(keeper_of(known, clusters)?, Some(cluster.clone())))
                }
                _ => Err(clusters.named(cluster).err().unwrap_or_else(|| {
                    anyhow::anyhow!("this machine does not know the cluster {cluster}")
                })),
            };
        }
        if let Some(address) = variable {
            return Ok(named(Keeper::Address(address), None));
        }
        let Some(current) = clusters.current() else {
            return Ok(named(Keeper::Address(DEFAULT_KEEPER.to_owned()), None));
        };
        Ok(Meant {
            keeper: keeper_of(current, clusters)?,
            cluster: current.cluster.clone(),
            bare: true,
            others: others(current, clusters),
        })
    }
}

fn others(than: &Known, clusters: &Clusters) -> Vec<String> {
    clusters
        .all()
        .filter(|k| *k != than)
        .filter_map(|k| k.cluster.clone())
        .collect()
}

/// What to type for another cluster, when there is one.
fn elsewhere(others: &[String]) -> String {
    match others {
        [] => String::new(),
        [one] => format!(
            "\nThis machine also knows {one}: --cluster {one} names it for one command, and tenir use {one} for every one that names none."
        ),
        [most @ .., last] => format!(
            "\nThis machine also knows {} and {last}: --cluster names one for one command, and tenir use for every one that names none.",
            most.join(", ")
        ),
    }
}

/// Where the cluster's keeper answers, or why nothing does.
fn keeper_of(known: &Known, clusters: &Clusters) -> anyhow::Result<Keeper> {
    if let Some(keeper) = &known.context.keeper {
        return Ok(keeper.clone());
    }
    let named = known.words();
    let flag = known
        .cluster
        .as_ref()
        .map(|c| format!(" --cluster {c}"))
        .unwrap_or_default();
    let more = elsewhere(&others(known, clusters));
    match known.taken_off {
        Some(at) => bail!(
            "Tenir was taken off {named} on {}, so no keeper answers for it. To install it again: tenir onboard{flag}{more}",
            at.strftime("%Y-%m-%d")
        ),
        None => bail!(
            "Tenir is not installed on {named} yet, so its keeper's address is not known: tenir onboard{flag} goes on with it, or give --keeper or TENIR_KEEPER{more}"
        ),
    }
}

impl Meant {
    /// Reaches the keeper, and asks it which cluster it keeps.
    pub async fn reach(&self) -> anyhow::Result<Asked> {
        let reached = login::reach(&self.keeper).await.map_err(|e| self.lost(e))?;
        let address = reached.address().trim_end_matches('/').to_owned();
        let answer = reqwest::Client::new()
            .get(format!("{address}/status"))
            .send()
            .await
            .with_context(|| login::unreached(&self.keeper, &reached))
            .map_err(|e| self.lost(e))?;
        let report = if answer.status().is_success() {
            answer.json().await.unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let keeps = report["cluster"].as_str().map(str::to_owned);
        match (&self.cluster, &keeps) {
            (Some(meant), Some(keeps)) if meant != keeps => bail!(
                "the keeper at {} keeps {keeps}, not {meant}: nothing was asked of it",
                self.keeper
            ),
            // `--cluster` promises which one it is.
            (Some(meant), None) if !self.bare => bail!(
                "the keeper at {} does not say which cluster it keeps, so nothing was asked of it for {meant}",
                self.keeper
            ),
            (None, Some(keeps)) if self.bare => super::known::learned(keeps),
            _ => {}
        }
        Ok(Asked {
            address,
            cluster: keeps.or_else(|| self.cluster.clone()),
            report,
            keeper: self.keeper.clone(),
            reached,
        })
    }

    /// An error of a keeper that does not answer, with the cluster a command
    /// went to because it named none.
    fn lost(&self, error: anyhow::Error) -> anyhow::Error {
        match &self.cluster {
            Some(cluster) if self.bare && !self.others.is_empty() => anyhow::anyhow!(
                "{error:#}\nThe command named no cluster, so it went to {cluster}.{}",
                elsewhere(&self.others)
            ),
            _ => error,
        }
    }
}

/// A keeper that answered, for as long as this is held.
#[derive(Debug)]
pub struct Asked {
    pub address: String,
    /// The cluster it keeps.
    pub cluster: Option<String>,
    /// Its report on the platform, or null when it gave none.
    pub report: Value,
    keeper: Keeper,
    reached: Reached,
}

impl Asked {
    /// Sends a request to `at`: its status, and its answer.
    pub async fn ask(
        &self,
        method: reqwest::Method,
        at: &str,
    ) -> anyhow::Result<(reqwest::StatusCode, Value)> {
        let answer = reqwest::Client::new()
            .request(method, format!("{}{at}", self.address))
            .send()
            .await
            .with_context(|| login::unreached(&self.keeper, &self.reached))?;
        let status = answer.status();
        Ok((status, answer.json().await.unwrap_or(Value::Null)))
    }

    /// The cluster, in words.
    pub fn on(&self) -> String {
        self.cluster
            .clone()
            .unwrap_or_else(|| format!("the cluster of the keeper at {}", self.keeper))
    }
}
