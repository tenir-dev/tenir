// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the plan does for a charter that allows models, in a build that
//! serves them: here the plan is given what the cluster has of what models
//! run on, which turns it on. The last tests hold a build that serves none
//! to what it planned before.

use std::collections::BTreeMap;
use std::path::PathBuf;

use tenir_cluster::for_models::{Seen, Served, There};
use tenir_keeper::plan::{ForModels, Inputs, Issuer, Part, Plan, part, plan};
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, render};
use tenir_record::charter::WorkloadType;
use tenir_record::platform::{Parameter, Phase};
use tenir_record::{Name, Snapshot};

const POOLS: &str = "inferencepools.inference.networking.k8s.io";
const OWN_ISSUER: &str = "https://issuer.example.com/clusters/c";

fn lab() -> Name {
    Name::new("lab").unwrap()
}

fn tree(name: &str) -> Snapshot {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/records/trees")
        .join(name);
    let (snapshot, errors) = Snapshot::from_dir(&root).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    snapshot
}

/// A record with one accepted model, on a platform with nothing on it.
fn accepted() -> Snapshot {
    let mut record = tree("models-accepted");
    record
        .workloads
        .retain(|_, dir| dir.workload.workload_type == WorkloadType::Model);
    assert_eq!(record.workloads.len(), 1);
    assert!(record.platforms[&lab()].components.is_empty());
    record
}

/// A cluster with a default StorageClass and nothing that models run on.
fn seen() -> Seen {
    Seen {
        cert_manager: There::Nothing,
        kserve: There::Nothing,
        keda: There::Nothing,
        router_kinds: Vec::new(),
        default_storage_class: Some("standard".into()),
        no_application: Vec::new(),
        unpinned: Vec::new(),
        namespaces: Vec::new(),
        served: Served::Read(Vec::new()),
        scaled: Served::default(),
    }
}

fn with(for_models: Option<ForModels>) -> Inputs {
    Inputs {
        keeper_image: "ghcr.io/tenir-dev/tenir:0.3.0".into(),
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: "https://github.com/acme/record.git".into(),
        default_storage_class: Some("standard".into()),
        gitops_present: false,
        today: None,
        also: vec!["tenir".into()],
        registry_endpoints: Vec::new(),
        registry_read: false,
        issuer: Issuer::default(),
        for_models,
    }
}

fn inputs(seen: Seen) -> Inputs {
    with(Some(ForModels::Read(Box::new(seen))))
}

fn planned(record: &Snapshot, inputs: &Inputs) -> Plan {
    plan(record, &lab(), &Index::builtin().unwrap(), inputs)
}

fn names(plan: &Plan, phase: Phase) -> Vec<&str> {
    plan.components
        .iter()
        .filter(|c| c.phase == phase)
        .map(|c| c.component.name.as_str())
        .collect()
}

fn installs(plan: &Plan) -> Vec<&str> {
    names(plan, Phase::Install)
}

fn parameters<'a>(plan: &'a Plan, name: &str) -> &'a BTreeMap<String, Parameter> {
    &plan
        .components
        .iter()
        .find(|c| c.component.name.as_str() == name)
        .unwrap_or_else(|| panic!("{name} is planned"))
        .component
        .parameters
}

/// The record once every install of `plan` has merged.
fn installed(mut record: Snapshot, plan: &Plan) -> Snapshot {
    record.platforms.get_mut(&lab()).unwrap().components = plan
        .components
        .iter()
        .map(|c| c.component.clone())
        .collect();
    record
}

/// The record with everything that a model needs in place, and its files.
fn running() -> Snapshot {
    let record = accepted();
    let first = planned(&record, &inputs(seen()));
    let mut record = installed(record, &first);
    let tree = render(&record, &lab(), &Index::builtin().unwrap(), &ArgoCd).unwrap();
    record
        .files
        .extend(tree.files.into_iter().map(|(p, b)| (p.to_string(), b)));
    record
}

/// The one line of the plan that says why something waits.
fn said(plan: &Plan) -> &str {
    let [line] = plan.blocked.as_slice() else {
        panic!("one line: {:#?}", plan.blocked);
    };
    line
}

/// Nothing that models run on is planned, and `why` is said once.
fn nothing_for_models(plan: &Plan, why: &str) {
    assert!(
        said(plan).starts_with("No new model is placed, and nothing more is installed for one. "),
        "{:#?}",
        plan.blocked
    );
    // Each reason is a sentence of its own, so its first letter is a capital.
    let why = &why[1..];
    assert!(said(plan).contains(why), "{:#?}", plan.blocked);
    assert_eq!(installs(plan), ["argo-cd", "tenir"]);
    assert!(plan.no_model.as_deref().unwrap().contains(why));
}

#[test]
fn a_charter_of_models_alone_plans_what_models_run_on_and_nothing_of_agents_or_tasks() {
    let plan = planned(&accepted(), &inputs(seen()));
    assert_eq!(
        installs(&plan),
        [
            "argo-cd",
            "tenir",
            "cert-manager",
            "kserve",
            "model-door",
            "prometheus"
        ]
    );
    assert!(plan.blocked.is_empty() && plan.held.is_empty() && plan.settings.is_empty());
    assert_eq!(plan.no_model, None);
    for pack in ["cert-manager", "kserve", "model-door", "prometheus"] {
        assert!(parameters(&plan, pack).is_empty(), "{pack}");
    }
    let summary = plan.summary.join("\n");
    for says in [
        "cert-manager reads and writes every Secret on the cluster",
        "KServe's controller reads every Secret on the cluster",
        "Its Envoy is the one way to every model",
        "keeps their numbers for 15 days",
    ] {
        assert!(summary.contains(says), "{summary}");
    }
    assert!(!summary.contains("worker pool"), "{summary}");
}

#[test]
fn a_charter_of_all_three_types_plans_everything() {
    let mut record = tree("agents");
    let platform = record.platforms.get_mut(&lab()).unwrap();
    platform.components.clear();
    platform.workloads.clear();
    platform.agents.clear();
    let models = accepted();
    let charter = record.charters.get_mut(&lab()).unwrap();
    charter
        .may_run
        .extend(models.charters[&lab()].may_run.iter().cloned());
    record.workloads.extend(models.workloads.clone());
    let plan = planned(&record, &inputs(seen()));
    let mut all = installs(&plan);
    let at = |name: &str| all.iter().position(|n| *n == name).expect(name);
    assert!(at("cert-manager") < at("kserve") && at("kserve") < at("model-door"));
    assert!(at("model-door") < at("prometheus"));
    all.sort_unstable();
    assert_eq!(
        all,
        [
            "agent-substrate",
            "argo-cd",
            "ax",
            "cert-manager",
            "door",
            "kserve",
            "model-door",
            "prometheus",
            "tenir",
            "tenir-workers",
        ]
    );
}

#[test]
fn a_cert_manager_and_a_kserve_that_the_cluster_has_are_used_and_are_no_component() {
    let usable = |version: &str| There::Usable {
        version: version.into(),
        namespace: "theirs".into(),
    };
    let record = accepted();
    for (cert_manager, kserve, expected) in [
        (
            usable("v1.12.0"),
            There::Nothing,
            &["kserve", "model-door", "prometheus"][..],
        ),
        (
            There::Nothing,
            usable("v0.21.0"),
            &["cert-manager", "model-door", "prometheus"],
        ),
        (
            usable("v1.12.0"),
            usable("v0.21.0"),
            &["model-door", "prometheus"],
        ),
    ] {
        let inputs = inputs(Seen {
            cert_manager,
            kserve,
            ..seen()
        });
        let plan = planned(&record, &inputs);
        assert_eq!(installs(&plan)[2..], *expected);
        assert!(plan.blocked.is_empty() && plan.held.is_empty());
        // And it stays so once the rest is in place.
        let after = planned(&installed(record.clone(), &plan), &inputs);
        assert!(after.is_empty(), "{after:#?}");
        assert!(after.blocked.is_empty() && after.no_model.is_none());
    }
}

#[test]
fn the_kinds_a_cluster_brought_without_kserve_are_named_at_the_install_and_kept_by_an_upgrade() {
    let brought = inputs(Seen {
        router_kinds: vec![POOLS.into()],
        ..seen()
    });
    let named = BTreeMap::from([("crdsInCluster".to_owned(), Parameter::Text(POOLS.into()))]);
    let first = planned(&accepted(), &brought);
    assert_eq!(parameters(&first, "kserve"), &named);

    let mut record = installed(accepted(), &first);
    // At this release's version nothing changes, whatever the cluster has now.
    for now in [brought.clone(), inputs(seen())] {
        assert!(planned(&record, &now).is_empty());
    }
    let platform = record.platforms.get_mut(&lab()).unwrap();
    for component in &mut platform.components {
        if component.name.as_str() == "kserve" {
            component.version = "v0.20.0".into();
        }
    }
    for now in [brought, inputs(seen())] {
        let upgrade = planned(&record, &now);
        assert_eq!(names(&upgrade, Phase::Upgrade), ["kserve"]);
        assert_eq!(parameters(&upgrade, "kserve"), &named);
    }
    // One that was installed without them gains none: Tenir applied its own.
    let platform = record.platforms.get_mut(&lab()).unwrap();
    for component in &mut platform.components {
        component.parameters.remove("crdsInCluster");
    }
    let upgrade = planned(
        &record,
        &inputs(Seen {
            router_kinds: vec![POOLS.into()],
            ..seen()
        }),
    );
    assert!(parameters(&upgrade, "kserve").is_empty());
}

/// The namespace that the cluster's own KServe is in is not in the way of it:
/// Tenir installs none there.
#[test]
fn a_kserve_in_the_namespace_that_tenir_s_would_take_is_used() {
    let plan = planned(
        &accepted(),
        &inputs(Seen {
            kserve: There::Usable {
                version: "v0.21.0".into(),
                namespace: "kserve".into(),
            },
            namespaces: vec!["kserve".into()],
            ..seen()
        }),
    );
    assert!(plan.blocked.is_empty(), "{:#?}", plan.blocked);
    assert_eq!(
        installs(&plan)[2..],
        ["cert-manager", "model-door", "prometheus"]
    );
}

/// No model may have more than one copy, so nothing is planned of KEDA and
/// nothing is said of it, whatever the cluster has.
#[test]
fn a_model_with_one_copy_brings_no_keda_and_minds_none() {
    let expected = planned(&accepted(), &inputs(seen()));
    assert_eq!(installs(&expected).len(), 6);
    assert!(!installs(&expected).contains(&"keda"));
    for keda in [
        There::Usable {
            version: "2.17.2".into(),
            namespace: "scaling".into(),
        },
        There::Unusable("another answers for the external metrics".into()),
    ] {
        let there = inputs(Seen {
            keda,
            namespaces: vec!["keda".into()],
            ..seen()
        });
        assert_eq!(planned(&accepted(), &there), expected);
        let after = planned(&running(), &there);
        assert!(
            after.is_empty() && after.blocked.is_empty() && after.held.is_empty(),
            "{after:#?}"
        );
    }
}

/// Tenir's KEDA goes once no model may have more than one copy, whether models
/// are left or not, and only after what it holds of them.
#[test]
fn a_keda_that_no_model_needs_leaves_after_what_it_scaled() {
    let mut record = running();
    let mut keda = record.platforms[&lab()]
        .component("prometheus")
        .unwrap()
        .clone();
    let pin = Index::builtin().unwrap();
    keda.version = pin.get("keda").unwrap().pin.version().to_owned();
    keda.name = Name::new("keda").unwrap();
    keda.pack = Name::new("keda").unwrap();
    let platform = record.platforms.get_mut(&lab()).unwrap();
    platform.components.push(keda);
    let scaled = |scaled: Served| inputs(Seen { scaled, ..seen() });
    let with = |names: &[&str]| {
        scaled(Served::Read(
            names.iter().map(ToString::to_string).collect(),
        ))
    };
    // Another's, which Tenir's does not watch, holds nothing.
    for inputs in [with(&[]), with(&["shop/queue"])] {
        let plan = planned(&record, &inputs);
        assert_eq!(names(&plan, Phase::Remove), ["keda"]);
        assert!(plan.blocked.is_empty(), "{:#?}", plan.blocked);
    }
    let plan = planned(&record, &with(&["shop/queue", "tenir-models-growth/chat"]));
    assert_eq!(names(&plan, Phase::Remove), Vec::<&str>::new());
    assert_eq!(
        said(&plan),
        "The removal of KEDA waits until Argo CD has deleted the last ScaledObject of a model, and tenir-models-growth/chat is still there"
    );
    let plan = planned(&record, &scaled(Served::Unread("503".into())));
    assert_eq!(names(&plan, Phase::Remove), Vec::<&str>::new());
    assert!(
        said(&plan).contains("could not read whether a ScaledObject of a model is still"),
        "{}",
        said(&plan)
    );
    // With the last model it goes first.
    record.workloads.clear();
    assert_eq!(
        names(&planned(&record, &with(&[])), Phase::Remove),
        ["keda", "prometheus", "model-door", "kserve"]
    );
}

/// Once the cluster's KEDA scales no model, Tenir's Prometheus lets it in no
/// more, by a settings change of its own.
#[test]
fn a_prometheus_shuts_out_a_keda_that_scales_nothing() {
    let mut record = running();
    for component in &mut record.platforms.get_mut(&lab()).unwrap().components {
        if component.name.as_str() == "prometheus" {
            component
                .parameters
                .insert("kedaNamespace".into(), Parameter::Text("scaling".into()));
        }
    }
    let plan = planned(&record, &inputs(seen()));
    let [settings] = plan.settings.as_slice() else {
        panic!("{:#?}", plan.settings);
    };
    assert_eq!(settings.component.name.as_str(), "prometheus");
    assert!(settings.component.parameters.is_empty());
    let steps: Vec<&str> = settings.steps.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(steps, ["prometheus"]);
    assert!(
        plan.summary
            .iter()
            .any(|l| l.contains("Its network policy lets in the keeper alone")),
        "{:#?}",
        plan.summary
    );
}

#[test]
fn one_that_cannot_be_used_holds_everything_a_model_runs_on_and_says_why_once() {
    let record = accepted();
    let why = "the cluster has KServe v0.20.0, in namespace theirs, and Tenir needs KServe v0.21.0";
    let plan = planned(
        &record,
        &inputs(Seen {
            kserve: There::Unusable(why.into()),
            ..seen()
        }),
    );
    nothing_for_models(&plan, why);
    let held: Vec<&str> = plan.held.keys().map(String::as_str).collect();
    assert_eq!(held, ["cert-manager", "kserve", "model-door", "prometheus"]);

    // What the cluster has and Tenir uses is not held.
    let plan = planned(
        &record,
        &inputs(Seen {
            cert_manager: There::Usable {
                version: "v1.12.0".into(),
                namespace: "certs".into(),
            },
            kserve: There::Unusable(why.into()),
            ..seen()
        }),
    );
    assert!(!plan.held.contains_key("cert-manager"));

    // Tenir's own that is still leaving is waited for.
    let plan = planned(
        &record,
        &inputs(Seen {
            cert_manager: There::Tenirs,
            ..seen()
        }),
    );
    nothing_for_models(&plan, "Tenir's own cert-manager");
}

#[test]
fn a_cluster_that_could_not_be_read_gets_nothing_installed_and_loses_nothing() {
    let unread = with(Some(ForModels::Unread(
        "the API server answered 503".into(),
    )));
    nothing_for_models(
        &planned(&accepted(), &unread),
        "could not read what the cluster already has of what models run on (the API server answered 503)",
    );
    // With all of it in place there is nothing to read for.
    let plan = planned(&running(), &unread);
    assert!(plan.is_empty() && plan.blocked.is_empty(), "{plan:#?}");
    // And nothing leaves on a guess.
    let mut record = running();
    record.workloads.clear();
    let plan = planned(&record, &unread);
    assert_eq!(names(&plan, Phase::Remove), ["prometheus"]);
    assert_eq!(plan.blocked.len(), 2, "{:#?}", plan.blocked);
    for line in &plan.blocked {
        assert!(
            line.contains("could not read whether a model is still on the cluster"),
            "{line}"
        );
    }
}

#[test]
fn a_prometheus_that_the_charter_names_stands_in_for_tenir_s() {
    let mut record = accepted();
    let named: tenir_record::charter::MustReuse = serde_json::from_value(
        serde_json::json!({ "prometheus": "http://prometheus.monitoring.svc:9090" }),
    )
    .unwrap();
    // Without a default StorageClass too: only Tenir's own needs one.
    let without = inputs(Seen {
        default_storage_class: None,
        ..seen()
    });
    nothing_for_models(&planned(&record, &without), "mustReuse.prometheus");
    record
        .charters
        .get_mut(&lab())
        .unwrap()
        .must_reuse
        .prometheus = named.prometheus.clone();
    assert_eq!(
        installs(&planned(&record, &without))[2..],
        ["cert-manager", "kserve", "model-door"]
    );
    // One of Tenir's that is in place leaves once the charter names another.
    let mut record = running();
    record
        .charters
        .get_mut(&lab())
        .unwrap()
        .must_reuse
        .prometheus = named.prometheus;
    let plan = planned(&record, &without);
    assert_eq!(names(&plan, Phase::Remove), ["prometheus"]);
    assert!(installs(&plan).is_empty() && plan.blocked.is_empty());
}

#[test]
fn the_door_in_front_of_models_trusts_the_issuer_the_cluster_names() {
    let own = Inputs {
        issuer: Issuer::Read(OWN_ISSUER.into()),
        ..inputs(seen())
    };
    let trusts = BTreeMap::from([(
        "serviceAccountIssuer".to_owned(),
        Parameter::Text(OWN_ISSUER.into()),
    )]);
    let plan = planned(&accepted(), &own);
    assert_eq!(parameters(&plan, "model-door"), &trusts);
    assert!(
        plan.summary
            .iter()
            .any(|l| l.contains(&format!("pod tokens of the issuer {OWN_ISSUER}"))),
        "{:#?}",
        plan.summary
    );
    // One in place follows a change of it, by a settings change of its own.
    let plan = planned(&running(), &own);
    let [settings] = plan.settings.as_slice() else {
        panic!("{:#?}", plan.settings);
    };
    assert_eq!(settings.component.name.as_str(), "model-door");
    assert_eq!(settings.component.parameters, trusts);
    assert!(
        settings.steps.iter().any(|s| s.id == "door"),
        "{:#?}",
        settings.steps
    );
    assert!(
        plan.summary
            .iter()
            .any(|l| l.starts_with("The door in front of models trusts the pod tokens")),
        "{:#?}",
        plan.summary
    );
    assert!(plan.components.is_empty() && plan.blocked.is_empty());

    let unread = Inputs {
        issuer: Issuer::Unread("no answer".into()),
        ..inputs(seen())
    };
    nothing_for_models(
        &planned(&accepted(), &unread),
        "the door in front of models trusts the pod tokens of one issuer alone",
    );
    let plan = planned(&running(), &unread);
    assert!(plan.is_empty() && plan.blocked.is_empty(), "{plan:#?}");
}

#[test]
fn a_reused_argo_cd_without_both_applications_and_the_right_gets_no_model() {
    let reused = |lacks: &[&str], unpinned: &[&str]| {
        let names = |names: &[&str]| names.iter().map(ToString::to_string).collect();
        Inputs {
            gitops_present: true,
            ..inputs(Seen {
                no_application: names(lacks),
                unpinned: names(unpinned),
                ..seen()
            })
        }
    };
    let record = accepted();
    let run = "Run `tenir install --cluster lab --repository https://github.com/acme/record.git --gitops argo-cd --charter charter/lab.yaml` and apply";
    let one = "the project, the application and the Role tenir-keeper-pin that it prints";
    let both = "the projects, the applications and the Role tenir-keeper-pin that it prints";
    for (lacks, unpinned, first, what) in [
        (
            &["tenir-models"][..],
            &[][..],
            "Argo CD has no application tenir-models",
            one,
        ),
        (
            &["tenir-serving"],
            &[],
            "Argo CD has no application tenir-serving",
            one,
        ),
        (
            &["tenir-serving", "tenir-models"],
            &[],
            "Argo CD has no applications tenir-serving and tenir-models",
            both,
        ),
        (
            &[],
            &["tenir-models"],
            "Tenir may not pin Argo CD's application tenir-models",
            one,
        ),
        (
            &[],
            &["tenir-serving"],
            "Tenir may not pin Argo CD's application tenir-serving",
            one,
        ),
    ] {
        let plan = planned(&record, &reused(lacks, unpinned));
        assert_eq!(installs(&plan), ["tenir"], "{first}");
        assert_eq!(plan.held.len(), 4, "{first}");
        let why = said(&plan);
        assert!(
            why.contains(&format!(
                "{first}, so no model can be placed. {run} {what}."
            )),
            "{why}"
        );
    }
    let ready = reused(&[], &[]);
    assert_eq!(
        installs(&planned(&record, &ready)),
        [
            "tenir",
            "cert-manager",
            "kserve",
            "model-door",
            "prometheus"
        ]
    );
    // One that is lost later holds the next model, and says so.
    let record = installed(record.clone(), &planned(&record, &ready));
    assert_eq!(planned(&record, &ready).no_model, None);
    for name in ["tenir-serving", "tenir-models"] {
        let plan = planned(&record, &reused(&[name], &[]));
        assert!(plan.no_model.is_some() && plan.is_empty(), "{plan:#?}");
        said(&plan);
    }
}

/// A namespace that someone else made, and that would go with the pack.
#[test]
fn nothing_is_installed_into_a_namespace_that_tenir_did_not_make() {
    for namespace in ["kserve", "tenir-models", "tenir-prometheus"] {
        let there = inputs(Seen {
            namespaces: vec![namespace.into()],
            ..seen()
        });
        nothing_for_models(
            &planned(&accepted(), &there),
            &format!(
                "The cluster has a namespace {namespace} that Tenir did not make, and a removal of "
            ),
        );
        // Tenir's own is in it once the platform has the pack.
        assert_eq!(planned(&running(), &there).no_model, None, "{namespace}");
    }
}

#[test]
fn an_argo_cd_that_waits_at_an_older_version_gets_no_model() {
    let mut record = accepted();
    let first = planned(&record, &inputs(seen()));
    record.platforms.get_mut(&lab()).unwrap().components = first
        .components
        .iter()
        .filter(|c| c.component.name.as_str() == "argo-cd")
        .map(|c| tenir_record::platform::Component {
            version: "v3.5.0".into(),
            ..c.component.clone()
        })
        .collect();
    let plan = planned(&record, &inputs(seen()));
    assert_eq!(names(&plan, Phase::Upgrade), ["argo-cd"]);
    assert_eq!(installs(&plan), ["tenir"]);
    assert!(
        said(&plan).contains("Argo CD waits at v3.5.0, and only v3.6.1 brings the projects and the applications tenir-serving and tenir-models as this release needs them. Argo CD's upgrade comes first"),
        "{}",
        said(&plan)
    );
    // Pinned there, it says who holds it.
    let mut pinned = record.clone();
    pinned.charters.get_mut(&lab()).unwrap().pins = serde_json::from_value(serde_json::json!([
        { "component": "argo-cd", "version": "v3.5.0", "reason": "a change freeze" }
    ]))
    .unwrap();
    let plan = planned(&pinned, &inputs(seen()));
    assert!(
        plan.no_model
            .as_deref()
            .unwrap()
            .contains("where the charter's pin holds it"),
        "{:?}",
        plan.no_model
    );
    // One that applies models already waits too, for what this release brings;
    // what is in place stays.
    let mut record = running();
    for component in &mut record.platforms.get_mut(&lab()).unwrap().components {
        if component.name.as_str() == "argo-cd" {
            component.version = "v3.5.0".into();
        }
    }
    let plan = planned(&record, &inputs(seen()));
    assert!(said(&plan).contains("Argo CD waits at v3.5.0"));
    assert_eq!(names(&plan, Phase::Install), Vec::<String>::new());
    assert_eq!(names(&plan, Phase::Remove), Vec::<String>::new());
}

#[test]
fn what_models_run_on_leaves_after_the_last_model_kserve_before_cert_manager() {
    let mut record = running();
    record.workloads.clear();
    let serving = |names: &[&str]| {
        inputs(Seen {
            served: Served::Read(names.iter().map(ToString::to_string).collect()),
            ..seen()
        })
    };
    // Argo CD still deletes the last model: only what no model needs goes.
    let plan = planned(&record, &serving(&["tenir-models-growth/answers-5e4673b0"]));
    assert_eq!(names(&plan, Phase::Remove), ["prometheus"]);
    assert_eq!(
        plan.blocked,
        [
            "The removal of the door in front of models waits until Argo CD has deleted the last model, and tenir-models-growth/answers-5e4673b0 is still there",
            "The removal of KServe waits until Argo CD has deleted the last model, and tenir-models-growth/answers-5e4673b0 is still there",
        ]
    );
    // Someone else's holds KServe, and not the door.
    let plan = planned(&record, &serving(&["research/a", "research/b"]));
    assert_eq!(names(&plan, Phase::Remove), ["prometheus", "model-door"]);
    let why = said(&plan);
    assert!(
        why.starts_with("The removal of KServe waits until research/a and research/b, which are not Tenir's, are gone too"),
        "{why}"
    );
    // The last model is gone: KServe goes, and cert-manager once it has.
    let plan = planned(&record, &serving(&[]));
    assert_eq!(
        names(&plan, Phase::Remove),
        ["prometheus", "model-door", "kserve"]
    );
    assert!(plan.blocked.is_empty());
    let platform = record.platforms.get_mut(&lab()).unwrap();
    platform
        .components
        .retain(|c| !matches!(c.name.as_str(), "prometheus" | "model-door"));
    for component in &mut platform.components {
        if component.name.as_str() == "kserve" {
            component.change = Some(
                serde_json::from_value(serde_json::json!({
                    "phase": "remove", "step": "kserve", "entry": "2026-12-23-remove-kserve",
                }))
                .unwrap(),
            );
        }
    }
    let plan = planned(&record, &serving(&[]));
    assert!(plan.components.is_empty(), "{:#?}", plan.components);
    let platform = record.platforms.get_mut(&lab()).unwrap();
    platform.components.retain(|c| c.name.as_str() != "kserve");
    let plan = planned(&record, &serving(&[]));
    assert_eq!(names(&plan, Phase::Remove), ["cert-manager"]);
    let platform = record.platforms.get_mut(&lab()).unwrap();
    platform
        .components
        .retain(|c| c.name.as_str() != "cert-manager");
    assert!(planned(&record, &serving(&[])).is_empty());
}

/// The last model was the last workload of all: what it ran on leaves, and
/// that holds no other change of the platform.
#[test]
fn the_last_removals_are_the_models_part_alone() {
    let mut record = running();
    record.workloads.clear();
    let of = |of| {
        let packs = Index::builtin().unwrap();
        part(of, &record, &lab(), &packs, &inputs(seen()))
    };
    let (rest, models) = (of(Part::Platform), of(Part::Models));
    assert_eq!(names(&rest, Phase::Remove), Vec::<&str>::new());
    assert_eq!(
        names(&models, Phase::Remove),
        names(&of(Part::All), Phase::Remove)
    );
    assert!(names(&models, Phase::Remove).contains(&"prometheus"));
}

/// `record` with the charter's pins.
fn pinning(record: &Snapshot, pins: serde_json::Value) -> Snapshot {
    let mut record = record.clone();
    record.charters.get_mut(&lab()).unwrap().pins = serde_json::from_value(pins).unwrap();
    record
}

/// A pin of one holds all four, on an empty cluster too, and the rest of the
/// platform goes on.
#[test]
fn a_pin_of_one_at_another_version_holds_all_four() {
    let record = accepted();
    let first = planned(&record, &inputs(seen()));
    let mut based = record.clone();
    based.platforms.get_mut(&lab()).unwrap().components = first
        .components
        .iter()
        .filter(|c| matches!(c.component.name.as_str(), "argo-cd" | "tenir"))
        .map(|c| c.component.clone())
        .collect();
    for (pack, called) in [
        ("cert-manager", "cert-manager"),
        ("kserve", "KServe"),
        ("model-door", "the door in front of models"),
        ("prometheus", "Tenir's Prometheus"),
    ] {
        let version = Index::builtin()
            .unwrap()
            .get(pack)
            .unwrap()
            .pin
            .version()
            .to_owned();
        let pin = |version: &str| {
            serde_json::json!([
                { "component": pack, "version": version, "until": "2027-01-31", "reason": "a change freeze" }
            ])
        };
        let why = format!(
            "the charter pins {called} at v0.0.1 until 2027-01-31 (a change freeze), and this release of Tenir serves models with {version} alone. Models start once the pin is gone, or names {version}"
        );
        let plan = planned(&pinning(&record, pin("v0.0.1")), &inputs(seen()));
        nothing_for_models(&plan, &why);
        assert_eq!(plan.held.len(), 4, "{pack}: {:#?}", plan.held);
        // With the platform there and nothing of the four, the same.
        let plan = planned(&pinning(&based, pin("v0.0.1")), &inputs(seen()));
        assert!(plan.is_empty(), "{pack}: {plan:#?}");
        assert!(said(&plan).contains(&why[1..]), "{}", said(&plan));
        assert_eq!(plan.held.len(), 4, "{pack}");
        // A pin at this release's own version holds nothing.
        let plan = planned(&pinning(&record, pin(&version)), &inputs(seen()));
        assert_eq!(plan.no_model, None, "{pack}: {:#?}", plan.blocked);
        assert_eq!(installs(&plan).len(), 6, "{pack}");
        // One in place at the pinned, older version holds the next model.
        let mut older = running();
        for component in &mut older.platforms.get_mut(&lab()).unwrap().components {
            if component.name.as_str() == pack {
                component.version = "v0.0.1".into();
            }
        }
        let plan = planned(&pinning(&older, pin("v0.0.1")), &inputs(seen()));
        assert!(plan.is_empty(), "{pack}: {plan:#?}");
        assert!(
            plan.no_model.as_deref().unwrap().contains(&why[1..]),
            "{pack}"
        );
    }
    // A pin of what the cluster has itself is a pin of nothing of Tenir's.
    let theirs = inputs(Seen {
        cert_manager: There::Usable {
            version: "v1.12.0".into(),
            namespace: "certs".into(),
        },
        ..seen()
    });
    let pinned = pinning(
        &record,
        serde_json::json!([{ "component": "cert-manager", "version": "v1.12.0" }]),
    );
    assert_eq!(planned(&pinned, &theirs).no_model, None);
}

/// Two reasons are two sentences, and neither hides the other.
#[test]
fn each_reason_reads_as_a_sentence_of_its_own() {
    let record = pinning(
        &accepted(),
        serde_json::json!([{ "component": "model-door", "version": "v0.0.1" }]),
    );
    let plan = planned(
        &record,
        &inputs(Seen {
            kserve: There::Unusable("the cluster has KServe v0.20.0. Bring it to v0.21.0".into()),
            ..seen()
        }),
    );
    assert!(
        said(&plan).starts_with(
            "No new model is placed, and nothing more is installed for one. The cluster has KServe v0.20.0. Bring it to v0.21.0. The charter pins the door in front of models at v0.0.1, "
        ),
        "{}",
        said(&plan)
    );
    assert!(said(&plan).ends_with('.') && !said(&plan).ends_with(".."));
}

/// Ops said no to one: closed its first pull request, or left it after a
/// failure. The four are held, and nothing else of the platform is.
#[test]
fn a_no_from_ops_to_one_holds_all_four() {
    let record = accepted();
    let mut declined = record.clone();
    declined.changelog.insert(
        (
            lab(),
            tenir_record::Id::new("install-cert-manager-v1-21-4").unwrap(),
        ),
        serde_json::from_value(serde_json::json!({
            "kind": "ChangelogEntry", "version": "v1alpha1",
            "summary": "Install cert-manager v1.21.4", "reason": "Models need it.",
            "class": "platform-install", "undo": "revert",
            "rule": { "field": "authority.platform-install", "authority": "ask" },
            "openedAt": "2026-12-23T08:00:00Z", "outcome": "declined",
        }))
        .unwrap(),
    );
    let plan = planned(&declined, &inputs(seen()));
    assert!(
        said(&plan).contains(
            "Ops declined the install of cert-manager v1.21.4, as changelog/lab/install-cert-manager-v1-21-4.yaml holds. Models start once that is taken back, as the list of closed changes says"
        ),
        "{}",
        said(&plan)
    );
    // It stays in the plan, where the status finds how to take it back.
    assert_eq!(installs(&plan), ["argo-cd", "tenir", "cert-manager"]);
    assert_eq!(
        plan.held.keys().collect::<Vec<_>>(),
        ["kserve", "model-door", "prometheus"]
    );

    let mut left = record.clone();
    left.decisions.insert(
        tenir_record::Id::new("install-kserve-v0-21-0-controller-check").unwrap(),
        serde_json::from_value(serde_json::json!({
            "kind": "Decision", "version": "v1alpha1", "cluster": "lab",
            "cause": "check/kserve/v0.21.0/controller", "owner": "ops",
            "question": "Try again?", "openedAt": "2026-12-23T08:00:00Z",
            "options": [
                { "id": "retry", "summary": "Try again.", "cost": "None." },
                { "id": "leave", "summary": "Leave it.", "cost": "No model." },
            ],
            "fallback": "KServe stays out.",
            "answer": { "option": "leave", "by": "avery", "at": "2026-12-23T09:00:00Z" },
        }))
        .unwrap(),
    );
    let plan = planned(&left, &inputs(seen()));
    assert!(
        said(&plan)
            .contains("The install of KServe v0.21.0 failed, and ops answered leave, so Tenir does not try that version again"),
        "{}",
        said(&plan)
    );
    assert_eq!(installs(&plan)[..2], ["argo-cd", "tenir"]);
    assert!(!installs(&plan).contains(&"model-door"));
    assert!(!installs(&plan).contains(&"prometheus"));
}

/// The keeper goes by its last answer for a while, and then says so.
#[test]
fn what_was_read_long_ago_is_still_used_and_is_said() {
    let old = |seen: Seen| with(Some(ForModels::Old(Box::new(seen), "503".into())));
    let plan = planned(&running(), &old(seen()));
    assert!(plan.is_empty() && plan.no_model.is_none(), "{plan:#?}");
    assert_eq!(
        plan.blocked,
        [
            "The keeper cannot read any more what the cluster has of what models run on (503). It goes by its last answer, and removes nothing of it, until it can."
        ]
    );
}

/// Each part of the plan holds its own components, settings and images.
#[test]
fn the_models_part_and_the_rest_of_the_plan_ask_for_their_own_images() {
    let mut record = tree("agents");
    let platform = record.platforms.get_mut(&lab()).unwrap();
    platform.components.clear();
    platform.workloads.clear();
    platform.agents.clear();
    let models = accepted();
    let charter = record.charters.get_mut(&lab()).unwrap();
    charter
        .may_run
        .extend(models.charters[&lab()].may_run.iter().cloned());
    charter.must_reuse.registry = None;
    charter.registry = serde_json::from_value(serde_json::json!({
        "wraps": "registry.example.com/wraps", "mirror": "registry.example.com/mirror",
        "pushSecret": "push",
    }))
    .unwrap();
    record.workloads.extend(models.workloads);
    let packs = Index::builtin().unwrap();
    let of = |which| part(which, &record, &lab(), &packs, &inputs(seen()));
    let all = of(Part::All);
    let (rest, models) = (of(Part::Platform), of(Part::Models));
    assert_eq!(
        installs(&models),
        ["cert-manager", "kserve", "model-door", "prometheus"]
    );
    assert!(installs(&rest).contains(&"agent-substrate"));
    assert!(
        installs(&rest)
            .iter()
            .all(|n| !installs(&models).contains(n))
    );
    assert_eq!(
        all.components.len(),
        rest.components.len() + models.components.len()
    );
    assert_eq!(all.held, rest.held);
    let asks = |plan: &Plan, name: &str| plan.copies.iter().any(|c| c.to.contains(name));
    for image in ["llmisvc-controller", "cert-manager-controller"] {
        assert!(asks(&models, image), "{image}: {:#?}", models.copies);
        assert!(!asks(&rest, image), "{image}: {:#?}", rest.copies);
    }
    assert!(asks(&rest, "substrate"), "{:#?}", rest.copies);
    assert!(!asks(&models, "substrate"), "{:#?}", models.copies);
}

/// While a model is placed, all of it stays, whatever became of its file
/// and of the charter.
#[test]
fn a_placed_model_keeps_what_it_runs_on() {
    let mut record = running();
    record.workloads.clear();
    record.charters.get_mut(&lab()).unwrap().may_run.clear();
    record.platforms.get_mut(&lab()).unwrap().models =
        tree("models-serving").platforms[&lab()].models.clone();
    let plan = planned(&record, &inputs(seen()));
    assert!(plan.is_empty() && plan.blocked.is_empty(), "{plan:#?}");
}

/// The release that refuses every model installs nothing for one, and takes
/// nothing away either.
#[test]
fn a_build_that_serves_no_model_plans_none_of_it() {
    if tenir_charter::models::SERVED {
        return;
    }
    let plan = planned(&accepted(), &with(None));
    assert_eq!(installs(&plan), ["argo-cd", "tenir"]);
    assert!(plan.blocked.is_empty() && plan.held.is_empty());
    assert_eq!(plan.no_model, None);
    let mut record = running();
    assert!(planned(&record, &with(None)).is_empty());
    record.workloads.clear();
    assert!(planned(&record, &with(None)).is_empty());
}

/// A platform without models plans the same with models served.
#[test]
fn a_record_without_models_plans_the_same_in_both_builds() {
    for name in ["lab", "agents"] {
        let record = tree(name);
        let served = planned(&record, &inputs(seen()));
        assert_eq!(served, planned(&record, &with(None)), "{name}");
        let mut empty = record.clone();
        empty.platforms.get_mut(&lab()).unwrap().components.clear();
        assert_eq!(
            planned(&empty, &inputs(seen())),
            planned(&empty, &with(None)),
            "{name}"
        );
    }
}
