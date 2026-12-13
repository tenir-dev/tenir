// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Which of Agent Substrate's workers are draining, as the session driver
//! learns it: from the worker pods, which it may
//! read in the pool's namespace. A team's driver is an editor of its own
//! atespace and nothing else, and Agent Substrate refuses it the workers'
//! list, a global call (a real Agent Substrate refused an editor `list workers`,
//! as it did each of the global calls).
//!
//! A worker pod marked for deletion is a draining worker: Agent Substrate's
//! controller marks the worker `DRAINING` at the moment the pod is marked,
//! before `SIGTERM` reaches it (seen on a real Agent Substrate, both 0.27 to 0.31 s after the
//! deletion, in each of four runs). When it was marked is the pod's
//! `deletionTimestamp` less its `deletionGracePeriodSeconds`, by the API
//! server's clock. An actor names the pod it runs on in
//! `status.worker_assignment.worker_pod`.

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, SystemTime};

use k8s_openapi::api::core::v1::Pod;
use kube::api::ListParams;
use tenir_cluster::Reader;
use tenir_substrate::control::ate;

/// A worker pod marked for deletion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draining {
    /// The pod's name, as actors name it.
    pub pod: String,
    /// When it was marked, by the API server's clock: `None` when the pod
    /// does not say.
    pub marked: Option<SystemTime>,
}

/// Where the driver learns which workers drain.
pub trait Workers: Send + Sync + 'static {
    /// The worker pods marked for deletion now.
    fn draining(&self) -> Pin<Box<dyn Future<Output = Result<Vec<Draining>, String>> + Send + '_>>;
}

/// The worker pods of one namespace, read with the driver's account.
pub struct Pods {
    reader: Reader,
    namespace: String,
}

impl Pods {
    pub fn new(reader: Reader, namespace: &str) -> Self {
        Self {
            reader,
            namespace: namespace.to_owned(),
        }
    }
}

impl Workers for Pods {
    fn draining(&self) -> Pin<Box<dyn Future<Output = Result<Vec<Draining>, String>> + Send + '_>> {
        Box::pin(async move {
            // From the API server's cache: a pod marked a moment ago may be
            // missed until the next look, a second later.
            let pods = self
                .reader
                .list_in::<Pod>(&self.namespace, &ListParams::default().match_any())
                .await
                .map_err(|e| format!("listing the worker pods in {}: {e}", self.namespace))?;
            Ok(pods.items.iter().filter_map(draining_of).collect())
        })
    }
}

/// `pod` as a draining worker, if it is marked for deletion.
pub fn draining_of(pod: &Pod) -> Option<Draining> {
    let meta = &pod.metadata;
    let deletion = meta.deletion_timestamp.as_ref()?;
    let at = Some(SystemTime::from(deletion.0));
    let grace = meta
        .deletion_grace_period_seconds
        .and_then(|s| u64::try_from(s).ok())
        .map(Duration::from_secs);
    Some(Draining {
        pod: meta.name.clone()?,
        marked: match (at, grace) {
            (Some(at), Some(grace)) => at.checked_sub(grace),
            _ => None,
        },
    })
}

/// The worker pod `actor` runs on, if Agent Substrate says.
pub fn pod_of(actor: &ate::Actor) -> Option<&str> {
    actor
        .status
        .as_ref()
        .and_then(|s| s.worker_assignment.as_ref())
        .map(|w| w.worker_pod.as_str())
        .filter(|p| !p.is_empty())
}

#[cfg(test)]
mod tests {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};

    use super::*;

    #[test]
    fn a_pod_marked_for_deletion_is_a_draining_worker_marked_its_grace_before_its_deadline() {
        let deadline = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let pod = Pod {
            metadata: ObjectMeta {
                name: Some("tenir-workers-abc".into()),
                deletion_timestamp: Some(Time(
                    k8s_openapi::jiff::Timestamp::try_from(deadline).unwrap(),
                )),
                deletion_grace_period_seconds: Some(3600),
                ..ObjectMeta::default()
            },
            ..Pod::default()
        };
        assert_eq!(
            draining_of(&pod),
            Some(Draining {
                pod: "tenir-workers-abc".into(),
                marked: Some(deadline - Duration::from_secs(3600)),
            })
        );
        let live = Pod {
            metadata: ObjectMeta {
                name: Some("tenir-workers-def".into()),
                ..ObjectMeta::default()
            },
            ..Pod::default()
        };
        assert_eq!(draining_of(&live), None);
    }
}
