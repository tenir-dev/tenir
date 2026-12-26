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
use crate::agent::Caller;
use crate::agent::{KeptDir, UrlPath};
use crate::charter::WorkloadType;
use crate::model::{FormerCaller, PlacedModel, RetiredModel};
use crate::name::{Id, Name};
use crate::parse::{Errors, FieldError, Validate};
use crate::service::PlacedService;
use crate::values::{Date, Duration, ImageRef, Quantity, Timestamp, WorkloadRef};
use crate::workload::{
    Keep, Run, Schedule, Serve, WhileOpen, Workload, WorkloadAllocation, WorkloadKind,
    WorkloadReach, namespace_problem, no_namespaces,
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
    /// The models on the platform, each with the versions that run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<PlacedModel>,
    /// The models that left the platform, so that their callers read at the
    /// door that they are gone, instead of nothing. Tenir writes a note as it
    /// takes a model off. It stays for 30 days, and goes with Tenir's next
    /// change of a model after that.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired_models: Vec<RetiredModel>,
    /// The pods that could call a model and may no more, so that they read at
    /// the door that they may not and whom to ask, instead of nothing. Tenir
    /// writes a note as it drops a caller. It stays for 30 days, and goes with
    /// Tenir's next change of a model after that.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub former_callers: Vec<FormerCaller>,
    /// The services on the platform, each with the versions that run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<PlacedService>,
}

/// An agent as it was placed: everything of its accepted file that renders.
/// Its file, in a ConfigMap under `apps/`, the door's route
/// to it, and its team's session driver under `system/` are rendered from
/// this entry and the charter, never from the workload's file as it stands.
/// So an owner's later change to the file waits in the record until Tenir
/// places the agent again: a change that is no new version, such as its
/// callers, the hosts it reaches or its `atOnce`, as soon as it is accepted;
/// a new version ([`PlacedAgent::new_version`]) beside the one that serves,
/// as [`PlacedAgent::next`], until its trial passes and, when the agent has
/// scenarios, they prove it; its retirement or its
/// removal once retiring is built.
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
    /// reach, and is placed only for a team with an agent placed. Its image is
    /// the one Tenir staged in the charter's registry, pinned by its digest:
    /// on a cluster whose charter names no registry, no trial is placed. While
    /// it is tried, the declaration is a pull request of its own, and the
    /// record holds no file of the agent; a file of the same name that the
    /// record holds must be the declared agent's, and the entry's image is
    /// that file's image as Tenir stages it. Tenir takes it off as soon as
    /// the trial's result is read.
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
    /// The name of the version this entry's form is, the one new sessions
    /// get, when it is not the name its image gives
    /// ([`image_version_name`]): set on a version that was placed beside
    /// another, whose name was chosen then. Absent on an agent's first
    /// version, whose name its image gives, as it always did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<Name>,
    /// The agent's earlier versions that are still live: each served new
    /// sessions once, and sessions may still be on it. Their templates stay
    /// in the agent's file until Tenir drops a version, once Agent
    /// Substrate holds no actor on its template; new sessions never get one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<AgentVersion>,
    /// An accepted new version placed beside this one, as its entry: the
    /// accepted file at its accepted size, with its own name in `version`.
    /// It serves nobody: the keeper tries it through its candidate route,
    /// as an agent is tried before it first serves, proves it with the
    /// agent's scenarios when it has any, and once its trial passes and its
    /// scenarios, if any, kept it, Tenir makes it the version new sessions
    /// get, by a change of its own that moves this entry's version among
    /// the earlier ones and nothing else. A refused one stays beside, serving nobody, until an
    /// accepted change is placed over it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Box<PlacedAgent>>,
}

/// One live version of a placed agent that new sessions no longer get:
/// everything of it that reaches its actor template, with its name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AgentVersion {
    /// The version's name, which the agent's file and its candidate route
    /// carry.
    pub name: Name,
    /// The owner's image, pinned by digest.
    pub image: ImageRef,
    /// The path that answers 200 when the agent can take requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<UrlPath>,
    /// CPU limit of one running session.
    pub cpu: Quantity,
    /// Memory limit of one running session.
    pub memory: Quantity,
    /// The directories a session keeps.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<KeptDir>,
    /// The model credential the version reaches, by name: its template sets
    /// the credential's variable, and the agent's egress keeps the
    /// credential's host while the version is live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Name>,
    /// The name of the actor template the version served with, recorded
    /// when it stopped serving new sessions. A charter change, such as the
    /// variable of the model's credential, can render the same fields as
    /// another template; the sessions on the version stay on this one. So
    /// Tenir looks for actors on this name before it drops the version, and
    /// serves new sessions with the version again only while its fields
    /// still render this name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
}

impl AgentVersion {
    /// Whether `accepted` is this version: the same image, ready path,
    /// limits, kept directories (as a set) and model.
    pub fn is_of(&self, accepted: &Workload) -> bool {
        let files = |f: &[KeptDir]| f.iter().cloned().collect::<BTreeSet<_>>();
        Some(&self.image) == accepted.image.as_ref()
            && accepted.serve.as_ref().and_then(|s| s.ready.as_ref()) == self.ready.as_ref()
            && accepted.allocation.as_ref().map(|a| &a.cpu) == Some(&self.cpu)
            && accepted.allocation.as_ref().map(|a| &a.memory) == Some(&self.memory)
            && files(accepted.kept_files()) == files(&self.files)
            && accepted.reach.model == self.model
    }
}

/// The name of an agent's version that its image gives: `v` and the first
/// eight hex digits of its digest. An agent's first version is named so.
pub fn image_version_name(image: &ImageRef) -> Result<Name, String> {
    let digest = image
        .digest()
        .ok_or("a placed agent's image is pinned by digest")?;
    let hex = digest.split_once(':').map_or(digest, |(_, h)| h);
    Name::new(format!("v{}", &hex[..hex.len().min(8)])).map_err(|e| e.to_string())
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
        if !accepted.workload_type.has_sessions() {
            return Err(format!("{workload} is not an agent"));
        }
        Ok(Self {
            workload: workload.clone(),
            image: accepted
                .image
                .clone()
                .ok_or_else(|| format!("{workload} has no image"))?,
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
            version: None,
            earlier: Vec::new(),
            next: None,
        })
    }

    /// The fields of `accepted` that this entry does not hold as they are,
    /// by their names in the workload file; empty when the entry is the
    /// accepted file's.
    pub fn differs(&self, accepted: &Workload) -> Vec<&'static str> {
        if !accepted.workload_type.has_sessions() {
            return vec!["type"];
        }
        let mut differs = Vec::new();
        if Some(&self.image) != accepted.image.as_ref() {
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
    /// stay on the version they run (a new version is placed beside it
    /// instead, as [`Self::next`]).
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
    /// of all of it, and templates cannot change, so a change of any of them
    /// is another template: a version of its own, placed beside the one that
    /// serves ([`Self::beside`]), with a name of its own
    /// ([`Self::new_version_name`]). The charter's part, the credential's
    /// `env`, reaches the template through `reach.model` alone: the entry and
    /// the accepted file render with the same charter.
    ///
    /// `serve.per` and `serve.tenantsFrom` reach no template and are one all
    /// the same (as a set, for `tenantsFrom`): the session driver keys each
    /// actor by them. A switch of `per` would answer every running caller's
    /// request with 400, and a caller dropped from `tenantsFrom` could no
    /// longer name the tenants it opened sessions for, so their actors would
    /// stay out of reach and counted under `atOnce`, and nothing ends a
    /// session yet.
    pub fn new_version(&self, accepted: &Workload) -> Vec<&'static str> {
        if !accepted.workload_type.has_sessions() {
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
            Some(&self.image) != accepted.image.as_ref(),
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
        if !accepted.workload_type.has_sessions() {
            return Vec::new();
        }
        let mut rest = accepted.clone();
        rest.image = Some(self.image.clone());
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
            image: Some(self.image.clone()),
            model: None,
            service: None,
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

    /// The name of the version this entry's form is: its `version`, or the
    /// one its image gives.
    pub fn version_name(&self) -> Result<Name, String> {
        match &self.version {
            Some(name) => Ok(name.clone()),
            None => image_version_name(&self.image),
        }
    }

    /// This entry's form as one of the agent's versions, with its name.
    pub fn as_version(&self) -> Result<AgentVersion, String> {
        Ok(AgentVersion {
            name: self.version_name()?,
            image: self.image.clone(),
            ready: self.serve.ready.clone(),
            cpu: self.allocation.cpu.clone(),
            memory: self.allocation.memory.clone(),
            files: self
                .keep
                .as_ref()
                .map(|k| k.files.clone())
                .unwrap_or_default(),
            model: self.reach.model.clone(),
            template: None,
        })
    }

    /// The names of every live version: this entry's, the earlier ones' and
    /// the next one's.
    pub fn live_names(&self) -> Vec<Name> {
        let mut names: Vec<Name> = self.version_name().into_iter().collect();
        names.extend(self.earlier.iter().map(|e| e.name.clone()));
        names.extend(self.next.iter().filter_map(|n| n.version_name().ok()));
        names
    }

    /// The earlier live version that `accepted` is, if it is one.
    pub fn earlier_of(&self, accepted: &Workload) -> Option<&AgentVersion> {
        self.earlier.iter().find(|e| e.is_of(accepted))
    }

    /// The fields of `accepted` that every version of the agent shares and
    /// that its sessions are keyed by, which differ from this entry's:
    /// `serve.per` and `serve.tenantsFrom` (as a set). The agent's file
    /// holds one of each for all its versions, so a version that changes
    /// one cannot be placed beside the one that serves: a switch of `per`
    /// would answer every running caller's request with 400, and a caller
    /// dropped from `tenantsFrom` could no longer name the tenants it opened
    /// sessions for.
    pub fn shared_differs(&self, accepted: &Workload) -> Vec<&'static str> {
        self.new_version(accepted)
            .into_iter()
            .filter(|f| matches!(*f, "serve.per" | "serve.tenantsFrom"))
            .collect()
    }

    /// The name a new version made of `accepted` gets beside this entry:
    /// the one its image gives, when no live version has it; else that name
    /// and six hex digits of the version's own fields, so that a version
    /// that keeps the image, such as a resize, has a name of its own.
    pub fn new_version_name(&self, accepted: &Workload) -> Result<Name, String> {
        use sha2::{Digest, Sha256};
        let taken = |n: &Name| self.live_names().contains(n);
        let image = accepted
            .image
            .as_ref()
            .ok_or("an agent's file names its image")?;
        let named = image_version_name(image)?;
        if !taken(&named) {
            return Ok(named);
        }
        let mut files: Vec<String> = accepted
            .kept_files()
            .iter()
            .map(|f| f.as_str().to_owned())
            .collect();
        files.sort();
        files.dedup();
        let allocation = accepted.allocation.as_ref();
        let fields = serde_json::json!({
            "image": image.as_str(),
            "ready": accepted.serve.as_ref().and_then(|s| s.ready.as_ref()).map(|r| r.as_str()),
            "cpu": allocation.map(|a| a.cpu.millis().to_string()),
            "memory": allocation.map(|a| a.memory.millis().to_string()),
            "files": files,
            "model": accepted.reach.model.as_ref().map(|m| m.as_str()),
        });
        let digest = Sha256::digest(fields.to_string().as_bytes());
        for n in 0u8..=255 {
            let hex: String = digest
                .iter()
                .skip(usize::from(n))
                .take(3)
                .map(|b| format!("{b:02x}"))
                .collect();
            let name = Name::new(format!("{named}-{hex}")).map_err(|e| e.to_string())?;
            if !taken(&name) {
                return Ok(name);
            }
        }
        Err("no name is free for the new version".to_owned())
    }

    /// This entry with `accepted`, the file of `workload` and a new version
    /// of it, placed beside it as its next version, over any next version it
    /// had. The version that serves, and the earlier ones, stay as they are.
    pub fn beside(&self, workload: &WorkloadRef, accepted: &Workload) -> Result<Self, String> {
        let mut next = Self::of(workload, accepted, None)?;
        let name = self.without_next().new_version_name(accepted)?;
        next.version = named(name, &next.image);
        Ok(Self {
            next: Some(Box::new(next)),
            ..self.clone()
        })
    }

    /// This entry with no next version.
    pub fn without_next(&self) -> Self {
        Self {
            next: None,
            ..self.clone()
        }
    }

    /// This entry once its next version is the one new sessions get: the
    /// next version's entry, with the time the agent was first placed, and
    /// this entry's version among the earlier ones. Nothing without a next
    /// version.
    pub fn switched(&self) -> Option<Result<Self, String>> {
        let next = self.next.as_deref()?;
        Some(self.as_version().map(|current| {
            let mut earlier = self.earlier.clone();
            earlier.push(current);
            Self {
                placed_at: self.placed_at,
                earlier,
                next: None,
                ..next.clone()
            }
        }))
    }

    /// This entry with `accepted`, the file of `workload`, as the version new
    /// sessions get again, when it is one of the earlier live versions: no
    /// trial, since it served. This entry's version joins the earlier ones,
    /// and a next version, which the accepted file no longer is, goes.
    pub fn back_to(
        &self,
        workload: &WorkloadRef,
        accepted: &Workload,
    ) -> Option<Result<Self, String>> {
        let back = self.earlier_of(accepted)?;
        Some(
            Self::of(workload, accepted, self.placed_at).and_then(|mut entry| {
                let mut earlier: Vec<AgentVersion> = self
                    .earlier
                    .iter()
                    .filter(|e| e.name != back.name)
                    .cloned()
                    .collect();
                earlier.push(self.as_version()?);
                entry.version = named(back.name.clone(), &entry.image);
                entry.earlier = earlier;
                Ok(entry)
            }),
        )
    }

    /// The live versions that keep other directories than this entry's
    /// own, when this entry's own is marked "move everyone": each version's
    /// name and its kept directories, sorted. The agent's file holds a
    /// version marked to move everyone only beside versions that keep the
    /// same directories (the session driver moves a session only between
    /// such versions), so an entry with any cannot be rendered: Tenir
    /// neither places such a next version beside a marked one nor switches
    /// to a marked one while an earlier version keeps other directories.
    pub fn kept_apart(&self) -> Vec<(Name, Vec<String>)> {
        if !self.serve.move_everyone {
            return Vec::new();
        }
        let set = |files: &[KeptDir]| {
            let mut dirs: Vec<String> = files.iter().map(|f| f.as_str().to_owned()).collect();
            dirs.sort();
            dirs.dedup();
            dirs
        };
        let own = set(self.keep.as_ref().map_or(&[][..], |k| k.files.as_slice()));
        let mut apart: Vec<(Name, Vec<String>)> = self
            .earlier
            .iter()
            .map(|e| (e.name.clone(), set(&e.files)))
            .collect();
        if let Some(next) = self.next.as_deref()
            && let Ok(name) = next.version_name()
        {
            apart.push((
                name,
                set(next.keep.as_ref().map_or(&[][..], |k| k.files.as_slice())),
            ));
        }
        apart.retain(|(_, dirs)| *dirs != own);
        apart
    }

    /// The directories this entry's own version keeps, sorted.
    pub fn kept_dirs(&self) -> Vec<String> {
        let mut dirs: Vec<String> = self
            .keep
            .as_ref()
            .map_or(&[][..], |k| k.files.as_slice())
            .iter()
            .map(|f| f.as_str().to_owned())
            .collect();
        dirs.sort();
        dirs.dedup();
        dirs
    }

    /// This entry with `template` recorded on its last earlier version, the
    /// one that served until the change that makes this entry.
    pub fn recording(mut self, template: Option<String>) -> Self {
        if let Some(last) = self.earlier.last_mut() {
            last.template = template;
        }
        self
    }

    /// This entry with nothing recorded on its last earlier version, so
    /// that it compares with [`Self::switched`] and [`Self::back_to`].
    pub fn unrecorded(&self) -> Self {
        self.clone().recording(None)
    }

    /// This entry without its earlier version `name`, if it has one.
    pub fn dropped(&self, name: &Name) -> Option<Self> {
        self.earlier.iter().any(|e| &e.name == name).then(|| Self {
            earlier: self
                .earlier
                .iter()
                .filter(|e| &e.name != name)
                .cloned()
                .collect(),
            ..self.clone()
        })
    }
}

/// `name` as an entry's `version`: absent when the image gives it.
fn named(name: Name, image: &ImageRef) -> Option<Name> {
    (image_version_name(image).ok().as_ref() != Some(&name)).then_some(name)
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

    /// Notes each model of `before` that this platform has no more as retired
    /// on `today`, and each caller that a model has no more as dropped, and
    /// drops the notes that are over and those of the models and the callers
    /// that came back.
    ///
    /// `written` is the platform of this same change as it stands in its pull
    /// request, if it is open. Its notes keep their day, and one that was not
    /// over then stays: a change that waits for an approval does not become
    /// another one at midnight. A day that no change of the last 30 days can
    /// have is not kept.
    pub fn note_retired(&mut self, before: &Platform, today: &Date, written: Option<&Platform>) {
        self.note_former_callers(before, today, written);
        let written = written.map_or(&[][..], |w| w.retired_models.as_slice());
        let gone = before.models.iter().map(|m| RetiredModel {
            team: m.team.clone(),
            name: m.name.clone(),
            callers: m.callers.clone(),
            retired: written
                .iter()
                .find(|w| w.workload() == m.workload() && w.callers == m.callers)
                .filter(|w| w.retired.as_str() <= today.as_str() && !w.is_over(today))
                .map_or_else(|| today.clone(), |w| w.retired.clone()),
        });
        let mut notes: Vec<RetiredModel> = before
            .retired_models
            .iter()
            .filter(|r| !r.is_over(today) || written.contains(r))
            .cloned()
            .chain(gone)
            .filter(|r| self.models.iter().all(|m| m.workload() != r.workload()))
            .collect();
        notes.sort_by_key(RetiredModel::workload);
        self.retired_models = notes;
    }

    /// Notes the pods that could call a model by `before`, and by this platform
    /// may not call the one of that name.
    fn note_former_callers(&mut self, before: &Platform, today: &Date, written: Option<&Platform>) {
        let written = written.map_or(&[][..], |w| w.former_callers.as_slice());
        let note = |team: &Name, name: &Name, caller: &Caller, dropped: &Date| FormerCaller {
            team: team.clone(),
            name: name.clone(),
            caller: caller.clone(),
            dropped: dropped.clone(),
        };
        let dropped = before.models.iter().flat_map(|m| {
            m.callers.iter().map(|caller| {
                let new = note(&m.team, &m.name, caller, today);
                let kept = written.iter().find(|w| w.is_of(&new));
                kept.filter(|w| w.dropped.as_str() <= today.as_str() && !w.is_over(today))
                    .cloned()
                    .unwrap_or(new)
            })
        });
        // Those of a model that was retired, once its name is placed again.
        let retired = before.retired_models.iter().flat_map(|r| {
            let of_it = r.callers.iter();
            of_it.map(|caller| note(&r.team, &r.name, caller, &r.retired))
        });
        let of_placed = dropped.chain(retired).filter(|f| {
            let mut models = self.models.iter();
            models.any(|m| m.workload() == f.workload())
        });
        let mut notes: Vec<FormerCaller> = before
            .former_callers
            .iter()
            .cloned()
            .chain(of_placed)
            // No token of the cluster's names a task or an agent.
            .filter(|f| matches!(f.caller, Caller::Pod { .. }))
            .filter(|f| !f.is_over(today) || written.contains(f))
            .filter(|f| !self.calls(f))
            .collect();
        notes.sort_by_key(|f| (f.workload(), f.caller.clone()));
        self.former_callers = notes;
    }

    /// Whether the caller may call the model of that name.
    fn calls(&self, former: &FormerCaller) -> bool {
        let mut models = self.models.iter();
        models.any(|m| m.workload() == former.workload() && m.callers.contains(&former.caller))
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
            let nothing = self.workloads.is_empty() && self.agents.is_empty();
            let placed = [
                ("workloads", !nothing),
                ("models", !self.models.is_empty()),
                ("services", !self.services.is_empty()),
            ];
            if let Some((list, _)) = placed.iter().find(|(_, any)| *any) {
                errors.push(
                    *list,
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
            if (a.trial.is_some() || a.trying) && (a.next.is_some() || !a.earlier.is_empty()) {
                errors.push(
                    format!("{field}.next"),
                    "a draft version on trial, and an agent tried before it serves, have one version: a new version is placed over them",
                );
            }
            for (at, serve) in [
                ("serve", Some(&a.serve)),
                ("next.serve", a.next.as_ref().map(|next| &next.serve)),
            ] {
                let Some(serve) = serve else { continue };
                let at = format!("{field}.{at}");
                no_namespaces(&mut errors, &format!("{at}.callers"), &serve.callers);
                no_namespaces(
                    &mut errors,
                    &format!("{at}.tenantsFrom"),
                    &serve.tenants_from,
                );
            }
            let mut names = BTreeSet::new();
            for name in a.live_names() {
                if !names.insert(name.clone()) {
                    errors.push(
                        format!("{field}.earlier"),
                        format!("the version {name} is named more than once"),
                    );
                }
            }
            for (j, e) in a.earlier.iter().enumerate() {
                if e.image.digest().is_none() {
                    errors.push(
                        format!("{field}.earlier[{j}].image"),
                        "must be pinned by digest",
                    );
                }
            }
            if let Some(next) = &a.next {
                if next.workload != a.workload {
                    errors.push(
                        format!("{field}.next.workload"),
                        format!(
                            "is {}, and the next version is {}'s",
                            next.workload, a.workload
                        ),
                    );
                }
                if next.image.digest().is_none() {
                    errors.push(format!("{field}.next.image"), "must be pinned by digest");
                }
                if next.next.is_some()
                    || !next.earlier.is_empty()
                    || next.trial.is_some()
                    || next.trying
                    || next.placed_at.is_some()
                {
                    errors.push(
                        format!("{field}.next"),
                        "a next version is the accepted file's entry alone: it has no next, earlier, trial, trying or placedAt of its own",
                    );
                }
            }
        }
        for (i, m) in self.models.iter().enumerate() {
            let field = format!("models[{i}]");
            let workload = m.workload();
            if placed.contains(&workload)
                || self.models[..i].iter().any(|o| o.workload() == workload)
            {
                errors.push(
                    format!("{field}.name"),
                    format!("{workload} is placed more than once"),
                );
            }
            m.validate(&mut errors, &field);
        }
        for (i, s) in self.services.iter().enumerate() {
            let field = format!("services[{i}]");
            if placed.contains(&s.workload)
                || self.models.iter().any(|m| m.workload() == s.workload)
                || self.services[..i].iter().any(|o| o.workload == s.workload)
            {
                errors.push(
                    format!("{field}.workload"),
                    format!("{} is placed more than once", s.workload),
                );
            }
            s.validate(&mut errors, &field);
        }
        for (i, r) in self.retired_models.iter().enumerate() {
            let workload = r.workload();
            let field = format!("retiredModels[{i}]");
            if self.models.iter().any(|m| m.workload() == workload) {
                errors.push(
                    format!("{field}.name"),
                    format!(
                        "{workload} is placed under models too: its note goes when it comes back"
                    ),
                );
            }
            if self.retired_models[..i]
                .iter()
                .any(|o| o.workload() == workload)
            {
                errors.push(
                    format!("{field}.name"),
                    format!("{workload} appears more than once"),
                );
            }
            r.validate(&mut errors, &field);
        }
        for (i, f) in self.former_callers.iter().enumerate() {
            let field = format!("formerCallers[{i}].caller");
            let (caller, workload) = (&f.caller, f.workload());
            if let Some(why) = namespace_problem(caller) {
                errors.push(&field, why);
            }
            if self.calls(f) {
                errors.push(
                    &field,
                    format!("{caller} may call {workload}: its note goes when it comes back"),
                );
            }
            if self.former_callers[..i].iter().any(|o| o.is_of(f)) {
                errors.push(
                    &field,
                    format!("{caller} appears more than once for {workload}"),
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
