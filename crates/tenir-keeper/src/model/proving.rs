// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The proof of a placed version, on every tick: which Job of it starts, what
//! its results lead to, and what a team reads of it.
//!
//! What to do is read from the record and from the cluster each time, so a
//! keeper that starts again goes on where the last one was:
//!
//! - Which proof of the version it is comes from the changelog: one more than
//!   the last that is there ([`asked`]). Its Jobs carry that number.
//! - A Job stays on the cluster until the entry of its proof is in the record,
//!   with its result or with what it cost. So none is lost, and none is started
//!   twice: its name says the class and the try.
//! - Each proof ends in one change. It holds the entry, and with it the version
//!   that serves, or the server that is stopped and the question to the team.
//!   Until that change is merged, the same Jobs give the same one again.
//! - A result counts only while the record says what was proven. Once it says
//!   something else, the entry keeps what the proof cost, and the next begins.
//!
//! A team's proofs run one after the other, since its quota holds one: the time
//! of a Job runs while it waits for room. What waits for something else, such as
//! for ops, gives its place to the team's next model.

mod asked;
mod numbers;
mod week;

use std::collections::{BTreeMap, BTreeSet};

use k8s_openapi::api::batch::v1::Job;
use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::GitHost;
use tenir_packs::needs::MODEL_DOOR;
use tenir_packs::render::model::checkpoints_claim;
use tenir_packs::render::model_door::{HOST, models_namespace, routes_version};
use tenir_packs::render::model_proof::load::proven;
use tenir_packs::render::model_proof::{self, Plan, TOGETHER, TRIES, called};
use tenir_record::changelog::{ChangelogEntry, CheckRecord, CheckResult};
use tenir_record::charter::Charter;
use tenir_record::model::{ModelPhase, ModelVersion, PlacedModel};
use tenir_record::platform::Platform;
use tenir_record::snapshot::WorkloadDir;
use tenir_record::traffic::Traffic;
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::workload::Workload;
use tenir_record::{Decision, Id, Name, Snapshot};

use super::fetching::{End, end, has_ended, has_run, holds, label, name, only};
use super::on_cluster::{Fetches, OnCluster};
use super::place::{ASK, Leads, Next, PROVE, START, Seen, Step, as_accepted};
use super::proof::{
    Done, Failed, Kind, Proof, Ran, Said, Verdict, entry, entry_id, given_up, held, verdict,
};
use crate::checks::waits::quote;
use crate::execute::Checker;
use crate::{Keeper, RecordSource};
use asked::{About, Ends, Hours, about_hours, misses, recorded, spends, withdrawn};
pub(super) use asked::{Left, left};
use week::Room;

/// What a change of a proof does, for its status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Does {
    /// It asks ops for GPU time.
    Asks,
    /// It lets the callers in.
    Opens,
    /// It stops the server of a version that missed a promise.
    Misses,
    /// It stops the server of a version that Tenir could not measure.
    Untold,
    /// It writes down the cost of a proof whose results no longer count.
    Counts,
}

impl Does {
    /// What is true of the model before it, after `placed on <cluster>: `.
    pub(super) fn before(self) -> &'static str {
        match self {
            Self::Asks => "its server is ready, and ",
            Self::Opens => "it keeps what it promises, and ",
            Self::Misses => "it misses what it promises, and ",
            Self::Untold => "it is not proven, and ",
            Self::Counts => "what is to be proven has changed, and ",
        }
    }

    /// What it does, after `Tenir` or `#<n>`.
    pub(super) fn does(self) -> &'static str {
        match self {
            Self::Asks => "asks ops for the GPU time to prove it",
            Self::Opens => "opens it to its callers",
            Self::Misses => "takes its server down and asks its team",
            Self::Untold => "takes its server down and asks ops",
            Self::Counts => "writes down what its last proof took, before it proves it again",
        }
    }
}

/// What the status says of a model that serves, after the name of its
/// cluster. What its proof left out stands in the words of its entry.
pub(super) fn serves(record: &Snapshot, cluster: &Name, model: &PlacedModel) -> String {
    let serving = |v: &&ModelVersion| v.phase == ModelPhase::Serving;
    let proof = model.versions.iter().find(serving);
    let proof = proof.and_then(|v| asked::proven_by(record, cluster, model, v));
    let proof = proof.map_or_else(String::new, |said| format!(". By its proof, {said}"));
    format!(
        "it serves its callers on {cluster}, at `https://{HOST}/{}/{}/v1`, and Tenir keeps it{proof}",
        model.team, model.name
    )
}

/// A Job of a proof on the cluster.
#[derive(Debug)]
struct Of<'a> {
    job: &'a Job,
    /// Which version it calls: `<team>/<model>@<id>`.
    calls: &'a str,
    plan: Plan,
    /// Which try it is.
    nth: u32,
    started: Timestamp,
    at: At,
}

#[derive(Debug)]
enum At {
    /// It runs, or its pod does.
    Runs,
    Over(Result<Done, Failed>, Timestamp),
    /// It is over, and its result could not be read now.
    Unread(String),
}

/// What the command, the name and the start of a proof's Job say. None for a
/// Job that this build of Tenir would not make.
fn reads(job: &Job) -> Option<(&str, Plan, u32, Timestamp)> {
    let pod = job.spec.as_ref()?.template.spec.as_ref()?;
    let args = pod.containers.first()?.args.as_ref()?;
    let after = |flag: &str| {
        let at = args.iter().position(|arg| arg == flag)?;
        args.get(at + 1).map(String::as_str)
    };
    let plan = serde_json::from_str(after("--plan")?).ok()?;
    let (_, nth) = name(&job.metadata).rsplit_once('-')?;
    let started = job.metadata.creation_timestamp.as_ref()?;
    let started = Timestamp::parse(&started.0.to_string()).ok()?;
    Some((after("--version")?, plan, nth.parse().ok()?, started))
}

/// When `job` was over.
fn over(job: &Job) -> Option<Timestamp> {
    let at = match end(job)? {
        End::Done => {
            let at = job.status.as_ref()?.completion_time.as_ref()?;
            at.0.to_string().parse().ok()?
        }
        End::Failed { at, .. } => at?,
    };
    Some(Timestamp::from_jiff(at))
}

fn silent(why: &str) -> Failed {
    Failed {
        kind: Kind::Silent,
        why: why.to_owned(),
    }
}

/// How `job` ended, as its last pod says it.
async fn result(
    on: &dyn OnCluster,
    team: &Name,
    seen: &Fetches,
    job: &Job,
) -> Result<Result<Done, Failed>, String> {
    let of_job = |pod: &&k8s_openapi::api::core::v1::Pod| {
        label(&pod.metadata, "job-name") == name(&job.metadata)
    };
    let mut pods: Vec<_> = seen.there.pods.iter().filter(of_job).collect();
    pods.sort_by_key(|p| p.metadata.creation_timestamp.as_ref().map(|at| at.0));
    for pod in pods.into_iter().rev() {
        let states = pod.status.iter().flat_map(|s| &s.container_statuses);
        let message = states.flatten().find_map(|c| {
            let ended = c.state.as_ref()?.terminated.as_ref()?;
            Said::read(ended.message.as_deref()?)
        });
        match message {
            Some(Said::Done(done)) => return Ok(Ok(done)),
            Some(Said::Failed(failed)) => return Ok(Err(failed)),
            Some(Said::InLog(_)) => {
                let log = on.log(team, name(&pod.metadata)).await?;
                return Ok(match Said::read(&log) {
                    Some(Said::Done(done)) => Ok(done),
                    Some(Said::Failed(failed)) => Err(failed),
                    _ => Err(silent("the proof had a result, and its log has it no more")),
                });
            }
            None => {}
        }
    }
    let late = matches!(end(job), Some(End::Failed { reason, .. }) if reason == "DeadlineExceeded");
    Ok(Err(silent(if late {
        "the time of the proof was over before it had a result"
    } else {
        "the pod of the proof ended or went away without a word"
    })))
}

/// The proof of a version that is under way, or that comes next.
struct Proving<'a> {
    model: &'a PlacedModel,
    version: &'a ModelVersion,
    number: u32,
    /// Its Jobs, in the order that they were started.
    jobs: Vec<&'a Of<'a>>,
}

/// What a proof comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Turn {
    /// This part of it runs.
    Runs(usize),
    /// This part of it is started next, as this try.
    Next(usize, u32),
    /// It passed, or missed. `used_up` as in [`Proof`].
    Ends(Verdict, bool),
    /// It has no result, and why.
    Untold(String),
}

impl Proving<'_> {
    fn workload(&self) -> WorkloadRef {
        self.model.workload()
    }

    /// Its Jobs as the entry has them. One that runs counts until `now`.
    fn ran(&self, now: Timestamp) -> Vec<Ran> {
        let ran = |of: &&Of<'_>| {
            let (ended, finished) = match &of.at {
                At::Over(ended, at) => (ended.clone(), *at),
                At::Runs | At::Unread(_) => (Err(Failed::stopped()), now),
            };
            Ran {
                class: of.plan.alone.clone(),
                ended,
                started: of.started,
                finished,
                gpu_seconds: held(self.version, of.started, finished),
            }
        };
        self.jobs.iter().map(ran).collect()
    }

    /// The GPU time that its Jobs took until `now`, in seconds. What one that
    /// runs may still take counts too.
    fn took(&self, now: Timestamp) -> u64 {
        let took = |of: &&Of<'_>| match &of.at {
            At::Over(_, at) => held(self.version, of.started, *at),
            At::Runs | At::Unread(_) => {
                let most = of.plan.gpu_seconds(self.version);
                most.max(held(self.version, of.started, now))
            }
        };
        self.jobs.iter().map(took).sum()
    }

    /// What comes next, with `plans` in their order.
    fn turn(&self, plans: &[Plan]) -> Turn {
        let part = |of: &&Of<'_>| plans.iter().position(|p| p.alone == of.plan.alone);
        let mut running = self.jobs.iter().filter(|of| matches!(of.at, At::Runs));
        if let Some(part) = running.next_back().and_then(part) {
            return Turn::Runs(part);
        }
        let mut results = Vec::new();
        for of in &self.jobs {
            if let At::Over(Ok(done), _) = &of.at {
                results.push(done);
            }
        }
        // No further Job changes that.
        if verdict(self.model, &results, false) == Verdict::Missed {
            return Turn::Ends(Verdict::Missed, false);
        }
        let mut last = "none of its Jobs had one".to_owned();
        let mut used_up = false;
        for (n, plan) in plans.iter().enumerate() {
            let tries = self.jobs.iter().filter(|of| of.plan.alone == plan.alone);
            let Some(of) = tries.max_by_key(|of| of.nth) else {
                return Turn::Next(n, 1);
            };
            let again = match &of.at {
                At::Over(Ok(done), _) if done.is_complete() => continue,
                At::Over(Ok(_), _) => true,
                At::Over(Err(failed), _) => {
                    last.clone_from(&failed.why);
                    failed.kind.can_pass()
                }
                At::Runs | At::Unread(_) => return Turn::Runs(n),
            };
            if again && of.nth < TRIES {
                return Turn::Next(n, of.nth + 1);
            }
            let promises = |class: &Name| {
                let mut classes = self.model.classes.iter();
                classes.any(|c| c.name == *class && c.promise.slo().is_some())
            };
            match &plan.alone {
                // The entry says that it was not measured.
                Some(class) if !promises(class) => {}
                Some(_) => return Turn::Untold(last),
                None => used_up = true,
            }
        }
        match verdict(self.model, &results, used_up) {
            Verdict::Open => Turn::Untold(last),
            ended => Turn::Ends(ended, used_up),
        }
    }
}

/// Which part of a proof `plan` is, in words.
fn sends(plan: &Plan) -> String {
    match &plan.alone {
        Some(class) => format!("the calls of its class {class} alone"),
        None => "the calls of all its classes at the same time".to_owned(),
    }
}

/// So many seconds, rounded up to a minute.
fn long(seconds: u64) -> String {
    let minutes = seconds.div_ceil(60);
    let (h, m) = (minutes / 60, minutes % 60);
    let of = |n: u64, one: &str| match n {
        1 => format!("1 {one}"),
        n => format!("{n} {one}s"),
    };
    match (h, m) {
        (0, m) => of(m, "minute"),
        (h, 0) => of(h, "hour"),
        (h, m) => format!("{} and {}", of(h, "hour"), of(m, "minute")),
    }
}

/// What is said of a version that is ready and not proven yet.
fn ready(cluster: &Name) -> String {
    format!("placed on {cluster}: its server is ready, and nobody may call it before it is proven")
}

/// Why the pod of a Job that is not over has not started, where the cluster
/// says it.
fn waits(
    from: &From<'_>,
    model: &PlacedModel,
    version: &ModelVersion,
    there: &Fetches,
    of: &Of<'_>,
) -> Option<String> {
    let claim = checkpoints_claim(&model.name);
    let there = only(&there.there, name(&of.job.metadata), &claim);
    let namespace = models_namespace(&model.team);
    let has_run = there.pods.iter().any(has_run);
    (!has_run)
        .then(|| holds(&namespace, from.charter, &version.source, &there))
        .flatten()
}

/// `model` without the classes that `traffic` has no more, or with another
/// promise: an entry of a proof that is given up needs the others alone.
fn fitting(model: &PlacedModel, traffic: &Traffic) -> PlacedModel {
    let mut model = model.clone();
    model.classes.retain(|class| {
        let of = traffic.get(class.name.as_str());
        of.is_some_and(|of| of.promise == class.promise)
    });
    model
}

/// The version of `model` that a proof can be of: the only ones that answer
/// nobody, and one whose files are there.
fn on_trial(model: &PlacedModel) -> Option<&ModelVersion> {
    let mut versions = model.versions.iter();
    versions
        .find(|v| v.phase == ModelPhase::Proving)
        .filter(|_| model.versions.iter().all(|v| v.phase.on_trial()))
}

/// What a pull request says of the question that it asks.
fn asks(id: &Id, asked: &Decision) -> String {
    let options = asked.options.iter();
    let options = options.map(|o| format!("\n- `{}`: {} {}", o.id, o.summary, o.cost));
    format!(
        "{}\n{}\n\nMeanwhile: {}\n\nOnce this is merged, answer it with `tenir decide {id} <option>`.",
        asked.question,
        options.collect::<String>(),
        asked.fallback
    )
}

/// What the models of a tick are proven from.
#[derive(Clone, Copy)]
struct From<'a> {
    on: &'a dyn OnCluster,
    record: &'a Snapshot,
    charter: &'a Charter,
    platform: &'a Platform,
}

/// A part of a proof that could start now.
struct Wants<'a> {
    proving: Proving<'a>,
    plans: Vec<Plan>,
    part: usize,
    nth: u32,
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// Carries the proof of every placed model one step on. `accepted` are the
    /// models that the record accepts, and `seen` is what the tick found of
    /// each: whose server is ready, and what it leads to beside its proof.
    pub(super) async fn prove_models(
        &self,
        on: &dyn OnCluster,
        record: &Snapshot,
        charter: &Charter,
        platform: &Platform,
        accepted: &BTreeMap<&WorkloadRef, &WorkloadDir>,
        seen: &mut Seen,
    ) {
        let from = From {
            on,
            record,
            charter,
            platform,
        };
        let still = |key: &str| {
            let of = |m: &PlacedModel| m.versions.iter().any(|v| key.starts_with(&called(m, v)));
            platform.models.iter().any(of)
        };
        self.placing.numbers().retain(|key, _| still(key));
        let teams: BTreeSet<&Name> = platform.models.iter().map(|m| &m.team).collect();
        for team in teams {
            let models = platform.models.iter().filter(|m| m.team == *team);
            let models: Vec<&PlacedModel> = models.collect();
            let there = match on.proofs(team).await {
                Ok(there) => there,
                Err(why) => {
                    self.say_once(format!(
                        "the proofs of {team}'s models could not be read: {why}"
                    ));
                    let says = quote(&why).unwrap_or_else(|| "nothing".to_owned());
                    for model in models {
                        self.leave_as_it_is(&from, model, seen);
                        if seen.ready.contains(&model.workload()) {
                            let says = format!(
                                "{}. Tenir cannot see its proof now, and asks again by itself. The cluster says: `{says}`",
                                ready(&self.cluster)
                            );
                            seen.says(model.workload(), says);
                        }
                    }
                    continue;
                }
            };
            let mut jobs = Vec::new();
            for job in &there.jobs {
                let Some((calls, plan, nth, started)) = reads(job) else {
                    self.delete_proof(on, team, job).await;
                    continue;
                };
                let runs = |p: &&k8s_openapi::api::core::v1::Pod| {
                    label(&p.metadata, "job-name") == name(&job.metadata) && !has_ended(p)
                };
                // Its pod may outlive it for a moment, and holds the quota.
                let runs = there.there.pods.iter().any(|p| runs(&p));
                let at = match over(job).filter(|_| !runs) {
                    None => At::Runs,
                    Some(at) => match result(on, team, &there, job).await {
                        Ok(ended) => At::Over(ended, at),
                        Err(why) => At::Unread(why),
                    },
                };
                jobs.push(Of {
                    job,
                    calls,
                    plan,
                    nth,
                    started,
                    at,
                });
            }
            jobs.sort_by_key(|of| of.started.as_jiff());
            self.prove_team(&from, team, &models, &there, &jobs, accepted, seen)
                .await;
        }
        // Whatever takes a model away or places it anew ends its questions.
        for lead in &mut seen.leads {
            let why = match (&lead.step, &lead.next) {
                (Step::TakesOff, Next::Now(_)) => {
                    "The model is no longer accepted, and Tenir takes it off."
                }
                (Step::PlacesAgain, Next::Now(next))
                    if !next
                        .models
                        .iter()
                        .any(|m| m.stopped && m.workload() == lead.workload) =>
                {
                    "The model's file has other settings now, and Tenir places it anew."
                }
                _ => continue,
            };
            let asked = withdrawn(record, &self.cluster, &lead.workload, why);
            lead.decisions.extend(asked);
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn prove_team(
        &self,
        from: &From<'_>,
        team: &Name,
        models: &[&PlacedModel],
        there: &Fetches,
        jobs: &[Of<'_>],
        accepted: &BTreeMap<&WorkloadRef, &WorkloadDir>,
        seen: &mut Seen,
    ) {
        let (cluster, now) = (&self.cluster, crate::now());
        let versions = || {
            let of = |model: &&'_ PlacedModel| {
                let versions = model.versions.iter();
                versions.map(|v| called(model, v)).collect::<Vec<_>>()
            };
            models.iter().flat_map(of)
        };
        for of in jobs {
            if !versions().any(|called| called == of.calls) {
                self.delete_proof(from.on, team, of.job).await;
            }
        }
        // What the team's proofs took that no entry has yet.
        let mut open = 0;
        let mut runs: Option<&PlacedModel> = None;
        let mut wants = Vec::new();
        for model in models {
            let Some(version) = model.versions.first() else {
                continue;
            };
            let called = called(model, version);
            let last = recorded(from.record, cluster, model, version).unwrap_or(0);
            let of_version = || jobs.iter().filter(|of| of.calls == called);
            let proves = !model.stopped && on_trial(model).is_some();
            for of in of_version().filter(|of| of.plan.number != last + 1) {
                // The reports of one that is recorded stay in its log until
                // another proof needs its name.
                if proves || matches!(of.at, At::Runs) {
                    self.delete_proof(from.on, team, of.job).await;
                }
            }
            let proving = Proving {
                model,
                version,
                number: last + 1,
                jobs: of_version()
                    .filter(|of| of.plan.number == last + 1)
                    .collect(),
            };
            open += proving.took(now);
            if of_version().any(|of| matches!(of.at, At::Runs)) {
                runs.get_or_insert(model);
            }
            let dir = accepted.get(&model.workload()).copied();
            if let Some(want) = self.prove(from, proving, there, dir, seen).await {
                wants.push(want);
            }
        }
        // One that has begun goes on before another begins.
        wants.sort_by_key(|want| want.proving.jobs.is_empty());
        for want in wants {
            let dir = accepted.get(&want.proving.workload());
            let file = dir.map(|dir| &dir.workload);
            if let Some(started) = self.start_next(from, want, runs, open, file, seen).await {
                runs = Some(started);
            }
        }
    }

    /// Takes the proof of one model as far as it goes without another Job, and
    /// gives back the one that it wants next.
    async fn prove<'a>(
        &self,
        from: &From<'_>,
        proving: Proving<'a>,
        there: &Fetches,
        dir: Option<&WorkloadDir>,
        seen: &mut Seen,
    ) -> Option<Wants<'a>> {
        let (workload, cluster) = (proving.workload(), &self.cluster);
        let Proving { model, version, .. } = proving;
        if model.stopped || on_trial(model).is_none() {
            return None;
        }
        let nothing = Traffic::default();
        let file = dir.map(|dir| &dir.workload);
        let traffic = file.and_then(|file| file.model.as_ref());
        let traffic = traffic.map_or(&nothing, |model| &model.traffic);
        let kept = file.filter(|file| as_accepted(model, file));
        let of = proven(model, version, traffic)
            .ok()
            .filter(|_| kept.is_some());
        let counts = |of_job: &&&Of<'_>| Some(&of_job.plan.of) == of.as_ref();
        let whole = proving.jobs.iter().all(|job| counts(&job));
        let plans = Plan::all(model, version, traffic, proving.number);
        let turn = plans.as_ref().ok().filter(|_| whole);
        let turn = turn.map(|plans| proving.turn(plans));

        // What takes the server away writes down what was proven of it so far.
        let away = |l: &&mut Leads| {
            let away = matches!(l.step, Step::PlacesAgain | Step::TakesOff | Step::Stops);
            l.workload == workload && away && l.next.is_now()
        };
        if let Some(lead) = seen.leads.iter_mut().find(away) {
            let says_more = matches!(turn, Some(Turn::Ends(Verdict::Missed, _) | Turn::Untold(_)));
            if lead.step != Step::Stops || !says_more {
                if !proving.jobs.is_empty() {
                    let why = match lead.step {
                        Step::Stops => "its server does not come up any more",
                        Step::TakesOff => "the record no longer accepts the model",
                        _ => "the model's file has other settings by now",
                    };
                    let used_up = matches!(turn, Some(Turn::Ends(_, true)));
                    lead.entry = self
                        .evidence(from, &proving, traffic, used_up, Some(why))
                        .await;
                }
                return None;
            }
            // The end of its proof says why it is not open, and stops it too.
            seen.leads
                .retain(|l| l.workload != workload || l.step != Step::Stops);
        }
        let file = kept?;

        let is_ready = seen.ready.contains(&workload);
        if !whole {
            let why = "the record says something else by now than what was to be proven";
            let entry = self.evidence(from, &proving, traffic, false, Some(why));
            let entry = entry.await?;
            let body = format!(
                "What `{workload}` promises, or how it runs, is not what its last proof was of. This writes down what that proof took, and Tenir proves the model again after it."
            );
            let next = Next::Now(Box::new(from.platform.clone()));
            let lead = self.lead(&proving, Does::Counts, body, next, Some(entry));
            self.leads(from, lead, seen);
            return None;
        }
        let plans = match plans {
            Ok(plans) => plans,
            Err(why) => {
                if is_ready {
                    let says = format!(
                        "{}. Tenir cannot prove it: {why}. {} changes that in `workloads/{workload}/workload.yaml`",
                        ready(cluster),
                        model.team
                    );
                    seen.says(workload, says);
                }
                return None;
            }
        };
        let unread = proving.jobs.iter().find_map(|of| match &of.at {
            At::Unread(why) => Some(why),
            _ => None,
        });
        if let Some(why) = unread {
            self.say_once(format!("a result of {workload} could not be read: {why}"));
            self.leave_as_it_is(from, model, seen);
            seen.on_its_way.get_or_insert_with(|| workload.clone());
            let says = format!(
                "{}. Tenir cannot read the last result of its proof now, and asks again by itself",
                ready(cluster)
            );
            seen.says(workload, says);
            return None;
        }
        match turn? {
            Turn::Next(part, nth) => {
                if !is_ready {
                    self.leave_as_it_is(from, model, seen);
                    return None;
                }
                Some(Wants {
                    proving,
                    plans,
                    part,
                    nth,
                })
            }
            Turn::Runs(part) => {
                // What the server itself waits for says more meanwhile.
                if is_ready {
                    seen.on_its_way.get_or_insert_with(|| workload.clone());
                    let runs = proving.jobs.iter().rfind(|of| matches!(of.at, At::Runs));
                    let mut says =
                        self.is_proven(&proving, &plans, part, runs.map(|of| of.started));
                    if let Some(waits) = runs.and_then(|of| waits(from, model, version, there, of))
                    {
                        says.push_str(&format!(". This part has not started yet: {waits}"));
                    }
                    seen.says(workload, says);
                }
                None
            }
            Turn::Ends(Verdict::Passed, used_up) => {
                let entry = self.evidence(from, &proving, traffic, used_up, None);
                let entry = entry.await?;
                if !is_ready {
                    // It goes on once it could answer them.
                    self.leave_as_it_is(from, model, seen);
                    return None;
                }
                let mut next = from.platform.clone();
                let placed = next.models.iter_mut().filter(|m| m.workload() == workload);
                for version in placed.flat_map(|m| &mut m.versions) {
                    (version.phase, version.weight) = (ModelPhase::Serving, 100);
                }
                let body = format!(
                    "{}. This lets its callers in, at `https://{HOST}/{workload}/v1`. The entry of the proof in the changelog has what was measured, class by class.",
                    entry.1.reason
                );
                let next = Next::Now(Box::new(next));
                let lead = self.lead(&proving, Does::Opens, body, next, Some(entry));
                self.leads(from, lead, seen);
                None
            }
            turn @ (Turn::Ends(..) | Turn::Untold(_)) => {
                let (does, ends, used_up) = match turn {
                    Turn::Untold(why) => (Does::Untold, Ends::Untold(why), true),
                    Turn::Ends(_, used_up) => (Does::Misses, Ends::Missed, used_up),
                    _ => (Does::Misses, Ends::Missed, false),
                };
                let why = match &ends {
                    Ends::Untold(why) => Some(why.as_str()),
                    Ends::Missed => None,
                };
                let entry = self.evidence(from, &proving, traffic, used_up, why).await?;
                let about = About {
                    record: from.record,
                    cluster,
                    charter: from.charter,
                    model,
                    version,
                    file,
                    number: proving.number,
                    of: of.as_deref().unwrap_or_default(),
                };
                let (id, asked) = match about.after(&ends, &entry.1) {
                    Ok(asked) => asked,
                    Err(why) => {
                        self.say_once(format!("{workload} cannot be asked about: {why}"));
                        return None;
                    }
                };
                let next = Self::with_stopped(from.platform, &workload, true);
                let body = format!(
                    "{} The entry of the proof in the changelog has what was measured.",
                    asks(&id, &asked)
                );
                let why = match &ends {
                    Ends::Untold(why) => format!(
                        "Tenir could not measure it, which is its own trouble and not the model's: {why}"
                    ),
                    Ends::Missed => misses(&entry.1),
                };
                let mut lead = self.lead(&proving, does, body, next, Some(entry));
                lead.why = Some(why);
                lead.decisions.push((id, asked));
                self.leads(from, lead, seen);
                None
            }
        }
    }

    /// What the status says of a version whose `part` was started at `started`,
    /// or just now.
    fn is_proven(
        &self,
        proving: &Proving<'_>,
        plans: &[Plan],
        part: usize,
        started: Option<Timestamp>,
    ) -> String {
        let most = plans[part..].iter().map(Plan::most_seconds).sum();
        let from = started.map_or_else(
            || "From now on".to_owned(),
            |at| format!("From the start of this part at {at}"),
        );
        let mut says = format!(
            "placed on {}: it is being proven, and nobody may call it before that is over. Tenir sends it {}, part {} of {}. {from} it takes {} at most, when no part has to run again",
            self.cluster,
            sends(&plans[part]),
            part + 1,
            plans.len(),
            long(most)
        );
        let tries = proving
            .jobs
            .iter()
            .filter(|of| of.plan.alone == plans[part].alone);
        let last = tries.rev().find_map(|of| match &of.at {
            At::Over(Err(failed), _) => Some(&failed.why),
            _ => None,
        });
        if let Some(why) = last {
            says.push_str(&format!(
                ". This part runs again, since it had no result: {why}"
            ));
        }
        says
    }

    /// Starts the part of a proof that is next, where nothing holds it, and
    /// says of the model what does.
    async fn start_next<'a>(
        &self,
        from: &From<'_>,
        want: Wants<'a>,
        runs: Option<&PlacedModel>,
        open: u64,
        file: Option<&Workload>,
        seen: &mut Seen,
    ) -> Option<&'a PlacedModel> {
        let Wants {
            proving,
            plans,
            part,
            nth,
        } = want;
        let Proving { model, version, .. } = proving;
        let (team, workload, cluster) = (&model.team, model.workload(), &self.cluster);
        let ready = ready(cluster);
        if let Some(other) = runs {
            seen.on_its_way.get_or_insert_with(|| workload.clone());
            let says = format!(
                "{ready}. Tenir proves it after {}: it proves one model of a team at a time",
                other.workload()
            );
            seen.says(workload, says);
            return None;
        }

        let (record, charter) = (from.record, from.charter);
        let needs = plans[part].gpu_seconds(version);
        let now = crate::now();
        let asked = about_hours(record, cluster, model, version, proving.number);
        let room = Room::lacks(record, cluster, charter, team, open, needs, now);
        if let Some(room) = room.filter(|_| !matches!(asked, Hours::Spend)) {
            let (words, when) = (room.words(team), room.when(team));
            let says = match asked {
                Hours::Spend => return None,
                Hours::Asked(id, since) => format!(
                    "{ready}. Its proof has waited for GPU time since {since}: {words}. Ops let it go on with {}. {when}",
                    spends(id)
                ),
                Hours::Waits(since) => format!(
                    "{ready}. Its proof has waited for room in the week since {since}, as ops decided: {words}. {when}"
                ),
                Hours::Unasked => {
                    let whole = plans[part..].iter().map(|p| p.gpu_seconds(version)).sum();
                    let about = About {
                        record,
                        cluster,
                        charter,
                        model,
                        version,
                        file: file?,
                        number: proving.number,
                        of: &plans[part].of,
                    };
                    let (id, asked) = match about.hours(&room, whole) {
                        Ok(asked) => asked,
                        Err(why) => {
                            self.say_once(format!("ops cannot be asked about {workload}: {why}"));
                            return None;
                        }
                    };
                    let next = Next::Now(Box::new(from.platform.clone()));
                    let mut lead = self.lead(&proving, Does::Asks, asks(&id, &asked), next, None);
                    lead.decisions.push((id, asked));
                    seen.on_its_way.get_or_insert_with(|| workload.clone());
                    let says = lead.now(cluster, None);
                    seen.leads.push(lead);
                    says
                }
            };
            // A sentence that may be followed by another ends without a point.
            seen.says(workload, says.trim_end_matches('.').to_owned());
            return None;
        }

        seen.on_its_way.get_or_insert_with(|| workload.clone());
        let door_ca = match self.door(from).await {
            Ok(door_ca) => door_ca,
            Err(why) => {
                seen.says(workload, format!("{ready}. Tenir proves it once {why}"));
                return None;
            }
        };
        let images = model_proof::images(from.platform, charter, &self.packs);
        let job = images.and_then(|images| {
            model_proof::proof_job(&model_proof::Proof {
                model,
                version,
                charter,
                plan: &plans[part],
                nth,
                images: &images,
                door_ca: &door_ca,
            })
        });
        let job = match job {
            Ok(job) => job,
            Err(why) => {
                seen.says(
                    workload,
                    format!("{ready}. Tenir cannot make its proof: {why}"),
                );
                return None;
            }
        };
        if let Err(why) = from.on.start(team, &job).await {
            self.say_once(format!("the proof of {workload} was refused: {why}"));
            // The right to start it, and the guard on that right, come with a
            // sync of Argo CD's, a moment after its server was placed.
            let says = format!(
                "{ready}. The cluster does not let Tenir start its proof yet, and Tenir tries again by itself. If that stays, ops look at whether Argo CD has applied `{}`. The cluster says: `{}`",
                self.models.name,
                quote(&why).unwrap_or_else(|| "nothing".to_owned())
            );
            seen.says(workload, says);
            return None;
        }
        let says = self.is_proven(&proving, &plans, part, None);
        seen.says(workload, says);
        Some(model)
    }

    /// The certificate of the door's authority, once every pod of the door has
    /// the routes of what the record places: a door that does not know the
    /// version yet would answer its proof as if there were none. Or what is
    /// missing, after `once `.
    async fn door(&self, from: &From<'_>) -> Result<String, String> {
        const DOOR: &str = "the door in front of models";
        let door = from.platform.component(MODEL_DOOR);
        let pack = self.packs.get(MODEL_DOOR);
        let (Some(door), Some(pack)) = (door, pack) else {
            return Err(format!("{DOOR} is there"));
        };
        let routes = routes_version(from.platform, &self.packs);
        let holds = self.checker.door_holds(&self.cluster, door, pack, &routes);
        if let Some(lags) = holds.await.filter(|c| c.result != CheckResult::Passed) {
            return Err(format!("{DOOR} knows its address: {}", lags.evidence));
        }
        match from.on.door_ca().await {
            Ok(Some(door_ca)) => Ok(door_ca),
            Ok(None) => Err(format!("{DOOR} has its certificate")),
            Err(why) => {
                self.say_once(format!("the door's certificate could not be read: {why}"));
                Err(format!("it can read the certificate of {DOOR}"))
            }
        }
    }

    /// The entry of what `proving` measured, or of what it took where it has no
    /// verdict, and `why` it has none.
    async fn evidence(
        &self,
        from: &From<'_>,
        proving: &Proving<'_>,
        traffic: &Traffic,
        used_up: bool,
        why: Option<&str>,
    ) -> Option<(Id, ChangelogEntry)> {
        let fitting = fitting(proving.model, traffic);
        let ran = proving.ran(crate::now());
        let proof = Proof {
            model: &fitting,
            version: proving.version,
            traffic,
            charter: from.charter,
            number: proving.number,
            ran: &ran,
            used_up,
        };
        let made = match (entry(&proof), why) {
            (Err(_), Some(why)) => given_up(&proof, why),
            (made, _) => made,
        };
        let made = made.and_then(|made| {
            let id = entry_id(proving.model, proving.version, proving.number)?;
            Ok((id, made))
        });
        match made {
            Ok((id, mut entry)) => {
                self.add_numbers(from, proving, &ran, &mut entry).await;
                Some((id, entry))
            }
            Err(why) => {
                self.say_once(format!(
                    "the proof of {} cannot be written down: {why}",
                    proving.workload()
                ));
                None
            }
        }
    }

    /// Adds to `entry` what the server said of itself while each Job sent its
    /// calls. Prometheus is asked once for each.
    async fn add_numbers(
        &self,
        from: &From<'_>,
        proving: &Proving<'_>,
        ran: &[Ran],
        entry: &mut ChangelogEntry,
    ) {
        let mut address = numbers::address(from.charter, from.platform)
            .ok_or_else(|| "there is no Prometheus".to_owned());
        for (of, ran) in proving.jobs.iter().zip(ran) {
            let Ok(done) = &ran.ended else {
                continue;
            };
            let key = format!("{}/{}/{}", of.calls, name(&of.job.metadata), of.started);
            let known = self.placing.numbers().get(&key).cloned();
            let checks = match (known, &address) {
                (Some(known), _) => Ok(known),
                (None, Err(why)) => Err(why.clone()),
                (None, Ok(at)) => {
                    let (model, version) = (proving.model, proving.version);
                    numbers::of(from.on, at, model, version, ran, done).await
                }
            };
            let checks: Vec<CheckRecord> = match checks {
                Ok(checks) => {
                    self.placing.numbers().insert(key, checks.clone());
                    checks
                }
                Err(why) => {
                    // It is not asked again for the others of this tick.
                    let says = match &address {
                        Ok(_) => format!("Prometheus did not answer: {why}"),
                        Err(_) => why,
                    };
                    address = Err(says.clone());
                    vec![numbers::none(ran, &says)]
                }
            };
            let id = ran.class.as_ref().map_or(TOGETHER, Name::as_str);
            let mut steps = entry.steps.iter_mut();
            if let Some(step) = steps.find(|s| s.id.as_str() == id && s.started_at == ran.started) {
                step.checks.extend(checks);
            }
        }
    }

    /// The change that ends a proof, or that asks for its GPU time.
    fn lead(
        &self,
        proving: &Proving<'_>,
        does: Does,
        body: String,
        next: Next,
        entry: Option<(Id, ChangelogEntry)>,
    ) -> Leads {
        let (workload, cluster) = (proving.workload(), &self.cluster);
        let title = match does {
            Does::Opens => format!("Open {workload} on {cluster} to its callers"),
            Does::Misses => format!(
                "Stop {workload} on {cluster}, which misses what it promises, and ask {}",
                proving.model.team
            ),
            Does::Untold => {
                format!("Stop {workload} on {cluster}, which could not be proven, and ask ops")
            }
            Does::Counts => format!("Write down what the last proof of {workload} took"),
            Does::Asks => format!("Ask ops for the GPU time to prove {workload}"),
        };
        Leads {
            branch: self.proves_on(if does == Does::Asks { ASK } else { PROVE }, proving),
            title,
            body,
            next,
            step: Step::Proof(does),
            why: None,
            decisions: Vec::new(),
            entry,
            workload,
        }
    }

    fn proves_on(&self, kind: &str, of: &Proving<'_>) -> String {
        let (workload, id) = (of.workload(), &of.version.id);
        format!(
            "{}{kind}{}/{workload}-{id}-{}",
            self.branch_prefix, self.cluster, of.number
        )
    }

    /// Has the model lead to `lead`, the end of its proof, which also ends the
    /// question about its hours.
    fn leads(&self, from: &From<'_>, mut lead: Leads, seen: &mut Seen) {
        let workload = lead.workload.clone();
        let over = "The proof is over.";
        let asked = withdrawn(from.record, &self.cluster, &workload, over);
        lead.decisions.extend(asked);
        seen.on_its_way.get_or_insert_with(|| workload.clone());
        seen.says(workload, lead.now(&self.cluster, None));
        seen.leads.push(lead);
    }

    /// Holds the changes of a model's proof as they are, if one is open: this
    /// tick does not see whether they are right by now.
    fn leave_as_it_is(&self, from: &From<'_>, model: &PlacedModel, seen: &mut Seen) {
        let Some(version) = on_trial(model) else {
            return;
        };
        let last = recorded(from.record, &self.cluster, model, version);
        let proving = Proving {
            model,
            version,
            number: last.unwrap_or(0) + 1,
            jobs: Vec::new(),
        };
        for (kind, does) in [(PROVE, Does::Opens), (ASK, Does::Asks)] {
            seen.leads.push(Leads {
                branch: self.proves_on(kind, &proving),
                title: String::new(),
                body: String::new(),
                next: Next::Later,
                step: Step::Proof(does),
                why: None,
                decisions: Vec::new(),
                entry: None,
                workload: model.workload(),
            });
        }
    }

    /// What the status says of a model whose server is stopped after its proof,
    /// with the change that starts it again to prove it once more, where its
    /// owner wants that.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn stopped_after_a_proof(
        &self,
        on: &dyn OnCluster,
        record: &Snapshot,
        platform: &Platform,
        model: &PlacedModel,
        version: &ModelVersion,
        left: &Left<'_>,
        seen: &mut Seen,
    ) -> String {
        let (cluster, workload) = (&self.cluster, model.workload());
        self.placing.before(&workload, None);
        if !left.goes_on() {
            return format!("placed on {cluster}: {}", left.words(model));
        }
        seen.on_its_way.get_or_insert_with(|| workload.clone());
        let step = Step::StartsAgain;
        let (next, says) = match self.is_gone(on, model, version).await {
            Ok(()) => (
                Self::with_stopped(platform, &workload, false),
                step.now(cluster, None),
            ),
            Err(then) => (Next::Later, step.later(cluster, None, &then)),
        };
        let number = recorded(record, cluster, model, version).unwrap_or(0) + 1;
        seen.leads.push(Leads {
            branch: format!(
                "{}{START}{workload}-{}-proof-{number}",
                self.branch_prefix, version.id
            ),
            title: format!("Start {workload} on {cluster} again, and prove it once more"),
            body: format!(
                "The server of `{workload}` was stopped after its last proof. This starts it again with the same settings. It holds {} `{}` from now on, and answers nobody before it is proven.",
                version.gpu.count, version.gpu.kind
            ),
            next,
            step,
            why: None,
            decisions: Vec::new(),
            entry: None,
            workload,
        });
        says
    }

    async fn delete_proof(&self, on: &dyn OnCluster, team: &Name, job: &Job) {
        if job.metadata.deletion_timestamp.is_some() {
            return;
        }
        let job = name(&job.metadata);
        if let Err(why) = on.delete(team, job).await {
            self.say_once(format!(
                "the Job {}/{job} could not be deleted: {why}",
                models_namespace(team)
            ));
        }
    }
}
