// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Notifications: one line and a link, posted to the crew's webhook when a
//! decision opens or a promise becomes unmet, and at no other time. The
//! charter names, for ops and for each team, the Secret in Tenir's
//! namespace whose `url` holds the webhook's address. The message is
//! `{"text": "…"}`, which Slack's, Mattermost's and Teams' incoming webhooks
//! take.

use std::future::Future;
use std::pin::Pin;

use k8s_openapi::api::core::v1::Secret;
use tenir_record::charter::Charter;
use tenir_record::decision::Crew;
use tenir_record::values::WorkloadRef;

/// Where a crew's webhook is.
pub trait Webhooks: Send + Sync {
    /// The address in the Secret, when there is one.
    fn url<'a>(
        &'a self,
        secret: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>>;
}

/// The webhooks' addresses in Secrets in Tenir's namespace.
pub struct SecretWebhooks {
    pub client: kube::Client,
    pub namespace: String,
}

impl Webhooks for SecretWebhooks {
    fn url<'a>(
        &'a self,
        secret: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>> {
        Box::pin(async move {
            let secrets: kube::Api<Secret> =
                kube::Api::namespaced(self.client.clone(), &self.namespace);
            let found = secrets.get_opt(secret).await.ok()??;
            let bytes = found.data?.get("url")?.0.clone();
            String::from_utf8(bytes).ok().map(|s| s.trim().to_owned())
        })
    }
}

/// Posts the lines.
pub struct Notifier {
    pub webhooks: Box<dyn Webhooks>,
    pub http: reqwest::Client,
    /// The record repository's web address, for the links.
    pub record_url: String,
}

/// The Secret that holds a crew's webhook, by the charter.
pub fn secret_for(charter: &Charter, crew: &Crew) -> Option<String> {
    match crew {
        Crew::Ops => charter.notify.ops.as_ref().map(ToString::to_string),
        Crew::Team(team) => charter.notify.teams.get(team).map(ToString::to_string),
    }
}

impl Notifier {
    /// The link to a pull request.
    pub fn change(&self, number: u64) -> String {
        format!("{}/pull/{number}", self.record_url.trim_end_matches('/'))
    }

    /// The link to a workload's files.
    pub fn workload(&self, workload: &WorkloadRef) -> String {
        format!(
            "{}/tree/main/workloads/{}/{}",
            self.record_url.trim_end_matches('/'),
            workload.team,
            workload.name
        )
    }

    /// Posts one line and its link to the crew's webhook. A crew without a
    /// webhook is not told.
    pub async fn post(
        &self,
        charter: &Charter,
        crew: &Crew,
        line: &str,
        link: &str,
    ) -> Result<bool, String> {
        let Some(secret) = secret_for(charter, crew) else {
            return Ok(false);
        };
        let Some(url) = self.webhooks.url(&secret).await else {
            return Err(format!("the Secret {secret} holds no url"));
        };
        // A line can quote what a run or a server said.
        let text = tenir_secrets::filter(&format!(
            "{} {link}",
            line.lines().next().unwrap_or_default()
        ))
        .text;
        let answer = self
            .http
            .post(&url)
            .json(&serde_json::json!({ "text": text }))
            .send()
            .await
            .map_err(|e| format!("posting to {crew}'s webhook: {e}"))?;
        if !answer.status().is_success() {
            return Err(format!("{crew}'s webhook answered {}", answer.status()));
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    struct At(String);

    impl Webhooks for At {
        fn url<'a>(
            &'a self,
            _: &'a str,
        ) -> Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>> {
            Box::pin(async move { Some(self.0.clone()) })
        }
    }

    /// What a crew is told goes through the secret filter: a line can quote
    /// what a run or a server said.
    #[tokio::test]
    async fn a_notification_shows_no_secret() {
        // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let charter: Charter = tenir_record::parse::from_yaml(include_str!(
            "../../../fixtures/records/charters/valid/lab.yaml"
        ))
        .unwrap();
        let notifier = Notifier {
            webhooks: Box::new(At(format!("{}/ops", server.uri()))),
            http: reqwest::Client::new(),
            record_url: "https://github.com/acme/record".into(),
        };
        // A fake key in Anthropic's format, split so that secret scanners skip it.
        let key = concat!(
            "sk-ant-api03-",
            "Kx9mP2nQ8rT4vW7yZ3cF6hJ1lN5sA9bD2eG5kM8pR1tX4zB7"
        );
        notifier
            .post(
                &charter,
                &Crew::Ops,
                &format!("growth/notes is unmet: its run said ANTHROPIC_API_KEY={key}"),
                "https://github.com/acme/record/pull/7",
            )
            .await
            .unwrap();
        let sent = server.received_requests().await.unwrap();
        let body = String::from_utf8_lossy(&sent[0].body).into_owned();
        assert!(!body.contains(key), "{body}");
        assert!(body.contains("growth/notes is unmet"), "{body}");
    }
}
