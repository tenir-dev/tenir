// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir agent-trial`: the trial of a declared agent, run by the keeper's
//! Job in the team's runs namespace under the team's scenario account
//! (design 4, step 3; 5, "Who holds what"; 6.7). It calls the door as any
//! caller does, on the draft version's candidate route, with the pod's
//! projected token for the door's audience, and the door's certificate is
//! checked against the cluster's trust bundle:
//!
//! 1. `GET <candidate route><ready path>` with `Tenir-Session:`
//!    [`tenir_keeper::agent_trial::SESSION`], again at once while Agent
//!    Substrate's router answers that the session is still resuming or that
//!    no worker has room, until another answer comes or `--within` passes;
//! 2. `DELETE <candidate route>/_tenir/session` with the same session, so
//!    that the trial leaves no session behind (design 19.10);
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
use reqwest::header::{AUTHORIZATION, HeaderValue};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use tenir_keeper::agent_trial::{ANSWERS_MAX, Answer, SAID_CHARS_MAX, SESSION, Seen, goes_on};

/// The header that names the caller's session (design 6.3).
const SESSION_HEADER: &str = "tenir-session";
/// The door's own refusals carry it (`tenir_packs::render::door::REFUSAL_HEADER`).
const REFUSAL_HEADER: &str = tenir_packs::render::door::REFUSAL_HEADER;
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
    println!("{}", tenir_keeper::agent_trial::line(&seen));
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
    let base = args.url.trim_end_matches('/');
    let ready = format!("{base}{}", args.ready);
    let within = Duration::from_secs(args.within_seconds);
    let started = Instant::now();
    while seen.answers.len() < ANSWERS_MAX {
        let left = within.saturating_sub(started.elapsed());
        if left.is_zero() {
            break;
        }
        // The router itself waits 9 seconds for a resume and 5 for room:
        // each request may last that long and a little more.
        let answer = client
            .get(&ready)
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
                seen.answers.push(Answer {
                    status,
                    after_ms,
                    said,
                    door,
                });
                if !more {
                    break;
                }
            }
            // A request that timed out is the start going on past the
            // router's wait; one that could not connect is not.
            Err(e) if e.is_timeout() => continue,
            Err(e) => {
                seen.error = Some(format!("asking {ready}: {}", chain(&e.without_url())));
                break;
            }
        }
    }
    let end = client
        .delete(format!("{base}/_tenir/session"))
        .header(AUTHORIZATION, token)
        .header(SESSION_HEADER, SESSION)
        .timeout(Duration::from_secs(30))
        .send()
        .await;
    seen.ended = end.ok().map(|a| a.status().as_u16());
    seen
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
}
