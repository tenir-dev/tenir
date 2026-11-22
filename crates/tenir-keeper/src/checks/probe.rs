// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The probe of a real cluster: Kubernetes through the keeper's read-only
//! client, the canary task through AX, and HTTP over a plain connection.

use std::fmt::{Debug, Display};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use k8s_openapi::NamespaceResourceScope;
use k8s_openapi::api::apps::v1::{DaemonSet, Deployment, StatefulSet};
use k8s_openapi::api::batch::v1::{CronJob, Job};
use k8s_openapi::api::core::v1::{
    ConfigMap, PersistentVolumeClaim, Pod, PodSpec, Service, ServiceAccount,
};
use k8s_openapi::api::networking::v1::NetworkPolicy;
use k8s_openapi::api::rbac::v1::{Role, RoleBinding};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use kube::Resource;
use kube::api::{ApiResource, ListParams};
use kube::core::GroupVersionKind;
use serde::de::DeserializeOwned;
use tenir_ax::{Ax, AxApi, Task, TaskState};
use tenir_cluster::Reader;
use tenir_packs::model::WorkloadKind;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::platform::{JobState, LiveObject, PoolState, Probe, Workload};

/// The canary task: a command in AX's default task image.
#[derive(Debug, Clone)]
pub struct Canary {
    /// AX's address, such as `http://ax-server.ax-system.svc:8080`.
    pub endpoint: String,
    pub atespace: String,
    pub command: Vec<String>,
    /// How long the task has to start in a sandbox.
    pub deadline: Duration,
    /// What the task asks for, which fits the smallest worker the sizing
    /// gives. Without it AX asks for a whole CPU.
    pub cpu: String,
    pub memory: String,
}

impl Canary {
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            atespace: "default".into(),
            command: vec!["sh".into(), "-c".into(), "echo tenir-canary".into()],
            deadline: Duration::from_secs(180),
            cpu: "250m".into(),
            memory: "256Mi".into(),
        }
    }
}

pub struct KubeProbe {
    pub reader: Reader,
    pub canary: Canary,
}

fn text(e: impl Display) -> String {
    e.to_string()
}

fn images(spec: Option<&PodSpec>) -> Vec<String> {
    spec.map(|spec| {
        spec.init_containers
            .iter()
            .flatten()
            .chain(&spec.containers)
            .filter_map(|c| c.image.clone())
            .collect()
    })
    .unwrap_or_default()
}

fn worker_pools() -> ApiResource {
    ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk("ate.dev", "v1", "WorkerPool"),
        "workerpools",
    )
}

fn unique() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("{:x}{:x}", nanos % 0xffff_ffff, std::process::id())
}

impl KubeProbe {
    async fn listed<K>(
        &self,
        namespace: &str,
        kind: &str,
        out: &mut Vec<LiveObject>,
    ) -> Result<(), String>
    where
        K: Resource<Scope = NamespaceResourceScope, DynamicType = ()>
            + Clone
            + DeserializeOwned
            + Debug,
    {
        let list = self
            .reader
            .list_in::<K>(namespace, &ListParams::default())
            .await
            .map_err(text)?;
        out.extend(list.items.iter().map(|item| {
            let meta = item.meta();
            LiveObject {
                kind: kind.to_owned(),
                name: meta.name.clone().unwrap_or_default(),
                owned: meta
                    .owner_references
                    .as_ref()
                    .is_some_and(|o| !o.is_empty()),
                labels: meta.labels.clone().unwrap_or_default(),
            }
        }));
        Ok(())
    }
}

impl Probe for KubeProbe {
    async fn workload(
        &self,
        kind: WorkloadKind,
        namespace: &str,
        name: &str,
    ) -> Result<Option<Workload>, String> {
        Ok(match kind {
            WorkloadKind::Deployment => self
                .reader
                .get_in::<Deployment>(namespace, name)
                .await
                .map_err(text)?
                .map(|d| Workload {
                    wanted: d.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1).into(),
                    ready: d
                        .status
                        .as_ref()
                        .and_then(|s| s.ready_replicas)
                        .unwrap_or(0)
                        .into(),
                    images: images(d.spec.as_ref().and_then(|s| s.template.spec.as_ref())),
                }),
            WorkloadKind::StatefulSet => self
                .reader
                .get_in::<StatefulSet>(namespace, name)
                .await
                .map_err(text)?
                .map(|s| Workload {
                    wanted: s.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1).into(),
                    ready: s
                        .status
                        .as_ref()
                        .and_then(|s| s.ready_replicas)
                        .unwrap_or(0)
                        .into(),
                    images: images(s.spec.as_ref().and_then(|s| s.template.spec.as_ref())),
                }),
            WorkloadKind::DaemonSet => self
                .reader
                .get_in::<DaemonSet>(namespace, name)
                .await
                .map_err(text)?
                .map(|d| Workload {
                    wanted: d
                        .status
                        .as_ref()
                        .map(|s| s.desired_number_scheduled)
                        .unwrap_or(0)
                        .into(),
                    ready: d
                        .status
                        .as_ref()
                        .map(|s| s.number_ready)
                        .unwrap_or(0)
                        .into(),
                    images: images(d.spec.as_ref().and_then(|s| s.template.spec.as_ref())),
                }),
        })
    }

    async fn missing_crds(&self, names: &[String]) -> Result<Vec<String>, String> {
        let mut missing = Vec::new();
        for name in names {
            if self
                .reader
                .get::<CustomResourceDefinition>(name)
                .await
                .map_err(text)?
                .is_none()
            {
                missing.push(name.clone());
            }
        }
        Ok(missing)
    }

    async fn trust_bundles(&self, signer: &str) -> Result<usize, String> {
        let resource = ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk("certificates.k8s.io", "v1", "ClusterTrustBundle"),
            "clustertrustbundles",
        );
        let list = self
            .reader
            .list_dynamic(&resource, None, &ListParams::default())
            .await
            .map_err(text)?;
        Ok(list
            .items
            .iter()
            .filter(|b| b.data["spec"]["signerName"].as_str() == Some(signer))
            .count())
    }

    async fn http(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
        path: &str,
    ) -> Result<Result<u16, String>, String> {
        let host = format!("{service}.{namespace}.svc");
        let ask = async {
            let mut stream = tokio::net::TcpStream::connect((host.as_str(), port))
                .await
                .map_err(text)?;
            let request =
                format!("GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n");
            stream.write_all(request.as_bytes()).await.map_err(text)?;
            let mut head = [0u8; 64];
            let read = stream.read(&mut head).await.map_err(text)?;
            let line = String::from_utf8_lossy(&head[..read]).into_owned();
            line.split_whitespace()
                .nth(1)
                .and_then(|code| code.parse::<u16>().ok())
                .ok_or_else(|| format!("not an HTTP answer: {line:?}"))
        };
        Ok(tokio::time::timeout(Duration::from_secs(5), ask)
            .await
            .unwrap_or_else(|_| Err("no answer within 5 seconds".into())))
    }

    async fn job(&self, namespace: &str, name: &str) -> Result<Option<JobState>, String> {
        let Some(job) = self
            .reader
            .get_in::<Job>(namespace, name)
            .await
            .map_err(text)?
        else {
            return Ok(None);
        };
        let status = job.status.unwrap_or_default();
        if status.succeeded.unwrap_or(0) > 0 {
            return Ok(Some(JobState::Complete));
        }
        let failed = status
            .conditions
            .iter()
            .flatten()
            .find(|c| c.type_ == "Failed" && c.status == "True");
        Ok(Some(match failed {
            Some(c) => JobState::Failed(
                c.message
                    .clone()
                    .or_else(|| c.reason.clone())
                    .unwrap_or_else(|| "no reason given".into()),
            ),
            None => JobState::Running,
        }))
    }

    async fn canary(&self) -> Result<Result<String, String>, String> {
        let canary = &self.canary;
        let ax = match Ax::connect(&canary.endpoint).await {
            Ok(ax) => ax,
            Err(e) => return Ok(Err(format!("AX at {}: {e}", canary.endpoint))),
        };
        let task = Task {
            atespace: canary.atespace.clone(),
            name: format!("tenir-canary-{}", unique()),
            image: String::new(),
            commands: canary.command.clone(),
            env: Vec::new(),
            workspace: None,
            gateway: None,
            debug: false,
            goal: None,
            cpu: Some(canary.cpu.clone()),
            memory: Some(canary.memory.clone()),
        };
        let created = match ax.create_task(&task).await {
            Ok(created) => created,
            Err(e) => return Ok(Err(format!("creating the canary task: {e}"))),
        };
        let started = Instant::now();
        let outcome = async {
            ax.resume_task(&created)
                .await
                .map_err(|e| format!("resuming the canary task: {e}"))?;
            loop {
                let status = ax
                    .task(&created)
                    .await
                    .map_err(|e| format!("reading the canary task: {e}"))?;
                let after = started.elapsed().as_secs();
                match &status.state {
                    TaskState::Working if !status.actor.is_empty() => {
                        return Ok(format!(
                            "task {}/{} started in a sandbox as actor {} after {after}s",
                            created.atespace, created.name, status.actor
                        ));
                    }
                    TaskState::Succeeded { exit_code: 0, .. } => {
                        return Ok(format!(
                            "task {}/{} ran in a sandbox and exited 0 after {after}s",
                            created.atespace, created.name
                        ));
                    }
                    TaskState::Succeeded { exit_code, .. }
                    | TaskState::Failed { exit_code, .. } => {
                        return Err(format!("the canary task exited {exit_code}"));
                    }
                    TaskState::Cancelled => return Err("the canary task was cancelled".into()),
                    _ => {}
                }
                if started.elapsed() > canary.deadline {
                    return Err(format!(
                        "the canary task did not start within {}s: {:?}",
                        canary.deadline.as_secs(),
                        status.state
                    ));
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
        .await;
        let _ = ax.delete_task(&created).await;
        Ok(outcome)
    }

    async fn objects(&self, namespace: &str) -> Result<Vec<LiveObject>, String> {
        let mut out = Vec::new();
        self.listed::<Deployment>(namespace, "Deployment", &mut out)
            .await?;
        self.listed::<StatefulSet>(namespace, "StatefulSet", &mut out)
            .await?;
        self.listed::<DaemonSet>(namespace, "DaemonSet", &mut out)
            .await?;
        self.listed::<Job>(namespace, "Job", &mut out).await?;
        self.listed::<CronJob>(namespace, "CronJob", &mut out)
            .await?;
        self.listed::<Pod>(namespace, "Pod", &mut out).await?;
        self.listed::<Service>(namespace, "Service", &mut out)
            .await?;
        self.listed::<ConfigMap>(namespace, "ConfigMap", &mut out)
            .await?;
        self.listed::<ServiceAccount>(namespace, "ServiceAccount", &mut out)
            .await?;
        self.listed::<Role>(namespace, "Role", &mut out).await?;
        self.listed::<RoleBinding>(namespace, "RoleBinding", &mut out)
            .await?;
        self.listed::<PersistentVolumeClaim>(namespace, "PersistentVolumeClaim", &mut out)
            .await?;
        self.listed::<NetworkPolicy>(namespace, "NetworkPolicy", &mut out)
            .await?;
        let pools = self
            .reader
            .list_dynamic(&worker_pools(), Some(namespace), &ListParams::default())
            .await
            .map_err(text)?;
        out.extend(pools.items.iter().map(|pool| {
            LiveObject {
                kind: "WorkerPool".into(),
                name: pool.metadata.name.clone().unwrap_or_default(),
                owned: pool
                    .metadata
                    .owner_references
                    .as_ref()
                    .is_some_and(|o| !o.is_empty()),
                labels: pool.metadata.labels.clone().unwrap_or_default(),
            }
        }));
        Ok(out)
    }

    async fn pools(&self, namespace: &str) -> Result<Vec<PoolState>, String> {
        let list = self
            .reader
            .list_dynamic(&worker_pools(), Some(namespace), &ListParams::default())
            .await
            .map_err(text)?;
        Ok(list
            .items
            .iter()
            .map(|object| {
                let pool = tenir_substrate::pools::pool_of(object);
                let unresolved = object.data["status"]["sandboxClasses"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|class| {
                        !class["conditions"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|c| {
                                c["type"].as_str() == Some("Resolved")
                                    && c["status"].as_str() == Some("True")
                            })
                    })
                    .filter_map(|class| class["name"].as_str().map(str::to_owned))
                    .collect();
                PoolState {
                    name: pool.name,
                    wanted: pool.replicas,
                    ready: pool.ready,
                    unresolved,
                }
            })
            .collect())
    }
}
