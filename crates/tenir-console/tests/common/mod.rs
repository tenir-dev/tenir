// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A console between stand-ins: GitHub, where people sign in, and the
//! keeper, which answers what the pages read.

// Each test binary uses only part of this module.
#![allow(dead_code)]

pub mod standin;

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use serde_json::{Value, json};
use tenir_console::keeper::Keeper;
use tenir_console::server::{Console, router};
use tenir_console::{Config, Repository, Secret};
use tenir_record::values::ConsoleAddress;
use tower::ServiceExt;
use wiremock::matchers::{body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

pub const ADDRESS: &str = "https://tenir.example.com";
pub const KEEPER_TOKEN: &str = "console-to-keeper";

pub fn root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The charter of the fixture tree `lab`: avery is ops, alice and bob are
/// on growth, carol on claims.
pub fn charter() -> String {
    std::fs::read_to_string(root().join("fixtures/records/trees/lab/charter/lab.yaml")).unwrap()
}

pub struct World {
    pub github: MockServer,
    /// The keeper, when it is a mock rather than the stand-in.
    pub keeper: Option<MockServer>,
    pub console: Arc<Console>,
    pub app: Router,
}

/// GitHub signs in `login` for the code `code-<login>`, with the token
/// `ghu_<login>`; `reader` says whether they can read the record.
pub async fn person(github: &MockServer, login: &str, reader: bool) {
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .and(body_string_contains(format!("code=code-{login}&")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": format!("ghu_{login}"), "expires_in": 28800,
            "refresh_token": format!("ghr_{login}"), "token_type": "bearer", "scope": "",
        })))
        .mount(github)
        .await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .and(header("authorization", format!("Bearer ghu_{login}")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "login": login, "id": 1000 })),
        )
        .mount(github)
        .await;
    let repository = if reader {
        ResponseTemplate::new(200).set_body_json(json!({
            "full_name": "acme/record", "permissions": { "admin": false, "push": false, "pull": true },
        }))
    } else {
        ResponseTemplate::new(404).set_body_json(json!({ "message": "Not Found" }))
    };
    Mock::given(method("GET"))
        .and(path("/repos/acme/record"))
        .and(header("authorization", format!("Bearer ghu_{login}")))
        .respond_with(repository)
        .mount(github)
        .await;
}

/// A keeper that answers what every page reads, and says whether people
/// act in their own name.
pub async fn keeper(server: &MockServer, act_for_people: bool) {
    Mock::given(method("GET"))
        .and(path("/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "version": "0.5.0", "cluster": "lab", "ticks": 7,
            "last": { "status": "idle", "revision": "3f9c2e1" },
            "at": jiff::Timestamp::now().to_string(),
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/matters"))
        .and(header("authorization", format!("Bearer {KEEPER_TOKEN}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "cluster": "lab", "channels": [], "actForPeople": act_for_people, "matters": [],
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/record"))
        .and(header("authorization", format!("Bearer {KEEPER_TOKEN}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "files": { "charter/lab.yaml": charter() },
        })))
        .mount(server)
        .await;
}

pub fn config(github: &str, keeper: &str, act_for_people: bool) -> Config {
    Config {
        cluster: "lab".into(),
        address: ConsoleAddress::parse(ADDRESS).unwrap(),
        act_for_people,
        keeper: keeper.to_owned(),
        keeper_token: Some(Secret::new(KEEPER_TOKEN)),
        agent: None,
        agent_token: None,
        github: github.to_owned(),
        github_api: github.to_owned(),
        client_id: "Iv1.console".into(),
        client_secret: Secret::new("console-client-secret"),
        repository: Repository::parse("https://github.com/acme/record").unwrap(),
    }
}

/// A console whose charter's switch is `act_for_people`, as the pack
/// rendered it and as the keeper reads the charter.
pub async fn world(act_for_people: bool) -> World {
    world_with(act_for_people, act_for_people).await
}

/// As [`world`], with the pack's and the keeper's readings apart.
pub async fn world_with(rendered: bool, read: bool) -> World {
    let github = MockServer::start().await;
    let keeper_server = MockServer::start().await;
    keeper(&keeper_server, read).await;
    let config = config(&github.uri(), &keeper_server.uri(), rendered);
    let console = Console::with(
        config.clone(),
        Keeper::new(
            reqwest::Client::new(),
            &keeper_server.uri(),
            config.keeper_token.clone(),
        ),
    );
    World {
        github,
        keeper: Some(keeper_server),
        app: router(console.clone()),
        console,
    }
}

/// A console in front of the keeper at `keeper`, such as the stand-in.
pub async fn world_at(keeper: &str, act_for_people: bool) -> World {
    let github = MockServer::start().await;
    let config = config(&github.uri(), keeper, act_for_people);
    let console = Console::with(
        config.clone(),
        Keeper::new(reqwest::Client::new(), keeper, config.keeper_token.clone())
            .patient(std::time::Duration::from_secs(2)),
    );
    World {
        github,
        keeper: None,
        app: router(console.clone()),
        console,
    }
}

/// A console in front of the keeper at `keeper`, whose people act at
/// GitHub through `hands`.
pub async fn world_with_hands(
    keeper: &str,
    act_for_people: bool,
    hands: Arc<dyn tenir_console::acts::Hands>,
) -> World {
    let github = MockServer::start().await;
    let config = config(&github.uri(), keeper, act_for_people);
    let console = Console::with_hands(
        config.clone(),
        Keeper::new(reqwest::Client::new(), keeper, config.keeper_token.clone())
            .patient(std::time::Duration::from_secs(5)),
        hands,
    );
    World {
        github,
        keeper: None,
        app: router(console.clone()),
        console,
    }
}

/// A form posted with the session's cookie from another site.
pub async fn post_from(
    app: &Router,
    uri: &str,
    cookie: &str,
    origin: &str,
    form: &[(&str, &str)],
) -> Answer {
    let body: Vec<String> = form
        .iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                tenir_console::signin::encoded(k),
                tenir_console::signin::encoded(v)
            )
        })
        .collect();
    let request = Request::post(uri)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("origin", origin)
        .header("sec-fetch-site", "cross-site")
        .header("cookie", format!("__Host-tenir={cookie}"))
        .body(Body::from(body.join("&")))
        .unwrap();
    ask(app, request).await
}

/// The page as a person reads it, one block to a line: headings, items,
/// table rows and paragraphs. A chart reads as `[chart]`: what it draws is
/// checked on its own.
pub fn reading(html: &str) -> String {
    let body = html.split("<body").nth(1).unwrap_or(html);
    let mut body = body
        .split_once('>')
        .map_or(body, |(_, rest)| rest)
        .to_owned();
    while let (Some(a), Some(b)) = (body.find("<svg"), body.find("</svg>")) {
        if b < a {
            break;
        }
        let drawing = &body[a..b];
        let stands = if drawing.contains("role=\"img\"") {
            "[chart]"
        } else {
            ""
        };
        body.replace_range(a..b + "</svg>".len(), stands);
    }
    let mut out = String::new();
    let mut tag = String::new();
    let mut inside = false;
    for c in body.chars() {
        match c {
            '<' => {
                inside = true;
                tag.clear();
            }
            '>' if inside => {
                inside = false;
                let name: String = tag
                    .trim_start_matches('/')
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .collect();
                let closing = tag.starts_with('/');
                match name.as_str() {
                    "tr" | "dt" if !closing => out.push('\n'),
                    "dd" | "td" | "th" if !closing => out.push_str(" | "),
                    "tr" | "dt" | "dd" | "td" | "th" => {}
                    "h1" | "h2" | "h3" | "p" | "li" | "section" | "figure" | "figcaption"
                    | "header" | "nav" | "article" | "summary" | "pre" | "br" | "caption" => {
                        out.push('\n')
                    }
                    "a" | "span" | "mark" | "code" | "strong" | "em" | "b" | "i" | "time" => {}
                    _ => out.push(' '),
                }
            }
            _ if inside => tag.push(c),
            // The markup's own line breaks are no breaks a person reads.
            '\n' | '\r' | '\t' => out.push(' '),
            _ => out.push(c),
        }
    }
    decoded(&out)
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty() && l != "|")
        .collect::<Vec<_>>()
        .join("\n")
}

/// An answer, read whole.
#[derive(Debug)]
pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

impl Answer {
    pub fn location(&self) -> &str {
        self.headers
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }

    /// The value a `Set-Cookie` header gives `name`, and the header itself.
    pub fn cookie(&self, name: &str) -> Option<(String, String)> {
        self.headers
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|v| {
                let (pair, _) = v.split_once(';').unwrap_or((v, ""));
                let (n, value) = pair.split_once('=')?;
                (n == name).then(|| (value.to_owned(), v.to_owned()))
            })
    }
}

pub async fn ask(app: &Router, request: Request<Body>) -> Answer {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 24)
        .await
        .unwrap();
    Answer {
        status,
        headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

/// A GET from the console's own pages, with the cookies given.
pub async fn get(app: &Router, uri: &str, cookies: &[(&str, &str)]) -> Answer {
    let mut request = Request::get(uri).header("sec-fetch-site", "same-origin");
    if !cookies.is_empty() {
        let line: Vec<String> = cookies.iter().map(|(n, v)| format!("{n}={v}")).collect();
        request = request.header("cookie", line.join("; "));
    }
    ask(app, request.body(Body::empty()).unwrap()).await
}

/// A form posted from the console's own pages, with the session's cookie.
pub async fn post(app: &Router, uri: &str, cookie: Option<&str>, form: &[(&str, &str)]) -> Answer {
    let body: Vec<String> = form
        .iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                tenir_console::signin::encoded(k),
                tenir_console::signin::encoded(v)
            )
        })
        .collect();
    let mut request = Request::post(uri)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("origin", ADDRESS)
        .header("sec-fetch-site", "same-origin");
    if let Some(cookie) = cookie {
        request = request.header("cookie", format!("__Host-tenir={cookie}"));
    }
    ask(app, request.body(Body::from(body.join("&"))).unwrap()).await
}

/// A query parameter of an address.
pub fn param(url: &str, name: &str) -> String {
    url.split(['?', '&'])
        .find_map(|p| p.strip_prefix(&format!("{name}=")))
        .unwrap_or_default()
        .replace("%2F", "/")
        .replace("%3A", ":")
}

/// Signs `login` in through the stand-in GitHub, and gives the session's
/// cookie.
pub async fn sign_in(world: &World, login: &str) -> String {
    person(&world.github, login, true).await;
    let started = get(&world.app, "/sign-in/github", &[]).await;
    assert_eq!(started.status, StatusCode::SEE_OTHER, "{}", started.body);
    let (binding, _) = started.cookie("__Host-tenir-signin").unwrap();
    let state = param(started.location(), "state");
    let back = get(
        &world.app,
        &format!("/github/callback?code=code-{login}&state={state}"),
        &[("__Host-tenir-signin", &binding)],
    )
    .await;
    assert_eq!(back.status, StatusCode::OK, "{}", back.body);
    back.cookie("__Host-tenir").expect("a session").0
}

/// The text of the page, without its markup, for what a person reads.
pub fn text(html: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in html.chars() {
        match c {
            '<' => inside = true,
            '>' => {
                inside = false;
                out.push(' ');
            }
            _ if !inside => out.push(c),
            _ => {}
        }
    }
    out.replace("&#x2f;", "/")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&quot;", "\"")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The page's markup with the entities that the templates write in
/// attributes read back, as a browser reads them.
pub fn decoded(html: &str) -> String {
    html.replace("&#x2f;", "/")
        .replace("&#x27;", "'")
        .replace("&quot;", "\"")
        .replace("&nbsp;", "\u{a0}")
        .replace("&amp;", "&")
}

pub fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}
