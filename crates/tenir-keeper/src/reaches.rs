// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the proof of a task or an agent that calls models of the platform
//! waits for. A scenario that runs before the door answers its calls fails for
//! that and not for its image, and a failed verdict stays. So a proof starts
//! only once each model it names lists it and has a copy that is ready, and once
//! every pod of the door in front of models has the routes and the address it is
//! let in by.
//!
//! What the record alone says is asked first. The cluster is asked only when a
//! proof could start, and once a tick.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use tenir_cluster::gitops::ObjectRef;
use tenir_githost::{GitHost, Revision};
use tenir_packs::needs::MODEL_DOOR;
use tenir_packs::render::model_door::{self, routes_version, version_name};
use tenir_record::agent::Caller;
use tenir_record::changelog::CheckResult;
use tenir_record::model::ModelPhase;
use tenir_record::platform::{InChange, Placed, Platform};
use tenir_record::values::WorkloadRef;
use tenir_record::workload::Completeness;
use tenir_record::{Name, Snapshot};

use crate::execute::Checker;
use crate::{Error, Keeper, RecordSource, Status, branch, checks, model};

/// The first words of what the status says while a proof waits.
pub const WAITS: &str = "its proof waits until";

/// The first words of what it says when somebody has to change a file first.
pub const CANNOT_RUN: &str = "its proof cannot run";

/// What a tick knows of the proofs that wait for a model.
#[derive(Debug, Default)]
pub(crate) struct Reaches(Mutex<Known>);

#[derive(Debug, Default)]
struct Known {
    /// The commit this tick works from.
    head: Option<Revision>,
    /// What the door in front of models still waits for, once it was asked.
    door: Option<Option<String>>,
    /// The models that were asked for a ready copy, and whether they have one.
    copies: BTreeMap<WorkloadRef, bool>,
    /// The first proof that waits for the cluster, and goes on by itself.
    waits: Option<Status>,
    /// What the status says of each task whose proof waits, by the last tick
    /// that came to the proofs.
    tasks: BTreeMap<WorkloadRef, String>,
}

impl Reaches {
    fn known(&self) -> MutexGuard<'_, Known> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A tick begins, on `head`: the cluster may say something else by now.
    pub(crate) fn begins(&self, head: &Revision) {
        let mut known = self.known();
        known.head = Some(head.clone());
        known.door = None;
        known.copies.clear();
        known.waits = None;
    }

    /// What keeps the keeper from idling, when a proof waits for the door.
    pub(crate) fn waits(&self) -> Option<Status> {
        self.known().waits.clone()
    }

    pub(crate) fn tasks(&self) -> BTreeMap<WorkloadRef, String> {
        self.known().tasks.clone()
    }

    pub(crate) fn says_of_tasks(&self, tasks: BTreeMap<WorkloadRef, String>) {
        self.known().tasks = tasks;
    }
}

/// The model `named`, as the record has it, seen from its caller `me`: what
/// keeps `me` from calling it, in words for the status. `Err` when only a
/// change of a file ends that.
fn by_the_record(
    record: &Snapshot,
    platform: &Platform,
    cluster: &Name,
    me: &WorkloadRef,
    named: &WorkloadRef,
) -> Result<Option<Lacks>, String> {
    let remove = format!("remove {named} from reach.models in workloads/{me}/workload.yaml");
    let still_named = record
        .workloads
        .get(me)
        .is_some_and(|dir| dir.workload.reach.models.contains(named));
    if !still_named {
        return Ok(Some(Lacks::Words(format!(
            "Tenir has placed it on {cluster} without the model {named}, which its file names no longer"
        ))));
    }
    let Some(dir) = record.workloads.get(named) else {
        let mut retired = platform.retired_models.iter();
        let gone = retired.find(|r| r.workload() == *named).map_or_else(
            || "which the record does not hold".to_owned(),
            |r| format!("which was retired on {}", r.retired.as_str()),
        );
        return Err(format!("it calls the model {named}, {gone}: {remove}"));
    };
    let Some(serves) = &dir.workload.model else {
        return Err(format!("it calls {named}, which is not a model: {remove}"));
    };
    let caller = Caller::Workload(me.clone());
    if !serves.callers.contains(&caller) {
        return Err(format!(
            "the model {named} does not list {me} among its callers: team {} adds {me} under serve.callers in workloads/{named}/workload.yaml, or {remove}",
            named.team
        ));
    }
    let placed = platform.models.iter().find(|m| m.workload() == *named);
    let serving =
        placed.filter(|m| m.versions.iter().any(|v| v.phase == ModelPhase::Serving) && !m.stopped);
    Ok(match serving {
        None if dir.workload.completeness(dir.scenarios.len()) == Completeness::Declared => {
            Some(Lacks::Words(format!(
                "the model {named} serves, which is only declared: its team {} completes its file, or {remove}",
                named.team
            )))
        }
        None => Some(Lacks::Serving),
        Some(m) if !m.callers.contains(&caller) => Some(Lacks::Callers),
        Some(_) => None,
    })
}

/// What a caller of a model still lacks before it can call it.
#[derive(Debug, PartialEq, Eq)]
enum Lacks {
    /// The model answers nobody yet.
    Serving,
    /// The change that follows the callers of the model's file.
    Callers,
    /// Something else, in words.
    Words(String),
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// What the proof of `me`, placed with `models` under `reach.models`,
    /// waits for, in one sentence for the status. Nothing once it may start,
    /// and nothing at all for one that names no model.
    pub(crate) async fn proof_waits_for_models(
        &self,
        record: &Snapshot,
        platform: &Platform,
        me: &WorkloadRef,
        models: &[WorkloadRef],
    ) -> Result<Option<String>, Error> {
        if models.is_empty() {
            return Ok(None);
        }
        let cluster = &self.cluster;
        for named in models {
            let lacks = match by_the_record(record, platform, cluster, me, named) {
                Ok(None) => continue,
                Ok(Some(lacks)) => lacks,
                Err(why) => return Ok(Some(format!("{CANNOT_RUN}: {why}"))),
            };
            let words = match lacks {
                Lacks::Words(words) => words,
                Lacks::Serving => {
                    // Whatever keeps the model from serving, such as a change
                    // that a person closed or a decision of ops, is said there.
                    let said = self.placing.said();
                    let said = said
                        .get(named)
                        .filter(|said| {
                            model::place::by_the_record(record, cluster, named).as_ref()
                                == Some(&said.by_record)
                        })
                        .map(|said| format!(", whose status says: \"{}\"", said.words));
                    format!("the model {named} serves{}", said.unwrap_or_default())
                }
                Lacks::Callers => {
                    let closed = self.callers_closed(record, named).await?;
                    if let Some(number) = closed {
                        return Ok(Some(format!(
                            "{CANNOT_RUN}: #{number}, which writes the callers of the model {named} into the platform, was closed without a merge: reopen it, or remove {named} from reach.models in workloads/{me}/workload.yaml"
                        )));
                    }
                    format!(
                        "Tenir has written it into the callers of the model {named} on {cluster}, as the model's file has them by now"
                    )
                }
            };
            return Ok(Some(format!("{WAITS} {words}")));
        }
        let why = match self.no_copy_answers(platform, models).await {
            Some(why) => why,
            None => match self.models_door_waits(platform).await {
                Some(why) => why,
                None => return Ok(None),
            },
        };
        let words = format!("{WAITS} {why}");
        let mut known = self.reaches.known();
        if let Some(head) = &known.head {
            let revision = head.0.clone();
            known.waits.get_or_insert(Status::Applying {
                revision,
                why: format!("{me}: {words}"),
            });
        }
        Ok(Some(words))
    }

    /// The pull request that a person closed, of the change that brings the
    /// file of `named` to the platform.
    async fn callers_closed(
        &self,
        record: &Snapshot,
        named: &WorkloadRef,
    ) -> Result<Option<u64>, Error> {
        let Some(dir) = record.workloads.get(named) else {
            return Ok(None);
        };
        let name = model::place::branch(&self.branch_prefix, named, &dir.workload);
        Ok(match branch::branch(&self.host, &name).await? {
            branch::Branch::Closed(closed) => Some(closed.change.number),
            _ => None,
        })
    }

    /// The first of `models` without a copy that is ready behind each version
    /// that calls go to. The record says that a model serves from its switch
    /// on, whatever becomes of its copies. One read for each such version, once
    /// a tick.
    async fn no_copy_answers(&self, platform: &Platform, models: &[WorkloadRef]) -> Option<String> {
        let on = self.placing.on.as_deref()?;
        for named in models {
            let placed = platform.models.iter().find(|m| m.workload() == *named)?;
            let known = self.reaches.known().copies.get(named).copied();
            let answers = match known {
                Some(answers) => answers,
                None => {
                    let mut answers = true;
                    for version in placed.versions.iter().filter(|v| v.weight > 0) {
                        let name = version_name(placed, version);
                        answers &= match on.pods_of(&placed.team, &name).await {
                            Ok(pods) => model::on_cluster::one_answers(&pods, &name),
                            Err(why) => {
                                self.say_once(format!("the pods of {name} cannot be read: {why}"));
                                false
                            }
                        };
                    }
                    let mut known = self.reaches.known();
                    known.copies.insert(named.clone(), answers);
                    answers
                }
            };
            if !answers {
                return Some(format!(
                    "a copy of the model {named} is ready, and its router"
                ));
            }
        }
        None
    }

    /// What the door in front of models waits for before it answers a task or
    /// an agent as the record says. Asked once a tick.
    async fn models_door_waits(&self, platform: &Platform) -> Option<String> {
        let (head, known) = {
            let known = self.reaches.known();
            (known.head.clone(), known.door.clone())
        };
        if let Some(known) = known {
            return known;
        }
        let found = match &head {
            Some(head) => self.models_door_lacks(platform, head).await,
            None => Some("Tenir has read what main holds".to_owned()),
        };
        self.reaches.known().door = Some(found.clone());
        found
    }

    async fn models_door_lacks(&self, platform: &Platform, head: &Revision) -> Option<String> {
        // The name that a task or an agent calls and the pods that answer at it
        // come with the door's own application. Whether the rest of that one is
        // healthy is none of the door's, and neither are the models of the
        // other, which brings the routes and the network policy.
        let of_the_door = |group: &str, kind: &str, name: &str| ObjectRef {
            group: group.to_owned(),
            kind: kind.to_owned(),
            namespace: model_door::NAMESPACE.to_owned(),
            name: name.to_owned(),
        };
        let door = [
            of_the_door("apps", "Deployment", model_door::DEPLOYMENT),
            of_the_door("", "Service", model_door::WORKLOADS_SERVICE),
        ];
        let door = self
            .gitops
            .objects_applied(&self.serving_app, &head.0, &door);
        let door = door.await.map(|found| found.unsynced.is_empty());
        let routes = self.gitops.applied(&self.models, &head.0);
        let routes = routes.await.map(|found| found.synced);
        for (applied, what, app) in [
            (door, "the door in front of models", &self.serving_app),
            (
                routes,
                "the routes of the door in front of models",
                &self.models,
            ),
        ] {
            let applied = applied.unwrap_or_else(|why| {
                self.say_once(format!("Argo CD says nothing of `{}`: {why}", app.name));
                false
            });
            if !applied {
                return Some(format!(
                    "Argo CD has applied {what}, in `{}`, as the record has it by now",
                    app.name
                ));
            }
        }
        // A pod from before that has the new routes too, so only the end of the
        // roll says that they all answer at that name.
        let rolls = self
            .checker
            .rolling(model_door::NAMESPACE, model_door::DEPLOYMENT);
        if let Some(why) = rolls.await {
            return Some(format!(
                "every pod of the door in front of models is new and available: {why}"
            ));
        }
        let lags = self.models_door_lags(platform).await?;
        self.say_once(format!("the door in front of models is behind: {lags}"));
        Some("every pod of the door in front of models has the routes that list it".to_owned())
    }

    /// What keeps a pod of the door from having the routes of what the record
    /// places. Nothing once all of them do.
    pub(crate) async fn models_door_lags(&self, platform: &Platform) -> Option<String> {
        let door = platform.component(MODEL_DOOR);
        let pack = self.packs.get(MODEL_DOOR);
        let (Some(door), Some(pack)) = (door, pack) else {
            return Some("the platform has no door".to_owned());
        };
        let routes = routes_version(platform, &self.packs);
        let holds = self.checker.door_holds(&self.cluster, door, pack, &routes);
        let lags = holds.await.filter(|c| c.result != CheckResult::Passed)?;
        Some(lags.evidence)
    }

    /// The tasks whose proof waits for a model, each by the stem of its proof,
    /// with why. What waits is said in the status of its task.
    pub(crate) async fn tasks_wait_for_models(
        &self,
        record: &Snapshot,
        platform: &Platform,
    ) -> Result<BTreeMap<String, String>, Error> {
        let (mut held, mut said) = (BTreeMap::new(), BTreeMap::new());
        if self.scenarios.is_none() {
            return Ok(held);
        }
        for placed in checks::scenario::unproven(record, &self.cluster, platform) {
            let (me, models) = (&placed.workload, &placed.reach.models);
            if models.is_empty() || self.proof_has_run(placed).await? {
                continue;
            }
            let waits = self
                .proof_waits_for_models(record, platform, me, models)
                .await?;
            if let Some(why) = waits {
                said.entry(me.clone()).or_insert_with(|| why.clone());
                held.insert(checks::scenario::stem(placed), why);
            }
        }
        if !(said.is_empty() && self.reaches.tasks().is_empty()) {
            self.reaches.says_of_tasks(said);
            self.name_waits();
            // They said it on the views before these started again.
            self.name_closed_placements(record);
        }
        Ok(held)
    }

    /// Whether the scenarios of `placed` ran, and what they found is still to
    /// be written, or is in a pull request that is open or that a person closed:
    /// such a proof waits for nothing of a model.
    async fn proof_has_run(&self, placed: &Placed) -> Result<bool, Error> {
        let stem = checks::scenario::stem(placed);
        let branch = checks::scenario::branch(&self.branch_prefix, placed);
        Ok(self.proofs.has(&stem).await
            || matches!(
                branch::branch(&self.host, &branch).await?,
                branch::Branch::Open(_) | branch::Branch::Closed(_)
            ))
    }

    /// The tasks whose scenarios an upgrade of AX leaves out, with why: one
    /// that a model keeps waiting would fail for that and not for its new
    /// image, and a failed one leaves every schedule paused. `Err` with what
    /// the step waits for first: each of its merges puts the door behind the
    /// record for a moment, and that has the time that a step's objects have.
    pub async fn left_out_of_the_upgrade(
        &self,
        record: &Snapshot,
        platform: &Platform,
        change: &InChange,
    ) -> Result<Result<BTreeMap<WorkloadRef, String>, String>, Error> {
        let mut left_out = BTreeMap::new();
        // Of these tasks alone: an agent's proof is none of the step's.
        self.reaches.known().waits = None;
        for placed in &platform.workloads {
            let (me, models) = (&placed.workload, &placed.reach.models);
            let dir = record.workloads.get(me);
            if dir.is_none_or(|dir| dir.scenarios.is_empty()) {
                continue;
            }
            let waits = self.proof_waits_for_models(record, platform, me, models);
            if let Some(why) = waits.await? {
                left_out.insert(me.clone(), why);
            }
        }
        if let Some(Status::Applying { why, .. }) = self.reaches.waits()
            && self.late(record, change).await?.is_none()
        {
            return Ok(Err(why));
        }
        Ok(Ok(left_out))
    }

    /// Names what each agent and each task waits for on the views of this
    /// tick.
    pub(crate) fn name_waits(&self) {
        if let Ok(mut views) = self.views.lock()
            && let Some(views) = views.as_mut()
            && let Ok(bases) = self.view_bases.lock()
        {
            let views = &mut views.workloads;
            crate::state::rename_agent_waits(views, &bases, &self.agents_said());
            crate::state::name_agent_waits(views, &self.reaches.tasks());
        }
    }
}
