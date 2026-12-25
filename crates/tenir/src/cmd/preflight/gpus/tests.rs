// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use serde_json::{Value, json};
use tenir_packs::needs::{Needs, as_if_models_were_served};
use tenir_record::charter::WorkloadType;

use super::super::{Judging, Observed, needs_of, pool_of, report, text};
use super::*;

const L4: &str = "cloud.google.com/gke-accelerator";
const GIB: u64 = 1 << 30;

/// The lab's charter for models alone, with `gpus`, what the teams hold of
/// them, and `rest` after it.
fn charter(gpus: Value, allocated: Value, rest: Value) -> Charter {
    let lab = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/records/trees/lab/charter/lab.yaml");
    let lab = std::fs::read_to_string(lab).expect("the lab's charter");
    let mut charter: Charter = tenir_record::parse::from_yaml(&lab).expect("a charter");
    charter.may_run.truncate(1);
    charter.may_run[0].kind = WorkloadType::Model;
    charter.gpus = serde_json::from_value(gpus).expect("gpus");
    let team = charter
        .allocations
        .iter_mut()
        .find(|(name, _)| name.as_str() != tenir_record::charter::DRAFT)
        .expect("a team");
    team.1.gpus = serde_json::from_value(allocated).expect("a team's GPUs");
    if let Some(checkpoints) = rest.get("checkpoints") {
        charter.checkpoints = serde_json::from_value(checkpoints.clone()).expect("checkpoints");
    }
    charter
}

fn l4(change: &[(&str, Value)]) -> Value {
    let mut l4 = json!({
        "nodes": { L4: "nvidia-l4" },
        "memory": "22Gi",
        "perNode": 1,
        "cpuPerGpu": "6",
        "memoryPerGpu": "24Gi",
    });
    for (key, value) in change {
        l4[key] = value.clone();
    }
    json!({ "nvidia-l4": l4 })
}

fn node(name: &str, labels: Value, gpus: u64) -> Value {
    json!({
        "name": name,
        "architecture": "amd64",
        "kernel": "6.12.55+",
        "osImage": "Container-Optimized OS from Google",
        "kubelet": "v1.37.3",
        "containerRuntime": "containerd://2.3.4",
        "schedulable": gpus == 0,
        "taints": if gpus == 0 { json!([]) } else { json!(["nvidia.com/gpu=present:NoSchedule"]) },
        "allocatableCpuMillis": 7910,
        "allocatableMemoryBytes": 29 * GIB,
        "forModels": {
            "labels": labels,
            "gpus": gpus,
            "system": { "pods": 9, "cpuMillis": 600, "memoryBytes": GIB },
        },
    })
}

/// A node with one L4, as GPU feature discovery labels it.
fn l4_node(name: &str) -> Value {
    node(
        name,
        json!({
            L4: "nvidia-l4",
            "kubernetes.io/hostname": name,
            "nvidia.com/gpu.memory": "23034",
            "nvidia.com/cuda.driver-version.full": "580.95.05",
        }),
        1,
    )
}

fn cpu_node(name: &str) -> Value {
    node(name, json!({ "kubernetes.io/hostname": name }), 0)
}

/// What was observed of a cluster with these nodes and DaemonSets, and
/// nothing on it of what models run on.
fn cluster(nodes: Vec<Value>, sets: Value) -> Observed {
    let recorded = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/preflight/ax-e2e.json");
    let recorded = std::fs::read_to_string(recorded).expect("the observations");
    let mut observed: Value = serde_json::from_str(&recorded).expect("JSON");
    observed["collection"]["installed"] = json!([]);
    observed["collection"]["nodes"]["value"] = Value::Array(nodes);
    if !sets.is_null() {
        observed["collection"]["daemonSets"] = sets;
    }
    observed["forModels"] = json!({ "value": {
        "certManager": "nothing",
        "kserve": "nothing",
        "routerKinds": [],
        "defaultStorageClass": "standard",
        "noApplication": [],
        "unpinned": [],
        "namespaces": [],
        "served": { "read": [] },
    } });
    serde_json::from_value(observed).expect("observed")
}

fn set(name: &str, image: &str) -> Value {
    json!([{ "namespace": "kube-system", "name": name, "images": [image] }])
}

/// The whole text of preflight, in a build that serves models.
fn said(charter: &Charter, observed: Observed) -> String {
    let needs = needs_of(charter, |kinds| Needs::by(as_if_models_were_served, kinds));
    let pool = pool_of(charter, &needs);
    let judging = Judging {
        pool: Some(&pool),
        needs: Some(&needs),
        charter: Some(charter),
        ..Judging::default()
    };
    text(&report(
        &crate::cmd::packs().expect("the packs"),
        observed,
        judging,
    ))
}

fn snapshot(name: &str, text: &str) {
    let mut settings = insta::Settings::clone_current();
    settings.add_filter(r"AX [0-9a-f]{12}\b", "AX [pinned commit]");
    settings.bind(|| insta::assert_snapshot!(name, text));
}

/// One finding, by `<pack>/<id>`, as its status and its reason.
fn one(charter: &Charter, nodes: Vec<Value>, id: &str) -> (Status, String) {
    let observed = cluster(nodes, json!([]));
    judged(charter, &observed.collection)
        .into_iter()
        .find(|f| format!("{}/{}", f.pack, f.id) == id)
        .map(|f| (f.status, f.reason))
        .unwrap_or_else(|| panic!("no {id}"))
}

fn plain(gpus: Value) -> Charter {
    charter(gpus, json!({}), json!({}))
}

#[test]
fn a_good_gpu_cluster_is_met() {
    let charter = charter(
        l4(&[]),
        json!({ "nvidia-l4": 4 }),
        json!({ "checkpoints": { "storageClass": "standard" } }),
    );
    let nodes = vec![l4_node("gpu-1"), l4_node("gpu-2"), cpu_node("cpu-1")];
    let text = said(
        &charter,
        cluster(nodes, set("anetd", "gke.gcr.io/cilium/cilium:v1.18.2")),
    );
    snapshot("a_good_gpu_cluster", &text);
}

#[test]
fn everything_wrong_is_said_at_once() {
    let mut gpus = l4(&[
        ("memory", json!("24Gi")),
        ("perNode", json!(4)),
        ("cpuPerGpu", json!("12")),
        ("memoryPerGpu", json!("64Gi")),
    ]);
    gpus["nvidia-t4"] = l4(&[("nodes", json!({ "pool": "t4" }))])["nvidia-l4"].clone();
    gpus["nvidia-h100-80gb"] =
        l4(&[("nodes", json!({ L4: "nvidia-h100-80gb" }))])["nvidia-l4"].clone();
    let charter = charter(
        gpus,
        json!({ "nvidia-l4": 6 }),
        json!({ "checkpoints": { "storageClass": "standard-rwx" } }),
    );
    let mut old = l4_node("gpu-1");
    old["architecture"] = json!("arm64");
    old["forModels"]["labels"]["nvidia.com/cuda.driver-version.full"] = json!("570.86.15");
    let mut no_plugin = node("gpu-2", json!({ "pool": "t4" }), 0);
    no_plugin["architecture"] = json!("arm64");
    let mut missed = node("gpu-3", json!({ L4: "nvidia-h100-mega-80gb" }), 8);
    missed["architecture"] = json!("arm64");
    let text = said(
        &charter,
        cluster(
            vec![old, no_plugin, missed],
            set("kube-flannel-ds", "ghcr.io/flannel-io/flannel:v0.27.4"),
        ),
    );
    snapshot("everything_wrong", &text);
}

#[test]
fn a_cluster_without_a_gpu_node_may_get_one_on_demand() {
    let charter = charter(l4(&[]), json!({ "nvidia-l4": 2 }), json!({}));
    let kindnet = set("kindnet", "docker.io/kindest/kindnetd:v20260820-69b56db7");
    let text = said(&charter, cluster(vec![cpu_node("cpu-1")], kindnet));
    snapshot("no_gpu_node", &text);
}

/// A charter that allows no model gets no word of GPUs, whatever it says of
/// them and whatever was read.
#[test]
fn a_charter_that_allows_no_model_is_told_nothing_of_gpus() {
    let mut charter = plain(l4(&[]));
    charter.may_run[0].kind = WorkloadType::Task;
    let text = said(&charter, cluster(vec![cpu_node("cpu-1")], Value::Null));
    for word in ["GPU", "nvidia", "models/"] {
        assert!(!text.contains(word), "{word:?} is in {text}");
    }
}

/// Observations saved before the labels were kept still parse.
#[test]
fn what_older_observations_lack_is_unknown() {
    let mut nodes = vec![l4_node("gpu-1")];
    nodes[0]
        .as_object_mut()
        .expect("a node")
        .remove("forModels");
    let observed = cluster(nodes, Value::Null);
    let findings = judged(&plain(l4(&[])), &observed.collection);
    let status = |id: &str| {
        let found = findings.iter().filter(|f| f.id.as_str() == id);
        found.map(|f| f.status).collect::<Vec<_>>()
    };
    assert_eq!(status("gpu-nodes"), [Status::Unknown]);
    assert_eq!(status("network-policy"), [Status::Unknown]);
    assert_eq!(status("gpu-driver"), [], "one word on what was not read");
}

/// The labels in the answer select the nodes with a GPU and no other.
#[test]
fn the_labels_that_would_select_the_nodes_select_no_node_without_a_gpu() {
    let charter = plain(l4(&[("nodes", json!({ "pool": "gpu" }))]));
    let mut gpu = l4_node("gpu-1");
    gpu["forModels"]["labels"]["pool"] = json!("default");
    let mut cpu = cpu_node("cpu-1");
    cpu["forModels"]["labels"]["pool"] = json!("default");
    let (status, reason) = one(&charter, vec![gpu.clone(), cpu], "nvidia-l4/gpu-nodes");
    assert_eq!(status, Status::NotMet);
    assert_eq!(
        reason,
        "no node has pool: gpu. Change gpus.nvidia-l4.nodes: { cloud.google.com/gke-accelerator: \
         nvidia-l4 } selects gpu-1"
    );
    let (_, reason) = one(&charter, vec![gpu], "nvidia-l4/gpu-nodes");
    assert!(
        reason.contains("{ pool: default } selects gpu-1"),
        "{reason}"
    );
}

/// The nodes of another type of the charter are no sign of a wrong label.
#[test]
fn another_type_s_nodes_are_not_offered() {
    let mut gpus = l4(&[]);
    gpus["nvidia-t4"] = l4(&[("nodes", json!({ L4: "nvidia-tesla-t4" }))])["nvidia-l4"].clone();
    let (status, reason) = one(&plain(gpus), vec![l4_node("gpu-1")], "nvidia-t4/gpu-nodes");
    assert_eq!(status, Status::Unknown);
    assert!(
        reason.starts_with("no node has cloud.google.com/gke-accelerator: nvidia-tesla-t4 now"),
        "{reason}"
    );
}

/// A model's pod tolerates `nvidia.com/gpu:NoSchedule` and nothing else.
#[test]
fn a_node_that_takes_no_model_is_not_counted() {
    let charter = plain(l4(&[]));
    let mut held = l4_node("gpu-1");
    held["taints"] = json!([
        "nvidia.com/gpu=present:NoSchedule",
        "dedicated=ml:NoSchedule"
    ]);
    let (status, reason) = one(&charter, vec![held.clone()], "nvidia-l4/gpu-nodes");
    assert_eq!(status, Status::NotMet);
    assert!(
        reason.contains("gpu-1 has the taint dedicated=ml:NoSchedule. "),
        "{reason}"
    );
    let (status, reason) = one(
        &charter,
        vec![held, l4_node("gpu-2")],
        "nvidia-l4/gpu-nodes",
    );
    assert_eq!(status, Status::Met);
    assert!(
        reason.starts_with("gpu-2 has ") && reason.contains("not counted: gpu-1 has the taint"),
        "{reason}"
    );
}

/// The room is what is left after the node's system pods, to the millicore.
#[test]
fn the_room_beside_the_gpus_is_summed_after_the_system_pods() {
    // 7910m less 600m, and 29Gi less 1Gi.
    for (cpu, memory, status) in [
        ("7310m", "28Gi", Status::Met),
        ("7311m", "28Gi", Status::NotMet),
        ("7310m", "28673Mi", Status::NotMet),
    ] {
        let gpus = l4(&[("cpuPerGpu", json!(cpu)), ("memoryPerGpu", json!(memory))]);
        let (found, reason) = one(&plain(gpus), vec![l4_node("gpu-1")], "nvidia-l4/gpu-room");
        assert_eq!(found, status, "{cpu} {memory}: {reason}");
    }
    // Four GPUs share the node.
    let gpus = l4(&[("perNode", json!(4)), ("cpuPerGpu", json!("2"))]);
    let mut four = l4_node("gpu-1");
    four["forModels"]["gpus"] = json!(4);
    let (_, reason) = one(&plain(gpus), vec![four.clone()], "nvidia-l4/gpu-room");
    assert!(
        reason.ends_with(
            "Set gpus.nvidia-l4.cpuPerGpu to 1827m at most and gpus.nvidia-l4.memoryPerGpu to \
             7168Mi at most"
        ),
        "{reason}"
    );
    // Without the pods, room that is there may be taken.
    four["forModels"]
        .as_object_mut()
        .expect("read")
        .remove("system");
    let (status, _) = one(&plain(l4(&[])), vec![four], "nvidia-l4/gpu-room");
    assert_eq!(status, Status::Unknown);
}

/// The teams' GPUs are added up, and more than the nodes have is no fault.
#[test]
fn the_teams_gpus_are_summed_against_the_nodes() {
    let mut charter = charter(l4(&[]), json!({ "nvidia-l4": 2 }), json!({}));
    let team = charter
        .allocations
        .iter()
        .find(|(_, a)| !a.gpus.is_empty())
        .map(|(_, a)| a.clone())
        .expect("a team");
    charter
        .allocations
        .insert(Name::new("another").expect("a name"), team);
    let nodes = vec![l4_node("gpu-1"), l4_node("gpu-2"), l4_node("gpu-3")];
    let (status, reason) = one(&charter, nodes, "nvidia-l4/gpu-share");
    assert_eq!(status, Status::Met);
    assert!(
        reason.starts_with("the teams may hold 4 GPUs, and the nodes have 3 now: "),
        "{reason}"
    );
}

#[test]
fn versions_are_compared_number_by_number() {
    for (found, enough) in [
        ("580.65.06", Some(true)),
        ("580.65.6", Some(true)),
        ("580.65.05", Some(false)),
        ("580.105.08", Some(true)),
        ("580.95", Some(true)),
        ("580", Some(false)),
        ("575.57.08", Some(false)),
        ("1000.1", Some(true)),
        ("", None),
        ("580.65.06-rc", None),
    ] {
        assert_eq!(at_least(found, DRIVER), enough, "{found}");
    }
}

#[test]
fn the_driver_is_read_from_every_name_of_its_labels() {
    let read = |labels: Value| {
        let labels = serde_json::from_value(labels).expect("labels");
        driver_version(&labels)
    };
    let full = read(json!({ "nvidia.com/cuda.driver-version.full": "580.95.05" }));
    assert_eq!(full.as_deref(), Some("580.95.05"));
    let parts = read(json!({
        "nvidia.com/cuda.driver-version.major": "580",
        "nvidia.com/cuda.driver-version.minor": "65",
        "nvidia.com/cuda.driver-version.revision": "06",
    }));
    assert_eq!(parts.as_deref(), Some("580.65.06"));
    let older = read(json!({
        "nvidia.com/cuda.driver.major": "455",
        "nvidia.com/cuda.driver.minor": "06",
        "nvidia.com/cuda.driver.rev": "",
    }));
    assert_eq!(older.as_deref(), Some("455.06"));
    assert_eq!(read(json!({})), None);

    let mut silent = l4_node("gpu-1");
    silent["forModels"]["labels"] = json!({ L4: "nvidia-l4" });
    let nodes = vec![silent, l4_node("gpu-2")];
    let (status, reason) = one(&plain(l4(&[])), nodes, "nvidia-l4/gpu-driver");
    assert_eq!(status, Status::Unknown);
    assert!(
        reason.contains("kubectl debug node/gpu-1 -it --image=busybox -- cat /proc/driver/"),
        "{reason}"
    );
}

/// kindnet enforces NetworkPolicy since the image that kind v0.24 brings.
#[test]
fn a_network_plugin_is_met_only_where_it_enforces_network_policies() {
    let status = |sets: Value| {
        let observed = cluster(vec![cpu_node("cpu-1")], sets);
        let findings = judged(&plain(json!({})), &observed.collection);
        let found = findings.iter().find(|f| f.id.as_str() == "network-policy");
        found.expect("a finding").status
    };
    for (name, image, expected) in [
        (
            "kindnet",
            "docker.io/kindest/kindnetd:v20240813-c6f155d6",
            Status::Met,
        ),
        (
            "kindnet",
            "docker.io/kindest/kindnetd:v20240513-cd2ac642",
            Status::Unknown,
        ),
        (
            "kindnet",
            "docker.io/kindest/kindnetd:latest",
            Status::Unknown,
        ),
        ("calico-node", "quay.io/calico/node:v3.33.0", Status::Met),
        (
            "aws-node",
            "602401143452.dkr.ecr/amazon-k8s-cni:v1.21.0",
            Status::Unknown,
        ),
    ] {
        assert_eq!(status(set(name, image)), expected, "{name} {image}");
    }
    assert_eq!(status(Value::Null), Status::Unknown);
}

/// The load generator's pod tolerates no taint.
#[test]
fn an_amd64_node_that_takes_no_pod_runs_no_load_generator() {
    let (status, reason) = one(&plain(l4(&[])), vec![l4_node("gpu-1")], "models/amd64-node");
    assert_eq!(status, Status::NotMet);
    assert!(
        reason.starts_with("no amd64 node can take pods: gpu-1 has the taint nvidia.com/gpu="),
        "{reason}"
    );
}
