// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The wrap as a Job, on a cluster: `TENIR_TEST_KUBECONFIG` and
//! `TENIR_TEST_CONTEXT` name it, `TENIR_TEST_TENIR_IMAGE` names a Tenir image
//! with `tenir wrap`, and `TENIR_TEST_WRAP_IMAGE`, `TENIR_TEST_WRAP_RUNNER`
//! and `TENIR_TEST_WRAP_TO` name the owner's image, the runner layer's
//! artifact and the charter's registry path, as this machine reaches them.
//! `TENIR_TEST_WRAP_ENDPOINT`, such as `localhost:5001=http://kind-registry:5000`,
//! says where pods reach the registry when not at its name.
//!
//! The test wraps the image here first, then has the Job wrap it again in
//! the cluster: the same inputs give the same digest, and the Job finds
//! every blob already there.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use k8s_openapi::ByteString;
use k8s_openapi::api::core::v1::{Node, Pod, Secret};
use kube::api::{Api, DeleteParams, ListParams, LogParams, PostParams};
use kube::config::{KubeConfigOptions, Kubeconfig};
use tenir_cluster::jobs::JobState;
use tenir_cluster::writer::{Scope, Writer};
use tenir_keeper::wrap::{WrapJob, job, result};
use tenir_oci::registry::CredentialSource;
use tenir_oci::wrap::{Endpoint, Wrap, wrap};

const NAMESPACE: &str = "tenir-system";

#[ignore = "live: suite/live.sh runs it against the suite's cluster"]
#[tokio::test]
async fn the_job_wraps_as_this_machine_does() {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let (Some(kubeconfig), Some(context), Some(tenir), Some(image), Some(runner), Some(to)) = (
        var("TENIR_TEST_KUBECONFIG"),
        var("TENIR_TEST_CONTEXT"),
        var("TENIR_TEST_TENIR_IMAGE"),
        var("TENIR_TEST_WRAP_IMAGE"),
        var("TENIR_TEST_WRAP_RUNNER"),
        var("TENIR_TEST_WRAP_TO"),
    ) else {
        panic!(
            "TENIR_TEST_KUBECONFIG, TENIR_TEST_CONTEXT, TENIR_TEST_TENIR_IMAGE or TENIR_TEST_WRAP_* is not set: suite/live.sh sets it"
        );
    };
    let endpoints: Vec<Endpoint> = var("TENIR_TEST_WRAP_ENDPOINT")
        .map(|e| e.parse().expect("TENIR_TEST_WRAP_ENDPOINT"))
        .into_iter()
        .collect();
    let config = kube::Config::from_custom_kubeconfig(
        Kubeconfig::read_from(&kubeconfig).expect("the kubeconfig"),
        &KubeConfigOptions {
            context: Some(context.clone()),
            ..KubeConfigOptions::default()
        },
    )
    .await
    .expect("the context");
    tenir_cluster::tls();
    let admin = kube::Client::try_from(config).expect("a client");
    let nodes = Api::<Node>::all(admin.clone())
        .list(&ListParams::default())
        .await
        .expect("the nodes");
    let architecture = nodes.items[0]
        .status
        .as_ref()
        .and_then(|s| s.node_info.as_ref())
        .map(|i| i.architecture.clone())
        .expect("the node's architecture");

    let here = wrap(&Wrap {
        image: &image,
        runner: &runner,
        to: &to,
        architecture: &architecture,
        // The suite's registry needs no sign-in, so the developer's Docker
        // configuration is not read and no credential helper is asked.
        credentials: &CredentialSource::None,
        endpoints: &[],
    })
    .await
    .expect("the wrap here");

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let credential = format!("tenir-wrap-test-{nanos}");
    let secrets: Api<Secret> = Api::namespaced(admin.clone(), NAMESPACE);
    let mut secret: Secret = serde_json::from_value(serde_json::json!({
        "metadata": { "name": credential },
        "type": "kubernetes.io/dockerconfigjson",
    }))
    .expect("a Secret");
    secret.data = Some(
        [(
            ".dockerconfigjson".to_owned(),
            ByteString(br#"{"auths":{}}"#.to_vec()),
        )]
        .into(),
    );
    secrets
        .create(&PostParams::default(), &secret)
        .await
        .expect("the credential");

    let writer = Writer::from_kubeconfig(Path::new(&kubeconfig), Some(&context), Scope::tenir())
        .await
        .expect("the writer");
    let name = writer
        .start_job(
            NAMESPACE,
            &job(&WrapJob {
                namespace: NAMESPACE,
                tenir: &tenir,
                image: &image,
                runner: &runner,
                to: &to,
                architecture: &architecture,
                credential: &credential,
                pull_secret: None,
                endpoints: &endpoints,
                memory: "512Mi",
                labels: &[],
            }),
        )
        .await
        .expect("the Job");
    let mut state = JobState::Running;
    for _ in 0..90 {
        state = writer
            .job_result(NAMESPACE, &name)
            .await
            .expect("the Job's state")
            .expect("the Job")
            .state;
        if state != JobState::Running {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let pods = Api::<Pod>::namespaced(admin.clone(), NAMESPACE)
        .list(&ListParams::default().labels(&format!("job-name={name}")))
        .await
        .expect("the Job's pods");
    let mut log = String::new();
    for pod in &pods.items {
        let pod_name = pod.metadata.name.clone().unwrap_or_default();
        log.push_str(
            &Api::<Pod>::namespaced(admin.clone(), NAMESPACE)
                .logs(&pod_name, &LogParams::default())
                .await
                .unwrap_or_default(),
        );
    }
    writer
        .delete_job(NAMESPACE, &name)
        .await
        .expect("delete the Job");
    secrets
        .delete(&credential, &DeleteParams::default())
        .await
        .expect("delete the credential");

    assert_eq!(state, JobState::Succeeded, "{log}");
    let there = result(&log).expect("the Job's result");
    assert_eq!(
        there.digest, here.digest,
        "the same inputs give the same digest"
    );
    assert_eq!(there.wrapped, here.wrapped);
    assert_eq!(there.copied, 0, "the blobs were there");
}
