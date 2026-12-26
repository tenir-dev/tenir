// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the cluster already has of what models run on, read at each tick
//! before the keeper plans, where the plan may want any of it
//! ([`crate::plan::ForModels`]).
//!
//! A read that fails after one that worked leaves the plan with what was read
//! before, so that a moment when the API server does not answer neither
//! closes a pull request nor opens one. What is still being served is the
//! exception: nothing is removed on an old answer.
//!
//! Here too is the part of a tick that carries what only models need. It
//! comes after everything else of the platform, and what holds it holds
//! models alone.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use tenir_cluster::for_models::{Asked, Seen, Served, read};
use tenir_cluster::gitops::{AppRef, GitOpsEngine};
use tenir_githost::{ChangeStatus, Gate, GitHost, Revision};
use tenir_record::Snapshot;
use tenir_record::changelog::{CheckRecord, CheckResult, Outcome, StepResult};
use tenir_record::decision::Withdrawn;
use tenir_record::platform::{Component, InChange, Phase, Platform};
use tenir_record::values::Timestamp;

use crate::branch::Branch;
use crate::execute::{self, Checker, Transition};
use crate::in_turn::May;
use crate::model::place;
use crate::plan::{self, ForModels, Issuer, Part};
use crate::{Before, Error, Keeper, RecordSource, Status, changelog, now, past, self_update};

/// Where the keeper reads it.
pub trait ReadForModels: Send + Sync {
    fn read(&self) -> Pin<Box<dyn Future<Output = Result<Seen, String>> + Send + '_>>;
}

/// The API server, read with the keeper's own account.
pub struct ClusterForModels {
    pub reader: tenir_cluster::Reader,
    pub asked: Asked,
}

impl ReadForModels for ClusterForModels {
    fn read(&self) -> Pin<Box<dyn Future<Output = Result<Seen, String>> + Send + '_>> {
        Box::pin(read(&self.reader, &self.asked))
    }
}

/// What the keeper asks the cluster for: the KServe of its release, and the
/// applications that models need, in the namespace `argo_cd`.
pub fn asked(packs: &tenir_packs::Index, argo_cd: &str) -> Asked {
    Asked {
        kserve: packs
            .get(tenir_packs::needs::KSERVE)
            .map(|pack| pack.pin.version().to_owned())
            .unwrap_or_default(),
        applications: plan::FOR_MODELS
            .iter()
            .map(|name| AppRef {
                namespace: argo_cd.to_owned(),
                name: (*name).to_owned(),
            })
            .collect(),
    }
}

/// What the reads found: the last that worked, and why the last one failed,
/// if it did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Kept {
    seen: Option<Seen>,
    failed: Option<String>,
    /// How many reads have failed since the last that worked.
    times: u32,
}

/// How many reads in a row may fail before ops hear of it: one or two are a
/// moment when the API server did not answer.
const A_FEW: u32 = 3;

impl Kept {
    /// Takes in a read.
    pub fn take(&mut self, read: Result<Seen, String>) {
        match read {
            Ok(seen) => {
                self.seen = Some(seen);
                self.failed = None;
                self.times = 0;
            }
            Err(why) => {
                self.failed = Some(why);
                self.times = self.times.saturating_add(1);
            }
        }
    }

    /// What to plan with.
    pub fn facts(&self) -> ForModels {
        match (&self.seen, &self.failed) {
            (Some(seen), None) => ForModels::Read(Box::new(seen.clone())),
            (Some(seen), Some(why)) => {
                let seen = Box::new(Seen {
                    served: Served::Unread(why.clone()),
                    scaled: Served::Unread(why.clone()),
                    ..seen.clone()
                });
                if self.times < A_FEW {
                    ForModels::Read(seen)
                } else {
                    ForModels::Old(seen, why.clone())
                }
            }
            (None, Some(why)) => ForModels::Unread(why.clone()),
            (None, None) => ForModels::Unread("it has not read it yet".to_owned()),
        }
    }

    /// Why the last read failed.
    pub fn failing(&self) -> Option<&str> {
        self.failed.as_deref()
    }
}

/// Whether a tick that did this changed the record or a pull request. Any
/// other status waits for someone or something.
pub(crate) fn acted(status: &Status) -> bool {
    matches!(
        status,
        Status::Opened { .. } | Status::Rebuilt { .. } | Status::Merged { .. }
    )
}

/// When the keeper's ticks reached the models' part. While the rest of the
/// platform is under change they do not, and that time is none of what a
/// step for models has to be applied in.
#[derive(Debug, Default)]
pub(crate) struct Turn {
    last: Option<Timestamp>,
    /// When it was reached again after a gap, or for the first time since
    /// this keeper started.
    again: Option<Timestamp>,
}

/// How long the models' part may go without a look before that is a gap: a
/// few ticks end early whenever something else of the record moves.
const GAP: Duration = Duration::from_secs(5 * 60);

impl Turn {
    fn reached(&mut self, at: Timestamp) {
        if self.last.is_none_or(|last| past(last, GAP, at)) {
            self.again = Some(at);
        }
        self.last = Some(at);
    }

    /// Whether the keeper has looked for less than `within`.
    fn young(&self, within: Duration, at: Timestamp) -> bool {
        self.again.is_some_and(|again| !past(again, within, at))
    }
}

/// Whether an open pull request for models is still what the record leads
/// to.
enum Leads {
    Still,
    /// No more, and what it leads to now.
    Elsewhere(String),
    /// It cannot be told now, and why.
    Unknown(String),
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// Whether `branch` is of a change that only models need: of a pack that
    /// they run on, or of a model.
    pub(crate) fn of_models(&self, branch: &str) -> bool {
        branch
            .strip_prefix(&self.branch_prefix)
            .is_some_and(|rest| plan::of_models(rest) || place::of_a_model(rest))
    }

    /// Whether `branch` is of a change about the proof of a model on this
    /// cluster.
    pub(crate) fn of_a_proof(&self, branch: &str) -> bool {
        branch
            .strip_prefix(&self.branch_prefix)
            .is_some_and(|rest| place::of_a_proof(rest, &self.cluster))
    }

    /// Whether `found`, an open pull request on a branch of Tenir's, merges
    /// now: Tenir's own, once its gate passed. One for models that main moved
    /// past is built again first: Tenir goes on with the rest of the platform
    /// beside it, so what it was judged against may be gone.
    pub(crate) fn may_merge(&self, record: &Snapshot, found: &ChangeStatus) -> bool {
        found.gate == Gate::Passed
            && self.own(record, found)
            && !(self.of_models(&found.change.branch)
                && (self.rebuilds(found) || self.models_are_held()))
    }

    /// Whether the time that a step of `entry` has to be applied in runs
    /// again, since the keeper has looked at it for less than that.
    pub(crate) fn models_waited(&self, entry: &str, at: Timestamp) -> bool {
        plan::of_models(entry)
            && self
                .models_turn
                .lock()
                .is_ok_and(|turn| turn.young(self.apply_within, at))
    }

    /// The models' part of a tick. For what models run on: its pull request
    /// that waits, of those in `open`, then the change under way, then the
    /// plan's next. Then the models themselves, which wait for all of that.
    /// Nothing when there is nothing to do. A failure is a status here, so
    /// that a tick goes on past it with the rest. `others` are Tenir's other
    /// open changes: while one of them has an approval to lose, nothing here
    /// merges.
    ///
    /// No tick comes here while a change of the rest is under way or held
    /// back. Such a change may still go back whole, to the commit it began
    /// from, and what had moved here meanwhile would go back with it.
    pub(crate) async fn models_part(
        &self,
        record: &Snapshot,
        head: &Revision,
        platform: &Platform,
        open: Vec<ChangeStatus>,
        others: &[ChangeStatus],
    ) -> Option<Status> {
        if let Ok(mut turn) = self.models_turn.lock() {
            turn.reached(now());
        }
        // What the rest of the tick builds again is no business of the
        // models, and what they would build again is none of the rest's.
        let of_the_rest = self.catching_up();
        self.catch_up(None);
        let held = self.half_approved(record, others).await;
        self.hold_models(held.is_some());
        let (models, packs) = self.by_kind(open);
        let packs = packs.into_iter().next();
        let done = Box::pin(self.carry_models(record, head, platform, packs)).await;
        self.hold_models(false);
        self.catch_up(of_the_rest);
        let done = self.or_failed("what models run on", done);
        let may = held.map_or(May::Move, May::NotMerge);
        let placed = self.place_models(record, head, platform, models, may, done.as_ref());
        let placed = Box::pin(placed).await;
        let placed = self.or_failed("the models", placed);
        match done {
            Some(done) if acted(&done) => Some(done),
            done => placed.filter(|p| acted(p) || done.is_none()).or(done),
        }
    }

    fn hold_models(&self, held: bool) {
        self.models_held
            .store(held, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether no change for models merges in this tick
    /// ([`Self::half_approved`]).
    fn models_are_held(&self) -> bool {
        self.models_held.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The changes of models in `open`, and those of what they run on.
    pub(crate) fn by_kind(
        &self,
        open: Vec<ChangeStatus>,
    ) -> (Vec<ChangeStatus>, Vec<ChangeStatus>) {
        open.into_iter().partition(|c| {
            let rest = c.change.branch.strip_prefix(&self.branch_prefix);
            rest.is_some_and(place::of_a_model)
        })
    }

    pub(crate) fn or_failed(
        &self,
        what: &str,
        done: Result<Option<Status>, Error>,
    ) -> Option<Status> {
        done.unwrap_or_else(|e| {
            let error = format!("{what}: {e}");
            self.say_once(error.clone());
            Some(Status::Failed { error })
        })
    }

    /// The models' part of a tick that ends early, since `change`, the first
    /// of `others`, is open and `waits`. While the gate judges it, main stays
    /// where it is. Once the gate refused it, or it waits for a person, the
    /// models go on, if it places a task or an agent. `None` where they do
    /// not: they are then only looked at ([`Self::models_wait`]).
    pub(crate) async fn models_beside(
        &self,
        record: &Snapshot,
        head: &Revision,
        others: &[ChangeStatus],
        open: &[ChangeStatus],
        waits: &Status,
    ) -> Option<Status> {
        let platform = record.platforms.get(&self.cluster)?;
        if self.for_models.is_none() || !self.goes_beside(platform, others.first()?) {
            return None;
        }
        let done = self
            .models_part(record, head, platform, open.to_vec(), others)
            .await;
        Some(done.filter(acted).unwrap_or_else(|| waits.clone()))
    }

    /// Whether models and services go on beside `change`, which is open: it
    /// places a task or an agent, the gate does not pass it as it is, and
    /// nothing else of the platform is under change.
    pub(crate) fn goes_beside(&self, platform: &Platform, change: &ChangeStatus) -> bool {
        let moves = |c: &Component| c.change.is_some() && !plan::is_for_models(c.pack.as_str());
        matches!(change.gate, Gate::Failed { .. })
            && self.places_a_workload(change)
            && platform.build.is_none()
            && !platform.components.iter().any(moves)
    }

    /// Whether `change` places a task or an agent, or takes one off. Tenir
    /// can make such a change again from the record alone.
    pub(crate) fn places_a_workload(&self, change: &ChangeStatus) -> bool {
        let rest = change.change.branch.strip_prefix(&self.branch_prefix);
        rest.is_some_and(|rest| {
            ["place/", "place-again/", "unplace/"]
                .iter()
                .any(|kind| rest.starts_with(kind))
        })
    }

    async fn carry_models(
        &self,
        record: &Snapshot,
        head: &Revision,
        platform: &Platform,
        open: Option<ChangeStatus>,
    ) -> Result<Option<Status>, Error> {
        if let Some(change) = open {
            let passed = change.gate == Gate::Passed;
            let behind = self.host.behind(&change.head).await?;
            // What the cluster has may have changed since the pull request
            // opened, so the keeper looks once more before a merge.
            if passed && !behind {
                self.read_for_models().await;
            }
            match self.still_leads(record, &change, passed && !behind).await? {
                Leads::Elsewhere(now) => {
                    self.catch_up(Some(change));
                    self.close_stale(&now).await?;
                }
                Leads::Unknown(why) if passed && !behind => {
                    return Ok(Some(Status::Checking {
                        component: "models".into(),
                        step: change.title,
                        why: format!(
                            "#{} does not merge before the keeper has looked once more: {why}",
                            change.change.number
                        ),
                    }));
                }
                Leads::Still if passed && !behind && !self.models_are_held() => {
                    let revision = self.host.merge(&change.change).await?;
                    return Ok(Some(Status::Merged {
                        change: change.change.number,
                        revision: revision.0,
                    }));
                }
                Leads::Unknown(_) => return Ok(Some(self.waiting(change).await)),
                Leads::Still if !behind => return Ok(Some(self.waiting(change).await)),
                Leads::Still => self.catch_up(Some(change)),
            }
        }
        if let Some(component) = platform
            .components
            .iter()
            .filter(|c| plan::is_for_models(c.pack.as_str()))
            .find(|c| c.change.is_some())
        {
            if let Some(status) = self.overtaken(record, platform, component).await? {
                return Ok(Some(status));
            }
            if execute::held_back(record, &self.cluster, component.name.as_str()) {
                if let Some(stale) = self.catching_up() {
                    return Ok(Some(self.waiting(stale).await));
                }
                let over = self.over_meanwhile(record, head, component).await?;
                return Ok(over.or(Some(Status::HeldBack {
                    component: component.name.to_string(),
                })));
            }
            return self
                .continue_change(record, head, platform, component)
                .await
                .map(Some);
        }
        if let Some(status) = self.reconfigure(Part::Models, record, platform).await? {
            return Ok(Some(status));
        }
        match self.next_planned(Part::Models, record) {
            (Some(planned), _) => {
                let copies = self.part(Part::Models, record).copies;
                self.start(record, platform, &planned, &copies)
                    .await
                    .map(Some)
            }
            (None, held_by) => {
                self.close_stale("It leads to no change for models now.")
                    .await?;
                Ok(held_by.map(|component| Status::HeldBack { component }))
            }
        }
    }

    /// Ends the change of `component` when it goes to a version that this
    /// release of Tenir does not pin, as it does when Tenir itself moved
    /// meanwhile: it can render none of that change's next steps. An install
    /// is taken back, and the plan installs this release's version after it.
    /// An upgrade goes on to this release's version from where it began. A
    /// decision about the change that is still open has nothing left to ask,
    /// so the same pull request withdraws it. A removal goes on, since its
    /// files are gone already. `None` for any other change.
    async fn overtaken(
        &self,
        record: &Snapshot,
        platform: &Platform,
        component: &Component,
    ) -> Result<Option<Status>, Error> {
        let (Some(change), Some(pack)) =
            (&component.change, self.packs.get(component.pack.as_str()))
        else {
            return Ok(None);
        };
        let (name, pinned) = (&component.name, pack.pin.version());
        let to = execute::moving_to(component, change.phase);
        if change.phase == Phase::Remove || to == pinned {
            return Ok(None);
        }
        let id = &change.entry;
        let mut entry = record
            .changelog
            .get(&(self.cluster.clone(), id.clone()))
            .cloned()
            .ok_or_else(|| Error::Change(format!("the changelog entry {id} is missing")))?;
        let at = now();
        let release = self_update::this_release(&self.packs);
        let why = format!("Tenir {release} brings {name} {pinned}, and not {to}");
        changelog::finish(
            &mut entry,
            change.step.as_str(),
            StepResult::Failed,
            vec![CheckRecord {
                name: "release".into(),
                result: CheckResult::Failed,
                at,
                evidence: why.clone(),
            }],
            &self.host.head().await?.0,
            at,
        );
        let cause = format!("check/{name}/");
        let withdraws = record
            .decisions
            .iter()
            .find(|(_, d)| d.cluster == self.cluster && d.is_open() && d.cause.starts_with(&cause))
            .map(|(id, decision)| {
                let mut decision = decision.clone();
                decision.withdrawn = Some(Withdrawn {
                    at,
                    why: why.clone(),
                });
                (id.clone(), decision)
            });
        let mut next = platform.clone();
        let back = change.phase == Phase::Install || component.version == pinned;
        if change.phase == Phase::Install {
            changelog::close(&mut entry, Outcome::Undone);
            next.components.retain(|c| c.name != *name);
        } else {
            changelog::close(&mut entry, Outcome::Failed);
            for slot in next.components.iter_mut().filter(|c| c.name == *name) {
                slot.change = None;
            }
        }
        if back {
            let then = if change.phase == Phase::Install {
                format!(
                    "This takes back what it installed so far. Tenir then installs {pinned}, while a model needs it."
                )
            } else {
                format!("This puts {name} back at {pinned}.")
            };
            return self
                .open(
                    record,
                    Transition {
                        platform: next,
                        title: format!(
                            "{}: ended, since this release brings {pinned}",
                            entry.summary
                        ),
                        entry: (id.clone(), entry),
                        closes: None,
                        decision: withdraws,
                        branch: format!("{}{id}-undo-release", self.branch_prefix),
                        body: format!(
                            "{why}, so it cannot take the next step of this change. {then}"
                        ),
                    },
                )
                .await
                .map(Some);
        }
        let mut after = record.clone();
        after.platforms.insert(self.cluster.clone(), next.clone());
        after
            .changelog
            .insert((self.cluster.clone(), id.clone()), entry.clone());
        let plan = self.part(Part::Models, &after);
        let planned = plan.components.iter().find(|p| {
            p.component.name == *name
                && p.phase == Phase::Upgrade
                && !execute::declined(record, &self.cluster, &execute::stem(p))
        });
        let Some((planned, first)) = planned.and_then(|p| Some((p, p.steps.first()?))) else {
            let held = plan
                .no_model
                .or_else(|| plan.blocked.first().cloned())
                .unwrap_or_else(|| "The plan has no change of it now".into());
            return Ok(Some(Status::Checking {
                component: name.to_string(),
                step: change.step.to_string(),
                why: format!(
                    "{why}, so its upgrade stays where it is, with the files that the record has. {held}"
                ),
            }));
        };
        let new = execute::entry_id(record, &self.cluster, &execute::stem(planned));
        let branch = self.step_branch(&new, &first.id);
        if let Branch::Closed(found) = self.closed.branch(&self.host, &branch).await? {
            return self
                .record_declined(record, platform, planned, first, new, found)
                .await
                .map(Some);
        }
        if let Some(waiting) = self.awaiting_images(record, planned, &plan.copies).await {
            return Ok(Some(waiting));
        }
        let before = Before {
            words: format!(
                "{}, which is under way, ends here: {why}. This pull request goes on to {pinned} from {}, over what the steps so far brought.\n\n",
                entry.summary, component.version
            ),
            entry: (id.clone(), entry),
            withdraws,
            goes_on: Some(change.clone()),
        };
        self.open_first(record, &next, planned, Some(before))
            .await
            .map(Some)
    }

    /// Whether `change` is still what the record and the cluster lead to. A
    /// step, an end or an undo of the change under way always is. The first
    /// pull request of a change is while the plan still has that change;
    /// `whole` asks, too, whether it still has the parameters that the pull
    /// request brings.
    async fn still_leads(
        &self,
        record: &Snapshot,
        change: &ChangeStatus,
        whole: bool,
    ) -> Result<Leads, Error> {
        let branch = change.change.branch.as_str();
        let under_way = record
            .platforms
            .get(&self.cluster)
            .into_iter()
            .flat_map(|p| &p.components)
            .find(|c| c.change.is_some() && plan::is_for_models(c.pack.as_str()));
        let of = |marker: &InChange| {
            branch.starts_with(&format!("{}{}-", self.branch_prefix, marker.entry))
        };
        if under_way.and_then(|c| c.change.as_ref()).is_some_and(of)
            || branch.ends_with("-declined")
        {
            return Ok(Leads::Still);
        }
        // Nothing is closed, and nothing merges, on what was not read: for a
        // removal, whether a model is still there, and for the rest, the
        // issuer that the door in front of models would trust.
        let inputs = self.inputs_now();
        let removes = branch.starts_with(&format!("{}remove-", self.branch_prefix));
        let failing = self
            .for_models_kept
            .lock()
            .ok()
            .and_then(|kept| kept.failing().map(str::to_owned));
        let unread = match (&inputs.for_models, &inputs.issuer) {
            _ if failing.is_some() => failing,
            (Some(ForModels::Unread(why) | ForModels::Old(_, why)), _) => Some(why.clone()),
            (Some(ForModels::Read(seen)), _) if removes => match &seen.served {
                Served::Unread(why) => Some(why.clone()),
                Served::Read(_) => None,
            },
            (_, Issuer::Unread(why)) if !removes => Some(why.clone()),
            _ => None,
        };
        if let Some(why) = unread {
            return Ok(Leads::Unknown(why));
        }
        // A change may open in the pull request that ends the one before it,
        // which main does not hold yet.
        let mut after = record.clone();
        if let (Some(platform), Some(ending)) = (after.platforms.get_mut(&self.cluster), under_way)
        {
            platform.components.retain_mut(|c| {
                if c.name != ending.name {
                    return true;
                }
                let marker = c.change.take();
                if let Some(target) = marker.as_ref().and_then(|m| m.target.clone()) {
                    c.version = target;
                }
                marker.is_none_or(|m| m.phase != Phase::Remove)
            });
        }
        let plan = self.part(Part::Models, &after);
        for settings in &plan.settings {
            let id = execute::entry_id(record, &self.cluster, &settings.stem());
            if branch == format!("{}{id}", self.branch_prefix) {
                return Ok(Leads::Still);
            }
        }
        for planned in &plan.components {
            let id = execute::entry_id(record, &self.cluster, &execute::stem(planned));
            let Some(first) = planned.steps.first() else {
                continue;
            };
            if branch != self.step_branch(&id, &first.id) {
                continue;
            }
            if !whole || planned.phase == Phase::Remove {
                return Ok(Leads::Still);
            }
            let (brings, _) = self.source.record(&change.head).await?;
            let brings = brings
                .platforms
                .get(&self.cluster)
                .and_then(|p| p.component(planned.component.name.as_str()))
                .map(|c| &c.parameters);
            return Ok(if brings == Some(&planned.component.parameters) {
                Leads::Still
            } else {
                Leads::Elsewhere(format!(
                    "The cluster changed since: the {} of {} takes other settings now, and Tenir opens it again with them.",
                    if planned.phase == Phase::Install {
                        "install"
                    } else {
                        "upgrade"
                    },
                    planned.component.name
                ))
            });
        }
        Ok(Leads::Elsewhere(match plan.no_model {
            Some(why) => {
                format!("No new model is placed, and nothing more is installed for one. {why}.")
            }
            None => plan.blocked.first().cloned().unwrap_or_else(|| {
                "The cluster or the record changed since, and the plan does without it.".into()
            }),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenir_cluster::for_models::There;

    #[test]
    fn the_changes_of_what_only_models_need_are_known_by_their_names() {
        for (entry, models) in [
            ("install-cert-manager-v1-21-4-install", true),
            ("upgrade-kserve-v0-21-0-2-undo-upgrade", true),
            ("remove-model-door-v1-38-1", true),
            ("settings-model-door-0a1b2c3d4e5f", true),
            ("install-prometheus-v3-17-0-done", true),
            ("install-door-v1-38-1-install", false),
            ("upgrade-tenir-v0-9-0", false),
            ("settings-door-0a1b2c3d4e5f", false),
            ("build-lab-0-9-0", false),
            ("place/kserve-chat", false),
            ("place-model/helpdesk/chat-0a1b2c3d4e5f", false),
        ] {
            assert_eq!(plan::of_models(entry), models, "{entry}");
        }
    }

    /// While the rest of the platform is under change nobody looks at a step
    /// for models, and that time is none of what it has to be applied in.
    #[test]
    fn a_step_for_models_has_its_time_again_after_the_rest_of_the_platform_moved() {
        let at = |minute: u32| {
            let time = format!("2026-12-23T{:02}:{:02}:00Z", 8 + minute / 60, minute % 60);
            Timestamp::parse(&time).unwrap()
        };
        let within = Duration::from_secs(30 * 60);
        let mut turn = Turn::default();
        for minute in 0..=40 {
            turn.reached(at(minute));
        }
        assert!(turn.young(within, at(20)));
        assert!(!turn.young(within, at(40)), "it was looked at all along");
        // An hour of something else, and it is looked at again.
        turn.reached(at(100));
        assert!(turn.young(within, at(100)));
        assert!(turn.young(within, at(120)));
        turn.reached(at(104));
        assert!(!turn.young(within, at(140)));
    }

    #[test]
    fn a_read_that_fails_keeps_what_is_there_and_removes_nothing_on_it() {
        let seen = Seen {
            cert_manager: There::Nothing,
            kserve: There::Nothing,
            keda: There::Nothing,
            router_kinds: Vec::new(),
            default_storage_class: Some("standard".into()),
            no_application: Vec::new(),
            unpinned: Vec::new(),
            namespaces: Vec::new(),
            served: Served::Read(Vec::new()),
            scaled: Served::default(),
        };
        let mut kept = Kept::default();
        assert!(matches!(kept.facts(), ForModels::Unread(_)));
        kept.take(Err("503".into()));
        assert_eq!(kept.facts(), ForModels::Unread("503".into()));
        kept.take(Ok(seen.clone()));
        assert_eq!(kept.facts(), ForModels::Read(Box::new(seen.clone())));
        let old = Box::new(Seen {
            served: Served::Unread("503".into()),
            scaled: Served::Unread("503".into()),
            ..seen.clone()
        });
        for _ in 1..A_FEW {
            kept.take(Err("503".into()));
            assert_eq!(kept.facts(), ForModels::Read(old.clone()));
        }
        // Past a few, ops hear of it, until a read works again.
        kept.take(Err("503".into()));
        assert_eq!(kept.facts(), ForModels::Old(old.clone(), "503".into()));
        kept.take(Ok(seen.clone()));
        kept.take(Err("503".into()));
        assert_eq!(kept.facts(), ForModels::Read(old));
    }
}
