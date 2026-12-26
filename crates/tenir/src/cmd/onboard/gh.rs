// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! GitHub's API for the steps that change it, with the token of `gh`. The
//! probe of `discover` has its own client, which only reads. An error names
//! the call and GitHub's message, never the token.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::Context as _;
use reqwest::Method;
use serde_json::Value;
use tenir_githost::patience::{Missed, Outage, why_unanswered};
use tenir_record::values::Timestamp;
use tokio::time::Instant;

use super::exec::{self, Read};
use crate::cmd::login::Whose;

/// The waits before a request that got no answer is sent again, in a step
/// that acts. A step that only waits is patient for longer:
/// [`GitHub::patiently`].
const WAITS: &[Duration] = &[
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
];

pub struct GitHub<'a> {
    http: reqwest::Client,
    base: String,
    token: std::sync::Mutex<String>,
    /// Whether the token is the person's sign-in, read again before each
    /// call so that a wait of hours never uses one that has ended.
    signed_in: Option<Whose>,
    waits: &'static [Duration],
    /// When the head of each pull request that waits was first asked about.
    heads: std::sync::Mutex<BTreeMap<String, Timestamp>>,
    /// Set while a step only waits: a read that got no answer is then made
    /// again for as long as [`Outage`] bears it.
    patient: Option<Patient<'a>>,
}

/// The outage that a wait is in, when it is in one, and who hears of it.
struct Patient<'a> {
    outage: std::sync::Mutex<Outage>,
    tell: &'a (dyn Fn(&str) + Sync),
}

/// Why a request got no answer to go on with.
struct Unanswered {
    /// Whether it may be sent again.
    again: bool,
    /// The cause in a few words, and in full.
    why: String,
    whole: String,
}

/// GitHub's answer: its status and body.
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub body: Value,
}

impl Answer {
    pub fn message(&self) -> String {
        let mut message = self.body["message"].as_str().unwrap_or_default().to_owned();
        if let Some(errors) = self.body["errors"].as_array() {
            let details: Vec<String> = errors
                .iter()
                .map(|e| {
                    e["message"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| e.to_string())
                })
                .collect();
            if !details.is_empty() {
                message.push_str(&format!(" ({})", details.join("; ")));
            }
        }
        message
    }
}

impl GitHub<'_> {
    /// With the token `gh auth token` gives, kept in memory.
    pub async fn from_gh(api: &str) -> anyhow::Result<Self> {
        let output = exec::run(&Read::GhToken, Duration::from_secs(15)).await?;
        if !output.success || output.stdout.trim().is_empty() {
            anyhow::bail!("gh is not signed in to github.com: run gh auth login");
        }
        Self::new(api, output.stdout.trim())
    }

    pub fn new(api: &str, token: &str) -> anyhow::Result<Self> {
        super::shown::hold("token", token);
        Ok(Self {
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(60))
                .build()?,
            base: api.trim_end_matches('/').to_owned(),
            token: std::sync::Mutex::new(token.to_owned()),
            signed_in: None,
            waits: WAITS,
            heads: std::sync::Mutex::default(),
            patient: None,
        })
    }

    /// The same client for a step that only waits. While the network is
    /// away, its reads are made again for ten minutes, and `tell` hears of
    /// it once. A request that changes something is no more patient than in
    /// any other step.
    pub fn patiently<'b>(&self, tell: &'b (dyn Fn(&str) + Sync)) -> GitHub<'b> {
        GitHub {
            http: self.http.clone(),
            base: self.base.clone(),
            token: std::sync::Mutex::new(
                self.token.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            ),
            signed_in: self.signed_in.clone(),
            waits: self.waits,
            heads: std::sync::Mutex::default(),
            patient: Some(Patient {
                outage: std::sync::Mutex::default(),
                tell,
            }),
        }
    }

    /// With the person's sign-in, renewed whenever it is due.
    pub fn signed_in(
        api: &str,
        sign_in: &crate::cmd::login::SignIn,
        whose: &Whose,
    ) -> anyhow::Result<Self> {
        let mut github = Self::new(api, &sign_in.token)?;
        github.signed_in = Some(whose.clone());
        Ok(github)
    }

    /// The token for the next call: the sign-in's, renewed and kept first
    /// when it is due.
    async fn token(&self) -> anyhow::Result<String> {
        if let Some(whose) = &self.signed_in {
            let fresh = crate::cmd::login::identity(whose).await?;
            super::shown::hold("token", &fresh.token);
            if let Some(refresh) = &fresh.refresh_token {
                super::shown::hold("refresh-token", refresh);
            }
            *self.token.lock().unwrap_or_else(|e| e.into_inner()) = fresh.token;
        }
        Ok(self.token.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    /// Sends a request, and again when nothing answered it: the network goes
    /// away for a moment in a setup that takes a quarter of an hour. Only
    /// what is safe to send twice is sent again: a read, or a request whose
    /// connection was never made. What GitHub answers is never asked again.
    pub async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> anyhow::Result<Answer> {
        let mut waits = self.waits.iter();
        loop {
            let began = Instant::now();
            let missed = match self.tried(&method, path, body).await? {
                Ok(answer) => {
                    if let Some(patient) = &self.patient {
                        patient.outage().answered();
                    }
                    return Ok(answer);
                }
                Err(missed) => missed,
            };
            let gave_up =
                || anyhow::anyhow!("{method} {path}: GitHub did not answer: {}", missed.whole);
            if !missed.again {
                return Err(gave_up());
            }
            if method == Method::GET
                && let Some(patient) = &self.patient
            {
                let next = patient.outage().missed(began, &missed.why);
                match next {
                    Missed::Again { after, line } => {
                        if let Some(line) = line {
                            (patient.tell)(&line);
                        }
                        tokio::time::sleep(after).await;
                        continue;
                    }
                    Missed::GiveUp(why) => anyhow::bail!("{method} {path}: {why}"),
                }
            }
            match waits.next() {
                Some(wait) => tokio::time::sleep(*wait).await,
                None => return Err(gave_up()),
            }
        }
    }

    /// One try, with the sign-in renewed first when it is due: GitHub's
    /// answer, or why there was none.
    async fn tried(
        &self,
        method: &Method,
        path: &str,
        body: Option<&Value>,
    ) -> anyhow::Result<Result<Answer, Unanswered>> {
        let token = match self.token().await {
            Ok(token) => token,
            Err(error) => {
                let Some(unreached) = error.downcast_ref::<tenir_api::signin::Unreached>() else {
                    return Err(error);
                };
                return Ok(Err(Unanswered {
                    again: unreached.never_sent,
                    why: unreached.why.clone(),
                    whole: unreached.to_string(),
                }));
            }
        };
        let answer = match self.once(method, path, body, &token).await {
            Ok(answer) => answer,
            Err(error) => {
                let again = *method == Method::GET || error.is_connect();
                let error = error.without_url();
                return Ok(Err(Unanswered {
                    again,
                    why: why_unanswered(&error),
                    whole: with_causes(&error),
                }));
            }
        };
        // GitHub's own trouble passes as the network's does. Only a wait
        // asks again: another step says what GitHub answered.
        if *method == Method::GET && self.patient.is_some() && (500..600).contains(&answer.status) {
            let why = format!("it answers {}", answer.status);
            return Ok(Err(Unanswered {
                again: true,
                whole: why.clone(),
                why,
            }));
        }
        Ok(Ok(answer))
    }

    async fn once(
        &self,
        method: &Method,
        path: &str,
        body: Option<&Value>,
        token: &str,
    ) -> Result<Answer, reqwest::Error> {
        let mut request = self
            .http
            .request(method.clone(), format!("{}{path}", self.base))
            .bearer_auth(token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .header("user-agent", "tenir");
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await?;
        let status = response.status().as_u16();
        // A read whose answer was cut off read nothing. A change was made
        // all the same, and its status says so.
        let body = match response.bytes().await {
            Ok(body) => body,
            Err(error) if *method == Method::GET => return Err(error),
            Err(_) => Default::default(),
        };
        let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
        Ok(Answer { status, body })
    }

    pub async fn get(&self, path: &str) -> anyhow::Result<Answer> {
        self.call(Method::GET, path, None).await
    }

    /// How the gate's run on pull request `number` of `repository` stands at
    /// `head`, while the gate says nothing there. `None` too when that
    /// cannot be read, which stops no wait.
    pub async fn gate_run(
        &self,
        repository: &str,
        number: u64,
        head: &str,
    ) -> Option<tenir_githost::gate_run::GateRun> {
        let (owner, repo) = repository.split_once('/')?;
        let token = self.token().await.ok()?;
        let since = *self
            .heads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(head.to_owned())
            .or_insert_with(Timestamp::now);
        tenir_githost::github::gate_run_as_person(
            &self.base,
            owner,
            repo,
            &token,
            &tenir_githost::github::GateAt {
                check: super::pulls::CHECK,
                workflow: "tenir-verify.yml",
            },
            tenir_githost::github::Waiting {
                number,
                head: &tenir_githost::Revision(head.to_owned()),
                since: Some(since),
            },
        )
        .await
        .ok()?
    }

    /// A call that must end with one of `expected`, or an error that names
    /// the call and what GitHub said.
    pub async fn expect(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        expected: &[u16],
    ) -> anyhow::Result<Value> {
        let answer = self
            .call(method.clone(), path, body)
            .await
            .with_context(|| format!("{method} {path}"))?;
        if !expected.contains(&answer.status) {
            anyhow::bail!(
                "{method} {path}: GitHub answered {}: {}",
                answer.status,
                answer.message()
            );
        }
        Ok(answer.body)
    }
}

impl Patient<'_> {
    fn outage(&self) -> std::sync::MutexGuard<'_, Outage> {
        self.outage.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// An error and what caused it: "error sending request" alone says neither
/// that a name did not resolve nor that a connection was refused.
fn with_causes(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(error) = cause {
        text.push_str(&format!(": {error}"));
        cause = error.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    const SOON: &[Duration] = &[Duration::from_millis(5), Duration::from_millis(5)];
    const LATER: &[Duration] = &[Duration::from_millis(400), Duration::from_millis(400)];

    /// An API that drops its first `dropped` connections once it has read
    /// the request, and answers `status` after that. Counts its requests.
    async fn api(dropped: usize, status: u16) -> (GitHub<'static>, Arc<AtomicUsize>) {
        // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&asked);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut seen = [0; 4096];
                let _ = socket.read(&mut seen).await;
                if counted.fetch_add(1, Ordering::SeqCst) < dropped {
                    continue;
                }
                let answer = format!(
                    "HTTP/1.1 {status} Some\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                );
                let _ = socket.write_all(answer.as_bytes()).await;
            }
        });
        let mut github = GitHub::new(&base, "a-token").unwrap();
        github.waits = SOON;
        (github, asked)
    }

    #[tokio::test]
    async fn a_read_that_got_no_answer_is_asked_again() {
        let (github, asked) = api(2, 200).await;
        assert_eq!(github.get("/user").await.unwrap().status, 200);
        assert_eq!(asked.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_read_that_is_never_answered_ends_with_the_cause() {
        let (github, asked) = api(usize::MAX, 200).await;
        let why = github.get("/user").await.unwrap_err().to_string();
        assert!(
            why.starts_with("GET /user: GitHub did not answer: error sending request: "),
            "{why}"
        );
        assert!(!why.contains("a-token"), "{why}");
        assert_eq!(asked.load(Ordering::SeqCst), 3);
    }

    /// GitHub may have done what it read: a write is not sent twice.
    #[tokio::test]
    async fn a_write_that_got_no_answer_is_not_sent_again() {
        let (github, asked) = api(1, 201).await;
        let body = serde_json::json!({});
        let sent = github.call(Method::POST, "/user/repos", Some(&body)).await;
        assert!(sent.is_err());
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    /// A connection that was never made carried nothing to GitHub.
    #[tokio::test]
    async fn a_write_whose_connection_was_never_made_is_sent_again() {
        // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = free.local_addr().unwrap();
        drop(free);
        let mut github = GitHub::new(&format!("http://{address}"), "a-token").unwrap();
        github.waits = LATER;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            let listener = tokio::net::TcpListener::bind(address).await.unwrap();
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut seen = [0; 4096];
            let _ = socket.read(&mut seen).await;
            let answer = "HTTP/1.1 201 Created\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
            let _ = socket.write_all(answer.as_bytes()).await;
        });
        let body = serde_json::json!({});
        let sent = github.call(Method::POST, "/user/repos", Some(&body)).await;
        assert_eq!(sent.unwrap().status, 201);
    }

    /// A step that only waits says once that GitHub cannot be read, and goes
    /// on when it can.
    #[tokio::test]
    async fn a_wait_outlasts_a_drop_that_would_end_a_step_that_acts() {
        let (github, asked) = api(3, 200).await;
        let said = std::sync::Mutex::new(Vec::new());
        let tell = |line: &str| said.lock().unwrap().push(line.to_owned());
        let waiting = github.patiently(&tell);
        assert_eq!(waiting.get("/user").await.unwrap().status, 200);
        assert_eq!(asked.load(Ordering::SeqCst), 4);
        assert!(github.get("/user").await.is_ok(), "the step's own client");
        let said = said.lock().unwrap();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(
            said[0].starts_with("GitHub cannot be read right now (")
                && said[0].ends_with("gives up after 10 minutes at most."),
            "{said:?}"
        );
    }

    /// GitHub's own trouble is no answer to a wait either; a request that
    /// changes something is sent once all the same.
    #[tokio::test]
    async fn a_wait_asks_again_after_github_s_own_trouble_but_only_to_read() {
        let (github, asked) = api(0, 502).await;
        let tell = |_: &str| ();
        let waiting = github.patiently(&tell);
        let read = tokio::time::timeout(Duration::from_millis(1500), waiting.get("/user")).await;
        assert!(read.is_err(), "still waiting");
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        let body = serde_json::json!({});
        let sent = waiting.call(Method::POST, "/user/repos", Some(&body)).await;
        assert_eq!(sent.unwrap().status, 502);
        assert_eq!(asked.load(Ordering::SeqCst), 3);
        let (github, asked) = api(1, 201).await;
        let waiting = github.patiently(&tell);
        let sent = waiting.call(Method::POST, "/user/repos", Some(&body)).await;
        assert!(sent.is_err());
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn what_github_answers_is_not_asked_again() {
        let (github, asked) = api(0, 502).await;
        assert_eq!(github.get("/user").await.unwrap().status, 502);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }
}
