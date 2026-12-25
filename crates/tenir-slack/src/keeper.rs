// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper, as the Slack process reaches it inside the cluster: what to
//! show, the plain status, and what a person asked for.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tenir_api::leaving::Leaving;
use tenir_chat::{Listing, Request, WorkloadLine};
use tenir_record::values::WorkloadRef;

use crate::api::Token;

/// Why the keeper gave no answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeeperError {
    #[error("the keeper could not be reached: {0}")]
    Unreachable(String),
    #[error("the keeper refused: {0}")]
    Refused(String),
}

/// The keeper's address, and the token it knows the Slack process by.
#[derive(Debug, Clone)]
pub struct Keeper {
    http: reqwest::Client,
    base: String,
    token: Option<Token>,
}

impl Keeper {
    pub fn new(http: reqwest::Client, base: &str, token: Option<Token>) -> Self {
        Self {
            http,
            base: base.trim_end_matches('/').to_owned(),
            token,
        }
    }

    /// Where Tenir lives in Slack, and what to show there.
    pub async fn listing(&self) -> Result<Listing, KeeperError> {
        self.get("/matters").await
    }

    /// Every workload with its state and why.
    pub async fn workloads(&self) -> Result<Vec<WorkloadLine>, KeeperError> {
        self.get("/workloads").await
    }

    /// Starts a run of a workload, given as `<team>/<name>`, and names its
    /// Job.
    pub async fn start_run(&self, workload: &str) -> Result<String, KeeperError> {
        let (team, name) = split(workload)?;
        let answer = self
            .request(reqwest::Method::POST, &format!("/runs/{team}/{name}"))
            .send()
            .await
            .map_err(|e| KeeperError::Unreachable(e.without_url().to_string()))?;
        let started: Started = read(answer).await?;
        Ok(started.job)
    }

    /// A workload's recent runs, the latest first.
    pub async fn runs(&self, workload: &str) -> Result<Vec<RunLine>, KeeperError> {
        let (team, name) = split(workload)?;
        self.get(&format!("/runs/{team}/{name}")).await
    }

    /// Has the keeper prepare a change in Tenir's own name.
    pub async fn prepare(&self, asked: &Prepare) -> Result<Prepared, KeeperError> {
        let answer = self
            .request(reqwest::Method::POST, "/prepare")
            .json(asked)
            .send()
            .await
            .map_err(|e| KeeperError::Unreachable(e.without_url().to_string()))?;
        read(answer).await
    }

    /// The card of a model's retirement, with who still calls it. None for
    /// another workload.
    pub async fn leaving(&self, workload: &WorkloadRef) -> Result<Vec<String>, KeeperError> {
        let leaving: Leaving = self.get(&format!("/workloads/{workload}/leaving")).await?;
        Ok(leaving.card)
    }

    /// Where a pull request stands.
    pub async fn standing(&self, number: u64) -> Result<Standing, KeeperError> {
        self.get(&format!("/change/{number}")).await
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let request = self.http.request(method, format!("{}{path}", self.base));
        match &self.token {
            Some(token) => request.bearer_auth(token.expose()),
            None => request,
        }
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, KeeperError> {
        let answer = self
            .request(reqwest::Method::GET, path)
            .send()
            .await
            .map_err(|e| KeeperError::Unreachable(e.without_url().to_string()))?;
        read(answer).await
    }
}

fn split(workload: &str) -> Result<(&str, &str), KeeperError> {
    workload
        .split_once('/')
        .filter(|(team, name)| {
            let fine = |s: &str| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            };
            fine(team) && fine(name)
        })
        .ok_or_else(|| {
            KeeperError::Refused(format!(
                "{workload:?} is not a workload such as growth/release-notes"
            ))
        })
}

#[derive(Debug, Deserialize)]
struct Started {
    job: String,
}

/// A run, as the keeper lists it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RunLine {
    pub job: String,
    /// `waiting`, `running`, `succeeded` or `failed`.
    pub state: String,
    /// What the run driver wrote onto the run, once it has.
    #[serde(default)]
    pub result: Option<RunEnd>,
}

/// How a run ended, as far as Slack says it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunEnd {
    #[serde(default)]
    pub exit_code: Option<i64>,
}

/// A change asked for in Slack, as the keeper takes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Prepare {
    pub request: Request,
    pub asked_by: String,
    pub channel: String,
}

/// The pull request the keeper opened or updated.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Prepared {
    pub number: u64,
    pub title: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub updated: bool,
    /// What goes with a model that is retired, and who still calls it.
    #[serde(default)]
    pub card: Vec<String>,
}

/// Where a pull request stands.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Standing {
    pub number: u64,
    pub title: String,
    /// `open`, `merged` or `closed`.
    pub state: String,
    /// `passed`, `pending`, or what the gate said.
    pub gate: String,
    /// While no verdict is coming: how the gate's run stands, and what
    /// follows, in the keeper's words.
    #[serde(default, rename = "gateRun")]
    pub gate_run: Option<String>,
}

impl Standing {
    /// That no verdict is coming for it as things are, with why. Of a run
    /// that Tenir asked for again and that is under way, nothing is said.
    pub fn not_judged(&self) -> Option<String> {
        self.gate_run
            .as_deref()
            .filter(|why| !why.starts_with(tenir_chat::words::ASKED_AGAIN))
            .map(|why| tenir_chat::words::not_judged(&[self.number], self.gate != "pending", why))
    }
}

/// The body of a keeper's answer, or its refusal in its own words.
pub(crate) async fn read<T: DeserializeOwned>(answer: reqwest::Response) -> Result<T, KeeperError> {
    let status = answer.status();
    let body = answer
        .bytes()
        .await
        .map_err(|e| KeeperError::Unreachable(e.without_url().to_string()))?;
    if !status.is_success() {
        let why = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("it answered {status}"));
        return Err(KeeperError::Refused(why));
    }
    serde_json::from_slice(&body)
        .map_err(|e| KeeperError::Unreachable(format!("its answer was not understood: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn the_listing_and_the_workloads_come_from_the_keeper_with_the_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/matters"))
            .and(header("authorization", "Bearer s3cret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "cluster": "lab", "channels": ["C0123456789"], "actForPeople": false, "matters": [],
            })))
            .mount(&server)
            .await;
        Mock::given(path("/workloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "workload": "growth/notes", "state": "kept", "because": "its scenarios passed", "card": [] },
            ])))
            .mount(&server)
            .await;
        let keeper = Keeper::new(
            reqwest::Client::new(),
            &server.uri(),
            Some(Token::new("s3cret")),
        );
        let listing = keeper.listing().await.unwrap();
        assert_eq!(listing.channels, ["C0123456789"]);
        let workloads = keeper.workloads().await.unwrap();
        assert_eq!(workloads[0].state, "kept");
    }

    #[tokio::test]
    async fn a_refusal_comes_back_in_the_keeper_s_words() {
        let server = MockServer::start().await;
        Mock::given(path("/workloads"))
            .respond_with(
                ResponseTemplate::new(409).set_body_json(json!({ "error": "a run is going" })),
            )
            .mount(&server)
            .await;
        let keeper = Keeper::new(reqwest::Client::new(), &server.uri(), None);
        assert_eq!(
            keeper.workloads().await,
            Err(KeeperError::Refused("a run is going".into()))
        );
    }
}
