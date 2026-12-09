// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The fifth job: answering a person in Slack. Unlike the four other jobs,
//! the model decides itself what to look at, through tools. Every tool is a
//! read-only question to the keeper, which reads with its own rights and
//! filters secrets out. The answer is typed: the text, where its facts come
//! from, and, when the person asked for something, a request that code
//! checks before anything is done.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use adk_rust::prelude::*;
use adk_rust::session::{CreateRequest, SessionService};
use adk_rust::{SessionId, UserId};
use futures::StreamExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tenir_chat::{Answer, Question};
use tokio::sync::mpsc;

use crate::{Error, Limits};

const ANSWER: &str = include_str!("../prompts/answer.md");

/// What the agent is told in its last turn, which offers no tool.
const LAST_TURN: &str = "This is your last turn, and you may look no further. Answer now, from what you read, with one JSON document as asked. When the person asked for something, name it in `request`.";

/// The longest answer kept, in characters.
pub const MAX_ANSWER: usize = 6000;

/// The most facts kept in each part of an explanation.
pub const MAX_FACTS: usize = 8;

/// The longest fact, likely cause or source kept, in characters.
pub const MAX_FACT: usize = 600;

type Asked<'a> = Pin<Box<dyn Future<Output = std::result::Result<String, String>> + Send + 'a>>;

/// Where the agent's tools look: the keeper's read-only questions.
pub trait Look: Send + Sync {
    /// Asks the keeper `path` with `query`, and gives its answer as text.
    fn get<'a>(&'a self, path: &'a str, query: &'a [(&'a str, String)]) -> Asked<'a>;
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct Objects {
    /// A kind such as CronJob, Job or Pod, or its plural.
    kind: String,
    /// The namespace; without it, the whole cluster.
    namespace: Option<String>,
    /// One object's name; without it, the list.
    name: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct Events {
    namespace: String,
    /// The name of the object the events are about.
    object: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct Runs {
    /// The workload, as team/name.
    workload: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct Record {
    /// A file of the record, such as charter/lab.yaml; without it, the list
    /// of files.
    path: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct Nothing {}

/// What a tool asks the keeper: the path, the query, and what it is doing,
/// in a few words for the person who waits.
type ToKeeper = (&'static str, Vec<(&'static str, String)>, String);

fn tool<A>(
    name: &'static str,
    description: &'static str,
    look: &Arc<dyn Look>,
    progress: &mpsc::Sender<String>,
    ask: fn(&A) -> ToKeeper,
) -> Arc<dyn Tool>
where
    A: for<'de> Deserialize<'de> + Serialize + JsonSchema + Send + 'static,
{
    let look = look.clone();
    let progress = progress.clone();
    Arc::new(
        FunctionTool::new(name, description, move |_ctx, args: Value| {
            let look = look.clone();
            let progress = progress.clone();
            async move {
                let args: A = match serde_json::from_value(args) {
                    Ok(args) => args,
                    Err(e) => return Ok(json!({ "error": format!("the arguments: {e}") })),
                };
                let (path, query, doing) = ask(&args);
                let _ = progress.try_send(doing);
                match look.get(path, &query).await {
                    Ok(text) => Ok(json!({ "answer": text })),
                    Err(why) => Ok(json!({ "error": why })),
                }
            }
        })
        .with_parameters_schema::<A>()
        .with_read_only(true),
    )
}

/// The agent's tools.
fn tools(look: &Arc<dyn Look>, progress: &mpsc::Sender<String>) -> Vec<Arc<dyn Tool>> {
    vec![
        tool::<Nothing>(
            "state",
            "Read-only. The keeper's own view: every workload with its state and why, the platform's components, open decisions, changes on their way, the changelog, and the matters a channel was told of.",
            look,
            progress,
            |_| {
                (
                    "/engine/look/state",
                    Vec::new(),
                    "reading what Tenir sees".into(),
                )
            },
        ),
        tool::<Objects>(
            "objects",
            "Read-only. One object of the cluster, or the objects of a kind, in a namespace or in the whole cluster. A team's workloads run in its runs namespace, tenir-runs-<team>: each workload as a CronJob, and each of its runs as a Job; the runs tool reads a workload's runs with how each ended. Secrets are never shown.",
            look,
            progress,
            |a| {
                let mut query = vec![("kind", a.kind.clone())];
                query.extend(a.namespace.clone().map(|n| ("namespace", n)));
                query.extend(a.name.clone().map(|n| ("name", n)));
                let place = a
                    .namespace
                    .as_deref()
                    .map_or(String::new(), |n| format!(" in {n}"));
                (
                    "/engine/look/objects",
                    query,
                    format!("reading the {}{place}", a.kind),
                )
            },
        ),
        tool::<Events>(
            "events",
            "Read-only. The latest events of a namespace, or of one object in it.",
            look,
            progress,
            |a| {
                let mut query = vec![("namespace", a.namespace.clone())];
                query.extend(a.object.clone().map(|o| ("object", o)));
                (
                    "/engine/look/events",
                    query,
                    format!("reading events in {}", a.namespace),
                )
            },
        ),
        tool::<Runs>(
            "runs",
            "Read-only. A workload's recent runs, with how each ended and the end of its log.",
            look,
            progress,
            |a| {
                (
                    "/engine/look/runs",
                    vec![("workload", a.workload.clone())],
                    format!("reading the runs of {}", a.workload),
                )
            },
        ),
        tool::<Record>(
            "record",
            "Read-only. A file of the record: the charter, a workload, a scenario, a decision, a changelog entry or the platform. Without a path, the list of files.",
            look,
            progress,
            |a| match &a.path {
                Some(path) => (
                    "/engine/look/record",
                    vec![("path", path.clone())],
                    format!("reading {path}"),
                ),
                None => (
                    "/engine/look/record",
                    Vec::new(),
                    "reading the record".into(),
                ),
            },
        ),
    ]
}

/// Answers a question with the model, looking through `look`. What it looks
/// at goes to `progress` as it goes.
pub async fn answer(
    model: Arc<dyn Llm>,
    look: Arc<dyn Look>,
    question: &Question,
    limits: Limits,
    progress: mpsc::Sender<String>,
) -> std::result::Result<Answer, Error> {
    let failed = |why: String| Error::Failed { job: "answer", why };
    let mut builder = LlmAgentBuilder::new("answer")
        .instruction(ANSWER)
        .model(model)
        .output_type::<Answer>()
        .output_max_retries(crate::adk::CORRECTIONS)
        .max_iterations(limits.turns)
        .max_output_tokens(i32::try_from(limits.tokens).unwrap_or(i32::MAX))
        .before_model_callback(last_turn(limits.turns));
    for tool in tools(&look, &progress) {
        builder = builder.tool(tool);
    }
    let agent = builder.build().map_err(|e| failed(e.to_string()))?;
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "tenir-agent".into(),
            user_id: "tenir".into(),
            session_id: Some("answer".into()),
            state: HashMap::new(),
        })
        .await
        .map_err(|e| failed(e.to_string()))?;
    let runner = Runner::builder()
        .app_name("tenir-agent")
        .agent(Arc::new(agent))
        .session_service(sessions)
        .build()
        .map_err(|e| failed(e.to_string()))?;
    let thread = serde_json::to_string_pretty(question).map_err(|e| failed(e.to_string()))?;
    let ask = format!(
        "The thread follows as JSON, oldest message first. Answer its last message.\n\n{}",
        tenir_secrets::filter(&thread).text
    );
    let work = async {
        let mut events = runner
            .run(
                UserId::new("tenir")?,
                SessionId::new("answer")?,
                Content::new("user").with_text(&ask),
            )
            .await?;
        let mut last = String::new();
        while let Some(event) = events.next().await {
            let event = event?;
            let Some(content) = event.content() else {
                continue;
            };
            for part in &content.parts {
                if let Part::Text { text } = part
                    && !text.trim().is_empty()
                {
                    last.clone_from(text);
                }
            }
        }
        Ok::<String, adk_rust::AdkError>(last)
    };
    let text = tokio::time::timeout(limits.time, work)
        .await
        .map_err(|_| {
            failed(format!(
                "it took longer than its {}s",
                limits.time.as_secs()
            ))
        })?
        .map_err(|e| failed(e.to_string()))?;
    checked(&text)
}

/// Makes the agent's last turn one without tools: the model then answers
/// from what it read, where it would otherwise stop at its limit with no
/// answer.
fn last_turn(turns: u32) -> adk_rust::BeforeModelCallback {
    let calls = Arc::new(AtomicU32::new(0));
    Box::new(
        move |_ctx: Arc<dyn adk_rust::CallbackContext>,
              request: LlmRequest|
              -> Pin<Box<dyn Future<Output = Result<BeforeModelResult>> + Send>> {
            let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
            let request = if call >= turns {
                without_tools(request)
            } else {
                request
            };
            Box::pin(async move { Ok(BeforeModelResult::Continue(request)) })
        },
    )
}

/// The request with no tool to call: every call of one and its answer, as
/// text, so that no provider takes the conversation for one that still
/// uses tools, and the last turn's instruction at its end.
fn without_tools(mut request: LlmRequest) -> LlmRequest {
    request.tools = Default::default();
    for content in &mut request.contents {
        let parts = std::mem::take(&mut content.parts);
        let mut answered = false;
        content.parts = parts
            .into_iter()
            .filter_map(|part| match part {
                Part::Text { .. } => Some(part),
                Part::FunctionCall { name, args, .. } => Some(Part::Text {
                    text: format!("I asked {name} with {args}."),
                }),
                Part::FunctionResponse {
                    function_response, ..
                } => {
                    answered = true;
                    Some(Part::Text {
                        text: format!(
                            "{} answered: {}",
                            function_response.name, function_response.response
                        ),
                    })
                }
                _ => None,
            })
            .collect();
        // A tool's answer is now the person's side of the conversation.
        if answered || matches!(content.role.as_str(), "function" | "tool") {
            content.role = "user".into();
        }
    }
    request.contents.retain(|c| !c.parts.is_empty());
    request
        .contents
        .push(Content::new("user").with_text(LAST_TURN));
    request
}

/// The model's text as an answer: one JSON document of the answer's shape,
/// with text that is neither empty nor too long, filtered once more.
pub fn checked(text: &str) -> std::result::Result<Answer, Error> {
    let rejected = |why: String| Error::Rejected { job: "answer", why };
    let trimmed = text
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    let mut answer: Answer =
        serde_json::from_str(trimmed).map_err(|e| rejected(format!("not an answer: {e}")))?;
    // An answer that names a request may say nothing else: code says what
    // is done and how it goes.
    if answer.text.trim().is_empty() && answer.request.is_none() {
        return Err(rejected("the text is empty".into()));
    }
    // Filtered before it is cut, so that no secret loses the end the filter
    // knows it by.
    answer.text = tenir_secrets::filter(&answer.text).text;
    if answer.text.chars().count() > MAX_ANSWER {
        answer.text = answer.text.chars().take(MAX_ANSWER).collect();
    }
    answer.established = facts(&answer.established);
    answer.not_established = facts(&answer.not_established);
    answer.likely_cause = answer
        .likely_cause
        .as_deref()
        .map(fact)
        .filter(|cause| !cause.is_empty());
    answer.sources = answer.sources.iter().map(|s| fact(s)).collect();
    Ok(answer)
}

/// One part of an explanation, each fact filtered, without the empty ones,
/// and no longer than code keeps.
fn facts(said: &[String]) -> Vec<String> {
    said.iter()
        .map(|s| fact(s))
        .filter(|s| !s.is_empty())
        .take(MAX_FACTS)
        .collect()
}

/// A fact, a likely cause or a source: through the secret filter, then
/// trimmed and cut to its length. Cut first, a secret could lose the end
/// the filter knows it by.
fn fact(said: &str) -> String {
    tenir_secrets::filter(said)
        .text
        .trim()
        .chars()
        .take(MAX_FACT)
        .collect()
}
