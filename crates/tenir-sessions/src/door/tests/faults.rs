// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What goes wrong in a session's life (design section 7): a crash, which
//! is reverted to the last durable save; a dead process, which the door's
//! access log shows as `503 … connection termination` from a session Agent
//! Substrate still reads running; and the three rules of register S40 (d),
//! each with a test that a revert does not happen. In real time, with the
//! driver's quiet time after a suspend cut short.

use super::*;
use crate::driver::{SuspendFor, Suspended};

/// The quiet time of these tests' drivers.
const QUIET: Duration = Duration::from_millis(600);

/// A rig whose driver's quiet time is [`QUIET`], and whose replica has led
/// for longer than that and than the answer limit, 1 s.
async fn settled(file: DriverFile) -> Rig {
    let r = rig_quiet(file, Some(QUIET)).await;
    r.door.set_slack(Duration::ZERO);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    r
}

/// `notes`, quick, with no idle suspend of its own.
fn kept() -> DriverFile {
    quick(|f| f.settings.suspend_after = every("1h"))
}

/// A session `name` that runs, saved once by the driver synchronously, and
/// resumed again by a request still in flight: its actor, the request's id
/// and when the save began. The save ended the quiet time before this
/// returns, so no suspend explains a 503 from now on.
async fn saved(r: &Rig, file: &DriverFile, name: &str) -> (String, String, std::time::SystemTime) {
    let (actor, id) = let_in(r, Claims::Pod(LISTED_POD), name).await;
    r.door.logged(&line(&id, 200));
    let done = r
        .driver
        .suspend(file, &actor, SuspendFor::Save)
        .await
        .unwrap();
    assert!(matches!(done, Suspended::Done(_)), "{done:?}");
    let save = r.driver.last_save(&actor).unwrap();
    tokio::time::sleep(QUIET + Duration::from_millis(50)).await;
    let (again, id) = let_in(r, Claims::Pod(LISTED_POD), name).await;
    assert_eq!(again, actor);
    (actor, id, save)
}

/// The access-log line of `request_id` answered with Agent Substrate's
/// router's `503 … connection termination`, which the door sent
/// `ended_ago` before now.
fn terminated_line(request_id: &str, ended_ago: Duration) -> StreamAccessLogsMessage {
    let mut message = timed_line(request_id, ended_ago);
    let response = message.http_logs.as_mut().unwrap().log_entry[0]
        .response
        .as_mut()
        .unwrap();
    response.response_code = Some(503);
    response.response_body_bytes = CONNECTION_TERMINATION.len() as u64;
    message
}

/// What `Tenir-Session-Restored` an allowed answer carries.
fn restored_of(response: &CheckResponse) -> Option<String> {
    match &response.http_response {
        Some(HttpResponse::OkResponse(ok)) => {
            assert!(ok.response_headers_to_add.len() <= 1, "{ok:?}");
            ok.response_headers_to_add.first().map(|h| {
                let h = h.header.as_ref().unwrap();
                assert_eq!(h.key, RESTORED_HEADER);
                h.value.clone()
            })
        }
        other => panic!("not allowed: {other:?}"),
    }
}

/// Waits until `done` holds, for `most` at most.
async fn until(most: Duration, done: impl Fn() -> bool) -> bool {
    let end = tokio::time::Instant::now() + most;
    while tokio::time::Instant::now() < end {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    done()
}

/// Design section 7 and 6.4 step 4: a session Agent Substrate reads
/// crashed is reverted to its last durable save; the request that finds it
/// waits for the revert and is let in; its answers carry
/// `Tenir-Session-Restored` with the time of that save, until the session
/// is saved again.
#[tokio::test]
async fn a_crashed_session_is_reverted_to_its_last_save_and_its_answers_say_so_until_it_is_saved_again()
 {
    let file = quick(|_| {});
    let r = settled(file.clone()).await;
    let (one, id, save) = saved(&r, &file, "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.kill_sandbox("growth", &one);
    pass(&r).await;
    let q = serving("x", Claims::Pod(LISTED_POD), Some("one"));
    let id = request_id(&q);
    let answer = r.ask(q).await;
    assert_eq!(target(&answer).as_deref(), Some(&*format!("growth/{one}")));
    assert_eq!(restored_of(&answer), Some(restored_value(save)));
    assert_eq!(r.fake.count("RevertActor"), 1);
    assert_eq!(r.fake.request("growth", &one).status, 200);
    r.door.logged(&line(&id, 200));
    // Its next answer says the same.
    let q = serving("x", Claims::Pod(LISTED_POD), Some("one"));
    let id = request_id(&q);
    assert_eq!(restored_of(&r.ask(q).await), Some(restored_value(save)));
    r.door.logged(&line(&id, 200));
    // Idle for `suspendAfter`, it is saved again: the header goes.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        r.door.sweep().await.suspended,
        [(one.clone(), SuspendFor::Idle)]
    );
    let answer = r
        .ask(serving("x", Claims::Pod(LISTED_POD), Some("one")))
        .await;
    assert_eq!(restored_of(&answer), None);
}

/// Design section 7 (C4): the door's log shows
/// `503 … connection termination` from a session Agent Substrate still
/// reads running, and no suspend explains it: the process is dead, and
/// the session is reverted to its last save; its next answer says so.
#[tokio::test]
async fn a_dead_process_the_door_saw_is_reverted_and_the_next_answer_says_restored() {
    let file = kept();
    let r = settled(file.clone()).await;
    let (one, id, save) = saved(&r, &file, "one").await;
    r.fake.kill_process("growth", &one);
    assert_eq!(state(&r, &one), ActorState::Running);
    r.door.logged(&terminated_line(&id, Duration::ZERO));
    assert!(
        until(Duration::from_secs(2), || r.fake.count("RevertActor") == 1).await,
        "reverted"
    );
    assert_eq!(state(&r, &one), ActorState::Suspended);
    let answer = r
        .ask(serving("x", Claims::Pod(LISTED_POD), Some("one")))
        .await;
    assert_eq!(restored_of(&answer), Some(restored_value(save)));
}

/// Register S40 (d), the first rule, at the door: **the time compared is
/// the door's.** The line's own times say when the door sent the 503, and
/// the guard compares that time with the session's suspends, not the time
/// the line arrives. Order held: the driver's save of the session ends;
/// the door sends a 503 half the quiet time later; its line arrives once
/// the quiet time since the save's end has passed (a guard by arrival
/// would revert); no revert, and no read of the session. A 503 sent after
/// the quiet time is a dead process.
#[tokio::test]
async fn a_503_line_is_judged_by_when_the_door_sent_it_not_when_it_came() {
    let file = kept();
    let r = settled(file.clone()).await;
    let (one, id, _) = saved(&r, &file, "one").await;
    r.door.logged(&line(&id, 200));
    let (_, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    // A second save, whose end the test times.
    let done = r
        .driver
        .suspend(&file, &one, SuspendFor::Save)
        .await
        .unwrap();
    assert!(matches!(done, Suspended::Done(_)));
    let ended = tokio::time::Instant::now();
    r.fake.request("growth", &one);
    r.fake.kill_process("growth", &one);
    tokio::time::sleep_until(ended + QUIET + Duration::from_millis(50)).await;
    assert!(
        !r.driver.suspending(&one),
        "by arrival, no suspend explains it"
    );
    let sent = ended + QUIET / 2;
    r.fake.forget_calls();
    r.door
        .logged(&terminated_line(&id, tokio::time::Instant::now() - sent));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(r.fake.count("GetActor"), 0, "{:?}", r.fake.calls());
    // A 503 sent now, for the next request: the process is still dead.
    let q = serving("x", Claims::Pod(LISTED_POD), Some("one"));
    let id = request_id(&q);
    assert!(target(&r.ask(q).await).is_some());
    assert_eq!(r.fake.request("growth", &one).status, 503);
    r.door.logged(&terminated_line(&id, Duration::ZERO));
    assert!(until(Duration::from_secs(2), || r.fake.count("RevertActor") == 1).await);
}

/// Register S40 (d), the second rule, at the door: **never while a suspend
/// of that session is under way.** Order held: a save of the session is
/// under way (it takes 400 ms); the door's line of a 503 from it arrives
/// during the save; the save ends; no revert is asked, then or later.
#[tokio::test]
async fn a_503_line_during_a_suspend_of_its_session_reverts_nothing() {
    let file = kept();
    let r = settled(file.clone()).await;
    let (one, id, _) = saved(&r, &file, "one").await;
    r.fake.delay("SuspendActor", Duration::from_millis(400));
    let saving = {
        let driver = r.driver.clone();
        let file = file.clone();
        let one = one.clone();
        tokio::spawn(async move { driver.suspend(&file, &one, SuspendFor::Save).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(r.driver.suspending(&one));
    r.door.logged(&terminated_line(&id, Duration::ZERO));
    assert!(matches!(saving.await.unwrap().unwrap(), Suspended::Done(_)));
    tokio::time::sleep(QUIET + Duration::from_millis(100)).await;
    assert_eq!(r.fake.count("RevertActor"), 0);
}

/// Register S40 (d), the second rule after a change of leader: **the new
/// leader does not revert on a 503 that an old leader's suspend can
/// explain.** It cannot know the old leader's suspends, so it takes no 503
/// the door sent within its first quiet time as a dead process, however
/// late the line comes. Order held: this replica starts to act; the door
/// sends a 503 from a session whose process is dead; its line arrives
/// after the quiet time; no revert.
#[tokio::test]
async fn a_new_leader_reverts_nothing_on_a_503_sent_in_its_first_quiet_time() {
    let file = kept();
    let r = rig_quiet(file.clone(), Some(QUIET)).await;
    r.door.set_slack(Duration::ZERO);
    let term = r.driver.leadership().term_since().unwrap();
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.control
        .suspend_actor(
            "growth",
            &one,
            tenir_substrate::control::Durability::Synchronous,
        )
        .await
        .unwrap();
    r.fake.request("growth", &one);
    r.fake.kill_process("growth", &one);
    // Sent near the end of the term's quiet time, so that its line, which
    // comes just after that time, is younger than the quiet time itself:
    // only the new leader's rule explains it.
    tokio::time::sleep_until(term + QUIET - Duration::from_millis(150)).await;
    let sent = tokio::time::Instant::now();
    assert!(sent < term + QUIET);
    tokio::time::sleep_until(term + QUIET + Duration::from_millis(50)).await;
    r.door
        .logged(&terminated_line(&id, tokio::time::Instant::now() - sent));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(state(&r, &one), ActorState::Running);
}

/// Register S40 (d), the third rule, at the door: **a termination that came
/// back suspending is never reverted, nor asked again.** Order held: the
/// door's line of a 503 arrives; the driver reads the session
/// `SUSPENDING` and reverts nothing; Agent Substrate then reads it running
/// again; sweeps go on; nothing asks a revert for that 503 again.
#[tokio::test]
async fn a_503_whose_session_reads_suspending_is_not_reverted_nor_asked_again() {
    let file = kept();
    let r = settled(file.clone()).await;
    let (one, id, _) = saved(&r, &file, "one").await;
    r.fake.set_state("growth", &one, ActorState::Suspending);
    r.fake.forget_calls();
    r.door.logged(&terminated_line(&id, Duration::ZERO));
    assert!(until(Duration::from_secs(2), || r.fake.count("GetActor") == 1).await);
    r.fake.set_state("growth", &one, ActorState::Running);
    for _ in 0..5 {
        r.door.sweep().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(r.fake.count("GetActor"), 1, "{:?}", r.fake.calls());
}

/// The draining workers as the stand-in Substrate reads them: what the
/// driver learns from the worker pods in a cluster, where a pod marked for
/// deletion is a `DRAINING` worker (C6b).
struct StandInWorkers(tenir_substrate::fake::Fake);

impl crate::workers::Workers for StandInWorkers {
    fn draining(
        &self,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<Vec<crate::workers::Draining>, String>>
                + Send
                + '_,
        >,
    > {
        let draining = ["w1", "w2"]
            .iter()
            .filter_map(|w| self.0.worker(w))
            .filter(|w| {
                w.status.as_ref().map(|s| s.state)
                    == Some(tenir_substrate::control::ate::WorkerState::Draining as i32)
            })
            .map(|w| crate::workers::Draining {
                pod: w.worker_pod.clone(),
                marked: None,
            })
            .collect();
        Box::pin(std::future::ready(Ok(draining)))
    }
}

/// A settled rig with two workers, whose server learns the draining ones.
async fn two_workers(file: DriverFile) -> Rig {
    let mut r = settled(file).await;
    r.fake
        .add_worker("w2", tenir_substrate::control::ate::WorkerState::Active);
    r.door = r
        .door
        .clone()
        .with_workers(Arc::new(StandInWorkers(r.fake.clone())));
    r
}

/// Where `actor` runs.
fn worker_of(r: &Rig, actor: &str) -> Option<String> {
    r.fake
        .actor("growth", actor)
        .and_then(|a| a.status)
        .and_then(|s| s.worker_assignment)
        .map(|w| w.worker_pod)
}

/// Design section 7: a session on a worker Agent Substrate drains is
/// suspended synchronously at its first moment without a request in
/// flight; a request that comes meanwhile waits for that suspend; the next
/// request resumes it on another worker, with the files it kept.
#[tokio::test]
async fn a_session_on_a_draining_worker_is_suspended_once_its_request_ends_and_resumes_elsewhere() {
    let r = two_workers(kept()).await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    assert_eq!(worker_of(&r, &one).as_deref(), Some("w1"));
    r.fake
        .write_file("growth", &one, "/data/note", b"before the drain");
    r.fake.drain_worker("w1");
    r.fake.forget_calls();
    r.door.sweep().await;
    assert_eq!(r.fake.count("SuspendActor"), 0, "a request is in flight");
    assert_eq!(state(&r, &one), ActorState::Running);
    r.door.logged(&line(&id, 200));
    r.door.sweep().await;
    assert!(
        until(Duration::from_secs(2), || state(&r, &one)
            == ActorState::Suspended)
        .await,
        "suspended once its request ended"
    );
    assert_eq!(
        r.fake.suspend_modes(),
        [tenir_substrate::control::ate::DurabilityMode::Synchronous]
    );
    let (again, _) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    assert_eq!(again, one);
    assert_eq!(worker_of(&r, &one).as_deref(), Some("w2"));
    assert_eq!(
        r.fake
            .files("growth", &one)
            .get("/data/note")
            .map(Vec::as_slice),
        Some(&b"before the drain"[..])
    );
}

/// Design section 7: a session whose request outlasts the wait after its
/// worker was marked is suspended anyway, and the request is cut. Here the
/// wait is 300 ms instead of 2 minutes.
#[tokio::test]
async fn a_session_on_a_draining_worker_is_suspended_when_the_wait_is_over_with_a_request_in_flight()
 {
    let r = two_workers(kept()).await;
    r.door.set_drain_wait(Duration::from_millis(300));
    let (one, _id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.fake.drain_worker("w1");
    r.door.sweep().await;
    assert_eq!(state(&r, &one), ActorState::Running);
    tokio::time::sleep(Duration::from_millis(350)).await;
    r.door.sweep().await;
    assert!(
        until(Duration::from_secs(2), || state(&r, &one)
            == ActorState::Suspended)
        .await,
        "suspended with its request in flight"
    );
}
