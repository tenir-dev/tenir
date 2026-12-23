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
    // The record never renders them on such a cluster, so nothing would take
    // a retry limit out: they keep Argo CD's own retries from the start.
    for application in objects.iter().filter(|o| o["kind"] == "Application") {
        assert!(
            application["spec"]["syncPolicy"].get("retry").is_none(),
            "{application:#}"
        );
    }
}

#[test]
fn on_a_cluster_without_a_gitops_engine() {
    let output = install(&[]);
    let objects = objects(&output);
    let count = |kind: &str| objects.iter().filter(|o| o["kind"] == kind).count();
    assert_eq!(count("CustomResourceDefinition"), 3);
    assert_eq!(count("AppProject"), 2);
    assert_eq!(count("Application"), 2);
    let last_two: Vec<&str> = objects[objects.len() - 2..]
        .iter()
        .map(|o| o["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        last_two,
        ["Application", "Application"],
        "applications come last"
    );
    // Every Secret comes before the first object that could start a pod.
    let last_secret = objects.iter().rposition(|o| o["kind"] == "Secret").unwrap();
    let first_pod = objects
        .iter()
        .position(|o| {
            matches!(
                o["kind"].as_str(),
                Some("Deployment" | "StatefulSet" | "Job")
            )
        })
        .unwrap();
    assert!(last_secret < first_pod, "{last_secret} {first_pod}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Apply this twice"));
    // Argo CD looks at the record as often from its first start as the
    // record's own render says.
    let settings = &objects
        .iter()
        .find(|o| o["kind"] == "ConfigMap" && o["metadata"]["name"] == "argocd-cm")
        .expect("Argo CD's settings")["data"];
    assert_eq!(settings["timeout.reconciliation"], "30s");
    assert_eq!(settings["timeout.reconciliation.jitter"], "10s");
    // The cluster is empty, so a wave that fails stops the first build's
    // sync: `tenir-system` is tried once, until the build is done.
    let retry = |name: &str| {
        objects
            .iter()
            .find(|o| o["kind"] == "Application" && o["metadata"]["name"] == name)
            .expect("the application")["spec"]["syncPolicy"]
            .get("retry")
            .cloned()
    };
    assert_eq!(
        retry("tenir-system"),
        Some(serde_json::json!({ "limit": 0 }))
    );
    assert_eq!(retry("tenir-apps"), None);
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

/// The printed command for the record's Secret, run in a shell where
/// `kubectl` answers with an address: it deletes the Secret for the record
/// that `--repository` names, and no other.
#[cfg(unix)]
#[test]
fn uninstalling_deletes_the_secret_of_this_record_alone() {
    use std::os::unix::fs::PermissionsExt as _;
    let folder = tempfile::tempdir().expect("a folder");
    let kubectl = folder.path().join("kubectl");
    std::fs::write(
        &kubectl,
        "#!/bin/sh\ncase \"$*\" in *\" delete \"*) echo \"$*\" ;; *) printf %s \"$HELD\" ;; esac\n",
    )
    .expect("kubectl");
    std::fs::set_permissions(&kubectl, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let line = |more: &[&str]| -> String {
        let output = Command::new(env!("CARGO_BIN_EXE_tenir"))
            .args(["install", "--cluster", "lab", "--uninstall"])
            .args(more)
            .output()
            .expect("tenir runs");
        let text = String::from_utf8(output.stdout).expect("UTF-8");
        text.lines()
            .find(|l| l.starts_with("if kubectl"))
            .expect("the command for the Secret")
            .to_owned()
    };
    let deleted = |line: &str, held: &str| -> bool {
        let path = std::env::var("PATH").unwrap_or_default();
        let output = Command::new("sh")
            .args(["-c", line])
            .env("PATH", format!("{}:{path}", folder.path().display()))
            .env("HELD", held)
            .output()
            .expect("sh runs");
        let said = String::from_utf8(output.stdout).expect("UTF-8");
        assert!(held.is_empty() || !said.contains(held), "{said}");
        said == "-n argocd delete secret tenir-record-repository --ignore-not-found\n"
    };
    for given in [
        "https://github.com/acme/record",
        "https://github.com/acme/record.git",
        "https://github.com/acme/record/",
    ] {
        let line = line(&["--repository", given]);
        for (held, goes) in [
            ("https://github.com/acme/record.git", true),
            ("https://github.com/Acme/record", true),
            ("https://github.com/acme/record-2.git", false),
            ("https://github.com/acme/other", false),
            ("", false),
        ] {
            assert_eq!(deleted(&line, held), goes, "{given}, {held}: {line}");
        }
    }
    // Printed without the record, it deletes nothing as it is.
    assert!(!deleted(&line(&[]), "https://github.com/acme/record.git"));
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
    assert_eq!(commands.len(), 5, "{commands:#?}");
    assert!(
        commands[0].contains("delete application"),
        "Argo CD stops applying the record before the keeper goes"
    );
    let of_the_secret = text.find("if kubectl -n argocd get secret").expect("said");
    assert!(
        text.find("delete appproject") < Some(of_the_secret)
            && Some(of_the_secret) < text.find("delete namespace tenir-system"),
        "Argo CD follows nothing of the record once it can no longer read it"
    );
    assert!(commands[2].contains("delete rolebinding,role tenir-keeper-pin"));
    assert!(commands[3].contains("delete namespace tenir-system"));
    // What stays for agents: the door and each team's driver and files,
    // which keep serving, and what that means for their callers.
    let stays = text
        .split("# What stays")
        .nth(1)
        .expect("the text says what stays")
        .replace("\n#   ", " ");
    for said in [
        "the door, in tenir-door",
        "in tenir-runs-<team>, the team's session driver",
        "the agents' files",
        "the keeper's right to try agents there (tenir-keeper-trial)",
        "the driver's reader in the worker pool's namespace",
        "cluster-wide, the guard on that right",
        "keep answering their callers",
        "no longer reach them",
        "serves nobody",
    ] {
        assert!(stays.contains(said), "what stays does not say {said:?}");
    }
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
fn the_keeper_runs_with_its_own_image_and_the_settings_it_is_given() {
    let output = install(&[
        "--image",
        "localhost:5001/tenir/tenir:dev",
        "--registry-endpoint",
        "localhost:5001=http://kind-registry:5000",
    ]);
    let settings = keeper_settings(&objects(&output));
    assert_eq!(
        settings["TENIR_KEEPER_IMAGE"],
        "localhost:5001/tenir/tenir:dev"
    );
    assert!(!settings.contains_key("TENIR_KIND_CLUSTER"), "{settings:?}");
    assert_eq!(
        settings["TENIR_REGISTRY_ENDPOINTS"],
        "localhost:5001=http://kind-registry:5000"
    );
}

#[test]
fn without_settings_the_keeper_gets_none_and_this_release_s_image() {
    let settings = keeper_settings(&objects(&install(&[])));
    assert_eq!(
        settings["TENIR_KEEPER_IMAGE"],
        format!("ghcr.io/tenir-dev/tenir:{}", env!("CARGO_PKG_VERSION")).as_str()
    );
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

/// Argo CD as `tenir install` applies it is Argo CD as a first build's
/// record holds it under `system/argo-cd/`, so the build takes Argo CD's
/// objects over unchanged, the retry limit of an empty cluster included. The
/// one difference is the images' registry: the record names the charter's,
/// and `tenir install`, which reads no charter, upstream's, by the same
/// digests.
#[test]
fn argo_cd_as_installed_is_argo_cd_as_a_first_build_records_it() {
    fn by_digest(value: &mut Value) {
        match value {
            Value::String(text) => {
                if let Some((_, digest)) = text.rsplit_once('@')
                    && digest.starts_with("sha256:")
                {
                    *text = digest.to_owned();
                }
            }
            Value::Array(items) => items.iter_mut().for_each(by_digest),
            Value::Object(map) => map.values_mut().for_each(by_digest),
            _ => {}
        }
    }
    fn identity(object: &Value) -> (String, String, String, String) {
        let field = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        (
            field(&object["apiVersion"]),
            field(&object["kind"]),
            field(&object["metadata"]["namespace"]),
            field(&object["metadata"]["name"]),
        )
    }
    let mut installed: Vec<Value> = objects(&install(&[]));
    installed.iter_mut().for_each(by_digest);
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/records/trees/building/platform/lab/system/argo-cd");
    let mut recorded = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        for mut object in serde_saphyr::from_multiple::<Value>(&text).unwrap() {
            if object.is_null() {
                continue;
            }
            by_digest(&mut object);
            let found = installed
                .iter()
                .find(|o| identity(o) == identity(&object))
                .unwrap_or_else(|| {
                    panic!(
                        "{}: {:?} is not installed",
                        path.display(),
                        identity(&object)
                    )
                });
            assert_eq!(
                found,
                &object,
                "{}: {:?}",
                path.display(),
                identity(&object)
            );
            recorded += 1;
        }
    }
    assert!(recorded > 50, "{recorded} objects under {}", dir.display());
}
