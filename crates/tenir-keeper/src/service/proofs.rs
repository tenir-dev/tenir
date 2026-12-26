// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Where the proof of a version is: what the changelog holds of it, what an
//! open change of Tenir's says, and what its Job on the cluster has come to.
//!
//! What a proof came to opens a service to its callers. So a Job counts only
//! when it is the one that Tenir would start, by its labels, its account, its
//! image, its arguments and its scenarios, and an entry on the head of an open
//! change only when nobody but Tenir pushed there.

use k8s_openapi::api::batch::v1::Job;
use tenir_charter::service::proof_stem;
use tenir_packs::render::service::checks::{
    CHECKS_LABEL, JOB_LABEL, PROMISE_LABEL, PROOF_JOB, proof_job, proof_name,
};
use tenir_packs::render::service::{TEAM_LABEL, VERSION_LABEL, services_namespace};
use tenir_record::service::{PlacedService, ServicePhase, ServiceVersion};
use tenir_record::values::Timestamp;
use tenir_record::{ChangelogEntry, Id};

use super::evidence::{self, Proven, Ran};
use super::leads::{Do, Look, Of, Remembers, clock, later, proof_words};
use super::on_cluster::Shown;
use super::rounds::{self, label, made, name};
use crate::checks::platform::{PullWait, judge, kubelet_cause};
use crate::checks::waits::{self, Seen};
use crate::service_proof::{JobSaid, Seen as Told};

/// Where the proof of a version against its promise is.
pub(super) enum Proof {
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
        job: Box<Job>,
    },
    /// An older Job of the same name goes first.
    Leaves,
    /// A Job that is not Tenir's has the name of the next one.
    NotOurs(String),
    /// The `nth` has to start.
    Due(u32),
}

/// Whose a Job is that has the name of a proof.
enum Whose {
    /// The very one that Tenir would start.
    Ours,
    /// Tenir's, for another promise or an earlier stay of the version.
    Old,
    Another,
}

/// The image of `reference` without its tag and its digest.
fn repository(reference: &str) -> &str {
    let named = reference.split('@').next().unwrap_or_default();
    match named.rsplit_once(':') {
        // A port is before the last part of the name.
        Some((name, tag)) if !tag.contains('/') => name,
        _ => named,
    }
}

/// Whether `job` has the shape of the proofs that Tenir starts: `like` is one.
/// Its image may be of another release of Tenir's, which started it before it
/// was upgraded.
fn has_the_shape(job: &Job, like: &Job) -> bool {
    let same = |key| label(&job.metadata, key) == label(&like.metadata, key);
    let labels = [
        "app.kubernetes.io/managed-by",
        TEAM_LABEL,
        CHECKS_LABEL,
        JOB_LABEL,
    ];
    let pod = |job: &Job| job.spec.as_ref().and_then(|s| s.template.spec.clone());
    let (Some(pod), Some(wanted)) = (pod(job), pod(like)) else {
        return false;
    };
    let ([one], [wanted_one]) = (&pod.containers[..], &wanted.containers[..]) else {
        return false;
    };
    let image = |of: &k8s_openapi::api::core::v1::Container| {
        repository(of.image.as_deref().unwrap_or_default()).to_owned()
    };
    labels.into_iter().all(same)
        && job
            .metadata
            .owner_references
            .iter()
            .flatten()
            .next()
            .is_none()
        && pod.init_containers.iter().flatten().next().is_none()
        && pod.service_account_name == wanted.service_account_name
        && one.name == wanted_one.name
        && one.command.iter().flatten().next().is_none()
        && one.env.iter().flatten().next().is_none()
        && one.env_from.iter().flatten().next().is_none()
        && image(one) == image(wanted_one)
}

/// Whether `job`, which has the shape of `like`, runs what that one does.
fn runs_the_same(job: &Job, like: &Job) -> bool {
    let pod = |job: &Job| job.spec.as_ref().and_then(|s| s.template.spec.clone());
    let plan = |job: &Job| {
        let volumes = pod(job).and_then(|p| p.volumes).unwrap_or_default();
        let maps = volumes
            .into_iter()
            .map(|v| v.config_map.map(|map| map.name));
        maps.collect::<Vec<_>>()
    };
    let arguments = |job: &Job| {
        let containers = pod(job).map(|p| p.containers).unwrap_or_default();
        let all = containers.into_iter().map(|c| c.args.unwrap_or_default());
        all.collect::<Vec<_>>()
    };
    let labels = like.metadata.labels.iter().flatten();
    labels
        .into_iter()
        .all(|(key, value)| label(&job.metadata, key) == value)
        && plan(job) == plan(like)
        && arguments(job) == arguments(like)
}

impl Look<'_> {
    /// Whose `job` is, which has the name of the proof `like`.
    fn whose(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        job: &Job,
        like: &Job,
    ) -> Whose {
        if !has_the_shape(job, like) {
            return Whose::Another;
        }
        let of_now = [VERSION_LABEL, PROMISE_LABEL]
            .iter()
            .all(|key| label(&job.metadata, key) == label(&like.metadata, key));
        let opens = version.phase == ServicePhase::Proving;
        let is_older = opens && made(job).is_some_and(|at| at < service.placed_at);
        if !of_now || is_older || job.metadata.deletion_timestamp.is_some() {
            Whose::Old
        } else if runs_the_same(job, like) {
            Whose::Ours
        } else {
            Whose::Another
        }
    }

    /// Where the proof of `version` against what it promises now is.
    pub(super) fn proof(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        shown: &Shown,
        remembers: &Remembers,
    ) -> Result<Proof, String> {
        let w = &service.workload;
        let last = evidence::last(self.record, self.cluster, w, &version.id);
        let number = last.as_ref().map_or(0, |last| last.number) + 1;
        let next = self.next_proof(service, version, number, shown, remembers)?;
        // One that passed opens the version in the change that records it, so
        // one that is over beside a version that serves nobody has failed, or
        // was for an earlier stay of it.
        let over = if version.phase == ServicePhase::Proving {
            self.failed_for_good(service, version)
        } else {
            last.filter(|last| last.promise == version.promise.digest())
        };
        Ok(match (next, over) {
            // What has begun is told to its end, whatever began it.
            (Some(next @ (Proof::Runs { .. } | Proof::Ended { .. })), _) => next,
            (_, Some(over)) => Proof::Over(over),
            (Some(next), None) => next,
            (None, None) => Proof::Due(number),
        })
    }

    /// The `number`th proof, if it has begun: as its Job on the cluster has it,
    /// or as Tenir wrote it into a change that is open.
    fn next_proof(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        number: u32,
        shown: &Shown,
        remembers: &Remembers,
    ) -> Result<Option<Proof>, String> {
        let written = self.written(service, version, number)?;
        let called = proof_name(service, version, number);
        let Some(job) = shown.jobs.iter().find(|j| name(&j.metadata) == called) else {
            return Ok(written);
        };
        let like = proof_job(service, version, number, self.image)?;
        match self.whose(service, version, job, &like) {
            Whose::Ours => {}
            Whose::Old => return Ok(written.or(Some(Proof::Leaves))),
            Whose::Another => return Ok(Some(Proof::NotOurs(called))),
        }
        let status = job.status.as_ref();
        let started = status.and_then(|s| s.start_time.as_ref());
        let started = started.and_then(rounds::time).or_else(|| made(job));
        let started = started.unwrap_or(self.now);
        let ended = rounds::ended(job).unwrap_or(self.now);
        let write = |passed: bool, seen: Option<&Told>| {
            let ran = Ran {
                workload: &service.workload,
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
        Ok(Some(match rounds::said(job, &shown.pods) {
            JobSaid::NotYet => Proof::Runs {
                since: started,
                waits: self.waits_to_start(service, job, shown),
            },
            // Its pod is gone, and the change that is open has what it said.
            JobSaid::Passed(None) if matches!(&written, Some(Proof::Ended { proven, .. }) if proven.passed) =>
            {
                return Ok(written);
            }
            JobSaid::Passed(seen) => write(true, seen.as_ref())?,
            JobSaid::Failed(seen) => write(false, Some(&seen))?,
            JobSaid::Nothing(_) if written.is_some() => return Ok(written),
            JobSaid::Nothing(why) => Proof::Untold {
                why,
                again: later(ended, remembers.pause(&called)),
                job: Box::new(job.clone()),
            },
        }))
    }

    /// The `number`th proof as an open change of Tenir's records it.
    fn written(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        number: u32,
    ) -> Result<Option<Proof>, String> {
        let id = format!("{}{number}", proof_stem(&service.workload, &version.id));
        let id = Id::new(id).map_err(|e| e.to_string())?;
        let key = (self.cluster.clone(), id);
        let digest = version.promise.digest();
        let mut entries = self.open.values().filter_map(|open| {
            let entry = open.changelog.get(&key)?;
            let proven = Proven::read(number, entry)?;
            (proven.promise == digest).then_some((entry, proven))
        });
        let found = entries.next();
        Ok(found.map(|(entry, proven)| Proof::Ended {
            entry: Box::new((key.1.clone(), entry.clone())),
            proven,
        }))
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
            let judged = |wait: PullWait| {
                let cause = kubelet_cause(&wait);
                let cause = judge(&wait.image, cause.as_deref());
                (wait, cause)
            };
            pulls.into_iter().map(judged).collect()
        })?;
        first.said.is_some().then(|| first.words())
    }

    /// The step that starts the `number`th proof, after `before`, what the
    /// status says until then.
    pub(super) fn starts(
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
    pub(super) fn runs_words(&self, version: &ServiceVersion, since: Option<Timestamp>) -> String {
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

    /// What is said of a proof that told nothing or that goes, with the step
    /// that has it run again.
    pub(super) fn retries(&self, service: &PlacedService, proof: &Proof, of: &mut Of) -> String {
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
            Proof::NotOurs(called) => {
                let namespace = services_namespace(&service.workload.team);
                format!(
                    "the Job {called} in {namespace} has the name of its next proof, and Tenir did not start it. Ops delete it, with `kubectl delete job -n {namespace} {called}`, and its scenarios run then"
                )
            }
            _ => "its scenarios run again once the last of them are gone".to_owned(),
        }
    }

    /// Has the proofs go that are over, or that were of something else. A Job
    /// that is not Tenir's is left to those who made it.
    pub(super) fn cleans(
        &self,
        service: &PlacedService,
        version: &ServiceVersion,
        shown: &Shown,
        of: &mut Of,
    ) {
        let w = &service.workload;
        let last = evidence::last(self.record, self.cluster, w, &version.id);
        let next = last.as_ref().map_or(0, |last| last.number) + 1;
        let Ok(like) = proof_job(service, version, next, self.image) else {
            return;
        };
        for job in &shown.jobs {
            let meta = &job.metadata;
            if label(meta, CHECKS_LABEL) != w.name.as_str()
                || label(meta, JOB_LABEL) != PROOF_JOB
                || meta.deletion_timestamp.is_some()
                || !has_the_shape(job, &like)
            {
                continue;
            }
            let is_next = name(meta) == name(&like.metadata);
            if !is_next || matches!(self.whose(service, version, job, &like), Whose::Old) {
                of.does.push(Do::Clean(Box::new(job.clone())));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_is_told_by_its_name() {
        for (reference, name) in [
            ("ghcr.io/tenir-dev/tenir:0.10.0", "ghcr.io/tenir-dev/tenir"),
            ("registry:5001/tenir@sha256:aa", "registry:5001/tenir"),
            ("registry:5001/tenir:1@sha256:aa", "registry:5001/tenir"),
            ("registry:5001/tenir", "registry:5001/tenir"),
        ] {
            assert_eq!(repository(reference), name);
        }
    }
}
