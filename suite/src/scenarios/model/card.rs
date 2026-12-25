// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The card that `tenir status` shows of a model that serves: what the calls of
//! each class got in the hour until Tenir looked last. It is held against what
//! the caller itself had, never against a sentence.
//!
//! The forms of its rows are the product's, as its own test keeps them
//! (`crates/tenir-keeper/tests/snapshots/prove_model__a_model_is_kept_by_what_its_callers_get.snap`).

use anyhow::{Context, ensure};
use serde_json::Value;
use tenir_keeper::state::{CardLine, WorkloadView};

use super::caller::Times;

/// How many calls of a class the card may count beyond the caller's. The last
/// ones of the proof, one every two seconds, can end after Prometheus read the
/// router last before the callers were let in, and count as theirs then. It
/// reads each 15 seconds, and this is what comes in twice that.
const OF_THE_PROOF: u64 = 16;

/// How exactly the card gives a share, in percent.
const EXACT: f64 = 0.01;

/// What `tenir status` says of a model.
#[derive(Debug, Clone)]
pub struct Card {
    /// `kept`, `unmet` or another.
    pub state: String,
    pub because: String,
    rows: Vec<CardLine>,
}

/// What the card says that the calls of a class got.
#[derive(Debug, Clone, PartialEq)]
pub struct Got {
    /// How many there were: at least, and at most.
    pub calls: (u64, u64),
    /// The most of them, in percent, whose first token came in the time that is
    /// promised, and whose next ones did. Nothing for a class without a promise.
    pub shares: Option<(f64, f64)>,
    /// `08:11 UTC`, the end of the hour.
    pub until: String,
}

impl Card {
    /// From what `tenir status <model> --json` prints.
    pub fn of(said: &str) -> anyhow::Result<Self> {
        let body: Value = serde_json::from_str(said).context("the status as JSON")?;
        let view: WorkloadView =
            serde_json::from_value(body["workload"].clone()).context("the model in the status")?;
        let state = serde_json::to_value(view.state)?;
        Ok(Self {
            state: state.as_str().unwrap_or_default().to_owned(),
            because: view.because,
            rows: view.card,
        })
    }

    pub fn is_kept(&self) -> bool {
        self.state == "kept"
    }

    pub fn row(&self, label: &str) -> Option<&str> {
        let row = self.rows.iter().find(|row| row.label == label)?;
        Some(&row.value)
    }

    /// What the calls of `class` got in the hour until Tenir looked. Nothing
    /// when the card does not have it, as while Tenir cannot see.
    pub fn got(&self, class: &str) -> anyhow::Result<Option<Got>> {
        let Some(row) = self.row(class) else {
            return Ok(None);
        };
        let got = got(row).with_context(|| format!("the card says of {class}: \"{row}\""))?;
        Ok(Some(got))
    }

    /// All of it, for an error.
    pub fn told(&self) -> String {
        let rows = self.rows.iter();
        let rows = rows.map(|row| format!("; {}: {}", row.label, row.value));
        format!(
            "{}: {}{}",
            self.state,
            self.because,
            rows.collect::<String>()
        )
    }
}

fn got(row: &str) -> Option<Got> {
    let (said, hour) = row.strip_suffix(')')?.rsplit_once(" (")?;
    // `07:11 to 08:11 UTC`, and the day when it is not today's.
    let (_, until) = hour.split_once(" to ")?;
    let until = until.get(.."08:11 UTC".len())?.to_owned();
    let calls = if said.starts_with("no calls") {
        (0, 0)
    } else if let Some((_, after)) = said.split_once(" of its ") {
        let numbers = after.split_once(" calls ")?.0;
        match numbers.strip_prefix("between ") {
            Some(both) => {
                let (least, most) = both.split_once(" and ")?;
                (least.parse().ok()?, most.parse().ok()?)
            }
            None => (numbers.parse().ok()?, numbers.parse().ok()?),
        }
    } else {
        // It says no number where no answer says how long one takes.
        (0, 0)
    };
    let shares = if !said.contains("nothing is promised") && calls.1 > 0 {
        let first = most(said.split_once(" of its ")?.0)?;
        let each = said.split_once(" got the next ones ")?.0;
        Some((first, most(each)?))
    } else {
        None
    };
    Some(Got {
        calls,
        shares,
        until,
    })
}

/// The last share of `text`, which is the most of `between 97% and 98.5%`.
fn most(text: &str) -> Option<f64> {
    let last = text.split_whitespace().rfind(|word| word.ends_with('%'))?;
    last.trim_end_matches('%').parse().ok()
}

impl Got {
    /// Whether every call that the caller had is counted by now.
    pub fn counts(&self, had: usize) -> bool {
        self.calls.1 >= had as u64
    }

    /// Holds what the card says against the caller's own answers: as many, but
    /// for the last of the proof, and no smaller share in time. A token reaches
    /// the caller after the router has seen it, so what was in time for the
    /// caller was in time for the router. `first` and `each` are the times that
    /// are promised, in seconds.
    pub fn is_what(&self, had: &[Times], first: f64, each: f64) -> anyhow::Result<()> {
        let (least, most) = self.calls;
        let mine = had.len() as u64;
        ensure!(
            most >= mine && least <= mine + OF_THE_PROOF,
            "the caller had {mine} answers, and the status counts {least} to {most}"
        );
        let Some(shares) = self.shares else {
            return Ok(());
        };
        let in_time = |is: &dyn Fn(&Times) -> bool| {
            let count = had.iter().filter(|times| is(times)).count();
            // The proof's last calls count for nothing here.
            100.0 * count as f64 / (mine + OF_THE_PROOF).min(most) as f64
        };
        for (what, says, was) in [
            (
                "first tokens",
                shares.0,
                in_time(&|t: &Times| t.first <= first),
            ),
            ("next ones", shares.1, in_time(&|t: &Times| t.each <= each)),
        ] {
            ensure!(
                says + EXACT >= was,
                "the status says that {says}% of the {what} came in time, and the caller had {was:.2}% of them in time"
            );
        }
        Ok(())
    }
}

/// How many percent of `had` were in time, by the caller's own clock.
pub fn in_time(had: &[Times], first: f64, each: f64) -> f64 {
    let count = had
        .iter()
        .filter(|times| times.first <= first && times.each <= each)
        .count();
    100.0 * count as f64 / had.len().max(1) as f64
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn card(state: &str, rows: &[(&str, &str)]) -> Card {
        let rows = rows.iter();
        let rows: Vec<Value> = rows
            .map(|(label, value)| json!({ "label": label, "value": value }))
            .collect();
        let body = json!({ "workload": {
            "workload": "support/qwen3", "state": state, "because": "it serves", "card": rows,
        } });
        Card::of(&body.to_string()).expect("a status")
    }

    #[test]
    fn a_row_of_the_card_is_read() {
        let kept = card(
            "kept",
            &[
                (
                    "chat",
                    "between 97% and 98.5% of its between 120 and 124 calls got the first token within 1s, and 100% got the next ones within 50ms each; 95% is promised (07:11 to 08:11 UTC)",
                ),
                (
                    "batch",
                    "95% of its 1 calls got the first token within 300ms, and the next ones within 40ms each; nothing is promised (23:30 to 00:30 UTC on 2026-12-25)",
                ),
                ("quiet", "no calls; 95% is promised (07:11 to 08:11 UTC)"),
                ("proof", "it keeps what it promises"),
            ],
        );
        assert!(kept.is_kept() && !card("unmet", &[]).is_kept());
        let chat = kept.got("chat").expect("a row").expect("chat");
        assert_eq!(chat.calls, (120, 124));
        assert_eq!(chat.shares, Some((98.5, 100.0)));
        assert_eq!(chat.until, "08:11 UTC");
        let batch = kept.got("batch").expect("a row").expect("batch");
        assert_eq!((batch.calls, batch.shares), ((1, 1), None));
        assert_eq!(batch.until, "00:30 UTC");
        let quiet = kept.got("quiet").expect("a row").expect("quiet");
        assert_eq!((quiet.calls, quiet.shares), ((0, 0), None));
        assert_eq!(kept.got("another").expect("no row"), None);
        assert!(kept.got("proof").is_err(), "a row that says no hour");
    }

    /// Every row that the keeper's own test keeps can be read, with its number
    /// of calls.
    #[test]
    fn the_rows_that_the_keeper_writes_are_read() {
        let file = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../crates/tenir-keeper/tests/snapshots/prove_model__a_model_is_kept_by_what_its_callers_get.snap"
        ))
        .expect("the snapshot");
        let file = file.replace("<time>", "13:05");
        let read = |label: &str| -> Vec<Got> {
            let rows = file.lines().filter_map(|line| line.strip_prefix(label));
            rows.map(|row| got(row).unwrap_or_else(|| panic!("{row}")))
                .collect()
        };
        let chat = read("  chat: ");
        assert!(chat.iter().any(|got| got.calls == (57_600, 57_600)));
        assert!(chat.iter().any(|got| got.calls == (28, 28)));
        assert!(chat.iter().all(|got| got.shares == Some((100.0, 100.0))));
        let batch = read("  batch: ");
        assert!(batch.iter().any(|got| got.calls == (6, 6)));
    }

    #[test]
    fn the_card_is_held_against_what_the_caller_had() {
        let fast = Times {
            first: 0.3,
            each: 0.02,
        };
        let slow = Times { first: 1.2, ..fast };
        let mut had = vec![fast; 119];
        had.push(slow);
        let says = |calls: (u64, u64), first: f64| Got {
            calls,
            shares: Some((first, 100.0)),
            until: String::new(),
        };
        let is_what = |got: &Got| got.is_what(&had, 1.0, 0.05);
        // The router had the slow one in time, or it had not.
        is_what(&says((120, 120), 100.0)).expect("the same");
        is_what(&says((128, 128), 99.2)).expect("with some of the proof's");
        assert!(is_what(&says((119, 119), 100.0)).is_err(), "one is missing");
        assert!(is_what(&says((150, 150), 100.0)).is_err(), "far too many");
        assert!(is_what(&says((120, 120), 90.0)).is_err(), "far worse");
        assert!(says((119, 120), 100.0).counts(had.len()));
        assert!(!says((119, 119), 100.0).counts(had.len()));
        assert!((in_time(&had, 1.0, 0.05) - 99.17).abs() < 0.01);
    }
}
