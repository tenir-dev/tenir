// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A workload, written by the AI crew and drafted by Tenir. It names no
//! components.
//!
//! ```yaml
//! kind: Workload
//! version: v1alpha1
//! type: task
//! team: growth
//! image: ghcr.io/acme/release-notes-agent@sha256:9f2c…
//! run: { schedule: "0 7 * * 1-5", finishWithin: 10m }
//! reach:
//!   model: growth-openai          # a credential the charter lets the team use
//!   hosts: [api.github.com]
//!   repositories: [https://github.com/acme/app.git]
//! pass: 4 of 5
//! allocation: { cpu: "1", memory: 2Gi, atOnce: 1 }
//! askFirst: [image, model, tools, hosts, repositories]
//! whileOpen: keep-last-version
//! ```
//!
//! Its scenarios live next to it, under `scenarios/<name>/scenario.yaml`.
//!
//! An agent is a workload of type `agent`: an image that serves HTTP, run as
//! one actor for each session or tenant. It has `serve` and `keep` where a
//! task has `run`:
//!
//! ```yaml
//! kind: Workload
//! version: v1alpha1
//! type: agent
//! team: growth
//! image: ghcr.io/acme/release-helper@sha256:4be1…
//! serve:
//!   per: session                # or tenant
//!   ready: /healthz             # answers 200 when the agent can take requests
//!   callers: [support/nightly-triage, "pod:support/helpdesk"]
//!   resumeWithin: 5s
//!   answerWithin: 2m
//!   suspendAfter: 10m
//!   sessions: { max: 200, expireAfter: 7d }
//! keep: { files: [/data], saveEvery: 1h }
//! reach: { model: growth-openai, hosts: [api.github.com] }
//! pass: 4 of 5
//! allocation: { cpu: "1", memory: 2Gi, atOnce: 20 }   # one running session; atOnce sessions run at once
//! askFirst: [image, model, tools, hosts, agents, callers]
//! ```
//!
//! A model is a workload of type `model`: files that Tenir serves, for calls
//! that come in the classes of `traffic`. It runs nothing of the team's, so
//! it has no image, and none of what an image needs:
//!
//! ```yaml
//! kind: Workload
//! version: v1alpha1
//! type: model
//! team: support
//! model:
//!   source: hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5
//!   name: support-assistant       # what callers send as "model"
//! serve: { callers: [growth/triage, "pod:support-apps/assistant"] }
//! traffic:                        # the first class matters most
//!   chat:
//!     shape: { prompt: 2300, sharedPrefix: 2000, output: 250, turns: 8, gap: 60s }
//!     slo: { ttft: 1s, tpot: 50ms, goodput: 99% }
//!   batch:
//!     shape: { prompt: 1500, output: 120 }
//!     sheddable: true
//! pass: 9 of 10
//! allocation: { gpus: { nvidia-h100-80gb: 6 } }
//! ```
//!
//! A service is a workload of type `service`: an image that serves HTTP, run
//! as copies of one another that keep nothing between two requests:
//!
//! ```yaml
//! kind: Workload
//! version: v1alpha1
//! type: service
//! team: shop
//! image: ghcr.io/acme/shop/checkout@sha256:9f2c…
//! serve:
//!   ready: /healthz             # answers 200 when a copy can take requests
//!   callers: [shop/cart, "namespace:web"]
//!   answerWithin: 300ms
//!   checkEvery: 10m             # how often its scenarios run while it serves
//! settings: { LOG_LEVEL: info }
//! reach: { hosts: [api.stripe.com] }
//! pass: 4 of 5
//! allocation: { cpu: 500m, memory: 512Mi, atOnce: 6 }   # one copy; atOnce copies at most
//! ```

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::Version;
use crate::agent::{
    Caller, EXPIRE_AFTER_DEFAULT, KeptDir, Per, SESSIONS_MAX_DEFAULT, SessionLimits, UrlPath,
};
use crate::charter::WorkloadType;
use crate::model::name_problems;
use crate::name::Name;
use crate::parse::{Errors, FieldError, Validate};
use crate::traffic::{NO_CLASS, Traffic};
use crate::values::{Duration, GitUrl, Host, ImageRef, ModelSource, Quantity, WorkloadRef};

mod service;

use service::ServeFile;
pub use service::{ServiceServe, ServiceWorkload};

/// A workload as it is read. A task, an agent and a service have an image,
/// and a model has `model`: a file with both, or with neither, is not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workload {
    pub kind: WorkloadKind,
    pub version: Version,
    pub workload_type: WorkloadType,
    pub team: Name,
    /// The image of a task, an agent or a service. A model has none.
    pub image: Option<ImageRef>,
    /// All that a model's file says of the model. Only a model has it, and
    /// then nothing below but `pass` says anything: its callers and its GPUs
    /// are here, not in `serve` and `allocation`.
    pub model: Option<ModelWorkload>,
    /// How a service is called, and its settings. Only a service has it, and
    /// has it always.
    pub service: Option<ServiceWorkload>,
    pub run: Run,
    /// How an agent is called. A service's is in `service`, so that nothing
    /// takes its copies for sessions.
    pub serve: Option<Serve>,
    pub keep: Option<Keep>,
    pub reach: WorkloadReach,
    pub pass: Option<PassRule>,
    pub allocation: Option<WorkloadAllocation>,
    pub ask_first: Vec<AskFirst>,
    pub while_open: WhileOpen,
}

/// What a model's file says of the model. A declaration needs the source
/// alone, and what it leaves out is empty here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelWorkload {
    /// Where the model's files are.
    pub source: ModelSource,
    /// The name that callers send as `model`.
    pub name: Option<Name>,
    /// Who may call it.
    pub callers: Vec<Caller>,
    /// The classes of its calls, in the order of their priority.
    pub traffic: Traffic,
    /// The most GPUs it may hold at once, by type.
    pub gpus: BTreeMap<Name, u32>,
}

// A workload file as it is written, for each type of workload. Which fields
// a type has is told by [`Validate::misplaced`], from the file itself.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct WorkloadFile {
    kind: WorkloadKind,
    version: Version,
    #[serde(rename = "type")]
    workload_type: WorkloadType,
    /// The team that owns the workload. It names the directory:
    /// `workloads/<team>/<name>/`.
    team: Name,
    /// The image of a task, an agent or a service, which must have one. A
    /// declaration may name a tag; an accepted workload is pinned by digest.
    /// Where the charter names a registry, an accepted agent's image is under
    /// it: Tenir copies a declared image there by its digest, and the gate
    /// refuses an agent's file that names an image outside it. A model has
    /// `model` instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image: Option<ImageRef>,
    /// The model to serve. Only a model has it, and must.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<ModelFile>,
    /// How a task runs. An agent, a model and a service have `serve` instead.
    #[serde(default, skip_serializing_if = "Run::is_empty")]
    run: Run,
    /// How an agent is called, per session or per tenant, how a service is
    /// called, or who may call a model, which has `callers` here and nothing
    /// else. A task has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    serve: Option<ServeFile>,
    /// The environment variables of every copy of a service, each a text. A
    /// change of one is a new version of the service. They are read by
    /// whoever reads this repository, so never write a secret here: ops give
    /// it as a credential. Tenir sets `PORT` itself. Only a service has them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    settings: BTreeMap<String, String>,
    /// The classes of a model's calls, by their names. The order is their
    /// priority: when there is no room for all, the first class with an `slo`
    /// is served first, and a sheddable one after all of those. A model has at
    /// least one class with an `slo`, and only a model has any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Traffic")]
    traffic: Option<Traffic>,
    /// What each session of an agent keeps. Only an agent has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keep: Option<Keep>,
    /// What a task or an agent may reach, or the `hosts` that a service may.
    /// A model reaches nothing.
    #[serde(
        default,
        deserialize_with = "said",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "WorkloadReach")]
    reach: Option<WorkloadReach>,
    /// How many runs of each scenario must pass, out of how many. For a
    /// service, how many of the last rounds of its checks, out of at most 20.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pass: Option<PassRule>,
    /// What the workload may use, out of the team's allocation: one run of a
    /// task, one running session of an agent, one copy of a service, or the
    /// whole of a model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    allocation: Option<AllocationFile>,
    /// What Tenir must ask the owner before changing. Without it, a task
    /// asks about its image, model, tools, hosts and repositories, an agent
    /// about its image, model, tools, hosts, agents and callers, and a
    /// service about its image, hosts and callers. A model has none: its team
    /// accepts each change of its file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<AskFirst>")]
    ask_first: Option<Vec<AskFirst>>,
    /// What runs while a decision about the workload is open. A model has
    /// none, and a service is never paused: both go on answering.
    #[serde(
        default,
        deserialize_with = "said",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "WhileOpen")]
    while_open: Option<WhileOpen>,
}

/// A field that is there: an empty one is an error, as for a field that is
/// not optional.
fn said<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// The model to serve.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(
    deny_unknown_fields,
    expecting = "the model with its source, such as { source: hf://Qwen/Qwen3-8B }"
)]
#[schemars(rename = "Model")]
struct ModelFile {
    /// Where the model's files are. A declaration may leave the revision of
    /// one on Hugging Face out, or name a branch; an accepted model names
    /// the full commit.
    source: ModelSource,
    /// The name that callers send as `model`: at most 30 lowercase letters,
    /// digits and inner hyphens, starting with a letter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<Name>,
}

/// What a workload may use: `cpu`, `memory` and `atOnce` for a task, an
/// agent or a service, and `gpus` for a model.
#[derive(Serialize, JsonSchema)]
#[serde(untagged)]
#[schemars(rename = "WorkloadShare")]
enum AllocationFile {
    Runs(WorkloadAllocation),
    Model(ModelAllocation),
}

/// What a model may use, out of the team's allocation.
#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ModelAllocation {
    /// The most GPUs that the model may hold at once, by type, those that
    /// prove a change of it included. Its CPU and memory are what the
    /// charter gives with each GPU.
    gpus: BTreeMap<Name, u32>,
}

impl<'de> Deserialize<'de> for AllocationFile {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(
            deny_unknown_fields,
            rename_all = "camelCase",
            expecting = "what the workload may use: { cpu: 500m, memory: 1Gi, atOnce: 1 }, or { gpus: { nvidia-h100-80gb: 1 } } for a model"
        )]
        struct Any {
            cpu: Option<Quantity>,
            memory: Option<Quantity>,
            at_once: Option<u32>,
            gpus: Option<BTreeMap<Name, u32>>,
        }
        let any = Any::deserialize(d)?;
        match any {
            Any {
                cpu: None,
                memory: None,
                at_once: None,
                gpus: Some(gpus),
            } => Ok(AllocationFile::Model(ModelAllocation { gpus })),
            Any { gpus: Some(_), .. } => Err(D::Error::custom(
                "a task and an agent have cpu, memory and atOnce, and a model has gpus alone",
            )),
            Any {
                cpu,
                memory,
                at_once,
                gpus: None,
            } => Ok(AllocationFile::Runs(WorkloadAllocation {
                cpu: cpu.ok_or_else(|| D::Error::missing_field("cpu"))?,
                memory: memory.ok_or_else(|| D::Error::missing_field("memory"))?,
                at_once: at_once.ok_or_else(|| D::Error::missing_field("atOnce"))?,
            })),
        }
    }
}

impl<'de> Deserialize<'de> for Workload {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let file = WorkloadFile::deserialize(d)?;
        // From a file, [`Validate::misplaced`] has said which field it is.
        let mixed = || {
            D::Error::custom(
                "a task or an agent has an image, a model has model, and a service has an image and settings",
            )
        };
        let kind = file.workload_type;
        if kind != WorkloadType::Service && !file.settings.is_empty() {
            return Err(mixed());
        }
        let (serve, service) = match (kind, file.serve) {
            (WorkloadType::Service, serve) => {
                let serve = serve.map(|s| s.into_service().ok_or_else(mixed));
                let serve = serve.transpose()?.unwrap_or_default();
                let settings = file.settings;
                (None, Some(ServiceWorkload { serve, settings }))
            }
            (WorkloadType::Task | WorkloadType::Agent | WorkloadType::Model, serve) => {
                let serve = serve.map(|s| s.into_agent().ok_or_else(mixed));
                (serve.transpose()?, None)
            }
        };
        let (image, model, serve, allocation) = match kind {
            WorkloadType::Task | WorkloadType::Agent | WorkloadType::Service => {
                if file.model.is_some() || file.traffic.is_some() {
                    return Err(mixed());
                }
                let image = file.image.ok_or_else(|| D::Error::missing_field("image"))?;
                let allocation = match file.allocation {
                    None => None,
                    Some(AllocationFile::Runs(allocation)) => Some(allocation),
                    Some(AllocationFile::Model(_)) => return Err(mixed()),
                };
                (Some(image), None, serve, allocation)
            }
            WorkloadType::Model => {
                let said = file.model.ok_or_else(|| D::Error::missing_field("model"))?;
                let serve = serve.unwrap_or_default();
                let callers = serve.callers.clone();
                let its_own = serve
                    == Serve {
                        callers: callers.clone(),
                        ..Serve::default()
                    };
                let gpus = match file.allocation {
                    None => BTreeMap::new(),
                    Some(AllocationFile::Model(allocation)) => allocation.gpus,
                    Some(AllocationFile::Runs(_)) => return Err(mixed()),
                };
                if !its_own
                    || file.image.is_some()
                    || !file.run.is_empty()
                    || file.keep.is_some()
                    || file.reach.is_some()
                    || file.ask_first.is_some()
                    || file.while_open.is_some()
                {
                    return Err(mixed());
                }
                let model = ModelWorkload {
                    source: said.source,
                    name: said.name,
                    callers,
                    traffic: file.traffic.unwrap_or_default(),
                    gpus,
                };
                (None, Some(model), None, None)
            }
        };
        Ok(Workload {
            kind: file.kind,
            version: file.version,
            ask_first: file
                .ask_first
                .unwrap_or_else(|| AskFirst::defaults_for(file.workload_type)),
            workload_type: file.workload_type,
            team: file.team,
            image,
            model,
            service,
            run: file.run,
            serve,
            keep: file.keep,
            reach: file.reach.unwrap_or_default(),
            pass: file.pass,
            allocation,
            while_open: file.while_open.unwrap_or_default(),
        })
    }
}

impl From<Workload> for WorkloadFile {
    fn from(w: Workload) -> Self {
        let ServiceWorkload {
            serve: of_service,
            settings,
        } = w.service.unwrap_or_default();
        let of_service = (of_service != ServiceServe::default()).then_some(of_service);
        let file = WorkloadFile {
            kind: w.kind,
            version: w.version,
            workload_type: w.workload_type,
            team: w.team,
            image: w.image,
            model: None,
            run: w.run,
            serve: w
                .serve
                .map(ServeFile::Agent)
                .or(of_service.map(ServeFile::Service)),
            settings,
            traffic: None,
            keep: w.keep,
            reach: None,
            pass: w.pass,
            allocation: w.allocation.map(AllocationFile::Runs),
            ask_first: None,
            while_open: None,
        };
        match w.model {
            None => WorkloadFile {
                reach: Some(w.reach),
                ask_first: Some(w.ask_first),
                while_open: Some(w.while_open),
                ..file
            },
            Some(model) => WorkloadFile {
                model: Some(ModelFile {
                    source: model.source,
                    name: model.name,
                }),
                serve: (!model.callers.is_empty()).then_some(ServeFile::Model {
                    callers: model.callers,
                }),
                traffic: (!model.traffic.is_empty()).then_some(model.traffic),
                allocation: (!model.gpus.is_empty())
                    .then_some(AllocationFile::Model(ModelAllocation { gpus: model.gpus })),
                ..file
            },
        }
    }
}

impl Serialize for Workload {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        WorkloadFile::from(self.clone()).serialize(s)
    }
}

impl JsonSchema for Workload {
    fn schema_name() -> Cow<'static, str> {
        "Workload".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut schema = WorkloadFile::json_schema(generator);
        // Both are read as optional, since each type must have its own.
        for (key, value) in [
            (
                "if",
                serde_json::json!({ "properties": { "type": { "const": "model" } } }),
            ),
            ("then", serde_json::json!({ "required": ["model"] })),
            ("else", serde_json::json!({ "required": ["image"] })),
        ] {
            schema.insert(key.into(), value);
        }
        schema
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum WorkloadKind {
    Workload,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Run {
    /// A five-field cron schedule. Without one, the workload runs on demand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<Schedule>,
    /// The deadline of one run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_within: Option<Duration>,
}

impl Run {
    pub fn is_empty(&self) -> bool {
        self == &Run::default()
    }
}

/// How an agent is called and kept running. Without `per`, one actor serves
/// each session.
///
/// What this release does with an agent: Tenir places an accepted agent and
/// its team's session driver, and a caller that the agent lists reaches it
/// through the door, one actor for each session. Its session driver
/// suspends a session idle for `suspendAfter`, saves one that runs past
/// `saveEvery`, deletes one idle for `sessions.expireAfter`, ends one at its
/// caller's `DELETE …/_tenir/session`, and keeps at most `atOnce` running by
/// suspending the quietest. It suspends the sessions on a worker that is
/// draining, and reverts a session to its last durable save when Agent
/// Substrate reads it crashed, or when its process answered nothing to two
/// requests in a row. Tenir drafts a declared agent from its image, which
/// it copies into the charter's registry by its digest and inspects, and,
/// where the trial needs nothing a person must approve, runs it once
/// before it proposes it: one session of a draft version that serves
/// nobody, at the charter's draft allocation, through the door's candidate
/// route. The trial reads the ready path and times the cold start; an
/// image that does not answer 200 there on port 80, or whose session never
/// comes up within the wakeup probe's time, is not proposed. A start over
/// 8 seconds at its declared CPU is said on the card and proposed all the
/// same, since it may include the image's pull, and the draft proposes
/// `resumeWithin` from a measured start. Once an agent is placed and its
/// callers are let in, its scenarios prove it, each run in a fresh session
/// through the door's candidate route, and the proof times one resume
/// against `resumeWithin`. Tenir does not yet take a placed agent off. A
/// change of a placed
/// agent's `callers`, `resumeWithin`, `answerWithin`, `suspendAfter`,
/// `sessions` or `moveEveryone`, here, of `keep.saveEvery`, of the hosts,
/// repositories and agents it reaches, or of its `atOnce` is no new
/// version: once it is accepted, Tenir places the agent again, and the
/// change holds once the door serves the new placement and the team's
/// session driver has read it. A change of `ready` here, or of its image,
/// its limits, its kept directories or its model is a new version: Tenir
/// places the accepted file beside the version that serves, whole, tries it
/// through its candidate route before it serves anyone, and once it passes
/// gives it to new sessions; the sessions on the version that served stay
/// on it, or move to the new one at their next suspend when it is marked
/// `moveEveryone`, and Tenir drops that version once no session is on it.
/// A change of `per` or `tenantsFrom`, which every version shares, waits
/// whole, the placed callers and reach staying in force.
///
/// What a caller sees. A request that comes while its session is being
/// suspended waits for the suspend, up to 2 seconds, and is then let in, and
/// the router resumes the session; past that, and while its session is being
/// ended, it gets 503 with `Retry-After: 2`. An end cuts the session's
/// requests in flight. A request still uploading its body after
/// `answerWithin` (5 minutes without it) and 5 seconds is no longer counted
/// in flight, so the session's next suspend can cut it. When the worker a
/// session runs on is going (its pod is being deleted), the session is
/// suspended at its first moment without a request in flight, and 2 minutes
/// after the worker began to go at the latest, which cuts a request still
/// in flight; a request that comes meanwhile waits for that suspend, as for
/// any, and the next one resumes the session on another worker with its
/// kept files. After a change of the leading session driver, a draining
/// worker's sessions are suspended only once the new leader has led for the
/// agent's `answerWithin` and 5 seconds, or at their 2 minutes if that
/// comes first, still before the worker stops. A session that crashed (its
/// sandbox or its worker gone without warning, or a failed resume) gets one
/// error and is then restored to its last durable save: the first request
/// after the crash reads 503 with Agent Substrate's router's words for a
/// crashed session (`… unavailable: … got: ACTOR_STATE_CRASHED …`), the
/// session driver then reads the session and restores it, and the next
/// request gets it as of its last save, its answers
/// carrying `Tenir-Session-Restored` with a time no later than that save, in
/// RFC 3339 UTC, until it is saved again, and work written after that time
/// is gone. With no request, the session driver finds the crash within half
/// a minute and restores it then. The time can be earlier than the true last save, never later.
/// The header belongs to the replica of the session driver that restored the
/// session, so after a change of the leading session driver the session's
/// callers stop reading it before its next save. It is the session driver's alone: the door drops a
/// `Tenir-Session-Restored` that the agent sets on its own answer. A session with no durable save (one that crashed before its
/// first save), and one that crashed again after three restores within ten
/// minutes, is not restored: it is refused 503 with no `Retry-After`, and a
/// retry gets the same answer until its caller ends it. One that crashed
/// again after a restore by a session driver that began to lead less than
/// ten minutes before is restored when that driver has led for ten
/// minutes, or sooner, once its own restore of the session is ten minutes
/// old: until then it is refused 503 with a `Retry-After` of the seconds
/// left. A session whose process exited while its sandbox runs is read
/// running by Agent Substrate, and its router answers each of its requests
/// itself with 503 and Envoy's words, `upstream connect error or
/// disconnect/reset before headers. reset reason: connection termination`.
/// Once two requests of the session in a row, the second sent a second or
/// more after the first one's answer and within a minute of it, got that
/// answer from the router, with
/// no answer of the agent's own between them, the session is restored to
/// its last durable save as after a crash. A request sent within about 2
/// seconds of the second one still reads the router's 503, since the
/// session driver waits that long for a late word of an answer of the
/// agent's own before it restores; a request after that waits for the
/// restore, finds the session at its last save, and its answers carry
/// `Tenir-Session-Restored`. From the first such 503 until the agent's
/// process answers again, a minute passes or the restore is over, the
/// session gets no save at `saveEvery` and no idle suspend, so that the
/// save it goes back to is one taken before its process stopped answering. So an agent whose
/// process answers nothing to two requests in a row, by exiting or by
/// closing the connection without an answer, is put back to its last save,
/// and what it wrote since is gone; an agent that answers 503 itself is
/// left as it is, whatever its body. Such a session with no durable save,
/// or past the three restores within ten minutes (one, for a session
/// driver that began to lead less than ten minutes before), is left as it
/// is, in its place: each request gets the router's 503 until its caller
/// ends it with `DELETE …/_tenir/session`, and the same name then opens a
/// new session, which starts without the files the old one kept. A request
/// cut by the session driver's own suspend, restore or end, or sent before
/// a session driver that began to lead had led for `answerWithin` and 5
/// seconds, does not count towards the two. Candidate sessions do not count towards
/// `sessions.max` and have a cap of their own, as many, and each is deleted
/// after 10 minutes without a request, whatever `expireAfter` says. The
/// team's scenario account ends a candidate session it opened with `DELETE
/// …/_candidate/<version>/_tenir/session`, naming it as it opened it: by its
/// `Tenir-Session`, or by its `Tenir-Tenant` where the agent serves per
/// tenant, which ends its own candidate actor and never the serving tenant
/// of that name, which no caller ends. The
/// team's scenario account, `tenir-scenario` in `tenir-runs-<team>`, and no
/// other caller, suspends its own candidate session with `POST
/// …/_candidate/<version>/_tenir/suspend` and its `Tenir-Session` (and
/// `Tenir-Tenant` where the agent serves per tenant): the session driver
/// suspends the session synchronously and answers 204 once its save is in
/// storage, and the session's next request resumes it. A session that does
/// not run is answered in words that say why: 404 when there is no such
/// session (a version the agent's file does not hold is 404 too, told apart
/// by its words, which name the version), 409 when it is suspended already
/// or its end is under way, which says nothing of storage: only a 204 says
/// the save is in storage, and
/// 503 with no `Retry-After` when Agent Substrate reads it crashed. While
/// another suspend of it is under way, or its save goes on past 27 seconds,
/// the answer is 503 with `Retry-After: 2`, and a retry reads 204 or 409.
/// The door waits 30 seconds for the session driver's answer to that call,
/// and 3 seconds for every other. Any other caller, and that call on the
/// serving route, gets 501, as for a call the session driver does not
/// offer. After a
/// change of the leading session driver, an agent that runs `atOnce`
/// sessions refuses to resume a suspended one, 503 with `Retry-After: 5`,
/// for up to `answerWithin` and 5 seconds, since the new leader cannot yet
/// know which running session is quiet; and no session is deleted before
/// the new leader has itself seen it go without a request for
/// `expireAfter`. While no replica of the session driver leads, as during
/// that change, and when the driver answers later than 3 seconds or cannot
/// be reached, the door answers 503 itself, with `Retry-After: 2`,
/// `tenir-door-refusal: no-driver` and a sentence that names the request's
/// id: a retry is right. A session that the driver finds or opens slowly
/// goes on being found or opened after the door gives up, and a retry gets
/// in once it is. An agent whose file the session driver has not read yet,
/// one just placed or one whose file it cannot read after a restart, is
/// refused 503 with `Retry-After: 2`, and 404 means that a read of the
/// team's agents within the last second found no such agent. A door pod
/// that stops, as each release rolls them, tells its callers to move to the
/// other pod and waits for its requests in flight, at least 10 seconds and
/// at most 315: a request that reached it in its first 10 seconds and is
/// answered within its `answerWithin` finishes, and one still in flight at
/// 315 seconds is cut.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Serve {
    /// `session`: one actor for each caller and `Tenir-Session` value.
    /// `tenant`: one actor for each tenant.
    #[serde(default)]
    pub per: Per,
    /// The path that answers 200 when the agent can take requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<UrlPath>,
    /// Who may call: `team/name` for a Tenir task or agent, or
    /// `pod:namespace/account` for a pod's service account.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callers: Vec<Caller>,
    /// For `per: tenant` only: the callers trusted to name the tenant in
    /// `Tenir-Tenant`. Without it, each caller is its own tenant.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tenants_from: Vec<Caller>,
    /// How soon a suspended session answers again, at most 8 seconds. A
    /// declared agent's draft proposes it from the cold start its trial
    /// measured, and the card says when a declared one cannot hold. A proof
    /// of a placed agent times one resume of a fresh session against it, and
    /// a resume over it leaves the agent unmet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_within: Option<Duration>,
    /// How long one answer may take, at most 5 minutes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_within: Option<Duration>,
    /// How long a session goes without a request in flight before it is
    /// suspended, synchronously when the agent keeps files. Without it, 10
    /// minutes. The next request resumes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspend_after: Option<Duration>,
    /// How many sessions may exist, and how long an idle one is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Sessions>,
    /// Marks this version "move everyone": each session is to move to it at
    /// its next suspend, instead of finishing on the version it started on,
    /// once it serves new sessions: the session driver moves the sessions to
    /// the version its file marks so. It keeps the same files as the version
    /// it replaces. The mark
    /// holds for the version it came with and for no later one: a later
    /// version that carries it still is refused, and one without it moves
    /// nobody.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub move_everyone: bool,
}

/// How many sessions of an agent may exist, and how long an idle one is
/// kept.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Sessions {
    /// The most sessions that may exist, running or suspended. Without it,
    /// 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
    /// How long a session that gets no request is kept before it is deleted
    /// with its files. Without it, 7 days. A caller that comes back with the
    /// same session name gets a new, empty session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expire_after: Option<Duration>,
}

impl Serve {
    /// The session limits, with the defaults filled in.
    pub fn session_limits(&self) -> SessionLimits {
        let sessions = self.sessions.clone().unwrap_or_default();
        SessionLimits {
            max: sessions.max.unwrap_or(SESSIONS_MAX_DEFAULT),
            expire_after: sessions
                .expire_after
                .unwrap_or_else(|| Duration::parse(EXPIRE_AFTER_DEFAULT).expect("a duration")),
        }
    }

    /// The most sessions that may exist.
    pub fn sessions_max(&self) -> u32 {
        self.sessions
            .as_ref()
            .and_then(|s| s.max)
            .unwrap_or(SESSIONS_MAX_DEFAULT)
    }
}

/// What each session of an agent keeps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Keep {
    /// The directories that are to survive a suspend, a new version, a
    /// replaced worker and a Substrate upgrade. Nothing else is to. They
    /// survive a suspend and the resume after it, and a worker's end: the
    /// session is suspended before its worker goes, and resumes on another
    /// with them. A session that crashes goes back to them as of its last
    /// save.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<KeptDir>,
    /// How often a session that never goes idle is saved: a suspend that
    /// waits until its files are in storage, at the session's first moment
    /// with no request in flight once it has run this long. Without it, 1
    /// hour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_every: Option<Duration>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkloadReach {
    /// The model credential, by name, out of those the charter gives the team:
    /// for a model outside. A model of this platform goes under `models`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Name>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<Host>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<GitUrl>,
    /// Agents this workload may call, as `team/name`. Each of them lists
    /// this workload among its callers. A task's runs and an agent's
    /// sessions call one at `https://agents.tenir-door.svc/<team>/<name>/`,
    /// the door's address on every platform, with an `Authorization` header
    /// of any value, in whose place the egress gateway puts a token for the
    /// calling run or session. To an agent that serves each session it sends
    /// a `Tenir-Session` header that names the session; to an agent that
    /// serves each tenant it sends no `Tenir-Session`, which that agent
    /// refuses, and is its own tenant, or names one in `Tenir-Tenant` when
    /// the agent lists it in `tenantsFrom`. A workload that an agent no
    /// longer lists keeps the rule, and its calls are answered 403 in the
    /// session driver's words, which name it. A trial run of a task does not
    /// call the agents it names, since its gateway holds no rule for the
    /// door, so what the trial measures does not include the call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<WorkloadRef>,
    /// Models of this platform that this workload may call, as `team/name`.
    /// `model` is something else: the credential of a model outside. Each
    /// model lists this workload under its `serve.callers`, and that list
    /// decides who may call it: a workload that names one model reaches the
    /// door of them all, and any other that lists it answers it too. Name it
    /// here all the same, since a workload's proof waits for the models that it
    /// names. A task's runs and an agent's sessions call one at
    /// `https://workloads.tenir-models.svc/<team>/<name>/v1`, with an
    /// `Authorization` header of any value, in whose place the egress gateway
    /// puts a token for the calling run or session. A workload that a model
    /// no longer lists is answered 403, in words that name it. A trial run
    /// does not call the models its workload names, as it calls no agent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<WorkloadRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WorkloadAllocation {
    /// CPU for one run, one running session or one copy.
    pub cpu: Quantity,
    /// Memory for one run, one running session or one copy.
    pub memory: Quantity,
    /// How many runs may exist at once: for an agent, how many sessions may
    /// run at once, and for a service, how many copies.
    pub at_once: u32,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum AskFirst {
    Image,
    /// The model credential, and the models of this platform that a workload
    /// may call.
    Model,
    Tools,
    Hosts,
    Repositories,
    /// The agents a workload may call.
    Agents,
    /// The callers of an agent or a service. No other type asks about them.
    Callers,
}

impl AskFirst {
    /// Anything that can change what a task does.
    pub fn defaults() -> Vec<AskFirst> {
        vec![
            AskFirst::Image,
            AskFirst::Model,
            AskFirst::Tools,
            AskFirst::Hosts,
            AskFirst::Repositories,
        ]
    }

    /// What a workload of this type asks about when its file does not say:
    /// a task's, and for an agent these: image,
    /// model, tools, hosts, agents and callers. An agent has no
    /// `repositories`: the first version checks none out for it. A service
    /// reaches hosts alone, so it asks about its image, hosts and callers.
    pub fn defaults_for(kind: WorkloadType) -> Vec<AskFirst> {
        match kind {
            WorkloadType::Task => Self::defaults(),
            WorkloadType::Agent => vec![
                AskFirst::Image,
                AskFirst::Model,
                AskFirst::Tools,
                AskFirst::Hosts,
                AskFirst::Agents,
                AskFirst::Callers,
            ],
            WorkloadType::Model => Vec::new(),
            WorkloadType::Service => vec![AskFirst::Image, AskFirst::Hosts, AskFirst::Callers],
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum WhileOpen {
    /// Keep the last accepted version running.
    #[default]
    KeepLastVersion,
    /// Run nothing until the decision is answered.
    Pause,
}

/// `<passes> of <runs>`, such as `4 of 5`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PassRule {
    pub passes: u32,
    pub runs: u32,
}

impl PassRule {
    pub fn parse(text: &str) -> Result<Self, String> {
        let not = || format!("{text:?} is not a pass rule such as \"4 of 5\"");
        let (passes, runs) = text.split_once(" of ").ok_or_else(not)?;
        let passes: u32 = passes.trim().parse().map_err(|_| not())?;
        let runs: u32 = runs.trim().parse().map_err(|_| not())?;
        if passes == 0 || runs == 0 || passes > runs || runs > 100 {
            return Err(format!(
                "{text:?}: passes must be at least 1 and at most the runs, and runs at most 100"
            ));
        }
        Ok(Self { passes, runs })
    }

    /// How many of `runs` runs must pass at the same share, rounded up.
    pub fn required_of(&self, runs: u32) -> u32 {
        (u64::from(self.passes) * u64::from(runs)).div_ceil(u64::from(self.runs)) as u32
    }
}

impl fmt::Display for PassRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} of {}", self.passes, self.runs)
    }
}

impl Serialize for PassRule {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for PassRule {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for PassRule {
    fn schema_name() -> Cow<'static, str> {
        "PassRule".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "pattern": "^[0-9]+ of [0-9]+$",
            "description": "How many runs must pass, out of how many, such as \"4 of 5\"."
        })
    }
}

/// A schedule that a Kubernetes CronJob accepts: five fields, or one of the
/// `@hourly`-style shorthands, in UTC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    text: String,
}

const SHORTHANDS: [&str; 7] = [
    "@yearly",
    "@annually",
    "@monthly",
    "@weekly",
    "@daily",
    "@midnight",
    "@hourly",
];
const NAMES: [&str; 19] = [
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC", "SUN",
    "MON", "TUE", "WED", "THU", "FRI", "SAT",
];

impl Schedule {
    pub fn parse(text: &str) -> Result<Self, String> {
        let not =
            |why: String| format!("{text:?} is not a schedule a Kubernetes CronJob accepts: {why}");
        if text.starts_with('@') {
            return if SHORTHANDS.contains(&text) {
                Ok(Self {
                    text: text.to_owned(),
                })
            } else {
                Err(not("unknown shorthand".into()))
            };
        }
        let fields: Vec<&str> = text.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(not(format!("it has {} fields instead of 5", fields.len())));
        }
        for token in fields.iter().flat_map(|f| f.split([',', '-', '/'])) {
            let upper = token.to_ascii_uppercase();
            let ok = token == "*"
                || token == "?"
                || (!token.is_empty() && token.bytes().all(|b| b.is_ascii_digit()))
                || NAMES.contains(&upper.as_str());
            if !ok {
                return Err(not(format!("{token:?} is not a number, a name or *")));
            }
        }
        croner::parser::CronParser::builder()
            .seconds(croner::parser::Seconds::Disallowed)
            .year(croner::parser::Year::Disallowed)
            .build()
            .parse(text)
            .map_err(|e| not(e.to_string()))?;
        Ok(Self {
            text: text.to_owned(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// When the schedule next starts a run after `after`, in seconds since
    /// 1970, reading it in UTC as a CronJob does.
    pub fn next_after(&self, after: i64) -> Option<i64> {
        let fields = match self.text.as_str() {
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@monthly" => "0 0 1 * *",
            "@weekly" => "0 0 * * 0",
            "@daily" | "@midnight" => "0 0 * * *",
            "@hourly" => "0 * * * *",
            other => other,
        };
        let cron = croner::parser::CronParser::builder()
            .seconds(croner::parser::Seconds::Disallowed)
            .year(croner::parser::Year::Disallowed)
            .build()
            .parse(fields)
            .ok()?;
        let start = jiff::Timestamp::from_second(after)
            .ok()?
            .to_zoned_datetime(jiff::tz::TimeZone::UTC);
        let next = cron.find_next_occurrence(&start, false).ok()?;
        Some(next.timestamp().as_second())
    }
}

impl fmt::Display for Schedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl Serialize for Schedule {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.text)
    }
}

impl<'de> Deserialize<'de> for Schedule {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for Schedule {
    fn schema_name() -> Cow<'static, str> {
        "Schedule".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "description": "A five-field cron schedule, or @hourly, @daily, @weekly, @monthly or @yearly, in UTC."
        })
    }
}

/// How far a workload file has been filled in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completeness {
    /// What the owner pointed at. Tenir still has to draft the rest.
    Declared,
    /// Everything but the scenarios, for a type that needs them. Accepted
    /// like this, it runs as a draft: a task expires unless its owner adds
    /// scenarios, and what serves callers goes on.
    Draft,
    /// Everything, with the scenarios of a type that needs them. Accepted like
    /// this, it can be kept. A model needs no scenario: its classes say what
    /// is kept, and a draft holds no GPU.
    Complete,
}

impl Workload {
    /// What is still missing before the workload can be accepted, given how
    /// many scenarios sit next to it.
    pub fn missing(&self, scenarios: usize) -> Vec<&'static str> {
        let mut missing = Vec::new();
        match self.workload_type {
            WorkloadType::Task | WorkloadType::Agent | WorkloadType::Service => {
                if self.image.as_ref().is_none_or(|i| i.digest().is_none()) {
                    missing.push("an image pinned by digest");
                }
                if self.allocation.is_none() {
                    missing.push("an allocation");
                }
            }
            WorkloadType::Model => {}
        }
        match self.workload_type {
            WorkloadType::Task => {
                if self.run.finish_within.is_none() {
                    missing.push("a finish time");
                }
            }
            // An agent has no finish time: it serves until it is retired.
            // How soon a suspended session answers again is its promise.
            WorkloadType::Agent => {
                if self
                    .serve
                    .as_ref()
                    .is_none_or(|serve| serve.resume_within.is_none())
                {
                    missing.push("a resume time");
                }
                // Without a ready path a template has no wakeup probe, and
                // Substrate sends requests before the agent listens.
                if self
                    .serve
                    .as_ref()
                    .is_none_or(|serve| serve.ready.is_none())
                {
                    missing.push("a ready path (serve.ready)");
                }
                // An agent that nobody may call serves nobody, and its
                // session settings are refused.
                if self
                    .serve
                    .as_ref()
                    .is_none_or(|serve| serve.callers.is_empty())
                {
                    missing.push("a caller");
                }
            }
            WorkloadType::Model => match &self.model {
                None => missing.push("the model to serve (model.source)"),
                Some(model) => {
                    if model.source.unpinned().is_some() {
                        missing.push("the full commit of the model (model.source)");
                    }
                    if model.name.is_none() {
                        missing.push("the name that its callers send (model.name)");
                    }
                    // A model that nobody may call holds its GPUs for nobody.
                    if model.callers.is_empty() {
                        missing.push("a caller (serve.callers)");
                    }
                    if model.traffic.is_empty() {
                        missing.push("a class of calls (traffic)");
                    }
                    if model.gpus.is_empty() {
                        missing.push("the GPUs it may hold (allocation.gpus)");
                    }
                }
            },
            WorkloadType::Service => missing.extend(self.service_missing()),
        }
        if scenarios > 0 && self.pass.is_none() {
            missing.push("a pass rule for the scenarios");
        }
        missing
    }

    pub fn completeness(&self, scenarios: usize) -> Completeness {
        if !self.missing(scenarios).is_empty() {
            return Completeness::Declared;
        }
        match self.workload_type {
            WorkloadType::Task | WorkloadType::Agent | WorkloadType::Service if scenarios == 0 => {
                Completeness::Draft
            }
            WorkloadType::Task
            | WorkloadType::Agent
            | WorkloadType::Model
            | WorkloadType::Service => Completeness::Complete,
        }
    }

    pub fn runs_on_schedule(&self) -> bool {
        self.run.schedule.is_some()
    }

    /// Whether `other` would become the same session version as this one:
    /// the same image, ready path, CPU and memory limits and kept
    /// directories, which are what an agent's template holds. A change that
    /// leaves them alone, such as a resize of `atOnce` or a new caller, is
    /// no new version.
    pub fn same_session_version(&self, other: &Workload) -> bool {
        let limits = |w: &Workload| {
            w.allocation
                .as_ref()
                .map(|a| (a.cpu.clone(), a.memory.clone()))
        };
        let ready = |w: &Workload| w.serve.as_ref().and_then(|s| s.ready.clone());
        let files = |w: &Workload| {
            w.kept_files()
                .iter()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>()
        };
        self.image == other.image
            && ready(self) == ready(other)
            && limits(self) == limits(other)
            && files(self) == files(other)
    }

    /// This file with its memory limit set to `memory`, as the keeper's own
    /// resize writes it. A resize of an agent is a new version, and the
    /// "move everyone" mark holds for the version it came with alone, so the
    /// resize drops it: a resize that kept it would be refused.
    pub fn resized_memory(&self, memory: Quantity) -> Self {
        let mut resized = self.clone();
        if let Some(allocation) = resized.allocation.as_mut() {
            allocation.memory = memory;
        }
        if let Some(serve) = resized.serve.as_mut() {
            serve.move_everyone = false;
        }
        resized
    }

    /// The directories the workload keeps, in the order written.
    pub fn kept_files(&self) -> &[KeptDir] {
        self.keep.as_ref().map_or(&[], |k| k.files.as_slice())
    }
}

impl Validate for Workload {
    fn misplaced(document: &Value) -> Vec<FieldError> {
        let mut errors = Errors::default();
        match document
            .get("type")
            .and_then(|kind| WorkloadType::deserialize(kind).ok())
        {
            Some(kind @ (WorkloadType::Task | WorkloadType::Agent)) => {
                not_a_model(&mut errors, document, kind);
                service::not_a_service(&mut errors, document, kind);
            }
            Some(WorkloadType::Model) => a_model(&mut errors, document),
            Some(WorkloadType::Service) => service::a_service(&mut errors, document),
            None if document["type"].is_null() => errors.push(
                "type",
                "missing field `type`: write `task`, `agent`, `model` or `service`",
            ),
            None => {}
        }
        errors.into_vec()
    }

    /// The classes of a model's calls stand in the order of their priority,
    /// which the map they were read from has lost.
    fn restore(&mut self, text: &str) -> Result<(), FieldError> {
        #[derive(Deserialize)]
        struct Ordered {
            traffic: Keys,
        }
        if let Some(model) = &mut self.model
            && model.traffic.len() > 1
        {
            let Ordered { traffic } = serde_saphyr::from_str(text).map_err(|e| {
                FieldError::new("traffic", format!("its order cannot be read: {e}"))
            })?;
            model.traffic.in_order(&traffic.0);
        }
        Ok(())
    }

    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Errors::default();
        if let Some(allocation) = &self.allocation {
            if allocation.cpu.millis() == 0 {
                errors.push("allocation.cpu", "must be more than zero");
            }
            if allocation.memory.millis() == 0 {
                errors.push("allocation.memory", "must be more than zero");
            }
            if allocation.at_once == 0 {
                errors.push("allocation.atOnce", "must be at least 1");
            }
        }
        if self
            .run
            .finish_within
            .as_ref()
            .is_some_and(|d| d.seconds() == 0)
        {
            errors.push("run.finishWithin", "must be longer than zero");
        }
        duplicates(&mut errors, "reach.hosts", &self.reach.hosts);
        duplicates(&mut errors, "reach.repositories", &self.reach.repositories);
        duplicates(&mut errors, "reach.agents", &self.reach.agents);
        duplicates(&mut errors, "reach.models", &self.reach.models);
        duplicates(&mut errors, "askFirst", &self.ask_first);
        match self.workload_type {
            WorkloadType::Task => self.validate_task(&mut errors),
            WorkloadType::Agent => self.validate_agent(&mut errors),
            WorkloadType::Model => self.validate_model(&mut errors),
            WorkloadType::Service => self.validate_service(&mut errors),
        }
        errors.into_vec()
    }
}

/// The keys of a map, in the order they are written.
struct Keys(Vec<String>);

impl<'de> Deserialize<'de> for Keys {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct InOrder;
        impl<'de> serde::de::Visitor<'de> for InOrder {
            type Value = Keys;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a map")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Keys, A::Error> {
                let mut keys = Vec::new();
                while let Some((key, serde::de::IgnoredAny)) = map.next_entry()? {
                    keys.push(key);
                }
                Ok(Keys(keys))
            }
        }
        d.deserialize_map(InOrder)
    }
}

/// What the file of a task or an agent has of a model's.
fn not_a_model(errors: &mut Errors, document: &Value, kind: WorkloadType) {
    if document.get("model").is_some() {
        errors.push(
            "model",
            format!("only a workload of type model has it: write type: model to serve a model. One of this platform that this {kind} calls goes under reach.models, as team/name, and the credential of one outside under reach.model"),
        );
    }
    if document.get("traffic").is_some() {
        errors.push(
            "traffic",
            format!("only a model has classes of calls: remove it from this {kind}"),
        );
    }
    if document.pointer("/allocation/gpus").is_some() {
        errors.push(
            "allocation.gpus",
            format!(
                "only a model holds GPUs: remove it, since this {kind} has cpu, memory and atOnce"
            ),
        );
    }
    models_mixed_up(errors, document);
}

/// `reach.model`, the credential of a model outside, and `reach.models`, the
/// models of this platform, written the one for the other.
fn models_mixed_up(errors: &mut Errors, document: &Value) {
    let texts = |value: &Value| -> Vec<String> {
        let one = std::slice::from_ref(value);
        let items = value.as_array().map_or(one, Vec::as_slice);
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    if let Some(model) = document.pointer("/reach/model") {
        let named = texts(model);
        if model.is_array() || named.iter().any(|text| text.contains('/')) {
            let named = if named.is_empty() {
                "team/name".to_owned()
            } else {
                named.join(", ")
            };
            errors.push(
                "reach.model",
                format!("names the credential of a model outside, one name with no slash: for a model of this platform write models: [{named}]"),
            );
        }
    }
    if let Some(models) = document.pointer("/reach/models") {
        if let Some(name) = texts(models).iter().find(|text| !text.contains('/')) {
            errors.push(
                "reach.models",
                format!("names models of this platform, each as team/name, and {name:?} is not one: for the credential of a model outside write model: {name}"),
            );
        } else if let Some(name) = models.as_str() {
            errors.push("reach.models", format!("is a list: write models: [{name}]"));
        }
    }
}

/// What the file of a model has that a model has not, and what it must say.
fn a_model(errors: &mut Errors, document: &Value) {
    if document.get("model").is_none_or(Value::is_null) {
        errors.push(
            "model",
            "must say which model to serve: write model: { source: hf://Qwen/Qwen3-8B }, or your own",
        );
    } else if document
        .get("model")
        .and_then(Value::as_object)
        .is_some_and(|model| model.get("source").is_none_or(Value::is_null))
    {
        errors.push(
            "model.source",
            "must say where the model's files are: write source: hf://Qwen/Qwen3-8B, or your own",
        );
    }
    for key in keys(document) {
        let why = match key {
            "kind" | "version" | "type" | "team" | "model" | "serve" | "traffic" | "pass"
            | "allocation" => continue,
            "image" => {
                "a model has no image, since Tenir brings the server that runs it: remove image, and say where the model's files are under model.source"
            }
            "run" => {
                "a model has no schedule and no finish time, since it answers whenever it is called: remove run"
            }
            "keep" => {
                "a model keeps no files, since each call brings all that it needs: remove keep"
            }
            "reach" => {
                "a model reaches nothing, since it only answers: remove reach, and say who may call it under serve.callers"
            }
            "askFirst" => {
                "a model has no such list, since its team accepts each change of its file: remove askFirst"
            }
            "whileOpen" => {
                "a model goes on answering while a decision about it is open: remove whileOpen"
            }
            _ => {
                "a model has no such field: it has model, serve, traffic, pass and allocation, and Tenir chooses how it runs"
            }
        };
        errors.push(key, why);
    }
    for key in document.get("serve").into_iter().flat_map(keys) {
        if key != "callers" {
            errors.push(
                format!("serve.{key}"),
                "a model has no sessions and none of their settings, since each call stands alone: serve has callers and nothing else",
            );
        }
    }
    if document
        .get("traffic")
        .and_then(Value::as_object)
        .is_some_and(serde_json::Map::is_empty)
    {
        errors.push("traffic", NO_CLASS);
    }
    let Some(allocation) = document.get("allocation") else {
        return;
    };
    for key in keys(allocation) {
        let why = match key {
            "cpu" | "memory" => {
                "a model takes its CPU and memory with its GPUs, as much for each as the charter says: remove it, and write gpus: { nvidia-h100-80gb: 1 }, with a type that the charter has"
            }
            "atOnce" => {
                "a model answers many calls at once, and Tenir chooses how many copies of it run: remove it, since gpus is the limit"
            }
            _ => continue,
        };
        errors.push(format!("allocation.{key}"), why);
    }
    let named = |gpus: &Value| gpus.as_object().is_some_and(|types| !types.is_empty());
    if allocation.is_object() && !allocation.get("gpus").is_some_and(named) {
        errors.push(
            "allocation.gpus",
            "must say the most GPUs that the model may hold, by type: write gpus: { nvidia-h100-80gb: 1 }, with a type that the charter has",
        );
    }
}

fn keys(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_object()
        .into_iter()
        .flat_map(|map| map.keys().map(String::as_str))
}

/// Each caller is in the list once, in a workload's file and in what is
/// placed of it.
pub(crate) fn callers_once(errors: &mut Errors, field: &str, callers: &[Caller]) {
    for (i, caller) in callers.iter().enumerate() {
        if callers[..i].contains(caller) {
            errors.push(
                format!("{field}[{i}]"),
                format!("{caller} appears more than once"),
            );
        }
    }
}

/// What is wrong with a list of callers, of an agent or of a model.
fn validate_callers(errors: &mut Errors, callers: &[Caller]) {
    callers_once(errors, "serve.callers", callers);
    no_namespaces(errors, "serve.callers", callers);
    // A team's trial account is Tenir's, for a draft version on trial alone:
    // an agent that named it would let a trial's Job reach it.
    for (i, caller) in callers.iter().enumerate() {
        if let Caller::Pod { namespace, account } = caller
            && account == crate::agent::TRIAL_ACCOUNT
            && namespace.as_str().starts_with("tenir-runs-")
        {
            errors.push(
                format!("serve.callers[{i}]"),
                "names a team's trial account, which Tenir keeps for a draft version on trial alone",
            );
        }
    }
}

/// Why `caller` is none of an agent or of a model, when it is a namespace:
/// they know a pod by the account that its token names, so a namespace alone
/// would let nobody in.
pub(crate) fn namespace_problem(caller: &Caller) -> Option<String> {
    let Caller::Namespace(namespace) = caller else {
        return None;
    };
    let instead = if namespace.as_str().starts_with("tenir-services-") {
        "a service calls no agent and no model yet, since that is not built: take it out".to_owned()
    } else if namespace.as_str().starts_with("tenir-") {
        "write the workload that calls, as team/name".to_owned()
    } else {
        format!("write pod:{namespace}/<account>, with the service account of the pod that calls")
    };
    Some(format!(
        "only a service is called by a whole namespace: {instead}"
    ))
}

/// [`namespace_problem`] of each caller in a list.
pub(crate) fn no_namespaces(errors: &mut Errors, field: &str, callers: &[Caller]) {
    for (i, caller) in callers.iter().enumerate() {
        if let Some(why) = namespace_problem(caller) {
            errors.push(format!("{field}[{i}]"), why);
        }
    }
}

impl Workload {
    fn validate_model(&self, errors: &mut Errors) {
        let Some(model) = &self.model else {
            errors.push("model", "must say which model to serve");
            return;
        };
        for why in model.name.iter().flat_map(name_problems) {
            errors.push("model.name", why);
        }
        validate_callers(errors, &model.callers);
        if !model.traffic.is_empty() {
            model.traffic.validate(errors);
        }
        for (gpu, count) in &model.gpus {
            if *count == 0 {
                errors.push(
                    format!("allocation.gpus.{gpu}"),
                    "must be at least 1: leave out a type that the model may not hold",
                );
            }
        }
    }

    fn validate_task(&self, errors: &mut Errors) {
        if self.serve.is_some() {
            errors.push("serve", "only an agent serves: a task has run");
        }
        if self.keep.is_some() {
            errors.push("keep", "only an agent keeps files: a task has run");
        }
        if self.ask_first.contains(&AskFirst::Callers) {
            errors.push("askFirst", "only an agent has callers to ask about");
        }
    }

    fn validate_agent(&self, errors: &mut Errors) {
        if !self.run.is_empty() {
            errors.push(
                "run",
                "an agent has no schedule and no finish time: it has serve",
            );
        }
        if let Some(serve) = &self.serve {
            let longer_than_zero = |errors: &mut Errors, field: &str, d: &Option<Duration>| {
                if d.as_ref().is_some_and(|d| d.seconds() == 0) {
                    errors.push(field, "must be longer than zero");
                }
            };
            longer_than_zero(errors, "serve.resumeWithin", &serve.resume_within);
            longer_than_zero(errors, "serve.answerWithin", &serve.answer_within);
            longer_than_zero(errors, "serve.suspendAfter", &serve.suspend_after);
            if let Some(sessions) = &serve.sessions {
                if sessions.max == Some(0) {
                    errors.push("serve.sessions.max", "must be at least 1");
                }
                longer_than_zero(errors, "serve.sessions.expireAfter", &sessions.expire_after);
            }
            validate_callers(errors, &serve.callers);
            duplicates(errors, "serve.tenantsFrom", &serve.tenants_from);
            no_namespaces(errors, "serve.tenantsFrom", &serve.tenants_from);
            if serve.per == Per::Session && !serve.tenants_from.is_empty() {
                errors.push(
                    "serve.tenantsFrom",
                    "only an agent that serves per tenant has it",
                );
            }
        }
        if let Some(keep) = &self.keep {
            duplicates(errors, "keep.files", &keep.files);
            for (i, dir) in keep.files.iter().enumerate() {
                if let Some(other) = keep.files[..i]
                    .iter()
                    .find(|o| o != &dir && o.overlaps(dir))
                {
                    errors.push(
                        format!("keep.files[{i}]"),
                        format!("{dir} and {other} lie one inside the other"),
                    );
                }
            }
            match &keep.save_every {
                Some(d) if d.seconds() == 0 => {
                    errors.push("keep.saveEvery", "must be longer than zero");
                }
                Some(_) if keep.files.is_empty() => {
                    errors.push("keep.saveEvery", "an agent that keeps no files saves none");
                }
                _ => {}
            }
        }
    }
}

fn duplicates<T: Ord + fmt::Debug>(errors: &mut Errors, field: &str, items: &[T]) {
    let mut seen = BTreeSet::new();
    for (i, item) in items.iter().enumerate() {
        if !seen.insert(item) {
            errors.push(
                format!("{field}[{i}]"),
                format!("{item:?} appears more than once"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::from_yaml;

    const DIGEST: &str = "sha256:9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c9f2c";

    fn workload(extra: &str, image: &str) -> Workload {
        let text = format!(
            "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: {image}\n{extra}"
        );
        from_yaml(&text).unwrap_or_else(|e| panic!("{text}\n{e:?}"))
    }

    #[test]
    fn two_quantities_of_one_amount_are_one_session_version() {
        let image = format!("ghcr.io/acme/agent@{DIGEST}");
        let with = |cpu: &str, at_once: u32| {
            workload(
                &format!("allocation: {{ cpu: \"{cpu}\", memory: 2Gi, atOnce: {at_once} }}\n"),
                &image,
            )
        };
        // `500m` and `0.5` are the same amount, and a resize of `atOnce` is
        // no new version.
        assert!(with("500m", 1).same_session_version(&with("0.5", 3)));
        assert!(!with("500m", 1).same_session_version(&with("1", 1)));
    }

    #[test]
    fn completeness_follows_from_the_content() {
        let pinned = format!("ghcr.io/acme/agent@{DIGEST}");
        let filled = "run: { finishWithin: 10m }\nallocation: { cpu: 1, memory: 2Gi, atOnce: 1 }\n";
        let with_pass = format!("{filled}pass: 4 of 5\n");
        let cases: [(&str, String, &str, usize, Completeness); 7] = [
            (
                "a tag and a team",
                "ghcr.io/acme/agent:1.0".into(),
                "",
                0,
                Completeness::Declared,
            ),
            (
                "a digest only",
                pinned.clone(),
                "",
                0,
                Completeness::Declared,
            ),
            (
                "filled in, but a tag",
                "ghcr.io/acme/agent:1.0".into(),
                filled,
                0,
                Completeness::Declared,
            ),
            (
                "no finish time",
                pinned.clone(),
                "allocation: { cpu: 1, memory: 2Gi, atOnce: 1 }\n",
                0,
                Completeness::Declared,
            ),
            (
                "filled in, no scenarios",
                pinned.clone(),
                filled,
                0,
                Completeness::Draft,
            ),
            (
                "scenarios without a pass rule",
                pinned.clone(),
                filled,
                2,
                Completeness::Declared,
            ),
            (
                "filled in with scenarios",
                pinned.clone(),
                &with_pass,
                2,
                Completeness::Complete,
            ),
        ];
        for (what, image, extra, scenarios, expected) in cases {
            let w = workload(extra, &image);
            assert_eq!(
                w.completeness(scenarios),
                expected,
                "{what}: missing {:?}",
                w.missing(scenarios)
            );
        }
    }

    fn agent(extra: &str, image: &str) -> Workload {
        let text = format!(
            "kind: Workload\nversion: v1alpha1\ntype: agent\nteam: growth\nimage: {image}\n{extra}"
        );
        from_yaml(&text).unwrap_or_else(|e| panic!("{text}\n{e:?}"))
    }

    fn agent_errors(extra: &str) -> Vec<FieldError> {
        let text = format!(
            "kind: Workload\nversion: v1alpha1\ntype: agent\nteam: growth\nimage: ghcr.io/acme/agent:1.0\n{extra}"
        );
        from_yaml::<Workload>(&text).unwrap_err()
    }

    #[test]
    fn an_agent_is_complete_with_a_resume_time_and_an_allocation_and_needs_no_finish_time() {
        let pinned = format!("ghcr.io/acme/agent@{DIGEST}");
        let serves = "serve: { callers: [support/triage], resumeWithin: 5s, ready: /healthz }\n";
        let allocation = "allocation: { cpu: 500m, memory: 1Gi, atOnce: 10 }\n";
        let cases: [(&str, String, usize, Completeness); 7] = [
            (
                "a tag",
                "ghcr.io/acme/agent:1.0".into(),
                0,
                Completeness::Declared,
            ),
            (
                "no resume time",
                format!("{allocation}pass: 4 of 5\n"),
                0,
                Completeness::Declared,
            ),
            (
                "no callers",
                format!("serve: {{ resumeWithin: 5s, ready: /healthz }}\n{allocation}"),
                0,
                Completeness::Declared,
            ),
            ("no allocation", serves.into(), 0, Completeness::Declared),
            (
                "no ready path",
                format!("serve: {{ callers: [support/triage], resumeWithin: 5s }}\n{allocation}"),
                0,
                Completeness::Declared,
            ),
            (
                "filled in, no scenarios",
                format!("{serves}{allocation}"),
                0,
                Completeness::Draft,
            ),
            (
                "filled in with scenarios",
                format!("{serves}{allocation}pass: 4 of 5\n"),
                2,
                Completeness::Complete,
            ),
        ];
        for (what, extra, scenarios, expected) in cases {
            // The first case is the tag: the other cases pin the image.
            let (image, extra) = if what == "a tag" {
                (extra, String::new())
            } else {
                (pinned.clone(), extra)
            };
            let w = agent(&extra, &image);
            assert_eq!(
                w.completeness(scenarios),
                expected,
                "{what}: missing {:?}",
                w.missing(scenarios)
            );
        }
        let bare = agent("", &pinned);
        assert_eq!(
            bare.missing(0),
            vec![
                "an allocation",
                "a resume time",
                "a ready path (serve.ready)",
                "a caller"
            ],
            "a finish time is a task's"
        );
        let nobody = agent(
            "serve: { callers: [], resumeWithin: 5s, ready: /healthz }\n",
            &pinned,
        );
        assert_eq!(nobody.missing(0), vec!["an allocation", "a caller"]);
        let task = workload("", &pinned);
        assert_eq!(task.missing(0), vec!["an allocation", "a finish time"]);
    }

    #[test]
    fn a_session_has_the_spec_s_limits_unless_the_workload_says_otherwise() {
        let w = agent("serve: { per: tenant }\n", "ghcr.io/acme/agent:1.0");
        let limits = w.serve.as_ref().unwrap().session_limits();
        assert_eq!(
            (limits.max, limits.expire_after.seconds()),
            (100, 7 * 86_400)
        );
        let w = agent(
            "serve: { sessions: { max: 200, expireAfter: 1d } }\n",
            "ghcr.io/acme/agent:1.0",
        );
        let limits = w.serve.as_ref().unwrap().session_limits();
        assert_eq!((limits.max, limits.expire_after.seconds()), (200, 86_400));
        assert_eq!(w.serve.as_ref().unwrap().per, Per::Session);
    }

    #[test]
    fn an_agent_and_a_task_each_have_their_own_fields() {
        let has = |errors: &[FieldError], field: &str, text: &str| {
            errors
                .iter()
                .any(|e| e.field == field && e.message.contains(text))
        };
        let e = agent_errors("run: { finishWithin: 10m }\n");
        assert!(has(&e, "run", "an agent has no schedule"), "{e:?}");
        let e = agent_errors("serve: { tenantsFrom: [support/triage] }\n");
        assert!(has(&e, "serve.tenantsFrom", "per tenant"), "{e:?}");
        let e = agent_errors("serve: { resumeWithin: 0s }\n");
        assert!(has(&e, "serve.resumeWithin", "longer than zero"), "{e:?}");
        let e = agent_errors("serve: { sessions: { max: 0 } }\n");
        assert!(has(&e, "serve.sessions.max", "at least 1"), "{e:?}");
        // Every time of an agent's is longer than zero.
        let e = agent_errors("serve: { answerWithin: 0s }\n");
        assert!(has(&e, "serve.answerWithin", "longer than zero"), "{e:?}");
        let e = agent_errors("serve: { suspendAfter: 0s }\n");
        assert!(has(&e, "serve.suspendAfter", "longer than zero"), "{e:?}");
        let e = agent_errors("serve: { sessions: { expireAfter: 0s } }\n");
        assert!(
            has(&e, "serve.sessions.expireAfter", "longer than zero"),
            "{e:?}"
        );
        let e = agent_errors("keep: { files: [/data], saveEvery: 0s }\n");
        assert!(has(&e, "keep.saveEvery", "longer than zero"), "{e:?}");
        let e = agent_errors("keep: { files: [/data, /data] }\n");
        assert!(has(&e, "keep.files[1]", "more than once"), "{e:?}");
        let e =
            agent_errors("serve: { per: tenant, tenantsFrom: [support/triage, support/triage] }\n");
        assert!(has(&e, "serve.tenantsFrom[1]", "more than once"), "{e:?}");
        let e = agent_errors("serve: { callers: [support/triage, support/triage] }\n");
        assert!(has(&e, "serve.callers[1]", "more than once"), "{e:?}");
        let e = agent_errors("serve: { callers: [\"pod:tenir-runs-growth/tenir-trial\"] }\n");
        assert!(has(&e, "serve.callers[0]", "trial account"), "{e:?}");
        let e = agent_errors("keep: { files: [/data, /data/notes] }\n");
        assert!(has(&e, "keep.files[1]", "one inside the other"), "{e:?}");
        let e = agent_errors("keep: { saveEvery: 1h }\n");
        assert!(has(&e, "keep.saveEvery", "keeps no files"), "{e:?}");
        let e = agent_errors("keep: { files: [data] }\n");
        assert!(has(&e, "keep.files[0]", "not a directory to keep"), "{e:?}");
        let e = agent_errors("reach: { agents: [growth/helper, growth/helper] }\n");
        assert!(has(&e, "reach.agents[1]", "more than once"), "{e:?}");

        let task = |extra: &str| {
            from_yaml::<Workload>(&format!(
                "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/agent:1.0\n{extra}"
            ))
            .unwrap_err()
        };
        assert!(has(&task("serve: {}\n"), "serve", "only an agent serves"));
        assert!(has(&task("keep: {}\n"), "keep", "only an agent keeps"));
        assert!(has(
            &task("askFirst: [callers]\n"),
            "askFirst",
            "only an agent"
        ));
        // A task may ask first about the agents it reaches, and reach them.
        let w = workload(
            "reach: { agents: [growth/helper] }\naskFirst: [image, agents]\n",
            "ghcr.io/acme/agent:1.0",
        );
        assert_eq!(w.reach.agents.len(), 1);
        // A model outside and one of the platform are two things.
        let w = workload(
            "reach: { model: anthropic, models: [support/assistant] }\n",
            "ghcr.io/acme/agent:1.0",
        );
        assert_eq!(w.reach.model.unwrap().as_str(), "anthropic");
        assert_eq!(w.reach.models[0].to_string(), "support/assistant");
    }

    #[test]
    fn an_agent_is_written_back_as_it_was_read() {
        let text = "kind: Workload\nversion: v1alpha1\ntype: agent\nteam: growth\nimage: ghcr.io/acme/agent:1.0\nserve:\n  per: tenant\n  callers:\n  - support/triage\n  - pod:helpdesk/web\n  tenantsFrom:\n  - support/triage\n  resumeWithin: 5s\n  sessions:\n    max: 200\nkeep:\n  files:\n  - /data\n  saveEvery: 1h\nreach:\n  agents:\n  - growth/helper\n";
        let w: Workload = from_yaml(text).unwrap();
        let json = serde_json::to_value(&w).unwrap();
        assert_eq!(json["serve"]["callers"][1], "pod:helpdesk/web");
        assert_eq!(json["keep"]["files"][0], "/data");
        assert!(json.get("run").is_none(), "an agent writes no empty run");
        let back: Workload = serde_json::from_value(json).unwrap();
        assert_eq!(back, w);
    }

    #[test]
    fn an_agent_asks_first_about_its_agents_and_callers_unless_its_file_says_otherwise() {
        let tag = "ghcr.io/acme/agent:1.0";
        let w = agent("", tag);
        assert_eq!(
            w.ask_first,
            [
                AskFirst::Image,
                AskFirst::Model,
                AskFirst::Tools,
                AskFirst::Hosts,
                AskFirst::Agents,
                AskFirst::Callers,
            ]
        );
        assert!(!w.ask_first.contains(&AskFirst::Repositories));
        assert_eq!(w.ask_first, AskFirst::defaults_for(WorkloadType::Agent));
        // Said in the file, it is what the file says, even nothing.
        assert_eq!(
            agent("askFirst: [image]\n", tag).ask_first,
            [AskFirst::Image]
        );
        assert!(agent("askFirst: []\n", tag).ask_first.is_empty());
        // A task's default is as it was.
        assert_eq!(workload("", tag).ask_first, AskFirst::defaults());
        assert_eq!(
            AskFirst::defaults_for(WorkloadType::Task),
            AskFirst::defaults()
        );
    }

    #[test]
    fn defaults_ask_first_about_everything_that_changes_behaviour() {
        let w = workload("", "ghcr.io/acme/agent:1.0");
        assert_eq!(w.ask_first, AskFirst::defaults());
        assert_eq!(w.while_open, WhileOpen::KeepLastVersion);
        assert!(!w.runs_on_schedule());
    }

    #[test]
    fn pass_rules_scale_to_the_runs_of_a_scenario() {
        let rule = PassRule::parse("4 of 5").unwrap();
        assert_eq!(
            (
                rule.required_of(5),
                rule.required_of(3),
                rule.required_of(10)
            ),
            (4, 3, 8)
        );
        for bad in ["5 of 4", "0 of 5", "4/5", "four of five", "4 of 101"] {
            assert!(PassRule::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn schedules_are_what_a_cronjob_accepts() {
        for ok in [
            "0 7 * * 1-5",
            "*/2 * * * *",
            "0 0 1 JAN *",
            "30 6 * * MON,WED",
            "@daily",
            "0 0 ? * *",
        ] {
            assert!(Schedule::parse(ok).is_ok(), "{ok}");
        }
        for bad in [
            "0 7 * *",
            "0 0 7 * * 1-5",
            "0 0 L * *",
            "0 0 * * 5#3",
            "0 0 15W * *",
            "@reboot",
            "61 * * * *",
            "0 25 * * *",
        ] {
            assert!(Schedule::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_name_is_taken_in_its_own_field_only_as_a_cronjob_takes_it() {
        // A month's name in the weekday field was read as a number: Mondays.
        for bad in [
            "0 0 * * jan",
            "mon * * * *",
            "0 0 1 MON *",
            "0 0 * DEC-FRI *",
        ] {
            assert!(Schedule::parse(bad).is_err(), "{bad}");
        }
        for ok in ["0 0 * DEC *", "0 0 * * FRI", "0 0 * JAN-MAR MON-FRI"] {
            assert!(Schedule::parse(ok).is_ok(), "{ok}");
        }
        // SUN-SUN is Sundays alone, not every day.
        let at = |text: &str| text.parse::<jiff::Timestamp>().unwrap().as_second();
        let sundays = Schedule::parse("0 0 * * SUN-SUN").unwrap();
        let first = sundays.next_after(at("2026-11-24T12:00:00Z")).unwrap();
        assert_eq!(first, at("2026-11-29T00:00:00Z"));
        assert_eq!(
            sundays.next_after(first).unwrap(),
            at("2026-12-06T00:00:00Z")
        );
    }

    #[test]
    fn a_schedule_names_its_next_run_in_utc() {
        let at = |text: &str| text.parse::<jiff::Timestamp>().unwrap().as_second();
        // Tuesday 24 November 2026, 12:00 UTC.
        let now = at("2026-11-24T12:00:00Z");
        let next = |schedule: &str| Schedule::parse(schedule).unwrap().next_after(now).unwrap();
        assert_eq!(next("0 7 * * 1-5"), at("2026-11-25T07:00:00Z"));
        assert_eq!(next("0 7 * * MON"), at("2026-11-30T07:00:00Z"));
        assert_eq!(next("*/15 * * * *"), at("2026-11-24T12:15:00Z"));
        assert_eq!(next("@daily"), at("2026-11-25T00:00:00Z"));
        assert_eq!(next("@weekly"), at("2026-11-29T00:00:00Z"));
        assert_eq!(next("@hourly"), at("2026-11-24T13:00:00Z"));
    }
}
