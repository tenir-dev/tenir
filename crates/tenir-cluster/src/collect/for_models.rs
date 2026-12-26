// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a model asks of the nodes, from the same lists of nodes and pods as
//! the rest: each node's labels and GPUs, what its system pods request, and
//! the DaemonSets that run, a network plugin among them.

use std::collections::{BTreeMap, BTreeSet};

use k8s_openapi::api::core::v1::{Container, Node, Pod};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use serde::{Deserialize, Serialize};
use tenir_record::values;

use super::{Requests, requests};

/// The resource that NVIDIA's device plugin gives a node for its GPUs.
const GPU: &str = "nvidia.com/gpu";
const SYSTEM: &str = "kube-system";
/// Where GKE says which driver a node has: annotations, and not labels.
const GKE_DRIVER: &str = "cloud.google.com/cuda.driver-version.";

/// What a model asks of one node.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeForModels {
    pub labels: BTreeMap<String, String>,
    /// GKE's annotations with the version of the node's driver, and no other.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub annotations: BTreeMap<String, String>,
    /// How many `nvidia.com/gpu` the node reports as allocatable.
    pub gpus: u64,
    /// What the node's system pods request. `None` when the pods could not
    /// be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<Requests>,
    /// What all its pods request. `None` when the pods could not be read, and
    /// in observations saved before this was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested: Option<Requests>,
    /// How many of its GPUs pods hold. `None` when the pods could not be
    /// read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpus_taken: Option<u64>,
}

/// A DaemonSet that has a running pod, with its containers' images.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningDaemonSet {
    pub namespace: String,
    pub name: String,
    pub images: Vec<String>,
}

pub(super) fn node(node: &Node) -> NodeForModels {
    let allocatable = node.status.as_ref().and_then(|s| s.allocatable.as_ref());
    let annotations = node.metadata.annotations.iter().flatten();
    NodeForModels {
        labels: node.metadata.labels.clone().unwrap_or_default(),
        annotations: annotations
            .filter(|(key, _)| key.starts_with(GKE_DRIVER))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        gpus: allocatable.map_or(0, gpus),
        system: None,
        requested: None,
        gpus_taken: None,
    }
}

/// Fills in what the pods of the node `name` say of it.
pub(super) fn with_pods(read: &mut NodeForModels, name: &str, pods: &[Pod]) {
    let here: Vec<&Pod> = pods
        .iter()
        .filter(|pod| pod.spec.as_ref().and_then(|s| s.node_name.as_deref()) == Some(name))
        .collect();
    read.system = Some(system(&here));
    let all: Vec<Pod> = here.iter().map(|&pod| pod.clone()).collect();
    read.requested = Some(requests(&all));
    read.gpus_taken = Some(here.iter().map(|pod| gpus_of(pod)).sum());
}

fn gpus(amounts: &BTreeMap<String, Quantity>) -> u64 {
    amounts
        .get(GPU)
        .and_then(|gpus| values::Quantity::parse(&gpus.0).ok())
        .map_or(0, |gpus| {
            u64::try_from(gpus.millis() / 1000).unwrap_or(u64::MAX)
        })
}

/// The GPUs that a pod holds: its containers' together, or an init
/// container's, whichever is more.
fn gpus_of(pod: &Pod) -> u64 {
    let Some(spec) = &pod.spec else { return 0 };
    let asked = |c: &Container| {
        let requests = c.resources.as_ref().and_then(|r| r.requests.as_ref());
        requests.map_or(0, gpus)
    };
    let init = spec.init_containers.iter().flatten().map(asked).max();
    let containers: u64 = spec.containers.iter().map(asked).sum();
    containers.max(init.unwrap_or(0))
}

/// The kind and name of what a pod belongs to.
fn owner(pod: &Pod) -> Option<(&str, &str)> {
    let owners = pod.metadata.owner_references.as_ref()?;
    let owner = owners.iter().find(|o| o.controller == Some(true));
    owner
        .or(owners.first())
        .map(|o| (o.kind.as_str(), o.name.as_str()))
}

/// What a node's system pods request, of the pods `here`: a DaemonSet's, the
/// node's own, and those in `kube-system`.
fn system(here: &[&Pod]) -> Requests {
    let system: Vec<Pod> = here
        .iter()
        .filter(|pod| {
            pod.metadata.namespace.as_deref() == Some(SYSTEM)
                || matches!(owner(pod), Some(("DaemonSet" | "Node", _)))
        })
        .map(|&pod| pod.clone())
        .collect();
    requests(&system)
}

pub(super) fn daemon_sets(pods: &[Pod]) -> Vec<RunningDaemonSet> {
    let running = pods
        .iter()
        .filter(|pod| pod.status.as_ref().and_then(|s| s.phase.as_deref()) == Some("Running"));
    let found: BTreeSet<RunningDaemonSet> = running
        .filter_map(|pod| {
            let (_, name) = owner(pod).filter(|(kind, _)| *kind == "DaemonSet")?;
            Some(RunningDaemonSet {
                namespace: pod.metadata.namespace.clone()?,
                name: name.to_owned(),
                images: pod
                    .spec
                    .iter()
                    .flat_map(|spec| &spec.containers)
                    .filter_map(|c| c.image.clone())
                    .collect(),
            })
        })
        .collect();
    found.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn pod(namespace: &str, node: &str, owner: (&str, &str), phase: &str) -> Pod {
        serde_json::from_value(json!({
            "metadata": {
                "namespace": namespace,
                "ownerReferences": [{
                    "apiVersion": "v1", "kind": owner.0, "name": owner.1, "uid": "u", "controller": true,
                }],
            },
            "spec": {
                "nodeName": node,
                "containers": [{
                    "name": "c", "image": "example.com/image:v1",
                    "resources": { "requests": { "cpu": "100m", "memory": "64Mi" } },
                }],
            },
            "status": { "phase": phase },
        }))
        .unwrap()
    }

    #[test]
    fn a_node_s_labels_and_gpus_are_read() {
        let read = node(
            &serde_json::from_value(json!({
                "metadata": {
                    "name": "gpu-1",
                    "labels": { "pool": "gpu" },
                    "annotations": {
                        "cloud.google.com/cuda.driver-version.full": "580.126.20",
                        "node.alpha.kubernetes.io/ttl": "0",
                    },
                },
                "status": { "allocatable": { "cpu": "8", "nvidia.com/gpu": "2" } },
            }))
            .unwrap(),
        );
        assert_eq!((read.gpus, read.labels["pool"].as_str()), (2, "gpu"));
        assert_eq!(read.annotations.len(), 1, "{read:?}");
        assert_eq!(node(&Node::default()).gpus, 0);
    }

    /// A team's own pods on a node may move: its system pods stay.
    #[test]
    fn a_node_s_system_pods_are_told_from_the_rest() {
        let mut pods = [
            pod("gpu-operator", "gpu-1", ("DaemonSet", "plugin"), "Running"),
            pod("kube-system", "gpu-1", ("ReplicaSet", "dns"), "Running"),
            pod("etcd", "gpu-1", ("Node", "gpu-1"), "Running"),
            pod("acme", "gpu-1", ("ReplicaSet", "web"), "Running"),
            pod("kube-system", "gpu-2", ("DaemonSet", "cilium"), "Running"),
        ];
        // A model's pod, which holds two of its GPUs.
        let requests = json!({ "cpu": "6", GPU: "2" });
        pods[3].spec.as_mut().unwrap().containers[0].resources =
            serde_json::from_value(json!({ "requests": requests })).unwrap();
        let mut read = NodeForModels::default();
        with_pods(&mut read, "gpu-1", &pods);
        let asked = read.system.expect("the pods");
        assert_eq!((asked.pods, asked.cpu_millis), (3, 300));
        let all = read.requested.expect("the pods");
        assert_eq!((all.pods, all.cpu_millis), (4, 6_300));
        assert_eq!(read.gpus_taken, Some(2));
        with_pods(&mut read, "gpu-2", &pods);
        assert_eq!(read.gpus_taken, Some(0));
    }

    #[test]
    fn a_daemon_set_is_named_once_and_only_when_it_runs() {
        let pods = [
            pod("kube-system", "a", ("DaemonSet", "cilium"), "Running"),
            pod("kube-system", "b", ("DaemonSet", "cilium"), "Running"),
            pod("kube-system", "a", ("DaemonSet", "calico-node"), "Pending"),
            pod("acme", "a", ("ReplicaSet", "web"), "Running"),
        ];
        let found = daemon_sets(&pods);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].name, "cilium");
        assert_eq!(found[0].images, ["example.com/image:v1"]);
    }
}
