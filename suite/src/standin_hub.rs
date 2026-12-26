// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A stand-in of Hugging Face, with made-up repositories that are a few
//! kilobytes each, for what Tenir says of a model that it cannot serve.
//!
//! Tenir asks `https://huggingface.co`, and no setting of it names another
//! address. So the stand-in is a proxy, as a company may have one: whoever
//! runs with [`StandIn::environment`] sends its connections through it. One to
//! `huggingface.co` ends here, under a certificate of an authority that is made
//! for the run. One to another host of Hugging Face is refused, since nothing
//! may be downloaded for these repositories. Every other one goes on untouched.
//! Everything that Tenir does to read a model is then its own, down to the
//! connection and the token that it signs in with.
//!
//! The answers have the form of the real ones: the commit of a revision, the
//! list of files with the size and the hash of each, a part of a file, and
//! the status and the headers `x-error-code` and `x-error-message` of a
//! refusal. One thing differs: the hub redirects whoever asks for a file, to
//! another path or host, and the stand-in gives the file at once. A file of
//! weights has its real header, which says how large the weights are, and
//! nothing after it: Tenir reads no more of one before the model is accepted.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, bail, ensure};
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri, header};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

const HOST: &str = "huggingface.co";

/// The names of the repositories. The gated one asks for a sign-in; nothing is
/// at [`NOT_THERE`].
pub const SMALL: &str = "made-up/small";
pub const TOO_LARGE: &str = "made-up/too-large";
pub const PICKLED: &str = "made-up/pickled";
pub const OWN_CODE: &str = "made-up/own-code";
pub const GATED: &str = "made-up/gated";
pub const NOT_THERE: &str = "made-up/not-there";

/// The one commit of every repository, which its branch `main` is at.
pub const COMMIT: &str = "5e1f00d5e1f00d5e1f00d5e1f00d5e1f00d5e1f0";

/// The token of an account that may read the gated repository, and that of one
/// that may not. The stand-in accepts no other. As the hub, it says so nowhere:
/// it answers one that it does not accept as if none had been sent.
pub const TOKEN: &str = "of-an-account-with-access";
const WITHOUT_ACCESS: &str = "of-an-account-without-access";

/// What stays on its way: this machine, and the networks of its containers.
const DIRECT: &str = "localhost,127.0.0.1,::1,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16";

/// Where a Linux machine has the authorities that it trusts.
const SYSTEM_ROOTS: &str = "/etc/ssl/certs/ca-certificates.crt";

/// The most of a request to the proxy that is read.
const HEAD_MAX: usize = 8 << 10;

const GIB: u64 = 1 << 30;

/// One file of a repository: its size as the list says it, and what there is
/// of it from its start.
struct File {
    path: &'static str,
    size: u64,
    bytes: Vec<u8>,
}

impl File {
    fn whole(path: &'static str, text: impl Into<Vec<u8>>) -> Self {
        let bytes = text.into();
        Self {
            path,
            size: bytes.len() as u64,
            bytes,
        }
    }

    /// A safetensors file with one tensor of so many bytes, up to where the
    /// tensor begins.
    fn weights(path: &'static str, tensor: &str, size: u64) -> Self {
        let head = json!({
            tensor: { "dtype": "BF16", "shape": [size / 2], "data_offsets": [0, size] },
        })
        .to_string();
        let mut bytes = (head.len() as u64).to_le_bytes().to_vec();
        bytes.extend(head.as_bytes());
        Self {
            path,
            size: bytes.len() as u64 + size,
            bytes,
        }
    }

    fn listed(&self) -> Value {
        let sum: String = Sha256::digest(&self.bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        json!({
            "type": "file", "path": self.path, "size": self.size,
            "oid": &sum[..40], "lfs": { "oid": sum, "size": self.size, "pointerSize": 134 },
        })
    }
}

/// A model of a kind that vLLM knows, with 64 heads, so that any number of
/// GPUs on a node can share it.
fn configuration() -> Value {
    json!({
        "architectures": ["Qwen3ForCausalLM"], "model_type": "qwen3",
        "hidden_size": 8192, "num_hidden_layers": 28, "num_attention_heads": 64,
        "num_key_value_heads": 8, "head_dim": 128, "vocab_size": 151_936,
        "max_position_embeddings": 40_960, "torch_dtype": "bfloat16",
    })
}

/// The files of a repository, or nothing when there is none of this name.
fn files(repository: &str) -> Option<Vec<File>> {
    const INDEX: &str = "model.safetensors.index.json";
    let config = |config: Value| File::whole("config.json", config.to_string());
    let weights = |size| File::weights("model.safetensors", "model.embed_tokens.weight", size);
    Some(match repository {
        SMALL | GATED => vec![config(configuration()), weights(2 * GIB)],
        TOO_LARGE => {
            let parts = [
                "model-00001-of-00003.safetensors",
                "model-00002-of-00003.safetensors",
                "model-00003-of-00003.safetensors",
            ];
            let tensor = |n: usize| format!("model.layers.{n}.weight");
            let map = parts.iter().enumerate();
            let map: serde_json::Map<String, Value> =
                map.map(|(n, part)| (tensor(n), json!(part))).collect();
            let size = 50 * GIB;
            let index = json!({
                "metadata": { "total_size": size * parts.len() as u64 }, "weight_map": map,
            });
            let mut files = vec![
                config(configuration()),
                File::whole(INDEX, index.to_string()),
            ];
            let parts = parts.iter().enumerate();
            files.extend(parts.map(|(n, part)| File::weights(part, &tensor(n), size)));
            files
        }
        PICKLED => vec![
            config(configuration()),
            File::whole("pytorch_model.bin", "a pickle, which can hold code"),
        ],
        OWN_CODE => {
            let mut own = configuration();
            own["architectures"] = json!(["MadeUpForCausalLM"]);
            own["model_type"] = json!("made_up");
            own["auto_map"] = json!({
                "AutoConfig": "configuration_made_up.MadeUpConfig",
                "AutoModelForCausalLM": "modeling_made_up.MadeUpForCausalLM",
            });
            let code = "raise SystemExit('nobody runs this')\n";
            vec![
                config(own),
                File::whole("configuration_made_up.py", code),
                File::whole("modeling_made_up.py", code),
                weights(2 * GIB),
            ]
        }
        _ => return None,
    })
}

/// What the stand-in answers.
#[derive(Debug)]
struct Answer {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

impl Answer {
    fn json(value: &Value) -> Self {
        Self {
            status: 200,
            headers: vec![("content-type", "application/json".to_owned())],
            body: value.to_string().into_bytes(),
        }
    }

    fn refuses(status: u16, code: Option<&str>, message: &str) -> Self {
        let code = code.map(|code| ("x-error-code", code.to_owned()));
        let message = ("x-error-message", message.to_owned());
        Self {
            status,
            headers: code.into_iter().chain([message]).collect(),
            body: Vec::new(),
        }
    }
}

/// The answer to a GET of `path`, asked with this token and for this part of
/// the file.
fn answer(path: &str, token: Option<&str>, range: Option<&str>) -> Answer {
    let account = token.filter(|token| [TOKEN, WITHOUT_ACCESS].contains(token));
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let (owner, model, asked) = match parts[..] {
        ["api", "models", owner, model, ref asked @ ..] => (owner, model, asked),
        [owner, model, ref asked @ ..] => (owner, model, asked),
        _ => return Answer::refuses(404, None, "Not Found"),
    };
    let repository = format!("{owner}/{model}");
    let Some(files) = files(&repository) else {
        // To someone who did not sign in, the hub does not say that a
        // repository is not there.
        return match account {
            None => Answer::refuses(401, None, "Invalid username or password."),
            Some(_) => Answer::refuses(404, Some("RepoNotFound"), "Repository not found"),
        };
    };
    let is_there = |revision: &str| ["main", COMMIT].contains(&revision);
    match *asked {
        ["revision" | "tree" | "resolve", revision, ..] if !is_there(revision) => {
            let message = format!("Invalid rev id: {revision}");
            Answer::refuses(404, Some("RevisionNotFound"), &message)
        }
        ["revision", _] => Answer::json(&json!({ "sha": COMMIT })),
        ["tree", _] => Answer::json(&files.iter().map(File::listed).collect()),
        ["resolve", _, file] => {
            if repository == GATED && account != Some(TOKEN) {
                let (status, then) = match account {
                    None => (
                        401,
                        "You must have access to it and be authenticated to access it. Please log in.",
                    ),
                    Some(_) => (403, "The account is not in its list of those with access."),
                };
                let message = format!("Access to model {repository} is restricted. {then}");
                return Answer::refuses(status, Some("GatedRepo"), &message);
            }
            match files.iter().find(|f| f.path == file) {
                Some(file) => part(file, range),
                None => Answer::refuses(404, Some("EntryNotFound"), "Entry not found"),
            }
        }
        _ => Answer::refuses(404, None, "Not Found"),
    }
}

/// The bytes of a file that `range` asks for, as `bytes=0-7`, or all of them.
fn part(file: &File, range: Option<&str>) -> Answer {
    let asked = range.and_then(|range| {
        let (first, last) = range.strip_prefix("bytes=")?.split_once('-')?;
        Some((first.parse::<usize>().ok()?, last.parse::<usize>().ok()?))
    });
    let (status, bytes, headers) = match asked {
        None if file.bytes.len() as u64 == file.size => (200, Some(&file.bytes[..]), Vec::new()),
        None => (200, None, Vec::new()),
        Some((first, last)) => {
            let of = format!("bytes {first}-{last}/{}", file.size);
            let bytes = file.bytes.get(first..=last);
            (206, bytes, vec![("content-range", of)])
        }
    };
    match bytes {
        Some(bytes) => Answer {
            status,
            headers,
            body: bytes.to_vec(),
        },
        None => Answer::refuses(500, None, "the stand-in has no weights to give"),
    }
}

/// What came to the stand-in: one line for each request, and for each
/// connection that was refused or failed. No token is in it.
#[derive(Debug, Clone, Default)]
struct Asked {
    lines: Arc<Mutex<Vec<String>>>,
    /// The requests alone.
    requests: Arc<AtomicUsize>,
}

impl Asked {
    fn add(&self, line: String) {
        let mut lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        lines.push(format!(
            "{} {line}",
            jiff::Timestamp::now().strftime("%H:%M:%S")
        ));
    }
}

async fn hub(
    State(asked): State<Asked>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let word = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let token = word(header::AUTHORIZATION).map(|v| v.trim_start_matches("Bearer "));
    let range = word(header::RANGE);
    let answer = if method == Method::GET {
        answer(uri.path(), token, range)
    } else {
        Answer::refuses(405, None, "Method Not Allowed")
    };
    let who = match token {
        None => "without a token",
        Some(TOKEN) => "with the token of an account that has access",
        Some(WITHOUT_ACCESS) => "with the token of an account without access",
        Some(_) => "with a token that is not accepted",
    };
    asked.requests.fetch_add(1, Ordering::SeqCst);
    asked.add(format!(
        "{} {method} {} {}, {who}",
        answer.status,
        uri.path(),
        range.unwrap_or("whole")
    ));
    let mut response = Response::builder()
        .status(StatusCode::from_u16(answer.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR));
    for (name, value) in answer.headers {
        response = response.header(name, value);
    }
    response
        .body(Body::from(answer.body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// The connections to the hub, as the proxy hands them on.
struct Connections(mpsc::Receiver<TlsStream<TcpStream>>);

impl axum::serve::Listener for Connections {
    type Io = TlsStream<TcpStream>;
    type Addr = ();

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.0.recv().await {
            Some(connection) => (connection, ()),
            // The proxy is gone, and with it whoever could ask.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(())
    }
}

/// The proxy with the hub behind it. It answers for as long as the process
/// runs.
pub struct StandIn {
    proxy: String,
    /// The certificate of the authority that signed the hub's, in PEM.
    authority: String,
    asked: Asked,
}

impl StandIn {
    pub async fn start() -> anyhow::Result<Self> {
        let mut authority = CertificateParams::new(Vec::<String>::new())?;
        authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let authority = CertifiedIssuer::self_signed(authority, KeyPair::generate()?)?;
        let key = KeyPair::generate()?;
        let of_the_hub =
            CertificateParams::new(vec![HOST.to_owned()])?.signed_by(&key, &authority)?;
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.serialize_der()));
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![of_the_hub.der().clone()], key)?;
        let tls = TlsAcceptor::from(Arc::new(tls));

        let asked = Asked::default();
        let (to_the_hub, connections) = mpsc::channel(16);
        let app = Router::new().fallback(hub).with_state(asked.clone());
        tokio::spawn(async move { axum::serve(Connections(connections), app).await });

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let proxy = format!("http://{}", listener.local_addr()?);
        let heard = asked.clone();
        tokio::spawn(async move {
            loop {
                let Ok((from, _)) = listener.accept().await else {
                    continue;
                };
                let (tls, hub, asked) = (tls.clone(), to_the_hub.clone(), heard.clone());
                tokio::spawn(async move {
                    if let Err(e) = carry(from, tls, hub, &asked).await {
                        asked.add(format!("a connection failed: {e:#}"));
                    }
                });
            }
        });
        Ok(Self {
            proxy,
            authority: authority.as_ref().pem(),
            asked,
        })
    }

    /// What a process runs with that is to ask the stand-in: the proxy, and a
    /// file that this writes at `trusted`, with the authorities that the
    /// machine trusts and the stand-in's own.
    ///
    /// The proxy is named in `ALL_PROXY` alone. Clients of Kubernetes and the
    /// tools written in Go look for one in `HTTPS_PROXY`, and none of them has
    /// anything to ask here. Only on Linux does a client of Tenir's take its
    /// authorities from a file.
    pub fn environment(&self, trusted: &Path) -> anyhow::Result<[(&'static str, String); 3]> {
        ensure!(
            cfg!(target_os = "linux"),
            "the stand-in of Hugging Face needs Linux: elsewhere the system alone says which certificates are trusted"
        );
        let roots = std::env::var("SSL_CERT_FILE").unwrap_or_else(|_| SYSTEM_ROOTS.to_owned());
        let roots = std::fs::read_to_string(&roots)
            .with_context(|| format!("the authorities that this machine trusts, in {roots}"))?;
        std::fs::write(trusted, format!("{}\n{}", roots.trim_end(), self.authority))?;
        Ok([
            ("ALL_PROXY", self.proxy.clone()),
            ("NO_PROXY", DIRECT.to_owned()),
            ("SSL_CERT_FILE", trusted.display().to_string()),
        ])
    }

    /// How many requests it answered so far.
    pub fn requests(&self) -> usize {
        self.asked.requests.load(Ordering::SeqCst)
    }

    /// Every request so far, and every connection that was refused or failed,
    /// one on a line.
    pub fn asked(&self) -> Vec<String> {
        let lines = self.asked.lines.lock();
        lines.unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// Whether a host is one of Hugging Face's own.
fn is_of_the_hub(host: &str) -> bool {
    ["huggingface.co", "hf.co"]
        .iter()
        .any(|of| host == *of || host.ends_with(&format!(".{of}")))
}

/// Takes one connection to where it asks to go.
async fn carry(
    mut from: TcpStream,
    tls: TlsAcceptor,
    hub: mpsc::Sender<TlsStream<TcpStream>>,
    asked: &Asked,
) -> anyhow::Result<()> {
    let head = head_of(&mut from).await?;
    let to = head
        .strip_prefix("CONNECT ")
        .and_then(|rest| rest.split_whitespace().next());
    let Some((to, (host, _))) = to.and_then(|to| Some((to, to.rsplit_once(':')?))) else {
        from.write_all(b"HTTP/1.1 501 Not Implemented\r\ncontent-length: 0\r\n\r\n")
            .await?;
        bail!(
            "only a tunnel is carried: {}",
            head.lines().next().unwrap_or_default()
        );
    };
    const GOES_ON: &[u8] = b"HTTP/1.1 200 Connection Established\r\n\r\n";
    if host == HOST {
        from.write_all(GOES_ON).await?;
        hub.send(tls.accept(from).await?).await?;
    } else if is_of_the_hub(host) {
        from.write_all(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\n\r\n")
            .await?;
        asked.add(format!("403 {to}: nothing is downloaded from there"));
    } else {
        let mut there = TcpStream::connect(to)
            .await
            .with_context(|| to.to_owned())?;
        from.write_all(GOES_ON).await?;
        // How a tunnel ends says nothing: either side may just leave.
        let _ = copy_bidirectional(&mut from, &mut there).await;
    }
    Ok(())
}

/// The head of a request, and not a byte after it: that is the tunnel's.
async fn head_of(from: &mut TcpStream) -> anyhow::Result<String> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        ensure!(head.len() < HEAD_MAX, "the head of a request has no end");
        head.push(from.read_u8().await?);
    }
    Ok(String::from_utf8(head)?)
}

#[cfg(test)]
pub mod tests {
    use tenir_keeper::model::{File as Listed, Hub, Source, SourceError};

    use super::*;

    /// The hub as [`answer`] gives it, without a connection, on any system.
    pub struct Direct {
        pub name: String,
        pub token: Option<&'static str>,
    }

    impl Direct {
        fn ask(&self, path: &str, range: Option<&str>) -> Result<Vec<u8>, SourceError> {
            let answer = answer(path, self.token, range);
            if answer.status < 300 {
                return Ok(answer.body);
            }
            let has = |name: &str, value: &str| {
                let mut headers = answer.headers.iter();
                headers.any(|(n, v)| *n == name && v == value)
            };
            // A token that is sent and accepted never gets a 401.
            Err(if answer.status == 401 && self.token.is_some() {
                SourceError::CredentialRefused
            } else if has("x-error-code", "GatedRepo") {
                SourceError::Gated
            } else if has("x-error-code", "RevisionNotFound") {
                SourceError::NoRevision
            } else if [401, 404].contains(&answer.status) {
                SourceError::NoRepository
            } else {
                SourceError::NoAnswer(format!("{answer:?}"))
            })
        }
    }

    impl Source for Direct {
        fn name(&self) -> &str {
            &self.name
        }

        fn has_credential(&self) -> bool {
            self.token.is_some()
        }

        async fn commit(&self, revision: &str) -> Result<String, SourceError> {
            let path = format!("/api/models/{}/revision/{revision}", self.name);
            let said: Value = serde_json::from_slice(&self.ask(&path, None)?).unwrap();
            Ok(said["sha"].as_str().unwrap().to_owned())
        }

        async fn files(&self, commit: &str) -> Result<Vec<Listed>, SourceError> {
            let path = format!("/api/models/{}/tree/{commit}", self.name);
            let said: Vec<Value> = serde_json::from_slice(&self.ask(&path, None)?).unwrap();
            let file = |file: Value| Listed {
                path: file["path"].as_str().unwrap().to_owned(),
                size: file["size"].as_u64().unwrap(),
                hash: format!("sha256:{}", file["lfs"]["oid"].as_str().unwrap()),
            };
            Ok(said.into_iter().map(file).collect())
        }

        async fn read(&self, at: &str, file: &Listed, _: u64) -> Result<Vec<u8>, SourceError> {
            self.ask(&format!("/{}/resolve/{at}/{}", self.name, file.path), None)
        }

        async fn range(
            &self,
            at: &str,
            path: &str,
            start: u64,
            len: u64,
        ) -> Result<Vec<u8>, SourceError> {
            let range = format!("bytes={start}-{}", start + len - 1);
            let path = format!("/{}/resolve/{at}/{path}", self.name);
            self.ask(&path, Some(&range))
        }
    }

    /// The proxy ends a connection to the hub itself, for whoever trusts its
    /// authority, and lets nobody through to where the hub keeps large files.
    #[tokio::test]
    async fn the_hub_answers_through_the_proxy() {
        let hub = StandIn::start().await.expect("the stand-in");
        let authority = reqwest::Certificate::from_pem(hub.authority.as_bytes()).unwrap();
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all(&hub.proxy).unwrap())
            .tls_certs_only([authority])
            .build()
            .unwrap();
        let at = |path: &str| format!("https://{HOST}{path}");
        let revision = at("/api/models/made-up/small/revision/main?expand[]=sha");
        let said = client.get(revision).send().await.unwrap();
        assert_eq!(said.status(), 200);
        assert_eq!(said.json::<Value>().await.unwrap()["sha"], COMMIT);

        let weights = at("/made-up/small/resolve/main/model.safetensors");
        let first = client.get(weights).header("range", "bytes=0-7");
        let first = first.send().await.unwrap();
        assert_eq!(first.status(), 206);
        let of = first.headers()["content-range"].to_str().unwrap();
        assert!(of.starts_with("bytes 0-7/21474"), "{of}");
        assert_eq!(first.bytes().await.unwrap().len(), 8);

        let gated = at("/made-up/gated/resolve/main/config.json");
        let refused = client.get(&gated).send().await.unwrap();
        assert_eq!(refused.headers()["x-error-code"], "GatedRepo");
        let signed_in = client.get(&gated).bearer_auth(TOKEN).send().await.unwrap();
        assert_eq!(signed_in.status(), 200);
        let there = at("/api/models/made-up/gated/revision/main");
        let not_there = at("/api/models/made-up/not-there/revision/main");
        let open = at("/made-up/small/resolve/main/config.json");
        // The status, the code and the start of the message, for each token.
        for (url, token, status, code, message) in [
            (&there, "another", 200, "", ""),
            (&gated, "another", 401, "GatedRepo", "Access to model"),
            (
                &not_there,
                "another",
                401,
                "",
                "Invalid username or password.",
            ),
            (&open, "another", 200, "", ""),
            (&there, WITHOUT_ACCESS, 200, "", ""),
            (&gated, WITHOUT_ACCESS, 403, "GatedRepo", "Access to model"),
            (
                &not_there,
                TOKEN,
                404,
                "RepoNotFound",
                "Repository not found",
            ),
        ] {
            let said = client.get(url).bearer_auth(token).send().await.unwrap();
            let word = |name| said.headers().get(name).map_or("", |v| v.to_str().unwrap());
            assert_eq!(said.status(), status, "{url}, {token}");
            assert_eq!(word("x-error-code"), code, "{url}, {token}");
            let had = word("x-error-message");
            assert!(had.starts_with(message), "{url}, {token}: {had}");
        }
        let requests = hub.requests();
        assert_eq!(requests, hub.asked().len());

        let elsewhere = client.get("https://cas-server.xethub.hf.co/").send().await;
        assert!(elsewhere.is_err());
        assert_eq!(hub.requests(), requests);
        let asked = hub.asked().join("\n");
        assert!(asked.contains("nothing is downloaded from there"));
        assert!(asked.contains("a token that is not accepted"), "{asked}");
        assert!(!asked.contains(TOKEN) && !asked.contains("another"));
    }

    /// What is not the hub's goes on to where it is.
    #[tokio::test]
    async fn the_proxy_carries_every_other_connection() {
        let there = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let to = there.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut from, _) = there.accept().await.unwrap();
            let mut word = [0; 4];
            from.read_exact(&mut word).await.unwrap();
            from.write_all(&word).await.unwrap();
        });
        let hub = StandIn::start().await.expect("the stand-in");
        let proxy = hub.proxy.trim_start_matches("http://");
        let mut through = TcpStream::connect(proxy).await.unwrap();
        // The tunnel's first bytes come with the head, and are not lost.
        let asks = format!("CONNECT {to} HTTP/1.1\r\nhost: {to}\r\n\r\nping");
        through.write_all(asks.as_bytes()).await.unwrap();
        let mut said = String::new();
        through.read_to_string(&mut said).await.unwrap();
        assert!(
            said.starts_with("HTTP/1.1 200 ") && said.ends_with("ping"),
            "{said}"
        );
    }

    /// Set for the process that [`tenir_reads_the_stand_in`] starts.
    const INSIDE: &str = "TENIR_SUITE_TEST_INSIDE";

    /// The keeper's own reader, with nothing but the environment changed: it
    /// goes through the proxy and trusts the stand-in's authority.
    #[tokio::test]
    async fn tenir_reads_the_stand_in() {
        if std::env::var_os(INSIDE).is_some() {
            for name in [SMALL, TOO_LARGE, PICKLED, OWN_CODE, GATED, NOT_THERE] {
                for token in [None, Some(TOKEN), Some(WITHOUT_ACCESS), Some("another")] {
                    let hub = Hub::new(name, token).unwrap();
                    let direct = Direct {
                        name: name.to_owned(),
                        token,
                    };
                    let read = tenir_keeper::model::read(&hub, "main").await;
                    let expected = tenir_keeper::model::read(&direct, "main").await;
                    assert_eq!(read, expected, "{name}, {token:?}");
                }
            }
            return;
        }
        let dir = tempfile::TempDir::new().unwrap();
        let hub = StandIn::start().await.expect("the stand-in");
        let environment = hub.environment(&dir.path().join("trusted.pem"));
        if !cfg!(target_os = "linux") {
            let why = environment.unwrap_err().to_string();
            assert!(why.contains("needs Linux"), "{why}");
            return;
        }
        let test = "standin_hub::tests::tenir_reads_the_stand_in";
        let out = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([test, "--exact", "--nocapture"])
            .envs(environment.unwrap())
            .env(INSIDE, "1")
            .output()
            .await
            .unwrap();
        assert!(
            out.status.success(),
            "{}{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
            hub.asked().join("\n")
        );
        assert!(hub.asked().iter().any(|line| line.contains(TOO_LARGE)));
    }
}
