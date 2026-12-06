// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The driver against the in-process fake of Substrate's control API: the
//! real client, over a real connection, with the checks that Substrate makes.

use std::time::Duration;

use tenir_record::agent::Caller;
use tenir_substrate::control::{Config, Limits, Retry};
use tenir_substrate::fake::{Fake, Serving};
use tonic::Code;

use super::*;
use crate::leader::Timing;
use crate::leader::memory::{Memory, MemoryLease};
use crate::testing::config;

const TEAM: &str = "growth";

pub(crate) struct Rig {
    pub fake: Fake,
    pub lease: Memory,
    pub driver: Driver<MemoryLease>,
    pub control: Control,
    _serving: Serving,
}

pub(crate) fn control_config(uri: &str) -> Config {
    Config {
        uri: uri.to_owned(),
        tls: None,
        token_file: None,
        limits: Limits {
            connect: Duration::from_secs(5),
            call: Duration::from_secs(5),
            resume: Duration::from_secs(5),
            suspend: Duration::from_secs(5),
        },
        retry: Retry {
            attempts: 3,
            first: Duration::from_millis(1),
            longest: Duration::from_millis(2),
        },
    }
}

/// A driver of team `growth` that holds the lease.
pub(crate) async fn rig() -> Rig {
    let fake = Fake::new();
    let serving = fake.serve().await;
    let control = Control::connect(&control_config(&serving.uri))
        .await
        .unwrap();
    let lease = Memory::new();
    let driver = driver_of(&control, &lease, "driver-a").await;
    Rig {
        fake,
        lease,
        driver,
        control,
        _serving: serving,
    }
}

/// A replica named `holder`, which has renewed the lease once.
pub(crate) async fn driver_of(
    control: &Control,
    lease: &Memory,
    holder: &str,
) -> Driver<MemoryLease> {
    let timing = Timing::default();
    let leadership = Arc::new(Leadership::new(
        lease.holder(holder, timing.duration),
        timing,
    ));
    leadership.renew().await.unwrap();
    Driver::new(control.clone(), &Name::new(TEAM).unwrap(), leadership)
}

fn caller(text: &str) -> Caller {
    Caller::parse(text).unwrap()
}

/// `notes`, with versions `v1` and `v2` that both keep `/data`, and `v1`
/// the one that new sessions get.
fn notes() -> AgentConfig {
    config(
        "notes",
        &[("v1", &["/data"]), ("v2", &["/data"])],
        "v1",
        200,
    )
}

fn open_calls(fake: &Fake) -> Vec<String> {
    fake.calls()
        .into_iter()
        .filter(|c| c.starts_with("Create") || c.starts_with("Update") || c.starts_with("Delete"))
        .collect()
}

#[tokio::test]
async fn the_templates_substrate_lacks_are_created_and_a_second_pass_creates_none() {
    let r = rig().await;
    let agent = notes();
    let first = r.driver.ensure_templates(&agent).await.unwrap();
    assert_eq!(
        first.iter().map(|t| t.made).collect::<Vec<_>>(),
        [Made::Created, Made::Created]
    );
    assert_eq!(
        first.iter().map(|t| t.version.as_str()).collect::<Vec<_>>(),
        ["v1", "v2"]
    );
    let mut names = r.fake.templates(TEAM);
    names.sort();
    let mut made: Vec<_> = first.iter().map(|t| t.template.clone()).collect();
    made.sort();
    assert_eq!(names, made);
    let held = r.fake.template(TEAM, &first[0].template).unwrap();
    assert_eq!(
        held.containers[0].image,
        agent.settings.versions[0].image.as_str()
    );
    assert_eq!(r.fake.count("CreateActorTemplate"), 2);

    // Idempotent: nothing is made again, whoever asks.
    let again = r.driver.ensure_templates(&agent).await.unwrap();
    assert_eq!(
        again.iter().map(|t| t.made).collect::<Vec<_>>(),
        [Made::Existed, Made::Existed]
    );
    assert_eq!(r.fake.count("CreateActorTemplate"), 2);
    assert_eq!(again, {
        let mut expected = first.clone();
        for t in &mut expected {
            t.made = Made::Existed;
        }
        expected
    });

    // A version added to the settings is the only one made.
    let three = config(
        "notes",
        &[("v1", &["/data"]), ("v2", &["/data"]), ("v3", &["/data"])],
        "v1",
        200,
    );
    let third = r.driver.ensure_templates(&three).await.unwrap();
    assert_eq!(
        third.iter().map(|t| t.made).collect::<Vec<_>>(),
        [Made::Existed, Made::Existed, Made::Created]
    );
    assert_eq!(r.fake.count("CreateActorTemplate"), 3);
}

#[tokio::test]
async fn a_template_with_the_name_but_another_image_is_refused() {
    let r = rig().await;
    let agent = notes();
    let name = template::build(TEAM, &agent.agent, &agent.settings.versions[0])
        .unwrap()
        .name;
    let mut impostor = template::build(TEAM, &agent.agent, &agent.settings.versions[1])
        .unwrap()
        .template;
    impostor.metadata.as_mut().unwrap().name = name.clone();
    r.control.create_template(&impostor).await.unwrap();
    let error = r.driver.ensure_templates(&agent).await.unwrap_err();
    assert!(
        matches!(&error, Error::TemplateDiffers { template, what } if *template == name && what.contains("image")),
        "{error:?}"
    );
}

#[tokio::test]
async fn the_first_request_creates_the_actor_suspended_with_its_egress_policy() {
    let r = rig().await;
    let agent = notes();
    let c = caller("support/nightly-triage");
    let opened = r
        .driver
        .open_session(&agent, &Subject::session(&c, "7f3a").unwrap())
        .await
        .unwrap();
    assert!(opened.created);
    assert_eq!(opened.egress, EgressOutcome::Created);

    let expected = actor_name(&agent.agent, &Subject::session(&c, "7f3a").unwrap()).unwrap();
    assert_eq!(opened.actor.name(), expected);
    assert_eq!(opened.actor.state(), ate::ActorState::Suspended);
    let v1 = template::build(TEAM, &agent.agent, &agent.settings.versions[0]).unwrap();
    assert_eq!(
        opened.actor.template(),
        v1.name,
        "the version that new sessions get"
    );
    assert!(
        r.fake.template(TEAM, &v1.name).is_some(),
        "its template was made"
    );
    let held = r.fake.egress(TEAM, &expected).unwrap();
    assert_eq!(held.rules, agent.egress_rules());
    assert_eq!(held.rules.len(), 2);
    // Nothing else was made: not the other version's template, no other actor.
    assert_eq!(r.fake.templates(TEAM), [v1.name]);
    assert_eq!(r.fake.actors(TEAM).len(), 1);
}

#[tokio::test]
async fn a_second_request_for_the_session_makes_nothing() {
    let r = rig().await;
    let agent = notes();
    let c = caller("support/nightly-triage");
    let subject = Subject::session(&c, "7f3a").unwrap();
    let first = r.driver.open_session(&agent, &subject).await.unwrap();
    r.fake.forget_calls();
    let again = r.driver.open_session(&agent, &subject).await.unwrap();
    assert!(!again.created);
    assert_eq!(again.egress, EgressOutcome::Unchanged);
    assert_eq!(again.actor.name(), first.actor.name());
    assert!(open_calls(&r.fake).is_empty(), "{:?}", r.fake.calls());
}

#[tokio::test]
async fn two_callers_with_the_same_session_name_get_two_actors() {
    let r = rig().await;
    let agent = notes();
    let (one, two) = (
        caller("support/nightly-triage"),
        caller("pod:support/helpdesk"),
    );
    let a = r
        .driver
        .open_session(&agent, &Subject::session(&one, "main").unwrap())
        .await
        .unwrap();
    let b = r
        .driver
        .open_session(&agent, &Subject::session(&two, "main").unwrap())
        .await
        .unwrap();
    assert!(a.created && b.created);
    assert_ne!(a.actor.name(), b.actor.name());
    assert_eq!(r.fake.actors(TEAM).len(), 2);
    assert_eq!(r.driver.sessions(&agent.agent).await.unwrap().len(), 2);
}

#[tokio::test]
async fn an_agent_that_serves_per_tenant_gives_every_trusted_caller_the_one_actor() {
    let r = rig().await;
    let agent = notes();
    let tenant = Subject::tenant("acme").unwrap();
    let a = r.driver.open_session(&agent, &tenant).await.unwrap();
    let b = r.driver.open_session(&agent, &tenant).await.unwrap();
    assert!(a.created && !b.created);
    assert_eq!(a.actor.name(), b.actor.name());
    // Each caller is its own tenant otherwise.
    let c = caller("support/nightly-triage");
    let own = r
        .driver
        .open_session(&agent, &Subject::caller_as_tenant(&c))
        .await
        .unwrap();
    assert!(own.created);
    assert_ne!(own.actor.name(), a.actor.name());
}

#[tokio::test]
async fn an_egress_policy_that_changed_or_was_lost_is_brought_back_when_the_session_is_found() {
    let r = rig().await;
    let agent = notes();
    let c = caller("support/nightly-triage");
    let subject = Subject::session(&c, "7f3a").unwrap();
    let opened = r.driver.open_session(&agent, &subject).await.unwrap();
    let name = opened.actor.name().to_owned();

    let mut changed = agent.clone();
    changed.egress.truncate(1);
    let again = r.driver.open_session(&changed, &subject).await.unwrap();
    assert_eq!(
        (again.created, again.egress),
        (false, EgressOutcome::Replaced)
    );
    assert_eq!(
        r.fake.egress(TEAM, &name).unwrap().rules,
        changed.egress_rules()
    );

    // A crash between the actor and its policy leaves an actor without one.
    r.control.delete_egress_policy(TEAM, &name).await.unwrap();
    let healed = r.driver.open_session(&agent, &subject).await.unwrap();
    assert_eq!(
        (healed.created, healed.egress),
        (false, EgressOutcome::Created)
    );
    assert_eq!(
        r.fake.egress(TEAM, &name).unwrap().rules,
        agent.egress_rules()
    );
}

#[tokio::test]
async fn a_new_session_is_refused_at_the_agent_s_limit_without_a_call_that_creates() {
    let r = rig().await;
    let agent = config("notes", &[("v1", &["/data"])], "v1", 2);
    let other = config("todos", &[("v1", &["/data"])], "v1", 2);
    let c = caller("support/nightly-triage");
    for session in ["a", "b"] {
        r.driver
            .open_session(&agent, &Subject::session(&c, session).unwrap())
            .await
            .unwrap();
    }
    // Another agent's sessions in the same atespace do not count.
    r.driver
        .open_session(&other, &Subject::session(&c, "a").unwrap())
        .await
        .unwrap();
    r.fake.forget_calls();
    let error = r
        .driver
        .open_session(&agent, &Subject::session(&c, "c").unwrap())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::SessionsFull { agent, max: 2 } if agent == "notes"),
        "{error:?}"
    );
    assert!(open_calls(&r.fake).is_empty(), "{:?}", r.fake.calls());
    // A session that exists is found, though the agent is full.
    let found = r
        .driver
        .open_session(&agent, &Subject::session(&c, "a").unwrap())
        .await
        .unwrap();
    assert!(!found.created);
}

#[tokio::test]
async fn new_sessions_get_the_version_that_says_so_and_the_others_stay_on_theirs() {
    let r = rig().await;
    let c = caller("support/nightly-triage");
    let before = notes();
    let old = r
        .driver
        .open_session(&before, &Subject::session(&c, "old").unwrap())
        .await
        .unwrap();
    let mut after = notes();
    after.settings.new_sessions = Name::new("v2").unwrap();
    let new = r
        .driver
        .open_session(&after, &Subject::session(&c, "new").unwrap())
        .await
        .unwrap();
    let again = r
        .driver
        .open_session(&after, &Subject::session(&c, "old").unwrap())
        .await
        .unwrap();
    let v = |i: usize| {
        template::build(TEAM, &after.agent, &after.settings.versions[i])
            .unwrap()
            .name
    };
    assert_eq!(old.actor.template(), v(0));
    assert_eq!(new.actor.template(), v(1));
    assert_eq!(
        again.actor.template(),
        v(0),
        "a running session stays on its version"
    );
}

#[tokio::test]
async fn two_requests_for_one_new_session_make_one_actor() {
    let r = rig().await;
    let agent = notes();
    let c = caller("support/nightly-triage");
    // Both pass the read that finds no actor before either creates.
    r.fake.delay("CreateActor", Duration::from_millis(100));
    let subject = Subject::session(&c, "7f3a").unwrap();
    let (a, b) = tokio::join!(
        r.driver.open_session(&agent, &subject),
        r.driver.open_session(&agent, &subject)
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a.actor.name(), b.actor.name());
    assert_eq!([a.created, b.created].iter().filter(|c| **c).count(), 1);
    assert_eq!(r.fake.actors(TEAM).len(), 1);
    assert_eq!(
        r.fake.count("CreateActorEgressPolicy") - r.fake.count("UpdateActorEgressPolicy"),
        1
    );
    assert!(r.fake.egress(TEAM, a.actor.name()).is_some());
}

#[tokio::test]
async fn a_session_is_suspended_synchronously_when_its_version_keeps_files() {
    let r = rig().await;
    let c = caller("support/nightly-triage");
    let keeps = notes();
    let bare = config("bare", &[("v1", &[])], "v1", 10);
    let keeping = r
        .driver
        .open_session(&keeps, &Subject::session(&c, "a").unwrap())
        .await
        .unwrap();
    let none = r
        .driver
        .open_session(&bare, &Subject::session(&c, "a").unwrap())
        .await
        .unwrap();
    for name in [keeping.actor.name(), none.actor.name()] {
        r.control.resume_actor(TEAM, name).await.unwrap();
    }
    let suspended = r
        .driver
        .suspend(&keeps, keeping.actor.name())
        .await
        .unwrap();
    assert_eq!(suspended.state(), ate::ActorState::Suspended);
    r.driver.suspend(&bare, none.actor.name()).await.unwrap();
    assert_eq!(
        r.fake.suspend_modes(),
        [
            ate::DurabilityMode::Synchronous,
            ate::DurabilityMode::Asynchronous
        ]
    );
    // A version that the settings no longer hold is suspended synchronously.
    r.control
        .resume_actor(TEAM, keeping.actor.name())
        .await
        .unwrap();
    let mut gone = notes();
    gone.settings.versions.retain(|v| v.name.as_str() == "v2");
    gone.settings.new_sessions = Name::new("v2").unwrap();
    r.driver.suspend(&gone, keeping.actor.name()).await.unwrap();
    assert_eq!(r.fake.suspend_modes()[2], ate::DurabilityMode::Synchronous);
}

#[tokio::test]
async fn the_driver_touches_only_the_sessions_of_the_agent_it_is_told() {
    let r = rig().await;
    let c = caller("support/nightly-triage");
    let notes = notes();
    let todos = config("todos", &[("v1", &["/data"])], "v1", 10);
    let theirs = r
        .driver
        .open_session(&todos, &Subject::session(&c, "a").unwrap())
        .await
        .unwrap();
    r.fake.forget_calls();
    for actor in [
        theirs.actor.name(),
        "task-20261206t030200-7f3c",
        "notes-v1",
        "",
    ] {
        let error = r.driver.suspend(&notes, actor).await.unwrap_err();
        assert!(
            matches!(error, Error::NotASession { .. }),
            "{actor}: {error:?}"
        );
        assert!(matches!(
            r.driver.revert(&notes, actor).await,
            Err(Error::NotASession { .. })
        ));
        assert!(matches!(
            r.driver
                .move_to(&notes, actor, &Name::new("v2").unwrap())
                .await,
            Err(Error::NotASession { .. })
        ));
    }
    assert!(
        r.fake.calls().is_empty(),
        "no call was made: {:?}",
        r.fake.calls()
    );
    assert_eq!(
        r.driver.sessions(&notes.agent).await.unwrap().len(),
        0,
        "another agent's session is not this agent's"
    );
}

#[tokio::test]
async fn a_crashed_session_is_reverted_to_suspended() {
    let r = rig().await;
    let agent = notes();
    let c = caller("support/nightly-triage");
    let opened = r
        .driver
        .open_session(&agent, &Subject::session(&c, "a").unwrap())
        .await
        .unwrap();
    let name = opened.actor.name().to_owned();
    r.control.resume_actor(TEAM, &name).await.unwrap();
    r.fake.set_state(TEAM, &name, ate::ActorState::Crashed);
    let reverted = r.driver.revert(&agent, &name).await.unwrap();
    assert_eq!(reverted.state(), ate::ActorState::Suspended);
}

#[tokio::test]
async fn a_session_moves_to_another_version_only_while_it_is_suspended() {
    let r = rig().await;
    let agent = notes();
    let c = caller("support/nightly-triage");
    let opened = r
        .driver
        .open_session(&agent, &Subject::session(&c, "a").unwrap())
        .await
        .unwrap();
    let name = opened.actor.name().to_owned();
    let v2 = Name::new("v2").unwrap();
    let v2_template = template::build(TEAM, &agent.agent, &agent.settings.versions[1])
        .unwrap()
        .name;

    r.control.resume_actor(TEAM, &name).await.unwrap();
    r.fake.forget_calls();
    let refused = r.driver.move_to(&agent, &name, &v2).await.unwrap_err();
    assert!(
        matches!(&refused, Error::NotSuspended { actor, state } if *actor == name && state == "running"),
        "{refused:?}"
    );
    assert_eq!(r.fake.count("UpdateActor"), 0, "Substrate was not asked");
    assert_eq!(
        r.fake.count("CreateActorTemplate"),
        0,
        "nor given a template for it"
    );
    assert!(
        refused.to_string().contains("only while it is suspended"),
        "{refused}"
    );

    r.driver.suspend(&agent, &name).await.unwrap();
    let moved = r.driver.move_to(&agent, &name, &v2).await.unwrap();
    assert_eq!(moved.template(), v2_template);
    assert_eq!(moved.state(), ate::ActorState::Suspended);
    assert_eq!(r.fake.count("UpdateActor"), 1);

    // Where it is already: nothing to do, and nothing asked of Substrate.
    r.fake.forget_calls();
    let same = r.driver.move_to(&agent, &name, &v2).await.unwrap();
    assert_eq!(same.template(), v2_template);
    assert_eq!(r.fake.count("UpdateActor"), 0);
    // And it resumes on the new version, as the router does it.
    r.control.resume_actor(TEAM, &name).await.unwrap();
}

#[tokio::test]
async fn a_session_does_not_move_to_a_version_that_keeps_other_files() {
    let r = rig().await;
    let agent = config(
        "notes",
        &[("v1", &["/data"]), ("v2", &["/other"]), ("v3", &[])],
        "v1",
        10,
    );
    let c = caller("support/nightly-triage");
    let opened = r
        .driver
        .open_session(&agent, &Subject::session(&c, "a").unwrap())
        .await
        .unwrap();
    let name = opened.actor.name().to_owned();
    for target in ["v2", "v3"] {
        let error = r
            .driver
            .move_to(&agent, &name, &Name::new(target).unwrap())
            .await
            .unwrap_err();
        assert!(
            matches!(error, Error::OtherFiles { .. }),
            "{target}: {error:?}"
        );
        assert!(error.to_string().contains("same files"), "{error}");
    }
    assert_eq!(r.fake.count("UpdateActor"), 0);
    let unchanged = r.control.get_actor(TEAM, &name).await.unwrap();
    assert_eq!(unchanged.template(), opened.actor.template());
}

#[tokio::test]
async fn a_session_moves_between_versions_that_list_the_same_files_in_another_order() {
    let r = rig().await;
    let agent = config(
        "notes",
        &[("v1", &["/data", "/cache"]), ("v2", &["/cache", "/data"])],
        "v1",
        10,
    );
    let c = caller("support/nightly-triage");
    let name = r
        .driver
        .open_session(&agent, &Subject::session(&c, "a").unwrap())
        .await
        .unwrap()
        .actor
        .name()
        .to_owned();
    let moved = r
        .driver
        .move_to(&agent, &name, &Name::new("v2").unwrap())
        .await
        .unwrap();
    assert_eq!(
        moved.template(),
        template::build(TEAM, &agent.agent, &agent.settings.versions[1])
            .unwrap()
            .name
    );
}

#[tokio::test]
async fn a_version_the_settings_do_not_hold_is_refused() {
    let r = rig().await;
    let agent = notes();
    let c = caller("support/nightly-triage");
    let name = r
        .driver
        .open_session(&agent, &Subject::session(&c, "a").unwrap())
        .await
        .unwrap()
        .actor
        .name()
        .to_owned();
    r.fake.forget_calls();
    let error = r
        .driver
        .move_to(&agent, &name, &Name::new("v9").unwrap())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::UnknownVersion { .. }), "{error:?}");
    assert!(r.fake.calls().is_empty());
}

#[tokio::test]
async fn a_replica_that_does_not_hold_the_lease_changes_nothing() {
    let r = rig().await;
    let agent = notes();
    let c = caller("support/nightly-triage");
    let subject = Subject::session(&c, "a").unwrap();
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    r.fake.forget_calls();

    let refused = |error: Error| {
        assert!(
            matches!(&error, Error::NotLeader { holder: Some(h) } if h == "driver-a"),
            "{error:?}"
        );
    };
    refused(standby.ensure_templates(&agent).await.unwrap_err());
    refused(standby.open_session(&agent, &subject).await.unwrap_err());
    refused(
        standby
            .suspend(&agent, "notes--0123456789ab")
            .await
            .unwrap_err(),
    );
    refused(
        standby
            .revert(&agent, "notes--0123456789ab")
            .await
            .unwrap_err(),
    );
    refused(
        standby
            .move_to(&agent, "notes--0123456789ab", &Name::new("v2").unwrap())
            .await
            .unwrap_err(),
    );
    assert!(r.fake.calls().is_empty(), "{:?}", r.fake.calls());
    // It may read.
    assert!(standby.sessions(&agent.agent).await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_other_replica_finds_the_work_done_after_a_handover() {
    let r = rig().await;
    let agent = notes();
    let c = caller("support/nightly-triage");
    let subject = Subject::session(&c, "a").unwrap();
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    r.driver.ensure_templates(&agent).await.unwrap();
    let opened = r.driver.open_session(&agent, &subject).await.unwrap();

    // A stops cleanly; B takes the lease at its next renewal.
    r.driver.leadership().give_back().await.unwrap();
    assert!(r.driver.open_session(&agent, &subject).await.is_err());
    assert!(!r.driver.leadership().acting());
    assert!(standby.leadership().renew().await.is_ok());
    assert!(standby.leadership().acting());

    r.fake.forget_calls();
    let templates = standby.ensure_templates(&agent).await.unwrap();
    assert!(templates.iter().all(|t| t.made == Made::Existed));
    let found = standby.open_session(&agent, &subject).await.unwrap();
    assert!(!found.created);
    assert_eq!(found.actor.name(), opened.actor.name());
    assert!(open_calls(&r.fake).is_empty(), "{:?}", r.fake.calls());
    // And B goes on from there: the session is its to suspend and move.
    r.control
        .resume_actor(TEAM, found.actor.name())
        .await
        .unwrap();
    standby.suspend(&agent, found.actor.name()).await.unwrap();
    standby
        .move_to(&agent, found.actor.name(), &Name::new("v2").unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn what_substrate_refuses_comes_back_as_its_own_error() {
    let r = rig().await;
    let agent = notes();
    let c = caller("support/nightly-triage");
    r.fake.fail(
        "CreateActorTemplate",
        Code::PermissionDenied,
        "lacks can_create_actor_template",
        5,
    );
    let error = r
        .driver
        .open_session(&agent, &Subject::session(&c, "a").unwrap())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::Substrate(ControlError::PermissionDenied(m)) if m.contains("lacks")),
        "{error:?}"
    );
    assert!(
        r.fake.actors(TEAM).is_empty(),
        "no actor without its template"
    );
}
