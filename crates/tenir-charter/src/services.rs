// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Services are not ready: the record can say what a service is, and nothing
//! runs one yet. [`SERVED`] is the one switch for them, beside the models'
//! ([`crate::models`]), and turns on once something does.

use tenir_record::charter::WorkloadType;
use tenir_record::values::WorkloadRef;
use tenir_record::workload::Workload;
use tenir_record::{RecordError, RecordPath, Snapshot};

/// Whether this build runs services. While it does not, the gate refuses
/// every service ([`refusals`]).
pub const SERVED: bool = false;

/// What Tenir says of a service until it runs one.
pub const NOT_READY: &str =
    "services are not ready in this build of Tenir: leave it out of this change";

/// One error for each file of `head` that asks for a service, a workload that
/// is one and a platform that places one, unless services are [`SERVED`].
pub fn refusals(head: &Snapshot) -> Vec<RecordError> {
    if SERVED {
        return Vec::new();
    }
    let workloads = head
        .workloads
        .iter()
        .filter(|(_, dir)| match dir.workload.workload_type {
            WorkloadType::Service => true,
            WorkloadType::Task | WorkloadType::Agent | WorkloadType::Model => false,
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
        .filter(|(_, platform)| !platform.services.is_empty())
        .map(|(cluster, _)| {
            let path = RecordPath::Platform {
                cluster: cluster.clone(),
            };
            (path, "services")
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

/// Why `accepted` has no place in `list`, a list of the platform for another
/// type, if it is a service.
pub(crate) fn listed_elsewhere(w: &WorkloadRef, accepted: &Workload, list: &str) -> Option<String> {
    accepted.service.is_some().then(|| {
        format!(
            "places {w} under {list}, and its file is a service's: a service is placed under services"
        )
    })
}
