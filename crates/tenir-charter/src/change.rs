// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The differences between two snapshots of a record, each named by what it
//! means rather than by the lines it touches.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Serialize;
use serde_json::Value;
use tenir_record::agent::Caller;
use tenir_record::layout::{PathError, RecordPath, RelPath};
use tenir_record::model::{FormerCaller, PlacedModel, RetiredModel, Step};
use tenir_record::platform::{Component, Phase, Placed, PlacedAgent, Platform};
use tenir_record::snapshot::{Snapshot, WorkloadDir};
use tenir_record::values::WorkloadRef;
use tenir_record::{Id, Name};

/// How a file changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileChange {
    Added,
    Changed,
    Removed,
}

impl fmt::Display for FileChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            FileChange::Added => "added",
            FileChange::Changed => "changed",
            FileChange::Removed => "removed",
        })
    }
}

/// One difference between two snapshots.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    CharterAdded {
        cluster: Name,
    },
    /// The charter changed in these top-level fields.
    CharterChanged {
        cluster: Name,
        fields: Vec<String>,
    },
    CharterRemoved {
        cluster: Name,
    },

    WorkloadDeclared {
        workload: WorkloadRef,
    },
    /// The workload changed in these named fields. `scenarios` stands for
    /// its scenarios and their starting files.
    WorkloadChanged {
        workload: WorkloadRef,
        fields: Vec<String>,
    },
    WorkloadRemoved {
        workload: WorkloadRef,
    },

    DecisionOpened {
        id: Id,
    },
    DecisionAnswered {
        id: Id,
    },
    /// Tenir's withdrawal written into an open decision, and nothing else.
    DecisionWithdrawn {
        id: Id,
    },
    /// A decision changed in a way only its answer or its withdrawal may:
    /// these fields.
    DecisionRewritten {
        id: Id,
        fields: Vec<String>,
    },
    DecisionRemoved {
        id: Id,
    },

    ChangelogAdded {
        cluster: Name,
        entry: Id,
    },
    /// The entry gained steps, checks, approvals or an outcome.
    ChangelogGrew {
        cluster: Name,
        entry: Id,
    },
    /// The entry changed something it had already written: these fields.
    ChangelogRewritten {
        cluster: Name,
        entry: Id,
        fields: Vec<String>,
    },
    ChangelogRemoved {
        cluster: Name,
        entry: Id,
    },

    PlatformAdded {
        cluster: Name,
    },
    PlatformRemoved {
        cluster: Name,
    },
    /// The platform moved to the packs of another Tenir release.
    ReleaseMoved {
        cluster: Name,
        from: String,
        to: String,
    },
    /// The first build of an empty cluster opens: the head's platform has
    /// `build`, and the base's has none or names another entry. Its
    /// components and their steps are judged as changes of their own.
    BuildOpened {
        cluster: Name,
        entry: Id,
    },
    /// The build ends, done or undone: the base's platform has `build`, and
    /// the head's has none or names another entry.
    BuildEnded {
        cluster: Name,
        entry: Id,
    },
    /// A component new on the platform, or one that names another pack under
    /// the same name, whose old pack is then `ComponentRemoved`. Its head
    /// brings its pack's install steps up to the one its change opens at, or
    /// all of them when it opens none, and the classifier judges each as a
    /// step change of its own.
    ComponentInstalled {
        cluster: Name,
        component: Name,
        pack: Name,
        version: String,
        /// The phase and step its change opens at, when it opens one.
        opens: Option<(Phase, Name)>,
    },
    ComponentMoved {
        cluster: Name,
        component: Name,
        pack: Name,
        from: String,
        to: String,
    },
    /// A component on the platform opens a change at a step, or moves to
    /// the next step of one: judged by that step's class and undo. A
    /// component new on the platform brings each of its steps as one too.
    ComponentStepped {
        cluster: Name,
        component: Name,
        pack: Name,
        phase: Phase,
        step: Name,
    },
    /// The component's parameters changed: these.
    ComponentReconfigured {
        cluster: Name,
        component: Name,
        pack: Name,
        parameters: Vec<String>,
    },
    /// The component's reason, workloads, pin note or change marker changed.
    ComponentNoted {
        cluster: Name,
        component: Name,
        fields: Vec<String>,
    },
    ComponentRemoved {
        cluster: Name,
        component: Name,
        pack: Name,
    },
    /// A workload's objects come onto the platform. `new_team` when no
    /// workload of its team was there before, so its team's namespace comes too.
    WorkloadPlaced {
        cluster: Name,
        workload: WorkloadRef,
        new_team: bool,
    },
    /// A placed workload's entry changed: these fields.
    WorkloadReplaced {
        cluster: Name,
        workload: WorkloadRef,
        fields: Vec<String>,
    },
    WorkloadUnplaced {
        cluster: Name,
        workload: WorkloadRef,
    },
    /// An accepted agent tried before it serves passed its trial: its entry
    /// loses the mark `trying`, and nothing else of it changes, so its
    /// callers are let in. Tenir's own, as its notes in `platform.yaml` are:
    /// the entry stays the accepted file that was placed with the charter's
    /// approval, which [`crate::placement::placements`] checks.
    AgentServes {
        cluster: Name,
        workload: WorkloadRef,
    },
    /// A placed agent's next version, whose trial passed, becomes the
    /// version new sessions get: its entry is the next version's, and the
    /// version that served joins the earlier ones, which its sessions stay
    /// on. Nothing else of the entry changes. Tenir's own, as the change
    /// that lets an agent's callers in is: the next version was placed
    /// beside with the charter's approval, and the entry is held to the
    /// accepted file by [`crate::placement::placements`].
    AgentVersionServes {
        cluster: Name,
        workload: WorkloadRef,
        version: Name,
    },
    /// An earlier version of a placed agent goes from its entry, and
    /// nothing else changes: Tenir found no actor on its template, and the
    /// team's session driver deletes the template. Tenir's own.
    AgentVersionDropped {
        cluster: Name,
        workload: WorkloadRef,
        version: Name,
    },
    /// The files of a version of a placed model are in their volume, and its
    /// proof begins: it goes from `fetching` to `proving`, and nothing else
    /// of the entry changes. Tenir's own: the version came with the
    /// charter's approval, for the GPUs that it now takes.
    ModelFetched {
        cluster: Name,
        workload: WorkloadRef,
        version: String,
    },
    /// A version of a placed model passed its proof and answers the model's
    /// callers: it goes from `proving` to `serving`, with every call its own,
    /// or beside another that serves with as many as its copies carry, and
    /// nothing else of the entry changes. Tenir's own, as the
    /// change that lets an agent's callers in is: the version was placed
    /// with the charter's approval, and [`crate::placement::placements`]
    /// holds the change to the proof it records.
    ModelServes {
        cluster: Name,
        workload: WorkloadRef,
        version: String,
    },

    /// The callers of a placed model go on to a newer version, whose proof
    /// passed: it gets one copy more or answers more of the calls, or the
    /// older version goes, which answers none any more. Nothing else of the
    /// entry changes. Tenir's own, as the change that let the first of them
    /// in: the version was placed with the charter's approval.
    ModelMovesOn {
        cluster: Name,
        workload: WorkloadRef,
        version: String,
    },

    /// The copies of the version that serves a placed model are more or fewer,
    /// or by what they follow the model's callers is another, and nothing else
    /// of the entry changes. Tenir's own: the GPUs were accepted with the
    /// model's file, and [`crate::placement::placements`] holds the numbers to
    /// that file, to the team's share and to the version's proof.
    ModelCopies {
        cluster: Name,
        workload: WorkloadRef,
        version: String,
    },

    /// Every caller of a placed model goes back to the version that answered
    /// them before a newer one came, which is still there. Nothing else of
    /// the entry changes, and nothing else of the record beside it: it does
    /// not wait behind the changes that are open. Tenir's own, as the change
    /// that let the callers in to that version was.
    ModelTakenBack {
        cluster: Name,
        workload: WorkloadRef,
        version: String,
    },

    /// The version that the callers of a placed model were taken back from
    /// goes, which answers none any more, and nothing else of the entry
    /// changes. Tenir's own.
    ModelVersionDropped {
        cluster: Name,
        workload: WorkloadRef,
        version: String,
    },

    /// A version of a placed service, brought in beside the one that serves,
    /// passed its proof: it gets the copies to take over with, and lets the
    /// callers in that the address will lead to it. Tenir's own, as the steps
    /// of a model's versions are: it was placed with the charter's approval,
    /// and [`crate::placement::placements`] holds the change to its proof.
    ServiceRaised {
        cluster: Name,
        workload: WorkloadRef,
        version: String,
    },
    /// A version of a placed service takes the calls: the first one, once its
    /// proof passed, or one that was raised, and then the one before it is
    /// held. Nothing but phases and bounds changes. Tenir's own.
    ServiceServes {
        cluster: Name,
        workload: WorkloadRef,
        version: String,
    },
    /// A version of a placed service that takes no calls goes, and nothing
    /// else changes but the bounds of the one that stays. Tenir's own.
    ServiceVersionEnded {
        cluster: Name,
        workload: WorkloadRef,
        version: String,
    },
    /// What Tenir alone notes of a placed service changed, and nothing else:
    /// the bounds of the copies, a restart, whether a version is stopped, how
    /// the copies are scaled, or the end of a service that left.
    ServiceNoted {
        cluster: Name,
        workload: WorkloadRef,
        fields: Vec<String>,
    },

    /// The note of a model that was retired came, went or changed. Tenir's
    /// own: nobody can call a model by it. [`crate::placement::placements`]
    /// holds one that comes to the entry that goes.
    RetiredModelNoted {
        cluster: Name,
        workload: WorkloadRef,
        how: FileChange,
    },
    /// The note of a caller that a model dropped came, went or changed.
    /// Tenir's own, as that of a retired model is, and held to the callers
    /// that the model had.
    FormerCallerNoted {
        cluster: Name,
        workload: WorkloadRef,
        caller: Caller,
        how: FileChange,
    },

    /// A file under `system/`, `serving/`, `apps/`, `ax/` or `models/`, or
    /// `REBUILD.md`.
    Generated {
        path: String,
        how: FileChange,
    },
    /// A local patch under `platform/<cluster>/patches/`.
    Patch {
        cluster: Name,
        file: RelPath,
        how: FileChange,
    },
    /// The gate's workflow or the owners file.
    Gate {
        path: String,
        how: FileChange,
    },
    Readme {
        how: FileChange,
    },
    /// A path that is not part of the record.
    Outside {
        path: String,
        how: FileChange,
    },
}

impl fmt::Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let list = |items: &[String]| items.join(", ");
        match self {
            Change::CharterAdded { cluster } => write!(f, "charter {cluster} added"),
            Change::CharterChanged { cluster, fields } => {
                write!(f, "charter {cluster} changed: {}", list(fields))
            }
            Change::CharterRemoved { cluster } => write!(f, "charter {cluster} removed"),
            Change::WorkloadDeclared { workload } => write!(f, "workload {workload} declared"),
            Change::WorkloadChanged { workload, fields } => {
                write!(f, "workload {workload} changed: {}", list(fields))
            }
            Change::WorkloadRemoved { workload } => write!(f, "workload {workload} removed"),
            Change::DecisionOpened { id } => write!(f, "decision {id} opened"),
            Change::DecisionAnswered { id } => write!(f, "decision {id} answered"),
            Change::DecisionWithdrawn { id } => write!(f, "decision {id} withdrawn"),
            Change::DecisionRewritten { id, fields } => {
                write!(f, "decision {id} rewritten: {}", list(fields))
            }
            Change::DecisionRemoved { id } => write!(f, "decision {id} removed"),
            Change::ChangelogAdded { cluster, entry } => {
                write!(f, "changelog {cluster}/{entry} added")
            }
            Change::ChangelogGrew { cluster, entry } => {
                write!(f, "changelog {cluster}/{entry} grew")
            }
            Change::ChangelogRewritten {
                cluster,
                entry,
                fields,
            } => write!(f, "changelog {cluster}/{entry} rewritten: {}", list(fields)),
            Change::ChangelogRemoved { cluster, entry } => {
                write!(f, "changelog {cluster}/{entry} removed")
            }
            Change::PlatformAdded { cluster } => write!(f, "platform {cluster} added"),
            Change::PlatformRemoved { cluster } => write!(f, "platform {cluster} removed"),
            Change::ReleaseMoved { cluster, from, to } => {
                write!(f, "platform {cluster} release moved from {from} to {to}")
            }
            Change::BuildOpened { cluster, entry } => {
                write!(f, "platform {cluster} opens its first build, {entry}")
            }
            Change::BuildEnded { cluster, entry } => {
                write!(f, "platform {cluster} ends its first build, {entry}")
            }
            Change::ComponentInstalled {
                cluster,
                component,
                version,
                ..
            } => write!(f, "component {cluster}/{component} installed at {version}"),
            Change::ComponentMoved {
                cluster,
                component,
                from,
                to,
                ..
            } => write!(
                f,
                "component {cluster}/{component} moved from {from} to {to}"
            ),
            Change::ComponentStepped {
                cluster,
                component,
                phase,
                step,
                ..
            } => write!(
                f,
                "component {cluster}/{component} at step {step} of its {}",
                match phase {
                    Phase::Install => "install",
                    Phase::Upgrade => "upgrade",
                    Phase::Remove => "removal",
                }
            ),
            Change::ComponentReconfigured {
                cluster,
                component,
                parameters,
                ..
            } => write!(
                f,
                "component {cluster}/{component} reconfigured: {}",
                list(parameters)
            ),
            Change::ComponentNoted {
                cluster,
                component,
                fields,
            } => write!(f, "component {cluster}/{component} noted: {}", list(fields)),
            Change::ComponentRemoved {
                cluster, component, ..
            } => write!(f, "component {cluster}/{component} removed"),
            Change::WorkloadPlaced {
                cluster,
                workload,
                new_team,
            } => {
                let team = if *new_team { ", with its new team" } else { "" };
                write!(f, "workload {workload} placed on {cluster}{team}")
            }
            Change::WorkloadReplaced {
                cluster,
                workload,
                fields,
            } => write!(
                f,
                "workload {workload} replaced on {cluster}: {}",
                list(fields)
            ),
            Change::WorkloadUnplaced { cluster, workload } => {
                write!(f, "workload {workload} taken off {cluster}")
            }
            Change::AgentServes { cluster, workload } => {
                write!(f, "agent {workload} lets its callers in on {cluster}")
            }
            Change::AgentVersionServes {
                cluster,
                workload,
                version,
            } => write!(
                f,
                "agent {workload} gives new sessions its version {version} on {cluster}"
            ),
            Change::AgentVersionDropped {
                cluster,
                workload,
                version,
            } => write!(
                f,
                "agent {workload} drops its version {version} on {cluster}"
            ),
            Change::ModelFetched {
                cluster,
                workload,
                version,
            } => write!(
                f,
                "model {workload} has the files of its version {version} on {cluster}, and proves it"
            ),
            Change::ModelServes {
                cluster,
                workload,
                version,
            } => write!(
                f,
                "model {workload} lets its callers in to its version {version} on {cluster}"
            ),
            Change::ModelMovesOn {
                cluster,
                workload,
                version,
            } => write!(
                f,
                "model {workload} moves its callers on to its version {version} on {cluster}"
            ),
            Change::ModelCopies {
                cluster,
                workload,
                version,
            } => write!(
                f,
                "model {workload} changes how many copies of its version {version} run on {cluster}"
            ),
            Change::ModelTakenBack {
                cluster,
                workload,
                version,
            } => write!(
                f,
                "model {workload} takes its callers back to its version {version} on {cluster}"
            ),
            Change::ModelVersionDropped {
                cluster,
                workload,
                version,
            } => write!(
                f,
                "model {workload} drops its version {version} on {cluster}"
            ),
            Change::ServiceRaised {
                cluster,
                workload,
                version,
            } => write!(
                f,
                "service {workload} raises its version {version} on {cluster}"
            ),
            Change::ServiceServes {
                cluster,
                workload,
                version,
            } => write!(
                f,
                "service {workload} serves with its version {version} on {cluster}"
            ),
            Change::ServiceVersionEnded {
                cluster,
                workload,
                version,
            } => write!(
                f,
                "service {workload} ends its version {version} on {cluster}"
            ),
            Change::ServiceNoted {
                cluster,
                workload,
                fields,
            } => write!(f, "service {workload} noted on {cluster}: {}", list(fields)),
            Change::RetiredModelNoted {
                cluster,
                workload,
                how,
            } => write!(f, "note of the retired model {workload} on {cluster} {how}"),
            Change::FormerCallerNoted {
                cluster,
                workload,
                caller,
                how,
            } => write!(
                f,
                "note of {caller}, a former caller of {workload} on {cluster}, {how}"
            ),
            Change::Generated { path, how } => write!(f, "generated {path} {how}"),
            Change::Patch { cluster, file, how } => write!(f, "patch {cluster}/{file} {how}"),
            Change::Gate { path, how } => write!(f, "gate {path} {how}"),
            Change::Readme { how } => write!(f, "readme {how}"),
            Change::Outside { path, how } => write!(f, "outside {path} {how}"),
        }
    }
}

/// How a note changed, if it did.
fn how<T: PartialEq>(before: Option<&T>, after: Option<&T>) -> Option<FileChange> {
    match (before, after) {
        (None, Some(_)) => Some(FileChange::Added),
        (Some(_), None) => Some(FileChange::Removed),
        (Some(before), Some(after)) if before != after => Some(FileChange::Changed),
        _ => None,
    }
}

/// The earlier version of `before` whose drop alone gives `after`.
fn dropped_version(before: &PlacedAgent, after: &PlacedAgent) -> Option<Name> {
    before
        .earlier
        .iter()
        .find(|e| before.dropped(&e.name).as_ref() == Some(after))
        .map(|e| e.name.clone())
}

/// Every difference between `base` and `head`, in a stable order.
pub fn changes(base: &Snapshot, head: &Snapshot) -> Vec<Change> {
    let mut out = Vec::new();

    for (cluster, b, h) in pairs(&base.charters, &head.charters) {
        match (b, h) {
            (None, Some(_)) => out.push(Change::CharterAdded { cluster }),
            (Some(_), None) => out.push(Change::CharterRemoved { cluster }),
            (Some(b), Some(h)) if b != h => out.push(Change::CharterChanged {
                cluster,
                fields: changed_fields(b, h, &[]),
            }),
            _ => {}
        }
    }

    for (workload, b, h) in pairs(&base.workloads, &head.workloads) {
        match (b, h) {
            (None, Some(_)) => out.push(Change::WorkloadDeclared { workload }),
            (Some(_), None) => out.push(Change::WorkloadRemoved { workload }),
            (Some(b), Some(h)) => {
                let fields = workload_fields(&workload, b, h, base, head);
                if !fields.is_empty() {
                    out.push(Change::WorkloadChanged { workload, fields });
                }
            }
            _ => {}
        }
    }

    for (id, b, h) in pairs(&base.decisions, &head.decisions) {
        match (b, h) {
            (None, Some(_)) => out.push(Change::DecisionOpened { id }),
            (Some(_), None) => out.push(Change::DecisionRemoved { id }),
            (Some(b), Some(h)) if b != h => {
                let errors = b.check_edit(h);
                if b.withdraws(h) {
                    out.push(Change::DecisionWithdrawn { id });
                } else if errors.is_empty() {
                    out.push(Change::DecisionAnswered { id });
                } else {
                    let fields = sorted_fields(errors);
                    out.push(Change::DecisionRewritten { id, fields });
                }
            }
            _ => {}
        }
    }

    for ((cluster, entry), b, h) in pairs(&base.changelog, &head.changelog) {
        match (b, h) {
            (None, Some(_)) => out.push(Change::ChangelogAdded { cluster, entry }),
            (Some(_), None) => out.push(Change::ChangelogRemoved { cluster, entry }),
            (Some(b), Some(h)) if b != h => {
                let errors = b.check_edit(h);
                if errors.is_empty() {
                    out.push(Change::ChangelogGrew { cluster, entry });
                } else {
                    let fields = sorted_fields(errors);
                    out.push(Change::ChangelogRewritten {
                        cluster,
                        entry,
                        fields,
                    });
                }
            }
            _ => {}
        }
    }

    for (cluster, b, h) in pairs(&base.platforms, &head.platforms) {
        platform_changes(&mut out, cluster, b, h);
    }

    let paths: BTreeSet<&String> = base.files.keys().chain(head.files.keys()).collect();
    for path in paths {
        let how = match (base.files.get(path), head.files.get(path)) {
            (None, Some(_)) => FileChange::Added,
            (Some(_), None) => FileChange::Removed,
            (Some(b), Some(h)) if b != h => FileChange::Changed,
            _ => continue,
        };
        match RecordPath::parse(path) {
            Ok(RecordPath::Generated { .. } | RecordPath::Rebuild { .. }) => {
                out.push(Change::Generated {
                    path: path.clone(),
                    how,
                })
            }
            Ok(RecordPath::Patch { cluster, file }) => {
                out.push(Change::Patch { cluster, file, how })
            }
            Ok(RecordPath::GateWorkflow | RecordPath::CodeOwners) => out.push(Change::Gate {
                path: path.clone(),
                how,
            }),
            Ok(RecordPath::Readme) => out.push(Change::Readme { how }),
            Err(PathError::Outside(_)) => out.push(Change::Outside {
                path: path.clone(),
                how,
            }),
            // Typed files are compared above; an invalid path is an error of
            // the snapshot it appears in.
            Ok(_) | Err(PathError::Invalid { .. }) => {}
        }
    }

    out.sort();
    out
}

fn sorted_fields(errors: Vec<tenir_record::FieldError>) -> Vec<String> {
    let fields: BTreeSet<String> = errors.into_iter().map(|e| e.field).collect();
    fields.into_iter().collect()
}

/// The keys of both maps with each side's value.
fn pairs<'a, K: Ord + Clone, V>(
    base: &'a BTreeMap<K, V>,
    head: &'a BTreeMap<K, V>,
) -> Vec<(K, Option<&'a V>, Option<&'a V>)> {
    let keys: BTreeSet<&K> = base.keys().chain(head.keys()).collect();
    keys.into_iter()
        .map(|k| (k.clone(), base.get(k), head.get(k)))
        .collect()
}

/// The fields of two values that differ, as dotted paths. Fields listed in
/// `nested` are compared one level deeper.
pub(crate) fn changed_fields<T: Serialize>(base: &T, head: &T, nested: &[&str]) -> Vec<String> {
    let as_map = |value: &T| match serde_json::to_value(value) {
        Ok(Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    let (b, h) = (as_map(base), as_map(head));
    let keys: BTreeSet<&String> = b.keys().chain(h.keys()).collect();
    let mut fields = Vec::new();
    for key in keys {
        let (bv, hv) = (b.get(key), h.get(key));
        if bv == hv {
            continue;
        }
        if nested.contains(&key.as_str()) {
            let empty = Value::Object(serde_json::Map::new());
            let inner = changed_fields(bv.unwrap_or(&empty), hv.unwrap_or(&empty), &[]);
            fields.extend(inner.into_iter().map(|f| format!("{key}.{f}")));
        } else {
            fields.push(key.clone());
        }
    }
    fields
}

fn workload_fields(
    workload: &WorkloadRef,
    b: &WorkloadDir,
    h: &WorkloadDir,
    base: &Snapshot,
    head: &Snapshot,
) -> Vec<String> {
    // `allocation` alone is what Tenir may resize by itself. A model's GPUs are
    // its team's to accept, up or down, so they are a field of their own, and
    // so are the copies that a service may have at once.
    let by_field =
        |dir: &WorkloadDir| dir.workload.model.is_some() || dir.workload.service.is_some();
    let nested: &[&str] = if by_field(b) || by_field(h) {
        &["run", "reach", "allocation"]
    } else {
        &["run", "reach"]
    };
    let mut fields = changed_fields(&b.workload, &h.workload, nested);
    let prefix = format!("workloads/{workload}/scenarios/");
    let starting_files = |s: &Snapshot| -> Vec<(String, Vec<u8>)> {
        s.files
            .range(prefix.clone()..)
            .take_while(|(path, _)| path.starts_with(&prefix))
            .map(|(path, bytes)| (path.clone(), bytes.clone()))
            .collect()
    };
    // The fields are compared as JSON, which forgets the order of a model's
    // classes, and that order is their priority.
    let classes = |dir: &WorkloadDir| -> Vec<Name> {
        let model = dir.workload.model.as_ref();
        model.map_or_else(Vec::new, |m| m.traffic.names().cloned().collect())
    };
    if classes(b) != classes(h) && !fields.iter().any(|f| f == "traffic") {
        fields.push("traffic".into());
    }
    if b.scenarios != h.scenarios || starting_files(base) != starting_files(head) {
        fields.push("scenarios".into());
    }
    fields.sort();
    fields
}

fn platform_changes(
    out: &mut Vec<Change>,
    cluster: Name,
    b: Option<&Platform>,
    h: Option<&Platform>,
) {
    match (b, h) {
        (None, Some(_)) => out.push(Change::PlatformAdded {
            cluster: cluster.clone(),
        }),
        (Some(_), None) => out.push(Change::PlatformRemoved {
            cluster: cluster.clone(),
        }),
        (Some(b), Some(h)) if b.release != h.release => out.push(Change::ReleaseMoved {
            cluster: cluster.clone(),
            from: b.release.clone(),
            to: h.release.clone(),
        }),
        _ => {}
    }
    // A build that names another entry while one is under way ends that one
    // and opens another, which the base, not empty, refuses. Changing either
    // field while it is under way is also an error of the head's (`starts`).
    let (was, now) = (
        b.and_then(|p| p.build.as_ref()),
        h.and_then(|p| p.build.as_ref()),
    );
    let same = matches!((was, now), (Some(was), Some(now)) if was.entry == now.entry);
    if let Some(was) = was.filter(|_| !same) {
        out.push(Change::BuildEnded {
            cluster: cluster.clone(),
            entry: was.entry.clone(),
        });
    }
    if let Some(now) = now.filter(|_| !same) {
        out.push(Change::BuildOpened {
            cluster: cluster.clone(),
            entry: now.entry.clone(),
        });
    }
    let placed = |p: Option<&Platform>| -> BTreeMap<WorkloadRef, Placed> {
        p.map(|p| {
            p.workloads
                .iter()
                .map(|w| (w.workload.clone(), w.clone()))
                .collect()
        })
        .unwrap_or_default()
    };
    let (bw, hw) = (placed(b), placed(h));
    // An agent is placed as a task is. A team's first agent is of the class
    // `team` even when the team has a placed task, and its first task even
    // when it has a placed agent: each brings accounts and
    // rights of its own, the session driver's for an agent, the run
    // driver's and AX's for a task.
    let placed_agents = |p: Option<&Platform>| -> BTreeMap<WorkloadRef, PlacedAgent> {
        p.map(|p| {
            p.agents
                .iter()
                .map(|w| (w.workload.clone(), w.clone()))
                .collect()
        })
        .unwrap_or_default()
    };
    let (agents_before, agents_after) = (placed_agents(b), placed_agents(h));
    for (workload, before, after) in pairs(&bw, &hw) {
        let cluster = cluster.clone();
        match (before, after) {
            (None, Some(_)) => out.push(Change::WorkloadPlaced {
                cluster,
                new_team: !bw.keys().any(|w| w.team == workload.team),
                workload,
            }),
            (Some(_), None) => out.push(Change::WorkloadUnplaced { cluster, workload }),
            (Some(before), Some(after)) if before != after => out.push(Change::WorkloadReplaced {
                cluster,
                workload,
                fields: changed_fields(before, after, &[]),
            }),
            _ => {}
        }
    }
    for (workload, before, after) in pairs(&agents_before, &agents_after) {
        let cluster = cluster.clone();
        match (before, after) {
            (None, Some(_)) => out.push(Change::WorkloadPlaced {
                cluster,
                new_team: !agents_before.keys().any(|w| w.team == workload.team),
                workload,
            }),
            (Some(_), None) => out.push(Change::WorkloadUnplaced { cluster, workload }),
            // Only the mark went: the agent tried before it serves lets its
            // callers in.
            (Some(before), Some(after))
                if before.trying
                    && !after.trying
                    && PlacedAgent {
                        trying: true,
                        ..after.clone()
                    } == *before =>
            {
                out.push(Change::AgentServes { cluster, workload });
            }
            // Only the next version became the version new sessions get.
            (Some(before), Some(after))
                if before.switched().and_then(Result::ok).as_ref() == Some(&after.unrecorded()) =>
            {
                out.push(Change::AgentVersionServes {
                    cluster,
                    version: after
                        .version_name()
                        .unwrap_or_else(|_| workload.name.clone()),
                    workload,
                });
            }
            // Only one earlier version went.
            (Some(before), Some(after)) if dropped_version(before, after).is_some() => {
                out.push(Change::AgentVersionDropped {
                    cluster,
                    workload,
                    version: dropped_version(before, after)
                        .unwrap_or_else(|| before.workload.name.clone()),
                });
            }
            (Some(before), Some(after)) if before != after => out.push(Change::WorkloadReplaced {
                cluster,
                workload,
                fields: changed_fields(before, after, &[]),
            }),
            _ => {}
        }
    }
    // A model is placed as a task and an agent are, and a team's first model
    // brings a namespace and GPUs of its own, whatever else the team has.
    let placed_models = |p: Option<&Platform>| -> BTreeMap<WorkloadRef, PlacedModel> {
        p.map(|p| p.models.iter().map(|m| (m.workload(), m.clone())).collect())
            .unwrap_or_default()
    };
    let (models_before, models_after) = (placed_models(b), placed_models(h));
    for (workload, before, after) in pairs(&models_before, &models_after) {
        let cluster = cluster.clone();
        match (before, after) {
            (None, Some(_)) => out.push(Change::WorkloadPlaced {
                cluster,
                new_team: !models_before.keys().any(|w| w.team == workload.team),
                workload,
            }),
            (Some(_), None) => out.push(Change::WorkloadUnplaced { cluster, workload }),
            (Some(before), Some(after)) if before != after => {
                let fetched = crate::model::fetched(before, after);
                let back = crate::model::taken_back(before, after);
                let opened = crate::model::opened(before, after).map(|id| (id, Step::Opens));
                let moved = opened.or_else(|| crate::model::moved_on(before, after));
                let copied = crate::model::copied(before, after);
                out.push(match (fetched, back, moved) {
                    (Some(version), ..) => Change::ModelFetched {
                        cluster,
                        workload,
                        version,
                    },
                    (None, Some(version), _) => Change::ModelTakenBack {
                        cluster,
                        workload,
                        version,
                    },
                    (None, None, Some((version, Step::Opens))) => Change::ModelServes {
                        cluster,
                        workload,
                        version,
                    },
                    (None, None, Some((version, Step::Clears))) => Change::ModelVersionDropped {
                        cluster,
                        workload,
                        version,
                    },
                    (None, None, Some((version, Step::Grows | Step::Shifts | Step::Ends))) => {
                        Change::ModelMovesOn {
                            cluster,
                            workload,
                            version,
                        }
                    }
                    (None, None, None) => match copied {
                        Some(version) => Change::ModelCopies {
                            cluster,
                            workload,
                            version,
                        },
                        None => Change::WorkloadReplaced {
                            cluster,
                            workload,
                            fields: changed_fields(before, after, &[]),
                        },
                    },
                });
            }
            _ => {}
        }
    }
    out.extend(crate::service::changes(&cluster, b, h));
    let notes = |p: Option<&Platform>| -> BTreeMap<WorkloadRef, RetiredModel> {
        p.into_iter()
            .flat_map(|p| &p.retired_models)
            .map(|r| (r.workload(), r.clone()))
            .collect()
    };
    for (workload, before, after) in pairs(&notes(b), &notes(h)) {
        let Some(how) = how(before, after) else {
            continue;
        };
        out.push(Change::RetiredModelNoted {
            cluster: cluster.clone(),
            workload,
            how,
        });
    }
    let former = |p: Option<&Platform>| -> BTreeMap<(WorkloadRef, Caller), FormerCaller> {
        p.into_iter()
            .flat_map(|p| &p.former_callers)
            .map(|f| ((f.workload(), f.caller.clone()), f.clone()))
            .collect()
    };
    for ((workload, caller), before, after) in pairs(&former(b), &former(h)) {
        let Some(how) = how(before, after) else {
            continue;
        };
        out.push(Change::FormerCallerNoted {
            cluster: cluster.clone(),
            workload,
            caller,
            how,
        });
    }
    let by_name = |p: Option<&Platform>| -> BTreeMap<Name, Component> {
        p.map(|p| {
            p.components
                .iter()
                .map(|c| (c.name.clone(), c.clone()))
                .collect()
        })
        .unwrap_or_default()
    };
    let (bc, hc) = (by_name(b), by_name(h));
    for (component, b, h) in pairs(&bc, &hc) {
        let cluster = cluster.clone();
        match (b, h) {
            (None, Some(h)) => out.push(Change::ComponentInstalled {
                cluster,
                component,
                pack: h.pack.clone(),
                version: h.version.clone(),
                opens: h.change.as_ref().map(|c| (c.phase, c.step.clone())),
            }),
            (Some(b), None) => out.push(Change::ComponentRemoved {
                cluster,
                component,
                pack: b.pack.clone(),
            }),
            // Another pack under the same name is a swap, never a note: what
            // the old pack installed goes, and the new pack comes as a
            // component new on the platform, each of its steps judged by its
            // own class and undo.
            (Some(b), Some(h)) if b.pack != h.pack => {
                out.push(Change::ComponentRemoved {
                    cluster: cluster.clone(),
                    component: component.clone(),
                    pack: b.pack.clone(),
                });
                out.push(Change::ComponentInstalled {
                    cluster,
                    component,
                    pack: h.pack.clone(),
                    version: h.version.clone(),
                    opens: h.change.as_ref().map(|c| (c.phase, c.step.clone())),
                });
            }
            (Some(b), Some(h)) => {
                if b.version != h.version {
                    out.push(Change::ComponentMoved {
                        cluster: cluster.clone(),
                        component: component.clone(),
                        pack: h.pack.clone(),
                        from: b.version.clone(),
                        to: h.version.clone(),
                    });
                }
                if b.parameters != h.parameters {
                    // One change for each parameter, so that each is judged
                    // by its own class, as the charter answers for it.
                    let keys: BTreeSet<&String> =
                        b.parameters.keys().chain(h.parameters.keys()).collect();
                    for parameter in keys
                        .into_iter()
                        .filter(|k| b.parameters.get(*k) != h.parameters.get(*k))
                    {
                        out.push(Change::ComponentReconfigured {
                            cluster: cluster.clone(),
                            component: component.clone(),
                            pack: h.pack.clone(),
                            parameters: vec![parameter.clone()],
                        });
                    }
                }
                // Opening a change at a step, moving to the next, or running
                // the step under way again, which takes its Jobs out of the
                // tree and brings them back, is judged by that step. So is
                // going on to another version, or in another change, at the
                // same step. The marker's other fields stay notes.
                let stepped = h.change.as_ref().filter(|now| {
                    b.change.as_ref().is_none_or(|before| {
                        before.step != now.step
                            || before.phase != now.phase
                            || before.rerun != now.rerun
                            || before.target != now.target
                            || before.entry != now.entry
                    })
                });
                if let Some(now) = stepped {
                    out.push(Change::ComponentStepped {
                        cluster: cluster.clone(),
                        component: component.clone(),
                        pack: h.pack.clone(),
                        phase: now.phase,
                        step: now.step.clone(),
                    });
                }
                let marker_only_stepped = match (&b.change, &h.change) {
                    (Some(before), Some(now)) => {
                        let mut moved = before.clone();
                        moved.step = now.step.clone();
                        moved.phase = now.phase;
                        moved.rerun = now.rerun;
                        moved.target = now.target.clone();
                        moved.entry = now.entry.clone();
                        &moved == now
                    }
                    // A marker that opens is the step's change.
                    (None, Some(_)) => true,
                    _ => false,
                };
                let noted: Vec<String> = changed_fields(b, h, &[])
                    .into_iter()
                    .filter(|f| !matches!(f.as_str(), "version" | "parameters" | "name" | "pack"))
                    .filter(|f| !(f == "change" && marker_only_stepped))
                    .collect();
                if !noted.is_empty() {
                    let mut fields = noted;
                    fields.sort();
                    out.push(Change::ComponentNoted {
                        cluster,
                        component,
                        fields,
                    });
                }
            }
            (None, None) => {}
        }
    }
}
