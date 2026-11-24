// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! "Sign in with GitHub": the redirect flow of the team's own `tenir`
//! GitHub App, with a state and a PKCE challenge that the console keeps.
//!
//! 1. The console sends the person to GitHub's authorisation page, with the
//!    state, the challenge, and the address the charter names to come back
//!    to. A short cookie binds the state to this browser.
//! 2. GitHub sends them back with a code. The console takes the state once,
//!    checks the cookie, and exchanges the code with the app's client secret
//!    and the challenge's verifier.
//! 3. It asks GitHub who the person is, and whether they can read the
//!    record repository. Only then is there a session, and the token is
//!    forgotten unless the charter lets people act in their own name.
//!
//! Failed sign-ins are limited, and so are the sign-ins under way, so that
//! neither can fill the console's memory or GitHub's limits.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use crate::sessions::random;
use crate::{Config, Secret};

/// How long a sign-in may take at GitHub.
pub const FLOW_LASTS: Duration = Duration::from_secs(10 * 60);

/// The most sign-ins under way at once.
const MOST_UNDER_WAY: usize = 1000;

/// The most failed sign-ins within [`FAILURES_WITHIN`], past which no new
/// sign-in starts until the oldest of them is that old.
pub const MOST_FAILURES: usize = 30;
pub const FAILURES_WITHIN: Duration = Duration::from_secs(10 * 60);

/// A text as a form or a query takes it.
pub fn encoded(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The challenge of a PKCE verifier, as S256 makes it.
pub fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

/// A path of the console's own, to come back to after signing in: nothing
/// that could lead to another site.
pub fn local(next: &str) -> Option<String> {
    let fine = next.starts_with('/')
        && !next.starts_with("//")
        && next.len() <= 512
        && next.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'/' | b'-' | b'_' | b'.' | b'?' | b'=' | b'&' | b'%' | b'+'
                )
        });
    fine.then(|| next.to_owned())
}

struct UnderWay {
    verifier: String,
    binding: [u8; 32],
    next: String,
    started: Instant,
}

/// A sign-in that may go to GitHub now.
pub struct Started {
    /// Where to send the person.
    pub authorize: String,
    /// The value of the cookie that binds the state to this browser.
    pub binding: String,
}

/// Why a sign-in did not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotStarted {
    /// Too many failed lately; sign-ins start again at this moment.
    Limited { until: jiff::Timestamp },
    /// Too many are under way.
    Busy,
}

/// A sign-in that came back from GitHub, before its code is exchanged.
pub struct Returned {
    pub verifier: String,
    pub next: String,
}

/// The sign-ins under way, and the failures of late.
#[derive(Default)]
pub struct SignIns {
    under_way: Mutex<HashMap<String, UnderWay>>,
    failures: Mutex<VecDeque<Instant>>,
}

impl SignIns {
    /// Starts a sign-in that comes back to `next`.
    pub fn start(&self, config: &Config, next: &str) -> Result<Started, NotStarted> {
        if let Some(until) = self.limited() {
            return Err(NotStarted::Limited { until });
        }
        let now = Instant::now();
        let mut under_way = self
            .under_way
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        under_way.retain(|_, u| now.duration_since(u.started) < FLOW_LASTS);
        if under_way.len() >= MOST_UNDER_WAY {
            return Err(NotStarted::Busy);
        }
        let state = random();
        let verifier = random();
        let binding = random();
        let authorize = format!(
            "{}/login/oauth/authorize?client_id={}&redirect_uri={}&state={}&code_challenge={}&code_challenge_method=S256&allow_signup=false",
            config.github.trim_end_matches('/'),
            encoded(&config.client_id),
            encoded(&config.address.callback()),
            encoded(&state),
            encoded(&challenge(&verifier)),
        );
        under_way.insert(
            state,
            UnderWay {
                verifier,
                binding: digest(&binding),
                next: local(next).unwrap_or_else(|| "/".into()),
                started: now,
            },
        );
        Ok(Started { authorize, binding })
    }

    /// Takes the sign-in that `state` names, once, if this browser started
    /// it and it has not taken too long.
    pub fn take(&self, state: &str, binding: Option<&str>) -> Option<Returned> {
        let mut under_way = self
            .under_way
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let found = under_way.remove(state)?;
        let bound = binding.is_some_and(|b| digest(b) == found.binding);
        let fresh = Instant::now().duration_since(found.started) < FLOW_LASTS;
        (bound && fresh).then_some(Returned {
            verifier: found.verifier,
            next: found.next,
        })
    }

    /// Counts a failed sign-in.
    pub fn failed(&self) {
        let mut failures = self
            .failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        failures.push_back(Instant::now());
        while failures.len() > MOST_FAILURES {
            failures.pop_front();
        }
    }

    /// When sign-ins start again, while too many failed lately.
    pub fn limited(&self) -> Option<jiff::Timestamp> {
        let mut failures = self
            .failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        while failures
            .front()
            .is_some_and(|at| now.duration_since(*at) >= FAILURES_WITHIN)
        {
            failures.pop_front();
        }
        if failures.len() < MOST_FAILURES {
            return None;
        }
        let oldest = *failures.front()?;
        let left = FAILURES_WITHIN.saturating_sub(now.duration_since(oldest));
        let left = jiff::SignedDuration::try_from(left).unwrap_or(jiff::SignedDuration::ZERO);
        jiff::Timestamp::now().checked_add(left).ok()
    }

    /// How many sign-ins are under way.
    pub fn under_way(&self) -> usize {
        self.under_way
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

/// How a sign-in ended at GitHub.
#[derive(Debug)]
pub enum Outcome {
    /// GitHub signed them in, and they can read the record repository.
    Reader { login: String, token: Secret },
    /// GitHub signed them in, and they cannot read the record repository.
    CannotRead { login: String },
    /// GitHub did not sign them in, or did not say who they are.
    NotSignedIn { why: String },
}

/// What GitHub's error in a callback means, in a person's words.
pub fn refused(error: &str) -> String {
    match error {
        "access_denied" => "you did not authorise Tenir's app".to_owned(),
        "redirect_uri_mismatch" => {
            "the app does not know the console's address: ops add its callback address in the app's settings".to_owned()
        }
        "application_suspended" => "the app is suspended".to_owned(),
        _ => format!("GitHub answered {}", error.replace(|c: char| !c.is_ascii_alphanumeric() && c != '_', "")),
    }
}

/// Exchanges GitHub's code for the person's token, asks who they are and
/// whether they can read the record repository.
pub async fn finish(
    http: &reqwest::Client,
    config: &Config,
    code: &str,
    verifier: &str,
) -> Outcome {
    let not = |why: &str| Outcome::NotSignedIn {
        why: why.to_owned(),
    };
    let form = [
        ("client_id", config.client_id.as_str()),
        ("client_secret", config.client_secret.expose()),
        ("code", code),
        ("redirect_uri", &config.address.callback()),
        ("code_verifier", verifier),
    ]
    .iter()
    .map(|(k, v)| format!("{}={}", encoded(k), encoded(v)))
    .collect::<Vec<_>>()
    .join("&");
    let answer = http
        .post(format!(
            "{}/login/oauth/access_token",
            config.github.trim_end_matches('/')
        ))
        .header("accept", "application/json")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form)
        .send()
        .await;
    let Ok(answer) = answer else {
        return not("GitHub could not be reached");
    };
    let Ok(answer) = answer.json::<Value>().await else {
        return not("GitHub's answer was not understood");
    };
    let Some(token) = answer["access_token"].as_str().filter(|t| !t.is_empty()) else {
        return match answer["error"].as_str() {
            Some("bad_verification_code") => {
                not("the code from GitHub was used already or expired")
            }
            Some("incorrect_client_credentials") => not(
                "the console's client secret is not the app's: ops set the Secret tenir-console again",
            ),
            Some(other) => Outcome::NotSignedIn {
                why: refused(other),
            },
            None => not("GitHub gave no token"),
        };
    };
    let token = Secret::new(token);
    let api = config.github_api.trim_end_matches('/');
    let ask = |path: String| {
        http.get(format!("{api}{path}"))
            .bearer_auth(token.expose())
            .header("accept", "application/vnd.github+json")
            .header("user-agent", "tenir-console")
            .send()
    };
    let user = match ask("/user".into()).await {
        Ok(answer) if answer.status().is_success() => answer.json::<Value>().await.ok(),
        _ => None,
    };
    let Some(login) = user
        .as_ref()
        .and_then(|u| u["login"].as_str())
        .filter(|l| tenir_record::values::Login::parse(l).is_ok())
        .map(str::to_owned)
    else {
        return not("GitHub did not say who you are");
    };
    let repository = &config.repository;
    match ask(format!("/repos/{}/{}", repository.owner, repository.name)).await {
        Ok(answer) if answer.status().is_success() => {
            let read = answer.json::<Value>().await.unwrap_or_default();
            // A token without the right to pull sees the repository's
            // metadata at most, as for a public one.
            if read["permissions"]["pull"] == Value::Bool(false) {
                Outcome::CannotRead { login }
            } else {
                Outcome::Reader { login, token }
            }
        }
        Ok(answer) if matches!(answer.status().as_u16(), 401 | 403 | 404) => {
            Outcome::CannotRead { login }
        }
        Ok(answer) => Outcome::NotSignedIn {
            why: format!(
                "GitHub did not say whether you can read {repository}: it answered {}",
                answer.status()
            ),
        },
        Err(_) => not("GitHub could not be reached"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Repository;
    use tenir_record::values::ConsoleAddress;

    fn config() -> Config {
        Config {
            cluster: "lab".into(),
            address: ConsoleAddress::parse("https://tenir.example.com").unwrap(),
            act_for_people: false,
            keeper: "http://keeper".into(),
            keeper_token: None,
            agent: None,
            agent_token: None,
            github: "https://github.example".into(),
            github_api: "https://api.github.example".into(),
            client_id: "Iv1.client".into(),
            client_secret: Secret::new("secret"),
            repository: Repository::parse("https://github.com/acme/record").unwrap(),
        }
    }

    #[test]
    fn the_challenge_is_s256_of_the_verifier() {
        // RFC 7636, appendix B.
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[tokio::test]
    async fn a_sign_in_goes_to_github_with_its_state_challenge_and_way_back() {
        let sign_ins = SignIns::default();
        let started = sign_ins.start(&config(), "/decisions").unwrap();
        assert!(started.authorize.starts_with("https://github.example/login/oauth/authorize?client_id=Iv1.client&redirect_uri=https%3A%2F%2Ftenir.example.com%2Fgithub%2Fcallback&state="));
        assert!(started.authorize.contains("&code_challenge_method=S256"));
        assert!(!started.authorize.contains(&started.binding));
        let state = started
            .authorize
            .split("state=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap()
            .to_owned();
        assert!(sign_ins.take(&state, Some("another browser")).is_none());
        // The state is spent once taken, rightly or not.
        assert!(sign_ins.take(&state, Some(&started.binding)).is_none());
        let started = sign_ins.start(&config(), "//evil.example/").unwrap();
        let state = started
            .authorize
            .split("state=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap()
            .to_owned();
        let back = sign_ins.take(&state, Some(&started.binding)).unwrap();
        assert_eq!(back.next, "/", "nothing leads to another site");
        assert_eq!(back.verifier.len(), 43);
    }

    #[tokio::test(start_paused = true)]
    async fn a_sign_in_that_takes_too_long_is_refused() {
        let sign_ins = SignIns::default();
        let started = sign_ins.start(&config(), "/").unwrap();
        let state = started
            .authorize
            .split("state=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap()
            .to_owned();
        tokio::time::advance(FLOW_LASTS).await;
        assert!(sign_ins.take(&state, Some(&started.binding)).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn failed_sign_ins_are_limited_for_a_while() {
        let sign_ins = SignIns::default();
        for _ in 0..MOST_FAILURES - 1 {
            sign_ins.failed();
        }
        assert!(sign_ins.start(&config(), "/").is_ok());
        sign_ins.failed();
        assert!(matches!(
            sign_ins.start(&config(), "/"),
            Err(NotStarted::Limited { .. })
        ));
        tokio::time::advance(FAILURES_WITHIN).await;
        assert!(sign_ins.start(&config(), "/").is_ok());
    }

    #[test]
    fn only_a_path_of_the_console_s_own_is_a_way_back() {
        assert_eq!(
            local("/workloads/growth/notes").as_deref(),
            Some("/workloads/growth/notes")
        );
        assert_eq!(
            local("/search?q=memory").as_deref(),
            Some("/search?q=memory")
        );
        for bad in [
            "https://evil.example",
            "//evil.example",
            "/\\evil",
            "decisions",
            "/a\"b",
        ] {
            assert_eq!(local(bad), None, "{bad}");
        }
    }
}
