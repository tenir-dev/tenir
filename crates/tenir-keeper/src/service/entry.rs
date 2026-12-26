// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The entry of a service in the platform file, from its accepted file: as it
//! comes, and as it follows the file later without another version.

use std::collections::BTreeSet;

use tenir_record::agent::Caller;
use tenir_record::service::{PlacedService, Scaling, ServiceVersion};
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::workload::Workload;

/// How many copies of a service run at the least: two, so that one can be
/// replaced while another answers, or the one that its file allows.
pub fn floor(at_once: u32) -> u32 {
    at_once.clamp(1, 2)
}

/// The entry of an accepted service that is not on the platform, or whose only
/// version has served nobody yet, with the version that its file asks for.
pub fn comes(
    w: &WorkloadRef,
    file: &Workload,
    asked: &ServiceVersion,
    scaling: Option<Scaling>,
    placed_at: Timestamp,
) -> PlacedService {
    let serve = file.service.as_ref().map(|s| &s.serve);
    PlacedService {
        workload: w.clone(),
        callers: serve.map(|s| s.callers.clone()).unwrap_or_default(),
        at_once: asked.at_most,
        check_every: serve.and_then(|s| s.check_every.clone()),
        scaling,
        versions: vec![asked.clone()],
        leaving: false,
        placed_at,
    }
}

/// How the entry of a service follows its file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Follows {
    pub entry: PlacedService,
    /// What changes, as the text of the change lists it.
    pub what: Vec<String>,
    /// The callers that the file no longer names.
    pub dropped: Vec<Caller>,
}

/// What `file` changes of `service` while its version stays, if anything. The
/// callers, the most copies and how often it is checked are the service's own
/// and always follow. The size of a copy, its hosts and what it promises
/// belong to a version, so they follow only where the file still asks for the
/// one that is there: `asked` is that.
pub fn follows(
    service: &PlacedService,
    file: &Workload,
    asked: Option<&ServiceVersion>,
    scaling: Option<Scaling>,
) -> Option<Follows> {
    let serve = &file.service.as_ref()?.serve;
    let at_once = file.allocation.as_ref()?.at_once;
    let mut entry = service.clone();
    let mut what = Vec::new();
    let mut dropped = Vec::new();
    let set = |callers: &[Caller]| callers.iter().cloned().collect::<BTreeSet<Caller>>();
    if set(&serve.callers) != set(&service.callers) {
        let not_in = |of: &[Caller], those: &[Caller]| -> Vec<Caller> {
            of.iter().filter(|c| !those.contains(c)).cloned().collect()
        };
        for caller in not_in(&serve.callers, &service.callers) {
            what.push(format!("`{caller}` may call it"));
        }
        dropped = not_in(&service.callers, &serve.callers);
        for caller in &dropped {
            what.push(format!("`{caller}` may no longer call it"));
        }
        entry.callers.clone_from(&serve.callers);
    }
    if at_once != service.at_once {
        what.push(format!(
            "it may have {at_once} copies at once, and had {}",
            service.at_once
        ));
        entry.at_once = at_once;
        for version in &mut entry.versions {
            version.at_least = floor(at_once);
            version.at_most = at_once;
        }
    }
    if serve.check_every != service.check_every {
        what.push(format!("its scenarios run every {}", serve.check_every()));
        entry.check_every.clone_from(&serve.check_every);
    }
    let its = asked.and_then(|asked| {
        let mut versions = entry.versions.iter_mut();
        Some((asked, versions.find(|v| v.id == asked.id)?))
    });
    if let Some((asked, version)) = its {
        if (&asked.cpu, &asked.memory) != (&version.cpu, &version.memory) {
            what.push(format!(
                "one copy gets {} CPU and {}, and had {} and {}. Its copies are replaced one at a time, a new one first",
                asked.cpu.as_str(),
                asked.memory.as_str(),
                version.cpu.as_str(),
                version.memory.as_str()
            ));
            version.cpu.clone_from(&asked.cpu);
            version.memory.clone_from(&asked.memory);
        }
        if asked.hosts != version.hosts {
            let hosts: Vec<String> = asked.hosts.iter().map(|h| format!("`{h}`")).collect();
            what.push(if hosts.is_empty() {
                "it may call no host outside the cluster any more".to_owned()
            } else {
                format!("the hosts that it may call are {}", hosts.join(", "))
            });
            version.hosts.clone_from(&asked.hosts);
        }
        if asked.promise != version.promise {
            what.push(
                "what it promises, by its scenarios, `pass` or `serve.answerWithin`: Tenir runs the scenarios against the version that is there, and its last verdict stands until they are over"
                    .to_owned(),
            );
            version.promise.clone_from(&asked.promise);
        }
    }
    if what.is_empty() {
        return None;
    }
    entry.scaling = scaling;
    Some(Follows {
        entry,
        what,
        dropped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::tests::{checkout, record};
    use tenir_record::charter::WorkloadType;
    use tenir_record::values::{AnswerTime, Duration, Quantity};

    fn file() -> Workload {
        let (record, _) = record();
        let dir = record.workloads.into_values().next().unwrap();
        assert_eq!(dir.workload.workload_type, WorkloadType::Service);
        dir.workload
    }

    #[test]
    fn an_entry_that_is_as_its_file_says_changes_nothing() {
        let service = checkout();
        let asked = service.versions[0].clone();
        // Another order of the callers is no change, and neither is what the
        // cluster can do by now.
        let mut file = file();
        file.service.as_mut().unwrap().serve.callers.reverse();
        assert_eq!(
            follows(&service, &file, Some(&asked), Some(Scaling::Fixed)),
            None
        );
    }

    #[test]
    fn what_is_the_service_s_own_follows_beside_another_version() {
        let service = checkout();
        let mut asked = service.versions[0].clone();
        asked.port = 9090;
        asked.id = asked.computed_id();
        asked.cpu = Quantity::parse("1").unwrap();
        asked.promise.answer_within = AnswerTime::parse("1s").unwrap();
        let mut file = file();
        let serve = &mut file.service.as_mut().unwrap().serve;
        serve.callers.remove(0);
        serve.check_every = Some(Duration::parse("5m").unwrap());
        file.allocation.as_mut().unwrap().at_once = 1;

        let found = follows(&service, &file, Some(&asked), None).unwrap();
        assert_eq!(found.dropped.len(), 1);
        assert_eq!(found.what.len(), 3, "{:#?}", found.what);
        let mut wanted = service.clone();
        wanted.callers.remove(0);
        wanted.check_every = Some(Duration::parse("5m").unwrap());
        wanted.at_once = 1;
        // The version keeps what it runs by, its size and its promise.
        (wanted.versions[0].at_least, wanted.versions[0].at_most) = (1, 1);
        assert_eq!(found.entry, wanted);
    }

    #[test]
    fn the_version_that_the_file_asks_for_follows_it() {
        let service = checkout();
        let mut asked = service.versions[0].clone();
        asked.cpu = Quantity::parse("1").unwrap();
        asked.hosts.clear();
        asked.promise.answer_within = AnswerTime::parse("1s").unwrap();
        // Of these the version says where it is by itself.
        asked.phase = tenir_record::service::ServicePhase::Proving;
        let found = follows(&service, &file(), Some(&asked), None).unwrap();
        let version = &found.entry.versions[0];
        assert_eq!(version.phase, service.versions[0].phase);
        assert_eq!(version.promise, asked.promise);
        assert_eq!(version.cpu, asked.cpu);
        assert!(version.hosts.is_empty() && found.dropped.is_empty());
        assert_eq!(found.what.len(), 3, "{:#?}", found.what);
    }
}
