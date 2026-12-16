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
//!   --state <file> --switch <file> --routed <file> [--identity <spiffe id>]
//! ```
//!
//! - `--agent`: an agent's file, as the agent's ConfigMap carries it.
//! - `--bundle`: the server's private key and certificate chain, PEM.
//! - `--client-ca`: what the door's client certificate is verified against.
//! - `--state`: written every 100 ms, one JSON object: whether the replica
//!   serves and acts, the server's counts ([`tenir_sessions::door::Stats`]),
//!   and the calls the stand-in Substrate got (`CreateActor` and all). Its
//!   `looked` is when the look it holds began, in milliseconds since the
//!   epoch, before the switch was read: a state whose `looked` is later than
//!   a moment counts everything the server and the stand-in did before it,
//!   and holds what the switch said then.
//! - `--switch`: read every 100 ms; once it holds `stop`, the replica stops,
//!   as on SIGTERM: it no longer serves or acts, for good. Once it holds
//!   `busy`, the stand-in Substrate answers its next `GetActor` calls
//!   `UNAVAILABLE`, as many as the tries the driver's client makes of one
//!   call (`Retry`'s default): a question for a session the server does not hold
//!   is then refused by the server itself, 503 with `Retry-After`. Once it
//!   holds `crash`, every actor of the stand-in Substrate is made
//!   `CRASHED`, as a memory kill leaves one, and the next list tells
//!   the server. While it holds `slow-suspend`, every `SuspendActor` of the
//!   stand-in takes 2.6 s, longer than the server waits for a suspend
//!   (`WAIT_MOST`, 2 s) and shorter than the door's 3 s; while it holds
//!   `slower-suspend`, 4.5 s, longer than the door's 3 s and shorter than
//!   its deadline for a scenario's suspend (`SUSPEND_ANSWER_TIMEOUT`, 30 s).
//!   While it holds
//!   `unread`, the agent is one the driver serves no file of and a
//!   ConfigMap names, as after a restart with a file it cannot read
//!   ([`Missing::NotRead`]); while it holds `gone`, one that no ConfigMap
//!   names ([`Missing::Gone`]). While it holds `slow-reads`, every
//!   `GetActor` of the stand-in takes 3.5 s and every
//!   `GetActorEgressPolicy` 1 s: the find of a session the server does not
//!   hold outlasts the door's 3 s alone. A line `<word> <actor>` acts on
//!   one session, once for each new content of the file: `save` suspends it synchronously through the driver, as a save at
//!   `saveEvery` does, and its next request resumes it
//!   (`save-slow`: the same, its `SuspendActor` taking 2.6 s);
//!   `kill-sandbox` makes it `CRASHED`, as on a real Agent Substrate; `kill-process` leaves it
//!   `RUNNING` with its process gone, as on a real Agent Substrate, and the router's stand-in then
//!   answers a request that carries `x-test-dead-process` as Agent
//!   Substrate's router does; `suspending` and `running` set its state.
//!   `drain <worker>` marks a worker `DRAINING`, as a worker pod's deletion
//!   does. `note <actor>` writes `kept before the move` to `/data/note` in
//!   a session that runs, as its agent would. `file <path>` serves the
//!   agent's file at `path` from then on, as a pass that reads a changed
//!   ConfigMap does: a version marked "move everyone", or the retire mark.
//! - `--routed`: the record of the stand-in router of CI's job, one JSON
//!   line for each request that reached it, written as the request arrives,
//!   with its headers. The stand-in router answers by itself and resumes
//!   nothing; so this harness reads the record every 20 ms and resumes, in
//!   the stand-in Substrate, the suspended actor that each new request of
//!   the team names in `ate-target-actor`, as Agent Substrate's router
//!   resumes an actor for a request and never without one. A session the
//!   server let a request in for is resumed so; one it holds a place for,
//!   or has just suspended, is not.
//!
//! The stand-in Substrate has two workers, `w1` and `w2`; it places a
//! session on the first with room, `w1`, until `w1` drains. The server
//! learns which workers drain from the stand-in, as the command learns it
//! from the worker pods.
//!
//! Beside the server run its sweep of the sessions' life, every second, as
//! in `tenir session-driver`, and a pass every second: a list of the team's
//! actors, so that the server learns what the stand-in holds, and of its
//! templates, and what the agent's file says about its versions
//! (`Driver::versions_pass`): a template no session is on goes, and a
//! retiring agent's sessions end, then its templates. The state names each
//! actor's template (`templates_of`), the note each keeps (`notes`), and
//! the stand-in's templates (`templates`).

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
use tenir_sessions::workers::{Draining, Workers};
use tenir_sessions::{Driver, Leadership, Timing};
use tenir_substrate::control::{ActorExt, Config, Control, Limits, Retry, ate};
use tenir_substrate::fake::Fake;

/// The draining workers, as the stand-in reads them.
struct StandInWorkers(Fake);

impl Workers for StandInWorkers {
    fn draining(&self) -> Pin<Box<dyn Future<Output = Result<Vec<Draining>, String>> + Send + '_>> {
        let draining = ["w1", "w2"]
            .iter()
            .filter_map(|w| self.0.worker(w))
            .filter(|w| {
                w.status.as_ref().map(|s| s.state) == Some(ate::WorkerState::Draining as i32)
            })
            .map(|w| Draining {
                pod: w.worker_pod.clone(),
                marked: None,
            })
            .collect();
        Box::pin(std::future::ready(Ok(draining)))
    }
}

/// The one agent the harness serves, as the switch says: served, not read
/// yet, or gone.
struct Switched {
    file: Mutex<Arc<DriverFile>>,
    said: Mutex<String>,
}

impl Switched {
    fn said(&self) -> String {
        self.said.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The file served now.
    fn file(&self) -> Arc<DriverFile> {
        self.file.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Agents for Switched {
    fn agent(&self, agent: &Name) -> Option<Arc<DriverFile>> {
        match self.said().as_str() {
            "unread" | "gone" => None,
            _ => {
                let file = self.file();
                (*agent == file.agent).then_some(file)
            }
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
    fake.add_worker("w2", ate::WorkerState::Active);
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
    let driver = Driver::new(control, &team, leadership.clone());
    let driver = Arc::new(driver);
    let agent = file.agent.clone();
    let agents = Arc::new(Switched {
        file: Mutex::new(Arc::new(file)),
        said: Mutex::new(String::new()),
    });
    let door = Door::new(driver.clone(), agents.clone())
        .with_workers(Arc::new(StandInWorkers(fake.clone())));
    {
        let door = door.clone();
        tokio::spawn(async move { door.run_life(SWEEP_EVERY, std::future::pending()).await });
    }
    {
        // What Agent Substrate's router does for each request that reaches
        // it: resume its actor. The stand-in router resumes nothing.
        let routed = PathBuf::from(get("routed")?);
        let mut read = std::fs::metadata(&routed).map_or(0, |m| m.len());
        let fake = fake.clone();
        let team = team.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(20)).await;
                for actor in routed_since(&routed, &mut read, team.as_str()) {
                    if fake
                        .actor(team.as_str(), &actor)
                        .is_some_and(|a| a.state() == ate::ActorState::Suspended)
                    {
                        let answer = fake.request(team.as_str(), &actor);
                        eprintln!(
                            "door-driver: the router resumed {actor} for a request: {}",
                            answer.status
                        );
                    }
                }
            }
        });
    }
    {
        // A pass, every second: the list, and the agent's versions.
        let driver = driver.clone();
        let agents = agents.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let stamp = driver.count_stamp();
                let Ok(actors) = driver.actors().await else {
                    continue;
                };
                driver.recount(stamp, &actors);
                let (Some(file), Ok(templates)) = (agents.agent(&agent), driver.templates().await)
                else {
                    continue;
                };
                if let Err(e) = driver.versions_pass(&file, &actors, &templates).await {
                    eprintln!("door-driver: the pass's versions: {e}");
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
            .unwrap_or_else(|| tenir_sessions::door::tls::DOOR_IDENTITY.to_owned()),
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
    let mut suspend_takes = 0_u64;
    let mut slow_reads = false;
    let mut acted = String::new();
    loop {
        // When this look begins: the switch is read and the counts are taken
        // after it.
        let looked = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        let said = std::fs::read_to_string(&switch).unwrap_or_default();
        if said.trim() != acted {
            acted = said.trim().to_owned();
            if let Some((word, name)) = acted.split_once(' ') {
                let name = name.trim().trim_start_matches(&format!("{team}/"));
                eprintln!("door-driver: {word} {name}, as the switch says");
                let running = || {
                    fake.actor(team.as_str(), name)
                        .is_some_and(|a| a.state() == ate::ActorState::Running)
                };
                match word {
                    "save" => {
                        let driver = driver.clone();
                        let file = agents.file();
                        let name = name.to_owned();
                        tokio::spawn(async move {
                            let done = driver
                                .suspend(&file, &name, tenir_sessions::driver::SuspendFor::Save)
                                .await;
                            eprintln!("door-driver: saved {name}: {done:?}");
                        });
                    }
                    "save-slow" => {
                        let driver = driver.clone();
                        let file = agents.file();
                        let fake = fake.clone();
                        let name = name.to_owned();
                        fake.delay("SuspendActor", Duration::from_millis(2600));
                        tokio::spawn(async move {
                            let done = driver
                                .suspend(&file, &name, tenir_sessions::driver::SuspendFor::Save)
                                .await;
                            fake.delay("SuspendActor", Duration::ZERO);
                            eprintln!("door-driver: saved {name} slowly: {done:?}");
                        });
                    }
                    "kill-sandbox" if running() => fake.kill_sandbox(team.as_str(), name),
                    "kill-process" if running() => fake.kill_process(team.as_str(), name),
                    "suspending" => {
                        fake.set_state(team.as_str(), name, ate::ActorState::Suspending);
                    }
                    "running" => fake.set_state(team.as_str(), name, ate::ActorState::Running),
                    "drain" => fake.drain_worker(name),
                    "note" if running() => {
                        fake.write_file(team.as_str(), name, "/data/note", b"kept before the move");
                    }
                    "file" => match std::fs::read_to_string(name)
                        .map_err(|e| e.to_string())
                        .and_then(|t| AgentFile::read_for_driver(&t).map_err(|e| format!("{e:?}")))
                    {
                        Ok(next) => {
                            *agents.file.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(next);
                        }
                        Err(e) => eprintln!("door-driver: the file {name}: {e}"),
                    },
                    _ => eprintln!("door-driver: cannot {word} {name} now"),
                }
            }
        }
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
        let takes = match said.trim() {
            "slow-suspend" => 2600,
            "slower-suspend" => 4500,
            _ => 0,
        };
        if suspend_takes != takes {
            suspend_takes = takes;
            eprintln!("door-driver: SuspendActor takes {takes} ms, as the switch says");
            fake.delay("SuspendActor", Duration::from_millis(takes));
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
            "looked": looked,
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
            "revert_actor": fake.count("RevertActor"),
            "get_actor": fake.count("GetActor"),
            "placed": fake.actors(team.as_str()).iter().map(|a| {
                let worker = a.status.as_ref()
                    .and_then(|s| s.worker_assignment.as_ref())
                    .map(|w| w.worker_pod.clone())
                    .unwrap_or_default();
                (a.name().to_owned(), (state_word(a.state()), worker))
            }).collect::<BTreeMap<_, _>>(),
            "actors": fake.actors(team.as_str()).iter().map(|a| a.name().to_owned()).collect::<Vec<_>>(),
            "templates_of": fake.actors(team.as_str()).iter().map(|a| {
                (a.name().to_owned(), a.template().to_owned())
            }).collect::<BTreeMap<_, _>>(),
            "notes": fake.actors(team.as_str()).iter().filter_map(|a| {
                let note = fake.files(team.as_str(), a.name()).get("/data/note")?.clone();
                Some((a.name().to_owned(), String::from_utf8_lossy(&note).into_owned()))
            }).collect::<BTreeMap<_, _>>(),
            "templates": fake.templates(team.as_str()),
            "update_actor": fake.count("UpdateActor"),
            "delete_template": fake.count("DeleteActorTemplate"),
            "calls": calls,
        });
        let next = state.with_extension("next");
        if std::fs::write(&next, format!("{line}\n")).is_ok() {
            let _ = std::fs::rename(&next, &state);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The actors of `team` that the requests the router got since `read`, a
/// length of its record `routed`, name in `ate-target-actor`; `read` moves
/// past the whole lines read.
fn routed_since(routed: &std::path::Path, read: &mut u64, team: &str) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(routed) else {
        return Vec::new();
    };
    let mut text = String::new();
    if file.seek(SeekFrom::Start(*read)).is_err() || file.read_to_string(&mut text).is_err() {
        return Vec::new();
    }
    // A line still being written waits for the next read.
    let whole = text.rfind('\n').map_or(0, |at| at + 1);
    *read += u64::try_from(whole).unwrap_or(0);
    text[..whole]
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|line| {
            let target = line["headers"]["ate-target-actor"][0].as_str()?;
            let (of, actor) = target.split_once('/')?;
            (of == team).then(|| actor.to_owned())
        })
        .collect()
}

/// An actor's state, in a word.
fn state_word(state: ate::ActorState) -> &'static str {
    match state {
        ate::ActorState::Running => "running",
        ate::ActorState::Suspended => "suspended",
        ate::ActorState::Suspending => "suspending",
        ate::ActorState::Crashed => "crashed",
        ate::ActorState::Resuming => "resuming",
        ate::ActorState::Reverting => "reverting",
        ate::ActorState::Deleting => "deleting",
        _ => "unknown",
    }
}
