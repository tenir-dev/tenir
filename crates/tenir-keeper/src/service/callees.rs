// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The services that a service may call: those that list it as a caller. Its
//! scenarios may need their answers, so a first proof waits until they are
//! open, and one that failed without them runs again once one of them is.
//!
//! None waits for a service that is not on its way any more, and two that call
//! each other, over any number of others, do not wait for each other.

use std::collections::BTreeSet;

use tenir_packs::render::service::checks::schedule_name;
use tenir_record::agent::Caller;
use tenir_record::service::{PlacedService, ServicePhase, ServiceVersion};
use tenir_record::snapshot::WorkloadDir;
use tenir_record::values::{Timestamp, WorkloadRef};

use super::asked::version_asked;
use super::evidence::{self, Proven};
use super::leads::{Look, declared_words, is_service};
use super::rounds::{name, time};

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

    fn is_open(&self, w: &WorkloadRef) -> bool {
        let placed = self.placed_as(w);
        let mut versions = placed.into_iter().flat_map(|s| &s.versions);
        versions.any(|v| v.phase == ServicePhase::Serving)
    }

    /// Whether the accepted service `w` is not open yet and Tenir still brings
    /// it there: it did not fail its proof for good, and was not stopped, or
    /// its file asks for something else by now.
    fn is_on_its_way(&self, w: &WorkloadRef, dir: &WorkloadDir) -> bool {
        if self.is_open(w) {
            return false;
        }
        let placed = self.placed_as(w);
        let Some((service, version)) = placed.and_then(|s| Some((s, s.versions.first()?))) else {
            return true;
        };
        let Ok(asked) = version_asked(self.charter, w, dir) else {
            return false;
        };
        let moves_on = asked.id != version.id || asked.promise != version.promise;
        moves_on || (!version.stopped && self.failed_for_good(service, version).is_none())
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
            opened.any(|at| at > last.started)
        };
        (is_of_now && !last.passed && !opened_since()).then_some(last)
    }

    /// When the service `w` was opened, if it is open and was proven: at the
    /// end of the proof that opened it, or once its schedule came to the
    /// cluster, which is with the same change and may be much later.
    fn opened_at(&self, w: &WorkloadRef) -> Option<Timestamp> {
        let service = self.placed_as(w)?;
        let mut versions = service.versions.iter();
        let version = versions.find(|v| v.phase == ServicePhase::Serving)?;
        let proofs = evidence::all(self.record, self.cluster, w, &version.id);
        let proven = proofs
            .into_iter()
            .find(|proven| proven.passed && proven.started >= service.placed_at)?;
        let shown = self
            .shown
            .get(&w.team)
            .and_then(|shown| shown.as_ref().ok());
        let mut schedules = shown.into_iter().flat_map(|shown| &shown.schedules);
        let scheduled = schedules
            .find(|s| name(&s.metadata) == schedule_name(service))
            .and_then(|s| s.metadata.creation_timestamp.as_ref())
            .and_then(time);
        scheduled.max(Some(proven.finished))
    }
}
