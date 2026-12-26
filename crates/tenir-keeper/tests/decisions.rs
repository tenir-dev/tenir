// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Decisions: one owner each, opened once for the same cause, with the
//! fallback that applies meanwhile, and both forms in one list.

use std::path::PathBuf;

use tenir_githost::{ChangeRef, ChangeStatus, Gate, State};
use tenir_keeper::checks::run::{RunCheck, judge};
use tenir_keeper::decisions::{Item, for_run, is_open, list, reach_gone, settled};
use tenir_keeper::diagnose::{Diagnosis, Origin};
use tenir_keeper::run::RunResult;
use tenir_record::decision::Crew;
use tenir_record::platform::{Placed, Platform};
use tenir_record::values::Timestamp;
use tenir_record::workload::WhileOpen;
use tenir_record::{Name, Snapshot};

fn lab() -> Name {
    Name::new("lab").unwrap()
}

fn record() -> Snapshot {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/lab");
    let (record, errors) = Snapshot::from_dir(&root).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

fn placed(memory: &str) -> Placed {
    tenir_record::parse::from_yaml::<Platform>(&format!(
        "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.3.0\ncomponents: []\nworkloads:\n  - workload: growth/notes\n    image: ghcr.io/acme/agents/notes:wrap-1-2@sha256:{d}\n    original: ghcr.io/acme/notes@sha256:{d}\n    command: [/agent]\n    finishWithin: 5m\n    allocation: {{ cpu: 250m, memory: {memory}, atOnce: 1 }}\n    reach: {{ hosts: [api.github.com] }}\n",
        d = "d".repeat(64)
    ))
    .unwrap()
    .workloads
    .remove(0)
}

fn check(placed: &Placed, code: i32, peak_mib: u64, refused: &[&str]) -> RunCheck {
    let result: RunResult = serde_json::from_value(serde_json::json!({
        "workload": "growth/notes", "run": "20261120t070003-7f3a", "outcome": "exited",
        "exitCode": code, "exitCodeFrom": "the log", "readyAfterSeconds": 1.0,
        "ranForSeconds": 2.0, "cpuSeconds": 0.1, "peakMemoryBytes": peak_mib << 20,
        "usageComplete": true, "refusedHosts": refused, "scenario": null, "logTail": "",
    }))
    .unwrap();
    RunCheck {
        workload: placed.workload.clone(),
        job: "notes-29420580".into(),
        findings: judge(&result, placed),
        result,
        started: None,
        task: None,
        last_good: None,
        diagnosis: None,
        before: Vec::new(),
    }
}

#[test]
fn each_decision_has_one_owner_a_cause_and_a_fallback() {
    let record = record();
    let charter = &record.charters[&lab()];
    let at = Timestamp::parse("2026-11-20T07:00:03Z").unwrap();
    let p = placed("6Gi");
    let decide = |c: &RunCheck, attempts| {
        for_run(
            c,
            &p,
            std::slice::from_ref(&p),
            WhileOpen::KeepLastVersion,
            charter,
            &lab(),
            attempts,
            at,
        )
    };

    let (stem, reach) = decide(&check(&p, 0, 100, &["example.com"]), 0).unwrap();
    assert_eq!(stem, "growth-notes-reach");
    assert_eq!(reach.owner, Crew::Ops, "the reach is ops'");
    // One cause for the reach, whichever host: a new host asks nothing new.
    assert_eq!(reach.cause, "reach/growth/notes");
    // Adding the host is ops' own change to the charter, which Tenir never
    // makes, so it is said, not offered.
    assert_eq!(
        reach.question,
        "notes calls example.com, which growth's reach does not list. Ops can add it to the reach in the charter."
    );
    assert_eq!(
        reach.fallback,
        "Runs continue, and the reach still does not name example.com."
    );
    // What the runs show, not a refusal that the run record may not hold.
    assert_eq!(
        reach.options[0].cost,
        "Its runs keep failing if they still call example.com."
    );

    let (_, memory) = decide(&check(&p, 137, 6144, &[]), 0).unwrap();
    assert_eq!(memory.owner, Crew::Team(Name::new("growth").unwrap()));
    assert_eq!(memory.cause, "allocation/growth/notes/memory");
    assert_eq!(memory.fallback, "Runs continue at 6144Mi.");
    assert!(
        memory.question.contains("needs 9216Mi per run"),
        "{}",
        memory.question
    );

    // A failing run is tried again first, and only then asked about.
    let failing = check(&p, 3, 100, &[]);
    assert!(decide(&failing, 1).is_none());
    let (_, failed) = decide(&failing, 2).unwrap();
    assert_eq!(failed.owner, Crew::Team(Name::new("growth").unwrap()));
    assert_eq!(failed.fallback, "notes keeps running as it is.");
    let (_, paused) = for_run(
        &failing,
        &p,
        std::slice::from_ref(&p),
        WhileOpen::Pause,
        charter,
        &lab(),
        2,
        at,
    )
    .unwrap();
    assert_eq!(
        paused.fallback,
        "notes runs no more until this is answered."
    );
    // Each option offered is one the keeper carries out.
    let ids = |d: &tenir_record::decision::Decision| {
        d.options
            .iter()
            .map(|o| o.id.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&reach), ["refuse", "pause"]);
    assert_eq!(ids(&memory), ["keep-limit", "pause"]);
    assert_eq!(ids(&failed), ["keep", "pause"]);
    for d in [&reach, &memory, &failed] {
        assert!(d.options.len() >= 2, "a choice has options: {d:?}");
        assert!(
            d.options.iter().all(|o| !o.cost.is_empty()),
            "with their cost"
        );
        assert_eq!(
            d.about.as_ref().map(ToString::to_string).as_deref(),
            Some("growth/notes")
        );
    }
    assert!(
        decide(&check(&p, 0, 100, &[]), 2).is_none(),
        "nothing to decide"
    );
}

#[test]
fn a_cause_is_asked_once_and_both_forms_are_one_list() {
    let mut record = record();
    // The lab record's open decision is growth's memory question.
    let cause = record.decisions.values().next().unwrap().cause.clone();
    assert!(is_open(&record, &lab(), &cause));
    assert!(!is_open(&record, &lab(), "reach/growth/notes"));
    assert!(!is_open(&record, &Name::new("prod").unwrap(), &cause));

    let waiting = ChangeStatus {
        change: ChangeRef {
            number: 16,
            branch: "tenir/place/growth/digest-1".into(),
        },
        title: "Place growth/digest on lab".into(),
        state: State::Open,
        gate: Gate::Pending,
        head: tenir_githost::Revision("abc".into()),
        base: tenir_githost::Revision::default(),
        paths: vec!["platform/lab/platform.yaml".into()],
        moved_from: Vec::new(),
        author: "tenir[bot]".into(),
        approvals: Vec::new(),
        merged_at: None,
        closed_at: None,
    };
    let items = list(&record, &lab(), std::slice::from_ref(&waiting));
    assert_eq!(items.len(), 2);
    assert!(matches!(&items[0], Item::Change { change: 16, .. }));
    assert!(
        matches!(&items[1], Item::Choice { owner, fallback, .. } if owner == "team growth" && !fallback.is_empty())
    );

    // Once answered, it is not open.
    for d in record.decisions.values_mut() {
        d.answer = Some(tenir_record::decision::Answer {
            option: Name::new("keep-limit").unwrap(),
            by: tenir_record::values::Login::parse("alice").unwrap(),
            at: Timestamp::parse("2026-11-20T09:00:00Z").unwrap(),
        });
    }
    assert!(!is_open(&record, &lab(), &cause));
    assert_eq!(list(&record, &lab(), &[]).len(), 0);
}

/// A run of notes that started at `started`, refused `refused`.
fn run_at(placed: &Placed, started: &str, code: i32, refused: &[&str]) -> RunCheck {
    let mut run = check(placed, code, 100, refused);
    run.job = format!("notes-{}", started.replace([':', '-'], "").to_lowercase());
    run.started = Some(started.into());
    run
}

#[test]
fn a_reach_decision_no_longer_stands_once_a_later_run_is_not_refused() {
    let record = record();
    let charter = &record.charters[&lab()];
    let opened = Timestamp::parse("2026-11-20T07:00:03Z").unwrap();
    let p = placed("6Gi");
    let refused = run_at(&p, "2026-11-20T06:59:00Z", 0, &["example.com"]);
    let (_, reach) = for_run(
        &refused,
        &p,
        std::slice::from_ref(&p),
        WhileOpen::KeepLastVersion,
        charter,
        &lab(),
        0,
        opened,
    )
    .unwrap();

    // Ops added the host and the team named it, or the team stopped
    // calling it: the next run is not refused.
    let later = run_at(&p, "2026-11-20T07:10:00Z", 0, &[]);
    assert_eq!(
        reach_gone(&reach, std::slice::from_ref(&later)).as_deref(),
        Some("The run notes-20261120t071000z of growth/notes was not refused a host.")
    );
    // Nor for a later run that fails for another reason: nothing refused it
    // at its reach, which is all the decision asks about.
    let failed = run_at(&p, "2026-11-20T07:10:00Z", 3, &[]);
    assert!(reach_gone(&reach, std::slice::from_ref(&failed)).is_some());

    // The run that opened it, a later one refused again, one the sandbox
    // did not resolve a host for, and no run at all leave it standing.
    let again = run_at(&p, "2026-11-20T07:10:00Z", 0, &["example.com"]);
    let mut unresolved = run_at(&p, "2026-11-20T07:10:00Z", 1, &[]);
    unresolved.diagnosis = Some(Diagnosis {
        origin: Origin::Reach {
            host: "example.com".into(),
        },
        because: "it calls example.com, which its reach does not name".into(),
        evidence: Vec::new(),
    });
    for (runs, what) in [
        (vec![refused.clone()], "the run that opened it"),
        (vec![again], "a run refused again"),
        (vec![unresolved], "a host the sandbox did not resolve"),
        (vec![], "no run judged"),
    ] {
        assert_eq!(reach_gone(&reach, &runs), None, "{what}");
    }

    // An answered decision, and one about something else, are not withdrawn.
    let mut answered = reach.clone();
    answered.answer = Some(tenir_record::decision::Answer {
        option: Name::new("refuse").unwrap(),
        by: tenir_record::values::Login::parse("avery").unwrap(),
        at: Timestamp::parse("2026-11-20T07:05:00Z").unwrap(),
    });
    assert_eq!(reach_gone(&answered, std::slice::from_ref(&later)), None);
    let (_, memory) = for_run(
        &check(&p, 137, 6144, &[]),
        &p,
        std::slice::from_ref(&p),
        WhileOpen::KeepLastVersion,
        charter,
        &lab(),
        0,
        opened,
    )
    .unwrap();
    assert_eq!(reach_gone(&memory, std::slice::from_ref(&later)), None);
}

#[test]
fn a_withdrawn_decision_is_not_open_and_settles_nothing() {
    let mut record = record();
    let (id, decision) = record.decisions.iter_mut().next().unwrap();
    let id = id.clone();
    let cause = decision.cause.clone();
    decision.withdrawn = Some(tenir_record::decision::Withdrawn {
        at: Timestamp::parse("2026-11-20T09:00:00Z").unwrap(),
        why: "The run notes-29420640 of growth/notes was not refused a host.".into(),
    });
    assert!(!is_open(&record, &lab(), &cause));
    assert_eq!(list(&record, &lab(), &[]).len(), 0, "{id} is not listed");
    // A cause that comes back asks again, whenever it was withdrawn.
    assert!(!settled(&record, &lab(), &cause, None));
    assert!(!settled(
        &record,
        &lab(),
        &cause,
        Some(Timestamp::parse("2026-11-19T00:00:00Z").unwrap())
    ));
}
