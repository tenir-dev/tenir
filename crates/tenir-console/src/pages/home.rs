// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Home: what wants the reader, and whether everything runs as promised.
//! What waits for them comes first, in the words Slack uses for the same
//! matter; what waits for others is one line; then every workload, the
//! reader's teams first; and last the sentence about Tenir.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, Method, Uri};
use axum::response::Response;
use serde::Serialize;
use tenir_chat::{Matter, MatterKind, words};
use tenir_record::Snapshot;
use tenir_record::charter::WorkloadType;
use tenir_record::values::WorkloadRef;

use super::facts::is_model;
use super::said::{Piece, first_sentence, pieces};
use super::tenir::{Sentence, brief, sentence};
use super::{Crews, Looked, Shell, record_facts};
use crate::server::{Console, no_session};

/// A matter, as its first lines.
#[derive(Debug, Clone, Serialize)]
pub struct MatterLine {
    pub headline: String,
    /// The first line of what failed or is asked.
    pub what: String,
    /// The workload's page, when it is about one.
    pub workload: Option<String>,
    /// The choice inside it: whose, and the question.
    pub decision: Option<String>,
    /// What the reader does about it, and where.
    pub action: Option<Link>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Link {
    pub label: String,
    pub href: String,
}

/// The first line of a text.
fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or(text).trim().to_owned()
}

/// A workload's page.
pub fn workload_href(workload: &str) -> String {
    format!("/workloads/{workload}")
}

/// A matter, worded as the first lines of its Slack message, with its
/// action.
pub fn matter_line(matter: &Matter) -> MatterLine {
    let asked = matter.asked.as_ref().filter(|a| a.is_open());
    let (what, decision, action) = match (matter.kind, &matter.waiting, asked) {
        (MatterKind::Change, Some(waiting), _) => (
            // Its kind in words, or from a keeper that does not say it,
            // whose approval it waits for.
            format!(
                "#{} {} · {}",
                waiting.change,
                waiting.title,
                if waiting.kind.is_empty() {
                    words::whose(&waiting.waits_for)
                } else {
                    waiting.kind.clone()
                }
            ),
            None,
            Some(Link {
                label: "approve".into(),
                href: format!("/decisions/{}", waiting.change),
            }),
        ),
        (MatterKind::Decision, _, Some(asked)) => (
            asked.question.clone(),
            None,
            Some(Link {
                label: "answer".into(),
                href: format!("/decisions/{}", asked.id),
            }),
        ),
        (_, _, Some(asked)) => (
            first_line(&matter.what),
            Some(format!("Decision for {}: {}", asked.owner, asked.question)),
            Some(Link {
                label: "answer".into(),
                href: format!("/decisions/{}", asked.id),
            }),
        ),
        _ => (first_line(&matter.what), None, None),
    };
    MatterLine {
        headline: words::headline(matter),
        what,
        workload: matter.workload.as_deref().map(workload_href),
        decision,
        action,
    }
}

/// The same with the first sentence alone where the matter is of a model: its
/// question has all that its team needs to answer it, where it leads.
pub fn line_of(record: &Snapshot, matter: &Matter) -> MatterLine {
    let line = matter_line(matter);
    let about = matter.workload.as_deref().map(WorkloadRef::parse);
    match about {
        Some(Ok(w)) if is_model(record, &w) => MatterLine {
            what: first_sentence(&line.what),
            decision: line.decision.as_deref().map(first_sentence),
            ..line
        },
        _ => line,
    }
}

/// What waits for others, in one line: how many of each, and for whom.
pub fn for_others(matters: &[&Matter]) -> Option<String> {
    if matters.is_empty() {
        return None;
    }
    let mut decisions: BTreeMap<String, usize> = BTreeMap::new();
    let (mut changes, mut unmet, mut drafts, mut notices) = (0, 0, 0, 0);
    for matter in matters {
        match (matter.kind, matter.asked.as_ref().filter(|a| a.is_open())) {
            (MatterKind::Change, _) => changes += 1,
            (_, Some(asked)) => {
                let owner = if asked.owner == "ops" {
                    "ops".to_owned()
                } else {
                    format!("team {}", asked.owner)
                };
                *decisions.entry(owner).or_default() += 1;
            }
            (MatterKind::Unmet, None) => unmet += 1,
            (MatterKind::Draft, None) => drafts += 1,
            (MatterKind::Security, None) => notices += 1,
            (MatterKind::Decision, None) => {}
        }
    }
    let mut parts = Vec::new();
    let count: usize = decisions.values().sum();
    if count > 0 {
        let owners: Vec<String> = decisions.into_keys().collect();
        parts.push(format!(
            "{count} {}, for {}",
            if count == 1 { "decision" } else { "decisions" },
            joined(&owners)
        ));
    }
    if notices > 0 {
        parts.push(format!(
            "{notices} security {}",
            if notices == 1 { "notice" } else { "notices" }
        ));
    }
    if changes > 0 {
        parts.push(format!(
            "{changes} {} for approval",
            if changes == 1 {
                "change waits"
            } else {
                "changes wait"
            }
        ));
    }
    if unmet > 0 {
        parts.push(format!(
            "{unmet} {} unmet",
            if unmet == 1 {
                "workload is"
            } else {
                "workloads are"
            }
        ));
    }
    if drafts > 0 {
        parts.push(format!(
            "{drafts} {} running out",
            if drafts == 1 {
                "draft's time is"
            } else {
                "drafts' time is"
            }
        ));
    }
    Some(format!("Waiting for others: {}", parts.join("; ")))
}

/// Words joined as a sentence joins them: "a", "a and b", "a, b and c".
pub fn joined(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// One workload's row.
#[derive(Debug, Clone, Serialize)]
pub struct WorkloadRow {
    pub name: String,
    pub href: String,
    pub state: String,
    pub because: String,
    /// The same with its marks as code and its pull requests as links, for a
    /// workload whose reason has such.
    pub said: Vec<Piece>,
    /// What is on its way, when something is.
    pub more: Vec<String>,
}

/// A team's workloads.
#[derive(Debug, Clone, Serialize)]
pub struct Team {
    pub team: String,
    pub mine: bool,
    pub workloads: Vec<WorkloadRow>,
}

#[derive(Serialize)]
struct Home {
    title: &'static str,
    shell: Shell,
    /// Whether the keeper answered.
    read: bool,
    mine: Vec<MatterLine>,
    others: Option<String>,
    nothing_waits: bool,
    teams: Vec<Team>,
    empty: Option<&'static str>,
    tenir: Option<Sentence>,
}

/// `GET /`.
pub async fn page(
    State(console): State<Arc<Console>>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let Some(reader) = console.reader(&headers) else {
        return no_session(&console, &method, &headers, &uri);
    };
    let looked = Looked::read(&console).await;
    let shell = Shell::new(&console, &reader, "home", &looked);
    let (Ok(status), Ok(record)) = (&looked.status, &looked.record) else {
        return console.views.ok(
            "home.html",
            &Home {
                title: "Home",
                shell,
                read: false,
                mine: Vec::new(),
                others: None,
                nothing_waits: false,
                teams: Vec::new(),
                empty: None,
                tenir: None,
            },
        );
    };
    let crews = Crews::of(Some(record), reader.login());
    let open = looked.open_matters();
    let (mine, others): (Vec<&Matter>, Vec<&Matter>) =
        open.iter().partition(|m| crews.waits_for_me(m));
    let facts = record_facts(record, &console.config.cluster);
    let mut teams: BTreeMap<String, Team> = BTreeMap::new();
    for view in &status.workloads {
        let Some((team, name)) = view.workload.split_once('/') else {
            continue;
        };
        let mut more = Vec::new();
        // A proposal's reason names its pull request already.
        if let Some(change) = view.change.filter(|_| view.state != "proposed") {
            more.push(format!("a pull request about it is open: #{change}"));
        }
        more.extend(facts.on_its_way(&view.workload, &view.state));
        let because = brief(status, &view.because);
        let said = match facts.kind(view) {
            Some(WorkloadType::Model) => {
                let ids: Vec<&str> = view.decisions.iter().map(|d| d.id.as_str()).collect();
                pieces(&because, &ids)
            }
            Some(WorkloadType::Task | WorkloadType::Agent | WorkloadType::Service) | None => {
                Vec::new()
            }
        };
        teams
            .entry(team.to_owned())
            .or_insert_with(|| Team {
                team: team.to_owned(),
                mine: crews.teams.iter().any(|t| t == team),
                workloads: Vec::new(),
            })
            .workloads
            .push(WorkloadRow {
                name: name.to_owned(),
                href: workload_href(&view.workload),
                state: view.state.clone(),
                because,
                said,
                more,
            });
    }
    let mut teams: Vec<Team> = teams.into_values().collect();
    // The reader's teams first; then the others, each in its own group.
    teams.sort_by_key(|t| (!t.mine, t.team.clone()));
    let empty = match (teams.is_empty(), crews.teams.is_empty()) {
        (false, _) => None,
        (true, false) => {
            Some("Nothing runs here yet. Point Tenir at an image and it proposes the rest.")
        }
        (true, true) => Some(
            "No workload on this cluster. The charter names no team for you, so ops add you first.",
        ),
    };
    console.views.ok(
        "home.html",
        &Home {
            title: "Home",
            shell,
            read: true,
            nothing_waits: open.is_empty() && super::tenir::open(status).words().is_none(),
            mine: mine.into_iter().map(|m| line_of(record, m)).collect(),
            others: for_others(&others),
            teams,
            empty,
            tenir: Some(sentence(status)),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenir_chat::{Asked, Waiting};

    fn matter(kind: MatterKind) -> Matter {
        Matter {
            key: "k".into(),
            kind,
            cluster: "lab".into(),
            workload: Some("claims/intake".into()),
            since: "2026-11-24T07:00:00Z".into(),
            what: "Its last run ended out of memory.\nMore lines.".into(),
            likely_cause: None,
            doing: None,
            meanwhile: None,
            asked: None,
            waiting: None,
            link: None,
            ended: None,
        }
    }

    #[test]
    fn a_matter_reads_as_its_first_lines_in_slack_with_its_action() {
        let mut unmet = matter(MatterKind::Unmet);
        unmet.asked = Some(Asked {
            id: "20261120t070003-intake-memory".into(),
            owner: "ops".into(),
            question: "Raise its memory to 3Gi, or keep 2Gi?".into(),
            options: Vec::new(),
            given: None,
            withdrawn: None,
        });
        let line = matter_line(&unmet);
        assert_eq!(line.headline, "claims/intake is unmet");
        assert_eq!(line.what, "Its last run ended out of memory.");
        assert_eq!(
            line.decision.as_deref(),
            Some("Decision for ops: Raise its memory to 3Gi, or keep 2Gi?")
        );
        assert_eq!(
            line.action.unwrap().href,
            "/decisions/20261120t070003-intake-memory"
        );
        let mut change = matter(MatterKind::Change);
        change.workload = None;
        change.waiting = Some(Waiting {
            change: 16,
            title: "Place growth/weekly-digest on lab".into(),
            waits_for: "approval from ops (avery): authority.team is ask".into(),
            kind: "a new team".into(),
        });
        let line = matter_line(&change);
        assert_eq!(line.headline, "A change waits for approval");
        assert_eq!(
            line.what,
            "#16 Place growth/weekly-digest on lab · a new team"
        );
        // From a keeper that does not say the kind, whose approval it waits
        // for, without the charter's key.
        change.waiting.as_mut().unwrap().kind = String::new();
        assert_eq!(
            matter_line(&change).what,
            "#16 Place growth/weekly-digest on lab · approval from ops (avery)"
        );
        let action = line.action.unwrap();
        assert_eq!(
            (action.label.as_str(), action.href.as_str()),
            ("approve", "/decisions/16")
        );
    }

    #[test]
    fn what_waits_for_others_is_one_line() {
        let mut decision = matter(MatterKind::Decision);
        decision.asked = Some(Asked {
            id: "d".into(),
            owner: "growth".into(),
            question: "q".into(),
            options: Vec::new(),
            given: None,
            withdrawn: None,
        });
        assert_eq!(for_others(&[]), None);
        assert_eq!(
            for_others(&[&decision]).unwrap(),
            "Waiting for others: 1 decision, for team growth"
        );
        let unmet = matter(MatterKind::Unmet);
        let draft = matter(MatterKind::Draft);
        assert_eq!(
            for_others(&[&decision, &unmet, &draft]).unwrap(),
            "Waiting for others: 1 decision, for team growth; 1 workload is unmet; 1 draft's time is running out"
        );
    }
}
