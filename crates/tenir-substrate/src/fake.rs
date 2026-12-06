// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An in-process fake of Substrate's control API: a tonic server over the
//! generated `Control` service, with its objects in memory. It is for the
//! tests of this crate's client and of the crates that use it, behind the
//! feature `fake`.
//!
//! It keeps what the session driver relies on and checks what Substrate
//! checks of it, as the cluster checks found it (`docs/aegis/work/…/20-cluster-checks.md`):
//!
//! - a template needs an image pinned by digest, limits, and volume mounts
//!   that name declared volumes (C1, section 2 of the spec);
//! - a new actor is `SUSPENDED`; a synchronous suspend of an actor whose
//!   template has no durable directory fails and leaves it `CRASHED` (C1);
//! - an actor is pointed at another template only while `SUSPENDED`, and only
//!   when the volumes and the volume mounts are the same (C8);
//! - updates carry the uid and version they read, and a stale one is
//!   `ABORTED`;
//! - an egress policy belongs to an actor, is named `default`, and goes with
//!   the actor.
//!
//! Tests set what goes wrong: [`Fake::fail`] makes the next calls of a method
//! answer with a status, [`Fake::delay`] makes a method slow, and
//! [`Fake::set_state`] crashes an actor. What was called, and with which
//! token, is read back with [`Fake::calls`] and [`Fake::tokens`].

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tonic::transport::server::TcpIncoming;
use tonic::transport::{Identity, Server, ServerTlsConfig};
use tonic::{Code, Request, Response, Status};

use crate::control::{ActorExt, ate};
use ate::control_server::{Control as Service, ControlServer};

type Key = (String, String);

struct Fault {
    method: String,
    code: Code,
    message: String,
    left: u32,
}

#[derive(Default)]
struct State {
    templates: BTreeMap<Key, ate::ActorTemplate>,
    actors: BTreeMap<Key, ate::Actor>,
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

fn bump(m: &mut Option<ate::ResourceMetadata>) {
    if let Some(m) = m {
        m.version += 1;
    }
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

    pub fn set_state(&self, atespace: &str, name: &str, state: ate::ActorState) {
        let mut s = self.lock();
        if let Some(actor) = s.actors.get_mut(&key(atespace, name)) {
            set_state(actor, state);
            if state == ate::ActorState::Crashed {
                actor
                    .status
                    .get_or_insert_with(ate::ActorStatus::default)
                    .crash = Some(ate::ActorCrash {
                    message: "the sandbox was killed".into(),
                    crash_time: None,
                });
            }
        }
    }

    pub fn add_worker(&self, name: &str, state: ate::WorkerState) {
        self.lock().workers.push(ate::Worker {
            metadata: metadata("", name),
            status: Some(ate::WorkerStatus {
                state: state as i32,
                ..ate::WorkerStatus::default()
            }),
            ..ate::Worker::default()
        });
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
        let m = actor.metadata.get_or_insert_with(Default::default);
        m.uid = uid;
        m.version = 1;
        actor.status = None;
        set_state(&mut actor, ate::ActorState::Suspended);
        s.actors.insert(k, actor.clone());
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
                    "actor must be ACTOR_STATE_SUSPENDED to change its actor template",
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
                    "volume mounts of the container differ between the current and the new actor template; volume mounts must be identical",
                ));
            }
        }
        let actor = s.actors.get_mut(&k).expect("read above");
        actor.actor_template = wanted.actor_template;
        bump(&mut actor.metadata);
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
        let template = {
            let actor = s.actors.get(&k).ok_or_else(|| not_found("actor", &k))?;
            s.templates
                .get(&key(&k.0, actor.template()))
                .cloned()
                .unwrap_or_default()
        };
        let actor = s.actors.get_mut(&k).expect("read above");
        match state_of(actor) {
            ate::ActorState::Suspended => {}
            ate::ActorState::Running => {
                let volumes = template
                    .snapshot_config
                    .as_ref()
                    .is_none_or(|c| c.preferred_fidelity == ate::SnapshotFidelity::Volumes as i32);
                if volumes && !has_durable_dir(&template) {
                    set_state(actor, ate::ActorState::Crashed);
                    return Err(Status::internal(
                        "worker CheckpointWorkload: no durable-dir volumes found",
                    ));
                }
                set_state(actor, ate::ActorState::Suspended);
                bump(&mut actor.metadata);
            }
            other => {
                return Err(Status::failed_precondition(format!(
                    "actor is {other:?} and cannot be suspended"
                )));
            }
        }
        Ok(Response::new(ate::SuspendActorResponse {
            actor: Some(actor.clone()),
        }))
    }

    async fn resume_actor(
        &self,
        request: Request<ate::ResumeActorRequest>,
    ) -> Result<Response<ate::ResumeActorResponse>, Status> {
        self.enter("ResumeActor", &request).await?;
        let k = reference(&request.get_ref().actor)?;
        let mut s = self.lock();
        let actor = s.actors.get_mut(&k).ok_or_else(|| not_found("actor", &k))?;
        let resumed = match state_of(actor) {
            ate::ActorState::Suspended => {
                set_state(actor, ate::ActorState::Running);
                bump(&mut actor.metadata);
                true
            }
            ate::ActorState::Running => false,
            other => {
                return Err(Status::failed_precondition(format!(
                    "actor is {other:?} and cannot be resumed"
                )));
            }
        };
        Ok(Response::new(ate::ResumeActorResponse {
            actor: Some(actor.clone()),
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
        let actor = s.actors.get_mut(&k).ok_or_else(|| not_found("actor", &k))?;
        match state_of(actor) {
            ate::ActorState::Crashed | ate::ActorState::Running => {
                set_state(actor, ate::ActorState::Suspended);
                bump(&mut actor.metadata);
            }
            ate::ActorState::Suspended => {}
            other => {
                return Err(Status::failed_precondition(format!(
                    "actor is {other:?} and cannot be reverted"
                )));
            }
        }
        Ok(Response::new(ate::RevertActorResponse {
            actor: Some(actor.clone()),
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
        let m = policy.metadata.get_or_insert_with(Default::default);
        m.uid = uid;
        m.version = 1;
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
        bump(&mut current.metadata);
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
        let (workers, next_page_token) = page(&s.workers, &request.get_ref().options, s.page_size);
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
        let m = template.metadata.get_or_insert_with(Default::default);
        m.uid = uid;
        m.version = 1;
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
