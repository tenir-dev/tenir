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
