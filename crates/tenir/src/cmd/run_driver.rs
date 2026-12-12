// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir run-driver`: one run of a workload, inside its Job in the team's
//! runs namespace. It needs AX and the worker pool's log, not the keeper.
//! The result goes onto the Job as `tenir.dev/result` and to standard
//! output; the exit status is 0 only when the agent's command exited with 0,
//! and the scenario's command check, when there is one, too.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, anyhow};
use tenir_ax::Ax;
use tenir_cluster::{Reader, Scope, Writer};
use tenir_keeper::checks::scenario::{CommandCheck, Router};
use tenir_keeper::run::{
    AfterExit, Outcome, PoolLogs, Ran, Run, RunResult, TaskTemplate, drive_with, run_id,
};
use tenir_packs::Index;

#[derive(Debug, clap::Args)]
pub struct RunDriver {
    /// The task's template, a JSON file that the workload's rendering writes.
    #[arg(long, value_name = "FILE", required_unless_present = "task_json")]
    pub task: Option<PathBuf>,
    /// The task's template itself, as a trial passes it.
    #[arg(long, env = "TENIR_TASK_JSON", conflicts_with = "task")]
    pub task_json: Option<String>,
    /// The workload, as <team>/<name>.
    #[arg(long)]
    pub workload: String,
    /// The workload's time limit, such as 1800, 30m or 2h.
    #[arg(long, value_parser = duration)]
    pub deadline: Duration,
    /// AX's address.
    #[arg(long, default_value = "http://ax-server.ax-system.svc:8080")]
    pub ax: String,
    /// The worker pool whose log holds the task's lines, as the worker-pool
    /// pack names it.
    #[arg(long, default_value = "tenir-workers")]
    pub pool_namespace: String,
    #[arg(long, default_value = "tenir-workers")]
    pub pool: String,
    /// The scenario this run is for.
    #[arg(long)]
    pub scenario: Option<String>,
    /// What follows the workload's name and `--` in the actor of a run that
    /// is not the workload's own, before the run's id: a trial's `t<number>`.
    #[arg(long)]
    pub actor_suffix: Option<String>,
    /// The run's id. Without it, one from the time.
    #[arg(long)]
    pub run: Option<String>,
    /// The Job to write the result onto, from the downward API.
    #[arg(long, env = "TENIR_JOB_NAME")]
    pub job: Option<String>,
    #[arg(long, env = "TENIR_JOB_NAMESPACE")]
    pub job_namespace: Option<String>,
    /// A scenario's command check, as a JSON list: it runs in the sandbox
    /// through Agent Substrate's router once the agent has exited, with this
    /// pod's certificate, so only an identity the router allows can run it.
    /// The task's template needs `debug: true`.
    #[arg(long, value_name = "JSON")]
    pub check_command_json: Option<String>,
    /// Agent Substrate's namespace, where its router runs.
    #[arg(long, default_value = "ate-system")]
    pub substrate_namespace: String,
}

/// Seconds, or a number with `s`, `m` or `h`.
fn duration(text: &str) -> Result<Duration, String> {
    let (number, unit) = match text.find(|c: char| !c.is_ascii_digit()) {
        Some(at) => text.split_at(at),
        None => (text, "s"),
    };
    let number: u64 = number
        .parse()
        .map_err(|_| format!("{text:?} is not a duration such as 1800, 30m or 2h"))?;
    let seconds = match unit {
        "s" => number,
        "m" => number * 60,
        "h" => number * 3600,
        _ => {
            return Err(format!(
                "{text:?} is not a duration such as 1800, 30m or 2h"
            ));
        }
    };
    Ok(Duration::from_secs(seconds))
}

pub fn run(args: &RunDriver) -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let (result, published, checked, check) = runtime.block_on(async {
        let (result, checked, check) = outcome(args).await;
        let published = tenir_keeper::matters::filtered(serde_json::to_value(&result)?);
        // The result goes onto the Job on every way out, so that the keeper
        // judges a run that could not start as a failed run.
        if let (Some(job), Some(namespace)) = (&args.job, &args.job_namespace) {
            let writer = Writer::in_cluster(Scope::tenir())
                .await
                .context("the cluster")?;
            writer
                .write_result(namespace, job, &published)
                .await
                .with_context(|| format!("writing the result onto Job {namespace}/{job}"))?;
        }
        anyhow::Ok((result, published, checked, check))
    })?;
    println!("{published}");
    let checked_ok = match &checked {
        None => check.is_none(),
        Some(Ok(ran)) => {
            println!(
                "{}",
                tenir_keeper::matters::filtered(
                    serde_json::json!({ "check": { "exitCode": ran.exit_code, "stdout": ran.stdout, "stderr": ran.stderr } })
                )
            );
            ran.exit_code == 0
        }
        Some(Err(e)) => {
            println!(
                "{}",
                tenir_keeper::matters::filtered(serde_json::json!({ "check": { "error": e } }))
            );
            false
        }
    };
    Ok(
        if result.outcome == Outcome::Exited
            && result.exit_code == Some(0)
            && (check.is_none() || checked_ok)
        {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        },
    )
}

/// The run's result, whichever way it ends: what kept the run from starting
/// is in its detail. With it, what the scenario's command check gave, and
/// the check itself.
async fn outcome(
    args: &RunDriver,
) -> (RunResult, Option<Result<Ran, String>>, Option<Vec<String>>) {
    let id = args
        .run
        .clone()
        .unwrap_or_else(|| run_id(jiff::Timestamp::now(), std::process::id()));
    let (spec, check) = match prepare(args, &id) {
        Ok(prepared) => prepared,
        Err(e) => {
            let mut result = RunResult::missing(&args.workload, &id, format!("{e:#}"));
            result.outcome = Outcome::NotStarted;
            return (result, None, None);
        }
    };
    match driven(args, &spec, check.as_deref()).await {
        Ok((result, checked)) => (result, checked, check),
        Err(e) => (RunResult::not_started(&spec, format!("{e:#}")), None, check),
    }
}

/// The run as its arguments describe it, and the scenario's command check.
fn prepare(args: &RunDriver, id: &str) -> anyhow::Result<(Run, Option<Vec<String>>)> {
    let (text, from) = match (&args.task_json, &args.task) {
        (Some(json), _) => (json.clone(), "TENIR_TASK_JSON".to_owned()),
        (None, Some(path)) => (
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?,
            path.display().to_string(),
        ),
        (None, None) => anyhow::bail!("--task or --task-json names the task's template"),
    };
    let template: TaskTemplate =
        serde_json::from_str(&text).with_context(|| format!("{from} is not a task template"))?;
    let packs = Index::builtin().map_err(|e| anyhow!("the packs: {e:?}"))?;
    let exit = packs
        .get("ax")
        .and_then(|pack| pack.exit_record.clone())
        .context("the AX pack names no exit record")?;
    let mut spec = Run::new(&args.workload, id, template, exit, args.deadline);
    spec.scenario.clone_from(&args.scenario);
    spec.suffix.clone_from(&args.actor_suffix);
    let check: Option<Vec<String>> = args
        .check_command_json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .context("--check-command-json is not a JSON list of strings")?;
    Ok((spec, check))
}

/// Drives the run, once AX and the worker pool's log are reached.
async fn driven(
    args: &RunDriver,
    spec: &Run,
    check: Option<&[String]>,
) -> anyhow::Result<(RunResult, Option<Result<Ran, String>>)> {
    let router = Router::in_cluster(&args.substrate_namespace);
    let ax = Ax::connect(&args.ax)
        .await
        .with_context(|| format!("reaching AX at {}", args.ax))?;
    let reader = Reader::in_cluster().context("the cluster")?;
    let logs = PoolLogs {
        client: reader.read_only_client(),
        namespace: args.pool_namespace.clone(),
        pool: args.pool.clone(),
    };
    let after = check.map(|argv| CommandCheck {
        router: &router,
        argv,
        timeout: Duration::from_secs(120),
    });
    Ok(drive_with(
        &ax,
        &logs,
        spec,
        after.as_ref().map(|a| a as &dyn AfterExit),
    )
    .await)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(task_json: &str, ax: &str) -> RunDriver {
        RunDriver {
            task: None,
            task_json: Some(task_json.into()),
            workload: "growth/notes".into(),
            deadline: Duration::from_secs(60),
            ax: ax.into(),
            pool_namespace: "tenir-workers".into(),
            pool: "tenir-workers".into(),
            scenario: None,
            actor_suffix: None,
            run: Some("20261121t070003-7f3a".into()),
            job: None,
            job_namespace: None,
            check_command_json: None,
            substrate_namespace: "ate-system".into(),
        }
    }

    fn outcome_of(args: &RunDriver) -> RunResult {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(outcome(args))
            .0
    }

    /// A run that cannot start still has a result to write, which says why.
    #[test]
    fn every_way_out_gives_a_result() {
        let template = format!(
            r#"{{"atespace":"growth","name":"release-notes","image":"ghcr.io/acme/agents/notes@sha256:{}","command":["/agent"],"env":{{}},"gateway":"release-notes-1a2b","cpu":"1","memory":"1Gi"}}"#,
            "d".repeat(64)
        );
        // AX cannot be reached.
        let result = outcome_of(&args(&template, "http://127.0.0.1:1"));
        assert_eq!(result.outcome, Outcome::NotStarted);
        assert_eq!(result.run, "20261121t070003-7f3a");
        assert!(
            result
                .detail
                .as_deref()
                .is_some_and(|d| d.contains("reaching AX at http://127.0.0.1:1")),
            "{result:?}"
        );
        assert_eq!(result.memory_limit.as_deref(), Some("1Gi"));
        // The template does not read.
        let result = outcome_of(&args("{}", "http://127.0.0.1:1"));
        assert_eq!(result.outcome, Outcome::NotStarted);
        assert!(
            result
                .detail
                .as_deref()
                .is_some_and(|d| d.contains("is not a task template")),
            "{result:?}"
        );
    }

    #[test]
    fn durations_in_seconds_minutes_and_hours() {
        assert_eq!(duration("1800"), Ok(Duration::from_secs(1800)));
        assert_eq!(duration("30m"), Ok(Duration::from_secs(1800)));
        assert_eq!(duration("2h"), Ok(Duration::from_secs(7200)));
        assert!(duration("2d").is_err());
        assert!(duration("m").is_err());
    }
}
