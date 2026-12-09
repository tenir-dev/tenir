// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Where a failure started, from failures the suite recorded: the chat
//! agent that could not resolve the stand-in, the gateway that could not
//! reach it, the run that outlived its time after a refused host, and the
//! cases around them.

use tenir_keeper::checks::run::{RunCheck, judge};
use tenir_keeper::diagnose::{Clues, Origin, diagnose};
use tenir_keeper::run::RunResult;
use tenir_record::changelog::{CheckRecord, CheckResult};
use tenir_record::platform::{Placed, Platform};
use tenir_record::values::Timestamp;
use tenir_record::{ChangelogEntry, Id};

fn placed(name: &str, hosts: &str) -> Placed {
    tenir_record::parse::from_yaml::<Platform>(&format!(
        "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.3.0\ncomponents: []\nworkloads:\n  - workload: growth/{name}\n    image: localhost:5001/tenir/{name}:wrap-1-2@sha256:{d}\n    original: localhost:5001/tenir/samples/{name}@sha256:{d}\n    command: [/usr/local/bin/agent]\n    finishWithin: 1m\n    allocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\n    reach: {{ {hosts} }}\n",
        d = "d".repeat(64)
    ))
    .unwrap()
    .workloads
    .remove(0)
}

fn run(
    placed: &Placed,
    outcome: &str,
    code: Option<i32>,
    refused: &[&str],
    tail: &str,
) -> RunCheck {
    let result: RunResult = serde_json::from_value(serde_json::json!({
        "workload": placed.workload.to_string(), "run": "20261118t142425-9dc0",
        "outcome": outcome, "exitCode": code, "exitCodeFrom": "the log",
        "readyAfterSeconds": 0.0, "ranForSeconds": 0.4, "cpuSeconds": 0.1,
        "peakMemoryBytes": 26_000_000u64, "usageComplete": true,
        "refusedHosts": refused, "scenario": null, "logTail": tail,
        "detail": if outcome == "deadline" { Some("the deadline of 60s came first") } else { None },
    }))
    .unwrap();
    RunCheck {
        workload: placed.workload.clone(),
        job: format!("{}-wq7fh", placed.workload.name),
        findings: judge(&result, placed),
        result,
        started: None,
        task: None,
        last_good: None,
        diagnosis: None,
        before: Vec::new(),
    }
}

fn at(text: &str) -> Timestamp {
    Timestamp::parse(text).unwrap()
}

fn upgrade() -> (Id, ChangelogEntry) {
    let entry: ChangelogEntry = tenir_record::parse::from_yaml(
        "kind: ChangelogEntry\nversion: v1alpha1\nsummary: Move ax 68877621f9e2\nreason: a newer AX commit\nclass: platform-upgrade\nundo: restore\nrule: { field: authority.platform-upgrade, authority: ask }\nopenedAt: 2026-11-18T13:00:00Z\nsteps:\n  - id: server\n    summary: Move AX's server\n    startedAt: 2026-11-18T13:00:00Z\n    finishedAt: 2026-11-18T14:00:00Z\n    result: passed\noutcome: done\n",
    )
    .unwrap();
    (Id::new("upgrade-ax-68877621f9e2").unwrap(), entry)
}

const STANDIN: &str = "model-standin.tenir-standin.svc";
const UNRESOLVED: &str = "time=2026-11-18T13:51:09.155Z level=INFO msg=\"started task command\" pid=10 command=[/usr/local/bin/agent]\nchat-agent: https://model-standin.tenir-standin.svc/v1 refused the request: curl: (6) Could not resolve host: model-standin.tenir-standin.svc\ntime=2026-11-18T13:51:09.372Z level=ERROR msg=\"task command exited with error\" pid=10 exitCode=1 error=\"exit status 1\"";
const UNREACHED: &str = "time=2026-11-18T14:24:27.121Z level=INFO msg=\"started task command\" pid=8 command=[/usr/local/bin/agent]\nchat-agent: https://model-standin.tenir-standin.svc/v1 refused the request: curl: (22) The requested URL returned error: 503\nupstream connect error or disconnect/reset before headers. reset reason: remote connection failure\ntime=2026-11-18T14:24:27.593Z level=ERROR msg=\"task command exited with error\" pid=8 exitCode=1 error=\"exit status 1\"";

#[test]
fn where_each_recorded_failure_started() {
    let chat = placed("chat", "");
    let notes = placed("notes", "hosts: [api.github.com]");
    let echo = placed("echo", "");
    let (id, entry) = upgrade();
    let changelog = [(&id, &entry)];
    let failed_platform = [CheckRecord {
        name: "ax/server".into(),
        result: CheckResult::Failed,
        at: at("2026-11-18T14:20:00Z"),
        evidence: "0 of 1 replicas ready".into(),
    }];
    let failing_echo = run(&echo, "exited", Some(1), &[], "");

    struct Case<'a> {
        name: &'a str,
        run: RunCheck,
        placed: &'a Placed,
        model_host: Option<&'a str>,
        last_good_at: Option<&'a str>,
        changelog: &'a [(&'a Id, &'a ChangelogEntry)],
        platform: &'a [CheckRecord],
        others: &'a [RunCheck],
        origin: Origin,
        because: &'a str,
    }
    let cases = [
        Case {
            name: "the sandbox did not resolve the model's host",
            run: run(&chat, "exited", Some(1), &[], UNRESOLVED),
            placed: &chat,
            model_host: Some(STANDIN),
            last_good_at: None,
            changelog: &[],
            platform: &[],
            others: &[],
            origin: Origin::Platform,
            because: "the sandbox did not resolve model-standin.tenir-standin.svc, which the workload may reach",
        },
        Case {
            name: "a host the workload may not reach",
            run: run(
                &notes,
                "exited",
                Some(6),
                &[],
                "curl: (6) Could not resolve host: example.com",
            ),
            placed: &notes,
            model_host: None,
            last_good_at: None,
            changelog: &[],
            platform: &[],
            others: &[],
            origin: Origin::Reach {
                host: "example.com".into(),
            },
            because: "it calls example.com, which its reach does not name",
        },
        Case {
            name: "the gateway could not reach the model",
            run: run(&chat, "exited", Some(1), &[], UNREACHED),
            placed: &chat,
            model_host: Some(STANDIN),
            last_good_at: None,
            changelog: &[],
            platform: &[],
            others: &[],
            origin: Origin::Outside {
                host: STANDIN.into(),
            },
            because: "model-standin.tenir-standin.svc did not answer as it should",
        },
        Case {
            name: "a refused host, then the deadline",
            run: run(
                &notes,
                "deadline",
                None,
                &["api.github.com"],
                "started task command",
            ),
            placed: &notes,
            model_host: None,
            last_good_at: None,
            changelog: &[],
            platform: &[],
            others: &[],
            origin: Origin::Reach {
                host: "api.github.com".into(),
            },
            because: "it calls api.github.com, which its reach does not allow",
        },
        Case {
            name: "Tenir's upgrade came between the last good run and this one",
            run: run(&echo, "exited", Some(1), &[], ""),
            placed: &echo,
            model_host: None,
            last_good_at: Some("2026-11-18T13:30:00Z"),
            changelog: &changelog,
            platform: &[],
            others: &[],
            origin: Origin::TenirChange {
                entry: "upgrade-ax-68877621f9e2".into(),
            },
            because: "Tenir's change \"Move ax 68877621f9e2\" came between the last good run and this one",
        },
        Case {
            name: "the upgrade was before the last good run",
            run: run(&echo, "exited", Some(1), &[], ""),
            placed: &echo,
            model_host: None,
            last_good_at: Some("2026-11-18T14:10:00Z"),
            changelog: &changelog,
            platform: &[],
            others: &[],
            origin: Origin::Workload,
            because: "nothing else fails, and nothing changed since its last good run",
        },
        Case {
            name: "a platform check fails",
            run: run(&echo, "notStarted", None, &[], ""),
            placed: &echo,
            model_host: None,
            last_good_at: Some("2026-11-18T13:30:00Z"),
            changelog: &changelog,
            platform: &failed_platform,
            others: &[],
            origin: Origin::Platform,
            because: "the platform check ax/server fails",
        },
        Case {
            name: "another workload fails the same way",
            run: run(&notes, "exited", Some(1), &[], ""),
            placed: &notes,
            model_host: None,
            last_good_at: None,
            changelog: &[],
            platform: &[],
            others: std::slice::from_ref(&failing_echo),
            origin: Origin::Platform,
            because: "1 other workloads fail the same way",
        },
    ];
    for case in &cases {
        let found = diagnose(&Clues {
            run: &case.run,
            placed: case.placed,
            model_host: case.model_host,
            failed_at: at("2026-11-18T14:24:27Z"),
            last_good_at: case.last_good_at.map(at),
            changelog: case.changelog,
            platform: case.platform,
            others: case.others,
        });
        assert_eq!(found.origin, case.origin, "{}: {found:#?}", case.name);
        assert_eq!(found.because, case.because, "{}", case.name);
        assert!(
            !found.evidence.is_empty(),
            "{}: a diagnosis keeps its evidence",
            case.name
        );
    }
}

#[test]
fn a_repair_records_useful_redacted_evidence_before_cutting_the_line() {
    let key = concat!("ghp_", "aB3dE5fG7hJ9kL2mN4pQ6rS8tU1vW3xY5zA7");
    let line = format!(
        "error: 503 at https://load.test: {} token={key} failed",
        "x".repeat(128)
    );
    let placed = placed("notes", "");
    let check = run(&placed, "exited", Some(1), &[], &line);
    let when = at("2026-11-18T14:24:27Z");
    let diagnosis = diagnose(&Clues {
        run: &check,
        placed: &placed,
        model_host: None,
        failed_at: when,
        last_good_at: None,
        changelog: &[],
        platform: &[],
        others: &[],
    });
    assert_eq!(
        diagnosis.origin,
        Origin::Outside {
            host: "load.test".into()
        }
    );
    let charter = tenir_record::parse::from_yaml(include_str!(
        "../../../fixtures/records/charters/valid/lab.yaml"
    ))
    .unwrap();
    let entry = tenir_keeper::repair::entry(
        &tenir_keeper::repair::Repair::RunAgain { attempt: 1 },
        &check,
        &diagnosis,
        &charter,
        when,
    );
    let text = serde_saphyr::to_string(&entry).unwrap();
    assert!(
        text.contains("error: 503") && text.contains("REDACTED_SECRET"),
        "{text}"
    );
    assert!(
        !text.contains(&key[..12]),
        "even the prefix must be absent: {text}"
    );
}
