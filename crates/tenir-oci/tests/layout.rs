// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The copy from an OCI image layout on disk, against a stand-in of a
//! registry that answers only requests signed with the person's token: the
//! image arrives by its digest, blob by blob, each checked; a blob that is
//! not its digest is refused before the registry commits it; and a
//! configuration that leaves the registry to a credential helper signs
//! nothing, since no helper is asked.

mod support;

use std::io::Write as _;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::json;
use sha2::{Digest, Sha256};
use support::{ANYTHING, Served};
use tenir_oci::copy::{Copied, CopyError, ImageCopy, copy_from_layout};
use tenir_oci::layout::{Layouts, REF_NAME};
use tenir_oci::registry::CredentialSource;
use wiremock::matchers::{header, method, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const USER: &str = "robot";
const TOKEN: &str = "stand-in-token-never-shown-0123456789";
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";

fn sha256(bytes: &[u8]) -> String {
    let hex: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

/// A registry that asks every request for Basic credentials and takes the
/// signed pushes; it holds nothing, so the whole image is copied.
async fn stand_in() -> MockServer {
    let server = MockServer::start().await;
    let auth = format!("Basic {}", STANDARD.encode(format!("{USER}:{TOKEN}")));
    let signed = |m: wiremock::MockBuilder| m.and(header("authorization", auth.as_str()));
    let mounts = [
        signed(Mock::given(method("GET")).and(path_regex("^/v2/$")))
            .respond_with(ResponseTemplate::new(200)),
        signed(Mock::given(method("HEAD"))).respond_with(ResponseTemplate::new(404)),
        signed(Mock::given(method("GET")).and(path_regex("/manifests/"))).respond_with(
            ResponseTemplate::new(404).set_body_json(json!({
                "errors": [{ "code": "MANIFEST_UNKNOWN", "message": "not here" }],
            })),
        ),
        signed(Mock::given(method("POST")).and(path_regex("/blobs/uploads/$"))).respond_with(
            ResponseTemplate::new(202).insert_header("Location", "/v2/acme/app/blobs/uploads/u1"),
        ),
        signed(Mock::given(method("PUT")).and(path_regex("/blobs/uploads/u1"))).respond_with(
            ResponseTemplate::new(201).insert_header("Location", "/v2/acme/app/blobs/sha256:0"),
        ),
        signed(Mock::given(method("PUT")).and(path_regex("/manifests/"))).respond_with(
            ResponseTemplate::new(201).insert_header("Location", "/v2/acme/app/manifests/sha256:1"),
        ),
    ];
    for mock in mounts {
        mock.with_priority(1).mount(&server).await;
    }
    Mock::given(wiremock::matchers::any())
        .respond_with(
            ResponseTemplate::new(401)
                .insert_header("WWW-Authenticate", r#"Basic realm="stand-in""#)
                .set_body_json(json!({
                    "errors": [{ "code": "UNAUTHORIZED", "message": "authentication required" }],
                })),
        )
        .with_priority(10)
        .mount(&server)
        .await;
    server
}

fn host(server: &MockServer) -> String {
    format!("localhost:{}", server.address().port())
}

fn file(text: &str) -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().expect("temp file");
    file.write_all(text.as_bytes()).expect("write");
    file
}

fn blob(layout: &Path, bytes: &[u8]) -> String {
    let digest = sha256(bytes);
    std::fs::write(layout.join("blobs/sha256").join(&digest[7..]), bytes).expect("blob");
    digest
}

/// A layout of one image, a config and a layer, named by OCI's annotation:
/// its manifest's digest, the layer's digest, and the layer's bytes.
fn image_layout(layout: &Path) -> (String, String, Vec<u8>) {
    std::fs::create_dir_all(layout.join("blobs/sha256")).expect("blobs");
    std::fs::write(
        layout.join("oci-layout"),
        r#"{"imageLayoutVersion":"1.0.0"}"#,
    )
    .expect("oci-layout");
    let config =
        br#"{"architecture":"amd64","os":"linux","rootfs":{"type":"layers","diff_ids":[]}}"#;
    let layer: Vec<u8> = (0..9_000u32).map(|i| (i % 251) as u8).collect();
    let config_digest = blob(layout, config);
    let layer_digest = blob(layout, &layer);
    let manifest = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_MANIFEST,
        "config": { "mediaType": "application/vnd.oci.image.config.v1+json", "digest": config_digest, "size": config.len() },
        "layers": [{ "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": layer_digest, "size": layer.len() }],
    }))
    .expect("manifest");
    let manifest_digest = blob(layout, &manifest);
    std::fs::write(
        layout.join("index.json"),
        json!({ "schemaVersion": 2, "manifests": [{
            "mediaType": OCI_MANIFEST, "digest": manifest_digest, "size": manifest.len(),
            "annotations": { REF_NAME: "ghcr.io/tenir-dev/tenir-packs/app:1.0" },
        }]})
        .to_string(),
    )
    .expect("index.json");
    (manifest_digest, layer_digest, layer)
}

async fn copied(
    server: &MockServer,
    layout: &Path,
    credentials: &CredentialSource,
) -> Result<Copied, CopyError> {
    let layouts = Layouts::open(layout).expect("the layout");
    let found = layouts
        .find("ghcr.io/tenir-dev/tenir-packs/app:1.0")
        .expect("named by its annotation");
    let image = format!("ghcr.io/tenir-dev/tenir-packs/app:1.0@{}", found.digest);
    copy_from_layout(
        &ImageCopy {
            image: &image,
            to: &format!("{}/acme/app", host(server)),
            tag: None,
            credentials,
            endpoints: &[],
            jobs: 1,
        },
        &found.layout,
    )
    .await
}

async fn requests(server: &MockServer) -> Vec<Request> {
    server.received_requests().await.expect("recorded")
}

/// Each blob the registry committed, by the digest its upload ended with,
/// and the bytes its one request carried.
fn committed(requests: &[Request]) -> Vec<(String, Vec<u8>)> {
    let mut done = Vec::new();
    let mut body = Vec::new();
    for request in requests {
        match request.method.as_str() {
            "POST" => body.clear(),
            "PUT" if request.url.path().contains("/blobs/uploads/") => {
                body.extend_from_slice(&request.body);
                let digest = request
                    .url
                    .query_pairs()
                    .find(|(k, _)| k == "digest")
                    .map(|(_, v)| v.into_owned())
                    .expect("an upload ends with its digest");
                done.push((digest, std::mem::take(&mut body)));
            }
            _ => {}
        }
    }
    done
}

#[tokio::test]
async fn a_layout_is_pushed_by_digest_with_the_token_file_alone() {
    let server = stand_in().await;
    let dir = tempfile::tempdir().expect("temp dir");
    let (manifest, layer, bytes) = image_layout(dir.path());
    let token = file(&format!("{USER}:{TOKEN}\n"));
    let credentials = CredentialSource::Registry {
        path: token.path().to_path_buf(),
        host: host(&server),
    };
    let done = copied(&server, dir.path(), &credentials)
        .await
        .expect("copied");
    assert_eq!(done.digest, manifest);
    assert_eq!(done.to, format!("{}/acme/app@{manifest}", host(&server)));
    assert_eq!((done.blobs, done.copied, done.manifests), (2, 2, 1));
    let requests = requests(&server).await;
    let blobs = committed(&requests);
    assert_eq!(blobs.len(), 2, "{blobs:?}");
    for (digest, body) in &blobs {
        assert_eq!(&sha256(body), digest, "each blob is its digest");
    }
    assert!(blobs.iter().any(|(d, b)| *d == layer && *b == bytes));
    let manifests: Vec<String> = requests
        .iter()
        .filter(|r| r.method.as_str() == "PUT" && r.url.path().contains("/manifests/"))
        .map(|r| r.url.path().to_owned())
        .collect();
    assert_eq!(
        manifests,
        vec![format!("/v2/acme/app/manifests/{manifest}")]
    );
    assert!(
        requests
            .iter()
            .filter(|r| r.method.as_str() != "GET" && r.method.as_str() != "HEAD")
            .all(|r| r.headers.get("authorization").is_some()),
        "every write is signed with the token"
    );
}

#[tokio::test]
async fn a_layout_goes_to_a_registry_that_takes_one_request_a_blob() {
    let served = Served::asking_and_taking(USER, TOKEN, ANYTHING).await;
    let dir = tempfile::tempdir().expect("temp dir");
    let (manifest, layer, bytes) = image_layout(dir.path());
    let token = file(&format!("{USER}:{TOKEN}\n"));
    let credentials = CredentialSource::Registry {
        path: token.path().to_path_buf(),
        host: host(&served.server),
    };
    let done = copied(&served.server, dir.path(), &credentials)
        .await
        .expect("copied");
    assert_eq!(done.digest, manifest);
    assert_eq!(served.holds().blobs[&layer], bytes);
    let writes = served.writes().await;
    assert!(writes.iter().all(|w| !w.starts_with("PATCH")), "{writes:?}");
}

#[tokio::test]
async fn a_blob_that_is_not_its_digest_is_refused_before_it_is_committed() {
    let server = stand_in().await;
    let dir = tempfile::tempdir().expect("temp dir");
    let (_, layer, mut bytes) = image_layout(dir.path());
    bytes[100] ^= 0xff;
    std::fs::write(dir.path().join("blobs/sha256").join(&layer[7..]), &bytes).expect("tamper");
    let token = file(&format!("{USER}:{TOKEN}\n"));
    let credentials = CredentialSource::Registry {
        path: token.path().to_path_buf(),
        host: host(&server),
    };
    let error = copied(&server, dir.path(), &credentials)
        .await
        .expect_err("refused");
    assert!(
        matches!(&error, CopyError::Digest { wanted, found, .. } if *wanted == layer && *found == sha256(&bytes)),
        "{error}"
    );
    let requests = requests(&server).await;
    assert!(
        committed(&requests).iter().all(|(d, _)| *d != layer),
        "the tampered blob is never committed"
    );
    assert!(
        !requests
            .iter()
            .any(|r| r.method.as_str() == "PUT" && r.url.path().contains("/manifests/")),
        "no manifest is written"
    );
}

#[tokio::test]
async fn a_configuration_left_to_a_helper_asks_no_helper_and_no_registry() {
    let server = stand_in().await;
    let dir = tempfile::tempdir().expect("temp dir");
    image_layout(dir.path());
    let config = file(
        &json!({
            "credsStore": "osxkeychain",
            "credHelpers": { host(&server): "tenir-test-never-run" },
            "auths": {},
        })
        .to_string(),
    );
    let error = copied(
        &server,
        dir.path(),
        &CredentialSource::File(config.path().to_path_buf()),
    )
    .await
    .expect_err("refused without credentials");
    assert!(matches!(error, CopyError::SignIn { .. }), "{error}");
    assert!(
        error
            .to_string()
            .contains("reads no helper and no keychain"),
        "{error}"
    );
    let requests = requests(&server).await;
    assert!(
        requests.is_empty(),
        "nothing is asked without it: {requests:?}"
    );
}
