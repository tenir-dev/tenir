// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the server of a version waits for while it is not ready, and when it
//! will not come up at all.
//!
//! Both are read from what the cluster shows now ([`Shown`]) and from nothing
//! else, so a keeper that starts again says the same. The version's own pods
//! say it. Before it has one, KServe does, in the conditions of the
//! `LLMInferenceService`: those that copy the state of the Deployment say
//! nothing that the pods do not say better, and the others say why KServe made
//! no pod.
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
//! again ([`enough`]).

use std::time::Duration;

use k8s_openapi::api::core::v1::{
    ContainerStateTerminated, ContainerStatus, Event, Node, Pod, PodStatus,
};
use tenir_packs::render::model::{
    FETCHER, GPU, SERVER, SERVER_POD_LABEL, STARTUP_SECONDS, WAITER, checkpoints_claim,
};
use tenir_packs::render::model_door::{self, models_namespace, router_of, version_name};
use tenir_packs::render::model_fetch::FETCH_DEADLINE_SECONDS;
use tenir_record::Name;
use tenir_record::charter::{Charter, GpuType};
use tenir_record::model::{ModelVersion, PlacedModel};

use super::fetching::lacks_a_key;
use super::last_words::{self, End};
use super::on_cluster::{POD_NAME_LABEL, Shown, label};
use crate::checks::platform::{PullWait, judge, kubelet_cause};
use crate::checks::probe::waiting_to_pull;
use crate::checks::waits::{self, Cause, Cure, Seen, Waiting, at, quote, within};

/// How long before the kubelet starts a server again Tenir gives it up: what
/// it said is still there then.
const BEFORE_THE_RESTART: Duration = Duration::from_secs(2 * 60);

/// How long the files may take to be seen in a volume that holds them.
const SEEN_WITHIN: Duration = Duration::from_secs(5 * 60);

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
                if done || c.started == Some(true) {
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
    /// The node's memory that goes with the GPUs is too little.
    Memory,
    /// It takes longer than it has.
    Slow,
    /// It ended again and again.
    Unknown,
}

/// How often a server has to end so for it to count.
fn enough(kind: Kind) -> u32 {
    match kind {
        // The same image reads the same file each time.
        Kind::Architecture | Kind::Slow => 1,
        // The last tenant of a GPU may still be leaving it, and a volume that
        // several nodes share may fail one read.
        Kind::GpuMemory | Kind::Files | Kind::Memory => 2,
        Kind::Unknown => 3,
    }
}

/// A server that will not come up, and why, in one sentence with no full stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Fails {
    pub kind: Kind,
    pub why: String,
}

/// Where a server that is not ready is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum At {
    /// Nothing of it is on the cluster.
    Gone,
    /// It goes on, or will once someone did what this says.
    Goes(String),
    Fails(Fails),
}

/// One version whose server is not ready.
pub(super) struct Of<'a> {
    pub cluster: &'a Name,
    pub charter: &'a Charter,
    pub model: &'a PlacedModel,
    pub version: &'a ModelVersion,
    pub shown: &'a Shown,
    pub now: jiff::Timestamp,
}

const NOBODY: &str = "Nobody has to do anything";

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

    /// What the server is at while nothing holds it.
    pub fn starts(&self, files_are_there: bool) -> &'static str {
        if self.version.source.is_a_volume() {
            "its server is starting"
        } else if files_are_there || self.charter.fetches(&self.version.source) {
            "its files are there, and its server is starting"
        } else {
            "its server is starting, and fetches its files first"
        }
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
        let mine: Vec<&Pod> = mine.copied().filter(|p| !has_ended(p)).collect();
        if let Some(fails) = self.fails(&mine) {
            return At::Fails(fails);
        }
        let ready = mine.iter().filter(|p| is_ready(p)).count();
        if ready >= self.version.replicas.max(1) as usize {
            return At::Goes(self.beside_the_server(&routers));
        }
        let waits = mine.iter().find(|p| !leaves(p) && !is_ready(p)).copied();
        let fetcher = waits.and_then(|pod| container(pod, FETCHER));
        if fetcher.is_some_and(|c| runs_since(c).is_some() && c.restart_count == 0) {
            return At::Goes(format!(
                "its server fetches its files now, and starts once they are there. That can take hours. {NOBODY}"
            ));
        }
        let ended_well = |c: &ContainerStatus| {
            let state = c.state.as_ref().and_then(|s| s.terminated.as_ref());
            state.is_some_and(|t| t.exit_code == 0)
        };
        let starts = self.starts(fetcher.is_some_and(ended_well));
        let why = match waits {
            Some(pod) => self.of_a_pod(pod).or_else(|| self.of_kserve()),
            None => self.of_no_pod(&mine),
        };
        At::Goes(match why {
            Some(why) => format!("{starts}. It waits: {why}"),
            None => starts.to_owned(),
        })
    }

    /// Why the server will not come up, once that is known.
    fn fails(&self, pods: &[&Pod]) -> Option<Fails> {
        let long = |c: &ContainerStatus, limit: Duration| {
            runs_since(c).is_some_and(|since| !within(Some(since), limit, self.now))
        };
        let limit = Duration::from_secs(STARTUP_SECONDS.into());
        let slow = || Fails {
            kind: Kind::Slow,
            why: format!(
                "it did not get ready in the {} minutes that the cluster gives it before it starts it again from the beginning",
                STARTUP_SECONDS / 60
            ),
        };
        for pod in pods.iter().filter(|p| !leaves(p) && !is_ready(p)) {
            if container(pod, SERVER)
                .is_some_and(|c| c.started != Some(true) && long(c, limit - BEFORE_THE_RESTART))
            {
                return Some(slow());
            }
            if container(pod, WAITER).is_some_and(|c| long(c, limit)) {
                return Some(Fails {
                    kind: Kind::Files,
                    why: format!(
                        "its files are no longer in the volume `{}`, where the fetch had put them",
                        self.claim().unwrap_or_default()
                    ),
                });
            }
            let whole = Duration::from_secs(FETCH_DEADLINE_SECONDS);
            if container(pod, FETCHER).is_some_and(|c| long(c, whole)) {
                return Some(Fails {
                    kind: Kind::Files,
                    why: format!(
                        "its files did not all come in {} hours",
                        FETCH_DEADLINE_SECONDS / 3_600
                    ),
                });
            }
        }
        let ended = ended(&self.shown.there.pods, &self.name())?;
        let probe = |e: &Event| {
            let said = e.message.as_deref().unwrap_or_default();
            e.reason.as_deref() == Some("Killing") && said.contains("failed startup probe")
        };
        let pod = &ended.of.metadata;
        if ended.container == SERVER && self.shown.there.latest("Pod", pod, probe).is_some() {
            return Some(slow());
        }
        let (kind, said) = self.how(&ended);
        if ended.times < enough(kind) {
            return None;
        }
        let gpu = &self.version.gpu.kind;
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
            Kind::Memory => format!(
                "it took more than the memory of the node that the charter gives it (`gpus.{gpu}.memoryPerGpu`{})",
                self.charter
                    .gpus
                    .get(gpu)
                    .map_or_else(String::new, |g| format!(", {}", g.memory_per_gpu))
            ),
            _ if ended.container == FETCHER => {
                format!("the fetch of its files ended {} times", ended.times)
            }
            _ => format!("it ended {} times while it started", ended.times),
        };
        let said = said.map_or_else(String::new, |said| format!(". It said: `{said}`"));
        Some(Fails {
            kind,
            why: format!("{why}{said}"),
        })
    }

    /// Why a container ended, and what it said last, ready for a code span.
    fn how(&self, ended: &Ended<'_>) -> (Kind, Option<String>) {
        let log = self.shown.log.as_deref().and_then(last_words::read);
        // Kubernetes keeps the end of the log in the pod's status too, which is
        // mostly too short for the reason.
        let kept = || ended.how.message.as_deref().and_then(last_words::read);
        let (end, line) = log.or_else(kept).unzip();
        let kind = match end.unwrap_or(End::Other) {
            _ if ended.how.reason.as_deref() == Some("OOMKilled") => {
                return (Kind::Memory, None);
            }
            _ if ended.container != SERVER => Kind::Unknown,
            End::Architecture => Kind::Architecture,
            End::GpuMemory => Kind::GpuMemory,
            End::Files => Kind::Files,
            End::Other => Kind::Unknown,
        };
        (kind, line.as_deref().and_then(quote))
    }

    /// What is not ready beside a server that is.
    fn beside_the_server(&self, routers: &[&Pod]) -> String {
        if !routers.iter().any(|p| is_ready(p)) {
            let there = self.only(routers, &format!("{}-", router_of(&self.name())));
            let why = self.of_tenirs(&there, &self.namespace());
            return format!(
                "its server is ready, and the router in front of it, which passes it each call, is not{why}"
            );
        }
        let mut conditions = self.shown.kserve.iter().flatten();
        let ready = conditions.find(|c| c["type"] == "Ready");
        let said = ready.and_then(|c| c["message"].as_str());
        format!(
            "its server and its router are ready, and KServe, which runs the server, has not said so yet{}",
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
                Some("Pod") => pods
                    .iter()
                    .any(|p| p.metadata.name.as_deref() == Some(called)),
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
            return Some(format!(
                "its last copy is still stopping, and the next one starts after it. {NOBODY}"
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

    /// What a server waits for by its pod.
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
        if let Some(since) = container(pod, WAITER).and_then(runs_since) {
            return (!within(Some(since), SEEN_WITHIN, self.now)).then(|| {
                format!(
                    "the volume `{}` in the namespace `{}` does not hold its files, and they were there. Ops look at that volume",
                    self.claim().unwrap_or_default(),
                    self.namespace()
                )
            });
        }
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
        let what = if ended.container == FETCHER {
            "the fetch of its files"
        } else {
            "the server"
        };
        let times = match ended.times {
            0 | 1 => "once".to_owned(),
            2 => "twice".to_owned(),
            times => format!("{times} times"),
        };
        let said = said.map_or_else(String::new, |said| format!(". It said: `{said}`"));
        format!(
            "{what} ended {times} while it started, and the cluster starts it again by itself. The {} time, Tenir takes the server down and asks {} how it goes on{said}",
            if enough(kind) == 2 { "second" } else { "third" },
            self.model.team
        )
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
        let by_nodes = self
            .shown
            .nodes
            .as_ref()
            .zip(self.charter.gpus.get(&gpu.kind));
        if let Some(why) = by_nodes.and_then(|(nodes, kind)| self.by_the_nodes(nodes, kind)) {
            return why;
        }
        if message.contains(&format!("Insufficient {GPU}")) {
            return format!(
                "every `{}` of the cluster is taken. It goes on by itself once {} free on one node. Ops stop something that holds one, or add a node, if it should not wait{said}",
                gpu.kind,
                if gpu.count == 1 {
                    "one is".to_owned()
                } else {
                    format!("{} are", gpu.count)
                },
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
