// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! On a cluster with AX at the pack's pin, with `TENIR_TEST_AX` naming AX's
//! address and `TENIR_TEST_KUBECONFIG` the cluster's kubeconfig: a short
//! task's exit record and its usage, read from its worker's log.
//! `TENIR_TEST_POOL` names the worker pool as `<namespace>/<name>`, by
//! default the worker-pool pack's `tenir-workers/tenir-workers`. The task
//! asks for what a Tenir run asks for, so that it fits a Tenir worker.

use std::time::Duration;

use tenir_ax::{Ax, AxApi, Task, TaskState};
use tenir_substrate::{ActorRef, Exit, ExitSpec, actor_lines, exit_record, usage, worker_logs};

const SPEC: ExitSpec<'static> = ExitSpec {
    started: "started task command",
    succeeded: "task command completed successfully",
    failed: "task command exited with error",
};

async fn logs(client: &kube::Client) -> String {
    let pool = std::env::var("TENIR_TEST_POOL")
        .ok()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "tenir-workers/tenir-workers".into());
    let (namespace, pool) = pool.split_once('/').expect("<namespace>/<name>");
    worker_logs(client, namespace, pool)
        .await
        .expect("the workers' logs")
        .into_iter()
        .map(|(_, text)| text)
        .collect::<Vec<_>>()
        .join("\n")
}

#[ignore = "live: suite/live.sh runs it against the suite's cluster"]
#[tokio::test]
async fn a_short_task_s_exit_record_and_usage() {
    let (Ok(endpoint), Some(kubeconfig)) = (
        std::env::var("TENIR_TEST_AX"),
        std::env::var_os("TENIR_TEST_KUBECONFIG"),
    ) else {
        panic!("TENIR_TEST_AX or TENIR_TEST_KUBECONFIG is not set: suite/live.sh sets it");
    };
    let config = kube::Config::from_custom_kubeconfig(
        kube::config::Kubeconfig::read_from(&kubeconfig).unwrap(),
        &kube::config::KubeConfigOptions::default(),
    )
    .await
    .unwrap();
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = kube::Client::try_from(config).unwrap();
    let ax = Ax::connect(&endpoint).await.expect("AX answers");
    let task = ax
        .create_task(&Task {
            atespace: "default".into(),
            name: format!("tenir-usage-{}", std::process::id()),
            image: String::new(),
            commands: vec!["sh".into(), "-c".into(), "echo usage; exit 3".into()],
            env: Vec::new(),
            workspace: None,
            gateway: None,
            debug: false,
            goal: None,
            cpu: Some("250m".into()),
            memory: Some("256Mi".into()),
        })
        .await
        .expect("a task");
    ax.resume_task(&task).await.expect("resumed");
    let mut status = ax.task(&task).await.unwrap();
    for _ in 0..60 {
        if status.state == TaskState::Working && !status.template.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        status = ax.task(&task).await.unwrap();
    }
    let actor = ActorRef {
        atespace: task.atespace.clone(),
        template: status.template.clone(),
        uid: status.actor_uid.clone(),
    };
    let mut exit = None;
    for _ in 0..60 {
        exit = exit_record(&actor_lines(&logs(&client).await, &actor), &SPEC);
        if exit.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(
        matches!(exit, Some(Exit { code: 3, .. })),
        "{exit:?} for {actor:?}"
    );
    assert!(
        usage(&logs(&client).await, &actor).records >= 1,
        "the initial record"
    );

    ax.delete_task(&task).await.expect("deleted");
    let mut used = usage(&logs(&client).await, &actor);
    for _ in 0..30 {
        if used.complete {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        used = usage(&logs(&client).await, &actor);
    }
    eprintln!("{used:?}");
    assert!(used.complete, "the final record after the delete: {used:?}");
    assert!(
        used.cpu_seconds > 0.0 && used.peak_memory_bytes > 0,
        "{used:?}"
    );
}
