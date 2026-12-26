// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper: on every tick it reads the record, checks it, and moves the
//! platform one step toward what the record asks, through pull requests that
//! the gate checks. It has no state of its own: which step is under way is
//! in `platform.yaml`, what each step proved is in its changelog entry, and
//! the open pull request is on the Git host, so a restarted keeper picks up
//! where the last one stopped.

pub mod accepted;
pub mod addressed;
pub mod adopt;
pub mod agent_proof;
pub mod agent_trial;
pub mod asked;
pub mod ax_sync;
pub mod branch;
mod build;
pub mod bypass;
pub mod callers;
pub mod changelog;
pub mod checks;
pub mod decisions;
pub mod declare;
pub mod diagnose;
pub mod draft;
pub mod engine_jobs;
pub mod evidence;
pub mod execute;
pub mod expiry;
pub mod for_models;
pub mod gate_watch;
mod guarded;
pub mod images;
pub mod in_turn;
pub mod issuer;
mod leftover;
pub mod look;
pub mod r#loop;
pub mod materialise;
pub mod matters;
pub mod model;
pub mod notify;
pub mod plan;
pub mod proving;
pub mod reaches;
pub mod repair;
pub mod request_proof;
pub mod run;
pub mod runs;
pub mod self_update;
pub mod served;
pub mod service;
pub mod service_proof;
pub mod serving_trial;
pub mod sign_in;
pub mod state;
pub mod trial;
mod trying;
pub mod upgrade;
pub mod versions;
pub mod wrap;

use crate::branch::Branch;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::ax_sync::{AxSync, Synced};

use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine, ObjectRef};
use tenir_githost::{ChangeStatus, Gate, GitHost, Revision};
use tenir_packs::model::{Action, PackTree, Step};
use tenir_packs::render::{ArgoCd, render_with, step_objects};
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{ChangelogEntry, CheckRecord, CheckResult, Outcome, StepResult};
use tenir_record::charter::WorkloadType;
use tenir_record::platform::{Component, InChange, Phase, Platform, PlatformKind};
use tenir_record::values::Timestamp;
use tenir_record::{Id, Name, RecordError, RecordPath, Snapshot, Version};

use crate::adopt::Found;
use crate::execute::{Checker, Transition};
use crate::plan::{Inputs, Part, Planned, PlannedStep};
pub use state::{Report, Shared, Status};

/// Where the keeper reads the record at a revision.
pub trait RecordSource {
    fn record(
        &self,
        revision: &Revision,
    ) -> impl Future<Output = Result<(Snapshot, Vec<RecordError>), Error>> + Send;

    /// A Git repository that holds the main branch's commits, as the gate
    /// reads them. A source without one cannot have main's commits judged.
    fn repository(&self) -> impl Future<Output = Result<PathBuf, Error>> + Send {
        async {
            Err(Error::Record(
                "this record source has no Git repository to judge main's commits in".into(),
            ))
        }
    }

    /// The same repository as the source's last read of the record left
    /// it, with no fetch of its own: main's history up to the revision the
    /// tick read. By default, `repository`.
    fn history(&self) -> impl Future<Output = Result<PathBuf, Error>> + Send {
        self.repository()
    }
}

/// A Git repository on disk, such as the local host's bare repository or the
/// keeper's working copy after a fetch.
#[derive(Debug, Clone)]
pub struct GitDir(pub PathBuf);

impl RecordSource for GitDir {
    async fn record(&self, revision: &Revision) -> Result<(Snapshot, Vec<RecordError>), Error> {
        Snapshot::from_git(&self.0, &revision.0).map_err(|e| Error::Record(e.to_string()))
    }

    async fn repository(&self) -> Result<PathBuf, Error> {
        Ok(self.0.clone())
    }
}

/// GitHub: the keeper's working copy, fetched before each read. The main
/// branch's head comes from GitHub, so the copy reads it as `origin/main`'s commit.
impl RecordSource for tenir_githost::github::GitHub {
    async fn record(&self, revision: &Revision) -> Result<(Snapshot, Vec<RecordError>), Error> {
        let dir = self.fetched().await?;
        Snapshot::from_git(&dir, &revision.0).map_err(|e| Error::Record(e.to_string()))
    }

    async fn repository(&self) -> Result<PathBuf, Error> {
        Ok(self.fetched().await?)
    }

    /// The working copy as the tick's read of the record fetched it.
    async fn history(&self) -> Result<PathBuf, Error> {
        Ok(self.workdir_path().to_owned())
    }
}

/// No GitOps engine set: nothing counts as applied, so nothing moves on.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoEngine;

impl GitOpsEngine for NoEngine {
    async fn applied(
        &self,
        _app: &AppRef,
        _revision: &str,
    ) -> Result<Applied, tenir_cluster::Error> {
        Ok(Applied {
            revision: None,
            synced: false,
            healthy: false,
            message: Some("no GitOps engine is set up for the keeper".into()),
        })
    }
}

/// No checks set: every check is unknown, so the keeper waits after a merge.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoChecks;

impl Checker for NoChecks {
    async fn check(&self, _: &Name, _: &Component, _: &Pack, step: &Step) -> Vec<CheckRecord> {
        vec![CheckRecord {
            name: format!("{}-checks", step.id),
            result: CheckResult::Unknown,
            at: now(),
            evidence: "no checker is set up for the keeper".into(),
        }]
    }
}

/// How long a change of the door waits, by default, for Agent Substrate's
/// router to list exactly what the record renders. The installer's Job has
/// 25 minutes and Kubernetes 2 more to end it, and the router's roll then
/// 10 minutes without progress before Kubernetes fails it (its default
/// `progressDeadlineSeconds`): an hour holds both, with room for Argo CD.
pub const ROUTER_WITHIN: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// How long, at most, a pull request of the door's install that main moved
/// past waits for the keeper's first read of the cluster's issuer: an hour,
/// as the door waits for the router. It covers a keeper that restarts while
/// the API server is briefly out, or a control plane that is restarting;
/// past it the cause is not one that waiting mends, such as a cluster that
/// took away the binding that lets every account read the discovery
/// document, and the pull request is caught up as any other, so that the
/// rest of the platform moves.
pub const ISSUER_WAIT: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// How long a step that restarts the pool's workers waits, by default, for
/// every team's session driver to have a replica that leads before the
/// status calls the wait overdue. A rollout of a driver leaves a gap of
/// seconds, and a crashed leader up to 15: an hour is a fault.
pub const DRIVERS_WITHIN: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// How long a team's session driver must lead, without a tick that sees it
/// not lead, before a team that was seen without a leader counts as leading
/// again: four of the Lease's durations, a minute with the rendered 15 s.
/// The keeper sees a holder that stopped renewing only once its Lease has
/// gone unrenewed for a duration, and its first look at a Lease can accept a
/// holder that stopped up to one more before: a lead of four durations has
/// outlasted both, twice. A leader that crashes and comes back on a loop
/// does not count as leading, so its wait goes on, and becomes overdue.
pub const DRIVERS_LEAD_FOR: std::time::Duration =
    std::time::Duration::from_secs(4 * tenir_packs::render::session_driver::LEASE_SECONDS);

/// How long a step's objects have, by default, from the merge of the step's
/// pull request, to be applied synced and healthy.
pub const APPLY_WITHIN: std::time::Duration = std::time::Duration::from_secs(30 * 60);

pub fn now() -> Timestamp {
    Timestamp::parse(&jiff::Timestamp::now().to_string()).expect("the clock is a valid time")
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("reading the record: {0}")]
    Record(String),
    #[error(transparent)]
    Host(#[from] tenir_githost::Error),
    #[error("the GitOps engine: {0}")]
    Engine(String),
    #[error("{0}")]
    Change(String),
}

pub struct Keeper<H, S, G = NoEngine, C = NoChecks> {
    pub cluster: Name,
    pub host: H,
    pub source: S,
    pub packs: Index,
    /// The branches Tenir opens start with this.
    pub branch_prefix: String,
    pub gitops: G,
    /// The GitOps engine's application for `system/`.
    pub app: AppRef,
    /// The GitOps engine's application for `apps/`, where the placed
    /// workloads' objects render.
    pub apps: AppRef,
    /// The GitOps engine's application for `models/`, which only a platform
    /// that can serve a model has.
    pub models: AppRef,
    /// The GitOps engine's application for `serving/`, which only a platform
    /// with what models run on has.
    pub serving_app: AppRef,
    /// The GitOps engine's application for `services/`, which only a platform
    /// whose charter allows services has.
    pub services_app: AppRef,
    /// How long a step's objects have, from the merge of the step's pull
    /// request, to be applied synced and healthy: past it, the step fails
    /// its checks. A step that waited for ops' approval has all of it once
    /// merged. A step whose pull request has no merge the host knows of, as
    /// one put under way on main by hand, has it from the step's start.
    pub apply_within: std::time::Duration,
    /// How long the version of a model that another one took over from has to
    /// end the answers that it had begun, from when the door sends it no new
    /// call: as long as the door itself waits for them.
    pub ends_answers_within: std::time::Duration,
    /// How long that version is held in all, once another one answers every
    /// call: until then the callers can go back to it.
    pub holds_for: std::time::Duration,
    /// How long in all a version of a model that has just taken over may answer
    /// nobody before its callers go back.
    pub comes_back_within: std::time::Duration,
    /// How long it may lack a copy while the callers move to it, before they go
    /// back: as long as a server's first start has.
    pub copy_comes_within: std::time::Duration,
    /// How often this keeper ticks, which is what it knows of the time between
    /// two looks.
    pub ticks_every: std::time::Duration,
    /// How long a change of the door waits on Agent Substrate's router to
    /// list exactly the identities the record renders: past it, the door's
    /// change fails and a decision asks ops (`router_failed`).
    pub router_within: std::time::Duration,
    /// When this keeper first saw a change of the door wait on the router,
    /// by the change's phase and version: a cache that a restart empties,
    /// which only makes the wait start again.
    router_since: Mutex<BTreeMap<String, Timestamp>>,
    /// How long a step that restarts the pool's workers waits for every
    /// team's session driver to have a replica that leads before the status
    /// says that it is overdue and that nothing rolls without ops. The wait
    /// itself goes on until the drivers lead (`drivers_wait`).
    pub drivers_within: std::time::Duration,
    /// How long a team's driver that was seen without a leader must lead
    /// before the team counts as leading again (`DRIVERS_LEAD_FOR`).
    pub drivers_lead_for: std::time::Duration,
    /// What this keeper saw of each team's session driver since it first
    /// saw it without a leader, by team: a cache that a restart empties,
    /// which only makes the wait start again.
    drivers_since: Mutex<BTreeMap<String, DriverSeen>>,
    /// The overdue wait for the drivers that ops were told of, or that the
    /// keeper tries to tell them of, by the teams and since when the
    /// earliest was seen without a leader, with what came of it.
    drivers_told: Mutex<Option<(String, Told)>>,
    /// How far ahead of the wall clock this keeper times its waits for the
    /// session drivers: nothing, but in tests, which move it on
    /// (`move_drivers_clock`) to pass a wait's time without waiting it.
    drivers_ahead: Mutex<std::time::Duration>,
    /// When this keeper last saw a step's pod wait to pull Tenir's image for
    /// a cause a pull Secret answers, by the step's changelog entry and id:
    /// the step's time to apply runs from then at the earliest, so the time
    /// it waited for the user's pull Secret does not count. A cache that a
    /// restart empties, which only gives back the time from the step's
    /// merge: during a wait nothing is lost, since the wait is seen again on
    /// the next tick, but a keeper restarted soon after a wait ended counts
    /// from the merge again, and a step whose pods still roll then can be
    /// late on its first tick.
    pull_waited: Mutex<BTreeMap<(Id, String), Timestamp>>,
    /// How long a team's session driver goes between two reads of its
    /// agents' ConfigMaps: a placed agent is said to be placed only once its
    /// ConfigMap has held its file, with the driver ready, for two of these
    /// ([`served::DRIVER_WAIT`]).
    pub driver_pass: std::time::Duration,
    /// How long a declared agent's trial may go without its result read,
    /// from when the keeper first sees its draft version placed: then it is
    /// ended, and its card says so ([`agent_trial::TRIAL_READ_WITHIN`]).
    pub trial_read_within: std::time::Duration,
    /// What the build under way said of the room, by its entry, while the
    /// cluster seemed to lack it: kept until that entry closes, or until
    /// neither the record nor an open change holds it
    /// ([`Self::room_said`]).
    room_said: Mutex<Option<(Id, String)>>,
    /// The open pull requests as this tick read them, once it looked at the
    /// gate's runs on them.
    change_lines: Mutex<Option<Vec<state::ChangeLine>>>,
    /// What the build under way waits for, as this tick saw it
    /// ([`Self::build_waits`]).
    build_waits: Mutex<Option<state::BuildWaits>>,
    /// What this keeper saw serve the placed agents ([`served`]): a cache
    /// that a restart empties, which only makes it ask the cluster again.
    serving: Mutex<served::Serving>,
    /// What this keeper knows of the agents tried before they serve
    /// ([`serving_trial`]): a cache that a restart empties.
    serving_trial: Mutex<serving_trial::Serving>,
    /// The first pause before an agent tried before it serves is tried
    /// again after a trial that told nothing
    /// ([`serving_trial::FIRST_PAUSE`]).
    pub serving_first_pause: std::time::Duration,
    /// The longest such pause ([`serving_trial::PAUSE_CAP`]).
    pub serving_pause_cap: std::time::Duration,
    /// How long such trials tell nothing before ops are told, once
    /// ([`serving_trial::TOLD_AFTER`]).
    pub serving_told_after: std::time::Duration,
    /// How long after a refusal before it serves an agent is tried again by
    /// itself ([`serving_trial::TRIED_AGAIN_AFTER`]).
    pub serving_tried_again_after: std::time::Duration,
    /// How far ahead of the wall clock the trials before serving count:
    /// moved by tests alone ([`Self::move_serving_clock`]).
    serving_ahead: Mutex<std::time::Duration>,
    /// What this keeper knows of the agents' proofs under way
    /// ([`proving`]): a cache that a restart empties, which reads a proof's
    /// Job back from the cluster.
    proving: Mutex<proving::Proving>,
    /// The first pause before an agent's proof that told nothing runs again
    /// ([`proving::FIRST_PAUSE`]).
    pub proof_first_pause: std::time::Duration,
    /// The longest such pause ([`proving::PAUSE_CAP`]).
    pub proof_pause_cap: std::time::Duration,
    pub checker: C,
    pub inputs: Inputs,
    /// Brings AX's objects to the record after each merge, when set.
    pub ax: Option<Arc<dyn AxSync>>,
    ax_synced: Mutex<Option<Synced>>,
    picked_up: Mutex<Vec<declare::PickedUp>>,
    /// The change of Tenir's that main moved past, which this tick builds
    /// again on main's head.
    catching_up: Mutex<Option<ChangeStatus>>,
    views: Mutex<Option<state::Views>>,
    /// The record as the last tick read it.
    record: Mutex<Option<Arc<Snapshot>>>,
    /// Tries declarations and drafts them, when set.
    pub trials: Option<Arc<dyn trial::Trials>>,
    /// Runs placed workloads' scenarios, when set.
    pub scenarios: Option<Arc<dyn checks::scenario::Scenarios>>,
    /// The proof under way, beside the ticks.
    pub proofs: checks::scenario::Proofs,
    /// Judges placed workloads' last runs, when set.
    pub run_checks: Option<Arc<dyn checks::run::RunChecks>>,
    /// The causes open for each workload, from its last run.
    open_causes: Mutex<BTreeMap<tenir_record::values::WorkloadRef, BTreeSet<checks::run::Cause>>>,
    /// Starts runs again, when set.
    pub runs: Option<Arc<dyn runs::Runs>>,
    /// The failing last runs the latest tick saw, with their diagnosis.
    failing: Mutex<Vec<checks::run::RunCheck>>,
    /// Every last run the latest tick judged, failing or not.
    judged: Mutex<Vec<checks::run::RunCheck>>,
    /// What is remembered of the matters between ticks, to say how each
    /// ended.
    matters: Mutex<matters::Memory>,
    /// The engine's reading of why each unmet workload's run failed.
    likely: Mutex<BTreeMap<tenir_record::values::WorkloadRef, String>>,
    /// Why each accepted agent is not placed as accepted, from the last
    /// placing: what it waits for, or why it cannot be rendered; and for a
    /// placed agent, when the door was seen to serve it or what it waits for.
    agents_said: Mutex<BTreeMap<tenir_record::values::WorkloadRef, String>>,
    /// What the last views said of each workload before the agents' words
    /// were added: the placing step of the same tick names its agents again
    /// on these ([`state::rename_agent_waits`]).
    view_bases: Mutex<BTreeMap<String, String>>,
    /// What the proofs of the tasks and agents that call a model wait for
    /// ([`reaches`]).
    reaches: reaches::Reaches,
    /// Tells the crews when a decision opens or a promise becomes unmet.
    pub notifier: Option<Arc<notify::Notifier>>,
    /// Words drafts, explanations and decisions, and proposes patches; every
    /// place that asks also works without one.
    pub engine: Arc<dyn tenir_engine::Engine>,
    /// Where the keeper finds newer releases of Tenir, when it moves itself.
    pub releases: Option<Arc<dyn self_update::Releases>>,
    /// Where the keeper looks for the plan's images in the charter's
    /// registry before it opens a change of a component. `tenir keeper`
    /// always sets it; without it, as in tests that do not look, nothing is
    /// looked for.
    pub images: Option<Arc<dyn images::Images>>,
    /// Where the keeper reads the issuer of the cluster's service account
    /// tokens, at each tick, for the door: `tenir keeper` always sets it;
    /// without it, as in tests that do not look, the planner takes
    /// `inputs.issuer`.
    pub issuers: Option<Arc<dyn issuer::ReadIssuer>>,
    /// Where the keeper reads what the cluster has of what models run on,
    /// at each tick that may plan it. Without it the plan holds none of it,
    /// as in a build that serves no model.
    pub for_models: Option<Arc<dyn for_models::ReadForModels>>,
    /// What those reads found.
    for_models_kept: Mutex<for_models::Kept>,
    /// When this keeper last had no eyes for the change of a models' pack.
    models_turn: Mutex<for_models::Turn>,
    /// No change for models merges in this tick.
    models_held: std::sync::atomic::AtomicBool,
    /// What the reads of the issuer found: the last issuer read, kept while
    /// a later read fails.
    issuer_kept: Mutex<issuer::Kept>,
    /// How long, at most, a pull request of the door's install that main
    /// moved past waits for a first read of the issuer, rather than being
    /// caught up as one the record no longer leads to ([`ISSUER_WAIT`]).
    pub issuer_within: std::time::Duration,
    /// For each of Tenir's pull requests, the head and the approvals at
    /// which the keeper last asked the gate to judge it again.
    asked: Mutex<BTreeMap<u64, (Revision, Vec<String>)>>,
    /// How the gate's runs stand while a pull request waits for a verdict,
    /// and when the gate is asked again.
    gate: gate_watch::GateWatch,
    /// The steps of a first build under way that passed their checks, by
    /// the build's entry and the step: what the pull request that ends the
    /// build writes. A cache the keeper can make again by checking anew.
    build_checks: Mutex<BTreeMap<(Id, String), build::Passed>>,
    /// The open pull requests as this tick read them. What the tick shows,
    /// the declarations it picks up, the drafts under way, Tenir's own
    /// changes and its repairs all come from this one reading. GitHub
    /// counts four requests for each pull request it lists, so one reading
    /// a tick, where there were four or five, keeps an hour of ticks under
    /// its limit.
    open_read: Mutex<Option<Vec<ChangeStatus>>>,
    /// Judges each commit on main before the GitOps engine may apply it,
    /// when set: the engine's applications are pinned to the last commit
    /// that passed, and a commit that did not is refused with a decision.
    pub judge: Option<accepted::Judge>,
    /// How long the keeper asks the Git host again who brought a commit,
    /// before it judges the commit as one nobody is named for.
    pub ask_again_for: std::time::Duration,
    /// How long a commit's refusal stands before it is judged anew.
    pub judge_again_after: std::time::Duration,
    /// What the keeper knows of main's commits that did not pass.
    refused: Mutex<accepted::Memory>,
    /// The registry's pull credentials, where the install requires them.
    pub sign_in: Option<sign_in::SignIn>,
    /// How long the keeper waits, at first, before it tries again to read
    /// an image that it could not read for a draft.
    pub draft_again_after: std::time::Duration,
    /// The drafts that wait for their image to be read, by the pull
    /// request's number.
    unread: Mutex<BTreeMap<u64, Unread>>,
    /// The changes a person closed that this tick came across.
    pub closed: branch::Closed,
    /// Whether main holds the commit that an open change of Tenir's was made
    /// on, by the pull request, with the change's head and main's then: the
    /// host is asked again when one of the two moves.
    on_main: Mutex<BTreeMap<u64, leftover::Made>>,
    /// The pull requests of the declines that the record holds, by their
    /// branch.
    declines: Mutex<BTreeMap<String, Option<u64>>>,
    /// What declared agents' trials need of the platform, from this tick's
    /// drafting (`trying`).
    trying: Mutex<trying::Trying>,
    /// The models that teams declare.
    pub declared: model::Declared,
    /// The models that the record accepts, on their way to their callers.
    pub placing: model::fetching::Placing,
    /// The services that the record accepts, and whether each is kept.
    pub services: service::Services,
}

/// A draft that waits for its image to be read.
#[derive(Debug, Clone)]
struct Unread {
    /// The head that the image was read for.
    head: Revision,
    why: String,
    tries: u32,
    /// How many hold comments Tenir made on this head.
    said: u32,
    at: std::time::Instant,
}

/// The most hold comments Tenir makes on one head: past it, a reason whose
/// letters change on every try is only logged.
const HOLD_COMMENTS_MAX: u32 = 3;

/// How long the keeper waits, by default, before it tries again to read a
/// declared image: twice as long each time, and at most ten minutes.
pub const DRAFT_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_secs(30);
const DRAFT_AGAIN_AT_MOST: std::time::Duration = std::time::Duration::from_secs(600);

impl<H, S> Keeper<H, S> {
    pub fn new(cluster: Name, host: H, source: S, packs: Index) -> Self {
        Self {
            cluster,
            host,
            source,
            packs,
            branch_prefix: "tenir/".into(),
            gitops: NoEngine,
            app: AppRef {
                namespace: "argocd".into(),
                name: "tenir-system".into(),
            },
            apps: AppRef {
                namespace: "argocd".into(),
                name: "tenir-apps".into(),
            },
            models: AppRef {
                namespace: "argocd".into(),
                name: "tenir-models".into(),
            },
            serving_app: AppRef {
                namespace: "argocd".into(),
                name: "tenir-serving".into(),
            },
            services_app: AppRef {
                namespace: "argocd".into(),
                name: "tenir-services".into(),
            },
            apply_within: APPLY_WITHIN,
            ends_answers_within: std::time::Duration::from_secs(
                tenir_packs::render::model_door::STOP_MOST_SECONDS,
            ),
            holds_for: model::held::HOLDS_FOR,
            comes_back_within: model::held::COMES_BACK_WITHIN,
            copy_comes_within: model::held::COPY_COMES_WITHIN,
            ticks_every: std::time::Duration::from_secs(30),
            router_within: ROUTER_WITHIN,
            router_since: Mutex::new(BTreeMap::new()),
            drivers_within: DRIVERS_WITHIN,
            drivers_lead_for: DRIVERS_LEAD_FOR,
            drivers_since: Mutex::new(BTreeMap::new()),
            drivers_told: Mutex::new(None),
            drivers_ahead: Mutex::new(std::time::Duration::ZERO),
            pull_waited: Mutex::new(BTreeMap::new()),
            driver_pass: served::DRIVER_PASS,
            trial_read_within: agent_trial::TRIAL_READ_WITHIN,
            room_said: Mutex::new(None),
            change_lines: Mutex::new(None),
            build_waits: Mutex::new(None),
            serving: Mutex::new(served::Serving::default()),
            serving_trial: Mutex::new(serving_trial::Serving::default()),
            serving_first_pause: serving_trial::FIRST_PAUSE,
            serving_pause_cap: serving_trial::PAUSE_CAP,
            serving_told_after: serving_trial::TOLD_AFTER,
            serving_tried_again_after: serving_trial::TRIED_AGAIN_AFTER,
            serving_ahead: Mutex::new(std::time::Duration::ZERO),
            proving: Mutex::new(proving::Proving::default()),
            proof_first_pause: proving::FIRST_PAUSE,
            proof_pause_cap: proving::PAUSE_CAP,
            checker: NoChecks,
            inputs: Inputs {
                keeper_image: format!("ghcr.io/tenir-dev/tenir:{}", env!("CARGO_PKG_VERSION")),
                keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
                record_repository: String::new(),
                default_storage_class: None,
                gitops_present: true,
                today: None,
                also: Vec::new(),
                registry_endpoints: Vec::new(),
                registry_read: false,
                issuer: Default::default(),
                for_models: None,
            },
            ax: None,
            ax_synced: Mutex::new(None),
            picked_up: Mutex::new(Vec::new()),
            catching_up: Mutex::new(None),
            views: Mutex::new(None),
            record: Mutex::new(None),
            trials: None,
            scenarios: None,
            proofs: checks::scenario::Proofs::default(),
            run_checks: None,
            open_causes: Mutex::new(BTreeMap::new()),
            runs: None,
            failing: Mutex::new(Vec::new()),
            judged: Mutex::new(Vec::new()),
            matters: Mutex::new(matters::Memory::default()),
            likely: Mutex::new(BTreeMap::new()),
            agents_said: Mutex::new(BTreeMap::new()),
            view_bases: Mutex::new(BTreeMap::new()),
            reaches: reaches::Reaches::default(),
            notifier: None,
            engine: Arc::new(tenir_engine::NoEngine),
            releases: None,
            images: None,
            issuers: None,
            for_models: None,
            for_models_kept: Mutex::new(for_models::Kept::default()),
            models_turn: Mutex::new(for_models::Turn::default()),
            models_held: std::sync::atomic::AtomicBool::new(false),
            issuer_kept: Mutex::new(issuer::Kept::default()),
            issuer_within: ISSUER_WAIT,
            asked: Mutex::new(BTreeMap::new()),
            gate: gate_watch::GateWatch::default(),
            build_checks: Mutex::new(BTreeMap::new()),
            open_read: Mutex::new(None),
            judge: None,
            ask_again_for: accepted::ASK_AGAIN_FOR,
            judge_again_after: accepted::JUDGE_AGAIN_AFTER,
            refused: Mutex::new(accepted::Memory::default()),
            sign_in: None,
            draft_again_after: DRAFT_AGAIN_AFTER,
            unread: Mutex::new(BTreeMap::new()),
            closed: branch::Closed::default(),
            on_main: Mutex::new(BTreeMap::new()),
            declines: Mutex::new(BTreeMap::new()),
            trying: Mutex::new(trying::Trying::default()),
            declared: model::Declared::default(),
            placing: model::fetching::Placing::default(),
            services: service::Services::default(),
        }
    }
}

impl<H, S, G, C> Keeper<H, S, G, C> {
    /// For tests only: moves the clock that times the waits for the session
    /// drivers `by` ahead, so that a test passes the minute a driver must
    /// lead or the hour a step waits without waiting them. Only those waits
    /// read it, and nothing but the tests moves it: the keeper's clock is
    /// the wall clock.
    #[doc(hidden)]
    pub fn move_drivers_clock(&self, by: std::time::Duration) {
        let mut ahead = self
            .drivers_ahead
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *ahead += by;
    }

    /// For tests only: moves the clock that times the trials before an
    /// agent serves `by` ahead, so that a test passes a pause, the hour
    /// before ops are told or the day before a refused agent is tried again
    /// without waiting them. Nothing but the tests moves it.
    #[doc(hidden)]
    pub fn move_serving_clock(&self, by: std::time::Duration) {
        let mut ahead = self
            .serving_ahead
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *ahead += by;
    }

    /// Now, as the trials before an agent serves count it.
    fn serving_now(&self) -> Timestamp {
        let ahead = *self
            .serving_ahead
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let at = now();
        jiff::SignedDuration::try_from(ahead)
            .ok()
            .and_then(|ahead| at.as_jiff().checked_add(ahead).ok())
            .and_then(|later| Timestamp::parse(&later.to_string()).ok())
            .unwrap_or(at)
    }

    /// Now, as the waits for the session drivers count it.
    fn drivers_now(&self) -> Timestamp {
        let ahead = *self
            .drivers_ahead
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let at = now();
        if ahead.is_zero() {
            return at;
        }
        jiff::SignedDuration::try_from(ahead)
            .ok()
            .and_then(|ahead| at.as_jiff().checked_add(ahead).ok())
            .and_then(|later| Timestamp::parse(&later.to_string()).ok())
            .unwrap_or(at)
    }

    /// The same keeper with a GitOps engine, a checker and the planner's inputs.
    pub fn with<G2, C2>(self, gitops: G2, checker: C2, inputs: Inputs) -> Keeper<H, S, G2, C2> {
        Keeper {
            cluster: self.cluster,
            host: self.host,
            source: self.source,
            packs: self.packs,
            branch_prefix: self.branch_prefix,
            gitops,
            app: self.app,
            apps: self.apps,
            models: self.models,
            serving_app: self.serving_app,
            services_app: self.services_app,
            apply_within: self.apply_within,
            router_within: self.router_within,
            router_since: self.router_since,
            drivers_within: self.drivers_within,
            drivers_lead_for: self.drivers_lead_for,
            drivers_since: self.drivers_since,
            drivers_told: self.drivers_told,
            drivers_ahead: self.drivers_ahead,
            pull_waited: self.pull_waited,
            driver_pass: self.driver_pass,
            trial_read_within: self.trial_read_within,
            room_said: self.room_said,
            change_lines: self.change_lines,
            build_waits: self.build_waits,
            serving: self.serving,
            serving_trial: self.serving_trial,
            serving_first_pause: self.serving_first_pause,
            serving_pause_cap: self.serving_pause_cap,
            serving_told_after: self.serving_told_after,
            serving_tried_again_after: self.serving_tried_again_after,
            serving_ahead: self.serving_ahead,
            proving: self.proving,
            proof_first_pause: self.proof_first_pause,
            proof_pause_cap: self.proof_pause_cap,
            ends_answers_within: self.ends_answers_within,
            holds_for: self.holds_for,
            comes_back_within: self.comes_back_within,
            copy_comes_within: self.copy_comes_within,
            ticks_every: self.ticks_every,
            checker,
            inputs,
            ax: self.ax,
            ax_synced: Mutex::new(None),
            picked_up: Mutex::new(Vec::new()),
            catching_up: Mutex::new(None),
            views: Mutex::new(None),
            record: Mutex::new(None),
            trials: self.trials,
            scenarios: self.scenarios,
            proofs: self.proofs,
            run_checks: self.run_checks,
            open_causes: self.open_causes,
            runs: self.runs,
            failing: self.failing,
            judged: self.judged,
            matters: self.matters,
            likely: self.likely,
            agents_said: self.agents_said,
            view_bases: self.view_bases,
            reaches: self.reaches,
            notifier: self.notifier,
            engine: self.engine,
            releases: self.releases,
            images: self.images,
            issuers: self.issuers,
            for_models: self.for_models,
            for_models_kept: self.for_models_kept,
            models_turn: self.models_turn,
            models_held: self.models_held,
            issuer_kept: self.issuer_kept,
            issuer_within: self.issuer_within,
            asked: self.asked,
            gate: self.gate,
            build_checks: self.build_checks,
            open_read: Mutex::new(None),
            judge: self.judge,
            sign_in: self.sign_in,
            draft_again_after: self.draft_again_after,
            unread: Mutex::new(BTreeMap::new()),
            closed: self.closed,
            on_main: self.on_main,
            declines: self.declines,
            trying: self.trying,
            declared: self.declared,
            placing: self.placing,
            services: self.services,
            ask_again_for: self.ask_again_for,
            judge_again_after: self.judge_again_after,
            refused: self.refused,
        }
    }

    /// The same keeper, keeping AX's objects in step with the record.
    pub fn with_ax(mut self, ax: Arc<dyn AxSync>) -> Self {
        self.ax = Some(ax);
        self
    }

    /// The same keeper, trying and drafting declarations.
    pub fn with_trials(mut self, trials: Arc<dyn trial::Trials>) -> Self {
        self.trials = Some(trials);
        self
    }

    pub fn with_releases(mut self, releases: Arc<dyn self_update::Releases>) -> Self {
        self.releases = Some(releases);
        self
    }

    /// The same keeper, looking for the plan's images in the charter's
    /// registry before it opens a change of a component.
    pub fn with_images(mut self, images: Arc<dyn images::Images>) -> Self {
        self.images = Some(images);
        self
    }

    pub fn with_scenarios(mut self, scenarios: Arc<dyn checks::scenario::Scenarios>) -> Self {
        self.scenarios = Some(scenarios);
        self
    }

    pub fn with_run_checks(mut self, run_checks: Arc<dyn checks::run::RunChecks>) -> Self {
        self.run_checks = Some(run_checks);
        self
    }

    /// The planner's inputs with today's date, when the keeper keeps one, so
    /// that pins run out on time.
    fn inputs_now(&self) -> plan::Inputs {
        let mut inputs = self.inputs.clone();
        if inputs.today.is_some() {
            inputs.today = Some(jiff::Timestamp::now().strftime("%Y-%m-%d").to_string());
        }
        if self.issuers.is_some() {
            inputs.issuer = self
                .issuer_kept
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .issuer()
                .unwrap_or_else(|| plan::Issuer::Unread("the keeper has not read it yet".into()));
        }
        if self.for_models.is_some() {
            let mut facts = self
                .for_models_kept
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .facts();
            if let plan::ForModels::Read(seen) | plan::ForModels::Old(seen, _) = &mut facts {
                seen.unpinned = self.unpinned();
            }
            inputs.for_models = Some(facts);
        }
        inputs
    }

    /// The same keeper, planning what models run on from what the cluster
    /// has of it, which it reads at each tick.
    pub fn with_for_models(mut self, for_models: Arc<dyn for_models::ReadForModels>) -> Self {
        self.for_models = Some(for_models);
        self
    }

    /// Reads again what the cluster has of what models run on, for this
    /// tick's plan. A read that fails is logged once for each reason.
    async fn read_for_models(&self) {
        let Some(for_models) = &self.for_models else {
            return;
        };
        let read = for_models.read().await;
        let mut kept = self
            .for_models_kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = kept.failing().map(str::to_owned);
        kept.take(read);
        if let Some(why) = kept.failing()
            && before.as_deref() != Some(why)
        {
            eprintln!(
                "tenir keeper: reading what the cluster has of what models run on failed: {why}; nothing of it is removed until it is read"
            );
        }
    }

    /// The same keeper, reading the issuer of the cluster's service account
    /// tokens at each tick.
    pub fn with_issuers(mut self, issuers: Arc<dyn issuer::ReadIssuer>) -> Self {
        self.issuers = Some(issuers);
        self
    }

    /// Reads the issuer of the cluster's service account tokens again, for
    /// this tick's plan. What it finds is logged when it changes; a read
    /// that fails after one that worked leaves the plan with the issuer
    /// read before.
    async fn read_issuer(&self) {
        let Some(issuers) = &self.issuers else {
            return;
        };
        let read = issuers.read().await;
        let mut kept = self
            .issuer_kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = kept.clone();
        kept.take(read, std::time::Instant::now());
        if kept.issuer() != before.issuer() || kept.failing() != before.failing() {
            match (kept.issuer(), kept.failing()) {
                (Some(plan::Issuer::Read(issuer)), None) => eprintln!(
                    "tenir keeper: the cluster's API server names the issuer {issuer} for service account tokens"
                ),
                (Some(plan::Issuer::Read(issuer)), Some(why)) => eprintln!(
                    "tenir keeper: reading the issuer of service account tokens failed: {why}; the keeper plans with {issuer}, read before"
                ),
                (Some(plan::Issuer::Unread(why)), _) => eprintln!(
                    "tenir keeper: reading the issuer of service account tokens failed: {why}; no door is installed until it is read"
                ),
                (None, _) => {}
            }
        }
    }

    /// Why `change`, the door's install that main moved past, waits rather
    /// than being caught up, if it does: the plan holds the door while the
    /// keeper has not read the issuer once since it started, and would
    /// otherwise close the pull request as one it no longer leads to, only
    /// to open it again once the read works. It waits [`Keeper::issuer_within`]
    /// at most from the first read that failed: past it, the pull request
    /// is caught up as any other, so that the rest of the platform moves. A
    /// keeper that made no read, as on a record that wants no door, does not
    /// wait. An upgrade or a settings change
    /// of a door in place is caught up as before, since the plan keeps the
    /// door's value while the issuer cannot be read.
    fn door_waits_for_the_issuer(&self, change: &ChangeStatus) -> Option<String> {
        let plan::Issuer::Unread(why) = self.inputs_now().issuer else {
            return None;
        };
        let install = change
            .change
            .branch
            .strip_prefix(&self.branch_prefix)
            .is_some_and(|entry| {
                entry.starts_with("install-door-") || entry.starts_with("install-model-door-")
            });
        // A wait starts with a read that failed: a keeper that has not read
        // since it started, because the record wants no door, waits for
        // nothing.
        let left = self
            .issuer_kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unread_for(std::time::Instant::now())
            .and_then(|unread| self.issuer_within.checked_sub(unread))
            .filter(|left| !left.is_zero())?;
        install.then(|| {
            format!(
                "it waits until the keeper can read which issuer the cluster's API server names for service account tokens, for {}m more at most: {why}",
                left.as_secs().div_ceil(60)
            )
        })
    }

    pub fn with_runs(mut self, runs: Arc<dyn runs::Runs>) -> Self {
        self.runs = Some(runs);
        self
    }

    pub fn with_notifier(mut self, notifier: Arc<notify::Notifier>) -> Self {
        self.notifier = Some(notifier);
        self
    }

    /// Where each failing run's failure started.
    fn diagnose(&self, record: &Snapshot, runs: &mut [checks::run::RunCheck]) {
        let Some(platform) = record.platforms.get(&self.cluster) else {
            return;
        };
        let changelog: Vec<_> = record
            .changelog
            .iter()
            .filter(|((c, _), _)| c == &self.cluster)
            .map(|((_, id), entry)| (id, entry))
            .collect();
        let charter = record.charters.get(&self.cluster);
        let others = runs.to_vec();
        for run in runs.iter_mut().filter(|r| !r.findings.is_empty()) {
            let Some(placed) = platform
                .workloads
                .iter()
                .find(|p| p.workload == run.workload)
            else {
                continue;
            };
            let model_host = record
                .workloads
                .get(&run.workload)
                .and_then(|d| d.workload.reach.model.as_ref())
                .and_then(|m| charter.and_then(|c| c.credentials.get(m)))
                .map(|c| c.host.as_str().to_owned());
            let time = |t: &Option<String>| {
                t.as_deref()
                    .and_then(|t| tenir_record::values::Timestamp::parse(t).ok())
            };
            let diagnosis = diagnose::diagnose(&diagnose::Clues {
                run,
                placed,
                model_host: model_host.as_deref(),
                failed_at: time(&run.started).unwrap_or_else(now),
                last_good_at: time(&run.last_good),
                changelog: &changelog,
                platform: &[],
                others: &others,
            });
            run.diagnosis = Some(diagnosis);
        }
    }

    /// The moves between kept and unmet that `runs` make, once for each
    /// cause, and the causes kept for the next tick: the workload, whether it
    /// became unmet, and the line.
    fn moves(
        &self,
        runs: &[checks::run::RunCheck],
    ) -> Vec<(tenir_record::values::WorkloadRef, bool, String)> {
        let Ok(mut open) = self.open_causes.lock() else {
            return Vec::new();
        };
        let mut moves = Vec::new();
        for run in runs {
            let now = run.causes();
            // A workload this keeper has not judged since it started was
            // told of its run before this one.
            let before = open
                .get(&run.workload)
                .cloned()
                .unwrap_or_else(|| run.before.iter().copied().collect());
            for finding in run.findings.iter().filter(|f| !before.contains(&f.cause)) {
                moves.push((
                    run.workload.clone(),
                    true,
                    format!(
                        "{} is unmet: its run {}: {}",
                        run.workload, run.job, finding.evidence
                    ),
                ));
            }
            if !before.is_empty() && now.is_empty() {
                moves.push((
                    run.workload.clone(),
                    false,
                    format!(
                        "{} is kept again: its run {} kept its promise",
                        run.workload, run.job
                    ),
                ));
            }
            open.insert(run.workload.clone(), now);
        }
        moves
    }

    /// Tells a crew, when the keeper has a notifier and the charter names the
    /// crew's webhook. A failed post does not stop the tick.
    async fn tell(&self, record: &Snapshot, crew: &tenir_record::Crew, line: &str, link: String) {
        if let (Some(notifier), Some(charter)) =
            (&self.notifier, record.charters.get(&self.cluster))
            && let Err(e) = notifier.post(charter, crew, line, &link).await
        {
            eprintln!("tenir keeper: {e}");
        }
    }

    /// What the last tick's sync of AX's objects did, once.
    pub fn last_ax_sync(&self) -> Option<Synced> {
        self.ax_synced.lock().ok().and_then(|mut s| s.take())
    }

    /// The declarations picked up since this was last asked.
    /// What the placing step said, at the last tick that reached it, of
    /// each agent that is not placed as accepted: why it waits or failed;
    /// and of each placed agent, when the door was seen to serve it or what it
    /// waits for ([`served`]).
    pub fn agents_said(&self) -> BTreeMap<tenir_record::values::WorkloadRef, String> {
        self.agents_said
            .lock()
            .map(|said| said.clone())
            .unwrap_or_default()
    }

    /// What the build under way said of the room when it opened, while the
    /// cluster seemed to lack it (room is said, and is no gate); nothing once
    /// its entry has closed or its change was closed without a merge, and
    /// nothing for a build that had the room, could not read it, or has no
    /// door.
    pub fn room_said(&self) -> Option<String> {
        self.room_said
            .lock()
            .ok()
            .and_then(|said| said.as_ref().map(|(_, words)| words.clone()))
    }

    /// What the build under way waits for, as the last tick saw it: nothing
    /// when no build is under way, or when nothing of it waits.
    pub fn build_waits(&self) -> Option<state::BuildWaits> {
        self.build_waits.lock().ok().and_then(|w| w.clone())
    }

    /// What the last tick saw of the workloads and the platform, once.
    pub fn last_views(&self) -> Option<state::Views> {
        self.views.lock().ok().and_then(|mut v| v.take())
    }

    /// The record as the last tick read it, once.
    pub fn last_record(&self) -> Option<Arc<Snapshot>> {
        self.record.lock().ok().and_then(|mut r| r.take())
    }

    pub fn picked_up(&self) -> Vec<declare::PickedUp> {
        self.picked_up
            .lock()
            .map(|mut p| std::mem::take(&mut *p))
            .unwrap_or_default()
    }
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// What the declared agents' trials' Jobs printed, as this keeper read
    /// it, by declaration: the line each Job measured, for a reader to hold
    /// the card against.
    pub fn trials_read(&self) -> Vec<(u64, agent_trial::Seen)> {
        self.trying
            .lock()
            .map(|t| t.read.clone())
            .unwrap_or_default()
    }

    /// One look at the record and one step at most.
    /// Stops the proof under way, when this keeper no longer leads.
    pub async fn stop_proof(&self) {
        self.proofs.stop().await;
    }

    pub async fn tick(&self) -> Status {
        if let Ok(mut last) = self.change_lines.lock() {
            *last = None;
        }
        let status = self.step().await;
        // A proof that runs, or a commit on main that the gate refused, ends
        // a tick before it looks at the pull requests. Their verdicts are
        // waited on all the same.
        let looked = self.change_lines.lock().is_ok_and(|l| l.is_some());
        if !looked {
            self.forget_open();
            if let Ok(changes) = self.open_now().await {
                self.watch_gate(&changes).await;
            }
        }
        status
    }

    /// The open pull requests as the last tick read them, once.
    pub fn last_changes(&self) -> Option<Vec<state::ChangeLine>> {
        self.change_lines.lock().ok().and_then(|mut l| l.take())
    }

    /// Looks at the gate's runs on the open pull requests, asks for another
    /// where one is due, and keeps how each pull request stands.
    async fn watch_gate(&self, changes: &[ChangeStatus]) -> Vec<state::ChangeLine> {
        self.gate.look(&self.host, changes, Timestamp::now()).await;
        let unjudged = self.gate.words();
        let lines: Vec<state::ChangeLine> = changes
            .iter()
            .map(|c| state::ChangeLine {
                number: c.change.number,
                title: c.title.clone(),
                author: c.author.clone(),
                gate: match &c.gate {
                    Gate::Passed => "passed".into(),
                    Gate::Pending => "pending".into(),
                    Gate::Failed { summary } => summary.clone(),
                },
                gate_run: unjudged.get(&c.change.number).cloned(),
            })
            .collect();
        if let Ok(mut last) = self.change_lines.lock() {
            *last = Some(lines.clone());
        }
        lines
    }

    async fn step(&self) -> Status {
        if let Ok(mut waits) = self.build_waits.lock() {
            *waits = None;
        }
        if let Some(sign_in) = &self.sign_in
            && let Some(why) = sign_in.missing()
        {
            if sign_in.waits() {
                self.say_once(format!("waiting: {why}"));
                return Status::AwaitingSignIn { why };
            }
            self.say_once(format!(
                "{why}; the keeper goes on and reads nothing from the registry until it is"
            ));
        }
        match self.decide().await {
            Ok(status) => status,
            Err(e) => Status::Failed {
                error: e.to_string(),
            },
        }
    }

    /// Moves each declaration that waits for its draft one step: its trial,
    /// then the card, which holds the completed files. Tenir pushes nothing
    /// onto the person's pull request: they commit the draft in their own
    /// name when they accept it.
    async fn draft(
        &self,
        main: &Snapshot,
        main_at: &tenir_githost::Revision,
        charter: &tenir_record::charter::Charter,
        trials: &dyn trial::Trials,
    ) -> Result<(), Error> {
        use tenir_record::workload::Completeness;
        // What the declared agents' trials need is worked out again on
        // every tick, from the declarations open now.
        if let Ok(mut trying) = self.trying.lock() {
            trying.start_tick();
        }
        let open = self.open_now().await?;
        if let Ok(mut trying) = self.trying.lock() {
            for status in &open {
                trying.seen_open(status.change.number);
            }
        }
        for status in self.each_by_itself(open, main, charter).await? {
            if charter.bot.matches(&status.author) {
                continue;
            }
            // Only Tenir's own marks count: one that anyone else writes
            // starts nothing.
            let comments = self.host.comments(&status.change).await?;
            if !declare::marked(&comments, charter, declare::DRAFTING)
                || declare::marked(&comments, charter, declare::REFUSED)
            {
                continue;
            }
            let record = self.at_head(&status.head).await?;
            let (head, errors) = &*record;
            let Some(workload) = model::declared::first_held(&status, head) else {
                continue;
            };
            // A card whose draft has no digest was made without reading the
            // image: it is made again.
            let folder = format!("workloads/{workload}");
            let file = head.files.get(&format!("{folder}/workload.yaml"));
            let bot = charter.bot.to_string();
            let answers = tenir_githost::drafted::Answers {
                comments: &comments,
                bot: &bot,
            };
            let card = answers.card(&folder, file.map(Vec::as_slice));
            // So is a card made on a main that moved since in what the card
            // reads: what it says may no longer hold, and `tenir accept`
            // waits for the new one.
            let mut carded = None;
            let mut again = match card.map(|c| (c, draft::without_digest(&c.body))) {
                None => None,
                Some((_, Some(unpinned))) => Some(unpinned),
                Some((card, None)) => {
                    match self.card_moved(&status, &card.body, main, main_at).await {
                        Some(moved) => Some(moved),
                        None => {
                            carded = tenir_githost::drafted::Draft::read(&card.body);
                            if carded.is_none() {
                                continue;
                            }
                            None
                        }
                    }
                }
            };
            if !errors.is_empty() {
                continue;
            }
            let Some(dir) = head.workload(workload.team.as_str(), workload.name.as_str()) else {
                continue;
            };
            if dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared {
                continue;
            }
            if !declare::drafts(dir.workload.workload_type) {
                continue;
            }
            // A head whose trial refused the image is not tried again: the
            // refusal on its pull request says so, after a restart too.
            if trying::refused_on(&comments, charter, &status.head) {
                continue;
            }
            // What is accepted is what was tried: an image the person
            // declares after the card gets a card of its own, and its own
            // trial, never the old card's measurements.
            let mut image_changed = false;
            if let Some(before) = carded {
                if self
                    .image_changed_since(status.change.number, &before, head, &workload)
                    .await
                {
                    again = Some(before);
                    image_changed = true;
                } else {
                    continue;
                }
            }
            // Nothing else is drafted over what a person changed since the
            // card.
            if !image_changed
                && let Some(before) = &again
                && !self.unchanged_since(before, head, &workload).await?
            {
                continue;
            }
            // An image that could not be read is tried again, not on every
            // tick.
            let number = status.change.number;
            let waits = self.unread.lock().ok().is_some_and(|unread| {
                unread
                    .get(&number)
                    .is_some_and(|u| u.head == status.head && std::time::Instant::now() < u.at)
            });
            if waits {
                continue;
            }
            // Only a model names no image, and Tenir drafts none.
            let Some(image) = dir.workload.image.as_ref().map(ToString::to_string) else {
                continue;
            };
            let declaration = declare::Declaration {
                change: status.change.clone(),
                workload: workload.clone(),
                author: status.author.clone(),
                head: status.head.clone(),
                image,
                declared: dir.workload.clone(),
            };
            // The author must still be on the team, by the charter on main,
            // for each step of the draft.
            if let Some(reason) = declare::refusal(charter, &workload, &status.author) {
                self.host
                    .comment(
                        &status.change,
                        &format!("{reason} The draft stops here.\n\n{}", declare::REFUSED),
                    )
                    .await?;
                trials.clean(&declaration).await;
                continue;
            }
            let trial::Progress::Done(found) =
                trials.advance(&declaration, main, &self.cluster).await
            else {
                continue;
            };
            // An agent is drafted from its inspection and its stage alone:
            // its trial is not built yet.
            // An agent whose image was not read, or not staged where the
            // charter names a registry, gets no draft: Tenir says why once
            // and tries again, as for a task.
            let is_agent = match dir.workload.workload_type {
                WorkloadType::Agent => true,
                WorkloadType::Task | WorkloadType::Model | WorkloadType::Service => false,
            };
            if is_agent {
                // What the keeper takes of the image stays within an
                // agent's bounds, whatever the stage printed.
                let mut found = *found;
                found.inspection = found.inspection.take().map(tenir_oci::Inspection::bounded);
                // What the trial of this head found, kept when the host
                // refused its card: the card is posted again without a new
                // trial.
                let kept = self
                    .trying
                    .lock()
                    .ok()
                    .and_then(|t| t.refused_card(number, &status.head));
                let mut found_trial = None;
                let card = match draft::agent_held(&found, charter) {
                    Some(why) => Err(why),
                    None => {
                        let agent = self.agent_draft(main, dir, &workload, charter, &found);
                        let step = match &agent {
                            Ok(_) if kept.is_some() => {
                                trying::Step::Card(kept.clone().unwrap_or_default())
                            }
                            Ok(agent) => {
                                self.agent_trial_step(trying::Ask {
                                    main,
                                    dir,
                                    workload: &workload,
                                    status: &status,
                                    comments: &comments,
                                    charter,
                                    declaration: &declaration,
                                    found: &found,
                                    agent,
                                    trials,
                                })
                                .await?
                            }
                            Err(why) => trying::Step::Held(why.clone()),
                        };
                        match (step, agent) {
                            // The stage Job stays while the trial goes on.
                            (trying::Step::Waits, _) => continue,
                            (trying::Step::Refused, _) => {
                                trials.clean(&declaration).await;
                                trials.clean_agent_trial(&declaration).await;
                                continue;
                            }
                            (trying::Step::Held(why), _) => Err(why),
                            (trying::Step::Card(trialled), Ok(mut agent)) => {
                                found_trial = Some(trialled.clone());
                                if let Some(trialled) = trialled {
                                    draft::with_trial(&mut agent, &dir.workload, *trialled);
                                } else if let Some(note) =
                                    trying::no_trial_note(main, &self.cluster, &workload)
                                {
                                    found.notes.push(note);
                                }
                                self.agent_card(
                                    main, head, dir, &workload, &status, charter, found, agent,
                                )
                                .await
                            }
                            (trying::Step::Card(_), Err(why)) => Err(why),
                        }
                    }
                };
                // A card the host refuses holds this declaration alone:
                // the others in the tick are drafted all the same.
                let card = card.map(|body| with_main(&body, main_at));
                let made = card.is_ok();
                let card = match card {
                    Ok(body) if body.chars().count() > tenir_githost::COMMENT_CHARS_MAX => {
                        Err(format!(
                            "The card would be {} characters, and the Git host takes at most {} in a comment. Its longest lines: {}.",
                            body.chars().count(),
                            tenir_githost::COMMENT_CHARS_MAX,
                            draft::longest_lines(&body)
                        ))
                    }
                    Ok(body) => match self.host.comment(&status.change, &body).await {
                        Ok(()) => Ok(()),
                        Err(e) => Err(format!("The Git host refused the card: {e}.")),
                    },
                    Err(why) => Err(why),
                };
                match card {
                    Ok(()) => {
                        if let Ok(mut unread) = self.unread.lock() {
                            unread.remove(&number);
                        }
                        if let Ok(mut trying) = self.trying.lock() {
                            trying.card_posted(number);
                        }
                    }
                    Err(why) => {
                        // A card made and refused by the host keeps what
                        // the trial found for its head: the card is posted
                        // again later with no new trial, and a new push
                        // tries again.
                        if made
                            && let Some(trialled) = found_trial
                            && let Ok(mut trying) = self.trying.lock()
                        {
                            trying.card_refused(number, &status.head, trialled);
                        }
                        if let Err(e) = self
                            .hold_agent_draft(&status, &workload, &comments, charter, why)
                            .await
                        {
                            self.say_once(format!(
                                "#{number}, {workload}: Tenir could not say why it holds the draft: {e}"
                            ));
                        }
                    }
                }
                trials.clean(&declaration).await;
                trials.clean_agent_trial(&declaration).await;
                continue;
            }
            let draft_allocation = charter
                .allocations
                .get(
                    &Name::new(tenir_record::charter::DRAFT)
                        .map_err(|e| Error::Change(e.to_string()))?,
                )
                .cloned()
                .ok_or_else(|| Error::Change("the charter has no draft allocation".into()))?;
            let sized = draft::size(found.result.as_ref(), &draft_allocation);
            let labelled = found
                .inspection
                .as_ref()
                .map(|i| draft::labelled(&i.labels))
                .unwrap_or_default();
            let mut completed = draft::complete(&dir.workload, &found, &sized);
            // A draft without its image read would name no digest, which the
            // gate refuses: Tenir says what is missing, keeps the
            // declaration open and tries again.
            let unread = found
                .unread
                .clone()
                .or_else(|| draft::unpinned(&completed).then(|| found.notes.join(" ")));
            if let Some(why) = unread {
                self.hold_draft(&status, &workload, &comments, charter, why)
                    .await?;
                trials.clean(&declaration).await;
                continue;
            }
            if let Ok(mut unread) = self.unread.lock() {
                unread.remove(&number);
            }
            draft::reach_from(&mut completed, &labelled.hosts, charter);
            let mut drafted = tenir_githost::drafted::Draft {
                on: status.head.clone(),
                files: std::collections::BTreeMap::new(),
            };
            let mut scenarios: Vec<Name> = dir.scenarios.keys().cloned().collect();
            for (name, scenario) in &labelled.scenarios {
                if dir.scenarios.contains_key(name) {
                    continue;
                }
                drafted.files.insert(
                    format!(
                        "workloads/{}/{}/scenarios/{name}/scenario.yaml",
                        workload.team, workload.name
                    ),
                    draft::scenario_file(name, scenario).into_bytes(),
                );
                scenarios.push(name.clone());
            }
            scenarios.sort();
            draft::pass_for(&mut completed, scenarios.len(), &labelled);
            let text = draft::file(&completed);
            let path = format!(
                "workloads/{}/{}/workload.yaml",
                workload.team, workload.name
            );
            drafted.files.insert(path, text.into_bytes());
            // The declaration's own files over main as it is, as `tenir
            // accept` says the card again once main moved.
            let (with_draft, _) = tenir_api::card::over_main(
                main,
                &head.files,
                &format!("workloads/{}/{}", workload.team, workload.name),
                &drafted.files,
            );
            let needs_ops = draft::dry_run(main, &with_draft, &status.author, &self.packs);
            let mut found = found;
            found.notes.extend(labelled.notes);
            let words = self.draft_words(&workload, &found).await;
            let calls = draft::models_called(&with_draft, &completed);
            let body = draft::card(&draft::Card {
                workload: &workload,
                completed: &completed,
                found: &found,
                charter,
                needs_ops: &needs_ops,
                calls: &calls,
                scenarios: &scenarios,
                words: words.as_deref(),
                drafted: &drafted,
            });
            self.host
                .comment(&status.change, &with_main(&body, main_at))
                .await?;
            trials.clean(&declaration).await;
        }
        if let Ok(mut trying) = self.trying.lock() {
            trying.end_tick();
        }
        Ok(())
    }

    /// The card of an agent's draft, with its completed files: from what the
    /// stage read of the image, the charter on main and the team's other
    /// accepted workloads there. A draft whose image names no digest is
    /// not made: why, instead.
    /// The draft of a declared agent from its inspection and stage, the
    /// charter on main and the team's other accepted workloads there, before
    /// its trial. A draft whose image names no digest is not made: why,
    /// instead.
    fn agent_draft(
        &self,
        main: &Snapshot,
        dir: &tenir_record::snapshot::WorkloadDir,
        workload: &tenir_record::values::WorkloadRef,
        charter: &tenir_record::charter::Charter,
        found: &draft::Found,
    ) -> Result<draft::AgentDraft, String> {
        use tenir_record::workload::Completeness;
        let others: Vec<&tenir_record::workload::Workload> = main
            .workloads
            .iter()
            .filter(|(other, d)| {
                other.team == workload.team
                    && *other != workload
                    && d.workload.completeness(d.scenarios.len()) != Completeness::Declared
            })
            .map(|(_, d)| &d.workload)
            .collect();
        let agent = draft::complete_agent(&dir.workload, found, charter, &others);
        if let Some(image) = &agent.completed.image
            && image.digest().is_none()
        {
            return Err(format!(
                "Tenir read the image, but the draft would name {} with no digest, which the gate refuses.",
                image
            ));
        }
        Ok(agent)
    }

    #[allow(clippy::too_many_arguments)]
    async fn agent_card(
        &self,
        main: &Snapshot,
        head: &Snapshot,
        dir: &tenir_record::snapshot::WorkloadDir,
        workload: &tenir_record::values::WorkloadRef,
        status: &ChangeStatus,
        charter: &tenir_record::charter::Charter,
        mut found: draft::Found,
        mut agent: draft::AgentDraft,
    ) -> Result<String, String> {
        let labelled = found
            .inspection
            .as_ref()
            .map(|i| draft::labelled(&i.labels))
            .unwrap_or_default();
        draft::reach_from(&mut agent.completed, &labelled.hosts, charter);
        let mut drafted = tenir_githost::drafted::Draft {
            on: status.head.clone(),
            files: std::collections::BTreeMap::new(),
        };
        let mut scenarios: Vec<Name> = dir.scenarios.keys().cloned().collect();
        for (name, scenario) in &labelled.scenarios {
            if dir.scenarios.contains_key(name) {
                continue;
            }
            drafted.files.insert(
                format!(
                    "workloads/{}/{}/scenarios/{name}/scenario.yaml",
                    workload.team, workload.name
                ),
                draft::scenario_file(name, scenario).into_bytes(),
            );
            scenarios.push(name.clone());
        }
        scenarios.sort();
        draft::pass_for(&mut agent.completed, scenarios.len(), &labelled);
        drafted.files.insert(
            format!(
                "workloads/{}/{}/workload.yaml",
                workload.team, workload.name
            ),
            draft::agent_file_from(
                &agent.completed,
                agent
                    .trial
                    .as_ref()
                    .and_then(draft::Trialled::start_ms)
                    .is_some(),
            )
            .into_bytes(),
        );
        // The declaration's own files over main as it is: main moves while
        // an agent is drafted, by its trial and the platform's build, and
        // `tenir accept` brings main in before the gate judges it.
        let (with_draft, _) = tenir_api::card::over_main(
            main,
            &head.files,
            &format!("workloads/{}/{}", workload.team, workload.name),
            &drafted.files,
        );
        let needs_ops = draft::dry_run(main, &with_draft, &status.author, &self.packs);
        // A note on a label names the label as the image wrote it.
        found.notes.extend(
            labelled
                .notes
                .iter()
                .map(|n| draft::shown_within(n, draft::NOTE_CHARS_MAX)),
        );
        let words = self.draft_words(workload, &found).await;
        let calls = draft::models_called(&with_draft, &agent.completed);
        Ok(draft::agent_card(
            &draft::Card {
                workload,
                completed: &agent.completed,
                found: &found,
                charter,
                needs_ops: &needs_ops,
                calls: &calls,
                scenarios: &scenarios,
                words: words.as_deref(),
                drafted: &drafted,
            },
            &agent,
            &dir.workload,
        ))
    }

    /// Whether the workload's files at the head are those that Tenir drafted
    /// from, or the draft's own, committed as they were: nobody changed them
    /// since the card.
    /// The draft of a card made on a main that moved since in what the card
    /// says, when it was: the card is made again on main as it is. Main
    /// moved in what the card says where the charter moved, or where the
    /// other workloads moved and the card, said again over main as
    /// it is, says something else ([`draft::card_holds_on`]), as `tenir
    /// accept` tells. `None` for a card that names no main, or that still
    /// holds.
    async fn card_moved(
        &self,
        status: &ChangeStatus,
        body: &str,
        main: &Snapshot,
        main_at: &tenir_githost::Revision,
    ) -> Option<tenir_githost::drafted::Draft> {
        use tenir_githost::drafted;
        let number = status.change.number;
        let card_main = drafted::card_main(body).filter(|m| m != main_at)?;
        let draft = drafted::Draft::read(body)?;
        // What the card says rests on the declaration's head too.
        let key = (
            number,
            card_main.0.clone(),
            format!("{} {}", main_at.0, status.head.0),
        );
        if let Some(moved) = self.trying.lock().ok().and_then(|t| t.moved(&key)) {
            return moved.then_some(draft);
        }
        let file = draft
            .files
            .keys()
            .find(|p| p.ends_with("/workload.yaml"))?
            .clone();
        let (then, _) = self.source.record(&card_main).await.ok()?;
        let paths: Vec<String> = then
            .files
            .keys()
            .chain(main.files.keys())
            .filter(|p| drafted::card_reads(p, &file))
            .filter(|p| then.files.get(*p) != main.files.get(*p))
            .cloned()
            .collect();
        let moved = if paths.is_empty() {
            false
        } else if drafted::charter_moved(&paths) {
            true
        } else {
            let (head, _) = self.source.record(&status.head).await.ok()?;
            let folder = file.trim_end_matches("/workload.yaml");
            draft::card_holds_on(body, main, &head.files, folder, &status.author, &self.packs)
                .is_err()
        };
        if let Ok(mut trying) = self.trying.lock() {
            trying.saw_moved(key, moved);
        }
        moved.then_some(draft)
    }

    /// Whether the image the declaration names at `head` is another than
    /// the one it named when the card `draft` was made from it.
    async fn image_changed_since(
        &self,
        number: u64,
        draft: &tenir_githost::drafted::Draft,
        head: &Snapshot,
        workload: &tenir_record::values::WorkloadRef,
    ) -> bool {
        let now = head
            .workload(workload.team.as_str(), workload.name.as_str())
            .and_then(|d| d.workload.image.clone());
        let key = (
            number,
            format!("image {}", draft.on.0),
            now.as_ref().map(ToString::to_string).unwrap_or_default(),
        );
        if let Some(changed) = self.trying.lock().ok().and_then(|t| t.moved(&key)) {
            return changed;
        }
        let Ok((then, _)) = self.source.record(&draft.on).await else {
            return false;
        };
        let was = then
            .workload(workload.team.as_str(), workload.name.as_str())
            .and_then(|d| d.workload.image.clone());
        let changed = now.is_some() && was.is_some() && now != was;
        if let Ok(mut trying) = self.trying.lock() {
            trying.saw_moved(key, changed);
        }
        changed
    }

    async fn unchanged_since(
        &self,
        draft: &tenir_githost::drafted::Draft,
        head: &Snapshot,
        workload: &tenir_record::values::WorkloadRef,
    ) -> Result<bool, Error> {
        let Ok((on, _)) = self.source.record(&draft.on).await else {
            return Ok(false);
        };
        let folder = format!("workloads/{}/{}/", workload.team, workload.name);
        let paths: BTreeSet<&String> = head
            .files
            .keys()
            .chain(on.files.keys())
            .filter(|p| p.starts_with(&folder))
            .collect();
        Ok(paths.into_iter().all(|path| {
            let now = head.files.get(path);
            now == on.files.get(path) || (now.is_some() && now == draft.files.get(path))
        }))
    }

    /// Keeps a declaration open whose image could not be read: says why on
    /// its pull request, once for each head, and when to try again.
    async fn hold_draft(
        &self,
        status: &ChangeStatus,
        workload: &tenir_record::values::WorkloadRef,
        comments: &[tenir_githost::Comment],
        charter: &tenir_record::charter::Charter,
        why: String,
    ) -> Result<(), Error> {
        let line = why.clone();
        self.hold_draft_said(status, workload, comments, charter, why, line)
            .await
    }

    /// [`Self::hold_draft`] for an agent, whose reason may hold what its
    /// image or its stage's log says: its log line is one line, and nothing
    /// in its comment reads as one of Tenir's marks.
    async fn hold_agent_draft(
        &self,
        status: &ChangeStatus,
        workload: &tenir_record::values::WorkloadRef,
        comments: &[tenir_githost::Comment],
        charter: &tenir_record::charter::Charter,
        why: String,
    ) -> Result<(), Error> {
        let line: String = why
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(draft::HOLD_CHARS_MAX)
            .collect();
        let why = draft::held_reason(&why);
        self.hold_draft_said(status, workload, comments, charter, why, line)
            .await
    }

    async fn hold_draft_said(
        &self,
        status: &ChangeStatus,
        workload: &tenir_record::values::WorkloadRef,
        comments: &[tenir_githost::Comment],
        charter: &tenir_record::charter::Charter,
        why: String,
        line: String,
    ) -> Result<(), Error> {
        self.say_once(format!(
            "#{}, {workload}: no draft yet: {line}",
            status.change.number
        ));
        let mut tries = 0;
        let mut said = 0;
        if let Ok(unread) = self.unread.lock()
            && let Some(u) = unread
                .get(&status.change.number)
                .filter(|u| u.head == status.head)
        {
            tries = u.tries;
            said = u.said;
        }
        let mark = draft::unread_mark(&status.head, &why);
        // Nothing that a registry or a log says reads as one of Tenir's marks.
        let shown = why.replace("<!--", "<! --");
        let comment = !declare::marked(comments, charter, &mark);
        let last = comment && said + 1 == HOLD_COMMENTS_MAX;
        if comment && said >= HOLD_COMMENTS_MAX {
            eprintln!(
                "tenir keeper: #{} still holds {workload}, and says nothing more on this head",
                status.change.number
            );
        }
        if let Ok(mut unread) = self.unread.lock() {
            let wait = self
                .draft_again_after
                .saturating_mul(1 << tries.min(10))
                .min(DRAFT_AGAIN_AT_MOST);
            unread.insert(
                status.change.number,
                Unread {
                    head: status.head.clone(),
                    why: why.clone(),
                    tries: tries + 1,
                    said: said + u32::from(comment && said < HOLD_COMMENTS_MAX),
                    at: std::time::Instant::now() + wait,
                },
            );
        }
        if comment && said < HOLD_COMMENTS_MAX {
            let more = if last {
                "\n\nThis is the last comment on this head: Tenir goes on trying and says nothing more until the head changes or the draft comes."
            } else {
                ""
            };
            self.host
                .comment(
                    &status.change,
                    &format!(
                        "Tenir has not drafted `{workload}` yet. {shown}\n\nThe declaration stays open, and Tenir tries again by itself. Nothing is drafted while this holds.{more}\n\n{mark}"
                    ),
                )
                .await?;
        }
        Ok(())
    }

    /// A change of Tenir's that waits: on its gate, an approval or a person.
    /// An approval starts no run of the gate, so the gate's last verdict
    /// may be from before it: the keeper then asks the gate to judge the
    /// change again, once for each head and set of approvals it sees.
    async fn waiting(&self, change: ChangeStatus) -> Status {
        if change.gate != Gate::Passed && !change.approvals.is_empty() {
            let mut approvals = change.approvals.clone();
            approvals.sort();
            let seen = (change.head.clone(), approvals);
            let number = change.change.number;
            let asked = self
                .asked
                .lock()
                .ok()
                .and_then(|asked| asked.get(&number).cloned());
            if asked.as_ref() != Some(&seen) {
                match self.host.run_gate(&change.change).await {
                    Ok(()) => {
                        eprintln!(
                            "tenir keeper: #{number} is approved by {}, so the gate judges it again",
                            seen.1.join(", ")
                        );
                        if let Ok(mut asked) = self.asked.lock() {
                            asked.insert(number, seen);
                        }
                    }
                    Err(e) => {
                        eprintln!("tenir keeper: asking the gate to judge #{number} again: {e}");
                    }
                }
            }
        }
        waiting_on(change)
    }

    /// Whether a pull request is Tenir's own: one that the charter's bot
    /// opened. A pull request on a branch named as Tenir names its own, but
    /// opened by someone else, is theirs, and Tenir never merges it.
    fn own(&self, record: &Snapshot, change: &ChangeStatus) -> bool {
        record
            .charters
            .get(&self.cluster)
            .is_some_and(|charter| charter.bot.matches(&change.author))
    }

    /// Moves Tenir's own open repair changes on, or repairs the first
    /// failing workload that a repair suits.
    /// `busy` when a decision holds the platform back: then only repairs
    /// that touch no platform file are made. A repair that waits for its
    /// gate is judged against main, so it stops the others meanwhile.
    async fn repair(
        &self,
        record: &Snapshot,
        platform: &Platform,
        busy: bool,
    ) -> Result<Option<Status>, Error> {
        let prefix = format!("{}repair/", self.branch_prefix);
        for open in self.open_now().await? {
            if !open.change.branch.starts_with(&prefix) || !self.own(record, &open) {
                continue;
            }
            if self.close_moved_hold(record, &open).await? {
                continue;
            }
            if let MergeHold::Held { status, .. } = self.held_merge(record, &open).await? {
                return Ok(Some(status));
            }
            if open.gate == Gate::Passed {
                let revision = self.host.merge(&open.change).await?;
                return Ok(Some(Status::Merged {
                    change: open.change.number,
                    revision: revision.0,
                }));
            }
            return Ok(Some(self.waiting(open).await));
        }
        // A decision about a refused host that no longer stands is
        // withdrawn before anything else is repaired.
        let judged = self.judged.lock().map(|j| j.clone()).unwrap_or_default();
        for (id, decision) in &record.decisions {
            if decision.cluster != self.cluster {
                continue;
            }
            let Some(why) = decisions::reach_gone(decision, &judged) else {
                continue;
            };
            if let Some(status) = self.withdraw(record, id, decision, why).await? {
                return Ok(Some(status));
            }
        }
        let Some(charter) = record.charters.get(&self.cluster) else {
            return Ok(None);
        };
        let failing = self.failing.lock().map(|f| f.clone()).unwrap_or_default();
        for check in &failing {
            let (Some(diagnosis), Some(placed)) = (
                check.diagnosis.as_ref(),
                platform
                    .workloads
                    .iter()
                    .find(|p| p.workload == check.workload),
            ) else {
                continue;
            };
            // A paused workload runs nothing, and nothing is repaired.
            if placed.paused {
                continue;
            }
            // A run that a repair answered, or one that ran with less memory
            // than its workload has now, tells nothing more: the workload's
            // next run does.
            if repair::repaired(record, &self.cluster, check)
                || checks::run::ran_with_less(&check.result, placed)
            {
                continue;
            }
            let attempts = repair::tries(record, &self.cluster, check);
            let Some(chosen) = repair::choose(
                check,
                diagnosis,
                placed,
                &platform.workloads,
                record,
                charter,
                attempts,
            ) else {
                // What Tenir may not repair becomes one decision for its crew.
                let while_open = record
                    .workloads
                    .get(&check.workload)
                    .map(|d| d.workload.while_open)
                    .unwrap_or_default();
                let Some((stem, decision)) = decisions::for_run(
                    check,
                    placed,
                    &platform.workloads,
                    while_open,
                    charter,
                    &self.cluster,
                    attempts,
                    now(),
                ) else {
                    continue;
                };
                match self.open_decision(record, &stem, &decision).await? {
                    Some(status) => return Ok(Some(status)),
                    None => continue,
                }
            };
            let at = now();
            let entry = repair::entry(&chosen, check, diagnosis, charter, at);
            let stem = format!(
                "repair-{}-{}-{}",
                check.workload.team,
                check.workload.name,
                check.job.rsplit('-').next().unwrap_or("run")
            );
            let id = execute::entry_id(record, &self.cluster, &stem);
            let branch = format!("{prefix}{id}");
            if !self.closed.branch(&self.host, &branch).await?.is_free() {
                continue;
            }
            // A repair that rewrites the platform waits for the platform.
            if busy && !matches!(chosen, repair::Repair::RunAgain { .. }) {
                continue;
            }
            let mut files = tenir_githost::Files::new();
            match &chosen {
                repair::Repair::RunAgain { .. } => {
                    let Some(runs) = &self.runs else {
                        continue;
                    };
                    if runs.start(&check.workload).await.is_err() {
                        continue;
                    }
                }
                repair::Repair::Revert { entry: reverted } => {
                    let Some(before) = self.platform_before(record, reverted).await? else {
                        continue;
                    };
                    let reverted_files =
                        execute::platform_files(record, &self.cluster, &self.packs, &before)
                            .map_err(Error::Change)?;
                    // A revert that renders the pool's workers as they were
                    // restarts them, as the change it reverts did: it waits
                    // for every team's session driver to lead.
                    // The task whose run it repairs fails meanwhile, which a
                    // session's lost work would cost more than.
                    if self.pool_changes(record, platform, &reverted_files)
                        && let Some(held) = self
                            .drivers_wait(
                                record,
                                platform,
                                &format!("The repair that reverts {reverted}"),
                                "",
                                Overdue::Told,
                            )
                            .await
                    {
                        return Ok(Some(held));
                    }
                    files.extend(reverted_files);
                }
                repair::Repair::RaiseMemory { to, .. } => {
                    let memory = tenir_record::values::Quantity::parse(&format!("{to}Mi"))
                        .map_err(Error::Change)?;
                    let mut next = platform.clone();
                    if let Some(p) = next
                        .workloads
                        .iter_mut()
                        .find(|p| p.workload == check.workload)
                    {
                        p.allocation.memory = memory.clone();
                    }
                    let mut file_record = record.clone();
                    if let Some(dir) = file_record.workloads.get_mut(&check.workload)
                        && dir.workload.allocation.is_some()
                    {
                        dir.workload = dir.workload.resized_memory(memory);
                        files.insert(
                            format!(
                                "workloads/{}/{}/workload.yaml",
                                check.workload.team, check.workload.name
                            ),
                            Some(
                                serde_saphyr::to_string(&dir.workload)
                                    .map_err(|e| Error::Change(e.to_string()))?
                                    .into_bytes(),
                            ),
                        );
                    }
                    files.extend(
                        execute::platform_files(&file_record, &self.cluster, &self.packs, &next)
                            .map_err(Error::Change)?,
                    );
                }
            }
            files.insert(
                RecordPath::ChangelogEntry {
                    cluster: self.cluster.clone(),
                    entry: id,
                }
                .to_string(),
                Some(
                    serde_saphyr::to_string(&entry)
                        .map_err(|e| Error::Change(e.to_string()))?
                        .into_bytes(),
                ),
            );
            let title = entry.summary.clone();
            let change = branch::open(
                &self.host,
                tenir_githost::NewChange {
                    branch,
                    title: title.clone(),
                    body: format!(
                        "{}\n\nWhere it started: {}",
                        entry.reason, diagnosis.because
                    ),
                    files,
                },
            )
            .await?;
            return Ok(Some(Status::Opened {
                change: change.number,
                title,
            }));
        }
        Ok(None)
    }

    /// Pauses a placed workload that its decisions pause, or resumes one
    /// they no longer do: one change of Tenir's that sets its `paused`.
    async fn pause(&self, record: &Snapshot, platform: &Platform) -> Result<Option<Status>, Error> {
        for placed in &platform.workloads {
            let while_open = record
                .workloads
                .get(&placed.workload)
                .map(|d| d.workload.while_open)
                .unwrap_or_default();
            let wanted = decisions::pausing(record, &self.cluster, placed, while_open);
            if wanted == placed.paused {
                continue;
            }
            let w = &placed.workload;
            let (verb, branch) = if wanted {
                (
                    "Pause",
                    format!("{}pause/{}/{}", self.branch_prefix, w.team, w.name),
                )
            } else {
                (
                    "Resume",
                    format!("{}resume/{}/{}", self.branch_prefix, w.team, w.name),
                )
            };
            match self.closed.branch(&self.host, &branch).await? {
                Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
                Branch::Open(found) => {
                    if found.gate == Gate::Passed && self.own(record, &found) {
                        let revision = self.host.merge(&found.change).await?;
                        return Ok(Some(Status::Merged {
                            change: found.change.number,
                            revision: revision.0,
                        }));
                    }
                    return Ok(Some(self.waiting(found).await));
                }
                // A person closed it: it stays as it is.
                Branch::Closed(_) => continue,
            }
            let mut next = platform.clone();
            for p in &mut next.workloads {
                if &p.workload == w {
                    p.paused = wanted;
                }
            }
            let files = execute::platform_files(record, &self.cluster, &self.packs, &next)
                .map_err(Error::Change)?;
            let title = format!("{verb} {w} on {}", self.cluster);
            let body = if wanted {
                format!(
                    "A decision about `{w}` pauses it: its schedule is suspended, and Tenir starts none of its runs."
                )
            } else {
                format!("No decision about `{w}` pauses it any more: its schedule runs again.")
            };
            let change = branch::open(
                &self.host,
                tenir_githost::NewChange {
                    branch,
                    title: title.clone(),
                    body,
                    files,
                },
            )
            .await?;
            return Ok(Some(Status::Opened {
                change: change.number,
                title,
            }));
        }
        Ok(None)
    }

    /// Opens one decision for its crew, unless one for its cause is open: a
    /// change of Tenir's that adds it, which the crew is told about.
    async fn open_decision(
        &self,
        record: &Snapshot,
        stem: &str,
        decision: &tenir_record::decision::Decision,
    ) -> Result<Option<Status>, Error> {
        // An open decision for the cause, or one answered since the
        // workload was placed as it is, settles it.
        let since = decision.about.as_ref().and_then(|w| {
            record
                .platforms
                .get(&self.cluster)?
                .workloads
                .iter()
                .find(|p| &p.workload == w)?
                .placed_at
        });
        if decisions::settled(record, &self.cluster, &decision.cause, since) {
            return Ok(None);
        }
        let decision = &self.worded(decision).await;
        let stamp = decision
            .opened_at
            .to_string()
            .replace(['-', ':'], "")
            .to_lowercase();
        let stamp = stamp
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end_matches('z');
        let id = Id::new(format!("{stamp}-{stem}")).map_err(|e| Error::Change(e.to_string()))?;
        let branch = format!("{}repair/decide-{stem}", self.branch_prefix);
        // One under way waits, and one a person closed stays closed.
        if matches!(
            self.closed.branch(&self.host, &branch).await?,
            Branch::Open(_) | Branch::Closed(_)
        ) {
            return Ok(None);
        }
        let title = format!("A decision for {}: {}", decision.owner, decision.question);
        let change = branch::open(
            &self.host,
            tenir_githost::NewChange {
                branch,
                title: title.clone(),
                body: format!(
                    "{}\n\nMeanwhile: {}\n\nAnswer it with `tenir decide {id} <option>`. If your computer knows several clusters, add `--cluster {}`.",
                    decision.question, decision.fallback, decision.cluster
                ),
                files: [(
                    RecordPath::Decision { id }.to_string(),
                    Some(
                        serde_saphyr::to_string(decision)
                            .map_err(|e| Error::Change(e.to_string()))?
                            .into_bytes(),
                    ),
                )]
                .into(),
            },
        )
        .await?;
        if let Some(notifier) = &self.notifier {
            let link = notifier.change(change.number);
            self.tell(record, &decision.owner, &title, link).await;
        }
        Ok(Some(Status::Opened {
            change: change.number,
            title,
        }))
    }

    /// Withdraws an open decision whose cause has gone: a change of Tenir's
    /// that writes why into it, which its crew is told about.
    async fn withdraw(
        &self,
        record: &Snapshot,
        id: &Id,
        decision: &tenir_record::decision::Decision,
        why: String,
    ) -> Result<Option<Status>, Error> {
        let branch = format!("{}repair/withdraw-{id}", self.branch_prefix);
        // One under way waits, and one a person closed stays closed.
        if matches!(
            self.closed.branch(&self.host, &branch).await?,
            Branch::Open(_) | Branch::Closed(_)
        ) {
            return Ok(None);
        }
        let mut withdrawn = decision.clone();
        withdrawn.withdrawn = Some(tenir_record::decision::Withdrawn {
            at: now(),
            why: why.clone(),
        });
        let title = format!("Withdraw the decision for {}: {why}", decision.owner);
        let change = branch::open(
            &self.host,
            tenir_githost::NewChange {
                branch,
                title: title.clone(),
                body: format!("{}\n\nTenir no longer asks this: {why}", decision.question),
                files: [(
                    RecordPath::Decision { id: id.clone() }.to_string(),
                    Some(
                        serde_saphyr::to_string(&withdrawn)
                            .map_err(|e| Error::Change(e.to_string()))?
                            .into_bytes(),
                    ),
                )]
                .into(),
            },
        )
        .await?;
        if let Some(notifier) = &self.notifier {
            let link = notifier.change(change.number);
            self.tell(record, &decision.owner, &title, link).await;
        }
        Ok(Some(Status::Opened {
            change: change.number,
            title,
        }))
    }

    /// The decision in the engine's words: the same options, in the same
    /// order, with their summaries and costs reworded; as code wrote it
    /// without an engine, or when the engine fails.
    async fn worded(
        &self,
        decision: &tenir_record::decision::Decision,
    ) -> tenir_record::decision::Decision {
        let bundle = evidence::word_decision(decision);
        let mut worded = decision.clone();
        if let Ok(Some(tenir_engine::Output::WordDecision(text))) = self
            .engine
            .run(&bundle.job, tenir_engine::Limits::default())
            .await
        {
            worded.question = text.question;
            for (option, words) in worded.options.iter_mut().zip(text.options) {
                option.summary = words.summary;
                option.cost = words.cost;
            }
        }
        worded
    }

    /// Where the charter names a pull Secret for Tenir's image, the session
    /// driver of each team with a placed agent runs it in the team's runs
    /// namespace, where the user makes the Secret and Tenir writes none. A
    /// driver whose pods wait to pull it is said in that team's agents' own
    /// status: the agent's wait, not the keeper's failure. Only the driver's
    /// pods and Tenir's image are read: a task's pod there runs its owner's
    /// image. What an agent already says (a wait for versions, a render
    /// that failed) stays first.
    async fn name_pull_waits(
        &self,
        record: &Snapshot,
        platform: &Platform,
        said: &mut BTreeMap<tenir_record::values::WorkloadRef, String>,
    ) {
        let Some(secret) = record
            .charters
            .get(&self.cluster)
            .and_then(|c| c.registry())
            .and_then(|r| r.pull_secret())
        else {
            return;
        };
        let image = tenir_packs::render::door::tenir_image(platform, &self.packs);
        let mut teams: BTreeMap<&tenir_record::Name, Option<String>> = BTreeMap::new();
        for placed in &platform.agents {
            let team = &placed.workload.team;
            if !teams.contains_key(team) {
                let namespace = tenir_packs::render::runs_namespace(team);
                teams.insert(
                    team,
                    self.checker
                        .driver_pull_wait(&namespace, secret, &image)
                        .await,
                );
            }
            if let Some(Some(words)) = teams.get(team) {
                said.entry(placed.workload.clone())
                    .or_insert_with(|| words.clone());
            }
        }
    }

    /// The engine's explanation of a failing run, in its owner's terms;
    /// nothing without an engine, or when it fails.
    async fn explained(&self, record: &Snapshot, check: &checks::run::RunCheck) -> Option<String> {
        let recent: Vec<String> = record
            .changelog
            .iter()
            .filter(|((c, _), _)| c == &self.cluster)
            .rev()
            .take(5)
            .map(|(_, e)| e.summary.clone())
            .collect();
        let bundle = evidence::explain(check, &[], &recent);
        match self
            .engine
            .run(&bundle.job, tenir_engine::Limits::default())
            .await
        {
            Ok(Some(tenir_engine::Output::Explain(e))) => {
                Some(format!("{} {}", e.cause, e.explanation))
            }
            _ => None,
        }
    }

    /// The engine's wording of a draft, under its card: the promise and the
    /// questions left open. Nothing without an engine, or when it fails.
    async fn draft_words(
        &self,
        workload: &tenir_record::values::WorkloadRef,
        found: &draft::Found,
    ) -> Option<String> {
        let bundle = evidence::draft(workload, found, None);
        match self
            .engine
            .run(&bundle.job, tenir_engine::Limits::default())
            .await
        {
            Ok(Some(tenir_engine::Output::Draft(d))) => Some(draft::words(&d)),
            _ => None,
        }
    }

    /// A local patch the engine proposes for a step that failed its checks,
    /// as a pull request for ops to review. The keeper never merges it.
    async fn propose_patch(
        &self,
        record: &Snapshot,
        component: &Component,
        step: &str,
        failure: &str,
    ) -> Result<(), Error> {
        let Some(pack) = self.packs.get(component.pack.as_str()) else {
            return Ok(());
        };
        let prefix = pack.folder(&self.cluster, &component.name);
        let files: Vec<(String, String)> = record
            .files
            .range(prefix.clone()..)
            .take_while(|(path, _)| path.starts_with(&prefix))
            .filter_map(|(path, bytes)| {
                String::from_utf8(bytes.clone())
                    .ok()
                    .map(|text| (path.clone(), text))
            })
            .collect();
        if files.is_empty() {
            return Ok(());
        }
        let bundle = evidence::propose_patch(
            self.cluster.as_str(),
            component.name.as_str(),
            step,
            failure,
            &files,
        );
        let Ok(Some(tenir_engine::Output::ProposePatch(proposal))) = self
            .engine
            .run(&bundle.job, tenir_engine::Limits::default())
            .await
        else {
            return Ok(());
        };
        let branch = format!("{}propose/{}-{step}", self.branch_prefix, component.name);
        if !branch::branch(&self.host, &branch).await?.is_free() {
            return Ok(());
        }
        let patch = tenir_record::patch::LocalPatch {
            target: proposal.target.clone(),
            reason: Some(proposal.reason.clone()),
            patch: proposal
                .patch
                .iter()
                .map(|op| tenir_record::patch::PatchOp {
                    op: match op.op.as_str() {
                        "add" => tenir_record::patch::Op::Add,
                        "remove" => tenir_record::patch::Op::Remove,
                        _ => tenir_record::patch::Op::Replace,
                    },
                    path: op.path.clone(),
                    value: op
                        .value
                        .as_deref()
                        .and_then(|v| serde_json::from_str(v).ok()),
                })
                .collect(),
        };
        let path = format!(
            "platform/{}/patches/{}-{step}.yaml",
            self.cluster, component.name
        );
        let mut files = record.files.clone();
        let text = serde_saphyr::to_string(&patch).map_err(|e| Error::Change(e.to_string()))?;
        files.insert(path.clone(), text.clone().into_bytes());
        let (patched, _) = Snapshot::from_files(files);
        let platform = record
            .platforms
            .get(&self.cluster)
            .cloned()
            .ok_or_else(|| Error::Change("the cluster has no platform".into()))?;
        // A patch that does not render is the engine's mistake; it does not
        // stop the keeper.
        let Ok(mut changed) =
            execute::platform_files(&patched, &self.cluster, &self.packs, &platform)
        else {
            return Ok(());
        };
        changed.insert(path, Some(text.into_bytes()));
        let title = format!(
            "A patch for ops to review: {}'s {step} step",
            component.name
        );
        let change = branch::open(&self.host, tenir_githost::NewChange {
                branch,
                title: title.clone(),
                body: format!(
                    "The {step} step of {} failed its checks: {failure}\n\nThe engine proposes a local patch to {}: {}\n\nOps review it; Tenir does not merge it.",
                    component.name, proposal.target, proposal.reason
                ),
                files: changed,
            })
            .await?;
        if let Some(notifier) = &self.notifier {
            let link = notifier.change(change.number);
            self.tell(record, &tenir_record::Crew::Ops, &title, link)
                .await;
        }
        Ok(())
    }

    /// A new version proven beside the running one: Tenir switches to it
    /// once its scenarios pass, or once its team decides to. When they fail,
    /// its team has one decision, and the running version keeps running.
    async fn versions(
        &self,
        record: &Snapshot,
        platform: &Platform,
    ) -> Result<Option<Status>, Error> {
        for placed in &platform.workloads {
            let Some(candidate) = placed.next.as_deref() else {
                continue;
            };
            let w = &placed.workload;
            let cause = decisions::version_cause(candidate);
            let switch = match checks::scenario::passed(record, &self.cluster, candidate) {
                None => continue,
                Some(true) => true,
                Some(false) => match decisions::answer(record, &self.cluster, &cause) {
                    Some(option) => option == "use-new-version",
                    None => {
                        let failed: Vec<String> =
                            checks::scenario::proof(record, &self.cluster, candidate)
                                .map(|e| {
                                    e.steps
                                        .iter()
                                        .filter(|s| s.result == Some(StepResult::Failed))
                                        .map(|s| s.summary.clone())
                                        .collect()
                                })
                                .unwrap_or_default();
                        let (stem, decision) = decisions::for_version(
                            placed,
                            candidate,
                            &failed,
                            &self.cluster,
                            now(),
                        );
                        if let Some(status) = self.open_decision(record, &stem, &decision).await? {
                            return Ok(Some(status));
                        }
                        continue;
                    }
                },
            };
            if !switch {
                continue;
            }
            let branch = format!(
                "{}switch/{}/{}-{}",
                self.branch_prefix,
                w.team,
                w.name,
                checks::scenario::short(&candidate.image)
            );
            match self.closed.branch(&self.host, &branch).await? {
                // A switch merged before, while the record still holds the
                // new version beside the running one, since main was reset
                // or the switch reverted, is opened again.
                Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
                Branch::Open(found) => {
                    if found.gate == Gate::Passed && self.own(record, &found) {
                        let revision = self.host.merge(&found.change).await?;
                        return Ok(Some(Status::Merged {
                            change: found.change.number,
                            revision: revision.0,
                        }));
                    }
                    return Ok(Some(self.waiting(found).await));
                }
                // What a person closed stays closed.
                Branch::Closed(_) => continue,
            }
            let mut next = platform.clone();
            for p in &mut next.workloads {
                if &p.workload == w {
                    *p = tenir_record::platform::Placed {
                        next: None,
                        ..candidate.clone()
                    };
                }
            }
            let files = execute::platform_files(record, &self.cluster, &self.packs, &next)
                .map_err(Error::Change)?;
            let title = format!("Switch {w} to its new version on {}", self.cluster);
            let change = branch::open(
                &self.host,
                tenir_githost::NewChange {
                    branch,
                    title: title.clone(),
                    body: format!(
                        "`{w}` now runs `{}`, made from `{}`.",
                        candidate.image, candidate.original
                    ),
                    files,
                },
            )
            .await?;
            return Ok(Some(Status::Opened {
                change: change.number,
                title,
            }));
        }
        Ok(None)
    }

    /// A draft whose period ends soon: its team hears once. A draft whose
    /// period is over: Tenir retires it, its files and its placement.
    async fn expire(
        &self,
        record: &Snapshot,
        platform: &Platform,
    ) -> Result<Option<Status>, Error> {
        let Some(charter) = record.charters.get(&self.cluster) else {
            return Ok(None);
        };
        let prefix = format!("{}repair/", self.branch_prefix);
        for due in expiry::due(record, &self.cluster, now()) {
            let (workload, stem, summary, reason) = match &due {
                expiry::Due::Notice { workload, ends } => {
                    let placed_at = platform
                        .workloads
                        .iter()
                        .find(|p| &p.workload == workload)
                        .and_then(|p| p.placed_at)
                        .unwrap_or_else(now);
                    (
                        workload,
                        expiry::notice_stem(workload, &placed_at),
                        format!("{workload}'s draft period ends at {ends}"),
                        format!(
                            "{workload} has no scenarios, so it runs as a draft; Tenir retires it at {ends} unless its owner adds scenarios"
                        ),
                    )
                }
                expiry::Due::Retire { workload, ended } => (
                    workload,
                    format!("retire-{}-{}", workload.team, workload.name),
                    format!("Retire {workload}: its draft period ended at {ended}"),
                    format!("{workload} ran as a draft, without scenarios, until {ended}"),
                ),
            };
            let branch = format!("{prefix}{stem}");
            if !self.closed.branch(&self.host, &branch).await?.is_free() {
                continue;
            }
            let at = now();
            let entry = tenir_record::ChangelogEntry {
                kind: tenir_record::changelog::ChangelogKind::ChangelogEntry,
                version: tenir_record::Version::V1alpha1,
                summary: summary.clone(),
                reason,
                class: tenir_record::ChangeClass::WorkloadSameVersion,
                undo: tenir_record::UndoKind::Revert,
                rule: tenir_record::changelog::Rule {
                    field: "authority.workload-same-version".into(),
                    authority: charter
                        .authority
                        .get(&tenir_record::charter::AuthorityClass::WorkloadSameVersion)
                        .copied()
                        .unwrap_or(tenir_record::charter::Authority::Ask),
                },
                workloads: vec![workload.clone()],
                opened_at: at,
                steps: Vec::new(),
                approvals: Vec::new(),
                outcome: Some(Outcome::Done),
            };
            let id = execute::entry_id(record, &self.cluster, &stem);
            let mut files = tenir_githost::Files::new();
            if let expiry::Due::Retire { .. } = due {
                let dir = format!("workloads/{}/{}/", workload.team, workload.name);
                for path in record.files.keys().filter(|p| p.starts_with(&dir)) {
                    files.insert(path.clone(), None);
                }
                let mut next = platform.clone();
                next.workloads.retain(|p| &p.workload != workload);
                let mut without = record.clone();
                without.workloads.remove(workload);
                files.extend(
                    execute::platform_files(&without, &self.cluster, &self.packs, &next)
                        .map_err(Error::Change)?,
                );
            }
            files.insert(
                RecordPath::ChangelogEntry {
                    cluster: self.cluster.clone(),
                    entry: id,
                }
                .to_string(),
                Some(
                    serde_saphyr::to_string(&entry)
                        .map_err(|e| Error::Change(e.to_string()))?
                        .into_bytes(),
                ),
            );
            let change = branch::open(
                &self.host,
                tenir_githost::NewChange {
                    branch,
                    title: summary.clone(),
                    body: entry.reason.clone(),
                    files,
                },
            )
            .await?;
            if let (expiry::Due::Notice { .. }, Some(notifier)) = (&due, &self.notifier) {
                let link = notifier.workload(workload);
                self.tell(
                    record,
                    &tenir_record::Crew::Team(workload.team.clone()),
                    &summary,
                    link,
                )
                .await;
            }
            return Ok(Some(Status::Opened {
                change: change.number,
                title: summary,
            }));
        }
        Ok(None)
    }

    /// A generated file on main that is not what its sources render to:
    /// one decision for ops, and once answered, the change that adopts or
    /// reverts the edit.
    async fn bypass(&self, record: &Snapshot) -> Result<Option<Status>, Error> {
        // A tree another release rendered cannot be judged by this one; the
        // planner moves the component this release does not pin.
        if record
            .platforms
            .get(&self.cluster)
            .and_then(|platform| tenir_packs::render::another_release(platform, &self.packs))
            .is_some()
        {
            return Ok(None);
        }
        let prefix = format!("{}platform/{}/", "", self.cluster);
        let mut mismatches: Vec<_> =
            tenir_packs::render::check(record, &self.packs, &tenir_packs::render::ArgoCd)
                .into_iter()
                .filter(|m| m.path.starts_with(&prefix) && !m.path.contains("/patches/"))
                .collect();
        // What a model on trial is due, its own change writes.
        if let Some(platform) = record.platforms.get(&self.cluster) {
            let differ: Vec<&str> = mismatches.iter().map(|m| m.path.as_str()).collect();
            let renewed = model::renewed(platform, &self.cluster, &differ);
            mismatches.retain(|m| !renewed.contains(&m.path));
        }
        let branches = format!("{}repair/bypass-", self.branch_prefix);
        // Answered decisions act once.
        for (id, decision) in record.decisions.iter().filter(|(_, d)| {
            d.cluster == self.cluster && d.cause.starts_with("generated/") && d.answer.is_some()
        }) {
            let path = decision.cause.trim_start_matches("generated/").to_owned();
            if !mismatches.iter().any(|m| m.path == path) {
                continue;
            }
            let option = decision
                .answer
                .as_ref()
                .map(|a| a.option.to_string())
                .unwrap_or_default();
            let branch = format!("{branches}{id}-{option}");
            if !self.closed.branch(&self.host, &branch).await?.is_free() {
                continue;
            }
            let Some(platform) = record.platforms.get(&self.cluster) else {
                continue;
            };
            let (title, files) = if option == "adopt" {
                let tree = tenir_packs::render::render(
                    record,
                    &self.cluster,
                    &self.packs,
                    &tenir_packs::render::ArgoCd,
                )
                .map_err(|e| Error::Change(format!("{e:?}")))?;
                let rendered = tree
                    .files
                    .iter()
                    .find(|(p, _)| p.to_string() == path)
                    .map(|(_, b)| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_default();
                let edited = record
                    .files
                    .get(&path)
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_default();
                let component = path
                    .trim_start_matches(&prefix)
                    .split('/')
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let found =
                    bypass::patches(&component, &rendered, &edited).map_err(Error::Change)?;
                let mut files = tenir_githost::Files::new();
                for (file, patch) in found {
                    files.insert(
                        format!("{prefix}patches/{file}"),
                        Some(
                            serde_saphyr::to_string(&patch)
                                .map_err(|e| Error::Change(e.to_string()))?
                                .into_bytes(),
                        ),
                    );
                }
                (format!("Adopt the edit of {path} as a local patch"), files)
            } else {
                (
                    format!("Render {path} from its sources again"),
                    execute::platform_files(record, &self.cluster, &self.packs, platform)
                        .map_err(Error::Change)?,
                )
            };
            let change = branch::open(
                &self.host,
                tenir_githost::NewChange {
                    branch,
                    title: title.clone(),
                    body: format!("Ops answered {id}: {option}."),
                    files,
                },
            )
            .await?;
            return Ok(Some(Status::Opened {
                change: change.number,
                title,
            }));
        }
        // A file that differs, and no decision about it yet.
        for m in &mismatches {
            let cause = bypass::cause(&m.path);
            let decided = record
                .decisions
                .values()
                .any(|d| d.cluster == self.cluster && d.cause == cause);
            if decided {
                continue;
            }
            let at = now();
            let decision = bypass::decision(&self.cluster, &m.path, &m.message, at);
            let stem = m
                .path
                .trim_start_matches(&prefix)
                .replace(['/', '.'], "-")
                .to_lowercase();
            let stamp = at.to_string().replace(['-', ':'], "").to_lowercase();
            let stamp = stamp
                .split('.')
                .next()
                .unwrap_or_default()
                .trim_end_matches('z');
            let id = Id::new(format!("{stamp}-bypass-{stem}"))
                .map_err(|e| Error::Change(e.to_string()))?;
            let branch = format!("{branches}{stem}");
            // One under way waits, and one a person closed stays closed.
            if matches!(
                self.closed.branch(&self.host, &branch).await?,
                Branch::Open(_) | Branch::Closed(_)
            ) {
                continue;
            }
            let title = format!("A decision for ops: {}", decision.question);
            let change = branch::open(
                &self.host,
                tenir_githost::NewChange {
                    branch,
                    title: title.clone(),
                    body: format!("{}\n\nMeanwhile: {}", decision.question, decision.fallback),
                    files: [(
                        RecordPath::Decision { id }.to_string(),
                        Some(
                            serde_saphyr::to_string(&decision)
                                .map_err(|e| Error::Change(e.to_string()))?
                                .into_bytes(),
                        ),
                    )]
                    .into(),
                },
            )
            .await?;
            if let Some(notifier) = &self.notifier {
                let link = notifier.change(change.number);
                self.tell(record, &decision.owner, &title, link).await;
            }
            return Ok(Some(Status::Opened {
                change: change.number,
                title,
            }));
        }
        Ok(None)
    }

    /// The platform file as it was before a change of Tenir's, from the
    /// revision before the change's first merge.
    async fn platform_before(
        &self,
        record: &Snapshot,
        entry: &str,
    ) -> Result<Option<Platform>, Error> {
        execute::reverting(&self.source, record, &self.cluster, entry).await
    }

    /// The workloads' states and the platform's components, from the record
    /// at the head and the open pull requests that bring a workload's file.
    async fn observe(&self, record: &Snapshot) {
        if let Ok(mut last) = self.record.lock() {
            *last = Some(Arc::new(record.clone()));
        }
        let read = self.open_now().await;
        // The room's words last while their build is under way: not once its
        // entry has closed, nor when the record does not hold its entry and
        // its change is not open, as when ops closed it without a merge.
        if let Ok(mut said) = self.room_said.lock()
            && said.as_ref().is_some_and(|(id, _)| {
                match record.changelog.get(&(self.cluster.clone(), id.clone())) {
                    Some(entry) => entry.outcome.is_some(),
                    // Before it merges, the build's one change is its own.
                    None => read.as_ref().is_ok_and(|changes| {
                        let branch = format!("{}{id}", self.branch_prefix);
                        !changes.iter().any(|c| c.change.branch == branch)
                    }),
                }
            })
        {
            *said = None;
        }
        let Ok(changes) = read else {
            return;
        };
        let change_lines = self.watch_gate(&changes).await;
        let branches: Vec<(String, u64)> = changes
            .iter()
            .map(|c| (c.change.branch.clone(), c.change.number))
            .collect();
        let unjudged = self.gate.words();
        let mut entries: Vec<_> = record
            .changelog
            .iter()
            .filter(|((c, _), _)| c == &self.cluster)
            .collect();
        entries.sort_by_key(|e| std::cmp::Reverse(e.1.opened_at));
        let changelog_lines: Vec<state::ChangelogLine> = entries
            .into_iter()
            .take(state::CHANGELOG_KEPT)
            .map(|((_, id), e)| state::ChangelogLine {
                id: id.to_string(),
                summary: e.summary.clone(),
                opened_at: e.opened_at.to_string(),
                outcome: e.outcome.map(|o| format!("{o:?}").to_lowercase()),
            })
            .collect();
        let waiting: Vec<_> = changes
            .iter()
            .filter(|c| c.change.branch.starts_with(&self.branch_prefix))
            .cloned()
            .collect();
        let placements: Vec<state::Placement> = record
            .workloads
            .iter()
            .filter_map(|(workload, dir)| {
                let branch = materialise::branch(&self.branch_prefix, workload, &dir.workload);
                changes
                    .iter()
                    .find(|c| c.change.branch == branch)
                    .map(|c| state::Placement {
                        workload: workload.clone(),
                        change: c.change.number,
                        closed: false,
                    })
            })
            .collect();
        // A task's proof that is in a pull request has run: its view, made
        // from main, would say that it has not.
        let proofs: Vec<(String, String)> = record
            .platforms
            .get(&self.cluster)
            .into_iter()
            .flat_map(|platform| &platform.workloads)
            .filter_map(|placed| {
                let branch = checks::scenario::branch(&self.branch_prefix, placed);
                let open = changes.iter().find(|c| c.change.branch == branch)?;
                let number = open.change.number;
                let proof = match &open.gate {
                    Gate::Pending => self.gate.proof_waits(number),
                    Gate::Passed => format!("its proof merges from #{number}"),
                    Gate::Failed { summary } => format!(
                        "#{number}, which brings its proof, failed its gate: {}",
                        draft::shown_within(summary, 300)
                    ),
                };
                Some((
                    placed.workload.to_string(),
                    format!(
                        "its scenarios ran at {}, and {proof}",
                        checks::scenario::short(&placed.image)
                    ),
                ))
            })
            .collect();
        let mut open = Vec::new();
        for status in changes {
            if status.folders().is_empty() {
                continue;
            }
            // Tenir's card on the pull request, once it has drafted it.
            let charter = record.charters.get(&self.cluster);
            let comments = match charter {
                Some(_) => self.host.comments(&status.change).await.unwrap_or_default(),
                None => Vec::new(),
            };
            // A model is not drafted from an image, and says so itself, as a
            // file that does not read does.
            let (workloads, said) = self.said_of(&status, record, charter, &comments).await;
            let head = self.at_head(&status.head).await.ok();
            let file = |folder: &str| {
                let file = format!("{folder}/workload.yaml");
                head.as_ref().and_then(|head| head.0.files.get(&file))
            };
            let card = charter.and_then(|charter| {
                let bot = charter.bot.to_string();
                let answers = tenir_githost::drafted::Answers {
                    comments: &comments,
                    bot: &bot,
                };
                workloads.iter().find_map(|workload| {
                    let folder = format!("workloads/{workload}");
                    let card = answers.card(&folder, file(&folder).map(Vec::as_slice))?;
                    Some(draft::card_lines(&card.body))
                })
            });
            // The mark is of the pull request, whose file may be of another
            // type since.
            let is_agent = |workload: &tenir_record::values::WorkloadRef| {
                let kind = file(&format!("workloads/{workload}"))
                    .and_then(|file| tenir_githost::drafted::type_of(file));
                kind.is_none_or(|kind| kind == WorkloadType::Agent)
            };
            let agent = charter
                .is_some_and(|charter| declare::marked(&comments, charter, declare::AGENT))
                && workloads.iter().all(is_agent);
            open.extend(workloads.into_iter().map(|workload| state::OpenWorkload {
                workload,
                change: status.change.number,
                waits: self.unread.lock().ok().and_then(|unread| {
                    unread
                        .get(&status.change.number)
                        .filter(|u| u.head == status.head)
                        .map(|u| draft::hold_line(&u.why))
                }),
                drafted: card.is_some(),
                said: said.clone(),
                card: card.clone().unwrap_or_default(),
                agent,
            }));
        }
        let mut runs = match (&self.run_checks, record.platforms.get(&self.cluster)) {
            (Some(checks), Some(platform)) => checks.latest(&platform.workloads).await,
            _ => Vec::new(),
        };
        self.diagnose(record, &mut runs);
        if let Ok(mut failing) = self.failing.lock() {
            *failing = runs
                .iter()
                .filter(|r| !r.findings.is_empty())
                .cloned()
                .collect();
        }
        if let Ok(mut judged) = self.judged.lock() {
            judged.clone_from(&runs);
        }
        let mut moves = self.moves(&runs);
        for (workload, unmet, line) in &mut moves {
            if *unmet
                && let Some(check) = runs.iter().find(|r| &r.workload == workload)
                && let Some(why) = self.explained(record, check).await
            {
                *line = format!("{line}. Likely cause: {why}");
                if let Ok(mut likely) = self.likely.lock() {
                    likely.insert(workload.clone(), why);
                }
            }
        }
        for (workload, unmet, line) in &moves {
            if *unmet && let Some(notifier) = &self.notifier {
                let link = notifier.workload(workload);
                self.tell(
                    record,
                    &tenir_record::Crew::Team(workload.team.clone()),
                    line,
                    link,
                )
                .await;
            }
        }
        let matters = self.matters(record, &runs, &waiting, &unjudged).await;
        let mut workloads = state::workload_views(record, &self.cluster, &open, &runs);
        state::name_placements(&mut workloads, record, &self.cluster, &placements);
        state::name_proofs(&mut workloads, &proofs);
        state::name_gate(&mut workloads, &unjudged);
        if let Ok(mut bases) = self.view_bases.lock() {
            *bases = workloads
                .iter()
                .map(|v| (v.workload.clone(), v.because.clone()))
                .collect();
        }
        if let Ok(said) = self.agents_said.lock() {
            state::name_agent_waits(&mut workloads, &said);
        }
        state::name_agent_waits(&mut workloads, &self.reaches.tasks());
        // No approval moves a change that the gate does not judge.
        let judged: Vec<_> = waiting
            .into_iter()
            .filter(|c| !unjudged.contains_key(&c.change.number))
            .collect();
        let mut decisions = decisions::list(record, &self.cluster, &judged);
        decisions::name_answers(&mut decisions, &branches);
        if self.placing.on.is_some() {
            let said = self.placing.said();
            state::name_models(&mut workloads, record, &self.cluster, &said);
            state::name_gate(&mut workloads, &unjudged);
        }
        self.services.name(&mut workloads, record, &self.cluster);
        let views = state::Views {
            matters,
            slack: record
                .charters
                .get(&self.cluster)
                .and_then(|c| c.slack.clone()),
            console: record
                .charters
                .get(&self.cluster)
                .and_then(|c| c.console.clone()),
            workloads,
            components: state::component_views(record, &self.cluster),
            moves: moves.into_iter().map(|(_, _, line)| line).collect(),
            decisions,
            blocked: plan::plan(record, &self.cluster, &self.packs, &self.inputs_now()).blocked,
            changes: change_lines,
            changelog: changelog_lines,
        };
        if let Ok(mut last) = self.views.lock() {
            *last = Some(views);
        }
    }

    /// What a channel should show now: see [`matters`].
    async fn matters(
        &self,
        record: &Snapshot,
        runs: &[checks::run::RunCheck],
        waiting: &[tenir_githost::ChangeStatus],
        unjudged: &BTreeMap<u64, String>,
    ) -> Vec<tenir_chat::Matter> {
        // A reading is good for the stretch it was made in.
        let likely = match self.likely.lock() {
            Ok(mut likely) => {
                likely.retain(|w, _| {
                    runs.iter()
                        .any(|r| &r.workload == w && !r.findings.is_empty())
                });
                likely.clone()
            }
            Err(_) => BTreeMap::new(),
        };
        let left = match self.matters.lock() {
            Ok(memory) => memory.no_longer_waiting(waiting),
            Err(_) => Vec::new(),
        };
        let mut landed = BTreeMap::new();
        for change in left {
            if let Ok(status) = self.host.change(&change).await {
                landed.insert(change.number, status.state);
            }
        }
        let look = matters::Seen {
            record,
            cluster: &self.cluster,
            runs,
            waiting,
            record_url: self.notifier.as_ref().map(|n| n.record_url.as_str()),
            now: tenir_record::values::Timestamp::now(),
            likely: &likely,
            unjudged,
        };
        let seen = matters::seen(&look);
        match self.matters.lock() {
            Ok(mut memory) => memory.turn(&look, seen, &landed),
            Err(_) => seen,
        }
    }

    /// The platform that the record has, or one with nothing on it.
    fn platform_of(&self, record: &Snapshot) -> Platform {
        record
            .platforms
            .get(&self.cluster)
            .cloned()
            .unwrap_or_else(|| Platform {
                kind: PlatformKind::Platform,
                version: Version::V1alpha1,
                cluster: self.cluster.clone(),
                release: self_update::this_release(&self.packs),
                build: None,
                components: Vec::new(),
                workloads: Vec::new(),
                agents: Vec::new(),
                models: Vec::new(),
                retired_models: Vec::new(),
                former_callers: Vec::new(),
                services: Vec::new(),
            })
    }

    async fn decide(&self) -> Result<Status, Error> {
        let mut look = None;
        self.services.begins();
        let status = Box::pin(self.decide_with(&mut look)).await?;
        let done = match look {
            Some(look) => Box::pin(self.models_wait(look, &status)).await,
            None => None,
        };
        let status = done.unwrap_or(status);
        Box::pin(self.services_wait(&status)).await;
        Ok(status)
    }

    /// The tick's one step. `look` is what the models are looked at with
    /// where it ends before their turn.
    async fn decide_with(&self, look: &mut Option<in_turn::Look>) -> Result<Status, Error> {
        // What a proof runs against stays as it is while it runs: the keeper
        // only says how it goes.
        if let Some(going_on) = self.proofs.going_on().await {
            return Ok(going_on);
        }
        self.forget_open();
        self.closed.forget();
        let head = self.host.head().await?;
        self.reaches.begins(&head);
        // A commit on main that did not pass the gate never reaches the
        // cluster: the keeper judges it first, and Tenir moves nothing on
        // while main holds one.
        if let Some(judge) = &self.judge
            && let Some(status) = self.keep_main(judge, &head).await?
        {
            return Ok(status);
        }
        let (record, errors) = self.source.record(&head).await?;
        if !errors.is_empty() {
            return Ok(Status::Invalid {
                revision: head.0,
                errors: errors.iter().map(ToString::to_string).collect(),
            });
        }
        // A door trusts the issuer the API server names: it is read before
        // anything is planned, and only where the plan may want a door. So is
        // what the cluster has of what models run on.
        let models = self.for_models.is_some() && plan::may_want_models(&record, &self.cluster);
        if models || plan::may_want_door(&record, &self.cluster) {
            self.read_issuer().await;
        }
        if models {
            self.read_for_models().await;
        }
        self.observe(&record).await;
        let Some(charter) = record.charters.get(&self.cluster) else {
            return Ok(Status::NoCharter {
                cluster: self.cluster.to_string(),
            });
        };
        if charter.is_held() {
            return Ok(Status::Held {
                cluster: self.cluster.to_string(),
            });
        }
        self.withdraw_leftovers(&record, true, &head).await?;
        if self.judge.is_some()
            && let Some(status) = self.withdraw_refused(&record, &head).await?
        {
            return Ok(status);
        }
        if let Some(status) = self.bypass(&record).await? {
            return Ok(status);
        }
        let mut ax_changed = false;
        if let Some(ax) = &self.ax {
            let mut synced = ax.sync(&record, &self.cluster).await;
            ax_changed = !synced.ensured.is_empty();
            // The tasks killed runs left go, for the workloads without a run
            // Job that lives.
            if let (Some(runs), Some(platform)) = (&self.runs, record.platforms.get(&self.cluster))
            {
                let mut idle = Vec::new();
                for placed in &platform.workloads {
                    if let Ok(found) = runs.list(&placed.workload).await
                        && !found
                            .iter()
                            .any(|r| r.state == "running" || r.state == "waiting")
                    {
                        idle.push(placed.workload.clone());
                    }
                }
                let swept = ax.sweep(&record, &self.cluster, &idle).await;
                synced.deleted.extend(swept.deleted);
                synced.failed.extend(swept.failed);
            }
            if let Ok(mut last) = self.ax_synced.lock() {
                *last = Some(synced);
            }
        }
        // A model beside other workloads holds them all up: each is answered
        // once it has a pull request of its own.
        let alone = self
            .each_by_itself(self.open_now().await?, &record, charter)
            .await?;
        let picked = declare::pick_up_from(alone, &self.host, &self.source, charter).await?;
        if let Ok(mut last) = self.picked_up.lock() {
            last.extend(picked);
        }
        if let Some(trials) = &self.trials {
            self.draft(&record, &head, charter, trials.as_ref()).await?;
        }
        self.draft_models(&record, &head, charter).await?;
        // Every step of a change rewrites platform.yaml, so Tenir's open
        // changes for the cluster are the ones that touch it. Those of a
        // model's proof may not: one can hold a question alone, or what the
        // proof took. Their branches name the cluster.
        let platform_path = RecordPath::Platform {
            cluster: self.cluster.clone(),
        };
        let open: Vec<_> = self
            .open_now()
            .await?
            .into_iter()
            .filter(|c| {
                let mut paths = c.paths.iter();
                paths.any(|p| tenir_githost::is_under(p, &platform_path))
                    || self.of_a_proof(&c.change.branch)
                    || self.of_a_service_here(c)
            })
            .filter(|c| c.change.branch.starts_with(&self.branch_prefix) && self.own(&record, c))
            .collect();
        // A change that waits for its gate is judged against main, so
        // nothing else of Tenir's moves main meanwhile. When a person moves
        // main, the change is built again on main's head: what this tick
        // would open goes to the same pull request. A change of a
        // component's that the record no longer leads to is closed instead,
        // with a comment that says why.
        self.catch_up(None);
        // A pull request whose merge was held for the drivers merges only on
        // the main it was made on, and only while it is the plan's step:
        // otherwise Tenir closes it here, and this tick goes on as if it were
        // not open, so that the step opens again from main as it is, under
        // the same hold. Each of Tenir's open pull requests on the platform
        // is asked before anything of this tick can merge one, so no later
        // merge of the tick asks again: a step opened again, a settings
        // change, a way out beside a held pull request. A repair's pull
        // request, which need not touch `platform.yaml`, asks in `repair`.
        //
        // One window is left: a person's merge between this read and a merge
        // later in this tick. The host's merge names the pull request's head,
        // not main's, so it cannot be told to refuse a main that moved; the
        // window is the rest of one tick.
        let mut kept = Vec::with_capacity(open.len());
        for change in open {
            if !self.close_moved_hold(&record, &change).await? {
                kept.push(change);
            }
        }
        // The change of a models' pack is asked for its answer after
        // everything else of the platform, and never holds it up.
        let (for_models, open): (Vec<_>, Vec<_>) = kept
            .into_iter()
            .partition(|c| self.of_models(&c.change.branch));
        // Nor does one of a service.
        let (for_services, open): (Vec<_>, Vec<_>) = open
            .into_iter()
            .partition(|c| self.of_services(&c.change.branch));
        *look = self.look(&record, &head, &for_models);
        if let Some(change) = open.first() {
            // A step that restarts the pool's workers merges only while
            // every team's session driver leads. Its pull request stays
            // open meanwhile. Inside a change under way nothing else of the
            // platform moves; before a change starts, its ways out do.
            if let MergeHold::Held { status, under_way } = self.held_merge(&record, change).await? {
                if under_way {
                    return Ok(status);
                }
                return self.ways_out_beside(&record, &open[1..], status).await;
            }
            // A change that lets an agent's callers in merges only on main
            // as it is: one that main moved past is closed, and opened
            // again from main if the record still leads to it. A switch to
            // a new version whose agent has scenarios merges only once main
            // holds a verdict of them that keeps that version: one opened
            // before, such as by a keeper of an earlier release, or before
            // the agent had scenarios, is closed, and the version is proven
            // first.
            if self.let_in_behind(change).await? || self.switch_unproven(&record, change).await? {
                // Closed: this tick goes on as if it were not open.
            } else if let Some(again) = Box::pin(self.built_again(&record, &head, change)).await? {
                return Ok(again);
            } else if change.gate == Gate::Passed {
                let revision = self.host.merge(&change.change).await?;
                return Ok(Status::Merged {
                    change: change.change.number,
                    revision: revision.0,
                });
            } else if !self.host.behind(&change.head).await? {
                let waits = self.waiting(change.clone()).await;
                return Ok(self
                    .go_on_beside(
                        &record,
                        &head,
                        &open,
                        &for_models,
                        for_services,
                        waits,
                        look,
                    )
                    .await);
            } else if let Some(why) = self.door_waits_for_the_issuer(change) {
                // Its approvals are judged again as any waiting change's.
                self.waiting(change.clone()).await;
                return Ok(Status::AwaitingIssuer {
                    change: change.change.number,
                    title: change.title.clone(),
                    why,
                });
            } else {
                self.catch_up(Some(change.clone()));
            }
        }
        let platform = self.platform_of(&record);
        // A first build under way is one change: its steps are checked in
        // order, and it ends, done or undone whole, in one pull request.
        if let Some(build) = platform.build.clone() {
            return self.continue_build(&record, &head, &platform, &build).await;
        }
        // No build is under way, so what one's steps showed is of a build
        // that ended, or that main was moved back past: a build done again
        // from the start has its steps checked again.
        if let Ok(mut held) = self.build_checks.lock() {
            held.clear();
        }
        // While a decision holds a change back, no pull request of Tenir's
        // is open on the platform: the keeper still checks runs, proves and
        // tells, and changes no platform file.
        if let Some(component) = platform
            .components
            .iter()
            .filter(|c| !plan::is_for_models(c.pack.as_str()))
            .find(|c| c.change.is_some())
        {
            if !execute::held_back(&record, &self.cluster, component.name.as_str()) {
                return self
                    .continue_change(&record, &head, &platform, component)
                    .await;
            }
            // While ops decide about a failed step, the keeper keeps looking
            // at the session drivers, so that a driver mended meanwhile has
            // led for its minute when ops answer `retry`, as the decision
            // asks. A platform with no placed agent is asked nothing.
            let _ = self.drivers_seen(&platform).await;
            if let Some(stale) = self.catching_up() {
                return Ok(self.waiting(stale).await);
            }
            let held = Status::HeldBack {
                component: component.name.to_string(),
            };
            return self
                .beside(&record, &head, &platform, ax_changed, held)
                .await;
        }
        // On an empty cluster the plan is one build, never step by step.
        if let Some(status) = self
            .build_or_wait(&record, &head, &platform, ax_changed)
            .await?
        {
            return Ok(status);
        }
        // The settings that the workloads changed come before the changes of
        // components that are built on them.
        if let Some(status) = self.reconfigure(Part::Platform, &record, &platform).await? {
            return self.ways_out(&record, &platform, status).await;
        }
        self.say_recorded_declines(&record).await;
        let (next, held_by) = self.next_planned(Part::Platform, &record);
        match next {
            None => {
                // The record leads to no change of a component now. One that
                // main moved past is closed, unless Tenir's own move leads to
                // it; any other change of Tenir's waits for a person.
                if let Some(stale) = self.catching_up()
                    && !self.of_a_component(&stale)
                {
                    let waits = self.waiting(stale.clone()).await;
                    return Ok(self
                        .go_on_beside(
                            &record,
                            &head,
                            &open,
                            &for_models,
                            for_services,
                            waits,
                            look,
                        )
                        .await);
                }
                let instead = "It leads to no change of a component now.";
                if let Some(component) = held_by {
                    self.close_stale(instead).await?;
                    let held = Status::HeldBack { component };
                    return self
                        .beside(&record, &head, &platform, ax_changed, held)
                        .await;
                }
                if let Some(status) = self.move_self(&record, &platform).await? {
                    return Ok(status);
                }
                self.close_stale(instead).await?;
                // What only models need moves here. A tick that changed the
                // record for it ends, as after any change. What waits, for
                // the gate, for ops or for the cluster, holds nothing else
                // up: the tick goes on, and says it at its end.
                // On the heap, since the tick holds enough already.
                let models = self.models_part(&record, &head, &platform, for_models, &open);
                let models = Box::pin(models).await;
                *look = None;
                if let Some(status) = models.as_ref().filter(|s| for_models::acted(s)) {
                    return Ok(status.clone());
                }
                let services = self
                    .services_part(&record, &head, &platform, for_services, &open)
                    .await;
                if let Some(status) = services.as_ref().filter(|s| for_models::acted(s)) {
                    return Ok(status.clone());
                }
                // A declared agent's draft version is placed for its trial,
                // or taken off once it is done, before anything is placed.
                if self.trials.is_some()
                    && let Some(status) = self.trial_changes(&record, &platform).await?
                {
                    return Ok(status);
                }
                // An accepted agent placed to be tried before it serves is
                // tried, let in, or taken off.
                let mut serving_found = serving_trial::Found::default();
                if let Some(trials) = &self.trials
                    && let Some(status) = self
                        .serving_trials(&record, &platform, trials.as_ref(), &mut serving_found)
                        .await?
                {
                    return Ok(status);
                }
                // An earlier version of an agent that no session is on goes.
                let mut versions_said = BTreeMap::new();
                let mut versions_kept = BTreeMap::new();
                if let Some(status) = self
                    .drop_versions(
                        &record,
                        &platform,
                        &mut versions_said,
                        &mut versions_kept,
                        &mut serving_found.waits,
                    )
                    .await?
                {
                    return Ok(status);
                }
                serving_found.said.extend(versions_said);
                self.say_held_beside(&record, &platform).await;
                // A placed agent's proof that runs or waits keeps the
                // keeper from idling, and lets the steps after this one go on.
                let mut agent_going: Option<Status> = None;
                let placing = match &self.trials {
                    Some(trials) => {
                        let plan =
                            plan::plan(&record, &self.cluster, &self.packs, &self.inputs_now());
                        let pending = materialise::pending(&record, &self.cluster, &plan);
                        let mut said = BTreeMap::new();
                        let placing = materialise::materialise(
                            &self.host,
                            trials.as_ref(),
                            &record,
                            &self.cluster,
                            &platform,
                            &self.packs,
                            &self.branch_prefix,
                            &self.closed,
                            &pending,
                            &mut said,
                        )
                        .await?;
                        // An accepted agent held behind its trial's draft
                        // version names the closed change that keeps it.
                        for (w, why) in said.iter_mut() {
                            if why == materialise::TRIAL_WAITS
                                && let Some(words) = self.end_closed_words(w)
                            {
                                *why = words;
                            }
                        }
                        self.name_pull_waits(&record, &platform, &mut said).await;
                        // A placed agent is placed once the door serves
                        // it: until then the keeper is not idle.
                        let serving = self.served(&record, &platform, &mut said).await;
                        // What an agent tried before it serves is at says
                        // more than that the door serves it.
                        said.extend(std::mem::take(&mut serving_found.said));
                        // Why an agent keeps an earlier version comes after
                        // what else its status says.
                        for (w, kept) in std::mem::take(&mut versions_kept) {
                            said.entry(w)
                                .and_modify(|s: &mut String| *s = format!("{s}; {kept}"))
                                .or_insert(kept);
                        }
                        let serving = serving.or(serving_found.waits.take());
                        // A placed agent is proven once the door serves it,
                        // when no placement went out in this tick.
                        let mut proof_change = None;
                        if placing
                            .as_ref()
                            .is_none_or(|s| matches!(s, Status::Materialising { .. }))
                        {
                            proof_change = self
                                .agent_proofs(
                                    &record,
                                    &platform,
                                    trials.as_ref(),
                                    &mut said,
                                    &mut agent_going,
                                )
                                .await?;
                        }
                        if let Ok(mut agents) = self.agents_said.lock() {
                            *agents = said;
                        }
                        self.name_waits();
                        // A placement that waits for the door is no change:
                        // the proof's change goes before it.
                        proof_change.or(placing).or(serving)
                    }
                    None => None,
                };
                self.name_closed_placements(&record);
                // Proofs go on while an image is being wrapped or cannot be.
                if let Some(status) = &placing
                    && !matches!(status, Status::Materialising { .. })
                {
                    return Ok(placing.unwrap_or(Status::Idle { revision: head.0 }));
                }
                let held = self.tasks_wait_for_models(&record, &platform).await?;
                if let Some(scenarios) = &self.scenarios
                    && checks::scenario::pending(&record, &self.cluster, &platform, &held)
                {
                    // A scenario runs against what the record placed, so the
                    // engine applies it first: `system/` and `apps/`.
                    for app in [&self.app, &self.apps] {
                        let applied = self
                            .gitops
                            .applied(app, &head.0)
                            .await
                            .map_err(|e| Error::Engine(e.to_string()))?;
                        if !(applied.synced && applied.healthy) {
                            return Ok(Status::Applying {
                                revision: head.0.clone(),
                                why: applied.message.unwrap_or_else(|| {
                                    format!(
                                        "{} has not applied the placement yet, so its proof waits",
                                        app.name
                                    )
                                }),
                            });
                        }
                    }
                    // Agent Substrate takes up a gateway AX has just been
                    // given a moment later, and a run before that reaches
                    // nothing.
                    if ax_changed {
                        return Ok(Status::Applying {
                            revision: head.0.clone(),
                            why:
                                "AX's objects changed in this tick, so the proof waits for the next"
                                    .into(),
                        });
                    }
                    if let Some(status) = checks::scenario::prove(
                        &self.host,
                        scenarios,
                        &self.proofs,
                        &held,
                        &record,
                        &self.cluster,
                        &platform,
                        &self.branch_prefix,
                        &self.closed,
                    )
                    .await?
                    {
                        return Ok(status);
                    }
                }
                if let Some(status) = self.versions(&record, &platform).await? {
                    return Ok(status);
                }
                if let Some(status) = self.pause(&record, &platform).await? {
                    return Ok(status);
                }
                if let Some(status) = self.repair(&record, &platform, false).await? {
                    return Ok(status);
                }
                if let Some(status) = self.expire(&record, &platform).await? {
                    return Ok(status);
                }
                Ok(placing
                    .or(agent_going)
                    .or(self.reaches.waits())
                    .or(models)
                    .or(services)
                    .unwrap_or(Status::Idle { revision: head.0 }))
            }
            Some(planned) => {
                let copies = self.part(Part::Platform, &record).copies;
                let status = self.start(&record, &platform, &planned, &copies).await?;
                self.ways_out(&record, &platform, status).await
            }
        }
    }

    /// Opens the plan's first settings change: a pull request that changes
    /// an installed component's parameters in `platform.yaml`, with no
    /// change marker, and every file that renders from them. The gate judges
    /// each parameter by its own class, and Argo CD runs the changed Jobs
    /// again. A change of the pool that restarts or removes workers while
    /// the record has tasks goes as the pool's upgrade step does for them:
    /// its first pull request pauses the schedules, as a change of the pool
    /// under way, and `continue_change` waits for the runs before the new
    /// settings reach the cluster.
    ///
    /// One that a person closes without a merge is declined as a
    /// component's change is: the record takes its decline, and the plan
    /// waits on it while it still asks those values (`next_planned`). One
    /// whose base main moved is built again on main's head.
    async fn reconfigure(
        &self,
        part: Part,
        record: &Snapshot,
        platform: &Platform,
    ) -> Result<Option<Status>, Error> {
        let plan = self.part(part, record);
        let Some(settings) = plan.settings.first() else {
            return Ok(None);
        };
        // The pool's hook goes after the plan's removals.
        if !plan::goes_now(settings, &plan) {
            return Ok(None);
        }
        // Declined, left by ops after it failed, or waiting on their
        // answer: the plan waits on it, and says so (`next_planned`).
        if self.settings_held(record, settings) {
            return Ok(None);
        }
        // One pull request for each episode: the entry's id, which a
        // change of the same values once done again does not reuse.
        let id = execute::entry_id(record, &self.cluster, &settings.stem());
        let branch = if settings.pauses {
            self.step_branch(&id, plan::PAUSE_STEP)
        } else {
            format!("{}{id}", self.branch_prefix)
        };
        if let Branch::Closed(found) = self.closed.branch(&self.host, &branch).await? {
            return self
                .record_settings_declined(record, platform, &plan, settings, found)
                .await
                .map(Some);
        }
        // A change that restarts workers waits for every team's session
        // driver to lead, before its schedules are paused and before it
        // opens or merges.
        if settings.restarts
            && let Some(held) = self
                .drivers_wait(
                    record,
                    platform,
                    &format!("The change of {}'s settings", settings.component.name),
                    "",
                    Overdue::Told,
                )
                .await
        {
            return Ok(Some(held));
        }
        if settings.pauses {
            return self
                .pause_for(record, platform, settings, id, branch)
                .await
                .map(Some);
        }
        let mut next = platform.clone();
        for component in next
            .components
            .iter_mut()
            .filter(|c| c.name == settings.component.name)
        {
            *component = settings.component.clone();
        }
        let files = execute::platform_files(record, &self.cluster, &self.packs, &next)
            .map_err(Error::Change)?;
        let title = format!(
            "Change {}'s settings on {}",
            settings.component.name, self.cluster
        );
        let change = tenir_githost::NewChange {
            branch: branch.clone(),
            title: title.clone(),
            body: settings_body(settings, !platform.agents.is_empty()),
            files,
        };
        match self.closed.branch(&self.host, &branch).await? {
            Branch::Open(found) if self.may_merge(record, &found) => {
                let revision = self.host.merge(&found.change).await?;
                return Ok(Some(Status::Merged {
                    change: found.change.number,
                    revision: revision.0,
                }));
            }
            Branch::Open(found) if self.rebuilds(&found) => {
                self.host
                    .rebuild_change(&found.change, &found.head, change)
                    .await?;
                self.say_approvals_went(&found).await;
                return Ok(Some(Status::Rebuilt {
                    change: found.change.number,
                    title,
                }));
            }
            Branch::Open(found) => return Ok(Some(self.waiting(found).await)),
            Branch::Closed(found) => {
                return Ok(Some(Status::declined(found.title, found.change.number)));
            }
            Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
        }
        // Main moved past another change of Tenir's: one of a component's,
        // a settings change's too, is closed for this one; any other waits
        // for a person.
        if let Some(stale) = self.catching_up() {
            if !self.of_a_component(&stale) {
                return Ok(Some(self.waiting(stale).await));
            }
            self.close_stale(&format!("It leads to \"{title}\" now."))
                .await?;
        }
        let opened = branch::open(&self.host, change).await?;
        Ok(Some(Status::Opened {
            change: opened.number,
            title,
        }))
    }

    /// The first pull request of a settings change that pauses the
    /// schedules: the component under change at its pack's first upgrade
    /// step, at the version it is at, with its settings as they are and the
    /// schedules paused, and the change's changelog entry at its pause
    /// step. The gate judges it as that step of the pack.
    async fn pause_for(
        &self,
        record: &Snapshot,
        platform: &Platform,
        settings: &plan::Settings,
        id: Id,
        branch: String,
    ) -> Result<Status, Error> {
        let name = &settings.component.name;
        let Some(found) = platform.component(name.as_str()) else {
            return Err(Error::Change(format!("{name} is not on the platform")));
        };
        let pack = self
            .packs
            .get(found.pack.as_str())
            .ok_or_else(|| Error::Change(format!("this release carries no {} pack", found.pack)))?;
        let Some(step) = execute::phase_steps(pack, Phase::Upgrade, &found.version)
            .first()
            .copied()
        else {
            return Err(Error::Change(format!(
                "the {} pack has no upgrade step",
                pack.name
            )));
        };
        let pause = PlannedStep {
            id: plan::PAUSE_STEP.into(),
            class: step.class,
            undo: step.undo,
        };
        let entry =
            changelog::settings_opened(settings, &record.charters[&self.cluster], &pause, now());
        let mut next = platform.clone();
        if let Some(slot) = next.components.iter_mut().find(|c| &c.name == name) {
            slot.change = Some(InChange {
                // At the version it is at, which only a settings change's
                // marker may name as its target.
                phase: Phase::Upgrade,
                target: Some(found.version.clone()),
                step: step.id.clone(),
                entry: id.clone(),
                paused: true,
                wrapped: BTreeMap::new(),
                switched: false,
                from: Some(self.host.head().await?.0),
                rerun: false,
            });
        }
        let title = format!("{}: the {} step", entry.summary, plan::PAUSE_STEP);
        let body = format!(
            "{}\n\nThis pull request pauses every task's schedule and changes nothing else: the change is under way on `{name}`, at its {} step, which the gate judges. Once it is applied, Tenir waits for the runs in flight to end, and opens the pull request that brings the new settings. The schedules go on only once every worker is the new one. If ops close that pull request, Tenir lifts the pause and records the decline; if the wait or the roll fails, the decision for ops says that the schedules are paused, and since when.",
            settings_body(settings, !platform.agents.is_empty()),
            step.id
        );
        self.open(
            record,
            Transition {
                platform: next,
                entry: (id, entry),
                closes: None,
                decision: None,
                branch,
                title,
                body,
            },
        )
        .await
    }

    /// Whether the plan waits on `settings` rather than open it: ops
    /// declined it, or a failed pause of it waits on their answer, or they
    /// answered `leave` about these values. A `leave` holds the values ops
    /// left, not every later settings change of the component: when the
    /// record asks other values, the plan asks again.
    fn settings_held(&self, record: &Snapshot, settings: &plan::Settings) -> bool {
        let name = settings.component.name.as_str();
        let stem = settings.stem();
        execute::declined(record, &self.cluster, &stem)
            || execute::held_back(record, &self.cluster, name)
            || execute::left_settings(record, &self.cluster, &stem).is_some()
    }

    /// Records a settings change that a person closed without a merge, as
    /// a component's change is: a pull request of its own that holds only
    /// its changelog entry, declined. The status says what waits on it.
    async fn record_settings_declined(
        &self,
        record: &Snapshot,
        platform: &Platform,
        plan: &plan::Plan,
        settings: &plan::Settings,
        closed: ChangeStatus,
    ) -> Result<Status, Error> {
        let id = execute::entry_id(record, &self.cluster, &settings.stem());
        let first = PlannedStep {
            id: if settings.pauses {
                plan::PAUSE_STEP.into()
            } else {
                "settings".into()
            },
            class: settings.class(),
            undo: settings.undo(),
        };
        let entry =
            changelog::settings_opened(settings, &record.charters[&self.cluster], &first, now());
        let holds = plan::held_words(settings, &plan.components);
        let status = self
            .record_decline(record, platform, (id, entry), None, &first.id, closed)
            .await?;
        Ok(match status {
            Status::Declined {
                title,
                change,
                way_back,
            } => Status::Declined {
                title,
                change,
                way_back: format!("{holds} {way_back}"),
            },
            other => other,
        })
    }

    /// The changes of `part` that the plan holds now.
    fn part(&self, part: Part, record: &Snapshot) -> plan::Plan {
        plan::part(part, record, &self.cluster, &self.packs, &self.inputs_now())
    }

    /// The plan's next change of a component of `part`, and when there is
    /// none, the component that holds one back. A component is built on what it
    /// needs, which the plan puts first: one still to install that waits
    /// for ops holds back what needs it.
    ///
    /// What only models need waits for the rest of the platform, which is
    /// what it is built on. The rest never waits for it.
    fn next_planned(&self, part: Part, record: &Snapshot) -> (Option<Planned>, Option<String>) {
        let plan = self.part(part, record);
        // A settings change that ops declined, and that the plan still asks,
        // holds every other change of the plan: the components are built on
        // those settings, and a removal waits for the grant it would leave
        // behind. The status says so (`say_recorded_declines`). One that is
        // still to open, or that waits on ops' answer to its failed pause,
        // comes first too: no change of a component opens before it, not
        // even with the end of the change before (`start_after`).
        if plan.settings.iter().any(|s| {
            let stem = s.stem();
            execute::declined(record, &self.cluster, &stem)
                || execute::left_settings(record, &self.cluster, &stem).is_some()
        }) {
            return (None, None);
        }
        if let Some(first) = plan.settings.iter().find(|s| plan::goes_now(s, &plan)) {
            let name = first.component.name.as_str();
            let held = execute::held_back(record, &self.cluster, name);
            return (None, held.then(|| name.to_owned()));
        }
        let waits = |p: &Planned| {
            execute::held_back(record, &self.cluster, p.component.name.as_str())
                || execute::left(
                    record,
                    &self.cluster,
                    p.component.name.as_str(),
                    &p.component.version,
                )
                || execute::declined(record, &self.cluster, &execute::stem(p))
                || self.out_of_turn(record, p)
        };
        let mut held_by = None;
        let next = plan
            .components
            .iter()
            .find(|p| {
                if waits(p) {
                    return false;
                }
                if let Some(need) = plan.components.iter().find(|m| {
                    m.phase == Phase::Install
                        && m.component.name != p.component.name
                        && self.needs(p, m)
                }) {
                    held_by.get_or_insert_with(|| need.component.name.to_string());
                    return false;
                }
                true
            })
            .cloned();
        (next, held_by)
    }

    /// Whether `planned` waits for another component of this release. The
    /// packs of one release are tested together, so a component does not move
    /// to its version on one that is still at another, as one the charter pins
    /// or ops left where it is; nor does one move without those that roll with
    /// it.
    fn out_of_turn(&self, record: &Snapshot, planned: &Planned) -> bool {
        if planned.phase == Phase::Remove {
            return false;
        }
        let pack = planned.component.pack.as_str();
        let behind = |need: &Name| {
            let pinned = self.packs.get(need.as_str()).map(|p| p.pin.version());
            record
                .platforms
                .get(&self.cluster)
                .into_iter()
                .flat_map(|p| p.components.iter())
                .any(|c| &c.pack == need && pinned.is_some_and(|pinned| c.version != pinned))
        };
        self.packs
            .get(pack)
            .is_some_and(|p| p.pin.needs.keys().any(behind))
            || (planned.phase == Phase::Upgrade
                && plan::rolling_with(record, &self.cluster, &self.packs, &self.inputs_now(), pack)
                    .is_err())
    }

    /// Whether `component` is built on `other`: on Argo CD, whose
    /// applications bring every other component's objects to the cluster,
    /// and on what its pack's pin needs. Of what models run on, on what it
    /// comes after too: a door without KServe serves no model.
    fn needs(&self, component: &Planned, other: &Planned) -> bool {
        let (pack, needed) = (
            component.component.pack.as_str(),
            other.component.pack.as_str(),
        );
        (needed == "argo-cd" && pack != "argo-cd")
            || self.packs.get(pack).is_some_and(|p| {
                p.pin.needs.keys().any(|n| n.as_str() == needed)
                    || (plan::is_for_models(pack) && p.after.iter().any(|n| n.as_str() == needed))
            })
    }

    /// What the keeper does while a decision holds the platform back, as
    /// `waiting` says: proofs, which bring only a changelog entry, and the
    /// repairs and decisions that touch no platform file. Else, `waiting`.
    async fn beside(
        &self,
        record: &Snapshot,
        head: &Revision,
        platform: &Platform,
        ax_changed: bool,
        waiting: Status,
    ) -> Result<Status, Error> {
        let held = self.tasks_wait_for_models(record, platform).await?;
        if let Some(scenarios) = &self.scenarios
            && !ax_changed
            && checks::scenario::pending(record, &self.cluster, platform, &held)
        {
            let mut applied_all = true;
            for app in [&self.app, &self.apps] {
                let applied = self
                    .gitops
                    .applied(app, &head.0)
                    .await
                    .map_err(|e| Error::Engine(e.to_string()))?;
                applied_all &= applied.synced && applied.healthy;
            }
            if applied_all
                && let Some(status) = checks::scenario::prove(
                    &self.host,
                    scenarios,
                    &self.proofs,
                    &held,
                    record,
                    &self.cluster,
                    platform,
                    &self.branch_prefix,
                    &self.closed,
                )
                .await?
            {
                return Ok(status);
            }
        }
        if let Some(status) = self.repair(record, platform, true).await? {
            return Ok(status);
        }
        Ok(waiting)
    }

    /// When the keeper carries Tenir and a newer release is out, the move to
    /// it, unless the charter pins Tenir or ops declined that move.
    async fn move_self(
        &self,
        record: &Snapshot,
        platform: &Platform,
    ) -> Result<Option<Status>, Error> {
        let Some(releases) = &self.releases else {
            return Ok(None);
        };
        if !self.inputs.also.iter().any(|name| name == "tenir") {
            return Ok(None);
        }
        let pinned = record
            .charters
            .get(&self.cluster)
            .is_some_and(|charter| charter.pins.iter().any(|p| p.component.as_str() == "tenir"));
        // An open decision about Tenir, such as a move that failed, holds the
        // next one back until ops answer it.
        if pinned || execute::held_back(record, &self.cluster, "tenir") {
            return Ok(None);
        }
        let listed = match releases.list().await {
            Ok(listed) => listed,
            Err(why) => {
                eprintln!("tenir keeper: the releases cannot be read: {why}");
                return Ok(None);
            }
        };
        let Some(release) = self_update::newer(&self_update::this_release(&self.packs), &listed)
        else {
            return Ok(None);
        };
        let Some(planned) = self_update::planned(platform, &self.packs, release) else {
            return Ok(None);
        };
        if execute::declined(record, &self.cluster, &execute::stem(&planned)) {
            return Ok(None);
        }
        // The release's image is in the registry, where it was listed, and
        // the `tenir` pack pins no other: the new keeper looks for the images
        // of what it moves next.
        self.start(record, platform, &planned, &[]).await.map(Some)
    }

    /// What the status says of a change with this stem whose decline the
    /// record holds: `first` is its first step, for a change of a component,
    /// and none for a first build. The host is asked once for its pull
    /// request.
    async fn recorded_decline(
        &self,
        record: &Snapshot,
        stem: &str,
        first: Option<&str>,
        title: &str,
        holds: Option<&str>,
    ) -> branch::ClosedLine {
        let id = execute::declined_as(record, &self.cluster, stem)
            .map_or_else(|| stem.to_owned(), ToString::to_string);
        let name = match first {
            Some(first) => format!("{}{id}-{first}", self.branch_prefix),
            None => format!("{}{id}", self.branch_prefix),
        };
        let known = self
            .declines
            .lock()
            .ok()
            .and_then(|known| known.get(&name).copied());
        let number = match known {
            Some(number) => number,
            None => match self.host.find_change(&name).await {
                Ok(found) => {
                    let number = found.map(|f| f.change.number);
                    if let Ok(mut known) = self.declines.lock() {
                        known.insert(name, number);
                    }
                    number
                }
                Err(_) => None,
            },
        };
        let line = branch::ClosedLine {
            number,
            title: title.to_owned(),
            way_back: {
                let way_back = branch::way_back_from_record(
                    &format!("changelog/{}/{id}.yaml", self.cluster),
                    number,
                );
                match holds {
                    Some(holds) => format!("{holds} {way_back}"),
                    None => way_back,
                }
            },
            workload: None,
        };
        self.closed.say(line.clone());
        line
    }

    /// Says in the status which changes of the plan the record holds as
    /// declined.
    async fn say_recorded_declines(&self, record: &Snapshot) {
        let plan = plan::plan(record, &self.cluster, &self.packs, &self.inputs_now());
        for planned in &plan.components {
            let stem = execute::stem(planned);
            if let Some(first) = planned.steps.first()
                && execute::declined(record, &self.cluster, &stem)
            {
                let title = format!(
                    "{} {}: the {} step",
                    planned.component.name, planned.component.version, first.id
                );
                self.recorded_decline(record, &stem, Some(&first.id), &title, None)
                    .await;
            }
        }
        // A declined settings change's pull request is on its entry's
        // branch, or on the branch of the step that ops closed: its pause,
        // or the one that brings its settings after the pause.
        for settings in &plan.settings {
            let stem = settings.stem();
            if let Some(id) = execute::declined_as(record, &self.cluster, &stem) {
                let step = record
                    .changelog
                    .get(&(self.cluster.clone(), id.clone()))
                    .and_then(|e| {
                        e.steps
                            .iter()
                            .rev()
                            .find(|s| s.result == Some(StepResult::Declined))
                    })
                    .map(|s| s.id.to_string())
                    .filter(|s| s != "settings");
                let title = format!(
                    "Change {}'s settings on {}",
                    settings.component.name, self.cluster
                );
                let holds = plan::held_words(settings, &plan.components);
                self.recorded_decline(record, &stem, step.as_deref(), &title, Some(&holds))
                    .await;
            } else if let Some(id) = execute::left_settings(record, &self.cluster, &stem) {
                self.closed.say(left_line(
                    record,
                    &self.cluster,
                    settings,
                    id,
                    &plan::held_words(settings, &plan.components),
                ));
            }
        }
    }

    /// Sets the change of Tenir's that main moved past, which this tick
    /// builds again, or clears it.
    fn catch_up(&self, change: Option<ChangeStatus>) {
        if let Ok(mut catching_up) = self.catching_up.lock() {
            *catching_up = change;
        }
    }

    /// The change of Tenir's that main moved past, which this tick builds
    /// again on main's head, if any.
    fn catching_up(&self) -> Option<ChangeStatus> {
        self.catching_up.lock().ok().and_then(|c| c.clone())
    }

    /// Whether `found` is the change that this tick builds again.
    fn rebuilds(&self, found: &ChangeStatus) -> bool {
        self.catching_up()
            .is_some_and(|c| c.change.number == found.change.number)
    }

    /// Whether `change` is one of a component's: a step, its end or undo,
    /// an adoption, or the record of a decline. Their branches are named
    /// after the change's changelog entry.
    fn of_a_component(&self, change: &ChangeStatus) -> bool {
        change
            .change
            .branch
            .strip_prefix(&self.branch_prefix)
            .is_some_and(execute::of_a_component)
    }

    /// The open pull requests, read from the host once a tick: a tick
    /// forgets them as it starts, and once it closes one.
    async fn open_now(&self) -> Result<Vec<ChangeStatus>, Error> {
        if let Some(open) = self.open_read.lock().ok().and_then(|read| read.clone()) {
            return Ok(open);
        }
        let open = self.host.all_open_changes().await?;
        self.declared.keep_heads(&open);
        if let Ok(mut read) = self.open_read.lock() {
            *read = Some(open.clone());
        }
        Ok(open)
    }

    /// Names, on each workload whose placement a person closed, that pull
    /// request: the workload waits on them, as the closed list says.
    fn name_closed_placements(&self, record: &Snapshot) {
        let placements: Vec<state::Placement> = self
            .closed
            .lines()
            .into_iter()
            .filter_map(|line| {
                Some(state::Placement {
                    workload: line.workload?,
                    change: line.number?,
                    closed: true,
                })
            })
            .collect();
        if placements.is_empty() {
            return;
        }
        if let Ok(mut views) = self.views.lock()
            && let Some(views) = views.as_mut()
        {
            state::name_placements(&mut views.workloads, record, &self.cluster, &placements);
        }
    }

    fn forget_open(&self) {
        if let Ok(mut read) = self.open_read.lock() {
            *read = None;
        }
    }

    /// Closes the change of a component's that main moved past, if any:
    /// the record no longer leads to it, and `instead` says what it leads
    /// to now. Tenir says why on it before it closes it. Nobody declined
    /// the change, so the record holds no decline, and its branch is free
    /// when the record leads to it again.
    async fn close_stale(&self, instead: &str) -> Result<(), Error> {
        let Some(stale) = self.catching_up() else {
            return Ok(());
        };
        let why = format!(
            "{}: main moved past it, and the record no longer leads to it. {instead}\n\nNobody declined it, so the record holds no decline, and Tenir opens it again when the record leads to it again.",
            branch::CLOSED_BY_TENIR
        );
        self.host.comment(&stale.change, &why).await?;
        self.host.close_change(&stale.change).await?;
        self.forget_open();
        self.catch_up(None);
        Ok(())
    }

    async fn open(&self, record: &Snapshot, t: Transition) -> Result<Status, Error> {
        let change =
            execute::new_change(record, &self.cluster, &self.packs, &t).map_err(Error::Change)?;
        self.open_built(record, t, change).await
    }

    async fn open_built(
        &self,
        record: &Snapshot,
        t: Transition,
        change: tenir_githost::NewChange,
    ) -> Result<Status, Error> {
        // A step, an end or an undo under way waits for its gate, and one a
        // person closed without a merge stays closed.
        match self.closed.branch(&self.host, &change.branch).await? {
            Branch::Open(found) => {
                if self.may_merge(record, &found) {
                    let revision = self.host.merge(&found.change).await?;
                    return Ok(Status::Merged {
                        change: found.change.number,
                        revision: revision.0,
                    });
                }
                if self.rebuilds(&found) {
                    self.host
                        .rebuild_change(&found.change, &found.head, change)
                        .await?;
                    self.say_approvals_went(&found).await;
                    return Ok(Status::Rebuilt {
                        change: found.change.number,
                        title: t.title,
                    });
                }
                return Ok(self.waiting(found).await);
            }
            Branch::Closed(found) => return Ok(Status::declined(found.title, found.change.number)),
            Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
        }
        // The record leads to another change than the one main moved past.
        // One of a component's is closed for it; any other waits for a
        // person to close it.
        if let Some(stale) = self.catching_up() {
            if !self.of_a_component(&stale) {
                return Ok(self.waiting(stale).await);
            }
            self.close_stale(&format!("It leads to \"{}\" now.", t.title))
                .await?;
        }
        let opened = branch::open(&self.host, change).await?;
        if let (Some((_, decision)), Some(notifier)) = (&t.decision, &self.notifier) {
            let link = notifier.change(opened.number);
            let line = format!("A decision for {}: {}", decision.owner, decision.question);
            self.tell(record, &decision.owner, &line, link).await;
        }
        Ok(Status::Opened {
            change: opened.number,
            title: t.title,
        })
    }

    async fn start(
        &self,
        record: &Snapshot,
        platform: &Platform,
        planned: &Planned,
        copies: &[tenir_packs::mirror::Copy],
    ) -> Result<Status, Error> {
        let Some(first) = planned.steps.first() else {
            return Ok(Status::Idle {
                revision: String::new(),
            });
        };
        let id = execute::entry_id(record, &self.cluster, &execute::stem(planned));
        let branch = self.step_branch(&id, &first.id);
        if let Branch::Closed(found) = self.closed.branch(&self.host, &branch).await? {
            return self
                .record_declined(record, platform, planned, first, id, found)
                .await;
        }
        if let Some(waiting) = self.awaiting_images(record, planned, copies).await {
            return Ok(waiting);
        }
        if planned.phase == Phase::Install
            && let Some(pack) = self.packs.get(planned.component.pack.as_str())
        {
            match self
                .checker
                .survey(&self.cluster, &planned.component, pack)
                .await
            {
                Found::Nothing => {}
                Found::Foreign { difference } => {
                    return Ok(Status::Foreign {
                        component: planned.component.name.to_string(),
                        difference,
                    });
                }
                Found::Adoptable { evidence } => {
                    return self.adopt(record, platform, planned, evidence).await;
                }
            }
        }
        // A change that restarts the pool's workers at any of its steps
        // asks the drivers before its first step opens: held here, nothing
        // of it has begun and nothing is paused, and the ways out move
        // (`ways_out`). The checks before its pause and its roll stay, for a
        // driver lost in the middle.
        if self.planned_restarts(planned)
            && let Some(held) = self
                .drivers_wait(record, platform, &planned_words(planned), "", Overdue::Told)
                .await
        {
            return Ok(held);
        }
        match self.router_wait(record, platform, planned).await? {
            RouterWait::Open => {}
            RouterWait::Waits(waiting) => return Ok(waiting),
            RouterWait::Late { checks, since } => {
                return self
                    .router_failed(record, platform, planned, checks, since)
                    .await;
            }
        }
        self.open_first(record, platform, planned, None).await
    }

    /// Whether the planned change restarts the pool's workers at one of its
    /// steps: an upgrade of the worker pool, or a change whose steps roll
    /// the pools, as Agent Substrate's upgrade does after steps that come
    /// before its pause. The drivers are asked before such a change starts
    /// at all, so that a hold comes with nothing begun and nothing paused.
    fn planned_restarts(&self, planned: &Planned) -> bool {
        if planned.phase == Phase::Upgrade
            && planned.component.pack.as_str() == tenir_packs::index::WORKER_POOL
        {
            return true;
        }
        self.packs
            .get(planned.component.pack.as_str())
            .is_some_and(|pack| {
                execute::phase_steps(pack, planned.phase, &planned.component.version)
                    .iter()
                    .any(|s| s.action == Some(Action::RollPools))
            })
    }

    /// The step, in words, that the merge of `found`, an open pull request
    /// of Tenir's, starts and that restarts the pool's workers, with the
    /// change it is a step of when that change is under way, with the step
    /// that fails once its wait is overdue, and whether that change's
    /// schedules are paused. The same pull
    /// requests whose opening waits for the drivers: the step of a change
    /// under way that rolls the pools or pauses the schedules for a later
    /// step that does, the step of a paused settings change that brings its
    /// settings, and the first pull request of a settings change that
    /// restarts workers or of a change that `planned_restarts`.
    fn restarts_on_merge(
        &self,
        record: &Snapshot,
        platform: &Platform,
        found: &ChangeStatus,
    ) -> Option<Restarts> {
        let branch = found.change.branch.as_str();
        // A repair that reverts a change of the pool renders its workers as
        // they were.
        if branch.starts_with(&format!("{}repair/", self.branch_prefix)) {
            let pools = self.pool_files(platform);
            return found
                .paths
                .iter()
                .any(|p| pools.contains(p))
                .then(|| Restarts {
                    step: format!("The repair \"{}\"", found.title),
                    under_way: None,
                    paused: false,
                    merge: Merge::Restarts,
                });
        }
        let under_way: Vec<&Component> = platform
            .components
            .iter()
            .filter(|c| c.change.is_some() && !plan::is_for_models(c.pack.as_str()))
            .collect();
        for component in &under_way {
            let change = component.change.as_ref().expect("a change under way");
            if self.pausing(record, change) {
                if branch == self.step_branch(&change.entry, change.step.as_str()) {
                    // Its pause step fails, whose undo lifts the pause.
                    return Some(Restarts {
                        step: format!(
                            "The {} step of {}'s settings change",
                            change.step, component.name
                        ),
                        under_way: Some((
                            change.clone(),
                            Some(format!(
                                "the {} step of {}'s settings change",
                                plan::PAUSE_STEP,
                                component.name
                            )),
                        )),
                        paused: true,
                        merge: Merge::Restarts,
                    });
                }
                continue;
            }
            let Some(pack) = self.packs.get(component.pack.as_str()) else {
                continue;
            };
            let steps = execute::phase_steps(pack, change.phase, &component.version);
            let Some(at) = steps.iter().position(|s| s.id == change.step) else {
                continue;
            };
            // A try of the step the change is at, which ops asked for with
            // `retry`, of a step that pauses for a roll or rolls: its pull
            // requests are on branches of their own.
            if opens_a_roll(&steps, at) && self.try_of(change, branch) {
                return Some(Restarts {
                    step: format!(
                        "The try of the {} step of {} that ops asked for",
                        change.step, component.name
                    ),
                    under_way: Some((change.clone(), None)),
                    paused: change.paused,
                    merge: if steps[at].action == Some(Action::RollPools) {
                        Merge::Restarts
                    } else {
                        Merge::PausesUpgrade
                    },
                });
            }
            if let Some(following) = steps.get(at + 1)
                && opens_a_roll(&steps, at + 1)
                && branch == self.step_branch(&change.entry, following.id.as_str())
            {
                // The step before it fails, the one the change is at.
                let fails = format!("the {} step of {}", change.step, component.name);
                return Some(Restarts {
                    step: format!("The {} step of {}", following.id, component.name),
                    under_way: Some((change.clone(), Some(fails))),
                    paused: change.paused,
                    merge: if following.action == Some(Action::RollPools) {
                        Merge::Restarts
                    } else {
                        Merge::PausesUpgrade
                    },
                });
            }
        }
        if !under_way.is_empty() {
            return None;
        }
        let plan = self.part(Part::Platform, record);
        if let Some(settings) = plan.settings.first()
            && settings.restarts
        {
            let id = execute::entry_id(record, &self.cluster, &settings.stem());
            let opens = if settings.pauses {
                self.step_branch(&id, plan::PAUSE_STEP)
            } else {
                format!("{}{id}", self.branch_prefix)
            };
            if branch == opens {
                return Some(Restarts {
                    step: format!("The change of {}'s settings", settings.component.name),
                    under_way: None,
                    paused: false,
                    merge: if settings.pauses {
                        Merge::PausesSettings
                    } else {
                        Merge::Restarts
                    },
                });
            }
        }
        if let (Some(planned), _) = self.next_planned(Part::Platform, record)
            && self.planned_restarts(&planned)
            && let Some(first) = planned.steps.first()
        {
            let id = execute::entry_id(record, &self.cluster, &execute::stem(&planned));
            if branch == self.step_branch(&id, &first.id) {
                return Some(Restarts {
                    step: planned_words(&planned),
                    under_way: None,
                    paused: false,
                    merge: self.first_merge(&planned, &first.id),
                });
            }
        }
        None
    }

    /// What the merge of `first`, the first step of the planned change
    /// `planned` that restarts the pool's workers, does: the pool's own
    /// upgrade restarts them at once; another change's first step only
    /// starts it, unless it is the one that pauses or rolls.
    fn first_merge(&self, planned: &Planned, first: &str) -> Merge {
        if planned.component.pack.as_str() == tenir_packs::index::WORKER_POOL {
            return Merge::Restarts;
        }
        let action = self
            .packs
            .get(planned.component.pack.as_str())
            .and_then(|pack| {
                execute::phase_steps(pack, planned.phase, &planned.component.version)
                    .iter()
                    .find(|s| s.id.as_str() == first)
                    .and_then(|s| s.action)
            });
        match action {
            Some(Action::RollPools) => Merge::Restarts,
            Some(Action::PauseRuns) => Merge::PausesUpgrade,
            _ => Merge::Starts,
        }
    }

    /// The worker pools' files that hold the workers' template and their
    /// count, one for each worker pool on `platform`: a change of one of
    /// them restarts or removes workers.
    fn pool_files(&self, platform: &Platform) -> Vec<String> {
        platform
            .components
            .iter()
            .filter(|c| c.pack.as_str() == tenir_packs::index::WORKER_POOL)
            .map(|c| {
                format!(
                    "platform/{}/system/{}/workerpool.yaml",
                    self.cluster, c.name
                )
            })
            .collect()
    }

    /// Whether `files`, the platform's files as a change would write them,
    /// change a worker pool's workers from what `platform` renders now.
    fn pool_changes(
        &self,
        record: &Snapshot,
        platform: &Platform,
        files: &tenir_githost::Files,
    ) -> bool {
        let Ok(now) = execute::platform_files(record, &self.cluster, &self.packs, platform) else {
            return true;
        };
        self.pool_files(platform)
            .iter()
            .any(|path| files.get(path) != now.get(path))
    }

    /// Holds the merge of `found`, an open pull request of Tenir's whose
    /// merge would restart the pool's workers (`restarts_on_merge`), while
    /// a team's session driver does not lead. The pull request stays open,
    /// whoever approved it, and keeps its approval: Tenir says once on it
    /// why its merge waits, and merges it once every team's driver leads.
    async fn held_merge(
        &self,
        record: &Snapshot,
        found: &ChangeStatus,
    ) -> Result<MergeHold, Error> {
        let Some(platform) = record.platforms.get(&self.cluster) else {
            return Ok(MergeHold::Free);
        };
        if platform.agents.is_empty() {
            return Ok(MergeHold::Free);
        }
        let Some(Restarts {
            step,
            under_way: change,
            paused,
            merge,
        }) = self.restarts_on_merge(record, platform, found)
        else {
            return Ok(MergeHold::Free);
        };
        let extra = match (&change, paused) {
            (Some((change, _)), true) => self.paused_words(record, change).await,
            // A try ops asked for says, as its wait before it opens does,
            // that nothing is paused.
            (Some((_, None)), false) => "Nothing is paused.".to_owned(),
            _ => String::new(),
        };
        let under_way = change.is_some();
        let overdue = match &change {
            None => Overdue::Told,
            Some((_, Some(fails))) => Overdue::Fails(fails),
            Some((_, None)) => Overdue::Retried,
        };
        let Some(held) = self
            .drivers_wait(record, platform, &step, &extra, overdue)
            .await
        else {
            return Ok(MergeHold::Free);
        };
        let (why, since, late) = match &held {
            Status::AwaitingDrivers {
                why, since, late, ..
            } => (why.clone(), since.clone(), *late),
            other => (format!("{other:?}"), String::new(), false),
        };
        // Inside a change under way, an overdue wait fails the step: its
        // pull request is closed, as one the record no longer leads to, so
        // that the step fails at the next tick and its branch is free.
        if matches!(overdue, Overdue::Fails(_)) && late {
            let body = format!(
                "{}: {}, and a team's session driver has not led for over {}m inside a change under way. {why}\n\nNobody declined it, so the record holds no decline.",
                branch::CLOSED_BY_TENIR,
                merge.does(),
                self.drivers_within.as_secs() / 60
            );
            self.host.comment(&found.change, &body).await?;
            self.host.close_change(&found.change).await?;
            self.forget_open();
            self.catch_up(None);
            return Ok(MergeHold::Held {
                status: held,
                under_way,
            });
        }
        // Said once for each wait: a wait that ends and begins again has
        // another start, and is said again.
        let key = format!("Its merge waits for the drivers seen without a leader since {since}.");
        let said = self.host.comments(&found.change).await?;
        if !said
            .iter()
            .any(|c| c.author == found.author && c.body.contains(&key))
        {
            // What becomes of it is not the same inside a change under way,
            // which fails its step once the wait is overdue.
            let then = match overdue {
                Overdue::Fails(fails) => format!(
                    "This change is under way. The pull request stays open, and keeps its approval, while the wait lasts: Tenir merges it once every team's driver leads. If they do not lead within {}m, Tenir closes it, {fails} fails, and the decision for a failed step asks ops what to do.",
                    self.drivers_within.as_secs() / 60
                ),
                Overdue::Told => "The pull request stays open, and keeps its approval: Tenir merges it once every team's driver leads.".to_owned(),
                Overdue::Retried => "Ops answered retry to this step. The pull request stays open, and keeps its approval, whatever time passes: Tenir merges it once every team's driver has led for a minute.".to_owned(),
            };
            // Inside a change only a person's merge moves main.
            let moved = if under_way {
                HELD_MOVED_UNDER_WAY
            } else {
                HELD_MOVED
            };
            let body = format!(
                "{HELD_MERGE}: {}, and it must not be merged while a team's session driver does not lead. {key} {why}\n\n{then} {moved} {HELD_BY_HAND} {}",
                merge.does(),
                merge.by_hand()
            );
            self.host.comment(&found.change, &body).await?;
        }
        Ok(MergeHold::Held {
            status: held,
            under_way,
        })
    }

    /// For a step that restarts the pool's workers: every team that has a
    /// placed agent has a session driver with a replica that leads, or the
    /// step does not start. `None` when every one does, and on a platform
    /// with no placed agent, which asks the cluster nothing. Else the
    /// status names the teams whose driver does not lead and since when
    /// this keeper saw it, with what it read, and `extra` after it.
    ///
    /// What happens once the wait is overdue is `overdue`'s.
    async fn drivers_wait(
        &self,
        record: &Snapshot,
        platform: &Platform,
        step: &str,
        extra: &str,
        overdue: Overdue<'_>,
    ) -> Option<Status> {
        let down = self.drivers_seen(platform).await?;
        Some(
            self.drivers_status(record, &down, step, extra, overdue)
                .await,
        )
    }

    /// The teams with a placed agent whose session driver does not lead, as
    /// this keeper sees them now: `None` when every one leads, and on a
    /// platform with no placed agent, which asks the cluster nothing.
    async fn drivers_seen(&self, platform: &Platform) -> Option<DriversDown> {
        let teams: BTreeMap<String, Name> = platform
            .agents
            .iter()
            .map(|a| (a.workload.team.to_string(), a.workload.team.clone()))
            .collect();
        if teams.is_empty() {
            return None;
        }
        let teams: Vec<Name> = teams.into_values().collect();
        let down = self.checker.drivers_down(&teams).await;
        let at = self.drivers_now();
        let (earliest, names, said) = {
            // A lock that a panic poisoned still holds what was seen: the
            // step waits, never goes on for want of it.
            let mut seen = self
                .drivers_since
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            seen.retain(|team, _| teams.iter().any(|t| t.as_str() == team));
            for d in &down {
                let entry = seen.entry(d.team.to_string()).or_insert(DriverSeen {
                    since: at,
                    leads_since: None,
                });
                entry.leads_since = None;
            }
            // A team seen without a leader counts as leading again only once
            // its driver has led for `drivers_lead_for`: until then it still
            // holds the step, and its wait keeps the time it began.
            seen.retain(|team, s| {
                if down.iter().any(|d| d.team.as_str() == team) {
                    return true;
                }
                let leads = *s.leads_since.get_or_insert(at);
                !past(leads, self.drivers_lead_for, at)
            });
            if seen.is_empty() {
                return None;
            }
            let mut earliest = at;
            let mut said = Vec::new();
            for (team, s) in seen.iter() {
                if s.since.as_jiff() < earliest.as_jiff() {
                    earliest = s.since;
                }
                match (down.iter().find(|d| d.team.as_str() == team), s.leads_since) {
                    (Some(d), _) => said.push(format!("{team} since {}: {}", s.since, d.why)),
                    (None, Some(leads)) => said.push(format!(
                        "{team} since {}: its driver leads again since {leads}, and counts once it has led for {}s",
                        s.since,
                        self.drivers_lead_for.as_secs()
                    )),
                    (None, None) => {}
                }
            }
            (
                earliest,
                seen.keys().cloned().collect::<Vec<String>>(),
                said,
            )
        };
        let late = past(earliest, self.drivers_within, at);
        Some(DriversDown {
            names,
            since: earliest,
            said,
            late,
        })
    }

    /// What the status says of a wait for the drivers, `down`, at `step`,
    /// with `extra` after it: the words ops read are true for each case.
    /// Before a change starts, nothing of it has begun, its ways out move,
    /// and the wait has no end but the drivers leading: past its time, ops
    /// are told once. Inside a change under way nothing else of the platform
    /// moves, and past its time the step `fails` names fails: the step the
    /// change is at, before the one that waits.
    async fn drivers_status(
        &self,
        record: &Snapshot,
        down: &DriversDown,
        step: &str,
        extra: &str,
        overdue: Overdue<'_>,
    ) -> Status {
        let minutes = self.drivers_within.as_secs() / 60;
        let mut why = format!(
            "{step} waits: the session driver of {} does not lead ({}). The step does not start until every team's driver does, so that no session loses what it wrote since its last save.",
            down.names.join(", "),
            down.said.join("; ")
        );
        if let Overdue::Fails(fails) = overdue {
            if down.late {
                why.push_str(&format!(
                    " This has lasted over {minutes}m inside a change under way, so {fails} fails as a step that cannot go on: Tenir closes the open pull request of the step that waits, if there is one, and the decision for a failed step asks ops what to do. Nothing rolls by itself."
                ));
            } else {
                why.push_str(&format!(
                    " {DRIVERS_UNDER_WAY} If they do not lead within {minutes}m, {fails} fails: Tenir closes the open pull request of the step that waits, if there is one, and the decision for a failed step asks ops what to do. Nothing rolls by itself."
                ));
            }
        } else {
            // Before a change starts, and for a try that ops asked for, the
            // wait has no end of its own: past its time, ops are told once.
            let words = if matches!(overdue, Overdue::Retried) {
                DRIVERS_RETRIED
            } else {
                DRIVERS_BEFORE
            };
            if down.late {
                let told = self
                    .drivers_overdue(record, step, &down.names, down.since, &down.said, words)
                    .await;
                why.push_str(&format!(
                    " This has lasted over {minutes}m: {told} {words} A restart of the keeper counts the time again."
                ));
            } else {
                why.push_str(&format!(" {words}"));
            }
        }
        if !extra.is_empty() {
            why.push(' ');
            why.push_str(extra);
        }
        Status::AwaitingDrivers {
            step: step.to_owned(),
            teams: down.names.clone(),
            since: down.since.to_string(),
            late: down.late,
            why,
        }
    }

    /// The failed check of a step inside a change under way whose wait for
    /// the drivers, `down`, is overdue: which teams' drivers do not lead,
    /// since when, and what the keeper read of each, then `then`, what
    /// becomes of the schedules and what ops' answers do.
    fn drivers_check(&self, down: &DriversDown, then: &str) -> CheckRecord {
        CheckRecord {
            name: DRIVERS_CHECK.into(),
            result: CheckResult::Failed,
            at: now(),
            evidence: format!(
                "the session driver of {} has not led since {}, over the {}m a step that restarts the workers waits for it ({}). {then}",
                down.names.join(", "),
                down.since,
                self.drivers_within.as_secs() / 60,
                down.said.join("; ")
            ),
        }
    }

    /// Tells the charter's ops, once for each overdue wait for the drivers,
    /// that a step that restarts the workers waits: the step, the teams,
    /// since when, what the keeper read of each driver and the way out. A
    /// wait is the same while its teams and its start are: one that ends
    /// and begins again is told again. What the status says of it.
    ///
    /// The wait counts as told only once the webhook took the post. A post
    /// that fails is tried again at the next tick, `DRIVERS_TELL_TRIES` times
    /// in all for one wait, and the status says that ops were not told and
    /// why.
    async fn drivers_overdue(
        &self,
        record: &Snapshot,
        step: &str,
        teams: &[String],
        since: Timestamp,
        said: &[String],
        words: &str,
    ) -> String {
        let key = format!("{} since {since}", teams.join(", "));
        let before = self
            .drivers_told
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .filter(|(k, _)| *k == key)
            .map(|(_, told)| told.clone());
        let tries = match before {
            Some(Told::At(at)) => return format!("ops were told at {at}."),
            Some(Told::Failed { tries, why }) if tries >= DRIVERS_TELL_TRIES => {
                return format!(
                    "ops are not told: the keeper tried {tries} times, and the last post failed ({why})."
                );
            }
            Some(Told::Failed { tries, .. }) => tries,
            None => 0,
        };
        let (Some(notifier), Some(charter)) = (&self.notifier, record.charters.get(&self.cluster))
        else {
            return "ops are not told: the keeper has no notifier.".to_owned();
        };
        let line = format!(
            "{step} has waited since {since} for the session driver of {} to lead ({}). {words}",
            teams.join(", "),
            said.join("; ")
        );
        let link = format!(
            "{}/tree/main/platform/{}",
            notifier.record_url.trim_end_matches('/'),
            self.cluster
        );
        let (told, words) = match notifier
            .post(charter, &tenir_record::Crew::Ops, &line, &link)
            .await
        {
            Ok(true) => {
                let at = now();
                (Told::At(at), format!("ops were told at {at}."))
            }
            Ok(false) => {
                return "ops are not told: the charter names no webhook for ops.".to_owned();
            }
            Err(why) => {
                eprintln!("tenir keeper: {why}");
                let tries = tries + 1;
                let words = format!(
                    "ops are not told yet: the post failed ({why}), and the keeper tries again at its next tick, {} more times.",
                    DRIVERS_TELL_TRIES.saturating_sub(tries)
                );
                (Told::Failed { tries, why }, words)
            }
        };
        *self
            .drivers_told
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((key, told));
        words
    }

    /// What goes on while a change that restarts the pool's workers waits
    /// for the drivers before it starts (`status`, from `reconfigure` or
    /// `start`): the ways out of the wait, and no more. Tenir's own release
    /// moves, since it may bring a driver that leads, and a task that is no
    /// longer accepted comes off. Any other status is returned as it is.
    async fn ways_out(
        &self,
        record: &Snapshot,
        platform: &Platform,
        status: Status,
    ) -> Result<Status, Error> {
        if !matches!(status, Status::AwaitingDrivers { .. }) {
            return Ok(status);
        }
        if let Some(moved) = self.move_self(record, platform).await? {
            return Ok(moved);
        }
        if let Some(unplaced) = materialise::unplace(
            &self.host,
            record,
            &self.cluster,
            platform,
            &self.packs,
            &self.branch_prefix,
            &self.closed,
        )
        .await?
        {
            return Ok(unplaced);
        }
        Ok(status)
    }

    /// The ways out while the merge of Tenir's open pull request that
    /// starts a change that restarts the pool's workers waits for the
    /// drivers (`status`): another of Tenir's open pull requests in `others`
    /// whose merge restarts nothing merges once its gate passed, and then
    /// what `ways_out` does.
    async fn ways_out_beside(
        &self,
        record: &Snapshot,
        others: &[ChangeStatus],
        status: Status,
    ) -> Result<Status, Error> {
        let Some(platform) = record.platforms.get(&self.cluster) else {
            return Ok(status);
        };
        for other in others {
            if other.gate == Gate::Passed
                && self.restarts_on_merge(record, platform, other).is_none()
            {
                let revision = self.host.merge(&other.change).await?;
                return Ok(Status::Merged {
                    change: other.change.number,
                    revision: revision.0,
                });
            }
        }
        self.ways_out(record, platform, status).await
    }

    /// Closes `found`, an open pull request of Tenir's whose merge was held
    /// for the session drivers, once it may no longer merge as it stands:
    /// main moved past it while it was held, as a release of Tenir or a
    /// workload's coming-off moves it beside a held pull request, or the
    /// plan changed under it, so that it is no longer the plan's step that
    /// restarts the workers, as when a release brings another version of
    /// Agent Substrate. Its gate and its approval were given to what it
    /// held then, so they count for nothing now. Tenir says why on it, with
    /// its own mark, so that the close records no decline, and the step
    /// opens again from main as it is, through the same wait for the
    /// drivers. Whether it closed it.
    async fn close_moved_hold(
        &self,
        record: &Snapshot,
        found: &ChangeStatus,
    ) -> Result<bool, Error> {
        // Only a platform with a placed agent holds a merge for the drivers:
        // on any other the host is asked nothing more.
        if record
            .platforms
            .get(&self.cluster)
            .is_none_or(|platform| platform.agents.is_empty())
        {
            return Ok(false);
        }
        let said = self.host.comments(&found.change).await?;
        if !said
            .iter()
            .any(|c| c.author == found.author && c.body.starts_with(HELD_MERGE))
        {
            return Ok(false);
        }
        let step = record
            .platforms
            .get(&self.cluster)
            .is_some_and(|platform| self.restarts_on_merge(record, platform, found).is_some());
        // Only a step the record still leads to opens again: after a pin,
        // or a plan that changed, nothing may.
        let why = if !step {
            "the plan changed while its merge was held for the session drivers, and the record no longer leads to it: a release of Tenir, for one, can bring another version of a component, and a pin can hold a component back. Tenir opens what the record leads to now, if anything, from main as it is; this step opens again only if the record leads to it again."
        } else if self.host.behind(&found.head).await? {
            "main moved past it while its merge was held for the session drivers, by a change beside it such as a release of Tenir, a workload's coming-off or a person's merge, so it was made for a main that is gone. Tenir opens the step again, from main as it is now, once every team's session driver leads."
        } else {
            return Ok(false);
        };
        let body = format!(
            "{}: {why}\n\nThe approval given to this pull request does not carry over: it was given to other content, and the new pull request needs its own. Nobody declined it, so the record holds no decline.",
            branch::CLOSED_BY_TENIR
        );
        self.host.comment(&found.change, &body).await?;
        self.host.close_change(&found.change).await?;
        self.forget_open();
        Ok(true)
    }

    /// Whether the change of the door waits on Agent Substrate's router:
    /// the door's removal does not open while a router pod
    /// still lists the door, and its install not before every router pod
    /// lists it. Agent Substrate's settings change counts as done when it
    /// merges, and Tenir does not wait for the installer's Job, so the
    /// router on the cluster can still hold what the record no longer asks,
    /// for good if the Job fails. The pack's check `router-identities` says
    /// whether the router's Deployment and every one of its pods list
    /// exactly the identities the record renders, with the roll done. It is
    /// asked here whatever its `when` says: when the last agent retires,
    /// Agent Substrate's settings change empties that condition before the
    /// door's removal comes, and only a change of the door reaches here.
    ///
    /// The wait has an end: `router_within` from when this keeper first saw
    /// it, or from ops' answer `retry` to a decision about it, whichever is
    /// later. Past it, the door's change fails (`router_failed`).
    async fn router_wait(
        &self,
        record: &Snapshot,
        platform: &Platform,
        planned: &Planned,
    ) -> Result<RouterWait, Error> {
        if planned.component.pack.as_str() != "door" || planned.phase == Phase::Upgrade {
            return Ok(RouterWait::Open);
        }
        let Some(substrate) = platform
            .components
            .iter()
            .find(|c| c.pack.as_str() == "agent-substrate")
        else {
            return Ok(RouterWait::Open);
        };
        let Some(mut pack) = self.packs.get(substrate.pack.as_str()).cloned() else {
            return Ok(RouterWait::Open);
        };
        // While the record's router list cannot drop the door, the router
        // cannot follow: the removal waits for what holds the list, says
        // so, and its hour does not run.
        if planned.phase == Phase::Remove
            && let Some(why) =
                plan::router_keeps_the_door(record, &self.cluster, &self.packs, &self.inputs_now())
        {
            return Ok(RouterWait::Waits(Status::Applying {
                revision: self.host.head().await?.0,
                why: format!("the door's removal waits: {why}"),
            }));
        }
        // The door's removal waits until no router pod lists the door,
        // whatever the record's list holds: the check is asked of the list
        // without the door. The plan takes the door off the record's list
        // first, so the two agree once that change has merged.
        let mut substrate = substrate.clone();
        if planned.phase == Phase::Remove
            && let Some(tenir_record::platform::Parameter::Text(list)) =
                substrate.parameters.get_mut("routerIdentities")
        {
            *list = list
                .split(',')
                .map(str::trim)
                .filter(|i| !i.is_empty() && *i != plan::DOOR_IDENTITY)
                .collect::<Vec<_>>()
                .join(",");
        }
        let substrate = &substrate;
        let Some(mut step) = pack.steps.install.first().cloned() else {
            return Ok(RouterWait::Open);
        };
        let id = Name::new(ROUTER_CHECK).expect("a check id is a name");
        for check in pack.checks.iter_mut().filter(|c| c.id == id) {
            check.when = None;
        }
        step.checks = vec![id];
        let found = self
            .checker
            .check(&self.cluster, substrate, &pack, &step)
            .await;
        let key = format!("{:?} {}", planned.phase, planned.component.version);
        if !found.is_empty() && found.iter().all(|c| c.result == CheckResult::Passed) {
            if let Ok(mut since) = self.router_since.lock() {
                since.remove(&key);
            }
            return Ok(RouterWait::Open);
        }
        let at = now();
        // The hour runs from the merge on main that last changed the
        // router's list in the record (`routerIdentities` in the platform
        // file): the change the router has to follow. A door's change that
        // first meets the wait more than an hour after it, with the router
        // still not following, goes to ops at once: the router had its
        // hour. A commit time later than the keeper's clock counts as now.
        // A record source that cannot say has it counted from when this
        // keeper first saw the wait, and the status says that a restart
        // starts it again.
        let (seen, origin) = match self.router_list_changed_at().await {
            Some(changed) => (
                if changed.as_jiff() > at.as_jiff() {
                    at
                } else {
                    changed
                },
                "when the merge that last changed the router's list in the record reached main"
                    .to_owned(),
            ),
            None => (
                self.router_since
                    .lock()
                    .map(|mut since| *since.entry(key).or_insert(at))
                    .unwrap_or(at),
                "when this keeper first saw the wait: a restart of the keeper starts it again"
                    .to_owned(),
            ),
        };
        // Ops' `retry` to a decision about this wait starts it again.
        let cause = format!(
            "check/{}/{}/",
            planned.component.name, planned.component.version
        );
        let since = record
            .decisions
            .values()
            .filter(|d| d.cluster == self.cluster && d.cause.starts_with(&cause))
            .filter_map(|d| d.answer.as_ref())
            .filter(|a| a.option.as_str() == "retry")
            .map(|a| a.at)
            .chain([seen])
            .max_by_key(|t| t.as_jiff())
            .unwrap_or(seen);
        let open: Vec<CheckRecord> = found
            .into_iter()
            .filter(|c| c.result != CheckResult::Passed)
            .collect();
        if past(since, self.router_within, at) {
            return Ok(RouterWait::Late {
                checks: open,
                since,
            });
        }
        let (what, until) = router_words(planned.phase);
        Ok(RouterWait::Waits(Status::Applying {
            revision: self.host.head().await?.0,
            why: format!(
                "the door's {what} waits until {}'s router {until}, for {}m from {since} ({}): {}",
                substrate.name,
                self.router_within.as_secs() / 60,
                if since == seen {
                    origin
                } else {
                    "when ops answered retry".to_owned()
                },
                open.iter()
                    .map(|c| c.evidence.as_str())
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
        }))
    }

    /// When the merge that last changed Agent Substrate's router list
    /// (`routerIdentities` in the platform file) reached main, as the record
    /// source's Git history says. Main's history is walked by first parent,
    /// newest first, over the commits that changed the platform file: the
    /// change is the newest one whose list differs from the list of the
    /// commit before it, compared as parsed, since the file may write a long
    /// list folded over two lines. A merge commit counts as the change it
    /// brought, at its own commit time; a squash merge is one commit on
    /// main, at its time. The walk stops at the first difference, so a tick
    /// reads the platform file once for each commit since that change and
    /// one more. The source's copy is read as the tick's own read of the
    /// record left it, with no fetch of its own. Nothing when the source has
    /// no history to ask.
    async fn router_list_changed_at(&self) -> Option<Timestamp> {
        let head = self.host.head().await.ok()?;
        let repo = self.source.history().await.ok()?;
        let path = RecordPath::Platform {
            cluster: self.cluster.clone(),
        }
        .to_string();
        let commits = tenir_githost::repo::run(
            &repo,
            &[
                "log",
                "--first-parent",
                "--format=%H %ct",
                head.0.as_str(),
                "--",
                path.as_str(),
            ],
        )
        .ok()?;
        let list_at = |commit: &str| -> Option<String> {
            let text =
                tenir_githost::repo::run(&repo, &["show", &format!("{commit}:{path}")]).ok()?;
            let platform: Platform = tenir_record::from_yaml(&text).ok()?;
            match platform
                .component("agent-substrate")?
                .parameters
                .get("routerIdentities")?
            {
                tenir_record::platform::Parameter::Text(list) => Some(list.clone()),
                _ => None,
            }
        };
        let mut changed: Option<(Option<String>, i64)> = None;
        for line in commits.lines() {
            let (commit, seconds) = line.split_once(' ')?;
            let seconds: i64 = seconds.trim().parse().ok()?;
            let list = list_at(commit);
            match &changed {
                Some((newer, _)) if *newer != list => break,
                _ => changed = Some((list, seconds)),
            }
        }
        let (_, seconds) = changed?;
        jiff::Timestamp::from_second(seconds)
            .ok()
            .map(Timestamp::from_jiff)
    }

    /// The change of the door, whose wait on the router passed its time:
    /// it fails as a step that fails its checks does, in a pull request
    /// that records its changelog entry with its first step failed and the
    /// router's check as its evidence, undone (nothing of it reached the
    /// cluster), and a decision that asks ops, `retry` to wait again or
    /// `leave` to keep the door as it is. Until they answer, the plan holds
    /// the door's change, as it holds a component whose step failed.
    async fn router_failed(
        &self,
        record: &Snapshot,
        platform: &Platform,
        planned: &Planned,
        checks: Vec<CheckRecord>,
        since: Timestamp,
    ) -> Result<Status, Error> {
        let Some(first) = planned.steps.first() else {
            return Ok(Status::Idle {
                revision: String::new(),
            });
        };
        let id = execute::entry_id(record, &self.cluster, &execute::stem(planned));
        let at = now();
        let minutes = self.router_within.as_secs() / 60;
        let (what, until) = router_words(planned.phase);
        let evidence = checks
            .iter()
            .map(|c| format!("{}: {}", c.name, c.evidence))
            .collect::<Vec<_>>()
            .join("; ");
        let mut entry = changelog::opened(planned, &record.charters[&self.cluster], first, since);
        changelog::finish(&mut entry, &first.id, StepResult::Failed, checks, "", at);
        if let Some(step) = entry
            .steps
            .iter_mut()
            .rev()
            .find(|s| s.id.as_str() == first.id)
        {
            step.revision = None;
        }
        changelog::close(&mut entry, Outcome::Undone);
        let mut decision = execute::failed_decision(
            &self.cluster,
            &planned.component,
            planned.phase,
            &first.id,
            &[],
            &evidence,
            at,
        );
        decision.question = format!(
            "The door's {what} did not open: Agent Substrate's router did not come to list exactly what the record renders within {minutes}m of {since}, and the door's {what} waits until it {until}. {evidence}"
        );
        if let [retry, leave] = decision.options.as_mut_slice() {
            retry.summary = "Wait for the router again.".into();
            retry.cost = format!(
                "The door's {what} waits {minutes}m more, and opens once the router {until}. Nothing else, if the installer's Job has run since."
            );
            leave.cost = if planned.phase == Phase::Remove {
                "The door stays installed, and so do the worker pool's drain hook Job and its Role, which may patch the workers' Deployment: the pool's change that takes them off comes only after the door's removal.".into()
            } else {
                "The door is not installed, and its identity stays on Agent Substrate's router's list with no door behind it: whoever can create the account door in tenir-door could reach every actor, until the agents retire or ops take Agent Substrate's change back.".into()
            };
        }
        let decision_id = Id::new(execute::failed_decision_id(&id, &first.id, 1))
            .map_err(|e| Error::Change(e.to_string()))?;
        let title = format!("{}: the router does not follow", entry.summary);
        let body = format!(
            "The door's {what} waited {minutes}m, from {since}, for Agent Substrate's router to list exactly the identities the record renders, in its Deployment and in every one of its pods, with its roll done, and it does not: {evidence}\n\nNothing of the door's {what} reached the cluster. Merging records the change as failed and asks ops: `retry` waits for the router again, `leave` keeps the door as it is. Agent Substrate's installer Job is what changes the router's list: its log says why it did not."
        );
        let branch = format!("{}{id}-undo-{}", self.branch_prefix, first.id);
        self.open(
            record,
            Transition {
                platform: platform.clone(),
                entry: (id, entry),
                closes: None,
                decision: Some((decision_id, decision)),
                branch,
                title,
                body,
            },
        )
        .await
    }

    /// Opens the first step of `planned`, on `platform`. With `before`, the
    /// same pull request closes the change before it.
    pub(crate) async fn open_first(
        &self,
        record: &Snapshot,
        platform: &Platform,
        planned: &Planned,
        before: Option<Before>,
    ) -> Result<Status, Error> {
        let Some(first) = planned.steps.first() else {
            return Ok(Status::Idle {
                revision: String::new(),
            });
        };
        let id = execute::entry_id(record, &self.cluster, &execute::stem(planned));
        let branch = self.step_branch(&id, &first.id);
        let charter = &record.charters[&self.cluster];
        let mut component = planned.component.clone();
        let existing = platform.component(component.name.as_str()).cloned();
        let target = (planned.phase == Phase::Upgrade).then(|| component.version.clone());
        if let Some(existing) = &existing
            && planned.phase == Phase::Upgrade
        {
            component.version = existing.version.clone();
        }
        let mut change = InChange {
            phase: planned.phase,
            target,
            step: Name::new(first.id.as_str()).map_err(|e| Error::Change(e.to_string()))?,
            entry: id.clone(),
            paused: false,
            wrapped: BTreeMap::new(),
            switched: false,
            from: match before.as_ref().and_then(|b| b.goes_on.as_ref()) {
                Some(was) => was.from.clone(),
                None => Some(self.host.head().await?.0),
            },
            rerun: false,
        };
        let first_action = self.packs.get(component.pack.as_str()).and_then(|pack| {
            execute::phase_steps(pack, planned.phase, &component.version)
                .into_iter()
                .find(|s| s.id.as_str() == first.id)
                .and_then(|s| s.action)
        });
        upgrade::opening(&mut change, first_action);
        component.change = Some(change);
        let mut next = platform.clone();
        next.components.retain(|c| c.name != component.name);
        next.components.push(component);
        let entry = changelog::opened(planned, charter, first, now());
        let title = format!("{}: the {} step", entry.summary, first.id);
        let (closes, decision, words) = match before {
            Some(before) => (Some(before.entry), before.withdraws, before.words),
            None => (None, None, String::new()),
        };
        let mut body = format!("{words}{}", plan_body(planned));
        // The issuer the door trusts, when it is not Kubernetes' own or an
        // upgrade changes it.
        if let Some(words) = plan::issuer_words(planned, existing.as_ref()) {
            body.push_str("\n\n");
            body.push_str(&words);
        }
        if let Some(words) = plan::removal_words(planned) {
            body.push_str("\n\n");
            body.push_str(&words);
        }
        // Values that ops declined in a settings change before, which this
        // change brings: it says so.
        if let Some(words) = plan::plan(record, &self.cluster, &self.packs, &self.inputs_now())
            .declined_before
            .get(planned.component.name.as_str())
        {
            body.push_str("\n\n");
            body.push_str(words);
        }
        self.open(
            record,
            Transition {
                platform: next,
                entry: (id, entry.clone()),
                closes,
                decision,
                branch,
                title,
                body,
            },
        )
        .await
    }

    /// Opens the plan's next change with the end of the change before it,
    /// in one pull request: the one that the next tick would open once that
    /// end had merged, so that no pull request only says "done". Nothing
    /// when the end is under way or declined on its own branch, when the
    /// plan has no change to start then, or when the next change would not
    /// open at its first step: one declined or under way, a component the
    /// cluster runs already, or the one whose change ends here. Nothing either before an upgrade whose
    /// every step undoes by a revert: a failed step takes the cluster's
    /// tree back to the commit the upgrade began from, and that commit
    /// would still have the change before it under way.
    async fn start_after(
        &self,
        record: &Snapshot,
        platform: &Platform,
        done: &(Id, ChangelogEntry),
    ) -> Result<Option<Status>, Error> {
        let end = format!("{}{}-done", self.branch_prefix, done.0);
        if !matches!(
            self.closed.branch(&self.host, &end).await?,
            Branch::Free | Branch::Orphan
        ) {
            return Ok(None);
        }
        let mut after = record.clone();
        after
            .platforms
            .insert(self.cluster.clone(), platform.clone());
        after
            .changelog
            .insert((self.cluster.clone(), done.0.clone()), done.1.clone());
        // The rest of the platform has nothing to change where a change for
        // models ends: no tick reaches it otherwise.
        let part = if self.of_models(&end) {
            Part::Models
        } else {
            Part::Platform
        };
        let (Some(planned), _) = self.next_planned(part, &after) else {
            return Ok(None);
        };
        let Some(first) = planned.steps.first() else {
            return Ok(None);
        };
        // One component's two changes take two commits: the second begins
        // from the first one's end, and the gate refuses it before that.
        let name = planned.component.name.as_str();
        if record
            .platforms
            .get(&self.cluster)
            .and_then(|p| p.component(name))
            .is_some_and(|c| c.change.is_some())
        {
            return Ok(None);
        }
        if execute::goes_back_whole(&planned) {
            return Ok(None);
        }
        let id = execute::entry_id(&after, &self.cluster, &execute::stem(&planned));
        let branch = self.step_branch(&id, &first.id);
        // Main moved past another pull request of Tenir's: this tick builds
        // that one again, as without the end.
        if self
            .catching_up()
            .is_some_and(|stale| stale.change.branch != branch)
        {
            return Ok(None);
        }
        match self.closed.branch(&self.host, &branch).await? {
            Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
            Branch::Open(found) if self.rebuilds(&found) => {}
            Branch::Open(_) | Branch::Closed(_) => return Ok(None),
        }
        // The end goes alone while the next change waits for its images,
        // and the next tick says which.
        let copies = self.part(part, &after).copies;
        if self
            .awaiting_images(&after, &planned, &copies)
            .await
            .is_some()
        {
            return Ok(None);
        }
        if planned.phase == Phase::Install
            && let Some(pack) = self.packs.get(planned.component.pack.as_str())
            && !matches!(
                self.checker
                    .survey(&self.cluster, &planned.component, pack)
                    .await,
                Found::Nothing
            )
        {
            return Ok(None);
        }
        // The end goes alone while the door waits on the router, or once
        // that wait has failed: the next tick says so.
        if !matches!(
            self.router_wait(&after, platform, &planned).await?,
            RouterWait::Open
        ) {
            return Ok(None);
        }
        let before = Before {
            entry: done.clone(),
            withdraws: None,
            words: format!(
                "{} is done: every step passed its checks. This pull request records it, and starts the next change.\n\n",
                done.1.summary
            ),
            goes_on: None,
        };
        self.open_first(record, platform, &planned, Some(before))
            .await
            .map(Some)
    }

    /// Takes over a component the cluster runs already, at the pack's
    /// release: one pull request that records it, done, with the reason
    /// "found at adoption" and what Tenir looked at as the step's evidence.
    async fn adopt(
        &self,
        record: &Snapshot,
        platform: &Platform,
        planned: &Planned,
        evidence: Vec<CheckRecord>,
    ) -> Result<Status, Error> {
        let name = planned.component.name.to_string();
        let version = planned.component.version.clone();
        let stem = format!("adopt-{name}-{}", version.to_lowercase().replace('.', "-"));
        let id = execute::entry_id(record, &self.cluster, &stem);
        let branch = format!("{}{id}", self.branch_prefix);
        if let Branch::Closed(found) = self.closed.branch(&self.host, &branch).await? {
            return Ok(Status::declined(found.title, found.change.number));
        }
        let mut component = planned.component.clone();
        component.reason = adopt::FOUND_AT_ADOPTION.into();
        component.change = None;
        let mut next = platform.clone();
        next.components.retain(|c| c.name != component.name);
        next.components.push(component);
        let at = now();
        let step = PlannedStep {
            id: "adopt".into(),
            class: tenir_record::ChangeClass::PlatformInstall,
            undo: tenir_record::UndoKind::Revert,
        };
        let mut entry = changelog::opened(planned, &record.charters[&self.cluster], &step, at);
        entry.summary = format!("Adopt {name} {version}");
        entry.reason = adopt::FOUND_AT_ADOPTION.into();
        changelog::finish(&mut entry, "adopt", StepResult::Passed, evidence, "", at);
        if let Some(step) = entry.steps.first_mut() {
            step.revision = None;
        }
        changelog::close(&mut entry, Outcome::Done);
        let title = format!("{}: found at adoption", entry.summary);
        let body = format!(
            "{name} {version} runs on the cluster already, at the release this pack pins. Merging records it with the reason \"found at adoption\". The settings it was installed with are not on the cluster, so the install's converging Job applies Tenir's, which are in platform/{}/system/{name}/ in this change.",
            self.cluster
        );
        self.open(
            record,
            Transition {
                platform: next,
                entry: (id, entry),
                closes: None,
                decision: None,
                branch,
                title,
                body,
            },
        )
        .await
    }

    /// Records a change whose pull request was closed without a merge,
    /// through a pull request of its own that holds only the changelog entry.
    async fn record_declined(
        &self,
        record: &Snapshot,
        platform: &Platform,
        planned: &Planned,
        first: &PlannedStep,
        id: Id,
        closed: ChangeStatus,
    ) -> Result<Status, Error> {
        let entry = changelog::opened(planned, &record.charters[&self.cluster], first, now());
        self.record_decline(record, platform, (id, entry), None, &first.id, closed)
            .await
    }

    /// Records the decline of a change whose changelog entry, opened at its
    /// step `first`, would be `entry`: a pull request of its own that holds
    /// only that entry, declined, and `closes`, another entry that ends with
    /// it, if any. A component's change and a settings change are declined
    /// the same way.
    async fn record_decline(
        &self,
        record: &Snapshot,
        platform: &Platform,
        (id, mut entry): (Id, ChangelogEntry),
        closes: Option<(Id, ChangelogEntry)>,
        first: &str,
        closed: ChangeStatus,
    ) -> Result<Status, Error> {
        let (title, number) = (closed.title, closed.change.number);
        let branch = format!("{}{id}-declined", self.branch_prefix);
        match self.closed.branch(&self.host, &branch).await? {
            Branch::Free | Branch::Orphan => {}
            Branch::Open(found) if found.gate == Gate::Passed && self.own(record, &found) => {
                let revision = self.host.merge(&found.change).await?;
                return Ok(Status::Merged {
                    change: found.change.number,
                    revision: revision.0,
                });
            }
            // Built again below, on main's head.
            Branch::Open(found) if self.rebuilds(&found) => {}
            Branch::Open(found) => return Ok(self.waiting(found).await),
            Branch::Merged(_) | Branch::Closed(_) => return Ok(Status::declined(title, number)),
        }
        // The declined step ends when it started: no revision carried it.
        let at = entry
            .steps
            .iter()
            .rev()
            .find(|s| s.id.as_str() == first)
            .map_or(entry.opened_at, |s| s.started_at);
        changelog::finish(&mut entry, first, StepResult::Declined, Vec::new(), "", at);
        if let Some(step) = entry
            .steps
            .iter_mut()
            .rev()
            .find(|s| s.id.as_str() == first)
        {
            step.revision = None;
        }
        changelog::close(&mut entry, Outcome::Declined);
        let summary = format!("{}: declined", entry.summary);
        self.open(
            record,
            Transition {
                platform: platform.clone(),
                entry: (id, entry),
                closes,
                decision: None,
                branch,
                title: summary,
                body: format!(
                    "\"{title}\" was closed without a merge, so Tenir does not open it again."
                ),
            },
        )
        .await?;
        Ok(Status::declined(title, number))
    }

    /// Whether `change` is a settings change still at its pause step: its
    /// changelog entry's last step is the pause, not finished.
    fn pausing(&self, record: &Snapshot, change: &InChange) -> bool {
        plan::is_settings(change.entry.as_str())
            && record
                .changelog
                .get(&(self.cluster.clone(), change.entry.clone()))
                .and_then(|e| e.steps.last())
                .is_some_and(|s| s.id.as_str() == plan::PAUSE_STEP && s.finished_at.is_none())
    }

    /// When every task's schedule was paused for the settings change or the
    /// upgrade `change`, at its pause step, in words: since the merge of its pause pull request, or the
    /// pause step's start when the host knows of no merge.
    async fn paused_words(&self, record: &Snapshot, change: &InChange) -> String {
        // An upgrade's pause that failed and was tried again paused the
        // schedules anew at its last try: its undo had lifted them.
        let entry = record
            .changelog
            .get(&(self.cluster.clone(), change.entry.clone()));
        let started = entry
            .and_then(|e| {
                e.steps
                    .iter()
                    .rev()
                    .find(|s| s.id.as_str() == plan::PAUSE_STEP)
            })
            .map(|s| s.started_at);
        let tries = entry.map_or(1, |e| execute::tries(e, plan::PAUSE_STEP));
        let branch = self.try_branch(&change.entry, plan::PAUSE_STEP, tries);
        let since = match branch::branch(&self.host, &branch).await {
            Ok(Branch::Merged(ChangeStatus {
                change: pull,
                merged_at: Some(at),
                ..
            })) => format!("since #{} merged at {at}", pull.number),
            _ => started.map_or_else(|| "for this change".to_owned(), |at| format!("since {at}")),
        };
        if plan::is_settings(change.entry.as_str()) {
            format!("Every task's schedule is paused {since}, for this change of the pool.")
        } else {
            format!(
                "Every task's schedule is paused {since}, for this upgrade: they go on once the move is done."
            )
        }
    }

    /// A paused settings change whose pause failed: Argo CD did not apply
    /// it in time, or the keeper could not tell that the runs in flight had
    /// ended. As an upgrade's pause step that fails, the step fails and is
    /// undone by a revert: the marker goes, so the schedules go on, nothing
    /// of the pool has changed, and a decision asks ops whether to try
    /// again. Until they answer, the plan waits on it.
    async fn pause_failed(
        &self,
        record: &Snapshot,
        head: &Revision,
        platform: &Platform,
        component: &Component,
        change: &InChange,
        checks: Vec<CheckRecord>,
    ) -> Result<Status, Error> {
        let id = &change.entry;
        let mut entry = record
            .changelog
            .get(&(self.cluster.clone(), id.clone()))
            .cloned()
            .ok_or_else(|| Error::Change(format!("the changelog entry {id} is missing")))?;
        let evidence: Vec<String> = checks
            .iter()
            .filter(|c| c.result != CheckResult::Passed)
            .map(|c| format!("{}: {}", c.name, c.evidence))
            .collect();
        let evidence = evidence.join("; ");
        let drivers_failed = drivers_failed(&checks);
        let words = self.paused_words(record, change).await;
        let at = now();
        changelog::finish(
            &mut entry,
            plan::PAUSE_STEP,
            StepResult::Failed,
            checks,
            &head.0,
            at,
        );
        changelog::close(&mut entry, Outcome::Undone);
        let mut next = platform.clone();
        if let Some(slot) = next
            .components
            .iter_mut()
            .find(|c| c.name == component.name)
        {
            slot.change = None;
        }
        let name = &component.name;
        let mut decision = execute::failed_decision(
            &self.cluster,
            component,
            Phase::Upgrade,
            plan::PAUSE_STEP,
            &[],
            &evidence,
            at,
        );
        decision.question = format!(
            "{} {words} This pull request lifts that pause: {name}'s settings stay as they were.",
            decision.question
        );
        if let [retry, leave] = decision.options.as_mut_slice() {
            retry.summary = "Pause the schedules and wait for the runs again.".into();
            retry.cost = "The schedules pause again until the runs in flight end.".into();
            leave.summary = format!("Keep {name}'s settings as they are for now.");
            leave.cost = "The plan waits: nothing that needs these settings opens.".into();
            if drivers_failed {
                retry.cost = format!("{} {DRIVERS_RETRY}", retry.cost);
            }
        }
        decision.fallback = format!("{name} keeps its settings, and the plan waits.");
        let decision_id = Id::new(execute::failed_decision_id(id, plan::PAUSE_STEP, 1))
            .map_err(|e| Error::Change(e.to_string()))?;
        let title = format!(
            "{}: the {} step failed its checks",
            entry.summary,
            plan::PAUSE_STEP
        );
        self.open(
            record,
            Transition {
                platform: next,
                entry: (id.clone(), entry),
                closes: None,
                decision: Some((decision_id, decision)),
                branch: format!("{}{id}-undo-{}", self.branch_prefix, plan::PAUSE_STEP),
                title,
                body: format!(
                    "The {} step failed its checks: {evidence}. {words} This pull request lifts the pause, so the schedules go on, and {name}'s settings stay as they were. A decision asks ops whether to try again.",
                    plan::PAUSE_STEP
                ),
            },
        )
        .await
    }

    /// Brings a paused settings change's new settings, once the runs in
    /// flight have ended: the pause step passes with that evidence, and the
    /// pack's step it is under way at starts with the component's new
    /// settings. The schedules stay paused until the change is done.
    #[allow(clippy::too_many_arguments)]
    async fn bring_settings(
        &self,
        record: &Snapshot,
        head: &Revision,
        platform: &Platform,
        component: &Component,
        change: &InChange,
        step: &Step,
        evidence: String,
    ) -> Result<Status, Error> {
        let id = &change.entry;
        let mut entry = record
            .changelog
            .get(&(self.cluster.clone(), id.clone()))
            .cloned()
            .ok_or_else(|| Error::Change(format!("the changelog entry {id} is missing")))?;
        let at = now();
        changelog::finish(
            &mut entry,
            plan::PAUSE_STEP,
            StepResult::Passed,
            vec![CheckRecord {
                name: upgrade::name(Action::PauseRuns).into(),
                result: CheckResult::Passed,
                at,
                evidence: evidence.clone(),
            }],
            &head.0,
            at,
        );
        entry.steps.push(changelog::started(
            &PlannedStep {
                id: step.id.to_string(),
                class: step.class,
                undo: step.undo,
            },
            at,
        ));
        // Ops closed the pull request that brings the new settings: the
        // pause is lifted, so the schedules go on, and the record takes the
        // decline as any other, which the plan then waits on.
        let branch = self.step_branch(id, step.id.as_str());
        if let Branch::Closed(closed) = self.closed.branch(&self.host, &branch).await? {
            let mut next = platform.clone();
            if let Some(slot) = next
                .components
                .iter_mut()
                .find(|c| c.name == component.name)
            {
                slot.change = None;
            }
            let words = self.paused_words(record, change).await;
            let (decline, closes) = self
                .declined_as_brought(record, component, step, &closed, (id.clone(), entry))
                .await?;
            // The decline's own pull request lifts the pause. A person may
            // have closed that one too: the schedules then stay paused.
            let decline_branch = format!("{}{}-declined", self.branch_prefix, decline.0);
            let lifts = match crate::branch::branch(&self.host, &decline_branch).await? {
                Branch::Closed(found) => format!(
                    "#{n}, the decline's pull request, which lifts that pause, was closed without a merge too, so the schedules stay paused: reopen #{n}, and the pause lifts when it merges.",
                    n = found.change.number
                ),
                _ => "The decline's pull request lifts that pause when it merges.".to_owned(),
            };
            let status = self
                .record_decline(record, &next, decline, closes, step.id.as_str(), closed)
                .await?;
            return Ok(match status {
                Status::Declined {
                    title,
                    change,
                    way_back,
                } => Status::Declined {
                    title,
                    change,
                    way_back: format!("{words} {lifts} {way_back}"),
                },
                other => other,
            });
        }
        // The new settings restart the workers: every team's driver must
        // lead before the pull request that brings them opens or merges.
        // This change is under way, with the schedules paused: once the
        // wait is overdue its pause step fails, as one whose wait for the
        // runs fails, and its undo lifts the pause.
        if let Some(down) = self.drivers_seen(platform).await {
            if down.late {
                let checks = vec![
                    CheckRecord {
                        name: upgrade::name(Action::PauseRuns).into(),
                        result: CheckResult::Passed,
                        at,
                        evidence: evidence.clone(),
                    },
                    self.drivers_check(
                        &down,
                        &format!("{DRIVERS_PAUSE_LIFTS} {DRIVERS_MEND}, which pauses them again"),
                    ),
                ];
                return self
                    .pause_failed(record, head, platform, component, change, checks)
                    .await;
            }
            let words = self.paused_words(record, change).await;
            return Ok(self
                .drivers_status(
                    record,
                    &down,
                    &format!(
                        "The {} step of {}'s settings change",
                        step.id, component.name
                    ),
                    &words,
                    Overdue::Fails(&format!(
                        "the {} step of {}'s settings change",
                        plan::PAUSE_STEP,
                        component.name
                    )),
                )
                .await);
        }
        let mut next = platform.clone();
        if let Some(wanted) = plan::settings_for(
            record,
            &self.cluster,
            &self.packs,
            &self.inputs_now(),
            component.name.as_str(),
        ) && let Some(slot) = next
            .components
            .iter_mut()
            .find(|c| c.name == component.name)
        {
            let marker = slot.change.take();
            *slot = wanted.component;
            slot.change = marker;
        }
        let title = format!("{}: the {} step", entry.summary, step.id);
        self.open(
            record,
            Transition {
                platform: next,
                entry: (id.clone(), entry),
                closes: None,
                decision: None,
                branch: self.step_branch(id, step.id.as_str()),
                title,
                body: format!(
                    "The pause step passed: {evidence}. This pull request brings `{}`'s new settings, and the workers restart. The schedules go on only once every worker is the new one. If ops close this pull request instead, Tenir lifts the pause and records the decline.",
                    component.name
                ),
            },
        )
        .await
    }

    /// The decline of a paused settings change's pull request that brings
    /// its settings, `closed`, recorded against what that pull request
    /// brought: the settings the record asked at its base. The pause's
    /// entry, `paused`, was opened for the values the record asked then; a
    /// workload accepted during the wait may have moved them. If it did, the
    /// decline is an entry of its own, with the stem of what ops declined,
    /// and the pause's entry ends undone, its step declined, in the same
    /// pull request: so the plan holds what ops saw and closed, and does not
    /// ask it again under a new stem.
    async fn declined_as_brought(
        &self,
        record: &Snapshot,
        component: &Component,
        step: &Step,
        closed: &ChangeStatus,
        paused: (Id, ChangelogEntry),
    ) -> Result<((Id, ChangelogEntry), Option<(Id, ChangelogEntry)>), Error> {
        let at_base = if closed.base.0.is_empty() {
            None
        } else {
            Some(self.source.record(&closed.base).await?.0)
        };
        let Some(brought) = plan::settings_for(
            at_base.as_ref().unwrap_or(record),
            &self.cluster,
            &self.packs,
            &self.inputs_now(),
            component.name.as_str(),
        ) else {
            return Ok((paused, None));
        };
        let (id, mut entry) = paused;
        if execute::of_stem(id.as_str(), &brought.stem()) {
            return Ok(((id, entry), None));
        }
        let planned = PlannedStep {
            id: step.id.to_string(),
            class: step.class,
            undo: step.undo,
        };
        let at = entry
            .steps
            .iter()
            .rev()
            .find(|s| s.id == step.id)
            .map_or_else(now, |s| s.started_at);
        changelog::finish(
            &mut entry,
            step.id.as_str(),
            StepResult::Declined,
            Vec::new(),
            "",
            at,
        );
        if let Some(declined) = entry.steps.iter_mut().rev().find(|s| s.id == step.id) {
            declined.revision = None;
        }
        changelog::close(&mut entry, Outcome::Undone);
        let decline =
            changelog::settings_opened(&brought, &record.charters[&self.cluster], &planned, at);
        let decline_id = execute::entry_id(record, &self.cluster, &brought.stem());
        Ok(((decline_id, decline), Some((id, entry))))
    }

    /// A paused settings change whose step failed after it brought the new
    /// settings, and ops answered `leave`: the pause is lifted, as after a
    /// failed pause, and the component stays as it is, with the settings the
    /// change brought. Nothing is rolled back: a roll back would restart the
    /// workers again, with the schedules running. The entry ends failed.
    /// `None` when that is not the case.
    async fn lift_left_pause(
        &self,
        record: &Snapshot,
        platform: &Platform,
        component: &Component,
        change: &InChange,
        tries: usize,
    ) -> Result<Option<Status>, Error> {
        if !(plan::is_settings(change.entry.as_str()) && change.paused) {
            return Ok(None);
        }
        let id = &change.entry;
        let step = change.step.as_str();
        let Some(mut entry) = record
            .changelog
            .get(&(self.cluster.clone(), id.clone()))
            .cloned()
        else {
            return Ok(None);
        };
        let failed = entry
            .steps
            .iter()
            .rev()
            .find(|s| s.id.as_str() == step)
            .is_some_and(|s| s.result == Some(StepResult::Failed));
        let asked = execute::failed_decision_id(id, step, tries);
        let left = record.decisions.iter().any(|(d, decision)| {
            d.as_str() == asked
                && decision
                    .answer
                    .as_ref()
                    .is_some_and(|a| a.option.as_str() == "leave")
        });
        if !(failed && left) {
            return Ok(None);
        }
        let words = self.paused_words(record, change).await;
        changelog::close(&mut entry, Outcome::Failed);
        let mut next = platform.clone();
        if let Some(slot) = next
            .components
            .iter_mut()
            .find(|c| c.name == component.name)
        {
            slot.change = None;
        }
        let name = &component.name;
        let title = format!("{}: the pause lifted", entry.summary);
        let lift = format!(
            "{}{id}-lift-{step}{}",
            self.branch_prefix,
            execute::try_suffix(tries)
        );
        if let Branch::Closed(found) = self.closed.branch(&self.host, &lift).await? {
            let n = found.change.number;
            return Ok(Some(Status::Declined {
                title: found.title,
                change: Some(n),
                way_back: format!(
                    "{words} #{n} lifts that pause, and it was closed without a merge, so the schedules stay paused: reopen #{n}, and the pause lifts when it merges. {}",
                    branch::way_back(n)
                ),
            }));
        }
        self.open(
            record,
            Transition {
                platform: next,
                entry: (id.clone(), entry),
                closes: None,
                decision: None,
                branch: lift,
                title,
                body: format!(
                    "Ops answered leave to the failed {step} step. {words} This pull request lifts that pause, so the schedules go on, and {name} stays as it is now, with the settings this change brought. Tenir does not roll the workers back."
                ),
            },
        )
        .await
        .map(Some)
    }

    /// An upgrade whose pause failed (`lifts_pause`), and ops answered
    /// `leave`: the upgrade ends at its pause step, as a paused settings
    /// change ends after `leave`. The pause was lifted when the step
    /// failed. This release renders only its own versions, so the
    /// component cannot be rendered at the version it stays at with a
    /// marker of its own: the cluster's tree goes back to the commit where
    /// the upgrade began, as it was committed there, which takes out the
    /// marker and the files of the steps before the pause. What those steps
    /// did in the cluster stays: they undo by restoring, which Tenir does
    /// not do by itself. The entry ends undone when no step came before
    /// the pause, and failed otherwise. `None` when that is not the case.
    async fn end_left_upgrade(
        &self,
        record: &Snapshot,
        component: &Component,
        change: &InChange,
        tries: usize,
    ) -> Result<Option<Status>, Error> {
        if change.phase != Phase::Upgrade || plan::is_settings(change.entry.as_str()) {
            return Ok(None);
        }
        let Some(pack) = self.packs.get(component.pack.as_str()) else {
            return Ok(None);
        };
        let steps = execute::phase_steps(pack, change.phase, &component.version);
        let Some(index) = steps.iter().position(|s| s.id == change.step) else {
            return Ok(None);
        };
        if !lifts_pause(change, steps[index], &steps) {
            return Ok(None);
        }
        let Some(from) = &change.from else {
            return Ok(None);
        };
        let id = &change.entry;
        let step = change.step.as_str();
        let Some(mut entry) = record
            .changelog
            .get(&(self.cluster.clone(), id.clone()))
            .cloned()
        else {
            return Ok(None);
        };
        let failed = entry
            .steps
            .iter()
            .rev()
            .find(|s| s.id.as_str() == step)
            .is_some_and(|s| s.result == Some(StepResult::Failed));
        let asked = execute::failed_decision_id(id, step, tries);
        let left = record.decisions.iter().any(|(d, decision)| {
            d.as_str() == asked
                && decision
                    .answer
                    .as_ref()
                    .is_some_and(|a| a.option.as_str() == "leave")
        });
        if !(failed && left) {
            return Ok(None);
        }
        let before: Vec<&str> = steps[..index].iter().map(|s| s.id.as_str()).collect();
        let name = &component.name;
        let target = change.target.as_deref().unwrap_or_default();
        let (outcome, stays) = if before.is_empty() {
            (
                Outcome::Undone,
                format!(
                    "No step before it had changed the cluster, so the upgrade is taken back whole: {name} stays at {}.",
                    component.version
                ),
            )
        } else {
            (
                Outcome::Failed,
                format!(
                    "What the {} step{} moved stays at {target}, as {} left it, and every other part of {name} stays at {}: Tenir restores nothing by itself, and the platform's check reads {name} as it is.",
                    words_list(&before),
                    if before.len() == 1 { "" } else { "s" },
                    if before.len() == 1 {
                        "its Job"
                    } else {
                        "their Jobs"
                    },
                    component.version
                ),
            )
        };
        changelog::close(&mut entry, outcome);
        let (to, _) = self.source.record(&Revision(from.clone())).await?;
        // The tree goes back whole, so whatever else reached it since the
        // upgrade began, such as a person's merge while ops decided, goes
        // back with it: the pull request names those files.
        let prefix = format!("platform/{}/", self.cluster);
        // The upgrade's own: the platform file, what renders from it as a
        // whole, and the component's folder, which its steps render.
        let own = [
            format!("{prefix}platform.yaml"),
            RecordPath::Rebuild {
                cluster: self.cluster.clone(),
            }
            .to_string(),
            pack.folder(&self.cluster, name),
        ];
        let mut others: Vec<&str> = record
            .files
            .iter()
            .filter(|(path, bytes)| {
                path.starts_with(&prefix) && to.files.get(*path) != Some(*bytes)
            })
            .map(|(path, _)| path.as_str())
            .chain(
                to.files
                    .keys()
                    .filter(|path| path.starts_with(&prefix) && !record.files.contains_key(*path))
                    .map(String::as_str),
            )
            .filter(|path| {
                !own.iter()
                    .any(|o| *path == o || (o.ends_with('/') && path.starts_with(o.as_str())))
            })
            .collect();
        others.sort_unstable();
        others.dedup();
        let also = if others.is_empty() {
            String::new()
        } else {
            format!(
                " It also takes back what changed under `{prefix}` since then and is not this upgrade's own: {}. Make those changes again once it merges, if they are still wanted.",
                others
                    .iter()
                    .map(|p| format!("`{p}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let mut platform = record
            .platforms
            .get(&self.cluster)
            .cloned()
            .ok_or_else(|| Error::Change(format!("{} has no platform", self.cluster)))?;
        if let Some(slot) = platform.components.iter_mut().find(|c| c.name == *name) {
            slot.change = None;
        }
        let t = Transition {
            platform,
            entry: (id.clone(), entry.clone()),
            closes: None,
            decision: None,
            branch: format!(
                "{}{id}-leave-{step}{}",
                self.branch_prefix,
                execute::try_suffix(tries)
            ),
            title: format!("{}: left at the {step} step", entry.summary),
            body: format!(
                "Ops answered leave to the failed {step} step, whose undo had already lifted the pause, so every task's schedule goes on. {name}'s upgrade ends here: the cluster's tree goes back to {from}, where the upgrade began, as it was committed there.{also} {stays} Tenir does not plan the move to {target} again; a later release that pins another version plans a new move."
            ),
        };
        let files = execute::reverted_files(record, &self.cluster, &to, &t);
        let built = tenir_githost::NewChange {
            branch: t.branch.clone(),
            title: t.title.clone(),
            body: t.body.clone(),
            files,
        };
        self.open_built(record, t, built).await.map(Some)
    }

    /// The branch of a change's step: the changelog entry's name with the
    /// step's.
    fn step_branch(&self, entry: &Id, step: &str) -> String {
        format!("{}{entry}-{step}", self.branch_prefix)
    }

    /// Whether a failure of the step the upgrade `change` of `component` is
    /// at lifts the upgrade's pause (`lifts_pause`).
    fn lifts_pause_at(&self, component: &Component, change: &InChange) -> bool {
        let Some(pack) = self.packs.get(component.pack.as_str()) else {
            return false;
        };
        let steps = execute::phase_steps(pack, change.phase, &component.version);
        steps
            .iter()
            .find(|s| s.id == change.step)
            .is_some_and(|step| lifts_pause(change, step, &steps))
    }

    /// Whether `branch` is one of the pull requests of a try that ops asked
    /// for of the step `change` is at: the one that takes its Jobs out
    /// first, or the one that starts the try.
    fn try_of(&self, change: &InChange, branch: &str) -> bool {
        let numbered = |prefix: String| {
            branch
                .strip_prefix(&prefix)
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        };
        numbered(format!(
            "{}-try-",
            self.step_branch(&change.entry, change.step.as_str())
        )) || numbered(format!(
            "{}{}-{}-rerun-",
            self.branch_prefix, change.entry, change.step
        ))
    }

    /// The branch of try `n` of a change's step: the step's own for the
    /// first, and for a later one, the pull request that brings its Jobs
    /// back.
    fn try_branch(&self, entry: &Id, step: &str, n: usize) -> String {
        if n > 1 {
            format!("{}-try-{n}", self.step_branch(entry, step))
        } else {
            self.step_branch(entry, step)
        }
    }

    /// What the GitOps engine says of the application that applies
    /// `component`, against the commit `head`. The one for `serving/` comes
    /// with the first component there, so until the engine has made it,
    /// nothing is applied yet, and the step's time runs.
    async fn applied_for(&self, component: &Component, head: &Revision) -> Result<Applied, Error> {
        let serving = self
            .packs
            .get(component.pack.as_str())
            .is_some_and(|pack| pack.tree == PackTree::Serving);
        let app = if serving {
            &self.serving_app
        } else {
            &self.app
        };
        match self.gitops.applied(app, &head.0).await {
            Err(tenir_cluster::Error::Missing(what)) if serving => Ok(Applied {
                revision: None,
                synced: false,
                healthy: false,
                message: Some(what),
            }),
            applied => applied.map_err(|e| Error::Engine(e.to_string())),
        }
    }

    /// The same for a removal of the door in front of models once what it
    /// brought is gone: its routes are under `models/`, which another
    /// application applies.
    async fn removed_for(&self, component: &Component, head: &Revision) -> Result<Applied, Error> {
        let applied = self.applied_for(component, head).await?;
        let leaves = component
            .change
            .as_ref()
            .is_some_and(|c| c.phase == Phase::Remove);
        if !(applied.synced && leaves && component.pack.as_str() == tenir_packs::needs::MODEL_DOOR)
        {
            return Ok(applied);
        }
        match self.gitops.applied(&self.models, &head.0).await {
            // Gone with everything it applied, or never there.
            Err(tenir_cluster::Error::Missing(_)) => Ok(applied),
            // Only the deletion is waited for: a model that is unhealthy is
            // none of the door's.
            Ok(models) => Ok(Applied {
                healthy: true,
                ..models
            }),
            Err(e) => Err(Error::Engine(e.to_string())),
        }
    }

    /// The step under way's pull check, where a pod of the step waits to
    /// pull Tenir's image: its record, `Unknown` while a pull Secret answers
    /// the cause and `Failed` for any other. For the Secret, the keeper
    /// keeps when it saw the wait, so that the step's time to apply runs
    /// from then at the earliest; for another cause, the time runs.
    async fn pull_waiting(&self, component: &Component, change: &InChange) -> Option<CheckRecord> {
        let pack = self.packs.get(component.pack.as_str())?;
        let step = execute::phase_steps(pack, change.phase, &component.version)
            .into_iter()
            .find(|s| s.id == change.step)?;
        let wait = self
            .checker
            .step_pull_wait(&self.cluster, component, pack, step)
            .await?;
        if wait.result != CheckResult::Failed
            && let Ok(mut waited) = self.pull_waited.lock()
        {
            waited.insert((change.entry.clone(), change.step.to_string()), now());
        }
        Some(wait)
    }

    /// What the step under way is late from, once its objects' time is up.
    /// The time runs from the merge of the pull request of the step's try,
    /// when its change reached main, so a step that waited for ops' approval
    /// has all of it once merged; without a merge the host knows of, from
    /// the try's start. `None` while time is left, or when the changelog has
    /// no such step. The merge comes after the start, so the host is asked
    /// only once the start is that long ago.
    async fn late(&self, record: &Snapshot, change: &InChange) -> Result<Option<Since>, Error> {
        // A paused settings change's pause is its step in the changelog,
        // on its own branch.
        let step = if self.pausing(record, change) {
            plan::PAUSE_STEP
        } else {
            change.step.as_str()
        };
        let Some((started, tries)) = record
            .changelog
            .get(&(self.cluster.clone(), change.entry.clone()))
            .and_then(|e| {
                let latest = e.steps.iter().rev().find(|s| s.id.as_str() == step)?;
                Some((latest.started_at, execute::tries(e, step)))
            })
        else {
            return Ok(None);
        };
        let checked = now();
        if !past(started, self.apply_within, checked)
            || self.models_waited(change.entry.as_str(), checked)
        {
            return Ok(None);
        }
        let branch = self.try_branch(&change.entry, step, tries);
        let since = match branch::branch(&self.host, &branch).await? {
            Branch::Merged(ChangeStatus {
                change: pull,
                merged_at: Some(at),
                ..
            }) => Since::Merged {
                change: pull.number,
                at,
            },
            _ => Since::Started(started),
        };
        // The time a pod of the step waited to pull Tenir's image does not
        // count: the step has its whole time again from the last such wait.
        if let Ok(waited) = self.pull_waited.lock()
            && let Some(seen) = waited.get(&(change.entry.clone(), step.to_owned()))
            && !past(*seen, self.apply_within, checked)
        {
            return Ok(None);
        }
        // Nor does the time that Tenir was off the cluster, when Argo CD
        // had no application of the record to apply.
        if let Some(followed) = self.followed_since().await
            && !past(followed, self.apply_within, checked)
        {
            return Ok(None);
        }
        Ok(past(since.at(), self.apply_within, checked).then_some(since))
    }

    /// Since when the GitOps engine has had the keeper's application, when
    /// it says.
    async fn followed_since(&self) -> Option<Timestamp> {
        let since = self.gitops.since(&self.app).await;
        since.ok().flatten().map(Timestamp::from_jiff)
    }

    /// Moves in `next` the components that roll with `pack`, and says so.
    fn roll_pools(
        &self,
        record: &Snapshot,
        pack: &Name,
        next: &mut Platform,
    ) -> Result<String, String> {
        let mut said = String::new();
        for moved in plan::rolling_with(
            record,
            &self.cluster,
            &self.packs,
            &self.inputs_now(),
            pack.as_str(),
        )? {
            said.push_str(&format!(
                " {} moves to {} with this one.",
                moved.name, moved.version
            ));
            if let Some(slot) = next.components.iter_mut().find(|c| c.name == moved.name) {
                *slot = moved;
            }
        }
        Ok(said)
    }

    /// Whether `change` is a removal whose files went first, that took too
    /// long, and that ops leave to the engine: it is waited for, and ops are
    /// not asked again.
    fn left_to_the_engine(
        &self,
        record: &Snapshot,
        component: &Component,
        change: &InChange,
    ) -> bool {
        self.packs
            .get(component.pack.as_str())
            .is_some_and(|pack| pack.leaves_first(component))
            && execute::waits_for_the_engine(record, &self.cluster, change)
    }

    /// Takes back the question about a removal whose files went first, once
    /// the engine has deleted everything after all: the removal then ends
    /// by itself.
    pub(crate) async fn over_meanwhile(
        &self,
        record: &Snapshot,
        head: &Revision,
        component: &Component,
    ) -> Result<Option<Status>, Error> {
        let leaves = self
            .packs
            .get(component.pack.as_str())
            .is_some_and(|pack| pack.leaves_first(component));
        let over = leaves
            && self
                .removed_for(component, head)
                .await
                .is_ok_and(|applied| applied.synced);
        if !over {
            return Ok(None);
        }
        let Some((id, decision)) = execute::holding(record, &self.cluster, &component.name) else {
            return Ok(None);
        };
        let why = format!("the removal of {} is over", component.name);
        self.withdraw(record, id, decision, why).await
    }

    /// What is so of the removal of `component`, whose files went first and
    /// which took too long, in sentences for ops. `why` is what the engine
    /// says of the application.
    async fn not_over(
        &self,
        record: &Snapshot,
        head: &Revision,
        component: &Component,
        pack: &Pack,
        why: &str,
    ) -> Result<String, Error> {
        // Its own objects are gone, and what is left is another
        // application's.
        if self.applied_for(component, head).await?.synced {
            let found = self
                .gitops
                .objects_applied(&self.models, &head.0, &[])
                .await
                .map_err(|e| Error::Engine(e.to_string()))?;
            let failed = found.operation_failed.as_deref();
            return Ok(execute::routes_left(component, failed, why));
        }
        // What it brought: its files as they were before the removal, but
        // for what the pack keeps.
        let mut before = record.clone();
        for c in before
            .platforms
            .get_mut(&self.cluster)
            .into_iter()
            .flat_map(|p| &mut p.components)
            .filter(|c| c.name == component.name)
        {
            c.change = None;
        }
        let tree =
            render_with(&before, record, &self.cluster, &self.packs, &ArgoCd).unwrap_or_default();
        let brought: Vec<ObjectRef> = pack
            .steps
            .install
            .iter()
            .flat_map(|step| step_objects(&tree, &self.cluster, &component.name, step))
            .filter(|object| !object.kept)
            .map(|object| build::object_ref(&object))
            .collect();
        match self
            .gitops
            .objects_applied(&self.serving_app, &head.0, &brought)
            .await
        {
            Ok(found) => Ok(execute::not_over(
                component,
                found.left.as_deref().filter(|_| !brought.is_empty()),
                found.operation_failed.as_deref(),
                why,
            )),
            Err(tenir_cluster::Error::Missing(_)) => Ok(execute::nothing_deletes(component)),
            Err(e) => Err(Error::Engine(e.to_string())),
        }
    }

    /// Runs the step under way again once ops answered `retry` to the
    /// failure of its last try. A Job whose manifest stays the same never
    /// runs again, so a first pull request sets `rerun`, which takes the
    /// step's Jobs out of the tree. Once the GitOps engine has applied it,
    /// which deletes them, a second clears it, which brings them back as they
    /// were, and starts the step's next try. A step without a Job goes to the
    /// second at once. The gate judges both as the step itself. `None` when
    /// the step does not run again.
    async fn run_again(
        &self,
        record: &Snapshot,
        head: &Revision,
        platform: &Platform,
        component: &Component,
        change: &InChange,
        tries: usize,
    ) -> Result<Option<Status>, Error> {
        let Some(mut entry) = record
            .changelog
            .get(&(self.cluster.clone(), change.entry.clone()))
            .cloned()
        else {
            return Ok(None);
        };
        let id = &change.entry;
        let step = change.step.as_str();
        let mut taken_back = false;
        if !change.rerun {
            let failed = execute::last_try_failed(&entry, step);
            let asked = execute::failed_decision_id(id, step, tries);
            let retried = record.decisions.iter().any(|(d, decision)| {
                d.as_str() == asked
                    && decision
                        .answer
                        .as_ref()
                        .is_some_and(|a| a.option.as_str() == "retry")
            });
            // It was over when Tenir took the question back, and is not any
            // more: it has its time again, and then ops are asked.
            taken_back = !retried
                && self.left_to_the_engine(record, component, change)
                && execute::taken_back(record, change, tries)
                    .is_some_and(|at| past(at, self.apply_within, now()))
                && !self.applied_for(component, head).await?.synced;
            if !(failed && (retried || taken_back)) {
                return Ok(None);
            }
        }
        let pack = self.packs.get(component.pack.as_str()).ok_or_else(|| {
            Error::Change(format!("this release carries no {} pack", component.pack))
        })?;
        let steps = execute::phase_steps(pack, change.phase, &component.version);
        let Some(index) = steps.iter().position(|s| s.id.as_str() == step) else {
            return Err(Error::Change(format!(
                "{step} is not one of the pack's steps"
            )));
        };
        let pack_step = steps[index];
        // A try of a step that pauses for a roll, or rolls, waits for every
        // team's session driver as the step's first pull request did:
        // nothing of it opens before, and its pull request merges only
        // while they lead (`restarts_on_merge`). Ops already answered, so
        // the wait has no end of its own.
        if opens_a_roll(&steps, index) {
            let paused = if change.paused {
                self.paused_words(record, change).await
            } else {
                "Nothing is paused.".to_owned()
            };
            if let Some(status) = self
                .drivers_wait(
                    record,
                    platform,
                    &format!(
                        "The try of the {step} step of {} that ops asked for",
                        component.name
                    ),
                    &paused,
                    Overdue::Retried,
                )
                .await
            {
                return Ok(Some(status));
            }
        }
        let mut next = platform.clone();
        let Some(slot) = next
            .components
            .iter_mut()
            .find(|c| c.name == component.name)
            .and_then(|c| c.change.as_mut())
        else {
            return Ok(None);
        };
        let jobs = execute::step_jobs(record, &self.cluster, &component.name, pack_step);
        if !change.rerun && !jobs.is_empty() {
            slot.rerun = true;
            let title = format!(
                "{}: the {step} step again, its Jobs deleted first",
                entry.summary
            );
            let body = format!(
                "Ops answered retry to the failed {step} step. A Job whose manifest stays the same never runs again, so this pull request takes the step's Jobs out of the tree, and Argo CD deletes them: {}. Once Argo CD has applied it, the next pull request brings them back as they were, and they run anew.",
                jobs.join(", ")
            );
            return self
                .open(
                    record,
                    Transition {
                        platform: next,
                        entry: (id.clone(), entry),
                        closes: None,
                        decision: None,
                        branch: format!("{}{id}-{step}-rerun-{}", self.branch_prefix, tries + 1),
                        title,
                        body,
                    },
                )
                .await
                .map(Some);
        }
        let body = if change.rerun {
            // The Jobs come back only once the engine has deleted them:
            // brought back before, they would stay as they ended.
            let applied = self.applied_for(component, head).await?;
            if !applied.synced {
                return Ok(Some(Status::Applying {
                    revision: head.0.clone(),
                    why: format!(
                        "the {step} step runs again once the GitOps engine has deleted its Jobs: {}",
                        applied.message.unwrap_or_else(|| "not applied yet".into())
                    ),
                }));
            }
            format!(
                "Argo CD has deleted the {step} step's Jobs. This pull request brings them back as they were, so that they run anew, and the step's checks run again."
            )
        } else if pack_step.action == Some(Action::PauseRuns) {
            format!(
                "Ops answered retry to the failed {step} step, whose undo lifted the pause. This pull request pauses every task's schedule again: the keeper waits for the runs in flight to end, and the upgrade goes on from there. The schedules resume at its end."
            )
        } else if taken_back {
            format!(
                "Tenir took back its question about the {step} step, since the removal of {} was over. Argo CD does not have it in sync now, so the step has its time again, and then Tenir asks again.",
                component.name
            )
        } else {
            format!("Ops answered retry to the failed {step} step: its checks run again.")
        };
        slot.rerun = false;
        // The step's own effect on the marker comes back with its try: a
        // pause whose undo lifted it pauses again.
        upgrade::opening(slot, pack_step.action);
        let n = tries + 1;
        entry.steps.push(changelog::started(
            &PlannedStep {
                id: step.to_owned(),
                class: pack_step.class,
                undo: pack_step.undo,
            },
            now(),
        ));
        let title = format!("{}: the {step} step, try {n}", entry.summary);
        self.open(
            record,
            Transition {
                platform: next,
                entry: (id.clone(), entry),
                closes: None,
                decision: None,
                branch: self.try_branch(id, step, n),
                title,
                body,
            },
        )
        .await
        .map(Some)
    }

    async fn continue_change(
        &self,
        record: &Snapshot,
        head: &Revision,
        platform: &Platform,
        component: &Component,
    ) -> Result<Status, Error> {
        let change = component.change.clone().expect("a change under way");
        // A paused settings change is at its pause step in the changelog,
        // while its marker names the pack's step it goes through.
        let pausing = self.pausing(record, &change);
        let at_step = if pausing {
            plan::PAUSE_STEP
        } else {
            change.step.as_str()
        };
        let tries = record
            .changelog
            .get(&(self.cluster.clone(), change.entry.clone()))
            .map_or(1, |e| execute::tries(e, at_step));
        // A step that failed waits for its change to reach ops, before
        // anything else of the change moves.
        let undo = format!(
            "{}{}-undo-{}{}",
            self.branch_prefix,
            change.entry,
            at_step,
            execute::try_suffix(tries)
        );
        match self.closed.branch(&self.host, &undo).await? {
            Branch::Open(found) if self.may_merge(record, &found) => {
                let revision = self.host.merge(&found.change).await?;
                return Ok(Status::Merged {
                    change: found.change.number,
                    revision: revision.0,
                });
            }
            // Built again below, on main's head, once the step's checks
            // are looked at again.
            Branch::Open(found) if self.rebuilds(&found) => {}
            Branch::Open(found) => return Ok(self.waiting(found).await),
            Branch::Closed(found) => {
                let n = found.change.number;
                let status = Status::declined(found.title, n);
                // A paused settings change's schedules stay paused while
                // that pull request is closed, and so do an upgrade's whose
                // pause failed, since that pull request is its undo, which
                // lifts the pause: the status says so.
                let upgrade_pause = !plan::is_settings(change.entry.as_str())
                    && change.paused
                    && self.lifts_pause_at(component, &change);
                if upgrade_pause {
                    let words = self.paused_words(record, &change).await;
                    let lifts = format!(
                        "#{n} records the failed {at_step} step, lifts that pause and asks ops what to do, and it was closed without a merge, so the schedules stay paused and {}'s upgrade stays at its {at_step} step: reopen #{n}. Once it merges, the schedules go on, and ops' answer either pauses them again or ends the upgrade there.",
                        component.name
                    );
                    return Ok(match status {
                        Status::Declined {
                            title,
                            change,
                            way_back,
                        } => Status::Declined {
                            title,
                            change,
                            way_back: format!("{words} {lifts} {way_back}"),
                        },
                        other => other,
                    });
                }
                if !(plan::is_settings(change.entry.as_str()) && change.paused) {
                    return Ok(status);
                }
                let lifts = if pausing {
                    format!(
                        "#{n} lifts that pause, and it was closed without a merge, so the schedules stay paused: reopen #{n}, and the pause lifts when it merges."
                    )
                } else {
                    format!(
                        "#{n} records the failed {at_step} step and asks ops what to do, and it was closed without a merge, so the schedules stay paused: reopen #{n}. Once it merges, ops' answer either runs the step again or lifts the pause."
                    )
                };
                let words = self.paused_words(record, &change).await;
                return Ok(match status {
                    Status::Declined {
                        title,
                        change,
                        way_back,
                    } => Status::Declined {
                        title,
                        change,
                        way_back: format!("{words} {lifts} {way_back}"),
                    },
                    other => other,
                });
            }
            Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
        }
        if !pausing
            && let Some(status) = self
                .lift_left_pause(record, platform, component, &change, tries)
                .await?
        {
            return Ok(status);
        }
        if let Some(status) = self
            .end_left_upgrade(record, component, &change, tries)
            .await?
        {
            return Ok(status);
        }
        if let Some(status) = self
            .run_again(record, head, platform, component, &change, tries)
            .await?
        {
            return Ok(status);
        }
        let applied = self.removed_for(component, head).await?;
        // A removal whose files went first is over once the engine has
        // deleted everything: the health of what else its application holds
        // is none of its own.
        let leaves = self
            .packs
            .get(component.pack.as_str())
            .is_some_and(|pack| pack.leaves_first(component));
        let wanted = if leaves {
            "synced"
        } else {
            "synced and healthy"
        };
        let mut why_not = String::new();
        let mut checks = Vec::new();
        if applied.synced && (applied.healthy || leaves) {
            checks.push(CheckRecord {
                name: "applied".into(),
                result: CheckResult::Passed,
                at: now(),
                evidence: format!("the GitOps engine applied {}: {wanted}", head.0),
            });
        } else {
            // Waiting has an end: the time the step's objects have, from
            // when its change reached main.
            let why = applied.message.unwrap_or_else(|| "not applied yet".into());
            // A pod of the step that waits to pull Tenir's image under the
            // charter's pull Secret keeps the step from being applied, and
            // is said first, the engine's words after it. While the registry
            // refuses the caller (or the cause is not known yet), the step
            // waits until the pull succeeds and its time to apply does not
            // run; for any other cause, the time runs.
            let wait = if pausing {
                None
            } else {
                self.pull_waiting(component, &change).await
            };
            let said = match &wait {
                Some(w) => format!("{}: {}; the GitOps engine: {why}", w.name, w.evidence),
                None => why.clone(),
            };
            if wait
                .as_ref()
                .is_some_and(|w| w.result != CheckResult::Failed)
            {
                return Ok(Status::Applying {
                    revision: head.0.clone(),
                    why: said,
                });
            }
            let since = if self.left_to_the_engine(record, component, &change) {
                None
            } else {
                self.late(record, &change).await?
            };
            let Some(since) = since else {
                return Ok(Status::Applying {
                    revision: head.0.clone(),
                    why: said,
                });
            };
            checks.push(CheckRecord {
                name: "applied".into(),
                result: CheckResult::Failed,
                at: now(),
                evidence: format!(
                    "the GitOps engine did not report {} {wanted} within {}m of {since}: {why}",
                    head.0,
                    self.apply_within.as_secs() / 60
                ),
            });
            why_not = why;
        }
        let pack = self.packs.get(component.pack.as_str()).ok_or_else(|| {
            Error::Change(format!("this release carries no {} pack", component.pack))
        })?;
        let steps = execute::phase_steps(pack, change.phase, &component.version);
        let index = steps
            .iter()
            .position(|s| s.id == change.step)
            .ok_or_else(|| {
                Error::Change(format!("{} is not one of the pack's steps", change.step))
            })?;
        let step = steps[index];
        let unapplied = checks.iter().any(|c| c.result == CheckResult::Failed);
        // A settings change that paused the schedules waits for the runs in
        // flight, as an upgrade's pause step does, before its new settings
        // reach the cluster. A pause that Argo CD did not apply in time, or
        // a wait that fails, fails the step as an upgrade's does, and
        // reaches ops.
        if pausing && unapplied {
            return self
                .pause_failed(record, head, platform, component, &change, checks)
                .await;
        }
        if pausing {
            let adapters = upgrade::ax::Adapters {
                trials: self.trials.as_deref(),
                scenarios: self.scenarios.as_deref(),
                runs: self.runs.as_deref(),
            };
            let (acted, _) = upgrade::ax::act(
                adapters,
                Action::PauseRuns,
                record,
                &self.cluster,
                platform,
                &change,
                &BTreeMap::new(),
            )
            .await;
            return match acted {
                upgrade::Acted::Done(evidence) => {
                    self.bring_settings(record, head, platform, component, &change, step, evidence)
                        .await
                }
                // Nothing of the pool reached the cluster yet: the schedules
                // stay paused, and the keeper says why it waits and since
                // when they are paused.
                upgrade::Acted::Waiting(why) => Ok(Status::Checking {
                    component: component.name.to_string(),
                    step: plan::PAUSE_STEP.into(),
                    why: format!("{why}. {}", self.paused_words(record, &change).await),
                }),
                upgrade::Acted::Failed(why) => {
                    checks.push(CheckRecord {
                        name: upgrade::name(Action::PauseRuns).into(),
                        result: CheckResult::Failed,
                        at: now(),
                        evidence: why,
                    });
                    self.pause_failed(record, head, platform, component, &change, checks)
                        .await
                }
            };
        }
        let mut wrapped_now = BTreeMap::new();
        if !unapplied && let Some(action) = step.action {
            let adapters = upgrade::ax::Adapters {
                trials: self.trials.as_deref(),
                scenarios: self.scenarios.as_deref(),
                runs: self.runs.as_deref(),
            };
            let left_out = if action == Action::ProveWorkloads {
                match self
                    .left_out_of_the_upgrade(record, platform, &change)
                    .await?
                {
                    Ok(left_out) => left_out,
                    Err(why) => {
                        return Ok(Status::Checking {
                            component: component.name.to_string(),
                            step: step.id.to_string(),
                            why,
                        });
                    }
                }
            } else {
                BTreeMap::new()
            };
            let (acted, wrapped) = upgrade::ax::act(
                adapters,
                action,
                record,
                &self.cluster,
                platform,
                &change,
                &left_out,
            )
            .await;
            let result = match acted {
                upgrade::Acted::Waiting(why) => {
                    return Ok(Status::Checking {
                        component: component.name.to_string(),
                        step: step.id.to_string(),
                        why,
                    });
                }
                upgrade::Acted::Done(evidence) => (CheckResult::Passed, evidence),
                upgrade::Acted::Failed(evidence) => (CheckResult::Failed, evidence),
            };
            wrapped_now = wrapped;
            checks.push(CheckRecord {
                name: upgrade::name(action).into(),
                result: result.0,
                at: now(),
                evidence: result.1,
            });
        }
        // A paused settings change of the pool ends only once every worker
        // is the new one, as an upgrade of the pool does: the step's own
        // check passes while the old workers are still ready.
        let rolled;
        let step = if plan::is_settings(change.entry.as_str()) && change.paused {
            rolled = settings_step(step, component);
            &rolled
        } else {
            step
        };
        if !unapplied {
            checks.extend(
                self.checker
                    .check(&self.cluster, component, pack, step)
                    .await,
            );
        } else {
            checks.extend(
                self.checker
                    .tried(&self.cluster, component, pack, step)
                    .await,
            );
        }
        let mut failed = checks.iter().any(|c| c.result == CheckResult::Failed);
        if !failed && let Some(unknown) = checks.iter().find(|c| c.result != CheckResult::Passed) {
            let mut why = format!("{}: {}", unknown.name, unknown.evidence);
            if plan::is_settings(change.entry.as_str()) && change.paused {
                why = format!("{why}. {}", self.paused_words(record, &change).await);
            }
            return Ok(Status::Checking {
                component: component.name.to_string(),
                step: step.id.to_string(),
                why,
            });
        }
        // A step that rolls the worker pools waits for every team's session
        // driver to lead, and so does the step that pauses the schedules for
        // it: the drivers were asked before the change started, and are
        // asked again for a driver lost in the middle. A driver lost between
        // the pause and the roll holds the roll with the schedules paused:
        // the status says so, and since when. Once that wait is overdue,
        // this step fails as a step that cannot go on, with the drivers'
        // check as its reason: a decision asks ops, and nothing rolls by
        // itself. An upgrade's pause that fails so is undone by its revert,
        // which lifts the pause while ops decide. When the checker read
        // that every team's driver leads, the step's evidence says so, so
        // that the change itself shows that the step after it opened with
        // the drivers leading; a platform with no placed agent asks nothing
        // and says nothing.
        let drivers = if !failed
            && let Some(following) = steps.get(index + 1)
            && opens_a_roll(&steps, index + 1)
        {
            match self.drivers_seen(platform).await {
                Some(down) => Some((following, down)),
                // Said only from a read: a checker that does not ask says
                // nobody is down without knowing it.
                None => {
                    if self.checker.reads_drivers()
                        && let Some(led) = drivers_led(platform, &following.id, &component.name)
                    {
                        checks.push(led);
                    }
                    None
                }
            }
        } else {
            None
        };
        if let Some((following, down)) = drivers {
            if !down.late {
                let paused = if change.paused {
                    self.paused_words(record, &change).await
                } else {
                    String::new()
                };
                let fails = format!("the {} step of {}", step.id, component.name);
                return Ok(self
                    .drivers_status(
                        record,
                        &down,
                        &format!("The {} step of {}", following.id, component.name),
                        &paused,
                        Overdue::Fails(&fails),
                    )
                    .await);
            }
            // A step that fails here undoes by restoring, and `retry` runs
            // it again, but for an upgrade's pause, whose revert lifts the
            // pause while ops decide.
            let then = if lifts_pause(&change, step, &steps) {
                format!("{DRIVERS_UPGRADE_PAUSE_LIFTS} {DRIVERS_MEND}, which pauses them again")
            } else if change.paused {
                format!(
                    "Every task's schedule stays paused while ops decide, and answering leave keeps them paused. {DRIVERS_MEND}"
                )
            } else {
                format!("Nothing is paused. {DRIVERS_MEND}")
            };
            checks.push(self.drivers_check(&down, &then));
            failed = true;
        }
        let passed = !failed;
        let mut entry = record
            .changelog
            .get(&(self.cluster.clone(), change.entry.clone()))
            .cloned()
            .ok_or_else(|| {
                Error::Change(format!("the changelog entry {} is missing", change.entry))
            })?;
        let mut next = platform.clone();
        let at = now();
        let prefix = &self.branch_prefix;
        let id: &Id = &change.entry;
        if passed {
            // Its last try failed, and the engine went on: that it is gone
            // now is a try of its own.
            if leaves && execute::last_try_failed(&entry, step.id.as_str()) {
                entry.steps.push(changelog::started(
                    &PlannedStep {
                        id: step.id.to_string(),
                        class: step.class,
                        undo: step.undo,
                    },
                    at,
                ));
            }
            changelog::finish(
                &mut entry,
                step.id.as_str(),
                StepResult::Passed,
                checks,
                &head.0,
                at,
            );
            let slot = next
                .components
                .iter_mut()
                .find(|c| c.name == component.name)
                .expect("the component");
            if let Some(following) = steps.get(index + 1) {
                // The next step is the new release's to render: its keeper,
                // which the passed step started, continues from here.
                if !following.by_current
                    && change
                        .target
                        .as_deref()
                        .is_some_and(|t| t != pack.pin.version())
                {
                    return Ok(Status::Checking {
                        component: component.name.to_string(),
                        step: following.id.to_string(),
                        why: format!(
                            "{} moves to {}, whose keeper continues from the changelog entry",
                            component.name,
                            change.target.as_deref().unwrap_or_default()
                        ),
                    });
                }
                entry.steps.push(changelog::started(
                    &PlannedStep {
                        id: following.id.to_string(),
                        class: following.class,
                        undo: following.undo,
                    },
                    at,
                ));
                if let Some(c) = slot.change.as_mut() {
                    c.step = following.id.clone();
                    c.wrapped.extend(wrapped_now);
                    upgrade::opening(c, following.action);
                }
                if component.pack.as_str() == "tenir" && !following.by_current {
                    next.release = self_update::this_release(&self.packs);
                }
                let mut body = format!("The {} step passed its checks.", step.id);
                if following.action == Some(Action::RollPools) {
                    match self.roll_pools(record, &component.pack, &mut next) {
                        Ok(moved) => body.push_str(&moved),
                        Err(why) => {
                            return Ok(Status::Checking {
                                component: component.name.to_string(),
                                step: following.id.to_string(),
                                why,
                            });
                        }
                    }
                }
                let title = format!("{}: the {} step", entry.summary, following.id);
                return self
                    .open(
                        record,
                        Transition {
                            platform: next,
                            entry: (id.clone(), entry),
                            closes: None,
                            decision: None,
                            branch: self.step_branch(id, following.id.as_str()),
                            title,
                            body,
                        },
                    )
                    .await;
            }
            match change.phase {
                Phase::Remove => {
                    next.components.retain(|c| c.name != component.name);
                    // Nobody is left to tell those who can call no more.
                    if component.pack.as_str() == tenir_packs::needs::MODEL_DOOR {
                        next.retired_models.clear();
                        next.former_callers.clear();
                    }
                }
                Phase::Upgrade => {
                    if let Some(target) = &change.target {
                        slot.version = target.clone();
                    }
                    slot.change = None;
                }
                Phase::Install => slot.change = None,
            }
            if change.switched {
                let mut wrapped = change.wrapped.clone();
                wrapped.extend(wrapped_now);
                for placed in &mut next.workloads {
                    if let Some(image) = wrapped.get(&placed.workload.to_string()) {
                        placed.image = image.clone();
                    }
                }
            }
            changelog::close(&mut entry, Outcome::Done);
            let done = (id.clone(), entry);
            if let Some(status) = self.start_after(record, &next, &done).await? {
                return Ok(status);
            }
            let (_, entry) = done;
            let title = format!("{}: done", entry.summary);
            return self
                .open(
                    record,
                    Transition {
                        platform: next,
                        entry: (id.clone(), entry),
                        closes: None,
                        decision: None,
                        branch: format!("{prefix}{id}-done"),
                        title,
                        body: "Every step passed its checks.".into(),
                    },
                )
                .await;
        }
        let evidence: Vec<String> = checks
            .iter()
            .filter(|c| c.result != CheckResult::Passed)
            .map(|c| format!("{}: {}", c.name, c.evidence))
            .collect();
        let evidence = evidence.join("; ");
        let drivers_failed = drivers_failed(&checks);
        changelog::finish(
            &mut entry,
            step.id.as_str(),
            StepResult::Failed,
            checks,
            &head.0,
            at,
        );
        let jobs = execute::step_jobs(record, &self.cluster, &component.name, step);
        let mut decision = execute::failed_decision(
            &self.cluster,
            component,
            change.phase,
            step.id.as_str(),
            &jobs,
            &evidence,
            at,
        );
        if pack.leaves_first(component) {
            let minutes = self.apply_within.as_secs() / 60;
            let state = self
                .not_over(record, head, component, pack, &why_not)
                .await?;
            execute::already_leaving(&mut decision, component, &state, minutes);
        }
        // A paused settings change keeps the schedules paused while ops
        // decide: its decision and its pull request say so.
        let paused = if plan::is_settings(change.entry.as_str()) && change.paused {
            let words = self.paused_words(record, &change).await;
            decision.question = format!("{} {words}", decision.question);
            // A settings change's words, not an upgrade's: the version does
            // not move. `leave` lifts the pause (`lift_left_pause`).
            let name = &component.name;
            if let [_, leave] = decision.options.as_mut_slice() {
                leave.summary = format!("Lift the pause, and leave {name} as it is now.");
                leave.cost = format!(
                    "The schedules go on before every worker is the new one. Tenir does not roll the workers back: {name} keeps the settings this change brought, and the plan goes on from them."
                );
            }
            decision.fallback = format!(
                "The schedules stay paused, and {name}'s change stays at its {} step.",
                step.id
            );
            format!(" {words}")
        } else if lifts_pause(&change, step, &steps) {
            // An upgrade's pause: its revert lifts the pause, and the
            // upgrade stays open at this step while ops decide (below).
            let words = self.paused_words(record, &change).await;
            let name = &component.name;
            let target = change.target.as_deref().unwrap_or_default();
            let before: Vec<&str> = steps[..index].iter().map(|s| s.id.as_str()).collect();
            decision.question = format!(
                "{} {words} This pull request lifts that pause, so the schedules go on while ops decide, and {name}'s upgrade stays at its {} step.",
                decision.question, step.id
            );
            let (stays, ends) = if before.is_empty() {
                (
                    format!(
                        "Nothing of the upgrade has changed the cluster yet, so nothing of it stays: {name} stays at {}, as it was before the upgrade.",
                        component.version
                    ),
                    "the upgrade is taken back whole",
                )
            } else {
                (
                    format!(
                        "What the {} step{} moved stays at {target}, as {} left it, and every other part of {name} stays at {}: those steps undo by restoring, which Tenir does not do by itself, so no answer takes them back. The platform's check reads {name} as it is.",
                        words_list(&before),
                        if before.len() == 1 { "" } else { "s" },
                        if before.len() == 1 {
                            "its Job"
                        } else {
                            "their Jobs"
                        },
                        component.version
                    ),
                    "the upgrade ends at this step",
                )
            };
            if let [retry, leave] = decision.options.as_mut_slice() {
                retry.summary = "Pause the schedules and wait for the runs again.".into();
                retry.cost = "The schedules pause again until the runs in flight end, and the upgrade goes on from this step; they resume at its end.".into();
                leave.summary = format!("End {name}'s upgrade here.");
                leave.cost = format!(
                    "The cluster's tree goes back to the commit where the upgrade began, with anything else merged under it since, which its pull request names, and {ends}. {stays} Tenir does not plan the move to {target} again; a later release that pins another version plans a new move."
                );
            }
            decision.fallback = format!(
                "The schedules go on, and {name}'s upgrade stays at its {} step.",
                step.id
            );
            format!(
                " This pull request lifts the pause, so every task's schedule goes on, and {name}'s upgrade stays at its {} step while ops decide.",
                step.id
            )
        } else {
            String::new()
        };
        // The keeper counts a driver that was seen without a leader again
        // only once it has led for `drivers_lead_for`, so a retry before
        // then fails at once: the decision says what to wait for.
        // A try of a step that pauses for a roll, or rolls, waits for the
        // drivers instead (`run_again`).
        if drivers_failed && let Some(retry) = decision.options.first_mut() {
            let words = if opens_a_roll(&steps, index) {
                DRIVERS_RETRY_WAITS
            } else {
                DRIVERS_RETRY
            };
            retry.cost = format!("{} {words}", retry.cost);
        }
        let decision_id = Id::new(execute::failed_decision_id(id, step.id.as_str(), tries))
            .map_err(|e| Error::Change(e.to_string()))?;
        let undo_branch = format!(
            "{prefix}{id}-undo-{}{}",
            step.id,
            execute::try_suffix(tries)
        );
        // A step that a revert undoes goes back: an install takes the
        // component out, and a removal leaves it as it was. An upgrade that a
        // revert undoes throughout goes back whole: the change clears, so the
        // component renders at its old version, with its old images and its
        // schedules running. Other upgrades' steps, AX's and Agent
        // Substrate's from their backup on, undo by restoring, which this
        // release cannot render.
        //
        // No undo here restarts the pool's workers, so none waits for the
        // drivers: the steps that roll them (`worker-pools`, the pool's own
        // `pool` step, a settings change's step that brings its settings)
        // undo by restoring, which renders nothing, and a revert of a step
        // before them (a pause, or an earlier step of Agent Substrate's)
        // leaves the pool as it is. A repair's revert can, and waits.
        if step.undo == tenir_record::UndoKind::Revert {
            let whole = steps
                .iter()
                .all(|s| s.undo == tenir_record::UndoKind::Revert);
            let mut closes = true;
            match change.phase {
                Phase::Install => next.components.retain(|c| c.name != component.name),
                Phase::Upgrade if step.by_current => {
                    // The release the component is at rendered this step, so
                    // it renders the component as it was where the move began.
                    if let Some(from) = &change.from {
                        let (before, _) = self.source.record(&Revision(from.clone())).await?;
                        if let (Some(old), Some(slot)) = (
                            before
                                .platforms
                                .get(&self.cluster)
                                .and_then(|p| p.component(component.name.as_str()))
                                .cloned(),
                            next.components
                                .iter_mut()
                                .find(|c| c.name == component.name),
                        ) {
                            *slot = old;
                        }
                    }
                }
                Phase::Upgrade => {
                    if whole && let Some(from) = &change.from {
                        let (to, _) = self.source.record(&Revision(from.clone())).await?;
                        changelog::close(&mut entry, Outcome::Undone);
                        let title =
                            format!("{}: the {} step failed its checks", entry.summary, step.id);
                        let t = Transition {
                            platform: next,
                            entry: (id.clone(), entry),
                            closes: None,
                            decision: Some((decision_id, decision)),
                            branch: undo_branch.clone(),
                            title,
                            body: format!(
                                "The {} step failed its checks: {evidence}. The whole upgrade is reverted: the cluster's tree goes back to {from}, as it was committed there.",
                                step.id
                            ),
                        };
                        let files = execute::reverted_files(record, &self.cluster, &to, &t);
                        let change = tenir_githost::NewChange {
                            branch: t.branch.clone(),
                            title: t.title.clone(),
                            body: t.body.clone(),
                            files,
                        };
                        return self.open_built(record, t, change).await;
                    }
                    // Any other upgrade takes back this step alone: its
                    // revert, and the change stays open at it, with its
                    // entry, until ops answer. Such a step is an upgrade's
                    // pause, and its revert lifts the pause, so the
                    // schedules go on meanwhile. Nothing else of the
                    // upgrade's marker moves: `retry` pauses again from it
                    // (`run_again`), and `leave` ends the upgrade there
                    // (`end_left_upgrade`).
                    closes = false;
                    if let Some(c) = next
                        .components
                        .iter_mut()
                        .find(|c| c.name == component.name)
                        .and_then(|c| c.change.as_mut())
                        && step.action == Some(Action::PauseRuns)
                    {
                        c.paused = false;
                    }
                }
                Phase::Remove => {
                    if let Some(slot) = next
                        .components
                        .iter_mut()
                        .find(|c| c.name == component.name)
                    {
                        slot.change = None;
                    }
                }
            }
            if closes {
                changelog::close(&mut entry, Outcome::Undone);
            }
        }
        // A patch was proposed when the step first failed, before main moved.
        if self.catching_up().is_none() {
            self.propose_patch(record, component, step.id.as_str(), &evidence)
                .await?;
        }
        let title = format!("{}: the {} step failed its checks", entry.summary, step.id);
        self.open(
            record,
            Transition {
                platform: next,
                entry: (id.clone(), entry),
                closes: None,
                decision: Some((decision_id, decision)),
                branch: undo_branch,
                title,
                body: format!(
                    "The {} step failed its checks: {evidence}.{paused}",
                    step.id
                ),
            },
        )
        .await
    }
}

/// The change before one that opens, which the same pull request closes.
pub(crate) struct Before {
    /// Its changelog entry, closed.
    pub entry: (Id, ChangelogEntry),
    /// The decision about it that nobody needs to answer any more.
    pub withdraws: Option<(Id, tenir_record::Decision)>,
    /// What the pull request says of it first.
    pub words: String,
    /// The change before, where the one that opens goes on from it on the
    /// same component: the commit that it began from stays.
    pub goes_on: Option<InChange>,
}

/// What a step's time to be applied runs from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Since {
    /// The merge of the step's pull request: when its change reached main.
    Merged { change: u64, at: Timestamp },
    /// The step's start, when the host knows of no merge of its pull
    /// request.
    Started(Timestamp),
}

impl Since {
    fn at(self) -> Timestamp {
        match self {
            Self::Merged { at, .. } | Self::Started(at) => at,
        }
    }
}

impl std::fmt::Display for Since {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Merged { change, at } => write!(f, "the step's merge (#{change} at {at})"),
            Self::Started(at) => write!(
                f,
                "the step's start ({at}), as no merge of its pull request was found"
            ),
        }
    }
}

/// Agent Substrate's check that its router lists what the record renders.
const ROUTER_CHECK: &str = "router-identities";

/// The check, in a step's changelog, about the session drivers before a
/// step that restarts the pool's workers: it fails a step inside a change
/// under way whose wait for the drivers is overdue, and passes, on a
/// platform with a placed agent, when every team's driver leads as the
/// step that restarts them opens.
pub const DRIVERS_CHECK: &str = "session-drivers";

/// The passed [`DRIVERS_CHECK`] of the step before `following`, a step of
/// `component` that restarts the pool's workers or pauses the schedules for
/// it, once every team with a placed agent has a session driver that leads:
/// `None` on a platform with no placed agent, which asks nothing about the
/// drivers.
fn drivers_led(platform: &Platform, following: &Name, component: &Name) -> Option<CheckRecord> {
    let teams: std::collections::BTreeSet<&str> = platform
        .agents
        .iter()
        .map(|a| a.workload.team.as_str())
        .collect();
    if teams.is_empty() {
        return None;
    }
    let teams: Vec<&str> = teams.into_iter().collect();
    Some(CheckRecord {
        name: DRIVERS_CHECK.into(),
        result: CheckResult::Passed,
        at: now(),
        evidence: format!(
            "{DRIVERS_LED} {}, so the {following} step of {component} opens",
            teams.join(", ")
        ),
    })
}

/// How the passed [`DRIVERS_CHECK`] begins: the teams follow it.
pub const DRIVERS_LED: &str = "every team with a placed agent has a session driver that leads:";

/// How Tenir's comment begins on a pull request of its own whose merge it
/// holds for the session drivers: such a pull request merges only on the
/// main it was made on, and while it is the plan's step
/// (`close_moved_hold`).
const HELD_MERGE: &str = "Tenir holds the merge of this pull request";

/// What becomes of a pull request held for the drivers when main moves
/// past it, or the plan changes under it (`close_moved_hold`).
const HELD_MOVED: &str = "It merges only on the main it was made on, and while it is the plan's step: if main moves past it meanwhile, as a release of Tenir or a workload's coming-off can move it, Tenir closes it and opens the step again from main as it is, and if the plan no longer leads to it, Tenir closes it and opens it again only if the record leads to it again. The approval given to it does not carry over.";

/// What a merge by hand of a pull request held for the drivers does, as
/// Tenir says it on that pull request. The gate does not read the cluster.
const HELD_BY_HAND: &str = "A person can still merge it by hand: it keeps its approval and its gate passed, since the gate does not read the cluster.";

/// What becomes of a pull request held inside a change under way when main
/// moves past it: there only a person's merge moves main.
const HELD_MOVED_UNDER_WAY: &str = "It merges only on the main it was made on: if a person's merge moves main past it meanwhile, Tenir closes it and opens the step again from main as it is once every team's driver leads, and the approval given to it does not carry over.";

/// What ops read of a wait for the drivers before a change starts.
const DRIVERS_BEFORE: &str = "Nothing of the change has begun and nothing is paused: it waits until every team's driver leads, whatever time passes, since only a team's driver saves the sessions on a worker that goes away. A release of Tenir and a workload's coming-off still move meanwhile. Ops can also take the change away: if its first pull request is open, closing it declines the change, and for an upgrade, a pin of the component in the charter at the version it runs holds the upgrade back; a settings change of the pool has no pin. An agent cannot be taken off yet, so for a team whose driver cannot be brought back the way out is to mend the driver, its pods and the Lease tenir-session-driver in the team's runs namespace: the keeper then goes on by itself.";

/// What becomes of the schedules when a paused settings change's pause step
/// fails for the drivers.
const DRIVERS_PAUSE_LIFTS: &str = "The pause step's undo lifts the pause, so every task's schedule goes on and the workers keep their settings.";

/// The way on after a step failed for the drivers, where `retry` runs it
/// again.
const DRIVERS_MEND: &str = "An agent cannot be taken off yet, so the way on is to mend the driver, its pods and the Lease tenir-session-driver in the team's runs namespace, and then answer retry";

/// What becomes of the schedules when an upgrade's pause step fails for the
/// drivers: its revert lifts the pause, and the upgrade stays at its pause
/// step while ops decide.
const DRIVERS_UPGRADE_PAUSE_LIFTS: &str = "The pause step's undo lifts the pause, so every task's schedule goes on while ops decide, and nothing of the pools has rolled.";

/// What ops read of a wait for the drivers before a try that they asked
/// for with `retry`, of a step that pauses for a roll or rolls.
const DRIVERS_RETRIED: &str = "Ops answered retry, so the step's try waits until every team's driver has led for a minute, whatever time passes: until then its pull request does not open, or does not merge if it is open, and nothing else of the platform moves. An agent cannot be taken off yet, so the way on is to mend the driver, its pods and the Lease tenir-session-driver in the team's runs namespace: the keeper then goes on by itself.";

/// What ops read of `retry` in a decision about a step that pauses for a
/// roll or rolls: its try waits for the drivers (`DRIVERS_RETRIED`).
const DRIVERS_RETRY_WAITS: &str = "A retry waits, opening nothing and pausing nothing, until every team's session driver has led again for a minute; mend the driver first.";

/// What ops read of `retry` in a decision about a step that failed for the
/// drivers: a driver seen without a leader counts again only once it has
/// led for a minute (`DRIVERS_LEAD_FOR`).
const DRIVERS_RETRY: &str = "Answer retry only once every team's session driver has led again for a minute: the keeper counts a driver seen without a leader again only then, so a retry before then fails again as soon as the step's checks run.";

/// What happens once a wait for the drivers is overdue.
#[derive(Clone, Copy)]
enum Overdue<'a> {
    /// Before a change starts: ops are told once, and its ways out move.
    Told,
    /// Inside a change under way: the step these words name fails.
    Fails(&'a str),
    /// A try that ops asked for with `retry`: nothing fails, since the step
    /// already did, and ops are told once.
    Retried,
}

/// Whether a failure of `step`, the step that the upgrade `change` is at,
/// lifts the upgrade's pause and leaves the change open at that step: an
/// upgrade's pause, undone by a revert, in an upgrade that does not go back
/// whole. A settings change's pause ends otherwise (`pause_failed`).
fn lifts_pause(change: &InChange, step: &Step, steps: &[&Step]) -> bool {
    change.phase == Phase::Upgrade
        && !plan::is_settings(change.entry.as_str())
        && !step.by_current
        && step.action == Some(Action::PauseRuns)
        && step.undo == tenir_record::UndoKind::Revert
        && !steps
            .iter()
            .all(|s| s.undo == tenir_record::UndoKind::Revert)
}

/// Names in words: "a", "a and b", "a, b and c".
fn words_list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Whether the drivers' check is among `checks`, failed.
fn drivers_failed(checks: &[CheckRecord]) -> bool {
    checks
        .iter()
        .any(|c| c.name == DRIVERS_CHECK && c.result == CheckResult::Failed)
}

/// What ops read of a wait for the drivers inside a change under way.
const DRIVERS_UNDER_WAY: &str = "This change is under way, so nothing else of the platform moves while it waits, neither a release of Tenir nor a workload's coming-off. An agent cannot be taken off yet: mend the driver, its pods and the Lease tenir-session-driver in the team's runs namespace, and the keeper goes on by itself.";

/// How many times the keeper posts one overdue wait for the drivers to
/// ops' webhook before it stops trying.
const DRIVERS_TELL_TRIES: u32 = 5;

/// What came of telling ops of an overdue wait for the drivers.
#[derive(Debug, Clone)]
enum Told {
    /// The webhook took the post, at this time.
    At(Timestamp),
    /// The posts failed, this many times, the last for `why`.
    Failed { tries: u32, why: String },
}

/// The teams whose session driver does not lead, as the keeper sees them.
struct DriversDown {
    names: Vec<String>,
    /// When this keeper first saw the earliest of them without a leader.
    since: Timestamp,
    /// What it read of each, with since when.
    said: Vec<String>,
    /// Whether the wait has lasted `drivers_within`.
    late: bool,
}

/// What the keeper saw of a team's session driver since it first saw it
/// without a leader.
#[derive(Debug, Clone, Copy)]
struct DriverSeen {
    /// When this keeper first saw it without a leader.
    since: Timestamp,
    /// When it was first seen to lead again, at the ticks since the last
    /// one that saw it not lead.
    leads_since: Option<Timestamp>,
}

/// A pull request whose merge restarts the pool's workers, as
/// `restarts_on_merge` finds it.
struct Restarts {
    /// Its step, in words.
    step: String,
    /// The change under way it is a step of, with the step that fails, in
    /// words, once its wait for the drivers is overdue: none for a try that
    /// ops asked for with `retry`, whose wait has no end of its own.
    under_way: Option<(InChange, Option<String>)>,
    /// Whether that change's schedules are paused.
    paused: bool,
    /// What its merge does.
    merge: Merge,
}

/// What the merge of a held pull request does, by its kind: what Tenir says
/// on it, and what a merge by hand does while a driver does not lead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Merge {
    /// It restarts the pool's workers: the pool's own upgrade, a roll, the
    /// step that brings a settings change's new settings, a settings change
    /// that does not pause, and a repair that reverts the pool.
    Restarts,
    /// It pauses every task's schedule for an upgrade's roll that follows.
    PausesUpgrade,
    /// It pauses every task's schedule for a settings change of the pool.
    PausesSettings,
    /// It starts a change that restarts the workers at a later step.
    Starts,
}

impl Merge {
    /// What it does, after "Tenir holds the merge of this pull request: ".
    fn does(self) -> &'static str {
        match self {
            Self::Restarts => "it restarts the worker pool's workers",
            Self::PausesUpgrade => {
                "it pauses every task's schedule for the upgrade's roll of the worker pool's workers, which follows it"
            }
            Self::PausesSettings => {
                "it pauses every task's schedule for a change of the worker pool's settings that restarts its workers"
            }
            Self::Starts => {
                "it starts a change that restarts the worker pool's workers at a later step"
            }
        }
    }

    /// What a merge by hand does while a team's driver does not lead.
    fn by_hand(self) -> &'static str {
        match self {
            Self::Restarts => {
                "Merged by hand, it restarts the workers while a team's session driver does not lead, and the sessions of that team lose what they wrote since their last save."
            }
            Self::PausesUpgrade => {
                "Merged by hand, it pauses every task's schedule while the roll after it is still held until every team's driver has led for a minute; if a team's driver does not lead within an hour of when Tenir first saw it down, the pause step fails and its undo lifts the pause."
            }
            Self::PausesSettings => {
                "Merged by hand, it pauses every task's schedule while the pull request that brings the new settings is still held until every team's driver has led for a minute; if a team's driver does not lead within an hour of when Tenir first saw it down, the pause step fails and its undo lifts the pause."
            }
            Self::Starts => {
                "Merged by hand, it starts the change: its steps go on until the one that pauses the schedules for its roll, which waits for every team's driver to lead; if a team's driver does not lead within an hour of when Tenir first saw it down, the step before that one fails, and the decision for a failed step asks ops what to do."
            }
        }
    }
}

/// Whether an open pull request of Tenir's may merge as far as the drivers
/// go.
enum MergeHold {
    /// Its merge waits for the drivers: `status` says why. `under_way` when
    /// it is a step of a change already under way.
    Held {
        status: Status,
        under_way: bool,
    },
    Free,
}

/// Whether a change of the door opens, waits on the router, or waited past
/// its time.
enum RouterWait {
    Open,
    Waits(Status),
    Late {
        /// The router's check, not passed.
        checks: Vec<CheckRecord>,
        since: Timestamp,
    },
}

/// What a change of the door is, and what it waits for of the router.
fn router_words(phase: Phase) -> (&'static str, &'static str) {
    if phase == Phase::Remove {
        ("removal", "no longer lists the door")
    } else {
        ("install", "lists the door")
    }
}

/// A planned change of a component, in words, as the wait for the drivers
/// names it.
fn planned_words(planned: &Planned) -> String {
    let what = match planned.phase {
        Phase::Install => "install",
        Phase::Upgrade => "upgrade",
        Phase::Remove => "removal",
    };
    format!("The {what} of {}", planned.component.name)
}

/// Whether opening `steps[at]` starts what restarts the pool's workers:
/// the step rolls the pools, or it pauses the schedules for a later step
/// that does.
fn opens_a_roll(steps: &[&Step], at: usize) -> bool {
    match steps.get(at).and_then(|s| s.action) {
        Some(Action::RollPools) => true,
        Some(Action::PauseRuns) => steps[at + 1..]
            .iter()
            .any(|s| s.action == Some(Action::RollPools)),
        _ => false,
    }
}

/// Whether `within` has gone by since `since`, at `now`.
fn past(since: Timestamp, within: std::time::Duration, now: Timestamp) -> bool {
    let within = i64::try_from(within.as_secs()).unwrap_or(i64::MAX);
    since.as_jiff().as_second().saturating_add(within) <= now.as_jiff().as_second()
}

/// A change of Tenir's that waits: on its gate, an approval or a person.
fn waiting_on(change: ChangeStatus) -> Status {
    Status::Waiting {
        change: change.change.number,
        title: change.title,
        gate: change.gate,
    }
}

/// The status's line for a settings change whose values ops left: they
/// answered `leave` in the decision `id` after a step of it failed. It says
/// which change, what waits on it and why, and what lets Tenir go on.
fn left_line(
    record: &Snapshot,
    cluster: &Name,
    settings: &plan::Settings,
    id: &Id,
    holds: &str,
) -> branch::ClosedLine {
    let name = &settings.component.name;
    let step = record
        .decisions
        .get(id)
        .and_then(|d| d.cause.rsplit('/').next())
        .unwrap_or("its");
    branch::ClosedLine {
        number: None,
        title: format!("Change {name}'s settings on {cluster}"),
        way_back: format!(
            "Ops answered leave in `decisions/{id}.yaml` after the {step} step of this change failed: {name} keeps the settings it has, and Tenir does not ask these values again. {holds} To take the answer back, ops remove that file from main in a pull request: Tenir then plans these values again, and asks again if a step fails again. Tenir also asks again, in a settings change of its own, as soon as the record asks other values of {name}."
        ),
        workload: None,
    }
}

/// The step a paused settings change of the pool goes through, with the
/// checks it ends on: the step's own, every worker the new one
/// (`workers-rolled`, as an upgrade of the pool waits on), and, when the
/// pool has a drain hook, the hook's Job completed first, since it patches
/// the workers' Deployment only once Argo CD has applied it.
fn settings_step(step: &Step, component: &Component) -> Step {
    let mut step = step.clone();
    let mut add = |id: &str| {
        let id = Name::new(id).expect("a check id is a name");
        if !step.checks.contains(&id) {
            step.checks.push(id);
        }
    };
    if component
        .parameters
        .get("preStopSeconds")
        .is_some_and(|p| !matches!(p, tenir_record::platform::Parameter::Text(t) if t.is_empty()))
    {
        add("hook-applied");
    }
    add("workers-rolled");
    step
}

/// The body of a settings change's pull request: what changes, with each
/// parameter's class and undo, and the words for ops. `agents` when the
/// platform has a placed agent.
fn settings_body(settings: &plan::Settings, agents: bool) -> String {
    let mut body = format!(
        "The accepted workloads change what `{}` should have. Tenir changes its parameters in `platform.yaml`, at the version it is at. The gate judges each by its own class; Argo CD applies the objects again, and runs again the Jobs that changed.\n",
        settings.component.name
    );
    for change in &settings.changes {
        body.push_str(&format!(
            "\n- `{}`: {} to {}, class `{}`, undone by `{}`",
            change.parameter,
            shown(change.from.as_ref()),
            shown(change.to.as_ref()),
            change.class,
            change.undo
        ));
    }
    body.push_str("\n\nFor ops:\n");
    for line in plan::settings_words(settings, agents) {
        body.push_str(&format!("\n- {line}"));
    }
    body
}

/// A parameter's value in a pull request's words: empty when absent.
fn shown(value: Option<&tenir_record::platform::Parameter>) -> String {
    use tenir_record::platform::Parameter;
    match value {
        None => "empty".into(),
        Some(Parameter::Text(t)) => format!("`{t}`"),
        Some(Parameter::Number(n)) => format!("`{n}`"),
        Some(other) => format!("`{other:?}`"),
    }
}

fn plan_body(planned: &Planned) -> String {
    let steps: Vec<String> = planned.steps.iter().map(|s| s.id.clone()).collect();
    format!(
        "{} {} in {} steps: {}.\n\n{}",
        planned.component.name,
        planned.component.version,
        steps.len(),
        steps.join(", "),
        planned.component.reason
    )
}

/// A card's body with the line that names the main it was made on, before
/// Tenir's mark.
fn with_main(body: &str, main_at: &tenir_githost::Revision) -> String {
    body.replacen(
        draft::DRAFTED,
        &format!(
            "{}\n{}",
            tenir_githost::drafted::main_mark(main_at),
            draft::DRAFTED
        ),
        1,
    )
}
