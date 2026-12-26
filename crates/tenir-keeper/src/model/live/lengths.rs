// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How long the calls of a model were on a day: what a proof sends it, held
//! against what its callers do.
//!
//! A server counts the tokens of each prompt and of each answer, all classes
//! together. So a model with one class has its lengths from there, and calls that
//! named no class are among them. A router
//! knows the class of a call and how many bytes it has. Where there are several
//! classes, those are turned into tokens by what a byte came to over all calls
//! of that day, which is an estimate ([`Day::estimated`]). How long the answers
//! of one class are is not known then.
//!
//! A histogram says only between which two edges a length is, and those are far
//! apart. The sum of all lengths narrows that down, and what is left is given
//! from both sides: nobody is told of a difference that the edges alone make.
//!
//! These are the days of the clock, in UTC. The last two that are over are read,
//! each once. Nothing of it is written down: a keeper that starts again asks for
//! the same days.

use std::collections::BTreeMap;
use std::time::Duration;

use tenir_record::Name;
use tenir_record::values::Timestamp;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::counted::{Looks, Page, pages};
use super::prometheus::{Prometheus, Series};
use super::watch::{AGAIN_AFTER, BLIND_AGAIN_AFTER, SETTLES};
use super::{Asked, BLIND_AFTER, Between, Blind, IN_A_ROW, WITHIN, Why, at, queries, time};

/// A day, in thousandths of a second.
const DAY: i64 = 24 * 3_600_000;

/// How long some calls were, in tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lengths {
    pub calls: u64,
    /// What one in a hundred is no longer than.
    pub shortest: Between<f64>,
    /// What half of them are no longer than.
    pub half: Between<f64>,
    /// What 99 in a hundred are no longer than.
    pub longest: Between<f64>,
}

impl Lengths {
    /// All that a length can be of these calls or of those of `other`, another
    /// day's.
    pub fn and(self, other: Self) -> Self {
        let either = |one: Between<f64>, other: Between<f64>| Between {
            least: one.least.min(other.least),
            most: one.most.max(other.most),
        };
        Self {
            calls: self.calls + other.calls,
            shortest: either(self.shortest, other.shortest),
            half: either(self.half, other.half),
            longest: either(self.longest, other.longest),
        }
    }
}

/// What the callers of a model sent on a day.
#[derive(Debug, Clone, PartialEq)]
pub struct Day {
    pub from: Timestamp,
    pub to: Timestamp,
    /// The prompts of each class, in the order of the model's. Nothing for one
    /// that nothing can be told of.
    pub prompts: Vec<(Name, Option<Lengths>)>,
    /// They were counted in bytes.
    pub estimated: bool,
    /// The answers of a model with one class.
    pub answers: Option<Lengths>,
    /// How long the longest call was, prompt and answer together, of all
    /// classes. The servers count the two apart, so at most it is the longest
    /// prompt with the longest answer.
    pub longest: Option<Between<f64>>,
}

/// How many of some calls were how long.
#[derive(Debug, Clone, PartialEq)]
struct Histogram {
    /// Each step from its shortest length to its longest, and how many are in
    /// it.
    steps: Vec<(Between<f64>, u64)>,
    sum: f64,
    calls: u64,
}

#[allow(clippy::cast_precision_loss)]
fn float(n: u64) -> f64 {
    n as f64
}

impl Histogram {
    /// `up_to` says how many are no longer than each edge. No call is longer
    /// than `most`.
    fn of(up_to: &BTreeMap<String, u64>, sum: u64, most: f64) -> Option<Self> {
        let edges = up_to.iter();
        let edges = edges.filter_map(|(le, calls)| Some((le.parse::<f64>().ok()?, *calls)));
        let mut edges: Vec<(f64, u64)> = edges.collect();
        edges.sort_by(|a, b| a.0.total_cmp(&b.0));
        let calls = edges.last().filter(|(le, _)| le.is_infinite())?.1;
        let (mut steps, mut before, mut below) = (Vec::new(), 0, 0.0_f64);
        for (le, up_to) in edges {
            // The series of a page are written while calls go on.
            let up_to = up_to.clamp(before, calls);
            let to = if le.is_infinite() {
                most.max(below + 1.0)
            } else {
                le
            };
            let of = Between {
                least: below + 1.0,
                most: to,
            };
            steps.push((of, up_to - before));
            (before, below) = (up_to, to);
        }
        let all = |of: fn(&Between<f64>) -> f64| -> f64 {
            steps.iter().map(|(step, n)| of(step) * float(*n)).sum()
        };
        let sum = float(sum).clamp(all(|s| s.least), all(|s| s.most));
        (calls > 0).then_some(Self { steps, sum, calls })
    }

    /// What `percent` in a hundred of them are no longer than. All the others
    /// are at least as long as their steps begin, and at most as long as those
    /// end, so the sum leaves only so much for the ones around it.
    fn at(&self, percent: u64) -> Between<f64> {
        let nth = (self.calls * percent).div_ceil(100).max(1);
        let mut before = 0;
        for (at, (step, calls)) in self.steps.iter().enumerate() {
            if before + calls < nth {
                before += calls;
                continue;
            }
            let others = |of: fn(&Between<f64>) -> f64, in_it: u64| -> f64 {
                let steps = self.steps.iter().enumerate();
                let steps = steps.filter(|(n, _)| *n != at);
                let others: f64 = steps.map(|(_, (step, n))| of(step) * float(*n)).sum();
                others + of(step) * float(in_it)
            };
            let (up_to_it, from_it) = (nth - before, before + calls - nth + 1);
            let most = (self.sum - others(|s| s.least, up_to_it - 1)) / float(from_it);
            let least = (self.sum - others(|s| s.most, from_it - 1)) / float(up_to_it);
            let least = least.clamp(step.least, step.most);
            return Between {
                least,
                most: most.clamp(least, step.most),
            };
        }
        let most = self.steps.last().map_or(0.0, |(step, _)| step.most);
        Between { least: most, most }
    }

    /// The same in tokens, of which one of these is `each`, and no call has more
    /// than `most`.
    fn lengths(&self, each: f64, most: f64) -> Lengths {
        let at = |percent| {
            let of = self.at(percent);
            Between {
                least: (of.least * each).min(most),
                most: (of.most * each).min(most),
            }
        };
        Lengths {
            calls: self.calls,
            shortest: at(1),
            half: at(50),
            longest: at(99),
        }
    }

    /// The last step that has one of them.
    fn last(&self) -> Option<Between<f64>> {
        let mut steps = self.steps.iter().rev();
        steps.find(|(_, calls)| *calls > 0).map(|(step, _)| *step)
    }

    fn mean(&self) -> f64 {
        self.sum / float(self.calls)
    }
}

/// What the pages of an answer counted in a day.
struct Counted(Vec<(Page, (Option<usize>, usize))>);

impl Counted {
    fn of(answer: Vec<Series>, start: i64, end: i64) -> Result<Self, Why> {
        let mut pages: Vec<Page> = pages(answer)?.into_iter().map(|(_, page)| page).collect();
        let looks = Looks::of(pages.iter());
        for page in &mut pages {
            page.born = looks.came_after(page, start);
        }
        let windows = pages.into_iter();
        let windows = windows.filter_map(|page| page.window(start, end).map(|w| (page, w)));
        Ok(Self(windows.collect()))
    }

    fn rises(&self) -> impl Iterator<Item = (&Series, u64)> {
        self.0.iter().flat_map(|(page, window)| page.rises(*window))
    }

    fn sum(&self, is: impl Fn(&Series) -> bool) -> u64 {
        let of_it = self.rises().filter(|(series, _)| is(series));
        of_it.map(|(_, rose)| rose).sum()
    }

    /// The histogram of the series that `is` names, whose sum is in those that
    /// `sum` does.
    fn histogram(
        &self,
        is: impl Fn(&Series) -> bool,
        sum: impl Fn(&Series) -> bool,
        most: f64,
    ) -> Option<Histogram> {
        let mut up_to: BTreeMap<String, u64> = BTreeMap::new();
        for (series, rose) in self.rises().filter(|(series, _)| is(series)) {
            *up_to.entry(series.label("le").to_owned()).or_default() += rose;
        }
        Histogram::of(&up_to, self.sum(sum), most)
    }
}

/// Whether two counts of the same calls are near enough to be of the same ones:
/// a tenth of them apart at most.
fn are_the_same(one: u64, other: u64) -> bool {
    one.abs_diff(other).saturating_mul(10) <= one.max(other)
}

/// What the answers of the servers and the routers say of the day before `end`.
/// No call is longer than `longest` tokens.
fn count(
    asked: &Asked,
    longest: u32,
    servers: Vec<Series>,
    routers: Vec<Series>,
    end: i64,
) -> Result<Day, Why> {
    let start = end - DAY;
    let servers = Counted::of(servers, start, end)?;
    let is = |name: &'static str| move |series: &Series| series.name() == name;
    let most = f64::from(longest);
    let all = servers.histogram(is(queries::PROMPTS), is(queries::PROMPTS_SUM), most);
    let answers = servers.histogram(is(queries::LENGTHS), is(queries::LENGTHS_SUM), most);
    let last = |of: &Option<Histogram>| of.as_ref().and_then(Histogram::last);
    let mut day = Day {
        from: time(start),
        to: time(end),
        prompts: Vec::new(),
        estimated: false,
        answers: None,
        longest: last(&all)
            .zip(last(&answers))
            .map(|(prompt, answer)| Between {
                least: prompt.least.max(answer.least),
                most: (prompt.most + answer.most).min(most),
            }),
    };
    if let [(class, ..)] = asked.classes.as_slice() {
        day.answers = answers.map(|answers| answers.lengths(1.0, most));
        day.prompts = vec![(class.clone(), all.map(|all| all.lengths(1.0, most)))];
        return Ok(day);
    }
    day.estimated = true;
    let routers = Counted::of(routers, start, end)?;
    let sizes = |of: Option<i32>, most: f64| {
        let of = of.map(|priority| priority.to_string());
        let is = |series: &Series| {
            series.name().is_empty() && of.as_ref().is_none_or(|of| series.label("priority") == of)
        };
        routers.histogram(
            |series| is(series) && !series.label("le").is_empty(),
            |series| is(series) && series.label("le").is_empty(),
            most,
        )
    };
    // What a byte came to, over all calls. Both have to have counted the same
    // ones for that.
    let each = all
        .zip(sizes(None, f64::MAX))
        .filter(|(tokens, bytes)| are_the_same(tokens.calls, bytes.calls))
        .map(|(tokens, bytes)| tokens.mean() / bytes.mean());
    let classes = asked.classes.iter();
    day.prompts = classes
        .map(|(class, _, priority)| {
            let of_it = each.and_then(|each| {
                let of_it = sizes(Some(*priority), most / each)?;
                Some(of_it.lengths(each, most))
            });
            (class.clone(), of_it)
        })
        .collect();
    Ok(day)
}

async fn read(
    prometheus: &Prometheus,
    asked: &Asked,
    longest: u32,
    end: i64,
) -> Result<Day, Blind> {
    let look = async {
        let versions: Vec<&str> = asked.versions.iter().map(|v| v.name.as_str()).collect();
        // A little more than the day: how high each counter was as it began.
        let back = Duration::from_millis(DAY.unsigned_abs() + BLIND_AFTER.unsigned_abs());
        let servers = queries::of_lengths(&asked.namespace, &versions, back);
        let servers = prometheus.ask(&servers, &time(end)).await?;
        let routers = if asked.classes.len() > 1 {
            let sizes = queries::of_sizes(&asked.namespace, &versions, &asked.names, back);
            prometheus.ask(&sizes, &time(end)).await?
        } else {
            Vec::new()
        };
        Ok(count(asked, longest, servers, routers, end)?)
    };
    prometheus.in_time(WITHIN, look).await
}

/// The last days that are over, from the last one, in all of which the model was
/// open. Of those in `known` nobody asks again.
async fn look(
    prometheus: &Prometheus,
    asked: &Asked,
    longest: u32,
    known: Vec<Day>,
) -> Result<Vec<Day>, Blind> {
    let clock = prometheus.now().await?;
    let last = (at(&clock) - SETTLES).div_euclid(DAY) * DAY;
    let mut days = Vec::new();
    for n in 0..IN_A_ROW {
        let end = last - i64::try_from(n).unwrap_or(i64::MAX).saturating_mul(DAY);
        if asked.open_from(end - DAY) != end - DAY {
            break;
        }
        let was = known.iter().find(|day| at(&day.to) == end);
        days.push(match was {
            Some(day) => day.clone(),
            None => read(prometheus, asked, longest, end).await?,
        });
    }
    Ok(days)
}

/// What is known of the days of one model, asked for beside the keeper's ticks.
#[derive(Debug, Default)]
pub struct Days {
    of: Option<(Asked, u32)>,
    asking: Option<JoinHandle<Result<Vec<Day>, Blind>>>,
    began: Option<Instant>,
    /// Why it could not see, the last time it asked.
    blind: Option<Why>,
    days: Vec<Day>,
}

impl Days {
    pub fn blind(&self) -> Option<&Why> {
        self.blind.as_ref()
    }

    /// The last days that are over, from the last one, as Prometheus last had
    /// them. It never waits for an answer. The version that serves takes calls of
    /// up to `longest` tokens.
    pub async fn look(&mut self, prometheus: &Prometheus, asked: &Asked, longest: u32) -> &[Day] {
        if self
            .of
            .as_ref()
            .is_none_or(|of| of != &(asked.clone(), longest))
        {
            // What is asked of the other one ends with it.
            *self = Self::default();
            self.of = Some((asked.clone(), longest));
        }
        if self.asking.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(asking) = self.asking.take()
        {
            match asking.await {
                Ok(Ok(days)) => (self.days, self.blind) = (days, None),
                Ok(Err(blind)) => self.blind = Some(blind.why),
                Err(_) => {}
            }
        }
        let wait = if self.blind.is_none() {
            AGAIN_AFTER
        } else {
            BLIND_AGAIN_AFTER
        };
        let due = self.began.is_none_or(|began| began.elapsed() >= wait);
        if self.asking.is_none() && due {
            self.began = Some(Instant::now());
            let (prometheus, asked) = (prometheus.clone(), asked.clone());
            let known = self.days.clone();
            self.asking = Some(tokio::spawn(async move {
                look(&prometheus, &asked, longest, known).await
            }));
        }
        &self.days
    }
}

impl Drop for Days {
    fn drop(&mut self) {
        if let Some(asking) = &self.asking {
            asking.abort();
        }
    }
}

#[cfg(test)]
mod tests;
