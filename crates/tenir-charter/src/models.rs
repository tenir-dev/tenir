// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Models are not ready: the record can say what a model is, and nothing
//! serves one yet. [`SERVED`] is the one switch for them, and turns on once
//! something does.

use tenir_record::charter::WorkloadType;
use tenir_record::{RecordError, RecordPath, Snapshot};

/// Whether this build serves models. While it does not, the gate refuses
/// every model ([`refusals`]), and a charter that allows models plans none of
/// the packs they run on, nor copies their images: no release installs what
/// it then refuses to use. `tenir_packs::needs` reads it for all of these.
pub const SERVED: bool = false;

/// What Tenir says of a model until it serves one.
pub const NOT_READY: &str =
    "models are not ready in this build of Tenir: leave it out of this change";

/// One error for each file of `head` that asks for a model, a workload that
/// is one and a platform that places one or notes a retired one, unless models
/// are [`SERVED`].
pub fn refusals(head: &Snapshot) -> Vec<RecordError> {
    if SERVED {
        return Vec::new();
    }
    let workloads = head
        .workloads
        .iter()
        .filter(|(_, dir)| match dir.workload.workload_type {
            WorkloadType::Model => true,
            WorkloadType::Task | WorkloadType::Agent | WorkloadType::Service => false,
        })
        .map(|(w, _)| {
            let path = RecordPath::Workload {
                team: w.team.clone(),
                name: w.name.clone(),
            };
            (path, "type")
        });
    let platforms = head.platforms.iter().flat_map(|(cluster, platform)| {
        [
            ("models", platform.models.is_empty()),
            ("retiredModels", platform.retired_models.is_empty()),
            ("formerCallers", platform.former_callers.is_empty()),
        ]
        .into_iter()
        .filter(|(_, none)| !none)
        .map(|(field, _)| {
            let path = RecordPath::Platform {
                cluster: cluster.clone(),
            };
            (path, field)
        })
    });
    workloads
        .chain(platforms)
        .map(|(path, field)| RecordError {
            path: path.to_string(),
            field: field.to_owned(),
            message: NOT_READY.to_owned(),
        })
        .collect()
}
