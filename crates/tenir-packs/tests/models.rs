// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The packs that only models need, rendered: cert-manager and KServe.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, Generated, render};
use tenir_record::values::ImageRef;
use tenir_record::{Name, Snapshot};

const WAVE: &str = "argocd.argoproj.io/sync-wave";
const OPTIONS: &str = "argocd.argoproj.io/sync-options";
/// What a client-side apply can keep in an annotation.
const ANNOTATIONS: usize = 262_144;
/// What etcd takes in one request by default.
const REQUEST: usize = 1_572_864;

fn packs() -> Index {
    Index::builtin().expect("the packs in packs/ load")
}

/// The platform with both packs, its platform file and charter as `edit`
/// leaves them.
fn rendered(edit: impl Fn(&mut BTreeMap<String, Vec<u8>>)) -> Generated {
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

fn platform(files: &mut BTreeMap<String, Vec<u8>>, edit: impl Fn(&str) -> String) {
    let file = files
        .get_mut("platform/lab/platform.yaml")
        .expect("a platform");
    *file = edit(std::str::from_utf8(file).unwrap()).into_bytes();
}

/// Every object of a component, with its file.
fn objects(tree: &Generated, component: &str) -> Vec<(String, Value)> {
    let root = format!("platform/lab/system/{component}/");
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

/// The images of both packs' objects, but the text of the kinds' schemas.
fn all_images(tree: &Generated) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for component in ["cert-manager", "kserve"] {
        for (_, object) in objects(tree, component) {
            if object["kind"] != "CustomResourceDefinition" {
                images(&object, &mut found);
            }
        }
    }
    found
}

#[test]
fn every_image_is_pinned_wherever_it_is_named() {
    let tree = rendered(|_| {});
    let packs = packs();
    let pinned: BTreeSet<String> = ["cert-manager", "kserve"]
        .iter()
        .flat_map(|pack| packs.get(pack).unwrap().images.values())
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
        let charter = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/records/charters/valid/lab.yaml"),
        )
        .unwrap()
        .replace("  registry: ghcr.io/acme/agents\n", "");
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
        .flat_map(|pack| packs.get(pack).unwrap().images.values())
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
                format!("{text}    parameters: {{ crdsInCluster: \"{names}\" }}\n")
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
