// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! From samples to numbers: what each counter of a page rose by, and whether
//! Prometheus saw the pod all the while.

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

    /// What each of its series rose by after `from` and until `to`.
    ///
    /// A counter starts again at zero with its process, and all of a page's
    /// do so at once. One that got lower shows it, and stands for the others,
    /// which can be higher again by then. A series that is not on the page at
    /// first counted nothing before: a router shows a class from its first
    /// call on.
    pub fn rises(&self, from: i64, to: i64) -> Vec<u64> {
        let times: BTreeSet<i64> = self
            .series
            .iter()
            .flat_map(|series| series.samples.iter().map(|sample| sample.at))
            .collect();
        let Some(start) = times.range(..=from).next_back().or(times.first()).copied() else {
            return vec![0; self.series.len()];
        };
        // It was read before, and had none of these yet.
        let from_nothing = start > from && self.reads().any(|at| at < start);
        let counters = self.series.iter();
        let restarts: BTreeSet<i64> = counters
            .filter(|series| !LEVELS.contains(&series.name()))
            .flat_map(|series| series.samples.windows(2))
            .filter(|two| two[1].value < two[0].value)
            .filter_map(|two| times.range(two[0].at + 1..).next().copied())
            .collect();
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
/// one. The answer is the last time that long before `to` in which nothing was
/// read, if there is one: what is counted since `from` can lack a pod that
/// came and went in it.
pub fn seen(
    version: &str,
    pages: &[&Page],
    door: &BTreeSet<i64>,
    from: i64,
    to: i64,
) -> Result<Option<Hole>, Blind> {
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
    let mut before = if first > from && had_come {
        from
    } else {
        first
    };
    let mut hole = None;
    for at in good.range(first..) {
        if at - before > BLIND_AFTER {
            hole = Some(Hole {
                from: time(before),
                to: time(*at),
            });
        }
        before = *at;
    }
    Ok(hole)
}
