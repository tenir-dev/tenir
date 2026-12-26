// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir starts`: the commit each change under way began from, at a
//! revision, one per line, and the one a first build under way began from. A
//! revert is judged by being that commit's tree, so the gate's workflow
//! fetches these as well as the base and the head.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use tenir_record::Snapshot;

#[derive(Debug, clap::Args)]
pub struct Starts {
    /// The folder that holds the record: a clone of its repository.
    #[arg(long, value_name = "FOLDER", default_value = ".", alias = "repo")]
    pub dir: PathBuf,
    /// The revision whose changes under way to read, such as the base.
    pub revision: String,
}

pub fn run(args: &Starts) -> anyhow::Result<ExitCode> {
    super::on::folder(&args.dir)?;
    let (snapshot, _) = Snapshot::from_git(&args.dir, &args.revision)
        .with_context(|| format!("reading the revision {}", args.revision))?;
    // A build under way began from one commit, as each change does.
    let builds = snapshot
        .platforms
        .values()
        .filter_map(|p| p.build.as_ref().map(|b| b.from.as_str()));
    let mut starts: Vec<&str> = snapshot
        .platforms
        .values()
        .flat_map(|p| p.components.iter())
        .filter_map(|c| c.change.as_ref()?.from.as_deref())
        .chain(builds)
        .filter(|from| tenir_record::platform::is_commit_id(from))
        .collect();
    starts.sort_unstable();
    starts.dedup();
    for start in starts {
        println!("{start}");
    }
    Ok(ExitCode::SUCCESS)
}
