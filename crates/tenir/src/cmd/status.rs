// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir status` shows the platform as the keeper last saw it: its last
//! tick, the components with the reasons they are there, and every
//! workload's state. `tenir status <workload>` shows one workload: its card,
//! its state and why, its recent runs and its open decisions. Both reach the
//! keeper through a port-forward, as `tenir run` does.

use std::fmt::Write as _;
use std::process::ExitCode;

use anyhow::{Context, anyhow};
use serde_json::Value;
use tenir_chat::open::Open;
use tenir_chat::words::{self, THE_VERDICT};
use tenir_keeper::decisions::Item;
use tenir_keeper::runs::RunSummary;
use tenir_keeper::state::{BuildWaits, ComponentView, WorkloadState, WorkloadView};
use tenir_record::values::WorkloadRef;

#[derive(Debug, clap::Args)]
pub struct Status {
    /// The workload, as <team>/<name>. Without it, the platform.
    pub workload: Option<String>,
    /// The keeper's address, through a port-forward. Without it, the keeper
    /// that `tenir onboard` keeps beside the sign-in, reached through a
    /// port-forward of its own, else http://127.0.0.1:8080.
    #[arg(long, env = "TENIR_KEEPER")]
    pub keeper: Option<String>,
    /// Print the keeper's answer as JSON.
    #[arg(long)]
    pub json: bool,
}

pub fn run(args: &Status) -> anyhow::Result<ExitCode> {
    let keeper = super::login::keeper(args.keeper.as_deref())?;
    let at = match &args.workload {
        Some(workload) => {
            let w = WorkloadRef::parse(workload).map_err(|e| anyhow!("{e}"))?;
            format!("/workloads/{}/{}", w.team, w.name)
        }
        None => "/status".to_owned(),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let (status, body, platform_too): (reqwest::StatusCode, Value, Value) =
        runtime.block_on(async {
            // The port-forward, when there is one, stays open until the answer
            // is read.
            let reached = super::login::reach(&keeper).await?;
            let url = format!("{}{at}", reached.address().trim_end_matches('/'));
            let answer = reqwest::Client::new()
                .get(&url)
                .send()
                .await
                .with_context(|| super::login::unreached(&keeper, &reached))?;
            let status = answer.status();
            let body: Value = answer.json().await.unwrap_or(Value::Null);
            // A workload's answer names its open decisions without their
            // options: those are in the platform's.
            let asks = !args.json
                && body["workload"]["decisions"]
                    .as_array()
                    .is_some_and(|d| !d.is_empty());
            let platform = if asks {
                options_of(reached.address()).await
            } else {
                Value::Null
            };
            anyhow::Ok((status, body, platform))
        })?;
    if !status.is_success() {
        let why = body["error"].as_str().unwrap_or("no reason given");
        return Err(anyhow!("the keeper refused it ({status}): {why}"));
    }
    if args.json {
        println!("{}", serde_json::to_string_pretty(&body)?);
        return Ok(ExitCode::SUCCESS);
    }
    print!(
        "{}",
        match &args.workload {
            Some(_) => workload(&body, &platform_too)?,
            None => platform(&body)?,
        }
    );
    Ok(ExitCode::SUCCESS)
}

/// The keeper's report on the platform, for its decisions' options. Without
/// it, the status names the command and where the options are.
async fn options_of(address: &str) -> Value {
    let url = format!("{}/status", address.trim_end_matches('/'));
    match reqwest::Client::new().get(&url).send().await {
        Ok(answer) => answer.json().await.unwrap_or(Value::Null),
        Err(_) => Value::Null,
    }
}

/// A time to the second: the keeper's clock gives it with nine decimals.
fn to_the_second(at: &str) -> String {
    at.parse::<jiff::Timestamp>()
        .ok()
        .and_then(|at| jiff::Timestamp::from_second(at.as_second()).ok())
        .map_or_else(|| at.to_owned(), |at| at.to_string())
}

/// A decision's options, each with the command that takes it under it. An
/// option reads `<option>: <what it does> (<what it costs>)`.
fn options(out: &mut String, id: &str, options: &[String]) {
    for option in options {
        let _ = writeln!(out, "    {option}");
        if let Some((name, _)) = option.split_once(':') {
            let _ = writeln!(out, "      tenir decide {id} {name}");
        }
    }
    if options.is_empty() {
        let _ = writeln!(
            out,
            "    Answer it: tenir decide {id} <option>. `tenir status` lists its options."
        );
    }
}

/// What is open on the platform, as the keeper's report lists it.
fn open<'a>(
    decisions: &[Item],
    workloads: &'a [WorkloadView],
    closed: &'a [tenir_keeper::branch::ClosedLine],
) -> Open<'a> {
    let mut choices = 0;
    let mut approvals = Vec::new();
    for item in decisions {
        match item {
            Item::Choice { .. } => choices += 1,
            // Until the gate has judged it, nobody's approval is known to lack.
            Item::Change {
                change, waits_for, ..
            } => {
                if waits_for != THE_VERDICT {
                    approvals.push(*change);
                }
            }
        }
    }
    Open::new(
        choices,
        approvals,
        workloads
            .iter()
            .filter(|w| w.state == WorkloadState::Unmet)
            .map(|w| w.workload.as_str())
            .collect(),
        closed.iter().map(|c| c.title.as_str()).collect(),
    )
}

/// The keeper's last tick in a few words.
fn last(status: &Value) -> String {
    let field = |name: &str| status[name].as_str().unwrap_or("").to_owned();
    let change = || status["change"].as_u64().unwrap_or_default();
    match status["status"].as_str().unwrap_or("") {
        "idle" => format!("idle at {}", short(&field("revision"))),
        "waiting" => format!("waiting on #{}, {}", change(), field("title")),
        "awaitingIssuer" => format!(
            "waiting on #{}, {}: {}",
            change(),
            field("title"),
            field("why")
        ),
        "opened" => format!("opened #{}, {}", change(), field("title")),
        "rebuilt" => format!(
            "built #{} again on the default branch's head, {}",
            change(),
            field("title")
        ),
        "merged" => format!("merged #{} as {}", change(), short(&field("revision"))),
        "applying" => format!("applying {}: {}", short(&field("revision")), field("why")),
        "checking" => format!(
            "checking {} at its step {}: {}",
            field("component"),
            field("step"),
            field("why")
        ),
        "materialising" => format!("placing {}: {}", field("workload"), field("why")),
        "proving" => format!("proving {}: {}", field("workload"), field("why")),
        "heldBack" => format!("holding {} back for a decision", field("component")),
        "refused" => format!(
            "refused {} on the default branch, which did not pass the gate; the cluster stays on {}: {}",
            short(&field("revision")),
            short(&field("applied")),
            field("why")
        ),
        "awaitingSignIn" | "awaitingImages" => format!("waiting: {}", field("why")),
        "unnamed" => format!(
            "asking who brought {} onto the default branch; the cluster stays on {}",
            short(&field("revision")),
            short(&field("applied"))
        ),
        "held" => "held by ops".to_owned(),
        "standby" => format!("standing by while {} keeps the cluster", field("holder")),
        "declined" => match status["change"].as_u64() {
            Some(number) => format!("declined: #{number}, {}", field("title")),
            None => format!("declined: {}", field("title")),
        },
        "foreign" => format!(
            "stopped: {} is not Tenir's ({})",
            field("component"),
            field("difference")
        ),
        "invalid" => format!(
            "stopped: the record at {} has errors",
            short(&field("revision"))
        ),
        "noCharter" => format!("waiting for a charter for {}", field("cluster")),
        "failed" => format!("failed: {}", field("error")),
        "starting" => "starting".to_owned(),
        other => other.to_owned(),
    }
}

/// The keeper's last tick when it found nothing to do but what people
/// closed without a merge: it is not idle, it waits on them.
fn waiting_on_a_person(
    status: &Value,
    closed: &[tenir_keeper::branch::ClosedLine],
) -> Option<String> {
    if status["status"].as_str() != Some("idle") {
        return None;
    }
    let at = short(status["revision"].as_str().unwrap_or(""));
    match closed {
        [] => None,
        [one] => Some(format!(
            "waiting on a person at {at}: {} was closed without a merge",
            one.number
                .map_or_else(|| "a pull request".to_owned(), |n| format!("#{n}"))
        )),
        several => Some(format!(
            "waiting on people at {at}: {} pull requests were closed without a merge",
            several.len()
        )),
    }
}

fn short(revision: &str) -> String {
    revision[..revision.len().min(7)].to_owned()
}

/// The pull requests that no verdict of the gate is coming for, with why.
/// After a tick that read nothing, what the report says of them is old, and
/// is left out.
fn unjudged(report: &Value) -> Vec<(u64, bool, String)> {
    if matches!(
        report["last"]["status"].as_str(),
        Some("starting" | "standby" | "failed")
    ) {
        return Vec::new();
    }
    let changes: Vec<tenir_keeper::state::ChangeLine> =
        serde_json::from_value(report["changes"].clone()).unwrap_or_default();
    changes
        .into_iter()
        .filter_map(|c| {
            let again = c.gate != "pending";
            c.gate_run.map(|why| (c.number, again, why))
        })
        .collect()
}

/// One line for each reason: the pull requests that wait on the same thing
/// are named together.
fn unjudged_lines(unjudged: &[(u64, bool, String)]) -> Vec<String> {
    let mut lines: Vec<(bool, &str, Vec<u64>)> = Vec::new();
    for (number, again, why) in unjudged {
        match lines.iter_mut().find(|(a, w, _)| a == again && w == why) {
            Some((_, _, numbers)) => numbers.push(*number),
            None => lines.push((*again, why, vec![*number])),
        }
    }
    lines
        .into_iter()
        .map(|(again, why, mut numbers)| {
            numbers.sort_unstable();
            words::not_judged(&numbers, again, why)
        })
        .collect()
}

/// Rows in columns as wide as their widest cell, with two spaces between.
fn table(out: &mut String, rows: &[Vec<String>]) {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns)
        .map(|c| {
            rows.iter()
                .filter_map(|r| r.get(c))
                .map(|cell| cell.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    for row in rows {
        let mut line = String::new();
        for (c, cell) in row.iter().enumerate() {
            if c + 1 == row.len() {
                line.push_str(cell);
            } else {
                let _ = write!(line, "{cell:<width$}  ", width = widths[c]);
            }
        }
        let _ = writeln!(out, "  {}", line.trim_end());
    }
}

/// The platform, from the keeper's report.
pub fn platform(report: &Value) -> anyhow::Result<String> {
    let components: Vec<ComponentView> =
        serde_json::from_value(report["components"].clone()).unwrap_or_default();
    let workloads: Vec<WorkloadView> =
        serde_json::from_value(report["workloads"].clone()).unwrap_or_default();
    let closed: Vec<tenir_keeper::branch::ClosedLine> =
        serde_json::from_value(report["closed"].clone()).unwrap_or_default();
    let waits: Option<BuildWaits> =
        serde_json::from_value(report["buildWaits"].clone()).unwrap_or_default();
    let decisions: Vec<Item> =
        serde_json::from_value(report["decisions"].clone()).unwrap_or_default();
    let status = &report["last"];
    let idle = status["status"].as_str() == Some("idle");
    let mut said = match &waits {
        // What it waits for has a line of its own.
        Some(waits) => format!("building the platform, at its step {}", waits.step),
        None => waiting_on_a_person(status, &closed).unwrap_or_else(|| last(status)),
    };
    let mut open = open(&decisions, &workloads, &closed).beside(
        status["status"].as_str().unwrap_or(""),
        status["change"].as_u64(),
        &said,
    );
    if idle {
        // The first line says it of the closed ones already.
        open.closed.clear();
    }
    let open = open.words();
    if idle && waits.is_none() && closed.is_empty() && open.is_some() {
        said = format!(
            "with nothing to do on its own at {}",
            short(status["revision"].as_str().unwrap_or(""))
        );
    }
    // Why a pull request is not judged has a line of its own.
    let unjudged = unjudged(report);
    let brief = |said: &str| {
        unjudged.iter().fold(said.to_owned(), |said, (_, _, why)| {
            words::without_why(&said, why)
        })
    };
    said = brief(&said);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}: Tenir {}, {said}; {} ticks, the last at {}",
        report["cluster"]
            .as_str()
            .context("the keeper's report has no cluster")?,
        report["version"].as_str().unwrap_or("?"),
        report["ticks"].as_u64().unwrap_or_default(),
        to_the_second(report["at"].as_str().unwrap_or("-")),
    );
    if let Some(waits) = &waits {
        let _ = writeln!(out, "The build waits: {}.", waits.text());
    }
    if let Some(open) = open {
        let _ = writeln!(out, "{open}.");
    }
    for line in unjudged_lines(&unjudged) {
        let _ = writeln!(out, "{line}");
    }
    if let Some(missing) = report["registryUnread"].as_str() {
        let _ = writeln!(
            out,
            "Tenir reads nothing from the registry: {missing}. It goes on by itself once the file is there."
        );
    }
    if let Some(until) = report["githubWaitsUntil"].as_str() {
        let _ = writeln!(
            out,
            "GitHub's rate limit for Tenir's app is reached: the keeper's requests to GitHub wait until {until}, GitHub's reset, and go on then."
        );
    }
    out.push('\n');
    if components.is_empty() {
        out.push_str("No components yet.\n");
    } else {
        out.push_str("Components\n");
        let mut rows = vec![vec!["NAME".into(), "VERSION".into(), "WHY".into()]];
        for c in &components {
            let mut why = c.reason.clone();
            if let Some(pin) = &c.pin {
                let _ = write!(why, " (pinned at {pin})");
            }
            if let Some(changing) = &c.changing {
                let _ = write!(why, " (changing: {changing})");
            }
            rows.push(vec![c.name.clone(), super::short_version(&c.version), why]);
        }
        table(&mut out, &rows);
    }
    out.push('\n');
    if let Some(blocked) = report["blocked"].as_array().filter(|b| !b.is_empty()) {
        out.push_str("Held by the charter's pins\n");
        for line in blocked.iter().filter_map(Value::as_str) {
            let _ = writeln!(out, "  {line}");
        }
        out.push('\n');
    }
    if !decisions.is_empty() {
        out.push_str("Open decisions\n");
        for d in &decisions {
            match d {
                Item::Change {
                    change,
                    title,
                    waits_for,
                    ..
                } => {
                    let _ = writeln!(out, "  #{change} {title}\n    waits for {waits_for}");
                    if waits_for != THE_VERDICT {
                        let _ = writeln!(out, "    Approve #{change} on GitHub.");
                    }
                }
                Item::Choice {
                    id,
                    owner,
                    question,
                    options: choices,
                    fallback,
                    answered_in,
                    ..
                } => {
                    let _ = writeln!(out, "  {id} for {owner}: {question}");
                    for number in answered_in {
                        let _ = writeln!(
                            out,
                            "    An answer waits in #{number}. It counts once #{number} is merged; to give another, close #{number} first."
                        );
                    }
                    options(&mut out, id, choices);
                    let _ = writeln!(out, "    Until it is answered: {fallback}");
                }
            }
        }
        out.push('\n');
    }
    if !closed.is_empty() {
        out.push_str("Closed without a merge\n");
        for line in &closed {
            match line.number {
                Some(number) => {
                    let _ = writeln!(out, "  #{number} {}", line.title);
                }
                None => {
                    let _ = writeln!(out, "  {}", line.title);
                }
            }
            let _ = writeln!(out, "    {}", line.way_back);
        }
        out.push('\n');
    }
    if workloads.is_empty() {
        out.push_str("No workloads yet.\n");
    } else {
        out.push_str("Workloads\n");
        let mut rows = vec![vec!["NAME".into(), "STATE".into(), "WHY".into()]];
        for w in &workloads {
            rows.push(vec![
                w.workload.clone(),
                serde_json::to_value(w.state)?
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                brief(&w.because),
            ]);
        }
        table(&mut out, &rows);
    }
    Ok(out)
}

/// One workload, from the keeper's answer, and its decisions' options from
/// the platform's report.
pub fn workload(body: &Value, platform: &Value) -> anyhow::Result<String> {
    let view: WorkloadView =
        serde_json::from_value(body["workload"].clone()).context("the keeper's answer")?;
    let mut out = String::new();
    let state = serde_json::to_value(view.state)?;
    let _ = writeln!(
        out,
        "{} is {}: {}",
        view.workload,
        state.as_str().unwrap_or_default(),
        view.because
    );
    if let Some(change) = view.change {
        let _ = writeln!(out, "A pull request about it is open: #{change}.");
    }
    if !view.card.is_empty() {
        out.push_str("\nCard\n");
        let rows: Vec<Vec<String>> = view
            .card
            .iter()
            .map(|l| vec![l.label.clone(), l.value.clone()])
            .collect();
        table(&mut out, &rows);
    }
    // A model serves, and never runs.
    let is_model = body["model"] == true;
    if !is_model {
        out.push_str("\nRecent runs\n");
    }
    match (body.get("runs"), body["runsError"].as_str()) {
        _ if is_model => {}
        (_, Some(why)) => {
            let _ = writeln!(out, "  The keeper could not list them: {why}");
        }
        (Some(runs), None) => {
            let runs: Vec<RunSummary> =
                serde_json::from_value(runs.clone()).context("the keeper's runs")?;
            let proof: Option<tenir_keeper::runs::Proof> = body
                .get("proof")
                .filter(|p| !p.is_null())
                .map(|p| serde_json::from_value(p.clone()))
                .transpose()
                .context("the keeper's proof")?;
            if runs.is_empty() {
                match &proof {
                    Some(proof) => {
                        let _ = writeln!(
                            out,
                            "  It has not run on its own yet. {}",
                            super::run::proof_line(proof)
                        );
                    }
                    None => out.push_str("  It has not run yet.\n"),
                }
            } else {
                let mut rows = vec![vec![
                    "RUN".into(),
                    "STARTED".into(),
                    "STATE".into(),
                    "EXIT".into(),
                    "RAN FOR".into(),
                ]];
                for run in runs.iter().take(10) {
                    let (exit, ran) = match &run.result {
                        Some(r) => (
                            r.exit_code.map_or("-".to_owned(), |c| c.to_string()),
                            r.ran_for_seconds
                                .map_or("-".to_owned(), |s| format!("{s:.1} s")),
                        ),
                        None => ("-".to_owned(), "-".to_owned()),
                    };
                    rows.push(vec![
                        run.job.clone(),
                        run.started.clone().unwrap_or_else(|| "-".into()),
                        run.state.clone(),
                        exit,
                        ran,
                    ]);
                }
                table(&mut out, &rows);
            }
        }
        (None, None) => out.push_str("  This keeper does not list runs.\n"),
    }
    out.push_str("\nOpen decisions\n");
    if view.decisions.is_empty() {
        out.push_str("  None.\n");
    }
    let all: Vec<Item> = serde_json::from_value(platform["decisions"].clone()).unwrap_or_default();
    for d in &view.decisions {
        let _ = writeln!(
            out,
            "  {} for {}, opened {}\n    {}",
            d.id,
            d.owner,
            to_the_second(&d.opened_at),
            d.question
        );
        let choices = all.iter().find_map(|item| match item {
            Item::Choice { id, options, .. } if *id == d.id => Some(options.as_slice()),
            _ => None,
        });
        options(&mut out, &d.id, choices.unwrap_or_default());
        let _ = writeln!(out, "    Until it is answered: {}", d.fallback);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn report(waits: Option<&str>) -> Value {
        let mut report = json!({
            "cluster": "lab",
            "version": "0.6.2",
            "last": { "status": "idle", "revision": "aba5d6d" },
            "ticks": 3,
            "at": "2026-11-30T10:30:00Z",
        });
        if let Some(until) = waits {
            report["githubWaitsUntil"] = json!(until);
        }
        report
    }

    /// While the keeper's requests wait for GitHub's reset, `tenir status`
    /// says until when, under its first line; otherwise it says nothing of it.
    #[test]
    fn the_wait_for_github_s_reset_is_named() {
        let out = platform(&report(Some("2026-11-30T10:37:12Z"))).unwrap();
        assert_eq!(
            out.lines().nth(1),
            Some(
                "GitHub's rate limit for Tenir's app is reached: the keeper's requests to GitHub wait until 2026-11-30T10:37:12Z, GitHub's reset, and go on then."
            ),
            "{out}"
        );
        assert!(!platform(&report(None)).unwrap().contains("rate limit"));
    }

    /// What a build waits for has a line of its own, under the first, which
    /// says no more than the step; a build that waits for nothing reads as
    /// before.
    #[test]
    fn what_the_build_waits_for_is_named() {
        let mut report = report(None);
        report["last"] = json!({ "status": "applying", "revision": "aba5d6d", "why": "ax-server: the same words" });
        report["buildWaits"] = json!({
            "step": "ax-server",
            "about": "container server of pod ax-system/ax-server-0 keeps crashing",
            "why": "container server of pod ax-system/ax-server-0 keeps crashing: it was started again 4 times",
            "toDo": "Its log says why: `kubectl -n ax-system logs ax-server-0 -c server --previous`",
            "cure": "mayPass",
        });
        let out = platform(&report).unwrap();
        assert_eq!(
            out.lines().take(2).collect::<Vec<_>>(),
            [
                "lab: Tenir 0.6.2, building the platform, at its step ax-server; 3 ticks, the last at 2026-11-30T10:30:00Z",
                "The build waits: container server of pod ax-system/ax-server-0 keeps crashing: it was started again 4 times. Its log says why: `kubectl -n ax-system logs ax-server-0 -c server --previous`. It may still pass by itself.",
            ],
            "{out}"
        );
        // What is open comes after it, on a line of its own.
        report["workloads"] = json!([
            { "workload": "growth/echo", "state": "unmet", "because": "its scenarios failed" },
        ]);
        let out = platform(&report).unwrap();
        let lines: Vec<&str> = out.lines().take(3).collect();
        assert!(lines[1].starts_with("The build waits: "), "{out}");
        assert_eq!(lines[2], "1 workload is unmet.", "{out}");
        report.as_object_mut().unwrap().remove("workloads");
        report.as_object_mut().unwrap().remove("buildWaits");
        assert!(
            platform(&report).unwrap().starts_with(
                "lab: Tenir 0.6.2, applying aba5d6d: ax-server: the same words; 3 ticks"
            )
        );
    }

    /// What GitHub says of a gate that never ran stands under the first line
    /// once, for all it holds up, and no line says that they wait for it.
    #[test]
    fn a_gate_that_never_ran_is_told_once_for_all_that_waits() {
        let why = "the gate's run never started. GitHub says: \"The spending limit is reached\". That is to be put right on GitHub, not in Tenir. Tenir asks for another run by itself, next at 21:20 UTC";
        let mut report = report(None);
        report["last"] = json!({
            "status": "proving", "workload": "growth/echo",
            "why": format!("its scenarios ran at 1a2b3c, and its proof waits in #197, and {why}"),
        });
        report["workloads"] = json!([{
            "workload": "growth/echo", "state": "unmet",
            "because": format!("its scenarios ran at 1a2b3c, and its proof waits in #197, and {why}"),
        }]);
        report["decisions"] = json!([{
            "form": "change", "change": 199, "title": "Place growth/x on lab",
            "waits_for": THE_VERDICT, "kind": "",
        }]);
        let change = |number: u64, gate: &str, run: Option<&str>| {
            let mut change = json!({ "number": number, "title": "t", "author": "a", "gate": gate });
            if let Some(run) = run {
                change["gateRun"] = json!(run);
            }
            change
        };
        report["changes"] = json!([
            change(197, "pending", Some(why)),
            change(198, "pending", Some(why)),
            change(199, "pending", None),
            change(200, "waits for approval from ops (avery)", Some(why)),
        ]);
        let out = platform(&report).unwrap();
        let lines: Vec<&str> = out.lines().take(3).collect();
        assert_eq!(
            lines,
            [
                "lab: Tenir 0.6.2, proving growth/echo: its scenarios ran at 1a2b3c, and its proof waits in #197, which is not judged yet; 3 ticks, the last at 2026-11-30T10:30:00Z",
                &format!("#197 and #198 are not judged yet: {why}."),
                &format!("#200 is approved, and not judged again yet: {why}."),
            ],
            "{out}"
        );
        assert_eq!(out.matches("spending limit").count(), 2, "{out}");
        assert!(
            out.contains("  #199 Place growth/x on lab\n    waits for the gate's verdict\n"),
            "{out}"
        );
        assert!(!out.contains("Approve #199"), "{out}");
        // A tick that read nothing knows nothing new of them.
        report["last"] = json!({ "status": "failed", "error": "no route to host" });
        assert!(!platform(&report).unwrap().contains("#198"));
    }

    /// A workload kept with no run of its own names its proof among its
    /// recent runs.
    #[test]
    fn a_workload_without_its_own_runs_names_its_proof() {
        let body = json!({
            "workload": { "workload": "growth/echo", "state": "kept", "because": "its scenarios passed" },
            "runs": [],
            "proof": {
                "entry": "prove-growth-echo-222222222222",
                "openedAt": "2026-11-30T09:28:58Z",
                "finishedAt": "2026-11-30T09:29:21Z",
                "passed": true,
                "scenarios": [{
                    "scenario": "says-its-goal",
                    "passed": true,
                    "summary": "says-its-goal: 2 of 2 runs passed, 2 needed",
                    "runs": [
                        { "run": "a", "at": "2026-11-30T09:29:10Z", "passed": true, "evidence": "matched" },
                        { "run": "b", "at": "2026-11-30T09:29:21Z", "passed": true, "evidence": "matched" },
                    ],
                }],
            },
        });
        let out = workload(&body, &Value::Null).unwrap();
        assert!(
            out.contains("  It has not run on its own yet. Its proof passed on 2026-11-30 at 09:29:21Z: says-its-goal, 2 of 2 runs.\n"),
            "{out}"
        );
        let mut alone = body.clone();
        alone.as_object_mut().unwrap().remove("proof");
        assert!(
            workload(&alone, &Value::Null)
                .unwrap()
                .contains("  It has not run yet.\n")
        );
        // A model has none.
        let model = json!({ "workload": body["workload"], "model": true });
        let out = workload(&model, &Value::Null).unwrap();
        assert!(!out.contains("run"), "{out}");
    }

    /// A change a person closed is named, with the way back, on the first
    /// line when it stops the keeper and in a list of its own.
    #[test]
    fn a_closed_pull_request_is_named_with_the_way_back() {
        let status = tenir_keeper::Status::declined("Build the platform on lab: done".into(), 7);
        let mut report = report(None);
        report["last"] = serde_json::to_value(status).unwrap();
        assert_eq!(report["last"]["change"], 7);
        report["closed"] = json!([
            { "number": 7, "title": "Build the platform on lab: done", "wayBack": tenir_keeper::branch::way_back(7) },
            { "title": "ax v1: the server step", "wayBack": tenir_keeper::branch::way_back_from_record("changelog/lab/install-ax-v1.yaml", None) },
        ]);
        let out = platform(&report).unwrap();
        let back = "#7 was closed without a merge. To let Tenir go on, reopen it. If GitHub cannot, because its branch was deleted, use \"Restore branch\" on the pull request first.";
        assert!(
            out.contains("declined: #7, Build the platform on lab: done; 3 ticks"),
            "{out}"
        );
        assert!(
            out.contains(&format!(
                "Closed without a merge\n  #7 Build the platform on lab: done\n    {back}\n  ax v1: the server step\n    The record holds that decline, in changelog/lab/install-ax-v1.yaml. To let Tenir go on, remove that file from main in a pull request, then reopen the change's pull request."
            )),
            "{out}"
        );
        assert!(
            !platform(&super::tests::report(None))
                .unwrap()
                .contains("Closed without")
        );
    }

    /// A keeper with nothing to do but what people closed without a merge
    /// waits on them: its line says so, and the list below says how to let
    /// Tenir go on. Any other last tick reads as before.
    #[test]
    fn an_idle_keeper_with_a_closed_pull_request_waits_on_a_person() {
        let first = |closed: Value, last: Option<Value>| {
            let mut report = report(None);
            report["closed"] = closed;
            if let Some(last) = last {
                report["last"] = last;
            }
            let out = platform(&report).unwrap();
            out.lines().next().unwrap().to_owned()
        };
        let line = |number: Option<u64>, title: &str| json!({ "number": number, "title": title, "wayBack": "To let Tenir go on, reopen it." });
        let tail = "; 3 ticks, the last at 2026-11-30T10:30:00Z";
        assert_eq!(
            first(json!([]), None),
            format!("lab: Tenir 0.6.2, idle at aba5d6d{tail}")
        );
        assert_eq!(
            first(json!([line(Some(79), "Place iota/echo on lab")]), None),
            format!(
                "lab: Tenir 0.6.2, waiting on a person at aba5d6d: #79 was closed without a merge{tail}"
            )
        );
        assert_eq!(
            first(json!([line(None, "ax v1: the server step")]), None),
            format!(
                "lab: Tenir 0.6.2, waiting on a person at aba5d6d: a pull request was closed without a merge{tail}"
            )
        );
        assert_eq!(
            first(
                json!([
                    line(Some(79), "Place iota/echo on lab"),
                    line(Some(80), "Place iota/notes on lab"),
                ]),
                None
            ),
            format!(
                "lab: Tenir 0.6.2, waiting on people at aba5d6d: 2 pull requests were closed without a merge{tail}"
            )
        );
        let waiting = serde_json::to_value(tenir_keeper::Status::Waiting {
            change: 81,
            title: "Place iota/notes on lab".into(),
            gate: tenir_githost::Gate::Pending,
        })
        .unwrap();
        assert_eq!(
            first(
                json!([line(Some(79), "Place iota/echo on lab")]),
                Some(waiting)
            ),
            format!("lab: Tenir 0.6.2, waiting on #81, Place iota/notes on lab{tail}")
        );
    }

    #[test]
    fn a_time_is_given_to_the_second() {
        assert_eq!(
            to_the_second("2026-12-10T13:49:49.966731426Z"),
            "2026-12-10T13:49:49Z"
        );
        assert_eq!(
            to_the_second("2026-12-10T13:49:49Z"),
            "2026-12-10T13:49:49Z"
        );
        assert_eq!(to_the_second("-"), "-");
    }

    /// Without the platform's report, the options are not known here: the
    /// command says so, rather than name one.
    #[test]
    fn a_decision_whose_options_are_not_read_says_where_they_are() {
        let body = json!({
            "workload": {
                "workload": "growth/echo", "state": "unmet", "because": "a decision is open: Raise it?",
                "decisions": [{
                    "id": "d-1", "owner": "ops", "question": "Raise it?",
                    "fallback": "Runs continue.", "openedAt": "2026-11-30T09:28:58.123456789Z",
                }],
            },
            "runs": [],
        });
        assert!(
            workload(&body, &Value::Null).unwrap().ends_with(
                "Open decisions\n  d-1 for ops, opened 2026-11-30T09:28:58Z\n    Raise it?\n    Answer it: tenir decide d-1 <option>. `tenir status` lists its options.\n    Until it is answered: Runs continue.\n"
            )
        );
    }

    #[test]
    fn a_pull_request_built_again_says_so() {
        let status = serde_json::to_value(tenir_keeper::Status::Rebuilt {
            change: 3,
            title: "Install AX v1.2.0: the server step".into(),
        })
        .unwrap();
        assert_eq!(
            last(&status),
            "built #3 again on the default branch's head, Install AX v1.2.0: the server step"
        );
    }
}
