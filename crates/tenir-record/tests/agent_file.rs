// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The agent's file (design 19.1): every fixture under `fixtures/agents/files`
//! gets its verdict. A refused fixture names each error it must produce on a
//! line of its own: `# expect: <field> | <part of the message>`.

use std::path::PathBuf;

use tenir_record::agent::{AgentFile, EgressRule};
use tenir_record::{Name, from_yaml};

fn files() -> Vec<(String, String)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/agents/files");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "yaml"))
        .map(|p| {
            (
                p.file_stem().unwrap().to_string_lossy().into_owned(),
                std::fs::read_to_string(&p).unwrap(),
            )
        })
        .collect();
    files.sort();
    files
}

fn file(name: &str) -> String {
    files()
        .into_iter()
        .find(|(n, _)| n == name)
        .unwrap_or_else(|| panic!("no fixture {name}"))
        .1
}

#[test]
fn every_fixture_gets_its_verdict() {
    let all = files();
    assert!(all.len() >= 9, "fixtures went missing");
    for (name, text) in all {
        let read = from_yaml::<AgentFile>(&text);
        if !name.starts_with("refused-") {
            read.unwrap_or_else(|e| panic!("{name} should load: {e:#?}"));
            continue;
        }
        let errors = read.expect_err(&name);
        let expected: Vec<(&str, &str)> = text
            .lines()
            .filter_map(|l| l.strip_prefix("# expect: "))
            .map(|e| e.split_once(" | ").unwrap())
            .collect();
        assert!(!expected.is_empty(), "{name} names no error");
        assert_eq!(errors.len(), expected.len(), "{name}: {errors:#?}");
        for (field, message) in expected {
            assert!(
                errors
                    .iter()
                    .any(|e| e.field == field && e.message.contains(message)),
                "{name}: no error {field} | {message} in {errors:#?}"
            );
        }
    }
}

#[test]
fn a_file_written_and_read_back_is_equal() {
    for (name, text) in files()
        .into_iter()
        .filter(|(n, _)| !n.starts_with("refused-"))
    {
        let file: AgentFile = from_yaml(&text).unwrap();
        let written = serde_json::to_string(&file).unwrap();
        let back: AgentFile = from_yaml(&written).unwrap_or_else(|e| panic!("{name}: {e:#?}"));
        assert_eq!(file, back, "{name} as JSON");
        // A file's YAML form is its JSON form, which is valid YAML: the
        // renderer may write either, and the driver reads both.
        let again = serde_json::to_value(&back).unwrap();
        assert_eq!(serde_json::to_value(&file).unwrap(), again, "{name}");
    }
}

#[test]
fn the_release_helper_has_two_versions_with_the_same_volumes() {
    let f: AgentFile = from_yaml(&file("release-helper")).unwrap();
    assert_eq!(f.settings.versions.len(), 2);
    assert_eq!(f.templates.len(), 2);
    let paths: Vec<_> = f
        .templates
        .iter()
        .map(|t| t.template.durable_paths())
        .collect();
    assert_eq!(paths[0], ["/cache", "/data"]);
    assert_eq!(
        paths[0], paths[1],
        "the versions list them in another order"
    );
    assert_eq!(f.egress.len(), 2);
    assert!(matches!(f.egress[1], EgressRule::TlsPassthrough(_)));
    assert!(!f.retire);
    assert!(f.templates[0].name.starts_with("release-helper-"));
    assert_eq!(f.templates[0].name.len(), "release-helper-".len() + 8);
}

#[test]
fn an_agent_that_keeps_no_files_has_the_empty_directory() {
    let f: AgentFile = from_yaml(&file("smallest")).unwrap();
    assert_eq!(
        f.templates[0].template.durable_paths(),
        ["/var/lib/tenir/session"]
    );
    let written = serde_json::to_value(&f).unwrap();
    assert!(written.get("retire").is_none() && written.get("egress").is_none());
}

#[test]
fn a_field_this_release_does_not_know_is_ignored_and_dropped() {
    let f: AgentFile = from_yaml(&file("unknown-fields")).unwrap();
    let known: AgentFile = from_yaml(&file("smallest")).unwrap();
    assert_eq!(f, known, "what is left is what this release knows");
}

#[test]
fn the_retire_mark_is_read() {
    let f: AgentFile = from_yaml(&file("retire")).unwrap();
    assert!(f.retire);
}

#[test]
fn a_template_has_one_name_for_one_content() {
    let f: AgentFile = from_yaml(&file("release-helper")).unwrap();
    let t = &f.templates[0].template;
    let agent = &f.agent;
    assert_eq!(t.name_for(agent), f.templates[0].name);
    // Its own name is left out of what is hashed.
    let mut renamed = t.clone();
    renamed.metadata.name = "anything".into();
    assert_eq!(renamed.name_for(agent), f.templates[0].name);
    // Its atespace and every other field are in it.
    let mut moved = t.clone();
    moved.metadata.atespace = "support".into();
    assert_ne!(moved.name_for(agent), f.templates[0].name);
    let mut limited = t.clone();
    limited.resources.limits.memory_bytes += 1;
    assert_ne!(limited.name_for(agent), f.templates[0].name);
    // The agent's name is the prefix.
    let other = Name::new("other").unwrap();
    assert!(t.name_for(&other).starts_with("other-"));
    assert_eq!(
        t.name_for(&other)[6..],
        f.templates[0].name["release-helper-".len()..]
    );
}

#[test]
fn the_checks_the_driver_made_come_along() {
    use tenir_record::Validate;
    let base: AgentFile = from_yaml(&file("release-helper")).unwrap();

    let mut token = base.clone();
    token.egress = serde_json::from_value(serde_json::json!([{ "https": {
        "hostnames": ["api.example.com"],
        "effects": { "replaceHeaders": [
            { "header": "Authorization", "actorJwt": { "audiences": ["x"], "expirationSeconds": 60 } }
        ] }
    } }]))
    .unwrap();
    let errors = token.validate();
    assert!(
        errors
            .iter()
            .any(|e| e.field.ends_with("actorJwt.expirationSeconds") && e.message.contains("300")),
        "{errors:?}"
    );

    let mut passthrough = base.clone();
    passthrough.egress = serde_json::from_value(serde_json::json!([
        { "tlsPassthrough": { "hostnames": [], "effects": { "replaceHeaders": [] } } }
    ]))
    .unwrap();
    assert_eq!(passthrough.validate().len(), 2);

    // Neither a name with '--', nor a template with no durable directory.
    let mut dashed = base.clone();
    dashed.agent = Name::new("release--helper").unwrap();
    assert!(dashed.validate().iter().any(|e| e.field == "agent"));

    let mut bare = from_yaml::<AgentFile>(&file("smallest")).unwrap();
    bare.templates[0].template.volumes.remove(0);
    bare.templates[0].template.containers[0]
        .volume_mounts
        .remove(0);
    let name = bare.templates[0].template.name_for(&bare.agent);
    bare.templates[0].name = name.clone();
    bare.templates[0].template.metadata.name = name;
    let errors = bare.validate();
    assert!(
        errors
            .iter()
            .any(|e| e.message.contains("at least one durable directory")),
        "{errors:?}"
    );
}
