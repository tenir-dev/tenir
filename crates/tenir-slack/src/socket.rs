// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The socket that Slack sends mentions and clicks through. Tenir opens it
//! from inside the cluster, so nothing of the cluster is reachable from
//! outside.
//!
//! Every delivery is acknowledged, whatever it holds: Slack sends again
//! what it gets no answer for. An event that Slack delivers twice is handed
//! on once. When Slack closes the socket or says it is about to, a new one
//! is opened.

use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::api::{Refused, Slack};
use crate::events::{self, Envelope, Event};

/// How many events are remembered, to hand each on once.
const REMEMBERED: usize = 1024;

/// The longest pause before a socket is opened again.
const LONGEST_PAUSE: Duration = Duration::from_secs(30);

/// Why the socket is not opened again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stopped {
    /// Socket Mode was switched off in the app's settings.
    Disabled,
    /// Slack no longer accepts the app's token.
    TokenRevoked,
    /// Nobody takes the events any more.
    Unheard,
}

/// How one connection ended.
enum Ended {
    /// It closed or broke after Slack had said hello on it.
    AfterHello,
    /// It never got as far as Slack's hello.
    BeforeHello,
    Stopped(Stopped),
}

/// The events that were already handed on.
#[derive(Debug, Default)]
struct Seen {
    keys: HashSet<String>,
    order: VecDeque<String>,
}

impl Seen {
    /// True the first time a key is seen.
    fn first(&mut self, key: String) -> bool {
        if !self.keys.insert(key.clone()) {
            return false;
        }
        self.order.push_back(key);
        if self.order.len() > REMEMBERED
            && let Some(oldest) = self.order.pop_front()
        {
            self.keys.remove(&oldest);
        }
        true
    }
}

/// Keeps a socket to Slack open and hands each event on once, until there
/// is a reason not to open another.
pub async fn run(slack: &Slack, events: mpsc::Sender<Event>) -> Stopped {
    let mut seen = Seen::default();
    let mut pause = Duration::from_secs(1);
    loop {
        let ended = match slack.open_socket().await {
            Ok(url) => connection(&url, &events, &mut seen).await,
            Err(Refused::TokenRevoked) => Ended::Stopped(Stopped::TokenRevoked),
            Err(_) => Ended::BeforeHello,
        };
        match ended {
            Ended::Stopped(why) => return why,
            // Slack closes a socket that works every few hours, and says so
            // first: the next one is opened at once.
            Ended::AfterHello => pause = Duration::from_secs(1),
            Ended::BeforeHello => {
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(LONGEST_PAUSE);
            }
        }
    }
}

async fn connection(url: &str, events: &mpsc::Sender<Event>, seen: &mut Seen) -> Ended {
    let Ok((mut socket, _)) = tokio_tungstenite::connect_async(url).await else {
        return Ended::BeforeHello;
    };
    let mut greeted = false;
    let closed = |greeted: bool| {
        if greeted {
            Ended::AfterHello
        } else {
            Ended::BeforeHello
        }
    };
    while let Some(frame) = socket.next().await {
        let text = match frame {
            Ok(Message::Text(text)) => text,
            Ok(Message::Close(_)) | Err(_) => return closed(greeted),
            Ok(_) => continue,
        };
        let Ok(frame) = serde_json::from_str::<Value>(text.as_str()) else {
            continue;
        };
        match frame["type"].as_str() {
            Some("hello") => greeted = true,
            Some("disconnect") => {
                if frame["reason"].as_str() == Some("link_disabled") {
                    return Ended::Stopped(Stopped::Disabled);
                }
                return closed(greeted);
            }
            _ => {}
        }
        let Some(id) = frame["envelope_id"].as_str() else {
            continue;
        };
        let acknowledged = json!({ "envelope_id": id }).to_string();
        if socket.send(Message::text(acknowledged)).await.is_err() {
            return closed(greeted);
        }
        let envelope = Envelope {
            id: id.to_owned(),
            kind: frame["type"].as_str().unwrap_or_default().to_owned(),
            payload: frame["payload"].clone(),
        };
        for event in events::read(&envelope) {
            if seen.first(event.key()) && events.send(event).await.is_err() {
                return Ended::Stopped(Stopped::Unheard);
            }
        }
    }
    closed(greeted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Token;
    use tokio::net::TcpListener;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// What a stand-in for Slack's socket does on one connection: the
    /// frames it sends, and whether it then closes or waits.
    struct Script {
        frames: Vec<Value>,
        then_close: bool,
    }

    /// A stand-in for Slack: `apps.connections.open` on HTTP, and a socket
    /// that plays one script for each connection. It reports every
    /// acknowledgement it receives.
    async fn standin(scripts: Vec<Script>) -> (Slack, MockServer, mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (acknowledged, acknowledgements) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            for script in scripts {
                let (stream, _) = listener.accept().await.unwrap();
                let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                let expected = script
                    .frames
                    .iter()
                    .filter(|f| !f["envelope_id"].is_null())
                    .count();
                for frame in script.frames {
                    socket.send(Message::text(frame.to_string())).await.unwrap();
                }
                for _ in 0..expected {
                    let Some(Ok(Message::Text(text))) = socket.next().await else {
                        break;
                    };
                    let frame: Value = serde_json::from_str(text.as_str()).unwrap();
                    let _ = acknowledged.send(frame["envelope_id"].as_str().unwrap().to_owned());
                }
                if script.then_close {
                    let _ = socket.close(None).await;
                } else {
                    // The connection stays open while the next one is
                    // waited for.
                    tokio::spawn(async move {
                        let _open = socket;
                        std::future::pending::<()>().await;
                    });
                }
            }
        });
        let server = MockServer::start().await;
        Mock::given(path("/apps.connections.open"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ok": true,
                "url": format!("ws://{address}"),
            })))
            .mount(&server)
            .await;
        let slack = Slack::new(
            reqwest::Client::new(),
            Token::new("xoxb-test"),
            Some(Token::new("xapp-test")),
        )
        .at(&server.uri());
        (slack, server, acknowledgements)
    }

    fn hello() -> Value {
        json!({ "type": "hello", "num_connections": 1 })
    }

    fn mention(envelope: &str, ts: &str) -> Value {
        json!({
            "envelope_id": envelope, "type": "events_api", "accepts_response_payload": false,
            "payload": { "type": "event_callback", "event": {
                "type": "app_mention", "user": "U2", "channel": "C1",
                "text": "<@U1> why did it fail?", "ts": ts,
            } },
        })
    }

    async fn next<T>(from: &mut mpsc::Receiver<T>) -> T {
        tokio::time::timeout(Duration::from_secs(5), from.recv())
            .await
            .expect("in time")
            .expect("open")
    }

    async fn next_ack(from: &mut mpsc::UnboundedReceiver<String>) -> String {
        tokio::time::timeout(Duration::from_secs(5), from.recv())
            .await
            .expect("in time")
            .expect("open")
    }

    #[tokio::test]
    async fn every_envelope_is_acknowledged_and_a_mention_is_handed_on() {
        let other = json!({
            "envelope_id": "e-2", "type": "events_api",
            "payload": { "type": "event_callback", "event": { "type": "message", "text": "lunch?" } },
        });
        let (slack, _server, mut acks) = standin(vec![Script {
            frames: vec![hello(), mention("e-1", "5"), other],
            then_close: false,
        }])
        .await;
        let (events, mut taken) = mpsc::channel(8);
        let socket = tokio::spawn(async move { run(&slack, events).await });
        let Event::Mention(mention) = next(&mut taken).await else {
            panic!("a mention");
        };
        assert_eq!(mention.ts, "5");
        assert_eq!(next_ack(&mut acks).await, "e-1");
        assert_eq!(next_ack(&mut acks).await, "e-2");
        assert!(taken.try_recv().is_err(), "the other message is dropped");
        socket.abort();
    }

    #[tokio::test]
    async fn a_delivery_that_slack_repeats_is_acknowledged_and_handed_on_once() {
        let (slack, _server, mut acks) = standin(vec![Script {
            frames: vec![
                hello(),
                mention("e-1", "5"),
                mention("e-1-again", "5"),
                mention("e-2", "6"),
            ],
            then_close: false,
        }])
        .await;
        let (events, mut taken) = mpsc::channel(8);
        let socket = tokio::spawn(async move { run(&slack, events).await });
        for expected in ["e-1", "e-1-again", "e-2"] {
            assert_eq!(next_ack(&mut acks).await, expected);
        }
        let mut handed = Vec::new();
        for _ in 0..2 {
            let Event::Mention(mention) = next(&mut taken).await else {
                panic!("a mention");
            };
            handed.push(mention.ts);
        }
        assert_eq!(handed, ["5", "6"]);
        assert!(taken.try_recv().is_err());
        socket.abort();
    }

    #[tokio::test]
    async fn a_socket_that_slack_refreshes_or_closes_is_opened_again() {
        let refresh = json!({ "type": "disconnect", "reason": "refresh_requested" });
        let (slack, server, _acks) = standin(vec![
            Script {
                frames: vec![hello(), mention("e-1", "5"), refresh],
                then_close: false,
            },
            Script {
                frames: vec![hello(), mention("e-2", "6")],
                then_close: true,
            },
            Script {
                frames: vec![hello(), mention("e-3", "7")],
                then_close: false,
            },
        ])
        .await;
        let (events, mut taken) = mpsc::channel(8);
        let socket = tokio::spawn(async move { run(&slack, events).await });
        let mut handed = Vec::new();
        for _ in 0..3 {
            let Event::Mention(mention) = next(&mut taken).await else {
                panic!("a mention");
            };
            handed.push(mention.ts);
        }
        assert_eq!(handed, ["5", "6", "7"]);
        assert_eq!(server.received_requests().await.unwrap().len(), 3);
        socket.abort();
    }

    #[tokio::test]
    async fn a_socket_switched_off_in_the_app_s_settings_is_not_opened_again() {
        let disabled = json!({ "type": "disconnect", "reason": "link_disabled" });
        let (slack, server, _acks) = standin(vec![Script {
            frames: vec![hello(), disabled],
            then_close: false,
        }])
        .await;
        let (events, _taken) = mpsc::channel(8);
        let stopped = tokio::time::timeout(Duration::from_secs(5), run(&slack, events))
            .await
            .unwrap();
        assert_eq!(stopped, Stopped::Disabled);
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_revoked_token_stops_the_socket() {
        let server = MockServer::start().await;
        Mock::given(path("/apps.connections.open"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "ok": false, "error": "invalid_auth" })),
            )
            .mount(&server)
            .await;
        let slack = Slack::new(
            reqwest::Client::new(),
            Token::new("xoxb-test"),
            Some(Token::new("xapp-test")),
        )
        .at(&server.uri());
        let (events, _taken) = mpsc::channel(8);
        assert_eq!(run(&slack, events).await, Stopped::TokenRevoked);
    }

    #[test]
    fn only_so_many_events_are_remembered() {
        let mut seen = Seen::default();
        assert!(seen.first("a".into()));
        assert!(!seen.first("a".into()));
        for n in 0..REMEMBERED {
            assert!(seen.first(n.to_string()));
        }
        assert!(seen.first("a".into()), "the oldest was forgotten");
    }
}
