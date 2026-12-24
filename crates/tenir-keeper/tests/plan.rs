// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::path::PathBuf;

use tenir_keeper::plan::{Inputs, plan};
use tenir_packs::Index;
use tenir_record::charter::WorkloadType;
use tenir_record::platform::{Parameter, Phase, Platform};
use tenir_record::{ChangeClass, Name, Snapshot, UndoKind};

fn lab() -> Name {
    Name::new("lab").unwrap()
}

fn record() -> Snapshot {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/lab");
    let (snapshot, errors) = Snapshot::from_dir(&root).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    snapshot
}

fn inputs(gitops_present: bool) -> Inputs {
    Inputs {
        keeper_image: "ghcr.io/tenir-dev/tenir:0.3.0".into(),
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: "https://github.com/acme/record.git".into(),
        default_storage_class: Some("standard".into()),
        gitops_present,
        today: None,
        also: Vec::new(),
        registry_endpoints: Vec::new(),
        registry_read: false,
        issuer: Default::default(),
        for_models: None,
    }
}

fn with_platform(
    mut record: Snapshot,
    components: Vec<tenir_record::platform::Component>,
) -> Snapshot {
    let mut platform: Platform = record.platforms[&lab()].clone();
    platform.components = components;
    record.platforms.insert(lab(), platform);
    record
}

fn steps(plan: &tenir_keeper::plan::Plan) -> Vec<(String, Vec<String>)> {
    plan.components
        .iter()
        .map(|c| {
            (
                c.component.name.to_string(),
                c.steps.iter().map(|s| s.id.clone()).collect(),
            )
        })
        .collect()
}

#[test]
fn an_empty_platform_with_a_task_workload_gives_the_build() {
    let packs = Index::builtin().unwrap();
    let plan = plan(
        &with_platform(record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    );
    assert_eq!(
        steps(&plan),
        [
            (
                "agent-substrate".to_owned(),
                vec![
                    "installer-access".into(),
                    "install".into(),
                    "access-policy".into()
                ]
            ),
            ("tenir-workers".to_owned(), vec!["pool".into()]),
            ("ax".to_owned(), vec!["database".into(), "server".into()]),
        ]
    );
    assert!(plan.components.iter().all(|c| c.phase == Phase::Install));
    let substrate = &plan.components[0].component;
    assert_eq!(
        substrate.parameters["routerIdentities"],
        Parameter::Text(
            "spiffe://cluster.local/ns/ax-system/sa/ax-server,spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper"
                .into()
        )
    );
    assert!(
        !substrate.parameters.contains_key("kindCluster"),
        "no kind profile: {:?}",
        substrate.parameters
    );
    let ax = &plan.components[2].component;
    assert_eq!(
        ax.parameters["storageClass"],
        Parameter::Text("standard".into())
    );
    assert!(
        plan.summary.iter().any(|l| l.contains("cluster-admin")),
        "{:#?}",
        plan.summary
    );
    assert!(
        plan.summary.iter().any(|l| l.starts_with("Footprint of ")),
        "{:#?}",
        plan.summary
    );
    assert!(
        plan.copies
            .iter()
            .all(|c| c.to.starts_with("ghcr.io/acme/agents/")),
        "the lab charter's registry: {:#?}",
        plan.copies
    );
}

fn agents_record() -> Snapshot {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/agents");
    let (snapshot, errors) = Snapshot::from_dir(&root).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    snapshot
}

fn text(value: &str) -> Parameter {
    Parameter::Text(value.to_owned())
}

#[test]
fn a_task_only_record_has_no_door_and_no_team_in_agent_substrate() {
    let packs = Index::builtin().unwrap();
    let plan = plan(
        &with_platform(record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    );
    let substrate = &plan.components[0].component;
    assert_eq!(substrate.name.as_str(), "agent-substrate");
    assert_eq!(
        substrate.parameters.keys().cloned().collect::<Vec<_>>(),
        ["globalOwners", "routerIdentities", "tryAgain"],
        "what a task-only record has always given Agent Substrate"
    );
}

#[test]
fn an_agent_adds_the_door_to_the_router_s_list_and_its_team_to_the_access() {
    let packs = Index::builtin().unwrap();
    let plan = plan(
        &with_platform(agents_record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    );
    let substrate = plan
        .components
        .iter()
        .find(|c| c.component.name.as_str() == "agent-substrate")
        .expect("Agent Substrate is planned")
        .component
        .parameters
        .clone();
    assert_eq!(
        substrate["routerIdentities"],
        text(
            "spiffe://cluster.local/ns/ax-system/sa/ax-server,spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper,spiffe://cluster.local/ns/tenir-door/sa/door"
        ),
        "AX's server, the keeper, then the door"
    );
    assert_eq!(substrate["agentTeams"], text("growth"));
    assert_eq!(
        substrate["globalViewers"],
        text("system:serviceaccount:tenir-system:tenir-keeper"),
        "the keeper reads all of Agent Substrate's state"
    );
    assert_eq!(
        substrate["globalOwners"],
        text("system:serviceaccount:ax-system:ax-server")
    );
}

fn pool(plan: &tenir_keeper::plan::Plan) -> BTreeMap<String, Parameter> {
    plan.components
        .iter()
        .find(|c| c.component.name.as_str() == "tenir-workers")
        .expect("the worker pool is planned")
        .component
        .parameters
        .clone()
}

#[test]
fn an_agent_s_sessions_size_the_pool_beside_the_tasks_and_the_workers_drain() {
    let packs = Index::builtin().unwrap();
    let with = plan(
        &with_platform(agents_record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    );
    let mut tasks_only = with_platform(agents_record(), Vec::new());
    tasks_only
        .workloads
        .remove(&tenir_record::values::WorkloadRef::parse("growth/release-helper").unwrap());
    let without = plan(&tasks_only, &lab(), &packs, &inputs(true));
    let (with, without) = (pool(&with), pool(&without));
    let size = |p: &BTreeMap<String, Parameter>| match &p["size"] {
        Parameter::Number(n) => *n,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        size(&with),
        size(&without) + 10,
        "the agent's atOnce, 10, adds a worker for each session that may run at once"
    );
    assert_eq!(
        with["workerCpu"], without["workerCpu"],
        "a session of 500m fits the workers the tasks need"
    );
    assert_eq!(with["preStopSeconds"], text("150"));
    assert!(
        !without.contains_key("preStopSeconds"),
        "no agent, no hook: {without:?}"
    );
}

#[test]
fn a_task_only_record_plans_exactly_the_components_and_pins_it_always_did() {
    let packs = Index::builtin().unwrap();
    let plan = plan(
        &with_platform(record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    );
    let components: Vec<(String, String, Vec<String>, Phase)> = plan
        .components
        .iter()
        .map(|c| {
            (
                c.component.name.to_string(),
                c.component.version.clone(),
                c.component.parameters.keys().cloned().collect(),
                c.phase,
            )
        })
        .collect();
    let owned = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(
        components,
        [
            (
                "agent-substrate".to_owned(),
                "v1.0.1".to_owned(),
                owned(&["globalOwners", "routerIdentities", "tryAgain"]),
                Phase::Install
            ),
            (
                "tenir-workers".to_owned(),
                "v1.0.1".to_owned(),
                owned(&["size", "workerCpu", "workerMemory"]),
                Phase::Install
            ),
            (
                "ax".to_owned(),
                packs.get("ax").unwrap().pin.version().to_owned(),
                owned(&["storageClass", "tenirImage"]),
                Phase::Install
            ),
        ]
    );
    assert!(plan.blocked.is_empty());
}

/// The `agents` tree without its tasks.
fn agents_only() -> Snapshot {
    let mut record = with_platform(agents_record(), Vec::new());
    record
        .workloads
        .retain(|_, dir| dir.workload.workload_type == WorkloadType::Agent);
    assert_eq!(record.workloads.len(), 1);
    record
}

/// The components a plan installs, with their steps.
fn installs(plan: &tenir_keeper::plan::Plan) -> Vec<(String, Phase, Vec<String>)> {
    plan.components
        .iter()
        .map(|c| {
            (
                c.component.name.to_string(),
                c.phase,
                c.steps.iter().map(|s| s.id.clone()).collect(),
            )
        })
        .collect()
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(ToString::to_string).collect()
}

#[test]
fn an_agents_only_record_plans_no_ax() {
    let packs = Index::builtin().unwrap();
    let plan = plan(&agents_only(), &lab(), &packs, &inputs(true));
    assert_eq!(
        installs(&plan),
        [
            (
                "agent-substrate".to_owned(),
                Phase::Install,
                owned(&["installer-access", "install", "access-policy"])
            ),
            ("tenir-workers".to_owned(), Phase::Install, owned(&["pool"])),
            ("door".to_owned(), Phase::Install, owned(&["door"])),
        ],
        "Agent Substrate, the worker pool and the door, and no AX"
    );
    let substrate = &plan.components[0].component.parameters;
    assert_eq!(
        substrate["routerIdentities"],
        text(
            "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper,spiffe://cluster.local/ns/tenir-door/sa/door"
        ),
        "AX's server is not on the router's list of a platform with no AX"
    );
    assert_eq!(
        substrate["globalOwners"],
        text(""),
        "and owns nothing there"
    );
    assert_eq!(substrate["agentTeams"], text("growth"));
    assert_eq!(pool(&plan)["preStopSeconds"], text("150"));
    assert!(
        plan.components
            .iter()
            .all(|c| c.component.pack.as_str() != "ax"),
        "{:#?}",
        plan.components
    );
    assert_eq!(
        plan.components[2].component.reason,
        "Agents are served through the door."
    );
    assert!(
        plan.summary.iter().all(|l| !l.contains("AX's server")),
        "no AX server, in the words for ops either: {:#?}",
        plan.summary
    );
    assert!(
        plan.summary
            .iter()
            .any(|l| l.contains("lets the door reach every actor")),
        "{:#?}",
        plan.summary
    );
}

#[test]
fn a_record_with_both_installs_all_four_in_the_order_of_their_needs() {
    let packs = Index::builtin().unwrap();
    let plan = plan(
        &with_platform(agents_record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    );
    let names: Vec<String> = installs(&plan).into_iter().map(|(n, ..)| n).collect();
    assert_eq!(names, ["agent-substrate", "tenir-workers", "ax", "door"]);
}

const AX: &str = "spiffe://cluster.local/ns/ax-system/sa/ax-server";
const KEEPER: &str = "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper";
const DOOR: &str = "spiffe://cluster.local/ns/tenir-door/sa/door";

/// What a plan installs, as `platform.yaml` holds it once done.
fn components_of(plan: &tenir_keeper::plan::Plan) -> Vec<tenir_record::platform::Component> {
    plan.components
        .iter()
        .map(|c| c.component.clone())
        .collect()
}

/// A plan's settings changes: each component, the parameters it changes
/// with their new values and classes, and the steps that run again with
/// theirs.
type Changed = (String, Option<Parameter>, ChangeClass);
type Ran = (String, ChangeClass, UndoKind);
/// The plan's settings changes by component name: the order they open in
/// is asserted on its own (`grants_come_last_and_the_hook_goes_after_the_door`).
fn settings(plan: &tenir_keeper::plan::Plan) -> Vec<(String, Vec<Changed>, Vec<Ran>)> {
    let mut by_name: Vec<&tenir_keeper::plan::Settings> = plan.settings.iter().collect();
    by_name.sort_by(|a, b| a.component.name.cmp(&b.component.name));
    by_name
        .into_iter()
        .map(|s| {
            (
                s.component.name.to_string(),
                s.changes
                    .iter()
                    .map(|c| (c.parameter.clone(), c.to.clone(), c.class))
                    .collect(),
                s.steps
                    .iter()
                    .map(|step| (step.id.clone(), step.class, step.undo))
                    .collect(),
            )
        })
        .collect()
}

fn changed(parameter: &str, to: Option<Parameter>, class: ChangeClass) -> Changed {
    (parameter.to_owned(), to, class)
}

fn ran(step: &str, class: ChangeClass) -> Ran {
    (step.to_owned(), class, UndoKind::Revert)
}

/// The record with the plan's settings changes and components applied, as
/// once they have merged and their changes are done.
fn applied(mut record: Snapshot, plan: &tenir_keeper::plan::Plan) -> Snapshot {
    let mut platform: Platform = record.platforms[&lab()].clone();
    for done in plan
        .settings
        .iter()
        .map(|s| &s.component)
        .chain(plan.components.iter().map(|p| &p.component))
    {
        platform.components.retain(|c| c.name != done.name);
    }
    for s in &plan.settings {
        platform.components.push(s.component.clone());
    }
    for p in &plan.components {
        if p.phase != Phase::Remove {
            platform.components.push(p.component.clone());
        }
    }
    record.platforms.insert(lab(), platform);
    record
}

fn number(parameters: &BTreeMap<String, Parameter>, name: &str) -> i64 {
    match &parameters[name] {
        Parameter::Number(n) => *n,
        other => panic!("{name}: {other:?}"),
    }
}

/// The `agents` tree with its tasks alone.
fn tasks_only() -> Snapshot {
    let mut record = with_platform(agents_record(), Vec::new());
    record
        .workloads
        .retain(|_, dir| dir.workload.workload_type == WorkloadType::Task);
    record
}

#[test]
fn a_platform_with_tasks_gets_its_first_agent() {
    let packs = Index::builtin().unwrap();
    let built = components_of(&plan(&tasks_only(), &lab(), &packs, &inputs(true)));
    let record = with_platform(agents_record(), built);
    let wanted = plan(&record, &lab(), &packs, &inputs(true));
    // The door's install, and the settings it needs from what is there.
    assert_eq!(
        installs(&wanted),
        [("door".to_owned(), Phase::Install, owned(&["door"]))]
    );
    let fresh = plan(
        &with_platform(agents_record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    );
    assert_eq!(
        settings(&wanted),
        [
            (
                "agent-substrate".to_owned(),
                vec![
                    changed(
                        "routerIdentities",
                        Some(text(&format!("{AX},{KEEPER},{DOOR}"))),
                        ChangeClass::Reach
                    ),
                    changed(
                        "globalViewers",
                        Some(text("system:serviceaccount:tenir-system:tenir-keeper")),
                        ChangeClass::Reach
                    ),
                    changed("agentTeams", Some(text("growth")), ChangeClass::Reach),
                ],
                vec![
                    ran("install", ChangeClass::Reach),
                    ran("access-policy", ChangeClass::Reach)
                ],
            ),
            (
                "tenir-workers".to_owned(),
                vec![
                    changed(
                        "preStopSeconds",
                        Some(text("150")),
                        ChangeClass::PlatformUpgrade
                    ),
                    changed(
                        "size",
                        Some(Parameter::Number(number(&pool(&fresh), "size"))),
                        ChangeClass::Allocation
                    ),
                ],
                vec![ran("pool", ChangeClass::Allocation)],
            ),
        ],
        "the router lists the door, the team gets its atespace, the keeper views, and the pool drains and grows"
    );
    // What a platform built with the agent has, the one built before it
    // gets: the same parameters, and the rest as it was installed.
    for s in &wanted.settings {
        let with = fresh
            .components
            .iter()
            .find(|p| p.component.name == s.component.name)
            .unwrap();
        for c in &s.changes {
            assert_eq!(
                s.component.parameters.get(&c.parameter),
                with.component.parameters.get(&c.parameter),
                "{}",
                c.parameter
            );
        }
        assert_eq!(s.component.version, with.component.version);
    }
    let substrate = &settings_of(&wanted, "agent-substrate").component.parameters;
    assert_eq!(
        substrate["tryAgain"],
        Parameter::Flag(true),
        "what the install set stays"
    );
    for words in [
        "Its router lets the door reach every actor.",
        "Team growth gets an atespace of its own",
        "The keeper's account, system:serviceaccount:tenir-system:tenir-keeper, becomes a viewer of all of Agent Substrate",
        "Each worker holds SIGTERM back 150 seconds",
        "The worker pool goes from ",
    ] {
        assert!(
            wanted.summary.iter().any(|l| l.contains(words)),
            "{words:?} in {:#?}",
            wanted.summary
        );
    }
    // Once they have merged and the door is in, nothing is left to do.
    let again = plan(&applied(record, &wanted), &lab(), &packs, &inputs(true));
    assert!(
        again.is_empty(),
        "{:#?} {:#?}",
        again.components,
        again.settings
    );
}

#[test]
fn a_platform_with_agents_only_gets_its_first_task() {
    let packs = Index::builtin().unwrap();
    let built = components_of(&plan(&agents_only(), &lab(), &packs, &inputs(true)));
    let record = with_platform(agents_record(), built);
    let wanted = plan(&record, &lab(), &packs, &inputs(true));
    assert_eq!(
        installs(&wanted),
        [(
            "ax".to_owned(),
            Phase::Install,
            owned(&["database", "server"])
        )]
    );
    let all = settings(&wanted);
    assert_eq!(
        all[0],
        (
            "agent-substrate".to_owned(),
            vec![
                changed(
                    "routerIdentities",
                    Some(text(&format!("{AX},{KEEPER},{DOOR}"))),
                    ChangeClass::Reach
                ),
                changed(
                    "globalOwners",
                    Some(text("system:serviceaccount:ax-system:ax-server")),
                    ChangeClass::Reach
                ),
            ],
            vec![
                ran("install", ChangeClass::Reach),
                ran("access-policy", ChangeClass::Reach)
            ],
        ),
        "AX's server joins the router's list and owns Agent Substrate"
    );
    // The tasks' runs join the pool's sum.
    assert_eq!(all.len(), 2, "{all:#?}");
    let (name, changes, steps) = &all[1];
    assert_eq!(name, "tenir-workers");
    assert_eq!(changes[0].0, "size");
    assert!(
        changes
            .iter()
            .all(|(p, _, class)| p != "preStopSeconds" && *class == ChangeClass::Allocation),
        "{changes:#?}"
    );
    assert_eq!(steps, &[ran("pool", ChangeClass::Allocation)]);
    for words in [
        "Its router lets AX's server run commands in tasks that have debug on.",
        "AX's server becomes a global owner of Agent Substrate",
    ] {
        assert!(
            wanted.summary.iter().any(|l| l.contains(words)),
            "{words:?} in {:#?}",
            wanted.summary
        );
    }
    let again = plan(&applied(record, &wanted), &lab(), &packs, &inputs(true));
    assert!(
        again.is_empty(),
        "{:#?} {:#?}",
        again.components,
        again.settings
    );
}

#[test]
fn a_second_team_gets_its_first_agent() {
    let packs = Index::builtin().unwrap();
    let built = components_of(&plan(
        &with_platform(agents_record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    ));
    let mut record = with_platform(agents_record(), built);
    let helper = record.workloads
        [&tenir_record::values::WorkloadRef::parse("growth/release-helper").unwrap()]
        .clone();
    record.workloads.insert(
        tenir_record::values::WorkloadRef::parse("claims/helper").unwrap(),
        helper,
    );
    let wanted = plan(&record, &lab(), &packs, &inputs(true));
    assert!(wanted.components.is_empty(), "{:#?}", wanted.components);
    let all = settings(&wanted);
    assert_eq!(
        all[0],
        (
            "agent-substrate".to_owned(),
            vec![changed(
                "agentTeams",
                Some(text("claims,growth")),
                ChangeClass::Reach
            )],
            vec![ran("access-policy", ChangeClass::Reach)],
        ),
        "the team's atespace, with its session driver as editor, and nothing else"
    );
    assert_eq!(
        all[1],
        (
            "tenir-workers".to_owned(),
            vec![changed(
                "size",
                Some(Parameter::Number(
                    number(&pool_of(&record.platforms[&lab()]), "size") + 10
                )),
                ChangeClass::Allocation
            )],
            vec![ran("pool", ChangeClass::Allocation)],
        ),
        "the new agent's ten sessions"
    );
    assert!(
        wanted.summary.iter().any(|l| l.contains(
            "Team claims gets an atespace of its own, where its session driver, system:serviceaccount:tenir-runs-claims:session-driver, is the one editor"
        )),
        "{:#?}",
        wanted.summary
    );
}

#[test]
fn the_last_agent_retires() {
    let packs = Index::builtin().unwrap();
    let built = components_of(&plan(
        &with_platform(agents_record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    ));
    let mut record = with_platform(agents_record(), built);
    record
        .workloads
        .retain(|_, dir| dir.workload.workload_type == WorkloadType::Task);
    let wanted = plan(&record, &lab(), &packs, &inputs(true));
    // The door's removal is proposed, as the charter's rule for removals
    // says.
    assert_eq!(
        installs(&wanted),
        [("door".to_owned(), Phase::Remove, owned(&["door"]))]
    );
    let fresh = plan(&tasks_only(), &lab(), &packs, &inputs(true));
    let size_before = number(&pool_of(&record.platforms[&lab()]), "size");
    assert_eq!(
        settings(&wanted),
        [
            (
                "agent-substrate".to_owned(),
                vec![
                    changed(
                        "routerIdentities",
                        Some(text(&format!("{AX},{KEEPER}"))),
                        ChangeClass::Reach
                    ),
                    changed("globalViewers", None, ChangeClass::Reach),
                    changed("agentTeams", None, ChangeClass::Reach),
                ],
                vec![
                    ran("install", ChangeClass::Reach),
                    ran("access-policy", ChangeClass::Reach)
                ],
            ),
            (
                "tenir-workers".to_owned(),
                vec![changed(
                    "preStopSeconds",
                    None,
                    ChangeClass::PlatformUpgrade
                )],
                vec![ran("pool", ChangeClass::PlatformUpgrade)],
            ),
        ],
        "the door leaves the router's list, and the pool loses the hook and keeps its size, as main keeps a task platform's"
    );
    let hookless = settings_of(&wanted, "tenir-workers");
    assert!(
        !hookless.restarts && !hookless.pauses,
        "a hook taken out of the record stays on the Deployment, so no worker restarts"
    );
    // Once done, the platform holds what a task-only record gives, with the
    // pool at the size it had.
    let done = applied(record, &wanted);
    assert_eq!(
        number(&pool_of(&done.platforms[&lab()]), "size"),
        size_before
    );
    for c in &fresh.components {
        let found = done.platforms[&lab()]
            .component(c.component.name.as_str())
            .unwrap();
        let without_try = |p: &BTreeMap<String, Parameter>| {
            let mut p = p.clone();
            p.remove("tryAgain");
            for sized in ["size", "workerCpu", "workerMemory"] {
                p.remove(sized);
            }
            p
        };
        assert_eq!(
            without_try(&found.parameters),
            without_try(&c.component.parameters),
            "{}",
            c.component.name
        );
    }
    for words in [
        "Its router no longer lets the door reach any actor.",
        "no longer reads all of Agent Substrate",
        "Team growth's atespace stays as it is, with its access policy, which still names its session driver's account, system:serviceaccount:tenir-runs-growth:session-driver, as editor",
        "The pack renders no drain hook any more",
        "no worker restarts",
        "The door's removal comes after this change",
    ] {
        assert!(
            wanted.summary.iter().any(|l| l.contains(words)),
            "{words:?} in {:#?}",
            wanted.summary
        );
    }
    let again = plan(&done, &lab(), &packs, &inputs(true));
    assert!(
        again.is_empty(),
        "{:#?} {:#?}",
        again.components,
        again.settings
    );
}

/// The `agents` tree's platform once built with its agent, and its record
/// with the agent retired: a task-only record on a platform that still
/// carries an agent's settings.
fn retired() -> Snapshot {
    let packs = Index::builtin().unwrap();
    let built = components_of(&plan(
        &with_platform(agents_record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    ));
    let mut record = with_platform(agents_record(), built);
    record
        .workloads
        .retain(|_, dir| dir.workload.workload_type == WorkloadType::Task);
    record
}

#[test]
fn a_task_only_record_on_a_platform_with_an_agent_s_settings_only_takes_them_off() {
    let packs = Index::builtin().unwrap();
    let record = retired();
    let first = plan(&record, &lab(), &packs, &inputs(true));
    // Another task, whose runs would size the pool otherwise: the same
    // settings change, so a decline of it still holds, and no resize.
    let mut more = record.clone();
    let notes = tenir_record::values::WorkloadRef::parse("growth/release-notes").unwrap();
    let mut task = more.workloads[&notes].clone();
    task.workload.allocation.as_mut().unwrap().at_once += 3;
    more.workloads.insert(
        tenir_record::values::WorkloadRef::parse("growth/release-digest").unwrap(),
        task,
    );
    let second = plan(&more, &lab(), &packs, &inputs(true));
    let stems = |p: &tenir_keeper::plan::Plan| -> Vec<String> {
        p.settings.iter().map(|s| s.stem()).collect()
    };
    assert_eq!(stems(&first), stems(&second));
    assert_eq!(settings(&first), settings(&second));
    assert!(
        second
            .settings
            .iter()
            .flat_map(|s| &s.changes)
            .all(|c| !matches!(c.parameter.as_str(), "size" | "workerCpu" | "workerMemory")),
        "{:#?}",
        second.settings
    );
}

#[test]
fn a_settings_change_stands_for_its_values_before_and_after() {
    let packs = Index::builtin().unwrap();
    let record = retired();
    let wanted = plan(&record, &lab(), &packs, &inputs(true));
    let pool = settings_of(&wanted, "tenir-workers");
    assert!(
        pool.stem().starts_with("settings-tenir-workers-"),
        "{}",
        pool.stem()
    );
    assert_eq!(pool.branch("tenir/"), format!("tenir/{}", pool.stem()));
    // The same values asked from other ones are another change.
    let mut other = pool.clone();
    other.changes[0].from = Some(text("45"));
    assert_ne!(other.stem(), pool.stem());
    let mut same = pool.clone();
    same.component.reason = "Another reason.".into();
    assert_eq!(same.stem(), pool.stem());
}

#[test]
fn a_pool_change_that_restarts_workers_pauses_the_schedules_while_there_are_tasks() {
    let packs = Index::builtin().unwrap();
    // The first agent on a platform of tasks: a new hook rolls every worker.
    let built = components_of(&plan(&tasks_only(), &lab(), &packs, &inputs(true)));
    let record = with_platform(agents_record(), built);
    let first_agent = plan(&record, &lab(), &packs, &inputs(true));
    let pool = settings_of(&first_agent, "tenir-workers");
    assert!(pool.restarts && pool.pauses, "{pool:#?}");
    for words in [
        "Every worker restarts: the change is in the workers' pod template",
        "this pull request pauses every task's schedule, Tenir waits for the runs in flight to end",
        "No session runs on the workers yet",
    ] {
        assert!(
            first_agent.summary.iter().any(|l| l.contains(words)),
            "{words:?} in {:#?}",
            first_agent.summary
        );
    }
    // Agents alone: the same change rolls the workers, with no task to pause.
    let built = components_of(&plan(&agents_only(), &lab(), &packs, &inputs(true)));
    let mut record = with_platform(agents_only(), built);
    let helper = tenir_record::values::WorkloadRef::parse("growth/release-helper").unwrap();
    record
        .workloads
        .get_mut(&helper)
        .unwrap()
        .workload
        .allocation
        .as_mut()
        .unwrap()
        .memory = "4Gi".parse().unwrap();
    let bigger = plan(&record, &lab(), &packs, &inputs(true));
    let pool = settings_of(&bigger, "tenir-workers");
    assert!(
        pool.changes.iter().any(|c| c.parameter == "workerMemory"),
        "{pool:#?}"
    );
    assert!(pool.restarts && !pool.pauses, "{pool:#?}");
    assert!(
        bigger.summary.iter().any(|l| l.contains(
            "Sessions are not paused: each worker holds SIGTERM back while its team's session driver suspends the sessions on it"
        )),
        "{:#?}",
        bigger.summary
    );
    // A second team's agent only adds workers: nothing restarts.
    let built = components_of(&plan(
        &with_platform(agents_record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    ));
    let mut record = with_platform(agents_record(), built);
    let agent = record.workloads[&helper].clone();
    record.workloads.insert(
        tenir_record::values::WorkloadRef::parse("claims/helper").unwrap(),
        agent,
    );
    let grows = plan(&record, &lab(), &packs, &inputs(true));
    assert!(
        grows.settings.iter().all(|s| !s.restarts),
        "{:#?}",
        grows.settings
    );
    // Fewer sessions: the pool removes workers, which cuts their runs.
    let mut done = applied(record, &grows);
    done.workloads
        .remove(&tenir_record::values::WorkloadRef::parse("claims/helper").unwrap());
    let shrinks = plan(&done, &lab(), &packs, &inputs(true));
    let pool = shrinks
        .settings
        .iter()
        .find(|s| s.component.name.as_str() == "tenir-workers")
        .unwrap();
    assert!(pool.restarts && pool.pauses, "{pool:#?}");
    assert!(
        shrinks
            .summary
            .iter()
            .any(|l| l.contains("The pool has fewer workers")),
        "{:#?}",
        shrinks.summary
    );
}

#[test]
fn a_task_only_record_on_a_current_platform_plans_nothing() {
    let packs = Index::builtin().unwrap();
    // As a first build left it.
    for record in [with_platform(record(), Vec::new()), tasks_only()] {
        let built = components_of(&plan(&record, &lab(), &packs, &inputs(true)));
        let again = plan(&with_platform(record, built), &lab(), &packs, &inputs(true));
        assert!(
            again.is_empty(),
            "{:#?} {:#?}",
            again.components,
            again.settings
        );
        assert!(again.summary.is_empty(), "{:#?}", again.summary);
    }
    // Built with one task, before a second was accepted: the size the
    // tasks would give changes, and `main` plans nothing for it.
    let mut one = tasks_only();
    let first = tenir_record::values::WorkloadRef::parse("growth/release-notes").unwrap();
    one.workloads.retain(|w, _| *w == first);
    let built = components_of(&plan(&one, &lab(), &packs, &inputs(true)));
    let now = with_platform(tasks_only(), built);
    let fresh = plan(&tasks_only(), &lab(), &packs, &inputs(true));
    assert_ne!(
        number(&pool_of(&now.platforms[&lab()]), "size"),
        number(&pool(&fresh), "size"),
        "the tasks accepted since the build size the pool otherwise"
    );
    let again = plan(&now, &lab(), &packs, &inputs(true));
    assert!(
        again.is_empty(),
        "{:#?} {:#?}",
        again.components,
        again.settings
    );
}

/// The worker pool's parameters in `platform.yaml`.
fn pool_of(platform: &Platform) -> BTreeMap<String, Parameter> {
    platform
        .component("tenir-workers")
        .expect("the worker pool is installed")
        .parameters
        .clone()
}

#[test]
fn the_last_agent_takes_the_door_with_it_and_the_last_task_takes_ax() {
    let packs = Index::builtin().unwrap();
    let all = plan(
        &with_platform(agents_record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    );
    let components: Vec<_> = all.components.iter().map(|c| c.component.clone()).collect();
    // The agent retires: the door goes, and the rest stays.
    let mut tasks = with_platform(agents_record(), components.clone());
    tasks
        .workloads
        .retain(|_, dir| dir.workload.workload_type == WorkloadType::Task);
    let plan_tasks = plan(&tasks, &lab(), &packs, &inputs(true));
    assert_eq!(
        installs(&plan_tasks),
        [("door".to_owned(), Phase::Remove, owned(&["door"]))]
    );
    // The tasks retire: AX goes, and the door stays.
    let mut agents = with_platform(agents_record(), components.clone());
    agents
        .workloads
        .retain(|_, dir| dir.workload.workload_type == WorkloadType::Agent);
    let plan_agents = plan(&agents, &lab(), &packs, &inputs(true));
    assert_eq!(
        installs(&plan_agents),
        [("ax".to_owned(), Phase::Remove, owned(&["remove"]))]
    );
    // Neither: all four go, in the reverse of their install.
    let mut none = with_platform(agents_record(), components);
    none.workloads.clear();
    let plan_none = plan(&none, &lab(), &packs, &inputs(true));
    let order: Vec<String> = installs(&plan_none).into_iter().map(|(n, ..)| n).collect();
    assert_eq!(order, ["ax", "door", "tenir-workers", "agent-substrate"]);
    assert!(
        plan_none
            .components
            .iter()
            .all(|c| c.phase == Phase::Remove)
    );
}

/// Every workload retires. At this release's version, Agent Substrate's
/// settings change takes the door off the router's list before the door's
/// removal. At an older version, held there by a pin or not, this release
/// cannot render that change: the plan opens none, and says that the door's
/// removal waits and why. Under a change of its own, the removal waits for
/// that change, and the settings change comes once it ends.
#[test]
fn when_every_workload_retires_the_door_s_removal_says_what_holds_the_router_s_list() {
    use tenir_record::charter::Pin;
    use tenir_record::platform::InChange;
    use tenir_record::values::Date;
    let packs = Index::builtin().unwrap();
    let release = packs
        .get("agent-substrate")
        .unwrap()
        .pin
        .version()
        .to_owned();
    assert_eq!(release, "v1.0.1");
    let built: Vec<_> = plan(
        &with_platform(agents_record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    )
    .components
    .iter()
    .map(|c| c.component.clone())
    .collect();
    let gone = |built: Vec<tenir_record::platform::Component>| {
        let mut record = with_platform(agents_record(), built);
        record.workloads.clear();
        record
    };
    let settings_of = |plan: &tenir_keeper::plan::Plan| -> Vec<String> {
        plan.settings
            .iter()
            .map(|s| s.component.name.to_string())
            .collect()
    };
    let removed = |plan: &tenir_keeper::plan::Plan| -> Vec<String> {
        plan.components
            .iter()
            .filter(|c| c.phase == Phase::Remove)
            .map(|c| c.component.name.to_string())
            .collect()
    };

    // At this release's version: the settings change, and nothing waits.
    let current = plan(&gone(built.clone()), &lab(), &packs, &inputs(true));
    assert_eq!(settings_of(&current), ["agent-substrate"]);
    assert!(current.blocked.is_empty(), "{:?}", current.blocked);

    // At an older version: no settings change, and the plan says why.
    let mut older = built.clone();
    substrate_at(&mut older, "v1.0.0");
    let at_older = plan(&gone(older.clone()), &lab(), &packs, &inputs(true));
    assert!(at_older.settings.is_empty(), "{:#?}", at_older.settings);
    assert_eq!(
        removed(&at_older),
        ["ax", "door", "tenir-workers", "agent-substrate"]
    );
    assert_eq!(
        at_older.blocked,
        [
            "The door's removal waits: agent-substrate is at v1.0.0, and this release changes its settings only at v1.0.1, so the router's list in the record keeps the door; nothing of the door goes while the router lists it, and the router's hour does not run"
        ]
    );

    // Held there by the charter's pin: the words name the pin.
    let mut pinned = gone(older.clone());
    pinned.charters.get_mut(&lab()).unwrap().pins = vec![Pin {
        component: Name::new("agent-substrate").unwrap(),
        version: "v1.0.0".into(),
        until: Some(Date::parse("2027-01-31").unwrap()),
        reason: None,
    }];
    let today = Inputs {
        today: Some("2026-12-10".into()),
        ..inputs(true)
    };
    let held = plan(&pinned, &lab(), &packs, &today);
    assert!(held.settings.is_empty(), "{:#?}", held.settings);
    assert_eq!(
        held.blocked,
        [
            "The door's removal waits: agent-substrate is at v1.0.0, where the charter's pin at v1.0.0 until 2027-01-31 holds it, and this release changes its settings only at v1.0.1, so the router's list in the record keeps the door; nothing of the door goes while the router lists it, and the router's hour does not run"
        ]
    );

    // Under its own change: the removal waits for it, and Agent Substrate
    // is not proposed for removal while it moves.
    let mut moving = older;
    let substrate = moving
        .iter_mut()
        .find(|c| c.name.as_str() == "agent-substrate")
        .unwrap();
    substrate.change = Some(InChange {
        phase: Phase::Upgrade,
        target: Some(release.clone()),
        step: Name::new("installer").unwrap(),
        entry: tenir_record::Id::new("upgrade-agent-substrate-v1-0-1").unwrap(),
        paused: false,
        wrapped: BTreeMap::new(),
        switched: false,
        from: None,
        rerun: false,
    });
    let under_change = plan(&gone(moving), &lab(), &packs, &inputs(true));
    assert!(
        under_change.settings.is_empty(),
        "{:#?}",
        under_change.settings
    );
    assert_eq!(removed(&under_change), ["ax", "door", "tenir-workers"]);
    assert_eq!(
        under_change.blocked,
        [
            "The door's removal waits: agent-substrate's upgrade to v1.0.1 is under way, at its installer step, and comes first; the router's hour does not run until a settings change has taken the door off the router's list"
        ]
    );
}

#[test]
fn a_platform_that_has_what_its_workloads_need_gives_an_empty_plan_with_agents_too() {
    let packs = Index::builtin().unwrap();
    for record in [agents_only(), with_platform(agents_record(), Vec::new())] {
        let full = plan(&record, &lab(), &packs, &inputs(true));
        let components: Vec<_> = full
            .components
            .iter()
            .map(|c| c.component.clone())
            .collect();
        let mut fits = record.clone();
        let mut platform: Platform = fits.platforms[&lab()].clone();
        platform.components = components;
        fits.platforms.insert(lab(), platform);
        let again = plan(&fits, &lab(), &packs, &inputs(true));
        assert!(again.is_empty(), "{:#?}", again.components);
    }
}

#[test]
fn a_declared_agent_does_not_count() {
    let packs = Index::builtin().unwrap();
    let mut record = with_platform(agents_record(), Vec::new());
    let dir = record
        .workloads
        .get_mut(&tenir_record::values::WorkloadRef::parse("growth/release-helper").unwrap())
        .unwrap();
    // Declared: no longer more than a declaration.
    dir.workload.allocation = None;
    dir.scenarios.clear();
    let plan = plan(&record, &lab(), &packs, &inputs(true));
    let substrate = &plan
        .components
        .iter()
        .find(|c| c.component.name.as_str() == "agent-substrate")
        .unwrap()
        .component;
    assert!(!substrate.parameters.contains_key("agentTeams"));
    assert!(!substrate.parameters.contains_key("globalViewers"));
    assert_eq!(
        substrate.parameters["routerIdentities"],
        text(
            "spiffe://cluster.local/ns/ax-system/sa/ax-server,spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper"
        )
    );
}

#[test]
fn without_a_gitops_engine_argo_cd_comes_first() {
    let packs = Index::builtin().unwrap();
    let plan = plan(
        &with_platform(record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(false),
    );
    assert_eq!(plan.components[0].component.name.as_str(), "argo-cd");
}

#[test]
fn a_platform_that_fits_gives_an_empty_plan() {
    let packs = Index::builtin().unwrap();
    let full = plan(
        &with_platform(record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    );
    let built: Vec<_> = full
        .components
        .iter()
        .map(|c| c.component.clone())
        .collect();
    let again = plan(
        &with_platform(record(), built),
        &lab(),
        &packs,
        &inputs(true),
    );
    assert!(again.is_empty(), "{:#?}", again.components);
}

#[test]
fn an_older_ax_is_an_upgrade() {
    let packs = Index::builtin().unwrap();
    let full = plan(
        &with_platform(record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    );
    let mut built: Vec<_> = full
        .components
        .iter()
        .map(|c| c.component.clone())
        .collect();
    built[2].version = "68877621f9e2".into();
    let again = plan(
        &with_platform(record(), built),
        &lab(),
        &packs,
        &inputs(true),
    );
    assert_eq!(again.components.len(), 1);
    assert_eq!(again.components[0].phase, Phase::Upgrade);
    // The upgrade's order, each step a platform upgrade. The runs end, then
    // the database is backed up before the database or the server moves,
    // and from the backup on a restore undoes each step.
    let planned: Vec<(String, ChangeClass, UndoKind)> = again.components[0]
        .steps
        .iter()
        .map(|s| (s.id.clone(), s.class, s.undo))
        .collect();
    let expected: Vec<(String, ChangeClass, UndoKind)> = [
        ("pause", UndoKind::Revert),
        ("backup-database", UndoKind::Restore),
        ("database", UndoKind::Restore),
        ("server", UndoKind::Restore),
        ("wrap", UndoKind::Restore),
        ("objects", UndoKind::Restore),
        ("prove", UndoKind::Restore),
        ("switch", UndoKind::Restore),
        ("clean", UndoKind::Restore),
    ]
    .iter()
    .map(|(id, undo)| (id.to_string(), ChangeClass::PlatformUpgrade, *undo))
    .collect();
    assert_eq!(planned, expected);
}

#[test]
fn an_older_substrate_moves_in_upstream_s_order() {
    let packs = Index::builtin().unwrap();
    let full = plan(
        &with_platform(record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    );
    let mut built: Vec<_> = full
        .components
        .iter()
        .map(|c| c.component.clone())
        .collect();
    let substrate = built
        .iter_mut()
        .find(|c| c.name.as_str() == "agent-substrate")
        .unwrap();
    substrate.version = "v0.9.3".into();
    let minor = plan(
        &with_platform(record(), built.clone()),
        &lab(),
        &packs,
        &inputs(true),
    );
    let ids = |plan: &tenir_keeper::plan::Plan| {
        plan.components
            .iter()
            .find(|c| c.component.name.as_str() == "agent-substrate")
            .map(|c| {
                c.steps
                    .iter()
                    .map(|s| (s.id.clone(), s.undo))
                    .collect::<Vec<_>>()
            })
            .unwrap()
    };
    let restore = UndoKind::Restore;
    let revert = UndoKind::Revert;
    let upstream = [
        ("certificates", restore),
        ("node-agent", restore),
        ("pause", revert),
        ("worker-pools", restore),
        ("backup", restore),
        ("api-server", restore),
        ("controller", restore),
        ("network", restore),
        ("sandbox-config", restore),
        ("rest", restore),
        ("installer", restore),
    ]
    .map(|(id, undo)| (id.to_owned(), undo));
    assert_eq!(ids(&minor), upstream);

    // A patch release, the move of this release, backs the database up too.
    let packs_at = packs.get("agent-substrate").unwrap().pin.version();
    assert_eq!(packs_at, "v1.0.1");
    substrate_at(&mut built, "v1.0.0");
    let patch = plan(
        &with_platform(record(), built),
        &lab(),
        &packs,
        &inputs(true),
    );
    assert_eq!(ids(&patch), upstream);
}

fn substrate_at(built: &mut [tenir_record::platform::Component], version: &str) {
    if let Some(c) = built
        .iter_mut()
        .find(|c| c.name.as_str() == "agent-substrate")
    {
        c.version = version.into();
    }
}

#[test]
fn argo_cd_comes_first_unless_the_charter_reuses_an_engine() {
    let packs = Index::builtin().unwrap();
    let empty = with_platform(record(), Vec::new());
    let first = plan(&empty, &lab(), &packs, &inputs(false));
    assert_eq!(first.components[0].component.name.as_str(), "argo-cd");
    let mut reusing = empty.clone();
    reusing.charters.get_mut(&lab()).unwrap().must_reuse.gitops =
        Some(tenir_record::charter::GitOps::ArgoCd);
    let reused = plan(&reusing, &lab(), &packs, &inputs(false));
    assert!(
        reused
            .components
            .iter()
            .all(|c| c.component.name.as_str() != "argo-cd"),
        "{:?}",
        steps(&reused)
    );
}

#[test]
fn the_first_accepted_task_builds_the_platform_and_a_charter_alone_does_not() {
    let packs = Index::builtin().unwrap();
    let mut empty = with_platform(record(), Vec::new());
    empty.workloads.clear();
    assert!(plan(&empty, &lab(), &packs, &inputs(true)).is_empty());
    let accepted = with_platform(record(), Vec::new());
    assert!(!plan(&accepted, &lab(), &packs, &inputs(true)).is_empty());
}

#[test]
fn a_pin_holds_a_component_until_it_expires() {
    use tenir_record::charter::Pin;
    use tenir_record::values::Date;
    let packs = Index::builtin().unwrap();
    let full = plan(
        &with_platform(record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    );
    let mut built: Vec<_> = full
        .components
        .iter()
        .map(|c| c.component.clone())
        .collect();
    let ax = built.iter().position(|c| c.name.as_str() == "ax").unwrap();
    built[ax].version = "68877621f9e2".into();
    let pinned = |version: &str, until: &str| {
        let mut record = with_platform(record(), built.clone());
        record.charters.get_mut(&lab()).unwrap().pins = vec![Pin {
            component: Name::new("ax").unwrap(),
            version: version.into(),
            until: Some(Date::parse(until).unwrap()),
            reason: Some("stay on the commit the suite proved".into()),
        }];
        record
    };
    let today = Inputs {
        today: Some("2026-11-20".into()),
        ..inputs(true)
    };

    // Held at the older commit: no upgrade, and the plan says why.
    let held = plan(
        &pinned("68877621f9e2", "2027-01-31"),
        &lab(),
        &packs,
        &today,
    );
    assert!(held.components.is_empty(), "{:#?}", held.components);
    assert_eq!(
        held.blocked,
        [
            "ax stays at 68877621f9e2 by the charter's pin at 68877621f9e2 until 2027-01-31: stay on the commit the suite proved; this release carries 28c414720e32"
        ]
    );
    // The pin has run out: the upgrade goes ahead.
    let expired = plan(
        &pinned("68877621f9e2", "2026-11-01"),
        &lab(),
        &packs,
        &today,
    );
    assert_eq!(expired.components.len(), 1);
    assert_eq!(expired.components[0].phase, Phase::Upgrade);
    assert!(expired.blocked.is_empty());
    // A pin at this release's version lets it move, and is noted.
    let at_release = plan(
        &pinned("28c414720e32", "2027-01-31"),
        &lab(),
        &packs,
        &today,
    );
    assert_eq!(at_release.components.len(), 1);
    let note = at_release.components[0].component.pin.as_ref().unwrap();
    assert_eq!(note.version, "28c414720e32");
}

#[test]
fn when_the_last_workload_is_gone_the_platform_s_components_are_proposed_for_removal() {
    let packs = Index::builtin().unwrap();
    let built: Vec<_> = plan(
        &with_platform(record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(false),
    )
    .components
    .iter()
    .map(|c| c.component.clone())
    .collect();
    let mut gone = with_platform(record(), built);
    gone.workloads.clear();
    let removal = plan(&gone, &lab(), &packs, &inputs(false));
    let names: Vec<(String, Phase)> = removal
        .components
        .iter()
        .map(|c| (c.component.name.to_string(), c.phase))
        .collect();
    assert_eq!(
        names,
        [
            ("ax".to_owned(), Phase::Remove),
            ("tenir-workers".to_owned(), Phase::Remove),
            ("agent-substrate".to_owned(), Phase::Remove),
        ],
        "Argo CD stays: it applies the record"
    );
    assert!(
        removal.components.iter().all(|c| c
            .steps
            .iter()
            .all(|s| s.class == tenir_record::ChangeClass::PlatformRemove)),
        "under the charter's rule for removals"
    );
}

#[test]
fn a_pack_ops_set_the_keeper_up_to_carry_is_planned_with_the_others() {
    let packs = Index::builtin_with([
        (
            "extra/pack.yaml".to_owned(),
            "kind: Pack\nname: extra\npin: { release: v0.0.1 }\nsteps:\n  install:\n    - { id: thing, class: platform-install, undo: revert, renders: [thing.yaml] }\n".to_owned(),
        ),
        (
            "extra/templates/thing.yaml".to_owned(),
            "apiVersion: v1\nkind: ConfigMap\nmetadata: { name: thing, namespace: tenir-system }\n".to_owned(),
        ),
    ])
    .unwrap();
    let mut wanted = inputs(true);
    wanted.also = vec!["extra".into()];
    let without = plan(&record(), &lab(), &packs, &inputs(true));
    let with = plan(&record(), &lab(), &packs, &wanted);
    let mut expected = steps(&without);
    expected.push(("extra".to_owned(), vec!["thing".to_owned()]));
    let mut planned = steps(&with);
    expected.sort();
    planned.sort();
    assert_eq!(planned, expected);
    let extra = with
        .components
        .iter()
        .find(|c| c.component.name.as_str() == "extra")
        .unwrap();
    assert_eq!(extra.phase, Phase::Install);
    assert_eq!(extra.component.reason, "Ops set the keeper up to carry it.");
}

#[test]
fn tenir_itself_keeps_the_keeper_s_registry_endpoints() {
    // Once the record holds Tenir's own component, the keeper renders its
    // Deployment: the registry endpoints it was installed with stay in its
    // settings.
    let packs = Index::builtin().unwrap();
    let mut keeping = inputs(true);
    keeping.also = vec!["tenir".into()];
    keeping.registry_read = true;
    keeping.registry_endpoints = vec![
        "localhost:5001=http://kind-registry:5000".into(),
        "registry.lab=https://registry.lab.internal".into(),
    ];
    let plan = plan(
        &with_platform(record(), Vec::new()),
        &lab(),
        &packs,
        &keeping,
    );
    let tenir = plan
        .components
        .iter()
        .find(|c| c.component.name.as_str() == "tenir")
        .expect("Tenir in the plan");
    let parameters = &tenir.component.parameters;
    assert_eq!(
        parameters["registryRead"],
        Parameter::Text("required".into())
    );
    assert_eq!(
        parameters["registryEndpoints"],
        Parameter::Text(
            "localhost:5001=http://kind-registry:5000,registry.lab=https://registry.lab.internal"
                .into()
        )
    );
}

/// A charter that names its Secrets under `registry` has the keeper read
/// with them already, so Tenir's component carries no `registryRead`; and
/// pack images are copied only into a mirror the charter names.
#[test]
fn a_charter_that_names_its_registry_secrets_needs_no_registry_read_and_copies_only_to_a_mirror() {
    let packs = Index::builtin().unwrap();
    let mut keeping = inputs(true);
    keeping.also = vec!["tenir".into()];
    keeping.registry_read = true;
    let named = |block: &str| {
        let mut record = with_platform(record(), Vec::new());
        let charter = record.charters.get_mut(&lab()).unwrap();
        charter.must_reuse.registry = None;
        charter.registry = Some(serde_saphyr::from_str(block).unwrap());
        plan(&record, &lab(), &packs, &keeping)
    };
    let tenir = |plan: &tenir_keeper::plan::Plan| {
        plan.components
            .iter()
            .find(|c| c.component.name.as_str() == "tenir")
            .expect("Tenir in the plan")
            .component
            .parameters
            .clone()
    };

    let wraps_only = named("{ wraps: ghcr.io/acme/agents, pushSecret: acme-registry-push }");
    assert!(!tenir(&wraps_only).contains_key("registryRead"));
    assert!(
        wraps_only.copies.is_empty(),
        "nothing to copy without a mirror: {:#?}",
        wraps_only.copies
    );

    let mirrored = named(
        "{ wraps: ghcr.io/acme/agents, mirror: registry.acme.internal/mirror, pushSecret: acme-registry-push }",
    );
    assert!(!mirrored.copies.is_empty());
    assert!(
        mirrored
            .copies
            .iter()
            .all(|c| c.to.starts_with("registry.acme.internal/mirror/")),
        "{:#?}",
        mirrored.copies
    );
}

#[test]
fn the_charter_s_snapshot_storage_fills_agent_substrate_s_parameters() {
    let packs = Index::builtin().unwrap();
    let substrate = |record: &Snapshot| {
        plan(record, &lab(), &packs, &inputs(true))
            .components
            .into_iter()
            .find(|c| c.component.name.as_str() == "agent-substrate")
            .unwrap()
            .component
            .parameters
    };
    let without = substrate(&with_platform(record(), Vec::new()));
    assert!(
        without.keys().all(|k| !k.starts_with("snapshot")),
        "no snapshot parameters without the charter's entry: {without:?}"
    );

    let mut with = with_platform(record(), Vec::new());
    let charter = with.charters.get_mut(&lab()).unwrap();
    charter.snapshot_storage = Some(
        serde_saphyr::from_str(
            "{ endpoint: 'https://fsn1.your-objectstorage.com', bucket: acme-ate-snapshots }",
        )
        .unwrap(),
    );
    let parameters = substrate(&with);
    let text = |s: &str| Parameter::Text(s.into());
    assert_eq!(
        parameters["snapshotEndpoint"],
        text("https://fsn1.your-objectstorage.com")
    );
    assert_eq!(parameters["snapshotBucket"], text("acme-ate-snapshots"));
    assert_eq!(
        parameters["snapshotRegion"],
        text("us-east-1"),
        "the region stores without regions accept"
    );
    assert!(!parameters.contains_key("snapshotSettings"));

    // Agent Substrate's own settings pass on as they are written, with the
    // plugin's environment and the Secret ops made.
    let mut with = with_platform(record(), Vec::new());
    let charter = with.charters.get_mut(&lab()).unwrap();
    charter.snapshot_storage = Some(
        serde_saphyr::from_str(
            "{ settings: { storage.snapshotLocation: 's3://acme/', storage.bucketName: acme }, plugin: { ATE_STORAGE_BACKEND: s3 }, secret: acme-keys }",
        )
        .unwrap(),
    );
    let parameters = substrate(&with);
    let map = |pairs: &[(&str, &str)]| {
        Parameter::Map(
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        )
    };
    assert_eq!(
        parameters["snapshotSettings"],
        map(&[
            ("storage.bucketName", "acme"),
            ("storage.snapshotLocation", "s3://acme/")
        ])
    );
    assert_eq!(
        parameters["snapshotPlugin"],
        map(&[("ATE_STORAGE_BACKEND", "s3")])
    );
    assert_eq!(parameters["snapshotSecret"], text("acme-keys"));
    assert!(!parameters.contains_key("snapshotBucket"));

    // On GCS, the settings alone: no environment and no Secret.
    let charter = with.charters.get_mut(&lab()).unwrap();
    charter.snapshot_storage = Some(
        serde_saphyr::from_str("{ settings: { storage.snapshotLocation: 'gs://acme/' } }").unwrap(),
    );
    let parameters = substrate(&with);
    assert!(parameters.contains_key("snapshotSettings"));
    assert!(!parameters.contains_key("snapshotPlugin"));
    assert!(!parameters.contains_key("snapshotSecret"));
}

#[test]
fn the_charter_s_image_credential_provider_fills_agent_substrate_s_parameters() {
    let packs = Index::builtin().unwrap();
    let substrate = |record: &Snapshot| {
        plan(record, &lab(), &packs, &inputs(true))
            .components
            .into_iter()
            .find(|c| c.component.name.as_str() == "agent-substrate")
            .unwrap()
            .component
            .parameters
    };
    let mut with = with_platform(record(), Vec::new());
    let without = substrate(&with);
    assert!(
        without
            .keys()
            .all(|k| !k.starts_with("imageCredentialProvider")),
        "the pack's defaults without the charter's entry: {without:?}"
    );

    let charter = with.charters.get_mut(&lab()).unwrap();
    charter.image_credential_provider = Some(
        serde_saphyr::from_str("{ config: /etc/kubelet/providers.yaml, binDir: /opt/bin }")
            .unwrap(),
    );
    let parameters = substrate(&with);
    let text = |s: &str| Parameter::Text(s.into());
    assert_eq!(
        parameters["imageCredentialProviderConfig"],
        text("/etc/kubelet/providers.yaml")
    );
    assert_eq!(
        parameters["imageCredentialProviderBinDir"],
        text("/opt/bin")
    );
}

/// The charter's database volume fills Agent Substrate's parameters on a
/// new install. The installer makes the volume once, so an upgrade keeps it
/// as the platform was installed, whatever the charter says now.
#[test]
fn the_charter_s_database_volume_fills_a_new_install_and_an_upgrade_keeps_it() {
    let packs = Index::builtin().unwrap();
    let substrate = |record: &Snapshot| {
        plan(record, &lab(), &packs, &inputs(true))
            .components
            .into_iter()
            .find(|c| c.component.name.as_str() == "agent-substrate")
            .unwrap()
            .component
            .parameters
    };
    let text = |s: &str| Parameter::Text(s.into());
    let with_volume = |mut record: Snapshot, volume: &str| {
        record.charters.get_mut(&lab()).unwrap().database_volume =
            Some(serde_saphyr::from_str(volume).unwrap());
        record
    };

    let without = substrate(&with_platform(record(), Vec::new()));
    assert!(
        !without.contains_key("databaseVolumeSize")
            && !without.contains_key("databaseStorageClass"),
        "the pack's defaults without the charter's entry: {without:?}"
    );
    let new = substrate(&with_volume(
        with_platform(record(), Vec::new()),
        "{ size: 100Gi, storageClass: standard-rwo }",
    ));
    assert_eq!(new["databaseVolumeSize"], text("100Gi"));
    assert_eq!(new["databaseStorageClass"], text("standard-rwo"));
    let size_alone = substrate(&with_volume(
        with_platform(record(), Vec::new()),
        "{ size: 100Gi }",
    ));
    assert!(!size_alone.contains_key("databaseStorageClass"));

    // Installed with 100Gi; the charter now asks for 200Gi of another class.
    let built = |parameters: &[(&str, &str)]| {
        let full = plan(
            &with_platform(record(), Vec::new()),
            &lab(),
            &packs,
            &inputs(true),
        );
        let mut built: Vec<_> = full
            .components
            .iter()
            .map(|c| c.component.clone())
            .collect();
        let substrate = built
            .iter_mut()
            .find(|c| c.name.as_str() == "agent-substrate")
            .unwrap();
        substrate.version = "v0.9.3".into();
        for (name, value) in parameters {
            substrate.parameters.insert((*name).into(), text(value));
        }
        built
    };
    let changed = "{ size: 200Gi, storageClass: premium-rwo }";
    let upgrade = substrate(&with_volume(
        with_platform(record(), built(&[("databaseVolumeSize", "100Gi")])),
        changed,
    ));
    assert_eq!(upgrade["databaseVolumeSize"], text("100Gi"));
    assert!(
        !upgrade.contains_key("databaseStorageClass"),
        "installed from the default class: {upgrade:?}"
    );
    // A platform installed before the charter named a volume keeps 500Gi.
    let older = substrate(&with_volume(with_platform(record(), built(&[])), changed));
    assert!(
        !older.contains_key("databaseVolumeSize") && !older.contains_key("databaseStorageClass"),
        "{older:?}"
    );
}

#[test]
fn an_upgrade_keeps_what_ops_set_and_nothing_fills() {
    let packs = Index::builtin().unwrap();
    let full = plan(
        &with_platform(record(), Vec::new()),
        &lab(),
        &packs,
        &inputs(true),
    );
    let mut built: Vec<_> = full
        .components
        .iter()
        .map(|c| c.component.clone())
        .collect();
    let substrate = built
        .iter_mut()
        .find(|c| c.name.as_str() == "agent-substrate")
        .unwrap();
    substrate.version = "v0.9.3".into();
    let text = |s: &str| Parameter::Text(s.into());
    substrate.parameters.insert(
        "imageCredentialProviderConfig".into(),
        text("/etc/srv/kubernetes/cri_auth_config.yaml"),
    );
    // A parameter the charter fills does not outlive the charter's entry.
    substrate
        .parameters
        .insert("snapshotBucket".into(), text("gone"));
    let upgrade = plan(
        &with_platform(record(), built),
        &lab(),
        &packs,
        &inputs(true),
    );
    let parameters = &upgrade
        .components
        .iter()
        .find(|c| c.component.name.as_str() == "agent-substrate")
        .unwrap()
        .component
        .parameters;
    assert_eq!(
        parameters["imageCredentialProviderConfig"],
        text("/etc/srv/kubernetes/cri_auth_config.yaml")
    );
    assert!(!parameters.contains_key("snapshotBucket"));
}

/// A new install's Job may be tried again. A platform installed without it
/// is not planned anything, so its Job stays as it is, and an upgrade, in
/// which the new API server's first start changes the database, drops it.
#[test]
fn only_a_new_install_is_tried_again() {
    let packs = Index::builtin().unwrap();
    let planned = |built| {
        plan(
            &with_platform(record(), built),
            &lab(),
            &packs,
            &inputs(true),
        )
    };
    let mut built: Vec<_> = planned(Vec::new())
        .components
        .iter()
        .map(|c| c.component.clone())
        .collect();
    for component in &built {
        let want = (component.name.as_str() == "agent-substrate").then_some(Parameter::Flag(true));
        assert_eq!(
            component.parameters.get("tryAgain"),
            want.as_ref(),
            "{}",
            component.name
        );
    }
    let mut older = built.clone();
    for component in &mut older {
        component.parameters.remove("tryAgain");
    }
    let again = planned(older);
    assert!(again.is_empty(), "{:#?}", again.components);
    let substrate = built
        .iter_mut()
        .find(|c| c.name.as_str() == "agent-substrate")
        .unwrap();
    substrate.version = "v0.9.3".into();
    let upgrade = planned(built);
    assert_eq!(upgrade.components[0].phase, Phase::Upgrade);
    assert!(
        !upgrade.components[0]
            .component
            .parameters
            .contains_key("tryAgain")
    );
}

/// The settings change of `component` in `plan`.
fn settings_of<'p>(
    plan: &'p tenir_keeper::plan::Plan,
    component: &str,
) -> &'p tenir_keeper::plan::Settings {
    plan.settings
        .iter()
        .find(|s| s.component.name.as_str() == component)
        .unwrap_or_else(|| panic!("{component}'s settings in {:#?}", plan.settings))
}

/// Grants come last: on the first agent the pool's change
/// comes before Agent Substrate's, so a decline of the pool's has granted
/// nothing; when the last agent retires, Agent Substrate's comes first, and
/// the pool loses its hook only after the door's removal.
#[test]
fn grants_come_last_and_the_hook_goes_after_the_door() {
    let packs = Index::builtin().unwrap();
    let names = |plan: &tenir_keeper::plan::Plan| -> Vec<String> {
        plan.settings
            .iter()
            .map(|s| s.component.name.to_string())
            .collect()
    };
    let built = components_of(&plan(&tasks_only(), &lab(), &packs, &inputs(true)));
    let first_agent = plan(
        &with_platform(agents_record(), built),
        &lab(),
        &packs,
        &inputs(true),
    );
    assert_eq!(names(&first_agent), ["tenir-workers", "agent-substrate"]);
    assert!(
        first_agent
            .settings
            .iter()
            .all(|s| tenir_keeper::plan::goes_now(s, &first_agent))
    );
    let retired = plan(&retired(), &lab(), &packs, &inputs(true));
    assert_eq!(names(&retired), ["agent-substrate", "tenir-workers"]);
    let pool = settings_of(&retired, "tenir-workers");
    assert!(pool.after_removals);
    assert!(
        !tenir_keeper::plan::goes_now(pool, &retired),
        "the door goes first"
    );
    assert!(tenir_keeper::plan::goes_now(
        settings_of(&retired, "agent-substrate"),
        &retired
    ));
}

/// An open declaration sizes no pool and installs no platform: the planner
/// reads the record, which holds no declaration, and a trial's entry on the
/// platform runs its one session in the room the pool keeps for drafts,
/// whatever its allocation says. So a trial's entry of 32 CPU and 500
/// sessions at once leaves the plan as it is without it.
#[test]
fn a_trial_s_entry_changes_nothing_of_the_plan() {
    let packs = Index::builtin().unwrap();
    let record = agents_only();
    let without = plan(&record, &lab(), &packs, &inputs(true));
    let mut tried = record.clone();
    let (accepted, dir) = record.workloads.iter().next().unwrap();
    let huge = tenir_record::values::WorkloadRef {
        name: tenir_record::Name::new("huge").unwrap(),
        ..accepted.clone()
    };
    let mut entry = tenir_record::platform::PlacedAgent::of(&huge, &dir.workload, None).unwrap();
    let platform = tried.platforms.get_mut(&lab()).unwrap();
    entry.allocation.cpu = tenir_record::values::Quantity::parse("32").unwrap();
    entry.allocation.memory = tenir_record::values::Quantity::parse("128Gi").unwrap();
    entry.allocation.at_once = 500;
    entry.trial = Some(7);
    platform.agents.push(entry);
    let with = plan(&tried, &lab(), &packs, &inputs(true));
    assert_eq!(installs(&with), installs(&without));
    assert_eq!(pool(&with), pool(&without));
    assert_eq!(with.settings, without.settings);
}

/// The issuer an API server names on a cluster that does not keep
/// Kubernetes' own.
const OWN_ISSUER: &str = "https://issuer.example.com/v1/projects/p/locations/z/clusters/c";

fn with_issuer(issuer: tenir_keeper::plan::Issuer) -> Inputs {
    Inputs {
        issuer,
        ..inputs(true)
    }
}

fn door(plan: &tenir_keeper::plan::Plan) -> Option<&tenir_keeper::plan::Planned> {
    plan.components
        .iter()
        .find(|c| c.component.pack.as_str() == "door")
}

/// The record with every component its plan installs in place, as once
/// the installs have merged, and the door's parameters as given.
fn installed_with_door(door_parameters: BTreeMap<String, Parameter>) -> Snapshot {
    let packs = Index::builtin().unwrap();
    let record = agents_only();
    let full = plan(&record, &lab(), &packs, &inputs(true));
    let components = full
        .components
        .iter()
        .map(|c| {
            let mut component = c.component.clone();
            if component.pack.as_str() == "door" {
                component.parameters = door_parameters.clone();
            }
            component
        })
        .collect();
    with_platform(record, components)
}

#[test]
fn a_door_on_a_cluster_with_kubernetes_own_issuer_carries_no_parameter() {
    let packs = Index::builtin().unwrap();
    let plan = plan(
        &agents_only(),
        &lab(),
        &packs,
        &with_issuer(tenir_keeper::plan::Issuer::Read(
            "https://kubernetes.default.svc.cluster.local".into(),
        )),
    );
    let door = door(&plan).expect("the door is installed");
    assert_eq!(door.phase, Phase::Install);
    assert!(
        door.component.parameters.is_empty(),
        "{:?}",
        door.component.parameters
    );
    assert!(plan.blocked.is_empty(), "{:#?}", plan.blocked);
    assert!(plan.held.is_empty(), "{:#?}", plan.held);
    // The default inputs are the same cluster: every test before reads so.
    assert_eq!(
        plan,
        tenir_keeper::plan::plan(&agents_only(), &lab(), &packs, &inputs(true))
    );
}

#[test]
fn a_door_on_a_cluster_whose_api_server_names_its_own_issuer_trusts_it() {
    let packs = Index::builtin().unwrap();
    let plan = plan(
        &agents_only(),
        &lab(),
        &packs,
        &with_issuer(tenir_keeper::plan::Issuer::Read(OWN_ISSUER.into())),
    );
    let door = door(&plan).expect("the door is installed");
    assert_eq!(door.phase, Phase::Install);
    assert_eq!(
        door.component.parameters,
        BTreeMap::from([("serviceAccountIssuer".to_owned(), text(OWN_ISSUER))])
    );
    // Ops read, in the door's own pull request, which issuer it trusts.
    assert!(
        plan.summary
            .iter()
            .any(|l| l.contains(&format!("pod tokens of the issuer {OWN_ISSUER}"))),
        "{:#?}",
        plan.summary
    );
    assert!(plan.blocked.is_empty(), "{:#?}", plan.blocked);
}

#[test]
fn a_door_whose_issuer_cannot_be_read_is_held_with_why() {
    let packs = Index::builtin().unwrap();
    let plan = plan(
        &agents_only(),
        &lab(),
        &packs,
        &with_issuer(tenir_keeper::plan::Issuer::Unread(
            "the API server answered 403 for /.well-known/openid-configuration".into(),
        )),
    );
    assert!(door(&plan).is_none(), "{:#?}", plan.components);
    // The rest of what agents need is planned as before.
    assert_eq!(
        installs(&plan)
            .iter()
            .map(|(name, ..)| name.as_str())
            .collect::<Vec<_>>(),
        ["agent-substrate", "tenir-workers"]
    );
    let why = &plan.held["door"];
    assert!(
        why.contains("could not read which issuer")
            && why.contains("answered 403")
            && why.contains("does not install it on a guess"),
        "{why}"
    );
    assert_eq!(plan.blocked, [format!("The door is not installed: {why}")]);
    // Once Agent Substrate and the pool are in, an agent that waits for the
    // door says so, with that why.
    let mut record = installed_with_door(BTreeMap::new());
    let platform = record.platforms.get_mut(&lab()).unwrap();
    platform.components.retain(|c| c.pack.as_str() != "door");
    let platform = platform.clone();
    let plan = tenir_keeper::plan::plan(
        &record,
        &lab(),
        &packs,
        &with_issuer(tenir_keeper::plan::Issuer::Unread("no answer".into())),
    );
    assert!(plan.is_empty(), "{:#?}", plan.components);
    let pending = tenir_keeper::materialise::pending(&record, &lab(), &plan);
    let waits = tenir_keeper::materialise::platform_waits(&platform, &pending).unwrap();
    assert!(
        waits.starts_with("it waits for the door: the keeper could not read which issuer")
            && waits.contains("(no answer)"),
        "{waits}"
    );
}

#[test]
fn a_door_in_place_keeps_its_issuer_while_the_issuer_cannot_be_read() {
    let packs = Index::builtin().unwrap();
    let unread = with_issuer(tenir_keeper::plan::Issuer::Unread("no answer".into()));
    for parameters in [
        BTreeMap::new(),
        BTreeMap::from([("serviceAccountIssuer".to_owned(), text(OWN_ISSUER))]),
    ] {
        let record = installed_with_door(parameters);
        let plan = plan(&record, &lab(), &packs, &unread);
        assert!(
            plan.is_empty(),
            "{:#?} {:#?}",
            plan.components,
            plan.settings
        );
        assert!(plan.held.is_empty() && plan.blocked.is_empty());
    }
}

#[test]
fn a_door_in_place_whose_issuer_is_not_the_cluster_s_gets_a_settings_change() {
    let packs = Index::builtin().unwrap();
    // A door from before, on a cluster whose API server names its own.
    let record = installed_with_door(BTreeMap::new());
    let own = with_issuer(tenir_keeper::plan::Issuer::Read(OWN_ISSUER.into()));
    let planned = plan(&record, &lab(), &packs, &own);
    assert!(planned.components.is_empty(), "{:#?}", planned.components);
    let [settings] = planned.settings.as_slice() else {
        panic!("one settings change: {:#?}", planned.settings);
    };
    assert_eq!(settings.component.name.as_str(), "door");
    assert_eq!(settings.changes.len(), 1);
    let change = &settings.changes[0];
    assert_eq!(change.parameter, "serviceAccountIssuer");
    assert_eq!(change.from, None);
    assert_eq!(change.to, Some(text(OWN_ISSUER)));
    assert_eq!(change.class, ChangeClass::Reach);
    assert_eq!(change.undo, UndoKind::Revert);
    // The Deployment and the ConfigMap render from it: the door's step runs
    // again, and its checks with it.
    assert_eq!(
        settings
            .steps
            .iter()
            .map(|s| s.id.as_str())
            .collect::<Vec<_>>(),
        ["door"]
    );
    assert_eq!(settings.steps[0].class, ChangeClass::Reach);
    assert_eq!(
        settings.component.parameters["serviceAccountIssuer"],
        text(OWN_ISSUER)
    );
    assert!(
        planned.summary.iter().any(|l| l.contains(&format!(
            "The door trusts the pod tokens of the issuer {OWN_ISSUER}, which the cluster's API server names now, instead of https://kubernetes.default.svc.cluster.local, Kubernetes' own."
        ))),
        "{:#?}",
        planned.summary
    );
    // The cluster's issuer changed back: the parameter goes.
    let record = installed_with_door(BTreeMap::from([(
        "serviceAccountIssuer".to_owned(),
        text(OWN_ISSUER),
    )]));
    let planned = plan(&record, &lab(), &packs, &inputs(true));
    let [settings] = planned.settings.as_slice() else {
        panic!("one settings change: {:#?}", planned.settings);
    };
    assert_eq!(settings.changes[0].from, Some(text(OWN_ISSUER)));
    assert_eq!(settings.changes[0].to, None);
    assert!(
        !settings
            .component
            .parameters
            .contains_key("serviceAccountIssuer")
    );
    // A door that has the cluster's issuer gets nothing.
    let planned = plan(&record, &lab(), &packs, &own);
    assert!(planned.is_empty(), "{:#?}", planned.settings);
}

#[test]
fn a_platform_of_tasks_alone_plans_the_same_whatever_the_issuer() {
    let packs = Index::builtin().unwrap();
    let tasks = with_platform(record(), Vec::new());
    let before = plan(&tasks, &lab(), &packs, &inputs(true));
    assert!(door(&before).is_none());
    for issuer in [
        tenir_keeper::plan::Issuer::Read(OWN_ISSUER.into()),
        tenir_keeper::plan::Issuer::Unread("no answer".into()),
    ] {
        let after = plan(&tasks, &lab(), &packs, &with_issuer(issuer));
        assert_eq!(after, before);
        assert!(after.held.is_empty() && after.blocked.is_empty());
    }
    // And once it is built.
    let built = with_platform(
        record(),
        before
            .components
            .iter()
            .map(|c| c.component.clone())
            .collect(),
    );
    for issuer in [
        tenir_keeper::plan::Issuer::Read(OWN_ISSUER.into()),
        tenir_keeper::plan::Issuer::Unread("no answer".into()),
    ] {
        let after = plan(&built, &lab(), &packs, &with_issuer(issuer));
        assert!(after.is_empty() && after.blocked.is_empty(), "{after:#?}");
    }
}

#[test]
fn a_door_is_not_given_agent_substrate_s_own_issuer_of_actor_tokens() {
    let packs = Index::builtin().unwrap();
    let actor = with_issuer(tenir_keeper::plan::Issuer::Read(
        "https://idp.ate-system.svc".into(),
    ));
    let held = plan(&agents_only(), &lab(), &packs, &actor);
    assert!(door(&held).is_none(), "{:#?}", held.components);
    let why = &held.held["door"];
    assert!(
        why.contains("https://idp.ate-system.svc")
            && why.contains("Agent Substrate's own issuer of actor tokens"),
        "{why}"
    );
    assert_eq!(held.blocked, [format!("The door is not installed: {why}")]);
    // A door in place keeps the issuer it has, and the status says why.
    let record = installed_with_door(BTreeMap::from([(
        "serviceAccountIssuer".to_owned(),
        text(OWN_ISSUER),
    )]));
    let kept = plan(&record, &lab(), &packs, &actor);
    assert!(kept.is_empty(), "{:#?}", kept.settings);
    assert!(kept.held.is_empty());
    assert_eq!(kept.blocked.len(), 1, "{:#?}", kept.blocked);
    assert!(
        kept.blocked[0].starts_with("The door keeps the issuer it trusts: the cluster's API server names https://idp.ate-system.svc"),
        "{:#?}",
        kept.blocked
    );
}

#[test]
fn an_upgrade_of_the_door_that_changes_its_issuer_says_so() {
    use tenir_keeper::plan::issuer_words;
    let packs = Index::builtin().unwrap();
    let own = plan(
        &agents_only(),
        &lab(),
        &packs,
        &with_issuer(tenir_keeper::plan::Issuer::Read(OWN_ISSUER.into())),
    );
    let mut planned = door(&own).unwrap().clone();
    // The install names the issuer it trusts; Kubernetes' own is not said.
    let words = issuer_words(&planned, None).unwrap();
    assert!(
        words.contains(&format!("the issuer {OWN_ISSUER}")),
        "{words}"
    );
    let default = plan(&agents_only(), &lab(), &packs, &inputs(true));
    assert_eq!(issuer_words(door(&default).unwrap(), None), None);
    // An upgrade from a door with Kubernetes' own issuer.
    planned.phase = Phase::Upgrade;
    let before = door(&default).unwrap().component.clone();
    let words = issuer_words(&planned, Some(&before)).unwrap();
    assert!(
        words.contains(&format!(
            "the issuer {OWN_ISSUER}, which the cluster's API server names now, instead of https://kubernetes.default.svc.cluster.local, Kubernetes' own"
        )),
        "{words}"
    );
    // An upgrade that keeps the issuer says nothing of it.
    assert_eq!(issuer_words(&planned, Some(&planned.component)), None);
}
