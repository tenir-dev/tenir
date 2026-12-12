// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The relay's contract, line by line, against a local HTTPS stand-in for
//! the API server with a CA made here: no network, no cluster. The moments
//! the relay judges by are given, so a test moves its clock instead of
//! sleeping.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::Parser;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;

const ISSUER: &str = "https://kubernetes.default.svc.cluster.local";
const JWKS_PATH: &str = "/openid/v1/jwks";
const DISCOVERY_PATH: &str = "/.well-known/openid-configuration";
/// A key set as the API server might format it: the relay serves these very
/// bytes, spaces and all.
const KEYS: &str = "{ \"keys\": [ {\"use\":\"sig\", \"kty\":\"RSA\", \"kid\":\"one\", \"alg\":\"RS256\", \"n\":\"sXch\", \"e\":\"AQAB\"} ] }\n";
const ROTATED: &str = "{\"keys\":[{\"use\":\"sig\",\"kty\":\"RSA\",\"kid\":\"two\",\"alg\":\"RS256\",\"n\":\"tYdi\",\"e\":\"AQAB\"}]}";
const TOKEN: &str = "projected-token-one";
const KEEP: Duration = Duration::from_secs(600);

/// A CA made here, and a serving certificate it signed for 127.0.0.1.
struct Pki {
    ca: String,
    chain: Vec<CertificateDer<'static>>,
    key: Vec<u8>,
}

fn pki() -> Pki {
    let mut authority = CertificateParams::new(Vec::<String>::new()).unwrap();
    authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let authority = CertifiedIssuer::self_signed(authority, KeyPair::generate().unwrap()).unwrap();
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["127.0.0.1".to_owned()])
        .unwrap()
        .signed_by(&key, &authority)
        .unwrap();
    Pki {
        ca: authority.as_ref().pem(),
        chain: vec![leaf.der().clone()],
        key: key.serialize_der(),
    }
}

fn server_config(pki: &Pki) -> Arc<rustls::ServerConfig> {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Arc::new(
        rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                pki.chain.clone(),
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pki.key.clone())),
            )
            .unwrap(),
    )
}

/// What the stand-in answers on a path.
#[derive(Clone)]
struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
    /// Whether the answer says its length; without it, the body ends when
    /// the connection does.
    length: bool,
}

impl Reply {
    fn json(body: &str) -> Reply {
        Reply {
            status: 200,
            headers: vec![("content-type", "application/json".to_owned())],
            body: body.as_bytes().to_vec(),
            length: true,
        }
    }

    fn status(status: u16, body: &str) -> Reply {
        Reply {
            status,
            ..Reply::json(body)
        }
    }
}

/// A request the stand-in got: its path and its `Authorization`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    path: String,
    authorization: Option<String>,
}

struct Inner {
    tls: Arc<rustls::ServerConfig>,
    replies: BTreeMap<String, Reply>,
    seen: Vec<Seen>,
    /// Drops every connection before TLS: the API server cannot be reached.
    down: bool,
    /// Answers the stand-in could not write whole, because its client
    /// stopped reading.
    unfinished: usize,
}

/// A stand-in for the API server's two URLs, over HTTPS on 127.0.0.1.
struct Api {
    address: SocketAddr,
    inner: Arc<Mutex<Inner>>,
}

impl Api {
    async fn start(pki: &Pki) -> Api {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let inner = Arc::new(Mutex::new(Inner {
            tls: server_config(pki),
            replies: BTreeMap::new(),
            seen: Vec::new(),
            down: false,
            unfinished: 0,
        }));
        let api = Api { address, inner };
        api.issuer(ISSUER);
        api.reply(JWKS_PATH, Reply::json(KEYS));
        let inner = api.inner.clone();
        tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(connection(tcp, inner.clone()));
            }
        });
        api
    }

    fn url(&self, path: &str) -> Url {
        Url::parse(&format!("https://{}{path}", self.address)).unwrap()
    }

    fn reply(&self, path: &str, reply: Reply) {
        self.inner
            .lock()
            .unwrap()
            .replies
            .insert(path.to_owned(), reply);
    }

    fn issuer(&self, issuer: &str) {
        self.reply(
            DISCOVERY_PATH,
            Reply::json(&serde_json::json!({ "issuer": issuer, "jwks_uri": format!("{issuer}{JWKS_PATH}") }).to_string()),
        );
    }

    fn down(&self, down: bool) {
        self.inner.lock().unwrap().down = down;
    }

    /// Serves a certificate of another CA from now on.
    fn serve_with(&self, pki: &Pki) {
        self.inner.lock().unwrap().tls = server_config(pki);
    }

    fn seen(&self) -> Vec<Seen> {
        self.inner.lock().unwrap().seen.clone()
    }

    fn unfinished(&self) -> usize {
        self.inner.lock().unwrap().unfinished
    }
}

async fn connection(tcp: TcpStream, inner: Arc<Mutex<Inner>>) {
    let (tls, down) = {
        let inner = inner.lock().unwrap();
        (inner.tls.clone(), inner.down)
    };
    if down {
        return;
    }
    let Ok(mut stream) = tokio_rustls::TlsAcceptor::from(tls).accept(tcp).await else {
        return;
    };
    let mut head = Vec::new();
    let mut buffer = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(read) => head.extend_from_slice(&buffer[..read]),
        }
    }
    let text = String::from_utf8_lossy(&head).into_owned();
    let path = text.split(' ').nth(1).unwrap_or_default().to_owned();
    let authorization = text.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("authorization")
            .then(|| value.trim().to_owned())
    });
    let accept = text
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("accept")
                .then(|| value.trim().to_owned())
        })
        .unwrap_or_default();
    let reply = {
        let mut inner = inner.lock().unwrap();
        inner.seen.push(Seen {
            path: path.clone(),
            authorization,
        });
        inner.replies.get(&path).cloned()
    }
    .unwrap_or_else(|| Reply::status(404, "{}"));
    // As the API server's routes do: each produces one type, and a request
    // whose Accept admits neither it nor everything is answered 406. Suite
    // run 48732380241: the real API server answered every door pod's relay
    // 406 for the key set, which it asked for as `application/json`.
    let produces = if path == JWKS_PATH {
        Some("application/jwk-set+json")
    } else if path == DISCOVERY_PATH {
        Some("application/json")
    } else {
        None
    };
    let reply = match produces {
        Some(kind)
            if !accept.is_empty()
                && !accept
                    .split(',')
                    .map(|a| a.split(';').next().unwrap_or_default().trim())
                    .any(|a| a == kind || a == "*/*") =>
        {
            Reply::status(406, "{}")
        }
        _ => reply,
    };
    let mut out = format!(
        "HTTP/1.1 {} Stand-in\r\nconnection: close\r\n",
        reply.status
    );
    for (name, value) in &reply.headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    if reply.length {
        out.push_str(&format!("content-length: {}\r\n", reply.body.len()));
    }
    out.push_str("\r\n");
    let mut written = stream.write_all(out.as_bytes()).await.is_ok();
    for piece in reply.body.chunks(16 * 1024) {
        if !written {
            break;
        }
        written = stream.write_all(piece).await.is_ok();
    }
    if !written {
        inner.lock().unwrap().unfinished += 1;
        return;
    }
    let _ = stream.shutdown().await;
}

/// A stand-in API server, the token and CA files of a pod, and the relay's
/// source of keys pointed at them.
struct Fixture {
    pki: Pki,
    api: Api,
    dir: tempfile::TempDir,
    source: Source,
}

impl Fixture {
    async fn new() -> Fixture {
        let pki = pki();
        let api = Api::start(&pki).await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("token"), format!("{TOKEN}\n")).unwrap();
        std::fs::write(dir.path().join("ca.crt"), &pki.ca).unwrap();
        let source = Source {
            jwks: api.url(JWKS_PATH),
            discovery: api.url(DISCOVERY_PATH),
            issuer: ISSUER.to_owned(),
            token_file: dir.path().join("token"),
            ca_file: dir.path().join("ca.crt"),
            max_bytes: 65536,
            timeout: Duration::from_secs(5),
        };
        Fixture {
            pki,
            api,
            dir,
            source,
        }
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.dir.path().join(name), text).unwrap();
    }
}

fn failed(fetched: &Fetched) -> &str {
    match fetched {
        Fetched::Failed(why) => why,
        other => panic!("not a failed fetch: {other:?}"),
    }
}

fn keys(body: &str) -> Answer {
    Answer::Keys(body.as_bytes().into())
}

fn bearer(token: &str) -> Option<String> {
    Some(format!("Bearer {token}"))
}

/// Serves `relay` on a loopback port, as the relay does, with `limits`.
async fn serving(relay: Arc<Mutex<Relay>>, limits: Limits) -> SocketAddr {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(serve(listener, "/k8s/jwks".into(), relay, limits));
    address
}

fn get(target: &str) -> Vec<u8> {
    format!("GET {target} HTTP/1.1\r\nhost: 127.0.0.1:9002\r\n\r\n").into_bytes()
}

/// Sends `raw` and reads the answer to its end: the status, the head, the
/// body.
async fn request(address: SocketAddr, raw: &[u8]) -> (u16, String, Vec<u8>) {
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(raw).await.unwrap();
    let mut out = Vec::new();
    stream.read_to_end(&mut out).await.unwrap();
    let end = out
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or_else(|| panic!("no head in {:?}", String::from_utf8_lossy(&out)));
    let head = String::from_utf8_lossy(&out[..end]).into_owned();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, head, out[end + 4..].to_vec())
}

/// The command line as `tenir` parses it.
fn parse<S: Into<String>>(args: impl IntoIterator<Item = S>) -> Result<KeyRelay, clap::Error> {
    let cli = crate::Cli::try_parse_from(
        std::iter::once("tenir".to_owned()).chain(args.into_iter().map(Into::into)),
    )?;
    match cli.command {
        Some(crate::Command::KeyRelay(relay)) => Ok(relay),
        other => panic!("not the key relay: {other:?}"),
    }
}

/// The door's Deployment runs exactly what the renderer writes, and `tenir`
/// parses all of it: the renderer and the command cannot drift apart. The
/// defaults are the door's own values, and the token and CA are where the
/// door's pod mounts them.
#[test]
fn the_door_s_arguments_parse_whole_with_the_command_s_own_parser() {
    use tenir_packs::render::door::{self, key_relay_args};

    let parsed = parse(key_relay_args(ISSUER)).unwrap();
    assert_eq!(
        parsed.listen,
        SocketAddr::from(([127, 0, 0, 1], door::KEY_RELAY_PORT))
    );
    assert_eq!(parsed.path, door::KEY_RELAY_PATH);
    assert_eq!(
        parsed.jwks_url,
        "https://kubernetes.default.svc/openid/v1/jwks"
    );
    assert_eq!(
        parsed.discovery_url,
        "https://kubernetes.default.svc/.well-known/openid-configuration"
    );
    assert_eq!(
        parsed.every,
        Duration::from_secs(door::KEY_RELAY_EVERY_SECONDS.into())
    );
    assert_eq!(
        parsed.keep,
        Duration::from_secs(door::KEY_RELAY_KEEP_SECONDS.into())
    );
    assert_eq!(parsed.max_bytes, u64::from(door::KEY_RELAY_MAX_BYTES));
    assert_eq!(parsed.issuer, ISSUER);
    let settings = parsed.settings().unwrap();
    assert_eq!(settings.source.max_bytes, 64 * 1024);
    assert_eq!(settings.source.timeout, FETCH_TIMEOUT);

    // Where the door's pod mounts its projected token and the cluster's CA.
    let template = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packs/door/templates/door.yaml"
    ))
    .unwrap();
    let mount = "/var/run/secrets/kubernetes.io/serviceaccount";
    assert!(template.contains(&format!("mountPath: {mount}")));
    assert!(template.contains("path: token") && template.contains("path: ca.crt"));
    assert_eq!(parsed.token_file, PathBuf::from(format!("{mount}/token")));
    assert_eq!(parsed.ca_file, PathBuf::from(format!("{mount}/ca.crt")));

    // The defaults are what the door writes.
    assert_eq!(parse(["key-relay", "--issuer", ISSUER]).unwrap(), parsed);
    assert!(
        parse(["key-relay"]).is_err(),
        "the issuer has no default: it is the one the door was rendered for"
    );
}

/// What one released command line must parse to.
struct Released {
    args: &'static [&'static str],
    listen: SocketAddr,
    path: &'static str,
    every: Duration,
    keep: Duration,
    max_bytes: usize,
    issuer: &'static str,
}

/// During a Tenir self-update the relay's container gets the new image with
/// the arguments the previous release rendered. Each command line a release
/// wrote is kept here with the settings it parses to: add a line, with its
/// own settings, for a release that writes a new one, and never change or
/// remove one. The renderer's own arguments must be one of them, so a change
/// of `KEY_RELAY` that adds no line here fails this test.
#[test]
fn every_released_command_line_still_parses() {
    let released = [
        // The first, rendered by the door that introduced the relay.
        Released {
            args: &[
                "key-relay",
                "--listen",
                "127.0.0.1:9002",
                "--path",
                "/k8s/jwks",
                "--jwks-url",
                "https://kubernetes.default.svc/openid/v1/jwks",
                "--discovery-url",
                "https://kubernetes.default.svc/.well-known/openid-configuration",
                "--every",
                "60s",
                "--keep",
                "600s",
                "--max-bytes",
                "65536",
                "--issuer",
                "https://kubernetes.default.svc.cluster.local",
            ],
            listen: SocketAddr::from(([127, 0, 0, 1], 9002)),
            path: "/k8s/jwks",
            every: Duration::from_secs(60),
            keep: Duration::from_secs(600),
            max_bytes: 65536,
            issuer: "https://kubernetes.default.svc.cluster.local",
        },
    ];
    let rendered = tenir_packs::render::door::key_relay_args(ISSUER);
    assert!(
        released.iter().any(|line| line.args == rendered.as_slice()),
        "the renderer writes {rendered:?}, which is no released command line here: add it, and keep the others"
    );
    for line in &released {
        let args = line.args;
        let parsed = parse(args.iter().copied()).unwrap_or_else(|e| panic!("{args:?}: {e}"));
        let settings = parsed
            .settings()
            .unwrap_or_else(|e| panic!("{args:?}: {e}"));
        assert_eq!(settings.listen, line.listen, "{args:?}");
        assert_eq!(settings.path, line.path, "{args:?}");
        assert_eq!(settings.every, line.every, "{args:?}");
        assert_eq!(settings.keep, line.keep, "{args:?}");
        assert_eq!(settings.source.max_bytes, line.max_bytes, "{args:?}");
        assert_eq!(settings.source.issuer, line.issuer, "{args:?}");
    }
}

fn starting(extra: &[&str]) -> anyhow::Result<Settings> {
    let mut args = vec!["key-relay", "--issuer", ISSUER];
    args.extend_from_slice(extra);
    parse(args)?.settings()
}

/// A `--listen` that is not loopback, a URL that is not https, and a path
/// with a query are refused at start, each with its reason.
#[test]
fn what_would_leave_the_pod_or_go_without_tls_is_refused_at_start() {
    for listen in [
        "0.0.0.0:9002",
        "10.0.0.7:9002",
        "[::]:9002",
        "[fd00::1]:9002",
    ] {
        let error = starting(&["--listen", listen]).unwrap_err().to_string();
        assert!(
            error.contains("not a loopback address"),
            "{listen}: {error}"
        );
    }
    for listen in ["127.0.0.1:9002", "127.0.0.2:9002", "[::1]:9002"] {
        starting(&["--listen", listen]).unwrap();
    }
    for flag in ["--jwks-url", "--discovery-url"] {
        for url in [
            "http://kubernetes.default.svc/openid/v1/jwks",
            "file:///var/run/secrets/kubernetes.io/serviceaccount/token",
            "ws://kubernetes.default.svc/",
        ] {
            let error = starting(&[flag, url]).unwrap_err().to_string();
            assert!(error.contains("not https"), "{flag} {url}: {error}");
        }
        let error = starting(&[flag, "https://someone:secret@kubernetes.default.svc/"])
            .unwrap_err()
            .to_string();
        assert!(error.contains("credentials"), "{error}");
        assert!(!error.contains("secret"), "{error}");
        assert!(starting(&[flag, "not a url"]).is_err());
    }
    for path in ["/k8s/jwks?x=1", "k8s/jwks", "/k8s/jwks#keys"] {
        assert!(starting(&["--path", path]).is_err(), "{path}");
    }
    assert!(starting(&["--every", "0s"]).is_err());
    assert!(starting(&["--max-bytes", "0"]).is_err());
    assert!(parse(["key-relay", "--issuer", ISSUER, "--every", "60"]).is_err());
    assert_eq!(
        starting(&["--every", "1m", "--keep", "1h"]).unwrap().keep,
        Duration::from_secs(3600)
    );
}

/// What would serve nothing, serve for part of each fetch's span, ride out
/// no failed fetch, panic on the clock, read more than the keeper would
/// take, or send the pod's token to two servers is refused at start, each
/// with its reason. The renderer's own arguments still parse whole.
#[test]
fn keep_every_and_the_two_urls_are_held_at_start() {
    let refused = |extra: &[&str], want: &str| {
        let error = starting(extra).unwrap_err().to_string();
        assert!(error.contains(want), "{extra:?}: {error}");
    };
    // --keep of zero: nothing would ever be served.
    refused(&["--keep", "0s"], "--keep: more than nothing");
    // --keep shorter than twice --every: served for 10 minutes of each
    // hour, and, at --keep equal to --every, a 503 after any fetch slower
    // than the one before, and at once after one that failed.
    refused(
        &["--every", "1h", "--keep", "600s"],
        "--keep 600s is shorter than twice --every 3600s",
    );
    for keep in ["59s", "60s", "119s"] {
        refused(
            &["--keep", keep],
            &format!("--keep {keep} is shorter than twice --every 60s: one failed fetch"),
        );
    }
    starting(&["--keep", "120s"]).unwrap();
    // CI's job `door` runs the relay with --every 2s and the rendered --keep.
    starting(&["--every", "2s", "--keep", "600s"]).unwrap();
    // So large that the clock's arithmetic would overflow, and past the
    // bounds besides.
    let huge = format!("{}s", u64::MAX);
    refused(
        &["--every", &huge],
        "--every 18446744073709551615s: at most 3600s",
    );
    refused(
        &["--keep", &huge],
        "--keep 18446744073709551615s: at most 86400s",
    );
    refused(&["--every", "61m"], "at most 3600s");
    refused(&["--keep", "25h"], "at most 86400s");
    assert!(
        parse([
            "key-relay",
            "--issuer",
            ISSUER,
            "--every",
            &format!("{}h", u64::MAX)
        ])
        .is_err(),
        "too long to parse"
    );
    // The bounds themselves are taken.
    let longest = starting(&["--every", "1h", "--keep", "24h"]).unwrap();
    assert_eq!((longest.every, longest.keep), (MAX_EVERY, MAX_KEEP));

    // --max-bytes: at most 1 MiB, the keeper's own limit for an issuer's
    // keys; no ceiling can be added once a release took more.
    refused(
        &["--max-bytes", "1048577"],
        "--max-bytes 1048577: at most 1048576 (1 MiB)",
    );
    refused(
        &["--max-bytes", &u64::MAX.to_string()],
        "at most 1048576 (1 MiB)",
    );
    assert_eq!(
        starting(&["--max-bytes", "1048576"])
            .unwrap()
            .source
            .max_bytes,
        1024 * 1024
    );
    assert_eq!(MAX_BYTES, 1024 * 1024);

    // The two URLs: one server, by scheme, host and port.
    let jwks = "https://kubernetes.default.svc/openid/v1/jwks";
    let discovery = "https://kubernetes.default.svc/.well-known/openid-configuration";
    for (jwks, discovery) in [
        ("https://keys.elsewhere.example/openid/v1/jwks", discovery),
        (
            jwks,
            "https://kubernetes.default.svc.cluster.local/.well-known/openid-configuration",
        ),
        (
            "https://kubernetes.default.svc:6443/openid/v1/jwks",
            discovery,
        ),
        (jwks, "https://10.96.0.1/.well-known/openid-configuration"),
    ] {
        refused(
            &["--jwks-url", jwks, "--discovery-url", discovery],
            "name two servers",
        );
    }
    // The default port written out is the same server.
    starting(&[
        "--jwks-url",
        "https://kubernetes.default.svc:443/openid/v1/jwks",
        "--discovery-url",
        discovery,
    ])
    .unwrap();

    // The renderer's arguments pass every check.
    let rendered = parse(tenir_packs::render::door::key_relay_args(ISSUER)).unwrap();
    rendered.settings().unwrap();
}

/// A good fetch: the discovery document's issuer is the door's, the key set
/// passes the checks, and the relay serves the bytes it fetched as
/// `application/json`. The pod's token went to the two URLs, and nowhere
/// else.
#[tokio::test]
async fn a_good_fetch_is_served_as_it_was_fetched() {
    let f = Fixture::new().await;
    let fetched = f.source.fetch().await;
    assert_eq!(fetched, Fetched::Keys(KEYS.as_bytes().to_vec()));
    assert_eq!(
        f.api.seen(),
        [
            Seen {
                path: DISCOVERY_PATH.to_owned(),
                authorization: bearer(TOKEN),
            },
            Seen {
                path: JWKS_PATH.to_owned(),
                authorization: bearer(TOKEN),
            },
        ]
    );
    let relay = Arc::new(Mutex::new(Relay::new(KEEP, ISSUER.to_owned())));
    lock(&relay).record(fetched, Instant::now(), jiff::Timestamp::now());
    let address = serving(relay, LIMITS).await;
    let (status, head, body) = request(address, &get("/k8s/jwks")).await;
    assert_eq!(status, 200, "{head}");
    assert!(head.contains("content-type: application/json"), "{head}");
    assert_eq!(body, KEYS.as_bytes(), "the bytes the API server sent");
}

/// One path, to `GET` alone: any other path, a query on that path, a
/// request for another host, another method gets 404. Nothing a client sends
/// reaches the API server.
#[tokio::test]
async fn only_a_get_of_the_one_path_is_answered_and_nothing_is_proxied() {
    let f = Fixture::new().await;
    let relay = Arc::new(Mutex::new(Relay::new(KEEP, ISSUER.to_owned())));
    let fetched = f.source.fetch().await;
    lock(&relay).record(fetched, Instant::now(), jiff::Timestamp::now());
    let address = serving(relay, LIMITS).await;
    let before = f.api.seen();

    let raw = |text: &str| text.as_bytes().to_vec();
    let cases: Vec<(Vec<u8>, u16)> = vec![
        (get("/k8s/jwks"), 200),
        (
            raw("GET /k8s/jwks HTTP/1.1\r\nauthorization: Bearer from-a-client\r\n\r\n"),
            200,
        ),
        (get("/k8s/jwks?"), 404),
        (get("/k8s/jwks?x=1"), 404),
        (get("/k8s/jwks/"), 404),
        (get("/k8s/jwks#x"), 404),
        (get("//k8s/jwks"), 404),
        (get("/K8S/JWKS"), 404),
        (get("/k8s"), 404),
        (get("/"), 404),
        (get(JWKS_PATH), 404),
        (get(DISCOVERY_PATH), 404),
        (get("https://kubernetes.default.svc/openid/v1/jwks"), 404),
        (
            raw("CONNECT kubernetes.default.svc:443 HTTP/1.1\r\n\r\n"),
            404,
        ),
        (
            raw("POST /k8s/jwks HTTP/1.1\r\ncontent-length: 0\r\n\r\n"),
            404,
        ),
        (raw("HEAD /k8s/jwks HTTP/1.1\r\n\r\n"), 404),
        (raw("PUT /k8s/jwks HTTP/1.1\r\n\r\n"), 404),
        (raw("DELETE /k8s/jwks HTTP/1.1\r\n\r\n"), 404),
        (raw("OPTIONS /k8s/jwks HTTP/1.1\r\n\r\n"), 404),
        (raw("get /k8s/jwks HTTP/1.1\r\n\r\n"), 404),
        (raw("GET /k8s/jwks\r\n\r\n"), 400),
        (raw("GET /k8s/jwks HTTP/2.0\r\n\r\n"), 400),
        (raw("GET  /k8s/jwks HTTP/1.1\r\n\r\n"), 400),
    ];
    for (sent, want) in cases {
        let (status, head, _) = request(address, &sent).await;
        let what = String::from_utf8_lossy(&sent).into_owned();
        assert_eq!(status, want, "{what:?}: {head}");
    }
    assert_eq!(f.api.seen(), before, "no request reached the API server");
}

/// The token and the CA are read again before each fetch: a rotated token
/// is the one sent, and a rotated CA is the one the API server is verified
/// against. Until the pod's CA file holds the new CA, the API server's new
/// certificate is refused, and the token is not sent.
#[tokio::test]
async fn the_token_and_the_ca_are_read_again_before_each_fetch() {
    let f = Fixture::new().await;
    assert!(matches!(f.source.fetch().await, Fetched::Keys(_)));

    f.write("token", "projected-token-two");
    f.api.reply(JWKS_PATH, Reply::json(ROTATED));
    assert_eq!(
        f.source.fetch().await,
        Fetched::Keys(ROTATED.as_bytes().to_vec())
    );
    let seen = f.api.seen();
    assert_eq!(seen.len(), 4);
    assert!(
        seen[2..]
            .iter()
            .all(|s| s.authorization == bearer("projected-token-two")),
        "{seen:?}"
    );

    // The API server's certificate is now from another CA.
    let next = pki();
    f.api.serve_with(&next);
    let fetched = f.source.fetch().await;
    let why = failed(&fetched);
    assert!(
        why.contains("certificate") || why.contains("UnknownIssuer"),
        "{why}"
    );
    assert!(!why.contains("projected-token"), "{why}");
    assert_eq!(
        f.api.seen().len(),
        4,
        "nothing was sent to an unverified server"
    );

    // The pod's CA file is rotated too.
    f.write("ca.crt", &next.ca);
    assert!(matches!(f.source.fetch().await, Fetched::Keys(_)));
    assert_eq!(
        f.api.seen().last().unwrap().authorization,
        bearer("projected-token-two")
    );

    // And a CA that is not the pod's own is not trusted: only the file's.
    f.write("ca.crt", &f.pki.ca);
    assert!(matches!(f.source.fetch().await, Fetched::Failed(_)));
}

/// While the API server cannot be reached, the last good set is served for
/// `--keep` after the last fetch that worked, by the monotonic clock, and
/// 503 after that. Before the first good fetch it is 503 too.
#[tokio::test]
async fn an_outage_serves_the_last_good_set_until_keep_then_503() {
    let f = Fixture::new().await;
    let t0 = Instant::now();
    let wall = jiff::Timestamp::now();
    let mut relay = Relay::new(KEEP, ISSUER.to_owned());
    assert!(matches!(relay.answer(t0), Answer::Unavailable(_)));

    // Before the first good fetch: 503, over HTTP as well.
    let unreachable = Fixture::new().await;
    unreachable.api.down(true);
    let mut first = Relay::new(KEEP, ISSUER.to_owned());
    first.record(unreachable.source.fetch().await, t0, wall);
    let Answer::Unavailable(why) = first.answer(t0) else {
        panic!("served before a good fetch");
    };
    assert!(why.starts_with("no good key set fetched yet"), "{why}");
    let address = serving(Arc::new(Mutex::new(first)), LIMITS).await;
    let (status, _, body) = request(address, &get("/k8s/jwks")).await;
    assert_eq!(status, 503);
    assert!(String::from_utf8_lossy(&body).contains("no good key set fetched yet"));

    relay.record(f.source.fetch().await, t0, wall);
    assert_eq!(relay.state(t0), State::Serving);

    f.api.down(true);
    let fetched = f.source.fetch().await;
    let why = failed(&fetched).to_owned();
    let minute = t0 + Duration::from_secs(60);
    relay.record(fetched, minute, wall);
    assert_eq!(
        relay.state(minute),
        State::ServingLast {
            fetched: wall,
            why: why.clone()
        }
    );
    assert_eq!(relay.answer(minute), keys(KEYS));
    assert_eq!(relay.expires(minute), Some(t0 + KEEP));
    let just_before = t0 + KEEP - Duration::from_millis(1);
    assert_eq!(relay.answer(just_before), keys(KEYS));
    let Answer::Unavailable(why) = relay.answer(t0 + KEEP) else {
        panic!("served the last good set past --keep");
    };
    assert!(why.contains("600s old"), "{why}");
    assert_eq!(relay.expires(t0 + KEEP), None);

    // The API server is back: the new set is served.
    f.api.down(false);
    let back = t0 + KEEP + Duration::from_secs(60);
    relay.record(f.source.fetch().await, back, wall);
    assert_eq!(relay.state(back), State::Serving);
    assert_eq!(relay.answer(back), keys(KEYS));
}

/// An answer the relay will not serve is not served, and the last good set
/// is, while it is young enough: too large, whether its length says so or
/// not (the relay stops reading at the limit), not JSON, with no `keys`
/// array, with no key, a key that is not an object, an error, a discovery
/// document with no issuer.
#[tokio::test]
async fn an_answer_it_will_not_serve_is_not_served() {
    let f = Fixture::new().await;
    let t0 = Instant::now();
    let mut relay = Relay::new(KEEP, ISSUER.to_owned());
    relay.record(f.source.fetch().await, t0, jiff::Timestamp::now());

    let large = format!(
        "{{\"keys\":[{{\"kty\":\"RSA\",\"n\":\"{}\",\"e\":\"AQAB\"}}]}}",
        "A".repeat(70_000)
    );
    let endless = Reply {
        body: vec![b' '; 32 * 1024 * 1024],
        length: false,
        ..Reply::json("")
    };
    let cases = [
        (
            JWKS_PATH,
            Reply::json(&large),
            "more than --max-bytes 65536; the relay read none of it",
        ),
        (JWKS_PATH, endless, "the relay stopped reading there"),
        (JWKS_PATH, Reply::json("<html>keys</html>"), "not JSON"),
        (JWKS_PATH, Reply::json("{\"items\":[]}"), "no `keys` array"),
        (JWKS_PATH, Reply::json("{\"keys\":{}}"), "no `keys` array"),
        (JWKS_PATH, Reply::json("{\"keys\":[]}"), "holds no key"),
        (
            JWKS_PATH,
            Reply::json("{\"keys\":[\"one\"]}"),
            "not a JSON object",
        ),
        (
            JWKS_PATH,
            Reply::json("{\"keys\":[{}]}"),
            "a key with no `kty`",
        ),
        (
            JWKS_PATH,
            Reply::json("{\"keys\":[{\"kty\":\"\"}]}"),
            "a key with no `kty`",
        ),
        (
            JWKS_PATH,
            Reply::json("{\"keys\":[{\"kty\":\"RSA\"},{\"kid\":\"x\"}]}"),
            "a key with no `kty`",
        ),
        (JWKS_PATH, Reply::status(500, KEYS), "answered 500"),
        (JWKS_PATH, Reply::status(401, TOKEN), "answered 401"),
        (DISCOVERY_PATH, Reply::json("{}"), "names no issuer"),
        (DISCOVERY_PATH, Reply::json("issuer"), "not JSON"),
    ];
    let mut at = t0;
    for (path, reply, want) in cases {
        let good = if path == JWKS_PATH {
            Reply::json(KEYS)
        } else {
            Reply::json(&serde_json::json!({ "issuer": ISSUER }).to_string())
        };
        f.api.reply(path, reply);
        let fetched = f.source.fetch().await;
        let why = failed(&fetched).to_owned();
        assert!(why.contains(want), "{want}: {why}");
        assert!(!why.contains(TOKEN), "{why}");
        // Every case within --keep of the good fetch: 14 cases, 560 s.
        at += Duration::from_secs(40);
        relay.record(fetched, at, jiff::Timestamp::now());
        assert!(
            matches!(relay.state(at), State::ServingLast { .. }),
            "{want}"
        );
        assert_eq!(relay.answer(at), keys(KEYS), "{want}: the last good set");
        f.api.reply(path, good);
    }
    assert!(matches!(relay.answer(t0 + KEEP), Answer::Unavailable(_)));

    // The endless answer was not read to its end: the stand-in could not
    // write it all. (The large one, whose length was said, may not have been
    // written whole either, when its client went first.)
    for _ in 0..200 {
        if f.api.unfinished() > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(f.api.unfinished() >= 1, "{}", f.api.unfinished());
}

/// No redirect is followed, from either URL: the token goes to
/// `--discovery-url` and `--jwks-url` and nowhere else.
#[tokio::test]
async fn a_redirect_is_not_followed() {
    let f = Fixture::new().await;
    let elsewhere = Api::start(&f.pki).await;
    let redirect = |status| Reply {
        status,
        headers: vec![("location", elsewhere.url(JWKS_PATH).to_string())],
        body: Vec::new(),
        length: true,
    };
    f.api.reply(JWKS_PATH, redirect(302));
    let fetched = f.source.fetch().await;
    assert!(
        failed(&fetched).contains("a redirect, which the relay does not follow"),
        "{fetched:?}"
    );
    f.api.reply(JWKS_PATH, Reply::json(KEYS));
    f.api.reply(DISCOVERY_PATH, redirect(307));
    let fetched = f.source.fetch().await;
    assert!(
        failed(&fetched).contains("a redirect, which the relay does not follow"),
        "{fetched:?}"
    );
    assert!(
        elsewhere.seen().is_empty(),
        "the redirect's target got nothing"
    );
    assert!(
        f.api
            .seen()
            .iter()
            .all(|s| s.path == JWKS_PATH || s.path == DISCOVERY_PATH)
    );
}

/// While the discovery document names another issuer, nothing is served at
/// once, the last good set included, and the keys are not even fetched.
/// When the issuer is the door's again, a new good fetch is served.
#[tokio::test]
async fn another_issuer_serves_nothing_at_once_until_it_returns() {
    let f = Fixture::new().await;
    let t0 = Instant::now();
    let mut relay = Relay::new(KEEP, ISSUER.to_owned());
    relay.record(f.source.fetch().await, t0, jiff::Timestamp::now());

    f.api.issuer("https://issuer.elsewhere.example");
    let before = f.api.seen().len();
    let fetched = f.source.fetch().await;
    assert_eq!(
        fetched,
        Fetched::OtherIssuer("https://issuer.elsewhere.example".to_owned())
    );
    assert_eq!(
        f.api.seen()[before..]
            .iter()
            .map(|s| s.path.as_str())
            .collect::<Vec<_>>(),
        [DISCOVERY_PATH],
        "the keys of another issuer are not fetched"
    );
    let soon = t0 + Duration::from_secs(1);
    relay.record(fetched, soon, jiff::Timestamp::now());
    let Answer::Unavailable(why) = relay.answer(soon) else {
        panic!("served the keys of another issuer");
    };
    assert!(
        why.contains("names the issuer https://issuer.elsewhere.example"),
        "{why}"
    );
    assert_eq!(relay.expires(soon), None);

    // The issuer returns: served again.
    f.api.issuer(ISSUER);
    let back = t0 + Duration::from_secs(60);
    relay.record(f.source.fetch().await, back, jiff::Timestamp::now());
    assert_eq!(relay.answer(back), keys(KEYS));

    // The last good set went with the other issuer: an outage that follows
    // serves nothing until a new good fetch.
    f.api.issuer("https://issuer.elsewhere.example");
    relay.record(f.source.fetch().await, back, jiff::Timestamp::now());
    f.api.down(true);
    let later = back + Duration::from_secs(60);
    relay.record(f.source.fetch().await, later, jiff::Timestamp::now());
    let Answer::Unavailable(why) = relay.answer(later) else {
        panic!("served a set fetched before another issuer");
    };
    assert!(why.starts_with("no good key set fetched yet"), "{why}");
}

/// What a run of fetches said: why each failed, and the log's lines.
#[derive(Default)]
struct Heard {
    said: Said,
    lines: Vec<String>,
    whys: Vec<String>,
}

impl Heard {
    async fn fetch(&mut self, source: &Source, relay: &mut Relay, at: Instant) {
        let fetched = source.fetch().await;
        if let Fetched::Failed(why) = &fetched {
            self.whys.push(why.clone());
        }
        relay.record(fetched, at, jiff::Timestamp::now());
        self.lines.extend(self.said.change(relay.state(at)));
    }
}

/// The token is in nothing the relay says: not in why a fetch failed, not in
/// a line of its log, not in an answer it serves.
#[tokio::test]
async fn the_token_is_never_in_what_the_relay_says() {
    let f = Fixture::new().await;
    let mut heard = Heard::default();
    let mut relay = Relay::new(KEEP, ISSUER.to_owned());
    let t0 = Instant::now();
    heard.fetch(&f.source, &mut relay, t0).await;
    // An API server that answers with the token it got.
    f.api
        .reply(JWKS_PATH, Reply::status(401, &format!("Bearer {TOKEN}")));
    heard
        .fetch(&f.source, &mut relay, t0 + Duration::from_secs(60))
        .await;
    f.api
        .reply(JWKS_PATH, Reply::json(&format!("{{\"keys\":\"{TOKEN}\"}}")));
    heard
        .fetch(&f.source, &mut relay, t0 + Duration::from_secs(120))
        .await;
    // A token that is not a header's value.
    f.write("token", &format!("{TOKEN}\u{1}"));
    heard
        .fetch(&f.source, &mut relay, t0 + Duration::from_secs(180))
        .await;
    f.api.down(true);
    f.write("token", TOKEN);
    heard
        .fetch(&f.source, &mut relay, t0 + Duration::from_secs(240))
        .await;
    heard
        .fetch(&f.source, &mut relay, t0 + KEEP + Duration::from_secs(1))
        .await;
    let Heard { lines, whys, .. } = heard;

    assert_eq!(whys.len(), 5, "{whys:?}");
    assert!(lines.len() >= 3, "{lines:?}");
    for text in whys.iter().chain(&lines) {
        assert!(!text.contains(TOKEN), "{text}");
    }
    let Answer::Unavailable(why) = relay.answer(t0 + KEEP + Duration::from_secs(1)) else {
        panic!("served past --keep");
    };
    assert!(!why.contains(TOKEN), "{why}");
}

/// One line when what the relay serves changes, not one a fetch.
#[test]
fn a_change_of_what_is_served_is_said_once() {
    let wall = jiff::Timestamp::now();
    let mut said = Said::default();
    let mut say = |state| said.change(state);
    let nothing = State::NotServing("no key set fetched yet".to_owned());
    let last = State::ServingLast {
        fetched: wall,
        why: "the API server cannot be reached".to_owned(),
    };
    assert_eq!(
        say(nothing.clone()).as_deref(),
        Some("serving no key set: no key set fetched yet")
    );
    assert_eq!(say(nothing), None);
    assert_eq!(
        say(State::Serving).as_deref(),
        Some("serving the API server's key set")
    );
    assert_eq!(say(State::Serving), None);
    assert_eq!(say(State::Serving), None);
    let line = say(last.clone()).unwrap();
    assert!(
        line.starts_with("serving the last good key set, fetched at ")
            && line.ends_with(": the API server cannot be reached"),
        "{line}"
    );
    assert_eq!(say(last), None);
    assert!(say(State::NotServing("too old".to_owned())).is_some());
    assert!(say(State::Serving).is_some());
}

/// Clients that connect and send nothing, or send a head without its end,
/// hold every connection the relay allows: the fetches go on, a further
/// client is answered once their time is up, a head that is too large is
/// refused, and the relay stops at once when it is told to, with a client
/// still connected.
#[tokio::test]
async fn a_stuck_client_stalls_nothing_and_the_relay_stops_when_told() {
    let f = Fixture::new().await;
    let limits = Limits {
        connections: 2,
        head_bytes: 1024,
        time: Duration::from_millis(500),
        accept_failing: Duration::from_secs(30),
    };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let settings = Settings {
        listen: address,
        path: "/k8s/jwks".to_owned(),
        source: f.source.clone(),
        every: Duration::from_millis(100),
        keep: KEEP,
        limits,
    };
    let lines = Arc::new(Mutex::new(Vec::new()));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let said = lines.clone();
    let running = tokio::spawn(relay(
        settings,
        listener,
        async {
            let _ = stopped.await;
        },
        move |line| said.lock().unwrap().push(line),
    ));

    let mut stuck = Vec::new();
    for _ in 0..2 {
        stuck.push(TcpStream::connect(address).await.unwrap());
    }
    let mut partial = TcpStream::connect(address).await.unwrap();
    partial
        .write_all(b"GET /k8s/jwks HTTP/1.1\r\n")
        .await
        .unwrap();

    // The fetches go on while every connection is held.
    let fetches = f.api.seen().len();
    tokio::time::timeout(Duration::from_secs(10), async {
        while f.api.seen().len() < fetches + 4 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the fetches went on");

    // A further client is answered.
    let (status, ..) =
        tokio::time::timeout(Duration::from_secs(5), request(address, &get("/k8s/jwks")))
            .await
            .expect("answered once the stuck connections' time was up");
    assert_eq!(status, 200);
    // The relay closed the stuck connections.
    let mut buffer = [0u8; 16];
    for mut stream in stuck {
        let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buffer))
            .await
            .expect("closed by the relay")
            .unwrap_or(0);
        assert_eq!(read, 0);
    }
    // A head of the limit without its end.
    let (status, ..) = request(address, &[b'a'; 1024]).await;
    assert_eq!(status, 431);

    // Many fetches, one line.
    assert_eq!(*lines.lock().unwrap(), ["serving the API server's key set"]);

    let _connected = TcpStream::connect(address).await.unwrap();
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), running)
        .await
        .expect("stopped at once")
        .unwrap()
        .unwrap();
    assert!(
        TcpStream::connect(address).await.is_err(),
        "the port is closed"
    );
}

/// A fetch that is stuck in its file reads holds a thread, and serving goes
/// on beside it: serving is a task of its own. The CA here is a named pipe
/// that nobody writes until the end, so the first fetch waits in its read.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fetch_stuck_reading_its_files_does_not_hold_the_listener() {
    let f = Fixture::new().await;
    let pipe = f.dir.path().join("ca-pipe");
    let made = std::process::Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .unwrap();
    assert!(made.success());
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let settings = Settings {
        listen: address,
        path: "/k8s/jwks".to_owned(),
        source: Source {
            ca_file: pipe.clone(),
            ..f.source.clone()
        },
        every: Duration::from_secs(60),
        keep: KEEP,
        limits: LIMITS,
    };
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn(relay(
        settings,
        listener,
        async {
            let _ = stopped.await;
        },
        |_| {},
    ));
    // The fetch is in its read of the pipe.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (status, _, body) =
        tokio::time::timeout(Duration::from_secs(5), request(address, &get("/k8s/jwks")))
            .await
            .expect("answered while the fetch is stuck in its read");
    assert_eq!(status, 503, "{}", String::from_utf8_lossy(&body));
    assert!(
        String::from_utf8_lossy(&body).contains("no key set fetched yet"),
        "{}",
        String::from_utf8_lossy(&body)
    );
    // Let the read end, then stop.
    let ca = f.pki.ca.clone();
    tokio::task::spawn_blocking(move || std::fs::write(pipe, ca))
        .await
        .unwrap()
        .unwrap();
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .expect("stopped")
        .unwrap()
        .unwrap();
}

/// `accept` failing now and then is said once and waited out; failing for
/// the limit with none accepted between ends the relay with the reason.
#[test]
fn an_accept_that_fails_for_good_ends_the_relay() {
    let limit = Duration::from_secs(30);
    let error = std::io::Error::other("too many open files");
    let t0 = Instant::now();
    let mut failing = Failing::new(limit);
    assert!(failing.failed(&error, t0).unwrap(), "the first is said");
    assert!(!failing.failed(&error, t0 + Duration::from_secs(1)).unwrap());
    assert!(
        !failing
            .failed(&error, t0 + Duration::from_secs(29))
            .unwrap()
    );
    // One accepted: a new run.
    failing.accepted();
    let t1 = t0 + Duration::from_secs(40);
    assert!(failing.failed(&error, t1).unwrap(), "a new run is said");
    assert!(
        !failing
            .failed(&error, t1 + Duration::from_secs(29))
            .unwrap()
    );
    let ended = failing
        .failed(&error, t1 + Duration::from_secs(30))
        .unwrap_err()
        .to_string();
    assert_eq!(
        ended,
        "accepting a connection has failed for 30s, with none accepted: too many open files"
    );
    assert_eq!(LIMITS.accept_failing, limit);
}
