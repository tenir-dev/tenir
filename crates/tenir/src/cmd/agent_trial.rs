// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir agent-trial`: the trial of a declared agent, run by the keeper's
//! Job in the team's runs namespace under the team's trial account,
//! which holds no right in Kubernetes. It calls the door as any
//! caller does, on the draft version's candidate route, with the pod's
//! projected token for the door's audience, and the door's certificate is
//! checked against the cluster's trust bundle:
//!
//! 1. `GET <candidate route><ready path>` with `Tenir-Session:`
//!    [`tenir_keeper::agent_trial::SESSION`] (with none for an agent that
//!    serves per tenant, `--per-tenant`: the trial account is then its own
//!    tenant), again at once while Agent
//!    Substrate's router answers that the session is still resuming or that
//!    no worker has room, and again after a pause while the door or the
//!    session driver answers in the agent's stead (a route not served yet, a
//!    file not read yet, "try later"), as
//!    [`tenir_keeper::agent_trial::next`] says, until an answer decides. It
//!    writes each answer with its class
//!    ([`tenir_keeper::agent_trial::classify`]), which the keeper judges by.
//!    It asks for `--within` from the first request that reached the agent,
//!    and for as long again before one does;
//! 2. `DELETE <candidate route>/_tenir/session` with the same session, so
//!    that the trial leaves no session behind;
//! 3. one line on its output, [`tenir_keeper::agent_trial::line`], with
//!    every answer's class and status, its time from the first request and the start
//!    of its body. The keeper judges it.
//!
//! It follows no redirect and uses no proxy, and the token goes to the door
//! alone. It exits 0 once it has printed its line, whatever the agent
//! answered: what the answers mean is the keeper's to say.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use reqwest::Url;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use tenir_keeper::agent_trial::{
    ANSWERS_MAX, Answer, Class, Next, SAID_CHARS_MAX, SESSION, Seen, classify, next, reaches,
};

/// The header that names the caller's session.
const SESSION_HEADER: &str = "tenir-session";
/// The door's own refusals carry it (`tenir_packs::render::door::REFUSAL_HEADER`).
const REFUSAL_HEADER: &str = tenir_packs::render::door::REFUSAL_HEADER;
/// The door's mark of an agent's own answer on a candidate route.
const AGENT_ANSWER_HEADER: &str = tenir_packs::render::door::AGENT_ANSWER_HEADER;
/// Where Kubernetes takes a container's termination message from.
const TERMINATION_LOG: &str = "/dev/termination-log";
/// The most bytes of an answer's body that the trial reads.
const BODY_BYTES_MAX: usize = 4096;

#[derive(Debug, Clone, clap::Args)]
pub struct AgentTrial {
    /// The draft version's candidate route on the door:
    /// `https://agents.tenir-door.svc/<team>/<agent>/_candidate/<version>`.
    #[arg(long)]
    pub url: String,
    /// The agent's ready path, which the trial asks.
    #[arg(long)]
    pub ready: String,
    /// The pod's projected token for the door's audience.
    #[arg(long, default_value = "/var/run/secrets/tenir-door/token")]
    pub token_file: PathBuf,
    /// The trust bundle that the door's certificate is checked against.
    #[arg(long, default_value = "/run/tenir-door-ca/ca.crt")]
    pub ca_file: PathBuf,
    /// How long the trial asks before it ends without a start, in seconds.
    #[arg(long, default_value_t = tenir_keeper::agent_trial::START_WITHIN_SECONDS)]
    pub within_seconds: u64,
    /// The agent serves per tenant: the trial names no session, so the
    /// trial account is its own tenant on the candidate route. The session
    /// driver answers a per-tenant agent's request that names a session
    /// with 400.
    #[arg(long)]
    pub per_tenant: bool,
}

pub fn run(args: &AgentTrial) -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let seen = runtime.block_on(trial(args));
    let line = tenir_keeper::agent_trial::line_within(&seen);
    // The keeper reads the line from the pod's status, where Kubernetes
    // keeps the container's termination message: it needs no right to
    // read the pod's log.
    let _ = std::fs::write(TERMINATION_LOG, &line);
    println!("{line}");
    Ok(ExitCode::SUCCESS)
}

async fn trial(args: &AgentTrial) -> Seen {
    let mut seen = Seen::default();
    let (client, token) = match client(args).and_then(|c| Ok((c, token(args)?))) {
        Ok(pair) => pair,
        Err(e) => {
            seen.error = Some(e);
            return seen;
        }
    };
    // The token goes over TLS alone, to the door's address and no other.
    let (ready, end) = match urls(args) {
        Ok(urls) => urls,
        Err(e) => {
            seen.error = Some(e);
            return seen;
        }
    };
    let within = Duration::from_secs(args.within_seconds);
    let per_tenant = args.per_tenant;
    let asked = ask_until(within, |timeout| {
        let mut request = client
            .get(ready.clone())
            .header(AUTHORIZATION, token.clone())
            .timeout(timeout);
        if !per_tenant {
            request = request.header(SESSION_HEADER, SESSION);
        }
        async move {
            match request.send().await {
                Ok(answer) => {
                    // The answer's time is when its headers came, whatever
                    // its body takes.
                    let at = tokio::time::Instant::now();
                    let status = answer.status().as_u16();
                    let door = answer
                        .headers()
                        .get(REFUSAL_HEADER)
                        .and_then(|v| v.to_str().ok())
                        .map(|v| v.chars().take(40).collect::<String>());
                    // The door's mark of the agent's own answer, present
                    // with the router's time in milliseconds. No agent or
                    // driver can write it; a driver that put the router's
                    // time on its own answer could cause it, so the door's
                    // refusal header is read before it (`classify`).
                    let own = answer.headers().get(AGENT_ANSWER_HEADER).is_some_and(|v| {
                        !v.is_empty() && v.as_bytes().iter().all(u8::is_ascii_digit)
                    });
                    Asked::Answer {
                        status,
                        said: body(answer).await,
                        door,
                        own,
                        at,
                    }
                }
                // A request that timed out is the start going on past the
                // router's wait; one that could not connect is not.
                Err(e) if e.is_timeout() => Asked::TimedOut,
                Err(e) => Asked::Failed(format!("asking the door: {}", chain(&e.without_url()))),
            }
        }
    })
    .await;
    seen.answers = asked.answers;
    let mut end = client
        .delete(end)
        .header(AUTHORIZATION, token)
        .timeout(Duration::from_secs(30));
    if !per_tenant {
        end = end.header(SESSION_HEADER, SESSION);
    }
    let end = end.send().await;
    seen.ended = end.ok().map(|a| a.status().as_u16());
    seen
}

/// What one request of the ready path came to.
#[derive(Debug, Clone)]
pub(crate) enum Asked {
    Answer {
        status: u16,
        said: String,
        door: Option<String>,
        /// Whether the door marked it as the agent's own.
        own: bool,
        /// When its headers came.
        at: tokio::time::Instant,
    },
    /// It took longer than the time it was given.
    TimedOut,
    /// It could not be sent, or no answer came: why.
    Failed(String),
}

/// What the requests came to: the answers, each with its class, and the
/// whole body of the last, as it was read.
#[derive(Debug, Default)]
pub(crate) struct Asking {
    pub(crate) answers: Vec<Answer>,
    pub(crate) last_body: String,
}

/// Asks the ready path with `ask`, given the time each request may take,
/// and writes each answer with its class
/// ([`tenir_keeper::agent_trial::classify`]) until one decides
/// ([`tenir_keeper::agent_trial::next`]) or the time is up. Before a
/// request reaches the agent, the door, the driver and a pool with no room
/// get `within` to let one through; once one has, the start gets `within`
/// from it. A "no room" answer never reaches the agent. A request held
/// past its time, and the transport's error, are written as answers too. Never more than twice
/// `within` in all, nor [`ANSWERS_MAX`] answers.
async fn ask_until<F, Fut>(within: Duration, ask: F) -> Asking
where
    F: FnMut(Duration) -> Fut,
    Fut: std::future::Future<Output = Asked>,
{
    // The router itself waits 9 seconds for a resume and 5 for room: each
    // request may last that long and a little more.
    ask_until_each(within, within, Duration::from_secs(20), next, ask).await
}

/// [`ask_until`], with `before` for a request to reach the agent and
/// `after` from the request that reached it, never more than the two in
/// all; each request given at most `each`, and `next` saying what follows
/// an answer of each class.
pub(crate) async fn ask_until_each<F, Fut>(
    before: Duration,
    after: Duration,
    each: Duration,
    next: fn(Class) -> Next,
    mut ask: F,
) -> Asking
where
    F: FnMut(Duration) -> Fut,
    Fut: std::future::Future<Output = Asked>,
{
    use tokio::time::Instant;
    let mut asking = Asking::default();
    let started = Instant::now();
    // When the request that reached the agent was sent, since the last
    // "no room".
    let mut reached: Option<Instant> = None;
    let ms =
        |at: Instant| u64::try_from(at.duration_since(started).as_millis()).unwrap_or(u64::MAX);
    while asking.answers.len() < ANSWERS_MAX {
        let left = match reached {
            Some(at) => after.saturating_sub(at.elapsed()),
            None => before.saturating_sub(started.elapsed()),
        }
        .min((before + after).saturating_sub(started.elapsed()));
        if left.is_zero() {
            break;
        }
        let sent = Instant::now();
        let asked = ask(left.min(each)).await;
        let (after_ms, status, said, door, class) = match asked {
            Asked::Answer {
                status,
                said,
                door,
                own,
                at,
            } => {
                let class = classify(status, &said, door.as_deref(), own);
                (ms(at), status, said, door, class)
            }
            Asked::TimedOut => (ms(Instant::now()), 0, String::new(), None, Class::TimedOut),
            Asked::Failed(e) => (ms(Instant::now()), 0, e, None, Class::Transport),
        };
        asking.answers.push(Answer {
            status,
            after_ms,
            sent_ms: ms(sent),
            said: said.chars().take(SAID_CHARS_MAX).collect(),
            door,
            class,
        });
        asking.last_body = said;
        match class {
            Class::NoRoom => reached = None,
            class if reaches(class) => {
                reached.get_or_insert(sent);
            }
            _ => {}
        }
        match next(class) {
            Next::Stop => break,
            Next::Again(pause) => tokio::time::sleep(pause.min(left)).await,
        }
    }
    asking
}

/// The ready path's address and the session's, on the candidate route:
/// `https`, with a host and no credentials of their own.
fn urls(args: &AgentTrial) -> Result<(Url, Url), String> {
    let base =
        Url::parse(args.url.trim_end_matches('/')).map_err(|e| format!("--url: not a URL: {e}"))?;
    if base.scheme() != "https" {
        return Err("--url: not https; the trial sends its token over TLS alone".into());
    }
    if !base.username().is_empty() || base.password().is_some() || base.host_str().is_none() {
        return Err("--url: a URL with credentials in it or no host".into());
    }
    if !args.ready.starts_with('/') {
        return Err("--ready: a path starts with /".into());
    }
    tenir_record::agent::UrlPath::parse(&args.ready).map_err(|e| format!("--ready: {e}"))?;
    let ready = Url::parse(&format!("{base}{}", args.ready))
        .map_err(|e| format!("--ready: not a path: {e}"))?;
    let end = Url::parse(&format!("{base}/_tenir/session")).map_err(|e| format!("--url: {e}"))?;
    // Both stay under the candidate route, whatever the URL parser made of
    // the path.
    let under = format!("{}/", base.path().trim_end_matches('/'));
    for url in [&ready, &end] {
        if url.scheme() != "https" || url.host_str() != base.host_str() {
            return Err("the trial's requests go to the door alone, over https".into());
        }
        if !url.path().starts_with(&under) {
            return Err(format!(
                "the trial's requests stay under {under} on the door, and {} does not",
                url.path()
            ));
        }
    }
    Ok((ready, end))
}

/// The start of an answer's body, as text, at most [`SAID_CHARS_MAX`]
/// characters, from at most [`BODY_BYTES_MAX`] bytes.
async fn body(answer: reqwest::Response) -> String {
    body_within(answer, BODY_BYTES_MAX).await
}

/// The start of an answer's body, as text, from at most `max` bytes.
pub(crate) async fn body_within(mut answer: reqwest::Response, max: usize) -> String {
    let mut bytes = Vec::new();
    while bytes.len() < max {
        match answer.chunk().await {
            Ok(Some(chunk)) => bytes.extend_from_slice(&chunk),
            _ => break,
        }
    }
    bytes.truncate(max);
    // Whole, up to the bytes read: the answer is classified from all of it,
    // and only an excerpt goes into the line.
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A client that trusts the CA file and nothing else, follows no redirect
/// and uses no proxy.
fn client(args: &AgentTrial) -> Result<reqwest::Client, String> {
    client_from(&args.ca_file)
}

/// [`client`], trusting the CA file `ca_file`.
pub(crate) fn client_from(ca_file: &std::path::Path) -> Result<reqwest::Client, String> {
    let file = ca_file.display();
    let pem = std::fs::read(ca_file).map_err(|e| format!("reading the CA {file}: {e}"))?;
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
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("making the client: {}", chain(&e.without_url())))
}

/// The token as the value of `Authorization`, marked sensitive. An error
/// names the file, never what is in it.
fn token(args: &AgentTrial) -> Result<HeaderValue, String> {
    token_from(&args.token_file)
}

/// [`token`], from the file `token_file`.
pub(crate) fn token_from(token_file: &std::path::Path) -> Result<HeaderValue, String> {
    let file = token_file.display();
    let text = std::fs::read_to_string(token_file)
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

pub(crate) fn chain(e: &dyn std::error::Error) -> String {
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

#[cfg(test)]
mod tests {
    use clap::Parser;

    fn args(url: &str, ready: &str) -> super::AgentTrial {
        super::AgentTrial {
            url: url.into(),
            ready: ready.into(),
            token_file: "/t".into(),
            ca_file: "/c".into(),
            within_seconds: 45,
            per_tenant: false,
        }
    }

    /// The token goes over TLS to the door's address alone.
    #[test]
    fn the_trial_asks_https_on_the_door_s_address_alone() {
        let base = "https://agents.tenir-door.svc/growth/notes/_candidate/v1a2b3c4d";
        let (ready, end) = super::urls(&args(base, "/healthz")).unwrap();
        assert_eq!(ready.as_str(), format!("{base}/healthz"));
        assert_eq!(end.as_str(), format!("{base}/_tenir/session"));
        for (url, ready) in [
            (
                "http://agents.tenir-door.svc/growth/notes/_candidate/v1",
                "/healthz",
            ),
            ("https://user:pw@agents.tenir-door.svc/x", "/healthz"),
            (base, "healthz"),
            (base, "@elsewhere.example/x"),
            // Out of the candidate route, plainly or percent-encoded.
            (base, "/../../../growth/helper/_candidate/v1/x"),
            (base, "/%2e%2e/%2E%2E/growth/helper"),
            (base, "/.%2e/x"),
            (base, "/./healthz"),
            (base, "/a\\..\\..\\b"),
            (base, "/a%2f..%2fb"),
        ] {
            assert!(super::urls(&args(url, ready)).is_err(), "{url} {ready}");
        }
    }

    /// The arguments the keeper's Job writes parse with the command's own
    /// parser.
    #[test]
    fn the_job_s_arguments_parse() {
        #[derive(clap::Parser)]
        struct Line {
            #[command(subcommand)]
            command: Command,
        }
        #[derive(clap::Subcommand)]
        enum Command {
            AgentTrial(super::AgentTrial),
        }
        let job = tenir_keeper::agent_trial::job_args(
            "https://agents.tenir-door.svc/growth/notes/_candidate/v1a2b3c4d",
            "/healthz",
        );
        let line =
            Line::try_parse_from(std::iter::once("tenir".to_owned()).chain(job.clone())).unwrap();
        let Command::AgentTrial(args) = line.command;
        assert_eq!(args.ready, "/healthz");
        assert!(!args.per_tenant);
        // The one argument the guard admits after the seven.
        let per_tenant = Line::try_parse_from(
            std::iter::once("tenir".to_owned())
                .chain(job)
                .chain([tenir_packs::render::session_driver::TRIAL_PER_TENANT.to_owned()]),
        )
        .unwrap();
        let Command::AgentTrial(args) = per_tenant.command;
        assert!(args.per_tenant);
        assert_eq!(
            args.within_seconds,
            tenir_keeper::agent_trial::START_WITHIN_SECONDS
        );
    }

    /// Every answer the session driver makes itself, its refusals, its
    /// "try later" and its fixed sentences, reads as the driver's and not
    /// the agent's: the trial waits on it and never refuses the image for
    /// it. A session the driver says crashed is the image's, and the trial
    /// does not wait on it.
    #[test]
    fn every_answer_of_the_session_driver_s_own_is_waited_on() {
        use tenir_keeper::agent_trial::{Class, Next, classify, next};
        use tenir_record::agent::Per;
        use tenir_sessions::door::Sentence;
        use tenir_sessions::{BadRequest, Issuer, OpenError, Refusal};
        let agent = || "notes".to_owned();
        let caller = || "pod:helpdesk/desk".to_owned();
        let mut answers: Vec<(u16, String)> = Vec::new();
        // Each type of the driver's answers is listed through an exhaustive
        // match: a new refusal, bad request, failure or fixed sentence of the
        // driver's does not compile until it is given a kind here, and the
        // test fails until an example of it is listed above.
        let mut kinds: std::collections::BTreeSet<&'static str> = std::collections::BTreeSet::new();
        let refusal_kind = |r: &Refusal| match r {
            Refusal::NotASubject { .. } => "NotASubject",
            Refusal::NotAWorkload { .. } => "NotAWorkload",
            Refusal::BothIssuers => "BothIssuers",
            Refusal::NoSubject { .. } => "NoSubject",
            Refusal::TokenLifeUnknown { .. } => "TokenLifeUnknown",
            Refusal::TokenLivesTooLong { .. } => "TokenLivesTooLong",
            Refusal::NotBoundToAPod => "NotBoundToAPod",
            Refusal::NoIssuer => "NoIssuer",
            Refusal::NotACaller { .. } => "NotACaller",
            Refusal::NotATenantSource { .. } => "NotATenantSource",
            Refusal::ScenarioAccountServes { .. } => "ScenarioAccountServes",
            Refusal::CandidateRoute { .. } => "CandidateRoute",
            Refusal::TrialAccount { .. } => "TrialAccount",
        };
        let bad_kind = |b: &BadRequest| match b {
            BadRequest::NoSession { .. } => "NoSession",
            BadRequest::NotTaken { .. } => "NotTaken",
            BadRequest::BadName(_) => "BadName",
        };
        // A refusal and a bad request are listed by their own types; a
        // version that cannot be used, a passing condition and a fault are
        // answered with a fixed sentence, listed by `Sentence`.
        let open_kind = |e: &OpenError| match e {
            OpenError::Refused(_) | OpenError::BadRequest(_) => "listed by its own type",
            OpenError::VersionUnusable { .. } | OpenError::Later(_) | OpenError::Fault(_) => {
                "answered with a fixed sentence"
            }
            OpenError::Full { .. } => "Full",
            OpenError::AtOnce { .. } => "AtOnce",
            OpenError::NoSuchVersion { .. } => "NoSuchVersion",
            OpenError::Retiring { .. } => "Retiring",
        };
        let sentence_kind = |s: Sentence| match s {
            Sentence::Fault => "Fault",
            Sentence::Later => "Later",
            Sentence::NotRead => "NotRead",
            Sentence::VersionUnusable => "VersionUnusable",
            Sentence::Crashed => "Crashed",
            Sentence::CrashedOften => "CrashedOften",
            Sentence::RestoredLater => "RestoredLater",
            Sentence::NoSession => "SentenceNoSession",
            Sentence::SharedTenant => "SharedTenant",
            Sentence::OnlyDelete => "OnlyDelete",
            Sentence::OnlyPost => "OnlyPost",
        };
        for issuer in [Issuer::ApiServer, Issuer::Substrate] {
            for refusal in [
                Refusal::NotASubject {
                    issuer,
                    subject: "x".into(),
                },
                Refusal::NoSubject { issuer },
                Refusal::TokenLifeUnknown { issuer },
                Refusal::TokenLivesTooLong {
                    issuer,
                    lives: 7200,
                    most: 3600,
                },
            ] {
                kinds.insert(refusal_kind(&refusal));
                answers.push((403, refusal.to_string()));
            }
        }
        for refusal in [
            Refusal::NotAWorkload { actor: agent() },
            Refusal::BothIssuers,
            Refusal::NotBoundToAPod,
            Refusal::NoIssuer,
            Refusal::NotACaller {
                agent: agent(),
                caller: caller(),
            },
            Refusal::NotATenantSource {
                agent: agent(),
                caller: caller(),
            },
            Refusal::ScenarioAccountServes { agent: agent() },
            Refusal::CandidateRoute {
                agent: agent(),
                caller: caller(),
            },
            Refusal::TrialAccount { agent: agent() },
        ] {
            kinds.insert(refusal_kind(&refusal));
            answers.push((403, refusal.to_string()));
        }
        for bad in [
            BadRequest::NoSession { agent: agent() },
            BadRequest::NotTaken {
                agent: agent(),
                per: Per::Tenant,
                header: "Tenir-Session",
            },
            BadRequest::BadName("a b".into()),
        ] {
            kinds.insert(bad_kind(&bad));
            answers.push((400, bad.to_string()));
        }
        for e in [
            OpenError::Full {
                agent: agent(),
                max: 1,
            },
            OpenError::AtOnce {
                agent: agent(),
                at_once: 1,
            },
            OpenError::NoSuchVersion {
                agent: agent(),
                version: "v1".into(),
            },
            OpenError::Retiring { agent: agent() },
        ] {
            kinds.insert(open_kind(&e));
            answers.push((e.answer().status(), e.to_string()));
        }
        for (status, sentence) in [
            (500, Sentence::Fault),
            (503, Sentence::Later),
            (503, Sentence::NotRead),
            (503, Sentence::VersionUnusable),
            (404, Sentence::NoSession),
            (403, Sentence::SharedTenant),
            (405, Sentence::OnlyDelete),
            (405, Sentence::OnlyPost),
        ] {
            kinds.insert(sentence_kind(sentence));
            for id in ["", "7a384ead"] {
                answers.push((status, sentence.sentence("growth", id)));
            }
        }
        // The door server's own words, written where it answers.
        for (status, said) in [
            (403, "the door named no route of growth's agents (\"x\")"),
            (
                403,
                "this is growth's session driver, and the route is claims's",
            ),
            (403, "the door named no agent of growth (\"x\")"),
            (403, "the path is not under the route growth/notes"),
            (
                403,
                "the path is not under the candidate route of growth/notes",
            ),
            (404, "notes has no version \"x\""),
            (404, "growth's session driver serves no agent notes"),
            (
                503,
                "this replica of growth's session driver does not lead now: try again",
            ),
            (503, "this session driver does not hold the lease"),
            (500, "the door's question carries no HTTP request"),
        ] {
            answers.push((status, said.to_owned()));
        }
        let scenario =
            tenir_record::agent::scenario_caller(&tenir_record::Name::new("growth").unwrap());
        answers.push((
            501,
            tenir_sessions::door::not_offered("growth", scenario.as_ref()),
        ));
        for (status, said) in &answers {
            assert_eq!(
                classify(*status, said, None, false),
                Class::Driver,
                "{status} {said}"
            );
            assert_ne!(next(Class::Driver), Next::Stop);
        }
        // A session that crashed, the first time or again after a restore,
        // is the image's.
        for crashed in [
            Sentence::Crashed,
            Sentence::CrashedOften,
            Sentence::RestoredLater,
        ] {
            kinds.insert(sentence_kind(crashed));
            let said = crashed.sentence("growth", "");
            assert_eq!(classify(503, &said, None, false), Class::Crashed, "{said}");
        }
        // Every kind has an example: 13 refusals, 3 bad requests, 4
        // failures of their own and 11 fixed sentences.
        assert_eq!(kinds.len(), 13 + 3 + 4 + 11, "{kinds:?}");
    }

    /// A stand-in door: each request takes the next step's time, then
    /// answers it; a step longer than the request's time times out. The
    /// last step repeats.
    fn stand_in(
        steps: Vec<(u64, super::Asked)>,
    ) -> impl FnMut(
        std::time::Duration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = super::Asked>>> {
        let mut steps = std::collections::VecDeque::from(steps);
        move |timeout| {
            let (ms, asked) = if steps.len() > 1 {
                steps.pop_front().unwrap()
            } else {
                steps.front().cloned().unwrap()
            };
            Box::pin(async move {
                let took = std::time::Duration::from_millis(ms);
                if took > timeout {
                    tokio::time::sleep(timeout).await;
                    return super::Asked::TimedOut;
                }
                tokio::time::sleep(took).await;
                // Its headers come when the step ends.
                match asked {
                    super::Asked::Answer {
                        status,
                        said,
                        door,
                        own,
                        ..
                    } => super::Asked::Answer {
                        status,
                        said,
                        door,
                        own,
                        at: tokio::time::Instant::now(),
                    },
                    other => other,
                }
            })
        }
    }

    /// An answer the door did not mark as the agent's own: the door's, the
    /// driver's or the router's.
    fn says(status: u16, said: &str) -> super::Asked {
        super::Asked::Answer {
            status,
            said: said.into(),
            door: None,
            own: false,
            at: tokio::time::Instant::now(),
        }
    }

    /// The agent's own answer, which the door marks so.
    fn agent(status: u16, said: &str) -> super::Asked {
        super::Asked::Answer {
            status,
            said: said.into(),
            door: None,
            own: true,
            at: tokio::time::Instant::now(),
        }
    }

    const NO_SUCH_AGENT: &str = "no such agent\n";
    const NOT_READ: &str = "growth's session driver has not read this agent's file: try again later; the driver's log has the cause";
    const RESUMING: &str = "actor growth/notes--p1 is still resuming, retry";
    const NO_ROOM: &str = "actor growth/notes--p1 unavailable: no worker has room for the actor";
    const FAILED: &str = "error resuming actor growth/notes-8080--p5a17e4c05a7288ade5f6";

    fn seen_of(asking: super::Asking) -> tenir_keeper::agent_trial::Seen {
        tenir_keeper::agent_trial::Seen {
            answers: asking.answers,
            error: None,
            ended: Some(204),
            cut: false,
        }
    }

    fn size(cpu: &str) -> tenir_keeper::agent_trial::Size {
        tenir_keeper::agent_trial::Size {
            cpu: tenir_record::values::Quantity::parse(cpu).unwrap(),
            memory: tenir_record::values::Quantity::parse("2Gi").unwrap(),
        }
    }

    /// The Job against the stand-in door `steps`, judged at 1 CPU declared
    /// as at the draft allocation, or at `declared`.
    async fn run(
        steps: Vec<(u64, super::Asked)>,
        declared: &str,
    ) -> (
        tenir_keeper::agent_trial::Seen,
        tenir_keeper::agent_trial::Verdict,
    ) {
        let asking = super::ask_until(std::time::Duration::from_secs(45), stand_in(steps)).await;
        let seen = seen_of(asking);
        let verdict =
            tenir_keeper::agent_trial::judge(&seen, "/healthz", &size("1"), &size(declared), &[]);
        (seen, verdict)
    }

    fn classes(seen: &tenir_keeper::agent_trial::Seen) -> Vec<tenir_keeper::agent_trial::Class> {
        seen.answers.iter().map(|a| a.class).collect()
    }

    /// The door's and the driver's own answers come first: the Job waits on
    /// each, asks again after its pause, writes each with its class, and
    /// the start counts from the first request that reached the agent.
    #[tokio::test(start_paused = true)]
    async fn the_door_s_and_the_driver_s_answers_come_before_the_start() {
        use tenir_keeper::agent_trial::{Class::*, Verdict, measured_start};
        let (seen, verdict) = run(
            vec![
                (5, says(404, NO_SUCH_AGENT)),
                (5, says(404, NO_SUCH_AGENT)),
                (10, says(503, NOT_READ)),
                (2_000, says(503, RESUMING)),
                (1_300, agent(200, "ok")),
            ],
            "1",
        )
        .await;
        assert_eq!(classes(&seen), [Door, Door, Driver, Resuming, Agent]);
        // Three answers of theirs, each 3 s apart: the fourth request, sent
        // at 9.02 s, is the first that reached the agent.
        assert_eq!(seen.answers[3].sent_ms, 9_020);
        assert_eq!(measured_start(&seen), Some(3_300));
        assert_eq!(
            verdict,
            Verdict::Answered(tenir_keeper::agent_trial::Start::Measured(3_300))
        );
    }

    /// No room never reaches the agent: a full pool at the first ask, then
    /// a 4 s start, is a 4 s start, not 9 s.
    #[tokio::test(start_paused = true)]
    async fn no_room_before_the_start_does_not_count_in_it() {
        use tenir_keeper::agent_trial::{Class::*, Verdict};
        let (seen, verdict) = run(
            vec![(5_000, says(503, NO_ROOM)), (4_000, agent(200, "ok"))],
            "1",
        )
        .await;
        assert_eq!(classes(&seen), [NoRoom, Agent]);
        assert_eq!(
            verdict,
            Verdict::Answered(tenir_keeper::agent_trial::Start::Measured(4_000))
        );
        let (seen, verdict) = run(
            vec![
                (5_000, says(503, NO_ROOM)),
                (9_000, says(503, RESUMING)),
                (1_000, agent(200, "ok")),
            ],
            "4",
        )
        .await;
        assert_eq!(classes(&seen), [NoRoom, Resuming, Agent]);
        assert_eq!(
            verdict,
            Verdict::Answered(tenir_keeper::agent_trial::Start::Measured(10_000))
        );
    }

    /// An answer of the door's, the driver's or no room after the request
    /// that reached the agent and before its first answer: the measurement
    /// tells nothing.
    #[tokio::test(start_paused = true)]
    async fn an_answer_of_the_door_s_inside_the_start_leaves_no_start() {
        use tenir_keeper::agent_trial::{Verdict, measured_start};
        let team_full = super::Asked::Answer {
            status: 503,
            said: "this team's agents hold as many requests as the door lets one team hold; try again later\n".into(),
            door: Some("team-full".into()),
            own: false,
            at: tokio::time::Instant::now(),
        };
        for between in [team_full, says(503, NOT_READ), says(503, NO_ROOM)] {
            let (seen, verdict) = run(
                vec![
                    (9_000, says(503, RESUMING)),
                    (2, between),
                    (800, agent(200, "ok")),
                ],
                "1",
            )
            .await;
            assert_eq!(measured_start(&seen), None);
            // The image answered 200: proposed, with no start.
            let Verdict::Answered(tenir_keeper::agent_trial::Start::NotMeasured(why)) = verdict
            else {
                panic!("{verdict:?}")
            };
            assert!(why.contains("after the first request"), "{why}");
        }
    }

    /// A connection terminated is waited on like the door's answers, never
    /// asked once more, and refuses nothing: a line made only of them tells
    /// nothing and says the image may exit right after it comes up; a 200
    /// after one is proposed with no start.
    #[tokio::test(start_paused = true)]
    async fn a_termination_is_waited_on_and_refuses_nothing() {
        use tenir_keeper::agent_trial::{CONNECTION_TERMINATION, Class::*, Start, Verdict};
        // Before the reaching request: waited on, then the 200, no start.
        let (seen, verdict) = run(
            vec![
                (40, says(503, CONNECTION_TERMINATION)),
                (9_000, says(503, RESUMING)),
                (1_000, agent(200, "ok")),
            ],
            "4",
        )
        .await;
        assert_eq!(classes(&seen), [Terminated, Resuming, Agent]);
        assert!(
            matches!(verdict, Verdict::Answered(Start::NotMeasured(_))),
            "{verdict:?}"
        );
        // Only terminations, for the whole time: tells nothing.
        let (seen, verdict) = run(vec![(40, says(503, CONNECTION_TERMINATION))], "1").await;
        assert!(seen.answers.iter().all(|a| a.class == Terminated));
        let Verdict::TellsNothing { why, .. } = verdict else {
            panic!("{verdict:?}")
        };
        assert!(why.contains("may exit right after it comes up"), "{why}");
        // After the reaching request: waited on after the pause, twice, and
        // the 200 that follows is proposed, with no start.
        let (seen, verdict) = run(
            vec![
                (9_000, says(503, RESUMING)),
                (40, says(503, CONNECTION_TERMINATION)),
                (30, says(503, CONNECTION_TERMINATION)),
                (5, agent(200, "ok")),
            ],
            "1",
        )
        .await;
        assert_eq!(classes(&seen), [Resuming, Terminated, Terminated, Agent]);
        assert_eq!(
            seen.answers[2].sent_ms, 12_040,
            "asked again after the pause"
        );
        assert!(
            matches!(verdict, Verdict::Answered(Start::NotMeasured(_))),
            "{verdict:?}"
        );
    }

    /// The router's failed resume refuses only at or past the probe's time
    /// from the request that reached the agent; sooner, it tells nothing.
    #[tokio::test(start_paused = true)]
    async fn a_failed_resume_refuses_only_past_the_probe_s_time() {
        use tenir_keeper::agent_trial::{NEVER_CAME_UP, Verdict};
        let (_, verdict) = run(vec![(12_000, says(500, FAILED))], "1").await;
        let Verdict::TellsNothing { why, .. } = verdict else {
            panic!("{verdict:?}")
        };
        assert!(why.contains("sooner than its wakeup probe's"), "{why}");
        let (_, verdict) = run(
            vec![
                (9_000, says(503, RESUMING)),
                (9_000, says(503, RESUMING)),
                (9_000, says(503, RESUMING)),
                (4_100, says(500, FAILED)),
            ],
            "1",
        )
        .await;
        let Verdict::Refused(why) = verdict else {
            panic!("{verdict:?}")
        };
        assert!(why.starts_with(NEVER_CAME_UP), "{why}");
    }

    /// A door that never lets a request through: the Job asks for `within`
    /// and stops; the trial did not reach the agent.
    #[tokio::test(start_paused = true)]
    async fn a_door_that_never_lets_a_request_through_ends_the_asking_in_its_time() {
        use tenir_keeper::agent_trial::Verdict;
        let started = tokio::time::Instant::now();
        let (seen, verdict) = run(vec![(5, says(404, NO_SUCH_AGENT))], "1").await;
        assert!(started.elapsed() <= std::time::Duration::from_secs(46));
        assert_eq!(seen.answers.len(), 15);
        assert!(
            matches!(verdict, Verdict::TellsNothing { tried: false, .. }),
            "{verdict:?}"
        );
    }

    /// Once a request reached the agent, the start gets `within` of its own
    /// from it, and never more than twice `within` in all; a start that
    /// never comes tells nothing. A request the router holds past the Job's
    /// 20 s is written as held, and no start is measured across it.
    #[tokio::test(start_paused = true)]
    async fn a_start_that_never_comes_gets_its_own_time_and_tells_nothing() {
        use tenir_keeper::agent_trial::{Class::*, NO_ANSWER, Verdict, measured_start};
        let started = tokio::time::Instant::now();
        let (_, verdict) = run(
            vec![
                (5, says(404, NO_SUCH_AGENT)),
                (5, says(404, NO_SUCH_AGENT)),
                (9_000, says(503, RESUMING)),
            ],
            "1",
        )
        .await;
        let took = started.elapsed();
        assert!(took >= std::time::Duration::from_secs(51), "{took:?}");
        assert!(took <= std::time::Duration::from_secs(90), "{took:?}");
        let Verdict::TellsNothing { why, .. } = verdict else {
            panic!("{verdict:?}")
        };
        assert!(why.starts_with(NO_ANSWER), "{why}");
        let (seen, _) = run(
            vec![(5, says(404, NO_SUCH_AGENT)), (30_000, agent(200, "ok"))],
            "4",
        )
        .await;
        assert_eq!(seen.answers[1].class, TimedOut);
        assert_eq!(seen.answers[1].sent_ms, 3_005);
        assert_eq!(measured_start(&seen), None, "no answer of the agent's came");
    }

    /// The agent's own answer ends the asking at once, whatever it is; the
    /// transport's error is written as an answer, and ends it too.
    #[tokio::test(start_paused = true)]
    async fn the_agent_s_own_answer_or_the_transport_s_error_ends_the_asking() {
        use tenir_keeper::agent_trial::Class::*;
        let (seen, _) = run(
            vec![(40, agent(500, "internal error")), (5, agent(200, "ok"))],
            "1",
        )
        .await;
        assert_eq!(classes(&seen), [Agent]);
        let (seen, verdict) = run(
            vec![(5, super::Asked::Failed("asking the door: refused".into()))],
            "1",
        )
        .await;
        assert_eq!(classes(&seen), [Transport]);
        assert!(matches!(
            verdict,
            tenir_keeper::agent_trial::Verdict::TellsNothing { tried: true, .. }
        ));
    }

    /// An answer is the agent's own only when the door marked it so: a 200
    /// with no mark, as an older door gives every answer, ends the asking
    /// and tells nothing, never a pass; with the mark, it passes.
    #[tokio::test(start_paused = true)]
    async fn an_answer_the_door_did_not_mark_is_not_the_agent_s() {
        use tenir_keeper::agent_trial::{Class::*, Start, Verdict};
        let (seen, verdict) = run(vec![(1_300, says(200, "ok"))], "1").await;
        assert_eq!(classes(&seen), [Unknown]);
        let Verdict::TellsNothing { why, tried: true } = verdict else {
            panic!("{verdict:?}")
        };
        assert!(
            why.contains("does not say which answers are an agent's"),
            "{why}"
        );
        let (seen, verdict) = run(vec![(1_300, agent(200, "ok"))], "1").await;
        assert_eq!(classes(&seen), [Agent]);
        assert_eq!(verdict, Verdict::Answered(Start::Measured(1_300)));
    }

    /// An answer's time is when its headers came: a body that trickles in
    /// adds nothing to the start.
    #[tokio::test(start_paused = true)]
    async fn an_answer_is_timed_at_its_headers() {
        let asking = super::ask_until(std::time::Duration::from_secs(45), |_| {
            Box::pin(async {
                tokio::time::sleep(std::time::Duration::from_millis(1_300)).await;
                let at = tokio::time::Instant::now();
                tokio::time::sleep(std::time::Duration::from_millis(4_000)).await;
                super::Asked::Answer {
                    status: 200,
                    said: "ok".into(),
                    door: None,
                    own: true,
                    at,
                }
            })
        })
        .await;
        assert_eq!(asking.answers[0].after_ms, 1_300);
    }

    /// The router's words for a connection terminated are the session
    /// driver's own constant.
    #[test]
    fn the_connection_termination_is_the_session_driver_s_constant() {
        assert_eq!(
            tenir_keeper::agent_trial::CONNECTION_TERMINATION,
            tenir_sessions::door::envoy::CONNECTION_TERMINATION
        );
    }
}
