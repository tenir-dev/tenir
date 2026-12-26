// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the gate asks of a service: of its accepted file, of a charter that
//! changes under it, and of its entry in `services` of the platform file.
//!
//! **The entry is the acceptance.** A version comes exactly as the accepted
//! file and the charter have it ([`version_asked`]). What changes later without
//! making another version follows the file: the callers, `atOnce` and
//! `checkEvery` of the service, and the size, the hosts and the promise of the
//! version that the file still asks for. What a change leaves alone is not held
//! to the file, which may ask for something newer by then.
//!
//! **A version moves one way.** It comes as `proving`, and only the checks call
//! it. The first one goes on to `serving`, and one that is brought in beside it
//! to `raised` and then to `serving`, which makes the one before it `held`.
//! Each of these is a change that does nothing else but move the bounds of the
//! copies.
//!
//! **No caller reaches a version without its proof**, recorded in the change
//! that lets the callers in. A draft has no scenario, so it has no proof to
//! wait for.
//!
//! **A team's workloads share its CPU and memory.** A service counts for as
//! many copies as its file allows, or for as many as the bounds of its versions
//! do, when that is more.
//!
//! **A service leaves in two changes.** Its copies and its addresses go first,
//! and its network policies in the change after that, so that a copy which ends
//! its last answers still has its ways out.
//!
//! **Asked once.** A caller or a host that the accepted file on the main branch
//! names already was approved when it came.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use tenir_record::agent::Caller;
use tenir_record::changelog::{ChangelogEntry, CheckResult, Outcome, StepResult};
use tenir_record::charter::{Charter, WorkloadType};
use tenir_record::scenario::Check;
use tenir_record::service::{
    PORT_VARIABLE, PlacedScenario, PlacedService, ServiceCredential, ServicePhase, ServicePromise,
    ServiceVersion, floor, proof_problem, scenarios_size_problem,
};
use tenir_record::snapshot::{RecordError, Snapshot, WorkloadDir};
use tenir_record::values::{Host, Quantity, WorkloadRef};
use tenir_record::workload::{Completeness, Workload};
use tenir_record::{Id, Name, Platform};

use crate::change::{Change, changed_fields};

/// The credentials that a copy of a service gets: those of its team whose host
/// the service may call, with the variable and the key that the charter gives
/// each. `Err` says, for the team, why a copy could not get one of them.
pub fn credentials_given(
    charter: &Charter,
    team: &Name,
    hosts: &[Host],
) -> Result<Vec<ServiceCredential>, String> {
    let (given, faults) = given(charter, team, hosts);
    match faults.first() {
        Some(fault) => Err(fault.for_the_team(charter)),
        None => Ok(given),
    }
}

/// The version that an accepted file asks for, as it comes to the platform:
/// `proving`, with the fewest copies that Tenir runs and the most that the file
/// allows. `Err` says what the file or the charter lacks.
pub fn version_asked(
    charter: &Charter,
    w: &WorkloadRef,
    dir: &WorkloadDir,
) -> Result<ServiceVersion, String> {
    let accepted = &dir.workload;
    let parts = accepted.service.as_ref().and_then(|service| {
        let serve = &service.serve;
        Some((
            service,
            accepted.image.clone()?,
            accepted.allocation.as_ref()?,
            serve.ready.clone()?,
            serve.answer_within.clone()?,
        ))
    });
    let missing = accepted.missing(dir.scenarios.len());
    let (Some((service, image, allocation, ready, answer_within)), true) =
        (parts, missing.is_empty())
    else {
        return Err(format!(
            "{w} is not accepted as a service: it lacks {}",
            missing.join(", ")
        ));
    };
    let scenarios = dir
        .scenarios
        .iter()
        .map(|(name, scenario)| {
            let placed = PlacedScenario::of(scenario)
                .ok_or_else(|| format!("scenario {name} of {w} sends no request with a check"))?;
            Ok((name.clone(), placed))
        })
        .collect::<Result<_, String>>()?;
    let mut version = ServiceVersion {
        id: String::new(),
        image,
        port: service.serve.port(),
        ready,
        settings: service.settings.clone(),
        credentials: credentials_given(charter, &w.team, &accepted.reach.hosts)?,
        hosts: accepted.reach.hosts.clone(),
        architectures: Vec::new(),
        cpu: allocation.cpu.clone(),
        memory: allocation.memory.clone(),
        promise: ServicePromise {
            answer_within,
            pass: accepted.pass,
            scenarios,
        },
        at_least: floor(allocation.at_once),
        at_most: allocation.at_once,
        phase: ServicePhase::Proving,
        anyway: false,
        restart: None,
        stopped: false,
    };
    version.id = version.computed_id();
    Ok(version)
}

/// The start of the ids of a version's proofs in the changelog, which the
/// number of the proof ends.
pub fn proof_stem(w: &WorkloadRef, id: &str) -> String {
    format!("prove-{}-{}-{id}-", w.team, w.name)
}

/// The name of the check by which each step of a proof says what promise it was
/// run against. A proof has a step for each scenario, named after it.
pub fn promise_check(promise: &ServicePromise) -> String {
    format!("promise-{}", promise.digest())
}

/// Why a copy could not get the credential of a host it calls.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum CredentialFault {
    NoVariable { name: Name, host: String },
    Port { name: Name },
    Twice { one: Name, other: Name, env: String },
}

impl CredentialFault {
    fn for_the_team(&self, charter: &Charter) -> String {
        let file = format!("charter/{}.yaml", charter.cluster);
        match self {
            CredentialFault::NoVariable { name, host } => format!(
                "reach.hosts names {host}, and the charter's credential {name} for that host names no variable that a copy could read it from: ask ops to write one as env under credentials.{name} in {file}"
            ),
            CredentialFault::Port { name } => format!(
                "the charter's credential {name}, for a host under reach.hosts, comes as {PORT_VARIABLE}, which Tenir sets from serve.port: ask ops to give it another variable, as env under credentials.{name} in {file}"
            ),
            CredentialFault::Twice { one, other, env } => format!(
                "the charter's credentials {one} and {other}, both for hosts under reach.hosts, come as the one variable {env}: ask ops to give one of them another, as env under credentials.{other} in {file}"
            ),
        }
    }

    fn for_ops(&self) -> String {
        match self {
            CredentialFault::NoVariable { name, host } => format!(
                "credentials.{name} would have no env, and a copy reads the credential for {host} from that variable"
            ),
            CredentialFault::Port { name } => format!(
                "credentials.{name} would come as {PORT_VARIABLE}, which Tenir sets for every service"
            ),
            CredentialFault::Twice { one, other, env } => format!(
                "credentials.{one} and credentials.{other} would both come as {env}, and a variable has one value"
            ),
        }
    }
}

fn given(
    charter: &Charter,
    team: &Name,
    hosts: &[Host],
) -> (Vec<ServiceCredential>, Vec<CredentialFault>) {
    let (mut given, mut faults) = (Vec::<ServiceCredential>::new(), Vec::new());
    for (name, credential) in of_team(charter, team) {
        if !hosts.contains(&credential.host) {
            continue;
        }
        let name = name.clone();
        let Some(env) = credential.env.clone() else {
            let host = credential.host.to_string();
            faults.push(CredentialFault::NoVariable { name, host });
            continue;
        };
        if env == PORT_VARIABLE {
            faults.push(CredentialFault::Port { name });
            continue;
        }
        if let Some(one) = given.iter().find(|g| g.env == env) {
            faults.push(CredentialFault::Twice {
                one: one.name.clone(),
                other: name,
                env,
            });
            continue;
        }
        given.push(ServiceCredential {
            name,
            env,
            key: credential.key.clone(),
        });
    }
    (given, faults)
}

/// The credentials that the charter gives the team, in the order of their
/// names.
fn of_team<'a>(
    charter: &'a Charter,
    team: &Name,
) -> BTreeMap<&'a Name, &'a tenir_record::charter::Credential> {
    let names = charter.reach.get(team).map(|r| r.credentials.as_slice());
    names
        .unwrap_or_default()
        .iter()
        .filter_map(|name| Some((name, charter.credentials.get(name)?)))
        .collect()
}

/// A setting of the service that a credential of its team comes as: the
/// variable, the credential's name and its host.
fn settings_taken<'a>(
    charter: &'a Charter,
    team: &Name,
    workload: &'a Workload,
) -> Vec<(&'a str, &'a Name, &'a Host)> {
    let settings = workload.service.as_ref().map(|s| &s.settings);
    of_team(charter, team)
        .into_iter()
        .filter_map(|(name, credential)| {
            let env = credential.env.as_deref()?;
            settings?
                .contains_key(env)
                .then_some((env, name, &credential.host))
        })
        .collect()
}

/// `a task`, `an agent`.
fn one(kind: WorkloadType) -> &'static str {
    match kind {
        WorkloadType::Task => "a task",
        WorkloadType::Agent => "an agent",
        WorkloadType::Model => "a model",
        WorkloadType::Service => "a service",
    }
}

/// What is wrong with a workload's file that no one's approval mends, as far
/// as a service has to do with it: a service's own file, and any other's that
/// lists a service as a caller or takes a service's name. `resize` is whether
/// the change touches the size of a copy alone.
pub(crate) fn misplaced(
    charter: &Charter,
    base: &Snapshot,
    head: &Snapshot,
    w: &WorkloadRef,
    dir: &WorkloadDir,
    resize: bool,
) -> Option<String> {
    let workload = &dir.workload;
    if let Some(why) = placed_as_another(base.platforms.get(&charter.cluster), w, workload) {
        return Some(why);
    }
    let is = |w: &WorkloadRef| head.workloads.get(w).map(|dir| dir.workload.workload_type);
    // What the size of a copy has nothing to do with waits for the file's next
    // change of its own: a caller may have become another type since, or a later
    // release of Tenir may know more secrets.
    if resize {
        return None;
    }
    let Some(service) = &workload.service else {
        return crate::evaluate::callers_of(workload)
            .iter()
            .filter_map(|caller| match caller {
                Caller::Workload(r) => (is(r) == Some(WorkloadType::Service)).then_some(r),
                Caller::Pod { .. } | Caller::Namespace(_) => None,
            })
            .map(|r| {
                format!(
                    "serve.callers lists {r}, which is a service, and calling {} from a service is not built: take it out of serve.callers",
                    one(workload.workload_type)
                )
            })
            .next();
    };
    // First, since it is in the history of the repository already.
    if let Some(why) = refused_by_the_filter(dir) {
        return Some(why);
    }
    for caller in &service.serve.callers {
        // One that the record does not hold may come later.
        if let Caller::Workload(r) = caller
            && let Some(kind) = is(r).filter(|kind| *kind != WorkloadType::Service)
        {
            let of = one(kind);
            return Some(format!(
                "serve.callers lists {r}, which is {of}, and calling a service from {of} is not built: take it out of serve.callers"
            ));
        }
    }
    if let Some((env, name, host)) = settings_taken(charter, &w.team, workload).first() {
        return Some(format!(
            "settings has {env}, the variable that {}'s credential {name} comes as: take {env} out of settings, and a copy gets the credential when reach.hosts names {host}",
            w.team
        ));
    }
    if let Err(why) = credentials_given(charter, &w.team, &workload.reach.hosts) {
        return Some(why);
    }
    let sent = dir.scenarios.iter();
    let sent = sent.filter_map(|(name, s)| Some((name.clone(), PlacedScenario::of(s)?)));
    if let Some(why) = scenarios_size_problem(&sent.collect()) {
        return Some(why);
    }
    let serve = &service.serve;
    let (answer, pass) = (serve.answer_within.as_ref()?, workload.pass.as_ref()?);
    proof_problem(dir.scenarios.len(), answer, pass)
}

/// Why a file cannot be of its type, if the platform still runs the workload
/// of that name as another, and one of the two is a service. A trial's entry
/// serves nobody and goes by itself.
fn placed_as_another(
    platform: Option<&Platform>,
    w: &WorkloadRef,
    workload: &Workload,
) -> Option<String> {
    let platform = platform?;
    let placed = if platform.services.iter().any(|s| s.workload == *w) {
        WorkloadType::Service
    } else if platform.workloads.iter().any(|p| p.workload == *w) {
        WorkloadType::Task
    } else if platform
        .agents
        .iter()
        .any(|a| a.workload == *w && a.trial.is_none())
    {
        WorkloadType::Agent
    } else if platform.models.iter().any(|m| m.workload() == *w) {
        WorkloadType::Model
    } else {
        return None;
    };
    let asked = workload.workload_type;
    if asked == placed || ![asked, placed].contains(&WorkloadType::Service) {
        return None;
    }
    let (was, new) = (one(placed), one(asked));
    Some(format!(
        "{w} is on {} as {was}, and {was} cannot become {new}: give the new one another name, or have {} retire {w} first and declare it again once Tenir has taken it off",
        platform.cluster, w.team
    ))
}

/// The sentence for what the filter finds in the file of a service or in what
/// its scenarios send. It names the variable and the rule, and never the value.
fn refused_by_the_filter(dir: &WorkloadDir) -> Option<String> {
    let rule = |text: &str| {
        let found = tenir_secrets::filter(text).findings;
        found.into_iter().next().map(|finding| finding.rule)
    };
    let service = dir.workload.service.as_ref()?;
    for (name, value) in &service.settings {
        if let Some(rule) = rule(&format!("{name}={value}")) {
            return Some(format!(
                "settings.{name} looks like a secret (the rule {rule}). Ask ops for a credential instead, and replace this one: it is in the pull request's history now"
            ));
        }
    }
    let ready = service.serve.ready.as_ref().map(|path| path.as_str());
    if let Some(rule) = ready.and_then(rule) {
        return Some(format!(
            "serve.ready looks like it holds a secret (the rule {rule}). Write a path that needs none, and replace the secret: it is in the pull request's history now"
        ));
    }
    dir.scenarios.iter().find_map(|(name, scenario)| {
        let request = scenario.request.as_ref()?;
        let body = request.body.as_deref().unwrap_or_default();
        let answer = match &scenario.check {
            Some(Check::Answer(answer)) => answer.body.as_deref().unwrap_or_default(),
            _ => "",
        };
        let mut parts = Vec::new();
        // The rules look for a name right before its value, which the quotes
        // of JSON may be between. First, since it says which member it is.
        if let Ok(json) = serde_json::from_str::<Value>(body) {
            members(&json, "", &mut |name, value| {
                parts.push((
                    format!("the member {name} of request.body"),
                    format!("{name}={value}"),
                ));
            });
        }
        for (part, text) in [
            ("request.path", request.path.as_str()),
            ("request.body", body),
            ("check.answer.body", answer),
        ] {
            parts.push((part.to_owned(), text.to_owned()));
        }
        parts.into_iter().find_map(|(part, text)| {
            let rule = rule(&text)?;
            Some(format!(
                "{part} in scenario {name} looks like it holds a secret (the rule {rule}). Write a made-up value instead, and replace the secret: it is in the pull request's history now"
            ))
        })
    })
}

/// Each text and number in `json`, at any depth, with the name of the member
/// that holds it: for one in a list, the list's.
fn members(json: &Value, name: &str, tell: &mut impl FnMut(&str, &str)) {
    match json {
        Value::Object(object) => {
            for (name, value) in object {
                members(value, name, tell);
            }
        }
        Value::Array(items) => {
            for item in items {
                members(item, name, tell);
            }
        }
        Value::String(text) if !name.is_empty() => tell(name, text),
        Value::Number(number) if !name.is_empty() => tell(name, &number.to_string()),
        Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => {}
    }
}

/// What a service that is not complete lacks, as its team writes it: the words
/// that end the sentence about what is missing.
pub(crate) fn how_to_complete(w: &WorkloadRef, dir: &WorkloadDir) -> Option<String> {
    let workload = &dir.workload;
    let serve = &workload.service.as_ref()?.serve;
    let mut lines = Vec::new();
    if workload.image.as_ref().is_none_or(|i| i.digest().is_none()) {
        lines.push("`image: <registry>/<name>@sha256:<digest>`".to_owned());
    }
    let asked = [
        (serve.ready.is_none(), "ready: /healthz"),
        // A form to fill in, and no caller that may not exist.
        (
            serve.callers.is_empty(),
            "callers: [\"namespace:<namespace>\"]",
        ),
        (serve.answer_within.is_none(), "answerWithin: 500ms"),
    ];
    let asked: Vec<&str> = asked
        .into_iter()
        .filter_map(|(lacks, line)| lacks.then_some(line))
        .collect();
    if !asked.is_empty() {
        lines.push(format!("`serve: {{ {} }}`", asked.join(", ")));
    }
    if workload.allocation.is_none() {
        lines.push("`allocation: { cpu: 250m, memory: 256Mi, atOnce: 4 }`".to_owned());
    }
    if workload.pass.is_none() && !dir.scenarios.is_empty() {
        lines.push("`pass: 4 of 5`".to_owned());
    }
    Some(format!(
        ". Write it in workloads/{w}/workload.yaml, such as {}",
        listed(&lines)
    ))
}

/// CPU and memory, in thousandths.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Amount {
    pub cpu: u128,
    pub memory: u128,
}

impl Amount {
    fn of(cpu: &Quantity, memory: &Quantity, copies: u32) -> Self {
        Self {
            cpu: cpu.millis().saturating_mul(u128::from(copies)),
            memory: memory.millis().saturating_mul(u128::from(copies)),
        }
    }

    fn and(self, other: Self) -> Self {
        Self {
            cpu: self.cpu.saturating_add(other.cpu),
            memory: self.memory.saturating_add(other.memory),
        }
    }

    fn at_least(self, other: Self) -> Self {
        Self {
            cpu: self.cpu.max(other.cpu),
            memory: self.memory.max(other.memory),
        }
    }

    fn beyond(self, other: Self) -> Self {
        Self {
            cpu: self.cpu.saturating_sub(other.cpu),
            memory: self.memory.saturating_sub(other.memory),
        }
    }

    fn fits(self, other: Self) -> bool {
        self.cpu <= other.cpu && self.memory <= other.memory
    }
}

impl std::fmt::Display for Amount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mib = self.memory / 1_000 / (1 << 20);
        write!(f, "{}m CPU and {mib}Mi", self.cpu)
    }
}

/// What an accepted file may use at once. A model has none of its own.
fn by_file(workload: &Workload) -> Amount {
    workload
        .allocation
        .as_ref()
        .map_or_else(Amount::default, |a| {
            Amount::of(&a.cpu, &a.memory, a.at_once)
        })
}

/// What the bounds of a placed service's versions allow together.
fn by_bounds(service: &PlacedService) -> Amount {
    service
        .versions
        .iter()
        .map(|v| Amount::of(&v.cpu, &v.memory, v.at_most))
        .fold(Amount::default(), Amount::and)
}

/// The accepted files of a team.
fn accepted_of<'a>(
    record: &'a Snapshot,
    team: &'a Name,
) -> impl Iterator<Item = (&'a WorkloadRef, &'a Workload)> {
    record
        .workloads
        .iter()
        .filter(move |(w, dir)| w.team == *team && is_accepted(dir))
        .map(|(w, dir)| (w, &dir.workload))
}

fn is_accepted(dir: &WorkloadDir) -> bool {
    dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared
}

/// What the gate knows beside a workload's own file when it holds that file to
/// the charter.
pub(crate) struct Known<'a> {
    /// The accepted file of the same service on the main branch: ops were asked
    /// about what it names when that came.
    accepted: Option<&'a Workload>,
    /// What the team's other services may use beyond what their files say, by
    /// the bounds of their versions.
    pub beside: Amount,
}

impl<'a> Known<'a> {
    pub fn of(charter: &Charter, base: &'a Snapshot, head: &Snapshot, w: &WorkloadRef) -> Self {
        let accepted = base
            .workloads
            .get(w)
            .filter(|dir| dir.workload.service.is_some() && is_accepted(dir))
            // What ops approved for a service, they did not for another type.
            .filter(|_| {
                let now = head.workloads.get(w);
                now.is_some_and(|dir| dir.workload.service.is_some())
            });
        let beside = placed(head, &charter.cluster)
            .iter()
            .filter(|s| s.workload.team == w.team && s.workload != *w)
            .map(|s| {
                let file = head.workloads.get(&s.workload).filter(|d| is_accepted(d));
                let file = file.map_or_else(Amount::default, |d| by_file(&d.workload));
                by_bounds(s).beyond(file)
            })
            .fold(Amount::default(), Amount::and);
        Self {
            accepted: accepted.map(|dir| &dir.workload),
            beside,
        }
    }

    /// Whether a service that the main branch accepts names the host already.
    pub fn has_host(&self, host: &Host) -> bool {
        self.accepted.is_some_and(|w| w.reach.hosts.contains(host))
    }

    /// The same of a caller.
    pub fn has_caller(&self, caller: &Caller) -> bool {
        let service = self.accepted.and_then(|w| w.service.as_ref());
        service.is_some_and(|s| s.serve.callers.contains(caller))
    }
}

/// The services that the record places on `cluster`.
fn placed<'a>(record: &'a Snapshot, cluster: &Name) -> &'a [PlacedService] {
    record
        .platforms
        .get(cluster)
        .map_or(&[], |p| p.services.as_slice())
}

fn find<'a>(services: &'a [PlacedService], w: &WorkloadRef) -> Option<&'a PlacedService> {
    services.iter().find(|s| s.workload == *w)
}

/// The accepted file of a service, or nothing for one that is only declared or
/// is no service.
fn accepted_service<'a>(record: &'a Snapshot, w: &WorkloadRef) -> Option<&'a WorkloadDir> {
    let dir = record.workloads.get(w)?;
    (dir.workload.service.is_some() && is_accepted(dir)).then_some(dir)
}

/// The service whose entry in `platform.yaml` a change is about, if it is one's.
pub(crate) fn changed_entry<'a>(
    base: &Snapshot,
    head: &Snapshot,
    change: &'a Change,
) -> Option<&'a WorkloadRef> {
    match change {
        Change::ServiceRaised { workload, .. }
        | Change::ServiceServes { workload, .. }
        | Change::ServiceVersionEnded { workload, .. }
        | Change::ServiceNoted { workload, .. } => Some(workload),
        Change::WorkloadPlaced {
            cluster, workload, ..
        }
        | Change::WorkloadReplaced {
            cluster, workload, ..
        }
        | Change::WorkloadUnplaced { cluster, workload } => [base, head]
            .into_iter()
            .any(|record| find(placed(record, cluster), workload).is_some())
            .then_some(workload),
        _ => None,
    }
}

/// Every difference in the services of a platform.
pub(crate) fn changes(
    cluster: &Name,
    base: Option<&Platform>,
    head: Option<&Platform>,
) -> Vec<Change> {
    let services = |p: Option<&Platform>| -> BTreeMap<WorkloadRef, PlacedService> {
        p.into_iter()
            .flat_map(|p| &p.services)
            .map(|s| (s.workload.clone(), s.clone()))
            .collect()
    };
    let (before, after) = (services(base), services(head));
    let all: BTreeSet<&WorkloadRef> = before.keys().chain(after.keys()).collect();
    all.into_iter()
        .filter_map(|w| {
            let (cluster, workload) = (cluster.clone(), w.clone());
            // The team's namespace stays until the last policy in it goes.
            let new_team = !before.keys().any(|other| other.team == w.team);
            let place = |new_team| Change::WorkloadPlaced {
                cluster: cluster.clone(),
                workload: workload.clone(),
                new_team,
            };
            Some(match (before.get(w), after.get(w)) {
                (None, Some(_)) => place(new_team),
                (Some(was), None) if was.leaving => Change::ServiceNoted {
                    cluster,
                    workload,
                    fields: vec!["leaving".to_owned()],
                },
                (Some(_), None) => Change::WorkloadUnplaced { cluster, workload },
                (Some(was), Some(entry)) if was == entry => return None,
                (Some(was), Some(entry)) => match (was.leaving, entry.leaving) {
                    (true, false) => place(false),
                    (false, true) => Change::WorkloadUnplaced { cluster, workload },
                    _ => match own_note(was, entry) {
                        Some(note) => note.into_change(cluster, workload),
                        None => Change::WorkloadReplaced {
                            cluster,
                            workload,
                            fields: fields(was, entry),
                        },
                    },
                },
                (None, None) => return None,
            })
        })
        .collect()
}

/// A change of an entry that is Tenir's alone to make, and asks nobody: what it
/// moves came to the platform with the charter's approval.
enum Note {
    Raised(String),
    Serves(String),
    Ended(String),
    Other(Vec<String>),
}

impl Note {
    fn into_change(self, cluster: Name, workload: WorkloadRef) -> Change {
        match self {
            Note::Raised(version) => Change::ServiceRaised {
                cluster,
                workload,
                version,
            },
            Note::Serves(version) => Change::ServiceServes {
                cluster,
                workload,
                version,
            },
            Note::Ended(version) => Change::ServiceVersionEnded {
                cluster,
                workload,
                version,
            },
            Note::Other(fields) => Change::ServiceNoted {
                cluster,
                workload,
                fields,
            },
        }
    }
}

/// `version` without what Tenir notes by itself, so that two that differ in
/// nothing else are the same.
fn without_notes(version: &ServiceVersion) -> ServiceVersion {
    // Each field is named, so that one that is added later does not build
    // before someone says here who may change it.
    let ServiceVersion {
        id,
        image,
        port,
        ready,
        settings,
        credentials,
        hosts,
        architectures,
        cpu,
        memory,
        promise,
        at_least: _,
        at_most: _,
        phase: _,
        anyway: _,
        restart: _,
        stopped: _,
    } = version.clone();
    ServiceVersion {
        id,
        image,
        port,
        ready,
        settings,
        credentials,
        hosts,
        architectures,
        cpu,
        memory,
        promise,
        at_least: 1,
        at_most: 1,
        phase: ServicePhase::Proving,
        anyway: false,
        restart: None,
        stopped: false,
    }
}

/// The note that the change from `was` to `entry` is, if it is one and nothing
/// else: the versions that stay are as they were but for their phase, their
/// bounds and Tenir's marks on them, and none comes.
fn own_note(was: &PlacedService, entry: &PlacedService) -> Option<Note> {
    let PlacedService {
        workload,
        callers,
        at_once,
        check_every,
        scaling: _,
        versions: _,
        leaving,
        placed_at,
    } = entry;
    let same = *workload == was.workload
        && *callers == was.callers
        && *at_once == was.at_once
        && *check_every == was.check_every
        && *leaving == was.leaving
        && *placed_at == was.placed_at;
    let had = |v: &ServiceVersion| {
        let mut before = was.versions.iter();
        before.find(|b| without_notes(b) == without_notes(v))
    };
    if !same || entry.versions.iter().any(|v| had(v).is_none()) {
        return None;
    }
    let became = |phase: ServicePhase| {
        let mut now = entry.versions.iter().filter(|v| v.phase == phase);
        now.find(|v| had(v).is_some_and(|b| b.phase != phase))
            .map(|v| v.id.clone())
    };
    let gone = || {
        let mut before = was.versions.iter();
        before
            .find(|b| entry.versions.iter().all(|v| v.id != b.id))
            .map(|b| b.id.clone())
    };
    Some(if let Some(id) = became(ServicePhase::Serving) {
        Note::Serves(id)
    } else if let Some(id) = became(ServicePhase::Raised) {
        Note::Raised(id)
    } else if let Some(id) = gone() {
        Note::Ended(id)
    } else {
        Note::Other(fields(was, entry))
    })
}

/// The fields in which two entries of a service differ: those of a version by
/// their own names, and `version <id>` for one that comes or goes.
fn fields(was: &PlacedService, entry: &PlacedService) -> Vec<String> {
    let mut fields: BTreeSet<String> = changed_fields(was, entry, &[])
        .into_iter()
        .filter(|f| f != "versions")
        .collect();
    for v in &entry.versions {
        match was.versions.iter().find(|b| b.id == v.id) {
            Some(b) => fields.extend(changed_fields(b, v, &[])),
            None => drop(fields.insert(format!("version {}", v.id))),
        }
    }
    for b in &was.versions {
        if entry.versions.iter().all(|v| v.id != b.id) {
            fields.insert(format!("version {}", b.id));
        }
    }
    if fields.is_empty() {
        // The same versions, in another order.
        fields.insert("versions".to_owned());
    }
    fields.into_iter().collect()
}

/// What the entries of `services` in the head may not be, against the base.
pub(crate) fn placements(base: &Snapshot, head: &Snapshot) -> Vec<RecordError> {
    let mut errors = Vec::new();
    let mut wrong = |cluster: &Name, i: usize, message: String| {
        errors.push(RecordError {
            path: format!("platform/{cluster}/platform.yaml"),
            field: format!("services[{i}]"),
            message,
        });
    };
    for (cluster, platform) in &head.platforms {
        // The charter of the base, as for every rule of the gate.
        let charter = base.charters.get(cluster);
        for (i, entry) in platform.services.iter().enumerate() {
            let was = find(placed(base, cluster), &entry.workload);
            if was == Some(entry) {
                continue;
            }
            for why in entry_faults(base, head, cluster, charter, was, entry) {
                wrong(cluster, i, why);
            }
        }
    }
    for cluster in base.platforms.keys() {
        for (i, was) in placed(base, cluster).iter().enumerate() {
            let w = &was.workload;
            if find(placed(head, cluster), w).is_some() || was.leaving {
                continue;
            }
            wrong(
                cluster,
                i,
                match accepted_service(head, w) {
                    Some(_) => still_accepted(w),
                    None => format!(
                        "takes {w} off in one change, and its copies would lose their ways out while they end their last answers: the change writes leaving: true and takes its versions out, and the next one takes the entry away"
                    ),
                },
            );
        }
    }
    errors
}

fn still_accepted(w: &WorkloadRef) -> String {
    format!(
        "takes {w} off, and the record still accepts it: its team retires it first, by removing workloads/{w}/, and then Tenir takes it off"
    )
}

/// What is wrong with the entry of a service that changed, or that is new.
fn entry_faults(
    base: &Snapshot,
    head: &Snapshot,
    cluster: &Name,
    charter: Option<&Charter>,
    was: Option<&PlacedService>,
    entry: &PlacedService,
) -> Vec<String> {
    let w = &entry.workload;
    if entry.leaving {
        return leaving_faults(head, was, entry);
    }
    let Some(dir) = head.workloads.get(w) else {
        return vec![format!(
            "places {w}, which the record does not hold: one that its team retired is taken off, with leaving: true and no version"
        )];
    };
    let list = match dir.workload.workload_type {
        WorkloadType::Service => None,
        WorkloadType::Task => Some("a task's: a task is placed under workloads"),
        WorkloadType::Agent => Some("an agent's: an agent is placed under agents"),
        WorkloadType::Model => Some("a model's: a model is placed under models"),
    };
    if let Some(list) = list {
        return vec![format!("places {w} under services, and its file is {list}")];
    }
    if !is_accepted(dir) {
        return vec![format!(
            "places {w}, which is not accepted: it lacks {}",
            dir.workload.missing(dir.scenarios.len()).join(", ")
        )];
    }
    let Some(charter) = charter else {
        return vec![format!(
            "places {w} on {cluster}, and the record has no charter for {cluster}: ops write charter/{cluster}.yaml first"
        )];
    };
    // One that comes back while its last policies are there comes anew.
    let was = was.filter(|was| !was.leaving);
    let asked = version_asked(charter, w, dir);
    let mut faults = move_faults(was, entry, |version| {
        proof_fault(base, head, cluster, w, version)
    });
    if faults.is_empty() {
        faults = unasked_faults(was, entry, asked.as_ref());
    }
    if faults.is_empty() {
        faults = file_faults(was, entry, &dir.workload, asked.as_ref());
    }
    faults.extend(bounds_faults(was, entry, &dir.workload));
    faults.extend(share_fault(head, cluster, charter, was, entry));
    faults
}

/// A service that leaves was retired, and changes nothing else on its way.
fn leaving_faults(
    head: &Snapshot,
    was: Option<&PlacedService>,
    entry: &PlacedService,
) -> Vec<String> {
    let w = &entry.workload;
    let Some(was) = was else {
        return vec![format!(
            "places {w} with leaving: true, and it was not on the platform: a service leaves once its team has retired it"
        )];
    };
    if accepted_service(head, w).is_some() {
        return vec![still_accepted(w)];
    }
    let left = PlacedService {
        versions: Vec::new(),
        leaving: true,
        ..was.clone()
    };
    if left == *entry {
        return Vec::new();
    }
    let more = fields(&left, entry);
    vec![format!(
        "takes {w} off and changes its {} too: that change writes leaving: true and takes its versions out, and does nothing else",
        more.join(", ")
    )]
}

/// Whether the two are one version: everything that a copy runs by is the same.
/// The id is short, and does not say so alone.
fn same_version(a: &ServiceVersion, b: &ServiceVersion) -> bool {
    differing_settings(a, b).is_empty() && a.id == b.id
}

/// What a copy runs by that differs between the two.
fn differing_settings(a: &ServiceVersion, b: &ServiceVersion) -> Vec<&'static str> {
    let of = |v: &ServiceVersion| {
        let mut credentials = v.credentials.clone();
        credentials.sort_by(|a, b| (&a.name, &a.env, &a.key).cmp(&(&b.name, &b.env, &b.key)));
        credentials
    };
    [
        ("image", a.image != b.image),
        ("port", a.port != b.port),
        ("ready path", a.ready != b.ready),
        ("settings", a.settings != b.settings),
        ("credentials", of(a) != of(b)),
    ]
    .into_iter()
    .filter_map(|(field, differs)| differs.then_some(field))
    .collect()
}

/// What follows the file while the version stays, and differs between the two.
fn differing_in_place(a: &ServiceVersion, b: &ServiceVersion) -> Vec<&'static str> {
    [
        ("hosts", a.hosts != b.hosts),
        ("cpu", a.cpu != b.cpu),
        ("memory", a.memory != b.memory),
        (
            "answerWithin",
            a.promise.answer_within != b.promise.answer_within,
        ),
        ("pass", a.promise.pass != b.promise.pass),
        ("scenarios", a.promise.scenarios != b.promise.scenarios),
    ]
    .into_iter()
    .filter_map(|(field, differs)| differs.then_some(field))
    .collect()
}

/// What is wrong with how the versions of a service moved.
fn move_faults(
    was: Option<&PlacedService>,
    entry: &PlacedService,
    proof: impl Fn(&ServiceVersion) -> Option<String>,
) -> Vec<String> {
    use ServicePhase::{Held, Leaving, Proving, Raised, Serving};
    let w = &entry.workload;
    let versions = was.map_or(&[][..], |was| was.versions.as_slice());
    let before = |v: &ServiceVersion| versions.iter().find(|b| b.id == v.id);
    let mut faults = Vec::new();
    for v in &entry.versions {
        let id = &v.id;
        let Some(old) = before(v) else {
            if v.phase != Proving {
                faults.push(format!(
                    "brings version {id} of {w} as {}: a version comes as proving, and takes calls once its proof has passed",
                    v.phase.as_str()
                ));
            }
            if v.restart.is_some() || v.stopped {
                faults.push(format!(
                    "brings version {id} of {w} with restart or stopped, which say what happened to the copies of a version that ran: leave them out of one that comes"
                ));
            }
            continue;
        };
        let changed = differing_settings(old, v);
        if !changed.is_empty() {
            faults.push(format!(
                "changes the {} of version {id} of {w} and keeps its id: another {} is another version, which is proven first, under an id of its own",
                changed.join(" and "),
                changed.join(" or ")
            ));
        }
        // Its copies answered before it served, so one whose first start failed
        // is proving still.
        if v.stopped && !old.stopped && old.phase == Serving {
            faults.push(format!(
                "stops version {id} of {w}, which serves its callers: a version is stopped only while it does not serve, so leave stopped out until another one serves in its place"
            ));
        }
        // It lets the callers in by the proof that it has.
        if old.phase == Raised && old.promise != v.promise {
            faults.push(format!(
                "changes what version {id} of {w} promises while it is raised, and its proof was of what it promises now: its promise stays until the version serves, and follows the file then"
            ));
        }
        if v.restart < old.restart {
            faults.push(format!(
                "takes a restart of version {id} of {w} back: restart counts how often its copies were replaced, and only goes up"
            ));
        }
    }
    if !faults.is_empty() {
        return faults;
    }
    if let Some(why) = anyway_fault(was, entry) {
        return vec![why];
    }
    let serves = |p: &ServiceVersion| p.phase == Serving;
    let returns = entry
        .versions
        .iter()
        .any(|v| serves(v) && before(v).is_some_and(|b| b.phase == Held));
    for v in &entry.versions {
        let Some(old) = before(v).filter(|old| old.phase != v.phase) else {
            continue;
        };
        let id = &v.id;
        match (old.phase, v.phase) {
            (Proving, Serving) if versions.iter().any(serves) => faults.push(format!(
                "has version {id} of {w} serve at once, beside one that serves: it is raised first, in a change of its own, so that it has the copies for every call"
            )),
            (Proving, Raised | Serving) | (Raised, Serving) => {
                faults.extend(let_in_faults(was, entry, old, v, &proof));
            }
            (Serving, Held) if entry.versions.iter().any(|o| o.id != *id && serves(o)) => {}
            (Held, Serving) => faults.push(return_fault(w, id)),
            // The other half of a return.
            (Serving, Leaving) if returns => {}
            (from, to) => faults.push(format!(
                "moves version {id} of {w} from {} to {}: a version goes from proving to raised to serving, or, as the first one, from proving to serving, and it is held once another serves in its place",
                from.as_str(),
                to.as_str()
            )),
        }
    }
    for gone in versions.iter().filter(|b| serves(b)) {
        if entry.versions.iter().all(|v| v.id != gone.id) {
            faults.push(format!(
                "takes away version {} of {w}, which serves its callers: another version serves first, and this one is held then. To take the whole service off, its team retires it, by removing workloads/{w}/",
                gone.id
            ));
        }
    }
    let at = |v: &ServiceVersion| versions.iter().position(|b| b.id == v.id);
    let places: Vec<usize> = entry
        .versions
        .iter()
        .map(|v| at(v).unwrap_or(usize::MAX))
        .collect();
    if faults.is_empty() && !places.is_sorted() {
        faults.push(format!(
            "lists the versions of {w} in another order than they came: the older one is first"
        ));
    }
    faults
}

/// What is wrong with a change that opens version `v` to the service's callers.
/// It moves phases and bounds, and does nothing else.
fn let_in_faults(
    was: Option<&PlacedService>,
    entry: &PlacedService,
    old: &ServiceVersion,
    v: &ServiceVersion,
    proof: impl Fn(&ServiceVersion) -> Option<String>,
) -> Vec<String> {
    let (w, id) = (&entry.workload, &v.id);
    let mut faults = Vec::new();
    // The change that raised a version was held to its proof.
    if old.phase == ServicePhase::Proving {
        faults.extend(proof(v));
    }
    if old.stopped || v.stopped {
        faults.push(format!(
            "lets the callers of {w} in to version {id}, which is stopped: its copies run again first, and it is proven then"
        ));
    }
    let Some(was) = was else {
        return faults;
    };
    let mut moved = was.clone();
    moved.scaling = entry.scaling;
    // That one which serves its callers goes is told by itself.
    let there = |id: &str| entry.versions.iter().any(|v| v.id == id);
    moved
        .versions
        .retain(|b| there(&b.id) || b.phase != ServicePhase::Serving);
    for b in &mut moved.versions {
        if let Some(now) = entry.versions.iter().find(|v| v.id == b.id) {
            (b.phase, b.at_least, b.at_most) = (now.phase, now.at_least, now.at_most);
        }
    }
    if moved != *entry {
        faults.push(format!(
            "moves version {id} of {w} to {} and changes its {} too: that change moves the versions and the bounds of their copies, and does nothing else",
            v.phase.as_str(),
            fields(&moved, entry).join(", ")
        ));
    }
    faults
}

/// The callers get to a version only while its team asks for it: the file may
/// have changed since the version came. One that is raised was proven, so what
/// the file promises by now waits until it serves. The way back to a held
/// version is not held to this.
fn unasked_faults(
    was: Option<&PlacedService>,
    entry: &PlacedService,
    asked: Result<&ServiceVersion, &String>,
) -> Vec<String> {
    use ServicePhase::{Proving, Raised, Serving};
    let w = &entry.workload;
    let before = was.map_or(&[][..], |was| was.versions.as_slice());
    let mut faults = Vec::new();
    for v in &entry.versions {
        let Some(old) = before.iter().find(|b| b.id == v.id) else {
            continue;
        };
        let proven_now = match (old.phase, v.phase) {
            (Proving, Raised | Serving) => true,
            (Raised, Serving) => false,
            _ => continue,
        };
        let id = &v.id;
        let lets = format!("lets the callers of {w} in to version {id}");
        faults.extend(match asked {
            Err(why) => Some(format!(
                "{lets}, and its file asks for nothing that could run by now: {why}"
            )),
            Ok(asked) if !same_version(asked, v) => Some(format!(
                "{lets}, and its file asks for version {} by now: take version {id} away, and bring in the one that the file asks for",
                asked.id
            )),
            Ok(asked) if proven_now && asked.promise != v.promise => Some(format!(
                "{lets}, and its file promises something else by now: the version takes over what the file promises first, in a change of its own, and is proven by that"
            )),
            Ok(_) => None,
        });
    }
    faults
}

/// The way back to the version that is held. Nothing judges it yet, so it is
/// refused, and this is the place for its rules: only to a version that the
/// entry still holds, whatever the file asks for by then, with the changelog
/// entry and the decision that go with it, and nothing else.
fn return_fault(w: &WorkloadRef, id: &str) -> String {
    format!(
        "gives the callers of {w} back to version {id}, which is held: going back to a version is not built yet, so leave the versions as they are. Its team can accept the earlier form of its file, which then comes as a new version"
    )
}

/// A version that its team said to use although it failed. Nothing judges that
/// yet, so it is refused, and this is the place for its rules: the decision's
/// recorded answer stands for the proof.
fn anyway_fault(was: Option<&PlacedService>, entry: &PlacedService) -> Option<String> {
    let had = |id: &str| {
        let mut before = was.into_iter().flat_map(|was| &was.versions);
        before.any(|b| b.id == id && b.anyway)
    };
    let marked = entry.versions.iter().find(|v| v.anyway && !had(&v.id))?;
    Some(format!(
        "marks version {} of {} with anyway: using a version that failed its scenarios is not built yet, so leave anyway out",
        marked.id, entry.workload
    ))
}

/// What the change brings or changes, held to the accepted file: `asked` is the
/// version that the file asks for.
fn file_faults(
    was: Option<&PlacedService>,
    entry: &PlacedService,
    accepted: &Workload,
    asked: Result<&ServiceVersion, &String>,
) -> Vec<String> {
    let w = &entry.workload;
    let mut faults = Vec::new();
    let mut differs: Vec<String> = Vec::new();
    if let (Some(service), Some(allocation)) = (&accepted.service, &accepted.allocation) {
        let serve = &service.serve;
        let set = |callers: &[Caller]| callers.iter().cloned().collect::<BTreeSet<Caller>>();
        if was.is_none_or(|was| was.callers != entry.callers)
            && set(&serve.callers) != set(&entry.callers)
        {
            differs.push("serve.callers".to_owned());
        }
        if was.is_none_or(|was| was.at_once != entry.at_once) && allocation.at_once != entry.at_once
        {
            differs.push("allocation.atOnce".to_owned());
        }
        if was.is_none_or(|was| was.check_every != entry.check_every)
            && serve.check_every != entry.check_every
        {
            differs.push("serve.checkEvery".to_owned());
        }
    }
    for v in &entry.versions {
        let mut versions = was.into_iter().flat_map(|was| &was.versions);
        let old = versions.find(|b| b.id == v.id);
        let changed = old.map_or_else(Vec::new, |old| differing_in_place(old, v));
        if old.is_some() && changed.is_empty() {
            continue;
        }
        let asked = match asked {
            Ok(asked) => asked,
            Err(why) => {
                faults.push(format!(
                    "places {w}, whose file asks for nothing that could run: {why}"
                ));
                continue;
            }
        };
        if old.is_some() && !same_version(asked, v) {
            faults.push(format!(
                "changes the {} of version {} of {w}, and its file asks for version {}: only the version that the file asks for follows it, and another keeps what it came with",
                changed.join(", "),
                v.id,
                asked.id
            ));
            continue;
        }
        // One that stays keeps what the change leaves alone.
        let follows = |field: &&str| old.is_none() || changed.contains(field);
        let more = differing_in_place(asked, v).into_iter().filter(follows);
        let settings = match old {
            None => differing_settings(asked, v),
            Some(_) => Vec::new(),
        };
        let fields: Vec<String> = settings
            .into_iter()
            .chain(more)
            .map(str::to_owned)
            .collect();
        if !fields.is_empty() {
            faults.push(format!(
                "version {} of {w} differs from its accepted file and the charter in {}: write it as they have it, or have its team accept the change first",
                v.id,
                listed(&fields)
            ));
        }
    }
    if !differs.is_empty() {
        faults.push(format!(
            "the entry of {w} differs from its accepted file in {}: write it as the file has it, or have its team accept the change first",
            listed(&differs)
        ));
    }
    faults
}

/// The bounds of the copies are Tenir's to move, between the fewest that keep a
/// service up and the most that its team allows.
fn bounds_faults(
    was: Option<&PlacedService>,
    entry: &PlacedService,
    accepted: &Workload,
) -> Vec<String> {
    let w = &entry.workload;
    let least = floor(entry.at_once);
    let allowed = accepted.allocation.as_ref().map_or(0, |a| a.at_once);
    let mut faults = Vec::new();
    for v in &entry.versions {
        let mut versions = was.into_iter().flat_map(|was| &was.versions);
        let old = versions.find(|b| b.id == v.id);
        let had = |of: fn(&ServiceVersion) -> u32| old.map_or(0, of);
        if v.at_least < least && old.is_none_or(|old| v.at_least != old.at_least) {
            faults.push(format!(
                "runs {} of version {} of {w} at the least, and a service that may have {} runs {least}, so that one can be replaced while another answers: raise atLeast to {least}",
                v.at_least, v.id, entry.at_once
            ));
        }
        // The autoscaler would take copies away while the calls move.
        let takes_over = v.phase == ServicePhase::Serving
            && (old.is_some_and(|old| old.phase == ServicePhase::Raised)
                || entry.versions.iter().any(|o| o.phase == ServicePhase::Held));
        let fewer_allowed = was.is_some_and(|was| entry.at_once < was.at_once);
        if takes_over && !fewer_allowed && v.at_least < had(|old| old.at_least) {
            faults.push(format!(
                "lowers atLeast of version {} of {w} from {} to {} while it takes the calls over: copies would go in the middle of the switch, so it stays until the version before is gone",
                v.id,
                had(|old| old.at_least),
                v.at_least
            ));
        }
        if v.at_most > allowed && v.at_most > had(|old| old.at_most) {
            faults.push(format!(
                "lets version {} of {w} have {} copies, and its accepted file allows {allowed} at once: lower atMost to {allowed}, or have its team accept more as allocation.atOnce",
                v.id, v.at_most
            ));
        }
    }
    faults
}

/// An entry that may use more than it did leaves the team's workloads together
/// inside the team's share, or inside what its accepted files allow: ops
/// approve a file beyond the share. Each service counts for its file, or for
/// the bounds of its versions, when that is more.
fn share_fault(
    head: &Snapshot,
    cluster: &Name,
    charter: &Charter,
    was: Option<&PlacedService>,
    entry: &PlacedService,
) -> Option<String> {
    let (w, team) = (&entry.workload, &entry.workload.team);
    let mine = by_bounds(entry);
    if mine.fits(was.map_or_else(Amount::default, by_bounds)) {
        return None;
    }
    let files = accepted_of(head, team);
    let files: BTreeMap<&WorkloadRef, Amount> = files.map(|(w, file)| (w, by_file(file))).collect();
    let accepted = files.values().copied().fold(Amount::default(), Amount::and);
    // What another service holds for a moment is not this one's to wait for.
    if mine.fits(files.get(w).copied().unwrap_or_default()) {
        return None;
    }
    let services = placed(head, cluster);
    let services = services.iter().filter(|s| s.workload.team == *team);
    let more = services
        .map(|s| {
            let file = files.get(&s.workload).copied().unwrap_or_default();
            by_bounds(s).beyond(file)
        })
        .fold(Amount::default(), Amount::and);
    let together = accepted.and(more);
    let share = charter
        .team_allocation(team)
        .map_or_else(Amount::default, |a| Amount::of(&a.cpu, &a.memory, 1));
    if together.fits(share.at_least(accepted)) {
        return None;
    }
    let (bounds, lower) = match entry.versions.len() {
        1 => ("the bounds of its version", "Lower its atMost"),
        _ => (
            "the bounds of its versions together",
            "Lower atMost of a version",
        ),
    };
    Some(format!(
        "lets {w} use {mine}, by {bounds}, which makes {together} with {team}'s other workloads: the charter gives {team} {share} (allocations.{team}). {lower}, wait until fewer copies run, or ask ops to raise {team}'s share"
    ))
}

/// Why the callers may not reach the version, if the change does not record a
/// passed proof of it. The last proof of the version decides, and the change
/// itself ends it: one that the main branch holds as over was for an earlier
/// stay of the version, or for another of the same short id. Each scenario has
/// a step, named after it, whose last try passed and whose check names the
/// promise that the version has now.
fn proof_fault(
    base: &Snapshot,
    head: &Snapshot,
    cluster: &Name,
    w: &WorkloadRef,
    version: &ServiceVersion,
) -> Option<String> {
    if version.promise.scenarios.is_empty() {
        return None;
    }
    let id = &version.id;
    let stem = proof_stem(w, id);
    let number = |entry: &Id| {
        let n = entry.as_str().strip_prefix(&stem)?;
        let digits = !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        // Without a leading zero, the longer number is the higher one.
        (digits && !n.starts_with('0')).then(|| (n.len(), n.to_owned()))
    };
    let last = head
        .changelog
        .iter()
        // Two teams and services can share a stem: the entry says whose it is.
        .filter(|(key, recorded)| key.0 == *cluster && recorded.workloads.contains(w))
        .filter_map(|(key, recorded)| Some((number(&key.1)?, key, recorded)))
        .max_by(|a, b| a.0.cmp(&b.0));
    let why = match last {
        None => "with no proof of it".to_owned(),
        Some((_, key, recorded)) => {
            let name = &key.1;
            let earlier = base.changelog.get(key).is_some_and(|b| b.outcome.is_some());
            let unproven = unproven(recorded, &version.promise);
            if recorded.outcome.is_none() {
                format!("and its proof {name} is not over")
            } else if recorded.outcome != Some(Outcome::Done) {
                format!("and its proof {name} did not pass")
            } else if earlier {
                format!("and its proof {name} was recorded by an earlier change")
            } else {
                format!("and its proof {name} {}", unproven?)
            }
        }
    };
    Some(format!(
        "lets the callers of {w} in to version {id}, {why}: the change that lets them in records the passed proof, the changelog entry {stem}<number> with the outcome done, and for each scenario a passed step of its name with the passed check {}",
        promise_check(&version.promise)
    ))
}

/// What a proof that is over does not show of the promise.
fn unproven(recorded: &ChangelogEntry, promise: &ServicePromise) -> Option<String> {
    let check = promise_check(promise);
    // Of the tries of a step, the last one counts.
    let steps: BTreeMap<&Name, _> = recorded.steps.iter().map(|s| (&s.id, s)).collect();
    promise.scenarios.keys().find_map(|scenario| {
        let Some(step) = steps.get(scenario) else {
            return Some(format!("has no step for the scenario {scenario}"));
        };
        if step.result != Some(StepResult::Passed) {
            return Some(format!("did not pass the scenario {scenario}"));
        }
        let judged = step
            .checks
            .iter()
            .any(|c| c.name == check && c.result == CheckResult::Passed);
        (!judged).then(|| {
            format!("does not show that the scenario {scenario} was judged by what the version promises now")
        })
    })
}

/// Why a change of the charter of `cluster` is refused: the record accepts a
/// service, or still has one on the platform, that the new charter would leave
/// without what it needs. What the base already lacked is not this change's
/// doing.
pub(crate) fn broken_by_charter(
    base: &Snapshot,
    head: &Snapshot,
    cluster: &Name,
) -> Option<String> {
    let (was, now) = (base.charters.get(cluster)?, head.charters.get(cluster)?);
    let accepted = accepted_services(base, head);
    let mut broken = Vec::new();
    let kind = WorkloadType::Service;
    if was.allows(kind, kind.sandbox()) && !now.allows(kind, kind.sandbox()) {
        let names: Vec<String> = accepted.keys().map(ToString::to_string).collect();
        if !names.is_empty() {
            broken.push(format!(
                "mayRun would no longer allow services, and the record accepts {}",
                listed(&names)
            ));
        }
        let retired: Vec<String> = placed(head, cluster)
            .iter()
            .filter(|s| !accepted.contains_key(&s.workload))
            .map(|s| s.workload.to_string())
            .collect();
        if broken.is_empty() && !retired.is_empty() {
            let them = if retired.len() == 1 { "it" } else { "them" };
            return Some(format!(
                "mayRun would no longer allow services, and {cluster} still has {}. Tenir takes {them} off first: make this change again after that",
                listed(&retired)
            ));
        }
    }
    for (w, workload) in &accepted {
        let faults = |charter: &Charter| -> BTreeSet<String> {
            let (_, faults) = given(charter, &w.team, &workload.reach.hosts);
            let taken = settings_taken(charter, &w.team, workload).into_iter();
            let taken = taken.map(|(env, name, _)| {
                format!("credentials.{name} would come as {env}, which the service sets itself")
            });
            faults
                .iter()
                .map(CredentialFault::for_ops)
                .chain(taken)
                .collect()
        };
        let new: Vec<String> = faults(now).difference(&faults(was)).cloned().collect();
        if !new.is_empty() {
            broken.push(format!("service {w}: {}", new.join("; ")));
        }
    }
    (!broken.is_empty()).then(|| {
        format!(
            "the change would break what the record accepts: {}. Ops can keep what the charter says there, or the team changes or retires the service first",
            broken.join(". ")
        )
    })
}

/// The accepted services that the charter of the one cluster is held to.
fn accepted_services<'a>(
    base: &Snapshot,
    head: &'a Snapshot,
) -> BTreeMap<&'a WorkloadRef, &'a Workload> {
    if base.charters.len() != 1 {
        return BTreeMap::new();
    }
    head.workloads
        .iter()
        .filter(|(_, dir)| dir.workload.service.is_some() && is_accepted(dir))
        .map(|(w, dir)| (w, &dir.workload))
        .collect()
}

/// Why the charter of `cluster` stays while a service is placed there: which
/// Secrets its copies get is written from it.
pub(crate) fn charter_needed(head: &Snapshot, cluster: &Name) -> Option<String> {
    let services: Vec<String> = placed(head, cluster)
        .iter()
        .map(|s| s.workload.to_string())
        .collect();
    (!services.is_empty()).then(|| {
        format!(
            "{cluster} has services placed, and what they run with is written from its charter: {}. Ops can keep the charter, or make this change once their teams have retired them and Tenir has taken them off",
            listed(&services)
        )
    })
}

/// What a change of the charter of `cluster` does to the accepted services that
/// ops read before they approve it: which get a new version, since what they
/// read from their environment changes, and which callers keep their access.
pub(crate) fn moved_by_charter(base: &Snapshot, head: &Snapshot, cluster: &Name) -> Vec<String> {
    let (Some(was), Some(now)) = (base.charters.get(cluster), head.charters.get(cluster)) else {
        return Vec::new();
    };
    let mut told = Vec::new();
    for (w, workload) in accepted_services(base, head) {
        let hosts = &workload.reach.hosts;
        let given = |charter| credentials_given(charter, &w.team, hosts);
        if let (Ok(before), Ok(after)) = (given(was), given(now))
            && before != after
        {
            let of = |list: &[ServiceCredential]| -> BTreeMap<Name, (String, String)> {
                list.iter()
                    .map(|c| (c.name.clone(), (c.env.clone(), c.key.clone())))
                    .collect()
            };
            let (before, after) = (of(&before), of(&after));
            let names: BTreeSet<&Name> = before.keys().chain(after.keys()).collect();
            let changes: Vec<String> = names
                .into_iter()
                .filter_map(|name| match (before.get(name), after.get(name)) {
                    (None, Some((env, _))) => Some(format!("gets {name} as {env}")),
                    (Some(_), None) => Some(format!("no longer gets {name}")),
                    (Some(b), Some((env, key))) if *b != (env.clone(), key.clone()) => Some(
                        format!("reads {name} as {env}, from the Secret's key {key}"),
                    ),
                    _ => None,
                })
                .collect();
            told.push(format!(
                "service {w} {}, so Tenir brings in a new version of it, which is proven before it takes a call",
                changes.join(" and ")
            ));
        }
        let callers = workload.service.iter().flat_map(|s| &s.serve.callers);
        let left: Vec<String> = callers
            .filter(|c| was.lets_call(&w.team, c) && !now.lets_call(&w.team, c))
            .map(ToString::to_string)
            .collect();
        if !left.is_empty() {
            let (keep, them) = match left.len() {
                1 => ("that caller keeps its access", "it"),
                _ => ("those callers keep their access", "them"),
            };
            told.push(format!(
                "callers.{team} no longer lets {} call service {w}, and {keep} until {team} takes {them} out of serve.callers in workloads/{w}/workload.yaml",
                listed(&left),
                team = w.team
            ));
        }
        let gives = |charter: &Charter, host: &Host| {
            let reach = charter.reach.get(&w.team);
            reach.is_some_and(|r| r.hosts.contains(host))
        };
        let left: Vec<String> = hosts
            .iter()
            .filter(|h| gives(was, h) && !gives(now, h))
            .map(ToString::to_string)
            .collect();
        if !left.is_empty() {
            let (keep, them) = match left.len() {
                1 => ("may go on calling that host", "it"),
                _ => ("may go on calling those hosts", "them"),
            };
            told.push(format!(
                "reach.{team}.hosts no longer gives {}, and service {w} {keep} until {team} takes {them} out of reach.hosts in workloads/{w}/workload.yaml",
                listed(&left),
                team = w.team
            ));
        }
    }
    told
}

/// `a`, `a and b`, `a, b and c`.
fn listed(items: &[String]) -> String {
    match items.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, before)) => format!("{} and {last}", before.join(", ")),
    }
}

#[cfg(test)]
mod tests;
