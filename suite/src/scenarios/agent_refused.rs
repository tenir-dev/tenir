// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An image that cannot hold what an agent promises. notes is placed as
//! agent-first places it. Then, beside it:
//!
//! - alice declares a second agent, notes-8080, the sample built to listen on
//!   8080 whatever `PORT` says: Tenir places its draft version for the trial,
//!   alone now that growth has an agent, at the charter's draft allocation,
//!   runs it once, and does not propose it: the declaration says why, the
//!   wakeup probe on port 80 that got no answer. Then the draft version comes
//!   off, and nothing of it is left: no entry, no file, no Job, no session
//!   and no template;
//! - alice merges that declaration by hand, with a file she writes naming the
//!   image its refused trial ran: Tenir places it to be tried before it
//!   serves, tries it, and its trial refuses it, its session never came up;
//!   it stays placed and serves nobody, the keeper says why in its status and
//!   once on the declaration, and caller-a is refused throughout. alice's
//!   change to the notes image, merged, is placed over it, tried, and let in
//!   by Tenir alone, and caller-a's call is answered;
//! - last, alice gives notes-8080 a scenario that asks a fresh session's
//!   first note to be numbered 2, which the notes image cannot pass, and it
//!   is said unmet with the run that failed.

use super::{
    CALLERS, Caller, Calls, ELSEWHERE, NOTES_8080_PROOF, Trace, accepted_by_hand, ended,
    place_notes, proven, refused_early,
};
use crate::cluster::Cluster;
use crate::scenarios::substrate_upgrade::take_substrate_away;

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let trace = Trace::start(cluster, "agent-refused")?;
    let outcome = scenario(cluster, &trace).await;
    ended(cluster, &trace, outcome)
}

async fn scenario(cluster: &Cluster, trace: &Trace) -> anyhow::Result<()> {
    take_substrate_away(cluster).await?;
    let placed = place_notes(cluster, trace, Ok).await?;
    let (keeper, local) = (&placed.keeper, placed.local.as_str());
    let a = Caller {
        cluster,
        namespace: CALLERS,
        pod: "caller-a",
    };
    // The calls go on being numbered after those place_notes made.
    let mut calls = Calls {
        trace,
        n: placed.calls,
    };
    let elsewhere = refused_early(cluster, trace, keeper, local, &placed.notes).await?;
    let images = (elsewhere.as_str(), placed.staged.as_str());
    accepted_by_hand(cluster, trace, keeper, local, images, &a, &mut calls).await?;
    proven(cluster, trace, keeper, ELSEWHERE, NOTES_8080_PROOF, false).await
}
