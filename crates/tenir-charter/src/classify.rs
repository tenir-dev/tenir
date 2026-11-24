// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Each change gets the part of the record it touches, a class and an undo
//! kind. The class decides which row of the charter's authority table
//! applies, and the undo kind who may let Tenir make it alone.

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

/// Classifies every change. A component installed in the same change set as
/// another is removed on the same cluster is a swap.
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
        .map(|change| {
            let (subject, class, undo) = match change {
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
                    let class = if fields.iter().all(|f| f == "allocation") {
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
                Change::PlatformAdded { cluster } | Change::ComponentNoted { cluster, .. } => (
                    Subject::PlatformNote {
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
                change: change.clone(),
                subject,
                class,
                undo,
            }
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
