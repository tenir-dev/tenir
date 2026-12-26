// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a team reads of the calls that its file describes and those that come:
//! a pull request, and one line of the model's card. They have lengths and how
//! many calls, and nothing of what a call says or whose it is.

use tenir_record::Name;
use tenir_record::traffic::{Shape, Tokens};
use tenir_record::values::{Timestamp, WorkloadRef};

use super::super::live::lengths::{Day, Lengths};
use super::super::live::{ENOUGH, OFF_BY};
use super::super::refusal::grouped;
use super::QUIET_DAYS;
use super::told::{Beside, Says, are_apart, middle, round};
use crate::state::CardLine;

/// What was found of a class whose shape is off.
pub struct Off<'a> {
    pub class: &'a Name,
    pub now: &'a Shape,
    pub sent: Lengths,
}

fn day(at: &Timestamp) -> String {
    at.as_jiff().strftime("%Y-%m-%d").to_string()
}

/// A length that was measured.
fn about(n: f64) -> String {
    format!("about {}", grouped(round(n).into()))
}

/// A length that the file gives.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn exact(n: f64) -> String {
    grouped(n.round().max(0.0) as u64)
}

pub fn title(workload: &WorkloadRef) -> String {
    format!("Set the shape of {workload} to what its callers send")
}

/// The card's line about what callers send.
pub fn card(off: &[Off<'_>], last: &Day) -> CardLine {
    let classes = off.iter().map(|of| {
        let says = Says::of(of.now);
        format!(
            "{}: half of the prompts have up to {} tokens and 99 in 100 up to {}, over {} calls, where its file says {} and {}",
            of.class,
            about(middle(of.sent.half)),
            about(middle(of.sent.longest)),
            grouped(of.sent.calls),
            exact(says.half),
            exact(says.longest),
        )
    });
    let classes: Vec<String> = classes.collect();
    let estimate = if last.estimated { ", an estimate" } else { "" };
    CardLine {
        label: "what callers send".to_owned(),
        value: format!("{} ({}{estimate})", classes.join("; "), day(&last.from)),
    }
}

/// `chat`, held against the file.
fn table(of: &Off<'_>, last: &Day) -> String {
    let says = Says::of(of.now);
    let mut rows = vec![
        (
            "Half of the prompts have up to",
            exact(says.half),
            middle(of.sent.half),
        ),
        (
            "99 in 100 prompts have up to",
            exact(says.longest),
            middle(of.sent.longest),
        ),
    ];
    let beside = Beside::of(last, of.now);
    if let Some(answer) = beside.answer {
        rows.push((
            "Half of the answers have up to",
            exact(of.now.output.into()),
            answer,
        ));
    }
    if let (Some(shared), Some(cached)) = (of.now.shared_prefix, beside.cached) {
        rows.push((
            "The start that prompts share, by what the cache had of one",
            exact(shared.into()),
            cached,
        ));
    }
    let rows = rows
        .into_iter()
        .map(|(what, file, sent)| format!("| {what} | {file} tokens | {} tokens |\n", about(sent)));
    format!(
        "| Class `{}` | By the file | Sent on {} |\n| --- | --- | --- |\n{}",
        of.class,
        day(&last.from),
        rows.collect::<String>()
    )
}

/// `` `prompt: 2000` becomes `prompt: 9100` ``, for each field that changes.
fn changes(now: &Shape, next: &Shape) -> String {
    let shared = |shape: &Shape| {
        shape
            .shared_prefix
            .map_or_else(String::new, |n| n.to_string())
    };
    let fields = [
        ("prompt", now.prompt.to_string(), next.prompt.to_string()),
        ("sharedPrefix", shared(now), shared(next)),
        ("output", now.output.to_string(), next.output.to_string()),
    ];
    let fields = fields.iter().filter(|(_, now, next)| now != next);
    let fields: Vec<String> = fields
        .map(|(key, now, next)| format!("`{key}: {now}` becomes `{key}: {next}`"))
        .collect();
    fields.join(", ")
}

/// What is an estimate, and what the numbers do not tell.
fn limits(next: &[(&Name, &Shape, &Shape)], off: &[Off<'_>], last: &Day) -> Vec<String> {
    let mut says = vec![
        "Prometheus counts lengths in steps, so each one is known between two bounds. The middle of the two is given here, and Tenir proposes a change only when both are off."
            .to_owned(),
    ];
    if last.estimated {
        says.push(
            "The lengths are an estimate: the prompts of one class among several are counted in bytes, and turned into tokens by what a byte came to over all calls of the model that day."
                .to_owned(),
        );
        says.push(
            "`output` stays as it is written: nothing counts how long the answers of one class are, nor what the cache had of its prompts."
                .to_owned(),
        );
    }
    for (class, now, next) in next {
        let mut of_it = Vec::new();
        if now.shared_prefix.is_some() {
            let beside = Beside::of(last, now);
            of_it.push(match (now.shared_prefix == next.shared_prefix, beside.cached) {
                (true, Some(_)) => None,
                (true, None) => Some("`sharedPrefix` stays as it is written, since no number tells it"),
                (false, Some(_)) => {
                    Some("`sharedPrefix` is an estimate, since a cache also has whole prompts that came before")
                }
                (false, None) => Some(
                    "no number tells `sharedPrefix`, and it has to be shorter than the prompt, so it keeps its share of that",
                ),
            });
        }
        if now.conversation.is_some() {
            of_it.push(Some(
                "`turns` and `gap` stay as they are written, since no number tells them, and `prompt` is the first of a conversation whose turns come to these lengths",
            ));
        }
        let longest = off.iter().find(|of| of.class == *class);
        let longest = longest.map(|of| middle(of.sent.longest));
        let is_said = Says::of(next).longest;
        if longest.is_some_and(|l| (l - is_said).abs() * 100.0 >= is_said * f64::from(OFF_BY)) {
            of_it.push(Some(match next.prompt {
                Tokens::Exactly(_) => {
                    "`prompt` is one number, so it matches the half and cannot match the longest ones too: a range would come closer"
                }
                Tokens::Between(..) => {
                    "a proof sends each length of a range equally often, so no range matches both the half and the longest of these, and this one matches the half"
                }
            }));
        }
        let of_it: Vec<&str> = of_it.into_iter().flatten().collect();
        if !of_it.is_empty() {
            says.push(format!("For `{class}`, {}.", of_it.join("; ")));
        }
    }
    says
}

/// The text of the pull request that writes `next` into `path`: of each class
/// its shape now and the next one. `days` are from the last one.
pub fn body(
    workload: &WorkloadRef,
    path: &str,
    off: &[Off<'_>],
    next: &[(&Name, &Shape, &Shape)],
    days: &[Day],
) -> String {
    let Some(last) = days.first() else {
        return String::new();
    };
    let tables: Vec<String> = off.iter().map(|of| table(of, last)).collect();
    let calls = |day: &Day| {
        let of_it = off.iter().filter_map(|of| {
            let (_, sent) = day.prompts.iter().find(|(class, _)| class == of.class)?;
            Some(format!(
                "{} of `{}`",
                grouped(sent.as_ref()?.calls),
                of.class
            ))
        });
        format!("{}: {}", day_of(day), of_it.collect::<Vec<_>>().join(", "))
    };
    let calls: Vec<String> = days.iter().map(calls).collect();
    let changes = next
        .iter()
        .map(|(class, now, next)| format!("- `traffic.{class}.shape`: {}\n", changes(now, next)));
    let limits = limits(next, off, last);
    let limits = limits.iter().map(|says| format!("- {says}\n"));
    format!(
        "What callers send `{workload}` is not what its file says, and a proof is only as good as the calls that it sends. The prompts were off by {OFF_BY}% or more on two full days in a row.\n\n{}\nThe calls counted (UTC): {}. Under {ENOUGH} on a day, Tenir proposes nothing.\n\nThis changes `{path}` and nothing else:\n\n{}\nWhat the numbers cannot tell:\n\n{}\n**What accepting does.** It changes the file alone. The model serves on as it is: no new version, no restart and no proof come of it. The next proof of the model sends calls of this shape.\n\nSomebody in {} approves this pull request, and Tenir merges it. If the team closes it, Tenir proposes no shape for {QUIET_DAYS} days, unless what callers send moves by {OFF_BY}% again. What the team writes into the file itself stays.",
        tables.join("\n"),
        calls.join("; "),
        changes.collect::<String>(),
        limits.collect::<String>(),
        workload.team,
    )
}

fn day_of(of: &Day) -> String {
    day(&of.from)
}

/// Why Tenir closes its pull request, after its own mark.
pub fn back(days: &[Day]) -> String {
    let days: Vec<String> = days.iter().rev().map(day_of).collect();
    format!(
        "what callers sent on {} asks for no other shape than the file has.",
        days.join(" and ")
    )
}

/// The part of that sentence by which a keeper that starts again knows that the
/// team has decided.
pub const EDITED: &str = "has changed the shape in the file itself";

pub fn edited(team: &Name) -> String {
    format!("{team} {EDITED}.")
}

pub fn gone(workload: &WorkloadRef) -> String {
    format!("{workload} is not accepted any more, or does not serve.")
}

/// Whether two shapes differ enough to ask a team about.
pub fn is_worth(now: &Shape, next: &Shape) -> bool {
    are_apart(now, next)
}
