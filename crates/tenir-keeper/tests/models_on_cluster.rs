// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the keeper reads and writes of models on a cluster, against an API
//! server that answers as Kubernetes does: the calls, and what is made of the
//! answers.

use k8s_openapi::api::batch::v1::Job;
use serde_json::{Value, json};
use tempfile::TempDir;
use tenir_cluster::writer::Scope;
use tenir_cluster::{Reader, Writer};
use tenir_keeper::model::on_cluster::{Cluster, OnCluster, Server};
use tenir_record::Name;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const JOBS: &str = "/apis/batch/v1/namespaces/tenir-models-growth/jobs";
const CORE: &str = "/api/v1/namespaces/tenir-models-growth";
const SERVERS: &str =
    "/apis/serving.kserve.io/v1alpha2/namespaces/tenir-models-growth/llminferenceservices";
const FETCHES: &str = "tenir.dev/job=model-fetch";

fn growth() -> Name {
    Name::new("growth").unwrap()
}

async fn cluster() -> (MockServer, Cluster) {
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let config = json!({
        "apiVersion": "v1",
        "kind": "Config",
        "clusters": [{ "name": "fake", "cluster": { "server": server.uri() } }],
        "contexts": [{ "name": "fake", "context": { "cluster": "fake", "user": "keeper" } }],
        "users": [{ "name": "keeper", "user": { "token": "fake-keeper-token" } }],
        "current-context": "fake",
    });
    let file = dir.path().join("kubeconfig");
    std::fs::write(&file, config.to_string()).unwrap();
    let reader = Reader::from_kubeconfig(&file, None).await.unwrap();
    let writer = Writer::from_kubeconfig(&file, None, Scope::tenir());
    let writer = writer.await.unwrap();
    (server, Cluster { reader, writer })
}

fn list(kind: &str, items: &[Value]) -> ResponseTemplate {
    let version = if kind == "Job" { "batch/v1" } else { "v1" };
    ResponseTemplate::new(200).set_body_json(json!({
        "kind": format!("{kind}List"), "apiVersion": version, "metadata": {}, "items": items,
    }))
}

fn refused(code: u16, reason: &str) -> ResponseTemplate {
    ResponseTemplate::new(code).set_body_json(json!({
        "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure",
        "message": format!("it is {reason}"), "reason": reason, "code": code,
    }))
}

async fn gets(server: &MockServer, at: &str, answer: ResponseTemplate) {
    let asked = Mock::given(method("GET")).and(path(at));
    asked.respond_with(answer).mount(server).await;
}

/// The Jobs and the pods of fetches alone, by their label.
async fn fetches(server: &MockServer, jobs: ResponseTemplate, pods: ResponseTemplate) {
    for (at, answer) in [(JOBS.to_owned(), jobs), (format!("{CORE}/pods"), pods)] {
        Mock::given(method("GET"))
            .and(path(at))
            .and(query_param("labelSelector", FETCHES))
            .respond_with(answer)
            .mount(server)
            .await;
    }
}

fn job() -> Value {
    json!({ "metadata": { "name": "answers-fetch-9c925d64d727", "namespace": "tenir-models-growth" } })
}

fn pod(phase: &str) -> Value {
    json!({ "metadata": { "name": "answers-fetch-9c925d64d727-x" }, "status": { "phase": phase } })
}

/// While no pod runs, what tells why is read too: the claims and the events.
#[tokio::test]
async fn what_holds_a_fetch_is_read_only_while_no_pod_of_it_runs() {
    let (server, on) = cluster().await;
    fetches(
        &server,
        list("Job", &[job()]),
        list("Pod", &[pod("Pending")]),
    )
    .await;
    let claim = json!({ "metadata": { "name": "answers-checkpoints" } });
    gets(
        &server,
        &format!("{CORE}/persistentvolumeclaims"),
        list("PersistentVolumeClaim", &[claim]),
    )
    .await;
    let event = json!({ "metadata": { "name": "e" }, "involvedObject": { "kind": "Job" } });
    gets(&server, &format!("{CORE}/events"), list("Event", &[event])).await;
    let found = on.fetches(&growth()).await.unwrap();
    let there = &found.there;
    assert_eq!(
        (
            found.jobs.len(),
            there.pods.len(),
            there.claims.len(),
            there.events.len()
        ),
        (1, 1, 1, 1)
    );

    let (server, on) = cluster().await;
    fetches(
        &server,
        list("Job", &[job()]),
        list("Pod", &[pod("Running")]),
    )
    .await;
    let found = on.fetches(&growth()).await.unwrap();
    assert_eq!(found.there.pods.len(), 1);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

/// A list that did not come is an error, never an empty one. The claims and
/// the events only say why, so a fetch is known without them.
#[tokio::test]
async fn a_list_that_did_not_come_is_never_an_empty_one() {
    let (server, on) = cluster().await;
    fetches(&server, refused(403, "Forbidden"), list("Pod", &[])).await;
    assert!(on.fetches(&growth()).await.is_err());

    let (server, on) = cluster().await;
    fetches(&server, list("Job", &[]), refused(403, "Forbidden")).await;
    assert!(on.fetches(&growth()).await.is_err());

    let (server, on) = cluster().await;
    fetches(&server, list("Job", &[job()]), list("Pod", &[])).await;
    for kind in ["persistentvolumeclaims", "events"] {
        gets(
            &server,
            &format!("{CORE}/{kind}"),
            refused(403, "Forbidden"),
        )
        .await;
    }
    let found = on.fetches(&growth()).await.unwrap();
    assert_eq!(found.jobs.len(), 1);
}

#[tokio::test]
async fn a_node_that_is_gone_is_told_from_one_that_does_not_answer() {
    let (server, on) = cluster().await;
    for (name, status) in [("up", "True"), ("lost", "Unknown")] {
        let node = json!({
            "kind": "Node", "apiVersion": "v1", "metadata": { "name": name },
            "status": { "conditions": [
                { "type": "MemoryPressure", "status": "False" },
                { "type": "Ready", "status": status },
            ] },
        });
        let answer = ResponseTemplate::new(200).set_body_json(node);
        gets(&server, &format!("/api/v1/nodes/{name}"), answer).await;
    }
    gets(&server, "/api/v1/nodes/gone", refused(404, "NotFound")).await;
    gets(&server, "/api/v1/nodes/unsaid", refused(403, "Forbidden")).await;
    assert_eq!(on.node_answers("up").await, Ok(Some(true)));
    assert_eq!(on.node_answers("lost").await, Ok(Some(false)));
    assert_eq!(on.node_answers("gone").await, Ok(None));
    assert!(on.node_answers("unsaid").await.is_err());
}

#[tokio::test]
async fn a_server_is_ready_once_kserve_says_so() {
    let (server, on) = cluster().await;
    for (name, status) in [("ready", "True"), ("starting", "False")] {
        let found = json!({
            "kind": "LLMInferenceService", "apiVersion": "serving.kserve.io/v1alpha2",
            "metadata": { "name": name },
            "status": { "conditions": [{ "type": "Ready", "status": status }] },
        });
        let answer = ResponseTemplate::new(200).set_body_json(found);
        gets(&server, &format!("{SERVERS}/{name}"), answer).await;
    }
    gets(
        &server,
        &format!("{SERVERS}/to-come"),
        refused(404, "NotFound"),
    )
    .await;
    gets(
        &server,
        &format!("{SERVERS}/unsaid"),
        refused(403, "Forbidden"),
    )
    .await;
    let team = growth();
    assert_eq!(on.server(&team, "ready").await, Ok(Server::Ready));
    for name in ["starting", "to-come"] {
        assert_eq!(on.server(&team, name).await, Ok(Server::Starting(None)));
    }
    assert!(on.server(&team, "unsaid").await.is_err());
}

/// The end of the log, a new Job, and a Job that goes with its pods.
#[tokio::test]
async fn a_fetch_is_followed_started_and_deleted_in_the_team_s_namespace() {
    let (server, on) = cluster().await;
    let team = growth();
    Mock::given(method("GET"))
        .and(path(format!("{CORE}/pods/a/log")))
        .and(query_param("tailLines", "20"))
        .respond_with(ResponseTemplate::new(200).set_body_string("the last line\n"))
        .mount(&server)
        .await;
    assert_eq!(on.log(&team, "a").await, Ok("the last line\n".to_owned()));

    let made: Job = serde_json::from_value(job()).unwrap();
    let forbids = Mock::given(method("POST"))
        .and(path(JOBS))
        .respond_with(refused(403, "Forbidden"))
        .up_to_n_times(1);
    forbids.mount(&server).await;
    let why = on.start(&team, &made).await.unwrap_err();
    assert!(why.contains("Forbidden"), "{why}");
    Mock::given(method("POST"))
        .and(path(JOBS))
        .respond_with(ResponseTemplate::new(201).set_body_json(&made))
        .mount(&server)
        .await;
    assert_eq!(on.start(&team, &made).await, Ok(()));

    let gone = json!({ "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Success" });
    Mock::given(method("DELETE"))
        .and(path(format!("{JOBS}/answers-fetch-9c925d64d727")))
        .respond_with(ResponseTemplate::new(200).set_body_json(gone))
        .mount(&server)
        .await;
    let deleted = on.delete(&team, "answers-fetch-9c925d64d727").await;
    assert_eq!(deleted, Ok(()));
    let requests = server.received_requests().await.unwrap();
    let asked = requests.last().unwrap();
    let asked: Value = serde_json::from_slice(&asked.body).unwrap();
    assert_eq!(asked["propagationPolicy"], "Background");
}
