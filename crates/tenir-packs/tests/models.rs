// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The packs that only models need, rendered: cert-manager, KServe and the
//! door in front of models.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};
use tenir_packs::Index;
use tenir_packs::render::model_proof::GENERATOR_IMAGE;
use tenir_packs::render::{ArgoCd, Generated, render};
use tenir_record::values::ImageRef;
use tenir_record::{Name, Snapshot};

const WAVE: &str = "argocd.argoproj.io/sync-wave";
const OPTIONS: &str = "argocd.argoproj.io/sync-options";
/// What a client-side apply can keep in an annotation.
const ANNOTATIONS: usize = 262_144;
/// What etcd takes in one request by default.
const REQUEST: usize = 1_572_864;

/// The files of a record, by path.
type Files = BTreeMap<String, Vec<u8>>;

fn packs() -> Index {
    Index::builtin().expect("the packs in packs/ load")
}

/// The platform with both packs, its platform file and charter as `edit`
/// leaves them.
fn rendered(edit: impl Fn(&mut Files)) -> Generated {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/packs/models");
    let (record, errors) = Snapshot::from_dir(&dir).expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    let mut files = record.files.clone();
    edit(&mut files);
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    render(&record, &Name::new("lab").unwrap(), &packs(), &ArgoCd)
        .unwrap_or_else(|e| panic!("{e:#?}"))
}

fn platform(files: &mut Files, edit: impl Fn(&str) -> String) {
    let file = files
        .get_mut("platform/lab/platform.yaml")
        .expect("a platform");
    *file = edit(std::str::from_utf8(file).unwrap()).into_bytes();
}

/// Every object of a component, with its file.
fn objects(tree: &Generated, component: &str) -> Vec<(String, Value)> {
    under(tree, &format!("serving/{component}/"))
}

/// Every object of the files under `folder`, with its file.
fn under(tree: &Generated, folder: &str) -> Vec<(String, Value)> {
    let root = format!("platform/lab/{folder}");
    tree.files
        .iter()
        .filter_map(|(path, bytes)| Some((path.to_string().strip_prefix(&root)?.to_owned(), bytes)))
        .flat_map(|(file, bytes)| {
            serde_saphyr::from_multiple::<Value>(std::str::from_utf8(bytes).unwrap())
                .unwrap()
                .into_iter()
                .map(move |object| (file.clone(), object))
        })
        .collect()
}

fn object<'a>(objects: &'a [(String, Value)], kind: &str, name: &str) -> &'a Value {
    objects
        .iter()
        .map(|(_, o)| o)
        .find(|o| o["kind"] == kind && o["metadata"]["name"] == name)
        .unwrap_or_else(|| panic!("no {kind} {name}"))
}

/// Every image a value names in any text: `<name>:<tag>`, with a path and a
/// tag that starts with a digit, a `v` or `latest`.
fn images(value: &Value, found: &mut BTreeSet<String>) {
    match value {
        Value::String(text) => {
            for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || "._-/:@".contains(c))) {
                let Ok(image) = ImageRef::parse(word) else {
                    continue;
                };
                if image.name().contains('/')
                    && image.tag().is_some_and(|tag| {
                        tag == "latest" || tag.starts_with(|c: char| c == 'v' || c.is_ascii_digit())
                    })
                {
                    found.insert(word.to_owned());
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| images(item, found)),
        Value::Object(members) => members.values().for_each(|item| images(item, found)),
        _ => {}
    }
}

/// The images of both packs' objects, but the text of the kinds' schemas,
/// and of the models, which run KServe's.
fn all_images(tree: &Generated) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for (_, object) in under(tree, "models/support/") {
        images(&object, &mut found);
    }
    for component in ["cert-manager", "kserve"] {
        for (_, object) in objects(tree, component) {
            if object["kind"] != "CustomResourceDefinition" {
                images(&object, &mut found);
            }
        }
    }
    found
}

/// The images of a pack but the one that a model's proof alone runs: no object
/// of the record has it, only the Job that the keeper starts, and
/// `model_proof.rs` holds that one to its digest and to the mirror.
fn rendered_images<'a>(packs: &'a Index, pack: &str) -> impl Iterator<Item = &'a ImageRef> {
    let images = packs.get(pack).unwrap().images.iter();
    images
        .filter(|(name, _)| name.as_str() != GENERATOR_IMAGE)
        .map(|(_, image)| image)
}

#[test]
fn every_image_is_pinned_wherever_it_is_named() {
    let tree = rendered(|_| {});
    let packs = packs();
    let pinned: BTreeSet<String> = ["cert-manager", "kserve"]
        .iter()
        .flat_map(|pack| rendered_images(&packs, pack))
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        all_images(&tree),
        pinned,
        "each image a pack lists is named, by its digest, and no other is"
    );

    // The places that are not an `image` field of an object.
    let cert_manager = objects(&tree, "cert-manager");
    let arguments = &object(&cert_manager, "Deployment", "cert-manager")["spec"]["template"]["spec"]
        ["containers"][0]["args"];
    let solver = &packs.get("cert-manager").unwrap().images["acmesolver"];
    assert!(
        arguments
            .as_array()
            .unwrap()
            .contains(&json!(format!("--acme-http01-solver-image={solver}"))),
        "{arguments}"
    );
    let kserve = objects(&tree, "kserve");
    let settings = &object(&kserve, "ConfigMap", "inferenceservice-config")["data"];
    let initializer: Value =
        serde_json::from_str(settings["storageInitializer"].as_str().unwrap()).unwrap();
    assert_eq!(
        initializer["image"],
        packs.get("kserve").unwrap().images["storageInitializer"].to_string()
    );
}

/// The keys of every `ClusterIssuer` are in cert-manager's namespace, whoever
/// made it: a removal leaves the namespace, and Argo CD is in sync without it.
#[test]
fn a_removal_leaves_the_namespace_that_holds_issuers_keys() {
    let tree = rendered(|_| {});
    let cert_manager = objects(&tree, "cert-manager");
    let annotations =
        &object(&cert_manager, "Namespace", "cert-manager")["metadata"]["annotations"];
    assert_eq!(
        annotations["argocd.argoproj.io/sync-options"],
        "Prune=false"
    );
    assert_eq!(
        annotations["argocd.argoproj.io/compare-options"],
        "IgnoreExtraneous"
    );
}

#[test]
fn with_a_mirror_every_image_comes_from_it() {
    let tree = rendered(|files| {
        let charter = String::from_utf8(files["charter/lab.yaml"].clone()).unwrap();
        files.insert(
            "charter/lab.yaml".to_owned(),
            format!("{charter}registry: {{ wraps: registry.example.com/acme/agents, mirror: registry.example.com/acme/mirror, pushSecret: acme-registry-push }}\n")
                .into_bytes(),
        );
    });
    let found = all_images(&tree);
    let packs = packs();
    let listed: BTreeSet<&str> = ["cert-manager", "kserve"]
        .iter()
        .flat_map(|pack| rendered_images(&packs, pack))
        .map(|image| image.digest().unwrap())
        .collect();
    assert_eq!(found.len(), listed.len(), "{found:#?}");
    for image in found {
        assert!(
            image.starts_with("registry.example.com/acme/mirror/"),
            "{image} is pulled from somewhere else"
        );
        assert!(
            listed.contains(ImageRef::parse(&image).unwrap().digest().unwrap()),
            "{image}"
        );
    }
}

/// The wave of each of a component's files.
fn waves(tree: &Generated, component: &str) -> BTreeMap<String, u32> {
    let mut waves = BTreeMap::new();
    for (file, object) in objects(tree, component) {
        let wave = object["metadata"]["annotations"][WAVE]
            .as_str()
            .unwrap_or_else(|| panic!("{file}: {} has no wave", object["metadata"]["name"]))
            .parse()
            .unwrap();
        assert_eq!(*waves.entry(file).or_insert(wave), wave);
    }
    waves
}

/// One sync applies a first build, so the waves alone keep upstream's order:
/// cert-manager and the proof that its webhook answers, the kinds, the
/// controller, the proof that its webhook answers, and what the webhook
/// admits.
#[test]
fn a_webhook_answers_before_what_it_admits_is_applied() {
    let tree = rendered(|_| {});
    let wave = |file: &str, wave| (file.to_owned(), wave);
    assert_eq!(
        waves(&tree, "cert-manager"),
        BTreeMap::from([wave("cert-manager.yaml", 0), wave("webhook-check.yaml", 1)])
    );
    let kserve = BTreeMap::from([
        wave("namespace.yaml", 100),
        wave("llminferenceserviceconfigs.yaml", 100),
        wave("llminferenceservices.yaml", 100),
        wave("inference-kinds.yaml", 100),
        wave("rights.yaml", 101),
        wave("controller.yaml", 101),
        wave("webhook-check.yaml", 102),
        wave("preset.yaml", 103),
    ]);
    assert_eq!(waves(&tree, "kserve"), kserve);

    // On a cluster that has its own cert-manager, the pack is no component,
    // and KServe renders the same.
    let adopted = rendered(|files| {
        platform(files, |text| {
            let (head, rest) = text.split_once("  - name: cert-manager\n").unwrap();
            let (_, kserve) = rest.split_once("  - name: kserve\n").unwrap();
            format!("{head}  - name: kserve\n{kserve}")
        });
    });
    assert!(objects(&adopted, "cert-manager").is_empty());
    assert_eq!(objects(&adopted, "kserve"), objects(&tree, "kserve"));
}

/// A check's Job proves the webhook only if the API server has to call it for
/// the object the Job sends: the webhook's rules cover it, and a call that
/// fails refuses it.
#[test]
fn the_object_a_check_sends_goes_through_the_webhook() {
    let tree = rendered(|_| {});
    for (component, job, configuration, resource) in [
        (
            "cert-manager",
            "cert-manager-webhook-check",
            "cert-manager-webhook",
            "issuers",
        ),
        (
            "kserve",
            "kserve-webhook-check",
            "llminferenceserviceconfig.serving.kserve.io",
            "llminferenceserviceconfigs",
        ),
    ] {
        let objects = objects(&tree, component);
        let sent: Value = serde_saphyr::from_str(
            object(&objects, "ConfigMap", job)["data"]["object.yaml"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        let (group, version) = sent["apiVersion"]
            .as_str()
            .unwrap()
            .split_once('/')
            .unwrap();
        let covers = |list: &Value, wanted: &str| {
            list.as_array()
                .unwrap()
                .iter()
                .any(|one| one == wanted || one == "*" || one == "*/*")
        };
        let webhooks =
            &object(&objects, "ValidatingWebhookConfiguration", configuration)["webhooks"];
        assert!(
            webhooks.as_array().unwrap().iter().any(|webhook| {
                webhook["failurePolicy"] == "Fail"
                    && webhook["rules"].as_array().unwrap().iter().any(|rule| {
                        covers(&rule["apiGroups"], group)
                            && covers(&rule["apiVersions"], version)
                            && covers(&rule["operations"], "CREATE")
                            && covers(&rule["resources"], resource)
                    })
            }),
            "{component}: {webhooks:#}"
        );
        // It keeps nothing, and may do nothing but that.
        let pod = &object(&objects, "Job", job)["spec"]["template"]["spec"];
        assert!(
            pod["containers"][0]["args"]
                .as_array()
                .unwrap()
                .contains(&json!("--dry-run=server"))
        );
        // With a setting of the connection, kubectl asks localhost and not the
        // cluster its pod runs in, and the Job never completes.
        assert_eq!(
            pod["containers"][0]["args"],
            json!([
                "create",
                "--dry-run=server",
                "--filename=/check/object.yaml"
            ])
        );
        assert_eq!(
            object(&objects, "Role", job)["rules"],
            json!([{ "apiGroups": [group], "resources": [resource], "verbs": ["create"] }])
        );
    }
}

/// The kinds are the largest objects Tenir applies. Each fits one request,
/// and one that is too large for a client-side apply is applied by the
/// server.
#[test]
fn the_large_kinds_are_applied_by_the_server() {
    let tree = rendered(|_| {});
    let mut by_server = Vec::new();
    for component in ["cert-manager", "kserve"] {
        for (_, object) in objects(&tree, component) {
            let name = object["metadata"]["name"].as_str().unwrap();
            let size = serde_json::to_string(&object).unwrap().len();
            // The API server also stores who set each field, which for a
            // schema may be as large as the schema.
            assert!(size < REQUEST / 2, "{name} is {size} bytes");
            let marked = object["metadata"]["annotations"][OPTIONS] == "ServerSideApply=true";
            assert_eq!(marked, size > ANNOTATIONS, "{name} is {size} bytes");
            if marked {
                by_server.push(name.to_owned());
            }
        }
    }
    assert_eq!(
        by_server,
        [
            "llminferenceserviceconfigs.serving.kserve.io",
            "llminferenceservices.serving.kserve.io"
        ]
    );
}

/// Each right a rule list grants: `<group>/<resource> <verb>`, with the names
/// a rule holds it to.
fn rights(rules: &Value) -> BTreeSet<String> {
    let list = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
    };
    let mut rights = BTreeSet::new();
    for rule in rules.as_array().unwrap() {
        let mut names = list(&rule["resourceNames"]);
        names.sort();
        for group in list(&rule["apiGroups"]) {
            for resource in list(&rule["resources"]) {
                for verb in list(&rule["verbs"]) {
                    rights.insert(format!("{group}/{resource} {verb} {}", names.join(",")));
                }
            }
        }
    }
    rights
}

/// KServe's controller reads across the cluster and writes a model's objects
/// only where a RoleBinding lets it: in the namespaces that hold models.
#[test]
fn kserve_s_controller_writes_only_where_models_are() {
    let tree = rendered(|_| {});
    let kserve = objects(&tree, "kserve");
    let packs = packs();
    let upstream: Vec<Value> =
        serde_saphyr::from_multiple(packs.file("kserve", "upstream/controller.yaml").unwrap())
            .unwrap();
    let upstream = upstream
        .iter()
        .find(|o| o["kind"] == "ClusterRole")
        .unwrap();
    let theirs = rights(&upstream["rules"]);
    let of = |kind: &str, name: &str| rights(&object(&kserve, kind, name)["rules"]);
    let everywhere = of("ClusterRole", "kserve-llmisvc-manager-role");
    let models = of("ClusterRole", "tenir-kserve-models");
    let presets = of("Role", "tenir-kserve-presets");
    for granted in [&everywhere, &models, &presets] {
        let beyond: Vec<&String> = granted.difference(&theirs).collect();
        assert!(beyond.is_empty(), "upstream grants none of {beyond:?}");
    }

    let writes = |right: &&String| {
        let verb = right.split(' ').nth(1).unwrap();
        !["get", "list", "watch"].contains(&verb)
    };
    let written = |granted: &BTreeSet<String>| -> Vec<String> {
        let kinds: BTreeSet<&str> = granted
            .iter()
            .filter(writes)
            .map(|right| right.split(' ').next().unwrap())
            .collect();
        kinds.into_iter().map(ToOwned::to_owned).collect()
    };
    assert_eq!(
        written(&everywhere),
        [
            "apiextensions.k8s.io/customresourcedefinitions/status",
            "authentication.k8s.io/tokenreviews",
            "authorization.k8s.io/subjectaccessreviews",
        ]
    );
    assert_eq!(
        written(&models),
        [
            "/events",
            "/secrets",
            "/services",
            "apps/deployments",
            "serving.kserve.io/llminferenceservices",
            "serving.kserve.io/llminferenceservices/finalizers",
            "serving.kserve.io/llminferenceservices/status",
        ]
    );
    assert_eq!(
        written(&presets),
        [
            "/events",
            "serving.kserve.io/llminferenceserviceconfigs",
            "serving.kserve.io/llminferenceserviceconfigs/finalizers",
            "serving.kserve.io/llminferenceserviceconfigs/status",
        ]
    );
    // Nothing here binds a model's rights: each namespace of models does.
    let bound: BTreeSet<(&str, &str)> = kserve
        .iter()
        .filter(|(_, o)| o["roleRef"].is_object())
        .map(|(_, o)| {
            (
                o["kind"].as_str().unwrap(),
                o["roleRef"]["name"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        bound.into_iter().collect::<Vec<_>>(),
        [
            ("ClusterRoleBinding", "kserve-llmisvc-manager-role"),
            ("RoleBinding", "kserve-webhook-check"),
            ("RoleBinding", "llmisvc-leader-election-role"),
            ("RoleBinding", "tenir-kserve-presets"),
        ]
    );
    // Across the cluster it loses writes alone: a kind it lists or watches from
    // its start and may no longer read would keep it from starting.
    let lost: Vec<&String> = theirs
        .difference(&everywhere)
        .filter(|right| !writes(right) && !right.contains("coordination.k8s.io/leases"))
        .collect();
    assert!(lost.is_empty(), "{lost:?}");
    // Its leader election has its own right, in its own namespace.
    let election = object(&kserve, "Role", "llmisvc-leader-election-role");
    assert_eq!(election["metadata"]["namespace"], "kserve");
    assert_eq!(
        rights(&election["rules"]),
        ["create", "get", "list", "update"]
            .iter()
            .map(|verb| format!("coordination.k8s.io/leases {verb} "))
            .collect()
    );
}

#[test]
fn kserve_s_settings_are_those_of_models_alone() {
    let tree = rendered(|_| {});
    let kserve = objects(&tree, "kserve");
    let settings = object(&kserve, "ConfigMap", "inferenceservice-config")["data"]
        .as_object()
        .unwrap();
    for gone in [
        "_example",
        "agent",
        "batcher",
        "explainers",
        "localModel",
        "logger",
        "router",
    ] {
        assert!(!settings.contains_key(gone), "{gone}");
    }
    for kept in ["storageInitializer", "credentials", "ingress"] {
        serde_json::from_str::<Value>(settings[kept].as_str().unwrap())
            .unwrap_or_else(|e| panic!("{kept}: {e}"));
    }
    let storage: Value =
        serde_json::from_str(settings["storageInitializer"].as_str().unwrap()).unwrap();
    assert_eq!(
        storage["enableModelcar"], false,
        "an oci:// address would run an image that nothing pins"
    );
    // Off unless the settings turn it on.
    assert!(
        settings.values().all(|text| !text
            .as_str()
            .unwrap()
            .contains("enableLLMInferenceServiceTLS")),
        "models' pods serve plain HTTP"
    );
    let controller =
        &object(&kserve, "Deployment", "llmisvc-controller-manager")["spec"]["template"]["spec"];
    let environment = controller["containers"][0]["env"].as_array().unwrap();
    assert_eq!(environment.len(), 2, "upstream's and one more");
    assert!(
        environment
            .contains(&json!({ "name": "PREVENT_WELL_KNOWN_CONFIG_DELETION", "value": "false" }))
    );
    let presets: Vec<&str> = kserve
        .iter()
        .filter(|(_, o)| o["kind"] == "LLMInferenceServiceConfig")
        .map(|(_, o)| o["metadata"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(presets, ["kserve-config-llm-template"]);
}

/// The names of the kinds a tree brings for a model's router.
fn inference_kinds(tree: &Generated) -> Vec<String> {
    objects(tree, "kserve")
        .into_iter()
        .filter(|(file, _)| file == "inference-kinds.yaml")
        .map(|(_, o)| o["metadata"]["name"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_kind_the_cluster_has_is_left_alone() {
    const POOLS: &str = "inferencepools.inference.networking.k8s.io";
    const OBJECTIVES: &str = "inferenceobjectives.llm-d.ai";
    let with = |names: &str| {
        inference_kinds(&rendered(|files| {
            platform(files, |text| {
                let reason = "    reason: Models run under KServe.\n";
                assert!(text.contains(reason));
                text.replace(
                    reason,
                    &format!("{reason}    parameters: {{ crdsInCluster: \"{names}\" }}\n"),
                )
            });
        }))
    };
    assert_eq!(inference_kinds(&rendered(|_| {})), [POOLS, OBJECTIVES]);
    assert_eq!(with(POOLS), [OBJECTIVES], "as on GKE");
    assert_eq!(with(OBJECTIVES), [POOLS]);
    assert!(with(&format!("{POOLS},{OBJECTIVES}")).is_empty());
}

/// What Kubernetes' own types make of the objects: a kind's schema and a
/// Job's pod parse, and every field of the Job and its account is known.
#[test]
fn kubernetes_types_take_the_kinds_and_the_checks() {
    use k8s_openapi::api::batch::v1::Job;
    use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;

    let tree = rendered(|_| {});
    let mut kinds = Vec::new();
    for component in ["cert-manager", "kserve"] {
        for (file, object) in objects(&tree, component) {
            match object["kind"].as_str().unwrap() {
                "CustomResourceDefinition" => {
                    let crd: CustomResourceDefinition = serde_json::from_value(object)
                        .unwrap_or_else(|e| panic!("{component}/{file}: {e}"));
                    assert_eq!(
                        crd.spec.versions.iter().filter(|v| v.storage).count(),
                        1,
                        "{component}/{file}"
                    );
                    kinds.push(crd.metadata.name.unwrap());
                }
                "Job" => {
                    let job: Job = serde_json::from_value(object.clone())
                        .unwrap_or_else(|e| panic!("{component}/{file}: {e}"));
                    assert_eq!(serde_json::to_value(&job).unwrap()["spec"], object["spec"]);
                }
                _ => {}
            }
        }
    }
    // The packs' own checks name every kind they bring.
    let packs = packs();
    let mut checked: Vec<String> = ["cert-manager", "kserve"]
        .iter()
        .flat_map(|pack| &packs.get(pack).unwrap().checks)
        .filter_map(|check| match &check.check {
            tenir_packs::model::PlatformCheckKind::Crds(names) => Some(names.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    kinds.sort();
    checked.sort();
    assert_eq!(kinds, checked);
}

/// Every object of the door, by its file: the pack's, and those that follow
/// the models.
fn door(tree: &Generated) -> Vec<(String, Value)> {
    let mut all = objects(tree, "model-door");
    all.extend(
        tree.files
            .iter()
            .filter(|(path, _)| path.to_string().starts_with("platform/lab/models/door/"))
            .flat_map(|(path, bytes)| {
                serde_saphyr::from_multiple::<Value>(std::str::from_utf8(bytes).unwrap())
                    .unwrap()
                    .into_iter()
                    .map(move |object| (path.to_string(), object))
            }),
    );
    all
}

/// What CI's job `door` gives the real Envoy, and what a reviewer reads.
#[test]
fn the_door_in_front_of_models() {
    let mut tree = rendered(|_| {});
    tree.files.retain(|path, _| {
        let path = path.to_string();
        path.contains("/serving/model-door/") || path.contains("/models/door/")
    });
    let paths: Vec<String> = tree.files.keys().map(ToString::to_string).collect();
    assert_eq!(
        paths,
        [
            "platform/lab/serving/model-door/certificate.yaml",
            "platform/lab/serving/model-door/config.yaml",
            "platform/lab/serving/model-door/door.yaml",
            "platform/lab/serving/model-door/namespace.yaml",
            "platform/lab/serving/model-door/network-policy.yaml",
            "platform/lab/models/door/door-routes.yaml",
            "platform/lab/models/door/network-policy.yaml",
        ]
    );
    insta::assert_snapshot!(tree.to_text());
}

/// The same platform, where the task growth/triage names the model that lists
/// it, and support/support-assistant has dropped the task growth/nightly.
fn called_by_a_task(files: &mut Files) {
    platform(files, |text| {
        let image = |digit: &str| format!("ghcr.io/acme/triage@sha256:{}", digit.repeat(64));
        // What tasks run on, as fixtures/packs/workloads has it.
        let runs_tasks = r#"
  - name: agent-substrate
    pack: agent-substrate
    version: v1.0.1
    parameters:
      routerIdentities: spiffe://cluster.local/ns/ax-system/sa/ax-server,spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper
      globalOwners: system:serviceaccount:ax-system:ax-server
    reason: Tasks run in gVisor sandboxes on Agent Substrate.
  - name: tenir-workers
    pack: worker-pool
    version: v1.0.1
    parameters: { size: 2, workerCpu: "1", workerMemory: 2Gi }
    reason: The accepted workloads' runs, and AX's canary task.
  - name: ax
    pack: ax
    version: 28c414720e32
    parameters:
      storageClass: standard
      tenirImage: ghcr.io/tenir-dev/tenir:0.4.0@sha256:1111111111111111111111111111111111111111111111111111111111111111
    reason: Tasks are AX tasks.
"#;
        text.replace("components:\n", &format!("components:{runs_tasks}"))
            .replace(
            "models:\n",
            &format!(
                "workloads:\n  - workload: growth/triage\n    image: {}\n    original: {}\n    command: [/agent]\n    finishWithin: 5m\n    allocation: {{ cpu: 500m, memory: 1Gi, atOnce: 1 }}\n    reach: {{ models: [support/support-assistant] }}\nmodels:\n",
                image("4"),
                image("3")
            ),
        ) + "  - { team: support, name: support-assistant, caller: growth/nightly, dropped: 2026-12-18 }\n"
    });
    let charter = files.get_mut("charter/lab.yaml").expect("a charter");
    *charter = std::str::from_utf8(charter)
        .unwrap()
        .replace(
            "teams: { support: [sam] }",
            "teams: { support: [sam], growth: [alice] }",
        )
        .replace(
            "  draft: {",
            "  growth: { cpu: \"1\", memory: 2Gi, atOnce: 1 }\n  draft: {",
        )
        .into_bytes();
}

/// The files that a task or an agent among the callers changes, and the rest
/// as it was. CI's job `door` gives them to the real Envoy too.
#[test]
fn the_door_that_a_task_calls() {
    let (alone, mut called) = (rendered(|_| {}), rendered(called_by_a_task));
    let doors = |path: &str| path.contains("/serving/") || path.contains("/models/door/");
    called
        .files
        .retain(|path, bytes| doors(&path.to_string()) && alone.files.get(path) != Some(bytes));
    let paths: Vec<String> = called.files.keys().map(ToString::to_string).collect();
    assert_eq!(
        paths,
        [
            "platform/lab/serving/model-door/config.yaml",
            "platform/lab/serving/model-door/door.yaml",
            "platform/lab/models/door/door-routes.yaml",
            "platform/lab/models/door/network-policy.yaml",
        ]
    );
    insta::assert_snapshot!(called.to_text());
}

/// The scenarios of a new version run on the gateway of the running one, so
/// both sides are open once the new version alone names a model, and shut again
/// with it.
#[test]
fn a_model_that_a_new_version_names_is_reached_before_it_runs() {
    let named = "    reach: { models: [support/support-assistant] }\nmodels:";
    let with = |last: &str| {
        rendered(|files| {
            called_by_a_task(files);
            platform(files, |text| {
                assert!(text.contains(named), "{text}");
                text.replace(named, &format!("{last}models:"))
            });
        })
    };
    let next = |reach: &str| {
        format!(
            "    next:\n      workload: growth/triage\n      image: ghcr.io/acme/triage@sha256:{}\n      original: ghcr.io/acme/triage@sha256:{}\n      command: [/agent]\n      finishWithin: 5m\n      allocation: {{ cpu: 500m, memory: 1Gi, atOnce: 1 }}\n{reach}",
            "6".repeat(64),
            "5".repeat(64)
        )
    };
    let egress = |tree: &Generated| {
        let gateway = under(tree, "ax/gateways/growth-triage.yaml");
        object(&gateway, "Gateway", "triage")["spec"]["egress"].clone()
    };
    let side = |tree: &Generated| -> Vec<(String, Value)> { door(tree) };

    let runs = rendered(called_by_a_task);
    let rule = tenir_packs::render::model_door::egress_rule();
    assert_eq!(egress(&runs), json!([rule]));

    let proven = with(&next(
        "      reach: { models: [support/support-assistant] }\n",
    ));
    assert_eq!(egress(&proven), egress(&runs));
    assert_eq!(side(&proven), side(&runs));

    let neither = with(&next(""));
    assert_eq!(egress(&neither), json!([]));
    assert_ne!(side(&neither), side(&runs));
}

/// The gateway's own pods come in, and no other of its namespace.
#[test]
fn the_egress_gateway_alone_comes_in_for_a_task() {
    let from = |tree: &Generated| -> Vec<Value> {
        let policy = object(&door(tree), "NetworkPolicy", "door-callers").clone();
        policy["spec"]["ingress"][0]["from"]
            .as_array()
            .unwrap()
            .clone()
    };
    let before = from(&rendered(|_| {}));
    let mut after = from(&rendered(called_by_a_task));
    assert_eq!(
        after.pop().unwrap(),
        json!({
            "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "ate-system" } },
            "podSelector": { "matchLabels": { "app": "atenet-egress" } },
        })
    );
    assert_eq!(after, before);
}

/// The second name leads to the same pods and port, and the record holds its
/// Service, its certificate and its routes only as they render.
#[test]
fn the_door_s_second_name_is_only_as_tenir_renders_it() {
    use tenir_packs::render::{check, model_door};
    let tree = rendered(called_by_a_task);
    let all = door(&tree);
    let service = |name: &str| object(&all, "Service", name)["spec"].clone();
    assert_eq!(
        service(model_door::WORKLOADS_SERVICE),
        service(model_door::SERVICE)
    );
    assert_eq!(
        model_door::WORKLOADS_HOST,
        format!(
            "{}.{}.svc",
            model_door::WORKLOADS_SERVICE,
            model_door::NAMESPACE
        )
    );
    let pod = &object(&all, "Deployment", model_door::DEPLOYMENT)["spec"]["template"]["spec"];
    let mounts = pod["containers"][0]["volumeMounts"].as_array().unwrap();
    let mount = mounts.iter().find(|m| m["name"] == "workloads").unwrap();
    assert_eq!(mount["mountPath"], model_door::WORKLOADS_DIR);

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/packs/models");
    let wrong = |edit: &dyn Fn(&mut Files)| -> Vec<String> {
        let (record, _) = Snapshot::from_dir(&dir).unwrap();
        let mut files = record.files.clone();
        called_by_a_task(&mut files);
        for (path, bytes) in &tree.files {
            files.insert(path.to_string(), bytes.clone());
        }
        edit(&mut files);
        let (record, errors) = Snapshot::from_files(files);
        assert!(errors.is_empty(), "{errors:#?}");
        check(&record, &packs(), &ArgoCd)
            .into_iter()
            .map(|m| m.path)
            .collect()
    };
    assert_eq!(wrong(&|_| {}), Vec::<String>::new());
    for (file, now, then) in [
        (
            "serving/model-door/door.yaml",
            "name: workloads\n  namespace",
            "name: tasks\n  namespace",
        ),
        (
            "serving/model-door/door.yaml",
            "servicedns.podcert.ate.dev/identity",
            "example.com/identity",
        ),
        (
            "models/door/door-routes.yaml",
            "actor/growth/triage--",
            "actor/growth/.*--",
        ),
        (
            "models/door/network-policy.yaml",
            "app: atenet-egress",
            "app: atenet-router",
        ),
    ] {
        let path = format!("platform/lab/{file}");
        let changed = wrong(&|files| {
            let text = String::from_utf8(files[&path].clone()).unwrap();
            assert!(text.contains(now), "{path}: {now}");
            files.insert(path.clone(), text.replacen(now, then, 1).into_bytes());
        });
        assert_eq!(changed, [path]);
    }
}

#[test]
fn kubernetes_accepts_the_door_s_objects() {
    use k8s_openapi::api::apps::v1::Deployment;
    use k8s_openapi::api::batch::v1::Job;
    use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Service, ServiceAccount};
    use k8s_openapi::api::networking::v1::NetworkPolicy;
    use k8s_openapi::api::policy::v1::PodDisruptionBudget;
    use k8s_openapi::api::rbac::v1::{Role, RoleBinding};

    /// The object as its type reads it and writes it again: a field that the
    /// type does not have is lost.
    fn again<T: serde::de::DeserializeOwned + serde::Serialize>(object: &Value) -> Value {
        serde_json::to_value(serde_json::from_value::<T>(object.clone()).unwrap()).unwrap()
    }
    /// Every field of `object` is in `read`. Kubernetes leaves out what is
    /// empty.
    fn within(object: &Value, read: &Value, at: &str) {
        match (object, read) {
            (Value::Object(fields), Value::Object(read)) => {
                for (key, value) in fields {
                    let empty = value.as_array().is_some_and(Vec::is_empty)
                        || value.as_object().is_some_and(serde_json::Map::is_empty);
                    match read.get(key) {
                        Some(read) => within(value, read, &format!("{at}.{key}")),
                        None => assert!(empty, "{at}.{key} is no field"),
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
    let (alone, called) = (rendered(|_| {}), rendered(called_by_a_task));
    let mut certificates = 0;
    for (file, object) in door(&alone).into_iter().chain(door(&called)) {
        let kind = object["kind"].as_str().unwrap();
        let read = match kind {
            "ConfigMap" => again::<ConfigMap>(&object),
            "Deployment" => again::<Deployment>(&object),
            "Job" => again::<Job>(&object),
            "Namespace" => again::<Namespace>(&object),
            "NetworkPolicy" => again::<NetworkPolicy>(&object),
            "PodDisruptionBudget" => again::<PodDisruptionBudget>(&object),
            "Role" => again::<Role>(&object),
            "RoleBinding" => again::<RoleBinding>(&object),
            "Service" => again::<Service>(&object),
            "ServiceAccount" => again::<ServiceAccount>(&object),
            "Certificate" | "Issuer" => {
                assert_eq!(object["apiVersion"], "cert-manager.io/v1");
                certificates += 1;
                continue;
            }
            _ => panic!("{file}: {kind}"),
        };
        within(&object, &read, &format!("{file} {kind}"));
        // Its namespace refuses a pod that the restricted level does not take.
        let pod = &object["spec"]["template"]["spec"];
        if pod.is_object() {
            assert_eq!(pod["securityContext"]["runAsNonRoot"], true);
            assert_eq!(
                pod["securityContext"]["seccompProfile"]["type"],
                "RuntimeDefault"
            );
            for containers in ["containers", "initContainers"] {
                for container in pod[containers].as_array().into_iter().flatten() {
                    let context = &container["securityContext"];
                    assert_eq!(context["allowPrivilegeEscalation"], false);
                    assert_eq!(context["capabilities"]["drop"], json!(["ALL"]));
                }
            }
        }
    }
    assert_eq!(certificates, 8);
}

/// The renderer, the pack and the certificate name the door alike.
#[test]
fn the_door_has_one_name() {
    use tenir_packs::render::{door, model_door};
    let tree = rendered(|_| {});
    let all = self::door(&tree);
    for (file, object) in &all {
        if object["kind"] != "Namespace" {
            assert_eq!(
                object["metadata"]["namespace"],
                model_door::NAMESPACE,
                "{file}"
            );
        }
    }
    assert_eq!(
        model_door::HOST,
        format!("{}.{}.svc", model_door::SERVICE, model_door::NAMESPACE)
    );
    assert_eq!(
        model_door::AUDIENCE,
        format!("https://{}", model_door::HOST)
    );
    assert!(
        object(&all, "Certificate", "door-serving")["spec"]["dnsNames"]
            .as_array()
            .unwrap()
            .contains(&json!(model_door::HOST))
    );
    assert_eq!(
        object(&all, "Service", model_door::SERVICE)["spec"]["ports"][0]["port"],
        443
    );
    let pod = &object(&all, "Deployment", model_door::DEPLOYMENT)["spec"]["template"]["spec"];
    assert_eq!(pod["serviceAccountName"], model_door::ACCOUNT);
    let mounts: BTreeMap<&str, &str> = pod["containers"][0]["volumeMounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["name"].as_str().unwrap(),
                m["mountPath"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(mounts["routes"], model_door::ROUTES_DIR);
    let volumes = pod["volumes"].as_array().unwrap();
    let routes = volumes.iter().find(|v| v["name"] == "routes").unwrap();
    assert_eq!(routes["configMap"]["name"], model_door::ROUTES_CONFIG_MAP);
    let kustomization = object(&all, "ConfigMap", "door-ca-source")["data"]["kustomization.yaml"]
        .as_str()
        .unwrap();
    assert!(kustomization.contains(&format!("- name: {}\n", model_door::CA_CONFIG_MAP)));

    // The keeper asks the pods for the version that the routes' ConfigMap has.
    let packs = packs();
    let pack = packs.get(model_door::PACK).unwrap();
    let held = pack
        .checks
        .iter()
        .find(|c| c.id.as_str() == "routes")
        .unwrap();
    assert_eq!(
        serde_json::to_value(&held.check).unwrap(),
        json!({ "routesHeld": {
            "namespace": model_door::NAMESPACE,
            "service": door::STATUS_SERVICE,
            "port": door::STATUS_PORT,
            "path": door::STATUS_ROUTES,
            "loaded": door::STATUS_LOADED,
            "clustersOnly": true,
            "configMap": model_door::ROUTES_CONFIG_MAP,
            "key": door::ROUTES_VERSION_KEY,
        } })
    );
    let version = object(&all, "ConfigMap", model_door::ROUTES_CONFIG_MAP)["data"]
        [door::ROUTES_VERSION_KEY]
        .as_str()
        .unwrap();
    assert_eq!(version.trim().len(), 64);
}

#[test]
fn a_change_of_the_issuer_rolls_the_door_and_one_of_a_model_does_not() {
    let digest = |tree: &Generated| {
        object(&door(tree), "Deployment", "door")["spec"]["template"]["metadata"]["annotations"]
            ["tenir.dev/config"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let routes = |tree: &Generated| {
        object(&door(tree), "ConfigMap", "door-routes")["data"]["routes-version"].clone()
    };
    let tree = rendered(|_| {});
    let elsewhere = rendered(|files| {
        platform(files, |text| {
            text.replace(
                "    reason: Models are served through the door.\n",
                "    reason: Models are served through the door.\n    parameters: { serviceAccountIssuer: \"https://issuer.example\" }\n",
            )
        });
    });
    assert_ne!(digest(&elsewhere), digest(&tree));
    assert_eq!(routes(&elsewhere), routes(&tree));
    let moved_issuer = door(&elsewhere);
    let relay = &object(&moved_issuer, "Deployment", "door")["spec"]["template"]["spec"]["initContainers"]
        [0]["args"];
    assert!(
        relay
            .as_array()
            .unwrap()
            .contains(&json!("https://issuer.example")),
        "{relay}"
    );
    let moved = rendered(|files| {
        platform(files, |text| {
            text.replace("weight: 20", "weight: 40")
                .replace("weight: 80", "weight: 60")
        });
    });
    assert_eq!(digest(&moved), digest(&tree));
    assert_ne!(routes(&moved), routes(&tree));
    assert_eq!(objects(&moved, "model-door"), objects(&tree, "model-door"));
}

/// The door is there before the first model, and nobody reaches it. Without
/// the pack, a model renders nothing of the door's.
#[test]
fn the_door_without_a_model_and_a_model_without_the_door() {
    let empty = rendered(|files| {
        platform(files, |text| {
            text.split_once("models:\n").unwrap().0.to_owned()
        });
    });
    let all = door(&empty);
    assert_eq!(
        object(&all, "NetworkPolicy", "door-callers")["spec"]["ingress"],
        json!([])
    );
    let routes = object(&all, "ConfigMap", "door-routes")["data"]["routes.yaml"]
        .as_str()
        .unwrap();
    assert!(routes.contains("The door knows no model at this address"));

    let none = rendered(|files| {
        platform(files, |text| {
            let (before, rest) = text.split_once("  - name: model-door\n").unwrap();
            let (_, models) = rest.split_once("models:\n").unwrap();
            format!("{before}models:\n{models}")
        });
    });
    assert!(door(&none).is_empty());
}

/// The images of the door: the pack's own, by their digests, and Tenir's.
#[test]
fn the_door_s_images_are_pinned() {
    let tree = rendered(|_| {});
    let packs = packs();
    let mut found = BTreeSet::new();
    for (_, object) in door(&tree) {
        for containers in ["containers", "initContainers"] {
            for container in object["spec"]["template"]["spec"][containers]
                .as_array()
                .into_iter()
                .flatten()
            {
                found.insert(container["image"].as_str().unwrap().to_owned());
            }
        }
    }
    let pinned: BTreeSet<String> = packs
        .get("model-door")
        .unwrap()
        .images
        .values()
        .map(ToString::to_string)
        .collect();
    let others: Vec<&String> = found.difference(&pinned).collect();
    assert_eq!(others.len(), 1, "{others:?}");
    assert!(others[0].starts_with("ghcr.io/tenir-dev/tenir:"));
    assert!(pinned.is_subset(&found));
    assert_eq!(
        packs.get("model-door").unwrap().images["kubectl"],
        packs.get("kserve").unwrap().images["kubectl"]
    );
}
