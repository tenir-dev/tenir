// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The engine on Claude, against a stand-in for Anthropic's Messages API.

use serde_json::{Value, json};
use tenir_engine::adk::{Adk, Provider};
use tenir_engine::jobs::ExplainInput;
use tenir_engine::standin::{Script, Turn};
use tenir_engine::{Engine, Job, Limits, Output};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const KEY: &str = "sk-ant-dummy-tenir";

struct Streams(Script);

impl Respond for Streams {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
        ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(self.0.answer(&body))
    }
}

#[tokio::test]
async fn a_job_on_claude_reads_its_evidence_and_its_typed_answer_is_kept() {
    let server = MockServer::start().await;
    let script = Script {
        turns: vec![
            Turn::Tool {
                name: "get_evidence".into(),
                input: json!({}),
            },
            Turn::Text(
                json!({ "cause": "memhog holds more memory than its limit.",
                        "explanation": "Each run builds a 400 MB string and is killed at 256 MiB." })
                .to_string(),
            ),
        ],
        ..Script::default()
    };
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("x-api-key", KEY))
        .and(header("anthropic-version", "2023-06-01"))
        .respond_with(Streams(script.clone()))
        .mount(&server)
        .await;
    let engine = Adk::with(Provider::Anthropic, KEY, &server.uri(), "claude-haiku-5-5").unwrap();
    let job = Job::Explain(ExplainInput {
        workload: "growth/memhog".into(),
        failed_checks: vec!["it was killed at its 256 MiB limit".into()],
        task_state: vec!["log: allocating".into()],
        platform_state: Vec::new(),
        recent_changes: Vec::new(),
        diagnosis: None,
    });
    let output = engine.run(&job, Limits::default()).await.unwrap();
    let Some(Output::Explain(explained)) = output else {
        panic!("{output:?}");
    };
    assert_eq!(explained.cause, "memhog holds more memory than its limit.");
    let requests = script.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["model"], "claude-haiku-5-5");
    assert_eq!(requests[0]["stream"], true);
    for request in &requests {
        for field in ["temperature", "top_p", "top_k"] {
            assert!(request.get(field).is_none(), "{field} in {request}");
        }
    }
    let tools: Vec<&str> = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(tools, ["get_evidence"]);
}

#[test]
fn a_provider_is_openai_or_anthropic() {
    assert_eq!(Provider::parse("").unwrap(), Provider::OpenAiCompatible);
    assert_eq!(Provider::parse("anthropic").unwrap(), Provider::Anthropic);
    assert!(Provider::parse("gemini").is_err());
}
