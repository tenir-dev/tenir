// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The judgment of a version that has just taken every call over, while the one
//! before it is still up beside it.
//!
//! The hold is judged in parts, each of an hour at most and one after the
//! other. The first begins once the version before had its time to end its
//! answers: a cache that is still cold is no regression. A part tells of a
//! class by [`Seen::says`], as any hour does: too few calls, a number too close
//! to the promise, or a pod that Prometheus did not read tell nothing.
//!
//! The version does worse where a part says that a class misses the looser of
//! what the two versions promise it ([`Slo::looser`]). So a promise that became
//! stricter sends nobody back to a slower version, and one that became looser is
//! not held against the new one. It is no regression either where the version
//! before missed the same when it was last judged, or where more calls came than
//! the new one was proven to carry, unless that one kept the promise with as many
//! ([`Comes`]).
//!
//! As [`super::Watch`] does, it asks beside the keeper's ticks. Every part can be
//! asked for again as long as Prometheus has it, so a keeper that starts again
//! comes to the same.

use std::collections::BTreeMap;
use std::time::Duration;

use tenir_record::Name;
use tenir_record::model::{ModelPhase, ModelVersion, PlacedModel};
use tenir_record::traffic::{Promise, Slo};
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
    /// From when on the numbers of that one are of its callers, and no more of its
    /// proof, which tries what it does not bear.
    pub open: Option<Timestamp>,
    /// The most calls of each class that the newer version was proven to carry
    /// with the copies that it has, in hundredths of a call a minute. A class is
    /// left out where its proof does not say.
    pub carries: BTreeMap<Name, u64>,
    /// When the first caller got to the newer version.
    pub opened: Timestamp,
    /// When all of them had.
    pub since: Timestamp,
    /// How long the hold lasts.
    pub lasts: Duration,
    /// How long nothing is judged at its start.
    pub settles: Duration,
}

/// What a part of a hold told.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub from: Timestamp,
    pub to: Timestamp,
    /// By what the newer version promises.
    pub judged: Judged,
    /// The classes that missed that.
    pub missed: Vec<Miss>,
}

impl Part {
    /// The classes that do worse than before.
    pub fn worse(&self) -> impl Iterator<Item = &Miss> {
        let missed = self.missed.iter();
        missed.filter(|miss| matches!(miss.comes, Comes::Worse(_)))
    }
}

/// A class whose promise the newer version misses.
#[derive(Debug, Clone, PartialEq)]
pub struct Miss {
    pub class: Name,
    /// The looser of what the two versions promise it.
    pub by: Slo,
    /// The part judged by that.
    pub seen: Seen,
    pub comes: Comes,
}

/// What a miss comes to.
#[derive(Debug, Clone, PartialEq)]
pub enum Comes {
    /// The version before kept the promise in this hour, the last one that tells
    /// of it. Nothing where no hour does: it passed its proof with the promise.
    Worse(Option<Seen>),
    /// The version before missed it as well.
    AsBefore,
    /// The version before promised the class nothing.
    New,
    /// Its own promise is stricter than that of the version before, and nothing
    /// says that it misses that one.
    Stricter,
    /// This class had so many calls, in hundredths of a call a minute, which are
    /// more than the version was proven to carry, and no hour says that the
    /// version before kept the promise with as many.
    Beyond { class: Name, had: u64, carries: u64 },
}

/// What `model` promises `class`.
pub fn promise<'a>(model: &'a PlacedModel, class: &Name) -> Option<&'a Slo> {
    let mut classes = model.classes.iter();
    classes.find(|c| c.name == *class)?.promise.slo()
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
        WINDOW.min(self.judges() / PARTS)
    }

    /// For how long of it the version is judged.
    fn judges(&self) -> Duration {
        self.lasts.saturating_sub(self.settles)
    }

    /// How many parts it has.
    pub fn parts(&self) -> usize {
        let of = self.part().as_millis();
        let all = self.judges().as_millis().checked_div(of).unwrap_or(0);
        usize::try_from(all).unwrap_or(0)
    }

    /// From when to when part `n` is, counted from 0.
    fn nth(&self, n: usize) -> (Timestamp, Timestamp) {
        let n = u32::try_from(n).unwrap_or(u32::MAX);
        let first = after(&self.since, self.settles);
        let from = after(&first, self.part().saturating_mul(n));
        (from, after(&from, self.part()))
    }

    /// Both versions with the looser of what they promise each class.
    fn by_the_looser(&self) -> (PlacedModel, PlacedModel) {
        let (mut newer, mut older) = (self.newer.clone(), self.older.clone());
        for of_class in &mut newer.classes {
            let theirs = older.classes.iter_mut().find(|c| c.name == of_class.name);
            if let Some(theirs) = theirs
                && let (Some(new), Some(old)) = (of_class.promise.slo(), theirs.promise.slo())
            {
                let by = new.looser(old);
                of_class.promise = Promise::Slo(by.clone());
                theirs.promise = Promise::Slo(by);
            }
        }
        (newer, older)
    }

    async fn judge(self, prometheus: Prometheus, n: usize) -> Result<Part, Why> {
        let (from, to) = self.nth(n);
        let asked = |model: &PlacedModel| {
            Asked::of(&serving(model), |_| Some(from))
                .ok_or_else(|| Why::NoRouter(model.workload().to_string()))
        };
        let own = asked(&self.newer)?;
        let judged = answered(judge(&prometheus, &own, Some(to)).await)?;
        let mut missed = Vec::new();
        let (newer, older) = self.by_the_looser();
        let misses: Vec<&Name> = match &judged {
            Ok(seen) => own
                .promised()
                .filter(|c| seen.says(c) == Some(false))
                .collect(),
            Err(_) => Vec::new(),
        };
        // The same time by the looser promises, where any is another one.
        let looser = if misses.is_empty() || newer == self.newer {
            judged.clone()
        } else {
            answered(judge(&prometheus, &asked(&newer)?, Some(to)).await)?
        };
        let mut hours = Vec::new();
        for class in misses {
            let seen = looser.as_ref().or(judged.as_ref());
            let (Some(by), Ok(seen)) = (promise(&newer, class), seen) else {
                continue;
            };
            let comes = if promise(&older, class).is_none() {
                Comes::New
            } else if looser.is_err() || seen.says(class) != Some(false) {
                Comes::Stricter
            } else {
                let beyond = self.beyond(seen);
                let before = self.before(&prometheus, &older, class, &beyond, &mut hours);
                match (before.await?, beyond.into_iter().next()) {
                    (Some((true, hour)), _) => Comes::Worse(Some(hour)),
                    (_, Some((class, had, carries))) => Comes::Beyond {
                        class,
                        had,
                        carries,
                    },
                    (Some((false, _)), None) => Comes::AsBefore,
                    (None, None) => Comes::Worse(None),
                }
            };
            missed.push(Miss {
                class: class.clone(),
                by: by.clone(),
                seen: seen.clone(),
                comes,
            });
        }
        Ok(Part {
            from,
            to,
            judged,
            missed,
        })
    }

    /// The classes that had more calls in `seen` than the newer version was
    /// proven to carry, with how many they had and how many that is. What a class
    /// promises does not matter: all of them wait for the same GPUs.
    fn beyond(&self, seen: &Seen) -> Vec<(Name, u64, u64)> {
        let carries = self.carries.iter();
        let had = carries.filter_map(|(class, carries)| {
            let had = a_minute(seen, class)?;
            (had > *carries).then(|| (class.clone(), had, *carries))
        });
        had.collect()
    }

    /// Whether `older`, the version before, kept what it promises `class` in the
    /// last hour before the switch that tells, and that hour. Where `beyond` has
    /// classes, that is the last one in which it did with as many calls of each
    /// of them. `hours` are those that were asked for already, from the last one.
    async fn before(
        &self,
        prometheus: &Prometheus,
        older: &PlacedModel,
        class: &Name,
        beyond: &[(Name, u64, u64)],
        hours: &mut Vec<Judged>,
    ) -> Result<Option<(bool, Seen)>, Why> {
        let Some(asked) = Asked::of(&serving(older), |_| self.open) else {
            return Ok(None);
        };
        let hour = i64::try_from(WINDOW.as_millis()).unwrap_or(i64::MAX);
        for n in 0..BACK {
            let to = at(&self.opened) - n * hour;
            if self.open.is_some_and(|open| at(&open) >= to) {
                break;
            }
            let nth = usize::try_from(n).unwrap_or(usize::MAX);
            if hours.len() <= nth {
                hours.push(answered(judge(prometheus, &asked, Some(time(to))).await)?);
            }
            let seen = hours.get(nth).and_then(|hour| hour.as_ref().ok());
            let Some((kept, seen)) = seen.and_then(|seen| Some((seen.says(class)?, seen))) else {
                continue;
            };
            let mut all = beyond.iter();
            let as_many = all.all(|(of, had, _)| a_minute(seen, of) >= Some(*had));
            if beyond.is_empty() || (kept && as_many) {
                return Ok(Some((kept, seen.clone())));
            }
        }
        Ok(None)
    }
}

/// How many calls of `class` came in `seen`, in hundredths of a call a minute.
fn a_minute(seen: &Seen, class: &Name) -> Option<u64> {
    let lasted = u64::try_from(at(&seen.to) - at(&seen.from)).ok()?;
    let gets = &seen.of(class)?.gets;
    let calls = gets.calls.least + gets.not_streamed + gets.unended;
    calls.saturating_mul(100 * 60_000).checked_div(lasted)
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
    /// Whether an answer is on its way.
    pub fn is_asking(&self) -> bool {
        let asking = self.asking.as_ref();
        asking.is_some_and(|asking| !asking.is_finished())
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    /// The hold of a model without classes.
    fn hold(lasts: u64, settles: u64) -> Hold {
        let model = PlacedModel {
            team: Name::new("growth").unwrap(),
            name: Name::new("answers").unwrap(),
            served_name: Name::new("answers").unwrap(),
            callers: Vec::new(),
            classes: Vec::new(),
            versions: Vec::new(),
            volume_size: None,
            stopped: false,
            scaling: None,
        };
        let since = Timestamp::parse("2026-12-24T12:00:00Z").unwrap();
        Hold {
            newer: model.clone(),
            older: model,
            open: None,
            carries: BTreeMap::new(),
            opened: since,
            since,
            lasts: Duration::from_secs(lasts * 60),
            settles: Duration::from_secs(settles * 60),
        }
    }

    /// Nothing of the time in which the caches are cold is judged, and all parts
    /// are over with the hold.
    #[test]
    fn the_first_part_begins_once_the_older_version_ended_its_answers() {
        let parts = |hold: &Hold| {
            let all = (0..hold.parts()).map(|n| hold.nth(n));
            all.map(|(from, to)| format!("{from} to {to}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            parts(&hold(120, 10)),
            [
                "2026-12-24T12:10:00Z to 2026-12-24T13:05:00Z",
                "2026-12-24T13:05:00Z to 2026-12-24T14:00:00Z",
            ]
        );
        assert_eq!(parts(&hold(240, 10)).len(), 3);
        assert!(parts(&hold(0, 0)).is_empty());
    }
}
