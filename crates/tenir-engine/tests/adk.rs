// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Each job against a stand-in for OpenAI's API, with canned evidence. The
//! stand-in answers from a script, picking its turn by the number of
//! assistant messages already in the conversation:
//! first a call to `get_evidence`, then the answers. The same tests against
//! OpenAI wait for a real key.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tenir_engine::adk::{Adk, CORRECTIONS};
use tenir_engine::jobs::*;
use tenir_engine::{Engine, Error, Job, Limits, Output};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const KEY: &str = "sk-dummy-tenir";

#[derive(Clone)]
enum Turn {
    Tool,
    Text(String),
}

#[derive(Clone)]
struct Script {
    turns: Vec<Turn>,
    requests: Arc<Mutex<Vec<Value>>>,
}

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

impl Respond for Script {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let answered = body["messages"]
            .as_array()
            .map_or(0, |m| m.iter().filter(|m| m["role"] == "assistant").count());
        self.requests.lock().unwrap().push(body);
        let turn = self
            .turns
            .get(answered)
            .or(self.turns.last())
            .cloned()
            .unwrap_or(Turn::Text(String::new()));
        let events = match turn {
            Turn::Tool => {
                chunk(
                    json!({ "role": "assistant", "content": null, "tool_calls": [{
                        "index": 0, "id": "call_1", "type": "function",
                        "function": { "name": "get_evidence", "arguments": "{}" } }] }),
                    None,
                ) + &chunk(json!({}), Some("tool_calls"))
            }
            Turn::Text(text) => {
                chunk(json!({ "role": "assistant", "content": text }), None)
                    + &chunk(json!({}), Some("stop"))
            }
        };
        ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(events + "data: [DONE]\n\n")
    }
}

async fn standin(turns: Vec<Turn>) -> (MockServer, Arc<Mutex<Vec<Value>>>) {
    let server = MockServer::start().await;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let script = Script {
        turns,
        requests: requests.clone(),
    };
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(script)
        .mount(&server)
        .await;
    (server, requests)
}

/// A planted secret in the evidence, which no request may carry.
/// A made-up token, written backwards so that no scanner takes the source
/// for a leak.
fn planted() -> String {
    "4eU2aY0gP5fJ7dH3cK9bV1xT6sN2wL4qZm8R_phg"
        .chars()
        .rev()
        .collect()
}

fn jobs() -> Vec<(Job, String)> {
    let planted = planted();
    vec![
        (
            Job::Draft(DraftInput {
                workload: "growth/echo".into(),
                image: "localhost:5001/tenir/samples/echo@sha256:c0a0bfd80fc42292104d02ec59121b7857920756f3c5be5f04ed5373118125e3".into(),
                command: vec!["/usr/local/bin/agent".into()],
                env_names: vec!["PATH".into()],
                labels: vec![("dev.tenir.pass".into(), "2 of 2".into())],
                trial: Some(Trial {
                    exit_code: Some(0),
                    ready_after_seconds: Some(1.2),
                    ran_for_seconds: Some(0.4),
                    cpu_seconds: Some(0.1),
                    peak_memory_bytes: 4_194_304,
                    refused_hosts: Vec::new(),
                }),
                readme: Some(format!("Echo prints its goal. Deploy with token {planted}.")),
            }),
            json!({ "promise": "echo prints the goal it is given and exits within a second, reaching nothing.",
                    "questions": ["Should it run on a schedule?"] })
            .to_string(),
        ),
        (
            Job::Explain(ExplainInput {
                workload: "growth/memhog".into(),
                failed_checks: vec!["it was killed at its 256 MiB limit".into()],
                task_state: vec![format!("log: export GITHUB_TOKEN={planted}")],
                platform_state: Vec::new(),
                recent_changes: Vec::new(),
                diagnosis: Some("nothing else fails".into()),
            }),
            json!({ "cause": "memhog holds more memory than its limit.",
                    "explanation": "Each run builds a 400 MB string and is killed at 256 MiB." })
            .to_string(),
        ),
        (
            Job::WordDecision(DecisionInput {
                owner: "ops".into(),
                conflict: format!("nosy calls example.com with {planted}"),
                options: vec![
                    ComputedOption { id: "allow-host".into(), summary: "Add example.com.".into(), cost: "Every growth workload may reach it.".into() },
                    ComputedOption { id: "refuse".into(), summary: "Keep the reach.".into(), cost: "The run keeps failing.".into() },
                ],
                fallback: "Runs continue, and calls to example.com are refused.".into(),
            }),
            json!({ "question": "nosy calls example.com, which growth may not reach. Allow it?",
                    "options": [
                      { "id": "allow-host", "summary": "Let growth reach example.com.", "cost": "Every growth workload can." },
                      { "id": "refuse", "summary": "Keep growth's reach.", "cost": "nosy keeps failing." } ] })
            .to_string(),
        ),
        (
            Job::ProposePatch(PatchInput {
                cluster: "lab".into(),
                component: "ax".into(),
                step: "server".into(),
                failure: "the server's pod does not fit the node".into(),
                files: vec![(
                    "platform/lab/system/ax/server.yaml".into(),
                    format!("kind: Deployment\nmetadata:\n  name: ax-server\n# token {planted}\n"),
                )],
            }),
            json!({ "target": "ax/Deployment/ax-server",
                    "reason": "One replica fits the node.",
                    "patch": [{ "op": "replace", "path": "/spec/replicas", "value": "1" }] })
            .to_string(),
        ),
    ]
}

#[tokio::test]
async fn each_job_returns_its_validated_document_and_no_secret_reaches_the_model() {
    for (job, answer) in jobs() {
        let (server, requests) = standin(vec![Turn::Tool, Turn::Text(answer)]).await;
        let engine = Adk::openai(KEY, &format!("{}/v1", server.uri()), "standin-model").unwrap();
        let output = engine.run(&job, Limits::default()).await;
        let output = output
            .unwrap_or_else(|e| panic!("{}: {e}", job.name()))
            .unwrap();
        let matches = matches!(
            (&job, &output),
            (Job::Draft(_), Output::Draft(_))
                | (Job::Explain(_), Output::Explain(_))
                | (Job::WordDecision(_), Output::WordDecision(_))
                | (Job::ProposePatch(_), Output::ProposePatch(_))
        );
        assert!(matches, "{}: {output:?}", job.name());
        let requests = requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            2,
            "{}: the tool call, then the answer",
            job.name()
        );
        for request in requests.iter() {
            let text = request.to_string();
            assert!(
                !text.contains(&planted()),
                "{}: the secret reached the model",
                job.name()
            );
            assert_eq!(
                request["response_format"]["type"],
                "json_schema",
                "{}",
                job.name()
            );
            assert_eq!(request["response_format"]["json_schema"]["strict"], true);
        }
        // The evidence the tool gave is in the second request, as data.
        let evidence = requests[1].to_string();
        assert!(
            evidence.contains("REDACTED_SECRET"),
            "{}: {evidence}",
            job.name()
        );
    }
}

#[tokio::test]
async fn a_job_fails_after_three_corrections() {
    let (job, _) = jobs().remove(2);
    let wrong = json!({ "question": "?", "options": [] }).to_string();
    let (server, requests) =
        standin(vec![Turn::Tool, Turn::Text("{\"question\": 1}".into())]).await;
    let engine = Adk::openai(KEY, &format!("{}/v1", server.uri()), "standin-model").unwrap();
    let found = engine.run(&job, Limits::default()).await;
    assert!(matches!(found, Err(Error::Failed { .. })), "{found:?}");
    assert_eq!(
        requests.lock().unwrap().len(),
        2 + CORRECTIONS,
        "the tool call, the first answer and the corrections"
    );
    // An answer of the right shape that code rejects fails the job too.
    let (server, _) = standin(vec![Turn::Tool, Turn::Text(wrong)]).await;
    let engine = Adk::openai(KEY, &format!("{}/v1", server.uri()), "standin-model").unwrap();
    let found = engine.run(&job, Limits::default()).await;
    assert!(matches!(found, Err(Error::Rejected { .. })), "{found:?}");
}

#[tokio::test]
async fn a_job_stops_at_its_time_limit() {
    let (job, answer) = jobs().remove(1);
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(
                    chunk(json!({ "role": "assistant", "content": answer }), None)
                        + &chunk(json!({}), Some("stop"))
                        + "data: [DONE]\n\n",
                )
                .set_delay(Duration::from_secs(3)),
        )
        .mount(&server)
        .await;
    let engine = Adk::openai(KEY, &format!("{}/v1", server.uri()), "standin-model").unwrap();
    let limits = Limits {
        time: Duration::from_secs(1),
        ..Limits::default()
    };
    let found = engine.run(&job, limits).await;
    assert!(
        matches!(&found, Err(Error::Failed { why, .. }) if why.contains("longer than")),
        "{found:?}"
    );
}
