// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir preflight` judging observations recorded from a kind cluster built by
//! AX's `make e2e-setup`, with the kind registry as the charter's registry.

use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;

const RECORDED: &str = "tests/fixtures/preflight/ax-e2e.json";

fn recorded() -> Value {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(RECORDED))
        .expect("recorded");
    serde_json::from_str(&text).expect("JSON")
}

/// `tenir preflight` on recorded observations, with an empty Docker
/// configuration of the test's own: the developer's sign-in is not read,
/// and no credential helper is asked.
fn preflight(observations: &Value, json: bool) -> Output {
    let flag = std::ffi::OsStr::new("--json");
    let args = if json { vec![flag] } else { Vec::new() };
    preflight_with(observations, &args)
}

/// `tenir preflight` on recorded observations, with more arguments.
fn preflight_with(observations: &Value, args: &[&std::ffi::OsStr]) -> Output {
    let dir = TempDir::new().expect("temp dir");
    let file = dir.path().join("observations.json");
    std::fs::write(&file, serde_json::to_vec(observations).expect("JSON")).expect("write");
    let docker = dir.path().join("docker");
    std::fs::create_dir(&docker).expect("the Docker configuration's folder");
    let mut command = Command::new(env!("CARGO_BIN_EXE_tenir"));
    command
        .arg("preflight")
        .arg("--observations")
        .arg(&file)
        .args(args)
        .env("DOCKER_CONFIG", &docker);
    command.output().expect("run tenir")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("UTF-8")
}

/// The AX pack's sources name the commit it pins, which moves with every pin.
fn pinned_commit_masked() -> insta::Settings {
    let mut settings = insta::Settings::clone_current();
    settings.add_filter(r"AX [0-9a-f]{12}\b", "AX [pinned commit]");
    settings
}

#[test]
fn text_for_the_recorded_cluster() {
    let output = preflight(&recorded(), false);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    pinned_commit_masked().bind(|| insta::assert_snapshot!("ax_e2e_text", stdout(&output)));
}

#[test]
fn json_for_the_recorded_cluster() {
    let observations = recorded();
    let output = preflight(&observations, true);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut report: Value = serde_json::from_str(&stdout(&output)).expect("JSON report");
    let observed = report
        .as_object_mut()
        .expect("object")
        .remove("observed")
        .expect("observed");
    assert_eq!(observed, observations, "the report carries what it judged");
    pinned_commit_masked().bind(|| insta::assert_json_snapshot!("ax_e2e_json", report));
}

#[test]
fn flux_without_argo_cd_gives_the_options() {
    let mut observations = recorded();
    let collection = &mut observations["collection"];
    collection["crds"]["value"]
        .as_array_mut()
        .expect("CRDs")
        .push(json!("kustomizations.kustomize.toolkit.fluxcd.io"));
    for fact in collection["installed"].as_array_mut().expect("installed") {
        if fact["value"]["namespace"] == "flux-system" {
            fact["value"]["exists"] = json!(true);
            fact["value"]["workloads"] = json!([{
                "kind": "Deployment", "name": "source-controller", "desired": 1, "ready": 1,
                "images": [{ "container": "manager", "reference": "ghcr.io/fluxcd/source-controller:v1.6.2", "version": "v1.6.2" }],
            }]);
        }
    }
    let output = preflight(&observations, false);
    assert_eq!(output.status.code(), Some(0));
    let text = stdout(&output);
    let gitops: String = text
        .lines()
        .skip_while(|l| !l.starts_with("GitOps"))
        .take(2)
        .collect::<Vec<_>>()
        .join("\n");
    insta::assert_snapshot!("flux_without_argo_cd", gitops);
}

/// With a charter, the room the platform needs counts the worker pool that
/// its allocations make room for: the lab's six workers of 1250m and 3328Mi
/// do not fit in the recorded cluster's 5.3 GiB, which has room for the
/// pool's least. Agent Substrate and AX run there already, so their rooms
/// are left out.
#[test]
fn a_charter_s_allocations_size_the_worker_pool() {
    let charter = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/records/trees/lab/charter/lab.yaml");
    let output = preflight_with(
        &recorded(),
        &[std::ffi::OsStr::new("--charter"), charter.as_os_str()],
    );
    assert_eq!(output.status.code(), Some(1));
    let text = stdout(&output);
    for words in [
        "not met  platform/room: only 10250m CPU and 5.3 GiB are free, the platform needs 7690m CPU and 20.1 GiB besides agent-substrate and ax, which are there already: ",
        ", and 7500m CPU and 19.5 GiB for the worker pool, 6 workers of 1250m CPU and 3.25 GiB, as the charter's allocations size it. Source: ",
    ] {
        assert!(text.contains(words), "{words:?} is not in {text}");
    }

    let without = stdout(&preflight(&recorded(), false));
    assert!(
        without.contains("met      platform/room: 10250m CPU and 5.3 GiB are free, the platform needs 690m CPU and 1.1 GiB besides agent-substrate and ax, which are there already: 190m CPU and 576 MiB for tenir, and 500m CPU and 512 MiB for the worker pool at its least"),
        "{without}"
    );
}

/// The parts of the platform that a cluster runs already are counted once,
/// among the pods' requests: without them, the recorded cluster's 10250m
/// would be short of the lab's pool and every pack's room.
#[test]
fn the_parts_already_there_are_counted_once() {
    let mut observations = recorded();
    let charter = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/records/trees/lab/charter/lab.yaml");
    let args = [std::ffi::OsStr::new("--charter"), charter.as_os_str()];
    let there = stdout(&preflight_with(&observations, &args));
    assert!(there.contains("needs 7690m CPU"), "{there}");
    for fact in observations["collection"]["installed"]
        .as_array_mut()
        .expect("installed")
    {
        fact["value"]["workloads"] = serde_json::json!([]);
    }
    let empty = stdout(&preflight_with(&observations, &args));
    assert!(empty.contains("Platform already there: none"), "{empty}");
    assert!(
        empty.contains("the platform needs 10200m CPU and 22.2 GiB: 2310m CPU and 1.8 GiB for agent-substrate, "),
        "{empty}"
    );
    // The databases' volumes are still to be asked for, and what a cluster
    // does not show of them is no pass.
    for words in [
        "  unknown  agent-substrate/default-storage-class: a volume of 500Gi will be asked for, from standard ",
        "ask for less with --database-volume-size",
        "  unknown  ax/default-storage-class: a volume of 10Gi will be asked for, from standard ",
        ": Tenir could not check agent-substrate/trust-bundle-projection, agent-substrate/default-storage-class, agent-substrate/snapshot-storage, ax/default-storage-class and worker-pool/memory-pressure, so check each yourself, as its line above says.\n",
    ] {
        assert!(empty.contains(words), "{words:?} is not in {empty}");
    }
}

/// Tenir taken off, and its platform still there: a cluster that is nearly
/// full of it has room for Tenir again. A pool that lacks two workers needs
/// theirs.
#[test]
fn a_cluster_full_of_tenir_s_platform_has_room_for_tenir_again() {
    let charter = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/records/trees/lab/charter/lab.yaml");
    let args = [std::ffi::OsStr::new("--charter"), charter.as_os_str()];
    let room = |workers: u64| {
        let mut observations = recorded();
        let gib = 1024 * 1024 * 1024;
        let pods = |namespace: &str, cpu: u64, memory: u64| {
            json!({
                "namespace": namespace,
                "running": { "pods": 1, "cpuMillis": cpu, "memoryBytes": memory },
                "waiting": { "pods": 0, "cpuMillis": 0, "memoryBytes": 0 },
            })
        };
        observations["collection"]["podsIn"] = json!([
            pods("ate-system", 2310, 2 * gib),
            pods("ax-system", 200, gib),
            pods("tenir-workers", workers * 1250, workers * 13 * gib / 4),
        ]);
        // Half a CPU and 1 GiB are left on the node.
        let node = &mut observations["collection"]["nodes"]["value"][0];
        node["allocatableCpuMillis"] = json!(12000);
        node["allocatableMemoryBytes"] = json!(32 * gib);
        observations["collection"]["podRequests"]["value"] =
            json!({ "pods": 30, "cpuMillis": 11500, "memoryBytes": 31 * gib });
        let report = stdout(&preflight_with(&observations, &args));
        let line = report.lines().find(|l| l.contains("platform/room"));
        line.unwrap_or_else(|| panic!("no room: {report}"))
            .to_owned()
    };
    let full = room(6);
    assert!(full.trim_start().starts_with("met"), "{full}");
    assert!(full.contains("needs 190m CPU"), "{full}");
    let short = room(4);
    assert!(short.trim_start().starts_with("not met"), "{short}");
    assert!(short.contains("needs 2690m CPU"), "{short}");
}

/// The charter gives the snapshot storage, as it gives the database volume:
/// with `--charter`, no `--snapshot-*` flag.
#[test]
fn a_charter_takes_the_place_of_the_snapshot_flags() {
    let charter = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/records/trees/lab/charter/lab.yaml");
    for flag in [
        "--snapshot-setting",
        "--snapshot-plugin-env",
        "--snapshot-secret",
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_tenir"))
            .arg("preflight")
            .arg("--charter")
            .arg(&charter)
            .args([flag, "storage.snapshotLocation=s3://a/"])
            .output()
            .expect("tenir runs");
        // Tenir refuses a command line with 64, as sysexits names it.
        assert_eq!(output.status.code(), Some(64), "{flag}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("cannot be used with"), "{flag}: {stderr}");
    }
}

#[test]
fn something_not_met_exits_with_1() {
    let mut observations = recorded();
    for fact in observations["collection"]["apiResources"]
        .as_array_mut()
        .expect("API resources")
    {
        fact["value"]["resources"] = json!(["certificatesigningrequests"]);
    }
    let output = preflight(&observations, false);
    assert_eq!(output.status.code(), Some(1));
    let text = stdout(&output);
    assert!(
        text.contains(
            "not met  agent-substrate/certificate-apis: certificates.k8s.io does not serve clustertrustbundles or podcertificaterequests."
        ),
        "{text}"
    );
    // What could not be checked is named, and reads as no pass.
    assert!(
        text.ends_with("\n8 met, 1 not met, 3 unknown: Tenir could not check agent-substrate/trust-bundle-projection, agent-substrate/snapshot-storage and worker-pool/memory-pressure, so check each yourself, as its line above says.\n"),
        "{text}"
    );
}

#[test]
fn the_snapshot_settings_are_confirmed_and_no_store_is_judged() {
    let mut observations = recorded();
    let text = stdout(&preflight(&observations, false));
    assert!(
        text.contains("unknown  agent-substrate/snapshot-storage: nothing is given for snapshots"),
        "{text}"
    );
    // A bucket asked by an earlier release is no longer judged.
    observations["bucket"] = json!({
        "bucket": "https://s3.example.net/snapshots",
        "region": "fsn1",
        "answer": { "result": "refused", "status": 403 }
    });
    let text = stdout(&preflight(&observations, false));
    assert!(
        text.contains("unknown  agent-substrate/snapshot-storage: nothing is given for snapshots"),
        "{text}"
    );
    observations["snapshotStorage"] = json!({
        "location": "gs://acme-snapshots/"
    });
    let text = stdout(&preflight(&observations, false));
    assert!(
        text.contains(
            "met      agent-substrate/snapshot-storage: snapshots go under gs://acme-snapshots/, with no Secret named."
        ),
        "{text}"
    );
    observations["snapshotStorage"] = json!({
        "location": "s3://acme-snapshots/",
        "secret": { "name": "acme-snapshot-keys", "found": true }
    });
    let text = stdout(&preflight(&observations, false));
    assert!(
        text.contains(
            "met      agent-substrate/snapshot-storage: snapshots go under s3://acme-snapshots/, and the Secret acme-snapshot-keys is in ate-system."
        ),
        "{text}"
    );
    observations["snapshotStorage"]["secret"] =
        json!({ "name": "acme-snapshot-keys", "found": false });
    let output = preflight(&observations, false);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stdout(&output).contains(
            "not met  agent-substrate/snapshot-storage: the Secret acme-snapshot-keys is not in ate-system: make it there with the keys the object-store plugin reads."
        ),
        "{}",
        stdout(&output)
    );
    observations["snapshotStorage"]["secret"] = json!({
        "name": "acme-snapshot-keys",
        "unknown": "secrets \"acme-snapshot-keys\" is forbidden"
    });
    let text = stdout(&preflight(&observations, false));
    assert!(
        text.contains(
            "unknown  agent-substrate/snapshot-storage: whether the Secret acme-snapshot-keys is in ate-system is not known: secrets \"acme-snapshot-keys\" is forbidden."
        ),
        "{text}"
    );
}

#[test]
fn unreadable_observations_exit_with_66() {
    let output = preflight(&json!({ "collection": "nothing" }), false);
    assert_eq!(output.status.code(), Some(66));
    assert!(String::from_utf8_lossy(&output.stderr).contains("reading observations"));
}
