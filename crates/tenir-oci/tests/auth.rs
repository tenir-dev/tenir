// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Credentials from a file, against a stand-in of a registry that answers
//! only requests signed with them: the probe pulls and pushes with a token
//! file or a Docker configuration, and a configuration that leaves the
//! registry to a credential helper is refused without a signed request.

use std::io::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use tenir_oci::registry::{Access, CredentialSource, Credentials, Probe, probe};
use wiremock::matchers::{header, method, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const USER: &str = "robot";
const TOKEN: &str = "stand-in-token-never-shown-0123456789";

fn signed() -> String {
    format!("Basic {}", STANDARD.encode(format!("{USER}:{TOKEN}")))
}

/// A registry that asks every request for Basic credentials, and serves
/// the signed ones: pulls find no image, and pushes are taken.
async fn stand_in() -> MockServer {
    let server = MockServer::start().await;
    let auth = signed();
    Mock::given(method("GET"))
        .and(path_regex("^/v2/$"))
        .and(header("authorization", auth.as_str()))
        .respond_with(ResponseTemplate::new(200))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(path_regex("/manifests/"))
        .and(method("HEAD"))
        .and(header("authorization", auth.as_str()))
        .respond_with(ResponseTemplate::new(404))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(path_regex("/manifests/"))
        .and(method("GET"))
        .and(header("authorization", auth.as_str()))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "errors": [{ "code": "MANIFEST_UNKNOWN", "message": "not here" }],
        })))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(path_regex("/blobs/"))
        .and(method("HEAD"))
        .and(header("authorization", auth.as_str()))
        .respond_with(ResponseTemplate::new(404))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(path_regex("/blobs/uploads/$"))
        .and(method("POST"))
        .and(header("authorization", auth.as_str()))
        .respond_with(
            ResponseTemplate::new(202)
                .insert_header("Location", "/v2/acme/tenir-probe/blobs/uploads/u1"),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    // A chunked upload sends its pieces first, then ends with a PUT.
    Mock::given(path_regex("/blobs/uploads/u1"))
        .and(method("PATCH"))
        .and(header("authorization", auth.as_str()))
        .respond_with(
            ResponseTemplate::new(202)
                .insert_header("Location", "/v2/acme/tenir-probe/blobs/uploads/u1")
                .insert_header("Range", "0-0"),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(path_regex("/blobs/uploads/u1"))
        .and(method("PUT"))
        .and(header("authorization", auth.as_str()))
        .respond_with(
            ResponseTemplate::new(201)
                .insert_header("Location", "/v2/acme/tenir-probe/blobs/sha256:0"),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(path_regex("/manifests/"))
        .and(method("PUT"))
        .and(header("authorization", auth.as_str()))
        .respond_with(
            ResponseTemplate::new(201)
                .insert_header("Location", "/v2/acme/tenir-probe/manifests/sha256:1"),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(wiremock::matchers::any())
        .respond_with(
            ResponseTemplate::new(401)
                .insert_header("WWW-Authenticate", r#"Basic realm="stand-in""#)
                .set_body_json(serde_json::json!({
                    "errors": [{ "code": "UNAUTHORIZED", "message": "authentication required" }],
                })),
        )
        .with_priority(10)
        .mount(&server)
        .await;
    server
}

fn file(text: &str) -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().expect("temp file");
    file.write_all(text.as_bytes()).expect("write");
    file
}

fn host(server: &MockServer) -> String {
    format!("localhost:{}", server.address().port())
}

fn signed_requests(requests: &[Request]) -> usize {
    requests
        .iter()
        .filter(|r| r.headers.get("authorization").is_some())
        .count()
}

#[tokio::test]
async fn a_token_file_pushes_and_pulls_and_anyone_is_refused() {
    let server = stand_in().await;
    let host = host(&server);
    let token = file(&format!("{USER}:{TOKEN}\n"));
    let report = probe(&Probe {
        repository: format!("{host}/acme"),
        image: None,
        push: true,
        credentials: CredentialSource::Registry {
            path: token.path().to_owned(),
            host: host.clone(),
        },
    })
    .await
    .expect("probed");
    assert_eq!(report.credentials, Credentials::UsernameAndPassword);
    assert_eq!(report.pull, Some(Access::Missing), "{report:?}");
    assert!(
        matches!(report.push, Some(Access::Allowed { .. })),
        "{report:?}"
    );
    assert!(
        matches!(report.anonymous_pull, Access::Denied { .. }),
        "{report:?}"
    );
    // Nothing the probe reports holds the token.
    let shown = serde_json::to_string(&report).expect("JSON");
    assert!(!shown.contains(TOKEN), "{shown}");
}

#[tokio::test]
async fn a_docker_configuration_with_auths_pushes_too() {
    let server = stand_in().await;
    let host = host(&server);
    let config = file(
        &serde_json::json!({ "auths": { host.as_str(): { "auth": STANDARD.encode(format!("{USER}:{TOKEN}")) } } })
            .to_string(),
    );
    let report = probe(&Probe {
        repository: format!("{host}/acme"),
        image: None,
        push: true,
        credentials: CredentialSource::File(config.path().to_owned()),
    })
    .await
    .expect("probed");
    assert!(
        matches!(report.push, Some(Access::Allowed { .. })),
        "{report:?}"
    );
}

#[tokio::test]
async fn a_configuration_left_to_a_helper_is_refused_and_signs_nothing() {
    let server = stand_in().await;
    let host = host(&server);
    let config = file(
        &serde_json::json!({ "auths": { host.as_str(): {} }, "credsStore": "desktop" }).to_string(),
    );
    let report = probe(&Probe {
        repository: format!("{host}/acme"),
        image: None,
        push: true,
        credentials: CredentialSource::File(config.path().to_owned()),
    })
    .await
    .expect("probed");
    let Credentials::Unusable { reason } = &report.credentials else {
        panic!("{report:?}");
    };
    assert!(reason.contains("docker-credential-desktop"), "{reason}");
    assert!(
        reason.contains("reads no helper and no keychain"),
        "{reason}"
    );
    assert!(
        matches!(report.push, Some(Access::Denied { .. })),
        "{report:?}"
    );
    let requests = server.received_requests().await.expect("recorded");
    assert_eq!(signed_requests(&requests), 0);
}
