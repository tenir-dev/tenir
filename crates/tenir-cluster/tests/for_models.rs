// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a cluster has of what models run on, read from a fake API server:
//! the calls, and what is made of the answers. What is judged of them has its
//! tests beside the code.

use serde_json::{Value, json};
use tempfile::TempDir;
use tenir_cluster::Reader;
use tenir_cluster::for_models::{Asked, Seen, Served, There, read};
use tenir_cluster::gitops::AppRef;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn reader(server: &MockServer) -> (Reader, TempDir) {
    let dir = TempDir::new().expect("temp dir");
    let config = json!({
        "apiVersion": "v1",
        "kind": "Config",
        "clusters": [{ "name": "fake", "cluster": { "server": server.uri() } }],
        "contexts": [{ "name": "fake", "context": { "cluster": "fake", "user": "reader" } }],
        "users": [{ "name": "reader", "user": { "token": "fake-reader-token" } }],
        "current-context": "fake",
    });
    let file = dir.path().join("kubeconfig");
    std::fs::write(&file, serde_json::to_vec(&config).expect("kubeconfig")).expect("written");
    let reader = Reader::from_kubeconfig(&file, None).await.expect("reader");
    (reader, dir)
}

async fn serve(server: &MockServer, at: &str, body: Value) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

/// Answers for one object's name in the namespace `research`, and only to a
/// request that asks for no body.
async fn serve_names(server: &MockServer, at: &str, name: &str) {
    Mock::given(method("GET"))
        .and(path(at))
        .and(header(
            "accept",
            "application/json;as=PartialObjectMetadataList;g=meta.k8s.io;v=v1",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "kind": "PartialObjectMetadataList",
            "apiVersion": "meta.k8s.io/v1",
            "metadata": {},
            "items": [{ "metadata": { "name": name, "namespace": "research" } }],
        })))
        .mount(server)
        .await;
}

fn list(kind: &str, version: &str, items: Vec<Value>) -> Value {
    json!({ "kind": format!("{kind}List"), "apiVersion": version, "metadata": {}, "items": items })
}

const CRDS: &str = "/apis/apiextensions.k8s.io/v1/customresourcedefinitions";
const WEBHOOKS: &str = "/apis/admissionregistration.k8s.io/v1";
const CLASSES: &str = "/apis/storage.k8s.io/v1/storageclasses";

/// What every cluster answers, with these items in each list.
async fn cluster(
    kinds: &[&str],
    groups: &[(&str, &str)],
    webhooks: Vec<Value>,
    classes: Vec<Value>,
) -> MockServer {
    let server = MockServer::start().await;
    // The keeper reads the versions of a router's kinds, one by one.
    for name in kinds {
        let version = if *name == "inferenceobjectives.llm-d.ai" {
            "v1alpha2"
        } else {
            "v1"
        };
        serve(
            &server,
            &format!("{CRDS}/{name}"),
            json!({
                "apiVersion": "apiextensions.k8s.io/v1",
                "kind": "CustomResourceDefinition",
                "metadata": { "name": name },
                "spec": {
                    "group": "example.com",
                    "names": { "kind": "Example", "plural": "examples" },
                    "scope": "Namespaced",
                    "versions": [{ "name": version, "served": true, "storage": true }],
                },
            }),
        )
        .await;
    }
    let crds = kinds
        .iter()
        .map(|name| json!({ "metadata": { "name": name } }))
        .collect();
    serve(
        &server,
        CRDS,
        json!({
            "kind": "PartialObjectMetadataList",
            "apiVersion": "meta.k8s.io/v1",
            "metadata": {},
            "items": Value::Array(crds),
        }),
    )
    .await;
    let groups: Vec<Value> = groups
        .iter()
        .map(|(name, version)| {
            let version =
                json!({ "groupVersion": format!("{name}/{version}"), "version": version });
            json!({ "name": name, "versions": [version], "preferredVersion": version })
        })
        .collect();
    serve(
        &server,
        "/apis",
        json!({ "kind": "APIGroupList", "apiVersion": "v1", "groups": groups }),
    )
    .await;
    let admission = "admissionregistration.k8s.io/v1";
    serve(
        &server,
        &format!("{WEBHOOKS}/validatingwebhookconfigurations"),
        list("ValidatingWebhookConfiguration", admission, webhooks),
    )
    .await;
    serve(
        &server,
        &format!("{WEBHOOKS}/mutatingwebhookconfigurations"),
        list("MutatingWebhookConfiguration", admission, Vec::new()),
    )
    .await;
    serve(
        &server,
        CLASSES,
        list("StorageClass", "storage.k8s.io/v1", classes),
    )
    .await;
    server
}

fn asked() -> Asked {
    Asked {
        kserve: "v0.21.0".into(),
        applications: ["tenir-serving", "tenir-models"]
            .map(|name| AppRef {
                namespace: "argocd".into(),
                name: name.into(),
            })
            .to_vec(),
    }
}

#[tokio::test]
async fn an_empty_cluster_has_nothing_of_it() {
    let server = cluster(&[], &[], Vec::new(), Vec::new()).await;
    let (reader, _dir) = reader(&server).await;
    assert_eq!(
        read(&reader, &asked()).await,
        Ok(Seen {
            cert_manager: There::Nothing,
            kserve: There::Nothing,
            keda: There::Nothing,
            router_kinds: Vec::new(),
            default_storage_class: None,
            no_application: vec!["tenir-serving".into(), "tenir-models".into()],
            unpinned: Vec::new(),
            namespaces: Vec::new(),
            served: Served::Read(Vec::new()),
            scaled: Served::default(),
        })
    );
}

fn webhook(name: &str, namespace: &str) -> Value {
    json!({
        "metadata": { "name": name },
        "webhooks": [{
            "name": name,
            "admissionReviewVersions": ["v1"],
            "sideEffects": "None",
            "clientConfig": { "service": { "name": "webhook", "namespace": namespace } },
        }],
    })
}

fn deployment(name: &str, namespace: &str, image: &str) -> Value {
    json!({
        "metadata": { "name": name, "namespace": namespace },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": { "app": name } },
            "template": {
                "metadata": { "labels": { "app": name } },
                "spec": { "containers": [{ "name": name, "image": image }] },
            },
        },
        "status": { "replicas": 1, "readyReplicas": 1 },
    })
}

async fn fail(server: &MockServer, at: &str, code: u16) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(ResponseTemplate::new(code).set_body_json(json!({
            "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure",
            "reason": "Refused", "code": code, "message": format!("{at} is not given"),
        })))
        .mount(server)
        .await;
}

const SCORERS: &str = "/apis/serving.kserve.io/v1beta1/inferenceservices";
const PRESET: &str = "/apis/serving.kserve.io/v1alpha2/namespaces/serving/llminferenceserviceconfigs/kserve-config-llm-template";
const SETTINGS: &str = "/api/v1/namespaces/serving/configmaps/inferenceservice-config";

/// A cluster with someone else's cert-manager and KServe, and what it
/// answers instead for the KServe's preset and for its settings, if
/// anything.
async fn with_theirs(preset: Option<u16>, settings: Option<u16>) -> MockServer {
    let server = cluster(
        &[
            "certificates.cert-manager.io",
            "issuers.cert-manager.io",
            "inferenceobjectives.llm-d.ai",
            "inferencepools.inference.networking.k8s.io",
            "inferenceservices.serving.kserve.io",
            "llminferenceserviceconfigs.serving.kserve.io",
            "llminferenceservices.serving.kserve.io",
        ],
        &[
            ("cert-manager.io", "v1"),
            ("inference.networking.k8s.io", "v1"),
            ("llm-d.ai", "v1alpha2"),
            ("serving.kserve.io", "v1alpha2"),
        ],
        vec![
            webhook("webhook.cert-manager.io", "certs"),
            webhook(
                "llminferenceservice.kserve-webhook-server.validator",
                "serving",
            ),
        ],
        vec![
            json!({ "metadata": { "name": "slow" }, "provisioner": "example.com/disk" }),
            json!({
                "metadata": {
                    "name": "fast",
                    "annotations": { "storageclass.kubernetes.io/is-default-class": "true" },
                },
                "provisioner": "example.com/disk",
            }),
        ],
    )
    .await;
    let apps = |namespace: &str| format!("/apis/apps/v1/namespaces/{namespace}/deployments");
    serve(
        &server,
        &apps("certs"),
        list(
            "Deployment",
            "apps/v1",
            ["controller", "webhook", "cainjector"]
                .map(|part| {
                    let (name, image) = if part == "controller" {
                        ("cert-manager".to_owned(), "cert-manager-controller")
                    } else {
                        (format!("cert-manager-{part}"), part)
                    };
                    let image = if part == "controller" {
                        format!("quay.io/jetstack/{image}:v1.16.2")
                    } else {
                        format!("quay.io/jetstack/cert-manager-{image}:v1.16.2")
                    };
                    deployment(&name, "certs", &image)
                })
                .to_vec(),
        ),
    )
    .await;
    serve(
        &server,
        &apps("serving"),
        list(
            "Deployment",
            "apps/v1",
            vec![deployment(
                "llmisvc-controller-manager",
                "serving",
                "docker.io/kserve/llmisvc-controller:v0.21.0",
            )],
        ),
    )
    .await;
    let kserve = "/apis/serving.kserve.io/v1alpha2";
    for (at, refused, there) in [
        (
            PRESET,
            preset,
            json!({
                "apiVersion": "serving.kserve.io/v1alpha2",
                "kind": "LLMInferenceServiceConfig",
                "metadata": { "name": "kserve-config-llm-template", "namespace": "serving" },
            }),
        ),
        (
            SETTINGS,
            settings,
            json!({
                "apiVersion": "v1",
                "kind": "ConfigMap",
                "metadata": { "name": "inferenceservice-config", "namespace": "serving" },
                "data": { "ingress": "{}" },
            }),
        ),
    ] {
        match refused {
            Some(code) => fail(&server, at, code).await,
            None => serve(&server, at, there).await,
        }
    }
    for (at, name) in [
        (format!("{kserve}/llminferenceservices"), "chat"),
        (SCORERS.to_owned(), "scorer"),
    ] {
        serve_names(&server, &at, name).await;
    }
    serve(
        &server,
        "/apis/argoproj.io/v1alpha1/namespaces/argocd/applications/tenir-models",
        json!({
            "apiVersion": "argoproj.io/v1alpha1",
            "kind": "Application",
            "metadata": { "name": "tenir-models", "namespace": "argocd" },
        }),
    )
    .await;
    // Someone made the one, and Tenir's record brought the other.
    for (name, by) in [
        ("kserve", json!({})),
        (
            "tenir-prometheus",
            json!({ "argocd.argoproj.io/tracking-id": "tenir-serving:/Namespace:tenir-prometheus/tenir-prometheus" }),
        ),
    ] {
        serve(
            &server,
            &format!("/api/v1/namespaces/{name}"),
            json!({
                "apiVersion": "v1",
                "kind": "Namespace",
                "metadata": { "name": name, "annotations": by },
            }),
        )
        .await;
    }

    server
}

/// A KEDA is found by who answers for the external metrics, and by its
/// Deployment's name or label in any namespace: no other Deployment of the
/// cluster is read for it. What it scales is read by name.
#[tokio::test]
async fn someone_else_s_keda_is_found_with_what_it_scales() {
    let server = cluster(
        &["scaledjobs.keda.sh", "scaledobjects.keda.sh"],
        &[("keda.sh", "v1alpha1")],
        Vec::new(),
        Vec::new(),
    )
    .await;
    let operator = deployment("keda-operator", "scaling", "ghcr.io/kedacore/keda:2.17.2");
    let answers = deployment(
        "keda-metrics-apiserver",
        "scaling",
        "ghcr.io/kedacore/keda-metrics-apiserver:2.17.2",
    );
    for (key, value) in [
        ("fieldSelector", "metadata.name=keda-operator"),
        ("labelSelector", "app.kubernetes.io/name=keda-operator"),
    ] {
        Mock::given(method("GET"))
            .and(path("/apis/apps/v1/deployments"))
            .and(query_param(key, value))
            .respond_with(ResponseTemplate::new(200).set_body_json(list(
                "Deployment",
                "apps/v1",
                vec![operator.clone()],
            )))
            .expect(1)
            .mount(&server)
            .await;
    }
    serve(
        &server,
        "/apis/apps/v1/namespaces/scaling/deployments",
        list("Deployment", "apps/v1", vec![operator, answers]),
    )
    .await;
    serve(
        &server,
        "/api/v1/namespaces/scaling/services/keda-metrics-apiserver",
        json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": { "name": "keda-metrics-apiserver", "namespace": "scaling" },
            "spec": { "selector": { "app": "keda-metrics-apiserver" } },
        }),
    )
    .await;
    serve(
        &server,
        "/apis/apiregistration.k8s.io/v1/apiservices/v1beta1.external.metrics.k8s.io",
        json!({
            "apiVersion": "apiregistration.k8s.io/v1",
            "kind": "APIService",
            "metadata": { "name": "v1beta1.external.metrics.k8s.io" },
            "spec": { "service": { "name": "keda-metrics-apiserver", "namespace": "scaling" } },
        }),
    )
    .await;
    serve_names(&server, "/apis/keda.sh/v1alpha1/scaledobjects", "queue").await;
    let (reader, _dir) = reader(&server).await;
    let seen = read(&reader, &asked()).await.expect("read");
    assert_eq!(
        seen.keda,
        There::Usable {
            version: "2.17.2".into(),
            namespace: "scaling".into(),
        }
    );
    assert_eq!(seen.scaled, Served::Read(vec!["research/queue".into()]));
}

/// Before it says that ops may remove a KServe, Tenir reads what that KServe
/// serves, of both kinds, by name alone: a spec may hold a secret.
#[tokio::test]
async fn what_a_kserve_serves_is_read_by_name_and_never_its_spec() {
    let server = with_theirs(None, None).await;
    let (reader, _dir) = reader(&server).await;
    let later = Asked {
        kserve: "v0.22.0".into(),
        ..asked()
    };
    let seen = read(&reader, &later).await.expect("read");
    let There::Unusable(why) = &seen.kserve else {
        panic!("{seen:?}");
    };
    assert!(
        why.ends_with(", which takes away what it serves: research/chat, research/scorer"),
        "{why}"
    );
    assert_eq!(seen.served, Served::Read(vec!["research/chat".into()]));
}

#[tokio::test]
async fn someone_else_s_cert_manager_and_kserve_are_found_where_their_webhooks_run() {
    let server = with_theirs(None, None).await;
    let (reader, _dir) = reader(&server).await;
    assert_eq!(
        read(&reader, &asked()).await,
        Ok(Seen {
            cert_manager: There::Usable {
                version: "v1.16.2".into(),
                namespace: "certs".into(),
            },
            kserve: There::Usable {
                version: "v0.21.0".into(),
                namespace: "serving".into(),
            },
            keda: There::Nothing,
            router_kinds: vec![
                "inferenceobjectives.llm-d.ai".into(),
                "inferencepools.inference.networking.k8s.io".into(),
            ],
            default_storage_class: Some("fast".into()),
            no_application: vec!["tenir-serving".into()],
            unpinned: Vec::new(),
            namespaces: vec!["kserve".into()],
            served: Served::Read(vec!["research/chat".into()]),
            scaled: Served::default(),
        })
    );
    // It only reads.
    for request in server.received_requests().await.expect("the requests") {
        assert_eq!(request.method.as_str(), "GET", "{}", request.url);
    }
}

/// The keeper may not read the preset before its platform serves models. What
/// else it cannot read of a KServe's settings, it never passes over.
#[tokio::test]
async fn only_a_preset_that_is_forbidden_is_passed_over() {
    for (preset, settings, fails) in [
        (None, None, false),
        (Some(403), None, false),
        (Some(500), None, true),
        (None, Some(403), true),
        (None, Some(500), true),
    ] {
        let server = with_theirs(preset, settings).await;
        let (reader, _dir) = reader(&server).await;
        match read(&reader, &asked()).await {
            Ok(seen) => {
                assert!(!fails, "{preset:?} {settings:?}");
                assert!(matches!(seen.kserve, There::Usable { .. }), "{seen:?}");
            }
            Err(why) => {
                assert!(fails, "{preset:?} {settings:?}: {why}");
                assert!(why.starts_with("KServe's settings: "), "{why}");
            }
        }
    }
}

/// What cannot be read is never taken for what is not there.
#[tokio::test]
async fn a_list_that_is_refused_is_an_error_that_names_it() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(CRDS))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure",
            "reason": "Forbidden", "code": 403, "message": "customresourcedefinitions is forbidden",
        })))
        .mount(&server)
        .await;
    let (reader, _dir) = reader(&server).await;
    let why = read(&reader, &asked()).await.expect_err("an error");
    assert!(why.starts_with("its kinds: "), "{why}");
    assert!(why.contains("forbidden"), "{why}");
}
