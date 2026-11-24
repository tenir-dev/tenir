// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Who is signed in: the sessions, in this process's memory alone, so that
//! a restart signs everyone out. A session's cookie carries 32 random
//! bytes, and the memory keeps only their digest, the person's login, a
//! token that every form of the session carries, and, only where the
//! charter lets people act in their own name, the person's GitHub sign-in.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use crate::Secret;

/// How long a session lasts: as long as GitHub's token does.
pub const LASTS: Duration = Duration::from_secs(8 * 60 * 60);

/// The most sessions kept at once; past it, the oldest ends.
const MOST: usize = 10_000;

/// The most actions a session remembers having sent, so that a second
/// click does not send one again.
const REMEMBERED: usize = 200;

/// Random bytes, as text for a cookie, a state or a form.
pub fn random() -> String {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .unwrap_or_else(|_| unreachable!("the system's random source failed"));
    URL_SAFE_NO_PAD.encode(bytes)
}

fn digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

/// Whether two texts are the same, in a time that does not tell how much of
/// them is.
pub fn same(a: &str, b: &str) -> bool {
    digest(a)
        .iter()
        .zip(digest(b).iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// One person's session.
#[derive(Debug, Clone)]
pub struct Session {
    /// Their login at GitHub.
    pub login: String,
    /// The token every form of the session carries.
    pub form: String,
    pub started: Instant,
    /// Their GitHub sign-in, kept only where they may act in their own
    /// name.
    pub token: Option<Secret>,
    sent: VecDeque<String>,
}

impl Session {
    /// When it ends.
    pub fn ends(&self) -> Instant {
        self.started + LASTS
    }
}

/// A session just opened, with the cookie that names it.
pub struct Opened {
    pub cookie: String,
    pub session: Session,
}

#[derive(Default)]
struct Inner {
    sessions: HashMap<[u8; 32], Session>,
    order: VecDeque<[u8; 32]>,
}

/// The sessions of the people who are signed in.
#[derive(Default)]
pub struct Sessions {
    inner: Mutex<Inner>,
}

impl Sessions {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Opens a session for `login`, keeping `token` only when it is given.
    pub fn open(&self, login: &str, token: Option<Secret>) -> Opened {
        let cookie = random();
        let session = Session {
            login: login.to_owned(),
            form: random(),
            started: Instant::now(),
            token,
            sent: VecDeque::new(),
        };
        let mut inner = self.lock();
        let key = digest(&cookie);
        inner.sessions.insert(key, session.clone());
        inner.order.push_back(key);
        while inner.sessions.len() > MOST {
            let Some(oldest) = inner.order.pop_front() else {
                break;
            };
            inner.sessions.remove(&oldest);
        }
        Opened { cookie, session }
    }

    /// The session a cookie names, while it lasts. One that has ended is
    /// gone, with its sign-in.
    pub fn find(&self, cookie: &str) -> Option<Session> {
        let key = digest(cookie);
        let mut inner = self.lock();
        let session = inner.sessions.get(&key)?;
        if Instant::now() >= session.ends() {
            inner.sessions.remove(&key);
            inner.order.retain(|k| k != &key);
            return None;
        }
        Some(session.clone())
    }

    /// Ends the session a cookie names.
    pub fn end(&self, cookie: &str) {
        let key = digest(cookie);
        let mut inner = self.lock();
        inner.sessions.remove(&key);
        inner.order.retain(|k| k != &key);
    }

    /// Forgets every GitHub sign-in, as when the charter's switch is off.
    pub fn forget_tokens(&self) {
        for session in self.lock().sessions.values_mut() {
            session.token = None;
        }
    }

    /// Notes that the session sent the action `nonce` names: true the first
    /// time, false for a second click.
    pub fn first_time(&self, cookie: &str, nonce: &str) -> bool {
        let mut inner = self.lock();
        let Some(session) = inner.sessions.get_mut(&digest(cookie)) else {
            return false;
        };
        if session.sent.iter().any(|n| n == nonce) {
            return false;
        }
        session.sent.push_back(nonce.to_owned());
        if session.sent.len() > REMEMBERED {
            session.sent.pop_front();
        }
        true
    }

    /// How many sessions hold a GitHub sign-in.
    pub fn tokens_held(&self) -> usize {
        self.lock()
            .sessions
            .values()
            .filter(|s| s.token.is_some())
            .count()
    }

    /// How many sessions there are.
    pub fn len(&self) -> usize {
        self.lock().sessions.len()
    }

    /// Whether nobody is signed in.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_session_is_named_by_its_cookie_and_kept_by_its_digest_alone() {
        let sessions = Sessions::default();
        let opened = sessions.open("alice", None);
        assert_eq!(opened.cookie.len(), 43);
        let found = sessions.find(&opened.cookie).unwrap();
        assert_eq!(found.login, "alice");
        assert_ne!(found.form, opened.cookie);
        assert!(sessions.find("another-cookie").is_none());
        let kept = format!("{:?}", sessions.lock().sessions);
        assert!(!kept.contains(&opened.cookie));
        sessions.end(&opened.cookie);
        assert!(sessions.find(&opened.cookie).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_ends_after_eight_hours_with_its_sign_in() {
        let sessions = Sessions::default();
        let opened = sessions.open("alice", Some(Secret::new("ghu_alice")));
        tokio::time::advance(LASTS - Duration::from_secs(1)).await;
        assert!(sessions.find(&opened.cookie).is_some());
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(sessions.find(&opened.cookie).is_none());
        assert_eq!(sessions.tokens_held(), 0);
    }

    #[tokio::test]
    async fn a_second_click_sends_nothing_again() {
        let sessions = Sessions::default();
        let opened = sessions.open("alice", None);
        assert!(sessions.first_time(&opened.cookie, "n1"));
        assert!(!sessions.first_time(&opened.cookie, "n1"));
        assert!(sessions.first_time(&opened.cookie, "n2"));
        assert!(!sessions.first_time("no-session", "n3"));
    }

    #[tokio::test]
    async fn the_switch_turned_off_forgets_every_sign_in() {
        let sessions = Sessions::default();
        sessions.open("alice", Some(Secret::new("ghu_alice")));
        sessions.open("bob", None);
        assert_eq!(sessions.tokens_held(), 1);
        sessions.forget_tokens();
        assert_eq!(sessions.tokens_held(), 0);
        assert_eq!(sessions.len(), 2);
    }

    #[test]
    fn texts_compare_whole() {
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abx"));
        assert!(!same("abc", "ab"));
    }
}
