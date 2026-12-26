// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Scenarios: a placed workload is proven by running each of its scenarios
//! the stated number of times. Each run is the workload's own task, as it
//! renders on the main branch, with the scenario's goal, settings and
//! starting files. A run passes its scenario's check: the agent's exit
//! code, a pattern that its output matches, or a command that runs in the
//! sandbox once the agent has exited. For the command the scenario's task
//! has `debug: true`, and the keeper runs it through Agent Substrate's
//! router with its own pod certificate. The workload is kept when the
//! required share of each scenario's runs passes. The evidence is a
//! changelog entry of its own, which Tenir writes alone, one for each
//! wrapped image.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tenir_ax::{AxApi, Workspace};
use tenir_githost::{Gate, GitHost, NewChange};
use tenir_packs::model::ExitRecord;
use tenir_record::changelog::{
    ChangelogKind, CheckRecord, CheckResult, Outcome, Rule, Step, StepResult,
};
use tenir_record::charter::{Authority, Charter};
use tenir_record::layout::RecordPath;
use tenir_record::platform::{Placed, Platform};
use tenir_record::scenario::{Check, Scenario};
use tenir_record::values::{ImageRef, Timestamp, WorkloadRef};
use tenir_record::workload::PassRule;
use tenir_record::{ChangeClass, ChangelogEntry, Name, Snapshot, UndoKind, Version};
pub use tenir_substrate::guest::Router;
use tenir_substrate::guest::{self, Ran};

use crate::run::{AfterExit, Outcome as RunOutcome, PoolLogs, Run, RunResult, TaskTemplate};
use crate::{Error, Status, execute, run};

/// How many times a scenario runs, and how many of those runs must pass: its
/// own number at the workload's share, or the workload's rule. Without a
/// rule every run must pass.
pub fn counts(scenario: &Scenario, rule: Option<PassRule>) -> (u32, u32) {
    let runs = scenario.runs.or(rule.map(|r| r.runs)).unwrap_or(1);
    (runs, rule.map_or(runs, |r| r.required_of(runs)))
}

/// Whether a scenario's runs keep the workload.
pub fn kept(passed: u32, required: u32) -> bool {
    passed >= required
}

/// Whether one run passed its check, and what it showed.
pub fn judge(
    check: &Check,
    result: &RunResult,
    command: Option<&Result<Ran, String>>,
) -> (bool, String) {
    if result.outcome != RunOutcome::Exited {
        let detail = result.detail.as_deref().unwrap_or("");
        return (
            false,
            cut(&format!(
                "the agent did not exit ({:?}): {detail}",
                result.outcome
            )),
        );
    }
    let code = result.exit_code.unwrap_or(-1);
    match check {
        Check::Answer(_) => (
            false,
            "an answer is the check on an agent's request: a task's run is judged by its exit"
                .to_owned(),
        ),
        Check::Task(_) => (
            false,
            "another task is the check on a model: a task's run is judged by its own exit"
                .to_owned(),
        ),
        Check::ExitCode(want) => (
            code == i32::from(*want),
            format!("the agent exited with {code}, and the scenario wants {want}"),
        ),
        Check::Output(pattern) => {
            let matched = regex::RegexBuilder::new(pattern)
                .multi_line(true)
                .build()
                .is_ok_and(|re| re.is_match(&result.output));
            let verb = if matched { "matched" } else { "did not match" };
            (
                matched,
                cut(&format!("the agent's output {verb} {pattern:?}")),
            )
        }
        Check::Command(argv) => match command {
            Some(Ok(ran)) => {
                let said = if ran.stderr.trim().is_empty() {
                    &ran.stdout
                } else {
                    &ran.stderr
                };
                (
                    ran.exit_code == 0,
                    cut(&format!(
                        "{} exited with {}: {}",
                        argv.join(" "),
                        ran.exit_code,
                        said.trim()
                    )),
                )
            }
            Some(Err(e)) => (
                false,
                cut(&format!("{} could not run: {e}", argv.join(" "))),
            ),
            None => (
                false,
                format!(
                    "{} could not run: the keeper reaches no router",
                    argv.join(" ")
                ),
            ),
        },
    }
}

/// A time in the record, to the second.
fn at(t: jiff::Timestamp) -> Timestamp {
    Timestamp::from_jiff(jiff::Timestamp::from_second(t.as_second()).unwrap_or(t))
}

/// Evidence stays short and on one line.
fn cut(text: &str) -> String {
    let text = tenir_secrets::filter(text).text;
    let line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(300) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

/// A short, stable hash of a workload's scenario.
fn hash(workload: &WorkloadRef, scenario: &Name) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in format!("{workload}/{scenario}").bytes() {
        hash = (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193);
    }
    hash & 0x00ff_ffff
}

/// What follows the workload's name and `--` in the actor of a scenario's
/// run, before the run's id: `s` and six hexadecimal digits. The actor is
/// `<workload>--s<hash>-<run id>`, the workload's name whole, so that the door
/// tells the calling workload and keeps it apart from the workload's own runs.
pub fn suffix(workload: &WorkloadRef, scenario: &Name) -> String {
    format!("s{:06x}", hash(workload, scenario))
}

/// The name a scenario's task had before its actors were named
/// `<workload>--<suffix>`: the workload's name cut to 30 characters, `-s` and
/// the hash. The scenario's template and workspace still carry it, and so do
/// the tasks that runs left under the old naming.
fn tag(workload: &WorkloadRef, scenario: &Name) -> String {
    let name = workload.name.as_str();
    let short = &name[..name.len().min(30)];
    format!(
        "{}-s{:06x}",
        short.trim_end_matches('-'),
        hash(workload, scenario)
    )
}

/// One scenario, ready to run.
#[derive(Debug, Clone)]
pub struct ScenarioPlan {
    pub workload: WorkloadRef,
    pub scenario: Name,
    pub template: TaskTemplate,
    /// The scenario's own workspace: the workload's repositories and the
    /// scenario's starting files.
    pub workspace: Option<Workspace>,
    pub check: Check,
    pub runs: u32,
    pub required: u32,
    pub deadline: Duration,
}

/// The plan for each of a placed workload's scenarios, from the record on
/// the main branch.
pub fn plans(
    record: &Snapshot,
    cluster: &Name,
    placed: &Placed,
) -> Result<Vec<ScenarioPlan>, String> {
    let workload = &placed.workload;
    let dir = record
        .workloads
        .get(workload)
        .ok_or_else(|| format!("{workload} has no file in the record"))?;
    // A new version beside the running one runs as itself, in the running
    // version's atespace, workspace and gateway.
    let mut template = placed_template(record, cluster, workload)?;
    template.image = placed.image.to_string();
    template.command = placed.command.clone();
    template.cpu = Some(placed.allocation.cpu.as_str().to_owned());
    template.memory = Some(placed.allocation.memory.as_str().to_owned());
    let (desired, _) = crate::ax_sync::desired(record, cluster);
    let deadline = Duration::from_secs(placed.finish_within.seconds());
    let mut plans = Vec::new();
    for (name, scenario) in &dir.scenarios {
        let (runs, required) = counts(scenario, dir.workload.pass);
        let mut task = template.clone();
        task.name = tag(workload, name);
        task.env.extend(scenario.settings.clone());
        task.goal.clone_from(&scenario.goal);
        task.debug = matches!(scenario.check, Some(Check::Command(_)));
        let prefix = format!(
            "workloads/{}/{}/scenarios/{name}/files/",
            workload.team, workload.name
        );
        let mut files = Vec::new();
        for (path, bytes) in record.files.range(prefix.clone()..) {
            let Some(relative) = path.strip_prefix(&prefix) else {
                break;
            };
            let text = String::from_utf8(bytes.clone())
                .map_err(|_| format!("{path} is not text, and a workspace's files are"))?;
            files.push((relative.to_owned(), text));
        }
        let workspace = if files.is_empty() {
            None
        } else {
            let repositories = template
                .workspace
                .as_ref()
                .and_then(|n| {
                    desired
                        .workspaces
                        .iter()
                        .find(|w| &w.name == n && w.atespace == template.atespace)
                })
                .map(|w| w.repositories.clone())
                .unwrap_or_default();
            let workspace = Workspace {
                atespace: task.atespace.clone(),
                name: format!("{}-files", task.name),
                repositories,
                files,
            };
            task.workspace = Some(workspace.name.clone());
            Some(workspace)
        };
        plans.push(ScenarioPlan {
            workload: workload.clone(),
            scenario: name.clone(),
            template: task,
            workspace,
            check: scenario.check.clone().ok_or_else(|| {
                format!("scenario {name} of {workload} has no check, and a task's scenario has one")
            })?,
            runs,
            required,
            deadline,
        });
    }
    Ok(plans)
}

/// The placed workload's task template, from its rendered ConfigMap.
fn placed_template(
    record: &Snapshot,
    cluster: &Name,
    workload: &WorkloadRef,
) -> Result<TaskTemplate, String> {
    let path = format!(
        "platform/{cluster}/apps/{}/{}.yaml",
        workload.team, workload.name
    );
    let text = record
        .files
        .get(&path)
        .ok_or_else(|| format!("{path} is not in the record"))?;
    let documents: Vec<serde_json::Value> =
        serde_saphyr::from_multiple(std::str::from_utf8(text).map_err(|e| format!("{path}: {e}"))?)
            .map_err(|e| format!("{path}: {e}"))?;
    let task = documents
        .iter()
        .find_map(|d| {
            d.pointer("/data/task.json")
                .and_then(serde_json::Value::as_str)
        })
        .ok_or_else(|| format!("{path} holds no task template"))?;
    serde_json::from_str(task).map_err(|e| format!("{path}: the task template: {e}"))
}

/// How one run went.
#[derive(Debug, Clone)]
pub struct ScenarioRun {
    pub result: RunResult,
    pub passed: bool,
    pub evidence: String,
    pub at: Timestamp,
}

/// How a scenario went.
#[derive(Debug, Clone)]
pub struct ScenarioOutcome {
    pub scenario: Name,
    pub runs: Vec<ScenarioRun>,
    pub required: u32,
    pub started: Timestamp,
    pub finished: Timestamp,
    /// Why it could not run at all.
    pub failed: Option<String>,
}

impl ScenarioOutcome {
    pub fn passed(&self) -> u32 {
        self.runs.iter().filter(|r| r.passed).count() as u32
    }

    pub fn kept(&self) -> bool {
        self.failed.is_none() && kept(self.passed(), self.required)
    }
}

/// What runs a scenario, as an object the keeper can hold.
pub trait Scenarios: Send + Sync {
    fn run<'a>(
        &'a self,
        plan: &'a ScenarioPlan,
    ) -> Pin<Box<dyn Future<Output = ScenarioOutcome> + Send + 'a>>;
}

/// What one run may take beside its workload's time limit: AX's calls, the
/// scenario's command and the last usage record.
const RUN_MARGIN: Duration = Duration::from_secs(5 * 60);

/// How long a scenario's runs may take in all.
pub fn limit(plan: &ScenarioPlan) -> Duration {
    (plan.deadline + RUN_MARGIN) * plan.runs.max(1)
}

/// Runs a scenario within its limit: past it, the outcome says so.
pub async fn run_within(scenarios: &dyn Scenarios, plan: &ScenarioPlan) -> ScenarioOutcome {
    let started = at(jiff::Timestamp::now());
    let limit = limit(plan);
    match tokio::time::timeout(limit, scenarios.run(plan)).await {
        Ok(outcome) => outcome,
        Err(_) => not_run(
            plan,
            started,
            format!(
                "its runs did not end within {}s, so Tenir stopped them",
                limit.as_secs()
            ),
        ),
    }
}

/// The outcome of a scenario whose runs could not be made, and why.
fn not_run(plan: &ScenarioPlan, started: Timestamp, why: String) -> ScenarioOutcome {
    ScenarioOutcome {
        scenario: plan.scenario.clone(),
        runs: Vec::new(),
        required: plan.required,
        started,
        finished: at(jiff::Timestamp::now()),
        failed: Some(why),
    }
}

/// The proof that runs beside the keeper's ticks: a tick starts it, the
/// ticks after it say how it goes, and the one that finds it ended writes
/// its evidence. While it runs, the keeper changes nothing else.
pub struct Proofs {
    /// How long one tick waits for the proof under way.
    pub wait: Duration,
    under_way: tokio::sync::Mutex<Option<UnderWay>>,
}

/// How long one tick waits, by default, for the proof under way: a quick
/// one ends in the tick that starts it.
pub const PROOF_WAIT: Duration = Duration::from_secs(10);

impl Default for Proofs {
    fn default() -> Self {
        Self {
            wait: PROOF_WAIT,
            under_way: tokio::sync::Mutex::default(),
        }
    }
}

struct UnderWay {
    /// What it proves: a proof of anything else is another one.
    key: String,
    workload: WorkloadRef,
    plans: Vec<ScenarioPlan>,
    opened: Timestamp,
    began: tokio::time::Instant,
    /// The scenario that runs now.
    scenario: Arc<Mutex<String>>,
    task: tokio::task::JoinHandle<Vec<ScenarioOutcome>>,
    ended: Option<Vec<ScenarioOutcome>>,
}

impl Drop for UnderWay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl UnderWay {
    fn start(
        key: String,
        workload: WorkloadRef,
        plans: Vec<ScenarioPlan>,
        scenarios: Arc<dyn Scenarios>,
    ) -> Self {
        let scenario = Arc::new(Mutex::new(String::new()));
        let task = tokio::spawn({
            let (plans, scenario) = (plans.clone(), scenario.clone());
            async move {
                let mut outcomes = Vec::new();
                for plan in &plans {
                    if let Ok(mut now) = scenario.lock() {
                        *now = plan.scenario.to_string();
                    }
                    outcomes.push(run_within(scenarios.as_ref(), plan).await);
                }
                outcomes
            }
        });
        Self {
            key,
            workload,
            plans,
            opened: at(jiff::Timestamp::now()),
            began: tokio::time::Instant::now(),
            scenario,
            task,
            ended: None,
        }
    }

    /// Waits for its end for at most `wait`; how it goes, when it has not
    /// ended.
    async fn wait(&mut self, wait: Duration) -> Option<Status> {
        if self.ended.is_some() {
            return None;
        }
        match tokio::time::timeout(wait, &mut self.task).await {
            Ok(Ok(outcomes)) => self.ended = Some(outcomes),
            Ok(Err(e)) => {
                let why = format!("its runs stopped: {e}");
                self.ended = Some(
                    self.plans
                        .iter()
                        .map(|plan| not_run(plan, self.opened, why.clone()))
                        .collect(),
                );
            }
            Err(_) => {
                let scenario = self.scenario.lock().map(|s| s.clone()).unwrap_or_default();
                let most: Duration = self.plans.iter().map(limit).sum();
                return Some(Status::Proving {
                    workload: self.workload.to_string(),
                    why: format!(
                        "its scenario {scenario} runs; the proof has taken {}s, and stops after {}s",
                        self.began.elapsed().as_secs(),
                        most.as_secs()
                    ),
                });
            }
        }
        None
    }
}

impl Proofs {
    /// How the proof under way goes, when there is one and it has not ended
    /// within the tick's wait.
    pub async fn going_on(&self) -> Option<Status> {
        self.under_way.lock().await.as_mut()?.wait(self.wait).await
    }

    /// Stops the proof under way and forgets it: another keeper leads now,
    /// and makes it again.
    pub async fn stop(&self) {
        *self.under_way.lock().await = None;
    }

    /// Whether the proof kept here is the one of `stem`: it ran, and what it
    /// found is still to be written.
    pub(crate) async fn has(&self, stem: &str) -> bool {
        let held = self.under_way.lock().await;
        held.as_ref()
            .is_some_and(|proof| proof.key.split(' ').next() == Some(stem))
    }

    /// The outcomes of the proof of `plans` and when it was started; how it
    /// goes, when it has not ended within the tick's wait. It is kept until
    /// [`Proofs::stop`], so that evidence which could not be written is
    /// written without running it again.
    async fn outcomes(
        &self,
        workload: &WorkloadRef,
        stem: &str,
        plans: Vec<ScenarioPlan>,
        scenarios: &Arc<dyn Scenarios>,
    ) -> Result<(Vec<ScenarioOutcome>, Timestamp), Status> {
        let key = format!("{stem} {plans:?}");
        let mut held = self.under_way.lock().await;
        let mut proof = match held.take() {
            Some(proof) if proof.key == key => proof,
            _ => UnderWay::start(key, workload.clone(), plans, scenarios.clone()),
        };
        let status = proof.wait(self.wait).await;
        let found = (proof.ended.clone().unwrap_or_default(), proof.opened);
        *held = Some(proof);
        match status {
            Some(status) => Err(status),
            None => Ok(found),
        }
    }
}

/// A scenario's command, run through the router once the agent exited.
pub struct CommandCheck<'a> {
    pub router: &'a Router,
    pub argv: &'a [String],
    pub timeout: Duration,
}

impl AfterExit for CommandCheck<'_> {
    fn run<'a>(
        &'a self,
        atespace: &'a str,
        actor: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Ran, String>> + Send + 'a>> {
        Box::pin(guest::run(
            self.router,
            atespace,
            actor,
            self.argv,
            self.timeout,
        ))
    }
}

/// Runs scenarios on the cluster: AX at an address, the worker pool's log,
/// and the router when the keeper runs in a pod that has a certificate.
pub struct ClusterScenarios {
    pub ax: String,
    pub logs: PoolLogs,
    pub exit: ExitRecord,
    pub router: Option<Router>,
    pub now: fn() -> jiff::Timestamp,
}

/// Runs a plan's runs one after the other against `ax`.
pub async fn run_plan(
    ax: &impl AxApi,
    logs: &impl run::WorkerLogs,
    exit: &ExitRecord,
    router: Option<&Router>,
    now: fn() -> jiff::Timestamp,
    plan: &ScenarioPlan,
) -> ScenarioOutcome {
    let stamp = || at(now());
    let mut outcome = ScenarioOutcome {
        scenario: plan.scenario.clone(),
        runs: Vec::new(),
        required: plan.required,
        started: stamp(),
        finished: stamp(),
        failed: None,
    };
    if let Some(workspace) = &plan.workspace
        && let Err(e) = ax.ensure_workspace(workspace).await
    {
        outcome.failed = Some(format!("creating the workspace {}: {e}", workspace.name));
        return outcome;
    }
    let after = match (&plan.check, router) {
        (Check::Command(argv), Some(router)) => Some(CommandCheck {
            router,
            argv,
            timeout: Duration::from_secs(120),
        }),
        _ => None,
    };
    for n in 0..plan.runs {
        let id = run::run_id(now(), n);
        let mut spec = Run::new(
            &plan.workload.to_string(),
            &id,
            plan.template.clone(),
            exit.clone(),
            plan.deadline,
        );
        spec.scenario = Some(plan.scenario.to_string());
        spec.suffix = Some(suffix(&plan.workload, &plan.scenario));
        spec.now = now;
        let (result, checked) =
            run::drive_with(ax, logs, &spec, after.as_ref().map(|a| a as &dyn AfterExit)).await;
        let (passed, evidence) = judge(&plan.check, &result, checked.as_ref());
        outcome.runs.push(ScenarioRun {
            result,
            passed,
            evidence,
            at: stamp(),
        });
    }
    if let Some(workspace) = &plan.workspace {
        let _ = ax
            .delete_workspace(&workspace.atespace, &workspace.name)
            .await;
    }
    outcome.finished = stamp();
    outcome
}

impl Scenarios for ClusterScenarios {
    fn run<'a>(
        &'a self,
        plan: &'a ScenarioPlan,
    ) -> Pin<Box<dyn Future<Output = ScenarioOutcome> + Send + 'a>> {
        Box::pin(async move {
            match tenir_ax::Ax::connect(&self.ax).await {
                Ok(ax) => {
                    run_plan(
                        &ax,
                        &self.logs,
                        &self.exit,
                        self.router.as_ref(),
                        self.now,
                        plan,
                    )
                    .await
                }
                Err(e) => {
                    let at = at((self.now)());
                    ScenarioOutcome {
                        scenario: plan.scenario.clone(),
                        runs: Vec::new(),
                        required: plan.required,
                        started: at,
                        finished: at,
                        failed: Some(format!("reaching AX at {}: {e}", self.ax)),
                    }
                }
            }
        })
    }
}

/// The changelog entry that holds a workload's proof: a step for each
/// scenario, with a check for each run.
pub fn evidence(
    placed: &Placed,
    charter: &Charter,
    outcomes: &[ScenarioOutcome],
    opened: Timestamp,
) -> ChangelogEntry {
    let class = ChangeClass::WorkloadSameVersion;
    let authority = class
        .authority_class()
        .and_then(|c| charter.authority.get(&c).copied())
        .unwrap_or(Authority::Ask);
    let steps = outcomes
        .iter()
        .map(|o| {
            let mut checks: Vec<CheckRecord> = o
                .runs
                .iter()
                .map(|r| CheckRecord {
                    name: format!("run {}", r.result.run),
                    result: if r.passed {
                        CheckResult::Passed
                    } else {
                        CheckResult::Failed
                    },
                    at: r.at,
                    evidence: r.evidence.clone(),
                })
                .collect();
            if let Some(why) = &o.failed {
                checks.push(CheckRecord {
                    name: "runs".into(),
                    result: CheckResult::Unknown,
                    at: o.finished,
                    evidence: cut(why),
                });
            }
            Step {
                id: o.scenario.clone(),
                summary: format!(
                    "{}: {} of {} runs passed, {} needed",
                    o.scenario,
                    o.passed(),
                    o.runs.len(),
                    o.required
                ),
                change: None,
                revision: None,
                started_at: o.started,
                finished_at: Some(o.finished),
                result: Some(if o.kept() {
                    StepResult::Passed
                } else {
                    StepResult::Failed
                }),
                checks,
            }
        })
        .collect();
    ChangelogEntry {
        kind: ChangelogKind::ChangelogEntry,
        version: Version::V1alpha1,
        summary: format!("Prove {} with its scenarios", placed.workload),
        reason: format!("{} runs {} on the platform", placed.workload, placed.image),
        class,
        undo: UndoKind::None,
        rule: Rule {
            field: format!("authority.{}", class.as_str()),
            authority,
        },
        workloads: vec![placed.workload.clone()],
        opened_at: opened,
        steps,
        approvals: Vec::new(),
        outcome: Some(if outcomes.iter().all(ScenarioOutcome::kept) {
            Outcome::Done
        } else {
            Outcome::Failed
        }),
    }
}

pub(crate) fn short(image: &ImageRef) -> String {
    let digest = image.digest().unwrap_or_default();
    let hex = digest.split_once(':').map_or(digest, |(_, h)| h);
    hex[..hex.len().min(12)].to_owned()
}

/// The branch of the change that brings a workload's proof.
pub(crate) fn branch(branch_prefix: &str, placed: &Placed) -> String {
    format!(
        "{branch_prefix}prove/{}/{}-{}",
        placed.workload.team,
        placed.workload.name,
        short(&placed.image)
    )
}

/// The stem of a workload's proof entry, the same for one wrapped image.
pub fn stem(placed: &Placed) -> String {
    format!(
        "prove-{}-{}-{}",
        placed.workload.team,
        placed.workload.name,
        short(&placed.image)
    )
}

/// Whether the record holds the proof of a placed workload's image.
pub fn proven(record: &Snapshot, cluster: &Name, placed: &Placed) -> bool {
    proof(record, cluster, placed).is_some()
}

/// The latest proof of a placed version's image.
pub fn proof<'r>(
    record: &'r Snapshot,
    cluster: &Name,
    placed: &Placed,
) -> Option<&'r tenir_record::ChangelogEntry> {
    let stem = stem(placed);
    record
        .changelog
        .iter()
        .filter(|((c, e), _)| {
            c == cluster
                && e.as_str()
                    .strip_prefix(&stem)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
        })
        .map(|(_, entry)| entry)
        .next_back()
}

/// Whether a placed version's scenarios passed; nothing before its proof.
pub fn passed(record: &Snapshot, cluster: &Name, placed: &Placed) -> Option<bool> {
    proof(record, cluster, placed).map(|entry| entry.outcome == Some(Outcome::Done))
}

/// Each running version, and the new version proven beside it.
fn versions(platform: &Platform) -> impl Iterator<Item = &Placed> {
    platform
        .workloads
        .iter()
        .flat_map(|p| std::iter::once(p).chain(p.next.as_deref()))
}

/// Each placed version that has scenarios and no proof for its image yet.
pub(crate) fn unproven<'p>(
    record: &'p Snapshot,
    cluster: &'p Name,
    platform: &'p Platform,
) -> impl Iterator<Item = &'p Placed> {
    versions(platform).filter(move |placed| {
        record
            .workloads
            .get(&placed.workload)
            .is_some_and(|d| !d.scenarios.is_empty())
            && !proven(record, cluster, placed)
    })
}

/// Whether a placed workload has scenarios, no proof for its image yet, and
/// none that is in `held`.
pub fn pending(
    record: &Snapshot,
    cluster: &Name,
    platform: &Platform,
    held: &BTreeMap<String, String>,
) -> bool {
    unproven(record, cluster, platform).any(|placed| !held.contains_key(&stem(placed)))
}

/// Proves the first placed workload that has scenarios and no proof for its
/// image, or moves its proof's change on; nothing when every one is proven.
/// A proof that takes longer than the tick's wait goes on beside the ticks,
/// in `proofs`. One whose stem is in `held` does not start yet, and the others
/// go on. A proof that a person closed is kept in `closed`.
#[allow(clippy::too_many_arguments)]
pub async fn prove<H: GitHost + Sync>(
    host: &H,
    scenarios: &Arc<dyn Scenarios>,
    proofs: &Proofs,
    held: &BTreeMap<String, String>,
    record: &Snapshot,
    cluster: &Name,
    platform: &Platform,
    branch_prefix: &str,
    closed: &crate::branch::Closed,
) -> Result<Option<Status>, Error> {
    let Some(charter) = record.charters.get(cluster) else {
        return Ok(None);
    };
    for placed in unproven(record, cluster, platform) {
        let branch = branch(branch_prefix, placed);
        match closed.branch(host, &branch).await? {
            // A proof merged before that the record no longer holds, since
            // main was reset or the proof reverted, is made again: the
            // record, read above, is what says whether it is proven.
            crate::branch::Branch::Free
            | crate::branch::Branch::Orphan
            | crate::branch::Branch::Merged(_) => {}
            crate::branch::Branch::Open(found) => {
                // Only Tenir's own pull request is Tenir's to merge.
                if found.gate == Gate::Passed && charter.bot.matches(&found.author) {
                    let revision = host.merge(&found.change).await?;
                    return Ok(Some(Status::Merged {
                        change: found.change.number,
                        revision: revision.0,
                    }));
                }
                return Ok(Some(Status::Waiting {
                    change: found.change.number,
                    title: found.title,
                    gate: found.gate,
                }));
            }
            // What a person closed stays closed.
            crate::branch::Branch::Closed(_) => continue,
        }
        if held.contains_key(&stem(placed)) {
            continue;
        }
        let plans = plans(record, cluster, placed).map_err(Error::Change)?;
        let (outcomes, opened) = match proofs
            .outcomes(&placed.workload, &stem(placed), plans, scenarios)
            .await
        {
            Ok(ended) => ended,
            Err(going_on) => return Ok(Some(going_on)),
        };
        let entry = evidence(placed, charter, &outcomes, opened);
        let id = execute::entry_id(record, cluster, &stem(placed));
        let path = RecordPath::ChangelogEntry {
            cluster: cluster.clone(),
            entry: id,
        }
        .to_string();
        let text = serde_saphyr::to_string(&entry).map_err(|e| Error::Change(e.to_string()))?;
        let kept = entry.outcome == Some(Outcome::Done);
        let title = format!(
            "{} {} its scenarios on {cluster}",
            placed.workload,
            if kept { "passes" } else { "fails" }
        );
        let body = std::iter::once(format!(
            "Tenir ran the scenarios of `{}` at `{}`.",
            placed.workload, placed.image
        ))
        .chain(entry.steps.iter().map(|s| format!("- {}", s.summary)))
        .collect::<Vec<_>>()
        .join("\n");
        let change = crate::branch::open(
            host,
            NewChange {
                branch,
                title: title.clone(),
                body,
                files: [(path, Some(text.into_bytes()))].into(),
            },
        )
        .await?;
        proofs.stop().await;
        return Ok(Some(Status::Opened {
            change: change.number,
            title,
        }));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scenario(runs: Option<u32>, check: Check) -> Scenario {
        Scenario {
            kind: tenir_record::scenario::ScenarioKind::Scenario,
            version: Version::V1alpha1,
            goal: Some("Write the notes".into()),
            messages: None,
            during: None,
            settings: Default::default(),
            runs,
            request: None,
            steps: Vec::new(),
            check: Some(check),
        }
    }

    fn result(outcome: RunOutcome, code: Option<i32>, output: &str) -> RunResult {
        let mut result: RunResult = serde_json::from_value(serde_json::json!({
            "workload": "growth/notes", "run": "20261120t070003-7f3a", "outcome": "exited",
            "exitCode": null, "exitCodeFrom": crate::run::EXIT_CODE_FROM,
            "readyAfterSeconds": null, "ranForSeconds": null, "cpuSeconds": 0.0,
            "peakMemoryBytes": 0, "usageComplete": false, "refusedHosts": [],
            "scenario": null, "logTail": "",
        }))
        .expect("a run result");
        result.outcome = outcome;
        result.exit_code = code;
        result.output = output.into();
        result
    }

    #[test]
    fn the_pass_rule_gives_the_runs_and_the_share_that_must_pass() {
        let four_of_five = PassRule { passes: 4, runs: 5 };
        let s = scenario(None, Check::ExitCode(0));
        assert_eq!(counts(&s, Some(four_of_five)), (5, 4));
        // A scenario's own number of runs keeps the workload's share,
        // rounded up.
        assert_eq!(
            counts(&scenario(Some(3), Check::ExitCode(0)), Some(four_of_five)),
            (3, 3)
        );
        assert_eq!(
            counts(&scenario(Some(10), Check::ExitCode(0)), Some(four_of_five)),
            (10, 8)
        );
        assert_eq!(
            counts(
                &scenario(Some(2), Check::ExitCode(0)),
                Some(PassRule { passes: 1, runs: 2 })
            ),
            (2, 1)
        );
        // Without a rule, every run must pass.
        assert_eq!(counts(&scenario(Some(3), Check::ExitCode(0)), None), (3, 3));
        assert_eq!(counts(&s, None), (1, 1));

        assert!(kept(4, 4));
        assert!(kept(5, 4));
        assert!(!kept(3, 4));
    }

    #[test]
    fn a_run_passes_its_check() {
        let exited = result(RunOutcome::Exited, Some(0), "## Release 1.2\n- fixes\n");
        assert!(judge(&Check::ExitCode(0), &exited, None).0);
        assert!(!judge(&Check::ExitCode(3), &exited, None).0);
        // The pattern is matched line by line.
        assert!(judge(&Check::Output("^## Release".into()), &exited, None).0);
        assert!(!judge(&Check::Output("^Nothing".into()), &exited, None).0);
        // A run that did not exit passes nothing.
        let late = result(RunOutcome::Deadline, None, "## Release");
        assert!(!judge(&Check::ExitCode(0), &late, None).0);
        assert!(!judge(&Check::Output("Release".into()), &late, None).0);

        let check = Check::Command(vec!["test".into(), "-s".into(), "NOTES.md".into()]);
        let ran = |code| {
            Ok(Ran {
                exit_code: code,
                stdout: String::new(),
                stderr: String::new(),
            })
        };
        assert!(judge(&check, &exited, Some(&ran(0))).0);
        let (passed, evidence) = judge(&check, &exited, Some(&ran(1)));
        assert!(!passed);
        assert!(evidence.contains("exited with 1"), "{evidence}");
        assert!(!judge(&check, &exited, Some(&Err("refused".into()))).0);
        assert!(!judge(&check, &exited, None).0);
    }

    #[test]
    fn scenario_tasks_stay_apart_from_the_workload_s_runs() {
        let workload = WorkloadRef {
            team: Name::new("growth").unwrap(),
            name: Name::new("release-notes").unwrap(),
        };
        let a = tag(&workload, &Name::new("weekly").unwrap());
        let b = tag(&workload, &Name::new("monthly").unwrap());
        assert_ne!(a, b);
        assert!(a.starts_with("release-notes-s"), "{a}");
        assert!(a.len() <= 42);
        let long = WorkloadRef {
            team: Name::new("growth").unwrap(),
            name: Name::new("n".repeat(42)).unwrap(),
        };
        assert!(tag(&long, &Name::new("weekly").unwrap()).len() <= 42);
    }

    #[test]
    fn a_scenario_s_suffix_is_one_a_name_may_end_in() {
        let workload = WorkloadRef {
            team: Name::new("growth").unwrap(),
            name: Name::new("nightly--x").unwrap(),
        };
        let a = suffix(&workload, &Name::new("weekly").unwrap());
        let b = suffix(&workload, &Name::new("monthly").unwrap());
        assert_ne!(a, b);
        assert_eq!(a.len(), 7);
        assert!(tenir_record::actor::is_suffix(&format!(
            "{a}-20261120t070003-7f3a"
        )));
        assert!(tag(&workload, &Name::new("weekly").unwrap()).ends_with(&a));
    }
}
