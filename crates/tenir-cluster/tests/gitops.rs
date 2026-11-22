// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use serde_json::json;
use tempfile::TempDir;
use tenir_cluster::gitops::argo::ArgoCd;
use tenir_cluster::gitops::{AppRef, GitOpsEngine};
use tenir_cluster::{Error, Reader};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REVISION: &str = "3f9c2e1d4b5a69788796a5b4c3d2e1f0a9b8c7d6";

async fn reader(server: &MockServer) -> (Reader, TempDir) {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("kubeconfig");
    let config = json!({
        "apiVersion": "v1", "kind": "Config",
        "clusters": [{ "name": "fake", "cluster": { "server": server.uri() } }],
        "contexts": [{ "name": "fake", "context": { "cluster": "fake", "user": "reader" } }],
        "users": [{ "name": "reader", "user": { "token": "fake-reader-token" } }],
        "current-context": "fake",
    });
    std::fs::write(&file, serde_json::to_vec(&config).unwrap()).unwrap();
    (Reader::from_kubeconfig(&file, None).await.unwrap(), dir)
}

fn app(name: &str) -> AppRef {
    AppRef {
        namespace: "argocd".into(),
        name: name.into(),
    }
}

#[tokio::test]
async fn reads_an_application_at_a_revision() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(
            "/apis/argoproj.io/v1alpha1/namespaces/argocd/applications/tenir-system",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
            "metadata": { "name": "tenir-system", "namespace": "argocd" },
            "status": {
                "sync": { "status": "Synced", "revision": REVISION },
                "health": { "status": "Healthy" },
            },
        })))
        .mount(&server)
        .await;
    let (reader, _dir) = reader(&server).await;
    let applied = ArgoCd::new(&reader)
        .applied(&app("tenir-system"), REVISION)
        .await
        .unwrap();
    assert!(applied.synced && applied.healthy);
}

#[tokio::test]
async fn a_missing_application_is_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/apis/argoproj.io/v1alpha1/namespaces/argocd/applications/tenir-apps"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "kind": "Status", "apiVersion": "v1", "status": "Failure", "reason": "NotFound", "code": 404,
            "message": "applications.argoproj.io \"tenir-apps\" not found",
        })))
        .mount(&server)
        .await;
    let (reader, _dir) = reader(&server).await;
    let error = ArgoCd::new(&reader)
        .applied(&app("tenir-apps"), REVISION)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Missing(_)), "{error}");
    assert_eq!(
        error.to_string(),
        "application argocd/tenir-apps does not exist"
    );
}
