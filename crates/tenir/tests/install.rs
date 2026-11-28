// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::process::{Command, Output};

use serde_json::Value;

const REPOSITORY: &str = "https://github.com/acme/record.git";

fn install(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tenir"))
        .args(["install", "--cluster", "lab", "--repository", REPOSITORY])
        .args(args)
        .output()
        .expect("tenir runs")
}

fn objects(output: &Output) -> Vec<Value> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    serde_saphyr::from_multiple::<Value>(&text)
        .unwrap()
        .into_iter()
        .filter(|o| !o.is_null())
        .collect()
}

#[test]
fn on_a_cluster_with_argo_cd() {
    let output = install(&["--gitops", "argo-cd"]);
    insta::assert_snapshot!(String::from_utf8(output.stdout.clone()).unwrap());
    let objects = objects(&output);
    let kinds: Vec<String> = objects
        .iter()
        .map(|o| o["kind"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(kinds.first().map(String::as_str), Some("Namespace"));
    // The cluster's own Argo CD gets Tenir's two projects and two
    // applications, and nothing of Argo CD itself.
    let count = |kind: &str| kinds.iter().filter(|k| *k == kind).count();
    assert_eq!(count("AppProject"), 2, "{kinds:?}");
    assert_eq!(count("Application"), 2, "{kinds:?}");
    assert_eq!(count("CustomResourceDefinition"), 0, "{kinds:?}");
    assert!(
        !objects.iter().any(|o| o["metadata"]["name"]
            .as_str()
            .is_some_and(|n| n.starts_with("argocd-"))),
        "Argo CD's own objects stay out"
    );
}

#[test]
fn on_a_cluster_without_a_gitops_engine() {
    let output = install(&[]);
    let objects = objects(&output);
    let count = |kind: &str| objects.iter().filter(|o| o["kind"] == kind).count();
    assert_eq!(count("CustomResourceDefinition"), 3);
    assert_eq!(count("AppProject"), 2);
    assert_eq!(count("Application"), 2);
    let last_two: Vec<&str> = objects[objects.len() - 4..objects.len() - 2]
        .iter()
        .map(|o| o["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        last_two,
        ["Application", "Application"],
        "applications come last, before the placeholders"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("Apply this twice"));
    // Argo CD looks at the record as often from its first start as the
    // record's own render says.
    let settings = &objects
        .iter()
        .find(|o| o["kind"] == "ConfigMap" && o["metadata"]["name"] == "argocd-cm")
        .expect("Argo CD's settings")["data"];
    assert_eq!(settings["timeout.reconciliation"], "30s");
    assert_eq!(settings["timeout.reconciliation.jitter"], "10s");
}

/// The keeper is what installs Agent Substrate, so the keeper's pod that
/// `tenir install` prints cannot wait for anything only Agent Substrate
/// issues: a pod certificate from its signer, or its trust bundle. Such a
/// volume keeps the pod in ContainerCreating on a fresh cluster.
#[test]
fn the_keeper_starts_on_a_cluster_without_agent_substrate() {
    for gitops in ["argo-cd", "none"] {
        let objects = objects(&install(&["--gitops", gitops]));
        let keeper = objects
            .iter()
            .find(|o| o["kind"] == "Deployment" && o["metadata"]["name"] == "tenir-keeper")
            .expect("the keeper's Deployment");
        let spec = &keeper["spec"]["template"]["spec"];
        for volume in spec["volumes"].as_array().expect("volumes") {
            let sources = volume["projected"]["sources"].as_array();
            for source in sources.into_iter().flatten() {
                assert!(
                    source.get("podCertificate").is_none()
                        && source.get("clusterTrustBundle").is_none(),
                    "--gitops {gitops}: the keeper's volume {} waits for Agent Substrate: {source}",
                    volume["name"]
                );
            }
        }
        let names: Vec<&str> = spec["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["name"].as_str())
            .collect();
        for mount in spec["containers"][0]["volumeMounts"].as_array().unwrap() {
            let name = mount["name"].as_str().unwrap();
            assert!(
                names.contains(&name),
                "--gitops {gitops}: {name} mounts no volume"
            );
        }
    }
}

#[test]
fn credentials_are_placeholders() {
    let output = install(&[]);
    for secret in objects(&output).iter().filter(|o| o["kind"] == "Secret") {
        let name = secret["metadata"]["name"].as_str().unwrap();
        if !name.starts_with("tenir") {
            continue;
        }
        for (key, value) in secret["stringData"].as_object().unwrap() {
            if ["type", "url"].contains(&key.as_str()) {
                continue;
            }
            assert!(
                value.as_str().unwrap().starts_with("REPLACE-ME"),
                "{name}.{key}"
            );
        }
    }
}

#[test]
fn the_keeper_runs_this_release() {
    let output = install(&["--gitops", "argo-cd"]);
    let keeper = objects(&output)
        .into_iter()
        .find(|o| o["kind"] == "Deployment" && o["metadata"]["name"] == "tenir-keeper")
        .expect("the keeper");
    let container = &keeper["spec"]["template"]["spec"]["containers"][0];
    assert_eq!(
        container["image"],
        format!("ghcr.io/tenir-dev/tenir:{}", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(container["args"], serde_json::json!(["keeper"]));
    assert_eq!(
        keeper["spec"]["template"]["metadata"]["labels"]["tenir.dev/ax-client"],
        "true"
    );
}

#[test]
fn uninstalling_says_what_to_delete_in_order_and_what_stays() {
    let output = Command::new(env!("CARGO_BIN_EXE_tenir"))
        .args(["install", "--cluster", "lab", "--uninstall"])
        .output()
        .expect("tenir runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    insta::assert_snapshot!(text);
    let commands: Vec<&str> = text.lines().filter(|l| l.starts_with("kubectl")).collect();
    assert_eq!(commands.len(), 4, "{commands:#?}");
    assert!(
        commands[0].contains("delete application"),
        "Argo CD stops applying the record before the keeper goes"
    );
    assert!(commands[2].contains("delete namespace tenir-system"));
}

/// The keeper's settings, from the ConfigMap that its Deployment reads.
fn keeper_settings(objects: &[Value]) -> serde_json::Map<String, Value> {
    objects
        .iter()
        .find(|o| o["kind"] == "ConfigMap" && o["metadata"]["name"] == "tenir-keeper")
        .and_then(|o| o["data"].as_object().cloned())
        .expect("the keeper's ConfigMap")
}

#[test]
fn the_keeper_runs_with_its_own_image_and_the_kind_settings_it_is_given() {
    let output = install(&[
        "--image",
        "localhost:5001/tenir/tenir:dev",
        "--kind-cluster",
        "tenir",
        "--registry-endpoint",
        "localhost:5001=http://kind-registry:5000",
    ]);
    let settings = keeper_settings(&objects(&output));
    assert_eq!(
        settings["TENIR_KEEPER_IMAGE"],
        "localhost:5001/tenir/tenir:dev"
    );
    assert_eq!(settings["TENIR_KIND_CLUSTER"], "tenir");
    assert_eq!(
        settings["TENIR_REGISTRY_ENDPOINTS"],
        "localhost:5001=http://kind-registry:5000"
    );
}

#[test]
fn without_kind_settings_the_keeper_gets_none_and_this_release_s_image() {
    let settings = keeper_settings(&objects(&install(&[])));
    assert_eq!(
        settings["TENIR_KEEPER_IMAGE"],
        format!("ghcr.io/tenir-dev/tenir:{}", env!("CARGO_PKG_VERSION")).as_str()
    );
    assert!(!settings.contains_key("TENIR_KIND_CLUSTER"), "{settings:?}");
    assert!(
        !settings.contains_key("TENIR_REGISTRY_ENDPOINTS"),
        "{settings:?}"
    );
}

#[test]
fn a_registry_endpoint_that_is_not_one_is_refused() {
    let output = install(&["--registry-endpoint", "kind-registry:5000"]);
    assert!(!output.status.success());
}

#[test]
fn an_apply_names_its_context_so_that_nothing_reaches_another_cluster() {
    let output = install(&["--apply"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--context"), "{stderr}");
    assert!(output.stdout.is_empty(), "nothing is printed or applied");
    let output = install(&["--context", "kind-lab"]);
    assert!(
        !output.status.success(),
        "a context without --apply is refused"
    );
}
