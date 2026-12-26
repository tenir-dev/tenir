// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One model, in this order: its state and whose turn it is, as `tenir status`
//! says them; the decisions that wait for its owner; what its callers got, as
//! measured; its card, with where and how it is called; the versions that run,
//! with their share of the calls, their copies and GPUs; its proof; and the
//! last changes of it. A model has no runs, no image and no scenarios to wait
//! for, so its page names none.

use std::collections::BTreeMap;

use axum::response::Response;
use serde::Serialize;
use tenir_api::leaving::{copies, gpus, grouped};
use tenir_api::model as words;
use tenir_record::agent::Caller;
use tenir_record::changelog::ChangelogEntry;
use tenir_record::model::{
    FormerCaller, ModelPhase, ModelVersion, PlacedModel, RETIRED_DAYS, classes_of,
};
use tenir_record::values::{Date, WorkloadRef};
use tenir_record::workload::ModelWorkload;

use super::Shell;
use super::changelog::{Line, line};
use super::facts::{Facts, day};
use super::said::{Piece, first_sentence, pieces, sentences};
use super::workload::Waiting;
use crate::keeper::{CardLine, Status, Workload};
use crate::server::Console;

/// How many of its last changes the page lists.
const CHANGES: usize = 5;

/// The status without the address: the page has that by itself, below.
fn without_address(said: &str, model: &PlacedModel) -> String {
    let address = words::address(&model.workload(), &model.callers);
    said.replacen(&format!(", at {address}"), "", 1)
        .replacen(&format!(" at {address}"), "", 1)
}

/// A row of the card, in as many lines as it says things.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    pub label: String,
    pub lines: Vec<String>,
}

fn row(label: &str, lines: Vec<String>) -> Row {
    Row {
        label: label.to_owned(),
        lines,
    }
}

fn read(line: &CardLine) -> Row {
    row(&line.label, vec![line.value.clone()])
}

/// The last day on which the door tells one that left on `date` so.
fn last_day(date: &Date) -> String {
    let day = date.as_str().parse::<jiff::civil::Date>();
    let last = day.and_then(|day| day.checked_add(jiff::Span::new().days(RETIRED_DAYS)));
    last.map_or_else(|_| date.to_string(), |last| last.to_string())
}

/// What `file` may take of the team's share, by the charter.
fn may_use(facts: &Facts<'_>, w: &WorkloadRef, file: &ModelWorkload) -> String {
    let share = facts.charter().and_then(|c| c.team_allocation(&w.team));
    let each = file.gpus.iter().map(|(kind, most)| {
        let of = share.and_then(|share| share.gpus.get(kind)).copied();
        match of {
            Some(share) => format!("up to {most} {kind} of {}'s {share}", w.team),
            None => format!("up to {most} {kind}; the charter gives {} none", w.team),
        }
    });
    each.collect::<Vec<_>>().join("; or ")
}

/// The card of an accepted model, in the labels of the one its team accepted.
/// Once it is placed, it says what is so for its callers now: what its file
/// changes since is in its status.
fn card(
    facts: &Facts<'_>,
    w: &WorkloadRef,
    file: &ModelWorkload,
    placed: Option<&PlacedModel>,
) -> Vec<Row> {
    let answers = placed.and_then(first);
    let source = answers.map_or(&file.source, |version| &version.source);
    let callers: &[Caller] = placed.map_or(&file.callers, |model| &model.callers);
    let served = placed.map_or(file.name.as_ref().unwrap_or(&w.name), |m| &m.served_name);
    let classes = placed.map_or_else(|| classes_of(file), |model| model.classes.clone());
    let names: Vec<&str> = classes.iter().map(|class| class.name.as_str()).collect();
    let mut rows = vec![
        row("Serves", vec![words::source(source)]),
        row("Called by", vec![words::called_by(callers)]),
    ];
    let former: Vec<&FormerCaller> = facts
        .platform()
        .into_iter()
        .flat_map(|platform| &platform.former_callers)
        .filter(|former| former.workload() == *w)
        .collect();
    if !former.is_empty() {
        let gone = former.iter().map(|former| {
            format!(
                "{}, since {}. Until {} it reads there that it may not, and whom to ask",
                words::caller(&former.caller),
                former.dropped,
                last_day(&former.dropped)
            )
        });
        rows.push(row("No longer called by", gone.collect()));
    }
    let mut called_at = words::called_at(w, callers, served, &names);
    called_at.extend(words::known_by(callers));
    rows.push(row("Called at", called_at));
    let promises = classes
        .iter()
        .map(|class| format!("{}: {}", class.name, words::promised(&class.promise)));
    rows.push(row("Keeps true", promises.collect()));
    if let Some(version) = answers {
        rows.push(row(
            "Longest call",
            vec![format!(
                "{} tokens, prompt and answer together; a longer one is refused",
                grouped(version.max_model_len.into())
            )],
        ));
    }
    rows.push(row("May use", vec![may_use(facts, w, file)]));
    rows.push(row("Asks you first", vec![words::ASKS_FIRST.to_owned()]));
    rows
}

/// The version that answers the callers, or the one that is to.
fn first(model: &PlacedModel) -> Option<&ModelVersion> {
    model.answering().or_else(|| model.versions.first())
}

/// A version that is on the platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Version {
    pub said: String,
    /// Where its files come from, when the other one's come from elsewhere.
    pub source: Option<String>,
}

fn version(model: &PlacedModel, version: &ModelVersion) -> Version {
    let of_a_copy = BTreeMap::from([(version.gpu.kind.clone(), version.gpu.count)]);
    let gpu = gpus(&of_a_copy).unwrap_or_default();
    let on = match version.replicas {
        1 => format!("{} on {gpu}", copies(version)),
        _ => format!("{}, each on {gpu}", copies(version)),
    };
    let does = match version.phase {
        ModelPhase::Fetching => "has no server yet, and holds no GPU: its files come first".into(),
        _ if model.stopped => "is stopped, and holds no GPU".to_owned(),
        ModelPhase::Proving => format!("answers nobody before it is proven: {on}"),
        ModelPhase::Serving if version.weight == 100 => format!("answers every call: {on}"),
        ModelPhase::Serving => format!("answers {} of 100 calls: {on}", version.weight),
        ModelPhase::Leaving => format!("answers no new call: {on}"),
    };
    // Its name says enough of one that is alone.
    let who = match model.versions.len() {
        1 => "It".to_owned(),
        _ => format!("Version {}", version.id),
    };
    let differs = model.versions.iter().any(|v| v.source != version.source);
    Version {
        said: format!("{who} {does}"),
        source: differs.then(|| words::source(&version.source)),
    }
}

/// What the last proof of a version came to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Proof {
    pub said: String,
    pub when: String,
    pub href: String,
    /// What was measured, a line for each class.
    pub measured: Vec<String>,
}

/// The last proof of the version that answers the callers, or is to.
fn proof(facts: &Facts<'_>, model: &PlacedModel) -> Option<Proof> {
    let (w, version) = (model.workload(), first(model)?);
    let stem = format!("prove-{}-{}-{}-", model.team, model.name, version.id);
    let is_of_it = |(id, entry): &(&str, &ChangelogEntry)| {
        id.starts_with(&stem) && entry.workloads.contains(&w) && entry.outcome.is_some()
    };
    let (id, entry) = facts.entries().into_iter().find(is_of_it)?;
    let called = format!("{w}@{}", version.id);
    Some(Proof {
        said: entry
            .reason
            .trim()
            .trim_end_matches('.')
            .replace(&called, &w.to_string())
            .replace(&format!(" {w} promises "), " it promises "),
        when: day(entry.opened_at.as_jiff()),
        href: format!("/changelog/{id}"),
        measured: entry
            .steps
            .iter()
            .filter(|step| step.result.is_some())
            .map(|step| step.summary.clone())
            .collect(),
    })
}

/// What stands for the proof where there is none.
fn no_proof(model: Option<&PlacedModel>) -> &'static str {
    match model.and_then(PlacedModel::answering) {
        Some(_) => "The changelog has no proof of the version that serves.",
        None => {
            "Not proven yet. Nobody may call it before it keeps what it promises, which Tenir measures with calls such as its file describes."
        }
    }
}

#[derive(Serialize)]
struct Page {
    title: String,
    shell: Shell,
    workload: String,
    state: String,
    /// The first sentence of its status, and the rest, each by itself.
    because: Vec<Piece>,
    more: Vec<Vec<Piece>>,
    decisions: Vec<Asked>,
    /// What its callers got in the hour until now, and in the hours before.
    got: Vec<Row>,
    before: Vec<Row>,
    card: Vec<Row>,
    versions: Vec<Version>,
    proof: Option<Proof>,
    proof_none: Option<&'static str>,
    changes: Vec<Line>,
    changeable: bool,
    acceptable: bool,
    mine: bool,
}

/// A decision about it that waits: its question by the first sentence, which
/// leads to where it is answered, and the rest of it.
#[derive(Debug, Clone, Serialize)]
struct Asked {
    question: String,
    more: Vec<String>,
    asked: Waiting,
}

impl From<Waiting> for Asked {
    fn from(asked: Waiting) -> Self {
        Self {
            question: first_sentence(&asked.question),
            more: sentences(&asked.question).into_iter().skip(1).collect(),
            asked,
        }
    }
}

/// Whether `sentence` of the status says what one of `decisions` says on the
/// same page: its question, or how it is answered from a command line.
fn is_asked_below(sentence: &str, decisions: &[Waiting]) -> bool {
    let by_command = sentence.starts_with("Or ") && sentence.contains("`tenir decide ");
    let asked = || decisions.iter().flat_map(|d| sentences(&d.question));
    !decisions.is_empty() && (by_command || asked().any(|asked| asked == sentence))
}

/// What its callers got, as the keeper measured it: now, and before. What the
/// proof says is a part of the page by itself.
fn got(card: &[CardLine]) -> (Vec<Row>, Vec<Row>) {
    let rows = card.iter().filter(|line| line.label != "proof").map(read);
    rows.partition(|row| !row.label.ends_with(", before"))
}

/// Since when a model is retired, and what those who could call it read.
fn retired(facts: &Facts<'_>, w: &WorkloadRef) -> Vec<String> {
    let mut notes = facts.platform().into_iter().flat_map(|p| &p.retired_models);
    let Some(note) = notes.rfind(|note| note.workload() == *w) else {
        return Vec::new();
    };
    let callers: Vec<String> = note.callers.iter().map(words::caller).collect();
    vec![
        format!("Tenir took it off the platform on {}.", note.retired),
        format!(
            "Until {} those who could call it read at its address that it is retired, and to ask {} which model takes its place: {}.",
            last_day(&note.retired),
            w.team,
            callers.join(" · ")
        ),
    ]
}

/// What the keeper and the record say of the model `w`.
pub struct Read<'a> {
    pub status: &'a Status,
    pub facts: &'a Facts<'a>,
    pub view: &'a Workload,
    pub w: &'a WorkloadRef,
}

impl Read<'_> {
    /// Its page, with the decisions about it that are open. It is `mine` for a
    /// reader of its team.
    pub fn page(
        &self,
        console: &Console,
        shell: Shell,
        decisions: Vec<Waiting>,
        mine: bool,
    ) -> Response {
        let Self {
            status,
            facts,
            view,
            w,
        } = *self;
        let placed = facts.platform().into_iter().flat_map(|p| &p.models);
        let placed = placed.into_iter().find(|model| model.workload() == *w);
        let because = match placed {
            Some(model) => without_address(&view.because, model),
            None => view.because.clone(),
        };
        let mut said = sentences(&because);
        let mut first = true;
        said.retain(|s| std::mem::take(&mut first) || !is_asked_below(s, &decisions));
        let gone = view.state == "retired";
        if gone && placed.is_none() {
            said.extend(retired(facts, w));
        }
        // One that is not accepted has it in its first words.
        if let Some(change) = view.change.filter(|_| view.state != "proposed") {
            let title = status.changes.iter().find(|c| c.number == change);
            let title = title.map_or_else(String::new, |c| format!(", {}", c.title));
            said.push(format!(
                "A pull request about it is open: #{change}{title}."
            ));
        }
        let ids: Vec<&str> = view.decisions.iter().map(|d| d.id.as_str()).collect();
        // The first one follows on the state, as in the line of `tenir status`.
        if let Some(first) = said.first_mut().filter(|first| first.ends_with('.')) {
            first.pop();
        }
        let mut said = said.iter().map(|sentence| pieces(sentence, &ids));
        let because = said.next().unwrap_or_default();
        let more = said.collect();
        let proposed = view.state == "proposed";
        let file = facts.file(&view.workload);
        let file = file.and_then(|dir| dir.workload.model.as_ref());
        let card = match file {
            _ if gone => Vec::new(),
            Some(file) if !proposed => card(facts, w, file, placed),
            _ => view.card.iter().map(read).collect(),
        };
        let (got, before) = if proposed {
            (Vec::new(), Vec::new())
        } else {
            got(&view.card)
        };
        let proof = placed.and_then(|model| proof(facts, model));
        let changes = facts.entries().into_iter();
        let changes = changes.filter(|(_, entry)| entry.workloads.contains(w));
        let versions =
            placed.map(|model| model.versions.iter().map(|v| version(model, v)).collect());
        console.views.ok(
            "model.html",
            &Page {
                title: view.workload.clone(),
                shell,
                workload: view.workload.clone(),
                state: view.state.clone(),
                because,
                more,
                decisions: decisions.into_iter().map(Asked::from).collect(),
                got,
                before,
                // Without a card there is nothing to accept yet: its status says
                // what it waits for.
                acceptable: proposed && !card.is_empty(),
                card,
                versions: versions.unwrap_or_default(),
                proof_none: (proof.is_none() && !proposed && !gone).then(|| no_proof(placed)),
                proof,
                changes: changes.take(CHANGES).map(|(id, e)| line(id, e)).collect(),
                changeable: !proposed && !gone && file.is_some(),
                mine,
            },
        )
    }
}
