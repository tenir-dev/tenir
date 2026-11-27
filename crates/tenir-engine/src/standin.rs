// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A stand-in for Anthropic's Messages API, for tests: it streams the turns
//! of a script, picking each by how many answers of the model's the
//! conversation already holds, and keeps every request it received. Like a
//! model, it calls no tool where it is offered none: it gives the script's
//! next text instead.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

/// One turn of the stand-in model.
#[derive(Debug, Clone)]
pub enum Turn {
    /// A call of a tool, with its input.
    Tool { name: String, input: Value },
    /// A text answer.
    Text(String),
}

/// The script and what was received.
#[derive(Debug, Clone, Default)]
pub struct Script {
    pub turns: Vec<Turn>,
    pub requests: Arc<Mutex<Vec<Value>>>,
}

fn event(kind: &str, data: &Value) -> String {
    format!("event: {kind}\ndata: {data}\n\n")
}

impl Script {
    /// The stream that answers one request: the turn its conversation is at.
    pub fn answer(&self, request: &Value) -> String {
        let answered = request["messages"]
            .as_array()
            .map_or(0, |m| m.iter().filter(|m| m["role"] == "assistant").count());
        self.requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(request.clone());
        let offered = request["tools"].as_array().is_some_and(|t| !t.is_empty());
        let text = || {
            self.turns
                .iter()
                .skip(answered)
                .chain(self.turns.iter().rev())
                .find(|t| matches!(t, Turn::Text(_)))
        };
        let turn = match self.turns.get(answered).or(self.turns.last()) {
            Some(Turn::Tool { .. }) if !offered => text(),
            turn => turn,
        }
        .cloned()
        .unwrap_or(Turn::Text(String::new()));
        let model = request["model"].as_str().unwrap_or("claude-standin");
        let mut out = event(
            "message_start",
            &json!({ "type": "message_start", "message": {
                "id": format!("msg_{answered}"), "type": "message", "role": "assistant",
                "model": model, "content": [], "stop_reason": null, "stop_sequence": null,
                "usage": { "input_tokens": 10, "output_tokens": 1 } } }),
        );
        let stop = match turn {
            Turn::Tool { name, input } => {
                out += &event(
                    "content_block_start",
                    &json!({ "type": "content_block_start", "index": 0, "content_block": {
                        "type": "tool_use", "id": format!("toolu_{answered}"), "name": name, "input": {} } }),
                );
                out += &event(
                    "content_block_delta",
                    &json!({ "type": "content_block_delta", "index": 0, "delta": {
                        "type": "input_json_delta", "partial_json": input.to_string() } }),
                );
                "tool_use"
            }
            Turn::Text(text) => {
                out += &event(
                    "content_block_start",
                    &json!({ "type": "content_block_start", "index": 0,
                             "content_block": { "type": "text", "text": "" } }),
                );
                out += &event(
                    "content_block_delta",
                    &json!({ "type": "content_block_delta", "index": 0,
                             "delta": { "type": "text_delta", "text": text } }),
                );
                "end_turn"
            }
        };
        out += &event(
            "content_block_stop",
            &json!({ "type": "content_block_stop", "index": 0 }),
        );
        out += &event(
            "message_delta",
            &json!({ "type": "message_delta", "delta": { "stop_reason": stop, "stop_sequence": null },
                     "usage": { "output_tokens": 5 } }),
        );
        out + &event("message_stop", &json!({ "type": "message_stop" }))
    }
}
