// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The proof of a version, from the outside: the Jobs that the cluster shows
//! of it, looked at after each tick of the keeper, and the entry of the
//! changelog that says what they measured.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use serde_json::Value;
use tenir_packs::render::model_proof::{PROOF_JOB_LABEL, TOGETHER, proof_name};
use tenir_record::changelog::{ChangelogEntry, CheckResult, Outcome, Step, StepResult};
use tenir_record::model::{ModelVersion, PlacedModel};

use super::watch::Trace;
use crate::cluster::{Cluster, wait_until};

/// The times of the server that answers, in milliseconds: until the first
/// token, and from each token to the next (`suite/cluster/models-engine/vllm`).
/// It never answers sooner, so a shorter time was not measured on it. The
/// time between tokens counts from the arrival of the first, which can be a
/// little late, so it may come out a tenth shorter.
const FIRST_TOKEN: f64 = 200.0;
const NEXT_TOKEN: f64 = 20.0;

/// The names of the Jobs that prove `version` when each needs one try: each
/// class of the model alone, in their order, and then all of them together.
pub fn parts(model: &PlacedModel, version: &ModelVersion) -> Vec<String> {
    let classes = model.classes.iter().map(|class| Some(&class.name));
    let together = (model.classes.len() > 1).then_some(None);
    let of = |class| proof_name(model, version, class, 1);
    classes.chain(together).map(of).collect()
}

/// A Job of a proof, as it was seen last.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Job {
    name: String,
    /// When it was made, and when it was over, as Kubernetes writes a time:
    /// in whole seconds of UTC, so that the later one is the greater one.
    made: String,
    over: Option<String>,
}

/// Every Job of a proof that was ever seen, by its uid.
#[derive(Debug, Default)]
pub struct Jobs(BTreeMap<String, Job>);

impl Jobs {
    /// Looks at the Jobs that are there now.
    pub fn look(&mut self, cluster: &Cluster) -> anyhow::Result<()> {
        let label = format!("{}={}", PROOF_JOB_LABEL.0, PROOF_JOB_LABEL.1);
        let list = cluster.kubectl(&["get", "jobs", "-A", "-l", &label, "-o", "json"])?;
        self.take(&serde_json::from_str(&list)?);
        Ok(())
    }

    fn take(&mut self, list: &Value) {
        let word = |value: &Value| value.as_str().map(str::to_owned);
        for job in list["items"].as_array().into_iter().flatten() {
            let (of, status) = (&job["metadata"], &job["status"]);
            let (Some(uid), Some(name), Some(made)) = (
                word(&of["uid"]),
                word(&of["name"]),
                word(&of["creationTimestamp"]),
            ) else {
                continue;
            };
            let conditions = status["conditions"].as_array().into_iter().flatten();
            let over = conditions
                .filter(|c| {
                    c["status"] == "True" && (c["type"] == "Complete" || c["type"] == "Failed")
                })
                .find_map(|c| word(&c["lastTransitionTime"]));
            let over = word(&status["completionTime"]).or(over);
            self.0.insert(uid, Job { name, made, over });
        }
    }

    /// The uid and the name of the Job that is not over.
    pub fn running(&self) -> Option<(&str, &str)> {
        let mut running = self.0.iter().filter(|(_, job)| job.over.is_none());
        running
            .next()
            .map(|(uid, job)| (uid.as_str(), job.name.as_str()))
    }

    /// The first Job that was made for a part that had one already.
    pub fn again(&self) -> Option<&str> {
        let is_first = |name: &str| name.ends_with("-1");
        let mut names: Vec<&str> = self.0.values().map(|job| job.name.as_str()).collect();
        names.sort_unstable();
        let twice = names.windows(2).find(|two| two[0] == two[1]);
        let another = names.iter().find(|name| !is_first(name));
        twice.map(|two| two[0]).or(another.copied())
    }

    /// Whether these Jobs and no other ran, each once, in this order, and
    /// none was made before the one ahead of it was over.
    pub fn one_after_another(&self, wanted: &[String]) -> anyhow::Result<()> {
        let mut jobs: Vec<&Job> = self.0.values().collect();
        jobs.sort_by_key(|job| &job.made);
        let names: Vec<&str> = jobs.iter().map(|job| job.name.as_str()).collect();
        ensure!(
            names == wanted,
            "the Jobs of the proof were {names:?}, and are to be {wanted:?}"
        );
        for two in jobs.windows(2) {
            let (before, after) = (two[0], two[1]);
            ensure!(
                before.over.as_ref().is_some_and(|over| *over <= after.made),
                "{} was made at {}, and {} was over at {:?}",
                after.name,
                after.made,
                before.name,
                before.over
            );
        }
        Ok(())
    }

    /// When each was made and over, in their order.
    pub fn times(&self) -> String {
        let mut jobs: Vec<&Job> = self.0.values().collect();
        jobs.sort_by_key(|job| &job.made);
        let of = |job: &&Job| {
            let over = job.over.as_deref().unwrap_or("now");
            format!("{} from {} to {over}", job.name, job.made)
        };
        jobs.iter().map(of).collect::<Vec<_>>().join("; ")
    }

    /// Keeps the log of each, which has the load generator's own reports.
    pub fn keep(&self, cluster: &Cluster, trace: &Trace, namespace: &str) {
        for job in self.0.values() {
            let of = format!("job/{}", job.name);
            let log = cluster.kubectl(&["-n", namespace, "logs", &of, "-c", "proof"]);
            let log = log.unwrap_or_else(|e| format!("{e:#}\n"));
            trace.seen(&format!("proof/{}.log", job.name), &log);
        }
    }
}

/// Waits until a pod of the Job runs: its images are there, and it reads the
/// tokenizer and makes its prompts, or sends its calls.
pub async fn sends(
    cluster: &Cluster,
    namespace: &str,
    job: &str,
    limit: Duration,
) -> anyhow::Result<()> {
    let label = format!("job-name={job}");
    wait_until(&format!("a pod of {job} runs"), limit, || async {
        let phases = cluster.kubectl(&[
            "-n",
            namespace,
            "get",
            "pods",
            "-l",
            &label,
            "-o",
            "jsonpath={range .items[*]}{.status.phase} {.status.initContainerStatuses[*].state} {.status.containerStatuses[*].state}{\"\\n\"}{end}",
        ]);
        Ok(match phases {
            Ok(said) if said.lines().any(|pod| pod.starts_with("Running")) => Ok(()),
            Ok(said) if said.trim().is_empty() => Err("it has no pod".to_owned()),
            Ok(said) => Err(said.trim().to_owned()),
            Err(e) => Err(format!("{e:#}")),
        })
    })
    .await
}

/// Checks that the entry of a proof is of one that passed without a person,
/// and has for each class alone, and for all together, what was measured of
/// each class, what the server said of itself meanwhile and what it cost.
/// Gives back what it says, line by line.
pub fn measured(entry: &ChangelogEntry, model: &PlacedModel) -> anyhow::Result<Vec<String>> {
    ensure!(
        entry.outcome == Some(Outcome::Done) && entry.approvals.is_empty(),
        "the entry of the proof has the outcome {:?} and the approvals {:?}",
        entry.outcome,
        entry.approvals
    );
    let classes: Vec<&str> = model.classes.iter().map(|c| c.name.as_str()).collect();
    let steps: Vec<&str> = entry.steps.iter().map(|step| step.id.as_str()).collect();
    let mut wanted = classes.clone();
    wanted.extend((classes.len() > 1).then_some(TOGETHER));
    ensure!(
        steps == wanted,
        "the entry of the proof has the steps {steps:?}, and is to have {wanted:?}"
    );
    let mut said = vec![entry.reason.clone()];
    for step in &entry.steps {
        let id = step.id.as_str();
        ensure!(
            step.result == Some(StepResult::Passed),
            "the step {id} of the proof did not pass: {}",
            step.summary
        );
        said.push(format!("{id}: {}", step.summary));
        let measures: Vec<&str> = if id == TOGETHER {
            classes.clone()
        } else {
            vec!["stage 1"]
        };
        for name in measures {
            has_times(evidence(step, name)?)
                .with_context(|| format!("the check {name} of the step {id}"))?;
        }
        evidence(step, "server at stage 1")?;
        let cost = evidence(step, "gpu-time")?;
        let seconds = cost.split_once(" GPU-seconds");
        ensure!(
            seconds.is_some_and(|(n, _)| n.parse::<u64>().is_ok_and(|n| n > 0)),
            "the step {id} says of its cost: {cost}"
        );
        let checks = step.checks.iter();
        said.extend(checks.map(|check| format!("{id}, {}: {}", check.name, check.evidence)));
    }
    Ok(said)
}

/// What the check of this name saw, which passed.
fn evidence<'a>(step: &'a Step, name: &str) -> anyhow::Result<&'a str> {
    let id = &step.id;
    let Some(check) = step.checks.iter().find(|check| check.name == name) else {
        let has: Vec<&str> = step.checks.iter().map(|c| c.name.as_str()).collect();
        bail!("the step {id} of the proof has no check {name:?}, and has {has:?}");
    };
    ensure!(
        check.result == CheckResult::Passed,
        "the check {name:?} of the step {id} is {:?}: {}",
        check.result,
        check.evidence
    );
    Ok(&check.evidence)
}

/// Whether half of the requests had the times that the server is set to, or
/// longer ones.
fn has_times(evidence: &str) -> anyhow::Result<()> {
    let least = [
        ("first token after ", FIRST_TOKEN),
        ("each next after ", NEXT_TOKEN * 0.9),
    ];
    for (words, least) in least {
        let after = evidence.split_once(words).map(|(_, after)| after);
        let half = after.and_then(|after| after.split(", ").next()?.parse::<f64>().ok());
        ensure!(
            half.is_some_and(|half| half >= least),
            "it is to have \"{words}\" with {least} ms at least, and says: {evidence}"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn job(uid: &str, name: &str, made: u32, over: Option<u32>) -> Value {
        let at = |minute: u32| format!("2026-12-24T22:{minute:02}:00Z");
        let status = over.map_or(json!({}), |over| {
            json!({
                "completionTime": at(over),
                "conditions": [{ "type": "Complete", "status": "True", "lastTransitionTime": at(over) }],
            })
        });
        json!({
            "metadata": { "uid": uid, "name": name, "creationTimestamp": at(made) },
            "status": status,
        })
    }

    fn seen(looks: &[&[Value]]) -> Jobs {
        let mut jobs = Jobs::default();
        for look in looks {
            jobs.take(&json!({ "items": look }));
        }
        jobs
    }

    #[test]
    fn the_jobs_of_a_proof_follow_one_another() {
        let wanted = ["m-chat-1".to_owned(), "m-1".to_owned()];
        let first = || job("b", "m-chat-1", 1, Some(5));
        let jobs = seen(&[
            &[job("b", "m-chat-1", 1, None)],
            &[first(), job("a", "m-1", 5, None)],
        ]);
        assert_eq!(jobs.running(), Some(("a", "m-1")));
        assert_eq!(jobs.again(), None);
        jobs.one_after_another(&wanted).expect("one after another");
        assert!(jobs.one_after_another(&wanted[..1]).is_err());

        let at_once = seen(&[&[first(), job("a", "m-1", 4, Some(9))]]);
        assert_eq!(at_once.running(), None);
        assert!(at_once.one_after_another(&wanted).is_err());
    }

    #[test]
    fn a_part_that_is_made_twice_is_known() {
        // A lost one that was made anew has its name.
        let lost = seen(&[
            &[job("a", "m-chat-1", 1, None)],
            &[job("b", "m-chat-1", 3, None)],
        ]);
        assert_eq!(lost.again(), Some("m-chat-1"));
        let failed = json!({
            "metadata": { "uid": "a", "name": "m-chat-1", "creationTimestamp": "2026-12-24T22:01:00Z" },
            "status": { "conditions": [
                { "type": "FailureTarget", "status": "True", "lastTransitionTime": "2026-12-24T22:02:00Z" },
                { "type": "Failed", "status": "True", "lastTransitionTime": "2026-12-24T22:03:00Z" },
            ] },
        });
        let jobs = seen(&[&[failed]]);
        assert_eq!((jobs.running(), jobs.again()), (None, None));
        let jobs = seen(&[&[job("b", "m-chat-2", 4, None)]]);
        assert_eq!(jobs.again(), Some("m-chat-2"));
    }

    #[test]
    fn measured_times_are_the_server_s_or_longer() {
        let said = |first: &str, next: &str| {
            format!(
                "3.7 a minute, reckoned as 1 in flight at most: 100 sent, 100 answered, 99 within its times (99%); first token after {first}, 207.9 and 239 ms, each next after {next}, 21.8 and 22.1 ms, at p50, p90 and p99; 95% promised"
            )
        };
        has_times(&said("205.5", "21.7")).expect("the server's times");
        assert!(has_times(&said("20", "21.7")).is_err());
        assert!(has_times(&said("205.5", "2")).is_err());
        assert!(has_times("100 sent, 0 answered").is_err());
        let vllm = include_str!("../../../cluster/models-engine/vllm");
        assert!(vllm.contains(&format!(
            "--time-to-first-token {FIRST_TOKEN}ms --inter-token-latency {NEXT_TOKEN}ms"
        )));
    }

    /// The entry that the keeper's own test writes, whose server said nothing
    /// of itself, and then with that too.
    #[test]
    fn an_entry_has_each_measure() {
        let entry = include_str!(
            "../../../../crates/tenir-keeper/src/model/proof/snapshots/tenir_keeper__model__proof__tests__the_entry_that_lets_a_version_s_callers_in.snap"
        );
        // Ahead of it is what the test says of the file.
        let entry = entry.splitn(3, "---\n").nth(2).expect("the entry");
        let mut entry: ChangelogEntry = tenir_record::parse::from_yaml(entry).expect("an entry");
        let root = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../fixtures/records/trees/models-proving"
        );
        let (record, _) = tenir_record::Snapshot::from_dir(root.as_ref()).expect("the tree");
        let platform = record.platforms.values().next().expect("a platform");
        let model = &platform.models[0];
        let why = measured(&entry, model).unwrap_err().to_string();
        assert!(
            why.contains("the step chat of the proof has no check \"server at stage 1\""),
            "{why}"
        );

        for step in &mut entry.steps {
            let mut of_the_server = step.checks[0].clone();
            "server at stage 1".clone_into(&mut of_the_server.name);
            step.checks.push(of_the_server);
        }
        let said = measured(&entry, model).expect("an entry with each measure");
        assert!(
            said.iter()
                .any(|line| line == "batch, gpu-time: 2655 GPU-seconds, 0.74 GPU-hours"),
            "{said:#?}"
        );
        entry.steps.pop();
        assert!(measured(&entry, model).is_err());

        assert_eq!(
            parts(model, &model.versions[0]),
            [
                "answers-5e4673b0-chat-1",
                "answers-5e4673b0-batch-1",
                "answers-5e4673b0-1"
            ]
        );
    }
}
