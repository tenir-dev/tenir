// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The renderer's agent file: the template built once,
//! the egress rules from the reach, and the whole file from the record.

use std::path::{Path, PathBuf};

use tenir_packs::render::agent::{
    SESSION_DIR, actor_template, agent_file, config_map, egress_rules,
};
use tenir_packs::render::runs_namespace;
use tenir_record::agent::egress::EgressRule;
use tenir_record::agent::template::{cpu_millicores, memory_bytes};
use tenir_record::agent::{AgentFile, KeptDir, SessionVersion, UrlPath};
use tenir_record::charter::Credential;
use tenir_record::values::{ImageRef, Quantity, WorkloadRef};
use tenir_record::workload::Workload;
use tenir_record::{Name, Snapshot, Validate};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn name(text: &str) -> Name {
    Name::new(text).unwrap()
}

fn version(name_: &str, image: &str, cpu: &str, files: &[&str]) -> SessionVersion {
    SessionVersion {
        name: name(name_),
        image: ImageRef::parse(&format!(
            "registry.example/agents/release-helper@sha256:{}",
            image.repeat(64)
        ))
        .unwrap(),
        ready: Some(UrlPath::parse("/healthz").unwrap()),
        cpu: Quantity::parse(cpu).unwrap(),
        memory: Quantity::parse("2Gi").unwrap(),
        files: files.iter().map(|f| KeptDir::parse(f).unwrap()).collect(),
    }
}

fn template_of(v: &SessionVersion) -> tenir_record::agent::ActorTemplate {
    actor_template(&name("growth"), &name("release-helper"), v, None).unwrap()
}

#[test]
fn the_design_s_release_helper_has_the_fixture_s_templates() {
    let text =
        std::fs::read_to_string(fixtures().join("agents/files/release-helper.yaml")).unwrap();
    let fixture = AgentFile::read(&text).unwrap();
    // The fixture holds the design's two versions, which list /data and
    // /cache in another order each.
    for v in &fixture.settings.versions {
        let built = template_of(v);
        let held = fixture.template_of(&v.name).unwrap();
        assert_eq!(built, held.template, "{}", v.name);
        assert_eq!(built.metadata.name, held.name, "{}", v.name);
    }
}

#[test]
fn versions_that_list_the_same_directories_in_another_order_have_the_same_volumes() {
    let one = template_of(&version("v1", "a", "1", &["/data", "/cache"]));
    let other = template_of(&version("v2", "b", "1", &["/cache", "/data"]));
    assert_eq!(one.volumes, other.volumes);
    assert_eq!(
        one.containers[0].volume_mounts,
        other.containers[0].volume_mounts
    );
    assert_eq!(one.durable_paths(), ["/cache", "/data"]);
    assert_ne!(one.metadata.name, other.metadata.name, "the image differs");
}

#[test]
fn an_agent_that_keeps_no_files_has_the_one_empty_durable_directory() {
    let t = template_of(&version("v1", "a", "1", &[]));
    assert_eq!(t.durable_paths(), [SESSION_DIR]);
    assert_eq!(t.volumes.len(), 2, "that one and the trust bundle");
    assert_eq!(t.volumes.last().unwrap().name, "trust");
}

#[test]
fn a_changed_input_changes_the_name_and_the_same_input_the_same_bytes() {
    let base = version("v1", "a", "1", &["/data"]);
    let one = template_of(&base);
    let again = template_of(&base);
    assert_eq!(
        serde_json::to_string(&one).unwrap(),
        serde_json::to_string(&again).unwrap()
    );
    let (agent, hash) = one.metadata.name.rsplit_once('-').unwrap();
    assert_eq!((agent, hash.len()), ("release-helper", 8));
    for changed in [
        version("v1", "b", "1", &["/data"]),
        version("v1", "a", "2", &["/data"]),
        version("v1", "a", "1", &["/other"]),
        version("v1", "a", "1", &["/data", "/more"]),
    ] {
        assert_ne!(template_of(&changed).metadata.name, one.metadata.name);
    }
    let mut ready = base.clone();
    ready.ready = Some(UrlPath::parse("/up").unwrap());
    assert_ne!(template_of(&ready).metadata.name, one.metadata.name);
    // The team's atespace is in the content.
    let other_team = actor_template(&name("claims"), &name("release-helper"), &base, None).unwrap();
    assert_ne!(other_team.metadata.name, one.metadata.name);
}

#[test]
fn a_version_without_a_ready_path_has_no_template() {
    let mut v = version("v1", "a", "1", &[]);
    v.ready = None;
    assert!(actor_template(&name("growth"), &name("a"), &v, None).is_err());
}

fn charter_with_credential(snapshot: &Snapshot) -> tenir_record::Charter {
    let mut charter = snapshot.charters[&name("lab")].clone();
    charter.credentials.insert(
        name("growth-openai"),
        serde_json::from_value::<Credential>(serde_json::json!({ "host": "api.openai.com" }))
            .unwrap(),
    );
    charter
}

fn tree() -> Snapshot {
    let (snapshot, errors) = Snapshot::from_dir(&fixtures().join("records/trees/agents")).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    snapshot
}

fn release_helper(snapshot: &Snapshot) -> (WorkloadRef, Workload) {
    let dir = snapshot.workload("growth", "release-helper").unwrap();
    (
        WorkloadRef {
            team: name("growth"),
            name: name("release-helper"),
        },
        dir.workload.clone(),
    )
}

/// The one live version that a record's workload gives: its own image.
fn only_version(workload: &Workload) -> SessionVersion {
    let image = workload.image.clone().expect("an agent's image");
    let digest = image.digest().unwrap().trim_start_matches("sha256:");
    SessionVersion::of(workload, name(&format!("v{}", &digest[..8])), image.clone()).unwrap()
}

#[test]
fn the_agents_of_the_record_tree_have_files_both_reads_accept() {
    let snapshot = tree();
    let charter = charter_with_credential(&snapshot);
    let (reference, workload) = release_helper(&snapshot);
    let version = only_version(&workload);
    let new = version.name.clone();
    let file = agent_file(
        &reference,
        &workload,
        vec![version],
        new.clone(),
        &charter,
        false,
    )
    .unwrap();
    assert_eq!(file.validate(), vec![]);
    let text = serde_saphyr::to_string(&file).unwrap();
    assert_eq!(AgentFile::read(&text).unwrap(), file);
    let driver = AgentFile::read_for_driver(&text).unwrap();
    assert!(driver.stray.is_empty());
    assert!(driver.usable(&new).is_some(), "{:#?}", driver.versions);
    assert_eq!(driver.egress, file.egress);

    let config = config_map(&reference.team, &file).unwrap();
    insta::assert_snapshot!(
        tenir_packs::render::agent::config_map_yaml("", &reference.team, &file)
            .map(|b| String::from_utf8(b).unwrap())
            .unwrap()
    );
    assert_eq!(config["metadata"]["namespace"], "tenir-runs-growth");
    assert_eq!(config["metadata"]["name"], "release-helper");
    assert_eq!(
        config["metadata"]["labels"]["tenir.dev/agent"],
        "release-helper"
    );
    assert_eq!(config["data"]["agent.yaml"].as_str().unwrap(), text);
}

#[test]
fn a_retiring_agent_s_file_says_so_and_still_passes() {
    let snapshot = tree();
    let charter = charter_with_credential(&snapshot);
    let (reference, workload) = release_helper(&snapshot);
    let v = only_version(&workload);
    let file = agent_file(
        &reference,
        &workload,
        vec![v.clone()],
        v.name,
        &charter,
        true,
    )
    .unwrap();
    assert!(file.retire);
}

fn rules(workload: &Workload, snapshot: &Snapshot) -> Vec<EgressRule> {
    egress_rules(
        &name("growth"),
        workload,
        &charter_with_credential(snapshot),
    )
    .unwrap()
}

#[test]
fn the_door_s_rule_is_there_only_when_the_workload_reaches_agents() {
    let snapshot = tree();
    let (_, mut workload) = release_helper(&snapshot);
    let door_rule: EgressRule =
        serde_json::from_value(tenir_packs::render::door::egress_rule()).unwrap();
    assert!(!rules(&workload, &snapshot).contains(&door_rule));
    workload.reach.agents = vec![WorkloadRef {
        team: name("claims"),
        name: name("triage-helper"),
    }];
    assert!(rules(&workload, &snapshot).contains(&door_rule));
}

/// An agent that names a model has the rule for the models' door, with a token
/// for that door alone, and one rule for each of its names.
#[test]
fn the_models_door_s_rule_is_there_only_when_the_workload_reaches_models() {
    use tenir_packs::render::{door, model_door};
    let snapshot = tree();
    let (_, mut workload) = release_helper(&snapshot);
    let agents: EgressRule = serde_json::from_value(door::egress_rule()).unwrap();
    let models: EgressRule = serde_json::from_value(model_door::egress_rule()).unwrap();
    workload
        .reach
        .hosts
        .push(model_door::WORKLOADS_HOST.parse().unwrap());
    let before = rules(&workload, &snapshot);
    assert!(!before.contains(&models));
    workload.reach.models = vec![WorkloadRef {
        team: name("support"),
        name: name("support-assistant"),
    }];
    let after = rules(&workload, &snapshot);
    assert!(after.contains(&models) && !after.contains(&agents));
    let named = |rule: &&EgressRule| {
        let hosts = &rule.kind_and_hosts().1.hostnames;
        hosts.iter().any(|h| h == model_door::WORKLOADS_HOST)
    };
    assert_eq!(after.iter().filter(named).count(), 1);

    let text = serde_json::to_value(&models).unwrap();
    let header = &text["https"]["effects"]["replaceHeaders"][0];
    assert_eq!(
        header["actorJwt"]["audiences"],
        serde_json::json!([model_door::AUDIENCE])
    );
    assert_ne!(model_door::AUDIENCE, door::AUDIENCE);
}

/// An agent that names the door's host among its hosts and reaches an agent
/// has one rule for each of the door's names: the door's, since Agent
/// Substrate refuses a policy with two rules for one name on one port.
/// Without an agent, the host stays in the passthrough rule, as before.
#[test]
fn an_agent_that_reaches_an_agent_has_one_rule_for_the_door_s_names() {
    use tenir_packs::render::door;

    let snapshot = tree();
    let (_, mut workload) = release_helper(&snapshot);
    workload.reach.hosts.push(door::HOST.parse().unwrap());
    let names = |rules: &[EgressRule]| -> Vec<Vec<String>> {
        rules
            .iter()
            .map(|r| r.kind_and_hosts().1.hostnames.clone())
            .collect()
    };
    let alone = names(&rules(&workload, &snapshot));
    assert!(
        alone.iter().any(|n| n.iter().any(|h| h == door::HOST)),
        "an agent that reaches no agent keeps the door's host among its hosts: {alone:?}"
    );
    workload.reach.agents = vec![WorkloadRef {
        team: name("claims"),
        name: name("triage-helper"),
    }];
    let both = names(&rules(&workload, &snapshot));
    for host in [
        door::HOST.to_owned(),
        format!("{}.cluster.local", door::HOST),
    ] {
        let count = both.iter().filter(|n| n.contains(&host)).count();
        assert_eq!(count, 1, "{host} is in {count} rules: {both:?}");
    }
    assert!(
        both.iter().any(|n| n.iter().any(|h| h == "api.github.com")),
        "the other hosts keep their rule: {both:?}"
    );
}

#[test]
fn the_model_and_the_hosts_become_rules_in_a_stable_order() {
    let snapshot = tree();
    let (_, mut workload) = release_helper(&snapshot);
    workload.reach.hosts = ["b.example.com", "api.github.com", "api.openai.com"]
        .iter()
        .map(|h| h.parse().unwrap())
        .collect();
    let got = rules(&workload, &snapshot);
    let json = serde_json::to_value(&got).unwrap();
    assert_eq!(
        json,
        serde_json::json!([
            { "https": {
                "hostnames": ["api.openai.com"],
                "effects": { "replaceHeaders": [{
                    "header": "Authorization", "prefix": "Bearer ",
                    "credentialUri": "ate-secret://k8s.io/default/tenir-runs-growth/growth-openai/token"
                }] }
            } },
            { "tlsPassthrough": {
                "hostnames": ["api.github.com", "b.example.com"],
                "ports": { "numbers": [443] }
            } }
        ]),
        "the model's host is not passed through as well"
    );
    workload.reach.hosts.reverse();
    assert_eq!(rules(&workload, &snapshot), got);
}

fn quantity(text: &str) -> Quantity {
    Quantity::parse(text).unwrap()
}

#[test]
fn a_cpu_limit_is_whole_millicores_above_zero() {
    for (cpu, millicores) in [("1", 1000), ("500m", 500), ("0.5", 500), ("1m", 1)] {
        assert_eq!(cpu_millicores(&quantity(cpu)), Ok(millicores), "{cpu}");
    }
    for cpu in ["0", "0m", "1000"] {
        let why = cpu_millicores(&quantity(cpu)).unwrap_err();
        assert!(why.contains(cpu), "{why}");
    }
}

#[test]
fn a_memory_limit_is_whole_bytes_above_zero_and_never_rounded() {
    for (memory, bytes) in [
        ("2Gi", 2_147_483_648),
        ("1500M", 1_500_000_000),
        ("512Mi", 536_870_912),
        ("1Mi", 1_048_576),
        ("1048576", 1_048_576),
    ] {
        assert_eq!(memory_bytes(&quantity(memory)), Ok(bytes), "{memory}");
    }
    let half = memory_bytes(&quantity("500m")).unwrap_err();
    assert!(half.contains("did you mean 500Mi"), "{half}");
    for m in ["2000m", "1000m", "2000000000000m"] {
        let why = memory_bytes(&quantity(m)).unwrap_err();
        assert!(why.contains("m suffix"), "{m}: {why}");
    }
    let two = memory_bytes(&quantity("2000m")).unwrap_err();
    assert!(two.contains("did you mean 2000Mi"), "{two}");
    let forgot = memory_bytes(&quantity("512")).unwrap_err();
    assert!(
        forgot.contains("512 bytes") && forgot.contains("did you mean 512Mi"),
        "{forgot}"
    );
    // The hint only for a number small enough that mebibytes were plainly
    // meant: a byte short of 1 MiB, a float and a large value in
    // thousandths get the byte count and the rule.
    let under = memory_bytes(&quantity("1048575")).unwrap_err();
    assert!(
        under.contains("1048575 bytes") && under.contains("at least 1 MiB"),
        "{under}"
    );
    assert!(!under.contains("did you mean"), "{under}");
    // An unquoted `1e6` in the record is a float, which reads as 1000000
    // bytes, and nobody meant a terabyte.
    let unquoted: Quantity = serde_saphyr::from_str("1e6").expect("a float is a quantity");
    let float = memory_bytes(&unquoted).unwrap_err();
    assert!(float.contains("at least 1 MiB"), "{float}");
    assert!(!float.contains("did you mean"), "{float}");
    let large = memory_bytes(&quantity("2000000000m")).unwrap_err();
    assert!(
        large.contains("m suffix") && large.contains("at least 1 MiB"),
        "{large}"
    );
    assert!(!large.contains("did you mean"), "{large}");
    let edge = memory_bytes(&quantity("65536")).unwrap_err();
    assert!(edge.contains("did you mean 65536Mi"), "{edge}");
    let past = memory_bytes(&quantity("65537")).unwrap_err();
    assert!(!past.contains("did you mean"), "{past}");
    let small = memory_bytes(&quantity("0.5Ki")).unwrap_err();
    assert!(
        small.contains("at least 1 MiB") && !small.contains("did you mean"),
        "{small}"
    );
    assert!(
        memory_bytes(&quantity("1048575")).is_err(),
        "one byte under 1 MiB"
    );
    let more = memory_bytes(&quantity("1.5")).unwrap_err();
    assert!(more.contains("whole number of bytes"), "{more}");
    assert!(
        !more.contains("did you mean"),
        "no hint for what is not an m"
    );
    for zero in ["0", "0Mi"] {
        let why = memory_bytes(&quantity(zero)).unwrap_err();
        assert!(why.contains("reads 0 as no limit"), "{why}");
    }
    assert!(memory_bytes(&quantity("9Ei")).is_err(), "beyond an int64");
}

#[test]
fn a_version_with_a_fraction_of_a_byte_has_no_template() {
    for memory in ["500m", "1.5"] {
        let mut v = version("v1", "a", "1", &[]);
        v.memory = quantity(memory);
        let why = actor_template(&name("growth"), &name("a"), &v, None).unwrap_err();
        assert!(why.contains("whole number of bytes"), "{memory}: {why}");
    }
}

fn credential(env: Option<&str>) -> Credential {
    serde_json::from_value(serde_json::json!({ "host": "api.openai.com", "env": env })).unwrap()
}

fn env_of(t: &tenir_record::agent::ActorTemplate) -> Vec<(&str, &str)> {
    t.containers[0]
        .env
        .iter()
        .map(|v| (v.name.as_str(), v.value.as_str()))
        .collect()
}

#[test]
fn an_agent_with_a_model_gets_the_credentials_variable_as_a_placeholder() {
    let v = version("v1", "a", "1", &[]);
    let team = name("growth");
    let agent = name("release-helper");
    let plain = actor_template(&team, &agent, &v, None).unwrap();
    assert_eq!(
        env_of(&plain),
        [
            ("PORT", "80"),
            ("SSL_CERT_FILE", "/run/ate/trust/bundle.pem")
        ]
    );
    // A credential with no variable changes nothing.
    let none = actor_template(&team, &agent, &v, Some(&credential(None))).unwrap();
    assert_eq!(none, plain);

    let key = credential(Some("OPENAI_API_KEY"));
    let with = actor_template(&team, &agent, &v, Some(&key)).unwrap();
    assert_eq!(
        env_of(&with),
        [
            ("OPENAI_API_KEY", "placeholder"),
            ("PORT", "80"),
            ("SSL_CERT_FILE", "/run/ate/trust/bundle.pem")
        ]
    );
    // Sorted by name, wherever the variable falls.
    let late = actor_template(&team, &agent, &v, Some(&credential(Some("TOKEN")))).unwrap();
    assert_eq!(late.containers[0].env.last().unwrap().name, "TOKEN");
    assert_ne!(with.metadata.name, plain.metadata.name);
    // The variable is in the name: two agents that differ in it differ.
    let other = actor_template(
        &team,
        &agent,
        &v,
        Some(&credential(Some("ANTHROPIC_API_KEY"))),
    )
    .unwrap();
    assert_ne!(with.metadata.name, other.metadata.name);
    assert!(with.bound_errors("t").is_empty());
}

#[test]
fn the_same_placeholder_as_a_task_s_render_and_the_file_passes_both_reads() {
    let snapshot = tree();
    let mut charter = charter_with_credential(&snapshot);
    charter
        .credentials
        .get_mut(&name("growth-openai"))
        .unwrap()
        .env = Some("OPENAI_API_KEY".to_owned());
    let (reference, workload) = release_helper(&snapshot);
    let v = only_version(&workload);
    let file = agent_file(
        &reference,
        &workload,
        vec![v.clone()],
        v.name,
        &charter,
        false,
    )
    .unwrap();
    let t = &file.templates[0].template;
    assert_eq!(env_of(t)[0], ("OPENAI_API_KEY", "placeholder"));
    let text = serde_saphyr::to_string(&file).unwrap();
    assert!(AgentFile::read(&text).is_ok());
    assert!(AgentFile::read_for_driver(&text).unwrap().stray.is_empty());
    // Without a model in the workload, no variable.
    let mut no_model = workload.clone();
    no_model.reach.model = None;
    let v = only_version(&no_model);
    let file = agent_file(
        &reference,
        &no_model,
        vec![v.clone()],
        v.name,
        &charter,
        false,
    )
    .unwrap();
    assert_eq!(env_of(&file.templates[0].template).len(), 2);
}

#[test]
fn hosts_that_name_one_host_twice_are_listed_once() {
    let snapshot = tree();
    let (_, mut workload) = release_helper(&snapshot);
    workload.reach.hosts = ["x.ns.svc", "x.ns.svc.cluster.local", "a.example.com"]
        .iter()
        .map(|h| h.parse().unwrap())
        .collect();
    let json = serde_json::to_value(rules(&workload, &snapshot)).unwrap();
    assert_eq!(
        json[1]["tlsPassthrough"]["hostnames"],
        serde_json::json!(["a.example.com", "x.ns.svc", "x.ns.svc.cluster.local"])
    );
}

#[test]
fn a_team_whose_namespace_would_be_too_long_has_no_file() {
    let snapshot = tree();
    let charter = charter_with_credential(&snapshot);
    let (mut reference, workload) = release_helper(&snapshot);
    reference.team = name(&"t".repeat(53));
    let v = only_version(&workload);
    let errors = agent_file(
        &reference,
        &workload,
        vec![v.clone()],
        v.name,
        &charter,
        false,
    )
    .unwrap_err();
    assert!(errors[0].contains("52 characters"), "{errors:?}");
    let ok = name(&"t".repeat(52));
    assert!(runs_namespace(&ok).len() <= 63);
}

/// The record's rule that places an agent again, guarded where the template
/// is built: for every change the rule lets through, the
/// file that a placement of the accepted file renders holds the same
/// versions under the same template names as the file its entry renders;
/// for each change it refuses, the case says whether the template differs.
/// A change the rule lets through that changes a template fails here,
/// whatever field of the workload file or of the charter it comes from.
#[test]
fn an_agent_is_placed_again_only_when_its_templates_stay_the_same() {
    use tenir_packs::render::agent::placed_agent_file;
    use tenir_record::platform::{NEW_VERSION_FIELDS, PlacedAgent};

    let snapshot = tree();
    let (w, _) = release_helper(&snapshot);
    let base =
        String::from_utf8(snapshot.files["workloads/growth/release-helper/workload.yaml"].clone())
            .unwrap();
    // Models whose credentials set the same variable, another one, or none.
    let mut charter = snapshot.charters[&name("lab")].clone();
    for (model, env) in [
        ("growth-openai-eu", Some("OPENAI_API_KEY")),
        ("growth-anthropic", Some("ANTHROPIC_API_KEY")),
        ("growth-plain", None),
    ] {
        charter.credentials.insert(name(model), credential(env));
    }
    let parse = |text: &str| -> Workload {
        tenir_record::from_yaml(text).unwrap_or_else(|e| panic!("{text}\n{e:?}"))
    };
    let templates = |entry: &PlacedAgent| -> Vec<(String, String)> {
        placed_agent_file(entry, &charter)
            .unwrap_or_else(|e| panic!("{e:?}"))
            .templates
            .iter()
            .map(|t| (t.version.to_string(), t.name.clone()))
            .collect()
    };
    let entry = PlacedAgent::of(&w, &parse(&base), None).unwrap();
    let before = templates(&entry);

    // What the change is, its edit, the fields the rule names (none: it is
    // placed again), and whether the template differs.
    type Case = (
        &'static str,
        fn(&str) -> String,
        &'static [&'static str],
        bool,
    );
    let cases: &[Case] = &[
        // Placed again.
        (
            "a dropped caller",
            |t| t.replace(", \"pod:helpdesk/web\"", ""),
            &[],
            false,
        ),
        (
            "an added caller",
            |t| {
                t.replace(
                    "\"pod:helpdesk/web\"]",
                    "\"pod:helpdesk/web\", \"pod:helpdesk/bot\"]",
                )
            },
            &[],
            false,
        ),
        (
            "a narrowed reach",
            |t| t.replace("  hosts: [api.github.com]\n", ""),
            &[],
            false,
        ),
        (
            "another host",
            |t| {
                t.replace(
                    "hosts: [api.github.com]",
                    "hosts: [api.github.com, example.com]",
                )
            },
            &[],
            false,
        ),
        (
            "an agent reached",
            |t| {
                t.replace(
                    "  hosts: [api.github.com]\n",
                    "  hosts: [api.github.com]\n  agents: [claims/intake]\n",
                )
            },
            &[],
            false,
        ),
        (
            "a lowered atOnce",
            |t| t.replace("atOnce: 10", "atOnce: 4"),
            &[],
            false,
        ),
        (
            "a shorter answer time",
            |t| t.replace("answerWithin: 2m", "answerWithin: 1m"),
            &[],
            false,
        ),
        (
            "another resume time",
            |t| t.replace("resumeWithin: 5s", "resumeWithin: 8s"),
            &[],
            false,
        ),
        (
            "another suspend time",
            |t| t.replace("suspendAfter: 10m", "suspendAfter: 5m"),
            &[],
            false,
        ),
        (
            "other session limits",
            |t| {
                t.replace(
                    "{ max: 100, expireAfter: 7d }",
                    "{ max: 50, expireAfter: 1d }",
                )
            },
            &[],
            false,
        ),
        (
            "another save time",
            |t| t.replace("saveEvery: 1h", "saveEvery: 30m"),
            &[],
            false,
        ),
        (
            "the same CPU written otherwise",
            |t| t.replace("cpu: 500m", "cpu: 0.5"),
            &[],
            false,
        ),
        (
            "the same memory written otherwise",
            |t| t.replace("memory: 1Gi", "memory: 1024Mi"),
            &[],
            false,
        ),
        // A new version.
        (
            "a new image",
            |t| t.replace("@sha256:4be1", "@sha256:5be1"),
            &["image"],
            true,
        ),
        (
            "another ready path",
            |t| t.replace("ready: /healthz", "ready: /ready"),
            &["serve.ready"],
            true,
        ),
        (
            "more CPU",
            |t| t.replace("cpu: 500m", "cpu: 750m"),
            &["allocation.cpu"],
            true,
        ),
        (
            "more memory",
            |t| t.replace("memory: 1Gi", "memory: 2Gi"),
            &["allocation.memory"],
            true,
        ),
        (
            "another kept directory",
            |t| t.replace("files: [/data]", "files: [/state]"),
            &["keep.files"],
            true,
        ),
        (
            "a model whose credential sets another variable",
            |t| t.replace("model: growth-openai", "model: growth-anthropic"),
            &["reach.model"],
            true,
        ),
        (
            "a model whose credential sets none",
            |t| t.replace("model: growth-openai", "model: growth-plain"),
            &["reach.model"],
            true,
        ),
        (
            "no model",
            |t| t.replace("  model: growth-openai\n", ""),
            &["reach.model"],
            true,
        ),
        // Refused though the template stays: the session driver keys each
        // actor by `per` and `tenantsFrom`.
        (
            "per tenant",
            |t| t.replace("per: session", "per: tenant"),
            &["serve.per"],
            false,
        ),
        (
            "per tenant, a caller naming the tenant",
            |t| {
                t.replace("per: session", "per: tenant").replace(
                    "  ready:",
                    "  tenantsFrom: [\"pod:helpdesk/web\"]\n  ready:",
                )
            },
            &["serve.per", "serve.tenantsFrom"],
            false,
        ),
        // Refused though the template stays: the rule names the field and
        // does not read the charter's credentials.
        (
            "a model whose credential sets the same variable",
            |t| t.replace("model: growth-openai", "model: growth-openai-eu"),
            &["reach.model"],
            false,
        ),
    ];
    let mut named = std::collections::BTreeSet::new();
    for (what, edit, fields, template_differs) in cases {
        let text = edit(&base);
        assert_ne!(text, base, "{what}: the edit changes the file");
        // A limit written otherwise is the same amount: the entry is the
        // accepted file then, and the templates stay all the more.
        let accepted = parse(&text);
        assert_eq!(entry.new_version(&accepted), *fields, "{what}");
        let after = templates(&PlacedAgent::of(&w, &accepted, None).unwrap());
        if entry.same_version(&accepted) {
            assert_eq!(after, before, "{what}: placed again, so its templates stay");
        } else {
            assert_eq!(
                after != before,
                *template_differs,
                "{what}: {before:?} {after:?}"
            );
        }
        named.extend(fields.iter().copied());
    }
    // Every field the rule names is shown here.
    assert_eq!(named, NEW_VERSION_FIELDS.into_iter().collect());

    // Every other field of the workload file that the rule lets through is
    // changed once, each from the case's own starting file: the entry is
    // made from `prepare`d text, the accepted file from `edit`ed text of
    // it, and the template names stay.
    type Through = (&'static str, fn(&str) -> String, fn(&str) -> String);
    let same = |t: &str| t.to_owned();
    let through: &[Through] = &[
        ("serve.callers", same, |t| {
            t.replace(", \"pod:helpdesk/web\"", "")
        }),
        ("serve.resumeWithin", same, |t| {
            t.replace("resumeWithin: 5s", "resumeWithin: 8s")
        }),
        ("serve.answerWithin", same, |t| {
            t.replace("answerWithin: 2m", "answerWithin: 1m")
        }),
        ("serve.suspendAfter", same, |t| {
            t.replace("suspendAfter: 10m", "suspendAfter: 5m")
        }),
        // A case's name is the field, then a word on what changes in it.
        ("serve.sessions max", same, |t| {
            t.replace(
                "{ max: 100, expireAfter: 7d }",
                "{ max: 50, expireAfter: 7d }",
            )
        }),
        ("serve.sessions expireAfter", same, |t| {
            t.replace(
                "{ max: 100, expireAfter: 7d }",
                "{ max: 100, expireAfter: 1d }",
            )
        }),
        ("serve.moveEveryone", same, |t| {
            t.replace(
                "  ready: /healthz\n",
                "  ready: /healthz\n  moveEveryone: true\n",
            )
        }),
        ("keep.saveEvery", same, |t| {
            t.replace("saveEvery: 1h", "saveEvery: 30m")
        }),
        ("reach.hosts", same, |t| {
            t.replace(
                "hosts: [api.github.com]",
                "hosts: [api.github.com, example.com]",
            )
        }),
        ("reach.repositories", same, |t| {
            t.replace(
                "  hosts: [api.github.com]\n",
                "  hosts: [api.github.com]\n  repositories: [https://github.com/acme/app.git]\n",
            )
        }),
        ("reach.agents", same, |t| {
            t.replace(
                "  hosts: [api.github.com]\n",
                "  hosts: [api.github.com]\n  agents: [claims/intake]\n",
            )
        }),
        ("reach.models", same, |t| {
            t.replace(
                "  hosts: [api.github.com]\n",
                "  hosts: [api.github.com]\n  models: [support/support-assistant]\n",
            )
        }),
        ("allocation.atOnce", same, |t| {
            t.replace("atOnce: 10", "atOnce: 4")
        }),
        // The two fields the rule compares as sets: another order is no
        // change at all.
        (
            "keep.files",
            |t| t.replace("files: [/data]", "files: [/data, /cache]"),
            |t| t.replace("files: [/data, /cache]", "files: [/cache, /data]"),
        ),
        (
            "serve.tenantsFrom",
            |t| {
                t.replace(
                    "\"pod:helpdesk/web\"]\n  resumeWithin",
                    "\"pod:helpdesk/web\", \"pod:helpdesk/bot\"]\n  resumeWithin",
                )
                .replace("per: session", "per: tenant")
                .replace(
                    "  ready:",
                    "  tenantsFrom: [\"pod:helpdesk/web\", \"pod:helpdesk/bot\"]\n  ready:",
                )
            },
            |t| {
                t.replace(
                    "[\"pod:helpdesk/web\", \"pod:helpdesk/bot\"]\n  ready",
                    "[\"pod:helpdesk/bot\", \"pod:helpdesk/web\"]\n  ready",
                )
            },
        ),
    ];
    for (field, prepare, edit) in through {
        let start = prepare(&base);
        let placed = PlacedAgent::of(&w, &parse(&start), None).unwrap();
        let text = edit(&start);
        assert_ne!(text, start, "{field}: the edit changes the file");
        let accepted = parse(&text);
        assert!(placed.same_version(&accepted), "{field}");
        assert_eq!(
            templates(&PlacedAgent::of(&w, &accepted, None).unwrap()),
            templates(&placed),
            "{field}: placed again, so its templates stay"
        );
    }
    // The fields come from the workload file's schema: one that the rule
    // lets through and that no case above changes fails here, so that a
    // field added to `Serve`, `Keep`, `WorkloadReach` or
    // `WorkloadAllocation` cannot be missed.
    let schema = tenir_record::schema::all()
        .into_iter()
        .find(|(name, _)| *name == "workload")
        .map(|(_, schema)| serde_json::to_value(&schema).unwrap())
        .unwrap();
    let mut let_through = std::collections::BTreeSet::new();
    for (def, prefix) in [
        ("Serve", "serve"),
        ("Keep", "keep"),
        ("WorkloadReach", "reach"),
        ("WorkloadAllocation", "allocation"),
    ] {
        let properties = schema["$defs"][def]["properties"]
            .as_object()
            .unwrap_or_else(|| panic!("the schema has no {def}"));
        for property in properties.keys() {
            let field = format!("{prefix}.{property}");
            if !NEW_VERSION_FIELDS.contains(&field.as_str()) {
                let_through.insert(field);
            }
        }
    }
    let changed: std::collections::BTreeSet<String> = through
        .iter()
        .map(|(case, ..)| case.split(' ').next().unwrap_or(case).to_owned())
        .collect();
    // Two of the fields the rule names are also changed, in another order,
    // above: the rule compares them as sets.
    let mut allowed = let_through.clone();
    allowed.extend(["keep.files".to_owned(), "serve.tenantsFrom".to_owned()]);
    // A case named for a field that is none, as by a misspelling, fails
    // here, as a field no case changes does below.
    let unknown: Vec<_> = changed.difference(&allowed).collect();
    assert!(
        unknown.is_empty(),
        "cases are named for {unknown:?}, which are no field the rule lets through"
    );
    let uncovered: Vec<_> = let_through.difference(&changed).collect();
    assert!(
        uncovered.is_empty(),
        "no case changes {uncovered:?}, which the rule lets through"
    );
}

/// A placed agent's file names every live version of its entry. With one
/// version it is the file of that version alone, as it always was. With a
/// next version beside, new sessions still get the version that serves,
/// the next version has its template, made with its own model, the egress
/// keeps both models' hosts, and the team's trial account is among the
/// callers, which the driver admits on a candidate route alone. Once the
/// next version serves, the file gives it to new sessions, keeps the
/// earlier version's template for its sessions, carries the "move
/// everyone" mark of the version that serves, and lists the trial account
/// no more. Fails when a version's template is made with another
/// version's model, or when the trial account stays a caller with no
/// version to try.
#[test]
fn a_placed_agent_s_file_names_each_live_version_and_one_version_renders_as_before() {
    use tenir_packs::render::agent::placed_agent_file;
    use tenir_record::agent::trial_caller;
    use tenir_record::platform::PlacedAgent;

    let snapshot = tree();
    let mut charter = charter_with_credential(&snapshot);
    charter.credentials.insert(
        name("growth-anthropic"),
        serde_json::from_value::<Credential>(serde_json::json!({
            "host": "api.anthropic.com", "env": "ANTHROPIC_API_KEY"
        }))
        .unwrap(),
    );
    let (w, workload) = release_helper(&snapshot);
    let first = PlacedAgent::of(&w, &workload, None).unwrap();
    let alone = placed_agent_file(&first, &charter).unwrap();
    let version = only_version(&workload);
    let new = version.name.clone();
    assert_eq!(
        alone,
        agent_file(&w, &workload, vec![version], new.clone(), &charter, false).unwrap(),
        "one version renders as before"
    );

    let mut next = workload.clone();
    next.image = Some(ImageRef::parse(
        "ghcr.io/acme/agents/release-helper@sha256:9f8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b4a39281706f5e4d3c2b1a0",
    )
    .unwrap());
    next.reach.model = Some(name("growth-anthropic"));
    let beside = first.beside(&w, &next).unwrap();
    let file = placed_agent_file(&beside, &charter).unwrap();
    assert_eq!(file.validate(), vec![]);
    let text = serde_saphyr::to_string(&file).unwrap();
    let driver = AgentFile::read_for_driver(&text).unwrap();
    let names: Vec<&str> = file
        .settings
        .versions
        .iter()
        .map(|v| v.name.as_str())
        .collect();
    assert_eq!(names, [new.as_str(), "v9f8e7d6c"]);
    assert!(driver.usable(&name("v9f8e7d6c")).is_some());
    assert_eq!(file.settings.new_sessions, new);
    assert_eq!(file.settings.move_everyone, None);
    let trial = trial_caller(&w.team).unwrap();
    assert!(file.settings.callers.contains(&trial));
    assert!(
        alone
            .settings
            .callers
            .iter()
            .all(|c| file.settings.callers.contains(c))
    );
    assert_eq!(
        file.templates[0], alone.templates[0],
        "the version that serves keeps its template"
    );
    let env = |i: usize| -> Vec<String> {
        file.templates[i].template.containers[0]
            .env
            .iter()
            .map(|e| e.name.clone())
            .collect()
    };
    assert!(
        env(1).contains(&"ANTHROPIC_API_KEY".to_owned()),
        "{:?}",
        env(1)
    );
    assert!(
        !env(0).contains(&"ANTHROPIC_API_KEY".to_owned()),
        "{:?}",
        env(0)
    );
    let hosts = serde_json::to_string(&file.egress).unwrap();
    assert!(
        hosts.contains("api.openai.com") && hosts.contains("api.anthropic.com"),
        "{hosts}"
    );

    let mut serving = beside.switched().unwrap().unwrap();
    serving.serve.move_everyone = true;
    let after = placed_agent_file(&serving, &charter).unwrap();
    assert_eq!(after.validate(), vec![]);
    let names: Vec<&str> = after
        .settings
        .versions
        .iter()
        .map(|v| v.name.as_str())
        .collect();
    assert_eq!(names, ["v9f8e7d6c", new.as_str()]);
    assert_eq!(after.settings.new_sessions.as_str(), "v9f8e7d6c");
    assert_eq!(after.settings.move_everyone, Some(name("v9f8e7d6c")));
    assert!(!after.settings.callers.contains(&trial));
    assert_eq!(
        after.templates[1], alone.templates[0],
        "the earlier version's template stays"
    );
    assert_eq!(
        after.templates[0].name, file.templates[1].name,
        "the tried template serves"
    );
}

/// Going back to an earlier version is refused when the head's charter no
/// longer renders its form as the template the version recorded when it
/// stopped serving new sessions: that template never served. With the
/// same charter it passes. Fails when the gate takes field equality alone.
#[test]
fn going_back_is_refused_when_the_charter_renders_the_earlier_form_otherwise() {
    use tenir_packs::render::agent::back_faults;
    use tenir_record::platform::PlacedAgent;

    let mut snapshot = tree();
    let charter = charter_with_credential(&snapshot);
    snapshot.charters.insert(name("lab"), charter.clone());
    let (w, workload) = release_helper(&snapshot);
    let first = PlacedAgent::of(&w, &workload, None).unwrap();
    let recorded = tenir_packs::render::agent::placed_agent_file(&first, &charter)
        .unwrap()
        .templates[0]
        .name
        .clone();
    let mut next = workload.clone();
    next.image = Some(ImageRef::parse(
        "ghcr.io/acme/agents/release-helper@sha256:9f8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b4a39281706f5e4d3c2b1a0",
    )
    .unwrap());
    let serving = first
        .beside(&w, &next)
        .unwrap()
        .switched()
        .unwrap()
        .unwrap()
        .recording(Some(recorded));
    let back = serving.back_to(&w, &workload).unwrap().unwrap();
    let platform = |entry: PlacedAgent| {
        let mut s = snapshot.clone();
        let p = s.platforms.values_mut().next().unwrap();
        p.agents = vec![entry];
        s
    };
    let base = platform(serving);
    let head = platform(back);
    assert_eq!(back_faults(&base, &head), Vec::new(), "the same charter");
    let mut changed = head.clone();
    let mut credential = changed.charters[&name("lab")].credentials[&name("growth-openai")].clone();
    credential.env = Some("LLM_API_KEY".into());
    changed
        .charters
        .get_mut(&name("lab"))
        .unwrap()
        .credentials
        .insert(name("growth-openai"), credential);
    let faults = back_faults(&base, &changed);
    assert_eq!(faults.len(), 1, "{faults:#?}");
    assert!(
        faults[0].message.contains("that template never served"),
        "{}",
        faults[0].message
    );
}
