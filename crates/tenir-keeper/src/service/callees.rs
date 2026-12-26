// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The services that a service may call: those that list it as a caller. Its
//! scenarios may need their answers, so a first proof waits until they are
//! open, and one that failed without them runs again once one of them is.
//!
//! None waits for a service that is not on its way any more, nor for long for
//! one whose copies do not come up, and two that call each other, over any
//! number of others, do not wait for each other.

use std::collections::BTreeSet;
use std::time::Duration;

use tenir_charter::service::version_asked;
use tenir_packs::render::service::version_name;
use tenir_record::agent::Caller;
use tenir_record::charter::WorkloadType;
use tenir_record::service::{PlacedService, ServicePhase, ServiceVersion};
use tenir_record::snapshot::WorkloadDir;
use tenir_record::values::{Timestamp, WorkloadRef};

use super::copies::copies;
use super::evidence::{self, Proven};
use super::leads::{Lead, Look, declared_words, is_service, later};
use super::rounds::{name, time};

/// How long a service waits for the copies of another that it may call.
const COMES_UP_WITHIN: Duration = Duration::from_secs(15 * 60);

/// How long after its address the policy that lets the callers of a service in,
/// and the copies behind the address, are there on every node.
const SETTLES: Duration = Duration::from_secs(30);

impl Look<'_> {
    fn placed_as(&self, w: &WorkloadRef) -> Option<&PlacedService> {
        self.platform.services.iter().find(|s| s.workload == *w)
    }

    /// The accepted services that list `w` as a caller.
    fn callees(&self, w: &WorkloadRef) -> impl Iterator<Item = (&WorkloadRef, &WorkloadDir)> {
        let caller = Caller::Workload(w.clone());
        let is_one = move |dir: &WorkloadDir| {
            let service = dir.workload.service.as_ref();
            service.is_some_and(|s| s.serve.callers.contains(&caller))
        };
        self.record.workloads.iter().filter(move |(callee, dir)| {
            *callee != w && is_service(dir) && declared_words(dir).is_none() && is_one(dir)
        })
    }

    /// Whether the record has a version of `w` serve its callers.
    fn serves_by_the_record(&self, w: &WorkloadRef) -> bool {
        let placed = self.placed_as(w);
        let mut versions = placed.into_iter().flat_map(|s| &s.versions);
        versions.any(|v| v.phase == ServicePhase::Serving)
    }

    /// Whether the callers of `w` get an answer: the record has it serve, and
    /// what lets them in has come to the cluster. The record decides alone
    /// where the cluster cannot be read.
    fn is_open(&self, w: &WorkloadRef) -> bool {
        self.serves_by_the_record(w)
            && match self.shown.get(&w.team) {
                Some(Ok(_)) => self.opened_at(w).is_some_and(|at| at <= self.now),
                Some(Err(_)) | None => true,
            }
    }

    /// Whether the accepted service `w` is not open yet and Tenir still brings
    /// it there: it can be placed and nobody closed that change, or it is
    /// placed, did not fail its proof for good, was not stopped, and its copies
    /// came up in time. One whose file asks for something else by now begins
    /// again.
    fn is_on_its_way(&self, w: &WorkloadRef, dir: &WorkloadDir) -> bool {
        let Ok(asked) = version_asked(self.charter, w, dir) else {
            return false;
        };
        if self.is_open(w) || self.unapplied.is_some() {
            return false;
        }
        let placed = self.placed_as(w);
        if self.serves_by_the_record(w) {
            // Its address comes with the next sync, or something is wrong with
            // that, and nobody waits for it for ever.
            let mut versions = placed.into_iter().flat_map(|s| &s.versions);
            let proven = versions
                .find(|v| v.phase == ServicePhase::Serving)
                .and_then(|v| evidence::last(self.record, self.cluster, w, &v.id))
                .map(|proven| proven.finished);
            let since = proven.or_else(|| self.first_seen.get(w).copied());
            return since.is_none_or(|since| later(since, COMES_UP_WITHIN) > self.now);
        }
        let Some((service, version)) = placed.and_then(|s| Some((s, s.versions.first()?))) else {
            let kind = WorkloadType::Service;
            let declined = |lead: &Lead| self.declined.contains(&lead.branch);
            return self.charter.allows(kind, kind.sandbox())
                && self.taken.get(&w.team) != Some(&Ok(true))
                && !declined(&self.place(w, dir, &asked, None, None));
        };
        let moves_on = asked.id != version.id || asked.promise != version.promise;
        if moves_on {
            let lead = self.place(w, dir, &asked, Some(version), None);
            return !self.declined.contains(&lead.branch);
        }
        !version.stopped
            && self.failed_for_good(service, version).is_none()
            && !self.is_late(service, version)
    }

    /// Whether the copies of `version`, which serves nobody yet, have not come
    /// up for so long that nobody waits for it any more.
    fn is_late(&self, service: &PlacedService, version: &ServiceVersion) -> bool {
        let w = &service.workload;
        let Some(Ok(shown)) = self.shown.get(&w.team) else {
            return false;
        };
        let found = copies(service, version, self.charter, shown, self.now);
        if found.ready >= version.at_least {
            return false;
        }
        // Its entry was written when the change that places it was opened,
        // which may be long before that merged.
        let called = version_name(service, version);
        let mut all = shown.deployments.iter();
        let came = all
            .find(|d| name(&d.metadata) == called)
            .and_then(|d| d.metadata.creation_timestamp.as_ref())
            .and_then(time);
        let since = came.or_else(|| self.first_seen.get(w).copied());
        since.is_some_and(|since| later(since, COMES_UP_WITHIN) <= self.now)
    }

    /// The services that the first proof of `w` waits for.
    pub(super) fn waits_for(&self, w: &WorkloadRef) -> Vec<&WorkloadRef> {
        let callees = self.callees(w);
        let on_their_way = callees.filter(|(callee, dir)| self.is_on_its_way(callee, dir));
        on_their_way
            .map(|(callee, _)| callee)
            .filter(|callee| !self.comes_back_to(w, callee))
            .collect()
    }

    /// Whether `from` waits for `w`, by itself or by those that it waits for.
    fn comes_back_to(&self, w: &WorkloadRef, from: &WorkloadRef) -> bool {
        let mut seen = BTreeSet::from([from]);
        let mut next = vec![from];
        while let Some(one) = next.pop() {
            for (callee, dir) in self.callees(one) {
                if callee == w {
                    return true;
                }
                if self.is_on_its_way(callee, dir) && seen.insert(callee) {
                    next.push(callee);
                }
            }
        }
        false
    }

    /// The services that `w` may call and that are not open.
    pub(super) fn not_open(&self, w: &WorkloadRef) -> Vec<&WorkloadRef> {
        let callees = self.callees(w).map(|(callee, _)| callee);
        callees.filter(|callee| !self.is_open(callee)).collect()
    }

    /// The last proof of `version`, which serves nobody yet, where that failed
    /// and nothing has it run again: what it promises is the same, and no
    /// service that it may call has opened since the proof began.
    pub(super) fn failed_for_good(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
    ) -> Option<Proven> {
        let w = &service.workload;
        let last = evidence::last(self.record, self.cluster, w, &version.id)?;
        let is_of_now = last.promise == version.promise.digest()
            // One from before it was placed is of an earlier stay of it.
            && last.started >= service.placed_at;
        let opened_since = || {
            let mut opened = self
                .callees(w)
                .filter_map(|(callee, _)| self.opened_at(callee));
            opened.any(|at| at > last.started && at <= self.now)
        };
        (is_of_now && !last.passed && !opened_since()).then_some(last)
    }

    /// From when the callers of `w` get an answer, if it serves: its address
    /// came to the cluster with the change that opened it, and what lets them
    /// in a moment later.
    fn opened_at(&self, w: &WorkloadRef) -> Option<Timestamp> {
        if !self.serves_by_the_record(w) {
            return None;
        }
        let shown = self.shown.get(&w.team)?.as_ref().ok()?;
        let mut addresses = shown.addresses.iter();
        let address = addresses.find(|a| name(&a.metadata) == w.name.as_str())?;
        let came = address
            .metadata
            .creation_timestamp
            .as_ref()
            .and_then(time)?;
        Some(later(came, SETTLES))
    }
}
