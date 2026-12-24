// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Each step of a change is judged by its own class and undo, and a note that only explains is Tenir's
//! to write.

mod common;

use std::collections::BTreeMap;

use tenir_charter::{Outcome, Report, Request, Revision, verdict};
use tenir_packs::Index;
use tenir_record::Snapshot;
use tenir_record::class::ChangeClass;
use tenir_record::values::Timestamp;

const REASON: &str = "    reason: Tasks run in gVisor sandboxes on Agent Substrate.\n";

/// The built record, with Agent Substrate's platform entry given `extra`
/// after its reason.
fn built(extra: &str, reason: &str) -> BTreeMap<String, Vec<u8>> {
    let mut files = common::read_tree(&common::fixtures().join("records/trees/built"));
    let platform = String::from_utf8(files["platform/lab/platform.yaml"].clone()).unwrap();
    assert!(platform.contains(REASON));
    let platform = platform.replace(REASON, &format!("{reason}{extra}"));
    files.insert("platform/lab/platform.yaml".into(), platform.into_bytes());
    files
}

fn judge(base: BTreeMap<String, Vec<u8>>, head: BTreeMap<String, Vec<u8>>) -> Report {
    let (base, base_errors) = Snapshot::from_files(base);
    let (head, head_errors) = Snapshot::from_files(head);
    assert!(base_errors.is_empty(), "{base_errors:#?}");
    assert!(head_errors.is_empty(), "{head_errors:#?}");
    verdict(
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
    )
}

fn marker(step: &str) -> String {
    format!(
        "    change: {{ phase: upgrade, target: v1.0.2, step: {step}, entry: 20261121t060000-upgrade }}\n"
    )
}

/// Moving an upgrade on to its node-agent step, whose undo is a restore,
/// waits for ops under a charter that asks for upgrades.
#[test]
fn a_later_upgrade_step_whose_undo_is_restore_waits_for_ops() {
    let report = judge(
        built(&marker("certificates"), REASON),
        built(&marker("node-agent"), REASON),
    );
    let step = report
        .verdicts
        .iter()
        .find(|v| v.change == "component lab/agent-substrate at step node-agent of its upgrade")
        .unwrap_or_else(|| panic!("the step is judged: {:#?}", report.verdicts));
    assert!(
        matches!(&step.outcome, Outcome::Needs { from } if from.iter().any(|r| r.crew == "ops")),
        "{step:#?}"
    );
    assert!(!report.passed);
}

/// Running a step again is judged as the step: setting `rerun`, which takes
/// the step's Jobs out of the tree, and clearing it, which brings them back
/// to run anew, each wait for ops as the move to the step did. Neither is a
/// note that Tenir writes alone.
#[test]
fn running_a_step_again_is_judged_as_the_step() {
    let rerun = |step: &str| marker(step).replace(" }\n", ", rerun: true }\n");
    for (base, head) in [
        (marker("network"), rerun("network")),
        (rerun("network"), marker("network")),
    ] {
        let report = judge(built(&base, REASON), built(&head, REASON));
        let changes: Vec<&str> = report.verdicts.iter().map(|v| v.change.as_str()).collect();
        assert_eq!(
            changes,
            ["component lab/agent-substrate at step network of its upgrade"],
            "{head}"
        );
        assert!(
            matches!(&report.verdicts[0].outcome, Outcome::Needs { from } if from.iter().any(|r| r.crew == "ops")),
            "{:#?}",
            report.verdicts
        );
        assert!(!report.passed);
    }
}

/// Going on to another version, or in another change, at the same step is
/// that step again, and waits for ops as it did.
#[test]
fn another_version_or_another_change_at_the_same_step_is_judged_as_the_step() {
    let was = marker("network");
    for now in [
        was.replace("v1.0.2", "v1.0.3"),
        was.replace("t060000-upgrade", "t070000-upgrade"),
    ] {
        assert_ne!(was, now);
        let report = judge(built(&was, REASON), built(&now, REASON));
        let step = report
            .verdicts
            .iter()
            .find(|v| v.change == "component lab/agent-substrate at step network of its upgrade")
            .unwrap_or_else(|| panic!("the step is judged: {:#?}", report.verdicts));
        assert!(
            matches!(&step.outcome, Outcome::Needs { from } if from.iter().any(|r| r.crew == "ops")),
            "{step:#?}"
        );
        assert!(!report.passed);
    }
}

/// A note that changes only a component's reason passes alone.
#[test]
fn a_note_that_changes_only_a_reason_passes() {
    let report = judge(
        built("", REASON),
        built(
            "",
            "    reason: Tasks run in gVisor sandboxes on Agent Substrate, which AX drives.\n",
        ),
    );
    assert!(report.passed, "{:#?}", report.verdicts);
    assert_eq!(
        report
            .verdicts
            .iter()
            .map(|v| v.change.as_str())
            .collect::<Vec<_>>(),
        ["component lab/agent-substrate noted: reason"]
    );
}

const WORKERS_PACK: &str = "    pack: worker-pool\n";

/// A component that keeps its name and its version but names another pack
/// is judged as what it changes: the old pack's removal and each step of the
/// new pack's install, each by its own class, as a swap. It is never a note
/// that Tenir writes alone.
#[test]
fn a_component_that_names_another_pack_in_place_is_judged_as_a_swap_not_a_note() {
    let base = built("", REASON);
    let mut head = base.clone();
    let platform = String::from_utf8(head["platform/lab/platform.yaml"].clone()).unwrap();
    assert!(platform.contains(WORKERS_PACK));
    head.insert(
        "platform/lab/platform.yaml".into(),
        platform
            .replace(WORKERS_PACK, "    pack: agent-substrate\n")
            .into_bytes(),
    );
    let report = judge(base, head);
    let judged = |change: &str| {
        report
            .verdicts
            .iter()
            .find(|v| v.change == change)
            .unwrap_or_else(|| panic!("{change} is judged: {:#?}", report.verdicts))
    };
    assert!(
        report.verdicts.iter().all(|v| !v.change.contains("noted")),
        "{:#?}",
        report.verdicts
    );
    for change in [
        "component lab/tenir-workers removed",
        "component lab/tenir-workers installed at v1.0.1",
    ] {
        let verdict = judged(change);
        assert_eq!(
            verdict.class,
            Some(ChangeClass::PlatformSwap),
            "{verdict:#?}"
        );
        assert!(
            matches!(&verdict.outcome, Outcome::Needs { from } if from.iter().any(|r| r.crew == "ops")),
            "{verdict:#?}"
        );
    }
    // Each step of the new pack's install, by its own class.
    let reach = judged("component lab/tenir-workers at step access-policy of its install");
    assert_eq!(reach.class, Some(ChangeClass::Reach), "{reach:#?}");
    let install = judged("component lab/tenir-workers at step install of its install");
    assert_eq!(
        install.class,
        Some(ChangeClass::PlatformInstall),
        "{install:#?}"
    );
    assert!(!report.passed);
}

const START: &str = "0123456789abcdef0123456789abcdef01234567";

fn removal(from: &str) -> String {
    format!(
        "    change: {{ phase: remove, step: uninstall, entry: 20261121t050000-remove, from: {from} }}\n"
    )
}

/// A change names the commit it began from, never a ref that could be moved
/// onto the change itself.
#[test]
fn from_naming_a_ref_is_refused() {
    let (_, errors) = Snapshot::from_files(built(&removal("main"), REASON));
    assert!(
        errors
            .iter()
            .any(|e| e.field.ends_with("change.from") && e.message.contains("full commit id")),
        "{errors:#?}"
    );
}

/// A change opens with the commit it starts from, and keeps it.
#[test]
fn from_is_the_start_when_a_change_opens_and_stays() {
    let base = |extra: &str| Snapshot::from_files(built(extra, REASON)).0;
    let other = "89abcdef0123456789abcdef0123456789abcdef";
    // Opening at the base's commit: nothing to say.
    assert!(tenir_charter::starts(&base(""), &base(&removal(START)), START).is_empty());
    // Opening with another commit.
    let errors = tenir_charter::starts(&base(""), &base(&removal(other)), START);
    assert!(
        errors
            .iter()
            .any(|e| e.message.contains("the commit the change begins from")),
        "{errors:#?}"
    );
    // Changing it while the change is under way.
    let errors = tenir_charter::starts(&base(&removal(START)), &base(&removal(other)), other);
    assert!(
        errors
            .iter()
            .any(|e| e.message.contains("changed while the change is under way")),
        "{errors:#?}"
    );
    // Keeping it, at a later commit.
    assert!(
        tenir_charter::starts(&base(&removal(START)), &base(&removal(START)), other).is_empty()
    );
}
