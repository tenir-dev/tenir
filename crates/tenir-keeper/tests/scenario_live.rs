// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Scenarios on a cluster with a platform: a placed workload with two
//! scenarios, one that passes with its starting file and settings, and one
//! that fails, and the changelog entry that holds the evidence.
//!
//! `TENIR_TEST_KUBECONFIG` and `TENIR_TEST_CONTEXT` name the cluster,
//! `TENIR_TEST_AX` AX's address as this machine reaches it, and
//! `TENIR_TEST_WRAPPED_IMAGE` with `TENIR_TEST_WORKLOAD_IMAGE` the placed
//! workload's wrapped image and the original it was made from. The command
//! check needs the keeper's own certificate, so it is proven in the
//! cluster, not here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tenir_ax::Ax;
use tenir_cluster::Reader;
use tenir_keeper::checks::scenario::{evidence, plans, proven, run_plan, stem};
use tenir_keeper::run::PoolLogs;
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, render};
use tenir_record::changelog::Outcome;
use tenir_record::scenario::Check;
use tenir_record::values::Timestamp;
use tenir_record::{Name, Snapshot};

const SCRIPT: &str = "import os,pathlib;p=[q for q in (pathlib.Path('CHANGES.md'),pathlib.Path('/workspace/CHANGES.md')) if q.exists()];print('goal', os.environ.get('TENIR_GOAL'));print(p[0].read_text().splitlines()[0]+' in '+os.environ.get('LANGUAGE','?') if p else 'no CHANGES.md in '+os.getcwd())";

fn record(wrapped: &str, original: &str, extra: &[(&str, &str)]) -> Snapshot {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(relative, std::fs::read(&path).unwrap());
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/built");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files.retain(|path, _| !path.starts_with("workloads/"));
    let mut platform = String::from_utf8(files["platform/lab/platform.yaml"].clone()).unwrap();
    platform.push_str(&format!(
        "workloads:\n  - workload: growth/notes\n    image: {wrapped}\n    original: {original}\n    command: [python3, -c, \"{SCRIPT}\"]\n    finishWithin: 5m\n    allocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\n    reach: {{ hosts: [api.github.com] }}\n"
    ));
    files.insert("platform/lab/platform.yaml".into(), platform.into_bytes());
    let mut add = |path: &str, text: String| {
        files.insert(path.into(), text.into_bytes());
    };
    add(
        "workloads/growth/notes/workload.yaml",
        format!(
            "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: {original}\nrun: {{ finishWithin: 5m }}\nreach: {{ hosts: [api.github.com] }}\nallocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\npass: 2 of 2\n"
        ),
    );
    add(
        "workloads/growth/notes/scenarios/writes-notes/scenario.yaml",
        "kind: Scenario\nversion: v1alpha1\ngoal: Write the release notes\nsettings: { LANGUAGE: en }\ncheck: { output: \"^## 1\\\\.2 in en$\" }\n".into(),
    );
    add(
        "workloads/growth/notes/scenarios/writes-notes/files/CHANGES.md",
        "## 1.2\n- fixes\n".into(),
    );
    add(
        "workloads/growth/notes/scenarios/exits-three/scenario.yaml",
        "kind: Scenario\nversion: v1alpha1\ngoal: Fail on purpose\nruns: 1\ncheck: { exitCode: 3 }\n".into(),
    );
    for (path, text) in extra {
        files.insert((*path).into(), text.as_bytes().to_vec());
    }
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    // The rendered tree, as the placement's change brings it.
    let lab = Name::new("lab").unwrap();
    let tree = render(&record, &lab, &Index::builtin().unwrap(), &ArgoCd).unwrap();
    let mut files = record.files.clone();
    files.extend(tree.files.iter().map(|(p, b)| (p.to_string(), b.clone())));
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

#[ignore = "live: suite/live.sh runs it against the suite's cluster"]
#[tokio::test]
async fn one_scenario_passes_and_one_fails() {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let (Some(kubeconfig), Some(context), Some(ax), Some(wrapped), Some(original)) = (
        var("TENIR_TEST_KUBECONFIG"),
        var("TENIR_TEST_CONTEXT"),
        var("TENIR_TEST_AX"),
        var("TENIR_TEST_WRAPPED_IMAGE"),
        var("TENIR_TEST_WORKLOAD_IMAGE"),
    ) else {
        panic!(
            "TENIR_TEST_KUBECONFIG, _CONTEXT, _AX, _WRAPPED_IMAGE or _WORKLOAD_IMAGE is not set: suite/live.sh sets it"
        );
    };
    let lab = Name::new("lab").unwrap();
    let record = record(&wrapped, &original, &[]);
    let client = Ax::connect(&ax).await.unwrap();
    let synced = tenir_keeper::ax_sync::sync(&client, &record, &lab).await;
    assert!(synced.failed.is_empty(), "{synced:?}");

    let reader = Reader::from_kubeconfig(Path::new(&kubeconfig), Some(&context))
        .await
        .unwrap();
    let logs = PoolLogs {
        client: reader.read_only_client(),
        namespace: "tenir-workers".into(),
        pool: "tenir-workers".into(),
    };
    let exit = Index::builtin()
        .unwrap()
        .get("ax")
        .and_then(|pack| pack.exit_record.clone())
        .unwrap();
    let placed = record.platforms[&lab].workloads[0].clone();
    let plans = plans(&record, &lab, &placed).unwrap();
    assert_eq!(plans.len(), 2);
    let opened = Timestamp::now();
    let mut outcomes = Vec::new();
    for plan in &plans {
        let outcome = run_plan(&client, &logs, &exit, None, jiff::Timestamp::now, plan).await;
        for run in &outcome.runs {
            eprintln!(
                "{} {}: {} ({:?}, {}s to ready)\n{}",
                plan.scenario,
                run.result.run,
                run.evidence,
                run.result.outcome,
                run.result.ready_after_seconds.unwrap_or_default(),
                run.result.log_tail
            );
        }
        outcomes.push(outcome);
    }
    let entry = evidence(&placed, &record.charters[&lab], &outcomes, opened);
    eprintln!("{}", serde_saphyr::to_string(&entry).unwrap());

    let (fails, passes) = (&outcomes[0], &outcomes[1]);
    assert_eq!(fails.scenario.as_str(), "exits-three");
    assert_eq!(
        (fails.runs.len(), fails.passed(), fails.kept()),
        (1, 0, false)
    );
    assert_eq!(passes.scenario.as_str(), "writes-notes");
    assert_eq!(
        (passes.runs.len(), passes.passed(), passes.kept()),
        (2, 2, true),
        "{passes:#?}"
    );
    assert_eq!(entry.outcome, Some(Outcome::Failed));
    assert_eq!(entry.steps.len(), 2);
    assert!(
        tenir_ax::AxApi::list_workspaces(&client, "growth")
            .await
            .unwrap()
            .iter()
            .all(|w| !w.ends_with("-files")),
        "the scenario's workspace is gone"
    );
}

#[test]
fn each_scenario_runs_as_the_placed_task_with_its_own_goal_settings_and_files() {
    let wrapped = format!(
        "localhost:5001/tenir/python:wrap-1-2@sha256:{}",
        "d".repeat(64)
    );
    let original = format!("docker.io/library/python@sha256:{}", "c".repeat(64));
    let record = record(
        &wrapped,
        &original,
        &[(
            "workloads/growth/notes/scenarios/leaves-notes/scenario.yaml",
            "kind: Scenario\nversion: v1alpha1\ngoal: Leave the notes behind\ncheck: { command: [test, -s, NOTES.md] }\n",
        )],
    );
    let lab = Name::new("lab").unwrap();
    let placed = record.platforms[&lab].workloads[0].clone();
    let plans = plans(&record, &lab, &placed).unwrap();
    let names: Vec<&str> = plans.iter().map(|p| p.scenario.as_str()).collect();
    assert_eq!(names, ["exits-three", "leaves-notes", "writes-notes"]);
    for plan in &plans {
        assert_eq!(plan.template.image, wrapped);
        assert_eq!(plan.template.command[..2], ["python3", "-c"]);
        assert_eq!(plan.template.atespace, "growth");
        assert_eq!(plan.template.gateway.as_deref(), Some("notes"));
        assert!(
            plan.template.name.starts_with("notes-s"),
            "{}",
            plan.template.name
        );
        assert_eq!(plan.deadline.as_secs(), 300);
    }
    let [fails, command, notes] = &plans[..] else {
        unreachable!()
    };
    // `pass: 2 of 2`: a scenario's own single run must pass, and the rest
    // run twice.
    assert_eq!((fails.runs, fails.required), (1, 1));
    assert_eq!((command.runs, command.required), (2, 2));
    assert_eq!(fails.template.goal.as_deref(), Some("Fail on purpose"));
    assert!(!fails.template.debug && fails.workspace.is_none());
    assert!(command.template.debug, "a command check needs the router");
    assert!(matches!(command.check, Check::Command(_)));
    assert_eq!(
        notes.template.env.get("LANGUAGE").map(String::as_str),
        Some("en")
    );
    let workspace = notes.workspace.as_ref().expect("its starting files");
    assert_eq!(
        workspace.files,
        [("CHANGES.md".to_owned(), "## 1.2\n- fixes\n".to_owned())]
    );
    assert_eq!(
        notes.template.workspace.as_deref(),
        Some(workspace.name.as_str())
    );
    assert_ne!(fails.template.name, notes.template.name);

    // The proof is one entry for each wrapped image.
    assert!(!proven(&record, &lab, &placed));
    let entry = evidence(&placed, &record.charters[&lab], &[], Timestamp::now());
    let mut files = record.files.clone();
    files.insert(
        format!("changelog/lab/{}.yaml", stem(&placed)),
        serde_saphyr::to_string(&entry).unwrap().into_bytes(),
    );
    let (with_proof, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(proven(&with_proof, &lab, &placed));
    let mut other = placed.clone();
    other.image = tenir_record::values::ImageRef::parse(&format!(
        "localhost:5001/tenir/python:wrap-1-3@sha256:{}",
        "e".repeat(64)
    ))
    .unwrap();
    assert!(!proven(&with_proof, &lab, &other));
}
