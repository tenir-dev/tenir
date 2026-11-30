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
use tenir_keeper::runs::RunSummary;
use tenir_keeper::state::{ComponentView, WorkloadView};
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
    let (status, body): (reqwest::StatusCode, Value) = runtime.block_on(async {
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
        anyhow::Ok((status, answer.json().await.unwrap_or(Value::Null)))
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
            Some(_) => workload(&body)?,
            None => platform(&body)?,
        }
    );
    Ok(ExitCode::SUCCESS)
}

/// The keeper's last tick in a few words.
fn last(status: &Value) -> String {
    let field = |name: &str| status[name].as_str().unwrap_or("").to_owned();
    let change = || status["change"].as_u64().unwrap_or_default();
    match status["status"].as_str().unwrap_or("") {
        "idle" => format!("idle at {}", short(&field("revision"))),
        "waiting" => format!("waiting on #{}, {}", change(), field("title")),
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
        "heldBack" => format!("holding {} back for a decision", field("component")),
        "held" => "held by ops".to_owned(),
        "standby" => format!("standing by while {} keeps the cluster", field("holder")),
        "declined" => format!("declined: {}", field("title")),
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

fn short(revision: &str) -> String {
    revision[..revision.len().min(7)].to_owned()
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
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}: Tenir {}, {}; {} ticks, the last at {}",
        report["cluster"]
            .as_str()
            .context("the keeper's report has no cluster")?,
        report["version"].as_str().unwrap_or("?"),
        last(&report["last"]),
        report["ticks"].as_u64().unwrap_or_default(),
        report["at"].as_str().unwrap_or("-"),
    );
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
    let decisions: Vec<tenir_keeper::decisions::Item> =
        serde_json::from_value(report["decisions"].clone()).unwrap_or_default();
    if !decisions.is_empty() {
        out.push_str("Open decisions\n");
        for d in &decisions {
            match d {
                tenir_keeper::decisions::Item::Change {
                    change,
                    title,
                    waits_for,
                    ..
                } => {
                    let _ = writeln!(out, "  #{change} {title}\n    waits for {waits_for}");
                }
                tenir_keeper::decisions::Item::Choice {
                    id,
                    owner,
                    question,
                    options,
                    fallback,
                    ..
                } => {
                    let _ = writeln!(out, "  {id} for {owner}: {question}");
                    for option in options {
                        let _ = writeln!(out, "    {option}");
                    }
                    let _ = writeln!(out, "    Until it is answered: {fallback}");
                }
            }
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
                w.because.clone(),
            ]);
        }
        table(&mut out, &rows);
    }
    Ok(out)
}

/// One workload, from the keeper's answer.
pub fn workload(body: &Value) -> anyhow::Result<String> {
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
    out.push_str("\nRecent runs\n");
    match (body.get("runs"), body["runsError"].as_str()) {
        (_, Some(why)) => {
            let _ = writeln!(out, "  The keeper could not list them: {why}");
        }
        (Some(runs), None) => {
            let runs: Vec<RunSummary> =
                serde_json::from_value(runs.clone()).context("the keeper's runs")?;
            if runs.is_empty() {
                out.push_str("  It has not run yet.\n");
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
    for d in &view.decisions {
        let _ = writeln!(
            out,
            "  {} for {}, opened {}\n    {}\n    Until it is answered: {}",
            d.id, d.owner, d.opened_at, d.question, d.fallback
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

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
