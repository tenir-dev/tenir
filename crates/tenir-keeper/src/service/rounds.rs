// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The rounds of a service's schedule, which Kubernetes runs without Tenir,
//! and the rule that they are judged by: of the last rounds of a version and
//! its promise, as many as the pass rule looks back over, each scenario must
//! have passed as often as the rule asks. Until there are that many, the
//! rounds of the version's proof fill in.

use std::collections::BTreeSet;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
use tenir_packs::render::service::VERSION_LABEL;
use tenir_packs::render::service::checks::{CHECKS_LABEL, JOB_LABEL, PROMISE_LABEL, SCHEDULED_JOB};
use tenir_record::values::Timestamp;

use super::evidence::Proven;
use crate::checks::waits;
use crate::request_proof::Runs;
use crate::service_proof::{JobSaid, read_job};

pub(super) fn label<'a>(meta: &'a ObjectMeta, key: &str) -> &'a str {
    let labels = meta.labels.as_ref();
    labels.and_then(|l| l.get(key)).map_or("", String::as_str)
}

pub(super) fn name(meta: &ObjectMeta) -> &str {
    meta.name.as_deref().unwrap_or_default()
}

pub(super) fn time(at: &Time) -> Option<Timestamp> {
    waits::at(at).map(Timestamp::from_jiff)
}

/// When `job` was made.
pub(super) fn made(job: &Job) -> Option<Timestamp> {
    job.metadata.creation_timestamp.as_ref().and_then(time)
}

/// When `job` ended, if it has.
pub(super) fn ended(job: &Job) -> Option<Timestamp> {
    let status = job.status.as_ref()?;
    let failed = status.conditions.iter().flatten();
    let failed = failed
        .filter(|c| c.type_ == "Failed" && c.status == "True")
        .find_map(|c| c.last_transition_time.as_ref());
    let at = status.completion_time.as_ref().or(failed);
    at.and_then(time).or_else(|| made(job))
}

/// What `job` says, with the last words of its pod, if that is there.
pub(super) fn said(job: &Job, pods: &[Pod]) -> JobSaid {
    let mut of_job = pods
        .iter()
        .filter(|pod| label(&pod.metadata, "job-name") == name(&job.metadata));
    let message = of_job.find_map(|pod| {
        let containers = pod.status.as_ref()?.container_statuses.iter().flatten();
        let mut ends = containers.filter_map(|c| c.state.as_ref()?.terminated.as_ref());
        ends.find_map(|end| end.message.clone())
    });
    read_job(job, message.as_deref())
}

/// A round of the schedule that is over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Round {
    pub at: Timestamp,
    /// The version that it ran against, and the digest of the promise.
    pub version: String,
    pub promise: String,
    pub said: JobSaid,
}

impl Round {
    pub fn told(&self) -> bool {
        !matches!(self.said, JobSaid::NotYet | JobSaid::Nothing(_))
    }
}

/// The rounds of the service `called` that are over, the oldest first.
pub fn rounds(jobs: &[Job], pods: &[Pod], called: &str) -> Vec<Round> {
    let mut rounds: Vec<Round> = jobs
        .iter()
        .filter(|job| {
            label(&job.metadata, CHECKS_LABEL) == called
                && label(&job.metadata, JOB_LABEL) == SCHEDULED_JOB
        })
        .filter_map(|job| {
            let said = said(job, pods);
            if said == JobSaid::NotYet {
                return None;
            }
            Some(Round {
                at: ended(job)?,
                version: label(&job.metadata, VERSION_LABEL).to_owned(),
                promise: label(&job.metadata, PROMISE_LABEL).to_owned(),
                said,
            })
        })
        .collect();
    rounds.sort_by_key(|round| round.at);
    rounds
}

/// Where a scenario stands by its last rounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stands {
    pub scenario: String,
    pub passed: u32,
    /// How many rounds were counted: as many as the rule looks back over, or
    /// fewer where some of the proof's told nothing.
    pub of: u32,
    pub needed: u32,
    /// How many of its rounds ended after the proof and told something.
    pub since: u32,
    /// Why the last round that failed did.
    pub why: Option<String>,
}

impl Stands {
    pub fn holds(&self) -> bool {
        self.passed >= self.needed
    }
}

/// Where the scenarios of a proof stand by now, with the rounds since, all of
/// the same version and the same promise. A round counts for the scenarios that
/// ran in it. One that passed and whose pod is gone says no names, and counts
/// for those that are `scheduled`, where that is still known.
pub fn stand(
    proven: &Proven,
    rounds: &[Round],
    version: &str,
    scheduled: Option<&BTreeSet<&str>>,
) -> Vec<Stands> {
    let since: Vec<&Round> = rounds
        .iter()
        .filter(|r| r.version == version && r.promise == proven.promise && r.at > proven.finished)
        .collect();
    let of = proven.scenarios.iter();
    of.map(|(name, proof)| {
        let mut why = proof.why.clone();
        // A round that told nothing counts neither way.
        let mut told: Vec<bool> = proof
            .letters
            .chars()
            .filter(|letter| *letter != 'n')
            .map(|letter| letter == 'p')
            .collect();
        let before = told.len();
        for round in &since {
            let seen = match &round.said {
                JobSaid::Passed(Some(seen)) | JobSaid::Failed(seen) => seen,
                JobSaid::Passed(None) => {
                    if scheduled.is_some_and(|all| all.contains(name.as_str())) {
                        told.push(true);
                    }
                    continue;
                }
                JobSaid::NotYet | JobSaid::Nothing(_) => continue,
            };
            let mut all = seen.scenarios.iter();
            let Some(one) = all.find(|s| s.name == *name) else {
                continue;
            };
            if one.failed() > 0 {
                told.push(false);
                why = one.why.last().map(|w| w.words().to_owned()).or(why);
            } else if one.passed() > 0 {
                told.push(true);
            }
        }
        let since = (told.len() - before) as u32;
        let counted = &told[told.len().saturating_sub(proof.rule.runs as usize)..];
        let passed = counted.iter().filter(|passed| **passed).count() as u32;
        Stands {
            scenario: name.clone(),
            passed,
            of: counted.len() as u32,
            needed: proof.rule.passes,
            since,
            why: why.filter(|_| (passed as usize) < counted.len()),
        }
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::evidence::ProvenScenario;
    use crate::service_proof::{Kind, ScenarioSeen, Seen, Why};
    use tenir_record::workload::PassRule;

    fn at(minute: u32) -> Timestamp {
        Timestamp::parse(&format!("2026-12-26T14:{minute:02}:00Z")).unwrap()
    }

    fn proven(letters: &str) -> Proven {
        let browse = ProvenScenario {
            letters: letters.to_owned(),
            rule: PassRule { passes: 4, runs: 5 },
            passed: true,
            why: letters.contains('f').then(|| "status 500".to_owned()),
        };
        Proven {
            number: 1,
            promise: "now".into(),
            passed: true,
            started: at(0),
            finished: at(1),
            scenarios: [("browse".to_owned(), browse)].into(),
        }
    }

    fn round(minute: u32, letter: char) -> Round {
        let browse = ScenarioSeen {
            name: "browse".into(),
            rounds: letter.to_string(),
            why: vec![Why {
                kind: Kind::Late,
                round: 1,
                why: format!("late at {minute}"),
            }],
            ..ScenarioSeen::default()
        };
        let seen = Seen {
            scenarios: vec![browse],
            ..Seen::default()
        };
        Round {
            at: at(minute),
            version: "a49e".into(),
            promise: "now".into(),
            said: match letter {
                'p' => JobSaid::Passed(None),
                'f' => JobSaid::Failed(seen),
                _ => JobSaid::Nothing("its pod is gone".into()),
            },
        }
    }

    /// `rounds` after a proof, one letter each, a minute apart.
    fn after(proof: &str, rounds: &str) -> (u32, u32, bool) {
        let rounds: Vec<Round> = (2..)
            .zip(rounds.chars())
            .map(|(m, l)| round(m, l))
            .collect();
        let all = stand(
            &proven(proof),
            &rounds,
            "a49e",
            Some(&BTreeSet::from(["browse"])),
        );
        (all[0].passed, all[0].of, all[0].holds())
    }

    #[test]
    fn the_proof_fills_in_until_there_are_rounds_enough() {
        for (proof, rounds, wanted) in [
            ("ppppp", "", (5, 5, true)),
            ("ppppp", "f", (4, 5, true)),
            ("ppppp", "ff", (3, 5, false)),
            // The proof's own failure goes out of sight first.
            ("fpppp", "f", (4, 5, true)),
            ("ppppf", "f", (3, 5, false)),
            ("ppppp", "ffppppp", (5, 5, true)),
            // What told nothing counts neither way, wherever it was.
            ("ppppp", "nnnnnn", (5, 5, true)),
            ("ppnpp", "", (4, 4, true)),
            ("ppnpp", "nf", (4, 5, true)),
        ] {
            assert_eq!(after(proof, rounds), wanted, "{proof} {rounds}");
        }
    }

    #[test]
    fn a_round_counts_for_the_version_and_the_promise_that_it_names_alone() {
        let mut others = vec![round(2, 'f'), round(3, 'f'), round(0, 'f')];
        others[0].version = "7be1".into();
        others[1].promise = "before".into();
        let all = stand(&proven("ppppp"), &others, "a49e", None);
        assert_eq!((all[0].passed, all[0].of), (5, 5));
        assert_eq!(all[0].why, None);
        let failed = [round(4, 'f'), round(5, 'f')];
        let all = stand(&proven("ppppp"), &failed, "a49e", None);
        assert_eq!(all[0].why.as_deref(), Some("late at 5"));
    }

    /// A round says for whom it counts: for the scenarios that ran in it, or,
    /// once its pod is gone, for those on the schedule.
    #[test]
    fn a_round_counts_for_the_scenarios_that_ran_in_it() {
        let mut proof = proven("ppppp");
        let pay = proof.scenarios["browse"].clone();
        proof.scenarios.insert("pay".into(), pay);
        let mut seen = round(4, 'p');
        seen.said = match round(4, 'f').said {
            JobSaid::Failed(mut seen) => {
                seen.scenarios[0].rounds = "p".into();
                JobSaid::Passed(Some(seen))
            }
            other => other,
        };
        let on = BTreeSet::from(["browse"]);
        for (scheduled, wanted) in [(Some(&on), [2, 0]), (None, [1, 0])] {
            let rounds = [seen.clone(), round(5, 'p')];
            let all = stand(&proof, &rounds, "a49e", scheduled);
            let since: Vec<u32> = all.iter().map(|s| s.since).collect();
            assert_eq!(since, wanted, "{all:?}");
        }
    }

    #[test]
    fn the_rounds_of_a_service_are_read_from_its_jobs() {
        let job = |name: &str, labels: &[(&str, &str)], status: serde_json::Value| -> Job {
            let labels: std::collections::BTreeMap<&str, &str> = labels.iter().copied().collect();
            serde_json::from_value(serde_json::json!({
                "metadata": { "name": name, "labels": labels,
                              "creationTimestamp": "2026-12-26T14:00:00Z" },
                "status": status,
            }))
            .unwrap()
        };
        let of = |called| {
            [
                (CHECKS_LABEL, called),
                (JOB_LABEL, SCHEDULED_JOB),
                (VERSION_LABEL, "a49e"),
                (PROMISE_LABEL, "now"),
            ]
        };
        let ended = |at: &str| serde_json::json!({ "succeeded": 1, "completionTime": at });
        let jobs = [
            job("late", &of("checkout"), ended("2026-12-26T14:20:00Z")),
            job("early", &of("checkout"), ended("2026-12-26T14:10:00Z")),
            job(
                "goes on",
                &of("checkout"),
                serde_json::json!({ "active": 1 }),
            ),
            job("of cart", &of("cart"), ended("2026-12-26T14:10:00Z")),
            job(
                "proof",
                &[(CHECKS_LABEL, "checkout"), (JOB_LABEL, "service-proof")],
                ended("2026-12-26T14:10:00Z"),
            ),
        ];
        let read = rounds(&jobs, &[], "checkout");
        let times: Vec<Timestamp> = read.iter().map(|r| r.at).collect();
        assert_eq!(times, [at(10), at(20)]);
        assert!(read.iter().all(Round::told));
        assert_eq!((&*read[0].version, &*read[0].promise), ("a49e", "now"));
    }
}
