// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What goes wrong in a session's life: a crash, which
//! is reverted to its last durable save; a process that answers nothing to
//! two requests in a row, which is reverted too, and any other 503 the
//! door's access log shows, which nothing acts on; a draining worker, whose
//! sessions are suspended. In real time.

use super::*;
use crate::driver::{RevertFor, SuspendFor, Suspended};

/// A rig whose replica has led for longer than the answer limit, 1 s.
async fn settled(file: DriverFile) -> Rig {
    let r = rig_with(file).await;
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
/// and when the save began. The request was let in after the save ended,
/// so the save explains no 503 of it.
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
    tokio::time::sleep(Duration::from_millis(10)).await;
    let (again, id) = let_in(r, Claims::Pod(LISTED_POD), name).await;
    assert_eq!(again, actor);
    (actor, id, save)
}

/// The access-log line of `request_id` answered with Agent Substrate's
/// router's own `503 … connection termination`, which the door passed on
/// (`via_upstream`, no flag, no service-time header) `ended_ago` before now.
fn terminated_line(request_id: &str, ended_ago: Duration) -> StreamAccessLogsMessage {
    let mut message = timed_line(request_id, ended_ago);
    let response = message.http_logs.as_mut().unwrap().log_entry[0]
        .response
        .as_mut()
        .unwrap();
    response.response_code = Some(503);
    response.response_body_bytes = CONNECTION_TERMINATION.len() as u64;
    response.response_code_details = "via_upstream".into();
    message
}

/// The same line with the router's `x-envoy-upstream-service-time`, as the
/// door's metadata carries it: an answer the agent's own process sent, here
/// with the router's very words.
fn own_line(request_id: &str) -> StreamAccessLogsMessage {
    let mut message = terminated_line(request_id, Duration::ZERO);
    message.http_logs.as_mut().unwrap().log_entry[0]
        .common_properties
        .get_or_insert_default()
        .metadata = Some(Metadata {
        filter_metadata: [(
            ANSWER_METADATA.to_owned(),
            Struct {
                fields: [(
                    ANSWER_SERVICE_TIME.to_owned(),
                    Value {
                        kind: Some(ValueKind::StringValue("4".into())),
                    },
                )]
                .into(),
            },
        )]
        .into(),
    });
    message
}

/// The line of `request_id` of a 200 the agent's own process sent: the
/// router's service-time header in the door's metadata.
fn own_answer_line(request_id: &str) -> StreamAccessLogsMessage {
    let mut message = own_line(request_id);
    message.http_logs.as_mut().unwrap().log_entry[0]
        .response
        .as_mut()
        .unwrap()
        .response_code = Some(200);
    message
}

/// The line of `request_id` of the 503 the door's own Envoy wrote when its
/// connection to the router dropped, with the router's very body and no
/// service-time header: with the flag `UC` (`flagged`), or with Envoy's
/// details of its own reset in place of `via_upstream`.
fn door_own_line(request_id: &str, flagged: bool) -> StreamAccessLogsMessage {
    let mut message = terminated_line(request_id, Duration::ZERO);
    let entry = &mut message.http_logs.as_mut().unwrap().log_entry[0];
    if flagged {
        entry
            .common_properties
            .get_or_insert_default()
            .response_flags = Some(ResponseFlags {
            upstream_connection_termination: true,
            ..Default::default()
        });
    } else {
        entry.response.as_mut().unwrap().response_code_details =
            "upstream_reset_before_response_started{connection_termination}".into();
    }
    message
}

/// The line of `request_id` of a 503 Agent Substrate's router wrote itself
/// with other words than its words for a process gone, `bytes` long, such
/// as its refusal of a session it reads crashed: passed on (`via_upstream`),
/// no flag, no service-time header.
fn router_refusal_line(request_id: &str, bytes: u64) -> StreamAccessLogsMessage {
    let mut message = terminated_line(request_id, Duration::ZERO);
    message.http_logs.as_mut().unwrap().log_entry[0]
        .response
        .as_mut()
        .unwrap()
        .response_body_bytes = bytes;
    message
}

/// One request of session `name`, let in, answered as the stand-in router
/// answers it, and its line sent to the door's log: the router's own 503
/// for a process that is gone ([`terminated_line`]), else a line of the
/// status. Returns the actor and the status.
async fn routed(r: &Rig, name: &str) -> (String, u16) {
    let q = serving("x", Claims::Pod(LISTED_POD), Some(name));
    let id = request_id(&q);
    let answer = r.ask(q).await;
    let actor = target(&answer)
        .unwrap_or_else(|| panic!("{name}: {answer:?}"))
        .strip_prefix("growth/")
        .unwrap()
        .to_owned();
    let got = r.fake.request("growth", &actor);
    if got.status == 503 && got.message == CONNECTION_TERMINATION {
        r.door.logged(&terminated_line(&id, Duration::ZERO));
    } else {
        r.door.logged(&line(&id, u32::from(got.status)));
    }
    (actor, got.status)
}

/// Past [`DEAD_APART`] since the last line, and for the next request to be
/// the second in a row.
async fn apart() {
    tokio::time::sleep(super::super::dead::DEAD_APART + Duration::from_millis(100)).await;
}

/// Past [`DEAD_LINES_LATE`]: a revert asked would be under way or done.
async fn past_the_wait() {
    tokio::time::sleep(DEAD_LINES_LATE + Duration::from_millis(500)).await;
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

/// A session Agent Substrate reads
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

/// A revert whose
/// answer was lost on its way back still tells the caller: the request that
/// found the crash is let in, and its answer carries
/// `Tenir-Session-Restored`. Fails when the driver takes the session it
/// reads suspended after the lost answer as one it did not revert.
#[tokio::test]
async fn a_revert_whose_answer_was_lost_still_says_the_session_was_restored() {
    let file = quick(|_| {});
    let r = settled(file.clone()).await;
    let (one, id, save) = saved(&r, &file, "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.kill_sandbox("growth", &one);
    r.fake.lose_answers("RevertActor", 1);
    pass(&r).await;
    let answer = r
        .ask(serving("x", Claims::Pod(LISTED_POD), Some("one")))
        .await;
    assert_eq!(target(&answer).as_deref(), Some(&*format!("growth/{one}")));
    assert_eq!(restored_of(&answer), Some(restored_value(save)));
}

/// The driver's usual order of work after a revert whose answer was lost,
/// with no request waiting: the sweep finds the session crashed and
/// reverts it, the answer is lost and what `then` arms follows it, a list
/// then reads the session `listed`, and a later sweep asks again. The
/// revert is counted once and said: the next answer carries
/// `Tenir-Session-Restored`. With `in_flight`, a request let in before the
/// crash was known is still in flight through it all.
async fn a_lost_revert_answer_is_found_by_the_sweep(
    then: impl FnOnce(&Rig),
    in_flight: bool,
    listed: ActorState,
) {
    let file = quick(|_| {});
    let r = settled(file.clone()).await;
    let (one, id, save) = saved(&r, &file, "one").await;
    if !in_flight {
        r.door.logged(&line(&id, 200));
    }
    r.fake.kill_sandbox("growth", &one);
    r.fake.lose_answers("RevertActor", 1);
    then(&r);
    pass(&r).await;
    r.door.sweep().await;
    assert_eq!(r.fake.count("RevertActor"), 1);
    assert!(r.driver.revert_unanswered(&one));
    assert_eq!(r.driver.reverts_counted(&one), 0);
    // The next pass's list reads the revert's end.
    pass(&r).await;
    assert_eq!(state(&r, &one), listed);
    assert!(lock(&r.door.inner.flight).life.crashed.contains_key(&one));
    // Once the failed revert's wait is over, the sweep asks again, reads
    // that end, and counts and says it, with no second revert.
    tokio::time::sleep(SUSPEND_BACKOFF_FIRST + Duration::from_millis(100)).await;
    r.door.sweep().await;
    assert_eq!(r.fake.count("RevertActor"), 1);
    assert!(!r.driver.revert_unanswered(&one));
    assert_eq!(r.driver.reverts_counted(&one), 1);
    let answer = r
        .ask(serving("x", Claims::Pod(LISTED_POD), Some("one")))
        .await;
    assert_eq!(target(&answer).as_deref(), Some(&*format!("growth/{one}")));
    assert_eq!(restored_of(&answer), Some(restored_value(save)));
}

/// The revert's answer is lost and the read after it says `REVERTING`, as
/// on a control plane slow enough to time out; the next list reads the
/// session suspended. Fails when that list drops the session from the
/// crashed ones, so that nothing asks the revert again.
#[tokio::test]
async fn a_lost_revert_answer_then_a_reverting_read_is_counted_and_said_after_a_list() {
    a_lost_revert_answer_is_found_by_the_sweep(
        |r| {
            r.fake
                .after_lost_revert(tenir_substrate::fake::AfterLostRevert::ReadsReverting {
                    reads: 1,
                });
        },
        false,
        ActorState::Suspended,
    )
    .await;
}

/// The revert's answer is lost and the read after it times out too; the
/// next list reads the session suspended.
#[tokio::test]
async fn a_lost_revert_answer_then_a_failed_read_is_counted_and_said_after_a_list() {
    a_lost_revert_answer_is_found_by_the_sweep(
        |r| {
            r.fake
                .fail_after("GetActor", 1, tonic::Code::DeadlineExceeded, "timed out", 1);
        },
        false,
        ActorState::Suspended,
    )
    .await;
}

/// The revert's answer is lost, and the router resumes the session for a
/// request let in before the crash was known: the read after it, and the
/// next list, say `RUNNING`.
#[tokio::test]
async fn a_lost_revert_answer_then_a_resume_is_counted_and_said_after_a_list() {
    a_lost_revert_answer_is_found_by_the_sweep(
        |r| {
            r.fake
                .after_lost_revert(tenir_substrate::fake::AfterLostRevert::Resumed);
        },
        true,
        ActorState::Running,
    )
    .await;
}

/// A process that answers nothing to two requests in a row, a second
/// apart, while Agent Substrate reads its session running, is reverted to
/// its last durable save: the second request has had the router's 503, the
/// next is let in once the revert is over, finds the session at its save,
/// and its answers carry `Tenir-Session-Restored`. Nothing is asked before
/// the wait for late lines has passed.
#[tokio::test]
async fn a_process_that_answers_nothing_to_two_requests_in_a_row_is_reverted() {
    let file = kept();
    let r = settled(file.clone()).await;
    let (one, id, save) = saved(&r, &file, "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.kill_process("growth", &one);
    assert_eq!(routed(&r, "one").await.1, 503);
    apart().await;
    assert_eq!(routed(&r, "one").await.1, 503);
    assert_eq!(r.fake.count("RevertActor"), 0, "not before the wait");
    assert!(
        until(DEAD_LINES_LATE + Duration::from_secs(2), || r
            .fake
            .count("RevertActor")
            == 1)
        .await,
        "no revert"
    );
    assert!(
        until(Duration::from_secs(1), || state(&r, &one)
            == ActorState::Suspended)
        .await
    );
    let q = serving("x", Claims::Pod(LISTED_POD), Some("one"));
    assert_eq!(restored_of(&r.ask(q).await), Some(restored_value(save)));
    assert_eq!(
        r.fake.request("growth", &one).status,
        200,
        "back at its save"
    );
}

/// An agent's own 503, with the router's very words but the router's
/// service-time header, twice in a row: no revert, no read of Agent
/// Substrate. Fails when the header is not looked at.
#[tokio::test]
async fn an_agent_s_own_503_twice_in_a_row_reverts_nothing() {
    let file = kept();
    let r = settled(file.clone()).await;
    let (one, id, _) = saved(&r, &file, "one").await;
    r.door.logged(&own_line(&id));
    apart().await;
    let (_, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.fake.forget_calls();
    r.door.logged(&own_line(&id));
    past_the_wait().await;
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(r.fake.count("GetActor"), 0, "{:?}", r.fake.calls());
    assert_eq!(state(&r, &one), ActorState::Running);
}

/// One request that got the router's 503 is no proof: nothing is reverted,
/// and the session keeps its place, its next request let in. Two lines of
/// one request are one. Fails when one line makes the proof.
#[tokio::test]
async fn one_request_s_503_reverts_nothing_and_its_line_twice_is_one() {
    let file = kept();
    let r = settled(file.clone()).await;
    let (one, id, _) = saved(&r, &file, "one").await;
    r.fake.kill_process("growth", &one);
    r.door.logged(&terminated_line(&id, Duration::ZERO));
    apart().await;
    r.door.logged(&terminated_line(&id, Duration::ZERO));
    past_the_wait().await;
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(state(&r, &one), ActorState::Running);
    let q = serving("x", Claims::Pod(LISTED_POD), Some("one"));
    assert_eq!(
        target(&r.ask(q).await).as_deref(),
        Some(&*format!("growth/{one}"))
    );
}

/// A request in flight when the driver's own suspend ran got the router's
/// 503 from the cut: its line counts for nothing, and with a second
/// request's 503 after it, nothing is reverted. Fails when the guard does
/// not know the driver's suspends.
#[tokio::test]
async fn a_503_of_a_request_the_driver_s_suspend_cut_counts_for_nothing() {
    let file = kept();
    let r = settled(file.clone()).await;
    let (one, id, _) = saved(&r, &file, "one").await;
    let done = r
        .driver
        .suspend(&file, &one, SuspendFor::Save)
        .await
        .unwrap();
    assert!(matches!(done, Suspended::Done(_)), "{done:?}");
    r.door.logged(&terminated_line(&id, Duration::ZERO));
    apart().await;
    // The next request resumes it; its process is gone after that.
    let q = serving("x", Claims::Pod(LISTED_POD), Some("one"));
    let id = request_id(&q);
    assert!(target(&r.ask(q).await).is_some());
    assert_eq!(r.fake.request("growth", &one).status, 200);
    r.fake.kill_process("growth", &one);
    r.door.logged(&terminated_line(&id, Duration::ZERO));
    past_the_wait().await;
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(state(&r, &one), ActorState::Running);
}

/// A request let in before its caller ended the session, and a new session
/// opened under the same name: the first request's 503 counts for nothing
/// against the new session, whose process then fails one request. Fails
/// when the guard does not know the driver's ends and opens.
#[tokio::test]
async fn a_503_of_a_request_let_in_before_an_end_and_a_new_open_counts_for_nothing() {
    let file = kept();
    let r = settled(file.clone()).await;
    let (old, id, _) = saved(&r, &file, "one").await;
    let ended = r.ask(end_of(Claims::Pod(LISTED_POD), "one")).await;
    assert_eq!(refusal(&ended).0, 204);
    let (new, _, _) = saved(&r, &file, "one").await;
    assert_eq!(new, old, "the same name, the same actor");
    r.door.logged(&terminated_line(&id, Duration::ZERO));
    apart().await;
    r.fake.kill_process("growth", &new);
    assert_eq!(routed(&r, "one").await.1, 503);
    past_the_wait().await;
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(state(&r, &new), ActorState::Running);
}

/// A replica that has just taken the lease counts no 503 of a request it
/// let in before it had led for the agent's answer limit (3 s here) and the
/// time a log line takes: with a second request's 503 after that time,
/// nothing is reverted. Fails without the settle time.
#[tokio::test]
async fn a_503_of_a_request_let_in_in_a_new_leader_s_settle_time_counts_for_nothing() {
    let file = quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.answer_within = every("3s");
    });
    let r = rig_with(file.clone()).await;
    r.door.set_slack(Duration::ZERO);
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    let term = r.driver.leadership().term_since().unwrap();
    assert!(
        term.elapsed() < Duration::from_secs(2),
        "the rig took {:?}",
        term.elapsed()
    );
    r.door.logged(&line(&id, 200));
    // A save, so that a revert would have something to go back to.
    let done = r
        .driver
        .suspend(&file, &one, SuspendFor::Save)
        .await
        .unwrap();
    assert!(matches!(done, Suspended::Done(_)), "{done:?}");
    let q = serving("x", Claims::Pod(LISTED_POD), Some("one"));
    let id = request_id(&q);
    assert!(target(&r.ask(q).await).is_some());
    assert_eq!(r.fake.request("growth", &one).status, 200);
    r.fake.kill_process("growth", &one);
    r.door.logged(&terminated_line(&id, Duration::ZERO));
    tokio::time::sleep_until(term + Duration::from_millis(3100)).await;
    assert_eq!(routed(&r, "one").await.1, 503);
    past_the_wait().await;
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(state(&r, &one), ActorState::Running);
}

/// A session whose process answers nothing to two requests in a row and
/// that Agent Substrate holds no durable save of is left as it is: not
/// reverted, not marked crashed, not refused, and it keeps its place; its
/// next request is let in and reads the router's 503, and its caller can
/// end it. The same holds past the bound on reverts (the driver's tests).
/// Fails when such a session is given up as a crashed one is.
#[tokio::test]
async fn a_dead_process_with_no_save_is_left_running_in_its_place() {
    let file = kept();
    let r = settled(file.clone()).await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.kill_process("growth", &one);
    assert_eq!(routed(&r, "one").await.1, 503);
    apart().await;
    assert_eq!(routed(&r, "one").await.1, 503);
    past_the_wait().await;
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(state(&r, &one), ActorState::Running);
    assert_eq!(r.door.running(), std::slice::from_ref(&one), "its place");
    assert_eq!(
        routed(&r, "one").await.1,
        503,
        "let in, and the router's 503"
    );
    let ended = r.ask(end_of(Claims::Pod(LISTED_POD), "one")).await;
    assert_eq!(refusal(&ended).0, 204);
}

/// The door's own Envoy answers the router's very 503 when its connection
/// to the router drops, as when the router restarts: a volley of such
/// lines, two requests in a row for each of four saved sessions, flagged
/// `UC` for two of them and with Envoy's details of its own reset for the
/// other two, reverts none and reads nothing of Agent Substrate. Fails
/// when either mark is not looked at.
#[tokio::test]
async fn a_volley_of_the_door_s_own_503s_reverts_no_session() {
    let file = kept();
    let r = settled(file.clone()).await;
    let mut sessions = Vec::new();
    for n in 0..4 {
        let (actor, id, _) = saved(&r, &file, &format!("s{n}")).await;
        sessions.push((actor, id, n < 2));
    }
    r.fake.forget_calls();
    for (_, id, flagged) in &sessions {
        r.door.logged(&door_own_line(id, *flagged));
    }
    apart().await;
    for (n, (_, _, flagged)) in sessions.iter().enumerate() {
        let (_, id) = let_in(&r, Claims::Pod(LISTED_POD), &format!("s{n}")).await;
        r.door.logged(&door_own_line(&id, *flagged));
    }
    past_the_wait().await;
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(r.fake.count("GetActor"), 0, "{:?}", r.fake.calls());
    for (actor, _, _) in &sessions {
        assert_eq!(state(&r, actor), ActorState::Running);
    }
}

/// The other door pod's line of an answer the session's own process sent
/// after the first counted 503 comes after the second one's, within the
/// wait for late lines: the driver reads it once the wait is over, and
/// asks no revert. Fails without that second look.
#[tokio::test]
async fn an_answer_of_the_process_whose_line_comes_late_stops_the_revert() {
    // An answer limit of 5 s: the request whose answer comes late is still
    // counted in flight when its line comes.
    let file = quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.answer_within = every("5s");
    });
    let r = settled_rig_for(file.clone(), 5).await;
    let (one, first, _) = saved(&r, &file, "one").await;
    // A request in flight beside the first, answered by the process later.
    let (_, late) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&terminated_line(&first, Duration::ZERO));
    apart().await;
    let (_, second) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&terminated_line(&second, Duration::ZERO));
    tokio::time::sleep(Duration::from_secs(1)).await;
    r.door.logged(&own_answer_line(&late));
    past_the_wait().await;
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(state(&r, &one), ActorState::Running);
}

/// A session past `saveEvery` whose router's 503 was just counted is not
/// saved: neither when that line ends its last request in flight nor at a
/// sweep. Once its own process answers again it is saved. Fails when a
/// counted 503 does not hold the save.
#[tokio::test]
async fn a_session_with_a_counted_503_is_not_saved_until_its_process_answers() {
    let r = settled_rig_for(
        quick(|f| {
            f.settings.suspend_after = every("1h");
            f.settings.save_every = Some(every("1s"));
        }),
        1,
    )
    .await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    r.door.logged(&terminated_line(&id, Duration::ZERO));
    assert_eq!(r.door.sweep().await, Swept::default());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(r.fake.count("SuspendActor"), 0, "saved with a 503 held");
    assert_eq!(state(&r, &one), ActorState::Running);
    let (_, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&own_answer_line(&id));
    assert!(
        until(Duration::from_secs(2), || state(&r, &one)
            == ActorState::Suspended)
        .await,
        "not saved once its process answered"
    );
    assert_eq!(r.fake.suspend_modes(), [DurabilityMode::Synchronous]);
}

/// A session idle past `suspendAfter` whose router's 503 was counted gets
/// no idle suspend; once its own process answers again, and has been idle
/// that long since, it does. Fails when a counted 503 does not hold the
/// idle suspend.
#[tokio::test]
async fn a_session_with_a_counted_503_gets_no_idle_suspend_until_its_process_answers() {
    let r = settled(quick(|_| {})).await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&terminated_line(&id, Duration::ZERO));
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(r.door.sweep().await, Swept::default());
    assert_eq!(state(&r, &one), ActorState::Running);
    let (_, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&own_answer_line(&id));
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(
        r.door.sweep().await.suspended,
        [(one.clone(), SuspendFor::Idle)]
    );
}

/// A session's sandbox dies; the door lets the next request in from
/// memory, and the router refuses it itself, with Agent Substrate's words
/// for a session it reads crashed. That line makes the driver read the
/// session at once, with no pass and no sweep: read `CRASHED`, it is
/// reverted for the crash, and the next request gets it as of its last
/// save, with `Tenir-Session-Restored`. Fails when the line reads nothing.
#[tokio::test]
async fn the_router_s_own_refusal_of_a_crashed_session_reverts_it_at_once() {
    let file = kept();
    let r = settled(file.clone()).await;
    let (one, id, save) = saved(&r, &file, "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.kill_sandbox("growth", &one);
    let q = serving("x", Claims::Pod(LISTED_POD), Some("one"));
    let id = request_id(&q);
    assert!(target(&r.ask(q).await).is_some(), "let in from memory");
    let refused = r.fake.request("growth", &one);
    assert_eq!(refused.status, 503);
    r.door
        .logged(&router_refusal_line(&id, refused.message.len() as u64));
    assert!(
        until(Duration::from_secs(2), || r.fake.count("RevertActor") == 1).await,
        "no revert after the router's refusal"
    );
    let q = serving("x", Claims::Pod(LISTED_POD), Some("one"));
    assert_eq!(restored_of(&r.ask(q).await), Some(restored_value(save)));
    assert_eq!(r.fake.request("growth", &one).status, 200);
}

/// The router's own refusal of a session Agent Substrate reads running
/// makes one read of it and changes nothing.
#[tokio::test]
async fn the_router_s_own_refusal_of_a_running_session_changes_nothing() {
    let file = kept();
    let r = settled(file.clone()).await;
    let (one, id, _) = saved(&r, &file, "one").await;
    r.fake.forget_calls();
    r.door.logged(&router_refusal_line(&id, 120));
    assert!(until(Duration::from_secs(1), || r.fake.count("GetActor") == 1).await);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(r.fake.count("SuspendActor"), 0);
    assert_eq!(state(&r, &one), ActorState::Running);
}

/// An agent's own 503 in other words than the router's, even Agent
/// Substrate's words for a crashed session, reads nothing: its answer
/// carries the router's service-time header. Fails when an agent can make
/// the driver read its session.
#[tokio::test]
async fn an_agent_s_own_503_in_other_words_reads_nothing() {
    let file = kept();
    let r = settled(file.clone()).await;
    let (one, id, _) = saved(&r, &file, "one").await;
    r.fake.forget_calls();
    let mut agents = own_line(&id);
    agents.http_logs.as_mut().unwrap().log_entry[0]
        .response
        .as_mut()
        .unwrap()
        .response_body_bytes = 188;
    r.door.logged(&agents);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.fake.count("GetActor"), 0, "{:?}", r.fake.calls());
    assert_eq!(state(&r, &one), ActorState::Running);
}

/// The router's refusals of one session make one read of it within
/// [`LOOK_AGAIN_EVERY`], and a refusal after that time makes another.
/// Fails without the rule for one session.
#[tokio::test]
async fn the_router_s_refusals_read_one_session_once_every_five_seconds() {
    let r = settled_rig_for(
        quick(|f| {
            f.settings.suspend_after = every("1h");
            f.settings.answer_within = every("10s");
        }),
        1,
    )
    .await;
    let mut ids = Vec::new();
    for _ in 0..4 {
        let (_, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
        ids.push(id);
    }
    r.fake.forget_calls();
    for id in &ids[..3] {
        r.door.logged(&router_refusal_line(id, 120));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.fake.count("GetActor"), 1, "{:?}", r.fake.calls());
    tokio::time::sleep(LOOK_AGAIN_EVERY).await;
    r.door.logged(&router_refusal_line(&ids[3], 120));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.fake.count("GetActor"), 2, "a read again past the 5 s");
}

/// A read that fails gives its slot back: after [`LOOKS_AT_ONCE`] reads
/// that Agent Substrate refuses, the router's refusal of another session
/// is still read. Fails when a failed read keeps its slot.
#[tokio::test]
async fn a_read_that_fails_gives_its_slot_back() {
    let file = kept();
    let r = settled(file.clone()).await;
    let mut ids = Vec::new();
    for n in 0..=LOOKS_AT_ONCE {
        let (_, id) = let_in(&r, Claims::Pod(LISTED_POD), &format!("s{n}")).await;
        ids.push(id);
    }
    r.fake.forget_calls();
    r.fake.fail(
        "GetActor",
        Code::Internal,
        "the read fails",
        u32::try_from(LOOKS_AT_ONCE).unwrap(),
    );
    for id in &ids[..LOOKS_AT_ONCE] {
        r.door.logged(&router_refusal_line(id, 120));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.fake.count("GetActor"), LOOKS_AT_ONCE);
    r.door
        .logged(&router_refusal_line(&ids[LOOKS_AT_ONCE], 120));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        r.fake.count("GetActor"),
        LOOKS_AT_ONCE + 1,
        "its slot was given back"
    );
}

/// A read of a crashed session that began before one of the driver's own
/// acts on the session ended (here a revert whose call failed, which
/// leaves the session crashed) is not acted on: the session is not marked
/// crashed from it and no revert starts from it. Fails when the read is
/// acted on whatever ended since it began.
#[tokio::test]
async fn a_read_that_began_before_the_driver_s_own_act_ended_is_not_acted_on() {
    let file = kept();
    let r = settled(file.clone()).await;
    let (one, id, _) = saved(&r, &file, "one").await;
    r.fake.kill_sandbox("growth", &one);
    r.fake.delay("GetActor", Duration::from_millis(600));
    r.door.logged(&router_refusal_line(&id, 120));
    under_way(&r, "GetActor").await;
    r.fake.delay("GetActor", Duration::ZERO);
    r.fake
        .fail("RevertActor", Code::Internal, "the revert fails", 1);
    let reverted = r.driver.revert(&file, &one, RevertFor::Crash).await;
    assert!(reverted.is_err(), "{reverted:?}");
    assert_eq!(r.fake.count("RevertActor"), 1);
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(
        r.fake.count("RevertActor"),
        1,
        "a revert from the stale read"
    );
    assert!(!lock(&r.door.inner.flight).life.crashed.contains_key(&one));
}

/// A volley of the router's own refusals reads each session once within
/// [`LOOK_AGAIN_EVERY`], and at most [`LOOKS_AT_ONCE`] sessions at once;
/// the rest are left to the pass.
#[tokio::test]
async fn a_volley_of_the_router_s_refusals_reads_each_session_once_and_few_at_once() {
    let file = kept();
    let r = settled(file.clone()).await;
    let mut ids = Vec::new();
    for n in 0..LOOKS_AT_ONCE + 2 {
        let q = serving("x", Claims::Pod(LISTED_POD), Some(&format!("s{n}")));
        let first = request_id(&q);
        assert!(target(&r.ask(q).await).is_some());
        let (_, second) = let_in(&r, Claims::Pod(LISTED_POD), &format!("s{n}")).await;
        ids.push((first, second));
    }
    r.fake.forget_calls();
    r.fake.delay("GetActor", Duration::from_millis(400));
    for (first, second) in &ids {
        r.door.logged(&router_refusal_line(first, 120));
        r.door.logged(&router_refusal_line(second, 120));
    }
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(
        r.fake.count("GetActor"),
        LOOKS_AT_ONCE,
        "{:?}",
        r.fake.calls()
    );
    assert_eq!(r.fake.most_at_once("GetActor"), LOOKS_AT_ONCE);
}

/// Another 503, its body not the router's words, from a session Agent
/// Substrate reads crashed, is acted on by nothing and costs no read: the
/// sweep's list finds the crash.
#[tokio::test]
async fn another_503_is_acted_on_by_nothing() {
    let file = kept();
    let r = settled(file.clone()).await;
    let (two, id) = let_in(&r, Claims::Pod(LISTED_POD), "two").await;
    r.fake.kill_sandbox("growth", &two);
    r.fake.forget_calls();
    let mut other = line(&id, 503);
    other.http_logs.as_mut().unwrap().log_entry[0]
        .response
        .as_mut()
        .unwrap()
        .response_body_bytes = 40;
    r.door.logged(&other);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.fake.count("RevertActor"), 0);
    assert_eq!(r.fake.count("GetActor"), 0, "{:?}", r.fake.calls());
}

/// A session that
/// crashes again after a revert by a replica that has not led alone for the
/// crash window is not left crashed for the term. Its caller reads a fixed
/// sentence with a `Retry-After` until the window has passed, and the sweep
/// then reverts it, so its answers carry `Tenir-Session-Restored`. (A
/// window of 6 s here, wide enough for a slow runner's first steps.) Fails when such a session is given up.
#[tokio::test]
async fn a_session_a_new_leader_will_not_revert_yet_is_reverted_once_it_may() {
    let file = quick(|_| {});
    let window = Duration::from_secs(6);
    let r = rig_tuned(file.clone(), |d| {
        d.set_crash_window(window);
    })
    .await;
    r.door.set_slack(Duration::ZERO);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let (one, id, save) = saved(&r, &file, "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.kill_sandbox("growth", &one);
    pass(&r).await;
    let q = serving("x", Claims::Pod(LISTED_POD), Some("one"));
    let id = request_id(&q);
    assert_eq!(restored_of(&r.ask(q).await), Some(restored_value(save)));
    // The router resumes it for the request.
    assert_eq!(r.fake.request("growth", &one).status, 200);
    r.door.logged(&line(&id, 200));
    assert_eq!(r.fake.count("RevertActor"), 1);
    // It crashes again within the window, in the replica's first.
    let since = r.driver.leadership().alone_since().unwrap();
    assert!(
        since.elapsed() + Duration::from_secs(2) < window,
        "the test's steps took {:?} of the window",
        since.elapsed()
    );
    r.fake.kill_sandbox("growth", &one);
    pass(&r).await;
    let q = serving("x", Claims::Pod(LISTED_POD), Some("one"));
    let id = request_id(&q);
    let (status, body, retry_after) = refusal(&r.ask(q).await);
    assert_eq!(status, 503);
    assert_eq!(
        body,
        format!("{}\n", Sentence::RestoredLater.sentence("growth", &id))
    );
    let retry_after: u64 = retry_after.unwrap().parse().unwrap();
    assert!(
        (1..=window.as_secs() + 1).contains(&retry_after),
        "{retry_after}"
    );
    assert_eq!(r.fake.count("RevertActor"), 1);
    // The sweep does not revert it before its time.
    r.door.sweep().await;
    assert_eq!(r.fake.count("RevertActor"), 1);
    // Once the replica has led alone for the window, the sweep reverts it.
    tokio::time::sleep_until(since + window + Duration::from_millis(20)).await;
    r.door.sweep().await;
    assert_eq!(r.fake.count("RevertActor"), 2);
    assert_eq!(state(&r, &one), ActorState::Suspended);
    let answer = r
        .ask(serving("x", Claims::Pod(LISTED_POD), Some("one")))
        .await;
    assert_eq!(restored_of(&answer), Some(restored_value(save)));
}

/// The draining workers as the stand-in Substrate reads them: what the
/// driver learns from the worker pods in a cluster, where a pod marked for
/// deletion is a `DRAINING` worker.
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

/// A session on a worker Agent Substrate drains is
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

/// The worker of a session reserved to make room starts to drain while
/// the new session's actor is opened: the drain suspends the session at
/// once, as any other on that worker, one suspend in one slot, and the new
/// session takes the place it frees with no other suspend. The worker runs
/// the reserved session and [`DRAIN_AT_ONCE`] less one others, so the
/// drain's slots are full with the reserved session in one of them: a
/// second suspend of it, for the room, would run beside the drain's and go
/// past the slots. Fails when the reservation reads as a suspend under
/// way, which the drain skips, or when the session is suspended twice.
#[tokio::test]
async fn a_drain_suspends_a_reserved_session_during_the_open_in_one_slot() {
    let r = two_workers(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = u32::try_from(DRAIN_AT_ONCE).unwrap();
    }))
    .await;
    let mut sessions = Vec::new();
    for n in 0..DRAIN_AT_ONCE {
        let (actor, id) = let_in(&r, Claims::Pod(LISTED_POD), &format!("s{n}")).await;
        r.door.logged(&line(&id, 200));
        assert_eq!(worker_of(&r, &actor).as_deref(), Some("w1"));
        sessions.push(actor);
    }
    // The quietest: its answer ended first.
    let one = sessions[0].clone();
    r.fake.delay("CreateActor", Duration::from_secs(2));
    let door = r.door.clone();
    let for_new = tokio::spawn(async move {
        door.decide(&serving("x", Claims::Pod(LISTED_POD), Some("new")))
            .await
    });
    assert!(
        until(Duration::from_secs(1), || r.fake.in_server("CreateActor")
            == 1)
        .await
    );
    r.fake.delay("SuspendActor", Duration::from_millis(300));
    r.fake.drain_worker("w1");
    r.door.sweep().await;
    assert!(
        until(Duration::from_secs(1), || state(&r, &one)
            == ActorState::Suspended)
        .await,
        "the drain did not suspend the reserved session during the open"
    );
    assert_eq!(r.fake.in_server("CreateActor"), 1, "the open still runs");
    let all = || {
        sessions
            .iter()
            .all(|s| state(&r, s) == ActorState::Suspended)
    };
    assert!(
        until(Duration::from_secs(2), all).await,
        "every session suspended"
    );
    let for_new = for_new.await.unwrap();
    assert!(matches!(for_new, Decision::Allowed { .. }), "{for_new:?}");
    assert_eq!(
        r.fake.count("SuspendActor"),
        DRAIN_AT_ONCE,
        "one suspend each"
    );
    assert_eq!(r.fake.most_at_once("SuspendActor"), DRAIN_AT_ONCE);
}

/// A session whose request outlasts the wait after its
/// worker was marked is suspended anyway, and the request is cut. Here the
/// wait is a second instead of 2 minutes: long enough that a slow runner
/// still reads the session running right after the mark.
#[tokio::test]
async fn a_session_on_a_draining_worker_is_suspended_when_the_wait_is_over_with_a_request_in_flight()
 {
    let r = two_workers(kept()).await;
    r.door.set_drain_wait(Duration::from_secs(1));
    let (one, _id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.fake.drain_worker("w1");
    r.door.sweep().await;
    assert_eq!(state(&r, &one), ActorState::Running);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    r.door.sweep().await;
    assert!(
        until(Duration::from_secs(2), || state(&r, &one)
            == ActorState::Suspended)
        .await,
        "suspended with its request in flight"
    );
}

/// A list of the draining
/// worker's sessions read before a drain's suspend ended, and answered
/// after it, reads the session running: the drain does not take it back,
/// so it is not suspended a second time. Fails when the drain puts back a
/// session this server suspended after the list was read (a second
/// suspend reads it again).
#[tokio::test]
async fn a_list_read_before_a_drain_s_suspend_ended_does_not_put_the_session_back() {
    let r = two_workers(kept()).await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.delay("SuspendActor", Duration::from_millis(300));
    r.fake.drain_worker("w1");
    r.door.sweep().await;
    assert!(
        until(Duration::from_secs(1), || r.fake.in_server("SuspendActor")
            == 1)
        .await
    );
    r.fake.forget_calls();
    // This sweep's list is read now, while the suspend is under way, and
    // answered after it ended.
    r.fake
        .delay_answer("ListActors", Duration::from_millis(600));
    r.door.sweep().await;
    assert_eq!(state(&r, &one), ActorState::Suspended);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.fake.count("GetActor"), 0, "{:?}", r.fake.calls());
    assert_eq!(r.fake.count("SuspendActor"), 0);
    let flight = lock(&r.door.inner.flight);
    assert!(!flight.life.draining.contains_key(&one));
    assert!(!flight.life.running.contains_key(&one));
}

/// A draining session whose
/// moment has passed is suspended whatever its backoff after a failed
/// suspend says, since the worker does not wait. Order held: the worker is
/// marked; the session's drain suspend fails, which backs it off 2 s; its
/// moment, a second after the mark (long enough that a slow runner reads
/// it running before), passes; the next sweep suspends it. Fails when the
/// backoff holds it past its moment.
#[tokio::test]
async fn a_draining_session_past_its_moment_is_suspended_whatever_its_backoff_says() {
    let r = two_workers(kept()).await;
    r.door.set_drain_wait(Duration::from_secs(1));
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.fail(
        "SuspendActor",
        tonic::Code::Unavailable,
        "the worker is unavailable",
        1,
    );
    r.fake.drain_worker("w1");
    r.door.sweep().await;
    assert!(until(Duration::from_secs(1), || r.fake.count("SuspendActor") == 1).await);
    assert_eq!(state(&r, &one), ActorState::Running);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    r.door.sweep().await;
    assert!(
        until(Duration::from_secs(1), || state(&r, &one)
            == ActorState::Suspended)
        .await,
        "suspended once its moment passed, within the backoff of {:?}",
        SUSPEND_BACKOFF_FIRST
    );
}

/// The drain suspends of one
/// worker run [`DRAIN_AT_ONCE`] at a time, and the others follow as places
/// free; every session is suspended. Fails when every session's suspend
/// starts at once.
#[tokio::test]
async fn a_draining_worker_s_sessions_are_suspended_at_most_four_at_once() {
    let r = two_workers(kept()).await;
    let mut sessions = Vec::new();
    for n in 0..DRAIN_AT_ONCE + 2 {
        let (actor, id) = let_in(&r, Claims::Pod(LISTED_POD), &format!("s{n}")).await;
        r.door.logged(&line(&id, 200));
        assert_eq!(worker_of(&r, &actor).as_deref(), Some("w1"));
        sessions.push(actor);
    }
    r.fake.delay("SuspendActor", Duration::from_millis(400));
    r.fake.drain_worker("w1");
    r.door.sweep().await;
    // Once the first ones run, a second sweep starts no more. What shows the
    // cap is the most that ever ran at once, read at the end, not a count
    // taken at a moment a slow runner may reach late.
    assert!(
        until(Duration::from_secs(2), || r.fake.in_server("SuspendActor")
            == DRAIN_AT_ONCE)
        .await
    );
    r.door.sweep().await;
    let all = || {
        sessions
            .iter()
            .all(|s| state(&r, s) == ActorState::Suspended)
    };
    for _ in 0..20 {
        if all() {
            break;
        }
        r.door.sweep().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(all(), "every session suspended");
    assert_eq!(r.fake.count("SuspendActor"), DRAIN_AT_ONCE + 2);
    assert_eq!(r.fake.most_at_once("SuspendActor"), DRAIN_AT_ONCE);
}

/// A slot a drain
/// suspend frees is taken by the worker's next ready session from the task
/// that ended, with no sweep: one sweep starts the first four, and the two
/// others follow as they end. Fails when a freed slot waits for the next
/// sweep.
#[tokio::test]
async fn a_drain_slot_that_frees_is_taken_at_once_with_no_sweep() {
    let r = two_workers(kept()).await;
    let mut sessions = Vec::new();
    for n in 0..DRAIN_AT_ONCE + 2 {
        let (actor, id) = let_in(&r, Claims::Pod(LISTED_POD), &format!("s{n}")).await;
        r.door.logged(&line(&id, 200));
        sessions.push(actor);
    }
    r.fake.delay("SuspendActor", Duration::from_millis(300));
    r.fake.drain_worker("w1");
    r.door.sweep().await;
    let all = || {
        sessions
            .iter()
            .all(|s| state(&r, s) == ActorState::Suspended)
    };
    assert!(
        until(Duration::from_secs(5), all).await,
        "every session suspended after one sweep"
    );
    assert_eq!(r.fake.count("SuspendActor"), DRAIN_AT_ONCE + 2);
    assert_eq!(r.fake.most_at_once("SuspendActor"), DRAIN_AT_ONCE);
}

/// A draining session
/// busy until its deadline is suspended at the deadline, by a timer the
/// sweep that saw the mark started, not at a later sweep. Fails when the
/// suspend waits for a sweep.
#[tokio::test]
async fn a_draining_session_s_suspend_starts_at_its_deadline_with_no_sweep() {
    let r = two_workers(kept()).await;
    r.door.set_drain_wait(Duration::from_millis(400));
    let (one, _id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.fake.request("growth", &one);
    r.fake.drain_worker("w1");
    r.door.sweep().await;
    assert_eq!(r.fake.count("SuspendActor"), 0, "a request is in flight");
    assert!(
        until(Duration::from_secs(3), || state(&r, &one)
            == ActorState::Suspended)
        .await,
        "suspended at its deadline with no sweep"
    );
}

/// Past its deadline,
/// a drain suspend that keeps failing is asked again at most once every
/// [`DRAIN_RETRY`], however often the sweep runs. Fails when it is asked at
/// every sweep.
#[tokio::test]
async fn a_drain_suspend_that_keeps_failing_past_its_deadline_waits_between_tries() {
    let r = two_workers(kept()).await;
    r.door.set_drain_wait(Duration::from_millis(100));
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.fail(
        "SuspendActor",
        tonic::Code::Unavailable,
        "the worker is unavailable",
        100,
    );
    r.fake.drain_worker("w1");
    r.door.sweep().await;
    // Its first try fails before its deadline; the try at the deadline
    // fails too; then none within DRAIN_RETRY, however many sweeps.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let tries = r.fake.count("SuspendActor");
    assert!((1..=2).contains(&tries), "{tries}");
    let started = tokio::time::Instant::now();
    while started.elapsed() < Duration::from_millis(1500) {
        r.door.sweep().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        r.fake.count("SuspendActor") <= 2,
        "{}",
        r.fake.count("SuspendActor")
    );
    assert_eq!(state(&r, &one), ActorState::Running);
}

/// A session on a
/// draining worker that waits for its turn among the worker's four is no
/// session to make room with: a room suspend of it would run beside the
/// four. With every place taken, a new session is refused instead. Fails
/// when the room suspend picks it.
#[tokio::test]
async fn a_room_suspend_does_not_pick_a_session_of_a_draining_worker() {
    let at_once = DRAIN_AT_ONCE + 1;
    let r = two_workers(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = u32::try_from(at_once).unwrap();
    }))
    .await;
    for n in 0..at_once {
        let (actor, id) = let_in(&r, Claims::Pod(LISTED_POD), &format!("s{n}")).await;
        r.door.logged(&line(&id, 200));
        assert_eq!(worker_of(&r, &actor).as_deref(), Some("w1"));
    }
    // Long enough that the four still run when the new session asks, on a
    // slow runner too.
    r.fake.delay("SuspendActor", Duration::from_secs(3));
    r.fake.drain_worker("w1");
    r.door.sweep().await;
    assert!(
        until(Duration::from_secs(2), || r.fake.in_server("SuspendActor")
            == DRAIN_AT_ONCE)
        .await
    );
    let refused = refusal(
        &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("new")))
            .await,
    );
    assert_eq!(refused.0, 503, "{refused:?}");
    assert_eq!(r.fake.most_at_once("SuspendActor"), DRAIN_AT_ONCE);
}

/// What the driver logs of a 503 the door answered for a request it let in,
/// as evidence of what a real Agent Substrate gives: the line's flags, Envoy's details, the body's length and the
/// router's `x-envoy-upstream-service-time` from the door's metadata, and
/// nothing of another status.
#[test]
fn the_driver_logs_what_the_door_s_line_says_of_a_503() {
    let mut message = terminated_line("r1", Duration::ZERO);
    let entry = &mut message.http_logs.as_mut().unwrap().log_entry[0];
    entry.response.as_mut().unwrap().response_code_details = "via_upstream".into();
    let common = entry.common_properties.get_or_insert_default();
    common.response_flags = Some(ResponseFlags {
        upstream_connection_termination: true,
        downstream_connection_termination: true,
        ..Default::default()
    });
    common.metadata = Some(Metadata {
        filter_metadata: [(
            "tenir.door.answer".to_owned(),
            Struct {
                fields: [(
                    "upstream_service_time".to_owned(),
                    Value {
                        kind: Some(ValueKind::StringValue("7".into())),
                    },
                )]
                .into(),
            },
        )]
        .into(),
    });
    assert_eq!(
        facts_of_503(entry).as_deref(),
        Some(
            "response flags UC,DC, details \"via_upstream\", body 95 bytes, x-envoy-upstream-service-time \"7\", router's first byte after none, connection failure \"none\""
        )
    );
    entry.response.as_mut().unwrap().response_code = Some(200);
    assert_eq!(facts_of_503(entry), None);
}

/// The driver's line
/// for a 503 is bounded for each agent, [`LINES_503_PER_MINUTE`] a minute,
/// whatever rate a caller or an agent sets, and the first line of the next
/// minute says how many were left out. Another agent has its own bound.
#[test]
fn the_line_for_a_503_is_bounded_for_each_agent_each_minute() {
    let mut said = Said503::default();
    let start = tokio::time::Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    for n in 0..LINES_503_PER_MINUTE {
        assert_eq!(said.admit("notes", at(n as u64)), Some(0));
    }
    for n in 0..25 {
        assert_eq!(said.admit("notes", at(100 + n)), None);
    }
    assert_eq!(said.admit("other", at(200)), Some(0));
    assert_eq!(said.admit("notes", at(60_000)), Some(25));
    assert_eq!(said.admit("notes", at(60_001)), Some(0));
}

/// The lines for a 503
/// left out in an agent's minute are counted and written by the sweep once
/// the minute has ended, when no later line of that agent comes to say so;
/// once, and then forgotten. Fails when only the agent's next line says
/// them.
#[test]
fn the_left_out_503_lines_are_written_by_the_sweep_with_no_later_line() {
    let mut said = Said503::default();
    let start = tokio::time::Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    for n in 0..LINES_503_PER_MINUTE + 7 {
        said.admit("notes", at(n as u64));
    }
    assert_eq!(said.admit("other", at(100)), Some(0));
    assert_eq!(said.due(at(59_999)), []);
    assert_eq!(said.due(at(60_000)), [("notes".to_owned(), 7)]);
    assert_eq!(said.due(at(120_000)), []);
    assert!(said.agents.is_empty());
    assert_eq!(said.admit("notes", at(120_001)), Some(0));
}
