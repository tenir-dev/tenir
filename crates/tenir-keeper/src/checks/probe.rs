// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The probe of a real cluster: Kubernetes through the keeper's read-only
//! client, the canary task through AX, and HTTP over a plain connection.

use std::fmt::{Debug, Display};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use k8s_openapi::NamespaceResourceScope;
use k8s_openapi::api::apps::v1::{DaemonSet, Deployment, StatefulSet};
use k8s_openapi::api::batch::v1::{CronJob, Job};
use k8s_openapi::api::coordination::v1::Lease;
use k8s_openapi::api::core::v1::{
    ConfigMap, PersistentVolumeClaim, Pod, PodSpec, Service, ServiceAccount,
};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::api::networking::v1::NetworkPolicy;
use k8s_openapi::api::rbac::v1::{Role, RoleBinding};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::Resource;
use kube::api::{ApiResource, ListParams};
use kube::core::{DynamicObject, GroupVersionKind};
use serde::de::DeserializeOwned;
use tenir_ax::{Ax, AxApi, Task, TaskState};
use tenir_cluster::Reader;
use tenir_packs::model::WorkloadKind;
use tenir_record::values::Timestamp;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::platform::{
    ArgsRolled, Bindings, InitState, JobState, LeaseRead, LiveObject, NodeRoom, PodAddress,
    PolicyRead, PoolState, Probe, PullWait, RollState, Room, Unscheduled, Workload,
};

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
            atespace: tenir_record::actor::CANARY_ATESPACE.into(),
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
    /// Agent Substrate's API, as the keeper's pod reaches it: its token and
    /// Substrate's `servicedns` trust bundle. Without it the policy checks
    /// are unknown.
    pub substrate: Option<tenir_substrate::control::Config>,
}

/// The arguments of a container of a pod template.
fn container_arguments(spec: Option<&PodSpec>, container: &str) -> Option<Vec<String>> {
    spec?
        .containers
        .iter()
        .find(|c| c.name == container)
        .map(|c| c.args.clone().unwrap_or_default())
}

/// The roles of an access policy of Agent Substrate, with their members.
fn bindings(policy: &tenir_substrate::pb::substrate::ateapi::v1::AccessPolicy) -> Bindings {
    policy
        .bindings
        .iter()
        .map(|b| (b.role.clone(), b.members.clone()))
        .collect()
}

/// How many keys a JSON Web Key Set holds, `{"keys": [...]}`: each key is
/// an object with a `kty`, and a set with anything else in `keys` is none.
fn key_count(body: &[u8]) -> Result<usize, String> {
    let set: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| format!("the answer is no JSON: {e}"))?;
    let keys = set["keys"]
        .as_array()
        .ok_or_else(|| "the answer is no key set: it has no `keys`".to_owned())?;
    if let Some(i) = keys
        .iter()
        .position(|k| !k["kty"].as_str().is_some_and(|t| !t.is_empty()))
    {
        return Err(format!(
            "the answer is no key set: its key {i} is not an object with a `kty`"
        ));
    }
    Ok(keys.len())
}

/// The most of an answer an issuer's key set may take: a key set is small,
/// and a server that sends more is no issuer.
const KEYS_AT_MOST: usize = 1 << 20;

/// The body of an HTTPS GET whose server certificate must chain to the CAs
/// in a PEM file, and to nothing else: no built-in or system root, no
/// redirect followed, 5 seconds in all and 1 MiB at most.
async fn https_get(ca_file: &std::path::Path, url: &str) -> Result<Vec<u8>, String> {
    let pem = std::fs::read(ca_file).map_err(|e| format!("reading {}: {e}", ca_file.display()))?;
    let roots = reqwest::Certificate::from_pem_bundle(&pem)
        .map_err(|e| format!("{}: {e}", ca_file.display()))?;
    if roots.is_empty() {
        return Err(format!("{} holds no certificate", ca_file.display()));
    }
    // No proxy from the keeper's environment: the issuer is a Service in
    // the cluster, and a proxy that a cluster puts into pods would fail the
    // check on a healthy issuer.
    let client = reqwest::Client::builder()
        .no_proxy()
        .tls_certs_only(roots)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(text)?;
    let ask = async {
        let mut answer = client
            .get(url)
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|e| format!("{e:#}"))?;
        let status = answer.status();
        if status != reqwest::StatusCode::OK {
            return Err(format!("answered {}", status.as_u16()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = answer.chunk().await.map_err(text)? {
            if body.len() + chunk.len() > KEYS_AT_MOST {
                return Err(format!("the answer is over {KEYS_AT_MOST} bytes"));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    };
    tokio::time::timeout(Duration::from_secs(5), ask)
        .await
        .unwrap_or_else(|_| Err("no answer within 5 seconds".into()))
}

/// The time the trust anchors of a ClusterTrustBundle were last written:
/// the time of the managed fields entry that owns `spec.trustBundle`, or the
/// bundle's creation when no entry does. Another writer's label or
/// annotation has an entry of its own and moves nothing. The signer that
/// owns the anchors writes its labels in the same entry, and upstream's
/// signer controller writes only when its labels or its bundle differ
/// (signercontroller.go in v1.0.1), so a change of its own labels moves the
/// time too.
fn anchors_written(meta: &ObjectMeta) -> Option<Timestamp> {
    let owner = meta
        .managed_fields
        .iter()
        .flatten()
        .filter(|f| f.subresource.as_deref().unwrap_or_default().is_empty())
        .filter(|f| {
            f.fields_v1
                .as_ref()
                .is_some_and(|v| v.0["f:spec"]["f:trustBundle"].is_object())
        })
        .filter_map(|f| f.time.as_ref())
        .max_by_key(|t| t.0);
    owner
        .or(meta.creation_timestamp.as_ref())
        .and_then(|t| Timestamp::parse(&t.0.to_string()).ok())
}

/// How far a Deployment's roll is, as `kubectl rollout status` judges one:
/// why it is not done, and what Kubernetes said if it passed its progress
/// deadline.
fn deployment_roll(deployment: &Deployment) -> (Option<String>, Option<String>) {
    let spec = deployment.spec.clone().unwrap_or_default();
    let status = deployment.status.clone().unwrap_or_default();
    let stalled = status
        .conditions
        .iter()
        .flatten()
        .find(|c| {
            c.type_ == "Progressing" && c.reason.as_deref() == Some("ProgressDeadlineExceeded")
        })
        .map(|c| {
            c.message
                .clone()
                .unwrap_or_else(|| "ProgressDeadlineExceeded".into())
        });
    if status.observed_generation.unwrap_or(0) < deployment.metadata.generation.unwrap_or(0) {
        return (
            Some("Kubernetes has not looked at its new template yet".into()),
            stalled,
        );
    }
    let wanted = i64::from(spec.replicas.unwrap_or(1));
    let count = |n: Option<i32>| i64::from(n.unwrap_or(0));
    let updated = count(status.updated_replicas);
    let old = count(status.replicas) - updated;
    let available = count(status.available_replicas);
    let rolling = if updated < wanted {
        Some(format!("{updated} of {wanted} pods are new"))
    } else if old > 0 {
        Some(format!("{old} old pods are left"))
    } else if available < wanted {
        Some(format!("{available} of {wanted} new pods are available"))
    } else {
        None
    };
    (rolling, stalled)
}

/// The init container `container` of each pod that runs: one that ended
/// (evicted, failed or finished) or is being deleted is left out.
fn init_states(pods: &[Pod], container: &str) -> Vec<InitState> {
    let at = |t: &k8s_openapi::apimachinery::pkg::apis::meta::v1::Time| {
        t.0.to_string().parse::<jiff::Timestamp>().ok()
    };
    pods.iter()
        .filter(|p| p.metadata.deletion_timestamp.is_none() && !ended(p))
        .map(|pod| InitState {
            pod: pod.metadata.name.clone().unwrap_or_default(),
            started: pod
                .status
                .as_ref()
                .and_then(|s| s.start_time.as_ref())
                .or(pod.metadata.creation_timestamp.as_ref())
                .and_then(at),
            ended: pod
                .status
                .iter()
                .flat_map(|s| s.init_container_statuses.iter().flatten())
                .find(|c| c.name == container)
                .and_then(|c| c.state.as_ref()?.terminated.as_ref())
                .and_then(|t| t.finished_at.as_ref())
                .and_then(at),
        })
        .collect()
}

/// The room the scheduler has, from the nodes and the pods that have not
/// ended: each schedulable node's allocatable (not cordoned, no `NoSchedule`
/// or `NoExecute` taint), less the requests of the pods bound to it
/// (`spec.nodeName`). A pod on a cordoned or tainted node, such as a
/// control plane's static pods or a tainted pool's DaemonSets, and a pod
/// that waits for a node, count against nothing: the scheduler cannot use
/// that room, and a pod with no node takes none yet.
pub fn room_of(nodes: &[k8s_openapi::api::core::v1::Node], pods: &[Pod]) -> Room {
    use tenir_cluster::collect::{node_info, requests};
    use tenir_packs::requirements::{Capacity, HeldBack};
    let nodes: Vec<_> = nodes.iter().map(node_info).collect();
    let mut by_node: Vec<NodeRoom> = Vec::new();
    let (mut cpu, mut memory, mut used_cpu, mut used_memory) = (0u128, 0u128, 0u128, 0u128);
    for node in nodes.iter().filter(|n| n.schedulable) {
        let bound: Vec<Pod> = pods
            .iter()
            .filter(|p| {
                p.spec
                    .as_ref()
                    .and_then(|s| s.node_name.as_deref())
                    .is_some_and(|n| n == node.name)
            })
            .cloned()
            .collect();
        let used = requests(&bound);
        let (node_cpu, node_memory) = (
            u128::from(node.allocatable_cpu_millis),
            u128::from(node.allocatable_memory_bytes),
        );
        let (pods_cpu, pods_memory) = (u128::from(used.cpu_millis), u128::from(used.memory_bytes));
        cpu += node_cpu;
        memory += node_memory;
        used_cpu += pods_cpu;
        used_memory += pods_memory;
        by_node.push(NodeRoom {
            node: node.name.clone(),
            free_cpu_millis: node_cpu.saturating_sub(pods_cpu),
            free_memory_bytes: node_memory.saturating_sub(pods_memory),
        });
    }
    Room {
        capacity: Capacity {
            allocatable_cpu_millis: cpu,
            allocatable_memory_bytes: memory,
            requested_cpu_millis: used_cpu,
            requested_memory_bytes: used_memory,
            taking_pods: by_node.len(),
            held_back: nodes
                .iter()
                .filter(|n| !n.schedulable)
                .map(|n| HeldBack {
                    node: n.name.clone(),
                    cordoned: n.cordoned,
                    taints: n.taints.clone(),
                })
                .collect(),
        },
        nodes: by_node,
    }
}

/// The pods that wait for a node: `Pending`, not being deleted, with the
/// condition `PodScheduled` false for `Unschedulable`, each with the
/// scheduler's message.
pub fn unschedulable_of(pods: &[Pod]) -> Vec<Unscheduled> {
    pods.iter()
        .filter(|p| p.metadata.deletion_timestamp.is_none())
        .filter_map(|p| {
            let status = p.status.as_ref()?;
            if status.phase.as_deref() != Some("Pending") {
                return None;
            }
            let condition = status.conditions.iter().flatten().find(|c| {
                c.type_ == "PodScheduled"
                    && c.status == "False"
                    && c.reason.as_deref() == Some("Unschedulable")
            })?;
            Some(Unscheduled {
                pod: p.metadata.name.clone().unwrap_or_default(),
                message: condition.message.clone().unwrap_or_default(),
            })
        })
        .collect()
}

/// The containers of the pods that run, init containers too, and that wait
/// with `ErrImagePull`, `ImagePullBackOff`, or the reasons the kubelet gives
/// a runtime's own failed pull (`RegistryUnavailable`, as CRI-O says a
/// registry that refused the connection, and `SignatureValidationFailed`):
/// pods that ended or are being deleted are left out. The image is the one the pod's spec names, which
/// the renderer wrote; the kubelet's message is kept as it is.
pub fn waiting_to_pull(pods: &[Pod]) -> Vec<PullWait> {
    let mut out = Vec::new();
    for pod in pods
        .iter()
        .filter(|p| p.metadata.deletion_timestamp.is_none() && !ended(p))
    {
        let Some(status) = &pod.status else { continue };
        let spec_image = |name: &str| {
            pod.spec.as_ref().and_then(|spec| {
                spec.init_containers
                    .iter()
                    .flatten()
                    .chain(spec.containers.iter())
                    .find(|c| c.name == name)
                    .and_then(|c| c.image.clone())
            })
        };
        for container in status
            .init_container_statuses
            .iter()
            .flatten()
            .chain(status.container_statuses.iter().flatten())
        {
            let Some(waiting) = container
                .state
                .as_ref()
                .and_then(|s| s.waiting.as_ref())
                .filter(|w| {
                    matches!(
                        w.reason.as_deref(),
                        Some(
                            "ErrImagePull"
                                | "ImagePullBackOff"
                                | "RegistryUnavailable"
                                | "SignatureValidationFailed"
                        )
                    )
                })
            else {
                continue;
            };
            out.push(PullWait {
                pod: pod.metadata.name.clone().unwrap_or_default(),
                container: container.name.clone(),
                image: spec_image(&container.name).unwrap_or_else(|| container.image.clone()),
                reason: waiting.reason.clone().unwrap_or_default(),
                message: waiting.message.clone().unwrap_or_default(),
            });
        }
    }
    out
}

/// Whether a pod has ended: evicted, failed or finished.
fn ended(pod: &Pod) -> bool {
    matches!(
        pod.status.as_ref().and_then(|s| s.phase.as_deref()),
        Some("Failed" | "Succeeded")
    )
}

fn text(e: impl Display) -> String {
    e.to_string()
}

/// The most of an answer [`get`] reads: its head, and the start of a body
/// that says why a request failed.
const ANSWER_AT_MOST: usize = 4096;

/// The HTTP status of a GET to `address` on `port`, with `host` as the
/// request's host, and its body as far as the first [`ANSWER_AT_MOST`]
/// bytes of the answer hold it, or why no answer came within 5 seconds.
async fn get(address: &str, host: &str, port: u16, path: &str) -> Result<(u16, String), String> {
    let mut answer = Vec::with_capacity(512);
    let ask = async {
        let mut stream = tokio::net::TcpStream::connect((address, port))
            .await
            .map_err(text)?;
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.map_err(text)?;
        let mut buffer = [0u8; 1024];
        while answer.len() < ANSWER_AT_MOST {
            let room = (ANSWER_AT_MOST - answer.len()).min(buffer.len());
            let read = stream.read(&mut buffer[..room]).await.map_err(text)?;
            if read == 0 {
                break;
            }
            answer.extend_from_slice(&buffer[..read]);
            if answer_complete(&answer) {
                break;
            }
        }
        Ok::<(), String>(())
    };
    let outcome = tokio::time::timeout(Duration::from_secs(5), ask).await;
    match outcome {
        Ok(Ok(())) => http_answer(&answer),
        Ok(Err(why)) => Err(why),
        // A server that keeps the connection open after an answer with no
        // length: what it said in the time is its answer, when it began one.
        Err(_) if !answer.is_empty() => http_answer(&answer),
        Err(_) => Err("no answer within 5 seconds".into()),
    }
}

/// Whether `answer`, the start of an HTTP/1 answer, holds all a check needs:
/// the status line of a 200, or the head and as many bytes of body as its
/// `Content-Length` says. A server that keeps the connection open after
/// either is not waited for.
pub fn answer_complete(answer: &[u8]) -> bool {
    if answer.starts_with(b"HTTP/1.1 200 ") || answer.starts_with(b"HTTP/1.0 200 ") {
        return true;
    }
    let Some(end) = answer.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&answer[..end]);
    let length = head.lines().skip(1).find_map(|h| {
        let (name, value) = h.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse::<usize>().ok())?
    });
    length.is_some_and(|length| answer.len() - (end + 4) >= length)
}

/// The status and the body of an HTTP/1 answer, as far as `answer` holds
/// it. A chunked body's first chunk is its body here.
pub fn http_answer(answer: &[u8]) -> Result<(u16, String), String> {
    let text = String::from_utf8_lossy(answer);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let line = head.lines().next().unwrap_or_default();
    let code = line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| {
            // Another pod's words: cut as a failed answer's body is.
            match super::platform::said(line) {
                Some(words) => format!("not an HTTP answer, it began: `{words}`"),
                None => "not an HTTP answer".to_owned(),
            }
        })?;
    let chunked = head.lines().any(|h| {
        h.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.trim().eq_ignore_ascii_case("chunked")
        })
    });
    let body = if chunked {
        body.split_once("\r\n").map_or("", |(_, rest)| rest)
    } else {
        body
    };
    Ok((code, body.to_owned()))
}

/// The label of an endpoint slice that names who made it, and the value the
/// cluster's own endpoint slice controller writes.
const MANAGED_BY: &str = "endpointslice.kubernetes.io/managed-by";
const ENDPOINT_SLICE_CONTROLLER: &str = "endpointslice-controller.k8s.io";

/// The largest answer [`get_body`] reads.
const BODY_LIMIT: u64 = 64 * 1024;

/// The HTTP status and the body, at most [`BODY_LIMIT`] bytes, of a GET to
/// `address` on `port`, with `host` as the request's host, or why no answer
/// came within 5 seconds. No proxy: the address is a pod's own. No redirect
/// is followed: a 3xx is the pod's answer, judged as its code, and nothing
/// else is asked.
async fn get_body(
    address: &str,
    host: &str,
    port: u16,
    path: &str,
) -> Result<(u16, String), String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(text)?;
    let ip: std::net::IpAddr = address
        .parse()
        .map_err(|e| format!("not a pod's address, {address}: {e}"))?;
    let url = format!("http://{}{path}", std::net::SocketAddr::new(ip, port));
    let mut answer = client
        .get(&url)
        .header(reqwest::header::HOST, format!("{host}:{port}"))
        .send()
        .await
        .map_err(text)?;
    let status = answer.status().as_u16();
    let mut body = Vec::new();
    while let Some(chunk) = answer.chunk().await.map_err(text)? {
        body.extend_from_slice(&chunk);
        if body.len() as u64 > BODY_LIMIT {
            return Err(format!("an answer of more than {BODY_LIMIT} bytes"));
        }
    }
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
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

/// The seconds of each container's native `preStop` sleep.
fn pre_stop_sleeps(spec: Option<&PodSpec>) -> std::collections::BTreeMap<String, i64> {
    spec.map(|spec| {
        spec.containers
            .iter()
            .filter_map(|c| {
                let sleep = c.lifecycle.as_ref()?.pre_stop.as_ref()?.sleep.as_ref()?;
                Some((c.name.clone(), sleep.seconds))
            })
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

/// The time a Job without a limit of its own has, from its start.
const JOB_WITHIN: Duration = crate::APPLY_WITHIN;

/// What Kubernetes takes to end a Job whose own limit is up: its pods' end.
const JOB_ENDS_WITHIN: Duration = Duration::from_secs(120);

/// A Job's state as its status says it. It has ended failed only once
/// Kubernetes says so, after its last try or at its limit, and never because
/// a try failed.
fn job_state(job: &Job, last: Option<String>, now: Timestamp) -> JobState {
    let status = job.status.clone().unwrap_or_default();
    if status.succeeded.unwrap_or(0) > 0 {
        return JobState::Complete;
    }
    let failed = u32::try_from(status.failed.unwrap_or(0)).unwrap_or(0);
    if let Some(c) = status
        .conditions
        .iter()
        .flatten()
        .find(|c| c.type_ == "Failed" && c.status == "True")
    {
        return JobState::Failed {
            why: c
                .message
                .clone()
                .or_else(|| c.reason.clone())
                .unwrap_or_else(|| "no reason given".into()),
            tries: failed,
            last,
        };
    }
    let spec = job.spec.as_ref();
    let own = spec
        .and_then(|s| s.active_deadline_seconds)
        .and_then(|s| u64::try_from(s).ok())
        .map(Duration::from_secs);
    let limit = own.unwrap_or(JOB_WITHIN);
    let wait = own.map_or(limit, |own| own + JOB_ENDS_WITHIN);
    let started = status
        .start_time
        .as_ref()
        .or(job.metadata.creation_timestamp.as_ref())
        .and_then(|t| Timestamp::parse(&t.0.to_string()).ok());
    JobState::Running {
        failed,
        tries: u32::try_from(spec.and_then(|s| s.backoff_limit).unwrap_or(6)).unwrap_or(0) + 1,
        limit,
        late: started.is_none_or(|at| crate::past(at, wait, now)),
        last,
    }
}

/// The annotation on a pool's template that names what it rolled for, which
/// `rollsWith` writes.
const ROLLED_FOR: &str = "tenir.dev/rolled-for";

/// The label on every worker of a pool: Agent Substrate v1.0.0 and v1.0.1,
/// cmd/atecontroller/internal/controllers/workerpool_apply.go.
const POOL_LABEL: &str = "ate.dev/worker-pool";

/// The time a roll of a pool's workers has, from its start. It is over the 80
/// minutes without progress after which Kubernetes itself fails such a roll
/// (`progressDeadlineSeconds`, in the same file): a worker has an hour to end.
const ROLL_WITHIN: Duration = Duration::from_secs(2 * 60 * 60);

/// When an object was last changed, its status and its scale apart. Writing
/// the same again moves no time.
fn changed(meta: &ObjectMeta) -> Option<Timestamp> {
    meta.managed_fields
        .iter()
        .flatten()
        .filter(|f| f.subresource.as_deref().unwrap_or_default().is_empty())
        .filter_map(|f| f.time.as_ref())
        .chain(&meta.creation_timestamp)
        .max_by_key(|t| t.0)
        .and_then(|t| Timestamp::parse(&t.0.to_string()).ok())
}

/// Why the pool's workers' resources, which its template names, are not
/// those of its Deployment's worker container yet, if they are not: what was
/// compared, and what was found. Only a settings change of the pool's worker
/// size asks this (see `roll_state`).
///
/// It rests on Agent Substrate's controller copying the pool's
/// `spec.template.resources` unchanged into the worker container of the
/// pool's Deployment, as upstream's `workerpool_apply.go` reads. That is not
/// yet seen on a cluster. So it fails safe: each quantity the pool names is
/// compared by its value (`2` and `2000m` are the same), a quantity that does
/// not parse only by its text, and a Deployment without a container named
/// `worker` (or a single container) differs. A controller that copies in
/// another way keeps the roll unknown until its time is up, and the step then
/// fails with these words, which name the field, the container and both
/// values, so that ops can tell it from a roll that hangs.
fn resources_differ(pool: &DynamicObject, spec: Option<&PodSpec>) -> Option<String> {
    use tenir_record::values::Quantity;
    const UNSEEN: &str = "compared by value; Tenir expects Agent Substrate's controller to copy the \
         pool's resources unchanged into its Deployment, which is not yet seen on a cluster";
    let wanted = &pool.data["spec"]["template"]["resources"];
    let asks_some = ["requests", "limits"]
        .iter()
        .any(|part| wanted[part].as_object().is_some_and(|n| !n.is_empty()));
    if !asks_some {
        return None;
    }
    let containers: Vec<_> = spec
        .map(|s| s.containers.iter().collect())
        .unwrap_or_default();
    // The worker's container, or the only one.
    let Some(container) = containers
        .iter()
        .find(|c| c.name == "worker")
        .or_else(|| (containers.len() == 1).then(|| &containers[0]))
    else {
        let names: Vec<_> = containers.iter().map(|c| c.name.as_str()).collect();
        return Some(format!(
            "its Deployment has no container named worker to compare with the pool's \
             spec.template.resources (its containers: {}; {UNSEEN})",
            if names.is_empty() {
                "none".to_owned()
            } else {
                names.join(", ")
            }
        ));
    };
    let resources = container.resources.clone().unwrap_or_default();
    for (part, held) in [
        ("requests", &resources.requests),
        ("limits", &resources.limits),
    ] {
        let Some(names) = wanted[part].as_object() else {
            continue;
        };
        for (name, value) in names {
            let asked = match value {
                serde_json::Value::String(t) => t.clone(),
                other => other.to_string(),
            };
            let has = held.as_ref().and_then(|h| h.get(name)).map(|q| q.0.clone());
            let same = has.as_deref().is_some_and(|has| {
                match (Quantity::parse(has), Quantity::parse(&asked)) {
                    (Ok(a), Ok(b)) => a == b,
                    _ => has == asked,
                }
            });
            if !same {
                return Some(format!(
                    "the pool's spec.template.resources.{part}.{name} is {asked}, and its \
                     Deployment's container {} has {} ({UNSEEN})",
                    container.name,
                    has.as_deref().unwrap_or("none")
                ));
            }
        }
    }
    None
}

/// What a pool's template says it rolled for.
fn rolled_for(pool: &DynamicObject) -> Option<&str> {
    pool.data["spec"]["template"]["annotations"][ROLLED_FOR].as_str()
}

/// A pool's roll, judged as `kubectl rollout status` judges one. The pool's
/// own status has no generation and counts no new workers, so the truth is
/// its Deployment, once that follows the pool. A worker that still ends runs
/// as before, so a roll is done only when none is left: `ending` counts them.
fn roll_state(
    pool: &DynamicObject,
    deployment: Option<&Deployment>,
    ending: usize,
    to: &str,
    now: Timestamp,
) -> RollState {
    // The roll starts with the last change of the pool or of its Deployment,
    // which Agent Substrate's controller makes to follow the pool.
    let started = [
        changed(&pool.metadata),
        deployment.and_then(|d| changed(&d.metadata)),
    ]
    .into_iter()
    .flatten()
    .max_by_key(|t| t.as_jiff());
    let rolling = |why: String| RollState::Rolling {
        why,
        limit: ROLL_WITHIN,
        late: started.is_none_or(|at| crate::past(at, ROLL_WITHIN, now)),
    };
    let mark = rolled_for(pool).unwrap_or_default();
    // A `to` that names a pack and no release asks only that the workers run
    // the pool's template as it is, whatever release it was rolled for: the
    // roll that a settings change of the pool starts, at the version it is
    // at.
    let settings = !to.contains(' ');
    let to = if settings { mark } else { to };
    if mark != to {
        return rolling(format!("its template is for {mark}, not yet for {to}"));
    }
    let Some(deployment) = deployment else {
        return rolling("it has no Deployment yet".into());
    };
    let spec = deployment.spec.clone().unwrap_or_default();
    let status = deployment.status.clone().unwrap_or_default();
    let image = pool.data["spec"]["workerImage"]
        .as_str()
        .unwrap_or_default();
    let template_mark = spec
        .template
        .metadata
        .as_ref()
        .and_then(|m| m.annotations.as_ref()?.get(ROLLED_FOR))
        .map(String::as_str);
    let wanted = i64::from(spec.replicas.unwrap_or(1));
    if template_mark != Some(to)
        || !images(spec.template.spec.as_ref()).contains(&image.to_owned())
        || pool.data["spec"]["replicas"].as_i64().unwrap_or(0) != wanted
    {
        return rolling("its Deployment does not follow it yet".into());
    }
    // A settings change of the pool's worker size: Agent Substrate's
    // controller copies the pool's `template.resources` into its Deployment
    // once Argo CD has applied it, and until then the Deployment has not
    // begun the roll, while its old workers are all ready. An upgrade of the
    // pool (a `to` with a release) never asks this, and waits for exactly what
    // it waited for before: its template mark moves with every release, so
    // the roll cannot be taken for done before it starts.
    if settings && let Some(why) = resources_differ(pool, spec.template.spec.as_ref()) {
        return rolling(format!(
            "its Deployment does not hold the pool's worker size yet: {why}"
        ));
    }
    if status.observed_generation.unwrap_or(0) < deployment.metadata.generation.unwrap_or(0) {
        return rolling("Kubernetes has not looked at its Deployment's new template yet".into());
    }
    if let Some(c) = status.conditions.iter().flatten().find(|c| {
        c.type_ == "Progressing" && c.reason.as_deref() == Some("ProgressDeadlineExceeded")
    }) {
        return RollState::Failed {
            why: format!(
                "Kubernetes says that its roll failed: {}",
                c.message.as_deref().unwrap_or("ProgressDeadlineExceeded")
            ),
        };
    }
    if wanted == 0 {
        return RollState::Failed {
            why: "it wants no worker".into(),
        };
    }
    let count = |n: Option<i32>| i64::from(n.unwrap_or(0));
    let updated = count(status.updated_replicas);
    let old = count(status.replicas) - updated;
    let ready = count(status.ready_replicas);
    let available = count(status.available_replicas);
    if updated < wanted {
        rolling(format!("{updated} of {wanted} workers are new"))
    } else if old > 0 {
        rolling(format!("{old} old workers are left"))
    } else if ready < wanted || available < wanted {
        rolling(format!(
            "of {wanted} new workers {ready} are ready and {available} available"
        ))
    } else if ending > 0 {
        rolling(format!("{ending} workers have not ended yet"))
    } else {
        RollState::Done { workers: wanted }
    }
}

/// The last lines of a failed container's log, as its pod's status holds
/// them, on one line: without secrets, and without what Markdown would read
/// as anything but text.
fn last_lines(message: &str) -> Option<String> {
    let filtered = tenir_secrets::filter(message).text;
    let lines: Vec<String> = filtered
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect();
    let text: String = lines[lines.len().saturating_sub(3)..]
        .join(" / ")
        .chars()
        .map(|c| if c == '`' { '\'' } else { c })
        .filter(|c| !c.is_control())
        .collect();
    let long = text.chars().count().saturating_sub(500);
    let text: String = text.chars().skip(long).collect();
    (!text.is_empty()).then_some(text)
}

impl KubeProbe {
    /// The end of the log of the Job's last failed try, as its pod's status
    /// holds it: the keeper reads pods, and no log of another namespace.
    async fn last_words(&self, namespace: &str, job: &str) -> Option<String> {
        let pods = self
            .reader
            .list_in::<Pod>(
                namespace,
                &ListParams::default().labels(&format!("batch.kubernetes.io/job-name={job}")),
            )
            .await
            .ok()?;
        pods.items
            .iter()
            .filter_map(|p| p.status.as_ref())
            .flat_map(|s| s.container_statuses.iter().flatten())
            .filter_map(|c| c.state.as_ref()?.terminated.as_ref())
            .filter(|t| t.exit_code != 0)
            .max_by_key(|t| t.finished_at.as_ref().map(|at| at.0))
            .and_then(|t| last_lines(t.message.as_deref()?))
    }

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
    async fn ready_pods(&self, namespace: &str, selector: &str) -> Result<Vec<String>, String> {
        let pods = self
            .reader
            .list_in::<Pod>(namespace, &ListParams::default().labels(selector))
            .await
            .map_err(text)?;
        Ok(pods
            .items
            .iter()
            .filter(|p| p.metadata.deletion_timestamp.is_none() && !ended(p))
            .filter(|p| {
                p.status.as_ref().is_some_and(|s| {
                    s.phase.as_deref() == Some("Running")
                        && s.conditions
                            .iter()
                            .flatten()
                            .any(|c| c.type_ == "Ready" && c.status == "True")
                })
            })
            .filter_map(|p| p.metadata.name.clone())
            .collect())
    }
    async fn lease(&self, namespace: &str, name: &str) -> Result<Option<LeaseRead>, String> {
        Ok(self
            .reader
            .get_in::<Lease>(namespace, name)
            .await
            .map_err(text)?
            .map(|l| {
                let spec = l.spec.unwrap_or_default();
                LeaseRead {
                    holder: spec.holder_identity.unwrap_or_default(),
                    version: l.metadata.resource_version.unwrap_or_default(),
                    seconds: spec.lease_duration_seconds.map(i64::from),
                }
            }))
    }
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
                    pre_stop_sleeps: pre_stop_sleeps(
                        d.spec.as_ref().and_then(|s| s.template.spec.as_ref()),
                    ),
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
                    pre_stop_sleeps: pre_stop_sleeps(
                        s.spec.as_ref().and_then(|s| s.template.spec.as_ref()),
                    ),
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
                    pre_stop_sleeps: pre_stop_sleeps(
                        d.spec.as_ref().and_then(|s| s.template.spec.as_ref()),
                    ),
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

    async fn config_value(
        &self,
        namespace: &str,
        name: &str,
        key: &str,
    ) -> Result<Option<String>, String> {
        let map = self
            .reader
            .get_in::<ConfigMap>(namespace, name)
            .await
            .map_err(text)?;
        Ok(map.and_then(|m| m.data?.get(key).cloned()))
    }

    async fn deployment_args(
        &self,
        namespace: &str,
        deployment: &str,
        container: &str,
    ) -> Result<Option<ArgsRolled>, String> {
        let Some(found) = self
            .reader
            .get_in::<Deployment>(namespace, deployment)
            .await
            .map_err(text)?
        else {
            return Ok(None);
        };
        let spec = found.spec.clone().unwrap_or_default();
        let template = container_arguments(spec.template.spec.as_ref(), container);
        let selector = spec
            .selector
            .match_labels
            .iter()
            .flatten()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(",");
        // Its pods, by its `matchLabels`. One that selects by expressions
        // alone has none listed here, and fails the check as one without
        // pods: never a pass.
        let pods = if selector.is_empty() {
            Vec::new()
        } else {
            self.reader
                .list_in::<Pod>(namespace, &ListParams::default().labels(&selector))
                .await
                .map_err(text)?
                .items
        };
        let (rolling, stalled) = deployment_roll(&found);
        Ok(Some(ArgsRolled {
            template,
            pods: pods
                .iter()
                .filter(|p| !ended(p))
                .map(|p| {
                    (
                        p.metadata.name.clone().unwrap_or_default(),
                        container_arguments(p.spec.as_ref(), container),
                    )
                })
                .collect(),
            rolling,
            stalled,
        }))
    }

    async fn actor_templates(&self, atespace: &str) -> Result<Vec<String>, String> {
        use tenir_substrate::control::ActorExt;
        let config = self
            .substrate
            .as_ref()
            .ok_or_else(|| "the keeper has no access to Agent Substrate's API".to_owned())?;
        let control = tenir_substrate::Control::connect(config)
            .await
            .map_err(text)?;
        let actors = control.list_actors(atespace).await.map_err(text)?;
        Ok(actors.iter().map(|a| a.template().to_owned()).collect())
    }

    async fn access_policy(&self, atespace: Option<&str>) -> Result<PolicyRead, String> {
        let config = self
            .substrate
            .as_ref()
            .ok_or_else(|| "the keeper has no access to Agent Substrate's API".to_owned())?;
        let control = tenir_substrate::Control::connect(config)
            .await
            .map_err(text)?;
        let found = match atespace {
            Some(name) => control.get_atespace_access_policy(name).await,
            None => control.get_global_access_policy().await,
        };
        match found {
            Ok(policy) => Ok(PolicyRead::Found(bindings(&policy))),
            Err(tenir_substrate::ControlError::NotFound(_)) => Ok(PolicyRead::Missing),
            Err(tenir_substrate::ControlError::PermissionDenied(why)) => {
                Ok(PolicyRead::Refused(why))
            }
            Err(e) => Err(text(e)),
        }
    }

    async fn issuer_keys(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
        path: &str,
    ) -> Result<Result<usize, String>, String> {
        let ca = self
            .substrate
            .as_ref()
            .and_then(|c| c.tls.as_ref())
            .map(|t| t.ca_file.clone())
            .ok_or_else(|| "the keeper has no Agent Substrate trust bundle".to_owned())?;
        if !ca.exists() {
            return Err(format!("{} is not mounted", ca.display()));
        }
        let url = format!("https://{service}.{namespace}.svc:{port}{path}");
        Ok(match https_get(&ca, &url).await {
            Ok(body) => key_count(&body),
            Err(why) => Err(why),
        })
    }

    async fn init_finished(
        &self,
        namespace: &str,
        selector: &str,
        container: &str,
    ) -> Result<Vec<InitState>, String> {
        let pods = self
            .reader
            .list_in::<Pod>(namespace, &ListParams::default().labels(selector))
            .await
            .map_err(text)?;
        Ok(init_states(&pods.items, container))
    }

    async fn account_pull_secrets(
        &self,
        namespace: &str,
        account: &str,
    ) -> Result<Vec<String>, String> {
        let found = self
            .reader
            .get_in::<ServiceAccount>(namespace, account)
            .await
            .map_err(text)?;
        Ok(found
            .and_then(|a| a.image_pull_secrets)
            .into_iter()
            .flatten()
            .map(|s| s.name)
            .collect())
    }

    async fn pull_waits(
        &self,
        namespace: &str,
        selector: Option<&str>,
    ) -> Result<Vec<PullWait>, String> {
        let params = match selector {
            Some(selector) => ListParams::default().labels(selector),
            None => ListParams::default(),
        };
        let pods = self
            .reader
            .list_in::<Pod>(namespace, &params)
            .await
            .map_err(text)?;
        Ok(waiting_to_pull(&pods.items))
    }

    async fn bundle_changed(&self, signer: &str) -> Result<Option<jiff::Timestamp>, String> {
        let resource = ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk("certificates.k8s.io", "v1", "ClusterTrustBundle"),
            "clustertrustbundles",
        );
        let list = self
            .reader
            .list_dynamic(
                &resource,
                None,
                &ListParams::default().labels("podcert.ate.dev/canarying=live"),
            )
            .await
            .map_err(text)?;
        Ok(list
            .items
            .iter()
            .filter(|b| b.data["spec"]["signerName"].as_str() == Some(signer))
            .filter_map(|b| anchors_written(&b.metadata))
            .map(|t| t.as_jiff())
            .max())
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
    ) -> Result<Result<(u16, String), String>, String> {
        let host = format!("{service}.{namespace}.svc");
        Ok(get(&host, &host, port, path).await)
    }

    async fn endpoints(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
    ) -> Result<Vec<PodAddress>, String> {
        let Some(found) = self
            .reader
            .get_in::<Service>(namespace, service)
            .await
            .map_err(text)?
        else {
            return Ok(Vec::new());
        };
        // An endpoint slice names each port by the Service's port name, and
        // holds the pods' own port behind it.
        let Some(named) = found
            .spec
            .and_then(|spec| spec.ports)
            .into_iter()
            .flatten()
            .find(|p| p.port == i32::from(port))
            .map(|p| p.name.unwrap_or_default())
        else {
            return Ok(Vec::new());
        };
        let slices = self
            .reader
            .list_in::<EndpointSlice>(
                namespace,
                // The slices the cluster's own controller made from the
                // Service's selector, and no other: anyone who may write a
                // slice in the namespace could add an address to ask.
                &ListParams::default().labels(&format!(
                    "kubernetes.io/service-name={service},{MANAGED_BY}={ENDPOINT_SLICE_CONTROLLER}"
                )),
            )
            .await
            .map_err(text)?;
        let mut pods = Vec::new();
        for slice in slices.items {
            let Some(target) = slice
                .ports
                .iter()
                .flatten()
                .find(|p| p.name.clone().unwrap_or_default() == named)
                .and_then(|p| p.port)
                .and_then(|p| u16::try_from(p).ok())
            else {
                continue;
            };
            for endpoint in slice.endpoints.into_iter().flatten() {
                if endpoint
                    .conditions
                    .as_ref()
                    .and_then(|c| c.terminating)
                    .unwrap_or(false)
                {
                    continue;
                }
                let pod = endpoint.target_ref.as_ref().and_then(|r| r.name.clone());
                for address in endpoint.addresses {
                    pods.push(PodAddress {
                        pod: pod.clone().unwrap_or_else(|| address.clone()),
                        address,
                        port: target,
                    });
                }
            }
        }
        pods.sort();
        pods.dedup();
        Ok(pods)
    }

    async fn http_at(
        &self,
        host: &str,
        pod: &PodAddress,
        path: &str,
    ) -> Result<Result<(u16, String), String>, String> {
        Ok(get_body(&pod.address, host, pod.port, path).await)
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
        let last = if job.status.as_ref().and_then(|s| s.failed).unwrap_or(0) > 0 {
            self.last_words(namespace, name).await
        } else {
            None
        };
        Ok(Some(job_state(&job, last, crate::now())))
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

    /// The nodes and the pods that have not ended, read whole, judged by
    /// [`room_of`].
    async fn capacity(&self) -> Result<Room, String> {
        let nodes = self
            .reader
            .list::<k8s_openapi::api::core::v1::Node>(&ListParams::default())
            .await
            .map_err(|e| e.to_string())?;
        let pods = self
            .reader
            .list::<Pod>(&ListParams::default().fields(tenir_cluster::collect::RUNNING_PODS))
            .await
            .map_err(|e| e.to_string())?;
        Ok(room_of(&nodes.items, &pods.items))
    }

    async fn unschedulable(&self, namespace: &str) -> Result<Vec<Unscheduled>, String> {
        let pods = self
            .reader
            .list_in::<Pod>(namespace, &ListParams::default())
            .await
            .map_err(text)?;
        Ok(unschedulable_of(&pods.items))
    }

    async fn rolls(&self, to: &str) -> Result<Vec<(String, RollState)>, String> {
        // The pack `to` names, without its release: a pool that rolled for
        // another release of it is not there yet.
        let with = to.split(' ').next().unwrap_or(to);
        let pools = self
            .reader
            .list_dynamic(&worker_pools(), None, &ListParams::default())
            .await
            .map_err(text)?;
        let mut out = Vec::new();
        for pool in pools.items {
            if rolled_for(&pool).and_then(|mark| mark.split(' ').next()) != Some(with) {
                continue;
            }
            let namespace = pool.metadata.namespace.clone().unwrap_or_default();
            let name = pool.metadata.name.clone().unwrap_or_default();
            let deployment = self
                .reader
                .get_in::<Deployment>(&namespace, &name)
                .await
                .map_err(text)?;
            let workers = self
                .reader
                .list_in::<Pod>(
                    &namespace,
                    &ListParams::default().labels(&format!("{POOL_LABEL}={name}")),
                )
                .await
                .map_err(text)?;
            let ending = workers
                .items
                .iter()
                .filter(|p| p.metadata.deletion_timestamp.is_some())
                .count();
            let state = roll_state(&pool, deployment.as_ref(), ending, to, crate::now());
            out.push((format!("{namespace}/{name}"), state));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    /// A pod of the door, from its status as Kubernetes gives it.
    fn pod(name: &str, phase: &str, extra: Value) -> Pod {
        let mut pod = json!({
            "metadata": { "name": name },
            "spec": {
                "initContainers": [{ "name": "wait-for-keys", "image": "ghcr.io/tenir-dev/tenir:0.8.2@sha256:aaaa" }],
                "containers": [
                    { "name": "envoy", "image": "ghcr.io/agent-substrate/substrate/envoy-dataplane:v1.0.1" },
                    { "name": "key-relay", "image": "ghcr.io/tenir-dev/tenir:0.8.2@sha256:aaaa" },
                ],
            },
            "status": { "phase": phase },
        });
        merge(&mut pod, extra);
        serde_json::from_value(pod).unwrap()
    }

    fn merge(into: &mut Value, from: Value) {
        match (into, from) {
            (Value::Object(into), Value::Object(from)) => {
                for (k, v) in from {
                    merge(into.entry(k).or_insert(Value::Null), v);
                }
            }
            (into, from) => *into = from,
        }
    }

    fn waiting(name: &str, reason: &str, message: &str) -> Value {
        json!({
            "name": name,
            "image": "status-image",
            "imageID": "",
            "ready": false,
            "restartCount": 0,
            "state": { "waiting": { "reason": reason, "message": message } },
        })
    }

    fn running(name: &str) -> Value {
        json!({
            "name": name,
            "image": "status-image",
            "imageID": "",
            "ready": true,
            "restartCount": 0,
            "state": { "running": {} },
        })
    }

    /// Only the reasons of a failed pull count, in init containers too; pods
    /// that ended or are being deleted are left out; the image is the one
    /// the spec names, and the kubelet's message is kept.
    #[test]
    fn the_containers_that_wait_to_pull_are_read_from_the_pods() {
        let pods = vec![
            pod(
                "door-a",
                "Pending",
                json!({ "status": { "containerStatuses": [
                    running("envoy"),
                    waiting("key-relay", "ImagePullBackOff", "Back-off pulling image"),
                ] } }),
            ),
            pod(
                "door-b",
                "Pending",
                json!({ "status": { "initContainerStatuses": [
                    waiting("wait-for-keys", "ErrImagePull", "401 Unauthorized"),
                ] } }),
            ),
            // Waits for another reason.
            pod(
                "door-c",
                "Pending",
                json!({ "status": { "containerStatuses": [
                    waiting("key-relay", "CrashLoopBackOff", "back-off 5m0s"),
                    waiting("envoy", "CreateContainerConfigError", "secret not found"),
                ] } }),
            ),
            // Ended.
            pod(
                "door-d",
                "Failed",
                json!({ "status": { "containerStatuses": [
                    waiting("key-relay", "ErrImagePull", "not found"),
                ] } }),
            ),
            // Being deleted.
            pod(
                "door-e",
                "Pending",
                json!({
                    "metadata": { "deletionTimestamp": "2026-12-11T10:00:00Z" },
                    "status": { "containerStatuses": [
                        waiting("key-relay", "ErrImagePull", "not found"),
                    ] },
                }),
            ),
            // No status yet.
            serde_json::from_value(json!({ "metadata": { "name": "door-f" } })).unwrap(),
            // CRI-O: the registry refused the connection.
            pod(
                "door-g",
                "Pending",
                json!({ "status": { "containerStatuses": [
                    waiting("key-relay", "RegistryUnavailable", "image pull failed for x because the registry is unavailable: connection refused"),
                ] } }),
            ),
        ];
        assert_eq!(
            waiting_to_pull(&pods),
            vec![
                PullWait {
                    pod: "door-a".into(),
                    container: "key-relay".into(),
                    image: "ghcr.io/tenir-dev/tenir:0.8.2@sha256:aaaa".into(),
                    reason: "ImagePullBackOff".into(),
                    message: "Back-off pulling image".into(),
                },
                PullWait {
                    pod: "door-b".into(),
                    container: "wait-for-keys".into(),
                    image: "ghcr.io/tenir-dev/tenir:0.8.2@sha256:aaaa".into(),
                    reason: "ErrImagePull".into(),
                    message: "401 Unauthorized".into(),
                },
                PullWait {
                    pod: "door-g".into(),
                    container: "key-relay".into(),
                    image: "ghcr.io/tenir-dev/tenir:0.8.2@sha256:aaaa".into(),
                    reason: "RegistryUnavailable".into(),
                    message: "image pull failed for x because the registry is unavailable: connection refused".into(),
                },
            ]
        );
    }

    /// A CA certificate for the issuer test: nothing is signed with it,
    /// since the test's issuer never answers TLS.
    const ISSUER_CA: &str = "-----BEGIN CERTIFICATE-----
MIIBHDCBxAIJAMOtxQmXo7NoMAoGCCqGSM49BAMCMBYxFDASBgNVBAMMC2lzc3Vl
ci50ZXN0MCAXDTI2MTIxMDEzMzI1NFoYDzIxMjYxMTE2MTMzMjU0WjAWMRQwEgYD
VQQDDAtpc3N1ZXIudGVzdDBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABEM98xrs
5FO9xb+c5gY5VnkQr4s7S6M1YTAB6TaBc1870EYQM7CBtaOI99IjCdk1fBqYouRi
/d4TCBHwr93rpqIwCgYIKoZIzj0EAwIDRwAwRAIgAzDE+xSvV0xXMj0NxPwJ8Gbq
+IKPiVD16959folBZUoCIC7ztGg/FDNxeW9HhaGJlbTc/1Tic2ujdakI6lMQRS6e
-----END CERTIFICATE-----
";

    /// The variable that makes the issuer test its own child process,
    /// with the issuer's port.
    const ISSUER_CHILD: &str = "TENIR_TEST_ISSUER_PORT";

    /// The issuer's keys are read with no proxy from the keeper's
    /// environment. The read runs in a child process of this test binary,
    /// whose environment alone names a proxy, so that no other test sees
    /// it: the child connects to the issuer, and never to the proxy.
    #[test]
    fn the_issuer_s_keys_are_read_with_no_proxy_from_the_environment() {
        if let Some(port) = std::env::var_os(ISSUER_CHILD) {
            let dir = tempfile::TempDir::new().unwrap();
            let ca = dir.path().join("ca.pem");
            std::fs::write(&ca, ISSUER_CA).unwrap();
            let url = format!("https://127.0.0.1:{}/keys", port.to_string_lossy());
            let read = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(https_get(&ca, &url));
            assert!(read.is_err(), "the issuer speaks no TLS: {read:?}");
            return;
        }
        let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let issuer = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let through = format!("http://{}", proxy.local_addr().unwrap());
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "checks::probe::tests::the_issuer_s_keys_are_read_with_no_proxy_from_the_environment",
                "--test-threads=1",
            ])
            .env(ISSUER_CHILD, issuer.local_addr().unwrap().port().to_string())
            .env("HTTPS_PROXY", &through)
            .env("https_proxy", &through)
            .env("ALL_PROXY", &through)
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        proxy.set_nonblocking(true).unwrap();
        issuer.set_nonblocking(true).unwrap();
        assert!(
            proxy.accept().is_err(),
            "the read went through the environment's proxy"
        );
        assert!(issuer.accept().is_ok(), "the read reached the issuer");
    }

    /// A door pod that answers a redirect: the keeper judges the 302 as it
    /// came, and asks nothing of the place it names.
    #[tokio::test]
    async fn a_pod_s_redirect_is_its_answer_and_not_followed() {
        let elsewhere = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let there = elsewhere.local_addr().unwrap();
        let pod = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = pod.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut stream, _) = pod.accept().await.unwrap();
            let mut head = [0u8; 1024];
            let _ = stream.read(&mut head).await.unwrap();
            let answer = format!(
                "HTTP/1.1 302 Found\r\nlocation: http://{there}/loaded\r\ncontent-length: 4\r\nconnection: close\r\n\r\nmove"
            );
            stream.write_all(answer.as_bytes()).await.unwrap();
        });
        let (code, body) = get_body("127.0.0.1", "door-status.tenir-door.svc", port, "/loaded")
            .await
            .unwrap();
        assert_eq!((code, body.as_str()), (302, "move"));
        let asked = tokio::time::timeout(Duration::from_millis(500), elsewhere.accept()).await;
        assert!(asked.is_err(), "the redirect's target was asked");
    }

    const TO: &str = "agent-substrate v1.0.1";

    /// A pool of two workers as the record has it, changed at `START`.
    fn pool() -> DynamicObject {
        serde_json::from_value(json!({
            "apiVersion": "ate.dev/v1", "kind": "WorkerPool",
            "metadata": {
                "name": "tenir-workers", "namespace": "tenir-workers",
                "creationTimestamp": "2026-11-01T10:00:00Z",
                "managedFields": [
                    { "manager": "argocd-controller", "operation": "Update", "time": START },
                    { "manager": "atecontroller", "operation": "Update", "subresource": "status",
                      "time": "2026-12-03T23:00:00Z" },
                ],
            },
            "spec": {
                "replicas": 2, "workerImage": "ateworker:new",
                "template": { "annotations": { ROLLED_FOR: TO } },
            },
            "status": { "replicas": 2, "readyReplicas": 2 },
        }))
        .unwrap()
    }

    /// The pool's Deployment at the end of its roll, with `edit` made to it.
    fn deployment(edit: impl Fn(&mut Value)) -> Deployment {
        let mut value = json!({
            "metadata": {
                "name": "tenir-workers", "namespace": "tenir-workers", "generation": 4,
                "creationTimestamp": "2026-11-01T10:00:00Z",
                "managedFields": [
                    { "manager": "atecontroller", "operation": "Apply", "time": START },
                    { "manager": "kube-controller-manager", "operation": "Update",
                      "subresource": "status", "time": "2026-12-03T23:00:00Z" },
                ],
            },
            "spec": {
                "replicas": 2,
                "selector": { "matchLabels": { POOL_LABEL: "tenir-workers" } },
                "template": {
                    "metadata": { "annotations": { ROLLED_FOR: TO } },
                    "spec": { "containers": [{ "name": "worker", "image": "ateworker:new" }] },
                },
            },
            "status": {
                "observedGeneration": 4, "replicas": 2, "updatedReplicas": 2,
                "readyReplicas": 2, "availableReplicas": 2,
                "conditions": [{ "type": "Progressing", "status": "True",
                    "reason": "NewReplicaSetAvailable" }],
            },
        });
        edit(&mut value);
        serde_json::from_value(value).unwrap()
    }

    fn roll(edit: impl Fn(&mut Value)) -> RollState {
        roll_state(&pool(), Some(&deployment(edit)), 0, TO, at(5))
    }

    /// Why a roll that goes on is not done, inside its time.
    fn rolling(state: RollState) -> String {
        match state {
            RollState::Rolling {
                why, late: false, ..
            } => why,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_roll_is_done_when_every_worker_is_new_and_available() {
        assert_eq!(roll(|_| {}), RollState::Done { workers: 2 });
    }

    /// What the check before this one passed: the old workers are ready.
    #[test]
    fn old_workers_that_are_ready_are_no_roll() {
        let acted = |d: &mut Value| d["status"]["updatedReplicas"] = json!(0);
        assert_eq!(rolling(roll(acted)), "0 of 2 workers are new");
        let unseen = |d: &mut Value| d["status"]["observedGeneration"] = json!(3);
        assert!(rolling(roll(unseen)).contains("has not looked"));
        let image = |d: &mut Value| {
            d["spec"]["template"]["spec"]["containers"][0]["image"] = json!("ateworker:old");
        };
        assert!(rolling(roll(image)).contains("does not follow it"));
        let mark = |d: &mut Value| {
            d["spec"]["template"]["metadata"]["annotations"][ROLLED_FOR] =
                json!("agent-substrate v1.0.0");
        };
        assert!(rolling(roll(mark)).contains("does not follow it"));
        let size = |d: &mut Value| d["spec"]["replicas"] = json!(1);
        assert!(rolling(roll(size)).contains("does not follow it"));
        let old = |d: &mut Value| d["status"]["replicas"] = json!(3);
        assert_eq!(rolling(roll(old)), "1 old workers are left");
        assert!(rolling(roll_state(&pool(), None, 0, TO, at(5))).contains("no Deployment"));
        let before = roll_state(
            &pool(),
            Some(&deployment(|_| {})),
            0,
            "agent-substrate v1.0.2",
            at(5),
        );
        assert_eq!(
            rolling(before),
            "its template is for agent-substrate v1.0.1, not yet for agent-substrate v1.0.2"
        );
        let ends = roll_state(&pool(), Some(&deployment(|_| {})), 1, TO, at(5));
        assert_eq!(rolling(ends), "1 workers have not ended yet");
    }

    /// What the check before this one failed after a minute: a roll that goes
    /// well, one worker at a time.
    #[test]
    fn a_roll_that_goes_on_is_waited_for() {
        let one = |d: &mut Value| {
            d["status"]["updatedReplicas"] = json!(1);
            d["status"]["readyReplicas"] = json!(1);
            d["status"]["availableReplicas"] = json!(1);
        };
        assert_eq!(rolling(roll(one)), "1 of 2 workers are new");
        for count in ["readyReplicas", "availableReplicas"] {
            let starting = |d: &mut Value| d["status"][count] = json!(1);
            assert!(
                rolling(roll(starting)).contains("of 2 new workers"),
                "{count}"
            );
        }
    }

    /// The limit runs from the last change of the pool or its Deployment, and
    /// a status that moves does not move it.
    #[test]
    fn a_roll_past_its_limit_is_late() {
        let late = |minutes, edit: &dyn Fn(&mut Value)| {
            let found = deployment(|d| {
                d["status"]["updatedReplicas"] = json!(1);
                edit(d);
            });
            match roll_state(&pool(), Some(&found), 0, TO, at(minutes)) {
                RollState::Rolling { late, limit, .. } => {
                    assert_eq!(limit, Duration::from_secs(7200));
                    late
                }
                other => panic!("{other:?}"),
            }
        };
        assert!(!late(119, &|_| {}));
        assert!(late(120, &|_| {}));
        let later = |d: &mut Value| {
            d["metadata"]["managedFields"][0]["time"] = json!("2026-12-03T10:30:00Z");
        };
        assert!(!late(149, &later));
        assert!(late(150, &later));
        let done = roll_state(&pool(), Some(&deployment(|_| {})), 0, TO, at(500));
        assert_eq!(done, RollState::Done { workers: 2 });
    }

    #[test]
    fn a_roll_that_kubernetes_says_failed_is_failed() {
        let failed = roll(|d| {
            d["status"]["updatedReplicas"] = json!(1);
            d["status"]["conditions"] = json!([{ "type": "Progressing", "status": "False",
                "reason": "ProgressDeadlineExceeded",
                "message": "ReplicaSet \"w-1\" has timed out progressing." }]);
        });
        let RollState::Failed { why } = failed else {
            panic!("{failed:?}");
        };
        assert!(why.contains("timed out progressing"), "{why}");
        // The same words of a roll before this one say nothing.
        let unseen = roll(|d| {
            d["status"]["observedGeneration"] = json!(3);
            d["status"]["conditions"] = json!([{ "type": "Progressing", "status": "False",
                "reason": "ProgressDeadlineExceeded" }]);
        });
        assert!(rolling(unseen).contains("has not looked"));
        let empty = deployment(|d| d["spec"]["replicas"] = json!(0));
        let mut none = pool();
        none.data["spec"]["replicas"] = json!(0);
        assert!(matches!(
            roll_state(&none, Some(&empty), 0, TO, at(5)),
            RollState::Failed { .. }
        ));
    }

    const START: &str = "2026-12-03T10:00:00Z";

    fn job(failed: u32, limit: Option<u32>, conditions: serde_json::Value) -> Job {
        let mut spec = json!({ "backoffLimit": 2, "template": { "spec": { "containers": [] } } });
        if let Some(limit) = limit {
            spec["activeDeadlineSeconds"] = json!(limit);
        }
        serde_json::from_value(json!({
            "metadata": { "name": "agent-substrate-install", "creationTimestamp": START },
            "spec": spec,
            "status": { "startTime": START, "failed": failed, "conditions": conditions },
        }))
        .unwrap()
    }

    fn at(minutes: i64) -> Timestamp {
        let start = Timestamp::parse(START).unwrap().as_jiff();
        Timestamp::from_jiff(start + jiff::SignedDuration::from_mins(minutes))
    }

    /// The pool as a settings change of its worker size leaves it, once
    /// Argo CD has applied it: two CPUs.
    fn resized_pool() -> DynamicObject {
        let mut pool = pool();
        pool.data["spec"]["template"]["resources"] = json!({
            "requests": { "cpu": "2", "memory": "4Gi" },
            "limits": { "cpu": "2", "memory": "4Gi" },
        });
        pool
    }

    /// The worker container's resources in the Deployment.
    fn sized(cpu: &str, memory: &str) -> impl Fn(&mut Value) {
        let (cpu, memory) = (cpu.to_owned(), memory.to_owned());
        move |d: &mut Value| {
            d["spec"]["template"]["spec"]["containers"][0]["resources"] = json!({
                "requests": { "cpu": cpu, "memory": memory },
                "limits": { "cpu": cpu, "memory": memory },
            });
        }
    }

    /// A settings change's roll names the pack alone: the pool's own mark
    /// stands for the release, and the roll is judged as an upgrade's.
    #[test]
    fn a_roll_without_a_release_is_judged_on_the_pool_s_own_mark() {
        assert_eq!(
            roll_state(
                &pool(),
                Some(&deployment(|_| {})),
                0,
                "agent-substrate",
                at(5)
            ),
            RollState::Done { workers: 2 }
        );
        let why = rolling(roll_state(
            &pool(),
            Some(&deployment(|d| d["status"]["updatedReplicas"] = json!(1))),
            0,
            "agent-substrate",
            at(5),
        ));
        assert_eq!(why, "1 of 2 workers are new");
    }

    /// A new worker size: Argo CD has applied the pool, and its controller
    /// has not copied the size into the Deployment yet, whose old workers
    /// are all ready. That is no roll done: the roll has not begun.
    #[test]
    fn a_new_worker_size_is_no_roll_until_the_deployment_takes_it() {
        let why = rolling(roll_state(
            &resized_pool(),
            Some(&deployment(sized("1", "2Gi"))),
            0,
            "agent-substrate",
            at(5),
        ));
        assert!(
            why.contains(
                "the pool's spec.template.resources.requests.cpu is 2, and its Deployment's \
                 container worker has 1 (compared by value"
            ),
            "{why}"
        );
        // Taken, as the API server writes it, and rolled.
        assert_eq!(
            roll_state(
                &resized_pool(),
                Some(&deployment(sized("2000m", "4096Mi"))),
                0,
                "agent-substrate",
                at(5)
            ),
            RollState::Done { workers: 2 }
        );
        // Taken, and Kubernetes has not looked at the new template yet.
        let why = rolling(roll_state(
            &resized_pool(),
            Some(&deployment(|d| {
                sized("2", "4Gi")(d);
                d["metadata"]["generation"] = json!(5);
            })),
            0,
            "agent-substrate",
            at(5),
        ));
        assert!(why.contains("has not looked at"), "{why}");
    }

    /// An upgrade of the pool waits for what it waited for before the
    /// settings change's comparison of the worker size: a Deployment whose
    /// resources differ from the pool's in a way that does not matter (a
    /// unit written another way, another size, a container added beside the
    /// worker's, no resources copied at all) rolls as it did.
    #[test]
    fn an_upgrade_s_roll_does_not_compare_the_worker_size() {
        type Edit = Box<dyn Fn(&mut Value)>;
        let harmless: [Edit; 4] = [
            Box::new(sized("2000m", "4096Mi")),
            Box::new(sized("1", "2Gi")),
            Box::new(|d: &mut Value| {
                d["spec"]["template"]["spec"]["containers"] = json!([
                    { "name": "ateworker", "image": "ateworker:new",
                      "resources": { "requests": { "cpu": "1" } } },
                    { "name": "proxy", "image": "envoy:1" },
                ]);
            }),
            Box::new(|_: &mut Value| {}),
        ];
        for edit in harmless {
            assert_eq!(
                roll_state(&resized_pool(), Some(&deployment(edit)), 0, TO, at(5)),
                RollState::Done { workers: 2 }
            );
        }
    }

    /// A settings change of the worker size fails safe: a Deployment that
    /// never comes to hold the pool's resources, or whose worker container
    /// is not found, keeps the roll unknown, and late, failed, with words that
    /// say what was compared and what was found.
    #[test]
    fn a_worker_size_the_deployment_never_takes_fails_with_what_was_compared() {
        let two = |d: &mut Value| {
            d["spec"]["template"]["spec"]["containers"] = json!([
                { "name": "ateworker", "image": "ateworker:new",
                  "resources": { "requests": { "cpu": "2", "memory": "4Gi" },
                                 "limits": { "cpu": "2", "memory": "4Gi" } } },
                { "name": "proxy", "image": "envoy:1" },
            ]);
        };
        let why = rolling(roll_state(
            &resized_pool(),
            Some(&deployment(two)),
            0,
            "agent-substrate",
            at(5),
        ));
        assert!(
            why.contains(
                "has no container named worker to compare with the pool's \
                 spec.template.resources (its containers: ateworker, proxy"
            ),
            "{why}"
        );
        assert!(why.contains("not yet seen on a cluster"), "{why}");
        let late = roll_state(
            &resized_pool(),
            Some(&deployment(sized("1", "2Gi"))),
            0,
            "agent-substrate",
            at(500),
        );
        let RollState::Rolling {
            why, late: true, ..
        } = late
        else {
            panic!("{late:?}");
        };
        assert!(
            why.contains(
                "resources.requests.cpu is 2, and its Deployment's container worker has 1"
            ),
            "{why}"
        );
        // A quantity that does not parse is compared by its text.
        let mut odd = resized_pool();
        odd.data["spec"]["template"]["resources"] = json!({ "limits": { "cpu": "two" } });
        assert!(
            rolling(roll_state(
                &odd,
                Some(&deployment(sized("2", "4Gi"))),
                0,
                "agent-substrate",
                at(5)
            ))
            .contains("resources.limits.cpu is two, and its Deployment's container worker has 2")
        );
    }

    /// A smaller pool: the Deployment follows the pool's replicas, and a
    /// worker that still ends is no roll done.
    #[test]
    fn a_smaller_pool_is_no_roll_while_a_worker_still_ends() {
        let mut smaller = pool();
        smaller.data["spec"]["replicas"] = json!(1);
        let why = rolling(roll_state(
            &smaller,
            Some(&deployment(|_| {})),
            0,
            "agent-substrate",
            at(5),
        ));
        assert_eq!(why, "its Deployment does not follow it yet");
        let one = |d: &mut Value| {
            d["spec"]["replicas"] = json!(1);
            d["status"]["replicas"] = json!(1);
            d["status"]["updatedReplicas"] = json!(1);
            d["status"]["readyReplicas"] = json!(1);
            d["status"]["availableReplicas"] = json!(1);
        };
        let why = rolling(roll_state(
            &smaller,
            Some(&deployment(one)),
            1,
            "agent-substrate",
            at(5),
        ));
        assert_eq!(why, "1 workers have not ended yet");
        assert_eq!(
            roll_state(
                &smaller,
                Some(&deployment(one)),
                0,
                "agent-substrate",
                at(5)
            ),
            RollState::Done { workers: 1 }
        );
    }

    #[test]
    fn a_key_set_counts_its_keys_and_anything_else_says_what_it_was() {
        assert_eq!(
            key_count(br#"{"keys":[{"kty":"RSA","kid":"a"},{"kty":"EC","kid":"b"}]}"#),
            Ok(2)
        );
        assert_eq!(key_count(br#"{"keys":[]}"#), Ok(0));
        // A key is an object with a `kty`.
        for body in [
            r#"{"keys":[{}]}"#,
            r#"{"keys":[{"kty":""}]}"#,
            r#"{"keys":["a"]}"#,
            r#"{"keys":[{"kty":"RSA"},{"kid":"b"}]}"#,
        ] {
            assert!(
                key_count(body.as_bytes())
                    .unwrap_err()
                    .contains("not an object with a `kty`"),
                "{body}"
            );
        }
        assert!(key_count(b"<html>").unwrap_err().contains("no JSON"));
        assert!(
            key_count(br#"{"issuer":"x"}"#)
                .unwrap_err()
                .contains("no `keys`")
        );
    }

    /// A roll is done only once Kubernetes looked at the template, every
    /// replica is new and available, and no old one is left; past its
    /// progress deadline it says so.
    #[test]
    fn a_router_s_roll_is_judged_as_kubectl_judges_one() {
        let deployment = |status: serde_json::Value| -> Deployment {
            serde_json::from_value(serde_json::json!({
                "metadata": { "name": "atenet-router", "generation": 3 },
                "spec": {
                    "replicas": 2,
                    "selector": { "matchLabels": { "app": "atenet-router" } },
                    "template": { "spec": { "containers": [] } }
                },
                "status": status
            }))
            .unwrap()
        };
        let done = serde_json::json!({
            "observedGeneration": 3, "replicas": 2, "updatedReplicas": 2,
            "readyReplicas": 2, "availableReplicas": 2
        });
        assert_eq!(deployment_roll(&deployment(done.clone())), (None, None));
        let mut unseen = done.clone();
        unseen["observedGeneration"] = 2.into();
        assert!(
            deployment_roll(&deployment(unseen))
                .0
                .unwrap()
                .contains("not looked at")
        );
        let mut half = done.clone();
        half["updatedReplicas"] = 1.into();
        assert_eq!(
            deployment_roll(&deployment(half)).0.as_deref(),
            Some("1 of 2 pods are new")
        );
        let mut old = done.clone();
        old["replicas"] = 3.into();
        assert_eq!(
            deployment_roll(&deployment(old)).0.as_deref(),
            Some("1 old pods are left")
        );
        let mut unavailable = done.clone();
        unavailable["availableReplicas"] = 1.into();
        assert_eq!(
            deployment_roll(&deployment(unavailable)).0.as_deref(),
            Some("1 of 2 new pods are available")
        );
        let mut stalled = done;
        stalled["updatedReplicas"] = 1.into();
        stalled["conditions"] = serde_json::json!([{
            "type": "Progressing", "status": "False",
            "reason": "ProgressDeadlineExceeded",
            "message": "ReplicaSet \"atenet-router-7f\" has timed out progressing."
        }]);
        let (rolling, stalled) = deployment_roll(&deployment(stalled));
        assert!(rolling.is_some());
        assert!(stalled.unwrap().contains("timed out progressing"));
    }

    /// An evicted or finished egress pod of an old ReplicaSet is no pod to
    /// restart, and one being deleted is on its way out: both are left out.
    #[test]
    fn pods_that_ended_or_are_deleted_are_left_out_of_the_init_states() {
        let pod = |name: &str, phase: &str, deleted: bool| -> Pod {
            let mut meta = serde_json::json!({
                "name": name, "creationTimestamp": "2026-12-01T00:00:00Z"
            });
            if deleted {
                meta["deletionTimestamp"] = "2026-12-02T00:00:00Z".into();
            }
            serde_json::from_value(serde_json::json!({
                "metadata": meta,
                "status": {
                    "phase": phase,
                    "startTime": "2026-12-01T00:00:05Z",
                    "initContainerStatuses": [{
                        "name": "merge-upstream-ca", "ready": false, "restartCount": 0,
                        "image": "x", "imageID": "",
                        "state": { "terminated": {
                            "exitCode": 0, "finishedAt": "2026-12-01T00:00:09Z"
                        } }
                    }]
                }
            }))
            .unwrap()
        };
        let found = init_states(
            &[
                pod("running", "Running", false),
                pod("evicted", "Failed", false),
                pod("finished", "Succeeded", false),
                pod("leaving", "Running", true),
            ],
            "merge-upstream-ca",
        );
        assert_eq!(
            found,
            [InitState {
                pod: "running".into(),
                started: Some("2026-12-01T00:00:05Z".parse().unwrap()),
                ended: Some("2026-12-01T00:00:09Z".parse().unwrap()),
            }]
        );
    }

    /// Only the entry that owns the trust anchors moves a bundle's time:
    /// another writer's label does not.
    #[test]
    fn only_the_writer_of_the_trust_anchors_moves_a_bundle_s_time() {
        let meta: ObjectMeta = serde_json::from_value(serde_json::json!({
            "name": "servicedns-primary-bundle",
            "creationTimestamp": "2026-01-01T00:00:00Z",
            "managedFields": [
                {
                    "manager": "podcertcontroller", "operation": "Update",
                    "time": "2026-06-01T00:00:00Z", "fieldsType": "FieldsV1",
                    "fieldsV1": { "f:metadata": { "f:labels": {} },
                                  "f:spec": { "f:signerName": {}, "f:trustBundle": {} } }
                },
                {
                    "manager": "kubectl-label", "operation": "Update",
                    "time": "2026-09-01T00:00:00Z", "fieldsType": "FieldsV1",
                    "fieldsV1": { "f:metadata": { "f:labels": { "f:team": {} } } }
                }
            ]
        }))
        .unwrap();
        assert_eq!(
            anchors_written(&meta),
            Timestamp::parse("2026-06-01T00:00:00Z").ok()
        );
        let created: ObjectMeta = serde_json::from_value(serde_json::json!({
            "name": "b", "creationTimestamp": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        assert_eq!(
            anchors_written(&created),
            Timestamp::parse("2026-01-01T00:00:00Z").ok()
        );
    }

    #[test]
    fn a_container_s_arguments_are_found_by_its_name() {
        let spec: PodSpec = serde_json::from_value(serde_json::json!({
            "containers": [
                { "name": "envoy", "args": ["--a"] },
                { "name": "atenet-router", "args": ["router", "--ingress-allowed-spiffe-ids=x,y"] },
                { "name": "bare" }
            ]
        }))
        .unwrap();
        assert_eq!(
            container_arguments(Some(&spec), "atenet-router"),
            Some(vec![
                "router".into(),
                "--ingress-allowed-spiffe-ids=x,y".into()
            ])
        );
        assert_eq!(container_arguments(Some(&spec), "bare"), Some(Vec::new()));
        assert_eq!(container_arguments(Some(&spec), "other"), None);
        assert_eq!(container_arguments(None, "bare"), None);
    }

    #[test]
    fn a_job_that_failed_once_and_may_try_again_still_runs() {
        assert_eq!(
            job_state(&job(1, Some(1500), json!([])), None, at(6)),
            JobState::Running {
                failed: 1,
                tries: 3,
                limit: Duration::from_secs(1500),
                late: false,
                last: None,
            }
        );
    }

    #[test]
    fn a_job_that_used_all_its_tries_failed() {
        let ended = json!([{ "type": "Failed", "status": "True", "reason": "BackoffLimitExceeded",
            "message": "Job has reached the specified backoff limit" }]);
        assert_eq!(
            job_state(&job(3, Some(1500), ended), Some("no".into()), at(17)),
            JobState::Failed {
                why: "Job has reached the specified backoff limit".into(),
                tries: 3,
                last: Some("no".into()),
            }
        );
    }

    /// At its own limit Kubernetes ends a Job, which takes a moment; a Job
    /// without one has the time a step's objects have.
    #[test]
    fn a_job_that_hangs_past_its_limit_is_late() {
        let late = |limit, minutes| match job_state(&job(0, limit, json!([])), None, at(minutes)) {
            JobState::Running { late, .. } => late,
            other => panic!("{other:?}"),
        };
        assert!(!late(Some(1500), 26));
        assert!(late(Some(1500), 27));
        assert!(!late(None, 29));
        assert!(late(None, 30));
    }

    #[test]
    fn a_try_s_last_words_are_its_last_lines_as_plain_text() {
        assert_eq!(
            last_lines("one\ntwo\n\n  three `x`\r\n\u{1b}Error:  rollout timed out\n").as_deref(),
            Some("two / three 'x' / Error: rollout timed out")
        );
        assert_eq!(last_lines(" \n"), None);
        assert_eq!(last_lines(&"x".repeat(2000)).unwrap().len(), 500);
    }

    #[test]
    fn a_try_s_last_words_hold_no_secret() {
        let key = format!("AKIA{}", "IOSFODNN7EXAMPLQ");
        let said = last_lines(&format!("aws_access_key_id = {key}")).unwrap();
        assert!(!said.contains(&key), "{said}");
    }

    fn node(name: &str, cpu: &str, memory: &str, extra: Value) -> k8s_openapi::api::core::v1::Node {
        let mut node = json!({
            "metadata": { "name": name },
            "spec": {},
            "status": { "allocatable": { "cpu": cpu, "memory": memory } },
        });
        merge(&mut node, extra);
        serde_json::from_value(node).unwrap()
    }

    /// A running pod on `node`, or waiting for one with none, whose one
    /// container requests `cpu` and `memory`.
    fn bound(name: &str, node: Option<&str>, cpu: &str, memory: &str) -> Pod {
        let mut spec = json!({
            "containers": [{ "name": "c", "resources": { "requests": { "cpu": cpu, "memory": memory } } }],
        });
        if let Some(node) = node {
            spec["nodeName"] = json!(node);
        }
        serde_json::from_value(json!({
            "metadata": { "name": name },
            "spec": spec,
            "status": { "phase": if node.is_some() { "Running" } else { "Pending" } },
        }))
        .unwrap()
    }

    /// Free room is the schedulable nodes' allocatable less the requests of
    /// the pods bound to them: a tainted control plane's static pods, a
    /// cordoned node's pods and a pod that waits for a node count against
    /// nothing.
    #[test]
    fn the_room_counts_only_the_pods_bound_to_the_schedulable_nodes() {
        let nodes = vec![
            node("worker-a", "4", "8Gi", json!({})),
            node("worker-b", "2", "4Gi", json!({})),
            node(
                "control-plane",
                "4",
                "8Gi",
                json!({ "spec": { "taints": [{ "key": "node-role.kubernetes.io/control-plane", "effect": "NoSchedule" }] } }),
            ),
            node(
                "cordoned",
                "8",
                "16Gi",
                json!({ "spec": { "unschedulable": true } }),
            ),
        ];
        let pods = vec![
            bound("app", Some("worker-a"), "500m", "512Mi"),
            bound("other", Some("worker-b"), "1500m", "1Gi"),
            bound("etcd", Some("control-plane"), "2", "4Gi"),
            bound("left", Some("cordoned"), "6", "8Gi"),
            bound("waits", None, "3", "2Gi"),
        ];
        let room = room_of(&nodes, &pods);
        let c = &room.capacity;
        assert_eq!(
            (
                c.allocatable_cpu_millis,
                c.allocatable_memory_bytes >> 20,
                c.requested_cpu_millis,
                c.requested_memory_bytes >> 20,
                c.taking_pods
            ),
            (6000, 12 << 10, 2000, 1536, 2)
        );
        assert_eq!(
            c.held_back
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .len(),
            2
        );
        assert_eq!(
            room.nodes,
            [
                NodeRoom {
                    node: "worker-a".into(),
                    free_cpu_millis: 3500,
                    free_memory_bytes: 7680 << 20,
                },
                NodeRoom {
                    node: "worker-b".into(),
                    free_cpu_millis: 500,
                    free_memory_bytes: 3 << 30,
                },
            ]
        );
        assert_eq!(room.freest().unwrap().node, "worker-a");
        assert!(room.fits_a_node(3500, 7 << 30));
        assert!(
            !room.fits_a_node(3600, 1 << 30),
            "4 CPU free in all, 3500m at most on one node"
        );
        assert_eq!(
            room.free_words(),
            "the schedulable nodes have 4 CPU and 10.5 GiB free in all, the freest, worker-a, 3500m CPU and 7.5 GiB"
        );
    }

    /// A pod waits for a node when it is Pending with the scheduler's
    /// `Unschedulable`; one being deleted, or Pending for another reason
    /// (its image pulls), does not.
    #[test]
    fn the_pods_that_wait_for_a_node_are_read_with_the_scheduler_s_words() {
        let unschedulable = json!({ "status": { "conditions": [{
            "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
            "message": "0/1 nodes are available: 1 Insufficient cpu. preemption: 0/1 nodes are available: 1 No preemption victims found for incoming pod.",
        }] } });
        let pods = vec![
            pod("workers-a", "Pending", unschedulable.clone()),
            pod(
                "workers-b",
                "Pending",
                json!({ "status": { "conditions": [{ "type": "PodScheduled", "status": "True" }] } }),
            ),
            pod("workers-c", "Running", json!({})),
            pod(
                "workers-d",
                "Pending",
                json!({ "metadata": { "deletionTimestamp": "2026-12-11T09:00:00Z" }, "status": unschedulable["status"].clone() }),
            ),
        ];
        assert_eq!(
            unschedulable_of(&pods),
            [Unscheduled {
                pod: "workers-a".into(),
                message: "0/1 nodes are available: 1 Insufficient cpu. preemption: 0/1 nodes are available: 1 No preemption victims found for incoming pod.".into(),
            }]
        );
    }

    /// A server that answers and keeps the connection open, as one that
    /// ignores `Connection: close` does: it answers `answer` to the first
    /// request and holds the connection for a minute.
    async fn holding(answer: &'static str) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut head = [0u8; 1024];
            let _ = stream.read(&mut head).await;
            stream.write_all(answer.as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        port
    }

    #[tokio::test]
    async fn an_answer_is_read_to_its_length_and_not_to_the_connection_s_end() {
        let port = holding(
            "HTTP/1.1 503 Service Unavailable\r\ncontent-type: text/plain\r\ncontent-length: 25\r\n\r\nserving no key set: none\n",
        )
        .await;
        let started = Instant::now();
        let found = get("127.0.0.1", "door-status.tenir-door.svc", port, "/keys/pod").await;
        assert_eq!(found, Ok((503, "serving no key set: none\n".to_owned())));
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
        let port = holding("HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}").await;
        let found = get("127.0.0.1", "door-status.tenir-door.svc", port, "/keys/pod").await;
        assert_eq!(found.map(|(code, _)| code), Ok(200));
    }

    #[tokio::test]
    async fn an_answer_with_no_length_on_a_connection_kept_open_is_what_came_in_time() {
        let port =
            holding("HTTP/1.1 503 Service Unavailable\r\ncontent-type: text/plain\r\n\r\nnone\n")
                .await;
        let found = get("127.0.0.1", "door-status.tenir-door.svc", port, "/keys/pod").await;
        assert_eq!(found, Ok((503, "none\n".to_owned())));
    }

    #[test]
    fn what_is_not_an_http_answer_is_cut_as_a_body_is() {
        assert_eq!(
            http_answer(b"<b>[x](https://y.example)</b> @ops `run`\r\nmore"),
            Err(
                "not an HTTP answer, it began: `?b??x?(https://y.example)?/b? ?ops ?run?`"
                    .to_owned()
            )
        );
        assert_eq!(http_answer(b""), Err("not an HTTP answer".to_owned()));
    }

    #[test]
    fn an_answer_is_complete_at_a_200_or_at_its_length() {
        assert!(answer_complete(b"HTTP/1.1 200 OK\r\n"));
        assert!(!answer_complete(b"HTTP/1.1 503 Service Unavailable\r\n"));
        assert!(!answer_complete(
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\n\r\nno"
        ));
        assert!(answer_complete(
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\n\r\nnone"
        ));
        // Without a length, only the server's end of the connection ends it.
        assert!(!answer_complete(
            b"HTTP/1.1 503 Service Unavailable\r\n\r\nnone"
        ));
    }
}
