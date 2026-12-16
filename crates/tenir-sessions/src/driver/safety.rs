// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The driver opens, finds and changes sessions safely: the rules of who may
//! ask, candidate sessions, the cap as one step, no actor left behind, the
//! reach of every session, a refused move, and what the stand-in shows of
//! Substrate's states. Against the stand-in, which follows what was seen on
//! real clusters; no test may leave a refusal it counts behind.

use std::time::Duration;

use tenir_record::agent::Per;
use tenir_substrate::control::ActorExt;
use tonic::Code;

use super::tests::{
    Rig, caller, driver_of, notes, notes_file, open_calls, rig, rig_on, template_of, v,
};
use super::*;
use crate::ask::{Answer, BadRequest, OpenError, Refusal};
use crate::caller::{DoorClaims, VerifiedCaller};
use crate::testing::{Asking, TEAM, agent_file, bare, from_actor, read, scenario, session, tenant};

fn nightly() -> Caller {
    caller("support/nightly-triage")
}

async fn open(r: &Rig, agent: &DriverFile, asking: &Asking) -> Result<Opened, OpenError> {
    r.driver.open_session(agent, &asking.ask()).await
}

/// A running session of `agent`: opened, then resumed as the router would.
async fn running(r: &Rig, agent: &DriverFile, name: &str) -> String {
    let actor = open(r, agent, &session(&nightly(), name))
        .await
        .unwrap()
        .actor
        .name()
        .to_owned();
    r.control.resume_actor(TEAM, &actor).await.unwrap();
    actor
}

fn state(r: &Rig, actor: &str) -> ate::ActorState {
    r.fake.actor(TEAM, actor).unwrap().state()
}

// ---- Who is asking ----

#[tokio::test]
async fn a_caller_the_agent_does_not_list_is_refused_without_a_call() {
    let r = rig().await;
    r.fake.forget_calls();
    let stranger = caller("support/stranger");
    let error = open(&r, &notes(), &session(&stranger, "a"))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, OpenError::Refused(Refusal::NotACaller { caller, .. }) if caller == "support/stranger"),
        "{error:?}"
    );
    assert_eq!(error.answer(), Answer::Refuse);
    assert_eq!(error.answer().status(), 403);
    assert!(r.fake.calls().is_empty(), "{:?}", r.fake.calls());
}

#[tokio::test]
async fn a_listed_workload_is_its_team_s_and_a_listed_pod_matches_whole() {
    let r = rig().await;
    let agent = notes();
    r.fake.forget_calls();
    let asking = |caller: VerifiedCaller| Asking {
        caller,
        route: Route::Serving,
        session: Some("a".into()),
        tenant: None,
    };
    // `support/nightly-triage` is listed; another team's workload of that
    // name is not.
    let other_team = from_actor("actor/growth/nightly-triage--20261120t070003-7f3a");
    let error = open(&r, &agent, &asking(other_team)).await.unwrap_err();
    assert!(
        matches!(&error, OpenError::Refused(Refusal::NotACaller { caller, .. }) if caller == "growth/nightly-triage"),
        "{error:?}"
    );
    // `pod:support/helpdesk` is listed; pods that almost match are not.
    for subject in [
        "system:serviceaccount:support:helpdesk2",
        "system:serviceaccount:support:helpdes",
        "system:serviceaccount:support-x:helpdesk",
        "system:serviceaccount:supp:helpdesk",
        "system:serviceaccount:helpdesk:support",
    ] {
        let pod = VerifiedCaller::from_door(DoorClaims {
            pod: Some(crate::caller::TokenClaims::projected(subject)),
            actor: None,
        })
        .unwrap();
        let error = open(&r, &agent, &asking(pod)).await.unwrap_err();
        assert!(
            matches!(&error, OpenError::Refused(Refusal::NotACaller { .. })),
            "{subject}: {error:?}"
        );
    }
    assert!(r.fake.calls().is_empty(), "{:?}", r.fake.calls());
}

#[tokio::test]
async fn a_per_session_agent_needs_a_session_and_takes_no_tenant() {
    let r = rig().await;
    let agent = notes();
    let error = open(&r, &agent, &bare(&nightly())).await.unwrap_err();
    assert!(
        matches!(error, OpenError::BadRequest(BadRequest::NoSession { .. })),
        "{error:?}"
    );
    assert_eq!(error.answer().status(), 400);
    let error = open(&r, &agent, &tenant(&nightly(), "acme"))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            OpenError::BadRequest(BadRequest::NotTaken {
                header: "Tenir-Tenant",
                per: Per::Session,
                ..
            })
        ),
        "{error:?}"
    );
    let error = open(&r, &agent, &session(&nightly(), "a b"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, OpenError::BadRequest(BadRequest::BadName(_))),
        "{error:?}"
    );
    assert!(r.fake.actors(TEAM).is_empty());
}

/// `notes`, per tenant, with `pod:support/helpdesk` alone trusted to name
/// tenants.
fn per_tenant() -> DriverFile {
    let mut f = notes_file();
    f.settings.per = Per::Tenant;
    f.settings.tenants_from = vec![caller("pod:support/helpdesk")];
    read(&f)
}

#[tokio::test]
async fn only_a_caller_in_tenants_from_names_a_tenant_and_any_caller_is_its_own() {
    let r = rig().await;
    let agent = per_tenant();
    // The nightly task is a caller, and not trusted with tenants.
    let error = open(&r, &agent, &tenant(&nightly(), "acme"))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, OpenError::Refused(Refusal::NotATenantSource { caller, .. }) if caller == "support/nightly-triage"),
        "{error:?}"
    );
    assert_eq!(error.answer(), Answer::Refuse);
    // It is its own tenant without tenantsFrom.
    let own = open(&r, &agent, &bare(&nightly())).await.unwrap();
    assert!(own.created);
    // The trusted caller names the tenant.
    let helpdesk = caller("pod:support/helpdesk");
    let named = open(&r, &agent, &tenant(&helpdesk, "acme")).await.unwrap();
    assert!(named.created);
    assert_ne!(named.actor.name(), own.actor.name());
    // A tenant agent takes no session name.
    let error = open(&r, &agent, &session(&helpdesk, "a"))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            OpenError::BadRequest(BadRequest::NotTaken {
                header: "Tenir-Session",
                ..
            })
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn the_scenario_account_calls_the_candidate_route_alone_and_nobody_else_does() {
    let r = rig().await;
    let mut f = notes_file();
    // Even listed among the callers, the scenario account does not serve.
    f.settings.callers.push(scenario());
    let agent = read(&f);
    let error = open(&r, &agent, &session(&scenario(), "s1"))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            OpenError::Refused(Refusal::ScenarioAccountServes { .. })
        ),
        "{error:?}"
    );
    let error = open(&r, &agent, &session(&nightly(), "s1").on("v2"))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, OpenError::Refused(Refusal::CandidateRoute { caller, .. }) if caller == "support/nightly-triage"),
        "{error:?}"
    );
    assert!(r.fake.actors(TEAM).is_empty());
    let opened = open(&r, &agent, &session(&scenario(), "s1").on("v2"))
        .await
        .unwrap();
    assert_eq!(opened.kind, Kind::Candidate);
}

#[tokio::test]
async fn a_task_s_runs_share_a_session_and_its_proofs_never_reach_it() {
    let r = rig().await;
    let agent = notes();
    let asking = |subject: &str| Asking {
        caller: from_actor(subject),
        route: Route::Serving,
        session: Some("a".into()),
        tenant: None,
    };
    // A real run of the nightly task opens its session `a`.
    let real = open(
        &r,
        &agent,
        &asking("actor/support/nightly-triage--20261120t070003-7f3a"),
    )
    .await
    .unwrap();
    assert!(real.created);
    // Another real run of the same task finds it: the session is the task's.
    let again = open(
        &r,
        &agent,
        &asking("actor/support/nightly-triage--20261121t070003-0001"),
    )
    .await
    .unwrap();
    assert!(!again.created);
    assert_eq!(again.actor.name(), real.actor.name());
    // A scenario run of the task is admitted as the task, and the same
    // session name gives it an actor of its own: it cannot read
    // or change what real runs keep.
    let scenario_run = open(
        &r,
        &agent,
        &asking("actor/support/nightly-triage--s1f2e3d-20261120t070003-7f3a"),
    )
    .await
    .unwrap();
    assert!(scenario_run.created);
    assert_ne!(scenario_run.actor.name(), real.actor.name());
    // Another scenario run of the task shares the scenario runs' session.
    let scenario_again = open(
        &r,
        &agent,
        &asking("actor/support/nightly-triage--s0a0b0c-20261121t070003-0001"),
    )
    .await
    .unwrap();
    assert_eq!(scenario_again.actor.name(), scenario_run.actor.name());
    // A trial run is a proof of its own kind.
    let trial = open(
        &r,
        &agent,
        &asking("actor/support/nightly-triage--t214-20261120t070003-7f3a"),
    )
    .await
    .unwrap();
    assert!(trial.created);
    assert_ne!(trial.actor.name(), real.actor.name());
    assert_ne!(trial.actor.name(), scenario_run.actor.name());
    assert_eq!(r.fake.actors(TEAM).len(), 3);
}

#[tokio::test]
async fn an_agent_calling_from_a_candidate_session_is_apart_from_its_serving_sessions() {
    let r = rig().await;
    let mut f = notes_file();
    f.settings.callers.push(caller("support/digest"));
    let agent = read(&f);
    let asking = |subject: &str| Asking {
        caller: from_actor(subject),
        route: Route::Serving,
        session: Some("a".into()),
        tenant: None,
    };
    let serving = open(
        &r,
        &agent,
        &asking("actor/support/digest--0123456789abcdef0123"),
    )
    .await
    .unwrap();
    let other_serving = open(
        &r,
        &agent,
        &asking("actor/support/digest--fedcba98765432100123"),
    )
    .await
    .unwrap();
    assert_eq!(other_serving.actor.name(), serving.actor.name());
    let candidate = open(
        &r,
        &agent,
        &asking("actor/support/digest--p0123456789abcdef0123"),
    )
    .await
    .unwrap();
    assert!(candidate.created);
    assert_ne!(candidate.actor.name(), serving.actor.name());
}

#[tokio::test]
async fn a_proof_names_a_tenant_of_its_own_kind_and_never_a_serving_one() {
    let r = rig().await;
    let mut f = notes_file();
    f.settings.per = Per::Tenant;
    f.settings.tenants_from = vec![nightly(), caller("pod:support/helpdesk")];
    let agent = read(&f);
    let named = |subject: &str, tenant: Option<&str>| Asking {
        caller: from_actor(subject),
        route: Route::Serving,
        session: None,
        tenant: tenant.map(Into::into),
    };
    let run = "actor/support/nightly-triage--20261120t070003-7f3a";
    let scenario_run = "actor/support/nightly-triage--s1f2e3d-20261120t070003-7f3a";
    // The tenant `acme`, as a real run and a trusted pod name it: one actor.
    let acme = open(&r, &agent, &named(run, Some("acme"))).await.unwrap();
    let by_pod = open(&r, &agent, &tenant(&caller("pod:support/helpdesk"), "acme"))
        .await
        .unwrap();
    assert_eq!(by_pod.actor.name(), acme.actor.name());
    // A scenario run that names `acme` reaches the scenario runs' `acme`.
    let proof = open(&r, &agent, &named(scenario_run, Some("acme")))
        .await
        .unwrap();
    assert!(proof.created);
    assert_ne!(proof.actor.name(), acme.actor.name());
    // A trial run's `acme` is apart from both.
    let trial = open(
        &r,
        &agent,
        &named(
            "actor/support/nightly-triage--t214-20261120t070003-7f3a",
            Some("acme"),
        ),
    )
    .await
    .unwrap();
    assert_ne!(trial.actor.name(), acme.actor.name());
    assert_ne!(trial.actor.name(), proof.actor.name());
    // As its own tenant, a scenario run is not the task's real runs.
    let own = open(&r, &agent, &named(run, None)).await.unwrap();
    let proof_own = open(&r, &agent, &named(scenario_run, None)).await.unwrap();
    assert_ne!(own.actor.name(), proof_own.actor.name());
}

// ---- Candidate sessions ----

#[tokio::test]
async fn a_candidate_session_opens_on_the_version_its_route_names() {
    let r = rig().await;
    let agent = notes();
    let on_v2 = open(&r, &agent, &session(&scenario(), "s1").on("v2"))
        .await
        .unwrap();
    assert_eq!(on_v2.actor.template(), template_of(&agent, "v2"));
    assert!(r.fake.egress(TEAM, on_v2.actor.name()).is_some());
    // The same session name on another version is another actor.
    let on_v1 = open(&r, &agent, &session(&scenario(), "s1").on("v1"))
        .await
        .unwrap();
    assert!(on_v1.created);
    assert_eq!(on_v1.actor.template(), template_of(&agent, "v1"));
    assert_ne!(on_v1.actor.name(), on_v2.actor.name());
    // And the serving session of the same name is neither.
    let serving = open(&r, &agent, &session(&nightly(), "s1")).await.unwrap();
    assert_eq!(serving.kind, Kind::Serving);
    assert_ne!(serving.actor.name(), on_v1.actor.name());
    // A version the file does not hold: 404.
    r.fake.forget_calls();
    let error = open(&r, &agent, &session(&scenario(), "s1").on("v9"))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, OpenError::NoSuchVersion { version, .. } if version == "v9"),
        "{error:?}"
    );
    assert_eq!(error.answer().status(), 404);
    assert!(r.fake.calls().is_empty());
}

#[tokio::test]
async fn a_candidate_version_that_cannot_be_used_opens_nothing() {
    let r = rig().await;
    let mut f = notes_file();
    f.templates[1].template.resources.limits.memory_bytes = 0;
    crate::testing::renamed(&f.agent, &mut f.templates[1]);
    let agent = read(&f);
    r.fake.forget_calls();
    let error = open(&r, &agent, &session(&scenario(), "s1").on("v2"))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, OpenError::VersionUnusable { version, why: Unusable::InFile(_), .. } if version == "v2"),
        "{error:?}"
    );
    assert_eq!(error.answer(), Answer::VersionUnusable);
    assert!(open_calls(&r.fake).is_empty(), "{:?}", r.fake.calls());
}

#[tokio::test]
async fn candidate_sessions_do_not_count_towards_the_cap_and_have_one_of_their_own() {
    let r = rig().await;
    let agent = file_with_max(2);
    open(&r, &agent, &session(&nightly(), "a")).await.unwrap();
    for name in ["s1", "s2"] {
        open(&r, &agent, &session(&scenario(), name).on("v2"))
            .await
            .unwrap();
    }
    open(&r, &agent, &session(&nightly(), "b")).await.unwrap();
    for asking in [
        session(&nightly(), "c"),
        session(&scenario(), "s3").on("v2"),
    ] {
        let error = open(&r, &agent, &asking).await.unwrap_err();
        assert!(matches!(error, OpenError::Full { max: 2, .. }), "{error:?}");
        assert_eq!(error.answer().status(), 429);
    }
    assert_eq!(r.fake.actors(TEAM).len(), 4);
}

fn file_with_max(max: u32) -> DriverFile {
    let mut f = agent_file(
        "notes",
        &[("v1", &["/data"]), ("v2", &["/data"])],
        "v1",
        max,
    );
    // These tests are about `sessions.max` and a pass, not `atOnce`:
    // it is never the lower bound here.
    f.settings.at_once = f.settings.at_once.max(max);
    read(&f)
}

#[tokio::test]
async fn candidate_sessions_are_listed_with_their_versions_and_deleted_alone() {
    let r = rig().await;
    let agent = notes();
    let serving = open(&r, &agent, &session(&nightly(), "a")).await.unwrap();
    let candidate = open(&r, &agent, &session(&scenario(), "s1").on("v2"))
        .await
        .unwrap();
    let listed = r.driver.candidate_sessions(&agent).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].actor.name(), candidate.actor.name());
    assert_eq!(listed[0].version, Some(v("v2")));
    assert_eq!(listed[0].created, Some(r.fake.now()));
    assert_eq!(listed[0].changed, Some(r.fake.now()));
    // A serving session is not a candidate's to delete.
    let error = r
        .driver
        .delete_candidate(&agent, serving.actor.name())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::NotACandidate { .. }), "{error:?}");
    assert_eq!(
        r.driver
            .delete_candidate(&agent, candidate.actor.name())
            .await
            .unwrap(),
        Deleted::Now
    );
    assert!(r.fake.egress(TEAM, candidate.actor.name()).is_none());
    // A repeat after a lost answer finds it gone.
    assert_eq!(
        r.driver
            .delete_candidate(&agent, candidate.actor.name())
            .await
            .unwrap(),
        Deleted::AlreadyGone
    );
    assert!(
        r.driver
            .candidate_sessions(&agent)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(r.fake.actors(TEAM).len(), 1);
}

#[tokio::test]
async fn a_delete_names_the_actor_it_read_and_leaves_a_later_one_alone() {
    let r = rig().await;
    let agent = notes();
    let asking = session(&scenario(), "s1").on("v2");
    let first = open(&r, &agent, &asking).await.unwrap().actor;
    // The session goes, and a concurrent open makes it again under the same
    // name: a new actor, with another uid.
    r.control
        .delete_actor(TEAM, first.name(), first.uid())
        .await
        .unwrap();
    let again = open(&r, &agent, &asking).await.unwrap().actor;
    assert_eq!(again.name(), first.name());
    assert_ne!(again.uid(), first.uid());
    // A delete of the session as first read, as a repeat after a lost answer
    // would send it, removes nothing.
    let _held = r.driver.lock(&agent.agent).await;
    assert_eq!(
        r.driver.delete_session(&first).await.unwrap(),
        Deleted::AlreadyGone
    );
    drop(_held);
    let held = r.fake.actor(TEAM, again.name()).unwrap();
    assert_eq!(held.uid(), again.uid());
    assert!(r.fake.egress(TEAM, again.name()).is_some());
    // The delete went with the uid it read.
    assert_eq!(r.fake.count("DeleteActor"), 2);
}

#[tokio::test]
async fn a_session_substrate_is_still_deleting_is_try_later_for_an_open() {
    let r = rig().await;
    let agent = notes();
    let opened = open(&r, &agent, &session(&nightly(), "a")).await.unwrap();
    r.fake
        .set_state(TEAM, opened.actor.name(), ate::ActorState::Deleting);
    let error = open(&r, &agent, &session(&nightly(), "a"))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, OpenError::Later(Error::Deleting { .. })),
        "{error:?}"
    );
    assert_eq!(error.answer(), Answer::TryLater);
}

#[tokio::test]
async fn find_session_finds_a_session_only_when_it_is_whole() {
    let r = rig().await;
    let agent = notes();
    let asking = session(&nightly(), "a");
    // Not there.
    assert_eq!(
        r.driver.find_session(&agent, &asking.ask()).await.unwrap(),
        None
    );
    // Half made: its actor, and no policy. Not there yet.
    let name = half_made(&r, &agent).await;
    r.fake.forget_calls();
    assert_eq!(
        r.driver.find_session(&agent, &asking.ask()).await.unwrap(),
        None
    );
    assert_eq!(
        r.fake.calls(),
        ["GetActor", "GetActorEgressPolicy"],
        "two calls at most"
    );
    // Opened: whole.
    open(&r, &agent, &asking).await.unwrap();
    let found = r
        .driver
        .find_session(&agent, &asking.ask())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.actor.name(), name);
    assert_eq!(found.kind, Kind::Serving);
    // A policy of other rules than the file's: not there yet, until an open
    // or a pass brings it to them.
    r.control
        .replace_egress_policy(TEAM, &name, &[])
        .await
        .unwrap();
    assert_eq!(
        r.driver.find_session(&agent, &asking.ask()).await.unwrap(),
        None
    );
    let reopened = open(&r, &agent, &asking).await.unwrap();
    assert_eq!(reopened.egress, EgressOutcome::Replaced);
    assert!(
        r.driver
            .find_session(&agent, &asking.ask())
            .await
            .unwrap()
            .is_some()
    );
    // Being deleted: not there.
    r.fake.set_state(TEAM, &name, ate::ActorState::Deleting);
    assert_eq!(
        r.driver.find_session(&agent, &asking.ask()).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn a_template_the_driver_cannot_write_is_a_version_it_cannot_use() {
    let r = rig().await;
    let mut agent = notes();
    // A memory limit past what Substrate's API holds. The driver's read
    // refuses one, so it reaches the driver only by a fault of its own.
    agent.versions[1]
        .template
        .as_mut()
        .unwrap()
        .template
        .resources
        .limits
        .memory_bytes = u64::MAX;
    let made = r.driver.ensure_templates(&agent).await.unwrap();
    assert_eq!(made[0].made, Ok(Made::Created));
    assert!(
        matches!(&made[1].made, Err(Unusable::Unconvertible { why }) if why.contains("memory")),
        "{:?}",
        made[1]
    );
    let error = open(&r, &agent, &session(&scenario(), "s1").on("v2"))
        .await
        .unwrap_err();
    assert_eq!(error.answer(), Answer::VersionUnusable, "{error:?}");
    assert_eq!(error.answer().status(), 503);
    // A move to it is refused the same way, and asks nothing.
    let serving = open(&r, &agent, &session(&nightly(), "a")).await.unwrap();
    let error = r
        .driver
        .move_to(&agent, serving.actor.name(), &v("v2"))
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            Error::VersionUnusable {
                why: Unusable::Unconvertible { .. },
                ..
            }
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_suspend_of_a_suspended_session_asks_nothing() {
    let r = rig().await;
    let agent = notes();
    let opened = open(&r, &agent, &session(&nightly(), "a")).await.unwrap();
    r.fake.forget_calls();
    let done = r
        .driver
        .suspend(&agent, opened.actor.name(), SuspendFor::Idle)
        .await
        .unwrap();
    assert!(matches!(done, Suspended::Done(_)), "{done:?}");
    assert_eq!(r.fake.count("SuspendActor"), 0);
}

// ---- The cap is one step ----

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_opens_do_not_go_over_the_cap() {
    let r = rig().await;
    let agent = file_with_max(3);
    // Each open would pass the count before any other created, without the
    // lock: the count is slow, and so is the create.
    r.fake.delay("ListActors", Duration::from_millis(20));
    r.fake.delay("CreateActor", Duration::from_millis(20));
    let asked: Vec<Asking> = (0..8)
        .map(|i| session(&nightly(), &format!("s{i}")))
        .collect();
    let a: Vec<_> = asked.iter().map(Asking::ask).collect();
    let d = &r.driver;
    let all = tokio::join!(
        d.open_session(&agent, &a[0]),
        d.open_session(&agent, &a[1]),
        d.open_session(&agent, &a[2]),
        d.open_session(&agent, &a[3]),
        d.open_session(&agent, &a[4]),
        d.open_session(&agent, &a[5]),
        d.open_session(&agent, &a[6]),
        d.open_session(&agent, &a[7]),
    );
    let all = [all.0, all.1, all.2, all.3, all.4, all.5, all.6, all.7];
    let opened = all.iter().filter(|o| o.is_ok()).count();
    let full = all
        .iter()
        .filter(|o| matches!(o, Err(OpenError::Full { max: 3, .. })))
        .count();
    assert_eq!((opened, full), (3, 5), "{all:?}");
    assert_eq!(r.fake.actors(TEAM).len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lease_lost_while_an_open_counts_creates_nothing() {
    let r = rig().await;
    let agent = notes();
    // The count is slow; the lease goes while it runs.
    r.fake.delay("ListActors", Duration::from_millis(200));
    let asking = session(&nightly(), "a");
    let (opened, ()) = tokio::join!(open(&r, &agent, &asking), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        r.driver.leadership().give_back().await.unwrap();
    });
    let error = opened.unwrap_err();
    assert!(
        matches!(&error, OpenError::Later(Error::NotLeader { .. })),
        "{error:?}"
    );
    assert_eq!(r.fake.count("ListActors"), 1, "{:?}", r.fake.calls());
    assert!(open_calls(&r.fake).is_empty(), "{:?}", r.fake.calls());
    assert!(r.fake.actors(TEAM).is_empty());
}

#[tokio::test]
async fn a_new_session_is_counted_in_memory_and_the_list_is_the_truth_after_a_lease_change() {
    let r = rig().await;
    let agent = file_with_max(2);
    open(&r, &agent, &session(&nightly(), "a")).await.unwrap();
    assert_eq!(r.fake.count("ListActors"), 1);
    // Within the term, the next open counts in memory.
    open(&r, &agent, &session(&nightly(), "b")).await.unwrap();
    assert_eq!(r.fake.count("ListActors"), 1);
    let error = open(&r, &agent, &session(&nightly(), "c"))
        .await
        .unwrap_err();
    assert!(matches!(error, OpenError::Full { max: 2, .. }), "{error:?}");
    assert_eq!(r.fake.count("ListActors"), 1);
    // A session deleted behind the driver's back (by hand): the count is
    // stale until a pass lists the actors.
    let b = r.fake.actors(TEAM)[1].clone();
    r.control
        .delete_actor(TEAM, b.name(), b.uid())
        .await
        .unwrap();
    let stamp = r.driver.count_stamp();
    let actors = r.driver.actors().await.unwrap();
    r.driver.recount(stamp, &actors);
    open(&r, &agent, &session(&nightly(), "c")).await.unwrap();
    assert_eq!(held(&r), Some(2));
    // A pass whose list is older than a change does not correct the counts:
    // the pass stamps and lists two sessions, then the
    // driver deletes one, then the pass hands in its list. Without the
    // guard the count would go back to 2, and "d" be refused.
    let stamp = r.driver.count_stamp();
    let before = r.driver.actors().await.unwrap();
    assert_eq!(before.len(), 2);
    let c = r.fake.actors(TEAM)[0].clone();
    assert_eq!(r.driver.delete_session(&c).await.unwrap(), Deleted::Now);
    assert_eq!(held(&r), Some(1));
    r.driver.recount(stamp, &before);
    assert_eq!(held(&r), Some(1), "the older list was not used");
    open(&r, &agent, &session(&nightly(), "d")).await.unwrap();
    let error = open(&r, &agent, &session(&nightly(), "e"))
        .await
        .unwrap_err();
    assert!(matches!(error, OpenError::Full { max: 2, .. }), "{error:?}");
    // A list newer than every change is used.
    let stamp = r.driver.count_stamp();
    let now = r.driver.actors().await.unwrap();
    r.driver.recount(stamp, &now);
    assert_eq!(held(&r), Some(2));
    // After a time without the lease, the next open lists again.
    let lists = r.fake.count("ListActors");
    r.driver.leadership().give_back().await.unwrap();
    r.driver.leadership().renew().await.unwrap();
    let d = r.fake.actors(TEAM)[0].clone();
    r.control
        .delete_actor(TEAM, d.name(), d.uid())
        .await
        .unwrap();
    open(&r, &agent, &session(&nightly(), "e")).await.unwrap();
    assert_eq!(r.fake.count("ListActors"), lists + 1);
}

/// The driver's count of `notes`' serving sessions, as it holds it now.
fn held(r: &Rig) -> Option<usize> {
    r.driver.counts().held.get("notes").map(|h| h.serving)
}

/// A delete that races a pass. The pass stamps, the
/// delete lands in Substrate, the pass lists (without the actor) and hands
/// in its list, and only then does the delete finish its read-back. The
/// count ends at the truth, not one below it, and the cap holds. The same
/// when the delete starts before the pass stamps. Without the mark at the
/// delete's start, the list would be used and the delete then subtract
/// again: the count would be 0 and a third session would open.
#[tokio::test]
async fn a_delete_that_races_a_pass_leaves_the_count_true() {
    for stamp_first in [true, false] {
        let r = rig().await;
        let agent = file_with_max(2);
        open(&r, &agent, &session(&nightly(), "a")).await.unwrap();
        open(&r, &agent, &session(&nightly(), "b")).await.unwrap();
        assert_eq!(held(&r), Some(2));
        let b = r.fake.actors(TEAM)[1].clone();
        // The delete's read-back waits, so the pass runs in between: a
        // second, in real time (the stand-in's server is real), wide enough
        // that a slow runner still lists while it waits.
        r.fake.delay("GetActor", Duration::from_secs(1));
        let early = stamp_first.then(|| r.driver.count_stamp());
        let pass = async {
            while r.fake.count("DeleteActor") == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let stamp = early.unwrap_or_else(|| r.driver.count_stamp());
            let listed = r.driver.actors().await.unwrap();
            assert_eq!(listed.len(), 1, "the delete has landed");
            // The race is run, not skipped: the delete is still under way
            // (its read-back waits), so its own end has not moved the count.
            assert_eq!(r.fake.in_server("GetActor"), 1, "the read-back waits");
            assert_eq!(held(&r), Some(2));
            r.driver.recount(stamp, &listed);
        };
        let (deleted, ()) = tokio::join!(r.driver.delete_session(&b), pass);
        assert_eq!(deleted.unwrap(), Deleted::Now);
        assert_eq!(held(&r), Some(1), "stamp first: {stamp_first}");
        r.fake.delay("GetActor", Duration::ZERO);
        open(&r, &agent, &session(&nightly(), "c")).await.unwrap();
        let error = open(&r, &agent, &session(&nightly(), "d"))
            .await
            .unwrap_err();
        assert!(matches!(error, OpenError::Full { max: 2, .. }), "{error:?}");
    }
}

/// An open whose future is dropped between the start of its counted
/// create and its end (the door's check times out and drops its handler)
/// does not leave the change under way for good: the next pass corrects the
/// agent's count. Here a session is deleted behind the driver's back while
/// the count says 2: the pass's list says 1, and is used.
#[tokio::test]
async fn an_open_dropped_in_the_middle_of_its_create_leaves_the_count_correctable() {
    let r = rig().await;
    let agent = file_with_max(3);
    open(&r, &agent, &session(&nightly(), "a")).await.unwrap();
    open(&r, &agent, &session(&nightly(), "b")).await.unwrap();
    assert_eq!(held(&r), Some(2));
    // The create waits in the server; the open is dropped while it waits.
    r.fake.delay("CreateActor", Duration::from_secs(30));
    let asking = session(&nightly(), "c");
    let dropped = tokio::time::timeout(Duration::from_secs(10), async {
        let opening = open(&r, &agent, &asking);
        tokio::pin!(opening);
        loop {
            tokio::select! {
                opened = &mut opening => panic!("the open ended: {opened:?}"),
                () = tokio::time::sleep(Duration::from_millis(5)) => {
                    if r.fake.in_server("CreateActor") == 1 {
                        break;
                    }
                }
            }
        }
        // `opening` is dropped here, between the start and the end.
    })
    .await;
    assert!(dropped.is_ok(), "the create reached the server");
    r.fake.delay("CreateActor", Duration::ZERO);
    assert_eq!(held(&r), None, "an outcome nobody knows forgets the count");
    // Behind the driver's back, one session goes.
    let b = r.fake.actors(TEAM)[1].clone();
    r.control
        .delete_actor(TEAM, b.name(), b.uid())
        .await
        .unwrap();
    // The next pass lists and corrects the count.
    let stamp = r.driver.count_stamp();
    let listed = r.driver.actors().await.unwrap();
    assert_eq!(listed.len(), 1, "the dropped create made nothing");
    r.driver.recount(stamp, &listed);
    assert_eq!(held(&r), Some(1));
    // And the cap holds by it: two more open, the next is refused.
    open(&r, &agent, &session(&nightly(), "c")).await.unwrap();
    open(&r, &agent, &session(&nightly(), "d")).await.unwrap();
    let error = open(&r, &agent, &session(&nightly(), "e"))
        .await
        .unwrap_err();
    assert!(matches!(error, OpenError::Full { max: 3, .. }), "{error:?}");
}

/// A delete that Substrate has taken and still works on. The stand-in
/// is set to keep the actor `DELETING` (ASSUMED in its table): the delete
/// says [`Deleted::Deleting`], forgets the agent's count so that the next
/// open lists, and an open of that session waits until the actor is gone.
#[tokio::test]
async fn a_delete_substrate_is_still_working_on_is_deleting() {
    let r = rig().await;
    let agent = file_with_max(2);
    open(&r, &agent, &session(&nightly(), "a")).await.unwrap();
    let a = r.fake.actors(TEAM)[0].clone();
    r.fake.delete_slowly(Duration::from_secs(10));
    assert_eq!(
        r.driver.delete_session(&a).await.unwrap(),
        Deleted::Deleting
    );
    assert_eq!(held(&r), None, "the count is forgotten");
    assert_eq!(r.fake.count("DeleteActorEgressPolicy"), 0);
    let error = open(&r, &agent, &session(&nightly(), "a"))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, OpenError::Later(Error::Deleting { .. })),
        "{error:?}"
    );
    // Once it is gone, with its policy, the session opens afresh, and the
    // count comes from a list.
    r.fake.advance(Duration::from_secs(10));
    let lists = r.fake.count("ListActors");
    let opened = open(&r, &agent, &session(&nightly(), "a")).await.unwrap();
    assert!(opened.created);
    assert_eq!(opened.egress, EgressOutcome::Created);
    assert_eq!(r.fake.count("ListActors"), lists + 1);
    assert_eq!(held(&r), Some(1));
}

/// A delete that takes the actor and leaves its egress policy behind
/// (the stand-in's setting, ASSUMED: the proto says the policy goes with
/// the actor). The driver reads back, finds the policy, and deletes it by
/// its own uid.
#[tokio::test]
async fn a_policy_a_delete_leaves_behind_is_deleted_by_its_uid() {
    let r = rig().await;
    let agent = file_with_max(2);
    open(&r, &agent, &session(&nightly(), "a")).await.unwrap();
    let a = r.fake.actors(TEAM)[0].clone();
    let policy_uid = r.fake.egress(TEAM, a.name()).unwrap().metadata.unwrap().uid;
    assert!(!policy_uid.is_empty());
    r.fake.delete_leaves_policy(true);
    assert_eq!(r.driver.delete_session(&a).await.unwrap(), Deleted::Now);
    // The policy's own uid was sent, the one it had before the delete (the
    // stand-in refuses a delete of a policy left behind that sends none).
    assert_eq!(r.fake.policy_deletes(), [policy_uid]);
    assert!(r.fake.egress(TEAM, a.name()).is_none(), "nothing is left");
    assert_eq!(held(&r), Some(0));
    // A later session under the name gets a policy of its own.
    let opened = open(&r, &agent, &session(&nightly(), "a")).await.unwrap();
    assert_eq!(opened.egress, EgressOutcome::Created);
}

// ---- No actor left behind ----

#[tokio::test]
async fn a_policy_substrate_refuses_leaves_no_actor() {
    let r = rig().await;
    let agent = notes();
    r.fake.fail(
        "CreateActorEgressPolicy",
        Code::InvalidArgument,
        "two rules tie",
        1,
    );
    let error = open(&r, &agent, &session(&nightly(), "a"))
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            OpenError::Fault(Error::Substrate(ControlError::Invalid(_)))
        ),
        "{error:?}"
    );
    assert!(r.fake.actors(TEAM).is_empty(), "the actor was undone");
    assert_eq!(r.fake.count("DeleteActor"), 1);
    // It counts towards nothing: the next open is a new session.
    assert!(
        open(&r, &agent, &session(&nightly(), "a"))
            .await
            .unwrap()
            .created
    );
}

#[tokio::test]
async fn a_policy_that_cannot_be_made_now_leaves_no_actor_and_says_try_later() {
    let r = rig().await;
    // The client's three attempts, each UNAVAILABLE.
    r.fake
        .fail("CreateActorEgressPolicy", Code::Unavailable, "no", 3);
    let error = open(&r, &notes(), &session(&nightly(), "a"))
        .await
        .unwrap_err();
    assert_eq!(error.answer(), Answer::TryLater, "{error:?}");
    assert!(r.fake.actors(TEAM).is_empty());
}

/// A session half made: its actor, without a policy, as a driver that died
/// between the two calls leaves it (here, the undo's delete fails too).
async fn half_made(r: &Rig, agent: &DriverFile) -> String {
    r.fake
        .fail("CreateActorEgressPolicy", Code::Unavailable, "no", 3);
    r.fake.fail("DeleteActor", Code::Unavailable, "no", 3);
    open(r, agent, &session(&nightly(), "a")).await.unwrap_err();
    let actors = r.fake.actors(TEAM);
    assert_eq!(actors.len(), 1);
    let name = actors[0].name().to_owned();
    assert!(r.fake.egress(TEAM, &name).is_none());
    name
}

#[tokio::test]
async fn a_later_open_of_a_half_made_session_makes_it_whole() {
    let r = rig().await;
    let agent = notes();
    let name = half_made(&r, &agent).await;
    let opened = open(&r, &agent, &session(&nightly(), "a")).await.unwrap();
    assert_eq!(opened.actor.name(), name);
    assert_eq!(
        (opened.created, opened.egress),
        (false, EgressOutcome::Created)
    );
    assert_eq!(
        r.fake.egress(TEAM, &name).unwrap().rules,
        convert::egress_rules(&agent.egress)
    );
}

#[tokio::test]
async fn the_next_pass_repairs_a_half_made_session_or_removes_it() {
    let r = rig().await;
    let agent = notes();
    let name = half_made(&r, &agent).await;
    let actors = r.driver.actors().await.unwrap();
    let done = r.driver.bring_reach(&agent, &actors).await;
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].actor, name);
    assert_eq!(
        *done[0].outcome.as_ref().unwrap(),
        ReachOutcome::Policy(EgressOutcome::Created)
    );
    assert!(r.fake.egress(TEAM, &name).is_some());

    // Half made again, and Substrate now refuses the policy for good: the
    // session never ran, so the pass removes it.
    let r = rig().await;
    let name = half_made(&r, &agent).await;
    r.fake.fail(
        "CreateActorEgressPolicy",
        Code::InvalidArgument,
        "two rules tie",
        1,
    );
    let actors = r.driver.actors().await.unwrap();
    let done = r.driver.bring_reach(&agent, &actors).await;
    assert_eq!(done[0].actor, name);
    assert_eq!(*done[0].outcome.as_ref().unwrap(), ReachOutcome::Removed);
    assert!(r.fake.actors(TEAM).is_empty());
}

// ---- The reach of every session ----

#[test]
fn egress_rules_are_compared_as_sets() {
    let agent = notes();
    let rules = convert::egress_rules(&agent.egress);
    let mut reversed = rules.clone();
    reversed.reverse();
    assert!(same_rules(&rules, &reversed));
    let mut hosts = rules.clone();
    hosts[0]
        .https
        .as_mut()
        .unwrap()
        .hostnames
        .push("api.example.com".into());
    let mut other_order = hosts.clone();
    other_order[0].https.as_mut().unwrap().hostnames.reverse();
    assert!(same_rules(&hosts, &other_order));
    assert!(!same_rules(&rules, &hosts));
    assert!(!same_rules(&rules, &rules[..1]));
}

/// One pass's reach for `file`, by actor.
async fn pass(r: &Rig, file: DriverFile) -> Vec<(String, ReachOutcome)> {
    let actors = r.driver.actors().await.unwrap();
    let mut done: Vec<(String, ReachOutcome)> = r
        .driver
        .bring_reach(&file, &actors)
        .await
        .into_iter()
        .map(|d| (d.actor, d.outcome.unwrap()))
        .collect();
    done.sort_by(|a, b| a.0.cmp(&b.0));
    done
}

#[tokio::test]
async fn a_changed_reach_reaches_every_session_in_one_pass_narrowed_or_widened() {
    let r = rig().await;
    let agent = notes();
    let live = running(&r, &agent, "live").await;
    let asleep = open(&r, &agent, &session(&nightly(), "asleep"))
        .await
        .unwrap()
        .actor
        .name()
        .to_owned();
    assert_eq!(state(&r, &live), ate::ActorState::Running);
    assert_eq!(state(&r, &asleep), ate::ActorState::Suspended);

    let replaced = ReachOutcome::Policy(EgressOutcome::Replaced);
    let unchanged = ReachOutcome::Policy(EgressOutcome::Unchanged);

    // Narrowed: the pass-through to api.github.com goes.
    let mut narrowed = notes_file();
    narrowed.egress.truncate(1);
    let narrowed = read(&narrowed);
    assert!(
        pass(&r, narrowed.clone())
            .await
            .iter()
            .all(|(_, o)| *o == replaced)
    );
    for actor in [&live, &asleep] {
        assert_eq!(
            r.fake.egress(TEAM, actor).unwrap().rules,
            convert::egress_rules(&narrowed.egress),
            "{actor}"
        );
    }
    // Widened back.
    let widened = notes();
    assert_eq!(pass(&r, widened.clone()).await.len(), 2);
    for actor in [&live, &asleep] {
        assert_eq!(
            r.fake.egress(TEAM, actor).unwrap().rules.len(),
            2,
            "{actor}"
        );
    }
    // Substrate holds the rules in another order: nothing to rewrite.
    let mut reversed = convert::egress_rules(&widened.egress);
    reversed.reverse();
    r.control
        .replace_egress_policy(TEAM, &live, &reversed)
        .await
        .unwrap();
    // What a pass costs when nothing changed: one list, one read a session.
    r.fake.forget_calls();
    assert!(pass(&r, widened).await.iter().all(|(_, o)| *o == unchanged));
    assert_eq!(r.fake.count("ListActors"), 1);
    assert_eq!(r.fake.count("GetActorEgressPolicy"), 2);
    assert_eq!(r.fake.calls().len(), 3, "{:?}", r.fake.calls());
}

/// `n` sessions of `agent`, opened.
async fn sessions_of(r: &Rig, agent: &DriverFile, n: usize) {
    for i in 0..n {
        open(r, agent, &session(&nightly(), &format!("s{i}")))
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pass_reads_the_policies_with_a_bounded_number_in_flight() {
    let r = rig().await;
    let agent = file_with_max(100);
    sessions_of(&r, &agent, 48).await;
    // 48 reads that each wait a second in the server, which counts how many
    // are in it at once (by counting, not by timing). The second is
    // real time (the stand-in's server is real, so tokio's clock cannot be
    // paused): wide enough that 16 arrive while the first waits, on a slow
    // runner too.
    r.fake.delay("GetActorEgressPolicy", Duration::from_secs(1));
    let actors = r.driver.actors().await.unwrap();
    let done = r.driver.bring_reach(&agent, &actors).await;
    assert_eq!(done.len(), 48);
    assert_eq!(
        r.fake.most_at_once("GetActorEgressPolicy"),
        REACH_IN_FLIGHT,
        "never more than 16 in flight, and 16 at a time"
    );
    assert!(
        done.iter().all(|d| matches!(
            d.outcome,
            Ok(ReachOutcome::Policy(EgressOutcome::Unchanged))
        )),
        "{done:?}"
    );
    // Reported in the order of the list.
    let names: Vec<&str> = done.iter().map(|d| d.actor.as_str()).collect();
    let listed: Vec<&str> = actors.iter().map(|a| a.name()).collect();
    assert_eq!(names, listed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pass_stops_cleanly_when_the_lease_is_lost() {
    let r = rig().await;
    let agent = file_with_max(100);
    sessions_of(&r, &agent, 48).await;
    let file = {
        let mut f = notes_file();
        f.settings.sessions.max = 100;
        f.egress.clear();
        read(&f)
    };
    r.fake
        .delay("GetActorEgressPolicy", Duration::from_millis(100));
    let actors = r.driver.actors().await.unwrap();
    let (done, ()) = tokio::join!(r.driver.bring_reach(&file, &actors), async {
        tokio::time::sleep(Duration::from_millis(30)).await;
        r.driver.leadership().give_back().await.unwrap();
    });
    // The sessions in flight report the lost lease; no further one starts,
    // and no policy was changed.
    assert_eq!(done.len(), REACH_IN_FLIGHT, "{done:?}");
    assert!(
        done.iter()
            .all(|d| matches!(d.outcome, Err(Error::NotLeader { .. }))),
        "{done:?}"
    );
    assert_eq!(r.fake.count("UpdateActorEgressPolicy"), 0);
}

#[tokio::test]
async fn a_pass_brings_the_reach_of_the_agent_s_sessions_alone() {
    let r = rig().await;
    let notes = notes();
    let todos = read(&agent_file(
        "todos",
        &[("v1", &["/data"]), ("v2", &["/data"])],
        "v1",
        10,
    ));
    let theirs = open(&r, &todos, &session(&nightly(), "a")).await.unwrap();
    open(&r, &notes, &session(&nightly(), "a")).await.unwrap();
    let mut narrowed = notes_file();
    narrowed.egress.truncate(1);
    let actors = r.driver.actors().await.unwrap();
    let done = r.driver.bring_reach(&read(&narrowed), &actors).await;
    assert_eq!(done.len(), 1);
    assert_eq!(
        r.fake
            .egress(TEAM, theirs.actor.name())
            .unwrap()
            .rules
            .len(),
        2
    );
}

// ---- A refused move leaves nothing behind ----

#[tokio::test]
async fn a_move_to_a_version_that_keeps_other_files_creates_no_template() {
    let r = rig().await;
    let agent = read(&agent_file(
        "notes",
        &[("v1", &["/data"]), ("v3", &["/cache"])],
        "v1",
        10,
    ));
    let opened = open(&r, &agent, &session(&nightly(), "a")).await.unwrap();
    r.fake.forget_calls();
    let error = r
        .driver
        .move_to(&agent, opened.actor.name(), &v("v3"))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::OtherFiles { .. }), "{error:?}");
    assert_eq!(r.fake.templates(TEAM), [template_of(&agent, "v1")]);
    assert!(open_calls(&r.fake).is_empty(), "{:?}", r.fake.calls());
}

// ---- What the stand-in shows of Substrate's states ----

#[tokio::test]
async fn a_revert_reads_the_session_first_and_never_reverts_what_is_suspended() {
    let r = rig().await;
    let agent = notes();
    // A fresh session: Substrate would refuse a revert of it.
    let fresh = open(&r, &agent, &session(&nightly(), "fresh"))
        .await
        .unwrap();
    let done = r
        .driver
        .revert(&agent, fresh.actor.name(), RevertFor::Crash)
        .await
        .unwrap();
    assert!(matches!(done, Reverted::Nothing(_)), "{done:?}");
    assert_eq!(r.fake.count("RevertActor"), 0);

    // A crash, reverted; then again, as after a lost answer.
    let live = saved_running(&r, &agent, "live").await;
    r.fake.kill_sandbox(TEAM, &live);
    let done = r
        .driver
        .revert(&agent, &live, RevertFor::Crash)
        .await
        .unwrap();
    assert!(
        matches!(&done, Reverted::Done(a) if a.state() == ate::ActorState::Suspended),
        "{done:?}"
    );
    let again = r
        .driver
        .revert(&agent, &live, RevertFor::Crash)
        .await
        .unwrap();
    assert!(matches!(again, Reverted::Nothing(_)), "{again:?}");
    assert_eq!(
        r.fake.count("RevertActor"),
        1,
        "one revert reached Substrate"
    );
}

#[tokio::test]
async fn a_revert_after_a_failed_suspend_on_a_worker_that_got_sigterm_waits_for_a_later_pass() {
    let r = rig().await;
    let agent = notes();
    let live = saved_running(&r, &agent, "live").await;
    r.fake.forget_calls();
    r.fake.drain_worker("w1");
    r.fake.sigterm_worker("w1");
    // The synchronous suspend fails, once (the client does not repeat it),
    // and leaves the session SUSPENDING: the driver reads it after the
    // failure, and says "look again later", not "unavailable".
    let later = r
        .driver
        .suspend(&agent, &live, SuspendFor::Idle)
        .await
        .unwrap();
    assert_eq!(
        later,
        Suspended::Later {
            state: "suspending".into()
        }
    );
    assert_eq!(r.fake.count("SuspendActor"), 1);
    assert_eq!(state(&r, &live), ate::ActorState::Suspending);
    // The revert is no failure to count: it asks nothing, and looks again.
    let later = r
        .driver
        .revert(&agent, &live, RevertFor::Crash)
        .await
        .unwrap();
    assert_eq!(
        later,
        Reverted::Later {
            state: "suspending".into()
        }
    );
    // So does a suspend of it.
    let later = r
        .driver
        .suspend(&agent, &live, SuspendFor::Idle)
        .await
        .unwrap();
    assert_eq!(
        later,
        Suspended::Later {
            state: "suspending".into()
        }
    );
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(r.fake.count("SuspendActor"), 1);
    // The old pod is gone: the session is crashed, and the next pass reverts.
    r.fake.advance(Duration::from_secs(6));
    r.fake.remove_worker("w1");
    let done = r
        .driver
        .revert(&agent, &live, RevertFor::Crash)
        .await
        .unwrap();
    assert!(matches!(done, Reverted::Done(_)), "{done:?}");
}

#[tokio::test]
async fn a_session_whose_resume_found_no_room_is_still_a_suspended_session() {
    // One worker with room for one session of 1 CPU.
    let r = rig_on(|fake| fake.add_worker_sized("w1", ate::WorkerState::Active, 1000, 4 << 30, 10))
        .await;
    let agent = notes();
    let first = running(&r, &agent, "first").await;
    let second = open(&r, &agent, &session(&nightly(), "second"))
        .await
        .unwrap()
        .actor
        .name()
        .to_owned();
    let answer = r.fake.request(TEAM, &second);
    assert_eq!(answer.status, 503, "{answer:?}");
    assert_eq!(state(&r, &second), ate::ActorState::Suspended);
    // Found as it is, suspended as it is, nothing to revert, and it moves.
    let found = open(&r, &agent, &session(&nightly(), "second"))
        .await
        .unwrap();
    assert!(!found.created);
    let done = r
        .driver
        .suspend(&agent, &second, SuspendFor::Idle)
        .await
        .unwrap();
    assert!(matches!(done, Suspended::Done(_)), "{done:?}");
    let done = r
        .driver
        .revert(&agent, &second, RevertFor::Crash)
        .await
        .unwrap();
    assert!(matches!(done, Reverted::Nothing(_)), "{done:?}");
    let moved = r.driver.move_to(&agent, &second, &v("v2")).await.unwrap();
    assert_eq!(moved.template(), template_of(&agent, "v2"));
    // The running one is untouched.
    assert_eq!(state(&r, &first), ate::ActorState::Running);
}

#[tokio::test]
async fn a_crashed_session_does_not_move_and_nothing_is_made_for_the_move() {
    let r = rig().await;
    let agent = notes();
    let live = running(&r, &agent, "live").await;
    r.fake.crash_out_of_memory(TEAM, &live);
    r.fake.forget_calls();
    let error = r.driver.move_to(&agent, &live, &v("v2")).await.unwrap_err();
    assert!(
        matches!(&error, Error::NotSuspended { state, .. } if state == "crashed"),
        "{error:?}"
    );
    assert!(open_calls(&r.fake).is_empty(), "{:?}", r.fake.calls());
    assert_eq!(r.fake.templates(TEAM), [template_of(&agent, "v1")]);
}

#[tokio::test]
async fn a_suspend_that_races_a_crash_reports_the_crash() {
    let r = rig().await;
    let agent = notes();
    let live = running(&r, &agent, "live").await;
    // The sandbox dies while the suspend is on its way.
    r.fake.delay("SuspendActor", Duration::from_millis(200));
    let (done, ()) = tokio::join!(r.driver.suspend(&agent, &live, SuspendFor::Idle), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        r.fake.kill_sandbox(TEAM, &live);
    });
    let held = r.fake.actor(TEAM, &live).unwrap();
    assert_eq!(held.state(), ate::ActorState::Crashed);
    match done.unwrap() {
        Suspended::Crashed { message, .. } => {
            assert_eq!(Some(message.as_str()), held.crash_message());
        }
        other => panic!("a crash reported as {other:?}"),
    }
    // A session crashed before the suspend: reported, with no suspend asked.
    r.fake.forget_calls();
    let done = r
        .driver
        .suspend(&agent, &live, SuspendFor::Idle)
        .await
        .unwrap();
    assert!(matches!(done, Suspended::Crashed { .. }), "{done:?}");
    assert_eq!(r.fake.count("SuspendActor"), 0);
}

#[tokio::test]
async fn every_failure_says_its_answer() {
    let not_leader = OpenError::from(Error::NotLeader { holder: None });
    assert_eq!(not_leader.answer(), Answer::TryLater);
    let unavailable = OpenError::from(Error::Substrate(ControlError::Unavailable("x".into())));
    assert_eq!(unavailable.answer(), Answer::TryLater);
    let denied = OpenError::from(Error::Substrate(ControlError::PermissionDenied("x".into())));
    assert_eq!(denied.answer(), Answer::Fault);
    assert_eq!(denied.answer().status(), 500);
    let retiring = OpenError::from(Error::Retiring { agent: "a".into() });
    assert_eq!(retiring.answer().status(), 404);
}

// ---- The suspend's reason chooses how ----

/// The choice of a synchronous suspend, for each reason and each kind of agent:
/// only a session suspended when idle or for room, of an agent that keeps no
/// files, is suspended asynchronously; a candidate session as a serving one
/// of the same agent, its scenario's own suspend synchronously. Through the
/// stand-in, as Substrate is asked.
#[tokio::test]
async fn the_suspend_s_reason_chooses_how_for_each_kind_of_agent() {
    let r = rig().await;
    let keeps = notes();
    let bare = crate::testing::file("bare", &[("v1", &[])], "v1", 10);
    let reasons = [
        SuspendFor::Idle,
        SuspendFor::Room,
        SuspendFor::Save,
        SuspendFor::Draining,
        SuspendFor::Scenario,
    ];
    let scenario = crate::testing::scenario();
    for (agent, keeps_files, candidate) in [
        (&keeps, true, false),
        (&bare, false, false),
        (&keeps, true, true),
        (&bare, false, true),
    ] {
        let name = format!("reasons-{keeps_files}-{candidate}");
        let live = if candidate {
            let version = agent.settings.new_sessions.as_str();
            let actor = open(&r, agent, &session(&scenario, &name).on(version))
                .await
                .unwrap()
                .actor
                .name()
                .to_owned();
            assert!(actor.contains("--p"), "{actor}");
            r.control.resume_actor(TEAM, &actor).await.unwrap();
            actor
        } else {
            running(&r, agent, &name).await
        };
        for why in reasons {
            let session = r.control.get_actor(TEAM, &live).await.unwrap();
            // A candidate session as a serving one.
            let asynchronous = !keeps_files && matches!(why, SuspendFor::Idle | SuspendFor::Room);
            let want = if !asynchronous {
                Durability::Synchronous
            } else {
                Durability::Asynchronous
            };
            assert_eq!(
                durability_for(agent, &session, why),
                want,
                "{why:?}, keeps files: {keeps_files}"
            );
            let before = r.fake.suspend_modes().len();
            let done = r.driver.suspend(agent, &live, why).await.unwrap();
            assert!(matches!(done, Suspended::Done(_)), "{why:?}: {done:?}");
            let asked = r.fake.suspend_modes()[before];
            let mode = match want {
                Durability::Synchronous => ate::DurabilityMode::Synchronous,
                Durability::Asynchronous => ate::DurabilityMode::Asynchronous,
            };
            assert_eq!(
                asked, mode,
                "{why:?}, keeps files: {keeps_files}, candidate: {candidate}"
            );
            r.control.resume_actor(TEAM, &live).await.unwrap();
        }
    }
}

/// A session on a worker that is `DRAINING` is suspended
/// synchronously though its agent keeps no files, and its snapshot is in
/// storage when the suspend returns.
#[tokio::test]
async fn a_session_on_a_draining_worker_is_suspended_synchronously_without_kept_files() {
    let r = rig().await;
    let bare = crate::testing::file("bare", &[("v1", &[])], "v1", 10);
    let live = running(&r, &bare, "draining").await;
    r.fake.drain_worker("w1");
    let done = r
        .driver
        .suspend(&bare, &live, SuspendFor::Draining)
        .await
        .unwrap();
    assert!(matches!(done, Suspended::Done(_)), "{done:?}");
    assert_eq!(r.fake.suspend_modes(), [ate::DurabilityMode::Synchronous]);
}

// ---- A dead process: the guard of a revert for one ----

/// A running session of `agent` with a durable save: opened, resumed,
/// saved synchronously and resumed again, as the session on a real cluster was
/// before its process was made to exit. The save is Substrate's own call, not the
/// driver's, so the driver's guard knows no cut of it.
async fn saved_running(r: &Rig, agent: &DriverFile, name: &str) -> String {
    let actor = running(r, agent, name).await;
    r.control
        .suspend_actor(TEAM, &actor, Durability::Synchronous)
        .await
        .unwrap();
    r.control.resume_actor(TEAM, &actor).await.unwrap();
    actor
}

/// A settle time of the tests' replicas: what a new leader waits before a
/// request it let in may count.
const SETTLE: Duration = Duration::from_millis(300);

/// A revert for a dead process whose first request was let in at `since`.
fn dead_since(since: tokio::time::Instant) -> RevertFor {
    RevertFor::DeadProcess {
        since,
        settle: SETTLE,
    }
}

/// A rig whose replica has led for longer than [`SETTLE`].
async fn settled_rig() -> Rig {
    let r = rig().await;
    tokio::time::sleep(SETTLE + Duration::from_millis(20)).await;
    r
}

/// A dead process is reverted: a running session with a durable save, no
/// cut of the driver's since its first request was let in, and a replica
/// that has led past its settle time. The `Reverted` Event says why in
/// plain words, and a crash of another session in the same window writes
/// its own. Fails when one agent's reverts share one series.
#[tokio::test]
async fn a_dead_process_is_reverted_and_the_event_says_why() {
    let mut r = settled_rig().await;
    let written = super::tests::add_events(&mut r.driver, Duration::from_secs(60));
    let events = r.driver.events().unwrap().clone();
    let agent = notes();
    let dead = saved_running(&r, &agent, "dead").await;
    let since = tokio::time::Instant::now();
    r.fake.kill_process(TEAM, &dead);
    let done = r
        .driver
        .revert(&agent, &dead, dead_since(since))
        .await
        .unwrap();
    assert!(matches!(done, Reverted::Done(_)), "{done:?}");
    assert_eq!(state(&r, &dead), ate::ActorState::Suspended);
    events.settled().await;
    assert_eq!(written.reasons(), ["Reverted"]);
    let said = written.creates()[0].message.clone().unwrap();
    assert!(said.contains(DEAD_PROCESS_SAID), "{said}");
    // A crash of another session of the agent, within the same window, is
    // an Event of its own with Agent Substrate's crash message, which the
    // first does not hide.
    let other = saved_running(&r, &agent, "other").await;
    r.fake.kill_sandbox(TEAM, &other);
    let done = r
        .driver
        .revert(&agent, &other, RevertFor::Crash)
        .await
        .unwrap();
    assert!(matches!(done, Reverted::Done(_)), "{done:?}");
    events.settled().await;
    assert_eq!(written.reasons(), ["Reverted", "Reverted"]);
    let said = written.creates()[1].message.clone().unwrap();
    assert!(
        said.contains(&other) && said.contains("Agent Substrate's crash message"),
        "{said}"
    );
}

/// A scenario's first suspend of a session in a window writes a `Saved`
/// Event in the session's own series, at once, in the words [`saved_said`]
/// gives, even while an earlier save of the agent holds the agent's shared
/// series open: the scenario reads it. Fails when the scenario's save
/// shares that series, whose next words wait for the window.
#[tokio::test]
async fn a_scenario_s_save_writes_its_own_saved_event_at_once() {
    let mut r = rig().await;
    let written = super::tests::add_events(&mut r.driver, Duration::from_secs(60));
    let events = r.driver.events().unwrap().clone();
    let agent = notes();
    let idle = running(&r, &agent, "idle").await;
    r.driver
        .suspend(&agent, &idle, SuspendFor::Idle)
        .await
        .unwrap();
    let version = agent.settings.new_sessions.as_str();
    let candidate = open(&r, &agent, &session(&scenario(), "proof").on(version))
        .await
        .unwrap()
        .actor
        .name()
        .to_owned();
    r.control.resume_actor(TEAM, &candidate).await.unwrap();
    r.driver
        .suspend(&agent, &candidate, SuspendFor::Scenario)
        .await
        .unwrap();
    events.settled().await;
    assert_eq!(written.reasons(), ["Saved", "Saved"]);
    let said = written.creates()[1].message.clone().unwrap();
    assert_eq!(said, saved_said(&candidate, SuspendFor::Scenario));
}

/// The guard's rule on the driver's own cuts: a suspend of the session
/// under way when the first request was let in, or one that ended at or
/// after it, explains the 503s, and the driver reverts nothing, at once,
/// with no read. A request let in after the suspend ended is not explained
/// by it. Fails when the suspend's end is not compared with when the
/// request was let in.
#[tokio::test]
async fn a_suspend_that_ended_after_the_first_request_was_let_in_explains_its_503() {
    let r = settled_rig().await;
    let agent = notes();
    let live = saved_running(&r, &agent, "live").await;
    let before = tokio::time::Instant::now();
    let suspended = r
        .driver
        .suspend(&agent, &live, SuspendFor::Idle)
        .await
        .unwrap();
    assert!(matches!(suspended, Suspended::Done(_)));
    r.control.resume_actor(TEAM, &live).await.unwrap();
    r.fake.kill_process(TEAM, &live);
    r.fake.forget_calls();
    assert_eq!(
        r.driver
            .revert(&agent, &live, dead_since(before))
            .await
            .unwrap(),
        Reverted::Explained
    );
    assert_eq!(r.fake.count("GetActor"), 0, "no read for a cut");
    let after = tokio::time::Instant::now();
    let done = r
        .driver
        .revert(&agent, &live, dead_since(after))
        .await
        .unwrap();
    assert!(matches!(done, Reverted::Done(_)), "{done:?}");
}

/// The same rule for the driver's own revert, end and open: a request let
/// in before a revert of the session ended, before its end, or before a
/// session of the same name was opened, explains nothing about the session
/// there now. Fails when only suspends are known to the guard.
#[tokio::test]
async fn a_revert_an_end_or_an_open_after_the_first_request_explains_its_503() {
    let r = settled_rig().await;
    let agent = notes();
    // A revert: the 503 of a request it cut, reported late.
    let live = saved_running(&r, &agent, "reverted").await;
    let before = tokio::time::Instant::now();
    r.fake.kill_sandbox(TEAM, &live);
    let crashed = r
        .driver
        .revert(&agent, &live, RevertFor::Crash)
        .await
        .unwrap();
    assert!(matches!(crashed, Reverted::Done(_)), "{crashed:?}");
    r.control.resume_actor(TEAM, &live).await.unwrap();
    r.fake.kill_process(TEAM, &live);
    assert_eq!(
        r.driver
            .revert(&agent, &live, dead_since(before))
            .await
            .unwrap(),
        Reverted::Explained,
        "a request the revert cut"
    );
    // An end, and a new session opened under the same name.
    let old = saved_running(&r, &agent, "again").await;
    let before = tokio::time::Instant::now();
    let ended = r
        .driver
        .end_session(&agent, &old, EndFor::Caller)
        .await
        .unwrap();
    assert!(matches!(ended, Ended::Deleted(_)), "{ended:?}");
    let new = saved_running(&r, &agent, "again").await;
    assert_eq!(new, old, "the same name, the same actor");
    r.fake.kill_process(TEAM, &new);
    assert_eq!(
        r.driver
            .revert(&agent, &new, dead_since(before))
            .await
            .unwrap(),
        Reverted::Explained,
        "a request let in before the end and the open"
    );
    assert_eq!(r.fake.count("RevertActor"), 1);
}

/// The guard's rule after a change of leader: a request let in before the
/// replica had led for its settle time (the agent's answer limit and the
/// time a log line takes) counts for nothing, even once that time has
/// passed; one let in after it does. Fails when the settle time is not
/// compared with when the request was let in.
#[tokio::test]
async fn a_request_let_in_in_a_new_leader_s_settle_time_counts_for_nothing() {
    let r = rig().await;
    let agent = notes();
    let dead = saved_running(&r, &agent, "dead").await;
    r.fake.kill_process(TEAM, &dead);
    let early = tokio::time::Instant::now();
    let term = r.driver.leadership().term_since().unwrap();
    assert!(
        early < term + SETTLE,
        "the test's first steps took the settle time"
    );
    tokio::time::sleep_until(term + SETTLE + Duration::from_millis(20)).await;
    assert_eq!(
        r.driver
            .revert(&agent, &dead, dead_since(early))
            .await
            .unwrap(),
        Reverted::Explained
    );
    assert_eq!(r.fake.count("RevertActor"), 0);
    let done = r
        .driver
        .revert(&agent, &dead, dead_since(tokio::time::Instant::now()))
        .await
        .unwrap();
    assert!(matches!(done, Reverted::Done(_)), "{done:?}");
}

/// The guard's rule on the session's state: the driver reads the session
/// first, and reverts for a dead process only one Agent Substrate reads
/// `RUNNING`. A crashed one is the list's to find and revert for the crash;
/// one between two states is not reverted; a suspended one is not either.
/// None of them is asked again. Fails when the state is not read, or a
/// crashed session is reverted for a dead process.
#[tokio::test]
async fn a_session_not_read_running_is_not_reverted_for_a_dead_process() {
    let r = settled_rig().await;
    let agent = notes();
    let live = saved_running(&r, &agent, "live").await;
    let since = tokio::time::Instant::now();
    let why = dead_since(since);
    r.fake.set_state(TEAM, &live, ate::ActorState::Suspending);
    assert_eq!(
        r.driver.revert(&agent, &live, why).await.unwrap(),
        Reverted::NotRunning {
            state: "suspending".into()
        }
    );
    r.fake.set_state(TEAM, &live, ate::ActorState::Suspended);
    let nothing = r.driver.revert(&agent, &live, why).await.unwrap();
    assert!(matches!(nothing, Reverted::Nothing(_)), "{nothing:?}");
    r.control.resume_actor(TEAM, &live).await.unwrap();
    r.fake.kill_sandbox(TEAM, &live);
    assert_eq!(
        r.driver.revert(&agent, &live, why).await.unwrap(),
        Reverted::NotRunning {
            state: "crashed".into()
        }
    );
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(state(&r, &live), ate::ActorState::Crashed);
}

/// The guard's rule that a suspend and a revert of one session are
/// serialised: a revert for a dead process asked while a suspend of the
/// session is under way reverts nothing, at once, since the suspend is
/// marked first; a revert for a crash asked meanwhile waits for the suspend,
/// reads the session suspended and reverts nothing. The order held: the
/// suspend is marked and holds the session's lock; the revert for a dead
/// process is answered; the revert for a crash is asked and waits; the
/// suspend ends; the revert for a crash reads `SUSPENDED`.
#[tokio::test]
async fn a_revert_asked_during_a_suspend_of_the_session_waits_for_it_and_reverts_nothing() {
    let r = settled_rig().await;
    let agent = notes();
    let live = saved_running(&r, &agent, "live").await;
    let since = tokio::time::Instant::now();
    r.fake.delay("SuspendActor", Duration::from_millis(200));
    let order = std::sync::Mutex::new(Vec::new());
    let (suspended, (dead, crashed)) = tokio::join!(
        async {
            let s = r.driver.suspend(&agent, &live, SuspendFor::Save).await;
            order.lock().unwrap().push("suspend ended");
            s
        },
        async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let dead = r.driver.revert(&agent, &live, dead_since(since)).await;
            order
                .lock()
                .unwrap()
                .push("revert for a dead process answered");
            order.lock().unwrap().push("revert for a crash asked");
            let crashed = r.driver.revert(&agent, &live, RevertFor::Crash).await;
            order.lock().unwrap().push("revert for a crash answered");
            (dead, crashed)
        }
    );
    assert!(matches!(suspended.unwrap(), Suspended::Done(_)));
    assert_eq!(dead.unwrap(), Reverted::Explained);
    let crashed = crashed.unwrap();
    assert!(matches!(crashed, Reverted::Nothing(_)), "{crashed:?}");
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(
        *order.lock().unwrap(),
        [
            "revert for a dead process answered",
            "revert for a crash asked",
            "suspend ended",
            "revert for a crash answered"
        ]
    );
}

/// Past the bound on reverts, a dead process is left running: a replica
/// that has not led alone for the crash window reverts a session once, and
/// the next dead process of it is neither reverted nor left crashed; one
/// with no durable save is left running too. Agent Substrate runs both.
/// Fails when the bound gives up a running session as a crash's does.
#[tokio::test]
async fn past_the_bound_or_with_no_save_a_dead_process_is_left_running() {
    let r = settled_rig().await;
    let agent = notes();
    let dead = saved_running(&r, &agent, "dead").await;
    r.fake.kill_process(TEAM, &dead);
    let done = r
        .driver
        .revert(&agent, &dead, dead_since(tokio::time::Instant::now()))
        .await
        .unwrap();
    assert!(matches!(done, Reverted::Done(_)), "{done:?}");
    r.control.resume_actor(TEAM, &dead).await.unwrap();
    r.fake.kill_process(TEAM, &dead);
    let left = r
        .driver
        .revert(&agent, &dead, dead_since(tokio::time::Instant::now()))
        .await
        .unwrap();
    assert!(matches!(left, Reverted::LeftRunning { .. }), "{left:?}");
    assert_eq!(state(&r, &dead), ate::ActorState::Running);
    // No durable save.
    let bare = running(&r, &agent, "bare").await;
    r.fake.kill_process(TEAM, &bare);
    let left = r
        .driver
        .revert(&agent, &bare, dead_since(tokio::time::Instant::now()))
        .await
        .unwrap();
    assert!(matches!(left, Reverted::LeftRunning { .. }), "{left:?}");
    assert_eq!(state(&r, &bare), ate::ActorState::Running);
    assert_eq!(r.fake.count("RevertActor"), 1);
}

/// A session with no durable snapshot (opened, run, and
/// never saved) is not reverted: no run on a real Agent Substrate reverted one, so the driver asks
/// none, and leaves it crashed.
#[tokio::test]
async fn a_session_with_no_durable_save_is_not_reverted() {
    let r = rig().await;
    let agent = notes();
    let live = running(&r, &agent, "live").await;
    r.fake.kill_sandbox(TEAM, &live);
    let none = r
        .driver
        .revert(&agent, &live, RevertFor::Crash)
        .await
        .unwrap();
    assert_eq!(none, Reverted::NoSave);
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(state(&r, &live), ate::ActorState::Crashed);
}

/// A rig whose driver's crash window is `window` and has led for longer:
/// it reverts [`CRASHES_MOST`] crashes of a session within the window.
async fn led_past(window: Duration) -> Rig {
    let mut r = rig().await;
    r.driver.set_crash_window(window);
    tokio::time::sleep(window + Duration::from_millis(50)).await;
    r
}

/// Crashes `live` and asks its revert.
async fn crash_and_revert(r: &Rig, agent: &DriverFile, live: &str) -> Result<Reverted, Error> {
    r.fake.kill_sandbox(TEAM, live);
    r.driver.revert(agent, live, RevertFor::Crash).await
}

/// After three crashes of one session in ten minutes,
/// each reverted, the fourth is not reverted, and the session stays
/// crashed. Another session has its own count. (A window of 2 s here.)
#[tokio::test]
async fn a_session_that_crashed_three_times_in_ten_minutes_is_left_crashed() {
    let r = led_past(Duration::from_secs(2)).await;
    let agent = notes();
    let live = saved_running(&r, &agent, "live").await;
    for _ in 0..CRASHES_MOST {
        let done = crash_and_revert(&r, &agent, &live).await.unwrap();
        assert!(matches!(done, Reverted::Done(_)), "{done:?}");
        r.control.resume_actor(TEAM, &live).await.unwrap();
    }
    assert_eq!(
        crash_and_revert(&r, &agent, &live).await.unwrap(),
        Reverted::GivenUp {
            crashes: CRASHES_MOST
        }
    );
    assert_eq!(r.fake.count("RevertActor"), CRASHES_MOST);
    assert_eq!(state(&r, &live), ate::ActorState::Crashed);
    let other = saved_running(&r, &agent, "other").await;
    let done = crash_and_revert(&r, &agent, &other).await.unwrap();
    assert!(matches!(done, Reverted::Done(_)), "{done:?}");
}

/// A revert counts once it
/// has succeeded. Three reverts that Agent Substrate refused leave the
/// count where it was, and the three that follow are made. Fails when the
/// count goes up before the revert is sent.
#[tokio::test]
async fn a_revert_that_did_not_happen_is_not_counted() {
    let r = led_past(Duration::from_secs(2)).await;
    let agent = notes();
    let live = saved_running(&r, &agent, "live").await;
    r.fake.kill_sandbox(TEAM, &live);
    for _ in 0..CRASHES_MOST {
        r.fake.fail("RevertActor", Code::Unavailable, "no", 1);
        assert!(
            r.driver
                .revert(&agent, &live, RevertFor::Crash)
                .await
                .is_err()
        );
    }
    assert_eq!(state(&r, &live), ate::ActorState::Crashed);
    for _ in 0..CRASHES_MOST {
        let done = r
            .driver
            .revert(&agent, &live, RevertFor::Crash)
            .await
            .unwrap();
        assert!(matches!(done, Reverted::Done(_)), "{done:?}");
        r.control.resume_actor(TEAM, &live).await.unwrap();
        r.fake.kill_sandbox(TEAM, &live);
    }
    assert_eq!(
        r.driver
            .revert(&agent, &live, RevertFor::Crash)
            .await
            .unwrap(),
        Reverted::GivenUp {
            crashes: CRASHES_MOST
        }
    );
}

/// A revert that
/// Agent Substrate made and whose answer was lost (a timeout, a dropped
/// connection) is counted and said: the driver read the session crashed
/// under its lock, and reads it suspended after, which only that revert
/// does. So a session that crash-loops on a slow control plane is still
/// left crashed after [`CRASHES_MOST`] reverts. Fails when such a revert
/// comes back as `Nothing`, uncounted.
#[tokio::test]
async fn a_revert_whose_answer_was_lost_is_counted_and_said() {
    let r = led_past(Duration::from_secs(2)).await;
    let agent = notes();
    let live = saved_running(&r, &agent, "live").await;
    for _ in 0..CRASHES_MOST {
        r.fake.lose_answers("RevertActor", 1);
        let done = crash_and_revert(&r, &agent, &live).await.unwrap();
        assert!(
            matches!(&done, Reverted::Done(a) if a.state() == ate::ActorState::Suspended),
            "{done:?}"
        );
        r.control.resume_actor(TEAM, &live).await.unwrap();
    }
    r.fake.lose_answers("RevertActor", 1);
    assert_eq!(
        crash_and_revert(&r, &agent, &live).await.unwrap(),
        Reverted::GivenUp {
            crashes: CRASHES_MOST
        }
    );
    assert_eq!(state(&r, &live), ate::ActorState::Crashed);
}

/// When the answer of
/// a revert is lost and so is the read after it, the next read tells: a
/// session read reverting is looked at again later, and one read suspended
/// then is that revert's end, counted and said (`Done`, so that its answers
/// carry `Tenir-Session-Restored`). Fails when the next read takes it as a
/// session suspended by something else.
#[tokio::test]
async fn a_revert_whose_answer_and_next_read_were_lost_is_said_at_a_later_read() {
    let r = led_past(Duration::from_secs(2)).await;
    let agent = notes();
    let live = saved_running(&r, &agent, "live").await;
    r.fake.kill_sandbox(TEAM, &live);
    r.fake.lose_answers("RevertActor", 1);
    // The read before the revert passes; the one after fails its three
    // tries.
    r.fake
        .fail_after("GetActor", 1, Code::Unavailable, "no answer", 3);
    assert!(
        r.driver
            .revert(&agent, &live, RevertFor::Crash)
            .await
            .is_err()
    );
    assert_eq!(state(&r, &live), ate::ActorState::Suspended);
    // Reverting at the next read: later.
    r.fake.set_state(TEAM, &live, ate::ActorState::Reverting);
    let later = r.driver.revert(&agent, &live, RevertFor::Crash).await;
    assert!(
        matches!(&later, Ok(Reverted::Later { state }) if state == "reverting"),
        "{later:?}"
    );
    // Suspended at the one after: the revert's end.
    r.fake.set_state(TEAM, &live, ate::ActorState::Suspended);
    let done = r
        .driver
        .revert(&agent, &live, RevertFor::Crash)
        .await
        .unwrap();
    assert!(matches!(done, Reverted::Done(_)), "{done:?}");
    // Said once: a read after that is no revert.
    let again = r
        .driver
        .revert(&agent, &live, RevertFor::Crash)
        .await
        .unwrap();
    assert!(matches!(again, Reverted::Nothing(_)), "{again:?}");
    assert_eq!(r.fake.count("RevertActor"), 1);
}

/// A
/// replica that has not led alone for ten minutes reverts a crashed session
/// once, since it cannot know the reverts another replica made before it
/// took the lease; the next crash is not left for good but reverted late,
/// once the replica has led alone for the window. Fails when a new leader
/// starts its count from nothing (three more reverts), or gives the session
/// up after one.
#[tokio::test]
async fn a_new_leader_reverts_a_second_crash_late_not_never() {
    let mut r = rig().await;
    // Wide enough for a slow runner's first steps.
    let window = Duration::from_secs(6);
    r.driver.set_crash_window(window);
    let agent = notes();
    let live = saved_running(&r, &agent, "live").await;
    let done = crash_and_revert(&r, &agent, &live).await.unwrap();
    assert!(matches!(done, Reverted::Done(_)), "{done:?}");
    r.control.resume_actor(TEAM, &live).await.unwrap();
    let alone_since = r.driver.leadership().alone_since().unwrap();
    assert!(
        alone_since.elapsed() + Duration::from_secs(2) < window,
        "the test's steps took {:?} of the window",
        alone_since.elapsed()
    );
    assert_eq!(
        crash_and_revert(&r, &agent, &live).await.unwrap(),
        Reverted::NotYet {
            crashes: CRASHES_MOST_NEW_LEADER,
            until: alone_since + window,
        }
    );
    assert_eq!(r.fake.count("RevertActor"), 1);
    assert_eq!(state(&r, &live), ate::ActorState::Crashed);
    tokio::time::sleep_until(alone_since + window).await;
    let late = r
        .driver
        .revert(&agent, &live, RevertFor::Crash)
        .await
        .unwrap();
    assert!(matches!(late, Reverted::Done(_)), "{late:?}");
    assert_eq!(r.fake.count("RevertActor"), 2);
}

/// A replica
/// that reverted a session, lost the lease to another and took it back has
/// not led alone for the window, but may revert that session again as soon
/// as its own revert leaves the window: `until` says that moment, and a
/// revert then is made. Fails when `until` waits for the replica to have
/// led alone for the window, which tells the caller to wait longer than it
/// must.
#[tokio::test]
async fn a_replica_not_yet_alone_may_revert_again_once_its_own_revert_leaves_the_window() {
    let window = Duration::from_secs(6);
    let mut r = rig().await;
    r.driver.set_crash_window(window);
    let mut b = driver_of(&r.control, &r.lease, "driver-b").await;
    b.set_crash_window(window);
    let agent = notes();
    let live = saved_running(&r, &agent, "live").await;
    let before = tokio::time::Instant::now();
    let done = crash_and_revert(&r, &agent, &live).await.unwrap();
    assert!(matches!(done, Reverted::Done(_)), "{done:?}");
    let after = tokio::time::Instant::now();
    r.control.resume_actor(TEAM, &live).await.unwrap();
    // The other replica takes the lease, and this one takes it back a
    // second later, having seen another holder.
    b.leadership().renew().await.unwrap();
    r.driver.leadership().give_back().await.unwrap();
    b.leadership().renew().await.unwrap();
    assert!(b.leadership().acting());
    tokio::time::sleep(Duration::from_secs(1)).await;
    r.driver.leadership().renew().await.unwrap();
    b.leadership().give_back().await.unwrap();
    r.driver.leadership().renew().await.unwrap();
    assert!(r.driver.leadership().acting());
    let alone_since = r.driver.leadership().alone_since().unwrap();
    assert!(
        alone_since > after,
        "the replica has led alone since it took the lease back"
    );
    let Reverted::NotYet { crashes, until } = crash_and_revert(&r, &agent, &live).await.unwrap()
    else {
        panic!("a second crash in the window is reverted late");
    };
    assert_eq!(crashes, CRASHES_MOST_NEW_LEADER);
    assert!(
        before + window <= until && until <= after + window,
        "until is the replica's own revert leaving the window"
    );
    assert!(until < alone_since + window);
    tokio::time::sleep_until(until).await;
    let late = r
        .driver
        .revert(&agent, &live, RevertFor::Crash)
        .await
        .unwrap();
    assert!(matches!(late, Reverted::Done(_)), "{late:?}");
    assert_eq!(r.fake.count("RevertActor"), 2);
}

/// A lease
/// that lapses and comes back to the same replica, with no other holder
/// seen in between, starts a new term but no new memory: the replica knows
/// its own reverts, so a session it reverted before the lapse is reverted
/// again after it, up to [`CRASHES_MOST`]. Fails when every new term counts
/// as a new leader that forgot.
#[tokio::test]
async fn a_lease_that_comes_back_to_the_same_replica_keeps_what_it_knows_of_crashes() {
    let r = led_past(Duration::from_secs(2)).await;
    let agent = notes();
    let live = saved_running(&r, &agent, "live").await;
    let done = crash_and_revert(&r, &agent, &live).await.unwrap();
    assert!(matches!(done, Reverted::Done(_)), "{done:?}");
    r.control.resume_actor(TEAM, &live).await.unwrap();
    let (term, alone_since) = (
        r.driver.leadership().term(),
        r.driver.leadership().alone_since(),
    );
    r.driver.leadership().give_back().await.unwrap();
    r.driver.leadership().renew().await.unwrap();
    assert_eq!(r.driver.leadership().term(), term + 1);
    assert_eq!(r.driver.leadership().alone_since(), alone_since);
    for _ in 1..CRASHES_MOST {
        let done = crash_and_revert(&r, &agent, &live).await.unwrap();
        assert!(matches!(done, Reverted::Done(_)), "{done:?}");
        r.control.resume_actor(TEAM, &live).await.unwrap();
    }
    assert_eq!(
        crash_and_revert(&r, &agent, &live).await.unwrap(),
        Reverted::GivenUp {
            crashes: CRASHES_MOST
        }
    );
    assert_eq!(r.fake.count("RevertActor"), CRASHES_MOST);
}

/// A
/// session that crash-loops while the lease goes from replica to replica,
/// back and forth and to a new pod as a roll makes one, is reverted once by
/// each replica, and no more, while none has led alone for the window: a
/// replica that takes the lease back remembers its own revert. Fails when a
/// replica that took the lease from another keeps its old memory as if it
/// had led alone, or starts a fresh count of three.
#[tokio::test]
async fn a_crash_loop_across_changes_of_leader_is_reverted_once_by_each_replica() {
    let window = Duration::from_secs(60);
    let mut r = rig().await;
    r.driver.set_crash_window(window);
    let mut b = driver_of(&r.control, &r.lease, "driver-b").await;
    b.set_crash_window(window);
    let mut c = driver_of(&r.control, &r.lease, "driver-c").await;
    c.set_crash_window(window);
    let agent = notes();
    let live = saved_running(&r, &agent, "live").await;
    let order = [&r.driver, &b, &r.driver, &b, &c, &r.driver];
    for (term, leader) in order.iter().enumerate() {
        if term > 0 {
            // Every replica reads the lease as the leader's; then the
            // leader gives it back and the next takes it.
            for d in [&r.driver, &b, &c] {
                if !d.leadership().acting() {
                    d.leadership().renew().await.unwrap();
                }
            }
            order[term - 1].leadership().give_back().await.unwrap();
            leader.leadership().renew().await.unwrap();
            assert!(leader.leadership().acting());
        }
        loop {
            if state(&r, &live) != ate::ActorState::Crashed {
                r.fake.kill_sandbox(TEAM, &live);
            }
            match leader
                .revert(&agent, &live, RevertFor::Crash)
                .await
                .unwrap()
            {
                Reverted::Done(_) => {
                    r.control.resume_actor(TEAM, &live).await.unwrap();
                }
                Reverted::NotYet { crashes, .. } => {
                    assert_eq!(crashes, CRASHES_MOST_NEW_LEADER);
                    break;
                }
                other => panic!("{other:?}"),
            }
        }
    }
    assert_eq!(r.fake.count("RevertActor"), 3 * CRASHES_MOST_NEW_LEADER);
}

/// A session's crash count
/// and its last save are forgotten when it is ended, also while Agent
/// Substrate is still deleting it, so a session opened again under the
/// same name (its actor has the same name) starts with neither. Fails when
/// only a finished delete forgets them.
#[tokio::test]
async fn an_ended_session_s_crashes_and_save_are_forgotten_while_its_end_is_under_way() {
    let r = rig().await;
    let agent = notes();
    let live = saved_running(&r, &agent, "live").await;
    let saved = r
        .driver
        .suspend(&agent, &live, SuspendFor::Save)
        .await
        .unwrap();
    assert!(matches!(saved, Suspended::Done(_)), "{saved:?}");
    assert!(r.driver.last_save(&live).is_some());
    r.control.resume_actor(TEAM, &live).await.unwrap();
    let done = crash_and_revert(&r, &agent, &live).await.unwrap();
    assert!(matches!(done, Reverted::Done(_)), "{done:?}");
    let whole = r.fake.actor(TEAM, &live).unwrap();
    r.fake.delete_slowly(Duration::from_secs(10));
    assert_eq!(
        r.driver.delete_session(&whole).await.unwrap(),
        Deleted::Deleting
    );
    assert_eq!(r.driver.last_save(&live), None);
    r.fake.advance(Duration::from_secs(10));
    let again = saved_running(&r, &agent, "live").await;
    assert_eq!(again, live, "the same name, the same actor's name");
    let done = crash_and_revert(&r, &agent, &again).await.unwrap();
    assert!(matches!(done, Reverted::Done(_)), "{done:?}");
}

/// Substrate was seen to report a memory kill 2.9 s late on a cluster. A revert for a
/// crash of a session Substrate still reads `RUNNING` reverts nothing and
/// leaves it for a later pass; once the crash is reported, it reverts.
#[tokio::test]
async fn a_crash_reported_late_is_reverted_once_substrate_reports_it() {
    let r = rig().await;
    let agent = notes();
    let live = saved_running(&r, &agent, "live").await;
    r.fake.report_crashes_after(Duration::from_millis(2900));
    r.fake.crash_out_of_memory(TEAM, &live);
    let later = r
        .driver
        .revert(&agent, &live, RevertFor::Crash)
        .await
        .unwrap();
    assert_eq!(
        later,
        Reverted::Later {
            state: "running".into()
        }
    );
    assert_eq!(r.fake.count("RevertActor"), 0);
    r.fake.advance(Duration::from_secs(3));
    let done = r
        .driver
        .revert(&agent, &live, RevertFor::Crash)
        .await
        .unwrap();
    assert!(matches!(done, Reverted::Done(_)), "{done:?}");
    assert_eq!(r.fake.count("RevertActor"), 1);
}

/// A resume that fails took 31 s and ten 503s on a cluster, the
/// session `RESUMING` meanwhile. A revert asked then, for a crash or for a
/// dead process, reverts nothing and is no failure: a later pass looks
/// again for the crash, and finds it `CRASHED` once the resume has failed.
#[tokio::test]
async fn a_revert_during_a_slow_failed_resume_waits_for_a_later_pass() {
    let r = settled_rig().await;
    let agent = notes();
    let live = saved_running(&r, &agent, "live").await;
    let since = tokio::time::Instant::now();
    r.fake.set_state(TEAM, &live, ate::ActorState::Resuming);
    let later = r
        .driver
        .revert(&agent, &live, RevertFor::Crash)
        .await
        .unwrap();
    assert_eq!(
        later,
        Reverted::Later {
            state: "resuming".into()
        }
    );
    let dead = r
        .driver
        .revert(&agent, &live, dead_since(since))
        .await
        .unwrap();
    assert_eq!(
        dead,
        Reverted::NotRunning {
            state: "resuming".into()
        }
    );
    assert_eq!(r.fake.count("RevertActor"), 0);
    r.fake.set_state(TEAM, &live, ate::ActorState::Crashed);
    let done = r
        .driver
        .revert(&agent, &live, RevertFor::Crash)
        .await
        .unwrap();
    assert!(matches!(done, Reverted::Done(_)), "{done:?}");
}

// ---- The Events of what the driver does ----

/// What the driver does is written as Events on the agent's
/// ConfigMap: a session refused for the cap, a synchronous suspend that
/// saved (an asynchronous one is no save), a crash a suspend found, a
/// revert with Substrate's crash message, and a session removed. A failed
/// Event write fails none of them.
#[tokio::test]
async fn what_the_driver_does_is_written_as_events() {
    let mut r = rig().await;
    let written = super::tests::add_events(&mut r.driver, Duration::from_secs(60));
    let events = r.driver.events().unwrap().clone();
    let one = crate::testing::file("notes", &[("v1", &["/data"])], "v1", 1);

    // The cap.
    let a = open(&r, &one, &session(&nightly(), "a")).await.unwrap();
    let full = open(&r, &one, &session(&nightly(), "b")).await.unwrap_err();
    assert!(matches!(full, OpenError::Full { .. }), "{full:?}");
    events.settled().await;
    assert_eq!(written.reasons(), ["SessionRefused"]);
    let refused = &written.creates()[0];
    assert_eq!(refused.type_.as_deref(), Some("Warning"));
    assert_eq!(refused.involved_object.name.as_deref(), Some("notes"));
    assert!(
        refused.message.as_deref().unwrap().contains("sessions.max"),
        "{refused:?}"
    );

    // A synchronous suspend saves; an asynchronous one does not.
    r.control.resume_actor(TEAM, a.actor.name()).await.unwrap();
    r.driver
        .suspend(&one, a.actor.name(), SuspendFor::Idle)
        .await
        .unwrap();
    let bare = crate::testing::file("bare", &[("v1", &[])], "v1", 10);
    let quick = running(&r, &bare, "quick").await;
    r.driver
        .suspend(&bare, &quick, SuspendFor::Idle)
        .await
        .unwrap();
    events.settled().await;
    assert_eq!(written.reasons(), ["SessionRefused", "Saved"]);

    // A crash a suspend finds, then its revert, with Substrate's message.
    let live = running(&r, &one, "a").await;
    r.fake.kill_sandbox(TEAM, &live);
    let found = r
        .driver
        .suspend(&one, &live, SuspendFor::Save)
        .await
        .unwrap();
    assert!(matches!(found, Suspended::Crashed { .. }));
    let message = r
        .fake
        .actor(TEAM, &live)
        .unwrap()
        .crash_message()
        .unwrap()
        .to_owned();
    r.driver
        .revert(&one, &live, RevertFor::Crash)
        .await
        .unwrap();
    events.settled().await;
    assert_eq!(
        written.reasons(),
        ["SessionRefused", "Saved", "Crashed", "Reverted"]
    );
    let reverted = written.creates()[3].message.clone().unwrap();
    assert!(reverted.contains(&message), "{reverted}");

    // A candidate session deleted. The Event write fails: the delete does
    // not.
    let candidate = open(&r, &notes(), &session(&scenario(), "s1").on("v2"))
        .await
        .unwrap();
    written
        .broken
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        r.driver
            .delete_candidate(&notes(), candidate.actor.name())
            .await
            .unwrap(),
        Deleted::Now
    );
    events.settled().await;
    assert_eq!(events.failed(), 1);
    written
        .broken
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let other = open(&r, &notes(), &session(&scenario(), "s2").on("v2"))
        .await
        .unwrap();
    r.driver
        .delete_candidate(&notes(), other.actor.name())
        .await
        .unwrap();
    events.settled().await;
    // Not before the window of the failed one has passed: counted.
    assert!(!written.reasons().contains(&"SessionRemoved".to_owned()));
}

/// The team's trial account reaches a draft version on trial, whose file
/// names it, on its candidate route, and nothing else: not a serving
/// agent's version on its candidate route, and no serving route at all.
#[tokio::test]
async fn the_trial_account_reaches_a_draft_version_on_trial_and_nothing_else() {
    let r = rig().await;
    let trial = tenir_record::agent::trial_caller(&tenir_record::Name::new(TEAM).unwrap()).unwrap();
    // A serving agent: its file does not name the trial account.
    let serving = notes();
    for asking in [session(&trial, "t").on("v2"), session(&trial, "t")] {
        let error = open(&r, &serving, &asking).await.unwrap_err();
        assert!(
            matches!(error, OpenError::Refused(Refusal::TrialAccount { .. })),
            "{error:?}"
        );
    }
    // A draft version on trial: its file names the trial account alone.
    let mut f = notes_file();
    f.settings.callers = vec![trial.clone()];
    let on_trial = read(&f);
    let error = open(&r, &on_trial, &session(&trial, "t"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, OpenError::Refused(Refusal::TrialAccount { .. })),
        "{error:?}"
    );
    assert!(r.fake.actors(TEAM).is_empty());
    let opened = open(&r, &on_trial, &session(&trial, "t").on("v2"))
        .await
        .unwrap();
    assert_eq!(opened.kind, Kind::Candidate);
}

/// A new version beside an agent that serves per tenant keeps the agent's
/// `per`: the trial account, listed among the file's callers while the
/// version is beside, names no session, and is admitted on the candidate
/// route as its own tenant; its end resolves the same actor, and ends it.
/// A request that names a session is refused there, as for any caller of
/// an agent that serves per tenant. Fails when the trial account must name
/// a session, which such an agent refuses with 400.
#[tokio::test]
async fn the_trial_account_is_its_own_tenant_on_a_per_tenant_agent_s_candidate_route() {
    let r = rig().await;
    let trial = tenir_record::agent::trial_caller(&tenir_record::Name::new(TEAM).unwrap()).unwrap();
    let mut f = notes_file();
    f.settings.per = tenir_record::agent::Per::Tenant;
    f.settings.callers.push(trial.clone());
    let beside = read(&f);
    let error = open(&r, &beside, &session(&trial, "t").on("v2"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, OpenError::BadRequest(BadRequest::NotTaken { .. })),
        "{error:?}"
    );
    let opened = open(&r, &beside, &bare(&trial).on("v2")).await.unwrap();
    assert_eq!(opened.kind, Kind::Candidate);
    let actor = opened.actor.name().to_owned();
    assert_eq!(r.fake.actors(TEAM).len(), 1);
    // The end the trial's Job sends: the same request, on `_tenir/session`.
    let admitted = r
        .driver
        .admit(&beside, &bare(&trial).on("v2").ask())
        .unwrap();
    assert_eq!(admitted.actor, actor);
    let ended = r
        .driver
        .end_session(&beside, &admitted.actor, EndFor::Caller)
        .await
        .unwrap();
    assert!(matches!(ended, Ended::Deleted(_)), "{ended:?}");
    assert!(r.fake.actors(TEAM).is_empty());
}
