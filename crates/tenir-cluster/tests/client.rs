// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The read-only client against a fake API server.

use std::path::PathBuf;

use futures::TryStreamExt;
use k8s_openapi::api::core::v1::{Namespace, Pod};
use kube::api::{ApiResource, ListParams, LogParams, WatchEvent, WatchParams};
use kube::core::GroupVersionKind;
use serde_json::json;
use tempfile::TempDir;
use tenir_cluster::Reader;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "fake-reader-token";

/// A kubeconfig with one context for each server, the first one current.
fn kubeconfig(dir: &TempDir, servers: &[(&str, &MockServer)]) -> PathBuf {
    let mut clusters = Vec::new();
    let mut contexts = Vec::new();
    for (name, server) in servers {
        clusters.push(json!({ "name": name, "cluster": { "server": server.uri() } }));
        contexts.push(json!({ "name": name, "context": { "cluster": name, "user": "reader" } }));
    }
    let config = json!({
        "apiVersion": "v1",
        "kind": "Config",
        "clusters": clusters,
        "contexts": contexts,
        "users": [{ "name": "reader", "user": { "token": TOKEN } }],
        "current-context": servers[0].0,
    });
    let file = dir.path().join("kubeconfig");
    std::fs::write(&file, serde_json::to_vec(&config).expect("kubeconfig"))
        .expect("write kubeconfig");
    file
}

async fn reader(server: &MockServer) -> (Reader, TempDir) {
    let dir = TempDir::new().expect("temp dir");
    let file = kubeconfig(&dir, &[("fake", server)]);
    let reader = Reader::from_kubeconfig(&file, None).await.expect("reader");
    (reader, dir)
}

/// A response the fake server gives to a GET with the reader's token.
async fn serve(server: &MockServer, at: &str, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(at))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(response)
        .mount(server)
        .await;
}

async fn assert_only_gets(server: &MockServer) {
    let requests = server.received_requests().await.expect("recorded requests");
    assert!(!requests.is_empty());
    for request in requests {
        assert_eq!(
            request.method.as_str(),
            "GET",
            "{} {}",
            request.method,
            request.url
        );
    }
}

fn namespace(name: &str, version: &str) -> serde_json::Value {
    json!({
        "apiVersion": "v1",
        "kind": "Namespace",
        "metadata": { "name": name, "resourceVersion": version },
    })
}

#[tokio::test]
async fn reads_server_version_and_api_groups() {
    let server = MockServer::start().await;
    serve(
        &server,
        "/version",
        ResponseTemplate::new(200).set_body_json(json!({
            "major": "1", "minor": "37", "gitVersion": "v1.37.0", "gitCommit": "", "gitTreeState": "clean",
            "buildDate": "2026-08-01T00:00:00Z", "goVersion": "go1.26", "compiler": "gc", "platform": "linux/arm64",
        })),
    )
    .await;
    serve(
        &server,
        "/apis",
        ResponseTemplate::new(200).set_body_json(json!({
            "kind": "APIGroupList", "apiVersion": "v1",
            "groups": [{
                "name": "ate.dev",
                "versions": [{ "groupVersion": "ate.dev/v1alpha1", "version": "v1alpha1" }],
                "preferredVersion": { "groupVersion": "ate.dev/v1alpha1", "version": "v1alpha1" },
            }],
        })),
    )
    .await;
    let (reader, _dir) = reader(&server).await;

    let version = reader.server_version().await.expect("version");
    assert_eq!(version.git_version, "v1.37.0");
    let groups = reader.api_groups().await.expect("API groups");
    assert_eq!(groups.groups[0].name, "ate.dev");
    assert_only_gets(&server).await;
}

#[tokio::test]
async fn get_returns_the_object_or_none() {
    let server = MockServer::start().await;
    serve(
        &server,
        "/api/v1/namespaces/ate-system",
        ResponseTemplate::new(200).set_body_json(namespace("ate-system", "7")),
    )
    .await;
    serve(
        &server,
        "/api/v1/namespaces/missing",
        ResponseTemplate::new(404).set_body_json(json!({
            "kind": "Status", "apiVersion": "v1", "status": "Failure",
            "message": "namespaces \"missing\" not found", "reason": "NotFound", "code": 404,
        })),
    )
    .await;
    let (reader, _dir) = reader(&server).await;

    let found = reader.get::<Namespace>("ate-system").await.expect("get");
    assert_eq!(
        found.and_then(|n| n.metadata.name).as_deref(),
        Some("ate-system")
    );
    let missing = reader
        .get::<Namespace>("missing")
        .await
        .expect("get a missing object");
    assert!(missing.is_none());
    assert_only_gets(&server).await;
}

#[tokio::test]
async fn list_in_reads_one_namespace() {
    let server = MockServer::start().await;
    serve(
        &server,
        "/api/v1/namespaces/ate-system/pods",
        ResponseTemplate::new(200).set_body_json(json!({
            "apiVersion": "v1", "kind": "PodList", "metadata": { "resourceVersion": "42" },
            "items": [{
                "apiVersion": "v1", "kind": "Pod",
                "metadata": { "name": "atelet-x7k2p", "namespace": "ate-system" },
                "spec": { "containers": [{ "name": "atelet", "image": "ghcr.io/agent-substrate/substrate/atelet:v1.0.0" }] },
            }],
        })),
    )
    .await;
    let (reader, _dir) = reader(&server).await;

    let pods = reader
        .list_in::<Pod>("ate-system", &ListParams::default())
        .await
        .expect("list");
    let names: Vec<_> = pods
        .items
        .iter()
        .filter_map(|p| p.metadata.name.as_deref())
        .collect();
    assert_eq!(names, ["atelet-x7k2p"]);
    assert_only_gets(&server).await;
}

#[tokio::test]
async fn watch_streams_the_events() {
    let server = MockServer::start().await;
    let events = [
        json!({ "type": "ADDED", "object": namespace("tenir-system", "8") }),
        json!({ "type": "MODIFIED", "object": namespace("tenir-system", "9") }),
    ]
    .iter()
    .map(|event| format!("{event}\n"))
    .collect::<String>();
    Mock::given(method("GET"))
        .and(path("/api/v1/namespaces"))
        .and(query_param("watch", "true"))
        .and(query_param("resourceVersion", "7"))
        .respond_with(ResponseTemplate::new(200).set_body_string(events))
        .mount(&server)
        .await;
    let (reader, _dir) = reader(&server).await;

    let stream = reader
        .watch::<Namespace>(&WatchParams::default().timeout(5), "7")
        .await
        .expect("watch");
    let seen: Vec<_> = stream.try_collect().await.expect("events");
    let kinds: Vec<_> = seen
        .iter()
        .map(|event| match event {
            WatchEvent::Added(n) => format!(
                "added {}",
                n.metadata.resource_version.as_deref().unwrap_or("")
            ),
            WatchEvent::Modified(n) => format!(
                "modified {}",
                n.metadata.resource_version.as_deref().unwrap_or("")
            ),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(kinds, ["added 8", "modified 9"]);
    assert_only_gets(&server).await;
}

#[tokio::test]
async fn logs_reads_one_container() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/namespaces/ax-system/pods/ax-workers-0/log"))
        .and(query_param("container", "worker"))
        .respond_with(ResponseTemplate::new(200).set_body_string("first line\nsecond line\n"))
        .mount(&server)
        .await;
    let (reader, _dir) = reader(&server).await;

    let params = LogParams {
        container: Some("worker".to_owned()),
        ..LogParams::default()
    };
    let log = reader
        .logs("ax-system", "ax-workers-0", &params)
        .await
        .expect("logs");
    assert_eq!(log, "first line\nsecond line\n");
    assert_only_gets(&server).await;
}

#[tokio::test]
async fn list_dynamic_reads_custom_resources() {
    let server = MockServer::start().await;
    serve(
        &server,
        "/apis/ate.dev/v1alpha1/sandboxconfigs",
        ResponseTemplate::new(200).set_body_json(json!({
            "apiVersion": "ate.dev/v1alpha1", "kind": "SandboxConfigList", "metadata": {},
            "items": [{
                "apiVersion": "ate.dev/v1alpha1", "kind": "SandboxConfig",
                "metadata": { "name": "gvisor-default" }, "spec": { "class": "gvisor" },
            }],
        })),
    )
    .await;
    let (reader, _dir) = reader(&server).await;

    let resource = ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk("ate.dev", "v1alpha1", "SandboxConfig"),
        "sandboxconfigs",
    );
    let configs = reader
        .list_dynamic(&resource, None, &ListParams::default())
        .await
        .expect("list custom resources");
    assert_eq!(
        configs.items[0].metadata.name.as_deref(),
        Some("gvisor-default")
    );
    assert_eq!(configs.items[0].data["spec"]["class"], "gvisor");
    assert_only_gets(&server).await;
}

#[tokio::test]
async fn reads_a_group_versions_resources_and_metadata_only_lists() {
    let server = MockServer::start().await;
    serve(
        &server,
        "/apis/certificates.k8s.io/v1beta1",
        ResponseTemplate::new(200).set_body_json(json!({
            "kind": "APIResourceList", "apiVersion": "v1", "groupVersion": "certificates.k8s.io/v1beta1",
            "resources": [{
                "name": "clustertrustbundles", "singularName": "clustertrustbundle", "namespaced": false,
                "kind": "ClusterTrustBundle", "verbs": ["get", "list", "watch"],
            }],
        })),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(
            "/apis/apiextensions.k8s.io/v1/customresourcedefinitions",
        ))
        .and(header(
            "accept",
            "application/json;as=PartialObjectMetadataList;g=meta.k8s.io;v=v1",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "kind": "PartialObjectMetadataList", "apiVersion": "meta.k8s.io/v1", "metadata": {},
            "items": [{
                "kind": "PartialObjectMetadata", "apiVersion": "meta.k8s.io/v1",
                "metadata": { "name": "workerpools.ate.dev" },
            }],
        })))
        .mount(&server)
        .await;
    let (reader, _dir) = reader(&server).await;

    let resources = reader
        .api_resources("certificates.k8s.io/v1beta1")
        .await
        .expect("resources");
    assert_eq!(resources.resources[0].name, "clustertrustbundles");
    let crds = reader
        .list_metadata::<k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition>(
            &ListParams::default(),
        )
        .await
        .expect("metadata only");
    assert_eq!(
        crds.items[0].metadata.name.as_deref(),
        Some("workerpools.ate.dev")
    );
    assert_only_gets(&server).await;
}

#[tokio::test]
async fn a_named_context_selects_its_cluster() {
    let current = MockServer::start().await;
    let other = MockServer::start().await;
    serve(
        &other,
        "/api/v1/namespaces/ax-system",
        ResponseTemplate::new(200).set_body_json(namespace("ax-system", "3")),
    )
    .await;
    let dir = TempDir::new().expect("temp dir");
    let file = kubeconfig(&dir, &[("current", &current), ("other", &other)]);

    let reader = Reader::from_kubeconfig(&file, Some("other"))
        .await
        .expect("reader");
    let found = reader.get::<Namespace>("ax-system").await.expect("get");
    assert!(found.is_some());
    assert!(
        current
            .received_requests()
            .await
            .expect("requests")
            .is_empty()
    );
    assert_only_gets(&other).await;
}

#[tokio::test]
async fn an_unknown_context_is_an_error() {
    let server = MockServer::start().await;
    let dir = TempDir::new().expect("temp dir");
    let file = kubeconfig(&dir, &[("fake", &server)]);

    let error = Reader::from_kubeconfig(&file, Some("prod"))
        .await
        .err()
        .expect("an error");
    assert!(error.to_string().contains("kubeconfig"), "{error}");
}

/// The issuer of service account tokens, from the API server's discovery
/// document, read with the reader's own token.
mod issuer {
    use std::time::Duration;

    use serde_json::json;
    use tenir_cluster::issuer::{DISCOVERY_AT_MOST, DISCOVERY_PATH};
    use wiremock::{MockServer, ResponseTemplate};

    use super::{reader, serve};

    fn document(issuer: &str) -> serde_json::Value {
        json!({
            "issuer": issuer,
            "jwks_uri": format!("{issuer}/openid/v1/jwks"),
            "response_types_supported": ["id_token"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"],
        })
    }

    async fn read(response: ResponseTemplate) -> Result<String, String> {
        let server = MockServer::start().await;
        serve(&server, DISCOVERY_PATH, response).await;
        let (reader, _dir) = reader(&server).await;
        reader
            .service_account_issuer_within(Duration::from_millis(500))
            .await
    }

    #[tokio::test]
    async fn kubernetes_own_issuer_is_read() {
        let found = read(
            ResponseTemplate::new(200)
                .set_body_json(document("https://kubernetes.default.svc.cluster.local")),
        )
        .await;
        assert_eq!(
            found,
            Ok("https://kubernetes.default.svc.cluster.local".to_owned())
        );
    }

    #[tokio::test]
    async fn an_issuer_the_api_server_names_itself_is_read() {
        let issuer = "https://issuer.example.com/v1/projects/p/locations/z/clusters/c";
        let found = read(ResponseTemplate::new(200).set_body_json(document(issuer))).await;
        assert_eq!(found, Ok(issuer.to_owned()));
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed() {
        let server = MockServer::start().await;
        serve(
            &server,
            DISCOVERY_PATH,
            ResponseTemplate::new(302).insert_header("location", "/elsewhere"),
        )
        .await;
        serve(
            &server,
            "/elsewhere",
            ResponseTemplate::new(200).set_body_json(document("https://elsewhere.example")),
        )
        .await;
        let (reader, _dir) = reader(&server).await;
        let found = reader
            .service_account_issuer_within(Duration::from_millis(500))
            .await;
        let why = found.expect_err("a redirect is no answer");
        assert!(why.contains("answered 302"), "{why}");
        let asked: Vec<String> = server
            .received_requests()
            .await
            .expect("recorded requests")
            .iter()
            .map(|r| r.url.path().to_owned())
            .collect();
        assert_eq!(asked, [DISCOVERY_PATH]);
    }

    #[tokio::test]
    async fn an_issuer_that_is_not_https_is_refused() {
        let found = read(
            ResponseTemplate::new(200).set_body_json(document("http://kubernetes.default.svc")),
        )
        .await;
        let why = found.expect_err("not https");
        assert!(why.contains("not an https URL"), "{why}");
    }

    #[tokio::test]
    async fn an_oversized_answer_is_refused() {
        let mut body = document("https://kubernetes.default.svc.cluster.local");
        body["padding"] = json!("x".repeat(DISCOVERY_AT_MOST));
        let found = read(ResponseTemplate::new(200).set_body_json(body)).await;
        let why = found.expect_err("too large");
        assert!(
            why.contains(&format!("over {DISCOVERY_AT_MOST} bytes")),
            "{why}"
        );
    }

    #[tokio::test]
    async fn an_answer_that_does_not_come_in_time_is_none() {
        let found = read(
            ResponseTemplate::new(200)
                .set_body_json(document("https://kubernetes.default.svc.cluster.local"))
                .set_delay(Duration::from_secs(3)),
        )
        .await;
        let why = found.expect_err("too late");
        assert!(why.contains("did not answer"), "{why}");
    }

    #[tokio::test]
    async fn a_refusal_is_said() {
        let found = read(ResponseTemplate::new(403)).await;
        let why = found.expect_err("refused");
        assert!(why.contains("answered 403"), "{why}");
    }
}
