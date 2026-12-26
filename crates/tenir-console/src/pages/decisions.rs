// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Decisions, in one list for both of their forms: a change that waits for
//! someone's approval, and a choice between options. Open first, the
//! reader's first among them; then answered, then withdrawn, newest first.
//! One decision is a page of its own.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use serde::Serialize;
use tenir_chat::words;
use tenir_record::Snapshot;
use tenir_record::decision::{Crew, Decision};

use super::facts::{day, is_model};
use super::said::{first_sentence, sentences};
use super::workload::Choice;
use super::{Crews, Looked, Shell};
use crate::keeper::{DecisionItem, Status};
use crate::server::{Console, no_session};

/// A decision in the list.
#[derive(Debug, Clone, Serialize)]
pub struct Line {
    pub href: String,
    pub question: String,
    /// For whom, and when.
    pub about: String,
    /// What applies meanwhile, or who answered what, or why it was
    /// withdrawn.
    pub then: String,
    pub mine: bool,
}

fn owner_words(owner: &Crew) -> String {
    match owner {
        Crew::Ops => "For ops".to_owned(),
        Crew::Team(team) => format!("For team {team}"),
    }
}

fn owner_name(owner: &Crew) -> String {
    match owner {
        Crew::Ops => "ops".to_owned(),
        Crew::Team(team) => team.to_string(),
    }
}

fn chosen(decision: &Decision, option: &str) -> String {
    decision
        .options
        .iter()
        .find(|o| o.id.as_str() == option)
        .map_or_else(|| option.to_owned(), |o| o.summary.clone())
}

/// Whether a decision is about a model. Its question has all that its owner
/// needs, over several sentences, so a list has the first alone.
fn of_a_model(record: &Snapshot, decision: &Decision) -> bool {
    let about = decision.about.as_ref();
    about.is_some_and(|w| is_model(record, w))
}

/// `text` of a decision, as a list has room for it.
fn listed(record: &Snapshot, decision: &Decision, text: &str) -> String {
    if of_a_model(record, decision) {
        first_sentence(text)
    } else {
        text.to_owned()
    }
}

/// Whose approval a change waits for, as the gate says it without the
/// charter's keys.
fn whose(waits_for: &str) -> String {
    let whose = words::whose(waits_for);
    if whose.is_empty() {
        "approval".to_owned()
    } else {
        whose
    }
}

/// A change that waits, in the list: whose approval it waits for, and its
/// kind in words. "A change that waits for approval from ops (avery): a
/// new team".
fn change_about(waits_for: &str, kind: &str) -> String {
    let whose = whose(waits_for);
    if kind.is_empty() {
        format!("A change that waits for {whose}")
    } else {
        format!("A change that waits for {whose}: {kind}")
    }
}

/// A change that waits, on its own page: its kind in words, then whose
/// approval it waits for. "A new team. It waits for approval from ops
/// (avery)."
fn change_said(waits_for: &str, kind: &str) -> String {
    let waits = format!("It waits for {}.", whose(waits_for));
    let mut first = kind.chars();
    match first.next() {
        Some(letter) => format!("{}{}. {waits}", letter.to_uppercase(), first.as_str()),
        None => waits,
    }
}

/// The cluster's decisions, by id.
fn ours<'a>(record: &'a Snapshot, cluster: &str) -> Vec<(String, &'a Decision)> {
    record
        .decisions
        .iter()
        .filter(|(_, d)| d.cluster.as_str() == cluster)
        .map(|(id, d)| (id.to_string(), d))
        .collect()
}

#[derive(Serialize)]
struct List {
    title: &'static str,
    shell: Shell,
    read: bool,
    open: Vec<Line>,
    answered: Vec<Line>,
    withdrawn: Vec<Line>,
    none_open: bool,
    none_ever: bool,
}

/// The open decisions: the choices, and the changes that wait for an
/// approval.
fn open_lines(status: &Status, record: &Snapshot, cluster: &str, crews: &Crews) -> Vec<Line> {
    let mut lines: Vec<(String, Line)> = Vec::new();
    for (id, d) in ours(record, cluster)
        .into_iter()
        .filter(|(_, d)| d.is_open())
    {
        lines.push((
            d.opened_at.to_string(),
            Line {
                href: format!("/decisions/{id}"),
                question: listed(record, d, &d.question),
                about: format!(
                    "{} · opened {}{}",
                    owner_words(&d.owner),
                    day(d.opened_at.as_jiff()),
                    d.about
                        .as_ref()
                        .map_or(String::new(), |w| format!(" · about {w}"))
                ),
                then: format!("Until it is answered: {}", listed(record, d, &d.fallback)),
                mine: crews.is_in(&owner_name(&d.owner)),
            },
        ));
    }
    for item in &status.decisions {
        if let DecisionItem::Change {
            change,
            title,
            waits_for,
            kind,
        } = item
        {
            let said = waits_for.to_ascii_lowercase();
            let mine = said.contains(&crews.login.to_ascii_lowercase())
                || (crews.ops && said.contains("from ops"))
                || crews
                    .teams
                    .iter()
                    .any(|t| said.contains(&format!("from {t}")));
            lines.push((
                String::new(),
                Line {
                    href: format!("/decisions/{change}"),
                    question: format!("#{change} {title}"),
                    about: change_about(waits_for, kind),
                    then: if waits_for == words::THE_VERDICT {
                        "Whether it needs an approval, and whose, the gate says."
                    } else {
                        "Until it is approved, Tenir changes nothing it holds."
                    }
                    .to_owned(),
                    mine,
                },
            ));
        }
    }
    // The reader's first, then the oldest first.
    lines.sort_by(|a, b| b.1.mine.cmp(&a.1.mine).then(a.0.cmp(&b.0)));
    lines.into_iter().map(|(_, l)| l).collect()
}

/// `GET /decisions`.
pub async fn list(
    State(console): State<Arc<Console>>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let Some(reader) = console.reader(&headers) else {
        return no_session(&console, &method, &headers, &uri);
    };
    let looked = Looked::read(&console).await;
    let shell = Shell::new(&console, &reader, "decisions", &looked);
    let (Ok(status), Ok(record)) = (&looked.status, &looked.record) else {
        return console.views.ok(
            "decisions.html",
            &List {
                title: "Decisions",
                shell,
                read: false,
                open: Vec::new(),
                answered: Vec::new(),
                withdrawn: Vec::new(),
                none_open: false,
                none_ever: false,
            },
        );
    };
    let cluster = console.config.cluster.as_str();
    let crews = Crews::of(Some(record), reader.login());
    let open = open_lines(status, record, cluster, &crews);
    let mut answered: Vec<(String, Line)> = ours(record, cluster)
        .into_iter()
        .filter_map(|(id, d)| {
            let answer = d.answer.as_ref()?;
            Some((
                answer.at.to_string(),
                Line {
                    href: format!("/decisions/{id}"),
                    question: listed(record, d, &d.question),
                    about: format!(
                        "{} · answered {}",
                        owner_words(&d.owner),
                        day(answer.at.as_jiff())
                    ),
                    then: format!(
                        "{} answered: {}",
                        answer.by,
                        chosen(d, answer.option.as_str())
                    ),
                    mine: false,
                },
            ))
        })
        .collect();
    answered.sort_by(|a, b| b.0.cmp(&a.0));
    let mut withdrawn: Vec<(String, Line)> = ours(record, cluster)
        .into_iter()
        .filter_map(|(id, d)| {
            let gone = d.withdrawn.as_ref()?;
            Some((
                gone.at.to_string(),
                Line {
                    href: format!("/decisions/{id}"),
                    question: listed(record, d, &d.question),
                    about: format!(
                        "{} · withdrawn {}",
                        owner_words(&d.owner),
                        day(gone.at.as_jiff())
                    ),
                    then: format!("Tenir withdrew it: {}", listed(record, d, &gone.why)),
                    mine: false,
                },
            ))
        })
        .collect();
    withdrawn.sort_by(|a, b| b.0.cmp(&a.0));
    let none_ever = open.is_empty() && answered.is_empty() && withdrawn.is_empty();
    console.views.ok(
        "decisions.html",
        &List {
            title: "Decisions",
            shell,
            read: true,
            none_open: open.is_empty() && !none_ever,
            none_ever,
            open,
            answered: answered.into_iter().map(|(_, l)| l).collect(),
            withdrawn: withdrawn.into_iter().map(|(_, l)| l).collect(),
        },
    )
}

#[derive(Serialize)]
struct One {
    title: String,
    shell: Shell,
    read: bool,
    found: bool,
    id: String,
    /// Whether the reader may answer it here, or approve it.
    answerable: bool,
    approvable: bool,
    /// Why not, and what to do instead.
    why_not: Option<String>,
    /// With acting off, for a reader whose crew owns the choice: the
    /// options' ids for `tenir decide`. The page says to answer on GitHub
    /// or with the CLI, and its file is the link where it says so.
    answer_elsewhere: Vec<String>,
    question: String,
    /// Whether it is about a model, and then the rest of its question, a
    /// sentence each.
    of_a_model: bool,
    more: Vec<String>,
    about: String,
    /// Above the question: how it ended, when it did.
    ended: Option<String>,
    options: Vec<Choice>,
    meanwhile: Option<String>,
    /// A change's pull request, for a change that waits.
    change: Option<ChangePart>,
    on_github: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct ChangePart {
    number: u64,
    title: String,
    waits_for: String,
    href: String,
}

/// `GET /decisions/<id>`: a choice by its id, or a change that waits by
/// its pull request's number.
pub async fn one(
    State(console): State<Arc<Console>>,
    Path(id): Path<String>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let Some(reader) = console.reader(&headers) else {
        return no_session(&console, &method, &headers, &uri);
    };
    let looked = Looked::read(&console).await;
    let shell = Shell::new(&console, &reader, "decisions", &looked).at(uri.path());
    let acts = shell.acts;
    let crews = Crews {
        login: reader.login().to_owned(),
        ops: shell.ops,
        teams: shell.teams.clone(),
    };
    let mut page = One {
        title: "Decision".to_owned(),
        shell,
        read: false,
        found: false,
        id: id.clone(),
        answerable: false,
        approvable: false,
        why_not: None,
        answer_elsewhere: Vec::new(),
        question: String::new(),
        of_a_model: false,
        more: Vec::new(),
        about: String::new(),
        ended: None,
        options: Vec::new(),
        meanwhile: None,
        change: None,
        on_github: None,
    };
    let (Ok(status), Ok(record)) = (&looked.status, &looked.record) else {
        return console.views.ok("decision.html", &page);
    };
    page.read = true;
    let repository = console.config.repository.url();
    if let Ok(number) = id.parse::<u64>() {
        let waiting = status.decisions.iter().find_map(|item| match item {
            DecisionItem::Change {
                change,
                title,
                waits_for,
                kind,
            } if *change == number => Some((
                title.clone(),
                change_said(waits_for, kind),
                waits_for != words::THE_VERDICT,
            )),
            _ => None,
        });
        if let Some((title, waits_for, judged)) = waiting {
            page.found = true;
            page.title = format!("#{number} {title}");
            page.question = format!("#{number} {title}");
            page.about = if judged {
                "A change that waits for approval"
            } else {
                "A change that the gate has not judged yet"
            }
            .to_owned();
            page.change = Some(ChangePart {
                number,
                title,
                waits_for,
                href: format!("{repository}/pull/{number}"),
            });
            page.on_github = Some(format!("{repository}/pull/{number}"));
            page.approvable = acts;
            if !acts {
                page.why_not = Some("Acting in your own name is off on this cluster: approve it on GitHub, from the link above, as your own review.".to_owned());
            }
            return console.views.ok("decision.html", &page);
        }
        return console
            .views
            .page(StatusCode::NOT_FOUND, "decision.html", &page);
    }
    let Some((id, decision)) = ours(record, &console.config.cluster)
        .into_iter()
        .find(|(found, _)| found == &id)
    else {
        return console
            .views
            .page(StatusCode::NOT_FOUND, "decision.html", &page);
    };
    page.found = true;
    page.of_a_model = of_a_model(record, decision);
    page.title = listed(record, decision, &decision.question);
    page.question = page.title.clone();
    if page.of_a_model {
        page.more = sentences(&decision.question).into_iter().skip(1).collect();
    }
    page.about = format!(
        "{} · opened {}{}",
        owner_words(&decision.owner),
        day(decision.opened_at.as_jiff()),
        decision
            .about
            .as_ref()
            .map_or(String::new(), |w| format!(" · about {w}"))
    );
    page.on_github = Some(format!("{repository}/blob/main/decisions/{id}.yaml"));
    if let Some(gone) = &decision.withdrawn {
        page.ended = Some(format!(
            "Withdrawn by Tenir at {}: {}",
            day(gone.at.as_jiff()),
            gone.why
        ));
    } else if let Some(answer) = &decision.answer {
        page.ended = Some(format!(
            "Answered by {} at {}: {}",
            answer.by,
            day(answer.at.as_jiff()),
            chosen(decision, answer.option.as_str())
        ));
    } else {
        page.options = decision
            .options
            .iter()
            .map(|o| Choice {
                id: o.id.to_string(),
                summary: o.summary.clone(),
                cost: o.cost.clone(),
            })
            .collect();
        let owner = owner_name(&decision.owner);
        let theirs = crews.is_in(&owner);
        page.answerable = acts && theirs;
        if !theirs {
            page.why_not = Some(format!(
                "This belongs to {}.",
                if owner == "ops" {
                    "ops".to_owned()
                } else {
                    format!("team {owner}")
                }
            ));
        } else if !acts {
            page.answer_elsewhere = decision.options.iter().map(|o| o.id.to_string()).collect();
        }
        page.meanwhile = Some(format!("Until it is answered: {}", decision.fallback));
    }
    console.views.ok("decision.html", &page)
}
