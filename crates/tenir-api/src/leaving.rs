// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a person reads before a model is retired: what goes, what comes back,
//! and who still calls it. The command, the console, Slack and the pull
//! request say it in the same lines.
//!
//! All but the calls is in the record. Those are in Prometheus, which only the
//! keeper reads, so it makes the card ([`card`]) for whoever asks it. A surface
//! that the keeper does not answer makes the card itself ([`told`]), and it
//! says that nobody can tell who calls.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tenir_githost::NewChange;
use tenir_packs::render::model_door;
use tenir_record::model::{ModelPhase, PlacedModel, RETIRED_DAYS};
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::workload::Completeness;
use tenir_record::{Name, Snapshot};

use crate::actions::charter;

/// The calls of a model in a day, all its callers together: the numbers of the
/// door do not know one caller from another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Calls {
    Seen {
        /// Those that a server of the model answered.
        answered: u64,
        /// Those of them that failed.
        failed: u64,
        /// When the last one of them was.
        last: Option<Timestamp>,
        /// The calls of all models that the door counts for none: what the door
        /// itself or a model's router refused, and those for the list at
        /// `/v1/models`.
        others: u64,
        /// From when on they are known, when that is less than the day.
        since: Option<Timestamp>,
        /// The end of the day.
        to: Timestamp,
        /// Whether there can be more, which nobody counted.
        more: bool,
    },
    /// Nobody can tell, with why.
    Unseen(String),
}

/// The keeper's answer at `/workloads/<team>/<name>/leaving`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Leaving {
    pub card: Vec<String>,
}

/// The entry of the model, where the platform has one.
pub fn placed<'a>(record: &'a Snapshot, workload: &WorkloadRef) -> Option<&'a PlacedModel> {
    let mut models = record.platforms.values().flat_map(|p| &p.models);
    models.find(|m| m.workload() == *workload)
}

/// Whether the workload is a model, as its file says.
pub fn is_model(record: &Snapshot, workload: &WorkloadRef) -> bool {
    let dir = record.workloads.get(workload);
    dir.is_some_and(|dir| dir.workload.model.is_some())
}

/// Whether a version of the model answers its callers, so that somebody may
/// still call it.
pub fn answers(record: &Snapshot, workload: &WorkloadRef) -> bool {
    placed(record, workload).is_some_and(serves)
}

fn serves(model: &PlacedModel) -> bool {
    model.versions.iter().any(|v| v.weight > 0)
}

/// The card of the retirement of a model, a line for each thing. None for a
/// task or an agent. `calls` are asked for only where the model
/// [`answers`].
pub fn card(record: &Snapshot, workload: &WorkloadRef, calls: &Calls) -> Vec<String> {
    let Some(dir) = record.workloads.get(workload) else {
        return Vec::new();
    };
    let Some(file) = &dir.workload.model else {
        return Vec::new();
    };
    let team = &workload.team;
    let cluster = charter(record).map_or("the cluster", |c| c.cluster.as_str());
    let entry = placed(record, workload);
    let accepted = dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared;
    let goes = match entry {
        Some(entry) => goes(entry),
        None if accepted => format!(
            "its file alone. It is accepted, and nothing of it is on {cluster} yet: no server, no address and no files"
        ),
        None => format!(
            "its file alone, a draft that was never accepted. Nothing of it was ever on {cluster}"
        ),
    };
    // What the file may take counts against the team's share from the day it
    // is accepted, whatever the model holds.
    let may_take = accepted.then(|| gpus(&file.gpus)).flatten();
    let comes_back = comes_back(entry, may_take, team);
    let callers = entry.map_or(&file.callers, |entry| &entry.callers);
    let named: Vec<String> = callers.iter().map(ToString::to_string).collect();
    let named = named.join(", ");
    let served = entry.is_some_and(serves);
    let calls = if served {
        still_calls(calls, &named)
    } else {
        "nobody. It answers no caller yet".to_owned()
    };
    let mut lines = vec![format!("What goes: {goes}.")];
    // Nothing was at the address of a model that is not on the cluster.
    let theirs = entry.and_then(|e| model_door::workloads_address(&e.callers, workload));
    if let Some(theirs) = theirs {
        lines.push(format!(
            "What goes for a task or an agent that names it under reach.models: the address by which they call it, {theirs}."
        ));
    }
    lines.extend([
        format!("What comes back: {comes_back}."),
        format!("Who still calls it: {calls}."),
    ]);
    if served {
        lines.push(format!(
            "What they read then: for {RETIRED_DAYS} days, that it was retired, and to ask {team} which model takes its place."
        ));
    }
    lines
}

/// The card, by the keeper's answer, or without one by the record alone.
pub fn told(record: &Snapshot, workload: &WorkloadRef, keeper: Option<Vec<String>>) -> Vec<String> {
    let silent = || Calls::Unseen("Tenir's keeper, which reads the numbers, did not answer".into());
    keeper.unwrap_or_else(|| card(record, workload, &silent()))
}

/// The pull request with the card in its text, for whoever merges it.
#[must_use]
pub fn on(mut change: NewChange, card: &[String]) -> NewChange {
    if !card.is_empty() {
        change.body = format!("{}\n\n- {}", change.body, card.join("\n- "));
    }
    change
}

fn goes(model: &PlacedModel) -> String {
    let versions: Vec<String> = model
        .versions
        .iter()
        .map(|v| {
            let copies = match (v.replicas, model.scales(v)) {
                (most, Some(scaling)) => {
                    format!("{} to {most} copies, as its callers need", scaling.least)
                }
                (1, None) => "1 copy".to_owned(),
                (n, None) => format!("{n} copies"),
            };
            let does = match v.phase {
                ModelPhase::Fetching => "whose files are still being fetched".to_owned(),
                _ if model.stopped => "whose server is stopped".to_owned(),
                ModelPhase::Proving => format!("which is still being proven on {copies}"),
                ModelPhase::Serving => format!("which serves on {copies}"),
                ModelPhase::Leaving => format!("which another version replaces, on {copies}"),
            };
            format!("version {}, {does}", v.id)
        })
        .collect();
    let address = model_door::address(&model.workload());
    let address = if serves(model) {
        format!("its address {address}")
    } else {
        format!("its address {address}, which answers nobody yet")
    };
    let own: Vec<&str> = model
        .versions
        .iter()
        .filter_map(|v| v.source.claim())
        .collect();
    let files = match (&model.volume_size, own.first()) {
        (Some(size), _) => format!("and the volume of {size} with its files"),
        // Tenir made no volume, and takes none that is the team's.
        (None, Some(claim)) => {
            return format!(
                "{}; and {address}. Its files stay in the volume {claim}, which is not Tenir's",
                versions.join("; ")
            );
        }
        (None, None) => "and the files that each copy downloaded".to_owned(),
    };
    format!("{}; {address}; {files}", versions.join("; "))
}

/// `2 × nvidia-h100-80gb and 1 × nvidia-l4`, or nothing for none.
fn gpus(of: &BTreeMap<Name, u32>) -> Option<String> {
    let each = of.iter().filter(|(_, count)| **count > 0);
    let each: Vec<String> = each
        .map(|(gpu, count)| format!("{count} × {gpu}"))
        .collect();
    (!each.is_empty()).then(|| each.join(" and "))
}

fn comes_back(entry: Option<&PlacedModel>, may_take: Option<String>, team: &Name) -> String {
    let mut holds = BTreeMap::new();
    for (model, version) in entry
        .iter()
        .flat_map(|m| m.versions.iter().map(|v| (*m, v)))
    {
        if model.runs(version) {
            *holds.entry(version.gpu.kind.clone()).or_insert(0) +=
                version.gpu.count * version.replicas;
        }
    }
    // Between two numbers of copies, the most may be what comes back.
    let up_to = match entry {
        Some(model) if model.scaling.is_some() => "up to ",
        _ => "",
    };
    match (gpus(&holds), may_take) {
        (Some(holds), Some(all)) if holds == all => format!("{up_to}{holds}, to {team}'s share"),
        (Some(holds), Some(all)) => {
            format!(
                "{up_to}{holds}, which it holds. With it, the {all} that its file may take of {team}'s share are free"
            )
        }
        (Some(holds), None) => format!("{up_to}{holds}, to {team}'s share"),
        (None, Some(all)) => {
            format!("{all}, which its file may take of {team}'s share. It holds no GPU")
        }
        (None, None) => "nothing. It has no GPU".to_owned(),
    }
}

fn still_calls(calls: &Calls, callers: &str) -> String {
    let at = |time: &Timestamp| time.as_jiff().strftime("%H:%M UTC on %Y-%m-%d").to_string();
    match calls {
        Calls::Unseen(why) => {
            format!("nobody can tell: {why}. These may call it: {callers}")
        }
        Calls::Seen {
            answered,
            failed,
            last,
            others,
            since,
            to,
            more,
        } => {
            let to = at(to);
            let within = since.as_ref().map_or_else(
                || format!("in the 24 hours up to {to}"),
                |since| format!("from {}, when the numbers begin, to {to}", at(since)),
            );
            let calls = |n: u64, more: &str| match n {
                1 => format!("1 {more}call"),
                n => format!("{} {more}calls", grouped(n)),
            };
            let least = if *more { "at least " } else { "" };
            let mut said = if *answered > 0 {
                let were = if *answered == 1 { "was" } else { "were" };
                let failed = match failed {
                    0 => String::new(),
                    n => format!(", {} with a server error,", grouped(*n)),
                };
                let last = last.as_ref();
                let last = last.map(|last| format!(", the last one at {}", at(last)));
                format!(
                    "{least}{} {were} answered{failed} {within}{}. The numbers do not say whose they were",
                    calls(*answered, ""),
                    last.unwrap_or_default()
                )
            } else {
                let what = match (others, more) {
                    (0, false) => "answered or refused",
                    _ => "counted for it",
                };
                let missing = if *more {
                    ", and some may be missing"
                } else {
                    ""
                };
                format!("no call was {what} {within}{missing}")
            };
            if *others > 0 {
                let more = if *answered > 0 { "more " } else { "" };
                said += &format!(
                    ". The door answered or refused {least}{}, and no number says for which model",
                    calls(*others, more)
                );
            }
            if *answered == 0 {
                said += ". A call whose caller left before an answer is not counted";
            }
            format!("{said}. These may call it: {callers}")
        }
    }
}

/// `12,480`.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(name: &str) -> Snapshot {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees")
            .join(name);
        Snapshot::from_dir(&root).unwrap().0
    }

    fn at(text: &str) -> Timestamp {
        Timestamp::parse(text).unwrap()
    }

    /// The card in every state that a model can be retired in, as people read
    /// it.
    #[test]
    fn the_card_of_a_model_that_is_retired() {
        let answers = WorkloadRef::parse("growth/answers").unwrap();
        let day = |answered, others, more| Calls::Seen {
            answered,
            failed: 0,
            last: (answered > 0).then(|| at("2026-12-25T14:05:12Z")),
            others,
            since: None,
            to: at("2026-12-25T14:20:00Z"),
            more,
        };
        let seen = day(12_480, 0, false);
        let placed = |change: &dyn Fn(&mut PlacedModel)| {
            let mut record = tree("models-serving");
            for platform in record.platforms.values_mut() {
                platform.models.iter_mut().for_each(change);
            }
            record
        };
        let serving = placed(&|_| {});
        let stopped = {
            let mut record = tree("models-proving");
            for platform in record.platforms.values_mut() {
                platform.models[0].stopped = true;
            }
            record
        };
        let declared = {
            let mut record = tree("models-accepted");
            let dir = record.workloads.get_mut(&answers).unwrap();
            dir.scenarios.clear();
            dir.workload.model.as_mut().unwrap().gpus.clear();
            record
        };
        let few = Calls::Seen {
            answered: 1,
            failed: 1,
            last: Some(at("2026-12-25T09:00:00Z")),
            others: 1,
            since: Some(at("2026-12-25T08:10:00Z")),
            to: at("2026-12-25T14:20:00Z"),
            more: true,
        };
        let failing = Calls::Seen {
            answered: 12_480,
            failed: 240,
            last: Some(at("2026-12-25T14:05:12Z")),
            others: 2_310,
            since: None,
            to: at("2026-12-25T14:20:00Z"),
            more: false,
        };
        let unseen = Calls::Unseen("the cluster has no Prometheus that Tenir reads".into());
        let cases = [
            ("serves", &serving, &seen),
            ("serves, numbers of a part of the day", &serving, &few),
            ("serves, and some calls fail", &serving, &failing),
            // Nobody called, or its server hangs: no number tells which.
            (
                "serves, and no call is counted",
                &serving,
                &day(0, 0, false),
            ),
            (
                "serves, and calls may be missing",
                &serving,
                &day(0, 0, true),
            ),
            (
                "serves, and the door counts calls of no model",
                &serving,
                &day(0, 2_310, false),
            ),
            ("serves, no Prometheus", &serving, &unseen),
            ("two versions", &tree("models-leaving"), &seen),
            (
                "files in a volume of the team's",
                &tree("models-serving-from-volumes"),
                &seen,
            ),
            ("fetching", &tree("models-fetching"), &seen),
            ("proving", &tree("models-proving"), &seen),
            ("stopped", &stopped, &seen),
            ("accepted", &tree("models-accepted"), &seen),
            ("declared", &declared, &seen),
        ];
        let mut all = String::new();
        for (state, record, calls) in cases {
            let models = record.workloads.iter();
            let of = models
                .filter(|(_, dir)| dir.workload.model.is_some())
                .map(|(w, _)| w)
                .find(|w| *w == &answers)
                .expect(state);
            all += &format!("== {state}\n{}\n\n", card(record, of, calls).join("\n"));
        }
        assert!(!all.contains("nobody did"), "{all}");
        insta::assert_snapshot!(all);
    }

    /// A task has no such card, and its pull request no more words.
    #[test]
    fn only_a_model_has_the_card() {
        let record = tree("lab");
        for w in record.workloads.keys() {
            assert!(told(&record, w, None).is_empty(), "{w}");
        }
        let change = NewChange {
            branch: "b".into(),
            title: "t".into(),
            body: "as it was".into(),
            files: Default::default(),
        };
        assert_eq!(on(change, &[]).body, "as it was");
    }
}
