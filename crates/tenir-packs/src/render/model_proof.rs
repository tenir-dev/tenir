// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How a version of a model is proven before its callers reach it: Jobs that
//! the keeper starts one after another, each class of the model alone and
//! then all together, and what the record holds around them.
//!
//! - `system/tenir-models-<team>/proof.yaml`: what the pods of a proof may
//!   reach, and the guard on the keeper's right to start them. Their account,
//!   which has no right in Kubernetes, is in `models.yaml`.
//! - `system/tenir-models-<team>/keeper-proof.yaml`: that right, applied
//!   after its guard.
//!
//! What a Job sends is its [`Plan`] ([`load`]). The Job itself, [`proof_job`],
//! is in no file. The keeper creates it, and the guard admits that one alone.

pub mod load;

use std::collections::BTreeSet;

use k8s_openapi::api::batch::v1::Job;
use serde_json::{Value, json};
use tenir_record::Name;
use tenir_record::charter::Charter;
use tenir_record::model::{ModelPhase, ModelVersion, PlacedModel};
use tenir_record::platform::Platform;
use tenir_record::values::ModelSource;

pub use load::Plan;

use super::door;
use super::model::{
    self, FETCHED_FILES, checkpoint_folder, checkpoints_claim, cpu, memory, restricted,
    restricted_pod, the_door,
};
use super::model_door::{AUDIENCE, PROOF_ACCOUNT, models_namespace, version_name};
use super::model_fetch::{self, FETCH_JOB_LABEL, HUGGING_FACE_KEYS, STORE_KEYS, keys, quoted};
use crate::index::Index;

/// The keeper's Role in the namespace of a team's models, and its
/// RoleBinding. With the team's name after it, the guard on that right.
pub const PROOF_ROLE: &str = "tenir-keeper-proof";

/// The label of a proof's Job and of its pods.
pub const PROOF_JOB_LABEL: (&str, &str) = ("tenir.dev/job", "model-proof");

/// The annotation of a proof's Job that says what it proves
/// ([`load::proven`]).
pub const PROOF_OF: &str = "tenir.dev/proof-of";

/// The command of Tenir's image that runs a proof: it tells the load
/// generator beside it what to send, and reads its reports.
pub const PROOF_COMMAND: &str = "model-proof";

pub use tenir_record::traffic::CLASSES_TOGETHER as TOGETHER;

/// The load generator's image in the pack `kserve`. It is there for amd64
/// alone, so the pod asks for such a node.
pub const GENERATOR_IMAGE: &str = "loadGenerator";
/// The architecture it is built for.
const ARCHITECTURE: &str = "amd64";

/// Where the two containers of a proof hand each other what to send and what
/// came of it.
pub const WORK_DIR: &str = "/proof";
/// Where the token for the door is, in Tenir's container alone.
pub const TOKEN_DIR: &str = "/token";
/// The token's file there.
pub const TOKEN_FILE: &str = "token";
/// Where the load generator finds the model's tokenizer.
pub const TOKENIZER_DIR: &str = "/tokenizer";
/// The authority that signs the door's certificate, in the environment of
/// Tenir's container. It is public: every account of the cluster may read it.
pub const DOOR_CA: &str = "TENIR_DOOR_CA";
/// The file that Tenir's container writes it to, for the load generator.
pub const CA_FILE: &str = "ca.pem";

/// The file in the folder of a stage that says that its configurations are
/// there. No class can have its name, or the name of the folder that says that
/// the stage was begun: a name has no `_`. The other files of a stage have a
/// class's name and an ending, and the folder of its report the name alone.
///
/// It holds the number of seconds within which the processes of the stage
/// have to be ready ([`Plan::ready_within`]).
pub const GO: &str = "_go";

/// The exit status of a process that was not ready in that time: the signal of
/// its own clock ended it, as the shell says it.
pub const NOT_READY: i32 = 128 + 14;

/// How many times each Job of a proof is started, when it has no result.
pub const TRIES: u32 = 3;

/// The exit status of a proof without a result: the load generator failed, or
/// the door was never reached. It says nothing of the model.
pub const PROOF_NO_RESULT: u8 = 75;

/// What the load generator does. Each stage has a folder, named 1, 2 and so
/// on, and in it a configuration for each class. Once the file [`GO`] is
/// there, all of them run at once ([`AT_ONCE`]), and each leaves its exit
/// status beside its configuration. When the container was killed in the
/// middle of a stage and started again, what it was running is marked as
/// killed, and not run again.
const GENERATOR: &str = r#"trap 'exit 143' TERM
cd "$1" || exit 1
ended() { echo "$2" > "$1.part" && mv "$1.part" "$1.exit"; }
n=1
while :; do
  until [ -e "$n/_go" ]; do sleep 1 & wait $!; done
  if mkdir "$n/_begun" 2>/dev/null; then
    for config in "$n"/*.json; do
      one=${config%.json}
      {
        python -P -c "$2" --config_file "$config" > "$one.log" 2>&1
        ended "$one" $?
      } &
    done
    wait
  else
    for config in "$n"/*.json; do
      one=${config%.json}
      [ -e "$one.exit" ] || ended "$one" 137
    done
  fi
  n=$((n + 1))
done
"#;

/// inference-perf v0.7.1 as its own `main.py` runs it, but for one thing: a
/// process that has made its prompts waits until the others of its stage have
/// made theirs, or have ended. Long prompts take minutes, and it has no
/// setting for when to begin. Without this, a class with short ones would be
/// done before one with long ones begins, and they would not be sent
/// together. A process that is not ready in the time that [`GO`] says is ended
/// by its own clock, whatever it is doing, and holds up nobody.
const AT_ONCE: &str = r#"import glob, os, signal, sys, time

config = sys.argv[-1]
with open(os.path.join(os.path.dirname(config), "_go")) as go:
    signal.alarm(int(go.read()))

from inference_perf import main

run = main.InferencePerfRunner.run


def ready(config):
    one = config.removesuffix(".json")
    return os.path.exists(one + ".made") or os.path.exists(one + ".exit")


def at_once(self):
    signal.alarm(0)
    open(config.removesuffix(".json") + ".made", "w").close()
    while not all(map(ready, glob.glob(os.path.dirname(config) + "/*.json"))):
        time.sleep(0.1)
    run(self)


main.InferencePerfRunner.run = at_once
main.main_cli()
"#;

/// What the load generator may use: a processor, on which it makes its prompts,
/// and the memory that [`load::MEMORY`] reckons with.
const GENERATOR_CPU_M: u64 = 1_000;
const GENERATOR_MEMORY_MI: u64 = load::MEMORY >> 20;
/// And Tenir's container beside it, which mostly waits.
const DRIVER_CPU_M: u64 = 100;
const DRIVER_MEMORY_MI: u64 = 256;
/// What a proof takes of the quota of a team's models. It asks for no GPU:
/// those that it costs are the version's own.
pub const PROOF_CPU_M: u64 = GENERATOR_CPU_M + DRIVER_CPU_M;
pub const PROOF_MEMORY_MI: u64 = GENERATOR_MEMORY_MI + DRIVER_MEMORY_MI;
/// The container that fetches the tokenizer, before the others start.
const TOKENIZER_CPU_M: u64 = 500;
const TOKENIZER_MEMORY_MI: u64 = 1_024;

/// How large the folders that a pod's containers share may get.
const WORK_SIZE: &str = "1Gi";

/// The user of Tenir's image, and the one that the load generator runs as:
/// its image names none.
const USER: u32 = 10_001;
/// The user of KServe's image that fetches.
const FETCHER_USER: u32 = 1_000;

/// How long Kubernetes gives a pod to stop when nothing says otherwise.
const GRACE_SECONDS: u32 = 30;

const DRIVER: &str = "proof";
const LOAD: &str = "load";
const TOKENIZER: &str = "tokenizer";
const WORK_VOLUME: &str = "work";
const TOKEN_VOLUME: &str = "token";
const TOKENIZER_VOLUME: &str = "tokenizer";

/// The labels that a proof's Job and its pod may carry: the keeper's, and
/// those that Kubernetes adds to a Job's pods.
const LABELS: [&str; 8] = [
    "app.kubernetes.io/managed-by",
    "tenir.dev/team",
    "tenir.dev/model",
    PROOF_JOB_LABEL.0,
    "batch.kubernetes.io/controller-uid",
    "batch.kubernetes.io/job-name",
    "controller-uid",
    "job-name",
];

/// The name of the guard on the keeper's right to start a proof in the
/// namespace of `team`'s models: the admission policy and its binding.
pub fn proof_guard(team: &Name) -> String {
    format!("{PROOF_ROLE}-{team}")
}

/// The name of the Job that proves one class of a version, or all of them
/// together. The number of its try, from 1 to [`TRIES`], is its last part: a
/// Job without a result keeps its name, and what it cost, until the proof is
/// in the record.
pub fn proof_name(
    model: &PlacedModel,
    version: &ModelVersion,
    class: Option<&Name>,
    nth: u32,
) -> String {
    let version = version_name(model, version);
    match class {
        Some(class) => format!("{version}-{class}-{nth}"),
        None => format!("{version}-{nth}"),
    }
}

/// Which version of which model a proof calls, as its path at the door names
/// it: `<team>/<model>@<id>`.
pub fn called(model: &PlacedModel, version: &ModelVersion) -> String {
    format!("{}/{}@{}", model.team, model.name, version.id)
}

/// The images of a proof's pod.
#[derive(Debug, Clone)]
pub struct Images {
    /// Tenir's own.
    pub tenir: String,
    /// inference-perf.
    pub generator: String,
    /// KServe's image that fetches a model's files.
    pub fetcher: String,
}

/// The images of a proof on `platform`: those that the pack `kserve` pins,
/// from the charter's registry where it names one.
pub fn images(platform: &Platform, charter: &Charter, packs: &Index) -> Result<Images, String> {
    let registry = charter.registry();
    let mirror = registry.as_ref().and_then(|r| r.mirror());
    let image = |name: &str| {
        let pack = packs.get(model::PACK);
        let image = pack.and_then(|pack| pack.images.get(name));
        let image =
            image.ok_or_else(|| format!("the pack {} pins no image {name}", model::PACK))?;
        Ok::<_, String>(crate::mirror::pulled(image, mirror))
    };
    Ok(Images {
        tenir: door::tenir_image(platform, packs),
        generator: image(GENERATOR_IMAGE)?,
        fetcher: image("storageInitializer")?,
    })
}

/// What a proof's Job is made from.
pub struct Proof<'a> {
    pub model: &'a PlacedModel,
    pub version: &'a ModelVersion,
    pub charter: &'a Charter,
    /// What it sends.
    pub plan: &'a Plan,
    /// Which try of it this is, from 1 to [`TRIES`].
    pub nth: u32,
    pub images: &'a Images,
    /// The certificate of the authority that signs the door's, in PEM, from
    /// the ConfigMap [`super::model_door::CA_CONFIG_MAP`].
    pub door_ca: &'a str,
}

/// Where a version's tokenizer comes from.
enum Tokenizer {
    /// It is in a volume with the model's other files: the claim, and the
    /// folder in it.
    Volume(String, String),
    /// The model's files are in no volume, so the pod fetches the small ones.
    Fetched,
}

fn tokenizer(model: &PlacedModel, version: &ModelVersion, charter: &Charter) -> Tokenizer {
    let source = &version.source;
    if let Some(at) = source.as_str().strip_prefix("pvc://") {
        let (claim, folder) = at.split_once('/').unwrap_or((at, ""));
        return Tokenizer::Volume(claim.to_owned(), folder.to_owned());
    }
    match (checkpoint_folder(source), charter.checkpoint_class()) {
        (Some(folder), Some(_)) => Tokenizer::Volume(checkpoints_claim(&model.name), folder),
        _ => Tokenizer::Fetched,
    }
}

/// The files that a pod fetches when no volume has them: everything that a
/// server gets but the weights.
fn small_files() -> String {
    let small: Vec<&&str> = FETCHED_FILES
        .iter()
        .filter(|f| !f.ends_with(".safetensors"))
        .collect();
    json!(small).to_string()
}

/// The longest that the token for the door may last.
const TOKEN_SECONDS_MOST: u64 = 24 * 3_600;

/// How long the token for the door lasts. The kubelet writes a new one once
/// four fifths of its time are over, and a stage keeps the one it began with:
/// a fifth is longer than any stage.
fn token_seconds(plan: &Plan) -> u64 {
    let longest = (0..plan.stages()).map(|n| plan.stage_most_seconds(n)).max();
    (longest.unwrap_or(0) * 5).clamp(3_600, TOKEN_SECONDS_MOST)
}

/// The environment of the load generator. It may write to the work folder
/// alone, asks nobody for a model, and trusts the door's authority.
fn generator_env() -> Vec<(&'static str, String)> {
    vec![
        ("HF_HUB_OFFLINE", "1".to_owned()),
        ("HOME", WORK_DIR.to_owned()),
        ("PYTHONDONTWRITEBYTECODE", "1".to_owned()),
        ("SSL_CERT_FILE", format!("{WORK_DIR}/{CA_FILE}")),
        ("TMPDIR", WORK_DIR.to_owned()),
    ]
}

fn generator_command() -> [&'static str; 6] {
    ["/bin/sh", "-c", GENERATOR, "load", WORK_DIR, AT_ONCE]
}

/// The Job that proves one class of a version, or all of them together, in
/// the namespace of the team's models.
///
/// Its pod has two containers. `proof` is Tenir's: it runs `tenir model-proof
/// --version <team>/<model>@<id> --plan <plan>`, writes what the load
/// generator sends at each stage, reads its reports, stops after the first
/// stage in which a class missed its promise, and ends with its result as its
/// last line and termination message. `load` is the load generator, which
/// Kubernetes ends once `proof` has. It gets the token for the door with each
/// configuration, since it can read none from a file, and reaches the door
/// and nothing else.
///
/// It reads the model's tokenizer from the volume of the model's files, by
/// the version's folder alone and without a right to write. Where the charter
/// names no class of volumes, the files are in the server's own pod and in no
/// volume. Then the Job's pod first fetches the small ones, without the
/// weights, as the server's pod does, and may reach port 443 for it.
///
/// The Job runs once. A pod that a disruption took away, such as a node that
/// is drained, is replaced and proves the class from its lowest stage. Its
/// time is the Job's: a pod that replaces another has only what is left of
/// it, and Kubernetes ends the Job when that is over, without a word from the
/// pod. Whoever started the Job then keeps what it cost, as of one that ends
/// with [`PROOF_NO_RESULT`], and starts its next try, which has the whole time
/// again.
pub fn proof_job(proof: &Proof<'_>) -> Result<Job, String> {
    let Proof {
        model,
        version,
        charter,
        plan,
        nth,
        images,
        door_ca,
    } = proof;
    if !(1..=TRIES).contains(nth) {
        return Err(format!(
            "a Job of a proof is tried {TRIES} times, and this would be its try {nth}"
        ));
    }
    let labels = json!({
        "app.kubernetes.io/managed-by": "tenir",
        "tenir.dev/team": model.team.as_str(),
        "tenir.dev/model": model.name.as_str(),
        PROOF_JOB_LABEL.0: PROOF_JOB_LABEL.1,
    });
    let mut pod_security = restricted_pod();
    pod_security["runAsUser"] = json!(USER);
    pod_security["runAsGroup"] = json!(USER);
    pod_security["fsGroup"] = json!(USER);
    pod_security["fsGroupChangePolicy"] = json!("OnRootMismatch");

    let env: Vec<Value> = generator_env()
        .into_iter()
        .map(|(name, value)| json!({ "name": name, "value": value }))
        .collect();
    let mut tokenizer_mount = json!({
        "name": TOKENIZER_VOLUME, "mountPath": TOKENIZER_DIR, "readOnly": true,
    });
    let mut init = Vec::new();
    let tokenizer_volume = match tokenizer(model, version, charter) {
        Tokenizer::Volume(claim, folder) => {
            if !folder.is_empty() {
                tokenizer_mount["subPath"] = json!(folder);
            }
            json!({ "persistentVolumeClaim": { "claimName": claim, "readOnly": true } })
        }
        Tokenizer::Fetched => {
            init.push(fetcher(&version.source, charter, images));
            json!({ "emptyDir": { "sizeLimit": WORK_SIZE } })
        }
    };
    let mut tokenizer_volume = tokenizer_volume;
    tokenizer_volume["name"] = json!(TOKENIZER_VOLUME);
    init.push(json!({
        "name": LOAD,
        "image": images.generator,
        // It runs beside the other container, and Kubernetes ends it after.
        "restartPolicy": "Always",
        "command": generator_command(),
        "env": env,
        "resources": resources(GENERATOR_CPU_M, GENERATOR_MEMORY_MI),
        "securityContext": restricted(),
        "volumeMounts": [
            { "name": WORK_VOLUME, "mountPath": WORK_DIR },
            tokenizer_mount,
        ],
    }));
    let plan_text = serde_json::to_string(plan).map_err(|e| format!("the plan is none: {e}"))?;
    serde_json::from_value(json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": proof_name(model, version, plan.alone.as_ref(), *nth),
            "namespace": models_namespace(&model.team),
            "labels": labels,
            "annotations": { PROOF_OF: plan.of },
        },
        "spec": {
            "backoffLimit": 0,
            "podReplacementPolicy": "Failed",
            "podFailurePolicy": { "rules": [{
                "action": "Ignore",
                "onPodConditions": [{ "type": "DisruptionTarget", "status": "True" }],
            }] },
            "activeDeadlineSeconds": plan.most_seconds(),
            "template": {
                "metadata": { "labels": labels },
                "spec": {
                    "serviceAccountName": PROOF_ACCOUNT,
                    "automountServiceAccountToken": false,
                    "enableServiceLinks": false,
                    "restartPolicy": "Never",
                    "nodeSelector": { "kubernetes.io/arch": ARCHITECTURE },
                    "securityContext": pod_security,
                    "initContainers": init,
                    "containers": [{
                        "name": DRIVER,
                        "image": images.tenir,
                        "args": arguments(&called(model, version), &plan_text),
                        "env": [{ "name": DOOR_CA, "value": door_ca }],
                        "resources": resources(DRIVER_CPU_M, DRIVER_MEMORY_MI),
                        "securityContext": restricted(),
                        "volumeMounts": [
                            { "name": WORK_VOLUME, "mountPath": WORK_DIR },
                            { "name": TOKEN_VOLUME, "mountPath": TOKEN_DIR, "readOnly": true },
                        ],
                    }],
                    "volumes": [
                        { "name": WORK_VOLUME, "emptyDir": { "sizeLimit": WORK_SIZE } },
                        { "name": TOKEN_VOLUME, "projected": { "sources": [{ "serviceAccountToken": {
                            "audience": AUDIENCE,
                            "expirationSeconds": token_seconds(plan),
                            "path": TOKEN_FILE,
                        } }] } },
                        tokenizer_volume,
                    ],
                },
            },
        },
    }))
    .map_err(|e| format!("the proof's Job is none: {e}"))
}

/// What the command is told, which the guard holds up to the plan: that is
/// what the class looks like, which `platform.yaml` does not say.
fn arguments(called: &str, plan: &str) -> [String; 5] {
    [PROOF_COMMAND, "--version", called, "--plan", plan].map(str::to_owned)
}

fn resources(cpu_m: u64, memory_mi: u64) -> Value {
    json!({
        "requests": { "cpu": cpu(cpu_m), "memory": memory(memory_mi) },
        "limits": { "memory": memory(memory_mi) },
    })
}

/// The container that fetches the tokenizer, KServe's own as in a server's
/// pod: it writes as it does in its own image, and reads the source with the
/// Secret that the charter names, which the server's pod has too.
fn fetcher(source: &ModelSource, charter: &Charter, images: &Images) -> Value {
    let mut env = vec![json!({ "name": "STORAGE_ALLOW_PATTERNS", "value": small_files() })];
    let secret = charter.checkpoints.as_ref();
    if let Some(secret) = secret.and_then(|c| c.read_secret.as_ref()) {
        env.extend(keys(source).iter().map(|(key, _)| {
            json!({ "name": key, "valueFrom": { "secretKeyRef": {
                "name": secret.as_str(), "key": key, "optional": true,
            } } })
        }));
    }
    let mut security = restricted();
    security["readOnlyRootFilesystem"] = json!(false);
    security["runAsUser"] = json!(FETCHER_USER);
    json!({
        "name": TOKENIZER,
        "image": images.fetcher,
        "args": [source.as_str(), TOKENIZER_DIR],
        "env": env,
        "resources": resources(TOKENIZER_CPU_M, TOKENIZER_MEMORY_MI),
        "securityContext": security,
        "volumeMounts": [{ "name": TOKENIZER_VOLUME, "mountPath": TOKENIZER_DIR }],
    })
}

/// What the files around a team's proofs are made with.
pub(super) struct Around<'a> {
    pub fetches: &'a model_fetch::Around<'a>,
    pub images: &'a Images,
}

impl Around<'_> {
    fn metadata(&self, name: &str) -> Value {
        json!({ "name": name, "namespace": models_namespace(self.fetches.team), "labels": self.labels() })
    }

    fn labels(&self) -> Value {
        json!({ "app.kubernetes.io/managed-by": "tenir", "tenir.dev/team": self.fetches.team.as_str() })
    }

    /// The versions that are being proven.
    fn proving(&self) -> impl Iterator<Item = (&PlacedModel, &ModelVersion)> {
        self.fetches
            .versions()
            .filter(|(_, version)| version.phase == ModelPhase::Proving)
    }

    /// Whether the files of any of the team's models are in no volume, so
    /// that a proof fetches the tokenizer itself.
    fn some_are_fetched(&self) -> bool {
        self.fetches
            .versions()
            .any(|(m, v)| matches!(tokenizer(m, v, self.fetches.charter), Tokenizer::Fetched))
    }
}

/// What the pods of a team's proofs reach, and the guard on the keeper's
/// right to start them.
pub(super) fn surroundings(on: &Around<'_>) -> Vec<Value> {
    let team = on.fetches.team;
    let guard = proof_guard(team);
    let keeper = format!(
        "system:serviceaccount:{}:tenir-keeper",
        on.fetches.keeper_namespace
    );
    let validations: Vec<Value> = rules(on)
        .into_iter()
        .map(|(expression, message)| json!({ "expression": expression, "message": message }))
        .collect();
    let mut egress = vec![
        json!({ "ports": [{ "protocol": "UDP", "port": 53 }, { "protocol": "TCP", "port": 53 }] }),
        json!({ "to": [the_door()], "ports": [{ "protocol": "TCP", "port": 8443 }] }),
    ];
    if on.some_are_fetched() {
        // A policy cannot name the source's host.
        egress.push(json!({ "ports": [{ "protocol": "TCP", "port": 443 }] }));
    }
    let mut conditions = vec![json!({
        "name": "the-keeper",
        "expression": format!("request.userInfo.username == {}", quoted(&keeper)),
    })];
    // Every Job of the keeper's in the namespace has one guard: this one,
    // unless it is a fetch and there is a guard on fetches.
    if on.fetches.is_needed() {
        conditions.push(json!({
            "name": "no-fetch",
            "expression": format!("!{}", labelled(FETCH_JOB_LABEL)),
        }));
    }
    vec![
        json!({
            "apiVersion": "networking.k8s.io/v1",
            "kind": "NetworkPolicy",
            "metadata": on.metadata(PROOF_ACCOUNT),
            "spec": {
                "podSelector": { "matchLabels": { PROOF_JOB_LABEL.0: PROOF_JOB_LABEL.1 } },
                "policyTypes": ["Ingress", "Egress"],
                "ingress": [],
                "egress": egress,
            },
        }),
        json!({
            "apiVersion": "admissionregistration.k8s.io/v1",
            "kind": "ValidatingAdmissionPolicy",
            "metadata": { "name": guard, "labels": on.labels() },
            "spec": {
                "failurePolicy": "Fail",
                "matchConstraints": {
                    "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": models_namespace(team) } },
                    "resourceRules": [{
                        "apiGroups": ["batch"],
                        "apiVersions": ["*"],
                        "operations": ["CREATE", "UPDATE", "DELETE"],
                        "resources": ["jobs"],
                    }],
                },
                "matchConditions": conditions,
                "validations": validations,
            },
        }),
        json!({
            "apiVersion": "admissionregistration.k8s.io/v1",
            "kind": "ValidatingAdmissionPolicyBinding",
            "metadata": { "name": guard, "labels": on.labels() },
            "spec": { "policyName": guard, "validationActions": ["Deny"] },
        }),
    ]
}

/// Whether the Job that a request is about has the label, in CEL.
pub(super) fn labelled((key, value): (&str, &str)) -> String {
    let has = |object: &str| {
        format!(
            "(has({object}.metadata.labels) && '{key}' in {object}.metadata.labels && {object}.metadata.labels['{key}'] == '{value}')"
        )
    };
    format!(
        "(request.operation == 'DELETE' ? {} : {})",
        has("oldObject"),
        has("object")
    )
}

/// The keeper's right in the namespace of a team's models: to start a proof,
/// to follow it and read its result, and to delete it. It is applied after
/// the guard on it, as the right to fetch is.
pub(super) fn keepers_right(on: &Around<'_>) -> Vec<Value> {
    vec![
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "Role",
            "metadata": on.metadata(PROOF_ROLE),
            "rules": [
                { "apiGroups": ["batch"], "resources": ["jobs"], "verbs": ["create", "get", "list", "watch", "delete"] },
                { "apiGroups": [""], "resources": ["pods"], "verbs": ["get", "list"] },
                { "apiGroups": [""], "resources": ["pods/log"], "verbs": ["get"] },
            ],
        }),
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "RoleBinding",
            "metadata": on.metadata(PROOF_ROLE),
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": PROOF_ROLE },
            "subjects": [{ "kind": "ServiceAccount", "name": "tenir-keeper", "namespace": on.fetches.keeper_namespace }],
        }),
    ]
}

/// What the guard admits of the keeper's Jobs in the namespace of a team's
/// models, one rule and its words each: the Job of [`proof_job`] for a class
/// of a version that the record places as being proven, or for all of its
/// classes, and no other. It is written as the guard on a fetch is
/// ([`model_fetch`]), for Kubernetes' CEL.
///
/// It cannot hold what the Job sends: the record's `platform.yaml` does not
/// say what the calls of a class look like. Whatever a plan says, the Job can
/// only call the version it names, whose callers are not let in yet.
fn rules(on: &Around<'_>) -> Vec<(String, String)> {
    let spec = "object.spec.template.spec";
    let meta = "object.spec.template.metadata";
    let (team, namespace) = (on.fetches.team, models_namespace(on.fetches.team));
    let create = |rule: String| format!("request.operation == 'DELETE' || ({rule})");
    let absent = |at: &str, fields: &[&str]| {
        let absent: Vec<String> = fields.iter().map(|f| format!("!has({at}.{f})")).collect();
        absent.join(" && ")
    };
    let off = |at: &str, field: &str| format!("(!has({at}.{field}) || {at}.{field} == false)");
    let on_ = |at: &str, field: &str| format!("has({at}.{field}) && {at}.{field} == true");
    let list = |texts: &[&str]| {
        let texts: Vec<String> = texts.iter().map(|text| quoted(text)).collect();
        format!("[{}]", texts.join(", "))
    };
    let last = format!("{spec}.initContainers[size({spec}.initContainers) - 1]");
    let volumes = format!("{spec}.volumes");

    // What differs from one version to another: the names, whom the Job
    // calls, and where the tokenizer is.
    let mut proofs: BTreeSet<String> = BTreeSet::new();
    for (model, version) in on.proving() {
        let classes = model.classes_for(version).iter();
        let classes = classes.map(|class| Some(&class.name));
        let names: Vec<String> = [None]
            .into_iter()
            .chain(classes)
            .flat_map(|class| (1..=TRIES).map(move |nth| proof_name(model, version, class, nth)))
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let tokenizer = match tokenizer(model, version, on.fetches.charter) {
            Tokenizer::Volume(claim, folder) => {
                let mount = format!("{last}.volumeMounts[1]");
                let folder = if folder.is_empty() {
                    format!("!has({mount}.subPath)")
                } else {
                    format!(
                        "has({mount}.subPath) && {mount}.subPath == {}",
                        quoted(&folder)
                    )
                };
                format!(
                    "size({spec}.initContainers) == 1 && has({volumes}[2].persistentVolumeClaim) && {volumes}[2].persistentVolumeClaim.claimName == {} && {folder}",
                    quoted(&claim)
                )
            }
            Tokenizer::Fetched => format!(
                "size({spec}.initContainers) == 2 && {spec}.initContainers[0].args == {} && has({volumes}[2].emptyDir) && !has({last}.volumeMounts[1].subPath)",
                list(&[version.source.as_str(), TOKENIZER_DIR])
            ),
        };
        proofs.insert(format!(
            "(object.metadata.name in {} && {spec}.containers[0].args[2] == {} && object.metadata.labels['tenir.dev/model'] == {} && {tokenizer})",
            list(&names),
            quoted(&called(model, version)),
            quoted(model.name.as_str()),
        ));
    }
    let one_of_them = if proofs.is_empty() {
        "false".to_owned()
    } else {
        proofs.into_iter().collect::<Vec<_>>().join(" || ")
    };

    // The API server writes an amount as `cpu` and `memory` do.
    let amounts = |cpu_m: u64, memory_mi: u64| {
        let (cpu, memory) = (quoted(&cpu(cpu_m)), quoted(&memory(memory_mi)));
        format!(
            "has(c.resources) && !has(c.resources.claims) && has(c.resources.requests) && size(c.resources.requests) == 2 && c.resources.requests['cpu'] == {cpu} && c.resources.requests['memory'] == {memory} && has(c.resources.limits) && size(c.resources.limits) == 1 && c.resources.limits['memory'] == {memory}"
        )
    };
    let nothing_else = |but: &[&str]| {
        let fields: Vec<&str> = [
            "command",
            "args",
            "workingDir",
            "envFrom",
            "lifecycle",
            "livenessProbe",
            "readinessProbe",
            "startupProbe",
            "ports",
            "volumeDevices",
            "restartPolicy",
            "restartPolicyRules",
        ]
        .into_iter()
        .filter(|field| !but.contains(field))
        .collect();
        absent("c", &fields)
    };
    let mounts = |mounts: &[(&str, &str)]| {
        let each: Vec<String> = mounts
            .iter()
            .enumerate()
            .map(|(i, (name, path))| {
                let m = format!("c.volumeMounts[{i}]");
                format!(
                    "{m}.name == '{name}' && {m}.mountPath == '{path}' && {}",
                    absent(&m, &["subPathExpr", "mountPropagation"])
                )
            })
            .collect();
        format!(
            "size(c.volumeMounts) == {} && {}",
            mounts.len(),
            each.join(" && ")
        )
    };
    let env: Vec<String> = generator_env()
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    let env: Vec<&str> = env.iter().map(String::as_str).collect();

    let read_secret = on.fetches.charter.checkpoints.as_ref();
    let read_secret = read_secret.and_then(|c| c.read_secret.as_ref());
    let secret_env = read_secret.map_or("false".to_owned(), |secret| {
        let keys: Vec<&str> = HUGGING_FACE_KEYS
            .iter()
            .chain(&STORE_KEYS)
            .map(|(key, _)| *key)
            .collect();
        format!(
            "(e.name in {} && !has(e.value) && has(e.valueFrom) && has(e.valueFrom.secretKeyRef) && e.valueFrom.secretKeyRef.name == {} && e.valueFrom.secretKeyRef.key == e.name)",
            list(&keys),
            quoted(secret.as_str())
        )
    });

    let container_security = |c: &str, root: &str, user: &str| {
        let s = format!("{c}.securityContext");
        format!(
            "has({s}) && has({s}.allowPrivilegeEscalation) && {s}.allowPrivilegeEscalation == false && {root} && has({s}.capabilities) && !has({s}.capabilities.add) && has({s}.capabilities.drop) && {s}.capabilities.drop == ['ALL'] && {user} && {} && (!has({s}.procMount) || {s}.procMount == 'Default')",
            absent(
                &s,
                &[
                    "privileged",
                    "runAsGroup",
                    "runAsNonRoot",
                    "seccompProfile",
                    "seLinuxOptions",
                    "windowsOptions",
                    "appArmorProfile",
                ]
            )
        )
    };
    let tight = |c: &str| {
        container_security(
            c,
            &on_(&format!("{c}.securityContext"), "readOnlyRootFilesystem"),
            &format!("!has({c}.securityContext.runAsUser)"),
        )
    };
    let labels = |at: &str| {
        format!(
            "has({at}.labels) && {at}.labels.all(k, k in {}) && {at}.labels['app.kubernetes.io/managed-by'] == 'tenir' && {at}.labels['tenir.dev/team'] == {} && {at}.labels['{}'] == '{}'",
            list(&LABELS),
            quoted(team.as_str()),
            PROOF_JOB_LABEL.0,
            PROOF_JOB_LABEL.1
        )
    };
    let once = |field: &str| format!("(!has(object.spec.{field}) || object.spec.{field} == 1)");
    let failure = "object.spec.podFailurePolicy.rules";
    let disrupted = format!("{failure}[0].onPodConditions");
    let source = format!("{volumes}[1].projected.sources");
    let token = format!("{source}[0].serviceAccountToken");

    vec![
        (
            create(one_of_them),
            format!(
                "the keeper's Job in {namespace} proves a version that the record places there as being proven, one class of it or all together, under the name that Tenir gives it, with the tokenizer of that version"
            ),
        ),
        (
            create(format!(
                "{spec}.serviceAccountName == '{PROOF_ACCOUNT}' && (!has({spec}.serviceAccount) || {spec}.serviceAccount == '{PROOF_ACCOUNT}') && has({spec}.automountServiceAccountToken) && {spec}.automountServiceAccountToken == false"
            )),
            format!(
                "the proof's Job runs as {PROOF_ACCOUNT}, and mounts no token of it for Kubernetes"
            ),
        ),
        (
            create(format!(
                "size({spec}.containers) == 1 && {spec}.containers.all(c, c.image == {} && {} && size(c.args) == 5 && c.args[0] == '{PROOF_COMMAND}' && c.args[1] == '--version' && c.args[3] == '--plan' && has(c.env) && size(c.env) == 1 && c.env[0].name == '{DOOR_CA}' && has(c.env[0].value) && !has(c.env[0].valueFrom) && {} && {} && !has(c.volumeMounts[0].subPath) && !has(c.volumeMounts[1].subPath))",
                quoted(&on.images.tenir),
                nothing_else(&["args"]),
                amounts(DRIVER_CPU_M, DRIVER_MEMORY_MI),
                mounts(&[(WORK_VOLUME, WORK_DIR), (TOKEN_VOLUME, TOKEN_DIR)]),
            )),
            format!(
                "the proof's Job runs one container of Tenir's own image, which runs {PROOF_COMMAND}, with the door's authority in its environment, the token for the door, and no GPU"
            ),
        ),
        (
            create(format!(
                "{last}.name == '{LOAD}' && {spec}.initContainers.all(c, c.name != '{LOAD}' || (c.image == {} && {} && has(c.restartPolicy) && c.restartPolicy == 'Always' && c.command == {} && has(c.env) && size(c.env) == {} && c.env.all(e, has(e.value) && !has(e.valueFrom) && (e.name + '=' + e.value) in {}) && {} && {} && !has(c.volumeMounts[0].subPath) && {}))",
                quoted(&on.images.generator),
                nothing_else(&["command", "restartPolicy"]),
                list(&generator_command()),
                env.len(),
                list(&env),
                amounts(GENERATOR_CPU_M, GENERATOR_MEMORY_MI),
                mounts(&[(WORK_VOLUME, WORK_DIR), (TOKENIZER_VOLUME, TOKENIZER_DIR)]),
                on_("c.volumeMounts[1]", "readOnly"),
            )),
            "the proof's Job runs the load generator beside it, with Tenir's own command and environment, the tokenizer that it may only read, and no GPU".to_owned(),
        ),
        (
            create(format!(
                "size({spec}.initContainers) == 1 || (size({spec}.initContainers) == 2 && {spec}.initContainers[0].name == '{TOKENIZER}' && {spec}.initContainers.all(c, c.name != '{TOKENIZER}' || (c.image == {} && {} && has(c.env) && c.env.all(e, (e.name == 'STORAGE_ALLOW_PATTERNS' && has(e.value) && e.value == {} && !has(e.valueFrom)) || {secret_env}) && {} && {} && !has(c.volumeMounts[0].subPath))))",
                quoted(&on.images.fetcher),
                nothing_else(&["args"]),
                quoted(&small_files()),
                amounts(TOKENIZER_CPU_M, TOKENIZER_MEMORY_MI),
                mounts(&[(TOKENIZER_VOLUME, TOKENIZER_DIR)]),
            )),
            "the proof's Job has no other container but the one that fetches the tokenizer of a model whose files are in no volume, without its weights".to_owned(),
        ),
        (
            create(format!(
                "{} && {} && (size({spec}.initContainers) == 1 || ({})) && {spec}.securityContext.runAsNonRoot == true && {spec}.securityContext.runAsUser == {USER} && {spec}.securityContext.runAsGroup == {USER} && {spec}.securityContext.seccompProfile.type == 'RuntimeDefault' && (!has({spec}.securityContext.fsGroup) || {spec}.securityContext.fsGroup == {USER}) && {}",
                tight(&format!("{spec}.containers[0]")),
                tight(&last),
                container_security(
                    &format!("{spec}.initContainers[0]"),
                    "true",
                    &format!(
                        "has({spec}.initContainers[0].securityContext.runAsUser) && {spec}.initContainers[0].securityContext.runAsUser == {FETCHER_USER}"
                    ),
                ),
                absent(
                    &format!("{spec}.securityContext"),
                    &[
                        "supplementalGroups",
                        "sysctls",
                        "seLinuxOptions",
                        "windowsOptions",
                        "appArmorProfile",
                    ]
                ),
            )),
            format!(
                "the proof's Job runs as user {USER}, and KServe's fetcher as its own, without a privilege, with a root that is read only but for that one, and the runtime's default seccomp profile"
            ),
        ),
        (
            create(format!(
                "{spec}.restartPolicy == 'Never' && has(object.spec.backoffLimit) && object.spec.backoffLimit == 0 && has(object.spec.activeDeadlineSeconds) && object.spec.activeDeadlineSeconds <= {} && {} && {} && {} && {} && {}",
                load::JOB_SECONDS_MOST,
                once("parallelism"),
                once("completions"),
                off("object.spec", "manualSelector"),
                off("object.spec", "suspend"),
                absent(
                    "object.spec",
                    &["managedBy", "successPolicy", "backoffLimitPerIndex"]
                ),
            )),
            format!(
                "the proof's Job runs one pod, tries once, and ends within {} seconds, with no selector, manager, suspension or success policy of its own",
                load::JOB_SECONDS_MOST
            ),
        ),
        (
            create(format!(
                "has(object.spec.podReplacementPolicy) && object.spec.podReplacementPolicy == 'Failed' && has(object.spec.podFailurePolicy) && size({failure}) == 1 && {failure}[0].action == 'Ignore' && !has({failure}[0].onExitCodes) && has({disrupted}) && size({disrupted}) == 1 && {disrupted}[0].type == 'DisruptionTarget' && {disrupted}[0].status == 'True'"
            )),
            "the proof's Job starts a pod again only when a disruption took the one before it away, and once that has ended".to_owned(),
        ),
        (
            create(format!(
                "{} && has({spec}.nodeSelector) && size({spec}.nodeSelector) == 1 && {spec}.nodeSelector['kubernetes.io/arch'] == '{ARCHITECTURE}' && {} && {} && {} && {} && (!has({spec}.terminationGracePeriodSeconds) || {spec}.terminationGracePeriodSeconds == {GRACE_SECONDS}) && (!has({spec}.dnsPolicy) || {spec}.dnsPolicy == 'ClusterFirst') && (!has({spec}.schedulerName) || {spec}.schedulerName == 'default-scheduler')",
                absent(
                    spec,
                    &[
                        "ephemeralContainers",
                        "nodeName",
                        "affinity",
                        "tolerations",
                        "topologySpreadConstraints",
                        "schedulingGroup",
                        "priority",
                        "priorityClassName",
                        "preemptionPolicy",
                        "readinessGates",
                        "os",
                        "runtimeClassName",
                        "overhead",
                        "resourceClaims",
                        "resources",
                        "schedulingGates",
                        "imagePullSecrets",
                        "hostAliases",
                        "hostUsers",
                        "hostname",
                        "hostnameOverride",
                        "setHostnameAsFQDN",
                        "subdomain",
                        "dnsConfig",
                    ]
                ),
                off(spec, "hostNetwork"),
                off(spec, "hostPID"),
                off(spec, "hostIPC"),
                off(spec, "shareProcessNamespace"),
            )),
            format!(
                "the proof's Job runs on any {ARCHITECTURE} node, with no access to it, and no toleration, gate, group, priority, system, runtime class, device claim, pull Secret, host name, DNS or time to stop of its own"
            ),
        ),
        (
            create(format!(
                "size({volumes}) == 3 && {volumes}[0].name == '{WORK_VOLUME}' && has({volumes}[0].emptyDir) && {volumes}[1].name == '{TOKEN_VOLUME}' && has({volumes}[1].projected) && size({source}) == 1 && has({token}) && has({token}.audience) && {token}.audience == {} && has({token}.expirationSeconds) && {token}.expirationSeconds <= {TOKEN_SECONDS_MOST} && {volumes}[2].name == '{TOKENIZER_VOLUME}' && (has({volumes}[2].persistentVolumeClaim) || has({volumes}[2].emptyDir))",
                quoted(AUDIENCE),
            )),
            "the proof's Job mounts a folder of its own, a token that only the models' door takes, and the files with its version's tokenizer".to_owned(),
        ),
        (
            create(format!(
                "{} && has({meta}) && {} && {} && {} && object.metadata.labels['tenir.dev/model'] == {meta}.labels['tenir.dev/model'] && (!has({meta}.annotations) || size({meta}.annotations) == 0)",
                labels("object.metadata"),
                labels(meta),
                absent("object.metadata", &["finalizers", "ownerReferences"]),
                absent(meta, &["finalizers", "ownerReferences"]),
            )),
            "the proof's Job and its pod carry the labels that Tenir gives them and no other, no finalizer and no owner, and its pod no annotation".to_owned(),
        ),
        (
            format!(
                "request.operation != 'DELETE' || {}",
                labelled(PROOF_JOB_LABEL)
            ),
            format!("the keeper deletes in {namespace} the Job of a proof alone"),
        ),
    ]
}
