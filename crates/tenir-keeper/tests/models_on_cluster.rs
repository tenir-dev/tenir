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

    // A try that ended says nothing of the next one, which waits.
    let (server, on) = cluster().await;
    fetches(
        &server,
        list("Job", &[job()]),
        list("Pod", &[pod("Failed"), pod("Pending")]),
    )
    .await;
    let event = json!({ "metadata": { "name": "e" }, "involvedObject": { "kind": "Pod" } });
    gets(&server, &format!("{CORE}/events"), list("Event", &[event])).await;
    let found = on.fetches(&growth()).await.unwrap();
    assert_eq!(found.there.events.len(), 1);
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

/// The service, as KServe v0.21.0 reports it.
async fn service(server: &MockServer, name: &str, ready: &str) {
    let found = json!({
        "kind": "LLMInferenceService", "apiVersion": "serving.kserve.io/v1alpha2",
        "metadata": { "name": name },
        "status": { "conditions": [{ "type": "Ready", "status": ready }] },
    });
    let answer = ResponseTemplate::new(200).set_body_json(found);
    gets(server, &format!("{SERVERS}/{name}"), answer).await;
}

/// A pod of the server `name`, with KServe's labels, or of its router.
fn of_server(name: &str, router: bool, ready: &str) -> Value {
    let labels = if router {
        json!({ "app.kubernetes.io/name": format!("{name}-router") })
    } else {
        json!({
            "app.kubernetes.io/component": "llminferenceservice-workload",
            "app.kubernetes.io/name": name,
            "app.kubernetes.io/part-of": "llminferenceservice",
            "kserve.io/component": "workload",
        })
    };
    json!({
        "metadata": { "name": name, "labels": labels },
        "status": { "phase": "Running", "conditions": [
            { "type": "PodScheduled", "status": "True" },
            { "type": "Ready", "status": ready },
        ] },
    })
}

/// KServe calls a service with one copy ready before the copy has a pod. So
/// the pods say it: as many of the server's as the entry asks for, and one of
/// the router's.
#[tokio::test]
async fn a_server_is_ready_once_its_own_pods_are() {
    const NAME: &str = "qwen3-c285ef87";
    let (up, down) = (
        of_server(NAME, false, "True"),
        of_server(NAME, false, "False"),
    );
    let router = of_server(NAME, true, "True");
    let mut leaves = up.clone();
    leaves["metadata"]["deletionTimestamp"] = json!("2026-12-24T11:11:51Z");
    let (starts, is_ready) = (false, true);
    for (kserve, pods, copies, says) in [
        // As it was on a cluster: the router was up, and the server had no pod.
        ("True", vec![router.clone()], 1, starts),
        ("True", vec![router.clone(), down], 1, starts),
        ("True", vec![router.clone(), leaves], 1, starts),
        ("True", vec![up.clone()], 1, starts),
        ("True", vec![router.clone(), up.clone()], 2, starts),
        ("False", vec![router.clone(), up.clone()], 1, starts),
        ("True", vec![router.clone(), up.clone()], 1, is_ready),
        ("True", vec![router, up.clone(), up], 2, is_ready),
    ] {
        let (server, on) = cluster().await;
        service(&server, NAME, kserve).await;
        Mock::given(method("GET"))
            .and(path(format!("{CORE}/pods")))
            .and(query_param(
                "labelSelector",
                format!("app.kubernetes.io/name in ({NAME},{NAME}-router)"),
            ))
            .respond_with(list("Pod", &pods))
            .mount(&server)
            .await;
        let found = on.server(&growth(), NAME, copies).await.unwrap();
        match found {
            Server::Ready => assert!(says, "{kserve}, {copies}: {pods:?}"),
            Server::Starting(shown) => {
                assert!(!says, "{kserve}, {copies}: {pods:?}");
                assert_eq!(shown.there.pods.len(), pods.len());
            }
            Server::Refused(why) => panic!("{why}"),
        }
    }
}

/// A server that is not there yet starts. One that the cluster does not let
/// the keeper see, or says nothing of, is neither ready nor starting.
#[tokio::test]
async fn a_server_that_cannot_be_seen_is_not_one_that_starts() {
    let (server, on) = cluster().await;
    let team = growth();
    let at = |name: &str| format!("{SERVERS}/{name}");
    gets(&server, &at("to-come"), refused(404, "NotFound")).await;
    gets(&server, &at("unseen"), refused(403, "Forbidden")).await;
    gets(&server, &at("unsaid"), refused(500, "InternalError")).await;
    let pods = Mock::given(method("GET")).and(path(format!("{CORE}/pods")));
    let pods = pods.and(query_param(
        "labelSelector",
        "app.kubernetes.io/name in (to-come,to-come-router)",
    ));
    pods.respond_with(list("Pod", &[])).mount(&server).await;
    match on.server(&team, "to-come", 1).await {
        Ok(Server::Starting(shown)) => assert!(shown.is_gone(), "{shown:?}"),
        found => panic!("{found:?}"),
    }
    let found = on.server(&team, "unseen", 1).await;
    assert!(matches!(found, Ok(Server::Refused(_))), "{found:?}");
    assert!(on.server(&team, "unsaid", 1).await.is_err());
    // Its pods are read too.
    service(&server, "alone", "True").await;
    gets(&server, &format!("{CORE}/pods"), refused(403, "Forbidden")).await;
    let found = on.server(&team, "alone", 1).await;
    assert!(matches!(found, Ok(Server::Refused(_))), "{found:?}");
}

/// Why a server is not ready is read with it: the nodes only while a pod has
/// none, and the log of the run that ended and not of the one that began since.
#[tokio::test]
async fn what_a_server_waits_for_is_read_with_it() {
    const NAME: &str = "answers-c285ef87";
    let answers = async |pod: Value| {
        let (server, on) = cluster().await;
        service(&server, NAME, "False").await;
        gets(&server, &format!("{CORE}/pods"), list("Pod", &[pod])).await;
        for (kind, at) in [
            ("Event", format!("{CORE}/events")),
            ("Node", "/api/v1/nodes".to_owned()),
            (
                "PersistentVolumeClaim",
                format!("{CORE}/persistentvolumeclaims"),
            ),
        ] {
            let one = json!({ "metadata": { "name": "one" }, "involvedObject": {} });
            gets(&server, &at, list(kind, &[one])).await;
        }
        Mock::given(method("GET"))
            .and(path(format!("{CORE}/pods/{NAME}/log")))
            .and(query_param("container", "main"))
            .and(query_param("previous", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_string("KeyError: 'rope'\n"))
            .mount(&server)
            .await;
        match on.server(&growth(), NAME, 1).await {
            Ok(Server::Starting(shown)) => shown,
            found => panic!("{found:?}"),
        }
    };
    let mut waits = of_server(NAME, false, "False");
    waits["status"] = json!({ "phase": "Pending", "conditions": [{
        "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
        "message": "0/3 nodes are available: 3 Insufficient nvidia.com/gpu.",
    }] });
    let shown = answers(waits).await;
    assert_eq!(shown.kserve.as_ref().map(Vec::len), Some(1));
    assert_eq!(shown.there.events.len(), 1);
    assert_eq!(shown.there.claims.len(), 1);
    assert_eq!(shown.nodes.as_ref().map(Vec::len), Some(1));
    assert_eq!((&shown.log, &shown.door), (&None, &None));

    let mut ended = of_server(NAME, false, "False");
    ended["status"]["containerStatuses"] = json!([{
        "name": "main", "image": "x", "imageID": "", "ready": false, "started": false,
        "restartCount": 1, "state": { "running": { "startedAt": "2026-12-24T11:12:40Z" } },
        "lastState": { "terminated": { "exitCode": 1, "reason": "Error" } },
    }]);
    let shown = answers(ended).await;
    assert_eq!(shown.log.as_deref(), Some("KeyError: 'rope'\n"));
    assert_eq!(shown.nodes, None);
}

/// A server that is ready can be called only through the door in front of all
/// models.
#[tokio::test]
async fn a_server_behind_a_door_that_is_not_ready_is_not_ready_yet() {
    const NAME: &str = "answers-c285ef87";
    let pods = [
        of_server(NAME, false, "True"),
        of_server(NAME, true, "True"),
    ];
    for (door, is_ready) in [
        (Some(vec![of_server("door", false, "True")]), true),
        (Some(vec![of_server("door", false, "False")]), false),
        (Some(vec![]), false),
        // The door could not be read: what is known of the server stands.
        (None, true),
    ] {
        let (server, on) = cluster().await;
        service(&server, NAME, "True").await;
        gets(&server, &format!("{CORE}/pods"), list("Pod", &pods)).await;
        if let Some(door) = &door {
            let at = "/api/v1/namespaces/tenir-models/pods";
            gets(&server, at, list("Pod", door)).await;
        }
        let found = on.server(&growth(), NAME, 1).await.unwrap();
        assert_eq!(found == Server::Ready, is_ready, "{found:?}");
    }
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
