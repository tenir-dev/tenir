// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A placed model's objects, rendered from `models` in the platform file and
//! the charter of `fixtures/packs/models`. Every object is held to its kind:
//! Kubernetes' own through their types, KServe's and the router's through the
//! schemas that the `kserve` pack installs. Nothing here has run on a cluster.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use k8s_openapi::api::admissionregistration::v1::{
    ValidatingAdmissionPolicy, ValidatingAdmissionPolicyBinding,
};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{
    Namespace, PersistentVolumeClaim, PodSpec, ResourceQuota, Service, ServiceAccount,
};
use k8s_openapi::api::networking::v1::NetworkPolicy;
use k8s_openapi::api::policy::v1::PodDisruptionBudget;
use k8s_openapi::api::rbac::v1::{Role, RoleBinding};
use serde_json::{Value, json};
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, Generated, RenderError, model, model_door, model_fetch, render};
use tenir_record::model::{ModelPhase, ModelScaling, PlacedModel, Router};
use tenir_record::values::{ModelSource, Quantity};
use tenir_record::{Charter, Name, Platform, Snapshot, traffic};

const NAMESPACE: &str = "tenir-models-support";

fn lab() -> Name {
    Name::new("lab").unwrap()
}

fn fixture(path: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(path)
}

fn attempt(edit: impl Fn(&mut Platform, &mut Charter)) -> Result<Generated, Vec<RenderError>> {
    let (mut record, errors) = Snapshot::from_dir(&fixture("packs/models")).expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    let platform = record.platforms.get_mut(&lab()).unwrap();
    let charter = record.charters.get_mut(&lab()).unwrap();
    edit(platform, charter);
    // As the keeper leaves a model whose files are no longer fetched.
    for model in &mut platform.models {
        if charter.volume_size(&model.versions).is_none() {
            model.volume_size = None;
        }
    }
    let packs = Index::builtin().expect("the packs in packs/ load");
    render(&record, &lab(), &packs, &ArgoCd)
}

fn rendered(edit: impl Fn(&mut Platform, &mut Charter)) -> Generated {
    attempt(edit).unwrap_or_else(|e| panic!("{e:#?}"))
}

/// The one error of a render, as its file and its message.
fn refused(edit: impl Fn(&mut Platform, &mut Charter)) -> String {
    let errors = attempt(edit).expect_err("an error");
    let texts: BTreeSet<String> = errors.iter().map(ToString::to_string).collect();
    assert_eq!(texts.len(), 1, "{texts:#?}");
    texts.into_iter().next().unwrap()
}

/// The files of the models alone.
fn of_models(mut tree: Generated) -> Generated {
    tree.files.retain(|path, _| {
        let path = path.to_string();
        path.contains("/system/tenir-models-") || path.contains("/models/support/")
    });
    tree
}

fn objects(tree: &Generated) -> Vec<Value> {
    tree.files
        .iter()
        .filter(|(path, _)| path.to_string().ends_with(".yaml"))
        .flat_map(|(_, bytes)| {
            serde_saphyr::from_multiple::<Value>(std::str::from_utf8(bytes).unwrap()).unwrap()
        })
        .collect()
}

fn object(tree: &Generated, kind: &str, name: &str) -> Value {
    objects(tree)
        .into_iter()
        .find(|o| {
            o["kind"] == kind
                && o["metadata"]["name"] == name
                && (kind == "Namespace" || o["metadata"]["namespace"] == NAMESPACE)
        })
        .unwrap_or_else(|| panic!("no {kind} {name}"))
}

fn pod(tree: &Generated, name: &str) -> Value {
    object(tree, "LLMInferenceService", name)["spec"]["template"].clone()
}

/// By what a list of `field` merges in a pod, or none when a list there takes
/// the place of the other.
fn merge_key(field: &str) -> Option<&'static str> {
    match field {
        "containers" | "initContainers" | "volumes" | "env" => Some("name"),
        "volumeMounts" => Some("mountPath"),
        "ports" => Some("containerPort"),
        _ => None,
    }
}

/// `over` merged into `base` as KServe merges a pod: a strategic merge.
fn merge(base: &mut Value, over: &Value, field: &str) {
    match (base, over) {
        // What a volume is made of takes the place of what it was made of.
        (Value::Object(base), Value::Object(over)) if field != "emptyDir" => {
            for (name, value) in over {
                merge(base.entry(name).or_insert(Value::Null), value, name);
            }
        }
        (Value::Array(base), Value::Array(over)) if merge_key(field).is_some() => {
            let key = merge_key(field).unwrap();
            for item in over {
                match base.iter_mut().find(|b| b[key] == item[key]) {
                    Some(same) => merge(same, item, ""),
                    None => base.push(item.clone()),
                }
            }
        }
        (base, over) => *base = over.clone(),
    }
}

/// The pod that KServe makes of a version: its preset, with what Tenir
/// renders over it.
fn merged(tree: &Generated, name: &str) -> Value {
    let packs = Index::builtin().unwrap();
    let preset: Value =
        serde_saphyr::from_str(packs.file("kserve", "upstream/preset.yaml").unwrap()).unwrap();
    let mut merged = preset["spec"]["template"].clone();
    merge(&mut merged, &pod(tree, name), "");
    merged
}

fn texts(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect()
}

/// The smallest model on the smallest charter: one copy on one GPU, whose
/// files KServe fetches into the pod.
fn smallest(platform: &mut Platform, charter: &mut Charter) {
    let text =
        std::fs::read_to_string(fixture("records/charters/valid/models-smallest.yaml")).unwrap();
    *charter = tenir_record::from_yaml(&text).unwrap();
    platform.models.truncate(1);
    let model = &mut platform.models[0];
    model.versions.truncate(1);
    model.versions[0].replicas = 1;
    model.versions[0].weight = 100;
    model.versions[0].phase = ModelPhase::Serving;
}

/// [`smallest`] with four GPUs: from two copies to three follow the callers, and
/// the platform has what scales them.
fn scaled(platform: &mut Platform, charter: &mut Charter) {
    smallest(platform, charter);
    let model = &mut platform.models[0];
    model.versions[0].replicas = 3;
    model.scaling = Some(ModelScaling {
        least: 2,
        calls_per_copy: 12,
    });
    for pack in ["prometheus", "keda"] {
        if platform.component(pack).is_none() {
            let version = Index::builtin()
                .unwrap()
                .get(pack)
                .unwrap()
                .pin
                .version()
                .to_owned();
            let component = format!(
                "{{ name: {pack}, pack: {pack}, version: {version}, reason: Models need it. }}"
            );
            platform
                .components
                .push(serde_saphyr::from_str(&component).unwrap());
        }
    }
}

/// One version with one copy, fetched by KServe into its pod.
#[test]
fn the_smallest_model() {
    insta::assert_snapshot!(of_models(rendered(smallest)).to_text());
}

/// Two versions of one model at once, the second with everything a version
/// can have, and another model; all fetched into volumes.
#[test]
fn two_versions_at_once_and_a_second_model() {
    insta::assert_snapshot!(of_models(rendered(|_, _| {})).to_text());
}

#[test]
fn the_files_of_a_model() {
    let paths: Vec<String> = of_models(rendered(|_, _| {}))
        .files
        .keys()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        paths,
        [
            "platform/lab/system/tenir-models-support/fetch.yaml",
            "platform/lab/system/tenir-models-support/keeper-fetch.yaml",
            "platform/lab/system/tenir-models-support/keeper-proof.yaml",
            "platform/lab/system/tenir-models-support/models.yaml",
            "platform/lab/system/tenir-models-support/proof.yaml",
            "platform/lab/models/support/support-assistant/5e4673b0-router.yaml",
            "platform/lab/models/support/support-assistant/5e4673b0-server.yaml",
            "platform/lab/models/support/support-assistant/checkpoints.yaml",
            "platform/lab/models/support/support-assistant/fa78ff25-router.yaml",
            "platform/lab/models/support/support-assistant/fa78ff25-server.yaml",
            "platform/lab/models/support/triage/9667cf89-router.yaml",
            "platform/lab/models/support/triage/9667cf89-server.yaml",
            "platform/lab/models/support/triage/checkpoints.yaml",
        ]
    );
}

/// Without KServe and the door, or without a model, nothing of one is
/// rendered.
#[test]
fn nothing_without_what_serves_models_and_nothing_without_a_model() {
    let without = rendered(|platform, _| {
        platform
            .components
            .retain(|c| !["kserve", "model-door"].contains(&c.pack.as_str()));
    });
    assert!(of_models(without).files.is_empty());
    let none = rendered(|platform, _| platform.models.clear());
    assert!(of_models(none).files.is_empty());
}

/// On a cluster that had KServe and cert-manager, neither is a component:
/// the models are the same. Tenir's own KServe alone gets rights in the
/// models' namespace from Tenir.
#[test]
fn a_model_on_the_cluster_s_own_kserve() {
    let own = rendered(|_, _| {});
    let adopted = rendered(|platform, _| {
        platform
            .components
            .retain(|c| !["kserve", "cert-manager"].contains(&c.pack.as_str()));
    });
    let path = |part: &str| {
        let has = |tree: &Generated| {
            tree.files
                .iter()
                .filter(|(path, _)| path.to_string().contains(part))
                .map(|(path, bytes)| (path.to_string(), bytes.clone()))
                .collect::<Vec<_>>()
        };
        (has(&own), has(&adopted))
    };
    for same in ["/models/support/", "/models/door/"] {
        let (own, adopted) = path(same);
        assert_eq!(own, adopted, "{same}");
        assert!(!own.is_empty(), "{same}");
    }
    let bindings = |tree: &Generated| -> BTreeSet<String> {
        objects(tree)
            .iter()
            .filter(|o| o["kind"] == "RoleBinding" && o["metadata"]["namespace"] == NAMESPACE)
            .map(|o| o["metadata"]["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let more: Vec<String> = bindings(&own)
        .difference(&bindings(&adopted))
        .cloned()
        .collect();
    assert_eq!(more, ["tenir-kserve-models"]);
}

/// The door finds every version's router and pods under the names it calls,
/// at the ports it calls, and every class it names has its objective.
#[test]
fn the_door_calls_what_is_there() {
    let tree = rendered(|_, _| {});
    let routes = objects(&tree)
        .into_iter()
        .find(|o| {
            o["metadata"]["name"] == model_door::ROUTES_CONFIG_MAP && o["kind"] == "ConfigMap"
        })
        .unwrap();
    let text = routes["data"][model_door::CLUSTERS_FILE].as_str().unwrap();
    let clusters: Value = serde_saphyr::from_str(text).unwrap();
    /// Every address in a value, with its port.
    fn addresses(value: &Value, found: &mut BTreeSet<(String, u64)>) {
        if let (Some(host), Some(port)) = (value["address"].as_str(), value["port_value"].as_u64())
        {
            found.insert((host.to_owned(), port));
        }
        match value {
            Value::Array(items) => items.iter().for_each(|v| addresses(v, found)),
            Value::Object(fields) => fields.values().for_each(|v| addresses(v, found)),
            _ => {}
        }
    }
    let mut called = BTreeSet::new();
    addresses(&clusters, &mut called);
    called.retain(|(host, _)| host.contains("tenir-models"));
    assert_eq!(called.len(), 6, "a router and pods for each of 3 versions");
    for (host, port) in called {
        let name = host
            .strip_suffix(&format!(".{NAMESPACE}.svc"))
            .unwrap_or_else(|| panic!("{host}"));
        let service = object(&tree, "Service", name);
        assert_eq!(service["spec"]["clusterIP"], "None", "{host}");
        assert!(
            service["spec"]["ports"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["port"] == port),
            "{host}:{port}"
        );
    }
    let routes = routes["data"][model_door::ROUTES_FILE].as_str().unwrap();
    for version in ["5e4673b0", "fa78ff25"] {
        assert!(routes.contains(&format!(
            "support-assistant-{version}-%REQ({})%",
            model_door::CLASS_HEADER
        )));
        for (class, priority) in [("chat", 100), ("documents", 90), ("batch", -10)] {
            let name = format!("support-assistant-{version}-{class}");
            let objective = object(&tree, "InferenceObjective", &name);
            assert_eq!(objective["spec"]["priority"], priority);
            assert_eq!(
                objective["spec"]["poolRef"]["name"],
                format!("support-assistant-{version}")
            );
        }
    }
    let account = object(&tree, "ServiceAccount", model_door::PROOF_ACCOUNT);
    let bound = objects(&tree).into_iter().any(|o| {
        o["subjects"].as_array().is_some_and(|s| {
            s.iter()
                .any(|s| s["name"] == account["metadata"]["name"] && s["namespace"] == NAMESPACE)
        })
    });
    assert!(!bound, "the proof's account has no right");
}

#[test]
fn the_server_starts_with_what_its_version_says() {
    let tree = rendered(|_, _| {});
    let common = [
        "--max-model-len=131072",
        "--gpu-memory-utilization=0.92",
        "--max-num-batched-tokens=8192",
        "--load-format=safetensors",
        "--enable-prefix-caching",
        "--enable-force-include-usage",
    ];
    let plain = pod(&tree, "support-assistant-5e4673b0");
    assert_eq!(texts(&plain["containers"][0]["args"]), common);
    let full = pod(&tree, "support-assistant-fa78ff25");
    let mut expected = common.to_vec();
    expected.extend([
        "--kv-cache-dtype=fp8",
        "--speculative-config.method=mtp",
        "--speculative-config.num_speculative_tokens=1",
    ]);
    assert_eq!(texts(&full["containers"][0]["args"]), expected);
    let services: Vec<Value> = objects(&tree)
        .into_iter()
        .filter(|o| o["kind"] == "LLMInferenceService")
        .collect();
    assert_eq!(services.len(), 3);
    for service in &services {
        assert!(service["spec"]["router"].is_null());
        assert!(!service.to_string().contains("trust-remote-code"));
        let env = &service["spec"]["template"]["containers"][0]["env"];
        for set in ["HF_HUB_OFFLINE", "VLLM_NO_USAGE_STATS"] {
            assert!(
                env.as_array()
                    .unwrap()
                    .contains(&json!({ "name": set, "value": "1" }))
            );
        }
    }
    let tier = |name: &str| {
        object(&tree, "LLMInferenceService", name)["spec"]["kvCacheOffloading"].clone()
    };
    assert_eq!(tier("support-assistant-fa78ff25"), json!({ "cpu": "60Gi" }));
    assert!(tier("support-assistant-5e4673b0").is_null());
}

/// A pod goes only where its GPU is, and a restart needs no GPU more than
/// the version has.
#[test]
fn a_server_is_never_without_its_gpu() {
    let tree = rendered(|platform, _| platform.models[1].versions[0].gpu.count = 4);
    let small = pod(&tree, "triage-9667cf89");
    assert_eq!(
        small["nodeSelector"],
        json!({ "cloud.google.com/gke-accelerator": "nvidia-l4", "pool": "small-models" })
    );
    let main = &small["containers"][0];
    assert_eq!(
        main["resources"],
        json!({
            "requests": { "cpu": "30", "memory": "200Gi", "nvidia.com/gpu": "4" },
            "limits": { "memory": "200Gi", "nvidia.com/gpu": "4" },
        })
    );
    assert!(texts(&main["args"]).contains(&"--tensor-parallel-size=4"));
    for object in objects(&tree) {
        if object["kind"] == "LLMInferenceService" {
            assert_eq!(
                object["spec"]["rolloutStrategy"],
                json!({ "maxSurge": 0, "maxUnavailable": 1 })
            );
        }
    }
    let kept: BTreeSet<String> = objects(&tree)
        .iter()
        .filter(|o| o["kind"] == "PodDisruptionBudget" && o["metadata"]["namespace"] == NAMESPACE)
        .map(|o| o["metadata"]["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        kept.into_iter().collect::<Vec<_>>(),
        ["support-assistant-5e4673b0", "support-assistant-fa78ff25"],
        "a version with one copy has none"
    );
}

/// The quota holds the team's GPUs in servers of one GPU each, their routers
/// twice over, and one fetch.
#[test]
fn the_quota_is_the_charter_s_share() {
    let tree = rendered(|_, _| {});
    let hard = object(&tree, "ResourceQuota", "tenir-models")["spec"]["hard"].clone();
    // 6 GPUs with 20 CPUs and 200Gi each, 4 with 7.5 CPUs and 50Gi, 20
    // routers, a fetch and a proof.
    assert_eq!(
        hard,
        json!({
            "pods": "32",
            "requests.nvidia.com/gpu": "10",
            "requests.cpu": format!("{}m", (150 + 20 / 2 + 1) * 1_000 + 1_100),
            "requests.memory": format!("{}Mi", (1_400 + 20 + 4 + 8) * 1_024 + 256),
            "limits.memory": format!("{}Mi", (1_400 + 20 * 4 + 4 + 8) * 1_024 + 256),
        })
    );
    // Another version changes nothing of it.
    let one = rendered(|platform, _| platform.models.truncate(1));
    assert_eq!(
        object(&one, "ResourceQuota", "tenir-models")["spec"]["hard"],
        hard
    );
    // The fetch that it holds is the one that the keeper starts.
    assert_eq!(
        fetch()["spec"]["template"]["spec"]["containers"][0]["resources"],
        json!({ "requests": { "cpu": "1", "memory": "4Gi" }, "limits": { "memory": "4Gi" } })
    );
    // The quota refuses a pod that says nothing of one of these.
    for object in objects(&of_models(tree)) {
        let pod = &object["spec"]["template"];
        let pod = if object["kind"] == "Deployment" {
            &pod["spec"]
        } else {
            pod
        };
        for containers in ["containers", "initContainers"] {
            for container in pod[containers].as_array().into_iter().flatten() {
                let resources = &container["resources"];
                assert!(resources["requests"]["cpu"].is_string(), "{container}");
                assert!(resources["requests"]["memory"].is_string(), "{container}");
                assert!(resources["limits"]["memory"].is_string(), "{container}");
            }
        }
    }
}

/// With a class of volumes a checkpoint is fetched once, elsewhere: the
/// server waits for it, mounts it and reaches nothing.
#[test]
fn a_server_on_a_volume_reaches_nothing() {
    let tree = rendered(|_, _| {});
    let name = "support-assistant-fa78ff25";
    let service = object(&tree, "LLMInferenceService", name);
    assert_eq!(
        service["spec"]["model"],
        json!({ "uri": "pvc://support-assistant-checkpoints/9c925d64d727", "name": "support-assistant" })
    );
    assert!(service["metadata"]["annotations"]["serving.kserve.io/secretName"].is_null());
    let wait = &service["spec"]["template"]["initContainers"][0];
    assert!(wait["command"][2].as_str().unwrap().contains(&format!(
        "[ -e /checkpoints/9c925d64d727/{} ]",
        model::FETCH_DONE
    )));
    assert_eq!(wait["volumeMounts"][0]["readOnly"], true);
    assert_eq!(
        object(&tree, "NetworkPolicy", name)["spec"]["egress"],
        json!([])
    );
    let claim = object(
        &tree,
        "PersistentVolumeClaim",
        "support-assistant-checkpoints",
    );
    assert_eq!(
        claim["spec"],
        json!({
            "accessModes": ["ReadWriteMany"],
            "storageClassName": "standard-rwx",
            // Twice the 96Gi of four of the smaller GPUs.
            "resources": { "requests": { "storage": format!("{}Gi", 2 * 96) } },
        })
    );
    // An object store has no commit to name the folder by.
    let stored = object(&tree, "LLMInferenceService", "triage-9667cf89");
    let folder =
        model::checkpoint_folder(&ModelSource::parse("s3://acme-models/triage-small").unwrap());
    assert_eq!(
        stored["spec"]["model"]["uri"],
        format!("pvc://triage-checkpoints/{}", folder.unwrap())
    );
}

/// What waits for the files ends once they are there, and at once when its pod
/// is stopped.
#[test]
fn the_wait_for_a_checkpoint_ends() {
    let tree = rendered(|_, _| {});
    let wait = &pod(&tree, "support-assistant-fa78ff25")["initContainers"][0];
    let command = texts(&wait["command"]);
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join(model::FETCH_DONE);
    let script = command[2].replace(
        &format!("/checkpoints/9c925d64d727/{}", model::FETCH_DONE),
        file.to_str().unwrap(),
    );
    let run = || {
        Command::new(command[0])
            .args([command[1], &script])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    };
    let mut waiting = run();
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        waiting.try_wait().unwrap().is_none(),
        "nothing is there yet"
    );
    let stopped = Instant::now();
    let sent = Command::new("kill")
        .args(["-TERM", &waiting.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    // By its own word: the first process of a container has no other end.
    assert_eq!(waiting.wait().unwrap().code(), Some(143));
    // Its five seconds of sleep would take four more.
    assert!(stopped.elapsed() < Duration::from_secs(3));

    std::fs::write(&file, "").unwrap();
    assert!(run().wait().unwrap().success());
}

/// The keeper reads the logs of a team's models wherever their files come
/// from, since it says why a server did not come up, and does nothing else by
/// that right.
#[test]
fn the_keeper_may_read_why_a_server_did_not_come_up() {
    for class in [true, false] {
        let tree = rendered(|_, charter| {
            if !class {
                charter.checkpoints.as_mut().unwrap().storage_class = None;
            }
        });
        let role = object(&tree, "Role", "tenir-keeper-logs");
        let logs = json!([{ "apiGroups": [""], "resources": ["pods/log"], "verbs": ["get"] }]);
        assert_eq!(role["rules"], logs);
        let binding = object(&tree, "RoleBinding", "tenir-keeper-logs");
        assert_eq!(binding["roleRef"]["name"], "tenir-keeper-logs");
        let keeper = json!([{ "kind": "ServiceAccount", "name": "tenir-keeper", "namespace": "tenir-system" }]);
        assert_eq!(binding["subjects"], keeper);
    }
}

/// Without one, KServe fetches the files into each pod, and only those that
/// are data.
#[test]
fn a_server_without_a_volume_fetches_its_files() {
    let tree = rendered(|_, charter| {
        charter.checkpoints.as_mut().unwrap().storage_class = None;
    });
    let name = "support-assistant-fa78ff25";
    let service = object(&tree, "LLMInferenceService", name);
    assert_eq!(
        service["spec"]["model"]["uri"],
        "hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5"
    );
    assert_eq!(
        service["metadata"]["annotations"]["serving.kserve.io/secretName"],
        "hf-token"
    );
    let fetch = &service["spec"]["template"]["initContainers"][0];
    assert_eq!(fetch["name"], "storage-initializer");
    let patterns: Vec<String> =
        serde_json::from_str(fetch["env"][0]["value"].as_str().unwrap()).unwrap();
    assert_eq!(patterns, model::FETCHED_FILES);
    assert_eq!(
        object(&tree, "NetworkPolicy", name)["spec"]["egress"],
        json!([
            { "ports": [{ "protocol": "UDP", "port": 53 }, { "protocol": "TCP", "port": 53 }] },
            { "ports": [{ "protocol": "TCP", "port": 443 }] },
        ])
    );
    assert!(
        !objects(&tree).iter().any(
            |o| o["kind"] == "PersistentVolumeClaim" && o["metadata"]["namespace"] == NAMESPACE
        )
    );
}

/// A volume of the team's own is mounted as it is, whatever the charter says
/// of volumes: nothing fetches, and nothing waits.
#[test]
fn a_volume_of_the_team_s_own_is_mounted_as_it_is() {
    let own = |platform: &mut Platform| {
        platform.models.truncate(1);
        platform.models[0].versions.truncate(1);
        platform.models[0].versions[0].source =
            ModelSource::parse("pvc://acme-models/qwen3-8b").unwrap();
    };
    for class in [true, false] {
        let tree = of_models(rendered(|platform, charter| {
            own(platform);
            if !class {
                charter.checkpoints = None;
            }
        }));
        let name = "support-assistant-5e4673b0";
        assert_eq!(
            object(&tree, "LLMInferenceService", name)["spec"]["model"]["uri"],
            "pvc://acme-models/qwen3-8b"
        );
        assert!(pod(&tree, name)["initContainers"].is_null());
        assert_eq!(
            object(&tree, "NetworkPolicy", name)["spec"]["egress"],
            json!([])
        );
        assert!(!tree.to_text().contains("PersistentVolumeClaim"));
    }
}

/// Who reaches a server and its router: the door, the router its server, and
/// the Prometheus that the charter names in the cluster.
#[test]
fn only_the_door_the_router_and_prometheus_come_in() {
    let peers = |tree: &Generated, name: &str| -> Vec<Value> {
        object(tree, "NetworkPolicy", name)["spec"]["ingress"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|rule| {
                assert!(!rule["ports"].as_array().unwrap().is_empty());
                rule["from"]
                    .as_array()
                    .expect("nobody is let in unnamed")
                    .clone()
            })
            .collect()
    };
    let door = json!({
        "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "tenir-models" } },
        "podSelector": { "matchLabels": { "app.kubernetes.io/name": "door" } },
    });
    let router = |name: &str| json!({ "podSelector": { "matchLabels": { "app.kubernetes.io/name": name } } });
    let monitoring = json!({
        "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "monitoring" } },
        "podSelector": { "matchLabels": { "app.kubernetes.io/name": "prometheus" } },
    });
    let at = |address: Option<&str>| {
        rendered(|_, charter| {
            charter.must_reuse.prometheus =
                address.map(|a| tenir_record::values::PrometheusAddress::parse(a).unwrap());
        })
    };
    let tree = rendered(|_, _| {});
    assert_eq!(
        peers(&tree, "triage-9667cf89"),
        [
            door.clone(),
            router("triage-9667cf89-router"),
            monitoring.clone()
        ]
    );
    assert_eq!(
        peers(&tree, "triage-9667cf89-router"),
        [door.clone(), monitoring.clone()]
    );
    for address in [
        "http://prometheus.monitoring:9090",
        "http://prometheus.monitoring.svc.cluster.local:9090/prometheus",
    ] {
        assert_eq!(
            peers(&at(Some(address)), "triage-9667cf89-router"),
            [door.clone(), monitoring.clone()],
            "{address}"
        );
    }
    // One that is no Service of the cluster is no peer that a policy can name.
    for address in [
        None,
        Some("https://prometheus.acme.example"),
        Some("http://prometheus:9090"),
        Some("http://10.0.0.7:9090"),
    ] {
        assert_eq!(
            peers(&at(address), "triage-9667cf89-router"),
            std::slice::from_ref(&door),
            "{address:?}"
        );
    }
}

/// A router asks the API server which pods there are and reads their numbers,
/// and calls nothing else.
#[test]
fn a_router_reaches_the_api_server_and_its_own_pods() {
    let tree = rendered(|_, _| {});
    let policy = object(&tree, "NetworkPolicy", "triage-9667cf89-router");
    assert_eq!(policy["spec"]["policyTypes"], json!(["Ingress", "Egress"]));
    let servers = object(&tree, "NetworkPolicy", "triage-9667cf89")["spec"]["podSelector"].clone();
    assert_eq!(
        policy["spec"]["egress"],
        json!([
            {
                "to": [
                    {
                        "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "kube-system" } },
                        "podSelector": { "matchExpressions": [{
                            "key": "k8s-app",
                            "operator": "In",
                            "values": ["kube-dns", "node-local-dns"],
                        }] },
                    },
                    { "ipBlock": { "cidr": "169.254.0.0/16" } },
                ],
                "ports": [{ "protocol": "UDP", "port": 53 }, { "protocol": "TCP", "port": 53 }],
            },
            { "ports": [{ "protocol": "TCP", "port": 443 }, { "protocol": "TCP", "port": 6443 }] },
            { "to": [{ "podSelector": servers }], "ports": [{ "protocol": "TCP", "port": 8000 }] },
        ])
    );
    let deployment = object(&tree, "Deployment", "triage-9667cf89-router");
    let args = &deployment["spec"]["template"]["spec"]["containers"][0]["args"];
    for off in ["--enable-pprof=false", "--tracing=false"] {
        assert!(texts(args).contains(&off), "{off}");
    }
}

#[test]
fn a_router_has_its_profile() {
    let tree = rendered(|_, _| {});
    let profile = |name: &str| -> Value {
        let deployment = object(&tree, "Deployment", name);
        let args = &deployment["spec"]["template"]["spec"]["containers"][0]["args"];
        let text = texts(args)
            .into_iter()
            .find_map(|a| a.strip_prefix("--config-text="))
            .unwrap()
            .to_owned();
        serde_saphyr::from_str(&text).unwrap()
    };
    let one = |plugins: Value, steps: Value| {
        json!({
            "apiVersion": "llm-d.ai/v1alpha1",
            "kind": "EndpointPickerConfig",
            "plugins": plugins,
            "schedulingProfiles": [{ "name": "default", "plugins": steps }],
        })
    };
    assert_eq!(
        profile("support-assistant-5e4673b0-router"),
        one(
            json!([{ "type": "single-profile-handler" }, { "type": "random-picker" }]),
            json!([{ "pluginRef": "random-picker" }]),
        )
    );
    // The `default` case of KServe v0.21.0's `schedulerConfigText`.
    assert_eq!(
        profile("support-assistant-fa78ff25-router"),
        one(
            json!([
                { "type": "single-profile-handler" },
                { "type": "queue-scorer" },
                { "type": "kv-cache-utilization-scorer" },
                { "type": "prefix-cache-scorer" },
                { "type": "no-hit-lru-scorer" },
                { "type": "max-score-picker" },
            ]),
            json!([
                { "pluginRef": "queue-scorer", "weight": 2 },
                { "pluginRef": "kv-cache-utilization-scorer", "weight": 2 },
                { "pluginRef": "prefix-cache-scorer", "weight": 3 },
                { "pluginRef": "no-hit-lru-scorer", "weight": 2 },
                { "pluginRef": "max-score-picker" },
            ]),
        )
    );
}

/// The server's `/dev/shm`, as the pod that KServe makes has it.
fn shared_memory(tree: &Generated, name: &str) -> Value {
    let pod = merged(tree, name);
    let mounts: Vec<&Value> = pod["containers"][0]["volumeMounts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["mountPath"] == "/dev/shm")
        .collect();
    assert_eq!(mounts.len(), 1);
    let volumes: Vec<&Value> = pod["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["name"] == mounts[0]["name"])
        .collect();
    assert_eq!(volumes.len(), 1);
    volumes[0]["emptyDir"].clone()
}

/// vLLM writes the whole tier into a file of `/dev/shm` when it starts.
#[test]
fn a_cpu_tier_has_its_room() {
    let tree = rendered(|_, _| {});
    assert_eq!(
        shared_memory(&tree, "support-assistant-5e4673b0"),
        json!({ "medium": "Memory", "sizeLimit": "1Gi" }),
        "the preset's own"
    );
    assert_eq!(
        shared_memory(&tree, "support-assistant-fa78ff25"),
        json!({ "medium": "Memory", "sizeLimit": "61Gi" })
    );
    let tier = |tier: &str, memory: &str| {
        attempt(|platform, charter| {
            platform.models[0].versions[1].cpu_tier = Some(Quantity::parse(tier).unwrap());
            let gpu = charter
                .gpus
                .get_mut(&Name::new("nvidia-h100-80gb").unwrap())
                .unwrap();
            gpu.memory_per_gpu = Quantity::parse(memory).unwrap();
        })
        .map(|tree| {
            let name = "support-assistant-fa78ff25";
            let offloaded = object(&tree, "LLMInferenceService", name)["spec"]["kvCacheOffloading"]
                ["cpu"]
                .clone();
            (offloaded, shared_memory(&tree, name)["sizeLimit"].clone())
        })
        .map_err(|errors| {
            let texts: BTreeSet<String> = errors.iter().map(ToString::to_string).collect();
            texts.into_iter().collect::<Vec<_>>().join("\n")
        })
    };
    // The most that fits, and amounts that Kubernetes writes another way.
    assert_eq!(tier("182Gi", "200Gi"), Ok((json!("182Gi"), json!("183Gi"))));
    assert_eq!(tier("61440Mi", "200Gi"), Ok((json!("60Gi"), json!("61Gi"))));
    assert_eq!(
        tier("60G", "200Gi"),
        Ok((json!("57221Mi"), json!("58245Mi")))
    );
    let at = "platform/lab/platform.yaml: models[0].versions[1]";
    assert_eq!(
        tier("183Gi", "200Gi"),
        Err(format!(
            "{at}: cpuTier is 183Gi, and may be 182Gi at most: one copy has 200Gi of memory in all, by the charter's memoryPerGpu, and the engine needs 18Gi of it"
        ))
    );
    assert_eq!(
        tier("1Gi", "16Gi"),
        Err(format!(
            "{at}: cpuTier is 1Gi, and there is no room for one: one copy has 16Gi of memory in all, by the charter's memoryPerGpu, and the engine needs 17Gi of it"
        ))
    );
}

/// A server that was killed leaves its tier's file behind, and the next one in
/// the same pod has no room beside it.
#[test]
fn a_cpu_tier_is_removed_before_the_next_start() {
    let tree = rendered(|_, _| {});
    let hooks = |name: &str| merged(&tree, name)["containers"][0]["lifecycle"].clone();
    let with = hooks("support-assistant-fa78ff25");
    assert_eq!(
        with["postStart"]["exec"]["command"],
        json!(["/bin/sh", "-c", "rm -f /dev/shm/vllm_offload_*"])
    );
    let own = json!(["/bin/sleep", "15"]);
    assert_eq!(with["preStop"]["exec"]["command"], own, "the preset's own");
    let without = hooks("support-assistant-5e4673b0");
    assert_eq!(without["postStart"], json!(null));
    assert_eq!(without["preStop"]["exec"]["command"], own);
}

/// What is frozen is not kept for the ten minutes that a stopping pod has.
#[test]
fn a_frozen_server_or_router_goes_at_once() {
    let tree = rendered(|_, _| {});
    let pod = merged(&tree, "triage-9667cf89");
    assert_eq!(pod["terminationGracePeriodSeconds"], 605);
    let probe = &pod["containers"][0]["livenessProbe"];
    assert_eq!(probe["terminationGracePeriodSeconds"], 30);
    assert_eq!(probe["httpGet"]["path"], "/health", "the preset's own");
    assert_eq!(probe["failureThreshold"], 10);
    let probe = &pod["containers"][0]["startupProbe"];
    assert_eq!(probe["terminationGracePeriodSeconds"], 30);
    assert_eq!(probe["httpGet"]["path"], "/health", "the preset's own");
    let deployment = object(&tree, "Deployment", "triage-9667cf89-router");
    let probe = &deployment["spec"]["template"]["spec"]["containers"][0]["livenessProbe"];
    assert_eq!(probe["terminationGracePeriodSeconds"], 30);
    assert_eq!(probe["grpc"]["service"], "liveness");
}

/// What Kubernetes refuses of a label's or an annotation's key.
fn key_is_wrong(key: &str) -> bool {
    let (prefix, name) = match key.split_once('/') {
        Some((prefix, name)) => (Some(prefix), name),
        None => (None, key),
    };
    prefix.is_some_and(|prefix| !subdomain(prefix)) || name.is_empty() || !label_value(name)
}

/// A label's value: at most 63 characters, or none.
fn label_value(value: &str) -> bool {
    let rule = regex::Regex::new("^(([A-Za-z0-9][-A-Za-z0-9_.]*)?[A-Za-z0-9])?$").unwrap();
    value.len() <= 63 && rule.is_match(value)
}

fn subdomain(name: &str) -> bool {
    let rule =
        regex::Regex::new("^[a-z0-9]([-a-z0-9]*[a-z0-9])?(\\.[a-z0-9]([-a-z0-9]*[a-z0-9])?)*$")
            .unwrap();
    name.len() <= 253 && rule.is_match(name)
}

/// The labels and annotations anywhere in `value` that Kubernetes refuses.
fn wrong_labels(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Array(items) => items.iter().for_each(|v| wrong_labels(v, found)),
        Value::Object(fields) => {
            for (field, value) in fields {
                let labels = ["labels", "matchLabels", "nodeSelector"].contains(&field.as_str())
                    || field == "selector" && value.get("matchLabels").is_none();
                if labels || field == "annotations" {
                    for (key, value) in value.as_object().unwrap() {
                        let value = value.as_str().unwrap();
                        if key_is_wrong(key) || labels && !label_value(value) {
                            found.push(format!("{field}: {key}: {value}"));
                        }
                    }
                } else {
                    wrong_labels(value, found);
                }
            }
        }
        _ => {}
    }
}

/// The longest names that the record allows give names and labels that
/// Kubernetes takes.
#[test]
fn the_longest_names_fit() {
    let long = |length: usize| Name::new("n".repeat(length)).unwrap();
    let team = long(tenir_record::model::TEAM_NAME_MAX);
    let tree = rendered(|platform, charter| {
        platform.models.truncate(1);
        let model = &mut platform.models[0];
        model.team = team.clone();
        model.name = long(tenir_record::model::NAME_MAX);
        model.classes[0].name = long(traffic::CLASS_NAME_MAX);
        let support = charter
            .allocations
            .remove(&Name::new("support").unwrap())
            .unwrap();
        charter.allocations.insert(team.clone(), support);
    });
    let mut of_the_model = tree;
    of_the_model.files.retain(|path, _| {
        let path = path.to_string();
        path.contains("/system/tenir-models-") || path.contains("/lab/models/")
    });
    let objects = objects(&of_the_model);
    let of_team = |o: &&Value| o["metadata"]["labels"]["tenir.dev/team"] == team.as_str();
    assert!(objects.iter().filter(of_team).count() > 20);
    for object in &objects {
        let (kind, name) = (
            object["kind"].as_str().unwrap(),
            object["metadata"]["name"].as_str().unwrap(),
        );
        // The names that become a label or a name in DNS are the shorter.
        let short = ["Namespace", "Service", "Deployment", "LLMInferenceService"].contains(&kind);
        assert!(subdomain(name), "{kind} {name}");
        assert!(
            !short || name.len() <= 63 && !name.contains('.'),
            "{kind} {name}"
        );
        let mut found = Vec::new();
        wrong_labels(object, &mut found);
        assert!(found.is_empty(), "{kind} {name}: {found:#?}");
    }
}

#[test]
fn a_label_that_kubernetes_refuses_is_found() {
    let wrong = |labels: Value| {
        let mut found = Vec::new();
        wrong_labels(
            &json!({ "spec": [{ "metadata": { "labels": labels } }] }),
            &mut found,
        );
        !found.is_empty()
    };
    assert!(!wrong(json!({ "tenir.dev/team": "n".repeat(63), "a": "" })));
    for labels in [
        json!({ "tenir.dev/team": "n".repeat(64) }),
        json!({ "tenir.dev/team": "a/b" }),
        json!({ "tenir.dev/team": "-a" }),
        json!({ "n".repeat(64): "a" }),
        json!({ "Tenir.dev/team": "a" }),
        json!({ "tenir.dev/": "a" }),
    ] {
        assert!(wrong(labels.clone()), "{labels}");
    }
}

#[test]
fn what_cannot_be_rendered_says_why() {
    let version =
        |platform: &mut Platform, edit: &dyn Fn(&mut PlacedModel)| edit(&mut platform.models[0]);
    assert_eq!(
        refused(|p, _| version(p, &|m| m.versions[0].router = Router::Precise)),
        "platform/lab/platform.yaml: models[0].versions[0]: this release has no precise router: write blind or cacheAware"
    );
    assert_eq!(
        refused(|p, _| version(p, &|m| m.versions[1].gpu.count = 2)),
        "platform/lab/platform.yaml: models[0].versions[1]: one copy has 2 GPUs of the type nvidia-h100-80gb, and a node has 1"
    );
    assert_eq!(
        refused(|p, _| version(p, &|m| {
            m.versions[1].gpu.kind = Name::new("nvidia-a100").unwrap();
        })),
        "platform/lab/platform.yaml: models[0].versions[1].gpu: the charter does not say what nvidia-a100 is"
    );
    assert_eq!(
        refused(|_, c| {
            c.allocations.clear();
        }),
        "charter/lab.yaml: allocations: support has models and no GPU"
    );
}

/// Room for what a stopping door still waits for.
#[test]
fn a_stopping_pod_outlasts_the_door_s_answers() {
    let tree = rendered(|_, _| {});
    let grace = |pod: &Value| pod["terminationGracePeriodSeconds"].as_u64().unwrap();
    let server = grace(&pod(&tree, "triage-9667cf89"));
    let router =
        grace(&object(&tree, "Deployment", "triage-9667cf89-router")["spec"]["template"]["spec"]);
    assert_eq!((server, router), (605, 605));
    assert!(server > model_door::STOP_MOST_SECONDS);
}

/// The object as its type reads it and writes it again: a field that the
/// type does not have is lost.
fn again<T: serde::de::DeserializeOwned + serde::Serialize>(object: &Value) -> Value {
    serde_json::to_value(serde_json::from_value::<T>(object.clone()).unwrap()).unwrap()
}

/// Every field of `object` is in `read`. Kubernetes leaves out what is empty.
fn within(object: &Value, read: &Value, at: &str) {
    match (object, read) {
        (Value::Object(fields), Value::Object(read)) => {
            for (key, value) in fields {
                match read.get(key) {
                    Some(read) => within(value, read, &format!("{at}.{key}")),
                    None => assert!(
                        value.as_array().is_some_and(Vec::is_empty),
                        "{at}.{key} is no field"
                    ),
                }
            }
        }
        (Value::Array(items), Value::Array(read)) => {
            assert_eq!(items.len(), read.len(), "{at}");
            for (i, (item, read)) in items.iter().zip(read).enumerate() {
                within(item, read, &format!("{at}[{i}]"));
            }
        }
        _ => assert_eq!(object, read, "{at}"),
    }
}

/// What `value` breaks of an OpenAPI schema of a kind, as the API server
/// reads one. What it does not know of the schema it says too, but for the
/// rules in CEL, which nothing here evaluates.
fn broken(schema: &Value, value: &Value, at: &str, found: &mut Vec<String>) {
    const KNOWN: &[&str] = &[
        "additionalProperties",
        "default",
        "description",
        "enum",
        "format",
        "items",
        "maxItems",
        "maxLength",
        "maxProperties",
        "maximum",
        "minItems",
        "minLength",
        "minProperties",
        "minimum",
        "pattern",
        "properties",
        "required",
        "type",
        "anyOf",
        "title",
        "nullable",
        "x-kubernetes-int-or-string",
        "x-kubernetes-list-map-keys",
        "x-kubernetes-list-type",
        "x-kubernetes-map-type",
        "x-kubernetes-preserve-unknown-fields",
        "x-kubernetes-validations",
    ];
    let fields = schema
        .as_object()
        .unwrap_or_else(|| panic!("{at}: {schema}"));
    for key in fields.keys().filter(|key| !KNOWN.contains(&key.as_str())) {
        found.push(format!("{at}: the schema's {key} is not read here"));
    }
    let kind = schema["type"].as_str();
    let fits = match kind {
        None => schema["x-kubernetes-int-or-string"] != true || value.is_string() || value.is_i64(),
        Some("object") => value.is_object(),
        Some("array") => value.is_array(),
        Some("string") => value.is_string(),
        Some("integer") => value.is_i64(),
        Some("number") => value.is_number(),
        Some("boolean") => value.is_boolean(),
        Some(other) => panic!("{at}: a type {other}"),
    };
    if !fits {
        found.push(format!("{at}: {value} is no {kind:?}"));
        return;
    }
    if let Some(allowed) = schema["enum"].as_array()
        && !allowed.contains(value)
    {
        found.push(format!("{at}: {value} is none of {allowed:?}"));
    }
    let within = |size: Option<f64>, least: &str, most: &str| {
        size.is_none_or(|size| {
            schema[least].as_f64().is_none_or(|least| size >= least)
                && schema[most].as_f64().is_none_or(|most| size <= most)
        })
    };
    let len = |n: usize| Some(f64::from(u32::try_from(n).unwrap()));
    let sized = within(value.as_f64(), "minimum", "maximum")
        && within(
            value.as_str().and_then(|s| len(s.chars().count())),
            "minLength",
            "maxLength",
        )
        && within(
            value.as_array().and_then(|a| len(a.len())),
            "minItems",
            "maxItems",
        )
        && within(
            value.as_object().and_then(|o| len(o.len())),
            "minProperties",
            "maxProperties",
        );
    if !sized {
        found.push(format!("{at}: {value} is too small or too large"));
    }
    if let (Some(pattern), Some(text)) = (schema["pattern"].as_str(), value.as_str())
        && !regex::Regex::new(pattern).unwrap().is_match(text)
    {
        found.push(format!("{at}: {text:?} does not match {pattern}"));
    }
    for (i, item) in value.as_array().into_iter().flatten().enumerate() {
        broken(&schema["items"], item, &format!("{at}[{i}]"), found);
    }
    let Some(object) = value.as_object() else {
        return;
    };
    for required in schema["required"].as_array().into_iter().flatten() {
        if !object.contains_key(required.as_str().unwrap()) {
            found.push(format!("{at}: {required} is missing"));
        }
    }
    for (key, value) in object {
        let at = format!("{at}.{key}");
        let of = schema["properties"].get(key).or_else(|| {
            schema["additionalProperties"]
                .is_object()
                .then_some(&schema["additionalProperties"])
        });
        match of {
            Some(schema) => broken(schema, value, &at, found),
            None if schema["x-kubernetes-preserve-unknown-fields"] == true => {}
            None => found.push(format!("{at} is no field")),
        }
    }
}

/// The schemas of the kinds that the `kserve` pack installs, by kind and
/// version, with `metadata`, which the API server reads by itself, left open.
fn schemas(tree: &Generated) -> BTreeMap<(String, String), Value> {
    let mut schemas = BTreeMap::new();
    for crd in objects(tree) {
        if crd["kind"] != "CustomResourceDefinition" {
            continue;
        }
        let spec = &crd["spec"];
        for version in spec["versions"].as_array().unwrap() {
            let mut schema = version["schema"]["openAPIV3Schema"].clone();
            schema["properties"]["metadata"] =
                json!({ "type": "object", "x-kubernetes-preserve-unknown-fields": true });
            schemas.insert(
                (
                    format!(
                        "{}/{}",
                        spec["group"].as_str().unwrap(),
                        version["name"].as_str().unwrap()
                    ),
                    spec["names"]["kind"].as_str().unwrap().to_owned(),
                ),
                schema,
            );
        }
    }
    schemas
}

#[test]
fn every_object_is_one_of_its_kind() {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let own_fetch = |_: &mut Platform, charter: &mut Charter| {
        charter.checkpoints.as_mut().unwrap().storage_class = None;
    };
    for tree in [
        rendered(|_, _| {}),
        rendered(own_fetch),
        rendered(smallest),
        rendered(scaled),
    ] {
        let schemas = schemas(&tree);
        for object in objects(&of_models(tree)) {
            let kind = object["kind"].as_str().unwrap().to_owned();
            let at = format!("{kind} {}", object["metadata"]["name"].as_str().unwrap());
            assert!(
                object["metadata"]["name"].as_str().unwrap().len() <= 63,
                "{at}"
            );
            let read = match kind.as_str() {
                "Deployment" => again::<Deployment>(&object),
                "Namespace" => again::<Namespace>(&object),
                "NetworkPolicy" => again::<NetworkPolicy>(&object),
                "PersistentVolumeClaim" => again::<PersistentVolumeClaim>(&object),
                "PodDisruptionBudget" => again::<PodDisruptionBudget>(&object),
                "ResourceQuota" => again::<ResourceQuota>(&object),
                "Role" => again::<Role>(&object),
                "RoleBinding" => again::<RoleBinding>(&object),
                "Service" => again::<Service>(&object),
                "ServiceAccount" => again::<ServiceAccount>(&object),
                "ValidatingAdmissionPolicy" => again::<ValidatingAdmissionPolicy>(&object),
                "ValidatingAdmissionPolicyBinding" => {
                    again::<ValidatingAdmissionPolicyBinding>(&object)
                }
                _ => {
                    let version = object["apiVersion"].as_str().unwrap().to_owned();
                    let schema = schemas
                        .get(&(version, kind.clone()))
                        .unwrap_or_else(|| panic!("{at}: no schema"));
                    let mut found = Vec::new();
                    broken(schema, &object, &at, &mut found);
                    assert!(found.is_empty(), "{found:#?}");
                    // KServe's schema leaves the pod open in places.
                    if kind == "LLMInferenceService" {
                        let pod = &object["spec"]["template"];
                        within(pod, &again::<PodSpec>(pod), &at);
                    }
                    seen.insert(kind);
                    continue;
                }
            };
            within(&object, &read, &at);
            seen.insert(kind);
        }
    }
    assert_eq!(seen.len(), 16, "{seen:?}");
}

/// What sets the number of copies is KEDA alone, by what the servers say of
/// their calls, and nothing that it does not hear is a number.
#[test]
fn copies_that_follow_the_callers_have_one_who_counts_them() {
    let tree = rendered(scaled);
    let served = objects(&of_models(rendered(scaled)))
        .into_iter()
        .find(|o| o["kind"] == "LLMInferenceService")
        .unwrap();
    // KServe then leaves the Deployment's number as it is.
    assert!(served["spec"].get("replicas").is_none(), "{served:#}");
    let name = served["metadata"]["name"].as_str().unwrap();
    let scaler = object(&tree, "ScaledObject", name);
    // KServe deletes one of these two names, as a leftover of its own.
    for own in ["-kserve-hpa", "-kserve-keda"] {
        assert!(!name.ends_with(own));
    }
    let of = format!("{{namespace=\"{NAMESPACE}\",version=\"{name}\"}}");
    assert_eq!(
        scaler["spec"],
        json!({
            "scaleTargetRef": { "apiVersion": "apps/v1", "kind": "Deployment", "name": format!("{name}-kserve") },
            "pollingInterval": 30,
            "minReplicaCount": 2,
            "maxReplicaCount": 3,
            // No `fallback`: a number that nobody measured scales nothing.
            "advanced": {
                "restoreToOriginalReplicaCount": false,
                "horizontalPodAutoscalerConfig": { "behavior": {
                    "scaleUp": { "stabilizationWindowSeconds": 60 },
                    "scaleDown": {
                        "stabilizationWindowSeconds": 600,
                        "policies": [{ "type": "Pods", "value": 1, "periodSeconds": 600 }],
                    },
                } },
            },
            "triggers": [{
                "type": "prometheus",
                "metricType": "AverageValue",
                "metadata": {
                    "serverAddress": "http://prometheus.tenir-prometheus.svc:9090",
                    "query": format!("sum(vllm:num_requests_running{of}) + sum(vllm:num_requests_waiting{of}) + 12 * (count(up{of} == 0 and on (pod) count_over_time(vllm:num_requests_running{of}[1d])) or vector(0))"),
                    "threshold": "12",
                    "ignoreNullValues": "false",
                },
            }],
        })
    );
    // Its values are texts, as KEDA reads them.
    let metadata = scaler["spec"]["triggers"][0]["metadata"]
        .as_object()
        .unwrap();
    assert!(metadata.values().all(Value::is_string));
    // A copy has the time to end its answers before the next one goes.
    let grace = served["spec"]["template"]["terminationGracePeriodSeconds"].as_u64();
    assert!(grace.unwrap() >= 600);

    let right = object(&tree, "RoleBinding", "tenir-keda-models");
    assert_eq!(right["roleRef"]["name"], "tenir-keda-models");
    assert_eq!(
        right["subjects"],
        json!([{ "kind": "ServiceAccount", "name": "keda-operator", "namespace": "keda" }])
    );
    assert_eq!(
        object(&tree, "PodDisruptionBudget", name)["spec"]["maxUnavailable"],
        1
    );
}

/// Without a count that follows the callers there is no object of KEDA's, and
/// the version says its number itself.
#[test]
fn a_fixed_number_of_copies_is_the_version_s_own() {
    let tree = of_models(rendered(|platform, charter| {
        scaled(platform, charter);
        platform.models[0].scaling = None;
    }));
    let objects = objects(&tree);
    assert!(objects.iter().all(|o| o["kind"] != "ScaledObject"));
    let served = objects.iter().find(|o| o["kind"] == "LLMInferenceService");
    assert_eq!(served.unwrap()["spec"]["replicas"], 3);
}

/// The charter's Prometheus is asked before Tenir's. Without one there is no
/// object that would scale by no number, the copies stay as they are, and
/// everything else of the cluster renders.
#[test]
fn what_counts_the_calls_is_the_prometheus_of_the_proofs() {
    let named = |platform: &mut Platform, charter: &mut Charter| {
        scaled(platform, charter);
        charter.must_reuse.prometheus = Some("http://main.monitoring.svc:9090".parse().unwrap());
        platform
            .components
            .retain(|c| c.pack.as_str() != "prometheus");
    };
    let scaler = objects(&of_models(rendered(named)))
        .into_iter()
        .find(|o| o["kind"] == "ScaledObject")
        .unwrap();
    assert_eq!(
        scaler["spec"]["triggers"][0]["metadata"]["serverAddress"],
        "http://main.monitoring.svc:9090"
    );
    let without = objects(&of_models(rendered(|platform, charter| {
        named(platform, charter);
        charter.must_reuse.prometheus = None;
    })));
    assert!(without.iter().all(|o| o["kind"] != "ScaledObject"));
    let served = without.iter().find(|o| o["kind"] == "LLMInferenceService");
    assert!(served.unwrap()["spec"].get("replicas").is_none());
}

/// The reader of schemas finds what is wrong.
#[test]
fn a_schema_refuses_what_is_not_its_own() {
    let tree = rendered(|_, _| {});
    let schemas = schemas(&tree);
    let schema = &schemas[&(
        "serving.kserve.io/v1alpha2".to_owned(),
        "LLMInferenceService".to_owned(),
    )];
    let good = object(&tree, "LLMInferenceService", "triage-9667cf89");
    let wrong = |edit: &dyn Fn(&mut Value)| {
        let mut bad = good.clone();
        edit(&mut bad);
        let mut found = Vec::new();
        broken(schema, &bad, "it", &mut found);
        found
    };
    assert!(wrong(&|_| {}).is_empty());
    assert_eq!(
        wrong(&|o| o["spec"]["replica"] = json!(1)),
        ["it.spec.replica is no field"]
    );
    assert_eq!(wrong(&|o| o["spec"]["replicas"] = json!("1")).len(), 1);
    assert_eq!(wrong(&|o| o["spec"]["replicas"] = json!(-1)).len(), 1);
}

/// The Job that fetches the files of the fixture's first model.
fn fetch() -> Value {
    let (record, _) = Snapshot::from_dir(&fixture("packs/models")).unwrap();
    let model = &record.platforms[&lab()].models[0];
    let job = model_fetch::fetch_job(&model_fetch::Fetch {
        model,
        version: &model.versions[0],
        charter: &record.charters[&lab()],
        tenir_image: "ghcr.io/tenir-dev/tenir:0.9.0",
        signs_in: true,
    });
    serde_json::to_value(job.unwrap()).unwrap()
}

/// What the restricted Pod Security level refuses of a pod.
fn unrestricted(pod: &Value) -> Vec<String> {
    let mut found = Vec::new();
    let mut refuse = |wrong: bool, what: String| {
        if wrong {
            found.push(what);
        }
    };
    for host in ["hostNetwork", "hostPID", "hostIPC"] {
        refuse(pod[host] == true, host.to_owned());
    }
    for volume in pod["volumes"].as_array().into_iter().flatten() {
        let allowed = [
            "configMap",
            "csi",
            "downwardAPI",
            "emptyDir",
            "ephemeral",
            "persistentVolumeClaim",
            "projected",
            "secret",
        ];
        for source in volume.as_object().unwrap().keys() {
            refuse(
                source != "name" && !allowed.contains(&source.as_str()),
                format!("a volume of the kind {source}"),
            );
        }
    }
    let of_pod = &pod["securityContext"];
    for field in ["sysctls", "seLinuxOptions", "windowsOptions"] {
        refuse(!of_pod[field].is_null(), field.to_owned());
    }
    for containers in ["containers", "initContainers"] {
        for container in pod[containers].as_array().into_iter().flatten() {
            let name = &container["name"];
            let own = &container["securityContext"];
            // A container's word counts before its pod's.
            let either = |field: &str| {
                if own[field].is_null() {
                    of_pod[field].clone()
                } else {
                    own[field].clone()
                }
            };
            let mut refuse = |wrong: bool, what: &str| refuse(wrong, format!("{name}: {what}"));
            refuse(own["privileged"] == true, "privileged");
            refuse(own["allowPrivilegeEscalation"] != false, "escalation");
            refuse(own["capabilities"]["drop"] != json!(["ALL"]), "drop");
            refuse(!own["capabilities"]["add"].is_null(), "add");
            refuse(!own["procMount"].is_null(), "procMount");
            refuse(!own["seLinuxOptions"].is_null(), "seLinuxOptions");
            refuse(either("runAsNonRoot") != true, "runAsNonRoot");
            refuse(either("runAsUser") == 0, "runAsUser");
            refuse(
                either("seccompProfile")["type"] != "RuntimeDefault",
                "seccompProfile",
            );
            for port in container["ports"].as_array().into_iter().flatten() {
                refuse(!port["hostPort"].is_null(), "hostPort");
            }
        }
    }
    found
}

/// Every pod passes the level its namespace enforces: a server's as KServe
/// makes it of its preset and of what Tenir renders over it.
#[test]
fn the_restricted_level_takes_every_pod() {
    let own_fetch = |_: &mut Platform, charter: &mut Charter| {
        charter.checkpoints = None;
    };
    for tree in [rendered(|_, _| {}), rendered(own_fetch)] {
        let level = &object(&tree, "Namespace", NAMESPACE)["metadata"]["labels"]["pod-security.kubernetes.io/enforce"];
        assert_eq!(level, "restricted");
        let mut pods = 0;
        for object in objects(&of_models(tree.clone())) {
            let pod = match object["kind"].as_str().unwrap() {
                "Deployment" => object["spec"]["template"]["spec"].clone(),
                "LLMInferenceService" => {
                    let pod = merged(&tree, object["metadata"]["name"].as_str().unwrap());
                    let names: Vec<&Value> = pod["containers"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|c| &c["name"])
                        .collect();
                    assert_eq!(names, ["main"], "merged by its name");
                    assert!(pod["containers"][0]["command"].is_array());
                    pod
                }
                _ => continue,
            };
            assert_eq!(unrestricted(&pod), [""; 0], "{pod}");
            pods += 1;
        }
        assert_eq!(pods, 6, "a server and a router for each of 3 versions");
    }
    // The Job that fetches the files, which the keeper creates.
    assert_eq!(unrestricted(&fetch()["spec"]["template"]["spec"]), [""; 0]);
    let mut pod = merged(&rendered(|_, _| {}), "triage-9667cf89");
    pod["containers"][0]["securityContext"] = json!({ "runAsNonRoot": false });
    pod["volumes"] = json!([{ "name": "node", "hostPath": { "path": "/" } }]);
    assert_eq!(
        unrestricted(&pod),
        [
            "a volume of the kind hostPath",
            "\"main\": escalation",
            "\"main\": drop",
            "\"main\": runAsNonRoot",
        ]
    );
}

/// The digest of what runs a version changes with its image, with the CPU and
/// memory that the charter gives it, and with nothing else on the platform.
#[test]
fn what_a_version_runs_by_has_a_digest() {
    let (mut record, _) = Snapshot::from_dir(&fixture("packs/models")).expect("readable");
    let platform = record.platforms[&lab()].clone();
    let model = &platform.models[0];
    let digest =
        |record: &Snapshot| model::runs_on(&record.files, &lab(), model, &model.versions[0]);
    let of = |edit: fn(&mut Platform, &mut Charter)| {
        let mut record = record.clone();
        let files = rendered(edit).files.into_iter();
        record
            .files
            .extend(files.map(|(path, bytes)| (path.to_string(), bytes)));
        digest(&record)
    };
    let was = of(|_, _| {});
    let callers = |platform: &mut Platform, _: &mut Charter| platform.models[0].callers.clear();
    assert_eq!(of(callers), was);
    let last = |platform: &mut Platform, _: &mut Charter| platform.models.truncate(1);
    assert_eq!(of(last), was);
    let memory = |_: &mut Platform, charter: &mut Charter| {
        for gpu in charter.gpus.values_mut() {
            gpu.memory_per_gpu = Quantity::parse("100Gi").unwrap();
        }
    };
    assert_ne!(of(memory), was);

    // The image of the model server is in the preset of the pack.
    let files = rendered(|_, _| {}).files.into_iter();
    record
        .files
        .extend(files.map(|(path, bytes)| (path.to_string(), bytes)));
    let packs = Index::builtin().unwrap();
    let image = packs.get("kserve").unwrap().images["server"].to_string();
    let (name, _) = image.split_once('@').unwrap();
    let other = format!("{name}@sha256:{}", "0".repeat(64));
    let mut found = 0;
    for bytes in record.files.values_mut() {
        let Ok(text) = std::str::from_utf8(bytes) else {
            continue;
        };
        if text.contains(&image) {
            found += 1;
            *bytes = text.replace(&image, &other).into_bytes();
        }
    }
    assert!(found > 0, "{image} is in the record");
    assert_ne!(digest(&record), was);
}
