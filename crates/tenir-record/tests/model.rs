// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A model as a workload: its file is written as it is read, says what it
//! still lacks, and becomes the entry of the platform file.

mod common;

use std::collections::BTreeMap;

use tenir_record::charter::WorkloadType;
use tenir_record::model::{ModelPhase, PlacedModel};
use tenir_record::platform::Platform;
use tenir_record::values::{Date, ModelSource, WorkloadRef};
use tenir_record::{Completeness, Scenario, Snapshot, Workload, from_yaml};

fn text(name: &str) -> String {
    std::fs::read_to_string(common::fixtures_dir().join("workloads/valid").join(name)).unwrap()
}

/// The support assistant's file, with each `from` as its `to`.
fn assistant(changes: &[(&str, &str)]) -> Workload {
    let mut file = text("model.yaml");
    for (from, to) in changes {
        assert!(file.contains(from), "{from:?} is not in the file");
        file = file.replace(from, to);
    }
    from_yaml(&file).unwrap_or_else(|e| panic!("{e:#?}\n{file}"))
}

fn classes(workload: &Workload) -> Vec<String> {
    let model = workload.model.as_ref().unwrap();
    model.traffic.names().map(ToString::to_string).collect()
}

/// The order of the classes is their priority: nothing between reading and
/// writing may sort them.
#[test]
fn the_classes_keep_their_order() {
    let file = assistant(&[]);
    assert_eq!(classes(&file), ["chat", "documents", "batch"]);
    let written = serde_saphyr::to_string(&file).unwrap();
    let again: Workload = from_yaml(&written).unwrap();
    assert_eq!(classes(&again), ["chat", "documents", "batch"], "{written}");
    assert_eq!(again, file, "{written}");
    // Another order is another file.
    let other = assistant(&[
        ("  chat:", "  zz:"),
        ("  documents:", "  chat:"),
        ("  zz:", "  documents:"),
    ]);
    assert_eq!(classes(&other), ["documents", "chat", "batch"]);
}

/// Tenir writes back what the team wrote, in the team's own units, and no
/// field that a model does not have.
#[test]
fn a_model_is_written_as_its_team_wrote_it() {
    for name in ["model.yaml", "model-declared.yaml"] {
        let file: Workload = from_yaml(&text(name)).unwrap();
        let written: serde_json::Value =
            serde_saphyr::from_str(&serde_saphyr::to_string(&file).unwrap()).unwrap();
        let read: serde_json::Value = serde_saphyr::from_str(&text(name)).unwrap();
        assert_eq!(written, read, "{name}");
    }
}

#[test]
fn a_model_says_what_it_lacks_until_nothing_is_missing() {
    let declared: Workload = from_yaml(&text("model-declared.yaml")).unwrap();
    assert_eq!(declared.completeness(0), Completeness::Declared);
    assert_eq!(
        declared.missing(0),
        [
            "the full commit of the model (model.source)",
            "the name that its callers send (model.name)",
            "a caller (serve.callers)",
            "a class of calls (traffic)",
            "the GPUs it may hold (allocation.gpus)",
        ]
    );
    let file = assistant(&[]);
    assert_eq!(file.missing(0), Vec::<&str>::new());
    // Its promise is in its classes: scenarios are the team's choice.
    assert_eq!(file.completeness(0), Completeness::Complete);
    assert_eq!(file.completeness(2), Completeness::Complete);
    let unruled = assistant(&[("pass: 9 of 10\n", "")]);
    assert_eq!(unruled.missing(2), ["a pass rule for the scenarios"]);
    // A bucket has no commit to name.
    let bucket = assistant(&[(
        "hf://Qwen/Qwen3.6-27B-FP8:9c925d64d72725edaf899c6cb9c377fd0709d9c5",
        "s3://acme-models/qwen3",
    )]);
    assert_eq!(bucket.missing(0), Vec::<&str>::new());
}

/// The entry holds what the accepted file says of the model, and tells each
/// field that the file changed since.
#[test]
fn an_entry_tells_what_its_file_changed() {
    let path = common::fixtures_dir().join("platforms/valid");
    let versions = std::fs::read_dir(path)
        .unwrap()
        .filter_map(|f| {
            let text = std::fs::read_to_string(f.unwrap().path()).unwrap();
            from_yaml::<Platform>(&text).ok()?.models.into_iter().next()
        })
        .next()
        .expect("a platform with a model")
        .versions;
    let source = versions[0].source.to_string();
    let theirs = "hf://Qwen/Qwen3.6-27B-FP8:9c925d64d72725edaf899c6cb9c377fd0709d9c5";
    let file = assistant(&[(theirs, &source)]);
    let workload = WorkloadRef::parse("support/answers").unwrap();
    let entry = PlacedModel::of(&workload, &file, versions, None).unwrap();
    assert_eq!(entry.workload(), workload);
    assert_eq!(entry.served_name.as_str(), "support-assistant");
    assert_eq!(entry.differs(&file), Vec::<&str>::new());

    let id = entry.versions[0].computed_id();
    for (from, to, field) in [
        (source.as_str(), "s3://acme-models/another", "model.source"),
        ("name: support-assistant", "name: helpdesk", "model.name"),
        ("[growth/triage, ", "[", "serve.callers"),
        ("ttft: 1s", "ttft: 2s", "traffic"),
        ("  chat:", "  talk:", "traffic"),
    ] {
        let changed = assistant(&[(theirs, &source), (from, to)]);
        assert_eq!(entry.differs(&changed), [field], "{from} -> {to}");
        let next = PlacedModel::of(&workload, &changed, entry.versions.clone(), None).unwrap();
        assert_eq!(next.versions[0].computed_id(), id, "no new version");
    }
    // The callers are a set; the classes are not.
    let callers = assistant(&[
        (theirs, &source),
        (
            "[growth/triage, \"pod:support-apps/assistant\"]",
            "[\"pod:support-apps/assistant\", growth/triage]",
        ),
    ]);
    assert_eq!(entry.differs(&callers), Vec::<&str>::new());
    let mut order = entry.clone();
    order.classes.swap(0, 1);
    assert_eq!(order.differs(&file), ["traffic"]);

    // While a new source is proven, the one that serves has the old one.
    let old = |phase| {
        let mut version = entry.versions[0].clone();
        version.source = ModelSource::parse("s3://acme-models/another").unwrap();
        version.phase = phase;
        version
    };
    let new = |phase| {
        let mut version = entry.versions[0].clone();
        version.phase = phase;
        version
    };
    use ModelPhase::{Fetching, Leaving, Proving, Serving};
    for (versions, differs) in [
        (vec![old(Serving), new(Fetching)], false),
        (vec![old(Serving), new(Proving)], false),
        (vec![old(Leaving), new(Serving)], false),
        (vec![new(Serving)], false),
        // The team put its file back, and the change it left is still there.
        (vec![new(Serving), old(Proving)], true),
        (vec![new(Serving), old(Fetching)], true),
        // What answers is not what the team accepted.
        (vec![new(Leaving), old(Serving)], true),
        (vec![old(Serving)], true),
        (vec![], true),
    ] {
        let mut placed = entry.clone();
        placed.versions = versions;
        let told = placed.differs(&file);
        assert_eq!(
            told == ["model.source"],
            differs,
            "{told:?}: {:?}",
            placed.versions
        );
        assert_eq!(told.is_empty(), !differs, "{told:?}");
    }

    let task: Workload = from_yaml(&text("release-notes.yaml")).unwrap();
    assert_eq!(entry.differs(&task), ["type"]);
    assert!(
        PlacedModel::of(&workload, &task, Vec::new(), None)
            .unwrap_err()
            .contains("is not a model")
    );
}

/// Each type has its own scenarios, and a scenario next to another type of
/// workload is told what that type has.
#[test]
fn a_scenario_suits_one_type_of_workload() {
    let head = "kind: Scenario\nversion: v1alpha1\n";
    let scenario = |body: &str| -> Scenario {
        from_yaml(&format!("{head}{body}")).unwrap_or_else(|e| panic!("{e:#?}"))
    };
    let of = [
        (
            WorkloadType::Task,
            scenario("goal: Triage\ncheck: { exitCode: 0 }\n"),
        ),
        (
            WorkloadType::Agent,
            scenario("goal: Triage\nrequest: { path: /x }\ncheck: { answer: { status: 200 } }\n"),
        ),
        (
            WorkloadType::Model,
            scenario(
                "messages: [{ role: user, content: Hello }]\ncheck: { output: \"[Hh]ello\" }\n",
            ),
        ),
        (
            WorkloadType::Model,
            scenario("check: { task: support/quality }\n"),
        ),
    ];
    let types = [WorkloadType::Task, WorkloadType::Agent, WorkloadType::Model];
    for (own, scenario) in &of {
        for kind in types {
            assert_eq!(
                scenario.misfit(kind).is_none(),
                kind == *own,
                "{kind:?}: {scenario:?}"
            );
        }
    }
}

/// What only a model's place in the repository tells: its folder names what
/// runs in the cluster, and its questions come from its own team's task.
#[test]
fn a_model_s_folder_and_its_task_are_held_to_its_team() {
    let errors_of = |team: &str, folder: &str, task: &str| {
        let files = BTreeMap::from([
            (
                format!("workloads/{team}/{folder}/workload.yaml"),
                text("model.yaml")
                    .replace("team: support\n", &format!("team: {team}\n"))
                    .into_bytes(),
            ),
            (
                format!("workloads/{team}/{folder}/scenarios/quality/scenario.yaml"),
                format!("kind: Scenario\nversion: v1alpha1\ncheck: {{ task: {task} }}\n")
                    .into_bytes(),
            ),
        ]);
        let (_, errors) = Snapshot::from_files(files);
        errors.iter().map(ToString::to_string).collect::<Vec<_>>()
    };
    let errors = |folder: &str, task: &str| errors_of("support", folder, task);
    assert_eq!(errors("answers", "support/quality"), Vec::<String>::new());
    // Its namespace is named after its team.
    let team = "t".repeat(51);
    let named = errors_of(&team, "answers", &format!("{team}/quality"));
    assert_eq!(named.len(), 1, "{named:#?}");
    assert!(named[0].contains("51 characters"), "{named:#?}");
    let other = errors("answers", "growth/quality");
    assert_eq!(other.len(), 1, "{other:#?}");
    assert!(
        other[0].contains("growth/quality is a task of another team"),
        "{other:#?}"
    );
    let digit = errors("3-answers", "support/quality");
    assert_eq!(digit.len(), 1, "{digit:#?}");
    assert!(digit[0].contains("starts with a digit"), "{digit:#?}");
    let long = errors(&"a".repeat(31), "support/quality");
    assert_eq!(long.len(), 1, "{long:#?}");
    assert!(long[0].contains("is 31 characters"), "{long:#?}");
}

/// A model that goes leaves a note, for 30 days and as long as no change of a
/// model comes, and one that comes back takes its note with it.
#[test]
fn a_model_that_goes_leaves_a_note() {
    let day = |text: &str| Date::parse(text).unwrap();
    let path = common::fixtures_dir().join("platforms/valid/models.yaml");
    let before: Platform = from_yaml(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(before.retired_models.is_empty());
    let model = before.models[0].clone();
    let mut off = before.clone();
    off.models.retain(|m| m.workload() != model.workload());
    off.note_retired(&before, &day("2026-12-24"), &[]);
    let written = serde_saphyr::to_string(&off.retired_models).unwrap();
    let callers = serde_json::to_value(&model.callers).unwrap();
    assert_eq!(
        serde_saphyr::from_str::<serde_json::Value>(&written).unwrap(),
        serde_json::json!([{
            "team": model.team, "name": model.name, "callers": callers, "retired": "2026-12-24",
        }])
    );
    let notes = off.retired_models.clone();

    // Another change of a model, 30 days after and one more.
    for (today, stays) in [
        ("2026-12-24", true),
        ("2027-01-23", true),
        ("2027-01-24", false),
    ] {
        let mut next = off.clone();
        next.note_retired(&off, &day(today), &[]);
        assert_eq!(next.retired_models == notes, stays, "{today}");
        assert_eq!(next.retired_models.is_empty(), !stays, "{today}");
    }

    // The change that is open since the day before stays as it is.
    let mut later = before.clone();
    later.models.clone_from(&off.models);
    later.note_retired(&before, &day("2026-12-25"), &notes);
    assert_eq!(later, off);
    let mut open = off.clone();
    open.note_retired(&off, &day("2027-01-24"), &notes);
    assert_eq!(open, off);
    // A day still to come is not kept, nor one more than 30 days ago.
    for (kept, today) in [("2099-01-01", "2026-12-25"), ("2026-12-24", "2027-02-02")] {
        let mut odd = notes.clone();
        odd[0].retired = day(kept);
        let mut change = later.clone();
        change.note_retired(&before, &day(today), &odd);
        assert_eq!(change.retired_models[0].retired, day(today));
    }
    // Not with other callers than the model has by now.
    let mut other = notes.clone();
    other[0].callers.clear();
    let mut changed = later.clone();
    changed.note_retired(&before, &day("2026-12-25"), &other);
    assert_eq!(changed.retired_models[0].callers, model.callers);
    assert_eq!(changed.retired_models[0].retired, day("2026-12-25"));

    // The same name is placed again.
    let mut again = off.clone();
    again.models.push(model);
    again.note_retired(&off, &day("2026-12-25"), &[]);
    assert!(again.retired_models.is_empty());
}
