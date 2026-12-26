// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! By what the copies of a placed model follow its callers: the ScaledObject
//! that Tenir writes for the version that serves, and what lets KEDA act on it
//! in the namespace of a team's models.
//!
//! - KEDA scales the Deployment that KServe makes of the version. The version's
//!   own object says no number of copies then, and KServe leaves the
//!   Deployment's as it is.
//! - The number that it follows is of the calls that the version's servers work
//!   on and that wait in them, as each says itself, and what one copy held of
//!   them was measured by a proof ([`tenir_record::model::scaling`]).
//! - Prometheus without an answer is an error and never "no calls", and KEDA is
//!   told no number to fall back to: it then leaves the copies as they are.
//! - One copy more comes once that many were needed for [`UP_SECONDS`]. One goes
//!   at a time, after [`DOWN_SECONDS`] in which fewer would have done.

use serde_json::{Value, json};
use tenir_record::Platform;
use tenir_record::charter::Charter;
use tenir_record::model::{ModelScaling, ModelVersion, PlacedModel};

use super::model_door::{self, models_namespace, version_name};
use crate::needs::{KEDA, PROMETHEUS};

/// Where the pack `prometheus` answers. Its policy lets in the keeper's pods and
/// KEDA's operator, by their labels, and nobody else.
const OWN_PROMETHEUS: &str = "http://prometheus.tenir-prometheus.svc:9090";

/// How long fewer copies would have done before one goes, and how long after
/// that the next one may: as long as a copy that stops may take to end the
/// answers that it began.
pub const DOWN_SECONDS: u64 = model_door::STOP_MOST_SECONDS;

/// How long one copy more was needed before it comes: longer than a copy that
/// ended its last answers takes to leave Prometheus, which counts it as full
/// meanwhile ([`query`]).
pub const UP_SECONDS: u64 = 60;

/// How often KEDA looks at the trigger itself. Kubernetes asks it for the number
/// every 15 seconds beside that.
const POLL_SECONDS: u32 = 30;

/// How long after its last numbers a copy that does not answer Prometheus still
/// counts as one with all the calls that it can hold.
const SILENT_FOR: &str = "1d";

/// For how long Prometheus has not reached a copy before the status names it.
const UNREAD_FOR: &str = "5m";

/// The name of KEDA's kind, and the group and version of it that Tenir writes.
pub const KIND: &str = "ScaledObject";
pub const API_VERSION: &str = "keda.sh/v1alpha1";

/// The Prometheus that has the numbers of the models' servers: the one that the
/// charter names, or Tenir's own.
pub fn prometheus_address(charter: &Charter, platform: &Platform) -> Option<String> {
    let named = charter.must_reuse.prometheus.as_ref();
    let own = || {
        let is = platform.component(PROMETHEUS).is_some();
        is.then(|| OWN_PROMETHEUS.to_owned())
    };
    named.map(|at| at.as_str().to_owned()).or_else(own)
}

/// Whether the platform has Tenir's own KEDA, which needs a right in each
/// namespace of models. One that the cluster had came with its rights.
pub(super) fn own_keda(platform: &Platform) -> bool {
    platform.components.iter().any(|c| c.pack.as_str() == KEDA)
}

/// The Deployment that KServe makes of the version called `name`, whose copies
/// are counted.
pub fn deployment_of(name: &str) -> String {
    format!("{name}-kserve")
}

/// The HorizontalPodAutoscaler that KEDA makes of the ScaledObject of the
/// version called `name`. That one has the version's name, and not one that
/// KServe would give its own and deletes.
pub fn autoscaler_of(name: &str) -> String {
    format!("keda-hpa-{name}")
}

/// The labels by which Prometheus finds the numbers of a version's servers, as a
/// query has them.
pub fn series_of(model: &PlacedModel, version: &ModelVersion) -> String {
    format!(
        "{{namespace=\"{}\",version=\"{}\"}}",
        models_namespace(&model.team),
        version_name(model, version)
    )
}

/// How many calls the servers `of` have at a time: those that they work on, and
/// those that wait in them.
pub fn calls(of: &str) -> String {
    format!("sum(vllm:num_requests_running{of}) + sum(vllm:num_requests_waiting{of})")
}

/// The same on average over the `seconds` until the time that is asked for: what
/// a proof measures by the numbers that the trigger reads.
pub fn calls_over(of: &str, seconds: i64) -> String {
    let average = |metric: &str| format!("sum(avg_over_time({metric}{of}[{seconds}s]))");
    format!(
        "{} + {}",
        average("vllm:num_requests_running"),
        average("vllm:num_requests_waiting")
    )
}

/// How many calls the copies `of` a version had at a time at most over the last
/// [`DOWN_SECONDS`], counted as the trigger does. No answer while it has none now.
pub fn calls_lately(of: &str, calls_per_copy: u32) -> String {
    let now = query(of, calls_per_copy);
    format!("max_over_time(({now})[{DOWN_SECONDS}s:{POLL_SECONDS}s]) + 0 * ({now})")
}

/// The servers `of` a version that Prometheus does not reach, a series for each.
/// The version's router has the same labels, and another name.
pub fn unread(of: &str) -> String {
    let of = of.replace('}', ",pod!~\".+-router-.+\"}");
    format!("up{of} == 0 and max_over_time(up{of}[{UNREAD_FOR}]) == 0")
}

/// The query of the trigger. A server that does not answer Prometheus, and did
/// within [`SILENT_FOR`], is not one without calls: it counts for as many as one
/// more copy comes at. Without a number of any server the query has no answer.
fn query(of: &str, calls_per_copy: u32) -> String {
    let silent = format!(
        "count(up{of} == 0 and on (pod) count_over_time(vllm:num_requests_running{of}[{SILENT_FOR}]))"
    );
    format!("{} + {calls_per_copy} * ({silent} or vector(0))", calls(of))
}

/// The object that KEDA scales `version` by, which has `metadata`.
pub(super) fn object(
    model: &PlacedModel,
    version: &ModelVersion,
    scaling: &ModelScaling,
    prometheus: &str,
    metadata: &Value,
) -> Value {
    json!({
        "apiVersion": API_VERSION,
        "kind": KIND,
        "metadata": metadata,
        "spec": {
            "scaleTargetRef": {
                "apiVersion": "apps/v1",
                "kind": "Deployment",
                "name": deployment_of(&version_name(model, version)),
            },
            "pollingInterval": POLL_SECONDS,
            "minReplicaCount": scaling.least,
            "maxReplicaCount": version.replicas,
            "advanced": {
                // The copies stay as they are when this object goes.
                "restoreToOriginalReplicaCount": false,
                "horizontalPodAutoscalerConfig": { "behavior": {
                    "scaleUp": { "stabilizationWindowSeconds": UP_SECONDS },
                    "scaleDown": {
                        "stabilizationWindowSeconds": DOWN_SECONDS,
                        "policies": [{ "type": "Pods", "value": 1, "periodSeconds": DOWN_SECONDS }],
                    },
                } },
            },
            "triggers": [{
                "type": "prometheus",
                "metricType": "AverageValue",
                "metadata": {
                    "serverAddress": prometheus,
                    "query": query(&series_of(model, version), scaling.calls_per_copy),
                    "threshold": scaling.calls_per_copy.to_string(),
                    "ignoreNullValues": "false",
                },
            }],
        },
    })
}

/// The right of Tenir's own KEDA to act in a namespace of models, whose objects
/// have `metadata`.
pub(super) fn right(metadata: &Value) -> Value {
    json!({
        "apiVersion": "rbac.authorization.k8s.io/v1",
        "kind": "RoleBinding",
        "metadata": metadata,
        "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": RIGHT },
        "subjects": [{ "kind": "ServiceAccount", "name": "keda-operator", "namespace": KEDA }],
    })
}

/// The ClusterRole of the pack `keda` that says what it may do there, and the
/// name of its binding.
pub(super) const RIGHT: &str = "tenir-keda-models";

#[cfg(test)]
mod tests;
