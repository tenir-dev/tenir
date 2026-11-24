// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The console's routes: every page but the sign-in leads to it without a
//! session, a link from another site asks again from here, and every answer
//! carries the headers that guard the address.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{ask, decoded, get, post, sign_in, text, world};

#[tokio::test]
async fn every_page_but_the_sign_in_leads_to_it_without_a_session() {
    let world = world(false).await;
    let home = get(&world.app, "/", &[]).await;
    assert_eq!(home.status, StatusCode::SEE_OTHER);
    assert_eq!(home.location(), "/sign-in");
    for page in [
        "/platform",
        "/decisions/20261120t070003-release-notes-memory",
        "/search?q=memory",
        "/nothing-here",
    ] {
        let answer = get(&world.app, page, &[]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{page}");
        assert!(
            answer.location().starts_with("/sign-in?next=%2F"),
            "{page}: {}",
            answer.location()
        );
    }
    let page = get(&world.app, "/sign-in", &[]).await;
    assert_eq!(page.status, StatusCode::OK);
    let read = text(&page.body);
    assert!(read.contains("lab Tenir keeps the AI workloads of this cluster working. Sign in with GitHub to see them."), "{read}");
    assert!(decoded(&page.body).contains(r#"href="/sign-in/github""#));
    // A form without a session does nothing.
    let out = post(&world.app, "/sign-out", None, &[("form", "anything")]).await;
    assert_eq!(out.status, StatusCode::SEE_OTHER);
    assert_eq!(out.location(), "/sign-in");
    // The health address and the console's own files need no session.
    assert_eq!(
        get(&world.app, "/healthz", &[]).await.status,
        StatusCode::OK
    );
    let css = get(&world.app, "/assets/console.css", &[]).await;
    assert_eq!(css.status, StatusCode::OK);
    assert!(
        css.headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/css")
    );
    let script = get(&world.app, "/assets/console.js", &[]).await;
    assert!(
        script.headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
    );
}

#[tokio::test]
async fn a_link_from_another_site_asks_again_from_here_where_the_cookie_comes() {
    let world = world(false).await;
    let request = Request::get("/decisions")
        .header("sec-fetch-site", "cross-site")
        .body(Body::empty())
        .unwrap();
    let again = ask(&world.app, request).await;
    assert_eq!(again.status, StatusCode::OK);
    assert!(
        decoded(&again.body).contains(r#"<meta http-equiv="refresh" content="0; url=/decisions">"#),
        "{}",
        again.body
    );
}

#[tokio::test]
async fn every_answer_carries_the_headers_that_guard_the_address() {
    let world = world(false).await;
    let cookie = sign_in(&world, "alice").await;
    let mut answers = Vec::new();
    for path in [
        "/sign-in",
        "/healthz",
        "/robots.txt",
        "/assets/console.css",
        "/nothing",
    ] {
        answers.push((path, get(&world.app, path, &[]).await));
    }
    for path in ["/", "/nothing"] {
        answers.push((
            path,
            get(&world.app, path, &[("__Host-tenir", &cookie)]).await,
        ));
    }
    for (path, answer) in &answers {
        let header = |name: &str| {
            answer
                .headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_else(|| panic!("{path}: no {name}"))
                .to_owned()
        };
        let policy = header("content-security-policy");
        for rule in [
            "default-src 'none'",
            "script-src 'self'",
            "style-src 'self'",
            "frame-ancestors 'none'",
            "form-action 'self'",
            "base-uri 'none'",
        ] {
            assert!(policy.contains(rule), "{path}: {policy}");
        }
        assert!(!policy.contains("unsafe"), "{path}: {policy}");
        assert_eq!(header("x-frame-options"), "DENY", "{path}");
        assert_eq!(header("x-content-type-options"), "nosniff", "{path}");
        assert_eq!(header("x-robots-tag"), "noindex, nofollow", "{path}");
        assert_eq!(
            header("strict-transport-security"),
            "max-age=31536000",
            "{path}"
        );
        assert_eq!(header("referrer-policy"), "same-origin", "{path}");
    }
    let home = &answers[5].1;
    assert_eq!(home.status, StatusCode::OK);
    assert_eq!(
        home.headers["cache-control"], "no-store",
        "a page is never kept"
    );
    let robots = get(&world.app, "/robots.txt", &[]).await;
    assert_eq!(robots.body, "User-agent: *\nDisallow: /\n");
}

#[tokio::test]
async fn the_pages_load_nothing_from_another_host() {
    let world = world(false).await;
    let cookie = sign_in(&world, "alice").await;
    for page in [
        get(&world.app, "/sign-in", &[]).await,
        get(&world.app, "/", &[("__Host-tenir", &cookie)]).await,
    ] {
        let body = decoded(&page.body);
        for attribute in ["src=\"", "href=\""] {
            for value in body.split(attribute).skip(1) {
                let value = value.split('"').next().unwrap();
                assert!(
                    value.starts_with('/') || value.starts_with('#'),
                    "{attribute}{value}"
                );
            }
        }
        assert!(!page.body.contains(" style=\""), "no style attribute");
        assert!(!page.body.contains("<script>"), "no inline script");
    }
}
