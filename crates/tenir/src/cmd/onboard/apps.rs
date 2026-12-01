// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The four clicks: the `tenir-verify` app and Tenir's own app, each made
//! from a manifest and installed on the record repository alone. A listener
//! on this machine's loopback sends each manifest to GitHub, takes back the
//! code GitHub's page returns, and exchanges it for the app's ID, Client ID,
//! key, client secret and webhook secret. Those go to files that the person
//! alone can read, and the state keeps their paths. Each installation's ID,
//! which GitHub's redirect claims, is checked with the app's own key before
//! it is trusted, and so is that the app is on the record alone. Tenir's app
//! is made to sign the person in with the same click that installs it.
//!
//! The listener's address is fixed by the apps once made, so it is kept in
//! the state and taken again when the onboarding goes on.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Query, State};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::plan::AppNames;
use super::state::App;
use crate::cmd::login::SignIn;

/// The permissions of the gate guide, for each app.
pub const VERIFY_PERMISSIONS: [(&str, &str); 4] = [
    ("checks", "write"),
    ("contents", "read"),
    ("metadata", "read"),
    ("pull_requests", "read"),
];
pub const TENIR_PERMISSIONS: [(&str, &str); 5] = [
    ("actions", "write"),
    ("checks", "read"),
    ("contents", "write"),
    ("metadata", "read"),
    ("pull_requests", "write"),
];
/// How long a click is waited for.
pub const CLICK_LIMIT: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    Verify,
    Tenir,
}

/// Where the apps are made and installed.
#[derive(Debug, Clone)]
pub struct Target {
    pub owner: String,
    pub owner_id: u64,
    pub organization: bool,
    /// `owner/name`.
    pub repository: String,
    pub repository_id: u64,
}

/// What the browser's visits have made so far.
#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub verify: Option<App>,
    pub tenir: Option<App>,
    /// The login the install of Tenir's app signed in.
    pub signed_in: Option<String>,
    /// What went wrong, in words for the person.
    pub error: Option<String>,
}

type KeepSignIn = dyn Fn(&SignIn) -> anyhow::Result<()> + Send + Sync;

struct Shared {
    /// GitHub's pages, `https://github.com`, and its API.
    web: String,
    api: String,
    target: Target,
    names: AppNames,
    keys: PathBuf,
    port: u16,
    keep_sign_in: Box<KeepSignIn>,
    http: reqwest::Client,
    /// The `state` each page was sent with, by what it is for.
    states: Mutex<HashMap<String, (Which, Phase)>>,
    progress: Mutex<Progress>,
    changed: Notify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Create,
    Install,
}

/// The listener, while the onboarding runs.
pub struct Listener {
    pub address: String,
    shared: Arc<Shared>,
    _task: tokio::task::JoinHandle<()>,
}

pub struct Settings {
    pub web: String,
    pub api: String,
    pub target: Target,
    pub names: AppNames,
    pub keys: PathBuf,
    /// The port the apps were made with, to take again; or `None` for a new one.
    pub port: Option<u16>,
    /// What was made before, from the state.
    pub before: Progress,
    pub keep_sign_in: Box<KeepSignIn>,
}

impl Listener {
    pub async fn start(settings: Settings) -> anyhow::Result<Self> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", settings.port.unwrap_or(0)))
            .await
            .map_err(|e| match settings.port {
                Some(port) => anyhow::anyhow!(
                    "the apps were made to come back to 127.0.0.1:{port}, and it is taken: {e}; free it, then run tenir onboard again"
                ),
                None => anyhow::anyhow!("listening on 127.0.0.1: {e}"),
            })?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            web: settings.web.trim_end_matches('/').to_owned(),
            api: settings.api.trim_end_matches('/').to_owned(),
            target: settings.target,
            names: settings.names,
            keys: settings.keys,
            port,
            keep_sign_in: settings.keep_sign_in,
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(30))
                .build()?,
            states: Mutex::new(HashMap::new()),
            progress: Mutex::new(settings.before),
            changed: Notify::new(),
        });
        let router = Router::new()
            .route("/", get(start))
            .route("/health", get(|| async { "ok" }))
            .route("/created", get(created))
            .route("/installed", get(installed))
            .route("/callback", get(callback))
            .with_state(shared.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok(Self {
            address: format!("http://127.0.0.1:{port}/"),
            shared,
            _task: task,
        })
    }

    pub fn port(&self) -> u16 {
        self.shared.port
    }

    pub fn progress(&self) -> Progress {
        self.shared.progress.lock().expect("progress").clone()
    }

    /// Waits until `done` holds of what was made, or something went wrong,
    /// or `limit` passes. It checks every 10 s that the listener answers.
    pub async fn wait(
        &self,
        limit: Duration,
        done: impl Fn(&Progress) -> bool,
    ) -> anyhow::Result<Progress> {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            let progress = self.progress();
            if done(&progress) {
                return Ok(progress);
            }
            if let Some(error) = &progress.error {
                anyhow::bail!("{error}");
            }
            if tokio::time::Instant::now() >= deadline {
                anyhow::bail!(
                    "nothing came back from GitHub within {} minutes: open {} and go on from there",
                    limit.as_secs() / 60,
                    self.address
                );
            }
            let notified = self.shared.changed.notified();
            if tokio::time::timeout(Duration::from_secs(10), notified)
                .await
                .is_err()
            {
                let health = self
                    .shared
                    .http
                    .get(format!("{}health", self.address))
                    .send()
                    .await;
                if !health.is_ok_and(|r| r.status().is_success()) {
                    anyhow::bail!("the listener at {} stopped answering", self.address);
                }
            }
        }
    }
}

impl Shared {
    fn state_for(&self, which: Which, phase: Phase) -> String {
        let state = random_hex();
        self.states
            .lock()
            .expect("states")
            .insert(state.clone(), (which, phase));
        state
    }

    fn update(&self, change: impl FnOnce(&mut Progress)) {
        change(&mut self.progress.lock().expect("progress"));
        self.changed.notify_waiters();
    }

    fn fail(&self, error: String) -> Response {
        self.update(|p| p.error = Some(error.clone()));
        page(
            "Onboarding stopped",
            &format!("<p>{}</p>", html(&super::shown::shown(&error))),
        )
    }

    fn name(&self, which: Which) -> &str {
        match which {
            Which::Verify => &self.names.verify,
            Which::Tenir => &self.names.tenir,
        }
    }

    fn manifest(&self, which: Which) -> Value {
        let hook = json!({ "url": "https://example.com/tenir-has-no-webhook", "active": false });
        let redirect = format!("http://127.0.0.1:{}/created", self.port);
        let permissions = |list: &[(&str, &str)]| {
            list.iter()
                .map(|(k, v)| ((*k).to_owned(), Value::String((*v).to_owned())))
                .collect::<serde_json::Map<String, Value>>()
        };
        match which {
            Which::Verify => json!({
                "name": self.name(which),
                "url": "https://github.com/tenir-dev/tenir",
                "description": format!("Posts the tenir/verify check on {}", self.target.repository),
                "public": false,
                "hook_attributes": hook,
                "redirect_url": redirect,
                "setup_url": format!("http://127.0.0.1:{}/installed", self.port),
                "setup_on_update": false,
                "default_permissions": permissions(&VERIFY_PERMISSIONS),
                "default_events": [],
            }),
            Which::Tenir => json!({
                "name": self.name(which),
                "url": "https://github.com/tenir-dev/tenir",
                "description": format!("Tenir, which keeps the platform of {}", self.target.repository),
                "public": false,
                "hook_attributes": hook,
                "redirect_url": redirect,
                "callback_urls": [format!("http://127.0.0.1:{}/callback", self.port)],
                "request_oauth_on_install": true,
                "default_permissions": permissions(&TENIR_PERMISSIONS),
                "default_events": [],
            }),
        }
    }

    /// GitHub's page that installs a made app on the record alone.
    fn install_page(&self, which: Which, slug: &str) -> String {
        format!(
            "{}/apps/{slug}/installations/new?state={}&suggested_target_id={}&repository_ids%5B%5D={}",
            self.web,
            self.state_for(which, Phase::Install),
            self.target.owner_id,
            self.target.repository_id
        )
    }
}

type Params = Query<HashMap<String, String>>;

/// The next page: the next app's manifest, or the install of one made.
async fn start(State(s): State<Arc<Shared>>) -> Response {
    let progress = s.progress.lock().expect("progress").clone();
    let next = [
        (Which::Verify, &progress.verify),
        (Which::Tenir, &progress.tenir),
    ]
    .into_iter()
    .find(|(_, app)| app.as_ref().is_none_or(|a| a.installation_id.is_none()));
    match next {
        None => page(
            "Both apps are made",
            "<p>Both apps are made and installed. You can close this tab.</p>",
        ),
        Some((which, Some(app))) => Redirect::to(&s.install_page(which, &app.slug)).into_response(),
        Some((which, None)) => manifest_page(&s, which),
    }
}

fn manifest_page(s: &Shared, which: Which) -> Response {
    let state = s.state_for(which, Phase::Create);
    let action = if s.target.organization {
        format!(
            "{}/organizations/{}/settings/apps/new?state={state}",
            s.web, s.target.owner
        )
    } else {
        format!("{}/settings/apps/new?state={state}", s.web)
    };
    let manifest = s.manifest(which).to_string().replace('<', "\\u003c");
    page(
        &format!("Creating {}", s.name(which)),
        &format!(
            "<p>Sending the manifest of <b>{}</b> to GitHub. There, choose <b>Create GitHub App</b>.</p>\
             <form id=\"f\" method=\"post\" action=\"{action}\"><input type=\"hidden\" name=\"manifest\" id=\"m\">\
             <noscript><button>Continue to GitHub</button></noscript></form>\
             <script id=\"j\" type=\"application/json\">{manifest}</script>\
             <script>document.getElementById('m').value=document.getElementById('j').textContent;document.getElementById('f').submit();</script>",
            html(s.name(which))
        ),
    )
}

/// GitHub's page after the app is created: its code, exchanged for the app.
async fn created(State(s): State<Arc<Shared>>, Query(params): Params) -> Response {
    let found = params
        .get("state")
        .and_then(|state| s.states.lock().expect("states").remove(state));
    let Some((which, Phase::Create)) = found else {
        return page(
            "Start again",
            "<p>That answer is not from this onboarding's page. Open its address again to go on.</p>",
        );
    };
    let Some(code) = params.get("code") else {
        return s.fail("GitHub's answer carried no code.".to_owned());
    };
    match convert(&s, which, code).await {
        Ok(app) => {
            let to = s.install_page(which, &app.slug);
            s.update(|p| match which {
                Which::Verify => p.verify = Some(app),
                Which::Tenir => p.tenir = Some(app),
            });
            Redirect::to(&to).into_response()
        }
        Err(e) => s.fail(format!("{e:#}")),
    }
}

/// Exchanges the code for the app, and keeps its secrets in files.
async fn convert(s: &Shared, which: Which, code: &str) -> anyhow::Result<App> {
    let response = s
        .http
        .post(format!("{}/app-manifests/{code}/conversions", s.api))
        .header("accept", "application/vnd.github+json")
        .header("user-agent", "tenir")
        .send()
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "GitHub did not answer the app's exchange: {}",
                e.without_url()
            )
        })?;
    let status = response.status().as_u16();
    let answer: Value = response.json().await.unwrap_or(Value::Null);
    if status != 201 {
        anyhow::bail!(
            "GitHub answered {status} to the app's exchange: {}",
            answer["message"].as_str().unwrap_or_default()
        );
    }
    let text = |key: &str| {
        answer[key]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("the app's exchange gave no {key}"))
    };
    let slug = text("slug")?;
    let expected = s.name(which);
    if slug != expected {
        anyhow::bail!(
            "the app was made as {slug}, where onboarding expects {expected}, which the record names: delete it on GitHub, and run tenir onboard again"
        );
    }
    let id = answer["id"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("the app's exchange gave no ID"))?;
    // The app's secrets, hidden from here on in all that is shown.
    if let Some(pem) = answer["pem"].as_str() {
        super::shown::hold_key(pem);
    }
    for (what, key) in [
        ("client-secret", "client_secret"),
        ("webhook-secret", "webhook_secret"),
    ] {
        if let Some(secret) = answer[key].as_str() {
            super::shown::hold(what, secret);
        }
    }
    let key_file = private_file(&s.keys, &format!("{slug}.private-key.pem"), &text("pem")?)?;
    let client_secret_file = private_file(
        &s.keys,
        &format!("{slug}.client-secret"),
        &text("client_secret")?,
    )?;
    let webhook_secret_file = match answer["webhook_secret"].as_str() {
        Some(secret) => Some(private_file(
            &s.keys,
            &format!("{slug}.webhook-secret"),
            secret,
        )?),
        None => None,
    };
    Ok(App {
        id,
        slug,
        client_id: text("client_id")?,
        installation_id: None,
        key_file,
        client_secret_file: Some(client_secret_file),
        webhook_secret_file,
    })
}

/// A file readable by the person alone, in a folder that is theirs alone.
fn private_file(dir: &Path, name: &str, text: &str) -> anyhow::Result<PathBuf> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    super::state::private_dir(dir)?;
    let path = dir.join(name);
    let _ = std::fs::remove_file(&path);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    Ok(path)
}

/// GitHub's page after the `tenir-verify` app is installed.
async fn installed(State(s): State<Arc<Shared>>, Query(params): Params) -> Response {
    let found = params
        .get("state")
        .and_then(|state| s.states.lock().expect("states").remove(state));
    let Some((Which::Verify, Phase::Install)) = found else {
        return page(
            "Start again",
            "<p>That answer is not from this onboarding's page. Open its address again to go on.</p>",
        );
    };
    let app = s.progress.lock().expect("progress").verify.clone();
    let Some(app) = app else {
        return s
            .fail("The tenir-verify app was installed before this onboarding made it.".to_owned());
    };
    match check_installation(&s, &app, params.get("installation_id")).await {
        Ok(id) => {
            s.update(|p| {
                if let Some(app) = &mut p.verify {
                    app.installation_id = Some(id);
                }
            });
            Redirect::to("/").into_response()
        }
        Err(e) => s.fail(format!("{e:#}")),
    }
}

/// GitHub's page after Tenir's app is installed, which also signs the
/// person in: its code, exchanged with the app's client secret.
async fn callback(State(s): State<Arc<Shared>>, Query(params): Params) -> Response {
    let app = s.progress.lock().expect("progress").tenir.clone();
    let Some(app) = app else {
        return page(
            "Start again",
            "<p>Tenir's app is not made yet. Open this onboarding's address again to go on.</p>",
        );
    };
    let Some(code) = params.get("code") else {
        return s.fail("GitHub's answer after the install carried no code.".to_owned());
    };
    let signed_in = match sign_in(&s, &app, code).await {
        Ok(login) => login,
        Err(e) => return s.fail(format!("{e:#}")),
    };
    match check_installation(&s, &app, params.get("installation_id")).await {
        Ok(id) => {
            s.update(|p| {
                if let Some(app) = &mut p.tenir {
                    app.installation_id = Some(id);
                }
                p.signed_in = Some(signed_in.clone());
            });
            page(
                "Both apps are made",
                &format!(
                    "<p>Both apps are made and installed on {}, and you are signed in as {}. You can close this tab.</p>",
                    html(&s.target.repository),
                    html(&signed_in)
                ),
            )
        }
        Err(e) => s.fail(format!("{e:#}")),
    }
}

/// The person's sign-in from the install's code, kept as `tenir login` keeps it.
async fn sign_in(s: &Shared, app: &App, code: &str) -> anyhow::Result<String> {
    let secret_file = app
        .client_secret_file
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Tenir's app has no client secret's file"))?;
    let secret = std::fs::read_to_string(secret_file)?;
    super::shown::hold("client-secret", &secret);
    let response = s
        .http
        .post(format!("{}/login/oauth/access_token", s.web))
        .header("accept", "application/json")
        .header("user-agent", "tenir")
        .form(&[
            ("client_id", app.client_id.as_str()),
            ("client_secret", secret.trim()),
            ("code", code),
        ])
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("GitHub did not answer the sign-in: {}", e.without_url()))?;
    let answer: Value = response.json().await.unwrap_or(Value::Null);
    for key in ["access_token", "refresh_token"] {
        if let Some(token) = answer[key].as_str() {
            super::shown::hold("token", token);
        }
    }
    let Some(token) = answer["access_token"].as_str() else {
        anyhow::bail!(
            "GitHub gave no sign-in for the install: {}",
            answer["error_description"]
                .as_str()
                .or(answer["error"].as_str())
                .unwrap_or("no reason")
        );
    };
    let user: Value = s
        .http
        .get(format!("{}/user", s.api))
        .bearer_auth(token)
        .header("user-agent", "tenir")
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("GitHub did not say who signed in: {}", e.without_url()))?
        .json()
        .await
        .unwrap_or(Value::Null);
    let login = user["login"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("GitHub named no login for the sign-in"))?
        .to_owned();
    let expires_at = answer["expires_in"]
        .as_i64()
        .map(|seconds| jiff::Timestamp::now().as_second() + seconds);
    (s.keep_sign_in)(&SignIn {
        login: login.clone(),
        client_id: app.client_id.clone(),
        github: s.web.clone(),
        token: token.to_owned(),
        refresh_token: answer["refresh_token"].as_str().map(str::to_owned),
        expires_at,
    })?;
    Ok(login)
}

/// The installation GitHub's redirect claims, checked with the app's own
/// key: it is the app's installation on the record, on the record alone.
async fn check_installation(
    s: &Shared,
    app: &App,
    claimed: Option<&String>,
) -> anyhow::Result<u64> {
    let claimed: u64 = claimed.and_then(|id| id.parse().ok()).ok_or_else(|| {
        anyhow::anyhow!("GitHub's answer after the install named no installation")
    })?;
    let pem = std::fs::read_to_string(&app.key_file)?;
    super::shown::hold_key(&pem);
    let jwt = tenir_githost::github::jwt(
        &tenir_githost::github::App {
            id: app.id.to_string(),
            installation: claimed,
            private_key_pem: pem,
        },
        std::time::SystemTime::now(),
    )
    .map_err(|e| anyhow::anyhow!("signing as the app: {e}"))?;
    let installation: Value = s
        .http
        .get(format!(
            "{}/repos/{}/installation",
            s.api, s.target.repository
        ))
        .bearer_auth(&jwt)
        .header("accept", "application/vnd.github+json")
        .header("user-agent", "tenir")
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("GitHub did not answer: {}", e.without_url()))?
        .json()
        .await
        .unwrap_or(Value::Null);
    let id = installation["id"].as_u64();
    if id != Some(claimed) {
        anyhow::bail!(
            "the app {} is not installed on {} as GitHub's answer said: install it there, on the record alone",
            app.slug,
            s.target.repository
        );
    }
    let token: Value = s
        .http
        .post(format!(
            "{}/app/installations/{claimed}/access_tokens",
            s.api
        ))
        .bearer_auth(&jwt)
        .header("accept", "application/vnd.github+json")
        .header("user-agent", "tenir")
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("GitHub did not answer: {}", e.without_url()))?
        .json()
        .await
        .unwrap_or(Value::Null);
    let token = token["token"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("GitHub gave the app no token for its installation"))?;
    super::shown::hold("token", token);
    let repositories: Value = s
        .http
        .get(format!("{}/installation/repositories", s.api))
        .bearer_auth(token)
        .header("accept", "application/vnd.github+json")
        .header("user-agent", "tenir")
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("GitHub did not answer: {}", e.without_url()))?
        .json()
        .await
        .unwrap_or(Value::Null);
    let names: Vec<&str> = repositories["repositories"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["full_name"].as_str())
        .collect();
    if names.len() != 1 || !names[0].eq_ignore_ascii_case(&s.target.repository) {
        anyhow::bail!(
            "the app {} is installed on more than {}: on its installation's page, choose the record alone, then run tenir onboard again",
            app.slug,
            s.target.repository
        );
    }
    Ok(claimed)
}

/// The permissions an app has, read with its own key, against the gate guide's.
pub async fn permissions(api: &str, app: &App) -> anyhow::Result<Vec<(String, String)>> {
    let pem = std::fs::read_to_string(&app.key_file)?;
    super::shown::hold_key(&pem);
    let jwt = tenir_githost::github::jwt(
        &tenir_githost::github::App {
            id: app.id.to_string(),
            installation: app.installation_id.unwrap_or_default(),
            private_key_pem: pem,
        },
        std::time::SystemTime::now(),
    )
    .map_err(|e| anyhow::anyhow!("signing as the app: {e}"))?;
    let answer: Value = reqwest::Client::new()
        .get(format!("{}/app", api.trim_end_matches('/')))
        .bearer_auth(&jwt)
        .header("accept", "application/vnd.github+json")
        .header("user-agent", "tenir")
        .send()
        .await?
        .json()
        .await?;
    let mut found: Vec<(String, String)> = answer["permissions"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
        .collect();
    found.sort();
    Ok(found)
}

fn random_hex() -> String {
    use std::io::Read as _;
    let mut bytes = [0u8; 16];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
    if read.is_err() {
        // Not unique enough for a secret, which a state is not: it only
        // matches GitHub's answer to the page that sent it.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        bytes[..16].copy_from_slice(&nanos.to_le_bytes());
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn page(title: &str, body: &str) -> Response {
    Html(format!(
        "<!doctype html><meta charset=\"utf-8\"><title>{}</title>\
         <body style=\"font:16px system-ui;margin:3em;max-width:40em\"><h1>{}</h1>{body}</body>",
        html(title),
        html(title)
    ))
    .into_response()
}
