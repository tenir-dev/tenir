// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The collectors against API responses recorded from a kind cluster built by
//! AX's `make e2e-setup` (see `fixtures/record.py` and `_recorded` in the file).

use jiff::Timestamp;
use serde_json::{Value, json};
use tempfile::TempDir;
use tenir_cluster::Reader;
use tenir_cluster::collect::{Ask, Collector, Reading};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const RECORDED: &str = include_str!("fixtures/ax-e2e/responses.json");

fn recorded() -> serde_json::Map<String, Value> {
    match serde_json::from_str(RECORDED).expect("recorded responses") {
        Value::Object(map) => map,
        _ => panic!("responses.json is an object"),
    }
}

/// Serves every recorded response, except those for the paths in `refuse`, which answer 403.
async fn server(refuse: &[&str]) -> MockServer {
    server_with(refuse, recorded()).await
}

async fn server_with(refuse: &[&str], responses: serde_json::Map<String, Value>) -> MockServer {
    let server = MockServer::start().await;
    for (key, body) in responses {
        if key.starts_with('_') {
            continue;
        }
        let (at, query) = key.split_once('?').unwrap_or((key.as_str(), ""));
        let response = if refuse.contains(&at) {
            ResponseTemplate::new(403).set_body_json(json!({
                "kind": "Status", "apiVersion": "v1", "status": "Failure", "reason": "Forbidden", "code": 403,
                "message": "nodes is forbidden: User \"system:serviceaccount:tenir-system:preflight\" cannot list resource \"nodes\"",
            }))
        } else {
            ResponseTemplate::new(200).set_body_json(body)
        };
        let mut mock = Mock::given(method("GET")).and(path(at));
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (name, value) = pair.split_once('=').expect("name=value");
            mock = mock.and(query_param(name, value));
        }
        mock.respond_with(response).mount(&server).await;
    }
    server
}

async fn reader(server: &MockServer) -> (Reader, TempDir) {
    let dir = TempDir::new().expect("temp dir");
    let file = dir.path().join("kubeconfig");
    let config = json!({
        "apiVersion": "v1", "kind": "Config",
        "clusters": [{ "name": "recorded", "cluster": { "server": server.uri() } }],
        "contexts": [{ "name": "recorded", "context": { "cluster": "recorded", "user": "reader" } }],
        "users": [{ "name": "reader", "user": { "token": "fake-reader-token" } }],
        "current-context": "recorded",
    });
    std::fs::write(&file, serde_json::to_vec(&config).expect("kubeconfig")).expect("write");
    (
        Reader::from_kubeconfig(&file, None).await.expect("reader"),
        dir,
    )
}

fn at() -> Timestamp {
    "2026-11-17T00:00:00Z".parse().expect("timestamp")
}

#[tokio::test]
async fn collects_the_recorded_cluster() {
    let server = server(&[]).await;
    let (reader, _dir) = reader(&server).await;
    let collection = Collector::new(&reader)
        .with_clock(at)
        .collect(&Ask::default())
        .await;

    assert_eq!(
        collection.server.value().map(|s| s.git_version.as_str()),
        Some("v1.37.0")
    );
    assert_eq!(collection.server.source, "GET /version");
    assert_eq!(collection.server.at, at());

    let certificates: Vec<_> = collection
        .api_resources
        .iter()
        .filter_map(|fact| fact.value())
        .filter(|r| r.group == "certificates.k8s.io" && r.version == "v1beta1")
        .collect();
    assert_eq!(
        certificates[0].resources,
        ["clustertrustbundles", "podcertificaterequests"]
    );

    let nodes = collection.nodes.value().expect("nodes");
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].architecture, "arm64");
    assert_eq!(nodes[0].kernel, "7.0.12-linuxkit");
    assert!(
        nodes[0]
            .provider_id
            .as_deref()
            .is_some_and(|p| p.starts_with("kind://"))
    );
    assert!(nodes[0].schedulable);

    let requests = collection.pod_requests.value().expect("requests");
    assert!(requests.pods > 20, "{requests:?}");
    assert!(requests.cpu_millis > 1000, "{requests:?}");

    let classes = collection.storage_classes.value().expect("storage classes");
    assert!(classes.iter().any(|c| c.default), "{classes:?}");

    let crds = collection.crds.value().expect("CRDs");
    assert!(
        crds.iter().any(|name| name.ends_with(".ate.dev")),
        "{crds:?}"
    );

    let ate = collection
        .installed
        .iter()
        .find_map(|f| f.value().filter(|i| i.namespace == "ate-system"))
        .expect("ate-system");
    assert_eq!(ate.exists, Some(true));
    let api_server = ate
        .workloads
        .iter()
        .find(|w| w.name == "ate-api-server")
        .expect("ate-api-server");
    assert!(
        api_server
            .images
            .iter()
            .any(|i| i.version.as_deref() == Some("v1.0.0")),
        "{api_server:?}"
    );

    let argocd = collection
        .installed
        .iter()
        .find_map(|f| f.value().filter(|i| i.namespace == "argocd"))
        .expect("argocd");
    assert_eq!(argocd.exists, Some(false));
    assert!(argocd.workloads.is_empty());

    insta::assert_json_snapshot!("ax_e2e_collection", collection);
}

/// The nodes' labels and GPUs, what their system pods request and the
/// DaemonSets that run, with the nodes and the pods read once.
#[tokio::test]
async fn what_a_model_asks_of_the_nodes_is_kept_when_it_is_asked_for() {
    // The recording leaves out what only this reads.
    let mut responses = recorded();
    let node = &mut responses["/api/v1/nodes"]["items"][0];
    node["metadata"]["labels"]["pool"] = json!("gpu");
    node["status"]["allocatable"]["nvidia.com/gpu"] = json!("2");
    let pods = responses
        .iter_mut()
        .find_map(|(key, body)| key.starts_with("/api/v1/pods").then_some(body))
        .expect("pods");
    for pod in pods["items"].as_array_mut().expect("items") {
        pod["spec"]["nodeName"] = json!("ax-e2e-control-plane");
        if pod["metadata"]["name"] == "kindnet-zlvcb" {
            pod["metadata"]["ownerReferences"] = json!([{
                "apiVersion": "apps/v1", "kind": "DaemonSet", "name": "kindnet", "uid": "u",
            }]);
        }
    }
    let server = server_with(&[], responses).await;
    let (reader, _dir) = reader(&server).await;
    let ask = Ask {
        for_models: true,
        ..Ask::default()
    };
    let collection = Collector::new(&reader).collect(&ask).await;

    let nodes = collection.nodes.value().expect("nodes");
    let read = nodes[0].for_models.as_ref().expect("read for models");
    assert_eq!((read.gpus, read.labels["pool"].as_str()), (2, "gpu"));
    let every = collection.pod_requests.value().expect("the pods");
    let system = read.system.expect("the pods");
    assert!(system.cpu_millis > 0, "{system:?}");
    assert!(system.cpu_millis < every.cpu_millis, "{system:?}");
    let sets = collection.daemon_sets.expect("the DaemonSets");
    assert_eq!(sets.len(), 1, "{sets:?}");
    assert_eq!(sets[0].name, "kindnet");

    let asked = server.received_requests().await.expect("requests");
    for list in ["/api/v1/nodes", "/api/v1/pods"] {
        let times = asked.iter().filter(|r| r.url.path() == list).count();
        assert_eq!(times, 1, "{list}");
    }
}

#[tokio::test]
async fn reads_pod_security_labels() {
    let mut responses = recorded();
    let namespaces = responses.get_mut("/api/v1/namespaces").expect("namespaces");
    for item in namespaces["items"].as_array_mut().expect("items") {
        if item["metadata"]["name"] == "ate-system" {
            item["metadata"]["labels"] = json!({
                "pod-security.kubernetes.io/enforce": "privileged",
                "pod-security.kubernetes.io/enforce-version": "latest",
                "kubernetes.io/metadata.name": "ate-system",
            });
        }
    }
    let server = server_with(&[], responses).await;
    let (reader, _dir) = reader(&server).await;
    let collection = Collector::new(&reader)
        .with_clock(at)
        .collect(&Ask::default())
        .await;

    let ate = collection
        .namespaces
        .value()
        .and_then(|all| all.iter().find(|n| n.name == "ate-system"))
        .expect("ate-system");
    let labels: Vec<_> = ate
        .pod_security
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    assert_eq!(labels, ["enforce=privileged", "enforce-version=latest"]);
}

#[tokio::test]
async fn a_refused_read_is_a_fact_too() {
    let server = server(&["/api/v1/nodes"]).await;
    let (reader, _dir) = reader(&server).await;
    let collection = Collector::new(&reader)
        .with_clock(at)
        .collect(&Ask::default())
        .await;

    match &collection.nodes.reading {
        Reading::Unread(reason) => assert!(
            reason.starts_with("403 Forbidden: nodes is forbidden"),
            "{reason}"
        ),
        Reading::Value(nodes) => panic!("read {nodes:?} through a refusal"),
    }
    assert_eq!(collection.nodes.source, "GET /api/v1/nodes");
    assert!(
        collection.server.value().is_some(),
        "the other facts are still read"
    );
}
