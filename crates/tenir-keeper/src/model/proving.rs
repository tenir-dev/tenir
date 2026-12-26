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
//! - What each Job came to is written down once, beside the Job ([`parts`]),
//!   until the entry of its proof is in the record. So neither a result nor
//!   what it cost goes with its pod, and none is started twice: its name says
//!   the class and the try.
//! - Each proof ends in one change. It holds the entry, and with it the version
//!   that serves, or the server that is stopped and the question to the team.
//!   Until that change is merged, the same Jobs give the same one again.
//! - A result counts only while the record says what was proven, and the
//!   cluster runs the version by the same images, CPU and memory
//!   ([`runs_on`]). Once either is another, the entry keeps what the proof
//!   cost, and the next begins. While what models run on is being changed, no
//!   Job starts.
//! - Every change of the platform is rendered whole, by the charter and by the
//!   images of the day. So where a version's server would come out as another
//!   than main has, that is written first, in a change of its own: no Job
//!   starts before it, and the change that opens a version brings no server
//!   that nobody measured.
//! - Of a KServe that the cluster brings, the record has no file. The image of
//!   the model server is the cluster's then, and Tenir does not see that it is
//!   another one from one part to the next.
//! - A version that is tried beside one that serves is proven in the same way,
//!   as if it were its model's only one ([`super::beside`]). What differs is
//!   what comes of it: a first share of the callers, or its own end.
//! - A proof that ends before its last Job does stops that Job first, so that
//!   its entry has all that was taken.
//!
//! A team's proofs run one after the other, since its quota holds one: the time
//! of a Job runs while it waits for room. What waits for something else, such as
//! for ops, gives its place to the team's next model.

mod asked;
mod kept;
#[cfg(test)]
mod life;
mod numbers;
mod parts;
mod promise;
mod week;

pub(crate) use numbers::address as prometheus;

use std::collections::{BTreeMap, BTreeSet};

use k8s_openapi::api::batch::v1::Job;
use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::{GitHost, Revision};
use tenir_packs::render::model::{checkpoints_claim, runs_on};
use tenir_packs::render::model_door::{self, models_namespace};
use tenir_packs::render::model_proof::load::{Unsendable, run_by, unprovable};
use tenir_packs::render::model_proof::{self, Plan, TOGETHER, TRIES, called};
use tenir_record::changelog::{ChangelogEntry, CheckRecord};
use tenir_record::charter::Charter;
use tenir_record::model::{ModelPhase, ModelVersion, PlacedModel};
use tenir_record::platform::Platform;
use tenir_record::snapshot::WorkloadDir;
use tenir_record::traffic::Traffic;
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::workload::Workload;
use tenir_record::{Decision, Id, Name, RecordPath, Snapshot};

use super::beside::{self, serves_beside, taken_over, views};
use super::fetching::{has_run, holds, only};
use super::on_cluster::{Fetches, OnCluster};
use super::place::{
    ASK, Leads, Next, PROVE, START, Seen, Step, as_accepted, of_its_file, proven_of,
};
use super::proof::{Failed, Proof, Ran, Verdict, entry, entry_id, given_up, held, verdict};
use crate::checks::platform::behind;
use crate::checks::waits::quote;
use crate::execute::{Checker, platform_files};
use crate::{Keeper, RecordSource};
pub(super) use asked::{
    About, Ends, Left, id_of, left, option, proof_of, recorded, was_taken_back, withdrawn_of,
    withdrawn_of_promises, withdrawn_of_proofs,
};
use asked::{Hours, about_hours, misses, spends, withdrawn};
pub(super) use kept::{got, open_since};
use parts::{At, Of, parts};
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
    /// It takes away such a version that was tried beside one that serves.
    Unmeasured,
    /// It stops the server of a version whose calls no proof can send.
    Never,
    /// It writes down the cost of a proof whose results no longer count.
    Counts,
    /// It writes the server as the charter and this release have it by now.
    Renews,
}

impl Does {
    /// What is true of the model before it, after `placed on <cluster>: `.
    pub(super) fn before(self) -> &'static str {
        match self {
            Self::Asks => "its server is ready, and ",
            Self::Opens => "it keeps what it promises, and ",
            Self::Misses => "it misses what it promises, and ",
            Self::Untold | Self::Unmeasured => "it is not proven, and ",
            Self::Never => "it can never be proven, and ",
            Self::Counts => {
                "what is to be proven has changed, so it is proven again. Before that, "
            }
            Self::Renews => {
                "it is not proven yet. The charter or a release of Tenir gives its server other settings by now, and "
            }
        }
    }

    /// What it does, after `Tenir` or `#<n>`.
    pub(super) fn does(self) -> &'static str {
        match self {
            Self::Asks => "asks ops for the GPU time to prove it",
            Self::Opens => "opens it to its callers",
            Self::Misses | Self::Never | Self::Unmeasured => {
                "takes its server down and asks its team"
            }
            Self::Untold => "takes its server down and asks ops",
            Self::Counts => "writes down what its last proof took",
            Self::Renews => "writes them first",
        }
    }
}

/// Where the callers of `model` find it, in marks, with whose each address is
/// where they have two.
fn address(model: &PlacedModel) -> String {
    let workload = model.workload();
    let pods = model_door::address(&workload);
    match model_door::workloads_address(&model.callers, &workload) {
        Some(theirs) => format!(
            "`{pods}` from a pod and at `{theirs}` {}",
            model_door::WHOSE_WORKLOADS
        ),
        None => format!("`{pods}`"),
    }
}

/// What a team reads while a pod of the door does not have the routes yet, as
/// for a while after each change of them.
const DOOR_KNOWS: &str = "once the door in front of models knows its address";
const A_MOMENT: &str = "That takes a moment, and nobody has to do anything";

/// What is true of a model that was just opened to its callers.
fn opened(cluster: &Name, model: &PlacedModel) -> String {
    format!(
        "it keeps what it promises, and its callers come in on {cluster}, at {}, {DOOR_KNOWS}",
        address(model)
    )
}

/// The same, before the keeper has looked at the door.
pub(super) fn just_opened(cluster: &Name, model: &PlacedModel) -> String {
    format!("{}. {A_MOMENT}", opened(cluster, model))
}

/// Where the callers of a model that is open come in: the start of all that the
/// status says of one.
fn open_at(cluster: &Name, model: &PlacedModel) -> String {
    format!("serves its callers on {cluster} at {}", address(model))
}

/// Whether `said`, what the record alone told of a model, is of one that is
/// open.
pub(super) fn was_open(cluster: &Name, said: &str) -> bool {
    said.starts_with(&format!("serves its callers on {cluster} at "))
}

/// What the status says of a model whose callers the door lets in, by the record
/// alone.
pub(super) fn serves(record: &Snapshot, cluster: &Name, model: &PlacedModel) -> String {
    let questions = model
        .answering()
        .map(|v| promise::questions(record, cluster, model, v));
    let open = questions.into_iter().flatten().find(|q| q.asked.is_open());
    let open = open.map_or_else(String::new, |q| format!(". {}", q.turn(model)));
    let file = record.workloads.get(&model.workload());
    let file = file.and_then(|dir| of_its_file(model, &dir.workload));
    let file = file.map_or_else(String::new, |file| format!(". {file}"));
    format!(
        "{}. Tenir has not looked yet at what they get, and does so by itself{open}{file}",
        open_at(cluster, model)
    )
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
                At::Unread(_, at) => (Err(Failed::stopped()), *at),
                At::Runs => (Err(Failed::stopped()), now),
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

    /// The GPU time that each of its Jobs took, in seconds, and until when. What
    /// one that runs may still take counts too.
    fn took(&self, now: Timestamp) -> Vec<(Timestamp, u64)> {
        let took = |of: &&Of<'_>| match &of.at {
            At::Over(_, at) | At::Unread(_, at) => (*at, held(self.version, of.started, *at)),
            At::Runs => {
                let most = of.plan.gpu_seconds(self.version);
                (now, most.max(held(self.version, of.started, now)))
            }
        };
        self.jobs.iter().map(took).collect()
    }

    fn runs(&self) -> bool {
        self.jobs.iter().any(|of| matches!(of.at, At::Runs))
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
                At::Runs | At::Unread(..) => return Turn::Runs(n),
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
pub(super) fn long(seconds: u64) -> String {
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
    let there = only(&there.there, &of.name, &claim);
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
/// nobody, and one whose files are there. One that is tried beside another is
/// alone in its view ([`views`]).
fn on_trial(model: &PlacedModel) -> Option<&ModelVersion> {
    let mut versions = model.versions.iter();
    versions
        .find(|v| v.phase == ModelPhase::Proving)
        .filter(|_| model.versions.iter().all(|v| v.phase.on_trial()))
}

/// Which of `differ`, the generated files that are not what their sources render
/// by now, the change that writes a server before its proof brings: those of a
/// model on trial and, with them, its team's namespace and the notes that list
/// it all. Nobody edited those: the charter or this release says something else
/// since. No local patch reaches a model's files, so there is nothing to adopt.
/// What scales a model is written again in the same way, by a change of its
/// copies.
pub(crate) fn renewed(platform: &Platform, cluster: &Name, differ: &[&str]) -> BTreeSet<String> {
    let mut of = BTreeSet::new();
    let views = views(platform);
    let models = views.iter().filter(|model| !model.stopped);
    for (model, version) in models.filter_map(|m| Some((m, on_trial(m)?))) {
        let (team, name) = (&model.team, &model.name);
        let server = format!("platform/{cluster}/models/{team}/{name}/{}-", version.id);
        let server = differ.iter().filter(|path| path.starts_with(&server));
        let server: Vec<String> = server.map(ToString::to_string).collect();
        if !server.is_empty() {
            let space = models_namespace(team);
            of.insert(format!("platform/{cluster}/system/{space}/models.yaml"));
            let cluster = cluster.clone();
            of.insert(RecordPath::Rebuild { cluster }.to_string());
        }
        of.extend(server);
    }
    for model in platform.models.iter().filter(|m| m.scaling.is_some()) {
        let file = format!(
            "platform/{cluster}/models/{}/{}/scaler.yaml",
            model.team, model.name
        );
        if differ.contains(&file.as_str()) {
            let cluster = cluster.clone();
            of.insert(RecordPath::Rebuild { cluster }.to_string());
            of.insert(file);
        }
    }
    of
}

/// What a pull request says of the question that it asks.
pub(super) fn asks(id: &Id, asked: &Decision) -> String {
    let options = asked.options.iter();
    let options = options.map(|o| format!("\n- `{}`: {} {}", o.id, o.summary, o.cost));
    format!(
        "{}\n{}\n\nMeanwhile: {}\n\nOnce this is merged, answer it with `tenir decide {id} <option>`.",
        asked.question,
        options.collect::<String>(),
        asked.fallback
    )
}

/// The files of a record, by their paths.
type Due = BTreeMap<String, Vec<u8>>;

/// What the models of a tick are proven from.
#[derive(Clone, Copy)]
pub(super) struct From<'a> {
    pub on: &'a dyn OnCluster,
    pub record: &'a Snapshot,
    /// The commit that `record` is.
    pub head: &'a Revision,
    pub charter: &'a Charter,
    pub platform: &'a Platform,
    /// Each version of its models as if it were its model's only one.
    pub views: &'a [PlacedModel],
    /// What models run on is being changed.
    pub under_change: bool,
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
    /// models that the record accepts, `asked` is what each of them is proven
    /// by, and `seen` is what the tick found of each: whose server is ready, and
    /// what it leads to beside its proof.
    pub(super) async fn prove_models(
        &self,
        from: &From<'_>,
        accepted: &BTreeMap<&WorkloadRef, &WorkloadDir>,
        asked: &BTreeMap<&WorkloadRef, &WorkloadDir>,
        seen: &mut Seen,
    ) {
        let From {
            on,
            record,
            platform,
            views,
            ..
        } = *from;
        let still = |key: &str| {
            let of = |m: &PlacedModel| m.versions.iter().any(|v| key.starts_with(&called(m, v)));
            platform.models.iter().any(of)
        };
        self.placing.numbers().retain(|key, _| still(key));
        let teams: BTreeSet<&Name> = platform.models.iter().map(|m| &m.team).collect();
        let due = self.due(record, platform);
        for team in teams {
            let models = views.iter().filter(|m| m.team == *team);
            let models: Vec<&PlacedModel> = models.collect();
            let counts = |calls: &str, number: u32| {
                let versions = models
                    .iter()
                    .flat_map(|m| m.versions.iter().map(move |v| (*m, v)));
                let mut of = versions.filter(|(m, v)| called(m, v) == calls);
                let (model, version) = of.next()?;
                let last = recorded(record, &self.cluster, model, version);
                (number > last.unwrap_or(0)).then_some((model, version))
            };
            let there = on.proofs(team).await;
            let read = match &there {
                Ok(there) => match parts(on, team, there, counts).await {
                    Ok((jobs, unknown)) => Ok((there, jobs, unknown)),
                    Err(why) => Err(why),
                },
                Err(why) => Err(why.clone()),
            };
            let (there, jobs, unknown) = match read {
                Ok(read) => read,
                Err(why) => {
                    self.say_once(format!(
                        "the proofs of {team}'s models could not be read: {why}"
                    ));
                    let says = quote(&why).unwrap_or_else(|| "nothing".to_owned());
                    for model in models {
                        self.leave_as_it_is(from, model, seen);
                        self.waits_for_its_cost(model, seen);
                        if on_trial(model).is_some() && seen.ready.contains(&model.workload()) {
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
            for job in unknown {
                self.delete_proof(on, team, job).await;
            }
            self.prove_team(from, &due, team, &models, there, &jobs, asked, seen)
                .await;
        }
        self.opens_its_door(from, accepted, seen).await;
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

    /// The record's files as they are once `platform` is written anew: by the
    /// charter as it is now, which may have changed alone, and by what this
    /// release renders. Or why it cannot be.
    fn due(&self, record: &Snapshot, platform: &Platform) -> Result<Due, String> {
        let mut files = record.files.clone();
        if views(platform).iter().any(|m| on_trial(m).is_some()) {
            for (path, bytes) in platform_files(record, &self.cluster, &self.packs, platform)? {
                match bytes {
                    Some(bytes) => files.insert(path, bytes),
                    None => files.remove(&path),
                };
            }
        }
        Ok(files)
    }

    #[allow(clippy::too_many_arguments)]
    async fn prove_team(
        &self,
        from: &From<'_>,
        due: &Result<Due, String>,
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
                self.stop(from.on, team, of).await;
            }
        }
        // What the team's proofs took that no entry has yet.
        let mut open = Vec::new();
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
                    self.stop(from.on, team, of).await;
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
            open.extend(proving.took(now));
            if of_version().any(|of| matches!(of.at, At::Runs)) {
                runs.get_or_insert(model);
            }
            let dir = accepted.get(&model.workload()).copied();
            if let Some(want) = self.prove(from, due, proving, there, dir, seen).await {
                wants.push(want);
            }
        }
        // One that has begun goes on before another begins.
        wants.sort_by_key(|want| want.proving.jobs.is_empty());
        for want in wants {
            let dir = accepted.get(&want.proving.workload());
            let file = dir.map(|dir| &dir.workload);
            if let Some(started) = self.start_next(from, want, runs, &open, file, seen).await {
                runs = Some(started);
            }
        }
    }

    /// Takes the proof of one model as far as it goes without another Job, and
    /// gives back the one that it wants next.
    async fn prove<'a>(
        &self,
        from: &From<'_>,
        due: &Result<Due, String>,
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
        // While the entry only has to follow the file, what is proven is the same.
        let follows = seen
            .leads
            .iter()
            .any(|l| l.workload == workload && matches!(l.step, Step::Follows { .. }));
        let kept = file.filter(|file| follows || as_accepted(model, file));
        let of = file.and_then(|file| proven_of(model, version, file));
        let of = of.unwrap_or_default();
        let on = runs_on(&from.record.files, cluster, model, version);
        let by = run_by(&of, &on);
        // Any change of the platform would bring that other server along.
        let is_due = due
            .as_ref()
            .is_ok_and(|due| runs_on(due, cluster, model, version) == on);
        if !is_due {
            // It says that it changes nothing of the server, so it comes after.
            let follows = |l: &&mut Leads| matches!(l.step, Step::Follows { .. });
            let of = seen.leads.iter_mut().filter(|l| l.workload == workload);
            of.filter(follows).for_each(|l| l.next = Next::Later);
        }
        let whole = kept.is_some() && is_due && proving.jobs.iter().all(|job| job.plan.of == by);
        let plans = Plan::all(model, version, traffic, proving.number);
        let plans: Result<Vec<Plan>, String> =
            plans.map(|plans| plans.into_iter().map(|plan| plan.run_by(&on)).collect());
        let turn = plans.as_ref().ok().filter(|_| whole);
        let turn = turn.map(|plans| proving.turn(plans));

        // What takes the server away writes down what was proven of it so far.
        let away = |l: &&mut Leads| {
            l.workload == workload && l.step.takes_the_server_away() && l.next.is_now()
        };
        if let Some(lead) = seen.leads.iter_mut().find(away) {
            let says_more = matches!(turn, Some(Turn::Ends(Verdict::Missed, _) | Turn::Untold(_)));
            if lead.step != Step::Stops || !says_more {
                if proving.runs() {
                    lead.next = Next::Later;
                    let then = match lead.step {
                        Step::Tries => "once the proof of the one before it has stopped",
                        _ => "once its proof has stopped",
                    };
                    let says = lead.waits(cluster, then);
                    seen.says(workload, says);
                    self.stop_all(from.on, &proving).await;
                } else if !proving.jobs.is_empty() {
                    let why = match (lead.step, &lead.why) {
                        (Step::Stops, _) => "its server does not come up any more".to_owned(),
                        (Step::TakesOff, _) => "the record no longer accepts the model".to_owned(),
                        // The same as its status and its pull request say.
                        (Step::Drops, Some(why)) => beside::goes_on_with(why),
                        _ => "the model's file has other settings by now".to_owned(),
                    };
                    let used_up = matches!(turn, Some(Turn::Ends(_, true)));
                    lead.entry = self
                        .evidence(from, &proving, traffic, &by, used_up, Some(&why))
                        .await;
                }
                return None;
            }
            // The end of its proof says why it is not open, and stops it too.
            seen.leads
                .retain(|l| l.workload != workload || l.step != Step::Stops);
        }
        let serves = serves_beside(from.platform, &workload);
        let never = unprovable(traffic);
        let file = kept.or(file.filter(|_| never.is_some()))?;

        let is_ready = seen.ready.contains(&workload);
        if !whole || never.is_some() {
            if proving.runs() {
                self.stop_all(from.on, &proving).await;
                self.leave_as_it_is(from, model, seen);
                seen.on_its_way.get_or_insert_with(|| workload.clone());
                let says = format!(
                    "placed on {cluster}: {}Tenir stops the part of its last proof that runs",
                    Does::Counts.before()
                );
                seen.says(workload, says);
                return None;
            }
            if let Some(never) = never {
                // It would hold its GPUs for nothing.
                let about = About {
                    record: from.record,
                    cluster,
                    charter: from.charter,
                    model,
                    version,
                    file,
                    number: proving.number,
                    of: &of,
                    serves,
                };
                let mut entry = None;
                if !proving.jobs.is_empty() {
                    let why = "no proof can send the calls that the model's file describes by now";
                    let made = self.evidence(from, &proving, traffic, &by, false, Some(why));
                    entry = Some(made.await?);
                }
                self.can_never_be_proven(from, &proving, &about, never, entry, seen);
                return None;
            }
            if !is_due {
                self.renews(from, due, &proving, traffic, &by, seen).await;
                return None;
            }
            let why = "the record says something else by now than what was to be proven";
            let entry = self.evidence(from, &proving, traffic, &by, false, Some(why));
            let entry = entry.await?;
            let body = format!(
                "What `{workload}` promises, or how it runs, is not what its last proof was of. This writes down what that proof took, and Tenir proves the model again after it."
            );
            let next = Next::Now(Box::new(from.platform.clone()));
            let lead = self.lead(from, &proving, Does::Counts, body, next, Some(entry));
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
            At::Unread(why, _) => Some(why),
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
        let turn = turn?;
        if follows && matches!(turn, Turn::Ends(..) | Turn::Untold(_)) {
            // What it says of its callers goes into the entry before they come.
            self.leave_as_it_is(from, model, seen);
            return None;
        }
        match turn {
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
                let entry = self.evidence(from, &proving, traffic, &by, used_up, None);
                let entry = entry.await?;
                if !is_ready || from.under_change {
                    // It goes on once it could answer them, and runs by what it
                    // was proven on.
                    if !is_ready {
                        seen.callers_stay.insert(workload);
                    }
                    self.leave_as_it_is(from, model, seen);
                    return None;
                }
                if self
                    .waits_for_the_count(from, &workload, version, seen)
                    .await
                {
                    self.leave_as_it_is(from, model, seen);
                    return None;
                }
                let mut next = from.platform.clone();
                let mut placed = next.models.iter_mut();
                let placed = placed.find(|m| m.workload() == workload)?;
                let evidence = "The entry of the proof in the changelog has what was measured, class by class.";
                let (mut over, body) = match (serves, placed.next_step()) {
                    (Some(serves), Some((_, opened))) => {
                        *placed = opened;
                        let over = taken_over(from.record, cluster, placed, serves, &version.id);
                        let moves = beside::moves_words(placed, &version.id);
                        (over, format!("{}. {moves} {evidence}", entry.1.reason))
                    }
                    _ => {
                        for version in &mut placed.versions {
                            (version.phase, version.weight) = (ModelPhase::Serving, 100);
                        }
                        let body = format!(
                            "{}. This lets its callers in, at {}. {evidence}",
                            entry.1.reason,
                            address(model)
                        );
                        (Vec::new(), body)
                    }
                };
                let next = Next::Now(Box::new(next));
                let mut lead = self.lead(from, &proving, Does::Opens, body, next, Some(entry));
                lead.decisions.append(&mut over);
                self.leads(from, lead, seen);
                None
            }
            turn @ (Turn::Ends(..) | Turn::Untold(_)) => {
                let (does, ends, used_up) = match turn {
                    Turn::Untold(why) if serves.is_some() => {
                        (Does::Unmeasured, Ends::Untold(why), true)
                    }
                    Turn::Untold(why) => (Does::Untold, Ends::Untold(why), true),
                    Turn::Ends(_, used_up) => (Does::Misses, Ends::Missed, used_up),
                    _ => (Does::Misses, Ends::Missed, false),
                };
                let why = match &ends {
                    Ends::Untold(why) => Some(why.as_str()),
                    _ => None,
                };
                let entry = self.evidence(from, &proving, traffic, &by, used_up, why);
                let entry = entry.await?;
                let about = About {
                    record: from.record,
                    cluster,
                    charter: from.charter,
                    model,
                    version,
                    file,
                    number: proving.number,
                    of: &of,
                    serves,
                };
                let (id, asked) = match about.after(&ends, Some(&entry.1)) {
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
                    _ => misses(&entry.1),
                };
                let mut lead = self.lead(from, &proving, does, body, next, Some(entry));
                lead.why = Some(why);
                lead.decisions.push((id, asked));
                self.leads(from, lead, seen);
                None
            }
        }
    }

    /// Writes the server of a version as it is due by now, before anything is
    /// proven on it or opens it. What was measured on the last one is given up.
    async fn renews(
        &self,
        from: &From<'_>,
        due: &Result<Due, String>,
        proving: &Proving<'_>,
        traffic: &Traffic,
        by: &str,
        seen: &mut Seen,
    ) {
        let (workload, cluster) = (proving.workload(), &self.cluster);
        if let Err(why) = due {
            self.leave_as_it_is(from, proving.model, seen);
            let says = format!(
                "placed on {cluster}: it is not proven yet. The platform cannot be written by the charter as it is now, so Tenir cannot go on, and ops mend that: {why}"
            );
            seen.says(workload, says);
            return;
        }
        let mut body = format!(
            "The charter, or this release of Tenir, gives the server of `{workload}` other settings than it runs by. This writes them, with whatever else of the platform is due the same way, and Tenir proves the model on that server after it."
        );
        let mut entry = None;
        if !proving.jobs.is_empty() {
            let why = "its server gets other settings than it was measured by";
            entry = self
                .evidence(from, proving, traffic, by, false, Some(why))
                .await;
            if entry.is_none() {
                return;
            }
            body.push_str(" What was measured until now counts for nothing, and the entry in the changelog has what that took.");
        }
        let next = Next::Now(Box::new(from.platform.clone()));
        let lead = self.lead(from, proving, Does::Renews, body, next, entry);
        self.leads(from, lead, seen);
    }

    /// Stops the server of a version whose calls no proof can send, and asks its
    /// team, as after a miss.
    fn can_never_be_proven(
        &self,
        from: &From<'_>,
        proving: &Proving<'_>,
        about: &About<'_>,
        never: Unsendable,
        entry: Option<(Id, ChangelogEntry)>,
        seen: &mut Seen,
    ) {
        let workload = proving.workload();
        let why = never.why.clone();
        let (id, asked) = match about.after(&Ends::Never(never), None) {
            Ok(asked) => asked,
            Err(why) => {
                self.say_once(format!("{workload} cannot be asked about: {why}"));
                return;
            }
        };
        let next = Self::with_stopped(from.platform, &workload, true);
        let mut lead = self.lead(from, proving, Does::Never, asks(&id, &asked), next, entry);
        lead.why = Some(why);
        lead.decisions.push((id, asked));
        self.leads(from, lead, seen);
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
        open: &[(Timestamp, u64)],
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
        let mut waits = |says: String| {
            seen.on_its_way.get_or_insert_with(|| workload.clone());
            seen.says(workload.clone(), format!("{ready}. {says}"));
        };
        if from.under_change {
            waits("Tenir proves it once the change of what models run on is over".to_owned());
            return None;
        }
        if let Some(other) = runs.map(PlacedModel::workload) {
            waits(if other == workload {
                "Tenir proves it once its last proof has stopped".to_owned()
            } else {
                format!("Tenir proves it after {other}: it proves one model of a team at a time")
            });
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
                        of: "",
                        serves: serves_beside(from.platform, &workload),
                    };
                    let (id, asked) = match about.hours(&room, whole) {
                        Ok(asked) => asked,
                        Err(why) => {
                            self.say_once(format!("ops cannot be asked about {workload}: {why}"));
                            return None;
                        }
                    };
                    let next = Next::Now(Box::new(from.platform.clone()));
                    let mut lead =
                        self.lead(from, &proving, Does::Asks, asks(&id, &asked), next, None);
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
        // Until then its server may be the one that the last commit made.
        let applied = self.gitops.applied(&self.models, &from.head.0).await;
        if !applied.is_ok_and(|applied| applied.synced) {
            let says = format!(
                "{ready}. Tenir proves it once Argo CD has applied `{}` as the record has it by now",
                self.models.name
            );
            seen.says(workload, says);
            return None;
        }
        let door_ca = match self.door(from, &workload).await {
            Ok(door_ca) => door_ca,
            Err(why) => {
                seen.says(workload, format!("{ready}. Tenir proves it {why}"));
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

    /// How long `workload` waits for the door, for its team, and whose turn it
    /// is: ops look only once that lasts. They read `why` in the keeper's log.
    pub(super) fn door_takes(&self, workload: &WorkloadRef, why: &str) -> String {
        if self.placing.door_misses(workload) < self.apply_within {
            return A_MOMENT.to_owned();
        }
        self.say_once(format!("the door in front of models is behind: {why}"));
        let pods: Vec<String> = behind(why).iter().map(|p| format!("`{p}`")).collect();
        let pods = if pods.is_empty() {
            String::new()
        } else {
            format!(", at {}", pods.join(" and "))
        };
        format!("That takes longer than it should, and ops look at the door{pods}")
    }

    /// Says of each model that is open whether its callers come in by now. Once
    /// they did, another model's routes change nothing of that.
    async fn opens_its_door(
        &self,
        from: &From<'_>,
        accepted: &BTreeMap<&WorkloadRef, &WorkloadDir>,
        seen: &mut Seen,
    ) {
        let mut lags = None;
        for model in &from.platform.models {
            let workload = model.workload();
            let Some(version) = model.answering() else {
                self.placing.is_on_trial(&workload);
                continue;
            };
            let Some(dir) = accepted.get(&workload) else {
                continue;
            };
            if !self.placing.is_let_in(&workload, &version.id) {
                if lags.is_none() {
                    lags = Some(self.models_door_lags(from.platform).await);
                }
                if let Some(Some(why)) = &lags {
                    let mut until = self.door_takes(&workload, why);
                    let says = if self.placing.was_on_trial(&workload) {
                        seen.on_its_way.get_or_insert_with(|| workload.clone());
                        opened(&self.cluster, model)
                    } else {
                        // It was open when this keeper began, so its line may
                        // say that it is somebody's turn.
                        if until == A_MOMENT {
                            until = "That takes a moment".to_owned();
                        }
                        let says = self.keeps(from, model, version, dir, seen).await;
                        format!("{says}. A pod of the door in front of models is behind the others")
                    };
                    seen.serves(workload, format!("{says}. {until}"));
                    continue;
                }
                self.placing.door_has_come(&workload);
                self.placing.lets_in(&workload, &version.id);
            }
            let says = self.keeps(from, model, version, dir, seen).await;
            seen.serves(workload, says);
        }
    }

    /// The certificate of the door's authority, once every pod of the door has
    /// the routes: a door that does not know the version yet would answer its
    /// proof as if there were none. Or what is missing, with its `once`.
    async fn door(&self, from: &From<'_>, workload: &WorkloadRef) -> Result<String, String> {
        const DOOR: &str = "once the door in front of models";
        if let Some(why) = self.models_door_lags(from.platform).await {
            return Err(format!("{DOOR_KNOWS}. {}", self.door_takes(workload, &why)));
        }
        self.placing.door_has_come(workload);
        match from.on.door_ca().await {
            Ok(Some(door_ca)) => Ok(door_ca),
            Ok(None) => Err(format!("{DOOR} has its certificate")),
            Err(why) => {
                self.say_once(format!("the door's certificate could not be read: {why}"));
                Err("once it can read the certificate of the door in front of models".to_owned())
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
        of: &str,
        used_up: bool,
        why: Option<&str>,
    ) -> Option<(Id, ChangelogEntry)> {
        let fitting = fitting(proving.model, traffic);
        let ran = proving.ran(crate::now());
        let proof = Proof {
            model: &fitting,
            version: proving.version,
            traffic,
            of,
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
            let key = format!("{}/{}/{}", of.calls, of.name, of.started);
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
        from: &From<'_>,
        proving: &Proving<'_>,
        does: Does,
        body: String,
        next: Next,
        entry: Option<(Id, ChangelogEntry)>,
    ) -> Leads {
        let (workload, cluster) = (proving.workload(), &self.cluster);
        let (team, id) = (&proving.model.team, &proving.version.id);
        let is_beside = serves_beside(from.platform, &workload).is_some();
        let title = match does {
            Does::Opens if is_beside => {
                format!("Let callers of {workload} on {cluster} in to its version {id}")
            }
            Does::Misses if is_beside => format!(
                "Take version {id} of {workload} off {cluster}, which misses what it promises, and ask {team}"
            ),
            Does::Never if is_beside => format!(
                "Take version {id} of {workload} off {cluster}, which can never be proven, and ask {team}"
            ),
            Does::Unmeasured => format!(
                "Take version {id} of {workload} off {cluster}, which could not be proven, and ask {team}"
            ),
            Does::Opens => format!("Open {workload} on {cluster} to its callers"),
            Does::Misses => format!(
                "Stop {workload} on {cluster}, which misses what it promises, and ask {}",
                proving.model.team
            ),
            Does::Never => format!(
                "Stop {workload} on {cluster}, which can never be proven, and ask {}",
                proving.model.team
            ),
            Does::Untold => {
                format!("Stop {workload} on {cluster}, which could not be proven, and ask ops")
            }
            Does::Counts => format!("Write down what the last proof of {workload} took"),
            Does::Renews => format!("Bring the server of {workload} on {cluster} up to date"),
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
        lead.decisions.extend(withdrawn_of_proofs(
            from.record,
            &self.cluster,
            &workload,
            over,
        ));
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

    /// Has what takes `model` away wait for a tick that sees what its proof took.
    fn waits_for_its_cost(&self, model: &PlacedModel, seen: &mut Seen) {
        let workload = model.workload();
        if on_trial(model).is_none() {
            return;
        }
        let away = |l: &&mut Leads| {
            l.workload == workload && l.step.takes_the_server_away() && l.next.is_now()
        };
        if let Some(lead) = seen.leads.iter_mut().find(away) {
            lead.next = Next::Later;
            let then = "once it knows what its proof took. The cluster does not say so now, and Tenir asks again by itself";
            let says = lead.waits(&self.cluster, then);
            seen.says(workload, says);
        }
    }

    /// Stops the Jobs of a proof that is over before its end. The next tick
    /// sees when they were gone.
    async fn stop_all(&self, on: &dyn OnCluster, proving: &Proving<'_>) {
        for of in proving.jobs.iter().filter(|of| matches!(of.at, At::Runs)) {
            self.stop(on, &proving.model.team, of).await;
        }
    }

    async fn stop(&self, on: &dyn OnCluster, team: &Name, of: &Of<'_>) {
        if let Some(job) = of.job {
            self.delete_proof(on, team, job).await;
        }
    }

    async fn delete_proof(&self, on: &dyn OnCluster, team: &Name, job: &Job) {
        if job.metadata.deletion_timestamp.is_some() {
            return;
        }
        let job = job.metadata.name.as_deref().unwrap_or_default();
        if let Err(why) = on.delete(team, job).await {
            self.say_once(format!(
                "the Job {}/{job} could not be deleted: {why}",
                models_namespace(team)
            ));
        }
    }
}
