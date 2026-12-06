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
        .env("DOCKER_CONFIG", &docker);
    if json {
        command.arg("--json");
    }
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
    assert!(text.ends_with("8 met, 1 not met, 3 unknown.\n"), "{text}");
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
fn unreadable_observations_exit_with_2() {
    let output = preflight(&json!({ "collection": "nothing" }), false);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("reading observations"));
}
