// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Materialising: once an accepted workload has merged, Tenir places it on
//! the platform as a change of its own. The image is wrapped again, which
//! gives the same digest as the trial's, and `platform.yaml` gains the
//! workload as accepted, with its wrapped image and command, together with
//! everything that renders from it. A workload that is no longer accepted
//! comes off the same way. The gate checks that what is placed is what was
//! accepted; a new team waits for ops unless the charter says otherwise.

use crate::branch::Branch;
use tenir_githost::{GitHost, NewChange};
use tenir_record::charter::WorkloadType;
use tenir_record::platform::{Placed, PlacedAgent, Platform};
use tenir_record::snapshot::WorkloadDir;
use tenir_record::values::{ImageRef, WorkloadRef};
use tenir_record::workload::{Completeness, Workload};
use tenir_record::{Name, Snapshot};

use crate::trial::{Trials, Wrap};
use crate::{Error, Status, execute};

/// Whether the record accepts the workload of `dir` on the platform: a task
/// or an agent that is more than declared. A placed workload that the record
/// does not accept comes off, in a change of its own.
pub fn accepts(dir: &WorkloadDir) -> bool {
    matches!(
        dir.workload.workload_type,
        WorkloadType::Task | WorkloadType::Agent
    ) && dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared
}

/// Whether the placed agent is the accepted file: its image, which Agent
/// Substrate runs as it is. The rest of the file is read from the record
/// when the placement is rendered.
pub fn agent_placed_as_accepted(placed: &PlacedAgent, accepted: &Workload) -> bool {
    placed.image == accepted.image
}

/// The entry for an accepted agent. An agent's image is not wrapped.
pub fn agent_entry(
    workload: &WorkloadRef,
    accepted: &Workload,
    at: tenir_record::values::Timestamp,
) -> PlacedAgent {
    PlacedAgent {
        workload: workload.clone(),
        image: accepted.image.clone(),
        placed_at: Some(at),
    }
}

/// Whether the placed entry is the accepted file.
pub fn placed_as_accepted(placed: &Placed, accepted: &Workload) -> bool {
    placed.original == accepted.image
        && placed.schedule == accepted.run.schedule
        && Some(&placed.finish_within) == accepted.run.finish_within.as_ref()
        && Some(&placed.allocation) == accepted.allocation.as_ref()
        && placed.reach == accepted.reach
}

/// The entry for an accepted workload with its wrapped image and command.
pub fn entry(
    workload: &WorkloadRef,
    accepted: &Workload,
    wrapped: &tenir_oci::Wrapped,
    at: tenir_record::values::Timestamp,
) -> Result<Placed, String> {
    Ok(Placed {
        placed_at: Some(at),
        paused: false,
        next: None,
        workload: workload.clone(),
        image: ImageRef::parse(&wrapped.wrapped)?,
        original: accepted.image.clone(),
        command: wrapped.inspection.argv(),
        schedule: accepted.run.schedule.clone(),
        finish_within: accepted
            .run
            .finish_within
            .clone()
            .ok_or("an accepted workload has a finish time")?,
        allocation: accepted
            .allocation
            .clone()
            .ok_or("an accepted workload has an allocation")?,
        reach: accepted.reach.clone(),
    })
}

/// The branch of the change that places `accepted`, the file of `workload`:
/// one for each image.
pub fn branch(branch_prefix: &str, workload: &WorkloadRef, accepted: &Workload) -> String {
    format!(
        "{branch_prefix}place/{}/{}-{}",
        workload.team,
        workload.name,
        short(&accepted.image)
    )
}

fn short(image: &ImageRef) -> String {
    let digest = image.digest().unwrap_or_default();
    let hex = digest.split_once(':').map_or(digest, |(_, h)| h);
    hex[..hex.len().min(12)].to_owned()
}

/// Why no image is wrapped while AX is at a version this release does not pin:
/// AX's server and its runner come from one commit.
fn ax_waits(platform: &Platform, packs: &tenir_packs::Index) -> Option<String> {
    let pinned = packs.get("ax")?.pin.version();
    let ax = platform
        .components
        .iter()
        .find(|c| c.pack.as_str() == "ax")?;
    (ax.version != pinned).then(|| {
        format!(
            "AX is at {}, and this release wraps images for {pinned}: it is placed once AX has moved",
            ax.version
        )
    })
}

/// The next placement change, or nothing to place. A workload whose image
/// cannot be wrapped does not hold back the others: its failure is the
/// answer only when nothing else moves. A placement that a person closed is
/// kept in `closed`.
#[allow(clippy::too_many_arguments)]
pub async fn materialise<H: GitHost + Sync>(
    host: &H,
    trials: &dyn Trials,
    record: &Snapshot,
    cluster: &Name,
    platform: &Platform,
    packs: &tenir_packs::Index,
    branch_prefix: &str,
    closed: &crate::branch::Closed,
) -> Result<Option<Status>, Error> {
    let accepted: Vec<(&WorkloadRef, &Workload)> = record
        .workloads
        .iter()
        .filter(|(_, dir)| accepts(dir))
        .map(|(w, dir)| (w, &dir.workload))
        .collect();
    let mut failed = None;
    for (workload, file) in &accepted {
        if file.is_agent() {
            let placed = platform.agents.iter().find(|p| &p.workload == *workload);
            if placed.is_some_and(|p| agent_placed_as_accepted(p, file)) {
                continue;
            }
            let branch = branch(branch_prefix, workload, file);
            match closed.placement(host, &branch, workload).await? {
                Branch::Closed(_) | Branch::Open(_) => continue,
                Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
            }
            let mut next = platform.clone();
            next.agents.retain(|p| &p.workload != *workload);
            next.agents.push(agent_entry(workload, file, crate::now()));
            next.agents.sort_by(|a, b| a.workload.cmp(&b.workload));
            let files =
                execute::platform_files(record, cluster, packs, &next).map_err(Error::Change)?;
            let title = format!("Place {workload} on {cluster}");
            let change = crate::branch::open(
                host,
                NewChange {
                    branch,
                    title: title.clone(),
                    body: format!(
                        "Tenir places the agent `{workload}` as it was accepted: `{}`, which Agent Substrate runs as it is, one copy for each session. Its file under `apps/` and its team's session driver under `system/` come with it.",
                        file.image
                    ),
                    files,
                },
            )
            .await?;
            return Ok(Some(Status::Opened {
                change: change.number,
                title,
            }));
        }
        let placed = platform.workloads.iter().find(|p| &p.workload == *workload);
        if placed.is_some_and(|p| {
            placed_as_accepted(p, file)
                || p.next
                    .as_deref()
                    .is_some_and(|n| placed_as_accepted(n, file))
        }) {
            continue;
        }
        let branch = branch(branch_prefix, workload, file);
        match closed.placement(host, &branch, workload).await? {
            // Declined for this image; a new image is a new change.
            Branch::Closed(_) => continue,
            // Under way: it waits for its gate.
            Branch::Open(_) => continue,
            Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
        }
        // An image wrapped for this release's AX does not run on another's.
        if let Some(why) = ax_waits(platform, packs) {
            failed.get_or_insert(Status::Materialising {
                workload: workload.to_string(),
                why,
            });
            continue;
        }
        let key = format!("{}.{}", workload.team, workload.name);
        let wrapped = match trials
            .wrap(&key, file.image.as_str(), record, cluster)
            .await
        {
            Wrap::Running => {
                return Ok(Some(Status::Materialising {
                    workload: workload.to_string(),
                    why: "wrapping its image".into(),
                }));
            }
            Wrap::Failed(why) => {
                failed.get_or_insert(Status::Materialising {
                    workload: workload.to_string(),
                    why,
                });
                continue;
            }
            Wrap::Wrapped(wrapped) => wrapped,
        };
        let entry = entry(workload, file, &wrapped, crate::now()).map_err(Error::Change)?;
        // A version whose scenarios passed keeps running while the new one
        // is proven beside it.
        let beside = placed.is_some_and(|p| {
            record
                .workloads
                .get(*workload)
                .is_some_and(|d| !d.scenarios.is_empty())
                && crate::checks::scenario::passed(record, cluster, p) == Some(true)
        });
        let mut next = platform.clone();
        let (title, body) = if beside {
            if let Some(running) = next.workloads.iter_mut().find(|p| &p.workload == *workload) {
                running.next = Some(Box::new(entry));
            }
            (
                format!("Prove {workload}'s new version on {cluster}"),
                format!(
                    "`{workload}` has a new version: `{}` wrapped as `{}`. Tenir runs its scenarios beside the running version, which keeps running until they pass.",
                    file.image, wrapped.wrapped
                ),
            )
        } else {
            next.workloads.retain(|p| &p.workload != *workload);
            next.workloads.push(entry);
            next.workloads.sort_by(|a, b| a.workload.cmp(&b.workload));
            (
                format!("Place {workload} on {cluster}"),
                format!(
                    "Tenir places `{workload}` as it was accepted: `{}` wrapped as `{}`, running `{}`. Its objects under `system/`, `apps/` and `ax/` come with it.",
                    file.image,
                    wrapped.wrapped,
                    wrapped.inspection.argv().join(" ")
                ),
            )
        };
        let files =
            execute::platform_files(record, cluster, packs, &next).map_err(Error::Change)?;
        let change = crate::branch::open(
            host,
            NewChange {
                branch,
                title: title.clone(),
                body,
                files,
            },
        )
        .await?;
        trials.clean_wrap(&key).await;
        return Ok(Some(Status::Opened {
            change: change.number,
            title,
        }));
    }
    let gone: Vec<&WorkloadRef> = platform
        .workloads
        .iter()
        .map(|p| &p.workload)
        .chain(platform.agents.iter().map(|p| &p.workload))
        .filter(|w| !accepted.iter().any(|(a, _)| a == w))
        .collect();
    let Some(first) = gone.first() else {
        return Ok(failed);
    };
    let branch = format!("{branch_prefix}unplace/{}/{}", first.team, first.name);
    if matches!(
        closed.branch(host, &branch).await?,
        Branch::Open(_) | Branch::Closed(_)
    ) {
        return Ok(failed);
    }
    let mut next = platform.clone();
    next.workloads.retain(|p| &p.workload != *first);
    next.agents.retain(|p| &p.workload != *first);
    let files = execute::platform_files(record, cluster, packs, &next).map_err(Error::Change)?;
    let title = format!("Take {first} off {cluster}");
    let change = crate::branch::open(
        host,
        NewChange {
            branch,
            title: title.clone(),
            body: format!(
                "`{first}` is no longer accepted, so Tenir takes its objects off the platform.",
            ),
            files,
        },
    )
    .await?;
    Ok(Some(Status::Opened {
        change: change.number,
        title,
    }))
}
