// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One workload, in this order: its state with its reason and what is on
//! its way; the decisions that wait for its owner; its card, in seven rows,
//! with four more for a proposal; its runs, as a chart and a table; its
//! proof; the versions that ran; and what Tenir is changing about it. A
//! run's log is read from the cluster when someone opens it.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use serde::Serialize;
use tenir_record::Snapshot;
use tenir_record::charter::WorkloadType;
use tenir_record::values::WorkloadRef;
use tenir_record::workload::{AskFirst, WhileOpen, Workload};

use super::facts::{Facts, day, proof_word, record_facts};
use super::{Looked, Shell};
use crate::charts::{Chart, bytes, chart, failed_how, seconds, started};
use crate::keeper::{KeeperError, Run};
use crate::server::{Console, no_session};

/// How many runs the table lists.
pub const LISTED: usize = 20;

/// How many versions the page lists.
pub const VERSIONS: usize = 5;

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub label: String,
    pub value: String,
}

fn row(label: &str, value: impl Into<String>) -> Row {
    Row {
        label: label.to_owned(),
        value: value.into(),
    }
}

/// An option of a decision, with what it costs.
#[derive(Debug, Clone, Serialize)]
pub struct Choice {
    pub id: String,
    pub summary: String,
    pub cost: String,
}

/// A decision that waits for the workload's owner.
#[derive(Debug, Clone, Serialize)]
pub struct Waiting {
    pub href: String,
    pub owner: String,
    pub question: String,
    pub options: Vec<Choice>,
    pub meanwhile: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunRow {
    pub job: String,
    pub started: String,
    pub state: String,
    pub exit: String,
    pub ran_for: String,
    pub peak: String,
    pub log: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Runs {
    pub chart: Option<Chart>,
    /// Why there is no chart.
    pub no_chart: Option<String>,
    pub next: Option<String>,
    /// What stands for the table when there is no run.
    pub none: Option<String>,
    /// The run that is going, in words.
    pub going: Option<String>,
    pub rows: Vec<RunRow>,
    /// Why the runs could not be read.
    pub unread: Option<String>,
    /// A model serves, and never runs: the page has no such part. So it is
    /// with a service.
    pub of_a_model: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Proof {
    pub scenario: String,
    pub result: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Version {
    pub image: String,
    pub word: String,
    pub when: String,
    pub now: bool,
    pub href: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Changing {
    pub summary: String,
    pub class: String,
    pub waits: String,
    pub href: String,
}

#[derive(Serialize)]
struct Page {
    title: String,
    shell: Shell,
    read: bool,
    found: bool,
    workload: String,
    state: String,
    because: String,
    more: Vec<String>,
    decisions: Vec<Waiting>,
    card: Vec<Row>,
    details: Vec<Row>,
    proposal: Vec<Row>,
    runs: Runs,
    proof: Vec<Proof>,
    proof_none: Option<String>,
    versions: Vec<Version>,
    changing: Vec<Changing>,
    /// What the reader may ask for here.
    runnable: bool,
    changeable: bool,
    acceptable: bool,
    /// Whether the workload is one of the reader's teams'.
    mine: bool,
}

/// The image's name without its tag or digest.
fn image_name(image: &str) -> &str {
    let name = image.split('@').next().unwrap_or(image);
    match name.rsplit_once(':') {
        Some((repository, tag)) if !tag.contains('/') => repository,
        _ => name,
    }
}

fn ask_first(items: &[AskFirst]) -> String {
    let words: Vec<String> = items
        .iter()
        .map(|item| {
            serde_json::to_value(item)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default()
        })
        .map(|word| match word.as_str() {
            "image" => "a new image".to_owned(),
            "tools" => "tool".to_owned(),
            "hosts" => "host".to_owned(),
            "repositories" => "repository".to_owned(),
            "agents" => "agent".to_owned(),
            "callers" => "caller".to_owned(),
            other => other.to_owned(),
        })
        .collect();
    match words.as_slice() {
        [] => "nothing".to_owned(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// The card of an accepted workload, in the website's seven rows; the
/// seventh, the details, is folded.
pub fn card(
    workload: &Workload,
    scenarios: &[String],
    command: Option<&[String]>,
) -> (Vec<Row>, Vec<Row>) {
    match workload.workload_type {
        WorkloadType::Agent => return agent_card(workload, scenarios),
        WorkloadType::Task => {}
        // The gate accepts neither yet, so there is no card to show.
        WorkloadType::Model | WorkloadType::Service => return (Vec::new(), Vec::new()),
    }
    let when = workload
        .run
        .schedule
        .as_ref()
        .map_or("on demand".to_owned(), |s| format!("on the schedule {s}"));
    let finish = workload
        .run
        .finish_within
        .as_ref()
        .map_or("no finish time yet".to_owned(), |d| {
            format!("each run finishes within {d}")
        });
    let keeps = if scenarios.is_empty() {
        format!("{finish} · no scenarios yet, so it runs as a draft")
    } else {
        let rule = workload
            .pass
            .map_or("every run".to_owned(), |p| format!("{p} runs"));
        format!(
            "{finish} · its {} {} pass, {rule}: {}",
            scenarios.len(),
            if scenarios.len() == 1 {
                "scenario"
            } else {
                "scenarios"
            },
            scenarios.join(", ")
        )
    };
    let mut reach: Vec<String> = Vec::new();
    if let Some(model) = &workload.reach.model {
        reach.push(format!("its model through {model}"));
    }
    reach.extend(workload.reach.hosts.iter().map(|h| h.as_str().to_owned()));
    reach.extend(
        workload
            .reach
            .repositories
            .iter()
            .map(|r| r.as_str().to_owned()),
    );
    reach.extend(workload.reach.models.iter().map(|m| format!("model {m}")));
    reach.push("nothing else".to_owned());
    let uses = workload.allocation.as_ref().map_or_else(
        || format!("what the {} allocation gives one run", workload.team),
        |a| {
            format!(
                "{} CPU, {} per run, {} at once, from the {} allocation",
                a.cpu, a.memory, a.at_once, workload.team
            )
        },
    );
    let image = workload
        .image
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_default();
    let card = vec![
        row("Runs", format!("{} as a task, {when}", image_name(&image))),
        row("Keeps true", keeps),
        row("May reach", reach.join(" · ")),
        row("May use", uses),
        row("Asks you first", ask_first(&workload.ask_first)),
        row(
            "While a decision is open",
            match workload.while_open {
                WhileOpen::KeepLastVersion => "keep the last accepted version running",
                WhileOpen::Pause => "run nothing until it is answered",
            },
        ),
    ];
    let mut details = vec![row("Image", image)];
    if let Some(command) = command.filter(|c| !c.is_empty()) {
        details.push(row("Command", command.join(" ")));
    }
    (card, details)
}

/// The card of an accepted agent: one copy per session or tenant, who may
/// call it, what it promises, and what each session keeps. It runs no
/// finish time and no run, so it names none.
fn agent_card(workload: &Workload, scenarios: &[String]) -> (Vec<Row>, Vec<Row>) {
    let serve = workload.serve.clone().unwrap_or_default();
    let per = match serve.per {
        tenir_record::agent::Per::Session => "session",
        tenir_record::agent::Per::Tenant => "tenant",
    };
    let image = workload
        .image
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_default();
    let callers = if serve.callers.is_empty() {
        "nobody yet".to_owned()
    } else {
        serve
            .callers
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" · ")
    };
    let mut targets: Vec<String> = Vec::new();
    if let Some(d) = &serve.resume_within {
        targets.push(format!("a suspended session answers again within {d}"));
    }
    if let Some(d) = &serve.answer_within {
        targets.push(format!("each answer within {d}"));
    }
    let proof = if scenarios.is_empty() {
        "no scenarios yet".to_owned()
    } else {
        let rule = workload
            .pass
            .map_or("every run".to_owned(), |p| format!("{p} runs"));
        format!(
            "its {} {} pass, {rule}: {}",
            scenarios.len(),
            if scenarios.len() == 1 {
                "scenario"
            } else {
                "scenarios"
            },
            scenarios.join(", ")
        )
    };
    targets.push(proof);
    let mut reach: Vec<String> = Vec::new();
    if let Some(model) = &workload.reach.model {
        reach.push(format!("its model through {model}"));
    }
    reach.extend(workload.reach.hosts.iter().map(|h| h.as_str().to_owned()));
    reach.extend(workload.reach.agents.iter().map(|a| format!("agent {a}")));
    reach.extend(workload.reach.models.iter().map(|m| format!("model {m}")));
    reach.push("nothing else".to_owned());
    let uses = workload.allocation.as_ref().map_or_else(
        || format!("what the {} allocation gives one session", workload.team),
        |a| {
            format!(
                "{} CPU, {} per running session, {} running at once, from the {} allocation",
                a.cpu, a.memory, a.at_once, workload.team
            )
        },
    );
    let kept = if workload.kept_files().is_empty() {
        "nothing: every resume starts fresh".to_owned()
    } else {
        let files = workload
            .kept_files()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let saved = workload
            .keep
            .as_ref()
            .and_then(|k| k.save_every.as_ref())
            .map_or(String::new(), |d| format!(", saved at least every {d}"));
        format!(
            "files under {files}, across suspends, new versions and upgrades{saved} · not memory"
        )
    };
    let card = vec![
        row(
            "Runs",
            format!("{} as an agent, one copy per {per}", image_name(&image)),
        ),
        row("Called by", callers),
        row("Keeps true", targets.join(" · ")),
        row("Each session keeps", kept),
        row("May reach", reach.join(" · ")),
        row("May use", uses),
        row("Asks you first", ask_first(&workload.ask_first)),
        row(
            "While a decision is open",
            match workload.while_open {
                WhileOpen::KeepLastVersion => "keep the last accepted version serving new sessions",
                WhileOpen::Pause => "serve nothing until it is answered",
            },
        ),
    ];
    (card, vec![row("Image", image)])
}

/// The rows of the draft's card that Tenir posted on the proposal's pull
/// request, as the keeper read them: the seven, and the four that leave
/// once it is accepted.
pub fn proposal_card(lines: &[crate::keeper::CardLine]) -> (Vec<Row>, Vec<Row>) {
    const MORE: [&str; 4] = ["Not covered", "Still to prove", "Needs ops", "Runs on"];
    let (more, seven): (Vec<_>, Vec<_>) = lines
        .iter()
        .map(|l| row(&l.label, l.value.clone()))
        .partition(|r| MORE.contains(&r.label.as_str()));
    (seven, more)
}

fn run_rows(workload: &str, runs: &[Run]) -> Vec<RunRow> {
    runs.iter()
        .take(LISTED)
        .map(|run| {
            let result = run.result.as_ref();
            RunRow {
                job: run.job.clone(),
                started: started(run),
                state: run.state.clone(),
                exit: result
                    .and_then(|r| r.exit_code)
                    .map_or("–".to_owned(), |c| c.to_string()),
                ran_for: result
                    .and_then(|r| r.ran_for_seconds)
                    .map_or("–".to_owned(), seconds),
                peak: result
                    .filter(|r| r.peak_memory_bytes > 0)
                    .map_or("–".to_owned(), |r| bytes(r.peak_memory_bytes)),
                log: format!("/workloads/{workload}/runs/{}/log", run.job),
            }
        })
        .collect()
}

/// The runs part: the chart, the next run, and the table, with the words
/// for each of their states.
pub fn runs_part(facts: &Facts<'_>, workload: &str, runs: &Result<Vec<Run>, KeeperError>) -> Runs {
    let kind = facts.file(workload).map(|dir| dir.workload.workload_type);
    if matches!(kind, Some(WorkloadType::Model | WorkloadType::Service)) {
        return Runs {
            of_a_model: true,
            ..Runs::default()
        };
    }
    let next = facts.next_run(workload).map(day);
    let runs = match runs {
        Ok(runs) => runs,
        Err(e) => {
            return Runs {
                next,
                unread: Some(match e {
                    KeeperError::Silent { .. } => {
                        "The runs are in the cluster, and the keeper does not answer now. Try again when it does.".to_owned()
                    }
                    KeeperError::Refused { why, .. } => format!("The keeper did not list the runs: {why}."),
                }),
                ..Runs::default()
            };
        }
    };
    let going = runs
        .iter()
        .find(|r| matches!(r.state.as_str(), "running" | "waiting"))
        .map(|run| {
            let since = run
                .started
                .as_deref()
                .and_then(|s| s.parse::<jiff::Timestamp>().ok());
            let since_words = since.map_or(String::new(), |at| {
                let for_s = (facts.now.as_second() - at.as_second()).max(0);
                format!(" since {}, for {}", day(at), seconds(for_s as f64))
            });
            if run.state == "waiting" {
                format!(
                    "{} waits for room{since_words}. A run asked for while one goes is refused.",
                    run.job
                )
            } else {
                format!(
                    "{} is running{since_words}. A run asked for while one goes is refused.",
                    run.job
                )
            }
        });
    // An agent serves sessions, and no run starts or ends: the page says so.
    let agent = kind == Some(WorkloadType::Agent);
    let placed = WorkloadRef::parse(workload).is_ok_and(|w| {
        facts
            .platform()
            .is_some_and(|platform| platform.agents.iter().any(|a| a.workload == w))
    });
    let none = runs.is_empty().then(|| match &next {
        _ if agent && placed => {
            "It is placed: the platform file lists it. The console reads no sessions.".to_owned()
        }
        _ if agent => {
            "It is not placed yet. Tenir places an agent once it is complete and accepted, and once what it needs is installed: `tenir status` says what it waits for."
                .to_owned()
        }
        Some(next) => format!("It has not run yet. Its first run is on {next}."),
        None => "It has not run yet. It runs when someone asks.".to_owned(),
    });
    let drawn = chart(runs);
    Runs {
        no_chart: drawn.is_none().then(|| {
            if agent {
                "No chart: an agent serves sessions, and no run starts or ends.".to_owned()
            } else {
                "No chart yet. It starts with the second run.".to_owned()
            }
        }),
        chart: drawn,
        next,
        none,
        going,
        rows: run_rows(workload, runs),
        unread: None,
        of_a_model: false,
    }
}

fn last_failure(runs: &[Run]) -> Option<String> {
    runs.iter()
        .find(|r| r.state == "failed")
        .map(|r| format!("{} failed {}", r.job, failed_how(r)))
}

/// The decisions about `workload` that wait for its owner.
fn waiting(record: &Snapshot, workload: &str) -> Vec<Waiting> {
    record
        .decisions
        .iter()
        .filter(|(_, d)| d.is_open() && d.about.as_ref().is_some_and(|a| a.to_string() == workload))
        .map(|(id, d)| Waiting {
            href: format!("/decisions/{id}"),
            owner: format!("For {}", d.owner),
            question: d.question.clone(),
            options: d
                .options
                .iter()
                .map(|o| Choice {
                    id: o.id.to_string(),
                    summary: o.summary.clone(),
                    cost: o.cost.clone(),
                })
                .collect(),
            meanwhile: d.fallback.clone(),
        })
        .collect()
}

/// `GET /workloads/<team>/<name>`.
pub async fn page(
    State(console): State<Arc<Console>>,
    Path((team, name)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let Some(reader) = console.reader(&headers) else {
        return no_session(&console, &method, &headers, &uri);
    };
    let workload = format!("{team}/{name}");
    let (looked, runs) = tokio::join!(Looked::read(&console), console.keeper.runs(&workload));
    let shell = Shell::new(&console, &reader, "workload", &looked).at(uri.path());
    let empty = |read: bool, found: bool, shell: Shell| Page {
        title: workload.clone(),
        shell,
        read,
        found,
        workload: workload.clone(),
        state: String::new(),
        because: String::new(),
        more: Vec::new(),
        decisions: Vec::new(),
        card: Vec::new(),
        details: Vec::new(),
        proposal: Vec::new(),
        runs: Runs::default(),
        proof: Vec::new(),
        proof_none: None,
        versions: Vec::new(),
        changing: Vec::new(),
        runnable: false,
        changeable: false,
        acceptable: false,
        mine: false,
    };
    let (Ok(status), Ok(record)) = (&looked.status, &looked.record) else {
        return console
            .views
            .ok("workload.html", &empty(false, false, shell));
    };
    let Some(view) = status.workloads.iter().find(|w| w.workload == workload) else {
        return console.views.page(
            StatusCode::NOT_FOUND,
            "workload.html",
            &empty(true, false, shell),
        );
    };
    let facts = record_facts(record, &console.config.cluster);
    let accepted = matches!(view.state.as_str(), "kept" | "draft" | "unmet");
    let mine = super::Crews::of(Some(record), reader.login())
        .teams
        .iter()
        .any(|t| Some(t.as_str()) == workload.split('/').next());
    let decisions = waiting(record, &workload);
    match (facts.kind(view), WorkloadRef::parse(&workload)) {
        (Some(WorkloadType::Model), Ok(w)) => {
            let model = super::model::Read {
                status,
                facts: &facts,
                view,
                w: &w,
            };
            return model.page(&console, shell, decisions, mine);
        }
        (Some(WorkloadType::Task | WorkloadType::Agent | WorkloadType::Service) | None, _)
        | (_, Err(_)) => {}
    }
    let mut more = Vec::new();
    if let Some(change) = view.change.filter(|_| view.state != "proposed") {
        more.push(format!("A pull request about it is open: #{change}."));
    }
    more.extend(
        facts
            .on_its_way(&workload, &view.state)
            .into_iter()
            .map(|l| {
                let mut l = l;
                if let Some(first) = l.get(..1) {
                    l = first.to_uppercase() + &l[1..];
                }
                format!("{l}.")
            }),
    );
    if let Ok(list) = &runs
        && view.state == "unmet"
        && let Some(failure) = last_failure(list)
    {
        more.push(format!("{failure}."));
    }
    let (card, details, proposal) = match facts.file(&workload) {
        Some(dir) if view.state != "proposed" => {
            let scenarios: Vec<String> = dir.scenarios.keys().map(ToString::to_string).collect();
            let command = facts.placed(&workload).map(|p| p.command.as_slice());
            let (card, details) = card(&dir.workload, &scenarios, command);
            (card, details, Vec::new())
        }
        _ => {
            let (seven, more) = proposal_card(&view.card);
            (seven, Vec::new(), more)
        }
    };
    let proofs = facts.proofs(&workload);
    let current = facts.placed(&workload).map(|p| p.image.to_string());
    let latest = proofs.iter().find(|(_, e)| {
        current
            .as_ref()
            .is_some_and(|image| e.reason.contains(image.as_str()))
    });
    let proof: Vec<Proof> = latest
        .map(|(_, entry)| {
            entry
                .steps
                .iter()
                .map(|s| Proof {
                    scenario: s.id.to_string(),
                    result: match s.result {
                        Some(tenir_record::changelog::StepResult::Passed) => {
                            format!("passed: {}", s.summary)
                        }
                        Some(_) => format!("failed: {}", s.summary),
                        None => format!("running: {}", s.summary),
                    },
                })
                .collect()
        })
        .unwrap_or_default();
    let proof_none = proof.is_empty().then(|| {
        if facts
            .file(&workload)
            .is_some_and(|d| d.scenarios.is_empty())
        {
            "It has no scenarios, so it runs as a draft.".to_owned()
        } else {
            "Its scenarios have not run yet.".to_owned()
        }
    });
    let versions: Vec<Version> = proofs
        .iter()
        .take(VERSIONS)
        .map(|(id, entry)| {
            let image = entry
                .reason
                .split_whitespace()
                .find(|w| w.contains('@'))
                .map(|i| {
                    let digest = i.split('@').nth(1).unwrap_or(i);
                    digest.chars().take(19).collect::<String>()
                })
                .unwrap_or_else(|| id.to_string());
            Version {
                now: current
                    .as_ref()
                    .is_some_and(|c| entry.reason.contains(c.as_str())),
                image,
                word: proof_word(entry).to_owned(),
                when: day(entry.opened_at.as_jiff()),
                href: format!("/changelog/{id}"),
            }
        })
        .collect();
    let changing: Vec<Changing> = facts
        .changing(&workload)
        .into_iter()
        .map(|(id, entry)| {
            let change = entry.steps.iter().rev().find_map(|s| s.change.clone());
            let gate = change
                .as_deref()
                .and_then(|c| c.rsplit_once('#'))
                .and_then(|(_, n)| n.parse::<u64>().ok())
                .and_then(|n| status.changes.iter().find(|c| c.number == n))
                .map(|c| (c.number, c.gate.clone(), c.not_judged()));
            Changing {
                summary: entry.summary.clone(),
                class: entry.class.to_string(),
                waits: match gate {
                    Some((_, _, Some(why))) => why.trim_end_matches('.').to_owned(),
                    Some((n, gate, None)) if gate == "pending" => {
                        format!("#{n} waits for its checks")
                    }
                    Some((n, gate, None)) if gate == "passed" => {
                        format!("#{n} passed the gate and waits to merge")
                    }
                    Some((n, gate, None)) => format!("#{n}: {gate}"),
                    None => "being applied".to_owned(),
                },
                href: format!("/changelog/{id}"),
            }
        })
        .collect();
    console.views.ok(
        "workload.html",
        &Page {
            title: workload.clone(),
            shell,
            read: true,
            found: true,
            workload: workload.clone(),
            state: view.state.clone(),
            because: view.because.clone(),
            more,
            decisions,
            card,
            details,
            proposal,
            runs: runs_part(&facts, &workload, &runs),
            proof,
            proof_none,
            versions,
            changing,
            runnable: accepted && facts.placed(&workload).is_some(),
            changeable: accepted && facts.file(&workload).is_some(),
            acceptable: view.state == "proposed",
            mine,
        },
    )
}

#[derive(Serialize)]
struct LogPage {
    title: String,
    shell: Shell,
    workload: String,
    run: String,
    log: Option<String>,
    said: String,
}

/// `GET /workloads/<team>/<name>/runs/<run>/log`: the end of a run's log,
/// read from the cluster now through the keeper's filter, and not kept.
pub async fn log(
    State(console): State<Arc<Console>>,
    Path((team, name, run)): Path<(String, String, String)>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let Some(reader) = console.reader(&headers) else {
        return no_session(&console, &method, &headers, &uri);
    };
    let workload = format!("{team}/{name}");
    let (looked, read) = tokio::join!(Looked::read(&console), console.keeper.log(&workload, &run));
    let shell = Shell::new(&console, &reader, "workload", &looked).at(uri.path());
    let (status, log, said) = match read {
        Ok(found) => match found.log {
            Some(text) => (
                StatusCode::OK,
                Some(text),
                "The end of the log, read from the cluster now, through the secret filter. The console does not keep it.".to_owned(),
            ),
            None => (
                StatusCode::OK,
                None,
                format!("{run} is {}, and its log comes once it has ended.", found.state),
            ),
        },
        Err(KeeperError::Silent { .. }) => (
            StatusCode::SERVICE_UNAVAILABLE,
            None,
            "The log is in the cluster, and the keeper does not answer now. Try again when it does.".to_owned(),
        ),
        Err(KeeperError::Refused { status, why }) => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
            None,
            format!("{}.", why.trim_end_matches('.')),
        ),
    };
    console.views.page(
        status,
        "log.html",
        &LogPage {
            title: format!("{run} · {workload}"),
            shell,
            workload,
            run,
            log,
            said,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_s_name_has_no_tag_or_digest() {
        assert_eq!(
            image_name("ghcr.io/acme/notes@sha256:abc"),
            "ghcr.io/acme/notes"
        );
        assert_eq!(image_name("ghcr.io/acme/notes:1.2"), "ghcr.io/acme/notes");
        assert_eq!(
            image_name("localhost:5001/acme/notes"),
            "localhost:5001/acme/notes"
        );
    }

    #[test]
    fn what_a_workload_asks_first_reads_as_a_list() {
        assert_eq!(
            ask_first(&AskFirst::defaults()),
            "a new image, model, tool, host or repository"
        );
        assert_eq!(ask_first(&[]), "nothing");
    }
}
