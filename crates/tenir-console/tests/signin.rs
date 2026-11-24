// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! "Sign in with GitHub" against a stand-in GitHub: only a person who can
//! read the record repository gets a session; a code for another state,
//! or from another browser, is refused; with the switch off no token stays
//! in the console's memory; and no token reaches a page or a cookie.

mod common;

use axum::http::StatusCode;
use common::{decoded, get, param, person, post, sign_in, text, world, world_with};
use tenir_console::signin::{MOST_FAILURES, challenge};

#[tokio::test]
async fn a_reader_of_the_record_gets_a_session_and_the_console_keeps_no_token() {
    let world = world(false).await;
    person(&world.github, "alice", true).await;
    let started = get(&world.app, "/sign-in/github?next=%2Fdecisions", &[]).await;
    assert_eq!(started.status, StatusCode::SEE_OTHER);
    let to = started.location().to_owned();
    assert!(to.starts_with(&format!("{}/login/oauth/authorize?client_id=Iv1.console&redirect_uri=https%3A%2F%2Ftenir.example.com%2Fgithub%2Fcallback&state=", world.github.uri())), "{to}");
    assert_eq!(param(&to, "code_challenge_method"), "S256");
    let (binding, header) = started.cookie("__Host-tenir-signin").unwrap();
    assert!(
        header.contains("HttpOnly") && header.contains("Secure") && header.contains("Max-Age=600"),
        "{header}"
    );
    let back = get(
        &world.app,
        &format!(
            "/github/callback?code=code-alice&state={}",
            param(&to, "state")
        ),
        &[("__Host-tenir-signin", &binding)],
    )
    .await;
    assert_eq!(back.status, StatusCode::OK, "{}", back.body);
    assert!(text(&back.body).contains("Signed in as alice."));
    assert!(
        decoded(&back.body).contains("url=/decisions"),
        "back where they were going"
    );
    let (cookie, header) = back.cookie("__Host-tenir").unwrap();
    for part in [
        "Path=/",
        "HttpOnly",
        "SameSite=Strict",
        "Secure",
        "Max-Age=28800",
    ] {
        assert!(header.contains(part), "{header}");
    }
    let (gone, _) = back.cookie("__Host-tenir-signin").unwrap();
    assert!(gone.is_empty(), "the binding is spent");
    // The exchange carried the secret and the verifier of the challenge.
    let exchange = world
        .github
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.url.path() == "/login/oauth/access_token")
        .unwrap();
    let form = String::from_utf8(exchange.body).unwrap();
    assert!(form.contains("client_secret=console-client-secret"));
    let verifier = param(&format!("?{form}"), "code_verifier");
    assert_eq!(challenge(&verifier), param(&to, "code_challenge"));
    // The session reads the pages, and no token stayed.
    let home = get(&world.app, "/", &[("__Host-tenir", &cookie)]).await;
    assert_eq!(home.status, StatusCode::OK);
    assert!(text(&home.body).contains("alice"));
    assert_eq!(world.console.sessions.len(), 1);
    assert_eq!(
        world.console.sessions.tokens_held(),
        0,
        "with the switch off, the token is forgotten"
    );
    for answer in [&started, &back, &home] {
        assert!(!answer.body.contains("ghu_alice") && !answer.body.contains("ghr_alice"));
        for value in answer.headers.values() {
            assert!(!value.to_str().unwrap_or("").contains("ghu_"), "{value:?}");
        }
    }
}

#[tokio::test]
async fn a_person_who_cannot_read_the_record_gets_no_session_and_reads_why() {
    let world = world(false).await;
    person(&world.github, "mallory", false).await;
    let started = get(&world.app, "/sign-in/github", &[]).await;
    let (binding, _) = started.cookie("__Host-tenir-signin").unwrap();
    let back = get(
        &world.app,
        &format!(
            "/github/callback?code=code-mallory&state={}",
            param(started.location(), "state")
        ),
        &[("__Host-tenir-signin", &binding)],
    )
    .await;
    assert_eq!(back.status, StatusCode::FORBIDDEN);
    assert!(
        text(&back.body).contains("Your GitHub account, mallory, cannot read acme/record, so this console shows you nothing. Ops give you read access on GitHub."),
        "{}",
        text(&back.body)
    );
    assert!(back.cookie("__Host-tenir").is_none());
    assert!(world.console.sessions.is_empty());
}

#[tokio::test]
async fn a_code_for_another_state_or_from_another_browser_is_refused() {
    let world = world(false).await;
    person(&world.github, "alice", true).await;
    let started = get(&world.app, "/sign-in/github", &[]).await;
    let (binding, _) = started.cookie("__Host-tenir-signin").unwrap();
    let state = param(started.location(), "state");
    // A state that the console never gave.
    let forged = get(
        &world.app,
        "/github/callback?code=code-alice&state=another-state",
        &[("__Host-tenir-signin", &binding)],
    )
    .await;
    assert_eq!(forged.status, StatusCode::UNAUTHORIZED);
    assert!(text(&forged.body).contains("GitHub did not sign you in: the sign-in was not started in this browser, or took longer than ten minutes. Try again."));
    // The right state, brought by another browser, which lacks the cookie.
    let elsewhere = get(
        &world.app,
        &format!("/github/callback?code=code-alice&state={state}"),
        &[],
    )
    .await;
    assert_eq!(elsewhere.status, StatusCode::UNAUTHORIZED);
    // And the state is spent: the right browser cannot use it after.
    let late = get(
        &world.app,
        &format!("/github/callback?code=code-alice&state={state}"),
        &[("__Host-tenir-signin", &binding)],
    )
    .await;
    assert_eq!(late.status, StatusCode::UNAUTHORIZED);
    assert!(world.console.sessions.is_empty());
    let asked: Vec<String> = world
        .github
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.url.path().to_owned())
        .collect();
    assert!(asked.is_empty(), "GitHub was not asked: {asked:?}");
}

#[tokio::test]
async fn github_s_refusal_reads_in_plain_words() {
    let world = world(false).await;
    let started = get(&world.app, "/sign-in/github", &[]).await;
    let (binding, _) = started.cookie("__Host-tenir-signin").unwrap();
    let back = get(
        &world.app,
        &format!(
            "/github/callback?error=access_denied&state={}",
            param(started.location(), "state")
        ),
        &[("__Host-tenir-signin", &binding)],
    )
    .await;
    assert_eq!(back.status, StatusCode::UNAUTHORIZED);
    assert!(
        text(&back.body)
            .contains("GitHub did not sign you in: you did not authorise Tenir's app. Try again.")
    );
}

#[tokio::test]
async fn with_the_switch_on_the_token_stays_for_the_session_and_goes_with_it() {
    let world = world(true).await;
    let cookie = sign_in(&world, "alice").await;
    assert_eq!(world.console.sessions.tokens_held(), 1);
    let home = get(&world.app, "/", &[("__Host-tenir", &cookie)]).await;
    let form = home
        .body
        .split(r#"name="form" value=""#)
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_owned();
    // A form without its session's token does nothing.
    let forged = post(
        &world.app,
        "/sign-out",
        Some(&cookie),
        &[("form", "forged")],
    )
    .await;
    assert_eq!(forged.status, StatusCode::FORBIDDEN);
    assert_eq!(world.console.sessions.len(), 1);
    let out = post(&world.app, "/sign-out", Some(&cookie), &[("form", &form)]).await;
    assert_eq!(out.status, StatusCode::SEE_OTHER);
    assert_eq!(out.location(), "/sign-in?said=out");
    assert!(world.console.sessions.is_empty());
    assert_eq!(world.console.sessions.tokens_held(), 0);
    let signed_out = get(&world.app, "/sign-in?said=out", &[]).await;
    assert!(text(&signed_out.body).contains("You are signed out."));
    // The cookie names no session any more.
    let ended = get(&world.app, "/", &[("__Host-tenir", &cookie)]).await;
    assert_eq!(ended.location(), "/sign-in?said=ended");
    let page = get(&world.app, ended.location(), &[]).await;
    assert!(text(&page.body).contains(
        "Your session ended, after eight hours or because the console restarted. Sign in again."
    ));
}

#[tokio::test]
async fn the_switch_is_on_only_when_the_keeper_reads_it_on_too() {
    // Rendered on, but the charter on main says off: no token is kept.
    let world = world_with(true, false).await;
    sign_in(&world, "alice").await;
    assert_eq!(world.console.sessions.tokens_held(), 0);
    // Rendered off, whatever the keeper says.
    let world = world_with(false, true).await;
    sign_in(&world, "alice").await;
    assert_eq!(world.console.sessions.tokens_held(), 0);
}

#[tokio::test]
async fn a_switch_turned_off_forgets_the_sign_ins_at_the_next_page() {
    let world = world(true).await;
    let cookie = sign_in(&world, "alice").await;
    assert_eq!(world.console.sessions.tokens_held(), 1);
    let keeper = world.keeper.as_ref().unwrap();
    keeper.reset().await;
    common::keeper(keeper, false).await;
    get(&world.app, "/", &[("__Host-tenir", &cookie)]).await;
    assert_eq!(world.console.sessions.tokens_held(), 0);
}

#[tokio::test]
async fn failed_sign_ins_are_limited() {
    let world = world(false).await;
    for _ in 0..MOST_FAILURES {
        let back = get(&world.app, "/github/callback?code=x&state=forged", &[]).await;
        assert_eq!(back.status, StatusCode::UNAUTHORIZED);
    }
    let limited = get(&world.app, "/sign-in/github", &[]).await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(
        text(&limited.body)
            .contains("Too many sign-ins failed in the last minutes. Sign in again after")
    );
    let page = get(&world.app, "/sign-in", &[]).await;
    assert!(
        !decoded(&page.body).contains(r#"href="/sign-in/github""#),
        "no button while it is limited"
    );
}
