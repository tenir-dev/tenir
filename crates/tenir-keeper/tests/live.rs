// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Against a cluster where Tenir's Jobs installed Agent Substrate:
//! `TENIR_TEST_KUBECONFIG` and `TENIR_TEST_CONTEXT` name it, and
//! `TENIR_TEST_RECORD` names the record directory it was built from, with
//! `TENIR_TEST_CLUSTER` the cluster's name in it. With `TENIR_TEST_AX` naming
//! AX's address, such as `http://127.0.0.1:18080` through a port-forward, the
//! canary task runs too. `TENIR_TEST_KNOWN_LEFTOVERS` lists objects, as
//! `Kind namespace/name` separated by commas, known to be outside the
//! record.

use std::path::Path;

use tenir_cluster::Reader;
use tenir_keeper::checks::platform::PlatformChecks;
use tenir_keeper::checks::probe::{Canary, KubeProbe};
use tenir_keeper::execute::Checker;
use tenir_packs::Index;
use tenir_packs::model::{PlatformCheck, PlatformCheckKind};
use tenir_packs::render::{ArgoCd, render};
use tenir_record::changelog::CheckResult;
use tenir_record::{Name, Snapshot};

#[ignore = "live: suite/live.sh runs it against the suite's cluster"]
#[tokio::test]
async fn substrate_s_checks_pass_and_the_canary_starts() {
    let var = |name: &str| std::env::var(name).ok();
    let (Some(kubeconfig), Some(context), Some(dir), Some(cluster)) = (
        var("TENIR_TEST_KUBECONFIG"),
        var("TENIR_TEST_CONTEXT"),
        var("TENIR_TEST_RECORD"),
        var("TENIR_TEST_CLUSTER"),
    ) else {
        panic!(
            "TENIR_TEST_KUBECONFIG, TENIR_TEST_CONTEXT, TENIR_TEST_RECORD or TENIR_TEST_CLUSTER is not set: suite/live.sh sets it"
        );
    };
    let reader = Reader::from_kubeconfig(Path::new(&kubeconfig), Some(&context))
        .await
        .expect("the cluster");
    let ax = var("TENIR_TEST_AX");
    let mut checks = PlatformChecks::new(KubeProbe {
        reader,
        canary: Canary::new(ax.clone().unwrap_or_default()),
        substrate: None,
    });
    checks.attempts = 1;
    let packs = Index::builtin().unwrap();
    let (mut record, errors) = Snapshot::from_dir(Path::new(&dir)).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let cluster = Name::new(cluster).unwrap();
    let tree = render(&record, &cluster, &packs, &ArgoCd).expect("the generated tree");
    for (path, bytes) in tree.files {
        record.files.insert(path.to_string(), bytes);
    }
    let substrate = record.platforms[&cluster]
        .component("agent-substrate")
        .expect("Agent Substrate in the record")
        .clone();
    let pack = packs.get("agent-substrate").unwrap();
    let mut failed = Vec::new();
    for step in &pack.steps.install {
        for found in checks.check(&cluster, &substrate, pack, step).await {
            eprintln!(
                "{}/{}: {:?}: {}",
                step.id, found.name, found.result, found.evidence
            );
            if found.result != CheckResult::Passed {
                failed.push(found.name);
            }
        }
    }
    assert!(failed.is_empty(), "failed: {failed:?}");
    let unexplained = checks.unexplained(&record, &cluster).await;
    eprintln!(
        "unexplained-objects: {:?}: {}",
        unexplained.result, unexplained.evidence
    );
    let known = var("TENIR_TEST_KNOWN_LEFTOVERS").unwrap_or_default();
    let known: Vec<&str> = known
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    match unexplained.evidence.strip_prefix("not in the record: ") {
        None => assert_eq!(unexplained.result, CheckResult::Passed),
        Some(found) => {
            let unknown: Vec<&str> = found.split(", ").filter(|o| !known.contains(o)).collect();
            assert!(
                unknown.is_empty(),
                "objects nobody named as leftovers: {unknown:?}"
            );
        }
    }
    if ax.is_some() {
        let canary = PlatformCheck {
            id: Name::new("canary-task").unwrap(),
            when: None,
            check: PlatformCheckKind::CanaryTask,
        };
        let found = checks.run(&canary).await;
        eprintln!("canary-task: {:?}: {}", found.result, found.evidence);
        assert_eq!(found.result, CheckResult::Passed);
    }
}
