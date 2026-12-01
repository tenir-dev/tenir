// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Whether the S3-compatible bucket named for snapshots answers, from this
//! machine: a `HEAD` on the bucket, path-style, signed with AWS Signature
//! Version 4 and the keys from the person's file. Any S3-compatible store
//! answers it alike.
//!
//! The keys file is the one `tenir install --snapshot-keys` reads. The keys
//! go into the signature alone: no answer, reason or `Debug` holds them, and
//! a keys file that cannot be used is named by its path and line, never by
//! its text.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::snapshot_keys::Keys;

/// How long the bucket has to answer.
const LIMIT: Duration = Duration::from_secs(15);

/// The hash of an empty payload, which a `HEAD` sends.
const EMPTY_PAYLOAD: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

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
    pub answer: Answer,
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

impl BucketProbe {
    /// `Ok` when the bucket answered, else why not, as preflight's finding says it.
    pub fn answer(&self) -> Result<(), String> {
        match &self.answer {
            Answer::Answered => Ok(()),
            Answer::Refused { status: 403 } => Err("refused the keys given (HTTP 403)".to_owned()),
            Answer::Refused { status: 404 } => {
                Err("does not exist at that endpoint (HTTP 404)".to_owned())
            }
            Answer::Refused {
                status: status @ (301 | 307 | 400),
            } => Err(format!(
                "answered HTTP {status}: check the region, {}",
                self.region
            )),
            Answer::Refused { status } => Err(format!("answered HTTP {status}")),
            Answer::Unreachable { reason } => Err(format!("could not be reached: {reason}")),
            Answer::Unusable { reason } => Err(format!("was not asked: {reason}")),
        }
    }
}

/// Asks the bucket for a signed `HEAD`, from this machine.
pub async fn probe(bucket: &Bucket) -> BucketProbe {
    let endpoint = bucket.endpoint.trim_end_matches('/');
    let answer = match Keys::read(&bucket.keys) {
        Err(e) => Answer::Unusable {
            reason: format!("{e:#}"),
        },
        Ok(keys) => head(endpoint, &bucket.bucket, &bucket.region, &keys).await,
    };
    BucketProbe {
        bucket: format!("{endpoint}/{}", bucket.bucket),
        region: bucket.region.clone(),
        answer,
    }
}

async fn head(endpoint: &str, name: &str, region: &str, keys: &Keys) -> Answer {
    let url = match reqwest::Url::parse(&format!("{endpoint}/{name}")) {
        Ok(url) if matches!(url.scheme(), "http" | "https") && url.host_str().is_some() => url,
        _ => {
            return Answer::Unusable {
                reason: format!("the endpoint {endpoint} is not an http or https URL"),
            };
        }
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
            probe.answer()
        );
        for key in [ACCESS, SECRET, "WRONG-SECRET"] {
            assert!(!shown.contains(key), "{shown}");
        }
    }

    #[tokio::test]
    async fn a_bucket_that_answers_the_keys() {
        let server = store().await;
        let (_dir, bucket) = bucket(
            &server.uri(),
            &format!("{ACCESS_KEY}={ACCESS}\n{SECRET_KEY}={SECRET}\n"),
        );
        let probe = probe(&bucket).await;
        assert_eq!(probe.answer, Answer::Answered);
        assert_eq!(probe.bucket, format!("{}/snapshots", server.uri()));
        assert_eq!(probe.answer(), Ok(()));
        holds_no_keys(&probe);
    }

    #[tokio::test]
    async fn a_bucket_that_refuses_the_keys() {
        let server = store().await;
        let (_dir, bucket) = bucket(
            &server.uri(),
            &format!("{ACCESS_KEY}={ACCESS}\n{SECRET_KEY}=WRONG-SECRET\n"),
        );
        let probe = probe(&bucket).await;
        assert_eq!(probe.answer, Answer::Refused { status: 403 });
        assert_eq!(
            probe.answer(),
            Err("refused the keys given (HTTP 403)".to_owned())
        );
        holds_no_keys(&probe);
    }

    #[tokio::test]
    async fn a_keys_file_that_cannot_be_used_asks_nothing() {
        let server = store().await;
        let (_dir, bucket) = bucket(&server.uri(), &format!("{ACCESS_KEY}={ACCESS}\n"));
        let probe = probe(&bucket).await;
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
        holds_no_keys(&probe);
    }

    #[tokio::test]
    async fn a_store_that_does_not_answer_is_unreachable() {
        let (_dir, bucket) = bucket(
            "http://127.0.0.1:9",
            &format!("{ACCESS_KEY}={ACCESS}\n{SECRET_KEY}={SECRET}\n"),
        );
        let probe = probe(&bucket).await;
        assert!(
            matches!(probe.answer, Answer::Unreachable { .. }),
            "{probe:?}"
        );
        holds_no_keys(&probe);
    }
}
