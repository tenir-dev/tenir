// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The Slack process from end to end, against stand-ins for Slack, the
//! keeper and the agent: a run breaks and the channel hears it, someone
//! asks why and has a run started, the run ends and the matter ends, in
//! place and in the channel.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::SinkExt;
use serde_json::{Value, json};
use tenir_slack::answers::Agent;
use tenir_slack::api::{Me, Slack, Token};
use tenir_slack::asks::Desk;
use tenir_slack::keeper::Keeper;
use tenir_slack::ledger::InMemory;
use tenir_slack::mention::Mentions;
use tenir_slack::process::Process;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn matter(ended: bool) -> Value {
    let mut matter = json!({
        "key": "unmet/growth/release-notes/2026-11-19T07:00:02Z",
        "kind": "unmet",
        "cluster": "lab",
        "workload": "growth/release-notes",
        "since": "2026-11-20T07:12:04Z",
        "what": "Its run release-notes-29420580: it exited with 137.",
        "link": "https://github.com/example/record/tree/main/workloads/growth/release-notes",
    });
    if ended {
        matter["ended"] = json!({
            "at": "2026-11-20T09:41:00Z", "outcome": "kept-again",
            "how": "Its run release-notes-manual-1 kept its promise.",
        });
    }
    matter
}

#[tokio::test]
async fn a_matter_a_question_a_run_and_the_end_in_one_channel() {
    // Slack's socket: hello, then a mention once the first round has run.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let socket_at = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::text(json!({ "type": "hello" }).to_string()))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;
        let mention = json!({
            "envelope_id": "e-1", "type": "events_api",
            "payload": { "type": "event_callback", "event": {
                "type": "app_mention", "user": "U7", "channel": "C1",
                "text": "<@UTENIR> why did release-notes fail? start a run of it",
                "ts": "1700000100.000100",
            } },
        });
        socket
            .send(Message::text(mention.to_string()))
            .await
            .unwrap();
        // Acknowledgements come back; the socket stays open.
        while let Some(Ok(_)) = futures::StreamExt::next(&mut socket).await {}
    });

    let slack = MockServer::start().await;
    let posted = Arc::new(AtomicU64::new(0));
    let counter = posted.clone();
    Mock::given(path("/chat.postMessage"))
        .respond_with(move |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
            ResponseTemplate::new(200).set_body_json(json!({
                "ok": true, "channel": body["channel"], "ts": format!("1700000200.00000{n}"),
            }))
        })
        .mount(&slack)
        .await;
    for call in ["/chat.update", "/chat.postEphemeral"] {
        Mock::given(path(call))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ok": true })))
            .mount(&slack)
            .await;
    }
    // A new process reads the channel back first: nothing of Tenir's is
    // there yet.
    Mock::given(path("/conversations.history"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({ "ok": true, "messages": [], "response_metadata": { "next_cursor": "" } }),
        ))
        .mount(&slack)
        .await;
    Mock::given(path("/apps.connections.open"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "ok": true, "url": format!("ws://{socket_at}") })),
        )
        .mount(&slack)
        .await;

    let keeper = MockServer::start().await;
    let run_started = Arc::new(Mutex::new(false));
    let started = run_started.clone();
    Mock::given(method("GET"))
        .and(path("/matters"))
        .respond_with(move |_: &Request| {
            let ended = *started.lock().unwrap();
            ResponseTemplate::new(200).set_body_json(json!({
                "cluster": "lab", "channels": ["C1"], "actForPeople": false,
                "matters": [matter(ended)],
            }))
        })
        .mount(&keeper)
        .await;
    let starting = run_started.clone();
    Mock::given(method("POST"))
        .and(path("/runs/growth/release-notes"))
        .respond_with(move |_: &Request| {
            *starting.lock().unwrap() = true;
            ResponseTemplate::new(202).set_body_json(json!({ "job": "release-notes-manual-1" }))
        })
        .mount(&keeper)
        .await;
    Mock::given(method("GET"))
        .and(path("/runs/growth/release-notes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "job": "release-notes-manual-1", "state": "succeeded" },
        ])))
        .mount(&keeper)
        .await;

    let agent = MockServer::start().await;
    Mock::given(path("/answer"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            [
                json!({ "progress": "reading the runs of growth/release-notes" }).to_string(),
                json!({ "answer": {
                    "text": "Its 07:00 run was killed at its memory limit. I ask the keeper to start a run of it.",
                    "sources": ["the runs of growth/release-notes"],
                    "request": { "kind": "run", "workload": "growth/release-notes" },
                } })
                .to_string(),
            ]
            .join("\n")
                + "\n",
        ))
        .mount(&agent)
        .await;

    let http = reqwest::Client::new();
    let api = Slack::new(
        http.clone(),
        Token::new("xoxb-test"),
        Some(Token::new("xapp-test")),
    )
    .at(&slack.uri());
    let keeper_client = Keeper::new(
        http.clone(),
        &keeper.uri(),
        Some(Token::new("slack-to-keeper")),
    );
    let inbox = Arc::new(Mutex::new(Vec::new()));
    let mentions = Arc::new(Mentions::new(
        api.clone(),
        Me {
            user_id: "UTENIR".into(),
            team: "T1".into(),
            bot_id: Some("BTENIR".into()),
        },
        Arc::new(Agent::new(
            http.clone(),
            &agent.uri(),
            Some(Token::new("door")),
        )),
        Some(Arc::new(Desk {
            keeper: keeper_client.clone(),
            inbox: inbox.clone(),
            people: None,
        })),
        Arc::new(tokio::sync::RwLock::new(Default::default())),
    ));
    let process = Process {
        slack: api,
        keeper: keeper_client,
        keep: Arc::new(InMemory::default()),
        mentions,
        clicks: None,
        inbox,
        every: Duration::from_millis(200),
    };
    let running = tokio::spawn(process.run());

    let calls = || async {
        slack
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() != "/apps.connections.open")
            .map(|r| {
                (
                    r.url.path().trim_start_matches('/').to_owned(),
                    // A call sent as a form, such as reading a channel
                    // back, has a body of null.
                    serde_json::from_slice::<Value>(&r.body).unwrap_or(Value::Null),
                )
            })
            .collect::<Vec<_>>()
    };
    let text = |v: &Value| v["text"].as_str().unwrap_or_default().to_owned();
    // The run's end is said a round after it is filed, and may come after
    // the matter's end: both are waited for.
    for _ in 0..100 {
        let so_far = calls().await;
        let matter_ended = so_far
            .iter()
            .any(|(_, b)| text(b) == "growth/release-notes is kept again.");
        let run_ended = so_far.iter().any(|(_, b)| {
            text(b).contains("The run release-notes-manual-1 of growth/release-notes succeeded.")
        });
        if matter_ended && run_ended {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    running.abort();
    let calls = calls().await;
    let said: Vec<String> = calls
        .iter()
        .map(|(m, b)| format!("{m}: {}", text(b).replace('\n', " | ")))
        .collect();

    let at = |needle: &str| {
        said.iter()
            .position(|s| s.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} in {said:#?}"))
    };
    let matter_posted = at("chat.postMessage: growth/release-notes is unmet");
    let thinking = at("chat.postMessage: Thinking…");
    // The answer names a run: the Thinking… message becomes the run's own,
    // what is done in code's words, and says how it goes in place.
    let answered = at("chat.update: One run of growth/release-notes, as asked.");
    let started = at("I started the run release-notes-manual-1. I say here how it ends.");
    let run_ended = at("The run release-notes-manual-1 of growth/release-notes succeeded.");
    let matter_ended = at("chat.update: ✓ growth/release-notes is kept again");
    let line = at("chat.postMessage: growth/release-notes is kept again.");
    assert!(
        matter_posted < thinking && thinking < answered && answered < started,
        "{said:#?}"
    );
    assert!(
        started < run_ended && started < matter_ended && matter_ended < line,
        "{said:#?}"
    );

    // One message for the matter, changed in place once it ended, and its
    // end said once, in its thread alone.
    let (_, first) = &calls[matter_posted];
    assert!(first["thread_ts"].is_null());
    let (_, end) = &calls[line];
    assert!(end["reply_broadcast"].is_null(), "{end}");
    assert_eq!(
        said.iter()
            .filter(|s| s.starts_with("chat.postMessage: growth/release-notes is unmet"))
            .count(),
        1
    );
    assert_eq!(
        said.iter()
            .filter(|s| s.as_str() == "chat.postMessage: growth/release-notes is kept again.")
            .count(),
        1
    );
    // The answer and its run are one message, in the mention's thread.
    assert_eq!(calls[thinking].1["thread_ts"], "1700000100.000100");
    for index in [answered, started, run_ended] {
        assert!(said[index].starts_with("chat.update: "), "{}", said[index]);
        assert_eq!(
            calls[index].1["ts"], calls[answered].1["ts"],
            "{}",
            said[index]
        );
    }
    assert!(
        !said
            .iter()
            .any(|s| s.starts_with("chat.postMessage: I started")),
        "{said:#?}"
    );
}
