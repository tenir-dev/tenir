// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a step that is not ready waits for, in the cluster's own words.
//!
//! A cluster says why something does not start: in an event of a volume
//! claim that got no volume, in the scheduler's condition of a pod that
//! fits on no node, in the state of a container that cannot pull its image
//! or that keeps crashing. [`first`] finds the one that holds the others:
//! a pod that waits for its volume names the volume, and what waiting will
//! not cure comes before what may pass. Where the cluster gives no reason,
//! it says what is still waiting, and nothing more.
//!
//! A cluster's message can hold anything, and what is said here goes into
//! pull requests, decisions and terminals: [`quote`] takes secrets out of
//! it, keeps it to a readable length, and leaves nothing in it that could
//! end the code span it is put in.

use std::sync::LazyLock;
use std::time::Duration;

use k8s_openapi::api::core::v1::{ContainerStatus, Event, PersistentVolumeClaim, Pod};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
use regex::Regex;
use tenir_record::values::Quantity;

use super::platform::{PullCause, PullWait, scrubbed};
use super::probe::{ended, waiting_to_pull};

/// What a namespace holds, as far as a wait can be told from it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Seen {
    pub pods: Vec<Pod>,
    pub claims: Vec<PersistentVolumeClaim>,
    pub events: Vec<Event>,
}

/// Whether waiting cures it, as far as the cluster's words tell.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum Cure {
    /// Someone has to change something: a quota, an image's name, a node.
    Someone,
    /// It may pass by itself: a node that starts, a container that crashes
    /// until the database it needs is up.
    MayPass,
    /// The cluster gives no reason.
    Unsaid,
}

/// What kind of wait it is, the ones that hold others up first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cause {
    /// A volume claim without its volume. `stateful_set` is the one whose
    /// claim it is, when a pod of it mounts the claim.
    Volume {
        name: String,
        size: String,
        stateful_set: Option<String>,
        /// The cluster's words speak of a quota.
        quota: bool,
    },
    /// A StatefulSet, a ReplicaSet, a DaemonSet or a Job that the cluster
    /// does not let make its pods or its volume claims.
    Refused,
    /// An image that cannot be pulled.
    Image { refused: bool },
    /// A pod that fits on no node.
    Room,
    /// A pod that has its node, and that lacks something to start.
    Start,
    /// A container that keeps crashing. `silent` when its pod's status
    /// holds none of its last words.
    Crash {
        pod: String,
        container: String,
        silent: bool,
    },
    /// A pod that runs, and that its probe does not find ready.
    NotReady,
    /// Nothing says why.
    Unsaid,
}

impl Cause {
    fn rank(&self) -> u8 {
        match self {
            Self::Volume { .. } => 0,
            Self::Refused => 1,
            Self::Image { .. } => 2,
            Self::Room => 3,
            Self::Start => 4,
            Self::Crash { .. } => 5,
            Self::NotReady => 6,
            Self::Unsaid => 7,
        }
    }
}

/// One thing that waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub namespace: String,
    pub cause: Cause,
    pub cure: Cure,
    /// What waits, and what is wrong with it, in a few words without the
    /// cluster's: `volume claim ate-system/data-postgres-0 was refused`.
    pub short: String,
    /// The same with what one needs to know: the size, the image.
    pub what: String,
    /// Who says why, and the words, ready for a code span.
    pub said: Option<(&'static str, String)>,
}

impl Waiting {
    /// What waits, and why in the cluster's words, with no full stop.
    pub fn words(&self) -> String {
        match &self.said {
            Some((who, words)) => format!("{}. {who} says: `{words}`", self.what),
            None => self.what.clone(),
        }
    }

    /// Whether this one says more of why a step waits than `other`: what
    /// someone has to change first, then what holds others up.
    pub fn before(&self, other: &Self) -> bool {
        (self.cure, self.cause.rank()) < (other.cure, other.cause.rank())
    }
}

/// How long a pod may wait for a node before its wait counts as one that
/// waiting does not cure: a cluster that adds nodes says so within this.
const NODE_WITHIN: Duration = Duration::from_secs(2 * 60);

/// How long the word of a node on its way holds.
const NODE_COMES_WITHIN: Duration = Duration::from_secs(10 * 60);

/// How long ago a container that runs now may have crashed to count as one
/// that keeps crashing: the kubelet's back-off is five minutes at most.
const CRASHED_WITHIN: Duration = Duration::from_secs(10 * 60);

/// The most of a cluster's message that is quoted, in characters: its
/// start, which says what was tried, and its end, which says why not.
const START_CHARS: usize = 140;
const END_CHARS: usize = 260;

macro_rules! pattern {
    ($name:ident, $text:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($text).expect("the pattern"));
    };
}

pattern!(
    QUOTA,
    r"(?i)quota|volumelimitexceeded|resource_?exhausted|(volume|storage|disk)s? limit exceeded|exceeds? .*\b(limit|maximum)\b"
);
// A limit on how fast one may ask passes by itself.
pattern!(
    RATE,
    r"(?i)rate.?limit|requestlimitexceeded|throttl|too ?many ?requests|per (minute|second)"
);
pattern!(
    NO_VOLUME,
    r"(?i)invalid_?argument|permission_?denied|unauthenticated|unauthorized|forbidden|access ?denied|not authorized|storageclass\S* .*not found|no storage class is set"
);
pattern!(
    NO_IMAGE,
    r"(?i)manifest unknown|name unknown|does not exist|no match for platform|no matching manifest|invalid reference|\bnot found\b"
);
pattern!(
    NOT_ALLOWED,
    r"(?i)exceeded quota|violates podsecurity|denied the request|is forbidden"
);
pattern!(NOT_MADE_YET, r"(?i)error looking up service account");
pattern!(
    NODE_STARTS,
    r"node\.kubernetes\.io/(not-ready|unreachable|network-unavailable)|node\.cloudprovider\.kubernetes\.io/uninitialized|node\.cilium\.io/agent-not-ready|no nodes available"
);

/// A cluster's message, fit to be repeated in a code span: secrets out, on
/// one line, no backtick, no control character and no full stop at its end,
/// and of a long one its start and its end.
pub fn quote(raw: &str) -> Option<String> {
    let line: String = scrubbed(&tenir_secrets::filter(raw).text)
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if c == '`' { '\'' } else { c })
        .collect();
    let line = line.trim().trim_end_matches('.');
    let count = line.chars().count();
    if count <= START_CHARS + END_CHARS {
        return (!line.is_empty()).then(|| line.to_owned());
    }
    let start: String = line.chars().take(START_CHARS).collect();
    let end: String = line.chars().skip(count - END_CHARS).collect();
    let start = start.rsplit_once(' ').map_or(start.as_str(), |(s, _)| s);
    let end = end.split_once(' ').map_or(end.as_str(), |(_, e)| e);
    Some(format!("{start} … {end}"))
}

pub(crate) fn at(time: &Time) -> Option<jiff::Timestamp> {
    time.0.to_string().parse().ok()
}

/// When an event was last seen.
pub(crate) fn last_seen(event: &Event) -> Option<jiff::Timestamp> {
    [
        event.last_timestamp.as_ref().and_then(at),
        event
            .series
            .as_ref()
            .and_then(|s| s.last_observed_time.as_ref())
            .and_then(|t| t.0.to_string().parse().ok()),
        event
            .event_time
            .as_ref()
            .and_then(|t| t.0.to_string().parse().ok()),
    ]
    .into_iter()
    .flatten()
    .max()
    .or_else(|| event.metadata.creation_timestamp.as_ref().and_then(at))
}

pub(crate) fn within(then: Option<jiff::Timestamp>, limit: Duration, now: jiff::Timestamp) -> bool {
    then.is_some_and(|t| now.duration_since(t).as_secs() <= limit.as_secs() as i64)
}

impl Seen {
    /// The latest event about this very object, not about an earlier one of
    /// its name, among those `takes` takes.
    pub(crate) fn latest(
        &self,
        kind: &str,
        meta: &ObjectMeta,
        takes: impl Fn(&Event) -> bool,
    ) -> Option<&Event> {
        self.events
            .iter()
            .filter(|e| {
                let about = &e.involved_object;
                about.kind.as_deref() == Some(kind)
                    && about.name == meta.name
                    && (about.uid.is_none() || meta.uid.is_none() || about.uid == meta.uid)
            })
            .filter(|e| takes(e))
            .max_by_key(|e| last_seen(e))
    }

    /// Whether the cluster's own autoscaler says that it adds a node for
    /// `pod`.
    pub(crate) fn node_comes(&self, pod: &Pod, now: jiff::Timestamp) -> bool {
        self.latest("Pod", &pod.metadata, |e| {
            matches!(
                e.reason.as_deref(),
                Some("TriggeredScaleUp" | "Nominated" | "NotTriggerScaleUp")
            )
        })
        .is_some_and(|e| {
            e.reason.as_deref() != Some("NotTriggerScaleUp")
                && within(last_seen(e), NODE_COMES_WITHIN, now)
        })
    }
}

/// Whether a pod that got no node at `since` may still get one: a cluster that
/// adds nodes has not had the time to say so. Without a time it is new.
pub(crate) fn may_get_a_node(since: Option<jiff::Timestamp>, now: jiff::Timestamp) -> bool {
    since.is_none() || within(since, NODE_WITHIN, now)
}

fn name(meta: &ObjectMeta) -> String {
    meta.name.clone().unwrap_or_default()
}

fn pending(claim: &PersistentVolumeClaim) -> bool {
    claim.metadata.deletion_timestamp.is_none()
        && claim
            .status
            .as_ref()
            .and_then(|s| s.phase.as_deref())
            .is_none_or(|phase| phase == "Pending")
}

/// The claims that have no volume, each with why when the cluster says it.
/// One that only waits for its pod to be placed is left to its pod.
fn volumes(namespace: &str, seen: &Seen) -> Vec<Waiting> {
    let mut out = Vec::new();
    for claim in seen.claims.iter().filter(|c| pending(c)) {
        let claim_name = name(&claim.metadata);
        let spec = claim.spec.as_ref();
        let size = spec
            .and_then(|s| s.resources.as_ref()?.requests.as_ref()?.get("storage"))
            .map(|q| q.0.clone())
            .unwrap_or_default();
        let class = spec
            .and_then(|s| s.storage_class_name.as_deref())
            .filter(|c| !c.is_empty());
        let stateful_set = seen
            .pods
            .iter()
            .find(|p| {
                p.spec
                    .iter()
                    .flat_map(|s| s.volumes.iter().flatten())
                    .filter_map(|v| v.persistent_volume_claim.as_ref())
                    .any(|c| c.claim_name == claim_name)
            })
            .and_then(|p| {
                p.metadata
                    .owner_references
                    .iter()
                    .flatten()
                    .find(|o| o.kind == "StatefulSet")
            })
            .map(|o| o.name.clone());
        let object = format!("volume claim {namespace}/{claim_name}");
        let asks = match class {
            Some(class) => format!("asks for {size} from the StorageClass {class}"),
            None => format!("asks for {size}"),
        };
        let failed = seen.latest("PersistentVolumeClaim", &claim.metadata, |e| {
            matches!(
                e.reason.as_deref(),
                Some("ProvisioningFailed" | "FailedBinding" | "VolumeMismatch")
            )
        });
        let message = failed.and_then(|e| e.message.as_deref()).unwrap_or("");
        let cause = |quota| Cause::Volume {
            name: claim_name.clone(),
            size: size.clone(),
            stateful_set: stateful_set.clone(),
            quota,
        };
        let waiting = if let Some(said) = quote(message) {
            let passes = RATE.is_match(message);
            let quota = !passes && QUOTA.is_match(message);
            let refused = quota || (!passes && NO_VOLUME.is_match(message));
            let (short, what) = if refused {
                (
                    format!("{object} was refused"),
                    format!("{object} {asks}, and was refused"),
                )
            } else {
                (
                    format!("{object} has no volume"),
                    format!("{object} {asks}, and the volume could not be made so far"),
                )
            };
            Waiting {
                namespace: namespace.to_owned(),
                cause: cause(quota),
                cure: if refused {
                    Cure::Someone
                } else {
                    Cure::MayPass
                },
                short,
                what,
                said: Some(("The cluster", said)),
            }
        } else {
            let for_its_pod = seen
                .latest("PersistentVolumeClaim", &claim.metadata, |_| true)
                .is_some_and(|e| {
                    matches!(
                        e.reason.as_deref(),
                        Some("WaitForFirstConsumer" | "WaitForPodScheduled")
                    )
                });
            if for_its_pod {
                continue;
            }
            unsaid(
                namespace,
                format!("{object} has no volume yet"),
                format!("{object} {asks}, and has no volume yet"),
            )
        };
        out.push(waiting);
    }
    out
}

fn unsaid(namespace: &str, short: String, what: String) -> Waiting {
    Waiting {
        namespace: namespace.to_owned(),
        cause: Cause::Unsaid,
        cure: Cure::Unsaid,
        short,
        what: format!("{what}; the cluster gives no reason so far"),
        said: None,
    }
}

/// What the cluster does not let a controller make: the controllers whose
/// latest event is a refused pod or volume claim.
fn refused(namespace: &str, seen: &Seen) -> Vec<Waiting> {
    let mut latest: std::collections::BTreeMap<(String, String), &Event> =
        std::collections::BTreeMap::new();
    for event in &seen.events {
        let about = &event.involved_object;
        let (Some(kind), Some(name)) = (&about.kind, &about.name) else {
            continue;
        };
        if !matches!(
            kind.as_str(),
            "StatefulSet" | "ReplicaSet" | "DaemonSet" | "Job"
        ) {
            continue;
        }
        let held = latest.entry((kind.clone(), name.clone())).or_insert(event);
        if last_seen(event) > last_seen(held) {
            *held = event;
        }
    }
    latest
        .into_iter()
        .filter(|(_, e)| e.reason.as_deref() == Some("FailedCreate"))
        .filter_map(|((kind, name), event)| {
            let message = event.message.as_deref().unwrap_or("");
            let said = quote(message)?;
            let not_allowed = NOT_ALLOWED.is_match(message) && !NOT_MADE_YET.is_match(message);
            let object = format!("{kind} {namespace}/{name}");
            Some(Waiting {
                namespace: namespace.to_owned(),
                cause: Cause::Refused,
                cure: if not_allowed {
                    Cure::Someone
                } else {
                    Cure::MayPass
                },
                short: format!("{object} could not make its pod"),
                what: format!("{object} could not make its pod, or the volume claim it needs"),
                said: Some(("The cluster", said)),
            })
        })
        .collect()
}

/// The pods whose image cannot be pulled, each with its cause as `judged`
/// knows it: the kubelet's message says it at one time and not at another.
fn images(
    namespace: &str,
    seen: &Seen,
    judged: impl FnOnce(Vec<PullWait>) -> Vec<(PullWait, PullCause)>,
) -> Vec<Waiting> {
    judged(waiting_to_pull(&seen.pods))
        .into_iter()
        .map(|(wait, cause)| {
            let image: String = wait
                .image
                .chars()
                .filter(|c| !c.is_control() && *c != '`')
                .take(START_CHARS + END_CHARS)
                .collect();
            let object = format!("pod {namespace}/{}", wait.pod);
            let short = format!("{object} cannot pull its image");
            let what = format!("{object} cannot pull the image `{image}`");
            let (refused, words) = match &cause {
                PullCause::Refused(words) => (true, words.as_str()),
                PullCause::Other(words) => (false, words.as_str()),
                PullCause::NotKnownYet => (false, ""),
            };
            match quote(words) {
                Some(said) => Waiting {
                    namespace: namespace.to_owned(),
                    cause: Cause::Image { refused },
                    cure: if refused || (NO_IMAGE.is_match(words) && !RATE.is_match(words)) {
                        Cure::Someone
                    } else {
                        Cure::MayPass
                    },
                    short,
                    what,
                    said: Some(("The cluster", said)),
                },
                None => unsaid(namespace, short, what),
            }
        })
        .collect()
}

/// The pods that fit on no node, in one: the first, and how many more. A
/// pod held back by its volume alone is left to its volume.
fn rooms(namespace: &str, seen: &Seen, now: jiff::Timestamp) -> Option<Waiting> {
    let waiting: Vec<(&Pod, &str, Option<jiff::Timestamp>)> = seen
        .pods
        .iter()
        .filter(|p| p.metadata.deletion_timestamp.is_none() && !ended(p))
        .filter_map(|p| {
            let condition = p.status.as_ref()?.conditions.iter().flatten().find(|c| {
                c.type_ == "PodScheduled"
                    && c.status == "False"
                    && c.reason.as_deref() == Some("Unschedulable")
            })?;
            let message = condition.message.as_deref().unwrap_or("");
            // What follows says only that evicting pods would not help.
            let message = message.split(" preemption: ").next().unwrap_or("").trim();
            (!message.contains("unbound immediate PersistentVolumeClaims")).then(|| {
                (
                    p,
                    message,
                    condition.last_transition_time.as_ref().and_then(at),
                )
            })
        })
        .collect();
    let (pod, message, since) = waiting.first()?;
    let object = format!("pod {namespace}/{}", name(&pod.metadata));
    let more = match waiting.len() {
        1 => String::new(),
        2 => ", nor does 1 more of the namespace's pods".to_owned(),
        n => format!(", nor do {} more of the namespace's pods", n - 1),
    };
    let short = format!("{object} fits on no node");
    let what = format!("{short}{more}");
    let Some(said) = quote(message) else {
        return Some(unsaid(namespace, short, what));
    };
    let comes = seen.node_comes(pod, now);
    let new = may_get_a_node(*since, now);
    Some(Waiting {
        namespace: namespace.to_owned(),
        cause: Cause::Room,
        cure: if comes || new || NODE_STARTS.is_match(message) {
            Cure::MayPass
        } else {
            Cure::Someone
        },
        short,
        what: if comes {
            format!("{what} yet, and the cluster is adding one")
        } else {
            what
        },
        said: Some(("The scheduler", said)),
    })
}

/// Whether a container keeps crashing: it backs off after a crash, or it
/// crashed more than once and does not run, or runs since a moment ago.
fn crashes(container: &ContainerStatus, now: jiff::Timestamp) -> bool {
    let state = container.state.as_ref();
    if state
        .and_then(|s| s.waiting.as_ref())
        .is_some_and(|w| w.reason.as_deref() == Some("CrashLoopBackOff"))
    {
        return true;
    }
    if container.ready || container.restart_count < 2 {
        return false;
    }
    let ended_badly = |t: &k8s_openapi::api::core::v1::ContainerStateTerminated| t.exit_code != 0;
    if let Some(now_ended) = state.and_then(|s| s.terminated.as_ref()) {
        return ended_badly(now_ended);
    }
    container
        .last_state
        .as_ref()
        .and_then(|s| s.terminated.as_ref())
        .is_some_and(|t| {
            ended_badly(t) && within(t.finished_at.as_ref().and_then(at), CRASHED_WITHIN, now)
        })
}

/// A pod that is not ready: what its containers, or its latest events, say.
fn pod_waits(namespace: &str, seen: &Seen, pod: &Pod, now: jiff::Timestamp) -> Option<Waiting> {
    let status = pod.status.as_ref()?;
    let pod_name = name(&pod.metadata);
    let object = format!("pod {namespace}/{pod_name}");
    let containers = || {
        status
            .init_container_statuses
            .iter()
            .flatten()
            .chain(status.container_statuses.iter().flatten())
    };
    if let Some(container) = containers().find(|c| crashes(c, now)) {
        let last = [&container.state, &container.last_state]
            .into_iter()
            .find_map(|s| s.as_ref()?.terminated.as_ref());
        let mut how = Vec::new();
        if let Some(t) = last {
            let memory = if t.reason.as_deref() == Some("OOMKilled") {
                ", since it took more memory than its limit,"
            } else {
                ""
            };
            how.push(format!(
                "it ended with exit code {}{memory} the last time",
                t.exit_code
            ));
        }
        if container.restart_count > 1 {
            how.push(format!(
                "it was started again {} times",
                container.restart_count
            ));
        }
        let how = if how.is_empty() {
            String::new()
        } else {
            format!(": {}", how.join(", and "))
        };
        let said = last
            .and_then(|t| t.message.as_deref())
            .and_then(quote)
            .map(|words| ("The container", words));
        return Some(Waiting {
            namespace: namespace.to_owned(),
            cause: Cause::Crash {
                pod: pod_name,
                container: container.name.clone(),
                silent: said.is_none(),
            },
            cure: Cure::MayPass,
            short: format!("container {} of {object} keeps crashing", container.name),
            what: format!(
                "container {} of {object} keeps crashing{how}",
                container.name
            ),
            said,
        });
    }
    let start = |message: &str| {
        quote(message).map(|said| Waiting {
            namespace: namespace.to_owned(),
            cause: Cause::Start,
            cure: Cure::MayPass,
            short: format!("{object} cannot start"),
            what: format!("{object} has its node, and cannot start yet"),
            said: Some(("The cluster", said)),
        })
    };
    if let Some(found) = containers()
        .filter_map(|c| c.state.as_ref()?.waiting.as_ref())
        .filter(|w| {
            matches!(
                w.reason.as_deref(),
                Some("CreateContainerConfigError" | "CreateContainerError" | "RunContainerError")
            )
        })
        .find_map(|w| start(w.message.as_deref()?))
    {
        return Some(found);
    }
    if let Some(name) = containers()
        .find(|c| {
            c.state
                .as_ref()
                .and_then(|s| s.waiting.as_ref())
                .is_some_and(|w| w.reason.as_deref() == Some("InvalidImageName"))
        })
        .map(|c| c.name.clone())
    {
        let short = format!("{object} cannot pull its image");
        return Some(Waiting {
            namespace: namespace.to_owned(),
            cause: Cause::Image { refused: false },
            cure: Cure::Someone,
            short,
            what: format!("the image of container {name} of {object} has a name no registry takes"),
            said: None,
        });
    }
    let running = status.phase.as_deref() == Some("Running");
    let event = seen.latest("Pod", &pod.metadata, |e| {
        e.type_.as_deref() == Some("Warning")
            && within(last_seen(e), CRASHED_WITHIN, now)
            && match e.reason.as_deref() {
                Some("Unhealthy") => running,
                Some(
                    "FailedMount"
                    | "FailedAttachVolume"
                    | "FailedMapVolume"
                    | "FailedCreatePodSandBox",
                ) => !running,
                _ => false,
            }
    });
    let message = event.and_then(|e| e.message.as_deref()).unwrap_or("");
    if !running {
        return start(message);
    }
    quote(message).map(|said| Waiting {
        namespace: namespace.to_owned(),
        cause: Cause::NotReady,
        cure: Cure::MayPass,
        short: format!("{object} is not ready"),
        what: format!("{object} runs, and is not ready yet"),
        said: Some(("The cluster", said)),
    })
}

fn ready(pod: &Pod) -> bool {
    pod.status
        .iter()
        .flat_map(|s| s.conditions.iter().flatten())
        .any(|c| c.type_ == "Ready" && c.status == "True")
}

/// The one thing in `namespace` that says most of why a step there waits,
/// or, when nothing gives a reason, what is still waiting. Nothing when
/// nothing waits. `judged` gives each failed pull its cause.
pub fn first(
    namespace: &str,
    seen: &Seen,
    now: jiff::Timestamp,
    judged: impl FnOnce(Vec<PullWait>) -> Vec<(PullWait, PullCause)>,
) -> Option<Waiting> {
    let mut found = volumes(namespace, seen);
    found.extend(refused(namespace, seen));
    found.extend(images(namespace, seen, judged));
    found.extend(rooms(namespace, seen, now));
    let not_ready: Vec<&Pod> = seen
        .pods
        .iter()
        .filter(|p| p.metadata.deletion_timestamp.is_none() && !ended(p) && !ready(p))
        .collect();
    found.extend(
        not_ready
            .iter()
            .filter_map(|p| pod_waits(namespace, seen, p, now)),
    );
    // The first of the best: `min_by` keeps the first of equals.
    if let Some(best) = found.into_iter().min_by_key(|w| (w.cure, w.cause.rank())) {
        return Some(best);
    }
    let first = not_ready.first()?;
    let object = format!("pod {namespace}/{}", name(&first.metadata));
    let more = match not_ready.len() {
        1 => "is".to_owned(),
        n => format!("and {} more are", n - 1),
    };
    Some(unsaid(
        namespace,
        format!("{object} is not ready yet"),
        format!("{object} {more} not ready yet"),
    ))
}

/// What a build's step waits for, with what to do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepWait {
    pub waiting: Waiting,
    /// What to do while the build waits, when someone can do something.
    pub now: Option<String>,
    /// What to do once the build is undone, before it is built again.
    pub then: Option<String>,
}

/// Where the size of a step's volume is chosen: the charter, whose
/// `databaseVolume` sets the pack's parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeChoice {
    /// The charter's file in the record.
    pub charter: String,
    /// The size the platform's file asks for.
    pub size: String,
}

impl SizeChoice {
    /// Whether `size` is the same amount: Kubernetes may write `1024Gi` as
    /// `1Ti`. A size it cannot read counts as the same.
    fn is(&self, size: &str) -> bool {
        match (Quantity::parse(&self.size), Quantity::parse(size)) {
            (Ok(chosen), Ok(asked)) => chosen == asked,
            _ => true,
        }
    }
}

impl StepWait {
    /// `waiting` with what to do. `choice` says where the size of a volume
    /// of the step is chosen, when it can be.
    pub fn of(waiting: Waiting, choice: Option<&SizeChoice>) -> Self {
        let ns = &waiting.namespace;
        let retried = "the cluster tries again by itself, and the build goes on";
        let (now, then) = match &waiting.cause {
            Cause::Volume {
                name,
                size,
                stateful_set,
                quota,
            } => {
                let change = if *quota {
                    "Have the quota raised"
                } else {
                    "Change what the cluster names"
                };
                // The claim keeps its size until it is deleted, and so does
                // the StatefulSet it is made from.
                let left = match stateful_set {
                    Some(set) => format!(
                        "`kubectl -n {ns} delete statefulset {set}`, then `kubectl -n {ns} delete pvc {name}`"
                    ),
                    None => format!("`kubectl -n {ns} delete pvc {name}`"),
                };
                let no_data = "which holds no data, since the volume was never made";
                let mut now = format!("{change}: {retried}");
                let then = match choice {
                    Some(choice) if !choice.is(size) => {
                        let earlier = format!(
                            "An earlier try asked for {size}, and the charter asks for {} now: delete what that try left, {no_data}: {left}",
                            choice.size
                        );
                        now.clone_from(&earlier);
                        format!("{earlier}. Then build again")
                    }
                    _ if waiting.cure != Cure::Someone => {
                        "Build again once the cluster can make the volume".to_owned()
                    }
                    Some(choice) if !quota => format!(
                        "{change}, then build again. If that takes another StorageClass or size in `databaseVolume` of `{}`, first delete what this try left, {no_data}: {left}",
                        choice.charter
                    ),
                    Some(choice) => format!(
                        "{change}, then build again. Or ask for less: set `databaseVolume.size` in `{}` to less than {size}, through a pull request, and delete what this try left, {no_data}: {left}. Then build again",
                        choice.charter
                    ),
                    None => format!("{change}, then build again"),
                };
                ((waiting.cure == Cure::Someone).then_some(now), Some(then))
            }
            Cause::Refused => {
                let allow = "Have the cluster allow what it refused, such as in the namespace's quota or in a policy";
                (
                    (waiting.cure == Cure::Someone).then(|| format!("{allow}: {retried}")),
                    Some(format!("{allow}, then build again")),
                )
            }
            Cause::Image { refused } => {
                let let_it = if *refused {
                    "Let the cluster read that image, with its nodes' own access to the registry or with a pull Secret"
                } else {
                    "Put that image where the cluster looks for it"
                };
                if waiting.cure == Cure::Someone {
                    (
                        Some(format!("{let_it}: {retried}")),
                        Some(format!("{let_it}, then build again")),
                    )
                } else {
                    let then = "Build again once the cluster can pull that image";
                    (None, Some(then.to_owned()))
                }
            }
            Cause::Room => {
                let give =
                    "Give the cluster a node that takes the pod, or free room on the nodes it has";
                (
                    (waiting.cure == Cure::Someone).then(|| format!("{give}: {retried}")),
                    Some(format!("{give}, then build again")),
                )
            }
            Cause::Start => {
                let make = "If what it lacks is yours to make, such as a Secret, make it";
                (
                    Some(format!("{make}: {retried}")),
                    Some(format!("{make}, then build again")),
                )
            }
            Cause::Crash {
                pod,
                container,
                silent,
            } => {
                let log = format!("`kubectl -n {ns} logs {pod} -c {container} --previous`");
                let read = if *silent {
                    format!("Its log says why: {log}")
                } else {
                    format!("Its log says more: {log}")
                };
                // The undo deletes the pod, and its log with it.
                let then = format!(
                    "Read its log for the cause, before the undo deletes the pod: {log}. Build again once the cause is gone"
                );
                (Some(read), Some(then))
            }
            Cause::NotReady | Cause::Unsaid => (None, None),
        };
        Self { waiting, now, then }
    }

    /// Whether this one says more of why a build waits than `other`.
    pub fn before(&self, other: &Self) -> bool {
        self.waiting.before(&other.waiting)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::platform::{judge, kubelet_cause};
    use super::*;

    const NOW: &str = "2026-12-22T18:00:00Z";
    const QUOTA_SAID: &str = r#"failed to provision volume with StorageClass "standard-rwo": rpc error: code = Internal desc = CreateVolume failed to create single zonal disk pvc-1: failed to insert zonal disk: unknown Insert disk operation error: operation operation-1 failed (QUOTA_EXCEEDED): Quota 'SSD_TOTAL_GB' exceeded.  Limit: 250.0 in region europe-west4."#;

    fn seen(pods: &[Value], claims: &[Value], events: &[Value]) -> Seen {
        let all = |values: &[Value]| Value::Array(values.to_vec());
        Seen {
            pods: serde_json::from_value(all(pods)).expect("pods"),
            claims: serde_json::from_value(all(claims)).expect("claims"),
            events: serde_json::from_value(all(events)).expect("events"),
        }
    }

    fn look(seen: &Seen) -> Option<Waiting> {
        first("ate-system", seen, NOW.parse().expect("a time"), |pulls| {
            pulls
                .into_iter()
                .map(|w| {
                    let cause = judge(&w.image, kubelet_cause(&w).as_deref());
                    (w, cause)
                })
                .collect()
        })
    }

    fn event(kind: &str, name: &str, reason: &str, at: &str, message: &str) -> Value {
        json!({
            "metadata": { "name": format!("{name}.{reason}.{at}"), "namespace": "ate-system" },
            "type": "Warning",
            "reason": reason,
            "message": message,
            "lastTimestamp": at,
            "involvedObject": { "kind": kind, "name": name, "uid": format!("{name}-uid") },
        })
    }

    fn claim(phase: &str, class: Option<&str>) -> Value {
        json!({
            "metadata": { "name": "data-postgres-0", "uid": "data-postgres-0-uid" },
            "spec": {
                "storageClassName": class,
                "resources": { "requests": { "storage": "500Gi" } },
            },
            "status": { "phase": phase },
        })
    }

    /// The database's pod, which mounts the claim and waits for it.
    fn postgres(message: &str) -> Value {
        json!({
            "metadata": {
                "name": "postgres-0",
                "uid": "postgres-0-uid",
                "ownerReferences": [{ "apiVersion": "apps/v1", "kind": "StatefulSet", "name": "postgres", "uid": "s" }],
            },
            "spec": {
                "containers": [],
                "volumes": [{ "name": "data", "persistentVolumeClaim": { "claimName": "data-postgres-0" } }],
            },
            "status": { "phase": "Pending", "conditions": [{
                "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "lastTransitionTime": "2026-12-22T17:50:00Z", "message": message,
            }] },
        })
    }

    fn pod(name: &str, phase: &str, containers: Value) -> Value {
        json!({
            "metadata": { "name": name, "uid": format!("{name}-uid") },
            "spec": { "containers": [{ "name": "server", "image": "registry.test/ate/server:v1" }] },
            "status": { "phase": phase, "containerStatuses": containers },
        })
    }

    fn container(ready: bool, restarts: i32, state: &Value, last: &Value) -> Value {
        json!([{
            "name": "server", "image": "registry.test/ate/server:v1", "imageID": "",
            "ready": ready, "restartCount": restarts, "state": state, "lastState": last,
        }])
    }

    #[test]
    fn a_refused_volume_is_named_with_the_cluster_s_words_and_not_its_pod() {
        let found = look(&seen(
            &[
                postgres("0/3 nodes are available: pod has unbound immediate PersistentVolumeClaims. preemption: 0/3 nodes are available."),
                pod("ate-api-server-1", "Running", container(false, 6, &json!({ "waiting": { "reason": "CrashLoopBackOff", "message": "back-off 5m0s" } }), &json!({ "terminated": { "exitCode": 1 } }))),
            ],
            &[claim("Pending", Some("standard-rwo"))],
            &[
                event("PersistentVolumeClaim", "data-postgres-0", "ProvisioningFailed", "2026-12-22T17:58:00Z", QUOTA_SAID),
                // The provisioner says it tries again, after each failure.
                event("PersistentVolumeClaim", "data-postgres-0", "Provisioning", "2026-12-22T17:59:00Z", "External provisioner is provisioning volume for claim"),
            ],
        ))
        .expect("it waits");
        assert_eq!(
            found.short,
            "volume claim ate-system/data-postgres-0 was refused"
        );
        assert_eq!(found.cure, Cure::Someone);
        let words = found.words();
        assert!(
            words.starts_with("volume claim ate-system/data-postgres-0 asks for 500Gi from the StorageClass standard-rwo, and was refused. The cluster says: `failed to provision volume")
                && words.contains("Quota 'SSD_TOTAL_GB' exceeded. Limit: 250.0 in region europe-west4`"),
            "{words}"
        );
        assert_eq!(
            found.cause,
            Cause::Volume {
                name: "data-postgres-0".into(),
                size: "500Gi".into(),
                stateful_set: Some("postgres".into()),
                quota: true,
            }
        );
    }

    /// Only a size that the charter chooses can be made smaller there; the
    /// first try's StatefulSet keeps its claim's size, so it goes too.
    #[test]
    fn what_to_do_about_a_refused_volume_names_the_charter_and_what_the_first_try_left() {
        let found = look(&seen(
            &[postgres("pod has unbound immediate PersistentVolumeClaims")],
            &[claim("Pending", None)],
            &[event(
                "PersistentVolumeClaim",
                "data-postgres-0",
                "ProvisioningFailed",
                NOW,
                QUOTA_SAID,
            )],
        ))
        .expect("it waits");
        let choice = |size: &str| SizeChoice {
            charter: "charter/lab.yaml".into(),
            size: size.into(),
        };
        let wait = StepWait::of(found.clone(), Some(&choice("500Gi")));
        assert_eq!(
            wait.now.as_deref(),
            Some("Have the quota raised: the cluster tries again by itself, and the build goes on")
        );
        assert_eq!(
            wait.then.as_deref(),
            Some(
                "Have the quota raised, then build again. Or ask for less: set `databaseVolume.size` in `charter/lab.yaml` to less than 500Gi, through a pull request, and delete what this try left, which holds no data, since the volume was never made: `kubectl -n ate-system delete statefulset postgres`, then `kubectl -n ate-system delete pvc data-postgres-0`. Then build again"
            )
        );
        assert_eq!(
            StepWait::of(found.clone(), Some(&choice("0.48828125Ti"))).then,
            wait.then,
            "the same amount, written otherwise"
        );
        assert_eq!(
            StepWait::of(found.clone(), None).then.as_deref(),
            Some("Have the quota raised, then build again")
        );
        // The second try, whose charter asks for less: the first one's claim
        // is still there, and keeps its size.
        let second = StepWait::of(found, Some(&choice("100Gi")));
        let left = "An earlier try asked for 500Gi, and the charter asks for 100Gi now: delete what that try left, which holds no data, since the volume was never made: `kubectl -n ate-system delete statefulset postgres`, then `kubectl -n ate-system delete pvc data-postgres-0`";
        assert_eq!(second.now.as_deref(), Some(left));
        assert_eq!(second.then, Some(format!("{left}. Then build again")));
    }

    #[test]
    fn a_volume_says_what_may_pass_apart_from_what_does_not() {
        for (message, cure) in [
            (QUOTA_SAID, Cure::Someone),
            (
                "rpc error: code = ResourceExhausted desc = volume limit reached",
                Cure::Someone,
            ),
            (
                "VolumeLimitExceeded: You have exceeded your maximum gp3 storage limit",
                Cure::Someone,
            ),
            (
                r#"storageclass.storage.k8s.io "fast" not found"#,
                Cure::Someone,
            ),
            (
                "no persistent volumes available for this claim and no storage class is set",
                Cure::Someone,
            ),
            (
                "rpc error: code = DeadlineExceeded desc = context deadline exceeded",
                Cure::MayPass,
            ),
            (
                "RequestLimitExceeded: Request limit exceeded.",
                Cure::MayPass,
            ),
            (
                "Quota exceeded for quota metric 'Queries' and limit 'Queries per minute'",
                Cure::MayPass,
            ),
            (
                "rpc error: code = Unavailable desc = connection refused",
                Cure::MayPass,
            ),
        ] {
            let found = look(&seen(
                &[],
                &[claim("Pending", None)],
                &[event(
                    "PersistentVolumeClaim",
                    "data-postgres-0",
                    "ProvisioningFailed",
                    NOW,
                    message,
                )],
            ))
            .expect("it waits");
            assert_eq!(found.cure, cure, "{message}");
            // Less is asked for only where a quota is what refuses it.
            let choice = SizeChoice {
                charter: "charter/lab.yaml".into(),
                size: "500Gi".into(),
            };
            let quota = matches!(found.cause, Cause::Volume { quota: true, .. });
            let then = StepWait::of(found, Some(&choice))
                .then
                .expect("a next step");
            assert_eq!(then.contains("Or ask for less"), quota, "{then}");
            assert_eq!(
                then == "Build again once the cluster can make the volume",
                cure == Cure::MayPass,
                "{then}"
            );
        }
    }

    #[test]
    fn a_claim_without_a_reason_says_only_that_it_waits() {
        let found = look(&seen(
            &[postgres("pod has unbound immediate PersistentVolumeClaims")],
            &[claim("Pending", None)],
            // About the claim of an earlier try, which had the same name.
            &[json!({
                "metadata": { "name": "e" }, "type": "Warning", "reason": "ProvisioningFailed",
                "message": "an old failure", "lastTimestamp": NOW,
                "involvedObject": { "kind": "PersistentVolumeClaim", "name": "data-postgres-0", "uid": "earlier" },
            })],
        ))
        .expect("it waits");
        assert_eq!(found.cure, Cure::Unsaid);
        assert_eq!(
            found.words(),
            "volume claim ate-system/data-postgres-0 asks for 500Gi, and has no volume yet; the cluster gives no reason so far"
        );
        let wait = StepWait::of(found, None);
        assert_eq!((wait.now, wait.then), (None, None));
    }

    #[test]
    fn a_pod_that_fits_on_no_node_says_the_scheduler_s_words_and_whether_a_node_comes() {
        let message = "0/3 nodes are available: 3 Insufficient cpu. preemption: 0/3 nodes are available: 3 No preemption victims found for incoming pod.";
        let claimed = [claim("Bound", None)];
        let found = look(&seen(&[postgres(message)], &claimed, &[])).expect("it waits");
        assert_eq!(found.cure, Cure::Someone);
        assert_eq!(
            found.words(),
            "pod ate-system/postgres-0 fits on no node. The scheduler says: `0/3 nodes are available: 3 Insufficient cpu`"
        );
        let comes = event(
            "Pod",
            "postgres-0",
            "TriggeredScaleUp",
            "2026-12-22T17:57:00Z",
            "pod triggered scale-up",
        );
        let found = look(&seen(
            &[postgres(message)],
            &claimed,
            std::slice::from_ref(&comes),
        ))
        .expect("it waits");
        assert_eq!(found.cure, Cure::MayPass);
        assert!(found.what.ends_with("and the cluster is adding one"));
        // The autoscaler's later word is that it adds none.
        let none = event(
            "Pod",
            "postgres-0",
            "NotTriggerScaleUp",
            "2026-12-22T17:59:00Z",
            "max node group size reached",
        );
        let found = look(&seen(&[postgres(message)], &claimed, &[comes, none])).expect("it waits");
        assert_eq!(found.cure, Cure::Someone);
        // A node that is still starting is no reason to act on.
        let starts = "0/1 nodes are available: 1 node(s) had untolerated taint {node.kubernetes.io/not-ready: }.";
        let found = look(&seen(&[postgres(starts)], &claimed, &[])).expect("it waits");
        assert_eq!(found.cure, Cure::MayPass);
    }

    #[test]
    fn an_image_that_is_not_there_is_told_from_a_registry_that_does_not_answer() {
        let waiting = |message: &str| {
            let state = json!({ "waiting": { "reason": "ErrImagePull", "message": message } });
            look(&seen(
                &[pod(
                    "server-1",
                    "Pending",
                    container(false, 0, &state, &Value::Null),
                )],
                &[],
                &[],
            ))
            .expect("it waits")
        };
        let found = waiting("failed to resolve reference: registry.test/ate/server:v1: not found");
        assert_eq!(found.cure, Cure::Someone);
        assert_eq!(found.cause, Cause::Image { refused: false });
        assert_eq!(
            found.words(),
            "pod ate-system/server-1 cannot pull the image `registry.test/ate/server:v1`. The cluster says: `failed to resolve reference: registry.test/ate/server:v1: not found`"
        );
        let found = waiting("unexpected status from HEAD request: 401 Unauthorized");
        assert_eq!(
            (found.cure, found.cause),
            (Cure::Someone, Cause::Image { refused: true })
        );
        let found = waiting("dial tcp 10.0.0.1:443: i/o timeout");
        assert_eq!(found.cure, Cure::MayPass);
        let wait = StepWait::of(found, None);
        assert_eq!(wait.now, None);
        assert_eq!(
            wait.then.as_deref(),
            Some("Build again once the cluster can pull that image")
        );
    }

    #[test]
    fn a_container_that_keeps_crashing_says_its_last_words_or_where_its_log_is() {
        let backs_off = json!({ "waiting": { "reason": "CrashLoopBackOff", "message": "back-off 40s restarting failed container" } });
        let crash = |last: Value| {
            let found = look(&seen(
                &[pod(
                    "server-1",
                    "Running",
                    container(false, 4, &backs_off, &last),
                )],
                &[],
                &[],
            ))
            .expect("it waits");
            StepWait::of(found, None)
        };
        let silent = crash(json!({ "terminated": { "exitCode": 137, "reason": "OOMKilled" } }));
        assert_eq!(silent.waiting.cure, Cure::MayPass);
        assert_eq!(
            silent.waiting.words(),
            "container server of pod ate-system/server-1 keeps crashing: it ended with exit code 137, since it took more memory than its limit, the last time, and it was started again 4 times"
        );
        assert_eq!(
            silent.now.as_deref(),
            Some("Its log says why: `kubectl -n ate-system logs server-1 -c server --previous`")
        );
        assert_eq!(
            silent.then.as_deref(),
            Some(
                "Read its log for the cause, before the undo deletes the pod: `kubectl -n ate-system logs server-1 -c server --previous`. Build again once the cause is gone"
            )
        );
        let speaks =
            crash(json!({ "terminated": { "exitCode": 1, "message": "no such database: ate" } }));
        assert!(
            speaks
                .waiting
                .words()
                .ends_with(". The container says: `no such database: ate`"),
            "{}",
            speaks.waiting.words()
        );
    }

    #[test]
    fn a_pod_the_cluster_does_not_let_be_made_is_named_by_its_controller() {
        let refused = event(
            "StatefulSet",
            "postgres",
            "FailedCreate",
            "2026-12-22T17:59:00Z",
            r#"create Claim data-postgres-0 for Pod postgres-0 in StatefulSet postgres failed error: persistentvolumeclaims "data-postgres-0" is forbidden: exceeded quota: storage, requested: requests.storage=500Gi, limited: requests.storage=100Gi"#,
        );
        let found = look(&seen(&[], &[], std::slice::from_ref(&refused))).expect("it waits");
        assert_eq!((found.cure, &found.cause), (Cure::Someone, &Cause::Refused));
        assert!(found.words().contains("exceeded quota: storage"));
        // It was made since.
        let made = event(
            "StatefulSet",
            "postgres",
            "SuccessfulCreate",
            NOW,
            "create Pod postgres-0 successful",
        );
        assert_eq!(look(&seen(&[], &[], &[refused, made])), None);
    }

    #[test]
    fn a_pod_that_lacks_something_or_is_not_ready_says_it_calmly() {
        let lacks = json!({ "waiting": { "reason": "CreateContainerConfigError", "message": r#"secret "store" not found"# } });
        let found = look(&seen(
            &[pod(
                "server-1",
                "Pending",
                container(false, 0, &lacks, &Value::Null),
            )],
            &[],
            &[],
        ))
        .expect("it waits");
        assert_eq!((found.cure, &found.cause), (Cure::MayPass, &Cause::Start));
        let runs = json!({ "running": { "startedAt": NOW } });
        let found = look(&seen(
            &[pod(
                "server-1",
                "Running",
                container(false, 0, &runs, &Value::Null),
            )],
            &[],
            &[event(
                "Pod",
                "server-1",
                "Unhealthy",
                NOW,
                "Readiness probe failed: connection refused",
            )],
        ))
        .expect("it waits");
        assert_eq!(
            (found.cure, &found.cause),
            (Cure::MayPass, &Cause::NotReady)
        );
    }

    #[test]
    fn a_namespace_where_nothing_waits_says_nothing_and_one_without_a_reason_says_what_waits() {
        let ready = json!({
            "metadata": { "name": "server-0" }, "spec": { "containers": [] },
            "status": { "phase": "Running", "conditions": [{ "type": "Ready", "status": "True" }] },
        });
        assert_eq!(
            look(&seen(
                std::slice::from_ref(&ready),
                &[claim("Bound", None)],
                &[]
            )),
            None
        );
        let creating = json!({ "waiting": { "reason": "ContainerCreating" } });
        let new = |name| {
            pod(
                name,
                "Pending",
                container(false, 0, &creating, &Value::Null),
            )
        };
        let found =
            look(&seen(&[ready, new("server-1"), new("server-2")], &[], &[])).expect("it waits");
        assert_eq!(
            found.words(),
            "pod ate-system/server-1 and 1 more are not ready yet; the cluster gives no reason so far"
        );
    }

    /// What a cluster says is anyone's: no secret of it is repeated, and
    /// nothing in it ends the code span, mentions a person or goes on for
    /// pages.
    #[test]
    fn what_is_quoted_holds_no_secret_no_backtick_and_is_short() {
        let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
        let raw = format!(
            "denied by `https://user:hunter2@registry.test/v2?token=abc` for {token}\nwith\u{1b}[31m Bearer abcdefgh12345678 {}the end",
            "many words ".repeat(200)
        );
        let said = quote(&raw).expect("words");
        for left in [
            token.as_str(),
            "hunter2",
            "token=abc",
            "abcdefgh12345678",
            "`",
            "\n",
            "\u{1b}",
        ] {
            assert!(!said.contains(left), "{left}: {said}");
        }
        assert!(
            said.chars().count() <= START_CHARS + END_CHARS + 3,
            "{said}"
        );
        assert!(
            said.starts_with("denied by") && said.ends_with("the end"),
            "{said}"
        );
        assert_eq!(quote(" \n "), None);
    }
}
