// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One hour of one model: what its routers counted of each class, how many of
//! those calls can have failed by the numbers of the door and the servers, and
//! how many calls are in no router's numbers.

use std::collections::BTreeMap;

use tenir_record::Name;
use tenir_record::traffic::Slo;

use super::counted::{Looks, Page, Reads};
use super::prometheus::Series;
use super::verdict::{self, Counted, Lost, Most, NO_END, Unread};
use super::{APART, Answered, BLIND_AFTER, Blind, ENOUGH, Hole, OfClass, OfDoor, Pods, Why};
use super::{queries, time};

/// The pods of one model in one hour.
pub struct Hour<'a> {
    /// `<team>/<model>`.
    pub model: &'a str,
    /// Each class with its promise and its priority.
    pub classes: &'a [(Name, Option<Slo>, i32)],
    /// Each with the time from which on it counts.
    pub routers: Vec<(&'a Page, i64)>,
    pub door: Vec<&'a Page>,
    pub servers: Vec<&'a Page>,
    pub looks: &'a Looks,
    /// The times in which not every router was read.
    pub holes: Vec<Hole>,
    /// The hour, and the last moment up to which every pod was read.
    pub start: i64,
    pub end: i64,
    pub until: i64,
}

/// What was counted of each class, by its priority.
type Classes = BTreeMap<i32, Counted>;

/// The times in which pods of one kind counted something that nobody read, each
/// with what the routers saw end meanwhile.
struct Lapses {
    of: Pods,
    times: Vec<((i64, i64), Classes)>,
    /// How many calls the pods that were read lack besides, in all the hour:
    /// one that Prometheus does not even look for has them.
    missing: u64,
    whole: (i64, i64),
}

impl Lapses {
    fn calls(&self, of: impl Fn(&Counted) -> u64) -> u64 {
        let all = self.times.iter().flat_map(|(_, classes)| classes.values());
        all.map(of).sum::<u64>() + self.missing
    }

    /// How many calls of a class these pods can have counted then that `is`
    /// says, and when that was at last. All of them may be `missing`.
    fn lost(&self, priority: i32, is: impl Fn(&Counted) -> u64, all: u64) -> Option<(Hole, u64)> {
        let of = |(time, classes): &((i64, i64), Classes)| {
            (*time, classes.get(&priority).map_or(0, &is))
        };
        let missing = (self.whole, all.min(self.missing));
        let all = self.times.iter().map(of).chain([missing]);
        let all: Vec<_> = all.filter(|(_, calls)| *calls > 0).collect();
        let (last, _) = all.iter().max_by_key(|((_, to), _)| *to)?;
        let calls = all.iter().map(|(_, calls)| calls).sum();
        Some((Hole::new(self.of, *last), calls))
    }
}

impl Hour<'_> {
    /// What the callers of each class got.
    pub fn classes(&self) -> Result<Vec<OfClass>, Blind> {
        // Without it the rest would make no sense.
        if self.routers_have(queries::EACH) && !self.routers_have(queries::FIRST) {
            return Err(Why::NotKept(queries::FIRST).into());
        }
        let classes = self.count(|page, from| page.window(from, self.until))?;
        let mut all = Counted::default();
        for (_, _, priority) in self.classes {
            classes.get(priority).inspect(|class| all.add(class));
        }
        let begin = self.begin();
        let running = self.running(begin);

        // What the door and the servers were read to have.
        let named = format!("{}/named", self.model);
        let named = self.answers(begin, |route| route == named);
        let (single, whole) = (self.lengths(begin, 1_000_000), self.lengths(begin, NO_END));
        let broken = most(&self.servers, begin, self.end, |series| {
            series.name() == queries::FAILED
        });
        let mut read = Most {
            single,
            callers: named.callers,
            failed: named.failed + broken,
            cut: self.at_the_door(begin, queries::CUT),
        };

        // What they can have had besides. The door counts an answer when it
        // begins, so it does not have those that ran as the hour began.
        let mut door = self.lapses(Pods::Door, begin)?;
        let known = named.all() + running + door.calls(Counted::ended);
        door.missing = all.ended().saturating_sub(known);
        let mut servers = self.lapses(Pods::Servers, begin)?;
        // One that a server refused or failed at before it answered has no
        // length.
        let without = named.callers + named.failed + door.calls(Counted::untimed);
        let known = whole + without + servers.calls(Counted::ended);
        servers.missing = all.ended().saturating_sub(known);

        // An answer of one token has a status of 2xx at the door, and so has
        // one that fails in the middle. The others that have one have a time.
        let well = named.well + running + door.calls(Counted::ended);
        let well = well.saturating_sub(all.each.all());
        read.single = read.single.min(well);

        self.all_kept(&all, named, read, &[&door, &servers])?;
        let past = self.past(begin);
        let none = Counted::default();
        let of_class = |(class, promise, priority): &(Name, Option<Slo>, i32)| {
            let counted = classes.get(priority).unwrap_or(&none);
            let lost = |of: &Lapses| of.lost(*priority, Counted::untimed, counted.untimed());
            let refused = lost(&door).map(|(hole, more)| Lost {
                hole,
                more: Most {
                    callers: more,
                    failed: more,
                    ..Most::default()
                },
            });
            // One that broke off is in no other number of the door's.
            let over = if door.missing > 0 { counted.over() } else { 0 };
            let cut = door.lost(*priority, Counted::over, over);
            let cut = cut.map(|(hole, cut)| Lost {
                hole,
                more: Most {
                    cut,
                    ..Most::default()
                },
            });
            let servers = lost(&servers).map(|(hole, more)| Lost {
                hole,
                more: Most {
                    single: more.min(well - read.single),
                    failed: more.min(well),
                    ..Most::default()
                },
            });
            let lost: Vec<Lost> = refused.into_iter().chain(servers).chain(cut).collect();
            let (gets, verdict) = verdict::judged(promise.as_ref(), counted, read, &lost, past);
            OfClass {
                class: class.clone(),
                gets,
                verdict,
            }
        };
        Ok(self.classes.iter().map(of_class).collect())
    }

    /// What the door answered to all callers of the model, when all of it was
    /// read.
    pub fn door(&self) -> Option<Answered> {
        let model = format!("{}/", self.model);
        self.door_was_read()
            .then(|| self.rose(queries::ANSWERS, |route| route.starts_with(&model)))
    }

    /// What callers read from the door and no server said: all its answers
    /// without those that a route counts. Nothing when Prometheus does not keep
    /// the former.
    pub fn door_itself(&self) -> Option<OfDoor> {
        let of_routes = self.rose(queries::ANSWERS, |_| true);
        let all = self.rose(queries::ALL_ANSWERS, |_| true);
        // A door that nobody called yet has neither.
        let kept = have(&self.door, queries::ALL_ANSWERS) || of_routes.all() == 0;
        (self.door_was_read() && kept).then(|| OfDoor {
            callers: all.callers.saturating_sub(of_routes.callers),
            failed: all.failed.saturating_sub(of_routes.failed),
        })
    }

    fn door_was_read(&self) -> bool {
        let known = |page: &&Page| {
            let first = page.born || page.last(self.start).is_some();
            first && page.stale(self.start).is_none()
        };
        !self.door.is_empty()
            && self.door.iter().all(known)
            && self.times(&self.door, self.start).is_empty()
    }

    /// The answers of the door in the hour, by those of its series `name` whose
    /// route is one that `is` says.
    fn rose(&self, name: &str, is: impl Fn(&str) -> bool) -> Answered {
        by_status(
            &self.door,
            |page| page.window(self.start, self.end),
            |series| series.name() == name && is(series.label("envoy_route")),
        )
    }

    /// The most that the door can have answered after `begin`.
    fn answers(&self, begin: i64, is: impl Fn(&str) -> bool) -> Answered {
        by_status(
            &self.door,
            |page| page.around(begin, self.end),
            |series| series.name() == queries::ANSWERS && is(series.label("envoy_route")),
        )
    }

    fn at_the_door(&self, begin: i64, name: &str) -> u64 {
        most(&self.door, begin, self.end, |series| series.name() == name)
    }

    /// The most answers of up to so many millionths of a token that the servers
    /// can have ended after `begin`.
    fn lengths(&self, begin: i64, tokens: u64) -> u64 {
        most(&self.servers, begin, self.end, |series| {
            series.name() == queries::LENGTHS && edge(series.label("le")) == Some(tokens)
        })
    }

    /// When the routers' numbers begin. Those of the other pods are counted
    /// from before that. One that was gone before the hour has none.
    fn begin(&self) -> i64 {
        let first = |(page, from): &(&Page, i64)| {
            let (first, last) = page.window(*from, self.end)?;
            first
                .filter(|first| *first < last)
                .map(|first| page.reads[first])
        };
        let holes = self.holes.iter().map(|hole| super::at(&hole.from));
        let first = self.routers.iter().filter_map(first);
        first.chain(holes).min().unwrap_or(self.start)
    }

    /// The calls that the routers had at `at`.
    fn running(&self, at: i64) -> u64 {
        let of = |(page, _): &(&Page, i64)| {
            let first = page.next(at).filter(|first| page.reads[*first] >= at)?;
            let levels = page.levels(|series| series.name() == queries::IN_FLIGHT);
            Some(levels[first])
        };
        self.routers.iter().filter_map(of).sum()
    }

    /// What the routers counted of each class between two reads of each.
    fn count(&self, reads: impl Fn(&Page, i64) -> Option<Reads>) -> Result<Classes, Why> {
        let mut all = Classes::new();
        for (page, from) in &self.routers {
            if let Some(reads) = reads(page, *from) {
                count(page, reads, self.looks.gone_by(page).is_some(), &mut all)?;
            }
        }
        Ok(all)
    }

    /// The times after `from` in which one of `pods` was not read, from the
    /// first and none in another.
    fn times(&self, pods: &[&Page], from: i64) -> Vec<(i64, i64)> {
        let of = |page: &&Page| page.lapses(from, self.until, self.looks);
        let mut all: Vec<_> = pods.iter().flat_map(of).collect();
        all.sort_unstable();
        let mut times: Vec<(i64, i64)> = Vec::new();
        for (from, to) in all {
            match times.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => times.push((from, to)),
            }
        }
        times
    }

    fn lapses(&self, of: Pods, begin: i64) -> Result<Lapses, Why> {
        let pods = if of == Pods::Door {
            &self.door
        } else {
            &self.servers
        };
        let meanwhile = |time: (i64, i64)| {
            let classes = self.count(|page, from| {
                let (first, last) = page.window(from, self.until)?;
                let (before, after) = page.around(time.0, time.1)?;
                Some((before.max(first), after.min(last))).filter(|(a, b)| *a < Some(*b))
            })?;
            Ok((time, classes))
        };
        let times = self.times(pods, begin).into_iter().map(meanwhile);
        Ok(Lapses {
            of,
            times: times.collect::<Result<_, Why>>()?,
            missing: 0,
            whole: (begin, self.until),
        })
    }

    /// The calls that no router's number has, if there can be any.
    ///
    /// A router that is gone counted some after its last read. And one that
    /// does not answer counts none of the calls that the door then sends to a
    /// server without it.
    fn past(&self, begin: i64) -> Option<Unread> {
        let went = self.at_the_door(begin, queries::PAST);
        let of = |hole: &Hole| (super::at(&hole.from), super::at(&hole.to));
        let last = self.holes.iter().max_by_key(|hole| of(hole).1);
        if let Some(last) = last {
            let first = self.holes.iter().map(|hole| of(hole).0).min()?;
            let calls = self
                .uncounted(begin, (first, of(last).1))
                .zip(self.refused(&self.holes))
                .map(|(calls, refused)| calls + refused + went);
            return Some(Unread {
                hole: Some(*last),
                calls,
            });
        }
        let all = self.uncounted(begin, (begin, self.until));
        // Those that surely did, whatever the door says of itself.
        if self.surely_past() > went {
            return Some(Unread {
                hole: self.pause(),
                calls: all,
            });
        }
        let calls = all.map_or(went, |all| all.min(went));
        (calls > 0).then_some(Unread {
            hole: None,
            calls: Some(calls),
        })
    }

    /// The most calls that a server answered between the two times and no
    /// router counted: what the door has more than the routers.
    ///
    /// The pods are read at different moments, and the door counts an answer
    /// when it begins and the router when it ends. So this is the least that it
    /// comes to over any stretch around the time, and a quiet moment on either
    /// side makes it exact. Nothing when a pod of the door was not read then.
    fn uncounted(&self, begin: i64, (from, to): (i64, i64)) -> Option<u64> {
        let to = to.min(self.until);
        if !have(&self.door, queries::ANSWERED) && self.at_the_door(begin, queries::ANSWERS) > 0 {
            return None;
        }
        // Pods of the door may have gone before Prometheus came.
        if !self.looks.began_by(from) {
            return None;
        }
        let (mut earliest, mut latest) = (begin, self.until);
        for (began, ended) in self.times(&self.door, begin) {
            if ended <= from {
                earliest = ended;
            } else if began >= to {
                latest = latest.min(began);
            } else {
                return None;
            }
        }
        let is = |name: &'static str| move |series: &Series| series.name() == name;
        let answered = self.door.iter();
        let answered: Vec<_> = answered
            .map(|page| (page, page.risen(is(queries::ANSWERED))))
            .collect();
        let ended = self.routers.iter().map(|(page, _)| {
            let ended = |s: &Series| is(queries::FIRST)(s) && edge(s.label("le")) == Some(NO_END);
            (page, page.risen(ended), page.levels(is(queries::IN_FLIGHT)))
        });
        let ended: Vec<_> = ended.collect();
        let more = |door: u64, routers: u64| i128::from(door) - i128::from(routers);
        let until = |at: i64| {
            let door = answered
                .iter()
                .filter_map(|(page, of)| Some(of[page.next(at)?]));
            let routers = ended
                .iter()
                .filter_map(|(page, of, _)| Some(of[page.last(at)?]));
            more(door.sum(), routers.sum())
        };
        let before = |at: i64| {
            let door = answered
                .iter()
                .filter_map(|(page, of)| Some(of[page.last(at)?]));
            let routers = ended.iter().filter_map(|(page, of, running)| {
                let first = page.next(at)?;
                Some(if page.reads[first] < at {
                    // It was gone by then.
                    of[first]
                } else if page.born && self.looks.missed(page) >= at {
                    // It came later.
                    0
                } else {
                    of[first] + running[first]
                })
            });
            more(door.sum(), routers.sum())
        };
        let reads = self.routers.iter().flat_map(|(page, _)| &page.reads);
        let reads: Vec<i64> = reads.copied().collect();
        let within = |from: i64, to: i64| {
            let within = reads
                .iter()
                .copied()
                .filter(move |at| from < *at && *at < to);
            within.chain([from, to])
        };
        let most = within(to, latest).map(until).min()?;
        let least = within(earliest, from).map(before).max()?;
        u64::try_from((most - least).max(0)).ok()
    }

    /// The calls that callers read from the door in `holes`, and no server said
    /// and no router counted. They are the most that a router can have refused
    /// which nobody read, or that failed as it ended.
    fn refused(&self, holes: &[Hole]) -> Option<u64> {
        let of = |hole: &Hole| {
            let (from, to) = (super::at(&hole.from), super::at(&hole.to));
            let at_the_door = |name: &'static str| {
                let around = |page: &Page| page.around(from, to);
                by_status(&self.door, around, |series| series.name() == name)
            };
            let (all, of_routes) = (
                at_the_door(queries::ALL_ANSWERS),
                at_the_door(queries::ANSWERS),
            );
            let counted = self.count(|page, _| {
                let between = (page.next(from)?, page.last(to)?);
                (between.0 < between.1).then_some((Some(between.0), between.1))
            });
            let counted: u64 = counted.ok()?.values().map(|class| class.refused).sum();
            let refused = all.callers + all.failed;
            Some(refused.saturating_sub(of_routes.callers + of_routes.failed + counted))
        };
        have(&self.door, queries::ALL_ANSWERS)
            .then(|| holes.iter().map(of).sum())
            .flatten()
    }

    /// How many calls went past the routers for certain: answers that began at
    /// the door while every router was read, and that none of them began. Only
    /// good ones, since a call under a name that the model does not have is
    /// counted nowhere else.
    fn surely_past(&self) -> u64 {
        let begun = |series: &Series| series.name() == queries::BEGUN;
        let mut from = self.start;
        let mut routers = 0;
        for (page, since) in &self.routers {
            let Some((first, _)) = page.window(*since, self.until) else {
                continue;
            };
            from = from.max(first.map_or(from, |first| page.reads[first]));
            let all = page.risen(begun);
            let last = page.next(self.until).unwrap_or_default();
            routers += all[last] - first.map_or(0, |first| all[first]);
            let running = page.levels(|series| series.name() == queries::IN_FLIGHT);
            routers += first.map_or(0, |first| running[first]);
        }
        let of = |page: &&Page| {
            let (first, last) = (page.next(from)?, page.last(self.until)?);
            let good = page.risen(|series| {
                series.name() == queries::ANSWERED
                    && series.label("envoy_response_code_class") == "2"
            });
            (first < last).then(|| good[last] - good[first])
        };
        let door: u64 = self.door.iter().filter_map(of).sum();
        door.saturating_sub(routers)
    }

    /// The last time in which Prometheus read no router for long, though the
    /// same ones were there before and after it.
    fn pause(&self) -> Option<Hole> {
        let of = |(page, from): &(&Page, i64)| {
            let two = page.reads.windows(2).rev();
            two.map(|two| (two[0], two[1]))
                .find(|(before, after)| after - before > BLIND_AFTER && after > from)
        };
        let last = self.routers.iter().filter_map(of).max_by_key(|(_, to)| *to);
        last.map(|time| Hole::new(Pods::Routers, time))
    }

    fn routers_have(&self, name: &str) -> bool {
        self.routers.iter().any(|(page, _)| have(&[page], name))
    }

    /// Whether Prometheus keeps all the numbers that a judgment needs. One of
    /// the cluster may drop some, and what is not there would read as nothing
    /// that happened. It is said only where nothing else explains it: `all` is
    /// what the routers counted, and `named` and `read` the most that the door
    /// and the servers can have.
    fn all_kept(
        &self,
        all: &Counted,
        named: Answered,
        read: Most,
        lapses: &[&Lapses; 2],
    ) -> Result<(), Blind> {
        let has = |name| self.routers_have(name);
        let lost: u64 = lapses.iter().map(|of| of.calls(Counted::untimed)).sum();
        // The most answers that can have no time for each token.
        let untimed = read.single + read.callers + read.failed + lost + APART;
        let whole = lapses[1].times.is_empty().then(|| self.ended_for_sure());
        let past = named.all().saturating_sub(all.begun);
        let answered = self.servers.iter().any(|page| !page.reads.is_empty());
        let called = all.begun + all.ended() + all.refused > 0;
        let missing = if !called && named.well >= ENOUGH && self.holes.is_empty() {
            Why::NotCounted(named.well)
        } else if all.ended() > 0 && !has(queries::BEGUN) {
            Why::NotKept(queries::BEGUN)
        } else if all.begun >= ENOUGH && !has(queries::IN_FLIGHT) {
            Why::NotKept(queries::IN_FLIGHT)
        } else if !has(queries::FIRST) && whole.unwrap_or(0) >= ENOUGH + past && called {
            Why::NotKept(queries::FIRST)
        } else if !has(queries::EACH) && all.first.all() > untimed {
            Why::NotKept(queries::EACH)
        } else if all.ended() > 0 && answered && !have(&self.servers, queries::LENGTHS) {
            // A server shows it from its first moment on.
            Why::NotKept(queries::LENGTHS)
        } else {
            return Ok(());
        };
        let since = self.routers.iter().map(|(_, from)| *from).max();
        Err(Blind {
            since: since.map(time),
            why: missing,
        })
    }

    /// The answers that the servers ended in the hour for certain.
    fn ended_for_sure(&self) -> u64 {
        let whole = |series: &Series| {
            series.name() == queries::LENGTHS && edge(series.label("le")) == Some(NO_END)
        };
        let of = |page: &&Page| {
            let (first, last) = page.window(self.start, self.until)?;
            let all = page.risen(whole);
            Some(all[last].saturating_sub(first.map_or(0, |first| all[first])))
        };
        self.servers.iter().filter_map(of).sum()
    }
}

fn have(pages: &[&Page], name: &str) -> bool {
    let mut series = pages.iter().flat_map(|page| &page.series);
    series.any(|series| series.name() == name)
}

/// The most that those series of `pages` which `is` names can have risen by.
fn most(pages: &[&Page], from: i64, to: i64, is: impl Fn(&Series) -> bool) -> u64 {
    let of = |page: &&Page| -> Option<u64> {
        let rises = page.rises(page.around(from, to)?);
        let of_it = rises.filter(|(series, _)| is(series));
        Some(of_it.map(|(_, rose)| rose).sum())
    };
    pages.iter().filter_map(of).sum()
}

fn by_status(
    door: &[&Page],
    reads: impl Fn(&Page) -> Option<Reads>,
    is: impl Fn(&Series) -> bool,
) -> Answered {
    let mut all = Answered::default();
    for page in door {
        let Some(reads) = reads(page) else {
            continue;
        };
        for (series, rose) in page.rises(reads).filter(|(series, _)| is(series)) {
            match series.label("envoy_response_code_class") {
                "2" => all.well += rose,
                "4" => all.callers += rose,
                "5" => all.failed += rose,
                _ => {}
            }
        }
    }
    all
}

/// An edge of a histogram in millionths of a second. Prometheus 3 writes the
/// one of a second as `1.0`, and Prometheus 2 as `1`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn edge(le: &str) -> Option<u64> {
    let edge: f64 = le.parse().ok()?;
    if edge == f64::INFINITY {
        return Some(NO_END);
    }
    (edge.is_finite() && edge >= 0.0).then(|| (edge * 1e6).round() as u64)
}

/// Adds what the router of `page` counted of each class between two reads of
/// it, by the class's priority. `gone` says whether its pod is.
fn count(page: &Page, reads: Reads, gone: bool, into: &mut Classes) -> Result<(), Why> {
    let no_sense = |what: &str, series: &Series| {
        Why::NoSense(format!("{what} in `{}` of a router", series.name()))
    };
    let mut here = Classes::new();
    for (series, rose) in page.rises(reads) {
        let priority = series.label("priority").parse();
        let class = here
            .entry(priority.map_err(|_| no_sense("a priority that is no number", series))?)
            .or_default();
        let le =
            || edge(series.label("le")).ok_or_else(|| no_sense("an edge that is no time", series));
        let streamed = series.label("streaming") == "true";
        match series.name() {
            queries::FIRST if streamed => *class.first.0.entry(le()?).or_default() += rose,
            queries::FIRST if le()? == NO_END => class.not_streamed += rose,
            queries::EACH => *class.each.0.entry(le()?).or_default() += rose,
            queries::BEGUN => class.begun += rose,
            queries::REFUSED if is_ours(series.label("error_code")) => class.refused += rose,
            _ => {}
        }
    }
    for (priority, class) in &mut here {
        let fits = class.first.makes_sense()
            && class.each.makes_sense()
            && class.each.all() <= class.first.all() + APART;
        if !fits {
            return Err(Why::NoSense(format!(
                "counts of a router that do not fit each other, for the class of priority {priority}"
            )));
        }
        // What began, and has neither ended nor is still there. What a process
        // had at its last read is not known to be over in any way.
        let priority = priority.to_string();
        let running = page.levels(|series| {
            series.name() == queries::IN_FLIGHT && series.label("priority") == priority
        });
        let ends: Vec<usize> = page.ends(reads, gone).collect();
        let last = Some(reads.1).filter(|last| !ends.contains(last));
        let there: u64 = ends.into_iter().chain(last).map(|at| running[at]).sum();
        let before = reads.0.map_or(0, |first| running[first]);
        class.unended = signed(class.begun + before) - signed(class.ended() + there);
        into.entry(priority.parse().unwrap_or_default())
            .or_default()
            .add(class);
    }
    Ok(())
}

/// Whether a router's error is one of the model's side: it had no pod or no
/// room for the call. Of the others, one is about what the caller sent, and one
/// is a server's, whose answer is counted as any other.
fn is_ours(code: &str) -> bool {
    matches!(
        code,
        "ServiceUnavailable" | "ResourceExhausted" | "Internal" | "Unknown"
    )
}

fn signed(count: u64) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}
