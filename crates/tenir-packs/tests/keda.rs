// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The pack `keda`: what of upstream's release it takes, what its two
//! programs may read and write, which namespaces they watch, and who reaches
//! them, with and without models.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, Generated, render};
use tenir_record::values::ImageRef;
use tenir_record::{Name, Snapshot};

const ROOT: &str = "platform/lab/serving/keda/";
/// Its operator, and what answers the API server for it.
const PROGRAMS: [&str; 2] = ["keda-operator", "keda-metrics-apiserver"];

/// The platform with the pack alone, or with a model of each of `teams`.
fn rendered(teams: &[&str]) -> Generated {
    let packs = Index::builtin().expect("the packs load");
    let version = |pack: &str| packs.get(pack).expect("the pack").pin.version();
    let mut platform = format!(
        "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: {}\ncomponents:\n",
        env!("CARGO_PKG_VERSION")
    );
    let packs_there: &[&str] = if teams.is_empty() {
        &["keda"]
    } else {
        &["cert-manager", "model-door", "keda"]
    };
    for pack in packs_there {
        platform.push_str(&format!(
            "  - {{ name: {pack}, pack: {pack}, version: {}, reason: Models need it. }}\n",
            version(pack)
        ));
    }
    if !teams.is_empty() {
        platform.push_str("models:\n");
    }
    for team in teams {
        platform.push_str(&format!(
            r#"  - team: {team}
    name: assistant
    servedName: {team}-assistant
    callers: ["pod:helpdesk/portal"]
    volumeSize: 192Gi
    classes:
      - {{ name: chat, slo: {{ ttft: 1s, tpot: 50ms, goodput: 99% }} }}
    versions:
      - id: 5e4673b0
        source: hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5
        gpu: {{ type: nvidia-h100-80gb, count: 1 }}
        maxModelLen: 131072
        router: blind
        replicas: 1
        weight: 100
        phase: serving
"#
        ));
    }
    let charter = include_str!("../../../fixtures/packs/models/charter/lab.yaml")
        .replace(
            "  draft: {",
            "  growth: { cpu: \"4\", memory: 8Gi, atOnce: 1, gpus: { nvidia-h100-80gb: 1 } }\n  draft: {",
        )
        .replace("support: [sam]", "support: [sam], growth: [kim]");
    let (record, errors) = Snapshot::from_files(BTreeMap::from([
        (
            "platform/lab/platform.yaml".to_owned(),
            platform.into_bytes(),
        ),
        ("charter/lab.yaml".to_owned(), charter.into_bytes()),
    ]));
    let lab = Name::new("lab").unwrap();
    assert!(record.platforms.contains_key(&lab), "{errors:#?}");
    render(&record, &lab, &packs, &ArgoCd).unwrap_or_else(|e| panic!("{e:#?}"))
}

fn objects(tree: &Generated) -> Vec<Value> {
    tree.files
        .iter()
        .filter(|(path, _)| path.to_string().starts_with(ROOT))
        .flat_map(|(_, bytes)| {
            serde_saphyr::from_multiple::<Value>(std::str::from_utf8(bytes).unwrap()).unwrap()
        })
        .collect()
}

fn object(tree: &Generated, kind: &str, name: &str) -> Value {
    objects(tree)
        .into_iter()
        .find(|o| o["kind"] == kind && o["metadata"]["name"] == name)
        .unwrap_or_else(|| panic!("no {kind} {name}"))
}

fn container(tree: &Generated, program: &str) -> Value {
    let deployment = object(tree, "Deployment", program);
    let containers = deployment["spec"]["template"]["spec"]["containers"]
        .as_array()
        .unwrap();
    assert_eq!(containers.len(), 1, "{program}");
    containers[0].clone()
}

fn setting(container: &Value, name: &str) -> String {
    let found: Vec<&str> = container["env"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["name"] == name)
        .map(|e| e["value"].as_str().unwrap())
        .collect();
    let [value] = found.as_slice() else {
        panic!("{name} is set once: {found:?}");
    };
    (*value).to_owned()
}

/// Its operator and its metrics server, one copy each, and nothing that would
/// stand in the way of someone else's objects.
#[test]
fn it_brings_two_programs_and_no_webhook() {
    let tree = rendered(&[]);
    let programs: BTreeSet<String> = objects(&tree)
        .iter()
        .filter(|o| o["spec"]["template"].is_object())
        .map(|o| {
            assert_eq!(o["kind"], "Deployment");
            assert_eq!(o["spec"]["replicas"], 1);
            o["metadata"]["name"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(programs, PROGRAMS.map(str::to_owned).into());
    for object in objects(&tree) {
        let kind = object["kind"].as_str().unwrap();
        assert!(!kind.ends_with("WebhookConfiguration"), "{object:#}");
        // The models' own objects are not the pack's.
        assert_ne!(kind, "ScaledObject");
    }
    let args = container(&tree, "keda-operator")["args"].clone();
    assert!(
        args.as_array()
            .unwrap()
            .contains(&json!("--enable-webhook-patching=false")),
        "{args}"
    );
}

#[test]
fn its_pods_are_restricted_and_their_images_pinned() {
    let tree = rendered(&[]);
    assert_eq!(
        object(&tree, "Namespace", "keda")["metadata"]["labels"]["pod-security.kubernetes.io/enforce"],
        "restricted"
    );
    let packs = Index::builtin().unwrap();
    let version = packs.get("keda").unwrap().pin.version();
    let mut asked = 0;
    for program in PROGRAMS {
        let deployment = object(&tree, "Deployment", program);
        assert_eq!(
            deployment["spec"]["template"]["spec"]["securityContext"]["runAsNonRoot"],
            true
        );
        let container = container(&tree, program);
        assert_eq!(
            container["securityContext"],
            json!({
                "allowPrivilegeEscalation": false,
                "capabilities": { "drop": ["ALL"] },
                "readOnlyRootFilesystem": true,
                "runAsNonRoot": true,
                "seccompProfile": { "type": "RuntimeDefault" },
            }),
            "{program}"
        );
        let image = ImageRef::parse(container["image"].as_str().unwrap()).unwrap();
        assert!(image.digest().is_some(), "{image}");
        assert_eq!(
            image.tag().map(|tag| format!("v{tag}")).as_deref(),
            Some(version)
        );
        // Each asks for the same, which `room` sums.
        assert_eq!(
            container["resources"]["requests"],
            json!({ "cpu": "100m", "memory": "100Mi" })
        );
        asked += 1;
    }
    let requires = serde_json::to_value(&packs.get("keda").unwrap().requires).unwrap();
    let room = requires
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "room")
        .unwrap();
    assert_eq!(room["check"]["room"]["cpu"], format!("{}m", 100 * asked));
    assert_eq!(
        room["check"]["room"]["memory"],
        format!("{}Mi", 100 * asked)
    );
}

/// Both watch the namespaces that hold models, each once, and their own while
/// there is none: an empty value would be the whole cluster.
#[test]
fn it_watches_the_models_namespaces_and_never_the_cluster() {
    for (teams, watched) in [
        (&[][..], "keda"),
        (&["support"], "tenir-models-support"),
        (
            &["support", "growth"],
            "tenir-models-growth,tenir-models-support",
        ),
    ] {
        let tree = rendered(teams);
        for program in PROGRAMS {
            let container = container(&tree, program);
            assert_eq!(setting(&container, "WATCH_NAMESPACE"), watched, "{program}");
            assert_eq!(setting(&container, "KEDA_RESTRICT_SECRET_ACCESS"), "true");
        }
    }
}

/// Whether `rules` allow `verb` on `resource` of `group`, for any name.
fn allows(rules: &Value, group: &str, resource: &str, verb: &str) -> bool {
    let has = |list: &Value, wanted: &str| {
        list.as_array()
            .is_some_and(|l| l.iter().any(|v| v == wanted || v == "*"))
    };
    rules.as_array().unwrap().iter().any(|rule| {
        rule.get("resourceNames").is_none()
            && has(&rule["apiGroups"], group)
            && has(&rule["resources"], resource)
            && has(&rule["verbs"], verb)
    })
}

/// Across the cluster its account reads three kinds that hold no secret and
/// writes one object. What it does for a model is a role to be bound in a
/// namespace, and no role lets it read a Secret elsewhere than in its own.
#[test]
fn its_account_does_nothing_outside_the_models_namespaces() {
    let tree = rendered(&["support"]);
    let account =
        json!([{ "kind": "ServiceAccount", "name": "keda-operator", "namespace": "keda" }]);
    let bound: Vec<(String, String, String)> = objects(&tree)
        .iter()
        .filter(|o| o["subjects"] == account)
        .map(|o| {
            let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
            (
                text(&o["kind"]),
                text(&o["metadata"]["namespace"]),
                text(&o["roleRef"]["name"]),
            )
        })
        .collect();
    let expected = [
        ("ClusterRoleBinding", "", "keda-operator"),
        // Only to ask the API server who calls.
        ("ClusterRoleBinding", "", "system:auth-delegator"),
        ("RoleBinding", "keda", "keda-operator"),
        ("RoleBinding", "keda", "tenir-keda-models"),
        (
            "RoleBinding",
            "kube-system",
            "extension-apiserver-authentication-reader",
        ),
    ];
    assert_eq!(
        bound.into_iter().collect::<BTreeSet<_>>(),
        expected
            .map(|(a, b, c)| (a.to_owned(), b.to_owned(), c.to_owned()))
            .into()
    );

    let wide = object(&tree, "ClusterRole", "keda-operator")["rules"].clone();
    assert_eq!(
        wide,
        json!([
            {
                "apiGroups": ["eventing.keda.sh"],
                "resources": ["clustercloudeventsources"],
                "verbs": ["get", "list", "watch"],
            },
            {
                "apiGroups": ["keda.sh"],
                "resources": ["clustertriggerauthentications"],
                "verbs": ["get", "list", "watch"],
            },
            {
                "apiGroups": ["apiregistration.k8s.io"],
                "resources": ["apiservices"],
                "verbs": ["list", "watch"],
            },
            {
                "apiGroups": ["apiregistration.k8s.io"],
                "resources": ["apiservices"],
                "resourceNames": ["v1beta1.external.metrics.k8s.io"],
                "verbs": ["get", "patch", "update"],
            },
        ])
    );

    let models = object(&tree, "ClusterRole", "tenir-keda-models")["rules"].clone();
    for (group, resource, verb) in [
        ("keda.sh", "scaledobjects", "watch"),
        ("keda.sh", "scaledobjects", "update"),
        ("keda.sh", "scaledobjects/status", "patch"),
        ("keda.sh", "scaledjobs", "list"),
        ("keda.sh", "triggerauthentications", "list"),
        ("eventing.keda.sh", "cloudeventsources", "list"),
        ("apps", "deployments/scale", "update"),
        ("autoscaling", "horizontalpodautoscalers", "create"),
    ] {
        assert!(allows(&models, group, resource, verb), "{verb} {resource}");
    }
    for (group, resource, verb) in [
        ("", "secrets", "get"),
        ("", "secrets", "list"),
        ("", "pods", "create"),
        ("apps", "deployments/scale", "patch"),
        ("apps", "deployments", "update"),
        ("apps", "deployments", "create"),
        ("batch", "jobs", "create"),
        ("rbac.authorization.k8s.io", "rolebindings", "create"),
    ] {
        assert!(!allows(&models, group, resource, verb), "{verb} {resource}");
    }
}

/// The API's service, and the operator only from what answers for it.
#[test]
fn the_api_server_reaches_the_one_and_that_one_the_other() {
    let tree = rendered(&[]);
    let api = object(&tree, "APIService", "v1beta1.external.metrics.k8s.io");
    assert_eq!(
        api["spec"]["service"],
        json!({ "name": "keda-metrics-apiserver", "namespace": "keda" })
    );
    // One port, wherever it is said, that a cloud's control plane may call.
    let service = object(&tree, "Service", "keda-metrics-apiserver");
    assert_eq!(service["spec"]["ports"][0]["port"], 443);
    assert_eq!(service["spec"]["ports"][0]["targetPort"], 10250);
    let server = container(&tree, "keda-metrics-apiserver");
    assert_eq!(server["ports"][0]["containerPort"], 10250);
    for probe in ["livenessProbe", "readinessProbe"] {
        assert_eq!(server[probe]["httpGet"]["port"], 10250, "{probe}");
    }
    assert!(!server.to_string().contains("6443"), "{server:#}");
    let args = server["args"].clone();
    assert!(
        args.as_array()
            .unwrap()
            .contains(&json!("--secure-port=10250")),
        "{args}"
    );
    assert!(
        args.as_array().unwrap().contains(&json!(
            "--metrics-service-address=keda-operator.keda.svc:9666"
        )),
        "{args}"
    );
    let policies: Vec<Value> = objects(&tree)
        .into_iter()
        .filter(|o| o["kind"] == "NetworkPolicy")
        .collect();
    assert_eq!(policies.len(), PROGRAMS.len());
    for program in PROGRAMS {
        let policy = object(&tree, "NetworkPolicy", program);
        assert_eq!(
            policy["spec"]["podSelector"],
            json!({ "matchLabels": { "app": program } })
        );
        assert_eq!(policy["spec"]["policyTypes"], json!(["Ingress"]));
        let expected = if program == "keda-operator" {
            json!([{
                "from": [{ "podSelector": { "matchLabels": { "app": "keda-metrics-apiserver" } } }],
                "ports": [{ "protocol": "TCP", "port": 9666 }],
            }])
        } else {
            json!([{ "ports": [{ "protocol": "TCP", "port": 10250 }] }])
        };
        assert_eq!(policy["spec"]["ingress"], expected, "{program}");
    }
}

/// The API server refuses an object whose own copy in an annotation is larger
/// than this, unless it merges the object itself.
#[test]
fn a_kind_too_large_for_an_annotation_is_merged_by_the_api_server() {
    const MOST: usize = 262_144;
    let mut large = 0;
    for object in objects(&rendered(&[])) {
        let size = serde_json::to_string(&object).unwrap().len();
        let options = object["metadata"]["annotations"]["argocd.argoproj.io/sync-options"]
            .as_str()
            .unwrap_or_default();
        let merged = options
            .split(',')
            .any(|o| o.trim() == "ServerSideApply=true");
        assert_eq!(
            size > MOST,
            merged,
            "{}: {size}",
            object["metadata"]["name"]
        );
        large += usize::from(merged);
    }
    assert_eq!(large, 1);
}

/// The files that upstream's manifest was cut into hold it whole, but for its
/// Namespace and the two roles that would give KEDA's kinds to everyone who may
/// edit or view a namespace: the kinds, and what the second step applies.
#[test]
fn what_it_takes_of_upstream_is_the_whole_release_without_webhooks() {
    let packs = Index::builtin().unwrap();
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for file in ["kinds", "scaledjobs", "keda"] {
        let text = packs.file("keda", &format!("upstream/{file}.yaml"));
        let objects: Vec<Value> = serde_saphyr::from_multiple(text.expect("the file")).unwrap();
        for object in objects {
            let kind = object["kind"].as_str().unwrap().to_owned();
            let labels = object["metadata"]["labels"].as_object();
            assert!(
                labels.is_none_or(|l| l.keys().all(|k| !k.contains("aggregate-to"))),
                "{object:#}"
            );
            *kinds.entry(kind).or_default() += 1;
        }
    }
    let expected = [
        ("APIService", 1),
        ("ClusterRole", 2),
        ("ClusterRoleBinding", 3),
        ("CustomResourceDefinition", 6),
        ("Deployment", 2),
        ("Role", 1),
        ("RoleBinding", 2),
        ("Service", 2),
        ("ServiceAccount", 1),
    ];
    assert_eq!(kinds, expected.map(|(kind, n)| (kind.to_owned(), n)).into());
}
