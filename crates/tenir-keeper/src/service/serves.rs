// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A version that its callers reach: whether the service is kept, and what the
//! status says of it.
//!
//! It is kept while enough copies answer and what it promises holds by its last
//! proof and the rounds since. A proof that failed after its team asked more of
//! it stands until every scenario that failed has as many later rounds as the
//! rule looks back over, and they hold it.

use std::time::Duration;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use tenir_packs::render::service::checks::schedule_name;
use tenir_packs::render::service::services_namespace;
use tenir_record::service::{PlacedService, ServicePhase, ServiceVersion};
use tenir_record::values::Timestamp;

use super::copies::{Copies, copies, unchecked};
use super::entry::floor;
use super::evidence::{self, Proven};
use super::leads::{
    Look, Of, Remembers, clock, counted, every, failed_words, later, listed, of_wanted, scheduled,
};
use super::on_cluster::Shown;
use super::proofs::Proof;
use super::rounds::{self, Round, Stands, name, rounds, stand};
use super::view::{RoundsView, ServiceView, VersionView};
use crate::service_proof::JobSaid;
use crate::state::WorkloadState;

/// For how long fewer copies than the floor may answer before the service is
/// unmet, so that a drained node or a replaced copy does not turn it.
pub(super) const COPIES_WITHIN: Duration = Duration::from_secs(5 * 60);

/// The least time without a round that told anything before a service counts as
/// not checked, however often it is.
const UNCHECKED_LEAST: Duration = Duration::from_secs(10 * 60);
/// How many times `checkEvery` may pass without one.
const UNCHECKED_TIMES: u32 = 3;

impl Look<'_> {
    /// A version that its callers reach.
    pub(super) fn serves(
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
            .map(|proven| self.judged(service, version, proven, &rounds, shown, remembers));
        let (kept, promise) = match &judged {
            Some(judged) => judged.clone(),
            None if has_scenarios => (true, "its first scenarios have not passed yet".to_owned()),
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
            self.proves_again(service, version, copies, shown, remembers, &mut of);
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
        copies: &Copies,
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
                    format!("its scenarios did not pass: {}", failed_words(proven, None))
                };
                format!("{CHANGED}{came}")
            }
            Proof::Runs { since, waits } => match waits {
                Some(why) => format!("{CHANGED}its scenarios have not started yet: {why}"),
                None => format!("{CHANGED}{}", self.runs_words(version, Some(*since))),
            },
            Proof::Untold { .. } | Proof::Leaves | Proof::NotOurs(_) => {
                format!("{CHANGED}{}", self.retries(service, &proof, of))
            }
            Proof::Due(_) if copies.ready < floor(service.at_once) => {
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
    pub(super) fn answers(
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
        remembers: &Remembers,
    ) -> (bool, String) {
        let is_now = proven.promise == version.promise.digest();
        let scheduled = scheduled(version);
        let on = is_now.then_some(&scheduled);
        let stands = stand(proven, rounds, &version.id, on);
        if let Some(why) = self.falls_short(service, version, proven, &stands) {
            return (false, why);
        }
        if is_now && scheduled.is_empty() {
            return (
                true,
                format!(
                    "no scenario runs on the cadence, so only {} says so",
                    version.ready
                ),
            );
        }
        let stands: Vec<Stands> = stands
            .into_iter()
            .filter(|s| on.is_none_or(|on| on.contains(s.scenario.as_str())))
            .collect();
        let counted =
            |r: &&Round| r.version == version.id && r.promise == proven.promise && r.told();
        let last = rounds.iter().rfind(counted).map(|r| r.at);
        let last = last.unwrap_or(proven.finished).max(proven.finished);
        let broken: Vec<String> = stands.iter().filter(|s| !s.holds()).map(short_of).collect();
        if !broken.is_empty() {
            return (
                false,
                format!(
                    "{}, the last at {}. It goes on serving, and is kept again once enough rounds pass: {} looks at why they do not",
                    broken.join("; "),
                    clock(last, self.now),
                    service.workload.team
                ),
            );
        }
        // What it promised before is on no schedule any more, and that verdict
        // stands until the new proof is over.
        if is_now
            && let Some(why) = self.unchecked(service, version, proven, rounds, shown, remembers)
        {
            return (false, why);
        }
        (true, held_words(&stands, last, self.now))
    }

    /// Why the last proof does not count for the service, if it failed and that
    /// still stands. It ends for a scenario once as many later rounds as the
    /// rule looks back over hold the rule.
    fn falls_short(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        proven: &Proven,
        stands: &[Stands],
    ) -> Option<String> {
        let failed = stands.iter().filter(|s| {
            let of = proven.scenarios.get(&s.scenario);
            of.is_some_and(|of| !of.passed && !(s.since >= of.rule.runs && s.holds()))
        });
        let failed: Vec<&str> = failed.map(|s| s.scenario.as_str()).collect();
        if failed.is_empty() {
            return None;
        }
        let scheduled = scheduled(version);
        let (rounds, proofs): (Vec<&str>, Vec<&str>) =
            failed.iter().partition(|name| scheduled.contains(*name));
        let team = &service.workload.team;
        let mut then = Vec::new();
        if !rounds.is_empty() {
            let rule = proven.scenarios[rounds[0]].rule;
            then.push(format!(
                "It is kept again once {} {} {rule} later rounds",
                listed(&rounds),
                if rounds.len() == 1 { "passes" } else { "pass" }
            ));
        }
        if !proofs.is_empty() {
            then.push(format!(
                "{} runs in proofs alone, so this stands until {team} changes serve.answerWithin, pass, the scenarios or the version",
                listed(&proofs)
            ));
        }
        Some(format!(
            "its team asks more of it than it does: {}. It goes on serving. {}",
            failed_words(proven, Some(&failed)),
            then.join(". ")
        ))
    }

    /// Since when nothing checked the service, and why, where that is too long
    /// ago for a service that is checked as often.
    fn unchecked(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        proven: &Proven,
        rounds: &[Round],
        shown: &Shown,
        remembers: &Remembers,
    ) -> Option<String> {
        let told = rounds
            .iter()
            .filter(|r| r.version == version.id && r.promise == proven.promise && r.told());
        let told = told.map(|r| r.at).max();
        let last = told.unwrap_or(proven.finished).max(proven.finished);
        // A schedule that has just come, or that was just given another
        // cadence, has all of its time.
        let mut schedules = shown.schedules.iter();
        let schedule = schedules.find(|s| name(&s.metadata) == schedule_name(service));
        let written = schedule.and_then(|s| written_at(&s.metadata));
        let since = written.max(remembers.cadence_since()).max(Some(last))?;
        let within = Duration::from_secs(every(service).seconds()) * UNCHECKED_TIMES;
        if later(since, within.max(UNCHECKED_LEAST)) >= self.now {
            return None;
        }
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
                    services_namespace(&service.workload.team)
                )
            });
        Some(format!(
            "not checked since {}: {why}",
            clock(last, self.now)
        ))
    }

    pub(super) fn view(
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
            Some(proven) => stand(&proven, &rounds, &version.id, Some(&scheduled(version))),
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

/// When what `meta` is of was written last, as its managers noted it. What only
/// its status had is none of that.
fn written_at(meta: &ObjectMeta) -> Option<Timestamp> {
    let managers = meta.managed_fields.iter().flatten();
    let written = managers
        .filter(|entry| entry.subresource.as_deref().unwrap_or_default().is_empty())
        .filter_map(|entry| entry.time.as_ref().and_then(rounds::time));
    written
        .max()
        .max(meta.creation_timestamp.as_ref().and_then(rounds::time))
}

/// That a scenario passed too few of its last rounds.
fn short_of(stands: &Stands) -> String {
    let why = stands.why.as_ref().map(|why| format!(" ({why})"));
    format!(
        "{} passed {} of its last {} rounds, and {} have to pass{}",
        stands.scenario,
        stands.passed,
        stands.of,
        stands.needed,
        why.unwrap_or_default()
    )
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

/// `text` as the start of a sentence, where it begins with a word.
fn capital(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + chars.as_str()
}
