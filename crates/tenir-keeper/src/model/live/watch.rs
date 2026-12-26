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

use super::{Asked, Blind, Judged, Pods, Prometheus, Seen, Stood, Verdict, Why, at, judge, time};

/// How long an answer is used before Prometheus is asked again: an hour's
/// numbers change little in it.
pub(super) const AGAIN_AFTER: Duration = Duration::from_secs(300);
/// How soon it is asked again when Tenir could not see.
pub(super) const BLIND_AGAIN_AFTER: Duration = Duration::from_secs(60);

/// How many hours of the clock are looked at, the last ones.
const BACK: i64 = 24;
/// How many of them that could be judged tell that a promise is not kept, or
/// is again, and how many that could not that a model is in trouble.
pub const IN_A_ROW: usize = 2;
/// For how long a model is open before its numbers are looked at, in
/// thousandths of a second.
const LEAST: i64 = 60_000;
/// How long after an hour is over Prometheus surely has all of it, in
/// thousandths of a second.
pub(super) const SETTLES: i64 = 60_000;

/// What was found of one model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Looked {
    /// The hour until Prometheus was asked, or why Tenir cannot see.
    pub now: Judged,
    /// The last such hour that told of a class, for each that one told of. It
    /// stands while Tenir cannot see.
    pub told: Vec<(Name, Seen)>,
    /// The hours of the clock before it, from the last one, each with its end,
    /// as far back as was needed. Of one that could not be judged it is why.
    pub hours: Vec<(Timestamp, Judged)>,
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
        let told = told.map(|(_, hour)| hour).chain(self.seen());
        let told = told.filter_map(|hour| Some((of(hour)?, hour)));
        told.max_by_key(|(_, hour)| at(&hour.to))
    }

    /// The hours of the clock that could be judged, from the last one.
    pub fn seen(&self) -> impl Iterator<Item = &Seen> {
        self.hours.iter().filter_map(|(_, hour)| hour.as_ref().ok())
    }

    /// Whether `class` could not be judged in two hours of the clock, one after
    /// the other, for a pod of the model that went away or was not read, and
    /// kept its promise in none since. That is no matter of the promise, and
    /// still no model that is kept.
    pub fn trouble(&self, class: &Name) -> Option<Trouble> {
        let mut all: Vec<(&Timestamp, bool, bool)> = Vec::new();
        for (to, hour) in &self.hours {
            if hour.as_ref().is_ok_and(|hour| hour.says(class).is_some()) {
                break;
            }
            all.extend(hindered(hour, class).map(|(went, failed)| (to, went, failed)));
        }
        let ((last, ..), (first, ..)) = (all.first()?, all.last()?);
        let is_over = self.last(class);
        let is_over = is_over.is_some_and(|(kept, hour)| kept && at(&hour.to) >= at(last));
        (all.len() >= IN_A_ROW && !is_over).then(|| Trouble {
            since: time(at(first) - HOUR),
            went: all.iter().any(|(_, went, _)| *went),
            failed: all.iter().any(|(.., failed)| *failed),
        })
    }
}

/// What keeps a class from being judged, hour after hour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trouble {
    pub since: Timestamp,
    /// A pod of the model went away or started again. If not, Prometheus does
    /// not read one.
    pub went: bool,
    /// More calls were late or failed than the promise lets.
    pub failed: bool,
}

/// Whether `hour` does not tell of `class` for a pod that went away, or else for
/// one that was not read, and whether its promise was missed then.
fn hindered(hour: &Judged, class: &Name) -> Option<(bool, bool)> {
    let seen = match hour {
        Ok(seen) => seen,
        // One that answered in that hour and no longer at its end went away.
        Err(Blind { since, why }) => match why {
            Why::RouterFails(_) => return Some((since.is_some(), false)),
            Why::NoRouter(_) => return since.map(|_| (true, false)),
            _ => return None,
        },
    };
    let (went, stood) = (seen.stood == Stood::No, seen.stood == Stood::Yes);
    let (is, failed) = match seen.of(class)?.verdict.as_ref()? {
        Verdict::Kept | Verdict::TooFew => (false, false),
        Verdict::Missed(_) => (!stood, true),
        // What a copy that went had counted last is lost, and that is no trouble.
        Verdict::Unseen(hole) if hole.of == Pods::Servers && seen.moved => (went, false),
        Verdict::Unseen(hole) => (went || hole.of != Pods::Door, false),
        _ => (went, false),
    };
    is.then_some((went, failed))
}

/// An hour, in thousandths of a second.
const HOUR: i64 = 3_600_000;

/// The hours of the clock that were looked at, by their ends.
type Hours = BTreeMap<i64, Judged>;

/// What Prometheus said: the hour until now, and the hours of the clock with
/// whether all that were needed are there.
#[derive(Debug)]
struct Said {
    now: Judged,
    hours: Vec<(Timestamp, Judged)>,
    whole: bool,
}

/// What is known of one model. The keeper loses it when it stops, and asks
/// again.
#[derive(Debug, Default)]
pub struct Watch {
    asked: Option<Asked>,
    asking: Option<JoinHandle<Option<(Said, Hours)>>>,
    began: Option<Instant>,
    looked: Option<Looked>,
    /// Whether Prometheus had all of the last answer.
    sees: bool,
    hours: Hours,
    /// The end of the last hour that Tenir saw, if it ever saw one.
    saw: Option<Timestamp>,
}

impl Watch {
    /// Whether an answer is on its way.
    pub fn is_asking(&self) -> bool {
        let asking = self.asking.as_ref();
        asking.is_some_and(|asking| !asking.is_finished())
    }

    /// The last answer about `asked`, or nothing before the first. It never
    /// waits for one: when the last is old, it starts the next and gives the
    /// old one, and nothing while the model is only just open. `is_open` says
    /// whether a question about its promises is, which two hours can take back.
    pub async fn look(
        &mut self,
        prometheus: &Prometheus,
        asked: &Asked,
        is_open: bool,
    ) -> Option<&Looked> {
        if self.asked.as_ref() != Some(asked) {
            // What is asked of the other one ends with it.
            *self = Self::default();
            self.asked = Some(asked.clone());
        }
        if self.asking.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(asking) = self.asking.take()
        {
            match asking.await {
                Ok(Some((said, hours))) => {
                    self.hours = hours;
                    self.take(asked, said);
                }
                // The model is only just open, so the next tick asks again.
                Ok(None) => self.began = None,
                // One that broke off is asked again when the next is due.
                Err(_) => {}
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
            let hours = self.hours.clone();
            self.asking = Some(tokio::spawn(async move {
                look(&prometheus, &asked, is_open, hours).await
            }));
        }
        self.looked.as_ref()
    }

    /// Keeps an answer beside what the ones before it told, which stands where
    /// this one does not tell. Since when Tenir is blind is said only where it
    /// could see before.
    fn take(&mut self, asked: &Asked, said: Said) {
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
        // Hours that were read are newer than those of the answers before.
        let (hours, whole) = if !whole && hours.is_empty() {
            (before, was_whole)
        } else {
            (hours, whole)
        };
        match &mut judged {
            Ok(seen) => {
                self.saw = Some(seen.to);
                for class in asked.promised().filter(|class| seen.says(class).is_some()) {
                    told.retain(|(of, _)| of != class);
                    told.push((class.clone(), seen.clone()));
                }
            }
            Err(blind) => {
                let seen = hours.iter().filter(|(_, hour)| hour.is_ok());
                let saw = seen.map(|(to, _)| *to).chain(self.saw);
                blind.since = saw.max_by_key(at);
            }
        }
        self.looked = Some(Looked {
            now: judged,
            told,
            hours,
            whole,
        });
    }
}

/// Judges the last hour, and of those before it as many as [`is_enough`] says.
/// Nothing while there is no time yet that counts.
async fn look(
    prometheus: &Prometheus,
    asked: &Asked,
    is_open: bool,
    mut known: Hours,
) -> Option<(Said, Hours)> {
    let clock = match prometheus.now().await {
        Ok(clock) => clock,
        Err(why) => {
            let said = Said {
                now: Err(Blind::from(why)),
                hours: Vec::new(),
                whole: false,
            };
            return Some((said, known));
        }
    };
    let least = at(&clock) - LEAST;
    if asked.open_from(least) > least {
        return None;
    }
    let now = judge(prometheus, asked, Some(clock)).await;
    let clock = at(&clock);
    let last = (clock - SETTLES).div_euclid(HOUR) * HOUR;
    known.retain(|end, _| *end > last - BACK * HOUR);
    let (mut hours, mut whole) = (Vec::new(), true);
    for n in 0..BACK {
        let end = last - n * HOUR;
        // One that began before the model was open is no whole hour of it.
        let is_whole = asked.open_from(end - HOUR) == end - HOUR;
        if !is_whole || is_enough(asked, is_open, now.as_ref().ok(), &hours) {
            break;
        }
        let judged = match known.get(&end) {
            Some(judged) => judged.clone(),
            None => judge(prometheus, asked, Some(time(end))).await,
        };
        // What Prometheus did not read then, it never will have.
        if matches!(&judged, Err(blind) if !blind.why.is_of_the_numbers()) {
            whole = false;
            break;
        }
        known.insert(end, judged.clone());
        hours.push((time(end), judged));
    }
    Some((Said { now, hours, whole }, known))
}

/// Whether `now` and the `hours` before it tell of each class what there is to
/// know: how it does, since when a promise is not kept, and whether one is again
/// that a question is open about.
fn is_enough(
    asked: &Asked,
    is_open: bool,
    now: Option<&Seen>,
    hours: &[(Timestamp, Judged)],
) -> bool {
    asked.promised().all(|class| {
        let hours = hours.iter().filter_map(|(_, hour)| hour.as_ref().ok());
        let says: Vec<bool> = hours.filter_map(|seen| seen.says(class)).collect();
        let last = now.and_then(|now| now.says(class));
        match last.or(says.first().copied()) {
            Some(true) => !is_open || says.len() >= IN_A_ROW,
            Some(false) => says.contains(&true),
            None => false,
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
