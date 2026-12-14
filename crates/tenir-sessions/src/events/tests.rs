// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The driver's Events: bounded by series and window, written only by the
//! leader, never in the way of what they describe.

use std::sync::atomic::AtomicBool;

use tokio::time::advance;

use super::memory::Written;
use super::*;

fn events(acting: Arc<AtomicBool>) -> (Arc<Written>, Events) {
    let written = Arc::new(Written::default());
    let events = Events::new(
        written.clone(),
        "tenir-runs-growth",
        "driver-a",
        "tenir-session-driver",
        move || acting.load(Ordering::SeqCst),
    );
    (written, events)
}

fn notes() -> Object {
    Object::ConfigMap("notes".into())
}

/// An agent with many sessions does not flood the API server: a thousand
/// records of one reason on one object in a window are one Event, then one
/// patch of its count, with the latest message, once the window has passed.
#[tokio::test(start_paused = true)]
async fn records_of_one_reason_on_one_object_are_one_write_a_window() {
    let (written, events) = events(Arc::new(AtomicBool::new(true)));
    for n in 0..1000 {
        events.record(
            notes(),
            Reason::SessionRemoved,
            format!("removed session {n}"),
        );
    }
    events.settled().await;
    let creates = written.creates();
    assert_eq!(creates.len(), 1);
    let e = &creates[0];
    assert_eq!(e.reason.as_deref(), Some("SessionRemoved"));
    assert_eq!(e.type_.as_deref(), Some("Normal"));
    assert_eq!(e.count, Some(1));
    assert_eq!(e.involved_object.kind.as_deref(), Some("ConfigMap"));
    assert_eq!(e.involved_object.name.as_deref(), Some("notes"));
    assert_eq!(
        e.involved_object.namespace.as_deref(),
        Some("tenir-runs-growth")
    );
    assert_eq!(e.metadata.namespace.as_deref(), Some("tenir-runs-growth"));
    assert_eq!(e.reporting_instance.as_deref(), Some("driver-a"));
    assert!(written.patches().is_empty(), "counted, not written");
    // Within the window a flush writes nothing.
    advance(WINDOW / 2).await;
    events.flush();
    events.settled().await;
    assert!(written.patches().is_empty());
    // After it, one patch with the count and the latest message.
    advance(WINDOW).await;
    events.flush();
    events.settled().await;
    let name = e.metadata.name.clone().unwrap();
    assert_eq!(
        written.patches(),
        [(name.clone(), 1000, "removed session 999".to_owned())]
    );
    // Nothing new: nothing more is written.
    advance(WINDOW * 2).await;
    events.flush();
    events.settled().await;
    assert_eq!(written.patches().len(), 1);
    // A record after the window is written at once.
    events.record(notes(), Reason::SessionRemoved, "removed session 1000");
    events.settled().await;
    assert_eq!(
        written.patches().last().cloned(),
        Some((name, 1001, "removed session 1000".to_owned()))
    );
}

/// Each reason on each object is its own series.
#[tokio::test(start_paused = true)]
async fn each_reason_on_each_object_is_its_own_event() {
    let (written, events) = events(Arc::new(AtomicBool::new(true)));
    events.record(notes(), Reason::Saved, "saved a");
    events.record(notes(), Reason::Reverted, "reverted b");
    events.record(Object::ConfigMap("todos".into()), Reason::Saved, "saved c");
    events.record(events.lease(), Reason::LeaseTaken, "took it");
    events.record(notes(), Reason::Saved, "saved d");
    events.settled().await;
    let creates = written.creates();
    assert_eq!(creates.len(), 4);
    let reverted = creates
        .iter()
        .find(|e| e.reason.as_deref() == Some("Reverted"))
        .unwrap();
    assert_eq!(reverted.type_.as_deref(), Some("Warning"));
    let lease = creates
        .iter()
        .find(|e| e.reason.as_deref() == Some("LeaseTaken"))
        .unwrap();
    assert_eq!(lease.involved_object.kind.as_deref(), Some("Lease"));
    assert_eq!(
        lease.involved_object.api_version.as_deref(),
        Some("coordination.k8s.io/v1")
    );
    assert_eq!(
        lease.involved_object.name.as_deref(),
        Some("tenir-session-driver")
    );
    let names: std::collections::BTreeSet<_> =
        creates.iter().map(|e| e.metadata.name.clone()).collect();
    assert_eq!(names.len(), 4, "every Event has a name of its own");
}

/// A revert's Event is one series for each session and cause: two reverts
/// of two sessions of one agent, and two reverts of one session for two
/// causes, are four Events, each with its own words; a session that
/// crash-loops is still one write a window. A series with a subject that is
/// written and quiet for two windows is forgotten. Fails when the subject
/// is not part of the series: the later words are lost in the first
/// Event's count.
#[tokio::test(start_paused = true)]
async fn each_session_s_revert_for_each_cause_is_its_own_event() {
    let (written, events) = events(Arc::new(AtomicBool::new(true)));
    let revert = |actor: &str, cause: &str, said: &str| {
        events.record_of(
            notes(),
            Reason::Reverted,
            &format!("{actor} for {cause}"),
            format!("reverted session {actor}: {said}"),
        );
    };
    revert("a", "a dead process", "its process answered nothing");
    revert(
        "b",
        "a crash",
        "Agent Substrate's crash message: sandbox killed",
    );
    revert(
        "a",
        "a crash",
        "Agent Substrate's crash message: out of memory",
    );
    revert("b", "a dead process", "its process answered nothing");
    for _ in 0..10 {
        revert("b", "a crash", "Agent Substrate's crash message: again");
    }
    events.settled().await;
    let mut messages: Vec<String> = written
        .creates()
        .iter()
        .map(|e| e.message.clone().unwrap_or_default())
        .collect();
    messages.sort();
    assert_eq!(
        messages,
        [
            "reverted session a: Agent Substrate's crash message: out of memory",
            "reverted session a: its process answered nothing",
            "reverted session b: Agent Substrate's crash message: sandbox killed",
            "reverted session b: its process answered nothing",
        ]
    );
    // The loop's ten are one patch after the window.
    advance(WINDOW).await;
    events.flush();
    events.settled().await;
    assert_eq!(written.patches().len(), 1);
    assert_eq!(written.patches()[0].1, 11);
    // Quiet for two windows: forgotten, and a new revert writes anew.
    advance(WINDOW * 2).await;
    events.flush();
    revert("b", "a crash", "Agent Substrate's crash message: later");
    events.settled().await;
    assert_eq!(written.creates().len(), 5);
}

/// Every session of an agent reverted together, or a caller who opens a
/// new session for each crash, writes a bounded number of Events: at most
/// [`SUBJECTS_MAX`] series with a subject for the agent's ConfigMap and
/// `Reverted`, then one with none, which counts the rest and keeps the
/// latest words. A series quiet for two windows frees its place. Fails
/// without the cap: a thousand sessions are a thousand Events.
#[tokio::test(start_paused = true)]
async fn reverts_of_many_sessions_are_capped_series() {
    let (written, events) = events(Arc::new(AtomicBool::new(true)));
    for n in 0..1000 {
        events.record_of(
            notes(),
            Reason::Reverted,
            &format!("s{n} for a crash"),
            format!("reverted session s{n}"),
        );
    }
    // Another reason on the same object has its own places.
    events.record_of(notes(), Reason::Crashed, "s0", "crashed s0");
    events.settled().await;
    let reverted: Vec<Event> = written
        .creates()
        .into_iter()
        .filter(|e| e.reason.as_deref() == Some("Reverted"))
        .collect();
    assert_eq!(reverted.len(), SUBJECTS_MAX + 1);
    assert_eq!(written.reasons().len(), SUBJECTS_MAX + 2);
    // A session that has its own series keeps it past the cap.
    events.record_of(notes(), Reason::Reverted, "s3 for a crash", "again s3");
    // The rest are counted in the series with no subject, with the latest
    // words.
    advance(WINDOW).await;
    events.flush();
    events.settled().await;
    let patches = written.patches();
    let rest = patches
        .iter()
        .find(|(_, _, m)| m == "reverted session s999")
        .expect("the latest words are kept");
    assert_eq!(rest.1, 1000 - SUBJECTS_MAX as i32);
    assert!(patches.iter().any(|(_, c, m)| m == "again s3" && *c == 2));
    // Quiet for two windows: the places are free again.
    advance(WINDOW * 2).await;
    events.flush();
    events.record_of(notes(), Reason::Reverted, "new for a crash", "new");
    events.settled().await;
    assert_eq!(
        written.creates().last().unwrap().message.as_deref(),
        Some("new")
    );
}

/// A series whose write keeps failing stays, to be tried again, and is
/// bounded by the same cap: a thousand subjects while the API server
/// fails hold at most [`SUBJECTS_MAX`] + 1 series. Fails without the cap.
#[tokio::test(start_paused = true)]
async fn failing_writes_hold_a_bounded_number_of_series() {
    let (written, events) = events(Arc::new(AtomicBool::new(true)));
    written.broken.store(true, Ordering::SeqCst);
    for round in 0..3 {
        for n in 0..1000 {
            events.record_of(
                notes(),
                Reason::Reverted,
                &format!("r{round}s{n} for a crash"),
                format!("reverted session r{round}s{n}"),
            );
        }
        events.settled().await;
        advance(WINDOW * 3).await;
        events.flush();
        events.settled().await;
    }
    assert!(events.failed() > 0);
    assert_eq!(events.state().series.len(), SUBJECTS_MAX + 1);
    written.broken.store(false, Ordering::SeqCst);
    advance(WINDOW).await;
    events.flush();
    events.settled().await;
    assert_eq!(written.creates().len(), SUBJECTS_MAX + 1);
}

/// Only the leader writes: a record made while the replica does not act is
/// dropped, and not counted.
#[tokio::test(start_paused = true)]
async fn only_the_leader_writes() {
    let acting = Arc::new(AtomicBool::new(false));
    let (written, events) = events(acting.clone());
    events.record(notes(), Reason::Saved, "saved");
    events.flush();
    events.settled().await;
    assert!(written.creates().is_empty());
    acting.store(true, Ordering::SeqCst);
    events.record(notes(), Reason::Saved, "saved");
    events.settled().await;
    assert_eq!(written.creates()[0].count, Some(1));
}

/// A write that fails is counted and tried again at the next window; it
/// never comes back to the caller. An Event the API server no longer holds
/// (an hour's time to live) is written anew.
#[tokio::test(start_paused = true)]
async fn a_failed_write_is_tried_again_and_a_gone_event_written_anew() {
    let (written, events) = events(Arc::new(AtomicBool::new(true)));
    written.broken.store(true, Ordering::SeqCst);
    events.record(notes(), Reason::Crashed, "crashed");
    events.settled().await;
    assert_eq!(events.failed(), 1);
    assert!(written.creates().is_empty());
    written.broken.store(false, Ordering::SeqCst);
    events.flush();
    events.settled().await;
    assert!(written.creates().is_empty(), "not before the window");
    advance(WINDOW).await;
    events.flush();
    events.settled().await;
    assert_eq!(written.creates().len(), 1);
    assert_eq!(written.creates()[0].count, Some(1));
    written.gone.store(true, Ordering::SeqCst);
    advance(WINDOW).await;
    events.record(notes(), Reason::Crashed, "crashed again");
    events.settled().await;
    let creates = written.creates();
    assert_eq!(creates.len(), 2);
    assert_eq!(creates[1].count, Some(2));
    assert_ne!(creates[0].metadata.name, creates[1].metadata.name);
}

/// Through the API server (a mock): an Event is created in the driver's
/// namespace, its repeat patches it, and an answer of 500 is counted and
/// fails nothing. In real time, with a window of 300 ms.
#[tokio::test]
async fn events_reach_a_mock_api_server_and_its_errors_fail_nothing() {
    use wiremock::matchers::{method, path, path_regex};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let event = serde_json::json!({
        "apiVersion": "v1", "kind": "Event",
        "metadata": { "name": "notes.1" }, "involvedObject": {},
    });
    Mock::given(method("POST"))
        .and(path("/api/v1/namespaces/tenir-runs-growth/events"))
        .respond_with(ResponseTemplate::new(201).set_body_json(event.clone()))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path_regex(
            "^/api/v1/namespaces/tenir-runs-growth/events/notes\\..+$",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(event))
        .mount(&server)
        .await;
    let writer = crate::leader::tests::mock_writer_scoped(
        &server,
        tenir_cluster::Scope::new(vec!["tenir-runs-growth".into()], Vec::new()),
    )
    .await;
    let events = Events::new(
        Arc::new(KubeEvents::new(writer, "tenir-runs-growth")),
        "tenir-runs-growth",
        "driver-a",
        "tenir-session-driver",
        || true,
    )
    .with_window(Duration::from_millis(300));
    events.record(notes(), Reason::Saved, "saved session a");
    events.record(notes(), Reason::Saved, "saved session b");
    events.settled().await;
    tokio::time::sleep(Duration::from_millis(350)).await;
    events.flush();
    events.settled().await;
    assert_eq!(events.failed(), 0);
    let sent = server.received_requests().await.unwrap();
    let methods: Vec<&str> = sent.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(methods, ["POST", "PATCH"]);
    let created: serde_json::Value = serde_json::from_slice(&sent[0].body).unwrap();
    assert_eq!(created["reason"], "Saved");
    assert_eq!(created["involvedObject"]["name"], "notes");
    assert_eq!(created["source"]["component"], COMPONENT);
    let patched: serde_json::Value = serde_json::from_slice(&sent[1].body).unwrap();
    assert_eq!(patched["count"], 2);
    assert_eq!(patched["message"], "saved session b");

    // The API server fails: counted, and nothing else.
    server.reset().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    events.record(notes(), Reason::Reverted, "reverted session a");
    events.settled().await;
    assert_eq!(events.failed(), 1);
}
