// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the counts of one class say of its promise.
//!
//! A promise is a share of the calls within two times. The counts stand
//! between edges, and an edge is seldom the promised time. So each target is
//! judged from both sides: the calls within the last edge up to it kept it for
//! certain, and those beyond the first edge from it on missed it for certain.
//!
//! A call that failed kept nothing, and the router does not say which did: it
//! counts a first token for an error too, often a fast one. What gives it away
//! is that it has no time for each token. An answer of a single token has none
//! either, and a call that the server refused for what the caller wrote is no
//! miss of the model's. How many there can be of each is known only for all
//! classes together ([`Elsewhere`]), so a class has a least and a most of them,
//! and a verdict is one that both bear out.

use std::collections::BTreeMap;

use tenir_record::traffic::Slo;

use super::ENOUGH;

/// The edge above all others.
pub const NO_END: u64 = u64::MAX;

/// How many calls took at most each of some times, in millionths of a second.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Histogram(pub BTreeMap<u64, u64>);

impl Histogram {
    /// Every call in it.
    pub fn all(&self) -> u64 {
        self.0.get(&NO_END).copied().unwrap_or(0)
    }

    /// Whether every edge has what the one below it has, and there is one
    /// above all.
    pub fn makes_sense(&self) -> bool {
        self.0.values().is_sorted() && (self.0.is_empty() || self.0.contains_key(&NO_END))
    }

    /// Those of another pod beside these. Two routers of different releases
    /// can have different edges, and only one that both have counts for both.
    pub fn add(&mut self, other: &Self) {
        if other.0.is_empty() {
            return;
        }
        if self.0.is_empty() {
            self.0.clone_from(&other.0);
            return;
        }
        self.0.retain(|edge, count| {
            let more = other.0.get(edge);
            *count += more.unwrap_or(&0);
            more.is_some()
        });
    }

    /// The last edge up to `target` and the first from it on, each with its
    /// calls. The first is nothing below the lowest edge, the second is all
    /// the calls above the highest.
    fn around(&self, target: u64) -> ((Option<u64>, u64), (Option<u64>, u64)) {
        let below = self.0.range(..=target).next_back();
        let above = self.0.range(target..).next();
        (
            below.map_or((None, 0), |(edge, count)| (Some(*edge), *count)),
            above.map_or((None, self.all()), |(edge, count)| (ended(*edge), *count)),
        )
    }

    /// Between which edges the time lies that `share` of the calls took at
    /// most. Nothing without a call.
    fn within(&self, share: u32) -> Option<Span> {
        let all = self.all();
        let enough = |count: u64| {
            u128::from(count) * u128::from(WHOLE) >= u128::from(all) * u128::from(share)
        };
        let (edge, _) = self
            .0
            .iter()
            .find(|(_, count)| all > 0 && enough(**count))?;
        Some(Span {
            over: self.0.range(..edge).next_back().map(|(edge, _)| *edge),
            within: ended(*edge),
        })
    }
}

fn ended(edge: u64) -> Option<u64> {
    (edge != NO_END).then_some(edge)
}

/// The whole, in hundredths of a percent.
const WHOLE: u32 = 10_000;

/// The share of the calls that a class without a promise is told of.
pub const WITHOUT_A_PROMISE: u32 = 9_500;

/// `part` of `all` in hundredths of a percent, rounded down.
fn share(part: u64, all: u64) -> u32 {
    let share = u128::from(part) * u128::from(WHOLE) / u128::from(all.max(1));
    u32::try_from(share).map_or(WHOLE, |share| share.min(WHOLE))
}

/// A time between two edges, in millionths of a second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// It is longer than this, or nothing when no edge is below it.
    pub over: Option<u64>,
    /// It is no longer than this, or nothing when it is beyond the last edge.
    pub within: Option<u64>,
}

/// One of the two times that a class is promised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// The time to the first token.
    First,
    /// The time for each token after it.
    Each,
}

/// What the routers counted of one class.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counted {
    /// The streamed answers that ended, by the time to the first token.
    pub first: Histogram,
    /// Those of two tokens or more, by the time for each token after it.
    pub each: Histogram,
    /// The answers that were not streamed. Their first token comes with the
    /// last one, so nothing judges them.
    pub not_streamed: u64,
    /// The calls that a router answered itself, since it had no pod or no room
    /// for them.
    pub refused: u64,
    /// The calls that a pod was chosen for.
    pub begun: u64,
}

/// The most there can be of what is counted for all classes together. Nothing
/// where nobody could be asked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Elsewhere {
    /// The answers of a single token, by the servers.
    pub single: Option<u64>,
    /// The calls refused for what the caller sent, by the door: HTTP 4xx.
    pub callers: Option<u64>,
    /// The calls that failed, by the door: HTTP 5xx.
    pub failed: Option<u64>,
}

/// A number that is known only from both sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Between<T> {
    pub least: T,
    pub most: T,
}

/// One promised time, and how the calls did by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Against {
    /// The promised time, in millionths of a second.
    pub target: u64,
    /// The share of the calls that kept it, in hundredths of a percent.
    pub kept: Between<u32>,
    /// The edges that it was counted at. They are one when the target is an
    /// edge.
    pub edges: Span,
}

/// How long the calls of a class took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Took {
    /// The time that [`Gets::share`] of the answers took at most, or nothing
    /// without an answer.
    pub now: Option<Span>,
    /// What it is held against, for a class with a promise.
    pub promised: Option<Against>,
}

/// What the callers of a class got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gets {
    /// The calls that count: the streamed ones that ended, and the refused.
    pub calls: u64,
    /// How many of them failed.
    pub failed: Between<u64>,
    /// The streamed calls beside them that count for nothing, since the server
    /// refused them for what the caller sent.
    pub callers: u64,
    /// The calls whose answer was not streamed.
    pub not_streamed: u64,
    /// The calls that began and have no whole answer: it still comes, it broke
    /// off, or the caller left.
    pub unended: u64,
    /// The share of the answers that the times are of, in hundredths of a
    /// percent: the promised one, or [`WITHOUT_A_PROMISE`].
    pub share: u32,
    pub first: Took,
    pub each: Took,
}

/// Whether a class's promise is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Kept,
    /// These targets were missed. When the calls failed, both are.
    Missed(Vec<Target>),
    /// These could be either. The last verdict stands.
    TooClose(Vec<Target>),
    /// Fewer than [`ENOUGH`] calls. The last verdict stands.
    TooFew,
    /// Too few calls that Tenir saw, and for a part of the time it saw none.
    /// The last verdict stands.
    Unseen(super::Hole),
}

impl Verdict {
    /// Whether the promise is kept, or nothing when the last verdict stands.
    pub fn says(&self) -> Option<bool> {
        match self {
            Self::Kept => Some(true),
            Self::Missed(_) => Some(false),
            Self::TooClose(_) | Self::TooFew | Self::Unseen(_) => None,
        }
    }
}

/// What the callers of a class got, and whether that is what `promise` says.
/// A class without one has no verdict. `hole` is a time in which Tenir did not
/// see all.
pub fn judged(
    promise: Option<&Slo>,
    counted: &Counted,
    elsewhere: Elsewhere,
    hole: Option<super::Hole>,
) -> (Gets, Option<Verdict>) {
    let ended = counted.first.all();
    // Those with no time for each token.
    let untimed = ended.saturating_sub(counted.each.all());
    let most = |of: Option<u64>| of.unwrap_or(untimed).min(untimed);
    let (single, callers) = (most(elsewhere.single), most(elsewhere.callers));
    let failed = Between {
        least: untimed.saturating_sub(single + callers),
        most: most(elsewhere.failed).max(untimed.saturating_sub(single + callers)),
    };
    let sent = ended + counted.refused;

    // At best few failed and every call that can be the caller's own fault is.
    let own = callers.min(untimed - failed.least);
    let calls = sent - own;
    // At worst as many as can be failed, and fast.
    let own_at_worst = callers.min(untimed - failed.most);
    let single_at_worst = untimed - failed.most - own_at_worst;
    let single_at_best = single.min(untimed - failed.least);

    let goodput = promise.map(|slo| slo.goodput.hundredths());
    let against = |target: u64, histogram: &Histogram, of: Target| {
        let ((over, below), (within, above)) = histogram.around(target);
        let least = match of {
            Target::First => below.saturating_sub(failed.most + own_at_worst),
            Target::Each => below + single_at_worst,
        };
        let (kept, of_all) = match of {
            Target::First => (above.min(ended - own - failed.least), calls),
            Target::Each => (
                above + single_at_best,
                sent - (untimed - failed.least - single_at_best),
            ),
        };
        Against {
            target,
            kept: Between {
                least: share(least, sent - own_at_worst),
                most: share(kept, of_all),
            },
            edges: Span { over, within },
        }
    };
    let took = |histogram: &Histogram, of: Target| Took {
        now: histogram.within(goodput.unwrap_or(WITHOUT_A_PROMISE)),
        promised: promise.map(|slo| {
            let target = match of {
                Target::First => &slo.ttft,
                Target::Each => &slo.tpot,
            };
            against(target.micros(), histogram, of)
        }),
    };
    let gets = Gets {
        calls,
        failed: Between {
            least: failed.least + counted.refused,
            most: failed.most + counted.refused,
        },
        callers: own,
        not_streamed: counted.not_streamed,
        unended: counted.begun.saturating_sub(ended + counted.not_streamed),
        share: goodput.unwrap_or(WITHOUT_A_PROMISE),
        first: took(&counted.first, Target::First),
        each: took(&counted.each, Target::Each),
    };
    let verdict = goodput.map(|goal| verdict(&gets, goal, hole));
    (gets, verdict)
}

fn verdict(gets: &Gets, goal: u32, hole: Option<super::Hole>) -> Verdict {
    if gets.calls < ENOUGH {
        return hole.map_or(Verdict::TooFew, Verdict::Unseen);
    }
    let targets = |is: fn(&Between<u32>, u32) -> bool| -> Vec<Target> {
        [(Target::First, gets.first), (Target::Each, gets.each)]
            .into_iter()
            .filter(|(_, took)| took.promised.is_some_and(|by| is(&by.kept, goal)))
            .map(|(target, _)| target)
            .collect()
    };
    let missed = targets(|kept, goal| kept.most < goal);
    if !missed.is_empty() {
        return Verdict::Missed(missed);
    }
    let close = targets(|kept, goal| kept.least < goal);
    if close.is_empty() {
        Verdict::Kept
    } else {
        Verdict::TooClose(close)
    }
}
