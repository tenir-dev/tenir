// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A version marked "move everyone", against the door's server: a session
//! moves in the act of its suspend, or at a sweep when it was suspended
//! already, and a request that comes meanwhile waits as during a suspend,
//! then resumes the session on the marked version with the files it kept.
//! In real time.

use std::sync::Mutex;

use tenir_substrate::control::ActorExt;
use tenir_substrate::control::ate::ActorState;

use super::*;
use crate::driver::SuspendFor;
use crate::driver::tests::template_of;

/// The agent's file, which a test changes as a new ConfigMap would.
struct Swap(Mutex<Arc<DriverFile>>);

impl Swap {
    fn of(file: DriverFile) -> Arc<Self> {
        Arc::new(Self(Mutex::new(Arc::new(file))))
    }

    fn set(&self, file: DriverFile) {
        *self.0.lock().unwrap() = Arc::new(file);
    }
}

impl Agents for Swap {
    fn agent(&self, agent: &Name) -> Option<Arc<DriverFile>> {
        let file = self.0.lock().unwrap().clone();
        (file.agent == *agent).then_some(file)
    }

    fn missing<'a>(
        &'a self,
        _agent: &'a Name,
        _asked: Instant,
    ) -> Pin<Box<dyn Future<Output = Missing> + Send + 'a>> {
        Box::pin(std::future::ready(Missing::Gone))
    }
}

/// A rig on `notes` as [`quick`] gives it, whose replica may suspend, and
/// the file it serves.
async fn swapping() -> (Rig, Arc<Swap>) {
    let agents = Swap::of(quick(|_| {}));
    let r = rig_of(agents.clone(), |_| {}).await;
    r.door.set_slack(Duration::ZERO);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    (r, agents)
}

/// `notes`, quick, giving new sessions `v2` and marking it "move everyone".
fn marked() -> DriverFile {
    quick(|f| {
        let v2 = Name::new("v2").unwrap();
        f.settings.new_sessions = v2.clone();
        f.settings.move_everyone = Some(v2);
    })
}

fn template(r: &Rig, actor: &str) -> String {
    r.fake.actor("growth", actor).unwrap().template().to_owned()
}

/// A session of `notes` on `v1` that runs, with a note in its kept
/// directory, and whose request has ended: its actor.
async fn noted(r: &Rig, session: &str) -> String {
    let (actor, id) = let_in(r, Claims::Pod(LISTED_POD), session).await;
    r.fake
        .write_file("growth", &actor, "/data/note", b"kept on v1");
    r.door.logged(&line(&id, 200));
    assert_eq!(template(r, &actor), template_of(&notes(), "v1"));
    actor
}

/// The router resumes `actor` for a request: it runs on the marked
/// version, with the note it kept.
fn resumed_on_v2(r: &Rig, actor: &str) {
    assert_eq!(r.fake.request("growth", actor).status, 200);
    assert_eq!(state(r, actor), ActorState::Running);
    assert_eq!(template(r, actor), template_of(&marked(), "v2"));
    assert_eq!(
        r.fake
            .files("growth", actor)
            .get("/data/note")
            .map(Vec::as_slice),
        Some(&b"kept on v1"[..])
    );
}

/// The idle suspend of a session that runs when its agent's file marks
/// `v2` "move everyone" moves it in the same act: a request that comes
/// while the move is under way waits for it, and is let in once the
/// session is suspended on `v2`, which the router resumes with what it
/// kept. Fails when the suspend does not move: the request finds the
/// session on `v1`.
#[tokio::test]
async fn a_request_waits_for_the_move_its_session_s_suspend_makes_and_resumes_on_the_marked_version()
 {
    let (r, agents) = swapping().await;
    let actor = noted(&r, "s1").await;
    agents.set(marked());
    tokio::time::sleep(Duration::from_millis(1100)).await;
    r.fake.delay("UpdateActor", Duration::from_millis(800));
    let door = r.door.clone();
    let sweeping = tokio::spawn(async move { door.sweep().await });
    under_way(&r, "UpdateActor").await;
    let answer = r
        .ask(serving("x", Claims::Pod(LISTED_POD), Some("s1")))
        .await;
    assert_eq!(target(&answer), Some(format!("growth/{actor}")));
    // Let in once the move had answered: suspended, on v2.
    assert_eq!(r.fake.in_server("UpdateActor"), 0);
    assert_eq!(state(&r, &actor), ActorState::Suspended);
    assert_eq!(template(&r, &actor), template_of(&marked(), "v2"));
    let swept = sweeping.await.unwrap();
    assert_eq!(swept.suspended, [(actor.clone(), SuspendFor::Idle)]);
    assert!(swept.moved.is_empty(), "moved in the suspend's act");
    assert_eq!(r.fake.count("UpdateActor"), 1);
    resumed_on_v2(&r, &actor);
}

/// A session suspended before the mark came is moved by a sweep, marked
/// as a suspend is: a request that comes while the move is under way waits
/// for it, then resumes the session on `v2` with the note it kept. Fails
/// when the sweep does not move suspended sessions, or when the move is not
/// marked: the request is let in before the move ends.
#[tokio::test]
async fn a_session_suspended_before_the_mark_is_moved_at_a_sweep_and_a_request_meanwhile_waits() {
    let (r, agents) = swapping().await;
    let actor = noted(&r, "s1").await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        r.door.sweep().await.suspended,
        [(actor.clone(), SuspendFor::Idle)]
    );
    assert_eq!(template(&r, &actor), template_of(&notes(), "v1"));
    pass(&r).await;
    agents.set(marked());
    r.fake.delay("UpdateActor", Duration::from_millis(800));
    let door = r.door.clone();
    let sweeping = tokio::spawn(async move { door.sweep().await });
    under_way(&r, "UpdateActor").await;
    let answer = r
        .ask(serving("x", Claims::Pod(LISTED_POD), Some("s1")))
        .await;
    assert_eq!(target(&answer), Some(format!("growth/{actor}")));
    assert_eq!(r.fake.in_server("UpdateActor"), 0);
    assert_eq!(template(&r, &actor), template_of(&marked(), "v2"));
    let swept = sweeping.await.unwrap();
    assert_eq!(swept.moved, std::slice::from_ref(&actor));
    resumed_on_v2(&r, &actor);
    // Where it is already: the next sweeps ask nothing more.
    pass(&r).await;
    r.door.sweep().await;
    assert_eq!(r.fake.count("UpdateActor"), 1);
}

/// A move that fails leaves the session suspended on its version, and a
/// later sweep, after the wait a failed suspend waits, moves it. Fails
/// when a failed move is not tried again.
#[tokio::test]
async fn a_move_that_fails_leaves_the_session_on_its_version_and_a_later_sweep_moves_it() {
    let (r, agents) = swapping().await;
    let actor = noted(&r, "s1").await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    r.door.sweep().await;
    pass(&r).await;
    agents.set(marked());
    r.fake.fail("UpdateActor", Code::Unavailable, "busy", 3);
    assert!(r.door.sweep().await.moved.is_empty());
    assert_eq!(state(&r, &actor), ActorState::Suspended);
    assert_eq!(template(&r, &actor), template_of(&notes(), "v1"));
    // Not asked again at once.
    r.fake.forget_calls();
    assert!(r.door.sweep().await.moved.is_empty());
    assert_eq!(r.fake.count("UpdateActor"), 0);
    tokio::time::sleep(SUSPEND_BACKOFF_FIRST + Duration::from_millis(100)).await;
    assert_eq!(r.door.sweep().await.moved, std::slice::from_ref(&actor));
    resumed_on_v2(&r, &actor);
}

/// A session that runs is not cut for a move: with a request in flight no
/// sweep suspends or moves it; it moves at its next suspend.
#[tokio::test]
async fn a_running_session_is_not_cut_for_a_move_and_moves_at_its_next_suspend() {
    let (r, agents) = swapping().await;
    let (actor, id) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    agents.set(marked());
    pass(&r).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.door.sweep().await, Swept::default());
    assert_eq!(r.fake.count("UpdateActor"), 0);
    assert_eq!(state(&r, &actor), ActorState::Running);
    r.door.logged(&line(&id, 200));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        r.door.sweep().await.suspended,
        [(actor.clone(), SuspendFor::Idle)]
    );
    assert_eq!(template(&r, &actor), template_of(&marked(), "v2"));
}

/// A candidate session is never moved: its version is the one its route
/// names. Fails when the candidate route's sessions are moved.
#[tokio::test]
async fn a_candidate_session_is_never_moved() {
    let (r, agents) = swapping().await;
    let q = candidate("c1");
    let id = request_id(&q);
    let answer = r.ask(q).await;
    let actor = target(&answer)
        .unwrap()
        .strip_prefix("growth/")
        .unwrap()
        .to_owned();
    assert_eq!(r.fake.request("growth", &actor).status, 200);
    r.door.logged(&line(&id, 200));
    assert_eq!(template(&r, &actor), template_of(&notes(), "v2"));
    // v1 marked "move everyone": the candidate session on v2 stays.
    agents.set(quick(|f| {
        f.settings.move_everyone = Some(Name::new("v1").unwrap());
    }));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        r.door.sweep().await.suspended,
        [(actor.clone(), SuspendFor::Idle)]
    );
    pass(&r).await;
    assert!(r.door.sweep().await.moved.is_empty());
    assert_eq!(r.fake.count("UpdateActor"), 0);
    assert_eq!(template(&r, &actor), template_of(&notes(), "v2"));
}

/// At most [`MOVES_AT_ONCE`] suspended sessions move in one sweep; the
/// next sweep moves the rest. Fails without the bound.
#[tokio::test]
async fn a_sweep_moves_a_bounded_number_of_sessions() {
    let (r, agents) = swapping().await;
    let n = MOVES_AT_ONCE + 2;
    let mut ids = Vec::new();
    for i in 0..n {
        let (_, id) = let_in(&r, Claims::Pod(LISTED_POD), &format!("s{i}")).await;
        ids.push(id);
    }
    for id in &ids {
        r.door.logged(&line(id, 200));
    }
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(r.door.sweep().await.suspended.len(), n);
    pass(&r).await;
    agents.set(marked());
    assert_eq!(r.door.sweep().await.moved.len(), MOVES_AT_ONCE);
    assert_eq!(r.door.sweep().await.moved.len(), 2);
    assert_eq!(r.fake.count("UpdateActor"), n);
}

/// After a revert that also moved its session, the server's list holds the
/// template the session is on now: the next sweep reads nothing and moves
/// nothing. Fails when the list keeps the old template: that sweep reads
/// the session again for a move it no longer needs.
#[tokio::test]
async fn after_a_revert_that_moved_its_session_the_next_sweep_reads_nothing() {
    let (r, agents) = swapping().await;
    let (actor, id) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    r.door.logged(&line(&id, 200));
    r.driver
        .suspend(&quick(|_| {}), &actor, SuspendFor::Save)
        .await
        .unwrap();
    assert_eq!(r.fake.request("growth", &actor).status, 200);
    pass(&r).await;
    agents.set(marked());
    r.fake.set_state("growth", &actor, ActorState::Crashed);
    pass(&r).await;
    r.door.sweep().await;
    assert_eq!(state(&r, &actor), ActorState::Suspended);
    assert_eq!(template(&r, &actor), template_of(&marked(), "v2"));
    r.fake.forget_calls();
    assert!(r.door.sweep().await.moved.is_empty());
    assert_eq!(r.fake.count("GetActor"), 0, "{:?}", r.fake.calls());
    assert_eq!(r.fake.count("UpdateActor"), 0);
}
