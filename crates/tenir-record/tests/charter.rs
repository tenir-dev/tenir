// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

mod common;

use tenir_record::Charter;
use tenir_record::charter::{Authority, AuthorityClass, Sandbox, WorkloadType};
use tenir_record::name::Name;

#[test]
fn valid_charters_load() {
    common::assert_all_load::<Charter>("charters/valid");
}

#[test]
fn invalid_charters_fail_with_the_expected_paths() {
    common::assert_all_fail_as_expected::<Charter>("charters/invalid");
}

#[test]
fn the_plan_example_reads_as_written() {
    let charters = common::assert_all_load::<Charter>("charters/valid");
    let (_, lab) = charters
        .iter()
        .find(|(path, _)| path.ends_with("lab.yaml"))
        .unwrap();
    let growth = Name::new("growth").unwrap();
    assert!(!lab.is_held());
    assert!(lab.is_ops("Avery"));
    assert!(lab.is_member(&growth, "Alice"));
    assert!(!lab.is_member(&growth, "carol"));
    assert!(lab.is_bot("tenir[bot]"));
    assert_eq!(
        lab.authority(AuthorityClass::PlatformPatch),
        Authority::Alone
    );
    assert_eq!(
        lab.authority(AuthorityClass::PlatformInstall),
        Authority::Ask
    );
    assert!(lab.allows(WorkloadType::Task, Sandbox::Gvisor));
    let draft = lab.draft_allocation().unwrap();
    assert_eq!(draft.expires_after.as_ref().unwrap().seconds(), 72 * 3600);
    assert_eq!(
        lab.team_allocation(&growth).unwrap().memory.millis(),
        (8u128 << 30) * 1000
    );
    assert!(lab.team_allocation(&Name::new("draft").unwrap()).is_none());
    assert_eq!(lab.pins[0].component.as_str(), "ax");
}
