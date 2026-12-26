// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Which models a change of the charter starts again: what the gate tells
//! ops, held to what is rendered. Every field of the charter is changed here,
//! and the test asks for each new one.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{Value, json};
use tenir_charter::Outcome;
use tenir_charter::evaluate::{Request, Revision, verdict_as_if_models_were_served};
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, render};
use tenir_record::values::Timestamp;
use tenir_record::{Name, Snapshot};

fn lab() -> Name {
    Name::new("lab").unwrap()
}

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

/// What a charter may hold besides that of the fixture.
fn everything() -> Value {
    json!({
        "state": "active",
        "callers": { "support": { "teams": ["growth"], "namespaces": ["helpdesk"] } },
        "console": { "address": "https://console.acme.dev", "actForPeople": false },
        "credentials": { "crm": { "host": "crm.acme.dev", "env": "CRM_TOKEN", "header": "x-key", "prefix": "Token ", "key": "token" } },
        "databaseVolume": { "size": "10Gi", "storageClass": "standard" },
        "imageCredentialProvider": { "config": "/etc/a.yaml", "binDir": "/opt/a" },
        "notify": { "ops": "ops", "teams": { "support": "support" } },
        "pins": [{ "component": "kserve", "version": "v0.21.0", "reason": "a reason", "until": "2027-01-01" }],
        "reach": { "support": { "hosts": ["crm.acme.dev"], "credentials": ["crm"] } },
        "services": { "pullSecret": "shop-registry" },
        "slack": { "channels": ["C0123456789"], "actForPeople": false },
        "snapshotStorage": { "endpoint": "https://s3.acme.dev", "bucket": "acme-snapshots", "region": "eu-west-1" },
    })
}

/// Another value of each field, at a place in the charter.
fn changes() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        (
            ".allocations.*.atOnce",
            "/allocations/support/atOnce",
            json!(3),
        ),
        (".allocations.*.cpu", "/allocations/support/cpu", json!("5")),
        (
            ".allocations.*.expiresAfter",
            "/allocations/draft/expiresAfter",
            json!("24h"),
        ),
        (
            ".allocations.*.gpus.*",
            "/allocations/support/gpus/nvidia-l4",
            json!(8),
        ),
        (
            ".allocations.*.memory",
            "/allocations/support/memory",
            json!("9Gi"),
        ),
        (
            ".allocations.*.proofs.gpuHoursPerWeek",
            "/allocations/support/proofs/gpuHoursPerWeek",
            json!(13),
        ),
        (
            ".allocations.*.sessions",
            "/allocations/support/sessions",
            json!(4),
        ),
        (".authority.*", "/authority/reach", json!("never")),
        (".bot", "/bot", json!("another[bot]")),
        (
            ".callers.*.namespaces[]",
            "/callers/support/namespaces/0",
            json!("other"),
        ),
        (
            ".callers.*.teams[]",
            "/callers/support/teams/0",
            json!("other"),
        ),
        (
            ".checkpoints.readSecret",
            "/checkpoints/readSecret",
            json!("other"),
        ),
        (
            ".checkpoints.storageClass",
            "/checkpoints/storageClass",
            json!("other"),
        ),
        (
            ".console.actForPeople",
            "/console/actForPeople",
            json!(true),
        ),
        (
            ".console.address",
            "/console/address",
            json!("https://other.acme.dev"),
        ),
        (".credentials.*.env", "/credentials/crm/env", json!("OTHER")),
        (
            ".credentials.*.header",
            "/credentials/crm/header",
            json!("other"),
        ),
        (
            ".credentials.*.host",
            "/credentials/crm/host",
            json!("other.acme.dev"),
        ),
        (".credentials.*.key", "/credentials/crm/key", json!("other")),
        (
            ".credentials.*.prefix",
            "/credentials/crm/prefix",
            json!("Other "),
        ),
        (
            ".databaseVolume.size",
            "/databaseVolume/size",
            json!("20Gi"),
        ),
        (
            ".databaseVolume.storageClass",
            "/databaseVolume/storageClass",
            json!("other"),
        ),
        (
            ".gpus.*.cpuPerGpu",
            "/gpus/nvidia-h100-80gb/cpuPerGpu",
            json!("24"),
        ),
        (
            ".gpus.*.memory",
            "/gpus/nvidia-h100-80gb/memory",
            json!("96Gi"),
        ),
        (
            ".gpus.*.memoryPerGpu",
            "/gpus/nvidia-l4/memoryPerGpu",
            json!("60Gi"),
        ),
        (
            ".gpus.*.nodes.*",
            "/gpus/nvidia-l4/nodes/pool",
            json!("other"),
        ),
        (".gpus.*.perNode", "/gpus/nvidia-l4/perNode", json!(8)),
        (
            ".imageCredentialProvider.binDir",
            "/imageCredentialProvider/binDir",
            json!("/opt/b"),
        ),
        (
            ".imageCredentialProvider.config",
            "/imageCredentialProvider/config",
            json!("/etc/b.yaml"),
        ),
        (".mayRun[].sandbox", "/mayRun/0/sandbox", json!("none")),
        (".mayRun[].type", "/mayRun/0/type", json!("agent")),
        (
            ".mustReuse.prometheus",
            "/mustReuse/prometheus",
            json!("http://prometheus.other.svc:9090"),
        ),
        (
            ".mustReuse.registry",
            "/mustReuse/registry",
            json!("other.acme.dev/tenir"),
        ),
        (".notify.ops", "/notify/ops", json!("other")),
        (".notify.teams.*", "/notify/teams/support", json!("other")),
        (".people.ops[]", "/people/ops/0", json!("other")),
        (
            ".people.teams.*[]",
            "/people/teams/support/0",
            json!("other"),
        ),
        (
            ".pins[].component",
            "/pins/0/component",
            json!("cert-manager"),
        ),
        (".pins[].reason", "/pins/0/reason", json!("another")),
        (".pins[].until", "/pins/0/until", json!("2027-02-02")),
        (".pins[].version", "/pins/0/version", json!("v0.20.0")),
        (
            ".reach.*.credentials[]",
            "/reach/support/credentials/0",
            json!("other"),
        ),
        (
            ".reach.*.hosts[]",
            "/reach/support/hosts/0",
            json!("other.acme.dev"),
        ),
        (
            ".registry.mirror",
            "/registry/mirror",
            json!("other.acme.dev/mirror"),
        ),
        (
            ".registry.pullSecret",
            "/registry/pullSecret",
            json!("other"),
        ),
        (
            ".registry.pushSecret",
            "/registry/pushSecret",
            json!("other"),
        ),
        (
            ".registry.readSecret",
            "/registry/readSecret",
            json!("other"),
        ),
        (
            ".registry.wraps",
            "/registry/wraps",
            json!("other.acme.dev/agents"),
        ),
        (
            ".services.pullSecret",
            "/services/pullSecret",
            json!("other"),
        ),
        (".slack.actForPeople", "/slack/actForPeople", json!(true)),
        (
            ".slack.channels[]",
            "/slack/channels/0",
            json!("C9876543210"),
        ),
        (
            ".snapshotStorage.bucket",
            "/snapshotStorage/bucket",
            json!("other-snapshots"),
        ),
        (
            ".snapshotStorage.endpoint",
            "/snapshotStorage/endpoint",
            json!("https://s3.other.dev"),
        ),
        (
            ".snapshotStorage.plugin.*",
            "/snapshotStorage/plugin/a",
            json!("c"),
        ),
        (
            ".snapshotStorage.region",
            "/snapshotStorage/region",
            json!("us-east-1"),
        ),
        (
            ".snapshotStorage.secret",
            "/snapshotStorage/secret",
            json!("other"),
        ),
        (
            ".snapshotStorage.settings.*",
            "/snapshotStorage/settings/a",
            json!("c"),
        ),
        (".state", "/state", json!("held")),
    ]
}

/// The fields with one value, and the name that the charter is found by.
const FIXED: [&str; 4] = [".cluster", ".kind", ".mustReuse.gitops", ".version"];

/// Every field of the charter that holds a value, from its schema.
fn fields() -> BTreeSet<String> {
    fn walk(node: &Value, at: &str, schema: &Value, found: &mut BTreeSet<String>) {
        if let Some(to) = node["$ref"].as_str() {
            let name = to.rsplit('/').next().unwrap();
            return walk(&schema["$defs"][name], at, schema, found);
        }
        let mut inside = Vec::new();
        for (name, field) in node["properties"].as_object().into_iter().flatten() {
            inside.push((format!("{at}.{name}"), field));
        }
        for (_, field) in node["patternProperties"].as_object().into_iter().flatten() {
            inside.push((format!("{at}.*"), field));
        }
        if node["additionalProperties"].is_object() {
            inside.push((format!("{at}.*"), &node["additionalProperties"]));
        }
        if node["items"].is_object() {
            inside.push((format!("{at}[]"), &node["items"]));
        }
        for form in ["anyOf", "oneOf", "allOf"] {
            for one in node[form].as_array().into_iter().flatten() {
                if one["type"] != "null" && one["const"].is_null() && one["enum"].is_null() {
                    inside.push((at.to_owned(), one));
                }
            }
        }
        if inside.is_empty() {
            found.insert(at.to_owned());
        }
        for (at, node) in inside {
            walk(node, &at, schema, found);
        }
    }
    let text = std::fs::read_to_string(root().join("schemas/charter.schema.json")).unwrap();
    let schema: Value = serde_json::from_str(&text).unwrap();
    let mut found = BTreeSet::new();
    walk(&schema, "", &schema, &mut found);
    found
}

/// Sets what is at `place`, or says that the charter has nothing there.
fn set(charter: &mut Value, place: &str, value: Value) -> bool {
    let there = charter.pointer_mut(place);
    there.map(|at| *at = value).is_some()
}

fn with_charter(record: &Snapshot, charter: &Value) -> Snapshot {
    let mut record = record.clone();
    let charter =
        serde_json::from_value(charter.clone()).unwrap_or_else(|e| panic!("{e}: {charter:#}"));
    for model in &mut record.platforms.get_mut(&lab()).unwrap().models {
        let size = tenir_record::Charter::volume_size(&charter, &model.versions);
        model.volume_size = model.volume_size.take().filter(|_| size.is_some());
    }
    record.charters.insert(lab(), charter);
    record
}

/// Each model with what makes the pods of its servers: Tenir's own object of
/// each version, and what KServe adds to every one of them.
fn servers(record: &Snapshot, packs: &Index) -> Vec<(String, Vec<Value>)> {
    let tree = render(record, &lab(), packs, &ArgoCd).unwrap_or_else(|e| panic!("{e:#?}"));
    // The other files, the definitions of KServe's kinds among them, are long
    // to read and hold none of it.
    let texts = tree
        .files
        .values()
        .map(|bytes| std::str::from_utf8(bytes).unwrap());
    let objects: Vec<Value> = texts
        .filter(|text| {
            text.lines().any(|line| {
                line.starts_with("kind: LLMInferenceService") || line == "kind: ConfigMap"
            })
        })
        .flat_map(|text| serde_saphyr::from_multiple::<Value>(text).unwrap())
        .collect();
    let shared: Vec<Value> = objects
        .iter()
        .filter(|o| {
            o["kind"] == "LLMInferenceServiceConfig"
                || o["kind"] == "ConfigMap" && o["metadata"]["namespace"] == "kserve"
        })
        .cloned()
        .collect();
    assert!(!shared.is_empty());
    let models = &record.platforms[&lab()].models;
    models
        .iter()
        .map(|model| {
            let mine = objects.iter().filter(|o| {
                o["kind"] == "LLMInferenceService"
                    && o["metadata"]["labels"]["tenir.dev/model"] == model.name.as_str()
            });
            let mine: Vec<Value> = mine.chain(&shared).cloned().collect();
            assert!(mine.len() > shared.len(), "{} has a server", model.name);
            (model.workload().to_string(), mine)
        })
        .collect()
}

/// What the gate says of the change of the charter to ops, who make it.
fn said(base: &Snapshot, head: &Snapshot, packs: &Index) -> String {
    match judged(base, head, packs) {
        Outcome::Allowed { why } | Outcome::Refused { why } => why,
        Outcome::Needs { from } => panic!("ops made it: {from:#?}"),
    }
}

fn judged(base: &Snapshot, head: &Snapshot, packs: &Index) -> Outcome {
    let of = |snapshot| Revision {
        snapshot,
        errors: &[],
    };
    let ops = ["avery".to_owned()];
    let report = verdict_as_if_models_were_served(
        of(base),
        of(head),
        Request {
            actor: "avery",
            pushers: Some(&ops),
            approvals: &[],
            rendered: true,
            now: Timestamp::parse("2026-12-23T12:00:00Z").unwrap(),
        },
        packs,
    );
    let verdict = report
        .verdicts
        .iter()
        .find(|v| v.change.starts_with("charter lab "))
        .unwrap_or_else(|| panic!("{:#?}", report.verdicts));
    verdict.outcome.clone()
}

/// The models that the gate names as starting again.
fn told(said: &str) -> BTreeSet<String> {
    said.split("every copy of ")
        .skip(1)
        .filter_map(|rest| rest.split_once(" starts again"))
        .flat_map(|(names, _)| names.split(" on ").next().unwrap().split(", "))
        .map(str::to_owned)
        .collect()
}

/// Ops read of every model whose pods a change of the charter makes anew,
/// and of no other: each field of the charter is changed, where the models'
/// files are in volumes and where each copy downloads its own.
#[test]
fn ops_read_which_models_a_charter_starts_again() {
    let packs = Index::builtin().expect("the packs in packs/ load");
    let dir = root().join("fixtures/packs/models");
    let (record, errors) = Snapshot::from_dir(&dir).expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");

    let mut volumes = serde_json::to_value(&record.charters[&lab()]).unwrap();
    for (field, value) in everything().as_object().unwrap() {
        volumes[field] = value.clone();
    }
    volumes["mustReuse"]
        .as_object_mut()
        .unwrap()
        .remove("registry");
    volumes["allocations"]["support"]["sessions"] = json!(3);
    let mut downloads = volumes.clone();
    volumes["registry"] = json!({ "wraps": "registry.acme.dev/agents", "mirror": "registry.acme.dev/mirror", "pushSecret": "push", "readSecret": "read", "pullSecret": "pull" });
    downloads["mustReuse"]["registry"] = json!("registry.acme.dev/tenir");
    downloads["snapshotStorage"] =
        json!({ "plugin": { "a": "b" }, "settings": { "a": "b" }, "secret": "bucket" });
    downloads["checkpoints"] = json!({ "readSecret": "hf-token" });

    let mut changed = BTreeSet::new();
    let mut restarted = BTreeSet::new();
    for charter in [&volumes, &downloads] {
        let base = with_charter(&record, charter);
        let before = servers(&base, &packs);
        // Whether the change starts any model again.
        let judged = |field: &str, other: &Value| {
            assert_ne!(charter, other, "{field}");
            let head = with_charter(&record, other);
            let said = said(&base, &head, &packs);
            // Nobody approves that one: the gate refuses it.
            if field == ".checkpoints.storageClass" {
                assert!(said.contains("checkpoints.storageClass would become other"));
                return false;
            }
            let after = servers(&head, &packs);
            let anew: BTreeSet<String> = before
                .iter()
                .zip(&after)
                .filter(|(a, b)| a != b)
                .map(|((name, _), _)| name.clone())
                .collect();
            assert_eq!(told(&said), anew, "{field}: {said}");
            !anew.is_empty()
        };
        let mut heads = Vec::new();
        for (field, place, value) in changes() {
            let mut other = charter.clone();
            if set(&mut other, place, value) {
                changed.insert(field.to_owned());
                heads.push((field, other));
            }
        }
        // Each renders a whole platform, so they share the machine's cores.
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        std::thread::scope(|scope| {
            let each = heads.chunks(heads.len().div_ceil(cores));
            let running: Vec<_> = each
                .map(|heads| {
                    scope.spawn(|| {
                        let again = heads.iter().filter(|(field, other)| judged(field, other));
                        again.map(|(field, _)| *field).collect::<Vec<_>>()
                    })
                })
                .collect();
            for one in running {
                restarted.extend(
                    one.join()
                        .unwrap_or_else(|why| std::panic::resume_unwind(why)),
                );
            }
        });
    }
    let known: BTreeSet<String> = changed
        .iter()
        .cloned()
        .chain(FIXED.map(str::to_owned))
        .collect();
    assert_eq!(known, fields(), "each field of the charter is changed here");
    assert_eq!(
        restarted.into_iter().collect::<Vec<_>>(),
        [
            ".checkpoints.readSecret",
            ".gpus.*.cpuPerGpu",
            ".gpus.*.memoryPerGpu",
            ".gpus.*.nodes.*",
            ".mustReuse.registry",
            ".registry.mirror",
        ]
    );
}

/// A record that cannot be rendered stops every change, those of tasks and
/// agents too. So the gate lets no charter leave one: what the renderer asks
/// of it for a placed model is kept, though no file of these is accepted, and
/// where the record has another charter too.
#[test]
fn a_charter_that_could_not_be_rendered_is_refused() {
    let packs = Index::builtin().expect("the packs in packs/ load");
    let dir = root().join("fixtures/packs/models");
    let (base, errors) = Snapshot::from_dir(&dir).expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    let charter = serde_json::to_value(&base.charters[&lab()]).unwrap();
    let removed: [(&str, &str); 4] = [
        ("/allocations/support", "gpus"),
        ("/allocations", "support"),
        ("/gpus", "nvidia-l4"),
        ("", "checkpoints"),
    ];
    let mut heads: Vec<(String, Snapshot)> = removed
        .iter()
        .map(|(at, field)| {
            let mut other = charter.clone();
            let gone = other.pointer_mut(at).unwrap();
            assert!(gone.as_object_mut().unwrap().remove(*field).is_some());
            let mut head = base.clone();
            let other = serde_json::from_value(other).unwrap();
            head.charters.insert(lab(), other);
            (format!("{at}/{field}"), head)
        })
        .collect();
    let with = |at: &str, value: Value| {
        let mut other = charter.clone();
        assert!(set(&mut other, at, value), "{at}");
        let mut head = base.clone();
        let other = serde_json::from_value(other).unwrap();
        head.charters.insert(lab(), other);
        (at.to_owned(), head)
    };
    heads.push(with("/gpus/nvidia-h100-80gb/memoryPerGpu", json!("70Gi")));
    heads.push(with("/gpus/nvidia-h100-80gb/perNode", json!(0)));
    let mut none = base.clone();
    none.charters.clear();
    heads.push(("no charter".to_owned(), none));

    let mut prod = base.charters[&lab()].clone();
    prod.cluster = Name::new("prod").unwrap();
    let and_prod = |record: &Snapshot| {
        let mut record = record.clone();
        record.charters.insert(prod.cluster.clone(), prod.clone());
        record
    };
    for (what, head) in &heads {
        let errors = render(head, &lab(), &packs, &ArgoCd).expect_err(what);
        for (base, head) in [
            (base.clone(), head.clone()),
            (and_prod(&base), and_prod(head)),
        ] {
            let outcome = judged(&base, &head, &packs);
            assert!(
                matches!(&outcome, Outcome::Refused { why } if why.contains("off first")),
                "{what}: {outcome:#?}, and it is not rendered: {errors:#?}"
            );
        }
    }
    // The nearest that is rendered passes.
    let (_, fewer) = with(
        "/allocations/support/gpus",
        json!({ "nvidia-h100-80gb": 1 }),
    );
    assert!(render(&fewer, &lab(), &packs, &ArgoCd).is_ok());
    assert!(matches!(
        judged(&base, &fewer, &packs),
        Outcome::Allowed { .. }
    ));
}
