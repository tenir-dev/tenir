// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The planner: from the charter, the accepted workloads and the packs, the
//! components the cluster needs, compared with `platform.yaml`, as an
//! ordered plan of the packs' steps. Pure: the same record, packs and
//! inputs give the same plan.
//!
//! The components follow the workload types. The first accepted workload that
//! runs in a gVisor sandbox needs Agent Substrate and a worker pool, and Argo
//! CD when the cluster has no GitOps engine. The first task also needs AX, and
//! the first agent the door. A platform whose last task retires proposes to
//! remove AX, and one whose last agent retires, the door; Agent Substrate and
//! the worker pool go when no workload needs them. Components install in the
//! order of their packs' needs and each pack's steps in its own order.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use tenir_packs::mirror::{self, Copy};
use tenir_packs::sizing::worker_pool;
use tenir_packs::{Index, Pack};
use tenir_record::charter::{Charter, Pin, RegistryUse, SnapshotStorage, WorkloadType};
use tenir_record::platform::{Component, Parameter, Phase};
use tenir_record::workload::{Completeness, WorkloadAllocation};
use tenir_record::{ChangeClass, Name, Snapshot, UndoKind};

/// The pack parameter that has a failed install Job tried again.
const TRY_AGAIN: &str = "tryAgain";

/// How long a worker holds SIGTERM back when its pod ends, once the record
/// has an agent: long enough for the session drivers to see the worker drain
/// and suspend its sessions (cluster check C6b measured 0.3 s to see it and
/// 0.5 to 1.6 s for a synchronous suspend).
const DRAIN_SECONDS: u32 = 30;

/// The door's identity for Agent Substrate's router: the account `door` in
/// `tenir-door`. The router lists it once the record has an agent.
const DOOR_IDENTITY: &str = "spiffe://cluster.local/ns/tenir-door/sa/door";

/// Agent Substrate's parameters of its database's volume, which its
/// installer makes once, on a new install: an upgrade keeps them as the
/// platform was installed, whatever the charter says now, since Kubernetes
/// refuses a change to a StatefulSet's volume claim.
const MADE_ONCE: [&str; 2] = ["databaseVolumeSize", "databaseStorageClass"];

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
}

impl Settings {
    /// The branch of its pull request: one for each component and set of
    /// values, so that closing one declines those values alone.
    pub fn branch(&self, prefix: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        for change in &self.changes {
            hash.update(change.parameter.as_bytes());
            hash.update([0]);
            hash.update(format!("{:?}", change.to).as_bytes());
            hash.update([0]);
        }
        let hex: String = hash.finalize()[..6]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("{prefix}settings/{}-{hex}", self.component.name)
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
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.components.is_empty() && self.settings.is_empty()
    }
}

/// The plan for `cluster`.
pub fn plan(record: &Snapshot, cluster: &Name, packs: &Index, inputs: &Inputs) -> Plan {
    let Some(charter) = record.charters.get(cluster) else {
        return Plan::default();
    };
    let allocations: Vec<WorkloadAllocation> = record
        .workloads
        .values()
        .filter(|dir| dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared)
        .filter_map(|dir| dir.workload.allocation.clone())
        .collect();
    let may_run = |kind: WorkloadType| charter.may_run.iter().any(|m| m.kind == kind);
    let tasks = may_run(WorkloadType::Task)
        && record.workloads.values().any(|dir| {
            dir.workload.workload_type == WorkloadType::Task
                && dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared
        });
    let agent_teams = if may_run(WorkloadType::Agent) {
        agent_teams(record)
    } else {
        BTreeSet::new()
    };
    let agents = !agent_teams.is_empty();
    if !tasks && !agents {
        return Plan {
            components: removals(record, cluster, packs, tasks, agents),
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
    if !inputs.gitops_present && charter.must_reuse.gitops.is_none() {
        wanted.push((
            "argo-cd",
            "The cluster has no GitOps engine.",
            BTreeMap::from([("recordRepository".into(), text(&inputs.record_repository))]),
        ));
    }
    // The router lists AX's server while there are tasks, the keeper, and the
    // door once the record has an agent. AX's server owns Agent Substrate
    // while AX is there.
    let mut identities = Vec::new();
    if tasks {
        identities.push(ax_identity);
    }
    identities.push(inputs.keeper_identity.as_str());
    if agents {
        identities.push(DOOR_IDENTITY);
    }
    let mut substrate = BTreeMap::from([
        ("routerIdentities".to_owned(), text(&identities.join(","))),
        (
            "globalOwners".to_owned(),
            text(if tasks {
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
    wanted.push((
        "agent-substrate",
        match (tasks, agents) {
            (true, true) => "Tasks and agents run in gVisor sandboxes on Agent Substrate.",
            (false, true) => "Agents run in gVisor sandboxes on Agent Substrate.",
            _ => "Tasks run in gVisor sandboxes on Agent Substrate.",
        },
        substrate,
    ));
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
    if agents {
        pool.insert("preStopSeconds".into(), text(&DRAIN_SECONDS.to_string()));
    }
    wanted.push((
        "worker-pool",
        match (tasks, agents) {
            (true, true) => "The accepted workloads' runs and sessions, and AX's canary task.",
            (false, true) => "The agents' sessions.",
            _ => "The accepted workloads' runs, and AX's canary task.",
        },
        pool,
    ));
    // AX comes with the first task, and the door with the first agent.
    if tasks {
        let mut ax = BTreeMap::from([("tenirImage".to_owned(), text(&inputs.keeper_image))]);
        if let Some(class) = &inputs.default_storage_class {
            ax.insert("storageClass".into(), text(class));
        }
        wanted.push(("ax", "Tasks are AX tasks.", ax));
    }
    if agents {
        wanted.push((
            "door",
            "Agents are served through the door.",
            BTreeMap::new(),
        ));
    }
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

    let platform = record.platforms.get(cluster);
    // Settings are compared only where agents are or were: a task-only
    // platform plans what it always did.
    let compare = agents || platform.is_some_and(had_agents);
    let mut components = Vec::new();
    let mut settings = Vec::new();
    let mut blocked = Vec::new();
    for (pack_name, reason, mut parameters) in wanted {
        let Some(pack) = packs.get(pack_name) else {
            continue;
        };
        let name = Name::new(component_name(pack_name)).expect("a valid name");
        let existing = platform.and_then(|p| p.component(name.as_str()));
        let version = pack.pin.version().to_owned();
        let pin = pin_of(charter, pack_name, inputs);
        let (phase, steps): (Phase, Vec<&tenir_packs::model::Step>) = match existing {
            None => {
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
                    && let Some(change) =
                        settings_of(record, packs, pack, found, reason, &parameters)
                {
                    settings.push(change);
                }
                continue;
            }
            Some(found) if found.change.is_some() => continue,
            // The release that plans an upgrade is the one it moves to, so the
            // steps that the release moved from renders are not its own.
            Some(found) => {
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
    // What no workload needs any more comes out, after what is installed.
    components.extend(removals(record, cluster, packs, tasks, agents));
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
    // Settings come before what is installed on them, in the order of the
    // packs' needs.
    settings.sort_by_key(|s: &Settings| {
        packs
            .get(s.component.pack.as_str())
            .map_or(0, |p| p.pin.needs.len())
    });
    let mut summary = settings.iter().flat_map(settings_words).collect::<Vec<_>>();
    summary.extend(self::summary(&components, packs, &size));
    Plan {
        copies,
        components,
        settings,
        summary,
        blocked,
    }
}

/// The parameters a settings change compares, by pack: those the workload
/// types decide. Nothing else changes at the same version, as on `main`.
fn compared(pack: &str) -> &'static [&'static str] {
    match pack {
        "agent-substrate" => &[
            "routerIdentities",
            "globalOwners",
            "globalViewers",
            "agentTeams",
        ],
        "worker-pool" => &["preStopSeconds", "size", "workerCpu", "workerMemory"],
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

/// The settings change of `found`, installed at this release's version,
/// towards `wanted`: nothing when the compared parameters are the same.
fn settings_of(
    record: &Snapshot,
    packs: &Index,
    pack: &Pack,
    found: &Component,
    reason: &str,
    wanted: &BTreeMap<String, Parameter>,
) -> Option<Settings> {
    let changes: Vec<Setting> = compared(pack.name.as_str())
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
                            && packs
                                .file(pack.name.as_str(), &format!("templates/{entry}"))
                                .is_some_and(|text| uses(text, &c.parameter))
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
    Some(Settings {
        component,
        changes,
        steps,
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

/// A settings change in words for ops: what changes, what runs again, and
/// what it lets whom do.
pub(crate) fn settings_words(settings: &Settings) -> Vec<String> {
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
    let identity = |id: &str| match id {
        DOOR_IDENTITY => "the door".to_owned(),
        id if id.ends_with("/sa/ax-server") => "AX's server".to_owned(),
        id if id.ends_with("/sa/tenir-keeper") => "the keeper".to_owned(),
        other => other.to_owned(),
    };
    let mut pool = false;
    for change in &settings.changes {
        let (from, to) = (entries(change.from.as_ref()), entries(change.to.as_ref()));
        let added = to.difference(&from);
        let gone = from.difference(&to);
        match change.parameter.as_str() {
            "routerIdentities" => {
                for id in added {
                    lines.push(match identity(id).as_str() {
                        "the door" => "Its router lets the door reach every actor.".into(),
                        "AX's server" => {
                            "Its router lets AX's server run commands in tasks that have debug on."
                                .into()
                        }
                        who => format!("Its router admits {who}."),
                    });
                }
                for id in gone {
                    lines.push(match identity(id).as_str() {
                        "the door" => "Its router no longer lets the door reach any actor.".into(),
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
                        "The access Job no longer writes team {team}'s access policy. Team {team}'s atespace stays as it is: Tenir deletes none."
                    ));
                }
            }
            "preStopSeconds" => lines.push(match &change.to {
                Some(Parameter::Text(seconds)) => format!(
                    "Each worker holds SIGTERM back {seconds} seconds when its pod ends, so that the session drivers suspend its sessions first. A Job applies the hook to atecontroller's Deployment of the pool, with a Role that may patch that Deployment alone."
                ),
                _ => "The pack renders no drain hook any more: its Job, ConfigMap, Role and account leave the record. The hook that the Job applied stays on atecontroller's Deployment: nothing removes it yet.".into(),
            }),
            _ => pool = true,
        }
    }
    if pool {
        // A value before or after the change: the component's own where it
        // does not change.
        let size = |after: bool, name: &str| -> String {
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
                .or_else(|| component.parameters.get(name))
                .map(|p| match p {
                    Parameter::Text(t) => t.clone(),
                    Parameter::Number(n) => n.to_string(),
                    other => format!("{other:?}"),
                })
                .unwrap_or_default()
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
    lines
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

/// When the last workload that needs them is gone: AX with the last task,
/// the door with the last agent, and Agent Substrate and the worker pool
/// with the last workload of either, removed in the reverse of their
/// install. Argo CD stays: it applies the record.
fn removals(
    record: &Snapshot,
    cluster: &Name,
    packs: &Index,
    tasks: bool,
    agents: bool,
) -> Vec<Planned> {
    let Some(platform) = record.platforms.get(cluster) else {
        return Vec::new();
    };
    let mut components = Vec::new();
    for name in ["ax", "door", "tenir-workers", "agent-substrate"] {
        let needed = match name {
            "ax" => tasks,
            "door" => agents,
            _ => tasks || agents,
        };
        if needed {
            continue;
        }
        let Some(found) = platform.component(name).filter(|c| c.change.is_none()) else {
            continue;
        };
        let Some(pack) = packs.get(found.pack.as_str()) else {
            continue;
        };
        if pack.steps.remove.is_empty() {
            continue;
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

/// Packs a component needs come first; otherwise the order of the list.
fn order(components: &mut [Planned], packs: &Index) {
    let depth = |p: &Planned| -> usize {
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
        .any(|c| c.component.pack.as_str() == "worker-pool")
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
            if let tenir_packs::Check::Room { cpu, memory } = &r.check {
                lines.push(format!(
                    "Footprint of {name}: {cpu} CPU and {memory} memory requested."
                ));
            }
        }
    }
    lines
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
        "door" => vec![
            "Its Envoy holds the identity that Agent Substrate's router admits, and sends a request to an actor only as the team's session driver names it.".into(),
        ],
        _ => Vec::new(),
    }
}
