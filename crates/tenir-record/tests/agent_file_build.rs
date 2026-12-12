// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The renderer's side of the agent's file: a whole template and a whole
//! file built in Rust, with no YAML, from the crate's public API alone. An
//! integration test sees nothing else, so this fails to compile if a type or
//! constant that a renderer needs cannot be named from outside.

use tenir_record::agent::egress::{ActorJwt, AllPorts, Effects, HostRule, Ports, ReplaceHeader};
use tenir_record::agent::file::{AgentFile, VersionTemplate};
use tenir_record::agent::template::{
    ActorTemplate, CONTAINER, Container, DataSource, DurableDir, EnvVar, GoldenSnapshotConfig,
    GoldenSnapshotMode, HttpGet, Limits, ResourceRequirements, SESSION_DIR, SnapshotConfig,
    SnapshotFidelity, SystemInfo, TEMPLATE_HASH_DIGITS, TRUST_DIR, TRUST_VOLUME, TemplateMetadata,
    TrustBundle, Volume, VolumeMount, WakeupProbe,
};
use tenir_record::agent::{
    Caller, EgressRule, Per, SessionLimits, SessionSettings, SessionVersion, UrlPath,
};
use tenir_record::values::{Duration, ImageRef, Quantity};
use tenir_record::{Name, Validate};

const IMAGE: &str = "registry.example/agents/notes@sha256:1111111111111111111111111111111111111111111111111111111111111111";

fn template(atespace: &str) -> ActorTemplate {
    ActorTemplate {
        metadata: TemplateMetadata {
            atespace: atespace.into(),
            name: String::new(),
        },
        containers: vec![Container {
            name: CONTAINER.into(),
            image: IMAGE.into(),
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
                    path: "/healthz".into(),
                    port: 80,
                },
                timeout_seconds: 30,
            },
            volume_mounts: vec![
                VolumeMount {
                    name: "keep-0".into(),
                    mount_path: SESSION_DIR.into(),
                },
                VolumeMount {
                    name: TRUST_VOLUME.into(),
                    mount_path: TRUST_DIR.into(),
                },
            ],
        }],
        volumes: vec![
            Volume {
                name: "keep-0".into(),
                durable_dir: Some(DurableDir {}),
                system_info: None,
            },
            Volume {
                name: TRUST_VOLUME.into(),
                durable_dir: None,
                system_info: Some(SystemInfo {
                    data_sources: vec![DataSource {
                        trust_bundle: TrustBundle {
                            names: vec![
                                "egress-mitm.ate.dev".into(),
                                "system-roots.ate.dev".into(),
                            ],
                            path: "bundle.pem".into(),
                        },
                    }],
                }),
            },
        ],
        snapshot_config: SnapshotConfig {
            preferred_fidelity: SnapshotFidelity::Volumes,
            golden_snapshot_config: GoldenSnapshotConfig {
                mode: GoldenSnapshotMode::Disabled,
            },
        },
        resources: ResourceRequirements {
            limits: Limits {
                cpu_millicores: 500,
                memory_bytes: 512 * 1024 * 1024,
            },
        },
    }
}

fn settings() -> SessionSettings {
    SessionSettings {
        per: Per::Session,
        callers: vec![Caller::parse("growth/web").unwrap()],
        tenants_from: vec![],
        resume_within: Duration::parse("5s").unwrap(),
        answer_within: Duration::parse("2m").unwrap(),
        suspend_after: Duration::parse("10m").unwrap(),
        sessions: SessionLimits {
            max: 200,
            expire_after: Duration::parse("7d").unwrap(),
        },
        at_once: 20,
        save_every: None,
        versions: vec![SessionVersion {
            name: Name::new("v1").unwrap(),
            image: ImageRef::parse(IMAGE).unwrap(),
            ready: Some(UrlPath::parse("/healthz").unwrap()),
            cpu: Quantity::parse("500m").unwrap(),
            memory: Quantity::parse("512Mi").unwrap(),
            files: vec![],
        }],
        new_sessions: Name::new("v1").unwrap(),
        move_everyone: None,
    }
}

fn the_file() -> AgentFile {
    let agent = Name::new("notes").unwrap();
    let mut template = template("growth");
    let name = template.name_for(&agent);
    assert_eq!(name.len(), "notes-".len() + TEMPLATE_HASH_DIGITS);
    template.metadata.name = name.clone();
    AgentFile {
        agent,
        settings: settings(),
        templates: vec![VersionTemplate {
            version: Name::new("v1").unwrap(),
            name,
            template,
        }],
        egress: vec![
            EgressRule::Https(HostRule {
                hostnames: vec!["api.example.com".into()],
                ports: None,
                effects: Some(Effects {
                    replace_headers: vec![ReplaceHeader {
                        header: "Authorization".into(),
                        prefix: "Bearer ".into(),
                        credential_uri: None,
                        actor_jwt: Some(ActorJwt {
                            audiences: vec!["https://agents.example".into()],
                            expiration_seconds: 900,
                        }),
                    }],
                }),
            }),
            EgressRule::TlsPassthrough(HostRule {
                hostnames: vec!["*.example.org".into()],
                ports: Some(Ports {
                    all: Some(AllPorts {}),
                    numbers: vec![],
                }),
                effects: None,
            }),
        ],
        retire: false,
    }
}

#[test]
fn a_renderer_builds_a_whole_file_in_rust() {
    let file = the_file();
    assert_eq!(file.validate(), vec![], "the file as built");

    // What the renderer writes, the strict read and the driver's read give back.
    let text = serde_json::to_string(&file).unwrap();
    assert_eq!(AgentFile::read(&text).unwrap(), file);
    let driver = AgentFile::read_for_driver(&text).unwrap();
    assert_eq!(driver.agent, file.agent);
    assert_eq!(driver.egress, file.egress);
    assert_eq!(
        driver.usable(&Name::new("v1").unwrap()),
        Some(&file.templates[0])
    );
    assert!(driver.stray.is_empty());
}

#[test]
fn all_ports_is_written_as_the_api_writes_it() {
    let json = serde_json::to_value(the_file()).unwrap();
    assert_eq!(
        json["egress"][1]["tlsPassthrough"]["ports"],
        serde_json::json!({ "all": {} })
    );
}
