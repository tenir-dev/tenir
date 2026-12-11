// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The Jobs onboarding runs on the cluster, through the person's context, in
//! Tenir's namespace, as the keeper's wrap Jobs are made: Tenir's own image,
//! one of the registry's Secrets mounted as a Docker configuration, and no
//! service account token. The step `images` reads the mirror with the read
//! Secret, and the step `sample` pushes the sample with the push Secret, so
//! no credential leaves the cluster. A Job's log says what it found, and the
//! Job is deleted once it ended, its pod with it.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Context as _;

/// Where a Job mounts the Secret.
const CREDENTIAL_DIR: &str = "/var/run/tenir/registry";

/// The Docker configuration the Secret is, in the Job's container.
pub const CREDENTIAL_FILE: &str = "/var/run/tenir/registry/config.json";

/// Tenir's image runs as this user.
const TENIR_USER: i64 = 10001;

/// How often a Job is looked at.
const EVERY: Duration = Duration::from_secs(5);

/// What kubelet says of a container whose image it could not pull.
const NOT_PULLED: [&str; 4] = [
    "ErrImagePull",
    "ImagePullBackOff",
    "InvalidImageName",
    "ErrImageNeverPull",
];

/// One Job of Tenir's image.
pub struct Spec<'a> {
    /// What it is for, such as `sample`: its name starts `tenir-<what>-`,
    /// and its label and its container say it.
    pub what: &'a str,
    /// Tenir's own image, as the keeper runs it.
    pub image: &'a str,
    pub args: Vec<String>,
    /// The Secret mounted as a Docker configuration, at [`CREDENTIAL_FILE`].
    pub mounted: &'a str,
    /// The Secret kubelet pulls Tenir's image with, when the charter names
    /// one.
    pub pull_secret: Option<&'a str>,
    /// How long the Job may run.
    pub limit: Duration,
}

impl Spec<'_> {
    pub fn job(&self, namespace: &str) -> serde_json::Value {
        let labels = serde_json::json!({
            "app.kubernetes.io/managed-by": "tenir",
            "tenir.dev/job": self.what,
        });
        let mut job = serde_json::json!({
            "apiVersion": "batch/v1",
            "kind": "Job",
            "metadata": {
                "generateName": format!("tenir-{}-", self.what),
                "namespace": namespace,
                "labels": labels,
            },
            "spec": {
                "backoffLimit": 0,
                "activeDeadlineSeconds": self.limit.as_secs(),
                "ttlSecondsAfterFinished": 3600,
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
                            "name": self.what,
                            "image": self.image,
                            "args": self.args,
                            "resources": {
                                "requests": { "cpu": "100m", "memory": "128Mi" },
                                "limits": { "memory": "512Mi" },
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
                                "secretName": self.mounted,
                                "items": [{ "key": ".dockerconfigjson", "path": "config.json" }],
                                "defaultMode": 0o440,
                            },
                        }],
                    },
                },
            },
        });
        if let Some(pull) = self.pull_secret {
            job["spec"]["template"]["spec"]["imagePullSecrets"] =
                serde_json::json!([{ "name": pull }]);
        }
        job
    }
}

/// A Job that ran, by its name in its namespace, and how it ended.
pub struct Ran {
    pub name: String,
    pub namespace: String,
    pub end: End,
}

pub enum End {
    /// It ran to its end: whether it succeeded, and its log.
    Ran { succeeded: bool, log: String },
    /// Its pod could not pull Tenir's image: kubelet's reason, and what it
    /// said.
    NotPulled(String),
}

/// Runs the Job, and deletes it once it ended. `started` is told its name
/// and namespace once it is made.
pub async fn run(
    spec: &Spec<'_>,
    kubeconfig: Option<&Path>,
    context: &str,
    started: &(dyn Fn(&str, &str) + Sync),
) -> anyhow::Result<Ran> {
    use k8s_openapi::api::batch::v1::Job;
    use k8s_openapi::api::core::v1::Pod;
    use kube::api::{Api, DeleteParams, ListParams, LogParams, PostParams};

    let namespace = crate::cmd::registry_secrets::namespace();
    let (client, _) = crate::cmd::apply::client(kubeconfig, context).await?;
    let jobs: Api<Job> = Api::namespaced(client.clone(), &namespace);
    let pods: Api<Pod> = Api::namespaced(client, &namespace);
    let wanted: Job = serde_json::from_value(spec.job(&namespace))
        .with_context(|| format!("the {} Job", spec.what))?;
    let made = jobs
        .create(&PostParams::default(), &wanted)
        .await
        .with_context(|| format!("starting the {} Job in {namespace}", spec.what))?;
    let name = made.metadata.name.clone().unwrap_or_default();
    started(&name, &namespace);
    let of_job = ListParams::default().labels(&format!("job-name={name}"));
    let start = Instant::now();
    let ended = loop {
        let job = jobs.get(&name).await?;
        let status = job.status.unwrap_or_default();
        if status.succeeded.unwrap_or(0) > 0 {
            break Some(true);
        }
        if status.failed.unwrap_or(0) > 0 {
            break Some(false);
        }
        let listed = pods.list(&of_job).await?;
        if listed.items.iter().any(|pod| not_pulled(pod).is_some()) {
            break None;
        }
        if start.elapsed() > spec.limit + EVERY * 12 {
            break Some(false);
        }
        tokio::time::sleep(EVERY).await;
    };
    let listed = pods.list(&of_job).await?;
    let end = match ended {
        Some(succeeded) => {
            let mut log = String::new();
            for pod in &listed.items {
                if let Some(pod) = &pod.metadata.name {
                    log = pods
                        .logs(pod, &LogParams::default())
                        .await
                        .unwrap_or_default();
                }
            }
            End::Ran { succeeded, log }
        }
        None => End::NotPulled(listed.items.iter().find_map(not_pulled).unwrap_or_default()),
    };
    let _ = jobs.delete(&name, &DeleteParams::background()).await;
    Ok(Ran {
        name,
        namespace,
        end,
    })
}

/// What kubelet said of the pod's image, when it could not pull it.
fn not_pulled(pod: &k8s_openapi::api::core::v1::Pod) -> Option<String> {
    let statuses = pod.status.as_ref()?.container_statuses.as_ref()?;
    statuses.iter().find_map(|status| {
        let waiting = status.state.as_ref()?.waiting.as_ref()?;
        let reason = waiting.reason.as_deref()?;
        NOT_PULLED
            .contains(&reason)
            .then(|| match &waiting.message {
                Some(message) if !message.is_empty() => format!("{reason}: {message}"),
                _ => reason.to_owned(),
            })
    })
}

/// The last lines of a log, joined, for a message.
pub fn tail(log: &str) -> Option<String> {
    let last: Vec<&str> = log.lines().rev().take(5).collect();
    if last.is_empty() {
        return None;
    }
    Some(last.into_iter().rev().collect::<Vec<_>>().join(" / "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Spec<'static> {
        Spec {
            what: "images",
            image: "registry.example.com/acme/mirror/tenir:0.8.3@sha256:1",
            args: vec!["held-images".to_owned()],
            mounted: "tenir-registry-read",
            pull_secret: Some("tenir-registry-pull"),
            limit: Duration::from_secs(300),
        }
    }

    #[test]
    fn a_job_mounts_its_secret_and_holds_no_token() {
        let job = spec().job("tenir-system");
        assert_eq!(job["metadata"]["generateName"], "tenir-images-");
        assert_eq!(job["metadata"]["labels"]["tenir.dev/job"], "images");
        let pod = &job["spec"]["template"]["spec"];
        assert_eq!(pod["automountServiceAccountToken"], false);
        assert_eq!(
            pod["volumes"][0]["secret"]["secretName"],
            "tenir-registry-read"
        );
        assert_eq!(pod["imagePullSecrets"][0]["name"], "tenir-registry-pull");
        assert_eq!(
            pod["containers"][0]["image"],
            "registry.example.com/acme/mirror/tenir:0.8.3@sha256:1"
        );
        assert_eq!(
            format!(
                "{}/{}",
                pod["containers"][0]["volumeMounts"][0]["mountPath"]
                    .as_str()
                    .unwrap_or_default(),
                pod["volumes"][0]["secret"]["items"][0]["path"]
                    .as_str()
                    .unwrap_or_default()
            ),
            CREDENTIAL_FILE
        );
        assert_eq!(job["spec"]["activeDeadlineSeconds"], 300);
    }

    #[test]
    fn a_pod_whose_image_kubelet_could_not_pull_says_why() {
        let pod: k8s_openapi::api::core::v1::Pod = serde_json::from_value(serde_json::json!({
            "metadata": { "name": "tenir-images-abc-x" },
            "status": { "containerStatuses": [{
                "name": "images", "image": "i", "imageID": "", "ready": false, "restartCount": 0,
                "state": { "waiting": {
                    "reason": "ErrImagePull",
                    "message": "failed to resolve reference \"registry.example.com/acme/mirror/tenir:0.8.3\": not found",
                } },
            }] },
        }))
        .expect("a pod");
        assert_eq!(
            not_pulled(&pod).as_deref(),
            Some(
                "ErrImagePull: failed to resolve reference \"registry.example.com/acme/mirror/tenir:0.8.3\": not found"
            )
        );
        let creating: k8s_openapi::api::core::v1::Pod = serde_json::from_value(serde_json::json!({
            "metadata": { "name": "tenir-images-abc-x" },
            "status": { "containerStatuses": [{
                "name": "images", "image": "i", "imageID": "", "ready": false, "restartCount": 0,
                "state": { "waiting": { "reason": "ContainerCreating" } },
            }] },
        }))
        .expect("a pod");
        assert_eq!(not_pulled(&creating), None);
    }
}
