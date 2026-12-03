// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A registry in this process, which takes pushes and serves what it holds,
//! to anyone or to one set of credentials alone. Like a real one, it refuses
//! a blob that is not its digest and a manifest whose blobs it lacks.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use sha2::Digest as _;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

pub fn sha256(bytes: &[u8]) -> String {
    let hex: String = sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

#[derive(Default)]
pub struct Holds {
    pub blobs: BTreeMap<String, Vec<u8>>,
    /// By repository and tag or digest: the media type and the bytes.
    pub manifests: BTreeMap<(String, String), (String, Vec<u8>)>,
    uploads: BTreeMap<String, Vec<u8>>,
}

impl Holds {
    /// The manifest at `repository:reference`, as JSON, and its digest.
    pub fn manifest(&self, repository: &str, reference: &str) -> (Value, String) {
        let (_, bytes) = &self.manifests[&(repository.to_owned(), reference.to_owned())];
        (serde_json::from_slice(bytes).expect("JSON"), sha256(bytes))
    }

    pub fn put_manifest(&mut self, repository: &str, media_type: &str, bytes: &[u8]) -> String {
        let digest = sha256(bytes);
        self.manifests.insert(
            (repository.to_owned(), digest.clone()),
            (media_type.to_owned(), bytes.to_vec()),
        );
        digest
    }

    pub fn put_blob(&mut self, bytes: &[u8]) -> String {
        let digest = sha256(bytes);
        self.blobs.insert(digest.clone(), bytes.to_vec());
        digest
    }
}

/// What the registry takes of an upload.
#[derive(Clone, Copy)]
pub struct Takes {
    /// The largest body of one request; a larger one is answered 413.
    pub most: usize,
    /// Changes a byte of every upload's end, as it arrives.
    pub spoils: bool,
}

/// What the registry takes of an upload, as Google Artifact Registry does: a
/// blob in one `PUT` after a `POST`, and nothing in pieces. It opens an
/// upload at another path and answers 405 to a `PATCH`, wherever it is sent.
pub const ANYTHING: Takes = Takes {
    most: usize::MAX,
    spoils: false,
};

#[derive(Clone)]
pub struct Registry {
    pub holds: Arc<Mutex<Holds>>,
    /// The `Authorization` every request must carry, when there is one.
    asks: Option<String>,
    takes: Takes,
}

/// A registry and the server it answers on.
pub struct Served {
    pub registry: Registry,
    pub server: MockServer,
}

impl Served {
    /// A registry that answers anyone.
    pub async fn open() -> Self {
        Self::start(None, ANYTHING).await
    }

    /// A registry that answers anyone and takes uploads as `takes` says.
    pub async fn taking(takes: Takes) -> Self {
        Self::start(None, takes).await
    }

    /// A registry that answers only these credentials.
    pub async fn asking(user: &str, token: &str) -> Self {
        Self::asking_and_taking(user, token, ANYTHING).await
    }

    pub async fn asking_and_taking(user: &str, token: &str, takes: Takes) -> Self {
        let signed = STANDARD.encode(format!("{user}:{token}"));
        Self::start(Some(format!("Basic {signed}")), takes).await
    }

    async fn start(asks: Option<String>, takes: Takes) -> Self {
        let registry = Registry {
            holds: Arc::default(),
            asks,
            takes,
        };
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(registry.clone())
            .mount(&server)
            .await;
        Self { registry, server }
    }

    pub fn host(&self) -> String {
        format!("localhost:{}", self.server.address().port())
    }

    pub fn holds(&self) -> MutexGuard<'_, Holds> {
        self.registry.holds.lock().expect("the registry")
    }

    /// The requests that write.
    pub async fn writes(&self) -> Vec<String> {
        self.requests()
            .await
            .iter()
            .filter(|r| !matches!(r.method.as_str(), "GET" | "HEAD"))
            .map(|r| format!("{} {}", r.method, r.url.path()))
            .collect()
    }

    pub async fn requests(&self) -> Vec<Request> {
        self.server.received_requests().await.expect("recorded")
    }
}

fn error(status: u16, code: &str) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .set_body_json(json!({ "errors": [{ "code": code, "message": code }] }))
}

impl Respond for Registry {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        if let Some(asks) = &self.asks
            && request
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                != Some(asks)
        {
            return error(401, "UNAUTHORIZED")
                .insert_header("WWW-Authenticate", r#"Basic realm="stand-in""#);
        }
        let path = request.url.path();
        let digest = request
            .url
            .query_pairs()
            .find(|(name, _)| name == "digest")
            .map(|(_, value)| value.into_owned());
        let mut holds = self.holds.lock().expect("the registry");
        let write = !matches!(request.method.as_str(), "GET" | "HEAD");
        if write && request.body.len() > self.takes.most {
            return error(413, "TOO_LARGE");
        }
        if let Some(rest) = path.strip_prefix("/artifacts-uploads/") {
            return artifact_upload(&mut holds, rest, digest, request, self.takes.spoils);
        }
        let Some(path) = path.strip_prefix("/v2/") else {
            return error(404, "NOT_FOUND");
        };
        let verb = request.method.as_str();
        if path.is_empty() {
            return ResponseTemplate::new(200).set_body_json(json!({}));
        }
        if let Some((repository, reference)) = path.split_once("/manifests/") {
            return manifest(&mut holds, verb, repository, reference, request);
        }
        let Some((repository, rest)) = path.split_once("/blobs/") else {
            return error(404, "NOT_FOUND");
        };
        match (verb, rest.strip_prefix("uploads/")) {
            ("GET" | "HEAD", None) => match holds.blobs.get(rest) {
                Some(bytes) => ResponseTemplate::new(200)
                    .insert_header("Docker-Content-Digest", rest)
                    .set_body_raw(bytes.clone(), "application/octet-stream"),
                None => error(404, "BLOB_UNKNOWN"),
            },
            ("POST", Some("")) => {
                let id = format!("u{}", holds.uploads.len());
                holds.uploads.insert(id.clone(), Vec::new());
                let at = format!("/artifacts-uploads/{id}/{repository}");
                ResponseTemplate::new(202).insert_header("Location", at.as_str())
            }
            (_, Some(_)) => ResponseTemplate::new(405).set_body_string("method not allowed"),
            _ => error(404, "NOT_FOUND"),
        }
    }
}

/// An upload as Google Artifact Registry opens it: `<id>/<repository>`.
fn artifact_upload(
    holds: &mut Holds,
    rest: &str,
    digest: Option<String>,
    request: &Request,
    spoils: bool,
) -> ResponseTemplate {
    let (id, repository) = rest.split_once('/').expect("an upload");
    if !holds.uploads.contains_key(id) {
        return error(404, "BLOB_UPLOAD_UNKNOWN");
    }
    let mut body = request.body.clone();
    if spoils && let Some(last) = body.last_mut() {
        *last ^= 0xff;
    }
    match request.method.as_str() {
        "PUT" if digest == Some(sha256(&body)) => {
            let digest = holds.put_blob(&body);
            ResponseTemplate::new(201).insert_header(
                "Location",
                format!("/v2/{repository}/blobs/{digest}").as_str(),
            )
        }
        "PUT" => error(400, "DIGEST_INVALID"),
        _ => error(405, "UNSUPPORTED"),
    }
}

fn manifest(
    holds: &mut Holds,
    verb: &str,
    repository: &str,
    reference: &str,
    request: &Request,
) -> ResponseTemplate {
    let key = (repository.to_owned(), reference.to_owned());
    match verb {
        "GET" | "HEAD" => match holds.manifests.get(&key) {
            Some((media_type, bytes)) => ResponseTemplate::new(200)
                .insert_header("Docker-Content-Digest", sha256(bytes).as_str())
                .set_body_raw(bytes.clone(), media_type),
            None => error(404, "MANIFEST_UNKNOWN"),
        },
        "PUT" => {
            let digest = sha256(&request.body);
            if reference.starts_with("sha256:") && reference != digest {
                return error(400, "DIGEST_INVALID");
            }
            let document: Value = serde_json::from_slice(&request.body).expect("a manifest");
            let blobs = std::iter::once(&document["config"])
                .chain(document["layers"].as_array().into_iter().flatten());
            for blob in blobs {
                let held = holds
                    .blobs
                    .contains_key(blob["digest"].as_str().unwrap_or_default());
                if !held {
                    return error(400, "MANIFEST_BLOB_UNKNOWN");
                }
            }
            let media_type = request.headers["content-type"]
                .to_str()
                .expect("a media type")
                .to_owned();
            holds
                .manifests
                .insert(key, (media_type, request.body.clone()));
            ResponseTemplate::new(201)
                .insert_header(
                    "Location",
                    format!("/v2/{repository}/manifests/{digest}").as_str(),
                )
                .insert_header("Docker-Content-Digest", digest.as_str())
        }
        _ => error(405, "UNSUPPORTED"),
    }
}
