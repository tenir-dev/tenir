// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! From samples to numbers: what each counter of a page rose by, and whether
//! Prometheus saw the pod all the while. What it did not see is told here
//! ([`Page::unread`]), since a count that lacks it proves nothing.

use std::collections::{BTreeMap, BTreeSet};

use super::prometheus::{Sample, Series};
use super::queries::{LEVELS, OF_A_PAGE, UP};
use super::{BLIND_AFTER, Blind, Hole, Why, time};

/// What one pod says of itself, as one reader of it stored it.
#[derive(Debug, Default)]
pub struct Page {
    /// Whether each scrape of it worked.
    pub up: Vec<Sample>,
    pub series: Vec<Series>,
}

impl Page {
    /// When it was read, from the oldest.
    pub fn reads(&self) -> impl DoubleEndedIterator<Item = i64> + '_ {
        let good = |sample: &&Sample| sample.value > 0.0;
        self.up.iter().filter(good).map(|sample| sample.at)
    }

    fn times(&self) -> BTreeSet<i64> {
        let samples = self.series.iter().flat_map(|series| &series.samples);
        samples.map(|sample| sample.at).collect()
    }

    /// Where a count after `from` begins: the last time at or before it that
    /// the page had any of its series, or else the first one.
    pub fn begins(&self, from: i64) -> Option<i64> {
        let times = self.times();
        times.range(..=from).next_back().or(times.first()).copied()
    }

    /// Whether it was read before `at`, and had none of its series yet: they
    /// count from nothing then.
    fn had_none_before(&self, at: i64) -> bool {
        self.reads().any(|read| read < at)
    }

    /// When its process started again: one of its counters got lower.
    fn restarts(&self) -> BTreeSet<i64> {
        let times = self.times();
        let counters = self.series.iter();
        counters
            .filter(|series| !LEVELS.contains(&series.name()))
            .flat_map(|series| series.samples.windows(2))
            .filter(|two| two[1].value < two[0].value)
            .filter_map(|two| times.range(two[0].at + 1..).next().copied())
            .collect()
    }

    /// What each of its series rose by after `from` and until `to`.
    ///
    /// A counter starts again at zero with its process, and all of a page's
    /// do so at once. One that got lower shows it, and stands for the others,
    /// which can be higher again by then. A series that is not on the page at
    /// first counted nothing before: a router shows a class from its first
    /// call on.
    pub fn rises(&self, from: i64, to: i64) -> Vec<u64> {
        let start = self.begins(from);
        self.risen(
            start,
            start.is_some_and(|at| at > from && self.had_none_before(at)),
            to,
        )
    }

    /// The most that each can have risen by after `from`. A pod that was first
    /// read later may have counted all that it shows since then.
    pub fn at_most(&self, from: i64, to: i64) -> Vec<u64> {
        let start = self.begins(from);
        self.risen(start, start.is_some_and(|at| at > from), to)
    }

    fn risen(&self, start: Option<i64>, from_nothing: bool, to: i64) -> Vec<u64> {
        let Some(start) = start else {
            return vec![0; self.series.len()];
        };
        let restarts = self.restarts();
        let rise = |series: &Series| {
            let mut rose = 0.0;
            // Where the last sample was, and how high.
            let mut last = (start - 1, 0.0);
            for sample in series.samples.iter().filter(|sample| sample.at <= to) {
                if sample.at > start || sample.at == start && from_nothing {
                    let again = restarts.range(last.0 + 1..=sample.at).next().is_some();
                    rose += sample.value - if again { 0.0 } else { last.1 };
                }
                last = (sample.at, sample.value);
            }
            whole(rose)
        };
        self.series.iter().map(rise).collect()
    }

    /// How much more a level such as the calls in flight is at `to` than where
    /// a count after `from` begins. A pod that is gone at `end` has none.
    pub fn change(&self, level: &Series, from: i64, to: i64, end: i64) -> i64 {
        let times = self.times();
        let at = |time: Option<i64>| {
            let sample = level.samples.iter().find(|sample| Some(sample.at) == time);
            sample.map_or(0, |sample| {
                i64::try_from(whole(sample.value)).unwrap_or(i64::MAX)
            })
        };
        let start = self.begins(from);
        let began = start.filter(|at| *at <= from || !self.had_none_before(*at));
        let there = self
            .reads()
            .next_back()
            .is_some_and(|last| end - last <= BLIND_AFTER);
        let last = times.range(..=to).next_back().copied();
        at(last.filter(|_| there)).saturating_sub(at(began))
    }

    /// The last time after `from` in which the pod counted something that
    /// Prometheus never read, if there is one. A gap in between loses nothing
    /// when the same process was read before and after it, since it counts on.
    ///
    /// What it counted after its last scrape is lost with a pod that is gone
    /// or whose process started again: a little when all is well, and nobody
    /// knows how much.
    fn lost(&self, from: i64, to: i64) -> Option<(i64, i64)> {
        let tried = self.up.last().map(|sample| sample.at)?;
        if tried <= from {
            return None;
        }
        let Some(last) = self.reads().next_back() else {
            return Some((self.up.first().map_or(from, |first| first.at), to));
        };
        if to - last > BLIND_AFTER {
            return Some((last, to));
        }
        let again = self.restarts().range(from + 1..=to).next_back().copied();
        again.map(|again| {
            let before = self.reads().take_while(|read| *read < again).last();
            (before.unwrap_or(from), again)
        })
    }

    /// The same, and what it had counted before the first scrape of it.
    pub fn unread(&self, from: i64, to: i64) -> Option<(i64, i64)> {
        self.lost(from, to).or_else(|| {
            let first = self.begins(from).filter(|first| *first > from)?;
            let had_counted = self
                .series
                .iter()
                .filter(|series| !LEVELS.contains(&series.name()))
                .filter_map(|series| series.samples.first())
                .any(|sample| sample.at == first && sample.value > 0.0);
            (had_counted && !self.had_none_before(first)).then_some((from, first))
        })
    }
}

/// Whether `pages` have all that their pods counted after `from`, and before
/// their first scrape too when [`Page::at_most`] counts. Only then do they say
/// how many of something there were at most.
pub fn all_there(pages: &[&Page], from: i64, to: i64) -> bool {
    !pages.is_empty()
        && pages
            .iter()
            .all(|page| !page.up.is_empty() && page.lost(from, to).is_none())
}

/// A count, which a page writes as a floating-point number.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn whole(count: f64) -> u64 {
    count.round().max(0.0) as u64
}

/// The pods of an answer, each with its label `version`, if it has one. Where
/// two jobs or two copies of a Prometheus read the same pod, the one that has
/// more of it counts.
pub fn pages(answer: Vec<Series>) -> Result<Vec<(String, Page)>, Why> {
    let mut read: BTreeMap<BTreeMap<String, String>, Page> = BTreeMap::new();
    for mut series in answer {
        let sound = |sample: &Sample| sample.value.is_finite() && sample.value >= 0.0;
        if !series.samples.iter().all(sound) {
            return Err(Why::NoSense(format!(
                "a count in `{}` that is below zero or no number",
                series.name()
            )));
        }
        series.samples.sort_by_key(|sample| sample.at);
        let mut of = series.labels.clone();
        of.retain(|label, _| !OF_A_PAGE.contains(&label.as_str()));
        let page = read.entry(of).or_default();
        if series.name() == UP {
            page.up = series.samples;
        } else {
            page.series.push(series);
        }
    }
    let mut pods: BTreeMap<(String, String), Page> = BTreeMap::new();
    let size = |page: &Page| {
        let samples = page.series.iter().map(|series| series.samples.len());
        (samples.sum::<usize>(), page.up.len())
    };
    for (of, page) in read {
        let label = |name: &str| of.get(name).cloned().unwrap_or_default();
        let pod = pods.entry((label("version"), label("pod"))).or_default();
        if size(&page) > size(pod) {
            *pod = page;
        }
    }
    Ok(pods
        .into_iter()
        .map(|((version, _), page)| (version, page))
        .collect())
}

/// When one of `pages` was read, from the oldest.
pub fn reads(pages: &[&Page]) -> BTreeSet<i64> {
    pages.iter().flat_map(|page| page.reads()).collect()
}

/// The last moment up to which each of the `pages` that can be read was read,
/// or nothing when none could be of late.
pub fn read_until(pages: &[&Page], to: i64) -> Option<i64> {
    pages
        .iter()
        .filter_map(|page| page.reads().next_back())
        .filter(|at| to - at <= BLIND_AFTER)
        .min()
}

/// Whether Prometheus sees the router of `version` at `to`. `door` says when
/// it read the door: that is there before any router, so a time in which it
/// read the door and no router is one before the router came.
///
/// A scrape that fails now and then loses nothing, since the next one has all
/// that the pod counted. So Tenir is blind only after [`BLIND_AFTER`] without
/// one. The answer is every time that long before `to` in which nothing was
/// read, from the oldest.
pub fn seen(
    version: &str,
    pages: &[&Page],
    door: &BTreeSet<i64>,
    from: i64,
    to: i64,
) -> Result<Vec<Hole>, Blind> {
    let good = reads(pages);
    let tried = |after: i64| {
        let up = pages.iter().flat_map(|page| &page.up);
        up.filter(|sample| sample.at > after).count() > 0
    };
    let blind = |last: Option<i64>| Blind {
        since: last.map(time),
        why: if tried(last.unwrap_or(i64::MIN)) {
            Why::RouterFails(version.to_owned())
        } else {
            Why::NoRouter(version.to_owned())
        },
    };
    let last = good.last().copied();
    if last.is_none_or(|last| to - last > BLIND_AFTER) {
        return Err(blind(last));
    }
    // Another pod of it that is still tried, and has not answered for long.
    for page in pages {
        let edges = page.up.first().zip(page.up.last());
        let Some((first, tried)) = edges.map(|(first, last)| (first.at, last.at)) else {
            continue;
        };
        let last = page.reads().next_back();
        let failing = to - last.unwrap_or(first) > BLIND_AFTER;
        if to - tried <= BLIND_AFTER && failing {
            return Err(Blind {
                since: Some(time(last.unwrap_or(first))),
                why: Why::RouterFails(version.to_owned()),
            });
        }
    }
    let first = good.range(..=from).next_back().or(good.first());
    let first = first.copied().unwrap_or(to);
    // The router may have come later than `from`.
    let failed = pages.iter().flat_map(|page| &page.up).any(|s| s.at < first);
    let had_come = failed || !door.iter().any(|at| *at <= from + BLIND_AFTER);
    let before = if first > from && had_come {
        from
    } else {
        first
    };
    Ok(gaps(&good, before, first))
}

/// The times longer than [`BLIND_AFTER`] without one of `reads`, from `first`
/// on, when the one before that was at `before`.
fn gaps(reads: &BTreeSet<i64>, mut before: i64, first: i64) -> Vec<Hole> {
    let mut gaps = Vec::new();
    for at in reads.range(first..) {
        if at - before > BLIND_AFTER {
            gaps.push(Hole {
                from: time(before),
                to: time(*at),
            });
        }
        before = *at;
    }
    gaps
}

/// Whether one of `pages` was read all the while after `from`. Between two
/// scrapes that are far apart, another pod can have come and gone.
pub fn all_the_while(pages: &[&Page], from: i64, to: i64) -> bool {
    let good = reads(pages);
    let ends = good.last().is_some_and(|last| to - last <= BLIND_AFTER);
    let first = good.range(..=from).next_back().or(good.first());
    ends && first.is_some_and(|first| gaps(&good, from.min(*first), *first).is_empty())
}
