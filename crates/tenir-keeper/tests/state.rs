// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A workload's state, from the record on the main branch, the open pull
//! requests that bring a workload's file, and the proofs in the changelog.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tenir_keeper::state::{
    OpenWorkload, Placement, WorkloadState, component_views, name_placements, workload_views,
};
use tenir_record::values::{ImageRef, WorkloadRef};
use tenir_record::{Name, Snapshot};

const ORIGINAL: &str = "docker.io/library/python@sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

fn wrapped(n: char) -> String {
    format!(
        "ghcr.io/acme/agents/python:wrap-1-2@sha256:{}",
        n.to_string().repeat(64)
    )
}

fn workload(scenarios: bool) -> String {
    format!(
        "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: {ORIGINAL}\nrun: {{ schedule: \"0 7 * * 1-5\", finishWithin: 5m }}\nreach: {{ hosts: [api.github.com] }}\nallocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\n{}",
        if scenarios { "pass: 4 of 5\n" } else { "" }
    )
}

fn proof(workload: &str, outcome: &str) -> String {
    format!(
        "kind: ChangelogEntry\nversion: v1alpha1\nsummary: Prove {workload} with its scenarios\nreason: {workload} runs on the platform\nclass: workload-same-version\nundo: none\nrule: {{ field: authority.workload-same-version, authority: alone }}\nworkloads: [{workload}]\nopenedAt: 2026-11-20T07:00:03Z\nsteps:\n  - id: weekly\n    summary: \"weekly: 5 of 5 runs passed, 4 needed\"\n    startedAt: 2026-11-20T07:00:03Z\n    finishedAt: 2026-11-20T07:04:00Z\n    result: {}\noutcome: {outcome}\n",
        if outcome == "done" {
            "passed"
        } else {
            "failed"
        }
    )
}

fn record() -> Snapshot {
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
    platform.push_str("workloads:\n");
    for (name, digest) in [
        ("decided", 'a'),
        ("failing", 'b'),
        ("fresh", 'c'),
        ("kept", 'd'),
        ("leaving", 'e'),
    ] {
        platform.push_str(&format!(
            "  - workload: growth/{name}\n    image: {}\n    original: {ORIGINAL}\n    command: [python3]\n    schedule: \"0 7 * * 1-5\"\n    finishWithin: 5m\n    allocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\n    reach: {{ hosts: [api.github.com] }}\n",
            wrapped(digest)
        ));
    }
    files.insert("platform/lab/platform.yaml".into(), platform.into_bytes());
    let mut add = |path: String, text: String| {
        files.insert(path, text.into_bytes());
    };
    for name in ["decided", "failing", "fresh", "kept", "placing"] {
        add(
            format!("workloads/growth/{name}/workload.yaml"),
            workload(true),
        );
        add(
            format!("workloads/growth/{name}/scenarios/weekly/scenario.yaml"),
            "kind: Scenario\nversion: v1alpha1\ngoal: Write the notes\ncheck: { exitCode: 0 }\n"
                .into(),
        );
    }
    add(
        "workloads/growth/drafty/workload.yaml".into(),
        workload(false),
    );
    let digest = |n: char| n.to_string().repeat(12);
    add(
        format!("changelog/lab/prove-growth-kept-{}.yaml", digest('d')),
        proof("growth/kept", "done"),
    );
    add(
        format!("changelog/lab/prove-growth-decided-{}.yaml", digest('a')),
        proof("growth/decided", "done"),
    );
    add(
        format!("changelog/lab/prove-growth-failing-{}.yaml", digest('b')),
        proof("growth/failing", "failed"),
    );
    // An earlier image's proof does not prove the placed one.
    add(
        format!("changelog/lab/prove-growth-fresh-{}.yaml", digest('9')),
        proof("growth/fresh", "done"),
    );
    add(
        "changelog/lab/prove-growth-old-ffffffffffff.yaml".into(),
        proof("growth/old", "done"),
    );
    add(
        "decisions/20261120t070003-decided.yaml".into(),
        "kind: Decision\nversion: v1alpha1\ncluster: lab\nowner: { team: growth }\ncause: run/growth/decided/memory\nabout: growth/decided\nquestion: decided ends close to its memory limit. Raise it?\noptions:\n  - { id: raise, summary: Raise it to 512Mi., cost: 256Mi more of growth's share. }\n  - { id: keep, summary: Keep it., cost: Runs may end out of memory. }\nfallback: Runs continue at 256Mi.\nopenedAt: 2026-11-20T07:00:03Z\n".into(),
    );
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

#[test]
fn each_state_from_the_record_the_open_changes_and_the_proofs() {
    let record = record();
    let lab = Name::new("lab").unwrap();
    let w = |name: &str| WorkloadRef::parse(&format!("growth/{name}")).unwrap();
    let open = [
        OpenWorkload {
            workload: w("new"),
            change: 7,
            drafted: false,
            waits: None,
            said: None,
            card: Vec::new(),
            agent: false,
            kind: None,
        },
        OpenWorkload {
            workload: w("drafted"),
            change: 8,
            drafted: true,
            waits: None,
            said: None,
            card: vec![tenir_keeper::state::CardLine {
                label: "Runs on".into(),
                value: "AX task · Agent Substrate · gVisor".into(),
            }],
            agent: false,
            kind: None,
        },
        // A new version of a kept workload, still open.
        OpenWorkload {
            workload: w("kept"),
            change: 9,
            drafted: true,
            waits: None,
            said: None,
            card: Vec::new(),
            agent: false,
            kind: None,
        },
    ];
    let views = workload_views(&record, &lab, &open, &[]);
    let drafted = views
        .iter()
        .find(|v| v.workload == "growth/drafted")
        .unwrap();
    assert_eq!(
        drafted.card[0].label, "Runs on",
        "the card Tenir posted on its pull request"
    );
    let table: Vec<(&str, WorkloadState, &str)> = views
        .iter()
        .map(|v| (v.workload.as_str(), v.state, v.because.as_str()))
        .collect();
    let expected = [
        (
            "growth/decided",
            WorkloadState::Unmet,
            "a decision is open: decided ends close to its memory limit. Raise it?",
        ),
        (
            "growth/drafted",
            WorkloadState::Proposed,
            "Tenir drafted it in #8; nobody has accepted it",
        ),
        (
            "growth/drafty",
            WorkloadState::Draft,
            "accepted without scenarios: it runs on best effort and expires unless its owner adds scenarios",
        ),
        (
            "growth/failing",
            WorkloadState::Unmet,
            "its scenarios failed at bbbbbbbbbbbb: weekly: 5 of 5 runs passed, 4 needed",
        ),
        (
            "growth/fresh",
            WorkloadState::Unmet,
            "its scenarios have not run at cccccccccccc yet",
        ),
        (
            "growth/kept",
            WorkloadState::Kept,
            "its scenarios passed at dddddddddddd: weekly: 5 of 5 runs passed, 4 needed",
        ),
        (
            "growth/leaving",
            WorkloadState::Retired,
            "its file is gone from the record: Tenir is taking it off lab",
        ),
        (
            "growth/new",
            WorkloadState::Proposed,
            "Tenir is drafting it in #7",
        ),
        (
            "growth/old",
            WorkloadState::Retired,
            "its file is gone from the record",
        ),
        (
            "growth/placing",
            WorkloadState::Unmet,
            "accepted: Tenir is placing it on lab",
        ),
    ];
    assert_eq!(table, expected);

    let kept = views.iter().find(|v| v.workload == "growth/kept").unwrap();
    assert_eq!(kept.change, Some(9), "the open new version shows");
    let card: Vec<(&str, &str)> = kept
        .card
        .iter()
        .map(|l| (l.label.as_str(), l.value.as_str()))
        .collect();
    assert_eq!(
        card,
        [
            ("image", ORIGINAL),
            ("wrapped", wrapped('d').as_str()),
            ("command", "python3"),
            ("runs", "on 0 7 * * 1-5, within 5m"),
            ("hosts", "api.github.com"),
            ("allocation", "250m CPU, 256Mi memory, 1 at once"),
            ("pass", "4 of 5"),
            ("scenarios", "weekly"),
            ("ask first", "image, model, tools, hosts, repositories"),
            ("while open", "keep-last-version"),
        ]
    );
    let decided = views
        .iter()
        .find(|v| v.workload == "growth/decided")
        .unwrap();
    assert_eq!(decided.decisions.len(), 1);
    assert_eq!(decided.decisions[0].owner, "team growth");

    // Another cluster's charter knows none of these teams.
    assert!(workload_views(&record, &Name::new("prod").unwrap(), &open, &[]).is_empty());

    // A kept workload whose last run broke its promise is unmet, and says how.
    let run: tenir_keeper::run::RunResult = serde_json::from_value(serde_json::json!({
        "workload": "growth/kept", "run": "20261120t070003-7f3a", "outcome": "exited",
        "exitCode": 3, "exitCodeFrom": "the log", "readyAfterSeconds": 1.0,
        "ranForSeconds": 2.0, "cpuSeconds": 0.1, "peakMemoryBytes": 1,
        "usageComplete": true, "refusedHosts": [], "scenario": null, "logTail": "",
    }))
    .unwrap();
    let placed = record.platforms[&lab]
        .workloads
        .iter()
        .find(|p| p.workload == w("kept"))
        .unwrap()
        .clone();
    let check = tenir_keeper::checks::run::RunCheck {
        workload: w("kept"),
        job: "kept-29420580".into(),
        findings: tenir_keeper::checks::run::judge(&run, &placed),
        result: run,
        started: None,
        task: None,
        last_good: None,
        diagnosis: None,
        before: Vec::new(),
    };
    let after_run = workload_views(&record, &lab, &open, &[check]);
    let kept = after_run
        .iter()
        .find(|v| v.workload == "growth/kept")
        .unwrap();
    assert_eq!(kept.state, WorkloadState::Unmet);
    assert_eq!(
        kept.because,
        "its last run, kept-29420580: it exited with 3"
    );

    let components = component_views(&record, &lab);
    assert!(!components.is_empty());
    assert!(components.iter().all(|c| !c.reason.is_empty()));
}

/// While Tenir places an accepted workload, or the new version of one, its
/// state names the pull request that places it once there is one: the open
/// one, or the one a person closed without a merge, which Tenir waits on them
/// to reopen. A workload placed as accepted, and a draft, stay as they are.
#[test]
fn a_workload_tenir_places_names_its_placement() {
    let mut record = record();
    let lab = Name::new("lab").unwrap();
    let w = |name: &str| WorkloadRef::parse(&format!("growth/{name}")).unwrap();
    // fresh is accepted at a new image, and placed at the one before.
    record
        .workloads
        .get_mut(&w("fresh"))
        .unwrap()
        .workload
        .image = Some(
        ImageRef::parse(&format!(
            "docker.io/library/python@sha256:{}",
            "d".repeat(64)
        ))
        .unwrap(),
    );
    let why = |placements: &[Placement]| -> Vec<(String, String)> {
        let mut views = workload_views(&record, &lab, &[], &[]);
        name_placements(&mut views, &record, &lab, placements);
        views
            .into_iter()
            .filter(|v| {
                [
                    "growth/drafty",
                    "growth/fresh",
                    "growth/kept",
                    "growth/placing",
                ]
                .contains(&v.workload.as_str())
            })
            .map(|v| (v.workload, v.because))
            .collect()
    };
    let placements = |closed: bool| -> Vec<Placement> {
        [("drafty", 11), ("fresh", 12), ("kept", 13), ("placing", 14)]
            .into_iter()
            .map(|(name, change)| Placement {
                workload: w(name),
                change,
                closed,
            })
            .collect()
    };
    let draft = "accepted without scenarios: it runs on best effort and expires unless its owner adds scenarios";
    let kept = "its scenarios passed at dddddddddddd: weekly: 5 of 5 runs passed, 4 needed";
    let expect = |fresh: &str, placing: &str| -> Vec<(String, String)> {
        [
            ("growth/drafty", draft),
            ("growth/fresh", fresh),
            ("growth/kept", kept),
            ("growth/placing", placing),
        ]
        .into_iter()
        .map(|(w, why)| (w.to_owned(), why.to_owned()))
        .collect()
    };

    // Before Tenir opens the pull request, while its image is wrapped.
    assert_eq!(
        why(&[]),
        expect(
            "accepted as changed: Tenir is placing the new version on lab",
            "accepted: Tenir is placing it on lab",
        )
    );
    // Open, while it waits for its gate or an approval.
    assert_eq!(
        why(&placements(false)),
        expect(
            "accepted as changed: Tenir is placing the new version on lab in #12",
            "accepted: Tenir is placing it on lab in #14",
        )
    );
    // Closed by a person without a merge.
    assert_eq!(
        why(&placements(true)),
        expect(
            "accepted as changed: #12, its new version's placement on lab, was closed without a merge; to let Tenir go on, reopen it",
            "accepted: #14, its placement on lab, was closed without a merge; to let Tenir go on, reopen it",
        )
    );
}

#[test]
fn the_engine_s_wording_follows_the_card() {
    let words = tenir_keeper::draft::words(&tenir_engine::jobs::Draft {
        promise: "echo prints its goal and exits within a second.".into(),
        questions: vec!["Should it run on a schedule?".into()],
    });
    assert_eq!(
        words,
        "\n**In Tenir's words:** echo prints its goal and exits within a second.\n\nStill open:\n- Should it run on a schedule?\n"
    );
}

/// An agent is not a task: what is said of it names no run and no finish
/// time, and a declared one says what its draft waits for.
#[test]
fn an_agent_is_not_described_as_a_task() {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/agents");
    let (record, errors) = Snapshot::from_dir(&root).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let lab = Name::new("lab").unwrap();
    let open = [OpenWorkload {
        workload: WorkloadRef::parse("growth/helper").unwrap(),
        change: 10,
        drafted: false,
        waits: None,
        said: None,
        card: Vec::new(),
        agent: true,
        kind: None,
    }];
    let views = workload_views(&record, &lab, &open, &[]);
    let view = |name: &str| {
        views
            .iter()
            .find(|v| v.workload == name)
            .unwrap_or_else(|| panic!("{name}: {views:#?}"))
    };
    // Accepted, with a scenario: it waits to be placed.
    let accepted = view("growth/release-helper");
    assert_eq!(accepted.state, WorkloadState::Unmet);
    assert!(
        accepted.because.contains("waiting to be placed"),
        "{}",
        accepted.because
    );
    assert!(
        !accepted.because.contains("is placing"),
        "{}",
        accepted.because
    );
    let card: BTreeMap<&str, &str> = accepted
        .card
        .iter()
        .map(|l| (l.label.as_str(), l.value.as_str()))
        .collect();
    assert_eq!(
        card["serves"],
        "an agent, one copy per session: resumes within 5s, answers within 2m"
    );
    assert_eq!(
        card["callers"],
        "claims/nightly-triage, claims/escalations, pod:helpdesk/web"
    );
    assert_eq!(card["keeps"], "/data");
    assert_eq!(
        card["allocation"],
        "500m CPU, 1Gi memory per session, 10 running at once"
    );
    assert!(!card.contains_key("runs"), "{card:?}");
    // Declared in an open pull request: its status says what it waits for.
    let declared = view("growth/helper");
    assert_eq!(declared.state, WorkloadState::Proposed);
    assert_eq!(
        declared.because,
        "Tenir is drafting the agent in #10: it inspects the image, and copies it into the charter's registry when the charter names one"
    );
    let open = [OpenWorkload {
        drafted: true,
        ..open[0].clone()
    }];
    let views = workload_views(&record, &lab, &open, &[]);
    let drafted = views
        .iter()
        .find(|v| v.workload == "growth/helper")
        .unwrap();
    assert_eq!(
        drafted.because,
        "Tenir drafted the agent in #10, from its image, with no trial run: it waits for its team to accept the draft, and Tenir places it once accepted"
    );
    // A task of the same record is as it was.
    let task = view("growth/release-notes");
    assert!(
        task.card.iter().any(|l| l.label == "runs"),
        "{:?}",
        task.card
    );
}

/// A tick that ends early, as while a proof runs, reads only the pull
/// requests: what a workload's words say of the gate's run follows them.
#[tokio::test]
async fn a_workload_s_words_follow_its_pull_request_s_gate() {
    use tenir_keeper::state::{ChangeLine, Shared, Views, WorkloadState, WorkloadView};
    let line = |run: Option<&str>| {
        vec![ChangeLine {
            number: 197,
            title: "Prove growth/notes".into(),
            author: "tenir[bot]".into(),
            gate: "pending".into(),
            gate_run: run.map(str::to_owned),
        }]
    };
    let views = Views {
        matters: Vec::new(),
        slack: None,
        console: None,
        workloads: vec![WorkloadView {
            workload: "growth/notes".into(),
            kind: None,
            state: WorkloadState::Unmet,
            because: "its proof waits in #197, and the gate's run never started".into(),
            card: Vec::new(),
            change: None,
            decisions: Vec::new(),
        }],
        components: Vec::new(),
        moves: Vec::new(),
        decisions: Vec::new(),
        blocked: Vec::new(),
        changes: line(Some("the gate's run never started")),
        changelog: Vec::new(),
    };
    let shared = Shared::new("lab");
    shared.record_views(views).await;
    for (run, because) in [
        (None, "its proof waits in #197 for the gate"),
        (
            Some("the gate's run was cancelled"),
            "its proof waits in #197, and the gate's run was cancelled",
        ),
    ] {
        shared.record_changes(line(run)).await;
        assert_eq!(shared.0.read().await.workloads[0].because, because);
    }
}
