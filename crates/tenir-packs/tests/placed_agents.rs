// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The placement's render for an agent: an accepted, placed agent's file under
//! `apps/`, rendered from its placement entry, and its team's session driver
//! under `system/tenir-runs-<team>/`, with the team's first agent, removed with
//! its last. The fixture `agents-placed` is a platform the planner and the
//! renderer build (`crates/tenir-keeper/tests/place_agent.rs`). Nothing here
//! has run on a cluster.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Service, ServiceAccount};
use k8s_openapi::api::networking::v1::NetworkPolicy;
use k8s_openapi::api::policy::v1::PodDisruptionBudget;
use k8s_openapi::api::rbac::v1::{Role, RoleBinding};
use serde_json::Value;
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, Generated, NoMarks, check, render, session_driver};
use tenir_record::agent::AgentFile;
use tenir_record::platform::PlacedAgent;
use tenir_record::values::{ImageRef, WorkloadRef};
use tenir_record::{Name, RecordPath, Snapshot};

/// The keeper's own image in the fixture, which every driver runs.
const KEEPER_IMAGE: &str = "ghcr.io/tenir-dev/tenir:0.8.2";

const NOTES: &str = "ghcr.io/acme/agents/notes@sha256:7a1c3e5f90b2d4f6a8c0e1b3d5f7092a4c6e8f0b1d3f5a7c9e0b2d4f6a8c1e3f";
const INTAKE: &str = "ghcr.io/acme/agents/intake@sha256:c4e6a8b0d2f4a6c8e0b2d4f6a8c0e2b4d6f8a0c2e4b6d8f0a2c4e6b8d0f2a4c6";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees")
}

fn lab() -> Name {
    Name::new("lab").unwrap()
}

fn packs() -> Index {
    Index::builtin().expect("the packs in packs/ load")
}

type Files = BTreeMap<String, Vec<u8>>;

/// The files of a fixture tree, edited by `edit`.
fn files(tree: &str, edit: &dyn Fn(&mut Files)) -> Snapshot {
    let (record, errors) = Snapshot::from_dir(&root().join(tree)).expect("readable");
    assert!(errors.is_empty(), "{tree}: {errors:#?}");
    let mut files = record.files.clone();
    edit(&mut files);
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{tree}: {errors:#?}");
    record
}

fn text(files: &mut Files, path: &str, change: impl Fn(&str) -> String) {
    let bytes = files.get_mut(path).unwrap_or_else(|| panic!("{path}"));
    *bytes = change(std::str::from_utf8(bytes).unwrap()).into_bytes();
}

/// `record` with `agents` as its platform's placed agents, each entry made
/// from the agent's accepted file, with the image given.
fn place(record: &Snapshot, agents: &[(&str, &str)]) -> Snapshot {
    let mut platform = record.platforms[&lab()].clone();
    platform.agents = agents
        .iter()
        .map(|(workload, image)| {
            let w = WorkloadRef::parse(workload).unwrap();
            let mut entry = PlacedAgent::of(&w, &record.workloads[&w].workload, None).unwrap();
            entry.image = ImageRef::parse(image).unwrap();
            entry
        })
        .collect();
    platform.agents.sort_by(|a, b| a.workload.cmp(&b.workload));
    let mut files = record.files.clone();
    files.insert(
        "platform/lab/platform.yaml".into(),
        serde_saphyr::to_string(&platform).unwrap().into_bytes(),
    );
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

/// The placed fixture, with `agents` as the platform's list of placed agents.
fn placed(agents: &[(&str, &str)]) -> Snapshot {
    place(&files("agents-placed", &|_| {}), agents)
}

const RELEASE_HELPER: (&str, &str) = (
    "growth/release-helper",
    "ghcr.io/acme/agents/release-helper@sha256:4be1a3c5d7e9f0b2c4d6e8f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e3f5a7b9",
);

fn rendered(record: &Snapshot) -> Generated {
    let mut tree = render(record, &lab(), &packs(), &ArgoCd)
        .unwrap_or_else(|e| panic!("cannot be rendered: {e:#?}"));
    tree.files
        .retain(|path, _| !matches!(path, RecordPath::Rebuild { .. }));
    tree
}

fn paths(tree: &Generated) -> Vec<String> {
    tree.files.keys().map(ToString::to_string).collect()
}

/// The paths of the tree that an agent's placement adds, as a list.
fn agent_paths(tree: &Generated) -> Vec<String> {
    paths(tree)
        .into_iter()
        .filter(|p| p.contains("/apps/") || p.contains("/system/tenir-runs-"))
        .collect()
}

fn objects(tree: &Generated, file: &str) -> Vec<Value> {
    let (_, bytes) = tree
        .files
        .iter()
        .find(|(path, _)| path.to_string() == file)
        .unwrap_or_else(|| panic!("{file} is not generated: {:#?}", paths(tree)));
    serde_saphyr::from_multiple(std::str::from_utf8(bytes).unwrap()).unwrap()
}

fn only(tree: &Generated, file: &str) -> Value {
    let mut found = objects(tree, file);
    assert_eq!(found.len(), 1, "{file}");
    found.remove(0)
}

fn kinds(tree: &Generated, file: &str) -> Vec<String> {
    objects(tree, file)
        .iter()
        .map(|o| o["kind"].as_str().unwrap().to_owned())
        .collect()
}

/// Where `back` lacks or changes a field of `found`, if anywhere.
fn lost(back: &Value, found: &Value, at: &str) -> Option<String> {
    match (back, found) {
        (Value::Object(back), Value::Object(found)) => found.iter().find_map(|(k, v)| {
            let at = format!("{at}.{k}");
            match back.get(k) {
                Some(b) => lost(b, v, &at),
                None => Some(at),
            }
        }),
        (Value::Array(back), Value::Array(found)) if back.len() == found.len() => back
            .iter()
            .zip(found)
            .enumerate()
            .find_map(|(i, (b, f))| lost(b, f, &format!("{at}[{i}]"))),
        (back, found) => (back != found).then(|| at.to_owned()),
    }
}

/// The object as its Kubernetes type, written back: a field Kubernetes does
/// not know, or one in the wrong place, is lost, and fails here.
#[track_caller]
fn typed<K: serde::de::DeserializeOwned + serde::Serialize>(found: &Value) -> K {
    let typed: K = serde_json::from_value(found.clone())
        .unwrap_or_else(|e| panic!("not a {}: {e}", std::any::type_name::<K>()));
    let back = serde_json::to_value(&typed).unwrap();
    if let Some(at) = lost(&back, found, "") {
        panic!(
            "{}: its type does not know {at}, which Kubernetes would drop or refuse",
            std::any::type_name::<K>()
        );
    }
    typed
}

fn object<'a>(objects: &'a [Value], kind: &str, name: &str) -> &'a Value {
    objects
        .iter()
        .find(|o| o["kind"] == kind && o["metadata"]["name"] == name)
        .unwrap_or_else(|| panic!("no {kind} {name}"))
}

/// What the first fixture renders besides the platform's own components.
fn agent_part(tree: &Generated) -> String {
    let mut out = String::new();
    for (path, bytes) in &tree.files {
        let shown = path.to_string();
        if shown.contains("/apps/") || shown.contains("/system/tenir-runs-") {
            out.push_str(&format!("=== {shown}\n"));
            out.push_str(&String::from_utf8_lossy(bytes));
        }
    }
    out
}

const DRIVER: &str = "platform/lab/system/tenir-runs-growth/session-driver.yaml";

#[test]
fn a_placed_agent_renders_its_file_and_its_team_s_driver() {
    let tree = rendered(&placed(&[RELEASE_HELPER]));
    assert_eq!(
        agent_paths(&tree),
        [
            "platform/lab/system/tenir-runs-growth/keeper-trial.yaml",
            "platform/lab/system/tenir-runs-growth/namespace.yaml",
            "platform/lab/system/tenir-runs-growth/scenario.yaml",
            "platform/lab/system/tenir-runs-growth/session-driver-workers.yaml",
            "platform/lab/system/tenir-runs-growth/session-driver.yaml",
            "platform/lab/apps/growth/release-helper.yaml",
        ]
    );
    insta::assert_snapshot!(paths(&tree).join("\n"));
    insta::assert_snapshot!(agent_part(&tree));
    // No Job, no CronJob and no AX object for an agent: its actors are made
    // by the session driver and are not in the record.
    assert!(
        paths(&tree)
            .iter()
            .all(|p| !p.contains("/ax/") && !p.ends_with("/runs.yaml")),
        "{:#?}",
        paths(&tree)
    );
    for file in agent_paths(&tree) {
        for object in objects(&tree, &file) {
            assert!(
                !["Job", "CronJob"].contains(&object["kind"].as_str().unwrap()),
                "{file}: {}",
                object["kind"]
            );
        }
    }
}

#[test]
fn the_agent_s_file_is_one_the_driver_reads_and_its_labels_are_the_one_it_selects_by() {
    let tree = rendered(&placed(&[RELEASE_HELPER]));
    let map = only(&tree, "platform/lab/apps/growth/release-helper.yaml");
    let config: ConfigMap = typed(&map);
    assert_eq!(
        config.metadata.namespace.as_deref(),
        Some("tenir-runs-growth")
    );
    // The one label that the driver lists the team's agents by. Nothing else
    // reads a label of this ConfigMap: the keeper's platform check explains
    // an object by its place in the rendered tree, Argo CD tracks it by its
    // own mark, and `tenir.dev/workload` selects a workload's runs, of
    // which an agent has none.
    assert_eq!(
        config.metadata.labels.unwrap(),
        BTreeMap::from([("tenir.dev/agent".to_owned(), "release-helper".to_owned())])
    );
    let text = config.data.unwrap()["agent.yaml"].clone();
    let file = AgentFile::read(&text).expect("the file the gate reads");
    assert_eq!(file.agent.as_str(), "release-helper");
    let driver = AgentFile::read_for_driver(&text).expect("the file the driver reads");
    assert!(driver.stray.is_empty());
    assert_eq!(file.settings.versions.len(), 1);
    assert_eq!(file.settings.versions[0].name.as_str(), "v4be1a3c5");
    assert_eq!(file.settings.new_sessions.as_str(), "v4be1a3c5");
    assert!(!file.retire);
}

#[test]
fn a_placed_agent_s_objects_are_kubernetes_objects() {
    let tree = rendered(&placed(&[RELEASE_HELPER]));
    // A team with agents alone: its namespace, with its quota.
    let namespace = objects(
        &tree,
        "platform/lab/system/tenir-runs-growth/namespace.yaml",
    );
    assert_eq!(
        kinds(
            &tree,
            "platform/lab/system/tenir-runs-growth/namespace.yaml"
        ),
        ["Namespace", "ResourceQuota"]
    );
    let _: Namespace = typed(object(&namespace, "Namespace", "tenir-runs-growth"));
    // The scenario and trial accounts, and the guard on the keeper's right
    // to start an agent's trial in the team's namespace; the right, Jobs and
    // their logs, nothing else, in a file of its own.
    let scenario_file = "platform/lab/system/tenir-runs-growth/scenario.yaml";
    assert_eq!(
        kinds(&tree, scenario_file),
        [
            "ServiceAccount",
            "ServiceAccount",
            "ValidatingAdmissionPolicy",
            "ValidatingAdmissionPolicyBinding",
        ]
    );
    let in_scenario = objects(&tree, scenario_file);
    let _: ServiceAccount = typed(object(&in_scenario, "ServiceAccount", "tenir-trial"));
    let right_file = "platform/lab/system/tenir-runs-growth/keeper-trial.yaml";
    assert_eq!(kinds(&tree, right_file), ["Role", "RoleBinding"]);
    let in_right = objects(&tree, right_file);
    let scenario: ServiceAccount = typed(object(&in_scenario, "ServiceAccount", "tenir-scenario"));
    assert_eq!(scenario.metadata.name.as_deref(), Some("tenir-scenario"));
    let trial: Role = typed(object(&in_right, "Role", "tenir-keeper-trial"));
    let rules = trial.rules.unwrap_or_default();
    let granted: Vec<(Vec<String>, Vec<String>)> = rules
        .iter()
        .map(|r| (r.resources.clone().unwrap_or_default(), r.verbs.clone()))
        .collect();
    assert_eq!(
        granted,
        [(
            vec!["jobs".to_owned()],
            vec!["create".to_owned(), "delete".to_owned()]
        ),]
    );
    let binding: RoleBinding = typed(object(&in_right, "RoleBinding", "tenir-keeper-trial"));
    let subjects = binding.subjects.unwrap_or_default();
    assert_eq!(subjects.len(), 1);
    assert_eq!(subjects[0].name, "tenir-keeper");
    assert_eq!(subjects[0].namespace.as_deref(), Some("tenir-system"));
    let all = objects(&tree, DRIVER);
    assert_eq!(
        kinds(&tree, DRIVER),
        [
            "ServiceAccount",
            "Role",
            "RoleBinding",
            "Service",
            "Deployment",
            "PodDisruptionBudget",
            "NetworkPolicy"
        ]
    );
    let _: ServiceAccount = typed(object(&all, "ServiceAccount", "session-driver"));
    let _: RoleBinding = typed(object(&all, "RoleBinding", "session-driver"));
    let _: Role = typed(object(&all, "Role", "session-driver"));
    let _: Service = typed(object(&all, "Service", "session-driver"));
    let _: PodDisruptionBudget = typed(object(&all, "PodDisruptionBudget", "session-driver"));
    let _: NetworkPolicy = typed(object(&all, "NetworkPolicy", "session-driver"));
    let deployment: Deployment = typed(object(&all, "Deployment", "session-driver"));
    let spec = deployment.spec.unwrap();
    assert_eq!(spec.replicas, Some(2));
    // A new replica is ready for 30 seconds before an old one stops: long
    // enough for the door's DNS to have seen it.
    assert_eq!(spec.min_ready_seconds, Some(30));
    // The default strategy, which for two replicas is a surge of one and
    // none unavailable: both old replicas stay until a new one is ready.
    assert!(spec.strategy.is_none(), "the default strategy");
}

#[test]
fn the_driver_s_pod_has_its_account_image_client_and_probes() {
    let tree = rendered(&placed(&[RELEASE_HELPER]));
    let all = objects(&tree, DRIVER);
    let deployment: Deployment = typed(object(&all, "Deployment", "session-driver"));
    let pod = deployment.spec.unwrap().template.spec.unwrap();
    assert_eq!(pod.service_account_name.as_deref(), Some("session-driver"));
    assert_eq!(pod.termination_grace_period_seconds, Some(30));
    assert_ne!(pod.automount_service_account_token, Some(false));
    let container = &pod.containers[0];
    // Tenir's own image: the `tenir` component's, which the door's key
    // relay runs too.
    assert_eq!(container.image.as_deref(), Some(KEEPER_IMAGE));
    let relay = objects(&tree, "platform/lab/system/door/door.yaml");
    let door: Deployment = typed(object(&relay, "Deployment", "door"));
    assert!(
        door.spec
            .unwrap()
            .template
            .spec
            .unwrap()
            .init_containers
            .unwrap_or_default()
            .iter()
            .any(|c| c.name == "key-relay" && c.image.as_deref() == Some(KEEPER_IMAGE)),
        "the key relay, a sidecar of the door's pod, runs the same image"
    );
    let env: BTreeMap<_, _> = container
        .env
        .as_ref()
        .unwrap()
        .iter()
        .map(|e| (e.name.as_str(), e))
        .collect();
    let field = |name: &str| {
        env[name]
            .value_from
            .as_ref()
            .unwrap()
            .field_ref
            .as_ref()
            .unwrap()
            .field_path
            .as_str()
    };
    // The one client the driver admits: the door's identity, in the door's
    // fixed namespace, the namespace its network policy lets in.
    let args = container.args.as_ref().unwrap();
    let at = args.iter().position(|a| a == "--door-identity").unwrap();
    assert_eq!(
        args[at + 1],
        format!(
            "spiffe://cluster.local/ns/{}/sa/door",
            tenir_packs::render::door::NAMESPACE
        )
    );
    assert_eq!(field("POD_NAME"), "metadata.name");
    assert_eq!(field("POD_NAMESPACE"), "metadata.namespace");
    assert_eq!(env["TENIR_TEAM"].value.as_deref(), Some("growth"));
    // Ready on the leader and the standby alike, alive while the loop goes round.
    let probe = |p: &k8s_openapi::api::core::v1::Probe| {
        let get = p.http_get.as_ref().unwrap();
        (get.path.clone().unwrap(), format!("{:?}", get.port))
    };
    let ready = container.readiness_probe.as_ref().unwrap();
    let live = container.liveness_probe.as_ref().unwrap();
    assert_eq!(probe(ready).0, "/readyz");
    assert_eq!(probe(live).0, "/healthz");
    assert_eq!(probe(ready).1, probe(live).1, "the same port");
    assert_eq!(ready.period_seconds, Some(10));
    assert!(ready.initial_delay_seconds.is_none() && ready.success_threshold.is_none());
    let ports: BTreeMap<_, _> = container
        .ports
        .as_ref()
        .unwrap()
        .iter()
        .map(|p| (p.name.clone().unwrap(), p.container_port))
        .collect();
    assert_eq!(ports["grpc"], i32::from(session_driver::GRPC_PORT));
    assert_eq!(ports["probes"], i32::from(session_driver::PROBES_PORT));
    // A hardened container, with requests and a memory limit.
    let security = container.security_context.as_ref().unwrap();
    assert_eq!(security.allow_privilege_escalation, Some(false));
    assert_eq!(security.read_only_root_filesystem, Some(true));
    assert_eq!(
        security
            .capabilities
            .as_ref()
            .unwrap()
            .drop
            .as_ref()
            .unwrap(),
        &["ALL"]
    );
    let resources = container.resources.as_ref().unwrap();
    assert!(resources.requests.as_ref().unwrap().contains_key("cpu"));
    assert!(resources.limits.as_ref().unwrap().contains_key("memory"));
    assert_eq!(
        pod.security_context.as_ref().unwrap().run_as_non_root,
        Some(true)
    );
    // The certificate from the servicedns signer, mounted as the door mounts
    // its own, Agent Substrate's token and trust bundle, and the trust bundle
    // of the door's client certificate, from the podidentity signer, where
    // the command's defaults look for them.
    let volumes = serde_json::to_value(pod.volumes.as_ref().unwrap()).unwrap();
    let projected = |name: &str| {
        volumes
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == name)
            .unwrap_or_else(|| panic!("no volume {name}"))["projected"]["sources"][0]
            .clone()
    };
    assert_eq!(
        projected("serving")["podCertificate"]["signerName"],
        "servicedns.podcert.ate.dev/identity"
    );
    assert_eq!(
        projected("ateapi-token")["serviceAccountToken"]["audience"],
        "api.ate-system.svc"
    );
    assert_eq!(
        projected("servicedns-ca")["clusterTrustBundle"]["signerName"],
        "servicedns.podcert.ate.dev/identity"
    );
    let door_ca = projected("podidentity-ca")["clusterTrustBundle"].clone();
    assert_eq!(
        door_ca["signerName"],
        "podidentity.podcert.ate.dev/identity"
    );
    assert_eq!(
        door_ca["labelSelector"]["matchLabels"]["podcert.ate.dev/canarying"],
        "live"
    );
    assert_eq!(door_ca["path"], "trust-bundle.pem");
    let mounts: BTreeMap<_, _> = container
        .volume_mounts
        .as_ref()
        .unwrap()
        .iter()
        .map(|m| (m.name.as_str(), m.mount_path.as_str()))
        .collect();
    assert_eq!(mounts["ateapi-token"], "/var/run/secrets/ateapi");
    assert_eq!(mounts["servicedns-ca"], "/run/servicedns-ca");
    assert_eq!(mounts["serving"], "/run/session-driver/serving");
    assert_eq!(mounts["podidentity-ca"], "/run/podidentity-ca");
    assert!(
        container
            .volume_mounts
            .as_ref()
            .unwrap()
            .iter()
            .all(|m| m.read_only == Some(true)),
        "every mount of the driver is read-only"
    );
}

#[test]
fn the_service_is_headless_and_the_policies_keep_the_door_alone_on_the_port() {
    let tree = rendered(&placed(&[RELEASE_HELPER]));
    let all = objects(&tree, DRIVER);
    let service: Service = typed(object(&all, "Service", "session-driver"));
    let spec = service.spec.unwrap();
    assert_eq!(spec.cluster_ip.as_deref(), Some("None"));
    assert_eq!(spec.publish_not_ready_addresses, Some(false));
    let ports = spec.ports.unwrap();
    assert_eq!(ports.len(), 1);
    assert_eq!(ports[0].port, 9001);

    let budget: PodDisruptionBudget = typed(object(&all, "PodDisruptionBudget", "session-driver"));
    assert_eq!(
        budget.spec.unwrap().min_available,
        Some(k8s_openapi::apimachinery::pkg::util::intstr::IntOrString::Int(1))
    );

    let policy: NetworkPolicy = typed(object(&all, "NetworkPolicy", "session-driver"));
    let spec = policy.spec.unwrap();
    assert_eq!(
        spec.policy_types.as_deref(),
        Some(&["Ingress".to_owned()][..])
    );
    let ingress = spec.ingress.unwrap();
    assert_eq!(ingress.len(), 1, "one rule: the probes' port is in none");
    let ports = ingress[0].ports.as_ref().unwrap();
    assert_eq!(ports.len(), 1);
    assert_eq!(
        ports[0].port,
        Some(k8s_openapi::apimachinery::pkg::util::intstr::IntOrString::Int(9001))
    );
    let from = ingress[0].from.as_ref().unwrap();
    assert_eq!(from.len(), 1);
    assert_eq!(
        from[0]
            .namespace_selector
            .as_ref()
            .unwrap()
            .match_labels
            .as_ref()
            .unwrap()["kubernetes.io/metadata.name"],
        tenir_packs::render::door::NAMESPACE,
        "the door's fixed namespace, the one the driver admits by identity"
    );
    assert!(from[0].pod_selector.is_none() && from[0].ip_block.is_none());
}

#[test]
fn the_driver_s_role_grants_what_the_command_calls_and_nothing_else() {
    let tree = rendered(&placed(&[RELEASE_HELPER]));
    let all = objects(&tree, DRIVER);
    let role: Role = typed(object(&all, "Role", "session-driver"));
    let rules: Vec<(String, String, Vec<String>, Vec<String>)> = role
        .rules
        .unwrap()
        .iter()
        .map(|r| {
            (
                r.api_groups.clone().unwrap().join(","),
                r.resources.clone().unwrap().join(","),
                r.resource_names.clone().unwrap_or_default(),
                r.verbs.clone(),
            )
        })
        .collect();
    assert_eq!(
        rules,
        [
            ("".into(), "configmaps".into(), vec![], vec!["list".into()]),
            (
                "coordination.k8s.io".into(),
                "leases".into(),
                vec![],
                vec!["create".into()]
            ),
            (
                "coordination.k8s.io".into(),
                "leases".into(),
                vec!["tenir-session-driver".into()],
                vec!["get".into(), "update".into()]
            ),
            // The driver's Events, in its own namespace.
            (
                "".into(),
                "events".into(),
                vec![],
                vec!["create".into(), "patch".into()]
            ),
        ]
    );
    // In its own namespace alone: a Role, not a ClusterRole, bound to its account.
    let binding: RoleBinding = typed(object(&all, "RoleBinding", "session-driver"));
    assert_eq!(
        binding.metadata.namespace.as_deref(),
        Some("tenir-runs-growth")
    );
    let subject = &binding.subjects.unwrap()[0];
    assert_eq!(
        (
            subject.kind.as_str(),
            subject.name.as_str(),
            subject.namespace.as_deref()
        ),
        (
            "ServiceAccount",
            "session-driver",
            Some("tenir-runs-growth")
        )
    );
    assert!(
        all.iter()
            .all(|o| o["kind"] != "ClusterRole" && o["kind"] != "ClusterRoleBinding")
    );
}

#[test]
fn a_team_whose_only_model_user_is_an_agent_is_listed_in_the_credential_policy() {
    let tree = rendered(&placed(&[RELEASE_HELPER]));
    let policy = only(&tree, "platform/lab/system/tenir-credentials/policy.yaml");
    let document = policy["data"]["namespace-policy.yaml"].as_str().unwrap();
    let document: Value = serde_saphyr::from_str(document).unwrap();
    let listed: Vec<&str> = document["policies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["atespace"].as_str().unwrap())
        .collect();
    assert_eq!(
        listed,
        ["growth"],
        "no task in the record, one agent that reaches a model"
    );
    assert_eq!(
        document["policies"][0]["allowedNamespaces"][0],
        "tenir-runs-growth"
    );
    // Agents that reach no model list nobody, and a platform with such agents
    // alone renders no policy.
    let tree = rendered(&placed(&[("claims/intake", INTAKE)]));
    assert!(
        !paths(&tree).iter().any(|p| p.contains("tenir-credentials")),
        "{:#?}",
        paths(&tree)
    );
}

#[test]
fn two_agents_of_one_team_share_a_driver_and_a_second_team_has_its_own() {
    let record = placed(&[
        RELEASE_HELPER,
        ("growth/notes", NOTES),
        ("claims/intake", INTAKE),
    ]);
    let tree = rendered(&record);
    insta::assert_snapshot!(agent_paths(&tree).join("\n"));
    assert_eq!(
        agent_paths(&tree),
        [
            "platform/lab/system/tenir-runs-claims/keeper-trial.yaml",
            "platform/lab/system/tenir-runs-claims/namespace.yaml",
            "platform/lab/system/tenir-runs-claims/scenario.yaml",
            "platform/lab/system/tenir-runs-claims/session-driver-workers.yaml",
            "platform/lab/system/tenir-runs-claims/session-driver.yaml",
            "platform/lab/system/tenir-runs-growth/keeper-trial.yaml",
            "platform/lab/system/tenir-runs-growth/namespace.yaml",
            "platform/lab/system/tenir-runs-growth/scenario.yaml",
            "platform/lab/system/tenir-runs-growth/session-driver-workers.yaml",
            "platform/lab/system/tenir-runs-growth/session-driver.yaml",
            "platform/lab/apps/claims/intake.yaml",
            "platform/lab/apps/growth/notes.yaml",
            "platform/lab/apps/growth/release-helper.yaml",
        ]
    );
    // One driver for each team, which names its own team and no other.
    for team in ["growth", "claims"] {
        let file = format!("platform/lab/system/tenir-runs-{team}/session-driver.yaml");
        let all = objects(&tree, &file);
        let deployment: Deployment = typed(object(&all, "Deployment", "session-driver"));
        let env = deployment.spec.unwrap().template.spec.unwrap().containers[0]
            .env
            .clone()
            .unwrap();
        let named = env.iter().find(|e| e.name == "TENIR_TEAM").unwrap();
        assert_eq!(named.value.as_deref(), Some(team));
        assert!(
            all.iter()
                .all(|o| o["metadata"]["namespace"] == format!("tenir-runs-{team}")),
            "{file}"
        );
    }
    // Each agent has its own file, in its team's namespace.
    let notes: ConfigMap = typed(&only(&tree, "platform/lab/apps/growth/notes.yaml"));
    assert_eq!(
        notes.metadata.namespace.as_deref(),
        Some("tenir-runs-growth")
    );
    // Only growth has an agent that reaches a model.
    let policy = only(&tree, "platform/lab/system/tenir-credentials/policy.yaml");
    let document: Value =
        serde_saphyr::from_str(policy["data"]["namespace-policy.yaml"].as_str().unwrap()).unwrap();
    assert_eq!(document["policies"].as_array().unwrap().len(), 1);
}

#[test]
fn the_last_agent_of_a_team_takes_its_driver_with_it() {
    let all = rendered(&placed(&[
        RELEASE_HELPER,
        ("growth/notes", NOTES),
        ("claims/intake", INTAKE),
    ]));
    // Claims' only agent goes: its driver, account and namespace go, and growth keeps its own.
    let after = rendered(&placed(&[RELEASE_HELPER, ("growth/notes", NOTES)]));
    let gone: Vec<String> = paths(&all)
        .into_iter()
        .filter(|p| !paths(&after).contains(p))
        .collect();
    assert_eq!(
        gone,
        [
            "platform/lab/system/tenir-runs-claims/keeper-trial.yaml",
            "platform/lab/system/tenir-runs-claims/namespace.yaml",
            "platform/lab/system/tenir-runs-claims/scenario.yaml",
            "platform/lab/system/tenir-runs-claims/session-driver-workers.yaml",
            "platform/lab/system/tenir-runs-claims/session-driver.yaml",
            "platform/lab/apps/claims/intake.yaml",
        ]
    );
    // A team's first agent goes and its second stays: the driver stays.
    let one = rendered(&placed(&[
        ("growth/notes", NOTES),
        ("claims/intake", INTAKE),
    ]));
    assert!(paths(&one).contains(&DRIVER.to_owned()));
    assert!(!paths(&one).iter().any(|p| p.contains("release-helper")));
    // The team's file stays while the agent is one of its team's, and the
    // policy no longer lists a team without an agent that reaches a model.
    assert!(!paths(&one).iter().any(|p| p.contains("tenir-credentials")));
    // The last agent of the platform goes: nothing of agents is left.
    let none = rendered(&placed(&[]));
    assert!(
        agent_paths(&none).is_empty()
            && !paths(&none).iter().any(|p| p.contains("tenir-credentials")),
        "{:#?}",
        paths(&none)
    );
}

#[test]
fn an_agent_that_is_accepted_and_not_placed_renders_nothing() {
    let tree = rendered(&placed(&[]));
    assert!(
        agent_paths(&tree).is_empty()
            && !paths(&tree).iter().any(|p| p.contains("tenir-credentials")),
        "{:#?}",
        paths(&tree)
    );
}

fn with_pull_secret(secret: Option<&str>) -> Snapshot {
    let record = placed(&[RELEASE_HELPER]);
    let mut files = record.files.clone();
    text(&mut files, "charter/lab.yaml", |charter| {
        let charter = charter.replace("  registry: ghcr.io/acme/agents\n", "");
        format!(
            "{charter}registry:\n  wraps: registry.example.com/acme/agents\n  pushSecret: acme-registry-push\n{}",
            secret
                .map(|p| format!("  pullSecret: {p}\n"))
                .unwrap_or_default()
        )
    });
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

#[test]
fn the_driver_s_account_names_the_charter_s_pull_secret_and_tenir_writes_no_secret() {
    let account = |tree: &Generated, file: &str, name: &str| -> Value {
        object(&objects(tree, file), "ServiceAccount", name).clone()
    };
    // Named: both accounts that run Tenir's image name it, and nothing more.
    let named = rendered(&with_pull_secret(Some("tenir-pull")));
    for (file, name) in [
        (DRIVER, "session-driver"),
        (
            "platform/lab/system/tenir-runs-growth/scenario.yaml",
            "tenir-scenario",
        ),
    ] {
        let account = account(&named, file, name);
        assert_eq!(
            account["imagePullSecrets"],
            serde_json::json!([{ "name": "tenir-pull" }]),
            "{name}"
        );
        let _: ServiceAccount = typed(&account);
    }
    // Not named: no account names one.
    let unnamed = rendered(&with_pull_secret(None));
    for (file, name) in [
        (DRIVER, "session-driver"),
        (
            "platform/lab/system/tenir-runs-growth/scenario.yaml",
            "tenir-scenario",
        ),
    ] {
        assert!(
            account(&unnamed, file, name)
                .get("imagePullSecrets")
                .is_none(),
            "{name}"
        );
    }
    // Tenir writes no Secret and copies none, either way.
    for tree in [&named, &unnamed] {
        for file in agent_paths(tree) {
            assert!(!kinds(tree, &file).contains(&"Secret".to_owned()), "{file}");
        }
    }
}

#[test]
fn the_rendered_tree_is_what_the_record_checks_against() {
    let record = placed(&[
        RELEASE_HELPER,
        ("growth/notes", NOTES),
        ("claims/intake", INTAKE),
    ]);
    let tree = render(&record, &lab(), &packs(), &ArgoCd).unwrap();
    let mut files = record.files.clone();
    for (path, bytes) in &tree.files {
        files.insert(path.to_string(), bytes.clone());
    }
    let (written, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    assert_eq!(check(&written, &packs(), &ArgoCd), vec![]);
    // Without the marks too: the tree is the same bytes, apart from them.
    assert!(render(&record, &lab(), &packs(), &NoMarks).is_ok());
}

/// A team's quota counts its session driver's replicas and one more, for a
/// rollout that starts a new pod before it stops an old one: a team with
/// tasks has them beside its run drivers, and a team with agents alone gets
/// a quota of its own.
#[test]
fn a_team_s_quota_has_room_for_a_rollout_of_its_driver() {
    let quota = |record: &Snapshot, file: &str| -> Value {
        let tree = rendered(record);
        let objects = objects(&tree, file);
        object(&objects, "ResourceQuota", "tenir-runs")["spec"]["hard"].clone()
    };
    let runs = "platform/lab/system/tenir-runs-growth/runs.yaml";
    let base = files("materialised", &|_| {});
    assert_eq!(quota(&base, runs)["pods"], "3");
    let with_agent = files("materialised", &|files| {
        let (agents, _) = Snapshot::from_dir(&root().join("agents-placed")).unwrap();
        files.insert(
            "workloads/growth/notes/workload.yaml".into(),
            agents.files["workloads/growth/notes/workload.yaml"].clone(),
        );
        text(files, "charter/lab.yaml", |charter| {
            charter
                .replace(
                    "mayRun:\n  - { type: task, sandbox: gvisor }\n",
                    "mayRun:\n  - { type: task, sandbox: gvisor }\n  - { type: agent, sandbox: gvisor }\n",
                )
                .replace(
                    "mustReuse:",
                    "callers:\n  growth:\n    namespaces: [helpdesk]\nmustReuse:",
                )
        });
    });
    let with_agent = place(&with_agent, &[("growth/notes", NOTES)]);
    // Three run drivers, and the driver's two replicas and one more.
    let hard = quota(&with_agent, runs);
    assert_eq!(hard["pods"], "6");
    assert_eq!(hard["requests.cpu"], "450m");
    assert_eq!(hard["requests.memory"], "576Mi");
    assert_eq!(hard["limits.memory"], "1536Mi");
    // The team has its namespace from its tasks, not a second one.
    let tree = rendered(&with_agent);
    assert!(
        !paths(&tree).contains(&"platform/lab/system/tenir-runs-growth/namespace.yaml".to_owned())
    );
    assert!(paths(&tree).contains(&DRIVER.to_owned()));
    // A team with agents alone: its namespace's file holds its quota.
    let alone = placed(&[RELEASE_HELPER]);
    let hard = quota(
        &alone,
        "platform/lab/system/tenir-runs-growth/namespace.yaml",
    );
    assert_eq!(hard["pods"], "3");
    assert_eq!(hard["requests.cpu"], "300m");
    assert_eq!(hard["requests.memory"], "384Mi");
    assert_eq!(hard["limits.memory"], "768Mi");
    let ns = objects(
        &rendered(&alone),
        "platform/lab/system/tenir-runs-growth/namespace.yaml",
    );
    let _: k8s_openapi::api::core::v1::ResourceQuota =
        typed(object(&ns, "ResourceQuota", "tenir-runs"));
}

/// An agent's file is rendered from its placement entry and the charter
/// alone: what its owner later does to its workload file, whether a change,
/// its removal, or making it a task, renders nothing until Tenir places it
/// again.
#[test]
fn a_placed_agent_renders_from_its_entry_whatever_its_file_now_says() {
    let record = placed(&[RELEASE_HELPER]);
    let tree = rendered(&record);
    let path = "workloads/growth/release-helper/workload.yaml";
    let changed = {
        let mut files = record.files.clone();
        text(&mut files, path, |t| {
            t.replace("cpu: 500m", "cpu: 750m")
                .replace("answerWithin: 2m", "answerWithin: 3m")
                .replace("hosts: [api.github.com]", "hosts: [api.gitlab.com]")
        });
        Snapshot::from_files(files).0
    };
    let gone = {
        let mut files = record.files.clone();
        files.retain(|p, _| !p.starts_with("workloads/growth/release-helper/"));
        Snapshot::from_files(files).0
    };
    let task = {
        let mut files = record.files.clone();
        files.insert(
            path.into(),
            b"kind: Workload
version: v1alpha1
type: task
team: growth
image: ghcr.io/acme/agents/release-helper@sha256:4be1a3c5d7e9f0b2c4d6e8f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e3f5a7b9
run: { finishWithin: 5m }
allocation: { cpu: 500m, memory: 1Gi, atOnce: 1 }
"
            .to_vec(),
        );
        files.retain(|p, _| !p.starts_with("workloads/growth/release-helper/scenarios/"));
        Snapshot::from_files(files).0
    };
    for (what, record) in [("changed", changed), ("gone", gone), ("a task", task)] {
        assert_eq!(rendered(&record), tree, "its file {what}");
    }
}

/// Each `tenir-runs-<team>` Namespace in the tree, by name, with its labels.
fn runs_namespaces(tree: &Generated) -> BTreeMap<String, Value> {
    let mut found = BTreeMap::new();
    for file in paths(tree) {
        if !file.ends_with(".yaml") {
            continue;
        }
        for object in objects(tree, &file) {
            let name = object["metadata"]["name"].as_str().unwrap_or_default();
            if object["kind"] == "Namespace" && name.starts_with("tenir-runs-") {
                found.insert(name.to_owned(), object["metadata"]["labels"].clone());
            }
        }
    }
    found
}

/// Suite run 48752027952: Agent Substrate's own network policy admits to its
/// API only its control plane and pods of namespaces labelled
/// `ate.dev/api-access: "true"`, and every call of the session driver ended
/// in `transport error`. A team with an agent has the label on its runs
/// namespace, whether the team has tasks too or not; a team with tasks
/// alone does not.
#[test]
fn a_team_with_an_agent_may_reach_agent_substrate_s_api_and_a_task_team_may_not() {
    let without = runs_namespaces(&rendered(&files("materialised", &|_| {})));
    assert!(!without.is_empty(), "the fixture has a task team");
    for (name, labels) in &without {
        assert!(
            labels.get("ate.dev/api-access").is_none(),
            "{name}: {labels:?}"
        );
    }
    let with = runs_namespaces(&rendered(&placed(&[
        RELEASE_HELPER,
        ("claims/intake", INTAKE),
    ])));
    for team in ["tenir-runs-growth", "tenir-runs-claims"] {
        let labels = with
            .get(team)
            .unwrap_or_else(|| panic!("{team}: {with:#?}"));
        assert_eq!(labels["ate.dev/api-access"], "true", "{team}: {labels:?}");
    }
}

/// A trial's entry renders as a placed agent does, its file, its routes and
/// its team's driver, except that its one caller is the team's trial
/// account, which the session driver refuses on the serving route: nothing
/// reaches the draft version but the door's candidate route. Its draft version's template is the one the accepted agent's
/// would be with the same image, limits, ready path and files.
#[test]
fn a_trial_s_entry_admits_the_team_s_scenario_account_alone() {
    let accepted = placed(&[RELEASE_HELPER]);
    let mut platform = accepted.platforms[&lab()].clone();
    let entry = &mut platform.agents[0];
    entry.serve.callers.clear();
    entry.serve.tenants_from.clear();
    entry.reach.model = None;
    entry.allocation.at_once = 1;
    entry.trial = Some(7);
    let mut files = accepted.files.clone();
    files.insert(
        "platform/lab/platform.yaml".into(),
        serde_saphyr::to_string(&platform).unwrap().into_bytes(),
    );
    let (trial, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    let tree = rendered(&trial);
    let config: ConfigMap =
        serde_json::from_value(only(&tree, "platform/lab/apps/growth/release-helper.yaml"))
            .unwrap();
    let text = config.data.unwrap()["agent.yaml"].clone();
    let file = AgentFile::read(&text).expect("the file the gate reads");
    assert_eq!(
        file.settings.callers,
        [tenir_record::agent::trial_caller(&Name::new("growth").unwrap()).unwrap()]
    );
    assert!(file.settings.tenants_from.is_empty());
    assert_eq!(file.settings.at_once, 1);
    assert_eq!(file.settings.versions[0].name.as_str(), "v4be1a3c5");
    // The team's driver and scenario account come with it.
    assert!(
        agent_paths(&tree)
            .iter()
            .any(|p| p.ends_with("system/tenir-runs-growth/session-driver.yaml")),
        "{:#?}",
        agent_paths(&tree)
    );
}

/// An accepted agent tried before it serves renders as the accepted agent
/// does, at its accepted size, with its reach and model, its template and
/// its routes, except that its one caller is the team's trial account, so
/// the session driver refuses every other caller on every route, and that it
/// is tried per session, as the trial's Job asks. Once the mark goes, the
/// same template serves the callers.
#[test]
fn an_agent_tried_before_it_serves_admits_the_team_s_trial_account_alone() {
    let accepted = placed(&[RELEASE_HELPER]);
    let serving_tree = rendered(&accepted);
    let file_of = |tree: &Generated| {
        let config: ConfigMap =
            serde_json::from_value(only(tree, "platform/lab/apps/growth/release-helper.yaml"))
                .unwrap();
        AgentFile::read(&config.data.unwrap()["agent.yaml"]).expect("the file the gate reads")
    };
    let serving = file_of(&serving_tree);
    let mut platform = accepted.platforms[&lab()].clone();
    platform.agents[0].trying = true;
    platform.agents[0].serve.per = tenir_record::agent::Per::Tenant;
    let mut files = accepted.files.clone();
    files.insert(
        "platform/lab/platform.yaml".into(),
        serde_saphyr::to_string(&platform).unwrap().into_bytes(),
    );
    let (tried, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    let tree = rendered(&tried);
    let file = file_of(&tree);
    assert_eq!(
        file.settings.callers,
        [tenir_record::agent::trial_caller(&Name::new("growth").unwrap()).unwrap()]
    );
    assert!(file.settings.tenants_from.is_empty());
    assert_eq!(file.settings.per, tenir_record::agent::Per::Session);
    // Its size, its reach and its model, its template and its egress are
    // the accepted agent's.
    assert_eq!(file.settings.at_once, serving.settings.at_once);
    assert_eq!(file.templates, serving.templates);
    assert_eq!(file.egress, serving.egress);
    assert!(!serving.settings.callers.is_empty());
    assert!(
        !serving
            .settings
            .callers
            .contains(&tenir_record::agent::trial_caller(&Name::new("growth").unwrap()).unwrap())
    );
    // Its routes at the door are the serving agent's.
    for (path, bytes) in &serving_tree.files {
        if path
            .to_string()
            .starts_with("platform/lab/system/tenir-door/")
        {
            assert_eq!(tree.files.get(path), Some(bytes), "{path}");
        }
    }
}

/// The keeper's right to create Jobs in a team's runs namespace comes with
/// its guard, in the same file: an admission policy that fails closed, on
/// that namespace's Jobs, for the keeper's account alone, which admits only
/// the trial's own Job (the trial account, no token of its own, Tenir's
/// image, nothing mounted but the door's token and trust bundle, no label of
/// Agent Substrate's) and lets the keeper delete only that Job; and its
/// binding, which denies what the policy refuses.
#[test]
fn the_keeper_s_right_in_a_team_s_namespace_comes_with_its_guard() {
    use k8s_openapi::api::admissionregistration::v1::{
        ValidatingAdmissionPolicy, ValidatingAdmissionPolicyBinding,
    };
    let tree = rendered(&placed(&[RELEASE_HELPER]));
    let in_scenario = objects(&tree, "platform/lab/system/tenir-runs-growth/scenario.yaml");
    let policy: ValidatingAdmissionPolicy = typed(object(
        &in_scenario,
        "ValidatingAdmissionPolicy",
        "tenir-keeper-trial-growth",
    ));
    let spec = policy.spec.unwrap();
    assert_eq!(spec.failure_policy.as_deref(), Some("Fail"));
    let constraints = spec.match_constraints.unwrap();
    let selector = constraints
        .namespace_selector
        .unwrap()
        .match_labels
        .unwrap();
    assert_eq!(selector["kubernetes.io/metadata.name"], "tenir-runs-growth");
    let rules = constraints.resource_rules.unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(
        rules[0].resources.as_deref(),
        Some(&["jobs".to_owned()][..])
    );
    assert_eq!(
        rules[0].operations.as_deref(),
        Some(
            &[
                "CREATE".to_owned(),
                "UPDATE".to_owned(),
                "DELETE".to_owned()
            ][..]
        )
    );
    let conditions = spec.match_conditions.unwrap();
    assert_eq!(
        conditions[0].expression,
        "request.userInfo.username == 'system:serviceaccount:tenir-system:tenir-keeper'"
    );
    let expressions: Vec<String> = spec
        .validations
        .unwrap()
        .into_iter()
        .map(|v| v.expression)
        .collect();
    let all = expressions.join("\n");
    for needed in [
        "serviceAccountName == 'tenir-trial'",
        "!has(c.command) && !has(c.workingDir)",
        "(size(object.spec.template.spec.containers[0].args) == 7 || (size(object.spec.template.spec.containers[0].args) == 8 && object.spec.template.spec.containers[0].args[7] == '--per-tenant'))",
        "args[2].matches('^https://agents[.]tenir-door[.]svc/growth/",
        "!has(c.lifecycle) && !has(c.livenessProbe) && !has(c.readinessProbe) && !has(c.startupProbe)",
        "restartPolicy == 'Never'",
        "object.spec.backoffLimit == 0",
        "object.spec.activeDeadlineSeconds <= 180",
        "object.spec.manualSelector == false",
        "!has(object.spec.template.spec.nodeName) && !has(object.spec.template.spec.tolerations)",
        "s.serviceAccountToken.expirationSeconds <= 3600",
        "s.clusterTrustBundle.signerName == 'servicedns.podcert.ate.dev/identity' && !has(s.clusterTrustBundle.name)",
        "!has(object.spec.template.spec.hostAliases) && !has(object.spec.template.spec.dnsConfig)",
        "!has(object.spec.template.spec.nodeSelector) && !has(object.spec.template.spec.affinity)",
        "object.spec.template.spec.securityContext.runAsUser == 10001",
        "!has(object.spec.managedBy) && (!has(object.spec.suspend) || object.spec.suspend == false) && !has(object.spec.podFailurePolicy)",
        "!has(c.ports)",
        "c.securityContext.allowPrivilegeEscalation == false",
        "!has(c.securityContext.runAsUser) && !has(c.securityContext.runAsGroup) && !has(c.securityContext.runAsNonRoot) && !has(c.securityContext.seccompProfile)",
        "!k.contains('ate.dev') && !(k == 'app.kubernetes.io/name'",
        "labels.all(k, k in [",
        "automountServiceAccountToken == false",
        "size(object.spec.template.spec.containers) == 1",
        "c.image == 'ghcr.io/tenir-dev/tenir:",
        "!has(c.env) && !has(c.envFrom)",
        "!has(s.secret)",
        "s.serviceAccountToken.audience == 'https://agents.tenir-door.svc'",
        "oldObject.metadata.labels['tenir.dev/job'] == 'agent-trial'",
    ] {
        assert!(all.contains(needed), "{needed} in {all}");
    }
    // Every rule of a create holds for a delete, and the delete's own rule
    // for a create, so each rule reads one of the two.
    for expression in &expressions {
        assert!(
            expression.starts_with("request.operation == 'DELETE' || ")
                || expression.starts_with("request.operation != 'DELETE' || ("),
            "{expression}"
        );
    }
    let binding: ValidatingAdmissionPolicyBinding = typed(object(
        &in_scenario,
        "ValidatingAdmissionPolicyBinding",
        "tenir-keeper-trial-growth",
    ));
    let spec = binding.spec;
    assert_eq!(spec.policy_name, "tenir-keeper-trial-growth");
    assert_eq!(spec.validation_actions, ["Deny"]);
}

/// The keeper's right never comes before its guard: the Role and its
/// binding are in a sync wave after the policy and its binding, so a
/// cluster that does not take the policy never applies the right.
#[test]
fn the_keeper_s_right_is_applied_after_its_guard() {
    let tree = rendered(&placed(&[RELEASE_HELPER]));
    let wave = |file: &str, kind: &str| -> u64 {
        objects(&tree, file)
            .iter()
            .find(|o| o["kind"] == kind)
            .and_then(|o| o["metadata"]["annotations"]["argocd.argoproj.io/sync-wave"].as_str())
            .unwrap_or_else(|| panic!("{kind} in {file} has no wave"))
            .parse()
            .unwrap()
    };
    let guard = "platform/lab/system/tenir-runs-growth/scenario.yaml";
    let right = "platform/lab/system/tenir-runs-growth/keeper-trial.yaml";
    let policy = wave(guard, "ValidatingAdmissionPolicy");
    assert_eq!(wave(guard, "ValidatingAdmissionPolicyBinding"), policy);
    assert!(wave(right, "Role") > policy);
    assert!(wave(right, "RoleBinding") > policy);
}

/// The guard judges the keeper's Jobs in two shapes: a task's run, whose pod
/// runs as the tasks' run driver, is held to one rule, no label of Agent
/// Substrate's and none of the session driver's selector; every other Job
/// is held to the trial's rules, which a task's run skips.
#[test]
fn the_guard_holds_a_task_s_run_to_its_own_rule_and_every_other_job_to_the_trial_s() {
    use k8s_openapi::api::admissionregistration::v1::ValidatingAdmissionPolicy;
    let tree = rendered(&placed(&[RELEASE_HELPER]));
    let in_scenario = objects(&tree, "platform/lab/system/tenir-runs-growth/scenario.yaml");
    let policy: ValidatingAdmissionPolicy = typed(object(
        &in_scenario,
        "ValidatingAdmissionPolicy",
        "tenir-keeper-trial-growth",
    ));
    let run = "(has(object.spec.template.spec.serviceAccountName) && object.spec.template.spec.serviceAccountName == 'tenir-run-driver'";
    let validations = policy.spec.unwrap().validations.unwrap();
    let (runs, trials): (Vec<_>, Vec<_>) = validations
        .iter()
        .filter(|v| {
            v.expression
                .starts_with("request.operation == 'DELETE' || ")
        })
        .partition(|v| {
            v.expression
                .starts_with(&format!("request.operation == 'DELETE' || !{run}"))
        });
    assert_eq!(runs.len(), 1, "{runs:#?}");
    assert!(runs[0].expression.contains("!k.contains('ate.dev')"));
    assert!(runs[0].message.as_deref().unwrap().contains("a task's run"));
    assert_eq!(trials.len(), 8, "{trials:#?}");
    for rule in trials {
        assert!(
            rule.expression
                .starts_with(&format!("request.operation == 'DELETE' || {run}")),
            "{}",
            rule.expression
        );
    }
}
