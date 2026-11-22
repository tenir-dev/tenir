// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Worker pools and their workers' logs, read through a read-only client.
//! Reading a worker's log needs `list pods` and `get pods/log` in the
//! pool's namespace, and nothing of Agent Substrate's API.

use k8s_openapi::api::core::v1::Pod;
use kube::api::{Api, ApiResource, DynamicObject, ListParams, LogParams};
use kube::core::GroupVersionKind;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pool {
    pub namespace: String,
    pub name: String,
    pub replicas: i64,
    pub ready: i64,
}

impl Pool {
    pub fn is_ready(&self) -> bool {
        self.replicas > 0 && self.ready >= self.replicas
    }
}

fn worker_pools() -> ApiResource {
    ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk("ate.dev", "v1", "WorkerPool"),
        "workerpools",
    )
}

/// The worker pools in a namespace, or in every namespace.
pub async fn pools(
    client: &kube::Client,
    namespace: Option<&str>,
) -> Result<Vec<Pool>, kube::Error> {
    let api: Api<DynamicObject> = match namespace {
        Some(ns) => Api::namespaced_with(client.clone(), ns, &worker_pools()),
        None => Api::all_with(client.clone(), &worker_pools()),
    };
    Ok(api
        .list(&ListParams::default())
        .await?
        .items
        .into_iter()
        .map(|pool| pool_of(&pool))
        .collect())
}

pub fn pool_of(pool: &DynamicObject) -> Pool {
    let number = |v: &Value| v.as_i64().unwrap_or(0);
    Pool {
        namespace: pool.metadata.namespace.clone().unwrap_or_default(),
        name: pool.metadata.name.clone().unwrap_or_default(),
        replicas: number(&pool.data["spec"]["replicas"]),
        ready: number(&pool.data["status"]["readyReplicas"]),
    }
}

/// Every worker pod's log of a pool, by pod name.
pub async fn worker_logs(
    client: &kube::Client,
    namespace: &str,
    pool: &str,
) -> Result<Vec<(String, String)>, kube::Error> {
    let pods: Api<Pod> = Api::namespaced(client.clone(), namespace);
    let selector = ListParams::default().labels(&format!("ate.dev/worker-pool={pool}"));
    let mut logs = Vec::new();
    for pod in pods.list(&selector).await?.items {
        let Some(name) = pod.metadata.name else {
            continue;
        };
        let text = pods.logs(&name, &LogParams::default()).await?;
        logs.push((name, text));
    }
    Ok(logs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pool_is_ready_when_all_its_workers_are() {
        let pool: DynamicObject = serde_json::from_value(serde_json::json!({
            "apiVersion": "ate.dev/v1", "kind": "WorkerPool",
            "metadata": { "name": "ax-workers", "namespace": "ax-system" },
            "spec": { "replicas": 4 }, "status": { "readyReplicas": 3 },
        }))
        .unwrap();
        let read = pool_of(&pool);
        assert_eq!((read.replicas, read.ready), (4, 3));
        assert!(!read.is_ready());
    }
}
