// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Who calls the keeper's endpoints for people: Tenir's Slack process and
//! Tenir's console, each by a token of its own, which the Job
//! `tenir-chat-tokens` makes in the cluster. The keeper knows a caller by
//! its token alone, so that a request without one, or with another
//! caller's, is refused before anything is read or done.

use axum::http::HeaderMap;
use sha2::{Digest, Sha256};

/// A caller the keeper knows by its token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// Tenir's Slack process.
    Slack,
    /// Tenir's console.
    Console,
}

impl Caller {
    /// Where people asked, in a pull request's words: "in Slack", "in the
    /// console".
    pub fn place(self) -> &'static str {
        match self {
            Caller::Slack => "in Slack",
            Caller::Console => "in the console",
        }
    }

    /// Where a person acts in their own name, in a refusal's words.
    pub fn from_here(self) -> &'static str {
        match self {
            Caller::Slack => "from Slack",
            Caller::Console => "from the console",
        }
    }
}

/// The digests of the callers' tokens. A caller without a token is never
/// recognised.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Callers {
    slack: Option<[u8; 32]>,
    console: Option<[u8; 32]>,
}

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

impl Callers {
    /// The callers by their tokens, as read from their Secrets. An empty
    /// token counts as none.
    pub fn new(slack: Option<&str>, console: Option<&str>) -> Self {
        let kept = |t: Option<&str>| t.map(str::trim).filter(|t| !t.is_empty()).map(digest);
        Self {
            slack: kept(slack),
            console: kept(console),
        }
    }

    /// Whether any caller has a token.
    pub fn any(&self) -> bool {
        self.slack.is_some() || self.console.is_some()
    }

    /// The caller whose token the request carries as `Authorization:
    /// Bearer`, if any.
    pub fn who(&self, headers: &HeaderMap) -> Option<Caller> {
        let given = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(digest)?;
        if self.slack == Some(given) {
            Some(Caller::Slack)
        } else if self.console == Some(given) {
            Some(Caller::Console)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bearer(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        headers
    }

    #[test]
    fn each_caller_is_known_by_its_own_token_alone() {
        let callers = Callers::new(Some("slack-token"), Some("console-token"));
        assert_eq!(callers.who(&bearer("slack-token")), Some(Caller::Slack));
        assert_eq!(callers.who(&bearer("console-token")), Some(Caller::Console));
        assert_eq!(callers.who(&bearer("another")), None);
        assert_eq!(callers.who(&HeaderMap::new()), None);
    }

    #[test]
    fn a_caller_without_a_token_is_never_known() {
        let callers = Callers::new(Some("slack-token"), Some("  "));
        assert!(callers.any());
        assert_eq!(callers.who(&bearer("")), None);
        assert_eq!(callers.who(&bearer("  ")), None);
        assert!(!Callers::new(None, None).any());
    }
}
