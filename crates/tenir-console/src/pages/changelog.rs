// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The changelog: every change Tenir made, newest first, and one entry as a
//! page: what changed and why, the charter's rule that allowed it, each
//! step with its checks and their evidence, and the pull requests.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use serde::Serialize;
use tenir_record::changelog::{ChangelogEntry, CheckResult, Outcome, StepResult};

use super::facts::{day, record_facts};
use super::home::joined;
use super::{Looked, Shell};
use crate::server::{Console, no_session};

/// An entry's outcome in a word.
pub fn outcome(entry: &ChangelogEntry) -> &'static str {
    match entry.outcome {
        None => "under way",
        Some(Outcome::Done) => "done",
        Some(Outcome::Undone) => "undone",
        Some(Outcome::Declined) => "declined",
        Some(Outcome::Failed) => "failed",
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Line {
    pub href: String,
    pub title: String,
    pub outcome: String,
    pub class: String,
    pub workloads: String,
    pub when: String,
}

pub fn line(id: &str, entry: &ChangelogEntry) -> Line {
    Line {
        href: format!("/changelog/{id}"),
        title: entry.summary.clone(),
        outcome: outcome(entry).to_owned(),
        class: entry.class.to_string(),
        workloads: joined(
            &entry
                .workloads
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
        ),
        when: day(entry.opened_at.as_jiff()),
    }
}

#[derive(Serialize)]
struct List {
    title: &'static str,
    shell: Shell,
    read: bool,
    entries: Vec<Line>,
}

/// `GET /changelog`.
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
    let shell = Shell::new(&console, &reader, "changelog", &looked);
    let entries = match &looked.record {
        Ok(record) => record_facts(record, &console.config.cluster)
            .entries()
            .into_iter()
            .map(|(id, e)| line(id, e))
            .collect(),
        Err(_) => Vec::new(),
    };
    console.views.ok(
        "changelog.html",
        &List {
            title: "Changelog",
            shell,
            read: looked.record.is_ok(),
            entries,
        },
    )
}

#[derive(Debug, Clone, Serialize)]
struct Check {
    name: String,
    result: String,
    evidence: String,
    when: String,
}

#[derive(Debug, Clone, Serialize)]
struct Step {
    id: String,
    summary: String,
    result: String,
    change: Option<Link>,
    checks: Vec<Check>,
}

#[derive(Debug, Clone, Serialize)]
struct Link {
    label: String,
    href: String,
}

#[derive(Serialize)]
struct Entry {
    title: String,
    shell: Shell,
    read: bool,
    found: bool,
    line: Option<Line>,
    reason: String,
    rule: String,
    steps: Vec<Step>,
    approvals: Vec<String>,
    pulls: Vec<Link>,
}

/// A pull request that the record names as `owner/name#12`, as a link,
/// when it is in the record repository.
fn pull(console: &Console, named: &str) -> Option<Link> {
    let (repository, number) = named.rsplit_once('#')?;
    let number: u64 = number.parse().ok()?;
    let ours = console.config.repository.to_string();
    (repository == ours).then(|| Link {
        label: format!("#{number}"),
        href: format!("{}/pull/{number}", console.config.repository.url()),
    })
}

/// `GET /changelog/<entry>`.
pub async fn entry(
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
    let shell = Shell::new(&console, &reader, "changelog", &looked).at(uri.path());
    let mut page = Entry {
        title: "Changelog entry".to_owned(),
        shell,
        read: looked.record.is_ok(),
        found: false,
        line: None,
        reason: String::new(),
        rule: String::new(),
        steps: Vec::new(),
        approvals: Vec::new(),
        pulls: Vec::new(),
    };
    let Ok(record) = &looked.record else {
        return console.views.ok("entry.html", &page);
    };
    let facts = record_facts(record, &console.config.cluster);
    let Some((id, found)) = facts.entries().into_iter().find(|(found, _)| *found == id) else {
        return console
            .views
            .page(StatusCode::NOT_FOUND, "entry.html", &page);
    };
    page.found = true;
    page.title = found.summary.clone();
    page.line = Some(line(id, found));
    page.reason = found.reason.clone();
    page.rule = format!(
        "{}: {}",
        found.rule.field,
        serde_json::to_value(found.rule.authority)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default()
    );
    page.steps = found
        .steps
        .iter()
        .map(|s| Step {
            id: s.id.to_string(),
            summary: s.summary.clone(),
            result: match s.result {
                None => "under way".to_owned(),
                Some(StepResult::Passed) => "passed".to_owned(),
                Some(StepResult::Failed) => "failed".to_owned(),
                Some(StepResult::Undone) => "undone".to_owned(),
                Some(StepResult::Declined) => "declined".to_owned(),
            },
            change: s.change.as_deref().and_then(|c| pull(&console, c)),
            checks: s
                .checks
                .iter()
                .map(|c| Check {
                    name: c.name.clone(),
                    result: match c.result {
                        CheckResult::Passed => "passed",
                        CheckResult::Failed => "failed",
                        CheckResult::Unknown => "could not be run",
                    }
                    .to_owned(),
                    evidence: c.evidence.clone(),
                    when: day(c.at.as_jiff()),
                })
                .collect(),
        })
        .collect();
    page.pulls = page.steps.iter().filter_map(|s| s.change.clone()).collect();
    page.approvals = found
        .approvals
        .iter()
        .map(|a| {
            let on = a
                .change
                .as_deref()
                .and_then(|c| c.rsplit_once('#'))
                .map_or(String::new(), |(_, n)| format!(" on #{n}"));
            format!("{} approved{on} at {}", a.by, day(a.at.as_jiff()))
        })
        .collect();
    console.views.ok("entry.html", &page)
}
