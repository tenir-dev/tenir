// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The harness of CI's job `door`: the driver's real server on the door's
//! port ([`tenir_sessions::door`]), for one team, beside the real Envoy, with
//! the stand-in of Agent Substrate (`tenir-substrate`'s `fake`) and a lease
//! kept in memory that this replica holds. It is not Tenir's command: the
//! command, `tenir session-driver`, needs a cluster.
//!
//! ```text
//! door-driver --listen 127.0.0.3:9001 --team growth --agent <agent file> \
//!   --bundle <credential bundle> --client-ca <trust bundle> \
//!   --state <file> --switch <file> [--identity <spiffe id>]
//! ```
//!
//! - `--agent`: an agent's file, as the agent's ConfigMap carries it.
//! - `--bundle`: the server's private key and certificate chain, PEM.
//! - `--client-ca`: what the door's client certificate is verified against.
//! - `--state`: written every 100 ms, one JSON object: whether the replica
//!   serves and acts, the server's counts ([`tenir_sessions::door::Stats`]),
//!   and the calls the stand-in Substrate got (`CreateActor` and all).
//! - `--switch`: read every 100 ms; once it holds `stop`, the replica stops,
//!   as on SIGTERM: it no longer serves or acts, for good. Once it holds
//!   `busy`, the stand-in Substrate answers its next `GetActor` calls
//!   `UNAVAILABLE`, as many as the tries the driver's client makes of one
//!   call (`Retry`'s default): a question for a session the server does not hold
//!   is then refused by the server itself, 503 with `Retry-After`. Once it
//!   holds `crash`, every actor of the stand-in Substrate is made
//!   `CRASHED`, as a memory kill leaves one (C4), and the next list tells
//!   the server. While it holds `slow-suspend`, every `SuspendActor` of the
//!   stand-in takes 2.6 s, longer than the server waits for a suspend
//!   (`WAIT_MOST`, 2 s) and shorter than the door's 3 s. While it holds
//!   `unread`, the agent is one the driver serves no file of and a
//!   ConfigMap names, as after a restart with a file it cannot read
//!   ([`Missing::NotRead`]); while it holds `gone`, one that no ConfigMap
//!   names ([`Missing::Gone`]). While it holds `slow-reads`, every
//!   `GetActor` of the stand-in takes 3.5 s and every
//!   `GetActorEgressPolicy` 1 s: the find of a session the server does not
//!   hold outlasts the door's 3 s alone.
//!
//! Beside the server run its sweep of the sessions' life, every second, as
//! in `tenir session-driver`, and a list of the team's actors every second,
//! as a pass makes one, so that the server learns what the stand-in holds.
//! Since the router of CI's job is a stand-in that resumes nothing, the
//! list's loop first resumes, in the stand-in Substrate, each session the
//! server let a request in for (`Door::running`), as Agent Substrate's
//! router would.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tenir_record::Name;
use tenir_record::agent::{AgentFile, DriverFile};
use tenir_sessions::door::tls::{Tls, TlsFiles};
use tenir_sessions::door::{Agents, Door, Missing, SWEEP_EVERY};
use tenir_sessions::leader::memory::Memory;
use tenir_sessions::{Driver, Leadership, Timing};
use tenir_substrate::control::{ActorExt, Config, Control, Limits, Retry, ate};
use tenir_substrate::fake::Fake;

/// The one agent the harness serves, as the switch says: served, not read
/// yet, or gone.
struct Switched {
    file: Arc<DriverFile>,
    said: Mutex<String>,
}

impl Switched {
    fn said(&self) -> String {
        self.said.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Agents for Switched {
    fn agent(&self, agent: &Name) -> Option<Arc<DriverFile>> {
        match self.said().as_str() {
            "unread" | "gone" => None,
            _ => (*agent == self.file.agent).then(|| self.file.clone()),
        }
    }

    fn missing<'a>(
        &'a self,
        _agent: &'a Name,
        _asked: tokio::time::Instant,
    ) -> Pin<Box<dyn Future<Output = Missing> + Send + 'a>> {
        let missing = if self.said() == "unread" {
            Missing::NotRead("a ConfigMap names this agent, as the switch says".to_owned())
        } else {
            Missing::Gone
        };
        Box::pin(std::future::ready(missing))
    }
}

fn args() -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    let mut each = std::env::args().skip(1);
    while let Some(flag) = each.next() {
        let name = flag
            .strip_prefix("--")
            .ok_or_else(|| format!("{flag}: flags only"))?;
        let value = each.next().ok_or_else(|| format!("{flag} needs a value"))?;
        out.insert(name.to_owned(), value);
    }
    Ok(out)
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("door-driver: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), String> {
    let args = args()?;
    let get = |name: &str| {
        args.get(name)
            .cloned()
            .ok_or_else(|| format!("--{name} is required"))
    };
    let team = Name::new(&get("team")?).map_err(|e| e.to_string())?;
    let text = std::fs::read_to_string(get("agent")?).map_err(|e| e.to_string())?;
    let file = AgentFile::read_for_driver(&text).map_err(|e| format!("{e:?}"))?;
    let (state, switch) = (PathBuf::from(get("state")?), PathBuf::from(get("switch")?));

    let fake = Fake::new();
    // The stand-in's clock reads now, so that its actors' times are not days
    // old to the server's expiry.
    fake.set_time(std::time::SystemTime::now());
    fake.add_worker("w1", ate::WorkerState::Active);
    let serving = fake.serve().await;
    let control = Control::connect(&Config {
        uri: serving.uri.clone(),
        tls: None,
        token_file: None,
        limits: Limits {
            connect: Duration::from_secs(5),
            call: Duration::from_secs(5),
            resume: Duration::from_secs(5),
            suspend: Duration::from_secs(5),
        },
        retry: Retry::default(),
    })
    .await
    .map_err(|e| e.to_string())?;
    let timing = Timing::default();
    let leadership = Arc::new(Leadership::new(
        Memory::new().holder("door-driver", timing.duration),
        timing,
    ));
    {
        let leadership = leadership.clone();
        tokio::spawn(async move {
            leadership
                .run(std::future::pending(), |e| {
                    eprintln!("door-driver: the lease: {e}")
                })
                .await;
        });
    }
    let driver = Arc::new(Driver::new(control, &team, leadership.clone()));
    let agents = Arc::new(Switched {
        file: Arc::new(file),
        said: Mutex::new(String::new()),
    });
    let door = Door::new(driver.clone(), agents.clone());
    {
        let door = door.clone();
        tokio::spawn(async move { door.run_life(SWEEP_EVERY, std::future::pending()).await });
    }
    {
        // A pass's list, every second. Before it, what the router does: the
        // router here is a stand-in that resumes nothing, so each session the
        // server let a request in for is resumed in the stand-in Substrate,
        // as Agent Substrate's router resumes it.
        let driver = driver.clone();
        let door = door.clone();
        let fake = fake.clone();
        let team = team.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                for actor in door.running() {
                    if fake
                        .actor(team.as_str(), &actor)
                        .is_some_and(|a| a.state() == ate::ActorState::Suspended)
                    {
                        fake.request(team.as_str(), &actor);
                    }
                }
                let stamp = driver.count_stamp();
                if let Ok(actors) = driver.actors().await {
                    driver.recount(stamp, &actors);
                }
            }
        });
    }
    let tls = Arc::new(Tls::new(TlsFiles {
        bundle: PathBuf::from(get("bundle")?),
        client_ca: PathBuf::from(get("client-ca")?),
        client_identity: args
            .get("identity")
            .cloned()
            .unwrap_or_else(|| "spiffe://cluster.local/ns/tenir-door/sa/door".to_owned()),
    }));
    tls.reload().map_err(|e| e.to_string())?;
    let listen = get("listen")?;
    let listener = tokio::net::TcpListener::bind(&listen)
        .await
        .map_err(|e| format!("{listen}: {e}"))?;
    eprintln!("door-driver: team {team} on {listen}");
    tokio::spawn(door.clone().serve(listener, tls, std::future::pending()));
    let mut stopped = false;
    let mut busy = false;
    let mut crashed = false;
    let mut slow = false;
    let mut slow_reads = false;
    loop {
        let said = std::fs::read_to_string(&switch).unwrap_or_default();
        *agents.said.lock().unwrap_or_else(|e| e.into_inner()) = said.trim().to_owned();
        if slow_reads != (said.trim() == "slow-reads") {
            slow_reads = !slow_reads;
            let (get, policy) = if slow_reads {
                (Duration::from_millis(3500), Duration::from_secs(1))
            } else {
                (Duration::ZERO, Duration::ZERO)
            };
            eprintln!(
                "door-driver: GetActor takes {} ms and GetActorEgressPolicy {} ms, as the switch says",
                get.as_millis(),
                policy.as_millis()
            );
            fake.delay("GetActor", get);
            fake.delay("GetActorEgressPolicy", policy);
        }
        if slow != (said.trim() == "slow-suspend") {
            slow = !slow;
            let by = if slow {
                Duration::from_millis(2600)
            } else {
                Duration::ZERO
            };
            eprintln!(
                "door-driver: SuspendActor takes {} ms, as the switch says",
                by.as_millis()
            );
            fake.delay("SuspendActor", by);
        }
        if !stopped && said.trim() == "stop" {
            eprintln!("door-driver: stopping, as the switch says");
            leadership.stop();
            stopped = true;
        }
        if !busy && said.trim() == "busy" {
            let calls = Retry::default().attempts;
            eprintln!(
                "door-driver: Substrate is busy for {calls} GetActor calls, as the switch says"
            );
            fake.fail(
                "GetActor",
                tonic::Code::Unavailable,
                "busy, as the switch says",
                calls,
            );
            busy = true;
        }
        if !crashed && said.trim() == "crash" {
            let actors = fake.actors(team.as_str());
            eprintln!(
                "door-driver: {} actor(s) crashed, as the switch says",
                actors.len()
            );
            for actor in &actors {
                fake.set_state(team.as_str(), actor.name(), ate::ActorState::Crashed);
            }
            crashed = true;
        }
        let stats = door.stats();
        let calls = fake.calls();
        let line = serde_json::json!({
            "serving": leadership.serving(),
            "acting": leadership.acting(),
            "checks": stats.checks,
            "allowed": stats.allowed,
            "from_memory": stats.from_memory,
            "opened": stats.opened,
            "log_lines": stats.log_lines,
            "unmatched": stats.unmatched,
            "given_up": stats.given_up,
            "in_flight": stats.in_flight,
            "peak_in_flight": stats.peak_in_flight,
            "streams_ended": stats.streams_ended,
            "health_serving": stats.health_serving,
            "health_not_serving": stats.health_not_serving,
            "create_actor": fake.count("CreateActor"),
            "delete_actor": fake.count("DeleteActor"),
            "suspend_actor": fake.count("SuspendActor"),
            "actors": fake.actors(team.as_str()).iter().map(|a| a.name().to_owned()).collect::<Vec<_>>(),
            "calls": calls,
        });
        let next = state.with_extension("next");
        if std::fs::write(&next, format!("{line}\n")).is_ok() {
            let _ = std::fs::rename(&next, &state);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
