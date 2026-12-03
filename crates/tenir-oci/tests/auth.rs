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

/// Asks for an image at `host` in each way Tenir reads a registry, and gives
/// what each said.
async fn every_read(host: &str, credentials: &CredentialSource) -> Vec<String> {
    let image = format!("{host}/acme/agent@sha256:{}", "a".repeat(64));
    let to = format!("{host}/acme/copy");
    let mut said = Vec::new();
    said.push(
        tenir_oci::inspect(&image, "arm64", credentials, &[])
            .await
            .expect_err("inspect")
            .to_string(),
    );
    said.push(
        tenir_oci::check::check(&tenir_oci::check::Check {
            wrapped: &image,
            original: &image,
            runner: &image,
            architecture: "arm64",
            credentials,
            endpoints: &[],
        })
        .await
        .expect_err("check")
        .to_string(),
    );
    said.push(
        tenir_oci::copy::copy(&tenir_oci::copy::ImageCopy {
            image: &image,
            to: &to,
            tag: None,
            credentials,
            endpoints: &[],
            jobs: 1,
        })
        .await
        .expect_err("copy")
        .to_string(),
    );
    said.push(
        tenir_oci::releases::versions(&to, credentials, None)
            .await
            .expect_err("versions"),
    );
    said
}

#[cfg(unix)]
#[tokio::test]
async fn a_file_that_cannot_be_read_is_never_a_read_as_anyone() {
    use std::os::unix::fs::PermissionsExt as _;

    let server = stand_in().await;
    let host = host(&server);
    let config = file(
        &serde_json::json!({ "auths": { host.as_str(): { "auth": STANDARD.encode(format!("{USER}:{TOKEN}")) } } })
            .to_string(),
    );
    std::fs::set_permissions(config.path(), std::fs::Permissions::from_mode(0o000)).expect("mode");
    if std::fs::read(config.path()).is_ok() {
        eprintln!("not run: this user reads a file of mode 000, as root does");
        return;
    }
    for credentials in [
        CredentialSource::File(config.path().to_owned()),
        CredentialSource::FileWhenThere(config.path().to_owned()),
        CredentialSource::Registry {
            path: config.path().to_owned(),
            host: host.clone(),
        },
    ] {
        for said in every_read(&host, &credentials).await {
            let wanted = format!(
                "the sign-in for {host} cannot be used, so the registry was not asked: {} cannot be read: permission denied",
                config.path().display()
            );
            assert!(said.ends_with(&wanted), "{said}");
            assert_eq!(said.lines().count(), 1, "{said}");
        }
    }
    let requests = server.received_requests().await.expect("recorded");
    assert!(requests.is_empty(), "{requests:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_file_in_a_folder_that_cannot_be_entered_is_not_a_missing_file() {
    use std::os::unix::fs::PermissionsExt as _;

    let server = stand_in().await;
    let host = host(&server);
    let dir = tempfile::tempdir().expect("folder");
    let path = dir.path().join("config.json");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o000)).expect("mode");
    if std::fs::read_dir(dir.path()).is_ok() {
        eprintln!("not run: this user enters a folder of mode 000, as root does");
        return;
    }
    let said = every_read(&host, &CredentialSource::FileWhenThere(path)).await;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("mode");
    for said in said {
        assert!(said.contains("cannot be read: permission denied"), "{said}");
    }
    let requests = server.received_requests().await.expect("recorded");
    assert!(requests.is_empty(), "{requests:?}");
}

#[tokio::test]
async fn an_entry_tenir_cannot_use_is_never_a_read_as_anyone() {
    let server = stand_in().await;
    let host = host(&server);
    for (entry, more) in [
        (serde_json::json!({}), serde_json::json!({})),
        (
            serde_json::json!({ "auth": "bm90LWEtcGFpcg==" }),
            serde_json::json!({}),
        ),
        (
            serde_json::json!({}),
            serde_json::json!({ "credsStore": "desktop" }),
        ),
    ] {
        let mut text = serde_json::json!({ "auths": { host.as_str(): entry } });
        for (key, value) in more.as_object().expect("object") {
            text[key] = value.clone();
        }
        let config = file(&text.to_string());
        for said in every_read(&host, &CredentialSource::File(config.path().to_owned())).await {
            assert!(
                said.contains(&format!("the sign-in for {host} cannot be used")),
                "{said}"
            );
            assert!(!said.contains("bm90LWEtcGFpcg"), "{said}");
        }
    }
    let requests = server.received_requests().await.expect("recorded");
    assert!(requests.is_empty(), "{requests:?}");
}

/// A file that another source stands in for while it is missing: it counts
/// from the read after it comes.
#[tokio::test]
async fn a_file_that_comes_later_counts_from_then_on() {
    let server = stand_in().await;
    let host = host(&server);
    let dir = tempfile::tempdir().expect("folder");
    let path = dir.path().join("config.json");
    let source = CredentialSource::FileElse {
        path: path.clone(),
        otherwise: Box::new(CredentialSource::None),
    };
    every_read(&host, &source).await;
    let before = server.received_requests().await.expect("recorded");
    assert!(!before.is_empty());
    assert_eq!(signed_requests(&before), 0, "as anyone while it is missing");
    std::fs::write(
        &path,
        serde_json::json!({ "auths": { host.as_str(): { "auth": STANDARD.encode(format!("{USER}:{TOKEN}")) } } })
            .to_string(),
    )
    .expect("the file comes");
    every_read(&host, &source).await;
    let after = server.received_requests().await.expect("recorded");
    assert!(signed_requests(&after) > 0, "{after:?}");
}

/// A file that says nothing of a registry leaves it to be read as anyone:
/// another registry's entry, Docker's own store with no sign-in there, and
/// a file that may be missing and is.
#[tokio::test]
async fn a_registry_no_file_names_is_read_as_anyone() {
    let server = stand_in().await;
    let host = host(&server);
    let other = file(r#"{"auths":{"other.example.net":{}},"credsStore":"desktop"}"#);
    for credentials in [
        CredentialSource::File(other.path().to_owned()),
        CredentialSource::FileWhenThere("/nowhere/at/all/config.json".into()),
    ] {
        let before = server.received_requests().await.expect("recorded").len();
        for said in every_read(&host, &credentials).await {
            assert!(!said.contains("cannot be used"), "{said}");
        }
        let after = server.received_requests().await.expect("recorded");
        assert!(after.len() >= before + 4, "{after:?}");
        assert_eq!(signed_requests(&after), 0);
    }
}
