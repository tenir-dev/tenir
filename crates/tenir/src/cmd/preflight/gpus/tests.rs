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

pub(crate) fn node(name: &str, labels: Value, gpus: u64) -> Value {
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
            "gpusTaken": 0,
        },
    })
}

/// A node with one L4, as GPU feature discovery labels it.
pub(crate) fn l4_node(name: &str) -> Value {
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

pub(crate) fn cpu_node(name: &str) -> Value {
    node(name, json!({ "kubernetes.io/hostname": name }), 0)
}

/// The same, with one label more or another value of it.
pub(crate) fn with_label(mut node: Value, key: &str, value: &str) -> Value {
    node["forModels"]["labels"][key] = json!(value);
    node
}

pub(crate) fn with_taint(mut node: Value, taint: &str) -> Value {
    let taints = node["taints"].as_array_mut().expect("taints");
    taints.push(json!(taint));
    node["schedulable"] = json!(false);
    node
}

/// What was observed of a cluster with these nodes and DaemonSets, and
/// nothing on it of what models run on.
pub(crate) fn cluster(nodes: Vec<Value>, sets: Value) -> Observed {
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

pub(crate) fn set(name: &str, image: &str) -> Value {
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
    judged(charter, &observed.collection, Said::InCharter)
        .into_iter()
        .find(|f| format!("{}/{}", f.pack, f.id) == id)
        .map(|f| (f.status, f.reason))
        .unwrap_or_else(|| panic!("no {id}"))
}

fn plain(gpus: Value) -> Charter {
    charter(gpus, json!({}), json!({}))
}

pub(crate) fn class(name: &str, provisioner: &str) -> Value {
    json!({ "name": name, "provisioner": provisioner, "default": false })
}

/// `observed` with these StorageClasses beside its default one.
pub(crate) fn with_classes(mut observed: Observed, classes: Value) -> Observed {
    let more: Vec<StorageClassInfo> = serde_json::from_value(classes).expect("classes");
    if let Reading::Value(all) = &mut observed.collection.storage_classes.reading {
        all.extend(more);
    }
    observed
}

fn checkpoints(class: &str) -> Value {
    json!({ "checkpoints": { "storageClass": class } })
}

#[test]
fn a_good_gpu_cluster_is_met() {
    let charter = charter(
        l4(&[]),
        json!({ "nvidia-l4": 4 }),
        checkpoints("standard-rwx"),
    );
    let mut serves = l4_node("gpu-1");
    serves["forModels"]["gpusTaken"] = json!(1);
    let nodes = vec![serves, l4_node("gpu-2"), cpu_node("cpu-1")];
    let observed = cluster(nodes, set("anetd", "gke.gcr.io/cilium/cilium:v1.18.2"));
    let filestore = class("standard-rwx", "filestore.csi.storage.gke.io");
    let text = said(&charter, with_classes(observed, json!([filestore])));
    snapshot("a_good_gpu_cluster", &text);
}

/// A type for each thing that can be wrong with its nodes, and one whose
/// node takes a model's pod and gives it too little.
#[test]
fn everything_wrong_is_said_at_once() {
    let of = |pool: &str, change: &[(&str, Value)]| {
        let mut change = change.to_vec();
        change.push(("nodes", json!({ "pool": pool })));
        l4(&change)["nvidia-l4"].clone()
    };
    let gpus = json!({
        "few": of("few", &[("perNode", json!(4))]),
        "held": of("held", &[]),
        "missed": of("missed", &[]),
        "no-plugin": of("no-plugin", &[]),
        "shared": of("shared", &[]),
        "small": of("small", &[
            ("memory", json!("24Gi")),
            ("cpuPerGpu", json!("12")),
            ("memoryPerGpu", json!("64Gi")),
        ]),
        "starting": of("starting", &[]),
    });
    let charter = charter(gpus, json!({ "small": 6 }), checkpoints("standard-rwx"));
    let gpu = |name: &str| with_label(l4_node(&format!("gpu-{name}")), "pool", name);
    let old = "nvidia.com/cuda.driver-version.full";
    let mut nodes = vec![
        gpu("few"),
        with_taint(gpu("held"), "dedicated=ml:NoSchedule"),
        with_label(gpu("other"), L4, "nvidia-tesla-t4"),
        node("gpu-no-plugin", json!({ "pool": "no-plugin" }), 0),
        with_label(gpu("shared"), "nvidia.com/gpu.replicas", "4"),
        with_label(gpu("small"), old, "570.86.15"),
        with_taint(gpu("starting"), "node.kubernetes.io/not-ready:NoSchedule"),
    ];
    for node in &mut nodes {
        node["architecture"] = json!("arm64");
    }
    let flannel = set("kube-flannel-ds", "ghcr.io/flannel-io/flannel:v0.27.4");
    snapshot("everything_wrong", &said(&charter, cluster(nodes, flannel)));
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
    let findings = judged(&plain(l4(&[])), &observed.collection, Said::InCharter);
    let status = |id: &str| {
        let found = findings.iter().filter(|f| f.id.as_str() == id);
        found.map(|f| f.status).collect::<Vec<_>>()
    };
    assert_eq!(status("gpu-nodes"), [Status::Unknown]);
    assert_eq!(status("network-policy"), [Status::Unknown]);
    assert_eq!(status("gpu-driver"), [], "one word on what was not read");
}

/// No node has the labels: the pool may be empty, so the other GPU nodes
/// are a possibility and no fault. The labels offered for one select no node
/// without a GPU, and none of another kind.
#[test]
fn other_gpu_nodes_are_a_possibility_and_not_a_fault() {
    let charter = plain(l4(&[("nodes", json!({ "pool": "gpu" }))]));
    let gpu = with_label(l4_node("gpu-1"), "pool", "default");
    let said = |nodes: Vec<Value>| {
        let (status, reason) = one(&charter, nodes, "nvidia-l4/gpu-nodes");
        assert_eq!(status, Status::Unknown, "{reason}");
        reason
    };
    let first =
        "no node has pool: gpu now. They may come on demand. If another GPU node is meant, set ";
    assert_eq!(
        said(vec![gpu.clone()]),
        format!("{first}gpus.nvidia-l4.nodes: {{ pool: default }} for gpu-1")
    );
    let by_kind = format!("{first}gpus.nvidia-l4.nodes: {{ {L4}: nvidia-l4 }} for gpu-1");
    let cpu = with_label(cpu_node("cpu-1"), "pool", "default");
    assert_eq!(said(vec![gpu.clone(), cpu]), by_kind);
    let t4 = with_label(l4_node("gpu-2"), L4, "nvidia-tesla-t4");
    let t4 = with_label(t4, "pool", "default");
    assert_eq!(
        said(vec![gpu, t4]),
        format!(
            "{first}gpus.nvidia-l4.nodes: {{ {L4}: nvidia-l4 }} for \
             gpu-1, or {{ {L4}: nvidia-tesla-t4 }} for gpu-2"
        )
    );
}

/// What is offered is what the charter takes: a label's value is text.
#[test]
fn a_label_that_yaml_reads_as_something_else_is_in_quotes() {
    for (value, written) in [
        ("8", "\"8\""),
        ("true", "\"true\""),
        ("No", "\"No\""),
        ("1e3", "\"1e3\""),
        ("", "\"\""),
        ("nvidia-l4", "nvidia-l4"),
    ] {
        let one = BTreeMap::from([("pool".to_owned(), value.to_owned())]);
        let said = labels(&one);
        assert_eq!(said, format!("pool: {written}"));
        let read: GpuType = serde_json::from_value(json!({
            "nodes": one, "memory": "22Gi", "perNode": 1, "cpuPerGpu": "6", "memoryPerGpu": "24Gi",
        }))
        .expect("a type");
        assert_eq!(read.nodes["pool"], value);
    }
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
    // And nothing else is said of it.
    let observed = cluster(vec![held.clone()], json!([]));
    let ids: Vec<String> = judged(&charter, &observed.collection, Said::InCharter)
        .iter()
        .map(|f| f.id.to_string())
        .collect();
    assert_eq!(ids, ["gpu-nodes", "amd64-node", "network-policy"]);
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

/// One `nvidia.com/gpu` of a node that shares its GPUs is less than a GPU.
/// `nvidia.com/mig.strategy: single` alone is no partition: NVIDIA's operator
/// sets it on every node.
#[test]
fn a_node_that_shares_its_gpus_is_not_counted() {
    for (key, value, status) in [
        (
            "cloud.google.com/gke-gpu-sharing-strategy",
            "time-sharing",
            Status::NotMet,
        ),
        (
            "cloud.google.com/gke-gpu-sharing-strategy",
            "mps",
            Status::NotMet,
        ),
        (
            "cloud.google.com/gke-gpu-partition-size",
            "1g.5gb",
            Status::NotMet,
        ),
        ("nvidia.com/gpu.replicas", "4", Status::NotMet),
        ("nvidia.com/gpu.replicas", "1", Status::Met),
        (
            "nvidia.com/gpu.product",
            "A100-SXM4-40GB-MIG-1g.5gb",
            Status::NotMet,
        ),
        ("nvidia.com/mig.strategy", "single", Status::Met),
    ] {
        let node = with_label(l4_node("gpu-1"), key, value);
        let (found, reason) = one(&plain(l4(&[])), vec![node], "nvidia-l4/gpu-nodes");
        assert_eq!(found, status, "{key}: {value}: {reason}");
        if status == Status::NotMet {
            assert!(reason.contains("a model needs whole ones"), "{reason}");
        }
    }
}

/// A node that is not ready yet is waited for, and one that reports no GPU
/// may have just started.
#[test]
fn a_node_that_starts_is_not_taken_for_one_without_a_driver() {
    let mut fresh = l4_node("gpu-1");
    fresh["forModels"]["gpus"] = json!(0);
    let (status, reason) = one(&plain(l4(&[])), vec![fresh.clone()], "nvidia-l4/gpu-nodes");
    assert_eq!(status, Status::NotMet);
    let (starts, install) = (reason.find("just started"), reason.find("install"));
    assert!(starts.is_some() && starts < install, "{reason}");
    let fresh = with_taint(fresh, "node.kubernetes.io/not-ready:NoExecute");
    let (status, reason) = one(&plain(l4(&[])), vec![fresh], "nvidia-l4/gpu-nodes");
    assert_eq!(status, Status::Unknown);
    assert!(reason.starts_with("gpu-1 is not ready yet"), "{reason}");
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
            "set gpus.nvidia-l4.cpuPerGpu to 1827m and gpus.nvidia-l4.memoryPerGpu to 7168Mi \
             at most"
        ),
        "{reason}"
    );
    // Without the pods, room that is there may be taken.
    four["forModels"]
        .as_object_mut()
        .expect("read")
        .remove("system");
    let (status, reason) = one(&plain(l4(&[])), vec![four.clone()], "nvidia-l4/gpu-room");
    assert_eq!(status, Status::Unknown);
    assert!(!reason.contains("after"), "{reason}");
    let gpus = l4(&[("cpuPerGpu", json!("12"))]);
    let (status, reason) = one(&plain(gpus), vec![four], "nvidia-l4/gpu-room");
    assert_eq!(status, Status::NotMet);
    assert_eq!(
        reason,
        "12 CPU and 24.0 GiB go with a GPU, and gpu-1 has 7910m CPU and 29.0 GiB in all: lower \
         what goes with a GPU under gpus.nvidia-l4"
    );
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
    let mut serves = l4_node("gpu-1");
    serves["forModels"]["gpusTaken"] = json!(1);
    let mut nodes = vec![serves, l4_node("gpu-2"), l4_node("gpu-3")];
    let (status, reason) = one(&charter, nodes.clone(), "nvidia-l4/gpu-share");
    assert_eq!(status, Status::Met);
    assert!(
        reason.starts_with(
            "the teams may hold 4 GPUs, and the nodes have 3 now, 1 of them taken by pods. "
        ),
        "{reason}"
    );
    // Without the pods, what they hold is not known.
    nodes[1]["forModels"]
        .as_object_mut()
        .expect("read")
        .remove("gpusTaken");
    let (_, reason) = one(&charter, nodes, "nvidia-l4/gpu-share");
    assert!(!reason.contains("taken"), "{reason}");
}

/// A node with fewer GPUs than the largest takes a server that asks for fewer,
/// so its GPUs count, and so does what is wrong with them.
#[test]
fn a_node_with_fewer_gpus_counts_for_smaller_servers() {
    let charter = charter(
        l4(&[("perNode", json!(2))]),
        json!({ "nvidia-l4": 3 }),
        json!({}),
    );
    let mut two = l4_node("gpu-1");
    two["forModels"]["gpus"] = json!(2);
    let nodes = |small: Value| vec![two.clone(), small];
    let of = |small: Value, id: &str| one(&charter, nodes(small), &format!("nvidia-l4/{id}"));
    let (status, reason) = of(l4_node("gpu-2"), "gpu-nodes");
    assert_eq!(status, Status::Met);
    assert!(
        reason.ends_with("; gpu-2 has 1 GPU, for a server that asks for no more"),
        "{reason}"
    );
    let (_, reason) = of(l4_node("gpu-2"), "gpu-share");
    assert!(reason.contains("the nodes have 3 now"), "{reason}");
    let less = with_label(l4_node("gpu-2"), "nvidia.com/gpu.memory", "16000");
    assert_eq!(of(less, "gpu-memory").0, Status::NotMet);
    let held = with_taint(l4_node("gpu-2"), "dedicated=ml:NoSchedule");
    let (_, reason) = of(held, "gpu-nodes");
    assert!(
        reason.contains("; not counted: gpu-2 has the taint"),
        "{reason}"
    );
}

/// Before a charter is there, a fix names the flag that says it again.
#[test]
fn a_fix_names_the_flag_where_no_charter_is_there() {
    let gpus = l4(&[
        ("memory", json!("24Gi")),
        ("cpuPerGpu", json!("12")),
        ("memoryPerGpu", json!("64Gi")),
    ]);
    let observed = cluster(vec![l4_node("gpu-1")], json!([]));
    let of = |charter: &Charter| -> Vec<String> {
        judged(charter, &observed.collection, Said::InFlags)
            .into_iter()
            .filter(|f| f.pack.as_str() == "nvidia-l4" && f.status != Status::Met)
            .map(|f| f.reason)
            .collect()
    };
    let said = of(&plain(gpus));
    assert!(
        said[0].ends_with("give --cpu-per-gpu 7310m and --memory-per-gpu 28672Mi at most"),
        "{said:?}"
    );
    assert!(
        said[1].ends_with("you said 24.0 GiB: give --gpu-memory 23034Mi"),
        "{said:?}"
    );
    let said = of(&plain(l4(&[("perNode", json!(2))])));
    assert_eq!(
        said,
        ["a node has 1 GPU at most, and you said 2: give --gpus-per-node 1"]
    );
    let said = of(&plain(l4(&[("nodes", json!({ "pool": "gpu" }))])));
    assert!(
        said[0].ends_with(&format!("give --gpu-nodes {L4}=nvidia-l4 for gpu-1")),
        "{said:?}"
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
    let of = |labels: Value, annotations: Value| {
        driver_version(&NodeForModels {
            labels: serde_json::from_value(labels).expect("labels"),
            annotations: serde_json::from_value(annotations).expect("annotations"),
            ..NodeForModels::default()
        })
    };
    let read = |labels: Value| of(labels, json!({}));
    let gke = |annotations: Value| of(json!({ L4: "nvidia-l4" }), annotations);
    let full = gke(json!({ "cloud.google.com/cuda.driver-version.full": "580.126.20" }));
    assert_eq!(full.as_deref(), Some("580.126.20"));
    let parts = gke(json!({
        "cloud.google.com/cuda.driver-version.major": "580",
        "cloud.google.com/cuda.driver-version.minor": "126",
        "cloud.google.com/cuda.driver-version.revision": "20",
    }));
    assert_eq!(parts.as_deref(), Some("580.126.20"));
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
        let findings = judged(&plain(json!({})), &observed.collection, Said::InCharter);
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

/// CUDA 13.0 runs on Turing and newer, whatever the driver.
#[test]
fn a_gpu_that_cuda_13_does_not_run_on_is_not_met() {
    for (major, minor, status) in [
        ("6", "1", Status::NotMet),
        ("7", "0", Status::NotMet),
        ("7", "5", Status::Met),
        ("8", "9", Status::Met),
        ("10", "0", Status::Met),
    ] {
        let node = with_label(l4_node("gpu-1"), "nvidia.com/gpu.compute.major", major);
        let node = with_label(node, "nvidia.com/gpu.compute.minor", minor);
        let (found, reason) = one(&plain(l4(&[])), vec![node], "nvidia-l4/gpu-driver");
        assert_eq!(found, status, "{major}.{minor}: {reason}");
    }
    // GKE names the GPU, and says of a V100 that its driver is new enough.
    for (gpu, status) in [
        ("nvidia-tesla-v100", Status::NotMet),
        ("nvidia-tesla-p4", Status::NotMet),
        ("nvidia-tesla-t4", Status::Met),
    ] {
        let mut node = l4_node("gpu-1");
        node["forModels"]["labels"] = json!({ L4: gpu });
        node["forModels"]["annotations"] =
            json!({ "cloud.google.com/cuda.driver-version.full": "580.126.20" });
        let mut entry = l4(&[]);
        entry["nvidia-l4"]["nodes"] = json!({ L4: gpu });
        let (found, reason) = one(&plain(entry), vec![node], "nvidia-l4/gpu-driver");
        assert_eq!(found, status, "{gpu}: {reason}");
    }
}

/// Only its provisioner says whether many nodes can mount a class's volumes.
#[test]
fn a_storage_class_is_met_only_where_its_volumes_are_known_to_be_shared() {
    let status = |provisioner: &str, others: &[Value]| {
        let mut classes = vec![class("files", provisioner)];
        classes.extend(others.iter().cloned());
        let charter = charter(json!({}), json!({}), checkpoints("files"));
        let observed = with_classes(cluster(Vec::new(), json!([])), json!(classes));
        let findings = judged(&charter, &observed.collection, Said::InCharter);
        let found = findings
            .into_iter()
            .find(|f| f.id.as_str() == "storage-class");
        found.map(|f| (f.status, f.reason)).expect("a finding")
    };
    for (provisioner, expected) in [
        ("filestore.csi.storage.gke.io", Status::Met),
        ("efs.csi.aws.com", Status::Met),
        ("rook-ceph.cephfs.csi.ceph.com", Status::Met),
        ("rook-ceph.rbd.csi.ceph.com", Status::Unknown),
        ("pd.csi.storage.gke.io", Status::NotMet),
        ("ebs.csi.aws.com", Status::NotMet),
        ("rancher.io/local-path", Status::Unknown),
        ("example.com/disk", Status::Unknown),
    ] {
        let (found, reason) = status(provisioner, &[]);
        assert_eq!(found, expected, "{provisioner}: {reason}");
    }
    let (_, reason) = status("ebs.csi.aws.com", &[]);
    assert!(reason.contains("name a class of Amazon EFS in"), "{reason}");
    let shared = class("shared", "efs.csi.aws.com");
    let (_, reason) = status("ebs.csi.aws.com", &[shared]);
    assert!(
        reason.ends_with(": name shared in checkpoints.storageClass"),
        "{reason}"
    );
}
