// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a placed model is in the cluster, from `models` in `platform.yaml`
//! and the charter alone.
//!
//! - `system/tenir-models-<team>/models.yaml`: the namespace of a team's
//!   models with its quota, the right of KServe's controller to write there,
//!   the account that proves a version, and the keeper's right to read why a
//!   server did not come up.
//! - `system/tenir-models-<team>/fetch.yaml` and `keeper-fetch.yaml`: what is
//!   around the Job that fetches the files of the team's models, where the
//!   charter names a class of volumes for them ([`super::model_fetch`]).
//! - `system/tenir-models-<team>/proof.yaml` and `keeper-proof.yaml`: what is
//!   around the Jobs that prove a version ([`super::model_proof`]).
//! - `models/<team>/<model>/<id>-server.yaml`: the version's model server, a
//!   KServe `LLMInferenceService` that has no router of KServe's, with the
//!   Service of its pods and who may reach them.
//! - `models/<team>/<model>/<id>-router.yaml`: the version's router, which
//!   says which pod should answer a request, and what it reads.
//! - `models/<team>/<model>/scaler.yaml`: by what the copies of the version that
//!   serves follow its callers, where they do ([`super::model_scale`]).
//! - `models/<team>/<model>/checkpoints.yaml`: the volume that holds the
//!   model's files, where the charter names a class of volumes for them.
//!
//! A version whose files are being fetched has no server and no router: only
//! the volume and what is around its fetch are there, and no GPU is held. Nor
//! has a model that is stopped, until its team says how it goes on.
//!
//! The door in front of models ([`super::model_door`]) calls these by the
//! names that its functions give.
//!
//! KServe's preset starts the server through a shell, with `eval`, so the
//! model's name and every argument keep to characters that a shell does not
//! read.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tenir_record::charter::{Charter, GpuType};
pub use tenir_record::model::checkpoints_claim;
use tenir_record::model::{
    BATCH_TOKENS, GPU_SHARE, ModelPhase, ModelVersion, PlacedModel, Router, SHARED_MI,
};
use tenir_record::traffic::PlacedClass;
use tenir_record::values::{ModelSource, Quantity, RegistryPath};
use tenir_record::{Name, Platform, RecordPath, RelPath, Tree};

use super::argo::SYNC_WAVE;
use super::model_door::{
    self, POD_PORT, PROOF_ACCOUNT, ROUTER_HEALTH_PORT, ROUTER_HEALTH_SERVICE, ROUTER_PORT,
    models_namespace, objective_name, pods_service, router_service, version_name,
};
use super::model_proof::load::sha256;
use super::model_proof::{self, PROOF_CPU_M, PROOF_MEMORY_MI};
use super::{Generated, Marks, RenderError, door, model_fetch, model_scale, system, yaml};
use crate::index::Index;
use crate::needs::{MODEL_DOOR, PROMETHEUS};

/// The pack that runs models. Its images are what a model's router and the
/// fetch of its files run, on a KServe that the cluster had too.
pub const PACK: &str = "kserve";

/// Which of a checkpoint's files are fetched: the weights as safetensors,
/// and what says how to read them and the tokens. No code and no pickle.
pub const FETCHED_FILES: &[&str] = &["*.safetensors", "*.json", "*.txt", "*.jinja", "*.model"];
/// The file that the fetch of a checkpoint into a volume writes last. A
/// server waits for it.
pub const FETCH_DONE: &str = ".tenir-complete";

/// What the Job that fetches a checkpoint into a volume may ask for and
/// use. The quota of a team's models holds one, beside one that proves a version.
pub const FETCH_CPU_M: u64 = 1_000;
pub const FETCH_MEMORY_MI: u64 = 4_096;

/// What a version's router asks for, and the most memory it may use.
const ROUTER_CPU_M: u64 = 500;
const ROUTER_MEMORY_MI: u64 = 1_024;
const ROUTER_LIMIT_MI: u64 = 4_096;
/// The most routers that run at once for each GPU of a team: a version has
/// one GPU at least and one router, and a change of the router starts the
/// new one before it stops the old.
const ROUTERS_PER_GPU: u64 = 2;
/// The port of the router's own numbers.
const ROUTER_METRICS_PORT: u16 = 9090;
/// Where API servers listen: a policy sees the port behind the Service
/// `kubernetes`, which is 443 with most clouds and 6443 with kubeadm.
const API_SERVER_PORTS: [u16; 2] = [443, 6443];
/// How long a stopping router still takes new questions. It says "not
/// serving" from the first second, so the door asks it none after the next
/// health check; it then ends the streams it has, without a limit of its own.
const ROUTER_DRAIN: &str = "30s";

/// How long before the kubelet kills a pod that stops, for a server and for
/// a router: the time a stopping door waits for its answers
/// ([`model_door::STOP_MOST_SECONDS`]), and 5 seconds to exit.
///
/// The server's pre-stop, KServe's, sleeps 15 seconds, in which it still takes
/// requests, and KServe gives the server what is left but 5 seconds to finish
/// them. The router needs as long, since an answer passes through it to its
/// last token.
pub const STOP_GRACE_SECONDS: u64 = model_door::STOP_MOST_SECONDS + 5;

/// The same for a server or a router that no longer answers its liveness
/// probe: what is frozen finishes no answer, so nothing waits for it. The
/// server's pre-stop takes 15 seconds of it.
pub const FROZEN_GRACE_SECONDS: u64 = 30;

/// The Role and the RoleBinding of the keeper's right to read the log of a
/// server.
const LOGS_ROLE: &str = "tenir-keeper-logs";

/// How long a server has to start before the kubelet starts it again from the
/// beginning: an hour, since a large model is read from a volume first. One
/// that takes longer never comes up.
pub const STARTUP_SECONDS: u32 = 60 * 60;
/// How often it is asked meanwhile whether it started.
const STARTUP_PERIOD_SECONDS: u32 = 10;
/// The container of a version's server.
pub const SERVER: &str = "main";
/// The one before it that waits until the volume holds the model's files.
pub const WAITER: &str = "wait-for-checkpoint";

/// The label of a node's GPUs, as the device plugin counts them.
pub const GPU: &str = "nvidia.com/gpu";
/// The preset's volume at `/dev/shm`, which it gives [`SHARED_MI`].
const SHARED_VOLUME: &str = "dshm";
/// The files of `/dev/shm` that hold a CPU tier. The server names a new one at
/// each start and removes it only when it stops in order.
const TIER_FILES: &str = "/dev/shm/vllm_offload_*";
/// The name that KServe gives the volume of a `pvc://` source, which it then
/// does not add again: one pod mounts one claim once.
const SOURCE_VOLUME: &str = "kserve-pvc-source";
/// The container by which KServe fetches a source itself.
pub const FETCHER: &str = "storage-initializer";
/// The annotation by which KServe finds the Secret that a source is read
/// with.
const SECRET_ANNOTATION: &str = "serving.kserve.io/secretName";

/// After the platform's components, as the workloads' own files.
const WAVE: u32 = 100_000;

const HEADER: &str = "# Generated by Tenir from the models in platform.yaml. Change the model instead of this file.\n";

/// The priority of each class for the router, in the order the classes
/// have: 100, 90, 80 and so on for those with a promise, and -10, -20 and so
/// on for those without one, which the router refuses first.
pub fn priorities(classes: &[PlacedClass]) -> Vec<(&Name, i32)> {
    let (mut promised, mut sheddable) = (110, 0);
    classes
        .iter()
        .map(|class| {
            let next = if class.promise.slo().is_some() {
                &mut promised
            } else {
                &mut sheddable
            };
            *next -= 10;
            (&class.name, *next)
        })
        .collect()
}

/// The folder of [`checkpoints_claim`] that a source is fetched into: the
/// first 12 characters of its commit, or of the SHA-256 of its address when
/// it has none, as in an object store. None for a source that is a volume,
/// which nothing fetches.
pub fn checkpoint_folder(source: &ModelSource) -> Option<String> {
    if source.is_a_volume() {
        return None;
    }
    Some(match source.revision() {
        Some(commit) => commit.chars().take(12).collect(),
        None => Sha256::digest(source.as_str())
            .iter()
            .take(6)
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    })
}

/// `text` when a shell reads nothing in it.
fn plain(text: &str) -> Result<&str, String> {
    let read = |c: char| !(c.is_ascii_alphanumeric() || "._/@:=,+-".contains(c));
    if text.is_empty() || text.contains(read) {
        return Err(format!(
            "{text:?} would reach the model server through a shell: only letters, digits and . _ / @ : = , + - may"
        ));
    }
    Ok(text)
}

/// `source` when its files are only read. An `oci://` address runs an image
/// beside the server and `oci+native://` mounts one, and nothing pins either.
fn read_only(source: &str) -> Result<&str, String> {
    if ["hf://", "s3://", "pvc://"]
        .iter()
        .any(|scheme| source.starts_with(scheme))
    {
        return Ok(source);
    }
    Err(format!(
        "{source} is not where a model may come from: only hf://, s3:// and pvc:// are"
    ))
}

/// The shell's words that wait until `file` is there. A shell that is a
/// container's first process ignores SIGTERM unless it says what to do, and
/// hears it only between two commands or in a `wait`.
fn wait_for(file: &str) -> String {
    format!("trap 'exit 143' TERM; until [ -e {file} ]; do sleep 5 & wait $!; done")
}

/// The arguments of a version's server, each one word.
fn arguments(version: &ModelVersion) -> Result<Vec<String>, String> {
    let mut arguments = vec![
        format!("--max-model-len={}", version.max_model_len),
        format!("--gpu-memory-utilization=0.{GPU_SHARE:02}"),
        format!("--max-num-batched-tokens={BATCH_TOKENS}"),
        "--load-format=safetensors".to_owned(),
        "--enable-prefix-caching".to_owned(),
        // A streamed answer says how many tokens it took, whoever asks, and in
        // every piece of it: the router needs the last to time a token.
        "--enable-force-include-usage".to_owned(),
    ];
    if version.gpu.count > 1 {
        arguments.push(format!("--tensor-parallel-size={}", version.gpu.count));
    }
    if let Some(cache) = version.kv_cache {
        arguments.push(format!("--kv-cache-dtype={}", cache.as_str()));
    }
    if let Some(tokens) = version.mtp {
        // The dotted form of a JSON argument, which needs no braces.
        arguments.push("--speculative-config.method=mtp".to_owned());
        arguments.push(format!(
            "--speculative-config.num_speculative_tokens={tokens}"
        ));
    }
    for argument in &arguments {
        plain(argument)?;
    }
    Ok(arguments)
}

/// The profile of a version's router, as its `--config-text`.
fn profile(router: Router) -> Result<String, String> {
    let scorers: &[(&str, u32)] = match router {
        Router::Blind => &[],
        // What KServe v0.21.0 gives this router by default, written out so
        // that an upgrade changes it only where people see it. The last one
        // favours, for a prompt that no pod has read before, the pod that
        // took such a prompt the longest ago, so that the caches fill evenly.
        Router::CacheAware => &[
            ("queue-scorer", 2),
            ("kv-cache-utilization-scorer", 2),
            ("prefix-cache-scorer", 3),
            ("no-hit-lru-scorer", 2),
        ],
        Router::Precise => {
            return Err("this release has no precise router: write blind or cacheAware".to_owned());
        }
    };
    let picker = if scorers.is_empty() {
        "random-picker"
    } else {
        "max-score-picker"
    };
    let plugins: Vec<Value> = ["single-profile-handler"]
        .into_iter()
        .chain(scorers.iter().map(|(kind, _)| *kind))
        .chain([picker])
        .map(|kind| json!({ "type": kind }))
        .collect();
    let steps: Vec<Value> = scorers
        .iter()
        .map(|(kind, weight)| json!({ "pluginRef": kind, "weight": weight }))
        .chain([json!({ "pluginRef": picker })])
        .collect();
    Ok(door::yaml(&json!({
        "apiVersion": "llm-d.ai/v1alpha1",
        "kind": "EndpointPickerConfig",
        "plugins": plugins,
        "schedulingProfiles": [{ "name": "default", "plugins": steps }],
    })))
}

/// The digest of what the cluster runs `version` by, as `files`, those of a
/// record, have it: its server and its router, with their images, CPU, memory
/// and nodes, and the pack that runs them, whose preset has the image of the
/// model server. A proof is of a version run by these.
pub fn runs_on(
    files: &BTreeMap<String, Vec<u8>>,
    cluster: &Name,
    model: &PlacedModel,
    version: &ModelVersion,
) -> String {
    let (team, name, id) = (&model.team, &model.name, &version.id);
    let of = [
        format!(
            "platform/{cluster}/{}/{team}/{name}/{id}-",
            Tree::Models.dir()
        ),
        format!("platform/{cluster}/{}/{PACK}/", Tree::Serving.dir()),
    ];
    let mut digest = Sha256::new();
    for (path, bytes) in files {
        if !of.iter().any(|of| path.starts_with(of.as_str())) {
            continue;
        }
        digest.update(path.as_bytes());
        // When it is applied changes with what else is on the platform, and
        // nothing of what runs.
        let lines = bytes.split(|byte| *byte == b'\n');
        for line in lines.filter(|l| {
            !l.windows(SYNC_WAVE.len())
                .any(|w| w == SYNC_WAVE.as_bytes())
        }) {
            digest.update(line);
            digest.update(b"\n");
        }
    }
    sha256(&digest.finalize())
}

/// An amount of memory in whole MiB, rounded down.
fn mi(quantity: &Quantity) -> u64 {
    quantity.whole_mi()
}

/// `amount` with the largest of `units` that leaves a whole number, each unit
/// `step` times the one before.
///
/// Kubernetes writes an amount this way when it writes an object again.
/// KServe updates the objects it reads, and an amount written another way
/// would then differ from the record for good.
fn canonical(mut amount: u64, step: u64, units: &[&str]) -> String {
    let mut unit = 0;
    while amount != 0 && amount.is_multiple_of(step) && unit + 1 < units.len() {
        amount /= step;
        unit += 1;
    }
    format!("{amount}{}", if amount == 0 { "" } else { units[unit] })
}

/// CPU, from thousandths of one.
pub(super) fn cpu(milli: u64) -> String {
    canonical(milli, 1_000, &["m", "", "k", "M"])
}

/// Memory, from MiB.
pub(super) fn memory(mi: u64) -> String {
    canonical(mi, 1_024, &["Mi", "Gi", "Ti", "Pi"])
}

/// A number of things.
fn number(count: u64) -> String {
    canonical(count, 1_000, &["", "k", "M"])
}

fn milli(quantity: &Quantity) -> u64 {
    whole(quantity.millis())
}

fn whole(amount: u128) -> u64 {
    u64::try_from(amount).unwrap_or(u64::MAX)
}

/// The namespace of the cluster's Prometheus, when the charter names one by
/// its Service: `<name>.<namespace>`, alone or with `.svc` and what follows
/// it. One at another address is not in the cluster, and no policy can name
/// it.
fn prometheus_namespace(charter: &Charter) -> Option<&str> {
    let address = charter.must_reuse.prometheus.as_ref()?.as_str();
    let (_, rest) = address.split_once("://")?;
    let host = rest.split(['/', ':']).next()?;
    let mut parts = host.split('.').skip(1);
    let namespace = parts.next()?;
    matches!(parts.next(), None | Some("svc")).then_some(namespace)
}

/// The namespace of the Prometheus that reads the models' numbers: the
/// cluster's, when the charter names it by its Service, before Tenir's own.
pub(super) fn numbers_namespace<'a>(
    platform: &Platform,
    charter: Option<&'a Charter>,
) -> Option<&'a str> {
    charter
        .and_then(prometheus_namespace)
        .or(own_prometheus(platform).then_some("tenir-prometheus"))
}

/// Whether the platform has Tenir's own Prometheus.
fn own_prometheus(platform: &Platform) -> bool {
    let mut components = platform.components.iter();
    components.any(|c| c.pack.as_str() == PROMETHEUS)
}

/// What every object of the models is made with.
struct Making<'a> {
    charter: &'a Charter,
    /// The images of the router and of what fetches a source.
    router_image: String,
    fetch_image: String,
    prometheus: Option<&'a str>,
}

impl Making<'_> {
    /// The class of the volumes that hold checkpoints, when there is one.
    fn storage_class(&self) -> Option<&str> {
        Some(self.charter.checkpoint_class()?.as_str())
    }

    fn read_secret(&self) -> Option<&Name> {
        self.charter.checkpoints.as_ref()?.read_secret.as_ref()
    }

    /// Who reads a pod's numbers at `port`, as a policy's rule: Prometheus
    /// itself and not its whole namespace, since a server answers prompts on
    /// the same port. Its operator and its chart both set the label.
    fn numbers(&self, port: u16) -> Option<Value> {
        self.prometheus.map(|namespace| {
            json!({
                "from": [{
                    "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": namespace } },
                    "podSelector": { "matchLabels": { "app.kubernetes.io/name": "prometheus" } },
                }],
                "ports": [{ "protocol": "TCP", "port": port }],
            })
        })
    }
}

/// The labels of a model's objects. The team and the model are two, since
/// both together can be longer than a label's 63 characters.
fn labels(model: &PlacedModel) -> Value {
    json!({
        "app.kubernetes.io/managed-by": "tenir",
        "tenir.dev/team": model.team.as_str(),
        "tenir.dev/model": model.name.as_str(),
    })
}

/// The label that tells the pods of a version's server, which KServe makes,
/// from the others that it may make for it.
pub const SERVER_POD_LABEL: (&str, &str) = ("kserve.io/component", "workload");

/// One version of a model, and what its objects share.
struct Of<'a> {
    model: &'a PlacedModel,
    version: &'a ModelVersion,
    gpu: &'a GpuType,
    namespace: String,
    name: String,
}

impl Of<'_> {
    fn metadata(&self, name: &str) -> Value {
        let mut labels = labels(self.model);
        labels["tenir.dev/version"] = json!(self.version.id);
        json!({ "name": name, "namespace": self.namespace, "labels": labels })
    }

    /// The labels that KServe gives the version's pods.
    fn pods(&self) -> Value {
        let (component, workload) = SERVER_POD_LABEL;
        json!({
            "app.kubernetes.io/name": self.name,
            "app.kubernetes.io/part-of": "llminferenceservice",
            component: workload,
        })
    }

    fn router(&self) -> String {
        router_service(self.model, self.version)
    }

    fn router_pods(&self) -> Value {
        json!({ "app.kubernetes.io/name": self.router() })
    }
}

/// The pods of the door, as a policy's peer.
pub(super) fn the_door() -> Value {
    json!({
        "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": model_door::NAMESPACE } },
        "podSelector": { "matchLabels": { "app.kubernetes.io/name": model_door::SERVICE } },
    })
}

/// What the restricted Pod Security level asks of a container.
pub(super) fn restricted() -> Value {
    json!({
        "allowPrivilegeEscalation": false,
        "readOnlyRootFilesystem": true,
        "capabilities": { "drop": ["ALL"] },
    })
}

/// And of a pod. The images name a user that is not root, by its number.
pub(super) fn restricted_pod() -> Value {
    json!({ "runAsNonRoot": true, "seccompProfile": { "type": "RuntimeDefault" } })
}

/// How large a version's CPU tier is, in MiB, once the rest of a copy's memory
/// is enough for the engine.
fn cpu_tier(version: &ModelVersion, memory_mi: u64) -> Result<Option<u64>, String> {
    let (Some(tier), Some(size)) = (&version.cpu_tier, version.cpu_tier_mi()) else {
        return Ok(None);
    };
    let most = version.cpu_tier_most_mi(memory_mi);
    if size <= most {
        return Ok(Some(size));
    }
    let kept = match most {
        0 => version.engine_mi(),
        _ => memory_mi - most,
    };
    let why = format!(
        "one copy has {} of memory in all, by the charter's memoryPerGpu, and the engine needs {} of it",
        memory(memory_mi),
        memory(kept)
    );
    Err(if most == 0 {
        format!("cpuTier is {tier}, and there is no room for one: {why}")
    } else {
        format!(
            "cpuTier is {tier}, and may be {} at most: {why}",
            memory(most)
        )
    })
}

/// A version's model server: what KServe runs, the Service of its pods, and
/// who may reach them.
fn server(of: &Of<'_>, making: &Making<'_>) -> Result<Vec<Value>, String> {
    let (model, version) = (of.model, of.version);
    let count = u64::from(version.gpu.count);
    let cpu = cpu(milli(&of.gpu.cpu_per_gpu) * count);
    let memory_mi = mi(&of.gpu.memory_per_gpu) * count;
    let gpus = number(count);
    if version.gpu.count > of.gpu.per_node {
        return Err(format!(
            "one copy has {count} GPUs of the type {}, and a node has {}",
            version.gpu.kind, of.gpu.per_node
        ));
    }
    let tier = cpu_tier(version, memory_mi)?;
    let memory_all = memory(memory_mi);
    let source = read_only(version.source.as_str())?;
    let folder = checkpoint_folder(&version.source);
    let claim = checkpoints_claim(&model.name);

    let mut metadata = of.metadata(&of.name);
    let mut pod = json!({
        "automountServiceAccountToken": false,
        "securityContext": restricted_pod(),
        "nodeSelector": of.gpu.nodes,
        "tolerations": [{ "key": GPU, "operator": "Exists", "effect": "NoSchedule" }],
        "terminationGracePeriodSeconds": STOP_GRACE_SECONDS,
        "containers": [{
            "name": SERVER,
            "args": arguments(version)?,
            "env": [
                { "name": "HF_HUB_OFFLINE", "value": "1" },
                { "name": "VLLM_NO_USAGE_STATS", "value": "1" },
                // PyTorch asks for the user's name. The image has one for its
                // own user, 2000, and none for another that the cluster picks.
                { "name": "USER", "value": "llm-d" },
            ],
            "resources": {
                "requests": { "cpu": cpu, "memory": memory_all, GPU: gpus },
                "limits": { "memory": memory_all, GPU: gpus },
            },
            "startupProbe": {
                "periodSeconds": STARTUP_PERIOD_SECONDS,
                "failureThreshold": STARTUP_SECONDS / STARTUP_PERIOD_SECONDS,
                "terminationGracePeriodSeconds": FROZEN_GRACE_SECONDS,
            },
            "livenessProbe": { "terminationGracePeriodSeconds": FROZEN_GRACE_SECONDS },
        }],
    });
    let mut volumes = Vec::new();
    if let Some(tier) = tier {
        // The server keeps the tier in one file of `/dev/shm`, and the
        // preset's volume there holds the rest alone.
        volumes.push(json!({
            "name": SHARED_VOLUME,
            "emptyDir": { "medium": "Memory", "sizeLimit": memory(tier + SHARED_MI) },
        }));
        // The volume outlives a container that was killed, and the file it
        // left would leave no room for the next one's. The server makes its
        // own long after this ran: the preset asks for its version first.
        pod["containers"][0]["lifecycle"] = json!({
            "postStart": { "exec": { "command": ["/bin/sh", "-c", format!("rm -f {TIER_FILES}")] } },
        });
    }
    // What the server's pod does before it starts, by where the files are:
    // it waits for the volume to hold them, fetches them itself, or neither.
    let (uri, fetches) = match (&folder, making.storage_class()) {
        (Some(folder), Some(_)) => {
            // A volume's folder that is not there is made by the kubelet, as
            // root, and the fetch could not write into it: the server's
            // container, which mounts it, starts only once the fetch is done.
            pod["initContainers"] = json!([{
                "name": WAITER,
                "image": making.fetch_image,
                "command": ["/bin/sh", "-c", wait_for(&format!("/checkpoints/{folder}/{FETCH_DONE}"))],
                "resources": { "requests": { "cpu": "10m", "memory": "32Mi" }, "limits": { "memory": "32Mi" } },
                "securityContext": restricted(),
                "volumeMounts": [{ "name": SOURCE_VOLUME, "mountPath": "/checkpoints", "readOnly": true }],
            }]);
            volumes.push(
                json!({ "name": SOURCE_VOLUME, "persistentVolumeClaim": { "claimName": claim } }),
            );
            (format!("pvc://{claim}/{folder}"), false)
        }
        (Some(_), None) => {
            // KServe's container, which writes as it does in its own image,
            // with what the server will have of the node.
            let mut security = restricted();
            security["readOnlyRootFilesystem"] = json!(false);
            pod["initContainers"] = json!([{
                "name": FETCHER,
                "env": [{ "name": "STORAGE_ALLOW_PATTERNS", "value": json!(FETCHED_FILES).to_string() }],
                "resources": {
                    "requests": { "cpu": cpu, "memory": memory_all },
                    "limits": { "cpu": cpu, "memory": memory_all },
                },
                "securityContext": security,
            }]);
            if let Some(secret) = making.read_secret() {
                metadata["annotations"] = json!({ SECRET_ANNOTATION: secret.as_str() });
            }
            (source.to_owned(), true)
        }
        (None, _) => (source.to_owned(), false),
    };
    if !volumes.is_empty() {
        pod["volumes"] = json!(volumes);
    }
    let mut spec = json!({
        "model": { "uri": uri, "name": plain(model.served_name.as_str())? },
        // One copy at a time, and never one more than the version has.
        "rolloutStrategy": { "maxSurge": 0, "maxUnavailable": 1 },
        "template": pod,
    });
    // Without a number KServe keeps the one that the Deployment has, which then
    // is KEDA's to change.
    if model.scales(version).is_none() {
        spec["replicas"] = json!(version.replicas);
    }
    if let Some(tier) = tier {
        spec["kvCacheOffloading"] = json!({ "cpu": memory(tier) });
    }

    let port = json!([{ "protocol": "TCP", "port": POD_PORT }]);
    let mut ingress = vec![json!({
        "from": [the_door(), { "podSelector": { "matchLabels": of.router_pods() } }],
        "ports": port,
    })];
    ingress.extend(making.numbers(POD_PORT));
    let egress = if fetches {
        // A policy cannot name the source's host.
        json!([
            { "ports": [{ "protocol": "UDP", "port": 53 }, { "protocol": "TCP", "port": 53 }] },
            { "ports": [{ "protocol": "TCP", "port": 443 }] },
        ])
    } else {
        json!([])
    };
    let pods = pods_service(model, version);
    let mut objects = vec![
        json!({
            "apiVersion": "serving.kserve.io/v1alpha2",
            "kind": "LLMInferenceService",
            "metadata": metadata,
            "spec": spec,
        }),
        json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": of.metadata(&pods),
            "spec": {
                "clusterIP": "None",
                "selector": of.pods(),
                "ports": [{ "name": "http", "port": POD_PORT, "targetPort": POD_PORT }],
            },
        }),
        json!({
            "apiVersion": "networking.k8s.io/v1",
            "kind": "NetworkPolicy",
            "metadata": of.metadata(&of.name),
            "spec": {
                "podSelector": { "matchLabels": of.pods() },
                "policyTypes": ["Ingress", "Egress"],
                "ingress": ingress,
                "egress": egress,
            },
        }),
    ];
    if version.replicas >= 2 {
        objects.push(json!({
            "apiVersion": "policy/v1",
            "kind": "PodDisruptionBudget",
            "metadata": of.metadata(&of.name),
            "spec": { "maxUnavailable": 1, "selector": { "matchLabels": of.pods() } },
        }));
    }
    Ok(objects)
}

/// A version's router, and what it reads: its pods and the classes.
fn router(of: &Of<'_>, making: &Making<'_>) -> Result<Vec<Value>, String> {
    let name = of.router();
    let profile = profile(of.version.router)?;
    let probe = |service: &str, period: u32| {
        json!({
            "grpc": { "port": ROUTER_HEALTH_PORT, "service": service },
            "periodSeconds": period,
        })
    };
    let mut liveness = probe("liveness", 10);
    liveness["terminationGracePeriodSeconds"] = json!(FROZEN_GRACE_SECONDS);
    let mut ingress = vec![json!({
        "from": [the_door()],
        "ports": [
            { "protocol": "TCP", "port": ROUTER_PORT },
            { "protocol": "TCP", "port": ROUTER_HEALTH_PORT },
        ],
    })];
    ingress.extend(making.numbers(ROUTER_METRICS_PORT));
    let api_server = API_SERVER_PORTS.map(|port| json!({ "protocol": "TCP", "port": port }));
    let mut objects = vec![
        json!({
            "apiVersion": "v1",
            "kind": "ServiceAccount",
            "metadata": of.metadata(&name),
        }),
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "Role",
            "metadata": of.metadata(&name),
            "rules": [
                { "apiGroups": [""], "resources": ["pods"], "verbs": ["get", "list", "watch"] },
                { "apiGroups": ["inference.networking.k8s.io"], "resources": ["inferencepools"], "verbs": ["get", "list", "watch"] },
                // It lists the rewrites too where the cluster has that kind,
                // which Tenir does not install.
                { "apiGroups": ["llm-d.ai"], "resources": ["inferenceobjectives", "inferencemodelrewrites"], "verbs": ["get", "list", "watch"] },
            ],
        }),
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "RoleBinding",
            "metadata": of.metadata(&name),
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": name },
            "subjects": [{ "kind": "ServiceAccount", "name": name, "namespace": of.namespace }],
        }),
        json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": of.metadata(&name),
            "spec": {
                "clusterIP": "None",
                "selector": of.router_pods(),
                "ports": [
                    { "name": "grpc", "port": ROUTER_PORT },
                    { "name": "health", "port": ROUTER_HEALTH_PORT },
                    { "name": "metrics", "port": ROUTER_METRICS_PORT },
                ],
            },
        }),
        json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": of.metadata(&name),
            "spec": {
                "replicas": 1,
                "strategy": { "type": "RollingUpdate", "rollingUpdate": { "maxSurge": 1, "maxUnavailable": 0 } },
                "selector": { "matchLabels": of.router_pods() },
                "template": {
                    "metadata": { "labels": of.router_pods() },
                    "spec": {
                        "serviceAccountName": name,
                        "terminationGracePeriodSeconds": STOP_GRACE_SECONDS,
                        "securityContext": restricted_pod(),
                        "containers": [{
                            "name": "router",
                            "image": making.router_image,
                            "args": [
                                format!("--pool-name={}", of.name),
                                format!("--pool-namespace={}", of.namespace),
                                format!("--grpc-port={ROUTER_PORT}"),
                                format!("--grpc-health-port={ROUTER_HEALTH_PORT}"),
                                format!("--metrics-port={ROUTER_METRICS_PORT}"),
                                // A policy says who reads them.
                                "--metrics-endpoint-auth=false",
                                // On that port the router would also show its
                                // memory, and it would send traces to a
                                // collector that nobody runs.
                                "--enable-pprof=false",
                                "--tracing=false",
                                format!("--drain-timeout={ROUTER_DRAIN}"),
                                format!("--config-text={profile}"),
                            ],
                            "ports": [
                                { "name": "grpc", "containerPort": ROUTER_PORT },
                                { "name": "health", "containerPort": ROUTER_HEALTH_PORT },
                                { "name": "metrics", "containerPort": ROUTER_METRICS_PORT },
                            ],
                            "readinessProbe": probe(ROUTER_HEALTH_SERVICE, 2),
                            "livenessProbe": liveness,
                            "securityContext": restricted(),
                            "resources": {
                                "requests": { "cpu": cpu(ROUTER_CPU_M), "memory": memory(ROUTER_MEMORY_MI) },
                                "limits": { "memory": memory(ROUTER_LIMIT_MI) },
                            },
                        }],
                    },
                },
            },
        }),
        json!({
            "apiVersion": "networking.k8s.io/v1",
            "kind": "NetworkPolicy",
            "metadata": of.metadata(&name),
            "spec": {
                "podSelector": { "matchLabels": of.router_pods() },
                "policyTypes": ["Ingress", "Egress"],
                "ingress": ingress,
                "egress": [
                    {
                        "to": [{
                            "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "kube-system" } },
                            "podSelector": { "matchLabels": { "k8s-app": "kube-dns" } },
                        }],
                        "ports": [{ "protocol": "UDP", "port": 53 }, { "protocol": "TCP", "port": 53 }],
                    },
                    // A policy cannot name the API server: it is no pod, and
                    // its address is the cluster's own.
                    { "ports": api_server },
                    {
                        "to": [{ "podSelector": { "matchLabels": of.pods() } }],
                        "ports": [{ "protocol": "TCP", "port": POD_PORT }],
                    },
                ],
            },
        }),
        json!({
            "apiVersion": "inference.networking.k8s.io/v1",
            "kind": "InferencePool",
            "metadata": of.metadata(&of.name),
            "spec": {
                "targetPorts": [{ "number": POD_PORT }],
                "selector": { "matchLabels": of.pods() },
                "endpointPickerRef": {
                    "kind": "Service",
                    "name": name,
                    "port": { "number": ROUTER_PORT },
                    "failureMode": "FailOpen",
                },
            },
        }),
    ];
    for (class, priority) in priorities(of.model.classes_for(of.version)) {
        objects.push(json!({
            "apiVersion": "llm-d.ai/v1alpha2",
            "kind": "InferenceObjective",
            "metadata": of.metadata(&objective_name(of.model, of.version, class.as_str())),
            "spec": {
                "priority": priority,
                "poolRef": { "group": "inference.networking.k8s.io", "kind": "InferencePool", "name": of.name },
            },
        }));
    }
    Ok(objects)
}

/// The volume of a model's checkpoints, as large as the model's entry says.
/// The charter gave that size when the model came, and moves it no more: a
/// volume never gets smaller, and one file that the cluster refuses would
/// stop those of every team's models.
fn checkpoints(model: &PlacedModel, class: &str, size: &Quantity) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "PersistentVolumeClaim",
        "metadata": {
            "name": checkpoints_claim(&model.name),
            "namespace": models_namespace(&model.team),
            "labels": labels(model),
        },
        "spec": {
            "accessModes": ["ReadWriteMany"],
            "storageClassName": class,
            "resources": { "requests": { "storage": memory(mi(size)) } },
        },
    })
}

/// Which of the platform's components are Tenir's own. A KServe or a KEDA that
/// the cluster had came with its rights, and needs none from Tenir.
#[derive(Clone, Copy)]
struct Own {
    kserve: bool,
    prometheus: bool,
    keda: bool,
}

/// The namespace of a team's models: what may run there, how much of it, and
/// who may write there.
fn team_objects(
    team: &Name,
    gpus: &BTreeMap<Name, u32>,
    charter: &Charter,
    own: Own,
    keeper_namespace: &str,
) -> Vec<Value> {
    let namespace = models_namespace(team);
    let managed =
        json!({ "app.kubernetes.io/managed-by": "tenir", "tenir.dev/team": team.as_str() });
    let mut labels = managed.clone();
    // KServe's controller writes Deployments here, and without this level
    // one of them could take over its node.
    labels["pod-security.kubernetes.io/enforce"] = json!("restricted");
    let metadata =
        |name: &str| json!({ "name": name, "namespace": namespace, "labels": managed.clone() });

    let count: u64 = gpus.values().map(|n| u64::from(*n)).sum();
    let share = |of: fn(&GpuType) -> u64| -> u64 {
        gpus.iter()
            .filter_map(|(kind, n)| Some(of(charter.gpus.get(kind)?) * u64::from(*n)))
            .sum()
    };
    let routers = ROUTERS_PER_GPU * count;
    let memory_mi = share(|gpu| mi(&gpu.memory_per_gpu)) + FETCH_MEMORY_MI + PROOF_MEMORY_MI;
    let cpu_m = share(|gpu| milli(&gpu.cpu_per_gpu)) + FETCH_CPU_M + PROOF_CPU_M;
    // It proves a version by calling it through the door, and has no right in
    // Kubernetes.
    let mut proof = json!({
        "apiVersion": "v1",
        "kind": "ServiceAccount",
        "metadata": metadata(PROOF_ACCOUNT),
        "automountServiceAccountToken": false,
    });
    let registry = charter.registry();
    if let Some(secret) = registry.as_ref().and_then(|r| r.pull_secret()) {
        proof["imagePullSecrets"] = json!([{ "name": secret }]);
    }
    let mut objects = vec![
        json!({
            "apiVersion": "v1",
            "kind": "Namespace",
            "metadata": { "name": namespace, "labels": labels },
        }),
        // The team's GPUs with what the charter gives with each, the routers,
        // one Job that fetches a checkpoint and one that proves a version:
        // a proof that waited for a fetch would hold its GPUs meanwhile.
        json!({
            "apiVersion": "v1",
            "kind": "ResourceQuota",
            "metadata": metadata("tenir-models"),
            "spec": { "hard": {
                "pods": number(count + routers + 2),
                format!("requests.{GPU}"): number(count),
                "requests.cpu": cpu(cpu_m + routers * ROUTER_CPU_M),
                "requests.memory": memory(memory_mi + routers * ROUTER_MEMORY_MI),
                "limits.memory": memory(memory_mi + routers * ROUTER_LIMIT_MI),
            } },
        }),
        proof,
        // The keeper says why a server did not come up, which only the end of
        // its log tells.
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "Role",
            "metadata": metadata(LOGS_ROLE),
            "rules": [{ "apiGroups": [""], "resources": ["pods/log"], "verbs": ["get"] }],
        }),
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "RoleBinding",
            "metadata": metadata(LOGS_ROLE),
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": LOGS_ROLE },
            "subjects": [{ "kind": "ServiceAccount", "name": "tenir-keeper", "namespace": keeper_namespace }],
        }),
    ];
    if own.kserve {
        objects.insert(2, json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "RoleBinding",
            "metadata": metadata("tenir-kserve-models"),
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": "tenir-kserve-models" },
            "subjects": [{ "kind": "ServiceAccount", "name": "llmisvc-controller-manager", "namespace": "kserve" }],
        }));
    }
    if own.prometheus {
        // It finds the team's pods with it.
        objects.push(json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "RoleBinding",
            "metadata": metadata("tenir-prometheus-models"),
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": "tenir-prometheus-models" },
            "subjects": [{ "kind": "ServiceAccount", "name": "prometheus", "namespace": "tenir-prometheus" }],
        }));
    }
    if own.keda {
        objects.push(model_scale::right(&metadata(model_scale::RIGHT)));
    }
    objects
}

/// The files of the platform's models. None where the platform has neither
/// `kserve` nor the door in front of models.
pub(super) fn render(
    cluster: &Name,
    platform: &Platform,
    charter: Option<&Charter>,
    mirror: Option<&RegistryPath>,
    packs: &Index,
    marks: &dyn Marks,
) -> Result<Generated, Vec<RenderError>> {
    let mut generated = Generated::default();
    let has = |pack: &str| platform.components.iter().any(|c| c.pack.as_str() == pack);
    // On a KServe that the cluster had, the door is what Tenir brought.
    let own = Own {
        kserve: has(PACK),
        prometheus: own_prometheus(platform),
        keda: model_scale::own_keda(platform),
    };
    if platform.models.is_empty() || !(own.kserve || has(MODEL_DOOR)) {
        return Ok(generated);
    }
    let file = format!("platform/{cluster}/platform.yaml");
    let one = |at: String, why: String| vec![RenderError::new(at, why)];
    let Some(charter) = charter else {
        return Err(one(
            format!("charter/{cluster}.yaml"),
            "is missing, and it says what a model's GPUs are".to_owned(),
        ));
    };
    let image = |name: &str| {
        packs
            .get(PACK)
            .and_then(|pack| pack.images.get(name))
            .map(|image| crate::mirror::pulled(image, mirror))
            .ok_or_else(|| {
                one(
                    format!("{file}: models"),
                    format!("the pack {PACK} pins no image {name}"),
                )
            })
    };
    let making = Making {
        charter,
        router_image: image("router")?,
        fetch_image: image("storageInitializer")?,
        prometheus: numbers_namespace(platform, Some(charter)),
    };

    let mut errors = Vec::new();
    let mut files: Vec<(Tree, u32, String, Vec<Value>)> = Vec::new();
    let mut teams: BTreeSet<&Name> = BTreeSet::new();
    for (i, model) in platform.models.iter().enumerate() {
        teams.insert(&model.team);
        let folder = format!("{}/{}", model.team, model.name);
        for (j, version) in model.versions.iter().enumerate() {
            let at = format!("{file}: models[{i}].versions[{j}]");
            let Some(gpu) = charter.gpus.get(&version.gpu.kind) else {
                errors.push(RenderError::new(
                    format!("{at}.gpu"),
                    format!("the charter does not say what {} is", version.gpu.kind),
                ));
                continue;
            };
            let of = Of {
                model,
                version,
                gpu,
                namespace: models_namespace(&model.team),
                name: version_name(model, version),
            };
            // One that nothing fetches would wait for good.
            let fetching = version.phase == ModelPhase::Fetching;
            if fetching && !charter.fetches(&version.source) {
                errors.push(RenderError::new(
                    format!("{at}.phase"),
                    "is fetching, and nothing fetches its files: either they are in a volume already, or the charter names no checkpoints.storageClass",
                ));
            }
            for (part, objects) in [
                ("server", server(&of, &making)),
                ("router", router(&of, &making)),
            ] {
                match objects {
                    // It runs nothing now. What could not run is told before
                    // its files are fetched, and not after.
                    Ok(_) if !model.runs(version) => {}
                    Ok(objects) => files.push((
                        Tree::Models,
                        0,
                        format!("{folder}/{}-{part}.yaml", version.id),
                        objects,
                    )),
                    Err(why) => errors.push(RenderError::new(&at, why)),
                }
            }
            let Some(scaling) = model.scales(version).filter(|_| model.runs(version)) else {
                continue;
            };
            let Some(prometheus) = model_scale::prometheus_address(charter, platform) else {
                errors.push(RenderError::new(
                    format!("{file}: models[{i}].scaling"),
                    "is there, and nothing measures how many calls the model has: the platform has no prometheus, and the charter names none (mustReuse.prometheus)",
                ));
                continue;
            };
            let metadata = of.metadata(&of.name);
            let object = model_scale::object(model, version, scaling, &prometheus, &metadata);
            files.push((
                Tree::Models,
                0,
                format!("{folder}/scaler.yaml"),
                vec![object],
            ));
        }
        let fetched = model.versions.iter().any(|v| charter.fetches(&v.source));
        let class = making.storage_class().filter(|_| fetched);
        let at = format!("{file}: models[{i}].volumeSize");
        match (class, &model.volume_size) {
            (Some(class), Some(size)) => files.push((
                Tree::Models,
                0,
                format!("{folder}/checkpoints.yaml"),
                vec![checkpoints(model, class, size)],
            )),
            (Some(_), None) => errors.push(RenderError::new(
                at,
                "is missing, and the charter keeps the models' files in a volume (checkpoints.storageClass): it says how large the model's is",
            )),
            // A version that is still fetched there has its own error.
            (None, Some(_))
                if model
                    .versions
                    .iter()
                    .any(|v| v.phase == ModelPhase::Fetching) => {}
            (None, Some(_)) => errors.push(RenderError::new(
                at,
                "is there, and nothing goes into a volume: either the files are in one already, or the charter names no checkpoints.storageClass",
            )),
            (None, None) => {}
        }
    }
    let proof_images = model_proof::images(platform, charter, packs)
        .map_err(|why| one(format!("{file}: models"), why))?;
    for team in teams {
        match charter.allocations.get(team) {
            Some(allocation) if !allocation.gpus.is_empty() => files.push((
                Tree::System,
                WAVE,
                format!("{}/models.yaml", models_namespace(team)),
                team_objects(
                    team,
                    &allocation.gpus,
                    charter,
                    own,
                    system::keeper_namespace(platform, packs),
                ),
            )),
            _ => errors.push(RenderError::new(
                format!("charter/{cluster}.yaml: allocations"),
                format!("{team} has models and no GPU"),
            )),
        }
        let around = model_fetch::Around {
            team,
            models: platform.models.iter().filter(|m| m.team == *team).collect(),
            charter,
            tenir_image: &proof_images.tenir,
            keeper_namespace: system::keeper_namespace(platform, packs),
        };
        let mut around_jobs = Vec::new();
        // The guard on a proof leaves a fetch to the guard on fetches, so that
        // one is there first. The rights come after both.
        if around.is_needed() {
            around_jobs.push(("fetch", WAVE, model_fetch::surroundings(&around)));
            let right = model_fetch::keepers_right(&around);
            around_jobs.push(("keeper-fetch", WAVE + 2, right));
        }
        let around = model_proof::Around {
            fetches: &around,
            images: &proof_images,
        };
        around_jobs.push(("proof", WAVE + 1, model_proof::surroundings(&around)));
        let right = model_proof::keepers_right(&around);
        around_jobs.push(("keeper-proof", WAVE + 2, right));
        for (file, wave, objects) in around_jobs {
            let path = format!("{}/{file}.yaml", models_namespace(team));
            files.push((Tree::System, wave, path, objects));
        }
    }
    for (tree, wave, path, objects) in files {
        let at = format!("platform/{cluster}/{}/{path}", tree.dir());
        let objects: Vec<Map<String, Value>> = objects
            .into_iter()
            .filter_map(|object| match object {
                Value::Object(mut object) => {
                    marks.mark(&mut object, wave);
                    Some(object)
                }
                _ => None,
            })
            .collect();
        match (RelPath::new(path), yaml::emit(HEADER, &objects)) {
            (Ok(file), Ok(bytes)) => {
                let cluster = cluster.clone();
                generated.files.insert(
                    RecordPath::Generated {
                        cluster,
                        tree,
                        file,
                    },
                    bytes,
                );
            }
            (Err(why), _) => errors.push(RenderError::new(at, why.to_string())),
            (_, Err(why)) => errors.push(RenderError::new(at, why)),
        }
    }
    if errors.is_empty() {
        Ok(generated)
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_a_shell_does_not_read_reaches_the_server() {
        for fine in [
            "support-assistant",
            "--max-model-len=131072",
            "a._/@:=,+-Z9",
        ] {
            assert_eq!(plain(fine), Ok(fine));
        }
        for read in [
            "",
            "a b",
            "a\nb",
            "$HOME",
            "`id`",
            "a;id",
            "a|b",
            "a&b",
            "a>b",
            "'a'",
            "\"a\"",
            "{\"a\":1}",
            "a*",
            "a?",
            "[a]",
            "~",
            "a\\b",
            "#a",
            "!a",
            "a(b)",
            "a%b",
            "é",
        ] {
            assert!(plain(read).is_err(), "{read:?}");
        }
    }

    /// As `resource.Quantity` of Kubernetes writes each.
    #[test]
    fn an_amount_is_written_as_kubernetes_does() {
        for (milli, text) in [
            (0, "0"),
            (10, "10m"),
            (7_500, "7500m"),
            (20_000, "20"),
            (1_500_000, "1500"),
            (2_000_000, "2k"),
        ] {
            assert_eq!(cpu(milli), text);
        }
        for (mi, text) in [
            (0, "0"),
            (512, "512Mi"),
            (1_024, "1Gi"),
            (1_536, "1536Mi"),
            (204_800, "200Gi"),
            (3 << 20, "3Ti"),
        ] {
            assert_eq!(memory(mi), text);
        }
        assert_eq!((number(31), number(3_000)), ("31".into(), "3k".into()));
    }

    #[test]
    fn a_source_is_read_and_never_run() {
        for fine in ["hf://Qwen/Qwen3-8B", "s3://acme/qwen", "pvc://acme/qwen"] {
            assert_eq!(read_only(fine), Ok(fine));
        }
        for run in [
            "oci://registry.example/model:v1",
            "oci+native://registry.example/model:v1",
            "https://example.com/model",
            "Qwen/Qwen3-8B",
        ] {
            assert!(read_only(run).is_err(), "{run}");
            // No platform file holds one either.
            assert!(ModelSource::parse(run).is_err(), "{run}");
        }
    }

    #[test]
    fn a_checkpoint_has_one_folder() {
        let folder = |source: &str| checkpoint_folder(&ModelSource::parse(source).unwrap());
        assert_eq!(
            folder("hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5").unwrap(),
            "9c925d64d727"
        );
        let stored = folder("s3://acme-models/triage-small").unwrap();
        assert_eq!(stored.len(), 12);
        assert_ne!(stored, folder("s3://acme-models/triage-large").unwrap());
        assert_eq!(folder("pvc://acme-models/qwen3-8b"), None);
    }

    /// KServe's preset sleeps before it stops the server and leaves it the
    /// rest but five seconds, so the server's answers have as long as the
    /// door's.
    #[test]
    fn a_server_and_the_door_wait_as_long_for_an_answer() {
        let packs = Index::builtin().unwrap();
        let preset = packs.file(PACK, "upstream/preset.yaml").unwrap();
        assert!(preset.contains("- /bin/sleep\n            - \"15\"\n"));
        assert!(preset.contains("--shutdown-timeout {{ shutdownTimeout .Spec.Template 15 }}"));
        let finishes = STOP_GRACE_SECONDS - 15 - 5;
        assert_eq!(15 + finishes, model_door::STOP_MOST_SECONDS);
    }
}
