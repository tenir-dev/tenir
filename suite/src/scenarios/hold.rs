// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Ops hold the platform in the middle of the build. The keeper
//! takes no next step, and Tenir's open pull request fails the gate, even
//! once ops approve it. Releasing the hold moves main, so the keeper builds
//! its change again on main's head; what ops approved while it was held
//! is not what is open now, so the change waits for them again, and merges
//! once they approve it. Nothing is published, so Argo CD keeps applying
//! what it applied before.

use std::collections::BTreeMap;

use anyhow::{Context, bail, ensure};
use tenir_githost::{ChangeRef, Gate, GitHost};
use tenir_keeper::Status;
use tenir_record::RecordPath;

use super::common::{self, lab};
use crate::cluster::Cluster;
use crate::record::commit;

const CHARTER: &str = "charter/lab.yaml";

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let files = common::build_files()?;
    let charter = String::from_utf8(files[CHARTER].clone().context("the charter")?)?;
    let held = charter.replacen("cluster: lab\n", "cluster: lab\nstate: held\n", 1);
    ensure!(held != charter, "the charter has no cluster line");

    let (record, inputs) = common::prepare(cluster, false)?;
    let reader = cluster.keeper_reader().await?;
    let (keeper, bare, _dir) = common::keeper(cluster, &reader, record, inputs)?;
    // Every wait has a deadline: a keeper that never opens or merges fails
    // the scenario, it does not hang it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    let (change, title) = loop {
        ensure!(
            std::time::Instant::now() < deadline,
            "the keeper opened nothing within 300s"
        );
        match keeper.tick().await {
            Status::Opened { change, title } => break (change, title),
            Status::Failed { error } => bail!("{error}"),
            _ => {}
        }
    };
    println!("  opened #{change}: {title}");

    commit(
        &bare,
        &BTreeMap::from([(CHARTER.to_owned(), Some(held.into_bytes()))]),
        "Ops hold the platform",
    )?;
    let status = keeper.tick().await;
    println!("  held: {status:?}");
    ensure!(
        matches!(status, Status::Held { .. }),
        "ops held the platform, and the keeper went on: {status:?}"
    );
    let reference = ChangeRef {
        number: change,
        branch: String::new(),
    };
    keeper.host.approve(&reference, "avery")?;
    let platform = RecordPath::Platform { cluster: lab() };
    let open = keeper.host.open_changes(&platform).await?;
    let gate = &open.first().context("Tenir's open pull request")?.gate;
    let Gate::Failed { summary } = gate else {
        bail!("the gate is {gate:?} while the charter is held");
    };
    println!(
        "  the gate, approved by ops while held: {}",
        summary.lines().next().unwrap_or_default()
    );
    ensure!(
        matches!(keeper.tick().await, Status::Held { .. }),
        "ops held the platform, and the keeper went on"
    );

    commit(
        &bare,
        &BTreeMap::from([(CHARTER.to_owned(), Some(charter.into_bytes()))]),
        "Ops release the hold",
    )?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    let mut approved_again = false;
    let merged = loop {
        ensure!(
            std::time::Instant::now() < deadline,
            "the keeper merged nothing within 300s of the release"
        );
        match keeper.tick().await {
            Status::Rebuilt {
                change: rebuilt,
                title,
            } => {
                ensure!(
                    rebuilt == change,
                    "another change was built again: #{rebuilt}"
                );
                println!("  released: #{rebuilt} built again on main's head: {title}");
                let waiting = keeper.tick().await;
                ensure!(
                    matches!(
                        waiting,
                        Status::Waiting {
                            gate: Gate::Pending,
                            ..
                        }
                    ),
                    "the change built again does not wait for ops: {waiting:?}"
                );
                keeper.host.approve(&reference, "avery")?;
                println!("  approved again by ops");
                approved_again = true;
            }
            Status::Merged { change, revision } => break (change, revision),
            Status::Waiting {
                gate: Gate::Failed { summary },
                ..
            } => bail!("the gate still fails after the release:\n{summary}"),
            Status::Held { .. } => bail!("the keeper is still held"),
            Status::Failed { error } => bail!("{error}"),
            _ => {}
        }
    };
    println!("  merged #{} at {}", merged.0, merged.1);
    ensure!(merged.0 == change, "another change merged: #{}", merged.0);
    ensure!(
        approved_again,
        "the change merged on the approval ops gave while it was held"
    );
    Ok(())
}
