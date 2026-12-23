// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Models are not ready: the record can say what a model is, and nothing
//! serves one yet. This file, and the one call of [`refusals`], go once
//! something does.

use tenir_record::charter::WorkloadType;
use tenir_record::{RecordError, RecordPath, Snapshot};

/// What Tenir says of a model until it serves one.
pub const NOT_READY: &str =
    "models are not ready in this build of Tenir: leave it out of this change";

/// One error for each file of `head` that asks for a model: a workload that
/// is one, and a platform that places one.
pub fn refusals(head: &Snapshot) -> Vec<RecordError> {
    let workloads = head
        .workloads
        .iter()
        .filter(|(_, dir)| match dir.workload.workload_type {
            WorkloadType::Model => true,
            WorkloadType::Task | WorkloadType::Agent => false,
        })
        .map(|(w, _)| {
            let path = RecordPath::Workload {
                team: w.team.clone(),
                name: w.name.clone(),
            };
            (path, "type")
        });
    let platforms = head
        .platforms
        .iter()
        .filter(|(_, platform)| !platform.models.is_empty())
        .map(|(cluster, _)| {
            let path = RecordPath::Platform {
                cluster: cluster.clone(),
            };
            (path, "models")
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
