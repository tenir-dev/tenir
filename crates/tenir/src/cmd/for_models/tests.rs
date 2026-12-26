// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::path::PathBuf;

use serde_json::{Value, json};
use tenir_keeper::model::size::{Choice, choose};
use tenir_keeper::model::{Checkpoint, File, Source, SourceError, Traffic, read as inspected};
use tenir_packs::Status;
use tenir_record::charter::WorkloadType;

use super::*;
use crate::cmd::onboard::gpus_finding;
use crate::cmd::preflight::gpus::tests::{
    class, cluster, cpu_node, l4_node, node, set, with_classes, with_label, with_taint,
};
use crate::cmd::preflight::gpus::{Said, judged};
use crate::cmd::preflight::{Observed, needs_of_models};

const ACCELERATOR: &str = "cloud.google.com/gke-accelerator";
const MEMORY: &str = "nvidia.com/gpu.memory";
const KUBECTL: &str = "kubectl --context lab";

/// A node with eight H100, as GPU feature discovery labels it on a cluster of
/// one's own, where every node says that it is a `k3s`.
fn h100_node(name: &str) -> Value {
    let mut node = node(
        name,
        json!({
            "node.kubernetes.io/instance-type": "k3s",
            "nvidia.com/gpu.product": "NVIDIA-H100-80GB-HBM3",
            "kubernetes.io/hostname": name,
            MEMORY: "81559",
            "nvidia.com/cuda.driver-version.full": "580.95.05",
        }),
        8,
    );
    node["allocatableCpuMillis"] = json!(207_000);
    node["allocatableMemoryBytes"] = json!(1_792_u64 << 30);
    // No taint: the Job of a proof can land here.
    node["taints"] = json!([]);
    node["schedulable"] = json!(true);
    node
}

fn without(mut node: Value, label: &str) -> Value {
    let labels = node["forModels"]["labels"].as_object_mut();
    labels.expect("labels").remove(label);
    node
}

fn on(nodes: Vec<Value>) -> Observed {
    cluster(nodes, set("anetd", "gke.gcr.io/cilium/cilium:v1.18.2"))
}

fn shared(observed: Observed) -> Observed {
    let of = |name: &str| class(name, "filestore.csi.storage.gke.io");
    with_classes(
        observed,
        json!([of("premium-rwx"), of("enterprise-rwx"), of("standard-rwx")]),
    )
}

fn settled(observed: &Observed, given: &Given) -> Settled {
    settle(&observed.collection, given).expect("the nodes were read")
}

fn ready(observed: &Observed) -> Models {
    match settled(observed, &Given::default()) {
        Settled::Ready(models) => models,
        other => panic!("{other:?}"),
    }
}

/// The template of `tenir init`, with the first team in it.
fn template() -> String {
    let args = crate::cmd::init::Init {
        dir: ".".into(),
        cluster: "lab".into(),
        ops: vec!["avery".into()],
        bot: "tenir[bot]".into(),
        from_preflight: None,
    };
    let files = crate::cmd::init::files_with_report(&args, None).expect("the files");
    files[0]
        .1
        .replacen("  teams: {}\n", "  teams: { growth: [avery] }\n", 1)
}

/// The part of the charter that is of models.
fn written(models: &Models) -> String {
    let text = charter(&template(), Some(models), Some("growth")).expect("a charter");
    let from = text.find("mayRun:").expect("mayRun");
    let to = text.find("# What each team's workloads").expect("reach");
    let last = text.find("# Where models' files").expect("checkpoints");
    format!("{}[...]\n{}", &text[from..to], &text[last..])
}

/// What a person sees where the cluster is `observed`: what `discover` says
/// of its GPUs, then what the step preflight says, the charter and the last
/// words. What a run that waits says is in the tests of the command.
fn screens(observed: &Observed, given: &Given) -> String {
    let settled = settled(observed, given);
    let finding = gpus_finding(&settled, "tenir onboard", KUBECTL);
    let mut out = format!("== discover\n{} {}\n", finding.status, finding.what);
    if let Some(fix) = &finding.fix {
        let _ = writeln!(out, "next or fix: {fix}");
    }
    if let Settled::Ready(models) = &settled {
        let _ = write!(
            out,
            "== the step preflight\n{}\n== the charter\n{}== the end\n{}",
            models.told("growth").join("\n"),
            written(models),
            models.end("lab", "growth", "", "<tenir preflight>")
        );
    }
    out
}

#[test]
fn a_cluster_with_gpus_answers_every_question() {
    let nodes = vec![l4_node("gpu-1"), l4_node("gpu-2"), cpu_node("cpu-1")];
    insta::assert_snapshot!(screens(&shared(on(nodes)), &Given::default()));
}

#[test]
fn several_types_of_gpu_and_no_shared_files() {
    let old = with_label(l4_node("gpu-old"), ACCELERATOR, "nvidia-tesla-v100");
    let plain = with_label(cpu_node("cpu-1"), "node.kubernetes.io/instance-type", "k3s");
    let nodes = vec![h100_node("big-1"), l4_node("gpu-1"), old, plain];
    insta::assert_snapshot!(screens(&on(nodes), &Given::default()));
}

#[test]
fn a_node_that_does_not_report_its_memory() {
    let nodes = vec![without(l4_node("gpu-1"), MEMORY)];
    insta::assert_snapshot!(screens(&on(nodes), &Given::default()));
}

#[test]
fn no_gpu_node_now() {
    insta::assert_snapshot!(screens(&on(vec![cpu_node("cpu-1")]), &Given::default()));
}

#[test]
fn no_gpu_node_now_and_the_flags_describe_one() {
    insta::assert_snapshot!(screens(&on(vec![cpu_node("cpu-1")]), &example()));
}

#[test]
fn a_gpu_node_that_takes_no_model() {
    let nodes = vec![with_taint(l4_node("gpu-1"), "dedicated=ml:NoSchedule")];
    insta::assert_snapshot!(screens(&on(nodes), &Given::default()));
}

/// What the example on the screen says, as the flags read it.
fn example() -> Given {
    #[derive(clap::Parser)]
    struct Flags {
        #[command(flatten)]
        gpu: GpuArgs,
    }
    let words = std::iter::once("tenir").chain(EXAMPLE.split(' '));
    let flags = <Flags as clap::Parser>::try_parse_from(words).expect("the example's flags");
    Given::of(&flags.gpu, &Given::default()).expect("the example")
}

/// What is written from the nodes passes the checks that judge a charter by
/// the same nodes, whatever they are, and nobody has to mend it.
#[test]
fn what_is_written_from_the_nodes_passes_preflight() {
    let small = |name: &str| {
        let mut node = l4_node(name);
        node["allocatableCpuMillis"] = json!(1_900);
        node["allocatableMemoryBytes"] = json!(6_u64 << 30);
        node["taints"] = json!([]);
        node["schedulable"] = json!(true);
        node
    };
    let mut two = with_label(l4_node("gpu-two"), MEMORY, "23028");
    two["forModels"]["gpus"] = json!(2);
    two["allocatableCpuMillis"] = json!(23_800);
    for nodes in [
        vec![l4_node("gpu-1")],
        vec![
            l4_node("gpu-1"),
            with_label(l4_node("gpu-2"), MEMORY, "22000"),
        ],
        vec![l4_node("gpu-1"), two],
        vec![h100_node("big-1"), h100_node("big-2")],
        vec![small("gpu-1")],
        vec![h100_node("big-1"), l4_node("gpu-1"), cpu_node("cpu-1")],
        vec![node(
            "gpu-1",
            json!({ "kubernetes.io/hostname": "gpu-1", MEMORY: "46068" }),
            4,
        )],
    ] {
        let count = nodes.len();
        // The Job that proves a model needs a node without a GPU's taint.
        let nodes = nodes.into_iter().chain([cpu_node("cpu-9")]).collect();
        let observed = shared(on(nodes));
        let models = ready(&observed);
        let charter = models.judged_by("lab", "growth").expect("a charter");
        let findings = judged(&charter, &observed.collection, Said::InFlags);
        for finding in &findings {
            assert_ne!(finding.status, Status::NotMet, "{finding:?}");
            let of_the_block = [
                "gpu-nodes",
                "gpu-room",
                "gpu-memory",
                "gpu-share",
                "storage-class",
            ];
            if of_the_block.contains(&finding.id.as_str()) {
                assert_eq!(finding.status, Status::Met, "{finding:?}");
            }
        }
        let types = findings.iter().filter(|f| f.id.as_str() == "gpu-room");
        assert_eq!(types.count(), models.gpus.len(), "{count} nodes");
    }
}

/// The memory is what the node reports, never what the GPU is sold as, and
/// the Job of a proof keeps its room where it can land.
#[test]
fn numbers_a_person_would_write() {
    let models = ready(&on(vec![h100_node("big-1")]));
    let (name, gpu) = models.gpus.first_key_value().expect("a type");
    assert_eq!(name.as_str(), "nvidia-h100-80gb-hbm3");
    assert_eq!(gpu.memory.as_str(), "81559Mi");
    assert_eq!((gpu.per_node, gpu.cpu_per_gpu.as_str()), (8, "25"));
    assert_eq!(gpu.memory_per_gpu.as_str(), "220Gi");
    let free = |node: Value| {
        let models = ready(&on(vec![node]));
        let gpu = models.gpus.into_values().next().expect("a type");
        (gpu.cpu_per_gpu.to_string(), gpu.memory_per_gpu.to_string())
    };
    let tainted = l4_node("gpu-1");
    let mut open = tainted.clone();
    open["taints"] = json!([]);
    open["schedulable"] = json!(true);
    assert_eq!(free(tainted), ("7".into(), "28Gi".into()));
    // What Tenir adds itself keeps its room too, where no other node takes it.
    assert_eq!(free(open.clone()), ("5".into(), "17Gi".into()));
    let models = ready(&on(vec![open, cpu_node("cpu-1")]));
    let gpu = models.gpus.values().next().expect("a type");
    assert_eq!(
        (gpu.cpu_per_gpu.as_str(), gpu.memory_per_gpu.as_str()),
        ("7", "28Gi")
    );
}

/// An L4 node that takes every pod, with this memory.
fn open_l4(name: &str, gib: u64) -> Value {
    let mut node = l4_node(name);
    node["taints"] = json!([]);
    node["schedulable"] = json!(true);
    node["allocatableMemoryBytes"] = json!(gib << 30);
    node
}

/// Where every pod shares the GPU nodes, a memory under what Tenir counts on
/// for a server is never written without a word.
#[test]
fn room_that_is_tight_is_said() {
    let line = |nodes: Vec<Value>| ready(&on(nodes)).types().join("\n");
    let lines = [
        line(vec![open_l4("gpu-1", 26)]),
        line(vec![open_l4("gpu-1", 9)]),
        line(vec![open_l4("gpu-1", 15), cpu_node("cpu-1")]),
        line(vec![open_l4("gpu-1", 60)]),
    ];
    insta::assert_snapshot!(lines.join("\n"));
}

/// A node without a GPU takes the pod that proves a model only where it has
/// the room: else the GPU nodes keep it, or a line says that none has.
#[test]
fn a_small_node_leaves_the_proof_its_room() {
    let small = |name: &str| {
        let mut node = cpu_node(name);
        node["allocatableCpuMillis"] = json!(1_930);
        node["allocatableMemoryBytes"] = json!(4_u64 << 30);
        node
    };
    // One that is large, and whose room other pods hold.
    let mut busy = cpu_node("cpu-1");
    busy["forModels"]["requested"] =
        json!({ "pods": 30, "cpuMillis": 7_000, "memoryBytes": 25_u64 << 30 });
    let beside = |models: &Models| {
        let gpu = models.gpus.values().next().expect("a type");
        (gpu.cpu_per_gpu.to_string(), gpu.memory_per_gpu.to_string())
    };
    for other in [small("cpu-1"), busy] {
        let models = ready(&on(vec![open_l4("gpu-1", 29), other]));
        assert_eq!(beside(&models), ("5".into(), "17Gi".into()));
        assert!(models.crowded && !models.no_room);
    }
    let models = ready(&on(vec![l4_node("gpu-1"), small("cpu-1"), small("cpu-2")]));
    assert_eq!(beside(&models), ("7".into(), "28Gi".into()));
    insta::assert_snapshot!(models.types().join("\n"));
}

/// Nodes that a person described are counted once they are there, and what
/// the charter says of one cluster is told of another with its own nodes.
#[test]
fn described_nodes_are_counted_once_they_are_there() {
    let nodes = |count: usize| {
        let gpus = (0..count).map(|n| l4_node(&format!("gpu-{n}")));
        on(gpus.chain([cpu_node("cpu-1")]).collect())
    };
    let Settled::Ready(models) = settled(&nodes(3), &example()) else {
        panic!("described");
    };
    assert!(models.types()[0].starts_with("nvidia-l4: 3 nodes with 1 GPU each. "));
    assert_eq!(models.share(), "3 GPUs of nvidia-l4");
    let Ok(Settled::Ready(there)) = kept(&nodes(1).collection, &models) else {
        panic!("written");
    };
    assert!(there.types()[0].starts_with("nvidia-l4: 1 node with 1 GPU. "));
    assert_eq!(there.share(), "3 GPUs of nvidia-l4", "as the charter says");
}

/// A memory that is given to no use is not passed over in silence.
#[test]
fn a_memory_that_is_not_used_is_said() {
    let given = |memory: &str| {
        let args = GpuArgs {
            gpu_memory: vec![memory.into()],
            ..GpuArgs::default()
        };
        Given::of(&args, &Given::default()).expect("given")
    };
    let known = on(vec![l4_node("gpu-1"), cpu_node("cpu-1")]);
    let silent = on(vec![without(l4_node("gpu-1"), MEMORY), cpu_node("cpu-1")]);
    let mut said = Vec::new();
    for memory in ["16Gi", "nvidia-l4=16Gi", "nvidia-l40=16Gi"] {
        let Settled::Ready(models) = settled(&known, &given(memory)) else {
            panic!("{memory}");
        };
        said.extend(models.types().split_off(1));
    }
    assert_eq!(
        said,
        [
            "--gpu-memory is not used: the nodes report the memory themselves.",
            "--gpu-memory nvidia-l4= is not used: its nodes report 23034Mi.",
            "--gpu-memory nvidia-l40= is not used: the nodes have nvidia-l4.",
        ]
    );
    let waits = settled(&silent, &given("nvidia-l40=16Gi")).waits("tenir onboard", KUBECTL);
    assert!(waits.expect("it waits").why.contains(&said[2]));
}

/// Two GPUs on one node beside nine nodes with one: all of them are the
/// team's, and what is left out is said with why.
#[test]
fn every_node_that_takes_a_model_counts() {
    let gpus = |mut node: Value, gpus: u64, taken: u64| {
        node["forModels"]["gpus"] = json!(gpus);
        node["forModels"]["gpusTaken"] = json!(taken);
        node
    };
    let mut two = gpus(l4_node("gpu-0"), 2, 1);
    two["allocatableCpuMillis"] = json!(15_820);
    two["allocatableMemoryBytes"] = json!(58_u64 << 30);
    let mut cordoned = l4_node("gpu-cordoned");
    cordoned["cordoned"] = json!(true);
    let mut nodes = vec![two, cpu_node("cpu-1")];
    nodes.extend((1..10).map(|n| gpus(l4_node(&format!("gpu-{n}")), 1, u64::from(n < 3))));
    let whole = shared(on(nodes.clone()));
    assert_eq!(ready(&whole).types().len(), 1, "nothing is left out");
    nodes.extend([
        cordoned,
        with_taint(l4_node("gpu-taken"), "dedicated=ml:NoSchedule"),
        with_label(l4_node("gpu-split"), "nvidia.com/gpu.replicas", "4"),
        with_taint(
            l4_node("gpu-new"),
            "node.kubernetes.io/not-ready:NoSchedule",
        ),
    ]);
    let observed = shared(on(nodes));
    let models = ready(&observed);
    assert_eq!(models.shares().map(|(_, n)| n).collect::<Vec<_>>(), [11]);
    let charter = models.judged_by("lab", "growth").expect("a charter");
    for finding in judged(&charter, &observed.collection, Said::InFlags) {
        assert_eq!(finding.status, Status::Met, "{finding:?}");
    }
    insta::assert_snapshot!(models.told("growth").join("\n"));
}

/// The same flag corrects what it said, alone, and nothing else.
#[test]
fn what_was_said_of_gpus_can_be_said_again() {
    let again = |kept: &Given, change: GpuArgs| Given::of(&change, kept);
    let smaller = GpuArgs {
        gpu_memory: vec!["22000 MiB".into()],
        cpu_per_gpu: Some("4".into()),
        ..GpuArgs::default()
    };
    let given = again(&example(), smaller).expect("again");
    let gpu = given.described.expect("described");
    assert_eq!(gpu.memory.as_str(), "22000Mi");
    assert_eq!((gpu.cpu_per_gpu.as_str(), gpu.per_node), ("4", 1));
    assert_eq!(gpu.memory_per_gpu.as_str(), "19Gi");
    assert_eq!(
        again(&example(), GpuArgs::default()).expect("kept"),
        example()
    );
    let of = |memory: &str| GpuArgs {
        gpu_memory: vec![memory.into()],
        ..GpuArgs::default()
    };
    let one = again(&Given::default(), of("nvidia-l4=23034Mi")).expect("one");
    let two = again(&one, of("nvidia-tesla-t4=15360Mi")).expect("two");
    assert_eq!(two.memory_of.len(), 2);
    let why = again(
        &Given::default(),
        GpuArgs {
            gpu_nodes: Some("pool=gpu".into()),
            gpus_per_node: Some(1),
            ..GpuArgs::default()
        },
    );
    assert_eq!(
        why.expect_err("not whole").to_string(),
        "nodes with GPUs that are not there yet are described whole: add --gpu-memory, --cpu-per-gpu and --memory-per-gpu"
    );
}

/// A team whose name is too long for its models' namespace is told before
/// anything is read.
#[test]
fn a_team_name_that_models_do_not_allow_is_refused() {
    assert!(team_fits("growth").is_ok());
    let long = "a".repeat(tenir_record::model::TEAM_NAME_MAX + 1);
    let why = team_fits(&long).expect_err("too long").to_string();
    assert!(
        why.starts_with("--team aaa") && why.contains("at most"),
        "{why}"
    );
}

/// Only what is missing is asked, an answer that does not read is asked
/// again, and then nothing is missing.
#[test]
fn a_terminal_is_asked_only_for_what_no_node_says() {
    let mut asked = Vec::new();
    let mut run = |observed: &Observed, answers: &[&str]| {
        let mut given = Given::default();
        let mut answers = answers.iter();
        let before = settled(observed, &given);
        ask(&before, &mut given, KUBECTL, &mut |question| {
            asked.push(question.to_owned());
            let answer = answers.next().context("asked more than was missing")?;
            asked.push(format!("> {answer}"));
            Ok((*answer).to_owned())
        })
        .expect("asked");
        assert_eq!(answers.next(), None, "asked less");
        settled(observed, &given)
    };
    let answered = run(
        &on(vec![cpu_node("cpu-1")]),
        &[
            "cloud.google.com/gke-accelerator=nvidia-l4",
            "24",
            "23034Mi",
            "1",
            "6",
            "19Gi",
        ],
    );
    let described = settled(&on(vec![cpu_node("cpu-1")]), &example());
    assert_eq!(answered, described);
    let silent = on(vec![without(l4_node("gpu-1"), MEMORY)]);
    assert!(matches!(run(&silent, &["23034Mi"]), Settled::Ready(_)));
    let known = on(vec![l4_node("gpu-1")]);
    assert!(matches!(run(&known, &[]), Settled::Ready(_)));
    insta::assert_snapshot!(asked.join("\n"));
}

#[test]
fn the_memory_of_several_types_is_given_by_name() {
    let t4 = with_label(l4_node("gpu-2"), ACCELERATOR, "nvidia-tesla-t4");
    let observed = on(vec![without(l4_node("gpu-1"), MEMORY), without(t4, MEMORY)]);
    let waits = settled(&observed, &Given::default()).waits("tenir onboard", KUBECTL);
    assert_eq!(
        waits.expect("it waits").run.as_deref(),
        Some(
            "tenir onboard --for models --gpu-memory nvidia-l4=<size> --gpu-memory nvidia-tesla-t4=<size>"
        )
    );
    let both = GpuArgs {
        gpu_memory: vec!["nvidia-l4=23034Mi".into(), "nvidia-tesla-t4=15360Mi".into()],
        ..GpuArgs::default()
    };
    let given = Given::of(&both, &Given::default()).expect("both");
    let Settled::Ready(models) = settled(&observed, &given) else {
        panic!("both are given");
    };
    let memory: Vec<&str> = models.gpus.values().map(|g| g.memory.as_str()).collect();
    assert_eq!(memory, ["23034Mi", "15360Mi"]);
}

/// A charter for models takes tasks later, with what the guide says to add.
#[test]
fn a_charter_for_models_can_take_tasks_later() {
    let models = ready(&on(vec![l4_node("gpu-1")]));
    let text = charter(&template(), Some(&models), Some("growth")).expect("a charter");
    for word in [
        "snapshotStorage",
        "imageCredentialProvider",
        "databaseVolume",
        "draft",
        "gvisor",
    ] {
        assert!(!text.contains(word), "{word} is of tasks: {text}");
    }
    let needs = needs_of_models(&read(&text).expect("a charter"));
    assert!(!needs.contains("agent-substrate") && !needs.contains("ax"));
    let text = text
        .replacen(
            "mayRun:\n",
            "mayRun:\n  - { type: task, sandbox: gvisor }\n",
            1,
        )
        .replacen(
            "allocations:\n",
            "allocations:\n  draft: { cpu: 500m, memory: 512Mi, atOnce: 1, expiresAfter: 72h }\n",
            1,
        );
    let both = read(&text).expect("a charter for both");
    let kinds: Vec<WorkloadType> = both.may_run.iter().map(|m| m.kind).collect();
    assert_eq!(kinds, [WorkloadType::Task, WorkloadType::Model]);
    assert!(needs_of_models(&both).contains("agent-substrate"));
}

#[test]
fn an_init_without_a_cluster_writes_an_example() {
    let text = charter(&template(), None, None).expect("a charter");
    let from = text.find("mayRun:").expect("mayRun");
    let to = text.find("# What each team's workloads").expect("reach");
    insta::assert_snapshot!(&text[from..to]);
}

/// A checkpoint that the inspection's own tests read, without its weights.
struct Fixture {
    name: String,
    root: PathBuf,
    files: Vec<File>,
}

impl Fixture {
    /// The bytes before the tensors of a file of weights made here.
    const HEADER: u64 = 208;

    fn of(model: &str) -> Self {
        let folder = model.rsplit('/').next().expect("a name").to_lowercase();
        let crates = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let root = [
            "tests/fixtures/models",
            "../tenir-keeper/tests/fixtures/models",
        ]
        .map(|models| crates.join(models).join(&folder))
        .into_iter()
        .find(|root| root.is_dir())
        .expect(model);
        let list = std::fs::read(root.join("files.json")).expect(model);
        let list: Vec<Value> = serde_json::from_slice(&list).expect("a list");
        let mut fixture = Self {
            name: model.to_owned(),
            root,
            files: Vec::new(),
        };
        for file in list.iter().filter(|f| f["type"] == "file") {
            let path = file["path"].as_str().expect("a path").to_owned();
            let held = fixture.held(&path);
            let size = file["size"].as_u64().expect("a size");
            fixture.files.push(File {
                size: match held {
                    // A trimmed file is as large as what is left of it.
                    Some(held) if path.ends_with(".json") => held.len() as u64,
                    _ => size,
                },
                hash: "git:00".into(),
                path,
            });
        }
        fixture
    }

    fn held(&self, path: &str) -> Option<Vec<u8>> {
        if path == "tokenizer_config.json" {
            return Some(b"{}".into());
        }
        let whole = std::fs::read(self.root.join(path));
        whole
            .or_else(|_| std::fs::read(self.root.join(format!("{path}.header"))))
            .ok()
    }

    /// The start of a file of weights: one tensor that fills it.
    fn header(&self, path: &str) -> Vec<u8> {
        let index = self
            .held("model.safetensors.index.json")
            .unwrap_or_default();
        let index: Value = serde_json::from_slice(&index).unwrap_or_default();
        let map = index["weight_map"].as_object();
        let tensor = map
            .and_then(|map| map.iter().find(|(_, file)| *file == path))
            .map_or("w", |(name, _)| name);
        let size = self.files.iter().find(|f| f.path == path).map(|f| f.size);
        let end = size.expect("a listed file") - Self::HEADER;
        let json = format!(r#"{{"{tensor}":{{"dtype":"BF16","data_offsets":[0,{end}]}}}}"#);
        let mut header = (Self::HEADER - 8).to_le_bytes().to_vec();
        header.extend(format!("{json:200}").bytes());
        header
    }
}

impl Source for Fixture {
    fn name(&self) -> &str {
        &self.name
    }
    fn has_credential(&self) -> bool {
        false
    }
    async fn commit(&self, _: &str) -> Result<String, SourceError> {
        Ok("c0".into())
    }
    async fn files(&self, _: &str) -> Result<Vec<File>, SourceError> {
        Ok(self.files.clone())
    }
    async fn read(&self, _: &str, file: &File, _: u64) -> Result<Vec<u8>, SourceError> {
        self.held(&file.path).ok_or(SourceError::NoFile)
    }
    async fn range(
        &self,
        _: &str,
        path: &str,
        start: u64,
        len: u64,
    ) -> Result<Vec<u8>, SourceError> {
        let held = self.held(path).unwrap_or_else(|| self.header(path));
        let (start, end) = (start as usize, (start + len) as usize);
        held.get(start..end)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| SourceError::NoAnswer("past what is held".into()))
    }
}

/// The GPUs that a declared `checkpoint` gets on a cluster with `types`.
fn chosen(checkpoint: &Checkpoint, types: &[(&str, u64)]) -> Option<Choice> {
    let mut models = Models::default();
    for (name, gib) in types {
        let gpu = GpuType {
            nodes: BTreeMap::from([("gpu".to_owned(), (*name).to_owned())]),
            memory: Quantity::parse(&format!("{gib}Gi")).expect("a size"),
            ..example().described.expect("a type")
        };
        models.gpus.insert(Name::new(*name).expect("a name"), gpu);
    }
    let charter = models.judged_by("lab", "growth").expect("a charter");
    let team = Name::new("growth").expect("a name");
    let longest = Traffic {
        prompt_tokens: 8_000,
        answer_tokens: 1_000,
    };
    choose(checkpoint, &charter, &team, &[], &BTreeMap::new(), longest).ok()
}

/// Each model that onboarding names has room to work in on one GPU of the
/// memory beside it, as Tenir chooses the GPUs of a declared one, and not on
/// one of 1 GiB less. And of several types, onboarding names the one that is
/// chosen.
#[tokio::test]
async fn the_first_models_fit_as_a_declared_one_is_judged() {
    let mut least = Vec::new();
    let mut checkpoints = BTreeMap::new();
    for (model, _) in FIRST {
        let checkpoint = inspected(&Fixture::of(model), "main").await.expect(model);
        let fits = |gib: &u64| {
            chosen(&checkpoint, &[("gpu", *gib)]).is_some_and(|c| c.roomy && c.fit.gpus == 1)
        };
        least.push((model, (1..200).find(fits).expect(model)));
        checkpoints.insert(model, checkpoint);
    }
    assert_eq!(least, FIRST);
    for types in [
        &[("a", 79), ("b", 22)][..],
        &[("a", 22), ("b", 79), ("c", 141)],
        &[("a", 45), ("b", 22), ("c", 22)],
        &[("a", 16), ("b", 22), ("c", 24)],
        &[("a", 15), ("b", 11)],
    ] {
        let mut models = Models::default();
        for (name, gib) in types {
            let mut gpu = example().described.expect("a type");
            gpu.memory = Quantity::parse(&format!("{gib}Gi")).expect("a size");
            models.gpus.insert(Name::new(*name).expect("a name"), gpu);
        }
        let (model, gpu) = models.first_model().expect("a model");
        let choice = chosen(&checkpoints[model], types).expect("a choice");
        assert_eq!(&choice.gpu, gpu, "{model} on {types:?}");
    }
}

/// While this build serves no model, one sentence says so.
#[test]
fn a_build_that_serves_no_model_opens_for_none() {
    assert!(open(Purpose::Tasks).is_ok());
    if served() {
        assert!(open(Purpose::Models).is_ok());
    } else {
        let why = open(Purpose::Models).expect_err("not yet").to_string();
        let version = env!("CARGO_PKG_VERSION");
        assert_eq!(
            why,
            format!("Tenir {version} does not serve models yet, so nothing was changed")
        );
    }
}
