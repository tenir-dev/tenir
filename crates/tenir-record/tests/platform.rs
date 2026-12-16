// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

mod common;

use tenir_record::Platform;
use tenir_record::platform::Parameter;

#[test]
fn platform_files_load_and_fail_as_expected() {
    let loaded = common::assert_all_load::<Platform>("platforms/valid");
    common::assert_all_fail_as_expected::<Platform>("platforms/invalid");

    let built = &loaded
        .iter()
        .find(|(path, _)| path.ends_with("built.yaml"))
        .unwrap()
        .1;
    let substrate = built.component("agent-substrate").unwrap();
    assert_eq!(substrate.version, "v1.0.1");
    assert_eq!(
        substrate.parameters["credentialProvider"],
        Parameter::Flag(true)
    );
    assert_eq!(
        built.component("worker-pool").unwrap().parameters["replicas"],
        Parameter::Number(4)
    );
    assert!(built.component("ax").unwrap().pin.is_some());

    let upgrading = &loaded
        .iter()
        .find(|(path, _)| path.ends_with("upgrading.yaml"))
        .unwrap()
        .1;
    let change = upgrading.component("ax").unwrap().change.as_ref().unwrap();
    assert_eq!(
        (change.target.as_deref(), change.step.as_str()),
        (Some("1a2b3c4d5e6f"), "wrap-images")
    );

    // A platform of 0.6.2 has no build; one under way names its entry and
    // where it began.
    assert!(built.build.is_none() && upgrading.build.is_none());
    let building = &loaded
        .iter()
        .find(|(path, _)| path.ends_with("building.yaml"))
        .unwrap()
        .1;
    let build = building.build.as_ref().unwrap();
    assert_eq!(
        (build.entry.as_str(), build.from.as_str()),
        (
            "build-lab-0-1-0",
            "06da3b73fc9aacf144a061f1c9beb110949f1814"
        )
    );
    assert!(building.components.iter().all(|c| c.change.is_none()));
}

/// The record's own rule says which change of a placed agent is a new
/// version: callers, the hosts it reaches and
/// `atOnce` are none; each field that reaches the actor template, the
/// image, the ready path, the limits, the kept directories and the model,
/// is one, by its name. A mixed change names only the part that makes a
/// new version, and what else of it would be none alone.
#[test]
fn a_placed_agent_s_change_is_a_new_version_only_by_the_record_s_own_rule() {
    use tenir_record::platform::PlacedAgent;
    use tenir_record::values::WorkloadRef;
    use tenir_record::workload::Workload;

    const ACCEPTED: &str = "kind: Workload
version: v1alpha1
type: agent
team: growth
image: ghcr.io/acme/agents/notes@sha256:4be1a3c5d7e9f0b2c4d6e8f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e3f5a7b9
serve:
  per: session
  ready: /healthz
  callers: [\"pod:helpdesk/web\", \"pod:helpdesk/bot\"]
  resumeWithin: 5s
keep: { files: [/data] }
reach:
  hosts: [api.github.com, example.com]
allocation: { cpu: 500m, memory: 1Gi, atOnce: 3 }
";
    let file = |edit: &dyn Fn(&str) -> String| -> Workload {
        let text = edit(ACCEPTED);
        tenir_record::from_yaml(&text).unwrap_or_else(|e| panic!("{text}\n{e:?}"))
    };
    let w = WorkloadRef::parse("growth/notes").unwrap();
    let placed = PlacedAgent::of(&w, &file(&|t| t.to_owned()), None).unwrap();
    type Case<'a> = (
        &'a str,
        &'a dyn Fn(&str) -> String,
        Vec<&'a str>,
        Vec<&'a str>,
    );
    let cases: [Case; 11] = [
        (
            "a dropped caller",
            &|t| t.replace(", \"pod:helpdesk/bot\"", ""),
            vec!["serve"],
            vec![],
        ),
        (
            "an added caller",
            &|t| {
                t.replace(
                    "\"pod:helpdesk/bot\"",
                    "\"pod:helpdesk/bot\", \"pod:helpdesk/ops\"",
                )
            },
            vec!["serve"],
            vec![],
        ),
        (
            "a narrowed reach",
            &|t| t.replace(", example.com", ""),
            vec!["reach"],
            vec![],
        ),
        (
            "a lowered atOnce",
            &|t| t.replace("atOnce: 3", "atOnce: 1"),
            vec!["allocation"],
            vec![],
        ),
        (
            "a new image",
            &|t| t.replace("@sha256:4be1", "@sha256:5be1"),
            vec!["image"],
            vec!["image"],
        ),
        (
            "more CPU",
            &|t| t.replace("cpu: 500m", "cpu: 750m"),
            vec!["allocation"],
            vec!["allocation.cpu"],
        ),
        (
            "more memory",
            &|t| t.replace("memory: 1Gi", "memory: 2Gi"),
            vec!["allocation"],
            vec!["allocation.memory"],
        ),
        (
            "another ready path",
            &|t| t.replace("ready: /healthz", "ready: /ready"),
            vec!["serve"],
            vec!["serve.ready"],
        ),
        (
            "another kept directory",
            &|t| t.replace("files: [/data]", "files: [/state]"),
            vec!["keep"],
            vec!["keep.files"],
        ),
        (
            "a model reached",
            &|t| t.replace("reach:\n", "reach:\n  model: openai\n"),
            vec!["reach"],
            vec!["reach.model"],
        ),
        (
            "a new image and a dropped caller",
            &|t| {
                t.replace("@sha256:4be1", "@sha256:5be1")
                    .replace(", \"pod:helpdesk/bot\"", "")
            },
            vec!["image", "serve"],
            vec!["image"],
        ),
    ];
    for (what, edit, differs, new_version) in cases {
        let accepted = file(edit);
        assert_eq!(placed.differs(&accepted), differs, "{what}");
        assert_eq!(placed.new_version(&accepted), new_version, "{what}");
        assert_eq!(
            placed.same_version(&accepted),
            new_version.is_empty(),
            "{what}"
        );
        // What the record counts as one session version holds whenever the
        // agent is placed again.
        if placed.same_version(&accepted) {
            assert!(
                placed.form().same_session_version(&accepted),
                "{what}: within the record's session version"
            );
        }
    }
    // A mixed change: what of it would be none alone.
    let mixed = file(&|t| {
        t.replace("cpu: 500m", "cpu: 750m")
            .replace("atOnce: 3", "atOnce: 1")
            .replace("reach:\n", "reach:\n  model: openai\n")
    });
    assert_eq!(
        placed.new_version(&mixed),
        ["allocation.cpu", "reach.model"]
    );
    assert_eq!(placed.besides_new_version(&mixed), ["allocation"]);
    let cpu_alone = file(&|t| t.replace("cpu: 500m", "cpu: 750m"));
    assert_eq!(placed.besides_new_version(&cpu_alone), Vec::<&str>::new());
    // `per` and `tenantsFrom` are new versions: the session driver keys
    // each actor by them. `tenantsFrom` in another order is the same.
    let tenant = file(&|t| t.replace("per: session", "per: tenant"));
    assert_eq!(placed.new_version(&tenant), ["serve.per"]);
    assert_eq!(placed.besides_new_version(&tenant), Vec::<&str>::new());
    let trusting = |from: &'static str| {
        file(&move |t| {
            t.replace("per: session", "per: tenant")
                .replace("  ready:", &format!("  tenantsFrom: [{from}]\n  ready:"))
        })
    };
    let one = trusting("\"pod:helpdesk/web\"");
    let placed_tenant = PlacedAgent::of(&w, &one, None).unwrap();
    let two = trusting("\"pod:helpdesk/web\", \"pod:helpdesk/bot\"");
    assert_eq!(placed_tenant.new_version(&two), ["serve.tenantsFrom"]);
    let placed_two_trusted = PlacedAgent::of(&w, &two, None).unwrap();
    let swapped = trusting("\"pod:helpdesk/bot\", \"pod:helpdesk/web\"");
    assert!(placed_two_trusted.same_version(&swapped));
    // An order is no change at all: the entry is placed as accepted.
    assert_eq!(placed_two_trusted.differs(&swapped), Vec::<&str>::new());
    // Kept directories in another order are the same ones.
    let two = file(&|t| t.replace("files: [/data]", "files: [/data, /cache]"));
    let placed_two = PlacedAgent::of(&w, &two, None).unwrap();
    let swapped = file(&|t| t.replace("files: [/data]", "files: [/cache, /data]"));
    assert_eq!(placed_two.new_version(&swapped), Vec::<&str>::new());
    assert!(placed_two.same_version(&swapped));
    assert_eq!(placed_two.differs(&swapped), Vec::<&str>::new());
    assert_eq!(placed_two.besides_new_version(&swapped), Vec::<&str>::new());
    // A directory dropped is still a change.
    assert_eq!(placed_two.differs(&file(&|t| t.to_owned())), ["keep"]);
}

/// An entry is a trial's draft version or an accepted agent being tried
/// before it serves, never both: the record refuses an entry with both
/// marks, and takes either alone.
#[test]
fn an_entry_with_both_marks_is_refused() {
    use tenir_record::Validate;
    use tenir_record::platform::PlacedAgent;
    use tenir_record::values::WorkloadRef;

    let loaded = common::assert_all_load::<Platform>("platforms/valid");
    let mut platform = loaded
        .iter()
        .find(|(path, _)| path.ends_with("built.yaml"))
        .unwrap()
        .1
        .clone();
    let file: tenir_record::workload::Workload = tenir_record::from_yaml(
        "kind: Workload
version: v1alpha1
type: agent
team: growth
image: ghcr.io/acme/agents/notes@sha256:4be1a3c5d7e9f0b2c4d6e8f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e3f5a7b9
serve:
  per: session
  ready: /healthz
  callers: [\"pod:helpdesk/web\"]
allocation: { cpu: 500m, memory: 1Gi, atOnce: 1 }
",
    )
    .unwrap();
    let entry = PlacedAgent::of(&WorkloadRef::parse("growth/notes").unwrap(), &file, None).unwrap();
    for (trial, trying, refused) in [
        (None, false, false),
        (Some(7), false, false),
        (None, true, false),
        (Some(7), true, true),
    ] {
        platform.agents = vec![PlacedAgent {
            trial,
            trying,
            ..entry.clone()
        }];
        let errors: Vec<String> = platform
            .validate()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            errors.iter().any(|e| e.contains("agents[0].trying")
                && e.contains("never an accepted agent being tried")),
            refused,
            "{trial:?} {trying}: {errors:?}"
        );
    }
}
