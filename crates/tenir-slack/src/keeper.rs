// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper, as the Slack process reaches it inside the cluster: what to
//! show, the plain status, and what a person asked for.

use serde::de::DeserializeOwned;
use tenir_chat::{Listing, WorkloadLine};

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
        self.get("/slack/matters").await
    }

    /// Every workload with its state and why.
    pub async fn workloads(&self) -> Result<Vec<WorkloadLine>, KeeperError> {
        self.get("/workloads").await
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, KeeperError> {
        let mut request = self.http.get(format!("{}{path}", self.base));
        if let Some(token) = &self.token {
            request = request.bearer_auth(token.expose());
        }
        let answer = request
            .send()
            .await
            .map_err(|e| KeeperError::Unreachable(e.without_url().to_string()))?;
        read(answer).await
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
            .and(path("/slack/matters"))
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
