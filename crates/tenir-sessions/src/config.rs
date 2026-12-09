// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the driver reads about its team's agents: one ConfigMap for each
//! agent in the team's runs namespace, labelled `tenir.dev/agent: <agent>`,
//! whose key `agent.yaml` is the agent's file (design section 19.1).
//!
//! The file's type is the record's own, [`tenir_record::agent::AgentFile`],
//! so the renderer and the driver compile against the same fields. The
//! driver reads it with [`AgentFile::read_for_driver`] and nothing else: a
//! plain deserialisation would skip every check. That read refuses the whole
//! file for a fault outside the templates, and gives a verdict for each
//! version, so a template the driver cannot use costs that version alone. The
//! label is how the driver finds the ConfigMaps, and it must equal the
//! agent's name in the file. Two ConfigMaps that name one agent are the
//! service's to judge, because it keeps the last file of each agent
//! ([`crate::service`]).

use std::future::Future;

use k8s_openapi::api::core::v1::ConfigMap;
use kube::api::ListParams;
use tenir_cluster::Reader;
use tenir_record::agent::{AgentFile, DriverFile};
use tenir_record::parse::FieldError;

use crate::Error;

/// The label that marks a ConfigMap as an agent's, with the agent's name.
pub const AGENT_LABEL: &str = "tenir.dev/agent";

/// The key of the ConfigMap's document.
pub const DATA_KEY: &str = "agent.yaml";

/// An agent's file, and the ConfigMap it was read from.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub config_map: String,
    pub file: DriverFile,
}

/// A ConfigMap that the driver did not take, and why: its file could not be
/// read, or another ConfigMap names the same agent. One agent's mistake does
/// not stop the others.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub config_map: String,
    /// The agent that the ConfigMap's label names, when it has the label.
    pub agent: Option<String>,
    pub reason: String,
}

/// What a read of the agents gave.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Loaded {
    pub agents: Vec<Found>,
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

/// Field errors as one line.
pub fn said(errors: &[FieldError]) -> String {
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
}

/// One ConfigMap's agent.
pub fn read(config_map: &ConfigMap) -> Result<DriverFile, String> {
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
    let file = AgentFile::read_for_driver(text).map_err(|errors| said(&errors))?;
    if label.as_deref() != Some(file.agent.as_str()) {
        return Err(format!(
            "its label {AGENT_LABEL} is {:?} and its document is for {}",
            label.unwrap_or_default(),
            file.agent
        ));
    }
    Ok(file)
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
                Ok(file) => loaded.agents.push(Found {
                    config_map: name,
                    file,
                }),
                Err(reason) => loaded.refused.push(Refused {
                    config_map: name,
                    agent: map
                        .metadata
                        .labels
                        .as_ref()
                        .and_then(|l| l.get(AGENT_LABEL))
                        .cloned(),
                    reason,
                }),
            }
        }
        loaded
            .agents
            .sort_by(|a, b| a.file.agent.as_str().cmp(b.file.agent.as_str()));
        Ok(loaded)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use tenir_record::Name;

    use super::*;
    use crate::convert;
    use crate::testing::{agent_file, config_map, text};

    fn notes() -> String {
        text(&agent_file("notes", &[("v1", &["/data"])], "v1", 200))
    }

    #[test]
    fn an_agent_is_read_from_its_config_map() {
        let file = read(&config_map("notes", Some("notes"), Some(&notes()))).unwrap();
        assert_eq!(file.agent.as_str(), "notes");
        assert_eq!(file.settings.versions.len(), 1);
        assert!(file.usable(&Name::new("v1").unwrap()).is_some());
        assert_eq!(file.egress.len(), 2);
    }

    #[test]
    fn a_config_map_that_cannot_be_used_says_why() {
        let text = notes();
        let why = |map: ConfigMap| read(&map).unwrap_err();
        assert!(why(config_map("notes", Some("notes"), None)).contains("no agent.yaml"));
        assert!(why(config_map("notes", Some("other"), Some(&text))).contains("label"));
        assert!(why(config_map("notes", None, Some(&text))).contains("label"));
        assert!(why(config_map("notes", Some("notes"), Some("agent: [\n"))).contains("YAML"));
        // The record's own checks reach through: a version needs a digest.
        let tagged = text.replace(&format!("@sha256:{}", "1".repeat(64)), ":latest");
        assert!(
            why(config_map("notes", Some("notes"), Some(&tagged)))
                .contains("settings.versions[0].image")
        );
    }

    #[test]
    fn a_field_this_release_does_not_know_is_ignored_outside_the_templates() {
        // A driver one release behind the renderer still reads the file.
        let mut value: Value = serde_json::from_str(&notes()).unwrap();
        value["surprise"] = json!(1);
        value["settings"]["laterSetting"] = json!("x");
        let file = read(&config_map(
            "notes",
            Some("notes"),
            Some(&value.to_string()),
        ))
        .unwrap();
        assert!(file.versions.iter().all(|v| v.template.is_ok()));
    }

    #[test]
    fn an_agent_name_that_leaves_no_room_for_its_sessions_is_refused() {
        for name in ["a--b", &"a".repeat(tenir_record::agent::AGENT_NAME_MAX + 1)] {
            let text = text(&agent_file(name, &[("v1", &[])], "v1", 10));
            let why = read(&config_map("m", Some(name), Some(&text))).unwrap_err();
            assert!(
                why.contains("agent:") && why.contains("--") && why.contains("40"),
                "{name}: {why}"
            );
        }
    }

    /// The text of the notes agent whose `egress` is `rules`.
    fn with_rules(rules: Value) -> String {
        let mut value: Value = serde_json::from_str(&notes()).unwrap();
        value["egress"] = rules;
        value.to_string()
    }

    #[test]
    fn egress_rules_become_substrate_s() {
        let text = with_rules(json!([
            { "https": { "hostnames": ["api.openai.com"], "effects": { "replaceHeaders": [
                { "header": "Authorization", "prefix": "Bearer ", "credentialUri": "ate-secret://k8s.io/default/creds/key" } ] } } },
            { "https": { "hostnames": ["agents.tenir-door.svc", "agents.tenir-door.svc.cluster.local"], "effects": { "replaceHeaders": [
                { "header": "Authorization", "prefix": "Bearer ", "actorJwt": { "audiences": ["https://agents.tenir-door.svc"], "expirationSeconds": 900 } } ] } } },
            { "http": { "hostnames": ["plain.example"], "ports": { "numbers": [8080] } } },
            { "tlsPassthrough": { "hostnames": ["api.github.com"], "ports": { "numbers": [443] } } },
            { "tlsPassthrough": { "hostnames": ["*.example.org"], "ports": { "all": {} } } },
        ]));
        let file = read(&config_map("notes", Some("notes"), Some(&text))).unwrap();
        let rules = convert::egress_rules(&file.egress);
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
    }

    #[test]
    fn egress_rules_that_substrate_would_refuse_are_refused_here() {
        let bad = |rules: Value, wanted: &str| {
            let text = with_rules(rules.clone());
            let why = read(&config_map("notes", Some("notes"), Some(&text))).unwrap_err();
            assert!(why.contains(wanted), "{rules}: {why}");
        };
        bad(
            json!([{ "https": { "hostnames": [] } }]),
            "egress[0].https.hostnames",
        );
        bad(
            json!([{ "https": { "hostnames": ["a.test"], "ports": { "all": {}, "numbers": [1] } } }]),
            "ports",
        );
        bad(
            json!([{ "https": { "hostnames": ["a.test"], "ports": {} } }]),
            "ports",
        );
        bad(
            json!([{ "tlsPassthrough": { "hostnames": ["a.test"], "effects": { "replaceHeaders": [] } } }]),
            "no effects",
        );
        bad(
            json!([{ "https": { "hostnames": ["a.test"], "effects": { "replaceHeaders": [{ "header": "X" }] } } }]),
            "credentialUri or actorJwt",
        );
        bad(
            json!([{ "https": { "hostnames": ["a.test"], "effects": { "replaceHeaders": [
                { "header": "X", "credentialUri": "u", "actorJwt": { "audiences": ["a"], "expirationSeconds": 900 } }] } } }]),
            "credentialUri or actorJwt",
        );
        bad(
            json!([{ "https": { "hostnames": ["a.test"], "effects": { "replaceHeaders": [
                { "header": "X", "actorJwt": { "audiences": [], "expirationSeconds": 900 } }] } } }]),
            "an audience",
        );
        bad(
            json!([{ "https": { "hostnames": ["a.test"], "effects": { "replaceHeaders": [
                { "header": "X", "actorJwt": { "audiences": ["a"], "expirationSeconds": 30 } }] } } }]),
            "300 to 3600",
        );
        bad(json!([{ "ftp": { "hostnames": ["a.test"] } }]), "ftp");
        // An effect this release does not know fails the whole file: it
        // could give a session more reach than the record says.
        bad(
            json!([{ "https": { "hostnames": ["a.test"], "futureEffect": true } }]),
            "futureEffect",
        );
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
                    item("zebra", "zebra", Some(text(&agent_file("zebra", &[("v1", &[])], "v1", 10)))),
                    item("broken", "broken", None),
                    item("notes", "notes", Some(notes())),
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
        let names: Vec<_> = loaded
            .agents
            .iter()
            .map(|a| (a.config_map.as_str(), a.file.agent.as_str()))
            .collect();
        assert_eq!(names, [("notes", "notes"), ("zebra", "zebra")]);
        assert_eq!(loaded.refused.len(), 1);
        assert_eq!(loaded.refused[0].config_map, "broken");
        assert!(loaded.refused[0].reason.contains("no agent.yaml"));
    }
}
