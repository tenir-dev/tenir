// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The console's server: its routes, the session that each page asks for,
//! the token that each form carries, and the headers that guard every
//! answer.
//!
//! - Every page but the sign-in needs a session. Without one, a page leads
//!   to "Sign in with GitHub", and a form does nothing.
//! - The session's cookie is sent only with the console's own requests
//!   (`SameSite=Strict`), and every form carries its session's token.
//! - The pages load nothing from another host: the stylesheet and the one
//!   script are the console's own. No other site can frame them, and search
//!   engines are told to stay away.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};

use crate::keeper::Keeper;
use crate::sessions::{Session, Sessions, same};
use crate::signin::SignIns;
use crate::view::Views;
use crate::{Config, pages};

const CSS: &str = include_str!("../assets/console.css");
const SCRIPT: &str = include_str!("../assets/console.js");

/// What every request is answered with.
pub struct Console {
    pub config: Config,
    pub sessions: Sessions,
    pub sign_ins: SignIns,
    pub keeper: Keeper,
    /// The client for GitHub.
    pub github: reqwest::Client,
    /// The agent that answers questions, when one is set up.
    pub agent: Option<Arc<crate::ask::Agent>>,
    /// What is done at GitHub in a person's own name.
    pub hands: Arc<dyn crate::acts::Hands>,
    pub views: Views,
}

impl Console {
    pub fn new(config: Config) -> Arc<Self> {
        let keeper = Keeper::new(
            reqwest::Client::new(),
            &config.keeper,
            config.keeper_token.clone(),
        );
        Self::with(config, keeper)
    }

    /// With a keeper of the caller's making, as the tests make one.
    pub fn with(config: Config, keeper: Keeper) -> Arc<Self> {
        let hands = Arc::new(crate::acts::GitHubHands {
            api: config.github_api.clone(),
            owner: config.repository.owner.clone(),
            repo: config.repository.name.clone(),
            card_check: tenir_api::card::builtin_card_check(),
        });
        Self::with_hands(config, keeper, hands)
    }

    /// With hands of the caller's making, as the tests make them.
    pub fn with_hands(
        config: Config,
        keeper: Keeper,
        hands: Arc<dyn crate::acts::Hands>,
    ) -> Arc<Self> {
        let github = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        // An answer can take minutes: the agent gets its own client.
        let agent = config.agent.as_deref().map(|at| {
            Arc::new(crate::ask::Agent::new(
                reqwest::Client::builder()
                    .connect_timeout(std::time::Duration::from_secs(10))
                    .timeout(std::time::Duration::from_secs(600))
                    .build()
                    .unwrap_or_default(),
                at,
                config.agent_token.clone(),
            ))
        });
        Arc::new(Self {
            agent,
            hands,
            config,
            sessions: Sessions::default(),
            sign_ins: SignIns::default(),
            keeper,
            github,
            views: Views::new(),
        })
    }

    /// The session cookie's name: with the `__Host-` prefix over HTTPS,
    /// where the browser then keeps it to this host and path alone.
    pub fn session_cookie(&self) -> &'static str {
        if self.config.address.is_secure() {
            "__Host-tenir"
        } else {
            "tenir"
        }
    }

    /// The cookie that binds a sign-in's state to the browser it began in.
    pub fn binding_cookie(&self) -> &'static str {
        if self.config.address.is_secure() {
            "__Host-tenir-signin"
        } else {
            "tenir-signin"
        }
    }

    /// A `Set-Cookie` value.
    pub fn cookie(&self, name: &str, value: &str, same_site: &str, max_age: u64) -> String {
        let secure = if self.config.address.is_secure() {
            "; Secure"
        } else {
            ""
        };
        format!("{name}={value}; Path=/; HttpOnly; SameSite={same_site}; Max-Age={max_age}{secure}")
    }

    /// The person a request comes from, by their session's cookie.
    pub fn reader(&self, headers: &HeaderMap) -> Option<Reader> {
        let cookie = cookie(headers, self.session_cookie())?;
        let session = self.sessions.find(&cookie)?;
        Some(Reader { cookie, session })
    }
}

/// How often the console asks the keeper whether the charter's switch is
/// still on, while it keeps people's sign-ins.
pub const SWITCH_EVERY: std::time::Duration = std::time::Duration::from_secs(20);

/// Forgets every person's GitHub sign-in once the keeper reads the
/// charter's switch as off, so that none outlives the switch by more than
/// a few seconds. Without the switch in its own settings, the console
/// keeps none to begin with.
pub async fn watch_switch(console: Arc<Console>) {
    if !console.config.act_for_people {
        return;
    }
    loop {
        tokio::time::sleep(SWITCH_EVERY).await;
        console.check_switch().await;
    }
}

impl Console {
    /// Asks the keeper whether people still act in their own name, and
    /// forgets every sign-in if they do not.
    pub async fn check_switch(&self) {
        if let Ok(listing) = self.keeper.listing().await {
            self.heard_switch(listing.act_for_people);
        }
    }

    /// What the keeper said of the switch: off forgets every sign-in.
    pub fn heard_switch(&self, on: bool) {
        if (!on || !self.config.act_for_people) && self.sessions.tokens_held() > 0 {
            self.sessions.forget_tokens();
            eprintln!(
                "tenir console: acting in people's own name is off, so their sign-ins are forgotten"
            );
        }
    }
}

/// A person who is signed in.
#[derive(Debug, Clone)]
pub struct Reader {
    pub cookie: String,
    pub session: Session,
}

impl Reader {
    pub fn login(&self) -> &str {
        &self.session.login
    }
}

/// A cookie's value from the request's `Cookie` headers.
pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(n, _)| *n == name)
        .map(|(_, v)| v.to_owned())
        .filter(|v| !v.is_empty())
}

/// Whether a form's token is its session's, and it came from the console's
/// own pages: a form from another site carries neither.
pub fn form_is_ours(console: &Console, headers: &HeaderMap, reader: &Reader, token: &str) -> bool {
    let origin_ok = match headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        Some(origin) => origin == console.config.address.origin(),
        None => true,
    };
    let site_ok = headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_none_or(|site| matches!(site, "same-origin" | "none"));
    origin_ok && site_ok && same(token, &reader.session.form)
}

/// The answer to a page asked for without a session. A link that another
/// site led to comes without the cookie, which is sent only with the
/// console's own requests: the page asks again from here, and the cookie
/// comes then. Otherwise it leads to signing in, and back.
pub fn no_session(console: &Console, method: &Method, headers: &HeaderMap, uri: &Uri) -> Response {
    let from_elsewhere =
        headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) == Some("cross-site");
    if method == Method::GET && from_elsewhere {
        return console
            .views
            .again(uri.path_and_query().map_or("/", |p| p.as_str()));
    }
    let next = uri.path_and_query().map_or("/", |p| p.as_str());
    let mut asked = Vec::new();
    if method == Method::GET && next != "/" {
        asked.push(format!("next={}", crate::signin::encoded(next)));
    }
    // A cookie that names no session any more: it ended, or the console
    // restarted.
    if cookie(headers, console.session_cookie()).is_some() {
        asked.push("said=ended".to_owned());
    }
    if asked.is_empty() {
        see_other("/sign-in")
    } else {
        see_other(&format!("/sign-in?{}", asked.join("&")))
    }
}

/// A redirect that a browser follows with a GET.
pub fn see_other(to: &str) -> Response {
    let mut response = StatusCode::SEE_OTHER.into_response();
    if let Ok(location) = HeaderValue::from_str(to) {
        response.headers_mut().insert(header::LOCATION, location);
    }
    response
}

/// The console's routes.
pub fn router(console: Arc<Console>) -> Router {
    Router::new()
        .route("/healthz", get(health))
        .route("/robots.txt", get(robots))
        .route("/assets/console.css", get(css))
        .route("/assets/console.js", get(script))
        .route("/sign-in", get(crate::pages::signin::page))
        .route("/sign-in/github", get(crate::pages::signin::start))
        .route("/github/callback", get(crate::pages::signin::callback))
        .route("/sign-out", post(crate::pages::signin::sign_out))
        .route("/ask", get(crate::ask::page).post(crate::ask::ask))
        .route("/act", post(crate::acts::act))
        .route("/changes/{number}", get(crate::acts::following))
        .merge(pages::router())
        .fallback(not_found)
        .layer(middleware::from_fn_with_state(console.clone(), guard))
        .with_state(console)
}

async fn health() -> &'static str {
    "ok\n"
}

async fn robots() -> Response {
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "User-agent: *\nDisallow: /\n",
    )
        .into_response()
}

async fn css() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        CSS,
    )
        .into_response()
}

async fn script() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        SCRIPT,
    )
        .into_response()
}

async fn not_found(
    State(console): State<Arc<Console>>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let Some(reader) = console.reader(&headers) else {
        return no_session(&console, &method, &headers, &uri);
    };
    console.views.not_found(&console, &reader).await
}

/// The headers every answer carries.
async fn guard(State(console): State<Arc<Console>>, request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    let set = |headers: &mut HeaderMap, name: &'static str, value: &'static str| {
        headers.insert(name, HeaderValue::from_static(value));
    };
    set(
        headers,
        "content-security-policy",
        "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
    );
    set(headers, "x-frame-options", "DENY");
    set(headers, "x-content-type-options", "nosniff");
    set(headers, "referrer-policy", "same-origin");
    set(headers, "cross-origin-opener-policy", "same-origin");
    set(headers, "cross-origin-resource-policy", "same-origin");
    set(headers, "x-robots-tag", "noindex, nofollow");
    set(
        headers,
        "permissions-policy",
        "camera=(), microphone=(), geolocation=(), payment=(), usb=()",
    );
    if !headers.contains_key(header::CACHE_CONTROL) {
        set(headers, "cache-control", "no-store");
    }
    if console.config.address.is_secure() {
        set(headers, "strict-transport-security", "max-age=31536000");
    }
    response
}
