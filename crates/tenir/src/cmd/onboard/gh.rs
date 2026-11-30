// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! GitHub's API for the steps that change it, with the token of `gh`. The
//! probe of `discover` has its own client, which only reads. An error names
//! the call and GitHub's message, never the token.

use std::time::Duration;

use anyhow::Context as _;
use reqwest::Method;
use serde_json::Value;

use super::exec::{self, Read};

pub struct GitHub {
    http: reqwest::Client,
    base: String,
    token: String,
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

impl GitHub {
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
            token: token.to_owned(),
        })
    }

    pub async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> anyhow::Result<Answer> {
        let mut request = self
            .http
            .request(method.clone(), format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .header("user-agent", "tenir");
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(|e| {
            anyhow::anyhow!(
                "{method} {path}: GitHub did not answer: {}",
                e.without_url()
            )
        })?;
        let status = response.status().as_u16();
        let body = response.json().await.unwrap_or(Value::Null);
        Ok(Answer { status, body })
    }

    pub async fn get(&self, path: &str) -> anyhow::Result<Answer> {
        self.call(Method::GET, path, None).await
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
