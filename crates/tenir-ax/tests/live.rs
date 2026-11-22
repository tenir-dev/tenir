// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Against a running AX at the pack's pin, with `TENIR_TEST_AX` naming its
//! address, such as `http://127.0.0.1:18080` through a port-forward: a
//! gateway, a workspace and a task that runs to its end, then all three
//! deleted.

use std::time::Duration;

use tenir_ax::{Ax, AxApi, Error, Gateway, Task, TaskState, Workspace};

#[ignore = "live: suite/live.sh runs it against the suite's cluster"]
#[tokio::test]
async fn a_task_runs_to_its_end_and_everything_is_deleted() {
    let Ok(endpoint) = std::env::var("TENIR_TEST_AX") else {
        panic!("TENIR_TEST_AX is not set: suite/live.sh sets it");
    };
    let ax = Ax::connect(&endpoint).await.expect("AX answers");
    let atespace = "default";
    let suffix = std::process::id();
    let gateway = Gateway {
        atespace: atespace.into(),
        name: format!("tenir-test-{suffix}"),
        https_hosts: vec!["api.github.com".into()],
        injected: Vec::new(),
    };
    ax.ensure_gateway(&gateway).await.expect("a gateway");
    ax.ensure_gateway(&gateway).await.expect("again, unchanged");
    let workspace = Workspace {
        atespace: atespace.into(),
        name: format!("tenir-test-{suffix}"),
        repositories: Vec::new(),
        files: Vec::new(),
    };
    ax.ensure_workspace(&workspace).await.expect("a workspace");
    let task = ax
        .create_task(&Task {
            atespace: atespace.into(),
            name: format!("tenir-test-{suffix}"),
            image: String::new(),
            commands: vec!["sh".into(), "-c".into(), "echo tenir; exit 0".into()],
            env: vec![("TENIR".into(), "test".into())],
            workspace: Some(workspace.name.clone()),
            gateway: Some(gateway.name.clone()),
            debug: false,
            goal: None,
            // What a Tenir run asks for, so that the task fits a Tenir worker.
            cpu: Some("250m".into()),
            memory: Some("256Mi".into()),
        })
        .await
        .expect("a task");
    assert_eq!(ax.task(&task).await.unwrap().state, TaskState::Suspended);
    ax.resume_task(&task).await.expect("resumed");
    // AX keeps a task working after its command ends; the end is the exit
    // record in the task's log, which the run driver reads (`docs/reference/upstream.md`,
    // The exit record). Running as an actor is enough here.
    let mut status = ax.task(&task).await.unwrap();
    for _ in 0..90 {
        if status.state.is_final()
            || (status.state == TaskState::Working && !status.actor.is_empty())
        {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        status = ax.task(&task).await.unwrap();
    }
    eprintln!("{status:?}");
    assert!(
        matches!(
            status.state,
            TaskState::Succeeded { exit_code: 0, .. } | TaskState::Working
        ),
        "{status:?}"
    );
    assert!(!status.actor.is_empty(), "the task ran as an actor");
    ax.delete_task(&task).await.expect("task deleted");
    assert!(matches!(ax.task(&task).await, Err(Error::NotFound(_))));
    ax.delete_workspace(atespace, &workspace.name)
        .await
        .expect("workspace deleted");
    ax.delete_gateway(atespace, &gateway.name)
        .await
        .expect("gateway deleted");
}
