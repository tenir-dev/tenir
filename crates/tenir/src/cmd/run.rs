// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir run <workload>` asks the keeper to start a run of the workload
//! from its CronJob, and `tenir runs <workload>` lists its recent runs with
//! their results, and the runs of its latest proof, which are its
//! scenarios' and not its own; with `--log <run>`, it prints the end of that
//! run's log. Both reach the keeper through a port-forward, such as
//! `kubectl -n tenir-system port-forward deploy/tenir-keeper 8080`. Until
//! Tenir signs people in, whoever may port-forward to the keeper may use them.

use std::io::IsTerminal as _;
use std::process::ExitCode;

use anyhow::{Context, anyhow};
use serde_json::{Value, json};
use tenir_keeper::runs::{Proof, RunSummary};
use tenir_record::values::WorkloadRef;

#[derive(Debug, clap::Args)]
pub struct Run {
    /// The workload, as <team>/<name>.
    pub workload: String,
    /// The keeper's address, through a port-forward. Without it, the keeper
    /// that `tenir onboard` keeps beside the sign-in, reached through a
    /// port-forward of its own, else http://127.0.0.1:8080.
    #[arg(long, env = "TENIR_KEEPER")]
    pub keeper: Option<String>,
}

#[derive(Debug, clap::Args)]
pub struct Runs {
    /// The workload, as <team>/<name>.
    pub workload: String,
    /// The keeper's address, through a port-forward. Without it, the keeper
    /// that `tenir onboard` keeps beside the sign-in, reached through a
    /// port-forward of its own, else http://127.0.0.1:8080.
    #[arg(long, env = "TENIR_KEEPER")]
    pub keeper: Option<String>,
    /// Print the runs as JSON: `{"workload", "runs", "proof"}`, where
    /// `runs` are the workload's own runs and `proof` its latest proof with
    /// the runs of its scenarios, or null.
    #[arg(long)]
    pub json: bool,
    /// Print the end of the log of this run of the workload's own, as the
    /// task printed it: at most 20 lines and 4 KiB, through the secret
    /// filter, with AX's runner's record of the exit last.
    #[arg(long, value_name = "RUN", conflicts_with = "json")]
    pub log: Option<String>,
}

/// The workload's runs, under the keeper's address.
fn at(workload: &str) -> anyhow::Result<String> {
    let workload = WorkloadRef::parse(workload).map_err(|e| anyhow!("{e}"))?;
    Ok(format!("/runs/{}/{}", workload.team, workload.name))
}

/// The workload's own runs, and its latest proof when the keeper gives
/// it, through one port-forward. A keeper before this release, or one that
/// has not seen the workload in a tick yet, gives no proof.
async fn runs_and_proof(
    keeper: &super::login::Keeper,
    workload: &str,
) -> anyhow::Result<(reqwest::StatusCode, Value, Option<Value>)> {
    let named = WorkloadRef::parse(workload).map_err(|e| anyhow!("{e}"))?;
    let reached = super::login::reach(keeper).await?;
    let address = reached.address().trim_end_matches('/').to_owned();
    let client = reqwest::Client::new();
    let get = |at: String| {
        let request = client.get(format!("{address}{at}"));
        async move { request.send().await }
    };
    let answer = get(format!("/runs/{}/{}", named.team, named.name))
        .await
        .with_context(|| super::login::unreached(keeper, &reached))?;
    let status = answer.status();
    let runs = answer.json().await.unwrap_or(Value::Null);
    let proof = match get(format!("/workloads/{}/{}", named.team, named.name)).await {
        Ok(answer) if answer.status().is_success() => answer
            .json::<Value>()
            .await
            .ok()
            .map(|body| body["proof"].clone())
            .filter(|proof| !proof.is_null()),
        _ => None,
    };
    Ok((status, runs, proof))
}

/// One line on a workload's proof, such as "Its proof passed on 2026-11-27
/// at 18:08:31Z: says-its-goal, 2 of 2 runs."
pub fn proof_line(proof: &Proof) -> String {
    let when = proof.finished_at.as_deref().unwrap_or(&proof.opened_at);
    let when = match when.split_once('T') {
        Some((day, time)) => format!("{day} at {time}"),
        None => when.to_owned(),
    };
    let scenarios: Vec<String> = proof
        .scenarios
        .iter()
        .map(|s| {
            let passed = s.runs.iter().filter(|r| r.passed).count();
            let mut line = format!("{}, {passed} of {} runs", s.scenario, s.runs.len());
            if let Some(why) = &s.failed {
                line.push_str(&format!(" ({why})"));
            }
            line
        })
        .collect();
    format!(
        "Its proof {} on {when}: {}.",
        if proof.passed { "passed" } else { "failed" },
        scenarios.join("; ")
    )
}

/// The runs as `tenir runs` prints them: the workload's own, then its
/// latest proof's, each marked as the proof's with its scenario.
fn listed(workload: &str, runs: &[RunSummary], proof: Option<&Proof>) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    match (runs.is_empty(), proof) {
        (true, None) => {
            let _ = writeln!(out, "{workload} has not run yet");
            return out;
        }
        (true, Some(proof)) => {
            let _ = writeln!(
                out,
                "{workload} has not run on its own yet. {}",
                proof_line(proof)
            );
        }
        (false, _) => {
            let _ = writeln!(
                out,
                "{:<36} {:<26} {:<10} {:>4}  RAN FOR",
                "RUN", "STARTED", "STATE", "EXIT"
            );
            for run in runs {
                let (exit, ran) = match &run.result {
                    Some(r) => (
                        r.exit_code.map_or("-".to_owned(), |c| c.to_string()),
                        r.ran_for_seconds
                            .map_or(format!("{:?}", r.outcome), |s| format!("{s:.1} s")),
                    ),
                    None => ("-".to_owned(), String::new()),
                };
                let _ = writeln!(
                    out,
                    "{:<36} {:<26} {:<10} {exit:>4}  {ran}",
                    run.job,
                    run.started.as_deref().unwrap_or("-"),
                    run.state
                );
            }
            if let Some(proof) = proof {
                let _ = writeln!(out, "\n{}", proof_line(proof));
            }
        }
    }
    if let Some(proof) = proof {
        let _ = writeln!(
            out,
            "{:<36} {:<20} {:<26} RESULT",
            "PROOF'S RUN", "SCENARIO", "AT"
        );
        for scenario in &proof.scenarios {
            for run in &scenario.runs {
                let _ = writeln!(
                    out,
                    "{:<36} {:<20} {:<26} {}",
                    run.run,
                    scenario.scenario,
                    run.at,
                    if run.passed { "passed" } else { "failed" }
                );
            }
        }
    }
    out
}

/// The end of a run's log, as `tenir runs --log` prints it.
fn log_of(workload: &str, runs: &[RunSummary], run: &str) -> anyhow::Result<String> {
    let found = runs.iter().find(|r| r.job == run).ok_or_else(|| {
        anyhow!("{workload} has no run {run} of its own on the cluster; tenir runs {workload} lists those it has, and a proof's runs keep no log")
    })?;
    match &found.result {
        Some(result) => Ok(result.log_tail.clone()),
        None if ["waiting", "running"].contains(&found.state.as_str()) => Err(anyhow!(
            "{run} is {}, and its log comes once it has ended",
            found.state
        )),
        None => Err(anyhow!("{run} {} and left no log", found.state)),
    }
}

/// A log for a terminal: a control character in it other than a tab or the
/// end of a line shows as `^[` and the like, so that what a task printed
/// moves no cursor and sets no title.
fn for_terminal(log: &str) -> String {
    let mut out = String::with_capacity(log.len());
    for c in log.chars() {
        match c {
            '\t' | '\n' => out.push(c),
            '\0'..='\x1f' => out.extend(['^', char::from(c as u8 + b'@')]),
            '\x7f' => out.push_str("^?"),
            c if c.is_control() => out.extend(c.escape_unicode()),
            c => out.push(c),
        }
    }
    out
}

/// The answer as `tenir runs --json` prints it.
fn as_json(workload: &str, runs: Value, proof: Option<Value>) -> Value {
    json!({ "workload": workload, "runs": runs, "proof": proof })
}

/// Asks the keeper, reached for as long as the answer is read.
async fn ask(
    keeper: &super::login::Keeper,
    at: &str,
    method: reqwest::Method,
) -> anyhow::Result<(reqwest::StatusCode, Value)> {
    let reached = super::login::reach(keeper).await?;
    let url = format!("{}{at}", reached.address().trim_end_matches('/'));
    let answer = reqwest::Client::new()
        .request(method, &url)
        .send()
        .await
        .with_context(|| super::login::unreached(keeper, &reached))?;
    let status = answer.status();
    Ok((status, answer.json().await.unwrap_or(Value::Null)))
}

fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")
}

/// The keeper's error, from its answer.
fn refused(status: reqwest::StatusCode, body: &Value) -> anyhow::Error {
    let why = body["error"].as_str().unwrap_or("no reason given");
    anyhow!("the keeper refused it ({status}): {why}")
}

pub fn run(args: &Run) -> anyhow::Result<ExitCode> {
    let keeper = super::login::keeper(args.keeper.as_deref())?;
    let at = at(&args.workload)?;
    let (status, body) = runtime()?.block_on(ask(&keeper, &at, reqwest::Method::POST))?;
    if !status.is_success() {
        return Err(refused(status, &body));
    }
    println!(
        "{} runs as {}; see it with tenir runs {}",
        args.workload,
        body["job"].as_str().unwrap_or("a new Job"),
        args.workload
    );
    Ok(ExitCode::SUCCESS)
}

pub fn runs(args: &Runs) -> anyhow::Result<ExitCode> {
    let keeper = super::login::keeper(args.keeper.as_deref())?;
    let (status, body, proof) = runtime()?.block_on(runs_and_proof(&keeper, &args.workload))?;
    if !status.is_success() {
        return Err(refused(status, &body));
    }
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&as_json(&args.workload, body, proof))?
        );
        return Ok(ExitCode::SUCCESS);
    }
    let runs: Vec<RunSummary> = serde_json::from_value(body).context("the keeper's answer")?;
    if let Some(run) = &args.log {
        let log = log_of(&args.workload, &runs, run)?;
        if std::io::stdout().is_terminal() {
            println!("{}", for_terminal(&log));
        } else {
            println!("{log}");
        }
        return Ok(ExitCode::SUCCESS);
    }
    let proof: Option<Proof> = proof
        .map(serde_json::from_value)
        .transpose()
        .context("the keeper's proof")?;
    print!("{}", listed(&args.workload, &runs, proof.as_ref()));
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenir_keeper::runs::{ProofRun, ProofScenario};

    fn proof(passed: bool) -> Proof {
        let run = |run: &str, at: &str, passed: bool| ProofRun {
            run: run.into(),
            at: at.into(),
            passed,
            evidence: "the agent's output matched".into(),
        };
        Proof {
            entry: "prove-growth-echo-222222222222".into(),
            opened_at: "2026-11-30T09:28:58Z".into(),
            finished_at: Some("2026-11-30T09:29:21Z".into()),
            passed,
            scenarios: vec![ProofScenario {
                scenario: "says-its-goal".into(),
                passed,
                summary: "says-its-goal: 2 of 2 runs passed, 2 needed".into(),
                runs: vec![
                    run("20261130t092858-a1b2", "2026-11-30T09:29:10Z", true),
                    run("20261130t092910-c3d4", "2026-11-30T09:29:21Z", passed),
                ],
                failed: None,
            }],
        }
    }

    /// Right after "kept", a workload has no run of its own: `tenir runs`
    /// says so, names its proof, and lists the proof's runs as the proof's.
    #[test]
    fn a_workload_kept_without_its_own_runs_names_its_proof() {
        let out = listed("growth/echo", &[], Some(&proof(true)));
        let mut lines = out.lines();
        assert_eq!(
            lines.next().unwrap(),
            "growth/echo has not run on its own yet. Its proof passed on 2026-11-30 at 09:29:21Z: says-its-goal, 2 of 2 runs."
        );
        assert!(lines.next().unwrap().starts_with("PROOF'S RUN"));
        let row = lines.next().unwrap();
        assert!(
            row.starts_with("20261130t092858-a1b2")
                && row.contains("says-its-goal")
                && row.ends_with("passed"),
            "{row}"
        );
        assert_eq!(
            listed("growth/echo", &[], None),
            "growth/echo has not run yet\n"
        );
    }

    #[test]
    fn a_failed_proof_says_it_failed_and_how_many_runs_passed() {
        assert_eq!(
            proof_line(&proof(false)),
            "Its proof failed on 2026-11-30 at 09:29:21Z: says-its-goal, 1 of 2 runs."
        );
    }

    /// Its own runs come first, then its proof's, apart.
    #[test]
    fn its_own_runs_come_before_its_proof_s() {
        let run: RunSummary = serde_json::from_value(json!({
            "job": "echo-29420580", "started": "2026-11-30T10:00:00Z", "state": "succeeded", "result": null,
        }))
        .unwrap();
        let out = listed("growth/echo", &[run], Some(&proof(true)));
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines[0].starts_with("RUN"), "{out}");
        assert!(lines[1].starts_with("echo-29420580"), "{out}");
        assert_eq!(lines[2], "", "{out}");
        assert!(lines[3].starts_with("Its proof passed on"), "{out}");
        assert!(lines[4].starts_with("PROOF'S RUN"), "{out}");
    }

    /// `--log` prints the lines as the task printed them, and says why when
    /// there is none.
    #[test]
    fn the_log_of_a_run_is_what_the_task_printed() {
        let log = "status 200\n{\"id\":\"x\",\"starts\":1}\n  indented\ttab\n\u{1b}[31mred";
        let mut result = tenir_keeper::run::RunResult::missing("growth/echo", "x", String::new());
        result.log_tail = log.into();
        let runs: Vec<RunSummary> = serde_json::from_value(json!([
            { "job": "echo-1", "started": null, "state": "succeeded", "result": result },
            { "job": "echo-2", "started": null, "state": "running", "result": null },
        ]))
        .unwrap();
        let printed = log_of("growth/echo", &runs, "echo-1").unwrap();
        assert_eq!(printed, log);
        assert_eq!(for_terminal(&printed), log.replace('\u{1b}', "^["));
        let why = |run| log_of("growth/echo", &runs, run).unwrap_err().to_string();
        assert_eq!(
            why("echo-2"),
            "echo-2 is running, and its log comes once it has ended"
        );
        assert!(why("echo-3").starts_with("growth/echo has no run echo-3 of its own"));
    }

    /// `--json` carries the same: the workload's own runs and its proof.
    #[test]
    fn the_json_holds_its_own_runs_and_its_proof() {
        let shown = as_json(
            "growth/echo",
            json!([]),
            Some(serde_json::to_value(proof(true)).unwrap()),
        );
        assert_eq!(shown["workload"], "growth/echo");
        assert_eq!(shown["runs"], json!([]));
        assert_eq!(
            shown["proof"]["scenarios"][0]["runs"][0]["run"],
            "20261130t092858-a1b2"
        );
        assert!(as_json("growth/echo", json!([]), None)["proof"].is_null());
    }
}
