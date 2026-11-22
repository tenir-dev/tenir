// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir login` against a mock of GitHub's endpoints: the device flow, a
//! renewal, an expired code, and `tenir logout`.

use std::os::unix::fs::PermissionsExt as _;
use std::process::{Command, Output};

use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn tenir(home: &TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tenir"))
        .args(args)
        .env("TENIR_HOME", home.path())
        .env_remove("TENIR_GITHUB_CLIENT_ID")
        .output()
        .expect("tenir runs")
}

async fn github() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login/device/code"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "device_code": "device-1", "user_code": "ABCD-1234",
            "verification_uri": "https://github.com/login/device", "expires_in": 900, "interval": 0,
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "login": "alice" })))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn a_person_signs_in_through_the_device_flow_and_out_again() {
    let server = github().await;
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .and(body_string_contains("device_code=device-1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "error": "authorization_pending" })),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .and(body_string_contains("device_code=device-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "user-token-dummy", "refresh_token": "refresh-token-dummy",
            "expires_in": 28800, "token_type": "bearer",
        })))
        .mount(&server)
        .await;
    let home = TempDir::new().unwrap();
    let uri = server.uri();
    let out = tenir(
        &home,
        &[
            "login",
            "--client-id",
            "Iv1.dummy",
            "--github",
            &uri,
            "--api",
            &uri,
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}{}",
        stdout,
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("Open https://github.com/login/device and enter ABCD-1234."),
        "{stdout}"
    );
    assert!(stdout.contains("Signed in as alice."), "{stdout}");
    let saved = home.path().join("login.json");
    let mode = std::fs::metadata(&saved).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "readable by its owner alone");
    let text = std::fs::read_to_string(&saved).unwrap();
    assert!(text.contains("\"login\": \"alice\""), "{text}");
    let who = tenir(&home, &["whoami"]);
    assert!(String::from_utf8_lossy(&who.stdout).contains("Signed in as alice."));
    assert!(tenir(&home, &["logout"]).status.success());
    assert!(!saved.exists());
    let who = tenir(&home, &["whoami"]);
    assert!(!who.status.success());
    assert!(String::from_utf8_lossy(&who.stderr).contains("run tenir login"));
}

#[tokio::test]
async fn an_expired_token_is_renewed_with_its_refresh_token() {
    let server = github().await;
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains("refresh_token=refresh-token-dummy"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "renewed-token-dummy", "refresh_token": "refresh-token-dummy-2",
            "expires_in": 28800,
        })))
        .expect(1)
        .mount(&server)
        .await;
    let home = TempDir::new().unwrap();
    std::fs::write(
        home.path().join("login.json"),
        json!({ "login": "alice", "clientId": "Iv1.dummy", "github": server.uri(),
                "token": "old-token-dummy", "refreshToken": "refresh-token-dummy", "expiresAt": 1 })
        .to_string(),
    )
    .unwrap();
    let who = tenir(&home, &["whoami"]);
    assert!(
        who.status.success(),
        "{}",
        String::from_utf8_lossy(&who.stderr)
    );
    let text = std::fs::read_to_string(home.path().join("login.json")).unwrap();
    assert!(text.contains("renewed-token-dummy"), "{text}");
    assert!(text.contains("refresh-token-dummy-2"), "{text}");
}

#[tokio::test]
async fn a_code_that_expires_before_it_is_entered_signs_nobody_in() {
    let server = github().await;
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "error": "expired_token" })))
        .mount(&server)
        .await;
    let home = TempDir::new().unwrap();
    let uri = server.uri();
    let out = tenir(
        &home,
        &[
            "login",
            "--client-id",
            "Iv1.dummy",
            "--github",
            &uri,
            "--api",
            &uri,
        ],
    );
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("the code expired"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!home.path().join("login.json").exists());
}

#[test]
fn a_command_without_a_sign_in_says_how_to_get_one() {
    let home = TempDir::new().unwrap();
    for args in [
        &[
            "decide",
            "20261120-growth-memory",
            "keep-limit",
            "--repo",
            "acme/record",
        ][..],
        &["hold", "--cluster", "lab", "--repo", "acme/record"][..],
        &[
            "declare",
            "ghcr.io/acme/notes:1.0",
            "--team",
            "growth",
            "--repo",
            "acme/record",
        ][..],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_tenir"))
            .args(args)
            .env("TENIR_HOME", home.path())
            .env("GITHUB_TOKEN", "a-token-that-is-not-read")
            .env_remove("TENIR_GITHUB_TOKEN")
            .output()
            .expect("tenir runs");
        assert!(!out.status.success(), "{args:?}");
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            error.contains("you are not signed in: run tenir login"),
            "{args:?}: {error}"
        );
    }
}
