// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a team reads of the calls that its file describes and those that come:
//! a pull request, and one line of the model's card. They have lengths and how
//! many calls, and nothing of what a call says or whose it is.

use tenir_record::Name;
use tenir_record::traffic::{Shape, Tokens, Traffic};
use tenir_record::values::WorkloadRef;

use super::super::inspect::LENGTH_STEP;
use super::super::live::Between;
use super::super::live::lengths::{Day, Lengths};
use super::super::refusal::grouped;
use super::QUIET_DAYS;
use super::told::{Says, Told, at_least, at_most, margin, told};
use crate::state::CardLine;

/// What was found of a class whose shape is off.
pub struct Off<'a> {
    pub class: &'a Name,
    pub now: &'a Shape,
    pub sent: Lengths,
}

/// A class that gets another shape.
pub struct Change<'a> {
    pub off: Off<'a>,
    pub next: &'a Shape,
}

/// Those days, the first one first.
fn days(of: &[Day]) -> String {
    let days = of.iter().rev().map(|day| {
        let from = day.from.as_jiff();
        from.strftime("%Y-%m-%d").to_string()
    });
    days.collect::<Vec<_>>().join(" and ")
}

/// A length that was measured, as far as it is known.
fn known(of: Between<f64>) -> String {
    let (least, most) = (at_most(of.least), at_least(of.most));
    if least == most {
        return grouped(least.into());
    }
    format!("{} to {}", grouped(least.into()), grouped(most.into()))
}

/// A length that the file gives.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn exact(n: f64) -> String {
    grouped(n.round().max(0.0) as u64)
}

pub fn title(workload: &WorkloadRef) -> String {
    format!("Set the shape of {workload} to what its callers send")
}

/// The card's line about what callers send: of the class that differs most.
pub fn card(off: &[Off<'_>], last: &Day) -> Option<CardLine> {
    let all = off.iter().flat_map(|of| {
        let told = told(of.now, &of.sent).into_iter();
        told.map(|told| (of.class, told))
    });
    // How many times the one is the other.
    let apart = |of: &Told| (of.sent.least / of.said).max(of.said / of.sent.most);
    let (class, most) = all.max_by(|(_, a), (_, b)| apart(a).total_cmp(&apart(b)))?;
    Some(CardLine {
        label: "what callers send".to_owned(),
        value: format!(
            "{} prompts of {class} have at most {} tokens{}, and the file says {}",
            if most.is_half {
                "half of the"
            } else {
                "99 in 100"
            },
            known(most.sent),
            if last.estimated {
                " by an estimate"
            } else {
                ""
            },
            exact(most.said),
        ),
    })
}

/// The rows about one class.
fn rows(of: &Change<'_>, last: &Day, answers: Option<&Lengths>) -> String {
    let (now, sent, next) = (of.off.now, &of.off.sent, of.next);
    let says = Says::of(now);
    let mut rows = Vec::new();
    if now.prompt.shortest() != next.prompt.shortest() && matches!(now.prompt, Tokens::Between(..))
    {
        rows.push(("1 in 100 prompts has", says.shortest, sent.shortest));
    }
    rows.push(("Half of the prompts have", says.half, sent.half));
    rows.push(("99 in 100 prompts have", says.longest, sent.longest));
    if let Some(answers) = answers.filter(|_| now.output != next.output) {
        rows.push(("Half of the answers have", now.output.into(), answers.half));
    }
    let class = if last.estimated {
        format!("`{}`, {} calls: ", of.off.class, grouped(sent.calls))
    } else {
        String::new()
    };
    let rows = rows.into_iter().map(|(what, file, sent)| {
        let what = if class.is_empty() {
            what.to_owned()
        } else {
            what.to_lowercase()
        };
        format!(
            "| {class}{what} at most | {} tokens | {} tokens |\n",
            exact(file),
            known(sent)
        )
    });
    rows.collect()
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

/// The text of the pull request that writes `next` into `path`, where the file
/// has `traffic`. The version that serves takes `most` tokens. `of` are the days,
/// from the last one, and `answers` those of a model with one class.
pub fn body(
    workload: &WorkloadRef,
    path: &str,
    traffic: &Traffic,
    next: &[Change<'_>],
    of: &[Day],
    answers: Option<&Lengths>,
    most: u32,
) -> String {
    let Some(last) = of.first() else {
        return String::new();
    };
    let by = margin(last);
    let days = days(of);
    // Of a model with one class, the calls that named none are among them.
    let found = if last.estimated {
        format!(
            "By an estimate from the size of each call, the prompts that callers sent `{workload}` on {days} (UTC) were {by}% or more off what its file says."
        )
    } else {
        let calls: u64 = next.iter().map(|of| of.off.sent.calls).sum();
        format!(
            "The prompts of the {} calls that `{workload}` got on {days} (UTC) were {by}% or more off what its file says.",
            grouped(calls)
        )
    };
    let rows = next.iter().map(|of| rows(of, last, answers));
    let changes = next.iter().map(|of| {
        let (class, changes) = (of.off.class, changes(of.off.now, of.next));
        format!("- `traffic.{class}.shape`: {changes}\n")
    });

    // The longest call of the file as it is proposed, and of a version by it.
    let longest = traffic.iter().map(|(class, now)| {
        let next = next.iter().find(|of| of.off.class == class);
        let shape = next.map_or(&now.shape, |of| of.next);
        shape.longest_call()
    });
    let longest = u32::try_from(longest.max().unwrap_or_default()).unwrap_or(most);
    let takes = u64::from(longest).next_multiple_of(LENGTH_STEP);
    let takes = u32::try_from(takes).unwrap_or(most).min(most);
    let mut limits = Vec::new();
    if next
        .iter()
        .any(|of| of.off.sent.longest.most >= most.into())
    {
        limits.push(format!(
            "Calls over {} tokens are refused, and nothing here counts those.",
            grouped(most.into())
        ));
    }
    let mut longest = of.iter().filter_map(|day| day.longest);
    if longest.any(|sent| sent.least > takes.into()) {
        limits.push(
            "The next version refuses the longer calls that callers send, unless somebody writes a longer number into the file."
                .to_owned(),
        );
    }
    if next
        .iter()
        .any(|of| of.off.now.shared_prefix != of.next.shared_prefix)
    {
        limits.push(
            "Nothing counts `sharedPrefix`: it gets shorter so that it fits in the prompt."
                .to_owned(),
        );
    }
    limits.truncate(2);
    let limits = limits.iter().map(|says| format!(" {says}"));
    format!(
        "{found} A proof sends what the file says, so it should say what callers send.\n\n| | By the file | Sent |\n| --- | --- | --- |\n{}\nThis changes `{path}`:\n\n{}\n**What accepting does.** Only the file changes: the model serves on as it is, and its next proof sends these calls. By this file the next version takes calls of up to {} tokens, prompt and answer together, and the one that serves takes {}.{}\n\nSomebody in {} approves this pull request, and Tenir merges it. If you close it, Tenir does not ask again for {QUIET_DAYS} days, unless the calls move by {by}% again.",
        rows.collect::<String>(),
        changes.collect::<String>(),
        grouped(takes.into()),
        grouped(most.into()),
        limits.collect::<String>(),
        workload.team,
    )
}

/// Why Tenir closes its pull request, after its own mark.
pub fn back(of: &[Day]) -> String {
    format!(
        "what callers sent on {} no longer asks for this change.",
        days(of)
    )
}

/// The end of that sentence when the team has written another shape. The
/// classes that it names are those that the team has decided about.
const EDITED: &str = "in the file itself.";

pub fn edited(team: &Name, classes: &[&Name]) -> String {
    let classes: Vec<String> = classes.iter().map(|class| format!("`{class}`")).collect();
    let classes = classes.join(" and ");
    format!("{team} has changed the shape of {classes} {EDITED}")
}

/// Whether a pull request that Tenir closed with `said` leaves `class` open,
/// since the team wrote the shape of another one.
pub fn leaves_open(said: &str, class: &Name) -> bool {
    said.ends_with(EDITED) && !said.contains(&format!("`{class}`"))
}

pub fn gone(workload: &WorkloadRef) -> String {
    format!("{workload} is not accepted any more, or does not serve.")
}
