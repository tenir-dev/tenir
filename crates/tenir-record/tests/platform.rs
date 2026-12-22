// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

mod common;

use tenir_record::Platform;
use tenir_record::platform::Parameter;
use tenir_record::values::ImageRef;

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

/// The notes agent's accepted file, with `edit` applied to its text.
fn notes(edit: impl Fn(&str) -> String) -> tenir_record::workload::Workload {
    tenir_record::from_yaml(&edit(
        "kind: Workload
version: v1alpha1
type: agent
team: growth
image: ghcr.io/acme/agents/notes@sha256:4be1a3c5d7e9f0b2c4d6e8f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e3f5a7b9
serve:
  per: session
  ready: /healthz
  callers: [\"pod:helpdesk/web\"]
keep: { files: [/data] }
allocation: { cpu: 500m, memory: 1Gi, atOnce: 1 }
",
    ))
    .unwrap()
}

const NEW_IMAGE: &str = "ghcr.io/acme/agents/notes@sha256:9f8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b4a39281706f5e4d3c2b1a0";

fn notes_ref() -> tenir_record::values::WorkloadRef {
    tenir_record::values::WorkloadRef::parse("growth/notes").unwrap()
}

/// A new version placed beside an agent's version keeps that version as the
/// one new sessions get and takes the name its image gives; a resize, whose
/// image is the same, gets that name and six hex digits of its own fields.
/// Once the next version passes, it becomes the version new sessions get,
/// with its name and the time the agent was first placed, and the version
/// that served joins the earlier ones; going back to an earlier form makes
/// it the version new sessions get again, under its name, without a next
/// version; and an earlier version goes alone. Fails when a version's name
/// moves with a switch, when a resize takes the name of the version it
/// resizes, or when going back keeps a next version.
#[test]
fn a_new_version_is_placed_beside_switched_to_gone_back_from_and_dropped() {
    use tenir_record::platform::PlacedAgent;
    use tenir_record::values::Timestamp;

    let at = Timestamp::parse("2026-12-10T09:00:00Z").unwrap();
    let v1 = PlacedAgent::of(&notes_ref(), &notes(|t| t.to_owned()), Some(at)).unwrap();
    assert_eq!(v1.version_name().unwrap().as_str(), "v4be1a3c5");
    assert_eq!(v1.version, None, "a first version's name is its image's");

    let image = notes(|t| {
        t.replace(
            &t[t.find("ghcr").unwrap()..t.find("\nserve").unwrap()],
            NEW_IMAGE,
        )
    });
    let beside = v1.beside(&notes_ref(), &image).unwrap();
    let next = beside.next.as_deref().unwrap();
    assert_eq!(next.version_name().unwrap().as_str(), "v9f8e7d6c");
    assert_eq!(
        (next.version.as_ref(), next.placed_at.as_ref()),
        (None, None)
    );
    assert_eq!(
        beside.without_next(),
        v1,
        "the version that serves stays as it is"
    );

    let resized = notes(|t| t.replace("memory: 1Gi", "memory: 2Gi"));
    let resize = v1.beside(&notes_ref(), &resized).unwrap();
    let name = resize.next.as_deref().unwrap().version_name().unwrap();
    assert!(
        name.as_str().starts_with("v4be1a3c5-") && name.as_str().len() == "v4be1a3c5-".len() + 6,
        "{name}"
    );
    assert_eq!(
        resize.next.as_deref().unwrap().version.as_ref(),
        Some(&name)
    );

    let switched = beside.switched().unwrap().unwrap();
    assert_eq!(switched.image.as_str(), NEW_IMAGE);
    assert_eq!(switched.version_name().unwrap().as_str(), "v9f8e7d6c");
    assert_eq!(switched.placed_at, Some(at));
    assert_eq!(switched.next, None);
    assert_eq!(switched.earlier, vec![v1.as_version().unwrap()]);
    assert_eq!(switched.live_names().len(), 2);

    // The resize switched to, then a new image beside it: the resize keeps
    // its name, which the image no longer gives.
    let resize_serves = resize.switched().unwrap().unwrap();
    assert_eq!(resize_serves.version_name().unwrap(), name);
    let then = resize_serves.beside(&notes_ref(), &image).unwrap();
    assert_eq!(
        then.next
            .as_deref()
            .unwrap()
            .version_name()
            .unwrap()
            .as_str(),
        "v9f8e7d6c"
    );

    // Going back to the first form, while a next version is beside.
    let over = switched.beside(&notes_ref(), &resized.clone()).unwrap();
    assert!(over.next.is_some());
    let back = over
        .back_to(&notes_ref(), &notes(|t| t.to_owned()))
        .unwrap()
        .unwrap();
    assert_eq!(back.version_name().unwrap().as_str(), "v4be1a3c5");
    assert_eq!(back.version, None);
    assert_eq!(
        back.next, None,
        "the accepted file is no longer the next version"
    );
    assert_eq!(back.placed_at, Some(at));
    assert_eq!(
        back.earlier
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        ["v9f8e7d6c"]
    );
    assert!(
        over.back_to(&notes_ref(), &resized).is_none(),
        "no earlier version is that form"
    );

    // An earlier version goes alone; the one that serves never does.
    let dropped = switched.dropped(&v1.version_name().unwrap()).unwrap();
    assert_eq!(
        dropped,
        PlacedAgent {
            earlier: Vec::new(),
            ..switched.clone()
        }
    );
    assert!(
        switched
            .dropped(&switched.version_name().unwrap())
            .is_none()
    );
}

/// The record refuses an entry whose versions are not what Tenir writes: a
/// next version or an earlier one on a draft version on trial or on an
/// agent tried before it serves, a version named twice, and a next version
/// with versions or marks of its own.
#[test]
fn an_entry_s_versions_are_held_to_their_shape() {
    use tenir_record::Validate;
    use tenir_record::platform::PlacedAgent;

    let loaded = common::assert_all_load::<Platform>("platforms/valid");
    let mut platform = loaded
        .iter()
        .find(|(path, _)| path.ends_with("built.yaml"))
        .unwrap()
        .1
        .clone();
    let v1 = PlacedAgent::of(&notes_ref(), &notes(|t| t.to_owned()), None).unwrap();
    let resized = notes(|t| t.replace("memory: 1Gi", "memory: 2Gi"));
    let beside = v1.beside(&notes_ref(), &resized).unwrap();
    let mut errors = |entry: PlacedAgent| {
        platform.agents = vec![entry];
        platform
            .validate()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<String>>()
    };
    assert_eq!(errors(beside.clone()), Vec::<String>::new());
    assert_eq!(
        errors(beside.switched().unwrap().unwrap()),
        Vec::<String>::new()
    );
    let trying = PlacedAgent {
        trying: true,
        ..beside.clone()
    };
    assert!(
        errors(trying)
            .iter()
            .any(|e| e.contains("agents[0].next") && e.contains("have one version")),
    );
    let mut twice = beside.switched().unwrap().unwrap();
    twice.earlier.push(twice.earlier[0].clone());
    assert!(
        errors(twice)
            .iter()
            .any(|e| e.contains("named more than once"))
    );
    let mut nested = beside.clone();
    nested.next.as_mut().unwrap().trying = true;
    assert!(
        errors(nested)
            .iter()
            .any(|e| e.contains("agents[0].next") && e.contains("the accepted file's entry alone")),
    );
}

/// An entry of an agent is held to what the record says of every entry: it
/// is placed once, as a task or as an agent; the image of the entry, of its
/// next version and of each earlier version is pinned by digest; and a next
/// version is the agent's own.
#[test]
fn an_entry_is_placed_once_and_its_images_are_pinned_and_its_next_version_is_its_own() {
    use tenir_record::Validate;
    use tenir_record::platform::{Placed, PlacedAgent};

    let loaded = common::assert_all_load::<Platform>("platforms/valid");
    let mut platform = loaded
        .iter()
        .find(|(path, _)| path.ends_with("built.yaml"))
        .unwrap()
        .1
        .clone();
    let image = "ghcr.io/acme/agents/notes@sha256:4be1a3c5d7e9f0b2c4d6e8f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e3f5a7b9";
    let v1 = PlacedAgent::of(&notes_ref(), &notes(|t| t.to_owned()), None).unwrap();
    let resized = notes(|t| t.replace("memory: 1Gi", "memory: 2Gi"));
    let beside = v1.beside(&notes_ref(), &resized).unwrap();
    let served = beside.switched().unwrap().unwrap();
    let task: Placed = serde_saphyr::from_str(&format!(
        "workload: growth/notes\nimage: {image}\noriginal: {image}\ncommand: [python3]\nfinishWithin: 5m\nallocation: {{ cpu: 500m, memory: 1Gi, atOnce: 1 }}\n"
    ))
    .unwrap();
    let mut errors = |tasks: Vec<Placed>, agents: Vec<PlacedAgent>| {
        platform.workloads = tasks;
        platform.agents = agents;
        platform
            .validate()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<String>>()
    };
    assert_eq!(errors(Vec::new(), vec![v1.clone()]), Vec::<String>::new());
    // Placed twice, as an agent and again, or as an agent and as a task.
    for (tasks, agents) in [
        (Vec::new(), vec![v1.clone(), v1.clone()]),
        (vec![task], vec![v1.clone()]),
    ] {
        let got = errors(tasks, agents);
        assert!(
            got.iter()
                .any(|e| e
                    .contains("growth/notes is placed more than once, as a task or as an agent")),
            "{got:?}"
        );
    }
    // An image by a tag, in the entry, in its next version and in an
    // earlier version.
    let by_tag = ImageRef::parse("ghcr.io/acme/agents/notes:1.0.0").unwrap();
    let mut entry = v1.clone();
    entry.image = by_tag.clone();
    let got = errors(Vec::new(), vec![entry]);
    assert!(
        got.iter()
            .any(|e| e.contains("agents[0].image") && e.contains("must be pinned by digest")),
        "{got:?}"
    );
    let mut next = beside.clone();
    next.next.as_mut().unwrap().image = by_tag.clone();
    let got = errors(Vec::new(), vec![next]);
    assert!(
        got.iter()
            .any(|e| e.contains("agents[0].next.image") && e.contains("must be pinned by digest")),
        "{got:?}"
    );
    let mut earlier = served.clone();
    earlier.earlier[0].image = by_tag;
    let got = errors(Vec::new(), vec![earlier]);
    assert!(
        got.iter()
            .any(|e| e.contains("agents[0].earlier[0].image")
                && e.contains("must be pinned by digest")),
        "{got:?}"
    );
    // A next version of another agent.
    let mut other = beside.clone();
    other.next.as_mut().unwrap().workload =
        tenir_record::values::WorkloadRef::parse("growth/other").unwrap();
    let got = errors(Vec::new(), vec![other]);
    assert!(
        got.iter().any(|e| e.contains("agents[0].next.workload")
            && e.contains("is growth/other, and the next version is growth/notes's")),
        "{got:?}"
    );
}

/// An entry is made of an agent's file alone: a task's file, and a file
/// with no `serve` or no allocation, make none.
#[test]
fn an_entry_is_made_only_of_an_agent_s_file_with_a_serve_and_an_allocation() {
    use tenir_record::platform::PlacedAgent;

    let w = notes_ref();
    assert!(PlacedAgent::of(&w, &notes(|t| t.to_owned()), None).is_ok());
    let mut task = notes(|t| t.to_owned());
    task.workload_type = tenir_record::charter::WorkloadType::Task;
    assert_eq!(
        PlacedAgent::of(&w, &task, None).unwrap_err(),
        "growth/notes is not an agent"
    );
    let mut bare = notes(|t| t.to_owned());
    bare.serve = None;
    assert_eq!(
        PlacedAgent::of(&w, &bare, None).unwrap_err(),
        "growth/notes has no serve"
    );
    let mut small = notes(|t| t.to_owned());
    small.allocation = None;
    assert_eq!(
        PlacedAgent::of(&w, &small, None).unwrap_err(),
        "growth/notes has no allocation"
    );
}

/// The keeper's own resize of an agent is a new version, and the "move
/// everyone" mark holds for the version it came with alone: the resize sets
/// the memory and drops the mark, and nothing else changes. Fails when a
/// resize keeps the mark, which the gate refuses on a later version.
#[test]
fn the_keeper_s_resize_drops_move_everyone() {
    let marked = notes(|t| t.replace("  per: session\n", "  per: session\n  moveEveryone: true\n"));
    assert!(marked.serve.as_ref().unwrap().move_everyone);
    let memory = tenir_record::values::Quantity::parse("2Gi").unwrap();
    let resized = marked.resized_memory(memory.clone());
    assert_eq!(resized.allocation.as_ref().unwrap().memory, memory);
    assert!(!resized.serve.as_ref().unwrap().move_everyone);
    let mut back = resized.clone();
    back.allocation = marked.allocation.clone();
    back.serve.as_mut().unwrap().move_everyone = true;
    assert_eq!(back, marked, "nothing else changes");
}

/// A platform file that Tenir writes again, unchanged, keeps its text's
/// meaning, and says nothing of models where there is none.
#[test]
fn the_models_of_a_platform_are_written_as_they_are_read() {
    for (path, platform) in common::assert_all_load::<Platform>("platforms/valid") {
        let text = serde_saphyr::to_string(&platform).unwrap();
        assert_eq!(
            text.contains("models:"),
            !platform.models.is_empty(),
            "{}: {text}",
            path.display()
        );
        let again: Platform = tenir_record::from_yaml(&text).unwrap();
        assert_eq!(again, platform, "{}", path.display());
    }
}
