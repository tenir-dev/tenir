// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The packs this release carries, rendered: golden tests of their steps.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tenir_packs::Index;
use tenir_packs::model::Claim;
use tenir_packs::render::{ArgoCd, Generated, render};
use tenir_record::platform::Parameter;
use tenir_record::{Name, RecordPath, Snapshot};
use tenir_substrate::Settings;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/packs")
}

fn everything(case: &str) -> Generated {
    let (record, errors) = Snapshot::from_dir(&fixtures().join(case)).expect("readable");
    assert!(errors.is_empty(), "{case}: {errors:#?}");
    let packs = Index::builtin().expect("the packs in packs/ load");
    render(&record, &Name::new("lab").unwrap(), &packs, &ArgoCd)
        .unwrap_or_else(|e| panic!("{case}: {e:#?}"))
}

/// The tree under `system/`, without the rebuild notes.
fn rendered(case: &str) -> Generated {
    let mut tree = everything(case);
    tree.files
        .retain(|path, _| !matches!(path, RecordPath::Rebuild { .. }));
    tree
}

fn paths(tree: &Generated) -> Vec<String> {
    tree.files.keys().map(ToString::to_string).collect()
}

/// The objects of one generated file.
fn objects(tree: &Generated, file: &str) -> Vec<Value> {
    let (_, bytes) = tree
        .files
        .iter()
        .find(|(path, _)| path.to_string() == file)
        .unwrap_or_else(|| panic!("{file} is not generated"));
    serde_saphyr::from_multiple(std::str::from_utf8(bytes).unwrap()).unwrap()
}

fn settings(tree: &Generated) -> (Settings, String) {
    let install = objects(tree, "platform/lab/system/agent-substrate/install.yaml");
    let document = install[0]["data"]["substrate-install.yaml"]
        .as_str()
        .unwrap();
    let hash =
        install[1]["spec"]["template"]["metadata"]["annotations"]["tenir.dev/settings-sha256"]
            .as_str()
            .unwrap()
            .to_owned();
    (
        Settings::parse(document).expect("the installer reads it"),
        hash,
    )
}

#[test]
fn agent_substrate_without_a_bucket() {
    insta::assert_snapshot!(rendered("agent-substrate/without-a-bucket").to_text());
}

/// The access Job's policy files as a ConfigMap holds them, and its script.
fn access(tree: &Generated) -> Vec<Value> {
    objects(
        tree,
        "platform/lab/system/agent-substrate/access-policy.yaml",
    )
}

#[test]
fn a_platform_without_agents_has_one_policy_and_its_one_command() {
    let tree = rendered("agent-substrate/s3");
    let documents = access(&tree);
    let data = documents[0]["data"].as_object().unwrap();
    assert_eq!(data.keys().collect::<Vec<_>>(), ["global.yaml"]);
    let policy: Value = serde_saphyr::from_str(data["global.yaml"].as_str().unwrap()).unwrap();
    assert_eq!(
        policy["bindings"],
        serde_json::json!([
            { "role": "owner", "members": ["user:system:serviceaccount:ax-system:ax-server"] },
        ]),
        "no viewer and no team"
    );
    let container = &documents[1]["spec"]["template"]["spec"]["containers"][0];
    assert_eq!(
        container["command"],
        serde_json::json!(["tenir-access-policy", "/policy/global.yaml", "--global"])
    );
    assert!(container.get("args").is_none(), "{container}");
}

#[test]
fn a_team_with_an_agent_gets_an_atespace_and_its_session_driver_as_editor() {
    let tree = rendered("agent-substrate/agents");
    let documents = access(&tree);
    let data = documents[0]["data"].as_object().unwrap();
    assert_eq!(
        data.keys().map(String::as_str).collect::<Vec<_>>(),
        ["global.yaml", "team-claims.yaml", "team-growth.yaml"]
    );
    let policy =
        |file: &str| -> Value { serde_saphyr::from_str(data[file].as_str().unwrap()).unwrap() };
    assert_eq!(
        policy("global.yaml")["bindings"],
        serde_json::json!([
            { "role": "owner", "members": ["user:system:serviceaccount:ax-system:ax-server"] },
            { "role": "viewer", "members": ["user:system:serviceaccount:tenir-system:tenir-keeper"] },
        ]),
        "the keeper reads all of Agent Substrate's state, and writes none"
    );
    for team in ["claims", "growth"] {
        assert_eq!(
            policy(&format!("team-{team}.yaml")),
            serde_json::json!({
                "metadata": { "name": "default" },
                "bindings": [{
                    "role": "editor",
                    "members": [format!("user:system:serviceaccount:tenir-runs-{team}:session-driver")],
                }],
            }),
            "the session driver is the one editor of {team}'s atespace"
        );
    }
    let job = &documents[1];
    let container = &job["spec"]["template"]["spec"]["containers"][0];
    assert_eq!(container["command"], serde_json::json!(["sh", "-ec"]));
    let script = container["args"][0].as_str().unwrap();
    assert!(
        script.starts_with("tenir-access-policy /policy/global.yaml --global\n"),
        "{script}"
    );
    assert!(
        script.contains("for team in claims growth; do\n"),
        "{script}"
    );
    // An atespace that exists is not made again, so a second run changes nothing.
    assert!(
        script.contains(
            "ate get atespace \"${team}\" > /dev/null 2>&1 || ate create atespace \"${team}\""
        ),
        "{script}"
    );
    assert!(
        script.contains("tenir-access-policy \"/policy/team-${team}.yaml\" -a \"${team}\""),
        "{script}"
    );
    // What the Job runs changes with what it writes, so a new team runs it again.
    let plain = access(&rendered("agent-substrate/s3"));
    assert_ne!(
        job["spec"]["template"]["metadata"]["annotations"]["tenir.dev/policy-sha256"],
        plain[1]["spec"]["template"]["metadata"]["annotations"]["tenir.dev/policy-sha256"]
    );
}

#[test]
fn a_platform_with_agents_only_has_no_owner_binding_to_write() {
    let tree = rendered("agent-substrate/agents-only");
    let documents = access(&tree);
    let data = documents[0]["data"].as_object().unwrap();
    let policy: Value = serde_saphyr::from_str(data["global.yaml"].as_str().unwrap()).unwrap();
    assert_eq!(
        policy["bindings"],
        serde_json::json!([
            { "role": "viewer", "members": ["user:system:serviceaccount:tenir-system:tenir-keeper"] },
        ]),
        "AX's server is not an owner of a platform that has no AX"
    );
    // Yet the installer and the access Job still have an owner to act as:
    // the installer's account is the install's bootstrap owner whatever
    // globalOwners says, and the access Job runs as that account. So the Job
    // still makes the team's atespace and writes its policy (register P8).
    let (install, _) = settings(&tree);
    assert_eq!(
        install.get("ateapi.authz.bootstrapOwners").as_deref(),
        Some("system:serviceaccount:tenir-install:agent-substrate-installer")
    );
    let job = &documents[1];
    assert_eq!(job["kind"], "Job");
    assert_eq!(
        job["spec"]["template"]["spec"]["serviceAccountName"],
        "agent-substrate-installer"
    );
    let script = job["spec"]["template"]["spec"]["containers"][0]["args"][0]
        .as_str()
        .unwrap();
    assert!(
        script.contains("ate create atespace \"${team}\""),
        "{script}"
    );
}

/// The Deployment of the door in a tree.
fn door_pods(tree: &Generated) -> Value {
    objects(tree, "platform/lab/system/door/door.yaml")
        .into_iter()
        .find(|o| o["kind"] == "Deployment")
        .expect("the door's Deployment")
}

#[test]
fn the_door_runs_agent_substrate_s_envoy_and_rolls_with_it() {
    let packs = Index::builtin().unwrap();
    let door = packs.get("door").unwrap();
    let substrate = packs.get("agent-substrate").unwrap();
    assert_eq!(
        door.images["envoy"], substrate.images["envoyDataplane"],
        "the door adds no pin of its own: it runs the image Agent Substrate's router and egress gateway run"
    );
    assert_eq!(door.pin.version(), substrate.pin.version());
    assert_eq!(door.rolls_with.as_deref(), Some("agent-substrate"));
    let tree = rendered("door");
    let deployment = door_pods(&tree);
    assert_eq!(deployment["spec"]["replicas"], 2);
    let pod = &deployment["spec"]["template"];
    assert_eq!(
        pod["metadata"]["annotations"]["tenir.dev/rolled-for"], "agent-substrate v1.0.1",
        "a Deployment's pod template carries the release in its metadata"
    );
    assert!(
        pod.get("annotations").is_none(),
        "not beside the pod's spec, where a Deployment has no such field"
    );
    assert_eq!(pod["spec"]["serviceAccountName"], "door");
    let container = &pod["spec"]["containers"][0];
    assert_eq!(
        container["image"].as_str().unwrap(),
        substrate.images["envoyDataplane"].as_str()
    );
    assert_eq!(
        container["command"],
        serde_json::json!([
            "/usr/local/bin/envoy",
            "-c",
            "/etc/door/bootstrap.yaml",
            "--log-level",
            "info",
            "--concurrency",
            tenir_packs::render::door::WORKERS.to_string(),
            "--drain-strategy",
            "immediate",
        ]),
        "Envoy's workers are the render's number, not the node's cores, and a drain tells every connection at once"
    );
    assert_eq!(
        container["resources"]["requests"]["cpu"], "100m",
        "one worker fits the pod's request of CPU"
    );
    let signers: Vec<&str> = pod["spec"]["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|v| v["projected"]["sources"].as_array().into_iter().flatten())
        .filter_map(|s| {
            s["podCertificate"]["signerName"]
                .as_str()
                .or_else(|| s["clusterTrustBundle"]["signerName"].as_str())
        })
        .collect();
    assert_eq!(
        signers,
        [
            "servicedns.podcert.ate.dev/identity",
            "podidentity.podcert.ate.dev/identity",
            "servicedns.podcert.ate.dev/identity"
        ],
        "a serving certificate, an identity towards the router, and the trust bundle"
    );
    let service = objects(&tree, "platform/lab/system/door/door.yaml")
        .into_iter()
        .find(|o| o["kind"] == "Service")
        .unwrap();
    assert_eq!(service["metadata"]["name"], "agents");
    assert_eq!(service["metadata"]["namespace"], "tenir-door");
    assert_eq!(service["spec"]["ports"][0]["port"], 443);
    assert_eq!(service["spec"]["ports"][0]["targetPort"], 8443);
    let account = objects(&tree, "platform/lab/system/door/door.yaml")
        .into_iter()
        .find(|o| o["kind"] == "ServiceAccount")
        .unwrap();
    assert_eq!(account["metadata"]["name"], "door");
}

#[test]
fn the_door_s_files_hold_a_route_for_each_agent() {
    let tree = rendered("door");
    let config = objects(&tree, "platform/lab/system/door/config.yaml");
    assert_eq!(config[0]["metadata"]["name"], "door-config");
    let data = config[0]["data"].as_object().unwrap();
    assert_eq!(
        data.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "bootstrap.yaml",
            "cds.yaml",
            "lds.yaml",
            "rds.yaml",
            "routes-version",
            "sds-client.yaml",
            "sds-serving.yaml"
        ]
    );
    let routes: Value = serde_saphyr::from_str(data["rds.yaml"].as_str().unwrap()).unwrap();
    // The status listener's routes first, which need its own header; then
    // the agents'.
    let all = routes["resources"][0]["virtual_hosts"][0]["routes"]
        .as_array()
        .unwrap();
    assert!(all[..5].iter().all(|r| r["match"]["headers"].is_array()));
    let list: Vec<Value> = all[5..].to_vec();
    let version = data["routes-version"].as_str().unwrap().trim();
    assert_eq!(all[0]["match"]["path"], format!("/routes/{version}"));
    // Each agent's serving route, and its candidate and reserved routes
    // before it, which match by pattern.
    let serving: Vec<&Value> = list
        .iter()
        .filter(|r| r["match"]["prefix"].is_string())
        .collect();
    assert!(list.iter().all(|r| r["match"].get("headers").is_none()));
    let prefixes: Vec<&str> = serving
        .iter()
        .map(|r| r["match"]["prefix"].as_str().unwrap())
        .collect();
    assert_eq!(
        prefixes,
        ["/claims/triage-helper/", "/growth/release-helper/", "/"]
    );
    assert_eq!(serving[0]["route"]["timeout"], "30s");
    assert_eq!(serving[1]["route"]["timeout"], "120s");
    assert_eq!(list.len(), 2 * 6 + 1);
    let candidates: Vec<&str> = list
        .iter()
        .filter(|r| r["route"]["regex_rewrite"].is_object())
        .map(|r| r["match"]["safe_regex"]["regex"].as_str().unwrap())
        .collect();
    assert_eq!(
        candidates,
        [
            "/claims/triage-helper/_candidate/[a-z0-9]([a-z0-9-]*[a-z0-9])?/.*",
            "/growth/release-helper/_candidate/[a-z0-9]([a-z0-9-]*[a-z0-9])?/.*"
        ]
    );
    // Who may reach the door: Agent Substrate's namespace, the teams' runs and
    // the pods that agents name.
    let policy = objects(&tree, "platform/lab/system/door/network-policy.yaml");
    let namespaces: Vec<&str> = policy[0]["spec"]["ingress"][0]["from"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            f["namespaceSelector"]["matchLabels"]["kubernetes.io/metadata.name"]
                .as_str()
                .unwrap()
        })
        .collect();
    assert_eq!(
        namespaces,
        [
            "ate-system",
            "helpdesk",
            "tenir-runs-claims",
            "tenir-runs-growth"
        ]
    );
    assert_eq!(
        policy[0]["spec"]["policyTypes"],
        serde_json::json!(["Ingress"])
    );
    // And the keeper's namespace, to the status listener alone.
    let ingress = policy[0]["spec"]["ingress"].as_array().unwrap();
    assert_eq!(ingress.len(), 2);
    assert_eq!(
        ingress[1],
        serde_json::json!({
            "from": [{ "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "tenir-system" } } }],
            "ports": [{ "protocol": "TCP", "port": 8090 }],
        })
    );
}

#[test]
fn a_door_with_no_agent_admits_only_the_keeper_to_its_status_and_answers_404_to_every_path() {
    let tree = rendered("door-without-agents");
    let policy = objects(&tree, "platform/lab/system/door/network-policy.yaml");
    assert_eq!(
        policy[0]["spec"]["ingress"],
        serde_json::json!([{
            "from": [{ "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "tenir-system" } } }],
            "ports": [{ "protocol": "TCP", "port": 8090 }],
        }]),
        "no pod reaches the door's own port; the keeper reaches its status"
    );
    let config = objects(&tree, "platform/lab/system/door/config.yaml");
    let routes: Value =
        serde_saphyr::from_str(config[0]["data"]["rds.yaml"].as_str().unwrap()).unwrap();
    let list: Vec<&Value> = routes["resources"][0]["virtual_hosts"][0]["routes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["match"].get("headers").is_none())
        .collect();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["direct_response"]["status"], 404);
    // The parameter names the API server's issuer.
    let listeners: Value =
        serde_saphyr::from_str(config[0]["data"]["lds.yaml"].as_str().unwrap()).unwrap();
    let jwt =
        listeners["resources"][0]["filter_chains"][0]["filters"][0]["typed_config"]["http_filters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["name"] == "envoy.filters.http.jwt_authn")
            .unwrap();
    assert_eq!(
        jwt["typed_config"]["providers"]["kubernetes"]["issuer"],
        "https://container.googleapis.com/v1/projects/acme/locations/europe-west1/clusters/lab"
    );
}

/// The door's namespace is fixed: the host, the tokens'
/// audience, the router's identity and the egress rule all name it, so the
/// renderer refuses a door that sets one. The test sets the parameter on the
/// record in memory, as a platform file would, and renders.
#[test]
fn a_platform_file_cannot_set_the_door_s_namespace() {
    let case = "door-without-agents";
    let (mut record, errors) = Snapshot::from_dir(&fixtures().join(case)).expect("readable");
    assert!(errors.is_empty(), "{case}: {errors:#?}");
    let lab = Name::new("lab").unwrap();
    let door = record
        .platforms
        .get_mut(&lab)
        .unwrap()
        .components
        .iter_mut()
        .find(|c| c.pack.as_str() == "door")
        .unwrap();
    assert!(!door.parameters.contains_key("namespace"));
    door.parameters
        .insert("namespace".into(), Parameter::Text("elsewhere".into()));
    let packs = Index::builtin().expect("the packs in packs/ load");
    let refused = render(&record, &lab, &packs, &ArgoCd)
        .expect_err("a door with a namespace of its own is refused");
    let text = format!("{refused:#?}");
    assert!(
        text.contains("parameters.namespace: is not one of the door pack's parameters"),
        "{text}"
    );
    assert_eq!(tenir_packs::render::door::NAMESPACE, "tenir-door");
}

#[test]
fn the_key_relay_holds_the_account_s_token_and_envoy_holds_the_door_s_identity() {
    use tenir_packs::render::door;
    let tree = rendered("door");
    let deployment = door_pods(&tree);
    let pod = &deployment["spec"]["template"]["spec"];
    assert_eq!(
        pod["automountServiceAccountToken"], false,
        "no container gets the token unless it mounts it"
    );
    let containers = pod["containers"].as_array().unwrap();
    let names: Vec<&str> = containers
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["envoy"]);
    // The key relay is a sidecar: an init container that restarts always,
    // which starts before Envoy and which the kubelet stops after Envoy has
    // exited, however long Envoy's stop takes.
    let sidecars = pod["initContainers"].as_array().unwrap();
    assert_eq!(sidecars.len(), 1);
    assert_eq!(sidecars[0]["name"], "key-relay");
    assert_eq!(sidecars[0]["restartPolicy"], "Always");
    let mounts = |c: &Value| -> Vec<(String, String)> {
        c["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                if m["name"] != "admin" {
                    assert_eq!(m["readOnly"], true, "{m}");
                }
                (
                    m["name"].as_str().unwrap().to_owned(),
                    m["mountPath"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    let (envoy, relay) = (&containers[0], &sidecars[0]);
    let envoy_mounts: Vec<String> = mounts(envoy).into_iter().map(|(n, _)| n).collect();
    assert_eq!(
        envoy_mounts,
        ["config", "serving", "client", "servicedns-ca", "admin"],
        "Envoy has the door's certificates, its admin socket, and no token"
    );
    let admin = pod["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "admin")
        .unwrap();
    assert_eq!(admin["emptyDir"], serde_json::json!({}));
    assert_eq!(
        mounts(envoy).last().unwrap().1,
        std::path::Path::new(door::ADMIN_SOCKET)
            .parent()
            .unwrap()
            .to_str()
            .unwrap(),
        "Envoy's admin socket is in it"
    );
    assert_eq!(
        mounts(relay),
        [(
            "api-token".to_owned(),
            "/var/run/secrets/kubernetes.io/serviceaccount".to_owned()
        )],
        "the relay has the account's token and nothing else: no client certificate, no serving key"
    );
    let volume = pod["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "api-token")
        .unwrap();
    let sources = volume["projected"]["sources"].as_array().unwrap();
    assert_eq!(sources[0]["serviceAccountToken"]["path"], "token");
    assert!(
        sources[0]["serviceAccountToken"].get("audience").is_none(),
        "the API server's own audience"
    );
    assert_eq!(sources[1]["configMap"]["name"], "kube-root-ca.crt");
    assert_eq!(sources.len(), 2);
    // The relay needs no wait of its own: as a sidecar it is stopped after
    // Envoy.
    assert!(relay.get("lifecycle").is_none(), "{relay}");
    // The door's stop: Envoy drains every connection at once, and
    // its pre-stop, the render's command, waits for the requests in flight
    // within the grace period.
    let command: Vec<&str> = envoy["command"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert!(
        command.ends_with(&["--drain-strategy", "immediate"]),
        "{command:?}"
    );
    assert_eq!(
        envoy["lifecycle"]["preStop"]["exec"]["command"],
        serde_json::json!(door::stop_command())
    );
    let script = &door::stop_command()[2];
    for part in [
        "/dev/tcp/127.0.0.1/8082",
        "ask POST /drain",
        "sleep 10\n",
        "-lt 315 ]",
        "ask GET /active",
        "http.door.downstream_rq_active:*",
        // Each read of the stop listener is bounded, and none goes past
        // the bound; no drain is the old fixed wait, and an end.
        "until=$((SECONDS + 5))",
        "until=315",
        "read -r -t \"$left\"",
        "*) sleep 10; exit 0 ;;",
        "= \"200 0\" ] && exit 0",
    ] {
        assert!(script.contains(part), "{part}: {script}");
    }
    assert_eq!(door::STOP_ASK_SECONDS, 5);
    let grace = pod["terminationGracePeriodSeconds"].as_u64().unwrap();
    assert_eq!(grace, door::STOP_GRACE_SECONDS);
    assert_eq!(
        (door::STOP_LEAST_SECONDS, door::STOP_MOST_SECONDS, grace),
        (10, 315, 330),
        "the numbers the template's comments and the reference give"
    );
    const {
        assert!(
            door::STOP_MOST_SECONDS
                >= door::STOP_LEAST_SECONDS + tenir_record::agent::ANSWER_LIMIT_SECONDS,
            "a request that reached the pod in its least wait and takes the longest answer time finishes"
        );
    }
    // The relay runs Tenir's own image, as the keeper runs it: with no
    // `tenir` component in this record, the release whose packs render.
    let packs = Index::builtin().unwrap();
    let release = packs
        .get("tenir")
        .unwrap()
        .pin
        .version()
        .trim_start_matches('v')
        .to_owned();
    assert_eq!(relay["image"], format!("ghcr.io/tenir-dev/tenir:{release}"));
    assert!(
        packs
            .get("door")
            .unwrap()
            .parameters
            .iter()
            .all(|p| p.name != "tenirImage"),
        "no stored copy of the image to go stale"
    );
    assert!(
        relay.get("command").is_none(),
        "the image's entrypoint, tenir"
    );
    let args: Vec<&str> = relay["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert_eq!(
        args,
        door::key_relay_args("https://kubernetes.default.svc.cluster.local")
    );
    assert!(relay.get("ports").is_none(), "it listens on loopback alone");
    assert_eq!(relay["securityContext"]["readOnlyRootFilesystem"], true);
    // Ready means Envoy serves: Envoy answers its own probe, and no issuer
    // decides it. The relay has no probe.
    let probe = &envoy["readinessProbe"]["httpGet"];
    assert_eq!(probe["path"], door::READY_PATH);
    assert_eq!(probe["port"], u64::from(door::READY_PORT));
    assert!(relay.get("readinessProbe").is_none());
    // The pack proves its steps with every check it has: the pull Secret
    // that the user makes, ready, the routes held, and both issuers' keys.
    let pack = packs.get("door").unwrap();
    let ids: Vec<&str> = pack.checks.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids,
        ["pull-secret", "ready", "routes", "pod-keys", "actor-keys"]
    );
    for step in pack.steps.install.iter().chain(&pack.steps.upgrade) {
        assert_eq!(
            step.checks.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
            ids
        );
    }
    let component: tenir_record::platform::Component =
        serde_saphyr::from_str("name: door\npack: door\nversion: v1.0.1\nreason: x\n").unwrap();
    let checks = tenir_packs::render::checks(&Name::new("lab").unwrap(), &component, pack).unwrap();
    assert_eq!(
        serde_json::to_value(&checks[0].check).unwrap(),
        serde_json::json!({ "pullSecretMade": {
            "namespace": "tenir-door",
            "serviceAccount": "door",
            "container": "key-relay",
        } })
    );
    // The container the check reads is the key relay's, which runs Tenir's
    // image; Envoy's is not read.
    let template = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packs/door/templates/door.yaml"),
    )
    .unwrap();
    assert!(
        template.contains("- name: key-relay\n          image: {{ door.relayImage }}"),
        "{template}"
    );
    assert_eq!(
        serde_json::to_value(&checks[2].check).unwrap(),
        serde_json::json!({ "routesHeld": {
            "namespace": "tenir-door",
            "service": door::STATUS_SERVICE,
            "port": door::STATUS_PORT,
            "path": door::STATUS_ROUTES,
            "loaded": door::STATUS_LOADED,
            "configMap": "door-config",
            "key": door::ROUTES_VERSION_KEY,
        } })
    );
    for (check, path) in [
        (&checks[3], door::STATUS_POD_KEYS),
        (&checks[4], door::STATUS_ACTOR_KEYS),
    ] {
        assert_eq!(
            serde_json::to_value(&check.check).unwrap(),
            serde_json::json!({ "http": {
                "namespace": "tenir-door",
                "service": door::STATUS_SERVICE,
                "port": door::STATUS_PORT,
                "path": path,
            } })
        );
    }
    // The readiness listener is on no Service; the status listener is on
    // its own, and the network policy admits the keeper's namespace alone
    // to it.
    let services: Vec<Value> = objects(&tree, "platform/lab/system/door/door.yaml")
        .into_iter()
        .filter(|o| o["kind"] == "Service")
        .collect();
    assert_eq!(services.len(), 2);
    assert_eq!(services[0]["metadata"]["name"], "agents");
    assert_eq!(
        services[0]["spec"]["ports"],
        serde_json::json!([{ "name": "https", "port": 443, "targetPort": 8443 }])
    );
    assert_eq!(services[1]["metadata"]["name"], door::STATUS_SERVICE);
    assert_eq!(
        services[1]["spec"]["ports"],
        serde_json::json!([{ "name": "status", "port": door::STATUS_PORT, "targetPort": door::STATUS_PORT }])
    );
    let policy = objects(&tree, "platform/lab/system/door/network-policy.yaml");
    assert_eq!(
        policy[0]["spec"]["ingress"][0]["ports"],
        serde_json::json!([{ "protocol": "TCP", "port": 8443 }])
    );
    assert_eq!(
        policy[0]["spec"]["ingress"][1]["ports"],
        serde_json::json!([{ "protocol": "TCP", "port": 8090 }])
    );
}

#[test]
fn the_door_s_tree_is_the_same_every_time() {
    let door = |case: &str| -> Vec<(String, Vec<u8>)> {
        rendered(case)
            .files
            .into_iter()
            .filter(|(path, _)| path.to_string().contains("/system/door/"))
            .map(|(path, bytes)| (path.to_string(), bytes))
            .collect()
    };
    assert_eq!(door("door"), door("door"));
    let paths: Vec<String> = door("door").into_iter().map(|(p, _)| p).collect();
    assert_eq!(
        paths,
        [
            "platform/lab/system/door/config.yaml",
            "platform/lab/system/door/door.yaml",
            "platform/lab/system/door/namespace.yaml",
            "platform/lab/system/door/network-policy.yaml"
        ]
    );
}

#[test]
fn the_door_with_two_agents() {
    let tree = rendered("door");
    let text: String = tree
        .files
        .iter()
        .filter(|(path, _)| path.to_string().contains("/system/door/"))
        .map(|(path, bytes)| format!("=== {path}\n{}", String::from_utf8_lossy(bytes)))
        .collect();
    insta::assert_snapshot!(text);
}

#[test]
fn agent_substrate_with_s3_snapshots() {
    let tree = rendered("agent-substrate/s3");
    let (settings, _) = settings(&tree);
    assert_eq!(
        settings.get("storage.bucketName").as_deref(),
        Some("acme-ate-snapshots")
    );
    assert_eq!(
        settings.get("storage.snapshotLocation").as_deref(),
        Some("s3://acme-ate-snapshots/")
    );
    assert_eq!(settings.get("storage.transferGSAName"), None);
    assert_eq!(settings.get("kindCluster.enabled"), None, "no kind profile");
    // The ConfigMap both object-store sidecars read, for the installer to
    // apply in its own namespace, and the credential provider's host paths.
    let install = objects(&tree, "platform/lab/system/agent-substrate/install.yaml");
    let data = &install[0]["data"];
    let store: Value =
        serde_saphyr::from_str(data["snapshot-store.yaml"].as_str().unwrap()).unwrap();
    assert_eq!(store["kind"], "ConfigMap");
    assert_eq!(store["metadata"]["name"], "ate-snapshot-store");
    assert_eq!(store["metadata"]["namespace"], "ate-system");
    assert_eq!(
        store["data"],
        serde_json::json!({
            "ATE_STORAGE_BACKEND": "s3",
            "AWS_ENDPOINT_URL": "https://fsn1.your-objectstorage.com",
            "AWS_REGION": "fsn1",
            "AWS_S3_USE_PATH_STYLE": "true",
        })
    );
    assert_eq!(
        data["image-credential-provider-config"],
        "/etc/kubelet/credential-providers.yaml"
    );
    assert_eq!(
        data["image-credential-provider-bin-dir"],
        "/usr/libexec/kubelet-plugins"
    );
    insta::assert_snapshot!(tree.to_text());
}

/// Agent Substrate's own settings and its plugin's environment, passed on
/// as the charter gives them, and the Secret the charter names.
#[test]
fn agent_substrate_passes_the_settings_on() {
    let tree = rendered("agent-substrate/settings");
    let (settings, _) = settings(&tree);
    assert_eq!(
        settings.get("storage.snapshotLocation").as_deref(),
        Some("s3://acme-snapshots/")
    );
    assert_eq!(
        settings.get("storage.bucketName").as_deref(),
        Some("acme-snapshots")
    );
    let install = objects(&tree, "platform/lab/system/agent-substrate/install.yaml");
    let data = &install[0]["data"];
    let store: Value =
        serde_saphyr::from_str(data["snapshot-store.yaml"].as_str().unwrap()).unwrap();
    assert_eq!(store["metadata"]["name"], "ate-snapshot-store");
    assert_eq!(
        store["data"],
        serde_json::json!({
            "ATE_STORAGE_BACKEND": "s3",
            "AWS_ENDPOINT_URL": "https://objects.example.com",
            "AWS_REGION": "us-east-1",
            "AWS_S3_USE_PATH_STYLE": "true",
        })
    );
    assert_eq!(data["snapshot-store-secret"], "acme-snapshot-keys");
    insta::assert_snapshot!(tree.to_text());
}

/// On GCS, the settings alone: the plugin's environment is empty, so that
/// its default backend serves and none of an earlier store's stays, and no
/// Secret is read.
#[test]
fn agent_substrate_on_gcs_takes_the_settings_alone() {
    let tree = rendered("agent-substrate/gcs");
    let (settings, _) = settings(&tree);
    for (key, value) in [
        ("storage.snapshotLocation", "gs://acme-snapshots/"),
        ("storage.bucketName", "acme-snapshots"),
        ("storage.transferGSAName", "ate-snapshot-transfer"),
        ("gcp.projectID", "acme-ai"),
    ] {
        assert_eq!(settings.get(key).as_deref(), Some(value), "{key}");
    }
    let install = objects(&tree, "platform/lab/system/agent-substrate/install.yaml");
    let data = &install[0]["data"];
    let store: Value =
        serde_saphyr::from_str(data["snapshot-store.yaml"].as_str().unwrap()).unwrap();
    assert_eq!(store["data"], serde_json::json!({}));
    assert_eq!(data["snapshot-store-secret"], "");
}

/// A value passed on writes no YAML, and a map stands only where the pack
/// takes one.
#[test]
fn a_setting_passed_on_writes_no_yaml() {
    let refused = |change: &dyn Fn(&mut BTreeMap<String, Parameter>)| {
        let (mut record, errors) =
            Snapshot::from_dir(&fixtures().join("agent-substrate/settings")).expect("readable");
        assert!(errors.is_empty(), "{errors:#?}");
        let lab = Name::new("lab").unwrap();
        let component = record
            .platforms
            .get_mut(&lab)
            .unwrap()
            .components
            .iter_mut()
            .find(|c| c.name.as_str() == "agent-substrate")
            .unwrap();
        change(&mut component.parameters);
        let packs = Index::builtin().unwrap();
        render(&record, &lab, &packs, &ArgoCd)
            .expect_err("refused")
            .iter()
            .map(|e| e.message.clone())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let why = refused(&|p| {
        p.insert(
            "snapshotPlugin".into(),
            Parameter::Map(BTreeMap::from([(
                "AWS_REGION".into(),
                "us-east-1\nkind: Secret".into(),
            )])),
        );
    });
    assert!(
        why.contains("parameters.snapshotPlugin.AWS_REGION: holds a line break"),
        "{why}"
    );
    let why = refused(&|p| {
        p.insert(
            "snapshotSettings".into(),
            Parameter::Map(BTreeMap::from([(
                "storage.snapshotLocation: x\nkind".into(),
                "s3://a/".into(),
            )])),
        );
    });
    assert!(
        why.contains("is not one of Agent Substrate's storage settings"),
        "{why}"
    );
    // A platform change cannot name an installer setting that decides what
    // runs or who may reach it: the settings are the storage group alone.
    for key in [
        "images.repo",
        "ateapi.authz.bootstrapOwners",
        "ateapi.postgres.readWrite.connectionString",
        "storage",
    ] {
        let why = refused(&|p| {
            p.insert(
                "snapshotSettings".into(),
                Parameter::Map(BTreeMap::from([
                    ("storage.snapshotLocation".into(), "s3://a/".into()),
                    (key.into(), "evil.example/x".into()),
                ])),
            );
        });
        assert!(
            why.contains(&format!(
                "parameters.snapshotSettings.{key}: is not one of Agent Substrate's storage settings"
            )),
            "{key}: {why}"
        );
    }
    for value in [
        "s3://a/\nimages.repo: evil.example/x",
        "s3://a/\" images.repo: x",
    ] {
        let why = refused(&|p| {
            p.insert(
                "snapshotSettings".into(),
                Parameter::Map(BTreeMap::from([(
                    "storage.snapshotLocation".into(),
                    value.into(),
                )])),
            );
        });
        assert!(
            why.contains(
                "parameters.snapshotSettings.storage.snapshotLocation: holds a line break"
            ),
            "{value:?}: {why}"
        );
    }
    for (name, words) in [
        ("AWS_SECRET_ACCESS_KEY", "looks like a credential"),
        ("AWS_ACCESS_KEY_ID", "looks like a credential"),
        ("AWS_SESSION_TOKEN", "looks like a credential"),
        ("LD_PRELOAD", "changes how the plugin's programs load"),
    ] {
        let why = refused(&|p| {
            p.insert(
                "snapshotPlugin".into(),
                Parameter::Map(BTreeMap::from([(name.into(), "x".into())])),
            );
        });
        assert!(
            why.contains(&format!("parameters.snapshotPlugin.{name}: {words}")),
            "{name}: {why}"
        );
    }
    let why = refused(&|p| {
        p.insert(
            "snapshotPlugin".into(),
            Parameter::Map(BTreeMap::from([("AWS-REGION".into(), "us-east-1".into())])),
        );
    });
    assert!(
        why.contains("parameters.snapshotPlugin.AWS-REGION: is not an environment variable's name"),
        "{why}"
    );
    let why = refused(&|p| {
        p.insert("snapshotSecret".into(), Parameter::Text("Acme_Keys".into()));
    });
    assert!(
        why.contains("parameters.snapshotSecret: \"Acme_Keys\" is not a name"),
        "{why}"
    );
    let why = refused(&|p| {
        p.insert(
            "rolloutTimeout".into(),
            Parameter::Map(BTreeMap::from([("a".into(), "b".into())])),
        );
    });
    assert!(
        why.contains("parameters.rolloutTimeout: is not a map"),
        "{why}"
    );
    let why = refused(&|p| {
        p.insert("snapshotSettings".into(), Parameter::Text("s3://a/".into()));
    });
    assert!(
        why.contains("parameters.snapshotSettings: is a map in the agent-substrate pack"),
        "{why}"
    );
}

/// A map's values are written as JSON strings, so an endpoint with a query
/// string passes as it is.
#[test]
fn a_query_string_passes_in_a_map_value() {
    let endpoint = "https://s3.example.com/acme?x-id=1&sig=a%2Fb#frag's";
    let tree = rendered_with("agent-substrate/settings", |p| {
        p.insert(
            "snapshotPlugin".into(),
            Parameter::Map(BTreeMap::from([(
                "AWS_ENDPOINT_URL".into(),
                endpoint.into(),
            )])),
        );
    });
    let install = objects(&tree, "platform/lab/system/agent-substrate/install.yaml");
    let store: Value =
        serde_saphyr::from_str(install[0]["data"]["snapshot-store.yaml"].as_str().unwrap())
            .unwrap();
    assert_eq!(store["data"]["AWS_ENDPOINT_URL"], endpoint);
}

/// A new install's Job is tried again. A platform that was installed without
/// the parameter keeps its Job byte for byte, since a changed Job runs again.
#[test]
fn a_new_install_s_job_is_tried_again_and_an_older_one_s_stays() {
    let path = "platform/lab/system/agent-substrate/install.yaml";
    let job = |case: &str| objects(&rendered(case), path)[1].clone();
    let new = job("agent-substrate/tries-again");
    assert_eq!(new["spec"]["backoffLimit"], 2);
    assert_eq!(new["spec"]["activeDeadlineSeconds"], 1500);
    assert_eq!(new["spec"]["podReplacementPolicy"], "Failed");
    let pod = &new["spec"]["template"]["spec"];
    assert_eq!(pod["restartPolicy"], "Never");
    assert_eq!(
        pod["containers"][0]["terminationMessagePolicy"],
        "FallbackToLogsOnError"
    );
    let older = job("agent-substrate/s3");
    let mut as_before = new;
    let spec = as_before["spec"].as_object_mut().unwrap();
    spec.remove("activeDeadlineSeconds");
    spec.remove("podReplacementPolicy");
    spec["backoffLimit"] = 0.into();
    spec["template"]["spec"]["containers"][0]
        .as_object_mut()
        .unwrap()
        .remove("terminationMessagePolicy");
    assert_eq!(
        older, as_before,
        "nothing else differs, the settings' digest too"
    );
}

/// The upgrade's Jobs that are safe to run again are tried again inside a
/// limit. The others are not: the certificates are the first to move, where a
/// stop is cheapest, the node agent's wait is an hour of its own, the API
/// server's first start changes the database, the backup is of the database
/// before that, and the uninstall deletes.
#[test]
fn only_the_jobs_that_are_safe_to_run_again_are_tried_again() {
    let packs = Index::builtin().unwrap();
    let template = |name: &str| {
        packs
            .file("agent-substrate", &format!("templates/{name}.yaml"))
            .unwrap()
    };
    for name in [
        "upgrade-controller",
        "upgrade-network",
        "upgrade-sandbox-config",
        "upgrade-rest",
    ] {
        let text = template(name);
        for line in [
            "  backoffLimit: 2\n",
            "  activeDeadlineSeconds: 1500\n",
            "  podReplacementPolicy: Failed\n",
            "      restartPolicy: Never\n",
            "          terminationMessagePolicy: FallbackToLogsOnError\n",
        ] {
            assert!(text.contains(line), "{name}: {line}");
        }
    }
    for name in [
        "upgrade-certificates",
        "upgrade-node-agent",
        "upgrade-backup",
        "upgrade-api-server",
        "uninstall",
    ] {
        let text = template(name);
        assert!(text.contains("  backoffLimit: 0\n"), "{name}");
        assert!(!text.contains("activeDeadlineSeconds"), "{name}");
    }
}

/// The default volume of Agent Substrate's database renders as it did
/// before the parameters: a platform installed then keeps its settings and
/// its Job byte for byte, since a changed Job runs again. The same holds
/// when `platform.yaml` names the defaults.
#[test]
fn the_default_database_volume_renders_as_before() {
    let before = rendered("agent-substrate/without-a-bucket");
    let named = rendered("agent-substrate/database-volume-as-before");
    assert_eq!(named.files, before.files);
    let install = objects(&before, "platform/lab/system/agent-substrate/install.yaml");
    assert!(install[0]["data"].get("database-volume-size").is_none());
    let (settings, _) = settings(&before);
    assert_eq!(settings.get("ateapi.postgres.storageClass"), None);
}

/// Another size goes to the installer's settings, for Tenir's installer
/// image to write into the database's volume claim
/// (`packs/agent-substrate/installer/tenir-manifests`, tested by
/// `tenir_render_test.go` when the image is built), and the StorageClass
/// to the installer's own setting. Both change the Job, through the
/// settings' digest.
#[test]
fn a_database_volume_reaches_the_installer_s_settings() {
    let tree = rendered("agent-substrate/database-volume");
    let install = objects(&tree, "platform/lab/system/agent-substrate/install.yaml");
    assert_eq!(install[0]["data"]["database-volume-size"], "100Gi");
    let (document, hash) = settings(&tree);
    assert_eq!(
        document.get("ateapi.postgres.storageClass").as_deref(),
        Some("standard-rwo")
    );
    assert_eq!(
        document.get("ateapi.authz.bootstrapOwners").as_deref(),
        Some("system:serviceaccount:tenir-install:agent-substrate-installer"),
        "the rest of ateapi stays"
    );
    assert!(document.problems().is_empty(), "{:?}", document.problems());
    let (_, before) = settings(&rendered("agent-substrate/without-a-bucket"));
    assert_ne!(hash, before, "the Job runs again with the new settings");

    // The size alone: the settings' document stays, and the digest moves.
    let size_alone = rendered_with("agent-substrate/without-a-bucket", |parameters| {
        parameters.insert("databaseVolumeSize".into(), Parameter::Text("50Gi".into()));
    });
    let install = objects(
        &size_alone,
        "platform/lab/system/agent-substrate/install.yaml",
    );
    assert_eq!(install[0]["data"]["database-volume-size"], "50Gi");
    let (document, hash) = settings(&size_alone);
    assert_eq!(
        document,
        settings(&rendered("agent-substrate/without-a-bucket")).0
    );
    assert_ne!(hash, before);
}

/// The tree under `system/` of `case`, with Agent Substrate's parameters
/// changed by `change`.
fn rendered_with(case: &str, change: impl Fn(&mut BTreeMap<String, Parameter>)) -> Generated {
    let (mut record, errors) = Snapshot::from_dir(&fixtures().join(case)).expect("readable");
    assert!(errors.is_empty(), "{case}: {errors:#?}");
    let lab = Name::new("lab").unwrap();
    let component = record
        .platforms
        .get_mut(&lab)
        .unwrap()
        .components
        .iter_mut()
        .find(|c| c.name.as_str() == "agent-substrate")
        .unwrap();
    change(&mut component.parameters);
    let packs = Index::builtin().expect("the packs in packs/ load");
    let mut tree =
        render(&record, &lab, &packs, &ArgoCd).unwrap_or_else(|e| panic!("{case}: {e:#?}"));
    tree.files
        .retain(|path, _| !matches!(path, RecordPath::Rebuild { .. }));
    tree
}

#[test]
fn without_a_bucket_nothing_names_a_store() {
    let tree = rendered("agent-substrate/without-a-bucket");
    let install = objects(&tree, "platform/lab/system/agent-substrate/install.yaml");
    let data = install[0]["data"].as_object().unwrap();
    assert_eq!(
        data.keys().collect::<Vec<_>>(),
        ["substrate-install.yaml"],
        "no snapshot store and no credential provider without the parameters"
    );
}

#[test]
fn an_install_renders_its_steps_in_order() {
    assert_eq!(
        paths(&rendered("agent-substrate/installing")),
        [
            "platform/lab/system/agent-substrate/install.yaml",
            "platform/lab/system/agent-substrate/installer-access.yaml",
        ]
    );
    let built = rendered("agent-substrate/without-a-bucket");
    let wave = |file: &str| {
        objects(&built, file)[0]["metadata"]["annotations"]["argocd.argoproj.io/sync-wave"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        [
            wave("platform/lab/system/agent-substrate/installer-access.yaml"),
            wave("platform/lab/system/agent-substrate/install.yaml"),
            wave("platform/lab/system/agent-substrate/access-policy.yaml"),
        ],
        ["0", "1", "2"]
    );
}

#[test]
fn the_settings_follow_the_installer_and_tenir_rules() {
    for case in ["agent-substrate/without-a-bucket", "agent-substrate/s3"] {
        let (settings, _) = settings(&rendered(case));
        assert!(
            settings.problems().is_empty(),
            "{case}: {:?}",
            settings.problems()
        );
        assert_eq!(
            settings.list("ateapi.authz.bootstrapOwners"),
            ["system:serviceaccount:tenir-install:agent-substrate-installer"]
        );
        assert_eq!(settings.list("ingressAllowedSPIFFEIDs").len(), 2, "{case}");
    }
}

#[test]
fn a_worker_pool_for_each_sizing_case() {
    for (case, replicas, cpu, memory) in [
        ("worker-pool/none", 1, "500m", "512Mi"),
        ("worker-pool/one", 4, "1", "2Gi"),
        ("worker-pool/several", 5, "2", "4Gi"),
    ] {
        let tree = rendered(case);
        let pool = &objects(&tree, "platform/lab/system/tenir-workers/workerpool.yaml")[0];
        assert_eq!(pool["spec"]["replicas"], replicas, "{case}");
        let resources = &pool["spec"]["template"]["resources"];
        for side in ["requests", "limits"] {
            assert_eq!(resources[side]["cpu"], cpu, "{case} {side}");
            assert_eq!(resources[side]["memory"], memory, "{case} {side}");
        }
        assert!(
            pool["spec"]["workerImage"]
                .as_str()
                .unwrap()
                .contains("@sha256:"),
            "{case}: the worker image is pinned by digest"
        );
    }
    insta::assert_snapshot!(rendered("worker-pool/several").to_text());
}

/// What a pool with a drain hook renders: the hook's objects, each as the Kubernetes kind it
/// claims, with the Job's pod template as Kubernetes wants it.
#[test]
fn a_pool_with_a_drain_hook_renders_objects_kubernetes_accepts() {
    use k8s_openapi::api::batch::v1::Job;
    use k8s_openapi::api::core::v1::{ConfigMap, ServiceAccount};
    use k8s_openapi::api::rbac::v1::{Role, RoleBinding};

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

    /// The object as its Kubernetes type, which must hold every field of
    /// it: the types drop a field they do not know when they parse, so the
    /// typed object is written back and every rendered field must be there,
    /// with its value. A field Kubernetes does not know, or one in the
    /// wrong place, fails here. (The type may add a required field a patch
    /// leaves out, such as a Deployment's empty `selector`.)
    fn typed<K: serde::de::DeserializeOwned + serde::Serialize>(found: &Value, what: &str) -> K {
        let typed: K = serde_json::from_value(found.clone())
            .unwrap_or_else(|e| panic!("{what} is not one: {e}"));
        let back = serde_json::to_value(&typed).unwrap();
        if let Some(at) = lost(&back, found, "") {
            panic!("{what}: its type does not know {at}, which Kubernetes would drop or refuse");
        }
        typed
    }

    fn kind<K: serde::de::DeserializeOwned + serde::Serialize>(
        objects: &[Value],
        name: &str,
        kind: &str,
    ) -> K {
        let found = objects
            .iter()
            .find(|o| o["kind"] == kind && o["metadata"]["name"] == name)
            .unwrap_or_else(|| panic!("no {kind} {name}"));
        typed(found, &format!("{kind} {name}"))
    }

    let tree = rendered("worker-pool/with-a-hook");
    insta::assert_snapshot!(tree.to_text());
    let objects = objects(&tree, "platform/lab/system/tenir-workers/workerpool.yaml");
    let kinds: Vec<&str> = objects
        .iter()
        .map(|o| o["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "WorkerPool",
            "ServiceAccount",
            "Role",
            "RoleBinding",
            "ConfigMap",
            "Job"
        ]
    );

    let _: ServiceAccount = kind(&objects, "tenir-workers-hook", "ServiceAccount");
    let _: RoleBinding = kind(&objects, "tenir-workers-hook", "RoleBinding");
    let role: Role = kind(&objects, "tenir-workers-hook", "Role");
    let rules = role.rules.unwrap_or_default();
    let patching: Vec<_> = rules
        .iter()
        .filter(|r| r.verbs.iter().any(|v| v == "patch"))
        .collect();
    assert_eq!(patching.len(), 1, "one rule may patch");
    assert_eq!(
        patching[0].resource_names.as_deref(),
        Some(&["tenir-workers".to_owned()][..]),
        "and only the pool's own Deployment"
    );
    assert_eq!(patching[0].verbs, ["patch"], "with that one verb");

    // The Job's annotations are on the pod template's metadata, which
    // Kubernetes reads; under `spec.template` itself they are refused.
    let raw = objects.iter().find(|o| o["kind"] == "Job").unwrap();
    assert!(
        raw["spec"]["template"].get("annotations").is_none(),
        "{raw}"
    );
    assert!(
        raw["spec"]["template"]["metadata"]["annotations"]["tenir.dev/hook-sha256"]
            .as_str()
            .is_some_and(|s| s.len() == 64),
        "{raw}"
    );
    // The round trip catches a field in the wrong place: the annotations
    // under `spec.template` itself, as P2 found them, are lost.
    let mut misplaced = raw.clone();
    misplaced["spec"]["template"]["annotations"] = serde_json::json!({ "a": "b" });
    let back =
        serde_json::to_value(serde_json::from_value::<Job>(misplaced.clone()).unwrap()).unwrap();
    assert_eq!(
        lost(&back, &misplaced, ""),
        Some(".spec.template.annotations".to_owned())
    );
    let job: Job = kind(&objects, "tenir-workers-hook", "Job");
    let template = job.spec.unwrap().template;
    assert!(
        template
            .metadata
            .unwrap()
            .annotations
            .unwrap()
            .contains_key("tenir.dev/hook-sha256")
    );

    // The patch the Job applies is a Deployment's, and sleeps as asked.
    let config: ConfigMap = kind(&objects, "tenir-workers-hook", "ConfigMap");
    let patch: Value = serde_saphyr::from_str(&config.data.unwrap()["deployment.yaml"]).unwrap();
    let deployment: k8s_openapi::api::apps::v1::Deployment =
        typed(&patch, "the hook's patch of the Deployment");
    let container = &deployment.spec.unwrap().template.spec.unwrap().containers[0];
    assert_eq!(container.name, "worker");
    assert_eq!(
        container
            .lifecycle
            .as_ref()
            .and_then(|l| l.pre_stop.as_ref())
            .and_then(|p| p.sleep.as_ref())
            .map(|s| s.seconds),
        Some(30)
    );
}

/// Agent Substrate's checks of the router's list, the policies and the
/// issuer are asked of a platform with agents, with what its record
/// renders, and of no platform with tasks alone.
#[test]
fn agent_substrate_s_new_checks_follow_the_record_and_wait_for_an_agent() {
    use tenir_packs::model::PlatformCheckKind;
    let checks = |case: &str| {
        let (record, errors) = Snapshot::from_dir(&fixtures().join(case)).expect("readable");
        assert!(errors.is_empty(), "{case}: {errors:#?}");
        let packs = Index::builtin().unwrap();
        let lab = Name::new("lab").unwrap();
        let component = record.platforms[&lab].component("agent-substrate").unwrap();
        tenir_packs::render::checks(&lab, component, packs.get("agent-substrate").unwrap())
            .unwrap_or_else(|e| panic!("{case}: {e:#?}"))
    };
    let named = |checks: &[tenir_packs::model::PlatformCheck], id: &str| {
        checks
            .iter()
            .find(|c| c.id.as_str() == id)
            .cloned()
            .unwrap()
    };
    let ids = [
        "router-identities",
        "access-policies",
        "issuer-keys",
        "egress-trust",
    ];

    let tasks = checks("agent-substrate/s3");
    for id in ids {
        assert!(!named(&tasks, id).asked(), "{id} is asked of tasks alone");
    }

    let agents = checks("agent-substrate/agents");
    for id in ids {
        assert!(named(&agents, id).asked(), "{id}");
    }
    let PlatformCheckKind::ArgumentList {
        flag,
        values,
        deployment,
        container,
        ..
    } = named(&agents, "router-identities").check
    else {
        panic!("an argument list");
    };
    assert_eq!(
        (flag.as_str(), deployment.as_str(), container.as_str()),
        (
            "--ingress-allowed-spiffe-ids",
            "atenet-router",
            "atenet-router"
        )
    );
    let settings = rendered("agent-substrate/agents");
    let (installer, _) = self::settings(&settings);
    assert_eq!(
        values.split(',').collect::<Vec<_>>(),
        installer.list("ingressAllowedSPIFFEIDs"),
        "the check holds the router to the list the installer is given"
    );
    let PlatformCheckKind::AccessPolicies {
        global,
        atespaces,
        atespace,
        granted_by,
    } = named(&agents, "access-policies").check
    else {
        panic!("access policies");
    };
    // The Job it waits on before a refusal fails it is the access Job, the
    // one the step's `access-policy` check proves.
    let PlatformCheckKind::JobComplete { namespace, name } = named(&agents, "access-policy").check
    else {
        panic!("the access Job");
    };
    assert_eq!(
        (granted_by.namespace.as_str(), granted_by.name.as_str()),
        (namespace.as_str(), name.as_str())
    );
    let rendered_policies = access(&settings);
    let data = rendered_policies[0]["data"].as_object().unwrap();
    let from_yaml = |file: &str| -> Vec<(String, Vec<String>)> {
        let policy: Value = serde_saphyr::from_str(data[file].as_str().unwrap()).unwrap();
        policy["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                (
                    b["role"].as_str().unwrap().to_owned(),
                    b["members"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|m| m.as_str().unwrap().to_owned())
                        .collect(),
                )
            })
            .collect()
    };
    let from_check = |bindings: &[tenir_packs::model::PolicyBinding], team: &str| {
        bindings
            .iter()
            .filter(|b| !b.members.is_empty())
            .map(|b| {
                (
                    b.role.clone(),
                    b.members
                        .replace("{atespace}", team)
                        .split(',')
                        .map(str::to_owned)
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        from_check(&global, ""),
        from_yaml("global.yaml"),
        "the global policy"
    );
    for team in atespaces.split(',') {
        assert_eq!(
            from_check(&atespace, team),
            from_yaml(&format!("team-{team}.yaml")),
            "{team}'s policy, as access-policy.yaml renders it"
        );
    }
    assert_eq!(atespaces, "claims,growth");
}

#[test]
fn ax_from_the_charter_s_registry() {
    let tree = rendered("ax/built");
    insta::assert_snapshot!(tree.to_text());
    let server = &objects(&tree, "platform/lab/system/ax/server.yaml")[1];
    let container = &server["spec"]["template"]["spec"]["containers"][0];
    assert!(
        container["image"]
            .as_str()
            .unwrap()
            .starts_with("localhost:5001/tenir/ax-server:28c414720e32@sha256:"),
        "{container}"
    );
    let runner = container["env"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "AX_DEFAULT_TASK_IMAGE")
        .unwrap();
    assert!(
        runner["value"]
            .as_str()
            .unwrap()
            .starts_with("localhost:5001/tenir/ax-task-runner:")
    );
}

/// Tenir knows the runner's own log lines by their messages, read from AX's
/// code at the pinned commit. When the pin moves, read them again there, and
/// name the new commit beside them.
#[test]
fn the_runner_s_messages_were_read_at_the_pinned_commit() {
    let packs = Index::builtin().unwrap();
    assert_eq!(
        packs.get("ax").unwrap().pin.commit.as_deref(),
        Some(tenir_substrate::RUNNER_MESSAGES_AT)
    );
}

#[test]
fn only_labelled_clients_in_tenir_s_namespaces_reach_ax() {
    let policy = &objects(
        &rendered("ax/built"),
        "platform/lab/system/ax/network-policy.yaml",
    )[0];
    assert_eq!(
        policy["spec"]["ingress"],
        serde_json::json!([{ "from": [{
            "namespaceSelector": { "matchLabels": { "app.kubernetes.io/managed-by": "tenir" } },
            "podSelector": { "matchLabels": { "tenir.dev/ax-client": "true" } },
        }] }])
    );
}

#[test]
fn the_copies_list_every_pack_image_once() {
    let (record, _) = Snapshot::from_dir(&fixtures().join("ax/built")).unwrap();
    let packs = Index::builtin().unwrap();
    let lab = Name::new("lab").unwrap();
    let registry = record.charters[&lab].must_reuse.registry.clone().unwrap();
    let copies = tenir_packs::mirror::copies(&packs, &record.platforms[&lab], &registry);
    let targets: Vec<&str> = copies
        .iter()
        .map(|c| c.to.split('@').next().unwrap())
        .collect();
    assert_eq!(
        targets,
        [
            "localhost:5001/tenir/ax-cli:28c414720e32",
            "localhost:5001/tenir/kubectl:v1.37.0",
            "localhost:5001/tenir/postgres:17-alpine",
            "localhost:5001/tenir/ax-task-runner:28c414720e32",
            "localhost:5001/tenir/ax-runner-layer:28c414720e32",
            "localhost:5001/tenir/ax-server:28c414720e32",
        ]
    );
}

#[test]
fn argo_cd_from_upstream_with_its_images_pinned_and_its_namespace_set() {
    let tree = rendered("argo-cd/built");
    let install = objects(&tree, "platform/lab/system/argo-cd/install.yaml");
    assert_eq!(install.len(), 60, "every object of upstream's manifest");
    for object in &install {
        let kind = object["kind"].as_str().unwrap();
        let namespace = &object["metadata"]["namespace"];
        if [
            "CustomResourceDefinition",
            "ClusterRole",
            "ClusterRoleBinding",
        ]
        .contains(&kind)
        {
            assert!(namespace.is_null(), "{kind} is cluster-wide");
        } else {
            assert_eq!(namespace, "argocd", "{kind} {}", object["metadata"]["name"]);
        }
    }
    let text = String::from_utf8(
        tree.files
            .iter()
            .find(|(p, _)| p.to_string().ends_with("argo-cd/install.yaml"))
            .unwrap()
            .1
            .clone(),
    )
    .unwrap();
    let images: Vec<&str> = text
        .lines()
        .filter_map(|l| l.trim().strip_prefix("image: "))
        .collect();
    assert_eq!(images.len(), 10);
    assert!(images.iter().all(|i| i.contains("@sha256:")), "{images:?}");
}

/// The first object of a kind and a name among a file's objects.
fn object<'a>(objects: &'a [Value], kind: &str, name: &str) -> &'a Value {
    objects
        .iter()
        .find(|o| o["kind"] == kind && o["metadata"]["name"] == name)
        .unwrap_or_else(|| panic!("no {kind}/{name}"))
}

#[test]
fn argo_cd_looks_at_the_record_every_30_seconds() {
    let packs = Index::builtin().expect("the packs in packs/ load");
    let upstream: Vec<Value> = serde_saphyr::from_multiple(
        packs
            .file("argo-cd", "upstream/install.yaml")
            .expect("the argo-cd pack carries upstream's manifest"),
    )
    .unwrap();
    // Upstream reads the two keys from argocd-cm where the pack writes them,
    // and holds nothing that the pack's patches would replace.
    let reads = |kind: &str, name: &str, variable: &str| {
        object(&upstream, kind, name)["spec"]["template"]["spec"]["containers"][0]["env"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == variable)
            .map(|e| e["valueFrom"]["configMapKeyRef"].clone())
            .unwrap_or_else(|| panic!("{name} has no {variable}"))
    };
    let controller = ("StatefulSet", "argocd-application-controller");
    let repo_server = ("Deployment", "argocd-repo-server");
    assert_eq!(
        reads(controller.0, controller.1, "ARGOCD_RECONCILIATION_TIMEOUT"),
        serde_json::json!({ "key": "timeout.reconciliation", "name": "argocd-cm", "optional": true })
    );
    assert_eq!(
        reads(controller.0, controller.1, "ARGOCD_RECONCILIATION_JITTER"),
        serde_json::json!({ "key": "timeout.reconciliation.jitter", "name": "argocd-cm", "optional": true })
    );
    assert_eq!(
        reads(
            repo_server.0,
            repo_server.1,
            "ARGOCD_RECONCILIATION_TIMEOUT"
        ),
        serde_json::json!({ "key": "timeout.reconciliation", "name": "argocd-cm", "optional": true })
    );
    let upstream_settings = object(&upstream, "ConfigMap", "argocd-cm")["data"]
        .as_object()
        .expect("upstream's argocd-cm holds settings of its own")
        .clone();
    assert!(!upstream_settings.contains_key("timeout.reconciliation"));
    assert!(!upstream_settings.contains_key("timeout.reconciliation.jitter"));
    for (kind, name) in [controller, repo_server] {
        assert!(
            object(&upstream, kind, name)["spec"]["template"]["metadata"]["annotations"].is_null(),
            "{kind}/{name}"
        );
    }
    // The pack's defaults, and the values a component gives.
    for (case, polling, jitter) in [
        ("argo-cd/built", "30s", "10s"),
        ("argo-cd/polling", "1m", "0s"),
    ] {
        let install = objects(&rendered(case), "platform/lab/system/argo-cd/install.yaml");
        assert_eq!(
            install.len(),
            60,
            "{case}: every object of upstream's manifest"
        );
        // Upstream's own settings stay, and the two join them.
        let mut settings = upstream_settings.clone();
        settings.insert("timeout.reconciliation".into(), polling.into());
        settings.insert("timeout.reconciliation.jitter".into(), jitter.into());
        assert_eq!(
            object(&install, "ConfigMap", "argocd-cm")["data"],
            Value::Object(settings),
            "{case}"
        );
        // A change of either rolls the two that read them.
        assert_eq!(
            object(&install, controller.0, controller.1)["spec"]["template"]["metadata"]["annotations"],
            serde_json::json!({ "tenir.dev/polling": format!("{polling} plus up to {jitter}") }),
            "{case}"
        );
        assert_eq!(
            object(&install, repo_server.0, repo_server.1)["spec"]["template"]["metadata"]["annotations"],
            serde_json::json!({ "tenir.dev/polling": polling }),
            "{case}"
        );
    }
}

#[test]
fn argo_cd_s_projects_and_applications() {
    let tree = rendered("argo-cd/built");
    let projects = objects(&tree, "platform/lab/system/argo-cd/projects.yaml");
    let apps = &projects[1]["spec"];
    assert_eq!(apps["destinations"][0]["namespace"], "tenir-runs-*");
    assert_eq!(apps["clusterResourceWhitelist"], serde_json::json!([]));
    // tenir-apps admits the kinds the renderer writes under apps/, and no
    // other.
    let admitted: std::collections::BTreeSet<(String, String)> = apps["namespaceResourceWhitelist"]
        .as_array()
        .expect("tenir-apps lists the kinds it admits")
        .iter()
        .map(|k| {
            (
                k["group"].as_str().unwrap_or_default().to_owned(),
                k["kind"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let workloads = workload_files(&everything("workloads"));
    let written: std::collections::BTreeSet<(String, String)> = workloads
        .files
        .iter()
        .filter(|(path, _)| path.to_string().starts_with("platform/lab/apps/"))
        .flat_map(|(_, bytes)| {
            serde_saphyr::from_multiple::<Value>(std::str::from_utf8(bytes).unwrap()).unwrap()
        })
        .map(|o| {
            let api = o["apiVersion"].as_str().unwrap_or_default();
            let group = api.rsplit_once('/').map_or("", |(g, _)| g).to_owned();
            (group, o["kind"].as_str().unwrap_or_default().to_owned())
        })
        .collect();
    assert!(!written.is_empty(), "the full build writes under apps/");
    assert_eq!(
        admitted, written,
        "what tenir-apps admits is what apps/ holds"
    );
    let mut both = Generated::default();
    for (path, bytes) in &tree.files {
        if !path.to_string().ends_with("install.yaml") {
            both.files.insert(path.clone(), bytes.clone());
        }
    }
    insta::assert_snapshot!(both.to_text());
}

/// The tree under `system/` of a platform with Argo CD, Tenir and a pack
/// named kserve, whose install is under way at its one step, or done. The
/// pack stands in for the real one: only its name matters here.
fn with_kserve(installing: bool) -> Generated {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                let relative = path.strip_prefix(root).unwrap().to_string_lossy();
                out.push((relative.into_owned(), text));
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs");
    let mut files = Vec::new();
    walk(&root, &root, &mut files);
    files.retain(|(path, _)| !path.starts_with("kserve/"));
    files.push((
        "kserve/pack.yaml".into(),
        "kind: Pack\nname: kserve\npin: { release: v0.0.1 }\n\
         moves:\n  patch: { class: platform-patch, undo: revert }\n  other: { class: platform-upgrade, undo: restore }\n\
         steps:\n  install:\n    - { id: controller, class: platform-install, undo: revert, renders: [controller.yaml] }\n"
            .into(),
    ));
    files.push((
        "kserve/templates/controller.yaml".into(),
        "apiVersion: v1\nkind: Namespace\nmetadata:\n  name: kserve\n".into(),
    ));
    let packs = Index::from_files(files).expect("the packs load");
    let change = if installing {
        "\n    change: { phase: install, step: controller, entry: 2026-12-22-kserve }"
    } else {
        ""
    };
    let platform = format!(
        "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: {release}\ncomponents:\n\
         \x20 - name: argo-cd\n    pack: argo-cd\n    version: v3.6.1\n    reason: The cluster has no GitOps engine.\n\
         \x20   parameters: {{ recordRepository: \"https://github.com/acme/record.git\" }}\n\
         \x20 - name: tenir\n    pack: tenir\n    version: v{release}\n    reason: Tenir keeps this cluster.\n\
         \x20   parameters: {{ recordRepository: \"https://github.com/acme/record.git\" }}\n\
         \x20 - name: kserve\n    pack: kserve\n    version: v0.0.1\n    reason: Models need it.{change}\n",
        release = env!("CARGO_PKG_VERSION"),
    );
    let (record, _) = Snapshot::from_files(BTreeMap::from([(
        "platform/lab/platform.yaml".to_owned(),
        platform.into_bytes(),
    )]));
    let lab = Name::new("lab").unwrap();
    assert!(
        record.platforms.contains_key(&lab),
        "the platform file reads"
    );
    render(&record, &lab, &packs, &ArgoCd).unwrap_or_else(|e| panic!("{e:#?}"))
}

/// Only a platform that has KServe can serve a model, so only that one gets
/// the models' project, their application, the keeper's right to pin it and
/// its right to read their kinds. They come once KServe's install is done.
#[test]
fn models_have_a_project_and_an_application_once_kserve_is_installed() {
    let files = [
        "platform/lab/system/argo-cd/projects.yaml",
        "platform/lab/system/argo-cd/applications.yaml",
        "platform/lab/system/tenir/rbac.yaml",
    ];
    let before = with_kserve(true);
    for file in files {
        let text = serde_json::to_string(&objects(&before, file)).unwrap();
        for word in ["tenir-models", "kserve"] {
            assert!(
                !text.contains(word),
                "{file} names {word} before KServe is there"
            );
        }
    }

    let tree = with_kserve(false);
    let projects = objects(&tree, files[0]);
    let project = object(&projects, "AppProject", "tenir-models");
    assert_eq!(
        project["spec"]["destinations"],
        serde_json::json!([
            { "server": "https://kubernetes.default.svc", "namespace": "tenir-models" },
            { "server": "https://kubernetes.default.svc", "namespace": "tenir-models-*" },
        ])
    );
    assert_eq!(
        project["spec"]["clusterResourceWhitelist"],
        serde_json::json!([])
    );
    let admitted = project["spec"]["namespaceResourceWhitelist"]
        .as_array()
        .unwrap();
    for refused in [
        "Secret",
        "Job",
        "CronJob",
        "Namespace",
        "ResourceQuota",
        "*",
    ] {
        assert!(admitted.iter().all(|k| k["kind"] != refused), "{refused}");
    }

    let applications = objects(&tree, files[1]);
    let application = object(&applications, "Application", "tenir-models");
    assert_eq!(application["spec"]["project"], "tenir-models");
    // A record without a model has no models/, and Argo CD reports an error
    // for a path that is missing: the path is one that is always there.
    assert_eq!(
        application["spec"]["source"]["path"], "platform/lab",
        "{application:#}"
    );
    assert_eq!(
        application["spec"]["source"]["directory"],
        serde_json::json!({ "recurse": true, "include": "models/**" })
    );
    assert_eq!(
        application["spec"]["syncPolicy"]["automated"],
        serde_json::json!({ "prune": true, "selfHeal": true, "allowEmpty": true })
    );
    assert_eq!(
        object(&applications, "Role", "tenir-keeper-pin")["rules"][0]["resourceNames"],
        serde_json::json!(["tenir-system", "tenir-apps", "tenir-models"])
    );

    let rights = objects(&tree, files[2]);
    let reader = object(&rights, "ClusterRole", "tenir-reader");
    // Each kind by name: another kind of these groups can hold a credential.
    let mut read = BTreeMap::new();
    for rule in reader["rules"].as_array().unwrap() {
        for group in rule["apiGroups"].as_array().into_iter().flatten() {
            read.insert(group.as_str().unwrap(), rule);
        }
    }
    for (group, kinds) in [
        ("cert-manager.io", &["certificates", "issuers"][..]),
        ("inference.networking.k8s.io", &["inferencepools"]),
        ("keda.sh", &["scaledobjects"]),
        ("llm-d.ai", &["inferenceobjectives"]),
        // Whoever uses a KServe that is not Tenir's loses what it serves when
        // it goes, so Tenir names both kinds before it says that ops may
        // remove it. It lists `inferenceservices` for that alone, and asks
        // for their names and never their spec.
        (
            "serving.kserve.io",
            &[
                "inferenceservices",
                "llminferenceserviceconfigs",
                "llminferenceservices",
            ],
        ),
    ] {
        assert_eq!(
            read[group]["resources"],
            serde_json::json!(kinds),
            "{group}"
        );
        assert_eq!(
            read[group]["verbs"],
            serde_json::json!(["get", "list", "watch"])
        );
    }

    // Neither platform has a task or an agent, so there is no apps/ to read.
    // Once a model can run beside that, its path is one that is always there.
    let source = |tree: &Generated| {
        let applications = objects(tree, files[1]);
        object(&applications, "Application", "tenir-apps")["spec"]["source"].clone()
    };
    assert_eq!(source(&before)["path"], "platform/lab/apps");
    assert_eq!(source(&tree)["path"], "platform/lab");
    assert_eq!(source(&tree)["directory"]["include"], "apps/**");

    // Nothing else of the three files changes.
    let without = |objects: Vec<Value>| -> Vec<Value> {
        objects
            .into_iter()
            .filter(|o| {
                !matches!(
                    o["metadata"]["name"].as_str(),
                    Some("tenir-models" | "tenir-apps" | "tenir-keeper-pin" | "tenir-reader")
                ) || o["kind"].as_str().is_some_and(|k| k.ends_with("Binding"))
            })
            .collect()
    };
    for file in files {
        assert_eq!(
            without(objects(&tree, file)),
            without(objects(&before, file)),
            "{file}"
        );
    }
}

/// A KServe that the cluster had is no component. The door in front of models
/// is one, whatever the cluster had, and brings the same three files.
#[test]
fn models_have_a_project_and_an_application_on_the_cluster_s_own_kserve() {
    let of = |models: &str| {
        let release = env!("CARGO_PKG_VERSION");
        let platform = format!(
            "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: {release}\ncomponents:\n\
             \x20 - name: argo-cd\n    pack: argo-cd\n    version: v3.6.1\n    reason: The cluster has no GitOps engine.\n\
             \x20   parameters: {{ recordRepository: \"https://github.com/acme/record.git\" }}\n\
             \x20 - name: tenir\n    pack: tenir\n    version: v{release}\n    reason: Tenir keeps this cluster.\n\
             \x20   parameters: {{ recordRepository: \"https://github.com/acme/record.git\" }}\n{models}",
        );
        let (record, _) = Snapshot::from_files(BTreeMap::from([(
            "platform/lab/platform.yaml".to_owned(),
            platform.into_bytes(),
        )]));
        let packs = Index::builtin().expect("the packs load");
        render(&record, &Name::new("lab").unwrap(), &packs, &ArgoCd)
            .unwrap_or_else(|e| panic!("{e:#?}"))
    };
    let door = of(
        "  - name: model-door\n    pack: model-door\n    version: v1.38.9\n    reason: Models need it.\n",
    );
    let kserve = with_kserve(false);
    let neither = of("");
    // The door also brings the application of what serves models, and the pack
    // that stands in for KServe does not.
    let objects = |tree: &Generated, file: &str| -> Vec<Value> {
        let mut objects = objects(tree, file);
        objects.retain(|o| o["metadata"]["name"] != "tenir-serving");
        for rule in objects.iter_mut().filter_map(|o| o["rules"].as_array_mut()) {
            for names in rule
                .iter_mut()
                .filter_map(|r| r["resourceNames"].as_array_mut())
            {
                names.retain(|name| name != "tenir-serving");
            }
        }
        objects
    };
    for file in [
        "platform/lab/system/argo-cd/projects.yaml",
        "platform/lab/system/argo-cd/applications.yaml",
        "platform/lab/system/tenir/rbac.yaml",
    ] {
        assert_eq!(objects(&door, file), objects(&kserve, file), "{file}");
        assert_ne!(objects(&door, file), objects(&neither, file), "{file}");
    }
}

#[test]
fn the_install_job_changes_when_its_settings_do() {
    let (none, none_hash) = settings(&rendered("agent-substrate/without-a-bucket"));
    let (s3, s3_hash) = settings(&rendered("agent-substrate/s3"));
    assert_ne!(none, s3);
    assert_ne!(none_hash, s3_hash);
    // Another Secret alone moves the Job too, so that its pods read it.
    let (_, named) = settings(&rendered("agent-substrate/settings"));
    let (_, other) = settings(&rendered_with("agent-substrate/settings", |p| {
        p.insert(
            "snapshotSecret".into(),
            Parameter::Text("other-keys".into()),
        );
    }));
    assert_ne!(named, other);
}

#[test]
fn the_rebuild_notes_of_a_full_build() {
    let tree = everything("full");
    let notes = &tree.files[&RecordPath::Rebuild {
        cluster: Name::new("lab").unwrap(),
    }];
    insta::assert_snapshot!(String::from_utf8_lossy(notes));
}

/// REBUILD.md says that it rebuilds the platform with `kubectl` alone. AX's
/// objects need AX's own CLI, so it runs on the cluster, from the image that
/// the AX pack pins, pulled as the cluster pulls every pack image.
#[test]
fn a_rebuild_applies_ax_s_objects_with_kubectl_alone() {
    let tree = everything("workloads");
    let notes = String::from_utf8_lossy(
        &tree.files[&RecordPath::Rebuild {
            cluster: Name::new("lab").unwrap(),
        }],
    )
    .into_owned();
    let mut commands = Vec::new();
    let mut shell = false;
    for line in notes.lines() {
        match line {
            "```sh" => shell = true,
            "```" => shell = false,
            _ if shell && !line.starts_with(' ') => commands.push(line),
            _ => {}
        }
    }
    for command in &commands {
        assert!(
            command.starts_with("kubectl ") || command.starts_with("until kubectl "),
            "a command that needs more than kubectl: {command}"
        );
    }

    let packs = Index::builtin().unwrap();
    let cli = tenir_packs::mirror::pulled(
        &packs.get("ax").unwrap().images["cli"],
        Some(&"ghcr.io/acme/agents".parse().unwrap()),
    );
    let ax: Vec<String> = paths(&tree)
        .into_iter()
        .filter(|p| p.starts_with("platform/lab/ax/"))
        .collect();
    assert!(!ax.is_empty(), "the workloads place AX objects");
    for file in &ax {
        assert!(
            commands
                .iter()
                .any(|c| c.contains(&format!("--image={cli} "))
                    && c.ends_with(&format!(" -- apply -f - < {file}"))),
            "{file} is not applied through AX's pinned CLI:\n{notes}"
        );
    }
}

/// The files the platform file's workloads render, without the platform's own.
fn workload_files(tree: &Generated) -> Generated {
    Generated {
        files: tree
            .files
            .iter()
            .filter(|(path, _)| {
                let path = path.to_string();
                path.starts_with("platform/lab/apps/")
                    || path.starts_with("platform/lab/ax/")
                    || path.starts_with("platform/lab/system/tenir-runs-")
                    || path.starts_with("platform/lab/system/tenir-credentials/")
            })
            .map(|(path, bytes)| (path.clone(), bytes.clone()))
            .collect(),
    }
}

#[test]
fn a_scheduled_workload_and_one_on_demand() {
    let tree = everything("workloads");
    insta::assert_snapshot!(workload_files(&tree).to_text());

    let scheduled = objects(&tree, "platform/lab/apps/growth/release-notes.yaml");
    let on_demand = objects(&tree, "platform/lab/apps/growth/triage.yaml");
    assert_eq!(scheduled[1]["spec"]["schedule"], "0 7 * * 1-5");
    assert_eq!(scheduled[1]["spec"]["suspend"], false);
    assert_eq!(
        on_demand[1]["spec"]["suspend"], true,
        "an on-demand workload's CronJob is suspended"
    );
    for cronjob in [&scheduled[1], &on_demand[1]] {
        assert_eq!(
            cronjob["spec"]["concurrencyPolicy"], "Forbid",
            "runs of a workload never overlap"
        );
    }

    let template: tenir_packs::render::TaskTemplate =
        serde_json::from_str(scheduled[0]["data"]["task.json"].as_str().unwrap())
            .expect("the run driver reads the template");
    assert_eq!(
        template.command,
        ["/agent", "--goal", "write the release notes"]
    );
    assert_eq!(template.env["OPENAI_API_KEY"], "placeholder");
    let config = scheduled[0]["metadata"]["name"].as_str().unwrap();
    assert!(
        config.starts_with("release-notes-") && config.len() == "release-notes-".len() + 10,
        "{config}"
    );
    assert_eq!(scheduled[0]["immutable"], true);
    assert_eq!(
        scheduled[1]["spec"]["jobTemplate"]["spec"]["template"]["spec"]["volumes"][0]["configMap"]
            ["name"],
        config
    );

    let gateway = objects(&tree, "platform/lab/ax/gateways/growth-release-notes.yaml");
    let injected = &gateway[0]["spec"]["egress"][0]["https"];
    assert_eq!(injected["hostnames"], serde_json::json!(["api.openai.com"]));
    assert_eq!(
        injected["effects"]["replaceHeaders"][0]["credentialUri"],
        "ate-secret://k8s.io/default/tenir-runs-growth/growth-openai/token"
    );
    assert_eq!(
        gateway[0]["spec"]["egress"][1]["https"]["hostnames"],
        serde_json::json!(["api.github.com", "github.com"]),
        "the named hosts and the repositories' hosts"
    );
    let workspace = objects(
        &tree,
        "platform/lab/ax/workspaces/growth-release-notes.yaml",
    );
    assert_eq!(
        template.workspace.as_deref(),
        workspace[0]["metadata"]["name"].as_str()
    );

    let policy = objects(&tree, "platform/lab/system/tenir-credentials/policy.yaml");
    assert_eq!(policy[0]["metadata"]["namespace"], "ate-system");
    let document = policy[0]["data"]["namespace-policy.yaml"].as_str().unwrap();
    assert!(
        document.contains("allowedNamespaces:\n  - tenir-runs-growth"),
        "{document}"
    );
    let restart = objects(&tree, "platform/lab/system/tenir-credentials/restart.yaml");
    let job = restart.iter().find(|o| o["kind"] == "Job").unwrap();
    assert!(
        job["spec"]["template"]["metadata"]["annotations"]["tenir.dev/policy-sha256"]
            .as_str()
            .is_some_and(|h| h.len() == 10),
        "a changed policy is a changed Job, which restarts the provider"
    );

    let notes = String::from_utf8_lossy(
        &tree.files[&RecordPath::Rebuild {
            cluster: Name::new("lab").unwrap(),
        }],
    )
    .into_owned();
    assert!(notes.contains("## Workloads"), "{notes}");
    assert!(
        notes.contains("kubectl -n tenir-runs-growth create secret generic growth-openai --from-literal=token=<the credential>"),
        "{notes}"
    );
}

/// A task's render lists each host name once. `x.ns.svc` and
/// `x.ns.svc.cluster.local` are one host, and Substrate refuses a policy that
/// repeats a name. A task with no repeat renders exactly as its snapshot
/// (`a_scheduled_workload_and_one_on_demand`) shows.
#[test]
fn a_task_that_names_one_host_twice_has_each_name_listed_once() {
    let (mut record, errors) = Snapshot::from_dir(&fixtures().join("workloads")).expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    let platform = record
        .platforms
        .get_mut(&Name::new("lab").unwrap())
        .unwrap();
    let placed = platform
        .workloads
        .iter_mut()
        .find(|p| p.workload.name.as_str() == "release-notes")
        .expect("the fixture's release-notes task");
    for host in ["x.ns.svc", "x.ns.svc.cluster.local"] {
        placed.reach.hosts.push(host.parse().unwrap());
    }
    let packs = Index::builtin().unwrap();
    let tree = render(&record, &Name::new("lab").unwrap(), &packs, &ArgoCd).expect("renders");
    let gateway = objects(&tree, "platform/lab/ax/gateways/growth-release-notes.yaml");
    let names: Vec<&str> = gateway[0]["spec"]["egress"][1]["https"]["hostnames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap())
        .collect();
    assert_eq!(
        names.iter().filter(|n| n.starts_with("x.ns.svc")).count(),
        2,
        "{names:?}"
    );
    let unique: std::collections::BTreeSet<&&str> = names.iter().collect();
    assert_eq!(
        unique.len(),
        names.len(),
        "a name is listed twice: {names:?}"
    );
    assert!(names.contains(&"x.ns.svc") && names.contains(&"x.ns.svc.cluster.local"));
}

/// A task that names an agent calls it through the door, as an agent's
/// session does: its gateway gets the door's rule, which puts a token for the
/// run's actor into `Authorization`. Nothing else of it changes, and the task
/// beside it, which names none, renders byte for byte as before.
#[test]
fn a_task_that_reaches_an_agent_gets_the_doors_rule() {
    use tenir_packs::render::door;

    let (mut record, errors) = Snapshot::from_dir(&fixtures().join("workloads")).expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    let lab = Name::new("lab").unwrap();
    let packs = Index::builtin().unwrap();
    let before = render(&record, &lab, &packs, &ArgoCd).expect("renders");
    let placed = record
        .platforms
        .get_mut(&lab)
        .unwrap()
        .workloads
        .iter_mut()
        .find(|p| p.workload.name.as_str() == "release-notes")
        .expect("the fixture's release-notes task");
    placed
        .reach
        .agents
        .push(tenir_record::values::WorkloadRef::parse("growth/notes").unwrap());
    let tree = render(&record, &lab, &packs, &ArgoCd).expect("renders");

    let gateway = objects(&tree, "platform/lab/ax/gateways/growth-release-notes.yaml");
    let egress = gateway[0]["spec"]["egress"].as_array().unwrap();
    assert_eq!(egress.len(), 3, "{egress:#?}");
    assert_eq!(egress[2], door::egress_rule());
    let header = &egress[2]["https"]["effects"]["replaceHeaders"][0];
    assert_eq!(header["actorJwt"]["audiences"][0], door::AUDIENCE);
    assert!(header.get("credentialUri").is_none());

    let old_gateway = objects(
        &before,
        "platform/lab/ax/gateways/growth-release-notes.yaml",
    );
    assert_eq!(
        old_gateway[0]["spec"]["egress"].as_array().unwrap()[..],
        egress[..2],
        "the door's rule comes after the rules the task had"
    );
    for unchanged in [
        "platform/lab/apps/growth/release-notes.yaml",
        "platform/lab/apps/growth/triage.yaml",
        "platform/lab/ax/gateways/growth-triage.yaml",
    ] {
        let path = RecordPath::parse(unchanged).unwrap();
        assert_eq!(
            tree.files[&path], before.files[&path],
            "{unchanged}: only the gateway of a task that names an agent changes"
        );
    }
}

/// A task that names the door's host among its hosts and reaches an agent
/// has one rule for each of the door's names: the door's. Agent Substrate
/// refuses a policy with two rules for one name on one port. Without an
/// agent, the host stays in its hosts' rule, as before.
#[test]
fn a_task_that_reaches_an_agent_has_one_rule_for_the_door_s_names() {
    use tenir_packs::render::door;

    let lab = Name::new("lab").unwrap();
    let packs = Index::builtin().unwrap();
    let names_in = |tree: &Generated| -> Vec<Vec<String>> {
        objects(tree, "platform/lab/ax/gateways/growth-release-notes.yaml")[0]["spec"]["egress"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                r["https"]["hostnames"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|n| n.as_str().unwrap().to_owned())
                    .collect()
            })
            .collect()
    };
    let (mut record, errors) = Snapshot::from_dir(&fixtures().join("workloads")).expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    let placed = record
        .platforms
        .get_mut(&lab)
        .unwrap()
        .workloads
        .iter_mut()
        .find(|p| p.workload.name.as_str() == "release-notes")
        .unwrap();
    placed.reach.hosts.push(door::HOST.parse().unwrap());
    let alone = names_in(&render(&record, &lab, &packs, &ArgoCd).expect("renders"));
    assert!(
        alone
            .iter()
            .any(|names| names.iter().any(|n| n == door::HOST)),
        "a task that reaches no agent keeps the door's host among its hosts: {alone:?}"
    );

    let placed = record
        .platforms
        .get_mut(&lab)
        .unwrap()
        .workloads
        .iter_mut()
        .find(|p| p.workload.name.as_str() == "release-notes")
        .unwrap();
    placed
        .reach
        .agents
        .push(tenir_record::values::WorkloadRef::parse("growth/notes").unwrap());
    placed
        .reach
        .models
        .push(tenir_record::values::WorkloadRef::parse("support/assistant").unwrap());
    let both = names_in(&render(&record, &lab, &packs, &ArgoCd).expect("renders"));
    let models = tenir_packs::render::model_door::WORKLOADS_HOST;
    let rules = both.iter().filter(|n| n.iter().any(|n| n == models));
    assert_eq!(rules.count(), 1, "{both:?}");
    for name in [
        door::HOST.to_owned(),
        format!("{}.cluster.local", door::HOST),
    ] {
        let rules = both.iter().filter(|names| names.contains(&name)).count();
        assert_eq!(rules, 1, "{name} is in {rules} rules: {both:?}");
    }
    assert!(
        both.iter()
            .any(|names| names == &["api.github.com", "github.com"]),
        "the other hosts keep their rule: {both:?}"
    );
}

#[test]
fn a_workload_whose_credential_the_charter_does_not_define() {
    let (mut record, errors) = Snapshot::from_dir(&fixtures().join("workloads")).expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    record
        .charters
        .get_mut(&Name::new("lab").unwrap())
        .unwrap()
        .credentials
        .clear();
    let packs = Index::builtin().unwrap();
    let errors =
        render(&record, &Name::new("lab").unwrap(), &packs, &ArgoCd).expect_err("undefined");
    assert!(
        errors.iter().any(|e| e
            .message
            .contains("growth-openai, which the charter's credentials do not define")),
        "{errors:#?}"
    );
}

#[test]
fn the_verdict_takes_a_new_ax_commit_for_a_platform_upgrade_that_a_restore_undoes() {
    use tenir_charter::PackIndex;
    use tenir_record::{ChangeClass, UndoKind};
    let packs = Index::builtin().unwrap();
    let ax = packs.get("ax").unwrap().pin.version().to_owned();
    assert_eq!(
        packs.movement("ax", "68877621f9e2", &ax),
        (ChangeClass::PlatformUpgrade, UndoKind::Restore)
    );
    let classified = tenir_charter::classify::classify(
        &[tenir_charter::change::Change::ComponentMoved {
            cluster: Name::new("lab").unwrap(),
            component: Name::new("ax").unwrap(),
            pack: Name::new("ax").unwrap(),
            from: "68877621f9e2".into(),
            to: ax,
        }],
        &packs,
    );
    assert_eq!(classified[0].class, Some(ChangeClass::PlatformUpgrade));
    assert_eq!(classified[0].undo, Some(UndoKind::Restore));
}

/// The keeper reads the Secrets the charter names for the crews' webhooks and
/// for the models' files, and no other: its Role names them, and holds no
/// Secret at all without them.
#[test]
fn the_keeper_reads_only_the_secrets_the_charter_names() {
    let packs = Index::builtin().expect("the packs in packs/ load");
    let tenir = packs.get("tenir").expect("the tenir pack");
    let charter = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/charters/valid/lab.yaml"),
    )
    .unwrap();
    let platform = format!(
        "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.4.0\ncomponents:\n  - name: tenir\n    pack: tenir\n    version: {}\n    parameters: {{ recordRepository: https://github.com/acme/record.git }}\n    reason: Tenir keeps this cluster.\n",
        tenir.pin.version()
    );
    let role = |charter: Vec<u8>| {
        let (record, errors) = Snapshot::from_files(
            [
                ("charter/lab.yaml".to_owned(), charter),
                (
                    "platform/lab/platform.yaml".to_owned(),
                    platform.clone().into_bytes(),
                ),
            ]
            .into(),
        );
        assert!(errors.is_empty(), "{errors:#?}");
        let tree = render(&record, &Name::new("lab").unwrap(), &packs, &ArgoCd).unwrap();
        objects(&tree, "platform/lab/system/tenir/rbac.yaml")
            .into_iter()
            .find(|o| o["kind"] == "Role" && o["metadata"]["name"] == "tenir-keeper")
            .expect("the keeper's Role")
    };
    let secrets = |role: &Value| -> Vec<Value> {
        role["rules"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| {
                r["resources"]
                    .as_array()
                    .unwrap()
                    .contains(&Value::from("secrets"))
            })
            .cloned()
            .collect()
    };
    let named = role(charter.clone());
    let rules = secrets(&named);
    assert_eq!(rules.len(), 1, "{rules:#?}");
    assert_eq!(
        rules[0]["resourceNames"],
        serde_json::json!(["tenir-notify-growth", "tenir-notify-ops"])
    );
    assert_eq!(rules[0]["verbs"], serde_json::json!(["get"]));
    let without = String::from_utf8(charter).unwrap();
    let without = without[..without.find("notify:").unwrap()].to_owned();
    assert!(secrets(&role(without.clone().into_bytes())).is_empty());

    // The Secret for the models that ask for a sign-in, and that one alone.
    let models = format!("{without}checkpoints: {{ readSecret: hf-token }}\n");
    let rules = secrets(&role(models.into_bytes()));
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0]["resourceNames"], serde_json::json!(["hf-token"]));
    assert_eq!(rules[0]["verbs"], serde_json::json!(["get"]));
}

/// Tenir's Slack process and its agent run only when the charter puts
/// Tenir in Slack. Neither account holds a right on the cluster, and each
/// pod mounts only the Secrets it needs: the Slack process never the model
/// key, the agent never a Slack token, and neither the GitHub App's key.
#[test]
fn the_slack_process_and_the_agent_run_only_where_the_charter_puts_tenir_in_slack() {
    let packs = Index::builtin().expect("the packs in packs/ load");
    let tenir = packs.get("tenir").expect("the tenir pack");
    let charter = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/charters/valid/lab.yaml"),
    )
    .unwrap();
    let platform = format!(
        "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.4.0\ncomponents:\n  - name: tenir\n    pack: tenir\n    version: {}\n    parameters: {{ recordRepository: https://github.com/acme/record.git }}\n    reason: Tenir keeps this cluster.\n",
        tenir.pin.version()
    );
    let tree = |charter: String| {
        let (record, errors) = Snapshot::from_files(
            [
                ("charter/lab.yaml".to_owned(), charter.into_bytes()),
                (
                    "platform/lab/platform.yaml".to_owned(),
                    platform.clone().into_bytes(),
                ),
            ]
            .into(),
        );
        assert!(errors.is_empty(), "{errors:#?}");
        render(&record, &Name::new("lab").unwrap(), &packs, &ArgoCd).unwrap()
    };
    let without = tree(charter.clone());
    for file in ["slack.yaml", "agent.yaml"] {
        let path = format!("platform/lab/system/tenir/{file}");
        assert!(
            objects(&without, &path).is_empty(),
            "{file} renders nothing without the slack entry"
        );
    }
    let with = tree(format!("{charter}slack:\n  channels: [C0123456789]\n"));
    let slack = objects(&with, "platform/lab/system/tenir/slack.yaml");
    let agent = objects(&with, "platform/lab/system/tenir/agent.yaml");
    let deployment = |objects: &[Value], name: &str| -> Value {
        objects
            .iter()
            .find(|o| o["kind"] == "Deployment" && o["metadata"]["name"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("the Deployment {name}"))
    };
    let mounted = |deployment: &Value| -> String {
        let spec = &deployment["spec"]["template"]["spec"];
        format!("{} {}", spec["volumes"], spec["containers"][0]["env"])
    };
    let process = deployment(&slack, "tenir-slack");
    let answering = deployment(&agent, "tenir-agent");
    for (who, pod) in [("tenir-slack", &process), ("tenir-agent", &answering)] {
        let spec = &pod["spec"]["template"]["spec"];
        assert_eq!(spec["serviceAccountName"], who);
        assert_eq!(spec["automountServiceAccountToken"], false, "{who}");
    }
    let process_sees = mounted(&process);
    assert!(process_sees.contains("tenir-slack") && process_sees.contains("bot-token"));
    assert!(
        !process_sees.contains("tenir-agent-model"),
        "the Slack process holds no model key"
    );
    assert!(!process_sees.contains("private-key"), "{process_sees}");
    let agent_sees = mounted(&answering);
    assert!(agent_sees.contains("tenir-agent-model"));
    assert!(
        !agent_sees.contains("bot-token") && !agent_sees.contains("\"tenir-slack\""),
        "the agent holds no Slack token"
    );
    assert!(!agent_sees.contains("tenir-github-app"));
    // No Role or binding gives either account a right.
    for object in slack.iter().chain(&agent) {
        if object["kind"] == "RoleBinding" || object["kind"] == "ClusterRoleBinding" {
            let subject = object["subjects"][0]["name"].as_str().unwrap();
            assert_ne!(subject, "tenir-slack");
            assert_ne!(subject, "tenir-agent");
        }
    }
}

/// The keeper mounts its certificate for Agent Substrate's router, and the
/// router's authority, once Agent Substrate's install is done: they are
/// Agent Substrate's to issue, and a pod that mounts them earlier does not
/// start. Until then the keeper runs without them, as `tenir install`
/// deploys it.
#[test]
fn the_keeper_mounts_agent_substrate_s_certificate_once_agent_substrate_is_installed() {
    let packs = Index::builtin().expect("the packs in packs/ load");
    let tenir = packs.get("tenir").expect("the tenir pack");
    let substrate = packs
        .get("agent-substrate")
        .expect("the agent-substrate pack");
    let charter = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/charters/valid/lab.yaml"),
    )
    .unwrap();
    let keeper = |substrate_change: &str| -> Value {
        let platform = format!(
            "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.5.0\ncomponents:\n  - name: tenir\n    pack: tenir\n    version: {}\n    parameters: {{ recordRepository: https://github.com/acme/record.git }}\n    reason: Tenir keeps this cluster.\n  - name: agent-substrate\n    pack: agent-substrate\n    version: {}\n    parameters: {{ routerIdentities: \"spiffe://cluster.local/ns/ax-system/sa/ax-server,spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper\", globalOwners: \"system:serviceaccount:ax-system:ax-server\" }}\n    reason: Tasks run in gVisor sandboxes on Agent Substrate.\n{substrate_change}",
            tenir.pin.version(),
            substrate.pin.version(),
        );
        let (record, errors) = Snapshot::from_files(
            [
                ("charter/lab.yaml".to_owned(), charter.clone().into_bytes()),
                (
                    "platform/lab/platform.yaml".to_owned(),
                    platform.into_bytes(),
                ),
            ]
            .into(),
        );
        assert!(errors.is_empty(), "{errors:#?}");
        let tree = render(&record, &Name::new("lab").unwrap(), &packs, &ArgoCd)
            .unwrap_or_else(|e| panic!("{e:#?}"));
        objects(&tree, "platform/lab/system/tenir/keeper.yaml")
            .into_iter()
            .find(|o| o["kind"] == "Deployment")
            .expect("the keeper's Deployment")
    };
    let volumes = |deployment: &Value| -> (Vec<String>, Vec<String>) {
        let spec = &deployment["spec"]["template"]["spec"];
        let names = |list: &Value| -> Vec<String> {
            list.as_array()
                .unwrap()
                .iter()
                .map(|v| v["name"].as_str().unwrap().to_owned())
                .collect()
        };
        (
            names(&spec["volumes"]),
            names(&spec["containers"][0]["volumeMounts"]),
        )
    };
    let issued = ["podidentity".to_owned(), "servicedns-ca".to_owned()];

    for step in ["installer-access", "install", "access-policy"] {
        let installing = keeper(&format!(
            "    change: {{ phase: install, step: {step}, entry: 20261124t090000-agent-substrate }}\n"
        ));
        let (volumes, mounts) = volumes(&installing);
        for name in &issued {
            assert!(
                !volumes.contains(name) && !mounts.contains(name),
                "at Agent Substrate's step {step} the keeper does not wait for {name}"
            );
        }
    }

    let installed = keeper("");
    let (volumes, mounts) = volumes(&installed);
    for name in &issued {
        assert!(volumes.contains(name), "the volume {name}: {volumes:?}");
        assert!(mounts.contains(name), "the mount of {name}: {mounts:?}");
    }
    let spec = &installed["spec"]["template"]["spec"];
    let projected = |name: &str| -> Value {
        spec["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == name)
            .unwrap()["projected"]["sources"][0]
            .clone()
    };
    assert_eq!(
        projected("podidentity")["podCertificate"]["signerName"],
        "podidentity.podcert.ate.dev/identity"
    );
    assert_eq!(
        projected("servicedns-ca")["clusterTrustBundle"]["signerName"],
        "servicedns.podcert.ate.dev/identity"
    );
    let mount = |name: &str| -> Value {
        spec["containers"][0]["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == name)
            .unwrap()["mountPath"]
            .clone()
    };
    // Where the keeper reads them as the router's guest.
    let router = tenir_substrate::guest::Router::in_cluster("ate-system");
    assert_eq!(
        Path::new(mount("podidentity").as_str().unwrap()).join("credential-bundle.pem"),
        router.identity
    );
    assert_eq!(
        Path::new(mount("servicedns-ca").as_str().unwrap()).join("trust-bundle.pem"),
        router.ca
    );
}

#[test]
fn keeper_ingress_allows_only_the_expected_peer_port_pairs() {
    let packs = Index::builtin().expect("the packs in packs/ load");
    let tenir = packs.get("tenir").expect("the tenir pack");
    let charter = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/charters/valid/lab.yaml"),
    )
    .unwrap();
    let platform = format!(
        "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.4.0\ncomponents:\n  - name: tenir\n    pack: tenir\n    version: {}\n    parameters: {{ namespace: custom-tenir, recordRepository: https://github.com/acme/record.git }}\n    reason: Tenir keeps this cluster.\n",
        tenir.pin.version()
    );
    let tree = |extra: &str| {
        let (record, errors) = Snapshot::from_files(
            [
                (
                    "charter/lab.yaml".to_owned(),
                    format!("{charter}{extra}").into_bytes(),
                ),
                (
                    "platform/lab/platform.yaml".to_owned(),
                    platform.clone().into_bytes(),
                ),
            ]
            .into(),
        );
        assert!(errors.is_empty(), "{errors:#?}");
        render(&record, &Name::new("lab").unwrap(), &packs, &ArgoCd).unwrap()
    };
    let slack = "slack:\n  channels: [C0123456789]\n";
    let console = "console:\n  address: https://tenir.example.com\n";
    let named =
        |name| serde_json::json!({"podSelector":{"matchLabels":{"app.kubernetes.io/name":name}}});
    let engine = serde_json::json!({"podSelector":{"matchExpressions":[{"key":"tenir.dev/engine-job","operator":"Exists"}]}});
    for (extra, http) in [
        ("".to_owned(), vec![]),
        (slack.into(), vec![named("tenir-slack")]),
        (console.into(), vec![named("tenir-console")]),
        (
            format!("{slack}{console}"),
            vec![named("tenir-slack"), named("tenir-console")],
        ),
    ] {
        let mut rules = Vec::new();
        if !http.is_empty() {
            rules.push(serde_json::json!({"from":http,"ports":[{"protocol":"TCP","port":8080}]}));
        }
        rules.push(serde_json::json!({"from":[named("tenir-agent"),engine],"ports":[{"protocol":"TCP","port":8081}]}));
        let tree = tree(&extra);
        let docs = objects(&tree, "platform/lab/system/tenir/keeper-ingress.yaml");
        assert_eq!(docs.len(), 1);
        let policy = &docs[0];
        assert_eq!(policy["kind"], "NetworkPolicy");
        assert_eq!(policy["metadata"]["namespace"], "custom-tenir");
        assert_eq!(
            policy["spec"],
            serde_json::json!({"podSelector":named("tenir-keeper")["podSelector"],"policyTypes":["Ingress"],"ingress":rules})
        );
    }
}

/// The tokens by which the Slack process, the console, the agent and the
/// keeper know each other follow the charter: the Job `tenir-chat-tokens`
/// makes the agent's always, Slack's with the slack entry and the console's
/// with the console entry, and the agent takes the question of each caller
/// that runs, and of no other.
#[test]
fn the_chat_tokens_and_the_agent_s_doors_follow_slack_and_the_console() {
    let packs = Index::builtin().expect("the packs in packs/ load");
    let tenir = packs.get("tenir").expect("the tenir pack");
    let charter = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/charters/valid/lab.yaml"),
    )
    .unwrap();
    let platform = format!(
        "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.4.0\ncomponents:\n  - name: tenir\n    pack: tenir\n    version: {}\n    parameters: {{ recordRepository: https://github.com/acme/record.git }}\n    reason: Tenir keeps this cluster.\n",
        tenir.pin.version()
    );
    let tree = |extra: &str| {
        let (record, errors) = Snapshot::from_files(
            [
                (
                    "charter/lab.yaml".to_owned(),
                    format!("{charter}{extra}").into_bytes(),
                ),
                (
                    "platform/lab/platform.yaml".to_owned(),
                    platform.clone().into_bytes(),
                ),
            ]
            .into(),
        );
        assert!(errors.is_empty(), "{errors:#?}");
        render(&record, &Name::new("lab").unwrap(), &packs, &ArgoCd).unwrap()
    };
    let slack = "slack:\n  channels: [C0123456789]\n";
    let console = "console:\n  address: https://tenir.example.com\n";
    // What the Job makes, what its Role may read, what the agent mounts and
    // whose pods may reach it.
    let seen = |tree: &Generated| {
        let agent = objects(tree, "platform/lab/system/tenir/agent.yaml");
        let job = agent
            .iter()
            .find(|o| o["kind"] == "Job" && o["metadata"]["name"] == "tenir-chat-tokens")
            .expect("the Job tenir-chat-tokens");
        let pod = &job["spec"]["template"]["spec"];
        let made: Vec<String> = pod["initContainers"]
            .as_array()
            .unwrap()
            .iter()
            .chain(pod["containers"].as_array().unwrap())
            .map(|c| {
                let args = c["args"].as_array().unwrap();
                let at = args.iter().position(|a| a == "--name").unwrap();
                args[at + 1].as_str().unwrap().to_owned()
            })
            .collect();
        let role = agent
            .iter()
            .find(|o| o["kind"] == "Role" && o["metadata"]["name"] == "tenir-chat-tokens")
            .unwrap();
        assert_eq!(role["rules"][1]["resourceNames"], serde_json::json!(made));
        let answering = agent
            .iter()
            .find(|o| o["kind"] == "Deployment" && o["metadata"]["name"] == "tenir-agent")
            .unwrap();
        let mounted: Vec<String> = answering["spec"]["template"]["spec"]["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["secret"]["secretName"].as_str().unwrap().to_owned())
            .collect();
        let policy = agent
            .iter()
            .find(|o| o["kind"] == "NetworkPolicy" && o["metadata"]["name"] == "tenir-agent")
            .unwrap();
        let callers: Vec<String> = policy["spec"]["ingress"][0]["from"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                f["podSelector"]["matchLabels"]["app.kubernetes.io/name"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        (made, mounted, callers)
    };
    assert_eq!(
        seen(&tree(slack)),
        (
            vec![
                "tenir-agent".into(),
                "tenir-agent-door".into(),
                "tenir-slack-keeper".into()
            ],
            vec!["tenir-agent".into(), "tenir-agent-door".into()],
            vec!["tenir-slack".into()],
        ),
        "Slack alone"
    );
    let alone = tree(console);
    assert!(
        objects(&alone, "platform/lab/system/tenir/slack.yaml").is_empty(),
        "no Slack process without the slack entry"
    );
    assert_eq!(
        seen(&alone),
        (
            vec![
                "tenir-agent".into(),
                "tenir-console-keeper".into(),
                "tenir-console-agent".into()
            ],
            vec!["tenir-agent".into(), "tenir-console-agent".into()],
            vec!["tenir-console".into()],
        ),
        "the console alone"
    );
    assert_eq!(
        seen(&tree(&format!("{slack}{console}"))),
        (
            vec![
                "tenir-agent".into(),
                "tenir-agent-door".into(),
                "tenir-slack-keeper".into(),
                "tenir-console-keeper".into(),
                "tenir-console-agent".into()
            ],
            vec![
                "tenir-agent".into(),
                "tenir-agent-door".into(),
                "tenir-console-agent".into()
            ],
            vec!["tenir-slack".into(), "tenir-console".into()],
        ),
        "both"
    );
    // The keeper mounts the console's token for the keeper, never the one
    // the agent knows the console by.
    let keeper = objects(&alone, "platform/lab/system/tenir/keeper.yaml");
    let keeper = keeper
        .iter()
        .find(|o| o["kind"] == "Deployment")
        .unwrap()
        .to_string();
    assert!(keeper.contains("tenir-console-keeper"));
    assert!(!keeper.contains("tenir-console-agent"));
}

/// Tenir's console runs only where the charter names it, as one replica,
/// since its sessions live in its memory. Its account has no right on the
/// cluster and mounts no token. Its pod holds the `tenir` app's client
/// secret and the two tokens the keeper and the agent know it by, and
/// neither Tenir's key, the model key nor a Slack token. Anything may reach
/// its port, through ops' ingress, and it reaches the keeper, the agent,
/// DNS and HTTPS outside the private ranges, nothing else. The keeper's pod
/// mounts neither the console's client secret nor its token for the agent,
/// nor the model key or the Slack tokens.
#[test]
fn the_console_mounts_only_its_own_secrets() {
    let packs = Index::builtin().expect("the packs in packs/ load");
    let tenir = packs.get("tenir").expect("the tenir pack");
    let charter = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/charters/valid/lab.yaml"),
    )
    .unwrap();
    let platform = format!(
        "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.4.0\ncomponents:\n  - name: tenir\n    pack: tenir\n    version: {}\n    parameters: {{ recordRepository: https://github.com/acme/record.git }}\n    reason: Tenir keeps this cluster.\n",
        tenir.pin.version()
    );
    let tree = |extra: &str| {
        let (record, errors) = Snapshot::from_files(
            [
                (
                    "charter/lab.yaml".to_owned(),
                    format!("{charter}{extra}").into_bytes(),
                ),
                (
                    "platform/lab/platform.yaml".to_owned(),
                    platform.clone().into_bytes(),
                ),
            ]
            .into(),
        );
        assert!(errors.is_empty(), "{errors:#?}");
        render(&record, &Name::new("lab").unwrap(), &packs, &ArgoCd).unwrap()
    };
    let path = "platform/lab/system/tenir/console.yaml";
    // Without the entry, the file holds nothing, and Argo CD prunes what it
    // held: removing the entry removes the console.
    assert!(
        objects(&tree(""), path).is_empty(),
        "no console without the console entry"
    );
    let with = tree("console:\n  address: https://tenir.example.com\n  actForPeople: true\n");
    let console = objects(&with, path);
    let named: Vec<(&str, &str)> = console
        .iter()
        .map(|o| {
            (
                o["kind"].as_str().unwrap(),
                o["metadata"]["name"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        named,
        [
            ("ServiceAccount", "tenir-console"),
            ("Service", "tenir-console"),
            ("Deployment", "tenir-console"),
            ("NetworkPolicy", "tenir-console"),
        ],
        "no Role, no binding, no Ingress and no Secret"
    );
    assert_eq!(console[0]["automountServiceAccountToken"], false);
    let deployment = &console[2];
    assert_eq!(
        deployment["spec"]["replicas"], 1,
        "its sessions are in its memory"
    );
    let pod = &deployment["spec"]["template"]["spec"];
    assert_eq!(pod["serviceAccountName"], "tenir-console");
    assert_eq!(pod["automountServiceAccountToken"], false);
    let container = &pod["containers"][0];
    assert_eq!(container["args"], serde_json::json!(["console"]));
    let env = |name: &str| -> Value {
        container["env"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("the console's {name}"))
    };
    assert_eq!(
        env("TENIR_CONSOLE_ADDRESS")["value"],
        "https://tenir.example.com"
    );
    assert_eq!(env("TENIR_CONSOLE_ACT_FOR_PEOPLE")["value"], "true");
    assert_eq!(
        env("TENIR_GITHUB_CLIENT_ID")["valueFrom"]["secretKeyRef"],
        serde_json::json!({ "name": "tenir-github-app", "key": "client-id" }),
        "the app's client ID alone, never its key"
    );
    let volumes = pod["volumes"].as_array().unwrap();
    assert_eq!(volumes.len(), 1, "{volumes:#?}");
    let held: Vec<(String, String)> = volumes[0]["projected"]["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| {
            let items = source["secret"]["items"].as_array().unwrap();
            assert_eq!(items.len(), 1, "one key of each Secret");
            (
                source["secret"]["name"].as_str().unwrap().to_owned(),
                items[0]["key"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        held,
        [
            ("tenir-console".to_owned(), "client-secret".to_owned()),
            ("tenir-console-keeper".to_owned(), "token".to_owned()),
            ("tenir-console-agent".to_owned(), "token".to_owned()),
        ]
    );
    let seen = format!("{} {}", pod["volumes"], container["env"]);
    for elsewhere in [
        "private-key",
        "tenir-agent-model",
        "\"tenir-slack\"",
        "bot-token",
        "app-token",
        "\"tenir-agent\"",
        "tenir-agent-door",
    ] {
        assert!(
            !seen.contains(elsewhere),
            "the console holds no {elsewhere}: {seen}"
        );
    }
    // No Role or binding of Tenir's gives its account a right.
    for file in with.files.keys() {
        let file = file.to_string();
        if !file.starts_with("platform/lab/system/tenir/") || !file.ends_with(".yaml") {
            continue;
        }
        for object in objects(&with, &file) {
            if object["kind"] == "RoleBinding" || object["kind"] == "ClusterRoleBinding" {
                let subjects = object["subjects"].to_string();
                assert!(!subjects.contains("tenir-console"), "{file}: {subjects}");
            }
        }
    }
    // Anything may reach its port; it reaches the keeper, the agent, DNS
    // and HTTPS outside the private ranges.
    let policy = &console[3]["spec"];
    assert_eq!(
        policy["policyTypes"],
        serde_json::json!(["Ingress", "Egress"])
    );
    assert_eq!(
        policy["ingress"],
        serde_json::json!([{ "ports": [{ "protocol": "TCP", "port": 8070 }] }])
    );
    let pods = |name: &str| serde_json::json!([{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": name } } }]);
    assert_eq!(
        policy["egress"],
        serde_json::json!([
            { "to": pods("tenir-keeper"), "ports": [{ "protocol": "TCP", "port": 8080 }] },
            { "to": pods("tenir-agent"), "ports": [{ "protocol": "TCP", "port": 8090 }] },
            {
                "to": [{
                    "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "kube-system" } },
                    "podSelector": { "matchLabels": { "k8s-app": "kube-dns" } },
                }],
                "ports": [{ "protocol": "UDP", "port": 53 }, { "protocol": "TCP", "port": 53 }],
            },
            {
                "to": [{ "ipBlock": {
                    "cidr": "0.0.0.0/0",
                    "except": ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10", "169.254.0.0/16", "127.0.0.0/8"],
                } }],
                "ports": [{ "protocol": "TCP", "port": 443 }],
            },
        ])
    );
    // The keeper knows the console by the console's token for it, and
    // mounts nothing else of the console's, nor the model key or the Slack
    // tokens.
    let keeper = objects(&with, "platform/lab/system/tenir/keeper.yaml");
    let keeper = keeper.iter().find(|o| o["kind"] == "Deployment").unwrap();
    let mounted: Vec<&str> = keeper["spec"]["template"]["spec"]["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["secret"]["secretName"].as_str())
        .collect();
    assert!(mounted.contains(&"tenir-console-keeper"), "{mounted:?}");
    for elsewhere in [
        "tenir-console",
        "tenir-console-agent",
        "tenir-agent-model",
        "tenir-slack",
    ] {
        assert!(
            !mounted.contains(&elsewhere),
            "the keeper mounts no {elsewhere}: {mounted:?}"
        );
    }
}

/// The keeper may create a run's Job in each team's runs namespace, and
/// nothing else there: `tenir run` under its own account.
#[test]
fn the_keeper_creates_run_jobs_in_the_runs_namespaces_and_nothing_else() {
    let tree = everything("workloads");
    let runs = tree
        .files
        .keys()
        .map(ToString::to_string)
        .find(|p| p.starts_with("platform/lab/system/tenir-runs-") && p.ends_with("/runs.yaml"))
        .expect("a team's runs namespace");
    let objects = objects(&tree, &runs);
    let role = objects
        .iter()
        .find(|o| o["kind"] == "Role" && o["metadata"]["name"] == "tenir-keeper-runs")
        .expect("the keeper's Role there");
    assert_eq!(
        role["rules"],
        serde_json::json!([{ "apiGroups": ["batch"], "resources": ["jobs"], "verbs": ["create"] }])
    );
    let binding = objects
        .iter()
        .find(|o| o["kind"] == "RoleBinding" && o["metadata"]["name"] == "tenir-keeper-runs")
        .expect("its binding");
    assert_eq!(
        binding["subjects"],
        serde_json::json!([{ "kind": "ServiceAccount", "name": "tenir-keeper", "namespace": "tenir-system" }])
    );
}

/// AX reads Secrets in its own namespace and in each team's runs
/// namespace, where the credentials are, and nowhere else: no cluster role.
#[test]
fn ax_reads_the_secrets_of_its_namespace_and_of_the_runs_namespaces_only() {
    let tree = everything("workloads");
    let all: Vec<Value> = tree
        .files
        .iter()
        .filter(|(path, _)| path.to_string().ends_with(".yaml"))
        .flat_map(|(_, bytes)| {
            serde_saphyr::from_multiple::<Value>(std::str::from_utf8(bytes).unwrap()).unwrap()
        })
        .collect();
    assert!(
        !all.iter()
            .any(|o| o["kind"] == "ClusterRole" && o["metadata"]["name"] == "ax-server"),
        "AX has no cluster role"
    );
    let bound: Vec<String> = all
        .iter()
        .filter(|o| {
            o["kind"] == "RoleBinding"
                && o["subjects"]
                    .as_array()
                    .is_some_and(|s| s.iter().any(|s| s["name"] == "ax-server"))
        })
        .map(|o| {
            o["metadata"]["namespace"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    assert!(bound.contains(&"ax-system".to_owned()), "{bound:?}");
    assert!(
        bound.iter().any(|n| n.starts_with("tenir-runs-")),
        "{bound:?}"
    );
    assert!(
        bound
            .iter()
            .all(|n| n == "ax-system" || n.starts_with("tenir-runs-")),
        "{bound:?}"
    );
}

/// A record tree of `fixtures/records/trees/`, with `edit` applied to the
/// text of its platform file, rendered for `lab`.
fn tree_rendered(tree: &str, edit: &dyn Fn(&str) -> String) -> Generated {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees");
    let (record, errors) = Snapshot::from_dir(&root.join(tree)).expect("readable");
    assert!(errors.is_empty(), "{tree}: {errors:#?}");
    let mut files = record.files.clone();
    let platform = files
        .get_mut("platform/lab/platform.yaml")
        .expect("a platform");
    *platform = edit(std::str::from_utf8(platform).unwrap()).into_bytes();
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{tree}: {errors:#?}");
    let packs = Index::builtin().expect("the packs in packs/ load");
    render(&record, &Name::new("lab").unwrap(), &packs, &ArgoCd)
        .unwrap_or_else(|e| panic!("{tree}: {e:#?}"))
}

/// Each generated file's wave, lowest first, and every object that carries
/// sync options.
fn waves(tree: &Generated) -> String {
    let mut files = Vec::new();
    let mut options = Vec::new();
    for (path, bytes) in &tree.files {
        if !matches!(path, RecordPath::Generated { .. }) {
            continue;
        }
        let objects: Vec<Value> =
            serde_saphyr::from_multiple(std::str::from_utf8(bytes).unwrap()).unwrap();
        let objects: Vec<&Value> = objects.iter().filter(|o| !o.is_null()).collect();
        // Such as Tenir's Slack files, with Slack off.
        if objects.is_empty() {
            files.push((u32::MAX, format!("  - {path}, no object")));
            continue;
        }
        let annotation = |o: &Value, key: &str| -> Option<String> {
            o["metadata"]["annotations"][key]
                .as_str()
                .map(str::to_owned)
        };
        let wave: u32 = annotation(objects[0], "argocd.argoproj.io/sync-wave")
            .expect("a wave")
            .parse()
            .unwrap();
        assert!(
            objects
                .iter()
                .all(|o| annotation(o, "argocd.argoproj.io/sync-wave") == Some(wave.to_string())),
            "{path}: one wave for the file"
        );
        files.push((wave, format!("{wave:>3} {path}")));
        for o in &objects {
            if let Some(set) = annotation(o, "argocd.argoproj.io/sync-options") {
                options.push(format!(
                    "{}/{}: {set}",
                    o["kind"].as_str().unwrap(),
                    o["metadata"]["name"].as_str().unwrap()
                ));
            }
        }
    }
    files.sort();
    let files: Vec<String> = files.into_iter().map(|(_, line)| line).collect();
    format!(
        "{}\n\nsync options:\n{}\n",
        files.join("\n"),
        options.join("\n")
    )
}

/// `tenir-system`'s retry, as the platform's render of Argo CD's
/// applications sets it.
fn retry(tree: &Generated) -> Option<Value> {
    objects(tree, "platform/lab/system/argo-cd/applications.yaml")
        .into_iter()
        .find(|o| o["metadata"]["name"] == "tenir-system")
        .expect("tenir-system")["spec"]["syncPolicy"]
        .get("retry")
        .cloned()
}

/// A first build applies the whole platform in one sync, in this order:
/// Agent Substrate's steps first, then Tenir's, the worker pool's and AX's.
/// Only the `WorkerPool`, whose definition Agent Substrate's installer Job
/// makes, skips the dry run while its definition is missing. `tenir-system`
/// is tried once while the build is under way.
#[test]
fn a_first_build_s_waves() {
    let building = tree_rendered("building", &str::to_owned);
    insta::assert_snapshot!(waves(&building));
    assert_eq!(retry(&building), Some(serde_json::json!({ "limit": 0 })));
}

/// The build ends: the platform is built, and `tenir-system` has Argo CD's
/// own retries again. That is the one generated file the end changes.
#[test]
fn a_built_platform_has_argo_cd_s_retries_again() {
    let building = tree_rendered("building", &str::to_owned);
    let done = tree_rendered("building", &|text: &str| {
        let (head, rest) = text.split_once("build:\n").unwrap();
        let (_, components) = rest.split_once("components:\n").unwrap();
        format!("{head}components:\n{components}")
    });
    assert_eq!(retry(&done), None);
    let changed: Vec<String> = done
        .files
        .iter()
        .filter(|(path, bytes)| building.files.get(*path) != Some(*bytes))
        .map(|(path, _)| path.to_string())
        .collect();
    assert_eq!(changed, ["platform/lab/system/argo-cd/applications.yaml"]);
}

/// Without Agent Substrate on the platform, Tenir's keeper comes first, and
/// the platform being empty, `tenir-system` is still tried once: after an
/// undo, the next build is.
#[test]
fn without_agent_substrate_tenir_comes_first() {
    let undone = tree_rendered("building", &|text: &str| {
        let platform: Value = serde_saphyr::from_str(text).unwrap();
        let mut platform = platform.as_object().unwrap().clone();
        platform.remove("build");
        let components: Vec<Value> = platform["components"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["pack"] == "argo-cd" || c["pack"] == "tenir")
            .cloned()
            .collect();
        platform.insert("components".into(), Value::Array(components));
        serde_saphyr::to_string(&Value::Object(platform)).unwrap()
    });
    let keeper = objects(&undone, "platform/lab/system/tenir/keeper.yaml");
    assert_eq!(
        keeper[0]["metadata"]["annotations"]["argocd.argoproj.io/sync-wave"],
        "0"
    );
    assert_eq!(retry(&undone), Some(serde_json::json!({ "limit": 0 })));
}

/// The sizes that preflight tells come from the packs' data, not from code:
/// Agent Substrate's from its parameters, 500Gi from the default class
/// unless the charter's database volume says otherwise.
#[test]
fn the_packs_name_the_volumes_they_claim_from_the_default_storage_class() {
    let packs = Index::builtin().expect("the packs in packs/ load");
    let claimed = |pack: &str, values: &[(&str, &str)]| -> Option<Claim> {
        let pack = packs.packs().find(|p| p.name.as_str() == pack)?;
        let claims = pack
            .requires
            .iter()
            .find(|r| r.id.as_str() == "default-storage-class")?
            .claims
            .as_ref()?;
        Some(claims.claim(pack, |name| {
            values
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| (*v).to_owned())
        }))
    };
    let claim = |size: &str, storage_class: Option<&str>| {
        Some(Claim {
            size: size.to_owned(),
            storage_class: storage_class.map(str::to_owned),
            from_parameters: true,
        })
    };
    assert_eq!(claimed("agent-substrate", &[]), claim("500Gi", None));
    assert_eq!(
        claimed(
            "agent-substrate",
            &[
                ("databaseVolumeSize", "100Gi"),
                ("databaseStorageClass", "standard-rwo")
            ]
        ),
        claim("100Gi", Some("standard-rwo"))
    );
    // AX's size is fixed: no parameter of the charter sets it.
    assert_eq!(
        claimed("ax", &[]),
        Some(Claim {
            size: "10Gi".to_owned(),
            storage_class: None,
            from_parameters: false,
        })
    );
}

/// The record of `case` with its charter's `mustReuse.registry` swapped for
/// `registry`, a block of the charter's own.
fn with_registry(case: &str, registry: &str) -> Generated {
    let dir = fixtures().join(case);
    let mut files = BTreeMap::new();
    for entry in walk(&dir) {
        let path = entry
            .strip_prefix(&dir)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let mut bytes = std::fs::read(&entry).unwrap();
        if path == "charter/lab.yaml" {
            let text = String::from_utf8(bytes).unwrap();
            let older = text
                .lines()
                .find(|l| l.trim_start().starts_with("registry:"))
                .map(|l| format!("{l}\n"))
                .unwrap_or_default();
            // A `mustReuse` left with nothing under it is an empty map.
            let kept: Vec<String> = text
                .replace(&older, "")
                .lines()
                .map(str::to_owned)
                .collect();
            let lines: Vec<String> = kept
                .iter()
                .enumerate()
                .map(|(i, line)| {
                    let empty = kept.get(i + 1).is_none_or(|next| !next.starts_with(' '));
                    if line == "mustReuse:" && empty {
                        "mustReuse: {}".to_owned()
                    } else {
                        line.clone()
                    }
                })
                .collect();
            bytes = format!("{}\n{registry}", lines.join("\n")).into_bytes();
        }
        files.insert(path, bytes);
    }
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{case}: {errors:#?}");
    let packs = Index::builtin().expect("the packs in packs/ load");
    render(&record, &Name::new("lab").unwrap(), &packs, &ArgoCd)
        .unwrap_or_else(|e| panic!("{case}: {e:#?}"))
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

/// A charter that names no mirror has every pack image pulled from where the
/// release pins it, and one that names a mirror has them pulled from there,
/// as `mustReuse.registry` did.
#[test]
fn pack_images_come_from_the_mirror_alone() {
    let image = |tree: &Generated| {
        objects(tree, "platform/lab/system/ax/server.yaml")[1]["spec"]["template"]["spec"]
            ["containers"][0]["image"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let pinned = with_registry(
        "ax/built",
        "registry: { wraps: localhost:5001/tenir, pushSecret: acme-registry-push }\n",
    );
    let packs = Index::builtin().unwrap();
    let ax = packs.get("ax").unwrap();
    assert_eq!(image(&pinned), ax.images["server"].to_string());

    let mirrored = with_registry(
        "ax/built",
        "registry: { wraps: localhost:5001/agents, mirror: localhost:5001/tenir, pushSecret: acme-registry-push }\n",
    );
    assert_eq!(image(&mirrored), image(&rendered("ax/built")));
    assert!(image(&mirrored).starts_with("localhost:5001/tenir/ax-server:"));
}

/// A platform with a door, under a charter that names its registry with the
/// `registry` block. Tenir writes no Secret in any namespace; Tenir's own
/// accounts in `tenir-system` name the charter's pull secret, and the door's
/// key relay runs the image the keeper runs.
///
/// The door's account, in `tenir-door`, names the charter's pull Secret too:
/// the key relay runs Tenir's image. Tenir copies no Secret
/// there; the user makes it in `tenir-door` as in Tenir's own namespace.
/// Without a pull Secret in the charter, the account names none.
#[test]
fn the_door_s_account_names_the_charter_s_pull_secret_and_tenir_writes_no_secret() {
    let packs = Index::builtin().expect("the packs in packs/ load");
    let tenir = packs.get("tenir").expect("the tenir pack");
    let system = |pull: Option<&str>| -> Vec<(String, Value)> {
        let charter = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/records/charters/valid/lab.yaml"),
        )
        .unwrap()
        .replace("  registry: ghcr.io/acme/agents\n", "");
        let charter = format!(
            "{charter}registry:\n  wraps: registry.example.com/acme/agents\n  pushSecret: acme-registry-push\n{}",
            pull.map(|p| format!("  pullSecret: {p}\n"))
                .unwrap_or_default()
        );
        let dir = fixtures().join("door");
        let mut files = BTreeMap::new();
        for entry in walk(&dir) {
            let path = entry
                .strip_prefix(&dir)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let mut bytes = std::fs::read(&entry).unwrap();
            if path == "platform/lab/platform.yaml" {
                let text = String::from_utf8(bytes).unwrap();
                // The component goes before the placed agents.
                let (text, agents) = text.split_once("agents:\n").unwrap();
                bytes = format!(
                    "{text}  - name: tenir\n    pack: tenir\n    version: {}\n    parameters: {{ recordRepository: https://github.com/acme/record.git, image: \"registry.example.com/acme/tenir@sha256:{}\" }}\n    reason: Tenir keeps this cluster.\nagents:\n{agents}",
                    tenir.pin.version(),
                    "c".repeat(64)
                )
                .into_bytes();
            }
            files.insert(path, bytes);
        }
        files.insert("charter/lab.yaml".to_owned(), charter.into_bytes());
        let (record, errors) = Snapshot::from_files(files);
        assert!(errors.is_empty(), "{errors:#?}");
        let tree = render(&record, &Name::new("lab").unwrap(), &packs, &ArgoCd).unwrap();
        tree.files
            .keys()
            .map(ToString::to_string)
            .filter(|p| p.starts_with("platform/lab/system/") && p.ends_with(".yaml"))
            .flat_map(|p| objects(&tree, &p).into_iter().map(move |o| (p.clone(), o)))
            .collect()
    };
    let accounts = |system: &[(String, Value)], prefix: &str| -> Vec<Value> {
        system
            .iter()
            .filter(|(p, o)| p.starts_with(prefix) && o["kind"] == "ServiceAccount")
            .map(|(_, o)| o.clone())
            .collect()
    };
    let named = system(Some("acme-registry-pull"));
    for (path, object) in &named {
        assert_ne!(object["kind"], "Secret", "{path} renders a Secret");
    }
    let tenir_accounts = accounts(&named, "platform/lab/system/tenir/");
    assert!(!tenir_accounts.is_empty());
    for account in tenir_accounts {
        assert_eq!(
            account["imagePullSecrets"],
            serde_json::json!([{ "name": "acme-registry-pull" }]),
            "a Tenir service account names the charter's pull Secret in its imagePullSecrets"
        );
    }
    let door = accounts(&named, "platform/lab/system/door/");
    assert_eq!(door.len(), 1);
    assert_eq!(door[0]["metadata"]["namespace"], "tenir-door");
    assert_eq!(
        door[0]["imagePullSecrets"],
        serde_json::json!([{ "name": "acme-registry-pull" }]),
        "the door's account names the charter's pull Secret in its imagePullSecrets, which the user makes in tenir-door"
    );
    let deployment = named
        .iter()
        .find(|(p, o)| p.ends_with("/door/door.yaml") && o["kind"] == "Deployment")
        .map(|(_, o)| o)
        .unwrap();
    assert_eq!(
        deployment["spec"]["template"]["spec"]["serviceAccountName"],
        "door"
    );
    let relay = deployment["spec"]["template"]["spec"]["initContainers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "key-relay")
        .unwrap();
    assert_eq!(
        relay["image"],
        format!("registry.example.com/acme/tenir@sha256:{}", "c".repeat(64)),
        "the key relay runs the image the keeper runs"
    );
    // No pull Secret in the charter: the door's account names none, and no
    // Secret is written either.
    let unnamed = system(None);
    for (path, object) in &unnamed {
        assert_ne!(object["kind"], "Secret", "{path} renders a Secret");
    }
    let door = accounts(&unnamed, "platform/lab/system/door/");
    assert_eq!(door.len(), 1);
    assert!(
        door[0].get("imagePullSecrets").is_none(),
        "no pull Secret in the charter, no imagePullSecrets on the door's account"
    );
}

/// The keeper reads the registry with the Secret the charter names, and
/// never without it; every service account of Tenir's names the charter's
/// pull secret; and no Secret is rendered. A charter with the older
/// `mustReuse.registry` renders the Secrets it always did.
#[test]
fn the_keeper_and_its_accounts_use_the_secrets_the_charter_names() {
    let packs = Index::builtin().expect("the packs in packs/ load");
    let tenir = packs.get("tenir").expect("the tenir pack");
    let older = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/charters/valid/lab.yaml"),
    )
    .unwrap();
    let without = older.replace("  registry: ghcr.io/acme/agents\n", "");
    assert_ne!(older, without, "lab.yaml names a registry in mustReuse");
    let platform = format!(
        "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.4.0\ncomponents:\n  - name: tenir\n    pack: tenir\n    version: {}\n    parameters: {{ recordRepository: https://github.com/acme/record.git }}\n    reason: Tenir keeps this cluster.\n",
        tenir.pin.version()
    );
    let tree = |charter: String| {
        let (record, errors) = Snapshot::from_files(
            [
                ("charter/lab.yaml".to_owned(), charter.into_bytes()),
                (
                    "platform/lab/platform.yaml".to_owned(),
                    platform.clone().into_bytes(),
                ),
            ]
            .into(),
        );
        assert!(errors.is_empty(), "{errors:#?}");
        render(&record, &Name::new("lab").unwrap(), &packs, &ArgoCd).unwrap()
    };
    let all = |tree: &Generated| -> Vec<Value> {
        tree.files
            .keys()
            .map(ToString::to_string)
            .filter(|p| p.starts_with("platform/lab/system/tenir/"))
            .flat_map(|p| objects(tree, &p))
            .collect()
    };
    let config = |tree: &Generated| {
        objects(tree, "platform/lab/system/tenir/keeper.yaml")[0]["data"].clone()
    };
    let read_volume = |tree: &Generated| {
        let deployment = objects(tree, "platform/lab/system/tenir/keeper.yaml")
            .into_iter()
            .find(|o| o["kind"] == "Deployment")
            .unwrap();
        deployment["spec"]["template"]["spec"]["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == "registry-read")
            .cloned()
            .unwrap()
    };
    // What each service account names for kubelet's pulls.
    let pull_secrets = |tree: &Generated| -> Vec<Value> {
        all(tree)
            .into_iter()
            .filter(|o| o["kind"] == "ServiceAccount")
            .map(|o| o["imagePullSecrets"].clone())
            .collect()
    };

    let named = tree(format!(
        "{without}registry:\n  wraps: ghcr.io/acme/agents\n  pushSecret: acme-registry-push\n  readSecret: acme-registry-read\n  pullSecret: acme-registry-pull\n"
    ));
    assert_eq!(config(&named)["TENIR_REGISTRY_READ"], "required");
    assert_eq!(
        config(&named)["TENIR_REGISTRY_READ_SECRET"],
        "acme-registry-read"
    );
    assert_eq!(
        read_volume(&named)["secret"]["secretName"],
        "acme-registry-read"
    );
    assert_eq!(read_volume(&named)["secret"]["optional"], true);
    let named_on = pull_secrets(&named);
    assert!(
        named_on.len() >= 2,
        "the keeper's, the trial's and the engine's service accounts"
    );
    assert!(
        named_on
            .iter()
            .all(|p| p == &serde_json::json!([{ "name": "acme-registry-pull" }])),
        "every service account names the charter's pull secret"
    );
    assert!(
        all(&named).iter().all(|o| o["kind"] != "Secret"),
        "no Secret is rendered"
    );

    // Without readSecret, the keeper reads with the push Secret.
    let push_only = tree(format!(
        "{without}registry: {{ wraps: ghcr.io/acme/agents, pushSecret: acme-registry-push }}\n"
    ));
    assert_eq!(
        read_volume(&push_only)["secret"]["secretName"],
        "acme-registry-push"
    );
    assert_eq!(
        config(&push_only)["TENIR_REGISTRY_READ_SECRET"],
        "acme-registry-push"
    );
    assert!(pull_secrets(&push_only).iter().all(Value::is_null));

    // The older form, and no registry at all, render what they always did.
    for charter in [older, without] {
        let tree = tree(charter);
        assert!(config(&tree).get("TENIR_REGISTRY_READ").is_none());
        assert!(config(&tree).get("TENIR_REGISTRY_READ_SECRET").is_none());
        assert_eq!(
            read_volume(&tree)["secret"]["secretName"],
            "tenir-registry-read"
        );
        assert!(pull_secrets(&tree).iter().all(Value::is_null));
    }
}

/// The page that takes a person to an empty cluster names every namespace
/// and every cluster-wide object that a pack installs by a name of its own:
/// one that a pack adds later must be added there too.
#[test]
fn the_uninstalling_page_names_every_cluster_wide_object_of_the_packs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let page = std::fs::read_to_string(root.join("docs/guides/uninstalling.md")).unwrap();
    let removes: Vec<&str> = page
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("kubectl delete ") || l.starts_with("kubectl -n "))
        .collect();
    let wide = [
        "APIService",
        "ClusterRole",
        "ClusterRoleBinding",
        "ClusterTrustBundle",
        "CustomResourceDefinition",
        "MutatingWebhookConfiguration",
        "Namespace",
        "PriorityClass",
        "StorageClass",
        "ValidatingAdmissionPolicy",
        "ValidatingAdmissionPolicyBinding",
        "ValidatingWebhookConfiguration",
    ];
    let mut seen = 0;
    let mut missing = Vec::new();
    let mut folders = Vec::new();
    for pack in std::fs::read_dir(root.join("packs")).unwrap() {
        let pack = pack.unwrap().path();
        folders.push(pack.join("templates"));
        // AX's upstream files are not what its templates install.
        if !pack.ends_with("ax") {
            folders.push(pack.join("upstream"));
        }
    }
    folders.retain(|f| f.is_dir());
    assert!(folders.len() > 10, "{folders:#?}");
    for folder in folders {
        for file in std::fs::read_dir(folder).unwrap() {
            let file = file.unwrap().path();
            let text = std::fs::read_to_string(&file).unwrap();
            for document in text.split("\n---") {
                let kind = document.lines().find_map(|l| l.strip_prefix("kind: "));
                // What goes with no namespace of a pack's own.
                let shared = document.lines().any(|l| l == "  namespace: kube-system");
                let Some(kind) = kind.filter(|k| shared || wide.contains(&k.trim())) else {
                    continue;
                };
                let name = document
                    .lines()
                    .skip_while(|l| *l != "metadata:")
                    .find_map(|l| l.strip_prefix("  name: "))
                    .unwrap_or_else(|| panic!("a {kind} without a name in {}", file.display()))
                    .trim_matches('"');
                // A namespace that is a parameter: checked by its default below.
                if name.contains("{{") {
                    continue;
                }
                seen += 1;
                if !removes
                    .iter()
                    .any(|l| l.split_whitespace().any(|word| word == name))
                {
                    missing.push(format!("{kind} {name}, from {}", file.display()));
                }
            }
        }
    }
    for namespace in [
        "argocd",
        "ate-system",
        "ax-system",
        "tenir-system",
        "tenir-workers",
    ] {
        assert!(
            removes
                .iter()
                .any(|l| l.starts_with("kubectl delete namespace ") && l.contains(namespace)),
            "the page does not delete {namespace}"
        );
    }
    assert!(seen > 10, "only {seen} objects were read");
    assert!(
        missing.is_empty(),
        "docs/guides/uninstalling.md deletes none of these:\n{}",
        missing.join("\n")
    );
}
