// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A service: a team's image that answers its callers over HTTP, on plain
//! Kubernetes objects. The keeper places one that a team accepted, proves it,
//! opens it to its callers, and says whether it is kept.
//!
//! On each tick it works out from the record and the cluster what each service
//! leads to (`leads`), and holds Tenir's open changes of services to that
//! (`moves`). A service that waits, or that the gate refuses, holds up
//! nothing else.
//!
//! What checks a service while it serves is a schedule in the cluster, which
//! goes on without Tenir. The keeper reads what its rounds came to
//! ([`rounds`]).

mod asked;
mod callees;
pub mod copies;
pub mod entry;
pub mod evidence;
mod leads;
mod moves;
pub mod on_cluster;
mod proofs;
pub mod rounds;
mod serves;
#[cfg(test)]
mod tests;
pub mod view;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sha2::{Digest, Sha256};
use tenir_githost::Revision;
use tenir_packs::Index;
use tenir_packs::needs::ARGO_CD;
use tenir_record::charter::WorkloadType;
use tenir_record::service::ServicePhase;
use tenir_record::values::WorkloadRef;
use tenir_record::{Name, Snapshot};

use crate::Keeper;
use crate::plan::Inputs;
use crate::state::{Views, WorkloadState, WorkloadView};
use leads::{Remembers, declared_words, gone_words};
use on_cluster::OnCluster;
use view::ServiceView;

/// What a change of a service is about, which its branch begins with. No other
/// workload's begins so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// It is placed, or its entry follows its file.
    Place,
    /// Its address leads to another version: at first to the one that passed.
    Switch,
    /// What its scenarios came to is recorded, and nothing else changes.
    Prove,
}

impl Kind {
    const ALL: [Self; 3] = [Self::Place, Self::Switch, Self::Prove];

    fn prefix(self) -> &'static str {
        match self {
            Self::Place => "place-service/",
            Self::Switch => "switch-service/",
            Self::Prove => "prove-service/",
        }
    }
}

/// Whether `rest`, the name of a branch after Tenir's prefix, is of a change
/// of a service.
pub(crate) fn of_a_service(rest: &str) -> bool {
    Kind::ALL.iter().any(|kind| rest.starts_with(kind.prefix()))
}

/// How a version is named to a person: by the first four digits of its id.
pub(crate) fn short(id: &str) -> &str {
    id.get(..4).unwrap_or(id)
}

/// The start of the hash of `of`, for the name of a branch.
fn digest_of(of: &impl serde::Serialize) -> String {
    let text = serde_json::to_string(of).unwrap_or_default();
    let hash = Sha256::digest(text.as_bytes());
    let bytes = hash.iter().take(6);
    bytes.map(|byte| format!("{byte:02x}")).collect()
}

/// What a tick found of a service, for its status.
#[derive(Debug, Clone)]
pub(crate) struct Said {
    /// What the record told then: once that is another, the words are old.
    by_record: String,
    state: WorkloadState,
    words: String,
    view: Option<ServiceView>,
}

/// Why nothing of a service reaches the cluster: Argo CD's application for them
/// is not as the others are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unapplied {
    /// Argo CD does not have it.
    Missing,
    /// The cluster does not let the keeper pin it.
    Unpinned,
}

/// The oldest Argo CD of a cluster's own that takes the services' application
/// as it is rendered.
const ARGO_CD_LEAST: &str = "3.2";

impl Unapplied {
    /// What that is, and what to do about it. An Argo CD of the cluster's own
    /// is not Tenir's to change, so ops apply there what `tenir install`
    /// prints.
    fn words(self, record: &Snapshot, cluster: &Name, packs: &Index, inputs: &Inputs) -> String {
        const NAME: &str = "tenir-services";
        let platform = record.platforms.get(cluster);
        let own = platform.and_then(|p| p.component(ARGO_CD));
        let what = match self {
            Self::Missing => "Argo CD has no application",
            Self::Unpinned => "Tenir may not pin Argo CD's application",
        };
        let Some(own) = own else {
            return format!(
                "{what} {NAME}, so no service can be placed. Ops run `tenir install --cluster {cluster} --repository {} --gitops argo-cd --charter charter/{cluster}.yaml`, and apply the project, the application and the Role tenir-keeper-pin that it prints. The cluster's Argo CD has to be {ARGO_CD_LEAST} or newer",
                inputs.record_repository
            );
        };
        let pinned = packs.get(ARGO_CD).map(|pack| pack.pin.version());
        match pinned.filter(|pinned| *pinned != own.version) {
            Some(pinned) => format!(
                "Argo CD waits at {}, and only {pinned} brings the application {NAME} as this release needs it. Argo CD's upgrade comes first",
                own.version
            ),
            None => format!(
                "{what} {NAME} yet. It comes with a change of Argo CD's settings, which Tenir makes itself"
            ),
        }
    }
}

/// The services that the keeper carries. All of it but the cluster is a cache
/// that a restart empties.
#[derive(Default)]
pub struct Services {
    /// Where they run. Without it, as in a build that runs no service, the
    /// keeper does nothing about them.
    pub on: Option<Arc<dyn OnCluster>>,
    remembers: Mutex<BTreeMap<WorkloadRef, Remembers>>,
    said: Mutex<BTreeMap<WorkloadRef, Said>>,
    /// Why Argo CD does not apply services, as the keeper last found when it
    /// pinned the applications.
    unapplied: Mutex<Option<Unapplied>>,
    /// The branches of changes of theirs that a person closed.
    declined: Mutex<BTreeSet<String>>,
    /// Whether nobody but Tenir pushed to an open change of theirs, by its
    /// number, for the head that it had then.
    ours: Mutex<BTreeMap<u64, (Revision, bool)>>,
    /// Whether this tick has looked at them.
    looked: AtomicBool,
    /// The record and the views of the last tick that read them, for one that
    /// ends before it reads anything, as while the scenarios of a task run.
    last: Mutex<Option<(Arc<Snapshot>, Views)>>,
}

impl Services {
    fn remembers(&self) -> MutexGuard<'_, BTreeMap<WorkloadRef, Remembers>> {
        self.remembers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn said(&self) -> MutexGuard<'_, BTreeMap<WorkloadRef, Said>> {
        self.said.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn unapplied(&self) -> Option<Unapplied> {
        let why = self.unapplied.lock();
        *why.unwrap_or_else(PoisonError::into_inner)
    }

    fn last(&self) -> MutexGuard<'_, Option<(Arc<Snapshot>, Views)>> {
        self.last.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn declined(&self) -> MutexGuard<'_, BTreeSet<String>> {
        self.declined.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ours(&self) -> MutexGuard<'_, BTreeMap<u64, (Revision, bool)>> {
        self.ours.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Argo CD applies services, or does not, and why.
    pub(crate) fn are_applied(&self, unapplied: Option<Unapplied>) {
        let mut why = self
            .unapplied
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *why = unapplied;
    }

    pub(crate) fn begins(&self) {
        self.looked.store(false, Ordering::Relaxed);
    }

    fn has_looked(&self) -> bool {
        self.looked.load(Ordering::Relaxed)
    }

    /// Says on each service's view where it is, in a build that runs services:
    /// what the keeper last found of it, as long as the record has it where it
    /// was then, and otherwise what the record alone tells.
    pub(crate) fn name(&self, views: &mut [WorkloadView], record: &Snapshot, cluster: &Name) {
        if self.on.is_none() {
            return;
        }
        let said = self.said();
        for view in views {
            let Ok(w) = WorkloadRef::parse(&view.workload) else {
                continue;
            };
            let Some((state, by_record)) = by_the_record(record, cluster, &w) else {
                continue;
            };
            match said.get(&w).filter(|said| said.by_record == by_record) {
                Some(said) => {
                    view.state = said.state;
                    view.because.clone_from(&said.words);
                    view.service.clone_from(&said.view);
                }
                None => {
                    view.state = state;
                    view.because = by_record;
                    view.service = None;
                }
            }
        }
    }
}

/// What the record alone tells of the service `w`: nothing for a workload that
/// is none, or that is nowhere.
fn by_the_record(
    record: &Snapshot,
    cluster: &Name,
    w: &WorkloadRef,
) -> Option<(WorkloadState, String)> {
    let platform = record.platforms.get(cluster);
    let mut services = platform.into_iter().flat_map(|p| &p.services);
    let placed = services.find(|s| s.workload == *w);
    let dir = record.workloads.get(w);
    let is_one = |dir: &&tenir_record::snapshot::WorkloadDir| {
        dir.workload.workload_type == WorkloadType::Service
    };
    let Some(dir) = dir.filter(is_one) else {
        return placed.map(|_| (WorkloadState::Retired, gone_words(cluster)));
    };
    let Some(service) = placed else {
        return Some(match declared_words(dir) {
            Some(misses) => (WorkloadState::Proposed, misses),
            None => (
                WorkloadState::Unmet,
                format!("accepted; Tenir is placing it on {cluster}"),
            ),
        });
    };
    let mut versions = service.versions.iter();
    let serves = versions.any(|v| v.phase == ServicePhase::Serving);
    Some((
        WorkloadState::Unmet,
        if serves {
            format!("open to its callers on {cluster}; Tenir has not looked at its copies yet")
        } else {
            format!("placed on {cluster}; its copies are starting")
        },
    ))
}

impl<H, S, G, C> Keeper<H, S, G, C> {
    /// The same keeper, carrying the services that the record accepts, on this
    /// cluster.
    #[must_use]
    pub fn with_services_on(mut self, on: Arc<dyn OnCluster>) -> Self {
        self.services.on = Some(on);
        self
    }

    /// Whether `branch` is of a change of a service.
    pub(crate) fn of_services(&self, branch: &str) -> bool {
        let rest = branch.strip_prefix(&self.branch_prefix);
        rest.is_some_and(of_a_service)
    }

    /// Whether the record has a service that is accepted or placed.
    pub(crate) fn has_services(&self, record: &Snapshot) -> bool {
        let platform = record.platforms.get(&self.cluster);
        self.services.on.is_some()
            && (platform.is_some_and(|p| !p.services.is_empty())
                || record.workloads.values().any(|dir| {
                    dir.workload.workload_type == WorkloadType::Service
                        && declared_words(dir).is_none()
                }))
    }
}
