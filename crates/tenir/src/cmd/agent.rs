// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir agent` answers questions put to Tenir in Slack and in the console,
//! inside the cluster. It holds the model key and nothing else of the
//! cluster's: it looks through the keeper's read-only questions, and it
//! never reaches Slack, GitHub or a person's browser. The Slack process and
//! the console ask it, each by a token of its own, one exchange at a time.
//!
//! `POST /answer` takes a question and answers with JSON lines: what it is
//! looking at, then one answer or one failure.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use sha2::{Digest, Sha256};
use tenir_chat::{Question, Said};
use tenir_engine::Limits;
use tenir_engine::adk::{Adk, Provider};
use tenir_engine::answer::Look;
use tokio::sync::{Semaphore, mpsc};

/// How many questions are answered at once.
const AT_ONCE: usize = 4;

#[derive(Debug, clap::Args)]
pub struct Agent {
    /// Where the agent listens, for the Slack process and the console.
    #[arg(long, env = "TENIR_AGENT_LISTEN", default_value = "0.0.0.0:8090")]
    pub listen: SocketAddr,
    /// The keeper's engine port, where its read-only questions are.
    #[arg(long, env = "TENIR_KEEPER", default_value = "http://tenir-keeper:8081")]
    pub keeper: String,
    /// The agent's own token for the keeper, from a mounted Secret.
    #[arg(
        long,
        env = "TENIR_AGENT_TOKEN_FILE",
        default_value = "/var/run/secrets/tenir/agent/token"
    )]
    pub token_file: PathBuf,
    /// The token the Slack process presents, from a mounted Secret. Without
    /// it, every question from Slack is refused.
    #[arg(
        long,
        env = "TENIR_AGENT_DOOR_FILE",
        default_value = "/var/run/secrets/tenir/agent-door/token"
    )]
    pub door_file: PathBuf,
    /// The token the console presents, from a mounted Secret. Without it,
    /// every question from the console is refused.
    #[arg(
        long,
        env = "TENIR_AGENT_CONSOLE_DOOR_FILE",
        default_value = "/var/run/secrets/tenir/console-agent/token"
    )]
    pub console_door_file: PathBuf,
    /// The model key. Without it, the agent answers every question that
    /// no model is set up for this cluster.
    #[arg(long, env = "TENIR_ENGINE_KEY", hide_env_values = true)]
    pub key: Option<String>,
    /// The model's endpoint; for Anthropic, empty means Anthropic's own.
    #[arg(long, env = "TENIR_ENGINE_URL", default_value = "")]
    pub url: String,
    #[arg(long, env = "TENIR_ENGINE_MODEL", default_value = "claude-haiku-5-5")]
    pub model: String,
    /// `anthropic`, or `openai` for any endpoint that speaks OpenAI's API.
    #[arg(long, env = "TENIR_ENGINE_PROVIDER", default_value = "anthropic")]
    pub provider: String,
    /// The most turns of the model for one answer. The last offers no
    /// tool, so that the model answers from what it read.
    #[arg(long, default_value_t = 12)]
    pub turns: u32,
    /// The most tokens the model writes in one turn.
    #[arg(long, default_value_t = 4000)]
    pub tokens: u32,
    /// The most seconds one answer takes.
    #[arg(long, default_value_t = 180)]
    pub seconds: u64,
}

/// The keeper's read-only questions, over HTTP.
struct HttpLook {
    http: reqwest::Client,
    base: String,
    token: Option<String>,
}

impl Look for HttpLook {
    fn get<'a>(
        &'a self,
        path: &'a str,
        query: &'a [(&'a str, String)],
    ) -> Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(async move {
            let mut request = self.http.get(format!("{}{path}", self.base)).query(query);
            if let Some(token) = &self.token {
                request = request.bearer_auth(token);
            }
            let answer = request
                .send()
                .await
                .map_err(|e| format!("the keeper could not be reached: {}", e.without_url()))?;
            let status = answer.status();
            let text = answer
                .text()
                .await
                .map_err(|e| format!("the keeper's answer was cut: {}", e.without_url()))?;
            if status.is_success() {
                Ok(text)
            } else {
                Err(format!("the keeper answered {status}: {text}"))
            }
        })
    }
}

/// What a question is answered with.
#[derive(Clone)]
struct Answering {
    /// The model, when a key is set up for it.
    engine: Option<Arc<Adk>>,
    look: Arc<dyn Look>,
    limits: Limits,
    /// The digests of the tokens the Slack process and the console present.
    doors: Vec<[u8; 32]>,
    room: Arc<Semaphore>,
}

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn router(answering: Answering) -> Router {
    Router::new()
        .route("/answer", post(answer))
        .with_state(answering)
}

async fn answer(
    State(answering): State<Answering>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let given = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let allowed = given.is_some_and(|given| answering.doors.contains(&digest(given)));
    if !allowed {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let question: Question = match serde_json::from_slice(&body) {
        Ok(question) => question,
        Err(e) => return (StatusCode::BAD_REQUEST, format!("not a question: {e}")).into_response(),
    };
    let Some(engine) = answering.engine.clone() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(serde_json::json!({ "error": "no model is set up for this cluster" })),
        )
            .into_response();
    };
    let (lines, out) = mpsc::channel::<String>(32);
    tokio::spawn(async move {
        let Ok(_room) = answering.room.clone().acquire_owned().await else {
            return;
        };
        let (progress, mut seen) = mpsc::channel::<String>(32);
        let forward = {
            let lines = lines.clone();
            tokio::spawn(async move {
                while let Some(what) = seen.recv().await {
                    let _ = lines.send(said(&Said::Progress(what))).await;
                }
            })
        };
        let answered = tenir_engine::answer::answer(
            engine.model(),
            answering.look.clone(),
            &question,
            answering.limits,
            progress,
        )
        .await;
        let _ = forward.await;
        let last = match answered {
            Ok(answer) => Said::Answer(answer),
            Err(e) => Said::Failed(e.to_string()),
        };
        let _ = lines.send(said(&last)).await;
    });
    let stream = futures::stream::unfold(out, |mut out| async move {
        out.recv()
            .await
            .map(|line| (Ok::<_, std::convert::Infallible>(line), out))
    });
    (
        [("content-type", "application/x-ndjson")],
        Body::from_stream(stream),
    )
        .into_response()
}

fn said(said: &Said) -> String {
    let mut line = serde_json::to_string(said).unwrap_or_else(|_| "{}".into());
    line.push('\n');
    line
}

fn read_token(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
}

pub fn run(args: &Agent) -> anyhow::Result<ExitCode> {
    let doors: Vec<[u8; 32]> = [&args.door_file, &args.console_door_file]
        .into_iter()
        .filter_map(|file| read_token(file))
        .map(|token| digest(&token))
        .collect();
    if doors.is_empty() {
        bail!(
            "neither the token the Slack process presents nor the console's is there: mount one as {} or {}",
            args.door_file.display(),
            args.console_door_file.display()
        );
    }
    let provider = Provider::parse(&args.provider)?;
    let engine = match args.key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
        Some(key) => Some(Arc::new(Adk::with(provider, key, &args.url, &args.model)?)),
        None => None,
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    runtime.block_on(async {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
            .context("the keeper's client")?;
        let answering = Answering {
            engine,
            look: Arc::new(HttpLook {
                http,
                base: args.keeper.trim_end_matches('/').to_owned(),
                token: read_token(&args.token_file),
            }),
            limits: Limits {
                turns: args.turns,
                tokens: args.tokens,
                time: Duration::from_secs(args.seconds),
            },
            doors,
            room: Arc::new(Semaphore::new(AT_ONCE)),
        };
        let listener = tokio::net::TcpListener::bind(args.listen)
            .await
            .with_context(|| format!("listening on {}", args.listen))?;
        eprintln!(
            "tenir agent {} answers on {} with {}",
            env!("CARGO_PKG_VERSION"),
            args.listen,
            args.model
        );
        axum::serve(listener, router(answering))
            .with_graceful_shutdown(async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await
            .context("serving")?;
        anyhow::Ok(ExitCode::SUCCESS)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use tenir_engine::standin::{Script, Turn};
    use wiremock::matchers::{header, path};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    const KEY: &str = "sk-ant-dummy-agent-key";
    const DOOR: &str = "door-token";
    const CONSOLE: &str = "console-door-token";

    struct Streams(Script);

    impl Respond for Streams {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(self.0.answer(&body))
        }
    }

    async fn agent(turns: Vec<Turn>) -> (String, MockServer, MockServer) {
        let model = MockServer::start().await;
        Mock::given(path("/v1/messages"))
            .respond_with(Streams(Script {
                turns,
                ..Script::default()
            }))
            .mount(&model)
            .await;
        let keeper = MockServer::start().await;
        Mock::given(path("/engine/look/state"))
            .and(header("authorization", "Bearer agent-to-keeper"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{\"workloads\":[]}"))
            .mount(&keeper)
            .await;
        let answering = Answering {
            engine: Some(Arc::new(
                Adk::anthropic(KEY, Some(&model.uri()), "claude-haiku-5-5").unwrap(),
            )),
            look: Arc::new(HttpLook {
                http: reqwest::Client::new(),
                base: keeper.uri(),
                token: Some("agent-to-keeper".into()),
            }),
            limits: Limits::default(),
            doors: vec![digest(DOOR), digest(CONSOLE)],
            room: Arc::new(Semaphore::new(AT_ONCE)),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router(answering)).await });
        (format!("http://{address}"), model, keeper)
    }

    fn question() -> Value {
        json!({ "cluster": "lab", "thread": [{ "who": "person-1", "text": "@tenir-dev what runs here?" }] })
    }

    #[tokio::test]
    async fn an_answer_comes_after_what_was_looked_at_and_never_carries_the_key() {
        let (at, _model, keeper) = agent(vec![
            Turn::Tool {
                name: "state".into(),
                input: json!({}),
            },
            Turn::Text(
                json!({ "text": "No workload runs here yet.", "sources": ["the keeper's state"] })
                    .to_string(),
            ),
        ])
        .await;
        let body = reqwest::Client::new()
            .post(format!("{at}/answer"))
            .bearer_auth(DOOR)
            .json(&question())
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let lines: Vec<Said> = body
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0], Said::Progress("reading what Tenir sees".into()));
        let Some(Said::Answer(answer)) = lines.last() else {
            panic!("{body}");
        };
        assert_eq!(answer.text, "No workload runs here yet.");
        assert!(!body.contains(KEY));
        assert_eq!(keeper.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn the_console_asks_by_its_own_token() {
        let (at, _model, _keeper) = agent(vec![Turn::Text(
            json!({ "text": "No workload runs here yet.", "sources": ["the keeper's state"] })
                .to_string(),
        )])
        .await;
        let body = reqwest::Client::new()
            .post(format!("{at}/answer"))
            .bearer_auth(CONSOLE)
            .json(&json!({ "cluster": "lab", "thread": [{ "who": "person-1", "text": "what runs here?" }] }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let last: Said = serde_json::from_str(body.lines().last().unwrap()).unwrap();
        assert!(matches!(last, Said::Answer(_)), "{body}");
    }

    #[tokio::test]
    async fn a_question_without_the_slack_process_s_or_the_console_s_token_is_refused() {
        let (at, model, _keeper) = agent(Vec::new()).await;
        // The agent's own token is the keeper's to take, never the door's.
        for token in [None, Some("wrong"), Some("agent-to-keeper")] {
            let mut request = reqwest::Client::new()
                .post(format!("{at}/answer"))
                .json(&question());
            if let Some(token) = token {
                request = request.bearer_auth(token);
            }
            assert_eq!(request.send().await.unwrap().status(), 401);
        }
        assert!(model.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn without_a_model_key_every_question_hears_that_no_model_is_set_up() {
        let answering = Answering {
            engine: None,
            look: Arc::new(HttpLook {
                http: reqwest::Client::new(),
                base: "http://127.0.0.1:1".into(),
                token: None,
            }),
            limits: Limits::default(),
            doors: vec![digest(CONSOLE)],
            room: Arc::new(Semaphore::new(AT_ONCE)),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router(answering)).await });
        let answer = reqwest::Client::new()
            .post(format!("http://{address}/answer"))
            .bearer_auth(CONSOLE)
            .json(&question())
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status(), 503);
        let body: Value = answer.json().await.unwrap();
        assert_eq!(body["error"], "no model is set up for this cluster");
    }

    #[tokio::test]
    async fn a_model_that_fails_ends_as_one_failure_line() {
        let model = MockServer::start().await;
        Mock::given(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "type": "error", "error": { "type": "invalid_request_error", "message": "bad" } })))
            .mount(&model)
            .await;
        let answering = Answering {
            engine: Some(Arc::new(
                Adk::anthropic(KEY, Some(&model.uri()), "claude-haiku-5-5").unwrap(),
            )),
            look: Arc::new(HttpLook {
                http: reqwest::Client::new(),
                base: "http://127.0.0.1:1".into(),
                token: None,
            }),
            limits: Limits::default(),
            doors: vec![digest(DOOR), digest(CONSOLE)],
            room: Arc::new(Semaphore::new(AT_ONCE)),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router(answering)).await });
        let body = reqwest::Client::new()
            .post(format!("http://{address}/answer"))
            .bearer_auth(DOOR)
            .json(&question())
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let last: Said = serde_json::from_str(body.lines().last().unwrap()).unwrap();
        assert!(matches!(last, Said::Failed(_)), "{body}");
        assert!(!body.contains(KEY));
    }
}
