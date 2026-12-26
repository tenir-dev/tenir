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
//! Meanwhile it measures for how long it did not run itself ([`Pulse`]), so
//! that a busy node of its own is never read as a slow service.
//!
//! It looks for the service's address once, before its first request: the
//! address stays the same while the service is placed, and a name that is not
//! found says nothing of how the service answers.
//!
//! Its last line, which is also its termination message, says what it saw. It
//! exits with 0 when every scenario passed as often as the plan asks, with 1
//! when one did not, and with 2 when it could not try. That holds when it is
//! told to stop, too: what is certain by then is said, and the rest told
//! nothing.

use std::error::Error as _;
use std::io::{ErrorKind, Write as _};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::Url;
use reqwest::header::CONTENT_TYPE;
use tenir_keeper::request_proof::{BODY_BYTES_MAX, Verdict, share_lost};
use tenir_keeper::service_proof::{
    Came, Ended, ScenarioSeen, Seen, Waited, judge, line_within, verdict,
};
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

/// How often the check looks whether it still runs, and how much later than
/// that it may come without having been held up.
const BEAT: Duration = Duration::from_millis(10);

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
    let mut seen = Seen {
        rounds: args.rounds,
        ..Seen::default()
    };
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => {
            runtime.block_on(until_stopped(args, &mut seen));
            // Dropping the runtime would wait for a lookup that still hangs.
            runtime.shutdown_background();
        }
        Err(e) => seen.error = Some(format!("the check could not start: {e}")),
    }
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

/// Runs the check into `seen`, until it is done or told to stop. What it saw
/// before it was stopped stays, and the rounds that are missing told nothing.
async fn until_stopped(args: &ServiceProof, seen: &mut Seen) {
    let stop = super::stopped();
    let stopped = tokio::select! {
        ended = proof(args, seen) => {
            if let Err(why) = ended {
                seen.error = Some(why);
            }
            false
        }
        () = stop => true,
    };
    if !stopped {
        return;
    }
    if seen.scenarios.is_empty() {
        seen.error = Some("it was stopped before its first request".to_owned());
    }
    for scenario in &mut seen.scenarios {
        while !share_lost(scenario, seen.rounds, seen.must_pass)
            && (scenario.rounds.len() as u32) < seen.rounds
        {
            scenario.add(
                None,
                Ended::TellsNothing("the check was stopped before its answer".to_owned()),
            );
        }
    }
}

/// Runs the rounds into `seen`, or says why it could not try.
async fn proof(args: &ServiceProof, seen: &mut Seen) -> Result<(), String> {
    let started = Instant::now();
    let plan = read_plan(&args.plan)?;
    let service = Service::at(&args.url, started).await?;
    let end = started + Duration::from_secs(plan.longest_seconds(args.rounds, args.cadence));
    let scenarios: Vec<&PlanScenario> = plan.round(args.cadence).collect();
    seen.must_pass = plan.must_pass_of(args.rounds);
    seen.scenarios = scenarios
        .iter()
        .map(|scenario| ScenarioSeen {
            name: scenario.name.to_string(),
            ..ScenarioSeen::default()
        })
        .collect();
    let pulse = Pulse::start();
    for _ in 0..args.rounds {
        for (scenario, one) in scenarios.iter().zip(&mut seen.scenarios) {
            // A scenario that can no longer pass is not sent again: it would
            // only cost the service another request.
            if share_lost(one, args.rounds, seen.must_pass) {
                continue;
            }
            // Every request fits, unless something held the check up. It ends
            // by itself then, and does not wait for the Job's deadline.
            if Instant::now() + Duration::from_millis(plan.request_ms()) > end {
                one.add(
                    None,
                    Ended::TellsNothing("the check's time was over before its turn".to_owned()),
                );
                continue;
            }
            let (sent, held) = (Instant::now(), pulse.held());
            let came = service.ask(scenario, plan.answer_within_ms).await;
            let waited = Waited {
                ms: millis(sent.elapsed()),
                held_ms: millis(pulse.held().saturating_sub(held)),
            };
            let ended = judge(scenario, plan.answer_within_ms, &came, waited);
            one.add(Some(&came), ended);
        }
    }
    Ok(())
}

/// `time` in milliseconds, up to the next one: 300.4 ms is over 300 ms.
fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_micros().div_ceil(1_000)).unwrap_or(u64::MAX)
}

/// For how long the check did not run, since its node was busy or its CPU
/// limit was reached: a task that wants to run every [`BEAT`] counts what it
/// comes too late by.
struct Pulse(Arc<Mutex<Beats>>);

struct Beats {
    last: Instant,
    held: Duration,
}

impl Beats {
    /// What is missing since the last beat. A beat that is late by less than
    /// another one is how timers are, and no stall.
    fn missing(&self, now: Instant) -> Duration {
        let late = now.duration_since(self.last).saturating_sub(BEAT);
        if late < BEAT { Duration::ZERO } else { late }
    }
}

impl Pulse {
    fn start() -> Self {
        let beats = Arc::new(Mutex::new(Beats {
            last: Instant::now(),
            held: Duration::ZERO,
        }));
        let beating = Arc::downgrade(&beats);
        tokio::spawn(async move {
            loop {
                sleep(BEAT).await;
                let Some(beats) = beating.upgrade() else {
                    return;
                };
                let Ok(mut beats) = beats.lock() else {
                    return;
                };
                let now = Instant::now();
                let missing = beats.missing(now);
                beats.held += missing;
                beats.last = now;
            }
        });
        Self(beats)
    }

    /// All of it since the start, with the beat that is due by now: an answer
    /// may be seen before the beat that comes after a stall.
    fn held(&self) -> Duration {
        self.0.lock().map_or(Duration::ZERO, |beats| {
            beats.held + beats.missing(Instant::now())
        })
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
                Ok(Err(e)) => {
                    return match unreadable(&e) {
                        Some(why) => Came::NotHttp(why),
                        None => Came::BrokenOff { status },
                    };
                }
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
            took_ms: millis(took),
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
    if let Some(why) = unreadable(e) {
        return Came::NotHttp(why);
    }
    // Nobody answered the connection for as long as the system tries.
    if causes(e).any(|cause| io_kind(cause) == Some(ErrorKind::TimedOut)) {
        return Came::Nothing;
    }
    if e.is_connect() {
        Came::Refused
    } else {
        Came::HungUp
    }
}

/// What is wrong with an answer that HTTP does not know, in fixed words that
/// hold nothing of it, or `None` when something else went wrong.
fn unreadable(e: &reqwest::Error) -> Option<String> {
    causes(e).find_map(|cause| {
        let http = cause.downcast_ref::<hyper::Error>();
        let of_the_head = http.is_some_and(hyper::Error::is_parse);
        // The lengths between the parts of a body.
        let of_the_body = matches!(
            io_kind(cause),
            Some(ErrorKind::InvalidData | ErrorKind::InvalidInput)
        );
        if of_the_head {
            Some(cause.to_string())
        } else {
            of_the_body.then(|| "the parts of its body have no valid lengths".to_owned())
        }
    })
}

fn causes(e: &reqwest::Error) -> impl Iterator<Item = &(dyn std::error::Error + 'static)> {
    std::iter::successors(e.source(), |cause| (*cause).source())
}

fn io_kind(cause: &(dyn std::error::Error + 'static)) -> Option<ErrorKind> {
    cause
        .downcast_ref::<std::io::Error>()
        .map(std::io::Error::kind)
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
