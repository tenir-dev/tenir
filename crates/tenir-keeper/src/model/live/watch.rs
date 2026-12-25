// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The judgment of one model beside the keeper's ticks. A tick starts it and a
//! later one takes what it said, so a Prometheus that hangs holds up nothing.
//!
//! The last hour until now says how a model does. When it cannot tell of a
//! class, or a promise is not kept in it, the hours of the clock before it are
//! judged too, one after the other: 13:00 to 14:00, then 12:00 to 13:00. None
//! overlaps another, and each is asked for once. So nothing of it is written
//! down: a keeper that starts again asks for the same hours.

use std::collections::BTreeMap;
use std::time::Duration;

use tenir_record::values::Timestamp;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::{Asked, Blind, Judged, Prometheus, Seen, WINDOW, Why, at, judge, time};

/// How long an answer is used before Prometheus is asked again: an hour's
/// numbers change little in it.
const AGAIN_AFTER: Duration = Duration::from_secs(300);
/// How soon it is asked again when Tenir could not see.
const BLIND_AGAIN_AFTER: Duration = Duration::from_secs(60);

/// How many hours of the clock are looked at, the last ones.
const BACK: i64 = 24;
/// How many of them that could be judged tell that a promise is not kept, or
/// is again.
pub const IN_A_ROW: usize = 2;
/// How long after an hour is over Prometheus surely has all of it, in
/// thousandths of a second.
const SETTLES: i64 = 60_000;

/// What was found of one model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Looked {
    /// The hour until Prometheus was asked, or why Tenir cannot see.
    pub now: Judged,
    /// The hours of the clock before it that were judged, from the last one, as
    /// far back as was needed.
    pub hours: Vec<Seen>,
    /// Whether Prometheus answered for all of those that were needed.
    pub whole: bool,
}

/// The hours of the clock that were judged, by their ends.
type Hours = BTreeMap<i64, Option<Seen>>;

/// What is known of one model. The keeper loses it when it stops, and asks
/// again.
#[derive(Debug, Default)]
pub struct Watch {
    asked: Option<Asked>,
    asking: Option<JoinHandle<(Looked, Hours)>>,
    began: Option<Instant>,
    said: Option<Looked>,
    hours: Hours,
    /// The last time Tenir could see, or else the first time it could not.
    blind: Option<Timestamp>,
}

impl Watch {
    /// The last answer about `asked`, or nothing before the first. It never
    /// waits for one: when the last is old, it starts the next and gives the
    /// old one. `now` is the keeper's time. With `in_a_row`, the hours before
    /// it are looked at though every promise is kept in the last.
    pub async fn look(
        &mut self,
        prometheus: &Prometheus,
        asked: &Asked,
        in_a_row: bool,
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
                self.take(said, now);
            }
        }
        let wait = match &self.said {
            Some(Looked {
                now: Ok(_),
                whole: true,
                ..
            }) => AGAIN_AFTER,
            _ => BLIND_AGAIN_AFTER,
        };
        let due = self.began.is_none_or(|began| began.elapsed() >= wait);
        if self.asking.is_none() && due {
            self.began = Some(Instant::now());
            let (prometheus, asked) = (prometheus.clone(), asked.clone());
            let hours = self.hours.clone();
            self.asking = Some(tokio::spawn(async move {
                look(&prometheus, &asked, in_a_row, hours).await
            }));
        }
        self.said.as_ref()
    }

    /// Keeps an answer. One that does not say since when Tenir is blind has
    /// the last time that it was not, or that of the first such answer.
    fn take(&mut self, mut said: Looked, now: &Timestamp) {
        match &mut said.now {
            Ok(seen) => self.blind = Some(seen.to),
            Err(blind) => {
                let first = self.blind.get_or_insert(*now);
                blind.since.get_or_insert(*first);
            }
        }
        self.said = Some(said);
    }
}

/// Judges the last hour, and of those before it as many as it takes: for each
/// class with a promise the last that could be judged, and [`IN_A_ROW`] of them
/// where that one missed, or with `in_a_row`.
async fn look(
    prometheus: &Prometheus,
    asked: &Asked,
    in_a_row: bool,
    mut known: Hours,
) -> (Looked, Hours) {
    let clock = match prometheus.now().await {
        Ok(clock) => clock,
        // The hours that were judged are over, and stay as they were.
        Err(why) => {
            let looked = Looked {
                now: Err(Blind::from(why)),
                hours: known.values().rev().flatten().cloned().collect(),
                whole: false,
            };
            return (looked, known);
        }
    };
    let now = judge(prometheus, asked, Some(clock)).await;
    let clock = at(&clock);
    let hour = i64::try_from(WINDOW.as_millis()).unwrap_or(i64::MAX);
    let last = (clock - SETTLES).div_euclid(hour) * hour;
    known.retain(|end, _| *end > last - BACK * hour);
    let (mut hours, mut whole) = (Vec::new(), true);
    let mut ends = (0..BACK).map(|n| last - n * hour);
    while let Some(end) = ends.next().filter(|end| asked.serves_before(*end))
        && !is_enough(asked, now.as_ref().ok(), &hours, in_a_row)
    {
        let seen = match known.get(&end) {
            Some(seen) => seen.clone(),
            None => match judge(prometheus, asked, Some(time(end))).await {
                Ok(seen) => Some(seen),
                // What Prometheus did not read then, it never will have.
                Err(blind) if blind.why.is_of_the_model() => None,
                // It may have been the answer alone.
                Err(blind) if matches!(blind.why, Why::NoSense(_)) => continue,
                Err(_) => {
                    whole = false;
                    break;
                }
            },
        };
        known.insert(end, seen.clone());
        hours.extend(seen);
    }
    (Looked { now, hours, whole }, known)
}

/// Whether `now` and the `hours` before it tell of each class how it does.
fn is_enough(asked: &Asked, now: Option<&Seen>, hours: &[Seen], in_a_row: bool) -> bool {
    asked.promised().all(|class| {
        let mut says = hours.iter().filter_map(|seen| seen.says(class));
        let last = now.and_then(|now| now.says(class));
        let last = last.or_else(|| says.clone().next());
        (last == Some(true) && !in_a_row) || says.nth(IN_A_ROW - 1).is_some()
    })
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(asking) = &self.asking {
            asking.abort();
        }
    }
}
