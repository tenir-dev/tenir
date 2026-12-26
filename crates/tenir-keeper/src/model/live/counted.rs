// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! From samples to numbers: what each counter of a page rose by between two
//! reads of it, and in which times a pod counted something that Prometheus
//! never read ([`Page::lapses`]).

use std::collections::BTreeMap;

use super::prometheus::{Sample, Series};
use super::queries::{LEVELS, OF_A_PAGE, UP};
use super::{BLIND_AFTER, Stood, Why};

/// What one pod says of itself, as one reader of it stored it.
///
/// Every series of a page is read at the same moments. One that is not there
/// at a read is at zero: a router shows a class from its first call on.
#[derive(Debug, Default)]
pub struct Page {
    /// Whether each scrape of it worked.
    pub up: Vec<Sample>,
    pub series: Vec<Series>,
    /// When it was read, from the oldest.
    pub reads: Vec<i64>,
    /// Which of the reads are the first of a new process: one of its counters
    /// got lower.
    again: Vec<usize>,
    /// How high each series is at each read.
    levels: Vec<Vec<u64>>,
    /// What each counted until each read, all processes of the pod together.
    risen: Vec<Vec<u64>>,
    /// Whether the pod came while Prometheus was looking, so that all it ever
    /// counted is of the time that is asked about.
    pub born: bool,
}

/// Between which two reads of a page something is counted. Without the first
/// it is counted from nothing.
pub type Reads = (Option<usize>, usize);

impl Page {
    fn new(up: Vec<Sample>, series: Vec<Series>) -> Self {
        let good = up.iter().filter(|sample| sample.value > 0.0);
        let reads: Vec<i64> = good.map(|sample| sample.at).collect();
        let level = |series: &Series| {
            let mut samples = series.samples.iter().peekable();
            let at = |read: &i64| {
                while samples.next_if(|sample| sample.at < *read).is_some() {}
                let here = samples.next_if(|sample| sample.at == *read);
                here.map_or(0, |sample| whole(sample.value))
            };
            reads.iter().map(at).collect()
        };
        let levels: Vec<Vec<u64>> = series.iter().map(level).collect();
        // A counter starts again at zero with its process, and all of a page's
        // do so at once. One that got lower stands for the others, which can be
        // higher again by then.
        let lower = |read: &usize| {
            series.iter().zip(&levels).any(|(series, level)| {
                !LEVELS.contains(&series.name()) && level[*read] < level[read - 1]
            })
        };
        let again: Vec<usize> = (1..reads.len()).filter(lower).collect();
        let risen = |level: &Vec<u64>| {
            let mut all = 0;
            let mut before = 0;
            let mut again = again.iter().peekable();
            let rose = |(read, now): (usize, &u64)| {
                if again.next_if(|again| **again == read).is_some() {
                    before = 0;
                }
                all += now.saturating_sub(before);
                before = *now;
                all
            };
            level.iter().enumerate().map(rose).collect()
        };
        Self {
            risen: levels.iter().map(risen).collect(),
            up,
            series,
            reads,
            again,
            levels,
            born: false,
        }
    }

    /// The last read at or before `at`.
    pub fn last(&self, at: i64) -> Option<usize> {
        self.reads
            .partition_point(|read| *read <= at)
            .checked_sub(1)
    }

    /// The first read at or after `at`, or else the last one.
    pub fn next(&self, at: i64) -> Option<usize> {
        let next = self.reads.partition_point(|read| *read < at);
        Some(next.min(self.reads.len().checked_sub(1)?))
    }

    /// From the last read up to `from`, or the first after it, to the last one
    /// up to `to`. When there is a gap around `from`, it is from the first after
    /// it on.
    pub fn window(&self, from: i64, to: i64) -> Option<Reads> {
        let first = match (self.last(from), self.stale(from)) {
            (None, _) if self.born => None,
            (None, _) => Some(0),
            (_, Some(_)) => self.next(from),
            (last, None) => last,
        };
        Some((first, self.last(to)?))
    }

    /// The time from `from` on until it was read again, when the last read
    /// before is not of just then: what it counted since can be of the time
    /// before `from`.
    pub fn stale(&self, from: i64) -> Option<(i64, i64)> {
        let last = self.last(from)?;
        let next = *self.reads.get(last + 1)?;
        let every = middle(gaps(self).collect())?;
        (next - self.reads[last] > 3 * every).then_some((from, next))
    }

    /// All that it can have counted between the two: a pod that was first read
    /// later may have counted what it showed then since `from`.
    pub fn around(&self, from: i64, to: i64) -> Option<Reads> {
        Some((self.last(from), self.next(to)?))
    }

    /// What each of its series rose by between two reads.
    pub fn rises(&self, (from, to): Reads) -> impl Iterator<Item = (&Series, u64)> {
        let rose = move |all: &Vec<u64>| all[to].saturating_sub(from.map_or(0, |from| all[from]));
        self.series.iter().zip(self.risen.iter().map(rose))
    }

    /// What those series that `is` names counted until each read, together.
    pub fn risen(&self, is: impl Fn(&Series) -> bool) -> Vec<u64> {
        self.sum(&self.risen, is)
    }

    /// How high they are at each read, together.
    pub fn levels(&self, is: impl Fn(&Series) -> bool) -> Vec<u64> {
        self.sum(&self.levels, is)
    }

    fn sum(&self, of: &[Vec<u64>], is: impl Fn(&Series) -> bool) -> Vec<u64> {
        let mut all = vec![0; self.reads.len()];
        for (_, of) in self.series.iter().zip(of).filter(|(s, _)| is(s)) {
            all.iter_mut().zip(of).for_each(|(all, more)| *all += more);
        }
        all
    }

    /// The reads up to `to` that were the last of a process, when that is over
    /// by then: it started again, or `gone` says that its pod is.
    pub fn ends(&self, (from, to): Reads, gone: bool) -> impl Iterator<Item = usize> {
        let again = self.again.iter().map(|again| again - 1);
        again
            .chain((gone && to + 1 == self.reads.len()).then_some(to))
            .filter(move |end| from.is_none_or(|from| from <= *end) && *end <= to)
    }

    /// Whether it was one and the same process from `from` to `to`, or nothing
    /// for one that was over before.
    ///
    /// A server that is only slow to answer Prometheus goes on counting from
    /// where it was, so a read that failed says nothing against it. Where it had
    /// counted nothing yet, nobody can tell it from a new one.
    pub fn stood(&self, from: i64, to: i64, looks: &Looks) -> Option<Stood> {
        let gone = looks.gone_by(self);
        if gone.is_some_and(|by| by <= from) {
            return None;
        }
        let within = |read: &usize| self.reads[*read] > from && self.reads[read - 1] < to;
        if gone.is_some() || self.born || self.again.iter().any(within) {
            return Some(Stood::No);
        }
        // So long is no single look that failed.
        let long = 3 * looks.every(self);
        let near = |read: Option<&i64>, at: i64| read.is_some_and(|read| (read - at).abs() <= long);
        let began = self.last(from).is_some() || near(self.reads.first(), from);
        let same = |read: usize| {
            self.reads[read] - self.reads[read - 1] <= long || self.had_counted(read - 1)
        };
        let all = (1..self.reads.len()).filter(within).all(same);
        Some(if began && near(self.reads.last(), to) && all {
            Stood::Yes
        } else {
            Stood::Unknown
        })
    }

    /// Whether it came or went between `from` and `to` without starting again, as
    /// a copy does whose version follows its callers.
    pub fn moved(&self, from: i64, to: i64, looks: &Looks) -> bool {
        let gone = looks.gone_by(self);
        let within = |read: &usize| self.reads[*read] > from && self.reads[read - 1] < to;
        let again = self.again.iter().any(within);
        !again && (self.born || gone.is_some_and(|by| by > from))
    }

    /// Whether a counter of it was above zero at a read.
    fn had_counted(&self, read: usize) -> bool {
        let counters = self.series.iter().zip(&self.levels);
        let mut counters = counters.filter(|(series, _)| !LEVELS.contains(&series.name()));
        counters.any(|(_, level)| level.get(read).is_some_and(|level| *level > 0))
    }

    /// The times between `from` and `to` in which it counted something that
    /// Prometheus never read, when each pod that could be read of late was read
    /// at `to` or later. A read that fails now and then loses nothing, since the
    /// next one has all that the process counted. What it counted after its last
    /// read is lost: a little when all is well, and nobody knows how much.
    pub fn lapses(&self, from: i64, to: i64, looks: &Looks) -> Vec<(i64, i64)> {
        let gone = looks.gone_by(self);
        let again = self.again.iter();
        let mut lapses: Vec<_> = again
            .map(|again| (self.reads[again - 1], self.reads[*again]))
            .collect();
        match self.reads.last() {
            None => lapses.extend(self.up.first().map(|first| (first.at, gone.unwrap_or(to)))),
            Some(last) if gone.is_some() || *last < to => {
                lapses.push((*last, gone.unwrap_or(to)));
            }
            Some(_) => {}
        }
        lapses.retain(|(began, ended)| *ended > from && *began < to);
        lapses
    }
}

/// When Prometheus looked at any pod.
#[derive(Debug, Default)]
pub struct Looks {
    times: Vec<i64>,
    /// How long it is between two looks at the same pod.
    every: i64,
}

/// The length between two looks at a pod, by the one in the middle.
fn middle(mut gaps: Vec<i64>) -> Option<i64> {
    gaps.sort_unstable();
    gaps.get(gaps.len() / 2).copied()
}

fn gaps(page: &Page) -> impl Iterator<Item = i64> {
    page.up.windows(2).map(|two| two[1].at - two[0].at)
}

impl Looks {
    pub fn of<'a>(pages: impl Iterator<Item = &'a Page> + Clone) -> Self {
        let looks = pages.clone().flat_map(|page| &page.up);
        let mut times: Vec<i64> = looks.map(|look| look.at).collect();
        times.sort_unstable();
        Self {
            times,
            every: middle(pages.flat_map(gaps).collect()).unwrap_or(BLIND_AFTER),
        }
    }

    /// Whether it had looked at any by then.
    pub fn began_by(&self, at: i64) -> bool {
        self.times.first().is_some_and(|first| *first <= at)
    }

    /// Each job has its own time between two looks.
    fn every(&self, page: &Page) -> i64 {
        middle(gaps(page).collect()).unwrap_or(self.every)
    }

    /// Whether Prometheus stood still between two looks.
    fn paused(&self, before: i64, after: i64) -> bool {
        after - before > 2 * self.every
    }

    /// By when the pod of `page` was over, if it is: Prometheus went on to look
    /// at others, and at this one no more. It has to have gone round twice,
    /// since the last look at a slow pod may not have ended yet.
    pub fn gone_by(&self, page: &Page) -> Option<i64> {
        let every = self.every(page);
        let mut since = page.up.last()?.at;
        let mut before = since;
        let mut by = None;
        for look in &self.times[self.times.partition_point(|look| *look <= since)..] {
            if self.paused(before, *look) {
                (since, by) = (*look, None);
            }
            if look - since >= every {
                by = by.or(Some(*look));
            }
            if look - since >= 2 * every {
                return by;
            }
            before = *look;
        }
        None
    }

    /// Until when a pod that came as Prometheus was looking was surely not there:
    /// one round found it, and the one before did not.
    pub fn missed(&self, page: &Page) -> i64 {
        let first = page.up.first().map_or(0, |look| look.at);
        first - 2 * self.every(page)
    }

    /// Whether the pod of `page` came after `from`, or as it was: Prometheus was
    /// looking, went round twice, and did not find it.
    pub fn came_after(&self, page: &Page, from: i64) -> bool {
        let Some(first) = page.up.first().map(|look| look.at) else {
            return false;
        };
        let missed = self.missed(page);

        let before = &self.times[..self.times.partition_point(|look| *look < first)];
        let mut since = first;
        for look in before.iter().rev() {
            if since <= missed || self.paused(*look, since) {
                break;
            }
            since = *look;
        }
        from <= first && since <= missed
    }
}

/// A count, which a page writes as a floating-point number.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn whole(count: f64) -> u64 {
    count.round().max(0.0) as u64
}

/// The pods of an answer, each with its label `version`, if it has one. Where
/// two jobs or two copies of a Prometheus read the same pod, the one that has
/// more of it counts.
pub fn pages(answer: Vec<Series>) -> Result<Vec<(String, Page)>, Why> {
    let mut read: BTreeMap<BTreeMap<String, String>, (Vec<Sample>, Vec<Series>)> = BTreeMap::new();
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
            page.0 = series.samples;
        } else {
            page.1.push(series);
        }
    }
    let mut pods: BTreeMap<(String, String), (Vec<Sample>, Vec<Series>)> = BTreeMap::new();
    let size = |(up, all): &(Vec<Sample>, Vec<Series>)| {
        let samples = all.iter().map(|series| series.samples.len());
        (samples.sum::<usize>(), up.len())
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
        .map(|((version, _), (up, series))| (version, Page::new(up, series)))
        .collect())
}
