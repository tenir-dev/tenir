// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The run driver against AX on a cluster: `TENIR_TEST_AX` names AX's
//! address, such as `http://127.0.0.1:18080` through a port-forward, and
//! `TENIR_TEST_KUBECONFIG` with `TENIR_TEST_CONTEXT` the cluster.
//! `TENIR_TEST_POOL` names the worker pool as `<namespace>/<name>`, by
//! default the worker-pool pack's `tenir-workers/tenir-workers`.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use tenir_ax::{Ax, AxApi};
use tenir_cluster::Reader;
use tenir_keeper::run::{Outcome, PoolLogs, Run, TaskTemplate, drive, run_id};
use tenir_packs::Index;

#[ignore = "live: suite/live.sh runs it against the suite's cluster"]
#[tokio::test]
async fn a_run_that_succeeds_and_one_that_fails() {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let (Some(endpoint), Some(kubeconfig), Some(context)) = (
        var("TENIR_TEST_AX"),
        var("TENIR_TEST_KUBECONFIG"),
        var("TENIR_TEST_CONTEXT"),
    ) else {
        panic!(
            "TENIR_TEST_AX, TENIR_TEST_KUBECONFIG or TENIR_TEST_CONTEXT is not set: suite/live.sh sets it"
        );
    };
    let pool = var("TENIR_TEST_POOL").unwrap_or_else(|| "tenir-workers/tenir-workers".into());
    let (pool_namespace, pool) = pool.split_once('/').expect("<namespace>/<name>");
    let ax = Ax::connect(&endpoint).await.expect("AX answers");
    let reader = Reader::from_kubeconfig(Path::new(&kubeconfig), Some(&context))
        .await
        .expect("the cluster");
    let logs = PoolLogs {
        client: reader.read_only_client(),
        namespace: pool_namespace.to_owned(),
        pool: pool.to_owned(),
    };
    let exit = Index::builtin()
        .expect("the packs")
        .get("ax")
        .and_then(|pack| pack.exit_record.clone())
        .expect("the AX pack's exit record");

    for (code, name) in [(0, "succeeds"), (3, "fails")] {
        let template = TaskTemplate {
            atespace: "default".into(),
            name: format!("tenir-run-test-{name}"),
            image: String::new(),
            command: vec![
                "sh".into(),
                "-c".into(),
                format!("echo tenir run {name}; sleep 2; exit {code}"),
            ],
            env: BTreeMap::new(),
            workspace: None,
            gateway: None,
            debug: false,
            goal: None,
            cpu: Some("250m".into()),
            memory: Some("256Mi".into()),
        };
        let id = run_id(jiff::Timestamp::now(), std::process::id());
        let run = Run::new(
            "tenir-test/run",
            &id,
            template.clone(),
            exit.clone(),
            Duration::from_secs(300),
        );
        let result = drive(&ax, &logs, &run).await;
        eprintln!("{}", serde_json::to_string(&result).unwrap());
        assert_eq!(result.outcome, Outcome::Exited, "{result:?}");
        assert_eq!(result.exit_code, Some(code));
        assert!(
            result.ran_for_seconds.is_some_and(|s| s >= 2.0),
            "{result:?}"
        );
        assert!(result.ready_after_seconds.is_some());
        assert!(result.usage_complete, "the final record: {result:?}");
        assert!(result.cpu_seconds > 0.0 && result.peak_memory_bytes > 0);
        assert!(
            result.log_tail.contains(&format!("tenir run {name}")),
            "{}",
            result.log_tail
        );
        let left = ax.list_tasks("default").await.expect("the tasks");
        assert!(
            !left.contains(&tenir_keeper::run::task(&template, &id).name),
            "the task was deleted: {left:?}"
        );
    }
}
