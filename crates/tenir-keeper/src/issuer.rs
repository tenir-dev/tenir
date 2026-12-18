// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The issuer of the cluster's service account tokens, which the door
//! trusts: the keeper reads it from the API server's discovery document at
//! each tick, before it plans ([`crate::plan::Issuer`]).
//!
//! A read that fails after one that worked changes nothing: the keeper
//! plans with the issuer it last read, so that a moment when the API server
//! does not answer neither takes the parameter out of a door that has one
//! nor opens and closes a pull request. Only while no read has worked since
//! the keeper started does the plan hold a door it would install, with why.

use std::future::Future;
use std::pin::Pin;

use crate::plan::Issuer;

/// Where the keeper reads the issuer.
pub trait ReadIssuer: Send + Sync {
    /// The issuer the API server names, or why it could not be read.
    fn read(&self) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>>;
}

/// The API server, read with the keeper's own account.
pub struct ClusterIssuer {
    pub reader: tenir_cluster::Reader,
}

impl ReadIssuer for ClusterIssuer {
    fn read(&self) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>> {
        Box::pin(self.reader.service_account_issuer())
    }
}

/// What the keeper's reads found: the last issuer read, why the last read
/// failed, if it did, and when the reads began to fail with none read
/// before, on a monotonic clock.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Kept {
    read: Option<String>,
    failed: Option<String>,
    unread_since: Option<std::time::Instant>,
}

impl Kept {
    /// Takes in a read made at `now`.
    pub fn take(&mut self, read: Result<String, String>, now: std::time::Instant) {
        match read {
            Ok(issuer) => {
                self.read = Some(issuer);
                self.failed = None;
                self.unread_since = None;
            }
            Err(why) => {
                if self.read.is_none() && self.unread_since.is_none() {
                    self.unread_since = Some(now);
                }
                self.failed = Some(why);
            }
        }
    }

    /// For how long the reads have failed with none read before, at `now`:
    /// nothing once one has worked.
    pub fn unread_for(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        self.unread_since
            .map(|since| now.saturating_duration_since(since))
    }

    /// The issuer to plan with: the last one read, whatever came since;
    /// without one, why the last read failed; nothing before any read.
    pub fn issuer(&self) -> Option<Issuer> {
        match (&self.read, &self.failed) {
            (Some(read), _) => Some(Issuer::Read(read.clone())),
            (None, Some(why)) => Some(Issuer::Unread(why.clone())),
            (None, None) => None,
        }
    }

    /// Why the last read failed, while the keeper plans with an earlier one.
    pub fn failing(&self) -> Option<&str> {
        self.read.as_ref().and(self.failed.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_that_fails_after_one_that_worked_changes_nothing() {
        let start = std::time::Instant::now();
        let later = start + std::time::Duration::from_secs(60);
        let mut kept = Kept::default();
        assert_eq!(kept.issuer(), None);
        assert_eq!(kept.unread_for(start), None);
        kept.take(Err("the API server answered 503".into()), start);
        kept.take(Err("the API server answered 503".into()), later);
        assert_eq!(
            kept.unread_for(later),
            Some(std::time::Duration::from_secs(60)),
            "since the first read that failed"
        );
        assert_eq!(
            kept.issuer(),
            Some(Issuer::Unread("the API server answered 503".into()))
        );
        kept.take(Ok("https://issuer.example".into()), later);
        assert_eq!(kept.unread_for(later), None);
        assert_eq!(
            kept.issuer(),
            Some(Issuer::Read("https://issuer.example".into()))
        );
        kept.take(Err("no answer".into()), later);
        assert_eq!(kept.unread_for(later), None, "one read worked");
        assert_eq!(
            kept.issuer(),
            Some(Issuer::Read("https://issuer.example".into()))
        );
        assert_eq!(kept.failing(), Some("no answer"));
        kept.take(Ok("https://other.example".into()), later);
        assert_eq!(
            kept.issuer(),
            Some(Issuer::Read("https://other.example".into()))
        );
        assert_eq!(kept.failing(), None);
    }
}
