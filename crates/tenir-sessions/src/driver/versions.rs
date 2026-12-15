// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the agent's file says about versions, against the in-process fake
//! of Agent Substrate: a session stays on its version; a version marked
//! "move everyone" takes every session at its next suspend; a template no
//! session is left on goes; a retiring agent's sessions end, then its
//! templates go.

use std::time::Duration;

use tenir_record::agent::AgentFile;
use tenir_substrate::control::ate;
use tonic::Code;

use super::tests::{Rig, add_events, caller, driver_of, notes, notes_file, rig, template_of, v};
use super::*;
use crate::ask::OpenError;
use crate::testing::{TEAM, agent_file, read, session};

/// Opens the session `name` of `support/nightly-triage` with `agent`, and
/// returns its actor's name.
async fn open(r: &Rig, agent: &DriverFile, name: &str) -> String {
    let c = caller("support/nightly-triage");
    r.driver
        .open_session(agent, &session(&c, name).ask())
        .await
        .unwrap()
        .actor
        .name()
        .to_owned()
}

/// Opens the candidate session `name` of the scenario account on
/// `version`.
async fn open_candidate(r: &Rig, agent: &DriverFile, name: &str, version: &str) -> String {
    r.driver
        .open_session(
            agent,
            &session(&crate::testing::scenario(), name).on(version).ask(),
        )
        .await
        .unwrap()
        .actor
        .name()
        .to_owned()
}

fn template(r: &Rig, actor: &str) -> String {
    r.fake.actor(TEAM, actor).unwrap().template().to_owned()
}

fn state(r: &Rig, actor: &str) -> ate::ActorState {
    r.fake.actor(TEAM, actor).unwrap().state()
}

/// The router resumes `actor` for a request.
fn resume(r: &Rig, actor: &str) {
    assert_eq!(r.fake.request(TEAM, actor).status, 200, "{actor}");
}

/// `notes`, changed by `change`, as the driver reads it.
fn notes_with(change: impl FnOnce(&mut AgentFile)) -> DriverFile {
    let mut f = notes_file();
    change(&mut f);
    read(&f)
}

/// `notes` giving new sessions `v2` and marking it "move everyone".
fn marked() -> DriverFile {
    notes_with(|f| {
        f.settings.new_sessions = v("v2");
        f.settings.move_everyone = Some(v("v2"));
    })
}

/// `notes` marked retiring.
fn retiring() -> DriverFile {
    notes_with(|f| f.retire = true)
}

/// The Events written with `reason`: their messages, oldest first.
async fn said(r: &Rig, written: &crate::events::memory::Written, reason: &str) -> Vec<String> {
    r.driver.events().unwrap().settled().await;
    written
        .creates()
        .iter()
        .filter(|e| e.reason.as_deref() == Some(reason))
        .map(|e| e.message.clone().unwrap_or_default())
        .collect()
}

async fn pass(r: &Rig, agent: &DriverFile) -> VersionsPass {
    let actors = r.driver.actors().await.unwrap();
    let templates = r.driver.templates().await.unwrap();
    r.driver
        .versions_pass(agent, &actors, &templates)
        .await
        .unwrap()
}

// A session stays on its version.

/// A file that gives new sessions another version, with no mark: a session
/// keeps its template through every suspend, save, drain, resume and
/// revert, and only a new session gets the new version. Nothing is moved.
#[tokio::test]
async fn a_session_stays_on_its_version_through_suspends_saves_drains_and_reverts() {
    let r = rig().await;
    let a = open(&r, &notes(), "a").await;
    let after = notes_with(|f| f.settings.new_sessions = v("v2"));
    let v1 = template_of(&after, "v1");
    for why in [SuspendFor::Idle, SuspendFor::Save, SuspendFor::Draining] {
        resume(&r, &a);
        let done = r.driver.suspend(&after, &a, why).await.unwrap();
        assert!(
            matches!(&done, Suspended::Done(s) if s.template() == v1),
            "{why:?}: {done:?}"
        );
        assert_eq!(template(&r, &a), v1, "{why:?}");
    }
    resume(&r, &a);
    r.fake.set_state(TEAM, &a, ate::ActorState::Crashed);
    r.driver.revert(&after, &a, RevertFor::Crash).await.unwrap();
    assert_eq!(template(&r, &a), v1);
    resume(&r, &a);
    assert_eq!(template(&r, &a), v1);
    let b = open(&r, &after, "b").await;
    assert_eq!(template(&r, &b), template_of(&after, "v2"));
    assert_eq!(r.fake.count("UpdateActor"), 0);
    // A pass deletes nothing: both versions are named and have sessions.
    assert_eq!(pass(&r, &after).await, VersionsPass::default());
}

/// A session whose version the file no longer names goes on as it is: it
/// suspends, resumes and is reverted on its template, which no pass
/// deletes while it is on it.
#[tokio::test]
async fn a_session_whose_version_the_file_no_longer_names_goes_on_as_it_is() {
    let r = rig().await;
    let a = open(&r, &notes(), "a").await;
    let v1 = template_of(&notes(), "v1");
    let only_v2 = read(&agent_file("notes", &[("v2", &["/data"])], "v2", 200));
    resume(&r, &a);
    r.driver
        .suspend(&only_v2, &a, SuspendFor::Idle)
        .await
        .unwrap();
    resume(&r, &a);
    r.fake.set_state(TEAM, &a, ate::ActorState::Crashed);
    r.driver
        .revert(&only_v2, &a, RevertFor::Crash)
        .await
        .unwrap();
    assert_eq!(template(&r, &a), v1);
    r.driver.ensure_templates(&only_v2).await.unwrap();
    assert_eq!(pass(&r, &only_v2).await.deleted, Vec::<String>::new());
    assert!(r.fake.templates(TEAM).contains(&v1));
    assert_eq!(r.fake.count("DeleteActorTemplate"), 0, "not even asked");
    assert_eq!(r.fake.count("UpdateActor"), 0);
}

// "Move everyone".

/// With `v2` marked "move everyone", a suspend and a revert move the
/// session in the same act, before they answer; the files it kept go with
/// it, and each move is said in an Event, one series for each pair of
/// versions. Fails when the suspend or the revert does not move.
#[tokio::test]
async fn a_suspend_and_a_revert_move_the_session_to_the_version_marked_move_everyone() {
    let mut r = rig().await;
    let written = add_events(&mut r.driver, Duration::from_millis(10));
    let a = open(&r, &notes(), "a").await;
    let b = open(&r, &notes(), "b").await;
    let v2 = template_of(&marked(), "v2");
    // a: an idle suspend.
    resume(&r, &a);
    r.fake.write_file(TEAM, &a, "/data/note", b"kept");
    let done = r
        .driver
        .suspend(&marked(), &a, SuspendFor::Idle)
        .await
        .unwrap();
    assert!(
        matches!(&done, Suspended::Done(s) if s.template() == v2),
        "{done:?}"
    );
    resume(&r, &a);
    assert_eq!(template(&r, &a), v2);
    assert_eq!(
        r.fake.files(TEAM, &a).get("/data/note").map(Vec::as_slice),
        Some(&b"kept"[..])
    );
    // b: saved, crashed, reverted to its save.
    resume(&r, &b);
    r.driver
        .suspend(&notes(), &b, SuspendFor::Save)
        .await
        .unwrap();
    resume(&r, &b);
    r.fake.set_state(TEAM, &b, ate::ActorState::Crashed);
    let reverted = r
        .driver
        .revert(&marked(), &b, RevertFor::Crash)
        .await
        .unwrap();
    assert!(
        matches!(&reverted, Reverted::Done(s) if s.template() == v2),
        "{reverted:?}"
    );
    assert_eq!(r.fake.count("UpdateActor"), 2);
    let moved = said(&r, &written, "Moved").await;
    assert_eq!(moved.len(), 1, "one series for v1 to v2: {moved:?}");
    assert!(
        moved[0].contains("from version v1 to version v2"),
        "{moved:?}"
    );
}

/// A session that runs is not cut for the mark: a look at it moves
/// nothing and asks nothing of Agent Substrate.
#[tokio::test]
async fn a_running_session_is_not_moved() {
    let r = rig().await;
    let a = open(&r, &notes(), "a").await;
    resume(&r, &a);
    r.fake.forget_calls();
    assert_eq!(
        r.driver.move_everyone(&marked(), &a).await.unwrap(),
        Move::Stays
    );
    assert_eq!(r.fake.count("UpdateActor"), 0);
    assert_eq!(state(&r, &a), ate::ActorState::Running);
}

/// The mark holds for the version it came with: a file that names `v3`
/// for new sessions and marks `v2` moves sessions to `v2`; a later file
/// that names another version for new sessions without the mark moves
/// nobody. Fails when the driver moves to the version for new sessions.
#[tokio::test]
async fn the_mark_holds_for_its_version_and_a_file_without_it_moves_nobody() {
    let r = rig().await;
    let three = |mark: Option<&str>| {
        let mut f = agent_file(
            "notes",
            &[("v1", &["/data"]), ("v2", &["/data"]), ("v3", &["/data"])],
            "v1",
            200,
        );
        f.settings.new_sessions = v("v3");
        f.settings.move_everyone = mark.map(v);
        read(&f)
    };
    let a = open(&r, &three(None), "a").await;
    let b = open(&r, &notes(), "b").await;
    resume(&r, &a);
    r.driver
        .suspend(&three(Some("v2")), &a, SuspendFor::Idle)
        .await
        .unwrap();
    assert_eq!(template(&r, &a), template_of(&three(None), "v2"));
    // The mark taken back: b stays on v1.
    resume(&r, &b);
    r.driver
        .suspend(&three(None), &b, SuspendFor::Idle)
        .await
        .unwrap();
    assert_eq!(
        r.driver.move_everyone(&three(None), &b).await.unwrap(),
        Move::Stays
    );
    assert_eq!(template(&r, &b), template_of(&notes(), "v1"));
    assert_eq!(r.fake.count("UpdateActor"), 1);
}

/// A session whose kept directories are not those of the marked version
/// stays on its version, and that is said once for that session and
/// version, in an Event: a later suspend, or a later look, asks nothing.
/// Fails when the driver points it at the marked version's template, or
/// says it at every suspend.
#[tokio::test]
async fn a_session_that_keeps_other_directories_stays_and_is_said_once() {
    let mut r = rig().await;
    let written = add_events(&mut r.driver, Duration::from_millis(10));
    let before = read(&agent_file("notes", &[("v0", &["/cache"])], "v0", 200));
    let a = open(&r, &before, "a").await;
    let v0 = template_of(&before, "v0");
    let mut after = agent_file("notes", &[("v1", &["/data"])], "v1", 200);
    after.settings.move_everyone = Some(v("v1"));
    let after = read(&after);
    for _ in 0..2 {
        resume(&r, &a);
        let done = r
            .driver
            .suspend(&after, &a, SuspendFor::Idle)
            .await
            .unwrap();
        assert!(
            matches!(&done, Suspended::Done(s) if s.template() == v0),
            "{done:?}"
        );
    }
    r.fake.forget_calls();
    assert_eq!(
        r.driver.move_everyone(&after, &a).await.unwrap(),
        Move::CannotMove
    );
    assert!(!r.driver.moves(&after, &a, &v0));
    assert_eq!(r.fake.count("UpdateActor"), 0);
    assert_eq!(r.fake.count("GetActorTemplate"), 0, "not compared again");
    let not_moved = said(&r, &written, "NotMoved").await;
    assert_eq!(not_moved.len(), 1, "{not_moved:?}");
    assert!(
        not_moved[0].contains("keeps other directories"),
        "{not_moved:?}"
    );
    assert_eq!(template(&r, &a), v0);
}

/// A move that fails in a suspend leaves the session suspended on its
/// version, never on a template the file does not hold, and is said; a
/// later look moves it.
#[tokio::test]
async fn a_move_that_fails_leaves_the_session_suspended_on_its_version_and_is_said() {
    let mut r = rig().await;
    let written = add_events(&mut r.driver, Duration::from_millis(10));
    let a = open(&r, &notes(), "a").await;
    resume(&r, &a);
    r.fake.fail(
        "UpdateActor",
        Code::Unavailable,
        "Agent Substrate is busy",
        3,
    );
    let done = r
        .driver
        .suspend(&marked(), &a, SuspendFor::Idle)
        .await
        .unwrap();
    assert!(matches!(&done, Suspended::Done(_)), "{done:?}");
    assert_eq!(state(&r, &a), ate::ActorState::Suspended);
    assert_eq!(template(&r, &a), template_of(&notes(), "v1"));
    let failed = said(&r, &written, "MoveFailed").await;
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(
        failed[0].contains("stays suspended on version v1"),
        "{failed:?}"
    );
    let moved = r.driver.move_everyone(&marked(), &a).await.unwrap();
    assert!(matches!(&moved, Move::Moved { .. }), "{moved:?}");
    assert_eq!(template(&r, &a), template_of(&marked(), "v2"));
}

/// A candidate session is never moved, by a suspend or a look. Fails when
/// a candidate session is moved.
#[tokio::test]
async fn a_candidate_session_is_never_moved() {
    let r = rig().await;
    let c = open_candidate(&r, &notes(), "c", "v1").await;
    resume(&r, &c);
    r.driver
        .suspend(&marked(), &c, SuspendFor::Idle)
        .await
        .unwrap();
    assert_eq!(
        r.driver.move_everyone(&marked(), &c).await.unwrap(),
        Move::Stays
    );
    assert!(!r.driver.moves(&marked(), &c, &template_of(&notes(), "v1")));
    assert_eq!(template(&r, &c), template_of(&notes(), "v1"));
    assert_eq!(r.fake.count("UpdateActor"), 0);
}

/// A move parked between its two calls (the template made sure of, the
/// actor not yet pointed at it) while a pass, served a file that no longer
/// names the marked version, would delete that template: the delete waits
/// for the move, its fresh list then finds the session on the template,
/// and keeps it. Fails without the agent's lock around the move: the
/// template goes in the middle, and the move fails or leaves the session on
/// a template that is gone.
#[tokio::test]
async fn a_move_parked_before_it_points_the_session_keeps_the_template_from_a_pass_s_delete() {
    let r = rig().await;
    r.driver.ensure_templates(&notes()).await.unwrap();
    let a = open(&r, &notes(), "a").await;
    let v2 = template_of(&marked(), "v2");
    // The pass's lists, taken before the move: no actor on v2.
    let actors = r.driver.actors().await.unwrap();
    let templates = r.driver.templates().await.unwrap();
    let only_v1 = read(&agent_file("notes", &[("v1", &["/data"])], "v1", 200));
    r.fake.delay("UpdateActor", Duration::from_millis(300));
    let file = marked();
    let moving = r.driver.move_everyone(&file, &a);
    let passing = async {
        while r.fake.in_server("UpdateActor") == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        r.driver
            .versions_pass(&only_v1, &actors, &templates)
            .await
            .unwrap()
    };
    let (moved, passed) = tokio::join!(moving, passing);
    let moved = moved.unwrap();
    assert!(matches!(&moved, Move::Moved { .. }), "{moved:?}");
    assert_eq!(passed, VersionsPass::default());
    assert_eq!(template(&r, &a), v2);
    assert!(r.fake.templates(TEAM).contains(&v2));
    assert_eq!(r.fake.count("DeleteActorTemplate"), 0);
}

/// A move that holds a file older than the one the driver was served last,
/// whose marked version that file no longer names, moves nothing: it does
/// not make the template again, nor point the session at it, by a look or
/// in a suspend's act. Fails when a move goes by its own file alone.
#[tokio::test]
async fn a_move_with_an_older_file_whose_marked_version_is_gone_moves_nothing() {
    let r = rig().await;
    r.driver.ensure_templates(&notes()).await.unwrap();
    let a = open(&r, &notes(), "a").await;
    let v2 = template_of(&marked(), "v2");
    let only_v1 = read(&agent_file("notes", &[("v1", &["/data"])], "v1", 200));
    assert_eq!(pass(&r, &only_v1).await.deleted, std::slice::from_ref(&v2));
    r.fake.forget_calls();
    assert_eq!(
        r.driver.move_everyone(&marked(), &a).await.unwrap(),
        Move::Stays
    );
    resume(&r, &a);
    let done = r
        .driver
        .suspend(&marked(), &a, SuspendFor::Idle)
        .await
        .unwrap();
    assert!(matches!(&done, Suspended::Done(_)), "{done:?}");
    assert_eq!(template(&r, &a), template_of(&notes(), "v1"));
    assert!(!r.fake.templates(TEAM).contains(&v2));
    assert_eq!(r.fake.count("CreateActorTemplate"), 0);
    assert_eq!(r.fake.count("UpdateActor"), 0);
}

// A version no session is left on.

/// A template the file no longer names is kept while a session is on it,
/// and deleted by the next pass once none is, with an Event; the file's
/// own template stays. Fails when a pass deletes a template with a session
/// on it, or deletes none.
#[tokio::test]
async fn a_template_no_session_is_left_on_goes_once_the_file_names_it_no_longer() {
    let mut r = rig().await;
    let written = add_events(&mut r.driver, Duration::from_millis(10));
    r.driver.ensure_templates(&notes()).await.unwrap();
    let a = open(&r, &notes(), "a").await;
    let (v1, v2) = (template_of(&notes(), "v1"), template_of(&notes(), "v2"));
    let only_v2 = read(&agent_file("notes", &[("v2", &["/data"])], "v2", 200));
    assert_eq!(pass(&r, &only_v2).await, VersionsPass::default());
    assert_eq!(r.fake.count("DeleteActorTemplate"), 0);
    r.driver
        .end_session(&only_v2, &a, EndFor::Caller)
        .await
        .unwrap();
    assert_eq!(pass(&r, &only_v2).await.deleted, std::slice::from_ref(&v1));
    assert_eq!(r.fake.templates(TEAM), std::slice::from_ref(&v2));
    assert_eq!(pass(&r, &only_v2).await, VersionsPass::default());
    let deleted = said(&r, &written, "TemplateDeleted").await;
    assert_eq!(deleted.len(), 1);
    assert!(deleted[0].contains(&v1), "{deleted:?}");
}

/// An actor made on a template between the pass's list and its delete
/// keeps the template: the delete lists the actors again, under the
/// agent's lock, and asks nothing. Fails without that fresh list.
#[tokio::test]
async fn an_actor_made_on_a_template_after_the_pass_s_list_keeps_it() {
    let r = rig().await;
    r.driver.ensure_templates(&notes()).await.unwrap();
    let actors = r.driver.actors().await.unwrap();
    let templates = r.driver.templates().await.unwrap();
    // After the pass's lists: a session on v1, from a file that names it.
    let a = open(&r, &notes(), "a").await;
    let only_v2 = read(&agent_file("notes", &[("v2", &["/data"])], "v2", 200));
    let passed = r
        .driver
        .versions_pass(&only_v2, &actors, &templates)
        .await
        .unwrap();
    assert_eq!(passed, VersionsPass::default());
    assert!(r.fake.templates(TEAM).contains(&template(&r, &a)));
    assert_eq!(r.fake.count("DeleteActorTemplate"), 0, "not even asked");
}

/// Agent Substrate refusing the delete of a template, as it refuses one it
/// holds an actor on, leaves the template, says so in an Event, and a
/// later pass deletes it. Fails when a refusal is not said.
#[tokio::test]
async fn a_delete_agent_substrate_refuses_leaves_the_template_and_is_said() {
    let mut r = rig().await;
    let written = add_events(&mut r.driver, Duration::from_millis(10));
    r.driver.ensure_templates(&notes()).await.unwrap();
    let v1 = template_of(&notes(), "v1");
    let only_v2 = read(&agent_file("notes", &[("v2", &["/data"])], "v2", 200));
    r.fake.fail(
        "DeleteActorTemplate",
        Code::FailedPrecondition,
        "template has actors",
        1,
    );
    assert_eq!(pass(&r, &only_v2).await, VersionsPass::default());
    assert!(r.fake.templates(TEAM).contains(&v1));
    let kept = said(&r, &written, "TemplateKept").await;
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(kept[0].contains("template has actors"), "{kept:?}");
    assert_eq!(pass(&r, &only_v2).await.deleted, std::slice::from_ref(&v1));
}

/// A candidate session holds its template as a serving one does.
#[tokio::test]
async fn a_template_a_candidate_session_is_on_is_kept() {
    let r = rig().await;
    let c = open_candidate(&r, &notes(), "c", "v2").await;
    let only_v1 = read(&agent_file("notes", &[("v1", &["/data"])], "v1", 200));
    r.driver.ensure_templates(&only_v1).await.unwrap();
    assert_eq!(pass(&r, &only_v1).await, VersionsPass::default());
    assert!(r.fake.templates(TEAM).contains(&template(&r, &c)));
    assert_eq!(r.fake.count("DeleteActorTemplate"), 0, "not even asked");
}

/// A pass deletes only this agent's templates: never another agent's,
/// one whose name starts with this agent's (`notes-a`) among them.
#[tokio::test]
async fn templates_of_another_agent_and_of_one_whose_name_starts_with_this_one_are_kept() {
    let r = rig().await;
    let others = [
        read(&agent_file("notes-a", &[("v1", &["/data"])], "v1", 10)),
        read(&agent_file("todos", &[("v1", &["/data"])], "v1", 10)),
    ];
    for f in &others {
        r.driver.ensure_templates(f).await.unwrap();
        assert!(!is_template_of(&v("notes"), &template_of(f, "v1")));
    }
    r.driver.ensure_templates(&notes()).await.unwrap();
    let only_v2 = read(&agent_file("notes", &[("v2", &["/data"])], "v2", 200));
    assert_eq!(
        pass(&r, &only_v2).await.deleted,
        [template_of(&notes(), "v1")]
    );
    let mut left = r.fake.templates(TEAM);
    left.sort();
    let mut want = vec![
        template_of(&others[0], "v1"),
        template_of(&others[1], "v1"),
        template_of(&notes(), "v2"),
    ];
    want.sort();
    assert_eq!(left, want);
    assert!(is_template_of(&v("notes"), &template_of(&notes(), "v1")));
    assert!(!is_template_of(&v("notes"), "notes-a-1234abcd"));
    assert!(!is_template_of(&v("notes"), "notes-1234ABCD"));
    assert!(!is_template_of(&v("notes"), "notes-1234abcd0"));
}

/// AX names a task's template `<task>-<run id>-tmpl-<8 hex>` in the atespace
/// a team's agents share. For no agent name that the driver's read accepts
/// is such a template an agent's: the one name that would own it, the task's
/// template without its hash, ends in `-tmpl`, which the read refuses.
#[test]
fn a_task_s_template_is_never_an_agent_s_for_a_name_the_read_accepts() {
    let task = "echo-s91f434-20261123t160946-d0d8-tmpl-5b8411c2";
    let reads = |name: &str| {
        AgentFile::read_for_driver(&crate::testing::text(&agent_file(
            name,
            &[("v1", &["/data"])],
            "v1",
            10,
        )))
        .is_ok()
    };
    // The name that would own it is refused.
    let owner = &task[..task.len() - 9];
    assert!(is_template_of(&v(owner), task));
    assert!(!reads(owner));
    // Every other name cut from it, and every longer or shorter one, is
    // read or refused, and none that is read owns it.
    let mut accepted = 0;
    for end in 1..task.len() {
        let Ok(name) = Name::new(&task[..end]) else {
            continue;
        };
        if reads(name.as_str()) {
            accepted += 1;
            assert!(!is_template_of(&name, task), "{name}");
        }
    }
    assert!(accepted > 10, "{accepted}");
}

/// At most [`TEMPLATE_DELETES_A_PASS`] templates go in one pass; the next
/// pass takes the rest.
#[tokio::test]
async fn a_pass_deletes_a_bounded_number_of_templates() {
    let r = rig().await;
    let names = ["v1", "v2", "v3", "v4", "v5", "v6"];
    let versions: Vec<(&str, &[&str])> = names.iter().map(|n| (*n, &["/data"][..])).collect();
    r.driver
        .ensure_templates(&read(&agent_file("notes", &versions, "v1", 200)))
        .await
        .unwrap();
    let only_v6 = read(&agent_file("notes", &[("v6", &["/data"])], "v6", 200));
    assert_eq!(
        pass(&r, &only_v6).await.deleted.len(),
        TEMPLATE_DELETES_A_PASS
    );
    assert_eq!(pass(&r, &only_v6).await.deleted.len(), 1);
    assert_eq!(r.fake.templates(TEAM), [template_of(&only_v6, "v6")]);
}

/// A file with a template entry for no version of its settings may hold
/// any template under it: nothing is deleted.
#[tokio::test]
async fn a_file_with_a_template_entry_for_no_version_deletes_nothing() {
    let r = rig().await;
    r.driver.ensure_templates(&notes()).await.unwrap();
    let stray = notes_with(|f| {
        f.settings.versions.retain(|s| s.name.as_str() == "v2");
        f.settings.new_sessions = v("v2");
    });
    assert!(!stray.stray.is_empty());
    assert_eq!(pass(&r, &stray).await, VersionsPass::default());
    assert_eq!(r.fake.templates(TEAM).len(), 2);
}

// A retiring agent.

/// A retiring agent's sessions end, a running one too, then its templates
/// go, the ones its file names among them, and a `Retired` Event says so
/// once. Fails when a retiring agent's sessions are left, or its templates.
#[tokio::test]
async fn a_retiring_agent_s_sessions_end_then_its_templates_go_and_it_is_said_once() {
    let mut r = rig().await;
    let written = add_events(&mut r.driver, Duration::from_millis(10));
    r.driver.ensure_templates(&notes()).await.unwrap();
    let running = open(&r, &notes(), "running").await;
    resume(&r, &running);
    let suspended = open(&r, &notes(), "suspended").await;
    let candidate = open_candidate(&r, &notes(), "c", "v2").await;
    let other = read(&agent_file("todos", &[("v1", &["/data"])], "v1", 10));
    let kept = open(&r, &other, "kept").await;
    let first = pass(&r, &retiring()).await;
    let mut ended = first.retiring.clone().unwrap().ended;
    ended.sort();
    let mut want = vec![running, suspended, candidate];
    want.sort();
    assert_eq!(ended, want);
    assert!(
        first.deleted.is_empty(),
        "the templates wait for the next pass"
    );
    assert!(!first.retiring.unwrap().done);
    let second = pass(&r, &retiring()).await;
    assert_eq!(second.deleted.len(), 2);
    assert!(second.retiring.unwrap().done);
    assert_eq!(
        r.fake.templates(TEAM),
        [template_of(&other, "v1")],
        "another agent's template stays"
    );
    assert_eq!(
        r.fake
            .actors(TEAM)
            .iter()
            .map(|a| a.name().to_owned())
            .collect::<Vec<_>>(),
        [kept]
    );
    let retired = said(&r, &written, "Retired").await;
    assert_eq!(retired.len(), 1, "{retired:?}");
    assert!(
        retired[0].contains("3 session(s) and 2 template(s)"),
        "{retired:?}"
    );
    // Said once: a later pass records nothing more, not even a count in the
    // same Event.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let third = pass(&r, &retiring()).await;
    assert!(third.retiring.unwrap().done);
    tokio::time::sleep(Duration::from_millis(20)).await;
    let events = r.driver.events().unwrap();
    events.flush();
    events.settled().await;
    let again: Vec<_> = written
        .patches()
        .into_iter()
        .filter(|(_, _, m)| m.contains("is retired"))
        .collect();
    assert!(again.is_empty(), "{again:?}");
}

/// An open already making its session, under the agent's lock, when a
/// retiring pass begins: the pass's lists, taken before, hold neither its
/// template nor its session. That pass does not say the agent retired; the
/// next ends the session, and the one after deletes the template and says
/// it, once. Fails when `Retired` is said from the pass's lists less what
/// it deleted.
#[tokio::test]
async fn an_open_under_way_when_the_retire_pass_begins_puts_retired_off_until_it_is_ended() {
    let mut r = rig().await;
    let written = add_events(&mut r.driver, Duration::from_millis(10));
    // The pass's lists, taken before the open: nothing of notes.
    let actors = r.driver.actors().await.unwrap();
    let templates = r.driver.templates().await.unwrap();
    r.fake.delay("CreateActor", Duration::from_millis(200));
    let before = notes();
    let opening = open(&r, &before, "late");
    let marked = retiring();
    let passing = async {
        while r.fake.in_server("CreateActor") == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        r.driver
            .versions_pass(&marked, &actors, &templates)
            .await
            .unwrap()
    };
    let (late, first) = tokio::join!(opening, passing);
    let first = first.retiring.unwrap();
    assert!(!first.done, "the open's session and template are left");
    assert!(r.fake.actor(TEAM, &late).is_some());
    assert!(said(&r, &written, "Retired").await.is_empty());
    let second = pass(&r, &retiring()).await.retiring.unwrap();
    assert_eq!(second.ended, std::slice::from_ref(&late));
    assert!(said(&r, &written, "Retired").await.is_empty());
    let third = pass(&r, &retiring()).await;
    assert!(third.retiring.unwrap().done);
    assert!(r.fake.templates(TEAM).is_empty() && r.fake.actors(TEAM).is_empty());
    assert_eq!(said(&r, &written, "Retired").await.len(), 1);
}

/// Once the file the driver was served carries the retire mark, an open of
/// a new session whose request took the file before the mark is refused
/// as a retiring agent's caller is, and makes nothing, after `Retired`
/// too; a move whose file took the mark before is refused as well. Fails
/// when an open or a move goes by its own file alone.
#[tokio::test]
async fn an_open_or_a_move_with_a_file_from_before_the_retire_mark_makes_nothing() {
    let r = rig().await;
    r.driver.ensure_templates(&notes()).await.unwrap();
    let a = open(&r, &notes(), "a").await;
    // The pass that brings the mark records it before it acts.
    r.driver.ensure_templates(&retiring()).await.unwrap();
    r.fake.forget_calls();
    assert_eq!(
        r.driver.move_everyone(&marked(), &a).await.unwrap(),
        Move::Stays
    );
    assert_eq!(r.fake.count("UpdateActor"), 0);
    // The sessions end, then the templates go, and the agent is retired.
    pass(&r, &retiring()).await;
    assert!(pass(&r, &retiring()).await.retiring.unwrap().done);
    r.fake.forget_calls();
    let c = caller("support/nightly-triage");
    let late = r
        .driver
        .open_session(&notes(), &session(&c, "late").ask())
        .await
        .unwrap_err();
    assert!(matches!(late, OpenError::Retiring { .. }), "{late:?}");
    assert_eq!(r.fake.count("CreateActor"), 0);
    assert_eq!(r.fake.count("CreateActorTemplate"), 0);
    assert!(r.fake.actors(TEAM).is_empty() && r.fake.templates(TEAM).is_empty());
}

/// A replica that takes the lease makes nothing from files it read before
/// its term. The leader reads the retire mark, finds nothing left, says the
/// agent retired and hands the lease back; the standby, which read the file
/// before the mark, leads at once. Its open of a new session with that file
/// is refused as a passing condition, and makes neither a template nor a
/// session, until a pass of its own term has read the files; then it is
/// refused as a retiring agent's. A session that exists, of another agent,
/// is found through the change of leader as before. Fails when a replica
/// makes a session from files it read before its term.
#[tokio::test]
async fn a_replica_that_takes_the_lease_makes_nothing_from_files_read_before_its_term() {
    let mut r = rig().await;
    let written = add_events(&mut r.driver, Duration::from_millis(10));
    let other = read(&agent_file("todos", &[("v1", &["/data"])], "v1", 10));
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    let term = r.driver.leadership().term();
    // Both replicas read the file before the mark.
    r.driver.served([&notes(), &other], Some(term));
    standby.served([&notes(), &other], None);
    r.driver.ensure_templates(&notes()).await.unwrap();
    r.driver.ensure_templates(&other).await.unwrap();
    let kept = open(&r, &other, "kept").await;
    // The leader reads the mark: nothing is left, and it says so.
    r.driver.served([&retiring(), &other], Some(term));
    assert!(pass(&r, &retiring()).await.retiring.unwrap().done);
    assert_eq!(said(&r, &written, "Retired").await.len(), 1);
    r.driver.leadership().give_back().await.unwrap();
    standby.leadership().renew().await.unwrap();
    assert!(standby.leadership().acting());

    r.fake.forget_calls();
    let c = caller("support/nightly-triage");
    let late = standby
        .open_session(&notes(), &session(&c, "late").ask())
        .await
        .unwrap_err();
    assert!(
        matches!(late, OpenError::Later(Error::FilesNotRead { .. })),
        "{late:?}"
    );
    let found = standby
        .open_session(&other, &session(&c, "kept").ask())
        .await
        .unwrap();
    assert_eq!((found.actor.name(), found.created), (kept.as_str(), false));
    assert!(
        standby
            .find_session(&other, &session(&c, "kept").ask())
            .await
            .unwrap()
            .is_some()
    );
    // A pass of the standby's own term reads the mark.
    standby.served([&retiring(), &other], Some(standby.leadership().term()));
    let late = standby
        .open_session(&notes(), &session(&c, "late").ask())
        .await
        .unwrap_err();
    assert!(matches!(late, OpenError::Retiring { .. }), "{late:?}");
    assert_eq!(r.fake.count("CreateActor"), 0);
    assert_eq!(r.fake.count("CreateActorTemplate"), 0);
    assert_eq!(
        r.fake
            .actors(TEAM)
            .iter()
            .map(|a| a.name().to_owned())
            .collect::<Vec<_>>(),
        [kept]
    );
    assert_eq!(r.fake.templates(TEAM), [template_of(&other, "v1")]);
}

/// A replica that takes the lease moves no session before a pass of its
/// own term has read the files: the move is refused as a passing
/// condition, and changes nothing; once such a pass has served the files,
/// it moves. Fails when a move goes by files read before the term.
#[tokio::test]
async fn a_replica_that_takes_the_lease_moves_nothing_before_a_pass_of_its_term() {
    let r = rig().await;
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    r.driver
        .served([&notes()], Some(r.driver.leadership().term()));
    r.driver.ensure_templates(&notes()).await.unwrap();
    let a = open(&r, &notes(), "a").await;
    standby.served([&marked()], None);
    r.driver.leadership().give_back().await.unwrap();
    standby.leadership().renew().await.unwrap();
    r.fake.forget_calls();
    let early = standby.move_everyone(&marked(), &a).await;
    assert!(
        matches!(early, Err(Error::FilesNotRead { .. })),
        "{early:?}"
    );
    assert_eq!(r.fake.count("UpdateActor"), 0);
    assert_eq!(template(&r, &a), template_of(&notes(), "v1"));
    standby.served([&marked()], Some(standby.leadership().term()));
    let moved = standby.move_everyone(&marked(), &a).await.unwrap();
    assert!(matches!(moved, Move::Moved { .. }), "{moved:?}");
    assert_eq!(template(&r, &a), template_of(&notes(), "v2"));
}

/// An open whose request took the agent's file before the retire mark, and
/// that reaches the agent's lock only after the pass that follows the
/// ConfigMap's delete, makes nothing: the pass that reads the mark finds
/// nothing left and says the agent retired, the next is served no file of
/// the agent, and the open is refused as a passing condition, with neither
/// a template nor a session made.
/// Fails when an agent that no served file names any more is served from
/// the request's file.
#[tokio::test]
async fn a_request_that_spans_the_pass_after_the_config_map_s_delete_makes_nothing() {
    let r = rig().await;
    let term = r.driver.leadership().term();
    r.driver.served([&notes()], Some(term));
    r.driver.ensure_templates(&notes()).await.unwrap();
    r.fake.forget_calls();
    // The request has its file, from before the mark, and is in its first
    // call while the passes run.
    r.fake.delay("GetActor", Duration::from_millis(300));
    let before = notes();
    let c = caller("support/nightly-triage");
    let late = session(&c, "late");
    let ask = late.ask();
    let opening = r.driver.open_session(&before, &ask);
    let passing = async {
        while r.fake.in_server("GetActor") == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        r.driver.served([&retiring()], Some(term));
        let actors = r.driver.actors().await.unwrap();
        let templates = r.driver.templates().await.unwrap();
        let done = r
            .driver
            .versions_pass(&retiring(), &actors, &templates)
            .await
            .unwrap();
        // The ConfigMap is gone: the next pass is served no file of it.
        r.driver.served([], Some(term));
        done
    };
    let (late, done) = tokio::join!(opening, passing);
    assert!(done.retiring.unwrap().done);
    let late = late.unwrap_err();
    assert!(
        matches!(late, OpenError::Later(Error::NotServed { .. })),
        "{late:?}"
    );
    assert_eq!(r.fake.count("CreateActor"), 0);
    assert_eq!(r.fake.count("CreateActorTemplate"), 0);
    assert!(r.fake.actors(TEAM).is_empty() && r.fake.templates(TEAM).is_empty());
}

/// An open that passed its checks in one term writes no template in the
/// next: its read of the template, before the create, outlasts a lapse of
/// the lease, a term of the other replica and a new term of its own, and
/// the open is refused as when the lease is lost. Fails when the template
/// write is held only to the lease, not to the term.
#[tokio::test]
async fn an_open_checked_in_one_term_writes_no_template_in_the_next() {
    let r = rig().await;
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    let file = notes();
    r.driver.served([&file], Some(r.driver.leadership().term()));
    r.fake.delay("GetActorTemplate", Duration::from_millis(300));
    let c = caller("support/nightly-triage");
    let late = session(&c, "late");
    let ask = late.ask();
    let opening = r.driver.open_session(&file, &ask);
    let lapse = async {
        while r.fake.in_server("GetActorTemplate") == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        r.driver.leadership().give_back().await.unwrap();
        standby.leadership().renew().await.unwrap();
        standby.leadership().give_back().await.unwrap();
        r.driver.leadership().renew().await.unwrap();
    };
    let (late, ()) = tokio::join!(opening, lapse);
    let late = late.unwrap_err();
    assert!(
        matches!(late, OpenError::Later(Error::NotLeader { .. })),
        "{late:?}"
    );
    assert_eq!(r.fake.count("CreateActorTemplate"), 0);
    assert!(r.fake.templates(TEAM).is_empty() && r.fake.actors(TEAM).is_empty());
}

/// A session that Agent Substrate keeps `DELETING` after a retiring
/// pass's end is ended once and counted once: the next pass leaves it to
/// go, and the agent is said retired with it counted once. Fails when the
/// next pass ends it again.
#[tokio::test]
async fn a_session_kept_deleting_is_ended_once_and_counted_once() {
    let mut r = rig().await;
    let written = add_events(&mut r.driver, Duration::from_millis(10));
    r.driver.ensure_templates(&notes()).await.unwrap();
    let a = open(&r, &notes(), "a").await;
    r.fake.delete_slowly(Duration::from_secs(60));
    let first = pass(&r, &retiring()).await.retiring.unwrap();
    assert_eq!(first.ended, std::slice::from_ref(&a));
    assert_eq!(state(&r, &a), ate::ActorState::Deleting);
    let second = pass(&r, &retiring()).await.retiring.unwrap();
    assert!(second.ended.is_empty(), "{second:?}");
    assert_eq!((second.left, second.done), (1, false));
    r.fake.advance(Duration::from_secs(61));
    assert!(r.fake.actor(TEAM, &a).is_none());
    assert!(pass(&r, &retiring()).await.retiring.unwrap().done);
    let retired = said(&r, &written, "Retired").await;
    assert_eq!(retired.len(), 1, "{retired:?}");
    assert!(
        retired[0].contains("1 session(s) and 2 template(s)"),
        "{retired:?}"
    );
}

/// A session that Agent Substrate keeps `DELETING` is said once this
/// replica's passes have seen it so for the bound: which sessions the
/// retire still waits for, in one `RetireWaits` Event, not again at the
/// next pass. Fails when such a session holds `Retired` back unsaid.
#[tokio::test]
async fn a_session_kept_deleting_past_the_bound_is_said() {
    let mut r = rig().await;
    let written = add_events(&mut r.driver, Duration::from_millis(10));
    r.driver.retire_wait_after = Duration::from_millis(50);
    r.driver.ensure_templates(&notes()).await.unwrap();
    let a = open(&r, &notes(), "a").await;
    r.fake.delete_slowly(Duration::from_secs(60));
    pass(&r, &retiring()).await;
    assert_eq!(state(&r, &a), ate::ActorState::Deleting);
    // Seen deleting from this pass on: not said yet.
    assert!(!pass(&r, &retiring()).await.retiring.unwrap().done);
    assert!(said(&r, &written, "RetireWaits").await.is_empty());
    tokio::time::sleep(Duration::from_millis(60)).await;
    pass(&r, &retiring()).await;
    pass(&r, &retiring()).await;
    let waits = said(&r, &written, "RetireWaits").await;
    assert_eq!(waits.len(), 1, "{waits:?}");
    assert!(
        waits[0].contains(&a) && waits[0].contains("1 of its session(s)"),
        "{waits:?}"
    );
    // Past the Events' window: a second record would be written now.
    tokio::time::sleep(Duration::from_millis(20)).await;
    r.driver.events().unwrap().flush();
    r.driver.events().unwrap().settled().await;
    let again: Vec<_> = written
        .patches()
        .into_iter()
        .filter(|(_, _, m)| m.contains("is not retired yet"))
        .collect();
    assert!(again.is_empty(), "said once: {again:?}");
    r.fake.advance(Duration::from_secs(61));
    assert!(pass(&r, &retiring()).await.retiring.unwrap().done);
}

/// What the driver keeps of a retiring agent is dropped when the term
/// changes: a replica whose lease lapsed and came back counts a session
/// kept deleting from its new term, not from the earlier one, and says the
/// agent retired again, once, in the new term. Fails when what was kept
/// outlives its term.
#[tokio::test]
async fn a_new_term_starts_what_is_kept_of_a_retire_afresh() {
    let mut r = rig().await;
    let written = add_events(&mut r.driver, Duration::from_millis(10));
    r.driver.retire_wait_after = Duration::from_millis(50);
    r.driver.ensure_templates(&notes()).await.unwrap();
    let a = open(&r, &notes(), "a").await;
    r.fake.delete_slowly(Duration::from_secs(60));
    pass(&r, &retiring()).await;
    // Seen deleting from this pass on, then past the bound in this term.
    pass(&r, &retiring()).await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    r.driver.leadership().give_back().await.unwrap();
    r.driver.leadership().renew().await.unwrap();
    // Seen deleting for the first time in the new term: not said.
    pass(&r, &retiring()).await;
    assert!(said(&r, &written, "RetireWaits").await.is_empty());
    assert_eq!(state(&r, &a), ate::ActorState::Deleting);
    r.fake.advance(Duration::from_secs(61));
    assert!(pass(&r, &retiring()).await.retiring.unwrap().done);
    // Retired in this term, and once more in the next.
    r.driver.leadership().give_back().await.unwrap();
    r.driver.leadership().renew().await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(pass(&r, &retiring()).await.retiring.unwrap().done);
    tokio::time::sleep(Duration::from_millis(20)).await;
    let events = r.driver.events().unwrap();
    events.flush();
    events.settled().await;
    let creates = said(&r, &written, "Retired").await.len();
    let patches = written
        .patches()
        .into_iter()
        .filter(|(_, _, m)| m.contains("is retired"))
        .count();
    assert_eq!(creates + patches, 2, "{:?}", written.patches());
}

/// `todos`, with one version, as the driver reads it.
fn todos() -> DriverFile {
    read(&agent_file("todos", &[("v1", &["/data"])], "v1", 10))
}

/// A rig whose driver made `todos`' template, and whose last pass served
/// no file of `todos`: its ConfigMap went. With the template's name.
async fn todos_gone(r: &Rig) -> String {
    let term = r.driver.leadership().term();
    r.driver.served([&todos()], Some(term));
    r.driver.ensure_templates(&todos()).await.unwrap();
    r.driver.served([], Some(term));
    template_of(&todos(), "v1")
}

/// The delete of a template of an agent no ConfigMap names keeps it when a
/// fresh list, under the agent's lock, finds an actor on it that the
/// pass's own list did not hold. Fails when the delete goes by the pass's
/// list alone.
#[tokio::test]
async fn a_left_template_an_actor_was_put_on_after_the_pass_s_list_stays() {
    let r = rig().await;
    let name = todos_gone(&r).await;
    r.control
        .create_actor(TEAM, "todos--late", &name)
        .await
        .unwrap();
    r.fake.forget_calls();
    let term = r.driver.leadership().term();
    let todos = v("todos");
    assert!(
        !r.driver
            .delete_left_template(&todos, &name, term)
            .await
            .unwrap()
    );
    assert_eq!(r.fake.count("DeleteActorTemplate"), 0);
    assert!(r.fake.templates(TEAM).contains(&name));
}

/// The delete keeps the template when the agent is served again by the
/// time it holds the agent's lock. Fails when the delete does not look at
/// the files served now.
#[tokio::test]
async fn a_left_template_whose_agent_is_served_again_stays() {
    let r = rig().await;
    let name = todos_gone(&r).await;
    let term = r.driver.leadership().term();
    r.driver.served([&todos()], Some(term));
    r.fake.forget_calls();
    assert!(
        !r.driver
            .delete_left_template(&v("todos"), &name, term)
            .await
            .unwrap()
    );
    assert_eq!(r.fake.count("DeleteActorTemplate"), 0);
    assert!(r.fake.templates(TEAM).contains(&name));
}

/// A change of term while the delete reads the template stops it, as a
/// lost lease does. Fails when the delete is held to the lease alone after
/// its reads.
#[tokio::test]
async fn a_left_template_s_delete_stops_at_a_change_of_term() {
    let r = rig().await;
    let name = todos_gone(&r).await;
    let term = r.driver.leadership().term();
    r.fake.delay("GetActorTemplate", Duration::from_millis(300));
    r.fake.forget_calls();
    let todos = v("todos");
    let deleting = r.driver.delete_left_template(&todos, &name, term);
    let lapse = async {
        while r.fake.in_server("GetActorTemplate") == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        r.driver.leadership().give_back().await.unwrap();
        r.driver.leadership().renew().await.unwrap();
    };
    let (deleted, ()) = tokio::join!(deleting, lapse);
    assert!(
        matches!(deleted, Err(Error::NotLeader { .. })),
        "{deleted:?}"
    );
    assert_eq!(r.fake.count("DeleteActorTemplate"), 0);
    assert!(r.fake.templates(TEAM).contains(&name));
}

/// An open with a file older than the one served now, whose version the
/// present file no longer names, makes neither a template nor a session:
/// the caller is told to try again, and the next request, with the present
/// file, opens on the present version. Fails when an open goes by the
/// request's file alone.
#[tokio::test]
async fn an_open_with_a_file_whose_version_is_gone_makes_nothing() {
    let r = rig().await;
    let before = notes();
    let now = notes_with(|f| {
        f.settings.new_sessions = v("v2");
        f.settings.versions.retain(|s| s.name != v("v1"));
        f.templates.retain(|t| t.version != v("v1"));
    });
    assert!(now.usable(&v("v1")).is_none());
    r.driver.served([&now], Some(r.driver.leadership().term()));
    r.fake.forget_calls();
    let c = caller("support/nightly-triage");
    let late = r
        .driver
        .open_session(&before, &session(&c, "late").ask())
        .await
        .unwrap_err();
    assert!(
        matches!(late, OpenError::Later(Error::FileChanged { .. })),
        "{late:?}"
    );
    assert_eq!(r.fake.count("CreateActorTemplate"), 0);
    assert_eq!(r.fake.count("CreateActor"), 0);
    let a = open(&r, &now, "late").await;
    assert_eq!(template(&r, &a), template_of(&now, "v2"));
}

/// An open whose version is still in the file served when it begins, and in
/// the file served when its template has been made sure of, makes a session;
/// one whose version the file served meanwhile no longer names makes none:
/// the template may be made, as the first check let it, and the caller is
/// told to try again. Fails when an open checks the file served only before
/// it makes the template.
#[tokio::test]
async fn an_open_whose_version_goes_while_its_template_is_made_makes_no_session() {
    let r = rig().await;
    let before = notes();
    let now = notes_with(|f| {
        f.settings.new_sessions = v("v2");
        f.settings.versions.retain(|s| s.name != v("v1"));
        f.templates.retain(|t| t.version != v("v1"));
    });
    let term = r.driver.leadership().term();
    r.driver.served([&before], Some(term));
    // The template's create takes a while, and the file served changes
    // under it.
    r.fake
        .delay("CreateActorTemplate", Duration::from_millis(400));
    r.fake.forget_calls();
    let c = caller("support/nightly-triage");
    let asking = session(&c, "meanwhile");
    let ask = asking.ask();
    let opening = r.driver.open_session(&before, &ask);
    let changing = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        r.driver.served([&now], Some(term));
    };
    let (late, ()) = tokio::join!(opening, changing);
    assert!(
        matches!(late, Err(OpenError::Later(Error::FileChanged { .. }))),
        "{:?}",
        late.map(|o| o.actor.name().to_owned())
    );
    assert_eq!(
        r.fake.count("CreateActorTemplate"),
        1,
        "made, as the first check let it"
    );
    assert_eq!(r.fake.count("CreateActor"), 0);
    let a = open(&r, &now, "meanwhile").await;
    assert_eq!(template(&r, &a), template_of(&now, "v2"));
}

/// A pass's call to make sure of an agent's templates, with a file read in
/// an earlier term, does nothing: it neither reads nor writes a template,
/// nor keeps that file over the one served in the present term. Fails when
/// the call checks the term only before each write: the older file, which
/// lacks the retire mark, would then be what opens are held to.
#[tokio::test]
async fn templates_made_sure_of_with_a_file_of_an_earlier_term_do_nothing() {
    let r = rig().await;
    let earlier = r.driver.leadership().term();
    r.driver.leadership().give_back().await.unwrap();
    r.driver.leadership().renew().await.unwrap();
    let term = r.driver.leadership().term();
    assert_ne!(term, earlier);
    r.driver.served([&retiring()], Some(term));
    r.fake.forget_calls();
    let done = r.driver.ensure_templates_in(&notes(), earlier).await;
    assert!(matches!(done, Err(Error::NotLeader { .. })), "{done:?}");
    assert!(r.fake.calls().is_empty(), "{:?}", r.fake.calls());
    let c = caller("support/nightly-triage");
    let late = r
        .driver
        .open_session(&notes(), &session(&c, "late").ask())
        .await
        .unwrap_err();
    assert!(matches!(late, OpenError::Retiring { .. }), "{late:?}");
    assert!(r.fake.templates(TEAM).is_empty() && r.fake.actors(TEAM).is_empty());
}

/// `n` sessions of `notes`, opened.
async fn sessions(r: &Rig, n: usize) {
    for i in 0..n {
        open(r, &notes(), &format!("s{i}")).await;
    }
}

/// A retire is taken up by a new leader from what Agent Substrate holds:
/// the first ends [`RETIRE_ENDS_A_PASS`] sessions and hands the lease
/// over; the second ends the rest, deletes the templates and says the
/// agent retired.
#[tokio::test]
async fn a_retire_goes_on_across_a_change_of_leader() {
    let r = rig().await;
    r.driver.ensure_templates(&notes()).await.unwrap();
    sessions(&r, RETIRE_ENDS_A_PASS + 2).await;
    let mut standby = driver_of(&r.control, &r.lease, "driver-b").await;
    let written = add_events(&mut standby, Duration::from_millis(10));
    let first = pass(&r, &retiring()).await.retiring.unwrap();
    assert_eq!((first.ended.len(), first.left), (RETIRE_ENDS_A_PASS, 2));
    r.driver.leadership().give_back().await.unwrap();
    standby.leadership().renew().await.unwrap();
    assert!(r.driver.versions_pass(&retiring(), &[], &[]).await.is_err());
    let second = standby
        .versions_pass(
            &retiring(),
            &r.driver.actors().await.unwrap(),
            &r.driver.templates().await.unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(second.retiring.unwrap().ended.len(), 2);
    let third = standby
        .versions_pass(
            &retiring(),
            &r.driver.actors().await.unwrap(),
            &r.driver.templates().await.unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(third.deleted.len(), 2);
    assert!(third.retiring.unwrap().done);
    assert!(r.fake.actors(TEAM).is_empty() && r.fake.templates(TEAM).is_empty());
    standby.events().unwrap().settled().await;
    let retired: Vec<_> = written
        .creates()
        .into_iter()
        .filter(|e| e.reason.as_deref() == Some("Retired"))
        .collect();
    assert_eq!(retired.len(), 1);
}

/// A session busy with a suspend when its agent retires is ended once the
/// suspend is over, never in its middle.
#[tokio::test]
async fn a_retire_ends_a_session_busy_with_a_suspend_after_the_suspend() {
    let r = rig().await;
    let a = open(&r, &notes(), "a").await;
    resume(&r, &a);
    r.fake.delay("SuspendActor", Duration::from_millis(300));
    r.fake.forget_calls();
    let file = notes();
    let suspending = r.driver.suspend(&file, &a, SuspendFor::Save);
    let retire = async {
        while r.fake.in_server("SuspendActor") == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let marked = retiring();
        let passing = pass(&r, &marked);
        tokio::pin!(passing);
        loop {
            tokio::select! {
                done = &mut passing => break done,
                () = tokio::time::sleep(Duration::from_millis(5)) => {
                    // Read before the suspend's state: a delete counted
                    // while the suspend is still under way cut it.
                    let deleted = r.fake.count("DeleteActor");
                    if r.fake.in_server("SuspendActor") == 1 {
                        assert_eq!(deleted, 0, "a delete during the suspend");
                    }
                }
            }
        }
    };
    let (suspended, retired) = tokio::join!(suspending, retire);
    assert!(matches!(suspended.unwrap(), Suspended::Done(_)));
    assert_eq!(retired.retiring.unwrap().ended, std::slice::from_ref(&a));
    assert!(r.fake.actor(TEAM, &a).is_none());
}

/// The retire mark taken back before the end stops the ending: the
/// sessions left stay, and the file's templates with them. Fails when a
/// pass goes on ending without the mark.
#[tokio::test]
async fn the_retire_mark_taken_back_stops_the_ending() {
    let r = rig().await;
    r.driver.ensure_templates(&notes()).await.unwrap();
    sessions(&r, RETIRE_ENDS_A_PASS + 2).await;
    pass(&r, &retiring()).await;
    assert_eq!(r.fake.actors(TEAM).len(), 2);
    r.fake.forget_calls();
    assert_eq!(pass(&r, &notes()).await, VersionsPass::default());
    assert_eq!(r.fake.count("DeleteActor"), 0);
    assert_eq!(r.fake.actors(TEAM).len(), 2);
    assert_eq!(r.fake.templates(TEAM).len(), 2);
}
