// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use kube::config::{KubeConfigOptions, Kubeconfig};
use serde_json::json;
use tenir_cluster::secret::{Ensured, ensure_random};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const AT: &str = "/api/v1/namespaces/ax-system/secrets/ax-postgres";
const COLLECTION: &str = "/api/v1/namespaces/ax-system/secrets";

async fn client(server: &MockServer) -> kube::Client {
    let kubeconfig: Kubeconfig = serde_json::from_value(json!({
        "apiVersion": "v1",
        "kind": "Config",
        "clusters": [{ "name": "fake", "cluster": { "server": server.uri() } }],
        "contexts": [{ "name": "fake", "context": { "cluster": "fake", "user": "job" } }],
        "users": [{ "name": "job", "user": { "token": "fake-job-token" } }],
        "current-context": "fake",
    }))
    .expect("kubeconfig");
    let config = kube::Config::from_custom_kubeconfig(kubeconfig, &KubeConfigOptions::default())
        .await
        .expect("config");
    tenir_cluster::tls();
    kube::Client::try_from(config).expect("client")
}

fn not_found() -> ResponseTemplate {
    ResponseTemplate::new(404).set_body_json(json!({
        "kind": "Status", "apiVersion": "v1", "status": "Failure",
        "reason": "NotFound", "code": 404, "message": "secrets \"ax-postgres\" not found",
    }))
}

#[tokio::test]
async fn creates_a_missing_secret_with_a_random_value() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(AT))
        .respond_with(not_found())
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(COLLECTION))
        .and(body_partial_json(json!({
            "metadata": { "name": "ax-postgres", "labels": { "app.kubernetes.io/managed-by": "tenir" } },
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "apiVersion": "v1", "kind": "Secret", "metadata": { "name": "ax-postgres" },
        })))
        .expect(1)
        .mount(&server)
        .await;
    let created = ensure_random(
        client(&server).await,
        "ax-system",
        "ax-postgres",
        "password",
    )
    .await
    .expect("ensured");
    assert_eq!(created, Ensured::Created);
    let posts = server.received_requests().await.unwrap();
    let post = posts
        .iter()
        .find(|r| r.method.as_str() == "POST")
        .expect("a create");
    let body: serde_json::Value = serde_json::from_slice(&post.body).unwrap();
    let password = body["stringData"]["password"].as_str().expect("a password");
    assert_eq!(password.len(), 48);
    assert!(password.bytes().all(|b| b.is_ascii_hexdigit()));
}

#[tokio::test]
async fn leaves_a_secret_that_exists_alone() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(AT))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "apiVersion": "v1", "kind": "Secret", "metadata": { "name": "ax-postgres" },
            "data": { "password": "c2VjcmV0" },
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    let existed = ensure_random(
        client(&server).await,
        "ax-system",
        "ax-postgres",
        "password",
    )
    .await
    .expect("ensured");
    assert_eq!(existed, Ensured::Existed);
}

#[tokio::test]
async fn a_secret_created_meanwhile_counts_as_existing() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(AT))
        .respond_with(not_found())
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(COLLECTION))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "kind": "Status", "apiVersion": "v1", "status": "Failure",
            "reason": "AlreadyExists", "code": 409, "message": "secrets \"ax-postgres\" already exists",
        })))
        .mount(&server)
        .await;
    let existed = ensure_random(
        client(&server).await,
        "ax-system",
        "ax-postgres",
        "password",
    )
    .await
    .expect("ensured");
    assert_eq!(existed, Ensured::Existed);
}
