// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Slack's Web API, as far as Tenir uses it: who am I, open the socket,
//! post, change, post to one person only, read a thread, and read back a
//! channel's recent messages.
//!
//! A refusal of Slack's becomes a [`Refused`] with a plain reason. When
//! Slack says to wait, the call waits and tries again, a few times. No
//! error carries a token.

use std::fmt;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

/// Where Slack's Web API is.
pub const SLACK: &str = "https://slack.com/api";

/// How many messages of a thread one call asks for.
const PAGE: usize = 200;

/// The most messages of a thread Tenir reads. A longer thread is cut at its
/// start, and [`Thread::cut`] says so.
pub const THREAD_LIMIT: usize = 1000;

/// The most messages of a channel Tenir reads back, newest first.
pub const HISTORY_LIMIT: usize = 1000;

/// A token of the Slack app. It never prints.
#[derive(Clone)]
pub struct Token(String);

impl Token {
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    /// The token itself, for a header. Never for a log.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(…)")
    }
}

/// How long a call waits when Slack says to, and how often.
#[derive(Debug, Clone, Copy)]
pub struct Patience {
    /// How many times a call waits and tries again.
    pub waits: u32,
    /// The longest single wait. A longer one that Slack asks for is cut to
    /// this.
    pub longest: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Self {
            waits: 3,
            longest: Duration::from_secs(30),
        }
    }
}

/// Why Slack did not do what was asked.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("the app is not in that channel; add it there with /invite")]
    NotInChannel,
    #[error("the channel is gone, or it is private and the app was not added to it")]
    ChannelGone,
    #[error("the message is gone")]
    MessageGone,
    #[error("Slack no longer accepts the app's token; install the app again and replace the token")]
    TokenRevoked,
    #[error(
        "the app lacks the permission {needed}; add it in the app's settings and install the app again"
    )]
    MissingScope { needed: String },
    #[error("Slack keeps asking to wait; it last asked for {} s", wait.as_secs())]
    Busy { wait: Duration },
    #[error("Slack refused: {0}")]
    Slack(String),
    #[error("Slack could not be reached: {0}")]
    Unreachable(String),
}

/// The app, as Slack knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Me {
    /// The user that the app posts as, which a mention names.
    pub user_id: String,
    pub team: String,
    pub bot_id: Option<String>,
}

/// A message to post.
#[derive(Debug, Clone, Default)]
pub struct Post<'a> {
    pub channel: &'a str,
    /// The plain form: what a notification shows and a screen reader reads.
    pub text: &'a str,
    pub blocks: Option<&'a Value>,
    /// The thread to answer in.
    pub thread: Option<&'a str>,
    /// With a thread: show the answer in the channel too.
    pub also_in_channel: bool,
    /// What the message carries for Tenir alone, as Slack's metadata: an
    /// `event_type` and an `event_payload`. Nobody reads it in the channel.
    pub metadata: Option<&'a Value>,
}

/// Where a posted message is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Posted {
    pub channel: String,
    pub ts: String,
}

/// One message of a thread.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Said {
    /// The person who wrote it. A message of an app's has none.
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub bot_id: Option<String>,
    #[serde(default)]
    pub text: String,
    pub ts: String,
    /// What the message carries for its app, when it was read with it.
    #[serde(default)]
    pub metadata: Option<Value>,
}

/// A thread, oldest message first.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Thread {
    pub messages: Vec<Said>,
    /// The thread is longer than [`THREAD_LIMIT`], and its start is missing.
    pub cut: bool,
}

/// The Slack app's client.
#[derive(Debug, Clone)]
pub struct Slack {
    http: reqwest::Client,
    base: String,
    bot: Token,
    app: Option<Token>,
    patience: Patience,
}

impl Slack {
    /// A client for the app with this bot token. The app-level token is the
    /// one the socket needs.
    pub fn new(http: reqwest::Client, bot: Token, app: Option<Token>) -> Self {
        Self {
            http,
            base: SLACK.to_owned(),
            bot,
            app,
            patience: Patience::default(),
        }
    }

    /// The same client, for a Slack at another address.
    #[must_use]
    pub fn at(mut self, base: &str) -> Self {
        self.base = base.trim_end_matches('/').to_owned();
        self
    }

    #[must_use]
    pub fn with_patience(mut self, patience: Patience) -> Self {
        self.patience = patience;
        self
    }

    /// Who the app is, by `auth.test`.
    pub async fn who_am_i(&self) -> Result<Me, Refused> {
        let answer = self.json("auth.test", &self.bot, &json!({})).await?;
        Ok(Me {
            user_id: text(&answer, "user_id")?,
            team: text(&answer, "team_id")?,
            bot_id: answer["bot_id"].as_str().map(str::to_owned),
        })
    }

    /// The address of a new socket, by `apps.connections.open`. It is good
    /// for one connection.
    pub async fn open_socket(&self) -> Result<String, Refused> {
        let Some(app) = &self.app else {
            return Err(Refused::Slack(
                "the app-level token is missing, and the socket needs it".into(),
            ));
        };
        let answer = self.json("apps.connections.open", app, &json!({})).await?;
        text(&answer, "url")
    }

    /// Posts a message, by `chat.postMessage`. A host named in it is not
    /// made a link, and links in it are not expanded into previews.
    pub async fn post(&self, post: &Post<'_>) -> Result<Posted, Refused> {
        let mut body = json!({
            "channel": post.channel,
            "text": post.text,
            "parse": "none",
            "unfurl_links": false,
            "unfurl_media": false,
        });
        if let Some(blocks) = post.blocks {
            body["blocks"] = blocks.clone();
        }
        if let Some(thread) = post.thread {
            body["thread_ts"] = json!(thread);
            if post.also_in_channel {
                body["reply_broadcast"] = json!(true);
            }
        }
        if let Some(metadata) = post.metadata {
            body["metadata"] = metadata.clone();
        }
        let answer = self.json("chat.postMessage", &self.bot, &body).await?;
        Ok(Posted {
            channel: text(&answer, "channel")?,
            ts: text(&answer, "ts")?,
        })
    }

    /// Changes a message of the app's own in place, by `chat.update`. A host
    /// named in it is not made a link, which `chat.update` would otherwise do
    /// whatever the message was posted with.
    pub async fn change(
        &self,
        at: &Posted,
        text: &str,
        blocks: Option<&Value>,
    ) -> Result<(), Refused> {
        self.change_with(at, text, blocks, None).await
    }

    /// Changes a message in place as [`Slack::change`] does, and replaces
    /// what it carries for Tenir alone. Without `metadata`, it keeps what it
    /// carried.
    pub async fn change_with(
        &self,
        at: &Posted,
        text: &str,
        blocks: Option<&Value>,
        metadata: Option<&Value>,
    ) -> Result<(), Refused> {
        let mut body = json!({
            "channel": at.channel,
            "ts": at.ts,
            "text": text,
            "parse": "none",
        });
        // An empty list takes the earlier blocks away; leaving the field out
        // would keep them.
        body["blocks"] = blocks.cloned().unwrap_or_else(|| json!([]));
        if let Some(metadata) = metadata {
            body["metadata"] = metadata.clone();
        }
        self.json("chat.update", &self.bot, &body).await.map(|_| ())
    }

    /// Posts a message that only one person in the channel sees, by
    /// `chat.postEphemeral`.
    pub async fn tell_one(
        &self,
        channel: &str,
        user: &str,
        thread: Option<&str>,
        text: &str,
        blocks: Option<&Value>,
    ) -> Result<(), Refused> {
        let mut body = json!({
            "channel": channel,
            "user": user,
            "text": text,
            "parse": "none",
        });
        if let Some(blocks) = blocks {
            body["blocks"] = blocks.clone();
        }
        if let Some(thread) = thread {
            body["thread_ts"] = json!(thread);
        }
        self.json("chat.postEphemeral", &self.bot, &body)
            .await
            .map(|_| ())
    }

    /// Reads a thread, by `conversations.replies`: its first message and
    /// every answer, oldest first.
    pub async fn thread(&self, channel: &str, ts: &str) -> Result<Thread, Refused> {
        let mut thread = Thread::default();
        let mut cursor = String::new();
        loop {
            let limit = PAGE.to_string();
            let mut form = vec![("channel", channel), ("ts", ts), ("limit", limit.as_str())];
            if !cursor.is_empty() {
                form.push(("cursor", cursor.as_str()));
            }
            let answer = self.form("conversations.replies", &self.bot, &form).await?;
            let page: Vec<Said> =
                serde_json::from_value(answer["messages"].clone()).map_err(|e| {
                    Refused::Unreachable(format!("Slack's thread was not understood: {e}"))
                })?;
            thread.messages.extend(page);
            cursor = answer["response_metadata"]["next_cursor"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if cursor.is_empty() {
                break;
            }
            if thread.messages.len() >= THREAD_LIMIT {
                thread.cut = true;
                break;
            }
        }
        if thread.messages.len() > THREAD_LIMIT {
            let extra = thread.messages.len() - THREAD_LIMIT;
            thread.messages.drain(..extra);
            thread.cut = true;
        }
        Ok(thread)
    }

    /// Reads back a channel's messages since `oldest`, a Unix time in
    /// seconds, by `conversations.history`, with what each carries for its
    /// app: newest first, and at most [`HISTORY_LIMIT`] of them. Answers in
    /// threads are not among them.
    pub async fn history(&self, channel: &str, oldest: i64) -> Result<Vec<Said>, Refused> {
        let mut said: Vec<Said> = Vec::new();
        let mut cursor = String::new();
        let oldest = oldest.to_string();
        let limit = PAGE.to_string();
        loop {
            let mut form = vec![
                ("channel", channel),
                ("oldest", oldest.as_str()),
                ("limit", limit.as_str()),
                ("include_all_metadata", "true"),
            ];
            if !cursor.is_empty() {
                form.push(("cursor", cursor.as_str()));
            }
            let answer = self.form("conversations.history", &self.bot, &form).await?;
            let page: Vec<Said> =
                serde_json::from_value(answer["messages"].clone()).map_err(|e| {
                    Refused::Unreachable(format!("Slack's history was not understood: {e}"))
                })?;
            said.extend(page);
            cursor = answer["response_metadata"]["next_cursor"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if cursor.is_empty() || said.len() >= HISTORY_LIMIT {
                break;
            }
        }
        said.truncate(HISTORY_LIMIT);
        Ok(said)
    }

    async fn json(&self, method: &str, token: &Token, body: &Value) -> Result<Value, Refused> {
        self.send(|| {
            self.http
                .post(format!("{}/{method}", self.base))
                .bearer_auth(&token.0)
                .json(body)
        })
        .await
    }

    async fn form(
        &self,
        method: &str,
        token: &Token,
        form: &[(&str, &str)],
    ) -> Result<Value, Refused> {
        self.send(|| {
            self.http
                .post(format!("{}/{method}", self.base))
                .bearer_auth(&token.0)
                .form(form)
        })
        .await
    }

    /// Sends a call, and again after each wait Slack asks for, until the
    /// patience runs out.
    async fn send(&self, request: impl Fn() -> reqwest::RequestBuilder) -> Result<Value, Refused> {
        let mut waited = 0;
        loop {
            let wait = match self.once(request()).await {
                Err(Refused::Busy { wait }) => wait,
                other => return other,
            };
            if waited == self.patience.waits {
                return Err(Refused::Busy { wait });
            }
            waited += 1;
            tokio::time::sleep(wait.min(self.patience.longest)).await;
        }
    }

    async fn once(&self, request: reqwest::RequestBuilder) -> Result<Value, Refused> {
        // The error of a failed call names the address and never a header,
        // so no token is in it.
        let answer = request
            .send()
            .await
            .map_err(|e| Refused::Unreachable(e.without_url().to_string()))?;
        let status = answer.status();
        let wait = answer
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(Duration::from_secs(1), Duration::from_secs);
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(Refused::Busy { wait });
        }
        if !status.is_success() {
            return Err(Refused::Unreachable(format!("it answered {status}")));
        }
        let body: Value = answer.json().await.map_err(|e| {
            Refused::Unreachable(format!(
                "its answer was not understood: {}",
                e.without_url()
            ))
        })?;
        if body["ok"].as_bool() == Some(true) {
            return Ok(body);
        }
        Err(match body["error"].as_str().unwrap_or("no reason given") {
            "ratelimited" | "rate_limited" => Refused::Busy { wait },
            "not_in_channel" => Refused::NotInChannel,
            "channel_not_found" | "is_archived" => Refused::ChannelGone,
            "message_not_found" | "thread_not_found" | "cant_update_message" => {
                Refused::MessageGone
            }
            "invalid_auth" | "not_authed" | "token_revoked" | "token_expired"
            | "account_inactive" => Refused::TokenRevoked,
            "missing_scope" => Refused::MissingScope {
                needed: body["needed"]
                    .as_str()
                    .unwrap_or("it did not name")
                    .to_owned(),
            },
            other => Refused::Slack(other.to_owned()),
        })
    }
}

fn text(answer: &Value, field: &str) -> Result<String, Refused> {
    answer[field]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Refused::Unreachable(format!("Slack's answer has no {field}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_partial_json, body_string_contains, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const BOT: &str = "xoxb-test-bot-token";
    const APP: &str = "xapp-test-app-token";

    async fn slack() -> (MockServer, Slack) {
        let server = MockServer::start().await;
        let client = Slack::new(
            reqwest::Client::new(),
            Token::new(BOT),
            Some(Token::new(APP)),
        )
        .at(&server.uri())
        .with_patience(Patience {
            waits: 2,
            longest: Duration::from_millis(5),
        });
        (server, client)
    }

    fn ok(body: Value) -> ResponseTemplate {
        let mut body = body;
        body["ok"] = json!(true);
        ResponseTemplate::new(200).set_body_json(body)
    }

    fn refused(error: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({ "ok": false, "error": error }))
    }

    #[tokio::test]
    async fn the_app_asks_who_it_is_with_its_bot_token() {
        let (server, slack) = slack().await;
        Mock::given(method("POST"))
            .and(path("/auth.test"))
            .and(header("authorization", format!("Bearer {BOT}").as_str()))
            .respond_with(ok(
                json!({ "user_id": "U1", "team_id": "T1", "bot_id": "B1" }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let me = slack.who_am_i().await.unwrap();
        assert_eq!(
            me,
            Me {
                user_id: "U1".into(),
                team: "T1".into(),
                bot_id: Some("B1".into())
            }
        );
    }

    #[tokio::test]
    async fn the_socket_is_opened_with_the_app_level_token() {
        let (server, slack) = slack().await;
        Mock::given(method("POST"))
            .and(path("/apps.connections.open"))
            .and(header("authorization", format!("Bearer {APP}").as_str()))
            .respond_with(ok(json!({ "url": "wss://example.test/link" })))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(
            slack.open_socket().await.unwrap(),
            "wss://example.test/link"
        );
    }

    #[tokio::test]
    async fn without_an_app_level_token_no_socket_is_asked_for() {
        let server = MockServer::start().await;
        let slack = Slack::new(reqwest::Client::new(), Token::new(BOT), None).at(&server.uri());
        assert!(matches!(slack.open_socket().await, Err(Refused::Slack(_))));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_post_carries_its_plain_form_its_blocks_no_links_and_no_previews() {
        let (server, slack) = slack().await;
        Mock::given(method("POST"))
            .and(path("/chat.postMessage"))
            .and(header("authorization", format!("Bearer {BOT}").as_str()))
            .and(body_partial_json(json!({
                "channel": "C1",
                "text": "growth/notes is unmet",
                "blocks": [{ "type": "section" }],
                "parse": "none",
                "unfurl_links": false,
                "unfurl_media": false,
            })))
            .respond_with(ok(json!({ "channel": "C1", "ts": "1700000000.000100" })))
            .expect(1)
            .mount(&server)
            .await;
        let blocks = json!([{ "type": "section" }]);
        let posted = slack
            .post(&Post {
                channel: "C1",
                text: "growth/notes is unmet",
                blocks: Some(&blocks),
                ..Post::default()
            })
            .await
            .unwrap();
        assert_eq!(posted.ts, "1700000000.000100");
        let sent: Value =
            serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
        assert!(sent.get("thread_ts").is_none(), "{sent}");
        assert!(sent.get("reply_broadcast").is_none(), "{sent}");
    }

    #[tokio::test]
    async fn an_answer_in_a_thread_can_show_in_the_channel_too() {
        let (server, slack) = slack().await;
        Mock::given(path("/chat.postMessage"))
            .and(body_partial_json(json!({
                "thread_ts": "1700000000.000100",
                "reply_broadcast": true,
            })))
            .respond_with(ok(json!({ "channel": "C1", "ts": "1700000001.000200" })))
            .expect(1)
            .mount(&server)
            .await;
        slack
            .post(&Post {
                channel: "C1",
                text: "growth/notes is kept again.",
                thread: Some("1700000000.000100"),
                also_in_channel: true,
                ..Post::default()
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_change_replaces_the_text_and_the_blocks_of_one_message() {
        let (server, slack) = slack().await;
        Mock::given(path("/chat.update"))
            .and(body_partial_json(json!({
                "channel": "C1",
                "ts": "1700000000.000100",
                "text": "kept again",
                "blocks": [],
                "parse": "none",
            })))
            .respond_with(ok(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        let at = Posted {
            channel: "C1".into(),
            ts: "1700000000.000100".into(),
        };
        slack.change(&at, "kept again", None).await.unwrap();
    }

    #[tokio::test]
    async fn a_message_for_one_person_names_that_person() {
        let (server, slack) = slack().await;
        Mock::given(path("/chat.postEphemeral"))
            .and(body_partial_json(json!({
                "channel": "C1",
                "user": "U7",
                "thread_ts": "1700000000.000100",
                "text": "This decision belongs to ops.",
                "parse": "none",
            })))
            .respond_with(ok(json!({ "message_ts": "1700000002.000300" })))
            .expect(1)
            .mount(&server)
            .await;
        slack
            .tell_one(
                "C1",
                "U7",
                Some("1700000000.000100"),
                "This decision belongs to ops.",
                None,
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_thread_is_read_page_by_page_oldest_first() {
        let (server, slack) = slack().await;
        Mock::given(path("/conversations.replies"))
            .and(header("content-type", "application/x-www-form-urlencoded"))
            .and(body_string_contains("cursor=next"))
            .respond_with(ok(json!({
                "messages": [{ "user": "U2", "text": "and what does it cost?", "ts": "3" }],
                "response_metadata": { "next_cursor": "" },
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/conversations.replies"))
            .and(body_string_contains("channel=C1"))
            .and(body_string_contains("ts=1"))
            .respond_with(ok(json!({
                "messages": [
                    { "user": "U2", "text": "<@U1> why did it fail?", "ts": "1" },
                    { "bot_id": "B1", "text": "Its run called a host.", "ts": "2" },
                ],
                "has_more": true,
                "response_metadata": { "next_cursor": "next" },
            })))
            .expect(1)
            .mount(&server)
            .await;
        let thread = slack.thread("C1", "1").await.unwrap();
        let said: Vec<&str> = thread.messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(
            said,
            [
                "<@U1> why did it fail?",
                "Its run called a host.",
                "and what does it cost?"
            ]
        );
        assert_eq!(thread.messages[1].user, None);
        assert!(!thread.cut);
    }

    #[tokio::test]
    async fn a_channel_is_read_back_with_what_each_message_carries_for_tenir() {
        let (server, slack) = slack().await;
        Mock::given(path("/conversations.history"))
            .and(body_string_contains("cursor=next"))
            .respond_with(ok(json!({
                "messages": [{ "bot_id": "B1", "text": "older", "ts": "1" }],
                "response_metadata": { "next_cursor": "" },
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/conversations.history"))
            .and(body_string_contains("channel=C1"))
            .and(body_string_contains("oldest=1700000000"))
            .and(body_string_contains("include_all_metadata=true"))
            .respond_with(ok(json!({
                "messages": [
                    {
                        "bot_id": "B1", "text": "growth/notes is unmet", "ts": "3",
                        "metadata": { "event_type": "tenir_matter", "event_payload": { "key": "k" } },
                    },
                    { "user": "U2", "text": "anyone?", "ts": "2" },
                ],
                "has_more": true,
                "response_metadata": { "next_cursor": "next" },
            })))
            .expect(1)
            .mount(&server)
            .await;
        let said = slack.history("C1", 1_700_000_000).await.unwrap();
        let ts: Vec<&str> = said.iter().map(|m| m.ts.as_str()).collect();
        assert_eq!(ts, ["3", "2", "1"]);
        assert_eq!(
            said[0].metadata.as_ref().unwrap()["event_payload"]["key"],
            "k"
        );
        assert_eq!(said[1].metadata, None);
    }

    #[tokio::test]
    async fn a_post_and_a_change_can_carry_metadata_for_tenir() {
        let (server, slack) = slack().await;
        let card = json!({ "event_type": "tenir_matter", "event_payload": { "key": "k" } });
        Mock::given(path("/chat.postMessage"))
            .and(body_partial_json(json!({ "metadata": card })))
            .respond_with(ok(json!({ "channel": "C1", "ts": "1700000001.000200" })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/chat.update"))
            .and(body_partial_json(json!({ "metadata": card })))
            .respond_with(ok(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        let at = slack
            .post(&Post {
                channel: "C1",
                text: "growth/notes is unmet",
                metadata: Some(&card),
                ..Post::default()
            })
            .await
            .unwrap();
        slack
            .change_with(&at, "growth/notes is kept again", None, Some(&card))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn each_refusal_of_slack_s_has_its_plain_reason() {
        for (error, expected) in [
            ("not_in_channel", Refused::NotInChannel),
            ("channel_not_found", Refused::ChannelGone),
            ("is_archived", Refused::ChannelGone),
            ("message_not_found", Refused::MessageGone),
            ("token_revoked", Refused::TokenRevoked),
            ("invalid_auth", Refused::TokenRevoked),
            ("something_new", Refused::Slack("something_new".into())),
        ] {
            let (server, slack) = slack().await;
            Mock::given(path("/chat.postMessage"))
                .respond_with(refused(error))
                .mount(&server)
                .await;
            let got = slack
                .post(&Post {
                    channel: "C1",
                    text: "x",
                    ..Post::default()
                })
                .await
                .unwrap_err();
            assert_eq!(got, expected, "{error}");
        }
    }

    #[tokio::test]
    async fn a_missing_permission_is_named() {
        let (server, slack) = slack().await;
        Mock::given(path("/conversations.replies"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ok": false,
                "error": "missing_scope",
                "needed": "channels:history",
            })))
            .mount(&server)
            .await;
        let got = slack.thread("C1", "1").await.unwrap_err();
        assert_eq!(
            got,
            Refused::MissingScope {
                needed: "channels:history".into()
            }
        );
        assert!(got.to_string().contains("channels:history"), "{got}");
    }

    #[tokio::test]
    async fn when_slack_says_to_wait_the_call_waits_and_tries_again() {
        let (server, slack) = slack().await;
        Mock::given(path("/chat.update"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "7"))
            .up_to_n_times(2)
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(path("/chat.update"))
            .respond_with(ok(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        let at = Posted {
            channel: "C1".into(),
            ts: "1".into(),
        };
        slack.change(&at, "x", None).await.unwrap();
    }

    #[tokio::test]
    async fn a_call_gives_up_when_slack_keeps_saying_to_wait() {
        let (server, slack) = slack().await;
        Mock::given(path("/chat.update"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "7"))
            .expect(3)
            .mount(&server)
            .await;
        let at = Posted {
            channel: "C1".into(),
            ts: "1".into(),
        };
        assert_eq!(
            slack.change(&at, "x", None).await,
            Err(Refused::Busy {
                wait: Duration::from_secs(7)
            })
        );
    }

    #[tokio::test]
    async fn no_error_and_no_debug_form_carries_a_token() {
        let (server, slack) = slack().await;
        Mock::given(path("/auth.test"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let failed = slack.who_am_i().await.unwrap_err();
        let gone = Slack::new(
            reqwest::Client::new(),
            Token::new(BOT),
            Some(Token::new(APP)),
        )
        .at("http://127.0.0.1:1")
        .who_am_i()
        .await
        .unwrap_err();
        for shown in [
            failed.to_string(),
            format!("{failed:?}"),
            gone.to_string(),
            format!("{gone:?}"),
            format!("{slack:?}"),
        ] {
            assert!(!shown.contains(BOT), "{shown}");
            assert!(!shown.contains(APP), "{shown}");
        }
    }
}
