// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Room for runs on a cluster with a platform: a team that may have one run
//! at once starts two workloads together, so the second waits under the runs
//! namespace's quota, is reported as waiting rather than failed, and runs
//! once the first is done.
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

const AGENT: &str = "import time\\ntime.sleep(40)\\nprint('done')";

use tenir_ax::{Ax, AxApi};
use tenir_cluster::Reader;
use tenir_keeper::runs::{ClusterRuns, Runs};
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
    platform.push_str("workloads:\n");
    for name in ["first", "second"] {
        platform.push_str(&format!(
            "  - workload: rooms/{name}\n    image: {wrapped}\n    original: {original}\n    command: [python3, -c, \"{AGENT}\"]\n    finishWithin: 5m\n    allocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\n    reach: {{ hosts: [api.github.com] }}\n"
        ));
    }
    files.insert("platform/lab/platform.yaml".into(), platform.into_bytes());
    // A team of its own, which may run one task at once, and which no
    // record the suite's GitOps engine applies has.
    let charter = String::from_utf8(files["charter/lab.yaml"].clone())
        .unwrap()
        .replace(
            "    growth: [alice, bob]\n",
            "    growth: [alice, bob]\n    rooms: [alice]\n",
        )
        .replace(
            "allocations:\n",
            "allocations:\n  rooms: { cpu: \"1\", memory: 1Gi, atOnce: 1 }\n",
        )
        .replace(
            "reach:\n  growth:\n",
            "reach:\n  rooms:\n    hosts: [api.github.com]\n  growth:\n",
        );
    assert!(charter.contains("rooms: { cpu"), "{charter}");
    files.insert("charter/lab.yaml".into(), charter.into_bytes());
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
async fn a_run_beyond_the_team_s_runs_at_once_waits_and_does_not_fail() {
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
    let quota = tree
        .files
        .iter()
        .find(|(p, _)| p.to_string() == "platform/lab/system/tenir-runs-rooms/runs.yaml")
        .map(|(_, b)| String::from_utf8(b.clone()).unwrap())
        .unwrap();
    assert!(
        quota.contains("pods: '1'") || quota.contains("pods: \"1\""),
        "{quota}"
    );
    for path in [
        "platform/lab/system/tenir-runs-rooms/runs.yaml",
        "platform/lab/system/tenir-runs-rooms/workers.yaml",
        "platform/lab/apps/rooms/first.yaml",
        "platform/lab/apps/rooms/second.yaml",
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
    tokio::time::sleep(Duration::from_secs(5)).await;
    for name in ["first", "second"] {
        let job = format!("{name}-now");
        let from = format!("--from=cronjob/{name}");
        kubectl(
            &kubeconfig,
            &context,
            &["-n", "tenir-runs-rooms", "create", "job", &job, &from],
            None,
        );
    }

    let kube = Path::new(&kubeconfig);
    let reader = Reader::from_kubeconfig(kube, Some(&context)).await.unwrap();
    let writer =
        tenir_cluster::Writer::from_kubeconfig(kube, Some(&context), tenir_cluster::Scope::tenir())
            .await
            .unwrap();
    let runs = ClusterRuns {
        reader: reader.clone(),
        writer,
    };
    let workloads = [
        tenir_record::values::WorkloadRef::parse("rooms/first").unwrap(),
        tenir_record::values::WorkloadRef::parse("rooms/second").unwrap(),
    ];
    let started = Instant::now();
    let mut seen: Vec<String> = Vec::new();
    loop {
        let mut list = Vec::new();
        for w in &workloads {
            list.extend(runs.list(w).await.unwrap());
        }
        let states: Vec<String> = {
            let mut s: Vec<String> = list
                .iter()
                .map(|r| format!("{}={}", r.job, r.state))
                .collect();
            s.sort();
            s
        };
        if seen.last() != Some(&states.join(" ")) {
            eprintln!("{}", states.join(" "));
            seen.push(states.join(" "));
        }
        assert!(
            !list.iter().any(|r| r.state == "failed"),
            "a run without room is not failed: {states:?}"
        );
        if list.len() == 2 && list.iter().all(|r| r.state == "succeeded") {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(420),
            "both runs did not finish within seven minutes: {seen:#?}"
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    assert!(
        seen.iter()
            .any(|s| s.contains("=running") && s.contains("=waiting")),
        "one ran while the other waited: {seen:#?}"
    );

    for name in ["first", "second"] {
        let _ = client.delete_gateway("rooms", name).await;
    }
    kubectl(
        &kubeconfig,
        &context,
        &["delete", "namespace", "tenir-runs-rooms", "--wait=false"],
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
            "tenir-run-driver-rooms",
        ],
        None,
    );
}
