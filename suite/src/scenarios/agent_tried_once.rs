// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An image that holds what an agent promises, tried once before its owner
//! sees it. notes is placed as agent-first places it, with an expiry of
//! 2 minutes for agent-fault-worker, which runs next on this platform.
//!
//! Then alice declares the notes sample again, as notes-twin. Now that growth
//! has an agent, Tenir places its draft version for the trial, alone, at the
//! charter's draft allocation, and runs it once. Its card says the start that
//! the trial's Job measured, as the Job's own line has it. Once the card is
//! posted nothing of the trial is left, and nothing waited for ops; alice
//! then closes the declaration.

use super::{Trace, ended, expires_soon, place_notes};
use crate::cluster::Cluster;
use crate::scenarios::substrate_upgrade::take_substrate_away;

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let trace = Trace::start(cluster, "agent-tried-once")?;
    let outcome = scenario(cluster, &trace).await;
    ended(cluster, &trace, outcome)
}

async fn scenario(cluster: &Cluster, trace: &Trace) -> anyhow::Result<()> {
    take_substrate_away(cluster).await?;
    let placed = place_notes(cluster, trace, expires_soon).await?;
    super::tried_once(cluster, trace, &placed.keeper, &placed.local, &placed.notes).await
}
