// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An in-process stand-in for Substrate's control API: a tonic server over the
//! generated `Control` service, with its objects in memory. It is for the
//! tests of this crate's client and of the crates that use it, behind the
//! feature `fake`.
//!
//! **A test against this stand-in proves the driver's own logic only. Where
//! the stand-in and the cluster checks disagree, the stand-in is wrong.** It
//! follows what Agent Substrate v1.0.1 was seen to do on 2026-12-06
//! (`docs/aegis/work/2026-12-05-agent-services/20-cluster-checks.md`, C1 to
//! C12, in the private repo). Where the checks are silent it follows what
//! `ateapi.proto` says, and where neither says, the case is refused loudly
//! (`UNIMPLEMENTED`) or left out. Each row below names the check, and what was
//! **not** seen on a cluster is marked ASSUMED (a choice made here) or PROTO
//! (what the proto's comments say, not seen).
//!
//! | Behaviour | Follows | Not seen on a cluster |
//! | --- | --- | --- |
//! | A template needs a digest-pinned image, limits, and mounts that name declared volumes | C1, spec section 2 | |
//! | A new actor is `SUSPENDED`, has no worker, no snapshot | C11 | |
//! | A synchronous suspend of an actor with no durable directory (at `VOLUMES` fidelity) fails `INTERNAL` and leaves it `CRASHED` | C1 | ASSUMED: the crash message, and that an asynchronous suspend does the same |
//! | An actor is pointed at another template only while `SUSPENDED`, with the same volumes and mounts | C8 | |
//! | Updates carry the uid and version they read; a stale one is `ABORTED` | proto | PROTO |
//! | A suspend returns the actor with its snapshot; a synchronous one returns when the snapshot is durable (`COMPLETED`), an asynchronous one with the snapshot `PENDING`, node-local, and durable only when the test calls [`Fake::finish_upload`] | C5 (a synchronous suspend is the safe save; the upload took 304 s), proto | ASSUMED: a failed upload ([`Fake::fail_upload`]) drops the pending snapshot, since the proto has no failed state; a newer suspend supersedes an older pending snapshot |
//! | Suspending a `SUSPENDED` actor returns it as it is | proto | PROTO |
//! | An actor's status lists its snapshots (generation, fidelity, `locality`, durable state, URI) and `last_assigned_generation`; the generation never goes down | C4 traces, proto | PROTO: the proto has **no time on a snapshot**; the nearest is the actor's `metadata.update_time`, which any change moves. [`Fake::last_save`] gives the capture time of the last durable snapshot, for a test to compare with |
//! | A resume goes to an `ACTIVE` worker with room and restores the files of the latest snapshot, a node-local one included; `ResumeActor` of a running actor is `resumed: false` | C6 (resumes on another worker with every file), proto | PROTO: a resume uses the node-local snapshot while it exists |
//! | A worker's limits are its capacity; the allocation is the sum of its actors' limits, to the millicore; an actor that does not fit stays unplaced | C10 | ASSUMED: the first `ACTIVE` worker with room is chosen; the `ResumeActor` call with no room answers `UNAVAILABLE` (the router's 503 text was seen, the call's code was not) |
//! | The router ([`Fake::request`]): a suspended actor is resumed and answered; no room: `503 … no worker has room for the actor` | C10 | The 5 s hold, the 9 s `still resuming` and a parked request that is served when room appears are not modelled |
//! | A process that exits leaves the actor `RUNNING`, and a request gets `503 … reset reason: connection termination` ([`Fake::kill_process`]) | C4 | |
//! | A memory kill ([`Fake::crash_out_of_memory`]) and a killed sandbox ([`Fake::kill_sandbox`]) make the actor `CRASHED` at once, with the crash message and time; a request gets `503 … AssignWorker prerequisite not met … (got: ACTOR_STATE_CRASHED, …)` | C4 | |
//! | A revert of a `RUNNING` (dead process or not) or `CRASHED` actor ends `SUSPENDED` at the last durable snapshot: kept files as of the last durable save, later writes lost, the crash cleared | C4 (all three cases), C7 (live running actor) | |
//! | A revert of a `SUSPENDED` actor succeeds only while it holds a node-local snapshot (any suspend leaves one; a revert clears it) and goes back to the last durable one; with none it is `FAILED_PRECONDITION`, "nothing to revert" | proto | PROTO for the rule; ASSUMED: the code, and that a suspend leaves the snapshot node-local until a revert |
//! | A worker has a state (`ACTIVE`, `DRAINING`, `UNAVAILABLE`); [`Fake::drain_worker`] shows `DRAINING` at once, before any `SIGTERM`; placement skips it | C6, C6b | |
//! | After [`Fake::sigterm_worker`] a process that does not ignore `SIGTERM` is dead and the actor stays `RUNNING`; its synchronous suspend fails `UNAVAILABLE` (atelet's text) and the actor ends `CRASHED`; one that ignores it ([`Fake::ignore_sigterm`]), or one suspended before the signal (the `preStop` hook), is suspended and resumes elsewhere with every file | C6, C6b | ASSUMED: the crash message after the failed suspend, and that an asynchronous suspend fails the same |
//! | A worker removed without warning ([`Fake::remove_worker`]) crashes its actors at once: `worker pod went away while hosting the actor`; a revert and a request resume them on another worker with the last durable files | C6 (killed) | |
//! | Times (create, update, crash) come from a clock the test sets ([`Fake::set_time`], [`Fake::advance`]) | S19 | |
//! | An egress policy belongs to an actor, is named `default`, and goes with the actor | proto | PROTO |
//!
//! **Not modelled** (the stand-in does not pretend): a request in flight when a
//! suspend arrives, and a request during a suspend (C5); the resume's duration
//! and the router's waits (C1, C10); a suspend of an actor whose process has
//! exited (C4 did not try it: the call answers `UNIMPLEMENTED`); the states
//! `RESUMING`, `SUSPENDING`, `REVERTING`; worker epochs; a worker's
//! `ListWorkerActorAssignments` (read an actor's `worker_assignment` instead);
//! `CreateWorker`, `UpdateWorker`, `DeleteWorker`, `DrainWorker` and the
//! `MarkWorker…` calls (the test sets them with the methods above); what a
//! lost node does to a node-local snapshot; fidelities other than that the
//! kept files are what a snapshot holds.
//!
//! Tests set what goes wrong: [`Fake::fail`] makes the next calls of a method
//! answer with a status, [`Fake::delay`] makes a method slow, and the methods
//! above break actors and workers. What was called, and with which token, is
//! read back with [`Fake::calls`] and [`Fake::tokens`].

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use tonic::transport::server::TcpIncoming;
use tonic::transport::{Identity, Server, ServerTlsConfig};
use tonic::{Code, Request, Response, Status};

use crate::control::{ActorExt, ate};
use ate::control_server::{Control as Service, ControlServer};

type Key = (String, String);

/// What C4 saw in `status.crash.message`.
const OUT_OF_MEMORY: &str = "killed for exceeding its memory limit";
const SANDBOX_KILLED: &str = "gVisor sandbox exited";
/// What C6 saw when a pod was force-deleted.
const WORKER_GONE: &str = "worker pod went away while hosting the actor";
/// What a request gets while the process of a running actor is gone (C4).
const CONNECTION_TERMINATION: &str = "upstream connect error or disconnect/reset before headers. reset reason: connection termination";

/// The state's record of a running actor, for the tests that break it.
fn running<'a>(s: &'a mut State, k: &Key) -> &'a mut Rt {
    let is_running = s
        .actors
        .get(k)
        .is_some_and(|a| state_of(a) == ate::ActorState::Running);
    assert!(is_running, "actor {}/{} is not running", k.0, k.1);
    s.rt.get_mut(k).expect("a running actor has a record")
}

struct Fault {
    method: String,
    code: Code,
    message: String,
    left: u32,
}

/// The files of an actor's kept directories: path to content.
pub type Files = BTreeMap<String, Vec<u8>>;

/// 2026-12-06T00:00:00Z, the day of the cluster checks: where the clock
/// starts.
const START: u64 = 1_796_515_200;

/// A snapshot, as the stand-in keeps one: what a resume restores.
#[derive(Clone)]
struct Snap {
    generation: i32,
    uuid: String,
    files: Files,
    /// When it was captured.
    time: SystemTime,
    /// In durable storage (`COMPLETED`), or only on the node (`PENDING`).
    durable: bool,
    /// The node that holds its files, empty once a revert cleared it.
    locality: String,
    fidelity: i32,
    template_uid: String,
}

/// Why a running actor's process is gone while the actor is `RUNNING`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Dead {
    /// It exited by itself (C4).
    Exited,
    /// `SIGTERM` reached it with the worker's end (C6).
    Sigterm,
}

/// What the stand-in knows of an actor beyond its API object.
#[derive(Default)]
struct Rt {
    worker: Option<String>,
    dead: Option<Dead>,
    ignores_sigterm: bool,
    /// The kept files while the actor runs.
    files: Files,
    /// Oldest first: the last durable snapshot, then at most one pending.
    snaps: Vec<Snap>,
    generation: i32,
    /// The limits it holds on its worker: millicores and bytes.
    limits: (i64, i64),
}

/// What a request through the router was answered, as C4 and C10 saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub status: u16,
    pub message: String,
    /// The worker the actor runs on after the request, if it does.
    pub worker: Option<String>,
}

#[derive(Default)]
struct State {
    templates: BTreeMap<Key, ate::ActorTemplate>,
    actors: BTreeMap<Key, ate::Actor>,
    rt: BTreeMap<Key, Rt>,
    now: Option<SystemTime>,
    egress: BTreeMap<Key, ate::EgressPolicy>,
    workers: Vec<ate::Worker>,
    policies: BTreeMap<String, ate::AccessPolicy>,
    global_policy: Option<ate::AccessPolicy>,
    uids: u64,
    calls: Vec<(String, Option<String>)>,
    suspends: Vec<i32>,
    faults: Vec<Fault>,
    delays: BTreeMap<String, Duration>,
    page_size: usize,
    require_token: Option<String>,
}

/// The fake's objects and the record of what was asked of it. Clones share
/// them.
#[derive(Clone, Default)]
pub struct Fake {
    state: Arc<Mutex<State>>,
}

/// A fake that is listening. It stops when this is dropped.
pub struct Serving {
    pub fake: Fake,
    /// `http://127.0.0.1:<port>`, for [`crate::control::Config::uri`].
    pub uri: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn key(atespace: &str, name: &str) -> Key {
    (atespace.to_owned(), name.to_owned())
}

fn stamp(t: SystemTime) -> Option<prost_types::Timestamp> {
    Some(prost_types::Timestamp::from(t))
}

fn metadata(atespace: &str, name: &str) -> Option<ate::ResourceMetadata> {
    Some(ate::ResourceMetadata {
        atespace: atespace.to_owned(),
        name: name.to_owned(),
        ..ate::ResourceMetadata::default()
    })
}

fn reference(r: &Option<ate::ObjectRef>) -> Result<Key, Status> {
    let r = r
        .as_ref()
        .ok_or_else(|| Status::invalid_argument("an object reference is required"))?;
    Ok(key(&r.atespace, &r.name))
}

/// The atespace and name of a resource's metadata.
fn named(m: &Option<ate::ResourceMetadata>) -> Result<Key, Status> {
    let m = m
        .as_ref()
        .ok_or_else(|| Status::invalid_argument("metadata is required"))?;
    if m.atespace.is_empty() || m.name.is_empty() {
        return Err(Status::invalid_argument(
            "metadata.atespace and metadata.name are required",
        ));
    }
    Ok(key(&m.atespace, &m.name))
}

fn state_of(actor: &ate::Actor) -> ate::ActorState {
    actor
        .status
        .as_ref()
        .and_then(|s| ate::ActorState::try_from(s.state).ok())
        .unwrap_or(ate::ActorState::Unspecified)
}

fn set_state(actor: &mut ate::Actor, state: ate::ActorState) {
    let status = actor.status.get_or_insert_with(ate::ActorStatus::default);
    status.state = state as i32;
    if state != ate::ActorState::Crashed {
        status.crash = None;
    }
}

fn bump(m: &mut Option<ate::ResourceMetadata>, now: SystemTime) {
    if let Some(m) = m {
        m.version += 1;
        m.update_time = stamp(now);
    }
}

/// A new object's identity and times.
fn born(m: &mut Option<ate::ResourceMetadata>, uid: String, now: SystemTime) {
    let m = m.get_or_insert_with(Default::default);
    m.uid = uid;
    m.version = 1;
    m.create_time = stamp(now);
    m.update_time = stamp(now);
}

fn now(s: &State) -> SystemTime {
    s.now
        .unwrap_or(SystemTime::UNIX_EPOCH + Duration::from_secs(START))
}

fn worker_name(w: &ate::Worker) -> &str {
    w.metadata.as_ref().map_or("", |m| m.name.as_str())
}

fn worker_state(w: &ate::Worker) -> ate::WorkerState {
    w.status
        .as_ref()
        .and_then(|s| ate::WorkerState::try_from(s.state).ok())
        .unwrap_or(ate::WorkerState::Unspecified)
}

fn limits_of(t: &ate::ActorTemplate) -> (i64, i64) {
    t.resources
        .as_ref()
        .and_then(|r| r.limits.as_ref())
        .map_or((0, 0), |l| (l.cpu_millicores, l.memory_bytes))
}

/// What a worker holds: millicores, bytes and actors, the sum of its actors'
/// limits (C10).
fn allocated(s: &State, worker: &str) -> (i64, i64, i32) {
    s.rt.values()
        .filter(|r| r.worker.as_deref() == Some(worker))
        .fold((0, 0, 0), |(c, m, n), r| {
            (c + r.limits.0, m + r.limits.1, n + 1)
        })
}

/// The first `ACTIVE` worker with room for limits (C10). Which of several is
/// chosen was not seen.
fn place(s: &State, limits: (i64, i64)) -> Option<String> {
    s.workers
        .iter()
        .filter(|w| worker_state(w) == ate::WorkerState::Active)
        .find(|w| {
            let cap = w
                .status
                .as_ref()
                .and_then(|s| s.capacity)
                .unwrap_or_default();
            let (c, m, n) = allocated(s, worker_name(w));
            c + limits.0 <= cap.cpu_millicores && m + limits.1 <= cap.memory_bytes && n < cap.actors
        })
        .map(|w| worker_name(w).to_owned())
}

/// A worker as the API lists it, with what is allocated on it.
fn listed(s: &State, w: &ate::Worker) -> ate::Worker {
    let mut w = w.clone();
    let (cpu_millicores, memory_bytes, actors) = allocated(s, worker_name(&w));
    if let Some(status) = w.status.as_mut() {
        status.allocated = Some(ate::WorkerResources {
            cpu_millicores,
            memory_bytes,
            actors,
        });
    }
    w
}

fn assignment(w: &ate::Worker) -> ate::WorkerAssignment {
    let m = w.metadata.clone().unwrap_or_default();
    ate::WorkerAssignment {
        worker: Some(ate::ObjectRef {
            atespace: String::new(),
            name: m.name.clone(),
        }),
        worker_namespace: w.worker_namespace.clone(),
        worker_pool: w.worker_pool.clone(),
        worker_pod: w.worker_pod.clone(),
        worker_pod_uid: w.worker_pod_uid.clone(),
        worker_pod_ips: w.status.as_ref().map(|s| s.ips.clone()).unwrap_or_default(),
        node_name: w.node_name.clone(),
        ..ate::WorkerAssignment::default()
    }
}

/// Writes what the stand-in knows of an actor into its API object: the
/// worker assignment, the node, the snapshots, the last generation.
fn sync_status(s: &mut State, k: &Key) {
    let Some(rt) = s.rt.get(k) else { return };
    let Some(uid) = s
        .actors
        .get(k)
        .and_then(|a| a.metadata.as_ref())
        .map(|m| m.uid.clone())
    else {
        return;
    };
    let worker = rt
        .worker
        .as_ref()
        .and_then(|name| s.workers.iter().find(|w| worker_name(w) == name))
        .map(assignment);
    let node = worker
        .as_ref()
        .map(|a| a.node_name.clone())
        .or_else(|| {
            rt.snaps
                .iter()
                .rev()
                .map(|x| x.locality.clone())
                .find(|l| !l.is_empty())
        })
        .unwrap_or_default();
    let snapshots: Vec<ate::Snapshot> = rt
        .snaps
        .iter()
        .map(|x| ate::Snapshot {
            uuid: x.uuid.clone(),
            generation: x.generation,
            owner: ate::SnapshotOwner::Actor as i32,
            fidelity: x.fidelity,
            actor_template_uid: x.template_uid.clone(),
            locality: x.locality.clone(),
            durable_snapshot: Some(ate::SnapshotStorage {
                state: if x.durable {
                    ate::SnapshotStorageState::Completed
                } else {
                    ate::SnapshotStorageState::Pending
                } as i32,
                object: Some(ate::ObjectSnapshot {
                    snapshot_uri: format!(
                        "s3://stand-in/atespaces/{}/actors/{uid}/snapshots/{}",
                        k.0, x.uuid
                    ),
                }),
            }),
            sandbox_runtime: None,
        })
        .collect();
    let generation = rt.generation;
    if let Some(actor) = s.actors.get_mut(k) {
        let status = actor.status.get_or_insert_with(ate::ActorStatus::default);
        status.worker_assignment = worker;
        status.assigned_node = node;
        status.snapshots = snapshots;
        status.last_assigned_generation = generation;
    }
}

/// An actor ends `CRASHED`: its worker is let go, what ran is lost, and the
/// crash says why and when (C4, C6).
fn crash(s: &mut State, k: &Key, message: &str) {
    let at = now(s);
    if let Some(rt) = s.rt.get_mut(k) {
        rt.worker = None;
        rt.dead = None;
        rt.files = Files::new();
    }
    if let Some(actor) = s.actors.get_mut(k) {
        set_state(actor, ate::ActorState::Crashed);
        actor
            .status
            .get_or_insert_with(ate::ActorStatus::default)
            .crash = Some(ate::ActorCrash {
            message: message.to_owned(),
            crash_time: stamp(at),
        });
        bump(&mut actor.metadata, at);
    }
    sync_status(s, k);
}

/// The router's answer for an actor it cannot start. Character for
/// character as the traces have it: run 13 `checks-b/c04.log` line 124,
/// `checks-c/c06.log` lines 28 and 40, run 17 `c06b.log` line 57. There is a
/// colon after `got` and none after `want`.
fn not_suspended(k: &Key, state: ate::ActorState) -> String {
    format!(
        "actor {}/{} unavailable: AssignWorker prerequisite not met for Actor: {}/{} (got: {}, want ACTOR_STATE_SUSPENDED)",
        k.0,
        k.1,
        k.0,
        k.1,
        state.as_str_name()
    )
}

/// Why a resume did not happen.
enum Refusal {
    NotFound,
    NoRoom,
    State(ate::ActorState),
}

/// Resumes a suspended actor on a worker with room, restoring the files of
/// its latest snapshot (a node-local one included). `Ok(false)`: it ran
/// already.
fn resume(s: &mut State, k: &Key) -> Result<bool, Refusal> {
    let at = now(s);
    let actor = s.actors.get(k).ok_or(Refusal::NotFound)?;
    match state_of(actor) {
        ate::ActorState::Running => return Ok(false),
        ate::ActorState::Suspended => {}
        other => return Err(Refusal::State(other)),
    }
    let limits = s
        .templates
        .get(&key(&k.0, actor.template()))
        .map_or((0, 0), limits_of);
    let worker = place(s, limits).ok_or(Refusal::NoRoom)?;
    let rt = s.rt.entry(k.clone()).or_default();
    rt.files = rt.snaps.last().map(|x| x.files.clone()).unwrap_or_default();
    rt.worker = Some(worker);
    rt.dead = None;
    rt.limits = limits;
    if let Some(actor) = s.actors.get_mut(k) {
        set_state(actor, ate::ActorState::Running);
        bump(&mut actor.metadata, at);
    }
    sync_status(s, k);
    Ok(true)
}

/// One page of `items`: `size` of them from the offset the token holds.
fn page<T: Clone>(
    items: &[T],
    options: &Option<ate::ListOptions>,
    default_size: usize,
) -> (Vec<T>, String) {
    let asked = options
        .as_ref()
        .map_or(0, |o| usize::try_from(o.page_size).unwrap_or(0));
    let size = if asked > 0 { asked } else { default_size };
    let from = options
        .as_ref()
        .and_then(|o| o.page_token.parse::<usize>().ok())
        .unwrap_or(0);
    if size == 0 {
        return (
            items.get(from..).unwrap_or_default().to_vec(),
            String::new(),
        );
    }
    let end = (from + size).min(items.len());
    let next = if end < items.len() {
        end.to_string()
    } else {
        String::new()
    };
    (items.get(from..end).unwrap_or_default().to_vec(), next)
}

/// What Substrate refuses in a template.
fn check_template(t: &ate::ActorTemplate) -> Result<(), Status> {
    named(&t.metadata)?;
    if t.containers.is_empty() {
        return Err(Status::invalid_argument("a template needs a container"));
    }
    let limits = t.resources.as_ref().and_then(|r| r.limits.as_ref());
    if limits.is_none_or(|l| l.cpu_millicores <= 0 || l.memory_bytes <= 0) {
        return Err(Status::invalid_argument(
            "a template needs CPU and memory limits",
        ));
    }
    for c in &t.containers {
        if !c.image.contains("@sha256:") {
            return Err(Status::invalid_argument(format!(
                "image {:?} is not pinned by digest",
                c.image
            )));
        }
        for m in &c.volume_mounts {
            if !t.volumes.iter().any(|v| v.name == m.name) {
                return Err(Status::invalid_argument(format!(
                    "volume mount {:?} names no declared volume",
                    m.name
                )));
            }
        }
    }
    Ok(())
}

fn mounts(t: &ate::ActorTemplate) -> Vec<(String, Vec<ate::VolumeMount>)> {
    t.containers
        .iter()
        .map(|c| (c.name.clone(), c.volume_mounts.clone()))
        .collect()
}

fn has_durable_dir(t: &ate::ActorTemplate) -> bool {
    t.volumes.iter().any(|v| v.durable_dir.is_some())
}

impl Fake {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("the fake's state")
    }

    /// Listens on a free local port, in plain HTTP/2.
    pub async fn serve(&self) -> Serving {
        self.listen(None)
    }

    /// Listens on a free local port over TLS, with the certificate chain and
    /// private key given as PEM. The URI is `https://127.0.0.1:<port>`, so a
    /// client names the server it verifies for itself.
    pub async fn serve_tls(&self, certificate_pem: &str, key_pem: &str) -> Serving {
        self.listen(Some(Identity::from_pem(certificate_pem, key_pem)))
    }

    fn listen(&self, identity: Option<Identity>) -> Serving {
        let incoming =
            TcpIncoming::bind(SocketAddr::from(([127, 0, 0, 1], 0))).expect("a free local port");
        let address = incoming.local_addr().expect("the port it got");
        let service = ControlServer::new(self.clone());
        let scheme = if identity.is_some() { "https" } else { "http" };
        let mut server = Server::builder();
        if let Some(identity) = identity {
            server = server
                .tls_config(ServerTlsConfig::new().identity(identity))
                .expect("a certificate and key that tonic reads");
        }
        let task = tokio::spawn(async move {
            let _ = server
                .add_service(service)
                .serve_with_incoming(incoming)
                .await;
        });
        Serving {
            fake: self.clone(),
            uri: format!("{scheme}://{address}"),
            task,
        }
    }

    // What the tests set.

    /// The next `times` calls of `method` (such as `"GetActor"`) answer with
    /// `code`.
    pub fn fail(&self, method: &str, code: Code, message: &str, times: u32) {
        self.lock().faults.push(Fault {
            method: method.to_owned(),
            code,
            message: message.to_owned(),
            left: times,
        });
    }

    /// Every call of `method` waits `by` before it answers.
    pub fn delay(&self, method: &str, by: Duration) {
        self.lock().delays.insert(method.to_owned(), by);
    }

    /// Lists answer in pages of `size` when the request does not say.
    pub fn page_size(&self, size: usize) {
        self.lock().page_size = size;
    }

    /// Refuses a call whose bearer token is not `token`, as the API does.
    pub fn require_token(&self, token: &str) {
        self.lock().require_token = Some(token.to_owned());
    }

    /// Puts an actor in `state` at once, as no real call does: a shortcut
    /// that skips the router and every check. `Running` assigns no worker.
    /// `Crashed` is a killed sandbox, as [`Fake::kill_sandbox`].
    pub fn set_state(&self, atespace: &str, name: &str, state: ate::ActorState) {
        let k = key(atespace, name);
        let mut s = self.lock();
        if !s.actors.contains_key(&k) {
            return;
        }
        if state == ate::ActorState::Crashed {
            crash(&mut s, &k, SANDBOX_KILLED);
            return;
        }
        let at = now(&s);
        if let Some(rt) = s.rt.get_mut(&k) {
            rt.worker = None;
            rt.dead = None;
        }
        if let Some(actor) = s.actors.get_mut(&k) {
            set_state(actor, state);
            bump(&mut actor.metadata, at);
        }
        sync_status(&mut s, &k);
    }

    // The clock.

    /// Sets the time that the stand-in's create, update, crash and snapshot
    /// times read. It starts at 2026-12-06T00:00:00Z and moves only here.
    pub fn set_time(&self, at: SystemTime) {
        self.lock().now = Some(at);
    }

    /// Moves the clock on.
    pub fn advance(&self, by: Duration) {
        let mut s = self.lock();
        let at = now(&s) + by;
        s.now = Some(at);
    }

    pub fn now(&self) -> SystemTime {
        now(&self.lock())
    }

    // Workers.

    /// Adds an `ACTIVE`-or-other worker with room for a lot: 16 CPUs, 64 GiB,
    /// 1,000 actors.
    pub fn add_worker(&self, name: &str, state: ate::WorkerState) {
        self.add_worker_sized(name, state, 16_000, 64 << 30, 1000);
    }

    /// Adds a worker whose limits are its capacity (C10): millicores, bytes
    /// and the number of actors.
    pub fn add_worker_sized(
        &self,
        name: &str,
        state: ate::WorkerState,
        cpu_millicores: i64,
        memory_bytes: i64,
        actors: i32,
    ) {
        let mut s = self.lock();
        let at = now(&s);
        let uid = Self::new_uid(&mut s);
        let n = s.workers.len() + 1;
        let mut meta = metadata("", name);
        born(&mut meta, uid.clone(), at);
        s.workers.push(ate::Worker {
            metadata: meta,
            worker_namespace: "tenir-workers".into(),
            worker_pool: "tenir-workers".into(),
            worker_pod: name.to_owned(),
            worker_pod_uid: uid,
            node_name: "node-1".into(),
            status: Some(ate::WorkerStatus {
                state: state as i32,
                capacity: Some(ate::WorkerResources {
                    cpu_millicores,
                    memory_bytes,
                    actors,
                }),
                ips: vec![format!("10.0.0.{n}")],
                ..ate::WorkerStatus::default()
            }),
            ..ate::Worker::default()
        });
    }

    /// The pod is marked for deletion: the worker shows `DRAINING` at once,
    /// before `SIGTERM` reaches it, and takes no new actor (C6, C6b). Its
    /// actors are left alone.
    pub fn drain_worker(&self, name: &str) {
        let mut s = self.lock();
        let at = now(&s);
        if let Some(w) = s.workers.iter_mut().find(|w| worker_name(w) == name) {
            if let Some(status) = w.status.as_mut() {
                status.state = ate::WorkerState::Draining as i32;
            }
            bump(&mut w.metadata, at);
        }
    }

    /// `SIGTERM` reaches the worker's actors (after the pod's `preStop` hook,
    /// if it has one, C6b). A process that does not ignore it dies (C6); the
    /// actor stays `RUNNING`.
    pub fn sigterm_worker(&self, name: &str) {
        let mut s = self.lock();
        for rt in s.rt.values_mut() {
            if rt.worker.as_deref() == Some(name) && !rt.ignores_sigterm && rt.dead.is_none() {
                rt.dead = Some(Dead::Sigterm);
            }
        }
    }

    /// The worker's pod goes away without warning (C6, killed): the worker is
    /// gone and the actors it hosted are `CRASHED` at once.
    pub fn remove_worker(&self, name: &str) {
        let mut s = self.lock();
        let hosted: Vec<Key> =
            s.rt.iter()
                .filter(|(_, rt)| rt.worker.as_deref() == Some(name))
                .map(|(k, _)| k.clone())
                .collect();
        for k in hosted {
            crash(&mut s, &k, WORKER_GONE);
        }
        s.workers.retain(|w| worker_name(w) != name);
    }

    /// The worker as the API lists it, with what is allocated on it.
    pub fn worker(&self, name: &str) -> Option<ate::Worker> {
        let s = self.lock();
        s.workers
            .iter()
            .find(|w| worker_name(w) == name)
            .map(|w| listed(&s, w))
    }

    // Actors that go wrong, as C4 saw them.

    /// Whether the process of the actor ignores `SIGTERM`. By default it does
    /// not: a plain image dies of it (C6).
    pub fn ignore_sigterm(&self, atespace: &str, name: &str, ignores: bool) {
        if let Some(rt) = self.lock().rt.get_mut(&key(atespace, name)) {
            rt.ignores_sigterm = ignores;
        }
    }

    /// The agent's process exits inside a live sandbox: the actor stays
    /// `RUNNING` and a request gets a 503 (C4).
    ///
    /// # Panics
    /// If the actor is not running.
    pub fn kill_process(&self, atespace: &str, name: &str) {
        let k = key(atespace, name);
        let mut s = self.lock();
        let rt = running(&mut s, &k);
        rt.dead = Some(Dead::Exited);
    }

    /// The actor is killed for exceeding its memory limit: `CRASHED` at once
    /// (C4).
    ///
    /// # Panics
    /// If the actor is not running.
    pub fn crash_out_of_memory(&self, atespace: &str, name: &str) {
        let k = key(atespace, name);
        let mut s = self.lock();
        running(&mut s, &k);
        crash(&mut s, &k, OUT_OF_MEMORY);
    }

    /// The sandbox is killed: `CRASHED` at once (C4).
    ///
    /// # Panics
    /// If the actor is not running.
    pub fn kill_sandbox(&self, atespace: &str, name: &str) {
        let k = key(atespace, name);
        let mut s = self.lock();
        running(&mut s, &k);
        crash(&mut s, &k, SANDBOX_KILLED);
    }

    // Files and snapshots.

    /// The agent writes a file under a kept directory.
    ///
    /// # Panics
    /// If the actor is not running.
    pub fn write_file(&self, atespace: &str, name: &str, path: &str, content: &[u8]) {
        let k = key(atespace, name);
        let mut s = self.lock();
        running(&mut s, &k)
            .files
            .insert(path.to_owned(), content.to_vec());
    }

    /// The kept files: those of the running actor, or what a resume would
    /// restore.
    pub fn files(&self, atespace: &str, name: &str) -> Files {
        let s = self.lock();
        let k = key(atespace, name);
        let running = s
            .actors
            .get(&k)
            .is_some_and(|a| state_of(a) == ate::ActorState::Running);
        s.rt.get(&k).map_or_else(Files::new, |rt| {
            if running {
                rt.files.clone()
            } else {
                rt.snaps.last().map(|x| x.files.clone()).unwrap_or_default()
            }
        })
    }

    /// Whether an asynchronous suspend's snapshot is still on the node only.
    pub fn upload_pending(&self, atespace: &str, name: &str) -> bool {
        self.lock()
            .rt
            .get(&key(atespace, name))
            .is_some_and(|rt| rt.snaps.iter().any(|x| !x.durable))
    }

    /// The upload of the pending snapshot ends: it becomes the last durable
    /// one, and the older durable snapshot stays listed (C5: it took 304 s,
    /// run 13 `checks-a/c05.log` line 128). `false` if none was pending.
    pub fn finish_upload(&self, atespace: &str, name: &str) -> bool {
        let k = key(atespace, name);
        let mut s = self.lock();
        let Some(rt) = s.rt.get_mut(&k) else {
            return false;
        };
        let Some(pending) = rt.snaps.pop_if(|x| !x.durable) else {
            return false;
        };
        // The older durable snapshot stays: run 13 `checks-a/c05.log` line
        // 128 lists generation 2 and generation 3, both `COMPLETED`, once the
        // upload has ended.
        rt.snaps.push(Snap {
            durable: true,
            ..pending
        });
        sync_status(&mut s, &k);
        true
    }

    /// The node's copy of the actor's snapshots is detached: no snapshot of a
    /// suspended actor has a `locality` any more, so a revert has nothing
    /// node-local to go back from (PROTO, `Snapshot.locality`: "Detach,
    /// revert, or a later checkpoint clears it"). No check saw a detach.
    ///
    /// # Panics
    /// If the actor is not suspended, or its upload is still pending: the
    /// pending snapshot exists only on the node, and what a detach does to it
    /// was seen nowhere.
    pub fn detach(&self, atespace: &str, name: &str) {
        let k = key(atespace, name);
        let mut s = self.lock();
        let suspended = s
            .actors
            .get(&k)
            .is_some_and(|a| state_of(a) == ate::ActorState::Suspended);
        assert!(suspended, "actor {atespace}/{name} is not suspended");
        let rt = s.rt.get_mut(&k).expect("an actor has a record");
        assert!(
            rt.snaps.iter().all(|x| x.durable),
            "a detach with an upload pending is not modelled: no trace and no proto line says what it does"
        );
        for x in &mut rt.snaps {
            x.locality.clear();
        }
        sync_status(&mut s, &k);
    }

    /// The upload of the pending snapshot fails: the snapshot is dropped and
    /// the actor keeps the previous durable one (ASSUMED, the proto has no
    /// failed state). `false` if none was pending.
    pub fn fail_upload(&self, atespace: &str, name: &str) -> bool {
        let k = key(atespace, name);
        let mut s = self.lock();
        let Some(rt) = s.rt.get_mut(&k) else {
            return false;
        };
        let dropped = rt.snaps.pop_if(|x| !x.durable).is_some();
        sync_status(&mut s, &k);
        dropped
    }

    /// When the last durable snapshot was captured. The proto carries no time
    /// on a snapshot; a test reads it here to compare with what the driver
    /// derives.
    pub fn last_save(&self, atespace: &str, name: &str) -> Option<SystemTime> {
        self.lock()
            .rt
            .get(&key(atespace, name))?
            .snaps
            .iter()
            .rfind(|x| x.durable)
            .map(|x| x.time)
    }

    // The router.

    /// A request for the actor through the router, which is what resumes a
    /// suspended actor (the driver never does). A suspended actor is resumed
    /// onto a worker with room and answered 200; with no room the answer is
    /// the 503 of C10 and the actor stays suspended; a crashed actor and one
    /// whose process exited get the 503s of C4.
    pub fn request(&self, atespace: &str, name: &str) -> Answer {
        let k = key(atespace, name);
        let mut s = self.lock();
        let answer = |status: u16, message: String, worker: Option<String>| Answer {
            status,
            message,
            worker,
        };
        let Some(actor) = s.actors.get(&k) else {
            return answer(404, format!("actor {atespace}/{name} not found"), None);
        };
        match state_of(actor) {
            ate::ActorState::Suspended => match resume(&mut s, &k) {
                Ok(_) => {
                    let worker = s.rt.get(&k).and_then(|r| r.worker.clone());
                    answer(200, String::new(), worker)
                }
                Err(Refusal::NoRoom) => answer(
                    503,
                    format!(
                        "actor {atespace}/{name} unavailable: no worker has room for the actor"
                    ),
                    None,
                ),
                Err(_) => answer(503, not_suspended(&k, ate::ActorState::Suspended), None),
            },
            ate::ActorState::Running => {
                let rt = s.rt.get(&k);
                assert!(
                    rt.is_none_or(|r| r.dead != Some(Dead::Sigterm)),
                    "a request to an actor between SIGTERM and its failed suspend: the traces show no such request (C6's first sample already read SUSPENDING)"
                );
                if rt.is_some_and(|r| r.dead.is_some()) {
                    answer(
                        503,
                        CONNECTION_TERMINATION.to_owned(),
                        rt.and_then(|r| r.worker.clone()),
                    )
                } else {
                    answer(200, String::new(), rt.and_then(|r| r.worker.clone()))
                }
            }
            other => answer(503, not_suspended(&k, other), None),
        }
    }

    pub fn set_atespace_policy(&self, atespace: &str, bindings: &[(&str, &[&str])]) {
        self.lock()
            .policies
            .insert(atespace.to_owned(), policy(bindings));
    }

    pub fn set_global_policy(&self, bindings: &[(&str, &[&str])]) {
        self.lock().global_policy = Some(policy(bindings));
    }

    // What the tests read.

    /// The methods called, in order.
    pub fn calls(&self) -> Vec<String> {
        self.lock().calls.iter().map(|(m, _)| m.clone()).collect()
    }

    /// How many times `method` was called.
    pub fn count(&self, method: &str) -> usize {
        self.lock()
            .calls
            .iter()
            .filter(|(m, _)| m == method)
            .count()
    }

    /// The bearer token of each call, in order, without `Bearer `.
    pub fn tokens(&self) -> Vec<Option<String>> {
        self.lock().calls.iter().map(|(_, t)| t.clone()).collect()
    }

    /// The durability mode of each suspend that asked for one, in order.
    pub fn suspend_modes(&self) -> Vec<ate::DurabilityMode> {
        self.lock()
            .suspends
            .iter()
            .map(|m| ate::DurabilityMode::try_from(*m).unwrap_or(ate::DurabilityMode::Unspecified))
            .collect()
    }

    pub fn forget_calls(&self) {
        self.lock().calls.clear();
    }

    pub fn actor(&self, atespace: &str, name: &str) -> Option<ate::Actor> {
        self.lock().actors.get(&key(atespace, name)).cloned()
    }

    pub fn actors(&self, atespace: &str) -> Vec<ate::Actor> {
        self.lock()
            .actors
            .iter()
            .filter(|((a, _), _)| a == atespace)
            .map(|(_, v)| v.clone())
            .collect()
    }

    pub fn template(&self, atespace: &str, name: &str) -> Option<ate::ActorTemplate> {
        self.lock().templates.get(&key(atespace, name)).cloned()
    }

    pub fn templates(&self, atespace: &str) -> Vec<String> {
        self.lock()
            .templates
            .keys()
            .filter(|(a, _)| a == atespace)
            .map(|(_, n)| n.clone())
            .collect()
    }

    pub fn egress(&self, atespace: &str, actor: &str) -> Option<ate::EgressPolicy> {
        self.lock().egress.get(&key(atespace, actor)).cloned()
    }

    /// Notes the call, and answers with what the tests set: a refusal for a
    /// missing token, then a fault, then a wait.
    async fn enter<T>(&self, method: &'static str, request: &Request<T>) -> Result<(), Status> {
        let token = request
            .metadata()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.strip_prefix("Bearer ").unwrap_or(v).to_owned());
        let (fault, delay) = {
            let mut s = self.lock();
            s.calls.push((method.to_owned(), token.clone()));
            if let Some(want) = &s.require_token {
                match &token {
                    None => return Err(Status::unauthenticated("missing bearer token")),
                    Some(got) if got != want => {
                        return Err(Status::unauthenticated("the token is not valid"));
                    }
                    Some(_) => {}
                }
            }
            let fault = s
                .faults
                .iter_mut()
                .find(|f| f.method == method && f.left > 0)
                .map(|f| {
                    f.left -= 1;
                    Status::new(f.code, f.message.clone())
                });
            (fault, s.delays.get(method).copied())
        };
        if let Some(fault) = fault {
            return Err(fault);
        }
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        Ok(())
    }

    fn new_uid(s: &mut State) -> String {
        s.uids += 1;
        format!("00000000-0000-4000-8000-{:012x}", s.uids)
    }
}

fn policy(bindings: &[(&str, &[&str])]) -> ate::AccessPolicy {
    ate::AccessPolicy {
        metadata: metadata("", "default"),
        bindings: bindings
            .iter()
            .map(|(role, members)| ate::Binding {
                role: (*role).to_owned(),
                members: members.iter().map(|m| (*m).to_owned()).collect(),
            })
            .collect(),
    }
}

fn not_found(what: &str, (atespace, name): &Key) -> Status {
    Status::not_found(format!("{what} {atespace}/{name} not found"))
}

/// The methods of the service that Tenir does not call: answered as the API
/// answers a method its server lacks. They are written as `async_trait`
/// expands them, because that attribute does not see inside a macro.
macro_rules! unimplemented_methods {
    ($($method:ident($request:ty) -> $response:ty;)*) => {
        $(
            fn $method<'life0, 'async_trait>(
                &'life0 self,
                _: Request<$request>,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = Result<Response<$response>, Status>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Err(Status::unimplemented(stringify!($method))) })
            }
        )*
    };
}

#[tonic::async_trait]
impl Service for Fake {
    async fn get_actor(
        &self,
        request: Request<ate::GetActorRequest>,
    ) -> Result<Response<ate::Actor>, Status> {
        self.enter("GetActor", &request).await?;
        let k = reference(&request.get_ref().actor)?;
        let s = self.lock();
        s.actors
            .get(&k)
            .cloned()
            .map(Response::new)
            .ok_or_else(|| not_found("actor", &k))
    }

    async fn create_actor(
        &self,
        request: Request<ate::CreateActorRequest>,
    ) -> Result<Response<ate::Actor>, Status> {
        self.enter("CreateActor", &request).await?;
        let mut actor = request
            .into_inner()
            .actor
            .ok_or_else(|| Status::invalid_argument("an actor is required"))?;
        let k = named(&actor.metadata)?;
        let template = reference(&actor.actor_template)?;
        let mut s = self.lock();
        if template.0 != k.0 {
            return Err(Status::invalid_argument(
                "the template is in another atespace",
            ));
        }
        if !s.templates.contains_key(&template) {
            return Err(not_found("template", &template));
        }
        if s.actors.contains_key(&k) {
            return Err(Status::already_exists(format!(
                "actor {}/{} already exists",
                k.0, k.1
            )));
        }
        let uid = Self::new_uid(&mut s);
        let at = now(&s);
        born(&mut actor.metadata, uid, at);
        actor.status = None;
        set_state(&mut actor, ate::ActorState::Suspended);
        s.actors.insert(k.clone(), actor.clone());
        s.rt.insert(k, Rt::default());
        Ok(Response::new(actor))
    }

    async fn update_actor(
        &self,
        request: Request<ate::UpdateActorRequest>,
    ) -> Result<Response<ate::Actor>, Status> {
        self.enter("UpdateActor", &request).await?;
        let wanted = request
            .into_inner()
            .actor
            .ok_or_else(|| Status::invalid_argument("an actor is required"))?;
        let k = named(&wanted.metadata)?;
        let mut s = self.lock();
        let current = s.actors.get(&k).ok_or_else(|| not_found("actor", &k))?;
        let (uid, version) = wanted
            .metadata
            .as_ref()
            .map_or((String::new(), 0), |m| (m.uid.clone(), m.version));
        let held = current.metadata.clone().unwrap_or_default();
        if uid != held.uid || version != held.version {
            return Err(Status::aborted(format!(
                "actor {}/{} changed: it is at version {}",
                k.0, k.1, held.version
            )));
        }
        let new_template = reference(&wanted.actor_template)?;
        if new_template.1 != current.template() {
            if state_of(current) != ate::ActorState::Suspended {
                return Err(Status::failed_precondition(
                    format!(
                        "actor must be ACTOR_STATE_SUSPENDED to change its actor template (got: {})",
                        state_of(current).as_str_name()
                    ),
                ));
            }
            let old = s
                .templates
                .get(&key(&k.0, current.template()))
                .ok_or_else(|| not_found("template", &key(&k.0, current.template())))?;
            let new = s
                .templates
                .get(&new_template)
                .ok_or_else(|| not_found("template", &new_template))?;
            if old.volumes != new.volumes {
                return Err(Status::failed_precondition(
                    "volumes differ between the current and the new actor template; volumes must be identical to repoint an actor",
                ));
            }
            if mounts(old) != mounts(new) {
                return Err(Status::failed_precondition(
                    "volume mounts of container \"agent\" differ between the current and the new actor template; volume mounts must be identical to repoint an actor",
                ));
            }
        }
        let at = now(&s);
        let actor = s.actors.get_mut(&k).expect("read above");
        actor.actor_template = wanted.actor_template;
        bump(&mut actor.metadata, at);
        Ok(Response::new(actor.clone()))
    }

    async fn suspend_actor(
        &self,
        request: Request<ate::SuspendActorRequest>,
    ) -> Result<Response<ate::SuspendActorResponse>, Status> {
        self.enter("SuspendActor", &request).await?;
        let k = reference(&request.get_ref().actor)?;
        let mut s = self.lock();
        let mode = request.get_ref().options.as_ref().map_or(0, |o| o.mode);
        s.suspends.push(mode);
        // Unspecified is asynchronous (the proto).
        let synchronous = mode == ate::DurabilityMode::Synchronous as i32;
        let at = now(&s);
        let (template, template_uid) = {
            let actor = s.actors.get(&k).ok_or_else(|| not_found("actor", &k))?;
            let t = s
                .templates
                .get(&key(&k.0, actor.template()))
                .cloned()
                .unwrap_or_default();
            let uid = t.metadata.as_ref().map_or(String::new(), |m| m.uid.clone());
            (t, uid)
        };
        let state = state_of(s.actors.get(&k).expect("read above"));
        match state {
            ate::ActorState::Suspended => {}
            ate::ActorState::Running => {
                let rt = s.rt.get(&k).expect("an actor has a record");
                match rt.dead {
                    // C6, C6b: the worker's end killed the process, and the
                    // checkpoint cannot reach the worker. After the failed
                    // suspend the actor is `SUSPENDING` (run 13
                    // `checks-c/c06.log` lines 28 to 30, run 17 `c06b.log`
                    // lines 43 to 57), not `CRASHED`: that comes only when
                    // the old pod is gone ([`Fake::remove_worker`]), six
                    // seconds and more later.
                    Some(Dead::Sigterm) => {
                        let actor = s.actors.get_mut(&k).expect("read above");
                        set_state(actor, ate::ActorState::Suspending);
                        bump(&mut actor.metadata, at);
                        sync_status(&mut s, &k);
                        return Err(Status::unavailable(
                            "while calling atelet Checkpoint: rpc error: code = Unavailable desc = worker CheckpointWorkload: the worker is unavailable: connection error: desc = \"transport: Error while dialing: dial unix /var/lib/ate/workers/",
                        ));
                    }
                    Some(Dead::Exited) => {
                        return Err(Status::unimplemented(
                            "the stand-in does not model a suspend of an actor whose process exited: C4 did not try it",
                        ));
                    }
                    None => {}
                }
                let fidelity = template
                    .snapshot_config
                    .as_ref()
                    .map_or(ate::SnapshotFidelity::Volumes as i32, |c| {
                        c.preferred_fidelity
                    });
                if fidelity == ate::SnapshotFidelity::Volumes as i32 && !has_durable_dir(&template)
                {
                    crash(&mut s, &k, "no durable-dir volumes found");
                    return Err(Status::internal(format!(
                        "internal server error: workflow failed at step CallAteletSuspend: actor {}/{} crashed: rpc error: code = Internal desc = while calling worker CheckpointWorkload: rpc error: code = Internal desc = no durable-dir volumes found",
                        k.0, k.1
                    )));
                }
                let uuid = Self::new_uid(&mut s);
                let rt = s.rt.get_mut(&k).expect("read above");
                let node = rt
                    .worker
                    .take()
                    .and_then(|w| s.workers.iter().find(|x| worker_name(x) == w))
                    .map(|w| w.node_name.clone())
                    .unwrap_or_default();
                let rt = s.rt.get_mut(&k).expect("read above");
                rt.generation += 1;
                let snap = Snap {
                    generation: rt.generation,
                    uuid,
                    files: std::mem::take(&mut rt.files),
                    time: at,
                    durable: synchronous,
                    locality: node,
                    fidelity,
                    template_uid,
                };
                if synchronous {
                    // The new durable snapshot replaces the older ones: after
                    // generation 2, only generation 2 was listed (run 13
                    // `checks-a/c05.log` lines 21 to 52).
                    rt.snaps.clear();
                } else {
                    // The older durable snapshot stays beside the new pending
                    // one (`c05.log` lines 69 to 127: generation 2 `COMPLETED`
                    // and generation 3 `PENDING`). A newer pending snapshot
                    // supersedes an older pending one (ASSUMED). A later
                    // checkpoint clears the older snapshots' node-local
                    // copies (PROTO, `Snapshot.locality`).
                    rt.snaps.retain(|x| x.durable);
                    for x in &mut rt.snaps {
                        x.locality.clear();
                    }
                }
                rt.snaps.push(snap);
                rt.dead = None;
                let actor = s.actors.get_mut(&k).expect("read above");
                set_state(actor, ate::ActorState::Suspended);
                bump(&mut actor.metadata, at);
                sync_status(&mut s, &k);
            }
            // Not seen, and the proto says only what a running and a
            // suspended actor get: refused loudly.
            other @ (ate::ActorState::Suspending
            | ate::ActorState::Resuming
            | ate::ActorState::Reverting
            | ate::ActorState::Deleting) => {
                return Err(Status::unimplemented(format!(
                    "the stand-in does not model a suspend of an actor that is {}: no trace and no proto line says what it answers",
                    other.as_str_name()
                )));
            }
            // ASSUMED: the code and the text; no check suspended a crashed
            // actor.
            other => {
                return Err(Status::failed_precondition(format!(
                    "actor is {other:?} and cannot be suspended"
                )));
            }
        }
        Ok(Response::new(ate::SuspendActorResponse {
            actor: s.actors.get(&k).cloned(),
        }))
    }

    async fn resume_actor(
        &self,
        request: Request<ate::ResumeActorRequest>,
    ) -> Result<Response<ate::ResumeActorResponse>, Status> {
        self.enter("ResumeActor", &request).await?;
        let k = reference(&request.get_ref().actor)?;
        let mut s = self.lock();
        let resumed = match resume(&mut s, &k) {
            Ok(resumed) => resumed,
            Err(Refusal::NotFound) => return Err(not_found("actor", &k)),
            // The router's 503 was seen (C10); the call's code was not.
            Err(Refusal::NoRoom) => {
                return Err(Status::unavailable("no worker has room for the actor"));
            }
            // Not seen: the router's text was (run 13 `checks-c/c06.log`
            // line 28), the call's answer was not.
            Err(Refusal::State(
                state @ (ate::ActorState::Suspending
                | ate::ActorState::Resuming
                | ate::ActorState::Reverting
                | ate::ActorState::Deleting),
            )) => {
                return Err(Status::unimplemented(format!(
                    "the stand-in does not model a resume of an actor that is {}: no trace and no proto line says what the call answers",
                    state.as_str_name()
                )));
            }
            // ASSUMED: the code. The router's text for a crashed actor was
            // seen (run 13 `checks-b/c04.log` line 124); the call's code was
            // not.
            Err(Refusal::State(state)) => {
                return Err(Status::failed_precondition(not_suspended(&k, state)));
            }
        };
        Ok(Response::new(ate::ResumeActorResponse {
            actor: s.actors.get(&k).cloned(),
            resumed,
        }))
    }

    async fn revert_actor(
        &self,
        request: Request<ate::RevertActorRequest>,
    ) -> Result<Response<ate::RevertActorResponse>, Status> {
        self.enter("RevertActor", &request).await?;
        let k = reference(&request.get_ref().actor)?;
        let mut s = self.lock();
        let at = now(&s);
        let actor = s.actors.get(&k).ok_or_else(|| not_found("actor", &k))?;
        match state_of(actor) {
            // C4: a dead process, a memory kill and a killed sandbox all end
            // SUSPENDED; C7: a live running actor too.
            ate::ActorState::Crashed | ate::ActorState::Running => {}
            ate::ActorState::Suspended => {
                // The proto: a suspended actor with no node-local snapshot is
                // at its durable snapshot already.
                let local =
                    s.rt.get(&k)
                        .is_some_and(|rt| rt.snaps.iter().any(|x| !x.locality.is_empty()));
                if !local {
                    return Err(Status::failed_precondition(
                        "actor is ACTOR_STATE_SUSPENDED and holds no node-local snapshot: it is at its durable snapshot, there is nothing to revert",
                    ));
                }
            }
            other => {
                return Err(Status::failed_precondition(format!(
                    "actor is {other:?} and cannot be reverted"
                )));
            }
        }
        if let Some(rt) = s.rt.get_mut(&k) {
            // Back to the last durable snapshot: what was written since, and
            // a snapshot that is still only on the node, are lost.
            rt.snaps.retain(|x| x.durable);
            for x in &mut rt.snaps {
                x.locality.clear();
            }
            rt.worker = None;
            rt.dead = None;
            rt.files = Files::new();
        }
        let actor = s.actors.get_mut(&k).expect("read above");
        set_state(actor, ate::ActorState::Suspended);
        bump(&mut actor.metadata, at);
        sync_status(&mut s, &k);
        Ok(Response::new(ate::RevertActorResponse {
            actor: s.actors.get(&k).cloned(),
        }))
    }

    async fn delete_actor(
        &self,
        request: Request<ate::DeleteActorRequest>,
    ) -> Result<Response<ate::Actor>, Status> {
        self.enter("DeleteActor", &request).await?;
        let k = reference(&request.get_ref().actor)?;
        let mut s = self.lock();
        let actor = s.actors.remove(&k).ok_or_else(|| not_found("actor", &k))?;
        s.rt.remove(&k);
        s.egress.remove(&k);
        Ok(Response::new(actor))
    }

    async fn get_actor_egress_policy(
        &self,
        request: Request<ate::GetActorEgressPolicyRequest>,
    ) -> Result<Response<ate::EgressPolicy>, Status> {
        self.enter("GetActorEgressPolicy", &request).await?;
        let r = request.get_ref();
        let k = reference(&r.actor)?;
        check_policy_name(&r.name)?;
        let s = self.lock();
        s.egress
            .get(&k)
            .cloned()
            .map(Response::new)
            .ok_or_else(|| not_found("egress policy of actor", &k))
    }

    async fn create_actor_egress_policy(
        &self,
        request: Request<ate::CreateActorEgressPolicyRequest>,
    ) -> Result<Response<ate::EgressPolicy>, Status> {
        self.enter("CreateActorEgressPolicy", &request).await?;
        let r = request.into_inner();
        let k = reference(&r.actor)?;
        let mut policy = r
            .egress_policy
            .ok_or_else(|| Status::invalid_argument("a policy is required"))?;
        let (atespace, name) = named(&policy.metadata)?;
        check_policy_name(&name)?;
        if atespace != k.0 {
            return Err(Status::invalid_argument(
                "the policy's atespace must match the actor's",
            ));
        }
        let mut s = self.lock();
        if !s.actors.contains_key(&k) {
            return Err(not_found("actor", &k));
        }
        if s.egress.contains_key(&k) {
            return Err(Status::already_exists(format!(
                "actor {}/{} has an egress policy already",
                k.0, k.1
            )));
        }
        let uid = Self::new_uid(&mut s);
        let at = now(&s);
        born(&mut policy.metadata, uid, at);
        s.egress.insert(k, policy.clone());
        Ok(Response::new(policy))
    }

    async fn update_actor_egress_policy(
        &self,
        request: Request<ate::UpdateActorEgressPolicyRequest>,
    ) -> Result<Response<ate::EgressPolicy>, Status> {
        self.enter("UpdateActorEgressPolicy", &request).await?;
        let r = request.into_inner();
        let k = reference(&r.actor)?;
        let wanted = r
            .egress_policy
            .ok_or_else(|| Status::invalid_argument("a policy is required"))?;
        let (_, name) = named(&wanted.metadata)?;
        check_policy_name(&name)?;
        let mut s = self.lock();
        let at = now(&s);
        let current = s
            .egress
            .get_mut(&k)
            .ok_or_else(|| not_found("egress policy of actor", &k))?;
        let held = current.metadata.clone().unwrap_or_default();
        let given = wanted.metadata.clone().unwrap_or_default();
        if given.uid != held.uid || given.version != held.version {
            return Err(Status::aborted(format!(
                "the policy changed: it is at version {}",
                held.version
            )));
        }
        current.rules = wanted.rules;
        bump(&mut current.metadata, at);
        Ok(Response::new(current.clone()))
    }

    async fn delete_actor_egress_policy(
        &self,
        request: Request<ate::DeleteActorEgressPolicyRequest>,
    ) -> Result<Response<ate::EgressPolicy>, Status> {
        self.enter("DeleteActorEgressPolicy", &request).await?;
        let r = request.get_ref();
        let k = reference(&r.actor)?;
        check_policy_name(&r.name)?;
        let mut s = self.lock();
        s.egress
            .remove(&k)
            .map(Response::new)
            .ok_or_else(|| not_found("egress policy of actor", &k))
    }

    async fn list_workers(
        &self,
        request: Request<ate::ListWorkersRequest>,
    ) -> Result<Response<ate::ListWorkersResponse>, Status> {
        self.enter("ListWorkers", &request).await?;
        let s = self.lock();
        let all: Vec<ate::Worker> = s.workers.iter().map(|w| listed(&s, w)).collect();
        let (workers, next_page_token) = page(&all, &request.get_ref().options, s.page_size);
        Ok(Response::new(ate::ListWorkersResponse {
            workers,
            next_page_token,
        }))
    }

    async fn list_actors(
        &self,
        request: Request<ate::ListActorsRequest>,
    ) -> Result<Response<ate::ListActorsResponse>, Status> {
        self.enter("ListActors", &request).await?;
        let r = request.get_ref();
        let s = self.lock();
        let all: Vec<ate::Actor> = s
            .actors
            .iter()
            .filter(|((a, _), _)| r.atespace.is_empty() || *a == r.atespace)
            .map(|(_, v)| v.clone())
            .collect();
        let (actors, next_page_token) = page(&all, &r.options, s.page_size);
        Ok(Response::new(ate::ListActorsResponse {
            actors,
            next_page_token,
        }))
    }

    async fn create_actor_template(
        &self,
        request: Request<ate::CreateActorTemplateRequest>,
    ) -> Result<Response<ate::ActorTemplate>, Status> {
        self.enter("CreateActorTemplate", &request).await?;
        let mut template = request
            .into_inner()
            .actor_template
            .ok_or_else(|| Status::invalid_argument("a template is required"))?;
        check_template(&template)?;
        let k = named(&template.metadata)?;
        let mut s = self.lock();
        if s.templates.contains_key(&k) {
            return Err(Status::already_exists(format!(
                "template {}/{} already exists",
                k.0, k.1
            )));
        }
        let uid = Self::new_uid(&mut s);
        let at = now(&s);
        born(&mut template.metadata, uid, at);
        template.status = None;
        s.templates.insert(k, template.clone());
        Ok(Response::new(template))
    }

    async fn get_actor_template(
        &self,
        request: Request<ate::GetActorTemplateRequest>,
    ) -> Result<Response<ate::ActorTemplate>, Status> {
        self.enter("GetActorTemplate", &request).await?;
        let k = reference(&request.get_ref().actor_template)?;
        let s = self.lock();
        s.templates
            .get(&k)
            .cloned()
            .map(Response::new)
            .ok_or_else(|| not_found("template", &k))
    }

    async fn list_actor_templates(
        &self,
        request: Request<ate::ListActorTemplatesRequest>,
    ) -> Result<Response<ate::ListActorTemplatesResponse>, Status> {
        self.enter("ListActorTemplates", &request).await?;
        let r = request.get_ref();
        let s = self.lock();
        let all: Vec<ate::ActorTemplate> = s
            .templates
            .iter()
            .filter(|((a, _), _)| r.atespace.is_empty() || *a == r.atespace)
            .map(|(_, v)| v.clone())
            .collect();
        let (actor_templates, next_page_token) = page(&all, &r.options, s.page_size);
        Ok(Response::new(ate::ListActorTemplatesResponse {
            actor_templates,
            next_page_token,
        }))
    }

    async fn delete_actor_template(
        &self,
        request: Request<ate::DeleteActorTemplateRequest>,
    ) -> Result<Response<ate::ActorTemplate>, Status> {
        self.enter("DeleteActorTemplate", &request).await?;
        let k = reference(&request.get_ref().actor_template)?;
        let mut s = self.lock();
        if s.actors
            .iter()
            .any(|((a, _), actor)| *a == k.0 && actor.template() == k.1)
        {
            return Err(Status::failed_precondition(format!(
                "template {}/{} has actors",
                k.0, k.1
            )));
        }
        s.templates
            .remove(&k)
            .map(Response::new)
            .ok_or_else(|| not_found("template", &k))
    }

    async fn get_global_access_policy(
        &self,
        request: Request<ate::GetGlobalAccessPolicyRequest>,
    ) -> Result<Response<ate::AccessPolicy>, Status> {
        self.enter("GetGlobalAccessPolicy", &request).await?;
        self.lock()
            .global_policy
            .clone()
            .map(Response::new)
            .ok_or_else(|| Status::not_found("the global access policy does not exist"))
    }

    async fn get_atespace_access_policy(
        &self,
        request: Request<ate::GetAtespaceAccessPolicyRequest>,
    ) -> Result<Response<ate::AccessPolicy>, Status> {
        self.enter("GetAtespaceAccessPolicy", &request).await?;
        let r = request.get_ref();
        let atespace = r
            .atespace
            .as_ref()
            .map(|a| a.name.clone())
            .ok_or_else(|| Status::invalid_argument("an atespace is required"))?;
        check_policy_name(&r.name)?;
        self.lock()
            .policies
            .get(&atespace)
            .cloned()
            .map(Response::new)
            .ok_or_else(|| Status::not_found(format!("atespace {atespace} has no access policy")))
    }

    unimplemented_methods! {
        create_tag(ate::CreateTagRequest) -> ate::Tag;
        get_tag(ate::GetTagRequest) -> ate::Tag;
        list_tags(ate::ListTagsRequest) -> ate::ListTagsResponse;
        update_tag(ate::UpdateTagRequest) -> ate::Tag;
        delete_tag(ate::DeleteTagRequest) -> ate::Tag;
        mint_actor_jwt(ate::MintActorJwtRequest) -> ate::MintActorJwtResponse;
        get_worker(ate::GetWorkerRequest) -> ate::Worker;
        create_worker(ate::CreateWorkerRequest) -> ate::Worker;
        update_worker(ate::UpdateWorkerRequest) -> ate::Worker;
        delete_worker(ate::DeleteWorkerRequest) -> ate::Worker;
        drain_worker(ate::DrainWorkerRequest) -> ate::DrainWorkerResponse;
        mark_worker_available(ate::MarkWorkerAvailableRequest) -> ate::MarkWorkerAvailableResponse;
        mark_worker_unavailable(ate::MarkWorkerUnavailableRequest) -> ate::MarkWorkerUnavailableResponse;
        list_worker_actor_assignments(ate::ListWorkerActorAssignmentsRequest) -> ate::ListWorkerActorAssignmentsResponse;
        create_atespace(ate::CreateAtespaceRequest) -> ate::Atespace;
        get_atespace(ate::GetAtespaceRequest) -> ate::Atespace;
        list_atespaces(ate::ListAtespacesRequest) -> ate::ListAtespacesResponse;
        delete_atespace(ate::DeleteAtespaceRequest) -> ate::Atespace;
        create_global_access_policy(ate::CreateGlobalAccessPolicyRequest) -> ate::AccessPolicy;
        update_global_access_policy(ate::UpdateGlobalAccessPolicyRequest) -> ate::AccessPolicy;
        create_atespace_access_policy(ate::CreateAtespaceAccessPolicyRequest) -> ate::AccessPolicy;
        update_atespace_access_policy(ate::UpdateAtespaceAccessPolicyRequest) -> ate::AccessPolicy;
        delete_atespace_access_policy(ate::DeleteAtespaceAccessPolicyRequest) -> ate::AccessPolicy;
    }
}

fn check_policy_name(name: &str) -> Result<(), Status> {
    if name == crate::control::EGRESS_POLICY {
        Ok(())
    } else {
        Err(Status::invalid_argument("the name must be \"default\""))
    }
}

#[cfg(test)]
mod tests;
