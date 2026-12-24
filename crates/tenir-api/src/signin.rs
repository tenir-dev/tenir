// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A person's sign-in at GitHub, through the device flow of the team's own
//! `tenir` GitHub App: the person opens a page and types a code, and the
//! token comes once they have. What they may then do comes from the
//! charter, by the login GitHub gives.
//!
//! The flow is in two halves, so that a code can be shown to the person in
//! one place, such as a Slack message, while the token is waited for in
//! another.

use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// A person's sign-in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignIn {
    pub login: String,
    pub client_id: String,
    pub github: String,
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// When the token expires, in seconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

/// A device flow under way: the page and the code to show, and what to
/// wait with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub page: String,
    pub code: String,
    device: String,
    interval: u64,
    github: String,
    api: String,
    client_id: String,
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// A form, as `application/x-www-form-urlencoded`.
fn encoded(form: &[(&str, &str)]) -> String {
    let escape = |text: &str| -> String {
        text.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect()
    };
    form.iter()
        .map(|(k, v)| format!("{}={}", escape(k), escape(v)))
        .collect::<Vec<_>>()
        .join("&")
}

async fn post(client: &reqwest::Client, url: &str, form: &[(&str, &str)]) -> anyhow::Result<Value> {
    Ok(client
        .post(url)
        .header("accept", "application/json")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(encoded(form))
        .send()
        .await
        .with_context(|| format!("reaching {url}"))?
        .json()
        .await?)
}

fn token_from(answer: &Value) -> Option<(String, Option<String>, Option<i64>)> {
    let token = answer["access_token"].as_str()?.to_owned();
    let refresh = answer["refresh_token"].as_str().map(str::to_owned);
    let expires = answer["expires_in"].as_i64().map(|s| now() + s);
    Some((token, refresh, expires))
}

/// Starts the device flow: the page and the code to show the person.
pub async fn start(github: &str, api: &str, client_id: &str) -> anyhow::Result<Started> {
    let client = reqwest::Client::new();
    let code = post(
        &client,
        &format!("{github}/login/device/code"),
        &[("client_id", client_id)],
    )
    .await?;
    let device = code["device_code"]
        .as_str()
        .with_context(|| format!("GitHub gave no device code: {code}"))?;
    Ok(Started {
        page: code["verification_uri"]
            .as_str()
            .unwrap_or("https://github.com/login/device")
            .to_owned(),
        code: code["user_code"].as_str().unwrap_or_default().to_owned(),
        device: device.to_owned(),
        interval: code["interval"].as_u64().unwrap_or(5),
        github: github.to_owned(),
        api: api.to_owned(),
        client_id: client_id.to_owned(),
    })
}

/// Waits until the person has typed the code, and gives their sign-in.
pub async fn finish(started: &Started) -> anyhow::Result<SignIn> {
    let client = reqwest::Client::new();
    let mut interval = started.interval;
    let answer = loop {
        tokio::time::sleep(Duration::from_secs(interval)).await;
        let answer = post(
            &client,
            &format!("{}/login/oauth/access_token", started.github),
            &[
                ("client_id", started.client_id.as_str()),
                ("device_code", started.device.as_str()),
                ("grant_type", DEVICE_GRANT),
            ],
        )
        .await?;
        match answer["error"].as_str() {
            None => break answer,
            Some("authorization_pending") => {}
            Some("slow_down") => interval += 5,
            Some("expired_token") => bail!("the code expired before it was entered"),
            Some("access_denied") => bail!("the sign-in was refused"),
            Some(other) => bail!("GitHub refused the sign-in: {other}"),
        }
    };
    let (token, refresh_token, expires_at) =
        token_from(&answer).with_context(|| format!("GitHub gave no token: {answer}"))?;
    let user: Value = client
        .get(format!("{}/user", started.api))
        .bearer_auth(&token)
        .header("user-agent", "tenir")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(SignIn {
        login: user["login"]
            .as_str()
            .context("GitHub names no login")?
            .to_owned(),
        client_id: started.client_id.clone(),
        github: started.github.clone(),
        token,
        refresh_token,
        expires_at,
    })
}

/// How long before its end a sign-in is renewed: a command that waits on
/// GitHub for a while holds one token for the whole wait.
const RENEW_BEFORE: i64 = 30 * 60;

/// Whether the sign-in has a refresh token and is at its end or about to
/// be. Without a refresh token or an end, it never is.
pub fn is_due(sign_in: &SignIn) -> bool {
    sign_in.refresh_token.is_some()
        && sign_in
            .expires_at
            .is_some_and(|at| at <= now() + RENEW_BEFORE)
}

/// Whether the token has ended: it is past its end, not just near it.
pub fn has_ended(sign_in: &SignIn) -> bool {
    sign_in.expires_at.is_some_and(|at| at <= now())
}

/// The sign-in with a fresh token, renewed with its refresh token when it
/// has expired or is about to.
pub async fn renewed(sign_in: SignIn) -> anyhow::Result<SignIn> {
    renewed_with(sign_in, None).await
}

/// GitHub gave no answer to a renewal: nothing is wrong with the sign-in.
#[derive(Debug, thiserror::Error)]
#[error("the sign-in is due for renewal, but GitHub could not be reached: {why}")]
pub struct Unreached {
    /// Whether the request never left, so that it may be made again: a
    /// refresh token works once.
    pub never_sent: bool,
    pub why: String,
}

/// The same, with the app's client secret when there is one. GitHub renews
/// a sign-in that the app's own page made, through its install, only with
/// the secret, as it exchanged its first code.
pub async fn renewed_with(sign_in: SignIn, secret: Option<&str>) -> anyhow::Result<SignIn> {
    let Some(refresh) = sign_in.refresh_token.clone().filter(|_| is_due(&sign_in)) else {
        return Ok(sign_in);
    };
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(60))
        .build()?;
    let mut form = vec![
        ("client_id", sign_in.client_id.as_str()),
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh.as_str()),
    ];
    if let Some(secret) = secret {
        form.push(("client_secret", secret));
    }
    let url = format!("{}/login/oauth/access_token", sign_in.github);
    let response = client
        .post(&url)
        .header("accept", "application/json")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(encoded(&form))
        .send()
        .await
        .map_err(|e| Unreached {
            never_sent: e.is_connect(),
            why: tenir_githost::patience::why_unanswered(&e.without_url()),
        })?;
    let status = response.status();
    // An answer that is not JSON, such as a 401 page, is a refusal too.
    let answer: Value = response.json().await.unwrap_or(Value::Null);
    // Only GitHub's error is told: an answer can hold a token.
    let (token, refresh_token, expires_at) = token_from(&answer).with_context(|| {
        format!(
            "the sign-in ended and could not be renewed (GitHub said: {})",
            answer["error_description"]
                .as_str()
                .or(answer["error"].as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("answer {}", status.as_u16()))
        )
    })?;
    Ok(SignIn {
        token,
        refresh_token: refresh_token.or(Some(refresh)),
        expires_at,
        ..sign_in
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_string_contains, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn a_code_is_shown_and_the_sign_in_comes_once_it_is_entered() {
        let server = MockServer::start().await;
        Mock::given(path("/login/device/code"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "device_code": "dev-1", "user_code": "WDJB-MJHT",
                "verification_uri": "https://github.com/login/device", "interval": 0,
            })))
            .mount(&server)
            .await;
        Mock::given(path("/login/oauth/access_token"))
            .and(body_string_contains("device_code=dev-1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "error": "authorization_pending" })),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(path("/login/oauth/access_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "ghu_person", "refresh_token": "ghr_person", "expires_in": 28800,
            })))
            .mount(&server)
            .await;
        Mock::given(path("/user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "login": "alice" })))
            .mount(&server)
            .await;
        let started = start(&server.uri(), &server.uri(), "Iv1.client")
            .await
            .unwrap();
        assert_eq!(started.code, "WDJB-MJHT");
        let sign_in = finish(&started).await.unwrap();
        assert_eq!(sign_in.login, "alice");
        assert_eq!(sign_in.token, "ghu_person");
    }

    #[tokio::test]
    async fn a_refused_or_expired_code_says_so() {
        let server = MockServer::start().await;
        Mock::given(path("/login/device/code"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "device_code": "dev-1", "user_code": "X", "interval": 0,
            })))
            .mount(&server)
            .await;
        Mock::given(path("/login/oauth/access_token"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "error": "expired_token" })),
            )
            .mount(&server)
            .await;
        let started = start(&server.uri(), &server.uri(), "Iv1.client")
            .await
            .unwrap();
        let failed = finish(&started).await.unwrap_err();
        assert_eq!(failed.to_string(), "the code expired before it was entered");
    }

    fn expired(github: &str) -> SignIn {
        SignIn {
            login: "alice".into(),
            client_id: "Iv23li.client".into(),
            github: github.into(),
            token: "ghu_old".into(),
            refresh_token: Some("ghr_old".into()),
            expires_at: Some(now() - 1),
        }
    }

    #[tokio::test]
    async fn an_expired_sign_in_is_renewed_with_the_secret_when_there_is_one() {
        let server = MockServer::start().await;
        Mock::given(path("/login/oauth/access_token"))
            .and(body_string_contains("grant_type=refresh_token"))
            .and(body_string_contains("refresh_token=ghr_old"))
            .and(body_string_contains("client_secret=the-app-s-secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "ghu_new", "refresh_token": "ghr_new", "expires_in": 28800,
            })))
            .mount(&server)
            .await;
        let fresh = renewed_with(expired(&server.uri()), Some("the-app-s-secret"))
            .await
            .unwrap();
        assert_eq!(
            (fresh.token.as_str(), fresh.refresh_token.as_deref()),
            ("ghu_new", Some("ghr_new"))
        );
        assert!(fresh.expires_at.is_some_and(|at| at > now() + 28_000));
        // Without the secret, the form has none.
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let bare = MockServer::start().await;
        Mock::given(path("/login/oauth/access_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "ghu_new", "expires_in": 28800,
            })))
            .mount(&bare)
            .await;
        let fresh = renewed(expired(&bare.uri())).await.unwrap();
        assert_eq!(fresh.refresh_token.as_deref(), Some("ghr_old"));
        let body =
            String::from_utf8(bare.received_requests().await.unwrap()[0].body.clone()).unwrap();
        assert!(!body.contains("client_secret"), "{body}");
    }

    #[tokio::test]
    async fn a_refused_renewal_tells_github_s_error_and_never_a_token() {
        let server = MockServer::start().await;
        Mock::given(path("/login/oauth/access_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": "incorrect_client_credentials",
                "error_description": "The client_id and/or client_secret passed are incorrect.",
                "refresh_token": "ghr_never_to_be_told",
            })))
            .mount(&server)
            .await;
        let failed = renewed_with(expired(&server.uri()), Some("wrong"))
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(
            failed,
            "the sign-in ended and could not be renewed (GitHub said: The client_id and/or client_secret passed are incorrect.)"
        );
        assert!(!failed.contains("ghr_"), "{failed}");
    }
}
