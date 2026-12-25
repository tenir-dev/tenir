// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What preflight reads from a cluster. Every fact carries the request it came
//! from and when it was read, and says why when it could not be read.

pub mod for_models;
pub mod image;
mod quantity;

use std::collections::BTreeMap;
use std::fmt::Debug;

use jiff::Timestamp;
use k8s_openapi::api::apps::v1::{DaemonSet, Deployment, StatefulSet};
use k8s_openapi::api::core::v1::{Namespace, Node, Pod, PodSpec};
use k8s_openapi::api::storage::v1::StorageClass;
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use kube::api::ListParams;
use serde::{Deserialize, Serialize};

use crate::client::{Error, Reader};
use for_models::{NodeForModels, RunningDaemonSet};

/// One thing read from the cluster.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Fact<T> {
    /// The request it was read with, such as `GET /api/v1/nodes`.
    pub source: String,
    /// When it was read.
    pub at: Timestamp,
    #[serde(flatten)]
    pub reading: Reading<T>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Reading<T> {
    Value(T),
    /// Why it could not be read, such as `403 Forbidden: …`.
    Unread(String),
}

impl<T> Fact<T> {
    pub fn value(&self) -> Option<&T> {
        match &self.reading {
            Reading::Value(value) => Some(value),
            Reading::Unread(_) => None,
        }
    }
}

/// What the collectors look at beyond the fixed facts.
#[derive(Debug, Clone)]
pub struct Ask {
    /// The API groups whose resources the packs' requirements name.
    pub api_groups: Vec<String>,
    /// The namespaces whose workloads say what is installed.
    pub namespaces: Vec<String>,
    /// The namespaces whose pods' requests are told apart from the rest.
    pub pods_in: Vec<String>,
    /// Whether to keep what a model asks of the nodes too.
    pub for_models: bool,
}

impl Default for Ask {
    fn default() -> Self {
        Self {
            api_groups: vec!["certificates.k8s.io".to_owned()],
            namespaces: ["ate-system", "ax-system", "argocd", "flux-system"]
                .map(str::to_owned)
                .to_vec(),
            pods_in: Vec::new(),
            for_models: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Collection {
    pub server: Fact<Server>,
    pub api_groups: Fact<Vec<ApiGroup>>,
    /// The resources of each version of the groups that were asked about.
    pub api_resources: Vec<Fact<GroupResources>>,
    pub nodes: Fact<Vec<NodeInfo>>,
    /// What the pods that have not finished request.
    pub pod_requests: Fact<Requests>,
    /// Of those, what the pods of each namespace asked about request, their
    /// Jobs' left out. `None` when the pods could not be read, and in
    /// observations saved before this was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pods_in: Option<Vec<NamespaceRequests>>,
    /// The DaemonSets that run, where they were asked for. `None` when the
    /// pods could not be read, and in observations saved before this was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_sets: Option<Vec<RunningDaemonSet>>,
    pub storage_classes: Fact<Vec<StorageClassInfo>>,
    pub namespaces: Fact<Vec<NamespaceInfo>>,
    /// The names of the custom resource definitions, such as `workerpools.ate.dev`.
    pub crds: Fact<Vec<String>>,
    /// The workloads in each namespace that was asked about.
    pub installed: Vec<Fact<Installed>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub major: String,
    pub minor: String,
    pub git_version: String,
    pub platform: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiGroup {
    pub name: String,
    pub versions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupResources {
    pub group: String,
    pub version: String,
    /// The resources' plural names, without subresources.
    pub resources: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeInfo {
    pub name: String,
    pub architecture: String,
    pub kernel: String,
    pub os_image: String,
    pub kubelet: String,
    pub container_runtime: String,
    /// Such as `kind://docker/ax-e2e/ax-e2e-control-plane` or `gce://…`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    /// Whether new pods can land on it: not cordoned and without a `NoSchedule` or `NoExecute` taint.
    pub schedulable: bool,
    /// Whether it is cordoned.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cordoned: bool,
    /// The taints that keep new pods off it, `NoSchedule` and `NoExecute`,
    /// each as kubectl shows it: `key=value:effect`, or `key:effect`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub taints: Vec<String>,
    pub allocatable_cpu_millis: u64,
    pub allocatable_memory_bytes: u64,
    /// What a model asks of it, where that was asked for. `None` in
    /// observations saved before this was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_models: Option<NodeForModels>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Requests {
    pub pods: usize,
    pub cpu_millis: u64,
    pub memory_bytes: u64,
}

/// What a namespace's pods request: those that have a node, and those that
/// wait for one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamespaceRequests {
    pub namespace: String,
    pub running: Requests,
    pub waiting: Requests,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageClassInfo {
    pub name: String,
    pub provisioner: String,
    pub default: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamespaceInfo {
    pub name: String,
    /// The pod security labels without their prefix, such as `enforce: baseline`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pod_security: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Installed {
    pub namespace: String,
    /// Whether the namespace exists, or `None` when the namespaces could not be read.
    pub exists: Option<bool>,
    pub workloads: Vec<Workload>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workload {
    /// `Deployment`, `StatefulSet` or `DaemonSet`.
    pub kind: String,
    pub name: String,
    pub desired: i32,
    pub ready: i32,
    pub images: Vec<Image>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Image {
    pub container: String,
    pub reference: String,
    /// The tag, or the digest when there is no tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

const POD_SECURITY: &str = "pod-security.kubernetes.io/";
const NODE_ROLE: &str = "node-role.kubernetes.io/";
pub(crate) const DEFAULT_CLASS: &str = "storageclass.kubernetes.io/is-default-class";
/// The pods whose requests the scheduler still counts: those that have not ended.
pub const RUNNING_PODS: &str = "status.phase!=Succeeded,status.phase!=Failed";

/// Reads the facts preflight needs, with a clock that tests can fix.
pub struct Collector<'a> {
    reader: &'a Reader,
    now: Box<dyn Fn() -> Timestamp + Send + Sync + 'a>,
}

impl<'a> Collector<'a> {
    pub fn new(reader: &'a Reader) -> Self {
        Self {
            reader,
            now: Box::new(Timestamp::now),
        }
    }

    pub fn with_clock(self, now: impl Fn() -> Timestamp + Send + Sync + 'a) -> Self {
        Self {
            now: Box::new(now),
            ..self
        }
    }

    fn fact<T>(&self, source: String, read: Result<T, Error>) -> Fact<T> {
        Fact {
            source,
            at: (self.now)(),
            reading: match read {
                Ok(value) => Reading::Value(value),
                Err(error) => Reading::Unread(unread(&error)),
            },
        }
    }

    pub async fn collect(&self, ask: &Ask) -> Collection {
        let reader = self.reader;
        let server = self.fact(
            "GET /version".to_owned(),
            reader.server_version().await.map(|info| Server {
                major: info.major,
                minor: info.minor,
                git_version: info.git_version,
                platform: info.platform,
            }),
        );
        let api_groups = self.fact(
            "GET /apis".to_owned(),
            reader.api_groups().await.map(|list| {
                list.groups
                    .into_iter()
                    .map(|group| ApiGroup {
                        name: group.name,
                        versions: group.versions.into_iter().map(|v| v.version).collect(),
                        preferred: group.preferred_version.map(|v| v.version),
                    })
                    .collect::<Vec<_>>()
            }),
        );
        let api_resources = self.api_resources(&api_groups, &ask.api_groups).await;
        let mut nodes = self.fact(
            "GET /api/v1/nodes".to_owned(),
            reader
                .list::<Node>(&ListParams::default())
                .await
                .map(|list| {
                    let read = list.items.iter().map(|node| NodeInfo {
                        for_models: ask.for_models.then(|| for_models::node(node)),
                        ..node_info(node)
                    });
                    read.collect::<Vec<_>>()
                }),
        );
        let pods = reader
            .list::<Pod>(&ListParams::default().fields(RUNNING_PODS))
            .await;
        let pods_in = pods.as_ref().ok().map(|list| {
            ask.pods_in
                .iter()
                .map(|namespace| requests_in(namespace, &list.items))
                .collect()
        });
        let mut daemon_sets = None;
        if let (true, Ok(pods)) = (ask.for_models, &pods) {
            daemon_sets = Some(for_models::daemon_sets(&pods.items));
            if let Reading::Value(nodes) = &mut nodes.reading {
                for node in nodes {
                    if let Some(read) = &mut node.for_models {
                        read.system = Some(for_models::system(&node.name, &pods.items));
                    }
                }
            }
        }
        let pod_requests = self.fact(
            format!("GET /api/v1/pods?fieldSelector={RUNNING_PODS}"),
            pods.map(|list| requests(&list.items)),
        );
        let storage_classes = self.fact(
            "GET /apis/storage.k8s.io/v1/storageclasses".to_owned(),
            reader
                .list::<StorageClass>(&ListParams::default())
                .await
                .map(|list| {
                    list.items
                        .into_iter()
                        .map(|class| StorageClassInfo {
                            default: class
                                .metadata
                                .annotations
                                .as_ref()
                                .and_then(|a| a.get(DEFAULT_CLASS))
                                .is_some_and(|v| v == "true"),
                            name: class.metadata.name.unwrap_or_default(),
                            provisioner: class.provisioner,
                        })
                        .collect::<Vec<_>>()
                }),
        );
        let namespaces = self.fact(
            "GET /api/v1/namespaces".to_owned(),
            reader
                .list::<Namespace>(&ListParams::default())
                .await
                .map(|list| {
                    list.items
                        .into_iter()
                        .map(|namespace| NamespaceInfo {
                            pod_security: namespace
                                .metadata
                                .labels
                                .unwrap_or_default()
                                .into_iter()
                                .filter_map(|(k, v)| {
                                    k.strip_prefix(POD_SECURITY).map(|k| (k.to_owned(), v))
                                })
                                .collect(),
                            name: namespace.metadata.name.unwrap_or_default(),
                        })
                        .collect::<Vec<_>>()
                }),
        );
        let crds = self.fact(
            "GET /apis/apiextensions.k8s.io/v1/customresourcedefinitions (metadata only)"
                .to_owned(),
            reader
                .list_metadata::<CustomResourceDefinition>(&ListParams::default())
                .await
                .map(|list| {
                    let mut names: Vec<String> = list
                        .items
                        .into_iter()
                        .filter_map(|crd| crd.metadata.name)
                        .collect();
                    names.sort();
                    names
                }),
        );
        let mut installed = Vec::new();
        for namespace in &ask.namespaces {
            installed.push(self.installed(namespace, &namespaces).await);
        }
        Collection {
            server,
            api_groups,
            api_resources,
            nodes,
            pod_requests,
            pods_in,
            daemon_sets,
            storage_classes,
            namespaces,
            crds,
            installed,
        }
    }

    async fn api_resources(
        &self,
        groups: &Fact<Vec<ApiGroup>>,
        asked: &[String],
    ) -> Vec<Fact<GroupResources>> {
        let Some(groups) = groups.value() else {
            return Vec::new();
        };
        let mut facts = Vec::new();
        for group in groups.iter().filter(|g| asked.contains(&g.name)) {
            for version in &group.versions {
                let group_version = format!("{}/{version}", group.name);
                let read =
                    self.reader
                        .api_resources(&group_version)
                        .await
                        .map(|list| GroupResources {
                            group: group.name.clone(),
                            version: version.clone(),
                            resources: list
                                .resources
                                .into_iter()
                                .map(|r| r.name)
                                .filter(|n| !n.contains('/'))
                                .collect(),
                        });
                facts.push(self.fact(format!("GET /apis/{group_version}"), read));
            }
        }
        facts
    }

    async fn installed(
        &self,
        namespace: &str,
        namespaces: &Fact<Vec<NamespaceInfo>>,
    ) -> Fact<Installed> {
        let params = ListParams::default();
        let read = async {
            let mut workloads = Vec::new();
            for deployment in self
                .reader
                .list_in::<Deployment>(namespace, &params)
                .await?
                .items
            {
                let spec = deployment.spec.unwrap_or_default();
                workloads.push(workload(
                    "Deployment",
                    deployment.metadata.name,
                    spec.replicas.unwrap_or(1),
                    deployment
                        .status
                        .and_then(|s| s.ready_replicas)
                        .unwrap_or(0),
                    spec.template.spec.as_ref(),
                ));
            }
            for set in self
                .reader
                .list_in::<StatefulSet>(namespace, &params)
                .await?
                .items
            {
                let spec = set.spec.unwrap_or_default();
                workloads.push(workload(
                    "StatefulSet",
                    set.metadata.name,
                    spec.replicas.unwrap_or(1),
                    set.status.and_then(|s| s.ready_replicas).unwrap_or(0),
                    spec.template.spec.as_ref(),
                ));
            }
            for set in self
                .reader
                .list_in::<DaemonSet>(namespace, &params)
                .await?
                .items
            {
                let status = set.status.unwrap_or_default();
                workloads.push(workload(
                    "DaemonSet",
                    set.metadata.name,
                    status.desired_number_scheduled,
                    status.number_ready,
                    set.spec.as_ref().and_then(|s| s.template.spec.as_ref()),
                ));
            }
            Ok::<_, Error>(Installed {
                namespace: namespace.to_owned(),
                exists: namespaces
                    .value()
                    .map(|all| all.iter().any(|n| n.name == namespace)),
                workloads,
            })
        };
        self.fact(
            format!(
                "GET /apis/apps/v1/namespaces/{namespace}/{{deployments,statefulsets,daemonsets}}"
            ),
            read.await,
        )
    }
}

pub(crate) fn unread(error: &Error) -> String {
    match error {
        Error::Kube(kube::Error::Api(status)) => {
            format!("{} {}: {}", status.code, status.reason, status.message)
        }
        other => other.to_string(),
    }
}

pub fn node_info(node: &Node) -> NodeInfo {
    let spec = node.spec.clone().unwrap_or_default();
    let status = node.status.clone().unwrap_or_default();
    let info = status.node_info.unwrap_or_default();
    let allocatable = status.allocatable.unwrap_or_default();
    let taints: Vec<String> = spec
        .taints
        .clone()
        .unwrap_or_default()
        .iter()
        .filter(|t| t.effect == "NoSchedule" || t.effect == "NoExecute")
        .map(|t| match t.value.as_deref() {
            Some(value) if !value.is_empty() => format!("{}={value}:{}", t.key, t.effect),
            _ => format!("{}:{}", t.key, t.effect),
        })
        .collect();
    let cordoned = spec.unschedulable.unwrap_or(false);
    let mut roles: Vec<String> = node
        .metadata
        .labels
        .iter()
        .flatten()
        .filter_map(|(k, _)| k.strip_prefix(NODE_ROLE).map(str::to_owned))
        .collect();
    roles.sort();
    NodeInfo {
        name: node.metadata.name.clone().unwrap_or_default(),
        architecture: info.architecture,
        kernel: info.kernel_version,
        os_image: info.os_image,
        kubelet: info.kubelet_version,
        container_runtime: info.container_runtime_version,
        provider_id: spec.provider_id,
        roles,
        schedulable: !cordoned && taints.is_empty(),
        cordoned,
        taints,
        allocatable_cpu_millis: quantity::cpu_millis(&allocatable),
        allocatable_memory_bytes: quantity::memory_bytes(&allocatable),
        for_models: None,
    }
}

/// What the pods of `namespace` request. A Job's pod is left out: it ends,
/// and what it asked for is free again.
fn requests_in(namespace: &str, pods: &[Pod]) -> NamespaceRequests {
    let (running, waiting): (Vec<Pod>, Vec<Pod>) = pods
        .iter()
        .filter(|pod| pod.metadata.namespace.as_deref() == Some(namespace))
        .filter(|pod| {
            let owners = pod.metadata.owner_references.iter().flatten();
            owners.into_iter().all(|owner| owner.kind != "Job")
        })
        .cloned()
        .partition(|pod| pod.spec.as_ref().is_some_and(|s| s.node_name.is_some()));
    NamespaceRequests {
        namespace: namespace.to_owned(),
        running: requests(&running),
        waiting: requests(&waiting),
    }
}

/// The scheduler's view of a pod, as Kubernetes counts it: its containers'
/// requests summed with those of its init containers that restart always
/// (sidecars, which run beside the containers), or, when more, the most
/// that any one init container asks with the sidecars started before it;
/// plus its overhead. Kubernetes' own sum
/// (<https://kubernetes.io/docs/concepts/workloads/pods/sidecar-containers/#resource-sharing-within-containers>):
/// the door's key relay is such a sidecar.
pub fn requests(pods: &[Pod]) -> Requests {
    let mut total = Requests::default();
    for pod in pods {
        let Some(spec) = &pod.spec else { continue };
        let asked = |c: &k8s_openapi::api::core::v1::Container| {
            let requests = c
                .resources
                .as_ref()
                .and_then(|r| r.requests.clone())
                .unwrap_or_default();
            (
                quantity::cpu_millis(&requests),
                quantity::memory_bytes(&requests),
            )
        };
        let (mut cpu, mut memory) = spec
            .containers
            .iter()
            .map(asked)
            .fold((0, 0), |(c, m), (cc, mm)| (c + cc, m + mm));
        // The sidecars started so far, and the most any init step holds.
        let (mut sidecars_cpu, mut sidecars_memory) = (0, 0);
        let (mut init_cpu, mut init_memory) = (0, 0);
        for init in spec.init_containers.iter().flatten() {
            let (c, m) = asked(init);
            let held = if init.restart_policy.as_deref() == Some("Always") {
                cpu += c;
                memory += m;
                sidecars_cpu += c;
                sidecars_memory += m;
                (sidecars_cpu, sidecars_memory)
            } else {
                (c + sidecars_cpu, m + sidecars_memory)
            };
            init_cpu = init_cpu.max(held.0);
            init_memory = init_memory.max(held.1);
        }
        let overhead = spec.overhead.clone().unwrap_or_default();
        total.pods += 1;
        total.cpu_millis += cpu.max(init_cpu) + quantity::cpu_millis(&overhead);
        total.memory_bytes += memory.max(init_memory) + quantity::memory_bytes(&overhead);
    }
    total
}

fn workload(
    kind: &str,
    name: Option<String>,
    desired: i32,
    ready: i32,
    spec: Option<&PodSpec>,
) -> Workload {
    let images = spec
        .map(|spec| {
            spec.init_containers
                .iter()
                .flatten()
                .chain(&spec.containers)
                .map(|c| {
                    let reference = c.image.clone().unwrap_or_default();
                    Image {
                        container: c.name.clone(),
                        version: image::version(&reference),
                        reference,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    Workload {
        kind: kind.to_owned(),
        name: name.unwrap_or_default(),
        desired,
        ready,
        images,
    }
}

#[cfg(test)]
mod tests {
    use k8s_openapi::api::core::v1::{Node, NodeSpec, Pod, Taint};
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;

    use super::{node_info, requests, requests_in};

    fn taint(key: &str, value: Option<&str>, effect: &str) -> Taint {
        Taint {
            key: key.into(),
            value: value.map(Into::into),
            effect: effect.into(),
            ..Taint::default()
        }
    }

    fn node(unschedulable: bool, taints: Vec<Taint>) -> Node {
        Node {
            metadata: ObjectMeta {
                name: Some("worker-2".into()),
                ..ObjectMeta::default()
            },
            spec: Some(NodeSpec {
                unschedulable: Some(unschedulable),
                taints: Some(taints),
                ..NodeSpec::default()
            }),
            ..Node::default()
        }
    }

    /// A node says why new pods cannot land on it: cordoned, and each taint
    /// that keeps them off, as kubectl shows it; a taint that only prefers
    /// them elsewhere keeps nothing off.
    #[test]
    fn a_node_says_why_new_pods_cannot_land_on_it() {
        let held = node_info(&node(
            true,
            vec![
                taint("node.kubernetes.io/not-ready", None, "NoSchedule"),
                taint("spot", Some("yes"), "PreferNoSchedule"),
                taint("dedicated", Some("gpu"), "NoExecute"),
            ],
        ));
        assert!(!held.schedulable && held.cordoned, "{held:?}");
        assert_eq!(
            held.taints,
            [
                "node.kubernetes.io/not-ready:NoSchedule",
                "dedicated=gpu:NoExecute"
            ]
        );
        let open = node_info(&node(
            false,
            vec![taint("spot", Some("yes"), "PreferNoSchedule")],
        ));
        assert!(
            open.schedulable && !open.cordoned && open.taints.is_empty(),
            "{open:?}"
        );
    }

    fn container(name: &str, cpu: &str, memory: &str, restart: Option<&str>) -> serde_json::Value {
        let mut c = serde_json::json!({
            "name": name,
            "resources": { "requests": { "cpu": cpu, "memory": memory } },
        });
        if let Some(restart) = restart {
            c["restartPolicy"] = restart.into();
        }
        c
    }

    fn pod(containers: Vec<serde_json::Value>, init: Vec<serde_json::Value>) -> Pod {
        serde_json::from_value(serde_json::json!({
            "metadata": { "name": "p" },
            "spec": { "containers": containers, "initContainers": init },
        }))
        .unwrap()
    }

    /// An init container that restarts always,
    /// as the door's key relay, runs beside the containers, so its requests
    /// add to theirs; a plain init container runs before them, with the
    /// sidecars started before it, and counts only when it asks more.
    #[test]
    fn a_sidecar_s_requests_add_to_the_containers_and_an_init_container_s_do_not() {
        let mib = 1 << 20;
        // The door's pod: Envoy's 100m and 128Mi and the key relay's 10m
        // and 32Mi.
        let door = pod(
            vec![container("envoy", "100m", "128Mi", None)],
            vec![container("key-relay", "10m", "32Mi", Some("Always"))],
        );
        let counted = requests(&[door]);
        assert_eq!(
            (counted.pods, counted.cpu_millis, counted.memory_bytes),
            (1, 110, 160 * mib)
        );
        // A plain init container that asks less counts for nothing.
        let plain = pod(
            vec![container("app", "100m", "128Mi", None)],
            vec![container("wait", "10m", "32Mi", None)],
        );
        let counted = requests(&[plain]);
        assert_eq!((counted.cpu_millis, counted.memory_bytes), (100, 128 * mib));
        // One that asks more counts with the sidecars started before it,
        // not with one started after it.
        let big = pod(
            vec![container("app", "100m", "128Mi", None)],
            vec![
                container("relay", "10m", "32Mi", Some("Always")),
                container("migrate", "500m", "64Mi", None),
                container("late", "20m", "16Mi", Some("Always")),
            ],
        );
        let counted = requests(&[big]);
        assert_eq!(
            (counted.cpu_millis, counted.memory_bytes),
            (510, (128 + 32 + 16) * mib)
        );
    }

    /// The pods of a namespace, told apart by whether they have a node. A
    /// Job's pod ends, and another namespace's is not the platform's.
    #[test]
    fn a_namespace_s_pods_are_those_that_run_and_those_that_wait() {
        let in_workers = |node: Option<&str>, owner: &str| {
            let mut pod = pod(vec![container("worker", "750m", "1Gi", None)], Vec::new());
            pod.metadata.namespace = Some("tenir-workers".into());
            pod.metadata.owner_references = Some(vec![
                k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference {
                    kind: owner.into(),
                    ..Default::default()
                },
            ]);
            if let Some(spec) = &mut pod.spec {
                spec.node_name = node.map(str::to_owned);
            }
            pod
        };
        let mut other = in_workers(Some("a"), "ReplicaSet");
        other.metadata.namespace = Some("acme".into());
        let counted = requests_in(
            "tenir-workers",
            &[
                in_workers(Some("a"), "ReplicaSet"),
                in_workers(Some("b"), "ReplicaSet"),
                in_workers(None, "ReplicaSet"),
                in_workers(Some("a"), "Job"),
                other,
            ],
        );
        assert_eq!(
            (counted.running.pods, counted.running.cpu_millis),
            (2, 1500)
        );
        assert_eq!((counted.waiting.pods, counted.waiting.cpu_millis), (1, 750));
    }
}
