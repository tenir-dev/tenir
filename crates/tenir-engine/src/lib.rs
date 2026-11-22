// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The engine: a job goes in, a typed result comes out. Each job takes a
//! bundle of evidence that code has collected and filtered, and returns a
//! document that code validates. Nothing it returns is applied directly, and
//! every place that uses it also works without one.

pub mod adk;
pub mod answer;
pub mod evidence;
pub mod jobs;
pub mod standin;

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

pub use jobs::{Job, Output};

/// How far one job may go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub turns: u32,
    pub tokens: u32,
    pub time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            turns: 8,
            tokens: 20_000,
            time: Duration::from_secs(120),
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    /// What the engine returned is not the job's document.
    #[error("the {job} job's output is rejected: {why}")]
    Rejected { job: &'static str, why: String },
    /// The engine stopped at a limit, or could not be reached.
    #[error("the {job} job did not finish: {why}")]
    Failed { job: &'static str, why: String },
}

pub trait Engine: Send + Sync {
    /// The job's validated output; nothing when no engine is set up.
    fn run<'a>(
        &'a self,
        job: &'a Job,
        limits: Limits,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Output>, Error>> + Send + 'a>>;
}

/// The engine of a cluster that has none: every job returns nothing.
pub struct NoEngine;

impl Engine for NoEngine {
    fn run<'a>(
        &'a self,
        _job: &'a Job,
        _limits: Limits,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Output>, Error>> + Send + 'a>> {
        Box::pin(async { Ok(None) })
    }
}

/// Parses an engine's text as the job's output and checks it against the
/// job's input: a field the type does not have, a missing field, empty or
/// overlong text, and options or files the input did not hold are rejected.
pub fn validate(job: &Job, text: &str) -> Result<Output, Error> {
    let rejected = |why: String| Error::Rejected {
        job: job.name(),
        why,
    };
    let parse = |text: &str| -> Result<serde_json::Value, Error> {
        serde_json::from_str(text).map_err(|e| rejected(format!("not JSON: {e}")))
    };
    let value = parse(text)?;
    let output = match job {
        Job::Draft(_) => {
            Output::Draft(serde_json::from_value(value).map_err(|e| rejected(e.to_string()))?)
        }
        Job::Explain(_) => {
            Output::Explain(serde_json::from_value(value).map_err(|e| rejected(e.to_string()))?)
        }
        Job::WordDecision(_) => Output::WordDecision(
            serde_json::from_value(value).map_err(|e| rejected(e.to_string()))?,
        ),
        Job::ProposePatch(_) => Output::ProposePatch(
            serde_json::from_value(value).map_err(|e| rejected(e.to_string()))?,
        ),
    };
    let text_ok = |field: &str, text: &str| -> Result<(), Error> {
        if text.trim().is_empty() {
            return Err(rejected(format!("{field} is empty")));
        }
        if text.chars().count() > jobs::MAX_TEXT {
            return Err(rejected(format!(
                "{field} is longer than {} characters",
                jobs::MAX_TEXT
            )));
        }
        Ok(())
    };
    match (job, &output) {
        (Job::Draft(_), Output::Draft(draft)) => {
            text_ok("promise", &draft.promise)?;
            if draft.questions.len() > jobs::MAX_QUESTIONS {
                return Err(rejected(format!(
                    "{} questions, more than {}",
                    draft.questions.len(),
                    jobs::MAX_QUESTIONS
                )));
            }
            for question in &draft.questions {
                text_ok("a question", question)?;
            }
        }
        (Job::Explain(_), Output::Explain(explanation)) => {
            text_ok("cause", &explanation.cause)?;
            text_ok("explanation", &explanation.explanation)?;
        }
        (Job::WordDecision(input), Output::WordDecision(decision)) => {
            text_ok("question", &decision.question)?;
            let computed: Vec<&str> = input.options.iter().map(|o| o.id.as_str()).collect();
            let worded: Vec<&str> = decision.options.iter().map(|o| o.id.as_str()).collect();
            if computed != worded {
                return Err(rejected(format!(
                    "the options are {worded:?}, and code computed {computed:?}"
                )));
            }
            for option in &decision.options {
                text_ok("an option's summary", &option.summary)?;
                text_ok("an option's cost", &option.cost)?;
            }
        }
        (Job::ProposePatch(input), Output::ProposePatch(patch)) => {
            let parts: Vec<&str> = patch.target.split('/').collect();
            let [component, _kind, name] = parts.as_slice() else {
                return Err(rejected(format!(
                    "{} is not <component>/<kind>/<name>",
                    patch.target
                )));
            };
            if *component != input.component
                || !input
                    .files
                    .iter()
                    .any(|(_, text)| text.contains(&format!("name: {name}")))
            {
                return Err(rejected(format!(
                    "{} is not one of the step's objects",
                    patch.target
                )));
            }
            text_ok("reason", &patch.reason)?;
            if patch.patch.is_empty() {
                return Err(rejected("the patch changes nothing".into()));
            }
            for op in &patch.patch {
                if !matches!(op.op.as_str(), "add" | "remove" | "replace") {
                    return Err(rejected(format!("{} is not add, remove or replace", op.op)));
                }
                if !op.path.starts_with('/') {
                    return Err(rejected(format!("{} is not a JSON pointer", op.path)));
                }
                match (op.op.as_str(), &op.value) {
                    ("remove", _) => {}
                    (_, Some(value)) => {
                        serde_json::from_str::<serde_json::Value>(value).map_err(|e| {
                            rejected(format!("the value at {} is not JSON: {e}", op.path))
                        })?;
                    }
                    (_, None) => {
                        return Err(rejected(format!("{} at {} has no value", op.op, op.path)));
                    }
                }
            }
        }
        _ => unreachable!("the output is parsed as the job's own"),
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::jobs::*;
    use super::*;

    fn decision() -> Job {
        Job::WordDecision(DecisionInput {
            owner: "team growth".into(),
            conflict: "memhog needs 384Mi per run, and growth has 0Mi of its 1024Mi left.".into(),
            options: vec![
                ComputedOption {
                    id: "raise-allocation".into(),
                    summary: "Ask ops for 128Mi more for growth.".into(),
                    cost: "Memory of the cluster, and a decision for ops.".into(),
                },
                ComputedOption {
                    id: "keep-limit".into(),
                    summary: "Keep 256Mi per run.".into(),
                    cost: "Runs end at the limit and may fail.".into(),
                },
            ],
            fallback: "Runs continue at 256Mi.".into(),
        })
    }

    #[tokio::test]
    async fn without_an_engine_every_job_returns_nothing() {
        assert_eq!(NoEngine.run(&decision(), Limits::default()).await, Ok(None));
    }

    #[test]
    fn a_worded_decision_keeps_the_computed_options() {
        let text = r#"{"question": "memhog needs more memory than growth has left. Which way?",
            "options": [
              {"id": "raise-allocation", "summary": "Ask ops for 128Mi more.", "cost": "Cluster memory."},
              {"id": "keep-limit", "summary": "Stay at 256Mi.", "cost": "Runs may fail at the limit."}]}"#;
        let Output::WordDecision(worded) = validate(&decision(), text).unwrap() else {
            panic!("not a decision");
        };
        assert_eq!(worded.options.len(), 2);
    }

    #[test]
    fn malformed_outputs_are_rejected() {
        let job = decision();
        for (text, why) in [
            ("not json", "not JSON"),
            (r#"{"question": "q"}"#, "missing field `options`"),
            (
                r#"{"question": "q", "options": [], "apply": true}"#,
                "unknown field `apply`",
            ),
            (
                r#"{"question": "q", "options": [{"id": "raise-allocation", "summary": "s", "cost": "c"}]}"#,
                "code computed",
            ),
            (
                r#"{"question": "q", "options": [{"id": "keep-limit", "summary": "s", "cost": "c"}, {"id": "raise-allocation", "summary": "s", "cost": "c"}]}"#,
                "code computed",
            ),
            (
                r#"{"question": " ", "options": [{"id": "raise-allocation", "summary": "s", "cost": "c"}, {"id": "keep-limit", "summary": "s", "cost": "c"}]}"#,
                "question is empty",
            ),
        ] {
            let found = validate(&job, text).unwrap_err().to_string();
            assert!(found.contains(why), "{text}: {found}");
        }
        let long = "x".repeat(MAX_TEXT + 1);
        let draft = Job::Draft(DraftInput {
            workload: "growth/echo".into(),
            image: "localhost:5001/tenir/samples/echo@sha256:c0a0".into(),
            command: vec!["/usr/local/bin/agent".into()],
            env_names: Vec::new(),
            labels: Vec::new(),
            trial: None,
            readme: None,
        });
        let found = validate(
            &draft,
            &format!(r#"{{"promise": "{long}", "questions": []}}"#),
        )
        .unwrap_err()
        .to_string();
        assert!(found.contains("longer than"), "{found}");
        let patch = Job::ProposePatch(PatchInput {
            cluster: "lab".into(),
            component: "ax".into(),
            step: "server".into(),
            failure: "the server does not start".into(),
            files: vec![(
                "platform/lab/system/ax/server.yaml".into(),
                "kind: Deployment\nmetadata:\n  name: ax-server\n".into(),
            )],
        });
        let good = r#"{"target": "ax/Deployment/ax-server", "reason": "r",
            "patch": [{"op": "replace", "path": "/spec/replicas", "value": "1"}]}"#;
        assert!(validate(&patch, good).is_ok());
        for (text, why) in [
            (
                r#"{"target": "ax/Deployment/ax-other", "reason": "r", "patch": [{"op": "remove", "path": "/spec", "value": null}]}"#,
                "not one of the step's objects",
            ),
            (
                r#"{"target": "ax/ax-server", "reason": "r", "patch": []}"#,
                "not <component>/<kind>/<name>",
            ),
            (
                r#"{"target": "ax/Deployment/ax-server", "reason": "r", "patch": [{"op": "move", "path": "/spec", "value": null}]}"#,
                "not add, remove or replace",
            ),
            (
                r#"{"target": "ax/Deployment/ax-server", "reason": "r", "patch": [{"op": "replace", "path": "/spec/replicas", "value": "one"}]}"#,
                "is not JSON",
            ),
        ] {
            let found = validate(&patch, text).unwrap_err().to_string();
            assert!(found.contains(why), "{text}: {found}");
        }
    }

    #[test]
    fn each_job_names_the_schema_of_its_output() {
        let schema = serde_json::to_value(decision().output_schema()).unwrap();
        assert_eq!(schema["title"], "DecisionText");
        assert_eq!(schema["additionalProperties"], false);
    }
}
