// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir key-relay`: the door's key relay (design 19.4). It runs beside
//! Envoy in the door's own pod, fetches the API server's signing keys with
//! the pod's own token, and serves them to Envoy on the pod's loopback
//! address. It does that and nothing else:
//!
//! - It listens on a loopback address only, and a `--listen` that is not
//!   loopback is refused at start. It answers one request: `GET` of exactly
//!   `--path`. Anything else gets 404, as design 19.4 says: another path,
//!   that path with a query string, another method. It proxies nothing: no
//!   request that reaches it is passed on, and no part of one reaches the
//!   API server.
//! - Before each fetch it reads the pod's projected token and the pod's CA
//!   again, because the kubelet rotates the token and a CA rotates too. The
//!   token goes to `--discovery-url` and `--jwks-url` and nowhere else: both
//!   must be `https`, no redirect is followed, no proxy is used, and the token
//!   is never logged.
//! - It fetches every `--every`. It serves a key set only after it has
//!   checked that the answer is JSON with a `keys` array of at least one key,
//!   and at most `--max-bytes`: it stops reading at the limit. It serves the
//!   bytes it fetched, as `application/json`.
//! - While the API server cannot be reached, or answers something it will not
//!   serve, it serves the last good set for at most `--keep` after the last
//!   fetch that worked, on a monotonic clock. After that, and before the first
//!   good fetch, it answers 503.
//! - It reads the discovery document at each fetch, and serves nothing, the
//!   last good set included, while its issuer differs from `--issuer`.
//! - It stops on SIGTERM. A slow or stuck client cannot stall the fetches or
//!   hold unbounded memory: a request's head, its time and the number of open
//!   connections are limited.
//! - It logs one line when what it serves changes, not one a fetch.
//!
//! What it refuses at start, each with the reason, so that a value no
//! release would write cannot reach a running relay: `--keep` of zero, a
//! `--keep` shorter than twice `--every`, an `--every` longer than an hour or
//! a `--keep` longer than a day (and so any whose arithmetic on the clock
//! would overflow), a `--max-bytes` over 1 MiB, the keeper's own limit for an
//! issuer's keys, and a `--discovery-url` and a `--jwks-url` that do not
//! share scheme, host and port: the pod's token goes to one server. A
//! `--keep` of twice `--every` rides out one failed fetch, and a fetch that
//! takes longer than the one before.
//!
//! **The command line is a contract with every later release** (design
//! 19.4). The door's Deployment names this command with the arguments that
//! the release which rendered it wrote
//! (`tenir_packs::render::door::key_relay_args`). When Tenir updates itself,
//! the relay's container gets the new image first and keeps the previous
//! release's arguments until the door is rendered again. So **a flag, once
//! released, is never removed, never made stricter, and never changes its
//! default**, nor is it renamed or given another meaning; a new flag is
//! optional, with a default that does what the release before did. A roll
//! back runs the other way: the door is rendered again for the older release
//! first, since an older command refuses a flag it does not know. `--issuer`
//! is required, as it was when first released, and every release writes it.
//! The test `every_released_command_line_still_parses` holds the command
//! lines that releases wrote, and the renderer's own among them: add to it,
//! never change what is there.

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use reqwest::Url;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderValue};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

/// Every flag here is read by later releases' images with this release's
/// arguments: a flag, once released, is never removed, never made stricter,
/// and never changes its default (see the module's documentation).
#[derive(Debug, Clone, PartialEq, Eq, clap::Args)]
pub struct KeyRelay {
    /// The address to serve on: a loopback address, or the relay refuses to
    /// start.
    #[arg(long, default_value = "127.0.0.1:9002")]
    pub listen: SocketAddr,
    /// The one path served, to `GET` alone.
    #[arg(long, default_value = "/k8s/jwks")]
    pub path: String,
    /// The API server's key set, fetched with the pod's token; `https` only.
    #[arg(long, default_value = "https://kubernetes.default.svc/openid/v1/jwks")]
    pub jwks_url: String,
    /// The API server's discovery document, whose issuer must be `--issuer`;
    /// `https` only.
    #[arg(
        long,
        default_value = "https://kubernetes.default.svc/.well-known/openid-configuration"
    )]
    pub discovery_url: String,
    /// How often to fetch, as seconds (`60s`), minutes (`1m`) or hours.
    #[arg(long, default_value = "60s", value_parser = duration)]
    pub every: Duration,
    /// How long after the last fetch that worked the last good key set is
    /// still served, while fetches fail.
    #[arg(long, default_value = "600s", value_parser = duration)]
    pub keep: Duration,
    /// The largest key set or discovery document read, in bytes.
    #[arg(long, default_value_t = 65536)]
    pub max_bytes: u64,
    /// The issuer the door was rendered for: no key is served while the API
    /// server's discovery document names another.
    #[arg(long)]
    pub issuer: String,
    /// The pod's projected service account token, read again before each
    /// fetch.
    #[arg(
        long,
        default_value = "/var/run/secrets/kubernetes.io/serviceaccount/token"
    )]
    pub token_file: PathBuf,
    /// The CA the API server's certificate is verified against, read again
    /// before each fetch; no other root is trusted.
    #[arg(
        long,
        default_value = "/var/run/secrets/kubernetes.io/serviceaccount/ca.crt"
    )]
    pub ca_file: PathBuf,
}

/// `60s`, `10m`, `1h`: a whole number and its unit.
fn duration(text: &str) -> Result<Duration, String> {
    let wrong = || format!("{text}: a whole number of s, m or h, such as 60s");
    let (number, seconds) = [('s', 1), ('m', 60), ('h', 3600)]
        .into_iter()
        .find_map(|(unit, seconds)| Some((text.strip_suffix(unit)?, seconds)))
        .ok_or_else(wrong)?;
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err(wrong());
    }
    let number: u64 = number.parse().map_err(|_| wrong())?;
    number
        .checked_mul(seconds)
        .map(Duration::from_secs)
        .ok_or_else(|| format!("{text}: too long"))
}

/// What the relay runs with, once the command line is checked.
#[derive(Debug, Clone)]
struct Settings {
    listen: SocketAddr,
    path: String,
    source: Source,
    every: Duration,
    keep: Duration,
    limits: Limits,
}

impl KeyRelay {
    /// The command line, checked: what is refused at start, with the reason.
    fn settings(&self) -> anyhow::Result<Settings> {
        if !self.listen.ip().is_loopback() {
            bail!(
                "--listen {}: not a loopback address; the relay serves the API server's keys to its own pod alone",
                self.listen
            );
        }
        if !self.path.starts_with('/') || self.path.contains(['?', '#']) {
            bail!(
                "--path {}: a path, beginning with / and without a query",
                self.path
            );
        }
        if self.every.is_zero() {
            bail!("--every: more than nothing");
        }
        if self.every > MAX_EVERY {
            bail!(
                "--every {}s: at most {}s; the relay fetches at least once an hour",
                self.every.as_secs(),
                MAX_EVERY.as_secs()
            );
        }
        if self.keep.is_zero() {
            bail!("--keep: more than nothing; with none the relay would serve no key set");
        }
        if self.keep < self.every.saturating_mul(2) {
            bail!(
                "--keep {}s is shorter than twice --every {}s: one failed fetch, or one slower than the one before, would leave the relay serving no key set",
                self.keep.as_secs(),
                self.every.as_secs(),
            );
        }
        if self.keep > MAX_KEEP {
            bail!(
                "--keep {}s: at most {}s; a key rotated out is trusted no longer than a day",
                self.keep.as_secs(),
                MAX_KEEP.as_secs()
            );
        }
        // Within the bounds above this cannot fail; it is the clock's own
        // limit, checked where the relay adds to it.
        let now = Instant::now();
        if now.checked_add(self.every).is_none() || now.checked_add(self.keep).is_none() {
            bail!("--every or --keep: too long for the clock");
        }
        if self.max_bytes == 0 {
            bail!("--max-bytes: more than nothing");
        }
        if self.max_bytes > MAX_BYTES {
            bail!(
                "--max-bytes {}: at most {MAX_BYTES} (1 MiB), the keeper's own limit for an issuer's keys",
                self.max_bytes
            );
        }
        if self.issuer.is_empty() {
            bail!("--issuer: the issuer the door was rendered for");
        }
        let jwks = https("--jwks-url", &self.jwks_url)?;
        let discovery = https("--discovery-url", &self.discovery_url)?;
        if jwks.origin() != discovery.origin() {
            bail!(
                "--discovery-url {} and --jwks-url {} name two servers: the pod's token goes to one server, so both share scheme, host and port",
                self.discovery_url,
                self.jwks_url
            );
        }
        Ok(Settings {
            listen: self.listen,
            path: self.path.clone(),
            source: Source {
                jwks,
                discovery,
                issuer: self.issuer.clone(),
                token_file: self.token_file.clone(),
                ca_file: self.ca_file.clone(),
                max_bytes: usize::try_from(self.max_bytes).unwrap_or(usize::MAX),
                timeout: self.every.min(FETCH_TIMEOUT),
            },
            every: self.every,
            keep: self.keep,
            limits: LIMITS,
        })
    }
}

/// A URL the pod's token may be sent to: `https`, with a host and no
/// credentials of its own.
fn https(flag: &str, text: &str) -> anyhow::Result<Url> {
    let url = Url::parse(text).map_err(|e| anyhow::anyhow!("{flag}: not a URL: {e}"))?;
    if !url.username().is_empty() || url.password().is_some() {
        bail!("{flag}: a URL with credentials in it");
    }
    if url.scheme() != "https" {
        bail!("{flag} {text}: not https; the relay sends the pod's token over TLS alone");
    }
    if url.host_str().is_none() {
        bail!("{flag} {text}: no host");
    }
    Ok(url)
}

/// What the API server serves its discovery document as.
const DISCOVERY_TYPE: &str = "application/json";
/// What the API server serves its key set as, and the one type its route
/// produces: it answers `406 Not Acceptable` to a request that accepts only
/// `application/json` (suite run 48732380241, every door pod's relay).
const JWKS_TYPE: &str = "application/jwk-set+json";
/// The longest one request to the API server may take.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest `--every` the relay takes.
const MAX_EVERY: Duration = Duration::from_secs(60 * 60);
/// The longest `--keep` the relay takes.
const MAX_KEEP: Duration = Duration::from_secs(24 * 60 * 60);
/// The largest `--max-bytes` the relay takes: 1 MiB, the keeper's own limit
/// for an issuer's keys.
const MAX_BYTES: u64 = 1024 * 1024;

/// How the relay's port holds out against a slow or stuck client.
#[derive(Debug, Clone, Copy)]
struct Limits {
    /// Open connections at most; a further one waits in the listen queue.
    connections: usize,
    /// The largest request head read: a longer one gets 431.
    head_bytes: usize,
    /// The longest a connection is kept, from its accept to its answer.
    time: Duration,
    /// How long `accept` may fail, with no connection accepted between,
    /// before the relay ends with the reason, so that the kubelet restarts
    /// it.
    accept_failing: Duration,
}

/// How long the relay waits for its tasks when it ends, by a stop or an
/// error.
const SHUTDOWN: Duration = Duration::from_secs(1);

const LIMITS: Limits = Limits {
    connections: 16,
    head_bytes: 8 * 1024,
    time: Duration::from_secs(5),
    accept_failing: Duration::from_secs(30),
};

pub fn run(args: &KeyRelay) -> anyhow::Result<ExitCode> {
    let settings = args.settings()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let served = runtime.block_on(async {
        // The handler is set before anything waits.
        let stop = super::stopped();
        let listener = TcpListener::bind(settings.listen)
            .await
            .with_context(|| format!("listening on {}", settings.listen))?;
        eprintln!(
            "tenir key-relay {} serves GET {} on {}: the keys of {} from {}, fetched every {}s, the last good set kept {}s at most",
            env!("CARGO_PKG_VERSION"),
            settings.path,
            settings.listen,
            settings.source.issuer,
            settings.source.jwks,
            settings.every.as_secs(),
            settings.keep.as_secs(),
        );
        relay(settings, listener, stop, |line| {
            eprintln!("tenir key-relay: {line}");
        })
        .await
    });
    // On either path, the stop's or an error's: a fetch stuck reading its
    // files holds a blocking thread, and dropping the runtime would wait for
    // it without end, so the kubelet would never restart the relay.
    runtime.shutdown_timeout(SHUTDOWN);
    served?;
    eprintln!("tenir key-relay: stopped");
    Ok(ExitCode::SUCCESS)
}

/// Fetches and serves until `stop` resolves, saying each change of what it
/// serves to `say`. Serving is a task of its own, so that a fetch's work,
/// reading the token and the CA and building its TLS settings, never holds
/// the listener. It ends with the reason when serving does: an `accept` that
/// fails for good.
async fn relay(
    settings: Settings,
    listener: TcpListener,
    stop: impl Future<Output = ()>,
    say: impl FnMut(String),
) -> anyhow::Result<()> {
    let relay = Arc::new(Mutex::new(Relay::new(
        settings.keep,
        settings.source.issuer.clone(),
    )));
    let mut serving = tokio::spawn(serve(
        listener,
        settings.path.into(),
        relay.clone(),
        settings.limits,
    ));
    let ended = tokio::select! {
        () = stop => Ok(()),
        () = keep_fetching(&settings.source, &relay, settings.every, say) => Ok(()),
        served = &mut serving => {
            return match served {
                Ok(served) => served,
                Err(e) => Err(anyhow::anyhow!("serving: {e}")),
            };
        }
    };
    // The listener goes with the task: the port is closed once this returns.
    serving.abort();
    let _ = serving.await;
    ended
}

/// Fetches every `every`, and wakes besides when the last good set expires,
/// so that each change is said when it happens. It never returns.
async fn keep_fetching(
    source: &Source,
    relay: &Mutex<Relay>,
    every: Duration,
    mut say: impl FnMut(String),
) {
    let mut said = Said::default();
    // When the next fetch is due; none, at first, or if the clock could not
    // hold it (refused at start, so never): fetch now.
    let mut next: Option<Instant> = None;
    loop {
        let now = Instant::now();
        if next.is_none_or(|next| now >= next) {
            let fetched = source.fetch().await;
            lock(relay).record(fetched, Instant::now(), jiff::Timestamp::now());
            next = now.checked_add(every);
        }
        let now = Instant::now();
        let (state, expires) = {
            let relay = lock(relay);
            (relay.state(now), relay.expires(now))
        };
        if let Some(line) = said.change(state) {
            say(line);
        }
        match next.into_iter().chain(expires).min() {
            Some(wake) => tokio::time::sleep_until(wake.into()).await,
            None => tokio::time::sleep(every).await,
        }
    }
}

fn lock(relay: &Mutex<Relay>) -> std::sync::MutexGuard<'_, Relay> {
    relay.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the keys come from, and how they are fetched.
#[derive(Debug, Clone)]
struct Source {
    jwks: Url,
    discovery: Url,
    issuer: String,
    token_file: PathBuf,
    ca_file: PathBuf,
    max_bytes: usize,
    timeout: Duration,
}

/// What one fetch found.
#[derive(Debug, PartialEq, Eq)]
enum Fetched {
    /// A key set that passed the checks, as the API server sent it.
    Keys(Vec<u8>),
    /// The discovery document names this issuer, not `--issuer`.
    OtherIssuer(String),
    /// Why nothing could be served from this fetch. It never holds the token.
    Failed(String),
}

impl Source {
    async fn fetch(&self) -> Fetched {
        match self.try_fetch().await {
            Ok(fetched) => fetched,
            Err(why) => Fetched::Failed(why),
        }
    }

    async fn try_fetch(&self) -> Result<Fetched, String> {
        // The files are read, and the TLS settings built, on a thread for
        // blocking work, so that a slow read holds no thread that serves.
        let files = self.clone();
        let (client, token) = tokio::task::spawn_blocking(move || {
            let client = files.client()?;
            Ok::<_, String>((client, files.token()?))
        })
        .await
        .map_err(|e| format!("reading the token and the CA: {e}"))??;
        let discovery = self
            .get(&client, &self.discovery, &token, DISCOVERY_TYPE)
            .await?;
        let issuer = issuer(&discovery).map_err(|why| format!("{}: {why}", self.discovery))?;
        if issuer != self.issuer {
            return Ok(Fetched::OtherIssuer(issuer));
        }
        let keys = self.get(&client, &self.jwks, &token, JWKS_TYPE).await?;
        check_keys(&keys).map_err(|why| format!("{}: {why}", self.jwks))?;
        Ok(Fetched::Keys(keys))
    }

    /// A client that trusts the CA file as it is now and nothing else,
    /// follows no redirect and uses no proxy.
    fn client(&self) -> Result<reqwest::Client, String> {
        let file = self.ca_file.display();
        let pem =
            std::fs::read(&self.ca_file).map_err(|e| format!("reading the CA {file}: {e}"))?;
        let mut roots = rustls::RootCertStore::empty();
        for certificate in CertificateDer::pem_slice_iter(&pem) {
            let certificate = certificate.map_err(|e| format!("the CA {file}: {e}"))?;
            roots
                .add(certificate)
                .map_err(|e| format!("the CA {file}: {e}"))?;
        }
        if roots.is_empty() {
            return Err(format!("the CA {file} holds no certificate"));
        }
        // rustls 0.23.48 deprecates ring for its lack of post-quantum key
        // exchange; Tenir keeps ring.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("TLS: {e}"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        reqwest::Client::builder()
            .tls_backend_preconfigured(tls)
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .http1_only()
            .connect_timeout(self.timeout)
            .timeout(self.timeout)
            .build()
            .map_err(|e| format!("making the client: {}", chain(&e.without_url())))
    }

    /// The token as it is now, as the value of `Authorization`, marked
    /// sensitive. An error names the file, never what is in it.
    fn token(&self) -> Result<HeaderValue, String> {
        let file = self.token_file.display();
        let text = std::fs::read_to_string(&self.token_file)
            .map_err(|e| format!("reading the token {file}: {e}"))?;
        let token = text.trim();
        if token.is_empty() {
            return Err(format!("the token {file} is empty"));
        }
        let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| format!("the token {file} is not a header's value"))?;
        value.set_sensitive(true);
        Ok(value)
    }

    /// One `GET` with the token, asking for `accept`, read up to
    /// `max_bytes` and no further.
    async fn get(
        &self,
        client: &reqwest::Client,
        url: &Url,
        token: &HeaderValue,
        accept: &'static str,
    ) -> Result<Vec<u8>, String> {
        let max = self.max_bytes;
        let mut response = client
            .get(url.clone())
            .header(AUTHORIZATION, token.clone())
            .header(ACCEPT, accept)
            .send()
            .await
            .map_err(|e| format!("{url}: {}", chain(&e.without_url())))?;
        let status = response.status();
        if status.is_redirection() {
            return Err(format!(
                "{url} answered {status}, a redirect, which the relay does not follow"
            ));
        }
        if status != reqwest::StatusCode::OK {
            return Err(format!("{url} answered {status}"));
        }
        if let Some(length) = response.content_length()
            && length > max as u64
        {
            return Err(format!(
                "{url} answered {length} bytes, more than --max-bytes {max}; the relay read none of it"
            ));
        }
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len() + chunk.len() > max {
                        return Err(format!(
                            "{url} answered more than --max-bytes {max}; the relay stopped reading there"
                        ));
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => return Ok(body),
                Err(e) => {
                    return Err(format!(
                        "{url}: reading the answer: {}",
                        chain(&e.without_url())
                    ));
                }
            }
        }
    }
}

/// An error and its causes on one line.
fn chain(e: &dyn std::error::Error) -> String {
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        let said = cause.to_string();
        if !text.contains(&said) {
            text.push_str(": ");
            text.push_str(&said);
        }
        source = cause.source();
    }
    text
}

/// The issuer a discovery document names.
fn issuer(document: &[u8]) -> Result<String, String> {
    let value: serde_json::Value = serde_json::from_slice(document)
        .map_err(|e| format!("the discovery document is not JSON: {e}"))?;
    value
        .get("issuer")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "the discovery document names no issuer".to_owned())
}

/// A key set the relay serves: JSON, with a `keys` array of at least one key,
/// each a JSON object with a `kty`.
fn check_keys(body: &[u8]) -> Result<(), String> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| format!("the key set is not JSON: {e}"))?;
    let keys = value
        .get("keys")
        .and_then(serde_json::Value::as_array)
        .ok_or("the key set has no `keys` array")?;
    if keys.is_empty() {
        return Err("the key set holds no key".to_owned());
    }
    if !keys.iter().all(serde_json::Value::is_object) {
        return Err("the key set holds a key that is not a JSON object".to_owned());
    }
    if !keys.iter().all(|key| {
        key.get("kty")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|kty| !kty.is_empty())
    }) {
        return Err("the key set holds a key with no `kty`".to_owned());
    }
    Ok(())
}

/// What the relay knows, and what it serves at a moment of a monotonic
/// clock. The moments are given, so a test can move the clock.
#[derive(Debug)]
struct Relay {
    keep: Duration,
    issuer: String,
    last: Option<Good>,
    now: Condition,
}

/// The last key set that passed the checks, and when it was fetched.
#[derive(Debug)]
struct Good {
    body: Arc<[u8]>,
    at: Instant,
    wall: jiff::Timestamp,
}

/// What the last fetch found.
#[derive(Debug)]
enum Condition {
    Starting,
    Fetched,
    Failing(String),
    OtherIssuer(String),
}

/// What the relay serves, as said in its log.
#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Serving,
    ServingLast {
        fetched: jiff::Timestamp,
        why: String,
    },
    NotServing(String),
}

/// The answer to `GET` of the path.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Keys(Arc<[u8]>),
    Unavailable(String),
}

impl Relay {
    fn new(keep: Duration, issuer: String) -> Relay {
        Relay {
            keep,
            issuer,
            last: None,
            now: Condition::Starting,
        }
    }

    /// Takes in a fetch made at `at`.
    fn record(&mut self, fetched: Fetched, at: Instant, wall: jiff::Timestamp) {
        match fetched {
            Fetched::Keys(body) => {
                self.last = Some(Good {
                    body: body.into(),
                    at,
                    wall,
                });
                self.now = Condition::Fetched;
            }
            // Those keys are another issuer's: the last good set goes too.
            Fetched::OtherIssuer(found) => {
                self.last = None;
                self.now = Condition::OtherIssuer(found);
            }
            Fetched::Failed(why) => self.now = Condition::Failing(why),
        }
    }

    fn state(&self, now: Instant) -> State {
        if let Condition::OtherIssuer(found) = &self.now {
            return State::NotServing(format!(
                "the API server's discovery document names the issuer {found}, not {}; the keys it serves are another issuer's",
                self.issuer
            ));
        }
        match (&self.last, &self.now) {
            (Some(good), Condition::Failing(why)) if self.fresh(good, now) => State::ServingLast {
                fetched: good.wall,
                why: why.clone(),
            },
            (Some(good), _) if self.fresh(good, now) => State::Serving,
            (Some(good), condition) => State::NotServing(format!(
                "the last good key set, fetched at {}, is {}s old or more{}",
                good.wall,
                self.keep.as_secs(),
                match condition {
                    Condition::Failing(why) => format!(", and the fetches fail: {why}"),
                    _ => String::new(),
                }
            )),
            (None, Condition::Failing(why)) => {
                State::NotServing(format!("no good key set fetched yet: {why}"))
            }
            (None, _) => State::NotServing("no key set fetched yet".to_owned()),
        }
    }

    fn answer(&self, now: Instant) -> Answer {
        match (self.state(now), &self.last) {
            (State::Serving | State::ServingLast { .. }, Some(good)) => {
                Answer::Keys(good.body.clone())
            }
            (State::NotServing(why), _) => Answer::Unavailable(why),
            (_, None) => Answer::Unavailable("no key set fetched yet".to_owned()),
        }
    }

    /// The last good set is served while it is younger than `keep`.
    fn fresh(&self, good: &Good, now: Instant) -> bool {
        now.saturating_duration_since(good.at) < self.keep
    }

    /// When the last good set stops being served, if that is still to come.
    fn expires(&self, now: Instant) -> Option<Instant> {
        if matches!(self.now, Condition::OtherIssuer(_)) {
            return None;
        }
        let end = self.last.as_ref()?.at.checked_add(self.keep)?;
        (end > now).then_some(end)
    }
}

/// What the relay said last, so that a line is said once per change.
#[derive(Debug, Default)]
struct Said(Option<State>);

impl Said {
    fn change(&mut self, state: State) -> Option<String> {
        if self.0.as_ref() == Some(&state) {
            return None;
        }
        let line = match &state {
            State::Serving => "serving the API server's key set".to_owned(),
            State::ServingLast { fetched, why } => format!(
                "serving the last good key set, fetched at {fetched}, until it is too old: {why}"
            ),
            State::NotServing(why) => format!("serving no key set: {why}"),
        };
        self.0 = Some(state);
        Some(line)
    }
}

/// Serves `GET path` on the listener until dropped. A connection holds a
/// permit from its accept to its end, so no more than `connections` are
/// open, and each ends after `time` whatever its client does. It returns,
/// with the reason, when `accept` has failed for `accept_failing` with no
/// connection accepted between.
async fn serve(
    listener: TcpListener,
    path: Arc<str>,
    relay: Arc<Mutex<Relay>>,
    limits: Limits,
) -> anyhow::Result<()> {
    let open = Arc::new(Semaphore::new(limits.connections));
    let mut failing = Failing::new(limits.accept_failing);
    loop {
        let permit = open
            .clone()
            .acquire_owned()
            .await
            .context("the connections' permits")?;
        let stream = match listener.accept().await {
            Ok((stream, _)) => {
                failing.accepted();
                stream
            }
            Err(e) => {
                if failing.failed(&e, Instant::now())? {
                    eprintln!("tenir key-relay: accepting a connection: {e}");
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let path = path.clone();
        let relay = relay.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ = tokio::time::timeout(
                limits.time,
                answer(stream, &path, &relay, limits.head_bytes),
            )
            .await;
        });
    }
}

/// A run of failed `accept`s: since when, with none accepted between.
#[derive(Debug)]
struct Failing {
    limit: Duration,
    since: Option<Instant>,
}

impl Failing {
    fn new(limit: Duration) -> Failing {
        Failing { limit, since: None }
    }

    fn accepted(&mut self) {
        self.since = None;
    }

    /// Takes in a failed `accept` at `now`: whether it is the first of a run,
    /// to be said, or the reason the relay ends, once the run has lasted
    /// `limit`. A failure that lasts is not one that waiting mends, and a
    /// relay that cannot accept serves nothing: it ends, so that the kubelet
    /// restarts it.
    fn failed(&mut self, error: &std::io::Error, now: Instant) -> anyhow::Result<bool> {
        let Some(since) = self.since else {
            self.since = Some(now);
            return Ok(true);
        };
        let lasted = now.saturating_duration_since(since);
        if lasted >= self.limit {
            bail!(
                "accepting a connection has failed for {}s, with none accepted: {error}",
                lasted.as_secs()
            );
        }
        Ok(false)
    }
}

/// Reads one request's head, up to `head_bytes`, and answers it. The
/// connection is closed after the answer.
async fn answer(
    mut stream: TcpStream,
    path: &str,
    relay: &Mutex<Relay>,
    head_bytes: usize,
) -> std::io::Result<()> {
    let mut head = Vec::with_capacity(512);
    let mut buffer = [0u8; 1024];
    let reply = loop {
        if let Some(end) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break reply(&head[..end], path, relay);
        }
        if head.len() >= head_bytes {
            break Reply::text(
                431,
                "Request Header Fields Too Large",
                "the request is too large\n",
            );
        }
        let room = (head_bytes - head.len()).min(buffer.len());
        let read = stream.read(&mut buffer[..room]).await?;
        if read == 0 {
            return Ok(());
        }
        head.extend_from_slice(&buffer[..read]);
    };
    stream.write_all(&reply.bytes()).await?;
    stream.shutdown().await
}

/// The answer to a request whose head is `head`.
fn reply(head: &[u8], path: &str, relay: &Mutex<Relay>) -> Reply {
    let line = head.split(|b| *b == b'\r').next().unwrap_or_default();
    let line = String::from_utf8_lossy(line);
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Reply::text(400, "Bad Request", "not an HTTP/1 request\n");
    };
    if !version.starts_with("HTTP/1.") {
        return Reply::text(400, "Bad Request", "not an HTTP/1 request\n");
    }
    if target != path || method != "GET" {
        return Reply::text(404, "Not Found", "not found\n");
    }
    match lock(relay).answer(Instant::now()) {
        Answer::Keys(body) => Reply {
            status: 200,
            reason: "OK",
            content_type: "application/json",
            body: body.to_vec(),
        },
        Answer::Unavailable(why) => Reply::text(
            503,
            "Service Unavailable",
            &format!("serving no key set: {why}\n"),
        ),
    }
}

/// One answer, written whole and then the connection closed.
struct Reply {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
}

impl Reply {
    fn text(status: u16, reason: &'static str, body: &str) -> Reply {
        Reply {
            status,
            reason,
            content_type: "text/plain; charset=utf-8",
            body: body.as_bytes().to_vec(),
        }
    }

    fn bytes(&self) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {} {}\r\ncontent-type: {}\r\ncontent-length: {}\r\ncache-control: no-store\r\nconnection: close\r\n",
            self.status,
            self.reason,
            self.content_type,
            self.body.len()
        )
        .into_bytes();
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(&self.body);
        out
    }
}

#[cfg(test)]
mod tests;
