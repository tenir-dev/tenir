// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the tests of this crate share: an agent's file, built in Rust as the
//! renderer builds it, written as the ConfigMap carries it, and read back
//! through the driver's own read, so that every test goes through it.

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::ConfigMap;
use tenir_record::Name;
use tenir_record::agent::egress::{Effects, HostRule, Ports, ReplaceHeader};
use tenir_record::agent::template::{
    ActorTemplate, CONTAINER, Container, DataSource, DurableDir, EnvVar, GoldenSnapshotConfig,
    GoldenSnapshotMode, HttpGet, Limits, ResourceRequirements, SESSION_DIR, SnapshotConfig,
    SnapshotFidelity, SystemInfo, TRUST_DIR, TRUST_VOLUME, TemplateMetadata, TrustBundle, Volume,
    VolumeMount, WakeupProbe,
};
use tenir_record::agent::{
    AgentFile, Caller, DriverFile, EgressRule, KeptDir, Per, SessionLimits, SessionSettings,
    SessionVersion, UrlPath, VersionTemplate,
};
use tenir_record::values::{Duration, ImageRef, Quantity};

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
/// `atespace`: the design's section 5, with its name worked out from its
/// content.
pub(crate) fn rendered(atespace: &str, agent: &Name, version: &SessionVersion) -> VersionTemplate {
    let mut kept: Vec<&str> = version.files.iter().map(|f| f.as_str()).collect();
    kept.sort_unstable();
    if kept.is_empty() {
        kept.push(SESSION_DIR);
    }
    let mut volumes = Vec::new();
    let mut mounts = Vec::new();
    for (i, path) in kept.iter().enumerate() {
        volumes.push(Volume {
            name: format!("keep-{i}"),
            durable_dir: Some(DurableDir {}),
            system_info: None,
        });
        mounts.push(VolumeMount {
            name: format!("keep-{i}"),
            mount_path: (*path).to_owned(),
        });
    }
    volumes.push(Volume {
        name: TRUST_VOLUME.into(),
        durable_dir: None,
        system_info: Some(SystemInfo {
            data_sources: vec![DataSource {
                trust_bundle: TrustBundle {
                    names: vec!["egress-mitm.ate.dev".into(), "system-roots.ate.dev".into()],
                    path: "bundle.pem".into(),
                },
            }],
        }),
    });
    mounts.push(VolumeMount {
        name: TRUST_VOLUME.into(),
        mount_path: TRUST_DIR.into(),
    });
    let mut template = ActorTemplate {
        metadata: TemplateMetadata {
            atespace: atespace.into(),
            name: String::new(),
        },
        containers: vec![Container {
            name: CONTAINER.into(),
            image: version.image.as_str().to_owned(),
            env: vec![
                EnvVar {
                    name: "PORT".into(),
                    value: "80".into(),
                },
                EnvVar {
                    name: "SSL_CERT_FILE".into(),
                    value: format!("{TRUST_DIR}/bundle.pem"),
                },
            ],
            wakeup_probe: WakeupProbe {
                http_get: HttpGet {
                    path: version.ready.as_ref().unwrap().as_str().to_owned(),
                    port: 80,
                },
                timeout_seconds: 30,
            },
            volume_mounts: mounts,
        }],
        volumes,
        snapshot_config: SnapshotConfig {
            preferred_fidelity: SnapshotFidelity::Volumes,
            golden_snapshot_config: GoldenSnapshotConfig {
                mode: GoldenSnapshotMode::Disabled,
            },
        },
        resources: ResourceRequirements {
            limits: Limits {
                cpu_millicores: u64::try_from(version.cpu.millis()).unwrap(),
                memory_bytes: u64::try_from(version.memory.millis() / 1000).unwrap(),
            },
        },
    };
    let name = template.name_for(agent);
    template.metadata.name = name.clone();
    VersionTemplate {
        version: version.name.clone(),
        name,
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
            callers: vec![Caller::parse("support/nightly-triage").unwrap()],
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
