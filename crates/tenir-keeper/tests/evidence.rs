// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! No fixture secret appears in any evidence bundle: each one is planted
//! where a job's evidence comes from, and none reaches the bundle.

use std::path::Path;

use tenir_keeper::checks::run::{Cause, Finding, RunCheck};
use tenir_keeper::diagnose::{Diagnosis, Origin};
use tenir_keeper::draft::Found;
use tenir_keeper::evidence;
use tenir_keeper::run::RunResult;
use tenir_record::changelog::{CheckRecord, CheckResult};
use tenir_record::values::{Timestamp, WorkloadRef};

/// The planted secrets, each in the line that holds it.
fn planted() -> Vec<(String, String)> {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/secrets/planted.txt"),
    )
    .unwrap()
    .lines()
    .filter(|l| !l.is_empty() && !l.starts_with('#'))
    .map(|l| {
        let line: String = l.chars().rev().collect();
        let mut fields = line.splitn(3, '\t');
        let _rule = fields.next().unwrap();
        let before = fields.next().unwrap().replace("\\n", "\n");
        let secret = fields.next().unwrap().replace("\\n", "\n");
        (format!("{before}{secret}"), secret)
    })
    .collect()
}

fn none_left(what: &str, bundle: &tenir_engine::evidence::Bundle) {
    let text = serde_json::to_string(&bundle.job).unwrap();
    for (_, secret) in planted() {
        assert!(
            !text.contains(&secret),
            "{what}: {secret} reached the bundle"
        );
    }
    assert!(!bundle.redacted.is_empty(), "{what}: nothing was redacted");
}

fn result(log_tail: String) -> RunResult {
    let mut result: RunResult = serde_json::from_value(serde_json::json!({
        "workload": "growth/echo", "run": "20261118t182636-0174", "outcome": "exited",
        "exitCode": 1, "exitCodeFrom": "the log", "readyAfterSeconds": 1.0,
        "ranForSeconds": 2.0, "cpuSeconds": 0.1, "peakMemoryBytes": 1,
        "usageComplete": true, "refusedHosts": [], "scenario": null, "logTail": "",
    }))
    .unwrap();
    result.log_tail = log_tail;
    result
}

#[test]
fn no_planted_secret_reaches_a_bundle() {
    let lines: Vec<String> = planted().into_iter().map(|(line, _)| line).collect();
    let all = lines.join("\n");
    let workload = WorkloadRef::parse("growth/echo").unwrap();

    // Draft: in the labels and the README.
    let inspection: tenir_oci::Inspection = serde_json::from_value(serde_json::json!({
        "reference": "localhost:5001/tenir/samples/echo:suite",
        "pinned": "localhost:5001/tenir/samples/echo@sha256:c0a0bfd80fc42292104d02ec59121b7857920756f3c5be5f04ed5373118125e3",
        "digest": "sha256:c0a0bfd80fc42292104d02ec59121b7857920756f3c5be5f04ed5373118125e3",
        "os": "linux", "architecture": "arm64", "entrypoint": ["/usr/local/bin/agent"],
        "labels": lines.iter().enumerate().map(|(i, l)| (format!("example.{i}"), l.clone())).collect::<std::collections::BTreeMap<_, _>>(),
        "layers": 2, "size": 1,
    }))
    .unwrap();
    let found = Found {
        inspection: Some(inspection),
        wrapped: None,
        staged: None,
        result: Some(result(all.clone())),
        notes: Vec::new(),
        unread: None,
    };
    none_left("draft", &evidence::draft(&workload, &found, Some(&all)));

    // Explain: in the log, a finding and a platform check.
    let check = RunCheck {
        workload: workload.clone(),
        job: "echo-x6z2b".into(),
        result: result(all.clone()),
        findings: vec![Finding {
            cause: Cause::Failed,
            evidence: lines[0].clone(),
        }],
        started: None,
        task: None,
        last_good: None,
        diagnosis: Some(Diagnosis {
            origin: Origin::Workload,
            because: lines[1].clone(),
            evidence: Vec::new(),
        }),
        before: Vec::new(),
    };
    let platform = [CheckRecord {
        name: "ax/server".into(),
        result: CheckResult::Failed,
        at: Timestamp::parse("2026-11-18T18:26:38Z").unwrap(),
        evidence: lines[2].clone(),
    }];
    none_left("explain", &evidence::explain(&check, &platform, &lines));

    // Word a decision: in its question, its options and its fallback.
    let decision: tenir_record::decision::Decision = serde_saphyr::from_str(&format!(
        "kind: Decision\nversion: v1alpha1\ncluster: lab\nowner: ops\ncause: reach/growth/echo/example.com\nquestion: {:?}\noptions:\n  - {{ id: allow-host, summary: {:?}, cost: {:?} }}\n  - {{ id: refuse, summary: keep, cost: none }}\nfallback: {:?}\nopenedAt: 2026-11-18T18:26:38Z\n",
        all, lines[3], lines[4], lines[5]
    ))
    .unwrap();
    none_left("word-decision", &evidence::word_decision(&decision));

    // Propose a patch: in the failure and the rendered file.
    none_left(
        "propose-patch",
        &evidence::propose_patch(
            "lab",
            "ax",
            "server",
            &lines[6],
            &[("platform/lab/system/ax/server.yaml".into(), all.clone())],
        ),
    );
}
