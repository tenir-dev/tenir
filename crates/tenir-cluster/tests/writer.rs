// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use k8s_openapi::api::batch::v1::Job;
use kube::config::{KubeConfigOptions, Kubeconfig};
use serde_json::json;
use tenir_cluster::jobs::JobState;
use tenir_cluster::lease::{LeaseConfig, Taken};
use tenir_cluster::{Error, Scope, Writer};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const JOBS: &str = "/apis/batch/v1/namespaces/tenir-system/jobs";
const LEASES: &str = "/apis/coordination.k8s.io/v1/namespaces/tenir-system/leases";

async fn writer(server: &MockServer) -> Writer {
    let kubeconfig: Kubeconfig = serde_json::from_value(json!({
        "apiVersion": "v1", "kind": "Config",
        "clusters": [{ "name": "fake", "cluster": { "server": server.uri() } }],
        "contexts": [{ "name": "fake", "context": { "cluster": "fake", "user": "keeper" } }],
        "users": [{ "name": "keeper", "user": { "token": "fake-keeper-token" } }],
        "current-context": "fake",
    }))
    .unwrap();
    let config = kube::Config::from_custom_kubeconfig(kubeconfig, &KubeConfigOptions::default())
        .await
        .unwrap();
    tenir_cluster::tls();
    Writer::from_client(kube::Client::try_from(config).unwrap(), Scope::tenir())
}

fn job(name: &str) -> Job {
    serde_json::from_value(json!({
        "apiVersion": "batch/v1", "kind": "Job",
        "metadata": { "name": name },
        "spec": { "template": { "spec": { "restartPolicy": "Never",
            "containers": [{ "name": "run", "image": "example.test/run@sha256:0" }] } } },
    }))
    .unwrap()
}

fn lease(holder: &str, renewed: &str) -> serde_json::Value {
    json!({
        "apiVersion": "coordination.k8s.io/v1", "kind": "Lease",
        "metadata": { "name": "tenir-keeper", "namespace": "tenir-system", "resourceVersion": "7" },
        "spec": { "holderIdentity": holder, "leaseDurationSeconds": 30,
            "acquireTime": renewed, "renewTime": renewed, "leaseTransitions": 2 },
    })
}

fn config() -> LeaseConfig {
    LeaseConfig {
        namespace: "tenir-system".into(),
        name: "tenir-keeper".into(),
        holder: "keeper-b".into(),
        duration: Duration::from_secs(30),
    }
}

/// 2026-11-17T12:00:00Z
fn noon() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_794_916_800)
}

#[tokio::test]
async fn nothing_is_written_outside_tenir_s_namespaces() {
    let server = MockServer::start().await;
    let writer = writer(&server).await;
    let error = writer.start_job("ax-system", &job("x")).await.unwrap_err();
    assert!(
        matches!(error, Error::OutOfScope(ref ns) if ns == "ax-system"),
        "{error}"
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn starts_a_job_and_reads_its_result() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(JOBS))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "apiVersion": "batch/v1", "kind": "Job", "metadata": { "name": "run-1" },
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{JOBS}/run-1")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "apiVersion": "batch/v1", "kind": "Job",
            "metadata": { "name": "run-1", "annotations": { "tenir.dev/result": "{\"exitCode\":0}" } },
            "status": { "succeeded": 1 },
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{JOBS}/run-2")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "apiVersion": "batch/v1", "kind": "Job", "metadata": { "name": "run-2" },
            "status": { "failed": 1, "conditions": [{ "type": "Failed", "status": "True",
                "reason": "BackoffLimitExceeded", "message": "Job has reached the specified backoff limit" }] },
        })))
        .mount(&server)
        .await;
    let writer = writer(&server).await;
    assert_eq!(
        writer
            .start_job("tenir-system", &job("run-1"))
            .await
            .unwrap(),
        "run-1"
    );
    let done = writer
        .job_result("tenir-system", "run-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.state, JobState::Succeeded);
    assert_eq!(done.result, Some(json!({ "exitCode": 0 })));
    let failed = writer
        .job_result("tenir-system", "run-2")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        failed.state,
        JobState::Failed {
            reason: "BackoffLimitExceeded".into(),
            message: "Job has reached the specified backoff limit".into()
        }
    );
}

#[tokio::test]
async fn takes_a_free_lease() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("{LEASES}/tenir-keeper")))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "kind": "Status", "apiVersion": "v1", "status": "Failure", "reason": "NotFound", "code": 404,
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(LEASES))
        .and(body_partial_json(
            json!({ "spec": { "holderIdentity": "keeper-b", "leaseDurationSeconds": 30 } }),
        ))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(lease("keeper-b", "2026-11-17T12:00:00Z")),
        )
        .expect(1)
        .mount(&server)
        .await;
    let writer = writer(&server).await;
    assert_eq!(
        writer.take_lease(&config(), noon()).await.unwrap(),
        Taken::Held
    );
}

#[tokio::test]
async fn leaves_a_lease_another_keeper_renews() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("{LEASES}/tenir-keeper")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(lease("keeper-a", "2026-11-17T11:59:50Z")),
        )
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let writer = writer(&server).await;
    assert_eq!(
        writer.take_lease(&config(), noon()).await.unwrap(),
        Taken::ByOther {
            holder: "keeper-a".into()
        }
    );
}

#[tokio::test]
async fn takes_over_a_stale_lease_unless_it_loses_the_race() {
    for (status, expected) in [
        (200, Taken::Held),
        (
            409,
            Taken::ByOther {
                holder: "keeper-a".into(),
            },
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("{LEASES}/tenir-keeper")))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(lease("keeper-a", "2026-11-17T11:58:00Z")),
            )
            .mount(&server)
            .await;
        let answer = if status == 200 {
            ResponseTemplate::new(200).set_body_json(lease("keeper-b", "2026-11-17T12:00:00Z"))
        } else {
            ResponseTemplate::new(409).set_body_json(json!({
                "kind": "Status", "apiVersion": "v1", "status": "Failure", "reason": "Conflict", "code": 409,
            }))
        };
        Mock::given(method("PUT"))
            .and(path(format!("{LEASES}/tenir-keeper")))
            .and(body_partial_json(json!({
                "metadata": { "resourceVersion": "7" },
                "spec": { "holderIdentity": "keeper-b", "leaseTransitions": 3 },
            })))
            .respond_with(answer)
            .expect(1)
            .mount(&server)
            .await;
        let writer = writer(&server).await;
        assert_eq!(
            writer.take_lease(&config(), noon()).await.unwrap(),
            expected
        );
    }
}

/// A judged take compares no clock: another holder's lease is fresh or
/// stale as the caller says, whatever its renewal time, and the caller is
/// shown what changes with every write. A lease renewed, by its holder's
/// clock, an hour ago is held while the caller says fresh; one renewed an
/// hour from now is taken when the caller says stale.
#[tokio::test]
async fn a_judged_take_goes_by_the_caller_s_word_not_the_clocks() {
    for (renewed, fresh, expected) in [
        (
            "2026-11-17T11:00:00Z",
            true,
            Taken::ByOther {
                holder: "keeper-a".into(),
            },
        ),
        ("2026-11-17T13:00:00Z", false, Taken::Held),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("{LEASES}/tenir-keeper")))
            .respond_with(ResponseTemplate::new(200).set_body_json(lease("keeper-a", renewed)))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path(format!("{LEASES}/tenir-keeper")))
            .and(body_partial_json(json!({
                "metadata": { "resourceVersion": "7" },
                "spec": { "holderIdentity": "keeper-b", "leaseTransitions": 3 },
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(lease("keeper-b", "2026-11-17T12:00:00Z")),
            )
            .expect(u64::from(!fresh))
            .mount(&server)
            .await;
        let writer = writer(&server).await;
        let mut seen = None;
        let taken = writer
            .take_lease_judged(&config(), noon(), |s| {
                seen = Some(s.clone());
                fresh
            })
            .await
            .unwrap();
        assert_eq!(taken, expected, "renewed {renewed}");
        assert_eq!(
            seen,
            Some(tenir_cluster::lease::Seen {
                holder: "keeper-a".into(),
                version: "7".into(),
                duration: Duration::from_secs(30),
            })
        );
    }
}

/// On a real cluster, with `TENIR_TEST_KUBECONFIG` naming its kubeconfig and
/// the namespace `tenir-system` in it: a Job runs to its result, and a lease
/// is held, refused to a second keeper and given back.
#[ignore = "live: suite/live.sh runs it against the suite's cluster"]
#[tokio::test]
async fn on_a_cluster() {
    let Some(kubeconfig) = std::env::var_os("TENIR_TEST_KUBECONFIG") else {
        panic!("TENIR_TEST_KUBECONFIG is not set: suite/live.sh sets it");
    };
    let writer = Writer::from_kubeconfig(std::path::Path::new(&kubeconfig), None, Scope::tenir())
        .await
        .unwrap();
    let mut template = job("");
    template.metadata.name = None;
    template.metadata.generate_name = Some("tenir-test-".into());
    let spec = template.spec.as_mut().unwrap();
    spec.ttl_seconds_after_finished = Some(300);
    // Tenir's namespace enforces the restricted Pod Security level.
    let pod = spec.template.spec.as_mut().unwrap();
    pod.security_context = Some(
        serde_json::from_value(json!({
            "runAsNonRoot": true, "runAsUser": 10001,
            "seccompProfile": { "type": "RuntimeDefault" },
        }))
        .unwrap(),
    );
    let container = &mut pod.containers[0];
    container.image = Some("busybox:1.37".into());
    container.command = Some(vec!["sh".into(), "-c".into(), "echo ok".into()]);
    container.security_context = Some(
        serde_json::from_value(json!({
            "allowPrivilegeEscalation": false, "capabilities": { "drop": ["ALL"] },
        }))
        .unwrap(),
    );
    let name = writer.start_job("tenir-system", &template).await.unwrap();
    let mut state = JobState::Running;
    for _ in 0..60 {
        state = writer
            .job_result("tenir-system", &name)
            .await
            .unwrap()
            .unwrap()
            .state;
        if state != JobState::Running {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    assert_eq!(state, JobState::Succeeded, "{name}");
    writer.delete_job("tenir-system", &name).await.unwrap();

    let a = LeaseConfig {
        holder: "keeper-a".into(),
        name: "tenir-test-lease".into(),
        ..config()
    };
    let b = LeaseConfig {
        holder: "keeper-b".into(),
        ..a.clone()
    };
    assert_eq!(
        writer.take_lease(&a, SystemTime::now()).await.unwrap(),
        Taken::Held
    );
    assert_eq!(
        writer.take_lease(&a, SystemTime::now()).await.unwrap(),
        Taken::Held,
        "renewed"
    );
    assert_eq!(
        writer.take_lease(&b, SystemTime::now()).await.unwrap(),
        Taken::ByOther {
            holder: "keeper-a".into()
        }
    );
    writer.release_lease(&a).await.unwrap();
    assert_eq!(
        writer.take_lease(&b, SystemTime::now()).await.unwrap(),
        Taken::Held,
        "after release"
    );
    writer.release_lease(&b).await.unwrap();
}

/// S35 e: a hand-back that meets a renewal of the same holder (its PUT
/// commits between the hand-back's GET and its PUT, so the hand-back gets a
/// 409) reads again and tries once more. A second conflict is an error, never
/// "done". The keeper's own `release_lease` takes a conflict as done, as it
/// always did.
#[tokio::test]
async fn a_hand_back_that_meets_a_renewal_reads_again_and_tries_once_more() {
    let conflict = || {
        ResponseTemplate::new(409).set_body_json(json!({
            "kind": "Status", "apiVersion": "v1", "status": "Failure", "reason": "Conflict", "code": 409,
        }))
    };
    for conflicts in [1u64, 2] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("{LEASES}/tenir-keeper")))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(lease("keeper-b", "2026-11-17T12:00:00Z")),
            )
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path(format!("{LEASES}/tenir-keeper")))
            .respond_with(conflict())
            .up_to_n_times(conflicts)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path(format!("{LEASES}/tenir-keeper")))
            .and(body_partial_json(
                json!({ "spec": { "leaseTransitions": 2 } }),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(lease("", "2026-11-17T12:00:00Z")),
            )
            .with_priority(2)
            .mount(&server)
            .await;
        let writer = writer(&server).await;
        let handed = writer.hand_back_lease(&config()).await;
        let puts = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method == wiremock::http::Method::PUT)
            .count();
        assert_eq!(puts, 2, "{conflicts} conflicts: two tries, no more");
        if conflicts == 1 {
            handed.unwrap();
        } else {
            let refused = handed.unwrap_err();
            assert!(
                matches!(&refused, Error::Kube(kube::Error::Api(s)) if s.code == 409),
                "{refused:?}"
            );
        }
    }
    // The keeper's release: one try, and a conflict is taken as done.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("{LEASES}/tenir-keeper")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(lease("keeper-b", "2026-11-17T12:00:00Z")),
        )
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(format!("{LEASES}/tenir-keeper")))
        .respond_with(conflict())
        .expect(1)
        .mount(&server)
        .await;
    writer(&server)
        .await
        .release_lease(&config())
        .await
        .unwrap();
}

/// A hand-back of a lease that another holder took meanwhile writes
/// nothing, and is done.
#[tokio::test]
async fn a_hand_back_of_a_lease_another_holds_writes_nothing() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("{LEASES}/tenir-keeper")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(lease("keeper-a", "2026-11-17T12:00:00Z")),
        )
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    writer(&server)
        .await
        .hand_back_lease(&config())
        .await
        .unwrap();
}
