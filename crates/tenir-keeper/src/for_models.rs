// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the cluster already has of what models run on, read at each tick
//! before the keeper plans, where the plan may want any of it
//! ([`crate::plan::ForModels`]).
//!
//! A read that fails after one that worked leaves the plan with what was read
//! before, so that a moment when the API server does not answer neither
//! closes a pull request nor opens one. What is still being served is the
//! exception: nothing is removed on an old answer.

use std::future::Future;
use std::pin::Pin;

use tenir_cluster::for_models::{Asked, Seen, Served, read};
use tenir_cluster::gitops::AppRef;

use crate::plan::ForModels;

/// Where the keeper reads it.
pub trait ReadForModels: Send + Sync {
    fn read(&self) -> Pin<Box<dyn Future<Output = Result<Seen, String>> + Send + '_>>;
}

/// The API server, read with the keeper's own account.
pub struct ClusterForModels {
    pub reader: tenir_cluster::Reader,
    pub asked: Asked,
}

impl ReadForModels for ClusterForModels {
    fn read(&self) -> Pin<Box<dyn Future<Output = Result<Seen, String>> + Send + '_>> {
        Box::pin(read(&self.reader, &self.asked))
    }
}

/// What the keeper asks the cluster for: the KServe of its release, and
/// `application`, which applies the models.
pub fn asked(packs: &tenir_packs::Index, application: AppRef) -> Asked {
    Asked {
        kserve: packs
            .get(tenir_packs::needs::KSERVE)
            .map(|pack| pack.pin.version().to_owned())
            .unwrap_or_default(),
        application,
    }
}

/// What the reads found: the last that worked, and why the last one failed,
/// if it did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Kept {
    seen: Option<Seen>,
    failed: Option<String>,
}

impl Kept {
    /// Takes in a read.
    pub fn take(&mut self, read: Result<Seen, String>) {
        match read {
            Ok(seen) => {
                self.seen = Some(seen);
                self.failed = None;
            }
            Err(why) => self.failed = Some(why),
        }
    }

    /// What to plan with.
    pub fn facts(&self) -> ForModels {
        match (&self.seen, &self.failed) {
            (Some(seen), None) => ForModels::Read(Box::new(seen.clone())),
            (Some(seen), Some(why)) => ForModels::Read(Box::new(Seen {
                served: Served::Unread(why.clone()),
                ..seen.clone()
            })),
            (None, Some(why)) => ForModels::Unread(why.clone()),
            (None, None) => ForModels::Unread("it has not read it yet".to_owned()),
        }
    }

    /// Why the last read failed.
    pub fn failing(&self) -> Option<&str> {
        self.failed.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenir_cluster::for_models::There;

    #[test]
    fn a_read_that_fails_keeps_what_is_there_and_removes_nothing_on_it() {
        let seen = Seen {
            cert_manager: There::Nothing,
            kserve: There::Nothing,
            router_kinds: Vec::new(),
            default_storage_class: Some("standard".into()),
            application: true,
            served: Served::Read(Vec::new()),
        };
        let mut kept = Kept::default();
        assert!(matches!(kept.facts(), ForModels::Unread(_)));
        kept.take(Err("503".into()));
        assert_eq!(kept.facts(), ForModels::Unread("503".into()));
        kept.take(Ok(seen.clone()));
        assert_eq!(kept.facts(), ForModels::Read(Box::new(seen.clone())));
        kept.take(Err("503".into()));
        assert_eq!(
            kept.facts(),
            ForModels::Read(Box::new(Seen {
                served: Served::Unread("503".into()),
                ..seen
            }))
        );
    }
}
