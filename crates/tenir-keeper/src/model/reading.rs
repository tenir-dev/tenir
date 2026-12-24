// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One checkpoint that the keeper reads beside its ticks. A tick waits for it
//! only a moment, and what was read holds for a while. The keeper loses it
//! when it stops, and reads it again.

use std::sync::Arc;
use std::time::Duration;

use tenir_githost::Revision;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::reads::{CannotRead, Cure, Found, Reads, Wanted};
use crate::DRAFT_AGAIN_AT_MOST;

/// How long what was read of a model is used, before it is read again.
pub(super) const FRESH_FOR: Duration = Duration::from_secs(3600);

pub(super) type Read = Result<Found, CannotRead>;

#[derive(Default)]
pub(super) struct Reading {
    wanted: Option<Wanted>,
    reading: Option<JoinHandle<Read>>,
    /// The last answer of a read. One that got none leaves it as it is.
    read: Option<Read>,
    /// The head that the last read was for, and when it began.
    began: Option<(Revision, Instant)>,
    /// When it is read again.
    again: Option<Instant>,
    /// How many times in a row it was not read.
    tries: u32,
}

impl Reading {
    /// The checkpoint that `wanted` names, for the commit `head` of the
    /// record. `None` while it is being read. It waits at most `left` for it,
    /// and takes what it waited from it.
    pub async fn of(
        &mut self,
        reads: &Arc<dyn Reads>,
        head: &Revision,
        wanted: Wanted,
        again_after: Duration,
        left: &mut Duration,
    ) -> Option<Read> {
        if self.wanted.as_ref() != Some(&wanted) {
            if let Some(reading) = self.reading.take() {
                reading.abort();
            }
            *self = Self {
                wanted: Some(wanted.clone()),
                ..Self::default()
            };
        }
        if self.reading.is_none() && self.is_due(head, again_after) {
            if self.began.as_ref().is_some_and(|(on, _)| on != head) {
                self.tries = 0;
            }
            self.began = Some((head.clone(), Instant::now()));
            let reads = reads.clone();
            self.reading = Some(tokio::spawn(async move { reads.read(&wanted).await }));
        }
        if let Some(reading) = &mut self.reading {
            let since = Instant::now();
            let ended = tokio::time::timeout(*left, reading).await;
            *left = left.saturating_sub(since.elapsed());
            if let Ok(ended) = ended {
                self.reading = None;
                // A reading that broke off is one more try.
                self.take(ended.ok(), again_after);
            }
        }
        self.read.clone()
    }

    /// Whether it is time to read. A new head after a refusal is read at
    /// once, since the refusal may have asked for what changed, but no
    /// sooner than `at_least` after the read before.
    fn is_due(&self, head: &Revision, at_least: Duration) -> bool {
        let now = Instant::now();
        let refused = matches!(&self.read, Some(Err(why)) if why.cure() != Cure::Time);
        self.again.is_none_or(|again| now >= again)
            || refused
                && self
                    .began
                    .as_ref()
                    .is_none_or(|(on, at)| on != head && now >= *at + at_least)
    }

    /// Keeps what a read gave, `None` when it broke off, and says when the
    /// next one is.
    fn take(&mut self, read: Option<Read>, again_after: Duration) {
        let cure = match &read {
            Some(Ok(_)) => None,
            Some(Err(why)) => Some(why.cure()),
            None => Some(Cure::Time),
        };
        let wait = match cure {
            None | Some(Cure::TheFile | Cure::AnotherName) => {
                self.tries = 0;
                FRESH_FOR
            }
            Some(Cure::Elsewhere | Cure::Either | Cure::Time) => {
                self.tries = self.tries.saturating_add(1);
                again_after
                    .saturating_mul(1 << (self.tries - 1).min(10))
                    .min(DRAFT_AGAIN_AT_MOST)
            }
        };
        self.again = Some(Instant::now() + wait);
        let answered = matches!(&self.read, Some(Ok(_)))
            || matches!(&self.read, Some(Err(why)) if why.cure() != Cure::Time);
        if cure != Some(Cure::Time) || !answered {
            self.read = read.or(self.read.take());
        }
    }
}
