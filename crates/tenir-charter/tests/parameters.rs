// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Each changed parameter is judged by its own class. One change that moves
//! two parameters of a component is as allowed as the stricter of the two,
//! as the charter answers for each, not as the class that sorts last.

mod common;

use tenir_charter::{Outcome, Request, Revision, verdict};
use tenir_packs::Index;
use tenir_record::Snapshot;
use tenir_record::values::Timestamp;

fn text(files: &std::collections::BTreeMap<String, Vec<u8>>, path: &str) -> String {
    String::from_utf8(files[path].clone()).unwrap()
}

#[test]
fn a_change_of_two_parameters_waits_for_the_stricter_one() {
    let mut base = common::read_tree(&common::fixtures().join("records/trees/built"));
    // A charter that lets Tenir upgrade alone and asks ops for a patch.
    let charter = text(&base, "charter/lab.yaml")
        .replace("  platform-patch: alone\n", "  platform-patch: ask\n")
        .replace("  platform-upgrade: ask\n", "  platform-upgrade: alone\n");
    assert!(charter.contains("platform-upgrade: alone"), "{charter}");
    base.insert("charter/lab.yaml".into(), charter.into_bytes());
    let mut head = base.clone();
    // imageCredentialProviderBinDir is a platform upgrade, rolloutTimeout a patch.
    let owners = "      globalOwners: system:serviceaccount:ax-system:ax-server\n";
    let platform = text(&base, "platform/lab/platform.yaml").replacen(
        owners,
        &format!(
            "{owners}      imageCredentialProviderBinDir: /opt/bin\n      rolloutTimeout: 10m\n"
        ),
        1,
    );
    assert!(platform.contains("rolloutTimeout: 10m"), "{platform}");
    head.insert("platform/lab/platform.yaml".into(), platform.into_bytes());
    let (base, base_errors) = Snapshot::from_files(base);
    let (head, head_errors) = Snapshot::from_files(head);
    assert!(base_errors.is_empty(), "{base_errors:#?}");
    assert!(head_errors.is_empty(), "{head_errors:#?}");
    let report = verdict(
        Revision {
            snapshot: &base,
            errors: &[],
        },
        Revision {
            snapshot: &head,
            errors: &[],
        },
        Request {
            actor: "tenir[bot]",
            pushers: Some(&["tenir[bot]".to_owned()]),
            approvals: &[],
            rendered: true,
            now: Timestamp::parse("2026-11-21T09:00:00Z").unwrap(),
        },
        &Index::builtin().expect("the packs load"),
    );
    // The patch waits for ops, so the change does not pass.
    assert!(!report.passed, "{:#?}", report.verdicts);
    let reconfigured: Vec<_> = report
        .verdicts
        .iter()
        .filter(|v| v.change.contains("reconfigured"))
        .collect();
    let patch = reconfigured
        .iter()
        .find(|v| v.change.ends_with("reconfigured: rolloutTimeout"))
        .unwrap_or_else(|| panic!("rolloutTimeout is judged on its own: {reconfigured:#?}"));
    assert!(
        matches!(&patch.outcome, Outcome::Needs { from } if from.iter().any(|r| r.crew == "ops")),
        "{patch:#?}"
    );
}
