// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! AX's upgrade, as the keeper takes part in it. Its steps pause the
//! schedules and wait for running runs, back the database up, move the
//! database and the server, wrap every workload's image with the new
//! runner, apply the AX objects again, run every workload's scenarios
//! against its new image, switch the templates and remove what is old. The
//! backup's Job, the database, the server, the objects, the switch and the
//! removal are what the steps render. The keeper waits for the runs, wraps
//! and proves. The new server or PostgreSQL may change what the database
//! holds, so from the backup on a restore undoes each step, and ops decide.

use std::collections::BTreeMap;

use tenir_packs::model::Action;
use tenir_record::platform::{InChange, Placed, Platform};
use tenir_record::values::{ImageRef, WorkloadRef};
use tenir_record::{Name, Snapshot};

use super::{Acted, name};
use crate::checks::scenario::{self, Scenarios};
use crate::runs::Runs;
use crate::trial::{Trials, Wrap};

/// What the actions use on the cluster.
#[derive(Clone, Copy)]
pub struct Adapters<'a> {
    pub trials: Option<&'a dyn Trials>,
    pub scenarios: Option<&'a dyn Scenarios>,
    pub runs: Option<&'a dyn Runs>,
}

/// The key of the Job that wraps the workload's image for an upgrade.
pub fn wrap_key(workload: &WorkloadRef) -> String {
    format!("upgrade.{}.{}", workload.team, workload.name)
}

/// The action on this tick, and the images it wrapped. The scenarios of the
/// workloads in `left_out` do not run, each for the reason there.
pub async fn act(
    adapters: Adapters<'_>,
    action: Action,
    record: &Snapshot,
    cluster: &Name,
    platform: &Platform,
    change: &InChange,
    left_out: &BTreeMap<WorkloadRef, String>,
) -> (Acted, BTreeMap<String, ImageRef>) {
    match action {
        Action::PauseRuns => (runs_ended(adapters, platform).await, BTreeMap::new()),
        Action::WrapImages => wrap(adapters, record, cluster, platform).await,
        Action::ProveWorkloads => (
            prove(adapters, record, cluster, platform, change, left_out).await,
            BTreeMap::new(),
        ),
        Action::ApplyObjects
        | Action::SwitchTemplates
        | Action::RemoveOld
        | Action::RollPools
        | Action::BackupDatabase => (
            Acted::Done(format!(
                "{}: what the step renders, and the GitOps engine applied it",
                name(action)
            )),
            BTreeMap::new(),
        ),
    }
}

async fn runs_ended(adapters: Adapters<'_>, platform: &Platform) -> Acted {
    let Some(runs) = adapters.runs else {
        return Acted::Failed("this keeper cannot list runs, so it cannot wait for them".into());
    };
    let mut running = Vec::new();
    for placed in &platform.workloads {
        match runs.list(&placed.workload).await {
            Ok(list) => running.extend(
                list.iter()
                    .filter(|r| r.state == "running" || r.state == "waiting")
                    .map(|r| format!("{} ({})", placed.workload, r.job)),
            ),
            Err(e) => {
                return Acted::Waiting(format!("listing {}'s runs: {e:?}", placed.workload));
            }
        }
    }
    if running.is_empty() {
        Acted::Done(format!(
            "the schedules are paused, and none of the {} workloads has a run running",
            platform.workloads.len()
        ))
    } else {
        Acted::Waiting(format!(
            "{} runs still running: {}",
            running.len(),
            running.join(", ")
        ))
    }
}

async fn wrap(
    adapters: Adapters<'_>,
    record: &Snapshot,
    cluster: &Name,
    platform: &Platform,
) -> (Acted, BTreeMap<String, ImageRef>) {
    let Some(trials) = adapters.trials else {
        return (
            Acted::Failed("this keeper cannot wrap images".into()),
            BTreeMap::new(),
        );
    };
    let mut wrapped = BTreeMap::new();
    let mut waiting = Vec::new();
    for placed in &platform.workloads {
        let key = wrap_key(&placed.workload);
        match trials
            .wrap(&key, &placed.original.to_string(), record, cluster)
            .await
        {
            Wrap::Running => waiting.push(placed.workload.to_string()),
            Wrap::Wrapped(done) => match ImageRef::parse(&done.wrapped) {
                Ok(image) => {
                    wrapped.insert(placed.workload.to_string(), image);
                }
                Err(e) => {
                    return (
                        Acted::Failed(format!("{}'s wrapped image: {e}", placed.workload)),
                        BTreeMap::new(),
                    );
                }
            },
            Wrap::Failed(e) => {
                return (
                    Acted::Failed(format!("wrapping {}: {e}", placed.workload)),
                    BTreeMap::new(),
                );
            }
        }
    }
    if !waiting.is_empty() {
        return (
            Acted::Waiting(format!("wrapping {}", waiting.join(", "))),
            BTreeMap::new(),
        );
    }
    for placed in &platform.workloads {
        trials.clean_wrap(&wrap_key(&placed.workload)).await;
    }
    let list: Vec<String> = wrapped
        .iter()
        .map(|(workload, image)| format!("{workload} as {image}"))
        .collect();
    (
        Acted::Done(if list.is_empty() {
            "no workload to wrap".into()
        } else {
            format!("wrapped with this release's runner: {}", list.join(", "))
        }),
        wrapped,
    )
}

async fn prove(
    adapters: Adapters<'_>,
    record: &Snapshot,
    cluster: &Name,
    platform: &Platform,
    change: &InChange,
    left_out: &BTreeMap<WorkloadRef, String>,
) -> Acted {
    let Some(scenarios) = adapters.scenarios else {
        return Acted::Failed("this keeper cannot run scenarios".into());
    };
    let mut evidence = Vec::new();
    for placed in &platform.workloads {
        let Some(image) = change.wrapped.get(&placed.workload.to_string()) else {
            return Acted::Failed(format!(
                "{} has no image wrapped with the new runner",
                placed.workload
            ));
        };
        if let Some(why) = left_out.get(&placed.workload) {
            evidence.push(format!(
                "{}'s scenarios did not run with the new runner: {why}",
                placed.workload
            ));
            continue;
        }
        let candidate = Placed {
            image: image.clone(),
            ..placed.clone()
        };
        let plans = match scenario::plans(record, cluster, &candidate) {
            Ok(plans) => plans,
            Err(e) => return Acted::Failed(format!("{}: {e}", placed.workload)),
        };
        for plan in &plans {
            let outcome = scenario::run_within(scenarios, plan).await;
            let line = format!(
                "{}'s scenario {}: {} runs passed with the new runner",
                placed.workload,
                outcome.scenario,
                outcome.passed()
            );
            if !outcome.kept() {
                let why = outcome.failed.clone().or_else(|| {
                    outcome
                        .runs
                        .iter()
                        .find(|r| !r.passed)
                        .map(|r| r.evidence.clone())
                });
                return Acted::Failed(match why {
                    Some(why) => format!("{line}, too few to keep its promise: {why}"),
                    None => format!("{line}, too few to keep its promise"),
                });
            }
            evidence.push(line);
        }
    }
    Acted::Done(if evidence.is_empty() {
        "no workload has scenarios to run".into()
    } else {
        evidence.join("; ")
    })
}
