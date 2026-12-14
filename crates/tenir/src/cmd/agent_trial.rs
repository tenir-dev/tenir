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
//!    [`tenir_keeper::agent_trial::SESSION`], again at once while Agent
//!    Substrate's router answers that the session is still resuming or that
//!    no worker has room, and again after a pause while the door or the
//!    session driver answers in the agent's stead
//!    ([`tenir_keeper::agent_trial::whose`]: a route not served yet, a file
//!    not read yet, "try later"), until another answer comes. It asks for
//!    `--within` from the first request that went past the door and the
//!    driver, and for as long again before one does;
//! 2. `DELETE <candidate route>/_tenir/session` with the same session, so
//!    that the trial leaves no session behind;
//! 3. one line on its output, [`tenir_keeper::agent_trial::line`], with
//!    every answer's status, its time from the first request and the start
//!    of its body. The keeper judges it.
//!
//! It follows no redirect and uses no proxy, and the token goes to the door
//! alone. It exits 0 once it has printed its line, whatever the agent
//! answered: what the answers mean is the keeper's to say.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use reqwest::Url;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use tenir_keeper::agent_trial::{
    ANSWERS_MAX, Answer, SAID_CHARS_MAX, SESSION, Seen, ask_again_after, goes_on, whose,
};

/// The header that names the caller's session.
const SESSION_HEADER: &str = "tenir-session";
/// The door's own refusals carry it (`tenir_packs::render::door::REFUSAL_HEADER`).
const REFUSAL_HEADER: &str = tenir_packs::render::door::REFUSAL_HEADER;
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
    let started = Instant::now();
    // When the first request was sent that went past the door and the
    // driver since they last answered: the start's time runs from it.
    let mut reached: Option<Instant> = None;
    while seen.answers.len() < ANSWERS_MAX {
        // Before a request reaches the agent, the door and the driver get
        // `within` to let it; once one has, the start gets `within` of its
        // own.
        let left = match reached {
            Some(at) => within.saturating_sub(at.elapsed()),
            None => within.saturating_sub(started.elapsed()),
        }
        .min((within * 2).saturating_sub(started.elapsed()));
        if left.is_zero() {
            break;
        }
        let sent = Instant::now();
        let sent_ms = u64::try_from(sent.duration_since(started).as_millis()).unwrap_or(u64::MAX);
        // The router itself waits 9 seconds for a resume and 5 for room:
        // each request may last that long and a little more.
        let answer = client
            .get(ready.clone())
            .header(AUTHORIZATION, token.clone())
            .header(SESSION_HEADER, SESSION)
            .timeout(left.min(Duration::from_secs(20)))
            .send()
            .await;
        let after_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        match answer {
            Ok(answer) => {
                let status = answer.status().as_u16();
                let door = answer
                    .headers()
                    .get(REFUSAL_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .map(|v| v.chars().take(40).collect::<String>());
                let said = body(answer).await;
                let more = goes_on(status, &said, door.as_deref());
                let pause = ask_again_after(status, &said, door.as_deref());
                if whose(status, &said, door.as_deref()).is_some() {
                    reached = None;
                } else {
                    reached.get_or_insert(sent);
                }
                seen.answers.push(Answer {
                    status,
                    after_ms,
                    sent_ms,
                    said,
                    door,
                });
                if !more {
                    break;
                }
                tokio::time::sleep(pause.min(left)).await;
            }
            // A request that timed out is the start going on past the
            // router's wait; one that could not connect is not.
            Err(e) if e.is_timeout() => {
                reached.get_or_insert(sent);
                continue;
            }
            Err(e) => {
                seen.error = Some(format!("asking the door: {}", chain(&e.without_url())));
                break;
            }
        }
    }
    let end = client
        .delete(end)
        .header(AUTHORIZATION, token)
        .header(SESSION_HEADER, SESSION)
        .timeout(Duration::from_secs(30))
        .send()
        .await;
    seen.ended = end.ok().map(|a| a.status().as_u16());
    seen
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
async fn body(mut answer: reqwest::Response) -> String {
    let mut bytes = Vec::new();
    while bytes.len() < BODY_BYTES_MAX {
        match answer.chunk().await {
            Ok(Some(chunk)) => bytes.extend_from_slice(&chunk),
            _ => break,
        }
    }
    bytes.truncate(BODY_BYTES_MAX);
    String::from_utf8_lossy(&bytes)
        .chars()
        .take(SAID_CHARS_MAX)
        .collect()
}

/// A client that trusts the CA file and nothing else, follows no redirect
/// and uses no proxy.
fn client(args: &AgentTrial) -> Result<reqwest::Client, String> {
    let file = args.ca_file.display();
    let pem = std::fs::read(&args.ca_file).map_err(|e| format!("reading the CA {file}: {e}"))?;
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
    let file = args.token_file.display();
    let text = std::fs::read_to_string(&args.token_file)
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
        let line = Line::try_parse_from(std::iter::once("tenir".to_owned()).chain(job)).unwrap();
        let Command::AgentTrial(args) = line.command;
        assert_eq!(args.ready, "/healthz");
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
        use tenir_keeper::agent_trial::{NotTheAgent, goes_on, whose};
        use tenir_record::agent::Per;
        use tenir_sessions::door::Sentence;
        use tenir_sessions::{BadRequest, Issuer, OpenError, Refusal};
        let agent = || "notes".to_owned();
        let caller = || "pod:helpdesk/desk".to_owned();
        let mut answers: Vec<(u16, String)> = Vec::new();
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
        ] {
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
            (
                501,
                "growth's session driver does not answer this _tenir/ call yet",
            ),
        ] {
            answers.push((status, said.to_owned()));
        }
        for (status, said) in &answers {
            assert_eq!(
                whose(*status, said, None),
                Some(NotTheAgent::Driver),
                "{status} {said}"
            );
            assert!(goes_on(*status, said, None), "{status} {said}");
        }
        // A session that crashed, the first time or again after a restore,
        // is the image's.
        for crashed in [
            Sentence::Crashed,
            Sentence::CrashedOften,
            Sentence::RestoredLater,
        ] {
            let said = crashed.sentence("growth", "");
            assert_eq!(whose(503, &said, None), None, "{said}");
            assert!(!goes_on(503, &said, None), "{said}");
        }
    }
}
