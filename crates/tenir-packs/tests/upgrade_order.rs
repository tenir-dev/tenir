// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! During an upgrade of Agent Substrate, nothing that moves the API server or
//! the database is rendered or changed before the backup step's Job has
//! completed. The install's Job deploys the whole platform, so it moves last.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, check, check_change, check_change_reverting, render};
use tenir_record::{ChangeClass, Name, Snapshot, UndoKind};

type Files = BTreeMap<String, Vec<u8>>;

/// The release that the platform is at, and the one this release pins.
const AT: &str = "v1.0.0";
const NEXT: &str = "v1.0.1";
const PLATFORM: &str = "platform/lab/platform.yaml";
const DIR: &str = "platform/lab/system/agent-substrate/";
const INSTALL: &str = "platform/lab/system/agent-substrate/install.yaml";
const POLICY: &str = "platform/lab/system/agent-substrate/access-policy.yaml";
/// The last step, which alone moves the install's Job.
const LAST: &str = "installer";

/// The record of a platform that this release built.
fn built() -> Files {
    fn walk(root: &Path, dir: &Path, out: &mut Files) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let relative = path.strip_prefix(root).unwrap();
                let relative = relative.to_string_lossy().replace('\\', "/");
                out.insert(relative, std::fs::read(&path).unwrap());
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/built");
    let mut files = Files::new();
    walk(&root, &root, &mut files);
    files
}

/// A pack as this release has it.
fn pack(name: &str) -> String {
    read(&format!("packs/{name}/pack.yaml"))
}

fn read(path: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::read_to_string(root.join(path)).unwrap()
}

/// The packs at `AT`: Agent Substrate's and its workers', with the images of
/// that release.
fn previous() -> Index {
    let pack = |name: &str| {
        (
            format!("{name}/pack.yaml"),
            read(&format!("suite/packs/previous/{name}/pack.yaml")),
        )
    };
    Index::builtin_with([pack("agent-substrate"), pack("worker-pool")]).unwrap()
}

/// The packs of a release that pins Agent Substrate and its workers at `to`:
/// this release's, which pins them at `NEXT`, or a later one's, with images
/// of its own.
fn release(to: &str) -> Index {
    if to == NEXT {
        return Index::builtin().unwrap();
    }
    let moved = |name: &str, image: &str| {
        let text = pack(name);
        let (before, after) = text.split_once(&format!("{image}:{NEXT}@sha256:")).unwrap();
        let text = format!("{before}{image}:{to}@sha256:11111111{}", &after[8..]);
        (
            format!("{name}/pack.yaml"),
            text.replace(&format!("  release: {NEXT}"), &format!("  release: {to}")),
        )
    };
    Index::builtin_with([
        moved("agent-substrate", "substrate-installer"),
        moved("worker-pool", "ateworker-gvisor"),
    ])
    .unwrap()
}

/// The record of a platform at `AT`, as the release before this one built it.
fn began() -> Files {
    let files = [("agent-substrate", NEXT), ("tenir-workers", NEXT)]
        .into_iter()
        .fold(built(), |files, (component, from)| {
            version(files, component, from, AT)
        });
    merged(files, &previous())
}

/// `files` with `component` at `to`.
fn version(files: Files, component: &str, from: &str, to: &str) -> Files {
    entry(files, component, |e| {
        e.replace(
            &format!("    version: {from}\n"),
            &format!("    version: {to}\n"),
        )
    })
}

/// `files` with `edit` made to one component's entry in the platform file.
fn entry(mut files: Files, component: &str, edit: impl Fn(&str) -> String) -> Files {
    let text = String::from_utf8(files[PLATFORM].clone()).unwrap();
    let start = text.find(&format!("  - name: {component}\n")).unwrap();
    let end = text[start + 4..]
        .find("\n  - name: ")
        .map_or(text.len(), |n| start + 4 + n + 1);
    let edited = format!(
        "{}{}{}",
        &text[..start],
        edit(&text[start..end]),
        &text[end..]
    );
    files.insert(PLATFORM.into(), edited.into_bytes());
    files
}

/// The steps before the one that moves the workers.
const BEFORE_THE_WORKERS: &[&str] = &["certificates", "node-agent", "pause"];

/// `files` with Agent Substrate at `step` of its upgrade to `to`, and its
/// workers at `to` from the step that moves them.
fn at_step(files: &Files, to: &str, step: &str) -> Files {
    let files = entry(files.clone(), "agent-substrate", |e| {
        e.replace(
            &format!("    version: {AT}\n"),
            &format!("    version: {AT}\n    change: {{ phase: upgrade, target: {to}, step: {step}, entry: 20261201t090000-upgrade-agent-substrate, from: 0123456789abcdef0123456789abcdef01234567 }}\n"),
        )
    });
    if BEFORE_THE_WORKERS.contains(&step) {
        return files;
    }
    version(files, "tenir-workers", AT, to)
}

/// `files` with Agent Substrate's upgrade to `to` done.
fn done(files: &Files, to: &str) -> Files {
    let files = version(files.clone(), "agent-substrate", AT, to);
    version(files, "tenir-workers", AT, to)
}

fn snapshot(files: Files) -> Snapshot {
    let (snapshot, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    snapshot
}

/// `files` with the tree they render to, as a change of Tenir's merges it.
fn merged(files: Files, packs: &Index) -> Files {
    let record = snapshot(files.clone());
    let tree = render(&record, &Name::new("lab").unwrap(), packs, &ArgoCd)
        .unwrap_or_else(|e| panic!("{e:#?}"));
    let mut next: Files = files
        .into_iter()
        .filter(|(p, _)| !p.starts_with("platform/lab/") || p == PLATFORM)
        .collect();
    next.extend(tree.files.into_iter().map(|(p, b)| (p.to_string(), b)));
    next
}

/// The platform's record, then the record after each step of its upgrade to
/// `to`, each rendered on the one before it.
fn upgrade(to: &str) -> (Files, Vec<(String, Files)>) {
    let packs = release(to);
    let began = began();
    let steps = packs.get("agent-substrate").unwrap().upgrade_steps(AT);
    let mut last = began.clone();
    let mut out = Vec::new();
    for step in steps {
        let mut head = last.clone();
        head.insert(PLATFORM.into(), began[PLATFORM].clone());
        last = merged(at_step(&head, to, step.id.as_str()), &packs);
        out.push((step.id.to_string(), last.clone()));
    }
    (began, out)
}

/// Every object of Agent Substrate's files, by kind and name.
fn objects(files: &Files) -> BTreeMap<String, Value> {
    files
        .iter()
        .filter(|(path, _)| path.starts_with(DIR))
        .flat_map(|(_, bytes)| {
            serde_saphyr::from_multiple::<Value>(&String::from_utf8_lossy(bytes)).unwrap()
        })
        .filter(|o| !o.is_null())
        .map(|o| {
            let text = |v: &Value| v.as_str().unwrap().to_owned();
            let id = format!("{}/{}", text(&o["kind"]), text(&o["metadata"]["name"]));
            (id, o)
        })
        .collect()
}

/// The objects that differ between two records: those Argo CD applies, runs
/// when they are Jobs, or prunes.
fn changed(before: &Files, after: &Files) -> BTreeSet<String> {
    let (before, after) = (objects(before), objects(after));
    before
        .keys()
        .chain(after.keys())
        .filter(|id| before.get(*id) != after.get(*id))
        .cloned()
        .collect()
}

/// What a Job runs: its container's command and arguments.
fn runs(files: &Files, job: &str) -> String {
    let job = objects(files)[job].clone();
    let container = &job["spec"]["template"]["spec"]["containers"][0];
    ["command", "args"]
        .iter()
        .flat_map(|key| container[*key].as_array().into_iter().flatten())
        .map(|a| a.as_str().unwrap())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The moves that the tests make: within a minor release, and to a new one.
const MOVES: &[&str] = &[NEXT, "v1.1.0"];

/// Every object that a step changes, from the first to the backup's. The
/// certificates and the node agent are the first parts of upstream's runbook,
/// and neither touches the API server or the database; the settings are read
/// by the upgrade's own Jobs alone; the backup only reads the database.
fn may_change(step: &str) -> &'static [&'static str] {
    match step {
        "certificates" => &[
            "ConfigMap/agent-substrate-upgrade-settings",
            "Job/agent-substrate-upgrade-certificates",
        ],
        "node-agent" => &["Job/agent-substrate-upgrade-node-agent"],
        "backup" => &[
            "Job/agent-substrate-upgrade-backup",
            "PersistentVolumeClaim/agent-substrate-backup",
            "Role/agent-substrate-backup",
            "RoleBinding/agent-substrate-backup",
            "ServiceAccount/agent-substrate-backup",
        ],
        _ => &[],
    }
}

/// The rule. The keeper opens a step only once the one before has passed its
/// checks, and the backup step's check is that its Job has completed. So what
/// no step up to the backup changes, nothing changes before that.
#[test]
fn nothing_moves_the_api_server_or_the_database_before_the_backup_has_completed() {
    for to in MOVES {
        let (began, steps) = upgrade(to);
        let mut before = began;
        let mut wrong = Vec::new();
        for (step, after) in &steps {
            if step == "api-server" {
                break;
            }
            for id in changed(&before, after) {
                if may_change(step).contains(&id.as_str()) {
                    continue;
                }
                let runs = if id.starts_with("Job/") && objects(after).contains_key(&id) {
                    format!(", which runs `{}`", runs(after, &id))
                } else {
                    String::new()
                };
                wrong.push(format!("{step} changes {id}{runs}"));
            }
            before = after.clone();
        }
        assert!(
            wrong.is_empty(),
            "the move to {to}, before the API server's step: {wrong:#?}"
        );
        let names: Vec<&str> = steps.iter().map(|(s, _)| s.as_str()).collect();
        let at = |step| {
            names
                .iter()
                .position(|s| *s == step)
                .unwrap_or_else(|| panic!("the move to {to} has no {step} step: {names:?}"))
        };
        assert!(at("backup") < at("api-server"), "{names:?}");
        assert_eq!(names.last(), Some(&LAST));
    }
}

/// The two Jobs are the whole platform's: one deploys every part, and the
/// other writes to the API server. Between the steps that move a part each,
/// they stay.
#[test]
fn the_install_s_jobs_move_at_the_last_step_alone() {
    for to in MOVES {
        let (began, steps) = upgrade(to);
        let (last, earlier) = steps.split_last().unwrap();
        for (step, files) in earlier {
            for path in [INSTALL, POLICY] {
                assert_eq!(files[path], began[path], "{step}: {path}");
            }
        }
        let before = &earlier.last().unwrap().1;
        assert_eq!(
            changed(before, &last.1),
            BTreeSet::from([
                "ConfigMap/agent-substrate-settings".to_owned(),
                "Job/agent-substrate-access-policy".to_owned(),
                "Job/agent-substrate-install".to_owned(),
            ]),
            "the move to {to}"
        );
        assert!(runs(&last.1, "Job/agent-substrate-install").contains("deploy ate-system"));
    }
}

/// The upgrade's Jobs read the settings of the release they move to, from the
/// first step on, and none reads the install's.
#[test]
fn the_upgrade_s_jobs_read_the_new_release_s_settings() {
    let (_, steps) = upgrade("v1.1.0");
    for (step, files) in &steps {
        let objects = objects(files);
        let settings =
            objects["ConfigMap/agent-substrate-upgrade-settings"]["data"]["substrate-install.yaml"]
                .as_str()
                .unwrap();
        assert!(settings.contains("\n  tag: v1.1.0\n"), "{step}: {settings}");
        for (id, job) in &objects {
            if !id.starts_with("Job/agent-substrate-upgrade-")
                || id == "Job/agent-substrate-upgrade-backup"
            {
                continue;
            }
            assert_eq!(
                job["spec"]["template"]["spec"]["volumes"][0]["configMap"]["name"],
                "agent-substrate-upgrade-settings",
                "{step}: {id}"
            );
        }
    }
}

/// Two templates hold the settings, so that the upgrade's can move first. The
/// one is the other's, but for the name.
#[test]
fn the_upgrade_s_settings_are_the_install_s() {
    let packs = Index::builtin().unwrap();
    let text = |name: &str| packs.file("agent-substrate", name).unwrap().to_owned();
    let install = text("templates/install.yaml");
    let (settings, _) = install.split_once("---\napiVersion: batch/v1\n").unwrap();
    assert_eq!(
        text("templates/upgrade-settings.yaml"),
        settings.replace(
            "  name: agent-substrate-settings\n",
            "  name: agent-substrate-upgrade-settings\n"
        )
    );
}

/// A platform with no upgrade under way keeps its bytes: a changed Job would
/// run again.
#[test]
fn a_platform_with_no_upgrade_under_way_renders_as_it_did() {
    let built = built();
    let rendered = merged(built.clone(), &Index::builtin().unwrap());
    for (path, bytes) in built.iter().filter(|(p, _)| p.starts_with(DIR)) {
        assert_eq!(rendered.get(path), Some(bytes), "{path}");
    }
    let ours = |files: &Files| -> BTreeSet<String> {
        let mut paths: Vec<_> = files.keys().filter(|p| p.starts_with(DIR)).collect();
        paths.sort();
        paths.into_iter().cloned().collect()
    };
    assert_eq!(ours(&rendered), ours(&built));
    // A new install at another version has the same files, and its own Job.
    let next = merged(done(&began(), "v1.1.0"), &release("v1.1.0"));
    assert_eq!(ours(&next), ours(&built));
    let settings =
        objects(&next)["ConfigMap/agent-substrate-settings"]["data"]["substrate-install.yaml"]
            .to_string();
    assert!(settings.contains("tag: v1.1.0"), "{settings}");
}

/// The record at the end of an upgrade is the one that a new install at that
/// version renders, so it alone rebuilds the platform there; the end runs no
/// Job.
#[test]
fn the_record_at_the_end_installs_at_the_new_version() {
    for to in MOVES {
        let packs = release(to);
        let (began, steps) = upgrade(to);
        let last = &steps.last().unwrap().1;
        let mut head = last.clone();
        head.insert(PLATFORM.into(), began[PLATFORM].clone());
        let end = merged(done(&head, to), &packs);
        let new = merged(done(&began, to), &packs);
        assert_eq!(end, new, "the move to {to}");
        for path in [INSTALL, POLICY] {
            assert_eq!(end[path], last[path], "the end changes nothing of {path}");
        }
        let gone = changed(last, &end);
        assert!(
            gone.iter().all(|id| !objects(&end).contains_key(id)),
            "the end only takes away what the upgrade brought: {gone:#?}"
        );
        assert!(!end.keys().any(|p| p.contains("/agent-substrate/upgrade-")));
        let notes = String::from_utf8(end["platform/lab/REBUILD.md"].clone()).unwrap();
        for line in [
            format!("-f {INSTALL}\n"),
            "--for=condition=Complete --timeout=30m job/agent-substrate-install\n".to_owned(),
        ] {
            assert!(notes.contains(&line), "{line}: {notes}");
        }
    }
}

/// An upgrade undone before its last step, after the backup too, finds the
/// install's Job and settings as they were: nothing of them is put back, so
/// the Job does not run.
#[test]
fn an_undo_before_the_last_step_leaves_the_install_s_jobs_alone() {
    for to in MOVES {
        let (began, steps) = upgrade(to);
        let (_, earlier) = steps.split_last().unwrap();
        for (step, files) in earlier {
            let back = changed(files, &began);
            assert!(
                back.iter().all(|id| {
                    id.starts_with("Job/agent-substrate-upgrade-")
                        || id == "ConfigMap/agent-substrate-upgrade-settings"
                        || id.ends_with("/agent-substrate-backup")
                }),
                "undoing {step} takes away what the upgrade brought, and no more: {back:#?}"
            );
            // The gate takes the whole tree as it was where the move began.
            let from = snapshot(began.clone());
            let mismatches = check_change_reverting(
                &snapshot(files.clone()),
                &from,
                &release(to),
                &ArgoCd,
                &|_| Some(from.clone()),
            );
            assert!(mismatches.is_empty(), "{step}: {mismatches:#?}");
        }
    }
}

/// A step may not write a file of a later one: the gate holds every step
/// before the last to the install's files as the base has them.
#[test]
fn the_gate_refuses_the_install_s_job_at_an_earlier_step() {
    let to = "v1.1.0";
    let packs = release(to);
    let (began, steps) = upgrade(to);
    let (last, earlier) = steps.split_last().unwrap();
    let mut before = began;
    for (step, files) in earlier {
        let base = snapshot(before.clone());
        let fine = check_change(&base, &snapshot(files.clone()), &packs, &ArgoCd);
        assert!(fine.is_empty(), "{step}: {fine:#?}");
        for path in [INSTALL, POLICY] {
            let mut early = files.clone();
            early.insert(path.into(), last.1[path].clone());
            let refused = check_change(&base, &snapshot(early), &packs, &ArgoCd);
            assert!(
                refused.iter().any(|m| m.path == path),
                "{step} with {path}: {refused:#?}"
            );
        }
        before = files.clone();
    }
    let whole = check_change(
        &snapshot(before),
        &snapshot(last.1.clone()),
        &packs,
        &ArgoCd,
    );
    assert!(whole.is_empty(), "{whole:#?}");
    let all = check(&snapshot(last.1.clone()), &packs, &ArgoCd);
    assert!(all.is_empty(), "{all:#?}");
}

/// The entry's parameters with the snapshots' bucket named.
fn with_bucket(files: Files) -> Files {
    entry(files, "agent-substrate", |e| {
        e.replace(
            "    parameters:\n",
            "    parameters:\n      snapshotEndpoint: https://s3.example.com\n      snapshotBucket: acme-snapshots\n      snapshotRegion: eu-west-1\n",
        )
    })
}

/// A parameter that is not a version change runs the install again at once,
/// as before. During an upgrade it reaches the install's Job at the last step.
#[test]
fn a_changed_parameter_runs_the_install_again() {
    let packs = Index::builtin().unwrap();
    let built = built();
    let now = merged(with_bucket(built.clone()), &packs);
    assert_eq!(
        changed(&built, &now),
        BTreeSet::from([
            "ConfigMap/agent-substrate-settings".to_owned(),
            "Job/agent-substrate-install".to_owned(),
        ])
    );
    let pack = packs.get("agent-substrate").unwrap();
    for (name, undo) in [
        ("snapshotBucket", UndoKind::Restore),
        ("imageCredentialProviderConfig", UndoKind::Revert),
    ] {
        let parameter = pack.parameters.iter().find(|p| p.name == name).unwrap();
        let change = parameter.change.unwrap();
        assert_eq!(
            (change.class, change.undo),
            (ChangeClass::PlatformUpgrade, undo)
        );
    }

    let packs = release("v1.1.0");
    let (began, steps) = upgrade("v1.1.0");
    let under_way = &steps[1].1;
    let meanwhile = merged(with_bucket(under_way.clone()), &packs);
    assert_eq!(meanwhile[INSTALL], began[INSTALL]);
    assert_eq!(
        changed(under_way, &meanwhile),
        BTreeSet::from(["ConfigMap/agent-substrate-upgrade-settings".to_owned()])
    );
    let mut head = meanwhile;
    head.insert(PLATFORM.into(), began[PLATFORM].clone());
    let last = merged(with_bucket(at_step(&head, "v1.1.0", LAST)), &packs);
    let settings =
        objects(&last)["ConfigMap/agent-substrate-settings"]["data"]["snapshot-store.yaml"].clone();
    assert!(
        settings.to_string().contains("s3.example.com"),
        "{settings}"
    );
}

/// An upgrade drops `tryAgain`: the Job as it was installed keeps its tries
/// until the last step, which runs it once, on what has moved already.
#[test]
fn the_install_s_tries_stay_until_the_last_step() {
    let tries = |e: &str| {
        e.replace(
            "    parameters:\n",
            "    parameters:\n      tryAgain: true\n",
        )
    };
    let planned = began();
    let began = merged(
        entry(planned.clone(), "agent-substrate", tries),
        &previous(),
    );
    let job = |files: &Files| objects(files)["Job/agent-substrate-install"]["spec"].clone();
    assert_eq!(job(&began)["backoffLimit"], 2);
    let packs = release(NEXT);
    let mut last = began.clone();
    for step in packs.get("agent-substrate").unwrap().upgrade_steps(AT) {
        let mut head = last.clone();
        // The planner's entry, without the value.
        head.insert(PLATFORM.into(), planned[PLATFORM].clone());
        last = merged(at_step(&head, NEXT, step.id.as_str()), &packs);
        if step.id.as_str() == LAST {
            assert_eq!(job(&last)["backoffLimit"], 0);
        } else {
            assert_eq!(last[INSTALL], began[INSTALL], "{}", step.id);
        }
    }
}

/// The files that no upgrade step names, and why each may move at the first
/// step, before anything has ended or been checked.
const AT_THE_FIRST_STEP: &[(&str, &str, &str)] = &[
    (
        "agent-substrate",
        "installer-access.yaml",
        "the account that every step's Job runs as, so it comes first",
    ),
    (
        "agent-substrate",
        "keeper-access.yaml",
        "what the keeper may read, which moves no part of Agent Substrate",
    ),
    (
        "argo-cd",
        "projects.yaml",
        "the pack has one step, which moves everything",
    ),
    (
        "argo-cd",
        "applications.yaml",
        "the pack has one step, which moves everything",
    ),
    ("ax", "namespace.yaml", "a namespace, which runs nothing"),
    (
        "door",
        "namespace.yaml",
        "a namespace, which runs nothing, and the pack has one step",
    ),
    (
        "worker-pool",
        "namespace.yaml",
        "a namespace, which runs nothing, and the pack has one step",
    ),
    (
        "worker-pool",
        "trial-access.yaml",
        "what the keeper may do there, and the pack has one step",
    ),
];

/// Every file of every pack is named by an upgrade step, or is on the list: a
/// file that no step names moves at the first one, so a new one is added there
/// only after that question.
#[test]
fn every_file_moves_at_a_step_that_names_it_or_is_on_the_list() {
    let packs = Index::builtin().unwrap();
    let unnamed: BTreeSet<(&str, &str)> = packs
        .packs()
        .flat_map(|pack| {
            let installed = pack.steps.install.iter().flat_map(|s| s.renders.iter());
            installed
                .filter(|f| !pack.steps.upgrade.iter().any(|s| s.renders.contains(f)))
                .map(|f| (pack.name.as_str(), f.as_str()))
        })
        .collect();
    let listed: BTreeSet<(&str, &str)> = AT_THE_FIRST_STEP
        .iter()
        .map(|(pack, file, _)| (*pack, *file))
        .collect();
    assert_eq!(unnamed, listed);
}
