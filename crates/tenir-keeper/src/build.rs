// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The first build of an empty cluster. On a cluster whose record holds
//! nothing but Argo CD and Tenir as `tenir install` applied them, the plan is
//! one change: a pull request that brings every install step of every
//! component, which the gate judges step by step. Once it has merged, Argo
//! CD applies the steps in their waves, and the keeper checks each in turn,
//! once its objects are applied, with the checks a step has today. It holds
//! what each check found until the build ends, done or undone whole, in one
//! pull request that writes it all into the build's changelog entry. A
//! keeper that restarts midway checks again what it held: each check is a
//! read of the cluster, and an install step has no action of its own.

use std::collections::{BTreeMap, BTreeSet};

use tenir_cluster::gitops::{GitOpsEngine, ObjectRef};
use tenir_githost::{ChangeStatus, Gate, GitHost, Revision};
use tenir_packs::Pack;
use tenir_packs::model::Step;
use tenir_packs::render::{ArgoCd, render, step_objects};
use tenir_record::changelog::{
    ChangelogEntry, ChangelogKind, CheckRecord, CheckResult, Outcome, Rule, StepResult,
};
use tenir_record::charter::Authority;
use tenir_record::decision::DecisionOption;
use tenir_record::platform::{Build, Component, Phase, Platform};
use tenir_record::values::Timestamp;
use tenir_record::{ChangeClass, Decision, Id, Name, Snapshot, UndoKind, Version};

use crate::branch::{self, Branch};
use crate::checks::waits::{Cure, StepWait};
use crate::execute::{self, Checker, Transition};
use crate::plan::{self, Part, Planned};
use crate::state::BuildWaits;
use crate::{Error, Keeper, RecordSource, Status, changelog, now, past, self_update};

/// The packs that `tenir install` applies before the record holds anything:
/// an undo keeps them, as they were installed.
const BOOTSTRAP: &[&str] = tenir_charter::build::BOOTSTRAP;

/// One step of a build, as the keeper checks it.
struct BuildStep<'p> {
    /// Its id in the build's entry: `<component>-<step>`.
    id: String,
    component: Component,
    pack: &'p Pack,
    step: &'p Step,
    objects: Vec<ObjectRef>,
    /// Its sync wave: Argo CD applies a later wave only once this one's
    /// objects are healthy.
    wave: u32,
}

/// What the keeper holds of a step that passed its checks, until the pull
/// request that ends the build writes it.
#[derive(Debug, Clone)]
pub(crate) struct Passed {
    pub checks: Vec<CheckRecord>,
    pub at: Timestamp,
    /// The record's revision its objects were applied at.
    pub revision: String,
}

/// An object's reference as the GitOps engine names it, from its
/// `apiVersion`: the group before the slash, none for the core group.
pub(crate) fn object_ref(object: &tenir_packs::render::StepObject) -> ObjectRef {
    let group = object
        .api_version
        .rsplit_once('/')
        .map_or("", |(group, _)| group);
    ObjectRef {
        group: group.to_owned(),
        kind: object.kind.clone(),
        namespace: object.namespace.clone(),
        name: object.name.clone(),
    }
}

/// The id of a step in a build's entry.
fn step_id(component: &Name, step: &Name) -> String {
    format!("{component}-{step}")
}

/// A class as the record writes it, such as `platform-install`.
fn class_word(class: ChangeClass) -> String {
    serde_json::to_value(class)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn undo_word(undo: UndoKind) -> String {
    serde_json::to_value(undo)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// `a`, `a and b`, `a, b and c`.
pub(crate) fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// A build's entry stem: `build-<cluster>-<release>`, the dots of the
/// release as dashes.
pub(crate) fn stem(cluster: &Name, release: &str) -> String {
    format!("build-{cluster}-{}", release.replace('.', "-"))
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// On an empty cluster, the plan is one build and never step by step:
    /// this opens it, or says what holds it. `None` when the cluster is not
    /// empty, or when the plan installs nothing it may build.
    ///
    /// The build holds every component the plan installs, Argo CD's and
    /// Tenir's among them, as `tenir install` applied them: after an undo
    /// the record keeps both, and the next build checks their steps again.
    pub(crate) async fn build_or_wait(
        &self,
        record: &Snapshot,
        head: &Revision,
        platform: &Platform,
        ax_changed: bool,
    ) -> Result<Option<Status>, Error> {
        if !tenir_charter::build::empty(record.platforms.get(&self.cluster)) {
            return Ok(None);
        }
        let mut bare = record.clone();
        if let Some(p) = bare.platforms.get_mut(&self.cluster) {
            p.components
                .retain(|c| !BOOTSTRAP.contains(&c.pack.as_str()));
        }
        // What only models need is never in the build: a build is one change
        // that ends or goes back whole, and tasks and agents wait for no
        // models' pack. It comes after it, each pack as a change of its own.
        let plan = self.part(Part::Platform, &bare);
        let installs: Vec<Planned> = plan
            .components
            .into_iter()
            .filter(|p| p.phase == Phase::Install)
            .collect();
        // Nothing to build that the cluster lacks.
        if installs
            .iter()
            .all(|p| platform.component(p.component.name.as_str()).is_some())
        {
            return Ok(None);
        }
        let release = self_update::this_release(&self.packs);
        let stem = stem(&self.cluster, &release);
        // Ops declined the platform: it is not offered again, whole or step
        // by step, until another release's build.
        if execute::declined(record, &self.cluster, &stem) {
            let title = format!("Build the platform on {}", self.cluster);
            let line = self
                .recorded_decline(record, &stem, None, &title, None)
                .await;
            return Ok(Some(Status::Declined {
                title,
                change: line.number,
                way_back: line.way_back,
            }));
        }
        // A failed build's decision holds the next one back, whole.
        if let Some(held) = installs
            .iter()
            .find(|p| execute::held_back(record, &self.cluster, p.component.name.as_str()))
        {
            let held = Status::HeldBack {
                component: held.component.name.to_string(),
            };
            return self
                .beside(record, head, platform, ax_changed, held)
                .await
                .map(Some);
        }
        // A component ops left out stays out, and so does what needs it.
        let mut left: BTreeSet<String> = installs
            .iter()
            .filter(|p| {
                execute::left(
                    record,
                    &self.cluster,
                    p.component.name.as_str(),
                    &p.component.version,
                )
            })
            .map(|p| p.component.pack.to_string())
            .collect();
        if left.iter().any(|pack| BOOTSTRAP.contains(&pack.as_str())) {
            // Ops chose to build nothing for now.
            return Ok(Some(Status::Idle {
                revision: head.0.clone(),
            }));
        }
        loop {
            let more: Vec<String> = installs
                .iter()
                .filter(|p| !left.contains(p.component.pack.as_str()))
                .filter(|p| {
                    self.packs
                        .get(p.component.pack.as_str())
                        .is_some_and(|pack| {
                            pack.pin.needs.keys().any(|n| left.contains(n.as_str()))
                        })
                })
                .map(|p| p.component.pack.to_string())
                .collect();
            if more.is_empty() {
                break;
            }
            left.extend(more);
        }
        let built: Vec<Planned> = installs
            .into_iter()
            .filter(|p| !left.contains(p.component.pack.as_str()))
            .collect();
        if built
            .iter()
            .all(|p| platform.component(p.component.name.as_str()).is_some())
        {
            return Ok(None);
        }
        let room = self.room_words(record, platform, &built).await;
        self.open_build(record, platform, &built, &plan.summary, room)
            .await
            .map(Some)
    }

    /// What the build's change and the keeper's status say of the room, when
    /// the cluster seems to lack it for what a build that serves agents
    /// installs. Room is said, and is no gate. The
    /// count is the sum that `tenir preflight` judges, `platform/room`: the
    /// packs' rooms, the worker pool as the plan sizes it, the door's pods
    /// and a session driver's two pods for each team with an accepted agent,
    /// against what the schedulable nodes have free; what runs already is
    /// left out. Beside it, each single pod that one node must hold, one
    /// worker of the pool and each pack's largest pod as its `room` says,
    /// against the freest node: the largest is named, and each that fits no
    /// node. The build opens all the same: a cluster may add nodes on
    /// demand, and the count cannot know that every pod fits one node.
    /// Nothing when there is room, when the room cannot be read, and for a
    /// build without the door, of a platform of tasks alone.
    async fn room_words(
        &self,
        record: &Snapshot,
        platform: &Platform,
        built: &[Planned],
    ) -> Option<String> {
        use tenir_packs::requirements::{cpu, memory};
        if !built.iter().any(|p| p.component.pack.as_str() == "door") {
            return None;
        }
        let pool = built.iter().find_map(|p| {
            let pack = self.packs.get(p.component.pack.as_str())?;
            (pack.name.as_str() == "worker-pool")
                .then(|| tenir_packs::sizing::pool_of(&p.component, pack))
                .flatten()
        })?;
        let room = self.checker.capacity().await?;
        let teams: BTreeSet<&Name> = record
            .workloads
            .iter()
            .filter(|(_, dir)| crate::materialise::accepts_agent(dir))
            .map(|(w, _)| &w.team)
            .collect();
        // Argo CD and Tenir, as `tenir install` applied them, run already:
        // the build holds them, and their pods' requests are the nodes'.
        let there: Vec<&str> = platform
            .components
            .iter()
            .map(|c| c.pack.as_str())
            .collect();
        let finding = tenir_packs::planned_room(
            built
                .iter()
                .filter_map(|p| self.packs.get(p.component.pack.as_str())),
            &there,
            &pool,
            &tenir_packs::sizing::agents_parts(true, teams),
            &tenir_packs::Observations {
                capacity: Some(room.capacity.clone()),
                ..tenir_packs::Observations::default()
            },
        );
        // The single pods that one node must hold: one worker of the pool,
        // and the largest pod of each pack in the build, as its `room`
        // says. The largest is named, and each that fits no node.
        let mut pods = vec![(
            "one worker of the pool".to_owned(),
            pool.cpu.millis(),
            pool.memory.millis() / 1000,
        )];
        for planned in built {
            let Some(pack) = self.packs.get(planned.component.pack.as_str()) else {
                continue;
            };
            if there.contains(&pack.name.as_str()) {
                continue;
            }
            for requirement in &pack.requires {
                if let tenir_packs::Check::Room {
                    largest_pod: Some(pod),
                    ..
                } = &requirement.check
                {
                    pods.push((
                        format!("{}'s pod {}", pack.name, pod.name),
                        pod.cpu.millis(),
                        pod.memory.millis() / 1000,
                    ));
                }
            }
        }
        pods.sort_by_key(|(_, c, m)| std::cmp::Reverse((*c, *m)));
        let unfit: Vec<&str> = pods
            .iter()
            .filter(|(_, c, m)| !room.fits_a_node(*c, *m))
            .map(|(what, _, _)| what.as_str())
            .collect();
        match finding.status {
            tenir_packs::Status::NotMet => {}
            tenir_packs::Status::Met if !unfit.is_empty() => {}
            _ => return None,
        }
        let asks =
            |(what, c, m): &(String, u128, u128)| format!("{what}, {} and {}", cpu(*c), memory(*m));
        let most_cpu = &pods[0];
        let most_memory = pods.iter().max_by_key(|(_, c, m)| (*m, *c))?;
        let largest = if std::ptr::eq(most_cpu, most_memory) {
            format!("The largest pod it installs is {}", asks(most_cpu))
        } else {
            format!(
                "The pod it installs that asks the most CPU is {}, and the one that asks the most memory {}",
                asks(most_cpu),
                asks(most_memory)
            )
        };
        let node = match room.freest() {
            None => format!("{largest}; no node takes new pods"),
            Some(n) => {
                let free = format!(
                    "{}, has {} and {} free",
                    n.node,
                    cpu(n.free_cpu_millis),
                    memory(n.free_memory_bytes)
                );
                if unfit.is_empty() {
                    format!("{largest}; the freest node, {free}")
                } else {
                    let named = match unfit.split_last() {
                        Some((last, rest)) if !rest.is_empty() => {
                            format!("{} and {last}", rest.join(", "))
                        }
                        _ => unfit.join(""),
                    };
                    format!(
                        "{largest}. Of the pods it installs, {named} {} no node: the freest, {free}",
                        if unfit.len() == 1 { "fits" } else { "fit" }
                    )
                }
            }
        };
        Some(format!(
            "The cluster seems to lack the room for what this build installs: {}. {node}. The build goes on all the same: a cluster may add nodes on demand, and this count cannot know that every pod fits one node. A step whose pods cannot be scheduled says so, with the scheduler's words and the nodes' room.",
            finding.reason
        ))
    }

    /// Opens the build of `built` on `platform`, in one pull request.
    async fn open_build(
        &self,
        record: &Snapshot,
        platform: &Platform,
        built: &[Planned],
        summary: &[String],
        room: Option<String>,
    ) -> Result<Status, Error> {
        let release = self_update::this_release(&self.packs);
        let id = execute::entry_id(record, &self.cluster, &stem(&self.cluster, &release));
        let branch = format!("{}{id}", self.branch_prefix);
        if let Branch::Closed(found) = self.closed.branch(&self.host, &branch).await? {
            return self
                .record_declined_build(record, platform, built, id, found)
                .await;
        }
        // What the cluster runs already of a component the record does not
        // hold: an adoptable one is built like the others, and what the
        // survey saw is its first step's first evidence; a foreign one
        // stops the build, as it stops an install.
        let mut found: BTreeMap<String, Vec<CheckRecord>> = BTreeMap::new();
        for planned in built {
            if platform
                .component(planned.component.name.as_str())
                .is_some()
            {
                continue;
            }
            let Some(pack) = self.packs.get(planned.component.pack.as_str()) else {
                continue;
            };
            match self
                .checker
                .survey(&self.cluster, &planned.component, pack)
                .await
            {
                crate::adopt::Found::Nothing => {}
                crate::adopt::Found::Foreign { difference } => {
                    return Ok(Status::Foreign {
                        component: planned.component.name.to_string(),
                        difference,
                    });
                }
                crate::adopt::Found::Adoptable { evidence } => {
                    found.insert(planned.component.name.to_string(), evidence);
                }
            }
        }
        let at = now();
        let mut next = platform.clone();
        next.release = release;
        next.components
            .retain(|c| !built.iter().any(|p| p.component.name == c.name));
        for planned in built {
            let mut component = planned.component.clone();
            component.change = None;
            next.components.push(component);
        }
        next.build = Some(Build {
            entry: id.clone(),
            from: self.host.head().await?.0,
        });
        let mut entry = self.build_entry(record, built, at);
        for planned in built {
            if let (Some(evidence), Some(first)) = (
                found.remove(planned.component.name.as_str()),
                planned.steps.first(),
            ) && let Some(step) = entry
                .steps
                .iter_mut()
                .find(|s| s.id.as_str() == format!("{}-{}", planned.component.name, first.id))
            {
                step.checks = evidence;
            }
        }
        let steps = entry.steps.len();
        let title = format!(
            "{}: {steps} steps of {} components",
            entry.summary,
            built.len()
        );
        let body = self.build_body(record, &next, built, summary, &id, room.as_deref());
        let opened = self
            .open(
                record,
                Transition {
                    platform: next,
                    entry: (id.clone(), entry),
                    closes: None,
                    decision: None,
                    branch,
                    title,
                    body,
                },
            )
            .await;
        // The keeper's status says it while this build is under way, once
        // its change is open: what this build read of the room, so a build
        // that has the room, or whose room cannot be read, clears it.
        if let Ok(status) = &opened
            && !matches!(status, Status::Declined { .. })
            && let Ok(mut said) = self.room_said.lock()
        {
            *said = room.map(|words| (id, words));
        }
        opened
    }

    /// The build's changelog entry: one step for each install step of each
    /// component, in the build's order, each started as the pull request
    /// opens.
    fn build_entry(&self, record: &Snapshot, built: &[Planned], at: Timestamp) -> ChangelogEntry {
        let class = ChangeClass::PlatformInstall;
        let authority = class
            .authority_class()
            .and_then(|c| record.charters[&self.cluster].authority.get(&c).copied())
            .unwrap_or(Authority::Ask);
        let mut workloads = Vec::new();
        for planned in built {
            for workload in &planned.component.workloads {
                if !workloads.contains(workload) {
                    workloads.push(workload.clone());
                }
            }
        }
        workloads.sort();
        let names: Vec<String> = workloads.iter().map(ToString::to_string).collect();
        let reason = match names.len() {
            0 => "The cluster has no platform yet.".to_owned(),
            1 => format!(
                "{} needs a platform, and the cluster has none of it.",
                names[0]
            ),
            _ => format!(
                "{} need a platform, and the cluster has none of it.",
                and_list(&names)
            ),
        };
        let steps = built
            .iter()
            .flat_map(|planned| {
                planned.steps.iter().map(move |step| {
                    let id = format!("{}-{}", planned.component.name, step.id);
                    tenir_record::changelog::Step {
                        id: Name::new(id.as_str()).expect("a build step's id is a name"),
                        summary: format!(
                            "The {} step of {} {}, a {} change",
                            step.id,
                            planned.component.name,
                            planned.component.version,
                            class_word(step.class)
                        ),
                        change: None,
                        revision: None,
                        started_at: at,
                        finished_at: None,
                        result: None,
                        checks: Vec::new(),
                    }
                })
            })
            .collect();
        ChangelogEntry {
            kind: ChangelogKind::ChangelogEntry,
            version: Version::V1alpha1,
            summary: format!("Build the platform on {}", self.cluster),
            reason,
            class,
            undo: UndoKind::Revert,
            rule: Rule {
                field: format!("authority.{}", class_word(class)),
                authority,
            },
            workloads,
            opened_at: at,
            steps,
            approvals: Vec::new(),
            outcome: None,
        }
    }

    /// What ops read before they approve: why, each step with its class,
    /// its undo kind, what it applies and its checks, the privileges and the
    /// cost, what one approval covers, what follows the merge and a failure,
    /// and what is not in it. The gate's report is what ops can trust: this
    /// text, written by Tenir's identity, informs and proves nothing.
    fn build_body(
        &self,
        record: &Snapshot,
        next: &Platform,
        built: &[Planned],
        summary: &[String],
        id: &Id,
        room: Option<&str>,
    ) -> String {
        let cluster = &self.cluster;
        let entry = self.build_entry(record, built, now());
        let mut out = format!(
            "{} This pull request builds the whole platform in one change: {} steps of {} components.\n\n",
            entry.reason,
            entry.steps.len(),
            built.len()
        );
        if let Some(room) = room {
            out.push_str(&format!("## Room\n\n{room}\n\n"));
        }
        out.push_str("## The steps, in the build's order\n\n");
        let mut probe = record.clone();
        probe.platforms.insert(cluster.clone(), next.clone());
        let tree = render(&probe, cluster, &self.packs, &ArgoCd).ok();
        for planned in built {
            let component = &planned.component;
            let Some(pack) = self.packs.get(component.pack.as_str()) else {
                continue;
            };
            for step in &pack.steps.install {
                let objects = tree
                    .as_ref()
                    .map(|t| step_objects(t, cluster, &component.name, step).len())
                    .unwrap_or_default();
                let files: Vec<String> = step
                    .renders
                    .iter()
                    .map(|r| r.strip_prefix("upstream/").unwrap_or(r).to_owned())
                    .collect();
                // The checks this platform asks: a pack's check that waits for
                // an agent (`when`) is not one of a platform without.
                let filled =
                    tenir_packs::render::checks(cluster, component, pack).unwrap_or_default();
                let checks: Vec<String> = step
                    .checks
                    .iter()
                    .filter(|id| {
                        filled
                            .iter()
                            .find(|c| &c.id == *id)
                            .is_none_or(|c| c.asked())
                    })
                    .map(ToString::to_string)
                    .collect();
                out.push_str(&format!(
                    "- **{} {}, {}:** a {} step, undone by {}. It applies {} ({objects} objects).{}",
                    component.name,
                    component.version,
                    step.id,
                    class_word(step.class),
                    undo_word(step.undo),
                    and_list(&files),
                    if checks.is_empty() {
                        " Its check: that its objects are applied.".to_owned()
                    } else {
                        format!(
                            " Its checks: that its objects are applied, then {}.",
                            and_list(&checks)
                        )
                    }
                ));
                if component.pack.as_str() == "agent-substrate"
                    && step.id.as_str() == "access-policy"
                {
                    let who = match component.parameters.get("routerIdentities") {
                        Some(tenir_record::platform::Parameter::Text(text)) => text.clone(),
                        _ => String::new(),
                    };
                    out.push_str(&format!(
                        " It names who may reach Agent Substrate's router: {}.",
                        and_list(
                            &who.split(',')
                                .map(|s| s.trim().to_owned())
                                .filter(|s| !s.is_empty())
                                .collect::<Vec<_>>()
                        )
                    ));
                }
                out.push('\n');
            }
        }
        out.push_str("\n## Privileges and cost\n\n");
        for planned in built {
            if let Some(pack) = self.packs.get(planned.component.pack.as_str()) {
                for line in plan::privileges(pack, &planned.component) {
                    out.push_str(&format!("- **{}:** {line}\n", planned.component.name));
                }
            }
        }
        // The cost, as the planner words it.
        for line in summary
            .iter()
            .filter(|l| l.starts_with("The worker pool holds ") || l.starts_with("Footprint of "))
        {
            out.push_str(&format!("- {line}\n"));
        }
        // Tenir sets Argo CD's retries only on the Argo CD it builds.
        let stops = if built.iter().any(|p| p.component.pack.as_str() == "argo-cd") {
            "While the build is under way, `tenir-system` tries a sync once, so Argo CD applies no later wave after a failed one, and Tenir checks no later step."
        } else {
            "Tenir checks no later step. The cluster's own Argo CD keeps its own retries, so it may apply the later waves before Tenir's check sees the failure."
        };
        out.push_str(&format!(
            "\n## What one approval covers\n\n\
             One approval from ops covers every step, and the gate judges each step by its own class and undo kind, as its report lists them: a step whose class the charter asks about waits for ops however the others are judged.\n\n\
             ## After the merge\n\n\
             Argo CD applies the steps in their sync waves, in this order. Tenir checks each in turn once its objects are applied, and writes every step's evidence into `changelog/{cluster}/{id}.yaml` in the pull request that ends the build.\n\n\
             ## If a step fails\n\n\
             {stops} One pull request undoes the build whole: every component it adds comes out, Argo CD and Tenir stay as `tenir install` applied them, and one decision for ops says which step failed and why.\n\n\
             ## Not in it\n\n\
             The first workload's placement. It follows as a change of its own, with its own approval, once the platform runs.\n"
        ));
        out
    }

    /// Records a build whose pull request was closed without a merge: ops
    /// declined the platform, so it is not opened again.
    async fn record_declined_build(
        &self,
        record: &Snapshot,
        platform: &Platform,
        built: &[Planned],
        id: Id,
        closed: ChangeStatus,
    ) -> Result<Status, Error> {
        let (title, number) = (closed.title, closed.change.number);
        let branch = format!("{}{id}-declined", self.branch_prefix);
        match self.closed.branch(&self.host, &branch).await? {
            Branch::Free | Branch::Orphan => {}
            Branch::Open(found) if found.gate == Gate::Passed && self.own(record, &found) => {
                let revision = self.host.merge(&found.change).await?;
                return Ok(Status::Merged {
                    change: found.change.number,
                    revision: revision.0,
                });
            }
            Branch::Open(found) if self.rebuilds(&found) => {}
            Branch::Open(found) => return Ok(self.waiting(found).await),
            Branch::Merged(_) | Branch::Closed(_) => return Ok(Status::declined(title, number)),
        }
        let at = now();
        let mut entry = self.build_entry(record, built, at);
        for step in &mut entry.steps {
            step.finished_at = Some(at);
            step.result = Some(StepResult::Declined);
        }
        changelog::close(&mut entry, Outcome::Declined);
        let summary = format!("{}: declined", entry.summary);
        let t = Transition {
            platform: platform.clone(),
            entry: (id, entry),
            closes: None,
            decision: None,
            branch,
            title: summary,
            body: format!(
                "\"{title}\" was closed without a merge, so Tenir does not open it again, whole or step by step."
            ),
        };
        // The decline is the entry alone: on a cluster with no platform file
        // yet, it writes none.
        let mut files =
            execute::files(record, &self.cluster, &self.packs, &t).map_err(Error::Change)?;
        if !record.platforms.contains_key(&self.cluster) {
            files.retain(|path, _| path.starts_with("changelog/"));
        }
        let change = tenir_githost::NewChange {
            branch: t.branch.clone(),
            title: t.title.clone(),
            body: t.body.clone(),
            files,
        };
        self.open_built(record, t, change).await?;
        Ok(Status::declined(title, number))
    }

    /// Carries a build under way: its end or undo once their gate passes,
    /// else the next step's checks, once its objects are applied.
    pub(crate) async fn continue_build(
        &self,
        record: &Snapshot,
        head: &Revision,
        platform: &Platform,
        build: &Build,
    ) -> Result<Status, Error> {
        let id = &build.entry;
        let prefix = &self.branch_prefix;
        for branch in [format!("{prefix}{id}-done"), format!("{prefix}{id}-undo")] {
            match self.closed.branch(&self.host, &branch).await? {
                Branch::Open(found) if found.gate == Gate::Passed && self.own(record, &found) => {
                    let revision = self.host.merge(&found.change).await?;
                    return Ok(Status::Merged {
                        change: found.change.number,
                        revision: revision.0,
                    });
                }
                // Built again below, on main's head.
                Branch::Open(found) if self.rebuilds(&found) => {}
                Branch::Open(found) => return Ok(self.waiting(found).await),
                Branch::Closed(found) => {
                    return Ok(Status::declined(found.title, found.change.number));
                }
                Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
            }
        }
        let entry = record
            .changelog
            .get(&(self.cluster.clone(), id.clone()))
            .cloned()
            .ok_or_else(|| Error::Change(format!("the build's changelog entry {id} is missing")))?;
        let tree = render(record, &self.cluster, &self.packs, &ArgoCd).map_err(|errors| {
            Error::Change(
                errors
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        })?;
        let steps = self.build_steps(platform, &entry, &tree)?;
        let everything: Vec<ObjectRef> = steps
            .iter()
            .flat_map(|s| s.objects.iter().cloned())
            .collect();
        let read = self
            .gitops
            .objects_applied(&self.app, &head.0, &everything)
            .await
            .map_err(|e| Error::Engine(e.to_string()))?;
        // Whether Argo CD is past a wave: its operation at main's head has
        // applied an object of a later one, which it does only once every
        // object of the earlier waves is healthy, or it has ended in
        // success with the application healthy. Argo CD keeps no object's
        // health in the Application, so this stands for it.
        let past_wave = |wave: u32| {
            read.finished
                || read.applied_now.iter().any(|applied| {
                    steps
                        .iter()
                        .filter(|s| s.wave > wave)
                        .any(|s| s.objects.iter().any(|o| o.is(applied)))
                })
        };
        // A step's time to be applied runs from the latest of the build's
        // merge, the previous step's pass, and when Argo CD was given the
        // application: a build that Tenir was taken off in the middle of
        // goes on once Tenir is installed again, however long after.
        let mut since = match branch::branch(&self.host, &format!("{prefix}{id}")).await? {
            Branch::Merged(found) => found.merged_at.unwrap_or(entry.opened_at),
            _ => entry.opened_at,
        };
        since = since.max(self.followed_since().await.unwrap_or(since));
        for (index, step) in steps.iter().enumerate() {
            let held = self
                .build_checks
                .lock()
                .ok()
                .and_then(|held| held.get(&(id.clone(), step.id.clone())).cloned());
            if let Some(passed) = held {
                since = since.max(passed.at);
                continue;
            }
            let unsynced: Vec<&(ObjectRef, String)> = read
                .unsynced
                .iter()
                .filter(|(o, _)| step.objects.contains(o))
                .collect();
            let failed_here = |s: &BuildStep<'_>| -> Vec<(ObjectRef, String)> {
                read.failed
                    .iter()
                    .filter(|(o, _)| s.objects.contains(o))
                    .cloned()
                    .collect()
            };
            // Argo CD ended the sync failed at this commit, and stays so: the
            // step it failed at fails now, not when its time is up. That is
            // the first step from here with an object Argo CD names as
            // failed, or else this one, whose objects it did not apply.
            if let Some(message) = &read.operation_failed
                && (!unsynced.is_empty() || !failed_here(step).is_empty())
            {
                let failing = (index..steps.len())
                    .find(|&k| !failed_here(&steps[k]).is_empty())
                    .unwrap_or(index);
                let named: Vec<String> = failed_here(&steps[failing])
                    .iter()
                    .map(|(o, why)| format!("{o}: {why}"))
                    .collect();
                let evidence = if named.is_empty() {
                    format!("Argo CD ended the sync Failed at {}: {message}", head.0)
                } else {
                    format!(
                        "Argo CD ended the sync Failed at {}: {message}; {}",
                        head.0,
                        named.join("; ")
                    )
                };
                let mut checks = vec![CheckRecord {
                    name: "applied".into(),
                    result: CheckResult::Failed,
                    at: now(),
                    evidence,
                }];
                checks.extend(self.tries(&steps[failing]).await);
                // The step whose object the cluster gives a reason for, when
                // Argo CD names another of the same waves, or names one that
                // only waited for it.
                let held = self
                    .held(&steps, index, steps[failing].wave)
                    .await
                    .filter(|(_, h)| h.waiting.cure != Cure::Unsaid);
                let (failing, held) = match held {
                    Some((k, held)) => (k, Some(held)),
                    None => (failing, None),
                };
                return self
                    .undo_build(
                        record, platform, build, entry, &steps, failing, checks, held, head,
                    )
                    .await;
            }
            if !unsynced.is_empty() || !past_wave(step.wave) {
                let checked = now();
                let held = self.held(&steps, index, step.wave).await;
                if !past(since, self.apply_within, checked) {
                    let until = since
                        .as_jiff()
                        .checked_add(self.apply_within)
                        .map_or_else(|_| since.to_string(), |t| t.to_string());
                    if let Some((k, held)) = held {
                        let why = self.waits(&steps[k], &held, Some(&until));
                        return Ok(Status::Applying {
                            revision: head.0.clone(),
                            why,
                        });
                    }
                    let why = match unsynced.first() {
                        Some((object, why)) => format!("{}: {object}: {why}", step.id),
                        None => format!("{}: Argo CD applied it, and it is not ready yet", step.id),
                    };
                    return Ok(Status::Applying {
                        revision: head.0.clone(),
                        why,
                    });
                }
                let minutes = self.apply_within.as_secs() / 60;
                let evidence = match unsynced.first() {
                    Some((object, why)) => format!(
                        "Argo CD did not apply the step's {} objects at {} within {minutes}m of {since}: {object}: {why}",
                        step.objects.len(),
                        head.0
                    ),
                    None => format!(
                        "Argo CD applied the step at {}, and what it applied was not ready within {minutes}m of {since} (sync wave {})",
                        head.0, step.wave
                    ),
                };
                let (failing, held) = match held {
                    Some((k, held)) => (k, Some(held)),
                    None => (index, None),
                };
                let mut checks = vec![CheckRecord {
                    name: "applied".into(),
                    result: CheckResult::Failed,
                    at: checked,
                    evidence,
                }];
                if unsynced.is_empty() {
                    checks.extend(self.tries(&steps[failing]).await);
                }
                return self
                    .undo_build(
                        record, platform, build, entry, &steps, failing, checks, held, head,
                    )
                    .await;
            }
            let mut checks = vec![CheckRecord {
                name: "applied".into(),
                result: CheckResult::Passed,
                at: now(),
                evidence: format!(
                    "Argo CD applied the step's {} objects at {}, and went past their wave {}: synced",
                    step.objects.len(),
                    head.0,
                    step.wave
                ),
            }];
            checks.extend(
                self.checker
                    .check(&self.cluster, &step.component, step.pack, step.step)
                    .await,
            );
            let failed = checks.iter().any(|c| c.result == CheckResult::Failed);
            let unknown = checks.iter().find(|c| c.result != CheckResult::Passed);
            if let Some(unknown) = unknown {
                let held = self
                    .checker
                    .held(&self.cluster, &step.component, step.pack, step.step)
                    .await
                    .filter(|h| h.waiting.cure != Cure::Unsaid);
                if failed {
                    return self
                        .undo_build(
                            record, platform, build, entry, &steps, index, checks, held, head,
                        )
                        .await;
                }
                let why = format!("{}: {}", unknown.name, unknown.evidence);
                return Ok(Status::Checking {
                    component: step.component.name.to_string(),
                    step: step.step.id.to_string(),
                    why: match held {
                        Some(held) => format!("{why}; {}", self.waits(step, &held, None)),
                        None => why,
                    },
                });
            }
            let at = now();
            if let Ok(mut held) = self.build_checks.lock() {
                held.insert(
                    (id.clone(), step.id.clone()),
                    Passed {
                        checks,
                        at,
                        revision: head.0.clone(),
                    },
                );
            }
            since = since.max(at);
        }
        self.end_build(record, platform, build, entry).await
    }

    /// What holds the steps from `index` on, up to those of `wave`, which
    /// Argo CD applies together: of what each waits for, the one that says
    /// most, with its step.
    async fn held(
        &self,
        steps: &[BuildStep<'_>],
        index: usize,
        wave: u32,
    ) -> Option<(usize, StepWait)> {
        let mut best: Option<(usize, StepWait)> = None;
        for (k, step) in steps.iter().enumerate().skip(index) {
            if step.wave > wave {
                continue;
            }
            if let Some(found) = self
                .checker
                .held(&self.cluster, &step.component, step.pack, step.step)
                .await
                && best.as_ref().is_none_or(|(_, b)| found.before(b))
            {
                best = Some((k, found));
            }
        }
        best
    }

    /// Says what the build waits for: in words for the status, and in parts
    /// for the keeper's report, which `tenir status` and `tenir onboard`
    /// read.
    fn waits(&self, step: &BuildStep<'_>, held: &StepWait, until: Option<&str>) -> String {
        let waits = BuildWaits {
            step: step.id.clone(),
            about: held.waiting.short.clone(),
            why: held.waiting.words(),
            to_do: held.now.clone(),
            cure: held.waiting.cure,
            until: until.map(str::to_owned),
        };
        let words = format!("{}: {}", waits.step, waits.text());
        if let Ok(mut said) = self.build_waits.lock() {
            *said = Some(waits);
        }
        words
    }

    /// How many tries the step's failed Jobs had.
    async fn tries(&self, step: &BuildStep<'_>) -> Vec<CheckRecord> {
        self.checker
            .tried(&self.cluster, &step.component, step.pack, step.step)
            .await
    }

    /// The build's steps in its entry's order, each with the objects that
    /// `tree` renders for it.
    fn build_steps<'p>(
        &'p self,
        platform: &Platform,
        entry: &ChangelogEntry,
        tree: &tenir_packs::render::Generated,
    ) -> Result<Vec<BuildStep<'p>>, Error> {
        let mut by_id: BTreeMap<String, BuildStep<'p>> = BTreeMap::new();
        for component in &platform.components {
            let Some(pack) = self.packs.get(component.pack.as_str()) else {
                continue;
            };
            for step in &pack.steps.install {
                let id = step_id(&component.name, &step.id);
                let rendered = step_objects(tree, &self.cluster, &component.name, step);
                let wave = rendered.iter().filter_map(|o| o.wave).max().unwrap_or(0);
                by_id.insert(
                    id.clone(),
                    BuildStep {
                        id,
                        component: component.clone(),
                        pack,
                        step,
                        objects: rendered.iter().map(object_ref).collect(),
                        wave,
                    },
                );
            }
        }
        entry
            .steps
            .iter()
            .map(|s| {
                by_id.remove(s.id.as_str()).ok_or_else(|| {
                    Error::Change(format!(
                        "the build's step {} is no install step of a component on the platform",
                        s.id
                    ))
                })
            })
            .collect()
    }

    /// Ends the build: every step passed. The pull request writes each
    /// step's evidence into the entry, closes it done and removes `build`,
    /// and `tenir-system` has Argo CD's retries again.
    async fn end_build(
        &self,
        record: &Snapshot,
        platform: &Platform,
        build: &Build,
        mut entry: ChangelogEntry,
    ) -> Result<Status, Error> {
        let id = &build.entry;
        let held = self
            .build_checks
            .lock()
            .map(|held| held.clone())
            .unwrap_or_default();
        for step in &mut entry.steps {
            if let Some(passed) = held.get(&(id.clone(), step.id.to_string())) {
                step.finished_at = Some(passed.at);
                step.result = Some(StepResult::Passed);
                step.checks.extend(passed.checks.iter().cloned());
                step.revision = Some(passed.revision.clone());
            }
        }
        changelog::close(&mut entry, Outcome::Done);
        let mut next = platform.clone();
        next.build = None;
        let title = format!("{}: done", entry.summary);
        self.open(
            record,
            Transition {
                platform: next,
                entry: (id.clone(), entry),
                closes: None,
                decision: None,
                branch: format!("{}{id}-done", self.branch_prefix),
                title,
                body: format!(
                    "Every step of the build passed its checks. This pull request writes their evidence into `changelog/{}/{id}.yaml` and ends the build, so Argo CD retries a failed sync again from now on.",
                    self.cluster
                ),
            },
        )
        .await
    }

    /// Undoes the build whole, in one pull request with one decision for
    /// ops: every component that the platform at `build.from` did not hold
    /// comes out, Argo CD and Tenir stay as `tenir install` applied them,
    /// `build` goes, and the entry closes undone, with the steps that passed,
    /// the one that failed and the others undone.
    #[allow(clippy::too_many_arguments)]
    async fn undo_build(
        &self,
        record: &Snapshot,
        platform: &Platform,
        build: &Build,
        mut entry: ChangelogEntry,
        steps: &[BuildStep<'_>],
        failing: usize,
        mut checks: Vec<CheckRecord>,
        held: Option<StepWait>,
        head: &Revision,
    ) -> Result<Status, Error> {
        let id = &build.entry;
        let at = now();
        if let Some(held) = &held {
            checks.push(CheckRecord {
                name: "waits-for".into(),
                result: CheckResult::Failed,
                at,
                evidence: held.waiting.words(),
            });
        }
        let (before, _) = self.source.record(&Revision(build.from.clone())).await?;
        let had: BTreeSet<Name> = before
            .platforms
            .get(&self.cluster)
            .map(|p| p.components.iter().map(|c| c.name.clone()).collect())
            .unwrap_or_default();
        let kept = |c: &Component| had.contains(&c.name) || BOOTSTRAP.contains(&c.pack.as_str());
        let removed: Vec<String> = platform
            .components
            .iter()
            .filter(|c| !kept(c))
            .map(|c| c.name.to_string())
            .collect();
        let mut next = platform.clone();
        next.components.retain(|c| kept(c));
        next.build = None;
        let passed_before = self
            .build_checks
            .lock()
            .map(|held| held.clone())
            .unwrap_or_default();
        let failed = &steps[failing];
        let not_passed: Vec<String> = checks
            .iter()
            .filter(|c| c.result != CheckResult::Passed)
            .map(|c| format!("{}: {}", c.name, c.evidence))
            .collect();
        let step_of = format!(
            "The {} step of {} {}",
            failed.step.id, failed.component.name, failed.component.version
        );
        // The cluster's own reason alone, when it gives one: what Argo CD and
        // the checks said of the same failure comes after it, in the pull
        // request and in the entry.
        let (failed_how, why, to_do) = match &held {
            Some(held) => (
                "could not finish",
                held.waiting.words(),
                held.then.as_deref(),
            ),
            None => ("failed its checks", not_passed.join("; "), None),
        };
        let mut failed_checks = Some(checks);
        for step in &mut entry.steps {
            if step.id.as_str() == failed.id {
                step.finished_at = Some(at);
                step.result = Some(StepResult::Failed);
                step.checks.extend(failed_checks.take().unwrap_or_default());
                step.revision = Some(head.0.clone());
            } else if let Some(passed) = passed_before.get(&(id.clone(), step.id.to_string())) {
                step.finished_at = Some(passed.at);
                step.result = Some(StepResult::Passed);
                step.checks.extend(passed.checks.iter().cloned());
                step.revision = Some(passed.revision.clone());
            } else {
                step.finished_at = Some(at);
                step.result = Some(StepResult::Undone);
            }
        }
        changelog::close(&mut entry, Outcome::Undone);
        let mut decision = failed_build_decision(
            &self.cluster,
            &failed.component,
            failed.step.id.as_str(),
            &not_passed.join("; "),
            at,
        );
        decision.question = format!(
            "{step_of} {failed_how} in the platform's first build, which is undone whole: {why}{}",
            to_do.map(|t| format!(". {t}.")).unwrap_or_default()
        );
        let decision_id = Id::new(format!("{id}-{}-check", failed.id))
            .map_err(|e| Error::Change(e.to_string()))?;
        let title = match &held {
            Some(held) => format!(
                "{}: {}, so the {} step failed its checks",
                entry.summary, held.waiting.short, failed.id
            ),
            None => format!(
                "{}: the {} step failed its checks",
                entry.summary, failed.id
            ),
        };
        let mut body = format!("{step_of} {failed_how}: {why}.\n\n");
        if let Some(to_do) = to_do {
            body.push_str(&format!("## What to do\n\n{to_do}.\n\n## The undo\n\n"));
        }
        body.push_str(&format!(
            "This pull request undoes the build whole: {} {} out of the platform, and Argo CD, which keeps the cluster as the record says, deletes their objects, the last steps' first. Argo CD and Tenir stay as `tenir install` applied them. What Agent Substrate's installer made itself, such as its namespace and its database, stays, and the next build goes on with it.\n\nThe decision asks ops whether to try again, which opens the build again once this has merged, or to leave {} out of the next build.",
            and_list(&removed),
            if removed.len() == 1 { "comes" } else { "come" },
            if BOOTSTRAP.contains(&failed.component.pack.as_str()) {
                "the whole platform".to_owned()
            } else {
                format!("{} and what needs it", failed.component.name)
            }
        ));
        // Its own reason comes last in the checks, and is said above.
        if held.is_some() && not_passed.len() > 1 {
            body.push_str("\n\n## What the checks said\n");
            for line in &not_passed[..not_passed.len() - 1] {
                body.push_str(&format!("\n- {line}"));
            }
        }
        self.open(
            record,
            Transition {
                platform: next,
                entry: (id.clone(), entry),
                closes: None,
                decision: Some((decision_id, decision)),
                branch: format!("{}{id}-undo", self.branch_prefix),
                title,
                body,
            },
        )
        .await
    }
}

/// The decision for ops about a build's failed step: try again, or leave
/// the component out of the next build. Argo CD and Tenir cannot be left
/// out, so for a step of theirs the second option builds nothing for now.
fn failed_build_decision(
    cluster: &Name,
    component: &Component,
    step: &str,
    evidence: &str,
    at: Timestamp,
) -> Decision {
    let mut decision =
        execute::failed_decision(cluster, component, Phase::Install, step, &[], evidence, at);
    if let Some(retry) = decision
        .options
        .iter_mut()
        .find(|o| o.id.as_str() == "retry")
    {
        retry.summary = "Build the platform again, whole.".into();
        retry.cost = "The undo deletes what the build brought, its Jobs among them, so that the next build runs them anew. Nothing else, if the cause has gone.".into();
    }
    if BOOTSTRAP.contains(&component.pack.as_str())
        && let Some(leave) = decision
            .options
            .iter_mut()
            .find(|o| o.id.as_str() == "leave")
    {
        *leave = DecisionOption {
            id: leave.id.clone(),
            summary: "Build nothing for now.".into(),
            cost: "The cluster stays empty: no workload runs on it.".into(),
        };
        decision.fallback = "Nothing is built.".into();
    }
    decision
}
