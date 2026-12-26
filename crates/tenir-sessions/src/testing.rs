// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the tests of this crate share: an agent's file, its templates
//! rendered by the renderer itself, written as the ConfigMap carries it, and
//! read back through the driver's own read, so that every test goes through
//! it.

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::ConfigMap;
use tenir_record::Name;
use tenir_record::agent::egress::{Effects, HostRule, Ports, ReplaceHeader};
use tenir_record::agent::{
    AgentFile, Caller, DriverFile, EgressRule, KeptDir, Per, SessionLimits, SessionSettings,
    SessionVersion, UrlPath, VersionTemplate,
};
use tenir_record::values::{Duration, ImageRef, Quantity};

use crate::ask::{Ask, Route};
use crate::caller::{DoorClaims, TokenClaims, VerifiedCaller};
use crate::config::{self, AGENT_LABEL, DATA_KEY};

/// The team of the tests, which is its atespace.
pub(crate) const TEAM: &str = "growth";

/// The image of a version: its digest repeats the digit of its name.
fn image(name: &str) -> String {
    let digit = name.chars().find(char::is_ascii_digit).unwrap_or('1');
    format!(
        "registry.example/agents/notes@sha256:{}",
        digit.to_string().repeat(64)
    )
}

/// A version that keeps `files`, 1 CPU and 2 GiB.
pub(crate) fn version(name: &str, files: &[&str]) -> SessionVersion {
    SessionVersion {
        name: Name::new(name).unwrap(),
        image: ImageRef::parse(&image(name)).unwrap(),
        ready: Some(UrlPath::parse("/healthz").unwrap()),
        cpu: Quantity::parse("1").unwrap(),
        memory: Quantity::parse("2Gi").unwrap(),
        files: files.iter().map(|f| KeptDir::parse(f).unwrap()).collect(),
    }
}

/// The template that the renderer writes for `version` of `agent`, in
/// `atespace`: the renderer's own ([`tenir_packs::render::agent`]), so that
/// the driver is tested on what the renderer writes.
pub(crate) fn rendered(atespace: &str, agent: &Name, version: &SessionVersion) -> VersionTemplate {
    let team = Name::new(atespace).unwrap();
    let template = tenir_packs::render::agent::actor_template(&team, agent, version, None)
        .unwrap_or_else(|e| panic!("the renderer refused version {}: {e}", version.name));
    VersionTemplate {
        version: version.name.clone(),
        name: template.metadata.name.clone(),
        template,
    }
}

/// Names `t` again after a change to its content, as the renderer would.
pub(crate) fn renamed(agent: &Name, t: &mut VersionTemplate) {
    t.template.metadata.name.clear();
    t.name = t.template.name_for(agent);
    t.template.metadata.name = t.name.clone();
}

/// The egress rules that the agents of the tests carry.
pub(crate) fn egress() -> Vec<EgressRule> {
    vec![
        EgressRule::Https(HostRule {
            hostnames: vec!["api.openai.com".into()],
            ports: None,
            effects: Some(Effects {
                replace_headers: vec![ReplaceHeader {
                    header: "Authorization".into(),
                    prefix: "Bearer ".into(),
                    credential_uri: Some("ate-secret://k8s.io/default/creds/key".into()),
                    actor_jwt: None,
                }],
            }),
        }),
        EgressRule::TlsPassthrough(HostRule {
            hostnames: vec!["api.github.com".into()],
            ports: Some(Ports {
                all: None,
                numbers: vec![443],
            }),
            effects: None,
        }),
    ]
}

/// The file of `agent` with `versions` (name and kept directories), of which
/// `new_sessions` is the one that new sessions get, at most `max` sessions,
/// the tests' egress rules, and each version's template rendered for the
/// tests' team.
pub(crate) fn agent_file(
    agent: &str,
    versions: &[(&str, &[&str])],
    new_sessions: &str,
    max: u32,
) -> AgentFile {
    let name = Name::new(agent).unwrap();
    let versions: Vec<SessionVersion> = versions.iter().map(|(v, f)| version(v, f)).collect();
    let templates = versions.iter().map(|v| rendered(TEAM, &name, v)).collect();
    AgentFile {
        agent: name,
        settings: SessionSettings {
            per: Per::Session,
            callers: vec![
                Caller::parse("support/nightly-triage").unwrap(),
                Caller::parse("pod:support/helpdesk").unwrap(),
            ],
            tenants_from: vec![],
            resume_within: Duration::parse("5s").unwrap(),
            answer_within: Duration::parse("2m").unwrap(),
            suspend_after: Duration::parse("10m").unwrap(),
            sessions: SessionLimits {
                max,
                expire_after: Duration::parse("7d").unwrap(),
            },
            at_once: 20,
            save_every: Some(Duration::parse("1h").unwrap()),
            versions,
            new_sessions: Name::new(new_sessions).unwrap(),
            move_everyone: None,
        },
        templates,
        egress: egress(),
        retire: false,
    }
}

/// The text of `file`, as the ConfigMap carries it. JSON is YAML.
pub(crate) fn text(file: &AgentFile) -> String {
    serde_json::to_string(file).unwrap()
}

/// A ConfigMap named `name`, with the agent label `label` and the document
/// `text`.
pub(crate) fn config_map(name: &str, label: Option<&str>, text: Option<&str>) -> ConfigMap {
    let mut map = ConfigMap::default();
    map.metadata.name = Some(name.into());
    map.metadata.labels = label.map(|l| BTreeMap::from([(AGENT_LABEL.to_owned(), l.to_owned())]));
    map.data = text.map(|t| BTreeMap::from([(DATA_KEY.to_owned(), t.to_owned())]));
    map
}

/// What the driver reads from the ConfigMap of `file`.
pub(crate) fn read(file: &AgentFile) -> DriverFile {
    let agent = file.agent.as_str();
    config::read(&config_map(agent, Some(agent), Some(&text(file)))).unwrap()
}

/// [`agent_file`], as the driver reads it.
pub(crate) fn file(
    agent: &str,
    versions: &[(&str, &[&str])],
    new_sessions: &str,
    max: u32,
) -> DriverFile {
    read(&agent_file(agent, versions, new_sessions, max))
}

/// A request as the door would ask it, owning what an [`Ask`] borrows.
pub(crate) struct Asking {
    pub caller: VerifiedCaller,
    pub route: Route,
    pub session: Option<String>,
    pub tenant: Option<String>,
}

impl Asking {
    pub(crate) fn ask(&self) -> Ask<'_> {
        Ask {
            caller: &self.caller,
            route: &self.route,
            session: self.session.as_deref(),
            tenant: self.tenant.as_deref(),
        }
    }

    /// The same request on the candidate route of `version`.
    pub(crate) fn on(mut self, version: &str) -> Self {
        self.route = Route::Candidate(Name::new(version).unwrap());
        self
    }
}

/// `caller` as the door's verified claims would name it: a workload through
/// the actor of one of its runs, a pod through its service account.
pub(crate) fn verified(caller: &Caller) -> VerifiedCaller {
    match caller {
        Caller::Workload(w) => from_actor(&format!(
            "actor/{}/{}--20261120t070003-7f3a",
            w.team, w.name
        )),
        Caller::Pod { namespace, account } => VerifiedCaller::from_door(DoorClaims {
            pod: Some(TokenClaims::projected(&format!(
                "system:serviceaccount:{namespace}:{account}"
            ))),
            actor: None,
        })
        .unwrap(),
        Caller::Namespace(_) => unreachable!("no token names a namespace alone"),
    }
}

/// The caller that an actor's subject, `actor/<team>/<actor>`, names.
pub(crate) fn from_actor(subject: &str) -> VerifiedCaller {
    VerifiedCaller::from_door(DoorClaims {
        pod: None,
        actor: Some(TokenClaims::minted(subject)),
    })
    .unwrap()
}

/// A request of `caller` for its session `session`, on the serving route.
pub(crate) fn session(caller: &Caller, session: &str) -> Asking {
    Asking {
        caller: verified(caller),
        route: Route::Serving,
        session: Some(session.to_owned()),
        tenant: None,
    }
}

/// A request of `caller` that names the tenant `tenant`.
pub(crate) fn tenant(caller: &Caller, tenant: &str) -> Asking {
    Asking {
        caller: verified(caller),
        route: Route::Serving,
        session: None,
        tenant: Some(tenant.to_owned()),
    }
}

/// A request of `caller` that names no session and no tenant.
pub(crate) fn bare(caller: &Caller) -> Asking {
    Asking {
        caller: verified(caller),
        route: Route::Serving,
        session: None,
        tenant: None,
    }
}

/// The tests' team's scenario account.
pub(crate) fn scenario() -> Caller {
    tenir_record::agent::scenario_caller(&Name::new(TEAM).unwrap()).unwrap()
}
