// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The worker pool's log, read through the Kubernetes API: a pod whose log
//! cannot be read is skipped, so one bad worker does not lose every run's
//! log.

use std::time::Duration;

use serde_json::json;
use tenir_keeper::run::{PoolLogs, WorkerLogs};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn a_pod_whose_log_cannot_be_read_is_skipped() {
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/namespaces/tenir-workers/pods"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "apiVersion": "v1", "kind": "PodList", "metadata": {},
            "items": [
                { "metadata": { "name": "worker-a", "namespace": "tenir-workers" } },
                { "metadata": { "name": "worker-b", "namespace": "tenir-workers" } },
            ],
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/namespaces/tenir-workers/pods/worker-a/log"))
        // With the kubelet's time of each line.
        .and(query_param("timestamps", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_string("a line of worker-a\n"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/namespaces/tenir-workers/pods/worker-b/log"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({
            "apiVersion": "v1", "kind": "Status", "status": "Failure",
            "message": "the node is gone", "code": 500,
        })))
        .mount(&server)
        .await;
    let config = kube::Config::new(server.uri().parse().unwrap());
    let client = kube::Client::try_from(config).unwrap();
    let logs = PoolLogs {
        client,
        namespace: "tenir-workers".into(),
        pool: "tenir-workers".into(),
    };
    let text = logs.read(Duration::from_secs(60)).await;
    assert!(
        text.as_deref()
            .is_ok_and(|t| t.contains("a line of worker-a")),
        "{text:?}"
    );
}
