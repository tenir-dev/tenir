// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How the files of a team's models get into their volumes, where the charter
//! names a class of volumes for them (`checkpoints.storageClass`): a Job that
//! the keeper starts before a version holds a GPU, and what the record holds
//! around it.
//!
//! - `system/tenir-models-<team>/fetch.yaml`: the account of the Job, which
//!   has no right in Kubernetes, what its pods may reach, and the guard on
//!   the keeper's right to start it.
//! - `system/tenir-models-<team>/keeper-fetch.yaml`: that right, applied
//!   after its guard.
//!
//! The Job itself, [`fetch_job`], is in no file. The keeper creates it, and
//! the guard admits that one alone. The Jobs that prove a version have a guard
//! of their own ([`super::model_proof`]).

use std::collections::BTreeSet;

use k8s_openapi::api::batch::v1::Job;
use serde_json::{Value, json};
use tenir_record::Name;
use tenir_record::charter::Charter;
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::values::ModelSource;

use super::model::{
    FETCH_CPU_M, FETCH_MEMORY_MI, checkpoint_folder, checkpoints_claim, cpu, memory, restricted,
    restricted_pod,
};
use super::model_door::models_namespace;
use super::model_proof::{PROOF_JOB_LABEL, labelled};

/// The keeper's Role in the namespace of a team's models, and its
/// RoleBinding. With the team's name after it, the guard on that right.
pub const FETCH_ROLE: &str = "tenir-keeper-fetch";

/// The account that a fetch runs as. It has no right in Kubernetes.
pub const FETCH_ACCOUNT: &str = "tenir-fetch";

/// The label of a fetch's Job and of its pods.
pub const FETCH_JOB_LABEL: (&str, &str) = ("tenir.dev/job", "model-fetch");

/// The command of Tenir's image that fetches a model's files.
pub const FETCH_COMMAND: &str = "model-fetch";

/// Where a fetch sees the volume of the model's files.
pub const FETCH_DIR: &str = "/checkpoints";

/// How long a fetch may take in all, its tries together: a model of 640 GB
/// comes in 12 hours at 15 MB a second.
pub const FETCH_DEADLINE_SECONDS: u64 = 12 * 3_600;

/// How often a fetch that failed is tried again.
pub const FETCH_RETRIES: u32 = 3;

/// The exit status of a fetch that fails the same way until someone changes
/// something. Its Job tries no more after it.
pub const FETCH_NOT_AGAIN: u8 = 78;

/// What reads a model on Hugging Face, by its key in the Secret of
/// `checkpoints.readSecret`, which is also its name in the fetch's
/// environment.
pub(super) const HUGGING_FACE_KEYS: [(&str, Needed); 1] = [("HF_TOKEN", Needed::Always)];
/// And what reads one in an object store.
pub(super) const STORE_KEYS: [(&str, Needed); 4] = [
    ("AWS_ACCESS_KEY_ID", Needed::Always),
    ("AWS_SECRET_ACCESS_KEY", Needed::Always),
    ("AWS_ENDPOINT_URL", Needed::WhenThere),
    ("AWS_REGION", Needed::WhenThere),
];

/// Whether a fetch starts without a key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Needed {
    Always,
    WhenThere,
}

/// The user of Tenir's image.
const USER: u32 = 10_001;

/// How long Kubernetes gives a pod to stop when nothing says otherwise.
const GRACE_SECONDS: u32 = 30;

/// The name of the one container in the fetch's pod.
const CONTAINER: &str = "fetch";

/// The name of the volume in the fetch's pod.
const VOLUME: &str = "checkpoints";

/// The labels that a fetch's Job and its pod may carry: the keeper's, and
/// those that Kubernetes adds to a Job's pods.
const LABELS: [&str; 8] = [
    "app.kubernetes.io/managed-by",
    "tenir.dev/team",
    "tenir.dev/model",
    FETCH_JOB_LABEL.0,
    "batch.kubernetes.io/controller-uid",
    "batch.kubernetes.io/job-name",
    "controller-uid",
    "job-name",
];

/// The name of the guard on the keeper's right in the namespace of `team`'s
/// models: the admission policy and its binding.
pub fn fetch_guard(team: &Name) -> String {
    format!("{FETCH_ROLE}-{team}")
}

/// The name of the Job that fetches a version's files, from the folder that
/// they go to: the same files are never fetched twice at once, whichever
/// versions read them. None for files that are in a volume already.
pub fn fetch_name(model: &PlacedModel, version: &ModelVersion) -> Option<String> {
    let folder = checkpoint_folder(&version.source)?;
    Some(format!("{}-fetch-{folder}", model.name))
}

/// What a fetch's Job is made from.
pub struct Fetch<'a> {
    pub model: &'a PlacedModel,
    pub version: &'a ModelVersion,
    pub charter: &'a Charter,
    /// Tenir's own image, as [`super::door::tenir_image`] gives it.
    pub tenir_image: &'a str,
    /// Whether the files ask for a sign-in. The fetch then has the keys of
    /// the Secret that `checkpoints.readSecret` names, and no other one has.
    pub signs_in: bool,
}

/// The Job that fetches a version's files into the volume of its model, in
/// the namespace of the team's models. An error says why there is nothing to
/// fetch, or nothing to read it with.
///
/// A Job keeps the `--keep` that it was created with, and each of its tries
/// removes what that leaves out. So one fetch at a time writes to a volume,
/// and before this Job is created, every other fetch Job of the model is
/// deleted and its pods are gone. The same before the model leaves: one that
/// is declared again under its name has a volume of the same name.
///
/// Its tries run one after the other: a pod starts once the one before it has
/// ended, not when it is only told to. A pod that a disruption took away, such
/// as a node that is drained, does not count as a try. A node that is lost
/// costs waiting, since nothing says that its pod has ended: no other one
/// starts until the node is back, or is deleted, or ops mark it as out of
/// service. No GPU is held meanwhile. A pod that is deleted by force can still
/// run beside the next one, so the command does not count on being alone. And
/// whoever starts the next Job does not take such a pod for gone: with the
/// `--keep` that it has, it can remove what the next one fetches.
///
/// Once its time is up, the Job has the condition `FailureTarget`, with the
/// reason `DeadlineExceeded`. It has `Failed` only when no pod of it is left,
/// and with a lost node that can be never. So whoever reads the Job takes
/// `FailureTarget` for its end, and that says nothing of its pod, which can
/// still be there.
///
/// It runs `tenir model-fetch --source <source> --into <folder> --keep
/// <folder>...`, which has to do this, in this order:
///
/// 1. It refuses, before it touches anything: an `--into` that is not
///    `/checkpoints/` and the folder of the source ([`checkpoint_folder`]), or
///    that no `--keep` names; a `--keep` that [`is_checkpoint_folder`] does
///    not know; and a source that it cannot fetch. So far it fetches from
///    Hugging Face alone, at a full commit.
/// 2. It removes the files of versions that are gone, so that the volume has
///    room: each folder of the volume that [`is_checkpoint_folder`] knows and
///    no `--keep` names. All of them first get a name of Tenir's own,
///    `.tenir-gone-` and more, so that one half removed never passes for
///    whole, and what an earlier fetch left under such a name goes too. It
///    removes nothing else, at any depth: `lost+found`, a file, a link and a
///    folder with any other name are not Tenir's, and stay. A folder that it
///    cannot remove is said in its log, and does not end it.
/// 3. When the `--into` folder has [`super::model::FETCH_DONE`], it ends, and
///    asks the source nothing.
/// 4. It fetches [`super::model::FETCHED_FILES`] of the source into that
///    folder, so that another user can read them. Of the weights it takes only
///    the files that the inspection of the model chose, since a repository may
///    hold them twice, and the volume and the GPUs were judged by one of them.
///    A file has its name there only once its size and its hash are those that
///    the source lists; what a try leaves unfinished is in a folder of its
///    own, and the next one goes on with it. It writes
///    [`super::model::FETCH_DONE`] last, once the files are on the disk and it
///    has looked at the size of each once more.
///
/// Its log says how far it is, and its last line and termination message why
/// it failed. It ends with 0 only when every file is there: a fetch that was
/// told to stop ends with 143. With [`FETCH_NOT_AGAIN`] someone has to change
/// something first, and the Job fails at once.
pub fn fetch_job(fetch: &Fetch<'_>) -> Result<Job, String> {
    let Fetch {
        model,
        version,
        charter,
        tenir_image,
        signs_in,
    } = fetch;
    let source = &version.source;
    let (Some(name), Some(into)) = (fetch_name(model, version), into(source)) else {
        return Err(format!(
            "{source} is a volume already, so nothing fetches it"
        ));
    };
    if charter.checkpoint_class().is_none() {
        return Err(
            "the charter names no checkpoints.storageClass, so there is no volume to fetch into"
                .to_owned(),
        );
    }
    let secret = charter.checkpoints.as_ref();
    let secret = secret.and_then(|c| c.read_secret.as_ref());
    let env: Vec<Value> = match (signs_in, secret) {
        (false, _) => Vec::new(),
        (true, None) => {
            return Err(format!(
                "{source} asks for a sign-in, and the charter names no Secret to read it with: ops name one under checkpoints.readSecret"
            ));
        }
        (true, Some(secret)) => keys(source)
            .iter()
            .map(|(key, needed)| {
                let mut read = json!({ "name": secret.as_str(), "key": key });
                if *needed == Needed::WhenThere {
                    read["optional"] = json!(true);
                }
                json!({ "name": key, "valueFrom": { "secretKeyRef": read } })
            })
            .collect(),
    };
    let labels = json!({
        "app.kubernetes.io/managed-by": "tenir",
        "tenir.dev/team": model.team.as_str(),
        "tenir.dev/model": model.name.as_str(),
        FETCH_JOB_LABEL.0: FETCH_JOB_LABEL.1,
    });
    let mut pod_security = restricted_pod();
    pod_security["runAsUser"] = json!(USER);
    pod_security["runAsGroup"] = json!(USER);
    // An empty volume is often root's. Once its folder is the group's, the
    // files in it are not gone through again.
    pod_security["fsGroup"] = json!(USER);
    pod_security["fsGroupChangePolicy"] = json!("OnRootMismatch");
    let mut container = json!({
        "name": CONTAINER,
        "image": tenir_image,
        "args": arguments(source, &into, &kept(model)),
        "resources": {
            "requests": { "cpu": cpu(FETCH_CPU_M), "memory": memory(FETCH_MEMORY_MI) },
            "limits": { "memory": memory(FETCH_MEMORY_MI) },
        },
        "securityContext": restricted(),
        "volumeMounts": [{ "name": VOLUME, "mountPath": FETCH_DIR }],
    });
    if !env.is_empty() {
        container["env"] = json!(env);
    }
    serde_json::from_value(json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": name,
            "namespace": models_namespace(&model.team),
            "labels": labels,
        },
        "spec": {
            "backoffLimit": FETCH_RETRIES,
            "podReplacementPolicy": "Failed",
            "podFailurePolicy": { "rules": [
                {
                    "action": "FailJob",
                    "onExitCodes": { "containerName": CONTAINER, "operator": "In", "values": [FETCH_NOT_AGAIN] },
                },
                {
                    "action": "Ignore",
                    "onPodConditions": [{ "type": "DisruptionTarget", "status": "True" }],
                },
            ] },
            "activeDeadlineSeconds": FETCH_DEADLINE_SECONDS,
            "template": {
                "metadata": { "labels": labels },
                "spec": {
                    "serviceAccountName": FETCH_ACCOUNT,
                    "automountServiceAccountToken": false,
                    "enableServiceLinks": false,
                    "restartPolicy": "Never",
                    "securityContext": pod_security,
                    "containers": [container],
                    "volumes": [{
                        "name": VOLUME,
                        "persistentVolumeClaim": { "claimName": checkpoints_claim(&model.name) },
                    }],
                },
            },
        },
    }))
    .map_err(|e| format!("the fetch's Job is none: {e}"))
}

/// The Job of [`fetch_job`] for a person who brings a model back without Tenir
/// (`REBUILD.md`). None where nothing fetches the version's files.
///
/// It is the same Job under the same name, so a keeper that comes back while it
/// runs takes it for its own. Whether the files ask for a sign-in is not in the
/// record: where the charter names a Secret for that, this one has its keys as
/// far as they are there, and says itself when it needs one that is not.
pub(super) fn by_hand(
    model: &PlacedModel,
    version: &ModelVersion,
    charter: &Charter,
    tenir_image: &str,
) -> Result<Option<Value>, String> {
    if !charter.fetches(&version.source) {
        return Ok(None);
    }
    let secret = charter.checkpoints.as_ref();
    let job = fetch_job(&Fetch {
        model,
        version,
        charter,
        tenir_image,
        signs_in: secret.is_some_and(|c| c.read_secret.is_some()),
    })?;
    let mut job = serde_json::to_value(job).map_err(|e| e.to_string())?;
    let keys = job.pointer_mut("/spec/template/spec/containers/0/env");
    for key in keys.and_then(Value::as_array_mut).into_iter().flatten() {
        key["valueFrom"]["secretKeyRef"]["optional"] = json!(true);
    }
    Ok(Some(job))
}

/// The folder that a source is fetched into, as the fetch's pod sees it.
fn into(source: &ModelSource) -> Option<String> {
    Some(format!("{FETCH_DIR}/{}", checkpoint_folder(source)?))
}

/// The folders of a model's volume that belong to the versions that the
/// record places, in the order of their names.
fn kept(model: &PlacedModel) -> BTreeSet<String> {
    let sources = model.versions.iter().map(|v| &v.source);
    sources.filter_map(checkpoint_folder).collect()
}

/// Whether a folder of a model's volume has the name that Tenir gives to one
/// that it fetches into ([`checkpoint_folder`]): 12 characters of a commit or
/// of a SHA-256. A fetch may remove no other.
pub fn is_checkpoint_folder(name: &str) -> bool {
    name.len() == 12 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// What the Job's command is told, which the guard holds it to.
fn arguments(source: &ModelSource, into: &str, kept: &BTreeSet<String>) -> Vec<String> {
    let mut arguments = vec![
        FETCH_COMMAND.to_owned(),
        "--source".to_owned(),
        source.as_str().to_owned(),
        "--into".to_owned(),
        into.to_owned(),
    ];
    for folder in kept {
        arguments.extend(["--keep".to_owned(), folder.clone()]);
    }
    arguments
}

/// The keys that read a source which asks for a sign-in.
pub(super) fn keys(source: &ModelSource) -> &'static [(&'static str, Needed)] {
    if source.as_str().starts_with("s3://") {
        &STORE_KEYS
    } else {
        &HUGGING_FACE_KEYS
    }
}

/// The keys that the Secret of `checkpoints.readSecret` has to hold for a
/// source that asks for a sign-in.
pub fn keys_needed(source: &ModelSource) -> Vec<&'static str> {
    let needed = keys(source).iter().filter(|(_, n)| *n == Needed::Always);
    needed.map(|(key, _)| *key).collect()
}

/// What the files around a team's fetches are made with.
pub(super) struct Around<'a> {
    pub team: &'a Name,
    /// The team's models on the platform.
    pub models: Vec<&'a PlacedModel>,
    pub charter: &'a Charter,
    pub tenir_image: &'a str,
    /// Tenir's own namespace, where the keeper's account is.
    pub keeper_namespace: &'a str,
}

impl Around<'_> {
    fn metadata(&self, name: &str) -> Value {
        json!({ "name": name, "namespace": models_namespace(self.team), "labels": self.labels() })
    }

    fn labels(&self) -> Value {
        json!({ "app.kubernetes.io/managed-by": "tenir", "tenir.dev/team": self.team.as_str() })
    }

    /// Whether any file of the team's models is fetched. Where none is, the
    /// keeper has no right there.
    pub(super) fn is_needed(&self) -> bool {
        self.versions()
            .any(|(_, v)| self.charter.fetches(&v.source))
    }

    pub(super) fn versions(&self) -> impl Iterator<Item = (&PlacedModel, &ModelVersion)> {
        self.models
            .iter()
            .flat_map(|model| model.versions.iter().map(move |v| (*model, v)))
    }
}

/// The account of a team's fetches, what their pods reach, and the guard on
/// the keeper's right to start them.
pub(super) fn surroundings(on: &Around<'_>) -> Vec<Value> {
    let mut account = json!({
        "apiVersion": "v1",
        "kind": "ServiceAccount",
        "metadata": on.metadata(FETCH_ACCOUNT),
        "automountServiceAccountToken": false,
    });
    let registry = on.charter.registry();
    if let Some(secret) = registry.as_ref().and_then(|r| r.pull_secret()) {
        account["imagePullSecrets"] = json!([{ "name": secret }]);
    }
    let guard = fetch_guard(on.team);
    let keeper = format!("system:serviceaccount:{}:tenir-keeper", on.keeper_namespace);
    let validations: Vec<Value> = rules(on)
        .into_iter()
        .map(|(expression, message)| json!({ "expression": expression, "message": message }))
        .collect();
    vec![
        account,
        json!({
            "apiVersion": "networking.k8s.io/v1",
            "kind": "NetworkPolicy",
            "metadata": on.metadata(FETCH_ACCOUNT),
            "spec": {
                "podSelector": { "matchLabels": { FETCH_JOB_LABEL.0: FETCH_JOB_LABEL.1 } },
                "policyTypes": ["Ingress", "Egress"],
                "ingress": [],
                // A policy cannot name the source's host.
                "egress": [
                    { "ports": [{ "protocol": "UDP", "port": 53 }, { "protocol": "TCP", "port": 53 }] },
                    { "ports": [{ "protocol": "TCP", "port": 443 }] },
                ],
            },
        }),
        json!({
            "apiVersion": "admissionregistration.k8s.io/v1",
            "kind": "ValidatingAdmissionPolicy",
            "metadata": { "name": guard, "labels": on.labels() },
            "spec": {
                "failurePolicy": "Fail",
                "matchConstraints": {
                    "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": models_namespace(on.team) } },
                    "resourceRules": [{
                        "apiGroups": ["batch"],
                        "apiVersions": ["*"],
                        "operations": ["CREATE", "UPDATE", "DELETE"],
                        "resources": ["jobs"],
                    }],
                },
                "matchConditions": [
                    {
                        "name": "the-keeper",
                        "expression": format!("request.userInfo.username == {}", quoted(&keeper)),
                    },
                    // Those have a guard of their own ([`super::model_proof`]),
                    // wherever the team has a model.
                    {
                        "name": "no-proof",
                        "expression": format!("!{}", labelled(PROOF_JOB_LABEL)),
                    },
                ],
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

/// The keeper's right in the namespace of a team's models: to start a fetch,
/// to follow it and read why one failed, and to delete it. Kubernetes looks at
/// nothing in a Job that is created, so this right is in a file of its own,
/// applied after the guard on it: where the cluster takes no guard, the
/// right is never applied.
pub(super) fn keepers_right(on: &Around<'_>) -> Vec<Value> {
    vec![
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "Role",
            "metadata": on.metadata(FETCH_ROLE),
            "rules": [
                { "apiGroups": ["batch"], "resources": ["jobs"], "verbs": ["create", "get", "list", "watch", "delete"] },
                { "apiGroups": [""], "resources": ["pods"], "verbs": ["get", "list"] },
                { "apiGroups": [""], "resources": ["pods/log"], "verbs": ["get"] },
            ],
        }),
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "RoleBinding",
            "metadata": on.metadata(FETCH_ROLE),
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": FETCH_ROLE },
            "subjects": [{ "kind": "ServiceAccount", "name": "tenir-keeper", "namespace": on.keeper_namespace }],
        }),
    ]
}

/// `text` as a string of CEL, which holds no line's end as it is.
pub(super) fn quoted(text: &str) -> String {
    let text = text.replace('\\', "\\\\").replace('\'', "\\'");
    format!("'{}'", text.replace('\n', "\\n"))
}

/// What the guard admits of the keeper's Jobs in the namespace of a team's
/// models, one rule and its words each: the Job of [`fetch_job`] for a version
/// that the record places, and no other. Without it, the right to create a
/// Job there is one to run any image with the team's Secret, on the team's
/// volumes and GPUs, or with the labels by which the door finds a model's
/// pods.
///
/// Each rule is written for Kubernetes' CEL: a field that may be absent is
/// asked with `has()` before it is read, and a rule that fails to evaluate
/// refuses, since the policy fails closed. Every rule of a create begins with
/// `request.operation == 'DELETE' ||`, so that a delete is judged by its own
/// rule alone. A field that the cluster's version does not know is absent.
fn rules(on: &Around<'_>) -> Vec<(String, String)> {
    let spec = "object.spec.template.spec";
    let meta = "object.spec.template.metadata";
    let (team, namespace) = (on.team, models_namespace(on.team));
    let create = |rule: String| format!("request.operation == 'DELETE' || ({rule})");
    let absent = |at: &str, fields: &[&str]| {
        let absent: Vec<String> = fields.iter().map(|f| format!("!has({at}.{f})")).collect();
        absent.join(" && ")
    };
    let off = |at: &str, field: &str| format!("(!has({at}.{field}) || {at}.{field} == false)");
    let list = |keys: &[&str]| {
        let keys: Vec<String> = keys.iter().map(|key| quoted(key)).collect();
        format!("[{}]", keys.join(", "))
    };

    // The versions that share their files share their fetch.
    let fetches: BTreeSet<String> = on
        .versions()
        .filter(|(_, v)| on.charter.fetches(&v.source))
        .filter_map(|(model, version)| {
            let into = into(&version.source)?;
            let args: Vec<String> = arguments(&version.source, &into, &kept(model))
                .iter()
                .map(|arg| quoted(arg))
                .collect();
            Some(format!(
                "object.metadata.name == {} && {spec}.containers[0].args == [{}] && {spec}.volumes[0].persistentVolumeClaim.claimName == {} && object.metadata.labels['tenir.dev/model'] == {}",
                quoted(&fetch_name(model, version)?),
                args.join(", "),
                quoted(&checkpoints_claim(&model.name)),
                quoted(model.name.as_str()),
            ))
        })
        .collect();
    let fetches: Vec<String> = fetches.iter().map(|one| format!("({one})")).collect();
    let one_of_them = match fetches.as_slice() {
        [] => "false".to_owned(),
        _ => fetches.join(" || "),
    };

    let read_secret = on.charter.checkpoints.as_ref();
    let read_secret = read_secret.and_then(|c| c.read_secret.as_ref());
    let env = match read_secret {
        None => "!has(c.env)".to_owned(),
        Some(secret) => {
            let keys: Vec<&str> = HUGGING_FACE_KEYS
                .iter()
                .chain(&STORE_KEYS)
                .map(|(key, _)| *key)
                .collect();
            format!(
                "(!has(c.env) || c.env.all(e, e.name in {} && !has(e.value) && has(e.valueFrom) && has(e.valueFrom.secretKeyRef) && e.valueFrom.secretKeyRef.name == {} && e.valueFrom.secretKeyRef.key == e.name))",
                list(&keys),
                quoted(secret.as_str())
            )
        }
    };
    // The API server writes an amount as `cpu` and `memory` do.
    let amounts = |of: &str, amounts: &[(&str, String)]| {
        let each: Vec<String> = amounts
            .iter()
            .map(|(name, amount)| format!("c.resources.{of}['{name}'] == {}", quoted(amount)))
            .collect();
        format!(
            "has(c.resources.{of}) && size(c.resources.{of}) == {} && {}",
            amounts.len(),
            each.join(" && ")
        )
    };
    let (fetch_cpu, fetch_memory) = (cpu(FETCH_CPU_M), memory(FETCH_MEMORY_MI));
    let labels = |at: &str| {
        format!(
            "has({at}.labels) && {at}.labels.all(k, k in {}) && {at}.labels['app.kubernetes.io/managed-by'] == 'tenir' && {at}.labels['tenir.dev/team'] == {} && {at}.labels['{}'] == '{}'",
            list(&LABELS),
            quoted(team.as_str()),
            FETCH_JOB_LABEL.0,
            FETCH_JOB_LABEL.1
        )
    };
    let rules = "object.spec.podFailurePolicy.rules";
    let (not_again, disrupted) = (
        format!("{rules}[0].onExitCodes"),
        format!("{rules}[1].onPodConditions"),
    );
    let once = |field: &str| format!("(!has(object.spec.{field}) || object.spec.{field} == 1)");

    vec![
        (
            create(one_of_them),
            format!(
                "the keeper's Job in {namespace} fetches the files of a version that the record places there, into the volume of its model, under the name that Tenir gives it"
            ),
        ),
        (
            create(format!(
                "{spec}.serviceAccountName == '{FETCH_ACCOUNT}' && (!has({spec}.serviceAccount) || {spec}.serviceAccount == '{FETCH_ACCOUNT}') && has({spec}.automountServiceAccountToken) && {spec}.automountServiceAccountToken == false"
            )),
            format!("the fetch's Job runs as {FETCH_ACCOUNT}, and mounts no token of it"),
        ),
        (
            create(format!(
                "size({spec}.containers) == 1 && {spec}.containers.all(c, c.image == {} && {} && {env} && has(c.resources) && !has(c.resources.claims) && {} && {} && size(c.volumeMounts) == 1 && c.volumeMounts[0].name == '{VOLUME}' && c.volumeMounts[0].mountPath == '{FETCH_DIR}' && {})",
                quoted(on.tenir_image),
                absent(
                    "c",
                    &[
                        "command",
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
                ),
                amounts(
                    "requests",
                    &[("cpu", fetch_cpu.clone()), ("memory", fetch_memory.clone())]
                ),
                amounts("limits", &[("memory", fetch_memory.clone())]),
                absent("c.volumeMounts[0]", &["subPath", "subPathExpr", "mountPropagation"]),
            )),
            match read_secret {
                Some(secret) => format!(
                    "the fetch's Job runs one container of Tenir's own image, with no command, hook, probe or port of its own, {fetch_cpu} CPU and {fetch_memory} of memory and no GPU, nothing in its environment but the keys of the Secret {secret}, and the volume at {FETCH_DIR}"
                ),
                None => format!(
                    "the fetch's Job runs one container of Tenir's own image, with no command, hook, probe or port of its own, {fetch_cpu} CPU and {fetch_memory} of memory and no GPU, nothing in its environment, and the volume at {FETCH_DIR}"
                ),
            },
        ),
        (
            create(format!(
                "{spec}.containers.all(c, has(c.securityContext) && has(c.securityContext.allowPrivilegeEscalation) && c.securityContext.allowPrivilegeEscalation == false && has(c.securityContext.readOnlyRootFilesystem) && c.securityContext.readOnlyRootFilesystem == true && has(c.securityContext.capabilities) && !has(c.securityContext.capabilities.add) && has(c.securityContext.capabilities.drop) && c.securityContext.capabilities.drop == ['ALL'] && {} && (!has(c.securityContext.procMount) || c.securityContext.procMount == 'Default')) && {spec}.securityContext.runAsNonRoot == true && {spec}.securityContext.runAsUser == {USER} && {spec}.securityContext.runAsGroup == {USER} && {spec}.securityContext.seccompProfile.type == 'RuntimeDefault' && (!has({spec}.securityContext.fsGroup) || {spec}.securityContext.fsGroup == {USER}) && {}",
                absent(
                    "c.securityContext",
                    &[
                        "privileged",
                        "runAsUser",
                        "runAsGroup",
                        "runAsNonRoot",
                        "seccompProfile",
                        "seLinuxOptions",
                        "windowsOptions",
                        "appArmorProfile",
                    ]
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
                "the fetch's Job runs as user {USER}, without a privilege, with a root that is read only and the runtime's default seccomp profile"
            ),
        ),
        (
            create(format!(
                "{spec}.restartPolicy == 'Never' && has(object.spec.backoffLimit) && object.spec.backoffLimit <= {FETCH_RETRIES} && has(object.spec.activeDeadlineSeconds) && object.spec.activeDeadlineSeconds <= {FETCH_DEADLINE_SECONDS} && {} && {} && {} && {} && {}",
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
                "the fetch's Job runs one pod at a time, tries {FETCH_RETRIES} times more at most, and ends within {FETCH_DEADLINE_SECONDS} seconds, with no selector, manager, suspension or success policy of its own"
            ),
        ),
        (
            // In a rule, Kubernetes takes exit codes or conditions, never both.
            create(format!(
                "has(object.spec.podReplacementPolicy) && object.spec.podReplacementPolicy == 'Failed' && has(object.spec.podFailurePolicy) && size({rules}) == 2 && {rules}[0].action == 'FailJob' && has({not_again}) && has({not_again}.containerName) && {not_again}.containerName == '{CONTAINER}' && {not_again}.operator == 'In' && {not_again}.values == [{FETCH_NOT_AGAIN}] && {rules}[1].action == 'Ignore' && has({disrupted}) && size({disrupted}) == 1 && {disrupted}[0].type == 'DisruptionTarget' && {disrupted}[0].status == 'True'"
            )),
            format!(
                "the fetch's Job starts a pod once the one before it has ended, fails at once on exit status {FETCH_NOT_AGAIN}, and does not count a pod that a disruption took away"
            ),
        ),
        (
            create(format!(
                "{} && {} && {} && {} && {} && (!has({spec}.terminationGracePeriodSeconds) || {spec}.terminationGracePeriodSeconds == {GRACE_SECONDS}) && (!has({spec}.dnsPolicy) || {spec}.dnsPolicy == 'ClusterFirst') && (!has({spec}.schedulerName) || {spec}.schedulerName == 'default-scheduler')",
                absent(
                    spec,
                    &[
                        "initContainers",
                        "ephemeralContainers",
                        "nodeName",
                        "nodeSelector",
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
            "the fetch's Job has no other container, no access to its node, and no node, toleration, gate, group, priority, system, runtime class, device claim, pull Secret, host name, DNS or time to stop of its own".to_owned(),
        ),
        (
            create(format!(
                "size({spec}.volumes) == 1 && {spec}.volumes[0].name == '{VOLUME}' && has({spec}.volumes[0].persistentVolumeClaim)"
            )),
            "the fetch's Job mounts one volume, the one of its model's files".to_owned(),
        ),
        (
            create(format!(
                "{} && has({meta}) && {} && {} && {} && object.metadata.labels['tenir.dev/model'] == {meta}.labels['tenir.dev/model'] && (!has({meta}.annotations) || size({meta}.annotations) == 0)",
                labels("object.metadata"),
                labels(meta),
                absent("object.metadata", &["finalizers", "ownerReferences"]),
                absent(meta, &["finalizers", "ownerReferences"]),
            )),
            "the fetch's Job and its pod carry the labels that Tenir gives them and no other, no finalizer and no owner, and its pod no annotation".to_owned(),
        ),
        (
            format!(
                "request.operation != 'DELETE' || (has(oldObject.metadata.labels) && '{0}' in oldObject.metadata.labels && oldObject.metadata.labels['{0}'] == '{1}')",
                FETCH_JOB_LABEL.0, FETCH_JOB_LABEL.1
            ),
            format!("the keeper deletes in {namespace} the Job of a fetch alone"),
        ),
    ]
}
