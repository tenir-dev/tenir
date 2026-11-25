// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Who answers a question: the agent, which holds the model key, or, where
//! no model is set up, the plain status from the keeper.

use std::future::Future;
use std::pin::Pin;

use tenir_chat::{Answer, Question, Said};
use tokio::sync::mpsc;

use crate::api::Token;
use crate::keeper::Keeper;

type Answering<'a> = Pin<Box<dyn Future<Output = Result<Answer, String>> + Send + 'a>>;

/// Answers a question. What it looks at goes to `progress` as it goes.
pub trait Answers: Send + Sync {
    fn answer<'a>(
        &'a self,
        question: &'a Question,
        progress: mpsc::Sender<String>,
    ) -> Answering<'a>;
}

/// The plain status, where no model is set up.
pub struct NoModel {
    pub keeper: Keeper,
}

impl Answers for NoModel {
    fn answer<'a>(&'a self, _: &'a Question, _: mpsc::Sender<String>) -> Answering<'a> {
        Box::pin(async move {
            let workloads = self.keeper.workloads().await.map_err(|e| e.to_string())?;
            let mut text =
                String::from("No model is set up here, so I can only show the status.\n");
            if workloads.is_empty() {
                text.push_str("No workload runs on this cluster yet.");
            }
            for w in &workloads {
                text.push_str(&format!("\n{} is {}: {}", w.workload, w.state, w.because));
            }
            Ok(Answer {
                text,
                sources: vec!["the keeper's state".into()],
                ..Answer::default()
            })
        })
    }
}

/// The agent, inside the cluster.
#[derive(Debug, Clone)]
pub struct Agent {
    http: reqwest::Client,
    base: String,
    token: Option<Token>,
}

impl Agent {
    pub fn new(http: reqwest::Client, base: &str, token: Option<Token>) -> Self {
        Self {
            http,
            base: base.trim_end_matches('/').to_owned(),
            token,
        }
    }
}

impl Answers for Agent {
    fn answer<'a>(
        &'a self,
        question: &'a Question,
        progress: mpsc::Sender<String>,
    ) -> Answering<'a> {
        Box::pin(async move {
            let mut request = self
                .http
                .post(format!("{}/answer", self.base))
                .json(question);
            if let Some(token) = &self.token {
                request = request.bearer_auth(token.expose());
            }
            let mut answer = request
                .send()
                .await
                .map_err(|e| format!("the agent could not be reached: {}", e.without_url()))?;
            if !answer.status().is_success() {
                let status = answer.status();
                let body = answer.text().await.unwrap_or_default();
                return Err(serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v["error"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| format!("the agent answered {status}")));
            }
            // One JSON value on each line: progress, then the answer.
            let mut pending = Vec::new();
            loop {
                let chunk = answer
                    .chunk()
                    .await
                    .map_err(|e| format!("the agent stopped: {}", e.without_url()))?;
                let Some(chunk) = chunk else {
                    return Err("the agent stopped before it answered".into());
                };
                pending.extend_from_slice(&chunk);
                while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = pending.drain(..=end).collect();
                    if line.iter().all(u8::is_ascii_whitespace) {
                        continue;
                    }
                    match serde_json::from_slice::<Said>(&line) {
                        Ok(Said::Progress(what)) => {
                            let _ = progress.try_send(what);
                        }
                        Ok(Said::Answer(answer)) => return Ok(answer),
                        Ok(Said::Failed(why)) => return Err(why),
                        Err(e) => {
                            return Err(format!("the agent's answer was not understood: {e}"));
                        }
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{header, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn question() -> Question {
        Question {
            cluster: "lab".into(),
            thread: vec![tenir_chat::Line {
                who: "person-1".into(),
                text: "@tenir-dev why does it wait?".into(),
            }],
            cut: false,
            page: None,
        }
    }

    #[tokio::test]
    async fn the_agent_s_progress_comes_before_its_answer() {
        let server = MockServer::start().await;
        Mock::given(path("/answer"))
            .and(header("authorization", "Bearer agent-token"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                "{\"progress\":\"reading events\"}\n{\"progress\":\"reading the quota\"}\n{\"answer\":{\"text\":\"It waits for room.\",\"sources\":[\"events\"]}}\n",
            ))
            .mount(&server)
            .await;
        let agent = Agent::new(
            reqwest::Client::new(),
            &server.uri(),
            Some(Token::new("agent-token")),
        );
        let (tx, mut rx) = mpsc::channel(8);
        let answer = agent.answer(&question(), tx).await.unwrap();
        assert_eq!(answer.text, "It waits for room.");
        assert_eq!(rx.recv().await.unwrap(), "reading events");
        assert_eq!(rx.recv().await.unwrap(), "reading the quota");
        let sent: Question =
            serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
        assert_eq!(sent, question());
    }

    #[tokio::test]
    async fn an_agent_that_fails_or_stops_says_so() {
        let server = MockServer::start().await;
        Mock::given(path("/answer"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("{\"failed\":\"the model refused\"}\n"),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(path("/answer"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{\"progress\":\"x\"}\n"))
            .mount(&server)
            .await;
        let agent = Agent::new(reqwest::Client::new(), &server.uri(), None);
        let (tx, _rx) = mpsc::channel(8);
        assert_eq!(
            agent.answer(&question(), tx.clone()).await,
            Err("the model refused".into())
        );
        assert_eq!(
            agent.answer(&question(), tx).await,
            Err("the agent stopped before it answered".into())
        );
    }

    #[tokio::test]
    async fn without_a_model_the_answer_is_the_plain_status() {
        let server = MockServer::start().await;
        Mock::given(path("/workloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "workload": "growth/notes", "state": "unmet", "because": "its last run ended out of memory" },
            ])))
            .mount(&server)
            .await;
        let answers = NoModel {
            keeper: Keeper::new(reqwest::Client::new(), &server.uri(), None),
        };
        let (tx, _rx) = mpsc::channel(8);
        let answer = answers.answer(&question(), tx).await.unwrap();
        assert_eq!(
            answer.text,
            "No model is set up here, so I can only show the status.\n\ngrowth/notes is unmet: its last run ended out of memory"
        );
    }
}
