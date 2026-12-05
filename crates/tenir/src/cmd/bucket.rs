// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Whether the S3-compatible bucket named for snapshots answers: a `HEAD` on
//! the bucket, path-style, signed with AWS Signature Version 4 and the keys
//! from the person's file. Any S3-compatible store answers it alike.
//!
//! Preflight asks it from this machine first. When this machine cannot
//! reach the store, preflight asks it from the cluster, where Agent
//! Substrate asks it: a short-lived pod of Tenir's own image runs
//! `tenir check-bucket`, the same request ([`pod`]), and the cluster's
//! answer decides. So a bucket that only the cluster reaches, such as MinIO
//! or RustFS in the cluster, is one preflight passes. A bucket that answers
//! this machine, or refuses its keys, is judged by that answer alone, and
//! nothing is made on the cluster.
//!
//! The keys file is the one `tenir install --snapshot-keys` reads. The keys
//! go into the signature alone, and to the pod through a Secret: no answer,
//! reason, command line or `Debug` holds them, and a keys file that cannot
//! be used is named by its path and line, never by its text.

pub mod pod;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tenir_packs::requirements::BucketAnswer;

use super::snapshot_keys::Keys;

/// How long the bucket has to answer.
const LIMIT: Duration = Duration::from_secs(15);

/// The hash of an empty payload, which a `HEAD` sends.
const EMPTY_PAYLOAD: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// The longest reason `tenir check-bucket` gives, so that its answer fits
/// a pod's termination message, which the kubelet cuts at 4096 bytes.
const LONGEST_REASON: usize = 2048;

const FROM_CLUSTER: &str = "from the cluster";
const FROM_MACHINE: &str = "from this machine";

/// The bucket for snapshots, as the charter's `snapshotStorage` names it,
/// and the file of its keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bucket {
    /// The store's endpoint, such as `https://fsn1.your-objectstorage.com`.
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    /// The keys file, by its path; never what it holds.
    pub keys: PathBuf,
}

/// What the bucket answered, as preflight keeps it beside the cluster's facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BucketProbe {
    /// The bucket, as `<endpoint>/<bucket>`.
    pub bucket: String,
    pub region: String,
    /// What it answered this machine.
    pub answer: Answer,
    /// What it answered the cluster, which is asked only when this machine
    /// cannot reach the store. `None` when the cluster was not asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_cluster: Option<FromCluster>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "kebab-case")]
pub enum Answer {
    /// The bucket answered the signed request.
    Answered,
    /// The bucket, or the store, answered with an HTTP status that is not 200.
    Refused { status: u16 },
    /// The store could not be reached.
    Unreachable { reason: String },
    /// The keys file or the endpoint could not be used.
    Unusable { reason: String },
}

/// The check from the cluster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "check", rename_all = "kebab-case")]
pub enum FromCluster {
    /// The pod asked the bucket, which answered this.
    Asked { answer: Answer },
    /// The cluster was not asked here, and why, such as a command that only
    /// reads.
    Skipped { reason: String },
    /// The pod could not ask, and why, such as an image the nodes cannot pull.
    Failed { reason: String },
}

/// What the check from the cluster runs with, made only when the cluster is
/// asked, since making it may copy Tenir's image into the registry first;
/// or why it cannot be made.
pub type Prepare<'a> = Pin<Box<dyn Future<Output = Result<pod::InCluster, String>> + 'a>>;

/// How preflight asks the bucket from the cluster when this machine cannot
/// reach it, or why it does not.
pub enum Cluster<'a> {
    /// With a short-lived pod, which is removed after.
    Ask(Prepare<'a>),
    /// Not here, and why: whether the cluster reaches the bucket stays
    /// unknown.
    Skip(String),
}

impl BucketProbe {
    /// What the bucket answered, as preflight's finding says it: this
    /// machine's answer, or the cluster's when this machine could not reach
    /// the store, with both said.
    pub fn verdict(&self) -> BucketAnswer {
        let region = &self.region;
        let machine = &self.answer;
        match (machine, &self.from_cluster) {
            (Answer::Answered, _) => BucketAnswer::Answered {
                from: String::new(),
            },
            (Answer::Unreachable { .. }, Some(cluster)) => {
                let here = said(machine, region, FROM_MACHINE);
                match cluster {
                    FromCluster::Asked {
                        answer: Answer::Answered,
                    } => BucketAnswer::Answered {
                        from: format!("{FROM_CLUSTER}, where Agent Substrate asks it; it {here}"),
                    },
                    FromCluster::Asked { answer } => BucketAnswer::Refused(format!(
                        "{}; and it {here}",
                        said(answer, region, FROM_CLUSTER)
                    )),
                    FromCluster::Failed { reason } => BucketAnswer::Refused(format!(
                        "{here}; and the check {FROM_CLUSTER} could not run: {reason}"
                    )),
                    FromCluster::Skipped { reason } => BucketAnswer::Unknown(format!(
                        "{here}; whether the cluster reaches it was not checked: {reason}"
                    )),
                }
            }
            _ => BucketAnswer::Refused(said(machine, region, "")),
        }
    }
}

/// What `answer` says, `from` where, such as `from the cluster`, or from
/// nowhere named when `from` is empty.
fn said(answer: &Answer, region: &str, from: &str) -> String {
    let at = |text: &str| {
        if from.is_empty() {
            text.to_owned()
        } else {
            format!("{text} {from}")
        }
    };
    match answer {
        Answer::Answered => at("answers"),
        Answer::Refused { status: 403 } => format!("{} (HTTP 403)", at("refused the keys given")),
        Answer::Refused { status: 404 } => {
            format!("{} (HTTP 404)", at("does not exist at that endpoint"))
        }
        Answer::Refused {
            status: status @ (301 | 307 | 400),
        } => format!(
            "{}: check the region, {region}",
            at(&format!("answered HTTP {status}"))
        ),
        Answer::Refused { status } => at(&format!("answered HTTP {status}")),
        Answer::Unreachable { reason } => format!("{}: {reason}", at("could not be reached")),
        Answer::Unusable { reason } => format!("{}: {reason}", at("was not asked")),
    }
}

/// Asks the bucket for a signed `HEAD` from this machine, and, when this
/// machine cannot reach the store, from the cluster as `cluster` says.
/// Neither is asked when the keys file or the endpoint cannot be used.
pub async fn probe(bucket: &Bucket, cluster: Cluster<'_>) -> BucketProbe {
    let endpoint = bucket.endpoint.trim_end_matches('/');
    let shown = format!("{endpoint}/{}", bucket.bucket);
    let usable = Keys::read(&bucket.keys)
        .map_err(|e| format!("{e:#}"))
        .and_then(|keys| url(endpoint, &bucket.bucket).map(|_| keys));
    let keys = match usable {
        Ok(keys) => keys,
        Err(reason) => {
            return BucketProbe {
                bucket: shown,
                region: bucket.region.clone(),
                answer: Answer::Unusable { reason },
                from_cluster: None,
            };
        }
    };
    let answer = ask(endpoint, &bucket.bucket, &bucket.region, &keys).await;
    let from_cluster = match &answer {
        Answer::Unreachable { .. } => Some(match cluster {
            Cluster::Ask(prepare) => match prepare.await {
                Ok(in_cluster) => pod::ask(&in_cluster, bucket, &keys).await,
                Err(reason) => FromCluster::Failed { reason },
            },
            Cluster::Skip(reason) => FromCluster::Skipped { reason },
        }),
        _ => None,
    };
    BucketProbe {
        bucket: shown,
        region: bucket.region.clone(),
        answer,
        from_cluster,
    }
}

/// The bucket's URL, path-style, when the endpoint is an http or https URL.
fn url(endpoint: &str, name: &str) -> Result<reqwest::Url, String> {
    match reqwest::Url::parse(&format!("{endpoint}/{name}")) {
        Ok(url) if matches!(url.scheme(), "http" | "https") && url.host_str().is_some() => Ok(url),
        _ => Err(format!(
            "the endpoint {endpoint} is not an http or https URL"
        )),
    }
}

/// Asks the bucket for a `HEAD` signed with `keys`, from where this runs.
pub async fn ask(endpoint: &str, name: &str, region: &str, keys: &Keys) -> Answer {
    let endpoint = endpoint.trim_end_matches('/');
    let url = match url(endpoint, name) {
        Ok(url) => url,
        Err(reason) => return Answer::Unusable { reason },
    };
    let host = match (url.host_str(), url.port()) {
        (Some(host), Some(port)) => format!("{host}:{port}"),
        (Some(host), None) => host.to_owned(),
        (None, _) => unreachable!("checked above"),
    };
    // A timestamp formats in UTC.
    let amz_date = jiff::Timestamp::now()
        .strftime("%Y%m%dT%H%M%SZ")
        .to_string();
    let headers = [
        ("host", host.as_str()),
        ("x-amz-content-sha256", EMPTY_PAYLOAD),
        ("x-amz-date", amz_date.as_str()),
    ];
    let authorization = authorization(
        &Request {
            method: "HEAD",
            path: url.path(),
            query: "",
            headers: &headers,
            payload_hash: EMPTY_PAYLOAD,
        },
        &amz_date,
        region,
        keys,
    );
    let client = match reqwest::Client::builder().timeout(LIMIT).build() {
        Ok(client) => client,
        Err(e) => {
            return Answer::Unusable {
                reason: format!("no HTTP client: {e}"),
            };
        }
    };
    let sent = client
        .head(url)
        .header("x-amz-content-sha256", EMPTY_PAYLOAD)
        .header("x-amz-date", &amz_date)
        .header("authorization", authorization)
        .send()
        .await;
    match sent {
        Ok(response) if response.status().as_u16() == 200 => Answer::Answered,
        Ok(response) => Answer::Refused {
            status: response.status().as_u16(),
        },
        Err(e) => Answer::Unreachable { reason: reason(&e) },
    }
}

/// `tenir check-bucket`: the bucket asked from where this runs, as
/// preflight's pod in the cluster runs it. The keys come from the
/// environment, as the pod's Secret gives them, never from the command line.
#[derive(Debug, clap::Args)]
pub struct CheckBucket {
    /// The store's endpoint, as the charter's snapshotStorage names it.
    #[arg(long)]
    pub endpoint: String,
    #[arg(long)]
    pub bucket: String,
    #[arg(long)]
    pub region: String,
    /// A file the answer is also written to, as JSON: the pod's
    /// termination message.
    #[arg(long, value_name = "FILE")]
    pub answer_file: Option<PathBuf>,
}

/// Prints the answer as JSON and exits with 0, whatever the bucket
/// answered; 2 when the answer cannot be written.
pub fn check(args: &CheckBucket) -> anyhow::Result<ExitCode> {
    let answer = match Keys::from_env(|name| std::env::var(name).ok()) {
        Err(e) => Answer::Unusable {
            reason: format!("{e:#}"),
        },
        Ok(keys) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("starting the async runtime")?
            .block_on(ask(&args.endpoint, &args.bucket, &args.region, &keys)),
    };
    let json = serde_json::to_string(&shortened(answer))?;
    println!("{json}");
    if let Some(file) = &args.answer_file {
        std::fs::write(file, &json).with_context(|| format!("writing {}", file.display()))?;
    }
    Ok(ExitCode::SUCCESS)
}

/// The answer, with a reason no longer than [`LONGEST_REASON`].
fn shortened(answer: Answer) -> Answer {
    let cut = |reason: String| {
        if reason.len() <= LONGEST_REASON {
            return reason;
        }
        let mut end = LONGEST_REASON;
        while !reason.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &reason[..end])
    };
    match answer {
        Answer::Unreachable { reason } => Answer::Unreachable {
            reason: cut(reason),
        },
        Answer::Unusable { reason } => Answer::Unusable {
            reason: cut(reason),
        },
        other => other,
    }
}

/// The error and its causes. The URL reqwest names holds no keys.
fn reason(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// A request to sign. `headers` are lowercase, sorted by name, and include `host`.
struct Request<'a> {
    method: &'a str,
    path: &'a str,
    query: &'a str,
    headers: &'a [(&'a str, &'a str)],
    payload_hash: &'a str,
}

/// The `Authorization` header of Signature Version 4 for S3.
fn authorization(request: &Request<'_>, amz_date: &str, region: &str, keys: &Keys) -> String {
    let day = &amz_date[..8];
    let scope = format!("{day}/{region}/s3/aws4_request");
    let signed_headers = request
        .headers
        .iter()
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(";");
    let canonical_headers: String = request
        .headers
        .iter()
        .map(|(name, value)| format!("{name}:{}\n", value.trim()))
        .collect();
    let canonical = format!(
        "{}\n{}\n{}\n{canonical_headers}\n{signed_headers}\n{}",
        request.method, request.path, request.query, request.payload_hash
    );
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let mut key = hmac(
        format!("AWS4{}", keys.secret_access_key()).as_bytes(),
        day.as_bytes(),
    );
    for part in [region, "s3", "aws4_request"] {
        key = hmac(&key, part.as_bytes());
    }
    let signature = hex(&hmac(&key, to_sign.as_bytes()));
    format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        keys.access_key_id()
    )
}

/// HMAC-SHA256, RFC 2104.
fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > block.len() {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(block.map(|b| b ^ 0x36));
    inner.update(data);
    let mut outer = Sha256::new();
    outer.update(block.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request as Received, ResponseTemplate};

    use super::*;

    const ACCESS_KEY: &str = "AWS_ACCESS_KEY_ID";
    const SECRET_KEY: &str = "AWS_SECRET_ACCESS_KEY";
    const ACCESS: &str = "TENIRSTANDINACCESS";
    const SECRET: &str = "tenir/stand-in/secret+KEY";

    /// AWS's own example for Signature Version 4 on S3: a GET of
    /// `test.txt` in `examplebucket` with a range, signed on 2013-05-24.
    #[test]
    fn signs_as_aws_documents() {
        let keys = Keys::parse(
            "AWS_ACCESS_KEY_ID=AKIAIOSFODNN7EXAMPLE\n\
             AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY\n",
        )
        .expect("keys");
        let header = authorization(
            &Request {
                method: "GET",
                path: "/test.txt",
                query: "",
                headers: &[
                    ("host", "examplebucket.s3.amazonaws.com"),
                    ("range", "bytes=0-9"),
                    ("x-amz-content-sha256", EMPTY_PAYLOAD),
                    ("x-amz-date", "20130524T000000Z"),
                ],
                payload_hash: EMPTY_PAYLOAD,
            },
            "20130524T000000Z",
            "us-east-1",
            &keys,
        );
        assert_eq!(
            header,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, \
             SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, \
             Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    /// A stand-in S3 store: it answers a HEAD on `/snapshots` when the
    /// request is signed with the stand-in's keys, and refuses it otherwise,
    /// as a store does.
    async fn store() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("HEAD"))
            .and(path("/snapshots"))
            .and(|request: &Received| signed_with_the_stand_in_keys(request))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        Mock::given(method("HEAD"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        server
    }

    fn signed_with_the_stand_in_keys(request: &Received) -> bool {
        let header = |name: &str| {
            request
                .headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        };
        let (date, host) = (header("x-amz-date"), header("host"));
        let expected = authorization(
            &Request {
                method: request.method.as_str(),
                path: request.url.path(),
                query: "",
                headers: &[
                    ("host", host.as_str()),
                    ("x-amz-content-sha256", &header("x-amz-content-sha256")),
                    ("x-amz-date", date.as_str()),
                ],
                payload_hash: EMPTY_PAYLOAD,
            },
            &date,
            "fsn1",
            &Keys::parse(&format!("{ACCESS_KEY}={ACCESS}\n{SECRET_KEY}={SECRET}\n")).expect("keys"),
        );
        date.len() == 16 && header("authorization") == expected
    }

    fn bucket(endpoint: &str, keys: &str) -> (tempfile::TempDir, Bucket) {
        let dir = tempfile::tempdir().expect("a folder");
        let file = dir.path().join("keys.env");
        std::fs::write(&file, keys).expect("the keys file");
        let bucket = Bucket {
            endpoint: format!("{endpoint}/"),
            bucket: "snapshots".to_owned(),
            region: "fsn1".to_owned(),
            keys: file,
        };
        (dir, bucket)
    }

    fn holds_no_keys(probe: &BucketProbe) {
        let shown = format!(
            "{probe:?} {} {:?}",
            serde_json::to_string(probe).expect("json"),
            probe.verdict()
        );
        // Says that a key shows, never the text that holds it.
        for key in [ACCESS, SECRET, "WRONG-SECRET"] {
            assert!(!shown.contains(key), "a key shows in the probe");
        }
    }

    #[tokio::test]
    async fn a_bucket_that_answers_the_keys() {
        let server = store().await;
        let (_dir, bucket) = bucket(
            &server.uri(),
            &format!("{ACCESS_KEY}={ACCESS}\n{SECRET_KEY}={SECRET}\n"),
        );
        let (asked, cluster) = watched();
        let probe = probe(&bucket, cluster).await;
        assert_eq!(probe.answer, Answer::Answered);
        assert_eq!(probe.bucket, format!("{}/snapshots", server.uri()));
        assert_eq!(probe.from_cluster, None);
        assert!(!asked.load(Ordering::SeqCst), "the cluster is not asked");
        assert_eq!(
            probe.verdict(),
            BucketAnswer::Answered {
                from: String::new()
            }
        );
        holds_no_keys(&probe);
    }

    #[tokio::test]
    async fn a_bucket_that_refuses_the_keys() {
        let server = store().await;
        let (_dir, bucket) = bucket(
            &server.uri(),
            &format!("{ACCESS_KEY}={ACCESS}\n{SECRET_KEY}=WRONG-SECRET\n"),
        );
        let (asked, cluster) = watched();
        let probe = probe(&bucket, cluster).await;
        assert_eq!(probe.answer, Answer::Refused { status: 403 });
        assert!(!asked.load(Ordering::SeqCst), "the cluster is not asked");
        assert_eq!(
            probe.verdict(),
            BucketAnswer::Refused("refused the keys given (HTTP 403)".to_owned())
        );
        holds_no_keys(&probe);
    }

    #[tokio::test]
    async fn a_keys_file_that_cannot_be_used_asks_nothing() {
        let server = store().await;
        let (_dir, bucket) = bucket(&server.uri(), &format!("{ACCESS_KEY}={ACCESS}\n"));
        let (asked, cluster) = watched();
        let probe = probe(&bucket, cluster).await;
        assert!(
            matches!(&probe.answer, Answer::Unusable { reason } if reason.ends_with("it has no AWS_SECRET_ACCESS_KEY")),
            "{probe:?}"
        );
        assert!(
            server
                .received_requests()
                .await
                .unwrap_or_default()
                .is_empty()
        );
        assert!(!asked.load(Ordering::SeqCst), "the cluster is not asked");
        assert!(
            matches!(probe.verdict(), BucketAnswer::Refused(why) if why.starts_with("was not asked: the snapshot keys file")),
            "{probe:?}"
        );
        holds_no_keys(&probe);
    }

    #[tokio::test]
    async fn a_store_this_machine_cannot_reach_is_asked_from_the_cluster() {
        let (_dir, bucket) = bucket(
            "http://127.0.0.1:9",
            &format!("{ACCESS_KEY}={ACCESS}\n{SECRET_KEY}={SECRET}\n"),
        );
        let (asked, cluster) = watched();
        let probe = probe(&bucket, cluster).await;
        assert!(
            matches!(probe.answer, Answer::Unreachable { .. }),
            "{probe:?}"
        );
        assert!(asked.load(Ordering::SeqCst), "the cluster is asked");
        assert_eq!(
            probe.from_cluster,
            Some(FromCluster::Failed {
                reason: "no registry".to_owned()
            })
        );
        assert!(
            matches!(probe.verdict(), BucketAnswer::Refused(why)
                if why.starts_with("could not be reached from this machine: ")
                && why.ends_with("; and the check from the cluster could not run: no registry")),
            "{:?}",
            probe.verdict()
        );
        holds_no_keys(&probe);

        let probe = super::probe(&bucket, skip()).await;
        assert!(
            matches!(probe.verdict(), BucketAnswer::Unknown(why) if why.ends_with("whether the cluster reaches it was not checked: the step preflight asks it")),
            "{:?}",
            probe.verdict()
        );
    }

    #[tokio::test]
    async fn an_endpoint_that_is_not_a_url_asks_neither() {
        let (_dir, bucket) = bucket(
            "rustfs.rustfs.svc:9000",
            &format!("{ACCESS_KEY}={ACCESS}\n{SECRET_KEY}={SECRET}\n"),
        );
        let (asked, cluster) = watched();
        let probe = probe(&bucket, cluster).await;
        assert!(!asked.load(Ordering::SeqCst), "the cluster is not asked");
        assert_eq!(probe.from_cluster, None);
        assert_eq!(
            probe.verdict(),
            BucketAnswer::Refused(
                "was not asked: the endpoint rustfs.rustfs.svc:9000 is not an http or https URL"
                    .to_owned()
            )
        );
    }

    /// A check from the cluster that cannot be made, and whether it was
    /// asked to be.
    fn watched() -> (Arc<AtomicBool>, Cluster<'static>) {
        let asked = Arc::new(AtomicBool::new(false));
        let seen = asked.clone();
        let cluster = Cluster::Ask(Box::pin(async move {
            seen.store(true, Ordering::SeqCst);
            Err("no registry".to_owned())
        }));
        (asked, cluster)
    }

    fn skip() -> Cluster<'static> {
        Cluster::Skip("the step preflight asks it".to_owned())
    }

    fn seen(answer: Answer, from_cluster: Option<FromCluster>) -> BucketProbe {
        BucketProbe {
            bucket: "http://rustfs.rustfs.svc:9000/snapshots".to_owned(),
            region: "us-east-1".to_owned(),
            answer,
            from_cluster,
        }
    }

    fn unreachable(reason: &str) -> Answer {
        Answer::Unreachable {
            reason: reason.to_owned(),
        }
    }

    fn asked(answer: Answer) -> Option<FromCluster> {
        Some(FromCluster::Asked { answer })
    }

    /// A store this machine cannot reach, with each answer from the
    /// cluster: the cluster's decides, and the finding says both.
    #[test]
    fn the_cluster_s_answer_decides_and_both_are_said() {
        let dns = || unreachable("dns error: no such host");
        for (probe, verdict) in [
            (
                seen(dns(), asked(Answer::Answered)),
                BucketAnswer::Answered {
                    from: "from the cluster, where Agent Substrate asks it; it could not be reached from this machine: dns error: no such host".to_owned(),
                },
            ),
            (
                seen(dns(), asked(unreachable("connection refused"))),
                BucketAnswer::Refused(
                    "could not be reached from the cluster: connection refused; and it could not be reached from this machine: dns error: no such host".to_owned(),
                ),
            ),
            (
                seen(dns(), asked(Answer::Refused { status: 403 })),
                BucketAnswer::Refused(
                    "refused the keys given from the cluster (HTTP 403); and it could not be reached from this machine: dns error: no such host".to_owned(),
                ),
            ),
            (
                seen(dns(), asked(Answer::Refused { status: 404 })),
                BucketAnswer::Refused(
                    "does not exist at that endpoint from the cluster (HTTP 404); and it could not be reached from this machine: dns error: no such host".to_owned(),
                ),
            ),
            (
                seen(dns(), asked(Answer::Refused { status: 400 })),
                BucketAnswer::Refused(
                    "answered HTTP 400 from the cluster: check the region, us-east-1; and it could not be reached from this machine: dns error: no such host".to_owned(),
                ),
            ),
            (
                seen(
                    dns(),
                    Some(FromCluster::Failed {
                        reason: "the nodes could not pull it".to_owned(),
                    }),
                ),
                BucketAnswer::Refused(
                    "could not be reached from this machine: dns error: no such host; and the check from the cluster could not run: the nodes could not pull it".to_owned(),
                ),
            ),
            (
                seen(
                    dns(),
                    Some(FromCluster::Skipped {
                        reason: "discover only reads".to_owned(),
                    }),
                ),
                BucketAnswer::Unknown(
                    "could not be reached from this machine: dns error: no such host; whether the cluster reaches it was not checked: discover only reads".to_owned(),
                ),
            ),
        ] {
            assert_eq!(probe.verdict(), verdict, "{probe:?}");
        }
    }

    /// Observations saved before preflight asked the cluster are judged as
    /// they were then, and so is a store this machine reaches.
    #[test]
    fn this_machine_s_answer_decides_when_the_cluster_was_not_asked() {
        assert_eq!(
            seen(Answer::Answered, None).verdict(),
            BucketAnswer::Answered {
                from: String::new()
            }
        );
        assert_eq!(
            seen(Answer::Refused { status: 403 }, None).verdict(),
            BucketAnswer::Refused("refused the keys given (HTTP 403)".to_owned())
        );
        assert_eq!(
            seen(unreachable("timed out"), None).verdict(),
            BucketAnswer::Refused("could not be reached: timed out".to_owned())
        );
        let saved: BucketProbe = serde_json::from_value(serde_json::json!({
            "bucket": "https://s3.example.net/snapshots",
            "region": "fsn1",
            "answer": { "result": "answered" },
        }))
        .expect("an older probe");
        assert_eq!(saved.from_cluster, None);
    }

    #[test]
    fn the_check_s_answer_fits_a_termination_message() {
        let long = "é".repeat(LONGEST_REASON);
        let Answer::Unreachable { reason } = shortened(unreachable(&long)) else {
            panic!("an unreachable answer");
        };
        assert!(
            reason.len() <= LONGEST_REASON + '…'.len_utf8(),
            "{}",
            reason.len()
        );
        assert!(reason.ends_with('…'));
        let json = serde_json::to_string(&shortened(unreachable(&long))).expect("json");
        assert!(json.len() < 4096, "{}", json.len());
        assert_eq!(shortened(Answer::Answered), Answer::Answered);
    }
}
