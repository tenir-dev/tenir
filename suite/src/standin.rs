// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A stand-in for a model behind OpenAI's API, for the engine's acceptance.
//! It answers every job with a document of the job's shape, made from the
//! evidence the job's tool gave, and keeps every request, so that the suite
//! can show that no planted secret reached the model and that every job
//! stayed inside its limits. It picks its turn: first a
//! call to `get_evidence`, then the answer.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::response::IntoResponse;
use axum::routing::post;
use serde_json::{Value, json};
use tenir_engine::Engine;

/// The engine the scenarios' keepers get, when the engine's acceptance runs:
/// the one started last, so that each scenario reads its own requests.
static ENGINE: Mutex<Option<Arc<dyn Engine>>> = Mutex::new(None);

pub fn engine() -> Option<Arc<dyn Engine>> {
    ENGINE.lock().expect("the engine").clone()
}

#[derive(Clone, Default)]
pub struct Requests(pub Arc<Mutex<Vec<Value>>>);

fn chunk(delta: Value, finish: Option<&str>) -> String {
    let mut chunk = json!({
        "id": "chatcmpl-standin", "object": "chat.completion.chunk", "created": 1,
        "model": "standin-model",
        "choices": [{ "index": 0, "delta": delta, "logprobs": null, "finish_reason": finish }],
    });
    if finish.is_some() {
        chunk["usage"] =
            json!({ "prompt_tokens": 10, "completion_tokens": 10, "total_tokens": 20 });
    }
    format!("data: {chunk}\n\n")
}

/// The job's evidence, from the tool's answer in the conversation.
fn evidence(messages: &[Value]) -> Value {
    messages
        .iter()
        .rev()
        .find(|m| m["role"] == "tool")
        .and_then(|m| m["content"].as_str())
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .map(|v| v.get("response").cloned().unwrap_or(v))
        .unwrap_or_default()
}

/// A document of the job's shape, from its evidence.
fn answer(evidence: &Value) -> Value {
    match evidence["job"].as_str().unwrap_or_default() {
        "draft" => json!({
            "promise": format!("{} runs as a task, as its trial showed.", evidence["workload"].as_str().unwrap_or("it")),
            "questions": ["Should it run on a schedule?"],
        }),
        "explain" => json!({
            "cause": evidence["diagnosis"].as_str().unwrap_or("Its run did not keep its promise.").to_owned(),
            "explanation": evidence["failedChecks"][0].as_str().unwrap_or("The run failed.").to_owned(),
        }),
        "wordDecision" => json!({
            "question": evidence["conflict"],
            "options": evidence["options"],
        }),
        "proposePatch" => {
            let text = evidence["files"][0][1].as_str().unwrap_or_default();
            let field = |key: &str| {
                text.lines()
                    .find_map(|l| l.trim_start().strip_prefix(key))
                    .unwrap_or_default()
                    .trim()
                    .to_owned()
            };
            json!({
                "target": format!("{}/{}/{}", evidence["component"].as_str().unwrap_or_default(), field("kind:"), field("name:")),
                "reason": "The stand-in marks the object for ops to look at.",
                "patch": [{ "op": "add", "path": "/metadata/annotations", "value": "{\"tenir.dev/engine\": \"suite\"}" }],
            })
        }
        _ => json!({}),
    }
}

async fn completions(State(requests): State<Requests>, body: String) -> impl IntoResponse {
    let request: Value = serde_json::from_str(&body).unwrap_or_default();
    let messages = request["messages"].as_array().cloned().unwrap_or_default();
    let answered = messages.iter().filter(|m| m["role"] == "assistant").count();
    requests.0.lock().expect("the requests").push(request);
    let events = if answered == 0 {
        chunk(
            json!({ "role": "assistant", "content": null, "tool_calls": [{
                "index": 0, "id": "call_1", "type": "function",
                "function": { "name": "get_evidence", "arguments": "{}" } }] }),
            None,
        ) + &chunk(json!({}), Some("tool_calls"))
    } else {
        let text = answer(&evidence(&messages)).to_string();
        chunk(json!({ "role": "assistant", "content": text }), None)
            + &chunk(json!({}), Some("stop"))
    };
    (
        [("content-type", "text/event-stream")],
        events + "data: [DONE]\n\n",
    )
}

/// Starts the stand-in on this machine and makes the scenarios' keepers use
/// an engine on it; gives what it was asked.
pub async fn start() -> anyhow::Result<Requests> {
    let requests = Requests::default();
    let app = Router::new()
        .route("/v1/chat/completions", post(completions))
        .with_state(requests.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    let engine = tenir_engine::adk::Adk::openai("sk-dummy-tenir", &url, "standin-model")
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    *ENGINE.lock().expect("the engine") = Some(Arc::new(engine));
    println!("  the engine runs on a stand-in at {url}");
    Ok(requests)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_keepers_get_the_engine_started_last() {
        start().await.unwrap();
        let first = engine().unwrap();
        start().await.unwrap();
        assert!(!Arc::ptr_eq(&first, &engine().unwrap()));
    }
}
