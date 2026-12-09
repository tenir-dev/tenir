// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The renderer's agent file (design 19.1 to 19.3): the template built once,
//! the egress rules from the reach, and the whole file from the record.

use std::path::{Path, PathBuf};

use tenir_packs::render::agent::{
    SESSION_DIR, actor_template, agent_file, config_map, egress_rules,
};
use tenir_record::agent::egress::EgressRule;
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
    actor_template(&name("growth"), &name("release-helper"), v).unwrap()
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
    let other_team = actor_template(&name("claims"), &name("release-helper"), &base).unwrap();
    assert_ne!(other_team.metadata.name, one.metadata.name);
}

#[test]
fn a_version_without_a_ready_path_has_no_template() {
    let mut v = version("v1", "a", "1", &[]);
    v.ready = None;
    assert!(actor_template(&name("growth"), &name("a"), &v).is_err());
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
    let digest = workload
        .image
        .digest()
        .unwrap()
        .trim_start_matches("sha256:");
    SessionVersion::of(
        workload,
        name(&format!("v{}", &digest[..8])),
        workload.image.clone(),
    )
    .unwrap()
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
