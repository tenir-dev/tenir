// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The platform checks: control planes ready, free workers in the pool, a
//! canary task that starts in a sandbox, snapshot storage that answers,
//! installed versions equal to the packs', and nothing in Tenir's namespaces
//! that the record does not explain. A step is proved by the pack checks it
//! names; the platform row runs every installed component's checks.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::time::Duration;

use serde_json::Value;
use tenir_packs::model::{PlatformCheck, PlatformCheckKind, Step, WorkloadKind};
use tenir_packs::render::door;
use tenir_packs::{Index, Pack, render};
use tenir_record::changelog::{CheckRecord, CheckResult};
use tenir_record::layout::RecordPath;
use tenir_record::platform::{Component, Parameter};
use tenir_record::{Name, Snapshot};

use super::waits::{self, Cause, StepWait, Waiting};
use crate::adopt::Found;
use crate::execute::Checker;
use crate::now;

const MANAGED_BY: &str = "app.kubernetes.io/managed-by";

/// Objects a component makes at run time without an owner reference, by
/// the kind of object that makes them: Agent Substrate's controller gives
/// each worker pool's namespace the `ateworker` service account.
const MADE_BY: &[(&str, &str, &str)] = &[("WorkerPool", "ServiceAccount", "ateworker")];

/// A workload's replicas and the images it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workload {
    pub wanted: i64,
    pub ready: i64,
    pub images: Vec<String>,
    /// For each container, the seconds of its native `preStop` sleep. A
    /// container without one is not listed.
    pub pre_stop_sleeps: std::collections::BTreeMap<String, i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    Complete,
    /// It ended failed and is not tried again.
    Failed {
        why: String,
        /// How many tries failed.
        tries: u32,
        /// The end of the last failed try's log, when its pod's status holds it.
        last: Option<String>,
    },
    /// It has not ended: a try runs, or the next one is yet to start.
    Running {
        /// How many tries have failed so far, of `tries` in all.
        failed: u32,
        tries: u32,
        /// What its tries have, all together, from its start.
        limit: Duration,
        /// Whether that time is up.
        late: bool,
        last: Option<String>,
    },
}

/// The roles of an access policy, each with its members.
pub type Bindings = Vec<(String, Vec<String>)>;

/// What Agent Substrate's API answered for an access policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyRead {
    /// Its roles and their members.
    Found(Bindings),
    /// It has none.
    Missing,
    /// It refused the keeper the read (`PermissionDenied`), with what it said.
    Refused(String),
}

/// One container's arguments in a Deployment and in its pods, and how far
/// the Deployment's roll is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArgsRolled {
    /// The container's arguments in the Deployment's template, or nothing
    /// when the template has no such container.
    pub template: Option<Vec<String>>,
    /// Each pod of the Deployment that has not ended, a terminating one
    /// included, by name, with the container's arguments as the pod runs
    /// them: none when the pod has no such container.
    pub pods: Vec<(String, Option<Vec<String>>)>,
    /// Why the roll is not done, as `kubectl rollout status` judges one: the
    /// generation not observed yet, replicas not all updated, ready and
    /// available, or old ones left. Nothing once it is done.
    pub rolling: Option<String>,
    /// What Kubernetes said when the roll passed its progress deadline.
    pub stalled: Option<String>,
}

/// A pod and its init container: when the pod started and when the init
/// container ended, if it has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitState {
    pub pod: String,
    pub started: Option<jiff::Timestamp>,
    pub ended: Option<jiff::Timestamp>,
}

/// How long a pod's init container that merges a trust bundle has, from the
/// pod's start, before a pod still in it fails the check: it copies two
/// files, and ten minutes hold an image pulled slowly.
pub const INIT_WITHIN: Duration = Duration::from_secs(10 * 60);

/// A container that waits because its image cannot be pulled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullWait {
    pub pod: String,
    pub container: String,
    /// The image as the pod's spec names it: what the renderer wrote.
    pub image: String,
    /// `ErrImagePull`, `ImagePullBackOff`, or a runtime's own reason for a
    /// failed pull (`RegistryUnavailable`, `SignatureValidationFailed`).
    pub reason: String,
    /// The kubelet's own message, from the container's waiting state, as
    /// Kubernetes gives it: [`kubelet_cause`] finds the cause in it, and
    /// [`kubelet_message`] scrubs and cuts it.
    pub message: String,
}

/// How many characters of the kubelet's message the words keep.
const KUBELET_MESSAGE_CHARS: usize = 300;

/// What a registry or a container runtime says when the registry refuses
/// the caller: a pull without credentials, or with ones the registry does
/// not take. A pull Secret answers these, and only these. Each text is
/// matched as whole words, case ignored, with where it comes from:
///
/// - `401` and `403`: the HTTP status of the registry's answer. containerd
///   says `unexpected status from GET request to <url>: 401 Unauthorized`
///   (`ErrUnexpectedStatus`, `core/remotes/errors/errors.go`), CRI-O through
///   containers/image `StatusCode: 401, "…"` (`docker/errors.go`).
/// - `unauthorized` and `forbidden`: the same statuses' names, as both say
///   them, and the distribution spec's `UNAUTHORIZED` code.
/// - `denied`: containerd's `pull access denied, repository does not exist
///   or may require authorization: …` (`core/remotes/docker/resolver.go`),
///   and the distribution spec's `DENIED` code, `requested access to the
///   resource is denied` (`registry/api/errcode/register.go`), as
///   containers/image says it.
/// - `authentication required`: the `UNAUTHORIZED` code's own message, as
///   containers/image says it when the registry sends no other.
/// - `authorization failed`: containerd's `ErrInvalidAuthorization`, as in
///   `server message: insufficient_scope: authorization failed`
///   (`core/remotes/docker/authorizer.go`).
/// - `no basic auth credentials`: containerd's authorizer, when a registry
///   asks for basic auth and the pull has none, as ECR does
///   (`authorization failed: no basic auth credentials`).
/// - `invalid username/password`: containers/image's
///   `ErrUnauthorizedForCredentials`, `unable to retrieve auth token:
///   invalid username/password: …` (`docker/errors.go`).
///
/// Any other cause (`not found`, `manifest unknown`, `name unknown`, a host
/// that does not resolve, a timeout, `too many requests`) is no refusal of
/// the caller, and no pull Secret answers it.
pub const REFUSALS: &[&str] = &[
    "401",
    "403",
    "unauthorized",
    "forbidden",
    "denied",
    "authentication required",
    "authorization failed",
    "no basic auth credentials",
    "invalid username/password",
];

/// Why a container cannot pull, as far as the kubelet's words tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullCause {
    /// The registry refused the caller (one of [`REFUSALS`]): what a pull
    /// Secret answers. The kubelet's text of the cause.
    Refused(String),
    /// Any other failure: an image or a tag the registry does not have, a
    /// registry that does not answer. The kubelet's text of the cause.
    Other(String),
    /// The kubelet backs off and its message carries no cause, and the
    /// keeper has seen none for this container yet: it counts as a wait for
    /// the pull Secret until a cause is seen.
    NotKnownYet,
}

impl PullCause {
    /// Whether a pull Secret can answer it: a refusal, or a cause not
    /// known yet.
    pub fn waits_for_the_secret(&self) -> bool {
        !matches!(self, Self::Other(_))
    }
}

/// The cause in the kubelet's message, as it gives it: the runtime's error
/// on a failed pull (`ErrImagePull`, `RegistryUnavailable`, …). During a
/// back-off the message is `Back-off pulling image "<image>"`, followed
/// since Kubernetes 1.32 by `: <reason>: <cause>` of the last failed pull
/// (`pkg/kubelet/images/image_manager.go`): the cause then, `None` when
/// there is none.
pub fn kubelet_cause(wait: &PullWait) -> Option<String> {
    let message = wait.message.trim();
    let cause = if wait.reason == "ImagePullBackOff" {
        match message.strip_prefix("Back-off pulling image ") {
            // The image is quoted, and a reference holds no quote.
            Some(rest) => {
                let after = rest
                    .strip_prefix('"')
                    .and_then(|r| r.split_once('"'))
                    .map_or(rest, |(_, after)| after);
                let after = after.trim_start_matches(':').trim();
                after.strip_prefix("ErrImagePull:").unwrap_or(after).trim()
            }
            None => message,
        }
    } else {
        message
    };
    (!cause.is_empty()).then(|| cause.to_owned())
}

/// Judges a cause of `image`'s pull: a refusal of the caller when it says
/// one of [`REFUSALS`], the image's own text left out (a tag may read
/// `401`).
pub fn judge(image: &str, cause: Option<&str>) -> PullCause {
    static REFUSED: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        let words = REFUSALS
            .iter()
            .map(|w| regex::escape(w))
            .collect::<Vec<_>>()
            .join("|");
        regex::Regex::new(&format!(r"(?i)\b({words})\b")).expect("the pattern")
    });
    let Some(cause) = cause else {
        return PullCause::NotKnownYet;
    };
    let read = scrubbed(cause);
    let read = if image.is_empty() {
        read
    } else {
        read.replace(image, "")
    };
    if REFUSED.is_match(&read) {
        PullCause::Refused(cause.to_owned())
    } else {
        PullCause::Other(cause.to_owned())
    }
}

/// The kubelet's message on one line, with nothing in it that could carry a
/// credential: a URL's user-info part (`user:password@`), a query's values
/// (`?token=…`), the value after `Bearer` or `Basic`, and any word of 32 or
/// more token characters with a digit in it, between dots or slashes, that
/// is not an image's `sha256:` digest. A registry's host and a path stay,
/// and so do words like `no basic auth credentials`.
pub(super) fn scrubbed(raw: &str) -> String {
    static USERINFO: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)([a-z][a-z0-9+.-]*://)[^/\s@]*@").expect("the pattern")
    });
    static QUERY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        // A value ends before a colon or a comma that ends its word: the
        // runtime's `<url>: 401 Unauthorized` keeps its colon.
        regex::Regex::new(r"([?&][^=&\s#]+=)(?:[^&\s#]*[^&\s#:,;])?").expect("the pattern")
    });
    static SCHEME: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b(bearer|basic)\s+[A-Za-z0-9+/=._~-]{8,}").expect("the pattern")
    });
    static LONG: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(sha256:)?[A-Za-z0-9+=_~-]{32,}").expect("the pattern")
    });
    let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = USERINFO.replace_all(&line, "$1");
    let line = QUERY.replace_all(&line, "$1…");
    let line = SCHEME.replace_all(&line, "$1 …");
    LONG.replace_all(&line, |found: &regex::Captures<'_>| {
        let word = &found[0];
        if found.get(1).is_some() || !word.chars().any(|c| c.is_ascii_digit()) {
            word.to_owned()
        } else {
            "…".to_owned()
        }
    })
    .into_owned()
}

/// The most of what a server said, in characters, that a check's evidence
/// repeats.
pub const SAID_CHARS: usize = 300;

/// What a server said in the body of an answer that failed, such as the key
/// relay's reason for serving no key, fit to be repeated in a check's
/// evidence, and so in a pull request and a decision: its first line that
/// says anything, of letters, digits, spaces and `.,:;/'()=+%-` alone, each
/// other character a `?`, at most [`SAID_CHARS`] of them. It is another
/// pod's output: nothing in it may format, link or mention. It holds no
/// backtick, so the evidence puts it in a code span that it cannot close,
/// and a URL in it is no link.
pub fn said(body: &str) -> Option<String> {
    let line = body.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut words: String = line
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || " .,:;/'()=+%-".contains(c) {
                c
            } else {
                '?'
            }
        })
        .take(SAID_CHARS + 1)
        .collect();
    if words.chars().count() > SAID_CHARS {
        words = words.chars().take(SAID_CHARS).collect();
        words.push_str("...");
    }
    Some(words)
}

/// The kubelet's message about a pull, fit to be said: on one line, with
/// nothing in it that could carry a credential (a URL's user-info, a
/// query's values, a `Bearer` or `Basic` value, a long token-like word),
/// a registry's host and a path kept, and at most its last 300
/// characters, from the start of a word. The runtime names the image, often more than once, before
/// the cause: the cause is at the end, and the image is said beside it.
pub fn kubelet_message(raw: &str) -> String {
    let line = scrubbed(raw);
    let count = line.chars().count();
    if count <= KUBELET_MESSAGE_CHARS {
        return line;
    }
    let start = count - KUBELET_MESSAGE_CHARS;
    let tail: String = line.chars().skip(start).collect();
    let at_a_word = line.chars().nth(start - 1) == Some(' ');
    let tail = match tail.split_once(' ') {
        Some((_, word_on)) if !at_a_word && !word_on.is_empty() => word_on,
        _ => tail.as_str(),
    };
    format!("…{tail}")
}

/// What an operator reads where pods wait to pull Tenir's image and the
/// charter names a pull Secret for it: which pods, in which namespace, the
/// image and the cause the kubelet gives. The keeper reads no Secret, so
/// for a refusal of the caller it cannot tell a missing Secret from a
/// wrong credential: the words say only that, if the Secret is not there,
/// the user makes it there. For any other cause they name no Secret as the
/// fix. Tenir writes none, and the kubelet retries the pull by itself.
pub fn pull_secret_words(namespace: &str, secret: &str, waits: &[(PullWait, PullCause)]) -> String {
    let pods = waits
        .iter()
        .map(|(w, cause)| {
            let said = match cause {
                PullCause::Refused(c) | PullCause::Other(c) => kubelet_message(c),
                PullCause::NotKnownYet => {
                    "the kubelet backs off, and the cause is not known yet".to_owned()
                }
            };
            format!(
                "pod {} ({}) in namespace {namespace} cannot pull {}: {said}",
                w.pod, w.container, w.image
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    if waits.iter().any(|(_, c)| c.waits_for_the_secret()) {
        format!(
            "{pods}. The charter's registry.pullSecret names the Secret {secret}: if it is not in namespace {namespace}, the user makes it there (Tenir writes none); the pull is retried by itself"
        )
    } else {
        format!(
            "{pods}. The registry did not refuse the caller, so the pull Secret {secret} is not the cause: the image's name or tag, or the registry, is; the pull is retried by itself"
        )
    }
}

/// Whether the waits hold a step without end: while each one's cause is a
/// refusal of the caller, or not known yet.
pub fn waits_for_the_secret(waits: &[(PullWait, PullCause)]) -> bool {
    waits.iter().all(|(_, c)| c.waits_for_the_secret())
}

/// The door's step while its pods wait to pull Tenir's image: for the
/// Secret, a wait with no end of its own; for any other cause, a failure
/// that the step's time to apply bounds.
pub fn door_pull_wait_words(
    namespace: &str,
    secret: &str,
    waits: &[(PullWait, PullCause)],
) -> String {
    let lead = if waits_for_the_secret(waits) {
        format!("waits until no pod of {namespace} waits to pull Tenir's image")
    } else {
        format!(
            "a pod of {namespace} cannot pull Tenir's image for a cause no pull Secret answers, and the step's time to apply runs"
        )
    };
    format!("{lead}: {}", pull_secret_words(namespace, secret, waits))
}

/// A team's session driver while its pods wait to pull Tenir's image.
pub fn driver_pull_wait_words(
    namespace: &str,
    secret: &str,
    waits: &[(PullWait, PullCause)],
) -> String {
    let lead = if waits_for_the_secret(waits) {
        "its team's session driver waits until its pods can pull Tenir's image"
    } else {
        "its team's session driver cannot pull Tenir's image"
    };
    format!("{lead}: {}", pull_secret_words(namespace, secret, waits))
}

/// An object found in one of Tenir's namespaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveObject {
    pub kind: String,
    pub name: String,
    /// Another object owns it, so that one explains it.
    pub owned: bool,
    pub labels: BTreeMap<String, String>,
}

/// A pod behind a Service's port, as its endpoint names it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PodAddress {
    /// The pod's name, or its address when the endpoint names no pod.
    pub pod: String,
    pub address: String,
    /// The pod's own port behind the Service's.
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolState {
    pub name: String,
    pub wanted: i64,
    pub ready: i64,
    /// Sandbox classes that do not resolve to a sandbox configuration.
    pub unresolved: Vec<String>,
}

/// How far the workers behind a pool have moved to the pool's template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RollState {
    /// Every worker runs the template, and no old one is left.
    Done { workers: i64 },
    /// Kubernetes says that the roll failed.
    Failed { why: String },
    Rolling {
        why: String,
        /// What a roll has, from its start.
        limit: Duration,
        /// Whether that time is up.
        late: bool,
    },
}

/// What the checks look at. Each answer is an error when the cluster could
/// not be asked, which makes the check unknown rather than failed.
pub trait Probe {
    fn workload(
        &self,
        kind: WorkloadKind,
        namespace: &str,
        name: &str,
    ) -> impl Future<Output = Result<Option<Workload>, String>> + Send;
    /// The custom resource definitions among these that do not exist.
    fn missing_crds(
        &self,
        names: &[String],
    ) -> impl Future<Output = Result<Vec<String>, String>> + Send;
    /// How many trust bundles the signer publishes.
    fn trust_bundles(&self, signer: &str) -> impl Future<Output = Result<usize, String>> + Send;
    /// The HTTP status of a GET and the start of its body, or why no answer
    /// came.
    fn http(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
        path: &str,
    ) -> impl Future<Output = Result<Result<(u16, String), String>, String>> + Send;
    /// Every pod behind a Service's port, from the endpoint slices that the
    /// cluster's own endpoint slice controller made for it, but the ones
    /// that are terminating; none when the Service is not there.
    fn endpoints(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
    ) -> impl Future<Output = Result<Vec<PodAddress>, String>> + Send {
        let _ = (namespace, service, port);
        async { Err("this probe reads no endpoints".to_owned()) }
    }
    /// The HTTP status and the body of a GET to one pod, with `host` as the
    /// request's host, or why no answer came.
    fn http_at(
        &self,
        host: &str,
        pod: &PodAddress,
        path: &str,
    ) -> impl Future<Output = Result<Result<(u16, String), String>, String>> + Send {
        let _ = (host, pod, path);
        async { Err("this probe reaches no pod".to_owned()) }
    }
    /// A key of a ConfigMap as the cluster has it, or nothing when the
    /// ConfigMap or the key is not there.
    fn config_value(
        &self,
        namespace: &str,
        name: &str,
        key: &str,
    ) -> impl Future<Output = Result<Option<String>, String>> + Send {
        let _ = (namespace, name, key);
        async { Err("this probe reads no ConfigMap".to_owned()) }
    }
    /// The arguments of one container of a Deployment, in its template and
    /// in each of its pods, and its roll; nothing when the Deployment is not
    /// there.
    fn deployment_args(
        &self,
        namespace: &str,
        deployment: &str,
        container: &str,
    ) -> impl Future<Output = Result<Option<ArgsRolled>, String>> + Send {
        let _ = (namespace, deployment, container);
        async { Err("this probe reads no Deployment's arguments".to_owned()) }
    }
    /// The template of each actor in an atespace, as Agent Substrate lists
    /// them: every actor, in any state, a candidate session's too. The
    /// keeper reads it as Agent Substrate's global viewer, which is a viewer
    /// of every atespace, and a viewer may list an atespace's actors.
    fn actor_templates(
        &self,
        atespace: &str,
    ) -> impl Future<Output = Result<Vec<String>, String>> + Send {
        let _ = atespace;
        async { Err("this probe has no access to Agent Substrate's API".to_owned()) }
    }
    /// Agent Substrate's access policy, the global one or an atespace's.
    fn access_policy(
        &self,
        atespace: Option<&str>,
    ) -> impl Future<Output = Result<PolicyRead, String>> + Send {
        let _ = atespace;
        async { Err("this probe has no access to Agent Substrate's API".to_owned()) }
    }
    /// How many keys the JSON Web Key Set at an HTTPS address holds, with
    /// the certificate verified by Agent Substrate's trust bundle, or why no
    /// set came.
    fn issuer_keys(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
        path: &str,
    ) -> impl Future<Output = Result<Result<usize, String>, String>> + Send {
        let _ = (namespace, service, port, path);
        async { Err("this probe has no Agent Substrate trust bundle".to_owned()) }
    }
    /// The init container `container` of each pod that `selector` names and
    /// that runs: pods that ended (evicted, failed or finished) and pods
    /// being deleted are left out.
    fn init_finished(
        &self,
        namespace: &str,
        selector: &str,
        container: &str,
    ) -> impl Future<Output = Result<Vec<InitState>, String>> + Send {
        let _ = (namespace, selector, container);
        async { Err("this probe reads no pods' init containers".to_owned()) }
    }
    /// When the trust anchors of the signer's live trust bundle (labelled
    /// `podcert.ate.dev/canarying=live`) were last written, or nothing when
    /// it publishes none.
    fn bundle_changed(
        &self,
        signer: &str,
    ) -> impl Future<Output = Result<Option<jiff::Timestamp>, String>> + Send {
        let _ = signer;
        async { Err("this probe reads no trust bundle's age".to_owned()) }
    }
    /// The pull Secrets that a ServiceAccount names. None when it names none
    /// or is not there, and for a probe that reads no accounts.
    fn account_pull_secrets(
        &self,
        namespace: &str,
        account: &str,
    ) -> impl Future<Output = Result<Vec<String>, String>> + Send {
        let _ = (namespace, account);
        async { Ok(Vec::new()) }
    }
    /// The containers of the namespace's pods, those `selector` takes when
    /// set, that wait because a pull failed (`ErrImagePull`,
    /// `ImagePullBackOff`, `RegistryUnavailable`,
    /// `SignatureValidationFailed`), init containers too; pods that ended
    /// or are being deleted are left out.
    fn pull_waits(
        &self,
        namespace: &str,
        selector: Option<&str>,
    ) -> impl Future<Output = Result<Vec<PullWait>, String>> + Send {
        let _ = (namespace, selector);
        async { Ok(Vec::new()) }
    }
    fn job(
        &self,
        namespace: &str,
        name: &str,
    ) -> impl Future<Output = Result<Option<JobState>, String>> + Send;
    /// Starts a task in a sandbox and deletes it: what happened, or why it did not start.
    fn canary(&self) -> impl Future<Output = Result<Result<String, String>, String>> + Send;
    /// The objects in a namespace that someone could have put there.
    fn objects(
        &self,
        namespace: &str,
    ) -> impl Future<Output = Result<Vec<LiveObject>, String>> + Send;
    fn pools(&self, namespace: &str)
    -> impl Future<Output = Result<Vec<PoolState>, String>> + Send;
    /// Each worker pool that Tenir rolls with a pack, as `namespace/name`,
    /// and its roll. `to` is the pack and the release the pools roll to.
    fn rolls(
        &self,
        to: &str,
    ) -> impl Future<Output = Result<Vec<(String, RollState)>, String>> + Send;
    /// The nodes' room ([`Room`]): what the schedulable nodes can give
    /// pods, less what the pods bound to them request.
    fn capacity(&self) -> impl Future<Output = Result<Room, String>> + Send {
        async { Err("this probe reads no room".to_owned()) }
    }
    /// What `namespace` holds, as far as a wait can be told from it: its
    /// pods, its volume claims and its events.
    fn seen(&self, namespace: &str) -> impl Future<Output = Result<waits::Seen, String>> + Send {
        let _ = namespace;
        async { Ok(waits::Seen::default()) }
    }
    /// The Lease `name` in `namespace`, as it is now: nothing when there is
    /// none. A probe that cannot read leases says so, which makes the
    /// session drivers' leaders unknown.
    fn lease(
        &self,
        namespace: &str,
        name: &str,
    ) -> impl Future<Output = Result<Option<LeaseRead>, String>> + Send {
        let _ = (namespace, name);
        async { Err("this probe reads no lease".to_owned()) }
    }
    /// The names of the pods of `namespace` that `selector` takes and that
    /// are ready: running, not being deleted, with the condition `Ready`
    /// true. A probe that cannot read pods says so, which makes the session
    /// drivers' leaders unknown.
    fn ready_pods(
        &self,
        namespace: &str,
        selector: &str,
    ) -> impl Future<Output = Result<Vec<String>, String>> + Send {
        let _ = (namespace, selector);
        async { Err("this probe reads no pods".to_owned()) }
    }
}

/// A Lease as the keeper reads it: who holds it, what changes with each
/// of its writes, and how long it lasts without a renewal. The holder's
/// renewal time is not read: the keeper never compares the holder's clock
/// with its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseRead {
    /// Empty when the holder handed it back.
    pub holder: String,
    /// Its `resourceVersion`, which every write changes, a renewal's too.
    pub version: String,
    /// As the holder wrote it, in seconds.
    pub seconds: Option<i64>,
}

/// The room the scheduler has for new pods: the schedulable nodes'
/// allocatable CPU and memory, less the requests of the pods bound to those
/// nodes. A pod bound to a cordoned or tainted node, and a pod that waits
/// for a node, counts against nothing.
#[derive(Debug, Clone)]
pub struct Room {
    /// Summed over the schedulable nodes, as `tenir_packs` judges it.
    pub capacity: tenir_packs::requirements::Capacity,
    /// Each schedulable node, with what it has free.
    pub nodes: Vec<NodeRoom>,
}

/// What one schedulable node has free for new pods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRoom {
    pub node: String,
    pub free_cpu_millis: u128,
    pub free_memory_bytes: u128,
}

impl Room {
    /// The node with the most CPU free, then the most memory.
    pub fn freest(&self) -> Option<&NodeRoom> {
        self.nodes
            .iter()
            .max_by_key(|n| (n.free_cpu_millis, n.free_memory_bytes))
    }

    /// Whether some node has `cpu_millis` and `memory_bytes` free.
    pub fn fits_a_node(&self, cpu_millis: u128, memory_bytes: u128) -> bool {
        self.nodes
            .iter()
            .any(|n| n.free_cpu_millis >= cpu_millis && n.free_memory_bytes >= memory_bytes)
    }

    /// What the schedulable nodes have free, in all and on the freest:
    /// `the schedulable nodes have 3050m CPU and 8.0 GiB free in all, the
    /// freest, kind-control-plane, 3050m CPU and 8.0 GiB`.
    pub fn free_words(&self) -> String {
        use tenir_packs::requirements::{cpu, memory};
        let c = &self.capacity;
        let all = format!(
            "{} and {}",
            cpu(c
                .allocatable_cpu_millis
                .saturating_sub(c.requested_cpu_millis)),
            memory(
                c.allocatable_memory_bytes
                    .saturating_sub(c.requested_memory_bytes)
            )
        );
        match self.freest() {
            None => "no node takes new pods".to_owned(),
            Some(n) => format!(
                "the schedulable nodes have {all} free in all, the freest, {}, {} and {}",
                n.node,
                cpu(n.free_cpu_millis),
                memory(n.free_memory_bytes)
            ),
        }
    }
}

pub struct PlatformChecks<P> {
    pub probe: P,
    /// How many times a step's check that does not pass yet is looked at, and how far apart.
    pub attempts: u32,
    pub pause: Duration,
    /// The last cause of a failed pull this checker saw, by the container
    /// that waits (namespace, pod, container, image): while the kubelet
    /// backs off, its message may carry none. A cache that a restart
    /// empties, which only makes the cause not known until the next failed
    /// pull is seen. A namespace's entries go with each read of it.
    pull_causes: std::sync::Mutex<BTreeMap<(String, String, String, String), String>>,
    /// Each team's driver Lease as this keeper last read it, by team: its
    /// version, when this keeper first read that version, on its own
    /// monotonic clock, and whether it has seen the lease change. A cache
    /// that a restart empties, which only makes the next look a first one.
    leases: std::sync::Mutex<BTreeMap<String, LeaseLook>>,
}

/// What the keeper keeps of a team's driver Lease between looks.
#[derive(Debug, Clone)]
struct LeaseLook {
    version: String,
    since: std::time::Instant,
    /// Whether this keeper has seen the lease written since its first look
    /// at it: a first look alone proves nothing of a renewal.
    renewed: bool,
}

/// What one look says of a team's driver Lease.
enum Lease {
    /// Renewed within its duration, as this keeper's own clock counts.
    Fresh,
    /// Unchanged for its duration or longer: its holder stopped renewing it.
    Stale(Duration),
    /// Not yet known: this keeper has not yet seen it written, and has not
    /// yet seen it unchanged for its duration.
    Unknown(Duration),
}

impl<P> PlatformChecks<P> {
    pub fn new(probe: P) -> Self {
        Self {
            probe,
            attempts: 12,
            pause: Duration::from_secs(5),
            pull_causes: std::sync::Mutex::new(BTreeMap::new()),
            leases: std::sync::Mutex::new(BTreeMap::new()),
        }
    }

    /// Judges `read`, the team's driver Lease as read now, by what this
    /// keeper saw of it before, and keeps what it saw. The lease is fresh
    /// when it changed since the last look, or when this keeper has seen it
    /// written before and has seen its current version for less than its
    /// duration. No clock of the holder's is read.
    fn judge(&self, team: &str, read: &LeaseRead, lasts: Duration) -> Lease {
        let now = std::time::Instant::now();
        let mut looks = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        let look = looks.entry(team.to_owned()).or_insert_with(|| LeaseLook {
            version: read.version.clone(),
            since: now,
            renewed: false,
        });
        if look.version != read.version {
            *look = LeaseLook {
                version: read.version.clone(),
                since: now,
                renewed: true,
            };
            return Lease::Fresh;
        }
        let unchanged = now.duration_since(look.since);
        if unchanged >= lasts {
            Lease::Stale(unchanged)
        } else if look.renewed {
            Lease::Fresh
        } else {
            Lease::Unknown(unchanged)
        }
    }

    /// Each wait of `namespace` with its cause: the one the kubelet's
    /// message gives, else the last one seen for the same container. The
    /// causes seen are kept, and those of containers that no longer wait
    /// in `namespace` are dropped.
    fn judged(&self, namespace: &str, waits: Vec<PullWait>) -> Vec<(PullWait, PullCause)> {
        let key = |w: &PullWait| {
            (
                namespace.to_owned(),
                w.pod.clone(),
                w.container.clone(),
                w.image.clone(),
            )
        };
        let Ok(mut seen) = self.pull_causes.lock() else {
            return waits
                .into_iter()
                .map(|w| {
                    let cause = judge(&w.image, kubelet_cause(&w).as_deref());
                    (w, cause)
                })
                .collect();
        };
        let waiting: BTreeSet<_> = waits.iter().map(key).collect();
        seen.retain(|k, _| k.0 != namespace || waiting.contains(k));
        waits
            .into_iter()
            .map(|w| {
                let cause = match kubelet_cause(&w) {
                    Some(cause) => {
                        seen.insert(key(&w), cause.clone());
                        Some(cause)
                    }
                    None => seen.get(&key(&w)).cloned(),
                };
                let cause = judge(&w.image, cause.as_deref());
                (w, cause)
            })
            .collect()
    }
}

fn record(
    name: impl Into<String>,
    result: CheckResult,
    evidence: impl Into<String>,
) -> CheckRecord {
    CheckRecord {
        name: name.into(),
        result,
        at: now(),
        evidence: evidence.into(),
    }
}

/// What a Job's state proves. A Job that has not ended is unknown while its
/// tries have time left, so that the keeper waits for it, and failed after.
fn job_record(name: String, namespace: &str, job: &str, state: &JobState) -> CheckRecord {
    let job = format!("Job {namespace}/{job}");
    let said = |last: &Option<String>| {
        last.as_deref()
            .map(|text| format!(". The last failed try said: `{text}`"))
            .unwrap_or_default()
    };
    match state {
        JobState::Complete => record(name, CheckResult::Passed, format!("{job} completed")),
        JobState::Failed { why, tries, last } => record(
            name,
            CheckResult::Failed,
            format!(
                "{job} failed after {tries} {}: {why}{}",
                if *tries == 1 { "try" } else { "tries" },
                said(last)
            ),
        ),
        JobState::Running {
            failed,
            tries,
            limit,
            late,
            last,
        } => {
            let minutes = limit.as_secs() / 60;
            let so_far = if *failed == 0 {
                String::new()
            } else {
                format!(": {failed} of its {tries} tries failed{}", said(last))
            };
            if *late {
                record(
                    name,
                    CheckResult::Failed,
                    format!("{job} has not completed within {minutes}m of its start{so_far}"),
                )
            } else {
                record(
                    name,
                    CheckResult::Unknown,
                    format!("{job} has not completed, and has {minutes}m from its start{so_far}"),
                )
            }
        }
    }
}

/// What the worker pools' rolls prove. A roll that has not ended is unknown
/// while it has time left, so that the keeper waits for it, and failed after.
fn rolls_record(name: String, to: &str, rolls: &[(String, RollState)]) -> CheckRecord {
    let mut result = CheckResult::Passed;
    let mut said = Vec::new();
    for (pool, state) in rolls {
        let (found, text) = match state {
            RollState::Done { workers } => (
                CheckResult::Passed,
                format!(
                    "{workers} of {workers} workers run the template for {to}, and no old one is left"
                ),
            ),
            RollState::Failed { why } => (CheckResult::Failed, why.clone()),
            RollState::Rolling { why, limit, late } => {
                let minutes = limit.as_secs() / 60;
                if *late {
                    (
                        CheckResult::Failed,
                        format!("{why}, and the {minutes}m from the roll's start are up"),
                    )
                } else {
                    (
                        CheckResult::Unknown,
                        format!("{why}, and the roll has {minutes}m from its start"),
                    )
                }
            }
        };
        result = match (result, found) {
            (CheckResult::Failed, _) | (_, CheckResult::Failed) => CheckResult::Failed,
            (CheckResult::Passed, CheckResult::Passed) => CheckResult::Passed,
            _ => CheckResult::Unknown,
        };
        said.push(format!("WorkerPool {pool}: {text}"));
    }
    if said.is_empty() {
        return record(
            name,
            CheckResult::Failed,
            format!("no worker pool's template names what it rolled for, so none rolled to {to}"),
        );
    }
    record(name, result, said.join("; "))
}

fn digest(image: &str) -> Option<&str> {
    image.split_once('@').map(|(_, digest)| digest)
}

/// What a pull check found.
enum PullRead {
    /// The account names no pull Secret: nothing is waited for.
    NoSecret,
    /// No container of the kind waits to pull.
    Clear,
    /// Containers wait to pull: the door's words, and whether a pull
    /// Secret answers each cause (the step waits without end) or not (the
    /// step's time runs).
    Waits { words: String, for_the_secret: bool },
}

impl<P: Probe + Sync> PlatformChecks<P> {
    /// What of KServe's kinds the cluster has from someone else.
    async fn kserve_there(&self, component: &Component) -> Found {
        const OWN: [&str; 4] = [
            "clusterstoragecontainers.serving.kserve.io",
            "inferenceservices.serving.kserve.io",
            "llminferenceserviceconfigs.serving.kserve.io",
            "llminferenceservices.serving.kserve.io",
        ];
        // Those of a model's router, which a cluster may bring without KServe,
        // as GKE does.
        const ROUTER: [&str; 2] = [
            "inferenceobjectives.llm-d.ai",
            "inferencepools.inference.networking.k8s.io",
        ];
        let there = match self.kinds_there(&[&OWN[..], &ROUTER[..]].concat()).await {
            Ok(there) => there,
            Err(e) => {
                return Found::Foreign {
                    difference: format!("whether the cluster has a KServe could not be read: {e}"),
                };
            }
        };
        let (router, own): (Vec<String>, Vec<String>) = there
            .into_iter()
            .partition(|kind| ROUTER.contains(&kind.as_str()));
        if !own.is_empty() {
            return Found::Foreign {
                difference: format!(
                    "the cluster already has KServe's kinds {}, and Tenir installs no KServe over another: it would replace that one's settings. If they are only what a removed KServe left, this one of Tenir's included, delete their objects and then the kinds, and this goes on. An object that stays in deletion waits for a finalizer that KServe no longer takes off: remove it by hand",
                    own.join(", ")
                ),
            };
        }
        let named: Vec<&str> = match component.parameters.get("crdsInCluster") {
            Some(Parameter::Text(names)) => names.split(',').collect(),
            _ => Vec::new(),
        };
        if router.iter().all(|kind| named.contains(&kind.as_str())) {
            return Found::Nothing;
        }
        Found::Foreign {
            difference: format!(
                "the cluster already has the kinds {}, which are not Tenir's, and this release installs no KServe beside them",
                router.join(", "),
            ),
        }
    }

    /// Which of these custom resource definitions the cluster has.
    async fn kinds_there(&self, names: &[&str]) -> Result<Vec<String>, String> {
        let names: Vec<String> = names.iter().map(ToString::to_string).collect();
        let missing = self.probe.missing_crds(&names).await?;
        Ok(names
            .into_iter()
            .filter(|name| !missing.contains(name))
            .collect())
    }

    /// Why a team's session driver has no replica that leads, or nothing
    /// when one does. A replica leads while it holds
    /// the driver's Lease and renews it, so the Deployment must have a
    /// replica ready, the Lease's holder must be one of its pods that is
    /// ready, by name, and this keeper must have seen the Lease renewed
    /// within its duration, by its own monotonic clock ([`Self::judge`]). The driver's own health service is the door's
    /// to ask: its port admits the door alone.
    pub(crate) async fn driver_down(&self, team: &Name) -> Option<String> {
        let namespace = render::runs_namespace(team);
        let driver = render::session_driver::NAME;
        let deployment = format!("Deployment {namespace}/{driver}");
        match self
            .probe
            .workload(WorkloadKind::Deployment, &namespace, driver)
            .await
        {
            Err(e) => return Some(format!("{deployment} could not be read: {e}")),
            Ok(None) => return Some(format!("{deployment} does not exist")),
            Ok(Some(w)) if w.ready < 1 => {
                return Some(format!(
                    "{deployment} has {} of {} replicas ready",
                    w.ready, w.wanted
                ));
            }
            Ok(Some(_)) => {}
        }
        // The holder must be one of the Deployment's pods that is ready: a
        // pod that is gone, or that does not serve, leads no session.
        let selector = format!("{}={driver}", render::session_driver::POD_LABEL);
        let ready = match self.probe.ready_pods(&namespace, &selector).await {
            Ok(ready) => ready,
            Err(e) => {
                return Some(format!("the pods of {deployment} could not be read: {e}"));
            }
        };
        let name = render::session_driver::LEASE_NAME;
        let lease = format!("Lease {namespace}/{name}");
        // A first look proves nothing: the keeper looks again, a renewal
        // apart, until it sees the lease written or unchanged for its
        // duration, and at most `attempts` times. What is still not known
        // then holds the step, and the next tick looks again.
        let mut looks = 0;
        loop {
            let read = match self.probe.lease(&namespace, name).await {
                Err(e) => return Some(format!("{lease} could not be read: {e}")),
                Ok(None) => return Some(format!("{lease} does not exist")),
                Ok(Some(read)) if read.holder.is_empty() => {
                    return Some(format!("{lease} has no holder: no replica leads"));
                }
                Ok(Some(read)) if !ready.contains(&read.holder) => {
                    return Some(format!(
                        "{lease} is held by {}, which is not a ready pod of {deployment} ({})",
                        read.holder,
                        if ready.is_empty() {
                            "none is ready".to_owned()
                        } else {
                            format!("ready: {}", ready.join(", "))
                        }
                    ));
                }
                Ok(Some(read)) => read,
            };
            let lasts = Duration::from_secs(
                read.seconds
                    .filter(|s| *s > 0)
                    .and_then(|s| u64::try_from(s).ok())
                    .unwrap_or(render::session_driver::LEASE_SECONDS),
            );
            match self.judge(team.as_str(), &read, lasts) {
                Lease::Fresh => return None,
                Lease::Stale(unchanged) => {
                    return Some(format!(
                        "{lease}, held by {}, has not changed in the {} s this keeper has seen it at version {}, and lasts {} s: its holder stopped renewing it",
                        read.holder,
                        unchanged.as_secs(),
                        read.version,
                        lasts.as_secs()
                    ));
                }
                Lease::Unknown(unchanged) if looks >= self.attempts => {
                    return Some(format!(
                        "{lease}, held by {}, has not been seen renewed yet: this keeper has seen it at version {} for {} s of its {} s, and looks again",
                        read.holder,
                        read.version,
                        unchanged.as_secs(),
                        lasts.as_secs()
                    ));
                }
                Lease::Unknown(_) => {
                    looks += 1;
                    tokio::time::sleep(self.pause).await;
                }
            }
        }
    }

    /// One look at the pods of `namespace` whose `container` cannot pull its
    /// image, where `account` names a pull Secret. Only that container is
    /// read: in the door's pods, the key relay, which runs Tenir's image.
    /// Envoy's image comes from where the release pins it, or the charter's
    /// mirror, so a pod whose Envoy cannot pull is left to `ready` and the
    /// GitOps engine's words. Without a pull Secret, no pod is listed.
    async fn pull_read(
        &self,
        namespace: &str,
        account: &str,
        container: &str,
    ) -> Result<PullRead, String> {
        let secrets = self.probe.account_pull_secrets(namespace, account).await?;
        if secrets.is_empty() {
            return Ok(PullRead::NoSecret);
        }
        let waits: Vec<PullWait> = self
            .probe
            .pull_waits(namespace, None)
            .await?
            .into_iter()
            .filter(|w| w.container == container)
            .collect();
        let waits = self.judged(namespace, waits);
        Ok(if waits.is_empty() {
            PullRead::Clear
        } else {
            PullRead::Waits {
                words: door_pull_wait_words(namespace, &secrets.join(", "), &waits),
                for_the_secret: waits_for_the_secret(&waits),
            }
        })
    }

    /// The step's pull checks that find a pod waiting to pull Tenir's image:
    /// the first, as a record. `Unknown` while a pull Secret answers its
    /// cause, `Failed` for any other cause. Nothing when the step names no
    /// pull check, when no pod waits, or when the cluster could not be read.
    async fn pull_waiting(
        &self,
        cluster: &Name,
        component: &Component,
        pack: &Pack,
        step: &Step,
    ) -> Option<CheckRecord> {
        // A step without a pull check renders nothing and reads nothing.
        if !pack.checks.iter().any(|c| {
            step.checks.contains(&c.id)
                && matches!(c.check, PlatformCheckKind::PullSecretMade { .. })
        }) {
            return None;
        }
        let checks = render::checks(cluster, component, pack).ok()?;
        for check in checks.iter().filter(|c| step.checks.contains(&c.id)) {
            if let PlatformCheckKind::PullSecretMade {
                namespace,
                service_account,
                container,
            } = &check.check
                && let Ok(PullRead::Waits {
                    words,
                    for_the_secret,
                }) = self.pull_read(namespace, service_account, container).await
            {
                let result = if for_the_secret {
                    CheckResult::Unknown
                } else {
                    CheckResult::Failed
                };
                return Some(record(check.id.to_string(), result, words));
            }
        }
        None
    }

    /// A step's check, looked at again while it does not pass. A failure
    /// can be a component that is still starting, so the last look counts.
    pub async fn run(&self, check: &PlatformCheck) -> CheckRecord {
        let mut last = self.once(check).await.0;
        for _ in 1..self.attempts.max(1) {
            if last.result == CheckResult::Passed {
                break;
            }
            tokio::time::sleep(self.pause).await;
            last = self.once(check).await.0;
        }
        last
    }

    /// One look at a check, without looking again.
    pub async fn look(&self, check: &PlatformCheck) -> CheckRecord {
        self.once(check).await.0
    }

    /// One look at a check, with the images of the workload it looked at.
    async fn once(&self, check: &PlatformCheck) -> (CheckRecord, Vec<String>) {
        use CheckResult::{Failed, Passed, Unknown};
        let name = check.id.to_string();
        match &check.check {
            PlatformCheckKind::Ready {
                kind,
                namespace,
                name: workload,
            } => {
                let what = format!("{kind:?} {namespace}/{workload}");
                match self.probe.workload(*kind, namespace, workload).await {
                    Ok(Some(w)) if w.wanted > 0 && w.ready >= w.wanted => (
                        record(
                            name,
                            Passed,
                            format!("{what}: {} of {} ready", w.ready, w.wanted),
                        ),
                        w.images,
                    ),
                    Ok(Some(w)) => (
                        record(
                            name,
                            Failed,
                            format!("{what}: {} of {} ready", w.ready, w.wanted),
                        ),
                        w.images,
                    ),
                    Ok(None) => (
                        record(name, Failed, format!("{what} does not exist")),
                        Vec::new(),
                    ),
                    Err(e) => (record(name, Unknown, e), Vec::new()),
                }
            }
            PlatformCheckKind::Crds(names) => (
                match self.probe.missing_crds(names).await {
                    Ok(missing) if missing.is_empty() => {
                        record(name, Passed, format!("{} exist", names.join(", ")))
                    }
                    Ok(missing) => {
                        record(name, Failed, format!("{} do not exist", missing.join(", ")))
                    }
                    Err(e) => record(name, Unknown, e),
                },
                Vec::new(),
            ),
            PlatformCheckKind::TrustBundles { signer } => (
                match self.probe.trust_bundles(signer).await {
                    Ok(0) => record(name, Failed, format!("{signer} publishes no trust bundle")),
                    Ok(n) => record(
                        name,
                        Passed,
                        format!("{signer} publishes {n} trust bundle(s)"),
                    ),
                    Err(e) => record(name, Unknown, e),
                },
                Vec::new(),
            ),
            PlatformCheckKind::Http {
                namespace,
                service,
                port,
                path,
            } => {
                let url = format!("http://{service}.{namespace}.svc:{port}{path}");
                (
                    match self.probe.http(namespace, service, *port, path).await {
                        Ok(Ok((200, _))) => record(name, Passed, format!("{url} answered 200")),
                        Ok(Ok((code, body))) => record(
                            name,
                            Failed,
                            match said(&body) {
                                Some(words) => format!("{url} answered {code}, saying: `{words}`"),
                                None => format!("{url} answered {code}"),
                            },
                        ),
                        Ok(Err(why)) => {
                            record(name, Failed, format!("{url} did not answer: {why}"))
                        }
                        Err(e) => record(name, Unknown, e),
                    },
                    Vec::new(),
                )
            }
            PlatformCheckKind::RoutesHeld {
                namespace,
                service,
                port,
                path,
                loaded,
                clusters_only,
                config_map,
                key,
            } => (
                match self.probe.config_value(namespace, config_map, key).await {
                    Ok(Some(version)) if !version.trim().is_empty() => {
                        self.held(
                            name,
                            namespace,
                            service,
                            *port,
                            path,
                            loaded,
                            readouts(*clusters_only),
                            &format!("{config_map}'s {key}"),
                            version.trim(),
                        )
                        .await
                    }
                    Ok(_) => record(
                        name,
                        Failed,
                        format!("ConfigMap {namespace}/{config_map} has no {key}"),
                    ),
                    Err(e) => record(name, Unknown, e),
                },
                Vec::new(),
            ),
            PlatformCheckKind::PullSecretMade {
                namespace,
                service_account,
                container,
            } => (
                match self.pull_read(namespace, service_account, container).await {
                    Err(e) => record(name, Unknown, e),
                    Ok(PullRead::NoSecret) => record(
                        name,
                        Passed,
                        format!("{namespace}/{service_account} names no pull Secret"),
                    ),
                    Ok(PullRead::Clear) => record(
                        name,
                        Passed,
                        format!("no {container} container of {namespace} waits to pull its image"),
                    ),
                    // A wait: the user makes the Secret if it is not there,
                    // and the kubelet retries the pull by itself.
                    Ok(PullRead::Waits {
                        words,
                        for_the_secret: true,
                    }) => record(name, Unknown, words),
                    // A cause no pull Secret answers: the step fails as for
                    // any check that does not pass.
                    Ok(PullRead::Waits {
                        words,
                        for_the_secret: false,
                    }) => record(name, Failed, words),
                },
                Vec::new(),
            ),
            PlatformCheckKind::JobComplete {
                namespace,
                name: job,
            } => (
                match self.probe.job(namespace, job).await {
                    Ok(Some(state)) => job_record(name, namespace, job, &state),
                    Ok(None) => record(
                        name,
                        Failed,
                        format!("Job {namespace}/{job} does not exist"),
                    ),
                    Err(e) => record(name, Unknown, e),
                },
                Vec::new(),
            ),
            PlatformCheckKind::PoolsRolled { to } => (
                match self.probe.rolls(to).await {
                    Ok(rolls) => rolls_record(name, to, &rolls),
                    Err(e) => record(name, Unknown, e),
                },
                Vec::new(),
            ),
            PlatformCheckKind::PreStopSleep {
                namespace,
                deployment,
                container,
                seconds,
            } => {
                let what = format!("Deployment {namespace}/{deployment}, container {container}");
                let Ok(wanted) = seconds.parse::<i64>() else {
                    return (
                        record(
                            name,
                            Failed,
                            format!("{what}: {seconds:?} is not a number of seconds"),
                        ),
                        Vec::new(),
                    );
                };
                (
                    match self
                        .probe
                        .workload(WorkloadKind::Deployment, namespace, deployment)
                        .await
                    {
                        Ok(Some(w)) => match w.pre_stop_sleeps.get(container) {
                            Some(held) if *held >= wanted => record(
                                name,
                                Passed,
                                format!("{what} holds SIGTERM back for {held} s"),
                            ),
                            Some(held) => record(
                                name,
                                Failed,
                                format!(
                                    "{what} holds SIGTERM back for {held} s, and {wanted} s are asked for"
                                ),
                            ),
                            None => record(
                                name,
                                Failed,
                                format!(
                                    "{what} has no preStop sleep: a worker's process gets SIGTERM before its sessions are suspended"
                                ),
                            ),
                        },
                        Ok(None) => record(name, Failed, format!("{what} does not exist")),
                        Err(e) => record(name, Unknown, e),
                    },
                    Vec::new(),
                )
            }
            PlatformCheckKind::ArgumentList {
                namespace,
                deployment,
                container,
                flag,
                values,
            } => {
                let what = format!("Deployment {namespace}/{deployment}, container {container}");
                (
                    match self
                        .probe
                        .deployment_args(namespace, deployment, container)
                        .await
                    {
                        Ok(Some(found)) => {
                            arguments_record(name, &what, flag, &list_of(values), &found)
                        }
                        Ok(None) => record(name, Failed, format!("{what} does not exist")),
                        Err(e) => record(name, Unknown, e),
                    },
                    Vec::new(),
                )
            }
            PlatformCheckKind::AccessPolicies {
                global,
                atespaces,
                atespace,
                granted_by,
            } => {
                let mut asked = vec![(
                    None,
                    "the global policy".to_owned(),
                    wanted_policy(global, None),
                )];
                for team in list_of(atespaces) {
                    let wanted = wanted_policy(atespace, Some(&team));
                    asked.push((
                        Some(team.clone()),
                        format!("atespace {team}'s policy"),
                        wanted,
                    ));
                }
                let mut differs = Vec::new();
                let mut refused = Vec::new();
                let mut unread = Vec::new();
                for (which, what, wanted) in &asked {
                    match self.probe.access_policy(which.as_deref()).await {
                        Ok(PolicyRead::Found(held)) => {
                            if let Some(diff) = policy_difference(wanted, &policy_of(&held)) {
                                differs.push(format!("{what} {diff}"));
                            }
                        }
                        Ok(PolicyRead::Missing) => differs.push(format!("{what} does not exist")),
                        Ok(PolicyRead::Refused(why)) => refused.push(format!("{what}: {why}")),
                        Err(e) => unread.push(e),
                    }
                }
                let refusal = || {
                    format!(
                        "Agent Substrate's API refused the keeper's read of {}",
                        refused.join("; ")
                    )
                };
                let job = format!("Job {}/{}", granted_by.namespace, granted_by.name);
                (
                    if !differs.is_empty() {
                        record(name, Failed, differs.join("; "))
                    } else if !refused.is_empty() {
                        match self
                            .probe
                            .job(&granted_by.namespace, &granted_by.name)
                            .await
                        {
                            Ok(Some(JobState::Complete)) => record(
                                name,
                                Failed,
                                format!(
                                    "{}. {job} has completed, so the keeper's viewer grant is missing: the global policy does not make the keeper's account a viewer (globalViewers)",
                                    refusal()
                                ),
                            ),
                            Ok(_) => record(
                                name,
                                Unknown,
                                format!(
                                    "{}, and {job}, which grants the keeper its viewer role, has not completed yet",
                                    refusal()
                                ),
                            ),
                            Err(e) => record(name, Unknown, format!("{}; {job}: {e}", refusal())),
                        }
                    } else if let Some(first) = unread.first() {
                        record(name, Unknown, first.clone())
                    } else {
                        record(
                            name,
                            Passed,
                            format!(
                                "{} access polic{} equal the rendered ones",
                                asked.len(),
                                if asked.len() == 1 { "y" } else { "ies" }
                            ),
                        )
                    },
                    Vec::new(),
                )
            }
            PlatformCheckKind::IssuerKeys {
                namespace,
                service,
                port,
                path,
            } => {
                let url = format!("https://{service}.{namespace}.svc:{port}{path}");
                (
                    match self
                        .probe
                        .issuer_keys(namespace, service, *port, path)
                        .await
                    {
                        Ok(Ok(0)) => record(name, Failed, format!("{url} answered with no key")),
                        Ok(Ok(n)) => record(
                            name,
                            Passed,
                            format!(
                                "{url} answered with {n} key(s), verified by Agent Substrate's trust bundle"
                            ),
                        ),
                        Ok(Err(why)) => {
                            record(name, Failed, format!("{url} did not answer: {why}"))
                        }
                        Err(e) => record(name, Unknown, e),
                    },
                    Vec::new(),
                )
            }
            PlatformCheckKind::BundleMerged {
                namespace,
                selector,
                init_container,
                signer,
            } => {
                let changed = self.probe.bundle_changed(signer).await;
                let merged = self
                    .probe
                    .init_finished(namespace, selector, init_container)
                    .await;
                (
                    match (changed, merged) {
                        (Err(e), _) | (_, Err(e)) => record(name, Unknown, e),
                        (Ok(None), _) => record(
                            name,
                            Failed,
                            format!("{signer} publishes no live trust bundle"),
                        ),
                        (Ok(Some(changed)), Ok(pods)) => merged_record(
                            name,
                            &format!("the pods of {selector} in {namespace}"),
                            init_container,
                            signer,
                            changed,
                            &pods,
                            jiff::Timestamp::now(),
                        ),
                    },
                    Vec::new(),
                )
            }
            PlatformCheckKind::CanaryTask => (
                match self.probe.canary().await {
                    Ok(Ok(evidence)) => record(name, Passed, evidence),
                    Ok(Err(why)) => record(name, Failed, why),
                    Err(e) => record(name, Unknown, e),
                },
                Vec::new(),
            ),
        }
    }

    /// Whether every pod behind a Service's port holds `version`: each
    /// answers 200 on `<path><version>`, and its answer on `loaded` names
    /// `version` for each of `readouts`, Envoy's own of the files it applied
    /// whole. A look through the Service reaches
    /// one pod, so each pod is asked at its own address; one pod that does
    /// not hold the version fails the check, and the evidence says which pod
    /// and which file of it is behind.
    #[allow(clippy::too_many_arguments)]
    async fn held(
        &self,
        name: String,
        namespace: &str,
        service: &str,
        port: u16,
        path: &str,
        loaded: &str,
        readouts: &[(&str, &str)],
        what: &str,
        version: &str,
    ) -> CheckRecord {
        use CheckResult::{Failed, Passed, Unknown};
        let at = format!("{path}{version}");
        let behind = format!("Service {namespace}/{service}'s port {port}");
        let pods = match self.probe.endpoints(namespace, service, port).await {
            Ok(pods) => pods,
            Err(e) => return record(name, Unknown, e),
        };
        if pods.is_empty() {
            return record(
                name,
                Failed,
                format!("no pod is behind {behind}, so none holds {what}, {version}"),
            );
        }
        let host = format!("{service}.{namespace}.svc");
        let (mut holding, mut not, mut unknown) = (Vec::new(), Vec::new(), None);
        for pod in &pods {
            let at_pod = |path: &str| format!("{} ({}:{}{path})", pod.pod, pod.address, pod.port);
            match self.probe.http_at(&host, pod, &at).await {
                Ok(Ok((200, _))) => {}
                Ok(Ok((code, _))) => {
                    not.push(format!("{} answered {code}", at_pod(&at)));
                    continue;
                }
                Ok(Err(why)) => {
                    not.push(format!("{} did not answer: {why}", at_pod(&at)));
                    continue;
                }
                Err(e) => {
                    unknown = Some(e);
                    continue;
                }
            }
            let body = match self.probe.http_at(&host, pod, loaded).await {
                Ok(Ok((200, body))) => body,
                Ok(Ok((code, _))) => {
                    not.push(format!("{} answered {code}", at_pod(loaded)));
                    continue;
                }
                Ok(Err(why)) => {
                    not.push(format!("{} did not answer: {why}", at_pod(loaded)));
                    continue;
                }
                Err(e) => {
                    unknown = Some(e);
                    continue;
                }
            };
            let files: Vec<String> = readouts
            .iter()
            .filter_map(|(readout, file)| match readout_value(&body, readout) {
                Some(applied) if applied == version => None,
                Some("") => Some(format!(
                    "its Envoy applied no {file} file whole ({readout} is empty)"
                )),
                Some(applied) => Some(format!(
                    "the last {file} file its Envoy applied whole is {applied}, not {version} ({readout})"
                )),
                None => Some(format!("its answer names no {readout}")),
            })
            .collect();
            if files.is_empty() {
                holding.push(pod.pod.clone());
            } else {
                not.push(format!("{}: {}", at_pod(loaded), files.join("; ")));
            }
        }
        if !not.is_empty() {
            record(
                name,
                Failed,
                format!(
                    "{} of the {} pods behind {behind} {} {what}, {version}: {}",
                    not.len(),
                    pods.len(),
                    if not.len() == 1 {
                        "does not hold"
                    } else {
                        "do not hold"
                    },
                    not.join("; ")
                ),
            )
        } else if let Some(e) = unknown {
            record(name, Unknown, e)
        } else {
            record(
                name,
                Passed,
                format!(
                    "each of the {} pods behind {behind} answered 200 on {at}, and its Envoy applied the {} of {version} whole ({loaded}): {} hold {what}",
                    pods.len(),
                    readouts
                        .iter()
                        .map(|(_, file)| *file)
                        .collect::<Vec<_>>()
                        .join(" and "),
                    holding.join(", ")
                ),
            )
        }
    }

    /// The platform row, for the cluster's platform as the record has it.
    /// A component under change is proved by its steps instead, and a Job or
    /// a roll of the worker pools proves only the step that ran it, so none
    /// of them is looked at here.
    pub async fn platform(
        &self,
        record_: &Snapshot,
        cluster: &Name,
        packs: &Index,
    ) -> Vec<CheckRecord> {
        let Some(platform) = record_.platforms.get(cluster) else {
            return Vec::new();
        };
        let pinned: BTreeSet<&str> = platform
            .components
            .iter()
            .filter_map(|c| packs.get(c.pack.as_str()))
            .flat_map(|pack| pack.images.values())
            .filter_map(|image| digest(image.as_str()))
            .collect();
        // Tenir's own image, which no pack pins (the `tenir` pack has no
        // `images`): a Tenir release moves it, as the platform's `tenir`
        // component names it. It belongs in two places alone, and is taken
        // as pinned there and nowhere else ([`runs_tenir`]).
        let tenir = tenir_packs::render::door::tenir_image(platform, packs);
        let mut out = Vec::new();
        let mut canary = None;
        for component in platform.components.iter().filter(|c| c.change.is_none()) {
            let Some(pack) = packs.get(component.pack.as_str()) else {
                out.push(record(
                    format!("{}/versions", component.name),
                    CheckResult::Failed,
                    format!("this release carries no {} pack", component.pack),
                ));
                continue;
            };
            let checks = match render::checks(cluster, component, pack) {
                Ok(checks) => checks,
                Err(errors) => {
                    let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
                    out.push(record(
                        format!("{}/checks", component.name),
                        CheckResult::Failed,
                        errors.join("; "),
                    ));
                    continue;
                }
            };
            let mut foreign = Vec::new();
            for check in &checks {
                // What this platform has nothing to ask of: no agent, no
                // viewer role, no team's atespace.
                if !check.asked() {
                    continue;
                }
                match check.check {
                    PlatformCheckKind::JobComplete { .. }
                    | PlatformCheckKind::PoolsRolled { .. } => continue,
                    PlatformCheckKind::CanaryTask => {
                        canary.get_or_insert_with(|| check.clone());
                        continue;
                    }
                    // A hook that nothing asks for is not looked for.
                    PlatformCheckKind::PreStopSleep { ref seconds, .. } if seconds.is_empty() => {
                        continue;
                    }
                    _ => {}
                }
                let (mut found, images) = self.once(check).await;
                found.name = format!("{}/{}", component.name, check.id);
                out.push(found);
                if let PlatformCheckKind::Ready {
                    kind,
                    namespace,
                    name,
                } = &check.check
                {
                    let own = runs_tenir(pack, *kind, name);
                    foreign.extend(
                        images
                            .into_iter()
                            .filter(|image| {
                                !(own && *image == tenir)
                                    && digest(image).is_none_or(|d| !pinned.contains(d))
                            })
                            .map(|image| format!("{namespace}/{name} runs {image}")),
                    );
                }
            }
            out.push(versions(component, pack, &foreign));
            if pack.name.as_str() == "worker-pool" {
                out.push(self.pools(component, pack, cluster).await);
            }
        }
        if let Some(check) = canary {
            let (mut found, _) = self.once(&check).await;
            found.name = "canary-task".into();
            out.push(found);
        }
        out.push(self.unexplained(record_, cluster).await);
        out
    }

    async fn pools(&self, component: &Component, pack: &Pack, cluster: &Name) -> CheckRecord {
        let name = format!("{}/free-workers", component.name);
        let namespace = render::checks(cluster, component, pack)
            .ok()
            .and_then(|checks| {
                checks.into_iter().find_map(|c| match c.check {
                    PlatformCheckKind::Ready { namespace, .. } => Some(namespace),
                    _ => None,
                })
            })
            .unwrap_or_else(|| component.name.to_string());
        match self.probe.pools(&namespace).await {
            Err(e) => record(name, CheckResult::Unknown, e),
            Ok(pools) => {
                let pool = pools.iter().find(|p| p.name == component.name.as_str());
                match pool {
                    None => record(
                        name,
                        CheckResult::Failed,
                        format!("no worker pool {namespace}/{}", component.name),
                    ),
                    Some(p) if !p.unresolved.is_empty() => record(
                        name,
                        CheckResult::Failed,
                        format!("sandbox classes {} do not resolve", p.unresolved.join(", ")),
                    ),
                    Some(p) if p.ready == 0 => record(
                        name,
                        CheckResult::Failed,
                        format!("none of {} workers is ready", p.wanted),
                    ),
                    Some(p) => record(
                        name,
                        CheckResult::Passed,
                        format!("{} of {} workers ready", p.ready, p.wanted),
                    ),
                }
            }
        }
    }

    /// Objects in Tenir's namespaces, the ones the generated tree creates
    /// with Tenir's label, that the tree does not explain. Secrets are not
    /// looked at: the keeper holds no right to read them.
    pub async fn unexplained(&self, record_: &Snapshot, cluster: &Name) -> CheckRecord {
        let name = "unexplained-objects";
        let tree = Tree::of(record_, cluster);
        if tree.namespaces.is_empty() {
            return record(
                name,
                CheckResult::Passed,
                "the generated tree creates no namespace of Tenir's yet",
            );
        }
        let mut found = Vec::new();
        for namespace in &tree.namespaces {
            let objects = match self.probe.objects(namespace).await {
                Ok(objects) => objects,
                Err(e) => return record(name, CheckResult::Unknown, e),
            };
            found.extend(
                objects
                    .iter()
                    .filter(|o| !tree.explains(namespace, o))
                    .map(|o| format!("{} {namespace}/{}", o.kind, o.name)),
            );
        }
        if found.is_empty() {
            record(
                name,
                CheckResult::Passed,
                format!(
                    "everything in {} is in the record (Secrets are not read)",
                    tree.namespaces
                        .iter()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
        } else {
            let more = found.len().saturating_sub(10);
            found.truncate(10);
            let mut evidence = format!("not in the record: {}", found.join(", "));
            if more > 0 {
                evidence.push_str(&format!(", and {more} more"));
            }
            record(name, CheckResult::Failed, evidence)
        }
    }
}

/// The values of a comma-separated list, as a set.
fn list_of(text: &str) -> BTreeSet<String> {
    text.split(',')
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .collect()
}

/// The values a list of arguments gives a flag: every `<flag>=a,b`, joined.
fn flag_values(args: &[String], flag: &str) -> BTreeSet<String> {
    let prefix = format!("{flag}=");
    args.iter()
        .filter_map(|a| a.strip_prefix(&prefix))
        .flat_map(list_of)
        .collect()
}

/// What a Deployment's template and pods prove of the values its container
/// gives a flag. A template that differs from the rendered list fails: the
/// cluster was not asked for it. Pods that do not hold it yet, or a roll
/// under way, are not yet a pass, until Kubernetes says the roll failed.
fn arguments_record(
    name: String,
    what: &str,
    flag: &str,
    wanted: &BTreeSet<String>,
    found: &ArgsRolled,
) -> CheckRecord {
    use CheckResult::{Failed, Passed, Unknown};
    let Some(template) = &found.template else {
        return record(
            name,
            Failed,
            format!("{what}: its template has no such container"),
        );
    };
    let behind: Vec<String> = found
        .pods
        .iter()
        .filter_map(|(pod, args)| match args {
            None => Some(format!("pod {pod} runs no such container")),
            Some(args) => {
                let held = flag_values(args, flag);
                (held != *wanted).then(|| {
                    format!(
                        "pod {pod}'s {flag} {}",
                        difference(&(wanted - &held), &(&held - wanted))
                    )
                })
            }
        })
        .collect();
    let held = flag_values(template, flag);
    if held != *wanted {
        let mut said = vec![format!(
            "the template's {flag} {}",
            difference(&(wanted - &held), &(&held - wanted))
        )];
        said.extend(behind);
        return record(name, Failed, format!("{what}: {}", said.join("; ")));
    }
    let mut why = Vec::new();
    if let Some(rolling) = &found.rolling {
        why.push(format!("its roll is not done: {rolling}"));
    }
    why.extend(behind);
    if let Some(stalled) = &found.stalled {
        why.insert(0, format!("Kubernetes says its roll failed: {stalled}"));
        return record(name, Failed, format!("{what}: {}", why.join("; ")));
    }
    if !why.is_empty() {
        return record(
            name,
            Unknown,
            format!(
                "{what}: the template lists the {} rendered values, and not yet every pod: {}",
                wanted.len(),
                why.join("; ")
            ),
        );
    }
    if found.pods.is_empty() {
        return record(name, Failed, format!("{what}: no pod of it runs"));
    }
    let pods: Vec<&str> = found.pods.iter().map(|(pod, _)| pod.as_str()).collect();
    record(
        name,
        Passed,
        format!(
            "{what}: {flag} lists the {} rendered values, no more, in the template and in each of its pods ({}), and its roll is done",
            wanted.len(),
            pods.join(", ")
        ),
    )
}

/// What the pods' init containers prove of a signer's trust bundle that
/// changed at `changed`, at `now`.
fn merged_record(
    name: String,
    what: &str,
    init_container: &str,
    signer: &str,
    changed: jiff::Timestamp,
    pods: &[InitState],
    now: jiff::Timestamp,
) -> CheckRecord {
    use CheckResult::{Failed, Passed, Unknown};
    if pods.is_empty() {
        return record(name, Failed, format!("{what}: there is none"));
    }
    let stale: Vec<String> = pods
        .iter()
        .filter_map(|p| {
            p.ended
                .filter(|at| *at < changed)
                .map(|at| format!("{} merged it at {at}", p.pod))
        })
        .collect();
    let limit = i64::try_from(INIT_WITHIN.as_secs()).unwrap_or(i64::MAX);
    let (stuck, starting): (Vec<&InitState>, Vec<&InitState>) =
        pods.iter().filter(|p| p.ended.is_none()).partition(|p| {
            p.started
                .is_some_and(|at| at.as_second().saturating_add(limit) <= now.as_second())
        });
    let names = |pods: &[&InitState]| {
        pods.iter()
            .map(|p| p.pod.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut failed = Vec::new();
    if !stale.is_empty() {
        failed.push(format!(
            "{signer}'s live trust bundle changed at {changed}, and {}: restart {}, so that its init container {init_container} merges the current bundle, or its calls to a server with a certificate of that signer fail. Tenir detects this and restarts nothing",
            stale.join(", "),
            if stale.len() == 1 {
                "that pod"
            } else {
                "those pods"
            },
        ));
    }
    if !stuck.is_empty() {
        failed.push(format!(
            "{}: {init_container} has not ended within {}m of the pod's start",
            names(&stuck),
            INIT_WITHIN.as_secs() / 60
        ));
    }
    if !failed.is_empty() {
        return record(name, Failed, failed.join("; "));
    }
    if !starting.is_empty() {
        return record(
            name,
            Unknown,
            format!(
                "{}: {init_container} has not ended yet, and has {}m from the pod's start",
                names(&starting),
                INIT_WITHIN.as_secs() / 60
            ),
        );
    }
    record(
        name,
        Passed,
        format!("{what} merged {signer}'s live trust bundle after it last changed, at {changed}"),
    )
}

/// Roles and the set of their members. A role with no member is no role,
/// and a role named twice holds both lists, since neither order nor
/// repetition means anything to a policy.
type Policy = BTreeMap<String, BTreeSet<String>>;

fn policy_of(bindings: &[(String, Vec<String>)]) -> Policy {
    let mut policy = Policy::new();
    for (role, members) in bindings {
        let members: BTreeSet<String> = members
            .iter()
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty())
            .collect();
        if !members.is_empty() {
            policy.entry(role.clone()).or_default().extend(members);
        }
    }
    policy
}

/// The policy a pack renders: its bindings, with `{atespace}` in the
/// members filled in for the atespace's own.
fn wanted_policy(bindings: &[tenir_packs::model::PolicyBinding], atespace: Option<&str>) -> Policy {
    let bindings: Vec<(String, Vec<String>)> = bindings
        .iter()
        .map(|b| {
            let members = match atespace {
                Some(name) => b.members.replace("{atespace}", name),
                None => b.members.clone(),
            };
            (b.role.clone(), list_of(&members).into_iter().collect())
        })
        .collect();
    policy_of(&bindings)
}

/// What differs between a rendered policy and the one Agent Substrate
/// holds, in words, or nothing when they are equal.
fn policy_difference(wanted: &Policy, held: &Policy) -> Option<String> {
    let mut parts = Vec::new();
    for role in wanted.keys().chain(held.keys()).collect::<BTreeSet<_>>() {
        let empty = BTreeSet::new();
        let (w, h) = (
            wanted.get(role).unwrap_or(&empty),
            held.get(role).unwrap_or(&empty),
        );
        let (missing, extra) = (w - h, h - w);
        if !missing.is_empty() || !extra.is_empty() {
            parts.push(format!("role {role}: {}", difference(&missing, &extra)));
        }
    }
    (!parts.is_empty()).then(|| format!("differs: {}", parts.join("; ")))
}

/// What a set lacks and what it has too much of, in words.
fn difference(missing: &BTreeSet<String>, extra: &BTreeSet<String>) -> String {
    let mut parts = Vec::new();
    if !missing.is_empty() {
        parts.push(format!(
            "lacks {}",
            missing.iter().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    if !extra.is_empty() {
        parts.push(format!(
            "has {} more than rendered",
            extra.iter().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    parts.join("; ")
}

/// Envoy's readouts that a door's routes are judged by, each with the file it
/// is of.
fn readouts(clusters_only: bool) -> &'static [(&'static str, &'static str)] {
    const ALL: &[(&str, &str)] = &[
        (door::LISTENERS_READOUT, "listeners"),
        (door::CLUSTERS_READOUT, "clusters"),
    ];
    if clusters_only { &ALL[1..] } else { ALL }
}

/// The value of one of Envoy's readouts in an answer of its statistics in
/// text, a line `<readout>: "<value>"`; nothing when no line names it.
fn readout_value<'a>(body: &'a str, readout: &str) -> Option<&'a str> {
    body.lines().find_map(|line| {
        let value = line.trim().strip_prefix(readout)?.strip_prefix(": ")?;
        Some(value.trim_matches('"'))
    })
}

/// Whether a workload that a pack's `ready` check names is one of the
/// places Tenir's own image belongs: a Deployment of the `tenir` component
/// (the keeper), and the Deployment of each door, whose key relay runs it.
/// Tenir's image in any other component's workload is an image no
/// pack pins, as any other image in the door's pod is.
fn runs_tenir(pack: &Pack, kind: WorkloadKind, name: &str) -> bool {
    kind == WorkloadKind::Deployment
        && match pack.name.as_str() {
            "tenir" => true,
            "door" => name == tenir_packs::render::door::DEPLOYMENT,
            tenir_packs::render::model_door::PACK => {
                name == tenir_packs::render::model_door::DEPLOYMENT
            }
            _ => false,
        }
}

fn versions(component: &Component, pack: &Pack, foreign: &[String]) -> CheckRecord {
    let name = format!("{}/versions", component.name);
    let pinned = pack.pin.version();
    if component.version != pinned {
        return record(
            name,
            CheckResult::Failed,
            format!(
                "platform.yaml has {}, and the pack pins {pinned}",
                component.version
            ),
        );
    }
    if !foreign.is_empty() {
        return record(
            name,
            CheckResult::Failed,
            format!("images no installed pack pins: {}", foreign.join(", ")),
        );
    }
    record(
        name,
        CheckResult::Passed,
        format!("{pinned}, and every image it runs is one the packs pin"),
    )
}

/// What the generated tree puts in Tenir's namespaces.
struct Tree {
    namespaces: BTreeSet<String>,
    /// (namespace, kind, name)
    objects: BTreeSet<(String, String, String)>,
    /// (namespace, claim template, StatefulSet)
    claims: Vec<(String, String, String)>,
}

impl Tree {
    fn of(record: &Snapshot, cluster: &Name) -> Self {
        let mut tree = Tree {
            namespaces: BTreeSet::new(),
            objects: BTreeSet::new(),
            claims: Vec::new(),
        };
        for (path, bytes) in &record.files {
            let Ok(parsed @ RecordPath::Generated { .. }) = RecordPath::parse(path) else {
                continue;
            };
            if parsed.cluster() != Some(cluster) {
                continue;
            }
            let Ok(text) = std::str::from_utf8(bytes) else {
                continue;
            };
            for document in text.split("\n---") {
                let Ok(object) = serde_saphyr::from_str::<Value>(document) else {
                    continue;
                };
                let field = |path: &[&str]| {
                    let mut value = &object;
                    for key in path {
                        value = &value[*key];
                    }
                    value.as_str().map(str::to_owned)
                };
                let (Some(kind), Some(name)) = (field(&["kind"]), field(&["metadata", "name"]))
                else {
                    continue;
                };
                if kind == "Namespace" {
                    if field(&["metadata", "labels", MANAGED_BY]).as_deref() == Some("tenir") {
                        tree.namespaces.insert(name);
                    }
                    continue;
                }
                let Some(namespace) = field(&["metadata", "namespace"]) else {
                    continue;
                };
                if kind == "StatefulSet"
                    && let Some(templates) = object["spec"]["volumeClaimTemplates"].as_array()
                {
                    for template in templates {
                        if let Some(claim) = template["metadata"]["name"].as_str() {
                            tree.claims
                                .push((namespace.clone(), claim.to_owned(), name.clone()));
                        }
                    }
                }
                tree.objects.insert((namespace, kind, name));
            }
        }
        tree
    }

    fn explains(&self, namespace: &str, object: &LiveObject) -> bool {
        // Tenir's label explains what Tenir makes at run time, such as a
        // trial's or a wrap's Job. It makes no ConfigMap at run time, and a
        // team's session driver serves the agent of any ConfigMap with its
        // label: a ConfigMap is explained only by its place in the tree.
        let labelled = object.labels.get(MANAGED_BY).map(String::as_str) == Some("tenir");
        if object.owned || (labelled && object.kind != "ConfigMap") {
            return true;
        }
        let kubernetes_own = matches!(
            (object.kind.as_str(), object.name.as_str()),
            ("ServiceAccount", "default") | ("ConfigMap", "kube-root-ca.crt")
        );
        if kubernetes_own {
            return true;
        }
        if object.kind == "PersistentVolumeClaim"
            && self.claims.iter().any(|(ns, claim, set)| {
                ns == namespace
                    && object
                        .name
                        .strip_prefix(&format!("{claim}-{set}-"))
                        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
            })
        {
            return true;
        }
        let made = MADE_BY.iter().any(|(maker, kind, name)| {
            object.kind == *kind
                && object.name == *name
                && self
                    .objects
                    .iter()
                    .any(|(ns, k, _)| ns == namespace && k == maker)
        });
        made || self.objects.contains(&(
            namespace.to_owned(),
            object.kind.clone(),
            object.name.clone(),
        ))
    }
}

impl<P: Probe + Sync> Checker for PlatformChecks<P> {
    async fn check(
        &self,
        cluster: &Name,
        component: &Component,
        pack: &Pack,
        step: &Step,
    ) -> Vec<CheckRecord> {
        let checks = match render::checks(cluster, component, pack) {
            Ok(checks) => checks,
            Err(errors) => {
                let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
                return vec![record("checks", CheckResult::Failed, errors.join("; "))];
            }
        };
        let mut out = Vec::new();
        for id in &step.checks {
            match checks.iter().find(|c| &c.id == id) {
                // Asks nothing here, and leaves no record of it.
                Some(check) if !check.asked() => {}
                Some(check) => {
                    let found = self.run(check).await;
                    // A pull Secret that the user has yet to make is a wait,
                    // and what comes after it (the pods ready) is not asked
                    // while it lasts: the step goes on once the Secret is
                    // there. A pull that fails for another cause fails the
                    // step, and the rest is not asked either.
                    let waits = matches!(check.check, PlatformCheckKind::PullSecretMade { .. })
                        && found.result != CheckResult::Passed;
                    out.push(found);
                    if waits {
                        break;
                    }
                }
                None => out.push(record(
                    id.to_string(),
                    CheckResult::Failed,
                    format!("{id} is not one of the {} pack's checks", pack.name),
                )),
            }
        }
        out
    }

    async fn step_pull_wait(
        &self,
        cluster: &Name,
        component: &Component,
        pack: &Pack,
        step: &Step,
    ) -> Option<CheckRecord> {
        self.pull_waiting(cluster, component, pack, step).await
    }

    fn reads_drivers(&self) -> bool {
        true
    }

    async fn drivers_down(&self, teams: &[Name]) -> Vec<crate::execute::DriverDown> {
        let mut down = Vec::new();
        for team in teams {
            if let Some(why) = self.driver_down(team).await {
                down.push(crate::execute::DriverDown {
                    team: team.clone(),
                    why,
                });
            }
        }
        down
    }

    /// The door pack's own `routes` check, asked for `version`, the version
    /// of the record's head, with no tries again: the keeper asks at its
    /// next tick.
    async fn door_holds(
        &self,
        cluster: &Name,
        door: &Component,
        pack: &Pack,
        version: &str,
    ) -> Option<CheckRecord> {
        let checks = render::checks(cluster, door, pack).ok()?;
        let check = checks
            .iter()
            .find(|c| matches!(c.check, PlatformCheckKind::RoutesHeld { .. }))?;
        let PlatformCheckKind::RoutesHeld {
            namespace,
            service,
            port,
            path,
            loaded,
            clusters_only,
            ..
        } = &check.check
        else {
            return None;
        };
        Some(
            self.held(
                format!("{}/{}", door.name, check.id),
                namespace,
                service,
                *port,
                path,
                loaded,
                readouts(*clusters_only),
                "the routes of the record's head",
                version,
            )
            .await,
        )
    }

    async fn actor_templates(&self, atespace: &str) -> Result<Vec<String>, String> {
        self.probe.actor_templates(atespace).await
    }

    async fn driver_holds(
        &self,
        namespace: &str,
        config_map: &str,
        file: &str,
    ) -> Option<CheckRecord> {
        use CheckResult::{Failed, Passed, Unknown};
        let name = "session-driver/file".to_owned();
        let what = format!("ConfigMap {namespace}/{config_map}");
        let key = tenir_record::agent::file::DATA_KEY;
        match self.probe.config_value(namespace, config_map, key).await {
            Err(e) => return Some(record(name, Unknown, e)),
            Ok(None) => {
                return Some(record(name, Failed, format!("{what} has no {key} yet")));
            }
            Ok(Some(held)) if held != file => {
                return Some(record(
                    name,
                    Failed,
                    format!("{what} does not hold the file of the record's head yet"),
                ));
            }
            Ok(Some(_)) => {}
        }
        let driver = render::session_driver::NAME;
        let deployment = format!("Deployment {namespace}/{driver}");
        Some(
            match self
                .probe
                .workload(WorkloadKind::Deployment, namespace, driver)
                .await
            {
                Ok(Some(w)) if w.wanted > 0 && w.ready >= w.wanted => record(
                    name,
                    Passed,
                    format!(
                        "{what} holds the file of the record's head, and {deployment} has {} of {} ready",
                        w.ready, w.wanted
                    ),
                ),
                Ok(Some(w)) => record(
                    name,
                    Failed,
                    format!("{deployment}: {} of {} ready", w.ready, w.wanted),
                ),
                Ok(None) => record(name, Failed, format!("{deployment} does not exist")),
                Err(e) => record(name, Unknown, e),
            },
        )
    }

    async fn capacity(&self) -> Option<Room> {
        self.probe.capacity().await.ok()
    }

    /// Looks through the step's namespaces, which are those of the workloads
    /// and the Jobs its checks name, and beside a pod that fits on no node
    /// says the nodes' room.
    async fn held(
        &self,
        cluster: &Name,
        component: &Component,
        pack: &Pack,
        step: &Step,
    ) -> Option<StepWait> {
        let checks = render::checks(cluster, component, pack).ok()?;
        let mut namespaces: Vec<&str> = Vec::new();
        for check in checks.iter().filter(|c| step.checks.contains(&c.id)) {
            let namespace = match &check.check {
                PlatformCheckKind::Ready { namespace, .. }
                | PlatformCheckKind::JobComplete { namespace, .. } => namespace.as_str(),
                _ => continue,
            };
            if !namespaces.contains(&namespace) {
                namespaces.push(namespace);
            }
        }
        let mut best: Option<Waiting> = None;
        for namespace in namespaces {
            let Ok(seen) = self.probe.seen(namespace).await else {
                continue;
            };
            let found = waits::first(namespace, &seen, jiff::Timestamp::now(), |pulls| {
                self.judged(namespace, pulls)
            });
            if let Some(found) = found
                && best.as_ref().is_none_or(|b| found.before(b))
            {
                best = Some(found);
            }
        }
        let mut waiting = best?;
        if waiting.cause == Cause::Room
            && let Ok(room) = self.probe.capacity().await
        {
            waiting.what = format!("{}, and {}", waiting.what, room.free_words());
        }
        let choice = pack
            .requires
            .iter()
            .filter_map(|r| r.claims.as_ref())
            .map(|claims| {
                claims.claim(pack, |name| match component.parameters.get(name) {
                    Some(Parameter::Text(text)) => Some(text.clone()),
                    _ => None,
                })
            })
            .find(|claim| claim.from_parameters)
            .map(|claim| waits::SizeChoice {
                charter: format!("charter/{cluster}.yaml"),
                size: claim.size,
            });
        Some(StepWait::of(waiting, choice.as_ref()))
    }

    /// Only the session driver's pods, by its label, and only their
    /// containers that run `image`, Tenir's image as the driver is rendered
    /// with it: a task's pod in the same namespace runs its owner's image,
    /// and its pull is no business of the charter's pull Secret.
    async fn driver_pull_wait(&self, namespace: &str, secret: &str, image: &str) -> Option<String> {
        let selector = format!(
            "{}={}",
            render::session_driver::POD_LABEL,
            render::session_driver::NAME
        );
        let waits: Vec<PullWait> = self
            .probe
            .pull_waits(namespace, Some(&selector))
            .await
            .ok()?
            .into_iter()
            .filter(|w| w.image == image)
            .collect();
        let waits = self.judged(namespace, waits);
        (!waits.is_empty()).then(|| driver_pull_wait_words(namespace, secret, &waits))
    }

    async fn tried(
        &self,
        cluster: &Name,
        component: &Component,
        pack: &Pack,
        step: &Step,
    ) -> Vec<CheckRecord> {
        let checks = render::checks(cluster, component, pack).unwrap_or_default();
        let mut out = Vec::new();
        // A step that failed while a pod waits to pull Tenir's image names
        // the wait in its evidence.
        out.extend(self.pull_waiting(cluster, component, pack, step).await);
        for check in checks.iter().filter(|c| step.checks.contains(&c.id)) {
            if let PlatformCheckKind::JobComplete { namespace, name } = &check.check
                && let Ok(Some(state)) = self.probe.job(namespace, name).await
                && match &state {
                    JobState::Complete => false,
                    JobState::Failed { .. } => true,
                    JobState::Running { failed, .. } => *failed > 0,
                }
            {
                out.push(job_record(check.id.to_string(), namespace, name, &state));
            }
        }
        out
    }

    /// An Agent Substrate at the pack's release is adoptable, with the
    /// install's checks as evidence; one at another release, or an AX that
    /// the record does not hold, is foreign.
    async fn survey(&self, cluster: &Name, component: &Component, pack: &Pack) -> Found {
        let filled = render::checks(cluster, component, pack).unwrap_or_default();
        let ready = |id: &str| {
            filled
                .iter()
                .find_map(|c| match (&c.check, c.id.as_str() == id) {
                    (
                        PlatformCheckKind::Ready {
                            namespace, name, ..
                        },
                        true,
                    ) => Some((namespace.clone(), name.clone())),
                    _ => None,
                })
        };
        match pack.name.as_str() {
            "agent-substrate" => {
                let Some((namespace, name)) = ready("api-server") else {
                    return Found::Nothing;
                };
                let Ok(Some(found)) = self
                    .probe
                    .workload(WorkloadKind::Deployment, &namespace, &name)
                    .await
                else {
                    return Found::Nothing;
                };
                let release = found.images.iter().find_map(|image| {
                    let tag = image.split('@').next()?.rsplit_once(':')?.1;
                    image.contains("/ateapi:").then(|| tag.to_owned())
                });
                let pinned = pack.pin.version();
                match release {
                    Some(release) if release == pinned => {
                        let install = pack
                            .steps
                            .install
                            .iter()
                            .find(|s| s.id.as_str() == "install");
                        let mut evidence = Vec::new();
                        for id in install.map(|s| s.checks.as_slice()).unwrap_or_default() {
                            // What this platform does not ask (a check that waits
                            // for an agent) is no evidence of the adoption.
                            if let Some(check) = filled.iter().find(|c| &c.id == id)
                                && check.asked()
                                && !matches!(check.check, PlatformCheckKind::JobComplete { .. })
                            {
                                evidence.push(self.look(check).await);
                            }
                        }
                        Found::Adoptable { evidence }
                    }
                    Some(release) => Found::Foreign {
                        difference: format!(
                            "Agent Substrate {release} runs in {namespace}, and this release's pack pins {pinned}"
                        ),
                    },
                    None => Found::Foreign {
                        difference: format!(
                            "{namespace}/{name} runs {}, which is not Agent Substrate's API server image",
                            found.images.join(", ")
                        ),
                    },
                }
            }
            "ax" => {
                let Some((namespace, name)) = ready("server") else {
                    return Found::Nothing;
                };
                match self
                    .probe
                    .workload(WorkloadKind::Deployment, &namespace, &name)
                    .await
                {
                    Ok(Some(found)) => Found::Foreign {
                        difference: format!(
                            "an AX that Tenir did not build runs in {namespace}: {}",
                            found.images.join(", ")
                        ),
                    },
                    _ => Found::Nothing,
                }
            }
            // Its kinds are cluster-wide, so a cluster has room for one of
            // each, wherever its pods run. The survey comes before the
            // install's first step, so what is there is another's, or what
            // a removal or an install that was undone left.
            "cert-manager" => match self
                .kinds_there(&[
                    "certificaterequests.cert-manager.io",
                    "certificates.cert-manager.io",
                    "challenges.acme.cert-manager.io",
                    "clusterissuers.cert-manager.io",
                    "issuers.cert-manager.io",
                    "orders.acme.cert-manager.io",
                ])
                .await
            {
                Ok(there) if there.is_empty() => Found::Nothing,
                Ok(there) => Found::Foreign {
                    difference: format!(
                        "the cluster already has cert-manager's kinds {}, and Tenir installs no cert-manager over another. This release cannot use one that is there. If they are only what a removed cert-manager left, one of Tenir's included, delete them and this goes on: every certificate and issuer goes with them",
                        there.join(", ")
                    ),
                },
                Err(e) => Found::Foreign {
                    difference: format!(
                        "whether the cluster has a cert-manager could not be read: {e}"
                    ),
                },
            },
            "kserve" => self.kserve_there(component).await,
            _ => Found::Nothing,
        }
    }
}
