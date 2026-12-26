// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The judgment of a version that has just taken every call over, while the one
//! before it is still up beside it.
//!
//! The hold is judged in parts, each of an hour at most and one after the
//! other. A part tells of a class by [`Seen::says`], as any hour does: too few
//! calls, a number too close to the promise, or a pod that Prometheus did not
//! read tell nothing. The version does worse where a part says that a promise is
//! missed, unless the version before it missed that one too when it was last
//! judged. Where nothing tells of that one, it passed its proof with the
//! promise.
//!
//! As [`super::Watch`] does, it asks beside the keeper's ticks. Every part can be
//! asked for again as long as Prometheus has it, so a keeper that starts again
//! comes to the same.

use std::time::Duration;

use tenir_record::Name;
use tenir_record::model::{ModelPhase, ModelVersion, PlacedModel};
use tenir_record::values::Timestamp;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::{Asked, Judged, Prometheus, Seen, WINDOW, Why, at, judge, time};

/// How long after a part is over Prometheus surely has all of it.
const SETTLES: Duration = Duration::from_secs(60);
/// How soon it is asked again when it did not answer.
const AGAIN_AFTER: Duration = Duration::from_secs(60);
/// How many hours before the switch are looked at for what the older version
/// did.
const BACK: i64 = 24;
/// A hold has two parts at least, so that what the first one lacks calls for,
/// the next can tell.
const PARTS: u32 = 2;

/// A hold, and the two versions of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Hold {
    /// The model as if the version that took over were its only one.
    pub newer: PlacedModel,
    /// The same with the one before it.
    pub older: PlacedModel,
    /// When that one's proof was over.
    pub proven: Option<Timestamp>,
    /// When the first caller got to the newer version.
    pub opened: Timestamp,
    /// When all of them had.
    pub since: Timestamp,
    /// How long the hold lasts.
    pub lasts: Duration,
}

/// What a part of a hold told.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub from: Timestamp,
    pub to: Timestamp,
    pub judged: Judged,
    /// The classes that do worse than before.
    pub worse: Vec<Worse>,
}

/// A class whose promise the newer version misses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worse {
    pub class: Name,
    /// The last hour that told of it under the version before, which kept its
    /// promise in it. Nothing where no hour did.
    pub before: Option<Seen>,
}

fn after(from: &Timestamp, by: Duration) -> Timestamp {
    time(at(from).saturating_add(i64::try_from(by.as_millis()).unwrap_or(i64::MAX)))
}

impl Hold {
    /// When it is over.
    pub fn until(&self) -> Timestamp {
        after(&self.since, self.lasts)
    }

    /// How long a part is.
    fn part(&self) -> Duration {
        WINDOW.min(self.lasts / PARTS)
    }

    /// How many parts it has.
    pub fn parts(&self) -> usize {
        let of = self.part().as_millis();
        let all = self.lasts.as_millis().checked_div(of).unwrap_or(0);
        usize::try_from(all).unwrap_or(0)
    }

    /// From when to when part `n` is, counted from 0.
    fn nth(&self, n: usize) -> (Timestamp, Timestamp) {
        let n = u32::try_from(n).unwrap_or(u32::MAX);
        let from = after(&self.since, self.part().saturating_mul(n));
        (from, after(&from, self.part()))
    }

    async fn judge(self, prometheus: Prometheus, n: usize) -> Result<Part, Why> {
        let (from, to) = self.nth(n);
        let Some(asked) = Asked::of(&serving(&self.newer), |_| Some(from)) else {
            return Err(Why::NoRouter(self.newer.workload().to_string()));
        };
        let judged = answered(judge(&prometheus, &asked, Some(to)).await)?;
        let mut worse = Vec::new();
        let mut hours = Vec::new();
        if let Ok(seen) = &judged {
            let missed = asked.promised().filter(|c| seen.says(c) == Some(false));
            for class in missed {
                let mut had = self.older.classes.iter();
                if !had.any(|c| c.name == *class && c.promise.slo().is_some()) {
                    continue;
                }
                let before = self.before(&prometheus, class, &mut hours).await?;
                if before.as_ref().is_none_or(|(kept, _)| *kept) {
                    worse.push(Worse {
                        class: class.clone(),
                        before: before.map(|(_, hour)| hour),
                    });
                }
            }
        }
        Ok(Part {
            from,
            to,
            judged,
            worse,
        })
    }

    /// Whether the older version kept the promise of `class` in the last hour
    /// before the switch that tells, and that hour. `hours` are those that were
    /// asked for already, from the last one.
    async fn before(
        &self,
        prometheus: &Prometheus,
        class: &Name,
        hours: &mut Vec<Judged>,
    ) -> Result<Option<(bool, Seen)>, Why> {
        let Some(asked) = Asked::of(&serving(&self.older), |_| self.proven) else {
            return Ok(None);
        };
        let hour = i64::try_from(WINDOW.as_millis()).unwrap_or(i64::MAX);
        for n in 0..BACK {
            let to = at(&self.opened) - n * hour;
            if self.proven.is_some_and(|proven| at(&proven) >= to) {
                break;
            }
            let nth = usize::try_from(n).unwrap_or(usize::MAX);
            if hours.len() <= nth {
                hours.push(answered(judge(prometheus, &asked, Some(time(to))).await)?);
            }
            let seen = hours.get(nth).and_then(|hour| hour.as_ref().ok());
            if let Some((kept, seen)) = seen.and_then(|seen| Some((seen.says(class)?, seen))) {
                return Ok(Some((kept, seen.clone())));
            }
        }
        Ok(None)
    }
}

/// `model` with its version answering callers: what is asked of one that does
/// so no more is asked of the time when it did.
fn serving(model: &PlacedModel) -> PlacedModel {
    let mut model = model.clone();
    let serves = |version: &mut ModelVersion| version.phase = ModelPhase::Serving;
    model.versions.iter_mut().for_each(serves);
    model
}

/// What Prometheus answered, or why it has to be asked again.
fn answered(judged: Judged) -> Result<Judged, Why> {
    match judged {
        Err(blind) if !blind.why.is_of_the_numbers() => Err(blind.why),
        judged => Ok(judged),
    }
}

/// What is known of one hold. The keeper loses it when it stops, and asks again.
#[derive(Debug, Default)]
pub struct Held {
    of: Option<Hold>,
    parts: Vec<Part>,
    asking: Option<JoinHandle<Result<Part, Why>>>,
    /// When it was asked last, and got no answer.
    failed: Option<(Instant, Why)>,
}

impl Held {
    /// The parts of `hold` that are judged, and why the next one is not, where
    /// Prometheus does not answer. It never waits for an answer: a part that is
    /// over by `now` is asked for beside the tick.
    pub async fn look(
        &mut self,
        prometheus: &Prometheus,
        hold: &Hold,
        now: Timestamp,
    ) -> (&[Part], Option<&Why>) {
        if self.of.as_ref() != Some(hold) {
            *self = Self::default();
            self.of = Some(hold.clone());
        }
        if self.asking.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(asking) = self.asking.take()
        {
            match asking.await {
                Ok(Ok(part)) => {
                    self.failed = None;
                    self.parts.push(part);
                }
                Ok(Err(why)) => self.failed = Some((Instant::now(), why)),
                // One that broke off is asked for again.
                Err(_) => {}
            }
        }
        let next = self.parts.len();
        let is_over = || at(&now) >= at(&after(&hold.nth(next).1, SETTLES));
        let failed = self.failed.as_ref();
        let waits = failed.is_some_and(|(at, _)| at.elapsed() < AGAIN_AFTER);
        if self.asking.is_none() && next < hold.parts() && !waits && is_over() {
            let judging = hold.clone().judge(prometheus.clone(), next);
            self.asking = Some(tokio::spawn(judging));
        }
        (&self.parts, self.failed.as_ref().map(|(_, why)| why))
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(asking) = &self.asking {
            asking.abort();
        }
    }
}
