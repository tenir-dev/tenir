// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

mod common;

use tenir_record::{Completeness, Scenario, Workload};

#[test]
fn valid_workloads_load() {
    let loaded = common::assert_all_load::<Workload>("workloads/valid");
    let by_name = |name: &str| {
        loaded
            .iter()
            .find(|(path, _)| path.ends_with(name))
            .map(|(_, w)| w)
            .unwrap()
    };
    assert_eq!(
        by_name("release-notes.yaml").completeness(2),
        Completeness::Complete
    );
    assert_eq!(
        by_name("on-demand.yaml").completeness(0),
        Completeness::Draft
    );
    assert_eq!(
        by_name("declared.yaml").completeness(0),
        Completeness::Declared
    );
    assert!(by_name("release-notes.yaml").runs_on_schedule());
    assert!(!by_name("on-demand.yaml").runs_on_schedule());
}

#[test]
fn invalid_workloads_fail_with_the_expected_paths() {
    common::assert_all_fail_as_expected::<Workload>("workloads/invalid");
}

#[test]
fn valid_scenarios_load() {
    common::assert_all_load::<Scenario>("scenarios/valid");
}

#[test]
fn invalid_scenarios_fail_with_the_expected_paths() {
    common::assert_all_fail_as_expected::<Scenario>("scenarios/invalid");
}
