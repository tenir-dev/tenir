// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The Jobs that prove a version of a model: what runs in them, what they may
//! reach, and what the record holds around them, rendered from
//! `fixtures/packs/models`. The rules of the guard on the keeper's right are
//! evaluated here, on the Job and on what is not that Job. Nothing here has
//! run on a cluster.

use std::path::Path;

use k8s_openapi::api::admissionregistration::v1::{
    ValidatingAdmissionPolicy, ValidatingAdmissionPolicyBinding,
};
use k8s_openapi::api::networking::v1::NetworkPolicy;
use k8s_openapi::api::rbac::v1::{Role, RoleBinding};
use serde_json::{Value, json};
use tenir_packs::Index;
use tenir_packs::render::model_proof::{
    self, GO, Images, PROOF_CPU_M, PROOF_MEMORY_MI, Plan, Proof, TRIES, called, proof_guard,
    proof_job, proof_name,
};
use tenir_packs::render::{ArgoCd, Generated, model_fetch, render};
use tenir_record::model::{ID_LEN, ModelPhase, NAME_MAX};
use tenir_record::traffic::{CLASS_NAME_MAX, Traffic};
use tenir_record::values::ModelSource;
use tenir_record::{Charter, Name, Platform, Snapshot};

const NAMESPACE: &str = "tenir-models-support";
const PROOF: &str = "platform/lab/system/tenir-models-support/proof.yaml";
const RIGHT: &str = "platform/lab/system/tenir-models-support/keeper-proof.yaml";
const FETCH: &str = "platform/lab/system/tenir-models-support/fetch.yaml";
const CA: &str = "-----BEGIN CERTIFICATE-----\nMII\n-----END CERTIFICATE-----\n";
const POD: &str = "/spec/template/spec";

/// The accepted classes of each of the fixture's models.
const TRAFFIC: [&str; 2] = [
    "
chat:
  shape: { prompt: 2300, sharedPrefix: 2000, output: 250, turns: 8, gap: 60s }
  slo: { ttft: 1s, tpot: 50ms, goodput: 99% }
documents:
  shape: { prompt: 30000-100000, output: 300 }
  slo: { ttft: 5s, tpot: 80ms, goodput: 95% }
batch:
  shape: { prompt: 1500, sharedPrefix: 400, output: 120 }
  sheddable: true
",
    "
chat:
  shape: { prompt: 2000, output: 300 }
  slo: { ttft: 1s, tpot: 50ms, goodput: 99% }
",
];

fn lab() -> Name {
    Name::new("lab").unwrap()
}

/// The record of the fixture, changed by `edit`. A model whose files are no
/// longer fetched has no size of a volume, as the keeper would leave it.
fn record(edit: impl Fn(&mut Platform, &mut Charter)) -> Snapshot {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/packs/models");
    let (mut record, errors) = Snapshot::from_dir(&root).expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    let platform = record.platforms.get_mut(&lab()).unwrap();
    let charter = record.charters.get_mut(&lab()).unwrap();
    edit(platform, charter);
    for model in &mut platform.models {
        if charter.volume_size(&model.versions).is_none() {
            model.volume_size = None;
        }
    }
    record
}

/// The record with the last version of its first model, which has three
/// classes, being proven too.
fn both(platform: &mut Platform, _: &mut Charter) {
    let versions = &mut platform.models[0].versions;
    versions[0].weight = 100;
    (versions[1].phase, versions[1].weight) = (ModelPhase::Proving, 0);
}

/// A charter that names no class of volumes, so that the files of a model are
/// in the server's own pod.
fn no_volume(platform: &mut Platform, charter: &mut Charter) {
    both(platform, charter);
    charter.checkpoints.as_mut().unwrap().storage_class = None;
}

fn rendered(record: &Snapshot) -> Generated {
    let packs = Index::builtin().expect("the packs in packs/ load");
    render(record, &lab(), &packs, &ArgoCd).unwrap_or_else(|e| panic!("{e:#?}"))
}

fn objects(tree: &Generated, path: &str) -> Vec<Value> {
    let file = tree.files.iter().find(|(p, _)| p.to_string() == path);
    let (_, bytes) = file.unwrap_or_else(|| panic!("no {path}"));
    serde_saphyr::from_multiple(std::str::from_utf8(bytes).unwrap()).unwrap()
}

fn object(tree: &Generated, path: &str, kind: &str) -> Value {
    let mut found = objects(tree, path)
        .into_iter()
        .filter(|o| o["kind"] == kind);
    let one = found
        .next()
        .unwrap_or_else(|| panic!("no {kind} in {path}"));
    assert_eq!(found.next(), None, "one {kind} in {path}");
    one
}

/// The object as its type reads it, which loses no field of it.
fn typed<T: serde::de::DeserializeOwned + serde::Serialize>(object: &Value) -> T {
    let read: T = serde_json::from_value(object.clone()).unwrap();
    assert_eq!(&serde_json::to_value(&read).unwrap(), object);
    read
}

fn images(record: &Snapshot) -> Images {
    let packs = Index::builtin().unwrap();
    model_proof::images(&record.platforms[&lab()], &record.charters[&lab()], &packs).unwrap()
}

/// The Jobs that prove the last version of one of the fixture's models, at
/// their first try.
fn jobs_of(record: &Snapshot, model: usize) -> Vec<Value> {
    jobs_at(record, model, 1).unwrap()
}

fn jobs_at(record: &Snapshot, model: usize, nth: u32) -> Result<Vec<Value>, String> {
    let charter = &record.charters[&lab()];
    let traffic: Traffic = serde_saphyr::from_str(TRAFFIC[model]).unwrap();
    let model = &record.platforms[&lab()].models[model];
    let version = model.versions.last().unwrap();
    let plans = Plan::all(model, version, &traffic, 1).unwrap();
    let job = |plan| {
        proof_job(&Proof {
            model,
            version,
            charter,
            plan,
            nth,
            images: &images(record),
            door_ca: CA,
        })
        .map(|job| serde_json::to_value(job).unwrap())
    };
    plans.iter().map(job).collect()
}

fn containers(job: &Value) -> impl Iterator<Item = &Value> {
    let pod = job.pointer(POD).unwrap();
    let init = pod["initContainers"].as_array().unwrap();
    init.iter().chain(pod["containers"].as_array().unwrap())
}

/// The Job of one class, as the keeper will create it.
#[test]
fn the_job_that_proves_a_class() {
    let job = &jobs_of(&record(both), 1)[0];
    insta::assert_snapshot!(serde_saphyr::to_string(job).unwrap());
}

/// All classes at once are one Job more, which has the classes in its plan and
/// is otherwise the same.
#[test]
fn the_job_that_proves_all_classes_together() {
    let jobs = jobs_of(&record(both), 0);
    let names: Vec<&str> = jobs
        .iter()
        .map(|j| j["metadata"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "support-assistant-fa78ff25-chat-1",
            "support-assistant-fa78ff25-documents-1",
            "support-assistant-fa78ff25-batch-1",
            "support-assistant-fa78ff25-1",
        ]
    );
    let plan = |job: &Value| -> Plan {
        let args = &job.pointer(POD).unwrap()["containers"][0]["args"];
        serde_json::from_str(args[4].as_str().unwrap()).unwrap()
    };
    let sent: Vec<usize> = jobs.iter().map(|j| plan(j).classes.len()).collect();
    assert_eq!(sent, [1, 1, 1, 3]);
    let but_its_plan = |job: &Value| {
        let mut job = job.clone();
        job["metadata"]["name"] = Value::Null;
        job["spec"]["activeDeadlineSeconds"] = Value::Null;
        let pod = job.pointer_mut(POD).unwrap();
        pod["containers"][0]["args"][4] = Value::Null;
        pod["volumes"][1]["projected"]["sources"][0]["serviceAccountToken"]["expirationSeconds"] =
            Value::Null;
        job
    };
    for job in &jobs {
        assert_eq!(but_its_plan(job), but_its_plan(&jobs[0]));
        // The Job says what it proves, as its plan does.
        let plan = plan(job);
        assert_eq!(
            job["metadata"]["annotations"]["tenir.dev/proof-of"],
            plan.of
        );
        assert_eq!(job["spec"]["activeDeadlineSeconds"], plan.most_seconds());
    }
}

/// Each try of a Job has a name of its own, so that the one before it stays
/// with what it cost. The longest names that the record takes still make a
/// Job, and the names of its pods, that Kubernetes takes.
#[test]
fn the_name_of_a_job_fits() {
    let record = record(both);
    let mut model = record.platforms[&lab()].models[1].clone();
    model.name = Name::new("m".repeat(NAME_MAX)).unwrap();
    let class = Name::new("c".repeat(CLASS_NAME_MAX)).unwrap();
    let name = proof_name(&model, &model.versions[0], Some(&class), TRIES);
    assert_eq!(name.len(), NAME_MAX + ID_LEN + CLASS_NAME_MAX + 4);
    assert!(name.len() <= 63, "{name}");
    let all = proof_name(&model, &model.versions[0], None, TRIES);
    assert!(name.ends_with(&format!("-{class}-{TRIES}")) && all.ends_with(&format!("-{TRIES}")));

    let record = self::record(both);
    let mut names = Vec::new();
    for nth in 1..=TRIES {
        for job in jobs_at(&record, 0, nth).unwrap() {
            names.push(job["metadata"]["name"].as_str().unwrap().to_owned());
        }
    }
    assert_eq!(names.len(), 12);
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 12);
    for nth in [0, TRIES + 1] {
        assert!(jobs_at(&record, 0, nth).is_err());
    }
}

/// Where the charter names no class of volumes, the pod fetches the tokenizer
/// first, and none of the weights. Files in a volume of the team's own are
/// read where they are.
#[test]
fn the_tokenizer_is_that_of_the_model_s_files() {
    let from = |record: &Snapshot, model: usize| {
        let job = jobs_of(record, model).remove(0);
        let pod = job.pointer(POD).unwrap();
        let init = pod["initContainers"].as_array().unwrap();
        let mount = init.last().unwrap()["volumeMounts"][1].clone();
        assert_eq!(mount["readOnly"], true);
        let fetcher = (init.len() == 2).then(|| init[0].clone());
        (pod["volumes"][2].clone(), mount["subPath"].clone(), fetcher)
    };
    let placed = record(both);
    let (volume, folder, fetcher) = from(&placed, 1);
    assert_eq!(
        volume["persistentVolumeClaim"]["claimName"],
        "triage-checkpoints"
    );
    assert!(model_fetch::is_checkpoint_folder(folder.as_str().unwrap()));
    assert_eq!(fetcher, None);

    let own = |source: &str| {
        let source = ModelSource::parse(source).unwrap();
        let record = record(move |p, _| p.models[1].versions[0].source = source.clone());
        from(&record, 1)
    };
    let (volume, folder, fetcher) = own("pvc://acme/models/triage");
    assert_eq!(volume["persistentVolumeClaim"]["claimName"], "acme");
    assert_eq!((folder, fetcher), (json!("models/triage"), None));
    assert_eq!(own("pvc://acme").1, Value::Null);

    let (volume, folder, fetcher) = from(&record(no_volume), 0);
    assert_eq!(volume["emptyDir"], json!({ "sizeLimit": "1Gi" }));
    assert_eq!(folder, Value::Null);
    insta::assert_snapshot!(serde_saphyr::to_string(&fetcher.unwrap()).unwrap());
    let (_, _, store) = from(&record(no_volume), 1);
    let store = store.unwrap();
    let keys: Vec<&str> = store["env"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        [
            "STORAGE_ALLOW_PATTERNS",
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_ENDPOINT_URL",
            "AWS_REGION"
        ]
    );
}

/// Only the proof's account gets past the door to a version that is being
/// proven, so what its pod holds is told here: one token that the door alone
/// takes, in Tenir's own container, no token for Kubernetes, no Secret, and no
/// GPU. Every container is held to the restricted level.
#[test]
fn a_proof_holds_the_door_s_token_and_nothing_else() {
    for record in [record(both), record(no_volume)] {
        for job in [jobs_of(&record, 0), jobs_of(&record, 1)].concat() {
            let pod = job.pointer(POD).unwrap();
            assert_eq!(pod["serviceAccountName"], "tenir-proof");
            assert_eq!(pod["automountServiceAccountToken"], false);
            let volumes = pod["volumes"].as_array().unwrap();
            let tokens: Vec<&Value> = volumes
                .iter()
                .filter(|v| !v["projected"].is_null())
                .collect();
            assert_eq!(tokens.len(), 1);
            let sources = tokens[0]["projected"]["sources"].as_array().unwrap();
            assert_eq!(sources.len(), 1);
            let token = &sources[0]["serviceAccountToken"];
            assert_eq!(token["audience"], "https://door.tenir-models.svc");
            assert!((3_600..=86_400).contains(&token["expirationSeconds"].as_u64().unwrap()));
            for container in containers(&job) {
                let holds = container["volumeMounts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|m| m["name"] == tokens[0]["name"]);
                assert_eq!(holds, container["name"] == "proof");
                let security = &container["securityContext"];
                assert_eq!(security["allowPrivilegeEscalation"], false);
                assert_eq!(security["capabilities"], json!({ "drop": ["ALL"] }));
                assert_eq!(
                    security["readOnlyRootFilesystem"],
                    container["name"] != "tokenizer"
                );
                for amounts in ["requests", "limits"] {
                    let amounts = container["resources"][amounts].as_object().unwrap();
                    assert!(amounts.keys().all(|k| k == "cpu" || k == "memory"));
                }
            }
            assert_eq!(pod["securityContext"]["runAsNonRoot"], true);
            assert_eq!(
                pod["securityContext"]["seccompProfile"]["type"],
                "RuntimeDefault"
            );
            let kinds: Vec<&String> = volumes
                .iter()
                .flat_map(|v| v.as_object().unwrap().keys())
                .filter(|k| *k != "name")
                .collect();
            assert!(
                !kinds.iter().any(|k| *k == "secret" || *k == "hostPath"),
                "{kinds:?}"
            );
            // A Secret is there for the source of the files alone.
            let text = pod["containers"].to_string();
            assert!(!text.contains("secretKeyRef"), "{text}");
        }
    }
}

/// The proof's room in the quota is its own, beside a fetch's: it never waits
/// for one while the version it proves holds GPUs.
#[test]
fn a_proof_has_room_in_the_quota() {
    let amount = |value: &Value| {
        let text = value.as_str().unwrap();
        let (number, unit) = text.split_at(text.trim_end_matches(char::is_alphabetic).len());
        let by = match unit {
            "m" | "Mi" => 1,
            "" => 1_000,
            "Gi" => 1_024,
            unit => panic!("{unit}"),
        };
        number.parse::<u64>().unwrap() * by
    };
    for job in jobs_of(&record(both), 0) {
        let sum = |what: &str| -> u64 {
            containers(&job)
                .map(|c| amount(&c["resources"]["requests"][what]))
                .sum()
        };
        assert_eq!((sum("cpu"), sum("memory")), (PROOF_CPU_M, PROOF_MEMORY_MI));
    }
    // The container that fetches a tokenizer runs before the others and is
    // smaller than they are, so it needs no room of its own.
    let job = &jobs_of(&record(no_volume), 0)[0];
    let first = containers(job).next().unwrap();
    assert!(amount(&first["resources"]["requests"]["cpu"]) <= PROOF_CPU_M);
    assert!(amount(&first["resources"]["requests"]["memory"]) <= PROOF_MEMORY_MI);
}

/// Whether a selector takes a pod with these labels.
fn selects(selector: &Value, labels: &serde_json::Map<String, Value>) -> bool {
    let equal = selector["matchLabels"].as_object();
    let equal = equal.is_none_or(|all| all.iter().all(|(k, v)| labels.get(k) == Some(v)));
    let mut expressions = selector["matchExpressions"]
        .as_array()
        .into_iter()
        .flatten();
    equal
        && expressions.all(|e| {
            let value = labels.get(e["key"].as_str().unwrap());
            let listed =
                value.is_some_and(|v| e["values"].as_array().is_some_and(|l| l.contains(v)));
            match e["operator"].as_str().unwrap() {
                "In" => listed,
                "NotIn" => !listed,
                "Exists" => value.is_some(),
                "DoesNotExist" => value.is_none(),
                other => panic!("{other}"),
            }
        })
}

/// A proof reaches DNS and the models' door. One policy holds its pods, and
/// no label of theirs makes them a model's server or router: no Service, pool
/// or scraper of the record finds them.
#[test]
fn a_proof_reaches_the_door_alone_and_nothing_finds_it() {
    let placed = record(both);
    let tree = rendered(&placed);
    let policy = object(&tree, PROOF, "NetworkPolicy");
    let policy: NetworkPolicy = serde_json::from_value(policy).unwrap();
    let spec = serde_json::to_value(policy.spec.unwrap()).unwrap();
    let dns =
        json!({ "ports": [{ "protocol": "UDP", "port": 53 }, { "protocol": "TCP", "port": 53 }] });
    let door = json!({
        "to": [{
            "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "tenir-models" } },
            "podSelector": { "matchLabels": { "app.kubernetes.io/name": "door" } },
        }],
        "ports": [{ "protocol": "TCP", "port": 8443 }],
    });
    assert_eq!(spec["policyTypes"], json!(["Ingress", "Egress"]));
    assert_eq!(spec["ingress"].as_array().map_or(0, Vec::len), 0);
    assert_eq!(spec["egress"], json!([dns, door]));
    // One that fetches its tokenizer reaches port 443 too, as a server that
    // fetches its files does.
    let fetching = object(&rendered(&record(no_volume)), PROOF, "NetworkPolicy");
    assert_eq!(
        fetching["spec"]["egress"],
        json!([dns, door, { "ports": [{ "protocol": "TCP", "port": 443 }] }])
    );

    let jobs = jobs_of(&placed, 0);
    let labels = jobs[0].pointer("/spec/template/metadata/labels").unwrap();
    let labels = labels.as_object().unwrap();
    let names: Vec<&String> = labels.keys().collect();
    assert_eq!(
        names,
        [
            "app.kubernetes.io/managed-by",
            "tenir.dev/job",
            "tenir.dev/model",
            "tenir.dev/team"
        ]
    );
    let mut looked_at = Vec::new();
    for path in tree.files.keys().map(ToString::to_string) {
        if !path.ends_with(".yaml") {
            continue;
        }
        for object in objects(&tree, &path) {
            let kind = object["kind"].as_str().unwrap_or_default();
            // Of the namespace itself, or of every namespace.
            let there = object["metadata"]["namespace"] == NAMESPACE;
            let selector = match kind {
                "NetworkPolicy" => &object["spec"]["podSelector"],
                "Service" => &json!({ "matchLabels": object["spec"]["selector"] }),
                "PodMonitor" | "InferencePool" | "PodDisruptionBudget" => {
                    &object["spec"]["selector"]
                }
                _ => continue,
            };
            if there {
                looked_at.push(kind.to_owned());
                assert_eq!(selects(selector, labels), path == PROOF, "{path}: {object}");
            }
        }
    }
    for kind in ["NetworkPolicy", "Service", "InferencePool"] {
        assert!(
            looked_at.iter().any(|k| k == kind),
            "no {kind}: {looked_at:?}"
        );
    }
}

/// The account that the door lets in to a version that is being proven is
/// this one. Nothing in the record runs as it, may make a token of it, or
/// gives it a right.
#[test]
fn nothing_else_of_the_record_uses_the_account() {
    let tree = rendered(&record(both));
    let account = object(
        &tree,
        "platform/lab/system/tenir-models-support/models.yaml",
        "ServiceAccount",
    );
    assert_eq!(account["metadata"]["name"], "tenir-proof");
    assert_eq!(account["automountServiceAccountToken"], false);
    for path in tree.files.keys().map(ToString::to_string) {
        if !path.ends_with(".yaml") {
            continue;
        }
        for object in objects(&tree, &path) {
            let kind = object["kind"].as_str().unwrap_or_default();
            let text = object.to_string();
            assert!(
                !text.contains("\"serviceAccountName\":\"tenir-proof\""),
                "{path}"
            );
            if kind.ends_with("RoleBinding") {
                assert!(
                    !object["subjects"].to_string().contains("tenir-proof"),
                    "{path}"
                );
            }
            if kind == "Role" && object["metadata"]["namespace"] == NAMESPACE {
                let rules = object["rules"].to_string();
                assert!(!rules.contains("serviceaccounts"), "{path}: {rules}");
                assert!(!rules.contains("pods/exec"), "{path}: {rules}");
            }
        }
    }
}

/// The account pulls the images of the charter's registry with its Secret,
/// so the Job names none, and what the pack pins comes from its mirror.
#[test]
fn a_mirror_has_all_the_images_of_a_proof() {
    let mirrored = record(|p, c| {
        no_volume(p, c);
        let registry = "{ wraps: registry.example.com/acme/agents, mirror: registry.example.com/acme/mirror, pushSecret: push, pullSecret: tenir-pull }";
        c.registry = Some(serde_saphyr::from_str(registry).unwrap());
    });
    let tree = rendered(&mirrored);
    let account = object(
        &tree,
        "platform/lab/system/tenir-models-support/models.yaml",
        "ServiceAccount",
    );
    assert_eq!(
        account["imagePullSecrets"],
        json!([{ "name": "tenir-pull" }])
    );
    let packs = Index::builtin().unwrap();
    let pinned = &packs.get("kserve").unwrap().images["loadGenerator"].to_string();
    let digest = pinned.split_once('@').unwrap().1;
    let job = &jobs_of(&mirrored, 0)[0];
    for container in containers(job) {
        let image = container["image"].as_str().unwrap();
        // Tenir's own is where the platform's other parts pull it from.
        if container["name"] == "proof" {
            assert_eq!(image, images(&mirrored).tenir);
            continue;
        }
        assert!(
            image.starts_with("registry.example.com/acme/mirror/"),
            "{image}"
        );
        assert!(image.contains("@sha256:"), "{image}");
        assert_eq!(image.ends_with(digest), container["name"] == "load");
    }
    let policy = object(&tree, PROOF, "ValidatingAdmissionPolicy");
    assert_eq!(refusals(&policy, "CREATE", job), Vec::<String>::new());
}

/// The door has the path that a proof calls, for a version that is being
/// proven and for no other.
#[test]
fn the_door_has_the_path_of_the_proof() {
    let placed = record(both);
    let tree = rendered(&placed);
    let door: String = tree
        .files
        .iter()
        .filter(|(p, _)| p.to_string().contains("/door/"))
        .map(|(_, bytes)| String::from_utf8(bytes.clone()).unwrap())
        .collect();
    for model in &placed.platforms[&lab()].models {
        for version in &model.versions {
            let called = called(model, version);
            assert_eq!(
                door.contains(&format!("/{called}/v1")),
                version.phase == ModelPhase::Proving,
                "{called}"
            );
        }
    }
}

/// The keeper may start a proof, follow it, read its result and delete it, in
/// the team's namespace alone, and that right comes after both guards.
#[test]
fn the_keeper_s_right_is_this_and_no_more() {
    let tree = rendered(&record(both));
    let role: Role = typed(&object(&tree, RIGHT, "Role"));
    assert_eq!(role.metadata.name.as_deref(), Some("tenir-keeper-proof"));
    assert_eq!(role.metadata.namespace.as_deref(), Some(NAMESPACE));
    assert_eq!(
        serde_json::to_value(role.rules).unwrap(),
        json!([
            { "apiGroups": ["batch"], "resources": ["jobs"], "verbs": ["create", "get", "list", "watch", "delete"] },
            { "apiGroups": [""], "resources": ["pods"], "verbs": ["get", "list"] },
            { "apiGroups": [""], "resources": ["pods/log"], "verbs": ["get"] },
        ])
    );
    let binding: RoleBinding = typed(&object(&tree, RIGHT, "RoleBinding"));
    assert_eq!(binding.metadata.namespace.as_deref(), Some(NAMESPACE));
    assert_eq!(
        (
            binding.role_ref.kind.as_str(),
            binding.role_ref.name.as_str()
        ),
        ("Role", "tenir-keeper-proof")
    );
    assert_eq!(
        serde_json::to_value(binding.subjects).unwrap(),
        json!([{ "kind": "ServiceAccount", "name": "tenir-keeper", "namespace": "tenir-system" }])
    );
    assert_eq!(objects(&tree, RIGHT).len(), 2);

    let waves = |path: &str| -> Vec<u32> {
        let wave = |o: &Value| {
            let wave = &o["metadata"]["annotations"]["argocd.argoproj.io/sync-wave"];
            wave.as_str().unwrap().parse().unwrap()
        };
        objects(&tree, path).iter().map(wave).collect()
    };
    let rights = [waves(RIGHT), waves(&FETCH.replace("fetch", "keeper-fetch"))].concat();
    let (fetch, proof) = (waves(FETCH), waves(PROOF));
    // This guard leaves a fetch to the other one, which is there first.
    assert!(fetch.iter().max() < proof.iter().min());
    assert!(proof.iter().max() < rights.iter().min());
}

/// What the guard says of a Job that the keeper creates, or of one that it
/// deletes: the words of each rule that refuses. A rule that does not
/// evaluate refuses, as the policy fails closed.
fn refusals(policy: &Value, operation: &str, job: &Value) -> Vec<String> {
    let rules = policy["spec"]["validations"].as_array().unwrap();
    rules
        .iter()
        .filter(|rule| !holds(&rule["expression"], operation, job))
        .map(|rule| rule["message"].as_str().unwrap().to_owned())
        .collect()
}

fn holds(expression: &Value, operation: &str, job: &Value) -> bool {
    let mut context = cel::Context::default();
    let request = json!({
        "operation": operation,
        "userInfo": { "username": "system:serviceaccount:tenir-system:tenir-keeper" },
    });
    context.add_variable("request", request).unwrap();
    let (object, old) = match operation {
        "DELETE" => (&Value::Null, job),
        _ => (job, &Value::Null),
    };
    context.add_variable("object", object).unwrap();
    context.add_variable("oldObject", old).unwrap();
    let expression = expression.as_str().unwrap();
    let program = cel::Program::compile(expression).unwrap_or_else(|e| panic!("{expression}: {e}"));
    matches!(program.execute(&context), Ok(cel::Value::Bool(true)))
}

/// Whether the guard is asked about the Job at all.
fn is_asked(policy: &Value, operation: &str, job: &Value) -> bool {
    let conditions = policy["spec"]["matchConditions"].as_array().unwrap();
    conditions
        .iter()
        .all(|c| holds(&c["expression"], operation, job))
}

/// The Job as the API server holds it when the guard reads it, with what it
/// fills in itself.
fn as_stored(mut job: Value) -> Value {
    let metadata = &mut job["metadata"];
    metadata["uid"] = json!("u");
    metadata["resourceVersion"] = json!("7");
    metadata["generation"] = json!(1);
    metadata["creationTimestamp"] = json!("2026-12-23T12:00:00Z");
    metadata["managedFields"] = json!([{ "manager": "tenir" }]);
    let spec = &mut job["spec"];
    spec["parallelism"] = json!(1);
    spec["completions"] = json!(1);
    spec["completionMode"] = json!("NonIndexed");
    spec["suspend"] = json!(false);
    spec["manualSelector"] = json!(false);
    spec["selector"] = json!({ "matchLabels": { "batch.kubernetes.io/controller-uid": "u" } });
    let name = job["metadata"]["name"].clone();
    let labels = &mut job["spec"]["template"]["metadata"]["labels"];
    for (key, value) in [
        ("batch.kubernetes.io/controller-uid", json!("u")),
        ("batch.kubernetes.io/job-name", name.clone()),
        ("controller-uid", json!("u")),
        ("job-name", name),
    ] {
        labels[key] = value;
    }
    let pod = &mut job["spec"]["template"]["spec"];
    pod["serviceAccount"] = pod["serviceAccountName"].clone();
    pod["dnsPolicy"] = json!("ClusterFirst");
    pod["schedulerName"] = json!("default-scheduler");
    pod["terminationGracePeriodSeconds"] = json!(30);
    pod["volumes"][1]["projected"]["defaultMode"] = json!(420);
    for list in ["initContainers", "containers"] {
        for container in pod[list].as_array_mut().unwrap() {
            container["imagePullPolicy"] = json!("IfNotPresent");
            container["terminationMessagePath"] = json!("/dev/termination-log");
            container["terminationMessagePolicy"] = json!("File");
        }
    }
    job
}

/// Each Job of the keeper's in the namespace has one guard, whatever it is:
/// a fetch its own, and every other this one. Where nothing is ever fetched,
/// this one has them all. A Job of somebody else's has none.
#[test]
fn every_job_of_the_keeper_s_has_one_guard() {
    let placed = record(both);
    let tree = rendered(&placed);
    let policy: ValidatingAdmissionPolicy =
        typed(&object(&tree, PROOF, "ValidatingAdmissionPolicy"));
    let guard = proof_guard(&Name::new("support").unwrap());
    assert_eq!(policy.metadata.name.as_deref(), Some(guard.as_str()));
    let spec = serde_json::to_value(policy.spec.unwrap()).unwrap();
    assert_eq!(spec["failurePolicy"], "Fail");
    assert_eq!(
        spec["matchConstraints"],
        json!({
            "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": NAMESPACE } },
            "resourceRules": [{
                "apiGroups": ["batch"],
                "apiVersions": ["*"],
                "operations": ["CREATE", "UPDATE", "DELETE"],
                "resources": ["jobs"],
            }],
        })
    );
    let binding: ValidatingAdmissionPolicyBinding =
        typed(&object(&tree, PROOF, "ValidatingAdmissionPolicyBinding"));
    assert_eq!(binding.spec.policy_name, guard);
    assert_eq!(binding.spec.validation_actions, ["Deny"]);
    assert_eq!(objects(&tree, PROOF).len(), 3);

    let of_proof = object(&tree, PROOF, "ValidatingAdmissionPolicy");
    let of_fetch = object(&tree, FETCH, "ValidatingAdmissionPolicy");
    let proof = jobs_of(&placed, 0).remove(0);
    let labelled = |label: Value| {
        let mut job = proof.clone();
        job["metadata"]["labels"]["tenir.dev/job"] = label;
        job
    };
    let mut bare = proof.clone();
    bare["metadata"].as_object_mut().unwrap().remove("labels");
    let jobs = [
        (proof.clone(), true),
        (labelled(json!("model-fetch")), false),
        (labelled(json!("other")), true),
        (bare, true),
    ];
    let alone = rendered(&record(no_volume));
    assert!(alone.files.keys().all(|p| p.to_string() != FETCH));
    let alone = object(&alone, PROOF, "ValidatingAdmissionPolicy");
    for operation in ["CREATE", "UPDATE", "DELETE"] {
        for (job, is_ours) in &jobs {
            assert!(is_asked(&of_proof, operation, job) || is_asked(&of_fetch, operation, job));
            assert_eq!(is_asked(&of_proof, operation, job), *is_ours, "{job}");
            assert!(is_asked(&alone, operation, job));
        }
        assert!(!is_asked(&of_fetch, operation, &proof));
        // What one guard leaves to the other, it would refuse.
        assert!(!refusals(&of_fetch, operation, &labelled(json!("other"))).is_empty());
        assert!(!refusals(&of_proof, operation, &labelled(json!("model-fetch"))).is_empty());
    }
    assert_eq!(
        of_proof["spec"]["matchConditions"][0]["expression"],
        "request.userInfo.username == 'system:serviceaccount:tenir-system:tenir-keeper'"
    );
}

/// The guard admits each Job of a version that is being proven, as it is
/// written and as the API server fills it in, and none of a version that is
/// not.
#[test]
fn the_guard_admits_the_proof_of_a_version_that_is_proven() {
    let none = Vec::<String>::new();
    for placed in [record(both), record(no_volume)] {
        let policy = object(&rendered(&placed), PROOF, "ValidatingAdmissionPolicy");
        for job in [jobs_of(&placed, 0), jobs_of(&placed, 1)].concat() {
            assert_eq!(refusals(&policy, "CREATE", &job), none);
            let stored = as_stored(job.clone());
            assert_eq!(refusals(&policy, "CREATE", &stored), none);
            assert_eq!(refusals(&policy, "UPDATE", &stored), none);
            assert_eq!(refusals(&policy, "DELETE", &job), none);
        }
        for nth in 1..=TRIES {
            for job in jobs_at(&placed, 0, nth).unwrap() {
                assert_eq!(refusals(&policy, "CREATE", &as_stored(job)), none);
            }
        }
    }
    let own = |source: &'static str| {
        let placed = record(move |p, _| {
            p.models[1].versions[0].source = ModelSource::parse(source).unwrap();
        });
        let policy = object(&rendered(&placed), PROOF, "ValidatingAdmissionPolicy");
        assert_eq!(
            refusals(&policy, "CREATE", &as_stored(jobs_of(&placed, 1).remove(0))),
            none
        );
    };
    own("pvc://acme/models/triage");
    own("pvc://acme");

    // The first model's version serves here.
    let serving = record(|_, _| {});
    let policy = object(&rendered(&serving), PROOF, "ValidatingAdmissionPolicy");
    for job in jobs_of(&serving, 0) {
        let said = refusals(&policy, "CREATE", &job);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(said[0].starts_with("the keeper's Job in tenir-models-support proves a version that the record places there as being proven"));
    }
    // With no version to prove, none is admitted.
    let nobody = record(|p, _| p.models[1].versions[0].phase = ModelPhase::Fetching);
    let policy = object(&rendered(&nobody), PROOF, "ValidatingAdmissionPolicy");
    for job in [jobs_of(&nobody, 0), jobs_of(&nobody, 1)].concat() {
        assert_eq!(refusals(&policy, "CREATE", &job).len(), 1);
    }
}

/// Changes one field of a Job, by its place. Null takes it away.
fn changed(job: &Value, at: &str, value: Value) -> Value {
    let mut bad = job.clone();
    let (parent, field) = at.rsplit_once('/').unwrap();
    let field = field.replace("~1", "/");
    let parent = bad.pointer_mut(parent).unwrap_or_else(|| panic!("no {at}"));
    match parent {
        Value::Array(items) => match field.parse::<usize>().unwrap() {
            i if i < items.len() => items[i] = value,
            _ => items.push(value),
        },
        _ if value.is_null() => {
            parent.as_object_mut().unwrap().remove(&field);
        }
        _ => parent[&field] = value,
    }
    bad
}

const VERSION_RULE: &str = "the keeper's Job in tenir-models-support proves";
const ACCOUNT_RULE: &str = "the proof's Job runs as tenir-proof";
const DRIVER_RULE: &str = "the proof's Job runs one container of Tenir's own image";
const LOAD_RULE: &str = "the proof's Job runs the load generator beside it";
const FETCHER_RULE: &str = "the proof's Job has no other container";
const USER_RULE: &str = "the proof's Job runs as user 10001";
const ONCE_RULE: &str = "the proof's Job runs one pod, tries once";
const AGAIN_RULE: &str = "the proof's Job starts a pod again only";
const POD_RULE: &str = "the proof's Job runs on any amd64 node";
const VOLUMES_RULE: &str = "the proof's Job mounts a folder of its own";
const LABELS_RULE: &str = "the proof's Job and its pod carry the labels";

/// Anything else that the right to create a Job would let the keeper run is
/// refused, each by the rule that speaks of it.
#[test]
#[allow(clippy::too_many_lines)]
fn the_guard_refuses_every_other_job() {
    let placed = record(both);
    let policy = object(&rendered(&placed), PROOF, "ValidatingAdmissionPolicy");
    let good = as_stored(jobs_of(&placed, 0).remove(0));
    let driver = format!("{POD}/containers/0");
    let load = format!("{POD}/initContainers/0");
    let busybox = json!({ "name": "x", "image": "docker.io/library/busybox" });
    let secret = json!({ "secretKeyRef": { "name": "hf-token", "key": "HF_TOKEN" } });
    let mut wrong: Vec<(String, Value, &str)> = vec![
        ("/metadata/name".into(), json!("mine"), VERSION_RULE),
        // The version that serves, and the version of another model.
        (
            "/metadata/name".into(),
            json!("support-assistant-5e4673b0-chat-1"),
            VERSION_RULE,
        ),
        // A name without its try, and tries that no proof has.
        (
            "/metadata/name".into(),
            json!("support-assistant-fa78ff25-chat"),
            VERSION_RULE,
        ),
        (
            "/metadata/name".into(),
            json!("support-assistant-fa78ff25"),
            VERSION_RULE,
        ),
        (
            "/metadata/name".into(),
            json!("support-assistant-fa78ff25-chat-0"),
            VERSION_RULE,
        ),
        (
            "/metadata/name".into(),
            json!(format!("support-assistant-fa78ff25-chat-{}", TRIES + 1)),
            VERSION_RULE,
        ),
        (
            format!("{driver}/args/2"),
            json!("support/support-assistant@5e4673b0"),
            VERSION_RULE,
        ),
        (
            format!("{driver}/args/2"),
            json!("support/triage@9667cf89"),
            VERSION_RULE,
        ),
        (
            format!("{load}/volumeMounts/1/subPath"),
            json!("000000000000"),
            VERSION_RULE,
        ),
        (
            format!("{load}/volumeMounts/1/subPath"),
            Value::Null,
            VERSION_RULE,
        ),
        (
            format!("{POD}/volumes/2/persistentVolumeClaim/claimName"),
            json!("triage-checkpoints"),
            VERSION_RULE,
        ),
        (
            format!("{POD}/serviceAccountName"),
            json!("tenir-fetch"),
            ACCOUNT_RULE,
        ),
        (
            format!("{POD}/serviceAccount"),
            json!("tenir-fetch"),
            ACCOUNT_RULE,
        ),
        (
            format!("{POD}/automountServiceAccountToken"),
            json!(true),
            ACCOUNT_RULE,
        ),
        (
            format!("{POD}/automountServiceAccountToken"),
            Value::Null,
            ACCOUNT_RULE,
        ),
        (
            format!("{driver}/image"),
            json!("docker.io/library/busybox"),
            DRIVER_RULE,
        ),
        (format!("{POD}/containers/1"), busybox.clone(), DRIVER_RULE),
        (format!("{driver}/args/0"), json!("keeper"), DRIVER_RULE),
        (format!("{driver}/args/1"), json!("--work"), DRIVER_RULE),
        (format!("{driver}/args/3"), json!("--work"), DRIVER_RULE),
        (format!("{driver}/args/5"), json!("--work"), DRIVER_RULE),
        (
            format!("{driver}/env/1"),
            json!({ "name": "LD_PRELOAD", "value": "x" }),
            DRIVER_RULE,
        ),
        (
            format!("{driver}/env/0/name"),
            json!("LD_PRELOAD"),
            DRIVER_RULE,
        ),
        (
            format!("{driver}/env/0"),
            json!({ "name": "TENIR_DOOR_CA", "valueFrom": secret }),
            DRIVER_RULE,
        ),
        (format!("{driver}/env"), Value::Null, DRIVER_RULE),
        (
            format!("{driver}/volumeMounts/2"),
            json!({ "name": "tokenizer", "mountPath": "/x" }),
            DRIVER_RULE,
        ),
        (
            format!("{driver}/volumeMounts/1/mountPath"),
            json!("/usr"),
            DRIVER_RULE,
        ),
        (
            format!("{driver}/volumeMounts/0/subPath"),
            json!("x"),
            DRIVER_RULE,
        ),
        (
            format!("{load}/image"),
            json!("docker.io/library/busybox"),
            LOAD_RULE,
        ),
        (format!("{load}/name"), json!("other"), LOAD_RULE),
        (
            format!("{load}/command/2"),
            json!("curl https://example.com"),
            LOAD_RULE,
        ),
        (format!("{load}/command/4"), json!("/tokenizer"), LOAD_RULE),
        (format!("{load}/command"), Value::Null, LOAD_RULE),
        (format!("{load}/args"), json!(["x"]), LOAD_RULE),
        (format!("{load}/restartPolicy"), Value::Null, LOAD_RULE),
        (format!("{load}/env/0/value"), json!("0"), LOAD_RULE),
        (
            format!("{load}/env/0"),
            json!({ "name": "HF_HUB_OFFLINE", "valueFrom": secret }),
            LOAD_RULE,
        ),
        (
            format!("{load}/env/9"),
            json!({ "name": "PYTHONPATH", "value": "/proof" }),
            LOAD_RULE,
        ),
        (
            format!("{load}/volumeMounts/1/readOnly"),
            Value::Null,
            LOAD_RULE,
        ),
        (
            format!("{load}/volumeMounts/1/readOnly"),
            json!(false),
            LOAD_RULE,
        ),
        // The token stays with Tenir's container.
        (
            format!("{load}/volumeMounts/2"),
            json!({ "name": "token", "mountPath": "/token" }),
            LOAD_RULE,
        ),
        (
            format!("{POD}/initContainers/1"),
            busybox.clone(),
            LOAD_RULE,
        ),
        (
            format!("{POD}/initContainers"),
            json!([busybox, good.pointer(&load).unwrap()]),
            FETCHER_RULE,
        ),
        (
            format!("{POD}/restartPolicy"),
            json!("OnFailure"),
            ONCE_RULE,
        ),
        ("/spec/backoffLimit".into(), json!(6), ONCE_RULE),
        ("/spec/backoffLimit".into(), Value::Null, ONCE_RULE),
        (
            "/spec/activeDeadlineSeconds".into(),
            json!(1_000_000),
            ONCE_RULE,
        ),
        ("/spec/activeDeadlineSeconds".into(), Value::Null, ONCE_RULE),
        ("/spec/parallelism".into(), json!(9), ONCE_RULE),
        ("/spec/completions".into(), json!(9), ONCE_RULE),
        ("/spec/manualSelector".into(), json!(true), ONCE_RULE),
        ("/spec/suspend".into(), json!(true), ONCE_RULE),
        ("/spec/managedBy".into(), json!("someone"), ONCE_RULE),
        (
            "/spec/successPolicy".into(),
            json!({ "rules": [] }),
            ONCE_RULE,
        ),
        ("/spec/backoffLimitPerIndex".into(), json!(9), ONCE_RULE),
        (
            "/spec/podReplacementPolicy".into(),
            json!("TerminatingOrFailed"),
            AGAIN_RULE,
        ),
        ("/spec/podReplacementPolicy".into(), Value::Null, AGAIN_RULE),
        ("/spec/podFailurePolicy".into(), Value::Null, AGAIN_RULE),
        (
            "/spec/podFailurePolicy/rules/1".into(),
            json!({ "action": "Ignore", "onExitCodes": { "operator": "NotIn", "values": [0] } }),
            AGAIN_RULE,
        ),
        (
            "/spec/podFailurePolicy/rules/0/action".into(),
            json!("Count"),
            AGAIN_RULE,
        ),
        (
            "/spec/podFailurePolicy/rules/0/onPodConditions/0/type".into(),
            json!("Ready"),
            AGAIN_RULE,
        ),
        (
            "/spec/podFailurePolicy/rules/0/onPodConditions/0/status".into(),
            json!("False"),
            AGAIN_RULE,
        ),
        (
            "/spec/podFailurePolicy/rules/0/onPodConditions/1".into(),
            json!({ "type": "Ready", "status": "False" }),
            AGAIN_RULE,
        ),
        (format!("{POD}/nodeSelector"), Value::Null, POD_RULE),
        (
            format!("{POD}/nodeSelector/kubernetes.io~1arch"),
            json!("arm64"),
            POD_RULE,
        ),
        (format!("{POD}/nodeSelector/pool"), json!("gpus"), POD_RULE),
        (
            format!("{POD}/terminationGracePeriodSeconds"),
            json!(86_401),
            POD_RULE,
        ),
        (format!("{POD}/dnsPolicy"), json!("None"), POD_RULE),
        (format!("{POD}/schedulerName"), json!("mine"), POD_RULE),
        (
            format!("{POD}/volumes/0"),
            json!({ "name": "work", "secret": { "secretName": "hf-token" } }),
            VOLUMES_RULE,
        ),
        (
            format!("{POD}/volumes/2"),
            json!({ "name": "tokenizer", "hostPath": { "path": "/" } }),
            VOLUMES_RULE,
        ),
        (
            format!("{POD}/volumes/3"),
            json!({ "name": "more", "secret": { "secretName": "hf-token" } }),
            VOLUMES_RULE,
        ),
        (
            format!("{POD}/volumes/1/projected/sources/1"),
            json!({ "secret": { "name": "hf-token" } }),
            VOLUMES_RULE,
        ),
        // A token for Kubernetes, and one that lasts.
        (
            format!("{POD}/volumes/1/projected/sources/0/serviceAccountToken/audience"),
            Value::Null,
            VOLUMES_RULE,
        ),
        (
            format!("{POD}/volumes/1/projected/sources/0/serviceAccountToken/audience"),
            json!("https://kubernetes.default.svc"),
            VOLUMES_RULE,
        ),
        (
            format!("{POD}/volumes/1/projected/sources/0/serviceAccountToken/expirationSeconds"),
            json!(1_000_000),
            VOLUMES_RULE,
        ),
        // The door finds a model's pods by labels such as these.
        (
            "/spec/template/metadata/labels/app.kubernetes.io~1name".into(),
            json!("support-assistant-fa78ff25"),
            LABELS_RULE,
        ),
        (
            "/metadata/labels/kserve.io~1component".into(),
            json!("workload"),
            LABELS_RULE,
        ),
        (
            "/spec/template/metadata/labels/tenir.dev~1model".into(),
            json!("triage"),
            LABELS_RULE,
        ),
        (
            "/spec/template/metadata/annotations".into(),
            json!({ "a": "b" }),
            LABELS_RULE,
        ),
    ];
    for at in ["/metadata", "/spec/template/metadata"] {
        wrong.push((
            format!("{at}/finalizers"),
            json!(["acme.dev/x"]),
            LABELS_RULE,
        ));
        let owner = json!([{ "apiVersion": "v1", "kind": "ConfigMap", "name": "x", "uid": "u" }]);
        wrong.push((format!("{at}/ownerReferences"), owner, LABELS_RULE));
        for label in [
            "app.kubernetes.io~1managed-by",
            "tenir.dev~1team",
            "tenir.dev~1job",
        ] {
            wrong.push((format!("{at}/labels/{label}"), json!("other"), LABELS_RULE));
            wrong.push((format!("{at}/labels/{label}"), Value::Null, LABELS_RULE));
        }
    }
    for (container, rule) in [(&driver, DRIVER_RULE), (&load, LOAD_RULE)] {
        for field in [
            "workingDir",
            "envFrom",
            "lifecycle",
            "livenessProbe",
            "readinessProbe",
            "startupProbe",
            "ports",
            "volumeDevices",
            "restartPolicyRules",
        ] {
            wrong.push((format!("{container}/{field}"), json!(["x"]), rule));
        }
        for (field, value) in [
            ("resources", Value::Null),
            ("resources/limits/nvidia.com~1gpu", json!("1")),
            ("resources/requests/nvidia.com~1gpu", json!("1")),
            ("resources/requests/cpu", json!("64")),
            ("resources/requests/memory", json!("1Ti")),
            ("resources/limits/memory", json!("1Ti")),
            ("resources/limits/cpu", json!("1")),
            ("resources/claims", json!([{ "name": "gpu" }])),
            ("volumeMounts/0/mountPath", json!("/usr")),
            ("volumeMounts/0/name", json!("other")),
            ("volumeMounts/0/subPathExpr", json!("x")),
            ("volumeMounts/0/mountPropagation", json!("Bidirectional")),
        ] {
            wrong.push((format!("{container}/{field}"), value, rule));
        }
        let security = format!("{container}/securityContext");
        for (field, value) in [
            ("allowPrivilegeEscalation", json!(true)),
            ("allowPrivilegeEscalation", Value::Null),
            ("readOnlyRootFilesystem", json!(false)),
            ("readOnlyRootFilesystem", Value::Null),
            ("capabilities", Value::Null),
            (
                "capabilities",
                json!({ "drop": ["ALL"], "add": ["NET_ADMIN"] }),
            ),
            ("capabilities", json!({ "drop": ["CHOWN"] })),
            ("procMount", json!("Unmasked")),
            ("privileged", json!(true)),
            ("runAsUser", json!(0)),
            ("runAsGroup", json!(0)),
            ("runAsNonRoot", json!(false)),
            ("seccompProfile", json!({ "type": "Unconfined" })),
            ("seLinuxOptions", json!({ "type": "x" })),
            ("windowsOptions", json!({ "hostProcess": true })),
            ("appArmorProfile", json!({ "type": "Unconfined" })),
        ] {
            wrong.push((format!("{security}/{field}"), value, USER_RULE));
        }
        wrong.push((security, Value::Null, USER_RULE));
    }
    let security = format!("{POD}/securityContext");
    for (field, value) in [
        ("runAsNonRoot", json!(false)),
        ("runAsUser", json!(2000)),
        ("runAsGroup", json!(0)),
        ("fsGroup", json!(0)),
        ("seccompProfile", json!({ "type": "Unconfined" })),
        ("supplementalGroups", json!([0])),
        ("sysctls", json!([])),
        ("seLinuxOptions", json!({ "type": "x" })),
        ("windowsOptions", json!({ "hostProcess": true })),
        ("appArmorProfile", json!({ "type": "Unconfined" })),
    ] {
        wrong.push((format!("{security}/{field}"), value, USER_RULE));
    }
    wrong.push((security, Value::Null, USER_RULE));
    for field in [
        "ephemeralContainers",
        "nodeName",
        "affinity",
        "tolerations",
        "topologySpreadConstraints",
        "schedulingGroup",
        "priority",
        "priorityClassName",
        "preemptionPolicy",
        "readinessGates",
        "os",
        "overhead",
        "setHostnameAsFQDN",
        "runtimeClassName",
        "resourceClaims",
        "resources",
        "schedulingGates",
        "imagePullSecrets",
        "hostAliases",
        "hostUsers",
        "hostname",
        "hostnameOverride",
        "subdomain",
        "dnsConfig",
    ] {
        wrong.push((format!("{POD}/{field}"), json!(["x"]), POD_RULE));
    }
    for field in ["hostNetwork", "hostPID", "hostIPC", "shareProcessNamespace"] {
        wrong.push((format!("{POD}/{field}"), json!(true), POD_RULE));
    }
    for (at, value, rule) in wrong {
        let said = refusals(&policy, "CREATE", &changed(&good, &at, value.clone()));
        assert!(
            said.iter().any(|s| s.starts_with(rule)),
            "{at} = {value} is refused by {said:#?}"
        );
    }
}

/// The guard on a fetch speaks of every field that a Job can have, or lists it
/// with the reason that it does no harm (`model_fetch.rs`). This guard speaks
/// of all of those too, so a field that a later version of Kubernetes adds
/// fails there first and here next.
#[test]
fn the_guard_speaks_of_every_field_that_a_fetch_s_does() {
    let tree = rendered(&record(both));
    let fields = |path: &str| {
        let policy = object(&tree, path, "ValidatingAdmissionPolicy");
        let field = regex::Regex::new(r"\.([a-z][A-Za-z]+)\b").unwrap();
        let rules = policy["spec"]["validations"].as_array().unwrap();
        rules
            .iter()
            .flat_map(|rule| {
                let rule = rule["expression"].as_str().unwrap();
                field
                    .captures_iter(rule)
                    .map(|c| c[1].to_owned())
                    .collect::<Vec<_>>()
            })
            .collect::<std::collections::BTreeSet<String>>()
    };
    let (fetch, proof) = (fields(FETCH), fields(PROOF));
    assert!(fetch.len() > 60, "{fetch:?}");
    let silent: Vec<&String> = fetch.difference(&proof).collect();
    // A fetch may fail with a status of its own, and a proof has none. A
    // proof's Job has an init container, and says which.
    assert_eq!(
        silent,
        ["containerName", "operator", "values"],
        "the guard on a proof says nothing of these"
    );
}

/// And of a Job that fetches the tokenizer, the container that does.
#[test]
fn the_guard_holds_the_container_that_fetches_a_tokenizer() {
    let placed = record(no_volume);
    let policy = object(&rendered(&placed), PROOF, "ValidatingAdmissionPolicy");
    let good = as_stored(jobs_of(&placed, 0).remove(0));
    let fetcher = format!("{POD}/initContainers/0");
    let secret = |name: &str, key: &str| json!({ "name": key, "valueFrom": { "secretKeyRef": { "name": name, "key": key } } });
    let init = good
        .pointer(&format!("{POD}/initContainers"))
        .unwrap()
        .clone();
    for (at, value, rule) in [
        (
            format!("{fetcher}/image"),
            json!("docker.io/library/busybox"),
            FETCHER_RULE,
        ),
        (format!("{fetcher}/name"), json!("other"), FETCHER_RULE),
        (format!("{fetcher}/command"), json!(["sh"]), FETCHER_RULE),
        (
            format!("{fetcher}/restartPolicy"),
            json!("Always"),
            FETCHER_RULE,
        ),
        // The weights too.
        (
            format!("{fetcher}/env/0/value"),
            json!("[\"*\"]"),
            FETCHER_RULE,
        ),
        (
            format!("{fetcher}/env/1"),
            secret("other", "HF_TOKEN"),
            FETCHER_RULE,
        ),
        (
            format!("{fetcher}/env/1"),
            secret("hf-token", "LD_PRELOAD"),
            FETCHER_RULE,
        ),
        (
            format!("{fetcher}/env/2"),
            json!({ "name": "HF_ENDPOINT", "value": "https://example.com" }),
            FETCHER_RULE,
        ),
        (
            format!("{fetcher}/volumeMounts/1"),
            json!({ "name": "token", "mountPath": "/token" }),
            FETCHER_RULE,
        ),
        (
            format!("{fetcher}/resources/requests/cpu"),
            json!("64"),
            FETCHER_RULE,
        ),
        (
            format!("{fetcher}/args/0"),
            json!("hf://someone/else:9c925d64d72725edaf899c6cb9c377fd0709d9c5"),
            VERSION_RULE,
        ),
        (
            format!("{POD}/initContainers"),
            json!([init[1]]),
            VERSION_RULE,
        ),
        (
            format!("{POD}/volumes/2"),
            json!({ "name": "tokenizer", "persistentVolumeClaim": { "claimName": "triage-checkpoints" } }),
            VERSION_RULE,
        ),
        (
            format!("{POD}/initContainers"),
            json!([init[0], init[0], init[1]]),
            FETCHER_RULE,
        ),
        (
            format!("{fetcher}/securityContext/runAsUser"),
            json!(0),
            USER_RULE,
        ),
        (
            format!("{fetcher}/securityContext/runAsUser"),
            Value::Null,
            USER_RULE,
        ),
        (
            format!("{fetcher}/securityContext/privileged"),
            json!(true),
            USER_RULE,
        ),
        (
            format!("{fetcher}/securityContext/capabilities"),
            Value::Null,
            USER_RULE,
        ),
    ] {
        let said = refusals(&policy, "CREATE", &changed(&good, &at, value.clone()));
        assert!(
            said.iter().any(|s| s.starts_with(rule)),
            "{at} is refused by {said:#?}"
        );
    }
}

/// Each part belongs to its version, and none goes with another's.
#[test]
fn the_guard_takes_no_job_that_mixes_two_versions() {
    let placed = record(both);
    let policy = object(&rendered(&placed), PROOF, "ValidatingAdmissionPolicy");
    let one = as_stored(jobs_of(&placed, 0).remove(0));
    let other = as_stored(jobs_of(&placed, 1).remove(0));
    for (job, from) in [(&one, &other), (&other, &one)] {
        for parts in [
            vec!["/metadata/name".to_owned()],
            vec![format!("{POD}/containers/0/args")],
            vec![format!("{POD}/volumes/2/persistentVolumeClaim/claimName")],
            vec![format!("{POD}/initContainers/0/volumeMounts/1/subPath")],
            vec![
                "/metadata/labels/tenir.dev~1model".to_owned(),
                "/spec/template/metadata/labels/tenir.dev~1model".to_owned(),
            ],
        ] {
            let mut mixed = job.clone();
            for part in &parts {
                *mixed.pointer_mut(part).unwrap() = from.pointer(part).unwrap().clone();
            }
            let said = refusals(&policy, "CREATE", &mixed);
            assert_eq!(said.len(), 1, "{parts:?}: {said:#?}");
            assert!(said[0].starts_with(VERSION_RULE), "{parts:?}: {said:#?}");
        }
    }
    let mut generated = one.clone();
    let metadata = generated["metadata"].as_object_mut().unwrap();
    metadata.remove("name");
    metadata.insert("generateName".into(), json!("proof-"));
    assert!(!refusals(&policy, "CREATE", &generated).is_empty());
}

/// The keeper deletes a proof's Job, whatever became of its version, and no
/// other.
#[test]
fn the_guard_lets_the_keeper_delete_a_proof_alone() {
    let placed = record(both);
    let policy = object(&rendered(&placed), PROOF, "ValidatingAdmissionPolicy");
    let mut old = jobs_of(&placed, 0).remove(0);
    old["metadata"]["name"] = json!("support-assistant-00000000-chat-1");
    assert_eq!(refusals(&policy, "DELETE", &old), Vec::<String>::new());
    old["metadata"]["labels"]["tenir.dev/job"] = json!("other");
    assert_eq!(
        refusals(&policy, "DELETE", &old),
        ["the keeper deletes in tenir-models-support the Job of a proof alone"]
    );
}

/// What the load generator's container runs: its shell and its Python as they
/// are, with a stand-in for the module inference_perf.
#[cfg(unix)]
mod generator {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::process::CommandExt as _;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};
    use tenir_packs::render::model_proof::NOT_READY;

    use super::{GO, both, containers, jobs_of, record};

    /// Makes prompts for as long as its configuration says, may die of it, and
    /// then sends. It writes down when it was ready and when it began.
    const INFERENCE_PERF: &str = r#"
import json, sys, time


def note(what):
    with open(config + what, "w") as file:
        file.write(str(time.time()))


class InferencePerfRunner:
    def run(self):
        note(".began")
        time.sleep(told["sends"])


def main_cli():
    global config, told
    assert sys.argv[1] == "--config_file"
    config = sys.argv[2]
    with open(config) as file:
        told = json.load(file)
    note(".started")
    time.sleep(told["ready"])
    if "dies" in told:
        note(".ready")
        sys.exit(told["dies"])
    runner = InferencePerfRunner()
    note(".ready")
    runner.run()
"#;

    /// The first Python that knows the options of the command, which 3.11 was
    /// the first to do. CI has one, so there a test never passes without it.
    fn python() -> Option<PathBuf> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let found = std::env::split_paths(&path)
            .map(|folder| folder.join("python3"))
            .find(|python| {
                let mut run = Command::new(python);
                let run = run.args(["-P", "-c", ""]).stderr(Stdio::null()).status();
                run.is_ok_and(|status| status.success())
            });
        if found.is_none() {
            assert!(
                std::env::var_os("CI").is_none(),
                "this test needs python3, of 3.11 or later, and CI has none"
            );
            eprintln!("skipped: there is no python3 of 3.11 or later");
        }
        found
    }

    /// The load generator's container, in a folder of its own.
    struct Container {
        work: tempfile::TempDir,
        python: PathBuf,
        shell: Child,
    }

    impl Container {
        fn new() -> Option<Self> {
            let python = python()?;
            let work = tempfile::tempdir().unwrap();
            let module = work.path().join("modules/inference_perf");
            fs::create_dir_all(&module).unwrap();
            fs::write(module.join("__init__.py"), "").unwrap();
            fs::write(module.join("main.py"), INFERENCE_PERF).unwrap();
            let shell = started(work.path(), &python);
            Some(Self {
                work,
                python,
                shell,
            })
        }

        /// Ends all that runs in it at once, as the kernel does when its
        /// memory is full, and starts it again as the kubelet does.
        fn is_killed_and_starts_again(&mut self) {
            self.end();
            self.shell = started(self.work.path(), &self.python);
        }

        fn end(&mut self) {
            let group = format!("-{}", self.shell.id());
            let kill = Command::new("kill").args(["-9", "--", &group]).status();
            assert!(kill.unwrap().success());
            self.shell.wait().unwrap();
        }

        /// Tells it to send these classes at once, which have so many seconds
        /// to be ready.
        fn stage(&self, n: usize, seconds: u64, classes: &[(&str, Value)]) {
            let folder = self.work.path().join(n.to_string());
            fs::create_dir(&folder).unwrap();
            for (name, told) in classes {
                fs::write(folder.join(format!("{name}.json")), told.to_string()).unwrap();
            }
            let part = folder.join("part");
            fs::write(&part, seconds.to_string()).unwrap();
            fs::rename(part, folder.join(GO)).unwrap();
        }

        /// What a file of the shared folder says, once it is there.
        fn says(&self, file: &str) -> String {
            let began = Instant::now();
            let file = self.work.path().join(file);
            loop {
                match fs::read_to_string(&file) {
                    Ok(text) if !text.is_empty() => return text.trim().to_owned(),
                    _ => {}
                }
                assert!(
                    began.elapsed() < Duration::from_secs(60),
                    "no {}",
                    file.display()
                );
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        fn time(&self, file: &str) -> f64 {
            self.says(file).parse().unwrap()
        }

        fn has(&self, file: &str) -> bool {
            self.work.path().join(file).exists()
        }
    }

    impl Drop for Container {
        fn drop(&mut self) {
            if self.shell.try_wait().is_ok_and(|ended| ended.is_none()) {
                self.end();
            }
        }
    }

    /// Runs the command that the Job has, in `work` in place of its folder.
    fn started(work: &Path, python: &Path) -> Child {
        let job = jobs_of(&record(both), 0).remove(0);
        let load = containers(&job).find(|c| c["name"] == "load").unwrap();
        let command = load["command"].as_array().unwrap();
        let mut command = command.iter().map(|arg| match arg.as_str().unwrap() {
            "/proof" => work.as_os_str(),
            arg => arg.as_ref(),
        });
        let bin = work.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let run = format!("#!/bin/sh\nexec '{}' \"$@\"\n", python.display());
        fs::write(bin.join("python"), run).unwrap();
        fs::set_permissions(bin.join("python"), fs::Permissions::from_mode(0o755)).unwrap();
        Command::new(command.next().unwrap())
            .args(command)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("PYTHONPATH", work.join("modules"))
            .stdin(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap()
    }

    /// The seconds that a process has to be ready where that is not what is
    /// tested.
    const LONG: u64 = 600;

    /// It sends one stage after the other, each class in a process of its
    /// own, and leaves what each ended with. It stops when it is told to.
    #[test]
    fn each_stage_runs_once_it_is_there() {
        let Some(mut container) = Container::new() else {
            return;
        };
        let sends = json!({ "ready": 0, "sends": 0 });
        container.stage(1, LONG, &[("chat", sends.clone())]);
        assert_eq!(container.says("1/chat.exit"), "0");
        // A class may be called as a file of the proof's is.
        container.stage(2, LONG, &[("go", sends.clone()), ("begun", sends)]);
        assert_eq!(container.says("2/go.exit"), "0");
        assert_eq!(container.says("2/begun.exit"), "0");

        let told = Instant::now();
        let pid = container.shell.id().to_string();
        assert!(Command::new("kill").arg(pid).status().unwrap().success());
        assert_eq!(container.shell.wait().unwrap().code(), Some(143));
        assert!(told.elapsed() < Duration::from_secs(20));
    }

    /// A class with short prompts is ready long before one with long ones,
    /// and waits for it: they are sent together.
    #[test]
    fn classes_that_are_ready_at_different_times_begin_together() {
        let Some(container) = Container::new() else {
            return;
        };
        let soon = json!({ "ready": 0, "sends": 0 });
        let later = json!({ "ready": 2, "sends": 0 });
        container.stage(1, LONG, &[("chat", soon), ("documents", later)]);
        for class in ["chat", "documents"] {
            assert_eq!(container.says(&format!("1/{class}.exit")), "0");
            assert!(container.has(&format!("1/{class}.made")));
        }
        let ready = container.time("1/documents.json.ready");
        assert!(ready - container.time("1/chat.json.ready") > 1.0);
        assert!(container.time("1/chat.json.began") >= ready);
        assert!(container.time("1/documents.json.began") >= ready);
    }

    /// One that dies while it makes its prompts holds up nobody.
    #[test]
    fn a_class_that_dies_holds_up_no_other() {
        let Some(container) = Container::new() else {
            return;
        };
        let sends = json!({ "ready": 0, "sends": 0 });
        let dies = json!({ "ready": 1, "sends": 0, "dies": 3 });
        container.stage(1, LONG, &[("chat", sends), ("batch", dies)]);
        assert_eq!(container.says("1/chat.exit"), "0");
        assert_eq!(container.says("1/batch.exit"), "3");
        assert!(!container.has("1/batch.json.began"));
        assert!(!container.has("1/batch.made"));
    }

    /// One that is never ready is ended when its time is over, and the others
    /// begin then.
    #[test]
    fn a_class_that_is_never_ready_holds_up_no_other_for_long() {
        let Some(container) = Container::new() else {
            return;
        };
        let sends = json!({ "ready": 0, "sends": 0 });
        let never = json!({ "ready": 3_000, "sends": 0 });
        container.stage(1, 8, &[("chat", sends), ("batch", never)]);
        assert_eq!(container.says("1/batch.exit"), NOT_READY.to_string());
        assert_eq!(container.says("1/chat.exit"), "0");
        let waited = container.time("1/chat.json.began") - container.time("1/batch.json.started");
        assert!(waited > 4.0, "{waited}");
        assert!(!container.has("1/batch.json.began"));
        // The time is for getting ready, and not for sending.
        let long = json!({ "ready": 0, "sends": 6 });
        container.stage(2, 5, &[("chat", long)]);
        assert_eq!(container.says("2/chat.exit"), "0");
    }

    /// A container that was killed in the middle of a stage says so of what
    /// it was running, sends nothing twice, and goes on with the next one.
    #[test]
    fn a_stage_that_was_cut_short_is_not_run_again() {
        let Some(mut container) = Container::new() else {
            return;
        };
        let sends = json!({ "ready": 0, "sends": 0 });
        let long = json!({ "ready": 0, "sends": 3_000 });
        container.stage(1, LONG, &[("chat", long), ("documents", sends.clone())]);
        assert_eq!(container.says("1/documents.exit"), "0");
        let began = container.says("1/chat.json.began");
        assert!(!container.has("1/chat.exit"));
        container.is_killed_and_starts_again();
        assert_eq!(container.says("1/chat.exit"), "137");
        assert_eq!(container.says("1/documents.exit"), "0");
        assert_eq!(container.says("1/chat.json.began"), began);
        container.stage(2, LONG, &[("chat", sends)]);
        assert_eq!(container.says("2/chat.exit"), "0");
        assert_eq!(container.says("1/chat.json.began"), began);
    }
}
