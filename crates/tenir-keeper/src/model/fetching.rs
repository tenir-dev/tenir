// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The fetches of the placed models' files, on every tick: which Job starts,
//! which one goes, and what a team reads of its own.
//!
//! What to do is read from the record and from the cluster each time, so a
//! keeper that starts again goes on where the last one was. One thing is not
//! on the cluster: a pod that someone deleted by force may still run on a
//! node that does not answer, and only this keeper's memory has its node
//! (`Placing::still_on`).
//!
//! The contract of the Job is on `tenir_packs::render::model_fetch::fetch_job`.
//! Of it, this keeps:
//!
//! - One fetch at a time writes to a volume: before one starts, every other
//!   one of that model is deleted and its pods are gone.
//! - A team's fetches run one after the other, since its quota holds one. One
//!   that cannot start, such as for a Secret that is missing, gives its place
//!   to the team's next model that could, and comes again after it.
//! - A Job is over once it has `FailureTarget`, and its pod may still be
//!   there. Nothing else is fetched into that volume until the pod is gone.
//! - The files of a version that runs are fetched again when its server waits
//!   for them: on a cluster that was built again, the record says that the
//!   version serves, and its volume is empty. A Job that a person started for
//!   that, as `REBUILD.md` says, is this one, and goes on.
//! - A Job that failed is deleted only once its reason was read and the next
//!   one may start: until then the cluster is where that reason is kept.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{Event, Pod};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::{GitHost, Revision};
use tenir_packs::render::door::tenir_image;
use tenir_packs::render::model::checkpoints_claim;
use tenir_packs::render::model_door::{models_namespace, version_name};
use tenir_packs::render::model_fetch::{
    FETCH_DEADLINE_SECONDS, Fetch, fetch_guard, fetch_job, fetch_name, keys_needed,
};
use tenir_record::Name;
use tenir_record::changelog::CheckRecord;
use tenir_record::charter::Charter;
use tenir_record::model::{ModelPhase, ModelVersion, PlacedModel};
use tenir_record::platform::Platform;
use tenir_record::values::{ModelSource, WorkloadRef};
use tokio::time::Instant;

use super::fetch::{Failed, Kind, Progress};
use super::held::Merged;
use super::live::Watch;
use super::live::hold::Held;
use super::on_cluster::{Fetches, OnCluster};
use super::place::Said;
use super::reading::{FRESH_FOR, Read, Reading};
use super::reads::{Reads, Wanted};
use super::server::{self, Before, Last};
use super::shape::Sent;
use crate::checks::platform::{PullWait, judge, kubelet_cause};
use crate::checks::waits::{self, Cause, Seen, quote};
use crate::execute::Checker;
use crate::{DRAFT_AGAIN_AT_MOST, Keeper, RecordSource};

/// The keeper's part for the models that the record accepts.
#[derive(Default)]
pub struct Placing {
    /// The cluster that they run on. Without it nothing is placed and nothing
    /// is fetched, as in a build that serves no model.
    pub on: Option<Arc<dyn OnCluster>>,
    /// What the status says of each, as the last tick found it.
    pub(super) said: Mutex<BTreeMap<WorkloadRef, Said>>,
    memory: Mutex<BTreeMap<WorkloadRef, Memory>>,
    /// What Prometheus said of a proof's Jobs that ended, by their names, so
    /// that it is asked once while their entry waits for its merge.
    numbers: Mutex<BTreeMap<String, Vec<CheckRecord>>>,
}

/// What the keeper remembers of one model. It spares a question or words a
/// sentence, but for `nodes`.
#[derive(Default)]
struct Memory {
    files: Reading,
    /// The last fetch had no token, and the files ask for one by now.
    signs_in: bool,
    /// Since when the cluster lacks what a sync of Argo CD's brings the model
    /// next: the right to start its Job, its volume, the right to see its
    /// server.
    misses: Option<Instant>,
    /// Why its last fetch did not start.
    held: Option<String>,
    /// The nodes of the fetch's pods that had not ended when they were last
    /// seen, by pod. The cluster has none of this once such a pod is deleted
    /// by force, so a keeper that starts again does not know it.
    nodes: BTreeMap<String, String>,
    /// How its server ended while it started.
    ends: Ends,
    /// The version whose callers every pod of the door was seen to let in.
    let_in: Option<String>,
    /// This keeper saw it before it was open.
    on_trial: bool,
    /// Since when it waits for the door to have its routes.
    door: Option<Instant>,
    /// What its callers get, hour by hour.
    watch: Watch,
    /// What they send, day by day.
    sent: Sent,
    /// The version that gets no new call, with the number of its last proof, and
    /// since when. One that was proven again had calls since then.
    leaves: Option<(String, Instant)>,
    /// How long the version that takes over has answered nobody, in all.
    down: Option<Lasts>,
    /// How long it has lacked a copy while its callers come.
    lacks: Option<Lasts>,
    /// The steps of its callers to a newer version, by the versions that they
    /// led to and the number of that one's proof.
    merged: Option<(String, Vec<Merged>)>,
    /// What is known of the newer version while the older one is held.
    hold: Held,
}

/// How long something has been so, added up over the looks that found it so.
struct Lasts {
    /// What it is of.
    of: String,
    all: Duration,
    /// When the last look found it so. Nothing where that one did not.
    seen: Option<Instant>,
}

/// The most that one look adds, where the keeper looks more often: what was
/// between two that are further apart nobody saw. One that looks less often
/// adds the time of two of its own ticks at most.
const A_LOOK_ADDS: Duration = Duration::from_secs(60);

impl Lasts {
    /// It is so now, of `of`, for a keeper that looks once in `every`.
    fn more(lasts: &mut Option<Self>, of: &str, every: Duration) -> Duration {
        let now = Instant::now();
        let last = lasts.take().filter(|last| last.of == of);
        let all = last.map_or(Duration::ZERO, |last| {
            let since = last.seen.map_or(Duration::ZERO, |seen| now - seen);
            last.all + since.min(A_LOOK_ADDS.max(2 * every))
        });
        let (of, seen) = (of.to_owned(), Some(now));
        *lasts = Some(Self { of, all, seen });
        all
    }
}

/// What the keeper saw of a server's ends, of which the cluster keeps the last
/// alone.
#[derive(Default)]
struct Ends {
    /// The pod and the container that they are of.
    of: Option<(String, String)>,
    /// What each was, by its number.
    kinds: BTreeMap<u32, server::Kind>,
    /// Since when the fetch in the server's pod fails.
    fetch_fails_since: Option<jiff::Timestamp>,
}

/// How long a fetch may take to start its container before it gives its place
/// to another model of the team.
const STARTS_WITHIN: Duration = Duration::from_secs(5 * 60);

/// What a tick found of the files of the placed models.
#[derive(Default)]
pub(super) struct Files {
    /// The versions whose every file is in the volume.
    pub there: BTreeSet<(WorkloadRef, String)>,
    /// The models with a fetch on the cluster that has not left it.
    pub busy: BTreeSet<WorkloadRef>,
    /// The models whose fetches could not be read now. They are in `busy` too.
    pub unread: BTreeSet<WorkloadRef>,
    /// The versions that run, and whose volume has lost their files.
    pub again: BTreeMap<(WorkloadRef, String), Again>,
}

/// How it goes with files that are fetched again for a version that runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Again {
    /// What the status says of that.
    pub says: String,
    /// They come, or may still, without anybody who changes something first.
    pub goes: bool,
}

impl Again {
    /// `says` is what the status says of a fetch, as of a first one.
    fn of(says: &str, goes: bool) -> Self {
        let (first, rest) = says.split_at(says.chars().next().map_or(0, char::len_utf8));
        let first = first.to_uppercase();
        let says = format!(
            "its volume does not hold its files, and Tenir fetches them again. {first}{rest}"
        );
        Self { says, goes }
    }
}

/// How a Job is over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum End {
    Done,
    Failed {
        /// The Job's own, such as `DeadlineExceeded`.
        reason: String,
        at: Option<jiff::Timestamp>,
    },
}

/// How `job` is over, if it is. One whose tries are over says so with
/// `FailureTarget`, and with `Failed` only once no pod of it is left.
pub(super) fn end(job: &Job) -> Option<End> {
    let status = job.status.as_ref()?;
    if status.succeeded.unwrap_or(0) > 0 {
        return Some(End::Done);
    }
    let conditions = status.conditions.iter().flatten();
    conditions
        .filter(|c| c.status == "True")
        .find(|c| matches!(c.type_.as_str(), "Failed" | "FailureTarget"))
        .map(|c| End::Failed {
            reason: c.reason.clone().unwrap_or_default(),
            at: c
                .last_transition_time
                .as_ref()
                .and_then(|at| at.0.to_string().parse().ok()),
        })
}

pub(super) fn label<'a>(meta: &'a ObjectMeta, key: &str) -> &'a str {
    let labels = meta.labels.as_ref();
    labels.and_then(|l| l.get(key)).map_or("", String::as_str)
}

pub(super) fn name(meta: &ObjectMeta) -> &str {
    meta.name.as_deref().unwrap_or_default()
}

fn of_model(meta: &ObjectMeta) -> &str {
    label(meta, "tenir.dev/model")
}

pub(super) fn has_ended(pod: &Pod) -> bool {
    let phase = pod.status.as_ref().and_then(|s| s.phase.as_deref());
    matches!(phase, Some("Failed" | "Succeeded"))
}

fn node(pod: &Pod) -> Option<&str> {
    pod.spec.as_ref()?.node_name.as_deref()
}

/// Whether a container of `pod` ever ran.
pub(super) fn has_run(pod: &Pod) -> bool {
    let Some(status) = &pod.status else {
        return false;
    };
    let phase = status.phase.as_deref();
    let mut containers = status.container_statuses.iter().flatten();
    phase.is_some_and(|phase| phase != "Pending")
        || containers.any(|c| {
            c.last_state
                .as_ref()
                .is_some_and(|s| s.terminated.is_some())
                || c.state
                    .as_ref()
                    .is_some_and(|s| s.running.is_some() || s.terminated.is_some())
        })
}

/// How long ago `job` was created.
fn age(job: &Job) -> Duration {
    let made = job.metadata.creation_timestamp.as_ref();
    let made: Option<jiff::Timestamp> = made.and_then(|at| at.0.to_string().parse().ok());
    made.map_or(Duration::ZERO, since)
}

fn since(at: jiff::Timestamp) -> Duration {
    Duration::try_from(jiff::Timestamp::now().duration_since(at)).unwrap_or_default()
}

/// What of a Job's one container this build of Tenir would make otherwise by
/// now: its arguments, its image and the keys that it reads.
fn differs(made: &Job, wanted: &Job, of: impl Fn(&serde_json::Value) -> serde_json::Value) -> bool {
    let container = |job: &Job| {
        let job = serde_json::to_value(job).unwrap_or_default();
        of(&job["spec"]["template"]["spec"]["containers"][0])
    };
    container(made) != container(wanted)
}

fn signs_in(job: &Job) -> bool {
    let pod = job.spec.as_ref().and_then(|s| s.template.spec.as_ref());
    pod.and_then(|pod| pod.containers.first())
        .and_then(|c| c.env.as_ref())
        .is_some_and(|env| !env.is_empty())
}

/// `there` of `total` bytes, in the unit that suits the total.
fn of_all(progress: Progress) -> String {
    let (unit, called) = if progress.total >= 1_000_000_000 {
        (100_000_000, "GB")
    } else {
        (100_000, "MB")
    };
    let tenths = |bytes: u64| format!("{}.{}", bytes / unit / 10, bytes / unit % 10);
    format!(
        "{} of {} {called}",
        tenths(progress.there),
        tenths(progress.total)
    )
}

/// How a duration of the keeper's own is said.
fn minutes(of: Duration) -> String {
    match of.as_secs() / 60 {
        60 => "an hour".to_owned(),
        minutes => format!("{minutes} minutes"),
    }
}

/// Why a fetch's pod has not started, where the cluster says it, and what ops
/// do about it.
pub(super) fn holds(
    namespace: &str,
    charter: &Charter,
    source: &ModelSource,
    there: &Seen,
) -> Option<String> {
    let read_secret = charter.checkpoints.as_ref();
    let read_secret = read_secret.and_then(|c| c.read_secret.as_ref());
    if let (Some(secret), Some(message)) = (read_secret, config_error(there))
        && let Some(lacks) = lacks_a_key(message, secret.as_str(), namespace, source)
    {
        return Some(lacks);
    }
    let first = waits::first(namespace, there, jiff::Timestamp::now(), |pulls| {
        let judged = |wait: PullWait| {
            let cause = judge(&wait.image, kubelet_cause(&wait).as_deref());
            (wait, cause)
        };
        pulls.into_iter().map(judged).collect()
    })?;
    let registry = charter.registry();
    let pull_secret = registry.as_ref().and_then(|r| r.pull_secret());
    let words = first.words();
    match (&first.cause, pull_secret) {
        (Cause::Unsaid | Cause::NotReady, _) => None,
        (Cause::Image { refused: true }, Some(secret)) => Some(format!(
            "{words}. Ops see to it that the Secret `{secret}` in the namespace `{namespace}` holds a sign-in to the registry under the key `.dockerconfigjson`"
        )),
        _ => Some(words),
    }
}

/// What the cluster says of a container that lacks something it is made with.
fn config_error(there: &Seen) -> Option<&str> {
    let states = there.pods.iter().filter_map(|pod| pod.status.as_ref());
    states
        .flat_map(|s| s.container_statuses.iter().flatten())
        .filter_map(|c| c.state.as_ref()?.waiting.as_ref())
        .find(|w| w.reason.as_deref() == Some("CreateContainerConfigError"))?
        .message
        .as_deref()
}

/// Whether the scheduler says of a pod that the volume claim it needs is not
/// there. The claim may have come since.
fn has_no_claim(there: &Seen, claim: &str) -> bool {
    let missing = format!("persistentvolumeclaim \"{claim}\" not found");
    let states = there.pods.iter().filter_map(|pod| pod.status.as_ref());
    states
        .flat_map(|s| s.conditions.iter().flatten())
        .filter_map(|c| c.message.as_deref())
        .any(|message| message.contains(&missing))
}

/// The Secret, or the key of it, that `message` says is missing.
pub(super) fn lacks_a_key(
    message: &str,
    secret: &str,
    namespace: &str,
    source: &ModelSource,
) -> Option<String> {
    if !message.contains(secret) {
        return None;
    }
    let keys = keys_needed(source);
    if message.contains("find key") {
        let key = keys.iter().find(|key| message.contains(**key))?;
        return Some(format!(
            "the Secret `{secret}` in the namespace `{namespace}` has no key `{key}`. Ops add it"
        ));
    }
    let keys: Vec<String> = keys.iter().map(|key| format!("the key `{key}`")).collect();
    message.contains("not found").then(|| {
        format!(
            "the Secret `{secret}` is not in the namespace `{namespace}`. Ops make it there, with {}",
            keys.join(" and ")
        )
    })
}

/// The pods of `job` alone, with what the namespace says of them, of it and
/// of the volume that it fetches into.
pub(super) fn only(there: &Seen, job: &str, claim: &str) -> Seen {
    let of_job = |pod: &&Pod| label(&pod.metadata, "job-name") == job;
    let pods: Vec<Pod> = there.pods.iter().filter(of_job).cloned().collect();
    let about = |event: &&Event| {
        let about = &event.involved_object;
        let called = about.name.as_deref().unwrap_or_default();
        match about.kind.as_deref() {
            Some("Job") => called == job,
            Some("Pod") => pods.iter().any(|p| name(&p.metadata) == called),
            _ => called == claim,
        }
    };
    let events = there.events.iter().filter(about).cloned().collect();
    let claims = there.claims.iter().filter(|c| name(&c.metadata) == claim);
    Seen {
        claims: claims.cloned().collect(),
        events,
        pods,
    }
}

/// A node with a pod of a fetch that has not stopped, as far as anyone knows.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stuck {
    /// The node does not answer.
    Silent(String),
    /// The cluster does not say now whether it does.
    Unsaid(String),
}

impl Stuck {
    fn words(&self) -> String {
        match self {
            Self::Silent(node) => format!(
                "its pod on the node `{node}` has not stopped, and that node does not answer. It goes on once the node is back, or once ops delete the node from the cluster"
            ),
            Self::Unsaid(node) => format!(
                "its pod ran on the node `{node}`, and the cluster does not say now whether that node answers. Tenir asks again by itself"
            ),
        }
    }
}

impl Placing {
    pub(super) fn numbers(&self) -> MutexGuard<'_, BTreeMap<String, Vec<CheckRecord>>> {
        self.numbers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn memory(&self) -> MutexGuard<'_, BTreeMap<WorkloadRef, Memory>> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether what a tick asked Prometheus beside it is still on its way: the
    /// next tick may not have it. A test waits for that, so that what it reads
    /// does not hang on how fast the answers come.
    #[doc(hidden)]
    pub fn is_asking(&self) -> bool {
        let memory = self.memory();
        let mut models = memory.values();
        models.any(|of| of.watch.is_asking() || of.hold.is_asking())
    }

    /// For how long the cluster has lacked what a sync of Argo CD's brings
    /// `workload` next, now included.
    pub(super) fn misses(&self, workload: &WorkloadRef) -> Duration {
        let mut memory = self.memory();
        let memory = memory.entry(workload.clone()).or_default();
        memory.misses.get_or_insert_with(Instant::now).elapsed()
    }

    /// The cluster has it.
    pub(super) fn has_come(&self, workload: &WorkloadRef) {
        if let Some(memory) = self.memory().get_mut(workload) {
            memory.misses = None;
        }
    }

    /// Whether every pod of the door was seen to let the callers of `version`
    /// in.
    pub(super) fn is_let_in(&self, workload: &WorkloadRef, version: &str) -> bool {
        let memory = self.memory();
        let of = memory.get(workload).and_then(|of| of.let_in.as_deref());
        of == Some(version)
    }

    /// For how long `workload` has waited for the door, now included.
    pub(super) fn door_misses(&self, workload: &WorkloadRef) -> Duration {
        let mut memory = self.memory();
        let memory = memory.entry(workload.clone()).or_default();
        memory.door.get_or_insert_with(Instant::now).elapsed()
    }

    /// The door has its routes.
    pub(super) fn door_has_come(&self, workload: &WorkloadRef) {
        if let Some(memory) = self.memory().get_mut(workload) {
            memory.door = None;
        }
    }

    /// Whether the door was seen to send `version`, since its last proof, no new
    /// call.
    pub(super) fn is_left(&self, workload: &WorkloadRef, version: &str) -> bool {
        let memory = self.memory();
        let of = memory.get(workload).and_then(|of| of.leaves.as_ref());
        of.is_some_and(|(of, _)| of == version)
    }

    /// For how long the door has sent `version`, since its last proof, no new
    /// call, now included.
    pub(super) fn leaves(&self, workload: &WorkloadRef, version: &str) -> Duration {
        let mut memory = self.memory();
        let leaves = &mut memory.entry(workload.clone()).or_default().leaves;
        if leaves.as_ref().is_none_or(|(of, _)| of != version) {
            *leaves = Some((version.to_owned(), Instant::now()));
        }
        leaves
            .as_ref()
            .map_or(Duration::ZERO, |(_, at)| at.elapsed())
    }

    /// For how long in all `of`, a version since its proof, has answered nobody,
    /// now included, for a keeper that looks once in `every`.
    pub(super) fn is_down(&self, workload: &WorkloadRef, of: &str, every: Duration) -> Duration {
        let mut memory = self.memory();
        Lasts::more(
            &mut memory.entry(workload.clone()).or_default().down,
            of,
            every,
        )
    }

    /// It answers now, or nobody knows. For how long in all it did not, where it
    /// ever did not: that still counts.
    pub(super) fn is_not_down(&self, workload: &WorkloadRef, of: &str) -> Option<Duration> {
        let mut memory = self.memory();
        let down = memory.get_mut(workload)?.down.as_mut();
        let down = down.filter(|down| down.of == of)?;
        down.seen = None;
        Some(down.all)
    }

    /// For how long `of`, a version with so many copies, has lacked one, now
    /// included, for a keeper that looks once in `every`.
    pub(super) fn lacks_a_copy(
        &self,
        workload: &WorkloadRef,
        of: &str,
        every: Duration,
    ) -> Duration {
        let mut memory = self.memory();
        Lasts::more(
            &mut memory.entry(workload.clone()).or_default().lacks,
            of,
            every,
        )
    }

    /// It has all its copies.
    pub(super) fn has_its_copies(&self, workload: &WorkloadRef) {
        if let Some(memory) = self.memory().get_mut(workload) {
            memory.lacks = None;
        }
    }

    /// The steps that led the callers of `workload` to the versions of `key`.
    pub(super) fn merged(&self, workload: &WorkloadRef, key: &str) -> Option<Vec<Merged>> {
        let memory = self.memory();
        let (of, merged) = memory.get(workload)?.merged.as_ref()?;
        (of == key).then(|| merged.clone())
    }

    pub(super) fn has_merged(&self, workload: &WorkloadRef, key: String, merged: Vec<Merged>) {
        let mut memory = self.memory();
        memory.entry(workload.clone()).or_default().merged = Some((key, merged));
    }

    /// What is known of the hold of `workload`, until it is given back
    /// ([`Self::keeps_hold`]).
    pub(super) fn takes_hold(&self, workload: &WorkloadRef) -> Held {
        let mut memory = self.memory();
        std::mem::take(&mut memory.entry(workload.clone()).or_default().hold)
    }

    pub(super) fn keeps_hold(&self, workload: &WorkloadRef, hold: Held) {
        let mut memory = self.memory();
        memory.entry(workload.clone()).or_default().hold = hold;
    }

    /// It answers nobody yet.
    pub(super) fn is_on_trial(&self, workload: &WorkloadRef) {
        let mut memory = self.memory();
        memory.entry(workload.clone()).or_default().on_trial = true;
    }

    /// Whether this keeper saw it before it was open.
    pub(super) fn was_on_trial(&self, workload: &WorkloadRef) -> bool {
        self.memory().get(workload).is_some_and(|of| of.on_trial)
    }

    /// What is known of what its callers get. The keeper's one tick has it until
    /// it gives it back ([`Self::watches`]).
    pub(super) fn watch(&self, workload: &WorkloadRef) -> Watch {
        let mut memory = self.memory();
        std::mem::take(&mut memory.entry(workload.clone()).or_default().watch)
    }

    pub(super) fn watches(&self, workload: &WorkloadRef, watch: Watch) {
        let mut memory = self.memory();
        memory.entry(workload.clone()).or_default().watch = watch;
    }

    /// What is known of what its callers send, as [`Self::watch`].
    pub(super) fn sent(&self, workload: &WorkloadRef) -> Sent {
        let mut memory = self.memory();
        std::mem::take(&mut memory.entry(workload.clone()).or_default().sent)
    }

    pub(super) fn sends(&self, workload: &WorkloadRef, sent: Sent) {
        let mut memory = self.memory();
        memory.entry(workload.clone()).or_default().sent = sent;
    }

    /// Every pod of the door does now.
    pub(super) fn lets_in(&self, workload: &WorkloadRef, version: &str) {
        let mut memory = self.memory();
        memory.entry(workload.clone()).or_default().let_in = Some(version.to_owned());
    }

    /// What was seen of the server of `workload` before its `last` end, which is
    /// remembered too. Without one, what was seen is over.
    pub(super) fn before(&self, workload: &WorkloadRef, last: Option<&Last>) -> Before {
        let mut memory = self.memory();
        let ends = &mut memory.entry(workload.clone()).or_default().ends;
        let Some(last) = last else {
            *ends = Ends::default();
            return Before::default();
        };
        let of = (last.pod.clone(), last.container.clone());
        if ends.of.as_ref() != Some(&of) {
            ends.kinds.clear();
            ends.of = Some(of);
        }
        ends.kinds.insert(last.times, last.kind);
        ends.fetch_fails_since = last.fetch.map(|(since, got_on)| {
            let before = ends.fetch_fails_since.filter(|_| !got_on);
            before.map_or(since, |before| before.min(since))
        });
        let others = ends.kinds.values().filter(|kind| **kind != last.kind);
        Before {
            others: u32::try_from(others.count()).unwrap_or(0),
            fetch_fails_since: ends.fetch_fails_since,
        }
    }

    /// What the status says of a fetch that is not over. Why it cannot start is
    /// kept, so that the status still says it while another one is made.
    /// `within` is what a sync may take.
    fn goes(&self, workload: &WorkloadRef, going: Going, within: Duration) -> String {
        let going = match going {
            Going::Lacks(why) if self.misses(workload) >= within => Going::Held(why),
            Going::Lacks(_) => Going::Starts,
            Going::Starts => Going::Starts,
            going => {
                self.has_come(workload);
                going
            }
        };
        let mut memory = self.memory();
        let memory = memory.entry(workload.clone()).or_default();
        match going {
            Going::On(says) => {
                memory.held = None;
                says
            }
            Going::Held(why) | Going::Lacks(why) => held(memory.held.insert(why)),
            Going::Starts => memory
                .held
                .as_deref()
                .map_or_else(|| STARTS.to_owned(), held),
        }
    }

    /// Why the last fetch of `workload` did not start.
    fn held(&self, workload: &WorkloadRef) -> Option<String> {
        self.memory().get(workload)?.held.clone()
    }

    /// Forgets the models that the record neither accepts nor places.
    pub(super) fn keep(&self, models: &BTreeSet<WorkloadRef>) {
        self.memory().retain(|w, _| models.contains(w));
    }

    /// The checkpoint of a model that is accepted, read beside the ticks.
    pub(super) async fn checkpoint(
        &self,
        reads: &Arc<dyn Reads>,
        workload: &WorkloadRef,
        head: &Revision,
        wanted: Wanted,
        again_after: Duration,
        left: &mut Duration,
    ) -> Option<Read> {
        let mut files = match self.memory().get_mut(workload) {
            Some(memory) => std::mem::take(&mut memory.files),
            None => Reading::default(),
        };
        let read = files.of(reads, head, wanted, again_after, left).await;
        self.memory().entry(workload.clone()).or_default().files = files;
        read
    }

    /// The node that may still run a fetch of `workload` whose pod is no
    /// longer in the cluster's list: a pod can be deleted by force while its
    /// node does not answer, and it runs there until the node is back or gone.
    ///
    /// Only this keeper's memory has that node. Kubernetes keeps a pod in its
    /// list for longer only with a finalizer on the pod, and Tenir would need
    /// the right to write to pods to take that off again. So after a restart
    /// the next fetch may start beside such a pod. The two then sort it out in
    /// the volume: the older one stops once it sees the newer one
    /// ([`Kind::Overtaken`]).
    async fn still_on(
        &self,
        on: &dyn OnCluster,
        workload: &WorkloadRef,
        pods: &[Pod],
    ) -> Option<Stuck> {
        let mut nodes = match self.memory().get(workload) {
            Some(memory) => memory.nodes.clone(),
            None => BTreeMap::new(),
        };
        for pod in pods
            .iter()
            .filter(|p| of_model(&p.metadata) == workload.name.as_str())
        {
            let pod_name = name(&pod.metadata);
            match node(pod).filter(|_| !has_ended(pod)) {
                Some(node) => nodes.insert(pod_name.to_owned(), node.to_owned()),
                None => nodes.remove(pod_name),
            };
        }
        let mut held = None;
        for (pod, node) in nodes.clone() {
            if pods.iter().any(|p| name(&p.metadata) == pod) {
                continue;
            }
            match on.node_answers(&node).await {
                Ok(Some(true) | None) => {
                    nodes.remove(&pod);
                }
                Ok(Some(false)) => held = Some(Stuck::Silent(node)),
                Err(_) => held = Some(Stuck::Unsaid(node)),
            }
        }
        self.memory().entry(workload.clone()).or_default().nodes = nodes;
        held
    }
}

/// The node of `pod`, when it does not answer.
async fn silent_node(on: &dyn OnCluster, pod: Option<&Pod>) -> Option<Stuck> {
    let node = node(pod?)?;
    let silent = matches!(on.node_answers(node).await, Ok(Some(false)));
    silent.then(|| Stuck::Silent(node.to_owned()))
}

/// Whether a fetch that failed for `reason`, and said `kind`, can work when it
/// is only tried again.
fn passes(reason: &str, kind: Option<Kind>) -> bool {
    kind.is_none_or(Kind::can_pass) || reason == "DeadlineExceeded"
}

/// How long after such a failure the next fetch starts. Tenir cannot see that
/// a Secret, an access or a volume was mended, so it tries soon.
fn pause(reason: &str, kind: Option<Kind>) -> Duration {
    if passes(reason, kind) || kind.is_some_and(Kind::is_for_ops) {
        DRAFT_AGAIN_AT_MOST
    } else {
        FRESH_FOR
    }
}

/// One model of a team whose fetches a tick looks at.
struct Of<'a> {
    on: &'a dyn OnCluster,
    charter: &'a Charter,
    model: &'a PlacedModel,
    version: &'a ModelVersion,
    seen: &'a Fetches,
    image: &'a str,
}

impl Of<'_> {
    fn job(&self, signs_in: bool) -> Result<Job, String> {
        fetch_job(&Fetch {
            model: self.model,
            version: self.version,
            charter: self.charter,
            tenir_image: self.image,
            signs_in,
        })
    }

    /// Why `job` failed, as its last pod says it. Kubernetes keeps the pods of
    /// a Job until the Job is deleted, but for those that its time ran out on.
    async fn why(&self, job: &str) -> Option<Failed> {
        let pods = &self.seen.there.pods;
        let mut pods: Vec<&Pod> = pods
            .iter()
            .filter(|p| label(&p.metadata, "job-name") == job)
            .collect();
        pods.sort_by_key(|p| p.metadata.creation_timestamp.as_ref().map(|at| at.0));
        for pod in pods.into_iter().rev().filter(|p| has_ended(p)) {
            let states = pod.status.iter().flat_map(|s| &s.container_statuses);
            let message = states.flatten().find_map(|c| {
                let ended = c.state.as_ref()?.terminated.as_ref()?;
                Failed::read(ended.message.as_deref()?)
            });
            if message.is_some() {
                return message;
            }
            let log = self.on.log(&self.model.team, name(&pod.metadata)).await;
            if let Some(failed) = log.ok().as_deref().and_then(Failed::read) {
                return Some(failed);
            }
        }
        None
    }

    /// What a fetch that has not ended is at.
    async fn going(&self, job: &str) -> Going {
        let claim = checkpoints_claim(&self.model.name);
        let there = only(&self.seen.there, job, &claim);
        let at = |wanted: &str| {
            there.pods.iter().find(|p| {
                let phase = p.status.as_ref().and_then(|s| s.phase.as_deref());
                phase == Some(wanted)
            })
        };
        // A pod ends a moment before its Job does.
        if let Some(pod) = at("Running").or_else(|| at("Succeeded")) {
            let log = self.on.log(&self.model.team, name(&pod.metadata)).await;
            let unsure = log.is_err() || pod.metadata.deletion_timestamp.is_some();
            if unsure
                && !has_ended(pod)
                && let Some(stuck) = silent_node(self.on, Some(pod)).await
            {
                let stuck = stuck.words();
                return Going::On(format!("the fetch of its files does not go on: {stuck}"));
            }
            return Going::On(match log.as_deref().map(Progress::read) {
                Ok(Some(progress)) => {
                    format!("its files are being fetched, {} so far", of_all(progress))
                }
                Ok(None) => "its files are being fetched".to_owned(),
                Err(_) => HOW_FAR_UNSAID.to_owned(),
            });
        }
        let namespace = models_namespace(&self.model.team);
        if has_no_claim(&there, &claim) {
            return Going::Lacks(format!(
                "the volume claim `{claim}` is not in the namespace `{namespace}`. Ops look at whether Argo CD has applied `tenir-models`, which brings it"
            ));
        }
        if let Some(why) = holds(&namespace, self.charter, &self.version.source, &there) {
            return Going::Held(why);
        }
        // The Job starts its next try by itself.
        if !there.pods.iter().any(has_ended) {
            return Going::Starts;
        }
        let why = self.why(job).await;
        let why = why.map_or_else(
            || "a try of the fetch ended without saying why".to_owned(),
            |failed| failed.why.trim_end_matches('.').to_owned(),
        );
        Going::On(format!(
            "its files are not all there: {why}. The next try starts by itself"
        ))
    }
}

/// What a fetch whose Job is not over is at.
enum Going {
    /// It runs, or a try of it did, and this says how that goes.
    On(String),
    /// It cannot start, and why.
    Held(String),
    /// It cannot start before a sync of Argo CD's, and what is wrong once
    /// that has taken too long.
    Lacks(String),
    Starts,
}

/// How the fetch of a model that cannot start is said.
fn held(why: &str) -> String {
    format!("the fetch of its files cannot start yet: {why}")
}

/// How a model says that another one of its team is fetched now.
fn after(team: &Name, other: &str) -> String {
    format!("after those of {team}/{other}: Tenir fetches one model of a team at a time")
}

const STARTS: &str = "the fetch of its files is starting";

const HOW_FAR_UNSAID: &str = "its files are being fetched. The cluster does not say now how far that is, and Tenir asks again by itself";

/// The versions of `model` that run and whose files its volume does not hold:
/// a server of theirs waits for them, or a Job among `jobs` fetches them by now.
async fn lost<'m>(
    on: &dyn OnCluster,
    charter: &Charter,
    model: &'m PlacedModel,
    jobs: &[Job],
) -> Vec<&'m ModelVersion> {
    let now = jiff::Timestamp::now();
    // A version that comes may share its files, and their fetch, with one that
    // runs.
    let mut versions = model.versions.iter();
    let one_comes = versions.any(|v| v.phase == ModelPhase::Fetching);
    let runs = |v: &&ModelVersion| model.runs(v) && charter.fetches(&v.source);
    let mut lost = Vec::new();
    for version in model.versions.iter().filter(runs) {
        let called = version_name(model, version);
        let pods = on.pods_of(&model.team, &called).await;
        let waits = pods.is_ok_and(|pods| server::lacks_its_files(&pods, &called, now));
        let fetch = fetch_name(model, version);
        let goes = |job: &&Job| end(job).is_none() && job.metadata.deletion_timestamp.is_none();
        let mut jobs = jobs.iter().filter(goes);
        if waits || (!one_comes && jobs.any(|job| job.metadata.name == fetch)) {
            lost.push(version);
        }
    }
    lost
}

/// Whether `job` brought every file so long ago that a server would have seen
/// them by now.
fn is_long_done(job: &Job) -> bool {
    let ended = job.status.as_ref().and_then(|s| s.completion_time.as_ref());
    let ended: Option<jiff::Timestamp> = ended.and_then(|at| at.0.to_string().parse().ok());
    ended.is_some_and(|at| since(at) >= server::SEEN_WITHIN)
}

/// What comes after a fetch that failed.
struct After {
    /// The Job may go, and the next one start.
    again: bool,
    /// Nobody has to change anything first.
    passes: bool,
    says: String,
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// Carries the fetches of every placed model one step on. `stays` says
    /// whether the record still accepts a model: a fetch of one that it does
    /// not goes, before the model does.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn fetch_files(
        &self,
        on: &dyn OnCluster,
        reads: &Arc<dyn Reads>,
        charter: &Charter,
        platform: &Platform,
        head: &Revision,
        stays: impl Fn(&PlacedModel) -> bool,
        left: &mut Duration,
        said: &mut BTreeMap<WorkloadRef, String>,
    ) -> Files {
        let mut files = Files::default();
        // Without a class there is no volume that a Job could fill.
        if charter.checkpoint_class().is_none() {
            return files;
        }
        let image = tenir_image(platform, &self.packs);
        let teams: BTreeSet<&Name> = platform.models.iter().map(|m| &m.team).collect();
        for team in teams {
            let models = platform.models.iter().filter(|m| m.team == *team);
            let models: Vec<&PlacedModel> = models.collect();
            let comes = |model: &PlacedModel| {
                let mut versions = model.versions.iter();
                versions
                    .find(|v| v.phase == ModelPhase::Fetching)
                    .filter(|_| stays(model))
                    .cloned()
            };
            let seen = match on.fetches(team).await {
                Ok(seen) => seen,
                Err(why) => {
                    self.say_once(format!(
                        "the fetches of {team}'s models could not be read: {why}"
                    ));
                    for model in models {
                        files.busy.insert(model.workload());
                        files.unread.insert(model.workload());
                        if comes(model).is_some() {
                            said.insert(model.workload(), HOW_FAR_UNSAID.to_owned());
                        }
                        for version in lost(on, charter, model, &[]).await {
                            let version = (model.workload(), version.id.clone());
                            let again = Again::of(HOW_FAR_UNSAID, true);
                            files.again.insert(version, again);
                        }
                    }
                    continue;
                }
            };
            let mut all_lost: BTreeMap<&Name, Vec<&ModelVersion>> = BTreeMap::new();
            for model in models.iter().copied().filter(|m| stays(m)) {
                let lost = lost(on, charter, model, &seen.jobs).await;
                if !lost.is_empty() {
                    all_lost.insert(&model.name, lost);
                }
            }
            // Callers wait for the files of a version that runs, and nobody
            // yet for those of one that comes.
            let fetching = |model: &PlacedModel| {
                let lost = all_lost.get(&model.name).and_then(|lost| lost.first());
                lost.map(|v| (*v).clone()).or_else(|| comes(model))
            };
            let mut stuck: BTreeSet<&Name> = BTreeSet::new();
            // The models whose fetch has its part of the team's quota now.
            let mut active: BTreeSet<String> = seen
                .jobs
                .iter()
                .filter(|job| end(job).is_none())
                .map(|job| of_model(&job.metadata).to_owned())
                .chain(
                    seen.there
                        .pods
                        .iter()
                        .filter(|pod| !has_ended(pod))
                        .map(|pod| of_model(&pod.metadata).to_owned()),
                )
                .collect();
            // Whether a model would be fetched if the one under way gave its
            // place. One that could not start itself is no reason to.
            let mut one_waits = false;
            for model in &models {
                let known = active.contains(model.name.as_str());
                let Some(version) = fetching(model).filter(|_| !known) else {
                    continue;
                };
                if self.placing.held(&model.workload()).is_some() {
                    continue;
                }
                let mut jobs = seen.jobs.iter();
                let job = jobs.find(|job| of_model(&job.metadata) == model.name.as_str());
                one_waits |= match job.map(|job| (job, end(job))) {
                    None | Some((_, None)) => true,
                    Some((_, Some(End::Done))) => false,
                    Some((job, Some(End::Failed { reason, at }))) => {
                        let one = Of {
                            on,
                            charter,
                            model,
                            version: &version,
                            seen: &seen,
                            image: &image,
                        };
                        let failed = one.why(name(&job.metadata)).await;
                        let pause = pause(&reason, failed.map(|f| f.kind));
                        at.is_none_or(|at| since(at) >= pause)
                    }
                };
            }
            for job in &seen.jobs {
                let of = of_model(&job.metadata);
                if !models.iter().any(|m| m.name.as_str() == of) {
                    self.delete_fetch(on, team, job).await;
                }
            }
            for model in models.iter().copied() {
                let workload = model.workload();
                let still_on = self.placing.still_on(on, &workload, &seen.there.pods).await;
                let of = |meta: &ObjectMeta| of_model(meta) == model.name.as_str();
                let jobs: Vec<&Job> = seen.jobs.iter().filter(|j| of(&j.metadata)).collect();
                let pods = seen.there.pods.iter().filter(|p| of(&p.metadata));
                let pods: Vec<&Pod> = pods.filter(|p| !has_ended(p)).collect();
                let Some(version) = fetching(model) else {
                    for job in &jobs {
                        self.delete_fetch(on, team, job).await;
                    }
                    if !jobs.is_empty() || !pods.is_empty() || still_on.is_some() {
                        files.busy.insert(workload);
                    }
                    continue;
                };
                files.busy.insert(workload.clone());
                let one = Of {
                    on,
                    charter,
                    model,
                    version: &version,
                    seen: &seen,
                    image: &image,
                };
                let plain = match one.job(false) {
                    Ok(job) => job,
                    Err(why) => {
                        said.insert(workload, why);
                        continue;
                    }
                };
                let (current, old): (Vec<&Job>, Vec<&Job>) = jobs.into_iter().partition(|job| {
                    job.metadata.name == plain.metadata.name
                        && job.metadata.deletion_timestamp.is_none()
                        && !differs(job, &plain, |c| c["args"].clone())
                });
                for job in &old {
                    self.delete_fetch(on, team, job).await;
                }
                let others = |m: &&String| m.as_str() != model.name.as_str();
                let other = active.iter().find(others).cloned();
                if let Some(job) = current.first() {
                    let job_name = name(&job.metadata);
                    said.insert(
                        workload.clone(),
                        match end(job) {
                            None => {
                                let going = one.going(job_name).await;
                                let within = self.apply_within;
                                let says = self.placing.goes(&workload, going, within);
                                let of_job = |p: &&Pod| label(&p.metadata, "job-name") == job_name;
                                let mut tries = seen.there.pods.iter().filter(of_job);
                                // One that waits alone is made again long
                                // before its time runs out, which would take
                                // its pod, and what that waits for, away.
                                let within = if one_waits { STARTS_WITHIN } else { FRESH_FOR };
                                if age(job) >= within && !tries.any(has_run) {
                                    self.delete_fetch(on, team, job).await;
                                    active.remove(model.name.as_str());
                                }
                                says
                            }
                            Some(End::Done) => {
                                self.placing.has_come(&workload);
                                // The volume was emptied after it.
                                if all_lost.contains_key(&model.name) && is_long_done(job) {
                                    self.delete_fetch(on, team, job).await;
                                }
                                files.there.insert((workload, version.id.clone()));
                                "its files are there, and its server starts next".to_owned()
                            }
                            Some(End::Failed { reason, at }) => {
                                let running = pods.first().copied();
                                let after = self
                                    .after_failure(
                                        &one,
                                        &workload,
                                        job,
                                        &reason,
                                        at,
                                        running,
                                        other.as_deref(),
                                    )
                                    .await;
                                if !after.passes {
                                    stuck.insert(&model.name);
                                }
                                // The Job is where its reason is kept.
                                if after.again && other.is_none() {
                                    self.delete_fetch(on, team, job).await;
                                }
                                after.says
                            }
                        },
                    );
                    continue;
                }
                let earlier = "its files are fetched once an earlier fetch of it has stopped";
                if let Some(stuck) = still_on {
                    said.insert(workload, format!("{earlier}: {}", stuck.words()));
                    continue;
                }
                if !old.is_empty() || !pods.is_empty() {
                    let node = silent_node(on, pods.first().copied()).await;
                    said.insert(
                        workload,
                        match node {
                            Some(stuck) => format!("{earlier}: {}", stuck.words()),
                            None => earlier.to_owned(),
                        },
                    );
                    continue;
                }
                if let Some(other) = other {
                    let held = self.placing.held(&workload);
                    let held = held.map_or_else(String::new, |why| {
                        format!(". Its own fetch did not start: {why}")
                    });
                    said.insert(
                        workload,
                        format!("its files are fetched {}{held}", after(team, &other)),
                    );
                    continue;
                }
                let says = self.start_fetch(&one, reads, &workload, head, left).await;
                if says != STARTS {
                    said.insert(workload, says);
                    continue;
                }
                active.insert(model.name.to_string());
                let says = (self.placing).goes(&workload, Going::Starts, self.apply_within);
                said.insert(workload, says);
            }
            for model in models {
                let Some(lost) = all_lost.get(&model.name) else {
                    continue;
                };
                let (workload, first) = (model.workload(), lost[0]);
                let says = said.remove(&workload);
                let says = says.unwrap_or_else(|| STARTS.to_owned());
                let shares = |v: &ModelVersion| fetch_name(model, v) == fetch_name(model, first);
                let after = format!("its files are fetched after those of version {}", first.id);
                for version in lost {
                    let again = if shares(version) {
                        Again::of(&says, !stuck.contains(&model.name))
                    } else {
                        Again::of(&after, true)
                    };
                    files
                        .again
                        .insert((workload.clone(), version.id.clone()), again);
                }
                let Some(next) = comes(model) else {
                    continue;
                };
                if !shares(&next) {
                    said.insert(workload, after);
                    continue;
                }
                if files.there.contains(&(workload.clone(), first.id.clone())) {
                    files.there.insert((workload.clone(), next.id.clone()));
                }
                said.insert(workload, says);
            }
        }
        files
    }

    /// Deletes a fetch's Job, unless it is on its way out already.
    async fn delete_fetch(&self, on: &dyn OnCluster, team: &Name, job: &Job) {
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

    /// Starts the fetch of `one`, and says how that went.
    async fn start_fetch(
        &self,
        one: &Of<'_>,
        reads: &Arc<dyn Reads>,
        workload: &WorkloadRef,
        head: &Revision,
        left: &mut Duration,
    ) -> String {
        // Whether the files ask for a sign-in may have changed since the
        // model was placed.
        let known = self
            .placing
            .memory()
            .get(workload)
            .is_some_and(|m| m.signs_in);
        let signs_in = if known {
            true
        } else {
            let wanted = Wanted::of(&one.version.source, one.charter);
            let again_after = self.draft_again_after;
            let read = self
                .placing
                .checkpoint(reads, workload, head, wanted, again_after, left);
            match read.await {
                None => return "Tenir reads the list of its files, and then fetches them".into(),
                Some(Err(why)) => return super::place::unread(&why),
                Some(Ok(found)) => found.signed_in,
            }
        };
        let job = match one.job(signs_in) {
            Ok(job) => job,
            Err(why) => return why,
        };
        let Err(why) = one.on.start(&one.model.team, &job).await else {
            return STARTS.to_owned();
        };
        // The right to start it and the guard on that right come with a sync
        // of Argo CD's, a moment after the model is placed.
        self.say_once(format!("the fetch of {workload} was refused: {why}"));
        if self.placing.misses(workload) < self.apply_within {
            return format!(
                "the fetch of its files starts once Argo CD has applied Tenir's right to start it. If that takes longer than {}, something is wrong, and what ops look at is said here",
                minutes(self.apply_within)
            );
        }
        let said = quote(&why).unwrap_or_else(|| "nothing".to_owned());
        let namespace = models_namespace(&one.model.team);
        if why.contains(&fetch_guard(&one.model.team)) {
            format!(
                "the cluster refuses the fetch of its files, since the Job is not as Tenir made it. If something in the cluster writes into the Jobs that it admits, ops exempt those with the label `tenir.dev/job: model-fetch` in the namespace `{namespace}`. The cluster says: `{said}`"
            )
        } else {
            format!(
                "the cluster refuses the fetch of its files. Ops look at what Argo CD applied in the namespace `{namespace}`. The cluster says: `{said}`"
            )
        }
    }

    /// What comes after the fetch of `one`, whose Job failed for `reason`.
    /// `other` is the model of its team that is fetched now.
    #[allow(clippy::too_many_arguments)]
    async fn after_failure(
        &self,
        one: &Of<'_>,
        workload: &WorkloadRef,
        job: &Job,
        reason: &str,
        at: Option<jiff::Timestamp>,
        running: Option<&Pod>,
        other: Option<&str>,
    ) -> After {
        let failed = one.why(name(&job.metadata)).await;
        let why = match &failed {
            _ if reason == "DeadlineExceeded" => format!(
                "they did not all come in {} hours",
                FETCH_DEADLINE_SECONDS / 3_600
            ),
            Some(failed) => failed.why.trim_end_matches('.').to_owned(),
            None => format!(
                "the fetch ended without saying why. Ops find more in the events of the Job `{}` in the namespace `{}`",
                name(&job.metadata),
                models_namespace(&one.model.team)
            ),
        };
        let says = |then: &str| format!("its files are not all there: {why}. {then}");
        if let Some(pod) = running {
            let silent = silent_node(one.on, Some(pod)).await;
            let then = match (silent, node(pod)) {
                (Some(stuck), _) => {
                    format!("Nothing else is fetched for it yet: {}", stuck.words())
                }
                (None, Some(node)) => format!(
                    "Tenir fetches again once the pod of that fetch, on the node `{node}`, has stopped"
                ),
                (None, None) => "Tenir fetches again once the pod of that fetch has stopped".into(),
            };
            return After {
                again: false,
                passes: passes(reason, failed.as_ref().map(|f| f.kind)),
                says: says(&then),
            };
        }
        let kind = failed.as_ref().map(|f| f.kind);
        let secret = one.charter.checkpoints.as_ref();
        let secret = secret.is_some_and(|c| c.read_secret.is_some());
        if kind == Some(Kind::TokenMissing) && secret && !signs_in(job) {
            let mut memory = self.placing.memory();
            memory.entry(workload.clone()).or_default().signs_in = true;
            return After {
                again: true,
                passes: true,
                says: "its files ask for a sign-in by now, and Tenir fetches them again with the token that the charter names".into(),
            };
        }
        // Once the charter or Tenir's image is another, the reason may be
        // gone with it.
        let changed = one.job(signs_in(job)).is_ok_and(|wanted| {
            differs(job, &wanted, |c| serde_json::json!([c["image"], c["env"]]))
        });
        let (passes, pause) = (passes(reason, kind), pause(reason, kind));
        let waited = at.is_none_or(|at| since(at) >= pause);
        let then = if let Some(other) = other {
            format!("Tenir fetches again {}", after(&workload.team, other))
        } else if passes {
            // Where the fetch gave its reason, it says this itself.
            let from = match &failed {
                Some(_) => "",
                None => ", and goes on from what is there",
            };
            format!("Tenir fetches again within {}{from}", minutes(pause))
        } else {
            format!(
                "Tenir tries again every {} by itself",
                minutes(pause).trim_start_matches("an ")
            )
        };
        After {
            again: changed || waited,
            passes,
            says: says(&then),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What lasts adds up over the looks that found it so. One that found
    /// something else, or that nobody made, adds nothing.
    #[tokio::test(start_paused = true)]
    async fn what_lasts_adds_up_over_the_looks_that_found_it() {
        let (placing, model) = (
            Placing::default(),
            WorkloadRef::parse("growth/answers").unwrap(),
        );
        let after = async |seconds, of| {
            tokio::time::advance(Duration::from_secs(seconds)).await;
            placing
                .is_down(&model, of, Duration::from_secs(30))
                .as_secs()
        };
        assert_eq!(after(0, "a").await, 0);
        assert_eq!(after(30, "a").await, 30, "it goes on from look to look");
        assert_eq!(after(30, "a").await, 60);
        assert_eq!(placing.is_not_down(&model, "b"), None);
        let all = placing.is_not_down(&model, "a");
        assert_eq!(all, Some(Duration::from_secs(60)));
        assert_eq!(after(200, "a").await, 60, "it was up meanwhile");
        assert_eq!(after(30, "a").await, 90, "and what was before counts on");
        assert_eq!(after(3_600, "a").await, 150, "nobody looked for an hour");
        assert_eq!(after(30, "b").await, 0, "that is another one's");
        // A keeper that looks every five minutes misses nothing between two.
        let slow = Duration::from_secs(300);
        placing.is_down(&model, "c", slow);
        tokio::time::advance(Duration::from_secs(310)).await;
        assert_eq!(placing.is_down(&model, "c", slow).as_secs(), 310);
    }

    fn job(status: serde_json::Value) -> Job {
        serde_json::from_value(serde_json::json!({ "metadata": {}, "status": status })).unwrap()
    }

    /// Since Kubernetes 1.31 a Job with a pod that is still stopping has only
    /// `FailureTarget`.
    #[test]
    fn a_job_is_over_once_its_tries_are_whatever_becomes_of_its_pod() {
        let over = |kind: &str, status: &str| {
            end(&job(serde_json::json!({ "conditions": [{
                "type": kind, "status": status, "reason": "DeadlineExceeded",
                "lastTransitionTime": "2026-12-24T09:00:00Z",
            }] })))
        };
        let failed = Some(End::Failed {
            reason: "DeadlineExceeded".into(),
            at: "2026-12-24T09:00:00Z".parse().ok(),
        });
        assert_eq!(over("FailureTarget", "True"), failed);
        assert_eq!(over("Failed", "True"), failed);
        assert_eq!(over("FailureTarget", "False"), None);
        assert_eq!(over("Suspended", "True"), None);
        assert_eq!(end(&job(serde_json::json!({ "active": 1 }))), None);
        assert_eq!(
            end(&job(serde_json::json!({ "succeeded": 1 }))),
            Some(End::Done)
        );
    }

    #[test]
    fn how_much_is_there_is_said_in_one_unit() {
        let of = |there, total| of_all(Progress { there, total });
        assert_eq!(of(12_345_000_000, 16_400_000_000), "12.3 of 16.4 GB");
        assert_eq!(of(0, 16_400_000_000), "0.0 of 16.4 GB");
        assert_eq!(of(1_250_000, 270_000_000), "1.2 of 270.0 MB");
    }
}
