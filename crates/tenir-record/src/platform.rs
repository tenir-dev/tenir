// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The platform: what Tenir has assembled on one cluster, at
//! `platform/<cluster>/platform.yaml`. Tenir writes it; people change it
//! through pins in the charter.
//!
//! ```yaml
//! kind: Platform
//! version: v1alpha1
//! cluster: lab
//! release: 0.1.0                 # the Tenir release whose packs it follows
//! components:
//!   - name: ax
//!     pack: ax
//!     version: 68877621f9e2
//!     parameters: { storageClass: standard }
//!     reason: growth/release-notes runs as a task in a gVisor sandbox
//!     workloads: [growth/release-notes]
//!     pin: { version: 68877621f9e2, until: 2027-01-31 }   # copied from the charter
//!     change: { phase: upgrade, target: 1a2b3c4d5e6f, step: server, entry: 20261201t090000-upgrade-ax }
//! ```
//!
//! While the first build of an empty cluster is under way, one change carries
//! every step of every component, and `build` says so instead of a
//! component's `change`:
//!
//! ```yaml
//! build:
//!   entry: build-lab-0-7-0                           # the build's changelog entry
//!   from: 06da3b73fc9aacf144a061f1c9beb110949f1814   # main's head when the build opened
//! ```

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Version;
use crate::charter::WorkloadType;
use crate::name::{Id, Name};
use crate::parse::{Errors, FieldError, Validate};
use crate::values::{Date, Duration, ImageRef, Timestamp, WorkloadRef};
use crate::workload::{
    Keep, Run, Schedule, Serve, WhileOpen, Workload, WorkloadAllocation, WorkloadKind,
    WorkloadReach,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Platform {
    pub kind: PlatformKind,
    pub version: Version,
    pub cluster: Name,
    /// The Tenir release whose packs the platform follows.
    pub release: String,
    /// Set while the first build of an empty cluster is under way, from the
    /// pull request that opens it to the one that ends it, done or undone.
    /// Its components are in the build's order, and none carries `change`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<Build>,
    #[serde(default)]
    pub components: Vec<Component>,
    /// The workloads whose objects are on the platform, each as it was last
    /// accepted: a change to a workload file reaches the cluster only when
    /// Tenir materialises it here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workloads: Vec<Placed>,
    /// The agents whose files and whose team's session driver are on the
    /// platform, each as it was last accepted. An agent is not wrapped and
    /// has no run: Agent Substrate runs its image as it was accepted, one
    /// copy for each session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<PlacedAgent>,
}

/// An agent as it was placed: everything of its accepted file that renders.
/// Its file, in a ConfigMap under `apps/`, the door's route
/// to it, and its team's session driver under `system/` are rendered from
/// this entry and the charter, never from the workload's file as it stands.
/// So an owner's later change to the file waits in the record until Tenir
/// places the agent again: a change that is no new version, such as its
/// callers, the hosts it reaches or its `atOnce`, as soon as it is accepted;
/// a new version ([`PlacedAgent::new_version`]), its retirement or its
/// removal once versions and retiring are built.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PlacedAgent {
    pub workload: WorkloadRef,
    /// The owner's image, pinned by digest, as it was accepted. Agent
    /// Substrate runs it as it is.
    pub image: ImageRef,
    /// How it is called, as it was accepted: who may call, per session or
    /// per tenant, the ready path, the times and the session limits.
    pub serve: Serve,
    /// What each session keeps, as it was accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<Keep>,
    /// What its sessions reach, as it was accepted.
    #[serde(default)]
    pub reach: WorkloadReach,
    /// What one session may use, and how many run at once, as it was
    /// accepted.
    pub allocation: WorkloadAllocation,
    /// When Tenir placed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placed_at: Option<Timestamp>,
    /// Set on a trial's entry: the number of the declaration's pull request
    /// whose draft this entry runs once, before it is proposed. Such an entry
    /// is no accepted agent. It renders as one with a single difference: its
    /// file lists the team's trial account alone as its caller
    /// ([`crate::agent::TRIAL_ACCOUNT`]), which the session driver admits on
    /// a candidate route of a file that names it and on no serving route, so
    /// that nothing reaches the draft version but its candidate route, and
    /// the trial reaches no other agent. No person approves it, so its
    /// entry names no caller and no model, runs one session at the charter's
    /// draft allocation, reaches only hosts the charter already lets the team
    /// reach, and is placed only for a team with an agent placed. Tenir takes
    /// it off as soon as the trial's result is read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial: Option<u64>,
    /// Set on an accepted agent's entry from its first placement until its
    /// trial passes: the agent is being tried, and serves no caller yet.
    /// Such an entry is the accepted file, at its accepted size, with its
    /// accepted reach and model, and renders as such with a single
    /// difference: its file lists the team's trial account alone as its
    /// caller, as a trial's entry's does, so that the session driver refuses
    /// every other caller on every route, and the keeper's trial reaches it
    /// on its candidate route alone. Once the trial passes, Tenir lets the
    /// callers in by a change that takes this off and nothing else. Until
    /// then an accepted change of the agent, a new image included, is placed
    /// over the entry and tried again, since no caller was ever served, and
    /// an agent whose file is taken away comes off at once. An entry placed
    /// before this field existed has none, and serves as it did.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub trying: bool,
}

/// The fields of an agent's file that make a new version of a placed agent,
/// by their names in the workload file: [`PlacedAgent::new_version`] says
/// why each is one. A change of any other field is placed again.
pub const NEW_VERSION_FIELDS: [&str; 8] = [
    "image",
    "serve.ready",
    "serve.per",
    "serve.tenantsFrom",
    "allocation.cpu",
    "allocation.memory",
    "keep.files",
    "reach.model",
];

impl PlacedAgent {
    /// The entry for `accepted`, the file of `workload`, placed at `at`.
    pub fn of(
        workload: &WorkloadRef,
        accepted: &Workload,
        at: Option<Timestamp>,
    ) -> Result<Self, String> {
        if !accepted.is_agent() {
            return Err(format!("{workload} is not an agent"));
        }
        Ok(Self {
            workload: workload.clone(),
            image: accepted.image.clone(),
            serve: accepted
                .serve
                .clone()
                .ok_or_else(|| format!("{workload} has no serve"))?,
            keep: accepted.keep.clone(),
            reach: accepted.reach.clone(),
            allocation: accepted
                .allocation
                .clone()
                .ok_or_else(|| format!("{workload} has no allocation"))?,
            placed_at: at,
            trial: None,
            trying: false,
        })
    }

    /// The fields of `accepted` that this entry does not hold as they are,
    /// by their names in the workload file; empty when the entry is the
    /// accepted file's.
    pub fn differs(&self, accepted: &Workload) -> Vec<&'static str> {
        if !accepted.is_agent() {
            return vec!["type"];
        }
        let mut differs = Vec::new();
        if self.image != accepted.image {
            differs.push("image");
        }
        // The kept directories and the tenants' callers are compared as sets,
        // as [`Self::new_version`] does: a file that only lists them in
        // another order is this entry.
        let ordered = |serve: &Serve| {
            let mut serve = serve.clone();
            serve.tenants_from.sort();
            serve.tenants_from.dedup();
            serve
        };
        if accepted.serve.as_ref().map(ordered) != Some(ordered(&self.serve)) {
            differs.push("serve");
        }
        let kept = |keep: &Option<Keep>| {
            keep.clone().map(|mut k| {
                k.files.sort();
                k.files.dedup();
                k
            })
        };
        if kept(&self.keep) != kept(&accepted.keep) {
            differs.push("keep");
        }
        if self.reach != accepted.reach {
            differs.push("reach");
        }
        if Some(&self.allocation) != accepted.allocation.as_ref() {
            differs.push("allocation");
        }
        differs
    }

    /// Whether `accepted` is this agent changed in nothing that makes a new
    /// version: [`Self::new_version`] names no field. Then Tenir places the
    /// agent again with `accepted`'s entry over this one, the template that
    /// renders from it is the template this entry renders, and its sessions
    /// stay on the version they run (a placed agent is held as placed only
    /// for a new version).
    pub fn same_version(&self, accepted: &Workload) -> bool {
        self.new_version(accepted).is_empty()
    }

    /// The fields of `accepted` that make it a new version of this entry, by
    /// their names in the workload file, in [`NEW_VERSION_FIELDS`]'s order;
    /// `type` for a file that is no agent's any more.
    ///
    /// Each field that reaches the agent's actor template is one: `image`,
    /// `serve.ready`, `allocation.cpu`, `allocation.memory`, `keep.files`
    /// (as a set: the renderer sorts them) and `reach.model`, whose
    /// credential's variable the template sets. A template's name is a hash
    /// of all of it, and a version's name comes from its image alone, so a
    /// change of any of them would put another template under the version
    /// that running sessions' actors name. The charter's part, the
    /// credential's `env`, reaches the template through `reach.model` alone:
    /// the entry and the accepted file render with the same charter.
    ///
    /// `serve.per` and `serve.tenantsFrom` reach no template and are one all
    /// the same (as a set, for `tenantsFrom`): the session driver keys each
    /// actor by them. A switch of `per` would answer every running caller's
    /// request with 400, and a caller dropped from `tenantsFrom` could no
    /// longer name the tenants it opened sessions for, so their actors would
    /// stay out of reach and counted under `atOnce`, and nothing ends a
    /// session yet.
    pub fn new_version(&self, accepted: &Workload) -> Vec<&'static str> {
        if !accepted.is_agent() {
            return vec!["type"];
        }
        let serve = accepted.serve.as_ref();
        let allocation = accepted.allocation.as_ref();
        let callers =
            |callers: &[crate::agent::Caller]| callers.iter().cloned().collect::<BTreeSet<_>>();
        let files = |keep: Option<&Keep>| {
            keep.map_or(&[][..], |k| k.files.as_slice())
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>()
        };
        let differs = [
            self.image != accepted.image,
            serve.and_then(|s| s.ready.as_ref()) != self.serve.ready.as_ref(),
            serve.map(|s| s.per) != Some(self.serve.per),
            serve.map(|s| callers(&s.tenants_from)) != Some(callers(&self.serve.tenants_from)),
            allocation.map(|a| &a.cpu) != Some(&self.allocation.cpu),
            allocation.map(|a| &a.memory) != Some(&self.allocation.memory),
            files(accepted.keep.as_ref()) != files(self.keep.as_ref()),
            accepted.reach.model != self.reach.model,
        ];
        NEW_VERSION_FIELDS
            .into_iter()
            .zip(differs)
            .filter_map(|(field, differs)| differs.then_some(field))
            .collect()
    }

    /// The fields of [`Self::differs`] that still differ once the fields of
    /// [`Self::new_version`] are taken as this entry holds them: what of a
    /// change would be no new version alone, so that a status can say what
    /// of a mixed change waits with the new version.
    pub fn besides_new_version(&self, accepted: &Workload) -> Vec<&'static str> {
        if !accepted.is_agent() {
            return Vec::new();
        }
        let mut rest = accepted.clone();
        rest.image = self.image.clone();
        if let Some(serve) = rest.serve.as_mut() {
            serve.ready = self.serve.ready.clone();
            serve.per = self.serve.per;
            serve.tenants_from = self.serve.tenants_from.clone();
        }
        if let Some(allocation) = rest.allocation.as_mut() {
            allocation.cpu = self.allocation.cpu.clone();
            allocation.memory = self.allocation.memory.clone();
        }
        rest.reach.model = self.reach.model.clone();
        let mut fields = self.differs(&rest);
        // Kept directories: only what else of `keep` changed.
        let save_every = |keep: Option<&Keep>| keep.and_then(|k| k.save_every.clone());
        fields.retain(|f| {
            *f != "keep" || save_every(rest.keep.as_ref()) != save_every(self.keep.as_ref())
        });
        fields
    }

    /// The agent's file as far as anything renders it: the accepted form
    /// this entry was made from. The renderer reads the placed agent through
    /// this and never through the record's workload file.
    pub fn form(&self) -> Workload {
        Workload {
            kind: WorkloadKind::Workload,
            version: Version::V1alpha1,
            workload_type: WorkloadType::Agent,
            team: self.workload.team.clone(),
            image: self.image.clone(),
            run: Run::default(),
            serve: Some(self.serve.clone()),
            keep: self.keep.clone(),
            reach: self.reach.clone(),
            pass: None,
            allocation: Some(self.allocation.clone()),
            ask_first: Vec::new(),
            while_open: WhileOpen::default(),
        }
    }
}

/// A workload as it was materialised. Its objects under `system/`, `apps/`
/// and `ax/` are rendered from this entry and the charter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Placed {
    pub workload: WorkloadRef,
    /// The wrapped image, in the charter's registry, pinned by digest.
    pub image: ImageRef,
    /// The owner's image it was made from, pinned by digest.
    pub original: ImageRef,
    /// The command the task runs: the workload's own, or else the image's
    /// entrypoint followed by its command.
    pub command: Vec<String>,
    /// Without a schedule, the workload runs on demand only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<Schedule>,
    pub finish_within: Duration,
    pub allocation: WorkloadAllocation,
    #[serde(default)]
    pub reach: WorkloadReach,
    /// When Tenir placed it: a draft's period runs from here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placed_at: Option<Timestamp>,
    /// While true, its schedule is suspended and Tenir starts none of its
    /// runs: its crew answered a decision about it with `pause`, or one is
    /// open and its `whileOpen` is `pause`. A new version is placed without
    /// it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
    /// The accepted new version, proven beside this one. Nothing renders
    /// from it: this one keeps running until its scenarios pass, or its team
    /// decides to switch anyway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Box<Placed>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum PlatformKind {
    Platform,
}

/// The first build of an empty cluster, under way: every install step of
/// every component in one change, judged once and checked step by step after
/// it merges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Build {
    /// The build's changelog entry, which holds all its steps.
    pub entry: Id,
    /// The record's revision when the build opened, as a full commit id. An
    /// undo takes out every component that the platform there does not hold,
    /// so it never changes while the build is under way.
    pub from: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Component {
    pub name: Name,
    /// The pack that knows how to install, check, upgrade and remove it.
    pub pack: Name,
    /// The component's version or commit, as the pack pins it.
    pub version: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, Parameter>,
    /// Why the component is there.
    pub reason: String,
    /// The workloads that need it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workloads: Vec<WorkloadRef>,
    /// The charter's pin that holds the component, when one does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<PinNote>,
    /// Set while a change moves the component.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<InChange>,
}

/// A parameter's value: text, a whole number, a flag, or a map of text by
/// name, for a parameter that the pack takes as a map, such as settings
/// passed on from the charter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Parameter {
    Flag(bool),
    Number(i64),
    Text(String),
    Map(BTreeMap<String, String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PinNote {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Date>,
}

/// How the changelog entry of a settings change begins: a change of an
/// installed component's parameters at the version it is at. One that
/// restarts the worker pool's workers while tasks run goes, under a change
/// marker, through the pack's upgrade step without moving the version, so
/// that the schedules pause and the runs end first.
pub const SETTINGS_ENTRY: &str = "settings-";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InChange {
    pub phase: Phase,
    /// The version an upgrade moves the component to. An install or a removal has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The step of the change that is under way: the steps before it are done.
    pub step: Name,
    /// The changelog entry of the change.
    pub entry: Id,
    /// While true, the workloads' schedules are paused: the step that
    /// pauses runs sets it, and the change's end or its undo clears it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
    /// The workloads' images wrapped with the runner the change moves to,
    /// by `<team>/<name>`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub wrapped: BTreeMap<String, ImageRef>,
    /// Whether the workloads' templates run the wrapped images: from the
    /// step that switches them, until the change ends and they become the
    /// placements' own, or its undo drops them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub switched: bool,
    /// The record's revision when the change began. An undo that reverts
    /// the whole change brings the cluster's tree back to it, as it was
    /// committed there, since a release renders only its own versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// While true, the step under way runs again: the tree leaves out the
    /// step's Jobs, so that the GitOps engine deletes the ones that ran, and
    /// the commit that clears it brings them back to run anew. A Job whose
    /// manifest stays the same never runs again. Ops' answer `retry` to a
    /// failed step sets it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rerun: bool,
}

/// Which of its pack's steps a change goes through.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Install,
    Upgrade,
    Remove,
}

impl Platform {
    /// Whether a change under way has paused the workloads' schedules.
    pub fn paused(&self) -> bool {
        self.components
            .iter()
            .any(|c| c.change.as_ref().is_some_and(|change| change.paused))
    }

    /// The image the workload's template runs: the one a change under way
    /// switched it to, or else its own.
    pub fn running_image<'a>(&'a self, placed: &'a Placed) -> &'a ImageRef {
        let key = placed.workload.to_string();
        self.components
            .iter()
            .filter_map(|c| c.change.as_ref())
            .filter(|change| change.switched)
            .find_map(|change| change.wrapped.get(&key))
            .unwrap_or(&placed.image)
    }

    pub fn component(&self, name: &str) -> Option<&Component> {
        self.components.iter().find(|c| c.name.as_str() == name)
    }
}

impl Validate for Platform {
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Errors::default();
        if !is_release(&self.release) {
            errors.push(
                "release",
                format!("{:?} is not a Tenir release such as 0.1.0", self.release),
            );
        }
        if let Some(build) = &self.build {
            if !is_commit_id(&build.from) {
                errors.push(
                    "build.from",
                    "must be a full commit id, the one the build began from",
                );
            }
            // A build's steps are the build's: no step of another change
            // hides in it, and the placement stays a change of its own.
            for (i, c) in self.components.iter().enumerate() {
                if c.change.is_some() {
                    errors.push(
                        format!("components[{i}].change"),
                        "no component carries a change while a build is under way",
                    );
                }
            }
            if !self.workloads.is_empty() || !self.agents.is_empty() {
                errors.push(
                    "workloads",
                    "nothing is placed while a build is under way: a placement is a change of its own",
                );
            }
        }
        let mut names = BTreeSet::new();
        for (i, c) in self.components.iter().enumerate() {
            let field = format!("components[{i}]");
            if !names.insert(&c.name) {
                errors.push(
                    format!("{field}.name"),
                    format!("{} appears more than once", c.name),
                );
            }
            if c.version.trim().is_empty() {
                errors.push(format!("{field}.version"), "must not be empty");
            }
            if c.reason.trim().is_empty() {
                errors.push(
                    format!("{field}.reason"),
                    "every component says why it is there",
                );
            }
            if let Some(change) = &c.change {
                let at = format!("{field}.change.target");
                match (change.phase, &change.target) {
                    (Phase::Upgrade, None) => {
                        errors.push(at, "an upgrade names the version it moves to");
                    }
                    // Any upgrade moves the component, but for the marker
                    // the keeper writes for a settings change that pauses
                    // the schedules: at the version the component is at,
                    // with a settings change's entry, the schedules paused,
                    // and no image wrapped or switched. Which component and
                    // which step may carry it is the gate's to judge, with
                    // the packs (`tenir_charter::settings_markers`).
                    (Phase::Upgrade, Some(target))
                        if *target == c.version
                            && !change.entry.as_str().starts_with(SETTINGS_ENTRY) =>
                    {
                        errors.push(at, "a change moves the component to another version");
                    }
                    (Phase::Upgrade, Some(target))
                        if *target == c.version
                            && (!change.paused
                                || change.switched
                                || !change.wrapped.is_empty()) =>
                    {
                        errors.push(
                            at,
                            "a settings change stays at the component's version only with the schedules paused, and no image wrapped or switched",
                        );
                    }
                    (Phase::Install | Phase::Remove, Some(_)) => {
                        errors.push(at, "only an upgrade has a target");
                    }
                    _ => {}
                }
                // A revert is judged against this revision, so it must name
                // one commit, not a ref that could be moved to the change.
                if let Some(from) = &change.from
                    && !is_commit_id(from)
                {
                    errors.push(
                        format!("{field}.change.from"),
                        "must be a full commit id, the one the change began from",
                    );
                }
            }
            // The cluster pulls these while the switch holds: a tag could be
            // moved to another image, so each names its digest.
            for (key, image) in c.change.iter().flat_map(|change| &change.wrapped) {
                if image.digest().is_none() {
                    errors.push(
                        format!("{field}.change.wrapped.{key}"),
                        "must be pinned by digest",
                    );
                }
            }
            for key in c.parameters.keys() {
                let ok = key.chars().next().is_some_and(|ch| ch.is_ascii_lowercase())
                    && key.chars().all(|ch| ch.is_ascii_alphanumeric());
                if !ok {
                    errors.push(
                        format!("{field}.parameters.{key}"),
                        "parameter names are lowerCamelCase",
                    );
                }
            }
        }
        let mut placed = BTreeSet::new();
        for (i, w) in self.workloads.iter().enumerate() {
            let field = format!("workloads[{i}]");
            if !placed.insert(&w.workload) {
                errors.push(
                    format!("{field}.workload"),
                    format!("{} appears more than once", w.workload),
                );
            }
            for (key, image) in [("image", &w.image), ("original", &w.original)] {
                if image.digest().is_none() {
                    errors.push(format!("{field}.{key}"), "must be pinned by digest");
                }
            }
            if w.command.is_empty() {
                errors.push(
                    format!("{field}.command"),
                    "a task runs only the command it names",
                );
            }
            if w.finish_within.seconds() == 0 {
                errors.push(format!("{field}.finishWithin"), "must be longer than zero");
            }
            if w.allocation.at_once == 0 {
                errors.push(format!("{field}.allocation.atOnce"), "must be at least 1");
            }
        }
        for (i, a) in self.agents.iter().enumerate() {
            let field = format!("agents[{i}]");
            if !placed.insert(&a.workload) {
                errors.push(
                    format!("{field}.workload"),
                    format!(
                        "{} is placed more than once, as a task or as an agent",
                        a.workload
                    ),
                );
            }
            if a.image.digest().is_none() {
                errors.push(format!("{field}.image"), "must be pinned by digest");
            }
            if a.trying && a.trial.is_some() {
                errors.push(
                    format!("{field}.trying"),
                    "a trial's entry is a draft version, never an accepted agent being tried",
                );
            }
        }
        errors.into_vec()
    }
}

/// `MAJOR.MINOR.PATCH`, with an optional `-pre.N` suffix.
fn is_release(text: &str) -> bool {
    let (core, pre) = text.split_once('-').unwrap_or((text, ""));
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && (pre.is_empty() || pre.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.'))
}

/// Whether `text` is a full Git commit id: 40 hex digits, or 64 in a
/// repository that uses SHA-256.
pub fn is_commit_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
