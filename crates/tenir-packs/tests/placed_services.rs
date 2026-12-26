// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a placed service is in the cluster, rendered from
//! `fixtures/packs/services`: its objects at each point of its life, who may
//! call it and what it reaches, as the policies say it, and what Argo CD may
//! apply of it. Nothing here has run on a cluster.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::autoscaling::v2::HorizontalPodAutoscaler;
use k8s_openapi::api::batch::v1::CronJob;
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, ResourceQuota, Service, ServiceAccount};
use k8s_openapi::api::networking::v1::NetworkPolicy;
use k8s_openapi::api::policy::v1::PodDisruptionBudget;
use serde_json::{Value, json};
use tenir_packs::Index;
use tenir_packs::render::service::{candidate_name, checks, services_namespace, version_name};
use tenir_packs::render::{ArgoCd, Generated, RenderError, render, render_with};
use tenir_record::agent::Caller;
use tenir_record::platform::Parameter;
use tenir_record::service::{
    NAME_MAX, PlacedService, Scaling, ServicePhase, ServiceVersion, TEAM_NAME_MAX,
};
use tenir_record::values::{AnswerTime, Duration, ImageRef, Quantity, WorkloadRef};
use tenir_record::{Charter, Name, Platform, Snapshot};

const SHOP: &str = "tenir-services-shop";
const NEXT_IMAGE: &str = "ghcr.io/acme/shop/checkout@sha256:7be17be17be17be17be17be17be17be17be17be17be17be17be17be17be17be1";

fn lab() -> Name {
    Name::new("lab").unwrap()
}

fn record(edit: impl Fn(&mut Platform, &mut Charter)) -> Snapshot {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/packs/services");
    let (mut record, errors) = Snapshot::from_dir(&root).expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    let platform = record.platforms.get_mut(&lab()).unwrap();
    let charter = record.charters.get_mut(&lab()).unwrap();
    edit(platform, charter);
    // As Tenir writes it, and so that the record would take what is rendered.
    for version in platform.services.iter_mut().flat_map(|s| &mut s.versions) {
        version.id = version.computed_id();
    }
    let text = serde_saphyr::to_string(&*platform).unwrap();
    tenir_record::from_yaml::<Platform>(&text).unwrap_or_else(|e| panic!("{e:#?}\n{text}"));
    record
}

fn attempt(edit: impl Fn(&mut Platform, &mut Charter)) -> Result<Generated, Vec<RenderError>> {
    let packs = Index::builtin().expect("the packs in packs/ load");
    render(&record(edit), &lab(), &packs, &ArgoCd)
}

fn rendered(edit: impl Fn(&mut Platform, &mut Charter)) -> Generated {
    attempt(edit).unwrap_or_else(|e| panic!("{e:#?}"))
}

/// What is there of the services alone, with the notes on how to rebuild them.
fn of_services(tree: &Generated) -> BTreeMap<String, String> {
    tree.files
        .iter()
        .map(|(path, bytes)| (path.to_string(), String::from_utf8(bytes.clone()).unwrap()))
        .filter_map(|(path, text)| {
            if path.ends_with("/REBUILD.md") {
                let start = text.find("\n## Services")?;
                return Some((path, text[start..].to_owned()));
            }
            (path.contains("/services/") || path.contains("/system/tenir-services-"))
                .then_some((path, text))
        })
        .collect()
}

fn text(files: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    for (path, text) in files {
        let _ = write!(out, "=== {path}\n{text}");
    }
    out
}

/// What one state has that another has not, as somebody reads it in a pull
/// request: each file that is new or differs, whole, and the files that go.
fn what_changes(before: &Generated, after: &Generated) -> String {
    let (before, mut after) = (of_services(before), of_services(after));
    let gone: Vec<String> = before
        .keys()
        .filter(|path| !after.contains_key(*path))
        .map(|path| format!("=== {path} goes\n"))
        .collect();
    after.retain(|path, text| before.get(path) != Some(text));
    text(&after) + &gone.concat()
}

/// Every object but upstream's own of Argo CD.
fn objects(tree: &Generated) -> Vec<Value> {
    tree.files
        .iter()
        .map(|(path, bytes)| (path.to_string(), bytes))
        .filter(|(path, _)| path.ends_with(".yaml") && !path.ends_with("/argo-cd/install.yaml"))
        .flat_map(|(_, bytes)| {
            serde_saphyr::from_multiple::<Value>(std::str::from_utf8(bytes).unwrap()).unwrap()
        })
        .filter(|o| !o.is_null())
        .collect()
}

fn find(tree: &Generated, kind: &str, name: &str) -> Option<Value> {
    objects(tree)
        .into_iter()
        .find(|o| o["kind"] == kind && o["metadata"]["name"] == name)
}

fn object(tree: &Generated, kind: &str, name: &str) -> Value {
    find(tree, kind, name).unwrap_or_else(|| panic!("no {kind} {name}"))
}

fn checkout(platform: &mut Platform) -> &mut PlacedService {
    &mut platform.services[0]
}

/// Another version of the service beside the one that serves, on its way in,
/// with an answer that it promises sooner.
fn next(platform: &mut Platform, phase: ServicePhase) {
    let service = checkout(platform);
    let mut next = service.versions[0].clone();
    next.image = ImageRef::parse(NEXT_IMAGE).unwrap();
    next.promise.answer_within = AnswerTime::parse("200ms").unwrap();
    next.phase = phase;
    (next.at_least, next.at_most) = (2, 3);
    service.versions[0].at_most = 3;
    service.versions.push(next);
}

/// Another service, `workload`, called by `callers`, that names no host and has
/// no credential.
fn another(platform: &mut Platform, workload: &str, callers: &[&str]) {
    let mut service = platform.services[0].clone();
    service.workload = WorkloadRef::parse(workload).unwrap();
    service.callers = callers.iter().map(|c| Caller::parse(c).unwrap()).collect();
    service.at_once = 2;
    service.versions.truncate(1);
    service.versions[0].phase = ServicePhase::Serving;
    let version = &mut service.versions[0];
    version.image = ImageRef::parse(&format!(
        "ghcr.io/acme/{workload}@sha256:{}",
        "c4".repeat(32)
    ))
    .unwrap();
    version.credentials.clear();
    version.hosts.clear();
    version.at_most = 2;
    platform.services.push(service);
}

#[test]
fn a_first_version_that_is_being_proven() {
    let tree = rendered(|p, _| checkout(p).versions[0].phase = ServicePhase::Proving);
    insta::assert_snapshot!(text(&of_services(&tree)));
}

#[test]
fn a_service_that_serves() {
    insta::assert_snapshot!(text(&of_services(&rendered(|_, _| {}))));
}

/// The change from one state to the next, for each step of a new version's
/// life: placed beside, raised, switched to, and the end of the one before; and
/// after a return, the version that failed, until it goes.
#[test]
fn a_second_version_at_each_phase() {
    let serving = rendered(|_, _| {});
    let proving = rendered(|p, _| next(p, ServicePhase::Proving));
    let raised = rendered(|p, _| {
        next(p, ServicePhase::Raised);
        checkout(p).versions[1].at_least = 3;
    });
    let switched = |p: &mut Platform| {
        next(p, ServicePhase::Serving);
        let service = checkout(p);
        service.versions[0].phase = ServicePhase::Held;
        service.versions[1].at_least = 3;
    };
    let held = rendered(|p, _| switched(p));
    let ended = rendered(|p, _| {
        switched(p);
        checkout(p).versions.remove(0);
        (
            checkout(p).versions[0].at_least,
            checkout(p).versions[0].at_most,
        ) = (2, 6);
    });
    let back = rendered(|p, _| {
        switched(p);
        checkout(p).versions[0].phase = ServicePhase::Serving;
        checkout(p).versions[1].phase = ServicePhase::Leaving;
    });
    let mut out = String::new();
    for (step, before, after) in [
        ("placed beside the one that serves", &serving, &proving),
        ("proven, and raised", &proving, &raised),
        ("switched to; the one before is held", &raised, &held),
        ("the watch is over; the one before ends", &held, &ended),
        ("or: gone back from", &held, &back),
    ] {
        let _ = write!(out, "##### {step}\n{}", what_changes(before, after));
    }
    insta::assert_snapshot!(out);
}

#[test]
fn a_service_in_its_other_forms() {
    let serving = rendered(|_, _| {});
    let draft = rendered(|p, _| {
        let promise = &mut checkout(p).versions[0].promise;
        promise.scenarios.clear();
        promise.pass = None;
    });
    let fixed = rendered(|p, _| checkout(p).scaling = Some(Scaling::Fixed));
    let no_host = rendered(|p, _| {
        let version = &mut checkout(p).versions[0];
        version.hosts.clear();
        version.credentials.clear();
    });
    let placed_by_hand = rendered(|p, _| {
        let version = &mut checkout(p).versions[0];
        version.architectures = vec!["amd64".into(), "arm64".into()];
        version.restart = Some(2);
    });
    let mut out = String::new();
    for (form, tree) in [
        ("a draft, which has no scenarios", &draft),
        ("a count that nothing scales", &fixed),
        ("no host, and so no credential", &no_host),
        (
            "an image for two architectures, restarted twice",
            &placed_by_hand,
        ),
    ] {
        let _ = write!(out, "##### {form}\n{}", what_changes(&serving, tree));
    }
    insta::assert_snapshot!(out);
}

#[test]
fn two_teams_of_which_one_calls_the_other() {
    let tree = rendered(|p, _| another(p, "billing/ledger", &["shop/checkout"]));
    let alone = rendered(|_, _| {});
    insta::assert_snapshot!(what_changes(&alone, &tree));
}

/// Every object as its type reads it, which loses no field of it, and in a
/// namespace and of a kind that Argo CD's project admits.
#[test]
fn argo_cd_may_apply_what_is_rendered_and_nothing_more() {
    fn same<T: serde::de::DeserializeOwned + serde::Serialize>(object: &Value) {
        let read: T = serde_json::from_value(object.clone()).unwrap();
        assert_eq!(&serde_json::to_value(&read).unwrap(), object);
    }
    let tree = rendered(|p, _| {
        next(p, ServicePhase::Proving);
        another(p, "billing/ledger", &["shop/checkout"]);
    });
    let project = object(&tree, "AppProject", "tenir-services");
    let admitted: BTreeSet<(String, String)> = project["spec"]["namespaceResourceWhitelist"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| {
            (
                k["group"].as_str().unwrap().into(),
                k["kind"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert_eq!(project["spec"]["clusterResourceWhitelist"], json!([]));
    assert_eq!(
        project["spec"]["destinations"],
        json!([{ "server": "https://kubernetes.default.svc", "namespace": "tenir-services-*" }])
    );
    let mut written = BTreeSet::new();
    for (path, bytes) in &tree.files {
        let path = path.to_string();
        let ours = path.starts_with("platform/lab/services/");
        if !ours && !path.contains("/system/tenir-services-") {
            continue;
        }
        let text = std::str::from_utf8(bytes).unwrap();
        for object in serde_saphyr::from_multiple::<Value>(text).unwrap() {
            let kind = object["kind"].as_str().unwrap();
            match kind {
                "ConfigMap" => same::<ConfigMap>(&object),
                "CronJob" => same::<CronJob>(&object),
                "Deployment" => same::<Deployment>(&object),
                "HorizontalPodAutoscaler" => same::<HorizontalPodAutoscaler>(&object),
                "Namespace" => same::<Namespace>(&object),
                "NetworkPolicy" => same::<NetworkPolicy>(&object),
                "PodDisruptionBudget" => same::<PodDisruptionBudget>(&object),
                "ResourceQuota" => same::<ResourceQuota>(&object),
                "Service" => same::<Service>(&object),
                "ServiceAccount" => same::<ServiceAccount>(&object),
                _ => assert!(!ours, "{kind}"),
            }
            if ours {
                let group = object["apiVersion"].as_str().unwrap();
                let group = group.rsplit_once('/').map_or("", |(group, _)| group);
                written.insert((group.to_owned(), kind.to_owned()));
                let namespace = object["metadata"]["namespace"].as_str().unwrap();
                assert!(["tenir-services-shop", "tenir-services-billing"].contains(&namespace));
                // One wave, so that no service waits for another to be healthy.
                assert_eq!(
                    object["metadata"]["annotations"]["argocd.argoproj.io/sync-wave"],
                    "0"
                );
            }
        }
    }
    assert_eq!(admitted, written);
}

/// Without a charter that allows services, and without one that is placed,
/// Argo CD has nothing for them. It keeps the two while either is so.
#[test]
fn argo_cd_has_the_application_while_the_charter_allows_services_or_one_is_placed() {
    let has = |tree: &Generated| {
        let pin = object(tree, "Role", "tenir-keeper-pin");
        let pinned = pin["rules"][0]["resourceNames"]
            .as_array()
            .unwrap()
            .contains(&json!("tenir-services"));
        let there = [
            find(tree, "AppProject", "tenir-services").is_some(),
            find(tree, "Application", "tenir-services").is_some(),
            pinned,
        ];
        assert!(there.iter().all(|t| *t == there[0]), "{there:?}");
        there[0]
    };
    let without = |p: &mut Platform| p.components[0].parameters.remove("services");
    assert!(has(&rendered(|_, _| {})));
    assert!(has(&rendered(|p, _| {
        without(p);
    })));
    assert!(has(&rendered(|p, _| p.services.clear())));
    assert!(!has(&rendered(|p, _| {
        without(p);
        p.services.clear();
    })));
    assert!(!has(&rendered(|p, _| {
        p.components[0]
            .parameters
            .insert("services".into(), Parameter::Flag(false));
        p.services.clear();
    })));

    // With no task and no agent there is no apps/, and Argo CD cannot compare
    // an application whose path is missing.
    let apps = object(&rendered(|_, _| {}), "Application", "tenir-apps");
    assert_eq!(apps["spec"]["source"]["path"], "platform/lab");
    assert_eq!(apps["spec"]["source"]["directory"]["include"], "apps/**");
    let services = object(&rendered(|_, _| {}), "Application", "tenir-services");
    insta::assert_snapshot!(serde_saphyr::to_string(&services["spec"]).unwrap());
}

/// A pod: its namespace and its labels.
type Pod<'a> = (&'a str, Value);

fn selected(selector: &Value, labels: &Value) -> bool {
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
                other => panic!("{other}"),
            }
        })
}

/// Whether a peer of a policy in `namespace` is the pod.
fn is_peer(peer: &Value, namespace: &str, pod: &Pod<'_>) -> bool {
    let of_namespace = match peer.get("namespaceSelector") {
        Some(selector) => selected(selector, &json!({ "kubernetes.io/metadata.name": pod.0 })),
        None => peer.get("podSelector").is_some() && namespace == pod.0,
    };
    let selector = peer.get("podSelector");
    of_namespace && selector.is_none_or(|selector| selected(selector, &pod.1))
}

/// Whether the policies let `one` send to `other` at `port`, as Kubernetes
/// reads them: a pod that a policy selects for a direction gets only what one
/// of them opens there.
fn lets(tree: &Generated, one: &Pod<'_>, other: &Pod<'_>, port: u16) -> bool {
    let policies: Vec<Value> = objects(tree)
        .into_iter()
        .filter(|o| o["kind"] == "NetworkPolicy")
        .collect();
    let way = |pod: &Pod<'_>, peer: &Pod<'_>, direction: &str, rules: &str, peers: &str| {
        let own: Vec<&Value> = policies
            .iter()
            .filter(|p| p["metadata"]["namespace"] == pod.0)
            .filter(|p| selected(&p["spec"]["podSelector"], &pod.1))
            .filter(|p| {
                p["spec"]["policyTypes"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(direction))
            })
            .collect();
        own.is_empty()
            || own.iter().any(|policy| {
                let rules = policy["spec"][rules].as_array();
                rules.into_iter().flatten().any(|rule| {
                    let to = rule[peers].as_array().unwrap();
                    let ports = rule["ports"].as_array();
                    to.iter().any(|p| is_peer(p, pod.0, peer))
                        && ports.is_none_or(|all| all.iter().any(|p| p["port"] == port))
                })
            })
    };
    way(one, other, "Egress", "egress", "to") && way(other, one, "Ingress", "ingress", "from")
}

/// The labels of a pod that the template of an object makes.
fn made_by(object: &Value) -> Value {
    let template = match object["kind"].as_str().unwrap() {
        "CronJob" => &object["spec"]["jobTemplate"]["spec"]["template"],
        _ => &object["spec"]["template"],
    };
    template["metadata"]["labels"].clone()
}

fn two_versions(phase: ServicePhase) -> (Generated, Pod<'static>, Pod<'static>) {
    let edit = |p: &mut Platform, _: &mut Charter| {
        next(p, phase);
        another(p, "shop/cart", &["namespace:web"]);
        another(p, "shop/search", &["namespace:web"]);
        another(p, "billing/ledger", &["shop/checkout"]);
    };
    let placed = record(edit);
    let service = &placed.platforms[&lab()].services[0];
    let tree = rendered(edit);
    let pod = |version: &ServiceVersion| {
        let deployment = object(&tree, "Deployment", &version_name(service, version));
        (SHOP, made_by(&deployment))
    };
    let (live, beside) = (pod(&service.versions[0]), pod(&service.versions[1]));
    (tree, live, beside)
}

/// Who gets an answer of a copy: a listed service, every pod of a listed
/// namespace, and the service's own checks. A version that is being proven
/// answers the checks alone. No other pod does, whatever label it wears.
#[test]
fn only_a_listed_caller_reaches_a_copy() {
    for phase in [ServicePhase::Proving, ServicePhase::Raised] {
        let (tree, live, beside) = two_versions(phase);
        let of = |service: &str| {
            let labels = json!({ "tenir.dev/service": service });
            (SHOP, labels)
        };
        let check = (SHOP, made_by(&object(&tree, "CronJob", "checkout-check")));
        let anything = ("web", json!({}));
        for caller in [&of("cart"), &anything] {
            assert!(lets(&tree, caller, &live, 8080), "{caller:?}");
            let open = phase != ServicePhase::Proving;
            assert_eq!(lets(&tree, caller, &beside, 8080), open, "{caller:?}");
        }
        assert!(lets(&tree, &check, &live, 8080) && lets(&tree, &check, &beside, 8080));
        let others = [
            of("search"),
            of("checkout"),
            (SHOP, json!({})),
            ("other", json!({ "tenir.dev/service": "cart" })),
            (
                "tenir-services-billing",
                json!({ "tenir.dev/service": "cart" }),
            ),
            (SHOP, made_by(&object(&tree, "CronJob", "search-check"))),
            ("other", check.1.clone()),
        ];
        for other in others {
            assert!(!lets(&tree, &other, &live, 8080), "{other:?}");
            assert!(!lets(&tree, &other, &beside, 8080), "{other:?}");
        }
        for caller in [&of("cart"), &anything, &check] {
            assert!(!lets(&tree, caller, &live, 22), "{caller:?}");
        }
    }
}

/// What a copy reaches: the services that list it, DNS, and public addresses
/// where its file names a host.
#[test]
fn a_copy_reaches_what_lists_it_and_no_other_pod() {
    let (tree, live, _) = two_versions(ServicePhase::Proving);
    let ledger = (
        "tenir-services-billing",
        json!({ "tenir.dev/service": "ledger" }),
    );
    assert!(lets(&tree, &live, &ledger, 8080));
    // A call goes one way.
    assert!(!lets(&tree, &ledger, &live, 8080));
    for other in [
        (SHOP, json!({ "tenir.dev/service": "search" })),
        (
            "tenir-system",
            json!({ "app.kubernetes.io/name": "tenir-keeper" }),
        ),
        ("web", json!({})),
        ("kube-system", json!({ "k8s-app": "metrics-server" })),
    ] {
        assert!(!lets(&tree, &live, &other, 443), "{other:?}");
        assert!(!lets(&tree, &live, &other, 8080), "{other:?}");
    }
    let open = |name: &str| {
        let policy = object(&tree, "NetworkPolicy", &format!("{name}.reach"));
        policy.to_string().contains("0.0.0.0/0")
    };
    assert!(open("checkout") && !open("cart") && !open("search"));
    // The checks reach the services and nothing else.
    let check = object(&tree, "NetworkPolicy", "tenir.checks");
    assert!(!check.to_string().contains("0.0.0.0/0"));
}

/// Whether the policies let the pod send to `address`, which is no pod's.
fn lets_out(tree: &Generated, pod: &Pod<'_>, address: &str, port: u16) -> bool {
    let number = |ip: &str| u32::from(ip.parse::<std::net::Ipv4Addr>().unwrap());
    let holds = |cidr: &str| {
        let (net, bits) = cidr.split_once('/').unwrap();
        let mask = u32::MAX.checked_shl(32 - bits.parse::<u32>().unwrap());
        (number(net) ^ number(address)) & mask.unwrap_or(0) == 0
    };
    let policies = objects(tree).into_iter().filter(|p| {
        p["kind"] == "NetworkPolicy"
            && p["metadata"]["namespace"] == pod.0
            && selected(&p["spec"]["podSelector"], &pod.1)
    });
    let rules = policies.flat_map(|p| p["spec"]["egress"].as_array().cloned().unwrap_or_default());
    rules.into_iter().any(|rule| {
        let ports = rule["ports"].as_array();
        ports.is_none_or(|all| all.iter().any(|p| p["port"] == port))
            && rule["to"].as_array().unwrap().iter().any(|to| {
                let block = &to["ipBlock"];
                let except = block["except"].as_array().into_iter().flatten();
                block["cidr"].as_str().is_some_and(holds)
                    && !except.filter_map(Value::as_str).any(holds)
            })
    })
}

/// A copy and a check look up names wherever the cluster answers them: at its
/// DNS pods, at a cache on each node, or at the cloud's resolver. That opens
/// port 53 alone, so the metadata service at the same address stays closed.
#[test]
fn names_are_looked_up_where_the_cluster_answers_them() {
    let (tree, live, _) = two_versions(ServicePhase::Proving);
    let no_host = (SHOP, json!({ "tenir.dev/service": "cart" }));
    let check = (SHOP, made_by(&object(&tree, "CronJob", "checkout-check")));
    for pod in [&live, &no_host, &check] {
        for dns in ["kube-dns", "node-local-dns"] {
            let dns = ("kube-system", json!({ "k8s-app": dns }));
            assert!(lets(&tree, pod, &dns, 53), "{pod:?} {dns:?}");
            assert!(!lets(&tree, pod, &dns, 443) && !lets(&tree, pod, &dns, 80));
        }
        assert!(!lets(
            &tree,
            pod,
            &("web", json!({ "k8s-app": "kube-dns" })),
            53
        ));
        for address in ["169.254.20.10", "169.254.169.254"] {
            assert!(lets_out(&tree, pod, address, 53), "{pod:?} {address}");
            for port in [80, 443, 988, 8080] {
                assert!(
                    !lets_out(&tree, pod, address, port),
                    "{pod:?} {address}:{port}"
                );
            }
        }
        // No other server on that port, and no private address.
        for (address, port) in [
            ("8.8.8.8", 53),
            ("10.0.0.1", 53),
            ("10.0.0.1", 443),
            ("240.0.0.1", 443),
            ("198.19.0.1", 443),
            ("192.0.0.8", 443),
        ] {
            assert!(
                !lets_out(&tree, pod, address, port),
                "{pod:?} {address}:{port}"
            );
        }
    }
    assert!(lets_out(&tree, &live, "1.1.1.1", 443));
    assert!(!lets_out(&tree, &no_host, "1.1.1.1", 443) && !lets_out(&tree, &check, "1.1.1.1", 443));
}

/// The change that retires a service takes its copies, its addresses and its
/// checks, and leaves its policies as they are, since the entry no longer says
/// what the copies that end still reach.
#[test]
fn a_service_that_leaves_keeps_its_policies_alone() {
    let packs = Index::builtin().unwrap();
    let mut before = record(|p, _| another(p, "billing/ledger", &["shop/checkout"]));
    let tree = render(&before, &lab(), &packs, &ArgoCd).unwrap();
    for (path, bytes) in &tree.files {
        before.files.insert(path.to_string(), bytes.clone());
    }
    let leaves = |p: &mut Platform| {
        checkout(p).leaving = true;
        checkout(p).versions.clear();
    };
    let head = record(|p, _| {
        another(p, "billing/ledger", &["shop/checkout"]);
        leaves(p);
    });
    let after = render_with(&head, &before, &lab(), &packs, &ArgoCd).unwrap();
    let of_checkout = |tree: &Generated| -> Vec<(String, Vec<u8>)> {
        let files = tree.files.iter().map(|(p, b)| (p.to_string(), b.clone()));
        files
            .filter(|(p, _)| p.starts_with("platform/lab/services/shop/checkout/"))
            .collect()
    };
    let (was, is) = (of_checkout(&tree), of_checkout(&after));
    assert_eq!(is.len(), 1);
    assert_eq!(is[0].0, "platform/lab/services/shop/checkout/network.yaml");
    assert!(was.contains(&is[0]), "it changed");
    // The namespace stays for as long.
    assert!(find(&after, "Namespace", SHOP).is_some());
    // Where the record does not have the file, nothing is opened that the
    // entry does not say.
    let alone = rendered(|p, _| leaves(p));
    let reach = object(&alone, "NetworkPolicy", "checkout.reach");
    assert_eq!(reach["spec"]["egress"].as_array().unwrap().len(), 1);
    assert_eq!(reach["spec"]["ingress"], json!([]));
    assert_eq!(
        object(&alone, "NetworkPolicy", "checkout.callers")["spec"]["ingress"],
        json!([])
    );
}

/// The version that ends listens on another port and has a host, and the one
/// that stays has none. Tenir stops the first, which takes its copies away and
/// nothing else, and drops it once they are gone. So it is for one that was held
/// and for one that was gone back from.
#[test]
fn a_version_that_ends_keeps_its_ways_until_its_copies_are_gone() {
    let state = |ends: ServicePhase, stopped: bool| {
        rendered(move |p, _| {
            next(p, ServicePhase::Serving);
            let [one, other] = checkout(p).versions.as_mut_slice() else {
                panic!("two versions");
            };
            one.phase = ends;
            one.stopped = stopped;
            other.port = 9090;
            other.credentials.clear();
            other.hosts.clear();
        })
    };
    let gone = rendered(|p, _| {
        next(p, ServicePhase::Serving);
        let versions = &mut checkout(p).versions;
        versions.remove(0);
        versions[0].port = 9090;
        versions[0].credentials.clear();
        versions[0].hosts.clear();
    });
    let held = [
        state(ServicePhase::Held, false),
        state(ServicePhase::Held, true),
    ];
    let left = [
        state(ServicePhase::Leaving, false),
        state(ServicePhase::Leaving, true),
    ];
    let files = |tree: &Generated| -> BTreeMap<String, String> {
        let mut files = of_services(tree);
        files.remove("platform/lab/REBUILD.md");
        files
    };
    let its_copies = "platform/lab/services/shop/checkout/a49eb7ec.yaml";
    for [runs, stopped] in [&held, &left] {
        let mut before = files(runs);
        assert!(before.remove(its_copies).is_some());
        assert_eq!(files(stopped), before, "only its copies go");
        let ports = |name: &str| {
            object(stopped, "NetworkPolicy", name)["spec"]["ingress"][0]["ports"].to_string()
        };
        for policy in ["checkout.reach", "checkout.callers"] {
            assert!(ports(policy).contains("8080") && ports(policy).contains("9090"));
        }
    }
    let mut out = String::new();
    for (step, before, after) in [
        ("the held one is stopped", &held[0], &held[1]),
        ("and dropped", &held[1], &gone),
        ("one that was gone back from is stopped", &left[0], &left[1]),
        ("and dropped", &left[1], &gone),
    ] {
        let _ = write!(out, "##### {step}\n{}", what_changes(before, after));
    }
    insta::assert_snapshot!(out);
}

/// Smaller copies come up beside the old ones, which count at their old size
/// until they have ended: the quota is twice the team's share, which holds
/// both, and twice what the bounds allow where ops approved more than the share.
#[test]
fn a_resize_has_room_for_both_sizes() {
    let sized = |cpu: &'static str, memory: &'static str| {
        rendered(move |p, _| {
            let version = &mut checkout(p).versions[0];
            version.cpu = Quantity::parse(cpu).unwrap();
            version.memory = Quantity::parse(memory).unwrap();
        })
    };
    let quota = |tree: &Generated, name: &str| {
        let spec = object(tree, "ResourceQuota", name)["spec"].clone();
        (spec["hard"].clone(), spec["scopes"].clone())
    };
    // The share is 8 CPU and 12Gi, and six copies are placed.
    let share = json!({
        "pods": "12", "requests.cpu": "16", "requests.memory": "24Gi", "limits.memory": "24Gi",
    });
    let (large, small) = (sized("1300m", "2Gi"), sized("500m", "512Mi"));
    for tree in [&large, &small] {
        assert_eq!(
            quota(tree, "tenir-services"),
            (share.clone(), json!(["NotTerminating"]))
        );
    }
    // Six copies of 1300m and one more of 500m, for example.
    insta::assert_snapshot!(what_changes(&large, &small));
    // 18 CPU and 6Gi, of which ops approved the first beyond the share.
    assert_eq!(
        quota(&sized("3", "1Gi"), "tenir-services").0,
        json!({
            "pods": "12", "requests.cpu": "36", "requests.memory": "24Gi", "limits.memory": "24Gi",
        })
    );
    // The checks count for themselves: what their pods have, and no copy has,
    // is a deadline.
    assert_eq!(
        quota(&small, "tenir-checks"),
        (
            json!({
                "pods": "2", "requests.cpu": "100m", "requests.memory": "128Mi", "limits.memory": "256Mi",
            }),
            json!(["Terminating"])
        )
    );
    let deadline = |object: &Value| {
        let template = match object["kind"].as_str().unwrap() {
            "CronJob" => &object["spec"]["jobTemplate"]["spec"]["template"],
            _ => &object["spec"]["template"],
        };
        template["spec"]["activeDeadlineSeconds"].as_u64()
    };
    assert_eq!(
        deadline(&object(&small, "CronJob", "checkout-check")),
        Some(312)
    );
    let copies = objects(&small);
    let mut copies = copies
        .iter()
        .filter(|o| o["kind"] == "Deployment" && o["metadata"]["namespace"] == SHOP);
    assert!(copies.all(|o| deadline(o).is_none()));
}

/// Argo CD leaves the count of a version alone where an autoscaler has it, and
/// nowhere else: the mark comes and goes with the autoscaler.
#[test]
fn a_count_is_the_autoscaler_s_where_there_is_one() {
    let mark = "argocd.argoproj.io/ignore-differences";
    for fixed in [false, true] {
        let tree = rendered(move |p, _| {
            next(p, ServicePhase::Proving);
            checkout(p).scaling = fixed.then_some(Scaling::Fixed);
        });
        let objects = objects(&tree);
        let named = |kind: &str| -> Vec<&Value> {
            let of_shop = objects
                .iter()
                .filter(|o| o["metadata"]["namespace"] == SHOP);
            of_shop.filter(|o| o["kind"] == kind).collect()
        };
        assert_eq!(named("Deployment").len(), 2);
        assert_eq!(
            named("HorizontalPodAutoscaler").len(),
            if fixed { 0 } else { 2 }
        );
        for deployment in named("Deployment") {
            let marked = &deployment["metadata"]["annotations"][mark];
            let expected = if fixed {
                Value::Null
            } else {
                json!("jsonPointers:\n- /spec/replicas\n")
            };
            assert_eq!(marked, &expected);
            assert!(deployment["spec"]["template"]["metadata"]["annotations"].is_null());
        }
        let ignores =
            object(&tree, "Application", "tenir-services")["spec"]["ignoreDifferences"].clone();
        assert_eq!(
            ignores,
            json!([{ "group": "apps", "kind": "Deployment", "jqPathExpressions": [
                format!("select(.metadata.annotations[\"{mark}\"] != null) | .spec.replicas")
            ] }])
        );
    }
}

/// The rounds of the schedule go on every `checkEvery`, and every 10 minutes
/// at the least while the version before is held.
#[test]
fn a_watched_version_is_checked_more_often() {
    let schedule = |every: Option<&str>, held: bool| {
        let tree = rendered(|p, _| {
            if held {
                next(p, ServicePhase::Held);
            }
            checkout(p).check_every = every.map(|e| Duration::parse(e).unwrap());
        });
        let spec = object(&tree, "CronJob", "checkout-check")["spec"].clone();
        (
            spec["schedule"].as_str().unwrap().to_owned(),
            spec["startingDeadlineSeconds"].as_u64().unwrap(),
        )
    };
    let ten = schedule(None, false);
    assert_eq!(ten.1, 600);
    assert_eq!(schedule(Some("10m"), false), ten);
    assert_eq!(schedule(Some("24h"), false).1, 86_400);
    assert_eq!(schedule(Some("24h"), true), ten);
    assert_eq!(schedule(Some("5m"), true), schedule(Some("5m"), false));
}

/// The longest names that the record takes fit Kubernetes' limits.
#[test]
fn the_longest_names_fit() {
    let (team, name) = ("t".repeat(TEAM_NAME_MAX), "s".repeat(NAME_MAX));
    let long = format!("{team}/{name}");
    let tree = rendered(|p, c| {
        next(p, ServicePhase::Proving);
        checkout(p).workload = WorkloadRef::parse(&long).unwrap();
        checkout(p).callers = vec![Caller::parse(&long).unwrap()];
        let share = c.allocations.values().next().unwrap().clone();
        c.allocations
            .insert(Name::new(team.as_str()).unwrap(), share);
    });
    let placed = record(|p, _| next(p, ServicePhase::Proving));
    let service = &placed.platforms[&lab()].services[0];
    assert_eq!(candidate_name(service), "checkout-candidate");
    let proof = checks::proof_name(service, &service.versions[1], checks::PROOFS_MAX);
    // With the longest name in place of this one's.
    assert!(proof.len() - "checkout".len() + NAME_MAX <= 63, "{proof}");
    assert!(services_namespace(&Name::new(team.as_str()).unwrap()).len() <= 63);
    for object in objects(&tree) {
        let most = match object["kind"].as_str().unwrap() {
            "CronJob" => 52,
            "Service" | "Namespace" | "Deployment" => 63,
            _ => 253,
        };
        let name = object["metadata"]["name"].as_str().unwrap();
        assert!(name.len() <= most, "{name}");
        let labels = object["metadata"]["labels"].as_object();
        for value in labels.into_iter().flat_map(|l| l.values()) {
            assert!(value.as_str().unwrap().len() <= 63);
        }
    }
}

#[test]
fn what_cannot_be_rendered_says_what_to_change() {
    let refused = |edit: &dyn Fn(&mut PlacedService)| {
        let packs = Index::builtin().unwrap();
        let mut record = record(|_, _| {});
        edit(&mut record.platforms.get_mut(&lab()).unwrap().services[0]);
        let errors = render(&record, &lab(), &packs, &ArgoCd).expect_err("an error");
        assert_eq!(errors.len(), 1, "{errors:#?}");
        errors[0].to_string()
    };
    assert_eq!(
        refused(&|s| s.callers = vec![Caller::parse("pod:web/portal").unwrap()]),
        "platform/lab/platform.yaml: services[0].callers: pod:web/portal: a network policy cannot tell one account's pods from another's: write namespace:web"
    );
    let long = refused(&|s| {
        let pay = s.versions[0].promise.scenarios.values_mut().last().unwrap();
        pay.request.body = Some("x".repeat(210_000));
    });
    assert!(
        long.starts_with(
            "platform/lab/platform.yaml: services[0].versions: its scenarios take 210"
        ) && long
            .ends_with("bytes together, and 200000 is the most: make a request's body shorter"),
        "{long}"
    );
    // What JSON writes with two characters inside a text counts as that: the
    // annotation that Argo CD keeps the object in holds it so.
    let quotes = refused(&|s| {
        let pay = s.versions[0].promise.scenarios.values_mut().last().unwrap();
        pay.request.body = Some("\"".repeat(60_000));
    });
    assert!(quotes.contains("and 200000 is the most"), "{quotes}");
}

/// A platform without a service has none of this, whatever its charter says.
#[test]
fn nothing_is_rendered_for_a_platform_without_a_service() {
    let tree = rendered(|p, _| p.services.clear());
    assert!(of_services(&tree).is_empty());
}

/// Each Secret that ops make is in the notes once, with its namespace and the
/// keys that the copies read, and no Secret is rendered.
#[test]
fn the_notes_name_every_secret_that_ops_make() {
    let tree = rendered(|_, _| {});
    assert!(objects(&tree).iter().all(|o| o["kind"] != "Secret"));
    let notes = &of_services(&tree)["platform/lab/REBUILD.md"];
    for line in [
        "kubectl -n tenir-services-shop create secret generic shop-stripe --from-literal=token=<the credential>\n",
        "kubectl -n tenir-services-shop create secret docker-registry shop-registry ",
    ] {
        assert_eq!(notes.matches(line).count(), 1, "{line}\n{notes}");
    }
}
