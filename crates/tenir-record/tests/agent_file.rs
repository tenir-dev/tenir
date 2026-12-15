// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The agent's file: every fixture under `fixtures/agents/files`
//! gets its verdict. A refused fixture names each error it must produce on a
//! line of its own: `# expect: <field> | <part of the message>`.

use std::path::PathBuf;

use tenir_record::agent::template::{
    CPU_MILLICORES_MAX, EnvVar, MEMORY_BYTES_MAX, MEMORY_BYTES_MIN, PROBE_SECONDS_MAX,
    PROBE_SECONDS_MIN, VolumeMount,
};
use tenir_record::agent::{AGENT_NAME_MAX, AgentFile, EgressRule};
use tenir_record::values::Quantity;
use tenir_record::{FieldError, Name, Validate, from_yaml};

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

// ---- the checks, one rule at a time ----

/// The names that the content gives, so that a test breaks one rule only.
fn named(mut f: AgentFile) -> AgentFile {
    for t in &mut f.templates {
        t.template.metadata.name.clear();
        t.name = t.template.name_for(&f.agent);
        t.template.metadata.name = t.name.clone();
    }
    f
}

fn smallest() -> AgentFile {
    from_yaml(&file("smallest")).unwrap()
}

/// `change` breaks one rule of a file that is whole; exactly that error comes.
fn only(change: impl FnOnce(&mut AgentFile), field: &str, message: &str) {
    let mut f = smallest();
    change(&mut f);
    let errors = named(f).validate();
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert!(
        errors[0].field == field && errors[0].message.contains(message),
        "wanted {field} | {message}, got {errors:#?}"
    );
}

#[test]
fn a_file_that_is_whole_stays_whole_when_named_again() {
    assert_eq!(named(smallest()), smallest());
}

#[test]
fn an_agent_name_has_at_most_forty_characters_from_one_place() {
    assert_eq!(AGENT_NAME_MAX, 40);
    let long = |n: usize| {
        let mut f = smallest();
        f.agent = Name::new("a".repeat(n)).unwrap();
        named(f).validate()
    };
    assert_eq!(long(40), vec![]);
    let errors = long(41);
    assert!(
        errors.len() == 1 && errors[0].field == "agent" && errors[0].message.contains("40"),
        "{errors:#?}"
    );
}

#[test]
fn an_agent_name_does_not_end_in_tmpl_in_either_read() {
    // AX names a task's templates `<task>-<run id>-tmpl-<hash>`: an agent
    // named `<task>-<run id>-tmpl` would own that task's template.
    let mut f = smallest();
    f.agent = Name::new("echo-s91f434-20261123t160946-d0d8-tmpl").unwrap();
    let text = serde_json::to_string(&named(f.clone())).unwrap();
    for (how, errors) in [
        ("strict", AgentFile::read(&text).map(|_| ()).unwrap_err()),
        (
            "driver",
            AgentFile::read_for_driver(&text).map(|_| ()).unwrap_err(),
        ),
    ] {
        assert!(
            has(&errors, "agent", "does not end in '-tmpl'"),
            "{how}: {errors:#?}"
        );
    }
    // A name that only holds the letters, or ends in something near, is read.
    for ok in ["tmpl", "notes-tmpls", "tmpl-notes", "notes-template"] {
        let mut f = smallest();
        f.agent = Name::new(ok).unwrap();
        let text = serde_json::to_string(&named(f)).unwrap();
        assert!(AgentFile::read(&text).is_ok(), "{ok}");
        assert!(AgentFile::read_for_driver(&text).is_ok(), "{ok}");
    }
}

#[test]
fn one_rule_broken_gives_that_error_alone() {
    only(
        |f| {
            let again = f.templates[0].clone();
            f.templates.push(again);
        },
        "templates[1].version",
        "more than one template",
    );
    only(
        |f| {
            let c = f.templates[0].template.containers[0].clone();
            f.templates[0].template.containers.push(c);
        },
        "templates[0].template.containers",
        "exactly one container",
    );
    only(
        |f| f.templates[0].template.containers[0].name = "main".into(),
        "templates[0].template.containers[0].name",
        "is named agent",
    );
    only(
        |f| f.templates[0].template.containers[0].image = "registry.example/other:1".into(),
        "templates[0].template.containers[0].image",
        "not the image of version",
    );
    only(
        |f| f.templates[0].template.metadata.atespace.clear(),
        "templates[0].template.metadata.atespace",
        "name the atespace",
    );
    // Volumes not named keep-N: the volume and its mount are renamed together.
    only(
        |f| {
            let t = &mut f.templates[0].template;
            t.volumes[0].name = "data".into();
            t.containers[0].volume_mounts[0].name = "data".into();
        },
        "templates[0].template.volumes",
        "keep-0, keep-1",
    );
    // The trust volume first.
    only(
        |f| f.templates[0].template.volumes.reverse(),
        "templates[0].template.volumes",
        "keep-0, keep-1",
    );
    // Both a durable directory and system info; and neither.
    only(
        |f| {
            let info = f.templates[0].template.volumes[1].system_info.clone();
            f.templates[0].template.volumes[0].system_info = info;
        },
        "templates[0].template.volumes[0]",
        "one of the two",
    );
    only(
        |f| f.templates[0].template.volumes[1].system_info = None,
        "templates[0].template.volumes[1]",
        "one of the two",
    );
    only(
        |f| {
            f.templates[0].template.containers[0].volume_mounts.pop();
        },
        "templates[0].template.containers[0].volumeMounts",
        "mount the trust bundle",
    );
    only(
        |f| {
            f.templates[0].template.containers[0]
                .volume_mounts
                .push(VolumeMount {
                    name: "scratch".into(),
                    mount_path: "/scratch".into(),
                })
        },
        "templates[0].template.containers[0].volumeMounts",
        "nothing but it",
    );
}

#[test]
fn the_name_inside_and_the_name_outside_are_each_checked() {
    // Each name is broken after the names were worked out.
    let mut f = named(smallest());
    f.templates[0].template.metadata.name = "smallest-00000000".into();
    let errors = f.validate();
    assert!(
        errors.len() == 1
            && errors[0].field == "templates[0].template.metadata.name"
            && errors[0].message.contains("content gives"),
        "{errors:#?}"
    );
    let mut f = named(smallest());
    f.templates[0].name = "smallest-00000000".into();
    let errors = f.validate();
    assert!(
        errors.len() == 1 && errors[0].field == "templates[0].name",
        "{errors:#?}"
    );
}

#[test]
fn a_template_is_checked_against_its_versions_limits_and_ready_path() {
    only(
        |f| f.templates[0].template.resources.limits.cpu_millicores = 2000,
        "templates[0].template.resources.limits.cpuMillicores",
        "has cpu",
    );
    only(
        |f| f.templates[0].template.resources.limits.memory_bytes += 1,
        "templates[0].template.resources.limits.memoryBytes",
        "has memory",
    );
    only(
        |f| {
            f.templates[0].template.containers[0]
                .wakeup_probe
                .http_get
                .path = "/up".into()
        },
        "templates[0].template.containers[0].wakeupProbe.httpGet.path",
        "is ready at",
    );
    only(
        |f| f.settings.versions[0].ready = None,
        "settings.versions[0].ready",
        "name the ready path",
    );
    // Another unit of the same amount is the same limit.
    let mut f = smallest();
    f.settings.versions[0].cpu = Quantity::parse("0.5").unwrap();
    assert_eq!(named(f).validate(), vec![]);
}

#[test]
fn a_value_that_substrate_refuses_is_refused() {
    // The bounds are those ateapi.proto states.
    assert_eq!(CPU_MILLICORES_MAX, 999_999);
    assert_eq!((PROBE_SECONDS_MIN, PROBE_SECONDS_MAX), (1, 3600));
    let mut f = smallest();
    f.templates[0].template.resources.limits.memory_bytes = MEMORY_BYTES_MAX + 1;
    let errors = named(f).validate();
    assert!(
        errors.iter().any(
            |e| e.field == "templates[0].template.resources.limits.memoryBytes"
                && e.message.contains("int64")
        ),
        "{errors:#?}"
    );
    let mut f = smallest();
    f.templates[0].template.resources.limits.cpu_millicores = CPU_MILLICORES_MAX + 1;
    assert!(
        named(f)
            .validate()
            .iter()
            .any(|e| e.field.ends_with("limits.cpuMillicores") && e.message.contains("999999"))
    );
    let probe = "templates[0].template.containers[0].wakeupProbe";
    for seconds in [PROBE_SECONDS_MAX + 1, 0] {
        only(
            |f| {
                f.templates[0].template.containers[0]
                    .wakeup_probe
                    .timeout_seconds = seconds
            },
            &format!("{probe}.timeoutSeconds"),
            "from 1 to 3600",
        );
    }
    only(
        |f| {
            f.templates[0].template.containers[0]
                .wakeup_probe
                .http_get
                .port = 0
        },
        &format!("{probe}.httpGet.port"),
        "from 1 to 65535",
    );
    // More variables than the API takes: the bound is the one error that
    // names the count (the variables also break the rule of the environment).
    let mut f = smallest();
    for i in 0..31 {
        f.templates[0].template.containers[0].env.push(EnvVar {
            name: format!("V{i:02}"),
            value: "placeholder".to_owned(),
        });
    }
    let errors = named(f).validate();
    assert!(
        errors
            .iter()
            .any(|e| e.field == "templates[0].template.containers[0].env"
                && e.message.contains("at most 32 variables")),
        "{errors:#?}"
    );
    only(
        |f| {
            let names = &mut f.templates[0].template.volumes.last_mut().unwrap();
            let bundle = &mut names.system_info.as_mut().unwrap().data_sources[0].trust_bundle;
            bundle.names = (0..9).map(|i| format!("b{i}.ate.dev")).collect();
        },
        "templates[0].template.volumes[1].systemInfo.dataSources[0].trustBundle.names",
        "at most 8 names",
    );
    // The edges themselves fit.
    for seconds in [PROBE_SECONDS_MIN, PROBE_SECONDS_MAX] {
        let mut f = smallest();
        f.templates[0].template.containers[0]
            .wakeup_probe
            .timeout_seconds = seconds;
        assert_eq!(named(f).validate(), vec![]);
    }
}

// ---- the driver's read ----

fn driver_fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/agents/files/driver")
        .join(format!("{name}.yaml"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn has(errors: &[FieldError], field: &str, message: &str) -> bool {
    errors
        .iter()
        .any(|e| e.field.starts_with(field) && e.message.contains(message))
}

#[test]
fn one_template_the_driver_cannot_read_costs_its_version_alone() {
    let whole: AgentFile = from_yaml(&file("release-helper")).unwrap();
    let kept = Name::new("v7c1d09aa").unwrap();
    let lost = Name::new("v9e3b2f10").unwrap();
    // (fixture, where its error is, what it says)
    let cases = [
        ("unknown-field-in-template", "templates[1]", "futureSetting"),
        (
            "unknown-enum-value",
            "templates[1].template",
            "SNAPSHOT_FIDELITY_MEMORY",
        ),
        (
            "wrong-shape",
            "templates[1].template.resources",
            "invalid type",
        ),
        ("name-mismatch", "templates[1].name", "content gives"),
    ];
    for (name, field, message) in cases {
        let text = driver_fixture(name);
        // The renderer and the gate refuse the whole file.
        let strict = AgentFile::read(&text).expect_err(name);
        assert!(has(&strict, field, message), "{name} strict: {strict:#?}");
        // The driver serves the other version, and says why not this one.
        let read = AgentFile::read_for_driver(&text).unwrap_or_else(|e| panic!("{name}: {e:#?}"));
        assert_eq!(read.agent, whole.agent);
        assert_eq!(read.settings, whole.settings, "{name}");
        assert_eq!(read.egress, whole.egress, "{name}");
        assert_eq!(read.versions.len(), 2, "{name}");
        assert_eq!(read.usable(&kept), Some(&whole.templates[0]), "{name}");
        assert!(read.usable(&lost).is_none(), "{name}");
        let why = read.versions[1].template.as_ref().unwrap_err();
        assert!(has(why, field, message), "{name} driver: {why:#?}");
    }
}

#[test]
fn a_name_that_does_not_match_gives_both_names_as_the_reason() {
    let read = AgentFile::read_for_driver(&driver_fixture("name-mismatch")).unwrap();
    let why = read.versions[1].template.as_ref().unwrap_err();
    assert!(has(why, "templates[1].name", "content gives"), "{why:#?}");
    assert!(
        has(why, "templates[1].template.metadata.name", "content gives"),
        "{why:#?}"
    );
}

#[test]
fn a_version_with_no_template_is_said_so_and_the_file_is_read() {
    let text = file("refused-version-without-template");
    assert!(AgentFile::read(&text).is_err());
    let read = AgentFile::read_for_driver(&text).unwrap();
    let verdicts: Vec<bool> = read.versions.iter().map(|v| v.template.is_ok()).collect();
    assert_eq!(verdicts, [true, false]);
    let why = read.versions[1].template.as_ref().unwrap_err();
    assert!(
        has(why, "settings.versions[1]", "has no template"),
        "{why:#?}"
    );
}

#[test]
fn a_template_for_no_version_is_set_aside_by_the_driver() {
    let text = file("refused-template-without-version");
    assert!(AgentFile::read(&text).is_err());
    let read = AgentFile::read_for_driver(&text).unwrap();
    assert!(read.versions.iter().all(|v| v.template.is_ok()));
    assert!(
        has(&read.stray, "templates[1]", "no version"),
        "{:#?}",
        read.stray
    );
}

#[test]
fn two_templates_for_one_version_cost_that_version() {
    let text = file("release-helper");
    let mut value: serde_json::Value = from_yaml_value(&text);
    let again = value["templates"][1].clone();
    value["templates"].as_array_mut().unwrap().push(again);
    let read = AgentFile::read_for_driver(&value.to_string()).unwrap();
    assert!(read.versions[0].template.is_ok());
    let why = read.versions[1].template.as_ref().unwrap_err();
    assert!(
        has(why, "templates[2].version", "more than one"),
        "{why:#?}"
    );
}

fn from_yaml_value(text: &str) -> serde_json::Value {
    let f: AgentFile = from_yaml(text).unwrap();
    serde_json::to_value(f).unwrap()
}

#[test]
fn the_driver_reads_what_the_strict_read_does_when_the_file_is_whole() {
    for (name, text) in files()
        .into_iter()
        .filter(|(n, _)| !n.starts_with("refused-"))
    {
        let strict: AgentFile = from_yaml(&text).unwrap();
        let driver = AgentFile::read_for_driver(&text).unwrap_or_else(|e| panic!("{name}: {e:#?}"));
        assert_eq!(driver.versions.len(), strict.settings.versions.len());
        for (v, t) in driver.versions.iter().zip(&strict.templates) {
            assert_eq!(v.template.as_ref().ok(), Some(t), "{name}");
        }
        assert!(driver.stray.is_empty(), "{name}");
        assert_eq!(
            (driver.retire, &driver.egress),
            (strict.retire, &strict.egress)
        );
    }
}

#[test]
fn the_parts_outside_the_templates_are_judged_the_same_in_both_reads() {
    // A field the release does not know, at the top and in settings: ignored.
    let known = AgentFile::read_for_driver(&file("unknown-fields")).unwrap();
    assert!(known.versions.iter().all(|v| v.template.is_ok()));
    // A fault in settings, in the agent's name or in an egress rule refuses
    // the whole file, in both.
    let mut f = smallest();
    f.settings.at_once = 0;
    let text = serde_json::to_string(&f).unwrap();
    assert!(AgentFile::read(&text).is_err());
    assert!(AgentFile::read_for_driver(&text).is_err());
    // A version without a ready path, in both, with the same error.
    let mut f = smallest();
    f.settings.versions[0].ready = None;
    let text = serde_json::to_string(&named(f)).unwrap();
    for (how, errors) in [
        ("strict", AgentFile::read(&text).map(|_| ()).unwrap_err()),
        (
            "driver",
            AgentFile::read_for_driver(&text).map(|_| ()).unwrap_err(),
        ),
    ] {
        assert!(
            has(&errors, "settings.versions[0].ready", "ready path"),
            "{how}: {errors:#?}"
        );
    }
}

#[test]
fn the_driver_s_read_refuses_a_value_that_the_api_cannot_hold_in_that_version_alone() {
    let mut f: AgentFile = from_yaml(&file("release-helper")).unwrap();
    f.templates[1].template.resources.limits.cpu_millicores = CPU_MILLICORES_MAX + 1;
    f.templates[1].template.containers[0]
        .wakeup_probe
        .timeout_seconds = PROBE_SECONDS_MAX + 1;
    let f = named(f);
    let text = serde_json::to_string(&f).unwrap();
    let read = AgentFile::read_for_driver(&text).unwrap();
    assert!(read.versions[0].template.is_ok());
    let why = read.versions[1].template.as_ref().unwrap_err();
    assert!(
        has(
            why,
            "templates[1].template.resources.limits.cpuMillicores",
            "999999"
        ),
        "{why:#?}"
    );
    assert!(
        has(
            why,
            "templates[1].template.containers[0].wakeupProbe.timeoutSeconds",
            "3600"
        ),
        "{why:#?}"
    );
    assert_eq!(why.len(), 2, "{why:#?}");
    // It keeps the template's name, so that a report can name it.
    assert_eq!(
        read.versions[1].name.as_deref(),
        Some(f.templates[1].name.as_str())
    );
}

#[test]
fn a_version_that_cannot_be_used_keeps_the_name_its_entry_gives() {
    let read = AgentFile::read_for_driver(&driver_fixture("unknown-field-in-template")).unwrap();
    let whole: AgentFile = from_yaml(&file("release-helper")).unwrap();
    assert!(read.versions[1].template.is_err());
    assert_eq!(
        read.versions[1].name.as_deref(),
        Some(whole.templates[1].name.as_str())
    );
    assert_eq!(
        read.versions[0].name.as_deref(),
        Some(whole.templates[0].name.as_str())
    );
    // A version without an entry has no name to keep.
    let read = AgentFile::read_for_driver(&file("refused-version-without-template")).unwrap();
    assert_eq!(read.versions[1].name, None);
}

#[test]
fn an_unknown_field_in_an_egress_rule_fails_the_whole_file_in_both_reads() {
    let text = file("release-helper").replacen(
        "egress:\n  - https:\n",
        "egress:\n  - https:\n      futureEffect: true\n",
        1,
    );
    assert_ne!(text, file("release-helper"), "the fixture changed");
    for (how, errors) in [
        ("strict", AgentFile::read(&text).map(|_| ()).unwrap_err()),
        (
            "driver",
            AgentFile::read_for_driver(&text).map(|_| ()).unwrap_err(),
        ),
    ] {
        assert!(has(&errors, "egress", "futureEffect"), "{how}: {errors:#?}");
    }
}

#[test]
fn all_ports_is_an_empty_object_as_in_the_api() {
    let text = file("release-helper").replace("numbers:\n          - 443", "all: {}");
    let f: AgentFile = from_yaml(&text).unwrap();
    let EgressRule::TlsPassthrough(rule) = &f.egress[1] else {
        panic!("a pass-through rule")
    };
    assert!(rule.ports.as_ref().unwrap().all.is_some());
    // The flag form of the first release is not the API's.
    let flag = file("release-helper").replace("numbers:\n          - 443", "all: true");
    assert!(from_yaml::<AgentFile>(&flag).is_err());
}

// ---- the environment, which this read judges without the charter ----

fn env(name: &str, value: &str) -> EnvVar {
    EnvVar {
        name: name.to_owned(),
        value: value.to_owned(),
    }
}

#[test]
fn a_template_s_environment_has_port_the_bundle_and_at_most_one_placeholder_variable() {
    let at = "templates[0].template.containers[0].env";
    let with = |extra: Vec<EnvVar>| {
        let mut f = smallest();
        f.templates[0].template.containers[0].env.extend(extra);
        f.templates[0].template.containers[0]
            .env
            .sort_by(|a, b| a.name.cmp(&b.name));
        f
    };
    // The credential's variable, sorted among the others, whatever its name.
    for name in ["OPENAI_API_KEY", "_KEY", "ZED"] {
        assert_eq!(
            named(with(vec![env(name, "placeholder")])).validate(),
            vec![],
            "{name}"
        );
    }
    // A real value, a second variable, a name that is no variable's, an
    // order that is not by name, a missing PORT: each one error.
    only(
        |f| {
            f.templates[0].template.containers[0]
                .env
                .push(env("TOKEN", "sk-live"))
        },
        &format!("{at}[2].value"),
        "never the key",
    );
    let mut f = with(vec![env("A", "placeholder"), env("B", "placeholder")]);
    let errors = named(f.clone()).validate();
    assert!(
        errors
            .iter()
            .any(|e| e.message.contains("at most one variable")),
        "{errors:#?}"
    );
    f = with(vec![env("not a name", "placeholder")]);
    let errors = named(f).validate();
    assert!(
        errors.iter().any(|e| e
            .message
            .contains("not the name of an environment variable")),
        "{errors:#?}"
    );
    only(
        |f| f.templates[0].template.containers[0].env.reverse(),
        at,
        "sorted by name",
    );
    only(
        |f| {
            f.templates[0].template.containers[0].env.remove(0);
        },
        at,
        "set PORT",
    );
}

#[test]
fn a_rule_names_a_host_once_and_holds_at_most_256_of_them() {
    let rule = |names: Vec<String>| -> Vec<EgressRule> {
        serde_json::from_value(serde_json::json!([
            { "tlsPassthrough": { "hostnames": names, "ports": { "numbers": [443] } } }
        ]))
        .unwrap()
    };
    let mut f = smallest();
    f.egress = rule(vec!["a.example.com".into(), "a.example.com".into()]);
    assert!(
        f.validate()
            .iter()
            .any(|e| e.message.contains("listed twice"))
    );
    f.egress = rule((0..257).map(|i| format!("h{i}.example.com")).collect());
    assert!(
        f.validate()
            .iter()
            .any(|e| e.message.contains("at most 256"))
    );
    f.egress = rule((0..256).map(|i| format!("h{i}.example.com")).collect());
    assert_eq!(f.validate(), vec![]);
}

#[test]
fn a_template_s_limits_are_what_the_version_holds_whole_and_above_zero() {
    for memory in ["500m", "1.5", "0"] {
        let mut f = smallest();
        f.settings.versions[0].memory = Quantity::parse(memory).unwrap();
        let errors = named(f).validate();
        assert!(
            errors
                .iter()
                .any(|e| e.field.ends_with("limits.memoryBytes")),
            "{memory}: {errors:#?}"
        );
    }
    let mut f = smallest();
    f.settings.versions[0].cpu = Quantity::parse("0").unwrap();
    assert!(
        named(f)
            .validate()
            .iter()
            .any(|e| e.field.ends_with("limits.cpuMillicores"))
    );
}

// ---- the template's own rules, in the driver's read too ----

/// `release-helper` with `change` made to its second template, named again
/// from its content, as a writer of the ConfigMap could.
fn second_changed(change: impl FnOnce(&mut tenir_record::agent::ActorTemplate)) -> String {
    let mut f: AgentFile = from_yaml(&file("release-helper")).unwrap();
    change(&mut f.templates[1].template);
    serde_json::to_string(&named(f)).unwrap()
}

/// A change to a template, for a table of cases.
type Change = Box<dyn Fn(&mut tenir_record::agent::ActorTemplate)>;

#[test]
fn the_driver_s_read_runs_the_template_s_own_rules_and_the_version_alone_pays() {
    let at = "templates[1].template";
    let env_at = format!("{at}.containers[0].env");
    let cases: Vec<(&str, String, Change)> = vec![
        (
            "a real key in a variable",
            format!("{env_at}[2].value"),
            Box::new(|t| {
                let env = &mut t.containers[0].env;
                env.push(env_var("TOKEN", "sk-live"));
                env.sort_by(|a, b| a.name.cmp(&b.name));
            }),
        ),
        (
            "another trust bundle",
            format!("{env_at}[1].value"),
            Box::new(|t| set(t, "SSL_CERT_FILE", "/etc/ssl/mine.pem")),
        ),
        (
            "another port",
            format!("{env_at}[0].value"),
            Box::new(|t| set(t, "PORT", "8080")),
        ),
        (
            "no memory",
            format!("{at}.resources.limits.memoryBytes"),
            Box::new(|t| t.resources.limits.memory_bytes = 0),
        ),
        (
            // The driver's own read, not only the strict one, holds the floor:
            // 512 bytes is a forgotten unit.
            "memory under 1 MiB",
            format!("{at}.resources.limits.memoryBytes"),
            Box::new(|t| t.resources.limits.memory_bytes = 512),
        ),
        (
            "memory one byte under 1 MiB",
            format!("{at}.resources.limits.memoryBytes"),
            Box::new(|t| t.resources.limits.memory_bytes = MEMORY_BYTES_MIN - 1),
        ),
        (
            "no CPU",
            format!("{at}.resources.limits.cpuMillicores"),
            Box::new(|t| t.resources.limits.cpu_millicores = 0),
        ),
    ];
    for (what, field, change) in cases {
        let text = second_changed(change);
        let read = AgentFile::read_for_driver(&text).unwrap_or_else(|e| panic!("{what}: {e:#?}"));
        assert!(read.versions[0].template.is_ok(), "{what}");
        let why = read.versions[1].template.as_ref().unwrap_err();
        assert!(
            why.iter().any(|e| e.field == field),
            "{what}: wanted {field}, got {why:#?}"
        );
        // The strict read refuses the whole file for it.
        let strict = AgentFile::read(&text).map(|_| ()).unwrap_err();
        assert!(
            strict.iter().any(|e| e.field == field),
            "{what} strict: {strict:#?}"
        );
    }
}

#[test]
fn port_and_the_trust_bundle_hold_their_values_in_both_reads() {
    let text = second_changed(|t| {
        set(t, "PORT", "81");
        set(t, "SSL_CERT_FILE", "/run/ate/trust/other.pem");
    });
    for (how, errors) in [
        ("strict", AgentFile::read(&text).map(|_| ()).unwrap_err()),
        (
            "driver",
            AgentFile::read_for_driver(&text).unwrap().versions[1]
                .template
                .clone()
                .unwrap_err(),
        ),
    ] {
        assert!(
            has(
                &errors,
                "templates[1].template.containers[0].env[0].value",
                "PORT is \"80\""
            ),
            "{how}: {errors:#?}"
        );
        assert!(
            has(
                &errors,
                "templates[1].template.containers[0].env[1].value",
                "SSL_CERT_FILE is \"/run/ate/trust/bundle.pem\""
            ),
            "{how}: {errors:#?}"
        );
    }
}

fn env_var(name: &str, value: &str) -> EnvVar {
    EnvVar {
        name: name.to_owned(),
        value: value.to_owned(),
    }
}

fn set(t: &mut tenir_record::agent::ActorTemplate, name: &str, value: &str) {
    t.containers[0]
        .env
        .iter_mut()
        .find(|v| v.name == name)
        .unwrap_or_else(|| panic!("no {name}"))
        .value = value.to_owned();
}
