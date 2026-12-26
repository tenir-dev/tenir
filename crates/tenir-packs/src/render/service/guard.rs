// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper's right in the namespace of a team's services, and the guard on
//! it. The right is to create and delete Jobs, and to read the logs of the
//! pods. By itself it would run any image there, with the team's Secrets
//! mounted, or with the label by which callers are let in. The guard, an
//! admission policy, leaves of it the Job of [`checks::proof_job`] for a
//! version that the record places.
//!
//! It binds the keeper alone. The GitOps engine creates no Job there, and
//! Kubernetes makes those of the schedule from a CronJob that is in the record.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use tenir_record::Name;
use tenir_record::service::PlacedService;

use super::checks::{
    self, ACCOUNT, CHECKS_LABEL, CONTAINER, JOB_LABEL, PROMISE_LABEL, PROOF_JOB, Proof, USER,
    VOLUME,
};
use super::{TEAM_LABEL, VERSION_LABEL, services_namespace};
use crate::render::model::{cpu, memory};
use crate::render::model_fetch::quoted;
use crate::render::service_plan::PLAN_DIR;

/// The keeper's Role in the namespace of a team's services, and its
/// RoleBinding. With the team's name after it, the guard on that right.
pub const ROLE: &str = "tenir-keeper-services";

/// How long Kubernetes gives a pod to stop when nothing says otherwise.
const GRACE_SECONDS: u32 = 30;

/// The labels that a proof's Job and its pod may carry: the keeper's, and
/// those that Kubernetes adds to a Job's pods.
const LABELS: [&str; 10] = [
    "app.kubernetes.io/managed-by",
    TEAM_LABEL,
    CHECKS_LABEL,
    VERSION_LABEL,
    PROMISE_LABEL,
    JOB_LABEL,
    "batch.kubernetes.io/controller-uid",
    "batch.kubernetes.io/job-name",
    "controller-uid",
    "job-name",
];

/// The name of the guard in the namespace of `team`'s services: the admission
/// policy and its binding.
pub fn name(team: &Name) -> String {
    format!("{ROLE}-{team}")
}

/// What the guard and the right are made with.
pub(super) struct Around<'a> {
    pub team: &'a Name,
    /// The team's services on the platform.
    pub services: &'a [&'a PlacedService],
    /// Tenir's own image.
    pub image: &'a str,
    pub keeper_namespace: &'a str,
}

impl Around<'_> {
    fn labels(&self) -> Value {
        json!({ "app.kubernetes.io/managed-by": "tenir", TEAM_LABEL: self.team.as_str() })
    }
}

pub(super) fn guard(on: &Around<'_>) -> Vec<Value> {
    let name = name(on.team);
    let keeper = format!("system:serviceaccount:{}:tenir-keeper", on.keeper_namespace);
    let validations: Vec<Value> = rules(on)
        .into_iter()
        .map(|(expression, message)| json!({ "expression": expression, "message": message }))
        .collect();
    vec![
        json!({
            "apiVersion": "admissionregistration.k8s.io/v1",
            "kind": "ValidatingAdmissionPolicy",
            "metadata": { "name": name, "labels": on.labels() },
            "spec": {
                "failurePolicy": "Fail",
                "matchConstraints": {
                    "namespaceSelector": { "matchLabels": {
                        "kubernetes.io/metadata.name": services_namespace(on.team),
                    } },
                    "resourceRules": [{
                        "apiGroups": ["batch"],
                        "apiVersions": ["*"],
                        "operations": ["CREATE", "UPDATE", "DELETE"],
                        "resources": ["jobs"],
                    }],
                },
                "matchConditions": [{
                    "name": "the-keeper",
                    "expression": format!("request.userInfo.username == {}", quoted(&keeper)),
                }],
                "validations": validations,
            },
        }),
        json!({
            "apiVersion": "admissionregistration.k8s.io/v1",
            "kind": "ValidatingAdmissionPolicyBinding",
            "metadata": { "name": name, "labels": on.labels() },
            "spec": { "policyName": name, "validationActions": ["Deny"] },
        }),
    ]
}

/// The keeper's right: to start and delete a proof, and to read why a copy
/// did not come up or a check said nothing. It reads the Jobs and the pods by
/// the right that it has in every namespace. Kubernetes cannot hold the logs
/// to the pods of one kind.
pub(super) fn keepers_right(on: &Around<'_>) -> Vec<Value> {
    let metadata = json!({
        "name": ROLE,
        "namespace": services_namespace(on.team),
        "labels": on.labels(),
    });
    vec![
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "Role",
            "metadata": metadata,
            "rules": [
                { "apiGroups": ["batch"], "resources": ["jobs"], "verbs": ["create", "delete"] },
                { "apiGroups": [""], "resources": ["pods/log"], "verbs": ["get"] },
            ],
        }),
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "RoleBinding",
            "metadata": metadata,
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": ROLE },
            "subjects": [{
                "kind": "ServiceAccount",
                "name": "tenir-keeper",
                "namespace": on.keeper_namespace,
            }],
        }),
    ]
}

/// A list of CEL's.
fn list<'t>(texts: impl IntoIterator<Item = &'t str>) -> String {
    let texts: Vec<String> = texts.into_iter().map(quoted).collect();
    format!("[{}]", texts.join(", "))
}

/// The Jobs that the guard admits, one list each, which the first rule holds
/// the Job up to: the service that it checks, the version, its promise, the
/// ConfigMap that it reads, how long it may take, and its arguments, which end
/// the list. A version that the record cannot say the proof of is refused where
/// its objects are rendered.
fn proofs(on: &Around<'_>) -> BTreeSet<String> {
    let mut proofs = BTreeSet::new();
    for service in on.services {
        for version in &service.versions {
            let Ok(Some(proof)) = Proof::of(service, version) else {
                continue;
            };
            let (promise, deadline) =
                (version.promise.digest(), proof.deadline_seconds.to_string());
            let plan = checks::config_map(service, &version.promise);
            let first = [
                service.workload.name.as_str(),
                &version.id,
                &promise,
                &plan,
                &deadline,
            ];
            proofs.insert(list(
                first
                    .into_iter()
                    .chain(proof.arguments.iter().map(String::as_str)),
            ));
        }
    }
    proofs
}

/// What the guard admits of the keeper's Jobs, one rule and its words each. It
/// is written as the guard on a model's proof is ([`crate::render::model_proof`]),
/// for Kubernetes' CEL: a field that may be absent is asked with `has()` before
/// it is read, and a rule that fails to evaluate refuses, since the policy
/// fails closed. Every rule of a create begins with `request.operation ==
/// 'DELETE' ||`, so that a delete is judged by its own rule alone. An update is
/// judged as a create is.
///
/// Only the first rule differs from one version to another. It compares lists,
/// so its cost grows by one comparison for each version of the team's.
fn rules(on: &Around<'_>) -> Vec<(String, String)> {
    let spec = "object.spec.template.spec";
    let meta = "object.spec.template.metadata";
    let labels_of_job = "object.metadata.labels";
    let namespace = services_namespace(on.team);
    let create = |rule: String| format!("request.operation == 'DELETE' || ({rule})");
    let absent = |at: &str, fields: &[&str]| {
        let absent: Vec<String> = fields.iter().map(|f| format!("!has({at}.{f})")).collect();
        absent.join(" && ")
    };
    let off = |at: &str, field: &str| format!("(!has({at}.{field}) || {at}.{field} == false)");
    let one = |field: &str| format!("(!has(object.spec.{field}) || object.spec.{field} == 1)");

    let proofs = proofs(on);
    let of_the_record = if proofs.is_empty() {
        "false".to_owned()
    } else {
        // The number of the proof is the name's last part, and the record does
        // not say it. The labels are of the list, so nothing in them is an
        // expression's.
        // Kubernetes compiles a list only when all of it has one type, which it
        // knows of a text and of no field of a Job: hence each `string()`.
        format!(
            "[string({labels_of_job}['{CHECKS_LABEL}']), string({labels_of_job}['{VERSION_LABEL}']), string({labels_of_job}['{PROMISE_LABEL}']), string({spec}.volumes[0].configMap.name), string(object.spec.activeDeadlineSeconds)] + {spec}.containers[0].args in [{}] && object.metadata.name.matches('^' + {labels_of_job}['{CHECKS_LABEL}'] + '-' + {labels_of_job}['{VERSION_LABEL}'] + '-proof-[1-9][0-9]{{0,2}}$')",
            proofs.into_iter().collect::<Vec<_>>().join(", ")
        )
    };

    let container = format!("{spec}.containers[0]");
    let security = format!("{container}.securityContext");
    let pod_security = format!("{spec}.securityContext");
    let resources = format!("{container}.resources");
    let mount = format!("{container}.volumeMounts[0]");
    let volume = format!("{spec}.volumes[0]");
    let same_labels: Vec<String> = [CHECKS_LABEL, VERSION_LABEL, PROMISE_LABEL]
        .iter()
        .map(|label| format!("{meta}.labels['{label}'] == {labels_of_job}['{label}']"))
        .collect();
    let labels = |at: &str| {
        format!(
            "has({at}.labels) && {at}.labels.all(k, k in {}) && {at}.labels['app.kubernetes.io/managed-by'] == 'tenir' && {at}.labels['{TEAM_LABEL}'] == {} && {at}.labels['{JOB_LABEL}'] == '{PROOF_JOB}'",
            list(LABELS),
            quoted(on.team.as_str()),
        )
    };
    let bare = |at: &str| {
        format!(
            "(!has({at}.annotations) || size({at}.annotations) == 0) && {}",
            absent(at, &["finalizers", "ownerReferences"])
        )
    };
    let old = "oldObject.metadata";

    vec![
        (
            create(of_the_record),
            format!(
                "the keeper's Job in {namespace} checks a version that the record places there, by the scenarios that were accepted with it, at that version's address, under the name that Tenir gives the Job"
            ),
        ),
        (
            create(format!(
                "{spec}.serviceAccountName == '{ACCOUNT}' && (!has({spec}.serviceAccount) || {spec}.serviceAccount == '{ACCOUNT}') && has({spec}.automountServiceAccountToken) && {spec}.automountServiceAccountToken == false"
            )),
            format!("the keeper's Job in {namespace} runs as {ACCOUNT}, and mounts no token of it"),
        ),
        (
            create(format!(
                "size({spec}.containers) == 1 && {container}.name == '{CONTAINER}' && {container}.image == {} && {} && has({resources}) && {} && has({resources}.requests) && size({resources}.requests) == 2 && {resources}.requests['cpu'] == {} && {resources}.requests['memory'] == {} && has({resources}.limits) && size({resources}.limits) == 1 && {resources}.limits['memory'] == {}",
                quoted(on.image),
                absent(
                    &container,
                    &[
                        "command",
                        "workingDir",
                        "env",
                        "envFrom",
                        "lifecycle",
                        "livenessProbe",
                        "readinessProbe",
                        "startupProbe",
                        "ports",
                        "volumeDevices",
                        "restartPolicy",
                        "restartPolicyRules",
                        "resizePolicy",
                    ]
                ),
                absent(&resources, &["claims"]),
                quoted(&cpu(checks::CPU_M)),
                quoted(&memory(checks::MEMORY_MI)),
                quoted(&memory(checks::LIMIT_MI)),
            )),
            format!(
                "the keeper's Job in {namespace} runs one container of Tenir's own image, with no command or environment of its own, and with the CPU and memory that a check has"
            ),
        ),
        (
            create(format!(
                "has({security}) && has({security}.allowPrivilegeEscalation) && {security}.allowPrivilegeEscalation == false && has({security}.readOnlyRootFilesystem) && {security}.readOnlyRootFilesystem == true && has({security}.capabilities) && !has({security}.capabilities.add) && has({security}.capabilities.drop) && {security}.capabilities.drop == ['ALL'] && {} && (!has({security}.procMount) || {security}.procMount == 'Default') && {pod_security}.runAsNonRoot == true && {pod_security}.runAsUser == {USER} && {pod_security}.runAsGroup == {USER} && {pod_security}.seccompProfile.type == 'RuntimeDefault' && {}",
                absent(
                    &security,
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
                    &pod_security,
                    &[
                        "fsGroup",
                        "supplementalGroups",
                        "supplementalGroupsPolicy",
                        "sysctls",
                        "seLinuxOptions",
                        "windowsOptions",
                        "appArmorProfile",
                    ]
                ),
            )),
            format!(
                "the keeper's Job in {namespace} runs as user {USER}, without a privilege, with a root that is read only and the runtime's default seccomp profile"
            ),
        ),
        (
            create(format!(
                "{spec}.restartPolicy == 'Never' && has(object.spec.backoffLimit) && object.spec.backoffLimit == 0 && has(object.spec.activeDeadlineSeconds) && has({spec}.activeDeadlineSeconds) && {spec}.activeDeadlineSeconds == object.spec.activeDeadlineSeconds && {} && {} && {} && {} && (!has(object.spec.completionMode) || object.spec.completionMode == 'NonIndexed') && {}",
                one("parallelism"),
                one("completions"),
                off("object.spec", "manualSelector"),
                off("object.spec", "suspend"),
                absent(
                    "object.spec",
                    &[
                        "managedBy",
                        "successPolicy",
                        "podFailurePolicy",
                        "backoffLimitPerIndex",
                        "maxFailedIndexes",
                        "ttlSecondsAfterFinished",
                        "scheduling",
                    ]
                ),
            )),
            format!(
                "the keeper's Job in {namespace} runs one pod, once, with one deadline for both, and with no selector, manager, suspension or policy of its own"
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
                        "workloadRef",
                        "evictionResponders",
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
                "the keeper's Job in {namespace} runs on any node, with no access to it, no other container, and no toleration, priority, runtime class, device claim, pull Secret, host name or DNS of its own"
            ),
        ),
        (
            create(format!(
                "size({spec}.volumes) == 1 && {volume}.name == '{VOLUME}' && has({volume}.configMap) && {} && size({container}.volumeMounts) == 1 && {mount}.name == '{VOLUME}' && {mount}.mountPath == '{PLAN_DIR}' && has({mount}.readOnly) && {mount}.readOnly == true && {}",
                absent(&format!("{volume}.configMap"), &["items", "optional"]),
                absent(&mount, &["subPath", "subPathExpr", "mountPropagation"]),
            )),
            format!(
                "the keeper's Job in {namespace} mounts the ConfigMap with its version's scenarios, to read, and nothing else"
            ),
        ),
        (
            create(format!(
                "{} && has({meta}) && {} && {} && {} && {}",
                labels("object.metadata"),
                labels(meta),
                same_labels.join(" && "),
                bare("object.metadata"),
                bare(meta),
            )),
            format!(
                "the keeper's Job in {namespace} and its pod carry the labels that Tenir gives them and no other, no annotation, no finalizer and no owner"
            ),
        ),
        (
            // A round of the schedule has its CronJob for an owner.
            format!(
                "request.operation != 'DELETE' || (has({old}.labels) && '{JOB_LABEL}' in {old}.labels && {old}.labels['{JOB_LABEL}'] == '{PROOF_JOB}' && !has({old}.ownerReferences))"
            ),
            format!(
                "the keeper deletes in {namespace} a Job that it started itself, and no round of the schedule"
            ),
        ),
    ]
}
