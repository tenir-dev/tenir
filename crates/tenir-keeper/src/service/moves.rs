// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The services' part of a tick: it reads the cluster, works out what each
//! service leads to ([`super::leads`]), starts the proofs, and holds Tenir's
//! open changes of services to that. One is merged, built again on main, left
//! to wait, or closed.
//!
//! The loop over the changes is written as the one of models is
//! (`crate::model::place`), and is not the same one: that one's changes carry
//! decisions and the words of a model's every step.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::time::Duration;

use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::{ChangeStatus, Files, Gate, GitHost, NewChange, Revision};
use tenir_packs::render::door::tenir_image;
use tenir_record::charter::WorkloadType;
use tenir_record::platform::Platform;
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::{Name, RecordPath, Snapshot};

use super::leads::{Do, Lead, Look, Of, Remembers};
use super::on_cluster::OnCluster;
use super::rounds::name;
use super::{Kind, Said, by_the_record};
use crate::branch::{self, Branch};
use crate::execute::{self, Checker};
use crate::for_models::acted;
use crate::in_turn::{May, Unpassed};
use crate::{Error, Keeper, RecordSource, Status};

/// What a tick found of one service, and what the status says of its changes.
struct Found {
    of: Of,
    steps: Vec<String>,
}

impl Found {
    fn words(&self) -> String {
        let mut words = self.of.line.clone();
        let steps = self.of.notes.iter().chain(&self.steps);
        for (i, step) in steps.enumerate() {
            // The first follows what is said in a word or two.
            let joins = if i > 0 || words.contains("; ") {
                ". "
            } else {
                "; "
            };
            words.push_str(joins);
            words.push_str(step);
        }
        words
    }
}

impl Lead {
    fn now(&self, at: Option<&str>) -> String {
        let at = at.map(|at| format!(" in {at}")).unwrap_or_default();
        format!("Tenir {}{at}", self.is)
    }

    fn after(&self, at: Option<&str>, after: &str) -> String {
        let at = at.map(|at| format!(" in {at}")).unwrap_or_default();
        format!("Tenir {}{at} after {after}", self.does)
    }

    /// While `number` brings its team another service, which is the first.
    fn after_the_first(&self, number: u64) -> String {
        format!(
            "Tenir {} once #{number}, which brings {} its first service, is merged",
            self.does, self.workload.team
        )
    }

    fn closed(&self, number: u64) -> String {
        format!(
            "#{number}, which {}, was closed without a merge. Tenir goes on once someone opens it again",
            self.does
        )
    }

    fn change(&self, files: Files) -> NewChange {
        NewChange {
            branch: self.branch.clone(),
            title: self.title.clone(),
            body: self.body.clone(),
            files,
        }
    }

    /// `platform` once the change is merged.
    fn on(&self, platform: &Platform) -> Platform {
        let mut next = platform.clone();
        if let Some(entry) = &self.next {
            next.services.retain(|s| s.workload != entry.workload);
            next.services.push(entry.clone());
            next.services.sort_by(|a, b| a.workload.cmp(&b.workload));
        }
        next
    }
}

/// How long may lie between two looks at the services that count as one
/// stretch, however often the keeper ticks.
const GAP: Duration = Duration::from_secs(2 * 60);

/// What the status says of each service. One that waits for others says what
/// those wait for themselves.
fn all_words(found: &BTreeMap<WorkloadRef, Found>) -> BTreeMap<WorkloadRef, String> {
    let words = found.iter().map(|(w, one)| {
        let mut words = one.words();
        for other in &one.of.waits_for {
            if let Some(theirs) = found.get(other) {
                words.push_str(&format!(". {other} is {}", theirs.words()));
            }
        }
        (w.clone(), words)
    });
    words.collect()
}

/// Whether `change` may be of the service `w`, by its branch.
fn is_of<H, S, G, C>(keeper: &Keeper<H, S, G, C>, change: &ChangeStatus, w: &WorkloadRef) -> bool {
    let rest = change.change.branch.strip_prefix(&keeper.branch_prefix);
    rest.is_some_and(|rest| {
        let mut kinds = Kind::ALL.iter();
        let of = kinds.find_map(|kind| rest.strip_prefix(kind.prefix()));
        of.is_some_and(|of| of.starts_with(&format!("{w}-")))
    })
}

/// What a tick that ended before the services' turn makes them wait for, where
/// it is not a change.
fn after_words(status: &Status) -> Option<String> {
    Some(match status {
        Status::Held { .. } => "ops lift the hold in the charter".to_owned(),
        Status::Proving { workload, .. } => {
            format!("the scenarios of {workload}, which run now")
        }
        Status::Refused { .. } | Status::Unnamed { .. } => {
            "every commit on main has passed the gate".to_owned()
        }
        Status::Invalid { .. } => "the errors in the record are mended".to_owned(),
        _ => return None,
    })
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// Whether `change` is of a service, on this cluster. One that records a
    /// proof alone touches no file of the platform.
    pub(crate) fn of_a_service_here(&self, change: &ChangeStatus) -> bool {
        let ours = [
            format!("platform/{}/", self.cluster),
            format!("changelog/{}/", self.cluster),
        ];
        self.of_services(&change.change.branch)
            && change
                .paths
                .iter()
                .any(|path| ours.iter().any(|dir| path.starts_with(dir)))
    }

    /// The services' part of a tick. Nothing when there is nothing to do. A
    /// failure is a status here, so that a tick goes on past it with the rest.
    /// `open` are Tenir's open changes of services, and `others` its other
    /// ones: while one of them has an approval to lose, nothing here merges.
    pub(crate) async fn services_part(
        &self,
        record: &Snapshot,
        head: &Revision,
        platform: &Platform,
        open: Vec<ChangeStatus>,
        others: &[ChangeStatus],
    ) -> Option<Status> {
        self.services.on.as_ref()?;
        let held = self.half_approved(record, others).await;
        let may = held.map_or(May::Move, May::NotMerge);
        let done = Box::pin(self.carry_services(record, head, platform, open, may)).await;
        self.or_failed("the services", done)
    }

    /// What goes on beside `waits`, the status of the first of `others`, which
    /// is open: the models, and then the services, where that change places a
    /// task or an agent and waits for a person. `look` is taken back once the
    /// models had their turn.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn go_on_beside(
        &self,
        record: &Snapshot,
        head: &Revision,
        others: &[ChangeStatus],
        for_models: &[ChangeStatus],
        for_services: Vec<ChangeStatus>,
        waits: Status,
        look: &mut Option<crate::in_turn::Look>,
    ) -> Status {
        let models = self.models_beside(record, head, others, for_models, &waits);
        if let Some(status) = Box::pin(models).await {
            *look = None;
            if acted(&status) {
                return status;
            }
        }
        let (Some(platform), Some(change)) = (record.platforms.get(&self.cluster), others.first())
        else {
            return waits;
        };
        if !self.goes_beside(platform, change) {
            return waits;
        }
        let done = self.services_part(record, head, platform, for_services, others);
        done.await.filter(acted).unwrap_or(waits)
    }

    /// The services in a tick that ended with `status` before their turn: what
    /// is known of them is read again, and their status says what they wait
    /// for. Nothing of them starts or changes.
    pub(crate) async fn services_wait(&self, status: &Status) {
        if self.services.on.is_none() || self.services.has_looked() {
            return;
        }
        let read = self.record.lock().ok().and_then(|last| last.clone());
        // A tick that read nothing shows again what the last one saw, with what
        // the services are at now.
        let record = match read {
            Some(record) => Some(record),
            None => self.services.last().clone().map(|(record, mut views)| {
                views.moves.clear();
                if let Ok(mut now) = self.views.lock() {
                    now.get_or_insert(views);
                }
                record
            }),
        };
        let Some(record) = record.filter(|record| self.has_services(record)) else {
            return;
        };
        let platform = self.platform_of(&record);
        let after = match after_words(status) {
            Some(after) => after,
            None => self.after(&platform, status).await,
        };
        let open = self.open_now().await.unwrap_or_default();
        let open = open
            .into_iter()
            .filter(|c| self.of_a_service_here(c) && self.own(&record, c))
            .collect();
        let head = Revision(String::new());
        let looked = self.carry_services(&record, &head, &platform, open, May::Look(after));
        let looked = Box::pin(looked).await;
        self.or_failed("the services", looked);
    }

    /// Carries every service of the record one step on.
    async fn carry_services(
        &self,
        record: &Snapshot,
        head: &Revision,
        platform: &Platform,
        open: Vec<ChangeStatus>,
        may: May,
    ) -> Result<Option<Status>, Error> {
        let (Some(on), Some(charter)) =
            (self.services.on.clone(), record.charters.get(&self.cluster))
        else {
            return Ok(None);
        };
        self.services.looked.store(true, Ordering::Relaxed);
        let known: BTreeSet<WorkloadRef> = platform
            .services
            .iter()
            .map(|s| s.workload.clone())
            .chain(
                record
                    .workloads
                    .iter()
                    .filter(|(_, dir)| dir.workload.workload_type == WorkloadType::Service)
                    .map(|(w, _)| w.clone()),
            )
            .collect();
        self.services.remembers().retain(|w, _| known.contains(w));
        if known.is_empty() && open.is_empty() {
            self.services.said().clear();
            return Ok(None);
        }
        let mut shown = BTreeMap::new();
        for service in &platform.services {
            let team = &service.workload.team;
            if !shown.contains_key(team) {
                shown.insert(team.clone(), on.shown(team).await);
            }
        }
        let mut heads = BTreeMap::new();
        let mut unsure = Vec::new();
        for change in &open {
            match self.only_tenir_pushed(change).await {
                Some(true) => {
                    if let Ok((there, _)) = self.source.record(&change.head).await {
                        heads.insert(change.change.branch.clone(), there);
                    }
                }
                Some(false) if !matches!(may, May::Look(_)) => {
                    self.withdraw_change(
                        change,
                        "Somebody else pushed to its branch, and what Tenir writes there is taken for its own word. Tenir opens the change again as it made it.",
                    )
                    .await?;
                    self.forget_open();
                }
                Some(false) => {}
                None => unsure.push(change),
            }
        }
        // What was withdrawn is not open any more, and what the Git host cannot
        // tell of yet stays as it is.
        let withdrawn = |change: &&ChangeStatus| {
            let is_unsure = unsure
                .iter()
                .any(|c| c.change.number == change.change.number);
            is_unsure || heads.contains_key(&change.change.branch) || matches!(may, May::Look(_))
        };
        let open: Vec<ChangeStatus> = open.iter().filter(withdrawn).cloned().collect();
        // A namespace is looked at until the first service of its team is there.
        let mut taken = BTreeMap::new();
        for w in &known {
            if !shown.contains_key(&w.team) && !taken.contains_key(&w.team) {
                taken.insert(w.team.clone(), on.is_taken(&w.team).await);
            }
        }
        let scales = on.scales().await;
        let unapplied = self.services.unapplied();
        let unapplied =
            unapplied.map(|why| why.words(record, &self.cluster, &self.packs, &self.inputs));
        let image = tenir_image(platform, &self.packs);
        let declined = self.services.declined().clone();
        let first_seen: BTreeMap<WorkloadRef, Timestamp> = {
            let remembers = self.services.remembers();
            let all = remembers.iter().map(|(w, of)| (w.clone(), of.first));
            all.collect()
        };
        let look = Look {
            record,
            cluster: &self.cluster,
            charter,
            platform,
            image: &image,
            now: on.now(),
            shown: &shown,
            prefix: &self.branch_prefix,
            scales: &scales,
            taken: &taken,
            open: &heads,
            declined: &declined,
            first_seen: &first_seen,
            gap: GAP.max(self.ticks_every * 4),
            unapplied: unapplied.as_deref(),
        };
        let mut found = BTreeMap::new();
        for w in &known {
            let of = {
                let mut remembers = self.services.remembers();
                let remembers = remembers
                    .entry(w.clone())
                    .or_insert_with(|| Remembers::new("", look.now));
                look.of(w, remembers)
            };
            let steps = Vec::new();
            found.insert(w.clone(), Found { of, steps });
        }
        for change in unsure {
            let its = found.iter_mut().filter(|(w, _)| is_of(self, change, w));
            for (_, found) in its {
                found.of.holds = true;
                found.of.does.clear();
                found.steps.push(format!(
                    "#{} waits until the Git host says who pushed to it",
                    change.change.number
                ));
            }
        }
        let held: BTreeSet<WorkloadRef> = found
            .iter()
            .filter(|(_, found)| found.of.holds)
            .map(|(w, _)| w.clone())
            .collect();
        self.do_on_the_cluster(on.as_ref(), &may, &mut found).await;
        let moved = self
            .move_services(record, head, platform, &open, &may, &held, &mut found)
            .await;
        let words = all_words(&found);
        self.say_services(record, &found, &words);
        let moved = moved?;
        if moved.as_ref().is_some_and(acted) {
            return Ok(moved);
        }
        let busy = found.iter().find(|(_, found)| found.of.busy);
        Ok(moved.or_else(|| {
            busy.map(|(w, found)| Status::Materialising {
                workload: w.to_string(),
                why: words.get(w).cloned().unwrap_or_else(|| found.words()),
            })
        }))
    }

    /// Starts the proofs that are due and has those go that are over.
    async fn do_on_the_cluster(
        &self,
        on: &dyn OnCluster,
        may: &May,
        found: &mut BTreeMap<WorkloadRef, Found>,
    ) {
        for (w, Found { of, .. }) in found {
            for step in std::mem::take(&mut of.does) {
                match (step, may) {
                    (Do::Start { before, .. }, May::Look(after)) => {
                        of.says(&before, &format!("Tenir runs its scenarios after {after}"));
                    }
                    (_, May::Look(_)) => {}
                    (
                        Do::Start {
                            job,
                            before,
                            began,
                            cannot,
                        },
                        _,
                    ) => {
                        let started = match on.guarded(&w.team).await {
                            Ok(()) => on.start(&w.team, &job).await,
                            Err(why) => Err(why),
                        };
                        let words = match started {
                            Ok(()) => began,
                            Err(why) => format!("{cannot}{why}. Tenir tries again by itself"),
                        };
                        of.says(&before, &words);
                    }
                    (Do::Again(job), _) => match on.delete(&w.team, &job).await {
                        Ok(()) => {
                            let mut remembers = self.services.remembers();
                            if let Some(remembers) = remembers.get_mut(w) {
                                remembers.told_nothing(name(&job.metadata));
                            }
                        }
                        Err(why) => self.say_once(format!(
                            "the proof {} of {w} told nothing and could not be deleted: {why}",
                            name(&job.metadata)
                        )),
                    },
                    (Do::Clean(job), _) => {
                        if let Err(why) = on.delete(&w.team, &job).await {
                            self.say_once(format!(
                                "the proof {} of {w}, which is over, could not be deleted: {why}",
                                name(&job.metadata)
                            ));
                        }
                    }
                }
            }
        }
    }

    /// Holds Tenir's open changes of services to what the services lead to
    /// now, then opens the first that is not open. `may` is what this tick
    /// lets them do. What is open of one of the services `held` stays.
    #[allow(clippy::too_many_arguments)]
    async fn move_services(
        &self,
        record: &Snapshot,
        head: &Revision,
        platform: &Platform,
        open: &[ChangeStatus],
        may: &May,
        held: &BTreeSet<WorkloadRef>,
        found: &mut BTreeMap<WorkloadRef, Found>,
    ) -> Result<Option<Status>, Error> {
        let moves = !matches!(may, May::Look(_));
        let leads: Vec<Lead> = found.values().flat_map(|f| f.of.leads.clone()).collect();
        let mut says = |lead: &Lead, words: String| {
            if let Some(found) = found.get_mut(&lead.workload) {
                found.steps.push(words);
            }
        };
        let mut waits = None;
        // The open change that brings each team its first service. Ops are asked
        // whether the team may have one, and once is enough.
        let mut first: BTreeMap<Name, u64> = BTreeMap::new();
        for change in open {
            let at = format!("#{}", change.change.number);
            let Some(lead) = leads.iter().find(|l| l.branch == change.change.branch) else {
                if moves && !held.iter().any(|w| is_of(self, change, w)) {
                    self.withdraw_change(
                        change,
                        "The service, its file, its copies or what its scenarios came to are not as they were, and Tenir opens what the service leads to now.",
                    )
                    .await?;
                    self.forget_open();
                }
                continue;
            };
            let refused = matches!(change.gate, Gate::Failed { .. })
                && matches!(self.unpassed(change).await, Unpassed::Refuses(_));
            // One that the gate refuses asks ops for nothing.
            if lead.is_first && !refused {
                let team = lead.workload.team.clone();
                first.entry(team).or_insert(change.change.number);
            }
            let passed = change.gate == Gate::Passed;
            says(
                lead,
                match (&change.gate, may.after()) {
                    (Gate::Failed { .. }, _) => lead.now(Some(&self.gate_words(change).await)),
                    (_, Some(after)) => lead.after(Some(&at), after),
                    (Gate::Pending | Gate::Passed, None) => lead.now(Some(&at)),
                },
            );
            if moves {
                let behind = self.host.behind(&change.head).await?;
                let mut fits = !behind;
                if behind {
                    let files = match self.files_of_service(record, platform, lead) {
                        Ok(files) => files,
                        Err(why) => {
                            self.say_once(format!("{at} could not be built again: {why}"));
                            continue;
                        }
                    };
                    // One that passed, or that people have approved, stays as
                    // it is while merging it gives the same.
                    let keeps = passed
                        || (!change.approvals.is_empty()
                            && !matches!(self.unpassed(change).await, Unpassed::Refuses(_)));
                    fits = keeps && self.fits(record, head, change, &files).await?;
                    if !fits {
                        self.host
                            .rebuild_change(&change.change, &change.head, lead.change(files))
                            .await?;
                        if keeps {
                            self.say_built_again(change).await;
                        }
                        return Ok(Some(Status::Rebuilt {
                            change: change.change.number,
                            title: lead.title.clone(),
                        }));
                    }
                }
                let is_held = held.contains(&lead.workload);
                if *may == May::Move && passed && fits && !is_held {
                    let revision = self.host.merge(&change.change).await?;
                    return Ok(Some(Status::Merged {
                        change: change.change.number,
                        revision: revision.0,
                    }));
                }
            }
            let waiting = self.waiting(change.clone()).await;
            waits.get_or_insert(waiting);
        }
        let mut opened = None;
        for lead in &leads {
            if open.iter().any(|c| c.change.branch == lead.branch) {
                continue;
            }
            if let May::Look(after) = may {
                says(lead, lead.after(None, after));
                continue;
            }
            match self.closed.branch(&self.host, &lead.branch).await? {
                Branch::Free | Branch::Orphan | Branch::Merged(_) => {
                    self.services.declined().remove(&lead.branch);
                }
                Branch::Open(_) => continue,
                Branch::Closed(closed) => {
                    self.services.declined().insert(lead.branch.clone());
                    says(lead, lead.closed(closed.change.number));
                    continue;
                }
            }
            if let Some(number) = first.get(&lead.workload.team).filter(|_| lead.is_first) {
                says(lead, lead.after_the_first(*number));
                continue;
            }
            if opened.is_some() {
                says(lead, lead.now(None));
                continue;
            }
            // One that does not render holds up no other.
            let files = match self.files_of_service(record, platform, lead) {
                Ok(files) => files,
                Err(why) => {
                    says(
                        lead,
                        format!("Tenir cannot make the change \"{}\": {why}", lead.title),
                    );
                    continue;
                }
            };
            let number = branch::open(&self.host, lead.change(files)).await?.number;
            says(lead, lead.now(Some(&format!("#{number}"))));
            if lead.is_first {
                first.insert(lead.workload.team.clone(), number);
            }
            // One a tick. The others say what they wait for.
            opened = Some(Status::Opened {
                change: number,
                title: lead.title.clone(),
            });
        }
        Ok(opened.or(waits))
    }

    /// Whether nobody but Tenir pushed the head of `open`. Nothing while the Git
    /// host cannot say, which it may a little later.
    async fn only_tenir_pushed(&self, open: &ChangeStatus) -> Option<bool> {
        let number = open.change.number;
        let known = self.services.ours().get(&number).cloned();
        if let Some((_, is_ours)) = known.filter(|(head, _)| *head == open.head) {
            return Some(is_ours);
        }
        let pushers = match self.host.pushers(&open.change).await {
            Ok(Some(pushers)) => pushers,
            Ok(None) => return None,
            Err(why) => {
                self.say_once(format!("who pushed to #{number} could not be read: {why}"));
                return None;
            }
        };
        let mut pushers = pushers.iter();
        let is_ours = pushers.all(|by| by.eq_ignore_ascii_case(&open.author));
        let known = (open.head.clone(), is_ours);
        self.services.ours().insert(number, known);
        Some(is_ours)
    }

    /// The files of the change that `lead` makes, or why they cannot be made.
    fn files_of_service(
        &self,
        record: &Snapshot,
        platform: &Platform,
        lead: &Lead,
    ) -> Result<Files, String> {
        let mut files = if lead.next.is_some() {
            execute::platform_files(record, &self.cluster, &self.packs, &lead.on(platform))?
        } else {
            Files::new()
        };
        if let Some((id, entry)) = &lead.entry {
            let path = RecordPath::ChangelogEntry {
                cluster: self.cluster.clone(),
                entry: id.clone(),
            };
            let text = serde_saphyr::to_string(entry).map_err(|e| e.to_string())?;
            files.insert(path.to_string(), Some(text.into_bytes()));
        }
        Ok(files)
    }

    /// Has the status say what this tick found from now on: its views were
    /// made before this part of it.
    fn say_services(
        &self,
        record: &Snapshot,
        found: &BTreeMap<WorkloadRef, Found>,
        words: &BTreeMap<WorkloadRef, String>,
    ) {
        let said = found.iter().filter_map(|(w, found)| {
            let (_, by_record) = by_the_record(record, &self.cluster, w)?;
            let said = Said {
                by_record,
                state: found.of.state,
                words: words.get(w).cloned().unwrap_or_else(|| found.words()),
                view: found.of.view.clone(),
            };
            Some((w.clone(), said))
        });
        *self.services.said() = said.collect();
        if let Ok(mut views) = self.views.lock()
            && let Some(views) = views.as_mut()
        {
            self.services
                .name(&mut views.workloads, record, &self.cluster);
            crate::state::name_gate(&mut views.workloads, &self.gate.words());
            let read = self.record.lock().ok().and_then(|last| last.clone());
            if let Some(read) = read {
                *self.services.last() = Some((read, views.clone()));
            }
            // Another step of the tick starts its words again from these.
            if let Ok(mut bases) = self.view_bases.lock() {
                for view in &views.workloads {
                    if found.keys().any(|w| w.to_string() == view.workload) {
                        bases.insert(view.workload.clone(), view.because.clone());
                    }
                }
            }
        }
    }
}

impl Of {
    /// Has the status say `words` after `before`: as the line itself, where
    /// that goes on from it, and beside the line otherwise.
    fn says(&mut self, before: &str, words: &str) {
        let words = format!("{before}{words}");
        if words.starts_with(&self.line) {
            self.line = words;
        } else {
            self.notes.push(words);
        }
    }
}
