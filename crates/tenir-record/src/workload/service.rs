// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the file of a service says: `serve` in a service's own form,
//! `settings`, and which of the other types' fields it may not have.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::{AskFirst, Serve, Sessions, WhileOpen, Workload, keys};
use crate::agent::{Caller, Per, UrlPath};
use crate::charter::WorkloadType;
use crate::parse::Errors;
use crate::service::{
    CHECK_EVERY_DEFAULT, PORT_DEFAULT, answer_problem, check_callers, check_every_problem,
    pass_problem, port_problem, setting_problem, team_problem,
};
use crate::values::{AnswerTime, Duration};

/// What a service's file says that no other type's does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceWorkload {
    pub serve: ServiceServe,
    /// The environment variables of every copy.
    pub settings: BTreeMap<String, String>,
}

/// How a service is called. Each request stands alone, and any copy answers
/// it. Its callers reach it at `http://<name>.tenir-services-<team>.svc`, on
/// port 80.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ServiceServe {
    /// The path that answers 200 when a copy can take requests. An accepted
    /// service has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<UrlPath>,
    /// The port that the image listens on, from 1024 to 65535. Without it,
    /// 8080. Tenir sets it as `PORT`, so an image that reads `PORT` needs
    /// nothing. Callers use port 80 whatever it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u32>,
    /// Who may call: `team/name` for another service, or `namespace:name` for
    /// every pod of a namespace, which is none of Tenir's own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callers: Vec<Caller>,
    /// How long one answer may take, such as `300ms` or `2s`, at most 5
    /// minutes. A scenario whose answer takes longer fails. An accepted
    /// service has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_within: Option<AnswerTime>,
    /// How often the scenarios run against the version that serves: 1, 2, 3,
    /// 4, 5, 6, 10, 12, 15, 20 or 30 minutes, or 1, 2, 3, 4, 6, 8, 12 or 24
    /// hours. Without it, 10 minutes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_every: Option<Duration>,
}

impl ServiceServe {
    /// The port that the image listens on, with the default filled in.
    pub fn port(&self) -> u32 {
        self.port.unwrap_or(PORT_DEFAULT)
    }

    /// How often the scenarios run, with the default filled in.
    pub fn check_every(&self) -> Duration {
        self.check_every
            .clone()
            .unwrap_or_else(|| Duration::parse(CHECK_EVERY_DEFAULT).expect("a duration"))
    }
}

/// How a workload is called: as an agent has it, or as a service has it. A
/// model has `callers` alone.
// The file is read before its type is known, so what an agent could have
// written is read as an agent's, which holds a model's, and holds a service's
// that uses nothing of its own.
#[derive(Serialize, JsonSchema)]
#[serde(untagged)]
#[schemars(rename = "WorkloadServe")]
pub(super) enum ServeFile {
    Agent(Serve),
    Service(ServiceServe),
    #[schemars(skip)]
    Model {
        callers: Vec<Caller>,
    },
}

impl<'de> Deserialize<'de> for ServeFile {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        /// The fields of both forms.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields, rename_all = "camelCase")]
        struct Any {
            #[serde(default)]
            per: Per,
            ready: Option<UrlPath>,
            port: Option<u32>,
            #[serde(default)]
            callers: Vec<Caller>,
            #[serde(default)]
            tenants_from: Vec<Caller>,
            resume_within: Option<Duration>,
            answer_within: Option<AnswerTime>,
            check_every: Option<Duration>,
            suspend_after: Option<Duration>,
            sessions: Option<Sessions>,
            #[serde(default)]
            move_everyone: bool,
        }
        let any = Any::deserialize(d)?;
        let whole_seconds = any
            .answer_within
            .as_ref()
            .map(|within| Duration::parse(&within.to_string()));
        let agents = any.port.is_none()
            && any.check_every.is_none()
            && !matches!(whole_seconds, Some(Err(_)));
        let serve = Serve {
            per: any.per,
            ready: any.ready.clone(),
            callers: any.callers.clone(),
            tenants_from: any.tenants_from,
            resume_within: any.resume_within,
            answer_within: whole_seconds.and_then(Result::ok),
            suspend_after: any.suspend_after,
            sessions: any.sessions,
            move_everyone: any.move_everyone,
        };
        if agents {
            return Ok(ServeFile::Agent(serve));
        }
        if !only_a_service_s(&serve) {
            // From a file, `Validate::misplaced` has said which field it is.
            return Err(serde::de::Error::custom(
                "it has fields of an agent's serve and of a service's",
            ));
        }
        Ok(ServeFile::Service(ServiceServe {
            ready: any.ready,
            port: any.port,
            callers: any.callers,
            answer_within: any.answer_within,
            check_every: any.check_every,
        }))
    }
}

/// Whether `serve` has nothing that a service's has not.
fn only_a_service_s(serve: &Serve) -> bool {
    *serve
        == Serve {
            ready: serve.ready.clone(),
            callers: serve.callers.clone(),
            answer_within: serve.answer_within.clone(),
            ..Serve::default()
        }
}

impl ServeFile {
    /// As an agent's, unless it has what only a service's has.
    pub(super) fn into_agent(self) -> Option<Serve> {
        match self {
            ServeFile::Agent(serve) => Some(serve),
            ServeFile::Service(_) => None,
            ServeFile::Model { callers } => Some(Serve {
                callers,
                ..Serve::default()
            }),
        }
    }

    /// As a service's, unless it has what only an agent's has.
    pub(super) fn into_service(self) -> Option<ServiceServe> {
        match self {
            ServeFile::Service(serve) => Some(serve),
            ServeFile::Agent(serve) if only_a_service_s(&serve) => Some(ServiceServe {
                ready: serve.ready,
                callers: serve.callers,
                answer_within: serve
                    .answer_within
                    .map(|d| AnswerTime::parse(&d.to_string()).expect("it reads every duration")),
                ..ServiceServe::default()
            }),
            ServeFile::Agent(_) => None,
            ServeFile::Model { callers } => Some(ServiceServe {
                callers,
                ..ServiceServe::default()
            }),
        }
    }
}

/// What the file of a task or an agent has of a service's.
pub(super) fn not_a_service(errors: &mut Errors, document: &Value, kind: WorkloadType) {
    if document.get("settings").is_some() {
        errors.push(
            "settings",
            format!("only a service has settings: take them out of this {kind}, whose image holds its own"),
        );
    }
    for key in ["port", "checkEvery"] {
        if document.pointer(&format!("/serve/{key}")).is_some() {
            errors.push(
                format!("serve.{key}"),
                format!("only a service has it: take {key} out of this {kind}"),
            );
        }
    }
    if let Some(text) = document
        .pointer("/serve/answerWithin")
        .and_then(Value::as_str)
        && let Err(not) = Duration::parse(text)
    {
        errors.push(
            "serve.answerWithin",
            match AnswerTime::parse(text) {
                Ok(_) => format!("is {text}, and only a service counts in thousandths of a second: write whole seconds, such as 2s"),
                Err(_) => not,
            },
        );
    }
}

/// What the file of a service has that a service has not. A field that no
/// type has is left to the reading, which lists those there are.
pub(super) fn a_service(errors: &mut Errors, document: &Value) {
    for key in keys(document) {
        let why = match key {
            "run" => {
                "a service has no schedule and no finish time, since it answers whenever it is called: take out run"
            }
            "keep" => "a service keeps nothing between requests: take out keep",
            "model" => {
                "only a workload of type model has it: take out model, or write type: model to serve one"
            }
            "traffic" => {
                "only a model has classes of calls: take out traffic, and say how fast the service answers under serve.answerWithin"
            }
            "replicas" => {
                "Tenir sets how many copies run: take out replicas, and write the most there may be as allocation.atOnce"
            }
            _ => continue,
        };
        errors.push(key, why);
    }
    for key in document.get("serve").into_iter().flat_map(keys) {
        let why = match key {
            "per" => {
                "a service has no sessions and no tenants, since any copy answers any request: take out per"
            }
            "sessions" => "a service has no sessions to count or to end: take out sessions",
            "suspendAfter" => {
                "a service is not suspended, since its copies go on running: take out suspendAfter"
            }
            "resumeWithin" => {
                "a service is never resumed, since its copies go on running: take out resumeWithin"
            }
            "moveEveryone" => {
                "every call to a service goes to its new version at once: take out moveEveryone"
            }
            "tenantsFrom" => "a service has no tenants for a caller to name: take out tenantsFrom",
            _ => continue,
        };
        errors.push(format!("serve.{key}"), why);
    }
    for key in document.get("reach").into_iter().flat_map(keys) {
        let why = match key {
            "repositories" => {
                "checking out a repository for a service is not built: take out repositories"
            }
            "agents" => "calling an agent from a service is not built: take out agents",
            "models" => "calling a model from a service is not built: take out models",
            "model" => {
                "calling a model from a service is not built: take out model. For a model outside, name its host under hosts, and ask ops for a credential for that host"
            }
            _ => continue,
        };
        errors.push(format!("reach.{key}"), why);
    }
    if document.pointer("/allocation/gpus").is_some() {
        errors.push(
            "allocation.gpus",
            "only a model holds GPUs: take out gpus, and write the cpu and memory of one copy, and atOnce, the most copies at once",
        );
    }
    let settings = document.get("settings").and_then(Value::as_object);
    for (name, value) in settings.into_iter().flatten() {
        if value.is_number() || value.is_boolean() {
            errors.push(
                format!("settings.{name}"),
                "a variable's value is text: write it in quotes, exactly as you mean it",
            );
        }
    }
}

impl Workload {
    /// What a service's file still lacks before it can be accepted, beside
    /// its image and its allocation.
    pub(super) fn service_missing(&self) -> Vec<&'static str> {
        let serve = self.service.as_ref().map(|s| &s.serve);
        [
            (
                serve.is_none_or(|s| s.ready.is_none()),
                "a ready path (serve.ready)",
            ),
            (
                serve.is_none_or(|s| s.answer_within.is_none()),
                "how long an answer may take (serve.answerWithin)",
            ),
            // One that nobody may call holds its copies for nobody.
            (
                serve.is_none_or(|s| s.callers.is_empty()),
                "a caller (serve.callers)",
            ),
        ]
        .into_iter()
        .filter_map(|(lacks, what)| lacks.then_some(what))
        .collect()
    }

    pub(super) fn validate_service(&self, errors: &mut Errors) {
        if let Some(why) = team_problem(&self.team) {
            errors.push("team", why);
        }
        if let Some(why) = self.pass.as_ref().and_then(pass_problem) {
            errors.push("pass", why);
        }
        if self.while_open == WhileOpen::Pause {
            errors.push(
                "whileOpen",
                "a service that serves is not paused: take out whileOpen",
            );
        }
        for asked in &self.ask_first {
            let word = match asked {
                AskFirst::Image | AskFirst::Hosts | AskFirst::Callers => continue,
                AskFirst::Model => "model",
                AskFirst::Tools => "tools",
                AskFirst::Repositories => "repositories",
                AskFirst::Agents => "agents",
            };
            errors.push(
                "askFirst",
                format!("a service has image, hosts and callers to ask about: take out {word}"),
            );
        }
        let Some(service) = &self.service else {
            return;
        };
        let serve = &service.serve;
        for (field, why) in [
            ("serve.port", serve.port.and_then(port_problem)),
            (
                "serve.answerWithin",
                serve.answer_within.as_ref().and_then(answer_problem),
            ),
            (
                "serve.checkEvery",
                serve.check_every.as_ref().and_then(check_every_problem),
            ),
        ] {
            if let Some(why) = why {
                errors.push(field, why);
            }
        }
        check_callers(errors, "serve.callers", &serve.callers);
        for name in service.settings.keys() {
            if let Some(why) = setting_problem(name) {
                errors.push(format!("settings.{name}"), why);
            }
        }
    }
}
