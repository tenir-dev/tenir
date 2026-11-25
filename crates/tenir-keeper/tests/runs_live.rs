// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Runs on demand on a cluster with a platform: a workload placed and its
//! objects applied, a run started through the keeper's endpoint, a second
//! refused while the first is under way, and a Job made with
//! `kubectl create job --from=cronjob` giving the same result.
//!
//! `TENIR_TEST_KUBECONFIG` and `TENIR_TEST_CONTEXT` name the cluster,
//! `TENIR_TEST_AX` AX's address as this machine reaches it,
//! `TENIR_TEST_TENIR_IMAGE` the Tenir image the run driver runs, and
//! `TENIR_TEST_WRAPPED_IMAGE` with `TENIR_TEST_WORKLOAD_IMAGE` the placed
//! workload's wrapped image and the original it was made from.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use k8s_openapi::api::batch::v1::Job;
use tenir_ax::{Ax, AxApi};
use tenir_cluster::jobs::{JobState, result_of};
use tenir_cluster::{Reader, Scope, Writer};
use tenir_keeper::r#loop::runs_router;
use tenir_keeper::run::{Outcome, RunResult};
use tenir_keeper::runs::{ClusterRuns, RunSummary};
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, render};
use tenir_record::{Name, Snapshot};
use tower::ServiceExt;

fn record(tenir: &str, wrapped: &str, original: &str) -> Snapshot {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(relative, std::fs::read(&path).unwrap());
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/built");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    let platform = String::from_utf8(files["platform/lab/platform.yaml"].clone()).unwrap();
    let start = platform.find("tenirImage: ").unwrap();
    let end = start + platform[start..].find('\n').unwrap();
    let mut platform = format!(
        "{}tenirImage: {tenir}{}",
        &platform[..start],
        &platform[end..]
    );
    platform.push_str(&format!(
        "workloads:\n  - workload: growth/notes\n    image: {wrapped}\n    original: {original}\n    command: [python3]\n    finishWithin: 5m\n    allocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\n    reach: {{ hosts: [api.github.com] }}\n"
    ));
    files.insert("platform/lab/platform.yaml".into(), platform.into_bytes());
    files.retain(|path, _| !path.starts_with("workloads/"));
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

fn kubectl(kubeconfig: &str, context: &str, args: &[&str], stdin: Option<&[u8]>) -> String {
    use std::io::Write as _;
    let mut child = Command::new("kubectl")
        .args(["--kubeconfig", kubeconfig, "--context", context])
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("kubectl");
    if let Some(input) = stdin {
        child.stdin.take().unwrap().write_all(input).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "kubectl {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

async fn call(app: &axum::Router, method: &str) -> (StatusCode, serde_json::Value) {
    let answer = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri("/runs/growth/notes")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = answer.status();
    let bytes = axum::body::to_bytes(answer.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn result(reader: &Reader, job: &str) -> RunResult {
    for _ in 0..90 {
        if let Some(found) = reader
            .get_in::<Job>("tenir-runs-growth", job)
            .await
            .unwrap()
        {
            let found = result_of(&found);
            if let (state, Some(value)) = (&found.state, found.result)
                && *state != JobState::Running
            {
                return serde_json::from_value(value).unwrap();
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    panic!("{job} wrote no result");
}

#[ignore = "live: suite/live.sh runs it against the suite's cluster"]
#[tokio::test]
async fn a_run_through_the_keeper_is_a_run_from_kubectl() {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let (Some(kubeconfig), Some(context), Some(ax), Some(tenir), Some(wrapped), Some(original)) = (
        var("TENIR_TEST_KUBECONFIG"),
        var("TENIR_TEST_CONTEXT"),
        var("TENIR_TEST_AX"),
        var("TENIR_TEST_TENIR_IMAGE"),
        var("TENIR_TEST_WRAPPED_IMAGE"),
        var("TENIR_TEST_WORKLOAD_IMAGE"),
    ) else {
        panic!(
            "TENIR_TEST_KUBECONFIG, _CONTEXT, _AX, _TENIR_IMAGE, _WRAPPED_IMAGE or _WORKLOAD_IMAGE is not set: suite/live.sh sets it"
        );
    };
    let lab = Name::new("lab").unwrap();
    let record = record(&tenir, &wrapped, &original);
    let tree = render(&record, &lab, &Index::builtin().unwrap(), &ArgoCd).unwrap();
    for path in [
        "platform/lab/system/tenir-runs-growth/runs.yaml",
        "platform/lab/system/tenir-runs-growth/workers.yaml",
        "platform/lab/apps/growth/notes.yaml",
    ] {
        let bytes = tree
            .files
            .iter()
            .find(|(p, _)| p.to_string() == path)
            .map(|(_, b)| b.clone())
            .unwrap_or_else(|| panic!("{path} renders"));
        kubectl(
            &kubeconfig,
            &context,
            &["apply", "--server-side", "-f", "-"],
            Some(&bytes),
        );
    }
    let mut with_ax = record.clone();
    with_ax
        .files
        .extend(tree.files.iter().map(|(p, b)| (p.to_string(), b.clone())));
    let client = Ax::connect(&ax).await.unwrap();
    let synced = tenir_keeper::ax_sync::sync(&client, &with_ax, &lab).await;
    assert!(synced.failed.is_empty(), "{synced:?}");

    let kube = Path::new(&kubeconfig);
    let reader = Reader::from_kubeconfig(kube, Some(&context)).await.unwrap();
    let writer = Writer::from_kubeconfig(kube, Some(&context), Scope::tenir())
        .await
        .unwrap();
    // The keeper's last tick read the record: nothing holds the run back.
    let shared = tenir_keeper::state::Shared::new("lab");
    shared.record_snapshot(Arc::new(record.clone())).await;
    let app = runs_router(
        Arc::new(ClusterRuns {
            reader: reader.clone(),
            writer,
        }),
        tenir_keeper::callers::Callers::default(),
        shared,
    );

    let (status, body) = call(&app, "POST").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let through_keeper = body["job"].as_str().unwrap().to_owned();
    let (again, body) = call(&app, "POST").await;
    assert_eq!(again, StatusCode::CONFLICT, "runs do not overlap: {body}");
    let first = result(&reader, &through_keeper).await;

    kubectl(
        &kubeconfig,
        &context,
        &[
            "-n",
            "tenir-runs-growth",
            "create",
            "job",
            "notes-by-hand",
            "--from=cronjob/notes",
        ],
        None,
    );
    let second = result(&reader, "notes-by-hand").await;
    for run in [&first, &second] {
        assert_eq!(
            (run.outcome, run.exit_code),
            (Outcome::Exited, Some(0)),
            "{run:?}"
        );
        assert_eq!(run.workload, "growth/notes");
        assert!(run.usage_complete, "{run:?}");
    }

    let (status, body) = call(&app, "GET").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let runs: Vec<RunSummary> = serde_json::from_value(body).unwrap();
    let names: Vec<&str> = runs.iter().map(|r| r.job.as_str()).collect();
    assert!(
        names.contains(&through_keeper.as_str()) && names.contains(&"notes-by-hand"),
        "{names:?}"
    );
    assert!(runs.iter().all(|r| r.result.is_some()), "{runs:#?}");

    let _ = client.delete_gateway("growth", "notes").await;
    kubectl(
        &kubeconfig,
        &context,
        &["delete", "namespace", "tenir-runs-growth", "--wait=false"],
        None,
    );
    kubectl(
        &kubeconfig,
        &context,
        &[
            "-n",
            "tenir-workers",
            "delete",
            "role,rolebinding",
            "tenir-run-driver-growth",
        ],
        None,
    );
}
