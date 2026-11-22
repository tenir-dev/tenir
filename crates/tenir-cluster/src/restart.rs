// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A Deployment restarted the way `kubectl rollout restart` does it, by a
//! stamp on its pod template. The stamp is the reason, not the time, so
//! restarting again for the same reason changes nothing. Run by the Job that
//! follows a change of the credential provider's policy, which the provider
//! reads only when it starts; it needs `get` and `patch` on that Deployment.

use k8s_openapi::api::apps::v1::Deployment;
use kube::api::{Api, Patch, PatchParams};

pub const RESTARTED_FOR: &str = "tenir.dev/restarted-for";

/// Whether the Deployment was restarted now, or already had been for `reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restart {
    Restarted,
    AlreadyFor,
}

pub async fn restart(
    client: kube::Client,
    namespace: &str,
    name: &str,
    reason: &str,
) -> Result<Restart, kube::Error> {
    let deployments: Api<Deployment> = Api::namespaced(client, namespace);
    let current = deployments.get(name).await?;
    let stamped = current
        .spec
        .as_ref()
        .and_then(|s| s.template.metadata.as_ref())
        .and_then(|m| m.annotations.as_ref())
        .and_then(|a| a.get(RESTARTED_FOR));
    if stamped.map(String::as_str) == Some(reason) {
        return Ok(Restart::AlreadyFor);
    }
    let patch = serde_json::json!({
        "spec": { "template": { "metadata": { "annotations": { RESTARTED_FOR: reason } } } },
    });
    deployments
        .patch(name, &PatchParams::default(), &Patch::Merge(&patch))
        .await?;
    Ok(Restart::Restarted)
}

/// The same, from inside the cluster, as the pod's own account.
pub async fn restart_in_cluster(
    namespace: &str,
    name: &str,
    reason: &str,
) -> Result<Restart, kube::Error> {
    crate::tls();
    restart(kube::Client::try_default().await?, namespace, name, reason).await
}
