// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The run driver: one run of a workload, as a Job in the team's runs
//! namespace. It creates the AX task from the workload's template under a
//! name of its own, resumes it, waits until it is ready, and follows the
//! worker pool's log to the runner's exit record. Then it deletes the task,
//! waits for the actor's `final` usage record, and gives the result that it writes onto its own Job.
//!
//! The exit code comes from the task's own log, which the agent can also
//! write to, and the result says so. The task is always deleted, and a run
//! stops at its deadline. Tasks that earlier runs of the same workload left
//! behind are deleted first, so runs of one workload must not overlap.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use k8s_openapi::api::core::v1::Pod;
use kube::api::{Api, ListParams, LogParams};
use serde::{Deserialize, Serialize};
use tenir_ax::{AxApi, Task, TaskRef, TaskState};
use tenir_packs::model::ExitRecord;
use tenir_record::Name;
use tenir_record::actor;
pub use tenir_substrate::guest::Ran;
use tenir_substrate::{
    ActorRef, ExitLines, ExitSpec, LogLine, actor_lines, exit_lines, output, output_lines, usage,
};
use tokio::time::Instant;

/// Where a run's exit code comes from.
pub const EXIT_CODE_FROM: &str = "the task's own log, which the agent can also write to";
/// How much of the end of the task's log a result keeps.
const TAIL_LINES: usize = 20;
const TAIL_BYTES: usize = 4096;
/// What stands for the start of a line that the tail cuts.
const CUT: &str = "…";

pub use tenir_packs::render::TaskTemplate;

/// What a run's id follows in its task's name: two hyphens. AX names the
/// actor after the task, and the actor token that egress mints for it has the
/// subject `actor/<team>/<task>`. The door tells the calling workload by the
/// text before the last `--` (`tenir_record::actor`), so a task's own name may
/// hold one: `nightly--x` runs as `nightly--x--<run id>`.
const SEPARATOR: &str = tenir_record::actor::SEPARATOR;

/// What runs that started before the door wrote [`SEPARATOR`] have between
/// the workload's name and the run's id: one hyphen. Their drivers and the
/// keeper's sweep still know them.
const LEGACY_SEPARATOR: &str = "-";

/// A run's task name, which AX also gives to its actor: the workload's name,
/// two hyphens and the run's id. When that is longer than 63, the most a
/// Kubernetes name holds (a workload's name of 42 characters, the most it may
/// have, and a run's id of 20 make 64), the name has the one hyphen it has on
/// `main`: it holds no `--` that Tenir put there, so the door reads an actor
/// that belongs to no workload, and the task runs as it does today.
pub fn task_name(workload: &str, run: &str) -> String {
    actor::name(workload, run).unwrap_or_else(|| format!("{workload}{LEGACY_SEPARATOR}{run}"))
}

/// The names a run's task and actor can carry, the current one first: the
/// legacy one is for a run that started before the double hyphen.
/// The two are one for a name that does not fit with `--`.
pub fn task_names(workload: &str, run: &str) -> Vec<String> {
    let mut names = vec![task_name(workload, run)];
    let legacy = format!("{workload}{LEGACY_SEPARATOR}{run}");
    if !names.contains(&legacy) {
        names.push(legacy);
    }
    names
}

/// A run's task, from the template: its name is the template's, two hyphens
/// and the run's id.
pub fn task(template: &TaskTemplate, run: &str) -> Task {
    Task {
        atespace: template.atespace.clone(),
        name: task_name(&template.name, run),
        image: template.image.clone(),
        commands: template.command.clone(),
        env: template
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .chain(
                template
                    .goal
                    .iter()
                    .map(|g| (GOAL_ENV.to_owned(), g.clone())),
            )
            .collect(),
        workspace: template.workspace.clone(),
        gateway: template.gateway.clone(),
        debug: template.debug,
        goal: template.goal.clone(),
        cpu: template.cpu.clone(),
        memory: template.memory.clone(),
    }
}

/// Where a task's command finds its goal, besides AX's `spec.goal`, which
/// reaches only the runner.
pub const GOAL_ENV: &str = "TENIR_GOAL";

/// Whether `name` is the task of another run from the template.
fn is_other_run(template: &TaskTemplate, name: &str, run: &str) -> bool {
    run_of(&template.name, name).is_some_and(|id| id != run)
}

/// The name of the actor of a run that is not the workload's own, a
/// scenario's or a trial's, up to its id: `<workload>--<suffix>`, with the
/// workload's name whole. When that and the run's id do not fit the 63 of a
/// Kubernetes name, the name is not cut under its `--`: the workload's name is
/// cut and its hyphens run together, so that no `--` is left and the door
/// reads an actor that belongs to no workload and refuses it.
fn actor_stem(workload: &str, suffix: &str) -> String {
    if let Some(whole) = actor::name(
        workload,
        &format!("{suffix}-{}", "0".repeat(actor::RUN_ID_LEN)),
    ) {
        return whole[..whole.len() - 1 - actor::RUN_ID_LEN].to_owned();
    }
    let room = Name::MAX - 1 - actor::RUN_ID_LEN - 1 - suffix.len();
    let mut cut = workload[..workload.len().min(room)].to_owned();
    while cut.contains(SEPARATOR) {
        cut = cut.replace(SEPARATOR, "-");
    }
    format!("{}-{suffix}", cut.trim_matches('-'))
}

/// Whether `name` is the task of a run from the template named `template`,
/// under the current name or the legacy one.
pub fn is_run_task(template: &str, name: &str) -> bool {
    run_of(template, name).is_some()
}

/// The run id that ends `name`, when `name` is the template's name, a
/// separator and a run id. Neither separator makes the other ambiguous: the
/// id has a fixed length, and a name does not end in a hyphen. The current
/// name is read as the door reads it, the workload being the text before the
/// last `--`; the legacy one, written before, by its prefix.
fn run_of<'a>(template: &str, name: &'a str) -> Option<&'a str> {
    if let Some((workload, id)) = actor::split(name)
        && workload == template
        && is_run_id(id)
    {
        return Some(id);
    }
    let rest = name.strip_prefix(template)?;
    rest.strip_prefix(LEGACY_SEPARATOR)
        .filter(|id| is_run_id(id))
}

/// Whether a name's end is a run's id, so that another template whose name
/// starts with this one's, such as a scenario's, is not taken for an
/// earlier run. The record holds the shape, which the session driver reads
/// too.
fn is_run_id(id: &str) -> bool {
    actor::is_run_id(id)
}

/// A run's id: its start time and four hexadecimal digits, as
/// `20261120t070003-7f3a`, which is also valid in a task's name.
pub fn run_id(now: jiff::Timestamp, salt: u32) -> String {
    let time = now.strftime("%Y%m%dt%H%M%S");
    format!(
        "{time}-{:04x}",
        (now.subsec_nanosecond().unsigned_abs() ^ salt) & 0xffff
    )
}

/// The worker pool's log: every worker's lines since a time, each after the
/// kubelet's time of it.
pub trait WorkerLogs {
    fn read(&self, since: Duration) -> impl Future<Output = Result<String, String>> + Send;
}

/// The logs of a worker pool's pods, read with `list pods` and `get pods/log`.
#[derive(Clone)]
pub struct PoolLogs {
    pub client: kube::Client,
    pub namespace: String,
    pub pool: String,
}

impl WorkerLogs for PoolLogs {
    async fn read(&self, since: Duration) -> Result<String, String> {
        let pods: Api<Pod> = Api::namespaced(self.client.clone(), &self.namespace);
        let selector = ListParams::default().labels(&format!("ate.dev/worker-pool={}", self.pool));
        let params = LogParams {
            since_seconds: Some(i64::try_from(since.as_secs()).unwrap_or(i64::MAX).max(1)),
            // The kubelet's time of each line: a line of JSON can have a
            // `time` of the task's own in place of the worker's.
            timestamps: true,
            ..LogParams::default()
        };
        // A worker whose log cannot be read is skipped: one bad pod does not
        // lose every run's log. Only when none can be read is it an error.
        let mut text = String::new();
        let mut failed = None;
        let mut read = 0;
        for pod in pods.list(&selector).await.map_err(|e| e.to_string())?.items {
            let Some(name) = pod.metadata.name else {
                continue;
            };
            match pods.logs(&name, &params).await {
                Ok(log) => {
                    read += 1;
                    text.push_str(&log);
                    text.push('\n');
                }
                Err(e) => failed = Some(format!("{name}: {e}")),
            }
        }
        match failed {
            Some(e) if read == 0 => Err(e),
            _ => Ok(text),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Run {
    /// The workload, as `<team>/<name>`.
    pub workload: String,
    pub id: String,
    pub template: TaskTemplate,
    /// The AX pack's exit record at this release's pin.
    pub exit: ExitRecord,
    /// The workload's time limit.
    pub deadline: Duration,
    pub poll: Duration,
    /// How long to wait for the `final` usage record after the delete.
    pub settle: Duration,
    /// How many failed reads of the log in a row mean that it is lost.
    pub lost_after: u32,
    /// How long a task that works may go without one line in a log that can
    /// be read: past it, the log is lost. A worker writes an actor's first
    /// line as it starts it, before the task works.
    pub silent_after: Duration,
    /// The scenario this run is for, when it is one.
    pub scenario: Option<String>,
    /// For a run that is not the workload's own, a scenario's or a trial's:
    /// what follows the workload's name and `--` in its actor's name, before
    /// the run's id, such as `s1f2e3d` or `t214`. Without it, the actor is
    /// named `<workload>--<run id>`.
    pub suffix: Option<String>,
    /// The time of day, against which the worker's log lines are measured.
    pub now: fn() -> jiff::Timestamp,
}

impl Run {
    pub fn new(
        workload: &str,
        id: &str,
        template: TaskTemplate,
        exit: ExitRecord,
        deadline: Duration,
    ) -> Self {
        Self {
            workload: workload.to_owned(),
            id: id.to_owned(),
            template,
            exit,
            deadline,
            poll: Duration::from_secs(2),
            settle: Duration::from_secs(30),
            lost_after: 10,
            silent_after: Duration::from_secs(120),
            scenario: None,
            suffix: None,
            now: jiff::Timestamp::now,
        }
    }

    /// The workload's name, without its team.
    fn workload_name(&self) -> &str {
        self.workload.rsplit('/').next().unwrap_or(&self.workload)
    }

    /// The name of the run's task, which AX also gives to its actor:
    /// `<workload>--<run id>`, or `<workload>--<suffix>-<run id>` for a
    /// scenario's or a trial's run. Every one is `<workload>--<suffix>`, the
    /// workload's name whole (`tenir_record::actor`).
    pub fn task_name(&self) -> String {
        match &self.suffix {
            None => task_name(&self.template.name, &self.id),
            Some(suffix) => format!("{}-{}", actor_stem(self.workload_name(), suffix), self.id),
        }
    }

    /// Whether `name` is the task of another run of the same family: the
    /// workload's own, or the scenario's or trial's, under the current name or
    /// the legacy one.
    fn is_other_run(&self, name: &str) -> bool {
        is_other_run(&self.template, name, &self.id)
            || self.suffix.as_ref().is_some_and(|suffix| {
                name.strip_prefix(&actor_stem(self.workload_name(), suffix))
                    .and_then(|rest| rest.strip_prefix('-'))
                    .is_some_and(|id| is_run_id(id) && id != self.id)
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    /// The runner's exit record was read.
    Exited,
    /// The deadline came first.
    Deadline,
    /// The worker pool's log could not be read, or held no line of the task.
    LogLost,
    /// AX ended the task before the command's exit was read.
    Ended,
    /// The task was not created or not resumed.
    NotStarted,
    /// The run's Job finished without a result that can be read: its run
    /// driver stopped before it wrote one, or was killed.
    NoResult,
}

/// The result of a run, which the run driver writes onto its Job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunResult {
    pub workload: String,
    pub run: String,
    pub outcome: Outcome,
    pub exit_code: Option<i32>,
    /// Where the exit code comes from: [`EXIT_CODE_FROM`].
    pub exit_code_from: String,
    /// From the resume to the command's start in its sandbox.
    pub ready_after_seconds: Option<f64>,
    /// From the command's start to its exit, by the runner's lines.
    pub ran_for_seconds: Option<f64>,
    pub cpu_seconds: f64,
    pub peak_memory_bytes: u64,
    /// Whether the actor's `final` usage record was read, so that the
    /// figures are complete.
    pub usage_complete: bool,
    /// Hosts the egress gateway refused. The run driver cannot read the
    /// gateway's log, so it leaves this empty for the run checks.
    pub refused_hosts: Vec<String>,
    pub scenario: Option<String>,
    pub log_tail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The memory limit the run's task had, as its template gave it. A
    /// result written before it was kept has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit: Option<String>,
    /// Every line the agent wrote between the runner's start and exit
    /// lines, and none of the runner's: what a scenario's output check
    /// reads. Only the run's own driver has it; a result written onto a Job
    /// keeps the tail alone.
    #[serde(skip)]
    pub output: String,
}

impl RunResult {
    /// The result of a run whose Job finished without one: `job` names the
    /// Job, and `why` says how it ended.
    pub fn missing(workload: &str, job: &str, why: String) -> Self {
        Self {
            workload: workload.to_owned(),
            run: job.to_owned(),
            outcome: Outcome::NoResult,
            exit_code: None,
            exit_code_from: EXIT_CODE_FROM.to_owned(),
            ready_after_seconds: None,
            ran_for_seconds: None,
            cpu_seconds: 0.0,
            peak_memory_bytes: 0,
            usage_complete: false,
            refused_hosts: Vec::new(),
            scenario: None,
            log_tail: String::new(),
            detail: Some(why),
            memory_limit: None,
            output: String::new(),
        }
    }

    /// The result of a run whose driver could not drive it at all, such as
    /// one that did not reach AX: `why` says what failed.
    pub fn not_started(run: &Run, why: String) -> Self {
        let mut result = Self::new(run);
        result.note(why);
        result
    }

    fn new(run: &Run) -> Self {
        Self {
            workload: run.workload.clone(),
            run: run.id.clone(),
            outcome: Outcome::NotStarted,
            exit_code: None,
            exit_code_from: EXIT_CODE_FROM.to_owned(),
            ready_after_seconds: None,
            ran_for_seconds: None,
            cpu_seconds: 0.0,
            peak_memory_bytes: 0,
            usage_complete: false,
            refused_hosts: Vec::new(),
            scenario: run.scenario.clone(),
            log_tail: String::new(),
            detail: None,
            memory_limit: run.template.memory.clone(),
            output: String::new(),
        }
    }

    fn note(&mut self, text: String) {
        self.detail = Some(match self.detail.take() {
            Some(earlier) => format!("{earlier}; {text}"),
            None => text,
        });
    }
}

/// What runs in a task after its command exits and before the task is
/// deleted: a scenario's command check.
pub trait AfterExit: Send + Sync {
    fn run<'a>(
        &'a self,
        atespace: &'a str,
        actor: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Ran, String>> + Send + 'a>>;
}

/// Runs the workload's task once.
pub async fn drive(ax: &impl AxApi, logs: &impl WorkerLogs, run: &Run) -> RunResult {
    drive_with(ax, logs, run, None).await.0
}

/// Runs the workload's task once, and `after` in it once its command has
/// exited.
pub async fn drive_with(
    ax: &impl AxApi,
    logs: &impl WorkerLogs,
    run: &Run,
    after: Option<&dyn AfterExit>,
) -> (RunResult, Option<Result<Ran, String>>) {
    let began = Instant::now();
    let mut result = RunResult::new(run);
    let atespace = &run.template.atespace;
    match ax.list_tasks(atespace).await {
        Ok(names) => {
            for name in names.into_iter().filter(|n| run.is_other_run(n)) {
                if let Err(e) = ax
                    .delete_task(&TaskRef {
                        atespace: atespace.clone(),
                        name: name.clone(),
                    })
                    .await
                {
                    result.note(format!("deleting {name}, left by an earlier run: {e}"));
                }
            }
        }
        Err(e) => result.note(format!("listing the tasks earlier runs left: {e}")),
    }

    let mut spec = task(&run.template, &run.id);
    spec.name = run.task_name();
    let task = match ax.create_task(&spec).await {
        Ok(task) => task,
        Err(e) => {
            result.note(format!("creating the task: {e}"));
            return (result, None);
        }
    };
    let actor = follow(ax, logs, run, &task, began, &mut result).await;
    let mut checked = None;
    if let Some(after) = after
        && result.outcome == Outcome::Exited
    {
        checked = Some(match ax.task(&task).await {
            Ok(status) => after.run(&task.atespace, &status.actor).await,
            Err(e) => Err(format!("reading the task: {e}")),
        });
    }
    if let Err(e) = ax.delete_task(&task).await {
        result.note(format!("deleting the task: {e}"));
    }
    if let Some(actor) = actor {
        let settle = Instant::now();
        loop {
            if let Ok(text) = read_log(logs, began).await {
                let used = usage(&text, &actor);
                result.cpu_seconds = used.cpu_seconds;
                result.peak_memory_bytes = used.peak_memory_bytes;
                result.usage_complete = used.complete;
                if used.complete {
                    break;
                }
            }
            if settle.elapsed() >= run.settle {
                break;
            }
            tokio::time::sleep(run.poll).await;
        }
    }
    (result, checked)
}

/// How long one reading of the worker pool's log may take.
const READ_LIMIT: Duration = Duration::from_secs(60);

/// The worker pool's log since a minute before `began`.
async fn read_log(logs: &impl WorkerLogs, began: Instant) -> Result<String, String> {
    let since = began.elapsed() + Duration::from_secs(60);
    tokio::time::timeout(READ_LIMIT, logs.read(since))
        .await
        .unwrap_or_else(|_| Err(format!("no answer within {}s", READ_LIMIT.as_secs())))
}

/// Resumes the task and follows it to its exit, its end or the deadline,
/// and gives its actor once it was ready.
async fn follow(
    ax: &impl AxApi,
    logs: &impl WorkerLogs,
    run: &Run,
    task: &TaskRef,
    began: Instant,
    result: &mut RunResult,
) -> Option<ActorRef> {
    if let Err(e) = ax.resume_task(task).await {
        result.note(format!("resuming the task: {e}"));
        return None;
    }
    let resumed = (run.now)();
    let spec = ExitSpec {
        started: &run.exit.started,
        succeeded: &run.exit.succeeded,
        failed: &run.exit.failed,
    };
    let mut actor: Option<ActorRef> = None;
    let mut lost = 0;
    let mut silent: Option<Instant> = None;
    // Every line read so far: a log that rotates between reads keeps the
    // runner's start record, and the agent's output, here.
    let mut kept: Vec<LogLine> = Vec::new();
    // Each line by its time, actor and text, and by its place among the lines
    // of one read that share all three: no line the agent prints twice is lost.
    let mut seen: BTreeSet<(String, String, String, usize)> = BTreeSet::new();
    loop {
        if began.elapsed() >= run.deadline {
            result.outcome = Outcome::Deadline;
            result.note(format!(
                "the deadline of {}s came first",
                run.deadline.as_secs()
            ));
            break;
        }
        match ax.task(task).await {
            Ok(status) if status.state.is_final() => {
                result.outcome = Outcome::Ended;
                result.note(format!("AX ended the task: {}", ended(&status.state)));
                break;
            }
            Ok(status)
                if actor.is_none()
                    && status.state == TaskState::Working
                    && !status.template.is_empty() =>
            {
                actor = Some(ActorRef {
                    atespace: task.atespace.clone(),
                    template: status.template,
                    uid: status.actor_uid,
                });
            }
            Ok(_) => {}
            Err(e) => result.note(format!("reading the task: {e}")),
        }
        if let Some(actor) = &actor {
            match read_log(logs, began).await {
                Ok(text) => {
                    lost = 0;
                    let mut alike: BTreeMap<(String, String, String), usize> = BTreeMap::new();
                    for line in actor_lines(&text, actor) {
                        let key = (line.time.clone(), line.actor.clone(), line.message.clone());
                        let nth = alike.entry(key.clone()).or_default();
                        *nth += 1;
                        if seen.insert((key.0, key.1, key.2, *nth)) {
                            kept.push(line);
                        }
                    }
                    kept.sort_by(|a, b| a.time.cmp(&b.time));
                    let lines = &kept;
                    let start = lines
                        .iter()
                        .position(|l| l.message.contains(&format!("msg=\"{}\"", spec.started)));
                    if let Some(start) = start {
                        result.ready_after_seconds = since(resumed, &lines[start]);
                    }
                    if let Some((own, found)) = first_exit(lines, &spec) {
                        result.outcome = Outcome::Exited;
                        result.exit_code = Some(found.exit.code);
                        result.ready_after_seconds = since(resumed, &own[found.started]);
                        result.ran_for_seconds = between(&own[found.started], &own[found.ended]);
                        // The agent's lines can come before the runner's
                        // record that the command started: the tail is read
                        // as the output is, then the exit record.
                        result.log_tail =
                            tail(output_lines(&own[..found.ended]).chain([&own[found.ended]]));
                        result.output = output(&own, &found);
                        return Some(actor.clone());
                    }
                    if kept.is_empty()
                        && silent.get_or_insert_with(Instant::now).elapsed() >= run.silent_after
                    {
                        result.outcome = Outcome::LogLost;
                        result.note(format!(
                            "the worker pool's log can be read, and {}s after the task began to work it holds no line of it, so its exit cannot be read",
                            run.silent_after.as_secs()
                        ));
                        break;
                    }
                }
                Err(e) => {
                    lost += 1;
                    if lost >= run.lost_after {
                        result.outcome = Outcome::LogLost;
                        result.note(format!(
                            "the worker pool's log could not be read {lost} times in a row: {e}"
                        ));
                        break;
                    }
                }
            }
        }
        tokio::time::sleep(run.poll).await;
    }
    result.log_tail = tail(output_lines(&kept));
    actor
}

/// The exit that one of the template's actors recorded first, with that
/// actor's lines. AX can run a task's command in the actor it suspends when
/// it creates the task, and start it again in the actor it resumes, so each
/// actor's lines are read on their own.
fn first_exit(lines: &[LogLine], spec: &ExitSpec<'_>) -> Option<(Vec<LogLine>, ExitLines)> {
    let mut actors: Vec<&str> = lines.iter().map(|l| l.actor.as_str()).collect();
    actors.sort_unstable();
    actors.dedup();
    let mut first: Option<(Vec<LogLine>, ExitLines)> = None;
    for actor in actors {
        let own: Vec<LogLine> = lines.iter().filter(|l| l.actor == actor).cloned().collect();
        let Some(found) = exit_lines(&own, spec) else {
            continue;
        };
        let earlier = first
            .as_ref()
            .is_none_or(|(group, best)| own[found.ended].time < group[best.ended].time);
        if earlier {
            first = Some((own, found));
        }
    }
    first
}

fn ended(state: &TaskState) -> String {
    match state {
        TaskState::Succeeded { exit_code, .. } => format!("succeeded with {exit_code}"),
        TaskState::Failed { exit_code, detail } => format!("failed with {exit_code}: {detail}"),
        TaskState::Cancelled => "cancelled".to_owned(),
        other => format!("{other:?}"),
    }
}

/// Seconds between two lines of the worker's log, by their times.
fn between(from: &LogLine, to: &LogLine) -> Option<f64> {
    let from: jiff::Timestamp = from.time.parse().ok()?;
    let to: jiff::Timestamp = to.time.parse().ok()?;
    Some(to.duration_since(from).as_secs_f64())
}

/// Seconds from `then` to a line of the worker's log, never negative.
fn since(then: jiff::Timestamp, to: &LogLine) -> Option<f64> {
    let to: jiff::Timestamp = to.time.parse().ok()?;
    Some(to.duration_since(then).as_secs_f64().max(0.0))
}

/// The last lines of the task's log, at most [`TAIL_BYTES`]. A line that is
/// cut starts with `…`, so that nobody takes its end for the whole line.
fn tail<'a>(lines: impl IntoIterator<Item = &'a LogLine>) -> String {
    let text = lines
        .into_iter()
        .map(|l| l.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let text = tenir_secrets::filter(&text).text;
    let mut tail: Vec<&str> = text.rsplit('\n').take(TAIL_LINES).collect();
    tail.reverse();
    let text = tail.join("\n");
    if text.len() <= TAIL_BYTES {
        return text;
    }
    let mut start = text.len() - TAIL_BYTES;
    if text.as_bytes()[start - 1] == b'\n' {
        return text[start..].to_owned();
    }
    start += CUT.len();
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("{CUT}{}", &text[start..])
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::Mutex;

    use tenir_ax::{Error, Gateway, TaskStatus, Workspace};

    use super::*;

    const UID: &str = "37f96da5-1835-4c8e-9651-f7f728941ae0";
    const TEMPLATE: &str = "release-notes-1a2b-20261120t070003-7f3a-tmpl-0a312e49";

    fn template() -> TaskTemplate {
        TaskTemplate {
            atespace: "growth".into(),
            name: "release-notes-1a2b".into(),
            image: "ghcr.io/acme/tenir/agent:wrap-1-2@sha256:3".into(),
            command: vec!["/agent".into()],
            env: BTreeMap::new(),
            workspace: None,
            gateway: Some("release-notes-1a2b".into()),
            debug: false,
            goal: None,
            cpu: Some("1".into()),
            memory: Some("1Gi".into()),
        }
    }

    fn exit() -> ExitRecord {
        ExitRecord {
            started: "started task command".into(),
            succeeded: "task command completed successfully".into(),
            failed: "task command exited with error".into(),
        }
    }

    fn run(deadline: u64) -> Run {
        let mut run = Run::new(
            "growth/release-notes",
            "20261120t070003-7f3a",
            template(),
            exit(),
            Duration::from_secs(deadline),
        );
        run.now = || "2026-11-20T07:00:09Z".parse().unwrap();
        run
    }

    /// A line of the actor's own container, as the worker's log labels it.
    /// The worker's record of a line of text. Its clock counts nanoseconds,
    /// so its time is one after the round time given.
    fn line(message: &str, time: &str) -> String {
        let time: jiff::Timestamp = time.parse().unwrap();
        let time = time + Duration::from_nanos(1);
        serde_json::json!({
            "labels": { "ate.actor.container.name": "guest", "ate.actor.uid": UID,
                "ate.atespace": "growth", "ate.template.name": TEMPLATE },
            "message": message, "time": format!("{time:.9}"),
        })
        .to_string()
    }

    fn usage_record(kind: &str, cpu: f64, peak: u64) -> String {
        serde_json::json!({
            "time": "2026-11-20T07:03:30Z", "level": "INFO", "msg": "Actor usage sampled",
            "ate.atespace": "growth", "ate.actor.uid": UID, "ate.template.name": TEMPLATE,
            "ate.stats.kind": kind, "ate.actor.epoch": 1, "ate.stats.cpu.time": cpu,
            "ate.stats.memory.peak": peak,
        })
        .to_string()
    }

    fn started() -> String {
        line(
            r#"time=2026-11-20T07:00:10.000Z level=INFO msg="started task command" pid=9 command="[/agent]""#,
            "2026-11-20T07:00:10.000000000Z",
        )
    }

    struct FakeAx {
        tasks: Mutex<Vec<String>>,
        /// The states `task` gives, one per call; the last repeats.
        states: Mutex<VecDeque<TaskState>>,
        deleted: Mutex<Vec<String>>,
    }

    impl FakeAx {
        fn new(existing: &[&str], states: Vec<TaskState>) -> Self {
            Self {
                tasks: Mutex::new(existing.iter().map(|s| (*s).to_owned()).collect()),
                states: Mutex::new(states.into()),
                deleted: Mutex::new(Vec::new()),
            }
        }
    }

    impl AxApi for FakeAx {
        async fn ensure_gateway(&self, _: &Gateway) -> Result<(), Error> {
            Ok(())
        }
        async fn ensure_workspace(&self, _: &Workspace) -> Result<(), Error> {
            Ok(())
        }
        async fn gateway(&self, _: &str, _: &str) -> Result<Option<Gateway>, Error> {
            Ok(None)
        }
        async fn list_gateways(&self, _: &str) -> Result<Vec<String>, Error> {
            Ok(Vec::new())
        }
        async fn list_workspaces(&self, _: &str) -> Result<Vec<String>, Error> {
            Ok(Vec::new())
        }
        async fn create_task(&self, task: &Task) -> Result<TaskRef, Error> {
            self.tasks.lock().unwrap().push(task.name.clone());
            Ok(TaskRef {
                atespace: task.atespace.clone(),
                name: task.name.clone(),
            })
        }
        async fn resume_task(&self, _: &TaskRef) -> Result<(), Error> {
            Ok(())
        }
        async fn task(&self, _: &TaskRef) -> Result<TaskStatus, Error> {
            let mut states = self.states.lock().unwrap();
            let state = if states.len() > 1 {
                states.pop_front().unwrap()
            } else {
                states.front().cloned().unwrap()
            };
            let ready = state == TaskState::Working;
            Ok(TaskStatus {
                state,
                actor: "actor".into(),
                actor_uid: if ready { UID.into() } else { String::new() },
                template: if ready {
                    TEMPLATE.into()
                } else {
                    String::new()
                },
                attempt: 1,
            })
        }
        async fn list_tasks(&self, _: &str) -> Result<Vec<String>, Error> {
            Ok(self.tasks.lock().unwrap().clone())
        }
        async fn delete_task(&self, task: &TaskRef) -> Result<(), Error> {
            self.tasks.lock().unwrap().retain(|t| t != &task.name);
            self.deleted.lock().unwrap().push(task.name.clone());
            Ok(())
        }
        async fn delete_workspace(&self, _: &str, _: &str) -> Result<(), Error> {
            Ok(())
        }
        async fn delete_gateway(&self, _: &str, _: &str) -> Result<(), Error> {
            Ok(())
        }
    }

    /// The log grows by one script entry per read, and stays as it is after
    /// the last. An entry of `None` is a failed read; as the last, it repeats.
    struct FakeLogs {
        script: Mutex<VecDeque<Option<Vec<String>>>>,
        log: Mutex<Vec<String>>,
    }

    impl FakeLogs {
        fn new(script: Vec<Option<Vec<String>>>) -> Self {
            Self {
                script: Mutex::new(script.into()),
                log: Mutex::new(Vec::new()),
            }
        }
    }

    impl WorkerLogs for FakeLogs {
        async fn read(&self, _: Duration) -> Result<String, String> {
            let next = {
                let mut script = self.script.lock().unwrap();
                if script.len() > 1 {
                    script.pop_front().unwrap()
                } else {
                    script
                        .front_mut()
                        .map_or(Some(Vec::new()), |last| last.as_mut().map(std::mem::take))
                }
            };
            let mut log = self.log.lock().unwrap();
            match next {
                Some(lines) => {
                    log.extend(lines);
                    Ok(log.join("\n"))
                }
                None => Err("the worker pod is gone".into()),
            }
        }
    }

    /// Gives each read only its own entry of the script, as a log that
    /// rotated between reads; the last repeats.
    struct RotatingLogs(Mutex<VecDeque<Vec<String>>>);

    impl WorkerLogs for RotatingLogs {
        async fn read(&self, _: Duration) -> Result<String, String> {
            let mut script = self.0.lock().unwrap();
            let lines = if script.len() > 1 {
                script.pop_front().unwrap()
            } else {
                script.front().cloned().unwrap_or_default()
            };
            Ok(lines.join("\n"))
        }
    }

    /// The runner's start line, once read, is kept: a log that rotated
    /// before the exit record still gives the run's exit.
    #[tokio::test(start_paused = true)]
    async fn a_rotated_log_keeps_the_start_record() {
        let ax = FakeAx::new(&[], vec![TaskState::Working]);
        let logs = RotatingLogs(Mutex::new(
            vec![
                vec![started(), line("writing the notes", "2026-11-20T07:00:11Z")],
                vec![
                    line("still writing", "2026-11-20T07:02:00Z"),
                    line(
                        r#"time=2026-11-20T07:03:22.500Z level=INFO msg="task command completed successfully" pid=9"#,
                        "2026-11-20T07:03:22.500000000Z",
                    ),
                ],
                vec![usage_record("final", 1.0, 1)],
            ]
            .into(),
        ));
        let result = drive(&ax, &logs, &run(1800)).await;
        assert_eq!(result.outcome, Outcome::Exited, "{result:?}");
        assert_eq!(result.exit_code, Some(0));
        assert!(
            result.output.contains("writing the notes"),
            "{}",
            result.output
        );
        assert!(result.output.contains("still writing"), "{}", result.output);
    }

    #[test]
    fn the_byte_limit_never_exposes_the_end_of_a_detectable_token() {
        let token = concat!("ghp_", "aB3dE5fG7hJ9kL2mN4pQ6rS8tU1vW3xY5zA7");
        let lines = [LogLine {
            actor: String::new(),
            container: String::new(),
            time: String::new(),
            message: format!("token={token} {} all done", "x".repeat(TAIL_BYTES - 30)),
        }];
        let published = tail(&lines);
        assert!(published.ends_with("all done"));
        assert!(!published.contains(&token[token.len() - 10..]));
    }

    /// A scenario's output check reads every line the agent wrote before
    /// the runner's exit line, and none of the runner's own.
    #[tokio::test(start_paused = true)]
    async fn an_output_check_reads_the_agent_s_whole_output() {
        use crate::checks::scenario::judge;
        use tenir_record::scenario::Check;
        let ax = FakeAx::new(&[], vec![TaskState::Working]);
        let mut lines = vec![started()];
        lines.extend((1..=100).map(|n| {
            line(
                &format!("line {n} of the notes"),
                &format!("2026-11-20T07:01:{:02}Z", n % 60),
            )
        }));
        lines.push(line(
            r#"time=2026-11-20T07:03:22.500Z level=INFO msg="task command completed successfully" pid=9"#,
            "2026-11-20T07:03:22.500000000Z",
        ));
        let logs = FakeLogs::new(vec![Some(lines), Some(vec![usage_record("final", 1.0, 1)])]);
        let result = drive(&ax, &logs, &run(1800)).await;
        assert_eq!(result.outcome, Outcome::Exited, "{result:?}");
        let check = |pattern: &str| judge(&Check::Output(pattern.into()), &result, None);
        let (first, evidence) = check("^line 1 of the notes$");
        assert!(first, "a match on line 1 of 100 passes: {evidence}");
        assert!(check("^line 100 of the notes$").0);
        let (runner, evidence) = check("task command completed");
        assert!(!runner, "only the runner's own line holds it: {evidence}");
        assert!(!check("started task command").0);
    }

    /// The worker's records of a task that printed one line of each kind
    /// (`tenir-substrate`'s `tests/output.rs`), through a run, to what a
    /// scenario judges and what people read.
    #[tokio::test(start_paused = true)]
    async fn a_run_s_output_and_log_hold_the_task_s_own_lines() {
        use crate::checks::scenario::judge;
        use tenir_record::scenario::Check;
        let log = include_str!("../../tenir-substrate/tests/fixtures/task-lines.log");
        let ax = FakeAx::new(&[], vec![TaskState::Working]);
        let logs = FakeLogs::new(vec![
            Some(log.lines().map(str::to_owned).collect()),
            Some(vec![usage_record("final", 1.0, 1)]),
        ]);
        let result = drive(&ax, &logs, &run(1800)).await;
        // Its last line had no newline, and its exit is read all the same.
        assert_eq!(result.outcome, Outcome::Exited, "{result:?}");
        assert_eq!(result.exit_code, Some(0));
        assert!(result.usage_complete);

        let check = |pattern: &str| judge(&Check::Output(pattern.into()), &result, None).0;
        assert!(check(r#"^\{"id":"x","starts":1\}$"#));
        assert!(check("^no newline at the end$"));
        assert!(
            !check("ate\\."),
            "nothing of the worker's: {}",
            result.output
        );

        // The line of 5000 characters is cut, and says so.
        assert_eq!(result.log_tail.len(), TAIL_BYTES);
        let shown: Vec<&str> = result.log_tail.split('\n').collect();
        assert_eq!(shown.len(), 4, "{shown:?}");
        assert!(shown[0].starts_with("…yyy"));
        assert!(shown[1].starts_with(r#"{"deep":[[["#));
        assert_eq!(shown[2], "no newline at the end");
        assert!(shown[3].contains("task command completed successfully"));
    }

    /// An image's digest stays in the log, and a password in a URL does not;
    /// the spaces of a line and a line of spaces stay as they are.
    #[test]
    fn the_tail_keeps_every_line_as_it_is_but_for_a_secret() {
        let digest = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
        let image = format!("https://ghcr.io/tenir-dev/tenir:0.9.0@sha256:{digest}");
        let printed = [
            "  first  ",
            "    ",
            &image,
            "redis://:hunter2@cache:6379",
            r#"{"a":1}"#,
            "ends in a return\r",
        ];
        let lines: Vec<LogLine> = printed
            .iter()
            .map(|message| LogLine {
                time: String::new(),
                message: (*message).to_owned(),
                actor: UID.into(),
                container: "guest".into(),
            })
            .collect();
        let want = printed
            .join("\n")
            .replace("hunter2", "[REDACTED_SECRET:url-embedded-passwords:1]");
        assert_eq!(tail(&lines), want);
    }

    /// A task may print the same line twice in one tick of the clock, and a
    /// line of JSON with an old time of its own: each is there once, in place.
    #[tokio::test(start_paused = true)]
    async fn lines_that_look_alike_all_stay_in_their_order() {
        let at = "2026-11-20T07:00:11.000000001Z";
        let stamp = |line: String, at: &str| format!("{at} {line}");
        let labels = serde_json::json!({ "ate.actor.container.name": "guest",
            "ate.actor.uid": UID, "ate.atespace": "growth", "ate.template.name": TEMPLATE });
        let dated = serde_json::json!({ "n": 1, "time": "1999-01-01T00:00:00Z", "labels": labels });
        let first = vec![
            stamp(started(), "2026-11-20T07:00:10.000000000Z"),
            stamp(line("again", at), at),
            stamp(line("again", at), at),
        ];
        let then = vec![
            stamp(dated.to_string(), "2026-11-20T07:00:12.000000000Z"),
            stamp(
                line("last", "2026-11-20T07:00:13Z"),
                "2026-11-20T07:00:13.000000000Z",
            ),
            stamp(
                line(
                    r#"time=2026-11-20T07:00:14.000Z level=INFO msg="task command completed successfully" pid=9"#,
                    "2026-11-20T07:00:14Z",
                ),
                "2026-11-20T07:00:14.000000000Z",
            ),
        ];
        let ax = FakeAx::new(&[], vec![TaskState::Working]);
        let logs = FakeLogs::new(vec![
            Some(first),
            Some(then),
            Some(vec![usage_record("final", 1.0, 1)]),
        ]);
        let result = drive(&ax, &logs, &run(1800)).await;
        assert_eq!(
            result.output,
            "again\nagain\n{\"n\":1,\"time\":\"1999-01-01T00:00:00Z\"}\nlast"
        );
        assert_eq!(result.ran_for_seconds, Some(4.0));
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_that_succeeds() {
        let ax = FakeAx::new(
            &[
                "release-notes-1a2b-20261119t070003-0001",
                "other-workload-20261119t070003-0002",
            ],
            vec![TaskState::Queued, TaskState::Working],
        );
        let logs = FakeLogs::new(vec![
            Some(vec![
                started(),
                line("writing the release notes", "2026-11-20T07:00:11Z"),
                usage_record("initial", 0.1, 30_000_000),
            ]),
            Some(vec![line(
                r#"time=2026-11-20T07:03:22.500Z level=INFO msg="task command completed successfully" pid=9"#,
                "2026-11-20T07:03:22.500000000Z",
            )]),
            Some(vec![usage_record("final", 41.8, 612_368_384)]),
        ]);
        let result = drive(&ax, &logs, &run(1800)).await;
        assert_eq!(result.outcome, Outcome::Exited, "{result:?}");
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.exit_code_from, EXIT_CODE_FROM);
        assert_eq!(result.ran_for_seconds, Some(192.5));
        assert_eq!(
            result.ready_after_seconds,
            Some(1.000_000_001),
            "from the resume to the command's start, a nanosecond past the second"
        );
        assert!(result.usage_complete);
        assert_eq!(
            (result.cpu_seconds, result.peak_memory_bytes),
            (41.8, 612_368_384)
        );
        assert_eq!(
            result.memory_limit.as_deref(),
            Some("1Gi"),
            "the limit the task ran with"
        );
        assert!(
            result
                .log_tail
                .ends_with(r#"msg="task command completed successfully" pid=9"#),
            "{}",
            result.log_tail
        );
        assert!(result.log_tail.contains("writing the release notes"));
        assert_eq!(
            *ax.deleted.lock().unwrap(),
            [
                "release-notes-1a2b-20261119t070003-0001",
                "release-notes-1a2b--20261120t070003-7f3a"
            ],
            "the earlier run's task, left under the old name, then this run's; never another workload's"
        );
        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["exitCode"], 0);
        assert_eq!(json["refusedHosts"], serde_json::json!([]));
    }

    #[tokio::test(start_paused = true)]
    async fn a_failing_exit_code() {
        let ax = FakeAx::new(&[], vec![TaskState::Working]);
        let logs = FakeLogs::new(vec![
            Some(vec![
                started(),
                line(
                    r#"time=x level=INFO msg="task command completed successfully" pid=9"#,
                    "2026-11-20T07:00:11Z",
                )
                .replace(r#"time=x level=INFO "#, ""),
                line(
                    r#"time=2026-11-20T07:00:13.000Z level=ERROR msg="task command exited with error" pid=9 exitCode=3 error="exit status 3""#,
                    "2026-11-20T07:00:13.000000000Z",
                ),
            ]),
            Some(vec![usage_record("final", 0.4, 40_000_000)]),
        ]);
        let result = drive(&ax, &logs, &run(1800)).await;
        assert_eq!(
            (result.outcome, result.exit_code),
            (Outcome::Exited, Some(3)),
            "{result:?}"
        );
        assert_eq!(result.ran_for_seconds, Some(3.0));
        assert_eq!(ax.deleted.lock().unwrap().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn the_exit_of_whichever_actor_ran_the_command() {
        // As the suite saw it: the actor AX suspends while it creates the task
        // runs the command to its end; the resumed one starts it again and is
        // checkpointed. Its worker's log comes first.
        let other = |message: &str, time: &str| {
            line(message, time).replace(UID, "a-second-actor-of-the-template")
        };
        let ax = FakeAx::new(&[], vec![TaskState::Working]);
        let logs = FakeLogs::new(vec![
            Some(vec![
                other(
                    r#"time=2026-11-20T07:00:12.150Z level=INFO msg="started task command" pid=10 command="[/agent]""#,
                    "2026-11-20T07:00:12.150000000Z",
                ),
                started(),
                line(
                    r#"time=2026-11-20T07:00:10.100Z level=INFO msg="task command completed successfully" pid=9"#,
                    "2026-11-20T07:00:10.100000000Z",
                ),
            ]),
            Some(vec![usage_record("final", 0.1, 30_000_000)]),
        ]);
        let result = drive(&ax, &logs, &run(1800)).await;
        assert_eq!(
            (result.outcome, result.exit_code),
            (Outcome::Exited, Some(0)),
            "{result:?}"
        );
        assert_eq!(result.ran_for_seconds, Some(0.1));
    }

    #[tokio::test(start_paused = true)]
    async fn the_deadline() {
        let ax = FakeAx::new(&[], vec![TaskState::Working]);
        let logs = FakeLogs::new(vec![Some(vec![
            started(),
            line("still thinking", "2026-11-20T07:00:11Z"),
        ])]);
        let result = drive(&ax, &logs, &run(60)).await;
        assert_eq!(
            (result.outcome, result.exit_code),
            (Outcome::Deadline, None),
            "{result:?}"
        );
        assert_eq!(
            ax.deleted.lock().unwrap().len(),
            1,
            "the task is deleted at the deadline"
        );
        assert!(!result.usage_complete);
        assert!(result.log_tail.contains("still thinking"));
    }

    /// The worker's log as Agent Substrate wrote it on a kind cluster: the
    /// agent printed its two lines 44 ms before the runner's record that it
    /// started the command, since the agent's stream and the runner's are
    /// read apart. The run's log keeps them.
    #[tokio::test(start_paused = true)]
    async fn a_run_s_log_keeps_the_lines_the_agent_wrote_before_the_start_record() {
        let log = include_str!("../../tenir-substrate/tests/fixtures/output-before-start.log")
            .replace("cfe43292-542b-4a07-b0e0-6b536bf3fd83", UID)
            .replace("echo-s91f434-20261123t160946-d0d8-tmpl-5b8411c2", TEMPLATE);
        let ax = FakeAx::new(&[], vec![TaskState::Working]);
        let logs = FakeLogs::new(vec![
            Some(log.lines().map(str::to_owned).collect()),
            Some(vec![usage_record("final", 0.1, 30_000_000)]),
        ]);
        let result = drive(&ax, &logs, &run(1800)).await;
        assert_eq!(
            (result.outcome, result.exit_code),
            (Outcome::Exited, Some(0)),
            "{result:?}"
        );
        assert!(
            result
                .log_tail
                .starts_with("# Result\nThe goal was: Write the release notes"),
            "{}",
            result.log_tail
        );
        assert!(
            result
                .log_tail
                .ends_with(r#"msg="task command completed successfully" pid=8"#),
            "the exit record ends it: {}",
            result.log_tail
        );
        assert!(
            !result.log_tail.contains("cli.go"),
            "gVisor's own lines are not the agent's: {}",
            result.log_tail
        );
    }

    /// A run that ends without an exit record keeps the agent's lines from
    /// before the runner's start record too.
    #[tokio::test(start_paused = true)]
    async fn a_run_without_an_exit_keeps_the_lines_before_the_start_record() {
        let ax = FakeAx::new(&[], vec![TaskState::Working]);
        let logs = FakeLogs::new(vec![Some(vec![
            line("error: no model credential", "2026-11-20T07:00:09.990Z"),
            started(),
            line("still thinking", "2026-11-20T07:00:11Z"),
        ])]);
        let result = drive(&ax, &logs, &run(60)).await;
        assert_eq!(result.outcome, Outcome::Deadline, "{result:?}");
        assert_eq!(
            result.log_tail, "error: no model credential\nstill thinking",
            "the agent's lines, without the runner's record"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_log_stream() {
        let ax = FakeAx::new(&[], vec![TaskState::Working]);
        let logs = FakeLogs::new(vec![Some(vec![started()]), None]);
        let result = drive(&ax, &logs, &run(1800)).await;
        assert_eq!(
            (result.outcome, result.exit_code),
            (Outcome::LogLost, None),
            "{result:?}"
        );
        assert!(
            result
                .detail
                .as_deref()
                .unwrap_or_default()
                .contains("the worker pod is gone")
        );
        assert_eq!(
            ax.deleted.lock().unwrap().len(),
            1,
            "the task is deleted when the log is lost"
        );
    }

    /// A log that can be read and holds nothing of the task ends the run
    /// long before its deadline, and says so.
    #[tokio::test(start_paused = true)]
    async fn a_log_without_a_line_of_the_task() {
        let ax = FakeAx::new(&[], vec![TaskState::Working]);
        let logs = FakeLogs::new(vec![Some(vec!["not a line of the task".into()])]);
        let began = Instant::now();
        let result = drive(&ax, &logs, &run(1800)).await;
        assert_eq!(result.outcome, Outcome::LogLost, "{result:?}");
        let why = result.detail.unwrap_or_default();
        assert!(why.contains("it holds no line of it"), "{why}");
        assert!(began.elapsed() < Duration::from_secs(300));
        assert_eq!(ax.deleted.lock().unwrap().len(), 1, "the task is deleted");
    }

    /// A task that starts late in a log that works is not given up.
    #[tokio::test(start_paused = true)]
    async fn a_task_that_waits_for_a_worker_is_not_silent() {
        let mut states = vec![TaskState::Queued; 200];
        states.push(TaskState::Working);
        let ax = FakeAx::new(&[], states);
        let logs = FakeLogs::new(vec![Some(vec![
            started(),
            line(
                r#"time=x level=INFO msg="task command completed successfully" pid=9"#,
                "2026-11-20T07:00:11Z",
            ),
        ])]);
        let result = drive(&ax, &logs, &run(1800)).await;
        assert_eq!(result.outcome, Outcome::Exited, "{result:?}");
    }

    /// Never answers.
    struct StuckLogs;

    impl WorkerLogs for StuckLogs {
        async fn read(&self, _: Duration) -> Result<String, String> {
            std::future::pending().await
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_log_that_never_answers() {
        let ax = FakeAx::new(&[], vec![TaskState::Working]);
        let result = drive(&ax, &StuckLogs, &run(1800)).await;
        assert_eq!(result.outcome, Outcome::LogLost, "{result:?}");
        let why = result.detail.unwrap_or_default();
        assert!(why.contains("no answer within 60s"), "{why}");
    }

    #[tokio::test(start_paused = true)]
    async fn ax_ends_the_task_before_it_starts() {
        let ax = FakeAx::new(
            &[],
            vec![
                TaskState::Queued,
                TaskState::Failed {
                    exit_code: -1,
                    detail: "image pull failed".into(),
                },
            ],
        );
        let logs = FakeLogs::new(vec![Some(Vec::new())]);
        let result = drive(&ax, &logs, &run(1800)).await;
        assert_eq!(result.outcome, Outcome::Ended);
        assert!(
            result
                .detail
                .as_deref()
                .unwrap_or_default()
                .contains("image pull failed"),
            "{result:?}"
        );
        assert_eq!(result.ready_after_seconds, None);
        assert_eq!(ax.deleted.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_run_id_is_its_time_and_four_digits() {
        let now: jiff::Timestamp = "2026-11-20T07:00:03.123456789Z".parse().unwrap();
        let id = run_id(now, 7);
        assert!(id.starts_with("20261120t070003-"), "{id}");
        assert_eq!(id.len(), "20261120t070003-7f3a".len());
        assert!(is_run_id(&id), "{id}");
    }

    #[test]
    fn an_earlier_run_is_this_template_s_name_and_a_run_id() {
        let t = template();
        assert!(is_other_run(
            &t,
            "release-notes-1a2b-20261120t070003-7f3a",
            "20261120t090000-0001"
        ));
        assert!(!is_other_run(
            &t,
            "release-notes-1a2b-20261120t090000-0001",
            "20261120t090000-0001"
        ));
        // A scenario's tasks and another workload's whose name starts the
        // same are not this workload's runs.
        assert!(!is_other_run(
            &t,
            "release-notes-1a2b-s1f2e3d-20261120t070003-7f3a",
            "x"
        ));
        assert!(!is_other_run(
            &t,
            "release-notes-1a2b-weekly-20261120t070003-7f3a",
            "x"
        ));
    }

    #[test]
    fn a_task_is_the_workload_two_hyphens_and_the_run_id() {
        let task = task(&template(), "20261120t070003-7f3a");
        assert_eq!(task.name, "release-notes-1a2b--20261120t070003-7f3a");
        assert_eq!(
            task_name("release-notes", "20261120t070003-7f3a"),
            "release-notes--20261120t070003-7f3a"
        );
        // The door takes the workload from the first `--`, so the name has
        // exactly one, whatever hyphens the workload's own name holds.
        assert_eq!(task.name.matches("--").count(), 1);
        assert_eq!(
            task.name.split_once("--").map(|(workload, _)| workload),
            Some("release-notes-1a2b")
        );
        assert!(is_run_task("release-notes-1a2b", &task.name));
    }

    #[test]
    fn a_run_task_is_known_under_the_new_name_and_the_old() {
        let new = "release-notes-1a2b--20261120t070003-7f3a";
        let old = "release-notes-1a2b-20261120t070003-7f3a";
        assert!(is_run_task("release-notes-1a2b", new));
        assert!(is_run_task("release-notes-1a2b", old));
        // Not another run's, whichever way it is written: a scenario's task,
        // another workload whose name starts the same, a name with no id,
        // and an id of another shape.
        for other in [
            "release-notes-1a2b-s1f2e3d--20261120t070003-7f3a",
            "release-notes-1a2b-s1f2e3d-20261120t070003-7f3a",
            "release-notes-1a2b-weekly--20261120t070003-7f3a",
            "release-notes-1a2b",
            "release-notes-1a2b--",
            "release-notes-1a2b---20261120t070003-7f3a",
            "release-notes-1a2b--20261120t070003",
            "release-notes-1a2b-20261120t070003-7F3A",
            "release-notes-1a2bx--20261120t070003-7f3a",
        ] {
            assert!(!is_run_task("release-notes-1a2b", other), "{other}");
        }
        assert!(!is_run_task("release-notes", new));
        assert!(!is_run_task("release-notes", old));
        // The legacy name of a run is the other names' current form.
        assert_eq!(
            task_names("release-notes-1a2b", "20261120t070003-7f3a"),
            [new, old]
        );
    }

    #[test]
    fn a_pull_request_of_seven_digits_is_past_what_a_trial_s_name_holds() {
        let id = "20261120t070003-7f3a";
        let capped = "a".repeat(actor::WORKLOAD_NAME_MAX_FOR_RUNS);
        let mut run = Run::new(
            &format!("growth/{capped}"),
            id,
            template(),
            exit(),
            Duration::from_secs(1),
        );
        run.suffix = Some("t1234567".into());
        let actor = run.task_name();
        // 33 + `--` + 8 + `-` + 20 = 64: the cut name, with no `--`.
        assert!(actor.len() <= 63, "{actor}");
        assert!(!actor.contains("--"), "{actor}");
        assert_eq!(actor::workload_of(&actor), None);
        assert!(actor.ends_with(&format!("-t1234567-{id}")), "{actor}");
    }

    #[test]
    fn a_name_that_does_not_fit_with_a_double_hyphen_keeps_its_name_on_main() {
        let id = "20261120t070003-7f3a";
        // 41 characters: `--` and the id make 63, and fit.
        let fits = "a".repeat(41);
        let name = task_name(&fits, id);
        assert_eq!(name, format!("{fits}--{id}"));
        assert_eq!(name.len(), 63);
        assert!(is_run_task(&fits, &name));
        // 42, the most a workload's name may hold: one hyphen make 63, the
        // `--` would make 64. The task is named as on `main`.
        let widest = "a".repeat(42);
        let name = task_name(&widest, id);
        assert_eq!(name, format!("{widest}-{id}"));
        assert_eq!(name.len(), 63);
        // The door reads no workload, and the run is still the task's own.
        assert_eq!(actor::workload_of(&name), None);
        assert!(is_run_task(&widest, &name));
        assert!(!is_run_task(&fits, &name));
        assert_eq!(task_names(&widest, id), std::slice::from_ref(&name));
        // A Run and its task agree, and it finds the sweep's leftovers.
        let mut t = template();
        t.name = widest.clone();
        assert_eq!(task(&t, id).name, name);
        let run = Run::new(
            &format!("growth/{widest}"),
            id,
            t,
            exit(),
            Duration::from_secs(1),
        );
        assert_eq!(run.task_name(), name);
        assert!(run.is_other_run(&name.replace(id, "20261120t060000-0001")));
        assert!(!run.is_other_run(&name));
        // Whatever the form, the gate's cap of 33 for a task that reaches
        // agents leaves room for the longest run: every form carries whole.
        let capped = "a".repeat(actor::WORKLOAD_NAME_MAX_FOR_RUNS);
        let mut t = template();
        t.name = capped.clone();
        assert_eq!(
            actor::workload_of(&task(&t, id).name),
            Some(capped.as_str())
        );
        for suffix in [Some("s1f2e3d"), Some("t123456"), None] {
            let mut run = Run::new(
                &format!("growth/{capped}"),
                id,
                t.clone(),
                exit(),
                Duration::from_secs(1),
            );
            run.suffix = suffix.map(Into::into);
            let actor = run.task_name();
            assert!(actor.len() <= 63, "{actor}");
            assert_eq!(actor::workload_of(&actor), Some(capped.as_str()), "{actor}");
        }
    }

    #[test]
    fn a_task_whose_own_name_holds_a_double_hyphen_is_read_back_by_the_last_one() {
        let mut t = template();
        t.name = "nightly--x".into();
        let task = task(&t, "20261120t070003-7f3a");
        assert_eq!(task.name, "nightly--x--20261120t070003-7f3a");
        // The workload of that actor is the text before the last `--`.
        assert_eq!(actor::workload_of(&task.name), Some("nightly--x"));
        assert_eq!(
            actor::made_by_tenir(&task.name),
            Some(("nightly--x", actor::Made::Run))
        );
        assert!(is_run_task("nightly--x", &task.name));
        // Not the run of the task `nightly`, which a read up to the first
        // `--` would have taken it for.
        assert!(!is_run_task("nightly", &task.name));
        // The legacy name of that task's run is still its own.
        assert!(is_run_task("nightly--x", "nightly--x-20261120t070003-7f3a"));
        assert!(!is_run_task("nightly", "nightly--x-20261120t070003-7f3a"));
    }

    #[test]
    fn a_scenario_s_and_a_trial_s_actor_is_the_workload_s_name_whole_and_a_suffix() {
        let id = "20261120t070003-7f3a";
        let named = |workload: &str, suffix: &str| {
            let mut run = Run::new(workload, id, template(), exit(), Duration::from_secs(1));
            run.suffix = Some(suffix.into());
            run
        };
        for (workload, name) in [
            ("growth/release-notes", "release-notes"),
            ("growth/nightly--x", "nightly--x"),
            // Past the 30 characters that a scenario's name was cut to.
            (
                "growth/weekly-digest-of-everything-team",
                "weekly-digest-of-everything-team",
            ),
            ("growth/w", "w"),
        ] {
            for suffix in ["s1f2e3d", "t214"] {
                let run = named(workload, suffix);
                let actor = run.task_name();
                assert_eq!(actor, format!("{name}--{suffix}-{id}"));
                assert_eq!(actor::workload_of(&actor), Some(name), "{actor}");
                // The session driver admits it as that workload's.
                assert_eq!(
                    actor::made_by_tenir(&actor).map(|(w, _)| w),
                    Some(name),
                    "{actor}"
                );
            }
        }
        // The longest name that carries whole, with the longest suffix.
        let widest = "w".repeat(actor::WORKLOAD_NAME_MAX_FOR_RUNS);
        let actor = named(&format!("growth/{widest}"), "s1f2e3d").task_name();
        assert_eq!(actor.len(), 63);
        assert_eq!(actor::workload_of(&actor), Some(widest.as_str()));
    }

    #[test]
    fn a_name_too_long_to_carry_whole_is_not_cut_under_a_double_hyphen() {
        let id = "20261120t070003-7f3a";
        // 40 characters, and a double hyphen near where a cut would fall.
        let name = "abcdefghijklmnopqrstuvwxyz0123--abcdefgh";
        let mut run = Run::new(
            &format!("growth/{name}"),
            id,
            template(),
            exit(),
            Duration::from_secs(1),
        );
        run.suffix = Some("s1f2e3d".into());
        let actor = run.task_name();
        assert!(actor.len() <= 63, "{actor}");
        assert!(actor.ends_with(&format!("-s1f2e3d-{id}")), "{actor}");
        // No `--`: the door reads an actor that belongs to no workload, not
        // one of another.
        assert!(!actor.contains("--"), "{actor}");
        assert_eq!(actor::workload_of(&actor), None);
        // The next run of the scenario finds this one's leftovers.
        assert!(run.is_other_run(&actor.replace(id, "20261120t060000-0001")));
        assert!(!run.is_other_run(&actor));
    }

    #[test]
    fn an_earlier_scenario_run_is_found_under_the_new_name_and_the_old() {
        let id = "20261120t070003-7f3a";
        let mut t = template();
        t.name = "release-notes-1a2b-s1f2e3d".into();
        let mut run = Run::new(
            "growth/release-notes-1a2b",
            id,
            t,
            exit(),
            Duration::from_secs(1),
        );
        run.suffix = Some("s1f2e3d".into());
        for (name, other) in [
            ("release-notes-1a2b--s1f2e3d-20261120t060000-0001", true),
            ("release-notes-1a2b-s1f2e3d--20261120t060000-0001", true),
            ("release-notes-1a2b-s1f2e3d-20261120t060000-0001", true),
            ("release-notes-1a2b--s1f2e3d-20261120t070003-7f3a", false),
            // Another scenario's, and the workload's own run.
            ("release-notes-1a2b--s9999999-20261120t060000-0001", false),
            ("release-notes-1a2b--20261120t060000-0001", false),
        ] {
            assert_eq!(run.is_other_run(name), other, "{name}");
        }
    }

    #[test]
    fn an_earlier_run_is_found_under_either_name() {
        let t = template();
        let this = "20261120t090000-0001";
        for (name, other) in [
            ("release-notes-1a2b--20261120t070003-7f3a", true),
            ("release-notes-1a2b-20261120t070003-7f3a", true),
            ("release-notes-1a2b--20261120t090000-0001", false),
            ("release-notes-1a2b-20261120t090000-0001", false),
            ("release-notes-1a2b-s1f2e3d--20261120t070003-7f3a", false),
        ] {
            assert_eq!(is_other_run(&t, name, this), other, "{name}");
        }
    }

    #[test]
    fn the_template_reads_as_the_rendering_writes_it() {
        let text = r#"{"atespace":"growth","name":"release-notes-1a2b","image":"ghcr.io/acme/tenir/agent@sha256:3",
            "command":["/agent","--goal","notes"],"env":{"LANG":"C.UTF-8"},"gateway":"release-notes-1a2b","cpu":"1","memory":"1Gi"}"#;
        let template: TaskTemplate = serde_json::from_str(text).unwrap();
        let task = task(&template, "20261120t070003-7f3a");
        assert_eq!(task.name, "release-notes-1a2b--20261120t070003-7f3a");
        assert_eq!(task.commands, ["/agent", "--goal", "notes"]);
        assert_eq!(task.env, [("LANG".to_owned(), "C.UTF-8".to_owned())]);
        assert!(
            serde_json::from_str::<TaskTemplate>(
                r#"{"atespace":"a","name":"b","image":"c","command":[],"extra":1}"#
            )
            .is_err()
        );
    }
}
