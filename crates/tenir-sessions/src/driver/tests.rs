// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The driver against the in-process fake of Substrate's control API: the
//! real client, over a real connection, with the checks that Substrate makes.

use std::time::Duration;

use tenir_record::agent::{AgentFile, Caller};
use tenir_substrate::control::{Config, Limits, Retry};
use tenir_substrate::fake::{Fake, Serving};
use tonic::Code;

use super::*;
use crate::ask::OpenError;
use crate::leader::Timing;
use crate::leader::memory::{Memory, MemoryLease};
use crate::testing::{TEAM, agent_file, bare, file, read, renamed, rendered, session, tenant};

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
    // The tests stand in for the router with `resume_actor`, which needs a
    // worker with room (C10).
    rig_on(|fake| fake.add_worker("w1", tenir_substrate::control::ate::WorkerState::Active)).await
}

/// [`rig`], with the workers `workers` adds.
pub(crate) async fn rig_on(workers: impl FnOnce(&Fake)) -> Rig {
    let fake = Fake::new();
    workers(&fake);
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

/// Gives the rig's driver Events kept in memory, written while it acts,
/// with a window of `window`, and returns what they write.
pub(crate) fn add_events(
    driver: &mut Driver<MemoryLease>,
    window: Duration,
) -> Arc<crate::events::memory::Written> {
    let written = Arc::new(crate::events::memory::Written::default());
    let leadership = driver.leadership().clone();
    let events = crate::events::Events::new(
        written.clone(),
        "tenir-runs-growth",
        "driver-a",
        "tenir-session-driver",
        move || leadership.acting(),
    )
    .with_window(window);
    driver.events = Some(events);
    written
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

pub(crate) fn caller(text: &str) -> Caller {
    Caller::parse(text).unwrap()
}

/// `notes`, with versions `v1` and `v2` that both keep `/data`, and `v1`
/// the one that new sessions get, as the renderer writes it.
pub(crate) fn notes_file() -> AgentFile {
    agent_file(
        "notes",
        &[("v1", &["/data"]), ("v2", &["/data"])],
        "v1",
        200,
    )
}

/// [`notes_file`], as the driver reads it.
pub(crate) fn notes() -> DriverFile {
    read(&notes_file())
}

/// [`notes_file`], serving per tenant, with tenants named by
/// `support/nightly-triage` and `pod:support/helpdesk`.
fn per_tenant() -> DriverFile {
    let mut f = notes_file();
    f.settings.per = tenir_record::agent::Per::Tenant;
    f.settings.tenants_from = f.settings.callers.clone();
    read(&f)
}

pub(crate) fn v(name: &str) -> Name {
    Name::new(name).unwrap()
}

/// The name of the template that the file gives `version`.
pub(crate) fn template_of(agent: &DriverFile, version: &str) -> String {
    agent.usable(&v(version)).unwrap().name.clone()
}

/// What became of each version: made, or why not.
fn verdicts(done: &[TemplateOutcome]) -> Vec<(String, Result<Made, String>)> {
    done.iter()
        .map(|t| {
            (
                t.version.as_str().to_owned(),
                t.made.clone().map_err(|why| why.to_string()),
            )
        })
        .collect()
}

pub(crate) fn open_calls(fake: &Fake) -> Vec<String> {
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
        first.iter().map(|t| t.made.clone()).collect::<Vec<_>>(),
        [Ok(Made::Created), Ok(Made::Created)]
    );
    assert_eq!(
        first.iter().map(|t| t.version.as_str()).collect::<Vec<_>>(),
        ["v1", "v2"]
    );
    let mut made: Vec<_> = first.iter().map(|t| t.template.clone().unwrap()).collect();
    made.sort();
    let mut names = r.fake.templates(TEAM);
    names.sort();
    assert_eq!(names, made);
    // Substrate holds exactly what the file holds.
    for t in &first {
        let held = r.fake.template(TEAM, t.template.as_ref().unwrap()).unwrap();
        let want = convert::template(&agent.usable(&t.version).unwrap().template).unwrap();
        assert_eq!(convert::differs(&want, &held), None);
        assert_eq!(held.containers, want.containers);
    }
    assert_eq!(r.fake.count("CreateActorTemplate"), 2);

    // Idempotent: nothing is made again, whoever asks.
    let again = r.driver.ensure_templates(&agent).await.unwrap();
    assert_eq!(
        again.iter().map(|t| t.made.clone()).collect::<Vec<_>>(),
        [Ok(Made::Existed), Ok(Made::Existed)]
    );
    assert_eq!(r.fake.count("CreateActorTemplate"), 2);
    assert_eq!(again, {
        let mut expected = first.clone();
        for t in &mut expected {
            t.made = Ok(Made::Existed);
        }
        expected
    });

    // A version added to the file is the only one made.
    let three = file(
        "notes",
        &[("v1", &["/data"]), ("v2", &["/data"]), ("v3", &["/data"])],
        "v1",
        200,
    );
    let third = r.driver.ensure_templates(&three).await.unwrap();
    assert_eq!(
        third.iter().map(|t| t.made.clone()).collect::<Vec<_>>(),
        [Ok(Made::Existed), Ok(Made::Existed), Ok(Made::Created)]
    );
    assert_eq!(r.fake.count("CreateActorTemplate"), 3);
}

#[tokio::test]
async fn the_first_request_creates_the_actor_suspended_with_its_egress_policy() {
    let r = rig().await;
    let agent = notes();
    let c = caller("support/nightly-triage");
    let opened = r
        .driver
        .open_session(&agent, &session(&c, "7f3a").ask())
        .await
        .unwrap();
    assert!(opened.created);
    assert_eq!(opened.egress, EgressOutcome::Created);

    let expected = r
        .driver
        .admit(&agent, &session(&c, "7f3a").ask())
        .unwrap()
        .actor;
    assert_eq!(opened.actor.name(), expected);
    assert_eq!(opened.actor.state(), ate::ActorState::Suspended);
    let v1 = template_of(&agent, "v1");
    assert_eq!(
        opened.actor.template(),
        v1,
        "the version that new sessions get, by the name the file gives"
    );
    assert!(
        r.fake.template(TEAM, &v1).is_some(),
        "its template was made"
    );
    let held = r.fake.egress(TEAM, &expected).unwrap();
    assert_eq!(held.rules, convert::egress_rules(&agent.egress));
    assert_eq!(held.rules.len(), 2);
    // Nothing else was made: not the other version's template, no other actor.
    assert_eq!(r.fake.templates(TEAM), [v1]);
    assert_eq!(r.fake.actors(TEAM).len(), 1);
}

#[tokio::test]
async fn a_second_request_for_the_session_makes_nothing() {
    let r = rig().await;
    let agent = notes();
    let c = caller("support/nightly-triage");
    let subject = session(&c, "7f3a");
    let first = r.driver.open_session(&agent, &subject.ask()).await.unwrap();
    r.fake.forget_calls();
    let again = r.driver.open_session(&agent, &subject.ask()).await.unwrap();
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
        .open_session(&agent, &session(&one, "main").ask())
        .await
        .unwrap();
    let b = r
        .driver
        .open_session(&agent, &session(&two, "main").ask())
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
    let agent = per_tenant();
    let (one, two) = (
        caller("support/nightly-triage"),
        caller("pod:support/helpdesk"),
    );
    let a = r
        .driver
        .open_session(&agent, &tenant(&one, "acme").ask())
        .await
        .unwrap();
    let b = r
        .driver
        .open_session(&agent, &tenant(&two, "acme").ask())
        .await
        .unwrap();
    assert!(a.created && !b.created);
    assert_eq!(a.actor.name(), b.actor.name());
    // Each caller is its own tenant otherwise.
    let own = r
        .driver
        .open_session(&agent, &bare(&one).ask())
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
    let subject = session(&c, "7f3a");
    let opened = r.driver.open_session(&agent, &subject.ask()).await.unwrap();
    let name = opened.actor.name().to_owned();

    let mut changed = notes_file();
    changed.egress.truncate(1);
    let changed = read(&changed);
    let again = r
        .driver
        .open_session(&changed, &subject.ask())
        .await
        .unwrap();
    assert_eq!(
        (again.created, again.egress),
        (false, EgressOutcome::Replaced)
    );
    assert_eq!(
        r.fake.egress(TEAM, &name).unwrap().rules,
        convert::egress_rules(&changed.egress)
    );

    // A crash between the actor and its policy leaves an actor without one.
    r.control
        .delete_egress_policy(TEAM, &name, "")
        .await
        .unwrap();
    let healed = r.driver.open_session(&agent, &subject.ask()).await.unwrap();
    assert_eq!(
        (healed.created, healed.egress),
        (false, EgressOutcome::Created)
    );
    assert_eq!(
        r.fake.egress(TEAM, &name).unwrap().rules,
        convert::egress_rules(&agent.egress)
    );
}

#[tokio::test]
async fn a_new_session_is_refused_at_the_agent_s_limit_without_a_call_that_creates() {
    let r = rig().await;
    let agent = file("notes", &[("v1", &["/data"])], "v1", 2);
    let other = file("todos", &[("v1", &["/data"])], "v1", 2);
    let c = caller("support/nightly-triage");
    for session in ["a", "b"] {
        r.driver
            .open_session(&agent, &crate::testing::session(&c, session).ask())
            .await
            .unwrap();
    }
    // Another agent's sessions in the same atespace do not count.
    r.driver
        .open_session(&other, &session(&c, "a").ask())
        .await
        .unwrap();
    r.fake.forget_calls();
    let error = r
        .driver
        .open_session(&agent, &session(&c, "c").ask())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, OpenError::Full { agent, max: 2 } if agent == "notes"),
        "{error:?}"
    );
    assert!(open_calls(&r.fake).is_empty(), "{:?}", r.fake.calls());
    // A session that exists is found, though the agent is full.
    let found = r
        .driver
        .open_session(&agent, &session(&c, "a").ask())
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
        .open_session(&before, &session(&c, "old").ask())
        .await
        .unwrap();
    let mut after = notes_file();
    after.settings.new_sessions = v("v2");
    let after = read(&after);
    let new = r
        .driver
        .open_session(&after, &session(&c, "new").ask())
        .await
        .unwrap();
    let again = r
        .driver
        .open_session(&after, &session(&c, "old").ask())
        .await
        .unwrap();
    assert_eq!(old.actor.template(), template_of(&after, "v1"));
    assert_eq!(new.actor.template(), template_of(&after, "v2"));
    assert_eq!(
        again.actor.template(),
        template_of(&after, "v1"),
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
    let subject = session(&c, "7f3a");
    let ask = subject.ask();
    let (a, b) = tokio::join!(
        r.driver.open_session(&agent, &ask),
        r.driver.open_session(&agent, &ask)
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
    let bare = file("bare", &[("v1", &[])], "v1", 10);
    let keeping = r
        .driver
        .open_session(&keeps, &session(&c, "a").ask())
        .await
        .unwrap();
    let none = r
        .driver
        .open_session(&bare, &session(&c, "a").ask())
        .await
        .unwrap();
    for name in [keeping.actor.name(), none.actor.name()] {
        r.control.resume_actor(TEAM, name).await.unwrap();
    }
    let suspended = r
        .driver
        .suspend(&keeps, keeping.actor.name(), SuspendFor::Idle)
        .await
        .unwrap();
    assert_eq!(
        suspended_actor(suspended).state(),
        ate::ActorState::Suspended
    );
    r.driver
        .suspend(&bare, none.actor.name(), SuspendFor::Idle)
        .await
        .unwrap();
    assert_eq!(
        r.fake.suspend_modes(),
        [
            ate::DurabilityMode::Synchronous,
            ate::DurabilityMode::Asynchronous
        ]
    );
    // A session whose template the file no longer names keeps its version
    // unknown, is still served, and is suspended synchronously.
    r.control
        .resume_actor(TEAM, keeping.actor.name())
        .await
        .unwrap();
    let mut gone = notes_file();
    gone.settings.versions.retain(|v| v.name.as_str() == "v2");
    gone.templates.retain(|t| t.version.as_str() == "v2");
    gone.settings.new_sessions = v("v2");
    let gone = read(&gone);
    let session = r
        .control
        .get_actor(TEAM, keeping.actor.name())
        .await
        .unwrap();
    assert_eq!(version_of(&gone, &session), None);
    r.driver
        .suspend(&gone, keeping.actor.name(), SuspendFor::Idle)
        .await
        .unwrap();
    assert_eq!(r.fake.suspend_modes()[2], ate::DurabilityMode::Synchronous);
    // And reverted after a crash.
    r.control
        .resume_actor(TEAM, keeping.actor.name())
        .await
        .unwrap();
    r.fake
        .set_state(TEAM, keeping.actor.name(), ate::ActorState::Crashed);
    let reverted = r
        .driver
        .revert(&gone, keeping.actor.name(), RevertFor::Crash)
        .await
        .unwrap();
    assert_eq!(reverted_actor(reverted).state(), ate::ActorState::Suspended);
}

#[tokio::test]
async fn the_driver_touches_only_the_sessions_of_the_agent_it_is_told() {
    let r = rig().await;
    let c = caller("support/nightly-triage");
    let notes = notes();
    let todos = file("todos", &[("v1", &["/data"])], "v1", 10);
    let theirs = r
        .driver
        .open_session(&todos, &session(&c, "a").ask())
        .await
        .unwrap();
    r.fake.forget_calls();
    for actor in [
        theirs.actor.name(),
        "task-20261206t030200-7f3c",
        "notes-v1",
        "",
    ] {
        let error = r
            .driver
            .suspend(&notes, actor, SuspendFor::Idle)
            .await
            .unwrap_err();
        assert!(
            matches!(error, Error::NotASession { .. }),
            "{actor}: {error:?}"
        );
        assert!(matches!(
            r.driver.revert(&notes, actor, RevertFor::Crash).await,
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
        .open_session(&agent, &session(&c, "a").ask())
        .await
        .unwrap();
    let name = opened.actor.name().to_owned();
    r.control.resume_actor(TEAM, &name).await.unwrap();
    // Saved once, so that there is a durable snapshot to go back to.
    r.control
        .suspend_actor(TEAM, &name, Durability::Synchronous)
        .await
        .unwrap();
    r.control.resume_actor(TEAM, &name).await.unwrap();
    r.fake.set_state(TEAM, &name, ate::ActorState::Crashed);
    let reverted = r
        .driver
        .revert(&agent, &name, RevertFor::Crash)
        .await
        .unwrap();
    assert_eq!(reverted_actor(reverted).state(), ate::ActorState::Suspended);
}

#[tokio::test]
async fn a_session_moves_to_another_version_only_while_it_is_suspended() {
    let r = rig().await;
    let agent = notes();
    let c = caller("support/nightly-triage");
    let opened = r
        .driver
        .open_session(&agent, &session(&c, "a").ask())
        .await
        .unwrap();
    let name = opened.actor.name().to_owned();
    let v2 = v("v2");
    let v2_template = template_of(&agent, "v2");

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

    r.driver
        .suspend(&agent, &name, SuspendFor::Idle)
        .await
        .unwrap();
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
    let agent = file(
        "notes",
        &[("v1", &["/data"]), ("v2", &["/other"]), ("v3", &[])],
        "v1",
        10,
    );
    let c = caller("support/nightly-triage");
    let opened = r
        .driver
        .open_session(&agent, &session(&c, "a").ask())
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
    let agent = file(
        "notes",
        &[("v1", &["/data", "/cache"]), ("v2", &["/cache", "/data"])],
        "v1",
        10,
    );
    let c = caller("support/nightly-triage");
    let name = r
        .driver
        .open_session(&agent, &session(&c, "a").ask())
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
    assert_eq!(moved.template(), template_of(&agent, "v2"));
}

#[tokio::test]
async fn a_version_the_file_does_not_hold_is_refused() {
    let r = rig().await;
    let agent = notes();
    let c = caller("support/nightly-triage");
    let name = r
        .driver
        .open_session(&agent, &session(&c, "a").ask())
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
    let subject = session(&c, "a");
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    r.fake.forget_calls();

    let refused = |error: Error| {
        assert!(
            matches!(&error, Error::NotLeader { holder: Some(h) } if h == "driver-a"),
            "{error:?}"
        );
    };
    refused(standby.ensure_templates(&agent).await.unwrap_err());
    match standby
        .open_session(&agent, &subject.ask())
        .await
        .unwrap_err()
    {
        OpenError::Later(error) => refused(error),
        other => panic!("{other:?}"),
    }
    refused(
        standby
            .suspend(&agent, "notes--0123456789abcdef0123", SuspendFor::Idle)
            .await
            .unwrap_err(),
    );
    refused(
        standby
            .revert(&agent, "notes--0123456789abcdef0123", RevertFor::Crash)
            .await
            .unwrap_err(),
    );
    refused(
        standby
            .move_to(
                &agent,
                "notes--0123456789abcdef0123",
                &Name::new("v2").unwrap(),
            )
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
    let subject = session(&c, "a");
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    r.driver.ensure_templates(&agent).await.unwrap();
    let opened = r.driver.open_session(&agent, &subject.ask()).await.unwrap();

    // A stops cleanly; B takes the lease at its next renewal.
    r.driver.leadership().give_back().await.unwrap();
    assert!(r.driver.open_session(&agent, &subject.ask()).await.is_err());
    assert!(!r.driver.leadership().acting());
    assert!(standby.leadership().renew().await.is_ok());
    assert!(standby.leadership().acting());

    r.fake.forget_calls();
    let templates = standby.ensure_templates(&agent).await.unwrap();
    assert!(templates.iter().all(|t| t.made == Ok(Made::Existed)));
    let found = standby.open_session(&agent, &subject.ask()).await.unwrap();
    assert!(!found.created);
    assert_eq!(found.actor.name(), opened.actor.name());
    assert!(open_calls(&r.fake).is_empty(), "{:?}", r.fake.calls());
    // And B goes on from there: the session is its to suspend and move.
    r.control
        .resume_actor(TEAM, found.actor.name())
        .await
        .unwrap();
    standby
        .suspend(&agent, found.actor.name(), SuspendFor::Idle)
        .await
        .unwrap();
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
        .open_session(&agent, &session(&c, "a").ask())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, OpenError::Fault(Error::Substrate(ControlError::PermissionDenied(m))) if m.contains("lacks")),
        "{error:?}"
    );
    assert!(
        r.fake.actors(TEAM).is_empty(),
        "no actor without its template"
    );
}

#[tokio::test]
async fn a_template_substrate_refuses_costs_that_version_alone() {
    let r = rig().await;
    // v1's template runs an image without a digest. The driver's read does
    // not hold a template to its version, so it takes it; Substrate refuses
    // it. v2 is the one new sessions get.
    let mut f = notes_file();
    f.templates[0].template.containers[0].image = "registry.example/agents/notes:latest".into();
    renamed(&f.agent, &mut f.templates[0]);
    f.settings.new_sessions = v("v2");
    let agent = read(&f);
    assert!(agent.usable(&v("v1")).is_some());

    let done = r.driver.ensure_templates(&agent).await.unwrap();
    assert!(
        matches!(&done[0].made, Err(Unusable::Refused { message }) if message.contains("not pinned by digest")),
        "{:?}",
        done[0].made
    );
    assert!(
        done[0]
            .made
            .as_ref()
            .unwrap_err()
            .to_string()
            .contains("refused its template"),
        "{:?}",
        done[0].made
    );
    assert_eq!(
        done[0].template.as_deref(),
        Some(f.templates[0].name.as_str())
    );
    assert_eq!(
        done[1].made,
        Ok(Made::Created),
        "the later version is not skipped"
    );
    assert_eq!(r.fake.templates(TEAM), [template_of(&agent, "v2")]);

    // v2 is served.
    let c = caller("support/nightly-triage");
    let opened = r
        .driver
        .open_session(&agent, &session(&c, "a").ask())
        .await
        .unwrap();
    assert_eq!(opened.actor.template(), template_of(&agent, "v2"));
    // And v1 is a clear error for a new session.
    f.settings.new_sessions = v("v1");
    let error = r
        .driver
        .open_session(&read(&f), &session(&c, "b").ask())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, OpenError::VersionUnusable { version, why: Unusable::Refused { .. }, .. } if version == "v1"),
        "{error:?}"
    );
}

// ---- versions the driver cannot use (design 19.1) ----

/// `notes`'s text with `change` made to the JSON of its second template.
fn with_second_template(f: &AgentFile, change: impl FnOnce(&mut serde_json::Value)) -> DriverFile {
    let mut value = serde_json::to_value(f).unwrap();
    change(&mut value["templates"][1]["template"]);
    let text = value.to_string();
    crate::config::read(&crate::testing::config_map(
        "notes",
        Some("notes"),
        Some(&text),
    ))
    .unwrap()
}

#[tokio::test]
async fn a_version_that_cannot_be_used_costs_that_version_alone() {
    let r = rig().await;
    let c = caller("support/nightly-triage");
    // A session on v2 while its template could still be read.
    let mut on_v2 = notes_file();
    on_v2.settings.new_sessions = v("v2");
    let early = r
        .driver
        .open_session(&read(&on_v2), &session(&c, "early").ask())
        .await
        .unwrap();

    // The next release's renderer writes v2's template with a field this
    // driver does not know.
    let agent = with_second_template(&on_v2, |t| t["futureSetting"] = serde_json::json!(true));
    assert!(agent.usable(&v("v1")).is_some());
    assert!(agent.usable(&v("v2")).is_none());
    r.fake.forget_calls();
    let done = r.driver.ensure_templates(&agent).await.unwrap();
    let said = verdicts(&done);
    assert_eq!(said[0], ("v1".to_owned(), Ok(Made::Created)));
    let why = said[1].1.as_ref().unwrap_err();
    assert!(
        why.contains("templates[1]") && why.contains("futureSetting"),
        "{why}"
    );
    // The report names v2's template, though it cannot be used.
    assert_eq!(
        done[1].template.as_deref(),
        Some(on_v2.templates[1].name.as_str())
    );
    assert_eq!(
        r.fake.count("CreateActorTemplate"),
        1,
        "v1's, and nothing for v2"
    );
    assert_eq!(
        r.fake.count("GetActorTemplate"),
        1,
        "Substrate is not asked about v2"
    );
    assert!(r.fake.templates(TEAM).contains(&template_of(&agent, "v1")));

    // No new session on v2, which is the one new sessions get: a clear error,
    // and nothing made.
    r.fake.forget_calls();
    let error = r
        .driver
        .open_session(&agent, &session(&c, "late").ask())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, OpenError::VersionUnusable { version, why: Unusable::InFile(_), .. } if version == "v2"),
        "{error:?}"
    );
    assert!(error.to_string().contains("v2 cannot be used"), "{error}");
    assert!(open_calls(&r.fake).is_empty(), "{:?}", r.fake.calls());
    // The session that exists goes on.
    let found = r
        .driver
        .open_session(&agent, &session(&c, "early").ask())
        .await
        .unwrap();
    assert!(!found.created);
    assert_eq!(found.actor.name(), early.actor.name());
    // And a session cannot move to it.
    let error = r
        .driver
        .move_to(&agent, early.actor.name(), &v("v2"))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::VersionUnusable { .. }), "{error:?}");

    // With v1 the one new sessions get, new sessions open on v1.
    let mut on_v1 = on_v2.clone();
    on_v1.settings.new_sessions = v("v1");
    let agent = with_second_template(&on_v1, |t| t["futureSetting"] = serde_json::json!(true));
    let opened = r
        .driver
        .open_session(&agent, &session(&c, "late").ask())
        .await
        .unwrap();
    assert!(opened.created);
    assert_eq!(opened.actor.template(), template_of(&agent, "v1"));
}

#[tokio::test]
async fn a_template_under_the_file_s_name_with_other_content_is_not_replaced() {
    let r = rig().await;
    let agent = notes();
    let name = template_of(&agent, "v1");
    // Substrate holds v2's content under v1's name.
    let mut impostor = convert::template(&agent.usable(&v("v2")).unwrap().template).unwrap();
    impostor.metadata.as_mut().unwrap().name = name.clone();
    r.control.create_template(&impostor).await.unwrap();
    r.fake.forget_calls();

    let done = r.driver.ensure_templates(&agent).await.unwrap();
    let said = verdicts(&done);
    let why = said[0].1.as_ref().unwrap_err();
    assert!(
        matches!(&done[0].made, Err(Unusable::Differs { what }) if what.contains("image")),
        "{why}"
    );
    assert!(why.contains("never replaced"), "{why}");
    assert_eq!(said[1], ("v2".to_owned(), Ok(Made::Created)));
    assert_eq!(r.fake.count("UpdateActorTemplate"), 0);
    assert_eq!(r.fake.count("DeleteActorTemplate"), 0);
    let held = r.fake.template(TEAM, &name).unwrap();
    assert_eq!(
        held.containers[0].image, impostor.containers[0].image,
        "left as it was"
    );

    // v1 is the one new sessions get: no new session.
    let c = caller("support/nightly-triage");
    r.fake.forget_calls();
    let error = r
        .driver
        .open_session(&agent, &session(&c, "a").ask())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, OpenError::VersionUnusable { version, why: Unusable::Differs { .. }, .. } if version == "v1"),
        "{error:?}"
    );
    assert!(r.fake.actors(TEAM).is_empty());
    assert_eq!(open_calls(&r.fake), Vec::<String>::new());
}

/// Substrate holds, under v1's name, the file's own template with `change`
/// made to it, and `what` is the part the verdict must name.
async fn impostor_of_v1(change: impl FnOnce(&mut ate::ActorTemplate), what: &str) {
    let r = rig().await;
    let agent = notes();
    let mut impostor = convert::template(&agent.usable(&v("v1")).unwrap().template).unwrap();
    change(&mut impostor);
    r.control.create_template(&impostor).await.unwrap();
    r.fake.forget_calls();
    let done = r.driver.ensure_templates(&agent).await.unwrap();
    assert!(
        matches!(&done[0].made, Err(Unusable::Differs { what: w }) if w.contains(what)),
        "{what}: {:?}",
        done[0].made
    );
    assert_eq!(done[1].made, Ok(Made::Created), "v2 is served");
    assert_eq!(r.fake.count("UpdateActorTemplate"), 0);
}

#[tokio::test]
async fn a_held_template_that_selects_worker_pools_differs() {
    impostor_of_v1(
        |t| {
            t.worker_selector = Some(ate::Selector {
                match_labels: [("sandbox".to_owned(), "none".to_owned())].into(),
            });
        },
        "worker selector",
    )
    .await;
}

#[tokio::test]
async fn a_held_template_whose_container_adds_capabilities_differs() {
    impostor_of_v1(
        |t| {
            t.containers[0].security_context = Some(ate::SecurityContext {
                capabilities: Some(ate::Capabilities {
                    add: vec!["SETUID".into(), "DAC_OVERRIDE".into()],
                    drop: vec![],
                }),
            });
        },
        "security context",
    )
    .await;
}

#[tokio::test]
async fn a_held_template_whose_container_sets_its_own_limits_differs() {
    impostor_of_v1(
        |t| {
            t.containers[0].resources = Some(ate::ResourceRequirements {
                limits: Some(ate::Resources {
                    cpu_millicores: 100,
                    memory_bytes: 1 << 20,
                }),
            });
        },
        "its own limits",
    )
    .await;
}

#[tokio::test]
async fn a_held_template_that_stores_snapshots_elsewhere_differs() {
    impostor_of_v1(
        |t| {
            t.snapshot_config.as_mut().unwrap().storage_location =
                "s3://elsewhere/snapshots".into();
        },
        "s3://elsewhere/snapshots",
    )
    .await;
}

#[tokio::test]
async fn a_template_for_another_atespace_is_not_created() {
    let r = rig().await;
    let mut f = notes_file();
    f.templates[1].template.metadata.atespace = "support".into();
    renamed(&f.agent, &mut f.templates[1]);
    let agent = read(&f);
    assert!(agent.usable(&v("v2")).is_some(), "the file's read takes it");
    r.fake.forget_calls();
    let done = r.driver.ensure_templates(&agent).await.unwrap();
    assert_eq!(done[0].made, Ok(Made::Created));
    assert_eq!(
        done[1].made,
        Err(Unusable::OtherAtespace {
            atespace: "support".into()
        })
    );
    assert!(r.fake.templates("support").is_empty());
    assert_eq!(r.fake.count("CreateActorTemplate"), 1);
    assert_eq!(
        r.fake.count("GetActorTemplate"),
        1,
        "Substrate is not asked about the other atespace"
    );

    let mut f2 = f.clone();
    f2.settings.new_sessions = v("v2");
    let c = caller("support/nightly-triage");
    let error = r
        .driver
        .open_session(&read(&f2), &session(&c, "a").ask())
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            OpenError::VersionUnusable {
                why: Unusable::OtherAtespace { .. },
                ..
            }
        ),
        "{error:?}"
    );
    assert!(error.to_string().contains("support"), "{error}");
}

#[tokio::test]
async fn what_a_version_keeps_comes_from_its_template_when_the_file_swapped_versions() {
    let r = rig().await;
    // The settings say v1 keeps nothing and v2 keeps /data, and the entries
    // carry each other's templates. A template's name has no version in it,
    // so the file's read takes them.
    let mut f = agent_file("notes", &[("v1", &[]), ("v2", &["/data"])], "v1", 10);
    let (a, b) = (
        f.templates[0].version.clone(),
        f.templates[1].version.clone(),
    );
    f.templates[0].version = b;
    f.templates[1].version = a;
    let agent = read(&f);
    let v1 = agent.usable(&v("v1")).unwrap();
    assert_eq!(v1.template.durable_paths(), ["/data"]);

    let c = caller("support/nightly-triage");
    let opened = r
        .driver
        .open_session(&agent, &session(&c, "a").ask())
        .await
        .unwrap();
    assert_eq!(
        opened.actor.template(),
        v1.name,
        "what the file's v1 entry holds"
    );
    assert_eq!(
        version_of(&agent, &opened.actor).map(|t| t.version.as_str()),
        Some("v1")
    );
    // The template keeps /data, so the suspend is synchronous, whatever the
    // settings say of v1.
    r.control
        .resume_actor(TEAM, opened.actor.name())
        .await
        .unwrap();
    r.driver
        .suspend(&agent, opened.actor.name(), SuspendFor::Idle)
        .await
        .unwrap();
    assert_eq!(r.fake.suspend_modes(), [ate::DurabilityMode::Synchronous]);
    // And a move compares the templates themselves: v2's keeps nothing.
    let error = r
        .driver
        .move_to(&agent, opened.actor.name(), &v("v2"))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::OtherFiles { .. }), "{error:?}");
}

#[tokio::test]
async fn a_retiring_agent_opens_no_new_session_and_gets_no_template() {
    let r = rig().await;
    let c = caller("support/nightly-triage");
    let open = notes();
    let before = r
        .driver
        .open_session(&open, &session(&c, "a").ask())
        .await
        .unwrap();
    let mut f = notes_file();
    f.retire = true;
    let retiring = read(&f);
    assert!(retiring.retire);
    r.fake.forget_calls();
    let error = r
        .driver
        .open_session(&retiring, &session(&c, "b").ask())
        .await
        .unwrap_err();
    assert!(matches!(error, OpenError::Retiring { .. }), "{error:?}");
    assert!(open_calls(&r.fake).is_empty(), "{:?}", r.fake.calls());
    assert_eq!(r.driver.ensure_templates(&retiring).await.unwrap(), vec![]);
    assert!(open_calls(&r.fake).is_empty());
    // A session that exists is still found, and still suspended.
    let found = r
        .driver
        .open_session(&retiring, &session(&c, "a").ask())
        .await
        .unwrap();
    assert_eq!(found.actor.name(), before.actor.name());
    r.control
        .resume_actor(TEAM, found.actor.name())
        .await
        .unwrap();
    r.driver
        .suspend(&retiring, found.actor.name(), SuspendFor::Idle)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_retiring_agent_gets_no_new_template_when_a_session_moves() {
    let r = rig().await;
    let agent = notes();
    let c = caller("support/nightly-triage");
    let opened = r
        .driver
        .open_session(&agent, &session(&c, "a").ask())
        .await
        .unwrap();
    let name = opened.actor.name().to_owned();
    assert!(!r.fake.templates(TEAM).contains(&template_of(&agent, "v2")));
    let mut f = notes_file();
    f.retire = true;
    let retiring = read(&f);

    r.fake.forget_calls();
    let error = r
        .driver
        .move_to(&retiring, &name, &v("v2"))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Retiring { .. }), "{error:?}");
    assert_eq!(r.fake.count("CreateActorTemplate"), 0);
    assert_eq!(r.fake.count("UpdateActor"), 0);
    assert!(!r.fake.templates(TEAM).contains(&template_of(&agent, "v2")));

    // A template Substrate holds already is no new one: the move goes on.
    r.driver.ensure_templates(&agent).await.unwrap();
    r.fake.forget_calls();
    let moved = r.driver.move_to(&retiring, &name, &v("v2")).await.unwrap();
    assert_eq!(moved.template(), template_of(&agent, "v2"));
    assert_eq!(r.fake.count("CreateActorTemplate"), 0);
}

#[tokio::test]
async fn a_session_on_a_template_substrate_holds_otherwise_is_suspended_synchronously() {
    let r = rig().await;
    // The file's v1 keeps nothing, so from the file alone a suspend would
    // not wait for storage.
    let agent = file("bare", &[("v1", &[])], "v1", 10);
    let t = agent.usable(&v("v1")).unwrap();
    // Substrate holds, under v1's name, a template that keeps /data, and a
    // session runs on it.
    let keeping = rendered(
        TEAM,
        &agent.agent,
        &crate::testing::version("v1", &["/data"]),
    );
    let mut impostor = convert::template(&keeping.template).unwrap();
    impostor.metadata.as_mut().unwrap().name = t.name.clone();
    r.control.create_template(&impostor).await.unwrap();
    let c = caller("support/nightly-triage");
    let name = r
        .driver
        .admit(&agent, &session(&c, "a").ask())
        .unwrap()
        .actor;
    r.control.create_actor(TEAM, &name, &t.name).await.unwrap();
    r.control.resume_actor(TEAM, &name).await.unwrap();
    let session = r.control.get_actor(TEAM, &name).await.unwrap();
    assert_eq!(
        durability_for(&agent, &session, SuspendFor::Idle),
        Durability::Asynchronous
    );
    let done = r.driver.ensure_templates(&agent).await.unwrap();
    assert!(matches!(done[0].made, Err(Unusable::Differs { .. })));

    r.driver
        .suspend(&agent, &name, SuspendFor::Idle)
        .await
        .unwrap();
    assert_eq!(r.fake.suspend_modes(), [ate::DurabilityMode::Synchronous]);
}

#[tokio::test]
async fn a_template_that_disagrees_with_its_version_s_settings_is_served_with_a_warning() {
    let r = rig().await;
    // The entries swapped versions: v1's settings keep nothing and run
    // image 1, and its entry holds v2's template.
    let mut f = agent_file("notes", &[("v1", &[]), ("v2", &["/data"])], "v1", 10);
    let (a, b) = (
        f.templates[0].version.clone(),
        f.templates[1].version.clone(),
    );
    f.templates[0].version = b;
    f.templates[1].version = a;
    let agent = read(&f);
    let done = r.driver.ensure_templates(&agent).await.unwrap();
    assert_eq!(done[0].made, Ok(Made::Created), "v1 is served");
    let said: Vec<String> = done[0].warnings.iter().map(ToString::to_string).collect();
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(
        said[0].contains("runs the image") && said[0].contains(&"2".repeat(64)),
        "{said:?}"
    );
    assert!(said[1].contains("keeps [\"/data\"]"), "{said:?}");
    assert!(
        said.iter().all(|w| w.contains("goes by the template")),
        "{said:?}"
    );
    assert_eq!(done[1].made, Ok(Made::Created));
    assert_eq!(done[1].warnings.len(), 2);

    // A file as rendered has none.
    let done = r.driver.ensure_templates(&notes()).await.unwrap();
    assert!(done.iter().all(|t| t.warnings.is_empty()), "{done:?}");
}

/// S21 b: the warning fires for every field that the template and its
/// version's entry both hold: the ready path and the CPU and memory limits
/// too, not only the image and the kept directories.
#[tokio::test]
async fn a_template_whose_limits_or_ready_path_disagree_with_its_settings_is_warned_about() {
    use tenir_record::agent::UrlPath;
    use tenir_record::values::Quantity;

    let r = rig().await;
    let mut f = agent_file("notes", &[("v1", &["/data"])], "v1", 10);
    let entry = &mut f.settings.versions[0];
    entry.ready = Some(UrlPath::parse("/ready").unwrap());
    entry.cpu = Quantity::parse("2").unwrap();
    entry.memory = Quantity::parse("1Gi").unwrap();
    let done = r.driver.ensure_templates(&read(&f)).await.unwrap();
    let said: Vec<String> = done[0].warnings.iter().map(ToString::to_string).collect();
    assert_eq!(said.len(), 3, "{said:?}");
    assert!(said[0].contains("answers ready on /healthz"), "{said:?}");
    assert!(said[1].contains("CPU limit of 1000m"), "{said:?}");
    assert!(
        said[2].contains(&format!("memory limit of {} bytes", 2u64 << 30)),
        "{said:?}"
    );
    assert_eq!(done[0].made, Ok(Made::Created));
}

/// S21 d: a template Substrate refused is not sent again on every pass:
/// the same verdict, with no create, until its wait has passed; then it is
/// asked again. Another content is asked at once. In real time, with a
/// first wait of 300 ms.
#[tokio::test]
async fn a_template_substrate_refused_is_asked_again_only_after_a_wait() {
    let mut r = rig().await;
    r.driver.set_template_retry(Duration::from_millis(300));
    let agent = notes();
    r.fake.fail(
        "CreateActorTemplate",
        Code::InvalidArgument,
        "a field Substrate's own check refuses",
        2,
    );
    for _ in 0..3 {
        let done = r.driver.ensure_templates(&agent).await.unwrap();
        assert!(
            matches!(&done[0].made, Err(Unusable::Refused { message }) if message.contains("own check")),
            "{done:?}"
        );
    }
    assert_eq!(
        r.fake.count("CreateActorTemplate"),
        2,
        "each version's template asked once"
    );
    tokio::time::sleep(Duration::from_millis(350)).await;
    let done = r.driver.ensure_templates(&agent).await.unwrap();
    assert!(done.iter().all(|t| t.made == Ok(Made::Created)), "{done:?}");
    assert_eq!(r.fake.count("CreateActorTemplate"), 4);
}

#[test]
fn a_template_keeps_files_unless_it_has_only_the_empty_directory() {
    let agent = v("notes");
    let none = rendered(TEAM, &agent, &crate::testing::version("v1", &[]));
    let some = rendered(TEAM, &agent, &crate::testing::version("v1", &["/data"]));
    assert!(!keeps_files(&none.template));
    assert!(keeps_files(&some.template));
}

/// The actor of a suspend that was done.
fn suspended_actor(s: Suspended) -> ate::Actor {
    match s {
        Suspended::Done(actor) => actor,
        other => panic!("not suspended: {other:?}"),
    }
}

/// The actor of a revert that was done.
fn reverted_actor(r: Reverted) -> ate::Actor {
    match r {
        Reverted::Done(actor) => actor,
        other => panic!("not reverted: {other:?}"),
    }
}

/// `notes` with `sessions.max` of `max` and `atOnce` of `at_once`.
fn bounded(max: u32, at_once: u32) -> DriverFile {
    let mut f = notes_file();
    f.settings.sessions.max = max;
    f.settings.at_once = at_once;
    read(&f)
}

/// A candidate session `name` of the team's scenario account, on `v2`.
fn candidate(name: &str) -> crate::testing::Asking {
    session(&crate::testing::scenario(), name).on("v2")
}

#[tokio::test]
async fn sessions_max_bounds_serving_and_candidate_sessions_each_by_its_own_count() {
    let r = rig().await;
    let agent = bounded(1, 200);
    let c = caller("support/nightly-triage");
    r.driver
        .open_session(&agent, &candidate("p").ask())
        .await
        .unwrap();
    r.driver
        .open_session(&agent, &session(&c, "a").ask())
        .await
        .unwrap();
    r.fake.forget_calls();
    for asking in [session(&c, "b"), candidate("q")] {
        let error = r
            .driver
            .open_session(&agent, &asking.ask())
            .await
            .unwrap_err();
        assert!(
            matches!(&error, OpenError::Full { agent, max: 1 } if agent == "notes"),
            "{error:?}"
        );
        assert_eq!(error.answer().status(), 429);
    }
    assert!(open_calls(&r.fake).is_empty(), "{:?}", r.fake.calls());
    // A session that exists is found, though the agent has all it may.
    let found = r
        .driver
        .open_session(&agent, &session(&c, "a").ask())
        .await
        .unwrap();
    assert!(!found.created);
}

/// A new session starts suspended, so an open counts it towards
/// `sessions.max` alone: `atOnce` bounds the sessions that run, which the
/// door's server holds when a request would resume one.
#[tokio::test]
async fn an_open_counts_nothing_towards_at_once() {
    let r = rig().await;
    let agent = bounded(2, 1);
    let c = caller("support/nightly-triage");
    for name in ["a", "b"] {
        assert!(
            r.driver
                .open_session(&agent, &session(&c, name).ask())
                .await
                .unwrap()
                .created
        );
    }
    let error = r
        .driver
        .open_session(&agent, &session(&c, "c").ask())
        .await
        .unwrap_err();
    assert!(matches!(error, OpenError::Full { max: 2, .. }), "{error:?}");
    // Candidate sessions are counted apart.
    assert!(
        r.driver
            .open_session(&agent, &candidate("p").ask())
            .await
            .unwrap()
            .created
    );
}

#[tokio::test]
async fn a_session_the_driver_deletes_frees_its_place_under_sessions_max() {
    let r = rig().await;
    let agent = bounded(1, 200);
    let c = caller("support/nightly-triage");
    let a = r
        .driver
        .open_session(&agent, &session(&c, "a").ask())
        .await
        .unwrap();
    let p = r
        .driver
        .open_session(&agent, &candidate("p").ask())
        .await
        .unwrap();
    assert!(
        r.driver
            .open_session(&agent, &session(&c, "b").ask())
            .await
            .is_err()
    );
    // The driver's own deletes, of a serving and of a candidate session.
    assert_eq!(
        r.driver.delete_session(&a.actor).await.unwrap(),
        Deleted::Now
    );
    r.fake.forget_calls();
    let b = r
        .driver
        .open_session(&agent, &session(&c, "b").ask())
        .await
        .unwrap();
    assert!(b.created);
    assert_eq!(
        r.fake.count("ListActors"),
        0,
        "the count followed the delete"
    );
    assert!(
        r.driver
            .open_session(&agent, &candidate("q").ask())
            .await
            .is_err()
    );
    assert_eq!(
        r.driver
            .delete_candidate(&agent, p.actor.name())
            .await
            .unwrap(),
        Deleted::Now
    );
    assert!(
        r.driver
            .open_session(&agent, &candidate("q").ask())
            .await
            .unwrap()
            .created
    );
}

#[tokio::test]
async fn a_pass_that_listed_before_an_open_does_not_free_its_place() {
    let r = rig().await;
    let agent = bounded(2, 200);
    let c = caller("support/nightly-triage");
    r.driver
        .open_session(&agent, &session(&c, "a").ask())
        .await
        .unwrap();
    // A pass reads its stamp and lists, then an open lands, then the pass
    // hands over its older list, which lacks the new session.
    let stamp = r.driver.count_stamp();
    let before = r.driver.actors().await.unwrap();
    r.driver
        .open_session(&agent, &session(&c, "b").ask())
        .await
        .unwrap();
    r.driver.recount(stamp, &before);
    let error = r
        .driver
        .open_session(&agent, &session(&c, "c").ask())
        .await
        .unwrap_err();
    assert!(matches!(error, OpenError::Full { .. }), "{error:?}");
    // A pass that listed after it sets the same count.
    let stamp = r.driver.count_stamp();
    let now = r.driver.actors().await.unwrap();
    r.driver.recount(stamp, &now);
    assert!(
        r.driver
            .open_session(&agent, &session(&c, "c").ask())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_new_leader_counts_sessions_max_from_what_substrate_holds() {
    let r = rig().await;
    let agent = bounded(2, 200);
    let c = caller("support/nightly-triage");
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    for name in ["a", "b"] {
        r.driver
            .open_session(&agent, &session(&c, name).ask())
            .await
            .unwrap();
    }
    r.driver.leadership().give_back().await.unwrap();
    assert!(standby.leadership().renew().await.is_ok());
    r.fake.forget_calls();
    let error = standby
        .open_session(&agent, &session(&c, "c").ask())
        .await
        .unwrap_err();
    assert!(matches!(error, OpenError::Full { .. }), "{error:?}");
    assert_eq!(r.fake.count("ListActors"), 1, "{:?}", r.fake.calls());
    assert!(open_calls(&r.fake).is_empty(), "{:?}", r.fake.calls());
}

#[tokio::test]
async fn opens_that_race_for_the_last_places_under_sessions_max_make_only_those() {
    let r = rig().await;
    let agent = bounded(3, 200);
    let c = caller("support/nightly-triage");
    r.driver
        .open_session(&agent, &session(&c, "a").ask())
        .await
        .unwrap();
    // A new leader holds no count: the first open of the race lists, under
    // the agent's lock, and the others wait for it.
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    r.driver.leadership().give_back().await.unwrap();
    assert!(standby.leadership().renew().await.is_ok());
    r.fake.forget_calls();
    r.fake.delay("CreateActor", Duration::from_millis(200));
    let asks = [
        session(&c, "x"),
        session(&c, "y"),
        session(&c, "z"),
        session(&c, "w"),
    ];
    let asked: Vec<_> = asks.iter().map(|a| a.ask()).collect();
    let opened =
        futures::future::join_all(asked.iter().map(|a| standby.open_session(&agent, a))).await;
    let made = opened.iter().filter(|o| o.is_ok()).count();
    let refused = opened
        .iter()
        .filter(|o| matches!(o, Err(OpenError::Full { max: 3, .. })))
        .count();
    assert_eq!((made, refused), (2, 2), "{opened:?}");
    assert_eq!(r.fake.count("CreateActor"), 2, "{:?}", r.fake.calls());
    assert_eq!(r.fake.count("ListActors"), 1, "{:?}", r.fake.calls());
    assert_eq!(standby.sessions(&agent.agent).await.unwrap().len(), 3);
}

/// S46 a: with the count known and full, a new session is refused after the
/// one `GetActor` that finds no actor, by [`Driver::find_session`] and by
/// [`Driver::open_session`] alike, and neither takes the agent's lock: the
/// test holds it. A session whose actor is there but not whole is no new
/// session: it is still made whole, under the lock, as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_agent_refuses_a_new_session_before_its_lock_and_still_mends_a_half_made_one() {
    let r = rig().await;
    let agent = bounded(1, 200);
    let c = caller("support/nightly-triage");
    // "a", half made: its actor, without a policy.
    r.fake
        .fail("CreateActorEgressPolicy", Code::Unavailable, "no", 3);
    r.fake.fail("DeleteActor", Code::Unavailable, "no", 3);
    r.driver
        .open_session(&agent, &session(&c, "a").ask())
        .await
        .unwrap_err();
    assert_eq!(r.fake.actors(TEAM).len(), 1);
    // A pass sets the count: one session, the agent's sessions.max.
    let stamp = r.driver.count_stamp();
    let actors = r.driver.actors().await.unwrap();
    r.driver.recount(stamp, &actors);
    r.fake.forget_calls();
    let held = r.driver.hold_lock(&agent.agent).await;
    let b = session(&c, "b");
    let found = r.driver.find_session(&agent, &b.ask()).await.unwrap_err();
    assert!(matches!(found, OpenError::Full { max: 1, .. }), "{found:?}");
    let opened = tokio::time::timeout(
        Duration::from_secs(5),
        r.driver.open_session(&agent, &b.ask()),
    )
    .await
    .expect("the open waited on the agent's lock")
    .unwrap_err();
    assert!(
        matches!(opened, OpenError::Full { max: 1, .. }),
        "{opened:?}"
    );
    assert_eq!(
        r.fake.calls(),
        ["GetActor", "GetActor"],
        "one read each, nothing else"
    );
    assert_eq!(
        r.driver.lock_users(&agent.agent),
        1,
        "the test's guard alone"
    );
    drop(held);
    // "a" is not whole: found as not there, and opened whole, not refused.
    let a = session(&c, "a");
    assert!(
        r.driver
            .find_session(&agent, &a.ask())
            .await
            .unwrap()
            .is_none()
    );
    let mended = r.driver.open_session(&agent, &a.ask()).await.unwrap();
    assert_eq!(
        (mended.created, mended.egress),
        (false, EgressOutcome::Created)
    );
    assert_eq!(r.fake.count("CreateActor"), 0);
}

/// S46 a: a counted delete under way stops the early check. The agent is
/// full; a delete of one of its sessions holds the agent's lock, its
/// `DeleteActor` in flight; an open of a new name made meanwhile is not
/// refused from the full count in memory: it waits for the lock, and is made
/// once the delete has freed its place, as before the early check.
#[tokio::test]
async fn a_new_session_asked_for_during_a_delete_is_made_once_the_delete_ends() {
    let r = rig().await;
    let agent = bounded(2, 200);
    r.driver
        .open_session(&agent, &candidate("a").ask())
        .await
        .unwrap();
    let p = r
        .driver
        .open_session(&agent, &candidate("p").ask())
        .await
        .unwrap();
    r.fake.forget_calls();
    r.fake.delay("DeleteActor", Duration::from_millis(300));
    let b = candidate("b");
    let (deleted, opened) =
        tokio::join!(r.driver.delete_candidate(&agent, p.actor.name()), async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while r.fake.count("DeleteActor") == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the delete reached DeleteActor");
            r.driver.open_session(&agent, &b.ask()).await
        });
    assert_eq!(deleted.unwrap(), Deleted::Now);
    let opened = opened.expect("refused while the delete was under way");
    assert!(opened.created);
    assert_eq!(
        r.fake.calls()[..3],
        ["GetActor", "DeleteActor", "GetActor"],
        "the open's read came while the delete was in flight"
    );
    assert_eq!(r.fake.count("CreateActor"), 1, "{:?}", r.fake.calls());
    assert_eq!(
        r.fake.count("ListActors"),
        0,
        "the count followed the delete"
    );
}

/// S46 a: a count of an earlier term refuses nothing early. The agent is
/// full in one term; the lease goes to the other replica, which deletes the
/// session, and comes back: in its new term this replica reads the count
/// again, under the lock, and makes the new session.
#[tokio::test]
async fn a_full_count_of_an_earlier_term_refuses_nothing_in_the_next() {
    let r = rig().await;
    let agent = bounded(1, 200);
    let c = caller("support/nightly-triage");
    let a = r
        .driver
        .open_session(&agent, &session(&c, "a").ask())
        .await
        .unwrap();
    let error = r
        .driver
        .open_session(&agent, &session(&c, "b").ask())
        .await
        .unwrap_err();
    assert!(matches!(error, OpenError::Full { max: 1, .. }), "{error:?}");
    let term = r.driver.leadership().term();
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    r.driver.leadership().give_back().await.unwrap();
    assert!(standby.leadership().renew().await.is_ok());
    assert_eq!(
        standby.delete_session(&a.actor).await.unwrap(),
        Deleted::Now
    );
    standby.leadership().give_back().await.unwrap();
    r.driver.leadership().renew().await.unwrap();
    assert!(r.driver.leadership().acting());
    assert!(r.driver.leadership().term() > term);
    r.fake.forget_calls();
    let b = session(&c, "b");
    assert!(
        r.driver
            .find_session(&agent, &b.ask())
            .await
            .unwrap()
            .is_none()
    );
    let opened = r.driver.open_session(&agent, &b.ask()).await.unwrap();
    assert!(opened.created);
    assert_eq!(
        r.fake.count("ListActors"),
        1,
        "the new term's count is listed: {:?}",
        r.fake.calls()
    );
}
