// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the driver reads about its team's agents: one ConfigMap for each
//! agent in the team's runs namespace, which the keeper renders under
//! `apps/<team>/` and Argo CD applies (spec section 5).
//!
//! ```yaml
//! apiVersion: v1
//! kind: ConfigMap
//! metadata:
//!   name: release-helper
//!   namespace: tenir-runs-growth
//!   labels: { tenir.dev/agent: release-helper }
//! data:
//!   agent.yaml: |
//!     agent: release-helper
//!     settings:                  # tenir_record::agent::SessionSettings
//!       per: session
//!       callers: [support/nightly-triage]
//!       …
//!     egress:                    # what each session may reach
//!       - https:
//!           hostnames: [api.openai.com]
//!           effects:
//!             replaceHeaders:
//!               - { header: Authorization, prefix: "Bearer ", credentialUri: "ate-secret://k8s.io/default/…" }
//!       - tlsPassthrough: { hostnames: [api.github.com], ports: { numbers: [443] } }
//! ```
//!
//! `settings` is the record's own type, so the renderer and the driver
//! cannot disagree on it. `egress` follows Substrate's egress rules, in the
//! same names as its API's JSON, so that the rules of the spec's section 5
//! are written as they are there. The label is how the driver finds the
//! ConfigMaps, and it must agree with the name in the document.

use std::future::Future;

use k8s_openapi::api::core::v1::ConfigMap;
use kube::api::ListParams;
use serde::{Deserialize, Serialize};
use tenir_cluster::Reader;
use tenir_record::agent::SessionSettings;
use tenir_record::parse::{Errors, FieldError, Validate};
use tenir_record::{Name, from_yaml};
use tenir_substrate::control::ate;

use crate::Error;
use crate::names::AGENT_NAME_MAX;

/// The label that marks a ConfigMap as an agent's, with the agent's name.
pub const AGENT_LABEL: &str = "tenir.dev/agent";

/// The key of the ConfigMap's document.
pub const DATA_KEY: &str = "agent.yaml";

/// The shortest and longest an actor token's life may be: Substrate mints
/// it for 5 to 60 minutes.
const JWT_SECONDS: std::ops::RangeInclusive<i64> = 300..=3600;

/// An agent as its ConfigMap holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AgentConfig {
    pub agent: Name,
    pub settings: SessionSettings,
    /// The rules of every session's egress policy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub egress: Vec<EgressRule>,
}

impl AgentConfig {
    /// Substrate's rules for a session's egress policy.
    pub fn egress_rules(&self) -> Vec<ate::EgressRule> {
        self.egress.iter().map(EgressRule::to_proto).collect()
    }
}

/// One egress rule: a protocol, and the hosts it lets through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub enum EgressRule {
    /// Plain HTTP, which the gateway can put a credential into.
    Http(HostRule),
    /// HTTPS, which the gateway intercepts to put a credential or an actor
    /// token into.
    Https(HostRule),
    /// TLS that the gateway passes through untouched, with no effects.
    TlsPassthrough(HostRule),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct HostRule {
    pub hostnames: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ports: Option<Ports>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effects: Option<Effects>,
}

/// All ports, or the listed ones.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Ports {
    #[serde(default)]
    pub all: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub numbers: Vec<u16>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Effects {
    #[serde(default)]
    pub replace_headers: Vec<ReplaceHeader>,
}

/// A header that the gateway fills in: with a credential from a Secret, or
/// with a token about the actor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ReplaceHeader {
    pub header: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prefix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_jwt: Option<ActorJwt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ActorJwt {
    pub audiences: Vec<String>,
    pub expiration_seconds: i64,
}

impl EgressRule {
    fn rule(&self) -> (&'static str, &HostRule) {
        match self {
            EgressRule::Http(r) => ("http", r),
            EgressRule::Https(r) => ("https", r),
            EgressRule::TlsPassthrough(r) => ("tlsPassthrough", r),
        }
    }

    pub fn to_proto(&self) -> ate::EgressRule {
        let (_, r) = self.rule();
        let ports = r.ports.as_ref().map(|p| ate::Ports {
            all: p.all.then_some(ate::AllPorts {}),
            numbers: p.numbers.iter().map(|n| i32::from(*n)).collect(),
        });
        let effects = r.effects.as_ref().map(|e| ate::HttpRuleEffects {
            replace_headers: e
                .replace_headers
                .iter()
                .map(|h| ate::CredentialHeader {
                    header: h.header.clone(),
                    prefix: h.prefix.clone(),
                    credential_uri: h.credential_uri.clone().unwrap_or_default(),
                    actor_jwt: h.actor_jwt.as_ref().map(|j| ate::ActorJwtSource {
                        audiences: j.audiences.clone(),
                        expiration_seconds: j.expiration_seconds,
                    }),
                })
                .collect(),
        });
        let hostnames = r.hostnames.clone();
        match self {
            EgressRule::Http(_) => ate::EgressRule {
                http: Some(ate::HttpRule {
                    hostnames,
                    ports,
                    effects,
                }),
                ..ate::EgressRule::default()
            },
            EgressRule::Https(_) => ate::EgressRule {
                https: Some(ate::HttpsRule {
                    hostnames,
                    ports,
                    effects,
                }),
                ..ate::EgressRule::default()
            },
            EgressRule::TlsPassthrough(_) => ate::EgressRule {
                tls_passthrough: Some(ate::TlsPassthroughRule { hostnames, ports }),
                ..ate::EgressRule::default()
            },
        }
    }
}

impl Validate for AgentConfig {
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Errors::default();
        for e in self.settings.validate() {
            errors.push(format!("settings.{}", e.field), e.message);
        }
        if self.agent.as_str().contains("--") || self.agent.as_str().len() > AGENT_NAME_MAX {
            errors.push(
                "agent",
                format!(
                    "an agent's name has no '--' and at most {AGENT_NAME_MAX} characters, so that its sessions' actors have names"
                ),
            );
        }
        for (i, rule) in self.egress.iter().enumerate() {
            let (kind, r) = rule.rule();
            let at = |field: &str| format!("egress[{i}].{kind}.{field}");
            if r.hostnames.is_empty() || r.hostnames.iter().any(|h| h.is_empty()) {
                errors.push(at("hostnames"), "name at least one host, and no empty one");
            }
            if let Some(p) = &r.ports
                && p.all == !p.numbers.is_empty()
            {
                errors.push(at("ports"), "give either all: true or a list of numbers");
            }
            let headers = r.effects.as_ref().map_or(&[][..], |e| &e.replace_headers);
            if matches!(rule, EgressRule::TlsPassthrough(_)) && r.effects.is_some() {
                errors.push(at("effects"), "TLS passed through has no effects");
            }
            for (j, h) in headers.iter().enumerate() {
                let field = format!("egress[{i}].{kind}.effects.replaceHeaders[{j}]");
                if h.header.is_empty() {
                    errors.push(format!("{field}.header"), "name the header");
                }
                match (&h.credential_uri, &h.actor_jwt) {
                    (Some(_), None) | (None, Some(_)) => {}
                    _ => errors.push(
                        field.clone(),
                        "give either credentialUri or actorJwt, not both and not neither",
                    ),
                }
                if let Some(j) = &h.actor_jwt {
                    if j.audiences.is_empty() {
                        errors.push(format!("{field}.actorJwt.audiences"), "name an audience");
                    }
                    if !JWT_SECONDS.contains(&j.expiration_seconds) {
                        errors.push(
                            format!("{field}.actorJwt.expirationSeconds"),
                            "a token lasts 300 to 3600 seconds",
                        );
                    }
                }
            }
        }
        errors.into_vec()
    }
}

/// A ConfigMap that the driver could not use, and why. One agent's mistake
/// does not stop the others.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub config_map: String,
    pub reason: String,
}

/// What a read of the agents gave.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Loaded {
    pub agents: Vec<AgentConfig>,
    pub refused: Vec<Refused>,
}

/// Where the driver reads its team's agents.
pub trait AgentSource {
    fn agents(&self) -> impl Future<Output = Result<Loaded, Error>> + Send;
}

/// The agents' ConfigMaps in the team's runs namespace.
pub struct ConfigMaps {
    reader: Reader,
    namespace: String,
}

impl ConfigMaps {
    pub fn new(reader: Reader, namespace: impl Into<String>) -> Self {
        Self {
            reader,
            namespace: namespace.into(),
        }
    }
}

/// One ConfigMap's agent.
pub fn read(config_map: &ConfigMap) -> Result<AgentConfig, String> {
    let label = config_map
        .metadata
        .labels
        .as_ref()
        .and_then(|l| l.get(AGENT_LABEL))
        .cloned();
    let text = config_map
        .data
        .as_ref()
        .and_then(|d| d.get(DATA_KEY))
        .ok_or_else(|| format!("it has no {DATA_KEY}"))?;
    let config: AgentConfig = from_yaml(text).map_err(|errors| {
        errors
            .iter()
            .map(|e| {
                if e.field.is_empty() {
                    e.message.clone()
                } else {
                    format!("{}: {}", e.field, e.message)
                }
            })
            .collect::<Vec<_>>()
            .join("; ")
    })?;
    if label.as_deref() != Some(config.agent.as_str()) {
        return Err(format!(
            "its label {AGENT_LABEL} is {:?} and its document is for {}",
            label.unwrap_or_default(),
            config.agent
        ));
    }
    Ok(config)
}

impl AgentSource for ConfigMaps {
    async fn agents(&self) -> Result<Loaded, Error> {
        let maps = self
            .reader
            .list_in::<ConfigMap>(&self.namespace, &ListParams::default().labels(AGENT_LABEL))
            .await?;
        let mut loaded = Loaded::default();
        for map in &maps {
            let name = map.metadata.name.clone().unwrap_or_default();
            match read(map) {
                Ok(config) => loaded.agents.push(config),
                Err(reason) => loaded.refused.push(Refused {
                    config_map: name,
                    reason,
                }),
            }
        }
        loaded
            .agents
            .sort_by(|a, b| a.agent.as_str().cmp(b.agent.as_str()));
        Ok(loaded)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;
    use crate::testing::{EGRESS, agent_yaml};

    fn config_map(name: &str, label: Option<&str>, text: Option<&str>) -> ConfigMap {
        let mut map = ConfigMap::default();
        map.metadata.name = Some(name.into());
        map.metadata.labels =
            label.map(|l| BTreeMap::from([(AGENT_LABEL.to_owned(), l.to_owned())]));
        map.data = text.map(|t| BTreeMap::from([(DATA_KEY.to_owned(), t.to_owned())]));
        map
    }

    #[test]
    fn an_agent_is_read_from_its_config_map() {
        let text = agent_yaml("notes", EGRESS);
        let config = read(&config_map("notes", Some("notes"), Some(&text))).unwrap();
        assert_eq!(config.agent.as_str(), "notes");
        assert_eq!(config.settings.versions.len(), 1);
        assert_eq!(config.egress.len(), 2);
    }

    #[test]
    fn a_config_map_that_cannot_be_used_says_why() {
        let text = agent_yaml("notes", "");
        let why = |map: ConfigMap| read(&map).unwrap_err();
        assert!(why(config_map("notes", Some("notes"), None)).contains("no agent.yaml"));
        assert!(why(config_map("notes", Some("other"), Some(&text))).contains("label"));
        assert!(why(config_map("notes", None, Some(&text))).contains("label"));
        assert!(why(config_map("notes", Some("notes"), Some("agent: [\n"))).contains("YAML"));
        let unknown = format!("{text}surprise: 1\n");
        assert!(why(config_map("notes", Some("notes"), Some(&unknown))).contains("surprise"));
        // The record's own checks reach through: a version needs a digest.
        let tagged = text.replace(&format!("@sha256:{}", "1".repeat(64)), ":latest");
        assert!(
            why(config_map("notes", Some("notes"), Some(&tagged)))
                .contains("settings.versions[0].image")
        );
    }

    #[test]
    fn an_agent_name_that_leaves_no_room_for_its_sessions_is_refused() {
        for name in ["a--b", &"a".repeat(AGENT_NAME_MAX + 1)] {
            let text = agent_yaml(name, "");
            let why = read(&config_map("m", Some(name), Some(&text))).unwrap_err();
            assert!(
                why.contains("agent:") && why.contains("--"),
                "{name}: {why}"
            );
        }
    }

    fn rules(text: &str) -> Result<AgentConfig, String> {
        let text = agent_yaml("notes", text);
        read(&config_map("notes", Some("notes"), Some(&text)))
    }

    #[test]
    fn egress_rules_become_substrate_s() {
        let config = rules(
            r#"
egress:
  - https:
      hostnames: [api.openai.com]
      effects:
        replaceHeaders:
          - { header: Authorization, prefix: "Bearer ", credentialUri: "ate-secret://k8s.io/default/creds/key" }
  - https:
      hostnames: [agents.tenir-door.svc, agents.tenir-door.svc.cluster.local]
      effects:
        replaceHeaders:
          - { header: Authorization, prefix: "Bearer ", actorJwt: { audiences: ["https://agents.tenir-door.svc"], expirationSeconds: 900 } }
  - http: { hostnames: [plain.example], ports: { numbers: [8080] } }
  - tlsPassthrough: { hostnames: [api.github.com], ports: { numbers: [443] } }
  - tlsPassthrough: { hostnames: ["*.example.org"], ports: { all: true } }
"#,
        )
        .unwrap();
        let rules = config.egress_rules();
        assert_eq!(rules.len(), 5);
        let https = rules[0].https.as_ref().unwrap();
        assert_eq!(https.hostnames, ["api.openai.com"]);
        let header = &https.effects.as_ref().unwrap().replace_headers[0];
        assert_eq!(
            (
                header.header.as_str(),
                header.prefix.as_str(),
                header.credential_uri.as_str()
            ),
            (
                "Authorization",
                "Bearer ",
                "ate-secret://k8s.io/default/creds/key"
            )
        );
        assert!(header.actor_jwt.is_none());
        let jwt = rules[1]
            .https
            .as_ref()
            .unwrap()
            .effects
            .as_ref()
            .unwrap()
            .replace_headers[0]
            .actor_jwt
            .as_ref()
            .unwrap();
        assert_eq!(jwt.audiences, ["https://agents.tenir-door.svc"]);
        assert_eq!(jwt.expiration_seconds, 900);
        assert_eq!(
            rules[2]
                .http
                .as_ref()
                .unwrap()
                .ports
                .as_ref()
                .unwrap()
                .numbers,
            [8080]
        );
        let pass = rules[3].tls_passthrough.as_ref().unwrap();
        assert_eq!(pass.ports.as_ref().unwrap().numbers, [443]);
        assert!(
            rules[4]
                .tls_passthrough
                .as_ref()
                .unwrap()
                .ports
                .as_ref()
                .unwrap()
                .all
                .is_some()
        );
        // The rules round-trip through the document that carries them.
        let text = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<AgentConfig>(&text).unwrap(), config);
    }

    #[test]
    fn egress_rules_that_substrate_would_refuse_are_refused_here() {
        let bad = |rules: &str, wanted: &str| {
            let why = rules_err(rules);
            assert!(why.contains(wanted), "{rules}: {why}");
        };
        bad(
            "egress:\n  - https: { hostnames: [] }\n",
            "egress[0].https.hostnames",
        );
        bad(
            "egress:\n  - https: { hostnames: [a.test], ports: { all: true, numbers: [1] } }\n",
            "ports",
        );
        bad(
            "egress:\n  - https: { hostnames: [a.test], ports: {} }\n",
            "ports",
        );
        bad(
            "egress:\n  - tlsPassthrough: { hostnames: [a.test], effects: { replaceHeaders: [] } }\n",
            "no effects",
        );
        bad(
            "egress:\n  - https: { hostnames: [a.test], effects: { replaceHeaders: [{ header: X }] } }\n",
            "credentialUri or actorJwt",
        );
        bad(
            "egress:\n  - https: { hostnames: [a.test], effects: { replaceHeaders: [{ header: X, credentialUri: u, actorJwt: { audiences: [a], expirationSeconds: 900 } }] } }\n",
            "credentialUri or actorJwt",
        );
        bad(
            "egress:\n  - https: { hostnames: [a.test], effects: { replaceHeaders: [{ header: X, actorJwt: { audiences: [], expirationSeconds: 900 } }] } }\n",
            "an audience",
        );
        bad(
            "egress:\n  - https: { hostnames: [a.test], effects: { replaceHeaders: [{ header: X, actorJwt: { audiences: [a], expirationSeconds: 30 } }] } }\n",
            "300 to 3600",
        );
        bad("egress:\n  - ftp: { hostnames: [a.test] }\n", "ftp");
    }

    /// The error of a document whose `egress` is `rules`.
    fn rules_err(rules: &str) -> String {
        let text = agent_yaml("notes", rules);
        read(&config_map("notes", Some("notes"), Some(&text))).unwrap_err()
    }

    /// The agents' ConfigMaps, read through the cluster's API: an agent with
    /// a mistake is set aside, and the others are read in name order.
    #[tokio::test]
    async fn the_agents_of_a_namespace_are_read_through_the_api() {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let item = |name: &str, label: &str, text: Option<String>| {
            let mut data = json!({});
            if let Some(text) = text {
                data = json!({ DATA_KEY: text });
            }
            json!({
                "metadata": { "name": name, "namespace": "tenir-runs-growth", "labels": { AGENT_LABEL: label } },
                "data": data,
            })
        };
        Mock::given(method("GET"))
            .and(path("/api/v1/namespaces/tenir-runs-growth/configmaps"))
            .and(query_param("labelSelector", AGENT_LABEL))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "apiVersion": "v1", "kind": "ConfigMapList", "metadata": {},
                "items": [
                    item("zebra", "zebra", Some(agent_yaml("zebra", ""))),
                    item("broken", "broken", None),
                    item("notes", "notes", Some(agent_yaml("notes", ""))),
                ],
            })))
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("kubeconfig");
        std::fs::write(
            &file,
            json!({
                "apiVersion": "v1", "kind": "Config",
                "clusters": [{ "name": "fake", "cluster": { "server": server.uri() } }],
                "contexts": [{ "name": "fake", "context": { "cluster": "fake", "user": "driver" } }],
                "users": [{ "name": "driver", "user": { "token": "t" } }],
                "current-context": "fake",
            })
            .to_string(),
        )
        .unwrap();
        let reader = Reader::from_kubeconfig(&file, None).await.unwrap();
        let loaded = ConfigMaps::new(reader, "tenir-runs-growth")
            .agents()
            .await
            .unwrap();
        let names: Vec<_> = loaded.agents.iter().map(|a| a.agent.as_str()).collect();
        assert_eq!(names, ["notes", "zebra"]);
        assert_eq!(loaded.refused.len(), 1);
        assert_eq!(loaded.refused[0].config_map, "broken");
        assert!(loaded.refused[0].reason.contains("no agent.yaml"));
    }
}
