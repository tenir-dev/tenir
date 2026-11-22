// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Scheduled runs on a cluster with a platform: a workload placed with a
//! schedule of every two minutes, its objects applied as the GitOps engine
//! would, and a run that its CronJob starts without anyone asking, which
//! writes its result.
//!
//! `TENIR_TEST_KUBECONFIG` and `TENIR_TEST_CONTEXT` name the cluster,
//! `TENIR_TEST_AX` AX's address as this machine reaches it,
//! `TENIR_TEST_TENIR_IMAGE` the Tenir image the run driver runs, and
//! `TENIR_TEST_WRAPPED_IMAGE` with `TENIR_TEST_WORKLOAD_IMAGE` the placed
//! workload's wrapped image and the original it was made from.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use k8s_openapi::api::batch::v1::Job;
use kube::api::ListParams;
use tenir_ax::{Ax, AxApi};
use tenir_cluster::Reader;
use tenir_cluster::jobs::{JobState, result_of};
use tenir_keeper::run::{Outcome, RunResult};
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, render};
use tenir_record::{Name, Snapshot};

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
        "workloads:\n  - workload: growth/notes\n    image: {wrapped}\n    original: {original}\n    command: [python3, -c, \"print('a scheduled run')\"]\n    schedule: \"*/2 * * * *\"\n    finishWithin: 5m\n    allocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\n    reach: {{ hosts: [api.github.com] }}\n"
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

#[ignore = "live: suite/live.sh runs it against the suite's cluster"]
#[tokio::test]
async fn a_schedule_starts_runs_without_the_keeper() {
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
            &["apply", "--server-side", "--force-conflicts", "-f", "-"],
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

    let reader = Reader::from_kubeconfig(Path::new(&kubeconfig), Some(&context))
        .await
        .unwrap();
    let applied = Instant::now();
    let found = loop {
        let jobs = reader
            .list_in::<Job>(
                "tenir-runs-growth",
                &ListParams::default().labels("tenir.dev/workload=growth.notes"),
            )
            .await
            .unwrap()
            .items;
        let scheduled = jobs.into_iter().find(|job| {
            let by_schedule = job
                .metadata
                .owner_references
                .iter()
                .flatten()
                .any(|o| o.kind == "CronJob" && o.name == "notes")
                && !job
                    .metadata
                    .annotations
                    .as_ref()
                    .is_some_and(|a| a.contains_key("cronjob.kubernetes.io/instantiate"));
            let found = result_of(job);
            by_schedule && found.state != JobState::Running && found.result.is_some()
        });
        if let Some(job) = scheduled {
            break job;
        }
        assert!(
            applied.elapsed() < Duration::from_secs(420),
            "no scheduled run finished within seven minutes"
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    let name = found.metadata.name.clone().unwrap_or_default();
    let result: RunResult = serde_json::from_value(result_of(&found).result.unwrap()).unwrap();
    eprintln!("{name}: {result:?}");
    assert_eq!(
        (result.outcome, result.exit_code),
        (Outcome::Exited, Some(0)),
        "{result:?}"
    );
    assert!(
        result.log_tail.contains("a scheduled run"),
        "{}",
        result.log_tail
    );

    // Nothing is left that runs every two minutes.
    let _ = client.delete_gateway("growth", "notes").await;
    kubectl(
        &kubeconfig,
        &context,
        &["-n", "tenir-runs-growth", "delete", "cronjob", "notes"],
        None,
    );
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
