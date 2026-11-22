// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What Slack sends through the socket, as far as Tenir takes it: a mention
//! of Tenir, and a click on a button of one of its messages. Everything
//! else is acknowledged and dropped.

use serde_json::Value;

/// One delivery of Slack's through the socket.
#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    /// What the acknowledgement names.
    pub id: String,
    /// `events_api` or `interactive`.
    pub kind: String,
    pub payload: Value,
}

/// Something a person did that Tenir answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Mention(Mention),
    Click(Click),
}

/// A message that mentions Tenir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mention {
    pub channel: String,
    /// The person who wrote it, by Slack's id.
    pub user: String,
    /// The message as Slack holds it, with the mention still in it.
    pub text: String,
    pub ts: String,
    /// The thread the message is in. A message that starts a thread has
    /// none, and its own `ts` is the thread's.
    pub thread: Option<String>,
}

impl Mention {
    /// The thread to read and to answer in.
    pub fn thread_ts(&self) -> &str {
        self.thread.as_deref().unwrap_or(&self.ts)
    }
}

/// A click on a button of one of Tenir's messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Click {
    pub channel: String,
    /// The person who clicked, by Slack's id.
    pub user: String,
    /// Which button, as the message named it.
    pub action: String,
    pub value: String,
    /// The message the button is on.
    pub message_ts: String,
    pub thread: Option<String>,
    trigger: String,
}

impl Click {
    /// A click as a test makes it up.
    #[cfg(test)]
    pub(crate) fn for_tests(
        channel: &str,
        user: &str,
        action: &str,
        value: &str,
        message_ts: &str,
    ) -> Self {
        Self {
            channel: channel.into(),
            user: user.into(),
            action: action.into(),
            value: value.into(),
            message_ts: message_ts.into(),
            thread: None,
            trigger: format!("trigger-{message_ts}-{action}"),
        }
    }
}

impl Event {
    /// What makes this the same event when Slack delivers it a second time.
    pub fn key(&self) -> String {
        match self {
            Event::Mention(m) => format!("mention {} {}", m.channel, m.ts),
            Event::Click(c) => format!("click {} {} {}", c.trigger, c.action, c.value),
        }
    }
}

/// The events in an envelope: at most one mention, or one click for each
/// button pressed. A message of an app's own, an edit, and every kind of
/// event Tenir did not ask for give nothing.
pub fn read(envelope: &Envelope) -> Vec<Event> {
    match envelope.kind.as_str() {
        "events_api" => mention(&envelope.payload).into_iter().collect(),
        "interactive" => clicks(&envelope.payload),
        _ => Vec::new(),
    }
}

fn mention(payload: &Value) -> Option<Event> {
    if payload["type"].as_str() != Some("event_callback") {
        return None;
    }
    let event = &payload["event"];
    if event["type"].as_str() != Some("app_mention") {
        return None;
    }
    // A mention by an app could start a conversation between two programs,
    // and an edit would be answered a second time.
    if !event["bot_id"].is_null() || !event["subtype"].is_null() {
        return None;
    }
    Some(Event::Mention(Mention {
        channel: owned(&event["channel"])?,
        user: owned(&event["user"])?,
        text: owned(&event["text"])?,
        ts: owned(&event["ts"])?,
        thread: owned(&event["thread_ts"]),
    }))
}

fn clicks(payload: &Value) -> Vec<Event> {
    if payload["type"].as_str() != Some("block_actions") {
        return Vec::new();
    }
    let (Some(channel), Some(user), Some(message_ts), Some(trigger)) = (
        owned(&payload["channel"]["id"]),
        owned(&payload["user"]["id"]),
        owned(&payload["message"]["ts"]),
        owned(&payload["trigger_id"]),
    ) else {
        return Vec::new();
    };
    let thread = owned(&payload["message"]["thread_ts"]);
    payload["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|action| {
            Some(Event::Click(Click {
                channel: channel.clone(),
                user: user.clone(),
                action: owned(&action["action_id"])?,
                value: owned(&action["value"]).unwrap_or_default(),
                message_ts: message_ts.clone(),
                thread: thread.clone(),
                trigger: trigger.clone(),
            }))
        })
        .collect()
}

fn owned(value: &Value) -> Option<String> {
    value.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn envelope(kind: &str, payload: Value) -> Envelope {
        Envelope {
            id: "e-1".into(),
            kind: kind.into(),
            payload,
        }
    }

    fn mentioned(event: Value) -> Envelope {
        envelope(
            "events_api",
            json!({ "type": "event_callback", "event_id": "Ev1", "event": event }),
        )
    }

    #[test]
    fn a_mention_at_the_top_of_a_channel_starts_its_own_thread() {
        let events = read(&mentioned(json!({
            "type": "app_mention", "user": "U2", "channel": "C1",
            "text": "<@U1> why did it fail?", "ts": "1700000000.000100",
        })));
        let [Event::Mention(mention)] = events.as_slice() else {
            panic!("{events:?}");
        };
        assert_eq!(mention.user, "U2");
        assert_eq!(mention.thread, None);
        assert_eq!(mention.thread_ts(), "1700000000.000100");
    }

    #[test]
    fn a_mention_in_a_thread_names_the_thread() {
        let events = read(&mentioned(json!({
            "type": "app_mention", "user": "U2", "channel": "C1",
            "text": "<@U1> and what does it cost?",
            "ts": "1700000009.000900", "thread_ts": "1700000000.000100",
        })));
        let [Event::Mention(mention)] = events.as_slice() else {
            panic!("{events:?}");
        };
        assert_eq!(mention.thread_ts(), "1700000000.000100");
    }

    #[test]
    fn a_mention_by_an_app_and_an_edit_give_nothing() {
        for extra in [
            json!({ "bot_id": "B9" }),
            json!({ "subtype": "message_changed" }),
        ] {
            let mut event = json!({
                "type": "app_mention", "user": "U2", "channel": "C1",
                "text": "<@U1> hello", "ts": "1",
            });
            for (key, value) in extra.as_object().unwrap() {
                event[key] = value.clone();
            }
            assert!(read(&mentioned(event)).is_empty());
        }
    }

    #[test]
    fn an_event_tenir_did_not_ask_for_gives_nothing() {
        let other = mentioned(json!({
            "type": "message", "user": "U2", "channel": "C1", "text": "lunch?", "ts": "1",
        }));
        assert!(read(&other).is_empty());
        assert!(read(&envelope("slash_commands", json!({ "command": "/x" }))).is_empty());
    }

    #[test]
    fn a_click_names_the_button_the_person_and_the_message() {
        let events = read(&envelope(
            "interactive",
            json!({
                "type": "block_actions", "trigger_id": "t-1",
                "user": { "id": "U7" }, "channel": { "id": "C1" },
                "message": { "ts": "1700000000.000100" },
                "actions": [{ "action_id": "decide", "value": "d-1 allow-host" }],
            }),
        ));
        let [Event::Click(click)] = events.as_slice() else {
            panic!("{events:?}");
        };
        assert_eq!(
            (
                click.user.as_str(),
                click.action.as_str(),
                click.value.as_str()
            ),
            ("U7", "decide", "d-1 allow-host")
        );
        assert_eq!(click.message_ts, "1700000000.000100");
    }

    #[test]
    fn the_same_event_delivered_twice_has_the_same_key() {
        let first = read(&mentioned(json!({
            "type": "app_mention", "user": "U2", "channel": "C1", "text": "<@U1> hi", "ts": "5",
        })));
        let mut again = mentioned(json!({
            "type": "app_mention", "user": "U2", "channel": "C1", "text": "<@U1> hi", "ts": "5",
        }));
        again.id = "e-2".into();
        assert_eq!(first[0].key(), read(&again)[0].key());
    }
}
