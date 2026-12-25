// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The judgment of one model beside the keeper's ticks. A tick starts it and a
//! later one takes what it said, so a Prometheus that hangs holds up nothing.
//!
//! The last hour until now says how a model does. When it cannot tell of a
//! class, or a promise is not kept in it, the hours of the clock before it are
//! judged too, one after the other: 13:00 to 14:00, then 12:00 to 13:00. None
//! overlaps another, none is left out, and each is asked for once. So nothing
//! of it is written down: a keeper that starts again asks for the same hours.
//!
//! What an hour says is decided as it is judged, by [`Seen::says`] alone, and
//! stands for as long as no later one says something else.

use std::collections::BTreeMap;
use std::time::Duration;

use tenir_record::Name;
use tenir_record::values::Timestamp;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::{Asked, Blind, Judged, Prometheus, Seen, WINDOW, at, judge, time};

/// How long an answer is used before Prometheus is asked again: an hour's
/// numbers change little in it.
const AGAIN_AFTER: Duration = Duration::from_secs(300);
/// How soon it is asked again when Tenir could not see.
const BLIND_AGAIN_AFTER: Duration = Duration::from_secs(60);

/// How many hours of the clock are looked at, the last ones.
const BACK: i64 = 24;
/// How many where the record has a question about a class that was judged in
/// none of those: fewer than Prometheus keeps.
const BACK_TO_A_QUESTION: i64 = 14 * 24;
/// How many of them that could be judged tell that a promise is not kept, or
/// is again.
pub const IN_A_ROW: usize = 2;
/// How long after an hour is over Prometheus surely has all of it, in
/// thousandths of a second.
const SETTLES: i64 = 60_000;

/// What the record has of a model's promises.
#[derive(Debug, Clone, Default)]
pub struct Before {
    /// Whether a question about them is open.
    pub is_open: bool,
    /// When each class was last asked about.
    pub asked: Vec<(Name, Timestamp)>,
}

/// What was found of one model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Looked {
    /// The hour until Prometheus was asked, or why Tenir cannot see.
    pub now: Judged,
    /// The last such hour that told of a class, for each that one told of. It
    /// stands while Tenir cannot see.
    pub told: Vec<(Name, Seen)>,
    /// The hours of the clock before it that were judged, from the last one, as
    /// far back as was needed. One that is left out between two was looked at,
    /// and could not be judged.
    pub hours: Vec<Seen>,
    /// Whether all of those that were needed were looked at, when Prometheus
    /// last answered for them.
    pub whole: bool,
}

impl Looked {
    /// Whether the promise of `class` was kept in the last hour that tells, and
    /// that hour.
    pub fn last(&self, class: &Name) -> Option<(bool, &Seen)> {
        let of = |hour: &'_ Seen| hour.says(class);
        if let Some((kept, now)) = self.now.as_ref().ok().and_then(|now| Some((of(now)?, now))) {
            return Some((kept, now));
        }
        let told = self.told.iter().filter(|(of, _)| of == class);
        let told = told.map(|(_, hour)| hour).chain(&self.hours);
        let told = told.filter_map(|hour| Some((of(hour)?, hour)));
        told.max_by_key(|(_, hour)| at(&hour.to))
    }
}

/// The hours of the clock that were judged, by their ends.
type Hours = BTreeMap<i64, Option<Seen>>;

/// What Prometheus said: the hour until now, and the hours of the clock with
/// whether all that were needed are there.
#[derive(Debug)]
struct Said {
    now: Judged,
    hours: Vec<Seen>,
    whole: bool,
}

/// What is known of one model. The keeper loses it when it stops, and asks
/// again.
#[derive(Debug, Default)]
pub struct Watch {
    asked: Option<Asked>,
    asking: Option<JoinHandle<(Said, Hours)>>,
    began: Option<Instant>,
    looked: Option<Looked>,
    /// Whether Prometheus had all of the last answer.
    sees: bool,
    hours: Hours,
    /// The last time Tenir could see, or else the first time it could not.
    blind: Option<Timestamp>,
}

impl Watch {
    /// The last answer about `asked`, or nothing before the first. It never
    /// waits for one: when the last is old, it starts the next and gives the
    /// old one. `now` is the keeper's time. `before` says how far back the
    /// hours are needed.
    pub async fn look(
        &mut self,
        prometheus: &Prometheus,
        asked: &Asked,
        before: &Before,
        now: &Timestamp,
    ) -> Option<&Looked> {
        if self.asked.as_ref() != Some(asked) {
            // What is asked of the other one ends with it.
            *self = Self::default();
            self.asked = Some(asked.clone());
        }
        if self.asking.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(asking) = self.asking.take()
        {
            // One that broke off is asked again when the next is due.
            if let Ok((said, hours)) = asking.await {
                self.hours = hours;
                self.take(asked, said, now);
            }
        }
        let wait = if self.sees {
            AGAIN_AFTER
        } else {
            BLIND_AGAIN_AFTER
        };
        let due = self.began.is_none_or(|began| began.elapsed() >= wait);
        if self.asking.is_none() && due {
            self.began = Some(Instant::now());
            let (prometheus, asked) = (prometheus.clone(), asked.clone());
            let (before, hours) = (before.clone(), self.hours.clone());
            self.asking = Some(tokio::spawn(async move {
                look(&prometheus, &asked, &before, hours).await
            }));
        }
        self.looked.as_ref()
    }

    /// Keeps an answer beside what the ones before it told, which stands where
    /// this one does not tell. One that does not say since when Tenir is blind
    /// has the last time that it was not, or that of the first such answer.
    fn take(&mut self, asked: &Asked, said: Said, now: &Timestamp) {
        let Said {
            now: mut judged,
            hours,
            whole,
        } = said;
        self.sees = judged.is_ok() && whole;
        let last = self.looked.take();
        // Without one, nobody has looked at any hour yet.
        let last = last.map(|last| (last.told, last.hours, last.whole));
        let (mut told, before, was_whole) = last.unwrap_or_default();
        match &mut judged {
            Ok(seen) => {
                self.blind = Some(*now);
                for class in asked.promised().filter(|class| seen.says(class).is_some()) {
                    told.retain(|(of, _)| of != class);
                    told.push((class.clone(), seen.clone()));
                }
            }
            Err(blind) => {
                let first = self.blind.get_or_insert(*now);
                blind.since.get_or_insert(*first);
            }
        }
        let stands = !whole && (was_whole || hours.is_empty());
        self.looked = Some(Looked {
            now: judged,
            told,
            hours: if stands { before } else { hours },
            whole: whole || was_whole,
        });
    }
}

/// Judges the last hour, and of those before it as many as [`is_enough`] says.
async fn look(
    prometheus: &Prometheus,
    asked: &Asked,
    before: &Before,
    mut known: Hours,
) -> (Said, Hours) {
    let clock = match prometheus.now().await {
        Ok(clock) => clock,
        Err(why) => {
            let said = Said {
                now: Err(Blind::from(why)),
                hours: Vec::new(),
                whole: false,
            };
            return (said, known);
        }
    };
    let now = judge(prometheus, asked, Some(clock)).await;
    let clock = at(&clock);
    let hour = i64::try_from(WINDOW.as_millis()).unwrap_or(i64::MAX);
    let last = (clock - SETTLES).div_euclid(hour) * hour;
    known.retain(|end, _| *end > last - BACK_TO_A_QUESTION * hour);
    let (mut hours, mut whole) = (Vec::new(), true);
    for n in 0..BACK_TO_A_QUESTION {
        let end = last - n * hour;
        // One that began before the model was open is no whole hour of it.
        let is_open = asked.open_from(end - hour) == end - hour;
        if !is_open || is_enough(asked, before, now.as_ref().ok(), &hours, (n, end)) {
            break;
        }
        let seen = match known.get(&end) {
            Some(seen) => seen.clone(),
            None => match judge(prometheus, asked, Some(time(end))).await {
                Ok(seen) => Some(seen),
                // What Prometheus did not read then, it never will have.
                Err(blind) if blind.why.is_of_the_model() => None,
                Err(_) => {
                    whole = false;
                    break;
                }
            },
        };
        known.insert(end, seen.clone());
        hours.extend(seen);
    }
    (Said { now, hours, whole }, known)
}

/// Whether `now` and the `hours` before it tell of each class what there is to
/// know, when `n` hours were looked at and the next one ends at `end`: how it
/// does, since when a promise is not kept, and whether one is again that was
/// asked about.
fn is_enough(
    asked: &Asked,
    before: &Before,
    now: Option<&Seen>,
    hours: &[Seen],
    (n, end): (i64, i64),
) -> bool {
    asked.promised().all(|class| {
        let says: Vec<bool> = hours.iter().filter_map(|seen| seen.says(class)).collect();
        let last = now.and_then(|now| now.says(class));
        match last.or(says.first().copied()) {
            Some(true) => !before.is_open || says.len() >= IN_A_ROW || n >= BACK,
            Some(false) => says.contains(&true) || n >= BACK,
            None => {
                let mut all = before.asked.iter().filter(|(of, _)| of == class);
                n >= BACK && all.all(|(_, asked)| end <= at(asked))
            }
        }
    })
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(asking) = &self.asking {
            asking.abort();
        }
    }
}
