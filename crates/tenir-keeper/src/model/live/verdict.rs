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
//!
//! The same holds for what Tenir did not see. Calls that nobody read
//! ([`Unread`]) could have gone either way. An answer that broke off is no
//! failure for certain, since its caller may have left on purpose, and nothing
//! tells that caller from one who gave up on a server that hangs. So it never
//! makes a promise missed. Where it could make one missed, the promise is not
//! called kept either.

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
    /// for them. It does not say which of them asked for a streamed answer.
    pub refused: u64,
    /// The calls that a pod was chosen for.
    pub begun: u64,
    /// Those of them that are over without a whole answer: it broke off, or
    /// the caller left. Below zero when the router's counts are a call or two
    /// apart ([`super::APART`]).
    pub unended: i64,
}

/// The most there can be of what is counted for all classes together. Nothing
/// where nobody could be asked, or not every pod that counts it was read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Elsewhere {
    /// The answers of a single token, by the servers.
    pub single: Option<u64>,
    /// The calls refused for what the caller sent, by the door: HTTP 4xx.
    pub callers: Option<u64>,
    /// The calls that failed, by the door: HTTP 5xx.
    pub failed: Option<u64>,
    /// The answers that a server cut, by the door.
    pub cut: Option<u64>,
}

/// What Prometheus did not read of a version's routers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unread {
    /// The last time in which it did not.
    pub hole: super::Hole,
    /// The most calls that nobody read, by the door. Nothing when the door
    /// cannot say.
    pub calls: Option<u64>,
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
    /// Those that a router refused are among them only when every call of the
    /// class was a streamed one.
    pub calls: u64,
    /// How many failed. The most has the refused ones that may not have been
    /// streamed, and the answers that a server may have cut.
    pub failed: Between<u64>,
    /// The streamed calls beside them that count for nothing, since the server
    /// refused them for what the caller sent.
    pub callers: u64,
    /// The calls whose answer was not streamed.
    pub not_streamed: u64,
    /// The calls that are over and have no whole answer: it broke off, or the
    /// caller left, before the first token or after it. What still runs is not
    /// among them.
    pub unended: u64,
    /// How many of these a server cut at most. Nothing when the door does not
    /// say.
    pub cut: Option<u64>,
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
    /// The answers that ended kept the promise, and so many broke off or were
    /// left that it would be missed if the model was why ([`Gets::unended`],
    /// [`Gets::cut`]). The last verdict stands.
    BrokeOff(u64),
    /// Prometheus did not read all the calls in this time, and those could
    /// turn what the others say. The last verdict stands.
    Unseen(super::Hole),
}

impl Verdict {
    /// Whether the promise is kept, or nothing when the last verdict stands.
    pub fn says(&self) -> Option<bool> {
        match self {
            Self::Kept => Some(true),
            Self::Missed(_) => Some(false),
            Self::TooClose(_) | Self::TooFew | Self::BrokeOff(_) | Self::Unseen(_) => None,
        }
    }
}

/// What the callers of a class got, and whether that is what `promise` says.
/// A class without one has no verdict. `unread` is what Tenir did not see.
pub fn judged(
    promise: Option<&Slo>,
    counted: &Counted,
    elsewhere: Elsewhere,
    unread: Option<Unread>,
) -> (Gets, Option<Verdict>) {
    let ended = counted.first.all();
    // Those with no time for each token.
    let untimed = ended.saturating_sub(counted.each.all());
    // More times for each token than answers: the router's page shows some
    // calls in one of the two and not yet in the other.
    let apart = counted.each.all().saturating_sub(ended);
    let most = |of: Option<u64>| of.unwrap_or(untimed).min(untimed);
    let (single, callers) = (most(elsewhere.single), most(elsewhere.callers));
    // An answer can fail after its status 200 too. That it did shows only by
    // the servers' count of single tokens, which is too low for it.
    let by_door = elsewhere.failed.filter(|_| elsewhere.single.is_some());
    let failed = Between {
        least: untimed.saturating_sub(single + callers),
        most: most(by_door).max(untimed.saturating_sub(single + callers)),
    };
    // Any of the refused may have been one that was not to be streamed.
    let refused = Between {
        least: if counted.not_streamed == 0 {
            counted.refused
        } else {
            0
        },
        most: counted.refused,
    };
    let unended = u64::try_from(counted.unended).unwrap_or(0);

    // At best few failed and every call that can be the caller's own fault is.
    let own = callers.min(untimed - failed.least);
    let calls = ended + refused.least - own;
    // At worst as many as can be failed, and fast.
    let own_at_worst = callers.min(untimed - failed.most);
    let single_at_worst = untimed - failed.most - own_at_worst;
    let single_at_best = single.min(untimed - failed.least);

    let goodput = promise.map(|slo| slo.goodput.hundredths());
    // The share that kept `target`, had `missed` more calls missed it and
    // `any` more gone either way.
    let kept = |target: u64, of: Target, missed: u64, any: u64| {
        let histogram = match of {
            Target::First => &counted.first,
            Target::Each => &counted.each,
        };
        let ((_, below), (_, above)) = histogram.around(target);
        let least = match of {
            Target::First => below.saturating_sub(failed.most + own_at_worst + apart),
            Target::Each => (below + single_at_worst).saturating_sub(apart),
        };
        let (kept, of_all) = match of {
            Target::First => (above.min(ended - own - failed.least), calls),
            Target::Each => (
                above + single_at_best,
                ended + refused.least - (untimed - failed.least - single_at_best),
            ),
        };
        Between {
            least: share(least, ended + refused.most - own_at_worst + missed + any),
            most: share(kept + any, of_all + any),
        }
    };
    let targets = promise.map(|slo| {
        [
            (Target::First, slo.ttft.micros()),
            (Target::Each, slo.tpot.micros()),
        ]
    });
    let took = |histogram: &Histogram, of: Target| Took {
        now: histogram.within(goodput.unwrap_or(WITHOUT_A_PROMISE)),
        promised: targets
            .iter()
            .flatten()
            .find(|(target, _)| *target == of)
            .map(|(_, target)| {
                let ((over, _), (within, _)) = histogram.around(*target);
                Against {
                    target: *target,
                    kept: kept(*target, of, 0, 0),
                    edges: Span { over, within },
                }
            }),
    };
    let cut = elsewhere.cut.map(|cut| cut.min(unended));
    let gets = Gets {
        calls,
        failed: Between {
            least: failed.least + refused.least,
            most: failed.most + refused.most + cut.unwrap_or(unended),
        },
        callers: own,
        not_streamed: counted.not_streamed,
        unended,
        cut,
        share: goodput.unwrap_or(WITHOUT_A_PROMISE),
        first: took(&counted.first, Target::First),
        each: took(&counted.each, Target::Each),
    };
    let verdict = goodput.zip(targets).map(|(goal, targets)| {
        // The targets that are missed for certain, and those that may be, with
        // so many more calls that missed them or could have gone either way.
        let missed = |any: u64| -> Vec<Target> {
            let missed = |(of, target): &(Target, u64)| kept(*target, *of, 0, any).most < goal;
            targets.iter().filter(|t| missed(t)).map(|t| t.0).collect()
        };
        let may_be = |missed: u64, any: u64| -> Vec<Target> {
            let may_be =
                |(of, target): &(Target, u64)| kept(*target, *of, missed, any).least < goal;
            targets.iter().filter(|t| may_be(t)).map(|t| t.0).collect()
        };
        verdict(&gets, unread, missed, may_be)
    });
    (gets, verdict)
}

/// The verdict that nothing Tenir did not see could turn.
fn verdict(
    gets: &Gets,
    unread: Option<Unread>,
    missed: impl Fn(u64) -> Vec<Target>,
    may_be_missed: impl Fn(u64, u64) -> Vec<Target>,
) -> Verdict {
    if gets.calls < ENOUGH {
        return match unread {
            Some(unread) => Verdict::Unseen(unread.hole),
            // It is not that few called.
            None if gets.calls + gets.unended >= ENOUGH => Verdict::BrokeOff(gets.unended),
            None => Verdict::TooFew,
        };
    }
    // The most calls that nobody read, or nothing when nobody knows how many.
    let calls = unread.map_or(Some(0), |unread| unread.calls);
    let unseen = |or: Verdict| unread.map_or(or, |unread| Verdict::Unseen(unread.hole));
    let sure = missed(0);
    if !sure.is_empty() {
        let still = calls.map(missed).unwrap_or_default();
        return if still.is_empty() {
            unseen(Verdict::Missed(sure))
        } else {
            Verdict::Missed(still)
        };
    }
    let close = may_be_missed(0, 0);
    if !close.is_empty() {
        return Verdict::TooClose(close);
    }
    if !may_be_missed(gets.unended, 0).is_empty() {
        return Verdict::BrokeOff(gets.unended);
    }
    if calls.is_some_and(|calls| may_be_missed(gets.unended, calls).is_empty()) {
        Verdict::Kept
    } else {
        unseen(Verdict::Kept)
    }
}
