// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The step `kept`: waits until the sample task is kept, by the keeper's
//! own rule read from the record on `main`: placed as it was accepted, and
//! its latest proof's entry in the changelog ended `done`. A proof that
//! ended otherwise fails the step with the keeper's reason. Every change
//! that waits for ops meanwhile is named, and none is approved.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use tenir_keeper::state::{WorkloadState, workload_views};
use tenir_record::Name;

use super::approve::{Ctx, EVERY, Named, name_others};
use super::run::{Env, Outcome};
use super::sample::NAME;

/// How long the proof may take once the task is placed: Argo CD applies
/// it, and the keeper runs its scenario as often as its pass rule says.
pub const KEPT_LIMIT: Duration = Duration::from_secs(60 * 60);

pub async fn kept(ctx: &Ctx<'_>, env: &Env<'_>, named: &mut Named) -> anyhow::Result<Outcome> {
    let started = Instant::now();
    let cluster = Name::new(ctx.record.cluster.as_str())
        .map_err(|e| anyhow::anyhow!("the cluster {}: {e}", ctx.record.cluster))?;
    let workload = format!("{}/{NAME}", ctx.team);
    let mut said = String::new();
    loop {
        let pulls = ctx.record.open().await?;
        name_others(ctx, env, &pulls, &BTreeSet::new(), named).await?;
        let snapshot = ctx.record.snapshot(&ctx.team, NAME, ctx.since).await?;
        let views = workload_views(&snapshot, &cluster, &[], &[]);
        let line = match views.iter().find(|v| v.workload == workload) {
            Some(view) if view.state == WorkloadState::Kept => {
                return Ok(Outcome::Done(Some(format!(
                    "{workload} is kept: {}{}",
                    view.because,
                    named.clause()
                ))));
            }
            Some(view)
                if view.state == WorkloadState::Unmet
                    && view.because.starts_with("its scenarios failed") =>
            {
                anyhow::bail!("{workload} is not kept: {}", view.because);
            }
            Some(view) => format!("{workload}: {}", view.because),
            None => format!("{workload} is not in the record on main yet"),
        };
        if line != said {
            (env.say)(&line);
            said = line;
        }
        if started.elapsed() > KEPT_LIMIT {
            anyhow::bail!(
                "{workload} is not kept after {} minutes: {said}",
                KEPT_LIMIT.as_secs() / 60
            );
        }
        tokio::time::sleep(EVERY).await;
    }
}
