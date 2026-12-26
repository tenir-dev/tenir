// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Which components each type of workload needs on the cluster. The
//! planner installs and removes by this table, and the renderer asks it what a
//! placed workload stands on. Two lists in `tenir-keeper` repeat part of it and
//! change with it: `AGENTS_NEED` in `materialise.rs`, what an agent waits for
//! before it is placed, and `pool` in `trial.rs`, what a task's trial runs in.

use tenir_charter::models::SERVED;
use tenir_charter::services;
use tenir_record::charter::{Charter, WorkloadType};

use crate::index::{Index, WORKER_POOL};

pub const ARGO_CD: &str = "argo-cd";
pub const AGENT_SUBSTRATE: &str = "agent-substrate";
pub const AX: &str = "ax";
pub const DOOR: &str = "door";
pub const TENIR: &str = "tenir";
pub const CERT_MANAGER: &str = "cert-manager";
pub const KSERVE: &str = "kserve";
pub const MODEL_DOOR: &str = "model-door";
pub const PROMETHEUS: &str = "prometheus";
pub const KEDA: &str = "keda";

/// The packs that workloads of one type need besides Argo CD and Tenir,
/// which every type needs, in the order they install. A model needs none
/// until this build serves models ([`SERVED`]), and a service needs none at
/// all.
pub fn of(kind: WorkloadType) -> &'static [&'static str] {
    match kind {
        WorkloadType::Model if !SERVED => &[],
        WorkloadType::Task | WorkloadType::Agent | WorkloadType::Model | WorkloadType::Service => {
            as_if_models_were_served(kind)
        }
    }
}

/// The packs that [`of`] will give once this build serves models. A charter
/// that names a Prometheus of the cluster needs no [`PROMETHEUS`], models that
/// have one copy each need no [`KEDA`], and what the cluster already has of the
/// others is used: the planner says which.
#[doc(hidden)]
pub fn as_if_models_were_served(kind: WorkloadType) -> &'static [&'static str] {
    match kind {
        WorkloadType::Task => &[AGENT_SUBSTRATE, WORKER_POOL, AX],
        WorkloadType::Agent => &[AGENT_SUBSTRATE, WORKER_POOL, DOOR],
        WorkloadType::Model => &[CERT_MANAGER, KSERVE, MODEL_DOOR, PROMETHEUS, KEDA],
        // It runs on Kubernetes as it is.
        WorkloadType::Service => &[],
    }
}

/// Whether Argo CD gets what applies services on a cluster of `charter`: the
/// charter allows them, in a build that runs them.
pub fn applies_services(charter: &Charter) -> bool {
    let mut may_run = charter.may_run.iter();
    services::SERVED && may_run.any(|entry| entry.kind == WorkloadType::Service)
}

/// The packs that leave the platform once no workload needs them, in the
/// order they leave. Argo CD and Tenir stay: they apply the record.
pub const REMOVED: &[&str] = &[
    AX,
    DOOR,
    WORKER_POOL,
    AGENT_SUBSTRATE,
    KEDA,
    PROMETHEUS,
    MODEL_DOOR,
    KSERVE,
    CERT_MANAGER,
];

/// The packs of `index` that only models need: a cluster, or a registry, of
/// a charter that allows none has no use for them.
pub fn only_for_models(index: &Index) -> Vec<&'static str> {
    let others = [WorkloadType::Task, WorkloadType::Agent].map(as_if_models_were_served);
    as_if_models_were_served(WorkloadType::Model)
        .iter()
        .copied()
        .filter(|pack| index.get(pack).is_some())
        .filter(|pack| !others.iter().any(|packs| packs.contains(pack)))
        .collect()
}

/// What several types need together: Argo CD, then each type's packs in the
/// order of its list, each once, then Tenir. Nothing when there is no type.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Needs(Vec<&'static str>);

impl Needs {
    /// What the types in `kinds` need, by [`of`].
    pub fn of(kinds: impl IntoIterator<Item = WorkloadType>) -> Self {
        Self::by(of, kinds)
    }

    /// The same union through another table than [`of`].
    pub fn by(
        table: impl Fn(WorkloadType) -> &'static [&'static str],
        kinds: impl IntoIterator<Item = WorkloadType>,
    ) -> Self {
        let mut packs = Vec::new();
        for kind in kinds {
            if packs.is_empty() {
                packs.push(ARGO_CD);
            }
            for pack in table(kind) {
                if !packs.contains(pack) {
                    packs.push(pack);
                }
            }
        }
        if !packs.is_empty() {
            packs.push(TENIR);
        }
        Self(packs)
    }

    /// These needs without `pack`, which the cluster has already.
    pub fn but(mut self, pack: &str) -> Self {
        self.0.retain(|p| *p != pack);
        self
    }

    /// Whether some type needs `pack`.
    pub fn contains(&self, pack: &str) -> bool {
        self.0.contains(&pack)
    }

    /// Whether there is no type, so that nothing is needed.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The packs, by name.
    pub fn packs(&self) -> &[&'static str] {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TYPES: [WorkloadType; 4] = [
        WorkloadType::Task,
        WorkloadType::Agent,
        WorkloadType::Model,
        WorkloadType::Service,
    ];

    #[test]
    fn the_union_holds_each_pack_once_with_argo_cd_first_and_tenir_last() {
        assert!(Needs::of([]).is_empty());
        assert_eq!(
            Needs::of([WorkloadType::Task]).packs(),
            [ARGO_CD, AGENT_SUBSTRATE, WORKER_POOL, AX, TENIR]
        );
        assert_eq!(
            Needs::of([WorkloadType::Agent]).packs(),
            [ARGO_CD, AGENT_SUBSTRATE, WORKER_POOL, DOOR, TENIR]
        );
        assert_eq!(
            Needs::by(as_if_models_were_served, [WorkloadType::Model]).packs(),
            [
                ARGO_CD,
                CERT_MANAGER,
                KSERVE,
                MODEL_DOOR,
                PROMETHEUS,
                KEDA,
                TENIR
            ]
        );
        assert_eq!(
            Needs::by(as_if_models_were_served, TYPES).packs(),
            [
                ARGO_CD,
                AGENT_SUBSTRATE,
                WORKER_POOL,
                AX,
                DOOR,
                CERT_MANAGER,
                KSERVE,
                MODEL_DOOR,
                PROMETHEUS,
                KEDA,
                TENIR
            ]
        );
    }

    /// The one switch: no release installs KServe for models that the gate
    /// then refuses.
    #[test]
    fn a_model_needs_its_packs_only_in_a_build_that_serves_models() {
        for kind in TYPES {
            let expected = match kind {
                WorkloadType::Model if !SERVED => &[],
                _ => as_if_models_were_served(kind),
            };
            assert_eq!(of(kind), expected, "{kind}");
        }
    }

    #[test]
    fn what_only_models_need_is_what_no_other_type_does() {
        let index = crate::Index::builtin().unwrap();
        let only = only_for_models(&index);
        assert_eq!(only, [CERT_MANAGER, KSERVE, MODEL_DOOR, PROMETHEUS, KEDA]);
        assert!(only_for_models(&index.without(&only)).is_empty());
    }

    #[test]
    fn a_type_that_needs_no_pack_of_its_own_still_needs_argo_cd_and_tenir() {
        let alone = Needs::of([WorkloadType::Service]);
        assert_eq!(alone.packs(), [ARGO_CD, TENIR]);
        assert!(!alone.contains(AGENT_SUBSTRATE));
        assert_eq!(
            Needs::of([WorkloadType::Service, WorkloadType::Task]),
            Needs::of([WorkloadType::Task])
        );
    }

    /// A pack that a type gains must also say when it leaves.
    #[test]
    fn every_pack_of_a_type_is_in_the_release_and_leaves_when_nothing_needs_it() {
        let index = crate::Index::builtin().unwrap();
        for kind in TYPES {
            for pack in as_if_models_were_served(kind) {
                assert!(REMOVED.contains(pack), "{kind}: {pack}");
            }
        }
        for pack in REMOVED.iter().chain(&[ARGO_CD, TENIR]) {
            assert!(index.get(pack).is_some(), "{pack}");
        }
        for pack in REMOVED {
            let needed = |kind: &WorkloadType| as_if_models_were_served(*kind).contains(pack);
            assert!(TYPES.iter().any(needed), "{pack}");
        }
    }
}
