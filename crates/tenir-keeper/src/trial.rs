// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The trial: a declared image wrapped and run once, under the charter's
//! draft allocation and with only the reach its owner named, so that the
//! draft rests on measurement. A trial spans ticks. Each tick finds the
//! declaration's Jobs in Tenir's namespace by their labels and moves it one
//! step: the wrap, which also inspects the image, then the run. Trials run in
//! an atespace of their own, which no team's sync cleans, and without
//! credentials, because a team's grant comes with its materialised workload.
//!
//! On a cluster without a platform there is nothing to run on: the draft then
//! rests on inspection alone, read without credentials, and the trial waits
//! for the build.
//!
//! An agent's image is not wrapped and not run yet: a Job of the same shape
//! as the wrap's stages it, copying it into the charter's registry by its
//! digest and inspecting it, and the draft rests on that inspection. It
//! needs no platform. A charter that names no registry gets what a task gets
//! there: inspection alone, and the image is not copied.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{Node, Pod};
use kube::api::{ListParams, LogParams};
use serde_json::json;
use sha2::{Digest, Sha256};
use tenir_ax::{Ax, AxApi, Gateway, Repository, Workspace};
use tenir_charter::{models, services};
use tenir_cluster::jobs::{JobState, result_of};
use tenir_cluster::{Reader, Writer};
use tenir_oci::registry::CredentialSource;
use tenir_oci::wrap::Endpoint;
use tenir_packs::mirror;
use tenir_packs::render::TaskTemplate;
use tenir_record::charter::{Charter, DRAFT, WorkloadType};
use tenir_record::platform::{Parameter, Platform};
use tenir_record::{Name, Snapshot};

use crate::declare::Declaration;
use crate::draft::Found;
use crate::run::RunResult;
use crate::wrap::{
    JOB_LABEL, StageJob, WrapJob, job as wrap_job, result as wrap_result, stage_job, stage_result,
};

/// What the draft of an agent says when the charter names no registry, as
/// a task's says it could not wrap the image there.
pub const NO_REGISTRY_FOR_AGENTS: &str = "The charter names no registry, so Tenir did not stage the image: the draft names it where its owner keeps it, pinned by its digest, and the cluster's nodes pull it from there.";

/// What a log or an error says, ready for a fenced block on a pull request:
/// it does not close the fence, a line a Job that tried twice printed twice
/// is said once, and it is cut at [`STAGE_TAIL_CHARS_MAX`] characters. A
/// text with nothing in it gives an empty string.
pub fn fenced_tail(text: &str) -> String {
    // What the log says may hold what the image's config says.
    let text = text.replace("```", "'''");
    let mut lines: Vec<&str> = Vec::new();
    for line in text.lines() {
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
    let mut tail = lines.join("\n");
    if let Some((at, _)) = tail.char_indices().nth(STAGE_TAIL_CHARS_MAX) {
        tail.truncate(at);
        tail.push('…');
    }
    if tail.trim().is_empty() {
        tail.clear();
    }
    tail
}

/// The most characters said on the pull request of a failed stage's log.
/// What is kept is the start of the log's last five lines, each line once,
/// cut at this many characters (see [`fenced_tail`]).
pub const STAGE_TAIL_CHARS_MAX: usize = 4000;

/// The most bytes of the stage pod's log the keeper reads.
pub const STAGE_LOG_BYTES_MAX: i64 = 4 << 20;

/// The label that ties a Job to the declaration's pull request.
pub const DECLARATION_LABEL: &str = "tenir.dev/declaration";
/// Where every trial's task, gateway and workspace go: one of the atespaces
/// Tenir names itself ([`tenir_record::actor::TENIR_ATESPACES`]).
pub const TRIAL_ATESPACE: &str = tenir_record::actor::TRIAL_ATESPACE;
/// A run's task is the template's name and a run id of 20 characters.
const MAX_TRIAL_NAME: usize = 42;

#[derive(Debug, Clone)]
pub struct TrialSettings {
    /// Tenir's namespace, where the trial's Jobs run.
    pub namespace: String,
    /// Tenir's own image, which wraps and drives the run.
    pub tenir_image: String,
    /// Where the keeper reaches a registry elsewhere than at its name, as in
    /// kind, for its own reads of a declared image.
    pub endpoints: Vec<Endpoint>,
    /// Where the trial's Jobs reach a registry elsewhere than at its name,
    /// inside the cluster. The keeper's Deployment sets both to its
    /// `--registry-endpoint`; a keeper outside the cluster, as in the suite,
    /// reaches the registry at its name, and its Jobs do not.
    pub job_endpoints: Vec<Endpoint>,
    /// AX's address for the keeper's own calls.
    pub ax: String,
    /// AX's address for the trial's run driver, inside the cluster.
    pub job_ax: String,
    pub service_account: String,
    pub wrap_memory: String,
    /// How long a trial may run when the declaration names no finish time.
    pub deadline: Duration,
    /// The runner layer the wrap Jobs append, instead of this release's
    /// AX pack's: for a cluster that two releases share in a test.
    pub runner_layer: Option<tenir_record::values::ImageRef>,
    /// What the keeper reads a declared image with: the registry's read
    /// credentials, from the Secret the charter names for them.
    pub registry_read: CredentialSource,
}

impl TrialSettings {
    pub fn new(tenir_image: impl Into<String>, ax: impl Into<String>) -> Self {
        let ax = ax.into();
        Self {
            namespace: "tenir-system".into(),
            tenir_image: tenir_image.into(),
            endpoints: Vec::new(),
            job_endpoints: Vec::new(),
            job_ax: ax.clone(),
            ax,
            service_account: "tenir-trial".into(),
            wrap_memory: "1Gi".into(),
            deadline: Duration::from_secs(900),
            runner_layer: None,
            registry_read: CredentialSource::None,
        }
    }
}

/// Where a declaration's trial is.
#[derive(Debug, Clone, PartialEq)]
pub enum Progress {
    Wrapping,
    /// An agent's image is being copied into the charter's registry.
    Staging,
    Running,
    /// What the trial found, for the draft.
    Done(Box<Found>),
}

/// Where the wrap of an accepted workload's image is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wrap {
    Running,
    Wrapped(Box<tenir_oci::Wrapped>),
    Failed(String),
}

/// The label that ties a wrap Job to the workload it places.
pub const PLACING_LABEL: &str = "tenir.dev/placing";

/// What the keeper holds to try declarations, as an object it can keep
/// without knowing the cluster's adapters.
pub trait Trials: Send + Sync {
    /// Wraps an accepted workload's image to place it: the wrap Job,
    /// labelled with `key`, `<team>.<name>`.
    fn wrap<'a>(
        &'a self,
        key: &'a str,
        image: &'a str,
        record: &'a Snapshot,
        cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Wrap> + Send + 'a>>;
    /// Deletes the wrap Job of `key`.
    fn clean_wrap<'a>(&'a self, key: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
    fn advance<'a>(
        &'a self,
        declaration: &'a Declaration,
        record: &'a Snapshot,
        cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Progress> + Send + 'a>>;
    /// Deletes the trial's Jobs and AX objects, once its card is posted.
    fn clean<'a>(
        &'a self,
        declaration: &'a Declaration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
    /// Where the trial Job of a declared agent is, the Job that calls its
    /// draft version through the door (`crate::agent_trial`), for the draft
    /// `trial`, the hash of the entry it tries: a Job of another draft is
    /// deleted and reads as not started. `None` for trials that run no
    /// agent's trial, whose agents are drafted from their inspection alone,
    /// as before the trial was built; the cluster's trials run it.
    fn agent_trial<'a>(
        &'a self,
        _declaration: &'a Declaration,
        _trial: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<AgentRun>> + Send + 'a>> {
        Box::pin(async { None })
    }
    /// Starts the trial Job of a declared agent, labelled with the hash of
    /// the draft it tries.
    fn start_agent_trial<'a>(
        &'a self,
        _job: &'a Job,
        _trial: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async { Err("these trials run no agent's trial".to_owned()) })
    }
    /// Whether the guard on the keeper's right to start a trial's Job in
    /// `team`'s runs namespace is on the cluster: the policy that admits
    /// from the keeper only the trial's own Job there, and its binding. The
    /// keeper starts no trial without it, and the error says, in plain
    /// words, what is missing.
    fn agent_trial_guard<'a>(
        &'a self,
        _team: &'a tenir_record::Name,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async { Err("these trials start no agent's trial".to_owned()) })
    }
    /// Deletes a declared agent's trial Jobs, with their pods.
    fn clean_agent_trial<'a>(
        &'a self,
        _declaration: &'a Declaration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
    /// Deletes the trial Jobs of declaration `number` in `team`'s runs
    /// namespace, with their pods: for a declaration that is closed or
    /// accepted, whose trial ends at once.
    fn end_agent_trial<'a>(
        &'a self,
        _team: &'a tenir_record::Name,
        _number: u64,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
    /// Whether these trials run agents' proofs: the cluster's do.
    fn runs_proofs(&self) -> bool {
        false
    }
    /// Where the proof Job of `version` of `workload`, a placed agent, is,
    /// for the proof `proof` ([`crate::agent_proof::Plan::key`]): a proof
    /// Job of the same version for another proof is deleted, and reads as
    /// not started; another version's Job is left alone. `None` for trials
    /// that run no agent's proof.
    fn agent_proof<'a>(
        &'a self,
        _workload: &'a tenir_record::values::WorkloadRef,
        _version: &'a tenir_record::Name,
        _proof: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<ProofRun>> + Send + 'a>> {
        Box::pin(async { None })
    }
    /// The Jobs labelled as proofs that have not ended in the runs
    /// namespaces of `teams`: the agent and the version each names, and the
    /// proof it carries, when it carries the proof's annotation; or why they
    /// cannot be read. One proof's Job runs at a time for the whole
    /// platform.
    fn running_proofs<'a>(&'a self, _teams: &'a [tenir_record::Name]) -> RunningProofs<'a> {
        Box::pin(async { Ok(Vec::new()) })
    }
    /// Starts the proof Job of a placed agent, annotated with its proof.
    fn start_agent_proof<'a>(
        &'a self,
        _job: &'a Job,
        _proof: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async { Err("these trials run no agent's proof".to_owned()) })
    }
    /// Deletes the proof Jobs of `version` of `workload`, with their pods.
    fn clean_agent_proof<'a>(
        &'a self,
        _workload: &'a tenir_record::values::WorkloadRef,
        _version: &'a tenir_record::Name,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
}

/// A Job labelled as a proof that has not ended ([`Trials::running_proofs`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningProof {
    pub workload: tenir_record::values::WorkloadRef,
    pub version: tenir_record::Name,
    /// The proof it carries in its annotation
    /// ([`crate::agent_proof::PROOF_ANNOTATION`]): a Job without it is no
    /// proof of the keeper's.
    pub proof: Option<String>,
}

/// The Jobs labelled as proofs that have not ended, or why they cannot be
/// read.
pub type RunningProofs<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<RunningProof>, String>> + Send + 'a>>;

/// Where a placed agent's proof Job is.
#[derive(Debug, Clone, PartialEq)]
pub enum ProofRun {
    /// No Job of this proof's.
    NotStarted,
    /// Its Job is there, and its pod has started no container yet.
    Pending,
    Running,
    /// The Job ended: what it printed, when its line reads, or why nothing
    /// can be read of it.
    Ended(Result<crate::agent_proof::Seen, String>),
}

/// Where a declared agent's trial Job is.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentRun {
    /// No Job of this draft's.
    NotStarted,
    /// Its Job is there, and its pod has started no container yet: the
    /// image has not run.
    Pending,
    Running,
    /// The Job ended: what it printed, when its line reads, or why nothing
    /// can be read of it.
    Ended(Result<crate::agent_trial::Seen, String>),
}

/// Where a Job the keeper reads the termination message of is.
enum JobRead {
    /// Its pod has started no container yet.
    Pending,
    Running,
    /// It ended: its containers' termination messages, and Kubernetes'
    /// reason and message when the Job failed.
    Ended {
        log: String,
        failed: Option<(String, String)>,
    },
}

/// The annotation that names the draft an agent's trial Job tries.
pub const AGENT_TRIAL_ANNOTATION: &str = "tenir.dev/trial-of";

/// Trials on the cluster the keeper runs in.
pub struct ClusterTrials {
    pub reader: Reader,
    pub writer: Writer,
    pub settings: TrialSettings,
}

/// The trial's name: the workload's, cut short, its pull request's number
/// and `-trial`, at most `MAX_TRIAL_NAME` characters. Two teams'
/// declarations of one name have trials of their own.
pub fn trial_name(declaration: &Declaration) -> String {
    let end = format!("-{}-trial", declaration.change.number);
    let name = declaration.workload.name.as_str();
    let short = &name[..name.len().min(MAX_TRIAL_NAME.saturating_sub(end.len()))];
    format!("{}{end}", short.trim_end_matches('-'))
}

/// What follows the workload's name and `--` in the actor of a trial's run,
/// before the run's id: `t` and the declaration's pull request's number. The
/// actor is `<workload>--t<number>-<run id>`, the workload's name whole;
/// the trial's own name, which is cut, names its gateway and
/// workspace and no actor.
pub fn actor_suffix(declaration: &Declaration) -> String {
    format!("t{}", declaration.change.number)
}

fn kind(job: &Job) -> Option<&str> {
    job.metadata
        .labels
        .as_ref()
        .and_then(|l| l.get(JOB_LABEL))
        .map(String::as_str)
}

fn done(notes: Vec<String>) -> Progress {
    Progress::Done(Box::new(Found {
        notes,
        ..Found::default()
    }))
}

/// The platform's components that a trial runs on, when they are built.
fn pool(platform: Option<&Platform>) -> Option<(String, String)> {
    let platform = platform?;
    let built = |pack: &str| {
        platform
            .components
            .iter()
            .any(|c| c.pack.as_str() == pack && c.change.is_none())
    };
    if !(built("agent-substrate") && built("ax") && built("worker-pool")) {
        return None;
    }
    let component = platform
        .components
        .iter()
        .find(|c| c.pack.as_str() == "worker-pool")?;
    let namespace = match component.parameters.get("namespace") {
        Some(Parameter::Text(namespace)) => namespace.clone(),
        _ => "tenir-workers".into(),
    };
    Some((namespace, component.name.to_string()))
}

/// The labels of the declaration's Jobs.
fn labels(declaration: &Declaration, job: &str) -> Vec<(String, String)> {
    vec![
        (
            DECLARATION_LABEL.into(),
            declaration.change.number.to_string(),
        ),
        (JOB_LABEL.into(), job.into()),
    ]
}

fn short_hash(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .take(5)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The trial's unstructured output is for the card, not for parsing. Redact
/// the complete text before selecting lines (a credential can span lines).
pub(crate) fn no_result_note(log: &str) -> String {
    let text = tenir_secrets::filter(log).text;
    let tail: Vec<_> = text.lines().rev().take(10).collect();
    let excerpt = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
    format!("The trial wrote no result:\n\n```text\n{excerpt}\n```")
}

impl ClusterTrials {
    async fn jobs(&self, declaration: &Declaration) -> Result<Vec<Job>, String> {
        let params = ListParams::default().labels(&format!(
            "{DECLARATION_LABEL}={}",
            declaration.change.number
        ));
        self.reader
            .list_in::<Job>(&self.settings.namespace, &params)
            .await
            .map(|list| list.items)
            .map_err(|e| e.to_string())
    }

    /// The log of a Job's pods.
    async fn log(&self, job: &Job) -> String {
        self.log_within(job, LogParams::default()).await
    }

    /// The log of a Job's pods, each read with `params`.
    async fn log_within(&self, job: &Job, params: LogParams) -> String {
        let log_params = params;
        let name = job.metadata.name.clone().unwrap_or_default();
        let params = ListParams::default().labels(&format!("job-name={name}"));
        let Ok(pods) = self
            .reader
            .list_in::<Pod>(&self.settings.namespace, &params)
            .await
        else {
            return String::new();
        };
        let mut text = String::new();
        for pod in pods.items {
            let pod = pod.metadata.name.unwrap_or_default();
            if let Ok(log) = self
                .reader
                .logs(&self.settings.namespace, &pod, &log_params)
                .await
            {
                text.push_str(&log);
            }
        }
        text
    }

    async fn architecture(&self) -> Result<String, String> {
        let nodes = self
            .reader
            .list::<Node>(&ListParams::default())
            .await
            .map_err(|e| e.to_string())?;
        nodes
            .items
            .iter()
            .find_map(|n| {
                n.status
                    .as_ref()?
                    .node_info
                    .as_ref()
                    .map(|i| i.architecture.clone())
            })
            .ok_or_else(|| "the cluster has no node".to_owned())
    }

    /// Inspection alone, with the registry's pull credentials, for a draft
    /// without a trial.
    async fn inspected(&self, declaration: &Declaration, note: String) -> Progress {
        let mut notes = vec![note];
        let mut unread = None;
        let inspection = match self.architecture().await {
            Ok(architecture) => {
                let (image, read, endpoints) = (
                    &declaration.image,
                    &self.settings.registry_read,
                    &self.settings.endpoints,
                );
                let inspected = match declaration.declared.workload_type {
                    WorkloadType::Agent => {
                        tenir_oci::inspect::inspect_agent(image, &architecture, read, endpoints)
                            .await
                    }
                    WorkloadType::Task => {
                        tenir_oci::inspect(image, &architecture, read, endpoints).await
                    }
                    WorkloadType::Model => return done(vec![models::NOT_READY.into()]),
                    WorkloadType::Service => return done(vec![services::NOT_READY.into()]),
                };
                match inspected {
                    Ok(inspection) => Some(inspection),
                    Err(e) => {
                        let why = match declaration.declared.workload_type {
                            WorkloadType::Agent => {
                                // What the image's config says reaches the
                                // comment fenced and cut, as the stage's log does.
                                let said: String = e
                                    .to_string()
                                    .chars()
                                    .take(STAGE_TAIL_CHARS_MAX + 1)
                                    .collect();
                                format!(
                                    "Tenir could not read the image:\n\n```text\n{}\n```",
                                    fenced_tail(&format!("{said}."))
                                )
                            }
                            WorkloadType::Task | WorkloadType::Model | WorkloadType::Service => {
                                format!("Tenir could not read the image: {e}.")
                            }
                        };
                        notes.push(why.clone());
                        unread = Some(why);
                        None
                    }
                }
            }
            Err(e) => {
                notes.push(format!("Tenir could not read the cluster's nodes: {e}."));
                None
            }
        };
        Progress::Done(Box::new(Found {
            inspection,
            notes,
            unread,
            ..Found::default()
        }))
    }

    /// An agent's image staged into the charter's registry and inspected,
    /// one step on each tick: no wrap, no run.
    async fn stage(
        &self,
        declaration: &Declaration,
        record: &Snapshot,
        cluster: &Name,
    ) -> Progress {
        let Some(charter) = record.charters.get(cluster) else {
            return done(vec!["The cluster has no charter.".into()]);
        };
        let Some(registry) = charter.registry() else {
            return self
                .inspected(declaration, NO_REGISTRY_FOR_AGENTS.into())
                .await;
        };
        let jobs = match self.jobs(declaration).await {
            Ok(jobs) => jobs,
            Err(e) => return done(vec![format!("Tenir could not read its Jobs: {e}.")]),
        };
        let Some(job) = jobs.iter().find(|j| kind(j) == Some("stage")) else {
            let architecture = match self.architecture().await {
                Ok(architecture) => architecture,
                Err(e) => {
                    return done(vec![format!(
                        "Tenir could not read the cluster's nodes: {e}."
                    )]);
                }
            };
            let labels = labels(declaration, "stage");
            let job = stage_job(&StageJob {
                namespace: &self.settings.namespace,
                tenir: &self.settings.tenir_image,
                image: &declaration.image,
                to: registry.wraps().as_str(),
                architecture: &architecture,
                credential: registry.push_secret(),
                pull_secret: registry.pull_secret(),
                endpoints: &self.settings.job_endpoints,
                memory: &self.settings.wrap_memory,
                labels: &labels,
            });
            return match self.writer.start_job(&self.settings.namespace, &job).await {
                Ok(_) => Progress::Staging,
                Err(e) => done(vec![format!("Tenir could not start the stage: {e}.")]),
            };
        };
        match result_of(job).state {
            JobState::Running => Progress::Staging,
            JobState::Failed { .. } | JobState::Succeeded => {
                // The stage prints an inspection within an agent's bounds:
                // a longer log is read only up to this, and does not parse.
                let params = LogParams {
                    limit_bytes: Some(STAGE_LOG_BYTES_MAX),
                    ..LogParams::default()
                };
                match stage_result(&self.log_within(job, params).await) {
                    Ok(staged) => Progress::Done(Box::new(Found {
                        inspection: Some(staged.inspection),
                        staged: Some(staged.staged),
                        ..Found::default()
                    })),
                    Err(tail) => {
                        let tail = fenced_tail(&tail);
                        let why = if tail.is_empty() {
                            format!(
                                "Tenir could not stage the image into {}: the stage Job ended with no log.",
                                registry.wraps()
                            )
                        } else {
                            format!(
                                "Tenir could not stage the image into {}:\n\n```text\n{tail}\n```",
                                registry.wraps()
                            )
                        };
                        Progress::Done(Box::new(Found {
                            notes: vec![why.clone()],
                            unread: Some(why),
                            ..Found::default()
                        }))
                    }
                }
            }
        }
    }

    async fn advance(
        &self,
        declaration: &Declaration,
        record: &Snapshot,
        cluster: &Name,
    ) -> Progress {
        match declaration.declared.workload_type {
            WorkloadType::Agent => return self.stage(declaration, record, cluster).await,
            WorkloadType::Task => {}
            WorkloadType::Model => return done(vec![models::NOT_READY.into()]),
            WorkloadType::Service => return done(vec![services::NOT_READY.into()]),
        }
        let Some(charter) = record.charters.get(cluster) else {
            return done(vec!["The cluster has no charter.".into()]);
        };
        let Some((pool_namespace, pool)) = pool(record.platforms.get(cluster)) else {
            return self
                .inspected(
                    declaration,
                    "The cluster has no platform yet, so Tenir did not try the image: the trial runs after the build.".into(),
                )
                .await;
        };
        let Some(registry) = charter.registry() else {
            return self
                .inspected(
                    declaration,
                    "The charter names no registry for wrapped images, so Tenir could not wrap or try the image.".into(),
                )
                .await;
        };
        let jobs = match self.jobs(declaration).await {
            Ok(jobs) => jobs,
            Err(e) => return done(vec![format!("Tenir could not read its Jobs: {e}.")]),
        };
        let architecture = match self.architecture().await {
            Ok(architecture) => architecture,
            Err(e) => {
                return done(vec![format!(
                    "Tenir could not read the cluster's nodes: {e}."
                )]);
            }
        };

        let Some(wrap) = jobs.iter().find(|j| kind(j) == Some("wrap")) else {
            let Some(runner) = self.settings.runner_layer.clone().or_else(|| {
                tenir_packs::Index::builtin().ok().and_then(|packs| {
                    packs
                        .get("ax")
                        .and_then(|p| p.images.get("runnerLayer"))
                        .cloned()
                })
            }) else {
                return done(vec!["This release's AX pack has no runner layer.".into()]);
            };
            let runner = mirror::pulled(&runner, registry.mirror());
            let labels = labels(declaration, "wrap");
            let job = wrap_job(&WrapJob {
                namespace: &self.settings.namespace,
                tenir: &self.settings.tenir_image,
                image: &declaration.image,
                runner: &runner,
                to: registry.wraps().as_str(),
                architecture: &architecture,
                credential: registry.push_secret(),
                pull_secret: registry.pull_secret(),
                endpoints: &self.settings.job_endpoints,
                memory: &self.settings.wrap_memory,
                labels: &labels,
            });
            return match self.writer.start_job(&self.settings.namespace, &job).await {
                Ok(_) => Progress::Wrapping,
                Err(e) => done(vec![format!("Tenir could not start the wrap: {e}.")]),
            };
        };
        let wrapped = match result_of(wrap).state {
            JobState::Running => return Progress::Wrapping,
            JobState::Failed { .. } | JobState::Succeeded => {
                match wrap_result(&self.log(wrap).await) {
                    Ok(wrapped) => wrapped,
                    Err(tail) => {
                        let why =
                            format!("Tenir could not wrap the image:\n\n```text\n{tail}\n```");
                        return Progress::Done(Box::new(Found {
                            notes: vec![why.clone()],
                            unread: Some(why),
                            ..Found::default()
                        }));
                    }
                }
            }
        };

        let mut notes = Vec::new();
        if declaration.declared.reach.model.is_some() {
            notes.push("The model credential is not injected in the trial: the team's grant comes with the workload.".to_owned());
        }
        let Some(trial) = jobs.iter().find(|j| kind(j) == Some("trial")) else {
            return match self
                .start_trial(
                    declaration,
                    charter,
                    &wrapped.wrapped,
                    wrapped.inspection.argv(),
                    &pool_namespace,
                    &pool,
                )
                .await
            {
                Ok(()) => Progress::Running,
                Err(e) => Progress::Done(Box::new(Found {
                    inspection: Some(wrapped.inspection),
                    wrapped: Some(wrapped.wrapped),
                    staged: None,
                    notes: vec![format!("Tenir could not start the trial: {e}.")],
                    result: None,
                    unread: None,
                })),
            };
        };
        let found = result_of(trial);
        if found.state == JobState::Running {
            return Progress::Running;
        }
        let result = found
            .result
            .and_then(|value| serde_json::from_value::<RunResult>(value).ok());
        if result.is_none() {
            let log = self.log(trial).await;
            notes.push(no_result_note(&log));
        }
        Progress::Done(Box::new(Found {
            inspection: Some(wrapped.inspection),
            wrapped: Some(wrapped.wrapped),
            staged: None,
            result,
            notes,
            unread: None,
        }))
    }

    async fn start_trial(
        &self,
        declaration: &Declaration,
        charter: &Charter,
        image: &str,
        command: Vec<String>,
        pool_namespace: &str,
        pool: &str,
    ) -> Result<(), String> {
        let name = trial_name(declaration);
        let reach = &declaration.declared.reach;
        let mut hosts: Vec<String> = reach
            .hosts
            .iter()
            .map(|h| h.as_str().to_owned())
            .chain(reach.repositories.iter().map(|r| r.host().to_owned()))
            .collect();
        hosts.sort();
        hosts.dedup();
        let ax = Ax::connect(&self.settings.ax)
            .await
            .map_err(|e| e.to_string())?;
        ax.ensure_gateway(&Gateway {
            atespace: TRIAL_ATESPACE.into(),
            name: name.clone(),
            https_hosts: hosts,
            injected: Vec::new(),
        })
        .await
        .map_err(|e| e.to_string())?;
        let workspace = if reach.repositories.is_empty() {
            None
        } else {
            let repositories: Vec<Repository> = reach
                .repositories
                .iter()
                .map(|r| Repository {
                    url: r.as_str().to_owned(),
                    reference: String::new(),
                    dir: String::new(),
                })
                .collect();
            let urls: Vec<&str> = reach.repositories.iter().map(|r| r.as_str()).collect();
            let workspace = format!("{name}-{}", short_hash(&urls.join("\n")));
            ax.ensure_workspace(&Workspace {
                atespace: TRIAL_ATESPACE.into(),
                name: workspace.clone(),
                repositories,
                files: Vec::new(),
            })
            .await
            .map_err(|e| e.to_string())?;
            Some(workspace)
        };
        let draft = charter
            .allocations
            .get(&Name::new(DRAFT).map_err(|e| e.to_string())?);
        let template = TaskTemplate {
            atespace: TRIAL_ATESPACE.into(),
            name: name.clone(),
            image: image.to_owned(),
            command,
            env: Default::default(),
            workspace,
            gateway: Some(name),
            debug: false,
            goal: None,
            cpu: Some(draft.map_or("1".into(), |a| a.cpu.as_str().to_owned())),
            memory: Some(draft.map_or("2Gi".into(), |a| a.memory.as_str().to_owned())),
        };
        let deadline = declaration
            .declared
            .run
            .finish_within
            .as_ref()
            .map_or(self.settings.deadline.as_secs(), |d| d.seconds());
        let job = trial_job(&TrialJob {
            settings: &self.settings,
            declaration,
            template: &template,
            deadline,
            pool_namespace,
            pool,
        });
        self.writer
            .start_job(&self.settings.namespace, &job)
            .await
            .map(drop)
            .map_err(|e| e.to_string())
    }

    async fn clean(&self, declaration: &Declaration) {
        if let Ok(jobs) = self.jobs(declaration).await {
            for job in jobs {
                let name = job.metadata.name.unwrap_or_default();
                let _ = self
                    .writer
                    .delete_job(&self.settings.namespace, &name)
                    .await;
            }
        }
        if let Ok(ax) = Ax::connect(&self.settings.ax).await {
            let name = trial_name(declaration);
            let _ = ax.delete_gateway(TRIAL_ATESPACE, &name).await;
            if let Ok(workspaces) = ax.list_workspaces(TRIAL_ATESPACE).await {
                for workspace in workspaces
                    .iter()
                    .filter(|w| w.starts_with(&format!("{name}-")))
                {
                    let _ = ax.delete_workspace(TRIAL_ATESPACE, workspace).await;
                }
            }
        }
    }
}

impl ClusterTrials {
    async fn wrap(&self, key: &str, image: &str, record: &Snapshot, cluster: &Name) -> Wrap {
        let Some(registry) = record.charters.get(cluster).and_then(|c| c.registry()) else {
            return Wrap::Failed("the charter names no registry for wrapped images".into());
        };
        let params = ListParams::default().labels(&format!("{PLACING_LABEL}={key}"));
        let jobs = match self
            .reader
            .list_in::<Job>(&self.settings.namespace, &params)
            .await
        {
            Ok(list) => list.items,
            Err(e) => return Wrap::Failed(format!("reading the wrap Jobs: {e}")),
        };
        // A wrap of another image for the same workload is stale.
        let wanted = |job: &Job| {
            job.metadata
                .annotations
                .as_ref()
                .and_then(|a| a.get("tenir.dev/image"))
                .is_some_and(|i| i == image)
        };
        for stale in jobs.iter().filter(|j| !wanted(j)) {
            let name = stale.metadata.name.clone().unwrap_or_default();
            let _ = self
                .writer
                .delete_job(&self.settings.namespace, &name)
                .await;
        }
        let Some(job) = jobs.iter().find(|j| wanted(j)) else {
            let architecture = match self.architecture().await {
                Ok(architecture) => architecture,
                Err(e) => return Wrap::Failed(format!("the cluster's nodes: {e}")),
            };
            let Some(runner) = self.settings.runner_layer.clone().or_else(|| {
                tenir_packs::Index::builtin().ok().and_then(|packs| {
                    packs
                        .get("ax")
                        .and_then(|p| p.images.get("runnerLayer"))
                        .cloned()
                })
            }) else {
                return Wrap::Failed("this release's AX pack has no runner layer".into());
            };
            let runner = mirror::pulled(&runner, registry.mirror());
            let labels = vec![(PLACING_LABEL.to_owned(), key.to_owned())];
            let mut job = wrap_job(&WrapJob {
                namespace: &self.settings.namespace,
                tenir: &self.settings.tenir_image,
                image,
                runner: &runner,
                to: registry.wraps().as_str(),
                architecture: &architecture,
                credential: registry.push_secret(),
                pull_secret: registry.pull_secret(),
                endpoints: &self.settings.job_endpoints,
                memory: &self.settings.wrap_memory,
                labels: &labels,
            });
            job.metadata
                .annotations
                .get_or_insert_with(Default::default)
                .insert("tenir.dev/image".into(), image.to_owned());
            return match self.writer.start_job(&self.settings.namespace, &job).await {
                Ok(_) => Wrap::Running,
                Err(e) => Wrap::Failed(format!("starting the wrap: {e}")),
            };
        };
        match result_of(job).state {
            JobState::Running => Wrap::Running,
            JobState::Failed { .. } | JobState::Succeeded => {
                match wrap_result(&self.log(job).await) {
                    Ok(wrapped) => Wrap::Wrapped(Box::new(wrapped)),
                    Err(tail) => Wrap::Failed(format!("the wrap failed: {tail}")),
                }
            }
        }
    }

    async fn clean_wrap(&self, key: &str) {
        let params = ListParams::default().labels(&format!("{PLACING_LABEL}={key}"));
        if let Ok(jobs) = self
            .reader
            .list_in::<Job>(&self.settings.namespace, &params)
            .await
        {
            for job in jobs.items {
                let name = job.metadata.name.unwrap_or_default();
                let _ = self
                    .writer
                    .delete_job(&self.settings.namespace, &name)
                    .await;
            }
        }
    }
}

impl Trials for ClusterTrials {
    fn wrap<'a>(
        &'a self,
        key: &'a str,
        image: &'a str,
        record: &'a Snapshot,
        cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Wrap> + Send + 'a>> {
        Box::pin(ClusterTrials::wrap(self, key, image, record, cluster))
    }

    fn clean_wrap<'a>(&'a self, key: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(ClusterTrials::clean_wrap(self, key))
    }

    fn advance<'a>(
        &'a self,
        declaration: &'a Declaration,
        record: &'a Snapshot,
        cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Progress> + Send + 'a>> {
        Box::pin(ClusterTrials::advance(self, declaration, record, cluster))
    }

    fn clean<'a>(
        &'a self,
        declaration: &'a Declaration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(ClusterTrials::clean(self, declaration))
    }

    fn agent_trial<'a>(
        &'a self,
        declaration: &'a Declaration,
        trial: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<AgentRun>> + Send + 'a>> {
        Box::pin(async move { Some(ClusterTrials::agent_trial(self, declaration, trial).await) })
    }

    fn start_agent_trial<'a>(
        &'a self,
        job: &'a Job,
        trial: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            let mut job = job.clone();
            job.metadata
                .annotations
                .get_or_insert_with(Default::default)
                .insert(AGENT_TRIAL_ANNOTATION.into(), trial.to_owned());
            let namespace = job.metadata.namespace.clone().unwrap_or_default();
            self.writer
                .start_job(&namespace, &job)
                .await
                .map(drop)
                .map_err(|e| e.to_string())
        })
    }

    fn agent_trial_guard<'a>(
        &'a self,
        team: &'a tenir_record::Name,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(ClusterTrials::agent_trial_guard(self, team))
    }

    fn clean_agent_trial<'a>(
        &'a self,
        declaration: &'a Declaration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(self.delete_agent_jobs(&declaration.workload.team, declaration.change.number))
    }

    fn end_agent_trial<'a>(
        &'a self,
        team: &'a tenir_record::Name,
        number: u64,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(self.delete_agent_jobs(team, number))
    }

    fn runs_proofs(&self) -> bool {
        true
    }

    fn agent_proof<'a>(
        &'a self,
        workload: &'a tenir_record::values::WorkloadRef,
        version: &'a tenir_record::Name,
        proof: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<ProofRun>> + Send + 'a>> {
        Box::pin(
            async move { Some(ClusterTrials::agent_proof(self, workload, version, proof).await) },
        )
    }

    fn running_proofs<'a>(&'a self, teams: &'a [tenir_record::Name]) -> RunningProofs<'a> {
        Box::pin(async move {
            use tenir_packs::render::session_driver as sd;
            let mut running = Vec::new();
            for team in teams {
                let namespace = tenir_record::agent::runs_namespace(team);
                let params = ListParams::default().labels(&format!(
                    "{}={}",
                    sd::PROOF_JOB_LABEL.0,
                    sd::PROOF_JOB_LABEL.1
                ));
                let jobs = self
                    .reader
                    .list_in::<Job>(&namespace, &params)
                    .await
                    .map(|l| l.items)
                    .map_err(|e| format!("Tenir could not read the Jobs in {namespace}: {e}"))?;
                for job in jobs {
                    if result_of(&job).state != JobState::Running {
                        continue;
                    }
                    let labels = job.metadata.labels.clone().unwrap_or_default();
                    let named = |key: &str| {
                        labels
                            .get(key)
                            .and_then(|v| tenir_record::Name::new(v.clone()).ok())
                    };
                    if let (Some(agent), Some(version)) =
                        (named(sd::PROOF_AGENT_LABEL), named(sd::PROOF_VERSION_LABEL))
                    {
                        let proof = job
                            .metadata
                            .annotations
                            .as_ref()
                            .and_then(|a| a.get(crate::agent_proof::PROOF_ANNOTATION))
                            .cloned();
                        running.push(RunningProof {
                            workload: tenir_record::values::WorkloadRef {
                                team: team.clone(),
                                name: agent,
                            },
                            version,
                            proof,
                        });
                    }
                }
            }
            Ok(running)
        })
    }

    fn start_agent_proof<'a>(
        &'a self,
        job: &'a Job,
        proof: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            let mut job = job.clone();
            job.metadata
                .annotations
                .get_or_insert_with(Default::default)
                .insert(
                    crate::agent_proof::PROOF_ANNOTATION.into(),
                    proof.to_owned(),
                );
            let namespace = job.metadata.namespace.clone().unwrap_or_default();
            self.writer
                .start_job(&namespace, &job)
                .await
                .map(drop)
                .map_err(|e| e.to_string())
        })
    }

    fn clean_agent_proof<'a>(
        &'a self,
        workload: &'a tenir_record::values::WorkloadRef,
        version: &'a tenir_record::Name,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let namespace = tenir_record::agent::runs_namespace(&workload.team);
            for job in self.proof_jobs(workload, version).await.unwrap_or_default() {
                let name = job.metadata.name.unwrap_or_default();
                let _ = self.writer.delete_job(&namespace, &name).await;
            }
        })
    }
}

impl ClusterTrials {
    /// Whether the guard on the keeper's right in `team`'s runs namespace is
    /// on the cluster, as Tenir renders it: the admission policy, failing
    /// closed, and its binding, which denies. Without it the keeper's right
    /// to create Jobs there is not used.
    async fn agent_trial_guard(&self, team: &tenir_record::Name) -> Result<(), String> {
        use k8s_openapi::api::admissionregistration::v1::{
            ValidatingAdmissionPolicy, ValidatingAdmissionPolicyBinding,
        };
        let name = tenir_packs::render::session_driver::trial_guard(team);
        let namespace = tenir_record::agent::runs_namespace(team);
        let missing = |what: String| {
            format!(
                "the guard that lets the keeper start only the trial's own Job in {namespace} is not on the cluster: {what}"
            )
        };
        let policy = self
            .reader
            .get::<ValidatingAdmissionPolicy>(&name)
            .await
            .map_err(|e| missing(format!("Tenir could not read its policy {name}: {e}")))?
            .ok_or_else(|| missing(format!("no admission policy {name}")))?;
        let spec = policy.spec.unwrap_or_default();
        if spec.failure_policy.as_deref().is_some_and(|f| f != "Fail") {
            return Err(missing(format!("its policy {name} does not fail closed")));
        }
        if spec.validations.unwrap_or_default().is_empty() {
            return Err(missing(format!("its policy {name} holds no rule")));
        }
        let binding = self
            .reader
            .get::<ValidatingAdmissionPolicyBinding>(&name)
            .await
            .map_err(|e| missing(format!("Tenir could not read its binding {name}: {e}")))?
            .ok_or_else(|| missing(format!("no binding {name} of its policy")))?;
        let spec = binding.spec;
        let denies = spec.validation_actions.iter().any(|a| a == "Deny");
        if spec.policy_name != name || !denies {
            return Err(missing(format!(
                "its binding {name} does not deny what its policy refuses"
            )));
        }
        Ok(())
    }

    /// Deletes the trial Jobs of declaration `number` in `team`'s runs
    /// namespace.
    async fn delete_agent_jobs(&self, team: &tenir_record::Name, number: u64) {
        let namespace = tenir_record::agent::runs_namespace(team);
        for job in self.jobs_of(team, number).await.unwrap_or_default() {
            let name = job.metadata.name.unwrap_or_default();
            let _ = self.writer.delete_job(&namespace, &name).await;
        }
    }

    /// A declared agent's trial Jobs, in its team's runs namespace.
    async fn agent_jobs(&self, declaration: &Declaration) -> Result<Vec<Job>, String> {
        self.jobs_of(&declaration.workload.team, declaration.change.number)
            .await
    }

    /// The trial Jobs of declaration `number` in `team`'s runs namespace.
    async fn jobs_of(&self, team: &tenir_record::Name, number: u64) -> Result<Vec<Job>, String> {
        let namespace = tenir_record::agent::runs_namespace(team);
        let params = ListParams::default().labels(&format!(
            "{DECLARATION_LABEL}={number},tenir.dev/job=agent-trial"
        ));
        self.reader
            .list_in::<Job>(&namespace, &params)
            .await
            .map(|list| list.items)
            .map_err(|e| e.to_string())
    }

    /// The proof Jobs of `version` of `workload`, in its team's runs
    /// namespace.
    async fn proof_jobs(
        &self,
        workload: &tenir_record::values::WorkloadRef,
        version: &tenir_record::Name,
    ) -> Result<Vec<Job>, String> {
        use tenir_packs::render::session_driver as sd;
        let namespace = tenir_record::agent::runs_namespace(&workload.team);
        let params = ListParams::default().labels(&format!(
            "{}={},{}={},{}={version}",
            sd::PROOF_JOB_LABEL.0,
            sd::PROOF_JOB_LABEL.1,
            sd::PROOF_AGENT_LABEL,
            workload.name,
            sd::PROOF_VERSION_LABEL,
        ));
        self.reader
            .list_in::<Job>(&namespace, &params)
            .await
            .map(|list| list.items)
            .map_err(|e| e.to_string())
    }

    async fn agent_proof(
        &self,
        workload: &tenir_record::values::WorkloadRef,
        version: &tenir_record::Name,
        proof: &str,
    ) -> ProofRun {
        let namespace = tenir_record::agent::runs_namespace(&workload.team);
        let jobs = match self.proof_jobs(workload, version).await {
            Ok(jobs) => jobs,
            Err(e) => {
                return ProofRun::Ended(Err(format!(
                    "Tenir could not read the proof's Jobs in {namespace}: {e}"
                )));
            }
        };
        let of = |job: &Job| {
            job.metadata
                .annotations
                .as_ref()
                .and_then(|a| a.get(crate::agent_proof::PROOF_ANNOTATION))
                .is_some_and(|t| t == proof)
        };
        // A Job of another proof of the same version is stale.
        for stale in jobs.iter().filter(|j| !of(j)) {
            let name = stale.metadata.name.clone().unwrap_or_default();
            let _ = self.writer.delete_job(&namespace, &name).await;
        }
        let Some(job) = jobs.iter().find(|j| of(j)) else {
            return ProofRun::NotStarted;
        };
        match self.job_read(&namespace, job).await {
            Err(e) => ProofRun::Ended(Err(format!("Tenir could not read the proof's pod: {e}"))),
            Ok(JobRead::Pending) => ProofRun::Pending,
            Ok(JobRead::Running) => ProofRun::Running,
            Ok(JobRead::Ended { log, failed }) => match crate::agent_proof::read(&log) {
                Some(seen) => ProofRun::Ended(Ok(seen)),
                None => ProofRun::Ended(Err(match failed {
                    Some((reason, message)) => format!(
                        "the proof's Job ended without a result: {} {}, within its {} s",
                        crate::draft::shown_within(&reason, 60),
                        crate::draft::shown_within(&message, 200),
                        crate::agent_proof::JOB_DEADLINE_SECONDS
                    ),
                    None => "the proof's Job ended, and its termination message holds no result Tenir can read".into(),
                })),
            },
        }
    }

    /// Where `job`, in `namespace`, is: its pod's container not started,
    /// running, or ended, with its container's termination message, and
    /// Kubernetes' reason when the Job failed.
    async fn job_read(&self, namespace: &str, job: &Job) -> Result<JobRead, String> {
        let found = result_of(job);
        let name = job.metadata.name.clone().unwrap_or_default();
        let params = ListParams::default().labels(&format!("job-name={name}"));
        let pods = self
            .reader
            .list_in::<Pod>(namespace, &params)
            .await
            .map_err(|e| e.to_string())?
            .items;
        let statuses = || {
            pods.iter()
                .filter_map(|p| p.status.as_ref())
                .flat_map(|s| s.container_statuses.clone().unwrap_or_default())
        };
        if found.state == JobState::Running {
            let started = statuses().any(|c| {
                c.state
                    .as_ref()
                    .is_some_and(|s| s.running.is_some() || s.terminated.is_some())
            });
            return Ok(if started {
                JobRead::Running
            } else {
                JobRead::Pending
            });
        }
        let log = statuses()
            .filter_map(|c| c.state.and_then(|s| s.terminated).and_then(|t| t.message))
            .collect::<Vec<_>>()
            .join("\n");
        let failed = match found.state {
            JobState::Failed { reason, message } => Some((reason, message)),
            _ => None,
        };
        Ok(JobRead::Ended { log, failed })
    }

    async fn agent_trial(&self, declaration: &Declaration, trial: &str) -> AgentRun {
        let namespace = tenir_record::agent::runs_namespace(&declaration.workload.team);
        let jobs = match self.agent_jobs(declaration).await {
            Ok(jobs) => jobs,
            Err(e) => {
                return AgentRun::Ended(Err(format!(
                    "Tenir could not read the trial's Jobs in {namespace}: {e}"
                )));
            }
        };
        let of = |job: &Job| {
            job.metadata
                .annotations
                .as_ref()
                .and_then(|a| a.get(AGENT_TRIAL_ANNOTATION))
                .is_some_and(|t| t == trial)
        };
        // A Job of another draft, or a head before this one, is stale.
        for stale in jobs.iter().filter(|j| !of(j)) {
            let name = stale.metadata.name.clone().unwrap_or_default();
            let _ = self.writer.delete_job(&namespace, &name).await;
        }
        let Some(job) = jobs.iter().find(|j| of(j)) else {
            return AgentRun::NotStarted;
        };
        let found = result_of(job);
        let name = job.metadata.name.clone().unwrap_or_default();
        let params = ListParams::default().labels(&format!("job-name={name}"));
        let pods = match self.reader.list_in::<Pod>(&namespace, &params).await {
            Ok(pods) => pods.items,
            Err(e) => {
                return AgentRun::Ended(Err(format!("Tenir could not read the trial's pod: {e}")));
            }
        };
        let statuses = || {
            pods.iter()
                .filter_map(|p| p.status.as_ref())
                .flat_map(|s| s.container_statuses.clone().unwrap_or_default())
        };
        if found.state == JobState::Running {
            // A pod that started no container has not run the image.
            let started = statuses().any(|c| {
                c.state
                    .as_ref()
                    .is_some_and(|s| s.running.is_some() || s.terminated.is_some())
            });
            return if started {
                AgentRun::Running
            } else {
                AgentRun::Pending
            };
        }
        // The Job's line, from its container's termination message, which
        // the pod's status holds: the keeper reads pods already, and needs
        // no right to read their logs.
        let log: String = statuses()
            .filter_map(|c| c.state.and_then(|s| s.terminated).and_then(|t| t.message))
            .collect::<Vec<_>>()
            .join("\n");
        match crate::agent_trial::read(&log) {
            Some(seen) => AgentRun::Ended(Ok(seen)),
            None => AgentRun::Ended(Err(match found.state {
                JobState::Failed { reason, message } => format!(
                    "The trial's Job ended without a result: {} {}, within its {} s.",
                    crate::draft::shown_within(&reason, 60),
                    crate::draft::shown_within(&message, 200),
                    crate::agent_trial::JOB_DEADLINE_SECONDS
                ),
                _ => "The trial's Job ended, and its termination message holds no result Tenir can read.".into(),
            })),
        }
    }
}

/// What the trial's Job runs.
pub struct TrialJob<'a> {
    pub settings: &'a TrialSettings,
    pub declaration: &'a Declaration,
    pub template: &'a TaskTemplate,
    pub deadline: u64,
    pub pool_namespace: &'a str,
    pub pool: &'a str,
}

/// The run driver as a Job in Tenir's namespace, with the template inline.
pub fn trial_job(spec: &TrialJob<'_>) -> Job {
    let mut labels = json!({ "app.kubernetes.io/managed-by": "tenir" });
    for (key, value) in self::labels(spec.declaration, "trial") {
        labels[key] = json!(value);
    }
    let mut pod_labels = labels.clone();
    pod_labels["tenir.dev/ax-client"] = json!("true");
    let template = serde_json::to_string(spec.template)
        .unwrap_or_else(|e| unreachable!("a template is JSON: {e}"));
    serde_json::from_value(json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "generateName": "tenir-trial-",
            "namespace": spec.settings.namespace,
            "labels": labels,
        },
        "spec": {
            "backoffLimit": 0,
            "activeDeadlineSeconds": spec.deadline + 120,
            "ttlSecondsAfterFinished": 86_400,
            "template": {
                "metadata": { "labels": pod_labels },
                "spec": {
                    "serviceAccountName": spec.settings.service_account,
                    "restartPolicy": "Never",
                    "enableServiceLinks": false,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 10001,
                        "runAsGroup": 10001,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "containers": [{
                        "name": "run-driver",
                        "image": spec.settings.tenir_image,
                        "args": [
                            "run-driver",
                            "--workload", spec.declaration.workload.to_string(),
                            "--actor-suffix", actor_suffix(spec.declaration),
                            "--deadline", format!("{}s", spec.deadline),
                            "--ax", spec.settings.job_ax,
                            "--pool-namespace", spec.pool_namespace,
                            "--pool", spec.pool,
                        ],
                        "env": [
                            { "name": "TENIR_TASK_JSON", "value": template },
                            { "name": "TENIR_JOB_NAME", "valueFrom": { "fieldRef": {
                                "fieldPath": "metadata.labels['batch.kubernetes.io/job-name']" } } },
                            { "name": "TENIR_JOB_NAMESPACE", "valueFrom": { "fieldRef": {
                                "fieldPath": "metadata.namespace" } } },
                        ],
                        "resources": {
                            "requests": { "cpu": "50m", "memory": "64Mi" },
                            "limits": { "memory": "256Mi" },
                        },
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                    }],
                },
            },
        },
    }))
    .unwrap_or_else(|e| unreachable!("the trial Job's template is a Job: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenir_githost::{ChangeRef, Revision};
    use tenir_record::values::WorkloadRef;
    use tenir_record::workload::Workload;

    #[test]
    fn a_stage_log_is_fenced_said_once_cut_and_empty_when_there_is_none() {
        assert_eq!(fenced_tail(""), "");
        assert_eq!(fenced_tail("  \n\n"), "");
        assert_eq!(fenced_tail("a\nb\na\n```\nc"), "a\nb\n\'\'\'\nc");
        let long = fenced_tail(&"x".repeat(STAGE_TAIL_CHARS_MAX + 10));
        assert_eq!(long.chars().count(), STAGE_TAIL_CHARS_MAX + 1);
        assert!(long.ends_with('…'));
    }

    fn declaration(workload: &str, number: u64) -> Declaration {
        let w = WorkloadRef::parse(workload).unwrap();
        Declaration {
            change: ChangeRef {
                number,
                branch: format!("declare/{w}"),
            },
            declared: tenir_record::parse::from_yaml::<Workload>(&format!(
                "kind: Workload\nversion: v1alpha1\ntype: task\nteam: {}\nimage: ghcr.io/acme/notes:1.0\n",
                w.team
            ))
            .unwrap(),
            workload: w,
            author: "alice".into(),
            head: Revision("0".repeat(40)),
            image: "ghcr.io/acme/notes:1.0".into(),
        }
    }

    /// Two teams' declarations of one name have trials of their own, and
    /// a trial's name stays short enough for its tasks' names.
    #[test]
    fn a_trial_is_named_by_its_pull_request() {
        let growth = trial_name(&declaration("growth/notes", 4));
        let claims = trial_name(&declaration("claims/notes", 7));
        assert_ne!(growth, claims);
        let long = trial_name(&declaration(
            "growth/a-very-long-workload-name-that-goes-on-and-on",
            123_456,
        ));
        assert!(long.len() <= MAX_TRIAL_NAME, "{long}");
        assert!(long.ends_with("-123456-trial"), "{long}");
    }
}
