// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The door's server against the in-process stand-in of Substrate, asked
//! over TLS by a gRPC client that plays the door: each question shaped as
//! the real Envoy sent them in CI's job `door` (run 48453478396,
//! `driver-growth/checks.jsonl`): the route in the context, the request's
//! headers, and the verified claims under `pod_claims` or `actor_claims` in
//! the JWT filter's metadata.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use prost_types::value::Kind as ValueKind;
use prost_types::{Struct, Value};
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair, SanType, string::Ia5String,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use tenir_record::agent::DriverFile;
use tenir_substrate::control::Control;
use tenir_substrate::fake::{Fake, Serving};
use tokio::net::{TcpListener, TcpStream};
use tonic::Code;
use tonic::transport::{Channel, Endpoint, Uri};

use super::envoy::access_log::access_log_service_client::AccessLogServiceClient;
use super::envoy::authorization::authorization_client::AuthorizationClient;
use super::envoy::health::health_client::HealthClient;
use super::envoy::*;
use super::tls::{Tls, TlsFiles};
use super::*;
use crate::driver::tests::{control_config, driver_of, notes, notes_file};
use crate::leader::memory::{Memory, MemoryLease};
use crate::leader::{Leadership, Timing};
use crate::testing::read;

const DOOR: &str = super::tls::DOOR_IDENTITY;
const HOST: &str = "session-driver.tenir-runs-growth.svc";
/// A listed pod, `pod:support/helpdesk`, and a listed task's run,
/// `support/nightly-triage`.
const LISTED_POD: &str = "system:serviceaccount:support:helpdesk";
const LISTED_ACTOR: &str = "actor/support/nightly-triage--20261210t101500-1a2b";
/// A pod the agent does not list, as in CI's job.
const UNLISTED_POD: &str = "system:serviceaccount:helpdesk:portal";

/// A CA, and the certificates it signs: the driver's for its Service's
/// name, the door's for its identity, and one for another identity; and a
/// certificate for the door's identity from another CA.
struct Pki {
    ca: String,
    bundle: String,
    door: (Vec<CertificateDer<'static>>, Vec<u8>),
    other_identity: (Vec<CertificateDer<'static>>, Vec<u8>),
    other_ca: (Vec<CertificateDer<'static>>, Vec<u8>),
}

fn authority() -> CertifiedIssuer<'static, KeyPair> {
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap()
}

fn client_of(
    authority: &CertifiedIssuer<'static, KeyPair>,
    uri: &str,
) -> (Vec<CertificateDer<'static>>, Vec<u8>) {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.subject_alt_names = vec![SanType::URI(Ia5String::try_from(uri).unwrap())];
    let cert = params.signed_by(&key, authority).unwrap();
    (vec![cert.der().clone()], key.serialize_der())
}

fn pki() -> Pki {
    let ca = authority();
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec![HOST.to_owned()])
        .unwrap()
        .signed_by(&key, &ca)
        .unwrap();
    let elsewhere = authority();
    Pki {
        ca: ca.as_ref().pem(),
        bundle: format!("{}{}", key.serialize_pem(), leaf.pem()),
        door: client_of(&ca, DOOR),
        other_identity: client_of(&ca, "spiffe://cluster.local/ns/tenir-door/sa/other"),
        other_ca: client_of(&elsewhere, DOOR),
    }
}

/// The driver of team `growth`, holding the lease, serving `notes` behind
/// the door's server on a local port.
struct Rig {
    fake: Fake,
    lease: Memory,
    control: Control,
    driver: Arc<Driver<MemoryLease>>,
    door: Door<MemoryLease>,
    pki: Pki,
    address: SocketAddr,
    dir: tempfile::TempDir,
    tls: Arc<Tls>,
    _serving: Serving,
}

async fn serve(door: Door<MemoryLease>, tls: Arc<Tls>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(door.serve(listener, tls, std::future::pending()));
    address
}

async fn rig_with(file: DriverFile) -> Rig {
    rig_tuned(file, |_| {}).await
}

/// A rig whose driver `tune` sets before the door takes it.
async fn rig_tuned(file: DriverFile, tune: impl FnOnce(&mut Driver<MemoryLease>)) -> Rig {
    rig_of(Arc::new(Fixed::of([file])), tune).await
}

/// A rig whose server serves the files `agents` gives.
async fn rig_of(agents: Arc<dyn Agents>, tune: impl FnOnce(&mut Driver<MemoryLease>)) -> Rig {
    let fake = Fake::new();
    fake.add_worker("w1", tenir_substrate::control::ate::WorkerState::Active);
    let serving = fake.serve().await;
    let control = Control::connect(&control_config(&serving.uri))
        .await
        .unwrap();
    let lease = Memory::new();
    let mut driver = driver_of(&control, &lease, "driver-a").await;
    tune(&mut driver);
    let driver = Arc::new(driver);
    let door = Door::new(driver.clone(), agents);
    let pki = pki();
    let dir = tempfile::tempdir().unwrap();
    let files = TlsFiles {
        bundle: dir.path().join("credential-bundle.pem"),
        client_ca: dir.path().join("trust-bundle.pem"),
        client_identity: DOOR.to_owned(),
    };
    std::fs::write(&files.bundle, &pki.bundle).unwrap();
    std::fs::write(&files.client_ca, &pki.ca).unwrap();
    let tls = Arc::new(Tls::new(files));
    assert!(tls.reload().unwrap());
    let address = serve(door.clone(), tls.clone()).await;
    Rig {
        fake,
        lease,
        control,
        driver,
        door,
        pki,
        address,
        dir,
        tls,
        _serving: serving,
    }
}

async fn rig() -> Rig {
    rig_with(notes()).await
}

/// A channel to the server over TLS, verifying it by the Service's name, as
/// the door does, with `client` as the client's certificate.
async fn channel_to(
    address: SocketAddr,
    ca: &str,
    client: Option<&(Vec<CertificateDer<'static>>, Vec<u8>)>,
) -> Result<Channel, tonic::transport::Error> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(ca.as_bytes()) {
        roots.add(cert.unwrap()).unwrap();
    }
    let builder = rustls::ClientConfig::builder_with_provider(tls::provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots);
    let mut config = match client {
        Some((chain, key)) => builder
            .with_client_auth_cert(
                chain.clone(),
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.clone())),
            )
            .unwrap(),
        None => builder.with_no_client_auth(),
    };
    config.alpn_protocols = vec![b"h2".to_vec()];
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    Endpoint::from_static("http://session-driver.tenir-runs-growth.svc")
        .connect_with_connector(tower::service_fn(move |_: Uri| {
            let connector = connector.clone();
            async move {
                let tcp = TcpStream::connect(address).await?;
                let tls = connector
                    .connect(ServerName::try_from(HOST).unwrap(), tcp)
                    .await?;
                Ok::<_, io::Error>(hyper_util::rt::TokioIo::new(tls))
            }
        }))
        .await
}

impl Rig {
    async fn channel(&self) -> Channel {
        channel_to(self.address, &self.pki.ca, Some(&self.pki.door))
            .await
            .unwrap()
    }

    async fn ask(&self, question: CheckRequest) -> CheckResponse {
        AuthorizationClient::new(self.channel().await)
            .check(question)
            .await
            .unwrap()
            .into_inner()
    }

    async fn health(&self) -> Result<i32, tonic::Status> {
        HealthClient::new(self.channel().await)
            .check(HealthCheckRequest {
                service: DRIVER_HEALTH_SERVICE.to_owned(),
            })
            .await
            .map(|r| r.into_inner().status)
    }

    fn actor_of(&self, question: &CheckRequest) -> String {
        let http = question
            .attributes
            .as_ref()
            .unwrap()
            .request
            .as_ref()
            .unwrap()
            .http
            .as_ref()
            .unwrap();
        let file = notes();
        let caller = caller_of(question);
        let ask = Ask {
            caller: &caller,
            route: &Route::Serving,
            session: http.headers.get(SESSION_HEADER).map(String::as_str),
            tenant: None,
        };
        self.driver.admit(&file, &ask).unwrap().actor
    }
}

/// The caller a question's claims name, read as the server reads them.
fn caller_of(question: &CheckRequest) -> VerifiedCaller {
    let claims = question
        .attributes
        .as_ref()
        .unwrap()
        .metadata_context
        .as_ref()
        .unwrap();
    let claims = claims.filter_metadata.get(CLAIMS_NAMESPACE);
    VerifiedCaller::from_door(DoorClaims {
        pod: token_of(claims, Issuer::ApiServer).unwrap(),
        actor: token_of(claims, Issuer::Substrate).unwrap(),
    })
    .unwrap()
}

fn string(s: &str) -> Value {
    Value {
        kind: Some(ValueKind::StringValue(s.to_owned())),
    }
}

fn number(n: f64) -> Value {
    Value {
        kind: Some(ValueKind::NumberValue(n)),
    }
}

fn object(fields: &[(&str, Value)]) -> Value {
    Value {
        kind: Some(ValueKind::StructValue(Struct {
            fields: fields
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
        })),
    }
}

/// When the tests' tokens were issued.
const ISSUED: f64 = 1_796_949_610.0;

/// A projected token's binding, as the API server writes it: namespace,
/// node, pod and service account.
fn bound_to_a_pod() -> Value {
    let named = |name: &str, uid: &str| object(&[("name", string(name)), ("uid", string(uid))]);
    object(&[
        ("namespace", string("support")),
        (
            "node",
            named("node-1", "646e7c5e-32d6-4d42-9dbd-e504e6cbe6b1"),
        ),
        (
            "pod",
            named("helpdesk-7d9f", "5e0bd49b-f040-43b0-99b7-22765a53f7f3"),
        ),
        (
            "serviceaccount",
            named("helpdesk", "14ee3fa4-a7e2-420f-9f9a-dbc4507c3798"),
        ),
    ])
}

/// The claims a token of `issuer` with subject `sub` gives, as the door's
/// JWT filter hands them over, its numbers as doubles: `sub` absent when
/// `None`; a pod's projected by the kubelet by default (one hour, bound to
/// its pod), an actor's as the gateway mints it for Tenir's rule (900 s).
fn claims(sub: Option<&str>, issuer: &str) -> Value {
    let pod = !issuer.contains("ate-system");
    let mut fields = vec![
        ("iss", string(issuer)),
        (
            "aud",
            Value {
                kind: Some(ValueKind::ListValue(prost_types::ListValue {
                    values: vec![string("https://agents.tenir-door.svc")],
                })),
            },
        ),
        ("iat", number(ISSUED)),
        ("nbf", number(if pod { ISSUED } else { ISSUED - 300.0 })),
        ("exp", number(ISSUED + if pod { 3600.0 } else { 900.0 })),
    ];
    if pod {
        fields.push(("kubernetes.io", bound_to_a_pod()));
    }
    if let Some(sub) = sub {
        fields.push(("sub", string(sub)));
    }
    object(&fields)
}

/// [`claims`] of a pod's token, with `change` made to its fields.
fn pod_claims_with(change: impl FnOnce(&mut Struct)) -> Value {
    let mut value = claims(
        Some(LISTED_POD),
        "https://kubernetes.default.svc.cluster.local",
    );
    let Some(ValueKind::StructValue(fields)) = &mut value.kind else {
        unreachable!()
    };
    change(fields);
    value
}

/// Which claims the door hands over.
enum Claims<'a> {
    Pod(&'a str),
    Actor(&'a str),
    Both,
    Neither,
    PodWithoutSub,
    /// These claims of a pod's token.
    PodToken(Value),
}

/// A question as the door asks it, for `path` on `route`, with `headers`.
fn question(route: &str, path: &str, who: Claims<'_>, headers: &[(&str, &str)]) -> CheckRequest {
    let mut keys = std::collections::BTreeMap::new();
    let pod_issuer = "https://kubernetes.default.svc.cluster.local";
    let actor_issuer = "https://idp.ate-system.svc";
    match who {
        Claims::Pod(sub) => {
            keys.insert(POD_CLAIMS_KEY.to_owned(), claims(Some(sub), pod_issuer));
        }
        Claims::Actor(sub) => {
            keys.insert(ACTOR_CLAIMS_KEY.to_owned(), claims(Some(sub), actor_issuer));
        }
        Claims::Both => {
            keys.insert(
                POD_CLAIMS_KEY.to_owned(),
                claims(Some(LISTED_POD), pod_issuer),
            );
            keys.insert(
                ACTOR_CLAIMS_KEY.to_owned(),
                claims(Some(LISTED_ACTOR), actor_issuer),
            );
        }
        Claims::Neither => {}
        Claims::PodWithoutSub => {
            keys.insert(POD_CLAIMS_KEY.to_owned(), claims(None, pod_issuer));
        }
        Claims::PodToken(value) => {
            keys.insert(POD_CLAIMS_KEY.to_owned(), value);
        }
    }
    let mut all = std::collections::HashMap::from([
        (":authority".to_owned(), "127.0.0.1:8443".to_owned()),
        (":method".to_owned(), "GET".to_owned()),
        (":path".to_owned(), path.to_owned()),
        (":scheme".to_owned(), "https".to_owned()),
        ("x-forwarded-proto".to_owned(), "https".to_owned()),
        (
            "x-request-id".to_owned(),
            format!("{}", REQUEST_IDS.fetch_add(1, Ordering::Relaxed)),
        ),
    ]);
    for (k, v) in headers {
        all.insert((*k).to_owned(), (*v).to_owned());
    }
    CheckRequest {
        attributes: Some(AttributeContext {
            request: Some(super::envoy::Request {
                http: Some(HttpRequest {
                    id: String::new(),
                    method: "GET".to_owned(),
                    headers: all,
                    path: path.to_owned(),
                }),
            }),
            context_extensions: std::collections::HashMap::from([(
                ROUTE_CONTEXT.to_owned(),
                route.to_owned(),
            )]),
            metadata_context: Some(Metadata {
                filter_metadata: std::collections::HashMap::from([(
                    CLAIMS_NAMESPACE.to_owned(),
                    Struct { fields: keys },
                )]),
            }),
        }),
    }
}

static REQUEST_IDS: AtomicU64 = AtomicU64::new(1);
const POD_CLAIMS_KEY: &str = crate::caller::POD_CLAIMS;
const ACTOR_CLAIMS_KEY: &str = crate::caller::ACTOR_CLAIMS;

/// `notes` on its serving route, for a listed pod, in session `s1`.
fn serving(path_rest: &str, who: Claims<'_>, session: Option<&str>) -> CheckRequest {
    let headers: Vec<(&str, &str)> = session
        .map(|s| vec![(SESSION_HEADER, s)])
        .unwrap_or_default();
    question(
        "growth/notes",
        &format!("/growth/notes/{path_rest}"),
        who,
        &headers,
    )
}

/// The target an allowed answer sets, and nothing else: `None` for a
/// refusal.
fn target(response: &CheckResponse) -> Option<String> {
    match &response.http_response {
        Some(HttpResponse::OkResponse(ok)) => {
            assert_eq!(response.status.as_ref().unwrap().code, RPC_OK);
            assert_eq!(ok.headers.len(), 1, "an allowed answer sets one header");
            let h = ok.headers[0].header.as_ref().unwrap();
            assert_eq!(h.key, TARGET_HEADER);
            assert_eq!(ok.headers[0].append_action, OVERWRITE_IF_EXISTS_OR_ADD);
            Some(h.value.clone())
        }
        _ => None,
    }
}

/// A refusal's status, body and `Retry-After`.
fn refusal(response: &CheckResponse) -> (i32, String, Option<String>) {
    match &response.http_response {
        Some(HttpResponse::DeniedResponse(denied)) => {
            assert_ne!(response.status.as_ref().unwrap().code, RPC_OK);
            let header = |name: &str| {
                denied
                    .headers
                    .iter()
                    .filter_map(|h| h.header.as_ref())
                    .find(|h| h.key == name)
                    .map(|h| h.value.clone())
            };
            assert!(
                denied
                    .headers
                    .iter()
                    .filter_map(|h| h.header.as_ref())
                    .all(|h| h.key == "content-type" || h.key == "retry-after"),
                "a refusal sets no other header: {:?}",
                denied.headers
            );
            assert!(header(TARGET_HEADER).is_none());
            (
                denied.status.as_ref().unwrap().code,
                denied.body.clone(),
                header("retry-after"),
            )
        }
        other => panic!("not a refusal: {other:?}"),
    }
}

#[tokio::test]
async fn a_listed_caller_s_session_is_opened_once_and_named_in_the_one_header() {
    let r = rig().await;
    let q = serving("whoami", Claims::Pod(LISTED_POD), Some("s1"));
    let actor = r.actor_of(&q);
    let first = r.ask(q.clone()).await;
    assert_eq!(target(&first), Some(format!("growth/{actor}")));
    let second = r
        .ask(serving("whoami", Claims::Pod(LISTED_POD), Some("s1")))
        .await;
    assert_eq!(target(&second), Some(format!("growth/{actor}")));
    assert_eq!(r.fake.count("CreateActor"), 1);
    // A second listed caller with the same session name has its own.
    let other = r
        .ask(serving("whoami", Claims::Actor(LISTED_ACTOR), Some("s1")))
        .await;
    let other = target(&other).unwrap();
    assert_ne!(other, format!("growth/{actor}"));
    assert!(other.starts_with("growth/notes--"), "{other}");
    assert_eq!(r.fake.count("CreateActor"), 2);
}

#[tokio::test]
async fn a_known_session_is_answered_with_no_call_to_substrate() {
    let r = rig().await;
    let q = serving("whoami", Claims::Pod(LISTED_POD), Some("s1"));
    let actor = r.actor_of(&q);
    assert!(target(&r.ask(q).await).is_some());
    assert!(r.door.knows(&actor));
    r.fake.forget_calls();
    for _ in 0..3 {
        let again = r
            .ask(serving("whoami", Claims::Pod(LISTED_POD), Some("s1")))
            .await;
        assert_eq!(target(&again), Some(format!("growth/{actor}")));
    }
    assert_eq!(r.fake.calls(), Vec::<String>::new(), "no call to Substrate");
    assert!(r.door.stats().from_memory >= 3);
}

#[tokio::test]
async fn a_session_that_exists_but_is_not_known_is_found_and_kept() {
    let r = rig().await;
    let q = serving("whoami", Claims::Pod(LISTED_POD), Some("s1"));
    // Opened by the driver alone, as by another replica before a handover.
    let caller = caller_of(&q);
    let file = notes();
    let ask = Ask {
        caller: &caller,
        route: &Route::Serving,
        session: Some("s1"),
        tenant: None,
    };
    r.driver.open_session(&file, &ask).await.unwrap();
    r.fake.forget_calls();
    assert!(target(&r.ask(q).await).is_some());
    assert_eq!(r.fake.count("CreateActor"), 0);
    assert_eq!(r.fake.count("GetActor"), 1);
    assert_eq!(r.fake.count("GetActorEgressPolicy"), 1);
}

#[tokio::test]
async fn ten_questions_for_one_new_session_make_one_actor() {
    let r = rig().await;
    r.fake.delay("CreateActor", Duration::from_millis(300));
    let channel = r.channel().await;
    let asks = (0..10).map(|_| {
        let mut client = AuthorizationClient::new(channel.clone());
        async move {
            client
                .check(serving("whoami", Claims::Pod(LISTED_POD), Some("burst")))
                .await
                .unwrap()
                .into_inner()
        }
    });
    let answers = futures::future::join_all(asks).await;
    let targets: std::collections::BTreeSet<_> =
        answers.iter().map(|a| target(a).unwrap()).collect();
    assert_eq!(targets.len(), 1, "{targets:?}");
    assert_eq!(r.fake.count("CreateActor"), 1);
    assert_eq!(r.door.opening(), 0, "the open's lock is kept after it");
}

#[tokio::test]
async fn an_open_goes_on_after_envoy_gives_up_and_the_retry_finds_it() {
    let r = rig().await;
    r.fake.delay("CreateActor", Duration::from_millis(800));
    let q = serving("whoami", Claims::Pod(LISTED_POD), Some("slow"));
    let actor = r.actor_of(&q);
    // Envoy's filter sends its timeout as grpc-timeout, and gives up then.
    let mut asked = tonic::Request::new(q);
    asked.set_timeout(Duration::from_millis(200));
    let gave_up = AuthorizationClient::new(r.channel().await)
        .check(asked)
        .await;
    assert!(gave_up.is_err(), "{gave_up:?}");
    // The open goes on, and the session is kept when it ends.
    for _ in 0..50 {
        if r.door.knows(&actor) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        r.door.knows(&actor),
        "the open did not finish after the handler was dropped"
    );
    r.fake.forget_calls();
    let retry = r
        .ask(serving("whoami", Claims::Pod(LISTED_POD), Some("slow")))
        .await;
    assert_eq!(target(&retry), Some(format!("growth/{actor}")));
    assert_eq!(r.fake.calls(), Vec::<String>::new());
    assert_eq!(r.door.stats().opened, 1);
}

/// With a slow Agent Substrate, the reads before an open, and the
/// find of a session that exists but is not in memory (as after a change of
/// the leading replica), outlast Envoy's deadline. They go on after Envoy
/// gives up, and the retry finds the session in memory.
#[tokio::test]
async fn a_find_that_outlasts_envoy_goes_on_and_the_retry_finds_the_session() {
    let r = rig().await;
    // One session that exists and the server does not hold, as another
    // replica opened it before a handover, and one that is new.
    let there = serving("whoami", Claims::Pod(LISTED_POD), Some("there"));
    let caller = caller_of(&there);
    let file = notes();
    let ask = Ask {
        caller: &caller,
        route: &Route::Serving,
        session: Some("there"),
        tenant: None,
    };
    r.driver.open_session(&file, &ask).await.unwrap();
    let new = serving("whoami", Claims::Pod(LISTED_POD), Some("new"));
    // Each read takes longer than Envoy waits: the two together twice as
    // long.
    r.fake.delay("GetActor", Duration::from_millis(400));
    r.fake
        .delay("GetActorEgressPolicy", Duration::from_millis(400));
    for q in [there, new] {
        let actor = r.actor_of(&q);
        let mut asked = tonic::Request::new(q.clone());
        asked.set_timeout(Duration::from_millis(200));
        let gave_up = AuthorizationClient::new(r.channel().await)
            .check(asked)
            .await;
        assert!(gave_up.is_err(), "{gave_up:?}");
        // A retry while the work is under way waits on it, and is let in.
        let retried = r.ask(q.clone()).await;
        assert_eq!(target(&retried), Some(format!("growth/{actor}")));
        assert!(r.door.knows(&actor), "the find did not keep the session");
        r.fake.forget_calls();
        let again = r.ask(q).await;
        assert_eq!(target(&again), Some(format!("growth/{actor}")));
        assert_eq!(r.fake.calls(), Vec::<String>::new(), "from memory");
    }
    assert_eq!(r.door.opening(), 0);
}

/// Envoy gives up on every question while the find runs, as with a
/// Substrate slower than the door's deadline on each try: the find still
/// ends, once, and a later retry is let in from memory.
#[tokio::test]
async fn retries_that_envoy_gives_up_on_do_not_start_the_find_again() {
    let r = rig().await;
    r.fake.delay("GetActor", Duration::from_millis(500));
    r.fake
        .delay("GetActorEgressPolicy", Duration::from_millis(500));
    let q = serving("whoami", Claims::Pod(LISTED_POD), Some("slow-reads"));
    let actor = r.actor_of(&q);
    for _ in 0..4 {
        let mut asked = tonic::Request::new(q.clone());
        asked.set_timeout(Duration::from_millis(150));
        let gave_up = AuthorizationClient::new(r.channel().await)
            .check(asked)
            .await;
        assert!(gave_up.is_err(), "{gave_up:?}");
    }
    for _ in 0..100 {
        if r.door.knows(&actor) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(r.door.knows(&actor), "no try reached the open");
    assert_eq!(r.fake.count("CreateActor"), 1);
    let retry = r.ask(q).await;
    assert_eq!(target(&retry), Some(format!("growth/{actor}")));
}

/// While Agent Substrate does not answer, the
/// questions Envoy gives up on leave at most one task for each session's
/// name, whatever their number; the ones that waited go with their
/// questions, and nothing is left once Substrate answers.
#[tokio::test]
async fn questions_while_substrate_does_not_answer_leave_one_task_for_each_name() {
    let r = rig().await;
    r.fake.delay("GetActor", Duration::from_secs(3));
    let channel = r.channel().await;
    let given_up = |names: Vec<String>| {
        let channel = channel.clone();
        async move {
            let asks = names.into_iter().map(|name| {
                let mut client = AuthorizationClient::new(channel.clone());
                async move {
                    let mut asked = tonic::Request::new(serving(
                        "whoami",
                        Claims::Pod(LISTED_POD),
                        Some(&name),
                    ));
                    asked.set_timeout(Duration::from_millis(100));
                    client.check(asked).await
                }
            });
            for answer in futures::future::join_all(asks).await {
                assert!(answer.is_err(), "{answer:?}");
            }
        }
    };
    // Forty questions for one name, in two waves: one task.
    for _ in 0..2 {
        given_up(vec!["stuck".to_owned(); 20]).await;
    }
    assert_eq!(r.door.detached(), 1, "one task for one name");
    assert_eq!(r.door.opening(), 1);
    assert_eq!(r.fake.count("GetActor"), 1, "one find");
    // Five names, four questions each: one task for each name, the first
    // one's included, and fewer than the questions.
    let names: Vec<String> = (0..5)
        .flat_map(|n| std::iter::repeat_n(format!("name-{n}"), 4))
        .collect();
    let asked = names.len();
    given_up(names).await;
    assert_eq!(r.door.detached(), 6, "one task for each name");
    assert!(r.door.detached() < asked);
    assert_eq!(r.door.opening(), 6);
    // Once Substrate answers, each task ends and leaves nothing.
    r.fake.delay("GetActor", Duration::ZERO);
    for _ in 0..200 {
        if r.door.detached() == 0 && r.door.opening() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(r.door.detached(), 0);
    assert_eq!(r.door.opening(), 0, "a question that waited left its lock");
    assert_eq!(r.fake.count("CreateActor"), 6);
}

/// Agents of which the driver serves none: each is "not read yet" or gone,
/// as the test sets it.
struct Unserved(Missing);

impl Agents for Unserved {
    fn agent(&self, _agent: &Name) -> Option<Arc<DriverFile>> {
        None
    }

    fn missing<'a>(
        &'a self,
        _agent: &'a Name,
        _asked: Instant,
    ) -> Pin<Box<dyn Future<Output = Missing> + Send + 'a>> {
        Box::pin(std::future::ready(self.0.clone()))
    }
}

/// An agent the driver has not read is "try later" with a fixed
/// sentence and the request's id, and only one it knows to be gone is 404.
#[tokio::test]
async fn an_agent_not_read_yet_is_503_with_retry_after_and_one_gone_404() {
    let r = rig().await;
    let q = with_id("s1", "req-7");
    let not_read = Door::new(
        r.driver.clone(),
        Arc::new(Unserved(Missing::NotRead("its file cannot be read".into()))),
    );
    let Decision::Refused(refused) = not_read.decide(&q).await else {
        panic!("allowed");
    };
    assert_eq!((refused.status, refused.retry_after), (503, Some(2)));
    assert_eq!(
        refused.body,
        "growth's session driver has not read this agent's file: try again later; the driver's log has the cause under the request id req-7"
    );
    assert!(
        !refused.body.contains("cannot be read"),
        "the cause stays in the log"
    );
    let gone = Door::new(r.driver.clone(), Arc::new(Unserved(Missing::Gone)));
    let Decision::Refused(refused) = gone.decide(&q).await else {
        panic!("allowed");
    };
    assert_eq!((refused.status, refused.retry_after), (404, None));
    assert!(
        refused.body.contains("serves no agent notes"),
        "{}",
        refused.body
    );
    assert!(r.fake.calls().is_empty(), "{:?}", r.fake.calls());
}

/// The door's own 503 when the driver does not answer says the driver's
/// `Retry-After` for a passing condition: one number in two crates.
#[test]
fn the_door_s_retry_after_without_the_driver_is_the_driver_s_own() {
    assert_eq!(
        u64::from(tenir_packs::render::door::DRIVER_RETRY_AFTER_SECONDS),
        RETRY_AFTER_SECONDS
    );
}

#[tokio::test]
async fn each_typed_refusal_has_its_status_and_no_target() {
    let mut full = notes_file();
    full.settings.sessions.max = 1;
    let r = rig_with(read(&full)).await;
    // Not listed: 403.
    let (status, body, retry) = refusal(
        &r.ask(serving("x", Claims::Pod(UNLISTED_POD), Some("s1")))
            .await,
    );
    assert_eq!((status, retry.as_deref()), (403, None));
    assert!(body.contains("is not among the callers of notes"), "{body}");
    // No session: 400.
    let (status, body, _) = refusal(&r.ask(serving("x", Claims::Pod(LISTED_POD), None)).await);
    assert_eq!(status, 400);
    assert!(body.contains("Tenir-Session"), "{body}");
    // A tenant to a per-session agent: 400.
    let q = question(
        "growth/notes",
        "/growth/notes/x",
        Claims::Pod(LISTED_POD),
        &[(SESSION_HEADER, "s1"), (TENANT_HEADER, "acme")],
    );
    assert_eq!(refusal(&r.ask(q).await).0, 400);
    // A bad session name: 400.
    assert_eq!(
        refusal(
            &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("a b")))
                .await
        )
        .0,
        400
    );
    // sessions.max: 429, with no Retry-After.
    assert!(
        target(
            &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("one")))
                .await
        )
        .is_some()
    );
    let (status, body, retry) = refusal(
        &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("two")))
            .await,
    );
    assert_eq!((status, retry), (429, None));
    assert!(body.contains("sessions"), "{body}");
    // A version the file does not hold, on the candidate route: 404.
    let scenario = "system:serviceaccount:tenir-runs-growth:tenir-scenario";
    let q = question(
        "growth/notes/_candidate",
        "/growth/notes/_candidate/v9/x",
        Claims::Pod(scenario),
        &[(SESSION_HEADER, "p")],
    );
    assert_eq!(refusal(&r.ask(q).await).0, 404);
    // The candidate route, for anyone else: 403.
    let q = question(
        "growth/notes/_candidate",
        "/growth/notes/_candidate/v2/x",
        Claims::Pod(LISTED_POD),
        &[(SESSION_HEADER, "p")],
    );
    assert_eq!(refusal(&r.ask(q).await).0, 403);
    // Substrate unreachable: 503, with Retry-After.
    r.fake.fail("GetActor", Code::Unavailable, "down", 10);
    let (status, _, retry) = refusal(
        &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("three")))
            .await,
    );
    assert_eq!((status, retry.as_deref()), (503, Some("2")));
    r.fake.take_refusals();
}

#[tokio::test]
async fn a_version_that_cannot_be_used_is_503_without_retry_after_and_a_retiring_agent_404() {
    let mut file = notes_file();
    file.templates[0].template.metadata.atespace = "claims".to_owned();
    let r = rig_with(read(&file)).await;
    let (status, _, retry) = refusal(
        &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("s1")))
            .await,
    );
    assert_eq!((status, retry), (503, None));
    let mut retiring = notes_file();
    retiring.retire = true;
    let r = rig_with(read(&retiring)).await;
    assert_eq!(
        refusal(
            &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("s1")))
                .await
        )
        .0,
        404
    );
}

#[tokio::test]
async fn the_caller_comes_from_exactly_one_issuer_s_claims_with_a_subject() {
    let r = rig().await;
    for (who, words) in [
        (Claims::Both, "both issuers"),
        (Claims::Neither, "no issuer"),
        (Claims::PodWithoutSub, "no subject"),
    ] {
        let (status, body, _) = refusal(&r.ask(serving("x", who, Some("s1"))).await);
        assert_eq!(status, 403, "{body}");
        assert!(body.contains(words), "{body}");
    }
    // An actor token's subject that names no workload's actor.
    let (status, _, _) = refusal(
        &r.ask(serving(
            "x",
            Claims::Actor("actor/support/nightly"),
            Some("s1"),
        ))
        .await,
    );
    assert_eq!(status, 403);
    // A header that names a caller is never read for identity.
    let q = question(
        "growth/notes",
        "/growth/notes/x",
        Claims::Pod(UNLISTED_POD),
        &[
            (SESSION_HEADER, "s1"),
            ("authorization", "Bearer x"),
            ("x-tenir-caller", "pod:support/helpdesk"),
        ],
    );
    assert_eq!(refusal(&r.ask(q).await).0, 403);
    assert_eq!(r.fake.count("CreateActor"), 0);
}

#[tokio::test]
async fn a_route_of_another_team_or_an_agent_not_held_is_refused() {
    let r = rig().await;
    let q = question(
        "claims/notes",
        "/claims/notes/x",
        Claims::Pod(LISTED_POD),
        &[(SESSION_HEADER, "s1")],
    );
    let (status, body, _) = refusal(&r.ask(q).await);
    assert_eq!(status, 403);
    assert!(body.contains("claims's"), "{body}");
    let q = question(
        "growth/other",
        "/growth/other/x",
        Claims::Pod(LISTED_POD),
        &[(SESSION_HEADER, "s1")],
    );
    assert_eq!(refusal(&r.ask(q).await).0, 404);
    // No route in the context, or a path that is not under it.
    let q = question(
        "",
        "/growth/notes/x",
        Claims::Pod(LISTED_POD),
        &[(SESSION_HEADER, "s1")],
    );
    assert_eq!(refusal(&r.ask(q).await).0, 403);
    let q = question(
        "growth/notes",
        "/growth/other/x",
        Claims::Pod(LISTED_POD),
        &[(SESSION_HEADER, "s1")],
    );
    assert_eq!(refusal(&r.ask(q).await).0, 403);
    assert_eq!(r.fake.count("CreateActor"), 0);
}

#[tokio::test]
async fn the_driver_s_own_paths_are_answered_by_the_driver_and_get_no_target() {
    let r = rig().await;
    // Any other call, and the scenario's suspend from a listed caller on
    // the serving route: not offered, in words that say what is.
    for path in ["_tenir", "_TeNiR/suspend", "%5ftEnIr", "_t%65nir/x"] {
        let (status, body, _) = refusal(
            &r.ask(serving(path, Claims::Pod(LISTED_POD), Some("s1")))
                .await,
        );
        assert_eq!(status, 501, "{path}: {body}");
        assert_eq!(
            body,
            format!(
                "{}\n",
                not_offered("growth", Some(&crate::testing::scenario()))
            ),
            "{path}"
        );
    }
    // The session's path takes DELETE alone, in any spelling.
    for path in ["_tenir/session", "%5Ftenir/session", "_TENIR/Session"] {
        let (status, _, _) = refusal(
            &r.ask(serving(path, Claims::Pod(LISTED_POD), Some("s1")))
                .await,
        );
        assert_eq!(status, 405, "{path}");
    }
    // On the candidate route too: the Job that opened a candidate session
    // ends it.
    let scenario = "system:serviceaccount:tenir-runs-growth:tenir-scenario";
    let q = question(
        "growth/notes/_candidate",
        "/growth/notes/_candidate/v2/_tenir/session",
        Claims::Pod(scenario),
        &[(SESSION_HEADER, "p")],
    );
    assert_eq!(refusal(&r.ask(q.clone()).await).0, 405);
    assert_eq!(refusal(&r.ask(with_method(q, "DELETE")).await).0, 404);
    // `_tenirx` is the agent's own path.
    assert!(
        target(
            &r.ask(serving("_tenirx", Claims::Pod(LISTED_POD), Some("s1")))
                .await
        )
        .is_some()
    );
    assert!(is_reserved("_TENIR") && is_reserved("%5F%54enir") && !is_reserved("_tenirx"));
}

#[tokio::test]
async fn the_candidate_route_opens_a_session_on_its_version_for_the_scenario_account() {
    let r = rig().await;
    let scenario = "system:serviceaccount:tenir-runs-growth:tenir-scenario";
    let q = question(
        "growth/notes/_candidate",
        "/growth/notes/_candidate/v2/whoami",
        Claims::Pod(scenario),
        &[(SESSION_HEADER, "p")],
    );
    let to = target(&r.ask(q).await).unwrap();
    assert!(to.starts_with("growth/notes--p"), "{to}");
}

#[tokio::test]
async fn a_replica_that_does_not_act_refuses_every_question() {
    let r = rig().await;
    // The standby: another replica holds the lease.
    let timing = Timing::default();
    let standby = Arc::new(Leadership::new(
        r.lease.holder("driver-b", timing.duration),
        timing,
    ));
    standby.renew().await.unwrap();
    let b = Arc::new(Driver::new(
        r.control.clone(),
        &Name::new("growth").unwrap(),
        standby,
    ));
    let door_b = Door::new(b, Arc::new(Fixed::of([notes()])));
    let address = serve(door_b.clone(), r.tls.clone()).await;
    let channel = channel_to(address, &r.pki.ca, Some(&r.pki.door))
        .await
        .unwrap();
    let answer = AuthorizationClient::new(channel.clone())
        .check(serving("x", Claims::Pod(LISTED_POD), Some("s1")))
        .await
        .unwrap()
        .into_inner();
    let (status, body, retry) = refusal(&answer);
    assert_eq!((status, retry.as_deref()), (503, Some("2")));
    assert!(body.contains("does not lead"), "{body}");
    let health = HealthClient::new(channel)
        .check(HealthCheckRequest {
            service: DRIVER_HEALTH_SERVICE.to_owned(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(health.status, NOT_SERVING);
    // The leader that stops acting refuses from then on, a known session's
    // question too.
    let q = serving("x", Claims::Pod(LISTED_POD), Some("s1"));
    assert!(target(&r.ask(q).await).is_some());
    r.driver.leadership().stop();
    let (status, _, retry) = refusal(
        &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("s1")))
            .await,
    );
    assert_eq!((status, retry.as_deref()), (503, Some("2")));
}

/// A replica that stops acting while a question waits on Substrate
/// refuses it, and does not count it in flight.
#[tokio::test]
async fn a_replica_that_stops_acting_during_an_open_refuses_the_question() {
    let r = rig().await;
    r.fake.delay("CreateActor", Duration::from_millis(600));
    let asking = tokio::spawn({
        let mut client = AuthorizationClient::new(r.channel().await);
        async move {
            client
                .check(serving("x", Claims::Pod(LISTED_POD), Some("late")))
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    r.driver.leadership().stop();
    let answer = asking.await.unwrap().unwrap().into_inner();
    assert_eq!(target(&answer), None);
    let (status, _, retry) = refusal(&answer);
    assert_eq!((status, retry.as_deref()), (503, Some("2")));
    assert_eq!(r.door.stats().allowed, 0);
    assert_eq!(r.door.stats().in_flight, 0);
}

/// The second look at the lease, after a wait, is what refuses. The
/// session exists and is not in memory, so the question finds it, and a
/// find is a read: it answers whole whether the replica acts or not. The
/// replica stops during the find, and only the look after it can refuse.
#[tokio::test]
async fn a_replica_that_stops_acting_during_a_find_refuses_the_question() {
    let r = rig().await;
    let q = serving("whoami", Claims::Pod(LISTED_POD), Some("found"));
    // Opened by the driver alone, as by another replica before a handover.
    let caller = caller_of(&q);
    let file = notes();
    let ask = Ask {
        caller: &caller,
        route: &Route::Serving,
        session: Some("found"),
        tenant: None,
    };
    r.driver.open_session(&file, &ask).await.unwrap();
    r.fake.forget_calls();
    r.fake.delay("GetActor", Duration::from_millis(600));
    let asking = tokio::spawn({
        let mut client = AuthorizationClient::new(r.channel().await);
        async move { client.check(q).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    r.driver.leadership().stop();
    let answer = asking.await.unwrap().unwrap().into_inner();
    assert_eq!(r.fake.count("CreateActor"), 0, "found, not opened");
    assert_eq!(r.fake.count("GetActor"), 1, "the find ran");
    assert_eq!(target(&answer), None);
    let (status, body, retry) = refusal(&answer);
    assert_eq!((status, retry.as_deref()), (503, Some("2")));
    assert!(body.contains("does not lead"), "{body}");
    assert_eq!(r.door.stats().allowed, 0);
    assert_eq!(r.door.stats().in_flight, 0);
}

#[tokio::test]
async fn the_health_check_says_serving_exactly_while_the_replica_serves() {
    let r = rig().await;
    assert_eq!(r.health().await.unwrap(), SERVING);
    // Another service is unknown, and Watch is not served.
    let mut health = HealthClient::new(r.channel().await);
    let other = health
        .check(HealthCheckRequest {
            service: String::new(),
        })
        .await
        .unwrap_err();
    assert_eq!(other.code(), Code::NotFound);
    let watch = tonic::client::Grpc::new(r.channel().await);
    let mut watch = watch;
    watch.ready().await.unwrap();
    let path = tonic::codegen::http::uri::PathAndQuery::from_static("/grpc.health.v1.Health/Watch");
    let unimplemented = watch
        .server_streaming::<_, HealthCheckResponse, _>(
            tonic::Request::new(HealthCheckRequest {
                service: DRIVER_HEALTH_SERVICE.to_owned(),
            }),
            path,
            tonic_prost::ProstCodec::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(unimplemented.code(), Code::Unimplemented);
    // Before its first look at the lease, a replica does not serve.
    let timing = Timing::default();
    let fresh = Arc::new(Leadership::new(
        r.lease.holder("driver-c", timing.duration),
        timing,
    ));
    let c = Arc::new(Driver::new(
        r.control.clone(),
        &Name::new("growth").unwrap(),
        fresh,
    ));
    let address = serve(Door::new(c, Arc::new(Fixed::of([notes()]))), r.tls.clone()).await;
    let channel = channel_to(address, &r.pki.ca, Some(&r.pki.door))
        .await
        .unwrap();
    let status = HealthClient::new(channel)
        .check(HealthCheckRequest {
            service: DRIVER_HEALTH_SERVICE.to_owned(),
        })
        .await
        .unwrap()
        .into_inner()
        .status;
    assert_eq!(status, NOT_SERVING);
    // After a stop, at once.
    r.driver.leadership().stop();
    assert_eq!(r.health().await.unwrap(), NOT_SERVING);
    let stats = r.door.stats();
    assert_eq!((stats.health_serving, stats.health_not_serving), (1, 1));
}

#[tokio::test]
async fn an_answer_to_the_health_check_does_not_wait_for_an_open() {
    let r = rig().await;
    r.fake.delay("CreateActor", Duration::from_secs(2));
    let channel = r.channel().await;
    let opening = tokio::spawn({
        let mut client = AuthorizationClient::new(channel.clone());
        async move {
            client
                .check(serving("x", Claims::Pod(LISTED_POD), Some("slow")))
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = std::time::Instant::now();
    let status = HealthClient::new(channel)
        .check(HealthCheckRequest {
            service: DRIVER_HEALTH_SERVICE.to_owned(),
        })
        .await
        .unwrap()
        .into_inner()
        .status;
    assert_eq!(status, SERVING);
    // Within the door's own timeout for a health check, which its render
    // writes.
    let timeout = tenir_packs::render::door::DRIVER_HEALTH_TIMEOUT;
    let timeout = Duration::from_secs_f64(
        timeout
            .strip_suffix('s')
            .and_then(|t| t.parse().ok())
            .unwrap_or_else(|| panic!("the door's health timeout is {timeout:?}")),
    );
    assert!(
        started.elapsed() < timeout,
        "{:?}, and the door waits {timeout:?}",
        started.elapsed()
    );
    opening.await.unwrap().unwrap();
}

/// A stream of log messages that the test feeds.
fn log_stream() -> (
    tokio::sync::mpsc::Sender<StreamAccessLogsMessage>,
    impl futures::Stream<Item = StreamAccessLogsMessage> + Send + 'static,
) {
    let (sender, receiver) = tokio::sync::mpsc::channel(16);
    let stream =
        futures::stream::unfold(
            receiver,
            |mut r| async move { r.recv().await.map(|m| (m, r)) },
        );
    (sender, stream)
}

fn line(request_id: &str, status: u32) -> StreamAccessLogsMessage {
    StreamAccessLogsMessage {
        identifier: Some(Identifier {
            log_name: "door-growth".to_owned(),
        }),
        http_logs: Some(HttpAccessLogEntries {
            log_entry: vec![HttpAccessLogEntry {
                common_properties: Some(AccessLogCommon {
                    route_name: "growth/notes".to_owned(),
                    ..Default::default()
                }),
                request: Some(HttpRequestProperties {
                    path: "/growth/notes/whoami".to_owned(),
                    request_id: request_id.to_owned(),
                    request_headers: std::collections::HashMap::new(),
                }),
                response: Some(HttpResponseProperties {
                    response_code: Some(status),
                    ..Default::default()
                }),
            }],
        }),
    }
}

/// The line of `request_id` as the real door sends it: with the time the
/// request came and the time its answer's last byte left, by the door's
/// clock. Its answer ended `ended_ago` before now and took 10 ms.
fn timed_line(request_id: &str, ended_ago: Duration) -> StreamAccessLogsMessage {
    let took = Duration::from_millis(10);
    let start = std::time::SystemTime::now() - ended_ago - took;
    let mut message = line(request_id, 200);
    let common = message.http_logs.as_mut().unwrap().log_entry[0]
        .common_properties
        .as_mut()
        .unwrap();
    common.start_time = Some(prost_types::Timestamp::from(start));
    common.time_to_last_downstream_tx_byte = Some(prost_types::Duration::try_from(took).unwrap());
    message
}

fn request_id(q: &CheckRequest) -> String {
    q.attributes
        .as_ref()
        .unwrap()
        .request
        .as_ref()
        .unwrap()
        .http
        .as_ref()
        .unwrap()
        .headers[REQUEST_ID_HEADER]
        .clone()
}

#[tokio::test]
async fn the_log_ends_each_request_in_flight_and_ignores_lines_it_never_allowed() {
    let r = rig().await;
    let q = serving("whoami", Claims::Pod(LISTED_POD), Some("s1"));
    let (id, actor) = (request_id(&q), r.actor_of(&q));
    assert!(target(&r.ask(q).await).is_some());
    let q2 = serving("whoami", Claims::Pod(LISTED_POD), Some("s1"));
    let id2 = request_id(&q2);
    assert!(target(&r.ask(q2).await).is_some());
    assert_eq!(r.door.in_flight(&actor), 2);
    assert_eq!(r.door.quiet_since(&actor), None);
    let (sender, stream) = log_stream();
    let channel = r.channel().await;
    let call = tokio::spawn(async move {
        AccessLogServiceClient::new(channel)
            .stream_access_logs(stream)
            .await
    });
    sender.send(line(&id, 200)).await.unwrap();
    sender.send(line("never-seen", 403)).await.unwrap();
    sender.send(line(&id2, 200)).await.unwrap();
    for _ in 0..50 {
        if r.door.in_flight(&actor) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(r.door.in_flight(&actor), 0);
    assert!(r.door.quiet_since(&actor).is_some());
    let stats = r.door.stats();
    assert_eq!(
        (
            stats.log_lines,
            stats.unmatched,
            stats.in_flight,
            stats.peak_in_flight
        ),
        (3, 1, 0, 2)
    );
    drop(sender);
    call.await.unwrap().unwrap();
}

#[tokio::test]
async fn the_log_streams_end_within_a_tenth_of_a_second_of_no_longer_serving() {
    let r = rig().await;
    let (sender, stream) = log_stream();
    let channel = r.channel().await;
    let call = tokio::spawn(async move {
        AccessLogServiceClient::new(channel)
            .stream_access_logs(stream)
            .await
    });
    sender.send(line("x", 200)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!call.is_finished());
    let stopped = std::time::Instant::now();
    r.driver.leadership().stop();
    let ended = call.await.unwrap().unwrap_err();
    let took = stopped.elapsed();
    assert_eq!(ended.code(), Code::Unavailable);
    assert!(took < Duration::from_millis(150), "{took:?}");
    assert_eq!(r.door.stats().streams_ended, 1);
    // A new stream is not taken.
    let (_sender, stream) = log_stream();
    let refused = AccessLogServiceClient::new(r.channel().await)
        .stream_access_logs(stream)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Code::Unavailable);
}

#[test]
fn a_request_whose_line_never_comes_is_given_up_after_the_answer_limit() {
    let mut flight = Flight::default();
    let t0 = Instant::now();
    let limit = Duration::from_secs(120) + LOG_SLACK;
    flight.start("a", "notes--x", t0, limit);
    flight.start("a", "notes--x", t0, limit);
    flight.start("b", "notes--x", t0 + Duration::from_secs(60), limit);
    assert_eq!(flight.actors["notes--x"].0, 2, "a repeated id counts once");
    flight.expire(t0 + limit);
    assert_eq!((flight.actors["notes--x"].0, flight.given_up), (1, 1));
    flight.end("b", t0 + Duration::from_secs(61), Duration::ZERO);
    assert_eq!((flight.actors["notes--x"].0, flight.unmatched), (0, 0));
    flight.end("a", t0 + Duration::from_secs(200), Duration::ZERO);
    assert_eq!(flight.unmatched, 1, "a line after the request was given up");
    // A pass read before the actor's last request ended keeps it; one read
    // after, that no longer lists an actor with nothing in flight, forgets
    // it.
    flight.listed(t0 + Duration::from_secs(60), &BTreeSet::new());
    assert_eq!(flight.actors["notes--x"].0, 0);
    flight.listed(t0 + Duration::from_secs(201), &BTreeSet::new());
    assert!(flight.actors.is_empty());
}

#[tokio::test]
async fn a_session_is_forgotten_on_its_delete_a_pass_without_it_and_a_new_term() {
    let r = rig().await;
    // A candidate session, which the driver deletes.
    let scenario = "system:serviceaccount:tenir-runs-growth:tenir-scenario";
    let q = question(
        "growth/notes/_candidate",
        "/growth/notes/_candidate/v2/x",
        Claims::Pod(scenario),
        &[(SESSION_HEADER, "p")],
    );
    let candidate = target(&r.ask(q).await).unwrap();
    let candidate = candidate.strip_prefix("growth/").unwrap().to_owned();
    assert!(r.door.knows(&candidate));
    r.driver
        .delete_candidate(&notes(), &candidate)
        .await
        .unwrap();
    for _ in 0..50 {
        if !r.door.knows(&candidate) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!r.door.knows(&candidate), "kept after its delete");

    // A pass whose list, read after the session was found, lacks it.
    let q = serving("x", Claims::Pod(LISTED_POD), Some("s1"));
    let actor = r.actor_of(&q);
    assert!(target(&r.ask(q).await).is_some());
    let after = r.driver.count_stamp();
    r.driver.recount(after, &[]);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !r.door.knows(&actor),
        "kept after a pass that no longer lists it"
    );
    assert!(
        target(
            &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("s1")))
                .await
        )
        .is_some()
    );
    assert!(r.door.knows(&actor));

    // A new term: what was found before is not used.
    r.driver.leadership().give_back().await.unwrap();
    r.driver.leadership().renew().await.unwrap();
    assert!(!r.door.knows(&actor));
    r.fake.forget_calls();
    assert!(
        target(
            &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("s1")))
                .await
        )
        .is_some()
    );
    assert_eq!(
        r.fake.count("GetActor"),
        1,
        "found again, not answered from memory"
    );
}

#[tokio::test]
async fn a_list_read_before_a_session_was_found_does_not_drop_it() {
    let r = rig().await;
    let stamp = r.driver.count_stamp();
    tokio::time::sleep(Duration::from_millis(5)).await;
    let q = serving("x", Claims::Pod(LISTED_POD), Some("s1"));
    let actor = r.actor_of(&q);
    assert!(target(&r.ask(q).await).is_some());
    r.driver.recount(stamp, &[]);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(r.door.knows(&actor));
}

#[tokio::test]
async fn a_new_term_counts_every_session_as_just_used() {
    let r = rig().await;
    let before = Instant::now();
    tokio::time::sleep(Duration::from_millis(5)).await;
    r.driver.leadership().give_back().await.unwrap();
    r.driver.leadership().renew().await.unwrap();
    let since = r.door.quiet_since("notes--anything").unwrap();
    assert!(since > before);
}

#[tokio::test]
async fn only_the_door_s_certificate_may_ask() {
    let r = rig().await;
    let ask = |client: Option<(Vec<CertificateDer<'static>>, Vec<u8>)>| {
        let (address, ca) = (r.address, r.pki.ca.clone());
        async move {
            let channel = channel_to(address, &ca, client.as_ref()).await;
            match channel {
                Err(e) => Err(e.to_string()),
                Ok(channel) => HealthClient::new(channel)
                    .check(HealthCheckRequest {
                        service: DRIVER_HEALTH_SERVICE.to_owned(),
                    })
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string()),
            }
        }
    };
    assert_eq!(ask(Some(r.pki.door.clone())).await, Ok(()));
    for (what, client) in [
        (
            "another identity of the same CA",
            Some(r.pki.other_identity.clone()),
        ),
        (
            "the door's identity from another CA",
            Some(r.pki.other_ca.clone()),
        ),
        ("no certificate", None),
    ] {
        assert!(ask(client).await.is_err(), "{what} could ask");
    }
    assert_eq!(r.door.stats().health_serving, 1);
}

#[tokio::test]
async fn a_rotated_certificate_is_used_from_the_next_connection() {
    let r = rig().await;
    let before = r.tls.config().unwrap();
    assert!(!r.tls.reload().unwrap(), "nothing changed");
    // The kubelet writes a new bundle, from the same CA.
    let fresh = pki();
    std::fs::write(&r.tls.files().bundle, &fresh.bundle).unwrap();
    std::fs::write(
        &r.tls.files().client_ca,
        format!("{}{}", r.pki.ca, fresh.ca),
    )
    .unwrap();
    assert!(r.tls.reload().unwrap());
    assert!(!Arc::ptr_eq(&before, &r.tls.config().unwrap()));
    // A client that trusts the new CA alone reaches the new certificate.
    let channel = channel_to(r.address, &fresh.ca, Some(&fresh.door))
        .await
        .unwrap();
    HealthClient::new(channel)
        .check(HealthCheckRequest {
            service: DRIVER_HEALTH_SERVICE.to_owned(),
        })
        .await
        .unwrap();
    // A file that cannot be read keeps what is in use.
    std::fs::write(&r.tls.files().bundle, "not a bundle").unwrap();
    assert!(r.tls.reload().is_err());
    assert!(r.tls.config().is_some());
    let _ = &r.dir;
}

/// Aborting the task the server runs in stops its own tasks too, the
/// one that accepts connections and the one that reads the files again:
/// both let go of the files, and the port refuses connections.
#[tokio::test]
async fn stopping_the_server_s_task_stops_its_accept_and_reload_tasks() {
    let r = rig().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let tls = Arc::new(Tls::new(r.tls.files().clone()));
    assert!(tls.reload().unwrap());
    let server = tokio::spawn(
        r.door
            .clone()
            .serve(listener, tls.clone(), std::future::pending()),
    );
    // Served: a client reaches the health check.
    let channel = channel_to(address, &r.pki.ca, Some(&r.pki.door))
        .await
        .unwrap();
    HealthClient::new(channel)
        .check(HealthCheckRequest {
            service: DRIVER_HEALTH_SERVICE.to_owned(),
        })
        .await
        .unwrap();
    assert!(
        Arc::strong_count(&tls) > 1,
        "the server's tasks hold the files"
    );
    server.abort();
    let _ = server.await;
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while Arc::strong_count(&tls) > 1 && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        Arc::strong_count(&tls),
        1,
        "the accept and reload tasks still run"
    );
    assert!(
        TcpStream::connect(address).await.is_err(),
        "the port still accepts with no server"
    );
}

/// `notes` with `atOnce` of `at_once`, and `sessions.max` of 200.
fn at_once(at_once: u32) -> DriverFile {
    let mut f = notes_file();
    f.settings.at_once = at_once;
    read(&f)
}

/// The team's scenario account, which alone calls the candidate route.
const SCENARIO_POD: &str = "system:serviceaccount:tenir-runs-growth:tenir-scenario";

/// A candidate session `session` of `notes` on `v2`.
fn candidate(session: &str) -> CheckRequest {
    question(
        "growth/notes/_candidate",
        "/growth/notes/_candidate/v2/x",
        Claims::Pod(SCENARIO_POD),
        &[(SESSION_HEADER, session)],
    )
}

/// What a caller reads when `notes` runs `n` sessions, its `atOnce`, and
/// none can be suspended: in these tests the replica has led for less than
/// the agent's answer limit (2 minutes), so it suspends nothing.
fn at_once_words(n: u32) -> String {
    format!(
        "notes runs as many sessions as it may at once ({n}, its atOnce), and none of them can be suspended now to make room: try again later\n"
    )
}

#[tokio::test]
async fn the_at_once_th_session_is_made_and_the_next_is_503_with_retry_after_and_no_actor() {
    let r = rig_with(at_once(2)).await;
    for s in ["one", "two"] {
        let answer = r.ask(serving("x", Claims::Pod(LISTED_POD), Some(s))).await;
        assert!(target(&answer).is_some(), "{s}: {answer:?}");
    }
    assert_eq!(r.fake.count("CreateActor"), 2);
    let (status, body, retry) = refusal(
        &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("three")))
            .await,
    );
    assert_eq!((status, retry.as_deref()), (503, Some("5")));
    assert_eq!(body, at_once_words(2));
    // Another listed caller's new session too: the bound is the agent's.
    let (status, body, _) = refusal(
        &r.ask(serving("x", Claims::Actor(LISTED_ACTOR), Some("one")))
            .await,
    );
    assert_eq!((status, body), (503, at_once_words(2)));
    assert_eq!(
        r.fake.count("CreateActor"),
        2,
        "no actor for a refused session"
    );
}

#[tokio::test]
async fn a_session_that_exists_answers_while_its_agent_runs_all_it_may() {
    let r = rig_with(at_once(1)).await;
    let q = serving("x", Claims::Pod(LISTED_POD), Some("one"));
    let actor = r.actor_of(&q);
    assert!(target(&r.ask(q).await).is_some());
    assert_eq!(
        refusal(
            &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("two")))
                .await
        )
        .0,
        503
    );
    // From memory.
    let again = r
        .ask(serving("x", Claims::Pod(LISTED_POD), Some("one")))
        .await;
    assert_eq!(target(&again), Some(format!("growth/{actor}")));
    // And found by a server that does not hold it in memory, as after a
    // restart of the server.
    let fresh = Door::new(r.driver.clone(), Arc::new(Fixed::of([at_once(1)])));
    let found = fresh
        .decide(&serving("x", Claims::Pod(LISTED_POD), Some("one")))
        .await;
    assert_eq!(
        found,
        Decision::Allowed {
            actor,
            restored: None
        }
    );
    assert_eq!(r.fake.count("CreateActor"), 1);
}

#[tokio::test]
async fn candidate_sessions_take_room_from_at_once_and_a_delete_gives_it_back() {
    let r = rig_with(at_once(2)).await;
    let p = target(&r.ask(candidate("p")).await).unwrap();
    assert!(
        target(
            &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("one")))
                .await
        )
        .is_some()
    );
    // Both kinds are refused now.
    let (status, body, retry) = refusal(
        &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("two")))
            .await,
    );
    assert_eq!(
        (status, body.as_str(), retry.as_deref()),
        (503, at_once_words(2).as_str(), Some("5"))
    );
    assert_eq!(refusal(&r.ask(candidate("q")).await).0, 503);
    assert_eq!(r.fake.count("CreateActor"), 2);
    // The driver's own delete of the candidate gives its place back.
    let p = p.strip_prefix("growth/").unwrap();
    assert_eq!(
        r.driver.delete_candidate(&at_once(2), p).await.unwrap(),
        crate::driver::Deleted::Now
    );
    // The server hears of the delete in a task of its own.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        target(
            &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("two")))
                .await
        )
        .is_some()
    );
    assert_eq!(r.fake.count("CreateActor"), 3);
}

/// An agent that runs all it may, with no session free to suspend,
/// refuses a new session from the server's own count, before any call and
/// before the agent's lock. A hundred new names, asked at once while the
/// agent's lock is held elsewhere, are each refused with no call at all: no
/// open starts, and nobody waits on the lock. A place the driver's own
/// delete frees is then seen without a list.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_agent_refuses_new_names_with_no_call_and_before_its_lock() {
    let file = at_once(2);
    let r = rig_with(file.clone()).await;
    let p = target(&r.ask(candidate("p")).await).unwrap();
    assert!(
        target(
            &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("one")))
                .await
        )
        .is_some()
    );
    r.fake.forget_calls();
    let held = r.driver.hold_lock(&file.agent).await;
    let questions: Vec<_> = (0..100)
        .map(|i| serving("x", Claims::Pod(LISTED_POD), Some(&format!("new-{i}"))))
        .collect();
    let decided = tokio::time::timeout(
        Duration::from_secs(10),
        futures::future::join_all(questions.iter().map(|q| r.door.decide(q))),
    )
    .await
    .expect("a refusal waited on the agent's lock");
    // The body as the driver words it; the answer on the wire ends in a
    // newline.
    let words = at_once_words(2);
    let words = words.trim_end();
    for decision in &decided {
        match decision {
            Decision::Refused(refused) => assert_eq!(
                (refused.status, refused.body.as_str(), refused.retry_after),
                (503, words, Some(5))
            ),
            other => panic!("{other:?}"),
        }
    }
    // The places to run are the server's own count: no call at all.
    assert!(r.fake.calls().is_empty(), "{:?}", r.fake.calls());
    assert_eq!(
        r.driver.lock_users(&file.agent),
        1,
        "the test's guard alone"
    );
    assert_eq!(r.door.opening(), 0);
    drop(held);
    // The driver's own delete gives a place back, and the check before the
    // lock sees it: the next new name opens, from the count in memory.
    let p = p.strip_prefix("growth/").unwrap();
    assert_eq!(
        r.driver.delete_candidate(&file, p).await.unwrap(),
        crate::driver::Deleted::Now
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    r.fake.forget_calls();
    assert!(
        target(
            &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("new-0")))
                .await
        )
        .is_some()
    );
    assert_eq!(r.fake.count("ListActors"), 0, "{:?}", r.fake.calls());
    assert_eq!(r.fake.count("CreateActor"), 1);
}

#[tokio::test]
async fn two_new_sessions_that_race_for_the_last_place_make_one_actor() {
    let r = rig_with(at_once(2)).await;
    assert!(
        target(
            &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("one")))
                .await
        )
        .is_some()
    );
    r.fake.delay("CreateActor", Duration::from_millis(300));
    let channel = r.channel().await;
    let asks = [
        serving("x", Claims::Pod(LISTED_POD), Some("a")),
        serving("x", Claims::Actor(LISTED_ACTOR), Some("b")),
    ]
    .map(|q| {
        let mut client = AuthorizationClient::new(channel.clone());
        async move { client.check(q).await.unwrap().into_inner() }
    });
    let answers = futures::future::join_all(asks).await;
    let allowed = answers.iter().filter(|a| target(a).is_some()).count();
    assert_eq!(allowed, 1, "{answers:?}");
    let refused: Vec<_> = answers
        .iter()
        .filter(|a| target(a).is_none())
        .map(refusal)
        .collect();
    assert_eq!(refused[0].0, 503, "{refused:?}");
    assert_eq!(refused[0].2.as_deref(), Some("5"));
    // Both new sessions were made, suspended, within sessions.max; the last
    // place to run went to one of them.
    assert_eq!(r.fake.count("CreateActor"), 3);
}

#[tokio::test]
async fn a_pod_s_token_that_lives_too_long_or_names_no_pod_is_refused_and_the_kubelet_s_passes() {
    let r = rig().await;
    let ask = |who: Claims<'static>| serving("x", who, Some("s1"));
    // The kubelet's default projected token: one hour, bound to its pod.
    assert!(target(&r.ask(ask(Claims::Pod(LISTED_POD))).await).is_some());
    let refused = |value| {
        let q = ask(Claims::PodToken(value));
        async { refusal(&r.ask(q).await) }
    };
    // Over an hour.
    let (status, body, retry) = refused(pod_claims_with(|f| {
        f.fields.insert("exp".to_owned(), number(ISSUED + 3601.0));
    }))
    .await;
    assert_eq!((status, retry), (403, None));
    assert_eq!(
        body,
        "the API server's token lives 3601 s from its issue, and the door takes one that lives at most 3600 s: mount a projected service account token for the door's audience in the calling pod, with the default life (expirationSeconds 3600 or less)\n"
    );
    // Bound to no pod: no kubernetes.io, or a binding without a pod.
    for change in [
        Box::new(|f: &mut Struct| {
            f.fields.remove("kubernetes.io");
        }) as Box<dyn FnOnce(&mut Struct)>,
        Box::new(|f: &mut Struct| {
            f.fields.insert(
                "kubernetes.io".to_owned(),
                object(&[("namespace", string("support"))]),
            );
        }),
        Box::new(|f: &mut Struct| {
            f.fields.insert(
                "kubernetes.io".to_owned(),
                object(&[("pod", object(&[("name", string("helpdesk-7d9f"))]))]),
            );
        }),
    ] {
        let (status, body, _) = refused(pod_claims_with(change)).await;
        assert_eq!(status, 403);
        assert!(body.contains("bound to no pod"), "{body}");
        assert!(body.contains("projected service account token"), "{body}");
    }
    // No iat, or an exp that is not a number.
    for change in [
        Box::new(|f: &mut Struct| {
            f.fields.remove("iat");
        }) as Box<dyn FnOnce(&mut Struct)>,
        Box::new(|f: &mut Struct| {
            f.fields.insert("exp".to_owned(), string("later"));
        }),
    ] {
        let (status, body, _) = refused(pod_claims_with(change)).await;
        assert_eq!(status, 403);
        assert!(body.contains("(iat and exp)"), "{body}");
    }
    assert_eq!(
        r.fake.count("CreateActor"),
        1,
        "a refused token opens nothing"
    );
}

/// `notes` on its serving route, for a listed pod in session `session`,
/// with the door's request id `id`.
fn with_id(session: &str, id: &str) -> CheckRequest {
    question(
        "growth/notes",
        "/growth/notes/x",
        Claims::Pod(LISTED_POD),
        &[(SESSION_HEADER, session), (REQUEST_ID_HEADER, id)],
    )
}

#[tokio::test]
async fn a_fault_and_a_try_later_say_a_fixed_sentence_with_the_request_id_and_no_cause() {
    let r = rig().await;
    // A fault of Substrate's answer: 500. The driver's client does not try
    // a fault again, so one call fails.
    r.fake.fail(
        "GetActor",
        Code::Internal,
        "secret-internal-text of Agent Substrate",
        1,
    );
    let (status, body, retry) = refusal(&r.ask(with_id("s1", "req-fault-1")).await);
    assert_eq!((status, retry), (500, None));
    assert_eq!(
        body,
        "growth's session driver could not answer this request; the driver's log has the cause under the request id req-fault-1\n"
    );
    // With no id from the door, the sentence names none; the cause is kept
    // for the log, and only there.
    r.fake.fail("GetActor", Code::Internal, "secret", 1);
    let decided = r
        .door
        .decide(&question(
            "growth/notes",
            "/growth/notes/x",
            Claims::Pod(LISTED_POD),
            &[(SESSION_HEADER, "s1"), (REQUEST_ID_HEADER, "")],
        ))
        .await;
    let Decision::Refused(refused) = decided else {
        panic!("{decided:?}")
    };
    assert_eq!(
        refused.body,
        "growth's session driver could not answer this request; the driver's log has the cause"
    );
    let (kind, cause) = refused.cause.unwrap();
    assert_eq!(kind, Sentence::Fault);
    assert!(cause.contains("secret"), "{cause}");
    // Substrate busy, every try: 503 with Retry-After.
    r.fake.fail(
        "GetActor",
        Code::Unavailable,
        "secret-busy-text of Agent Substrate",
        100,
    );
    let (status, body, retry) = refusal(&r.ask(with_id("s1", "req-later-1")).await);
    assert_eq!((status, retry.as_deref()), (503, Some("2")));
    assert_eq!(
        body,
        "growth's session driver cannot answer now: try again later; the driver's log has the cause under the request id req-later-1\n"
    );
    r.fake.take_refusals();
}

#[tokio::test]
async fn a_version_substrate_refuses_says_a_fixed_sentence_without_substrate_s_text() {
    let r = rig().await;
    r.fake.fail(
        "CreateActorTemplate",
        Code::InvalidArgument,
        "secret-template-text of Agent Substrate",
        10,
    );
    let (status, body, retry) = refusal(&r.ask(with_id("s1", "req-unusable-1")).await);
    assert_eq!((status, retry), (503, None));
    assert_eq!(
        body,
        "the version this agent gives new sessions cannot be used now, and its owner sees why in the agent's events; the driver's log has the cause under the request id req-unusable-1\n"
    );
    r.fake.take_refusals();
}

// A session's life: the server's
// sweep, the save at a request's end, the end at a caller's request, room
// under atOnce and a crashed session.

/// `notes`, with an idle session suspended after 1 s and an answer limit
/// of 1 s, then `change`.
fn quick(change: impl FnOnce(&mut tenir_record::agent::AgentFile)) -> DriverFile {
    let mut f = notes_file();
    f.settings.suspend_after = tenir_record::values::Duration::parse("1s").unwrap();
    f.settings.answer_within = tenir_record::values::Duration::parse("1s").unwrap();
    change(&mut f);
    read(&f)
}

fn every(text: &str) -> tenir_record::values::Duration {
    tenir_record::values::Duration::parse(text).unwrap()
}

/// A rig whose server counts no slack after the answer limit, and whose
/// replica has led for longer than the answer limit, 1 s: it may suspend.
async fn settled_rig(file: DriverFile) -> Rig {
    let r = rig_with(file).await;
    r.door.set_slack(Duration::ZERO);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    r
}

/// A rig as [`settled_rig`] gives, for a file whose answer limit is
/// `answer` seconds: a request stays counted in flight that long.
async fn settled_rig_for(file: DriverFile, answer: u64) -> Rig {
    let r = rig_with(file).await;
    r.door.set_slack(Duration::ZERO);
    tokio::time::sleep(Duration::from_millis(answer * 1000 + 100)).await;
    r
}

/// One request of `who` in `session`, let in, and resumed by the stand-in
/// router as the real one does: its actor and request id.
async fn let_in(r: &Rig, who: Claims<'_>, session: &str) -> (String, String) {
    let q = serving("x", who, Some(session));
    let id = request_id(&q);
    let answer = r.ask(q).await;
    let actor = target(&answer)
        .unwrap_or_else(|| panic!("{session}: {answer:?}"))
        .strip_prefix("growth/")
        .unwrap()
        .to_owned();
    assert_eq!(r.fake.request("growth", &actor).status, 200, "{session}");
    (actor, id)
}

/// What Substrate reads of `actor`.
fn state(r: &Rig, actor: &str) -> tenir_substrate::control::ate::ActorState {
    r.fake.actor("growth", actor).unwrap().state()
}

/// A pass's list of the team's actors, as the server hears it.
async fn pass(r: &Rig) {
    let stamp = r.driver.count_stamp();
    let actors = r.driver.actors().await.unwrap();
    heard(r, stamp, &actors).await;
}

/// Hands the server `actors`, a pass's list read after `stamp`, as a pass
/// does, and returns once the server has taken it: it hears the news in a
/// task of its own.
async fn heard(
    r: &Rig,
    stamp: crate::driver::CountStamp,
    actors: &[tenir_substrate::control::ate::Actor],
) {
    let since = stamp.at();
    r.driver.recount(stamp, actors);
    for _ in 0..1000 {
        if *lock(&r.door.inner.heard) == Some(since) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the server did not take the list");
}

fn with_method(mut q: CheckRequest, method: &str) -> CheckRequest {
    let http = q
        .attributes
        .as_mut()
        .unwrap()
        .request
        .as_mut()
        .unwrap()
        .http
        .as_mut()
        .unwrap();
    http.method = method.to_owned();
    http.headers.insert(":method".to_owned(), method.to_owned());
    q
}

/// `DELETE …/_tenir/session` of `who`'s session `session`.
fn end_of(who: Claims<'_>, session: &str) -> CheckRequest {
    with_method(
        question(
            "growth/notes",
            "/growth/notes/_tenir/session",
            who,
            &[(SESSION_HEADER, session)],
        ),
        "DELETE",
    )
}

use tenir_substrate::control::ate::{ActorState, DurabilityMode};

#[tokio::test]
async fn an_idle_session_is_suspended_after_suspend_after_and_the_next_request_resumes_it() {
    let r = settled_rig(quick(|_| {})).await;
    let (actor, id) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    r.door.logged(&line(&id, 200));
    assert_eq!(
        r.door.sweep().await,
        Swept::default(),
        "not idle for 1 s yet"
    );
    assert_eq!(state(&r, &actor), ActorState::Running);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let swept = r.door.sweep().await;
    assert_eq!(swept.suspended, [(actor.clone(), SuspendFor::Idle)]);
    assert_eq!(state(&r, &actor), ActorState::Suspended);
    // notes keeps /data: synchronously.
    assert_eq!(r.fake.suspend_modes(), [DurabilityMode::Synchronous]);
    let (again, _) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    assert_eq!(again, actor);
    assert_eq!(state(&r, &actor), ActorState::Running);
    assert_eq!(r.fake.count("CreateActor"), 1);
}

#[tokio::test]
async fn a_session_with_a_request_in_flight_is_not_suspended_until_its_log_line_comes() {
    // A request is counted in flight for its answer limit, 3 s here.
    let r = settled_rig_for(quick(|f| f.settings.answer_within = every("3s")), 3).await;
    let (actor, id) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(r.door.sweep().await, Swept::default());
    assert_eq!(r.fake.count("SuspendActor"), 0);
    assert_eq!(state(&r, &actor), ActorState::Running);
    r.door.logged(&line(&id, 200));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        r.door.sweep().await.suspended,
        [(actor.clone(), SuspendFor::Idle)]
    );
}

/// Waits until the stand-in is answering one `method`.
async fn under_way(r: &Rig, method: &str) {
    for _ in 0..200 {
        if r.fake.in_server(method) == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no {method} under way");
}

/// A request that comes while its
/// session is being suspended waits for the suspend, and is let in once the
/// save is made, for the router to resume: the caller sees one resume.
#[tokio::test]
async fn a_request_that_comes_during_its_session_s_suspend_waits_and_gets_in_after_the_save() {
    let r = settled_rig(quick(|_| {})).await;
    let (actor, id) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    r.door.logged(&line(&id, 200));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    r.fake.delay("SuspendActor", Duration::from_millis(800));
    let door = r.door.clone();
    let sweeping = tokio::spawn(async move { door.sweep().await });
    under_way(&r, "SuspendActor").await;
    let answer = r
        .ask(serving("x", Claims::Pod(LISTED_POD), Some("s1")))
        .await;
    assert_eq!(target(&answer), Some(format!("growth/{actor}")));
    // It was let in once the suspend had answered: the save is whole.
    assert_eq!(r.fake.in_server("SuspendActor"), 0);
    assert_eq!(state(&r, &actor), ActorState::Suspended);
    let swept = sweeping.await.unwrap();
    assert_eq!(swept.suspended, [(actor.clone(), SuspendFor::Idle)]);
    assert_eq!(r.fake.suspend_modes(), [DurabilityMode::Synchronous]);
    // The router resumes it.
    assert_eq!(r.fake.request("growth", &actor).status, 200);
    assert_eq!(state(&r, &actor), ActorState::Running);
    assert_eq!(r.fake.count("SuspendActor"), 1);
}

/// A suspend that outlasts [`WAIT_MOST`]: the request is told to try again
/// later, with `Retry-After`, well inside the door's 3 s; the save goes on
/// and the retry gets in.
#[tokio::test]
async fn a_request_whose_session_s_suspend_outlasts_the_wait_is_told_to_try_later() {
    let r = settled_rig(quick(|_| {})).await;
    let (actor, id) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    r.door.logged(&line(&id, 200));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    r.fake.delay("SuspendActor", Duration::from_millis(2600));
    let door = r.door.clone();
    let sweeping = tokio::spawn(async move { door.sweep().await });
    under_way(&r, "SuspendActor").await;
    let q = serving("x", Claims::Pod(LISTED_POD), Some("s1"));
    let id = request_id(&q);
    let asked = std::time::Instant::now();
    let (status, body, retry) = refusal(&r.ask(q).await);
    let took = asked.elapsed();
    assert_eq!((status, retry.as_deref()), (503, Some("2")));
    assert_eq!(
        body,
        format!("{}\n", Sentence::Later.sentence("growth", &id))
    );
    assert!(
        took >= Duration::from_millis(1900) && took < Duration::from_millis(2600),
        "answered after {took:?}"
    );
    let swept = sweeping.await.unwrap();
    assert_eq!(swept.suspended, [(actor.clone(), SuspendFor::Idle)]);
    assert_eq!(state(&r, &actor), ActorState::Suspended);
    let (again, _) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    assert_eq!(again, actor);
    assert_eq!(r.fake.count("SuspendActor"), 1);
}

/// A request for a session being ended keeps its answer: try again later,
/// at once.
#[tokio::test]
async fn a_request_for_a_session_being_ended_is_told_to_try_later_at_once() {
    let r = settled_rig(quick(|_| {})).await;
    let (actor, id) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    r.door.logged(&line(&id, 200));
    r.fake.delay("DeleteActor", Duration::from_millis(800));
    let door = r.door.clone();
    let ending =
        tokio::spawn(async move { door.decide(&end_of(Claims::Pod(LISTED_POD), "s1")).await });
    under_way(&r, "DeleteActor").await;
    let asked = std::time::Instant::now();
    let (status, _, retry) = refusal(
        &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("s1")))
            .await,
    );
    assert_eq!((status, retry.as_deref()), (503, Some("2")));
    assert!(asked.elapsed() < Duration::from_millis(500));
    match ending.await.unwrap() {
        Decision::Refused(r) => assert_eq!(r.status, 204),
        other => panic!("{other:?}"),
    }
    assert!(r.fake.actor("growth", &actor).is_none());
}

#[tokio::test]
async fn a_session_that_has_run_for_save_every_is_saved_at_its_first_moment_without_a_request() {
    let r = settled_rig_for(
        quick(|f| {
            f.settings.suspend_after = every("1h");
            f.settings.save_every = Some(every("1s"));
            f.settings.answer_within = every("3s");
        }),
        3,
    )
    .await;
    let (actor, id) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(
        r.door.sweep().await,
        Swept::default(),
        "a request is in flight"
    );
    assert_eq!(state(&r, &actor), ActorState::Running);
    // Its log line ends the last request in flight: the save starts then.
    r.door.logged(&line(&id, 200));
    // Until the save's task has kept what came of it, a request of the
    // session is told to try again later.
    let marked = || lock(&r.door.inner.flight).life.busy.contains_key(&actor);
    for _ in 0..200 {
        if state(&r, &actor) == ActorState::Suspended && !marked() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!marked(), "the save's mark is gone");
    assert_eq!(state(&r, &actor), ActorState::Suspended);
    assert_eq!(r.fake.suspend_modes(), [DurabilityMode::Synchronous]);
    // A sweep saves one too, at a moment with no request in flight.
    let (_, id) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    r.door.logged(&line(&id, 200));
    assert_eq!(
        r.door.sweep().await,
        Swept::default(),
        "it has run for less than 1 s"
    );
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        r.door.sweep().await.suspended,
        [(actor.clone(), SuspendFor::Save)]
    );
}

#[tokio::test]
async fn a_session_idle_for_expire_after_is_deleted_and_its_name_opens_a_new_empty_session() {
    let r = rig_with(quick(|f| f.settings.sessions.expire_after = every("2s"))).await;
    // Substrate's times are an hour old: the server's own count decides.
    r.fake
        .set_time(std::time::SystemTime::now() - Duration::from_secs(3600));
    r.door.set_slack(Duration::ZERO);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let (actor, id) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    let uid = r.fake.actor("growth", &actor).unwrap().uid().to_owned();
    r.fake.write_file("growth", &actor, "/data/note", b"kept");
    r.door.logged(&line(&id, 200));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        r.door.sweep().await.suspended,
        [(actor.clone(), SuspendFor::Idle)]
    );
    pass(&r).await;
    assert_eq!(
        r.door.sweep().await,
        Swept::default(),
        "idle for less than 2 s"
    );
    assert!(r.fake.actor("growth", &actor).is_some());
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(r.door.sweep().await.expired, vec![actor.clone()]);
    assert!(
        r.fake.actor("growth", &actor).is_none(),
        "deleted, with its files"
    );
    let (again, _) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    assert_eq!(again, actor, "the same name");
    assert_ne!(
        r.fake.actor("growth", &actor).unwrap().uid(),
        uid,
        "a new session"
    );
    assert_eq!(r.fake.count("CreateActor"), 2);
}

/// Idle is no request, so where the server saw the last request, `expireAfter` counts from it,
/// not from the suspend that came `suspendAfter` later.
#[tokio::test]
async fn expiry_counts_from_the_last_request_the_server_saw_not_from_the_suspend() {
    let r = settled_rig(quick(|f| f.settings.sessions.expire_after = every("2s"))).await;
    let (actor, id) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    r.door.logged(&line(&id, 200));
    let ended = std::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        r.door.sweep().await.suspended,
        [(actor.clone(), SuspendFor::Idle)]
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.door.sweep().await, Swept::default(), "1.6 s after it");
    tokio::time::sleep(Duration::from_millis(600)).await;
    // 2.2 s after the last request, 1.1 s after the suspend.
    assert_eq!(r.door.sweep().await.expired, vec![actor.clone()]);
    assert!(ended.elapsed() < Duration::from_millis(2900));
    assert!(r.fake.actor("growth", &actor).is_none());
}

#[tokio::test]
async fn a_candidate_session_expires_after_ten_idle_minutes_and_a_serving_one_keeps_expire_after() {
    // An answer limit of 1 s, so that the replica is settled.
    let file = quick(|f| f.settings.suspend_after = every("1h"));
    let r = settled_rig(file.clone()).await;
    r.door.set_candidate_idle(Duration::from_secs(1));
    // Both sessions were made an hour ago, and had no request since.
    r.fake
        .set_time(std::time::SystemTime::now() - Duration::from_secs(3600));
    let helpdesk = tenir_record::agent::Caller::parse("pod:support/helpdesk").unwrap();
    let serving = r
        .driver
        .open_session(&file, &crate::testing::session(&helpdesk, "s").ask())
        .await
        .unwrap();
    let candidate = r
        .driver
        .open_session(
            &file,
            &crate::testing::session(&crate::testing::scenario(), "p")
                .on("v2")
                .ask(),
        )
        .await
        .unwrap();
    pass(&r).await;
    assert_eq!(
        r.door.sweep().await.expired,
        [candidate.actor.name().to_owned()]
    );
    assert!(r.fake.actor("growth", candidate.actor.name()).is_none());
    assert!(
        r.fake.actor("growth", serving.actor.name()).is_some(),
        "a serving session keeps its expireAfter, 7 days"
    );
}

/// A candidate session's 10 idle minutes
/// hold whatever `expireAfter` says, a shorter one too.
#[tokio::test]
async fn a_candidate_session_keeps_its_ten_idle_minutes_when_expire_after_is_shorter() {
    let file = quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.sessions.expire_after = every("1s");
    });
    let r = rig_with(file.clone()).await;
    r.door.set_slack(Duration::ZERO);
    // 10 minutes, here 2 s.
    r.door.set_candidate_idle(Duration::from_secs(2));
    r.fake
        .set_time(std::time::SystemTime::now() - Duration::from_secs(3600));
    let helpdesk = tenir_record::agent::Caller::parse("pod:support/helpdesk").unwrap();
    let serving = r
        .driver
        .open_session(&file, &crate::testing::session(&helpdesk, "s").ask())
        .await
        .unwrap();
    let candidate = r
        .driver
        .open_session(
            &file,
            &crate::testing::session(&crate::testing::scenario(), "p")
                .on("v2")
                .ask(),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(
        r.door.sweep().await.expired,
        [serving.actor.name().to_owned()],
        "the serving session's expireAfter, 1 s"
    );
    assert!(r.fake.actor("growth", candidate.actor.name()).is_some());
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(
        r.door.sweep().await.expired,
        [candidate.actor.name().to_owned()]
    );
}

/// A replica that starts with old sessions whose `update_time` never moved:
/// Substrate's times say an hour without
/// a change, and the replica deletes nothing before it has itself watched
/// for `expireAfter`.
#[tokio::test]
async fn a_new_replica_deletes_no_session_before_it_has_watched_it_for_expire_after() {
    let file = quick(|f| f.settings.sessions.expire_after = every("2s"));
    let r = rig_with(file.clone()).await;
    r.fake
        .set_time(std::time::SystemTime::now() - Duration::from_secs(3600));
    let helpdesk = tenir_record::agent::Caller::parse("pod:support/helpdesk").unwrap();
    let opened = r
        .driver
        .open_session(&file, &crate::testing::session(&helpdesk, "s").ask())
        .await
        .unwrap();
    let actor = opened.actor.name().to_owned();
    // A new replica, after a restart: its own lease, its own memory.
    let lease = Memory::new();
    let driver = Arc::new(driver_of(&r.control, &lease, "driver-b").await);
    let door = Door::new(driver, Arc::new(Fixed::of([file])));
    door.set_slack(Duration::ZERO);
    assert_eq!(door.sweep().await, Swept::default(), "it has just started");
    // Settled (the answer limit, 1 s, has passed), and not yet 2 s.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(door.sweep().await, Swept::default(), "watched for 1 s");
    assert!(r.fake.actor("growth", &actor).is_some());
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(door.sweep().await.expired, vec![actor.clone()]);
    assert!(r.fake.actor("growth", &actor).is_none());
}

/// After a change of leader, expiry
/// waits, as suspends do, until the replica has acted for the answer
/// limit: a request the other replica let in may still be on its way.
#[tokio::test]
async fn a_new_leader_deletes_nothing_before_it_has_acted_for_the_answer_limit() {
    let file = quick(|f| {
        f.settings.answer_within = every("2s");
        f.settings.sessions.expire_after = every("1s");
    });
    let r = rig_with(file.clone()).await;
    r.door.set_slack(Duration::ZERO);
    r.fake
        .set_time(std::time::SystemTime::now() - Duration::from_secs(3600));
    let helpdesk = tenir_record::agent::Caller::parse("pod:support/helpdesk").unwrap();
    let opened = r
        .driver
        .open_session(&file, &crate::testing::session(&helpdesk, "s").ask())
        .await
        .unwrap();
    let actor = opened.actor.name().to_owned();
    // Watched for 1.2 s, its expireAfter, and not settled: kept.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(r.door.sweep().await, Swept::default());
    assert!(r.fake.actor("growth", &actor).is_some());
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(r.door.sweep().await.expired, vec![actor.clone()]);
}

/// The sweep's own marks, not a direct call. The
/// last list read the session suspended; a request resumed it behind the
/// server's back since; the sweep's expiry finds it running and keeps it.
#[tokio::test]
async fn an_expiry_keeps_a_session_that_a_request_resumed_since_the_list() {
    let file = quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.sessions.expire_after = every("1s");
    });
    let r = settled_rig(file.clone()).await;
    r.fake
        .set_time(std::time::SystemTime::now() - Duration::from_secs(3600));
    let helpdesk = tenir_record::agent::Caller::parse("pod:support/helpdesk").unwrap();
    let opened = r
        .driver
        .open_session(&file, &crate::testing::session(&helpdesk, "s").ask())
        .await
        .unwrap();
    let actor = opened.actor.name().to_owned();
    pass(&r).await;
    // Resumed behind the server's back, after the list.
    assert_eq!(r.fake.request("growth", &actor).status, 200);
    r.fake.forget_calls();
    assert_eq!(r.door.sweep().await, Swept::default());
    assert_eq!(
        r.fake.count("GetActor"),
        1,
        "the expiry read it: {:?}",
        r.fake.calls()
    );
    assert_eq!(r.fake.count("DeleteActor"), 0);
    assert_eq!(state(&r, &actor), ActorState::Running);
    assert!(
        lock(&r.door.inner.flight).life.busy.is_empty(),
        "the sweep's mark is gone"
    );
}

/// A request whose log line never comes is given
/// up after its answer limit, and only then does its session's idle time
/// start: the suspend comes `suspendAfter` later, and the late line changes
/// nothing.
#[tokio::test]
async fn a_lost_log_line_lets_the_count_expire_and_the_suspend_come_after_suspend_after() {
    let r = settled_rig(quick(|_| {})).await;
    let (actor, id) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(r.door.sweep().await, Swept::default(), "in flight");
    // Given up at 1 s; idle from then.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(r.door.sweep().await, Swept::default(), "idle for 0.2 s");
    assert_eq!(r.door.stats().given_up, 1);
    assert_eq!(r.fake.count("SuspendActor"), 0);
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(
        r.door.sweep().await.suspended,
        [(actor.clone(), SuspendFor::Idle)]
    );
    r.door.logged(&line(&id, 200));
    assert_eq!(r.door.stats().unmatched, 1);
    assert_eq!(r.door.in_flight(&actor), 0);
}

/// `DELETE` with a request of the session in
/// flight ends the session at once, at its caller's word; the request's
/// count goes with its line, and the name opens a new session meanwhile.
#[tokio::test]
async fn delete_with_a_request_in_flight_ends_the_session_and_the_count_goes_with_its_line() {
    let r = settled_rig(notes()).await;
    let (actor, id) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    let uid = r.fake.actor("growth", &actor).unwrap().uid().to_owned();
    assert_eq!(r.door.in_flight(&actor), 1);
    assert_eq!(
        refusal(&r.ask(end_of(Claims::Pod(LISTED_POD), "s1")).await).0,
        204
    );
    assert!(r.fake.actor("growth", &actor).is_none());
    assert!(r.door.running().is_empty());
    let (again, _) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    assert_eq!(again, actor);
    assert_ne!(r.fake.actor("growth", &actor).unwrap().uid(), uid);
    assert_eq!(r.door.in_flight(&actor), 2, "the cut request, and the new");
    r.door.logged(&line(&id, 503));
    assert_eq!(r.door.in_flight(&actor), 1);
}

#[tokio::test]
async fn delete_on_the_session_path_ends_the_caller_s_own_session_and_no_other() {
    let r = settled_rig(notes()).await;
    let (mine, _) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    let (theirs, _) = let_in(&r, Claims::Actor(LISTED_ACTOR), "s1").await;
    let uid = r.fake.actor("growth", &mine).unwrap().uid().to_owned();
    let before = r.fake.count("CreateActor");
    let answer = r.ask(end_of(Claims::Pod(LISTED_POD), "s1")).await;
    assert_eq!(refusal(&answer), (204, String::new(), None));
    assert!(target(&answer).is_none());
    assert!(r.fake.actor("growth", &mine).is_none(), "the caller's own");
    assert!(r.fake.actor("growth", &theirs).is_some(), "and no other");
    // Again: there is nothing of the caller's to end.
    let q = end_of(Claims::Pod(LISTED_POD), "s1");
    let id = request_id(&q);
    assert_eq!(
        refusal(&r.ask(q).await),
        (
            404,
            format!("{}\n", Sentence::NoSession.sentence("growth", &id)),
            None
        )
    );
    // Another method on the path, and the scenario's suspend from a
    // listed caller, not offered.
    let q = with_method(end_of(Claims::Pod(LISTED_POD), "s1"), "GET");
    let id = request_id(&q);
    assert_eq!(
        refusal(&r.ask(q).await),
        (
            405,
            format!("{}\n", Sentence::OnlyDelete.sentence("growth", &id)),
            None
        )
    );
    let q = with_method(
        question(
            "growth/notes",
            "/growth/notes/_tenir/suspend",
            Claims::Pod(LISTED_POD),
            &[(SESSION_HEADER, "s1")],
        ),
        "POST",
    );
    let (status, body, _) = refusal(&r.ask(q).await);
    assert_eq!(status, 501);
    assert!(
        body.contains("_tenir/suspend") && !body.contains("ending a session"),
        "{body}"
    );
    // The name opens a new, empty session.
    let (again, _) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    assert_eq!(again, mine);
    assert_ne!(r.fake.actor("growth", &mine).unwrap().uid(), uid);
    assert_eq!(r.fake.count("CreateActor"), before + 1);
}

/// `DELETE` for sessions that do not
/// exist is answered from one read each, before the agent's lock and with
/// no task: a caller sending fresh names queues nothing.
#[tokio::test]
async fn delete_for_fresh_names_is_404_from_one_read_each_and_before_the_agent_s_lock() {
    let file = notes();
    let r = settled_rig(file.clone()).await;
    let (kept, _) = let_in(&r, Claims::Pod(LISTED_POD), "kept").await;
    r.fake.forget_calls();
    let held = r.driver.hold_lock(&file.agent).await;
    let questions: Vec<_> = (0..100)
        .map(|i| end_of(Claims::Pod(LISTED_POD), &format!("new-{i}")))
        .collect();
    let decided = tokio::time::timeout(
        Duration::from_secs(10),
        futures::future::join_all(questions.iter().map(|q| r.door.decide(q))),
    )
    .await
    .expect("an end of a session that does not exist waited on the agent's lock");
    for (decision, q) in decided.iter().zip(&questions) {
        match decision {
            Decision::Refused(refused) => assert_eq!(
                (refused.status, refused.body.clone()),
                (404, Sentence::NoSession.sentence("growth", &request_id(q)))
            ),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(r.fake.count("GetActor"), 100, "{:?}", r.fake.calls());
    assert_eq!(r.fake.calls().len(), 100, "{:?}", r.fake.calls());
    assert_eq!(
        r.driver.lock_users(&file.agent),
        1,
        "the test's guard alone"
    );
    drop(held);
    // A session that exists is still ended.
    assert_eq!(
        refusal(&r.ask(end_of(Claims::Pod(LISTED_POD), "kept")).await).0,
        204
    );
    assert!(r.fake.actor("growth", &kept).is_none());
}

#[tokio::test]
async fn a_tenant_named_in_tenir_tenant_is_ended_by_no_caller() {
    let mut f = notes_file();
    f.settings.per = tenir_record::agent::Per::Tenant;
    f.settings.tenants_from = f.settings.callers.clone();
    let r = settled_rig(read(&f)).await;
    let q = with_method(
        question(
            "growth/notes",
            "/growth/notes/_tenir/session",
            Claims::Pod(LISTED_POD),
            &[(TENANT_HEADER, "acme")],
        ),
        "DELETE",
    );
    let id = request_id(&q);
    assert_eq!(
        refusal(&r.ask(q).await),
        (
            403,
            format!("{}\n", Sentence::SharedTenant.sentence("growth", &id)),
            None
        )
    );
    assert_eq!(r.fake.count("DeleteActor"), 0);
}

/// The team's scenario account ends a candidate tenant's session that it
/// named in `Tenir-Tenant`, as it ends a candidate session: a proof of an
/// agent per tenant ends each of its runs, so that its candidate sessions
/// never reach their cap. The same end on the serving route is refused
/// (above).
#[tokio::test]
async fn the_scenario_account_ends_a_candidate_tenant_it_named() {
    let mut f = notes_file();
    f.settings.per = tenir_record::agent::Per::Tenant;
    let r = settled_rig(read(&f)).await;
    let open = question(
        "growth/notes/_candidate",
        "/growth/notes/_candidate/v2/x",
        Claims::Pod(SCENARIO_POD),
        &[(TENANT_HEADER, "tenir-proof-1")],
    );
    let target = target(&r.ask(open).await).expect("the candidate tenant's session");
    let actor = target.strip_prefix("growth/").unwrap().to_owned();
    assert!(actor.starts_with("notes--p"), "{actor}");
    assert!(r.fake.actor("growth", &actor).is_some());
    let end = with_method(
        question(
            "growth/notes/_candidate",
            "/growth/notes/_candidate/v2/_tenir/session",
            Claims::Pod(SCENARIO_POD),
            &[(TENANT_HEADER, "tenir-proof-1")],
        ),
        "DELETE",
    );
    assert_eq!(refusal(&r.ask(end).await).0, 204);
    assert!(r.fake.actor("growth", &actor).is_none());
}

#[tokio::test]
async fn a_request_past_at_once_suspends_the_quietest_idle_session_and_gets_in() {
    let r = settled_rig(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 2;
    }))
    .await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    let (two, id) = let_in(&r, Claims::Pod(LISTED_POD), "two").await;
    r.door.logged(&line(&id, 200));
    let (three, _) = let_in(&r, Claims::Pod(LISTED_POD), "three").await;
    assert_eq!(state(&r, &one), ActorState::Suspended, "the quietest");
    assert_eq!(state(&r, &two), ActorState::Running);
    assert_eq!(state(&r, &three), ActorState::Running);
    assert_eq!(r.fake.suspend_modes(), [DurabilityMode::Synchronous]);
}

/// Two new sessions arrive at `atOnce`, with one session that can be
/// suspended to make room. The first reserves that session before its find
/// and its open; the second finds none to suspend and is refused before
/// anything is opened for it: one actor is created, not two. Fails when
/// the session to suspend is chosen only after the open: both open an
/// actor, and the second is refused after its own was made.
#[tokio::test]
async fn of_two_new_sessions_for_one_place_the_second_is_refused_before_its_open() {
    let r = settled_rig(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 1;
    }))
    .await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    let made = r.fake.count("CreateActor");
    r.fake.delay("CreateActor", Duration::from_millis(300));
    let a = serving("x", Claims::Pod(LISTED_POD), Some("a"));
    let b = serving("x", Claims::Pod(LISTED_POD), Some("b"));
    // "a" is asked first, "b" while "a" is still being opened.
    let (for_a, for_b) = tokio::join!(r.door.decide(&a), r.door.decide(&b));
    assert!(
        matches!(for_a, Decision::Allowed { .. }),
        "{for_a:?} {for_b:?}"
    );
    assert!(is_at_once(&for_b), "{for_b:?}");
    assert_eq!(
        r.fake.count("CreateActor"),
        made + 1,
        "one actor, not one for the refused session too"
    );
    assert_eq!(state(&r, &one), ActorState::Suspended);
}

/// The session reserved to make room for a new session whose open then
/// fails is given back: while the find runs, it is no one else's to
/// suspend, and another new session is refused; once the open has failed,
/// the other's retry makes its room with it.
#[tokio::test]
async fn a_session_reserved_for_an_open_that_fails_is_given_back() {
    let r = settled_rig(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 1;
    }))
    .await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.delay("GetActor", Duration::from_millis(300));
    r.fake
        .fail("CreateActor", Code::Internal, "the open fails", 1);
    let door = r.door.clone();
    let a = serving("x", Claims::Pod(LISTED_POD), Some("a"));
    let for_a = tokio::spawn(async move { door.decide(&a).await });
    under_way(&r, "GetActor").await;
    let for_b = r
        .door
        .decide(&serving("x", Claims::Pod(LISTED_POD), Some("b")))
        .await;
    assert!(is_at_once(&for_b), "one is reserved for a: {for_b:?}");
    let for_a = for_a.await.unwrap();
    assert!(matches!(for_a, Decision::Refused(_)), "{for_a:?}");
    assert_eq!(r.door.running(), std::slice::from_ref(&one), "given back");
    assert_eq!(r.fake.count("SuspendActor"), 0);
    r.fake.delay("GetActor", Duration::ZERO);
    let (_b, _) = let_in(&r, Claims::Pod(LISTED_POD), "b").await;
    assert_eq!(state(&r, &one), ActorState::Suspended);
}

/// The door gives up a new session's question while its actor is still
/// being opened, slowly; the open goes on as its own task, and so does the
/// reservation of the session that will make its room: a second new
/// session that comes meanwhile finds nothing to suspend and is refused
/// before anything is opened for it, and the first one's retry gets in.
/// Fails when the reservation goes with the question.
#[tokio::test]
async fn a_reservation_outlives_the_question_envoy_gives_up_and_the_retry_finds_it() {
    let r = settled_rig(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 1;
    }))
    .await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.delay("CreateActor", Duration::from_millis(1500));
    let door = r.door.clone();
    let first = tokio::spawn(async move {
        door.decide(&serving("x", Claims::Pod(LISTED_POD), Some("new")))
            .await
    });
    under_way(&r, "CreateActor").await;
    // The door gives the question up; the open goes on.
    first.abort();
    let _ = first.await;
    let made = r.fake.count("CreateActor");
    let other = r
        .door
        .decide(&serving("x", Claims::Pod(LISTED_POD), Some("other")))
        .await;
    assert!(is_at_once(&other), "{other:?}");
    assert_eq!(
        r.fake.count("CreateActor"),
        made,
        "nothing opened for other"
    );
    let again = r
        .door
        .decide(&serving("x", Claims::Pod(LISTED_POD), Some("new")))
        .await;
    assert!(matches!(again, Decision::Allowed { .. }), "{again:?}");
    assert_eq!(
        r.fake.count("CreateActor"),
        made,
        "the retry opened nothing"
    );
    assert_eq!(state(&r, &one), ActorState::Suspended);
}

/// A new session's open takes longer than a reservation is kept, and the
/// door gives up its question during the open: the session reserved to
/// make its room stays reserved while the open runs and for the hold time
/// after it ends, so a third new session is refused meanwhile before
/// anything is opened for it, and the first one's retry gets in. Fails when
/// the hold time counts from the first question: the third takes the
/// reserved session once the hold has passed, during the open.
#[tokio::test]
async fn an_open_slower_than_the_hold_time_keeps_its_reservation_and_the_retry_gets_in() {
    let r = settled_rig(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 1;
    }))
    .await;
    r.door.set_hold(Duration::from_millis(500));
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.delay("CreateActor", Duration::from_millis(1500));
    let door = r.door.clone();
    let first = tokio::spawn(async move {
        door.decide(&serving("x", Claims::Pod(LISTED_POD), Some("new")))
            .await
    });
    under_way(&r, "CreateActor").await;
    first.abort();
    let _ = first.await;
    let made = r.fake.count("CreateActor");
    // Past the hold time, with the open still running.
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(r.fake.in_server("CreateActor"), 1, "the open still runs");
    let third = r
        .door
        .decide(&serving("x", Claims::Pod(LISTED_POD), Some("third")))
        .await;
    assert!(is_at_once(&third), "{third:?}");
    assert_eq!(
        r.fake.count("CreateActor"),
        made,
        "nothing opened for third"
    );
    for _ in 0..200 {
        if r.fake.in_server("CreateActor") == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let again = r
        .door
        .decide(&serving("x", Claims::Pod(LISTED_POD), Some("new")))
        .await;
    assert!(matches!(again, Decision::Allowed { .. }), "{again:?}");
    assert_eq!(
        r.fake.count("CreateActor"),
        made,
        "the retry opened nothing"
    );
    assert_eq!(state(&r, &one), ActorState::Suspended);
}

/// A reservation whose new session's caller never comes back goes once the
/// hold time has passed since the open ended: until then a third new
/// session is refused, and after it the third makes its room with the
/// session that was reserved. Fails when reservations are never given up:
/// the third is refused for the whole term.
#[tokio::test]
async fn a_reservation_nobody_comes_back_for_is_given_up_after_the_hold_time() {
    let r = settled_rig(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 1;
    }))
    .await;
    r.door.set_hold(Duration::from_millis(500));
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.delay("CreateActor", Duration::from_millis(300));
    let door = r.door.clone();
    let first = tokio::spawn(async move {
        door.decide(&serving("x", Claims::Pod(LISTED_POD), Some("new")))
            .await
    });
    under_way(&r, "CreateActor").await;
    first.abort();
    let _ = first.await;
    for _ in 0..200 {
        if r.fake.in_server("CreateActor") == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    r.fake.delay("CreateActor", Duration::ZERO);
    let third = r
        .door
        .decide(&serving("x", Claims::Pod(LISTED_POD), Some("third")))
        .await;
    assert!(is_at_once(&third), "still reserved: {third:?}");
    assert_eq!(state(&r, &one), ActorState::Running);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let (_third, _) = let_in(&r, Claims::Pod(LISTED_POD), "third").await;
    assert_eq!(state(&r, &one), ActorState::Suspended);
}

/// A session reserved to make room is not being suspended: a request of
/// its own that comes while the new session's actor is opened is let in at
/// once, which takes the reservation away; the new session then finds no
/// session to suspend and is refused, and nothing is suspended. Fails when
/// the reservation keeps the reserved session's requests waiting.
#[tokio::test]
async fn a_request_for_a_reserved_session_during_the_open_is_let_in_and_suspends_nothing() {
    let r = settled_rig(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 1;
    }))
    .await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.delay("CreateActor", Duration::from_millis(800));
    let door = r.door.clone();
    let for_new = tokio::spawn(async move {
        door.decide(&serving("x", Claims::Pod(LISTED_POD), Some("new")))
            .await
    });
    under_way(&r, "CreateActor").await;
    let asked = std::time::Instant::now();
    let for_one = r
        .door
        .decide(&serving("x", Claims::Pod(LISTED_POD), Some("one")))
        .await;
    assert_eq!(
        for_one,
        Decision::Allowed {
            actor: one.clone(),
            restored: None
        }
    );
    assert!(
        asked.elapsed() < Duration::from_millis(500),
        "one waited {:?}",
        asked.elapsed()
    );
    let for_new = for_new.await.unwrap();
    assert!(is_at_once(&for_new), "{for_new:?}");
    assert_eq!(r.fake.count("SuspendActor"), 0);
    assert_eq!(state(&r, &one), ActorState::Running);
}

/// The caller of a session reserved to make room ends it while the new
/// session's actor is opened: the end is not refused for a suspend under
/// way, and ends the session. (The end takes the agent's lock, which the
/// open holds, so it goes on once the open is over.) Nothing is suspended;
/// the new session gets in, or is refused for `atOnce` if its place is
/// looked at while the end still runs. Fails when the reservation reads as
/// a suspend under way: the end is refused with 503.
#[tokio::test]
async fn a_reserved_session_s_caller_ends_it_during_the_open() {
    let r = settled_rig(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 1;
    }))
    .await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.delay("CreateActor", Duration::from_millis(800));
    let door = r.door.clone();
    let for_new = tokio::spawn(async move {
        door.decide(&serving("x", Claims::Pod(LISTED_POD), Some("new")))
            .await
    });
    under_way(&r, "CreateActor").await;
    let ended = refusal(&r.ask(end_of(Claims::Pod(LISTED_POD), "one")).await);
    assert_eq!(ended.0, 204, "{ended:?}");
    assert!(r.fake.actor("growth", &one).is_none());
    let for_new = for_new.await.unwrap();
    assert!(
        matches!(for_new, Decision::Allowed { .. }) || is_at_once(&for_new),
        "{for_new:?}"
    );
    assert_eq!(r.fake.count("SuspendActor"), 0);
}

/// Run 49049056310 of the suite: the door's access log sends its lines in
/// batches, a second apart by default and from each door pod on its own
/// timer, so a line comes up to a second after its answer, and the lines of
/// two sessions come in any order. The session quiet longest is the one
/// whose last answer ended first, by the line's own times, not the one
/// whose line came first. Here life-1, idle-suspended and resumed, ends its
/// request a quarter of a second before max-1 ends its own, but max-1's
/// line comes first.
#[tokio::test]
async fn room_goes_to_the_session_whose_last_answer_ended_first_whatever_order_the_lines_come_in() {
    let r = settled_rig(quick(|f| f.settings.at_once = 2)).await;
    let (life, id) = let_in(&r, Claims::Pod(LISTED_POD), "life-1").await;
    r.door.logged(&line(&id, 200));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        r.door.sweep().await.suspended,
        [(life.clone(), SuspendFor::Idle)]
    );
    // Its caller reads it again: the router resumes it.
    let (again, life_read) = let_in(&r, Claims::Pod(LISTED_POD), "life-1").await;
    assert_eq!(again, life);
    tokio::time::sleep(Duration::from_millis(250)).await;
    let (max_1, max_read) = let_in(&r, Claims::Pod(LISTED_POD), "max-1").await;
    // max-1's line first, then life-1's: from two door pods' batches.
    r.door
        .logged(&timed_line(&max_read, Duration::from_millis(5)));
    r.door
        .logged(&timed_line(&life_read, Duration::from_millis(200)));
    let (max_2, _) = let_in(&r, Claims::Pod(LISTED_POD), "max-2").await;
    assert_eq!(
        (state(&r, &life), state(&r, &max_1), state(&r, &max_2)),
        (
            ActorState::Suspended,
            ActorState::Running,
            ActorState::Running
        ),
        "life-1's answer ended first: it is the quietest"
    );
}

/// N requests at once for one suspended
/// session, with the agent at `atOnce`, suspend one session, not N.
#[tokio::test]
async fn requests_at_once_for_one_suspended_session_make_room_once() {
    let r = settled_rig(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 2;
    }))
    .await;
    let (s, id) = let_in(&r, Claims::Pod(LISTED_POD), "s").await;
    r.door.logged(&line(&id, 200));
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    let (two, id) = let_in(&r, Claims::Pod(LISTED_POD), "two").await;
    r.door.logged(&line(&id, 200));
    assert_eq!(state(&r, &s), ActorState::Suspended, "s made room for two");
    assert_eq!(r.fake.count("SuspendActor"), 1);
    // Five requests for s at once, while the suspend that makes its room
    // takes 300 ms.
    r.fake.delay("SuspendActor", Duration::from_millis(300));
    let questions: Vec<CheckRequest> = (0..5)
        .map(|_| serving("x", Claims::Pod(LISTED_POD), Some("s")))
        .collect();
    let answers = futures::future::join_all(questions.iter().map(|q| r.door.decide(q))).await;
    for answer in &answers {
        assert_eq!(
            answer,
            &Decision::Allowed {
                actor: s.clone(),
                restored: None
            },
            "{answers:?}"
        );
    }
    assert_eq!(
        r.fake.count("SuspendActor"),
        2,
        "one more suspend, not five"
    );
    let states = [state(&r, &one), state(&r, &two)];
    assert_eq!(
        states
            .iter()
            .filter(|st| **st == ActorState::Suspended)
            .count(),
        1,
        "{states:?}"
    );
}

#[tokio::test]
async fn with_every_running_session_busy_a_session_past_at_once_is_503_with_retry_after_and_no_call()
 {
    let r = settled_rig(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 2;
    }))
    .await;
    let (one, first) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    let (_two, _) = let_in(&r, Claims::Pod(LISTED_POD), "two").await;
    r.fake.forget_calls();
    let (status, body, retry) = refusal(
        &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("three")))
            .await,
    );
    assert_eq!((status, retry.as_deref()), (503, Some("5")));
    assert_eq!(
        body,
        "notes runs as many sessions as it may at once (2, its atOnce), and none of them can be suspended now to make room: try again later\n"
    );
    assert!(r.fake.calls().is_empty(), "{:?}", r.fake.calls());
    // Once one's request ends, it makes room.
    r.door.logged(&line(&first, 200));
    let (_three, _) = let_in(&r, Claims::Pod(LISTED_POD), "three").await;
    assert_eq!(state(&r, &one), ActorState::Suspended);
}

/// A suspend that makes room and
/// outlasts [`WAIT_MOST`] gives the caller try again later, with
/// `Retry-After`, inside the door's 3 s; it goes on, and the place it frees
/// is held for the caller's retry.
#[tokio::test]
async fn room_whose_suspend_outlasts_the_wait_is_503_and_the_retry_finds_the_place() {
    let r = settled_rig(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 1;
    }))
    .await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    // "two" makes room by suspending "one"; then "one" makes room by
    // suspending "two", slowly.
    let (two, id) = let_in(&r, Claims::Pod(LISTED_POD), "two").await;
    r.door.logged(&line(&id, 200));
    assert_eq!(state(&r, &one), ActorState::Suspended);
    r.fake.delay("SuspendActor", Duration::from_millis(2600));
    let asked = std::time::Instant::now();
    let (status, _, retry) = refusal(
        &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("one")))
            .await,
    );
    let took = asked.elapsed();
    assert_eq!((status, retry.as_deref()), (503, Some("2")));
    assert!(
        took < Duration::from_millis(2600),
        "answered after {took:?}"
    );
    // The suspend goes on, and holds the place it frees for "one".
    for _ in 0..200 {
        if r.door.running() == std::slice::from_ref(&one) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(r.door.running(), std::slice::from_ref(&one));
    assert_eq!(state(&r, &two), ActorState::Suspended);
    let suspends = r.fake.count("SuspendActor");
    let (again, _) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    assert_eq!(again, one);
    assert_eq!(r.fake.count("SuspendActor"), suspends, "no other suspend");
}

/// Whether `decision` is the refusal for `atOnce`, which a retry cures:
/// 503 with `Retry-After` of [`AT_ONCE_RETRY_AFTER_SECONDS`].
fn is_at_once(decision: &Decision) -> bool {
    matches!(decision, Decision::Refused(r)
        if r.status == 503 && r.retry_after == Some(AT_ONCE_RETRY_AFTER_SECONDS))
}

/// The victim's own request waits
/// through the suspend that makes room for another session. The place goes
/// to the session it was made for, in one step with the suspend's end: that
/// session gets in, and the victim's request is told to come back later as
/// for any full agent, and no other suspend is asked.
#[tokio::test]
async fn the_victim_s_own_request_waiting_through_a_room_suspend_does_not_take_the_place() {
    let r = settled_rig(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 1;
    }))
    .await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    let (two, id) = let_in(&r, Claims::Pod(LISTED_POD), "two").await;
    r.door.logged(&line(&id, 200));
    assert_eq!(state(&r, &one), ActorState::Suspended);
    r.fake.delay("SuspendActor", Duration::from_millis(800));
    let suspends = r.fake.count("SuspendActor");
    // "one" makes room by suspending "two"; "two"'s own request comes
    // during that suspend and waits for it.
    let q_one = serving("x", Claims::Pod(LISTED_POD), Some("one"));
    let id_one = request_id(&q_one);
    let door = r.door.clone();
    let for_one = tokio::spawn(async move { door.decide(&q_one).await });
    under_way(&r, "SuspendActor").await;
    let door = r.door.clone();
    let q_two = serving("x", Claims::Pod(LISTED_POD), Some("two"));
    let for_two = tokio::spawn(async move { door.decide(&q_two).await });
    let (for_one, for_two) = (for_one.await.unwrap(), for_two.await.unwrap());
    assert_eq!(
        for_one,
        Decision::Allowed {
            actor: one.clone(),
            restored: None
        }
    );
    assert!(is_at_once(&for_two), "{for_two:?}");
    assert_eq!(
        r.fake.count("SuspendActor"),
        suspends + 1,
        "no other suspend"
    );
    assert_eq!(state(&r, &two), ActorState::Suspended);
    // Once "one"'s request ends, "two"'s retry makes its own room.
    assert_eq!(r.fake.request("growth", &one).status, 200);
    r.door.logged(&line(&id_one, 200));
    let (again, _) = let_in(&r, Claims::Pod(LISTED_POD), "two").await;
    assert_eq!(again, two);
    assert_eq!(state(&r, &one), ActorState::Suspended);
}

/// A request that waits through
/// its own session's idle suspend gets in, though another session asked
/// for a place as the suspend ended: the session keeps its place, and the
/// caller sees nothing.
#[tokio::test]
async fn a_request_waiting_through_its_session_s_idle_suspend_keeps_the_place_from_another_session()
{
    let r = settled_rig(quick(|f| f.settings.at_once = 1)).await;
    let (other, id) = let_in(&r, Claims::Pod(LISTED_POD), "other").await;
    r.door.logged(&line(&id, 200));
    let (s1, id) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    r.door.logged(&line(&id, 200));
    assert_eq!(state(&r, &other), ActorState::Suspended);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    r.fake.delay("SuspendActor", Duration::from_millis(800));
    // s1's request comes during its idle suspend and waits for it.
    let door = r.door.clone();
    let for_s1 = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        door.decide(&serving("x", Claims::Pod(LISTED_POD), Some("s1")))
            .await
    });
    let swept = r.door.sweep().await;
    assert_eq!(swept.suspended, [(s1.clone(), SuspendFor::Idle)]);
    // "other" asks for a place the moment the suspend has ended, before
    // s1's request has looked again.
    let for_other = r
        .door
        .decide(&serving("x", Claims::Pod(LISTED_POD), Some("other")))
        .await;
    assert!(is_at_once(&for_other), "{for_other:?}");
    assert_eq!(
        for_s1.await.unwrap(),
        Decision::Allowed {
            actor: s1.clone(),
            restored: None
        }
    );
    assert_eq!(r.door.running(), std::slice::from_ref(&s1));
    assert_eq!(state(&r, &other), ActorState::Suspended);
}

/// A place held for a session that
/// never comes back for it is no victim while the session may still come
/// back, and is given up after, with no call: a caller who never returns
/// holds nothing.
#[tokio::test]
async fn a_held_place_nobody_comes_back_for_is_given_up() {
    let r = settled_rig(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 1;
    }))
    .await;
    r.door.set_hold(Duration::from_millis(1500));
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    let (two, id) = let_in(&r, Claims::Pod(LISTED_POD), "two").await;
    r.door.logged(&line(&id, 200));
    // "one" makes room by suspending "two", slowly; its caller stops
    // waiting and never comes back.
    r.fake.delay("SuspendActor", Duration::from_millis(2600));
    let (status, _, _) = refusal(
        &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("one")))
            .await,
    );
    assert_eq!(status, 503);
    for _ in 0..200 {
        if r.door.running() == std::slice::from_ref(&one) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(r.door.running(), std::slice::from_ref(&one), "held for one");
    r.fake.delay("SuspendActor", Duration::ZERO);
    let suspends = r.fake.count("SuspendActor");
    // While the place is held, "one" is no victim.
    let held = r
        .door
        .decide(&serving("x", Claims::Pod(LISTED_POD), Some("two")))
        .await;
    assert!(is_at_once(&held), "{held:?}");
    assert_eq!(r.fake.count("SuspendActor"), suspends);
    // After the hold, the place is free with no call.
    tokio::time::sleep(Duration::from_millis(1600)).await;
    let (again, _) = let_in(&r, Claims::Pod(LISTED_POD), "two").await;
    assert_eq!(again, two);
    assert_eq!(r.fake.count("SuspendActor"), suspends, "no suspend of one");
    assert_eq!(r.door.running(), std::slice::from_ref(&two));
    assert_eq!(state(&r, &one), ActorState::Suspended);
}

/// A suspend that fails keeps the
/// session's place, makes no room, and is not asked again before its
/// backoff ([`SUSPEND_BACKOFF_FIRST`]); then it is.
#[tokio::test]
async fn a_suspend_that_fails_keeps_the_place_and_is_asked_again_only_after_its_backoff() {
    let r = settled_rig(quick(|f| f.settings.at_once = 1)).await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    r.fake
        .fail("SuspendActor", Code::Unavailable, "the worker is busy", 1);
    assert_eq!(r.door.sweep().await, Swept::default());
    assert_eq!(r.fake.count("SuspendActor"), 1);
    assert_eq!(state(&r, &one), ActorState::Running);
    assert_eq!(
        r.door.running(),
        std::slice::from_ref(&one),
        "it keeps its place"
    );
    // No room is made with it, and the next sweeps ask nothing.
    let (status, _, retry) = refusal(
        &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("two")))
            .await,
    );
    assert_eq!((status, retry.as_deref()), (503, Some("5")));
    assert_eq!(r.door.sweep().await, Swept::default());
    assert_eq!(r.fake.count("SuspendActor"), 1, "backing off");
    tokio::time::sleep(SUSPEND_BACKOFF_FIRST).await;
    assert_eq!(
        r.door.sweep().await.suspended,
        [(one.clone(), SuspendFor::Idle)]
    );
    assert_eq!(state(&r, &one), ActorState::Suspended);
}

/// A suspend that finds its session between two states asks nothing, keeps
/// the session's place, and looks again only after its backoff.
#[tokio::test]
async fn a_suspend_that_finds_its_session_between_two_states_keeps_the_place_and_backs_off() {
    let r = settled_rig(quick(|_| {})).await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    r.fake.set_state("growth", &one, ActorState::Suspending);
    r.fake.forget_calls();
    assert_eq!(r.door.sweep().await, Swept::default());
    assert_eq!(r.fake.count("SuspendActor"), 0);
    assert_eq!(
        r.door.running(),
        std::slice::from_ref(&one),
        "it keeps its place"
    );
    let looked = r.fake.calls().len();
    assert_eq!(r.door.sweep().await, Swept::default());
    assert_eq!(r.fake.calls().len(), looked, "backing off: no read either");
    r.fake.set_state("growth", &one, ActorState::Running);
    tokio::time::sleep(SUSPEND_BACKOFF_FIRST).await;
    assert_eq!(
        r.door.sweep().await.suspended,
        [(one.clone(), SuspendFor::Idle)]
    );
}

#[tokio::test]
async fn room_is_made_only_once_the_driver_has_led_for_the_answer_limit() {
    let r = rig_with(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 1;
    }))
    .await;
    r.door.set_slack(Duration::ZERO);
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    // The other replica's requests may still be in flight.
    assert_eq!(
        refusal(
            &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("two")))
                .await
        )
        .0,
        503
    );
    assert_eq!(r.fake.count("SuspendActor"), 0);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let (_two, _) = let_in(&r, Claims::Pod(LISTED_POD), "two").await;
    assert_eq!(state(&r, &one), ActorState::Suspended);
}

/// A session that crashed before its first save has no
/// durable snapshot to go back to, and is not reverted: it is refused with
/// a fixed sentence, gives back its place, and its caller ends it.
#[tokio::test]
async fn a_crashed_session_with_no_save_is_refused_with_a_fixed_sentence_gives_back_its_place_and_can_be_ended()
 {
    let r = settled_rig(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 1;
    }))
    .await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.crash_out_of_memory("growth", &one);
    pass(&r).await;
    let q = serving("x", Claims::Pod(LISTED_POD), Some("one"));
    let id = request_id(&q);
    assert_eq!(
        refusal(&r.ask(q).await),
        (
            503,
            format!("{}\n", Sentence::Crashed.sentence("growth", &id)),
            None
        )
    );
    // Its place is free: another session runs with no suspend.
    let (_two, _) = let_in(&r, Claims::Pod(LISTED_POD), "two").await;
    assert_eq!(r.fake.count("SuspendActor"), 0);
    // Its caller ends it.
    assert_eq!(
        refusal(&r.ask(end_of(Claims::Pod(LISTED_POD), "one")).await).0,
        204
    );
    assert!(r.fake.actor("growth", &one).is_none());
}

#[tokio::test]
async fn a_crashed_session_with_no_save_found_by_its_first_request_is_refused() {
    let r = settled_rig(notes()).await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    r.fake.crash_out_of_memory("growth", &one);
    // A server that has not seen the session, as after a restart.
    let fresh = Door::new(r.driver.clone(), Arc::new(Fixed::of([notes()])));
    match fresh
        .decide(&serving("x", Claims::Pod(LISTED_POD), Some("one")))
        .await
    {
        Decision::Refused(refused) => assert_eq!(refused.status, 503),
        other => panic!("{other:?}"),
    }
}

/// A list read between the moment the server let a request in and the
/// router's resume says `SUSPENDED`: the session keeps its place while its
/// request is in flight, so `atOnce` holds.
#[tokio::test]
async fn a_list_read_before_the_router_resumed_a_session_does_not_free_its_place() {
    let r = settled_rig_for(
        quick(|f| {
            f.settings.suspend_after = every("1h");
            f.settings.at_once = 1;
            f.settings.answer_within = every("3s");
        }),
        3,
    )
    .await;
    let q = serving("x", Claims::Pod(LISTED_POD), Some("one"));
    let first = request_id(&q);
    let one = target(&r.ask(q).await).unwrap();
    let one = one.strip_prefix("growth/").unwrap();
    // The router has not resumed it yet.
    assert_eq!(state(&r, one), ActorState::Suspended);
    pass(&r).await;
    let (status, _, retry) = refusal(
        &r.ask(serving("x", Claims::Pod(LISTED_POD), Some("two")))
            .await,
    );
    assert_eq!((status, retry.as_deref()), (503, Some("5")));
    assert_eq!(r.door.running(), [one.to_owned()]);
    // Its request ends; a list now frees its place, and "two" gets in.
    r.door.logged(&line(&first, 200));
    pass(&r).await;
    assert!(r.door.running().is_empty());
    let (_two, _) = let_in(&r, Claims::Pod(LISTED_POD), "two").await;
}

/// CI's job `door`, run 49072530550, case `real driver: atOnce, busy`: a
/// pass listed the team's actors while the session the driver was about to
/// suspend for room still ran, and the server took that list after the
/// suspend. The list brought the suspended session back among the running
/// ones, one more than `atOnce`; the next session that needed room chose it,
/// "suspended" it again with no call, found no place freed, and was told
/// "no place to run was left after a suspend" (503, `Retry-After: 2`) after
/// an actor had been opened for it, instead of the refusal for `atOnce`.
/// The server's word, a suspend after the list was read, wins over the list.
#[tokio::test]
async fn a_list_read_before_a_room_suspend_does_not_bring_the_victim_back() {
    let r = settled_rig(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 2;
    }))
    .await;
    let (one, id) = let_in(&r, Claims::Pod(LISTED_POD), "one").await;
    r.door.logged(&line(&id, 200));
    let (two, id) = let_in(&r, Claims::Pod(LISTED_POD), "two").await;
    r.door.logged(&line(&id, 200));
    // A pass reads the list while "one" runs ...
    let stamp = r.driver.count_stamp();
    let listed = r.driver.actors().await.unwrap();
    // ... "three" makes room by suspending "one", and keeps its request in
    // flight ...
    let (three, _) = let_in(&r, Claims::Pod(LISTED_POD), "three").await;
    assert_eq!(state(&r, &one), ActorState::Suspended);
    // ... and the server takes the pass's list only now.
    heard(&r, stamp, &listed).await;
    let mut running = vec![two.clone(), three.clone()];
    running.sort();
    assert_eq!(
        r.door.running(),
        running,
        "one was suspended after the list was read"
    );
    // Every running session has a request in flight: a fourth is refused
    // for atOnce, before any call.
    let _ = let_in(&r, Claims::Pod(LISTED_POD), "two").await;
    r.fake.forget_calls();
    let four = serving("x", Claims::Pod(LISTED_POD), Some("four"));
    let decision = r.door.decide(&four).await;
    assert!(is_at_once(&decision), "{decision:?}");
    assert!(r.fake.calls().is_empty(), "{:?}", r.fake.calls());
}

/// The same race on the server's count of requests: a list read before a
/// session was opened, taken after the session's first answer ended, must
/// not make the server forget when that answer ended. Forgotten, the
/// session counted as quiet since it was let in, and room went to it
/// instead of to the session whose last answer ended first.
#[tokio::test]
async fn a_list_read_before_a_session_opened_keeps_when_its_last_answer_ended() {
    let r = settled_rig(quick(|f| {
        f.settings.suspend_after = every("1h");
        f.settings.at_once = 2;
    }))
    .await;
    let (early, early_id) = let_in(&r, Claims::Pod(LISTED_POD), "early").await;
    // A pass reads the list: "late" is not opened yet.
    let stamp = r.driver.count_stamp();
    let listed = r.driver.actors().await.unwrap();
    let (late, late_id) = let_in(&r, Claims::Pod(LISTED_POD), "late").await;
    // "early"'s answer ends first, then "late"'s.
    r.door.logged(&line(&early_id, 200));
    r.door.logged(&line(&late_id, 200));
    heard(&r, stamp, &listed).await;
    let _ = let_in(&r, Claims::Pod(LISTED_POD), "third").await;
    assert_eq!(
        (state(&r, &early), state(&r, &late)),
        (ActorState::Suspended, ActorState::Running),
        "early's answer ended first: it is the quietest"
    );
}

mod faults;
mod names;
mod versions;

/// The team's scenario account, the one caller of a candidate session's
/// suspend.
const SCENARIO: &str = "system:serviceaccount:tenir-runs-growth:tenir-scenario";

/// A question on `notes`' candidate route for version `v2`, at `rest`.
fn on_candidate(rest: &str, who: Claims<'_>, session: &str) -> CheckRequest {
    question(
        "growth/notes/_candidate",
        &format!("/growth/notes/_candidate/v2/{rest}"),
        who,
        &[(SESSION_HEADER, session)],
    )
}

/// `POST …/_tenir/suspend` of `who`'s `session`: on the candidate route
/// when `candidate_route`, else on the serving route.
fn suspend_of(who: Claims<'_>, session: &str, candidate_route: bool) -> CheckRequest {
    let q = if candidate_route {
        on_candidate("_tenir/suspend", who, session)
    } else {
        question(
            "growth/notes",
            "/growth/notes/_tenir/suspend",
            who,
            &[(SESSION_HEADER, session)],
        )
    };
    with_method(q, "POST")
}

/// The scenario account's candidate session `session` of `notes`, opened
/// by one request and resumed by the stand-in router as the real one does:
/// its actor.
async fn candidate_running(r: &Rig, session: &str) -> String {
    let answer = r
        .ask(on_candidate("whoami", Claims::Pod(SCENARIO), session))
        .await;
    let actor = target(&answer)
        .unwrap_or_else(|| panic!("{session}: {answer:?}"))
        .strip_prefix("growth/")
        .unwrap()
        .to_owned();
    assert!(actor.starts_with("notes--p"), "{actor}");
    assert_eq!(r.fake.request("growth", &actor).status, 200, "{session}");
    assert_eq!(state(r, &actor), ActorState::Running);
    actor
}

/// A scenario's suspend of its candidate session: synchronous, through the
/// act an idle suspend is, and answered 204 only once Agent Substrate has
/// answered the suspend, the save in storage; the next request resumes the
/// session through the router, as any request does.
#[tokio::test]
async fn a_scenario_s_suspend_answers_204_once_its_candidate_session_is_saved() {
    let r = rig_with(notes()).await;
    let actor = candidate_running(&r, "p").await;
    r.fake.write_file("growth", &actor, "/data/note", b"kept");
    r.fake.delay("SuspendActor", Duration::from_millis(800));
    let asked = std::time::Instant::now();
    let answer = r.ask(suspend_of(Claims::Pod(SCENARIO), "p", true)).await;
    let took = asked.elapsed();
    assert_eq!(refusal(&answer), (204, String::new(), None));
    assert!(target(&answer).is_none());
    assert!(
        took >= Duration::from_millis(800),
        "answered after {took:?}"
    );
    // At the answer: suspended, synchronously, the save made.
    assert_eq!(state(&r, &actor), ActorState::Suspended);
    assert_eq!(r.fake.suspend_modes(), [DurabilityMode::Synchronous]);
    assert!(r.fake.last_save("growth", &actor).is_some());
    assert!(!r.fake.upload_pending("growth", &actor));
    // The next request resumes it, with what it kept.
    let again = r
        .ask(on_candidate("whoami", Claims::Pod(SCENARIO), "p"))
        .await;
    assert_eq!(target(&again), Some(format!("growth/{actor}")));
    assert_eq!(r.fake.request("growth", &actor).status, 200);
    assert_eq!(state(&r, &actor), ActorState::Running);
    assert!(
        r.fake
            .files("growth", &actor)
            .get("/data/note")
            .is_some_and(|kept| kept.as_slice() == b"kept"),
        "the note did not survive the suspend"
    );
    assert_eq!(r.fake.count("CreateActor"), 1);
    assert_eq!(r.fake.count("SuspendActor"), 1);
}

/// No caller but the team's scenario account, and no route but the
/// candidate one, has a call that suspends a session: each gets the
/// driver's 501 for a call it does not offer, in words that say who may
/// send it, and nothing is suspended.
#[tokio::test]
async fn only_the_scenario_account_on_the_candidate_route_may_suspend_a_session() {
    let r = rig_with(notes()).await;
    let (serving_actor, _) = let_in(&r, Claims::Pod(LISTED_POD), "p").await;
    let candidate_actor = candidate_running(&r, "p").await;
    let trial = "system:serviceaccount:tenir-runs-growth:tenir-trial";
    for (q, what) in [
        (
            suspend_of(Claims::Pod(LISTED_POD), "p", false),
            "a listed caller, serving",
        ),
        (
            suspend_of(Claims::Actor(LISTED_ACTOR), "p", false),
            "a listed actor, serving",
        ),
        (
            suspend_of(Claims::Pod(SCENARIO), "p", false),
            "the scenario account, serving",
        ),
        (
            suspend_of(Claims::Pod(LISTED_POD), "p", true),
            "a listed caller, candidate",
        ),
        (
            suspend_of(Claims::Pod(UNLISTED_POD), "p", true),
            "an unlisted caller, candidate",
        ),
        (
            suspend_of(Claims::Pod(trial), "p", true),
            "the trial account, candidate",
        ),
        (
            with_method(
                question(
                    "growth/notes",
                    "/growth/notes/%5FTenir/Suspend/",
                    Claims::Pod(LISTED_POD),
                    &[(SESSION_HEADER, "p")],
                ),
                "POST",
            ),
            "a listed caller, serving, another spelling",
        ),
    ] {
        let answer = r.ask(q).await;
        let (status, body, retry) = refusal(&answer);
        assert_eq!((status, retry), (501, None), "{what}: {body}");
        assert!(target(&answer).is_none(), "{what}");
        assert!(
            body.contains("_tenir/suspend")
                && body.contains("pod:tenir-runs-growth/tenir-scenario")
                && body.contains("_candidate/<version>/"),
            "{what}: {body}"
        );
    }
    assert_eq!(r.fake.count("SuspendActor"), 0);
    assert_eq!(state(&r, &serving_actor), ActorState::Running);
    assert_eq!(state(&r, &candidate_actor), ActorState::Running);
}

/// A scenario's suspend of a session that is not running says so, with a
/// status the Job tells from a failure: 404 for no such session, 409 for
/// one suspended already or being ended; a crashed one is a failure, 503
/// with no `Retry-After`; another method than `POST`, 405.
#[tokio::test]
async fn a_scenario_s_suspend_of_a_session_that_does_not_run_says_why() {
    let r = rig_with(notes()).await;
    // None under this name.
    let (status, body, retry) =
        refusal(&r.ask(suspend_of(Claims::Pod(SCENARIO), "none", true)).await);
    assert_eq!((status, retry), (404, None), "{body}");
    assert!(body.contains("no session"), "{body}");
    // Suspended already, after its own suspend.
    let actor = candidate_running(&r, "p").await;
    let q = suspend_of(Claims::Pod(SCENARIO), "p", true);
    assert_eq!(refusal(&r.ask(q.clone()).await).0, 204);
    let (status, body, retry) = refusal(&r.ask(q).await);
    assert_eq!((status, retry), (409, None), "{body}");
    assert!(body.contains("suspended already"), "{body}");
    assert_eq!(r.fake.count("SuspendActor"), 1, "nothing asked again");
    // Being ended: its end waits on a slow delete.
    let ending = candidate_running(&r, "end").await;
    r.fake.delay("DeleteActor", Duration::from_millis(800));
    let end = tokio::spawn({
        let mut client = AuthorizationClient::new(r.channel().await);
        let q = with_method(
            on_candidate("_tenir/session", Claims::Pod(SCENARIO), "end"),
            "DELETE",
        );
        async move { client.check(q).await.unwrap().into_inner() }
    });
    under_way(&r, "DeleteActor").await;
    let (status, body, retry) =
        refusal(&r.ask(suspend_of(Claims::Pod(SCENARIO), "end", true)).await);
    assert_eq!((status, retry), (409, None), "{body}");
    assert!(body.contains("end is under way"), "{body}");
    assert_eq!(refusal(&end.await.unwrap()).0, 204);
    assert!(r.fake.actor("growth", &ending).is_none());
    // Crashed: a failure of the agent's session.
    let crashing = candidate_running(&r, "crash").await;
    r.fake.kill_sandbox("growth", &crashing);
    let (status, body, retry) = refusal(
        &r.ask(suspend_of(Claims::Pod(SCENARIO), "crash", true))
            .await,
    );
    assert_eq!((status, retry), (503, None), "{body}");
    assert!(body.contains("crashed"), "{body}");
    // Another method.
    let q = with_method(
        on_candidate("_tenir/suspend", Claims::Pod(SCENARIO), "p"),
        "GET",
    );
    let id = request_id(&q);
    assert_eq!(
        refusal(&r.ask(q).await),
        (
            405,
            format!("{}\n", Sentence::OnlyPost.sentence("growth", &id)),
            None
        )
    );
    assert_eq!(state(&r, &actor), ActorState::Suspended);
    assert_eq!(r.fake.count("SuspendActor"), 1);
}

/// A scenario's suspend whose save outlasts the driver's wait is answered
/// 503 with `Retry-After`, never 204 before the save; the suspend goes on,
/// and the retry reads 409, suspended already.
#[tokio::test]
async fn a_scenario_s_suspend_that_outlasts_its_wait_is_503_and_the_save_goes_on() {
    let r = rig_with(notes()).await;
    r.door.set_suspend_call_wait(Duration::from_millis(400));
    let actor = candidate_running(&r, "p").await;
    r.fake.delay("SuspendActor", Duration::from_millis(1200));
    let q = suspend_of(Claims::Pod(SCENARIO), "p", true);
    let id = request_id(&q);
    let (status, body, retry) = refusal(&r.ask(q.clone()).await);
    assert_eq!((status, retry.as_deref()), (503, Some("2")), "{body}");
    assert_eq!(
        body,
        format!("{}\n", Sentence::Later.sentence("growth", &id))
    );
    assert_ne!(state(&r, &actor), ActorState::Suspended);
    // A second suspend while the first runs: try later, and none more.
    let (status, _, retry) = refusal(&r.ask(q.clone()).await);
    assert_eq!((status, retry.as_deref()), (503, Some("2")));
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(state(&r, &actor), ActorState::Suspended);
    let (status, body, _) = refusal(&r.ask(q).await);
    assert_eq!(status, 409, "{body}");
    assert_eq!(r.fake.count("SuspendActor"), 1);
}

/// The driver gives up its wait for a scenario's suspend three seconds
/// before the door gives up its question, on that route alone: one number
/// in two crates.
#[test]
fn the_driver_waits_for_a_scenario_s_suspend_less_than_the_door_does() {
    use tenir_packs::render::door as render;
    let door: u64 = render::SUSPEND_ANSWER_TIMEOUT
        .strip_suffix('s')
        .and_then(|s| s.parse().ok())
        .unwrap();
    assert_eq!(SUSPEND_CALL_WAIT.as_secs() + 3, door);
    assert_eq!(render::SUSPEND_CALL, SUSPEND_CALL);
    assert_eq!(render::RESERVED, RESERVED);
}

/// Another team's scenario account is no caller of this team's candidate
/// route: its suspend call gets the 501 of a call not offered, and its
/// request on the route the refusal of the candidate route; nothing is
/// opened or suspended.
#[tokio::test]
async fn another_team_s_scenario_account_is_refused_on_this_team_s_candidate_route() {
    let r = rig_with(notes()).await;
    let actor = candidate_running(&r, "p").await;
    let theirs = "system:serviceaccount:tenir-runs-claims:tenir-scenario";
    let (status, body, _) = refusal(&r.ask(suspend_of(Claims::Pod(theirs), "p", true)).await);
    assert_eq!(status, 501, "{body}");
    assert!(
        body.contains("pod:tenir-runs-growth/tenir-scenario alone"),
        "{body}"
    );
    let (status, body, _) = refusal(
        &r.ask(on_candidate("whoami", Claims::Pod(theirs), "p"))
            .await,
    );
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("the candidate route of notes"), "{body}");
    assert_eq!(r.fake.count("SuspendActor"), 0);
    assert_eq!(r.fake.count("CreateActor"), 1);
    assert_eq!(state(&r, &actor), ActorState::Running);
}

/// `notes`, serving per tenant, with tenants named by its listed callers.
fn notes_per_tenant() -> DriverFile {
    let mut f = crate::driver::tests::notes_file();
    f.settings.per = tenir_record::agent::Per::Tenant;
    f.settings.tenants_from = f.settings.callers.clone();
    read(&f)
}

/// A question of `who` on `notes`' candidate route for `v2`, at `rest`,
/// naming `tenant` in `Tenir-Tenant`.
fn on_candidate_as(rest: &str, who: Claims<'_>, tenant: &str) -> CheckRequest {
    question(
        "growth/notes/_candidate",
        &format!("/growth/notes/_candidate/v2/{rest}"),
        who,
        &[(TENANT_HEADER, tenant)],
    )
}

/// A proof of an agent that serves per tenant runs as a tenant of its own
/// on the candidate route and ends it with `DELETE …/_tenir/session` and
/// `Tenir-Tenant`: the scenario account's own candidate actor goes, and the
/// serving tenant of the same name, which a listed caller reaches, stays.
#[tokio::test]
async fn the_scenario_account_ends_its_candidate_tenant_and_nothing_else() {
    let r = rig_with(notes_per_tenant()).await;
    // A serving tenant "t1", named by a caller trusted to name it.
    let serving = r
        .ask(question(
            "growth/notes",
            "/growth/notes/x",
            Claims::Pod(LISTED_POD),
            &[(TENANT_HEADER, "t1")],
        ))
        .await;
    let serving = target(&serving)
        .unwrap()
        .strip_prefix("growth/")
        .unwrap()
        .to_owned();
    // The scenario account's candidate tenant "t1".
    let answer = r
        .ask(on_candidate_as("whoami", Claims::Pod(SCENARIO), "t1"))
        .await;
    let candidate = target(&answer)
        .unwrap_or_else(|| panic!("{answer:?}"))
        .strip_prefix("growth/")
        .unwrap()
        .to_owned();
    assert!(candidate.starts_with("notes--p"), "{candidate}");
    assert_ne!(candidate, serving);
    // The end.
    let end = with_method(
        on_candidate_as("_tenir/session", Claims::Pod(SCENARIO), "t1"),
        "DELETE",
    );
    let (status, body, _) = refusal(&r.ask(end.clone()).await);
    assert_eq!(status, 204, "{body}");
    assert!(
        r.fake.actor("growth", &candidate).is_none(),
        "its own candidate actor goes"
    );
    assert!(
        r.fake.actor("growth", &serving).is_some(),
        "the serving tenant stays"
    );
    // Again: nothing of its own is left to end.
    assert_eq!(refusal(&r.ask(end).await).0, 404);
    // A listed caller cannot end the candidate tenant: the candidate route is
    // not its own; nor the serving tenant, which is shared.
    let (status, _, _) = refusal(
        &r.ask(with_method(
            on_candidate_as("_tenir/session", Claims::Pod(LISTED_POD), "t1"),
            "DELETE",
        ))
        .await,
    );
    assert_eq!(status, 403);
    let (status, _, _) = refusal(
        &r.ask(with_method(
            question(
                "growth/notes",
                "/growth/notes/_tenir/session",
                Claims::Pod(LISTED_POD),
                &[(TENANT_HEADER, "t1")],
            ),
            "DELETE",
        ))
        .await,
    );
    assert_eq!(status, 403);
    assert!(r.fake.actor("growth", &serving).is_some());
}

/// A candidate session of an agent that keeps no files, suspended
/// asynchronously to make room for a serving caller's session: the
/// scenario's suspend call then reads 409, which says nothing of storage,
/// and never 204, which only its own synchronous suspend gives.
#[tokio::test]
async fn a_candidate_suspended_asynchronously_for_room_reads_409_and_never_204() {
    let mut f = crate::testing::agent_file("notes", &[("v1", &[]), ("v2", &[])], "v1", 200);
    f.settings.at_once = 1;
    f.settings.answer_within = every("1s");
    let r = settled_rig(read(&f)).await;
    let q = on_candidate("whoami", Claims::Pod(SCENARIO), "p");
    let id = request_id(&q);
    let actor = target(&r.ask(q).await)
        .unwrap()
        .strip_prefix("growth/")
        .unwrap()
        .to_owned();
    assert_eq!(r.fake.request("growth", &actor).status, 200);
    r.door.logged(&line(&id, 200));
    // A serving caller's new session makes room: the candidate is suspended
    // as a serving session of this agent would be, asynchronously.
    let (serving, _) = let_in(&r, Claims::Pod(LISTED_POD), "s1").await;
    assert_ne!(serving, actor);
    assert_eq!(state(&r, &actor), ActorState::Suspended);
    assert_eq!(r.fake.suspend_modes(), [DurabilityMode::Asynchronous]);
    let (status, body, _) = refusal(&r.ask(suspend_of(Claims::Pod(SCENARIO), "p", true)).await);
    assert_eq!(status, 409, "{body}");
    assert!(
        body.contains("suspended already") && !body.contains("storage"),
        "{body}"
    );
    assert_eq!(r.fake.count("SuspendActor"), 1, "no suspend asked again");
}

/// A session that reads running at the call's first read and suspended at
/// the suspend's own read, so that no `SuspendActor` is asked: 409, never
/// 204, since a 204 comes only from a synchronous suspend this call made.
#[tokio::test]
async fn a_scenario_s_suspend_that_made_no_call_reads_409() {
    let r = rig_with(notes()).await;
    let actor = candidate_running(&r, "p").await;
    // Each read answers what it read 400 ms before.
    r.fake.delay_answer("GetActor", Duration::from_millis(400));
    let asking = tokio::spawn({
        let mut client = AuthorizationClient::new(r.channel().await);
        let q = suspend_of(Claims::Pod(SCENARIO), "p", true);
        async move { client.check(q).await.unwrap().into_inner() }
    });
    // Inside the call's own read, which has read RUNNING and answers it
    // 400 ms later; the session is suspended now.
    tokio::time::sleep(Duration::from_millis(150)).await;
    r.fake.set_state("growth", &actor, ActorState::Suspended);
    let (status, body, _) = refusal(&asking.await.unwrap());
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("suspended already"), "{body}");
    assert_eq!(r.fake.count("SuspendActor"), 0);
}
