// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The judgment of one model beside the keeper's ticks. A tick starts it and a
//! later one takes what it said, so a Prometheus that hangs holds up nothing.

use std::time::Duration;

use tenir_record::values::Timestamp;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::{Asked, Judged, Prometheus, judge};

/// How long an answer is used before Prometheus is asked again: an hour's
/// numbers change little in it.
const AGAIN_AFTER: Duration = Duration::from_secs(300);
/// How soon it is asked again when Tenir could not see.
const BLIND_AGAIN_AFTER: Duration = Duration::from_secs(60);

/// What is known of one model. The keeper loses it when it stops, and asks
/// again.
#[derive(Debug, Default)]
pub struct Watch {
    asked: Option<Asked>,
    asking: Option<JoinHandle<Judged>>,
    began: Option<Instant>,
    said: Option<Judged>,
    /// The last time Tenir could see, or else the first time it could not.
    blind: Option<Timestamp>,
}

impl Watch {
    /// The last answer about `asked`, or nothing before the first. It never
    /// waits for one: when the last is old, it starts the next and gives the
    /// old one. `now` is the keeper's time.
    pub async fn look(
        &mut self,
        prometheus: &Prometheus,
        asked: &Asked,
        now: &Timestamp,
    ) -> Option<&Judged> {
        if self.asked.as_ref() != Some(asked) {
            // What is asked of the other one ends with it.
            *self = Self::default();
            self.asked = Some(asked.clone());
        }
        if self.asking.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(asking) = self.asking.take()
        {
            // One that broke off is asked again when the next is due.
            if let Ok(said) = asking.await {
                self.take(said, now);
            }
        }
        let wait = match &self.said {
            Some(Ok(_)) => AGAIN_AFTER,
            Some(Err(_)) | None => BLIND_AGAIN_AFTER,
        };
        let due = self.began.is_none_or(|began| began.elapsed() >= wait);
        if self.asking.is_none() && due {
            self.began = Some(Instant::now());
            let (prometheus, asked) = (prometheus.clone(), asked.clone());
            self.asking = Some(tokio::spawn(async move {
                judge(&prometheus, &asked, None).await
            }));
        }
        self.said.as_ref()
    }

    /// Keeps an answer. One that does not say since when Tenir is blind has
    /// the last time that it was not, or that of the first such answer.
    fn take(&mut self, mut said: Judged, now: &Timestamp) {
        match &mut said {
            Ok(seen) => self.blind = Some(seen.to.clone()),
            Err(blind) => {
                let first = self.blind.get_or_insert_with(|| now.clone());
                blind.since.get_or_insert_with(|| first.clone());
            }
        }
        self.said = Some(said);
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(asking) = &self.asking {
            asking.abort();
        }
    }
}
