// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Each change gets the part of the record it touches, a class and an undo
//! kind. The class decides which row of the charter's authority table
//! applies, and the undo kind who may let Tenir make it alone. A component
//! new on the platform is judged as an install, and as each step its head
//! brings, so that no step it renders goes unjudged.

use std::collections::BTreeSet;

use tenir_record::layout::RecordPath;
use tenir_record::platform::Phase;
use tenir_record::values::WorkloadRef;
use tenir_record::{ChangeClass, Id, Name, UndoKind};

use crate::change::Change;

/// What Tenir knows about each component, from its pack. Every call names the
/// component's pack.
pub trait PackIndex {
    /// The class and undo kind of moving a component between two versions.
    fn movement(&self, pack: &str, from: &str, to: &str) -> (ChangeClass, UndoKind);
    /// How the first install of a component is undone.
    fn install_undo(&self, pack: &str) -> UndoKind;
    /// How the removal of a component is undone.
    fn removal_undo(&self, pack: &str) -> UndoKind;
    /// The class and undo kind of changing one of a component's parameters.
    fn reconfiguration(&self, pack: &str, parameter: &str) -> (ChangeClass, UndoKind);
    /// The class and undo kind of one step of a change: an unknown step is
    /// judged as the strictest.
    fn step(&self, pack: &str, phase: Phase, step: &str) -> (ChangeClass, UndoKind);
    /// A pack's steps of one phase, in their order; for an upgrade, every
    /// step the pack names, whatever versions it moves between. Empty for a
    /// pack this release does not carry.
    fn steps(&self, pack: &str, phase: Phase) -> Vec<Name>;
    /// The upgrade step that a settings change of the pack goes through
    /// when it pauses the schedules, at the version its component is at:
    /// the keeper writes that marker for the worker pool alone, at its
    /// first upgrade step. `None` for every other pack, whose settings
    /// change carries no marker.
    fn settings_step(&self, pack: &str) -> Option<Name>;
}

/// The part of the record a change touches, which decides whose rules apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subject {
    Charter {
        cluster: Name,
    },
    Workload {
        workload: WorkloadRef,
    },
    Decision {
        id: Id,
    },
    Changelog {
        cluster: Name,
    },
    /// `platform.yaml`: what Tenir assembled.
    Platform {
        cluster: Name,
    },
    /// Tenir's own bookkeeping in `platform.yaml`, such as a component's reason.
    PlatformNote {
        cluster: Name,
    },
    /// A first build opening or ending in `platform.yaml`.
    Build {
        cluster: Name,
    },
    Generated {
        cluster: Name,
    },
    Patch {
        cluster: Name,
    },
    /// The gate's workflow or the owners file.
    Gate,
    Readme,
    /// A path outside the record; `workflow` when it is under `.github/`.
    Outside {
        workflow: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classified {
    pub change: Change,
    pub subject: Subject,
    pub class: Option<ChangeClass>,
    pub undo: Option<UndoKind>,
}

impl Classified {
    /// Whether `path` is one of the files that this change is read from. A
    /// change that names no file is at none.
    pub(crate) fn is_at(&self, path: &str) -> bool {
        let file = |of: RecordPath| of.to_string() == path;
        match (&self.subject, &self.change) {
            (Subject::Workload { workload }, _) => {
                path.starts_with(&format!("workloads/{workload}/"))
            }
            (Subject::Charter { cluster }, _) => file(RecordPath::Charter {
                cluster: cluster.clone(),
            }),
            (Subject::Decision { id }, _) => file(RecordPath::Decision { id: id.clone() }),
            (
                Subject::Platform { cluster }
                | Subject::PlatformNote { cluster }
                | Subject::Build { cluster },
                _,
            ) => file(RecordPath::Platform {
                cluster: cluster.clone(),
            }),
            (
                _,
                Change::ChangelogAdded { cluster, entry }
                | Change::ChangelogGrew { cluster, entry }
                | Change::ChangelogRewritten { cluster, entry, .. }
                | Change::ChangelogRemoved { cluster, entry },
            ) => file(RecordPath::ChangelogEntry {
                cluster: cluster.clone(),
                entry: entry.clone(),
            }),
            (
                _,
                Change::Patch {
                    cluster, file: at, ..
                },
            ) => file(RecordPath::Patch {
                cluster: cluster.clone(),
                file: at.clone(),
            }),
            (_, Change::Readme { .. }) => file(RecordPath::Readme),
            (
                _,
                Change::Generated { path: at, .. }
                | Change::Gate { path: at, .. }
                | Change::Outside { path: at, .. },
            ) => at == path,
            _ => false,
        }
    }
}

/// Whether a field of a workload's file is the size that Tenir may change by
/// itself: the whole allocation of a task or an agent, and the CPU and memory
/// of one copy of a service, whose `atOnce` is its team's.
fn is_a_size(field: &str) -> bool {
    matches!(field, "allocation" | "allocation.cpu" | "allocation.memory")
}

/// Classifies every change. A component installed in the same change set as
/// another is removed on the same cluster is a swap. A component new on the
/// platform is followed by a step change for each step its head brings.
pub fn classify(changes: &[Change], packs: &dyn PackIndex) -> Vec<Classified> {
    let swapping: BTreeSet<&Name> = changes
        .iter()
        .filter_map(|c| match c {
            Change::ComponentInstalled { cluster, .. } => Some(cluster),
            _ => None,
        })
        .filter(|cluster| {
            changes
                .iter()
                .any(|c| matches!(c, Change::ComponentRemoved { cluster: other, .. } if other == *cluster))
        })
        .collect();

    changes
        .iter()
        .flat_map(|change| {
            let steps = match change {
                Change::ComponentInstalled {
                    cluster,
                    component,
                    pack,
                    opens,
                    ..
                } => brought_steps(cluster, component, pack, opens.as_ref(), packs),
                _ => Vec::new(),
            };
            std::iter::once(change.clone()).chain(steps)
        })
        .map(|change| {
            let (subject, class, undo) = match &change {
                Change::CharterAdded { cluster }
                | Change::CharterChanged { cluster, .. }
                | Change::CharterRemoved { cluster } => (
                    Subject::Charter {
                        cluster: cluster.clone(),
                    },
                    None,
                    Some(UndoKind::Revert),
                ),
                Change::WorkloadDeclared { workload } => (
                    Subject::Workload {
                        workload: workload.clone(),
                    },
                    Some(ChangeClass::WorkloadNewVersion),
                    Some(UndoKind::Revert),
                ),
                Change::WorkloadChanged { workload, fields } => {
                    let class = if fields.iter().all(|f| is_a_size(f)) {
                        ChangeClass::WorkloadSameVersion
                    } else {
                        ChangeClass::WorkloadNewVersion
                    };
                    (
                        Subject::Workload {
                            workload: workload.clone(),
                        },
                        Some(class),
                        Some(UndoKind::Revert),
                    )
                }
                Change::WorkloadRemoved { workload } => (
                    Subject::Workload {
                        workload: workload.clone(),
                    },
                    Some(ChangeClass::WorkloadNewVersion),
                    Some(UndoKind::Revert),
                ),
                Change::DecisionOpened { id }
                | Change::DecisionAnswered { id }
                | Change::DecisionWithdrawn { id }
                | Change::DecisionRewritten { id, .. }
                | Change::DecisionRemoved { id } => {
                    (Subject::Decision { id: id.clone() }, None, None)
                }
                Change::ChangelogAdded { cluster, .. }
                | Change::ChangelogGrew { cluster, .. }
                | Change::ChangelogRewritten { cluster, .. }
                | Change::ChangelogRemoved { cluster, .. } => (
                    Subject::Changelog {
                        cluster: cluster.clone(),
                    },
                    None,
                    None,
                ),
                // An agent tried before it serves lets its callers in: no
                // class of the charter's authority table, since nothing is
                // placed that was not placed with the charter's approval;
                // the entry loses its mark alone, which the placement rules
                // hold it to. A model whose files are fetched, and one that
                // passed its proof, are the same, and so is one that runs more
                // copies or fewer of what was accepted. So are the steps of a
                // service's versions and the bounds of its copies. The note of
                // a model that was retired, or of a caller it dropped, places
                // nothing at all.
                Change::PlatformAdded { cluster }
                | Change::ComponentNoted { cluster, .. }
                | Change::AgentServes { cluster, .. }
                | Change::AgentVersionServes { cluster, .. }
                | Change::AgentVersionDropped { cluster, .. }
                | Change::ModelFetched { cluster, .. }
                | Change::ModelServes { cluster, .. }
                | Change::ModelMovesOn { cluster, .. }
                | Change::ModelCopies { cluster, .. }
                | Change::ModelTakenBack { cluster, .. }
                | Change::ModelVersionDropped { cluster, .. }
                | Change::ServiceRaised { cluster, .. }
                | Change::ServiceServes { cluster, .. }
                | Change::ServiceVersionEnded { cluster, .. }
                | Change::ServiceNoted { cluster, .. }
                | Change::RetiredModelNoted { cluster, .. }
                | Change::FormerCallerNoted { cluster, .. } => (
                    Subject::PlatformNote {
                        cluster: cluster.clone(),
                    },
                    None,
                    None,
                ),
                Change::BuildOpened { cluster, .. } | Change::BuildEnded { cluster, .. } => (
                    Subject::Build {
                        cluster: cluster.clone(),
                    },
                    None,
                    None,
                ),
                Change::PlatformRemoved { cluster } => (
                    Subject::Platform {
                        cluster: cluster.clone(),
                    },
                    Some(ChangeClass::PlatformRemove),
                    Some(UndoKind::None),
                ),
                Change::ReleaseMoved { cluster, .. } => (
                    Subject::Platform {
                        cluster: cluster.clone(),
                    },
                    Some(ChangeClass::PlatformUpgrade),
                    Some(UndoKind::Restore),
                ),
                Change::ComponentInstalled { cluster, pack, .. } => {
                    let class = if swapping.contains(cluster) {
                        ChangeClass::PlatformSwap
                    } else {
                        ChangeClass::PlatformInstall
                    };
                    (
                        Subject::Platform {
                            cluster: cluster.clone(),
                        },
                        Some(class),
                        Some(packs.install_undo(pack.as_str())),
                    )
                }
                Change::ComponentMoved {
                    cluster,
                    pack,
                    from,
                    to,
                    ..
                } => {
                    let (class, undo) = packs.movement(pack.as_str(), from, to);
                    (
                        Subject::Platform {
                            cluster: cluster.clone(),
                        },
                        Some(class),
                        Some(undo),
                    )
                }
                Change::ComponentStepped {
                    cluster,
                    pack,
                    phase,
                    step,
                    ..
                } => {
                    let (class, undo) = packs.step(pack.as_str(), *phase, step.as_str());
                    (
                        Subject::Platform {
                            cluster: cluster.clone(),
                        },
                        Some(class),
                        Some(undo),
                    )
                }
                Change::ComponentReconfigured {
                    cluster,
                    pack,
                    parameters,
                    ..
                } => {
                    // The strictest of the parameters' classes decides.
                    let (class, undo) = parameters
                        .iter()
                        .map(|p| packs.reconfiguration(pack.as_str(), p))
                        .max_by_key(|(class, undo)| (strictness(*undo), *class))
                        .unwrap_or((ChangeClass::PlatformPatch, UndoKind::Revert));
                    (
                        Subject::Platform {
                            cluster: cluster.clone(),
                        },
                        Some(class),
                        Some(undo),
                    )
                }
                Change::WorkloadPlaced {
                    cluster, new_team, ..
                } => (
                    Subject::Platform {
                        cluster: cluster.clone(),
                    },
                    // A new team brings its namespace, quota and access on
                    // the system path; otherwise Tenir deploys what was accepted.
                    Some(if *new_team {
                        ChangeClass::Team
                    } else {
                        ChangeClass::WorkloadSameVersion
                    }),
                    Some(UndoKind::Revert),
                ),
                Change::WorkloadReplaced { cluster, .. }
                | Change::WorkloadUnplaced { cluster, .. } => (
                    Subject::Platform {
                        cluster: cluster.clone(),
                    },
                    Some(ChangeClass::WorkloadSameVersion),
                    Some(UndoKind::Revert),
                ),
                Change::ComponentRemoved { cluster, pack, .. } => {
                    let class = if swapping.contains(cluster) {
                        ChangeClass::PlatformSwap
                    } else {
                        ChangeClass::PlatformRemove
                    };
                    (
                        Subject::Platform {
                            cluster: cluster.clone(),
                        },
                        Some(class),
                        Some(packs.removal_undo(pack.as_str())),
                    )
                }
                Change::Generated { path, .. } => {
                    let cluster = match RecordPath::parse(path) {
                        Ok(p) => p.cluster().cloned(),
                        Err(_) => None,
                    };
                    match cluster {
                        Some(cluster) => (Subject::Generated { cluster }, None, None),
                        None => (Subject::Outside { workflow: false }, None, None),
                    }
                }
                Change::Patch { cluster, .. } => (
                    Subject::Patch {
                        cluster: cluster.clone(),
                    },
                    None,
                    Some(UndoKind::Revert),
                ),
                Change::Gate { .. } => (Subject::Gate, None, Some(UndoKind::Revert)),
                Change::Readme { .. } => (Subject::Readme, None, Some(UndoKind::Revert)),
                Change::Outside { path, .. } => (
                    Subject::Outside {
                        workflow: path.starts_with(".github/"),
                    },
                    None,
                    None,
                ),
            };
            Classified {
                change,
                subject,
                class,
                undo,
            }
        })
        .collect()
}

/// The steps that the head of a component new on the platform brings, as
/// the renderer renders them: its install steps up to the one its change
/// opens at, or all of them when it opens none; and for an upgrade or a
/// removal, every install step and that phase's steps up to the one it
/// opens at. A step that its pack does not name stays, and is judged as
/// the strictest.
fn brought_steps(
    cluster: &Name,
    component: &Name,
    pack: &Name,
    opens: Option<&(Phase, Name)>,
    packs: &dyn PackIndex,
) -> Vec<Change> {
    let up_to = |phase: Phase, at: Option<&Name>| -> Vec<(Phase, Name)> {
        let all = packs.steps(pack.as_str(), phase);
        let end = at.and_then(|at| all.iter().position(|s| s == at));
        let mut steps: Vec<(Phase, Name)> = match end {
            Some(end) => all[..=end].to_vec(),
            None => all,
        }
        .into_iter()
        .map(|step| (phase, step))
        .collect();
        if let Some(at) = at
            && !steps.iter().any(|(_, s)| s == at)
        {
            steps.push((phase, at.clone()));
        }
        steps
    };
    let mut steps = match opens {
        Some((Phase::Install, at)) => up_to(Phase::Install, Some(at)),
        _ => up_to(Phase::Install, None),
    };
    if let Some((phase @ (Phase::Upgrade | Phase::Remove), at)) = opens {
        steps.extend(up_to(*phase, Some(at)));
    }
    steps
        .into_iter()
        .map(|(phase, step)| Change::ComponentStepped {
            cluster: cluster.clone(),
            component: component.clone(),
            pack: pack.clone(),
            phase,
            step,
        })
        .collect()
}

/// Orders undo kinds from the easiest to undo to the hardest.
pub fn strictness(undo: UndoKind) -> u8 {
    match undo {
        UndoKind::Revert => 0,
        UndoKind::Restore => 1,
        UndoKind::None => 2,
    }
}
