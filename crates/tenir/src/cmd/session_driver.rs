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
//! It serves its probes in plain HTTP on `--probes` (`[::]:8080`, which
//! takes IPv4 and IPv6 alike; on a node without IPv6, `0.0.0.0:8080`), apart
//! from the door's port 9001, which serves Envoy alone (design 19.6). At most
//! [`PROBE_CONNECTIONS`] connections are open at once, and each is closed
//! [`PROBE_TIME`] after it was accepted, so a client of that port cannot
//! starve the process of file descriptors or hold a request open:
//!
//! - `GET /readyz`: 200 only while this replica holds the lease and acts,
//!   and falls before it stops acting when its lease lapses (design 19.9),
//!   so that the door's Service sends its questions to the replica that
//!   acts and to no standby. On a stop both fall at once. 503 otherwise,
//!   with why.
//! - `GET /healthz`: 200 while the loop that keeps the lease goes round,
//!   whether this replica holds the lease or not; 503 once it has stopped
//!   going round. A standby is alive.

use std::collections::BTreeSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::Arc;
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
use tenir_sessions::{
    ConfigMaps, Driver, EgressOutcome, KubeLease, Leadership, Lease, Made, ReachOutcome, Service,
    Tick, Timing,
};
use tenir_substrate::control::{Config, Control};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// How many connections the probes keep open at once. A further one waits
/// in the kernel's backlog, not in this process.
pub const PROBE_CONNECTIONS: usize = 32;

/// How long a connection to the probes stays open, from when it was
/// accepted: a probe is one request, answered at once.
pub const PROBE_TIME: Duration = Duration::from_secs(5);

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
    /// stops acting a third before it runs out. A replica that does not hold
    /// it looks every second.
    #[arg(long, default_value_t = 15, value_parser = lease_seconds)]
    pub lease_seconds: u64,
    /// Where the probes listen, in plain HTTP: `/readyz` and `/healthz`.
    /// `[::]` takes IPv4 too, and falls back to `0.0.0.0` on a node without
    /// IPv6.
    #[arg(long, env = "TENIR_PROBES", default_value = "[::]:8080")]
    pub probes: SocketAddr,
    /// Seconds between passes over the team's agents.
    #[arg(long, default_value_t = 30)]
    pub tick: u64,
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
        let duration = Duration::from_secs(self.lease_seconds);
        let renew_every = duration / 3;
        Timing {
            duration,
            renew_every,
            attempt: renew_every / 2,
            margin: duration / 3,
            look_every: Duration::from_secs(1),
            ready_lead: renew_every * 2 / 5,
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
        let writer = Writer::in_cluster(Scope::tenir())
            .await
            .context("the cluster, from inside")?;
        let reader = Reader::in_cluster().context("the cluster, from inside")?;
        let lease = KubeLease::new(writer, &namespace, &args.lease, &holder, timing);
        let leadership = Arc::new(Leadership::new(lease, timing));
        let listener = bind_probes(args.probes)
            .await
            .with_context(|| format!("listening for the probes on {}", args.probes))?;
        let probes = tokio::spawn(
            axum::serve(
                Bounded::new(listener, PROBE_CONNECTIONS, PROBE_TIME),
                probes(leadership.clone()),
            )
            .into_future(),
        );
        let driver = Arc::new(Driver::new(control, &team, leadership));
        let service = Service::new(driver, ConfigMaps::new(reader, &namespace));
        eprintln!(
            "tenir session-driver {} serves team {team} from {namespace}, a pass every {}s",
            env!("CARGO_PKG_VERSION"),
            args.tick
        );
        let mut said = Said::default();
        service
            .run(
                Duration::from_secs(args.tick),
                super::stopped(),
                |tick| match tick {
                    Ok(tick) => said.tick(&tick),
                    Err(e) => said.line(format!("a pass failed: {e}")),
                },
                |e| eprintln!("tenir session-driver: the lease: {e}"),
            )
            .await;
        eprintln!("tenir session-driver: stopped, and gave the lease back");
        probes.abort();
        anyhow::Ok(())
    })?;
    Ok(ExitCode::SUCCESS)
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

/// The probes' listener: at most `open` connections at once, each closed
/// `time` after it was accepted. A connection over the limit waits in the
/// kernel's backlog until one closes.
struct Bounded {
    listener: TcpListener,
    open: Arc<Semaphore>,
    time: Duration,
}

impl Bounded {
    fn new(listener: TcpListener, open: usize, time: Duration) -> Self {
        Self {
            listener,
            open: Arc::new(Semaphore::new(open)),
            time,
        }
    }
}

impl axum::serve::Listener for Bounded {
    type Io = Timed;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Timed, SocketAddr) {
        let permit = self
            .open
            .clone()
            .acquire_owned()
            .await
            .expect("the probes' semaphore is never closed");
        let (io, at) = axum::serve::Listener::accept(&mut self.listener).await;
        (
            Timed {
                io,
                ends: Box::pin(tokio::time::sleep(self.time)),
                _open: permit,
            },
            at,
        )
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}

/// A connection to the probes, which fails once its time is up and frees
/// its place when it is dropped.
struct Timed {
    io: TcpStream,
    ends: Pin<Box<tokio::time::Sleep>>,
    _open: OwnedSemaphorePermit,
}

impl Timed {
    fn over(&mut self, cx: &mut TaskContext<'_>) -> Option<io::Error> {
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
        Pin::new(&mut this.io).poll_read(cx, buf)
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

/// The probes of a replica: `/readyz` follows the lease, `/healthz` does
/// not.
fn probes<L: Lease>(leadership: Arc<Leadership<L>>) -> Router {
    Router::new()
        .route("/readyz", get(readyz::<L>))
        .route("/healthz", get(healthz::<L>))
        .with_state(leadership)
}

async fn readyz<L: Lease>(State(leadership): State<Arc<Leadership<L>>>) -> Response {
    if leadership.ready() {
        (
            StatusCode::OK,
            "ready: this replica holds the lease and acts\n",
        )
            .into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "not ready: this replica does not hold the lease, or is about to stop acting\n",
        )
            .into_response()
    }
}

async fn healthz<L: Lease>(State(leadership): State<Arc<Leadership<L>>>) -> Response {
    if leadership.alive() {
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
/// it changes, not on every pass. Each line is what a later release writes
/// as an Event.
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
        assert_eq!(timing.ready_lead, Duration::from_secs(2));
        assert_eq!(timing.attempt, Duration::from_millis(2500));
        assert_eq!(a.tick, 30);
        assert_eq!(a.probes, "[::]:8080".parse::<SocketAddr>().unwrap());
        // The pod's namespace, when it says one.
        let cli =
            Cli::try_parse_from(["x", "--team", "growth", "--namespace", "elsewhere"]).unwrap();
        assert_eq!(cli.args.namespace(), "elsewhere");
        assert!(Cli::try_parse_from(["x"]).is_err(), "a team is required");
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
            // Workable: renewed with a margin, and ready falls before
            // acting, not at each renewal.
            assert!(t.renew_every + t.margin < t.duration, "{n}");
            assert!(t.ready_lead > Duration::ZERO, "{n}");
            assert!(t.ready_lead < t.duration - t.margin - t.renew_every, "{n}");
            // A renewal given up is tried again before readiness falls.
            assert!(
                t.renew_every + t.attempt < t.duration - t.margin - t.ready_lead,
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

    /// S35 d: the probes listen on `[::]` and an IPv4 client reaches them as
    /// an IPv6 one does.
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
                Bounded::new(listener, PROBE_CONNECTIONS, PROBE_TIME),
                probes(a),
            )
            .into_future(),
        );
        let http = reqwest::Client::new();
        let mut reached = vec![format!("http://127.0.0.1:{}/healthz", at.port())];
        if at.is_ipv6() {
            reached.push(format!("http://[::1]:{}/healthz", at.port()));
        } else {
            eprintln!("this machine has no IPv6: the probes fell back to {at}");
        }
        for url in reached {
            let status = http.get(&url).send().await.unwrap().status();
            assert_eq!(status.as_u16(), 200, "{url}");
        }
    }

    /// S35 d: the probe server keeps at most its limit of connections open,
    /// and closes each after its time, so that clients that open
    /// connections and send nothing cannot hold it. Here 2 at once and
    /// 500 ms (in real time: the sockets are real), so the request that
    /// waits is answered once the idle two are closed, and not before.
    #[tokio::test]
    async fn the_probes_hold_a_bounded_number_of_connections_for_a_bounded_time() {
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
        tokio::spawn(axum::serve(Bounded::new(listener, 2, time), probes(a)).into_future());
        let opened = tokio::time::Instant::now();
        let mut idle = Vec::new();
        for _ in 0..2 {
            idle.push(TcpStream::connect(at).await.unwrap());
        }
        let answered = reqwest::Client::new()
            .get(format!("http://{at}/healthz"))
            .send()
            .await
            .unwrap();
        assert_eq!(answered.status().as_u16(), 200);
        assert!(
            opened.elapsed() >= time,
            "answered after {:?}, while two idle connections held both places",
            opened.elapsed()
        );
        // The idle ones were closed by the server.
        for mut idle in idle {
            let mut byte = [0u8; 1];
            let read = tokio::time::timeout(Duration::from_secs(10), idle.read(&mut byte))
                .await
                .expect("closed within its time");
            assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
        }
    }

    /// S13: `/readyz` is 200 only while this replica holds the lease and
    /// acts, and falls when it stops; `/healthz` does not follow the lease.
    #[tokio::test]
    async fn the_probes_follow_the_lease_and_liveness_does_not() {
        use tenir_sessions::leader::memory::Memory;

        let store = Memory::new();
        let timing = Timing::default();
        let a = Arc::new(Leadership::new(
            store.holder("driver-a", timing.duration),
            timing,
        ));
        let b = Arc::new(Leadership::new(
            store.holder("driver-b", timing.duration),
            timing,
        ));
        let serve = |l: Arc<Leadership<_>>| async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let at = listener.local_addr().unwrap();
            tokio::spawn(axum::serve(listener, probes(l)).into_future());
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
            "before the lease"
        );
        assert_eq!(status(format!("{at_a}/healthz")).await, 200);
        a.renew().await.unwrap();
        b.renew().await.unwrap();
        assert_eq!(status(format!("{at_a}/readyz")).await, 200);
        assert_eq!(status(format!("{at_b}/readyz")).await, 503, "the standby");
        assert_eq!(
            status(format!("{at_b}/healthz")).await,
            200,
            "a standby lives"
        );
        a.stop();
        assert_eq!(status(format!("{at_a}/readyz")).await, 503, "stopped");
        assert_eq!(status(format!("{at_a}/healthz")).await, 200);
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
