// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a shape says of the calls of a class, held against what callers sent,
//! and the shape that would say it.
//!
//! Each number of a file is held against the one length that it can say. For a
//! number that is what half of the prompts are no longer than, since a proof
//! sends that one length. For a range it is each of its ends, since a proof
//! sends every length between them as often as any other. How long a prompt of a
//! conversation is rests on its turns too, and which of the two is wrong nobody
//! counts, so that a team only hears of it.
//!
//! What callers sent is known between two bounds. A number of the file is
//! wrong only when both are off, on every day, and then it becomes the bound that
//! is nearer to it: Tenir never says more than it knows.

use std::cmp::Ordering;

use tenir_record::Name;
use tenir_record::traffic::{Shape, Tokens, Traffic};

use super::super::live::lengths::{Day, Lengths};
use super::super::live::{Between, ENOUGH, IN_A_ROW, OFF_BY};

/// By how much in a hundred a number has to be off on `day`. What a byte comes
/// to differs between classes, by more than [`OFF_BY`], so an estimate has to be
/// off by twice that.
pub fn margin(day: &Day) -> u32 {
    if day.estimated { 2 * OFF_BY } else { OFF_BY }
}

/// How long the prompts are that a proof sends by a shape.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Says {
    pub shortest: f64,
    pub half: f64,
    pub longest: f64,
}

impl Says {
    pub fn of(shape: &Shape) -> Self {
        let (from, to) = (shape.prompt.shortest(), shape.prompt.longest());
        let at = |percent: u32| {
            let (from, to) = (f64::from(from), f64::from(to));
            let of = |percent: u32| from + (to - from) * f64::from(percent) / 100.0;
            let Some(talk) = &shape.conversation else {
                return of(percent);
            };
            // Each turn adds an answer, and what the first has beyond the start
            // that they share: one token where they share none.
            let first = of(50);
            let own = shape.shared_prefix.map_or(1.0, |s| first - f64::from(s));
            let nth = (u64::from(talk.turns) * u64::from(percent)).div_ceil(100);
            let before = f64::from(u32::try_from(nth.max(1) - 1).unwrap_or(u32::MAX));
            first + before * (own + f64::from(shape.output))
        };
        Self {
            shortest: at(1),
            half: at(50),
            longest: at(99),
        }
    }
}

/// A length that a shape says, and what was sent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Told {
    /// It is of half of the prompts, and else of 99 in a hundred.
    pub is_half: bool,
    pub said: f64,
    pub sent: Between<f64>,
}

/// The lengths that `shape` can say, held against `sent`.
pub fn told(shape: &Shape, sent: &Lengths) -> Vec<Told> {
    let says = Says::of(shape);
    let of = |is_half| Told {
        is_half,
        said: if is_half { says.half } else { says.longest },
        sent: if is_half { sent.half } else { sent.longest },
    };
    match (shape.prompt, &shape.conversation) {
        (Tokens::Exactly(_), None) => vec![of(true)],
        (Tokens::Between(..), None) => vec![of(false)],
        (_, Some(_)) => vec![of(true), of(false)],
    }
}

/// Which way `sent` is off `said` by `by` in a hundred, when all that it can be
/// is.
pub fn off(said: f64, sent: Between<f64>, by: u32) -> Option<Ordering> {
    let (said, by) = (said * 100.0, said * f64::from(by));
    if sent.least * 100.0 >= said + by {
        Some(Ordering::Greater)
    } else if sent.most * 100.0 <= said - by {
        Some(Ordering::Less)
    } else {
        None
    }
}

/// Whether two shapes say something else of the prompts, by `by` in a hundred.
pub fn are_apart(one: &Shape, other: &Shape, by: u32) -> bool {
    let (one, other) = (Says::of(one), Says::of(other));
    let is_off = |one, other| {
        let other = Between {
            least: other,
            most: other,
        };
        off(one, other, by).is_some()
    };
    is_off(one.half, other.half) || is_off(one.longest, other.longest)
}

/// What the last days say of one class.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Is {
    /// Each of them was off its shape, the same way. These are the lengths of
    /// all of them.
    Off(Lengths),
    /// None of them was.
    AsTheFile,
    /// They do not agree, or too few calls came on one.
    Unclear,
}

/// Holds `shape` of `class` against `days`, from the last one.
pub fn is(class: &Name, shape: &Shape, days: &[Day]) -> Is {
    let of_it = days.iter().filter_map(|day| {
        let (_, sent) = day.prompts.iter().find(|(name, _)| name == class)?;
        sent.filter(|sent| sent.calls >= ENOUGH)
    });
    let sent: Vec<Lengths> = of_it.take(IN_A_ROW).collect();
    let is_off = |sent: &Lengths| {
        let by = days.first().map_or(OFF_BY, margin);
        let mut told = told(shape, sent).into_iter();
        told.any(|told| off(told.said, told.sent, by).is_some())
    };
    match sent.iter().copied().reduce(Lengths::and) {
        Some(all) if sent.len() >= IN_A_ROW => {
            if is_off(&all) {
                Is::Off(all)
            } else if sent.iter().any(is_off) {
                Is::Unclear
            } else {
                Is::AsTheFile
            }
        }
        _ => Is::Unclear,
    }
}

/// The unit of the second digit of `n`.
fn unit(n: f64) -> f64 {
    let mut unit = 1.0;
    while n / unit >= 100.0 {
        unit *= 10.0;
    }
    unit
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn whole(n: f64) -> u32 {
    n.clamp(0.0, f64::from(u32::MAX)) as u32
}

/// `n` as a person writes it, with two digits, and no more than it is.
pub fn at_most(n: f64) -> u32 {
    whole((n / unit(n)).floor() * unit(n))
}

/// The same, and no less than it is.
pub fn at_least(n: f64) -> u32 {
    whole((n / unit(n)).ceil() * unit(n))
}

/// `was`, by which the file says `said`, or the bound of `sent` that is nearer
/// to it when both are off.
fn next(was: u32, said: f64, sent: Between<f64>, by: u32) -> u32 {
    match off(said, sent, by) {
        Some(Ordering::Greater) => at_most(sent.least),
        Some(_) => at_least(sent.most),
        None => was,
    }
}

/// `shape` with those numbers changed that `sent` and `answers` show to be
/// wrong. Nothing where that is no number of its prompt.
///
/// Nothing either where the version that serves, which takes `most` tokens, would
/// not take its longest call.
pub fn proposed(
    shape: &Shape,
    sent: &Lengths,
    answers: Option<&Lengths>,
    by: u32,
    most: u32,
) -> Option<Shape> {
    let says = Says::of(shape);
    let mut to = shape.clone();
    to.prompt = match (shape.prompt, &shape.conversation) {
        (_, Some(_)) => return None,
        (Tokens::Exactly(n), None) => Tokens::Exactly(next(n, says.half, sent.half, by)),
        (Tokens::Between(from, until), None) => {
            let longest = next(until, says.longest, sent.longest, by);
            let shortest = next(from, says.shortest, sent.shortest, by);
            // They are all alike, which is no range.
            let shortest = if shortest < longest { shortest } else { from };
            if shortest >= longest {
                return None;
            }
            Tokens::Between(shortest, longest)
        }
    };
    if let Some(answers) = answers {
        to.output = next(shape.output, shape.output.into(), answers.half, by);
    }
    // The start that all share fits in the shortest prompt.
    let shortest = to.prompt.shortest();
    if let Some(shared) = to.shared_prefix.filter(|shared| *shared >= shortest) {
        let share = f64::from(shared) / f64::from(shape.prompt.shortest());
        let shared = at_most(f64::from(shortest) * share);
        to.shared_prefix = Some(shared).filter(|shared| (1..shortest).contains(shared));
        to.shared_prefix?;
    }
    let fits = to.longest_call() <= u128::from(most);
    (fits && to.prompt != shape.prompt).then_some(to)
}

/// Whether a version that is placed by a file with the shapes `next` in place of
/// `now` would refuse calls that it takes today: it takes its longest call from
/// the file. `days` say what callers send, of every class, however few.
pub fn cuts(now: &Traffic, next: &[(Name, Shape)], days: &[Day]) -> bool {
    let becomes = |class: &Name| {
        let next = next.iter().find(|(name, _)| name == class);
        let now = now.get(class.as_str()).map(|now| &now.shape);
        next.map(|(_, shape)| shape).or(now)
    };
    let longest = now.iter().filter_map(|(class, _)| becomes(class));
    let longest = longest.map(Shape::longest_call).max();
    let before = now.iter().map(|(_, now)| now.shape.longest_call()).max();
    let sent = days.iter().flat_map(|day| &day.prompts);
    let sent = sent.filter_map(|(class, sent)| {
        let prompt = whole(sent.as_ref()?.longest.most.ceil());
        Some(u128::from(prompt) + u128::from(becomes(class)?.output))
    });
    longest < before && longest < sent.max()
}
