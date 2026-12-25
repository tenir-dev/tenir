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
//! miss of the model's. How many there can be of each ([`Most`]) comes from the
//! door and the servers, for all classes together or for the times in which a
//! pod of theirs was not read ([`Lost`]). So a class has a least and a most of
//! them, and a verdict is one that both bear out.
//!
//! The same holds for what no router counted, or nobody read ([`Unread`]): it
//! could have gone either way. An answer that broke off is no failure for
//! certain, since its caller may have left on purpose, and nothing tells that
//! caller from one who gave up on a server that hangs. So it never makes a
//! promise missed. Where it could make one missed, the promise is not called
//! kept either.

use std::collections::BTreeMap;

use tenir_record::traffic::Slo;

use super::{ENOUGH, Hole};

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
    /// most, when up to `none` of them, fast or slow, are no answers. Nothing
    /// without an answer.
    fn within(&self, share: u32, none: u64) -> Option<Span> {
        let answers = self
            .all()
            .checked_sub(none)
            .filter(|answers| *answers > 0)?;
        let first = |none: u64| {
            let enough = |count: u64| {
                u128::from(count.saturating_sub(none)) * u128::from(WHOLE)
                    >= u128::from(answers) * u128::from(share)
            };
            self.0.iter().find(|(_, count)| enough(**count))
        };
        let ((fastest, _), (slowest, _)) = first(0).zip(first(none))?;
        Some(Span {
            over: self.0.range(..fastest).next_back().map(|(edge, _)| *edge),
            within: ended(*slowest),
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
    /// for them. It does not say which of them asked for a streamed answer, so
    /// all of them count as such in a class whose answers were all streamed.
    pub refused: u64,
    /// The calls that a pod was chosen for.
    pub begun: u64,
    /// Those of them that are over without a whole answer: it broke off, or
    /// the caller left. Below zero when the router's counts are a call or two
    /// apart (`APART`).
    pub unended: i64,
}

impl Counted {
    /// Those with no time for each token.
    pub fn untimed(&self) -> u64 {
        self.first.all().saturating_sub(self.each.all())
    }

    /// Those that are over without a whole answer.
    pub fn over(&self) -> u64 {
        u64::try_from(self.unended).unwrap_or(0)
    }

    /// The calls with a whole answer, an error too.

    pub fn ended(&self) -> u64 {
        self.first.all() + self.not_streamed
    }

    /// Those of another router beside these.
    pub fn add(&mut self, other: &Self) {
        self.first.add(&other.first);
        self.each.add(&other.each);
        self.not_streamed += other.not_streamed;
        self.refused += other.refused;
        self.begun += other.begun;
        self.unended += other.unended;
    }
}

/// The most there can be of what the routers do not tell apart.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Most {
    /// The answers of a single token.
    pub single: u64,
    /// The calls refused for what the caller sent.
    pub callers: u64,
    /// The calls that failed, before their answer began or in it.
    pub failed: u64,
    /// The answers that a server cut.
    pub cut: u64,
}

impl std::ops::Add for Most {
    type Output = Self;

    fn add(self, more: Self) -> Self {
        Self {
            single: self.single + more.single,
            callers: self.callers + more.callers,
            failed: self.failed + more.failed,
            cut: self.cut + more.cut,
        }
    }
}

/// What there can be more of than was read, since a pod of the door or of the
/// servers was not read in `hole`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lost {
    pub hole: Hole,
    pub more: Most,
}

/// Calls that are in no router's numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unread {
    /// The last time in which a router was not read. Without one, the door sent
    /// them past a router that did not answer.
    pub hole: Option<Hole>,
    /// The most there can be. Nothing when nobody can say.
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
    /// How many of the calls that count kept it ([`Gets::calls`]).
    pub calls: Between<u64>,
    /// The share that they are, in hundredths of a percent.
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
    /// The most has those of the refused that may not have been streamed, and
    /// the least lacks those that the server may have refused for what the
    /// caller sent.
    pub calls: Between<u64>,
    /// How many failed. The most has the answers that a server may have cut.
    pub failed: Between<u64>,
    /// The streamed calls beside them that count for nothing, since the server
    /// refused them for what the caller sent.
    pub callers: Between<u64>,
    /// The calls whose answer was not streamed.
    pub not_streamed: u64,
    /// The calls that are over and have no whole answer: it broke off, or the
    /// caller left, before the first token or after it. What still runs is not
    /// among them. Such a call counts neither way.
    pub unended: u64,
    /// How many of these a server cut at most. The rest are callers who left
    /// ([`Gets::left`]).
    pub cut: u64,
    /// The share of the answers that the times are of, in hundredths of a
    /// percent: the promised one, or [`WITHOUT_A_PROMISE`].
    pub share: u32,
    pub first: Took,
    pub each: Took,
}

impl Gets {
    /// How many callers left before their answer ended.
    pub fn left(&self) -> Between<u64> {
        Between {
            least: self.unended - self.cut,
            most: self.unended,
        }
    }
}

/// Whether a class's promise is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Kept,
    /// These targets were missed. When the calls failed, both are.
    Missed(Vec<Target>),
    /// These could be either, and not because something was not read: the
    /// promised time is between two edges, or the numbers do not say which
    /// class's calls failed ([`Gets::failed`]). The last verdict stands.
    TooClose(Vec<Target>),
    /// Fewer than [`ENOUGH`] calls. The last verdict stands.
    TooFew,
    /// The answers that ended kept the promise, and the servers closed so many
    /// connections under a call that it could be missed. The last verdict
    /// stands.
    BrokeOff(u64),
    /// The answers that ended kept the promise, and so many callers left before
    /// theirs did that it would be missed if the model was why. Nothing says
    /// that it was, or that a server cut so many. The last verdict stands.
    Left(u64),
    /// The door sent up to so many calls past a router that did not answer, and
    /// no number says how they did. The last verdict stands.
    Past(u64),
    /// Not all of the pods were read in this time, and what they counted could
    /// turn what the others say. The last verdict stands.
    Unseen(Hole),
}

impl Verdict {
    /// Whether the promise is kept, or nothing when the last verdict stands.
    pub fn says(&self) -> Option<bool> {
        match self {
            Self::Kept => Some(true),
            Self::Missed(_) => Some(false),
            Self::TooClose(_)
            | Self::TooFew
            | Self::BrokeOff(_)
            | Self::Left(_)
            | Self::Past(_)
            | Self::Unseen(_) => None,
        }
    }
}

/// A class's counts, with the least and the most there can be of each kind of
/// call that they do not tell apart.
struct Known<'a> {
    counted: &'a Counted,
    single: Between<u64>,
    callers: Between<u64>,
    failed: Between<u64>,
    refused: Between<u64>,
    /// More times for each token than answers: the router's page shows some
    /// calls in one of the two and not yet in the other.
    apart: u64,
}

impl<'a> Known<'a> {
    fn new(counted: &'a Counted, most: Most) -> Self {
        let untimed = counted.untimed();
        let least = |a: u64, b: u64| untimed.saturating_sub(a.saturating_add(b));
        let (single, callers) = (most.single.min(untimed), most.callers.min(untimed));
        // What nobody can explain has failed.
        let failed = most.failed.min(untimed).max(least(single, callers));
        Self {
            single: Between {
                least: least(callers, failed),
                most: single,
            },
            callers: Between {
                least: least(single, failed),
                most: callers,
            },
            failed: Between {
                least: least(single, callers),
                most: failed,
            },
            // Any of the refused may have been one that was not to be streamed,
            // where the class has such calls at all.
            refused: Between {
                least: if counted.not_streamed == 0 {
                    counted.refused
                } else {
                    0
                },
                most: counted.refused,
            },
            apart: counted.each.all().saturating_sub(counted.first.all()),
            counted,
        }
    }

    /// The caller's own fault, when as few and when as many as can be failed.
    fn own(&self) -> (u64, u64) {
        let of = |failed: u64| self.callers.most.min(self.counted.untimed() - failed);
        (of(self.failed.least), of(self.failed.most))
    }

    fn calls(&self) -> Between<u64> {
        let ended = self.counted.first.all();
        Between {
            least: ended - self.own().0 + self.refused.least,
            most: ended - self.callers.least + self.refused.most,
        }
    }

    /// How many calls kept `target`.
    fn kept_by(&self, target: u64, of: Target) -> Between<u64> {
        let untimed = self.counted.untimed();
        match of {
            Target::First => {
                let ((_, below), (_, above)) = self.counted.first.around(target);
                let whole = self.callers.least + self.failed.least;
                Between {
                    // An error can come as fast as a first token.
                    least: below.saturating_sub(untimed - self.single.least + self.apart),
                    most: above.min(self.counted.first.all() - whole),
                }
            }
            Target::Each => {
                let ((_, below), (_, above)) = self.counted.each.around(target);
                Between {
                    least: (below + self.single.least).saturating_sub(self.apart),
                    most: above + self.single.most,
                }
            }
        }
    }

    /// The calls that kept `target`, and of how many, at worst and at best:
    /// with `missed` more that missed it, and `any` more gone either way.
    fn kept(&self, target: u64, of: Target, missed: u64, any: u64) -> [(u64, u64); 2] {
        let ended = self.counted.first.all();
        let untimed = self.counted.untimed();
        let histogram = match of {
            Target::First => &self.counted.first,
            Target::Each => &self.counted.each,
        };
        let ((_, below), (_, above)) = histogram.around(target);
        let (own_at_best, own_at_worst) = self.own();
        // At worst as many as can be failed, and fast.
        let worst = match of {
            Target::First => below.saturating_sub(self.failed.most + own_at_worst + self.apart),
            Target::Each => {
                (below + untimed - self.failed.most - own_at_worst).saturating_sub(self.apart)
            }
        };
        let (best, of_all) = match of {
            Target::First => {
                // The slow ones are the callers' own fault, and no other.
                let whole = ended - self.failed.least;
                let own = whole.saturating_sub(above).max(self.callers.least);
                let whole = whole - own.min(own_at_best);
                (above.min(whole), whole + self.failed.least)
            }
            Target::Each => {
                let single = self.single.most.min(untimed - self.failed.least);
                (above + single, ended - untimed + self.failed.least + single)
            }
        };
        [
            (
                worst,
                ended - own_at_worst + self.refused.most + missed + any,
            ),
            (best + any, of_all + self.refused.least + missed + any),
        ]
    }
}

/// What a class is held against.
struct Promise {
    goal: u32,
    targets: [(Target, u64); 2],
}

impl Promise {
    fn of(slo: &Slo) -> Self {
        Self {
            goal: slo.goodput.hundredths(),
            targets: [
                (Target::First, slo.ttft.micros()),
                (Target::Each, slo.tpot.micros()),
            ],
        }
    }

    fn targets(&self, below: impl Fn(u64, Target) -> (u64, u64)) -> Vec<Target> {
        let below = |(of, target): &&(Target, u64)| {
            let (kept, all) = below(*target, *of);
            share(kept, all) < self.goal
        };
        self.targets.iter().filter(below).map(|t| t.0).collect()
    }

    /// The targets that are missed for certain, had `missed` more calls missed
    /// them too, and with `any` more gone either way.
    fn missed(&self, known: &Known, missed: u64, any: u64) -> Vec<Target> {
        self.targets(|target, of| known.kept(target, of, missed, any)[1])
    }

    /// Those that may be.
    fn may_be_missed(&self, known: &Known, missed: u64, any: u64) -> Vec<Target> {
        self.targets(|target, of| known.kept(target, of, missed, any)[0])
    }

    /// That the calls which ended kept it, and the others would have had to.
    fn broke_off(&self, known: &Known, over: Over) -> Option<Verdict> {
        let turns = |calls: u64| !self.missed(known, calls, 0).is_empty();
        if turns(over.cut) {
            Some(Verdict::BrokeOff(over.cut))
        } else {
            turns(over.all).then_some(Verdict::Left(over.all))
        }
    }

    /// What the counts of a class say, or else the targets that can be either.
    fn told(&self, known: &Known, over: Over) -> Result<Verdict, Vec<Target>> {
        if known.calls().least < ENOUGH {
            return Err(vec![Target::First, Target::Each]);
        }
        let missed = self.missed(known, 0, 0);
        if !missed.is_empty() {
            return Ok(Verdict::Missed(missed));
        }
        let either = |missed: u64| match self.may_be_missed(known, missed, 0) {
            close if close.is_empty() => Ok(Verdict::Kept),
            close => Err(close),
        };
        either(0)?;
        match self.broke_off(known, over) {
            Some(verdict) => Ok(verdict),
            None => either(over.all),
        }
    }
}

/// The calls that are over without an end, and how many of them the servers
/// closed.
#[derive(Clone, Copy)]
struct Over {
    all: u64,
    cut: u64,
}

/// What the callers of a class got, and whether that is what `promise` says.
/// A class without one has no verdict. `read` is the most that the door and the
/// servers were read to have, `lost` what they can have had besides, and
/// `unread` the calls that are not among those `counted`.
pub fn judged(
    promise: Option<&Slo>,
    counted: &Counted,
    read: Most,
    lost: &[Lost],
    unread: Option<Unread>,
) -> (Gets, Option<Verdict>) {
    let most = |but: Option<usize>| {
        let lost = lost.iter().enumerate().filter(|(i, _)| Some(*i) != but);
        lost.fold(read, |all, (_, lost)| all + lost.more)
    };
    let all = most(None);
    let known = Known::new(counted, all);
    let unended = counted.over();

    let promise = promise.map(Promise::of);
    let share_of = promise.as_ref().map_or(WITHOUT_A_PROMISE, |p| p.goal);
    let took = |histogram: &Histogram, of: Target, none: u64| Took {
        now: histogram.within(share_of, none),
        promised: promise.as_ref().map(|promise| {
            let (_, target) = promise.targets[usize::from(of == Target::Each)];
            let ((over, _), (within, _)) = histogram.around(target);
            let [worst, best] = known.kept(target, of, 0, 0);
            Against {
                target,
                calls: known.kept_by(target, of),
                kept: Between {
                    least: share(worst.0, worst.1),
                    most: share(best.0, best.1),
                },
                edges: Span { over, within },
            }
        }),
    };
    let cut = all.cut.min(unended);
    let gets = Gets {
        calls: known.calls(),
        failed: Between {
            least: known.failed.least + known.refused.least,
            most: known.failed.most + known.refused.most + cut,
        },
        callers: known.callers,
        not_streamed: counted.not_streamed,
        unended,
        cut,
        share: share_of,
        first: took(
            &counted.first,
            Target::First,
            counted.untimed() - known.single.least,
        ),
        each: took(&counted.each, Target::Each, 0),
    };
    let over = Over {
        all: unended,
        cut: read.cut.min(unended),
    };
    let verdict = promise.map(|promise| {
        let told = |most: Most| promise.told(&Known::new(counted, most), over);
        let few = known.calls().most < ENOUGH;
        verdict(&promise, &known, over, unread).unwrap_or_else(|| match told(read) {
            _ if few => Verdict::TooFew,
            Err(close) => Verdict::TooClose(close),
            // Whichever pod's numbers would settle it.
            Ok(_) => {
                let settles = |but: &usize| told(most(Some(*but))).is_ok();
                let one = (0..lost.len()).find(settles);
                Verdict::Unseen(lost[one.unwrap_or(0)].hole)
            }
        })
    });
    (gets, verdict)
}

/// The verdict that nothing Tenir did not see could turn, or why there is none,
/// unless what was read of the door and the servers is why.
fn verdict(
    promise: &Promise,
    known: &Known,
    over: Over,
    unread: Option<Unread>,
) -> Option<Verdict> {
    // The most calls that no router's number has.
    let any = unread.map_or(Some(0), |unread| unread.calls);
    let unseen = match unread.and_then(|unread| unread.hole) {
        Some(hole) => Verdict::Unseen(hole),
        None => Verdict::Past(any.unwrap_or(0)),
    };
    let calls = known.calls().most;
    if calls < ENOUGH {
        if any.is_none_or(|any| calls + any >= ENOUGH) {
            return Some(unseen);
        }
        // It is not that few called.
        let kept = calls == 0 || promise.may_be_missed(known, 0, 0).is_empty();
        let many = kept && calls + over.all >= ENOUGH;
        return many.then(|| promise.broke_off(known, over)).flatten();
    }
    Some(match promise.told(known, over).ok()? {
        Verdict::Missed(_) => match any.map(|any| promise.missed(known, 0, any)) {
            Some(still) if !still.is_empty() => Verdict::Missed(still),
            _ => unseen,
        },
        Verdict::Kept
            if any.is_none_or(|any| !promise.may_be_missed(known, over.all, any).is_empty()) =>
        {
            unseen
        }
        verdict => verdict,
    })
}
