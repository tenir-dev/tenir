// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The parts of the proofs of a team's models: the Jobs on the cluster, and
//! what the keeper wrote down of them.
//!
//! A Job's result is in its last pod, which a cluster may take away as soon as
//! it has ended: an autoscaler that drops its node does. So the keeper judges a
//! part once, on the first tick that sees it over, and writes that down in the
//! ConfigMap `tenir-model-proofs-<team>` of its own namespace, until the entry
//! of the proof is in the record. It writes a part down when it first sees it
//! run, too. So one whose Job is gone, whoever deleted it, still counts with
//! what it took.
//!
//! What is lost all the same is a result whose pod is gone before a tick saw
//! its Job over, as while no keeper runs. That part runs again.
//!
//! A result counts only when the server that it measured stood all the time
//! ([`went_away`]). The cluster tells that from the pods there are, so it is
//! judged at the same moment, and holds from then on.

use std::collections::BTreeMap;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;
use serde::{Deserialize, Serialize};
use tenir_packs::render::model_door::version_name;
use tenir_packs::render::model_proof::Plan;
use tenir_record::Name;
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::values::Timestamp;

use super::super::fetching::{End, end, has_ended, label, name};
use super::super::on_cluster::{Fetches, OnCluster};
use super::super::proof::{Done, Failed, Kind, Said};
use super::super::server::went_away;

/// A part of a proof.
#[derive(Debug)]
pub(super) struct Of<'a> {
    /// The name of its Job.
    pub name: String,
    /// The Job, while it is on the cluster.
    pub job: Option<&'a Job>,
    /// Which version it calls: `<team>/<model>@<id>`.
    pub calls: String,
    pub plan: Plan,
    /// Which try it is.
    pub nth: u32,
    pub started: Timestamp,
    pub at: At,
}

#[derive(Debug)]
pub(super) enum At {
    /// It runs, or its pod does.
    Runs,
    Over(Result<Done, Failed>, Timestamp),
    /// It is over since then, and why its result could not be read now.
    Unread(String, Timestamp),
}

/// What is written down of a part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Kept {
    calls: String,
    plan: Plan,
    nth: u32,
    started: Timestamp,
    /// How it ended, once that was seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended: Option<Ended>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ended {
    at: Timestamp,
    said: Said,
}

impl Ended {
    fn read(self) -> At {
        match self.said {
            Said::Done(done) => At::Over(Ok(done), self.at),
            Said::Failed(failed) => At::Over(Err(failed), self.at),
            Said::InLog(_) => At::Over(Err(silent(GONE)), self.at),
        }
    }
}

const GONE: &str = "this part was stopped, or its Job went away, before it had a result";

/// What the command, the name and the start of a proof's Job say. None for a
/// Job that this build of Tenir would not make.
fn reads(job: &Job) -> Option<(&str, Plan, u32, Timestamp)> {
    let pod = job.spec.as_ref()?.template.spec.as_ref()?;
    let args = pod.containers.first()?.args.as_ref()?;
    let after = |flag: &str| {
        let at = args.iter().position(|arg| arg == flag)?;
        args.get(at + 1).map(String::as_str)
    };
    let plan = serde_json::from_str(after("--plan")?).ok()?;
    let (_, nth) = name(&job.metadata).rsplit_once('-')?;
    let started = job.metadata.creation_timestamp.as_ref()?;
    let started = Timestamp::parse(&started.0.to_string()).ok()?;
    Some((after("--version")?, plan, nth.parse().ok()?, started))
}

/// When `job` was over.
fn over(job: &Job) -> Option<Timestamp> {
    let at = match end(job)? {
        End::Done => {
            let at = job.status.as_ref()?.completion_time.as_ref()?;
            at.0.to_string().parse().ok()?
        }
        End::Failed { at, .. } => at?,
    };
    Some(Timestamp::from_jiff(at))
}

fn silent(why: &str) -> Failed {
    Failed {
        kind: Kind::Silent,
        why: why.to_owned(),
    }
}

/// How `job` ended, as its last pod says it.
async fn result(
    on: &dyn OnCluster,
    team: &Name,
    seen: &Fetches,
    job: &Job,
) -> Result<Result<Done, Failed>, String> {
    let of_job = |pod: &&Pod| label(&pod.metadata, "job-name") == name(&job.metadata);
    let mut pods: Vec<_> = seen.there.pods.iter().filter(of_job).collect();
    pods.sort_by_key(|p| p.metadata.creation_timestamp.as_ref().map(|at| at.0));
    for pod in pods.into_iter().rev() {
        let states = pod.status.iter().flat_map(|s| &s.container_statuses);
        let message = states.flatten().find_map(|c| {
            let ended = c.state.as_ref()?.terminated.as_ref()?;
            Said::read(ended.message.as_deref()?)
        });
        match message {
            Some(Said::Done(done)) => return Ok(Ok(done)),
            Some(Said::Failed(failed)) => return Ok(Err(failed)),
            Some(Said::InLog(_)) => {
                let log = on.log(team, name(&pod.metadata)).await?;
                return Ok(match Said::read(&log) {
                    Some(Said::Done(done)) => Ok(done),
                    Some(Said::Failed(failed)) => Err(failed),
                    _ => Err(silent("the proof had a result, and its log has it no more")),
                });
            }
            None => {}
        }
    }
    let late = matches!(end(job), Some(End::Failed { reason, .. }) if reason == "DeadlineExceeded");
    Ok(Err(silent(if late {
        "the time of the proof was over before it had a result"
    } else {
        "the pod of the proof ended or went away without a word"
    })))
}

/// The same, where one server and one router stood behind all of it.
async fn judged(
    on: &dyn OnCluster,
    team: &Name,
    seen: &Fetches,
    job: &Job,
    ran: (Timestamp, Timestamp),
    (model, version): (&PlacedModel, &ModelVersion),
) -> Result<Said, String> {
    let ended = result(on, team, seen, job).await?;
    let called = version_name(model, version);
    let pods = on.pods_of(team, &called).await?;
    let away = went_away(&pods, &called, version.replicas, ran);
    Ok(match (away, ended) {
        (Some(why), _) => Said::Failed(Failed {
            kind: Kind::Gone,
            why,
        }),
        (None, Ok(done)) => Said::Done(done),
        (None, Err(failed)) => Said::Failed(failed),
    })
}

/// The parts of the proofs of `team`, in the order that they were started, with
/// what is new of them written down, and the Jobs that this build cannot read.
/// `counts` gives the version that a part calls, where the proof of that number
/// has no entry yet: of the others nothing is judged or kept.
pub(super) async fn parts<'a, 'm>(
    on: &dyn OnCluster,
    team: &Name,
    there: &'a Fetches,
    counts: impl Fn(&str, u32) -> Option<(&'m PlacedModel, &'m ModelVersion)>,
) -> Result<(Vec<Of<'a>>, Vec<&'a Job>), String> {
    let was = on.kept(team).await?;
    let read = |(key, text): (&String, &String)| {
        let kept: Kept = serde_json::from_str(text).ok()?;
        let counts = counts(&kept.calls, kept.plan.number).is_some();
        counts.then(|| (key.clone(), kept))
    };
    let mut known: BTreeMap<String, Kept> = was.iter().filter_map(read).collect();
    let mut keeps = BTreeMap::new();
    let (mut parts, mut unknown) = (Vec::new(), Vec::new());
    for job in &there.jobs {
        let Some((calls, plan, nth, started)) = reads(job) else {
            unknown.push(job);
            continue;
        };
        let name = name(&job.metadata).to_owned();
        // Its pod may outlive it for a moment, and holds the quota.
        let runs = |p: &Pod| label(&p.metadata, "job-name") == name && !has_ended(p);
        let over = over(job).filter(|_| !there.there.pods.iter().any(runs));
        let mut at = match over {
            None => At::Runs,
            Some(at) => At::Over(Err(silent(GONE)), at),
        };
        if let Some(of) = counts(calls, plan.number) {
            let key = format!("{name}.{}", plan.number);
            let kept = known.remove(&key).filter(|kept| kept.started == started);
            let mut ended = kept.and_then(|kept| kept.ended).filter(|_| over.is_some());
            if let (Some(over), None) = (over, &ended) {
                match judged(on, team, there, job, (started, over), of).await {
                    Ok(said) => ended = Some(Ended { at: over, said }),
                    Err(why) => at = At::Unread(why, over),
                }
            }
            if let Some(ended) = &ended {
                at = ended.clone().read();
            }
            let (calls, plan) = (calls.to_owned(), plan.clone());
            keeps.insert(
                key,
                Kept {
                    calls,
                    plan,
                    nth,
                    started,
                    ended,
                },
            );
        }
        parts.push(Of {
            name,
            job: Some(job),
            calls: calls.to_owned(),
            plan,
            nth,
            started,
            at,
        });
    }
    // Those whose Job is gone.
    for (key, mut kept) in known {
        let ended = kept.ended.get_or_insert_with(|| Ended {
            at: crate::now(),
            said: Said::Failed(silent(GONE)),
        });
        let name = key.rsplit_once('.').map_or(key.as_str(), |(name, _)| name);
        parts.push(Of {
            name: name.to_owned(),
            job: None,
            calls: kept.calls.clone(),
            plan: kept.plan.clone(),
            nth: kept.nth,
            started: kept.started,
            at: ended.clone().read(),
        });
        keeps.insert(key, kept);
    }
    let written = keeps.iter().map(|(key, kept)| {
        let text = serde_json::to_string(kept);
        Ok((key.clone(), text.map_err(|e| e.to_string())?))
    });
    let written = written.collect::<Result<BTreeMap<_, _>, String>>()?;
    if written != was {
        on.keep(team, &written).await?;
    }
    parts.sort_by_key(|of| of.started.as_jiff());
    Ok((parts, unknown))
}
