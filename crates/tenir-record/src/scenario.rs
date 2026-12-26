// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A scenario: an example that must keep passing. It lives at
//! `workloads/<team>/<name>/scenarios/<scenario>/scenario.yaml`, and the
//! files it starts with under `files/` next to it.
//!
//! ```yaml
//! kind: Scenario
//! version: v1alpha1
//! goal: Write release notes for the changes in CHANGES.md
//! settings: { LANGUAGE: en }      # environment of the run
//! runs: 5                         # defaults to the workload's pass rule
//! check: { output: "^## Release" }   # or { exitCode: 0 } or { command: [...] }
//! ```
//!
//! An agent's scenario is requests to a fresh session, with a check on each
//! answer. One request takes `request` and `check`; several take `steps`,
//! and a `suspend` step suspends the session and resumes it on the next
//! request:
//!
//! ```yaml
//! kind: Scenario
//! version: v1alpha1
//! goal: Summarise the open pull requests of acme/app, then recall them
//! runs: 5
//! steps:
//!   - request: { method: POST, path: /v1/summaries, body: '{"repository":"acme/app"}' }
//!     check: { answer: { status: 200, body: "pull request" } }
//!   - suspend: true
//!   - request: { method: GET, path: /v1/summaries/latest }
//!     check: { answer: { status: 200, body: "acme/app" } }
//! ```
//!
//! A service's scenario is one request, with a check on the answer, which must
//! also come within the `answerWithin` of its workload. It runs before a
//! version takes calls, and again and again while the version serves, unless
//! `during: proof` keeps it to the first of these, as for a request that
//! leaves something behind:
//!
//! ```yaml
//! kind: Scenario
//! version: v1alpha1
//! goal: A paid order answers with its receipt
//! during: proof
//! request: { method: POST, path: /pay, body: '{"order":"test-0001"}' }
//! check: { answer: { status: 200, body: '"paid":\s*true' } }
//! ```
//!
//! A model's scenario is a check that it still answers well: messages to
//! send, with an expression that the answer must match, or a task of the
//! same team that puts its own questions and exits with 0 when it is
//! content:
//!
//! ```yaml
//! kind: Scenario
//! version: v1alpha1
//! messages:
//!   - { role: system, content: "You are the internal support assistant." }
//!   - { role: user, content: "How do I reset my VPN token?" }
//! check: { output: "(?i)token" }    # or { task: support/contract-eval }, without messages
//! ```

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Version;
use crate::agent::UrlPath;
use crate::charter::WorkloadType;
use crate::parse::{Errors, FieldError, Validate};
use crate::values::WorkloadRef;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Scenario {
    pub kind: ScenarioKind,
    pub version: Version,
    /// What the agent is asked to achieve. The scenario of a task, an agent
    /// or a service must have it. For a service and a model it is a note that
    /// nobody sends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// `proof` keeps the scenario to the proof of a version, before it takes
    /// calls. Without it, the scenario also runs every `serve.checkEvery`
    /// while the version serves. Only a service's scenario has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub during: Option<During>,
    /// Environment variables for the run of a task.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, String>,
    /// How many times the scenario runs. Without it, the workload's pass
    /// rule gives the number. For a service it is always the pass rule's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs: Option<u32>,
    /// The request of a service's scenario, or of an agent's that has one
    /// request and no steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Request>,
    /// The requests of an agent's scenario, and the suspends between them.
    /// Every run is a fresh session, and its steps go to that one session in
    /// order. Tenir's proof of a placed agent runs them, through the door's
    /// candidate route of the version under proof.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Step>,
    /// The messages that a model's scenario sends, the last one a user's.
    /// Its `check` is `output`, on the answer to them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<Message>")]
    pub messages: Option<Vec<Message>>,
    /// How a run of a task is judged, the answer to the single request of an
    /// agent or a service, or a model's answer. An agent's steps carry a
    /// check each.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<Check>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ScenarioKind {
    Scenario,
}

/// The part of a service's life that a scenario is kept to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum During {
    /// The proof of a version, before it takes calls.
    Proof,
}

/// How a run of the scenario is judged. Exactly one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub enum Check {
    /// The agent's exit code.
    ExitCode(u8),
    /// A regular expression that the output of a task's agent, or a model's
    /// answer, must match.
    Output(String),
    /// A command that runs inside the sandbox when the run ends and must
    /// exit with 0.
    Command(Vec<String>),
    /// The answer to a request to an agent or a service.
    Answer(AnswerCheck),
    /// A task of the model's own team, as `team/name`, that puts its own
    /// questions to the model and exits with 0 when the answers are good.
    Task(WorkloadRef),
}

/// One message of a conversation with a model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Message {
    /// Who says it.
    pub role: Role,
    pub content: String,
}

/// Who says a message to a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The instructions that the conversation starts with.
    System,
    /// Whoever asks.
    User,
    /// The model, in an answer it gave before.
    Assistant,
}

/// What an answer must look like.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnswerCheck {
    /// The HTTP status of the answer.
    pub status: u16,
    /// A regular expression that the answer's body must match. Only the first
    /// 64 KiB of a body are read. For a service, a match that needs the end of
    /// the text, such as one with `$`, does not count at the place where a
    /// longer body was cut.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// One request to an agent's session or to a service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// The HTTP method. Without it, `GET`.
    #[serde(default)]
    pub method: Method,
    /// The path on the server of the agent or the service.
    pub path: UrlPath,
    /// The request's body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// What type the body is, such as `text/csv`. Without it, a body that is
    /// JSON is sent as `application/json`. Only a service's request has it.
    #[serde(
        default,
        rename = "contentType",
        skip_serializing_if = "Option::is_none"
    )]
    pub content_type: Option<String>,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "UPPERCASE")]
pub enum Method {
    #[default]
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    /// The method as it is sent: `GET`.
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
        }
    }
}

/// One step of an agent's scenario: a request with the check on its answer,
/// or a suspend. A suspend step suspends the session and resumes it on the
/// next request, which proves that what the agent keeps survives a suspend.
/// Tenir's proof of a placed agent runs them: a suspend step sends the
/// door's suspend call, and passes once the session's save is in storage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Step {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Request>,
    /// The check on the answer to `request`: `answer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<Check>,
    /// Suspends the session. A step has either `request` or `suspend`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suspend: bool,
}

impl Scenario {
    /// Whether the scenario makes requests, as an agent's and a service's
    /// do, where a task's scenario judges a run.
    pub fn is_for_agent(&self) -> bool {
        self.request.is_some() || !self.steps.is_empty()
    }

    /// Whether the scenario is for a model: it sends messages, or names a
    /// task that puts questions to the model.
    pub fn is_for_model(&self) -> bool {
        self.messages.is_some() || matches!(self.check, Some(Check::Task(_)))
    }

    /// Why the scenario does not suit a workload of this type, if it does
    /// not. Which type a scenario suits is not in its own file: it is the
    /// type of the workload it sits next to.
    pub fn misfit(&self, workload: WorkloadType) -> Option<&'static str> {
        match (workload, self.is_for_model(), self.is_for_agent()) {
            (WorkloadType::Task, true, _) => Some(
                "it asks a model, and a task's scenario judges a run: give it a goal, and a check of exitCode, output or command",
            ),
            (WorkloadType::Agent, true, _) => Some(
                "it asks a model, and an agent's scenario makes requests: give it a goal, and request or steps",
            ),
            (WorkloadType::Task, false, true) => {
                Some("it makes requests, and a task's scenario judges a run, not answers")
            }
            (WorkloadType::Agent, false, false) => Some(
                "it judges a run, and an agent's scenario makes requests and checks the answers",
            ),
            (WorkloadType::Agent, false, true) => self.misfit_of_requests_for_an_agent(),
            (WorkloadType::Task, false, false) | (WorkloadType::Model, true, _) => None,
            (WorkloadType::Model, false, true) => Some(
                "it makes requests to an agent's session, and a model has none: write messages, and check: { output: … } on the answer",
            ),
            (WorkloadType::Service, true, _) => Some(
                "it asks a model, and a service's scenario sends one request: give it a goal, a request, and check: { answer: { status: 200 } }",
            ),
            (WorkloadType::Service, false, false) => Some(
                "it judges a run, and a service's scenario sends one request: write request, and check: { answer: { status: 200 } }",
            ),
            (WorkloadType::Service, false, true) => self.misfit_of_requests_for_a_service(),
            (WorkloadType::Model, false, false) => Some(
                "it judges a run, and a model runs nothing of its team's: write messages, and check: { output: … } on the answer",
            ),
        }
    }
}

impl Scenario {
    /// The file of an agent's single request and of a service's look alike:
    /// only the type of the workload tells what neither may hold.
    fn misfit_of_requests_for_an_agent(&self) -> Option<&'static str> {
        if self.during.is_some() {
            return Some(
                "it says during: proof, which is for a service: an agent's scenarios run in its proofs alone, so take during out",
            );
        }
        self.request
            .as_ref()
            .is_some_and(|request| request.content_type.is_some())
            .then_some(
                "its request says contentType, which only a service's scenario sends: take contentType out",
            )
    }

    fn misfit_of_requests_for_a_service(&self) -> Option<&'static str> {
        if !self.steps.is_empty() {
            return Some(
                "it has steps, and a service keeps nothing between requests: write one request and its check, and a scenario of its own for each other request",
            );
        }
        self.runs.is_some().then_some(
            "it has runs, and a service's pass rule says for every scenario how many rounds count: take runs out",
        )
    }
}

impl Validate for Scenario {
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Errors::default();
        if self.during.is_some()
            && (self.is_for_model() || !self.steps.is_empty() || self.request.is_none())
        {
            errors.push(
                "during",
                "a service's scenario is one request: write request and check: { answer: { status: 200 } }. No other type's has during",
            );
        }
        match &self.goal {
            Some(goal) if goal.trim().is_empty() => errors.push("goal", "must not be empty"),
            None if !self.is_for_model() => errors.push("", "missing field `goal`"),
            _ => {}
        }
        for name in self.settings.keys() {
            let ok = name
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_uppercase() || b == b'_')
                && name
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
            if !ok {
                errors.push(
                    format!("settings.{name}"),
                    "an environment variable name is upper-case letters, digits and _",
                );
            }
        }
        if let Some(runs) = self.runs
            && !(1..=100).contains(&runs)
        {
            errors.push("runs", "must be between 1 and 100");
        }
        if self.is_for_model() {
            self.validate_model(&mut errors);
        } else if self.is_for_agent() {
            self.validate_agent(&mut errors);
        } else {
            match &self.check {
                // As it always read: the task's check is the one that is missing.
                None => errors.push(
                    "",
                    "missing field `check`: a task's scenario has one, and an agent's has `request` or `steps`",
                ),
                Some(Check::Answer(_)) => errors.push(
                    "check.answer",
                    "an answer is the check on a request: add request or steps",
                ),
                Some(check) => check_valid(&mut errors, "check", check),
            }
        }
        errors.into_vec()
    }
}

impl Scenario {
    fn validate_model(&self, errors: &mut Errors) {
        if !self.settings.is_empty() {
            errors.push(
                "settings",
                "a model has no environment to set: remove settings",
            );
        }
        for (field, there) in [
            ("request", self.request.is_some()),
            ("steps", !self.steps.is_empty()),
        ] {
            if there {
                errors.push(
                    field,
                    "only an agent's scenario has it: a model gets messages",
                );
            }
        }
        match (&self.messages, &self.check) {
            (Some(_), Some(Check::Task(_))) => errors.push(
                "messages",
                "the task named in check puts its own questions: remove messages, or check the answer with output",
            ),
            (None, _) => {}
            (Some(messages), check) => {
                match messages.last() {
                    None => errors.push(
                        "messages",
                        "must have at least one, such as { role: user, content: \"How do I reset my token?\" }",
                    ),
                    Some(last) if last.role != Role::User => errors.push(
                        format!("messages[{}].role", messages.len() - 1),
                        "must be user: the model answers the last message",
                    ),
                    Some(_) => {}
                }
                for (i, message) in messages.iter().enumerate() {
                    if message.content.trim().is_empty() {
                        errors.push(format!("messages[{i}].content"), "must not be empty");
                    }
                }
                match check {
                    Some(check @ Check::Output(_)) => check_valid(errors, "check", check),
                    None => errors.push(
                        "check",
                        "the messages need a check on the answer: write check: { output: … }, an expression that it must match",
                    ),
                    Some(_) => errors.push(
                        "check",
                        "a model's answer is checked with output, an expression that it must match",
                    ),
                }
            }
        }
    }

    /// What is wrong with the scenario of an agent or of a service: the file
    /// does not say which of the two it sits next to.
    fn validate_agent(&self, errors: &mut Errors) {
        if !self.settings.is_empty() {
            errors.push(
                "settings",
                "an agent's session has the environment of its version, and so has a service's copy: a scenario sets none",
            );
        }
        if let Some(why) = self.request.as_ref().and_then(content_type_problem) {
            errors.push("request.contentType", why);
        }
        match (&self.request, self.steps.is_empty()) {
            (Some(_), false) => errors.push("request", "write one request, or steps: not both"),
            (Some(_), true) => match &self.check {
                Some(check) => answer_valid(errors, "check", check),
                None => errors.push("check", "the request needs a check on its answer"),
            },
            (None, false) => {
                if self.check.is_some() {
                    errors.push("check", "with steps, each request carries its own check");
                }
            }
            (None, true) => {}
        }
        if self.request.is_none() && !self.steps.is_empty() {
            let mut requests = 0;
            for (i, step) in self.steps.iter().enumerate() {
                let field = format!("steps[{i}]");
                if step
                    .request
                    .as_ref()
                    .is_some_and(|r| r.content_type.is_some())
                {
                    errors.push(
                        format!("{field}.request.contentType"),
                        "only a service's request has it, and a service's scenario has no steps: take contentType out",
                    );
                }
                match (&step.request, step.suspend) {
                    (Some(_), false) => {
                        requests += 1;
                        match &step.check {
                            Some(check) => answer_valid(errors, &format!("{field}.check"), check),
                            None => errors.push(
                                format!("{field}.check"),
                                "a request needs a check on its answer",
                            ),
                        }
                    }
                    (None, true) => {
                        if step.check.is_some() {
                            errors
                                .push(format!("{field}.check"), "a suspend has no answer to check");
                        }
                    }
                    (Some(_), true) => {
                        errors.push(&field, "a step is a request or a suspend, not both")
                    }
                    (None, false) => errors.push(&field, "a step is a request, or `suspend: true`"),
                }
            }
            if requests == 0 {
                errors.push("steps", "at least one step must be a request");
            }
            if self.steps.last().is_some_and(|s| s.suspend) {
                errors.push(
                    format!("steps[{}]", self.steps.len() - 1),
                    "a suspend at the end proves nothing: follow it with a request",
                );
            }
        }
    }
}

/// What is wrong with the type that a request says its body has.
pub(crate) fn content_type_problem(request: &Request) -> Option<String> {
    let kind = request.content_type.as_ref()?;
    if !is_content_type(kind) {
        return Some(format!(
            "{kind:?} is not the type of a body: write one such as text/csv"
        ));
    }
    request.body.is_none().then(|| {
        "the request has no body to say the type of: add body, or take contentType out".to_owned()
    })
}

/// Whether `text` can be the value of a `Content-Type` header: `type/subtype`,
/// with its parameters if it has any, and nothing that would end the header.
fn is_content_type(text: &str) -> bool {
    let token = |t: &str| {
        !t.is_empty()
            && t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
    };
    let (kind, parameters) = text.split_once(';').unwrap_or((text, ""));
    kind.trim_end()
        .split_once('/')
        .is_some_and(|(a, b)| token(a) && token(b))
        && parameters
            .bytes()
            .all(|b| b.is_ascii_graphic() || b == b' ')
}

/// The check on a request is an answer, with a status a server can send and a
/// body pattern that compiles.
pub(crate) fn answer_valid(errors: &mut Errors, field: &str, check: &Check) {
    match check {
        Check::Answer(answer) => {
            if !(100..=599).contains(&answer.status) {
                errors.push(format!("{field}.answer.status"), "not an HTTP status");
            }
            if let Some(pattern) = &answer.body
                && let Err(e) = regex::Regex::new(pattern)
            {
                errors.push(
                    format!("{field}.answer.body"),
                    format!("not a valid pattern: {e}"),
                );
            }
        }
        _ => errors.push(
            field,
            "the check on an answer is `answer: { status, body }`",
        ),
    }
}

fn check_valid(errors: &mut Errors, field: &str, check: &Check) {
    match check {
        Check::Output(pattern) => {
            if let Err(e) = regex::Regex::new(pattern) {
                errors.push(
                    format!("{field}.output"),
                    format!("not a valid pattern: {e}"),
                );
            }
        }
        Check::Command(argv) => {
            if argv.first().is_none_or(|program| program.trim().is_empty()) {
                errors.push(format!("{field}.command"), "must name a program to run");
            }
        }
        Check::ExitCode(_) | Check::Answer(_) | Check::Task(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::from_yaml;

    fn scenario(body: &str) -> Result<Scenario, Vec<FieldError>> {
        from_yaml(&format!(
            "kind: Scenario\nversion: v1alpha1\ngoal: Keep a note\n{body}"
        ))
    }

    fn errors(body: &str) -> Vec<FieldError> {
        scenario(body).unwrap_err()
    }

    fn has(errors: &[FieldError], field: &str, text: &str) -> bool {
        errors
            .iter()
            .any(|e| e.field == field && e.message.contains(text))
    }

    #[test]
    fn a_task_s_scenario_is_read_as_before() {
        let s = scenario("check: { output: \"^## Release\" }\n").unwrap();
        assert_eq!(s.check, Some(Check::Output("^## Release".into())));
        assert!(!s.is_for_agent());
        assert_eq!(s.misfit(WorkloadType::Task), None);
        assert!(s.misfit(WorkloadType::Agent).is_some());
        assert!(has(&errors(""), "", "missing field `check`"));
        assert!(has(
            &errors("check: { answer: { status: 200 } }\n"),
            "check.answer",
            "add request or steps"
        ));
        let json = serde_json::to_value(&s).unwrap();
        assert!(json.get("steps").is_none() && json.get("request").is_none());
    }

    #[test]
    fn an_agent_s_scenario_has_one_request_or_steps_with_a_suspend() {
        let one =
            scenario("request: { path: /healthz }\ncheck: { answer: { status: 200, body: ok } }\n")
                .unwrap();
        assert!(one.is_for_agent());
        assert_eq!(one.request.as_ref().unwrap().method, Method::Get);
        assert_eq!(one.misfit(WorkloadType::Agent), None);
        assert!(one.misfit(WorkloadType::Task).is_some());

        let many = scenario(
            "steps:\n  - request: { method: POST, path: /v1/summaries, body: '{}' }\n    check: { answer: { status: 200 } }\n  - suspend: true\n  - request: { path: /v1/summaries/latest }\n    check: { answer: { status: 200, body: acme } }\n",
        )
        .unwrap();
        assert_eq!(many.steps.len(), 3);
        assert!(many.steps[1].suspend);
        assert_eq!(many.steps[0].request.as_ref().unwrap().method, Method::Post);
        let back: Scenario = serde_json::from_value(serde_json::to_value(&many).unwrap()).unwrap();
        assert_eq!(back, many);
    }

    #[test]
    fn an_agent_s_scenario_says_what_is_wrong() {
        let request = "request: { path: /x }\n";
        let step = "  - request: { path: /x }\n    check: { answer: { status: 200 } }\n";
        assert!(has(
            &errors(request),
            "check",
            "needs a check on its answer"
        ));
        assert!(has(
            &errors(&format!("{request}check: {{ exitCode: 0 }}\n")),
            "check",
            "`answer"
        ));
        assert!(has(
            &errors(&format!("{request}check: {{ answer: {{ status: 7 }} }}\n")),
            "check.answer.status",
            "not an HTTP status"
        ));
        assert!(has(
            &errors(&format!(
                "{request}check: {{ answer: {{ status: 200, body: \"(\" }} }}\n"
            )),
            "check.answer.body",
            "not a valid pattern"
        ));
        assert!(has(
            &errors(&format!(
                "{request}steps:\n{step}check: {{ answer: {{ status: 200 }} }}\n"
            )),
            "request",
            "not both"
        ));
        assert!(has(
            &errors(&format!(
                "steps:\n{step}check: {{ answer: {{ status: 200 }} }}\n"
            )),
            "check",
            "each request carries its own"
        ));
        assert!(has(
            &errors("steps:\n  - request: { path: /x }\n"),
            "steps[0].check",
            "needs a check"
        ));
        assert!(has(
            &errors("steps:\n  - suspend: true\n"),
            "steps",
            "at least one step"
        ));
        assert!(has(
            &errors(&format!("steps:\n{step}  - suspend: true\n")),
            "steps[1]",
            "proves nothing"
        ));
        assert!(has(
            &errors("steps:\n  - {}\n"),
            "steps[0]",
            "or `suspend: true`"
        ));
        assert!(has(
            &errors(&format!(
                "steps:\n  - suspend: true\n    check: {{ answer: {{ status: 200 }} }}\n{step}"
            )),
            "steps[0].check",
            "no answer to check"
        ));
        assert!(has(
            &errors(&format!(
                "steps:\n  - {{ request: {{ path: /x }}, suspend: true }}\n{step}"
            )),
            "steps[0]",
            "a request or a suspend, not both"
        ));
        assert!(has(
            &errors(&format!(
                "settings: {{ A: b }}\n{request}check: {{ answer: {{ status: 200 }} }}\n"
            )),
            "settings",
            "sets none"
        ));
        assert!(scenario("request: { path: x }\ncheck: { answer: { status: 200 } }\n").is_err());
    }
}
