// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A service on the platform: which versions of it run, and which one its
//! callers reach. It is an entry of `services` in the platform file.
//!
//! ```yaml
//! services:
//!   - workload: shop/checkout
//!     callers: [shop/cart, "namespace:web"]
//!     atOnce: 6
//!     checkEvery: 10m               # left out when the file has none
//!     scaling: fixed                # left out where the cluster scales
//!     versions:
//!       - id: 4f6dbd4b
//!         image: ghcr.io/acme/shop/checkout@sha256:9f2c…
//!         port: 8080
//!         ready: /healthz
//!         settings: { LOG_LEVEL: info }
//!         credentials: [{ name: shop-stripe, env: STRIPE_KEY, key: token }]
//!         hosts: [api.stripe.com]
//!         architectures: [amd64]    # left out when every node can run it
//!         cpu: 500m
//!         memory: 512Mi
//!         promise:                  # what its rounds are judged by
//!           answerWithin: 300ms
//!           pass: 4 of 5            # left out for a draft
//!           scenarios:
//!             browse:
//!               request: { method: GET, path: /items }
//!               check: { answer: { status: 200 } }
//!         atLeast: 2
//!         atMost: 6
//!         phase: serving            # proving, raised, serving, held or leaving
//!         anyway: true              # left out unless the team said to use it although it failed
//!         restart: 1                # left out until Tenir restarts the copies
//!         stopped: true             # left out while the version may run
//!     placedAt: 2026-12-26T14:00:00Z
//! ```
//!
//! A service that was retired stays for one change more, with
//! `leaving: true` and no version, so that its network policies outlive the
//! copies that end their last answers.
//!
//! A version is what a copy runs by. Its `id` is computed from that
//! ([`ServiceVersion::computed_id`]), so the same settings always have the
//! same id, and a change of any of them is another version, which runs beside
//! the one that serves until it is proven.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::agent::{ANSWER_LIMIT_SECONDS, Caller, UrlPath};
use crate::name::Name;
use crate::parse::Errors;
use crate::scenario::{Check, During, Request, Scenario, answer_valid, content_type_problem};
use crate::values::{
    AnswerTime, Duration, Host, ImageRef, Quantity, Timestamp, WorkloadRef, is_environment_name,
    is_secret_key,
};
use crate::workload::{PassRule, callers_once};

/// The most characters in a service's name. The cluster runs each version
/// under the name and the version's id, and the checks under names made from
/// it, inside Kubernetes's 63, and the 52 of a CronJob.
pub const NAME_MAX: usize = 40;

/// The most characters in the name of a team that has services: its
/// namespace is `tenir-services-<team>`, inside Kubernetes's 63.
pub const TEAM_NAME_MAX: usize = 48;

/// The end that no service's name may have: the address of a version that is
/// being proven is the service's name with this after it.
pub const CANDIDATE_END: &str = "-candidate";

/// The port that an image listens on when its workload says nothing.
pub const PORT_DEFAULT: u32 = 8080;

/// The ports that an image may listen on: those below need a right that no
/// copy has.
const PORTS: std::ops::RangeInclusive<u32> = 1024..=65535;

/// The variable that tells an image its port.
pub const PORT_VARIABLE: &str = "PORT";

/// How often the checks of a version that serves run when its workload says
/// nothing.
pub const CHECK_EVERY_DEFAULT: &str = "10m";

/// The most rounds that a service's pass rule looks back over.
pub const ROUNDS_MAX: u32 = 20;

/// How long one request of the checks may take beyond the answer it waits for,
/// to be sent and judged, in thousandths of a second.
pub const BESIDE_THE_ANSWER_MS: u64 = 1_000;

/// The longest that all rounds of a version's proof may take together, two
/// hours, as for an agent's proof.
pub const PROOF_SECONDS_MAX: u64 = 2 * 60 * 60;

/// The most scenarios of a service. What a check says of each of them has to
/// fit into the 4,096 bytes that Kubernetes keeps of what a pod said last.
pub const SCENARIOS_MAX: usize = 20;

/// The most that all scenarios of a service may take together as text, 100
/// KiB. One object holds them on the cluster, and Argo CD cannot apply a much
/// larger one, which would hold up the changes of every service.
pub const SCENARIOS_BYTES_MAX: usize = 100 * 1_024;

/// The most versions of one service at once.
pub const VERSIONS_MAX: usize = 2;

/// How often a schedule can say that a check runs, in minutes, with the same
/// time between any two: the parts of an hour and of a day that leave no rest.
const EVEN_MINUTES: [u64; 19] = [
    1, 2, 3, 4, 5, 6, 10, 12, 15, 20, 30, 60, 120, 180, 240, 360, 480, 720, 1440,
];

/// The fewest copies that Tenir runs of a service that may have `at_once`: two,
/// so that one can be replaced while the other answers, or the one it may have.
pub fn floor(at_once: u32) -> u32 {
    at_once.min(2)
}

/// What is wrong with the name of a service.
pub fn name_problems(name: &Name) -> Vec<String> {
    let mut problems = Vec::new();
    let text = name.as_str();
    if text.len() > NAME_MAX {
        problems.push(format!(
            "is {} characters: a service's name has at most {NAME_MAX}, so write a shorter one",
            text.len()
        ));
    }
    if text.starts_with(|c: char| c.is_ascii_digit()) {
        problems.push(format!(
            "{name} starts with a digit: a service's name starts with a letter, since it is part of its address"
        ));
    }
    if text.ends_with(CANDIDATE_END) {
        problems.push(format!(
            "{name} ends in {CANDIDATE_END}, as the address of a new version does while it is tried: write another end"
        ));
    }
    problems
}

/// What is wrong with the name of a team that has a service.
pub fn team_problem(team: &Name) -> Option<String> {
    let length = team.as_str().len();
    (length > TEAM_NAME_MAX).then(|| {
        format!("is {length} characters: the name of a team with services has at most {TEAM_NAME_MAX}, so that its namespace tenir-services-<team> stays within Kubernetes's 63")
    })
}

/// What is wrong with the port that an image listens on.
pub(crate) fn port_problem(port: u32) -> Option<String> {
    (!PORTS.contains(&port)).then(|| {
        format!(
            "is {port}, and an image listens on a port from {} to {}, since its copies have no right to a lower one: write such a port. Callers use port 80 whatever it is",
            PORTS.start(),
            PORTS.end()
        )
    })
}

/// What is wrong with how long an answer may take.
pub(crate) fn answer_problem(answer: &AnswerTime) -> Option<String> {
    if answer.millis() == 0 {
        return Some("must be longer than zero: write one such as 300ms or 2s".to_owned());
    }
    (answer.millis() > ANSWER_LIMIT_SECONDS * 1_000)
        .then(|| format!("is {answer}, and an answer takes 5m at the longest: write 5m or less"))
}

/// What is wrong with how often the checks run, with the nearest that a
/// schedule can say.
pub(crate) fn check_every_problem(every: &Duration) -> Option<String> {
    let seconds = every.seconds();
    if EVEN_MINUTES.iter().any(|m| m * 60 == seconds) {
        return None;
    }
    let shorter = EVEN_MINUTES.iter().rev().find(|m| *m * 60 < seconds);
    let longer = EVEN_MINUTES.iter().find(|m| *m * 60 > seconds);
    let nearest: Vec<String> = [shorter, longer]
        .into_iter()
        .flatten()
        .map(|m| written(*m))
        .collect();
    Some(format!(
        "a check cannot run every {every} evenly: write {}",
        nearest.join(" or ")
    ))
}

/// The longest that so many requests of the checks may take, one after
/// another, in thousandths of a second: each may take as long as an answer
/// may, and [`BESIDE_THE_ANSWER_MS`].
pub fn longest_millis(requests: u64, answer_millis: u64) -> u64 {
    answer_millis
        .saturating_add(BESIDE_THE_ANSWER_MS)
        .saturating_mul(requests)
}

/// Why the proof of a version may take too long, if it may: every one of the
/// `scenarios` runs in it, one after another, for as many rounds as the pass
/// rule looks back over.
pub fn proof_problem(scenarios: usize, answer: &AnswerTime, pass: &PassRule) -> Option<String> {
    let scenarios = u64::try_from(scenarios).unwrap_or(u64::MAX);
    let round = longest_millis(scenarios, answer.millis());
    let whole = round.saturating_mul(u64::from(pass.runs));
    let most = PROOF_SECONDS_MAX * 1_000;
    if whole <= most {
        return None;
    }
    let sends = match scenarios {
        1 => "its scenario".to_owned(),
        n => format!("its {n} scenarios, one after another,"),
    };
    // One round of the most scenarios there may be always fits.
    let fewer = match most / round {
        0 | 1 => "one round".to_owned(),
        rounds => format!("{rounds} rounds or fewer"),
    };
    Some(format!(
        "the proof of a version runs {sends} {} times and may take {}, since each may take serve.answerWithin and a second, and it has {} at most: write a pass rule of {fewer}, make serve.answerWithin shorter, or take a scenario out",
        pass.runs,
        long_words(whole.div_ceil(1_000)),
        long_words(PROOF_SECONDS_MAX),
    ))
}

/// What is wrong with how large the scenarios of a service are together: what
/// each sends and how its answer is judged, as JSON.
pub fn scenarios_size_problem(scenarios: &BTreeMap<Name, PlacedScenario>) -> Option<String> {
    let size = |scenario: &PlacedScenario| {
        serde_json::to_string(scenario).map_or(usize::MAX, |text| text.len())
    };
    let sizes = scenarios.iter().map(|(name, s)| (size(s), name));
    let whole = sizes
        .clone()
        .fold(0_usize, |sum, (size, _)| sum.saturating_add(size));
    let (_, largest) = sizes.max()?;
    (whole > SCENARIOS_BYTES_MAX).then(|| {
        format!(
            "its scenarios are {} KiB together, and those of a service may have {} KiB at most, which is what the cluster takes: make the bodies that they send shorter, first that of {largest}, or take a scenario out",
            whole.div_ceil(1_024),
            SCENARIOS_BYTES_MAX / 1_024
        )
    })
}

/// What is wrong with how many scenarios a service has.
pub(crate) fn scenarios_problem(scenarios: usize) -> Option<String> {
    (scenarios > SCENARIOS_MAX).then(|| {
        format!(
            "it has {scenarios} scenarios, and a service has at most {SCENARIOS_MAX}: keep those that say most about whether its callers are served, and take the others out"
        )
    })
}

/// Why a round of the checks may not be over when the next one starts, if it
/// may not: `scenarios`, those that run on the cadence, go one after another.
pub(crate) fn cadence_problem(
    scenarios: usize,
    answer: &AnswerTime,
    every: &Duration,
) -> Option<String> {
    let millis = longest_millis(
        u64::try_from(scenarios).unwrap_or(u64::MAX),
        answer.millis(),
    );
    if millis <= every.seconds().saturating_mul(1_000) {
        return None;
    }
    let seconds = millis.div_ceil(1_000);
    let longer = EVEN_MINUTES
        .iter()
        .find(|m| *m * 60 >= seconds)
        .map(|m| format!("write checkEvery: {}, ", written(*m)))
        .unwrap_or_default();
    let run = if scenarios == 1 {
        "the scenario that runs".to_owned()
    } else {
        format!("the {scenarios} scenarios that run, one after another,")
    };
    Some(format!(
        "{run} every {every} may take {}, since each may take serve.answerWithin and a second: {longer}make serve.answerWithin shorter, or keep a scenario to the proofs with during: proof",
        long_words(seconds)
    ))
}

/// So many seconds as a file writes them: `15m3s`.
fn long_words(seconds: u64) -> String {
    let parts = [
        (seconds / 3_600, "h"),
        (seconds % 3_600 / 60, "m"),
        (seconds % 60, "s"),
    ];
    let said = parts.iter().filter(|(count, _)| *count > 0);
    said.map(|(count, unit)| format!("{count}{unit}")).collect()
}

/// So many minutes as a file writes them, for one of [`EVEN_MINUTES`].
fn written(minutes: u64) -> String {
    if minutes.is_multiple_of(60) {
        format!("{}h", minutes / 60)
    } else {
        format!("{minutes}m")
    }
}

/// What is wrong with the pass rule of a service, which looks back over the
/// last rounds of its checks.
pub(crate) fn pass_problem(pass: &PassRule) -> Option<String> {
    (pass.runs > ROUNDS_MAX).then(|| {
        format!(
            "is {pass}, and a service is kept by its last {ROUNDS_MAX} rounds at most: write a rule such as 4 of 5, or {} of {ROUNDS_MAX}",
            pass.required_of(ROUNDS_MAX)
        )
    })
}

/// What is wrong with the name of a variable that a service's file sets.
pub(crate) fn setting_problem(name: &str) -> Option<&'static str> {
    if name == PORT_VARIABLE {
        return Some("Tenir sets PORT from serve.port: take it out, and write the port there");
    }
    (!is_environment_name(name)).then_some(
        "an environment variable's name is letters, digits and _, and does not start with a digit: write such a name",
    )
}

/// What is wrong with a list of callers of a service. A namespace of Tenir's
/// own is no caller: a service that calls is listed by its name, which is how
/// the charter allows it, and nothing else that runs there can call one.
pub(crate) fn check_callers(errors: &mut Errors, field: &str, callers: &[Caller]) {
    callers_once(errors, field, callers);
    for (i, caller) in callers.iter().enumerate() {
        let why = match caller {
            Caller::Pod { namespace, .. } | Caller::Namespace(namespace)
                if namespace.as_str().starts_with("tenir-") =>
            {
                let of = |start: &str| namespace.as_str().starts_with(start);
                let instead = if of("tenir-services-") {
                    "write the service that calls instead, as team/name"
                } else if of("tenir-runs-") {
                    "a task and an agent run there, and calling a service from them is not built, so take it out"
                } else {
                    "nothing there calls a service, so take it out"
                };
                format!("{namespace} is a namespace of Tenir's own: {instead}")
            }
            Caller::Pod { namespace, .. } => format!(
                "a service is called by every pod of a namespace and not by one account of it: write namespace:{namespace}"
            ),
            Caller::Workload(_) | Caller::Namespace(_) => continue,
        };
        errors.push(format!("{field}[{i}]"), why);
    }
}

/// A service on the platform: who may call it and how many copies it may have,
/// as its accepted file says, and the versions that run. The size of a copy,
/// the hosts it may call and what it is judged by are each version's own, so
/// that a second one brings its own while the first keeps what it has. They
/// follow the file too, in the version whose id the file still has: none of
/// them makes another version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PlacedService {
    pub workload: WorkloadRef,
    /// Who may call it, as it was accepted.
    pub callers: Vec<Caller>,
    /// The most copies at once, as it was accepted.
    pub at_once: u32,
    /// How often the scenarios run against the version that serves, as it was
    /// accepted. Left out when the file has none, and then 10 minutes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_every: Option<Duration>,
    /// `fixed` where nothing on the cluster scales the copies. Left out where
    /// the cluster does. Tenir writes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scaling: Option<Scaling>,
    /// The versions that run, in the order they came: one, or two while a
    /// second is on its way in, or while one is held or leaves.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<ServiceVersion>,
    /// Whether the service was retired and its copies are gone: it has no
    /// version, and only its network policies are left, for the copies that
    /// end their last answers. Left out until then. Tenir writes it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub leaving: bool,
    /// When Tenir placed it.
    pub placed_at: Timestamp,
}

/// How the number of copies of a service is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Scaling {
    /// It stays as Tenir set it: the cluster does not measure what the copies
    /// use.
    Fixed,
}

/// What the rounds of a version are judged by: what the file said when the
/// version came, or says since, if the file still asks for this version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ServicePromise {
    /// How long one answer may take.
    pub answer_within: AnswerTime,
    /// How many of the last rounds of each scenario must pass. Left out when
    /// the file has none, as a draft's may.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass: Option<PassRule>,
    /// What each scenario sends and how its answer is judged.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub scenarios: BTreeMap<Name, PlacedScenario>,
}

/// A scenario of a service on the platform: all of its file that a round is
/// judged by. Its goal stays in the file, since nothing on the cluster reads
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlacedScenario {
    /// `proof` when it runs only in the proof of a version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub during: Option<During>,
    pub request: Request,
    /// The check on the answer: `answer`.
    pub check: Check,
}

impl PlacedScenario {
    /// What is placed of `scenario`, or `None` when it is no service's: it has
    /// no single request with a check.
    pub fn of(scenario: &Scenario) -> Option<Self> {
        Some(Self {
            during: scenario.during,
            request: scenario.request.clone()?,
            check: scenario.check.clone()?,
        })
    }
}

/// One way of running a service: everything that a copy runs by, what it is
/// judged by, how large it is, and how many there are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ServiceVersion {
    /// Eight characters computed from what a copy runs by: `image`, `port`,
    /// `ready`, `settings` and `credentials`. Tenir writes it.
    pub id: String,
    /// The image, pinned by digest, as it was accepted.
    pub image: ImageRef,
    /// The port the image listens on.
    pub port: u32,
    /// The path that answers 200 when a copy can take requests.
    pub ready: UrlPath,
    /// The environment variables that the file sets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, String>,
    /// The credentials that a copy gets, as the charter gave them when the
    /// version came.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<ServiceCredential>,
    /// The hosts it may call, as they were accepted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<Host>,
    /// The architectures of the nodes that its copies run on, such as
    /// `amd64`. Left out when the image has one for every node of the
    /// cluster. Tenir writes it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub architectures: Vec<String>,
    /// The CPU of one copy.
    pub cpu: Quantity,
    /// The memory of one copy.
    pub memory: Quantity,
    /// What its rounds are judged by.
    pub promise: ServicePromise,
    /// The fewest copies that run.
    pub at_least: u32,
    /// The most copies that run, at most the service's `atOnce`.
    pub at_most: u32,
    /// Where the version is in its life.
    pub phase: ServicePhase,
    /// Whether the team said to use the version although it failed its
    /// scenarios. Left out otherwise.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub anyway: bool,
    /// How many times Tenir restarted the copies. Left out until it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart: Option<u32>,
    /// Whether Tenir took the copies down, so that a version that cannot run
    /// holds nothing while its team is asked what to do. Left out while the
    /// version may run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
}

/// A credential that a copy of a service reads from its environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceCredential {
    /// The credential's name in the charter, which is the name of its Secret.
    pub name: Name,
    /// The variable that holds it.
    pub env: String,
    /// The Secret's key that holds the value.
    pub key: String,
}

/// Where a version of a service is in its life. A first version goes from
/// `proving` to `serving`. A second one goes from `proving` to `raised` to
/// `serving`, and the change that lets it serve makes the other `held`. When
/// Tenir goes back, the one that is held serves again, and the other is
/// `leaving`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum ServicePhase {
    /// Only the checks may call it, at an address of its own.
    Proving,
    /// It is proven and lets the callers in, and the service's address does
    /// not lead to it yet.
    Raised,
    /// The service's address leads to it.
    Serving,
    /// It served before, and keeps its copies so that Tenir can go back to it
    /// at once. The service's address does not lead to it, and the calls that
    /// it has already go on.
    Held,
    /// Tenir went back from it. No address leads to it, and Tenir's next
    /// change of the service takes it away.
    Leaving,
}

impl ServicePhase {
    /// The word that the file holds.
    pub fn as_str(self) -> &'static str {
        match self {
            ServicePhase::Proving => "proving",
            ServicePhase::Raised => "raised",
            ServicePhase::Serving => "serving",
            ServicePhase::Held => "held",
            ServicePhase::Leaving => "leaving",
        }
    }
}

impl PlacedService {
    /// What is wrong with the entry, each under `field`.
    pub(crate) fn validate(&self, errors: &mut Errors, field: &str) {
        for why in name_problems(&self.workload.name) {
            errors.push(
                format!("{field}.workload"),
                format!("the service's name {why}"),
            );
        }
        if let Some(why) = team_problem(&self.workload.team) {
            errors.push(
                format!("{field}.workload"),
                format!("the team's name {why}"),
            );
        }
        if let Some(why) = self.check_every.as_ref().and_then(check_every_problem) {
            errors.push(format!("{field}.checkEvery"), why);
        }
        if self.at_once == 0 {
            errors.push(format!("{field}.atOnce"), "must be at least 1");
        }
        if self.callers.is_empty() && !self.leaving {
            errors.push(
                format!("{field}.callers"),
                "must have at least one caller: a service that nobody may call is not placed",
            );
        }
        check_callers(errors, &format!("{field}.callers"), &self.callers);
        if let Some(why) = self.together_problem() {
            errors.push(format!("{field}.versions"), why);
        }
        for (i, version) in self.versions.iter().enumerate() {
            let field = format!("{field}.versions[{i}]");
            if self.versions[..i].iter().any(|v| v.id == version.id) {
                errors.push(
                    format!("{field}.id"),
                    format!(
                        "{} is there twice: two versions differ in what a copy runs by",
                        version.id
                    ),
                );
            }
            version.validate(errors, &field, self.at_once);
        }
    }

    /// Why the versions cannot stand together, by how many there are and by
    /// their phases.
    fn together_problem(&self) -> Option<String> {
        use ServicePhase::{Proving, Serving};
        let phases: Vec<ServicePhase> = self.versions.iter().map(|v| v.phase).collect();
        match phases.as_slice() {
            [] if self.leaving => None,
            [] => Some(
                "must have the version that runs: a service with none is leaving, or leaves the list"
                    .to_owned(),
            ),
            _ if self.leaving => Some(
                "must be left out while the service is leaving: its copies are gone by then"
                    .to_owned(),
            ),
            [Proving | Serving] => None,
            [alone] => Some(format!(
                "has one version, and it is {}: a version is that only beside the one that serves",
                alone.as_str()
            )),
            [Serving, other] | [other, Serving] if *other != Serving => None,
            [one, other] => Some(format!(
                "has one version that is {} and one that is {}: of two, exactly one is serving",
                one.as_str(),
                other.as_str()
            )),
            more => Some(format!(
                "has {} versions: at most {VERSIONS_MAX} stand at once, so one goes before another comes",
                more.len()
            )),
        }
    }
}

/// `text` on one line, so that no text of a team's reads as two lines of what
/// is hashed.
fn one_line(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\n', "\\n")
}

/// The first 8 hex digits of the SHA-256 of `lines`, each ended by a line
/// break.
fn digest_of(lines: &[String]) -> String {
    let mut hash = Sha256::new();
    for line in lines {
        hash.update(format!("{line}\n"));
    }
    hash.finalize()[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl ServicePromise {
    /// The digest of the promise: the first 8 hex digits of the SHA-256 of
    /// one `field=value` line for each thing it says, each ended by a line
    /// break: `answerWithin` in thousandths of a second, `pass`, and for each
    /// scenario, in the order of their names, `scenarios.<name>.` with
    /// `during`, `method`, `path`, `contentType`, `body`, `status` and
    /// `matches`, the expression for the answer's body. What is left out has
    /// no line, and a text is on one line as in [`ServiceVersion::computed_id`].
    ///
    /// This is the one place that computes it. The checks on the cluster
    /// carry it, and a round counts only for the promise that it names, so a
    /// change here would have every service proven again.
    pub fn digest(&self) -> String {
        let mut lines = vec![format!("answerWithin={}", self.answer_within.millis())];
        lines.extend(self.pass.map(|pass| format!("pass={pass}")));
        for (name, scenario) in &self.scenarios {
            let PlacedScenario {
                during,
                request:
                    Request {
                        method,
                        path,
                        body,
                        content_type,
                    },
                check,
            } = scenario;
            let answer = match check {
                Check::Answer(answer) => Some(answer),
                Check::ExitCode(_) | Check::Output(_) | Check::Command(_) | Check::Task(_) => None,
            };
            let said = [
                ("during", during.map(|During::Proof| "proof".to_owned())),
                ("method", Some(method.as_str().to_owned())),
                ("path", Some(path.to_string())),
                ("contentType", content_type.clone()),
                ("body", body.clone()),
                ("status", answer.map(|a| a.status.to_string())),
                ("matches", answer.and_then(|a| a.body.clone())),
            ];
            for (field, value) in said {
                if let Some(value) = value {
                    lines.push(format!("scenarios.{name}.{field}={}", one_line(&value)));
                }
            }
        }
        digest_of(&lines)
    }

    /// What is wrong with the promise, each under `field`.
    fn validate(&self, errors: &mut Errors, field: &str) {
        if let Some(why) = answer_problem(&self.answer_within) {
            errors.push(format!("{field}.answerWithin"), why);
        }
        match &self.pass {
            Some(pass) => {
                if let Some(why) = pass_problem(pass) {
                    errors.push(format!("{field}.pass"), why);
                }
            }
            None if !self.scenarios.is_empty() => errors.push(
                format!("{field}.pass"),
                "must be there with scenarios, such as 4 of 5",
            ),
            None => {}
        }
        if let Some(why) = scenarios_problem(self.scenarios.len()) {
            errors.push(format!("{field}.scenarios"), why);
        }
        for (name, scenario) in &self.scenarios {
            if let Some(why) = content_type_problem(&scenario.request) {
                errors.push(format!("{field}.scenarios.{name}.request.contentType"), why);
            }
            answer_valid(
                errors,
                &format!("{field}.scenarios.{name}.check"),
                &scenario.check,
            );
        }
    }
}

impl ServiceVersion {
    /// The id of what a copy runs by: the first 8 hex digits of the SHA-256
    /// of one `field=value` line for each, each ended by a line break:
    /// `image`, `port`, `ready`, then each setting as `settings.<NAME>` and
    /// each credential as `credentials.<name>=<env>/<key>`, both in the order
    /// of their names. A line break inside a setting is written as `\n` and a
    /// backslash as `\\`, so that no setting reads as two. The hosts, the
    /// architectures, the size, the promise, the bounds and the phase are no
    /// part of it: they change while the version stays.
    ///
    /// This is the one place that computes it. The names of what runs in the
    /// cluster hold it, so a change here would start every service again.
    pub fn computed_id(&self) -> String {
        let mut lines = vec![
            format!("image={}", self.image),
            format!("port={}", self.port),
            format!("ready={}", self.ready),
        ];
        for (name, value) in &self.settings {
            lines.push(format!("settings.{name}={}", one_line(value)));
        }
        let mut credentials: Vec<&ServiceCredential> = self.credentials.iter().collect();
        credentials.sort_by_key(|c| (&c.name, &c.env, &c.key));
        for ServiceCredential { name, env, key } in credentials {
            let (env, key) = (one_line(env), one_line(key));
            lines.push(format!("credentials.{name}={env}/{key}"));
        }
        digest_of(&lines)
    }

    fn validate(&self, errors: &mut Errors, field: &str, at_once: u32) {
        let id = self.computed_id();
        if self.id != id {
            errors.push(
                format!("{field}.id"),
                format!("{:?} is not the id of what this version runs by, which is {id}: a change of it is another version", self.id),
            );
        }
        if self.image.digest().is_none() {
            errors.push(format!("{field}.image"), "must be pinned by digest");
        }
        if let Some(why) = port_problem(self.port) {
            errors.push(format!("{field}.port"), why);
        }
        for name in self.settings.keys() {
            if let Some(why) = setting_problem(name) {
                errors.push(format!("{field}.settings.{name}"), why);
            }
        }
        // Two values for one variable: the copy would read either.
        let mut variables: BTreeSet<&str> = self.settings.keys().map(String::as_str).collect();
        variables.insert(PORT_VARIABLE);
        for (i, credential) in self.credentials.iter().enumerate() {
            if !is_environment_name(&credential.env) {
                errors.push(
                    format!("{field}.credentials[{i}].env"),
                    "must be an environment variable such as STRIPE_KEY",
                );
            }
            if !is_secret_key(&credential.key) {
                errors.push(
                    format!("{field}.credentials[{i}].key"),
                    "must be a Secret key, such as token",
                );
            }
            if !variables.insert(&credential.env) {
                errors.push(
                    format!("{field}.credentials[{i}].env"),
                    format!(
                        "{} is set already: each variable has one value",
                        credential.env
                    ),
                );
            }
        }
        for (i, host) in self.hosts.iter().enumerate() {
            if self.hosts[..i].contains(host) {
                errors.push(
                    format!("{field}.hosts[{i}]"),
                    format!("{host} appears more than once"),
                );
            }
        }
        for (i, architecture) in self.architectures.iter().enumerate() {
            let one = !architecture.is_empty()
                && architecture
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
            if !one || self.architectures[..i].contains(architecture) {
                errors.push(
                    format!("{field}.architectures[{i}]"),
                    format!("{architecture:?} is not a node's architecture, such as amd64 or arm64, named once"),
                );
            }
        }
        self.promise.validate(errors, &format!("{field}.promise"));
        for (key, amount) in [("cpu", &self.cpu), ("memory", &self.memory)] {
            if amount.millis() == 0 {
                errors.push(format!("{field}.{key}"), "must be more than zero");
            }
        }
        if self.at_least == 0 {
            errors.push(format!("{field}.atLeast"), "must be at least 1");
        }
        if self.at_most < self.at_least {
            errors.push(
                format!("{field}.atMost"),
                format!("is less than atLeast, which is {}", self.at_least),
            );
        }
        if self.at_most > at_once {
            errors.push(
                format!("{field}.atMost"),
                format!("is more than the service's atOnce, which is {at_once}"),
            );
        }
        if self.restart == Some(0) {
            errors.push(
                format!("{field}.restart"),
                "must be at least 1: leave it out until the copies are restarted",
            );
        }
    }
}
