// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What each service leads to now, worked out from the record and from what
//! the cluster showed, and nothing else: the change of the platform that comes
//! next, the proof that starts, and the line of the status.
//!
//! 1. An accepted service is placed, with one version that only Tenir's checks
//!    may call.
//! 2. Once its copies answer, and the services that it may call are open
//!    ([`super::callees`]), its scenarios run against it, as many rounds as its
//!    pass rule looks back over.
//! 3. A proof that passed opens the version to its callers, in the change that
//!    records it. One that failed is recorded alone, and the version serves
//!    nobody. A service without scenarios opens once its copies answer.
//! 4. While it serves, its schedule checks it without Tenir, and Tenir reads
//!    the rounds ([`super::rounds`]).
//! 5. The callers, the size and what is promised follow the file in place
//!    ([`super::entry`]). A new promise is proven on the version that serves.
//!
//! A file that asks for another version while one serves changes nothing of
//! that one, and the status says so.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use tenir_packs::render::service::checks::{
    CHECKS_LABEL, JOB_LABEL, PROMISE_LABEL, PROOF_JOB, proof_job, proof_name, schedule_name,
};
use tenir_packs::render::service::{address, services_namespace};
use tenir_packs::render::service_plan::Plan;
use tenir_record::agent::Caller;
use tenir_record::charter::{Charter, WorkloadType};
use tenir_record::service::{
    CHECK_EVERY_DEFAULT, PlacedService, Scaling, ServicePhase, ServiceVersion,
};
use tenir_record::snapshot::WorkloadDir;
use tenir_record::values::{self, Timestamp, WorkloadRef};
use tenir_record::workload::Completeness;
use tenir_record::{ChangelogEntry, Id, Name, Platform, Snapshot};

use super::asked::version_asked;
use super::copies::{Copies, copies, unchecked};
use super::entry::{Follows, comes, floor, follows};
use super::evidence::{self, Proven, Ran, rule};
use super::on_cluster::Shown;
use super::rounds::{self, Round, Stands, label, made, name, rounds, stand};
use super::view::{RoundsView, ServiceView, VersionView};
use super::{Kind, digest_of, short};
use crate::checks::waits::{self, Seen};
use crate::service_proof::{JobSaid, Seen as Told};
use crate::state::WorkloadState;

/// For how long fewer copies than the floor may answer before the service is
/// unmet, so that a drained node or a replaced copy does not turn it.
pub const COPIES_WITHIN: Duration = Duration::from_secs(5 * 60);

/// The least time without a round that told anything before a service counts as
/// not checked, however often it is.
const UNCHECKED_LEAST: Duration = Duration::from_secs(10 * 60);
/// How many times `checkEvery` may pass without one.
const UNCHECKED_TIMES: u32 = 3;

/// How long the cluster may lack a version that main has before the status
/// says who looks into it.
const APPLIED_WITHIN: Duration = Duration::from_secs(10 * 60);

/// What everything here is worked out from.
pub(super) struct Look<'a> {
    pub record: &'a Snapshot,
    pub cluster: &'a Name,
    pub charter: &'a Charter,
    pub platform: &'a Platform,
    /// Tenir's own image, which the checks run.
    pub image: &'a str,
    pub now: Timestamp,
    /// What the namespace of each team with a service on the platform holds,
    /// or why that could not be read.
    pub shown: &'a BTreeMap<Name, Result<Shown, String>>,
    /// What the names of Tenir's branches begin with.
    pub prefix: &'a str,
    /// Whether the cluster can scale copies, or why that is not known.
    pub scales: &'a Result<bool, String>,
    /// For each team without a service on the platform, whether somebody else
    /// made the namespace that its services get, or why that is not known.
    pub taken: &'a BTreeMap<Name, Result<bool, String>>,
    /// The record as the head of each open change of a service has it, by its
    /// branch.
    pub open: &'a BTreeMap<String, Snapshot>,
    /// Why Argo CD does not apply services, where it does not.
    pub unapplied: Option<&'a str>,
}

/// What the keeper remembers of a service from one tick to the next. Nothing
/// is lost with it: after a restart the times run again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Remembers {
    version: String,
    /// When this keeper first looked at the version.
    first: Timestamp,
    /// When as many copies as the floor answered last.
    answered: Option<Timestamp>,
    /// Since when the cluster has nothing of the version.
    absent: Option<Timestamp>,
    /// How many times a proof told nothing, by the name of its Job.
    untold: BTreeMap<String, u32>,
}

impl Remembers {
    pub fn new(version: &str, now: Timestamp) -> Self {
        Self {
            version: version.to_owned(),
            first: now,
            answered: None,
            absent: None,
            untold: BTreeMap::new(),
        }
    }

    fn sees(&mut self, version: &str, copies: &Copies, least: u32, now: Timestamp) {
        if self.version != version {
            *self = Self::new(version, now);
        }
        if copies.ready >= least {
            self.answered = Some(now);
        }
        if copies.there {
            self.absent = None;
        } else {
            self.absent.get_or_insert(now);
        }
    }

    pub fn told_nothing(&mut self, job: &str) {
        *self.untold.entry(job.to_owned()).or_default() += 1;
    }

    /// How long Tenir waits before a proof that told nothing runs again: two
    /// minutes, then twice as long each time, and two hours at most.
    fn pause(&self, job: &str) -> Duration {
        let times = self.untold.get(job).copied().unwrap_or(0);
        Duration::from_secs(120 * 2_u64.pow(times.min(6))).min(Duration::from_secs(2 * 60 * 60))
    }
}

/// A change that a service leads to.
#[derive(Debug, Clone)]
pub(super) struct Lead {
    pub workload: WorkloadRef,
    pub branch: String,
    pub title: String,
    pub body: String,
    /// The service's entry after it, or nothing where the change records a
    /// proof alone.
    pub next: Option<PlacedService>,
    /// The proof that it records.
    pub entry: Option<(Id, ChangelogEntry)>,
    /// Whether it brings its team the first service, which ops are asked for.
    pub is_first: bool,
    /// What Tenir is at while the change is on its way: `is placing it on
    /// lab`.
    pub is: String,
    /// What the change does: `places it on lab`.
    pub does: String,
}

/// What Tenir does on the cluster for a service.
#[derive(Debug, Clone)]
pub(super) enum Do {
    /// It starts a proof. Every one of these follows `before` in the status:
    /// `began` once it has started, and `cannot`, which the reason ends, where
    /// it could not.
    Start {
        job: Box<Job>,
        before: String,
        began: String,
        cannot: &'static str,
    },
    /// It deletes a proof that told nothing, to run it again.
    Again(String),
    /// It deletes a proof that is over or that is of something else.
    Clean(String),
}

/// What one service leads to.
#[derive(Debug, Clone)]
pub(super) struct Of {
    pub state: WorkloadState,
    /// Where it is now.
    pub line: String,
    /// What the status says after it, beside the changes that are on their
    /// way.
    pub notes: Vec<String>,
    pub leads: Vec<Lead>,
    pub does: Vec<Do>,
    pub view: Option<ServiceView>,
    /// Whether something about it goes on, so that the keeper is not idle.
    pub busy: bool,
    /// Whether what is open for it stays as it is: it could not be told now
    /// what it leads to.
    pub holds: bool,
}

impl Of {
    fn new(state: WorkloadState, line: impl Into<String>) -> Self {
        Self {
            state,
            line: line.into(),
            notes: Vec::new(),
            leads: Vec::new(),
            does: Vec::new(),
            view: None,
            busy: false,
            holds: false,
        }
    }

    /// It waits, and an open change of it with it.
    fn held(line: String) -> Self {
        Self {
            busy: true,
            holds: true,
            ..Self::new(WorkloadState::Unmet, line)
        }
    }
}

/// Where the proof of a version against its promise is.
enum Proof {
    /// The changelog holds what it came to.
    Over(Proven),
    /// It ended, and no change has recorded it yet.
    Ended {
        entry: Box<(Id, ChangelogEntry)>,
        proven: Proven,
    },
    Runs {
        since: Timestamp,
        waits: Option<String>,
    },
    /// It told nothing, and runs again at `again`.
    Untold {
        why: String,
        again: Timestamp,
        job: String,
    },
    /// An older Job of the same name goes first.
    Leaves,
    /// The `nth` has to start.
    Due(u32),
}

/// How a time is said, with its day where that is not today.
pub(super) fn clock(at: Timestamp, now: Timestamp) -> String {
    let (at, now) = (at.as_jiff(), now.as_jiff());
    let day = |t: jiff::Timestamp| t.strftime("%Y-%m-%d").to_string();
    if day(at) == day(now) {
        at.strftime("%H:%M UTC").to_string()
    } else {
        at.strftime("%Y-%m-%d %H:%M UTC").to_string()
    }
}

fn later(at: Timestamp, by: Duration) -> Timestamp {
    let by = jiff::SignedDuration::try_from(by).unwrap_or(jiff::SignedDuration::MAX);
    let then = at.as_jiff().checked_add(by);
    Timestamp::from_jiff(then.unwrap_or(jiff::Timestamp::MAX))
}

/// `1 copy`, `2 copies`.
fn counted(n: u32) -> String {
    if n == 1 {
        "1 copy".to_owned()
    } else {
        format!("{n} copies")
    }
}

/// `n` of the `wanted` copies, as the subject of a sentence.
fn of_wanted(n: u32, wanted: u32) -> String {
    match (n, wanted) {
        (0, 1) => "its copy does not answer".to_owned(),
        (0, wanted) => format!("none of its {wanted} copies answers"),
        (1, wanted) => format!("1 of {wanted} copies answers"),
        (n, wanted) => format!("{n} of {wanted} copies answer"),
    }
}

/// `a`, `a and b`, `a, b and c`.
fn listed<T: AsRef<str>>(items: &[T]) -> String {
    match items {
        [] => String::new(),
        [one] => one.as_ref().to_owned(),
        [before @ .., last] => {
            let before: Vec<&str> = before.iter().map(AsRef::as_ref).collect();
            format!("{} and {}", before.join(", "), last.as_ref())
        }
    }
}

/// `shop/checkout, which it may call, is open`.
fn open_words(others: &[&WorkloadRef]) -> String {
    let names: Vec<String> = others.iter().map(ToString::to_string).collect();
    let is = if names.len() == 1 { "is" } else { "are" };
    format!("{}, which it may call, {is} open", listed(&names))
}

/// `5 rounds of each scenario`, as the proof of a version runs them.
fn proof_words(version: &ServiceVersion) -> String {
    let rounds = rule(&version.promise).runs;
    let rounds = if rounds == 1 {
        "1 round".to_owned()
    } else {
        format!("{rounds} rounds")
    };
    if version.promise.scenarios.len() == 1 {
        rounds
    } else {
        format!("{rounds} of each")
    }
}

/// Why scenarios of a proof did not pass.
fn failed_words(proven: &Proven) -> String {
    let failed = proven.scenarios.iter().filter(|(_, s)| !s.passed);
    let failed: Vec<String> = failed
        .map(|(name, s)| {
            let failed = s.letters.chars().filter(|l| *l == 'f').count();
            let why = s.why.as_ref().map(|why| format!(" ({why})"));
            format!(
                "{name} failed {failed} of {} rounds, and {} have to pass{}",
                s.letters.len(),
                s.rule,
                why.unwrap_or_default()
            )
        })
        .collect();
    failed.join("; ")
}

impl Look<'_> {
    /// What the service `w` leads to, which the record holds as a service or
    /// the platform still has.
    pub fn of(&self, w: &WorkloadRef, remembers: &mut Remembers) -> Of {
        let mut services = self.platform.services.iter();
        let placed = services.find(|s| s.workload == *w);
        let dir = self.record.workloads.get(w).filter(|dir| is_service(dir));
        match (placed, dir) {
            (Some(service), Some(dir)) => self.placed(service, dir, remembers),
            (Some(_), None) => Of::new(WorkloadState::Retired, self.gone_words()),
            (None, Some(dir)) => self.not_placed(w, dir),
            (None, None) => Of::new(WorkloadState::Retired, "its file is gone from the record"),
        }
    }

    /// Its file is gone, and it is still there.
    fn gone_words(&self) -> String {
        gone_words(self.cluster)
    }

    fn scaling(&self) -> Option<Scaling> {
        match self.scales {
            Ok(true) => None,
            Ok(false) | Err(_) => Some(Scaling::Fixed),
        }
    }

    /// When the open change on `branch` placed the service, so that the same
    /// change made again is the same.
    fn placed_at(&self, branch: &str, w: &WorkloadRef) -> Timestamp {
        let open = self.open.get(branch);
        let platform = open.and_then(|record| record.platforms.get(self.cluster));
        let mut services = platform.into_iter().flat_map(|p| &p.services);
        let written = services.find(|s| s.workload == *w);
        written.map_or(self.now, |s| s.placed_at)
    }

    fn branch(&self, kind: Kind, w: &WorkloadRef, unique: &str) -> String {
        format!("{}{}{w}-{unique}", self.prefix, kind.prefix())
    }

    /// The change that brings the version that the file asks for, where none
    /// serves yet.
    fn place(
        &self,
        w: &WorkloadRef,
        dir: &WorkloadDir,
        asked: &ServiceVersion,
        was: Option<&ServiceVersion>,
    ) -> Lead {
        let cluster = self.cluster;
        let entry = |at| comes(w, &dir.workload, asked, self.scaling(), at);
        let epoch = Timestamp::from_jiff(jiff::Timestamp::UNIX_EPOCH);
        // One branch for each file, whatever the cluster can do by then: a
        // placement that a person closed holds back no later one.
        let mut of_the_file = entry(epoch);
        of_the_file.scaling = None;
        let branch = self.branch(Kind::Place, w, &digest_of(&of_the_file));
        let entry = entry(self.placed_at(&branch, w));
        let id = short(&asked.id);
        let (title, is, does) = match was {
            None => (
                format!("Place {w} on {cluster}"),
                format!("is placing it on {cluster}"),
                format!("places it on {cluster}"),
            ),
            Some(was) => (
                format!("Place version {id} of {w} on {cluster}"),
                format!("is placing {id} in place of {}", short(&was.id)),
                format!("places {id} in place of {}", short(&was.id)),
            ),
        };
        Lead {
            body: self.place_words(&entry, asked, was),
            workload: w.clone(),
            branch,
            title,
            next: Some(entry),
            entry: None,
            is_first: self
                .platform
                .services
                .iter()
                .all(|s| s.workload.team != w.team),
            is,
            does,
        }
    }

    fn place_words(
        &self,
        entry: &PlacedService,
        version: &ServiceVersion,
        was: Option<&ServiceVersion>,
    ) -> String {
        let (w, cluster) = (&entry.workload, self.cluster);
        let namespace = services_namespace(&w.team);
        let first = match was {
            None => format!("`{w}` is accepted. This places it on {cluster}"),
            Some(was) => format!(
                "The file of `{w}` asks for another version by now, and version `{}` has served nobody. This places the new one in its place on {cluster}",
                was.id
            ),
        };
        let count = match (entry.scaling, version.at_least, version.at_most) {
            (_, least, most) if least == most => counted(least),
            (None, least, most) => {
                format!("{least} copies at the least, and up to {most} while they are busy")
            }
            (Some(Scaling::Fixed), least, _) => format!(
                "{}, and no more under load, since nothing on this cluster measures what copies use",
                counted(least)
            ),
        };
        let mut lines = vec![format!(
            "{first}, in the namespace `{namespace}`, as version `{}`: {count}, of {} CPU and {} each.",
            version.id,
            version.cpu.as_str(),
            version.memory.as_str()
        )];
        lines.push(if version.promise.scenarios.is_empty() {
            "It has no scenarios, so it is opened to its callers once its copies answer, and it is a draft.".to_owned()
        } else {
            "Only Tenir's checks may call it until its scenarios have passed.".to_owned()
        });
        let services = self.charter.services.as_ref();
        let pulls = services.and_then(|s| s.pull_secret.as_ref());
        let secrets: Vec<String> = version
            .credentials
            .iter()
            .map(|c| format!("`{}` with the key `{}`", c.name, c.key))
            .chain(pulls.map(|secret| format!("`{secret}`, which pulls its image")))
            .collect();
        if !secrets.is_empty() {
            lines.push(format!(
                "Its copies need what ops make in that namespace, if it is not there yet: {} {}.",
                if secrets.len() == 1 {
                    "the Secret"
                } else {
                    "the Secrets"
                },
                listed(&secrets)
            ));
        }
        lines.join("\n\n")
    }

    /// An accepted or a declared service that is nowhere yet.
    fn not_placed(&self, w: &WorkloadRef, dir: &WorkloadDir) -> Of {
        if let Some(line) = declared_words(dir) {
            return Of::new(WorkloadState::Proposed, line);
        }
        let cluster = self.cluster;
        let kind = WorkloadType::Service;
        if !self.charter.allows(kind, kind.sandbox()) {
            return Of::new(
                WorkloadState::Unmet,
                format!(
                    "accepted, and the charter of {cluster} does not allow services: ops add {{ type: service, sandbox: none }} to mayRun"
                ),
            );
        }
        let asked = match version_asked(self.charter, w, dir) {
            Ok(asked) => asked,
            Err(why) => {
                return Of::new(
                    WorkloadState::Unmet,
                    format!("accepted, and Tenir cannot place it on {cluster}: {why}"),
                );
            }
        };
        let namespace = services_namespace(&w.team);
        match self.taken.get(&w.team) {
            Some(Ok(true)) => {
                return Of::new(
                    WorkloadState::Unmet,
                    format!(
                        "accepted, and Tenir places nothing in the namespace {namespace}, which somebody else made: whoever that is keeps their rights in it, and could read the Secrets of {}. Ops delete the namespace once nobody needs what is in it, and Tenir then makes its own",
                        w.team
                    ),
                );
            }
            Some(Err(why)) => {
                return Of::held(format!(
                    "accepted; Tenir places it on {cluster} once the cluster says who made the namespace {namespace}, and asks again by itself. It said: {why}"
                ));
            }
            Some(Ok(false)) | None => {}
        }
        if let Some(why) = self.unapplied {
            return Of::held(format!(
                "accepted, and Tenir cannot place it on {cluster}: {why}"
            ));
        }
        let lead = self.place(w, dir, &asked, None);
        let mut of = Of::new(WorkloadState::Unmet, "accepted");
        of.busy = true;
        // An open change stays what it is while the cluster does not say
        // whether it can scale.
        if let Err(why) = self.scales
            && !self.open.contains_key(&lead.branch)
        {
            of.line = format!(
                "accepted; Tenir places it on {cluster} once the cluster says whether it can add copies under load, and asks again by itself. It said: {why}"
            );
            return of;
        }
        of.leads.push(lead);
        of
    }

    fn placed(&self, service: &PlacedService, dir: &WorkloadDir, remembers: &mut Remembers) -> Of {
        let cluster = self.cluster;
        let serving = |v: &&ServiceVersion| v.phase == ServicePhase::Serving;
        let versions = &service.versions;
        let Some(version) = versions.iter().find(serving).or_else(|| versions.first()) else {
            return Of::new(
                WorkloadState::Unmet,
                format!(
                    "accepted; it was taken off {cluster} before, and Tenir places it again once the last of that is gone"
                ),
            );
        };
        let nothing = Ok(Shown::default());
        let shown = self.shown.get(&service.workload.team);
        let shown = match shown.unwrap_or(&nothing) {
            Ok(shown) => shown,
            Err(why) => {
                return Of::held(format!(
                    "placed on {cluster}; Tenir cannot see its copies now, and asks again by itself. The cluster said: {why}"
                ));
            }
        };
        let copies = copies(service, version, self.charter, shown, self.now);
        remembers.sees(&version.id, &copies, floor(service.at_once), self.now);
        let asked = match declared_words(dir) {
            // What serves was accepted before the file lost something.
            Some(why) => Err(why),
            None => version_asked(self.charter, &service.workload, dir),
        };
        let mut of = if version.stopped {
            // Only the copies are gone: its addresses and its network rules
            // are there, and nothing about it is late.
            Of::new(
                WorkloadState::Unmet,
                format!(
                    "placed on {cluster}; Tenir took its copies down, since they could not run. It goes on once {} accepts a change of its image or its settings",
                    service.workload.team
                ),
            )
        } else if version.phase == ServicePhase::Serving {
            self.serves(service, version, &copies, shown, remembers)
        } else {
            self.comes_up(service, version, &copies, shown, remembers)
        };
        self.follows_its_file(service, version, dir, &asked, &mut of);
        self.cleans(service, version, shown, &mut of);
        of.view = Some(self.view(service, version, &copies, shown, &of));
        of
    }

    /// Adds what the file changes by now: in place, by another version in the
    /// place of one that serves nobody, or, where one serves, in words alone.
    fn follows_its_file(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        dir: &WorkloadDir,
        asked: &Result<ServiceVersion, String>,
        of: &mut Of,
    ) {
        let w = &service.workload;
        let serves = version.phase == ServicePhase::Serving;
        let asked = match asked {
            Ok(asked) => asked,
            Err(why) => {
                of.notes.push(format!(
                    "Nothing of its file as it is now reaches {}: {why}",
                    self.cluster
                ));
                // Nobody asks for this version any more, so no caller comes in
                // to it.
                if !serves {
                    of.leads.clear();
                    of.does.retain(|step| !matches!(step, Do::Start { .. }));
                }
                return;
            }
        };
        let is_another = asked.id != version.id;
        if is_another && !serves {
            let lead = self.place(w, dir, asked, Some(version));
            // What the one that goes led to is nobody's question any more.
            of.does.retain(|step| !matches!(step, Do::Start { .. }));
            of.leads.clear();
            of.line = format!(
                "placed on {}; its file asks for another version by now, {}, and {} has served nobody",
                self.cluster,
                short(&asked.id),
                short(&version.id)
            );
            of.leads.push(lead);
            of.busy = true;
            return;
        }
        if let Some(found) = follows(service, &dir.workload, Some(asked), self.scaling()) {
            let promises = found
                .entry
                .versions
                .iter()
                .any(|v| v.id == version.id && v.promise != version.promise);
            if promises {
                // What it promised until now is nobody's question any more.
                of.does.retain(|step| !matches!(step, Do::Start { .. }));
                if !serves {
                    of.leads.clear();
                    of.line = format!(
                        "placed on {}; its team changed what it promises",
                        self.cluster
                    );
                }
            }
            of.leads.push(self.follow(found, version, promises));
            of.busy = true;
        }
        if is_another {
            of.notes.push(format!(
                "Its file asks for a new version, {}. Tenir does not bring in new versions yet, so {} goes on serving",
                short(&asked.id),
                short(&version.id)
            ));
        }
    }

    fn follow(&self, found: Follows, version: &ServiceVersion, promises: bool) -> Lead {
        let Follows {
            entry,
            what,
            dropped,
        } = found;
        let (w, cluster) = (entry.workload.clone(), self.cluster);
        let mut of_the_file = entry.clone();
        of_the_file.scaling = None;
        let what: Vec<String> = what.iter().map(|line| format!("- {line}")).collect();
        let mut body = format!(
            "The file of `{w}` changed, and what a copy of version `{}` runs by did not. This writes the change into its entry, and brings no other version:\n\n{}",
            version.id,
            what.join("\n")
        );
        if !dropped.is_empty() {
            body.push_str(
                "\n\nA caller that is no longer let in gets no new connection. One that it holds open may go on until the copy at its end is replaced.",
            );
        }
        let does = if promises {
            "takes over what its file promises now"
        } else {
            "takes over what its file changed"
        };
        Lead {
            branch: self.branch(Kind::Place, &w, &digest_of(&of_the_file)),
            title: format!("Follow the file of {w} on {cluster}"),
            body,
            next: Some(entry),
            entry: None,
            is_first: false,
            is: does.replacen("takes", "is taking", 1),
            does: does.to_owned(),
            workload: w,
        }
    }

    /// Where the proof of `version` against what it promises now is.
    fn proof(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        shown: &Shown,
        remembers: &Remembers,
    ) -> Result<Proof, String> {
        let w = &service.workload;
        let digest = version.promise.digest();
        let last = evidence::last(self.record, self.cluster, w, &version.id);
        let opens = version.phase == ServicePhase::Proving;
        let number = last.as_ref().map_or(0, |last| last.number) + 1;
        // One that passed opens the version in the change that records it, so
        // one that is over beside a version that serves nobody has failed, or
        // was for an earlier stay of it.
        let over = if opens {
            self.failed_for_good(service, version)
        } else {
            last.filter(|last| last.promise == digest)
        };
        if let Some(over) = over {
            return Ok(Proof::Over(over));
        }
        let id = format!("{}{number}", evidence::stem(w, &version.id));
        let id = Id::new(id).map_err(|e| e.to_string())?;
        let key = (self.cluster.clone(), id);
        for open in self.open.values() {
            if let Some(entry) = open.changelog.get(&key)
                && let Some(proven) = Proven::read(number, entry)
                && proven.promise == digest
            {
                let entry = Box::new((key.1, entry.clone()));
                return Ok(Proof::Ended { entry, proven });
            }
        }
        let called = proof_name(service, version, number);
        let Some(job) = shown.jobs.iter().find(|j| name(&j.metadata) == called) else {
            return Ok(Proof::Due(number));
        };
        let is_older = opens && made(job).is_some_and(|at| at < service.placed_at);
        if job.metadata.deletion_timestamp.is_some()
            || label(&job.metadata, PROMISE_LABEL) != digest
            || is_older
        {
            return Ok(Proof::Leaves);
        }
        let status = job.status.as_ref();
        let started = status.and_then(|s| s.start_time.as_ref());
        let started = started.and_then(rounds::time).or_else(|| made(job));
        let started = started.unwrap_or(self.now);
        let ended = rounds::ended(job).unwrap_or(self.now);
        let write = |passed: bool, seen: Option<&Told>| {
            let ran = Ran {
                workload: w,
                version,
                number,
                passed,
                seen,
                // Whatever the clocks of the cluster say, it is of this stay.
                started: started.max(service.placed_at),
                finished: ended.max(started).max(service.placed_at),
            };
            let (id, entry) = evidence::entry(&ran, self.charter)?;
            let proven = Proven::read(number, &entry)
                .ok_or_else(|| format!("the entry {id} cannot be read back"))?;
            Ok::<_, String>(Proof::Ended {
                entry: Box::new((id, entry)),
                proven,
            })
        };
        match rounds::said(job, &shown.pods) {
            JobSaid::NotYet => Ok(Proof::Runs {
                since: started,
                waits: self.waits_to_start(service, job, shown),
            }),
            JobSaid::Passed(seen) => write(true, seen.as_ref()),
            JobSaid::Failed(seen) => write(false, Some(&seen)),
            JobSaid::Nothing(why) => Ok(Proof::Untold {
                why,
                again: later(ended, remembers.pause(&called)),
                job: called,
            }),
        }
    }

    /// Why the pod of a proof has not started, where the cluster says it.
    fn waits_to_start(&self, service: &PlacedService, job: &Job, shown: &Shown) -> Option<String> {
        let called = name(&job.metadata);
        let pods = shown.pods.iter();
        let pods: Vec<_> = pods
            .filter(|p| label(&p.metadata, "job-name") == called)
            .cloned()
            .collect();
        let runs = pods.iter().any(|pod| {
            let phase = pod.status.as_ref().and_then(|s| s.phase.as_deref());
            phase.is_some_and(|phase| phase != "Pending")
        });
        if runs {
            return None;
        }
        let events = shown.events.iter().filter(|event| {
            let about = event.involved_object.name.as_deref().unwrap_or_default();
            about == called || pods.iter().any(|p| name(&p.metadata) == about)
        });
        let there = Seen {
            events: events.cloned().collect(),
            claims: Vec::new(),
            pods: pods.clone(),
        };
        let namespace = services_namespace(&service.workload.team);
        let first = waits::first(&namespace, &there, self.now.as_jiff(), |pulls| {
            let judged = |wait: crate::checks::platform::PullWait| {
                let cause = crate::checks::platform::kubelet_cause(&wait);
                let cause = crate::checks::platform::judge(&wait.image, cause.as_deref());
                (wait, cause)
            };
            pulls.into_iter().map(judged).collect()
        })?;
        first.said.is_some().then(|| first.words())
    }

    /// The step that starts the `number`th proof, after `before`, what the
    /// status says until then.
    fn starts(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        number: u32,
        before: &str,
    ) -> Result<Do, String> {
        let job = proof_job(service, version, number, self.image)?;
        Ok(Do::Start {
            job: Box::new(job),
            before: before.to_owned(),
            began: self.runs_words(version, None),
            cannot: "its scenarios cannot start yet: ",
        })
    }

    /// That the scenarios of `version` run, since then.
    fn runs_words(&self, version: &ServiceVersion, since: Option<Timestamp>) -> String {
        let since = match since {
            Some(at) => format!("since {}", clock(at, self.now)),
            None => "now".to_owned(),
        };
        let until = if version.phase == ServicePhase::Proving {
            ", and nobody may call it before they have passed"
        } else {
            ""
        };
        format!("its scenarios run {since}, {}{until}", proof_words(version))
    }

    /// A version that serves nobody yet.
    fn comes_up(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        copies: &Copies,
        shown: &Shown,
        remembers: &Remembers,
    ) -> Of {
        let cluster = self.cluster;
        let on = format!("placed on {cluster}; ");
        let mut of = Of::new(WorkloadState::Unmet, String::new());
        of.busy = true;
        let mut proof = None;
        if !version.promise.scenarios.is_empty() {
            match self.proof(service, version, shown, remembers) {
                Ok(found) => proof = Some(found),
                Err(why) => {
                    of.line = format!("{on}its scenarios cannot run: {why}");
                    return of;
                }
            }
        }
        // What a proof came to stands, however the copies are since.
        match &proof {
            Some(Proof::Over(proven)) => {
                of.busy = false;
                let team = &service.workload.team;
                let once = match self.not_open(&service.workload).as_slice() {
                    [] => String::new(),
                    others => format!("{}, or once ", open_words(others)),
                };
                of.line = format!(
                    "{on}its scenarios did not pass, so nobody may call it: {}. Tenir runs them again once {once}{team} accepts a change of its image, its settings or its scenarios",
                    failed_words(proven)
                );
                return of;
            }
            Some(Proof::Ended { entry, proven }) => {
                if proven.passed {
                    of.line = format!("{on}its scenarios passed");
                    of.leads
                        .push(self.opens(service, version, Some((**entry).clone())));
                } else {
                    of.line = format!(
                        "{on}its scenarios did not pass, so nobody may call it: {}",
                        failed_words(proven)
                    );
                    of.leads.push(self.records(service, version, entry, proven));
                }
                return of;
            }
            Some(Proof::Runs { since, waits }) => {
                of.line = match waits {
                    Some(why) => format!("{on}its scenarios have not started yet: {why}"),
                    None => format!("{on}{}", self.runs_words(version, Some(*since))),
                };
                return of;
            }
            Some(Proof::Untold { .. } | Proof::Leaves | Proof::Due(_)) | None => {}
        }
        if copies.ready < version.at_least {
            of.line = format!("{on}{}", self.starting_words(version, copies, remembers));
            return of;
        }
        let answers = if copies.ready == 1 {
            "its copy answers".to_owned()
        } else {
            format!("its {} copies answer", copies.ready)
        };
        match proof {
            None => {
                of.line = format!("{on}{answers}, and it has no scenarios to pass first");
                of.leads.push(self.opens(service, version, None));
            }
            Some(Proof::Due(number)) => {
                let others = self.waits_for(&service.workload);
                if !others.is_empty() {
                    of.line = format!("{on}its scenarios run once {}", open_words(&others));
                    return of;
                }
                let before = format!("{on}{answers}, and ");
                match self.starts(service, version, number, &before) {
                    Ok(start) => {
                        of.line = format!("{on}{answers}");
                        of.does.push(start);
                    }
                    Err(why) => of.line = format!("{before}its scenarios cannot run: {why}"),
                }
            }
            Some(other) => {
                let words = self.retries(&other, &mut of);
                of.line = format!("{on}{words}");
            }
        }
        of
    }

    /// What is said of a proof that told nothing or that goes, with the step
    /// that has it run again.
    fn retries(&self, proof: &Proof, of: &mut Of) -> String {
        match proof {
            Proof::Untold { why, again, job } => {
                let runs = if *again <= self.now {
                    of.does.push(Do::Again(job.clone()));
                    "Tenir runs them again now".to_owned()
                } else {
                    format!("Tenir runs them again at {}", clock(*again, self.now))
                };
                format!("its scenarios told nothing: {why}. {runs}")
            }
            _ => "its scenarios run again once the last of them are gone".to_owned(),
        }
    }

    /// Why a version is not up yet.
    fn starting_words(
        &self,
        version: &ServiceVersion,
        copies: &Copies,
        remembers: &Remembers,
    ) -> String {
        if !copies.there {
            if let Some(why) = self.unapplied {
                return format!("nothing of it is on the cluster yet: {why}");
            }
            let since = remembers.absent.unwrap_or(self.now);
            if later(since, APPLIED_WITHIN) <= self.now {
                return format!(
                    "nothing of it has come to the cluster since {}. Ops look at why Argo CD has not applied tenir-services",
                    clock(since, self.now)
                );
            }
            return "Argo CD brings it to the cluster now".to_owned();
        }
        if let Some(waits) = &copies.waits {
            if copies.ready > 0 {
                return format!(
                    "{} on {} so far, and {}",
                    of_wanted(copies.ready, copies.wanted),
                    version.ready,
                    waits.what
                );
            }
            return waits.what.clone();
        }
        format!(
            "{} on {} so far",
            of_wanted(copies.ready, copies.wanted),
            version.ready
        )
    }

    /// The change that lets the callers in, and records the proof that allows
    /// it, or nothing for a draft.
    fn opens(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        entry: Option<(Id, ChangelogEntry)>,
    ) -> Lead {
        let (w, cluster) = (&service.workload, self.cluster);
        let mut next = service.clone();
        for v in next.versions.iter_mut().filter(|v| v.id == version.id) {
            v.phase = ServicePhase::Serving;
        }
        let passed = match &entry {
            Some((id, _)) => format!(
                "The scenarios of `{w}` passed against version `{}`, as `changelog/{cluster}/{id}.yaml` says, which this adds.",
                version.id
            ),
            None => format!(
                "The copies of `{w}` answer on `{}`. It has no scenarios, so nothing says that its answers are right, and it is a draft.",
                version.ready
            ),
        };
        let callers: Vec<String> = service.callers.iter().map(caller_words).collect();
        let scheduled = scheduled(version);
        let checked = if scheduled.is_empty() {
            String::new()
        } else {
            format!(
                " From then on {} against it every {}, whether Tenir runs or not.",
                match scheduled.len() {
                    1 => "its scenario runs".to_owned(),
                    n => format!("{n} of its scenarios run"),
                },
                every(service)
            )
        };
        let unique = match &entry {
            Some((id, _)) => {
                let stem = evidence::stem(w, &version.id);
                let number = id.as_str().strip_prefix(&stem).unwrap_or_default();
                format!("{}-{number}", version.id)
            }
            None => format!("{}-draft", version.id),
        };
        Lead {
            workload: w.clone(),
            branch: self.branch(Kind::Switch, w, &unique),
            title: format!("Open {w} to its callers on {cluster}"),
            body: format!(
                "{passed}\n\nThis gives it its address, `{}`, and lets in {}.{checked}",
                address(&w.team, w.name.as_str()),
                listed(&callers)
            ),
            next: Some(next),
            entry,
            is_first: false,
            is: "is opening it to its callers".to_owned(),
            does: "opens it to its callers".to_owned(),
        }
    }

    /// The change that records a proof and moves nothing.
    fn records(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        entry: &(Id, ChangelogEntry),
        proven: &Proven,
    ) -> Lead {
        let w = &service.workload;
        let serves = version.phase == ServicePhase::Serving;
        let body = match (proven.passed, serves) {
            (true, _) => format!(
                "`{w}` does what its file promises by now: its scenarios passed against version `{}`, which serves. This writes that into the changelog, and changes nothing else.",
                version.id
            ),
            (false, true) => format!(
                "`{w}` does not do what its file promises by now: {}. This writes that into the changelog, and changes nothing else. Version `{}` goes on serving.",
                failed_words(proven),
                version.id
            ),
            (false, false) => format!(
                "Version `{}` of `{w}` did not pass its scenarios: {}. This writes that into the changelog, and changes nothing else. Nobody may call it.",
                version.id,
                failed_words(proven)
            ),
        };
        Lead {
            workload: w.clone(),
            branch: self.branch(Kind::Prove, w, &format!("{}-{}", version.id, proven.number)),
            title: format!("Record what the scenarios of {w} came to"),
            body,
            next: None,
            entry: Some(entry.clone()),
            is_first: false,
            is: "is writing that into the changelog".to_owned(),
            does: "writes that into the changelog".to_owned(),
        }
    }

    /// A version that its callers reach.
    fn serves(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        copies: &Copies,
        shown: &Shown,
        remembers: &Remembers,
    ) -> Of {
        let mut of = Of::new(WorkloadState::Unmet, String::new());
        let has_scenarios = !version.promise.scenarios.is_empty();
        let w = &service.workload;
        let standing = has_scenarios
            .then(|| evidence::last(self.record, self.cluster, w, &version.id))
            .flatten();
        let rounds = rounds(&shown.jobs, &shown.pods, w.name.as_str());
        let judged = standing
            .as_ref()
            .map(|proven| self.judged(service, version, proven, &rounds, shown));
        let (kept, promise) = match &judged {
            Some(judged) => judged.clone(),
            None => (
                true,
                "it has no scenarios, so nothing says that its answers are right".to_owned(),
            ),
        };
        if let Err(few) = self.answers(service, version, copies, remembers) {
            of.line = few;
        } else if kept {
            let answer = if copies.ready == 0 {
                of_wanted(0, copies.wanted) + &format!(" on {} now", version.ready)
            } else if copies.ready < copies.wanted {
                format!(
                    "serves its callers with {} of {} copies",
                    copies.ready, copies.wanted
                )
            } else {
                format!("serves its callers with {}", counted(copies.ready))
            };
            of.line = format!("{answer}; {promise}");
            of.state = if judged.is_some() {
                WorkloadState::Kept
            } else {
                WorkloadState::Draft
            };
            if copies.ready < copies.wanted
                && let Some(waits) = &copies.waits
            {
                of.notes.push(capital(&waits.what));
            }
        } else {
            of.line = promise;
        }
        if has_scenarios {
            self.proves_again(service, version, shown, remembers, &mut of);
        }
        let asked = self.record.decisions.iter().find(|(_, d)| {
            d.cluster == *self.cluster && d.is_open() && d.about.as_ref() == Some(w)
        });
        if let Some((id, decision)) = asked {
            of.state = WorkloadState::Unmet;
            of.notes
                .push(format!("The decision {id} waits for {}", decision.owner));
        }
        of
    }

    /// Runs the scenarios against a version that serves, where its team
    /// changed what it promises, or records what they came to. Until that is
    /// over its last verdict stands.
    fn proves_again(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        shown: &Shown,
        remembers: &Remembers,
        of: &mut Of,
    ) {
        const CHANGED: &str = "Its team changed what it promises, and ";
        let proof = match self.proof(service, version, shown, remembers) {
            Ok(proof) => proof,
            Err(why) => {
                let words = format!("{CHANGED}its scenarios cannot run: {why}");
                return of.notes.push(words);
            }
        };
        let words = match &proof {
            Proof::Over(_) => return,
            Proof::Ended { entry, proven } => {
                of.leads.push(self.records(service, version, entry, proven));
                let came = if proven.passed {
                    "its scenarios passed".to_owned()
                } else {
                    format!("its scenarios did not pass: {}", failed_words(proven))
                };
                format!("{CHANGED}{came}")
            }
            Proof::Runs { since, waits } => match waits {
                Some(why) => format!("{CHANGED}its scenarios have not started yet: {why}"),
                None => format!("{CHANGED}{}", self.runs_words(version, Some(*since))),
            },
            Proof::Untold { .. } | Proof::Leaves => {
                format!("{CHANGED}{}", self.retries(&proof, of))
            }
            Proof::Due(_) if copies_are_few(service, version, shown) => {
                format!("{CHANGED}its scenarios run once its copies answer")
            }
            Proof::Due(number) => match self.starts(service, version, *number, CHANGED) {
                Ok(start) => {
                    of.does.push(start);
                    of.busy = true;
                    return;
                }
                Err(why) => format!("{CHANGED}its scenarios cannot run: {why}"),
            },
        };
        of.notes.push(words);
        of.busy = true;
    }

    /// `Err` with what to say where fewer copies than the floor have answered
    /// for five minutes.
    fn answers(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        copies: &Copies,
        remembers: &Remembers,
    ) -> Result<(), String> {
        let least = floor(service.at_once);
        let since = remembers.answered.unwrap_or(remembers.first);
        if copies.ready >= least || later(since, COPIES_WITHIN) > self.now {
            return Ok(());
        }
        let because = match (&copies.waits, copies.there, self.unapplied) {
            (Some(waits), ..) => capital(&waits.what),
            (None, false, Some(why)) => format!("Nothing of it is on the cluster: {why}"),
            (None, false, None) => {
                "Nothing of it is on the cluster. Ops look at why Argo CD has not applied tenir-services"
                    .to_owned()
            }
            (None, true, _) => format!(
                "Kubernetes starts a copy again that does not answer, and {} reads in their logs why",
                service.workload.team
            ),
        };
        let wanted = copies.wanted.max(least);
        Err(format!(
            "{} on {}, and there have been too few since {}. {because}",
            of_wanted(copies.ready, wanted),
            version.ready,
            clock(since, self.now)
        ))
    }

    /// Whether what a version that serves promises holds, by its last proof
    /// and the rounds since, and what to say of that.
    fn judged(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        proven: &Proven,
        rounds: &[Round],
        shown: &Shown,
    ) -> (bool, String) {
        let team = &service.workload.team;
        if !proven.passed {
            return (
                false,
                format!(
                    "its team asks more of it than it does: {}. It goes on serving, and Tenir runs its scenarios again once {team} accepts a change of its file",
                    failed_words(proven)
                ),
            );
        }
        let is_now = proven.promise == version.promise.digest();
        let scheduled = scheduled(version);
        if is_now && scheduled.is_empty() {
            return (
                true,
                format!(
                    "no scenario runs on the cadence, so only {} says so",
                    version.ready
                ),
            );
        }
        let stands = stand(proven, rounds, &version.id, is_now.then_some(&scheduled));
        let counted =
            |r: &&Round| r.version == version.id && r.promise == proven.promise && r.told();
        let last = rounds.iter().rfind(counted).map(|r| r.at);
        let last = last.unwrap_or(proven.finished).max(proven.finished);
        let broken: Vec<String> = stands
            .iter()
            .filter(|s| !s.holds())
            .map(|s| {
                let why = s.why.as_ref().map(|why| format!(" ({why})"));
                format!(
                    "{} passed {} of its last {} rounds, and {} have to pass{}",
                    s.scenario,
                    s.passed,
                    s.of,
                    s.needed,
                    why.unwrap_or_default()
                )
            })
            .collect();
        if !broken.is_empty() {
            return (
                false,
                format!(
                    "{}, the last at {}. It goes on serving, and is kept again once enough rounds pass: {team} looks at why they do not",
                    broken.join("; "),
                    clock(last, self.now)
                ),
            );
        }
        // Any round of the version says that its schedule runs, and one that
        // has just begun to run has all of its time.
        let told = rounds
            .iter()
            .filter(|r| r.version == version.id && r.told());
        let told = told.map(|r| r.at).max();
        let mut schedules = shown.schedules.iter();
        let began = schedules
            .find(|s| name(&s.metadata) == schedule_name(service))
            .and_then(|s| s.metadata.creation_timestamp.as_ref())
            .and_then(rounds::time);
        let checked = told.max(began).max(Some(proven.finished));
        let checked = checked.unwrap_or(proven.finished);
        let within = Duration::from_secs(every(service).seconds()) * UNCHECKED_TIMES;
        if later(checked, within.max(UNCHECKED_LEAST)) < self.now {
            let why = unchecked(service, shown)
                .map(|waits| waits.what)
                .or_else(|| {
                    let untold = rounds.iter().rfind(|r| r.version == version.id)?;
                    let JobSaid::Nothing(why) = &untold.said else {
                        return None;
                    };
                    Some(format!("its last round told nothing: {why}"))
                })
                .unwrap_or_else(|| {
                    format!(
                        "no round has ended since, and the cluster does not say why. Ops look at the CronJob {} in {}",
                        schedule_name(service),
                        services_namespace(team)
                    )
                });
            return (
                false,
                format!("not checked since {}: {why}", clock(checked, self.now)),
            );
        }
        (true, held_words(&stands, last, self.now))
    }

    /// Has the proofs go that are over, or that were of something else.
    fn cleans(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        shown: &Shown,
        of: &mut Of,
    ) {
        let w = &service.workload;
        let last = evidence::last(self.record, self.cluster, w, &version.id);
        let next = last.as_ref().map_or(0, |last| last.number) + 1;
        let next = proof_name(service, version, next);
        let digest = version.promise.digest();
        let opens = version.phase == ServicePhase::Proving;
        for job in &shown.jobs {
            let meta = &job.metadata;
            if label(meta, CHECKS_LABEL) != w.name.as_str()
                || label(meta, JOB_LABEL) != PROOF_JOB
                || meta.deletion_timestamp.is_some()
            {
                continue;
            }
            let is_older = opens && made(job).is_some_and(|at| at < service.placed_at);
            if name(meta) != next || label(meta, PROMISE_LABEL) != digest || is_older {
                of.does.push(Do::Clean(name(meta).to_owned()));
            }
        }
    }

    fn view(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        found: &Copies,
        shown: &Shown,
        of: &Of,
    ) -> ServiceView {
        let w = &service.workload;
        let rounds = rounds(&shown.jobs, &shown.pods, w.name.as_str());
        let last = evidence::last(self.record, self.cluster, w, &version.id);
        let serves = version.phase == ServicePhase::Serving;
        let stands = match last.filter(|last| serves && last.promise == version.promise.digest()) {
            Some(proven) => stand(&proven, &rounds, &version.id, None),
            None => Vec::new(),
        };
        let told = rounds.iter().rfind(|r| r.version == version.id && r.told());
        ServiceView {
            ready: found.ready,
            wanted: found.wanted,
            at_least: version.at_least,
            at_most: version.at_most,
            versions: service
                .versions
                .iter()
                .map(|v| {
                    let copies = copies(service, v, self.charter, shown, self.now);
                    VersionView {
                        id: v.id.clone(),
                        phase: v.phase.as_str().to_owned(),
                        ready: copies.ready,
                        wanted: copies.wanted,
                    }
                })
                .collect(),
            rounds: stands.into_iter().map(RoundsView::from).collect(),
            last_round: told.map(|r| r.at.to_string()),
            waits: found.waits.clone().or_else(|| {
                (of.state == WorkloadState::Unmet && serves)
                    .then(|| unchecked(service, shown))
                    .flatten()
            }),
        }
    }
}

impl From<Stands> for RoundsView {
    fn from(of: Stands) -> Self {
        Self {
            scenario: of.scenario,
            passed: of.passed,
            of: of.of,
            needed: of.needed,
        }
    }
}

/// Whether fewer copies answer than a proof is started with.
fn copies_are_few(service: &PlacedService, version: &ServiceVersion, shown: &Shown) -> bool {
    let called = tenir_packs::render::service::version_name(service, version);
    let mut all = shown.deployments.iter();
    let found = all.find(|d| name(&d.metadata) == called);
    let ready = found
        .and_then(|d| d.status.as_ref())
        .and_then(|s| s.ready_replicas);
    u32::try_from(ready.unwrap_or(0)).unwrap_or(0) < floor(service.at_once)
}

/// The scenarios of a version that run on its schedule.
fn scheduled(version: &ServiceVersion) -> BTreeSet<&str> {
    let Ok(plan) = Plan::of(&version.promise) else {
        return BTreeSet::new();
    };
    let on: BTreeSet<String> = plan.round(true).map(|s| s.name.to_string()).collect();
    let names = version.promise.scenarios.keys().map(Name::as_str);
    names.filter(|name| on.contains(*name)).collect()
}

/// How often the scenarios of a service run.
fn every(service: &PlacedService) -> values::Duration {
    let written = service.check_every.clone();
    written.unwrap_or_else(|| {
        values::Duration::parse(CHECK_EVERY_DEFAULT)
            .unwrap_or_else(|e| unreachable!("the default is a duration: {e}"))
    })
}

/// That every scenario holds, by its last rounds.
fn held_words(stands: &[Stands], last: Timestamp, now: Timestamp) -> String {
    let last = clock(last, now);
    let same = stands
        .windows(2)
        .all(|two| (two[0].passed, two[0].of) == (two[1].passed, two[1].of));
    let names: Vec<&str> = stands.iter().map(|s| s.scenario.as_str()).collect();
    match stands {
        [] => format!("its scenarios passed at {last}"),
        [one] => format!(
            "{} passed {} of its last {} rounds, the last at {last}",
            one.scenario, one.passed, one.of
        ),
        [one, ..] if same && stands.len() <= 3 => format!(
            "{} each passed {} of their last {} rounds, the last at {last}",
            listed(&names),
            one.passed,
            one.of
        ),
        all if all.len() <= 3 => {
            let each: Vec<String> = all
                .iter()
                .map(|s| format!("{} passed {} of its last {}", s.scenario, s.passed, s.of))
                .collect();
            format!("{} rounds, the last at {last}", listed(&each))
        }
        [one, ..] => format!(
            "each of its {} scenarios passed {} or more of its last {} rounds, the last at {last}",
            stands.len(),
            one.needed,
            one.of
        ),
    }
}

/// A caller as a sentence names it.
fn caller_words(caller: &Caller) -> String {
    match caller {
        Caller::Namespace(namespace) => format!("every pod of the namespace `{namespace}`"),
        caller => format!("`{caller}`"),
    }
}

/// `text` as the start of a sentence, where it begins with a word.
fn capital(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + chars.as_str()
}

pub(super) fn is_service(dir: &WorkloadDir) -> bool {
    dir.workload.workload_type == WorkloadType::Service
}

/// What a file that nobody can accept yet still lacks.
pub(super) fn declared_words(dir: &WorkloadDir) -> Option<String> {
    let scenarios = dir.scenarios.len();
    let declared = dir.workload.completeness(scenarios) == Completeness::Declared;
    declared.then(|| {
        format!(
            "its file still misses {}",
            dir.workload.missing(scenarios).join(", ")
        )
    })
}

pub(super) fn gone_words(cluster: &Name) -> String {
    format!(
        "its file is gone from the record. Tenir does not take a service off yet, so it stays on {cluster} as it is"
    )
}
