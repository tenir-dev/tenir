// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Tenir's secret filter: text goes in, redacted text and the findings come
//! out. Everything an engine job is shown passes through it first.
//!
//! The detection is Stakpak's (`libs/shared/src/secrets` of Stakpak's agent,
//! Apache-2.0) over gitleaks' default rules (`gitleaks.toml`, MIT), with
//! Stakpak's own rules in `additional_rules.toml`; see
//! `THIRD-PARTY-NOTICES.md`. The rule files are copied with one change: the
//! rule for a password in a URL lets an image's digest through. So is
//! `gitleaks.rs`: each rule compiles its regex the first time
//! a text names one of its keywords, so a text that names few compiles few.
//! What differs from Stakpak's redaction: the markers are derived from the
//! findings instead of drawn at random, so the same text always redacts the
//! same way, and nothing restores them.

#[allow(clippy::all, clippy::pedantic, dead_code)]
mod gitleaks;

use std::collections::BTreeMap;

use gitleaks::{DetectedSecret, detect_secrets};

/// One secret found, by the rule that found it and the marker that stands
/// for it in the redacted text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub rule: String,
    pub marker: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filtered {
    pub text: String,
    /// Each distinct secret once, in the order of its first appearance.
    pub findings: Vec<Finding>,
}

/// The text with every secret replaced by a marker,
/// `[REDACTED_SECRET:<rule>:<n>]`, where `n` counts the distinct secrets of
/// that rule in the order they first appear. The same secret gets the same
/// marker wherever it appears.
pub fn filter(text: &str) -> Filtered {
    let secrets = detect_secrets(text, None, false);
    // Of secrets that overlap, the longest stays.
    let mut kept: Vec<DetectedSecret> = Vec::new();
    let mut by_start = secrets;
    by_start.sort_by_key(|s| (s.start_pos, std::cmp::Reverse(s.end_pos)));
    for secret in by_start {
        let mut add = true;
        kept.retain(|existing| {
            let overlaps =
                secret.start_pos < existing.end_pos && secret.end_pos > existing.start_pos;
            if !overlaps {
                return true;
            }
            if secret.value.len() > existing.value.len() {
                false
            } else {
                add = false;
                true
            }
        });
        if add {
            kept.push(secret);
        }
    }
    kept.retain(|s| text.is_char_boundary(s.start_pos) && text.is_char_boundary(s.end_pos));
    kept.sort_by_key(|s| s.start_pos);

    let mut markers: BTreeMap<String, String> = BTreeMap::new();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut findings = Vec::new();
    for secret in &kept {
        if markers.contains_key(&secret.value) {
            continue;
        }
        let n = counts.entry(secret.rule_id.clone()).or_insert(0);
        *n += 1;
        let marker = format!("[REDACTED_SECRET:{}:{n}]", secret.rule_id);
        markers.insert(secret.value.clone(), marker.clone());
        findings.push(Finding {
            rule: secret.rule_id.clone(),
            marker,
        });
    }

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for secret in &kept {
        if secret.start_pos < cursor {
            continue;
        }
        out.push_str(&text[cursor..secret.start_pos]);
        out.push_str(&markers[&secret.value]);
        cursor = secret.end_pos;
    }
    out.push_str(&text[cursor..]);
    // A secret that appears again where no rule matched it, such as a key
    // quoted in a later message, goes too.
    for (value, marker) in &markers {
        if value.len() >= 8 {
            out = out.replace(value.as_str(), marker);
        }
    }
    Filtered {
        text: out,
        findings,
    }
}
