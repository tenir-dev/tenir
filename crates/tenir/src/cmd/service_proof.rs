// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir service-proof`: the checks of a service, run by a Job in the
//! namespace of the team's services. It sends the requests of its plan
//! ([`tenir_packs::render::service_plan::Plan`]) to one version of the
//! service, round after round and one at a time, as any caller does: over
//! plain HTTP, with no token, each on a connection of its own, and never
//! twice. It follows no redirect and uses no proxy.
//!
//! Each answer is judged as it comes ([`tenir_keeper::service_proof::judge`]),
//! by its status, its body and its time, which is measured from the start of
//! the request to the answer's last byte. It waits a little longer than the
//! service may take, so that it can tell an answer that is late from none.
//!
//! It looks for the service's address once, before its first request: the
//! address stays the same while the service is placed, and a name that is not
//! found says nothing of how the service answers.
//!
//! Its last line, which is also its termination message, says what it saw. It
//! exits with 0 when every scenario passed as often as the plan asks, with 1
//! when one did not, and with 2 when it could not try.

use std::error::Error as _;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context as _;
use reqwest::Url;
use reqwest::header::CONTENT_TYPE;
use tenir_keeper::request_proof::{BODY_BYTES_MAX, Verdict, share_lost};
use tenir_keeper::service_proof::{Came, Ended, ScenarioSeen, Seen, judge, line_within, verdict};
use tenir_packs::render::service_plan::{ADDRESS_WITHIN_SECONDS, Plan, PlanScenario};
use tokio::time::{Instant, sleep, timeout, timeout_at};

use super::agent_trial::chain;

/// Where Kubernetes takes a container's termination message from.
const TERMINATION_LOG: &str = "/dev/termination-log";

/// How much longer than an answer may take the check waits for it. It leaves
/// the rest of [`tenir_packs::render::service_plan::BESIDE_THE_ANSWER_MS`] to
/// send the request and to judge the answer.
const LONGER: Duration = Duration::from_millis(500);

/// How long after a name was not found it is looked up again: the network of
/// a pod that just started may need a moment.
const LOOK_AGAIN_AFTER: Duration = Duration::from_millis(500);

/// How the service's log names who asks.
const USER_AGENT: &str = "tenir-service-proof";

#[derive(Debug, Clone, clap::Args)]
pub struct ServiceProof {
    /// The address of the version to check, such as
    /// `http://checkout-candidate.tenir-services-shop.svc`.
    #[arg(long)]
    pub url: String,
    /// The file that says what to send and how to judge the answers: JSON.
    #[arg(long)]
    pub plan: PathBuf,
    /// How many rounds to run, one after another.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=100))]
    pub rounds: u32,
    /// Run a round of the schedule: without the scenarios that are for proofs
    /// only.
    #[arg(long)]
    pub cadence: bool,
}

pub fn run(args: &ServiceProof) -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let seen = runtime.block_on(async {
        let stop = super::stopped();
        tokio::select! {
            seen = proof(args) => seen,
            () = stop => could_not(args, "it was stopped before it was done".to_owned()),
        }
    });
    // Dropping the runtime would wait for a lookup that still hangs.
    runtime.shutdown_background();
    let line = line_within(&seen);
    // The file is there where Kubernetes runs this, and nowhere else.
    let message = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(TERMINATION_LOG);
    let _ = message.and_then(|mut file| file.write_all(line.as_bytes()));
    println!("{line}");
    Ok(ExitCode::from(match verdict(&seen) {
        Verdict::Kept => 0,
        Verdict::Unmet(_) => 1,
        Verdict::TellsNothing(_) => 2,
    }))
}

/// What a check says that could not try.
fn could_not(args: &ServiceProof, why: String) -> Seen {
    Seen {
        rounds: args.rounds,
        error: Some(why),
        ..Seen::default()
    }
}

async fn proof(args: &ServiceProof) -> Seen {
    let started = Instant::now();
    let ready = async {
        let plan = read_plan(&args.plan)?;
        let service = Service::at(&args.url, started).await?;
        Ok::<_, String>((plan, service))
    };
    let (plan, service) = match ready.await {
        Ok(ready) => ready,
        Err(why) => return could_not(args, why),
    };
    let must_pass = plan.must_pass_of(args.rounds);
    let end = started + Duration::from_secs(plan.longest_seconds(args.rounds, args.cadence));
    let scenarios: Vec<&PlanScenario> = plan.round(args.cadence).collect();
    let mut seen: Vec<ScenarioSeen> = scenarios
        .iter()
        .map(|scenario| ScenarioSeen {
            name: scenario.name.to_string(),
            ..ScenarioSeen::default()
        })
        .collect();
    for _ in 0..args.rounds {
        for (scenario, seen) in scenarios.iter().zip(&mut seen) {
            // A scenario that can no longer pass is not sent again: it would
            // only cost the service another request.
            if share_lost(seen, args.rounds, must_pass) {
                continue;
            }
            // Every request fits, unless the node kept the check waiting. The
            // Job's deadline would then take the result with it.
            if Instant::now() + Duration::from_millis(plan.request_ms()) > end {
                seen.add(
                    None,
                    Ended::TellsNothing("the check's time was over before its turn".to_owned()),
                );
                continue;
            }
            let came = service.ask(scenario, plan.answer_within_ms).await;
            let ended = judge(scenario, plan.answer_within_ms, &came);
            seen.add(Some(&came), ended);
        }
    }
    Seen {
        rounds: args.rounds,
        must_pass,
        scenarios: seen,
        ..Seen::default()
    }
}

fn read_plan(file: &std::path::Path) -> Result<Plan, String> {
    let name = file.display();
    let text = std::fs::read_to_string(file)
        .map_err(|e| format!("the plan {name} could not be read: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("the plan {name} is not one: {e}"))
}

/// The service under check: the one address that every request goes to.
struct Service {
    base: Url,
    client: reqwest::Client,
}

impl Service {
    /// The service at `url`, whose name is looked up now, for as long as the
    /// command that began at `started` has for it.
    async fn at(url: &str, started: Instant) -> Result<Self, String> {
        let base = Url::parse(url).map_err(|e| format!("--url is not an address: {e}"))?;
        if base.scheme() != "http"
            || !base.username().is_empty()
            || base.password().is_some()
            || base.path() != "/"
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(
                "--url is http:// and the service's name, with nothing after it".to_owned(),
            );
        }
        let mut client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .http1_only()
            // No connection is kept for the next request.
            .pool_max_idle_per_host(0);
        // An address in place of a name has nothing to look up.
        if let Some(name) = base.domain() {
            let port = base.port_or_known_default().unwrap_or(80);
            let addresses = look_up(name, port, started).await?;
            client = client.resolve_to_addrs(name, &addresses);
        }
        let client = client
            .build()
            .map_err(|e| format!("the client could not be made: {}", chain(&e)))?;
        Ok(Self { base, client })
    }

    /// Sends `scenario`'s request once, and says what came of it.
    async fn ask(&self, scenario: &PlanScenario, within_ms: u64) -> Came {
        // A path of the plan starts with one `/`, so it cannot name another
        // host.
        let Ok(url) = self.base.join(scenario.path.as_str()) else {
            return Came::NotSent("its path makes no address".to_owned());
        };
        let method = match reqwest::Method::from_bytes(scenario.method.as_str().as_bytes()) {
            Ok(method) => method,
            Err(e) => return Came::NotSent(e.to_string()),
        };
        let mut request = self.client.request(method, url);
        if let Some(kind) = &scenario.content_type {
            request = request.header(CONTENT_TYPE, kind);
        }
        if let Some(body) = &scenario.body {
            request = request.body(body.clone());
        }
        let started = Instant::now();
        let last = started + Duration::from_millis(within_ms) + LONGER;
        let mut answer = match timeout_at(last, request.send()).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(e)) => return no_answer(&e),
            Err(_) => return Came::Nothing,
        };
        let status = answer.status().as_u16();
        let (mut body, mut more) = (Vec::new(), false);
        loop {
            match timeout_at(last, answer.chunk()).await {
                // All of it is read, since the time runs to its last byte, and
                // only its start is kept.
                Ok(Ok(Some(chunk))) => {
                    let room = BODY_BYTES_MAX - body.len();
                    more |= chunk.len() > room;
                    body.extend_from_slice(&chunk[..chunk.len().min(room)]);
                }
                Ok(Ok(None)) => break,
                Ok(Err(_)) => return Came::BrokenOff { status },
                Err(_) => return Came::Unfinished { status },
            }
            // A body that never ends and never makes the check wait would
            // never meet the timeout.
            if Instant::now() > last {
                return Came::Unfinished { status };
            }
        }
        let took = started.elapsed();
        Came::Answer {
            status,
            body: String::from_utf8_lossy(&body).into_owned(),
            more,
            // Up to the next millisecond: 300.4 ms is over 300 ms.
            took_ms: u64::try_from(took.as_micros().div_ceil(1_000)).unwrap_or(u64::MAX),
        }
    }
}

/// The addresses of `name`, looked up again while it is not found.
async fn look_up(name: &str, port: u16, started: Instant) -> Result<Vec<SocketAddr>, String> {
    let end = started + Duration::from_secs(ADDRESS_WITHIN_SECONDS);
    let mut why = "the cluster's name service did not answer".to_owned();
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match timeout(left, tokio::net::lookup_host((name, port))).await {
            Ok(Ok(found)) => {
                let addresses: Vec<SocketAddr> = found.collect();
                if !addresses.is_empty() {
                    return Ok(addresses);
                }
            }
            Ok(Err(e)) => why = e.to_string(),
            Err(_) => break,
        }
        sleep(LOOK_AGAIN_AFTER).await;
    }
    Err(format!("the address {name} was not found: {why}"))
}

/// What a request came to that got no answer.
fn no_answer(e: &reqwest::Error) -> Came {
    if e.is_builder() {
        return Came::NotSent(chain(e));
    }
    let mut cause = e.source();
    while let Some(inner) = cause {
        if let Some(io) = inner.downcast_ref::<std::io::Error>()
            && io.kind() == std::io::ErrorKind::TimedOut
        {
            // Nobody answered the connection for as long as the system tries.
            return Came::Nothing;
        }
        cause = inner.source();
    }
    if e.is_connect() {
        Came::Refused
    } else {
        Came::HungUp
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use tenir_packs::render::service_plan::arguments;

    use super::*;

    /// The arguments that the Jobs are written with are the command's own.
    #[test]
    fn the_job_s_arguments_parse() {
        #[derive(clap::Parser)]
        struct Line {
            #[command(subcommand)]
            command: Command,
        }
        #[derive(clap::Subcommand)]
        enum Command {
            ServiceProof(ServiceProof),
        }
        for (rounds, cadence) in [(5, false), (1, true)] {
            let job = arguments("http://checkout.tenir-services-shop.svc", rounds, cadence);
            let line =
                Line::try_parse_from(std::iter::once("tenir".to_owned()).chain(job)).unwrap();
            let Command::ServiceProof(args) = line.command;
            assert_eq!((args.rounds, args.cadence), (rounds, cadence));
            assert_eq!(args.plan, PathBuf::from("/plan/plan.json"));
        }
    }

    #[tokio::test]
    async fn a_name_that_is_not_found_says_so_once_its_time_is_over() {
        let began = Instant::now() - Duration::from_secs(ADDRESS_WITHIN_SECONDS)
            + Duration::from_millis(200);
        // No resolver takes this name, so nothing is asked of the network.
        let why = look_up("not..a-name", 80, began).await.unwrap_err();
        assert!(
            why.starts_with("the address not..a-name was not found: "),
            "{why}"
        );
    }

    #[tokio::test]
    async fn only_a_service_s_address_is_checked() {
        for url in [
            "checkout",
            "https://checkout.tenir-services-shop.svc",
            "http://user:word@checkout.tenir-services-shop.svc",
            "http://checkout.tenir-services-shop.svc/items",
            "http://checkout.tenir-services-shop.svc?a=b",
        ] {
            assert!(Service::at(url, Instant::now()).await.is_err(), "{url}");
        }
    }
}
