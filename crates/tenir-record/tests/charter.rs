// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

mod common;

use tenir_record::Charter;
use tenir_record::charter::{Authority, AuthorityClass, RegistryUse, Sandbox, WorkloadType};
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

#[test]
fn the_registry_block_names_what_the_older_form_fixed() {
    let charters = common::assert_all_load::<Charter>("charters/valid");
    let charter = |file: &str| {
        charters
            .iter()
            .find(|(path, _)| path.ends_with(file))
            .map(|(_, charter)| charter)
            .unwrap()
    };

    let named = charter("valid/registry.yaml").registry().unwrap();
    assert!(matches!(named, RegistryUse::Named(_)));
    assert_eq!(named.wraps().as_str(), "ghcr.io/acme/agents");
    assert_eq!(
        named.mirror().map(|m| m.as_str()),
        Some("registry.acme.internal/mirror")
    );
    assert_eq!(named.push_secret(), "acme-registry-push");
    assert_eq!(named.read_secret(), "acme-registry-read");
    assert_eq!(named.pull_secret(), Some("acme-registry-pull"));
    assert_eq!(
        named.named_secrets(),
        [
            "acme-registry-push",
            "acme-registry-read",
            "acme-registry-pull"
        ]
    );

    // Without a mirror, pack images come from where the release pins them,
    // and the keeper reads with the push Secret.
    let wraps = charter("registry-wraps-only.yaml").registry().unwrap();
    assert_eq!(wraps.mirror(), None);
    assert_eq!(wraps.read_secret(), "acme-registry-push");
    assert_eq!(wraps.pull_secret(), None);
    assert_eq!(wraps.named_secrets(), ["acme-registry-push"]);

    // mustReuse.registry means what it meant: one registry for both, and the
    // Secrets that onboarding used to write, none of which the charter names.
    let older = charter("valid/lab.yaml").registry().unwrap();
    assert!(matches!(older, RegistryUse::Older(_)));
    assert_eq!(older.wraps().as_str(), "ghcr.io/acme/agents");
    assert_eq!(older.mirror(), Some(older.wraps()));
    assert_eq!(older.push_secret(), "tenir-registry-push");
    assert_eq!(older.read_secret(), "tenir-registry-read");
    assert_eq!(older.pull_secret(), None);
    assert!(older.named_secrets().is_empty());

    assert!(charter("minimal.yaml").registry().is_none());
}

#[test]
fn a_charter_speaks_of_models_only_once_it_lets_them_run() {
    let charters = common::assert_all_load::<Charter>("charters/valid");
    let charter = |file: &str| {
        &charters
            .iter()
            .find(|(path, _)| path.file_name().is_some_and(|f| f == file))
            .unwrap()
            .1
    };
    let (climb, expose) = (AuthorityClass::ModelClimb, AuthorityClass::ModelExpose);
    let support = Name::new("support").unwrap();
    let h100 = Name::new("nvidia-h100-80gb").unwrap();

    let models = charter("models.yaml");
    assert!(models.allows(WorkloadType::Model, Sandbox::None));
    assert!(!models.allows(WorkloadType::Model, Sandbox::Gvisor));
    assert_eq!(models.authority(climb), Authority::Alone);
    assert_eq!(models.authority(expose), Authority::Never);
    let share = models.team_allocation(&support).unwrap();
    assert_eq!(share.gpus[&h100], 6);
    assert_eq!(share.proofs.as_ref().unwrap().gpu_hours_per_week, 12);

    let smallest = charter("models-smallest.yaml");
    assert_eq!(smallest.authority(climb), Authority::Ask);
    assert_eq!(smallest.authority(expose), Authority::Ask);
    assert_eq!(smallest.classes().count(), AuthorityClass::ALL.len());

    let before = charter("lab.yaml");
    assert_eq!(before.authority(climb), Authority::Ask);
    let classes: Vec<AuthorityClass> = before.classes().collect();
    assert!(!classes.contains(&climb) && !classes.contains(&expose));
    assert_eq!(classes.len(), AuthorityClass::ALL.len() - 2);
}
