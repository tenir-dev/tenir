// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What only models need, in the tree `serving/`: what Argo CD's project for
//! it admits, and when its application comes and goes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};
use tenir_packs::Index;
use tenir_packs::model::PackTree;
use tenir_packs::render::{ArgoCd, Generated, render, render_with, step_objects};
use tenir_record::class::UndoKind;
use tenir_record::{Name, Snapshot};

const FOUR: [&str; 4] = ["cert-manager", "kserve", "model-door", "prometheus"];
const PROJECTS: &str = "platform/lab/system/argo-cd/projects.yaml";
const APPLICATIONS: &str = "platform/lab/system/argo-cd/applications.yaml";

const MODEL: &str = r#"models:
  - team: support
    name: assistant
    servedName: assistant
    volumeSize: 192Gi
    callers: ["pod:helpdesk/portal"]
    classes:
      - { name: chat, slo: { ttft: 1s, tpot: 50ms, goodput: 99% } }
    versions:
      - id: 5e4673b0
        source: hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5
        gpu: { type: nvidia-h100-80gb, count: 1 }
        maxModelLen: 131072
        router: blind
        replicas: 1
        weight: 100
        phase: serving
"#;

fn packs() -> Index {
    Index::builtin().expect("the packs load")
}

/// A record's files: a platform that Argo CD applies and Tenir keeps, with
/// `components`, each a pack and its change under way, and `models`.
fn files(components: &[(&str, &str)], models: &str) -> BTreeMap<String, Vec<u8>> {
    let packs = packs();
    let mut text = format!(
        "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: {}\ncomponents:\n",
        env!("CARGO_PKG_VERSION")
    );
    let own = "    parameters: { recordRepository: \"https://github.com/acme/record.git\" }\n";
    let mut component = |name: &str, more: &str| {
        let version = packs.get(name).expect("a pack").pin.version();
        text.push_str(&format!(
            "  - name: {name}\n    pack: {name}\n    version: {version}\n    reason: Needed.\n{more}"
        ));
    };
    component("argo-cd", own);
    component("tenir", own);
    for (name, change) in components {
        let change = if change.is_empty() {
            String::new()
        } else {
            format!("    change: {change}\n")
        };
        component(name, &change);
    }
    text.push_str(models);
    let mut files = BTreeMap::from([("platform/lab/platform.yaml".to_owned(), text.into_bytes())]);
    if !models.is_empty() {
        // It says what the model's GPUs are.
        let charter = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/packs/models/charter/lab.yaml");
        files.insert("charter/lab.yaml".into(), std::fs::read(charter).unwrap());
    }
    files
}

fn rendered(files: BTreeMap<String, Vec<u8>>) -> Generated {
    let entries = files.keys().filter(|p| p.starts_with("changelog/")).count();
    let (record, errors) = Snapshot::from_files(files);
    let lab = Name::new("lab").unwrap();
    assert!(record.platforms.contains_key(&lab), "{errors:#?}");
    assert_eq!(record.changelog.len(), entries, "{errors:#?}");
    render(&record, &lab, &packs(), &ArgoCd).unwrap_or_else(|e| panic!("{e:#?}"))
}

/// The platform with `components`, no change under way.
fn with(components: &[&str], models: &str) -> Generated {
    let components: Vec<(&str, &str)> = components.iter().map(|c| (*c, "")).collect();
    rendered(files(&components, models))
}

/// The change that removes `component`, at its one step.
fn removal(component: &str) -> String {
    let steps = packs().get(component).unwrap().steps.remove.clone();
    assert_eq!(steps.len(), 1, "{component}");
    format!(
        "{{ phase: remove, step: {}, entry: remove-{component}-v1 }}",
        steps[0].id
    )
}

/// A changelog entry `id` of the day `day`, which ended as `outcome` says,
/// or is open.
fn entry(id: &str, day: u8, outcome: &str) -> (String, Vec<u8>) {
    let result = match outcome {
        "done" => "passed",
        "undone" => "failed",
        other => other,
    };
    let (result, outcome) = if outcome.is_empty() {
        (String::new(), String::new())
    } else {
        (
            format!("    finishedAt: 2026-12-{day:02}T08:00:00Z\n    result: {result}\n"),
            format!("outcome: {outcome}\n"),
        )
    };
    (
        format!("changelog/lab/{id}.yaml"),
        format!(
            "kind: ChangelogEntry\nversion: v1alpha1\nsummary: A change\nreason: Models need it.\n\
             class: platform-install\nundo: revert\n\
             rule: {{ field: authority.platform-install, authority: ask }}\n\
             openedAt: 2026-12-{day:02}T07:00:00Z\nsteps:\n\
             \x20 - id: a-step\n    summary: A step\n    startedAt: 2026-12-{day:02}T07:00:00Z\n{result}{outcome}"
        )
        .into_bytes(),
    )
}

fn read(bytes: &[u8]) -> Vec<Value> {
    serde_saphyr::from_multiple(std::str::from_utf8(bytes).unwrap()).unwrap()
}

/// Every object under `folder`.
fn under(tree: &Generated, folder: &str) -> Vec<Value> {
    tree.files
        .iter()
        .filter(|(path, _)| {
            let path = path.to_string();
            path.starts_with(folder) && path.ends_with(".yaml")
        })
        .flat_map(|(_, bytes)| read(bytes))
        .collect()
}

fn find(tree: &Generated, file: &str, kind: &str, name: &str) -> Option<Value> {
    under(tree, file)
        .into_iter()
        .find(|o| o["kind"] == kind && o["metadata"]["name"] == name)
}

/// The applications of `argocd` that the platform has, and those that the
/// keeper may pin.
fn applications(tree: &Generated) -> (Vec<String>, Vec<String>) {
    let made = under(tree, APPLICATIONS)
        .iter()
        .filter(|o| o["kind"] == "Application")
        .map(|o| o["metadata"]["name"].as_str().unwrap().to_owned())
        .collect();
    let role = find(tree, APPLICATIONS, "Role", "tenir-keeper-pin").expect("the Role");
    let pinned = role["rules"][0]["resourceNames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap().to_owned())
        .collect();
    (made, pinned)
}

/// Whether the platform has `tenir-serving`: its application, its project and
/// the keeper's right to pin it, which come and go together.
fn applied(tree: &Generated) -> bool {
    let (made, pinned) = applications(tree);
    let there = made.iter().any(|a| a == "tenir-serving");
    assert_eq!(made, pinned, "the keeper pins every application");
    assert_eq!(
        find(tree, PROJECTS, "AppProject", "tenir-serving").is_some(),
        there
    );
    there
}

/// The four packs that a platform without models leaves out are those of
/// `serving/`, and nothing of theirs is in `system/`.
#[test]
fn what_models_run_on_is_in_a_tree_of_its_own() {
    let index = packs();
    let serving: Vec<&str> = index
        .packs()
        .filter(|p| p.tree == PackTree::Serving)
        .map(|p| p.name.as_str())
        .collect();
    let mut only = tenir_packs::needs::only_for_models(&index);
    only.sort_unstable();
    assert_eq!(serving, only);
    assert_eq!(serving, FOUR);

    let tree = with(&FOUR, MODEL);
    let trees: BTreeSet<String> = tree
        .files
        .keys()
        .filter_map(|path| {
            let path = path.to_string();
            let (tree, rest) = path.strip_prefix("platform/lab/")?.split_once('/')?;
            let component = rest.split('/').next()?;
            (FOUR.contains(&component)).then(|| format!("{tree}/{component}"))
        })
        .collect();
    assert_eq!(
        trees.into_iter().collect::<Vec<_>>(),
        FOUR.map(|c| format!("serving/{c}"))
    );
}

/// Kinds that no file holds any more and that the project still admits, each
/// with the release that dropped it: Argo CD deletes an object only where the
/// project admits its kind, so a kind goes one release after its last file.
const ON_THEIR_WAY_OUT: [(&str, &str, &str); 0] = [];

/// The project admits each kind that the rendered files hold, in each of
/// their namespaces, and no other but those on their way out.
#[test]
fn its_project_admits_what_the_four_bring_and_nothing_else() {
    let tree = with(&FOUR, MODEL);
    let mut wide = BTreeSet::new();
    let mut within = BTreeSet::new();
    let mut spaces = BTreeSet::new();
    for object in under(&tree, "platform/lab/serving/") {
        let version = object["apiVersion"].as_str().unwrap();
        let group = version.split_once('/').map_or("", |(group, _)| group);
        let kind = (
            group.to_owned(),
            object["kind"].as_str().unwrap().to_owned(),
        );
        match object["metadata"]["namespace"].as_str() {
            Some(space) => {
                spaces.insert(space.to_owned());
                within.insert(kind);
            }
            None => {
                wide.insert(kind);
            }
        }
    }
    let project = find(&tree, PROJECTS, "AppProject", "tenir-serving").expect("the project");
    let admits = |list: &str| -> BTreeSet<(String, String)> {
        let list = project["spec"][list].as_array().unwrap();
        let kinds: BTreeSet<_> = list
            .iter()
            .map(|k| {
                (
                    k["group"].as_str().unwrap().to_owned(),
                    k["kind"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(kinds.len(), list.len(), "no kind twice");
        for (group, kind, release) in ON_THEIR_WAY_OUT {
            let kind = (group.to_owned(), kind.to_owned());
            assert!(
                !wide.contains(&kind) && !within.contains(&kind),
                "{kind:?} went with {release}, and a file holds it"
            );
        }
        kinds
            .into_iter()
            .filter(|(group, kind)| {
                !ON_THEIR_WAY_OUT
                    .iter()
                    .any(|(g, k, _)| g == group && k == kind)
            })
            .collect()
    };
    assert_eq!(admits("clusterResourceWhitelist"), wide);
    assert_eq!(admits("namespaceResourceWhitelist"), within);
    let destinations: BTreeSet<String> = project["spec"]["destinations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            assert_eq!(d["server"], "https://kubernetes.default.svc");
            d["namespace"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(destinations, spaces);
    assert_eq!(
        project["spec"]["sourceRepos"],
        json!(["https://github.com/acme/record.git"])
    );
}

/// The application applies `serving/` alone, and no other application does.
#[test]
fn its_application_applies_its_tree_and_no_other_does() {
    let tree = with(&FOUR, MODEL);
    let application =
        find(&tree, APPLICATIONS, "Application", "tenir-serving").expect("the application");
    assert_eq!(
        application["spec"],
        json!({
            "project": "tenir-serving",
            "source": {
                "repoURL": "https://github.com/acme/record.git",
                "targetRevision": "main",
                "path": "platform/lab",
                "directory": { "recurse": true, "include": "serving/**" },
            },
            "destination": { "server": "https://kubernetes.default.svc", "namespace": "tenir-models" },
            "syncPolicy": {
                "automated": { "prune": true, "selfHeal": true, "allowEmpty": true },
                "syncOptions": ["ApplyOutOfSyncOnly=true"],
            },
        })
    );
    // Its deletion leaves what it applied, as the uninstall says.
    assert_eq!(application["metadata"].get("finalizers"), None);
    let sources: Vec<(String, String)> = under(&tree, APPLICATIONS)
        .iter()
        .filter(|o| o["kind"] == "Application")
        .map(|o| {
            let source = &o["spec"]["source"];
            (
                source["path"].as_str().unwrap().to_owned(),
                source["directory"]["include"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            )
        })
        .collect();
    let same = |path: &str, include: &str| (path.to_owned(), include.to_owned());
    assert_eq!(
        sources,
        [
            same("platform/lab/system", ""),
            // No task and no agent is placed, so there is no apps/.
            same("platform/lab", "apps/**"),
            same("platform/lab", "serving/**"),
            same("platform/lab", "models/**"),
        ]
    );
}

/// A task's files are in `apps/`, so with one the tasks' application reads
/// that folder, as on a platform without models.
#[test]
fn the_tasks_application_reads_its_folder_once_a_task_is_placed() {
    let task = format!(
        "workloads:\n  - workload: support/triage\n    image: ghcr.io/acme/triage@sha256:{0}\n    original: ghcr.io/acme/triage@sha256:{0}\n    command: [/agent]\n    finishWithin: 10m\n    allocation: {{ cpu: \"1\", memory: 2Gi, atOnce: 1 }}\n",
        "4".repeat(64)
    );
    let source = |more: &str| {
        let tree = with(&FOUR, more);
        let apps = find(&tree, APPLICATIONS, "Application", "tenir-apps").expect("it");
        apps["spec"]["source"].clone()
    };
    assert_eq!(source("")["directory"]["include"], "apps/**");
    let source = source(&task);
    assert_eq!(source["path"], "platform/lab/apps");
    assert_eq!(source["directory"], json!({ "recurse": true }));
}

/// Argo CD neither compares nor syncs an application that its project does not
/// admit. So in every shape of the platform, each application's project is
/// there, and admits its record and its own destination.
#[test]
fn every_application_is_admitted_by_its_project() {
    let mut shapes: Vec<(String, Generated)> = vec![
        ("none of the four".into(), with(&[], "")),
        ("all of the four".into(), with(&FOUR, "")),
        ("all of the four and a model".into(), with(&FOUR, MODEL)),
    ];
    for component in FOUR {
        shapes.push((format!("{component} alone"), with(&[component], "")));
        let change = removal(component);
        shapes.push((
            format!("{component} leaving"),
            rendered(files(&[(component, &change)], "")),
        ));
    }
    let mut undone = files(&[], "");
    undone.extend([entry("install-kserve-v0-21-0", 1, "undone")]);
    shapes.push(("an install undone".into(), rendered(undone)));
    // The records that the other tests have.
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    let mut without_a_tree: Vec<String> = Vec::new();
    for folder in ["records/trees", "packs"] {
        for found in std::fs::read_dir(fixtures.join(folder)).unwrap() {
            let root = found.unwrap().path();
            let (record, _) = Snapshot::from_dir(&root).unwrap();
            for cluster in record.platforms.keys() {
                let shape = format!("{cluster} of {}", root.display());
                match render(&record, cluster, &packs(), &ArgoCd) {
                    Ok(tree) => shapes.push((shape, tree)),
                    Err(_) => {
                        let name = root.file_name().unwrap().to_string_lossy();
                        without_a_tree.push(format!("{folder}/{name}"));
                    }
                }
            }
        }
    }
    // It holds mistakes on purpose.
    assert_eq!(without_a_tree, ["records/trees/unrenderable"]);
    let mut looked_at: BTreeMap<String, usize> = BTreeMap::new();
    for (shape, tree) in &shapes {
        let objects = under(tree, "platform/");
        let of = |kind: &str| -> Vec<&Value> {
            objects
                .iter()
                .filter(|o| {
                    o["kind"] == kind
                        && o["apiVersion"]
                            .as_str()
                            .is_some_and(|v| v.starts_with("argoproj.io/"))
                })
                .collect()
        };
        let projects = of("AppProject");
        for application in of("Application") {
            let name = application["metadata"]["name"].as_str().unwrap();
            let spec = &application["spec"];
            let project = projects
                .iter()
                .find(|p| {
                    p["metadata"]["name"] == spec["project"]
                        && p["metadata"]["namespace"] == application["metadata"]["namespace"]
                })
                .unwrap_or_else(|| panic!("{shape}: {name} has no project"));
            assert!(
                project["spec"]["sourceRepos"]
                    .as_array()
                    .unwrap()
                    .contains(&spec["source"]["repoURL"]),
                "{shape}: {name}'s record"
            );
            let to = &spec["destination"];
            let space = to["namespace"].as_str().unwrap();
            let admitted = project["spec"]["destinations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| {
                    let glob = d["namespace"].as_str().unwrap();
                    d["server"] == to["server"]
                        && glob
                            .strip_suffix('*')
                            .map_or(glob == space, |start| space.starts_with(start))
                });
            assert!(admitted, "{shape}: {name} goes to {space}");
            *looked_at.entry(name.to_owned()).or_default() += 1;
        }
    }
    let names: Vec<&str> = looked_at.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "tenir-apps",
            "tenir-models",
            "tenir-serving",
            "tenir-system"
        ]
    );
    // Those of the lists above, and some of the fixtures.
    assert!(looked_at["tenir-system"] > 12, "{looked_at:?}");
}

/// While a platform is built, a wave that fails stops the sync, for this
/// application as for the platform's: a retry would apply what comes after a
/// Job that failed. After it, both have Argo CD's own retries.
#[test]
fn a_failed_wave_is_not_retried_while_the_platform_is_built() {
    let retry = |tree: &Generated, name: &str| {
        find(tree, APPLICATIONS, "Application", name).unwrap()["spec"]["syncPolicy"]
            .get("retry")
            .cloned()
    };
    let built = with(&FOUR, "");
    let mut building = files(&FOUR.map(|c| (c, "")), "");
    let platform = building.get_mut("platform/lab/platform.yaml").unwrap();
    let text = String::from_utf8(platform.clone()).unwrap();
    *platform = text
        .replacen(
            "\ncomponents:",
            "\nbuild: { entry: build-lab, from: 3f9c2e1d4b5a69788796a5b4c3d2e1f0a9b8c7d6 }\ncomponents:",
            1,
        )
        .into_bytes();
    let building = rendered(building);
    for name in ["tenir-system", "tenir-serving"] {
        assert_eq!(retry(&built, name), None, "{name}");
        assert_eq!(
            retry(&building, name),
            Some(json!({ "limit": 0 })),
            "{name}"
        );
    }
}

/// It comes with the first component's first step: the component's files are
/// in that commit too.
#[test]
fn it_comes_with_the_first_of_the_four() {
    assert!(!applied(&with(&[], "")));
    for component in FOUR {
        let first = packs().get(component).unwrap().steps.install[0].id.clone();
        let change = format!("{{ phase: install, step: {first}, entry: install-{component}-v1 }}");
        assert!(
            applied(&rendered(files(&[(component, &change)], ""))),
            "{component}"
        );
        assert!(applied(&with(&[component], "")), "{component}");
    }
}

/// What the last of the four brought is deleted before its application is:
/// the removal's step takes the files, and the application is still there to
/// delete the objects. The keeper ends the step once it has.
#[test]
fn a_removal_s_step_takes_the_files_and_leaves_the_application() {
    for component in FOUR {
        let change = removal(component);
        let tree = rendered(files(&[(component, &change)], ""));
        assert!(applied(&tree), "{component}");
        assert_eq!(
            under(&tree, "platform/lab/serving/"),
            Vec::<Value>::new(),
            "{component}"
        );
        let (_, notes) = tree
            .files
            .iter()
            .find(|(path, _)| path.to_string() == "platform/lab/REBUILD.md")
            .expect("the notes");
        let notes = String::from_utf8_lossy(notes);
        assert!(!notes.contains(component), "{component}: {notes}");
    }
    // What Tenir's other files hold for one of the four goes in the same
    // commit: the models' application with KServe, the door's routes with the
    // door. The models' application stays while the door is there, whose
    // routes it applies, so the door goes before KServe.
    let removing = |component: &str, others: &[&'static str]| {
        let change = removal(component);
        let mut components: Vec<(&str, &str)> = others.iter().map(|c| (*c, "")).collect();
        components.push((component, &change));
        rendered(files(&components, ""))
    };
    assert!(
        applications(&with(&FOUR, ""))
            .0
            .contains(&"tenir-models".to_owned())
    );
    assert!(
        !applications(&removing("kserve", &["cert-manager"]))
            .0
            .contains(&"tenir-models".to_owned())
    );
    assert!(
        applications(&removing("model-door", &["cert-manager"]))
            .0
            .contains(&"tenir-models".to_owned())
    );
    assert_ne!(
        under(&with(&FOUR, ""), "platform/lab/models/door/"),
        [] as [Value; 0]
    );
    assert_eq!(
        under(
            &removing("model-door", &["cert-manager", "kserve"]),
            "platform/lab/models/door/"
        ),
        [] as [Value; 0]
    );
}

/// A local patch of an object that a removal has taken is no error: the
/// record cannot be changed by the removal's own step otherwise.
#[test]
fn a_local_patch_does_not_hold_a_removal() {
    let patched = |change: &str| {
        let mut files = files(&[("prometheus", change)], "");
        files.insert(
            "platform/lab/patches/prometheus.yaml".into(),
            b"target: prometheus/StatefulSet/prometheus\nreason: Two at once.\npatch:\n  - { op: add, path: /metadata/labels/acme, value: ours }\n"
                .to_vec(),
        );
        rendered(files)
    };
    let labelled = |tree: &Generated| {
        under(tree, "platform/lab/serving/prometheus/")
            .iter()
            .any(|o| o["metadata"]["labels"]["acme"] == "ours")
    };
    assert!(labelled(&patched("")));
    assert!(!labelled(&patched(&removal("prometheus"))));
}

/// Once a removal of the last one has ended, the platform's files are those
/// of one that never had any.
#[test]
fn it_goes_once_the_last_removal_has_ended() {
    let never = with(&[], "");
    let after = |entries: &[(&str, u8, &str)]| {
        let mut files = files(&[], "");
        files.extend(entries.iter().map(|(id, day, how)| entry(id, *day, how)));
        rendered(files)
    };
    let gone = after(&[
        ("install-cert-manager-v1-21-4", 1, "done"),
        ("remove-cert-manager-v1-21-4", 2, "done"),
    ]);
    assert_eq!(gone.files, never.files);
    // A change of another component says nothing about it.
    for other in ["remove-ax-28c4", "install-kserver-v1"] {
        assert_eq!(after(&[(other, 3, "undone")]).files, never.files, "{other}");
    }

    // An install that was undone takes its component and its files out in one
    // commit, so what it had applied is deleted only by an application that
    // stays, also after an earlier removal, in whatever order the names come.
    for entries in [
        &[("install-cert-manager-v1-21-4", 1, "undone")][..],
        &[
            ("remove-cert-manager-v1-21-4", 2, "done"),
            ("install-cert-manager-v1-21-4-2", 3, "undone"),
        ],
    ] {
        let tree = after(entries);
        assert!(applied(&tree), "{entries:?}");
        assert_eq!(
            under(&tree, "platform/lab/serving/"),
            Vec::<Value>::new(),
            "{entries:?}"
        );
    }
    // What happened on another cluster of the same record says nothing here.
    let mut elsewhere = files(&[], "");
    let (path, bytes) = entry("install-cert-manager-v1-21-4", 1, "undone");
    elsewhere.insert(path.replace("changelog/lab/", "changelog/other/"), bytes);
    assert_eq!(rendered(elsewhere).files, never.files);
    // The next removal that ends takes it.
    assert!(!applied(&after(&[
        ("install-kserve-v0-21-0", 3, "undone"),
        ("remove-cert-manager-v1-21-4", 4, "done"),
    ])));
    // An install that ops declined brought nothing.
    assert!(!applied(&after(&[(
        "install-cert-manager-v1-21-4",
        1,
        "declined"
    )])));
}

/// While a release moves another component first, one of the four that waits
/// for its turn keeps the files that the record holds.
#[test]
fn one_that_waits_for_its_turn_keeps_its_files() {
    let before = with(&["prometheus"], "");
    let mut record = files(&[("prometheus", "")], "");
    record.extend(
        before
            .files
            .iter()
            .map(|(path, bytes)| (path.to_string(), bytes.clone())),
    );
    let (record, errors) = Snapshot::from_files(record);
    assert!(errors.is_empty(), "{errors:#?}");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/prometheus/pack.yaml");
    let pin = packs().get("prometheus").unwrap().pin.version().to_owned();
    let next = std::fs::read_to_string(root).unwrap().replacen(
        &format!("release: {pin}"),
        "release: v99.0.0",
        1,
    );
    let next = Index::builtin_with([("prometheus/pack.yaml".to_owned(), next)]).unwrap();
    assert_ne!(next.get("prometheus").unwrap().pin.version(), pin);
    let lab = Name::new("lab").unwrap();
    let after =
        render_with(&record, &record, &lab, &next, &ArgoCd).unwrap_or_else(|e| panic!("{e:#?}"));
    let its = |tree: &Generated| under(tree, "platform/lab/serving/prometheus/");
    assert_ne!(its(&before), Vec::<Value>::new());
    assert_eq!(its(&after), its(&before));
}

/// A release that pins another version comes while one of the four is in the
/// middle of its change: its files stay as the record holds them for as long
/// as that change stays as it is, and this release takes no step of it.
#[test]
fn one_under_change_to_a_version_of_another_release_keeps_its_files() {
    let step = |name: &str| {
        format!("{{ phase: install, step: {name}, entry: install-cert-manager-v1-21-4 }}")
    };
    let held = |change: &str| {
        let mut record = files(&[("cert-manager", change)], "");
        let tree = rendered(record.clone());
        record.extend(
            tree.files
                .iter()
                .map(|(path, bytes)| (path.to_string(), bytes.clone())),
        );
        let (record, errors) = Snapshot::from_files(record);
        assert!(errors.is_empty(), "{errors:#?}");
        (record, tree)
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/cert-manager/pack.yaml");
    let text =
        std::fs::read_to_string(root)
            .unwrap()
            .replacen("release: v1.21.4", "release: v99.0.0", 1);
    let next = Index::builtin_with([("cert-manager/pack.yaml".to_owned(), text)]).unwrap();
    let lab = Name::new("lab").unwrap();
    let (first, before) = held(&step("cert-manager"));
    let after =
        render_with(&first, &first, &lab, &next, &ArgoCd).unwrap_or_else(|e| panic!("{e:#?}"));
    let its = |tree: &Generated| under(tree, "platform/lab/serving/cert-manager/");
    assert_ne!(its(&before), Vec::<Value>::new());
    assert_eq!(its(&after), its(&before));
    // Its next step is one that this release cannot render.
    let (second, _) = held(&step("webhook"));
    assert!(render_with(&second, &first, &lab, &next, &ArgoCd).is_err());
}

/// A step that runs again leaves its Jobs out of the component's own tree, so
/// that Argo CD deletes them, and leaves out nothing else.
#[test]
fn a_step_that_runs_again_leaves_out_its_jobs() {
    let with_rerun = |rerun: bool| {
        let change = format!(
            "{{ phase: install, step: webhook, entry: install-cert-manager-v1, rerun: {rerun} }}"
        );
        let tree = rendered(files(&[("cert-manager", &change)], ""));
        under(&tree, "platform/lab/serving/cert-manager/")
    };
    let (jobs, others): (Vec<Value>, Vec<Value>) = with_rerun(false)
        .into_iter()
        .partition(|o| o["kind"] == "Job");
    assert_ne!(jobs, [] as [Value; 0]);
    assert_eq!(with_rerun(true), others);
}

/// What a step looks for on the cluster is read from the component's tree.
#[test]
fn a_step_s_objects_are_found_in_its_tree() {
    let tree = with(&["prometheus"], "");
    let packs = packs();
    let step = &packs.get("prometheus").unwrap().steps.install[0];
    let lab = Name::new("lab").unwrap();
    let objects = step_objects(&tree, &lab, &Name::new("prometheus").unwrap(), step);
    assert!(objects.iter().any(|o| o.kind == "StatefulSet"));
}

/// A failed step of theirs is undone alone, and never by putting the whole
/// platform back to the commit that the change began from: the rest of the
/// platform goes on beside them, and what it did since would go back too.
#[test]
fn an_upgrade_of_what_models_run_on_never_goes_back_whole() {
    for pack in packs().packs().filter(|p| p.tree == PackTree::Serving) {
        assert!(!pack.steps.upgrade.is_empty(), "{}", pack.name);
        for step in &pack.steps.upgrade {
            assert_ne!(step.undo, UndoKind::Revert, "{}: {}", pack.name, step.id);
        }
    }
}
