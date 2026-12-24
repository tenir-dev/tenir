// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What Tenir's card says that rests on the other workloads, said
//! again over main as it is: the keeper's test before it makes a card
//! again, and every acceptance's before it commits the card's draft (the
//! command line, the console, Slack and the onboarding sample), so that
//! they all read a card alike.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use tenir_charter::{Outcome, Request, Revision, verdict};
use tenir_githost::drafted::{CardCheck, Draft, NotSaid};
use tenir_packs::Index;
use tenir_record::charter::Allocation;
use tenir_record::parse::from_yaml;
use tenir_record::values::{Quantity, Timestamp};
use tenir_record::workload::{Workload, WorkloadAllocation};
use tenir_record::{Name, RecordError, Snapshot};

fn now() -> Timestamp {
    Timestamp::parse(&jiff::Timestamp::now().to_string()).expect("the clock is a valid time")
}

/// How many sessions of `cpu` and `memory` fit in the team's allocation
/// next to its other accepted workloads, at their own `atOnce`: at most
/// `max`, and 0 when none fits. With no allocation for the team, `None`.
/// Where none fits the draft proposes 1, and the gate sends the room for it
/// to ops.
pub fn sessions_that_fit(
    cpu: &Quantity,
    memory: &Quantity,
    share: Option<&Allocation>,
    others: &[&Workload],
    max: u32,
) -> Option<u32> {
    let share = share?;
    let held = |f: fn(&WorkloadAllocation) -> u128| {
        others
            .iter()
            .filter_map(|o| o.allocation.as_ref())
            .map(|o| f(o) * u128::from(o.at_once))
            .sum::<u128>()
    };
    let free_cpu = share.cpu.millis().saturating_sub(held(|o| o.cpu.millis()));
    let free_memory = share
        .memory
        .millis()
        .saturating_sub(held(|o| o.memory.millis()));
    let fit = (free_cpu / cpu.millis().max(1)).min(free_memory / memory.millis().max(1));
    Some(u32::try_from(fit).unwrap_or(u32::MAX).min(max.max(1)))
}

/// What an agent's draft proposes of its sessions at once, from
/// [`sessions_that_fit`].
pub fn at_once_words(team: &Name, fit: Option<u32>, max: u32) -> String {
    match fit {
        None => format!(
            "1 running at once: {team} has no allocation in the charter, so the gate asks ops for one"
        ),
        Some(0) => format!(
            "1 running at once: none fits in {team}'s allocation next to its other workloads, so 1 is proposed and the gate asks ops for the room"
        ),
        Some(n) => format!(
            "{n} running at once, what {team}'s allocation holds next to its other workloads, at most its {max} sessions"
        ),
    }
}

/// What a dry run of the gate says about the pull request with the draft,
/// as the author accepts it, every push theirs: what would need ops, and
/// what would be refused.
pub fn dry_run(base: &Snapshot, head: &Snapshot, author: &str, packs: &Index) -> Vec<String> {
    needs(base, head, author, packs)
        .into_iter()
        .map(|need| need.to_string())
        .collect()
}

/// What a dry run of the gate says of one change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Need {
    /// Ops approve it, for these reasons.
    Ops { change: String, why: Vec<String> },
    /// Nobody can approve it, for this reason.
    Refused { change: String, why: String },
}

impl std::fmt::Display for Need {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Need::Ops { change, why } => write!(f, "{change}: {}", why.join("; ")),
            Need::Refused { change, why } => write!(f, "{change}: refused, {why}"),
        }
    }
}

/// [`dry_run`], each change by itself.
pub fn needs(base: &Snapshot, head: &Snapshot, author: &str, packs: &Index) -> Vec<Need> {
    let pushers = [author.to_owned()];
    let report = verdict(
        Revision {
            snapshot: base,
            errors: &[],
        },
        Revision {
            snapshot: head,
            errors: &[],
        },
        Request {
            actor: author,
            pushers: Some(&pushers),
            approvals: &[],
            rendered: true,
            now: now(),
        },
        packs,
    );
    report
        .verdicts
        .iter()
        .filter_map(|v| match &v.outcome {
            Outcome::Needs { from } => {
                let why: Vec<String> = from
                    .iter()
                    .filter(|r| r.crew == "ops")
                    .map(|r| r.why.clone())
                    .collect();
                (!why.is_empty()).then(|| Need::Ops {
                    change: v.change.clone(),
                    why,
                })
            }
            Outcome::Refused { why } => Some(Need::Refused {
                change: v.change.clone(),
                why: why.clone(),
            }),
            Outcome::Allowed { .. } => None,
        })
        .collect()
}

/// The card's lines of what needs ops, from [`dry_run`].
pub fn needs_ops_lines(needs: &[String]) -> String {
    if needs.is_empty() {
        return "Needs ops:       nothing\n".to_owned();
    }
    let mut out = String::new();
    for (i, need) in needs.iter().enumerate() {
        let label = if i == 0 { "Needs ops:" } else { "" };
        let _ = writeln!(out, "{label:<17}{need}");
    }
    out
}

/// The rows of a model's card that say what ops approve, and what nobody can,
/// from [`needs`]. The card is of one model, so no line names it, and one
/// with nothing to say has no row.
pub fn model_needs(needs: &[Need]) -> Vec<(&'static str, Vec<String>)> {
    let ops = needs.iter().filter_map(|need| match need {
        Need::Ops { why, .. } => Some(why.clone()),
        Need::Refused { .. } => None,
    });
    let refused = needs.iter().filter_map(|need| match need {
        Need::Refused { why, .. } => Some(why.clone()),
        Need::Ops { .. } => None,
    });
    [
        ("Needs ops", ops.flatten().collect::<Vec<String>>()),
        ("In the way", refused.collect()),
    ]
    .into_iter()
    .filter(|(_, lines)| !lines.is_empty())
    .collect()
}

/// The record the gate judges once main is in the pull request, as a card's
/// dry run reads it: main as it is, with the declaration's own folder as the
/// head holds it and the drafted files over it. Built so for a task's card,
/// an agent's and their comparison alike, so that a card made while the
/// pull request was behind main reads the same once main moved.
pub fn over_main(
    main: &Snapshot,
    head: &BTreeMap<String, Vec<u8>>,
    folder: &str,
    drafted: &BTreeMap<String, Vec<u8>>,
) -> (Snapshot, Vec<RecordError>) {
    let folder = format!("{}/", folder.trim_end_matches('/'));
    let mut files = main.files.clone();
    files.retain(|path, _| !path.starts_with(&folder));
    files.extend(
        head.iter()
            .filter(|(path, _)| path.starts_with(&folder))
            .map(|(path, bytes)| (path.clone(), bytes.clone())),
    );
    files.extend(drafted.clone());
    Snapshot::from_files(files)
}

/// Where a record that a card's comparison reads holds a charter or a
/// workload's file that does not read, as one that a newer `tenir` wrote
/// with a field this one does not know: the loader leaves such a file out,
/// and a comparison without it would say the card still holds.
fn unreadable(errors: &[RecordError]) -> Result<(), NotSaid> {
    match errors
        .iter()
        .find(|e| e.path.starts_with("charter/") || e.path.starts_with("workloads/"))
    {
        Some(e) => Err(NotSaid::Unread(format!(
            "this tenir cannot read the record on main ({e}): bring tenir to the keeper's version"
        ))),
        None => Ok(()),
    }
}

/// What a card made on an older main says that rests on other workloads,
/// said again over `main` as it is: what needs ops, from the
/// gate's dry run of the declaration's own files with the card's draft over
/// main, as the gate judges the pull request once main is in it; and, for
/// an agent whose draft proposed how many sessions run at once, how many
/// fit next to the team's other workloads. `Err` says what the card says
/// and what it would say now, where one differs, or what could not be
/// read. The charter is not
/// compared here: a change of it stops `tenir accept` by itself.
pub fn card_holds_on(
    card: &str,
    main: &Snapshot,
    head: &BTreeMap<String, Vec<u8>>,
    folder: &str,
    author: &str,
    packs: &Index,
) -> Result<(), NotSaid> {
    let folder = format!("{}/", folder.trim_end_matches('/'));
    let draft = Draft::read(card).ok_or_else(|| {
        NotSaid::Unread("Tenir's card holds no draft that can be read".to_owned())
    })?;
    let (with_draft, errors) = over_main(main, head, &folder, &draft.files);
    unreadable(&errors)?;
    // Read as the console reads the card's rows, so that a need over two
    // lines reads the same on both sides.
    let row = |card: &str, of: &str| {
        rows(card)
            .into_iter()
            .find(|(label, _)| label == of)
            .map(|(_, value)| value)
    };
    let file = format!("{folder}workload.yaml");
    let drafted = draft
        .files
        .get(&file)
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|text| from_yaml::<Workload>(text).ok());
    if drafted.as_ref().is_some_and(|w| w.model.is_some()) {
        let now = needs(main, &with_draft, author, packs);
        let now = model_needs(&now);
        for label in ["Needs ops", "In the way"] {
            let said = row(card, label).unwrap_or_else(|| "nothing".to_owned());
            let now = now
                .iter()
                .find(|(l, _)| *l == label)
                .map_or_else(|| "nothing".to_owned(), |(_, lines)| lines.join("; "));
            if said != now {
                return Err(NotSaid::Differs(format!(
                    "under \"{label}\" the card says: {said}; over main as it is now: {now}"
                )));
            }
        }
        return Ok(());
    }
    let said = row(card, "Needs ops").unwrap_or_else(|| "nothing said".to_owned());
    let now = row(
        &format!(
            "```text\n-\n{}```",
            needs_ops_lines(&dry_run(main, &with_draft, author, packs))
        ),
        "Needs ops",
    )
    .unwrap_or_default();
    if said != now {
        return Err(NotSaid::Differs(format!(
            "the card says it needs of ops: {said}; over main as it is now: {now}"
        )));
    }
    // An agent's draft proposes as many sessions at once as fit next to
    // the team's other workloads, where its owner wrote no allocation: one
    // item of the card's "Proposed" row, which is compared whole.
    let Some(proposed) = row(card, "Proposed") else {
        return Ok(());
    };
    let at_once = |item: &str| {
        item.split_once(" running at once")
            .is_some_and(|(n, rest)| {
                n.parse::<u32>().is_ok() && (rest.starts_with(':') || rest.starts_with(','))
            })
    };
    if !proposed.split(" · ").any(at_once) {
        return Ok(());
    }
    let w = drafted.ok_or_else(|| {
        NotSaid::Unread(format!(
            "the card proposes sessions at once, and its drafted {file} cannot be read"
        ))
    })?;
    let charter = crate::actions::charter(main)
        .map_err(|e| NotSaid::Unread(format!("the charter on main cannot be read: {e}")))?;
    if w.workload_type.has_sessions()
        && let Some(a) = &w.allocation
    {
        let others: Vec<&Workload> = main
            .workloads
            .iter()
            .filter(|(other, d)| {
                other.team == w.team
                    && format!("workloads/{}/{}/", other.team, other.name) != folder
                    && d.workload.completeness(d.scenarios.len())
                        != tenir_record::Completeness::Declared
            })
            .map(|(_, d)| &d.workload)
            .collect();
        let max = w.serve.clone().unwrap_or_default().sessions_max();
        let share = charter.team_allocation(&w.team);
        let fits = at_once_words(
            &w.team,
            sessions_that_fit(&a.cpu, &a.memory, share, &others, max),
            max,
        );
        let now: Vec<&str> = proposed
            .split(" · ")
            .map(|item| if at_once(item) { fits.as_str() } else { item })
            .collect();
        let now = now.join(" · ");
        if now != proposed {
            return Err(NotSaid::Differs(format!(
                "the card proposes {proposed}; over main as it is now: {now}"
            )));
        }
    }
    Ok(())
}

/// The check of [`card_holds_on`] that every acceptance hands the Git
/// host: the command line, the console, Slack and the onboarding sample.
pub fn card_check(packs: Index) -> CardCheck {
    std::sync::Arc::new(move |on| {
        let (main, errors) = Snapshot::from_files(on.main.clone());
        unreadable(&errors)?;
        card_holds_on(on.card, &main, on.head, on.folder, on.author, &packs)
    })
}

/// [`card_check`] with the packs built into this binary; where they do not
/// read, every comparison says so, and the acceptance stops.
pub fn builtin_card_check() -> CardCheck {
    match Index::builtin() {
        Ok(packs) => card_check(packs),
        Err(errors) => {
            let why = format!("the packs in this build are invalid: {errors:?}");
            std::sync::Arc::new(move |_| Err(NotSaid::Unread(why.clone())))
        }
    }
}

/// The rows of Tenir's card in a comment: the first text block's lines
/// after its title, each a label and its value. A line without a label goes
/// on the row above, as the needs for ops do.
pub fn rows(comment: &str) -> Vec<(String, String)> {
    let mut lines = Vec::new();
    let Some(start) = comment.find("```text\n") else {
        return lines;
    };
    let block = &comment[start + "```text\n".len()..];
    let block = &block[..block.find("```").unwrap_or(block.len())];
    for line in block.lines().skip(1) {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        match line.split_once(": ") {
            Some((label, value)) if !label.starts_with(' ') && !label.is_empty() => {
                lines.push((label.to_owned(), value.trim().to_owned()));
            }
            _ => {
                if let Some((_, value)) = lines.last_mut() {
                    value.push_str("; ");
                    value.push_str(line.trim());
                }
            }
        }
    }
    lines
}
