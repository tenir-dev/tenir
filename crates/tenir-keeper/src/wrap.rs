// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The wrap as a Job. The keeper starts it in its own namespace with Tenir's
//! image. Only the Job's pod holds the push credential, a Secret of type
//! `kubernetes.io/dockerconfigjson`, and the pod gets no service account
//! token, because the wrap talks only to registries. `tenir wrap --json`
//! prints the result, which the keeper reads from the pod's log.
//!
//! An agent's image is staged the same way, by a Job of the same shape that
//! runs `tenir stage`: the same image, credentials, limits and labels, and
//! nothing appended to the image.

use k8s_openapi::api::batch::v1::Job;
use serde::de::DeserializeOwned;
use serde_json::json;
use tenir_oci::Staged;
use tenir_oci::wrap::{Endpoint, Wrapped};

/// The label that says which of Tenir's Jobs a Job is.
pub const JOB_LABEL: &str = "tenir.dev/job";
const CREDENTIAL_DIR: &str = "/var/run/tenir/registry";
/// Tenir's image runs as this user.
const TENIR_USER: i64 = 10001;

#[derive(Debug, Clone)]
pub struct WrapJob<'a> {
    pub namespace: &'a str,
    /// Tenir's own image, pinned by digest.
    pub tenir: &'a str,
    /// The owner's image.
    pub image: &'a str,
    /// The runner layer's artifact: where the release pins it, or its copy
    /// in the charter's mirror.
    pub runner: &'a str,
    /// Where the charter says wrapped images go: `registry.wraps`.
    pub to: &'a str,
    pub architecture: &'a str,
    /// The Secret with the push credential, of type `kubernetes.io/dockerconfigjson`.
    pub credential: &'a str,
    /// The Secret that kubelet pulls Tenir's image with, when the charter
    /// names one.
    pub pull_secret: Option<&'a str>,
    pub endpoints: &'a [Endpoint],
    /// The pod's memory limit, such as `1Gi`: every blob passes through
    /// memory once, so it must hold the image's largest layer.
    pub memory: &'a str,
    /// More labels for the Job and its pod, such as the declaration it is for.
    pub labels: &'a [(String, String)],
}

/// An agent's image to stage: a Job like the wrap's, with no runner layer.
#[derive(Debug, Clone)]
pub struct StageJob<'a> {
    pub namespace: &'a str,
    /// Tenir's own image, pinned by digest.
    pub tenir: &'a str,
    /// The owner's image.
    pub image: &'a str,
    /// Where the charter says Tenir's images go: `registry.wraps`.
    pub to: &'a str,
    pub architecture: &'a str,
    /// The Secret with the push credential, of type `kubernetes.io/dockerconfigjson`.
    pub credential: &'a str,
    /// The Secret that kubelet pulls Tenir's image with, when the charter
    /// names one.
    pub pull_secret: Option<&'a str>,
    pub endpoints: &'a [Endpoint],
    /// The pod's memory limit, such as `1Gi`.
    pub memory: &'a str,
    /// More labels for the Job and its pod, such as the declaration it is for.
    pub labels: &'a [(String, String)],
}

/// The Job's template; the cluster names it from `tenir-wrap-`.
pub fn job(spec: &WrapJob<'_>) -> Job {
    let args = vec![
        "wrap".to_owned(),
        spec.image.to_owned(),
        "--runner".to_owned(),
        spec.runner.to_owned(),
        "--to".to_owned(),
        spec.to.to_owned(),
        "--arch".to_owned(),
        spec.architecture.to_owned(),
    ];
    registry_job(
        "wrap",
        args,
        &Pod {
            namespace: spec.namespace,
            tenir: spec.tenir,
            credential: spec.credential,
            pull_secret: spec.pull_secret,
            endpoints: spec.endpoints,
            memory: spec.memory,
            labels: spec.labels,
        },
    )
}

/// The stage Job's template; the cluster names it from `tenir-stage-`.
pub fn stage_job(spec: &StageJob<'_>) -> Job {
    let args = vec![
        "stage".to_owned(),
        spec.image.to_owned(),
        "--to".to_owned(),
        spec.to.to_owned(),
        "--arch".to_owned(),
        spec.architecture.to_owned(),
    ];
    registry_job(
        "stage",
        args,
        &Pod {
            namespace: spec.namespace,
            tenir: spec.tenir,
            credential: spec.credential,
            pull_secret: spec.pull_secret,
            endpoints: spec.endpoints,
            memory: spec.memory,
            labels: spec.labels,
        },
    )
}

/// What a Job that talks only to registries runs with.
struct Pod<'a> {
    namespace: &'a str,
    tenir: &'a str,
    credential: &'a str,
    pull_secret: Option<&'a str>,
    endpoints: &'a [Endpoint],
    memory: &'a str,
    labels: &'a [(String, String)],
}

/// A Job named from `tenir-<kind>-` that runs `tenir <args>` with the push
/// credential and prints its result as JSON.
fn registry_job(kind: &str, mut args: Vec<String>, spec: &Pod<'_>) -> Job {
    args.extend([
        "--registry-config".to_owned(),
        format!("{CREDENTIAL_DIR}/config.json"),
        "--json".to_owned(),
    ]);
    for endpoint in spec.endpoints {
        args.push("--endpoint".to_owned());
        args.push(endpoint.to_string());
    }
    let mut labels = json!({ "app.kubernetes.io/managed-by": "tenir", JOB_LABEL: kind });
    for (key, value) in spec.labels {
        labels[key] = json!(value);
    }
    let mut job = json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "generateName": format!("tenir-{kind}-"),
            "namespace": spec.namespace,
            "labels": labels,
        },
        "spec": {
            "backoffLimit": 1,
            "activeDeadlineSeconds": 1800,
            "ttlSecondsAfterFinished": 86400,
            "template": {
                "metadata": { "labels": labels },
                "spec": {
                    "restartPolicy": "Never",
                    "automountServiceAccountToken": false,
                    "enableServiceLinks": false,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": TENIR_USER,
                        "runAsGroup": TENIR_USER,
                        "fsGroup": TENIR_USER,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "containers": [{
                        "name": kind,
                        "image": spec.tenir,
                        "args": args,
                        "resources": {
                            "requests": { "cpu": "100m", "memory": "128Mi" },
                            "limits": { "memory": spec.memory },
                        },
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [{ "name": "registry", "mountPath": CREDENTIAL_DIR, "readOnly": true }],
                    }],
                    "volumes": [{
                        "name": "registry",
                        "secret": {
                            "secretName": spec.credential,
                            "items": [{ "key": ".dockerconfigjson", "path": "config.json" }],
                            "defaultMode": 0o440,
                        },
                    }],
                },
            },
        },
    });
    if let Some(pull) = spec.pull_secret {
        job["spec"]["template"]["spec"]["imagePullSecrets"] = json!([{ "name": pull }]);
    }
    serde_json::from_value(job)
        .unwrap_or_else(|e| unreachable!("the {kind} Job's template is a Job: {e}"))
}

/// The result in the wrap pod's log, or what the log says instead.
pub fn result(log: &str) -> Result<Wrapped, String> {
    printed(log)
}

/// The result in the stage pod's log, or what the log says instead.
pub fn stage_result(log: &str) -> Result<Staged, String> {
    printed(log)
}

/// The JSON a Job printed, or the end of its log, through the secret filter.
fn printed<T: DeserializeOwned>(log: &str) -> Result<T, String> {
    log.find('{')
        .and_then(|start| serde_json::from_str(log[start..].trim_end()).ok())
        .ok_or_else(|| {
            let text = tenir_secrets::filter(log).text;
            let tail: Vec<&str> = text.lines().rev().take(5).collect();
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec<'a>(endpoints: &'a [Endpoint]) -> WrapJob<'a> {
        WrapJob {
            namespace: "tenir-system",
            tenir: "ghcr.io/tenir-dev/tenir@sha256:1",
            image: "ghcr.io/acme/agent:1.4",
            runner: "ghcr.io/acme/tenir/ax-runner-layer:c6299c34b8fc@sha256:2",
            to: "ghcr.io/acme/tenir",
            architecture: "arm64",
            credential: "tenir-registry-push",
            pull_secret: None,
            endpoints,
            memory: "1Gi",
            labels: &[],
        }
    }

    #[test]
    fn the_pod_names_the_charter_s_pull_secret_and_no_other() {
        let pod = |pull| {
            job(&WrapJob {
                credential: "acme-registry-push",
                pull_secret: pull,
                ..spec(&[])
            })
            .spec
            .and_then(|s| s.template.spec)
            .expect("pod")
        };
        assert_eq!(pod(None).image_pull_secrets, None);
        let named = pod(Some("acme-registry-pull"));
        let pull = named.image_pull_secrets.expect("a pull secret");
        assert_eq!(pull.len(), 1);
        assert_eq!(pull[0].name, "acme-registry-pull");
        let secret = named.volumes.as_deref().unwrap_or_default()[0]
            .secret
            .clone()
            .expect("the credential");
        assert_eq!(secret.secret_name.as_deref(), Some("acme-registry-push"));
    }

    #[test]
    fn the_pod_runs_tenir_wrap_with_the_push_credential_and_no_token() {
        let endpoints = ["localhost:5001=http://kind-registry:5000"
            .parse::<Endpoint>()
            .expect("endpoint")];
        let job = job(&spec(&endpoints));
        assert_eq!(job.metadata.generate_name.as_deref(), Some("tenir-wrap-"));
        assert_eq!(job.metadata.namespace.as_deref(), Some("tenir-system"));
        let pod = job.spec.and_then(|s| s.template.spec).expect("pod");
        assert_eq!(pod.automount_service_account_token, Some(false));
        assert_eq!(pod.restart_policy.as_deref(), Some("Never"));
        let container = &pod.containers[0];
        assert_eq!(
            container.image.as_deref(),
            Some("ghcr.io/tenir-dev/tenir@sha256:1")
        );
        assert_eq!(
            container.args.as_deref().unwrap_or_default(),
            [
                "wrap",
                "ghcr.io/acme/agent:1.4",
                "--runner",
                "ghcr.io/acme/tenir/ax-runner-layer:c6299c34b8fc@sha256:2",
                "--to",
                "ghcr.io/acme/tenir",
                "--arch",
                "arm64",
                "--registry-config",
                "/var/run/tenir/registry/config.json",
                "--json",
                "--endpoint",
                "localhost:5001=http://kind-registry:5000",
            ]
        );
        let secret = pod.volumes.as_deref().unwrap_or_default()[0]
            .secret
            .clone()
            .expect("the credential");
        assert_eq!(secret.secret_name.as_deref(), Some("tenir-registry-push"));
        let limits = container
            .resources
            .as_ref()
            .and_then(|r| r.limits.as_ref())
            .expect("limits");
        assert_eq!(limits["memory"].0, "1Gi");
    }

    #[test]
    fn reads_the_result_from_the_log() {
        let log = r#"{
  "original": "ghcr.io/acme/agent@sha256:1",
  "layer": "sha256:2",
  "wrapped": "ghcr.io/acme/tenir/agent:wrap-1-2@sha256:3",
  "digest": "sha256:3",
  "copied": 4,
  "inspection": {
    "reference": "ghcr.io/acme/agent:1.4",
    "pinned": "ghcr.io/acme/agent@sha256:1",
    "digest": "sha256:1",
    "os": "linux",
    "architecture": "arm64",
    "entrypoint": ["/agent"],
    "layers": 1,
    "size": 100
  }
}
"#;
        let wrapped = result(log).expect("the result");
        assert_eq!(wrapped.digest, "sha256:3");
        assert_eq!(wrapped.copied, 4);
        assert_eq!(wrapped.inspection.argv(), ["/agent"]);
        assert_eq!(
            result("tenir: wrapping x: the registry refused the push\n"),
            Err("tenir: wrapping x: the registry refused the push".to_owned())
        );
    }

    #[test]
    fn the_stage_pod_runs_tenir_stage_as_the_wrap_runs_and_appends_nothing() {
        let endpoints = ["localhost:5001=http://kind-registry:5000"
            .parse::<Endpoint>()
            .expect("endpoint")];
        let labels = [("tenir.dev/declaration".to_owned(), "7".to_owned())];
        let staged = stage_job(&StageJob {
            namespace: "tenir-system",
            tenir: "ghcr.io/tenir-dev/tenir@sha256:1",
            image: "ghcr.io/acme/helper:1.4",
            to: "ghcr.io/acme/tenir",
            architecture: "arm64",
            credential: "tenir-registry-push",
            pull_secret: Some("tenir-registry-pull"),
            endpoints: &endpoints,
            memory: "1Gi",
            labels: &labels,
        });
        assert_eq!(
            staged.metadata.generate_name.as_deref(),
            Some("tenir-stage-")
        );
        let job_labels = staged.metadata.labels.clone().expect("labels");
        assert_eq!(job_labels[JOB_LABEL], "stage");
        assert_eq!(job_labels["tenir.dev/declaration"], "7");
        let pod = staged.spec.and_then(|s| s.template.spec).expect("pod");
        assert_eq!(pod.automount_service_account_token, Some(false));
        let container = &pod.containers[0];
        assert_eq!(container.name, "stage");
        assert_eq!(
            container.args.as_deref().unwrap_or_default(),
            [
                "stage",
                "ghcr.io/acme/helper:1.4",
                "--to",
                "ghcr.io/acme/tenir",
                "--arch",
                "arm64",
                "--registry-config",
                "/var/run/tenir/registry/config.json",
                "--json",
                "--endpoint",
                "localhost:5001=http://kind-registry:5000",
            ]
        );
        // The same pod as the wrap's, but for its name and its command.
        let wrapped = job(&WrapJob {
            pull_secret: Some("tenir-registry-pull"),
            labels: &labels,
            image: "ghcr.io/acme/helper:1.4",
            ..spec(&endpoints)
        });
        let mut wrap_pod =
            serde_json::to_value(wrapped.spec.and_then(|s| s.template.spec)).expect("pod");
        let mut stage_pod = serde_json::to_value(&pod).expect("pod");
        for p in [&mut wrap_pod, &mut stage_pod] {
            p["containers"][0]["args"] = serde_json::Value::Null;
            p["containers"][0]["name"] = serde_json::Value::Null;
        }
        assert_eq!(wrap_pod, stage_pod);
    }

    #[test]
    fn reads_the_stage_result_from_the_log() {
        let log = r#"{
  "original": "ghcr.io/acme/helper@sha256:1",
  "staged": "ghcr.io/acme/tenir/helper:stage-1@sha256:1",
  "digest": "sha256:1",
  "copied": 3,
  "inspection": {
    "reference": "ghcr.io/acme/helper:1.4",
    "pinned": "ghcr.io/acme/helper@sha256:1",
    "digest": "sha256:1",
    "os": "linux",
    "architecture": "arm64",
    "entrypoint": ["/helper"],
    "layers": 1,
    "size": 100,
    "exposedPorts": ["80/tcp"],
    "volumes": ["/data"],
    "healthPath": "/healthz"
  }
}
"#;
        let staged = stage_result(log).expect("the result");
        assert_eq!(staged.staged, "ghcr.io/acme/tenir/helper:stage-1@sha256:1");
        assert_eq!(staged.inspection.volumes, ["/data"]);
        assert!(staged.inspection.exposes(80));
        assert_eq!(
            stage_result("tenir: staging x: the registry refused the copy\n"),
            Err("tenir: staging x: the registry refused the copy".to_owned())
        );
    }
}
