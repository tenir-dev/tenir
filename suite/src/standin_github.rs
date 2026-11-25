// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A stand-in for GitHub's sign-in, for the console's scenario: the
//! authorisation page, which signs in whoever the scenario says is at the
//! browser and sends them back with a code; the exchange of that code,
//! which checks the client secret and the PKCE verifier; who the person
//! is; and whether they can read the record repository.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Default)]
struct Inner {
    /// Who is at the browser, as GitHub's own sign-in would know them.
    at_browser: String,
    /// The logins that may read the record repository.
    readers: Vec<String>,
    /// The codes given, with their person and their challenge.
    codes: HashMap<String, (String, String)>,
    secret: String,
    exchanged: Vec<String>,
}

/// The stand-in, and what the scenario tells it.
#[derive(Clone, Default)]
pub struct GitHub(Arc<Mutex<Inner>>);

impl GitHub {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The person GitHub signs in from now on.
    pub fn sign_in_as(&self, login: &str) {
        self.lock().at_browser = login.to_owned();
    }

    /// The people who can read the record repository.
    pub fn readers(&self, logins: &[&str]) {
        self.lock().readers = logins.iter().map(|l| (*l).to_owned()).collect();
    }

    /// The logins whose codes were exchanged, in order.
    pub fn exchanged(&self) -> Vec<String> {
        self.lock().exchanged.clone()
    }
}

/// The PKCE challenge of a verifier: its SHA-256, in base64url without
/// padding.
fn challenge_of(verifier: &str) -> String {
    base64::Engine::encode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        Sha256::digest(verifier.as_bytes()),
    )
}

/// Starts the stand-in on this machine with the app's client secret, and
/// gives its address.
pub async fn start(secret: &str) -> anyhow::Result<(GitHub, String)> {
    let github = GitHub::default();
    github.lock().secret = secret.to_owned();
    let app = Router::new()
        .route("/login/oauth/authorize", get(authorize))
        .route("/login/oauth/access_token", post(exchange))
        .route("/user", get(user))
        .route("/repos/{owner}/{repo}", get(repository))
        .with_state(github.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok((github, address))
}

async fn authorize(
    State(github): State<GitHub>,
    Query(asked): Query<HashMap<String, String>>,
) -> Response {
    let (Some(back), Some(state), Some(challenge)) = (
        asked.get("redirect_uri"),
        asked.get("state"),
        asked.get("code_challenge"),
    ) else {
        return (
            StatusCode::BAD_REQUEST,
            "redirect_uri, state and code_challenge are needed",
        )
            .into_response();
    };
    if asked.get("code_challenge_method").map(String::as_str) != Some("S256") {
        return (StatusCode::BAD_REQUEST, "only S256").into_response();
    }
    let mut inner = github.lock();
    let code = format!("code-{}", inner.codes.len() + 1);
    let login = inner.at_browser.clone();
    inner.codes.insert(code.clone(), (login, challenge.clone()));
    let to = format!("{back}?code={code}&state={state}");
    (StatusCode::FOUND, [(header::LOCATION, to)]).into_response()
}

async fn exchange(State(github): State<GitHub>, body: String) -> Response {
    let form: HashMap<String, String> = body
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.to_owned(), decode(v)))
        .collect();
    let mut inner = github.lock();
    if form.get("client_secret") != Some(&inner.secret) {
        return axum::Json(json!({ "error": "incorrect_client_credentials" })).into_response();
    }
    let Some((login, challenge)) = form.get("code").and_then(|c| inner.codes.remove(c)) else {
        return axum::Json(json!({ "error": "bad_verification_code" })).into_response();
    };
    let verifier = form.get("code_verifier").cloned().unwrap_or_default();
    if challenge_of(&verifier) != challenge {
        return axum::Json(json!({ "error": "bad_verification_code" })).into_response();
    }
    inner.exchanged.push(login.clone());
    axum::Json(json!({ "access_token": format!("ghu_{login}"), "expires_in": 28800, "token_type": "bearer", "scope": "" })).into_response()
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("00");
                out.push(u8::from_str_radix(hex, 16).unwrap_or(b'?'));
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn login_of(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ghu_")
        .map(str::to_owned)
}

async fn user(headers: HeaderMap) -> Response {
    match login_of(&headers) {
        Some(login) => axum::Json(json!({ "login": login, "id": 1000 })).into_response(),
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

async fn repository(
    State(github): State<GitHub>,
    headers: HeaderMap,
    Path((owner, repo)): Path<(String, String)>,
) -> Response {
    let Some(login) = login_of(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if github.lock().readers.contains(&login) {
        let body: Value = json!({ "full_name": format!("{owner}/{repo}"), "permissions": { "pull": true, "push": false, "admin": false } });
        axum::Json(body).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            axum::Json(json!({ "message": "Not Found" })),
        )
            .into_response()
    }
}
