// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The planner: from the charter, the accepted workloads and the packs, the
//! components the cluster needs, compared with `platform.yaml`, as an
//! ordered plan of the packs' steps. Pure: the same record, packs and
//! inputs give the same plan.
//!
//! The components follow the workload types, by the table in
//! [`tenir_packs::needs`]. The first accepted workload of any type needs Argo
//! CD when the cluster has no GitOps engine. The first that runs in a gVisor
//! sandbox needs Agent Substrate and a worker pool. The first task also needs
//! AX, and the first agent the door. A platform whose last task retires
//! proposes to remove AX, and one whose last agent retires, the door; Agent
//! Substrate and the worker pool go when no workload needs them. Components
//! install in the order of their packs' needs and each pack's steps in its
//! own order. What models run on is in `for_models`, and a caller that asks
//! for a [`Part`] of the plan gets it without the other.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use tenir_packs::index::WORKER_POOL;
use tenir_packs::mirror::{self, Copy};
use tenir_packs::needs::{
    self, AGENT_SUBSTRATE, ARGO_CD, AX, DOOR, KEDA, MODEL_DOOR, Needs, PROMETHEUS,
};
use tenir_packs::sizing::worker_pool;
use tenir_packs::{Index, Pack};
use tenir_record::charter::{Charter, Pin, RegistryUse, SnapshotStorage, WorkloadType};
use tenir_record::platform::{Component, Parameter, Phase};
use tenir_record::workload::{Completeness, WorkloadAllocation};
use tenir_record::{ChangeClass, Name, Snapshot, UndoKind};

mod for_models;

pub use for_models::{
    APPLICATIONS as FOR_MODELS, ForModels, NO_STORAGE_CLASS, may_want_models, taken_namespace,
};
pub(crate) use for_models::{
    brings_application, called, has_its_namespace, is_for_models, of_models,
};

/// The pack parameter that has a failed install Job tried again.
const TRY_AGAIN: &str = "tryAgain";

/// How long a worker holds SIGTERM back when its pod ends, once the record
/// has an agent: long enough for the session drivers to see the worker drain
/// and suspend its sessions. A driver waits up to 2 minutes for a session's
/// request in flight to end before it suspends the session
/// (`tenir_sessions::door::DRAIN_WAIT`), sees the drain within its sweep of
/// a second, and a synchronous suspend took 0.5 to 1.6 s on a cluster:
/// 150 s leaves 30 s for the suspends of every session on the worker after
/// the longest wait, four at once (`tenir_sessions::door::DRAIN_AT_ONCE`,
/// whose docs give the worst case).
const DRAIN_SECONDS: u32 = 150;

/// The door's identity for Agent Substrate's router: the account `door` in
/// `tenir-door`. The router lists it once the record has an agent.
pub const DOOR_IDENTITY: &str = "spiffe://cluster.local/ns/tenir-door/sa/door";

/// Agent Substrate's parameters of its database's volume, which its
/// installer makes once, on a new install: an upgrade keeps them as the
/// platform was installed, whatever the charter says now, since Kubernetes
/// refuses a change to a StatefulSet's volume claim.
/// So are the kinds that the cluster had from someone else: an upgrade that
/// forgot them would apply Tenir's over them.
const MADE_ONCE: [&str; 3] = [
    "databaseVolumeSize",
    "databaseStorageClass",
    "crdsInCluster",
];

/// The `prometheus` pack's parameter for the namespace of the KEDA that the
/// cluster has from someone else.
pub(crate) const KEDA_NAMESPACE: &str = "kedaNamespace";

/// The door's parameter for the issuer of the cluster's service account
/// tokens, which the door trusts: the planner fills it from what the API
/// server names ([`Issuer`]).
pub const DOOR_ISSUER: &str = tenir_packs::render::door::ISSUER_PARAMETER;

/// The issuer of the cluster's service account tokens, as the keeper read
/// it from the API server's discovery document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Issuer {
    /// The issuer the API server names.
    Read(String),
    /// Why it could not be read: the keeper has not read it once since it
    /// started.
    Unread(String),
}

/// Kubernetes' own issuer, which a cluster whose API server names no other
/// has, and the door's default.
impl Default for Issuer {
    fn default() -> Self {
        Issuer::Read(tenir_packs::render::door::DEFAULT_ISSUER.to_owned())
    }
}

/// What the planner knows about the cluster and Tenir beyond the record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inputs {
    /// The keeper's image, which the AX pack's password Job runs.
    pub keeper_image: String,
    /// The keeper's identity for Agent Substrate's router.
    pub keeper_identity: String,
    /// The record repository, as the GitOps engine clones it.
    pub record_repository: String,
    /// The cluster's default StorageClass, when it has one.
    pub default_storage_class: Option<String>,
    /// Whether a GitOps engine that is not Tenir's is on the cluster. A
    /// charter that names one in `mustReuse.gitops` says so too.
    pub gitops_present: bool,
    /// Today, as `YYYY-MM-DD`, against which pins expire. Without it, every
    /// pin holds.
    pub today: Option<String>,
    /// Packs the platform carries besides those its workloads need, by
    /// name, as ops set the keeper up.
    pub also: Vec<String>,
    /// Where the keeper and its Jobs reach a registry other than by its own
    /// name, as `<registry>=http://<host>` or `<registry>=https://<host>`.
    pub registry_endpoints: Vec<String>,
    /// Whether the keeper reads the registry with its read Secret and never
    /// without it.
    pub registry_read: bool,
    /// The issuer of the cluster's service account tokens, which the door
    /// trusts.
    pub issuer: Issuer,
    /// What the cluster has of what models run on. Nothing in a build that
    /// serves no model, where a model then needs none of it.
    pub for_models: Option<ForModels>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedStep {
    pub id: String,
    pub class: ChangeClass,
    pub undo: UndoKind,
}

/// One component to install or move: its entry in `platform.yaml` once
/// done, the phase, and the steps in order.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Planned {
    pub component: Component,
    pub phase: Phase,
    pub steps: Vec<PlannedStep>,
}

/// One parameter of a settings change: its value in `platform.yaml` and the
/// one the planner works out, each absent when empty, and the class and undo
/// that the pack gives a change of it, by which the gate judges it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Setting {
    pub parameter: String,
    pub from: Option<Parameter>,
    pub to: Option<Parameter>,
    pub class: ChangeClass,
    pub undo: UndoKind,
}

/// A component installed at this release's version whose settings the
/// workloads changed: one pull request that changes its parameters in
/// `platform.yaml`, with no change marker. Argo CD then applies the objects
/// of `steps` again, and their Jobs run again, since a changed Job is created
/// anew.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    /// The entry as `platform.yaml` holds it once the change merges.
    pub component: Component,
    pub changes: Vec<Setting>,
    /// The pack's install steps that render a changed parameter, in the
    /// pack's order, each with the strictest class and undo among them.
    pub steps: Vec<PlannedStep>,
    /// Whether the change restarts or removes workers: a new drain hook or
    /// worker size changes the workers' pod template, and a smaller pool
    /// removes workers. A worker that ends passes SIGTERM to its runs.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub restarts: bool,
    /// Whether the change goes as the pool's upgrade step does for tasks:
    /// it restarts or removes workers while the record has tasks, so the
    /// schedules pause and the runs in flight end before it reaches the
    /// cluster, and the schedules go on once the workers are ready.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pauses: bool,
    /// Whether the change waits for the plan's removals: the pool loses its
    /// drain hook only once the router has dropped the door and the door
    /// has gone.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub after_removals: bool,
}

/// How the changelog entry of a settings change begins, and so the branches
/// of its pull requests.
pub const SETTINGS: &str = tenir_record::platform::SETTINGS_ENTRY;

/// The step of a paused settings change in which the schedules are paused
/// and Tenir waits for the runs in flight, before the new settings reach the
/// cluster. Its marker stays at the pack's own step, which the gate knows.
pub const PAUSE_STEP: &str = "pause";

/// Whether `settings` opens before the plan's changes of components: every
/// settings change does, but the one that takes the pool's hook off, which
/// waits for the plan's removals.
pub fn goes_now(settings: &Settings, plan: &Plan) -> bool {
    !settings.after_removals || !plan.components.iter().any(|p| p.phase == Phase::Remove)
}

/// Whether a changelog entry's id names a settings change.
pub fn is_settings(entry: &str) -> bool {
    entry.starts_with(SETTINGS)
}

impl Settings {
    /// The stem of its changelog entry and its branch: one for each
    /// component, and for each change from the values in `platform.yaml` to
    /// the values the workloads ask, so that closing one declines that
    /// change alone. The same values asked from other ones are asked again.
    pub fn stem(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        for change in &self.changes {
            hash.update(change.parameter.as_bytes());
            hash.update([0]);
            hash.update(format!("{:?}", change.from).as_bytes());
            hash.update([0]);
            hash.update(format!("{:?}", change.to).as_bytes());
            hash.update([0]);
        }
        let hex: String = hash.finalize()[..6]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("{SETTINGS}{}-{hex}", self.component.name)
    }

    /// The branch of its first pull request.
    pub fn branch(&self, prefix: &str) -> String {
        format!("{prefix}{}", self.stem())
    }

    /// The last of its parameters' classes in `ChangeClass`'s declaration
    /// order: a label for its changelog entry, not a judgement of which is
    /// stricter, since classes have no such order. The gate judges each
    /// parameter by its own class.
    pub fn class(&self) -> ChangeClass {
        self.changes
            .iter()
            .map(|c| c.class)
            .max()
            .unwrap_or(ChangeClass::PlatformPatch)
    }

    /// The hardest undo among its parameters'.
    pub fn undo(&self) -> UndoKind {
        self.changes
            .iter()
            .map(|c| c.undo)
            .max()
            .unwrap_or(UndoKind::Revert)
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    /// Images to copy into the charter's mirror before any step.
    #[serde(skip)]
    pub copies: Vec<Copy>,
    pub components: Vec<Planned>,
    /// The settings changes of installed components, which come before the
    /// components' changes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<Settings>,
    /// For ops: what will be installed, with which privileges, at what cost.
    pub summary: Vec<String>,
    /// What the charter's pins hold back, and why.
    pub blocked: Vec<String>,
    /// By component, what ops declined before of the values its upgrade
    /// brings, for the upgrade's words for ops.
    #[serde(skip)]
    pub declined_before: BTreeMap<String, String>,
    /// By pack, a component the workloads need that the plan holds instead
    /// of installing it, and why: what an agent that needs it waits for.
    #[serde(skip)]
    pub held: BTreeMap<String, String>,
    /// Why no model may be placed, whatever is installed: nothing would
    /// apply it, or something it runs on is held.
    #[serde(skip)]
    pub no_model: Option<String>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.components.is_empty() && self.settings.is_empty()
    }
}

/// Which changes a plan holds. What holds a pack that only models need holds
/// models alone, so the keeper carries the two parts apart: tasks, agents
/// and Tenir itself never wait for a change of a models' pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    All,
    /// Everything but what only models need.
    Platform,
    /// What only models need.
    Models,
}

impl Part {
    /// The part that a change of `pack` belongs to.
    pub fn of(pack: &str) -> Self {
        if is_for_models(pack) {
            Self::Models
        } else {
            Self::Platform
        }
    }

    fn holds(self, pack: &str) -> bool {
        self == Self::All || self == Self::of(pack)
    }
}

/// The plan for `cluster`.
pub fn plan(record: &Snapshot, cluster: &Name, packs: &Index, inputs: &Inputs) -> Plan {
    part(Part::All, record, cluster, packs, inputs)
}

/// The plan for `cluster`, with the changes of `part` alone, and their
/// images and their words for ops. What the plan holds back, and why, is
/// that of the whole.
pub fn part(part: Part, record: &Snapshot, cluster: &Name, packs: &Index, inputs: &Inputs) -> Plan {
    let table = match inputs.for_models {
        // Only a keeper that reads what models run on, as in a build that
        // serves them, plans it.
        Some(_) => needs::as_if_models_were_served,
        None => needs::of,
    };
    plan_by(table, part, record, cluster, packs, inputs)
}

/// The plan, with what each workload type needs read from `table`.
fn plan_by(
    table: fn(WorkloadType) -> &'static [&'static str],
    part: Part,
    record: &Snapshot,
    cluster: &Name,
    packs: &Index,
    inputs: &Inputs,
) -> Plan {
    let Some(charter) = record.charters.get(cluster) else {
        return Plan::default();
    };
    // The platform is planned for what is placed, not for what waits.
    // While an agent is placed, its team's atespace, the
    // door and its share of the worker pool stay, whether the agent is
    // still accepted, whether the charter still allows agents, and whatever
    // its workload file now asks: the pool counts the larger of the entry's
    // allocation and the file's.
    let placed_agents: &[tenir_record::platform::PlacedAgent] = record
        .platforms
        .get(cluster)
        .map_or(&[], |p| p.agents.as_slice());
    let more_than_declared = |dir: &tenir_record::snapshot::WorkloadDir| {
        dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared
    };
    // The pool holds only the types that run in it.
    let in_pool = |kind: WorkloadType| table(kind).contains(&WORKER_POOL);
    let sized = |a: &&tenir_record::platform::PlacedAgent| {
        a.trial.is_none() && in_pool(WorkloadType::Agent)
    };
    let allocations: Vec<WorkloadAllocation> = record
        .workloads
        .iter()
        .filter(|(workload, dir)| {
            more_than_declared(dir)
                && in_pool(dir.workload.workload_type)
                && !placed_agents.iter().any(|a| &a.workload == *workload)
        })
        .filter_map(|(_, dir)| dir.workload.allocation.clone())
        // A trial's entry runs one session in the room the pool keeps for
        // trials, the draft allocation, below.
        .chain(placed_agents.iter().filter(sized).map(|a| {
            let file = record
                .workloads
                .get(&a.workload)
                .filter(|dir| more_than_declared(dir))
                .and_then(|dir| dir.workload.allocation.as_ref());
            // Sessions on an earlier version run at its size, and a next
            // version's trial at its own: the pool makes room for the
            // largest of them all, a resize down included.
            let mut room = larger(&a.allocation, file);
            for earlier in &a.earlier {
                room = larger(
                    &room,
                    Some(&WorkloadAllocation {
                        cpu: earlier.cpu.clone(),
                        memory: earlier.memory.clone(),
                        at_once: room.at_once,
                    }),
                );
            }
            if let Some(next) = a.next.as_deref() {
                room = larger(&room, Some(&next.allocation));
            }
            room
        }))
        .collect();
    let may_run = |kind: WorkloadType| charter.may_run.iter().any(|m| m.kind == kind);
    // The types with a workload on the cluster: accepted, of a type that the
    // charter allows, or an agent, a model or a service that is placed.
    let mut kinds: BTreeSet<WorkloadType> = record
        .workloads
        .values()
        .filter(|dir| may_run(dir.workload.workload_type) && more_than_declared(dir))
        .map(|dir| dir.workload.workload_type)
        .collect();
    if !placed_agents.is_empty() {
        kinds.insert(WorkloadType::Agent);
    }
    if record
        .platforms
        .get(cluster)
        .is_some_and(|p| !p.models.is_empty())
    {
        kinds.insert(WorkloadType::Model);
    }
    if record
        .platforms
        .get(cluster)
        .is_some_and(|p| !p.services.is_empty())
    {
        kinds.insert(WorkloadType::Service);
    }
    let mut needs = Needs::by(table, kinds.iter().copied());
    if charter.must_reuse.prometheus.is_some() {
        needs = needs.but(PROMETHEUS);
    }
    if !for_models::more_than_one_copy(record, cluster) {
        needs = needs.but(KEDA);
    }
    let tasks = kinds.contains(&WorkloadType::Task);
    let agents = kinds.contains(&WorkloadType::Agent);
    let mut agent_teams = if may_run(WorkloadType::Agent) {
        agent_teams(record)
    } else {
        BTreeSet::new()
    };
    agent_teams.extend(placed_agents.iter().map(|a| a.workload.team.to_string()));
    let platform = record.platforms.get(cluster);
    // Settings changes of components that no workload needs, and why a
    // removal waits.
    let mut settings: Vec<Settings> = Vec::new();
    let mut blocked: Vec<String> = Vec::new();
    if !needs.contains(AGENT_SUBSTRATE) {
        // No workload left needs Agent Substrate, so the planner wants none
        // and would change none of its settings: its router would still list
        // the door when the door's removal comes. A settings change takes
        // the door off the router's list first, as when the last agent
        // retires beside tasks: the router drops the door,
        // then the door goes, then the worker pool and Agent Substrate.
        // When that change cannot be planned, the door's removal waits, and
        // the plan says why.
        settings.extend(
            platform
                .filter(|p| had_agents(p))
                .and_then(|p| door_leaves_the_router(record, packs, p)),
        );
        blocked.extend(
            router_keeps_the_door(record, cluster, packs, inputs)
                .map(|why| format!("The door's removal waits: {why}")),
        );
    }
    let mut leaving = removals(table, record, cluster, packs, &needs, inputs, &mut blocked);
    leaving.retain(|c| part.holds(c.component.pack.as_str()));
    if needs.is_empty() {
        // No workload of any type is left.
        settings.retain(|s: &Settings| part.holds(s.component.pack.as_str()));
        return Plan {
            summary: settings
                .iter()
                .flat_map(|s| settings_words(s, !placed_agents.is_empty()))
                .collect(),
            settings,
            components: leaving,
            blocked,
            ..Plan::default()
        };
    }
    // Trials run under the draft allocation, one at a time each.
    let trials = charter
        .allocations
        .get(&Name::new(tenir_record::charter::DRAFT).expect("a valid name"))
        .map(|draft| WorkloadAllocation {
            cpu: draft.cpu.clone(),
            memory: draft.memory.clone(),
            at_once: draft.at_once,
        });
    let size = worker_pool(allocations.iter().chain(trials.as_ref()));
    let ax_identity = "spiffe://cluster.local/ns/ax-system/sa/ax-server";
    let mut wanted: Vec<(&str, &str, BTreeMap<String, Parameter>)> = Vec::new();
    let text = |s: &str| Parameter::Text(s.to_owned());
    if needs.contains(ARGO_CD) && !inputs.gitops_present && charter.must_reuse.gitops.is_none() {
        wanted.push((
            ARGO_CD,
            "The cluster has no GitOps engine.",
            argo_cd(charter, platform, inputs),
        ));
    }
    let (with_ax, with_door) = (needs.contains(AX), needs.contains(DOOR));
    // The router lists AX's server while there are tasks, the keeper, and the
    // door once the record has an agent. AX's server owns Agent Substrate
    // while AX is there.
    let mut identities = Vec::new();
    if with_ax {
        identities.push(ax_identity);
    }
    identities.push(inputs.keeper_identity.as_str());
    if with_door {
        identities.push(DOOR_IDENTITY);
    }
    let mut substrate = BTreeMap::from([
        ("routerIdentities".to_owned(), text(&identities.join(","))),
        (
            "globalOwners".to_owned(),
            text(if with_ax {
                "system:serviceaccount:ax-system:ax-server"
            } else {
                ""
            }),
        ),
    ]);
    // Each team with an agent gets an atespace and its session driver as
    // editor, and the keeper reads all of Agent Substrate's state to check it.
    if agents {
        substrate.insert(
            "agentTeams".into(),
            text(&agent_teams.iter().cloned().collect::<Vec<_>>().join(",")),
        );
        if let Some(keeper) = principal_of(&inputs.keeper_identity) {
            substrate.insert("globalViewers".into(), text(&keeper));
        }
    }
    match &charter.snapshot_storage {
        // Agent Substrate's own settings and its plugin's environment, as
        // the charter gives them, and the Secret ops made.
        Some(SnapshotStorage::Settings(storage)) => {
            substrate.insert(
                "snapshotSettings".into(),
                Parameter::Map(storage.settings.clone()),
            );
            if !storage.plugin.is_empty() {
                substrate.insert(
                    "snapshotPlugin".into(),
                    Parameter::Map(storage.plugin.clone()),
                );
            }
            if let Some(secret) = &storage.secret {
                substrate.insert("snapshotSecret".into(), text(secret.as_str()));
            }
        }
        // The bucket a charter of 0.8.0 or 0.8.1 names, rendered as they did.
        Some(SnapshotStorage::Bucket(storage)) => {
            substrate.insert("snapshotEndpoint".into(), text(storage.endpoint.as_str()));
            substrate.insert("snapshotBucket".into(), text(storage.bucket.as_str()));
            substrate.insert("snapshotRegion".into(), text(storage.region()));
        }
        None => {}
    }
    if let Some(provider) = &charter.image_credential_provider {
        substrate.insert(
            "imageCredentialProviderConfig".into(),
            text(provider.config.as_str()),
        );
        substrate.insert(
            "imageCredentialProviderBinDir".into(),
            text(provider.bin_dir.as_str()),
        );
    }
    if let Some(volume) = &charter.database_volume {
        if let Some(size) = &volume.size {
            substrate.insert("databaseVolumeSize".into(), text(size.as_str()));
        }
        if let Some(class) = &volume.storage_class {
            substrate.insert("databaseStorageClass".into(), text(class.as_str()));
        }
    }
    if needs.contains(AGENT_SUBSTRATE) {
        wanted.push((
            AGENT_SUBSTRATE,
            match (tasks, agents) {
                (true, true) => "Tasks and agents run in gVisor sandboxes on Agent Substrate.",
                (false, true) => "Agents run in gVisor sandboxes on Agent Substrate.",
                _ => "Tasks run in gVisor sandboxes on Agent Substrate.",
            },
            substrate,
        ));
    }
    let mut pool = BTreeMap::from([
        (
            "size".to_owned(),
            Parameter::Number(i64::from(size.replicas)),
        ),
        ("workerCpu".to_owned(), text(size.cpu.as_str())),
        ("workerMemory".to_owned(), text(size.memory.as_str())),
    ]);
    // Workers that host sessions hold SIGTERM back, so that sessions are
    // suspended before a worker ends.
    if agents && in_pool(WorkloadType::Agent) {
        pool.insert("preStopSeconds".into(), text(&DRAIN_SECONDS.to_string()));
    }
    if needs.contains(WORKER_POOL) {
        wanted.push((
            WORKER_POOL,
            match (tasks, agents) {
                (true, true) => "The accepted workloads' runs and sessions, and AX's canary task.",
                (false, true) => "The agents' sessions.",
                _ => "The accepted workloads' runs, and AX's canary task.",
            },
            pool,
        ));
    }
    // AX comes with the first task, and the door with the first agent.
    if with_ax {
        let mut ax = BTreeMap::from([("tenirImage".to_owned(), text(&inputs.keeper_image))]);
        if let Some(class) = &inputs.default_storage_class {
            ax.insert("storageClass".into(), text(class));
        }
        wanted.push((AX, "Tasks are AX tasks.", ax));
    }
    let mut held = BTreeMap::new();
    if with_door {
        let found = platform.and_then(|p| p.components.iter().find(|c| c.pack.as_str() == "door"));
        let substrate = substrate_namespace(packs, platform);
        let actor = tenir_packs::render::door::actor_issuer(&substrate);
        match door_parameters(packs, DOOR, found, &inputs.issuer, Some(&actor)) {
            DoorIssuer::Set(parameters) => {
                wanted.push(("door", "Agents are served through the door.", parameters));
            }
            DoorIssuer::Kept(parameters, why) => {
                if let Some(why) = why {
                    blocked.push(format!("The door keeps the issuer it trusts: {why}"));
                }
                wanted.push(("door", "Agents are served through the door.", parameters));
            }
            DoorIssuer::Held(why) => {
                blocked.push(format!("The door is not installed: {why}"));
                held.insert("door".to_owned(), why);
            }
        }
    }
    let models = for_models::planned(record, cluster, packs, charter, inputs, &needs);
    wanted.extend(models.wanted);
    held.extend(models.held);
    blocked.extend(models.blocked);
    // Tenir, which every type needs too, comes through here: ops set the
    // keeper up to carry it.
    for name in &inputs.also {
        // Tenir itself runs with the keeper's own image and record.
        let parameters = if name == "tenir" {
            let mut tenir = BTreeMap::from([
                ("image".to_owned(), text(&inputs.keeper_image)),
                (
                    "recordRepository".to_owned(),
                    text(&inputs.record_repository),
                ),
            ]);
            // The keeper's own settings, so that its Deployment keeps them
            // once the record holds it.
            if !inputs.registry_endpoints.is_empty() {
                tenir.insert(
                    "registryEndpoints".into(),
                    text(&inputs.registry_endpoints.join(",")),
                );
            }
            // A charter that names its Secrets under `registry` has the
            // keeper read with them already.
            let named = matches!(charter.registry(), Some(RegistryUse::Named(_)));
            if inputs.registry_read && !named {
                tenir.insert("registryRead".into(), text("required"));
            }
            tenir
        } else {
            BTreeMap::new()
        };
        wanted.push((
            name.as_str(),
            "Ops set the keeper up to carry it.",
            parameters,
        ));
    }

    // Settings are compared only where agents are or were: a task-only
    // platform plans what it always did.
    let compare = agents || platform.is_some_and(had_agents);
    let mut components = Vec::new();
    let mut declined_before = BTreeMap::new();
    for (pack_name, reason, mut parameters) in wanted {
        // The door in front of models follows the cluster's issuer as the
        // agents' door does, and Tenir's Prometheus the KEDA of the cluster. No
        // platform without models has either.
        let compare = compare || matches!(pack_name, MODEL_DOOR | PROMETHEUS);
        let Some(pack) = packs.get(pack_name) else {
            continue;
        };
        let name = Name::new(component_name(pack_name)).expect("a valid name");
        let existing = platform.and_then(|p| p.component(name.as_str()));
        // And Argo CD whether the charter allows services.
        let compare = compare
            || parameters.contains_key(ARGO_CD_SERVICES)
            || existing.is_some_and(|c| c.parameters.contains_key(ARGO_CD_SERVICES));
        let version = pack.pin.version().to_owned();
        let pin = pin_of(charter, pack_name, inputs);
        let (phase, steps): (Phase, Vec<&tenir_packs::model::Step>) = match existing {
            None => {
                if compare
                    && let Some(words) = declined_install_words(record, cluster, name.as_str())
                {
                    declined_before.insert(name.to_string(), words);
                }
                // A new install's Job may be tried again. An upgrade drops
                // this: the Job then runs at its last step alone, on what has
                // moved already.
                if pack.parameters.iter().any(|p| p.name == TRY_AGAIN) {
                    parameters.insert(TRY_AGAIN.to_owned(), Parameter::Flag(true));
                }
                (Phase::Install, pack.steps.install.iter().collect())
            }
            Some(found) if found.version == version && found.change.is_none() => {
                if compare
                    && let Some(change) = settings_of(
                        record,
                        packs,
                        pack,
                        found,
                        reason,
                        &parameters,
                        Workloads { tasks, agents },
                    )
                {
                    settings.push(change);
                }
                continue;
            }
            Some(found) if found.change.is_some() => continue,
            // The release that plans an upgrade is the one it moves to, so the
            // steps that the release moved from renders are not its own.
            Some(found) => {
                // A settings change that ops declined leaves the plan once the
                // component is no longer at this release's version, and its
                // upgrade then brings those values: it says so.
                if compare
                    && let Some(change) = settings_of(
                        record,
                        packs,
                        pack,
                        found,
                        reason,
                        &parameters,
                        Workloads { tasks, agents },
                    )
                    && let Some(id) = crate::execute::declined_as(record, cluster, &change.stem())
                {
                    declined_before.insert(
                        name.to_string(),
                        declined_words(&change, &format!("changelog/{cluster}/{id}.yaml")),
                    );
                }
                // What ops set themselves, a parameter that nothing fills,
                // moves with the component.
                for parameter in pack.parameters.iter().filter(|p| p.from.is_none()) {
                    if let Some(value) = found.parameters.get(&parameter.name) {
                        parameters
                            .entry(parameter.name.clone())
                            .or_insert_with(|| value.clone());
                    }
                }
                for name in MADE_ONCE {
                    if !pack.parameters.iter().any(|p| p.name == name) {
                        continue;
                    }
                    match found.parameters.get(name) {
                        Some(value) => parameters.insert(name.to_owned(), value.clone()),
                        None => parameters.remove(name),
                    };
                }
                (
                    Phase::Upgrade,
                    pack.upgrade_steps(&found.version)
                        .into_iter()
                        .filter(|s| !s.by_current)
                        .collect(),
                )
            }
        };
        if let Some(pin) = pin
            && pin.version != version
        {
            // A pin of what models run on holds all of it, and the plan has
            // said so in one sentence.
            if is_for_models(pack_name) {
                continue;
            }
            let until = pin
                .until
                .as_ref()
                .map(|u| format!(" until {}", u.as_str()))
                .unwrap_or_default();
            let why = pin
                .reason
                .as_ref()
                .map(|r| format!(": {r}"))
                .unwrap_or_default();
            blocked.push(match existing {
                Some(found) => format!(
                    "{name} stays at {} by the charter's pin at {}{until}{why}; this release carries {version}",
                    found.version, pin.version
                ),
                None => format!(
                    "{name} is not installed: the charter pins it at {}{until}{why}, and this release carries {version}",
                    pin.version
                ),
            });
            continue;
        }
        components.push(Planned {
            component: Component {
                name,
                pack: pack.name.clone(),
                version,
                parameters,
                reason: reason.to_owned(),
                workloads: record.workloads.keys().cloned().collect(),
                pin: pin.map(|p| tenir_record::platform::PinNote {
                    version: p.version.clone(),
                    until: p.until.clone(),
                }),
                change: None,
            },
            phase,
            steps: steps
                .iter()
                .map(|s| PlannedStep {
                    id: s.id.to_string(),
                    class: s.class,
                    undo: s.undo,
                })
                .collect(),
        });
    }
    order(&mut components, packs);
    components.retain(|c| part.holds(c.component.pack.as_str()));
    // What no workload needs any more comes out, after what is installed.
    components.extend(leaving);
    settings.retain(|s: &Settings| part.holds(s.component.pack.as_str()));
    let copies = charter
        .registry()
        .and_then(|registry| registry.mirror())
        .map(|registry| {
            let mut target = platform
                .cloned()
                .unwrap_or_else(|| empty_platform(cluster, packs));
            target.components = components.iter().map(|c| c.component.clone()).collect();
            mirror::copies(packs, &target, registry)
        })
        .unwrap_or_default();
    // Settings come before what is installed on them, and grants come last:
    // the worker pool's change first, then Agent
    // Substrate's, then the install that needs them, so that ops who decline
    // the pool's change have granted nothing yet. The pool's change that
    // takes its drain hook off waits for the plan's removals instead: the
    // router drops the door, then the door goes, then the pool loses its
    // hook.
    settings.sort_by_key(|s: &Settings| {
        (
            s.after_removals,
            s.component.pack.as_str() != tenir_packs::index::WORKER_POOL,
            packs
                .get(s.component.pack.as_str())
                .map_or(0, |p| p.pin.needs.len()),
        )
    });
    let mut summary = settings
        .iter()
        .flat_map(|s| settings_words(s, !placed_agents.is_empty()))
        .collect::<Vec<_>>();
    summary.extend(self::summary(&components, packs, &size));
    Plan {
        copies,
        components,
        settings,
        summary,
        blocked,
        declined_before,
        held,
        no_model: models.no_model,
    }
}

/// The parameter of the pack `argo-cd` that brings the project and the
/// application of services.
const ARGO_CD_SERVICES: &str = "services";

/// Argo CD's parameters. It has the application of services from when the
/// charter allows them, and keeps it while one is placed: without it, nothing
/// would take the last one off the cluster.
fn argo_cd(
    charter: &Charter,
    platform: Option<&tenir_record::Platform>,
    inputs: &Inputs,
) -> BTreeMap<String, Parameter> {
    let mut parameters = BTreeMap::from([(
        "recordRepository".to_owned(),
        Parameter::Text(inputs.record_repository.clone()),
    )]);
    if needs::applies_services(charter) || platform.is_some_and(|p| !p.services.is_empty()) {
        parameters.insert(ARGO_CD_SERVICES.to_owned(), Parameter::Flag(true));
    }
    parameters
}

/// What the plan does with the door's issuer.
enum DoorIssuer {
    /// The door's parameters.
    Set(BTreeMap<String, Parameter>),
    /// A door in place keeps the parameters it has, and why, when that is
    /// for more than a read that failed: the next read may work.
    Kept(BTreeMap<String, Parameter>, Option<String>),
    /// No door is installed, and why.
    Held(String),
}

/// The namespace Agent Substrate runs in: its component's, or its pack's
/// default.
fn substrate_namespace(packs: &Index, platform: Option<&tenir_record::Platform>) -> String {
    let set = platform
        .and_then(|p| {
            p.components
                .iter()
                .find(|c| c.pack.as_str() == "agent-substrate")
        })
        .and_then(|c| match c.parameters.get("namespace") {
            Some(Parameter::Text(namespace)) if !namespace.is_empty() => Some(namespace.clone()),
            _ => None,
        });
    set.or_else(|| {
        packs
            .get("agent-substrate")?
            .parameters
            .iter()
            .find(|p| p.name == "namespace")?
            .default
            .clone()
    })
    .unwrap_or_else(|| "ate-system".to_owned())
}

/// The parameters of `pack`, the agents' door or the one in front of models,
/// for the issuer `issuer` of the cluster's service account tokens, when
/// `found` is that door in `platform.yaml`, if any, and `actor` Agent
/// Substrate's own issuer of actor tokens, where the door takes those too:
/// the issuer the API server names when it is not the pack's default, and
/// nothing when it is, so that a cluster with Kubernetes' own issuer gets the
/// door it always did.
///
/// The issuer is not taken when it cannot be read, or when it is that of
/// actor tokens, since the door tells a pod from an actor by its token's
/// issuer: a door in place keeps the value it has,
/// and a new one is not installed, with why. The key relay serves no key
/// while the API server names another issuer than the door's, so a door
/// installed on a guess would refuse every pod's token.
fn door_parameters(
    packs: &Index,
    pack: &str,
    found: Option<&Component>,
    issuer: &Issuer,
    actor: Option<&str>,
) -> DoorIssuer {
    let default = packs
        .get(pack)
        .and_then(|pack| pack.parameters.iter().find(|p| p.name == DOOR_ISSUER))
        .and_then(|p| p.default.clone())
        .unwrap_or_else(|| tenir_packs::render::door::DEFAULT_ISSUER.to_owned());
    let (refused, said) = match issuer {
        Issuer::Read(read) if *read == default => return DoorIssuer::Set(BTreeMap::new()),
        Issuer::Read(read) if Some(read.as_str()) == actor => (
            format!(
                "the cluster's API server names {read} as the issuer of service account tokens, which is Agent Substrate's own issuer of actor tokens, and the door tells a pod from an actor by the issuer of its token: Tenir does not give the door that issuer"
            ),
            true,
        ),
        Issuer::Read(read) => {
            return DoorIssuer::Set(BTreeMap::from([(
                DOOR_ISSUER.to_owned(),
                Parameter::Text(read.clone()),
            )]));
        }
        Issuer::Unread(why) => (
            format!(
                "the keeper could not read which issuer the cluster's API server names for service account tokens ({why}), and {} trusts the pod tokens of one issuer alone, so Tenir does not install it on a guess. The keeper reads it again at each tick",
                the_door(pack)
            ),
            false,
        ),
    };
    match found {
        Some(door) => DoorIssuer::Kept(
            door.parameters
                .get(DOOR_ISSUER)
                .map(|value| (DOOR_ISSUER.to_owned(), value.clone()))
                .into_iter()
                .collect(),
            said.then_some(refused),
        ),
        None => DoorIssuer::Held(refused),
    }
}

/// Which door `pack` is, in words.
fn the_door(pack: &str) -> &'static str {
    match pack {
        MODEL_DOOR => "the door in front of models",
        _ => "the door",
    }
}

/// Whether the plan of `cluster` may want the door: the record has an
/// agent, accepted, declared or placed, or the platform has the door. The
/// keeper reads the cluster's issuer only then, so that a platform of tasks
/// alone does what it always did.
pub fn may_want_door(record: &Snapshot, cluster: &Name) -> bool {
    record
        .platforms
        .get(cluster)
        .is_some_and(|p| !p.agents.is_empty() || p.component("door").is_some())
        || record
            .workloads
            .values()
            .any(|dir| dir.workload.workload_type == WorkloadType::Agent)
}

/// The words for ops of the door's issuer in `planned`, the door's install
/// or upgrade, when `before` is the door as `platform.yaml` holds it: the
/// issuer it trusts, when it is not Kubernetes' own, and the one it
/// trusted before, when an upgrade changes it.
pub fn issuer_words(planned: &Planned, before: Option<&Component>) -> Option<String> {
    let models = planned.component.pack.as_str() == MODEL_DOOR;
    if !(models || planned.component.pack.as_str() == DOOR) || planned.phase == Phase::Remove {
        return None;
    }
    let to = planned.component.parameters.get(DOOR_ISSUER);
    let from = before.and_then(|c| c.parameters.get(DOOR_ISSUER));
    let named = |value: Option<&Parameter>| match value {
        Some(Parameter::Text(issuer)) => issuer.clone(),
        _ => format!(
            "{}, Kubernetes' own",
            tenir_packs::render::door::DEFAULT_ISSUER
        ),
    };
    match planned.phase {
        Phase::Install if models => to.map(|_| {
            format!(
                "The door in front of models trusts the pod tokens of the issuer {}, which the cluster's API server names in its discovery document for service account tokens, instead of Kubernetes' own default: a pod with a token of that issuer and an account a model lists may call that model.",
                named(to)
            )
        }),
        Phase::Install => to.map(|_| {
            format!(
                "The door trusts the pod tokens of the issuer {}, which the cluster's API server names in its discovery document for service account tokens, instead of Kubernetes' own default: a pod with a token of that issuer and an account an agent lists may call that agent.",
                named(to)
            )
        }),
        _ if to == from => None,
        _ if models => Some(format!(
            "The door in front of models trusts the pod tokens of the issuer {}, which the cluster's API server names now, instead of {}: this upgrade changes who may reach the models, as a settings change of its issuer would. Until it merges, the door's key relay serves no key, so no caller reaches a model.",
            named(to),
            named(from)
        )),
        _ => Some(format!(
            "The door trusts the pod tokens of the issuer {}, which the cluster's API server names now, instead of {}: this upgrade changes who may reach the door, as a settings change of its issuer would. Until it merges, the door's key relay serves no key, so no caller with a pod's token reaches an agent, while actors' tokens still verify.",
            named(to),
            named(from)
        )),
    }
}

/// The settings change the workloads ask of `component`, as if no change
/// were under way on it: what a paused settings change brings once the runs
/// in flight have ended.
pub fn settings_for(
    record: &Snapshot,
    cluster: &Name,
    packs: &Index,
    inputs: &Inputs,
    component: &str,
) -> Option<Settings> {
    let mut record = record.clone();
    let platform = record.platforms.get_mut(cluster)?;
    for c in &mut platform.components {
        if c.name.as_str() == component {
            c.change = None;
        }
    }
    plan(&record, cluster, packs, inputs)
        .settings
        .into_iter()
        .find(|s| s.component.name.as_str() == component)
}

/// The parameters a settings change compares, by pack: those the workload
/// types decide. Nothing else changes at the same version, as on `main`.
/// Without an agent, the pool's size is left as it is, as on `main`: a
/// record of tasks alone on a platform that still carries an agent's
/// settings only takes those settings off, and does not resize its pool for
/// each task it gains.
fn compared(pack: &str, agents: bool) -> &'static [&'static str] {
    match pack {
        "worker-pool" if !agents => &["preStopSeconds"],
        "agent-substrate" => &[
            "routerIdentities",
            "globalOwners",
            "globalViewers",
            "agentTeams",
        ],
        "worker-pool" => &["preStopSeconds", "size", "workerCpu", "workerMemory"],
        "door" | "model-door" => &[DOOR_ISSUER],
        PROMETHEUS => &[KEDA_NAMESPACE],
        ARGO_CD => &[ARGO_CD_SERVICES],
        _ => &[],
    }
}

/// A parameter's value, absent when it is empty, as the templates take it.
fn filled(value: Option<&Parameter>) -> Option<&Parameter> {
    value.filter(|v| !matches!(v, Parameter::Text(t) if t.is_empty()))
}

/// Whether `platform.yaml` carries an agent's settings: the door, the
/// door's identity on the router's list, a team's atespace, the keeper as a
/// viewer, or the workers' drain hook.
fn had_agents(platform: &tenir_record::Platform) -> bool {
    platform.components.iter().any(|c| {
        let has = |name: &str| filled(c.parameters.get(name)).is_some();
        match c.pack.as_str() {
            "door" => true,
            "agent-substrate" => {
                has("agentTeams")
                    || has("globalViewers")
                    || matches!(
                        c.parameters.get("routerIdentities"),
                        Some(Parameter::Text(t)) if t.split(',').any(|i| i.trim() == DOOR_IDENTITY)
                    )
            }
            "worker-pool" => has("preStopSeconds"),
            _ => false,
        }
    })
}

/// Which workload types the record has accepted.
#[derive(Debug, Clone, Copy)]
struct Workloads {
    tasks: bool,
    agents: bool,
}

/// A number from a parameter, written as a number or as text.
fn count(value: Option<&Parameter>) -> Option<i64> {
    match value? {
        Parameter::Number(n) => Some(*n),
        Parameter::Text(t) => t.trim().parse().ok(),
        _ => None,
    }
}

/// Whether a change of the worker pool's settings restarts or removes
/// workers. Agent Substrate v1.0.1's atecontroller copies the WorkerPool's
/// `template.resources` into the pod template of its Deployment
/// (`cmd/atecontroller/internal/controllers/workerpool_apply.go`), so a new
/// worker size rolls every worker; the drain hook's Job patches that pod
/// template, so a new hook rolls them too; a smaller `size` lowers the
/// Deployment's replicas, and Kubernetes ends the workers it picks. A
/// larger pool only adds workers, and a hook taken out of the record stays
/// on the Deployment, so neither restarts any.
fn restarts(changes: &[Setting]) -> bool {
    changes.iter().any(|c| match c.parameter.as_str() {
        "preStopSeconds" => c.to.is_some(),
        "workerCpu" | "workerMemory" => true,
        "size" => match (count(c.from.as_ref()), count(c.to.as_ref())) {
            (Some(from), Some(to)) => to < from,
            _ => true,
        },
        _ => false,
    })
}

/// The settings change of `found`, installed at this release's version,
/// towards `wanted`: nothing when the compared parameters are the same.
fn settings_of(
    record: &Snapshot,
    packs: &Index,
    pack: &Pack,
    found: &Component,
    reason: &str,
    wanted: &BTreeMap<String, Parameter>,
    workloads: Workloads,
) -> Option<Settings> {
    let changes: Vec<Setting> = compared(pack.name.as_str(), workloads.agents)
        .iter()
        .filter_map(|name| {
            let (from, to) = (
                filled(found.parameters.get(*name)),
                filled(wanted.get(*name)),
            );
            let declared = pack.parameters.iter().find(|p| p.name == *name)?;
            let change = declared.change?;
            (from != to).then(|| Setting {
                parameter: (*name).to_owned(),
                from: from.cloned(),
                to: to.cloned(),
                class: change.class,
                undo: change.undo,
            })
        })
        .collect();
    if changes.is_empty() {
        return None;
    }
    let mut component = found.clone();
    for change in &changes {
        match wanted.get(&change.parameter) {
            Some(value) => component
                .parameters
                .insert(change.parameter.clone(), value.clone()),
            None => component.parameters.remove(&change.parameter),
        };
    }
    component.reason = reason.to_owned();
    component.workloads = record.workloads.keys().cloned().collect();
    // A step runs again when a template it renders uses a changed
    // parameter. Files under `upstream/` are taken as they are.
    let steps = pack
        .steps
        .install
        .iter()
        .filter_map(|step| {
            let (undo, class) = changes
                .iter()
                .filter(|c| {
                    step.renders.iter().any(|entry| {
                        !entry.starts_with("upstream/")
                            && (packs
                                .file(pack.name.as_str(), &format!("templates/{entry}"))
                                .is_some_and(|text| uses(text, &c.parameter))
                                || tenir_packs::render::renders_from(
                                    pack.name.as_str(),
                                    entry,
                                    &c.parameter,
                                ))
                    })
                })
                .map(|c| (c.undo, c.class))
                .max()?;
            Some(PlannedStep {
                id: step.id.to_string(),
                class,
                undo,
            })
        })
        .collect();
    let pool = pack.name.as_str() == tenir_packs::index::WORKER_POOL;
    let restarts = pool && restarts(&changes);
    let after_removals = pool
        && changes
            .iter()
            .any(|c| c.parameter == "preStopSeconds" && c.to.is_none());
    Some(Settings {
        component,
        changes,
        steps,
        restarts,
        pauses: restarts && workloads.tasks,
        after_removals,
    })
}

/// Whether a template reads `params.<name>`, and not a longer name.
fn uses(template: &str, name: &str) -> bool {
    let needle = format!("params.{name}");
    template.match_indices(&needle).any(|(at, _)| {
        !template[at + needle.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// A comma-separated list as a set of its entries.
fn entries(value: Option<&Parameter>) -> BTreeSet<String> {
    match value {
        Some(Parameter::Text(t)) => t
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => BTreeSet::new(),
    }
}

/// Who an identity on the router's list is, in words.
fn identity(id: &str) -> String {
    match id {
        DOOR_IDENTITY => "the door".to_owned(),
        id if id.ends_with("/sa/ax-server") => "AX's server".to_owned(),
        id if id.ends_with("/sa/tenir-keeper") => "the keeper".to_owned(),
        other => other.to_owned(),
    }
}

/// A parameter's value as text, empty when absent.
fn plain(value: Option<&Parameter>) -> String {
    value
        .map(|p| match p {
            Parameter::Text(t) => t.clone(),
            Parameter::Number(n) => n.to_string(),
            other => format!("{other:?}"),
        })
        .unwrap_or_default()
}

/// A settings change in words for ops: what changes, what runs again, and
/// what it lets whom do. `agents` when the platform has a placed agent: only
/// then do the words say that the change waits for the session drivers.
pub(crate) fn settings_words(settings: &Settings, agents: bool) -> Vec<String> {
    let component = &settings.component;
    let names: Vec<&str> = settings
        .changes
        .iter()
        .map(|c| c.parameter.as_str())
        .collect();
    let steps: Vec<&str> = settings.steps.iter().map(|s| s.id.as_str()).collect();
    let mut lines = vec![format!(
        "Change the settings of {} {}: {}. {}",
        component.name,
        component.version,
        names.join(", "),
        if steps.is_empty() {
            "No step runs again.".to_owned()
        } else if steps.len() == 1 {
            format!("Its {} step runs again.", steps[0])
        } else {
            format!("Its {} steps run again.", steps.join(" and "))
        }
    )];
    // The installer's Job is the whole deploy of Agent Substrate.
    if component.pack.as_str() == "agent-substrate" && steps.contains(&"install") {
        lines.push(format!(
            "Its install step is the installer's whole deploy of Agent Substrate, run again as cluster-admin with the new settings. Tenir does not wait for it: look at the Job agent-substrate-install in tenir-install once Argo CD has applied the change.{}",
            if component.parameters.get(TRY_AGAIN) == Some(&Parameter::Flag(true)) {
                " A run that fails is tried again twice."
            } else {
                " This platform was installed without tryAgain, so a run that fails is not tried again, and the keeper's next change does not wait for it."
            }
        ));
    }
    let mut pool = false;
    for change in &settings.changes {
        let (from, to) = (entries(change.from.as_ref()), entries(change.to.as_ref()));
        let added = to.difference(&from);
        let gone = from.difference(&to);
        match change.parameter.as_str() {
            "routerIdentities" => {
                for id in added {
                    lines.push(match identity(id).as_str() {
                        "the door" => "Its router lets the door reach every actor. The router admits the door before the door is installed: the door's install comes next, and nothing else of the plan opens before it. If ops decline the door's install, the door's identity stays on the router's list with no door behind it, and whoever can create the account door in tenir-door could reach every actor, until the agents retire or ops take this change back.".into(),
                        "AX's server" => {
                            "Its router lets AX's server run commands in tasks that have debug on. AX's install, if the plan has it, comes next.".into()
                        }
                        who => format!("Its router admits {who}."),
                    });
                }
                for id in gone {
                    lines.push(match identity(id).as_str() {
                        "the door" => "Its router no longer lets the door reach any actor. The door's removal comes after this change, so that no identity on the router's list is left without its component.".into(),
                        who => format!("Its router no longer admits {who}."),
                    });
                }
            }
            "globalOwners" => {
                for owner in added {
                    let who = match owner.as_str() {
                        "system:serviceaccount:ax-system:ax-server" => "AX's server".to_owned(),
                        other => other.to_owned(),
                    };
                    lines.push(format!(
                        "{who} becomes a global owner of Agent Substrate: it creates atespaces and may change every access policy."
                    ));
                }
                for owner in gone {
                    lines.push(format!(
                        "{owner} is no longer a global owner of Agent Substrate."
                    ));
                }
            }
            "globalViewers" => {
                for viewer in added {
                    lines.push(format!(
                        "The keeper's account, {viewer}, becomes a viewer of all of Agent Substrate: it reads every atespace, template, actor and access policy, and writes none."
                    ));
                }
                for viewer in gone {
                    lines.push(format!(
                        "{viewer} no longer reads all of Agent Substrate's state."
                    ));
                }
            }
            "agentTeams" => {
                for team in added {
                    lines.push(format!(
                        "Team {team} gets an atespace of its own, where its session driver, system:serviceaccount:tenir-runs-{team}:session-driver, is the one editor: it makes the team's templates and actors, and nobody else's."
                    ));
                }
                for team in gone {
                    lines.push(format!(
                        "The access Job no longer writes team {team}'s access policy. Team {team}'s atespace stays as it is, with its access policy, which still names its session driver's account, system:serviceaccount:tenir-runs-{team}:session-driver, as editor: Tenir deletes neither, and ops delete them if they want them gone."
                    ));
                }
            }
            "preStopSeconds" => lines.push(match &change.to {
                Some(Parameter::Text(seconds)) => format!(
                    "Each worker holds SIGTERM back {seconds} seconds when its pod ends, so that the session drivers suspend its sessions first. A Job applies the hook to atecontroller's Deployment of the pool, with a Role that may patch that Deployment alone."
                ),
                _ => format!(
                    "The pack renders no drain hook any more: its Job, ConfigMap, Role and account leave the record, and with the Role goes the right to patch the workers' Deployment. The hook that the Job applied stays on atecontroller's Deployment, on purpose: taking it off would restart every worker, and atecontroller's Deployment is not Argo CD's to prune, so no worker restarts. {} Until the pool's Deployment is made again, each worker takes that long longer to end; the hook does nothing else. When an agent returns, the Job applies it again.",
                    match &change.from {
                        Some(Parameter::Text(seconds)) =>
                            format!("It holds SIGTERM back {seconds} seconds."),
                        _ => "It holds SIGTERM back as it did.".to_owned(),
                    }
                ),
            }),
            DOOR_ISSUER => {
                let issuer = |value: Option<&Parameter>| match value {
                    Some(Parameter::Text(issuer)) => issuer.clone(),
                    _ => format!(
                        "{}, Kubernetes' own",
                        tenir_packs::render::door::DEFAULT_ISSUER
                    ),
                };
                if component.pack.as_str() == MODEL_DOOR {
                    lines.push(format!(
                        "The door in front of models trusts the pod tokens of the issuer {}, which the cluster's API server names now, instead of {}. Until this change merges, the door's key relay serves no key, since the API server names another issuer than the door's, so no caller reaches a model. Once Argo CD applies the change, the door's pods roll, each draining its requests in flight, and the door verifies the new issuer's tokens.",
                        issuer(change.to.as_ref()),
                        issuer(change.from.as_ref())
                    ));
                    continue;
                }
                lines.push(format!(
                    "The door trusts the pod tokens of the issuer {}, which the cluster's API server names now, instead of {}. Until this change merges, the door's key relay serves no key, since the API server names another issuer than the door's: the door refuses every pod's token, so no caller with a pod's token reaches an agent, while actors' tokens still verify. Once Argo CD applies the change, the door's pods roll, each draining its requests in flight, and the door verifies the new issuer's pod tokens. Agent Substrate's own API server is another matter: it keeps the issuer it wrote into its settings when it was first installed, so it goes on refusing the new issuer's tokens, the session drivers' and the access Job's among them, until its settings are written again, which Tenir does not do; until then new sessions fail.",
                    issuer(change.to.as_ref()),
                    issuer(change.from.as_ref())
                ));
            }
            KEDA_NAMESPACE => lines.push(match &change.to {
                Some(Parameter::Text(namespace)) if !namespace.is_empty() => format!(
                    "Tenir's Prometheus answers the operator of the cluster's KEDA, in namespace {namespace}, which scales the models by its numbers. Its network policy lets in that operator and the keeper, and nobody else."
                ),
                _ => "Tenir's Prometheus no longer answers the operator of the cluster's KEDA, which scales no model any more. Its network policy lets in the keeper alone.".to_owned(),
            }),
            ARGO_CD_SERVICES => lines.push(match &change.to {
                Some(_) => "Argo CD gets a project and an application of their own for services, `tenir-services`, since the charter allows services. It may create Deployments, Services, autoscalers, disruption budgets, network policies, CronJobs and ConfigMaps, only in the namespaces `tenir-services-<team>`, from `services/` in the record. Nothing runs there before a service is placed.".to_owned(),
                None => "The project and the application `tenir-services` go, since the charter no longer allows services and none is placed.".to_owned(),
            }),
            _ => pool = true,
        }
    }
    if pool {
        // A value before or after the change: the component's own where it
        // does not change.
        let size = |after: bool, name: &str| -> String {
            plain(
                settings
                    .changes
                    .iter()
                    .find(|c| c.parameter == name)
                    .and_then(|c| {
                        if after {
                            c.to.as_ref()
                        } else {
                            c.from.as_ref()
                        }
                    })
                    .or_else(|| component.parameters.get(name)),
            )
        };
        let (before, after) = (false, true);
        lines.push(format!(
            "The worker pool goes from {} workers of {} CPU and {} memory each to {} of {} CPU and {} memory.",
            size(before, "size"),
            size(before, "workerCpu"),
            size(before, "workerMemory"),
            size(after, "size"),
            size(after, "workerCpu"),
            size(after, "workerMemory"),
        ));
    }
    if settings.restarts {
        let rolls = settings.changes.iter().any(|c| {
            matches!(c.parameter.as_str(), "workerCpu" | "workerMemory")
                || (c.parameter == "preStopSeconds" && c.to.is_some())
        });
        lines.push(if rolls {
            "Every worker restarts: the change is in the workers' pod template, so atecontroller's Deployment replaces them, a tenth of them at a time, once Argo CD has applied it. A worker that ends passes SIGTERM to the runs and sessions on it.".to_owned()
        } else {
            "The pool has fewer workers: the Deployment ends the ones Kubernetes picks, once Argo CD has applied the change. A worker that ends passes SIGTERM to the runs and sessions on it.".to_owned()
        });
        lines.push(if settings.pauses {
            "So the change goes as the pool's upgrade step does for tasks: this pull request pauses every task's schedule, Tenir waits for the runs in flight to end, the next pull request brings the new settings, and the schedules go on only once every worker is the new one. If ops close that next pull request, or the change fails, the pause is lifted again or said in the status, never left without a word.".to_owned()
        } else {
            "The record has no task, so no run is cut and no schedule pauses.".to_owned()
        });
        // A platform with tasks alone says what it said before agents.
        if agents {
            lines.push("While a team has a placed agent, the change waits until every such team's session driver leads, since a driver saves the sessions on a worker that ends: nothing of it opens, pauses or merges before then, and a pull request of it that is open meanwhile stays open, with its merge held, unless main moves past it, when Tenir closes it and opens it again from main, without the approval given to it. Once its schedules are paused, a driver that does not lead again within an hour fails its pause step, whose undo lifts the pause, and a decision asks ops whether to try again.".to_owned());
        }
        let hooked = settings
            .changes
            .iter()
            .find(|c| c.parameter == "preStopSeconds")
            .map_or_else(
                || filled(component.parameters.get("preStopSeconds")).is_some(),
                |c| c.from.is_some(),
            );
        lines.push(if hooked {
            "Sessions are not paused: each worker holds SIGTERM back while its team's session driver suspends the sessions on it, and the next request resumes each on another worker.".to_owned()
        } else {
            "No session runs on the workers yet: the door is installed after this change, so no session is cut.".to_owned()
        });
    }
    lines
}

/// The words for ops of an upgrade that brings the values of `change`,
/// which ops declined in the settings change whose entry is `file`.
fn declined_words(change: &Settings, file: &str) -> String {
    let values: Vec<String> = change
        .changes
        .iter()
        .map(|c| {
            let from = plain(c.from.as_ref());
            let to = plain(c.to.as_ref());
            format!(
                "`{}` {} to {}",
                c.parameter,
                if from.is_empty() { "(none)" } else { &from },
                if to.is_empty() { "(none)" } else { &to }
            )
        })
        .collect();
    format!(
        "Ops declined these values of {name} before, and the record holds that decline, in {file}: {}. This upgrade brings them all the same: the decline held the plan only while {name} stayed at the version it was declined at.",
        values.join("; "),
        name = change.component.name
    )
}

/// The words for ops of an install of `component` when the record holds a
/// declined settings change of it: the decline's entry does not keep its
/// values, so the install is not compared with them, and says so.
fn declined_install_words(record: &Snapshot, cluster: &Name, component: &str) -> Option<String> {
    let prefix = format!("{SETTINGS}{component}-");
    let files: Vec<String> = record
        .changelog
        .iter()
        .filter(|((c, id), entry)| {
            c == cluster
                && id.as_str().starts_with(&prefix)
                && entry.outcome == Some(tenir_record::changelog::Outcome::Declined)
        })
        .map(|((_, id), _)| format!("changelog/{cluster}/{id}.yaml"))
        .collect();
    (!files.is_empty()).then(|| {
        format!(
            "Ops declined a settings change of {component} before, and the record holds that decline, in {}. This install brings the parameters the workloads ask now, and Tenir does not compare them with the declined ones.",
            files.join(", ")
        )
    })
}

/// Why the plan waits on a declined settings change, and what waits: one
/// sentence for the status, from the values the change would bring.
pub(crate) fn held_words(settings: &Settings, waiting: &[Planned]) -> String {
    let mut why = Vec::new();
    for change in &settings.changes {
        let (from, to) = (entries(change.from.as_ref()), entries(change.to.as_ref()));
        match change.parameter.as_str() {
            "routerIdentities" => {
                for id in to.difference(&from) {
                    why.push(format!("the router would not admit {}", identity(id)));
                }
                for id in from.difference(&to) {
                    why.push(format!("{} would stay on the router's list", identity(id)));
                }
            }
            "globalOwners" if !to.is_empty() => {
                why.push("AX's server would own nothing of Agent Substrate".into());
            }
            "globalViewers" if !to.is_empty() => {
                why.push("the keeper could not read Agent Substrate's state".into());
            }
            "agentTeams" => {
                for team in to.difference(&from) {
                    why.push(format!(
                        "team {team} would have no atespace for its session driver"
                    ));
                }
                for team in from.difference(&to) {
                    why.push(format!(
                        "team {team}'s access policy would still be written"
                    ));
                }
            }
            "preStopSeconds" if change.to.is_some() => why
                .push("the workers would end without holding SIGTERM back for the sessions".into()),
            "preStopSeconds" => why.push("the drain hook's Job and Role would stay".into()),
            "size" | "workerCpu" | "workerMemory" => {
                why.push("the pool would not have the room the workloads need".into());
            }
            _ => {}
        }
    }
    why.dedup();
    let changes: Vec<String> = waiting
        .iter()
        .map(|p| {
            let verb = match p.phase {
                Phase::Install => "install",
                Phase::Upgrade => "move to",
                Phase::Remove => "removal",
            };
            match p.phase {
                Phase::Upgrade => format!("{}'s {verb} {}", p.component.name, p.component.version),
                _ => format!("{}'s {verb}", p.component.name),
            }
        })
        .collect();
    let what = if changes.is_empty() {
        "Every change of the plan waits on it".to_owned()
    } else {
        format!(
            "{} {} on it, with every other change of the plan",
            changes.join(", "),
            if changes.len() == 1 { "waits" } else { "wait" }
        )
    };
    if why.is_empty() {
        format!("{what}.")
    } else {
        format!("{what}: without it, {}.", why.join("; "))
    }
}

/// The teams with an accepted agent, by name: a workload of the type agent
/// that is more than declared.
fn agent_teams(record: &Snapshot) -> BTreeSet<String> {
    record
        .workloads
        .iter()
        .filter(|(_, dir)| {
            dir.workload.workload_type == WorkloadType::Agent
                && dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared
        })
        .map(|(workload, _)| workload.team.to_string())
        .collect()
}

/// The larger of a placed agent's allocation and its file's, field by
/// field: the pool is planned for the sessions the placed file allows and
/// for those a new version would bring. Taken field by
/// field, it can plan more room than either version needs, such as the
/// one's sessions at the other's CPU, and never less.
fn larger(placed: &WorkloadAllocation, file: Option<&WorkloadAllocation>) -> WorkloadAllocation {
    let Some(file) = file else {
        return placed.clone();
    };
    let pick = |a: &tenir_record::values::Quantity, b: &tenir_record::values::Quantity| {
        if b.millis() > a.millis() {
            b.clone()
        } else {
            a.clone()
        }
    };
    WorkloadAllocation {
        cpu: pick(&placed.cpu, &file.cpu),
        memory: pick(&placed.memory, &file.memory),
        at_once: placed.at_once.max(file.at_once),
    }
}

/// Agent Substrate's settings change that takes the door off its router's
/// list, on a platform that no workload needs any more: its other settings
/// stay as they are, since Agent Substrate's removal follows. Nothing when
/// the router's list does not hold the door, or when Agent Substrate is
/// under change or at another version than this release's.
fn door_leaves_the_router(
    record: &Snapshot,
    packs: &Index,
    platform: &tenir_record::Platform,
) -> Option<Settings> {
    let found = platform
        .component("agent-substrate")
        .filter(|c| c.change.is_none())?;
    let pack = packs.get(found.pack.as_str())?;
    if found.version != pack.pin.version() {
        return None;
    }
    let listed = entries(found.parameters.get("routerIdentities"));
    if !listed.contains(DOOR_IDENTITY) {
        return None;
    }
    let mut wanted = found.parameters.clone();
    wanted.insert(
        "routerIdentities".into(),
        Parameter::Text(
            listed
                .iter()
                .filter(|i| i.as_str() != DOOR_IDENTITY)
                .cloned()
                .collect::<Vec<_>>()
                .join(","),
        ),
    );
    settings_of(
        record,
        packs,
        pack,
        found,
        "No workload needs the door any more: the router drops it before the door's removal.",
        &wanted,
        Workloads {
            tasks: false,
            agents: false,
        },
    )
}

/// Why the door's removal cannot have the router drop the door now: Agent
/// Substrate has a change under way, which comes first, or its router's
/// list in the record holds the door and it is at another version than
/// this release's. This release renders Agent Substrate's files only at the
/// version it pins, and keeps another version's byte for byte, so it cannot
/// change that version's settings (`tenir_packs::render`'s `waiting`).
/// Nothing on a platform without the door, and nothing when the settings
/// change that drops the door can be planned or has merged.
pub fn router_keeps_the_door(
    record: &Snapshot,
    cluster: &Name,
    packs: &Index,
    inputs: &Inputs,
) -> Option<String> {
    let charter = record.charters.get(cluster)?;
    let platform = record.platforms.get(cluster)?;
    platform.component("door")?;
    let found = platform.component("agent-substrate")?;
    let pack = packs.get(found.pack.as_str())?;
    if let Some(change) = &found.change {
        let what = match change.phase {
            Phase::Install => "install".to_owned(),
            Phase::Remove => "removal".to_owned(),
            Phase::Upgrade => match change.target.as_deref() {
                Some(to) if to != found.version => format!("upgrade to {to}"),
                _ => "settings change".to_owned(),
            },
        };
        return Some(format!(
            "{}'s {what} is under way, at its {} step, and comes first; the router's hour does not run until a settings change has taken the door off the router's list",
            found.name, change.step
        ));
    }
    if found.version == pack.pin.version()
        || !entries(found.parameters.get("routerIdentities")).contains(DOOR_IDENTITY)
    {
        return None;
    }
    let pinned = pin_of(charter, pack.name.as_str(), inputs)
        .map(|pin| {
            let until = pin
                .until
                .as_ref()
                .map(|u| format!(" until {}", u.as_str()))
                .unwrap_or_default();
            format!(
                ", where the charter's pin at {}{until} holds it",
                pin.version
            )
        })
        .unwrap_or_default();
    Some(format!(
        "{} is at {}{pinned}, and this release changes its settings only at {}, so the router's list in the record keeps the door; nothing of the door goes while the router lists it, and the router's hour does not run",
        found.name,
        found.version,
        pack.pin.version()
    ))
}

/// The Kubernetes principal of a SPIFFE identity of a service account, as
/// Agent Substrate's access policies name it: `spiffe://<domain>/ns/<namespace>/sa/<account>`
/// is `system:serviceaccount:<namespace>:<account>`.
fn principal_of(spiffe: &str) -> Option<String> {
    let path = spiffe.strip_prefix("spiffe://")?.split_once('/')?.1;
    let rest = path.strip_prefix("ns/")?;
    let (namespace, account) = rest.split_once("/sa/")?;
    (!namespace.is_empty() && !account.is_empty() && !account.contains('/'))
        .then(|| format!("system:serviceaccount:{namespace}:{account}"))
}

/// The charter's pin of a pack's component that holds today.
fn pin_of<'c>(charter: &'c Charter, pack: &str, inputs: &Inputs) -> Option<&'c Pin> {
    charter.pins.iter().find(|p| {
        p.component.as_str() == pack
            && inputs
                .today
                .as_deref()
                .is_none_or(|today| p.until.as_ref().is_none_or(|until| until.as_str() >= today))
    })
}

/// The components that move with `pack` at its step that rolls pools, each as
/// this release plans it. Agent Substrate's workers may not be newer than its
/// node agent, nor its API server newer than a worker, so they move between
/// the two, in Agent Substrate's own upgrade. An error when the charter pins
/// one of them where it is.
pub fn rolling_with(
    record: &Snapshot,
    cluster: &Name,
    packs: &Index,
    inputs: &Inputs,
    pack: &str,
) -> Result<Vec<Component>, String> {
    let (Some(charter), Some(platform)) =
        (record.charters.get(cluster), record.platforms.get(cluster))
    else {
        return Ok(Vec::new());
    };
    let planned = plan(record, cluster, packs, inputs).components;
    let mut rolling = Vec::new();
    for found in platform.components.iter().filter(|c| c.change.is_none()) {
        let Some(its) = packs.get(found.pack.as_str()) else {
            continue;
        };
        let version = its.pin.version();
        if its.rolls_with.as_deref() != Some(pack) || found.version == version {
            continue;
        }
        if let Some(pin) = pin_of(charter, its.name.as_str(), inputs)
            && pin.version != version
        {
            return Err(format!(
                "{} moves with {pack}, and the charter pins it at {}",
                found.name, pin.version
            ));
        }
        let planned = planned
            .iter()
            .find(|p| p.component.name == found.name && p.phase == Phase::Upgrade);
        rolling.push(match planned {
            Some(planned) => planned.component.clone(),
            // No workload needs it any more: it moves as it is.
            None => Component {
                version: version.to_owned(),
                ..found.clone()
            },
        });
    }
    Ok(rolling)
}

/// What no workload needs any more, as `needs` says: AX goes with the last
/// task, the door with the last agent, and Agent Substrate and the worker
/// pool with the last workload of either, in the order of
/// [`needs::REMOVED`]. What models run on goes with the last model, each once
/// nothing on the cluster needs it: `blocked` gains what one waits for. Argo
/// CD stays: it applies the record. A pack that no type needs by `table` is
/// left as it is.
fn removals(
    table: fn(WorkloadType) -> &'static [&'static str],
    record: &Snapshot,
    cluster: &Name,
    packs: &Index,
    needs: &Needs,
    inputs: &Inputs,
    blocked: &mut Vec<String>,
) -> Vec<Planned> {
    let Some(platform) = record.platforms.get(cluster) else {
        return Vec::new();
    };
    let mut components = Vec::new();
    for pack in needs::REMOVED {
        if needs.contains(pack) {
            continue;
        }
        let Some(found) = platform
            .component(component_name(pack))
            .filter(|c| c.change.is_none())
        else {
            continue;
        };
        let Some(pack) = packs.get(found.pack.as_str()) else {
            continue;
        };
        if pack.steps.remove.is_empty() {
            continue;
        }
        if is_for_models(pack.name.as_str()) {
            if !table(WorkloadType::Model).contains(&pack.name.as_str()) {
                continue;
            }
            if let Some(why) = for_models::stays(pack.name.as_str(), platform, inputs) {
                blocked.extend(why);
                continue;
            }
        }
        let mut component = found.clone();
        component.reason = "No workload needs it any more.".into();
        component.workloads = Vec::new();
        components.push(Planned {
            component,
            phase: Phase::Remove,
            steps: pack
                .steps
                .remove
                .iter()
                .map(|s| PlannedStep {
                    id: s.id.to_string(),
                    class: s.class,
                    undo: s.undo,
                })
                .collect(),
        });
    }
    components
}

/// The component's name in `platform.yaml`: the worker pool is Tenir's.
fn component_name(pack: &str) -> &str {
    match pack {
        "worker-pool" => "tenir-workers",
        other => other,
    }
}

/// Packs a component needs come first; otherwise the order of the list,
/// which is the order that models' packs need.
fn order(components: &mut [Planned], packs: &Index) {
    let depth = |p: &Planned| -> usize {
        if is_for_models(p.component.pack.as_str()) {
            return 1;
        }
        packs
            .get(p.component.pack.as_str())
            .map(|pack| pack.pin.needs.len())
            .unwrap_or(0)
    };
    components.sort_by_key(|p| (p.component.pack.as_str() != "argo-cd", depth(p)));
}

fn empty_platform(cluster: &Name, packs: &Index) -> tenir_record::Platform {
    tenir_record::Platform {
        kind: tenir_record::platform::PlatformKind::Platform,
        version: tenir_record::Version::V1alpha1,
        cluster: cluster.clone(),
        release: crate::self_update::this_release(packs),
        build: None,
        components: Vec::new(),
        workloads: Vec::new(),
        agents: Vec::new(),
        models: Vec::new(),
        retired_models: Vec::new(),
        former_callers: Vec::new(),
        services: Vec::new(),
    }
}

fn summary(
    components: &[Planned],
    packs: &Index,
    size: &tenir_packs::sizing::PoolSize,
) -> Vec<String> {
    let mut lines = Vec::new();
    for planned in components {
        let verb = match planned.phase {
            Phase::Install => "Install",
            Phase::Upgrade => "Move",
            Phase::Remove => "Remove",
        };
        lines.push(format!(
            "{verb} {} {} in {} steps.",
            planned.component.name,
            planned.component.version,
            planned.steps.len()
        ));
        if let Some(pack) = packs.get(planned.component.pack.as_str()) {
            lines.extend(privileges(pack, &planned.component));
        }
    }
    if components
        .iter()
        .any(|c| c.component.pack.as_str() == WORKER_POOL && c.phase != Phase::Remove)
    {
        lines.push(format!(
            "The worker pool holds {} workers of {} CPU and {} memory each.",
            size.replicas, size.cpu, size.memory
        ));
    }
    // Each pack's own pods, as its `room` says.
    for c in components {
        let name = c.component.pack.as_str();
        let rooms = packs.get(name).into_iter().flat_map(|p| &p.requires);
        for r in rooms {
            if let tenir_packs::Check::Room { cpu, memory, .. } = &r.check {
                lines.push(format!(
                    "Footprint of {name}: {cpu} CPU and {memory} memory requested."
                ));
            }
        }
    }
    lines
}

/// What the removal `planned` takes from others than Tenir, in words for
/// ops, when it takes anything.
pub fn removal_words(planned: &Planned) -> Option<String> {
    (planned.phase == Phase::Remove && planned.component.pack.as_str() == needs::CERT_MANAGER)
        .then(|| {
            "Nothing renews a certificate on this cluster once cert-manager is gone, whoever asked for it: a Certificate that someone else made keeps its Secret, and that Secret runs out. Tenir does not look for them. `kubectl get certificates --all-namespaces` lists them."
                .to_owned()
        })
}

/// The rights a pack's component brings, in words for ops.
pub(crate) fn privileges(pack: &Pack, component: &Component) -> Vec<String> {
    match pack.name.as_str() {
        "agent-substrate" => {
            // What the router lists is what the component says, so the words
            // follow the identities: AX's server for tasks, the door for agents.
            let lists = |who: &str| match component.parameters.get("routerIdentities") {
                Some(Parameter::Text(text)) => text.contains(who),
                _ => false,
            };
            vec![
                "Its installer runs as cluster-admin, only in Jobs in tenir-install.".into(),
                match (lists("/sa/ax-server"), lists("/sa/door")) {
                    (false, true) => {
                        "Its router lets the door reach every actor, and the keeper run commands in them."
                    }
                    (true, true) => {
                        "Its router lets AX's server and the keeper run commands in tasks that have debug on, and the door reach every actor."
                    }
                    _ => "Its router lets AX's server and the keeper run commands in tasks that have debug on.",
                }
                .into(),
            ]
        }
        "ax" => vec![
            "AX's server reads Secrets in every namespace, as upstream's manifests ask.".into(),
        ],
        "argo-cd" => vec!["Argo CD applies system/ with cluster-wide rights.".into()],
        "cert-manager" => vec![
            "cert-manager reads and writes every Secret on the cluster, so whoever controls it can take over the cluster. It makes the certificates of KServe's webhook and of the door in front of models, and of anyone else who asks it for one.".into(),
            "Where a cert-manager that was removed left its kinds behind, this one replaces them with its own, and looks after the certificates that they still hold.".into(),
        ],
        "model-door" => {
            let mut lines = vec![
                "Its Envoy is the one way to every model: it verifies each caller's token and lets through only the accounts that the model lists. Its pods have no right in Kubernetes.".to_owned(),
            ];
            if let Some(Parameter::Text(issuer)) = component.parameters.get(DOOR_ISSUER) {
                lines.push(format!(
                    "It trusts the pod tokens of the issuer {issuer}, which the cluster's API server names in its discovery document, instead of Kubernetes' own default."
                ));
            }
            lines
        }
        "prometheus" => {
            let mut lines = vec![
                "Prometheus finds pods only in the namespaces that hold models and in that of their door, and keeps their numbers for 15 days on a volume of 10Gi.".to_owned(),
            ];
            if let Some(Parameter::Text(namespace)) = component.parameters.get(KEDA_NAMESPACE) {
                lines.push(format!(
                    "It answers the operator of the cluster's KEDA, in namespace {namespace}, which scales the models."
                ));
            }
            lines
        }
        "keda" => vec![
            "KEDA sets how many copies a Deployment has, only in the namespaces that hold models. It reads no Secret but those in its own namespace.".into(),
            "It answers for the cluster's external metrics (external.metrics.k8s.io), which one alone can do: an adapter that needs them cannot be installed beside it.".into(),
        ],
        "kserve" => vec![
            "KServe's controller reads every Secret on the cluster, so whoever controls it can take over the cluster. It writes only in the namespaces that hold models.".into(),
            "Once it is installed, Argo CD applies models/ through a project of its own, only in those namespaces, and the keeper reads the kinds a model is served with and pins that application.".into(),
        ],
        "door" => {
            let mut lines = vec![
                "Its Envoy holds the identity that Agent Substrate's router admits, and sends a request to an actor only as the team's session driver names it.".to_owned(),
            ];
            if let Some(Parameter::Text(issuer)) = component.parameters.get(DOOR_ISSUER) {
                lines.push(format!(
                    "It trusts the pod tokens of the issuer {issuer}, which the cluster's API server names in its discovery document, instead of Kubernetes' own default: a pod with a token of that issuer and a caller's account may reach the agents that list it."
                ));
            }
            lines
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up table: agents need no pack of their own, so nothing of them
    /// runs on Agent Substrate.
    fn agents_need_nothing(kind: WorkloadType) -> &'static [&'static str] {
        match kind {
            WorkloadType::Task => needs::of(kind),
            WorkloadType::Agent | WorkloadType::Model | WorkloadType::Service => &[],
        }
    }

    fn lab() -> Name {
        Name::new("lab").unwrap()
    }

    /// The `agents` tree on an empty platform, with its workloads of the
    /// types in `kinds`.
    fn record(kinds: &[WorkloadType]) -> Snapshot {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/agents");
        let (mut record, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        record
            .workloads
            .retain(|_, dir| kinds.contains(&dir.workload.workload_type));
        assert!(!record.workloads.is_empty());
        let platform = record.platforms.get_mut(&lab()).unwrap();
        platform.components.clear();
        platform.workloads.clear();
        platform.agents.clear();
        record
    }

    fn inputs() -> Inputs {
        Inputs {
            keeper_image: "ghcr.io/tenir-dev/tenir:0.3.0".into(),
            keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
            record_repository: "https://github.com/acme/record.git".into(),
            default_storage_class: None,
            gitops_present: false,
            today: None,
            also: vec!["tenir".into()],
            registry_endpoints: Vec::new(),
            registry_read: false,
            issuer: Issuer::default(),
            for_models: None,
        }
    }

    fn phases(plan: &Plan) -> Vec<(&str, Phase)> {
        plan.components
            .iter()
            .map(|p| (p.component.name.as_str(), p.phase))
            .collect()
    }

    /// A model that is placed keeps what its type needs, whatever becomes of
    /// its file and of the charter's permission.
    #[test]
    fn a_placed_model_keeps_the_packs_of_its_type() {
        let packs = Index::builtin().unwrap();
        let mut record = record(&[WorkloadType::Agent]);
        record.workloads.clear();
        let planned = |record: &Snapshot| {
            let plan = plan_by(
                agents_need_nothing,
                Part::All,
                record,
                &lab(),
                &packs,
                &inputs(),
            );
            plan.components
                .iter()
                .map(|p| p.component.name.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(planned(&record), Vec::<String>::new());
        let placed = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/platforms/valid/models.yaml");
        let placed: tenir_record::Platform =
            tenir_record::from_yaml(&std::fs::read_to_string(placed).unwrap()).unwrap();
        record.platforms.get_mut(&lab()).unwrap().models = placed.models;
        assert_eq!(planned(&record), ["argo-cd", "tenir"]);
    }

    #[test]
    fn a_type_that_needs_no_agent_substrate_gets_argo_cd_and_tenir_alone() {
        let packs = Index::builtin().unwrap();
        let plan = plan_by(
            agents_need_nothing,
            Part::All,
            &record(&[WorkloadType::Agent]),
            &lab(),
            &packs,
            &inputs(),
        );
        assert_eq!(
            phases(&plan),
            [("argo-cd", Phase::Install), ("tenir", Phase::Install)]
        );
        assert!(plan.settings.is_empty() && plan.blocked.is_empty());
        assert!(
            plan.summary.iter().all(|l| !l.contains("worker pool")),
            "{:#?}",
            plan.summary
        );
    }

    #[test]
    fn what_the_types_left_do_not_need_goes_and_the_router_drops_the_door_first() {
        let packs = Index::builtin().unwrap();
        let mut record = record(&[WorkloadType::Agent]);
        let built = plan(&record, &lab(), &packs, &inputs());
        record.platforms.get_mut(&lab()).unwrap().components = built
            .components
            .iter()
            .map(|p| p.component.clone())
            .collect();
        let after = plan_by(
            agents_need_nothing,
            Part::All,
            &record,
            &lab(),
            &packs,
            &inputs(),
        );
        assert_eq!(
            phases(&after),
            [
                ("door", Phase::Remove),
                ("tenir-workers", Phase::Remove),
                ("agent-substrate", Phase::Remove),
            ],
            "Argo CD and Tenir stay"
        );
        let [router] = after.settings.as_slice() else {
            panic!("{:#?}", after.settings);
        };
        assert_eq!(router.component.name.as_str(), "agent-substrate");
        assert_eq!(router.changes.len(), 1);
        assert_eq!(router.changes[0].parameter, "routerIdentities");
        assert!(
            after.summary.iter().all(|l| !l.contains("pool holds")),
            "{:#?}",
            after.summary
        );
    }

    #[test]
    fn the_pool_is_sized_from_the_types_that_run_in_it() {
        let packs = Index::builtin().unwrap();
        let size = |plan: &Plan| {
            plan.components
                .iter()
                .find(|p| p.component.name.as_str() == "tenir-workers")
                .expect("the worker pool is planned")
                .component
                .parameters["size"]
                .clone()
        };
        let both = record(&[WorkloadType::Task, WorkloadType::Agent]);
        let tasks = plan(&record(&[WorkloadType::Task]), &lab(), &packs, &inputs());
        let beside = plan_by(
            agents_need_nothing,
            Part::All,
            &both,
            &lab(),
            &packs,
            &inputs(),
        );
        assert_eq!(size(&beside), size(&tasks));
        assert_ne!(size(&plan(&both, &lab(), &packs, &inputs())), size(&tasks));
        assert!(phases(&beside).iter().all(|(name, _)| *name != "door"));
    }
}
