// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What an agent shares between its workload file, its scenarios and the
//! session settings that the session driver reads.
//!
//! An agent is an image that serves HTTP, run as one Agent Substrate actor
//! for each session or tenant. The workload file says how
//! ([`crate::workload::Serve`] and [`crate::workload::Keep`]). The renderer
//! turns that file and the agent's placement into [`SessionSettings`], which
//! it writes into the agent's ConfigMap under `apps/<team>/`, and the team's
//! session driver reads them:
//!
//! ```yaml
//! per: session
//! callers: [support/nightly-triage, "pod:support/helpdesk"]
//! resumeWithin: 5s
//! answerWithin: 2m
//! suspendAfter: 10m
//! sessions: { max: 200, expireAfter: 7d }
//! atOnce: 20
//! saveEvery: 1h
//! versions:
//!   - name: v7c1d09aa
//!     image: registry.example/agents/release-helper@sha256:4be1…
//!     ready: /healthz
//!     cpu: "1"
//!     memory: 2Gi
//!     files: [/data]
//! newSessions: v7c1d09aa
//! ```

// The modules are public, so that the renderer can build a template and the
// driver can name every part of one; the names that most callers need are
// re-exported here, the rest are reached through their module, as in
// `agent::template::Container`.
pub mod egress;
pub mod file;
pub mod template;

pub use egress::{
    ActorJwt, AllPorts, Effects, EgressRule, HostRule, JWT_SECONDS, Ports, ReplaceHeader,
};
pub use file::{AgentFile, DriverFile, DriverVersion, VersionTemplate};
pub use template::ActorTemplate;

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::name::Name;
use crate::parse::{Errors, FieldError, Validate};
use crate::values::{Duration, ImageRef, Quantity, WorkloadRef};
use crate::workload::Workload;

/// The longest a suspended session may take to answer again, in seconds.
/// A resume that takes longer than this is not offered to callers.
pub const RESUME_LIMIT_SECONDS: u64 = 8;

/// The longest one answer may take, in seconds: the router's own limit for
/// a request.
pub const ANSWER_LIMIT_SECONDS: u64 = 5 * 60;

/// The service a team's session driver answers in gRPC's health protocol
/// (`grpc.health.v1.Health/Check`) on its one port, and that the door asks
/// each replica about every second. A replica answers
/// `SERVING` for it only while it holds the team's lease and may act, and
/// stops [`DRIVER_SERVE_LEAD_MS`] before it stops acting; any other answer,
/// or none, keeps the door's questions away from it. The door's renderer and
/// the driver both read it here.
pub const DRIVER_HEALTH_SERVICE: &str = "tenir.session_driver.v1.Leader";

/// How long before it stops acting a replica of a team's session driver
/// stops answering `SERVING` for [`DRIVER_HEALTH_SERVICE`], in milliseconds:
/// one check interval and two timeouts of the door's health
/// check, the longest the door's health checker can go on taking a replica
/// as serving after it last worked out `SERVING`. The door can use the
/// replica for a little longer: the time Envoy takes to tell its workers,
/// and a question already on its way still arrives. A question that arrives
/// after the replica stopped acting is refused by the driver itself (503,
/// with `Retry-After`), so that tail costs a refused request at the edge of
/// a lost lease, never two replicas acting. The door's renderer holds its
/// settings to it, and the driver stops serving this long before its
/// lease's acting ends.
pub const DRIVER_SERVE_LEAD_MS: u64 = 2000;

/// The longest an agent's name may be, in characters, so that `<agent>-<hash>`
/// and `<agent>--<hash>`, a template's name and an actor's, stay within the 63
/// that a Kubernetes name allows.
pub const AGENT_NAME_MAX: usize = 40;

/// The end that no agent's name may have. AX names a task's templates
/// `<task>-<run id>-tmpl-<hash>` in the atespace a team's agents share, and
/// the session driver takes a template named `<agent>-<hash>` for an agent's:
/// an agent named `<task>-<run id>-tmpl` would own that task's template in the
/// driver's eyes, and the driver could delete it.
pub const TASK_TEMPLATE_END: &str = "-tmpl";

/// The longest a team's name may be, in characters, so that its namespace
/// `tenir-runs-<team>` stays within the 63 that a Kubernetes name allows.
/// A task's render and an agent's ConfigMap both hold to it.
pub const TEAM_NAME_MAX: usize = 52;

/// How many sessions of an agent may exist when its workload says nothing.
pub const SESSIONS_MAX_DEFAULT: u32 = 100;

/// How long an idle session is kept, with its files, when its workload says
/// nothing.
pub const EXPIRE_AFTER_DEFAULT: &str = "7d";

/// How long a session goes without a request before it is suspended, when
/// its workload says nothing.
pub const SUSPEND_AFTER_DEFAULT: &str = "10m";

/// How often a session that never goes idle is saved, when its workload says
/// nothing.
pub const SAVE_EVERY_DEFAULT: &str = "1h";

/// The directory that Tenir mounts Substrate's trust bundle in, which no
/// kept directory may cover.
const RESERVED_DIR: &str = "/run/ate";

/// Implements `Serialize`, a string `Deserialize` and a string schema for a
/// type with `parse(&str) -> Result<Self, String>` and `Display`.
macro_rules! string_type {
    ($t:ident, $pattern:expr, $description:expr) => {
        impl Serialize for $t {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.collect_str(self)
            }
        }

        impl<'de> Deserialize<'de> for $t {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                Self::parse(&String::deserialize(d)?).map_err(serde::de::Error::custom)
            }
        }

        impl JsonSchema for $t {
            fn schema_name() -> Cow<'static, str> {
                stringify!($t).into()
            }

            fn json_schema(_: &mut SchemaGenerator) -> Schema {
                json_schema!({
                    "type": "string",
                    "pattern": $pattern,
                    "description": $description,
                })
            }
        }
    };
}

/// What one actor serves.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Per {
    /// One actor for each caller and `Tenir-Session` value.
    #[default]
    Session,
    /// One actor for each tenant: the calling workload, or the tenant that a
    /// trusted caller names in `Tenir-Tenant`.
    Tenant,
}

impl fmt::Display for Per {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Per::Session => "session",
            Per::Tenant => "tenant",
        })
    }
}

/// Who may call a workload: a Tenir workload, as `team/name`, a pod, as
/// `pod:namespace/account`, the namespace and service account it runs as, or
/// every pod of a namespace, as `namespace:name`. An agent and a model know a
/// pod by its account, and a service knows it by its namespace alone, since
/// nothing stands in front of it that could read more.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Caller {
    /// A Tenir workload.
    Workload(WorkloadRef),
    /// A pod's service account.
    Pod { namespace: Name, account: String },
    /// Every pod of a namespace, whatever service account it runs as. Only a
    /// service has such callers.
    Namespace(Name),
}

impl Caller {
    pub fn parse(text: &str) -> Result<Self, String> {
        let not = || {
            format!(
                "{text:?} is not a caller: write team/name for a Tenir workload, pod:namespace/account for a pod's service account, or, for a service alone, namespace:name for every pod of a namespace"
            )
        };
        if let Some(namespace) = text.strip_prefix("namespace:") {
            return Name::new(namespace)
                .map(Caller::Namespace)
                .map_err(|e| e.to_string());
        }
        if let Some(pod) = text.strip_prefix("pod:") {
            let (namespace, account) = pod.split_once('/').ok_or_else(not)?;
            let namespace = Name::new(namespace).map_err(|e| e.to_string())?;
            if !is_account(account) {
                return Err(format!(
                    "{account:?} is not a service account name: lowercase letters, digits, '-' and '.', starting and ending with a letter or a digit, at most 253 characters"
                ));
            }
            return Ok(Caller::Pod {
                namespace,
                account: account.to_owned(),
            });
        }
        WorkloadRef::parse(text)
            .map(Caller::Workload)
            .map_err(|_| not())
    }

    /// The team of a Tenir workload, or `None` for a pod and a namespace.
    pub fn team(&self) -> Option<&Name> {
        match self {
            Caller::Workload(w) => Some(&w.team),
            Caller::Pod { .. } | Caller::Namespace(_) => None,
        }
    }
}

/// The service account that a team's scenario and `tenir call` Jobs run
/// under, in the team's runs namespace: the team's scenario account. The
/// session driver admits it on the candidate route of the team's agents and
/// nowhere else. A trial's Job runs as [`TRIAL_ACCOUNT`] instead. Its one
/// name is here.
pub const SCENARIO_ACCOUNT: &str = "tenir-scenario";

/// The service account that a declared agent's trial Job runs under, in the
/// team's runs namespace: the team's trial account. It holds no right in
/// Kubernetes. The session driver admits it on the candidate route of an
/// agent whose file names it among its callers, which only the file of a
/// draft version on trial does, and nowhere else: so the trial's Job reaches
/// the draft version on trial and no serving agent's version.
pub const TRIAL_ACCOUNT: &str = "tenir-trial";

/// The team's trial account as a caller: `pod:tenir-runs-<team>/tenir-trial`.
/// `None` for a team whose runs namespace would not be a name.
pub fn trial_caller(team: &Name) -> Option<Caller> {
    Some(Caller::Pod {
        namespace: Name::new(runs_namespace(team)).ok()?,
        account: TRIAL_ACCOUNT.to_owned(),
    })
}

/// The namespace of a team's runs, which holds its session driver and its
/// scenario account.
pub fn runs_namespace(team: &Name) -> String {
    format!("tenir-runs-{team}")
}

/// The team's scenario account as a caller: `pod:tenir-runs-<team>/tenir-scenario`.
/// `None` for a team whose runs namespace would not be a name.
pub fn scenario_caller(team: &Name) -> Option<Caller> {
    Some(Caller::Pod {
        namespace: Name::new(runs_namespace(team)).ok()?,
        account: SCENARIO_ACCOUNT.to_owned(),
    })
}

/// A service account's name, as Kubernetes takes it: a DNS subdomain of at
/// most 253 characters, whose dot-separated labels are lowercase letters,
/// digits and `-`, each starting and ending with a letter or a digit.
fn is_account(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 253
        && text.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && label.starts_with(|c: char| c.is_ascii_alphanumeric())
                && label.ends_with(|c: char| c.is_ascii_alphanumeric())
        })
}

impl fmt::Display for Caller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Caller::Workload(w) => write!(f, "{w}"),
            Caller::Pod { namespace, account } => write!(f, "pod:{namespace}/{account}"),
            Caller::Namespace(namespace) => write!(f, "namespace:{namespace}"),
        }
    }
}

string_type!(
    Caller,
    "^(pod:[a-z0-9]([-a-z0-9]*[a-z0-9])?/[a-z0-9]([-a-z0-9.]*[a-z0-9])?|namespace:[a-z0-9]([-a-z0-9]*[a-z0-9])?|[a-z0-9]([-a-z0-9]*[a-z0-9])?/[a-z0-9]([-a-z0-9]*[a-z0-9])?)$",
    "A caller: team/name for a Tenir workload. For an agent or a model, also pod:namespace/account for a pod's service account. For a service, also namespace:name for every pod of a namespace."
);

/// A directory that a session keeps across suspends, new versions and
/// upgrades, such as `/data`: absolute, of letters, digits, `.`, `_`, `-`
/// and `/`, with no `.` or `..` part. A trailing slash is dropped.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeptDir {
    text: String,
}

impl KeptDir {
    pub fn parse(text: &str) -> Result<Self, String> {
        let path = text.strip_suffix('/').unwrap_or(text);
        let part = |p: &str| {
            !p.is_empty()
                && p != "."
                && p != ".."
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        };
        let ok = path
            .strip_prefix('/')
            .is_some_and(|rest| rest.split('/').all(part));
        if !ok {
            return Err(format!(
                "{text:?} is not a directory to keep: give an absolute path of letters, digits, '.', '_', '-' and '/', with no '.' or '..' part, and not the root"
            ));
        }
        if covers(RESERVED_DIR, path) || covers(path, RESERVED_DIR) {
            return Err(format!(
                "{text:?} covers {RESERVED_DIR}, where Tenir mounts the trust bundle"
            ));
        }
        Ok(Self {
            text: path.to_owned(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether this directory is `other` or lies inside it, or the reverse.
    pub fn overlaps(&self, other: &KeptDir) -> bool {
        covers(&self.text, &other.text) || covers(&other.text, &self.text)
    }
}

/// Whether `inner` is `outer` or lies under it.
fn covers(outer: &str, inner: &str) -> bool {
    inner == outer
        || inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.starts_with('/'))
}

impl fmt::Display for KeptDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

string_type!(
    KeptDir,
    "^(/[A-Za-z0-9._-]+)+/?$",
    "An absolute directory that a session keeps, such as /data."
);

/// A path on the workload's HTTP server, such as `/healthz` or
/// `/v1/summaries?limit=5`: it starts with `/` and holds no space or control
/// character, no backslash, and no `.` or `..` segment, written plainly or
/// percent-encoded, nor an encoded `/` or `\`. A request to it goes under
/// an agent's route on the door, and such a segment would lead out of it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UrlPath {
    text: String,
}

impl UrlPath {
    pub fn parse(text: &str) -> Result<Self, String> {
        let ok = text.starts_with('/')
            && text.len() <= 2048
            && !text.starts_with("//")
            && text.bytes().all(|b| b.is_ascii_graphic() && b != b'#');
        let path = text.split_once('?').map_or(text, |(path, _)| path);
        let lower = path.to_ascii_lowercase();
        let leaves = path.contains('\\')
            || lower.contains("%2f")
            || lower.contains("%5c")
            || lower
                .split('/')
                .any(|segment| matches!(segment.replace("%2e", ".").as_str(), "." | ".."));
        if ok && leaves {
            return Err(format!(
                "{text:?} is not a path on the workload's server: a '.' or '..' segment, plain or percent-encoded, a backslash or an encoded '/' would lead out of the workload's route"
            ));
        }
        if ok {
            Ok(Self {
                text: text.to_owned(),
            })
        } else {
            Err(format!(
                "{text:?} is not a path on the workload's server: it starts with a single '/' and holds no space and no '#'"
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

impl fmt::Display for UrlPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

string_type!(
    UrlPath,
    "^/[!-~]*$",
    "A path on the workload's HTTP server, such as /healthz."
);

/// How many sessions of an agent exist and how long an idle one is kept,
/// with the spec's defaults filled in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionLimits {
    /// The most sessions that may exist, running or suspended.
    pub max: u32,
    /// How long a session that gets no request is kept before it is deleted
    /// with its files.
    pub expire_after: Duration,
}

/// One accepted image of an agent, which becomes one immutable actor
/// template: its name carries a hash of the content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionVersion {
    /// The version's name, which the template's name carries.
    pub name: Name,
    /// The image the template runs: staged in the charter's registry and
    /// pinned by digest.
    pub image: ImageRef,
    /// The path that answers 200 when the agent can take requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<UrlPath>,
    /// CPU limit of one running session.
    pub cpu: Quantity,
    /// Memory limit of one running session.
    pub memory: Quantity,
    /// The directories a session keeps. A session moves only to a version
    /// that keeps the same ones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<KeptDir>,
}

impl SessionVersion {
    /// The version that an accepted agent file describes, run from `image`.
    pub fn of(workload: &Workload, name: Name, image: ImageRef) -> Result<Self, String> {
        let allocation = workload
            .allocation
            .as_ref()
            .ok_or("the agent has no allocation")?;
        Ok(Self {
            name,
            image,
            ready: workload.serve.as_ref().and_then(|s| s.ready.clone()),
            cpu: allocation.cpu.clone(),
            memory: allocation.memory.clone(),
            files: workload
                .keep
                .as_ref()
                .map(|k| k.files.clone())
                .unwrap_or_default(),
        })
    }

    fn keeps(&self) -> BTreeSet<&KeptDir> {
        self.files.iter().collect()
    }
}

/// What the team's session driver reads about one agent. A field this type
/// does not know is ignored, so that a driver one release behind the renderer
/// still reads it; no file that people write holds this type.
/// The renderer writes it into the agent's ConfigMap; nothing else decides
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionSettings {
    /// One actor for each session, or for each tenant.
    pub per: Per,
    /// Who may call the agent.
    pub callers: Vec<Caller>,
    /// For `per: tenant`, the callers trusted to name the tenant.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tenants_from: Vec<Caller>,
    /// How soon a suspended session answers again.
    pub resume_within: Duration,
    /// How long one answer may take.
    pub answer_within: Duration,
    /// How long a session goes without a request in flight before it is
    /// suspended.
    pub suspend_after: Duration,
    pub sessions: SessionLimits,
    /// How many sessions may run at once.
    pub at_once: u32,
    /// How often a session that keeps files and never goes idle is saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_every: Option<Duration>,
    /// Every version that has sessions, or that new sessions may get.
    pub versions: Vec<SessionVersion>,
    /// The version that new sessions get.
    pub new_sessions: Name,
    /// A version marked "move everyone": each session moves to it at its
    /// next suspend. Every version keeps the same files then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub move_everyone: Option<Name>,
}

impl SessionSettings {
    /// The settings of an accepted agent, over its `versions`: the workload
    /// gives everything but the versions, with the defaults filled in. The
    /// workload's "move everyone" mark marks `new_sessions`.
    pub fn of(
        workload: &Workload,
        versions: Vec<SessionVersion>,
        new_sessions: Name,
    ) -> Result<Self, String> {
        let serve = workload.serve.as_ref().ok_or("the agent does not serve")?;
        let allocation = workload
            .allocation
            .as_ref()
            .ok_or("the agent has no allocation")?;
        let default = |text: &str| Duration::parse(text).expect("a default duration");
        let resume_within = serve
            .resume_within
            .clone()
            .ok_or("the agent has no resume time")?;
        let has_files = versions.iter().any(|v| !v.files.is_empty());
        let settings = Self {
            per: serve.per,
            callers: serve.callers.clone(),
            tenants_from: serve.tenants_from.clone(),
            resume_within,
            answer_within: serve
                .answer_within
                .clone()
                .unwrap_or_else(|| Duration::parse(&format!("{ANSWER_LIMIT_SECONDS}s")).unwrap()),
            suspend_after: serve
                .suspend_after
                .clone()
                .unwrap_or_else(|| default(SUSPEND_AFTER_DEFAULT)),
            sessions: serve.session_limits(),
            at_once: allocation.at_once,
            save_every: has_files.then(|| {
                workload
                    .keep
                    .as_ref()
                    .and_then(|k| k.save_every.clone())
                    .unwrap_or_else(|| default(SAVE_EVERY_DEFAULT))
            }),
            versions,
            move_everyone: serve.move_everyone.then(|| new_sessions.clone()),
            new_sessions,
        };
        let errors = settings.validate();
        match errors.first() {
            None => Ok(settings),
            Some(e) => Err(e.to_string()),
        }
    }

    pub fn version(&self, name: &Name) -> Option<&SessionVersion> {
        self.versions.iter().find(|v| &v.name == name)
    }
}

impl Validate for SessionSettings {
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Errors::default();
        if self.callers.is_empty() {
            errors.push("callers", "an agent with no callers cannot be called");
        }
        if self.resume_within.seconds() == 0 || self.resume_within.seconds() > RESUME_LIMIT_SECONDS
        {
            errors.push(
                "resumeWithin",
                format!("must be between 1s and {RESUME_LIMIT_SECONDS}s"),
            );
        }
        if self.answer_within.seconds() == 0 || self.answer_within.seconds() > ANSWER_LIMIT_SECONDS
        {
            errors.push("answerWithin", "must be between 1s and 5m");
        }
        if self.suspend_after.seconds() == 0 {
            errors.push("suspendAfter", "must be longer than zero");
        }
        if self.sessions.max == 0 {
            errors.push("sessions.max", "must be at least 1");
        }
        if self.sessions.expire_after.seconds() == 0 {
            errors.push("sessions.expireAfter", "must be longer than zero");
        }
        if self.at_once == 0 {
            errors.push("atOnce", "must be at least 1");
        }
        if self.per == Per::Session && !self.tenants_from.is_empty() {
            errors.push("tenantsFrom", "only an agent that serves per tenant has it");
        }
        if let Some(extra) = self.tenants_from.iter().find(|t| !self.callers.contains(t)) {
            errors.push("tenantsFrom", format!("{extra} is not among the callers"));
        }
        if self.versions.is_empty() {
            errors.push("versions", "at least one version must exist");
        }
        let mut seen = BTreeSet::new();
        for (i, v) in self.versions.iter().enumerate() {
            if !seen.insert(&v.name) {
                errors.push(
                    format!("versions[{i}].name"),
                    format!("{} appears more than once", v.name),
                );
            }
            if v.image.digest().is_none() {
                errors.push(
                    format!("versions[{i}].image"),
                    "must be pinned by digest: a template cannot name a tag",
                );
            }
        }
        if self.version(&self.new_sessions).is_none() {
            errors.push(
                "newSessions",
                format!("{} is not one of the versions", self.new_sessions),
            );
        }
        if let Some(mark) = &self.move_everyone {
            match self.version(mark) {
                None => errors.push("moveEveryone", format!("{mark} is not one of the versions")),
                Some(marked) => {
                    for v in &self.versions {
                        if v.keeps() != marked.keeps() {
                            errors.push(
                                "moveEveryone",
                                format!(
                                    "{mark} and {} keep other files, and a session moves only between versions that keep the same ones",
                                    v.name
                                ),
                            );
                        }
                    }
                }
            }
        }
        errors.into_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::from_yaml;

    #[test]
    fn the_team_s_scenario_account_is_a_pod_in_its_runs_namespace() {
        let team = Name::new("growth").unwrap();
        let caller = scenario_caller(&team).unwrap();
        assert_eq!(caller.to_string(), "pod:tenir-runs-growth/tenir-scenario");
        assert_eq!(Caller::parse(&caller.to_string()).unwrap(), caller);
        // The longest team name a runs namespace holds (TEAM_NAME_MAX).
        let longest = Name::new("t".repeat(TEAM_NAME_MAX)).unwrap();
        assert!(scenario_caller(&longest).is_some());
    }

    #[test]
    fn callers_are_workloads_or_pods() {
        let w = Caller::parse("support/nightly-triage").unwrap();
        assert_eq!(w.to_string(), "support/nightly-triage");
        assert_eq!(w.team().map(Name::as_str), Some("support"));
        let p = Caller::parse("pod:support/helpdesk.web").unwrap();
        assert_eq!(p.to_string(), "pod:support/helpdesk.web");
        assert!(p.team().is_none());
        for bad in [
            "support",
            "pod:support",
            "pod:Support/web",
            "pod:support/",
            "pod:support/-web",
            "pod:support/web-",
            "pod:support/a..b",
            "pod:support/.web",
            "pod:support/web.",
            "pod:support/a.-b",
            "pod:support/a-.b",
            "pod:support/Web",
            "a/b/c",
            "Support/x",
            "",
        ] {
            assert!(Caller::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn kept_directories_are_absolute_and_keep_clear_of_the_trust_bundle() {
        assert_eq!(KeptDir::parse("/data/").unwrap().as_str(), "/data");
        for bad in [
            "",
            "/",
            "data",
            "/data/../etc",
            "/data/./x",
            "/da ta",
            "/run/ate",
            "/run/ate/trust",
            "/run",
        ] {
            assert!(KeptDir::parse(bad).is_err(), "{bad}");
        }
        let (a, b) = (
            KeptDir::parse("/data").unwrap(),
            KeptDir::parse("/data/notes").unwrap(),
        );
        assert!(a.overlaps(&b) && b.overlaps(&a));
        assert!(!a.overlaps(&KeptDir::parse("/database").unwrap()));
    }

    #[test]
    fn paths_start_with_one_slash() {
        for ok in [
            "/",
            "/healthz",
            "/v1/summaries?limit=5",
            "/a..b/.well-known/x",
            "/x?next=../y",
        ] {
            assert!(UrlPath::parse(ok).is_ok(), "{ok}");
        }
        for bad in ["", "healthz", "//host/x", "/a b", "/a#b", "/é"] {
            assert!(UrlPath::parse(bad).is_err(), "{bad}");
        }
    }

    /// A path that would lead out of the agent's route on the door is no
    /// path on the agent's server, plain or percent-encoded.
    #[test]
    fn a_path_has_no_dot_segment_plain_or_encoded() {
        for bad in [
            "/..",
            "/../../growth/helper/_candidate/v1/x",
            "/a/./b",
            "/a/.",
            "/%2e%2e/x",
            "/%2E%2e/x",
            "/.%2e/x",
            "/%2e/x",
            "/a\\..\\b",
            "/a%2f..%2fb",
            "/a%5cb",
        ] {
            let why = UrlPath::parse(bad).unwrap_err();
            assert!(
                why.contains("lead out of the workload's route"),
                "{bad}: {why}"
            );
        }
    }

    fn settings(extra: &str) -> Result<SessionSettings, Vec<FieldError>> {
        let hex = "4be1".repeat(16);
        let text = format!(
            "per: session\ncallers: [support/nightly-triage]\nresumeWithin: 5s\nanswerWithin: 2m\n\
             suspendAfter: 10m\nsessions: {{ max: 200, expireAfter: 7d }}\natOnce: 20\n\
             versions:\n  - {{ name: v1, image: \"registry.example/a@sha256:{hex}\", cpu: \"1\", memory: 2Gi, files: [/data] }}\n\
             newSessions: v1\n{extra}"
        );
        from_yaml(&text)
    }

    #[test]
    fn settings_read_and_name_what_is_wrong() {
        let ok = settings("").unwrap();
        assert_eq!(ok.per, Per::Session);
        assert_eq!(ok.version(&ok.new_sessions).unwrap().files.len(), 1);
        let bad = |extra: &str, field: &str| {
            let errors = settings(extra).unwrap_err();
            assert!(
                errors.iter().any(|e| e.field == field),
                "{extra}: {errors:?}"
            );
        };
        bad("moveEveryone: v2\n", "moveEveryone");
        bad("tenantsFrom: [support/nightly-triage]\n", "tenantsFrom");
    }

    #[test]
    fn a_move_everyone_mark_needs_the_same_files_in_every_version() {
        let hex = "4be1".repeat(16);
        let other = format!(
            "  - {{ name: v2, image: \"registry.example/a@sha256:{hex}\", cpu: \"1\", memory: 2Gi, files: [/cache] }}\n"
        );
        let text = |files: &str, mark: &str| {
            format!(
                "per: tenant\ncallers: [support/nightly-triage]\nresumeWithin: 5s\nanswerWithin: 2m\n\
                 suspendAfter: 10m\nsessions: {{ max: 200, expireAfter: 7d }}\natOnce: 20\n\
                 versions:\n  - {{ name: v1, image: \"registry.example/a@sha256:{hex}\", cpu: \"1\", memory: 2Gi, files: [/data] }}\n{files}\
                 newSessions: v1\n{mark}"
            )
        };
        assert!(from_yaml::<SessionSettings>(&text(&other, "")).is_ok());
        let errors = from_yaml::<SessionSettings>(&text(&other, "moveEveryone: v1\n")).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.field == "moveEveryone" && e.message.contains("keep other files")),
            "{errors:?}"
        );
        let same = other.replace("/cache", "/data");
        assert!(from_yaml::<SessionSettings>(&text(&same, "moveEveryone: v1\n")).is_ok());
    }
}
