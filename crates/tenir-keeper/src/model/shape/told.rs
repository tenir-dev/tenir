// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a shape says of the calls of a class, held against what callers sent,
//! and the shape that would say it.
//!
//! A proof sends prompts of one length for a number, and every length of a
//! range as often as any other. Each turn of a conversation carries what was
//! said before it, and a server counts each as a prompt. So what a shape says
//! is what half of those prompts, and 99 in a hundred, are no longer than.

use std::cmp::Ordering;

use tenir_record::traffic::{Shape, Tokens};

use super::super::live::lengths::{Day, Lengths};
use super::super::live::{Between, ENOUGH, IN_A_ROW, OFF_BY};
use tenir_record::Name;

/// How long the prompts are that a proof sends by a shape.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Says {
    pub half: f64,
    pub longest: f64,
}

/// By how much each turn of a conversation is longer than the one before it,
/// where its first prompt has `prompt` tokens.
fn grows_by(shape: &Shape, prompt: f64) -> f64 {
    // Where the calls share no start, a turn adds one token of its own.
    let own = shape.shared_prefix.map_or(1.0, |s| prompt - f64::from(s));
    own + f64::from(shape.output)
}

/// The turn that `percent` in a hundred of a conversation's are no later than.
fn turn(shape: &Shape, percent: u32) -> f64 {
    let turns = shape.conversation.as_ref().map_or(1, |c| c.turns);
    let nth = (u64::from(turns) * u64::from(percent)).div_ceil(100).max(1);
    f64::from(u32::try_from(nth).unwrap_or(u32::MAX))
}

impl Says {
    pub fn of(shape: &Shape) -> Self {
        let (from, to) = (shape.prompt.shortest(), shape.prompt.longest());
        let at = |percent: u32| {
            let of = |share: f64| f64::from(from) + (f64::from(to) - f64::from(from)) * share;
            if shape.conversation.is_none() {
                return of(f64::from(percent) / 100.0);
            }
            let first = of(0.5);
            first + (turn(shape, percent) - 1.0) * grows_by(shape, first)
        };
        Self {
            half: at(50),
            longest: at(99),
        }
    }
}

/// Which way `sent` is off what is said, when all that it can be is.
fn off(said: f64, sent: Between<f64>) -> Option<Ordering> {
    let said = said * 100.0;
    if sent.least * 100.0 >= said + said * f64::from(OFF_BY) / 100.0 {
        Some(Ordering::Greater)
    } else if sent.most * 100.0 <= said - said * f64::from(OFF_BY) / 100.0 {
        Some(Ordering::Less)
    } else {
        None
    }
}

/// Whether two shapes say something else of the prompts, by the same margin.
pub fn are_apart(one: &Shape, other: &Shape) -> bool {
    let (one, other) = (Says::of(one), Says::of(other));
    let is_off = |one, other| {
        let other = Between {
            least: other,
            most: other,
        };
        off(one, other).is_some()
    };
    is_off(one.half, other.half) || is_off(one.longest, other.longest)
}

/// What the last days say of one class.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Is {
    /// Each of them was off its shape, the same way.
    Off(Lengths),
    /// None of them was.
    AsTheFile,
    /// They do not agree, or too few calls came on one.
    Unclear,
}

/// Holds `shape` of `class` against `days`, from the last one.
pub fn is(class: &Name, shape: &Shape, days: &[Day]) -> Is {
    let says = Says::of(shape);
    let of_it = days.iter().filter_map(|day| {
        let (_, sent) = day.prompts.iter().find(|(name, _)| name == class)?;
        sent.filter(|sent| sent.calls >= ENOUGH)
    });
    let sent: Vec<Lengths> = of_it.take(IN_A_ROW).collect();
    let (Some(last), true) = (sent.first(), sent.len() >= IN_A_ROW) else {
        return Is::Unclear;
    };
    let half: Vec<_> = sent.iter().map(|s| off(says.half, s.half)).collect();
    let longest: Vec<_> = sent.iter().map(|s| off(says.longest, s.longest)).collect();
    let all = |of: &[Option<Ordering>]| of[0].is_some() && of.iter().all(|o| *o == of[0]);
    if all(&half) || all(&longest) {
        Is::Off(*last)
    } else if half.iter().chain(&longest).all(Option::is_none) {
        Is::AsTheFile
    } else {
        Is::Unclear
    }
}

/// `n` as a person writes it: its first two digits.
pub fn round(n: f64) -> u32 {
    let mut unit = 1.0;
    while n / unit >= 100.0 {
        unit *= 10.0;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let round = ((n / unit).round() * unit).min(f64::from(u32::MAX)) as u32;
    round
}

/// The same, and no more than `most`.
fn round_within(n: f64, most: f64) -> u32 {
    let round = round(n.min(most));
    if f64::from(round) <= most {
        return round;
    }
    let mut unit = 1;
    while round / unit >= 100 {
        unit *= 10;
    }
    round.saturating_sub(unit)
}

/// The middle of what a length can be.
pub fn middle(of: Between<f64>) -> f64 {
    f64::midpoint(of.least, of.most)
}

/// What of a shape the numbers tell beside the prompts.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Beside {
    pub answer: Option<f64>,
    /// How much of the start of a prompt the cache had.
    pub cached: Option<f64>,
}

impl Beside {
    /// What `day` says of a class with `shape`.
    pub fn of(day: &Day, shape: &Shape) -> Self {
        Self {
            answer: day.answers.map(|answers| middle(answers.half)),
            // The later turns of a conversation find those before them.
            cached: day.cached.filter(|_| shape.conversation.is_none()),
        }
    }
}

/// `shape` with the numbers of what callers sent, in the form that its team
/// gave it. Nothing where that form cannot say it: a call may take up to `most`
/// tokens.
///
/// What is not known stays. A number says one length, which is what half of the
/// prompts are no longer than. The start that all share stays too while it is
/// less than [`OFF_BY`] off, and gets shorter with the prompt where it no longer
/// fits in one.
pub fn proposed(shape: &Shape, sent: &Lengths, beside: Beside, most: u32) -> Option<Shape> {
    let is_off = |said: u32, sent: f64| {
        let sent = Between {
            least: sent,
            most: sent,
        };
        off(f64::from(said), sent).is_some() && round(sent.most) > 0
    };
    let mut next = shape.clone();
    if let Some(answer) = beside.answer.filter(|sent| is_off(shape.output, *sent)) {
        next.output = round(answer);
    }
    if let (Some(shared), Some(cached)) = (shape.shared_prefix, beside.cached)
        && is_off(shared, cached)
    {
        next.shared_prefix = Some(round(cached));
    }
    let (half, longest) = (middle(sent.half), middle(sent.longest));
    let room = f64::from(most) - f64::from(next.output);
    next.prompt = match (shape.prompt, &shape.conversation) {
        (Tokens::Exactly(_), None) => Tokens::Exactly(round_within(half, room)),
        (Tokens::Between(..), None) => {
            // So much of the range is between the two.
            let width = (longest - half) / 0.49;
            let shortest = half - width / 2.0;
            // Lengths that lie closer to the short end than to the long one are
            // in no such range: then its middle is right.
            let by_short = half - (half - middle(sent.shortest)).max(0.0) / 0.98;
            let shortest = shortest.max(by_short);
            // One length is no range.
            let shortest = shortest.min(half * 0.9);
            let longest = round_within(2.0 * half - shortest, room);
            let shortest = round(shortest).max(1);
            if shortest >= longest {
                return None;
            }
            Tokens::Between(shortest, longest)
        }
        (prompt, Some(_)) => {
            // The first prompt from which the turn in the middle has that length.
            let turn = turn(&next, 50);
            let shared = next.shared_prefix.map_or(-1.0, f64::from);
            let before = (turn - 1.0) * (f64::from(next.output) - shared);
            let first = if next.shared_prefix.is_some() {
                (half - before) / turn
            } else {
                half - before
            };
            match prompt {
                Tokens::Exactly(_) => Tokens::Exactly(round(first.max(0.0))),
                Tokens::Between(from, to) => {
                    let by = first.max(0.0) / f64::midpoint(from.into(), to.into());
                    let (from, to) = (round(f64::from(from) * by), round(f64::from(to) * by));
                    if from >= to {
                        return None;
                    }
                    Tokens::Between(from, to)
                }
            }
        }
    };
    let shortest = next.prompt.shortest();
    if let Some(shared) = next.shared_prefix.filter(|shared| *shared >= shortest) {
        if next.conversation.is_some() {
            // The length of its later turns rests on that start.
            return None;
        }
        let was = f64::from(shape.shared_prefix?) / f64::from(shape.prompt.shortest());
        next.shared_prefix = Some(round(f64::from(shortest) * was).min(shared));
    }
    let shared_fits = next
        .shared_prefix
        .is_none_or(|shared| (1..shortest).contains(&shared));
    let fits = shortest > 0 && shared_fits && next.longest_call() <= u128::from(most);
    (fits && next.prompt != shape.prompt).then_some(next)
}
