// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir follows`: the release the gate judges a change with. It is the
//! newest of the release the gate's workflow names and the releases that
//! the record's platform files name at each revision given, the base and
//! the head, so a pull request can move the gate forward and never back.
//! Only `platform/<cluster>/platform.yaml` counts, read as the record reads
//! it: no other file under `platform/` names a release.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, bail};
use tenir_record::Snapshot;

#[derive(Debug, clap::Args)]
pub struct Follows {
    /// The folder that holds the record: a clone of its repository.
    #[arg(long, value_name = "FOLDER", default_value = ".", alias = "repo")]
    pub dir: PathBuf,
    /// The release the gate's workflow names. The answer is never older.
    #[arg(long, value_name = "VERSION")]
    pub at_least: String,
    /// The revisions whose platform files count, such as the base and the head.
    #[arg(required = true)]
    pub revisions: Vec<String>,
}

/// A release's version, as major, minor and patch.
fn version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.split('.').map(|part| part.parse::<u64>().ok());
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Some(major)), Some(Some(minor)), Some(Some(patch)), None) => {
            Some((major, minor, patch))
        }
        _ => None,
    }
}

/// The newest of `at_least` and the releases the record's platform files
/// name at each revision.
pub fn judging_release(
    repo: &Path,
    at_least: &str,
    revisions: &[String],
) -> anyhow::Result<String> {
    let Some(mut newest) = version(at_least) else {
        bail!("--at-least {at_least} is not a release such as 0.4.1");
    };
    for revision in revisions {
        let (snapshot, errors) = Snapshot::from_git(repo, revision)
            .with_context(|| format!("reading the revision {revision}"))?;
        // A platform file that does not read names no release we can trust.
        if let Some(error) = errors.iter().find(|e| {
            e.path.starts_with("platform/")
                && e.path.ends_with("/platform.yaml")
                && e.path.matches('/').count() == 2
        }) {
            bail!(
                "{} at {revision} does not read, so its release is not known: {}: {}",
                error.path,
                error.field,
                error.message
            );
        }
        for platform in snapshot.platforms.values() {
            match version(&platform.release) {
                Some(found) => newest = newest.max(found),
                None => bail!(
                    "platform/{}/platform.yaml at {revision}: release {:?} is not a release such as 0.4.1",
                    platform.cluster,
                    platform.release
                ),
            }
        }
    }
    let (major, minor, patch) = newest;
    Ok(format!("{major}.{minor}.{patch}"))
}

pub fn run(args: &Follows) -> anyhow::Result<ExitCode> {
    super::on::folder(&args.dir)?;
    println!(
        "{}",
        judging_release(&args.dir, &args.at_least, &args.revisions)?
    );
    Ok(ExitCode::SUCCESS)
}
