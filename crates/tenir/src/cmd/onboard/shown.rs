// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What onboarding shows. Every line it prints, every question it asks and
//! every error it tells goes through the secret filter, and then past the
//! secrets onboarding holds, which are hidden by value. An app's client
//! secret and its webhook secret are hex: a shape that no rule of the
//! filter can tell from a commit or an ID. So each is held from the moment onboarding reads it or
//! GitHub gives it, and hidden as itself in everything shown after.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use super::state::State;

/// The secrets onboarding holds: each value, and what it is.
static HELD: Mutex<Vec<(String, &'static str)>> = Mutex::new(Vec::new());

/// The shortest value held: a shorter one could match by chance.
const SHORTEST: usize = 8;

/// Holds `value`, so that nothing shown from now on shows it.
pub fn hold(what: &'static str, value: &str) {
    let value = value.trim();
    if value.len() < SHORTEST {
        return;
    }
    let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
    if !held.iter().any(|(v, _)| v == value) {
        held.push((value.to_owned(), what));
        // The longest first, so that a value inside another goes with it.
        held.sort_by_key(|(v, _)| std::cmp::Reverse(v.len()));
    }
}

/// Holds a private key: whole, and each line of its body, so that a line
/// quoted alone, or the key inside JSON, where its line breaks are escaped,
/// is hidden too.
pub fn hold_key(pem: &str) {
    hold("private-key", pem);
    for line in pem.lines().filter(|l| !l.starts_with("-----")) {
        hold("private-key", line);
    }
}

/// Holds what the secret's file at `path` holds, if it can be read.
fn hold_file(what: &'static str, path: &Path) {
    if let Ok(text) = std::fs::read_to_string(path) {
        if text.contains("-----BEGIN") {
            hold_key(&text);
        } else {
            hold(what, &text);
        }
    }
}

/// Holds the secrets onboarding kept before: the apps' keys, client secrets
/// and webhook secrets, from their files, and the person's sign-in.
pub fn hold_kept(state: Option<&State>) {
    if let Some(state) = state {
        for app in [&state.apps.verify, &state.apps.tenir]
            .into_iter()
            .flatten()
        {
            hold_file("private-key", &app.key_file);
            if let Some(file) = &app.client_secret_file {
                hold_file("client-secret", file);
            }
            if let Some(file) = &app.webhook_secret_file {
                hold_file("webhook-secret", file);
            }
        }
        super::credentials::hold(&state.chosen.registry_auth);
    }
    if let Ok(Some(sign_in)) = crate::cmd::login::load() {
        hold("token", &sign_in.token);
        if let Some(refresh) = &sign_in.refresh_token {
            hold("refresh-token", refresh);
        }
    }
}

/// `text` as onboarding shows it: through the secret filter, and without
/// any secret it holds.
pub fn shown(text: &str) -> String {
    let mut out = tenir_secrets::filter(text).text;
    let held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
    for (value, what) in held.iter() {
        if out.contains(value.as_str()) {
            out = out.replace(value.as_str(), &format!("[REDACTED_SECRET:{what}]"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_secret_of_no_shape_the_filter_knows_is_hidden_by_value() {
        let secret = "0123456789abcdef0123456789abcdef01234567";
        assert!(
            shown(&format!("it is {secret}")).contains(secret),
            "a client secret looks like a commit to the filter"
        );
        hold("client-secret", &format!("{secret}\n"));
        assert_eq!(
            shown(&format!("it is {secret}, again {secret}")),
            "it is [REDACTED_SECRET:client-secret], again [REDACTED_SECRET:client-secret]"
        );
        hold("short", "abc");
        assert_eq!(shown("abcdef"), "abcdef", "too short to hold");
    }

    #[test]
    fn a_line_of_a_held_key_is_hidden_inside_json() {
        let body = "MIIEowIBAAKCAQEAy3qVbXDGkTy0dBqHtZhpLqZqRUZYnTuEjSfQs8LhOHYxA0bJ";
        let pem =
            format!("-----BEGIN RSA PRIVATE KEY-----\n{body}\n-----END RSA PRIVATE KEY-----\n");
        hold_key(&pem);
        let json = serde_json::json!({ "why": format!("bad key {pem}") }).to_string();
        assert!(!shown(&json).contains(body), "{}", shown(&json));
    }
}
