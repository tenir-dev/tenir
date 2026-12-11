// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A client of Agent Substrate's control API (`ateapi.proto` v1.0.1, the
//! service `substrate.ateapi.v1.Control`), for the session driver and, later,
//! the keeper's read-only checks.
//!
//! - **Transport.** TLS to `api.<substrate namespace>.svc:443`, verified
//!   against Substrate's `servicedns` trust bundle with that server name,
//!   which is what the API's serving certificate carries (check C9). The
//!   bundle is read when the client is made, to refuse one that cannot be
//!   read, and **again for every new connection** (S7): after Substrate's
//!   CA rotates, the next reconnect verifies against the bundle as it is
//!   then, with no restart. A connection that works is kept whatever the
//!   file becomes, so a bundle half written, or one that drops the CA the
//!   server still uses, does not stop the calls that go through it. The
//!   channel connects on its first call and again after a break, and HTTP/2
//!   keep-alive finds a connection that died silently.
//! - **Identity.** A projected service account token for the API's audience,
//!   sent as `authorization: Bearer`. The file is read again on every call,
//!   because the kubelet rotates it.
//! - **Retries, a choice for each call ([`Repeat`]).** `ABORTED`, which
//!   Substrate returns when another write lands first ("retry", in the
//!   proto), is retried on every call: the write did not land. `UNAVAILABLE`
//!   may come after Substrate acted (a synchronous suspend on a worker that
//!   got `SIGTERM` answers it and leaves the actor `SUSPENDING`, C6), so it
//!   is retried only for a call that is safe to repeat: the reads, and the
//!   writes that a repeat cannot take further (a named create, which a
//!   repeat finds `ALREADY_EXISTS`; a full replacement of an actor's template
//!   or egress rules, read and written again with the same content; a
//!   delete with the uid that was read, which a repeat finds `NOT_FOUND`, or
//!   finds a later object under the same name and leaves it alone).
//!   `SuspendActor`, `ResumeActor` and `RevertActor` are not: each repeat
//!   meets the state the first one left, and a revert's repeat could revert
//!   a suspended actor that still holds a node-local snapshot. Nothing else is
//!   retried: a timed out call may have changed something, and the caller
//!   decides what to do about it.
//! - **A guard on writes ([`Guard`]).** A client made with
//!   [`Control::guarded`] asks its guard before every attempt of a write,
//!   the repeats included, and gives up a write in flight the moment the
//!   guard says writes must stop. The session driver's guard is its lease
//!   (design 19.9). Reads are never guarded. A write given up in flight
//!   ends in [`Error::Lapsed`]: the client drops the call, which resets its
//!   HTTP/2 stream, but **a call Substrate already received may still be
//!   carried out**. Substrate sees the reset as a cancelled request; whether
//!   it stops or finishes the work is its own (a synchronous suspend whose
//!   snapshot is on its way may still finish, or leave the actor
//!   `SUSPENDING`). Whoever acts next reads what the call left.
//! - **Timeouts.** Substrate's blocking calls are slow by design.
//!   `ResumeActor` returns when the wakeup probe has answered, 8 s and more
//!   at a small CPU limit (C1, C9), and a synchronous `SuspendActor` waits
//!   for the snapshot to reach object storage, about a second for 100 MB
//!   (C5). Each call class has its own limit ([`Limits`]), none of them
//!   unbounded.
//!
//! The calls take and return the generated messages ([`ate`]), with the
//! names and uids that Substrate's preconditions need filled in. Anything
//! that decides what to put in them is the caller's.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use tonic::metadata::MetadataValue;
use tonic::service::Interceptor;
use tonic::service::interceptor::InterceptedService;
use tonic::transport::{Channel, Endpoint, Uri};
use tonic::{Code, Request, Status};

pub use crate::pb::substrate::ateapi::v1 as ate;
use ate::control_client::ControlClient;

/// The one egress policy that an actor has is named `default`.
pub const EGRESS_POLICY: &str = "default";

/// The global access policy and an atespace's are singletons named
/// `default`: Agent Substrate v1.0.1's API refuses a read of either with any
/// other name, an empty one included (`name: Required value`), and the
/// access Job that Tenir renders writes them under that name
/// (`packs/agent-substrate/templates/access-policy.yaml`).
pub const ACCESS_POLICY: &str = "default";

/// What went wrong with a call. The variants are the answers that callers
/// act on; the text says which call, and carries Substrate's own message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    AlreadyExists(String),
    /// The caller's token names a principal that lacks the right.
    #[error("{0}")]
    PermissionDenied(String),
    /// No token, or one that the API does not accept.
    #[error("{0}")]
    Unauthenticated(String),
    /// The object is not in a state for the call, such as a template change
    /// of an actor that runs.
    #[error("{0}")]
    FailedPrecondition(String),
    /// Another write landed first. Retried.
    #[error("{0}")]
    Aborted(String),
    #[error("{0}")]
    Invalid(String),
    /// The API cannot be reached, or says it is not ready. Retried.
    #[error("{0}")]
    Unavailable(String),
    #[error("{call}: no answer within {} s", .limit.as_secs_f64())]
    Timeout { call: &'static str, limit: Duration },
    #[error("{call}: {code:?}: {message}")]
    Other {
        call: &'static str,
        code: Code,
        message: String,
    },
    /// The client could not be made: an unreadable trust bundle, a bad
    /// address.
    #[error("{0}")]
    Setup(String),
    /// The client's [`Guard`] stopped a write: before it was sent, before a
    /// repeat, or while it was in flight. A write given up in flight may
    /// still have been carried out.
    #[error("{call}: {why}")]
    Lapsed { call: &'static str, why: String },
}

impl Error {
    fn from_status(call: &'static str, status: Status) -> Self {
        let message = format!("{call}: {}", described(&status));
        match status.code() {
            Code::NotFound => Error::NotFound(message),
            Code::AlreadyExists => Error::AlreadyExists(message),
            Code::PermissionDenied => Error::PermissionDenied(message),
            Code::Unauthenticated => Error::Unauthenticated(message),
            Code::FailedPrecondition => Error::FailedPrecondition(message),
            Code::Aborted => Error::Aborted(message),
            Code::InvalidArgument => Error::Invalid(message),
            Code::Unavailable => Error::Unavailable(message),
            code => Error::Other {
                call,
                code,
                message: described(&status),
            },
        }
    }

    /// Whether a call that is safe to repeat may be made again: what
    /// Substrate marks retryable.
    pub fn is_retryable(&self) -> bool {
        self.is_retryable_for(Repeat::Safe)
    }

    /// Whether a call of the kind `repeat` may be made again after this
    /// error: `ABORTED` always, `UNAVAILABLE` only when the call is safe to
    /// repeat.
    pub fn is_retryable_for(&self, repeat: Repeat) -> bool {
        match self {
            Error::Aborted(_) => true,
            Error::Unavailable(_) => repeat == Repeat::Safe,
            _ => false,
        }
    }
}

/// A status's message with the chain of what caused it: a connection that
/// failed is `transport error` to tonic, and only its source says why (suite
/// run 48752027952: the session driver logged `transport error` alone).
fn described(status: &Status) -> String {
    let mut text = status.message().to_owned();
    let mut cause = std::error::Error::source(status);
    while let Some(error) = cause {
        let said = error.to_string();
        if !text.ends_with(&said) {
            text.push_str(": ");
            text.push_str(&said);
        }
        cause = error.source();
    }
    text
}

/// Whether a call may be made again after an answer that can come after
/// Substrate acted (`UNAVAILABLE`). Each call of [`Control`] has its own, and
/// [`repeat_of`] says which.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repeat {
    /// A read, or a write that a repeat cannot take further: retried on
    /// `ABORTED` and `UNAVAILABLE`.
    Safe,
    /// A call whose repeat meets the state the first one left (`SuspendActor`,
    /// `ResumeActor`, `RevertActor`): retried on `ABORTED` only, which the
    /// proto asks for and which means the write did not land.
    Once,
}

/// Whether the call named `call` (the proto's name, such as `"RevertActor"`)
/// is safe to repeat after `UNAVAILABLE`, and why:
///
/// | Call | Repeat | Why |
/// | --- | --- | --- |
/// | `Get…`, `List…` | safe | a read |
/// | `CreateActorTemplate`, `CreateActor`, `CreateActorEgressPolicy` | safe | named: a repeat after a lost answer finds `ALREADY_EXISTS`, which the caller reads as made |
/// | `UpdateActor`, `UpdateActorEgressPolicy` | safe | the client reads the object and writes the same content again, with the uid and version it read |
/// | `DeleteActor`, `DeleteActorEgressPolicy` | safe | with the uid that was read (`DeleteOptions.uid`): a repeat after a lost answer finds `NOT_FOUND`, which the caller reads as gone, or a later object under the same name, which the uid leaves alone |
/// | `DeleteActorTemplate` | safe | a template never changes, so a later one under the same name is the same; a repeat finds `NOT_FOUND` |
/// | `SuspendActor` | once | after `SIGTERM` the first call answers `UNAVAILABLE` and leaves the actor `SUSPENDING` (C6); the proto calls a suspend of a `SUSPENDED` actor a success, but not of one in between |
/// | `ResumeActor` | once | with no worker room the answer is `UNAVAILABLE` (the router's 503, C10): a retry only waits again, and a repeat meets `RESUMING` |
/// | `RevertActor` | once | the proto reverts a crashed or running actor, and a suspended one only while it holds a node-local snapshot: a repeat after a lost answer meets the `SUSPENDED` actor the first left, refused when the first cleared that snapshot, and reverted again, losing work, if one was left |
pub fn repeat_of(call: &str) -> Repeat {
    match call {
        "SuspendActor" | "ResumeActor" | "RevertActor" => Repeat::Once,
        _ => Repeat::Safe,
    }
}

/// Whether a call only reads: a read is never guarded.
fn is_read(call: &str) -> bool {
    call.starts_with("Get") || call.starts_with("List")
}

/// What a client asks before each write it sends, the repeats included, and
/// watches while the write is in flight: for the session driver, whether this
/// replica still holds its lease (design 19.9).
pub trait Guard: Send + Sync {
    /// `Ok` while writes may be sent, else why not.
    fn check(&self) -> Result<(), String>;

    /// Ends when writes may no longer be sent; at once if they may not now.
    fn lapsed(&self) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// How long each class of call may take. Every call has a limit, so that a
/// server that never answers ends in an error, not a driver that waits for
/// ever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Reaching the API.
    pub connect: Duration,
    /// Reads, creates, deletes, updates and an asynchronous suspend: the API
    /// answers these at once (`CreateActor`: 30 to 130 ms, C11).
    pub call: Duration,
    /// `ResumeActor`, which returns when the wakeup probe has answered. The
    /// template's probe waits 30 s, so this is twice that.
    pub resume: Duration,
    /// A synchronous `SuspendActor`, which returns when the snapshot is in
    /// object storage.
    pub suspend: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            call: Duration::from_secs(30),
            resume: Duration::from_secs(60),
            suspend: Duration::from_secs(120),
        }
    }
}

/// How a retryable error is retried: up to `attempts` calls in all, with a
/// wait that doubles from `first` to at most `longest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retry {
    pub attempts: u32,
    pub first: Duration,
    pub longest: Duration,
}

impl Default for Retry {
    fn default() -> Self {
        Self {
            attempts: 4,
            first: Duration::from_millis(200),
            longest: Duration::from_secs(2),
        }
    }
}

impl Retry {
    /// The wait before the call that follows attempt number `attempt`
    /// (counted from 1).
    pub fn wait(&self, attempt: u32) -> Duration {
        let doubled = self.first.saturating_mul(
            1u32.checked_shl(attempt.saturating_sub(1))
                .unwrap_or(u32::MAX),
        );
        doubled.min(self.longest)
    }
}

/// How to verify the API's serving certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tls {
    /// Substrate's `servicedns` trust bundle, as a pod mounts it.
    pub ca_file: PathBuf,
    /// The name the certificate carries, whatever address is dialled.
    pub server_name: String,
}

/// Where the API is and how to sign in to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// `https://api.ate-system.svc:443`.
    pub uri: String,
    /// `None` for a plain `http://` address, as in the tests.
    pub tls: Option<Tls>,
    /// The projected service account token, read again on every call.
    pub token_file: Option<PathBuf>,
    pub limits: Limits,
    pub retry: Retry,
}

impl Config {
    /// As a pod of Tenir mounts them: the keeper's and the session driver's
    /// Deployments project the token for the audience `api.<namespace>.svc`
    /// at `/var/run/secrets/ateapi/token` and the trust bundle at
    /// `/run/servicedns-ca/trust-bundle.pem`.
    pub fn in_cluster(substrate_namespace: &str) -> Self {
        let host = format!("api.{substrate_namespace}.svc");
        Self {
            uri: format!("https://{host}:443"),
            tls: Some(Tls {
                ca_file: "/run/servicedns-ca/trust-bundle.pem".into(),
                server_name: host,
            }),
            token_file: Some("/var/run/secrets/ateapi/token".into()),
            limits: Limits::default(),
            retry: Retry::default(),
        }
    }
}

/// Makes each new connection to the API: TCP, then TLS verified against the
/// trust bundle as its file is at that moment, read again for every
/// connection, with the server name the certificate carries (S7).
#[derive(Clone)]
struct Bundled {
    ca_file: Arc<PathBuf>,
    server_name: rustls::pki_types::ServerName<'static>,
}

impl Bundled {
    /// Refuses a bundle that cannot be read now, or a bad server name.
    fn new(tls: &Tls) -> Result<Self, String> {
        let server_name = rustls::pki_types::ServerName::try_from(tls.server_name.clone())
            .map_err(|e| format!("the server name {:?}: {e}", tls.server_name))?;
        let bundled = Self {
            ca_file: Arc::new(tls.ca_file.clone()),
            server_name,
        };
        bundled.client_config()?;
        Ok(bundled)
    }

    /// The TLS settings from the bundle as it is now.
    fn client_config(&self) -> Result<rustls::ClientConfig, String> {
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject as _;

        let file = self.ca_file.display();
        let pem = std::fs::read(self.ca_file.as_path())
            .map_err(|e| format!("reading the trust bundle {file}: {e}"))?;
        let mut roots = rustls::RootCertStore::empty();
        for cert in CertificateDer::pem_slice_iter(&pem) {
            let cert = cert.map_err(|e| format!("the trust bundle {file}: {e}"))?;
            roots
                .add(cert)
                .map_err(|e| format!("the trust bundle {file}: {e}"))?;
        }
        if roots.is_empty() {
            return Err(format!("the trust bundle {file} holds no certificate"));
        }
        // rustls 0.23.48 deprecates ring for its lack of post-quantum key
        // exchange; Tenir keeps ring, as tonic's `tls-ring` did here.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"h2".to_vec()];
        Ok(config)
    }
}

type Tls12 = hyper_util::rt::TokioIo<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>;
type BoxError = Box<dyn std::error::Error + Send + Sync>;

impl tower::Service<Uri> for Bundled {
    type Response = Tls12;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<Tls12, BoxError>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, dial: Uri) -> Self::Future {
        let this = self.clone();
        Box::pin(async move {
            let host = dial
                .host()
                .ok_or("the address names no host")?
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_owned();
            let port = dial.port_u16().unwrap_or(443);
            let config = this.client_config()?;
            let tcp = tokio::net::TcpStream::connect((host.as_str(), port)).await?;
            tcp.set_nodelay(true)?;
            let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
                .connect(this.server_name.clone(), tcp)
                .await?;
            Ok(hyper_util::rt::TokioIo::new(tls))
        })
    }
}

/// Puts the token in every call, reading its file each time.
#[derive(Clone)]
struct Bearer(Option<Arc<PathBuf>>);

impl Interceptor for Bearer {
    fn call(&mut self, mut request: Request<()>) -> Result<Request<()>, Status> {
        let Some(file) = &self.0 else {
            return Ok(request);
        };
        // A failed read is retried: the kubelet replaces the file while it
        // rotates the token.
        let token = std::fs::read_to_string(file.as_path()).map_err(|e| {
            Status::unavailable(format!("reading the token file {}: {e}", file.display()))
        })?;
        let token = token.trim();
        let value = if token.is_empty() {
            None
        } else {
            format!("Bearer {token}").parse::<MetadataValue<_>>().ok()
        };
        let value = value.ok_or_else(|| {
            Status::unavailable(format!(
                "the token file {} does not hold a token",
                file.display()
            ))
        })?;
        request.metadata_mut().insert("authorization", value);
        Ok(request)
    }
}

type Inner = ControlClient<InterceptedService<Channel, Bearer>>;

/// The client. It is cheap to clone, and clones share the connection.
#[derive(Clone)]
pub struct Control {
    client: Inner,
    limits: Limits,
    retry: Retry,
    guard: Option<Arc<dyn Guard>>,
}

/// How a suspend persists the snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Durability {
    /// Returns once the snapshot is in object storage, the only recovery
    /// point that a crash goes back to. It cuts a request in flight (C5).
    Synchronous,
    /// Returns once the snapshot is on the node. The upload takes minutes.
    Asynchronous,
}

/// What a resume did.
#[derive(Debug, Clone, PartialEq)]
pub struct Resumed {
    pub actor: ate::Actor,
    /// False when the actor was running already.
    pub resumed: bool,
}

/// The reference that names an object in an atespace.
pub fn object(atespace: &str, name: &str) -> ate::ObjectRef {
    ate::ObjectRef {
        atespace: atespace.to_owned(),
        name: name.to_owned(),
    }
}

/// What the callers read off an actor.
pub trait ActorExt {
    fn atespace(&self) -> &str;
    fn name(&self) -> &str;
    /// The name of the template it runs, in its own atespace.
    fn template(&self) -> &str;
    fn state(&self) -> ate::ActorState;
    /// Substrate's message for a crash.
    fn crash_message(&self) -> Option<&str>;
    /// The uid Substrate gave it: a later actor under the same name has
    /// another.
    fn uid(&self) -> &str;
}

impl ActorExt for ate::Actor {
    fn atespace(&self) -> &str {
        self.metadata.as_ref().map_or("", |m| m.atespace.as_str())
    }

    fn name(&self) -> &str {
        self.metadata.as_ref().map_or("", |m| m.name.as_str())
    }

    fn template(&self) -> &str {
        self.actor_template.as_ref().map_or("", |t| t.name.as_str())
    }

    fn state(&self) -> ate::ActorState {
        self.status
            .as_ref()
            .and_then(|s| ate::ActorState::try_from(s.state).ok())
            .unwrap_or(ate::ActorState::Unspecified)
    }

    fn crash_message(&self) -> Option<&str> {
        self.status
            .as_ref()
            .and_then(|s| s.crash.as_ref())
            .map(|c| c.message.as_str())
    }

    fn uid(&self) -> &str {
        self.metadata.as_ref().map_or("", |m| m.uid.as_str())
    }
}

impl Control {
    /// Makes the client. It must run inside a Tokio runtime. The first call
    /// connects.
    pub async fn connect(config: &Config) -> Result<Self, Error> {
        let setup = |what: String| Error::Setup(format!("{}: {what}", config.uri));
        let tune = |endpoint: Endpoint| {
            endpoint
                .connect_timeout(config.limits.connect)
                .tcp_keepalive(Some(Duration::from_secs(30)))
                .http2_keep_alive_interval(Duration::from_secs(20))
                .keep_alive_timeout(Duration::from_secs(10))
                .keep_alive_while_idle(true)
        };
        let channel = match &config.tls {
            None => {
                tune(Endpoint::from_shared(config.uri.clone()).map_err(|e| setup(e.to_string()))?)
                    .connect_lazy()
            }
            Some(tls) => {
                let connector = Bundled::new(tls).map_err(setup)?;
                // The connector makes the TLS connection itself, so the
                // channel is told a plain address to dial, and the origin
                // its requests name.
                let origin: Uri = config.uri.parse().map_err(|e| setup(format!("{e}")))?;
                let dial = format!(
                    "http://{}",
                    origin
                        .authority()
                        .map(|a| a.as_str())
                        .ok_or_else(|| setup("the address names no host".into()))?
                );
                tune(Endpoint::from_shared(dial).map_err(|e| setup(e.to_string()))?)
                    .origin(origin)
                    .connect_with_connector_lazy(connector)
            }
        };
        let bearer = Bearer(config.token_file.clone().map(Arc::new));
        Ok(Self {
            client: ControlClient::with_interceptor(channel, bearer),
            limits: config.limits,
            retry: config.retry,
            guard: None,
        })
    }

    /// The same client, sharing its connection, whose writes ask `guard`
    /// first, before each repeat too, and are given up in flight when it
    /// lapses.
    pub fn guarded(&self, guard: Arc<dyn Guard>) -> Self {
        Self {
            guard: Some(guard),
            ..self.clone()
        }
    }

    /// The guard's word before a write: `Ok` when there is no guard or it
    /// lets the write go.
    fn may_write(&self, call: &'static str) -> Result<Option<&dyn Guard>, Error> {
        match self.guard.as_deref() {
            Some(guard) if !is_read(call) => match guard.check() {
                Ok(()) => Ok(Some(guard)),
                Err(why) => Err(Error::Lapsed { call, why }),
            },
            _ => Ok(None),
        }
    }

    /// One call, retried while its answer is retryable for that call
    /// ([`repeat_of`]), and ended by `limit` for each attempt. A write asks
    /// the guard, when the client has one, before each attempt, and is given
    /// up when the guard lapses while it is in flight or waits to repeat.
    async fn call<T, F, Fut>(&self, call: &'static str, limit: Duration, f: F) -> Result<T, Error>
    where
        F: Fn(Inner) -> Fut,
        Fut: Future<Output = Result<tonic::Response<T>, Status>>,
    {
        let given_up = || {
            Error::Lapsed {
            call,
            why: "given up in flight: writes stopped while it was sent or waited to repeat, and Agent Substrate may still carry out what it received".into(),
        }
        };
        let mut attempt = 0;
        loop {
            attempt += 1;
            let guard = self.may_write(call)?;
            let sent = tokio::time::timeout(limit, f(self.client.clone()));
            let answer = match guard {
                Some(guard) => tokio::select! {
                    biased;
                    () = guard.lapsed() => return Err(given_up()),
                    answer = sent => answer,
                },
                None => sent.await,
            };
            let error = match answer {
                Ok(Ok(response)) => return Ok(response.into_inner()),
                Ok(Err(status)) => Error::from_status(call, status),
                Err(_) => Error::Timeout { call, limit },
            };
            if !error.is_retryable_for(repeat_of(call)) || attempt >= self.retry.attempts {
                return Err(error);
            }
            let wait = tokio::time::sleep(self.retry.wait(attempt));
            match guard {
                Some(guard) => tokio::select! {
                    biased;
                    () = guard.lapsed() => return Err(given_up()),
                    () = wait => {}
                },
                None => wait.await,
            }
        }
    }

    /// Every page of a list call.
    async fn pages<T, F, Fut>(&self, call: &'static str, f: F) -> Result<Vec<T>, Error>
    where
        F: Fn(Inner, ate::ListOptions) -> Fut + Copy,
        Fut: Future<Output = Result<tonic::Response<(Vec<T>, String)>, Status>>,
    {
        let mut all = Vec::new();
        let mut token = String::new();
        loop {
            let options = ate::ListOptions {
                page_size: 0,
                page_token: token.clone(),
            };
            let (mut page, next) = self
                .call(call, self.limits.call, move |c| f(c, options.clone()))
                .await?;
            all.append(&mut page);
            if next.is_empty() {
                return Ok(all);
            }
            token = next;
        }
    }

    // Actors.

    pub async fn get_actor(&self, atespace: &str, name: &str) -> Result<ate::Actor, Error> {
        self.call("GetActor", self.limits.call, |mut c| {
            let request = ate::GetActorRequest {
                actor: Some(object(atespace, name)),
            };
            async move { c.get_actor(request).await }
        })
        .await
    }

    /// Every actor of an atespace.
    pub async fn list_actors(&self, atespace: &str) -> Result<Vec<ate::Actor>, Error> {
        self.pages("ListActors", |mut c, options| {
            let request = ate::ListActorsRequest {
                atespace: atespace.to_owned(),
                options: Some(options),
            };
            async move {
                let r = c.list_actors(request).await?.into_inner();
                Ok(tonic::Response::new((r.actors, r.next_page_token)))
            }
        })
        .await
    }

    /// Creates an actor from `template`, which is in the same atespace. It
    /// starts `SUSPENDED`.
    pub async fn create_actor(
        &self,
        atespace: &str,
        name: &str,
        template: &str,
    ) -> Result<ate::Actor, Error> {
        self.call("CreateActor", self.limits.call, |mut c| {
            let request = ate::CreateActorRequest {
                actor: Some(ate::Actor {
                    metadata: Some(ate::ResourceMetadata {
                        atespace: atespace.to_owned(),
                        name: name.to_owned(),
                        ..ate::ResourceMetadata::default()
                    }),
                    actor_template: Some(object(atespace, template)),
                    ..ate::Actor::default()
                }),
            };
            async move { c.create_actor(request).await }
        })
        .await
    }

    /// Points an actor at another template. Substrate refuses unless the
    /// actor is `SUSPENDED` and the template has the same volumes and the
    /// same volume mounts (C8). The actor keeps its durable directories and
    /// starts its processes again at its next resume. It reads the actor
    /// first, for the uid and version that Substrate takes as preconditions,
    /// and reads again if another write lands in between.
    pub async fn point_actor_at(
        &self,
        atespace: &str,
        name: &str,
        template: &str,
    ) -> Result<ate::Actor, Error> {
        self.call("UpdateActor", self.limits.call, |mut c| {
            let get = ate::GetActorRequest {
                actor: Some(object(atespace, name)),
            };
            async move {
                let mut actor = c.get_actor(get).await?.into_inner();
                let template = object(actor.atespace(), template);
                actor.actor_template = Some(template);
                // The status is the server's, and ignored on input.
                actor.status = None;
                c.update_actor(ate::UpdateActorRequest { actor: Some(actor) })
                    .await
            }
        })
        .await
    }

    pub async fn suspend_actor(
        &self,
        atespace: &str,
        name: &str,
        durability: Durability,
    ) -> Result<ate::Actor, Error> {
        let (mode, limit) = match durability {
            Durability::Synchronous => (ate::DurabilityMode::Synchronous, self.limits.suspend),
            Durability::Asynchronous => (ate::DurabilityMode::Asynchronous, self.limits.call),
        };
        let response = self
            .call("SuspendActor", limit, |mut c| {
                let request = ate::SuspendActorRequest {
                    actor: Some(object(atespace, name)),
                    options: Some(ate::SuspendOptions { mode: mode as i32 }),
                };
                async move { c.suspend_actor(request).await }
            })
            .await?;
        Ok(response.actor.unwrap_or_default())
    }

    /// Resumes an actor, and returns when its wakeup probe has answered.
    /// The router does this for a request, so the session driver never needs
    /// it; the trial, the checks and the tests do.
    pub async fn resume_actor(&self, atespace: &str, name: &str) -> Result<Resumed, Error> {
        let response = self
            .call("ResumeActor", self.limits.resume, |mut c| {
                let request = ate::ResumeActorRequest {
                    actor: Some(object(atespace, name)),
                };
                async move { c.resume_actor(request).await }
            })
            .await?;
        Ok(Resumed {
            actor: response.actor.unwrap_or_default(),
            resumed: response.resumed,
        })
    }

    /// Returns a crashed or running actor to its last durable snapshot,
    /// `SUSPENDED`.
    pub async fn revert_actor(&self, atespace: &str, name: &str) -> Result<ate::Actor, Error> {
        let response = self
            .call("RevertActor", self.limits.call, |mut c| {
                let request = ate::RevertActorRequest {
                    actor: Some(object(atespace, name)),
                };
                async move { c.revert_actor(request).await }
            })
            .await?;
        Ok(response.actor.unwrap_or_default())
    }

    /// Deletes the actor named `name` only while it is still the one whose
    /// uid is `uid` (`DeleteOptions.uid`), with its snapshots and, the proto
    /// says, its egress policy. A delete is repeated on `UNAVAILABLE`: if the
    /// first try acted and a concurrent open made a new actor under the same
    /// name, the repeat must not delete that one, and the uid keeps it safe.
    /// An empty `uid` skips the check; the session driver always passes the
    /// uid it read.
    pub async fn delete_actor(
        &self,
        atespace: &str,
        name: &str,
        uid: &str,
    ) -> Result<ate::Actor, Error> {
        self.call("DeleteActor", self.limits.call, |mut c| {
            let request = ate::DeleteActorRequest {
                actor: Some(object(atespace, name)),
                options: precondition(uid),
            };
            async move { c.delete_actor(request).await }
        })
        .await
    }

    // Actor templates.

    pub async fn get_template(
        &self,
        atespace: &str,
        name: &str,
    ) -> Result<ate::ActorTemplate, Error> {
        self.call("GetActorTemplate", self.limits.call, |mut c| {
            let request = ate::GetActorTemplateRequest {
                actor_template: Some(object(atespace, name)),
            };
            async move { c.get_actor_template(request).await }
        })
        .await
    }

    pub async fn list_templates(&self, atespace: &str) -> Result<Vec<ate::ActorTemplate>, Error> {
        self.pages("ListActorTemplates", |mut c, options| {
            let request = ate::ListActorTemplatesRequest {
                atespace: atespace.to_owned(),
                options: Some(options),
            };
            async move {
                let r = c.list_actor_templates(request).await?.into_inner();
                Ok(tonic::Response::new((r.actor_templates, r.next_page_token)))
            }
        })
        .await
    }

    /// Creates a template, which cannot change afterwards: its metadata
    /// carries the atespace and the name.
    pub async fn create_template(
        &self,
        template: &ate::ActorTemplate,
    ) -> Result<ate::ActorTemplate, Error> {
        self.call("CreateActorTemplate", self.limits.call, |mut c| {
            let request = ate::CreateActorTemplateRequest {
                actor_template: Some(template.clone()),
            };
            async move { c.create_actor_template(request).await }
        })
        .await
    }

    /// Deletes a template, with its golden actor and tag.
    pub async fn delete_template(
        &self,
        atespace: &str,
        name: &str,
    ) -> Result<ate::ActorTemplate, Error> {
        self.call("DeleteActorTemplate", self.limits.call, |mut c| {
            let request = ate::DeleteActorTemplateRequest {
                actor_template: Some(object(atespace, name)),
                options: None,
            };
            async move { c.delete_actor_template(request).await }
        })
        .await
    }

    // Egress policies. An actor has at most one, named `default`.

    pub async fn get_egress_policy(
        &self,
        atespace: &str,
        actor: &str,
    ) -> Result<ate::EgressPolicy, Error> {
        self.call("GetActorEgressPolicy", self.limits.call, |mut c| {
            let request = ate::GetActorEgressPolicyRequest {
                actor: Some(object(atespace, actor)),
                name: EGRESS_POLICY.to_owned(),
            };
            async move { c.get_actor_egress_policy(request).await }
        })
        .await
    }

    pub async fn create_egress_policy(
        &self,
        atespace: &str,
        actor: &str,
        rules: &[ate::EgressRule],
    ) -> Result<ate::EgressPolicy, Error> {
        self.call("CreateActorEgressPolicy", self.limits.call, |mut c| {
            let request = ate::CreateActorEgressPolicyRequest {
                actor: Some(object(atespace, actor)),
                egress_policy: Some(ate::EgressPolicy {
                    metadata: Some(ate::ResourceMetadata {
                        atespace: atespace.to_owned(),
                        name: EGRESS_POLICY.to_owned(),
                        ..ate::ResourceMetadata::default()
                    }),
                    rules: rules.to_vec(),
                }),
            };
            async move { c.create_actor_egress_policy(request).await }
        })
        .await
    }

    /// Replaces the rules of an actor's policy. It reads the policy first,
    /// for the uid and version that Substrate takes as preconditions, and
    /// reads again if another write lands in between.
    pub async fn replace_egress_policy(
        &self,
        atespace: &str,
        actor: &str,
        rules: &[ate::EgressRule],
    ) -> Result<ate::EgressPolicy, Error> {
        self.call("UpdateActorEgressPolicy", self.limits.call, |mut c| {
            let get = ate::GetActorEgressPolicyRequest {
                actor: Some(object(atespace, actor)),
                name: EGRESS_POLICY.to_owned(),
            };
            let actor = object(atespace, actor);
            async move {
                let mut policy = c.get_actor_egress_policy(get).await?.into_inner();
                policy.rules = rules.to_vec();
                c.update_actor_egress_policy(ate::UpdateActorEgressPolicyRequest {
                    actor: Some(actor),
                    egress_policy: Some(policy),
                })
                .await
            }
        })
        .await
    }

    /// Deletes an actor's egress policy only while it is still the one whose
    /// uid is `uid`, as [`Control::delete_actor`] does; an empty `uid` skips
    /// the check.
    pub async fn delete_egress_policy(
        &self,
        atespace: &str,
        actor: &str,
        uid: &str,
    ) -> Result<ate::EgressPolicy, Error> {
        self.call("DeleteActorEgressPolicy", self.limits.call, |mut c| {
            let request = ate::DeleteActorEgressPolicyRequest {
                actor: Some(object(atespace, actor)),
                name: EGRESS_POLICY.to_owned(),
                options: precondition(uid),
            };
            async move { c.delete_actor_egress_policy(request).await }
        })
        .await
    }

    // Workers and access policies, which the driver only reads.

    /// Every worker of the installation, which needs a global viewer.
    pub async fn list_workers(&self) -> Result<Vec<ate::Worker>, Error> {
        self.pages("ListWorkers", |mut c, options| {
            let request = ate::ListWorkersRequest {
                options: Some(options),
            };
            async move {
                let r = c.list_workers(request).await?.into_inner();
                Ok(tonic::Response::new((r.workers, r.next_page_token)))
            }
        })
        .await
    }

    pub async fn get_atespace_access_policy(
        &self,
        atespace: &str,
    ) -> Result<ate::AccessPolicy, Error> {
        self.call("GetAtespaceAccessPolicy", self.limits.call, |mut c| {
            let request = ate::GetAtespaceAccessPolicyRequest {
                atespace: Some(object("", atespace)),
                name: ACCESS_POLICY.to_owned(),
            };
            async move { c.get_atespace_access_policy(request).await }
        })
        .await
    }

    pub async fn get_global_access_policy(&self) -> Result<ate::AccessPolicy, Error> {
        self.call(
            "GetGlobalAccessPolicy",
            self.limits.call,
            |mut c| async move {
                c.get_global_access_policy(ate::GetGlobalAccessPolicyRequest {
                    name: ACCESS_POLICY.to_owned(),
                })
                .await
            },
        )
        .await
    }
}

/// A delete's precondition: the uid that was read, or none when it is empty.
fn precondition(uid: &str) -> Option<ate::DeleteOptions> {
    (!uid.is_empty()).then(|| ate::DeleteOptions {
        uid: uid.to_owned(),
        version: 0,
    })
}

#[cfg(test)]
mod tests;
