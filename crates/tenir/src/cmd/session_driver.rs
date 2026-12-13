// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir session-driver`: a team's session driver, a Deployment of two in the
//! team's runs namespace. The replica that holds the Lease creates in Agent
//! Substrate the templates that the team's agents' files hold, as the team's
//! editor; the other waits. The logic is in `tenir-sessions`; this reads the
//! command line, makes the clients and runs the loop until SIGTERM, when it
//! gives the lease back.
//!
//! Each replica needs a name of its own, its pod's (`POD_NAME`, or
//! `--pod-name`), which it holds the lease under: without one it does not
//! start, since two replicas under one name would both take the lease as
//! their own, and both act.
//!
//! It answers the door on `--door-listen` (`[::]:9001`), gRPC over TLS, and
//! nothing else: Envoy's external authorisation, its access log and gRPC's
//! health check, which says whether this replica leads
//! ([`tenir_sessions::door`], design 19.6 and 19.9). It serves with the
//! pod's certificate from the `servicedns` signer (`--serving-bundle`,
//! read again as the kubelet rotates it), and admits one client, the door's
//! pod certificate, `--door-identity`, verified against the trust bundle of
//! the signer that issues it, `podidentity` (`--door-ca-file`). Until the
//! certificate can be read the port closes every connection, the log says
//! why, and the replica is not ready; the rest of the driver goes on.
//!
//! **A replica whose port for the door cannot serve does not lead** (design
//! 19.9). If the door's server ends while the process runs, whether it
//! returns, fails or panics, the replica stops acting, hands the lease back
//! as a stop does, says why, and the process exits non-zero, so that the
//! other replica takes over ([`DoorWatch`]).
//!
//! It serves its probes in plain HTTP on `--probes` (`[::]:8080`, which
//! takes IPv4 and IPv6 alike; on a node without IPv6, `0.0.0.0:8080`), apart
//! from the door's port, which serves Envoy alone (design 19.6). Every
//! connection is accepted at once. When [`PROBE_CONNECTIONS`] are already
//! open, the oldest that has sent nothing for [`PROBE_GRACE`] since it was
//! accepted is closed, else the oldest, so a client that holds connections
//! open sheds its own. A connection the kubelet has just opened has sent
//! nothing until its request is read, and the grace keeps it from being
//! the one shed in that moment (S39 b). A steady flood of new connections
//! can still shed it; the network policy on this port is the defence
//! against that, not this listener. Each is closed [`PROBE_TIME`] after it
//! was accepted, so a client cannot starve the process of file descriptors
//! or hold a request open. Neither probe says who leads (design 19.9):
//!
//! - `GET /readyz`: 200 once a look of the loop that keeps the lease has
//!   answered (this replica holds the lease, or another does) and the
//!   door's port can serve ([`DoorPort`]), and from then on while the loop
//!   goes round, through an outage of the API server too, on the leader and
//!   the standby alike, so that a Deployment can roll the two replicas. 503
//!   before a look has answered (so a replica that can never read the lease
//!   is never ready), before the door's port holds a certificate and a
//!   trust bundle it could use (so a rollout that ships a fault there stops
//!   before the old replicas go), once the loop has stopped going round,
//!   and from the stop on. A later reload of the files that fails keeps
//!   what is in use, and changes nothing here.
//! - `GET /healthz`: 200 while the loop that keeps the lease goes round,
//!   whether this replica holds the lease or not; 503 once it has stopped
//!   going round. A standby is alive.
//!
//! Whether this replica leads is [`Leadership::serving`], which the door
//! asks by gRPC's health check on its port.
//!
//! Beside the door's server runs its sweep, every second
//! ([`tenir_sessions::door::Door::sweep`]): while this replica acts, it
//! suspends idle sessions, saves sessions that run long, suspends the
//! sessions on a draining worker (a pod of `--worker-namespace` marked for
//! deletion, which it lists while sessions run), reverts crashed sessions,
//! and deletes sessions that have expired (design section 7).
//!
//! The replica that acts writes Kubernetes Events in its own namespace
//! ([`tenir_sessions::events`]). Its writer acts in that namespace alone;
//! its Role needs `events` `create` and `patch` there, beside the lease's
//! and the ConfigMaps' rights.

use std::collections::{BTreeSet, VecDeque};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use anyhow::Context;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tenir_cluster::{Reader, Scope, Writer};
use tenir_record::Name;
use tenir_record::agent::DRIVER_SERVE_LEAD_MS;
use tenir_sessions::door::tls::{Tls, TlsFiles};
use tenir_sessions::door::{Agents, Door, SWEEP_EVERY};
use tenir_sessions::workers::Pods;
use tenir_sessions::{
    ConfigMaps, Driver, EgressOutcome, Events, KubeEvents, KubeLease, Leadership, Lease, Made,
    ReachOutcome, Service, Tick, Timing,
};
use tenir_substrate::control::{Config, Control};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// The lease's length by default, in seconds (design 19.9).
pub const LEASE_SECONDS: u32 = 15;

/// How many connections the probes keep open at once. A further one is
/// accepted, and an older one closed ([`Shedding`]).
pub const PROBE_CONNECTIONS: usize = 32;

/// How long a connection to the probes stays open, from when it was
/// accepted: a probe is one request, answered at once.
pub const PROBE_TIME: Duration = Duration::from_secs(5);

/// How long a connection that has sent nothing is kept from being shed
/// before older ones: the time a client that just connected takes to send
/// its request and have it read.
pub const PROBE_GRACE: Duration = Duration::from_millis(100);

#[derive(Debug, clap::Args)]
pub struct SessionDriver {
    /// The team whose agents this driver serves, which is its atespace in
    /// Agent Substrate.
    #[arg(long, env = "TENIR_TEAM")]
    pub team: String,
    /// The namespace that holds the team's agents' ConfigMaps and the lease.
    /// Without it, the pod's own, else `tenir-runs-<team>`.
    #[arg(long, env = "POD_NAMESPACE")]
    pub namespace: Option<String>,
    /// Agent Substrate's namespace, where its API runs.
    #[arg(long, default_value = "ate-system")]
    pub substrate_namespace: String,
    /// The worker pool's namespace, whose pods it lists: a pod marked for
    /// deletion is a draining worker, whose sessions it suspends.
    #[arg(long, default_value = "tenir-workers")]
    pub worker_namespace: String,
    /// The projected service account token for the API's audience, read
    /// again on every call.
    #[arg(long, default_value = "/var/run/secrets/ateapi/token")]
    pub token_file: PathBuf,
    /// Agent Substrate's `servicedns` trust bundle, which the API's
    /// certificate is verified against.
    #[arg(long, default_value = "/run/servicedns-ca/trust-bundle.pem")]
    pub ca_file: PathBuf,
    /// The name of the lease that the team's two replicas compete for.
    #[arg(long, default_value = "tenir-session-driver")]
    pub lease: String,
    /// This replica's own name, which it holds the lease under: its pod's.
    /// Required: two replicas under one name would both act.
    #[arg(long, env = "POD_NAME")]
    pub pod_name: Option<String>,
    /// How long the lease lasts without a renewal, in seconds, 6 to 3600
    /// (design 19.9: 15). It is renewed every third of that, and the driver
    /// stops acting a third before it runs out. It stops answering the
    /// door's health check `SERVING` `DRIVER_SERVE_LEAD_MS` (2 s) before
    /// that with the default lease, the same share of any other: a shorter
    /// lease's lead is under what the door can go on believing, which costs
    /// refused requests at the edge of a lost lease, never two replicas
    /// acting. A replica that does not hold it looks every second.
    #[arg(long, default_value_t = u64::from(LEASE_SECONDS), value_parser = lease_seconds)]
    pub lease_seconds: u64,
    /// Where the probes listen, in plain HTTP: `/readyz` and `/healthz`.
    /// `[::]` takes IPv4 too, and falls back to `0.0.0.0` on a node without
    /// IPv6.
    #[arg(long, env = "TENIR_PROBES", default_value = "[::]:8080")]
    pub probes: SocketAddr,
    /// Seconds between passes over the team's agents.
    #[arg(long, default_value_t = tenir_packs::render::session_driver::PASS_SECONDS)]
    pub tick: u64,
    /// Where the door's port listens: gRPC over TLS, for Envoy alone
    /// (design 19.6). `[::]` takes IPv4 too, and falls back to `0.0.0.0` on
    /// a node without IPv6.
    #[arg(long, env = "TENIR_DOOR_LISTEN", default_value = "[::]:9001")]
    pub door_listen: SocketAddr,
    /// The pod's certificate for the Service's name, from the `servicedns`
    /// signer: the private key and the certificate chain in one PEM file,
    /// as the kubelet writes a pod certificate. Read again as it rotates.
    #[arg(
        long,
        default_value = "/run/session-driver/serving/credential-bundle.pem"
    )]
    pub serving_bundle: PathBuf,
    /// The trust bundle of the signer of the door's own certificate,
    /// `podidentity.podcert.ate.dev/identity`, which the door's client
    /// certificate is verified against.
    #[arg(long, default_value = "/run/podidentity-ca/trust-bundle.pem")]
    pub door_ca_file: PathBuf,
    /// The one client the door's port admits: a URI name of its
    /// certificate.
    #[arg(long, default_value = "spiffe://cluster.local/ns/tenir-door/sa/door")]
    pub door_identity: String,
}

/// `--lease-seconds`: 6 to 3600.
fn lease_seconds(text: &str) -> Result<u64, String> {
    let n: u64 = text
        .parse()
        .map_err(|e| format!("{text:?} is not a whole number of seconds: {e}"))?;
    match n {
        6..=3600 => Ok(n),
        0..6 => Err(format!(
            "{n} s is too short: the lease is renewed every third of it, and under 6 s that comes as often as the standby's look, every second"
        )),
        _ => Err(format!(
            "{n} s is too long: a crashed replica keeps the team's sessions from being served for that long; at most 3600"
        )),
    }
}

impl SessionDriver {
    fn timing(&self) -> Timing {
        // At most 3600, by the parser.
        let lease_seconds = u32::try_from(self.lease_seconds).unwrap_or(u32::MAX);
        let duration = Duration::from_secs(self.lease_seconds);
        let renew_every = duration / 3;
        Timing {
            duration,
            renew_every,
            attempt: renew_every / 2,
            margin: duration / 3,
            look_every: Duration::from_secs(1),
            // The default lease's lead is the door's bound; another lease
            // keeps the same share of its length.
            serve_lead: Duration::from_millis(DRIVER_SERVE_LEAD_MS) * lease_seconds / LEASE_SECONDS,
        }
    }

    /// The name this replica holds the lease under: its pod's, required.
    fn holder(&self) -> anyhow::Result<String> {
        match self.pod_name.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => Ok(name.to_owned()),
            _ => anyhow::bail!(
                "this replica has no name of its own: set POD_NAME (or --pod-name) to its pod's name; two replicas under one name would both take the lease as their own, and both act"
            ),
        }
    }

    fn namespace(&self) -> String {
        self.namespace
            .clone()
            .unwrap_or_else(|| format!("tenir-runs-{}", self.team))
    }
}

pub fn run(args: &SessionDriver) -> anyhow::Result<ExitCode> {
    let team = Name::new(&args.team).map_err(|e| anyhow::anyhow!("--team: {e}"))?;
    let namespace = args.namespace();
    let holder = args.holder()?;
    let timing = args.timing();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    runtime.block_on(async {
        let mut config = Config::in_cluster(&args.substrate_namespace);
        config.token_file = Some(args.token_file.clone());
        if let Some(tls) = config.tls.as_mut() {
            tls.ca_file = args.ca_file.clone();
        }
        let control = Control::connect(&config)
            .await
            .context("Agent Substrate's API")?;
        let writer = Writer::in_cluster(writer_scope(&namespace))
            .await
            .context("the cluster, from inside")?;
        let reader = Reader::in_cluster().context("the cluster, from inside")?;
        let tls = Arc::new(Tls::new(TlsFiles {
            bundle: args.serving_bundle.clone(),
            client_ca: args.door_ca_file.clone(),
            client_identity: args.door_identity.clone(),
        }));
        let port = DoorPort::new(tls.clone());
        let lease = KubeLease::new(writer.clone(), &namespace, &args.lease, &holder, timing);
        let leadership = Arc::new(leadership(lease, timing, &port));
        // Events, written by the replica that acts alone (S18).
        let events = {
            let leadership = leadership.clone();
            Events::new(
                Arc::new(KubeEvents::new(writer, &namespace)),
                &namespace,
                &holder,
                &args.lease,
                move || leadership.acting(),
            )
        };
        let listener = bind_probes(args.probes)
            .await
            .with_context(|| format!("listening for the probes on {}", args.probes))?;
        let probes = tokio::spawn(
            axum::serve(
                Shedding::new(listener, PROBE_CONNECTIONS, PROBE_TIME, PROBE_GRACE),
                self::probes(leadership.clone(), port.clone()),
            )
            .into_future(),
        );
        let door_listener = bind_probes(args.door_listen)
            .await
            .with_context(|| format!("listening for the door on {}", args.door_listen))?;
        let driver = Arc::new(Driver::new(control, &team, leadership).with_events(events));
        let workers = Arc::new(Pods::new(reader.clone(), &args.worker_namespace));
        let service = Arc::new(Service::new(driver.clone(), ConfigMaps::new(reader, &namespace)));
        let agents: Arc<dyn Agents> = service.clone();
        let server = Door::new(driver, agents).with_workers(workers);
        // The sessions' life: it acts only while this replica acts.
        let life = {
            let server = server.clone();
            tokio::spawn(async move { server.run_life(SWEEP_EVERY, std::future::pending()).await })
        };
        let door = tokio::spawn(server.serve(door_listener, tls, std::future::pending()));
        eprintln!(
            "tenir session-driver {} serves team {team} from {namespace}, a pass every {}s, the door on {}, a lease of {}s whose lead is {} ms",
            env!("CARGO_PKG_VERSION"),
            args.tick,
            args.door_listen,
            args.lease_seconds,
            timing.serve_lead.as_millis()
        );
        if let Some(short) = short_lead(timing) {
            eprintln!("tenir session-driver: {short}");
        }
        let mut said = Said::default();
        run_beside_the_door(door, port, super::stopped(), |stop| async {
            service
                .run(
                    Duration::from_secs(args.tick),
                    stop,
                    |tick| match tick {
                        Ok(tick) => said.tick(&tick),
                        Err(e) => said.line(format!("a pass failed: {e}")),
                    },
                    |e| eprintln!("tenir session-driver: the lease: {e}"),
                )
                .await;
            eprintln!("tenir session-driver: stopped, and gave the lease back");
            // The door's port refuses every question from the stop on, and
            // its log streams ended within a tenth of a second of it.
            probes.abort();
            life.abort();
        })
        .await
    })?;
    Ok(ExitCode::SUCCESS)
}

/// This replica's lease loop (design 19.9): it takes the lease only while
/// its port for the door can serve, and only looks while it cannot. A
/// replica that already leads keeps renewing whatever the port says: a
/// later reload that fails keeps the files in use, and a server that ends
/// stops the run ([`DoorWatch`]).
fn leadership<L: Lease>(lease: L, timing: Timing, port: &DoorPort) -> Leadership<L> {
    let port = port.clone();
    Leadership::new(lease, timing).taking_only_while(move || port.can_serve())
}

/// What the start says when the lease's lead is under the door's bound,
/// `DRIVER_SERVE_LEAD_MS`: a lease under 15 s.
fn short_lead(timing: Timing) -> Option<String> {
    let bound = Duration::from_millis(DRIVER_SERVE_LEAD_MS);
    (timing.serve_lead < bound).then(|| {
        format!(
            "a lease of {}s gives a lead of {} ms, under the door's {} ms: at the edge of a lost lease the door may still send questions this replica refuses; never two replicas acting",
            timing.duration.as_secs(),
            timing.serve_lead.as_millis(),
            DRIVER_SERVE_LEAD_MS
        )
    })
}

/// The command's wiring of the door's server and the lease's loop: `run`
/// is given the watch's stop ([`DoorWatch`]), which ends on `stopped` or
/// when the door's server ends; once `run` is done, the server is stopped,
/// and the result is an error when the server had ended first.
async fn run_beside_the_door<E, F>(
    door: JoinHandle<Result<(), E>>,
    port: DoorPort,
    stopped: impl Future<Output = ()> + 'static,
    run: impl FnOnce(Pin<Box<dyn Future<Output = ()>>>) -> F,
) -> anyhow::Result<()>
where
    E: std::fmt::Display + Send + 'static,
    F: Future<Output = ()>,
{
    let (stop, watch) = DoorWatch::new(door, port, stopped);
    run(Box::pin(stop)).await;
    watch.end()
}

/// The door's port, as the readiness probe sees it: it can serve once its
/// server runs and it holds a certificate and a trust bundle it could use.
/// Its listener is bound before the server starts, so from then on a
/// connection is taken. A later reload that fails keeps the files in use.
#[derive(Clone)]
struct DoorPort {
    tls: Arc<Tls>,
    /// False once the server's task has ended.
    running: Arc<AtomicBool>,
}

impl DoorPort {
    fn new(tls: Arc<Tls>) -> Self {
        Self {
            tls,
            running: Arc::new(AtomicBool::new(true)),
        }
    }

    fn can_serve(&self) -> bool {
        self.running.load(Ordering::SeqCst) && self.tls.config().is_some()
    }
}

/// The watch on the door's server (design 19.9): its stop ends on
/// `stopped` (SIGTERM) or as soon as the server's task ends, however it
/// ends, so that the loop that keeps the lease stops acting and hands the
/// lease back as a stop does. [`DoorWatch::end`] then says why, and is an
/// error, so the process exits non-zero.
struct DoorWatch {
    door: tokio::task::AbortHandle,
    watcher: JoinHandle<()>,
    ended: Arc<std::sync::OnceLock<String>>,
}

impl DoorWatch {
    fn new<E: std::fmt::Display + Send + 'static>(
        door: JoinHandle<Result<(), E>>,
        port: DoorPort,
        stopped: impl Future<Output = ()> + 'static,
    ) -> (impl Future<Output = ()> + 'static, Self) {
        let (tell, told) = oneshot::channel();
        let abort = door.abort_handle();
        let watcher = tokio::spawn(async move {
            let why = match door.await {
                Ok(Ok(())) => "its server returned".to_owned(),
                Ok(Err(e)) => format!("its server failed: {e}"),
                Err(e) if e.is_panic() => "its server panicked".to_owned(),
                Err(e) => format!("its server's task ended: {e}"),
            };
            port.running.store(false, Ordering::SeqCst);
            let _ = tell.send(why);
        });
        let ended = Arc::new(std::sync::OnceLock::new());
        let stop = {
            let ended = ended.clone();
            async move {
                tokio::select! {
                    () = stopped => {}
                    Ok(why) = told => {
                        eprintln!(
                            "tenir session-driver: the door's port can no longer serve ({why}): this replica stops acting, hands the lease back and exits"
                        );
                        let _ = ended.set(why);
                    }
                }
            }
        };
        (
            stop,
            Self {
                door: abort,
                watcher,
                ended,
            },
        )
    }

    /// After the loop that keeps the lease has stopped: stops the server
    /// and the watch, and is an error if the server had ended first.
    fn end(self) -> anyhow::Result<()> {
        self.watcher.abort();
        self.door.abort();
        match self.ended.get() {
            Some(why) => Err(anyhow::anyhow!(
                "the door's port stopped serving ({why}); this replica gave the lease back"
            )),
            None => Ok(()),
        }
    }
}

/// Where the driver's Kubernetes writer may act: its own namespace alone,
/// the team's runs namespace that holds its lease and its agents'
/// ConfigMaps (S11). A write anywhere else, Tenir's own namespace and
/// another team's included, is refused before it is sent; the Role refuses
/// it too.
fn writer_scope(namespace: &str) -> Scope {
    Scope::new(vec![namespace.to_owned()], Vec::new())
}

/// Listens at `at`. The unspecified IPv6 address, `[::]`, takes IPv4 as
/// well (the socket is not IPv6 only, whatever the node's default), so the
/// kubelet reaches the probes on an IPv4, IPv6 or dual-stack cluster; on a
/// node without IPv6 it falls back to `0.0.0.0`, on the same port.
async fn bind_probes(at: SocketAddr) -> io::Result<TcpListener> {
    if at.ip() != IpAddr::V6(Ipv6Addr::UNSPECIFIED) {
        return TcpListener::bind(at).await;
    }
    match dual_stack(at.port()) {
        Ok(listener) => Ok(listener),
        Err(e) => {
            eprintln!(
                "tenir session-driver: the probes cannot listen on {at} ({e}); listening on IPv4 alone"
            );
            TcpListener::bind((Ipv4Addr::UNSPECIFIED, at.port())).await
        }
    }
}

fn dual_stack(port: u16) -> io::Result<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_only_v6(false)?;
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)).into())?;
    socket.listen(128)?;
    TcpListener::from_std(socket.into())
}

/// The probes' listener. It accepts every connection at once. When `open`
/// are already open, it closes the oldest that has sent nothing in the
/// `grace` since it was accepted, or the oldest if there is none: a client
/// that holds idle connections, re-opening each as it closes, sheds its
/// own, and the kubelet's probe, which sends its request at once, is
/// answered, even when the connections held have each sent a byte and the
/// next connection comes before the probe's request is read. Each
/// connection is closed `time` after it was accepted.
struct Shedding {
    listener: TcpListener,
    open: usize,
    time: Duration,
    grace: Duration,
    /// The connections open, oldest first.
    held: VecDeque<Held>,
}

/// An open connection, as its listener holds it.
struct Held {
    /// Dropped to close it.
    close: oneshot::Sender<()>,
    /// Whether it has sent nothing yet.
    quiet: Arc<AtomicBool>,
    accepted: tokio::time::Instant,
}

impl Shedding {
    fn new(listener: TcpListener, open: usize, time: Duration, grace: Duration) -> Self {
        Self {
            listener,
            open: open.max(1),
            time,
            grace,
            held: VecDeque::new(),
        }
    }

    /// Which connection to close for a new one: the oldest that has sent
    /// nothing for its grace, else the oldest.
    fn to_shed(&self) -> usize {
        self.held
            .iter()
            .position(|h| h.quiet.load(Ordering::SeqCst) && h.accepted.elapsed() >= self.grace)
            .unwrap_or(0)
    }
}

impl axum::serve::Listener for Shedding {
    type Io = Timed;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Timed, SocketAddr) {
        let (io, at) = axum::serve::Listener::accept(&mut self.listener).await;
        self.held.retain(|h| !h.close.is_closed());
        if self.held.len() >= self.open {
            let shed = self.to_shed();
            self.held.remove(shed);
        }
        let (close, closed) = oneshot::channel();
        let quiet = Arc::new(AtomicBool::new(true));
        self.held.push_back(Held {
            close,
            quiet: quiet.clone(),
            accepted: tokio::time::Instant::now(),
        });
        (
            Timed {
                io,
                ends: Box::pin(tokio::time::sleep(self.time)),
                closed,
                shed: false,
                quiet,
            },
            at,
        )
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}

/// A connection to the probes, which fails once its time is up or its
/// listener sheds it.
struct Timed {
    io: TcpStream,
    ends: Pin<Box<tokio::time::Sleep>>,
    /// Ends when the listener drops this connection's [`Held::close`].
    closed: oneshot::Receiver<()>,
    shed: bool,
    quiet: Arc<AtomicBool>,
}

impl Timed {
    fn over(&mut self, cx: &mut TaskContext<'_>) -> Option<io::Error> {
        if !self.shed && Pin::new(&mut self.closed).poll(cx).is_ready() {
            self.shed = true;
        }
        if self.shed {
            return Some(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "a connection to the probes is closed to make room for a newer one",
            ));
        }
        self.ends.as_mut().poll(cx).is_ready().then(|| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "a connection to the probes is closed after its time",
            )
        })
    }
}

impl AsyncRead for Timed {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if let Some(e) = this.over(cx) {
            return Poll::Ready(Err(e));
        }
        let before = buf.filled().len();
        let read = Pin::new(&mut this.io).poll_read(cx, buf);
        if buf.filled().len() > before {
            this.quiet.store(false, Ordering::SeqCst);
        }
        read
    }
}

impl AsyncWrite for Timed {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if let Some(e) = this.over(cx) {
            return Poll::Ready(Err(e));
        }
        Pin::new(&mut this.io).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if let Some(e) = this.over(cx) {
            return Poll::Ready(Err(e));
        }
        Pin::new(&mut this.io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}

/// What the probes read: the lease's loop, and the door's port.
struct Probed<L> {
    leadership: Arc<Leadership<L>>,
    port: DoorPort,
}

impl<L> Clone for Probed<L> {
    fn clone(&self) -> Self {
        Self {
            leadership: self.leadership.clone(),
            port: self.port.clone(),
        }
    }
}

/// The probes of a replica, neither of which says who leads.
fn probes<L: Lease>(leadership: Arc<Leadership<L>>, port: DoorPort) -> Router {
    Router::new()
        .route("/readyz", get(readyz::<L>))
        .route("/healthz", get(healthz::<L>))
        .with_state(Probed { leadership, port })
}

async fn readyz<L: Lease>(State(probed): State<Probed<L>>) -> Response {
    let leadership = &probed.leadership;
    if leadership.ready() && !probed.port.can_serve() {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "not ready: the door's port cannot serve, with no certificate and trust bundle it could use yet, or its server has ended\n",
        )
            .into_response()
    } else if leadership.ready() {
        (
            StatusCode::OK,
            "ready: a look at the lease has answered and the loop that keeps it goes round; this does not say which replica leads\n",
        )
            .into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "not ready: no look at the lease has answered yet, the loop that keeps it has stopped going round, or this replica is stopping\n",
        )
            .into_response()
    }
}

async fn healthz<L: Lease>(State(probed): State<Probed<L>>) -> Response {
    if probed.leadership.alive() {
        (StatusCode::OK, "ok\n").into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "the loop that keeps the lease has stopped going round\n",
        )
            .into_response()
    }
}

/// What the driver has said, so that a pass that finds the same as the
/// last one is silent.
#[derive(Default)]
struct Said {
    leading: Option<bool>,
    last: BTreeSet<String>,
}

impl Said {
    fn tick(&mut self, tick: &Tick) {
        if self.leading != Some(tick.leading) {
            self.leading = Some(tick.leading);
            eprintln!(
                "tenir session-driver: {}",
                if tick.leading {
                    "holds the lease and acts"
                } else {
                    "does not hold the lease and waits"
                }
            );
        }
        for line in lines(tick) {
            self.line(line);
        }
        // What is no longer true may be said again if it comes back.
        let now: BTreeSet<String> = lines(tick).collect();
        self.last = now;
    }

    fn line(&mut self, line: String) {
        if !self.last.contains(&line) {
            eprintln!("tenir session-driver: {line}");
            self.last.insert(line);
        }
    }
}

/// What a pass has to say: the templates it made, the versions it cannot
/// use and why, the files it could not read, and what it could not do. The
/// same line in two passes running is said once, so a verdict is logged when
/// it changes, not on every pass. The leader also writes what the keeping
/// counts as Events (`tenir_sessions::events`).
fn lines(tick: &Tick) -> impl Iterator<Item = String> + '_ {
    let refused = tick.refused.iter().map(|r| {
        let last = tick.agents.iter().find(|a| {
            a.from_last_file
                && (a.config_map == r.config_map || r.agent.as_deref() == Some(a.agent.as_str()))
        });
        match last {
            Some(a) => format!(
                "ConfigMap {} is not taken: {}. {} is served from the last file read, from ConfigMap {}",
                r.config_map, r.reason, a.agent, a.config_map
            ),
            None => format!(
                "ConfigMap {} is not taken: {}. Its agent is not served until a file of it can be taken",
                r.config_map, r.reason
            ),
        }
    });
    let agents = tick.agents.iter().flat_map(|a| {
        let mut said = Vec::new();
        if a.file.retire {
            said.push(format!(
                "{} is retiring: it gets no template and no new session",
                a.agent
            ));
        }
        for stray in &a.file.stray {
            said.push(format!("{}: {}: {}", a.agent, stray.field, stray.message));
        }
        match &a.templates {
            Ok(done) => {
                for t in done {
                    let template = t.template.as_deref().unwrap_or("with no name");
                    match &t.made {
                        Ok(Made::Created) => said.push(format!(
                            "created template {template} for {} version {}",
                            a.agent, t.version
                        )),
                        Ok(Made::Existed) => {}
                        Err(why) => said.push(format!(
                            "{} version {} (template {template}) cannot be used: {why}",
                            a.agent, t.version
                        )),
                    }
                    for warning in &t.warnings {
                        said.push(format!(
                            "{} version {} (template {template}): {warning}",
                            a.agent, t.version
                        ));
                    }
                }
            }
            Err(e) => said.push(format!("{}: {e}", a.agent)),
        }
        match &a.reach {
            Ok(done) => {
                for r in done {
                    match &r.outcome {
                        Ok(ReachOutcome::Policy(EgressOutcome::Unchanged) | ReachOutcome::Gone) => {}
                        Ok(ReachOutcome::Policy(EgressOutcome::Replaced)) => said.push(format!(
                            "brought the egress policy of {} session {} to the agent's rules",
                            a.agent, r.actor
                        )),
                        Ok(ReachOutcome::Policy(EgressOutcome::Created)) => said.push(format!(
                            "made the missing egress policy of {} session {}",
                            a.agent, r.actor
                        )),
                        Ok(ReachOutcome::Removed) => said.push(format!(
                            "removed {} session {}, which was half made and never ran: Agent Substrate refused its egress policy",
                            a.agent, r.actor
                        )),
                        Err(e) => said.push(format!(
                            "{} session {}: its egress policy: {e}",
                            a.agent, r.actor
                        )),
                    }
                }
            }
            Err(e) => said.push(format!(
                "{}: the sessions could not be listed to bring their egress policies to its rules: {e}",
                a.agent
            )),
        }
        said
    });
    refused.chain(agents)
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(flatten)]
        args: SessionDriver,
    }

    #[test]
    fn the_defaults_are_where_the_team_s_pod_mounts_things() {
        let cli = Cli::try_parse_from(["x", "--team", "growth"]).unwrap();
        let a = cli.args;
        assert_eq!(a.namespace(), "tenir-runs-growth");
        assert_eq!(a.substrate_namespace, "ate-system");
        assert_eq!(a.token_file, PathBuf::from("/var/run/secrets/ateapi/token"));
        assert_eq!(
            a.ca_file,
            PathBuf::from("/run/servicedns-ca/trust-bundle.pem")
        );
        // Design 19.9: 15 seconds, renewed every 5; the same as the
        // driver's own default.
        let timing = a.timing();
        assert_eq!(timing, Timing::default());
        assert_eq!(timing.duration, Duration::from_secs(15));
        assert_eq!(timing.renew_every, Duration::from_secs(5));
        assert_eq!(timing.margin, Duration::from_secs(5));
        assert_eq!(timing.look_every, Duration::from_secs(1));
        assert_eq!(
            timing.serve_lead,
            Duration::from_millis(DRIVER_SERVE_LEAD_MS)
        );
        assert_eq!(timing.attempt, Duration::from_millis(2500));
        assert_eq!(a.tick, 30);
        assert_eq!(a.probes, "[::]:8080".parse::<SocketAddr>().unwrap());
        // The door's port, design 19.6, and the files the placement mounts:
        // the pod's servicedns certificate, and the podidentity bundle that
        // the door's own certificate is issued under.
        assert_eq!(a.door_listen, "[::]:9001".parse::<SocketAddr>().unwrap());
        assert_eq!(
            a.serving_bundle,
            PathBuf::from("/run/session-driver/serving/credential-bundle.pem")
        );
        assert_eq!(
            a.door_ca_file,
            PathBuf::from("/run/podidentity-ca/trust-bundle.pem")
        );
        assert_eq!(
            a.door_identity,
            "spiffe://cluster.local/ns/tenir-door/sa/door"
        );
        // The pod's namespace, when it says one.
        let cli =
            Cli::try_parse_from(["x", "--team", "growth", "--namespace", "elsewhere"]).unwrap();
        assert_eq!(cli.args.namespace(), "elsewhere");
        assert!(Cli::try_parse_from(["x"]).is_err(), "a team is required");
    }

    /// The team's Deployment runs exactly what the renderer writes
    /// (`tenir_packs::render::session_driver`), and `tenir` parses all of
    /// it with this command's own parser, so that the render and the
    /// command cannot drift apart: the arguments, the environment the
    /// command reads, the lease, the probes' port, and where the pod mounts
    /// the token and the trust bundle that the defaults look for.
    #[test]
    fn the_deployment_s_arguments_parse_whole_with_the_command_s_own_parser() {
        use clap::CommandFactory;
        use tenir_packs::render::session_driver as render;

        // The arguments, as the Deployment gives them, after the command.
        let args = render::args("ate-system", "tenir-workers");
        assert_eq!(args[0], "session-driver");
        let parsed = Cli::try_parse_from(
            ["x", "--team", "growth"]
                .into_iter()
                .map(str::to_owned)
                .chain(args[1..].iter().cloned()),
        )
        .expect("the command parses every argument the renderer writes");
        let a = parsed.args;
        assert_eq!(a.substrate_namespace, "ate-system");
        assert_eq!(
            a.worker_namespace, "tenir-workers",
            "the pods the driver's Role lets it list"
        );
        assert_eq!(a.lease_seconds, render::LEASE_SECONDS);
        assert_eq!(
            a.timing().duration,
            Duration::from_secs(render::LEASE_SECONDS)
        );
        assert_eq!(a.lease, render::LEASE_NAME, "the lease the Role names");
        // The one client admitted: the door, in its fixed namespace (S41 b).
        assert_eq!(a.door_identity, render::door_identity());
        assert_eq!(a.probes.port(), render::PROBES_PORT);
        // The stop is bounded by a third of the lease, within the grace period.
        assert!(render::grace_seconds(a.lease_seconds) > a.lease_seconds / 3);
        // A lease that is not the default gets a grace period that follows it.
        assert!(render::grace_seconds(3600) > 3600 / 3);

        // The environment the command reads, which the pod sets.
        let command = Cli::command();
        let env = |id: &str| -> String {
            command
                .get_arguments()
                .find(|arg| arg.get_id() == id)
                .and_then(|arg| arg.get_env())
                .unwrap_or_else(|| panic!("{id} is read from no variable"))
                .to_string_lossy()
                .into_owned()
        };
        let names = [env("team"), env("pod_name"), env("namespace")];
        assert_eq!(names, ["TENIR_TEAM", "POD_NAME", "POD_NAMESPACE"]);

        // The Deployment itself, as the renderer writes it into the record.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/agents-placed");
        let (record, errors) = tenir_record::Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        let packs = tenir_packs::Index::builtin().unwrap();
        let lab = tenir_record::Name::new("lab").unwrap();
        let tree = tenir_packs::render::render(&record, &lab, &packs, &tenir_packs::render::ArgoCd)
            .unwrap();
        let file = tree
            .files
            .iter()
            .find(|(path, _)| {
                path.to_string() == "platform/lab/system/tenir-runs-growth/session-driver.yaml"
            })
            .map(|(_, bytes)| String::from_utf8(bytes.clone()).unwrap())
            .expect("the team's driver is rendered");
        let objects: Vec<serde_json::Value> = serde_saphyr::from_multiple(&file).unwrap();
        let deployment = objects.iter().find(|o| o["kind"] == "Deployment").unwrap();
        let pod = &deployment["spec"]["template"]["spec"];
        let container = &pod["containers"][0];
        let written: Vec<String> = container["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(written, args, "the Deployment runs what the renderer says");
        let set: Vec<&str> = container["env"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        for name in &names {
            assert!(set.contains(&name.as_str()), "the pod sets {name}: {set:?}");
        }
        // Where the pod mounts what the command's defaults look for.
        let mount = |name: &str| -> PathBuf {
            container["volumeMounts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["name"] == name)
                .unwrap_or_else(|| panic!("no mount {name}"))["mountPath"]
                .as_str()
                .unwrap()
                .into()
        };
        let defaults = Cli::try_parse_from(["x", "--team", "growth"]).unwrap().args;
        assert_eq!(
            defaults.token_file.parent().unwrap(),
            mount("ateapi-token").as_path()
        );
        assert_eq!(
            defaults.ca_file.parent().unwrap(),
            mount("servicedns-ca").as_path()
        );
        // The door's port serves with the pod's servicedns certificate, and
        // admits a client that the trust bundle of the door's own signer,
        // podidentity, verifies.
        assert_eq!(
            defaults.serving_bundle.parent().unwrap(),
            mount("serving").as_path()
        );
        assert_eq!(
            defaults.door_ca_file.parent().unwrap(),
            mount("podidentity-ca").as_path()
        );
        let grpc = container["ports"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "grpc")
            .unwrap();
        assert_eq!(
            grpc["containerPort"],
            i64::from(defaults.door_listen.port())
        );
        // The probes' port is the one the container names, and the probes
        // are the paths the command serves.
        let probes = container["ports"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "probes")
            .unwrap();
        assert_eq!(probes["containerPort"], i64::from(defaults.probes.port()));
        assert_eq!(container["readinessProbe"]["httpGet"]["path"], "/readyz");
        assert_eq!(container["livenessProbe"]["httpGet"]["path"], "/healthz");
        assert_eq!(
            pod["terminationGracePeriodSeconds"],
            i64::try_from(render::grace_seconds(a.lease_seconds)).unwrap()
        );
    }

    /// S35 g: `--lease-seconds` takes 6 to 3600 and refuses anything else,
    /// with the reason.
    #[test]
    fn the_lease_lasts_6_to_3600_seconds() {
        let parsed = |n: &str| {
            let flag = format!("--lease-seconds={n}");
            Cli::try_parse_from(["x", "--team", "growth", flag.as_str()])
        };
        for (n, why) in [
            ("0", "too short"),
            ("5", "too short"),
            ("3601", "too long"),
            ("18446744073709551615", "too long"),
            ("-1", "not a whole number"),
            ("ten", "not a whole number"),
        ] {
            let refused = parsed(n).unwrap_err().to_string();
            assert!(refused.contains(why), "{n}: {refused}");
        }
        for n in ["6", "15", "3600"] {
            let t = parsed(n).unwrap().args.timing();
            assert_eq!(t.duration.as_secs().to_string(), n);
            // Workable: renewed with a margin, and serving falls before
            // acting, not at each renewal.
            assert!(t.renew_every + t.margin < t.duration, "{n}");
            assert!(t.serve_lead > Duration::ZERO, "{n}");
            assert!(t.serve_lead < t.duration - t.margin - t.renew_every, "{n}");
            // A renewal with no answer has another sent beside it before
            // serving falls.
            assert!(
                t.renew_every + t.attempt < t.duration - t.margin - t.serve_lead,
                "{n}"
            );
        }
    }

    /// S35 c: without a name of its own the replica does not start: two
    /// replicas under one holder name would both act.
    #[test]
    fn a_replica_without_its_pod_s_name_does_not_start() {
        let mut a = Cli::try_parse_from(["x", "--team", "growth"]).unwrap().args;
        for missing in [None, Some(String::new()), Some("  ".into())] {
            a.pod_name = missing.clone();
            let refused = a.holder().unwrap_err().to_string();
            assert!(
                refused.contains("POD_NAME") && refused.contains("both act"),
                "{missing:?}: {refused}"
            );
            // The command stops before it connects to anything.
            let refused = run(&a).unwrap_err().to_string();
            assert!(refused.contains("POD_NAME"), "{refused}");
        }
        let a = Cli::try_parse_from(["x", "--team", "growth", "--pod-name", "driver-7c9f-x2"])
            .unwrap()
            .args;
        assert_eq!(a.holder().unwrap(), "driver-7c9f-x2");
    }

    /// S11: the driver's writer acts in its own namespace alone. A write of
    /// the lease in Tenir's namespace or another team's is refused before
    /// any request leaves the process; one in its own namespace is sent.
    #[tokio::test]
    async fn the_driver_s_writer_acts_in_its_own_namespace_alone() {
        use tenir_sessions::Lease as _;

        let server = wiremock::MockServer::start().await;
        let kubeconfig: kube::config::Kubeconfig = serde_json::from_value(serde_json::json!({
            "apiVersion": "v1", "kind": "Config",
            "clusters": [{ "name": "fake", "cluster": { "server": server.uri() } }],
            "contexts": [{ "name": "fake", "context": { "cluster": "fake", "user": "driver" } }],
            "users": [{ "name": "driver", "user": { "token": "fake-token" } }],
            "current-context": "fake",
        }))
        .unwrap();
        let config = kube::Config::from_custom_kubeconfig(
            kubeconfig,
            &kube::config::KubeConfigOptions::default(),
        )
        .await
        .unwrap();
        tenir_cluster::tls();
        let writer = Writer::from_client(
            kube::Client::try_from(config).unwrap(),
            writer_scope("tenir-runs-growth"),
        );
        let timing = Timing::default();
        for elsewhere in ["tenir-system", "tenir-runs-support", "kube-system"] {
            let lease = KubeLease::new(
                writer.clone(),
                elsewhere,
                "tenir-session-driver",
                "driver-a",
                timing,
            );
            let refused = lease.take().await.unwrap_err().to_string();
            assert!(refused.contains(elsewhere), "{elsewhere}: {refused}");
            lease.release().await.unwrap_err();
        }
        assert!(
            server.received_requests().await.unwrap().is_empty(),
            "nothing was sent"
        );
        let own = KubeLease::new(
            writer,
            "tenir-runs-growth",
            "tenir-session-driver",
            "driver-a",
            timing,
        );
        let _ = own.take().await;
        let sent = server.received_requests().await.unwrap();
        assert!(
            sent.iter().any(|r| r
                .url
                .path()
                .contains("/namespaces/tenir-runs-growth/leases")),
            "{sent:?}"
        );
    }

    /// S35 d: the probes listen on `[::]` and an IPv4 client reaches them as
    /// an IPv6 one does. Where IPv6 is turned off on the loopback (by
    /// sysctl, as in many containers), `[::]` may still be bound but `[::1]`
    /// cannot be reached: then only IPv4 is asked, and the test says so.
    #[tokio::test]
    async fn the_probes_answer_on_ipv4_and_ipv6() {
        let listener = bind_probes("[::]:0".parse().unwrap()).await.unwrap();
        let at = listener.local_addr().unwrap();
        let store = tenir_sessions::leader::memory::Memory::new();
        let timing = Timing::default();
        let a = Arc::new(Leadership::new(
            store.holder("driver-a", timing.duration),
            timing,
        ));
        tokio::spawn(
            axum::serve(
                Shedding::new(listener, PROBE_CONNECTIONS, PROBE_TIME, PROBE_GRACE),
                probes(a, port_that_serves()),
            )
            .into_future(),
        );
        let http = reqwest::Client::new();
        let mut reached = vec![format!("http://127.0.0.1:{}/healthz", at.port())];
        let loopback_v6 = std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_ok();
        if at.is_ipv6() && loopback_v6 {
            reached.push(format!("http://[::1]:{}/healthz", at.port()));
        } else {
            eprintln!("this machine has no IPv6 on its loopback: the probes listen on {at}");
        }
        for url in reached {
            let status = http.get(&url).send().await.unwrap().status();
            assert_eq!(status.as_u16(), 200, "{url}");
        }
    }

    /// S37 b: a client that holds as many idle connections as the probes
    /// keep, and re-opens each one as it is closed, does not keep the
    /// kubelet out. Every probe is answered within a second, at the real
    /// limits; the idle connections are the ones closed. In real time: the
    /// sockets are real.
    #[tokio::test]
    async fn the_probes_shed_idle_connections_and_answer_within_a_second() {
        use std::sync::atomic::AtomicUsize;

        use tokio::io::AsyncReadExt;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let store = tenir_sessions::leader::memory::Memory::new();
        let timing = Timing::default();
        let a = Arc::new(Leadership::new(
            store.holder("driver-a", timing.duration),
            timing,
        ));
        tokio::spawn(
            axum::serve(
                Shedding::new(listener, PROBE_CONNECTIONS, PROBE_TIME, PROBE_GRACE),
                probes(a, port_that_serves()),
            )
            .into_future(),
        );
        // The idle connections, each opened again as soon as it is closed.
        let closed = Arc::new(AtomicUsize::new(0));
        let mut holders = Vec::new();
        for _ in 0..PROBE_CONNECTIONS {
            let closed = closed.clone();
            holders.push(tokio::spawn(async move {
                loop {
                    let Ok(mut idle) = TcpStream::connect(at).await else {
                        continue;
                    };
                    let mut byte = [0u8; 1];
                    let _ = idle.read(&mut byte).await;
                    closed.fetch_add(1, Ordering::SeqCst);
                }
            }));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let http = reqwest::Client::builder()
            .pool_max_idle_per_host(0)
            .build()
            .unwrap();
        for n in 0..10 {
            let asked = tokio::time::Instant::now();
            let answered = tokio::time::timeout(
                Duration::from_secs(1),
                http.get(format!("http://{at}/healthz")).send(),
            )
            .await
            .unwrap_or_else(|_| panic!("probe {n} had no answer within a second"))
            .unwrap();
            assert_eq!(answered.status().as_u16(), 200, "probe {n}");
            assert!(asked.elapsed() < Duration::from_secs(1), "probe {n}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            closed.load(Ordering::SeqCst) >= 10,
            "an idle connection was closed for each probe: {}",
            closed.load(Ordering::SeqCst)
        );
        for holder in holders {
            holder.abort();
        }
    }

    /// S39 b: connections that each sent one byte fill the port, and a
    /// probe connects: its connection has sent nothing yet. When another
    /// connection comes before the probe's request is read, it is an old
    /// one-byte connection that is shed, not the probe's, which is still in
    /// its grace; the probe is answered. In real time, with a grace of 2 s
    /// so that a loaded runner keeps the order.
    #[tokio::test]
    async fn the_probes_do_not_shed_a_connection_in_its_grace() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const OPEN: usize = 4;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let store = tenir_sessions::leader::memory::Memory::new();
        let timing = Timing::default();
        let a = Arc::new(Leadership::new(
            store.holder("driver-a", timing.duration),
            timing,
        ));
        tokio::spawn(
            axum::serve(
                Shedding::new(
                    listener,
                    OPEN,
                    Duration::from_secs(30),
                    Duration::from_secs(2),
                ),
                probes(a, port_that_serves()),
            )
            .into_future(),
        );
        // Each holder sends one byte, part of no request, and waits.
        let closed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut holders = Vec::new();
        for _ in 0..OPEN {
            let mut held = TcpStream::connect(at).await.unwrap();
            held.write_all(b"G").await.unwrap();
            let closed = closed.clone();
            holders.push(tokio::spawn(async move {
                let mut byte = [0u8; 1];
                let _ = held.read(&mut byte).await;
                closed.fetch_add(1, Ordering::SeqCst);
            }));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(closed.load(Ordering::SeqCst), 0, "the port holds them all");
        // The probe connects: one holder is shed for it.
        let mut probe = TcpStream::connect(at).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(closed.load(Ordering::SeqCst), 1);
        // Another connection, before the probe has sent anything.
        let _flood = TcpStream::connect(at).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            closed.load(Ordering::SeqCst),
            2,
            "an old one-byte connection was shed, not the probe's"
        );
        probe
            .write_all(b"GET /healthz HTTP/1.1\r\nhost: probes\r\nconnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut answer = String::new();
        tokio::time::timeout(Duration::from_secs(5), probe.read_to_string(&mut answer))
            .await
            .expect("an answer")
            .unwrap();
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        for holder in holders {
            holder.abort();
        }
    }

    /// S35 d: each connection is closed after its time, whether it sent
    /// anything or not. Here 500 ms, in real time.
    #[tokio::test]
    async fn the_probes_close_a_connection_after_its_time() {
        use tokio::io::AsyncReadExt;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let store = tenir_sessions::leader::memory::Memory::new();
        let timing = Timing::default();
        let a = Arc::new(Leadership::new(
            store.holder("driver-a", timing.duration),
            timing,
        ));
        let time = Duration::from_millis(500);
        tokio::spawn(
            axum::serve(
                Shedding::new(listener, 2, time, PROBE_GRACE),
                probes(a, port_that_serves()),
            )
            .into_future(),
        );
        let opened = tokio::time::Instant::now();
        let mut idle = TcpStream::connect(at).await.unwrap();
        let mut byte = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_secs(10), idle.read(&mut byte))
            .await
            .expect("closed within its time");
        assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
        assert!(
            opened.elapsed() >= time,
            "closed after {:?}",
            opened.elapsed()
        );
    }

    /// S38 (design 19.9, changed): neither probe follows the lease. Both
    /// replicas are ready once their loops have looked at the lease, the
    /// standby too, and stay ready while the other leads or takes over;
    /// whether a replica leads is [`Leadership::serving`], which the door
    /// asks. A stopped replica is not ready, and still alive. In real
    /// time, as the probes' sockets are real.
    #[tokio::test]
    async fn the_probes_do_not_follow_the_lease_and_serving_does() {
        use tenir_sessions::leader::memory::{Memory, MemoryLease};

        let store = Memory::new();
        let timing = Timing::default();
        let replica =
            |name: &str| Arc::new(Leadership::new(store.holder(name, timing.duration), timing));
        let (a, b) = (replica("driver-a"), replica("driver-b"));
        let serve = |l: Arc<Leadership<MemoryLease>>| async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let at = listener.local_addr().unwrap();
            tokio::spawn(axum::serve(listener, probes(l, port_that_serves())).into_future());
            format!("http://{at}")
        };
        let (at_a, at_b) = (serve(a.clone()).await, serve(b.clone()).await);
        let http = reqwest::Client::new();
        let status = |url: String| {
            let http = http.clone();
            async move { http.get(url).send().await.unwrap().status().as_u16() }
        };
        assert_eq!(
            status(format!("{at_a}/readyz")).await,
            503,
            "before the first look"
        );
        assert_eq!(status(format!("{at_a}/healthz")).await, 200);
        let run = |l: Arc<Leadership<MemoryLease>>| {
            let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
            let running = tokio::spawn(async move {
                l.run(
                    async {
                        let _ = stopped.await;
                    },
                    |_| {},
                )
                .await;
            });
            (stop, running)
        };
        let (stop_a, running_a) = run(a.clone());
        a.first_look().await;
        let (stop_b, running_b) = run(b.clone());
        b.first_look().await;
        assert!(a.serving() && !b.serving(), "the leader serves");
        for at in [&at_a, &at_b] {
            assert_eq!(status(format!("{at}/readyz")).await, 200, "{at}");
            assert_eq!(status(format!("{at}/healthz")).await, 200, "{at}");
        }
        // The leader stops and hands the lease back; the standby takes it.
        stop_a.send(()).unwrap();
        running_a.await.unwrap();
        assert_eq!(status(format!("{at_a}/readyz")).await, 503, "stopped");
        assert_eq!(status(format!("{at_a}/healthz")).await, 200);
        let handed = tokio::time::Instant::now();
        while !b.serving() {
            assert!(handed.elapsed() < Duration::from_secs(5), "B never served");
            assert_eq!(status(format!("{at_b}/readyz")).await, 200);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(status(format!("{at_b}/readyz")).await, 200, "and serving");
        stop_b.send(()).unwrap();
        running_b.await.unwrap();
    }

    /// The door's files: a CA, the driver's certificate it signs, and the
    /// CA again as the door's trust bundle, written into `dir`.
    fn door_files(dir: &std::path::Path) -> TlsFiles {
        use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};

        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap();
        let key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(vec!["session-driver.tenir-runs-growth.svc".to_owned()])
            .unwrap()
            .signed_by(&key, &ca)
            .unwrap();
        let files = TlsFiles {
            bundle: dir.join("credential-bundle.pem"),
            client_ca: dir.join("trust-bundle.pem"),
            client_identity: "spiffe://cluster.local/ns/tenir-door/sa/door".to_owned(),
        };
        std::fs::write(
            &files.bundle,
            format!("{}{}", key.serialize_pem(), leaf.pem()),
        )
        .unwrap();
        std::fs::write(&files.client_ca, ca.as_ref().pem()).unwrap();
        files
    }

    /// A door's port that can serve, for the probes' tests that are not
    /// about it.
    fn port_that_serves() -> DoorPort {
        let dir = tempfile::tempdir().unwrap();
        let tls = Arc::new(Tls::new(door_files(dir.path())));
        assert!(tls.reload().unwrap());
        DoorPort::new(tls)
    }

    /// S41 a (design 19.9): a replica whose port for the door has no
    /// certificate and trust bundle it could use is not ready, though it has
    /// read the lease, so a rollout that ships the fault stops before the
    /// old replicas go. Once the files can be used it is ready, and a later
    /// reload that fails keeps it so. In real time: the probes' sockets are
    /// real.
    #[tokio::test]
    async fn a_replica_whose_door_port_cannot_serve_is_not_ready() {
        use tenir_sessions::leader::memory::Memory;

        let store = Memory::new();
        let timing = Timing::default();
        let a = Arc::new(Leadership::new(
            store.holder("driver-a", timing.duration),
            timing,
        ));
        let dir = tempfile::tempdir().unwrap();
        let files = door_files(dir.path());
        let good = std::fs::read(&files.bundle).unwrap();
        // The bundle as a kubelet that has not written it yet, or a wrong
        // one: not a credential bundle.
        std::fs::write(&files.bundle, "not a bundle").unwrap();
        let tls = Arc::new(Tls::new(files.clone()));
        assert!(tls.reload().is_err());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(
            axum::serve(listener, probes(a.clone(), DoorPort::new(tls.clone()))).into_future(),
        );
        let (stop, stopped) = oneshot::channel::<()>();
        let running = tokio::spawn({
            let a = a.clone();
            async move {
                a.run(
                    async {
                        let _ = stopped.await;
                    },
                    |_| {},
                )
                .await;
            }
        });
        a.first_look().await;
        assert!(a.ready() && a.acting(), "the lease is read, and held");
        let http = reqwest::Client::new();
        let readyz = || {
            let http = http.clone();
            async move {
                let answer = http
                    .get(format!("http://{at}/readyz"))
                    .send()
                    .await
                    .unwrap();
                (answer.status().as_u16(), answer.text().await.unwrap())
            }
        };
        let (status, body) = readyz().await;
        assert_eq!(status, 503, "{body}");
        assert!(body.contains("door's port"), "{body}");
        std::fs::write(&files.bundle, &good).unwrap();
        assert!(tls.reload().unwrap());
        assert_eq!(readyz().await.0, 200, "the files can be used");
        std::fs::write(&files.bundle, "not a bundle").unwrap();
        assert!(tls.reload().is_err());
        assert_eq!(
            readyz().await.0,
            200,
            "a failed reload keeps what is in use"
        );
        stop.send(()).unwrap();
        running.await.unwrap();
    }

    /// S41 a (design 19.9): when the door's server ends while the replica
    /// runs, whether it returns or panics, the command's wiring
    /// ([`run_beside_the_door`]) stops the run by the watch's stop: the
    /// replica stops acting and hands the lease back, and the result is an
    /// error, so the process exits non-zero; the door's port no longer
    /// counts as able to serve. SIGTERM never comes (`pending`), so a wiring
    /// that gave the run the plain stop would never end, and one that
    /// dropped the watch's result would be `Ok`. The run is the lease's own
    /// loop, which `Service::run` drives in the command: a `Service` needs
    /// Substrate, so this test cannot build one.
    #[tokio::test]
    async fn a_door_server_that_ends_gives_the_lease_back_and_fails_the_run() {
        use tenir_sessions::leader::memory::Memory;

        for (how, said) in [("returns", "returned"), ("panics", "panicked")] {
            let store = Memory::new();
            let timing = Timing::default();
            let port = port_that_serves();
            let a = Arc::new(leadership(
                store.holder("driver-a", timing.duration),
                timing,
                &port,
            ));
            let door = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                assert!(how != "panics", "the door's server panics, as a test");
                Ok::<(), String>(())
            });
            let wired = run_beside_the_door(door, port.clone(), std::future::pending(), |stop| {
                let a = a.clone();
                async move { a.run(stop, |_| {}).await }
            });
            let leads = async {
                a.first_look().await;
                assert!(a.acting(), "{how}: it leads");
                assert_eq!(store.holder_now().as_deref(), Some("driver-a"), "{how}");
                assert!(port.can_serve(), "{how}");
            };
            let (ended, ()) =
                tokio::join!(tokio::time::timeout(Duration::from_secs(10), wired), leads);
            let failed = ended
                .unwrap_or_else(|_| panic!("{how}: the run did not stop"))
                .unwrap_err()
                .to_string();
            assert!(!a.acting() && !a.serving(), "{how}: it stopped acting");
            assert_eq!(store.holder_now(), None, "{how}: the lease is handed back");
            assert!(!port.can_serve(), "{how}: the port no longer serves");
            assert!(failed.contains(said), "{how}: {failed}");
            assert!(failed.contains("gave the lease back"), "{how}: {failed}");
        }
    }

    /// A stop by SIGTERM while the door's server runs, through the
    /// command's wiring: the run stops, hands the lease back, and the
    /// result is no error; the server is stopped.
    #[tokio::test]
    async fn a_stop_while_the_door_s_server_runs_is_no_error() {
        use tenir_sessions::leader::memory::Memory;

        let store = Memory::new();
        let timing = Timing::default();
        let port = port_that_serves();
        let a = Arc::new(leadership(
            store.holder("driver-a", timing.duration),
            timing,
            &port,
        ));
        let door = tokio::spawn(std::future::pending::<Result<(), String>>());
        let server = door.abort_handle();
        let (term, termed) = oneshot::channel::<()>();
        let stopped = async {
            let _ = termed.await;
        };
        let wired = run_beside_the_door(door, port, stopped, |stop| {
            let a = a.clone();
            async move { a.run(stop, |_| {}).await }
        });
        let leads = async {
            a.first_look().await;
            assert!(a.acting());
            term.send(()).unwrap();
        };
        let (ended, ()) = tokio::join!(tokio::time::timeout(Duration::from_secs(10), wired), leads);
        ended.expect("the run stops").expect("a stop is no error");
        assert!(!a.acting());
        assert_eq!(store.holder_now(), None, "the lease is handed back");
        tokio::task::yield_now().await;
        assert!(server.is_finished(), "the server is stopped");
    }

    /// S41 a (design 19.9): a replica whose port for the door cannot serve
    /// does not take the lease. Two replicas race for a free lease; A has
    /// no usable files, and though it looks first it never holds the lease,
    /// and is ready by its looks (the probes' other rule still makes it
    /// unready); B takes it. Once A's files can be used, it takes a lease
    /// that is free. In real time: a replica that does not act looks every
    /// second.
    #[tokio::test]
    async fn a_replica_whose_door_port_cannot_serve_does_not_take_the_lease() {
        use tenir_sessions::leader::memory::Memory;

        let store = Memory::new();
        let timing = Timing::default();
        let dir = tempfile::tempdir().unwrap();
        let files = door_files(dir.path());
        let good = std::fs::read(&files.bundle).unwrap();
        std::fs::write(&files.bundle, "not a bundle").unwrap();
        let tls = Arc::new(Tls::new(files.clone()));
        assert!(tls.reload().is_err());
        let a_port = DoorPort::new(tls.clone());
        let a = Arc::new(leadership(
            store.holder("driver-a", timing.duration),
            timing,
            &a_port,
        ));
        let b = Arc::new(leadership(
            store.holder("driver-b", timing.duration),
            timing,
            &port_that_serves(),
        ));
        let run = |l: Arc<Leadership<tenir_sessions::leader::memory::MemoryLease>>| {
            let (stop, stopped) = oneshot::channel::<()>();
            let running = tokio::spawn(async move {
                l.run(
                    async {
                        let _ = stopped.await;
                    },
                    |e| panic!("the lease: {e}"),
                )
                .await;
            });
            (stop, running)
        };
        let (stop_a, running_a) = run(a.clone());
        a.first_look().await;
        let (stop_b, running_b) = run(b.clone());
        b.first_look().await;
        assert!(b.acting(), "B takes the free lease at its first look");
        for _ in 0..25 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(!a.acting(), "A never takes the lease");
            assert!(a.ready(), "A still looks, with an answer");
        }
        assert!(b.acting());
        assert_eq!(store.holder_now().as_deref(), Some("driver-b"));
        stop_b.send(()).unwrap();
        running_b.await.unwrap();
        for _ in 0..25 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(!a.acting(), "A takes no lease handed back");
        }
        assert!(store.holder_now().is_none(), "a free lease stays free");
        std::fs::write(&files.bundle, &good).unwrap();
        assert!(tls.reload().unwrap());
        for _ in 0..30 {
            if a.acting() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(a.acting(), "its files can be used: it takes the free lease");
        assert_eq!(store.holder_now().as_deref(), Some("driver-a"));
        stop_a.send(()).unwrap();
        running_a.await.unwrap();
    }

    /// The start says the lead, and a lease under 15 s says on its own line
    /// that its lead is under the door's bound, and what that costs.
    #[test]
    fn a_lease_under_15_s_says_its_lead_is_under_the_door_s() {
        let timing = |seconds: &str| {
            Cli::try_parse_from([
                "session-driver",
                "--team",
                "growth",
                "--lease-seconds",
                seconds,
            ])
            .unwrap()
            .args
            .timing()
        };
        assert_eq!(short_lead(timing("15")), None);
        assert_eq!(short_lead(timing("60")), None);
        let six = short_lead(timing("6")).expect("a 6 s lease's lead is short");
        assert!(six.contains("lead of 800 ms"), "{six}");
        assert!(six.contains(&format!("{DRIVER_SERVE_LEAD_MS} ms")), "{six}");
        assert!(six.contains("never two replicas acting"), "{six}");
    }

    #[test]
    fn a_pass_is_silent_about_what_it_said_before() {
        use std::sync::Arc;

        use tenir_record::agent::AgentFile;
        use tenir_sessions::service::AgentTick;
        use tenir_sessions::{TemplateOutcome, Unusable};

        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/agents/files/release-helper.yaml"
        ))
        .unwrap();
        let file = Arc::new(AgentFile::read_for_driver(&text).unwrap());
        let tick = |made: Result<Made, Unusable>| Tick {
            leading: true,
            agents: vec![AgentTick {
                agent: Name::new("release-helper").unwrap(),
                config_map: "release-helper".into(),
                file: file.clone(),
                from_last_file: false,
                templates: Ok(vec![TemplateOutcome {
                    version: Name::new("v1").unwrap(),
                    template: Some("release-helper-1a2b3c4d".into()),
                    made,
                    warnings: Vec::new(),
                }]),
                reach: Ok(Vec::new()),
            }],
            refused: Vec::new(),
        };
        assert_eq!(lines(&tick(Ok(Made::Created))).count(), 1);
        assert_eq!(lines(&tick(Ok(Made::Existed))).count(), 0);
        let mut said = Said::default();
        said.tick(&tick(Ok(Made::Created)));
        assert_eq!(said.last.len(), 1);
        said.tick(&tick(Ok(Made::Existed)));
        assert!(said.last.is_empty());
        // A version that cannot be used is said once while it lasts.
        let other = || {
            tick(Err(Unusable::OtherAtespace {
                atespace: "support".into(),
            }))
        };
        let line: Vec<String> = lines(&other()).collect();
        assert_eq!(line.len(), 1);
        assert!(
            line[0].contains("v1") && line[0].contains("release-helper-1a2b3c4d"),
            "{line:?}"
        );
        said.tick(&other());
        said.tick(&other());
        assert_eq!(said.last.len(), 1);
    }
}
