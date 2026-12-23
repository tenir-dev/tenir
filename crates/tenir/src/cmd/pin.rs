// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir pin`, `tenir hold` and `tenir release` change a cluster's charter
//! in the caller's name, in a pull request of theirs. The charter lets only
//! ops use them, and the gate holds to the same. `pin` keeps a component at
//! a version, `hold` stops every change Tenir makes to the cluster, and
//! `release` lets them go on. The charter's text is edited in place, so
//! what ops wrote stays as they wrote it.

use std::process::ExitCode;

use anyhow::bail;
use tenir_api::actions::{self, PinTo};
use tenir_api::said::Said;
use tenir_githost::NewChange;
use tenir_record::Snapshot;
use tenir_record::values::Login;

use super::on::{On, Session};

#[derive(Debug, Clone, clap::Args)]
pub struct Where {
    /// The cluster whose charter changes.
    #[arg(long)]
    pub cluster: String,
    #[command(flatten)]
    pub on: On,
}

#[derive(Debug, clap::Args)]
pub struct Pin {
    /// The component, by its pack's name.
    pub component: String,
    /// The version or commit it stays at.
    pub version: String,
    /// The last day it stays there, as YYYY-MM-DD.
    #[arg(long)]
    pub until: Option<String>,
    /// Why.
    #[arg(long)]
    pub reason: Option<String>,
    #[command(flatten)]
    pub at: Where,
}

#[derive(Debug, clap::Args)]
pub struct Hold {
    #[command(flatten)]
    pub at: Where,
}

fn change(
    at: &Where,
    action: impl Fn(&Snapshot, &Login) -> anyhow::Result<NewChange>,
    said: impl Fn(&Snapshot) -> Said,
) -> anyhow::Result<ExitCode> {
    let session: Session = at.on.session()?;
    let record = session.record()?;
    let cluster = actions::charter(&record)?.cluster.clone();
    if cluster.as_str() != at.cluster {
        bail!("the record's charter is {cluster}'s, not {}'s", at.cluster);
    }
    let change = action(&record, &session.login)?;
    println!("{}", session.open(change, &said(&record))?);
    Ok(ExitCode::SUCCESS)
}

pub fn pin(args: &Pin) -> anyhow::Result<ExitCode> {
    let to = PinTo {
        component: args.component.clone(),
        version: args.version.clone(),
        until: args.until.clone(),
        reason: args.reason.clone(),
    };
    change(
        &args.at,
        |record, login| actions::pin(record, login, &to),
        |record| Said::pin(record, &to),
    )
}

pub fn hold(args: &Hold) -> anyhow::Result<ExitCode> {
    change(&args.at, actions::hold, Said::hold)
}

pub fn release(args: &Hold) -> anyhow::Result<ExitCode> {
    change(&args.at, actions::release, Said::release)
}
