// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Drawing the keeper's matters in the channels the charter names. One
//! round brings every channel in step with the keeper's list: a matter
//! without a message gets one, a message that no longer says what the
//! matter is gets changed in place, and a matter that ended gets its end
//! drawn and said once in the channel.
//!
//! Nothing is decided here. The keeper lists, and this draws.

use sha2::{Digest, Sha256};
use tenir_chat::{Ended, Matter, Outcome};

use crate::api::{Post, Refused, Slack};
use crate::ledger::{Entry, Ledger};
use crate::messages::{self, Message};

/// Where the matters are drawn, and how.
#[derive(Debug, Clone, Copy)]
pub struct Channels<'a> {
    pub slack: &'a Slack,
    /// The channels the charter names, by Slack's ids.
    pub channels: &'a [String],
    /// Whether an open matter carries buttons that act.
    pub act: bool,
}

/// A channel in which something could not be drawn in this round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trouble {
    pub channel: String,
    pub why: Refused,
}

/// One round. `listed` is the keeper's list as it stands. Returns the
/// channels in which Slack refused something: the rest of such a channel
/// waits for the next round.
pub async fn draw(
    to: &Channels<'_>,
    listed: &[Matter],
    ledger: &mut Ledger,
    now: jiff::Timestamp,
) -> Vec<Trouble> {
    let mut troubles = Vec::new();
    for channel in to.channels {
        if let Err(why) = channel_round(to, channel, listed, ledger, now).await {
            troubles.push(Trouble {
                channel: channel.clone(),
                why,
            });
        }
    }
    ledger.forget_old(now);
    troubles
}

async fn channel_round(
    to: &Channels<'_>,
    channel: &str,
    listed: &[Matter],
    ledger: &mut Ledger,
    now: jiff::Timestamp,
) -> Result<(), Refused> {
    for matter in listed {
        let name = Ledger::name(channel, &matter.key);
        match ledger.matters.get_mut(&name) {
            Some(entry) => {
                // The moment a matter was first shown at does not move.
                let mut matter = matter.clone();
                matter.since.clone_from(&entry.matter.since);
                show(to, entry, &matter).await?;
            }
            // A matter that ended before it was ever shown here is not
            // announced.
            None if !matter.is_open() => {}
            None => {
                let message = messages::matter(matter, to.act);
                let posted = to
                    .slack
                    .post(&Post {
                        channel,
                        text: &message.text,
                        blocks: Some(&message.blocks),
                        ..Post::default()
                    })
                    .await?;
                ledger.matters.insert(
                    name,
                    Entry {
                        channel: posted.channel,
                        ts: posted.ts,
                        matter: matter.clone(),
                        shown: digest(&message),
                        ended_at: None,
                        told: false,
                        gone: false,
                    },
                );
            }
        }
    }
    // What the keeper no longer lists has ended, though nobody saw how.
    let unlisted: Vec<String> = ledger
        .matters
        .iter()
        .filter(|(_, e)| e.channel == channel && e.ended_at.is_none() && !e.gone)
        .filter(|(_, e)| !listed.iter().any(|m| m.key == e.matter.key))
        .map(|(name, _)| name.clone())
        .collect();
    for name in unlisted {
        let Some(entry) = ledger.matters.get_mut(&name) else {
            continue;
        };
        let mut matter = entry.matter.clone();
        matter.ended = Some(Ended {
            at: now.to_string(),
            outcome: Outcome::Withdrawn,
            how: "Tenir no longer lists this.".into(),
        });
        show(to, entry, &matter).await?;
    }
    Ok(())
}

/// Brings one message in step with its matter, and tells the channel once
/// when the matter ended.
async fn show(to: &Channels<'_>, entry: &mut Entry, matter: &Matter) -> Result<(), Refused> {
    if entry.gone {
        return Ok(());
    }
    // A matter that opens again shows it in its message. The channel heard
    // of its end once, and is not told of an end a second time.
    if matter.is_open() && entry.ended_at.is_some() {
        entry.ended_at = None;
    }
    let message = messages::matter(matter, to.act);
    let shown = digest(&message);
    if shown != entry.shown {
        match to
            .slack
            .change(&entry.at(), &message.text, Some(&message.blocks))
            .await
        {
            Ok(()) => {
                entry.shown = shown;
                entry.matter = matter.clone();
            }
            // Someone deleted it. It is not posted again, and its end is
            // not said under a message that is gone.
            Err(Refused::MessageGone) => {
                entry.gone = true;
                return Ok(());
            }
            Err(why) => return Err(why),
        }
    }
    if let Some(ended) = &matter.ended {
        if !entry.told {
            let line = messages::ended_line(matter);
            to.slack
                .post(&Post {
                    channel: &entry.channel,
                    text: &line,
                    thread: Some(&entry.ts),
                    also_in_channel: true,
                    ..Post::default()
                })
                .await?;
            entry.told = true;
        }
        entry.ended_at = Some(ended.at.clone());
    }
    Ok(())
}

/// A digest of a message in both its forms.
fn digest(message: &Message) -> String {
    let mut hasher = Sha256::new();
    hasher.update(message.text.as_bytes());
    hasher.update([0]);
    hasher.update(message.blocks.to_string().as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Token;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicU64, Ordering};
    use tenir_chat::{Asked, Choice, Given, MatterKind};
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const NOW: &str = "2026-11-20T09:41:00Z";

    fn now() -> jiff::Timestamp {
        NOW.parse().unwrap()
    }

    fn unmet() -> Matter {
        Matter {
            key: "unmet/growth/release-notes/2026-11-19T07:00:02Z".into(),
            kind: MatterKind::Unmet,
            cluster: "lab".into(),
            workload: Some("growth/release-notes".into()),
            since: "2026-11-20T07:12:04Z".into(),
            what: "Its run release-notes-29420580: it exited with 137.".into(),
            likely_cause: None,
            doing: None,
            meanwhile: None,
            asked: Some(Asked {
                id: "20261120t071204-notes".into(),
                owner: "ops".into(),
                question: "Raise its memory?".into(),
                options: vec![
                    Choice {
                        id: "raise".into(),
                        summary: "Raise it to 3Gi.".into(),
                        cost: "1Gi more of growth's share.".into(),
                    },
                    Choice {
                        id: "keep".into(),
                        summary: "Keep it.".into(),
                        cost: "Runs may end out of memory.".into(),
                    },
                ],
                given: None,
                withdrawn: None,
            }),
            waiting: None,
            link: Some("https://github.com/example/record/pull/31".into()),
            ended: None,
        }
    }

    fn kept_again() -> Matter {
        let mut matter = unmet();
        matter.ended = Some(Ended {
            at: NOW.into(),
            outcome: Outcome::KeptAgain,
            how: "Its run release-notes-29420640 kept its promise.".into(),
        });
        matter
    }

    /// A stand-in for Slack that takes every post and every change.
    async fn slack() -> (MockServer, Slack) {
        let server = MockServer::start().await;
        let posted = AtomicU64::new(0);
        Mock::given(path("/chat.postMessage"))
            .respond_with(move |request: &Request| {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                let n = posted.fetch_add(1, Ordering::SeqCst) + 1;
                ResponseTemplate::new(200).set_body_json(json!({
                    "ok": true, "channel": body["channel"], "ts": format!("1700000000.00000{n}"),
                }))
            })
            .mount(&server)
            .await;
        Mock::given(path("/chat.update"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ok": true })))
            .mount(&server)
            .await;
        let slack =
            Slack::new(reqwest::Client::new(), Token::new("xoxb-test"), None).at(&server.uri());
        (server, slack)
    }

    /// The calls a stand-in received, as `(method, body)`.
    async fn calls(server: &MockServer) -> Vec<(String, Value)> {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r.url.path().trim_start_matches('/').to_owned(),
                    serde_json::from_slice(&r.body).unwrap(),
                )
            })
            .collect()
    }

    fn count(calls: &[(String, Value)], method: &str) -> usize {
        calls.iter().filter(|(m, _)| m == method).count()
    }

    fn one(channel: &str) -> Vec<String> {
        vec![channel.to_owned()]
    }

    #[tokio::test]
    async fn one_matter_has_one_message_also_when_the_list_is_read_twice() {
        let (server, slack) = slack().await;
        let channels = one("C1");
        let to = Channels {
            slack: &slack,
            channels: &channels,
            act: false,
        };
        let mut ledger = Ledger::default();
        for _ in 0..3 {
            assert_eq!(draw(&to, &[unmet()], &mut ledger, now()).await, []);
        }
        let calls = calls(&server).await;
        assert_eq!(count(&calls, "chat.postMessage"), 1);
        assert_eq!(count(&calls, "chat.update"), 0);
        assert_eq!(calls[0].1["channel"], "C1");
        assert!(
            calls[0].1["text"]
                .as_str()
                .unwrap()
                .starts_with("growth/release-notes is unmet")
        );
    }

    #[tokio::test]
    async fn a_restart_between_two_rounds_posts_nothing_twice() {
        let (server, slack) = slack().await;
        let channels = one("C1");
        let to = Channels {
            slack: &slack,
            channels: &channels,
            act: false,
        };
        let mut ledger = Ledger::default();
        draw(&to, &[unmet()], &mut ledger, now()).await;
        let saved = serde_json::to_string(&ledger).unwrap();
        let mut after_restart: Ledger = serde_json::from_str(&saved).unwrap();
        draw(&to, &[unmet()], &mut after_restart, now()).await;
        assert_eq!(count(&calls(&server).await, "chat.postMessage"), 1);
    }

    #[tokio::test]
    async fn a_matter_that_changed_is_changed_in_place() {
        let (server, slack) = slack().await;
        let channels = one("C1");
        let to = Channels {
            slack: &slack,
            channels: &channels,
            act: false,
        };
        let mut ledger = Ledger::default();
        draw(&to, &[unmet()], &mut ledger, now()).await;
        let mut answered = unmet();
        answered.asked.as_mut().unwrap().given = Some(Given {
            option: "raise".into(),
            by: "a-login".into(),
            at: "2026-11-20T09:12:00Z".into(),
        });
        draw(&to, &[answered.clone()], &mut ledger, now()).await;
        draw(&to, &[answered], &mut ledger, now()).await;
        let calls = calls(&server).await;
        assert_eq!(count(&calls, "chat.postMessage"), 1);
        assert_eq!(count(&calls, "chat.update"), 1);
        let (_, change) = calls.iter().find(|(m, _)| m == "chat.update").unwrap();
        assert_eq!(change["ts"], "1700000000.000001");
        assert!(
            change["text"]
                .as_str()
                .unwrap()
                .contains("Answered by a-login: Raise it to 3Gi.")
        );
    }

    #[tokio::test]
    async fn a_matter_that_ended_changes_its_message_once_and_says_so_once_in_the_channel() {
        let (server, slack) = slack().await;
        let channels = one("C1");
        let to = Channels {
            slack: &slack,
            channels: &channels,
            act: true,
        };
        let mut ledger = Ledger::default();
        draw(&to, &[unmet()], &mut ledger, now()).await;
        for _ in 0..3 {
            draw(&to, &[kept_again()], &mut ledger, now()).await;
        }
        let calls = calls(&server).await;
        assert_eq!(count(&calls, "chat.update"), 1);
        assert_eq!(count(&calls, "chat.postMessage"), 2);
        let (_, line) = &calls[2];
        assert_eq!(line["text"], "growth/release-notes is kept again.");
        assert_eq!(line["thread_ts"], "1700000000.000001");
        assert_eq!(line["reply_broadcast"], true);
        let entry = ledger.matters.values().next().unwrap();
        assert!(entry.told);
        assert_eq!(entry.ended_at.as_deref(), Some(NOW));
    }

    #[tokio::test]
    async fn a_matter_the_keeper_no_longer_lists_is_ended_without_a_reason() {
        let (server, slack) = slack().await;
        let channels = one("C1");
        let to = Channels {
            slack: &slack,
            channels: &channels,
            act: true,
        };
        let mut ledger = Ledger::default();
        draw(&to, &[unmet()], &mut ledger, now()).await;
        draw(&to, &[], &mut ledger, now()).await;
        draw(&to, &[], &mut ledger, now()).await;
        let calls = calls(&server).await;
        assert_eq!(count(&calls, "chat.update"), 1);
        let (_, change) = calls.iter().find(|(m, _)| m == "chat.update").unwrap();
        let text = change["text"].as_str().unwrap();
        assert!(text.contains("no longer unmet"), "{text}");
        assert!(text.contains("Tenir no longer lists this."), "{text}");
        assert!(!change["blocks"].to_string().contains("\"actions\""));
        assert_eq!(count(&calls, "chat.postMessage"), 2);
        assert_eq!(calls.last().unwrap().1["text"], "This is no longer needed.");
    }

    #[tokio::test]
    async fn a_message_that_someone_deleted_is_not_posted_again() {
        let server = MockServer::start().await;
        Mock::given(path("/chat.postMessage"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ok": true, "channel": "C1", "ts": "1700000000.000001",
            })))
            .mount(&server)
            .await;
        Mock::given(path("/chat.update"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "ok": false, "error": "message_not_found" })),
            )
            .mount(&server)
            .await;
        let slack =
            Slack::new(reqwest::Client::new(), Token::new("xoxb-test"), None).at(&server.uri());
        let channels = one("C1");
        let to = Channels {
            slack: &slack,
            channels: &channels,
            act: false,
        };
        let mut ledger = Ledger::default();
        draw(&to, &[unmet()], &mut ledger, now()).await;
        for _ in 0..2 {
            assert_eq!(draw(&to, &[kept_again()], &mut ledger, now()).await, []);
        }
        let calls = calls(&server).await;
        assert_eq!(
            count(&calls, "chat.postMessage"),
            1,
            "no second post, no line"
        );
        assert_eq!(count(&calls, "chat.update"), 1);
        assert!(ledger.matters.values().next().unwrap().gone);
    }

    #[tokio::test]
    async fn a_matter_that_ended_before_it_was_ever_shown_is_not_announced() {
        let (server, slack) = slack().await;
        let channels = one("C1");
        let to = Channels {
            slack: &slack,
            channels: &channels,
            act: false,
        };
        let mut ledger = Ledger::default();
        draw(&to, &[kept_again()], &mut ledger, now()).await;
        assert!(calls(&server).await.is_empty());
        assert!(ledger.matters.is_empty());
    }

    #[tokio::test]
    async fn every_channel_the_charter_names_gets_the_message() {
        let (server, slack) = slack().await;
        let channels = vec!["C1".to_owned(), "C2".to_owned()];
        let to = Channels {
            slack: &slack,
            channels: &channels,
            act: false,
        };
        let mut ledger = Ledger::default();
        draw(&to, &[unmet()], &mut ledger, now()).await;
        draw(&to, &[unmet()], &mut ledger, now()).await;
        let calls = calls(&server).await;
        let into: Vec<&str> = calls
            .iter()
            .map(|(_, body)| body["channel"].as_str().unwrap())
            .collect();
        assert_eq!(into, ["C1", "C2"]);
    }

    #[tokio::test]
    async fn a_channel_that_refuses_is_named_and_the_others_still_get_theirs() {
        let server = MockServer::start().await;
        Mock::given(path("/chat.postMessage"))
            .respond_with(|request: &Request| {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                if body["channel"] == "C1" {
                    ResponseTemplate::new(200)
                        .set_body_json(json!({ "ok": false, "error": "not_in_channel" }))
                } else {
                    ResponseTemplate::new(200).set_body_json(json!({
                        "ok": true, "channel": "C2", "ts": "1700000000.000009",
                    }))
                }
            })
            .mount(&server)
            .await;
        let slack =
            Slack::new(reqwest::Client::new(), Token::new("xoxb-test"), None).at(&server.uri());
        let channels = vec!["C1".to_owned(), "C2".to_owned()];
        let to = Channels {
            slack: &slack,
            channels: &channels,
            act: false,
        };
        let mut ledger = Ledger::default();
        let troubles = draw(&to, &[unmet()], &mut ledger, now()).await;
        assert_eq!(
            troubles,
            [Trouble {
                channel: "C1".into(),
                why: Refused::NotInChannel
            }]
        );
        assert_eq!(ledger.matters.len(), 1);
        assert!(ledger.matters.keys().next().unwrap().starts_with("C2 "));
    }

    #[tokio::test]
    async fn the_moment_a_matter_was_first_shown_at_does_not_move() {
        let (server, slack) = slack().await;
        let channels = one("C1");
        let to = Channels {
            slack: &slack,
            channels: &channels,
            act: false,
        };
        let mut ledger = Ledger::default();
        draw(&to, &[unmet()], &mut ledger, now()).await;
        let mut later = unmet();
        later.since = "2026-11-20T08:30:00Z".into();
        draw(&to, &[later], &mut ledger, now()).await;
        assert_eq!(count(&calls(&server).await, "chat.update"), 0);
    }

    #[tokio::test]
    async fn a_matter_that_opens_and_ends_again_changes_its_message_and_the_channel_hears_once() {
        let (server, slack) = slack().await;
        let channels = one("C1");
        let to = Channels {
            slack: &slack,
            channels: &channels,
            act: false,
        };
        let mut ledger = Ledger::default();
        draw(&to, &[unmet()], &mut ledger, now()).await;
        for _ in 0..3 {
            draw(&to, &[kept_again()], &mut ledger, now()).await;
            draw(&to, &[unmet()], &mut ledger, now()).await;
        }
        draw(&to, &[kept_again()], &mut ledger, now()).await;
        let calls = calls(&server).await;
        assert_eq!(count(&calls, "chat.update"), 7);
        let lines = calls
            .iter()
            .filter(|(m, body)| m == "chat.postMessage" && !body["thread_ts"].is_null())
            .count();
        assert_eq!(lines, 1);
        let entry = ledger.matters.values().next().unwrap();
        assert_eq!(entry.ended_at.as_deref(), Some(NOW));
    }
}
