// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `REBUILD.md` of a cluster that serves models: its commands bring back every
//! model that answered its callers, on an empty cluster and without Tenir.
//! Nothing here runs on one.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, Generated, model_fetch, render};
use tenir_record::model::ModelPhase;
use tenir_record::values::ModelSource;
use tenir_record::{Charter, Name, Platform, Snapshot};

fn lab() -> Name {
    Name::new("lab").unwrap()
}

/// The record of `fixtures/packs/models`, and what it renders to, after `edit`.
fn rendered(edit: impl Fn(&mut Platform, &mut Charter)) -> (Platform, Charter, Generated) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/packs/models");
    let (mut record, errors) = Snapshot::from_dir(&root).expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    let platform = record.platforms.get_mut(&lab()).unwrap();
    let charter = record.charters.get_mut(&lab()).unwrap();
    edit(platform, charter);
    for model in &mut platform.models {
        if charter.volume_size(&model.versions).is_none() {
            model.volume_size = None;
        }
    }
    let (platform, charter) = (platform.clone(), charter.clone());
    let packs = Index::builtin().unwrap();
    let tree = render(&record, &lab(), &packs, &ArgoCd).unwrap_or_else(|e| panic!("{e:#?}"));
    (platform, charter, tree)
}

fn notes(tree: &Generated) -> String {
    let mut files = tree.files.iter();
    let found = files.find(|(path, _)| path.to_string().ends_with("/REBUILD.md"));
    String::from_utf8(found.expect("the notes").1.clone()).unwrap()
}

fn rebuild(edit: impl Fn(&mut Platform, &mut Charter)) -> String {
    notes(&rendered(edit).2)
}

/// The commands of the notes, a line each.
fn commands(notes: &str) -> Vec<&str> {
    let mut inside = false;
    let mut found = Vec::new();
    for line in notes.lines() {
        match line {
            "```sh" => inside = true,
            "```" => inside = false,
            line if inside => found.push(line),
            _ => {}
        }
    }
    found
}

/// Where the command is that has all of `parts`.
fn at(commands: &[&str], parts: &[&str]) -> usize {
    let has = |command: &&str| parts.iter().all(|part| command.contains(part));
    let found = commands.iter().position(has);
    found.unwrap_or_else(|| panic!("no command with {parts:?} in {commands:#?}"))
}

/// The model of the fixture that answers has two versions, from the same files.
#[test]
fn the_rebuild_notes_of_models() {
    let notes = rebuild(|_, _| {});
    let from = notes.find("## What the cluster needs").unwrap();
    insta::assert_snapshot!(&notes[from..]);
}

/// What waits for something comes after it: nothing in the notes waits for a
/// thing that a later command makes.
#[test]
fn nothing_waits_for_what_comes_later() {
    let notes = rebuild(|_, _| {});
    let commands = commands(&notes);
    let at = |parts: &[&str]| at(&commands, parts);
    let door = at(&["wait --for=create", "deployment/door "]);
    let in_order = [
        at(&["/system/tenir-models-support/models.yaml"]),
        at(&["create secret generic hf-token"]),
        at(&["/serving/cert-manager/webhook-check.yaml"]),
        at(&["job/kserve-webhook-check"]),
        at(&["/serving/kserve/preset.yaml"]),
        at(&["/models/door/door-routes.yaml"]),
        door,
        at(&["/system/tenir-models-support/fetch.yaml"]),
        at(&["/support-assistant/checkpoints.yaml"]),
        at(&["printf", "support-assistant-fetch-9c925d64d727"]),
        at(&["until", "support-assistant-fetch-9c925d64d727"]),
        at(&["/support-assistant/fa78ff25-server.yaml"]),
        at(&["readyReplicas", "support-assistant-fa78ff25-kserve"]),
    ];
    assert!(in_order.is_sorted(), "{in_order:?} in {commands:#?}");
    let namespace = at(&["/serving/model-door/namespace.yaml"]);
    assert!(namespace < in_order[0]);
}

/// Every file that the notes apply is in the record, none twice in vain, and
/// of the models none is left out but those of what answers nobody yet.
#[test]
fn every_file_of_a_model_that_answers_is_applied() {
    let (_, _, tree) = rendered(|_, _| {});
    let notes = notes(&tree);
    let applied: Vec<&str> = commands(&notes)
        .iter()
        .filter_map(|c| c.split_once("--force-conflicts -f ")?.1.split(' ').next())
        .filter(|path| *path != "-")
        .collect();
    let there: Vec<String> = tree.files.keys().map(ToString::to_string).collect();
    for path in &applied {
        assert!(there.iter().any(|t| t == path), "{path} is not there");
    }
    let of_models = there.iter().filter(|path| path.contains("/models/"));
    let left: Vec<&String> = of_models
        .filter(|path| !applied.contains(&path.as_str()))
        .collect();
    assert_eq!(
        left,
        [
            "platform/lab/models/support/triage/9667cf89-router.yaml",
            "platform/lab/models/support/triage/9667cf89-server.yaml",
            "platform/lab/models/support/triage/checkpoints.yaml",
        ]
    );
    // An account that is not there gets no right.
    assert!(applied.iter().all(|path| !path.contains("/keeper-")));
}

/// The Job in the notes is the one that the keeper starts, so that a keeper
/// that comes back meanwhile leaves it to its end. Its keys may be missing: the
/// record does not say whether the files ask for a sign-in.
#[test]
fn the_job_in_the_notes_is_the_keeper_s() {
    let (platform, charter, tree) = rendered(|_, _| {});
    let notes = notes(&tree);
    let jobs: Vec<Value> = commands(&notes)
        .iter()
        .filter_map(|c| c.strip_prefix("printf '%s' '")?.split_once("' | kubectl"))
        .map(|(job, _)| serde_json::from_str(job).unwrap())
        .collect();
    let [job] = jobs.as_slice() else {
        panic!("two versions of the same files are fetched once: {jobs:#?}");
    };
    let model = &platform.models[0];
    let keeper_s = model_fetch::fetch_job(&model_fetch::Fetch {
        model,
        version: &model.versions[1],
        charter: &charter,
        tenir_image: job["spec"]["template"]["spec"]["containers"][0]["image"]
            .as_str()
            .unwrap(),
        signs_in: true,
    });
    let mut keeper_s = serde_json::to_value(keeper_s.unwrap()).unwrap();
    let env = "/spec/template/spec/containers/0/env/0/valueFrom/secretKeyRef";
    let key = keeper_s.pointer_mut(env).unwrap();
    assert!(key["optional"].is_null());
    key["optional"] = Value::Bool(true);
    assert_eq!(*job, keeper_s);
}

/// A shell reads every command, and none of them hides a second one.
#[test]
fn a_shell_reads_every_command() {
    let private = |_: &mut Platform, charter: &mut Charter| {
        charter.registry = Some(
            serde_json::from_value(serde_json::json!({
                "wraps": "registry.example.com/acme/agents",
                "pushSecret": "push", "pullSecret": "pull",
            }))
            .unwrap(),
        );
    };
    let notes = rebuild(private);
    let commands = commands(&notes);
    for namespace in ["tenir-models", "tenir-models-support"] {
        let made = at(
            &commands,
            &[&format!("-n {namespace} create secret generic pull ")],
        );
        assert!(made < at(&commands, &["wait --for=create", "deployment/door "]));
    }
    for command in commands {
        let mut shell = Command::new("bash")
            .args(["-n"])
            .stdin(Stdio::piped())
            .spawn()
            .expect("bash runs");
        let mut stdin = shell.stdin.take().unwrap();
        // What a person puts in their own value for.
        let filled = command.replace(['<', '>'], "");
        writeln!(stdin, "{filled}").unwrap();
        drop(stdin);
        assert!(shell.wait().unwrap().success(), "{command}");
    }
}

/// What the platform had from the cluster is in no file of the record, so the
/// notes ask for it. Without a class of volumes each copy fetches its own files,
/// and no Job does.
#[test]
fn what_the_record_does_not_hold_is_asked_for() {
    let notes = rebuild(|platform, charter| {
        platform
            .components
            .retain(|c| !["kserve", "cert-manager"].contains(&c.pack.as_str()));
        charter.checkpoints.as_mut().unwrap().storage_class = None;
        platform.models[0].versions[0].source = ModelSource::parse("pvc://acme/qwen").unwrap();
        platform.models[0].versions[0].id = platform.models[0].versions[0].computed_id();
    });
    let from = notes.find("## What the cluster needs").unwrap();
    insta::assert_snapshot!(&notes[from..]);
}

/// A model that answers nobody yet holds no GPU for a proof that nobody runs.
#[test]
fn a_model_that_answers_nobody_yet_does_not_come_back() {
    let notes = rebuild(|platform, _| {
        platform.models.remove(0);
        assert_eq!(platform.models[0].versions[0].phase, ModelPhase::Proving);
    });
    let from = notes.find("## Models").unwrap();
    let to = notes.find("## Credentials").unwrap();
    insta::assert_snapshot!(&notes[from..to]);
}

/// The door mounts its routes whether or not a model answers behind it.
#[test]
fn the_door_has_its_routes_before_it_is_waited_for() {
    let notes = rebuild(|platform, _| platform.models.clear());
    let commands = commands(&notes);
    let routes = at(&commands, &["/models/door/door-routes.yaml"]);
    assert!(routes < at(&commands, &["wait --for=create", "deployment/door "]));
    assert!(!notes.contains("## Models"), "{notes}");
    assert!(!notes.contains("## Before the build"), "{notes}");
}
