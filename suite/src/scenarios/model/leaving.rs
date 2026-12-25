// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What `tenir retire` says before a model goes: what goes, what comes back,
//! and who still calls it. The count of the calls is held against what the
//! callers themselves had, and the rest against the cluster.
//!
//! The forms of its lines are the product's (`crates/tenir-api/src/leaving.rs`).

use anyhow::{Context, ensure};
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;

use super::caller::Caller;

/// How long after a call its count is surely in the numbers: Prometheus reads
/// the door each 15 seconds, and the keeper takes a value for each minute.
pub const COUNTED_AFTER: i64 = 90;
/// How far the time of the last call may be off, in seconds.
const NEAR: i64 = 120;

/// What the card says of the calls of a day.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Calls {
    answered: u64,
    /// When the last one was, to the minute.
    last: Option<Timestamp>,
    /// Those that the door counts for no model.
    others: u64,
}

/// What the scenario knows of the calls that the model's callers made.
#[derive(Debug, Clone, Copy)]
pub struct Had {
    /// Those that were answered at the model's own address.
    pub answered: u64,
    pub last: Timestamp,
    /// Those that the door refused, at any address and to anyone.
    pub refused: u64,
}

impl Had {
    /// What `named` had at `address`, and what the door refused to all of them.
    pub fn of(named: &Caller<'_>, address: &str, all: &[&Caller<'_>]) -> anyhow::Result<Self> {
        let (answered, last) = named.answered_at(address);
        Ok(Self {
            answered,
            last: last.with_context(|| format!("nobody was answered at {address}"))?,
            refused: all.iter().map(|caller| caller.refused()).sum(),
        })
    }
}

/// What has to be true of the cluster for the card to be.
#[derive(Debug, Clone)]
pub struct Holds {
    pub version: String,
    pub copies: usize,
    pub address: String,
    /// The size of the one volume that is claimed for the model's files.
    pub volume: String,
    /// The GPUs that pods hold, and their kind.
    pub gpus: (u64, String),
    /// Who may call it.
    pub caller: String,
}

/// Checks what `tenir retire` said, and gives back the lines of the card.
pub fn is_true<'a>(said: &'a str, had: &Had, holds: &Holds) -> anyhow::Result<Vec<&'a str>> {
    let labels = [
        "What goes: ",
        "What comes back: ",
        "Who still calls it: ",
        "What they read then: ",
    ];
    let mut lines = Vec::new();
    for label in labels {
        let line = said.lines().find(|line| line.starts_with(label));
        lines.push(line.with_context(|| format!("it does not say \"{label}\": {said}"))?);
    }
    let copies = match holds.copies {
        1 => "1 copy".to_owned(),
        n => format!("{n} copies"),
    };
    let goes = format!(
        "What goes: version {}, which serves on {copies}; its address {}; and the volume of {} with its files.",
        holds.version, holds.address, holds.volume
    );
    ensure!(lines[0] == goes, "\"{}\" is not \"{goes}\"", lines[0]);
    let (count, kind) = &holds.gpus;
    let back = format!("What comes back: {count} × {kind}, ");
    ensure!(
        lines[1].starts_with(&back),
        "\"{}\" does not begin with \"{back}\"",
        lines[1]
    );
    let who = lines[2];
    let calls = calls(who).with_context(|| format!("it counts no calls: \"{who}\""))?;
    ensure!(
        calls.answered == had.answered,
        "{} calls were answered at the model's address, and it says \"{who}\"",
        had.answered
    );
    let late = calls
        .last
        .map(|last| last.as_second() - had.last.as_second());
    ensure!(
        late.is_some_and(|late| late.abs() <= NEAR),
        "the last call was answered at {}, and it says \"{who}\"",
        had.last
    );
    ensure!(
        calls.others >= had.refused,
        "the door refused {} calls, and it says \"{who}\"",
        had.refused
    );
    ensure!(
        who.ends_with(&format!(" These may call it: {}.", holds.caller)),
        "{} may call it, and it says \"{who}\"",
        holds.caller
    );
    Ok(lines)
}

fn calls(line: &str) -> Option<Calls> {
    let number = |text: &str| -> Option<u64> {
        let text = text.strip_prefix("at least ").unwrap_or(text);
        text.split_once(' ')?.0.replace(',', "").parse().ok()
    };
    let said = line.strip_prefix("Who still calls it: ")?;
    // One that failed is no answer that the caller had.
    if !said.contains(" answered ") || said.contains(" with a server error") {
        return None;
    }
    let minute = "14:05 UTC on 2026-12-25";
    let last = said.split_once("the last one at ").and_then(|(_, at)| {
        let at = at.get(..minute.len())?;
        let at = DateTime::strptime("%H:%M UTC on %Y-%m-%d", at).ok()?;
        TimeZone::UTC.to_timestamp(at).ok()
    });
    let others = said.split_once("The door answered or refused ");
    Some(Calls {
        answered: number(said)?,
        last,
        others: others.map_or(Some(0), |(_, others)| number(others))?,
    })
}

#[cfg(test)]
mod tests {
    use tenir_api::leaving;
    use tenir_record::Snapshot;
    use tenir_record::values::{Quantity, Timestamp as Time, WorkloadRef};

    use super::*;

    /// The product's own card, of a record that has a model that serves.
    fn card(answered: u64, others: u64, more: bool) -> String {
        let tree = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../fixtures/records/trees/models-serving");
        let mut record = Snapshot::from_dir(&tree).unwrap().0;
        for platform in record.platforms.values_mut() {
            platform.models[0].volume_size = Some(Quantity::parse("160Gi").unwrap());
        }
        let time = |at: &str| Time::parse(&format!("2026-12-25T{at}Z")).unwrap();
        let calls = leaving::Calls::Seen {
            answered,
            failed: 0,
            last: Some(time("14:05:00")),
            others,
            since: more.then(|| time("07:12:00")),
            to: time("14:20:00"),
            more,
        };
        let workload = WorkloadRef::parse("growth/answers").unwrap();
        leaving::card(&record, &workload, &calls).join("\n")
    }

    fn knows(card: &str) -> (Had, Holds) {
        let between = |before: &str, after: &str| {
            let (_, rest) = card.split_once(before).unwrap();
            rest.split_once(after).unwrap().0.to_owned()
        };
        let had = Had {
            answered: 1_240,
            last: "2026-12-25T14:03:40Z".parse().unwrap(),
            refused: 3,
        };
        let holds = Holds {
            version: between("version ", ","),
            copies: 1,
            address: "https://door.tenir-models.svc/growth/answers/v1".to_owned(),
            volume: between("the volume of ", " "),
            gpus: (1, between("1 × ", ",")),
            caller: between("These may call it: ", ".\n"),
        };
        (had, holds)
    }

    #[test]
    fn the_products_card_is_read() {
        for more in [false, true] {
            let card = card(1_240, 5, more);
            let (had, holds) = knows(&card);
            let lines = is_true(&card, &had, &holds).unwrap();
            assert_eq!(lines.len(), 4);
        }
    }

    #[test]
    fn a_card_that_is_not_true_is_refused() {
        let card = card(1_240, 5, true);
        let (had, holds) = knows(&card);
        let refused = |had: Had, holds: Holds| is_true(&card, &had, &holds).is_err();
        assert!(refused(
            Had {
                answered: 1_239,
                ..had
            },
            holds.clone()
        ));
        let last = "2026-12-25T14:01:00Z".parse().unwrap();
        assert!(refused(Had { last, ..had }, holds.clone()));
        assert!(refused(Had { refused: 6, ..had }, holds.clone()));
        let two = (2, holds.gpus.1.clone());
        assert!(refused(
            had,
            Holds {
                gpus: two,
                ..holds.clone()
            }
        ));
        let volume = "1Gi".to_owned();
        assert!(refused(had, Holds { volume, ..holds }));
        // Nobody asked the keeper, or it could not tell.
        let unseen = "Who still calls it: nobody can tell: the keeper did not answer. These may call it: pod:a/b.";
        assert_eq!(calls(unseen), None);
    }
}
