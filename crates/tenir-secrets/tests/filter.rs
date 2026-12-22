// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Every planted secret in `fixtures/secrets` is removed, and ordinary text
//! comes back unchanged.

use std::path::Path;

fn fixture(name: &str) -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/secrets")
            .join(name),
    )
    .unwrap()
}

/// The rule, the text before the secret and the secret, for each planted
/// line.
fn planted() -> Vec<(String, String, String)> {
    fixture("planted.txt")
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let line: String = l.chars().rev().collect();
            let mut fields = line.splitn(3, '\t');
            let mut next = || fields.next().unwrap().replace("\\n", "\n");
            (next(), next(), next())
        })
        .collect()
}

#[test]
fn every_planted_secret_is_removed() {
    let planted = planted();
    assert_eq!(planted.len(), 20);
    let mut missed = Vec::new();
    for (rule, before, secret) in &planted {
        let text = format!("{before}{secret}\nthe next line stays\n");
        let filtered = tenir_secrets::filter(&text);
        if filtered.text.contains(secret.as_str()) || filtered.findings.is_empty() {
            missed.push(format!("{rule}: {:?}", filtered.findings));
        }
        assert!(
            filtered.text.ends_with("the next line stays\n"),
            "{rule}: {}",
            filtered.text
        );
    }
    assert!(missed.is_empty(), "missed: {missed:#?}");
}

#[test]
fn all_the_secrets_at_once_redact_the_same_way_every_time() {
    let text: String = planted()
        .iter()
        .map(|(_, before, secret)| format!("{before}{secret}\n"))
        .collect();
    let once = tenir_secrets::filter(&text);
    let again = tenir_secrets::filter(&text);
    assert_eq!(once, again);
    assert!(once.findings.len() >= 20, "{:#?}", once.findings);
    for (_, _, secret) in planted() {
        assert!(!once.text.contains(&secret), "{secret} stayed");
    }
    // The same secret twice is one finding, with one marker.
    let (_, before, secret) = &planted()[1];
    let twice = tenir_secrets::filter(&format!("{before}{secret}\nand again: {secret}\n"));
    assert_eq!(twice.findings.len(), 1, "{:#?}", twice.findings);
    assert_eq!(
        twice
            .text
            .matches(twice.findings[0].marker.as_str())
            .count(),
        2
    );
}

#[test]
fn ordinary_text_comes_back_unchanged() {
    for line in fixture("ordinary.txt")
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let filtered = tenir_secrets::filter(line);
        assert_eq!(filtered.text, line, "{:?}", filtered.findings);
        assert!(filtered.findings.is_empty());
    }
}

/// A digest, as an image's name ends with one.
const SHA256: &str = "sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

#[test]
fn an_image_named_by_its_digest_after_a_url_is_no_password() {
    let sha512 = format!("sha512:{}", "0a1b2c3d".repeat(16));
    for line in [
        "http://172.18.0.4:5000/tenir/notes@DIGEST",
        "https://ghcr.io/tenir-dev/tenir:0.9.0@DIGEST",
        "pulled docker://localhost:5001/acme/team_a/notes:wrap-1.2@DIGEST.",
        "http://[fd00::1]:5000/tenir/notes@DIGEST",
        // After another URL in a line of JSON, plain or inside a string.
        r#"{"url":"https://api.github.com/repos/a/b/pulls/154","id":7,"body":"reg.test:5000/team/notes@DIGEST"}"#,
        r#"{"url":"https://api.github.com/repos/a/b","html_url":"https://github.com/a/b","image":"alpine:3.24@DIGEST"}"#,
        r#"{\"from\":\"https://ghcr.io/acme/notes:1.0\",\"to\":\"reg.test/notes:1.0@DIGEST\"}"#,
        r#"{"registry":"https://ghcr.io","image":"acme/notes:1.0@DIGEST"}"#,
        "https://acme.test/notes,reg.test/notes:1.0@DIGEST",
        "[the notes](https://acme.test/notes),reg.test/notes:1.0@DIGEST",
        // Two on one line.
        r#"["http://a.test:5000/x/y:1@DIGEST","http://b.test:5000/x/y:2@DIGEST"]"#,
    ] {
        for digest in [SHA256, &sha512] {
            let line = line.replace("DIGEST", digest);
            let filtered = tenir_secrets::filter(&line);
            assert_eq!(filtered.text, line, "{:?}", filtered.findings);
            assert!(filtered.findings.is_empty());
        }
    }
}

#[test]
fn a_password_in_a_url_is_hidden_beside_a_digest_too() {
    for (line, password) in [
        (
            "https://user:hunter2@ghcr.io/acme/notes:1.0@DIGEST",
            "hunter2",
        ),
        (
            "redis://:hunter2@cache:6379/0,reg.test/notes@DIGEST",
            "hunter2",
        ),
        ("https://user:pa/ss,w\"rd@db.test/x", "pa/ss,w\"rd"),
        ("https://user:hunter2@sha256.test/x", "hunter2"),
        // A host named sha256, and a digest cut short.
        ("https://user:hunter2@sha256:443/x", "hunter2"),
        ("https://user:hunter2@sha256:9f86d081884c7d65", "hunter2"),
        // A digest inside a password.
        ("https://user:5000/a@DIGEST@db.test/x", "5000/a"),
        // Not a registry's port and an image's path.
        ("https://user:hunter2/notes@DIGEST", "hunter2"),
        ("https://user:123456/notes@DIGEST", "123456"),
        ("https://us,er:hunter2@DIGEST", "hunter2"),
        // With no path, a tag and a password look the same.
        ("https://user:hunter2@DIGEST", "hunter2"),
        // Hidden before, since the digest came next: still so.
        (
            r#"{"dsn":"postgres://app:hunter2/db","image":"acme/notes@DIGEST"}"#,
            "hunter2",
        ),
        (
            r#"{"url":"https://a.test/x","dsn":"redis://:hunter2","image":"acme/notes@DIGEST"}"#,
            "hunter2",
        ),
        (
            r#"{"url":"https://a.test/x","dsn":"redis://u:hunter2@c","image":"acme/notes@DIGEST"}"#,
            "hunter2",
        ),
    ] {
        let line = line.replace("DIGEST", SHA256);
        let filtered = tenir_secrets::filter(&line);
        assert!(!filtered.text.contains(password), "{}", filtered.text);
        assert_eq!(filtered.findings[0].rule, "url-embedded-passwords");
    }
}
