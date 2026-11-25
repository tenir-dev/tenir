// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The ledger: which message stands for which matter. It is all the Slack
//! process remembers, and it outlives a restart, so that a matter is never
//! posted a second time.
//!
//! Losing it loses nothing of the truth. A Slack process that starts without
//! one, as a new pod does, finds the cards of the matters the keeper lists
//! among the channels' recent messages, by the key each card carries. What
//! it was following in threads is lost.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use tenir_chat::Matter;

use crate::api::Posted;

/// How long an ended matter is remembered, in seconds: longer than the
/// keeper lists it for, so that it is not taken for a new one.
pub const REMEMBERED_FOR: i64 = 7 * 24 * 60 * 60;

/// The message that stands for a matter in one channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub channel: String,
    pub ts: String,
    /// The matter as it was last drawn, to draw its end when the keeper no
    /// longer lists it.
    pub matter: Matter,
    /// A digest of what the message last showed: nothing is sent to Slack
    /// while it stays the same.
    pub shown: String,
    /// When the matter ended, as an RFC 3339 time, once its message shows
    /// the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    /// The channel was told that it ended.
    #[serde(default)]
    pub told: bool,
    /// Someone deleted the message. It is not posted again.
    #[serde(default)]
    pub gone: bool,
}

impl Entry {
    pub fn at(&self) -> Posted {
        Posted {
            channel: self.channel.clone(),
            ts: self.ts.clone(),
        }
    }
}

/// Every message that stands for a matter, and what Tenir follows to
/// report back in a thread.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    /// By channel and matter: see [`Ledger::name`].
    #[serde(default)]
    pub matters: BTreeMap<String, Entry>,
    /// What someone asked for in a thread, until it ends.
    #[serde(default)]
    pub follows: Vec<Follow>,
}

/// Something asked for in a thread, which Tenir reports on there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Follow {
    pub channel: String,
    pub thread: String,
    pub what: Followed,
    /// What was last said about it, so that each stage is said once.
    pub last: String,
    /// When it was asked for, as an RFC 3339 time.
    pub since: String,
    /// The request's own message, which says each stage in place. Without
    /// one, each stage is a line of its own in the thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<Shown>,
}

/// A request's own message in its thread, and what it says before how the
/// request goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Shown {
    pub ts: String,
    /// What is being done, in code's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// What Tenir expected, in a sentence.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub expect: String,
    /// Where each stage leads, such as a pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
}

/// What is followed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Followed {
    Run { workload: String, job: String },
    Change { number: u64, title: String },
}

impl Ledger {
    /// What a matter's message in a channel is filed under.
    pub fn name(channel: &str, key: &str) -> String {
        format!("{channel} {key}")
    }

    /// Forgets the matters that ended more than [`REMEMBERED_FOR`] ago.
    pub fn forget_old(&mut self, now: jiff::Timestamp) {
        self.matters.retain(|_, entry| {
            let Some(ended) = &entry.ended_at else {
                return true;
            };
            match ended.parse::<jiff::Timestamp>() {
                Ok(at) => now.as_second() - at.as_second() < REMEMBERED_FOR,
                Err(_) => false,
            }
        });
    }
}

/// A failure to read or write the ledger.
#[derive(Debug, thiserror::Error)]
#[error("the ledger at {place}: {why}")]
pub struct Unkept {
    pub place: String,
    pub why: String,
}

type Kept<'a, T> = Pin<Box<dyn Future<Output = Result<T, Unkept>> + Send + 'a>>;

/// Where the ledger is kept.
pub trait Keep: Send + Sync {
    /// The ledger as it was last saved. A ledger that was never saved is
    /// empty.
    fn load(&self) -> Kept<'_, Ledger>;
    fn save<'a>(&'a self, ledger: &'a Ledger) -> Kept<'a, ()>;
}

/// A ledger in a file.
#[derive(Debug, Clone)]
pub struct InFile {
    pub path: PathBuf,
}

impl InFile {
    fn unkept(&self, why: impl ToString) -> Unkept {
        Unkept {
            place: self.path.display().to_string(),
            why: why.to_string(),
        }
    }
}

impl Keep for InFile {
    fn load(&self) -> Kept<'_, Ledger> {
        Box::pin(async move {
            match tokio::fs::read(&self.path).await {
                Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| self.unkept(e)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Ledger::default()),
                Err(e) => Err(self.unkept(e)),
            }
        })
    }

    fn save<'a>(&'a self, ledger: &'a Ledger) -> Kept<'a, ()> {
        Box::pin(async move {
            let bytes = serde_json::to_vec_pretty(ledger).map_err(|e| self.unkept(e))?;
            // Written beside the file and moved over it, so that a process
            // stopped half-way leaves the last whole ledger.
            let beside = self.path.with_extension("writing");
            tokio::fs::write(&beside, bytes)
                .await
                .map_err(|e| self.unkept(e))?;
            tokio::fs::rename(&beside, &self.path)
                .await
                .map_err(|e| self.unkept(e))
        })
    }
}

/// A ledger in memory, for tests and for a process that may forget.
#[derive(Debug, Default)]
pub struct InMemory(pub tokio::sync::Mutex<Ledger>);

impl Keep for InMemory {
    fn load(&self) -> Kept<'_, Ledger> {
        Box::pin(async move { Ok(self.0.lock().await.clone()) })
    }

    fn save<'a>(&'a self, ledger: &'a Ledger) -> Kept<'a, ()> {
        Box::pin(async move {
            *self.0.lock().await = ledger.clone();
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenir_chat::MatterKind;

    fn entry(ended_at: Option<&str>) -> Entry {
        Entry {
            channel: "C1".into(),
            ts: "1700000000.000100".into(),
            matter: Matter {
                key: "change/16".into(),
                kind: MatterKind::Change,
                cluster: "lab".into(),
                workload: None,
                since: "2026-11-20T07:00:00Z".into(),
                what: "Tenir opened a change that it may not make alone.".into(),
                likely_cause: None,
                doing: None,
                meanwhile: None,
                asked: None,
                waiting: None,
                link: None,
                ended: None,
            },
            shown: "digest".into(),
            ended_at: ended_at.map(str::to_owned),
            told: ended_at.is_some(),
            gone: false,
        }
    }

    #[tokio::test]
    async fn a_ledger_in_a_file_comes_back_as_it_was_saved() {
        let dir = std::env::temp_dir().join(format!("tenir-ledger-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let keep = InFile {
            path: dir.join("ledger.json"),
        };
        assert_eq!(keep.load().await.unwrap(), Ledger::default());
        let mut ledger = Ledger::default();
        ledger
            .matters
            .insert(Ledger::name("C1", "change/16"), entry(None));
        keep.save(&ledger).await.unwrap();
        assert_eq!(keep.load().await.unwrap(), ledger);
        assert!(!dir.join("ledger.writing").exists());
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    #[tokio::test]
    async fn a_ledger_that_cannot_be_read_says_where_and_why() {
        let dir = std::env::temp_dir().join(format!("tenir-ledger-bad-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let path = dir.join("ledger.json");
        tokio::fs::write(&path, b"not a ledger").await.unwrap();
        let failed = InFile { path: path.clone() }.load().await.unwrap_err();
        assert!(failed.to_string().contains("ledger.json"), "{failed}");
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    #[test]
    fn a_matter_that_ended_long_ago_is_forgotten_and_an_open_one_never() {
        let mut ledger = Ledger::default();
        ledger.matters.insert("C1 open".into(), entry(None));
        ledger
            .matters
            .insert("C1 lately".into(), entry(Some("2026-11-19T07:00:00Z")));
        ledger
            .matters
            .insert("C1 long-ago".into(), entry(Some("2026-11-01T07:00:00Z")));
        ledger.forget_old("2026-11-20T07:00:00Z".parse().unwrap());
        let left: Vec<&str> = ledger.matters.keys().map(String::as_str).collect();
        assert_eq!(left, ["C1 lately", "C1 open"]);
    }
}
