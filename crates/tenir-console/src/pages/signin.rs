// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The sign-in's pages: "Sign in with GitHub", the way back from GitHub,
//! and signing out. What each moment says is in the pages spec's section
//! 11.

use std::sync::Arc;

use axum::Form;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use crate::server::{Console, cookie, form_is_ours, see_other};
use crate::signin::{NotStarted, Outcome, encoded, finish, local, refused};

#[derive(Debug, Default, Deserialize)]
pub struct Asked {
    #[serde(default)]
    next: Option<String>,
    #[serde(default)]
    said: Option<String>,
}

#[derive(Serialize)]
struct SignInPage {
    title: &'static str,
    shell: Option<()>,
    cluster: String,
    said: Option<String>,
    limited: Option<String>,
    start: String,
}

fn start_link(next: Option<&str>) -> String {
    match next.and_then(local).filter(|n| n != "/") {
        Some(next) => format!("/sign-in/github?next={}", encoded(&next)),
        None => "/sign-in/github".to_owned(),
    }
}

/// The sign-in page, with what happened before, in a person's words.
pub fn sign_in(
    console: &Console,
    status: StatusCode,
    said: Option<String>,
    next: Option<&str>,
) -> Response {
    let limited = console.sign_ins.limited().map(|until| {
        format!(
            "Too many sign-ins failed in the last minutes. Sign in again after {}.",
            crate::pages::clock(until, jiff::Timestamp::now())
        )
    });
    console.views.page(
        status,
        "sign-in.html",
        &SignInPage {
            title: "Sign in",
            shell: None,
            cluster: console.config.cluster.clone(),
            said,
            limited,
            start: start_link(next),
        },
    )
}

/// `GET /sign-in`.
pub async fn page(
    State(console): State<Arc<Console>>,
    headers: HeaderMap,
    Query(asked): Query<Asked>,
) -> Response {
    if console.reader(&headers).is_some() {
        return see_other(
            asked
                .next
                .as_deref()
                .and_then(local)
                .as_deref()
                .unwrap_or("/"),
        );
    }
    let said = match asked.said.as_deref() {
        Some("ended") => Some(
            "Your session ended, after eight hours or because the console restarted. Sign in again."
                .to_owned(),
        ),
        Some("out") => Some("You are signed out.".to_owned()),
        _ => None,
    };
    sign_in(&console, StatusCode::OK, said, asked.next.as_deref())
}

/// `GET /sign-in/github`: to GitHub, with a state that only this browser
/// can bring back.
pub async fn start(State(console): State<Arc<Console>>, Query(asked): Query<Asked>) -> Response {
    match console
        .sign_ins
        .start(&console.config, asked.next.as_deref().unwrap_or("/"))
    {
        Ok(started) => {
            let mut response = see_other(&started.authorize);
            let binding = console.cookie(console.binding_cookie(), &started.binding, "Lax", 600);
            if let Ok(value) = HeaderValue::from_str(&binding) {
                response.headers_mut().append(header::SET_COOKIE, value);
            }
            response
        }
        Err(NotStarted::Limited { .. }) => {
            sign_in(&console, StatusCode::TOO_MANY_REQUESTS, None, None)
        }
        Err(NotStarted::Busy) => sign_in(
            &console,
            StatusCode::SERVICE_UNAVAILABLE,
            Some("Too many sign-ins are under way. Try again in a few minutes.".into()),
            asked.next.as_deref(),
        ),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct Callback {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Serialize)]
struct Refused {
    title: &'static str,
    shell: Option<()>,
    cluster: String,
    login: String,
    repository: String,
    start: String,
}

fn not_signed_in(console: &Console, why: &str) -> Response {
    console.sign_ins.failed();
    let mut response = sign_in(
        console,
        StatusCode::UNAUTHORIZED,
        Some(format!("GitHub did not sign you in: {why}. Try again.")),
        None,
    );
    clear(console, &mut response, console.binding_cookie());
    response
}

fn clear(console: &Console, response: &mut Response, name: &str) {
    let gone = console.cookie(name, "", "Lax", 0);
    if let Ok(value) = HeaderValue::from_str(&gone) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

/// `GET /github/callback`: where GitHub sends people back.
pub async fn callback(
    State(console): State<Arc<Console>>,
    headers: HeaderMap,
    Query(back): Query<Callback>,
) -> Response {
    if let Some(error) = back.error.as_deref() {
        return not_signed_in(&console, &refused(error));
    }
    let (Some(code), Some(state)) = (back.code.as_deref(), back.state.as_deref()) else {
        return not_signed_in(&console, "GitHub's answer carried no code");
    };
    let binding = cookie(&headers, console.binding_cookie());
    let Some(returned) = console.sign_ins.take(state, binding.as_deref()) else {
        return not_signed_in(
            &console,
            "the sign-in was not started in this browser, or took longer than ten minutes",
        );
    };
    match finish(&console.github, &console.config, code, &returned.verifier).await {
        Outcome::Reader { login, token } => {
            // The token stays only where people may act in their own name:
            // the charter's switch, as the pack rendered it and as the
            // keeper reads the charter now. Otherwise it is forgotten here.
            let acts = console.config.act_for_people
                && console
                    .keeper
                    .listing()
                    .await
                    .is_ok_and(|listing| listing.act_for_people);
            let opened = console.sessions.open(&login, acts.then_some(token));
            eprintln!("tenir console: {login} signed in");
            let mut response = console.views.onward(
                "Signed in",
                &format!("Signed in as {login}."),
                &returned.next,
            );
            let session = console.cookie(
                console.session_cookie(),
                &opened.cookie,
                "Strict",
                crate::sessions::LASTS.as_secs(),
            );
            if let Ok(value) = HeaderValue::from_str(&session) {
                response.headers_mut().append(header::SET_COOKIE, value);
            }
            clear(&console, &mut response, console.binding_cookie());
            response
        }
        Outcome::CannotRead { login } => {
            console.sign_ins.failed();
            eprintln!(
                "tenir console: {login} cannot read {}, so they got no session",
                console.config.repository
            );
            let mut response = console.views.page(
                StatusCode::FORBIDDEN,
                "refused.html",
                &Refused {
                    title: "Not for this account",
                    shell: None,
                    cluster: console.config.cluster.clone(),
                    login,
                    repository: console.config.repository.to_string(),
                    start: start_link(None),
                },
            );
            clear(&console, &mut response, console.binding_cookie());
            response
        }
        Outcome::NotSignedIn { why } => not_signed_in(&console, &why),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct SignOut {
    #[serde(default)]
    form: String,
}

/// `POST /sign-out`: ends the session, with its sign-in.
pub async fn sign_out(
    State(console): State<Arc<Console>>,
    headers: HeaderMap,
    Form(asked): Form<SignOut>,
) -> Response {
    let Some(reader) = console.reader(&headers) else {
        return see_other("/sign-in");
    };
    if !form_is_ours(&console, &headers, &reader, &asked.form) {
        return (
            StatusCode::FORBIDDEN,
            "This form did not come from the console's own page.\n",
        )
            .into_response();
    }
    console.sessions.end(&reader.cookie);
    eprintln!("tenir console: {} signed out", reader.login());
    let mut response = see_other("/sign-in?said=out");
    let gone = console.cookie(console.session_cookie(), "", "Strict", 0);
    if let Ok(value) = HeaderValue::from_str(&gone) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}
