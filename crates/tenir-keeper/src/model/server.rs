// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the server of a version waits for while it is not ready, and when it
//! will not come up at all.
//!
//! Both are read from what the cluster shows now ([`Shown`]), so a keeper that
//! starts again says the same. Two things are not there, and the keeper
//! remembers them ([`Before`]). The version's own pods say it. Before it has
//! one, KServe does, in the conditions of the `LLMInferenceService`: those that
//! copy the state of the Deployment say nothing that the pods do not say
//! better, and the others say why KServe made no pod.
//!
//! Who reads it may never have seen Kubernetes. Each sentence says what is
//! wrong and whose turn it is, and the cluster's own words come last, where they
//! help ops.
//!
//! # How long a server is waited for
//!
//! Nothing that is known of a model gives an honest time: the size of its files
//! says nothing without the speed of the disk that they are on, a fetch
//! measured the network and not that disk, and the server compiles for its GPU
//! afterwards, which nothing measured. So there is one limit, and it is not
//! Tenir's guess: after [`STARTUP_SECONDS`] the kubelet starts the server again
//! from the beginning, so one that takes longer never comes up.
//!
//! That time runs from the start of the server's own container. A server that
//! waits for a node, for its quota, for its image or for a volume uses none of
//! it: ops cure those, and it goes on by itself.
//!
//! A server that ends is started again by the cluster. An end that will be the
//! same each time counts at once, and one that may pass counts once it came
//! again ([`enough`]). Each cause is counted by itself, as far as this keeper
//! saw the ends before the last ([`Before`]): the cluster keeps the last alone.
//!
//! Only ends of a start count. A server that had come up, and ended after that,
//! is no server that does not come up. The cluster does not tell how many of
//! its ends came after it was last up, so from then on it has an hour.
//!
//! # A pod that is put away
//!
//! A node that runs out of disk or memory puts the pod out, and one whose
//! plugin has no GPU to give refuses it. The cluster makes another pod then,
//! and leaves the one that failed, which counts here as an end of its own. The
//! same reason has to come three times, with ten minutes from the first to the
//! last, since a node may refuse ten pods in as many seconds while its plugin
//! starts again. They count for nothing once a later pod got past what ended
//! them: one that has its GPU, or one that has run for longer than each pod
//! did that was put out.
//!
//! # A fetch in the server's pod
//!
//! Where the charter keeps no files in volumes, the pod fetches them itself,
//! with its GPUs held. An outage of the hub ends that fetch every few seconds
//! and passes, so its ends are not counted: it is given up once it has failed
//! for an hour since it last got on. The cluster does not keep since when, so a
//! keeper that starts again counts that hour anew.

use std::time::Duration;

use k8s_openapi::api::core::v1::{
    ContainerState, ContainerStateTerminated, ContainerStatus, Event, Node, Pod, PodStatus,
};
use tenir_packs::render::model::{
    FETCHER, FROZEN_GRACE_SECONDS, GPU, SERVER, SERVER_POD_LABEL, STARTUP_SECONDS, WAITER,
    checkpoint_folder, checkpoints_claim,
};
use tenir_packs::render::model_door::{self, models_namespace, router_of, version_name};
use tenir_packs::render::model_fetch::FETCH_DEADLINE_SECONDS;
use tenir_record::Name;
use tenir_record::charter::{Charter, GpuType};
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::values::Timestamp;

use super::fetching::lacks_a_key;
use super::last_words::{self, End, Fetch};
use super::on_cluster::{POD_NAME_LABEL, Shown, label};
use crate::checks::platform::{PullWait, judge, kubelet_cause};
use crate::checks::probe::waiting_to_pull;
use crate::checks::waits::{self, Cause, Cure, Seen, Waiting, at, quote, within};

/// How long before the kubelet starts a server again Tenir gives it up: what
/// it said is still there then.
const BEFORE_THE_RESTART: Duration = Duration::from_secs(2 * 60);

/// How long the files may take to be seen in a volume that holds them.
pub(super) const SEEN_WITHIN: Duration = Duration::from_secs(5 * 60);

/// How long a server waits for its files before they are fetched again: longer
/// than a server that finds them takes, and a fetch that finds them ends at once.
const LACKS_AFTER: Duration = Duration::from_secs(60);

/// What a server has from when its container starts.
pub(super) const START: Duration = Duration::from_secs(STARTUP_SECONDS as u64);

/// How long a run lasts at most that never came up: its hour, the time that it
/// has to stop, and a minute for what the kubelet needs.
const A_START_LASTS: Duration =
    Duration::from_secs(STARTUP_SECONDS as u64 + FROZEN_GRACE_SECONDS + 60);

/// How long a run of the fetch lasts at least that got on: one that gets no
/// answer gives up well before.
const GETS_ON: Duration = Duration::from_secs(5 * 60);

/// For how long a fetch may fail.
const FETCH_FAILS_FOR: Duration = Duration::from_secs(60 * 60);

/// How long, at least, there has to be from the first pod that was put away to
/// the last.
const PUT_AWAY_FOR: Duration = Duration::from_secs(10 * 60);

/// How long something that takes seconds may take before ops look at it.
const LASTS: Duration = Duration::from_secs(10 * 60);

/// How much later than now an event of a pod whose probe keeps failing was
/// written at most: the kubelet lets one through every five minutes.
const AN_EVENT_LAGS: Duration = Duration::from_secs(6 * 60);

/// Whether a pod answers, and is not on its way out.
pub(super) fn is_ready(pod: &Pod) -> bool {
    let conditions = pod
        .status
        .iter()
        .flat_map(|s| s.conditions.iter().flatten());
    let mut ready = conditions.filter(|c| c.type_ == "Ready" && c.status == "True");
    !leaves(pod) && ready.next().is_some()
}

fn leaves(pod: &Pod) -> bool {
    pod.metadata.deletion_timestamp.is_some()
}

fn has_ended(pod: &Pod) -> bool {
    let phase = pod.status.as_ref().and_then(|s| s.phase.as_deref());
    matches!(phase, Some("Failed" | "Succeeded"))
}

/// Whether a server of the version called `name` waits for files that its volume
/// does not hold: the volume is new, as on a cluster that was built again, or
/// somebody emptied it.
pub(super) fn lacks_its_files(pods: &[Pod], name: &str, now: jiff::Timestamp) -> bool {
    let mine = pods
        .iter()
        .filter(|p| label(p, POD_NAME_LABEL) == Some(name));
    mine.filter(|p| !leaves(p) && !has_ended(p))
        .filter_map(|p| container(p, WAITER).and_then(runs_since))
        .any(|since| !within(Some(since), LACKS_AFTER, now))
}

/// Whether the scheduler finds no node for `pod`.
pub(super) fn unplaced(pod: &Pod) -> bool {
    !leaves(pod) && !has_ended(pod) && scheduler(pod).is_some()
}

/// What the scheduler says of a pod that it finds no node for.
fn scheduler(pod: &Pod) -> Option<&str> {
    let conditions = pod.status.as_ref()?.conditions.iter().flatten();
    let mut of = conditions.filter(|c| c.type_ == "PodScheduled" && c.status == "False");
    let said = of.find(|c| c.reason.as_deref() == Some("Unschedulable"))?;
    let message = said.message.as_deref().unwrap_or_default();
    // What follows says only that evicting pods would not help.
    message.split(" preemption: ").next()
}

fn containers(status: &PodStatus) -> impl Iterator<Item = &ContainerStatus> {
    let first = status.init_container_statuses.iter().flatten();
    first.chain(status.container_statuses.iter().flatten())
}

/// The container called `name` of `pod`.
fn container<'a>(pod: &'a Pod, name: &str) -> Option<&'a ContainerStatus> {
    containers(pod.status.as_ref()?).find(|c| c.name == name)
}

/// Since when a container runs, if it does.
fn runs_since(container: &ContainerStatus) -> Option<jiff::Timestamp> {
    let running = container.state.as_ref()?.running.as_ref()?;
    at(running.started_at.as_ref()?)
}

/// Whether the node of `pod` has let it in, with its GPUs: the kubelet writes
/// the state of its containers only then.
fn is_taken(pod: &Pod) -> bool {
    pod.status
        .as_ref()
        .is_some_and(|s| containers(s).next().is_some())
}

/// Since when `pod` runs: its first container began.
fn has_run_since(pod: &Pod) -> Option<jiff::Timestamp> {
    let began = containers(pod.status.as_ref()?).filter_map(|c| {
        let ended = c.state.as_ref().and_then(|s| s.terminated.as_ref());
        runs_since(c).or_else(|| at(ended?.started_at.as_ref()?))
    });
    began.min()
}

/// When `pod` was up last, before it was not ready: Kubernetes writes when that
/// changed last, and for a pod that was never ready that is when it began.
fn was_up_until(pod: &Pod) -> Option<jiff::Timestamp> {
    let status = pod.status.as_ref()?;
    let mut conditions = status.conditions.iter().flatten();
    let ready = conditions.find(|c| c.type_ == "Ready" && c.status != "True")?;
    let changed = at(ready.last_transition_time.as_ref()?)?;
    let began = at(status.start_time.as_ref()?)?;
    (changed.duration_since(began).as_secs() > 60).then_some(changed)
}

/// How the server of the version `called` so, which has to have `copies`, or its
/// router went away between `since` and `until`, by the `pods` of both that are
/// there now. Nothing when the same ones stood all of that time, and no
/// container of theirs ended or started in it. What came after it is no matter.
pub(super) fn went_away(
    pods: &[Pod],
    called: &str,
    copies: u32,
    (since, until): (Timestamp, Timestamp),
) -> Option<String> {
    let router = router_of(called);
    let server = |pod: &Pod| label(pod, SERVER_POD_LABEL.0) == Some(SERVER_POD_LABEL.1);
    for (what, of, copies) in [("server", called, copies.max(1)), ("router", &router, 1)] {
        let away = format!("the model's {what} went away while this part ran");
        let mut stood = 0;
        for pod in pods {
            if label(pod, POD_NAME_LABEL) != Some(of) || has_ended(pod) {
                continue;
            }
            if what == "server" && !server(pod) {
                continue;
            }
            let name = pod.metadata.name.as_deref().unwrap_or("?");
            let status = pod.status.as_ref();
            let all = || status.into_iter().flat_map(containers);
            let within = |at: &jiff::Timestamp| *at > since.as_jiff() && *at <= until.as_jiff();
            let starts = all()
                .filter_map(runs_since)
                .chain(all().filter_map(ran_since));
            let starts = starts.chain(created(pod));
            if let Some(last) = starts.filter(within).max() {
                let last = Timestamp::from_jiff(last);
                return Some(format!("{away}: its pod `{name}` runs only since {last}"));
            }
            if let Some(last) = all().flat_map(ends_of).filter(within).max() {
                let last = Timestamp::from_jiff(last);
                return Some(format!(
                    "{away}: a container of its pod `{name}` ended at {last}"
                ));
            }
            // What came before its containers has ended, or runs beside them.
            let main = status.and_then(|s| s.container_statuses.as_ref());
            let main = main.filter(|all| !all.is_empty() && !leaves(pod));
            let runs = main.is_some_and(|all| all.iter().all(|c| runs_since(c).is_some()));
            let after = |at: jiff::Timestamp| at > until.as_jiff();
            let later = created(pod).into_iter().chain(all().flat_map(ends_of));
            let later = later.chain(told_to_leave(pod)).any(after);
            if !runs && !later {
                return Some(format!("{away}: its pod `{name}` does not run"));
            }
            stood += 1;
        }
        if stood < copies {
            return Some(away);
        }
    }
    None
}

/// When `pod` was deleted: Kubernetes writes when its time to stop is over.
fn told_to_leave(pod: &Pod) -> Option<jiff::Timestamp> {
    let over = at(pod.metadata.deletion_timestamp.as_ref()?)?;
    let has = pod.metadata.deletion_grace_period_seconds.unwrap_or(0);
    Some(over - jiff::SignedDuration::from_secs(has))
}

/// Since when `container` ran before it started again last.
fn ran_since(container: &ContainerStatus) -> Option<jiff::Timestamp> {
    let before = container.last_state.as_ref()?.terminated.as_ref()?;
    at(before.started_at.as_ref()?)
}

/// When `container` ended, the last times that the cluster knows of.
fn ends_of(container: &ContainerStatus) -> impl Iterator<Item = jiff::Timestamp> {
    let states = [&container.state, &container.last_state];
    let ends = states.into_iter().flatten();
    ends.filter_map(|state| at(state.terminated.as_ref()?.finished_at.as_ref()?))
}

fn created(pod: &Pod) -> Option<jiff::Timestamp> {
    at(pod.metadata.creation_timestamp.as_ref()?)
}

/// `the node `gpu-1``, or the same without its name.
fn node_of(pod: &Pod) -> String {
    let node = pod.spec.as_ref().and_then(|s| s.node_name.as_deref());
    node.map_or_else(
        || "its node".to_owned(),
        |node| format!("the node `{node}`"),
    )
}

/// Why the last pod of a server is still there, once it takes too long to
/// stop: for ops.
fn hangs(pods: &[Pod], now: jiff::Timestamp) -> Option<String> {
    let stopping = pods.iter().filter_map(|pod| {
        let since = at(pod.metadata.deletion_timestamp.as_ref()?)?;
        (!within(Some(since), LASTS, now)).then_some((since, pod))
    });
    let (since, pod) = stopping.min_by_key(|(since, _)| *since)?;
    Some(format!(
        "The pod `{}` in the namespace `{}` has been stopping for {} minutes. Ops look at it on {}",
        pod.metadata.name.as_deref().unwrap_or_default(),
        pod.metadata.namespace.as_deref().unwrap_or_default(),
        now.duration_since(since).as_secs() / 60,
        node_of(pod)
    ))
}

impl Shown {
    /// What ops look at when a server that has to go is still there.
    pub(super) fn hangs(&self, now: jiff::Timestamp) -> Option<String> {
        hangs(&self.there.pods, now)
    }
}

/// `once`, `twice`, `3 times`.
fn times(n: usize) -> String {
    match n {
        0 | 1 => "once".to_owned(),
        2 => "twice".to_owned(),
        n => format!("{n} times"),
    }
}

/// A container of a server that ended while the server started.
pub(super) struct Ended<'a> {
    pub pod: String,
    pub container: String,
    /// It was started again since, or will be: its log is the one before.
    pub runs_again: bool,
    /// How often it ended.
    times: u32,
    how: &'a ContainerStateTerminated,
    of: &'a Pod,
}

impl Ended<'_> {
    /// How long its last run lasted.
    fn lasted(&self) -> Option<Duration> {
        let began = at(self.how.started_at.as_ref()?)?;
        let ended = at(self.how.finished_at.as_ref()?)?;
        Duration::try_from(ended.duration_since(began)).ok()
    }

    /// Whether its last run had come up, by its log or because it lasted longer
    /// than one that does not.
    fn had_come_up(&self, log: Option<&str>) -> bool {
        self.container == SERVER
            && (log.is_some_and(last_words::had_started)
                || self.lasted().is_some_and(|lasted| lasted > A_START_LASTS))
    }
}

/// The last end of a server's start, for the keeper to remember.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Last {
    pub pod: String,
    pub container: String,
    /// How often the container ended.
    pub times: u32,
    pub kind: Kind,
    /// Since when a fetch may have failed, and whether its last run got on.
    pub fetch: Option<(jiff::Timestamp, bool)>,
}

/// What the keeper saw of a server before its last end.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Before {
    /// How many of the container's ends had another cause than the last.
    pub others: u32,
    /// Since when the fetch in its pod fails.
    pub fetch_fails_since: Option<jiff::Timestamp>,
}

/// The container of the server called `name` that ended last, of a pod that is
/// not ready.
pub(super) fn ended<'a>(pods: &'a [Pod], name: &str) -> Option<Ended<'a>> {
    let (key, value) = SERVER_POD_LABEL;
    pods.iter()
        .filter(|p| label(p, POD_NAME_LABEL) == Some(name) && label(p, key) == Some(value))
        .filter(|p| !leaves(p) && !has_ended(p) && !is_ready(p))
        .find_map(|pod| {
            containers(pod.status.as_ref()?).find_map(|c| {
                let state = c.state.as_ref();
                let now = state.and_then(|s| s.terminated.as_ref());
                let before = c.last_state.as_ref().and_then(|s| s.terminated.as_ref());
                let how = now.or(before)?;
                // One that did its work ends well, and a server never does.
                let done = c.name != SERVER && now.is_some_and(|t| t.exit_code == 0);
                // `started` tells of the server's own alone: the kubelet writes
                // it on every container that runs and has no startup probe.
                if done || (c.name == SERVER && c.started == Some(true)) {
                    return None;
                }
                let runs = state.is_some_and(|s| s.running.is_some());
                let restarts = u32::try_from(c.restart_count).unwrap_or(0);
                Some(Ended {
                    pod: pod.metadata.name.clone()?,
                    container: c.name.clone(),
                    runs_again: now.is_none(),
                    times: restarts + u32::from(!runs),
                    how,
                    of: pod,
                })
            })
        })
}

/// Why a server does not come up, in what a team can do about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// It does not know the model's architecture.
    Architecture,
    /// The GPUs are too small.
    GpuMemory,
    /// A file is missing or broken.
    Files,
    /// The volume no longer holds the files that were in it.
    Emptied,
    /// The node's memory that goes with the GPUs is too little.
    Memory,
    /// It takes longer than it has.
    Slow,
    /// It cannot use the GPUs of its node.
    Driver,
    /// Its nodes put its pods away.
    PutAway,
    /// The fetch in its pod fails.
    Fetch(Fetch),
    /// It ended again and again.
    Unknown,
}

/// How often a server has to end so for it to count.
fn enough(kind: Kind) -> u32 {
    match kind {
        // The same image reads the same file each time.
        Kind::Architecture | Kind::Slow | Kind::Emptied => 1,
        // The last tenant of a GPU may still be leaving it, and a volume that
        // several nodes share may fail one read.
        Kind::GpuMemory | Kind::Files | Kind::Memory | Kind::Driver => 2,
        // Those of a fetch are not counted.
        Kind::PutAway | Kind::Unknown | Kind::Fetch(_) => 3,
    }
}

/// A server that will not come up, and why, in one sentence with no full stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Fails {
    pub kind: Kind,
    pub why: String,
    /// What ops do about it, after `they`, where they can.
    pub ops: Option<String>,
    /// The most tokens of prompt and answer together that the server said it
    /// has the memory for.
    pub holds: Option<u32>,
}

/// Where a server that is not ready is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum At {
    /// Nothing of it is on the cluster.
    Gone,
    /// It goes on, or will once someone did what this says.
    Goes(String),
    /// The same, and it fails now: a keeper that had given it up already does
    /// not take that back.
    Failing(String),
    Fails(Fails),
}

impl Fails {
    fn of(kind: Kind, why: String) -> Self {
        Self {
            kind,
            why,
            ops: None,
            holds: None,
        }
    }
}

/// Why a fetch fails, and who can do something about it.
struct OfAFetch {
    what: String,
    /// What ops do, after `they`.
    ops: Option<String>,
    /// What the team names in `model.source` instead.
    team: Option<&'static str>,
}

/// One version whose server is not ready.
pub(super) struct Of<'a> {
    pub cluster: &'a Name,
    pub charter: &'a Charter,
    pub model: &'a PlacedModel,
    pub version: &'a ModelVersion,
    pub shown: &'a Shown,
    pub before: Before,
    pub now: jiff::Timestamp,
}

/// How often a server ended without coming up.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Counts {
    /// Its last run had come up.
    CameUp,
    /// It was up until then, and has not come up since.
    Since(jiff::Timestamp),
    /// So often, all told.
    Times(u32),
}

/// A pod that failed, in the words of why.
struct PutAway {
    /// What happened, after `its last copy did not last: `.
    what: String,
    /// What ops look at, after `they `.
    ops: String,
    /// The reason, by which they are counted.
    reason: &'static str,
}

impl PutAway {
    /// Whether its node never let it run.
    fn was_refused(&self) -> bool {
        matches!(self.reason, "gpu" | "refused")
    }
}

pub(super) const NOBODY: &str = "Nobody has to do anything";

/// ` The cluster says: ...` after a sentence.
fn says(who: &str, raw: &str) -> String {
    quote(raw).map_or_else(String::new, |said| format!(". {who} says: `{said}`"))
}

impl Of<'_> {
    fn namespace(&self) -> String {
        models_namespace(&self.model.team)
    }

    fn name(&self) -> String {
        version_name(self.model, self.version)
    }

    fn charter_file(&self) -> String {
        format!("charter/{}.yaml", self.cluster)
    }

    /// The claim that the server reads its files from, if it reads one.
    fn claim(&self) -> Option<String> {
        match self.version.source.claim() {
            Some(claim) => Some(claim.to_owned()),
            None => self
                .charter
                .fetches(&self.version.source)
                .then(|| checkpoints_claim(&self.model.name)),
        }
    }

    /// `2 `nvidia-h100-80gb``: the GPUs of one copy.
    fn gpus(&self) -> String {
        let gpu = &self.version.gpu;
        format!("{} `{}`", gpu.count, gpu.kind)
    }

    /// What the server is at while nothing holds it. One on trial starts once
    /// Tenir saw its files come. Of one that serves, nobody knows it before its
    /// pod found them: the volume may be a new one by now.
    pub fn starts(&self, files_are_there: bool) -> &'static str {
        let fetched = self.charter.fetches(&self.version.source);
        if self.version.source.is_a_volume() {
            "its server is starting"
        } else if files_are_there || (fetched && self.version.phase.on_trial()) {
            "its files are there, and its server is starting"
        } else if fetched {
            "its server is starting"
        } else {
            "its server is starting, and fetches its files first"
        }
    }

    /// Whether every copy of the server answers by its pods, with what passes it
    /// its calls and the door: KServe may not have said so yet.
    pub fn answers(&self) -> bool {
        self.has_all() && self.ready(&router_of(&self.name())) > 0
    }

    /// Whether every copy of the server is ready.
    pub fn has_all(&self) -> bool {
        self.has_ready(self.version.replicas.max(1) as usize)
    }

    /// Whether a copy of the server is ready, however many others are not. The
    /// door sends it its calls also while its router is down.
    pub fn answers_at_all(&self) -> bool {
        self.has_ready(1)
    }

    fn has_ready(&self, copies: usize) -> bool {
        self.shown.door.is_none() && self.ready(&self.name()) >= copies
    }

    /// How many pods are ready of what goes by the name `called`: the server, or
    /// its router.
    fn ready(&self, called: &str) -> usize {
        let is_server = called == self.name();
        let (key, value) = SERVER_POD_LABEL;
        let pods = self.shown.there.pods.iter().filter(|p| is_ready(p));
        pods.filter(|p| label(p, POD_NAME_LABEL) == Some(called))
            .filter(|p| !is_server || label(p, key) == Some(value))
            .count()
    }

    pub fn read(&self) -> At {
        let shown = self.shown;
        if let Some(door) = &shown.door {
            let there = Seen {
                pods: door.clone(),
                ..shown.there.clone()
            };
            let why = self.of_tenirs(&there, model_door::NAMESPACE);
            return At::Goes(format!(
                "its server is ready, and the door in front of all models is not, so nothing can call it yet{why}"
            ));
        }
        if shown.is_gone() {
            return At::Gone;
        }
        let name = self.name();
        let (key, value) = SERVER_POD_LABEL;
        let (servers, routers): (Vec<&Pod>, Vec<&Pod>) = shown
            .there
            .pods
            .iter()
            .partition(|p| label(p, key) == Some(value));
        let mine = servers
            .iter()
            .filter(|p| label(p, POD_NAME_LABEL) == Some(&name));
        let all: Vec<&Pod> = mine.copied().collect();
        let put_away = self.put_away(&all);
        let mine: Vec<&Pod> = all.into_iter().filter(|p| !has_ended(p)).collect();
        if let Some(fails) = self.fails(&mine, &put_away) {
            return At::Fails(fails);
        }
        let ready: Vec<&Pod> = mine.iter().copied().filter(|p| is_ready(p)).collect();
        if ready.len() >= self.version.replicas.max(1) as usize {
            return At::Goes(self.beside_the_server(&ready, &routers));
        }
        let waits = mine.iter().find(|p| !leaves(p) && !is_ready(p)).copied();
        let last = put_away
            .last()
            .map(|(pod, why)| self.of_one_put_away(pod, why, put_away.len()));
        let fetcher = waits.and_then(|pod| container(pod, FETCHER));
        let fetches = fetcher.is_some_and(|c| {
            runs_since(c).is_some_and(|since| {
                c.restart_count == 0 || !within(Some(since), GETS_ON, self.now)
            })
        });
        if fetches {
            let fetches = "its server fetches its files now, and starts once they are there";
            return At::Goes(match last {
                Some(last) => format!("{fetches}. {last}"),
                None => format!("{fetches}. That can take hours. {NOBODY}"),
            });
        }
        let ended_well = |c: &ContainerStatus| {
            let state = c.state.as_ref().and_then(|s| s.terminated.as_ref());
            state.is_some_and(|t| t.exit_code == 0)
        };
        let waiter = waits.and_then(|pod| container(pod, WAITER));
        let starts = self.starts(fetcher.or(waiter).is_some_and(ended_well));
        let held = match waits {
            Some(pod) => self.of_a_pod(pod).or_else(|| self.of_kserve()),
            None => self.of_no_pod(&mine),
        };
        let says = match (held, last) {
            (Some(why), _) => format!("{starts}. It waits: {why}"),
            (None, Some(last)) => format!("{starts}. {last}"),
            (None, None) => match waits.and_then(|pod| self.is_at(pod)) {
                Some(why) => format!("{starts}. It waits: {why}"),
                None => starts.to_owned(),
            },
        };
        let fetch_fails = self.last().is_some_and(|last| last.fetch.is_some());
        if fetch_fails || shown.unread {
            At::Failing(says)
        } else {
            At::Goes(says)
        }
    }

    /// The last end of its start, unless its fetch gets on again.
    pub fn last(&self) -> Option<Last> {
        let ended = ended(&self.shown.there.pods, &self.name())?;
        if ended.had_come_up(self.shown.log.as_deref()) {
            return None;
        }
        let (kind, _) = self.how(&ended);
        let runs = container(ended.of, &ended.container).and_then(runs_since);
        let gets_on = runs.is_some_and(|since| !within(Some(since), GETS_ON, self.now));
        let fetch = (ended.container == FETCHER && !gets_on).then(|| {
            let got_on = ended.lasted().is_some_and(|lasted| lasted >= GETS_ON);
            let (began, finished) = (&ended.how.started_at, &ended.how.finished_at);
            let since = if got_on { finished } else { began };
            (since.as_ref().and_then(at).unwrap_or(self.now), got_on)
        });
        Some(Last {
            pod: ended.pod,
            container: ended.container,
            times: ended.times,
            kind,
            fetch,
        })
    }

    /// The time by the cluster's own clock, as far as `pod` has an event that
    /// tells it: its times are written there, and not by the keeper.
    fn now_there(&self, pod: &Pod) -> jiff::Timestamp {
        let probe = |e: &Event| e.reason.as_deref() == Some("Unhealthy");
        let event = self.shown.there.latest("Pod", &pod.metadata, probe);
        let Some(written) = event.and_then(waits::last_seen) else {
            return self.now;
        };
        self.now.clamp(written, written + AN_EVENT_LAGS)
    }

    /// Why the server will not come up, once that is known.
    fn fails(&self, pods: &[&Pod], put_away: &[(&Pod, PutAway)]) -> Option<Fails> {
        for pod in pods.iter().filter(|p| !leaves(p) && !is_ready(p)) {
            let long = |c: &ContainerStatus, limit: Duration| {
                runs_since(c).is_some_and(|since| !within(Some(since), limit, self.now_there(pod)))
            };
            let up_to = START - BEFORE_THE_RESTART;
            if container(pod, SERVER).is_some_and(|c| c.started != Some(true) && long(c, up_to)) {
                return Some(self.slow(
                    pod,
                    format!(
                        "it was not ready {} minutes after it started, and after {} the cluster starts it again from the beginning",
                        up_to.as_secs() / 60,
                        START.as_secs() / 60
                    ),
                ));
            }
            if container(pod, WAITER).is_some_and(|c| long(c, START)) {
                let folder = self.folder();
                return Some(Fails {
                    ops: Some(format!("look at {folder} and put them back")),
                    ..Fails::of(
                        Kind::Emptied,
                        format!("its files are no longer in {folder}, where they were"),
                    )
                });
            }
            let whole = Duration::from_secs(FETCH_DEADLINE_SECONDS);
            if container(pod, FETCHER).is_some_and(|c| long(c, whole)) {
                return Some(Fails::of(
                    Kind::Fetch(Fetch::Passes),
                    format!(
                        "its files did not all come from Hugging Face in {} hours, and it holds {} meanwhile",
                        FETCH_DEADLINE_SECONDS / 3_600,
                        self.gpus()
                    ),
                ));
            }
        }
        let ended = ended(&self.shown.there.pods, &self.name());
        ended
            .and_then(|ended| self.fails_by_an_end(&ended))
            .or_else(|| self.fails_by_its_pods(put_away))
    }

    fn slow(&self, pod: &Pod, why: String) -> Fails {
        let from = match self.claim() {
            Some(_) => self.volume(),
            None => format!("the disk of {}", node_of(pod)),
        };
        Fails {
            ops: Some(format!(
                "look at how fast {from} is read, and make that faster"
            )),
            ..Fails::of(Kind::Slow, why)
        }
    }

    /// `the volume `x` in the namespace `y``: where the server reads its files.
    fn volume(&self) -> String {
        format!(
            "the volume `{}` in the namespace `{}`",
            self.claim().unwrap_or_default(),
            self.namespace()
        )
    }

    /// The folder there that Tenir fetched them into.
    fn folder(&self) -> String {
        let folder = checkpoint_folder(&self.version.source);
        folder.map_or_else(
            || self.volume(),
            |folder| format!("the folder `{folder}` of {}", self.volume()),
        )
    }

    /// What ops do where the memory beside the GPUs is too little, after `they`.
    fn more_memory(&self) -> String {
        format!(
            "give it more memory with `gpus.{}.memoryPerGpu` in `{}`",
            self.version.gpu.kind,
            self.charter_file()
        )
    }

    /// `the memory of the node that ...`: what the charter gives it of that.
    fn memory(&self) -> String {
        let gpu = &self.version.gpu.kind;
        let has = self.charter.gpus.get(gpu);
        format!(
            "the memory of the node that the charter gives it (`gpus.{gpu}.memoryPerGpu`{})",
            has.map_or_else(String::new, |g| format!(", {}", g.memory_per_gpu))
        )
    }

    /// What the ends of the server's container count for.
    fn counts(&self, ended: &Ended<'_>) -> Counts {
        if ended.had_come_up(self.shown.log.as_deref()) {
            return Counts::CameUp;
        }
        let up = was_up_until(ended.of).filter(|_| ended.container == SERVER);
        up.map_or(Counts::Times(ended.times), Counts::Since)
    }

    /// Whether a server that ended so, and so often, is given up.
    fn is_enough(&self, kind: Kind, counts: Counts) -> bool {
        match (kind, counts) {
            (_, Counts::CameUp) => false,
            (Kind::Fetch(_), _) => {
                let since = self.before.fetch_fails_since;
                since.is_some_and(|since| !within(Some(since), FETCH_FAILS_FOR, self.now))
            }
            (_, Counts::Since(up)) => !within(Some(up), START, self.now),
            (_, Counts::Times(times)) => {
                times.saturating_sub(self.before.others) >= enough(kind)
                    || times >= enough(Kind::Unknown)
            }
        }
    }

    fn fails_by_an_end(&self, ended: &Ended<'_>) -> Option<Fails> {
        let counts = self.counts(ended);
        if counts == Counts::CameUp {
            return None;
        }
        let began = ended.how.started_at.as_ref().and_then(at);
        let probe = |e: &Event| {
            let said = e.message.as_deref().unwrap_or_default();
            e.reason.as_deref() == Some("Killing")
                && said.contains("failed startup probe")
                // And not an earlier run's.
                && waits::last_seen(e).is_none_or(|at| began.is_none_or(|began| at > began))
        };
        let pod = &ended.of.metadata;
        if ended.container == SERVER && self.shown.there.latest("Pod", pod, probe).is_some() {
            return Some(self.slow(
                ended.of,
                format!(
                    "it was not ready {} minutes after it started, and the cluster started it again from the beginning",
                    START.as_secs() / 60
                ),
            ));
        }
        let (kind, said) = self.how(ended);
        if !self.is_enough(kind, counts) {
            return None;
        }
        let holds = said.as_deref().and_then(last_words::holds);
        let mut ops = None;
        let why = match kind {
            Kind::Architecture => format!(
                "the model server does not know the architecture of `{}`",
                self.version.source
            ),
            Kind::GpuMemory => format!(
                "{} {} not have enough memory for this model with {} tokens of prompt and answer together",
                self.gpus(),
                if self.version.gpu.count == 1 {
                    "does"
                } else {
                    "do"
                },
                self.version.max_model_len
            ),
            Kind::Files => "a file of the model is missing or broken".to_owned(),
            Kind::Memory => {
                ops = Some(self.more_memory());
                format!("it took more than {}", self.memory())
            }
            Kind::Driver => {
                let node = node_of(ended.of);
                ops = Some(format!("look at the GPU driver of {node}"));
                format!("it cannot use the GPUs of {node}")
            }
            Kind::Fetch(why) => {
                let of = self.of_a_fetch(ended.of, why);
                ops = of.ops;
                format!(
                    "{}. That has lasted for an hour, and the server holds {} meanwhile",
                    of.what,
                    self.gpus()
                )
            }
            _ => match counts {
                Counts::Since(_) => {
                    "it had come up, ended, and has not come up again for an hour".to_owned()
                }
                _ => format!("it ended {} while it started", times(ended.times as usize)),
            },
        };
        let said = said.map_or_else(String::new, |said| format!(". It said: `{said}`"));
        Some(Fails {
            ops,
            holds,
            ..Fails::of(kind, format!("{why}{said}"))
        })
    }

    /// The pods of the server that failed before they came up, the last at the
    /// end, all for the reason of the last. The ones that the charter gave
    /// something else, or that came before it was up, say nothing of it now,
    /// and none does once a later pod got past what ended them.
    fn put_away<'p>(&self, all: &[&'p Pod]) -> Vec<(&'p Pod, PutAway)> {
        let hash = |pod: &&Pod| label(pod, "pod-template-hash").map(str::to_owned);
        let newest = all.iter().copied().max_by_key(|p| created(p));
        let hash_now = newest.as_ref().and_then(hash);
        let ready = all
            .iter()
            .filter(|p| is_ready(p))
            .filter_map(|p| created(p));
        let up = all
            .iter()
            .filter_map(|p| was_up_until(p))
            .chain(ready)
            .max();
        let mut failed: Vec<&Pod> = all.iter().copied().filter(|p| has_ended(p)).collect();
        failed.retain(|p| !leaves(p) && hash(p) == hash_now);
        failed.retain(|p| up.is_none_or(|up| created(p) > Some(up)));
        failed.sort_by_key(|p| created(p));
        let mut failed: Vec<_> = failed
            .into_iter()
            .map(|p| (p, self.why_put_away(p)))
            .collect();
        if let Some(reason) = failed.last().map(|(_, why)| why.reason) {
            failed.retain(|(_, why)| why.reason == reason);
        }
        let last = failed.last().and_then(|(p, _)| created(p));
        let later: Vec<&Pod> = all
            .iter()
            .copied()
            .filter(|p| !leaves(p) && !has_ended(p) && created(p) >= last)
            .collect();
        // The cluster makes the next pod as soon as one failed.
        let lasted = |p: &Pod| {
            let next = all.iter().filter_map(|n| created(n));
            let next = next.filter(|n| Some(*n) > created(p)).min()?;
            Duration::try_from(next.duration_since(created(p)?)).ok()
        };
        let is_past = if failed.iter().any(|(_, why)| why.was_refused()) {
            later.iter().any(|p| is_taken(p))
        } else {
            let longest = failed.iter().filter_map(|(p, _)| lasted(p)).max();
            let runs = later.iter().filter_map(|p| has_run_since(p)).min();
            runs.is_some_and(|since| !within(Some(since), longest.unwrap_or_default(), self.now))
        };
        if is_past {
            failed.clear();
        }
        failed
    }

    /// Why a pod failed, by the reason and the words that the kubelet gives
    /// (pkg/kubelet/eviction/helpers.go, lifecycle/predicate.go and
    /// nodeshutdown/nodeshutdown_manager_linux.go).
    fn why_put_away(&self, pod: &Pod) -> PutAway {
        let status = pod.status.as_ref();
        let reason = status.and_then(|s| s.reason.as_deref()).unwrap_or_default();
        let raw = status
            .and_then(|s| s.message.as_deref())
            .unwrap_or_default();
        let node = node_of(pod);
        let of = |reason, what: String, ops: String| PutAway { what, ops, reason };
        match reason {
            "Evicted" if raw.contains("exceed") => of(
                "limit",
                format!("it took more room on {node} than it may, and was put out"),
                format!("look at what takes that room on {node}"),
            ),
            "Evicted" if raw.contains("memory") || raw.contains("MemoryPressure") => of(
                "memory",
                format!("{node} ran low on memory and put it out"),
                format!("look at what takes the memory of {node}"),
            ),
            "Evicted" => of(
                "disk",
                if raw.contains("pid") || raw.contains("PIDPressure") {
                    format!("{node} ran low on something and put it out")
                } else {
                    format!("{node} ran low on disk and put it out")
                },
                format!("look at what fills {node}"),
            ),
            "Terminated" | "NodeShutdown" => of(
                "shutdown",
                format!("{node} was shut down"),
                "look at why the nodes with that GPU are shut down".to_owned(),
            ),
            _ if raw.contains(GPU) || reason == format!("OutOf{GPU}") => of(
                "gpu",
                format!("{node} had no GPU to give it, though the cluster had counted on one"),
                format!("look at the plugin that shows GPUs to Kubernetes on {node}"),
            ),
            _ if raw.contains("was rejected") || reason.starts_with("OutOf") => of(
                "refused",
                format!("{node} did not take it"),
                format!("look at why {node} refuses it"),
            ),
            _ => of(
                "other",
                format!("the cluster ended it on {node}"),
                format!("look at why, on {node}"),
            ),
        }
    }

    fn says_of(pod: &Pod) -> String {
        let status = pod.status.as_ref();
        let raw = status
            .and_then(|s| s.message.as_deref())
            .unwrap_or_default();
        says("The cluster", raw)
    }

    /// What comes of a server that does not come up again. One that served its
    /// callers is not taken down.
    fn gives_up(&self) -> String {
        if self.version.phase.on_trial() {
            let team = &self.model.team;
            return format!("Tenir takes the server down and asks {team} how it goes on");
        }
        format!(
            "ops look at `{}` in the namespace `{}`, since Tenir does not repair a model that serves yet",
            self.name(),
            self.namespace()
        )
    }

    /// The last pod that failed, once the cluster has made another.
    fn of_one_put_away(&self, pod: &Pod, why: &PutAway, count: usize) -> String {
        let count = match count {
            1 => String::new(),
            n => format!(", {} by now", times(n)),
        };
        format!(
            "Its last copy did not last{count}: {}. The cluster makes the next one by itself, and ops {}. If it goes on so, {}{}",
            why.what,
            why.ops,
            self.gives_up(),
            Self::says_of(pod)
        )
    }

    fn fails_by_its_pods(&self, put_away: &[(&Pod, PutAway)]) -> Option<Fails> {
        let (first, _) = put_away.first()?;
        let (last, why) = put_away.last()?;
        let lasts = !within(created(first), PUT_AWAY_FOR, created(last)?);
        (put_away.len() >= enough(Kind::PutAway) as usize && lasts).then(|| Fails {
            ops: Some(why.ops.clone()),
            ..Fails::of(
                Kind::PutAway,
                format!(
                    "{} copies of it did not last, one after the other, the last because {}{}",
                    put_away.len(),
                    why.what,
                    Self::says_of(last)
                ),
            )
        })
    }

    /// Why a container ended, and what it said last, ready for a code span.
    fn how(&self, ended: &Ended<'_>) -> (Kind, Option<String>) {
        // Kubernetes keeps the end of the log in the pod's status too, which is
        // mostly too short for the reason.
        let logs = [self.shown.log.as_deref(), ended.how.message.as_deref()];
        let mut logs = logs.into_iter().flatten();
        let killed = ended.how.reason.as_deref() == Some("OOMKilled");
        if ended.container == FETCHER {
            if killed {
                return (Kind::Fetch(Fetch::Memory), None);
            }
            let (why, line) = logs.find_map(last_words::of_a_fetch).unzip();
            let line = line.as_deref().and_then(quote);
            return (Kind::Fetch(why.unwrap_or(Fetch::Passes)), line);
        }
        if killed {
            return (Kind::Memory, None);
        }
        let (end, line) = logs.find_map(last_words::read).unzip();
        let kind = match end.unwrap_or(End::Other) {
            _ if ended.container != SERVER => Kind::Unknown,
            End::Architecture => Kind::Architecture,
            End::GpuMemory => Kind::GpuMemory,
            End::Files => Kind::Files,
            End::Driver => Kind::Driver,
            End::Other => Kind::Unknown,
        };
        (kind, line.as_deref().and_then(quote))
    }

    /// What a fetch in the pod of the server fails for, and who acts.
    fn of_a_fetch(&self, pod: &Pod, why: Fetch) -> OfAFetch {
        let source = &self.version.source;
        let secret = self.charter.checkpoints.as_ref();
        let secret = secret.and_then(|c| c.read_secret.as_ref());
        let token = |of: &str| match secret {
            Some(secret) => format!(
                "put the token of {of} into the Secret `{secret}` in the namespace `{}`",
                self.namespace()
            ),
            None => format!(
                "name a Secret with the token of {of} as `checkpoints.readSecret` in `{}`",
                self.charter_file()
            ),
        };
        let (what, ops, team) = match why {
            Fetch::Access => (
                format!("Hugging Face gives `{source}` only to accounts that were given access"),
                Some(token("such an account")),
                None,
            ),
            Fetch::Token => (
                format!("Hugging Face does not take the token with which `{source}` is read"),
                Some(token("an account that may read it")),
                None,
            ),
            Fetch::Gone => (
                format!(
                    "Hugging Face shows it no model `{source}`: it is no longer there, or it is private"
                ),
                Some(token("an account that sees it")),
                Some("another model"),
            ),
            Fetch::Revision => (
                format!("Hugging Face no longer has the commit of `{source}`"),
                None,
                Some("another commit"),
            ),
            Fetch::Closed => (
                format!("Hugging Face has closed `{source}` to everyone"),
                None,
                Some("another model"),
            ),
            Fetch::Disk => (
                format!("the disk of {} has no room for its files", node_of(pod)),
                Some(format!("make room on the disk of {}", node_of(pod))),
                None,
            ),
            Fetch::Memory => (
                format!("the fetch of its files took more than {}", self.memory()),
                Some(self.more_memory()),
                None,
            ),
            Fetch::Passes => (
                "its files do not come from Hugging Face".to_owned(),
                None,
                None,
            ),
        };
        OfAFetch { what, ops, team }
    }

    /// What is not ready beside a server that is.
    fn beside_the_server(&self, servers: &[&Pod], routers: &[&Pod]) -> String {
        if !routers.iter().any(|p| is_ready(p)) {
            let there = self.only(routers, &format!("{}-", router_of(&self.name())));
            let why = self.of_tenirs(&there, &self.namespace());
            return format!(
                "its server is ready, and the part of it that passes it each call is not{why}"
            );
        }
        let mut conditions = self.shown.kserve.iter().flatten();
        let ready = conditions.find(|c| c["type"] == "Ready");
        let said = ready.and_then(|c| c["message"].as_str());
        // Since when both are.
        let since = |pods: &[&Pod]| {
            let since = pods.iter().filter_map(|p| {
                let mut conditions = p.status.as_ref()?.conditions.iter().flatten();
                let ready = conditions.find(|c| c.type_ == "Ready" && c.status == "True")?;
                at(ready.last_transition_time.as_ref()?)
            });
            since.min()
        };
        let since = since(servers).zip(since(routers)).map(|(a, b)| a.max(b));
        let ops = match since.filter(|since| !within(Some(*since), LASTS, self.now)) {
            Some(since) => format!(
                " after {} minutes. Ops look at the LLMInferenceService `{}` in the namespace `{}`",
                self.now.duration_since(since).as_secs() / 60,
                self.name(),
                self.namespace()
            ),
            None => format!(". It takes a moment. {NOBODY}"),
        };
        format!(
            "all of its server is ready, and KServe, which runs it, has not said so yet{ops}{}",
            says("KServe", said.unwrap_or_default())
        )
    }

    /// What Tenir's own pods in `there` wait for, after a sentence that names
    /// them.
    fn of_tenirs(&self, there: &Seen, namespace: &str) -> String {
        match self.first(namespace, there) {
            Some(first) if !matches!(first.cause, Cause::Unsaid | Cause::NotReady) => {
                let (what, who) = (&first.what, first.said.as_ref());
                let who = who.map_or_else(String::new, |(who, w)| format!(". {who} says: `{w}`"));
                format!(": {what}. Ops look at it{who}")
            }
            _ => {
                format!(". It is starting. If that lasts, ops look at the namespace `{namespace}`")
            }
        }
    }

    /// These pods with what the namespace says of them, of the claim that the
    /// server reads, and of the ReplicaSets whose name begins with `sets`.
    fn only(&self, pods: &[&Pod], sets: &str) -> Seen {
        let there = &self.shown.there;
        let claim = self.claim();
        let events = there.events.iter().filter(|event| {
            let about = &event.involved_object;
            let called = about.name.as_deref().unwrap_or_default();
            match about.kind.as_deref() {
                Some("Pod") => pods.iter().any(|p| {
                    p.metadata.name.as_deref() == Some(called) && !self.is_mounted_since(p, event)
                }),
                // A pod that is there was made, whatever was refused before.
                Some("ReplicaSet") => pods.is_empty() && called.starts_with(sets),
                Some("PersistentVolumeClaim") => claim.as_deref() == Some(called),
                _ => false,
            }
        });
        Seen {
            pods: pods.iter().map(|p| (*p).clone()).collect(),
            claims: there
                .claims
                .iter()
                .filter(|c| claim.is_some() && c.metadata.name == claim)
                .cloned()
                .collect(),
            events: events.cloned().collect(),
        }
    }

    /// Whether `event` says that a volume of `pod` is not there, and it was
    /// after that: a pod pulls an image and runs a container only with all of
    /// its volumes.
    fn is_mounted_since(&self, pod: &Pod, event: &Event) -> bool {
        let volume = matches!(
            event.reason.as_deref(),
            Some("FailedMount" | "FailedAttachVolume" | "FailedMapVolume")
        );
        let ran = |c: &ContainerStatus| {
            let of = |s: &ContainerState| s.running.is_some() || s.terminated.is_some();
            c.state.as_ref().is_some_and(of) || c.last_state.as_ref().is_some_and(of)
        };
        let later = |e: &Event| {
            matches!(
                e.reason.as_deref(),
                Some("Pulling" | "Pulled" | "Created" | "Started")
            ) && waits::last_seen(e) >= waits::last_seen(event)
        };
        volume
            && (pod.status.as_ref().is_some_and(|s| containers(s).any(ran))
                || self
                    .shown
                    .there
                    .latest("Pod", &pod.metadata, later)
                    .is_some())
    }

    fn first(&self, namespace: &str, there: &Seen) -> Option<Waiting> {
        waits::first(namespace, there, self.now, |pulls| {
            let judged = |wait: PullWait| {
                let cause = judge(&wait.image, kubelet_cause(&wait).as_deref());
                (wait, cause)
            };
            pulls.into_iter().map(judged).collect()
        })
    }

    /// What a server waits for that has no pod: one that is still stopping,
    /// what the cluster refused, or what KServe says.
    fn of_no_pod(&self, leaving: &[&Pod]) -> Option<String> {
        if !leaving.is_empty() {
            let leaving: Vec<Pod> = leaving.iter().map(|p| (*p).clone()).collect();
            return Some(format!(
                "its last copy is still stopping, and the next one starts after it. {}",
                hangs(&leaving, self.now).unwrap_or_else(|| NOBODY.to_owned())
            ));
        }
        let namespace = self.namespace();
        let there = self.only(&[], &format!("{}-kserve-", self.name()));
        let first = self.first(&namespace, &there);
        first
            .and_then(|first| self.words(&first, &there))
            .or_else(|| self.of_kserve())
    }

    /// Why KServe made no pod, or changes none.
    fn of_kserve(&self) -> Option<String> {
        let mut conditions = self.shown.kserve.iter().flatten();
        let found = conditions.find(|c| {
            let reason = c["reason"].as_str().unwrap_or_default();
            let kserves = matches!(
                reason,
                "ConfigNotFound"
                    | "CombineBaseError"
                    | "InvalidRenderedConfig"
                    | "ValidationUnavailable"
                    | "ScalingCRDNotFound"
            ) || (reason.starts_with("Reconcile") && reason.ends_with("Error"));
            c["status"] != "True"
                && matches!(
                    c["type"].as_str(),
                    Some("PresetsCombined" | "MainWorkloadReady")
                )
                && kserves
        })?;
        let said = found["message"].as_str().unwrap_or_default();
        Some(self.lacks_the_secret(said).unwrap_or_else(|| {
            format!(
                "KServe, which runs the server, cannot make it. Ops look at the LLMInferenceService `{}` in the namespace `{}`{}",
                self.name(),
                self.namespace(),
                says("KServe", said)
            )
        }))
    }

    /// The Secret that the charter names for reading the files, when `message`
    /// says that it or a key of it is not there.
    fn lacks_the_secret(&self, message: &str) -> Option<String> {
        let secret = self.charter.checkpoints.as_ref()?.read_secret.as_ref()?;
        let source = &self.version.source;
        lacks_a_key(message, secret.as_str(), &self.namespace(), source)
    }

    /// What holds a server, by its pod.
    fn of_a_pod(&self, pod: &Pod) -> Option<String> {
        if let Some(ended) = ended(std::slice::from_ref(pod), &self.name()) {
            return Some(self.of_an_end(&ended));
        }
        let there = self.only(&[pod], "");
        if let Some(why) = self
            .first(&self.namespace(), &there)
            .and_then(|first| self.words(&first, &there))
        {
            return Some(why);
        }
        let since = container(pod, WAITER).and_then(runs_since)?;
        (!within(Some(since), SEEN_WITHIN, self.now)).then(|| {
            format!(
                "{} does not hold its files, and they were there. Ops look at that folder",
                self.folder()
            )
        })
    }

    /// What a server is at that nothing holds, by its pod.
    fn is_at(&self, pod: &Pod) -> Option<String> {
        let there = self.only(&[pod], "");
        let server = container(pod, SERVER)?;
        if runs_since(server).is_some() {
            return Some(if server.started == Some(true) {
                format!("the server has read the model, and is about to answer. {NOBODY}")
            } else {
                format!(
                    "the server reads the model into the memory of its GPU, for which it has {} minutes. {NOBODY}",
                    STARTUP_SECONDS / 60
                )
            });
        }
        let pull = there.latest("Pod", &pod.metadata, |e| {
            matches!(e.reason.as_deref(), Some("Pulling" | "Pulled"))
        });
        pull.filter(|e| e.reason.as_deref() == Some("Pulling"))
            .map(|_| format!("its node gets the image of the server, which is large and takes long the first time. {NOBODY}"))
    }

    /// A server that ended, and that the cluster starts again.
    fn of_an_end(&self, ended: &Ended<'_>) -> String {
        let (kind, said) = self.how(ended);
        let said = said.map_or_else(String::new, |said| format!(". It said: `{said}`"));
        let team = &self.model.team;
        let asks = self.gives_up();
        if let Kind::Fetch(why) = kind {
            let of = self.of_a_fetch(ended.of, why);
            let names = |names| format!("the team {team} names {names} in `model.source`");
            let who = match (of.ops, of.team) {
                (Some(ops), Some(other)) => format!("Ops {ops}, or {}", names(other)),
                (Some(ops), None) => format!("Ops {ops}"),
                (None, Some(other)) => names(other).replacen("the", "The", 1),
                (None, None) => NOBODY.to_owned(),
            };
            return format!(
                "{}. The cluster tries again by itself. {who}. Once that has lasted for an hour, {asks}, since the server holds {} meanwhile{said}",
                of.what,
                self.gpus()
            );
        }
        match self.counts(ended) {
            Counts::CameUp if ended.times >= enough(Kind::Unknown) => format!(
                "the server comes up and ends again, and has ended {} by now. The cluster starts it again by itself, and ops look at the pod `{}` in the namespace `{}`{said}",
                times(ended.times as usize),
                ended.pod,
                self.namespace()
            ),
            Counts::CameUp => format!(
                "the server had come up, and ended after that. The cluster starts it again by itself{said}"
            ),
            Counts::Since(_) => format!(
                "the server had come up, and has ended while it started again. The cluster starts it again by itself. If it is not up an hour after it was, {asks}{said}"
            ),
            Counts::Times(count) => {
                let same = count.saturating_sub(self.before.others);
                let more = enough(kind).saturating_sub(same).max(1);
                let next = (count + more).min(enough(Kind::Unknown));
                format!(
                    "the server ended {} while it started, and the cluster starts it again by itself. The {} time, {asks}{said}",
                    times(count as usize),
                    if next == 2 { "second" } else { "third" },
                )
            }
        }
    }

    /// The words for what waits first of the server's own, or nothing when that
    /// says no more than that it waits.
    fn words(&self, first: &Waiting, there: &Seen) -> Option<String> {
        let (namespace, charter) = (self.namespace(), self.charter_file());
        let team = &self.model.team;
        let raw = first.said.as_ref().map(|(_, said)| said.as_str());
        let raw = raw.unwrap_or_default();
        let said = says("The cluster", raw);
        let someone = first.cure == Cure::Someone;
        Some(match &first.cause {
            Cause::Volume { quota, .. } => {
                let ops = match (someone, quota) {
                    (true, true) => {
                        "Ops have the quota for volumes raised, and it goes on by itself"
                    }
                    (true, false) => "Ops change what the cluster names, and it goes on by itself",
                    _ => "The cluster tries again by itself. If that lasts, ops look at it",
                };
                format!(
                    "the volume with its files is not ready: {}. {ops}{said}",
                    first.what
                )
            }
            Cause::Refused if raw.contains("exceeded quota") => format!(
                "the quota of {team}'s models has no room for this server. It goes on by itself once another server of {team} has stopped, or once ops give {team} more in `allocations.{team}.gpus` of `{charter}`. The quota is `{}` in the namespace `{namespace}`{said}",
                quota_named(raw).unwrap_or("tenir-models"),
            ),
            Cause::Refused => {
                let ops = if someone {
                    "Ops change what refuses it, and it goes on by itself"
                } else {
                    "The cluster tries again by itself. If that lasts, ops look at it"
                };
                format!(
                    "the cluster did not let KServe make the server in the namespace `{namespace}`. {ops}{said}"
                )
            }
            Cause::Image { refused } => {
                let pulls = waiting_to_pull(&there.pods);
                let image = pulls.first().map(|w| w.image.as_str()).and_then(quote);
                let image = image.unwrap_or_else(|| "of the server".to_owned());
                let registry = self.charter.registry();
                let secret = registry.as_ref().and_then(|r| r.pull_secret());
                let ops = match (refused, secret) {
                    (true, Some(secret)) => format!(
                        "Ops see to it that the Secret `{secret}` in the namespace `{namespace}` holds a sign-in to the registry under the key `.dockerconfigjson`"
                    ),
                    (true, None) => format!(
                        "Ops let the cluster's nodes read that registry, or name a Secret with a sign-in as `registry.pullSecret` in `{charter}`"
                    ),
                    (false, _) if someone => {
                        "Ops put that image where the cluster looks for it, and it goes on by itself".to_owned()
                    }
                    (false, _) => {
                        "The cluster tries again by itself. If that lasts, ops look at that registry".to_owned()
                    }
                };
                format!("its node cannot get the image `{image}`. {ops}{said}")
            }
            Cause::Room => self.no_room(there.pods.first()?, there),
            Cause::Start => {
                let pod = there.pods.first()?;
                let of_a_secret = containers(pod.status.as_ref()?)
                    .filter_map(|c| c.state.as_ref()?.waiting.as_ref()?.message.as_deref())
                    .find_map(|message| self.lacks_the_secret(message));
                if let Some(lacks) = of_a_secret {
                    return Some(lacks);
                }
                let called = pod.metadata.name.as_deref().unwrap_or_default();
                if raw.contains("Multi-Attach") {
                    format!(
                        "the volume `{}` with its files is still attached to another node, and it can be on one alone. It goes on by itself once that node lets it go. If that lasts, ops look at which pod still uses it in the namespace `{namespace}`{said}",
                        self.claim().unwrap_or_default()
                    )
                } else {
                    format!(
                        "it has its node, and lacks something to start there. The cluster tries again by itself. If that lasts, ops look at the pod `{called}` in the namespace `{namespace}`{said}"
                    )
                }
            }
            // The server's own ends are told by [`ended`], and a server that is
            // not ready yet by what it is at.
            Cause::Crash { .. } | Cause::NotReady | Cause::Unsaid => return None,
        })
    }

    /// Why no node takes the server's pod.
    fn no_room(&self, pod: &Pod, there: &Seen) -> String {
        let gpu = &self.version.gpu;
        let charter = self.charter_file();
        if there.node_comes(pod, self.now) {
            return format!(
                "the cluster is adding a node with {}, which takes a while. {NOBODY}",
                self.gpus()
            );
        }
        let message = scheduler(pod).unwrap_or_default();
        let said = says("The scheduler", message);
        if message.contains("persistentvolumeclaim") && message.contains("not found") {
            let ops = if self.version.source.is_a_volume() {
                "The model's file names it in `model.source`: ops make it there, or its team names another"
            } else {
                "Ops look at whether Argo CD has applied `tenir-models`, which brings it"
            };
            return format!(
                "the volume claim `{}` with its files is not in the namespace `{}`. {ops}",
                self.claim().unwrap_or_default(),
                self.namespace()
            );
        }
        let mut conditions = pod
            .status
            .iter()
            .flat_map(|s| s.conditions.iter().flatten());
        let since = conditions.find(|c| c.type_ == "PodScheduled");
        let since = since.and_then(|c| at(c.last_transition_time.as_ref()?));
        if waits::may_get_a_node(since, self.now) {
            return format!(
                "no node has room for it so far. A cluster that adds nodes says so within two minutes, and Tenir looks again by itself. {NOBODY}"
            );
        }
        let by_nodes = self
            .shown
            .nodes
            .as_ref()
            .zip(self.charter.gpus.get(&gpu.kind));
        if let Some(why) = by_nodes.and_then(|(nodes, kind)| self.by_the_nodes(nodes, kind)) {
            return why;
        }
        if message.contains(&format!("Insufficient {GPU}")) {
            let (kind, count) = (&gpu.kind, gpu.count);
            let (taken, free) = if count == 1 {
                (
                    format!("every `{kind}` of the cluster is taken"),
                    "one is".to_owned(),
                )
            } else {
                (
                    format!("not enough `{kind}` are free on one node"),
                    format!("{count} are"),
                )
            };
            return format!(
                "{taken}. It goes on by itself once {free} free on one node. Ops stop something that holds one, or add a node, if it should not wait{said}"
            );
        }
        if message.contains("Insufficient cpu") || message.contains("Insufficient memory") {
            return format!(
                "a node with a free `{0}` has too little CPU or memory left beside it. Ops free some there, or ask for less in `gpus.{0}.cpuPerGpu` and `gpus.{0}.memoryPerGpu` of `{charter}`{said}",
                gpu.kind
            );
        }
        format!(
            "no node of the cluster takes it now. Ops look at why, and it goes on by itself{said}"
        )
    }

    /// Why no node can take it, as the nodes themselves tell. Nothing when one
    /// could if it were free.
    fn by_the_nodes(&self, nodes: &[Node], kind: &GpuType) -> Option<String> {
        let (gpu, charter) = (&self.version.gpu, self.charter_file());
        let has = |node: &&Node| {
            let labels = node.metadata.labels.as_ref();
            let mut wanted = kind.nodes.iter();
            wanted.all(|(k, v)| labels.and_then(|l| l.get(k)) == Some(v))
        };
        let of_the_type: Vec<&Node> = nodes.iter().filter(has).collect();
        if of_the_type.is_empty() {
            let wanted: Vec<String> = kind.nodes.iter().map(|(k, v)| format!("{k}={v}")).collect();
            return Some(format!(
                "the cluster has no node with `{0}`. Ops add one, or correct `gpus.{0}.nodes` in `{charter}`: it says that such a node has the label `{1}`",
                gpu.kind,
                wanted.join(",")
            ));
        }
        let names = |nodes: &[&Node]| {
            let names = nodes.iter().filter_map(|n| n.metadata.name.as_deref());
            let names: Vec<String> = names.take(3).map(|n| format!("`{n}`")).collect();
            names.join(", ")
        };
        let takes_work = |node: &&Node| {
            let conditions = node
                .status
                .iter()
                .flat_map(|s| s.conditions.iter().flatten());
            let mut ready = conditions.filter(|c| c.type_ == "Ready");
            let closed = node.spec.as_ref().and_then(|s| s.unschedulable) == Some(true);
            !closed && ready.all(|c| c.status == "True")
        };
        let open: Vec<&Node> = of_the_type.iter().copied().filter(takes_work).collect();
        if open.is_empty() {
            return Some(format!(
                "the nodes with `{}` take no new work now. Ops look at {}",
                gpu.kind,
                names(&of_the_type)
            ));
        }
        let gives = |node: &Node| {
            let gives = node.status.as_ref()?.allocatable.as_ref()?.get(GPU)?;
            gives.0.parse::<u32>().ok()
        };
        let most = open.iter().filter_map(|n| gives(n)).max().unwrap_or(0);
        if most == 0 {
            return Some(format!(
                "the cluster sees no GPU on its nodes for `{}`. Ops look at whether the plugin that shows GPUs to Kubernetes runs on {}",
                gpu.kind,
                names(&open)
            ));
        }
        (most < gpu.count).then(|| {
            format!(
                "one copy needs {}, and no node has more than {most} of them. Ops add a larger node, or correct `gpus.{}.perNode` in `{charter}`",
                self.gpus(),
                gpu.kind
            )
        })
    }
}

/// The name of the quota in the API server's `exceeded quota: <name>, ...`.
fn quota_named(said: &str) -> Option<&str> {
    let rest = said.split_once("exceeded quota: ")?.1;
    let name = rest.split(',').next()?.trim();
    (!name.is_empty() && !name.contains(' ')).then_some(name)
}
