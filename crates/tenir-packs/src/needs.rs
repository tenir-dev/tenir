// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Which components each type of workload needs on the cluster. The
//! planner installs and removes by this table, and the renderer asks it what a
//! placed workload stands on. Two lists in `tenir-keeper` repeat part of it and
//! change with it: `AGENTS_NEED` in `materialise.rs`, what an agent waits for
//! before it is placed, and `pool` in `trial.rs`, what a task's trial runs in.

use tenir_record::charter::WorkloadType;

use crate::index::WORKER_POOL;

pub const ARGO_CD: &str = "argo-cd";
pub const AGENT_SUBSTRATE: &str = "agent-substrate";
pub const AX: &str = "ax";
pub const DOOR: &str = "door";
pub const TENIR: &str = "tenir";

/// The packs that workloads of one type need besides Argo CD and Tenir,
/// which every type needs, in the order they install.
pub fn of(kind: WorkloadType) -> &'static [&'static str] {
    match kind {
        WorkloadType::Task => &[AGENT_SUBSTRATE, WORKER_POOL, AX],
        WorkloadType::Agent => &[AGENT_SUBSTRATE, WORKER_POOL, DOOR],
        // No pack of this release serves a model yet. The packs that do are
        // named here when they come.
        WorkloadType::Model => &[],
    }
}

/// The packs that leave the platform once no workload needs them, in the
/// order they leave. Argo CD and Tenir stay: they apply the record.
pub const REMOVED: &[&str] = &[AX, DOOR, WORKER_POOL, AGENT_SUBSTRATE];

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

    const TYPES: [WorkloadType; 3] = [WorkloadType::Task, WorkloadType::Agent, WorkloadType::Model];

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
        assert_eq!(Needs::of([WorkloadType::Model]).packs(), [ARGO_CD, TENIR]);
        assert_eq!(
            Needs::of(TYPES).packs(),
            [ARGO_CD, AGENT_SUBSTRATE, WORKER_POOL, AX, DOOR, TENIR]
        );
    }

    #[test]
    fn a_type_that_needs_no_pack_of_its_own_still_needs_argo_cd_and_tenir() {
        let table = |kind| match kind {
            WorkloadType::Task => of(kind),
            WorkloadType::Agent | WorkloadType::Model => &[],
        };
        let alone = Needs::by(table, [WorkloadType::Agent]);
        assert_eq!(alone.packs(), [ARGO_CD, TENIR]);
        assert!(!alone.contains(AGENT_SUBSTRATE));
        assert_eq!(
            Needs::by(table, [WorkloadType::Agent, WorkloadType::Task]),
            Needs::of([WorkloadType::Task])
        );
    }

    /// A pack that a type gains must also say when it leaves.
    #[test]
    fn every_pack_of_a_type_is_in_the_release_and_leaves_when_nothing_needs_it() {
        let index = crate::Index::builtin().unwrap();
        for kind in TYPES {
            for pack in of(kind) {
                assert!(REMOVED.contains(pack), "{kind}: {pack}");
            }
        }
        for pack in REMOVED.iter().chain(&[ARGO_CD, TENIR]) {
            assert!(index.get(pack).is_some(), "{pack}");
        }
        for pack in REMOVED {
            assert!(TYPES.iter().any(|kind| of(*kind).contains(pack)), "{pack}");
        }
    }
}
