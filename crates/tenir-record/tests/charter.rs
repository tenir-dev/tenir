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
    assert!(lab.console.is_none(), "no console runs without the entry");
}

#[test]
fn the_console_entry_names_the_address_and_acts_for_people_only_when_set() {
    let charters = common::assert_all_load::<Charter>("charters/valid");
    let console = |file: &str| {
        charters
            .iter()
            .find(|(path, _)| path.ends_with(file))
            .and_then(|(_, charter)| charter.console.clone())
            .unwrap()
    };
    let at_ops = console("console.yaml");
    assert_eq!(at_ops.address.as_str(), "https://tenir.example.com");
    assert!(at_ops.act_for_people);
    let forwarded = console("console-port-forward.yaml");
    assert_eq!(
        forwarded.address.callback(),
        "http://127.0.0.1:8070/github/callback"
    );
    assert!(!forwarded.act_for_people, "off unless it is set");
}

#[test]
fn a_team_s_own_workloads_may_call_its_agents_and_others_need_the_charter() {
    use tenir_record::agent::Caller;
    let charters = common::assert_all_load::<Charter>("charters/valid");
    let (_, lab) = charters
        .iter()
        .find(|(path, _)| path.ends_with("agents.yaml"))
        .unwrap();
    let growth = Name::new("growth").unwrap();
    let support = Name::new("support").unwrap();
    let caller = |text: &str| Caller::parse(text).unwrap();
    assert!(lab.allows(WorkloadType::Agent, Sandbox::Gvisor));
    assert_eq!(lab.team_allocation(&growth).unwrap().sessions, Some(300));
    // Growth's own tasks and agents need no entry.
    assert!(lab.lets_call(&growth, &caller("growth/crawler")));
    // Support's are named, and so is a namespace.
    assert!(lab.lets_call(&growth, &caller("support/nightly-triage")));
    assert!(lab.lets_call(&growth, &caller("pod:helpdesk/web")));
    // Nobody else, and a team that names nobody is called by its own alone.
    assert!(!lab.lets_call(&growth, &caller("billing/invoices")));
    assert!(!lab.lets_call(&growth, &caller("pod:billing/web")));
    assert!(lab.lets_call(&support, &caller("support/triage")));
    assert!(!lab.lets_call(&support, &caller("growth/crawler")));
    assert!(!lab.lets_call(&support, &caller("pod:helpdesk/web")));
}
