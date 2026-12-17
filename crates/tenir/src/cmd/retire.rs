// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir retire <team>/<name>`: removes a workload, in its owner's name, in
//! a pull request of theirs that deletes its files. For a task, once it
//! merges, the keeper takes the workload off the platform: its AX objects
//! and its CronJob go. Tenir cannot yet take a placed agent that serves its
//! callers off the platform: its status says that its removal waits, and it
//! keeps serving.

use std::process::ExitCode;

use anyhow::anyhow;
use tenir_record::values::WorkloadRef;

use super::on::On;

#[derive(Debug, clap::Args)]
pub struct Retire {
    /// The workload, as <team>/<name>.
    pub workload: String,
    #[command(flatten)]
    pub on: On,
}

pub fn run(args: &Retire) -> anyhow::Result<ExitCode> {
    let workload = WorkloadRef::parse(&args.workload).map_err(|e| anyhow!("{e}"))?;
    let session = args.on.session()?;
    let record = session.record()?;
    let change = tenir_api::actions::retire(&record, &session.login, &workload)?;
    let opened = session.open(change)?;
    println!("{}", said(&record, &workload, &opened));
    Ok(ExitCode::SUCCESS)
}

/// What `tenir retire` prints once the pull request is open.
fn said(
    record: &tenir_record::Snapshot,
    workload: &WorkloadRef,
    opened: &impl std::fmt::Display,
) -> String {
    if tenir_api::actions::serves_placed(record, workload) {
        format!(
            "{workload} serves its callers, and Tenir cannot yet take a placed agent off the platform: once this merges it stays placed and keeps serving, and its status says its removal waits for retiring to be built: {opened}"
        )
    } else {
        format!("{workload} is retired: {opened}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(tree: &str) -> tenir_record::Snapshot {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees")
            .join(tree);
        let mut files = std::collections::BTreeMap::new();
        let mut dirs = vec![root.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    let name = path
                        .strip_prefix(&root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    files.insert(name, std::fs::read(&path).unwrap());
                }
            }
        }
        tenir_record::Snapshot::from_files(files).0
    }

    #[test]
    fn what_it_prints_for_an_agent_that_serves_says_it_stays_placed() {
        let helper = WorkloadRef::parse("growth/release-helper").unwrap();
        let line = said(&record("agents-placed"), &helper, &"#9");
        assert!(!line.contains("is retired"), "{line}");
        assert!(
            line.contains("cannot yet take a placed agent off the platform"),
            "{line}"
        );
        assert!(line.contains("keeps serving"), "{line}");
    }

    #[test]
    fn what_it_prints_for_a_task_is_unchanged() {
        let notes = WorkloadRef::parse("growth/release-notes").unwrap();
        assert_eq!(
            said(&record("lab"), &notes, &"#9"),
            "growth/release-notes is retired: #9"
        );
    }
}
