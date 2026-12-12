// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The one conversion from the agent's file to Substrate's messages (design
//! section 19.2): a version's template and the egress rules, as the file
//! holds them. The driver builds no template: it converts the one the
//! renderer wrote.
//!
//! Every function here names every field of every type it reads, with no
//! `..`, and fills every field of every message it writes, with no
//! `..Default::default()`. A field added to either side then fails to compile
//! here, instead of being dropped or left empty without a word.

use tenir_record::agent::egress::{
    ActorJwt, AllPorts, Effects, EgressRule, HostRule, Ports, ReplaceHeader,
};
use tenir_record::agent::template::{
    ActorTemplate, Container, DataSource, DurableDir, EnvVar, GoldenSnapshotConfig,
    GoldenSnapshotMode, HttpGet, Limits, ResourceRequirements, SnapshotConfig, SnapshotFidelity,
    SystemInfo, TemplateMetadata, TrustBundle, Volume, VolumeMount, WakeupProbe,
};
use tenir_substrate::control::ate;

/// Substrate's message for the template the file holds. It fails only on a
/// value that Substrate's API cannot hold, which the driver's read of the
/// file has already refused.
pub fn template(t: &ActorTemplate) -> Result<ate::ActorTemplate, String> {
    let ActorTemplate {
        metadata,
        containers,
        volumes,
        snapshot_config,
        resources,
    } = t;
    let TemplateMetadata { atespace, name } = metadata;
    Ok(ate::ActorTemplate {
        metadata: Some(ate::ResourceMetadata {
            atespace: atespace.clone(),
            name: name.clone(),
            uid: String::new(),
            version: 0,
            create_time: None,
            update_time: None,
            delete_time: None,
        }),
        worker_selector: None,
        containers: containers.iter().map(container).collect::<Result<_, _>>()?,
        volumes: volumes.iter().map(volume).collect(),
        snapshot_config: Some(snapshot(snapshot_config)),
        resources: Some(requirements(resources)?),
        golden_egress_policy: None,
        status: None,
    })
}

fn container(c: &Container) -> Result<ate::Container, String> {
    let Container {
        name,
        image,
        env,
        wakeup_probe,
        volume_mounts,
    } = c;
    let WakeupProbe {
        http_get,
        timeout_seconds,
    } = wakeup_probe;
    let HttpGet { path, port } = http_get;
    Ok(ate::Container {
        name: name.clone(),
        image: image.clone(),
        command: Vec::new(),
        args: Vec::new(),
        env: env
            .iter()
            .map(|EnvVar { name, value }| ate::EnvVar {
                name: name.clone(),
                value: value.clone(),
            })
            .collect(),
        wakeup_probe: Some(ate::WakeupProbe {
            http_get: Some(ate::HttpGetAction {
                path: path.clone(),
                port: i32::from(*port),
            }),
            timeout_seconds: i32::try_from(*timeout_seconds).map_err(|_| {
                format!("the probe's timeout {timeout_seconds} is more than Substrate's API holds")
            })?,
        }),
        volume_mounts: volume_mounts
            .iter()
            .map(|VolumeMount { name, mount_path }| ate::VolumeMount {
                name: name.clone(),
                mount_path: mount_path.clone(),
            })
            .collect(),
        security_context: None,
        resources: None,
    })
}

fn volume(v: &Volume) -> ate::Volume {
    let Volume {
        name,
        durable_dir,
        system_info,
    } = v;
    ate::Volume {
        name: name.clone(),
        durable_dir: durable_dir
            .as_ref()
            .map(|DurableDir {}| ate::DurableDirVolumeSource {}),
        external: None,
        system_info: system_info.as_ref().map(|SystemInfo { data_sources }| {
            ate::SystemInfoVolumeSource {
                data_sources: data_sources
                    .iter()
                    .map(|DataSource { trust_bundle }| {
                        let TrustBundle { names, path } = trust_bundle;
                        ate::SystemInfoDataSource {
                            actor_metadata: None,
                            trust_bundle: Some(ate::TrustBundleDataSource {
                                names: names.clone(),
                                path: path.clone(),
                            }),
                        }
                    })
                    .collect(),
            }
        }),
        image: None,
    }
}

fn snapshot(s: &SnapshotConfig) -> ate::SnapshotConfig {
    let SnapshotConfig {
        preferred_fidelity,
        golden_snapshot_config,
    } = s;
    let GoldenSnapshotConfig { mode } = golden_snapshot_config;
    ate::SnapshotConfig {
        storage_location: String::new(),
        preferred_fidelity: match preferred_fidelity {
            SnapshotFidelity::Volumes => ate::SnapshotFidelity::Volumes,
        } as i32,
        golden_snapshot_config: Some(ate::GoldenSnapshotConfig {
            mode: match mode {
                GoldenSnapshotMode::Disabled => ate::GoldenSnapshotMode::Disabled,
            } as i32,
        }),
    }
}

fn requirements(r: &ResourceRequirements) -> Result<ate::ResourceRequirements, String> {
    let ResourceRequirements { limits } = r;
    let Limits {
        cpu_millicores,
        memory_bytes,
    } = limits;
    let int64 = |what: &str, value: u64| {
        i64::try_from(value)
            .map_err(|_| format!("the {what} limit {value} is more than Substrate's API holds"))
    };
    Ok(ate::ResourceRequirements {
        limits: Some(ate::Resources {
            cpu_millicores: int64("CPU", *cpu_millicores)?,
            memory_bytes: int64("memory", *memory_bytes)?,
        }),
    })
}

/// Substrate's rules for a session's egress policy.
pub fn egress_rules(rules: &[EgressRule]) -> Vec<ate::EgressRule> {
    rules.iter().map(egress_rule).collect()
}

fn egress_rule(rule: &EgressRule) -> ate::EgressRule {
    match rule {
        EgressRule::Http(r) => {
            let (hostnames, ports, effects) = host_rule(r);
            ate::EgressRule {
                http: Some(ate::HttpRule {
                    hostnames,
                    ports,
                    effects,
                }),
                https: None,
                tls_passthrough: None,
            }
        }
        EgressRule::Https(r) => {
            let (hostnames, ports, effects) = host_rule(r);
            ate::EgressRule {
                http: None,
                https: Some(ate::HttpsRule {
                    hostnames,
                    ports,
                    effects,
                }),
                tls_passthrough: None,
            }
        }
        // The file's check refuses effects on TLS passed through, and
        // Substrate's rule has no place for them.
        EgressRule::TlsPassthrough(r) => {
            let (hostnames, ports, _) = host_rule(r);
            ate::EgressRule {
                http: None,
                https: None,
                tls_passthrough: Some(ate::TlsPassthroughRule { hostnames, ports }),
            }
        }
    }
}

type HostParts = (
    Vec<String>,
    Option<ate::Ports>,
    Option<ate::HttpRuleEffects>,
);

fn host_rule(r: &HostRule) -> HostParts {
    let HostRule {
        hostnames,
        ports,
        effects,
    } = r;
    let ports = ports.as_ref().map(|Ports { all, numbers }| ate::Ports {
        all: all.as_ref().map(|AllPorts {}| ate::AllPorts {}),
        numbers: numbers.iter().map(|n| i32::from(*n)).collect(),
    });
    let effects = effects
        .as_ref()
        .map(|Effects { replace_headers }| ate::HttpRuleEffects {
            replace_headers: replace_headers.iter().map(header).collect(),
        });
    (hostnames.clone(), ports, effects)
}

fn header(h: &ReplaceHeader) -> ate::CredentialHeader {
    let ReplaceHeader {
        header,
        prefix,
        credential_uri,
        actor_jwt,
    } = h;
    ate::CredentialHeader {
        header: header.clone(),
        prefix: prefix.clone(),
        credential_uri: credential_uri.clone().unwrap_or_default(),
        actor_jwt: actor_jwt.as_ref().map(
            |ActorJwt {
                 audiences,
                 expiration_seconds,
             }| ate::ActorJwtSource {
                audiences: audiences.clone(),
                expiration_seconds: *expiration_seconds,
            },
        ),
    }
}

/// What Substrate compares when it repoints an actor: the volumes, and each
/// container's volume mounts (C8).
pub fn same_files(a: &ate::ActorTemplate, b: &ate::ActorTemplate) -> bool {
    let mounts = |t: &ate::ActorTemplate| -> Vec<(String, Vec<ate::VolumeMount>)> {
        t.containers
            .iter()
            .map(|c| (c.name.clone(), c.volume_mounts.clone()))
            .collect()
    };
    a.volumes == b.volumes && mounts(a) == mounts(b)
}

/// Where a template that Substrate holds differs from the one the file
/// holds, or None when it holds the same.
///
/// Only what `ateapi.proto` says the server writes is left out of the
/// comparison:
///
/// - `metadata.uid`, `metadata.version`, `metadata.create_time`,
///   `update_time` and `delete_time`: "server-assigned", "ignored during
///   create operations" and "ignored on input" (`ResourceMetadata`), and
///   "Server-assigned metadata (uid, version, timestamps) is ignored"
///   (`CreateActorTemplateRequest`);
/// - `status`: "as are the status fields" (`CreateActorTemplateRequest`);
///   it holds only the golden snapshot's state, which "the template
///   controller" sets (`GoldenSnapshotStatus`);
/// - `golden_egress_policy`: it "May not be set when
///   snapshot_config.golden_snapshot_config.mode is DISABLED"
///   (`ActorTemplate`), and the mode is compared, so a template that the
///   comparison takes has none.
///
/// Every other field is content. The four that the file's template has no
/// place for, and so the driver never sets, must be unset or empty in the
/// held template: `worker_selector` (it chooses the pools, and so the
/// sandbox class, an actor runs on), each container's `security_context`
/// (capabilities) and its own `resources`, and
/// `snapshot_config.storage_location` (where the session's snapshots go).
/// The proto does not say that Substrate fills any of them, so a held
/// template that sets one was written by someone else, such as another
/// global owner, and it differs.
///
/// What the real Substrate writes back into a template it holds has not been
/// seen on a cluster yet. If the first run on one shows a field that
/// Substrate fills by itself, it is added to the list above then, with that
/// run's trace as the evidence.
///
/// **A field that a newer Substrate adds is invisible here** (S21 e). The
/// held template is decoded with this pin's proto, and a field this proto
/// does not know is dropped by the decode, so two templates that differ
/// only in it compare equal. A Substrate upgrade that adds a field to
/// `ActorTemplate` needs the proto, and this comparison, moved with it.
pub fn differs(want: &ate::ActorTemplate, held: &ate::ActorTemplate) -> Option<String> {
    let ate::ActorTemplate {
        metadata,
        worker_selector,
        containers,
        volumes,
        snapshot_config,
        resources,
        // Forbidden by the proto while the mode, compared below, is DISABLED.
        golden_egress_policy: _,
        // Written by the server.
        status: _,
    } = held;
    let names = |m: &Option<ate::ResourceMetadata>| {
        m.as_ref()
            .map(|m| (m.atespace.clone(), m.name.clone()))
            .unwrap_or_default()
    };
    if names(metadata) != names(&want.metadata) {
        return Some("it has another atespace or name".into());
    }
    if !unset(worker_selector) {
        return Some("it sets a worker selector".into());
    }
    if containers.len() != want.containers.len() {
        return Some("it has another number of containers".into());
    }
    for (have, wanted) in containers.iter().zip(&want.containers) {
        if !unset(&have.security_context) {
            return Some(format!(
                "its container {} sets a security context",
                have.name
            ));
        }
        if !unset(&have.resources) {
            return Some(format!("its container {} sets its own limits", have.name));
        }
        if have.image != wanted.image {
            return Some(format!("it runs the image {}", have.image));
        }
        if have.volume_mounts != wanted.volume_mounts {
            return Some("it mounts other volumes".into());
        }
        if have.wakeup_probe != wanted.wakeup_probe {
            return Some("it has another wakeup probe".into());
        }
        // Both are unset or empty, which is the same.
        let have = ate::Container {
            security_context: None,
            resources: None,
            ..have.clone()
        };
        if have != *wanted {
            return Some(format!("its container {} differs", have.name));
        }
    }
    if *resources != want.resources {
        return Some("it has other limits".into());
    }
    if *volumes != want.volumes {
        return Some("it has other volumes".into());
    }
    if let Some(s) = snapshot_config
        && !s.storage_location.is_empty()
    {
        return Some(format!("it stores snapshots at {}", s.storage_location));
    }
    if *snapshot_config != want.snapshot_config {
        return Some("it has another snapshot configuration".into());
    }
    None
}

/// Whether a message is absent, or present with nothing set.
fn unset<T: Default + PartialEq>(field: &Option<T>) -> bool {
    field.as_ref().is_none_or(|v| *v == T::default())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tenir_record::agent::AgentFile;

    use super::*;

    fn fixture(name: &str) -> AgentFile {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/agents/files")
            .join(format!("{name}.yaml"));
        let text = std::fs::read_to_string(&path).unwrap();
        AgentFile::read(&text).unwrap()
    }

    /// The message of the design's template, built by hand: `keep` are the
    /// durable directories' paths, in order.
    fn by_hand(name: &str, image: &str, keep: &[&str]) -> ate::ActorTemplate {
        let mut volumes: Vec<ate::Volume> = Vec::new();
        let mut mounts: Vec<ate::VolumeMount> = Vec::new();
        for (i, path) in keep.iter().enumerate() {
            volumes.push(ate::Volume {
                name: format!("keep-{i}"),
                durable_dir: Some(ate::DurableDirVolumeSource {}),
                ..Default::default()
            });
            mounts.push(ate::VolumeMount {
                name: format!("keep-{i}"),
                mount_path: (*path).into(),
            });
        }
        volumes.push(ate::Volume {
            name: "trust".into(),
            system_info: Some(ate::SystemInfoVolumeSource {
                data_sources: vec![ate::SystemInfoDataSource {
                    trust_bundle: Some(ate::TrustBundleDataSource {
                        names: vec!["egress-mitm.ate.dev".into(), "system-roots.ate.dev".into()],
                        path: "bundle.pem".into(),
                    }),
                    ..Default::default()
                }],
            }),
            ..Default::default()
        });
        mounts.push(ate::VolumeMount {
            name: "trust".into(),
            mount_path: "/run/ate/trust".into(),
        });
        ate::ActorTemplate {
            metadata: Some(ate::ResourceMetadata {
                atespace: "growth".into(),
                name: name.into(),
                ..Default::default()
            }),
            containers: vec![ate::Container {
                name: "agent".into(),
                image: image.into(),
                env: vec![
                    ate::EnvVar {
                        name: "PORT".into(),
                        value: "80".into(),
                    },
                    ate::EnvVar {
                        name: "SSL_CERT_FILE".into(),
                        value: "/run/ate/trust/bundle.pem".into(),
                    },
                ],
                wakeup_probe: Some(ate::WakeupProbe {
                    http_get: Some(ate::HttpGetAction {
                        path: "/healthz".into(),
                        port: 80,
                    }),
                    timeout_seconds: 30,
                }),
                volume_mounts: mounts,
                ..Default::default()
            }],
            volumes,
            snapshot_config: Some(ate::SnapshotConfig {
                preferred_fidelity: ate::SnapshotFidelity::Volumes as i32,
                golden_snapshot_config: Some(ate::GoldenSnapshotConfig {
                    mode: ate::GoldenSnapshotMode::Disabled as i32,
                }),
                ..Default::default()
            }),
            resources: Some(ate::ResourceRequirements {
                limits: Some(ate::Resources {
                    cpu_millicores: 1000,
                    memory_bytes: 2 << 30,
                }),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn the_fixtures_templates_become_the_messages_built_by_hand() {
        let f = fixture("release-helper");
        let images = [
            format!(
                "registry.example/agents/release-helper@sha256:{}",
                "4".repeat(64)
            ),
            format!(
                "registry.example/agents/release-helper@sha256:{}",
                "a".repeat(64)
            ),
        ];
        for (t, image) in f.templates.iter().zip(&images) {
            let want = by_hand(&t.name, image, &["/cache", "/data"]);
            assert_eq!(template(&t.template).unwrap(), want, "{}", t.version);
            assert_eq!(differs(&want, &template(&t.template).unwrap()), None);
        }
        let small = fixture("smallest");
        let t = &small.templates[0];
        let image = t.template.containers[0].image.clone();
        let mut want = by_hand(&t.name, &image, &["/var/lib/tenir/session"]);
        let limits = &t.template.resources.limits;
        want.resources = Some(ate::ResourceRequirements {
            limits: Some(ate::Resources {
                cpu_millicores: i64::try_from(limits.cpu_millicores).unwrap(),
                memory_bytes: i64::try_from(limits.memory_bytes).unwrap(),
            }),
        });
        assert_eq!(template(&t.template).unwrap(), want);
    }

    #[test]
    fn a_value_the_api_cannot_hold_is_not_converted() {
        let mut t = fixture("smallest").templates[0].template.clone();
        t.resources.limits.memory_bytes = u64::MAX;
        assert!(template(&t).unwrap_err().contains("memory"));
        let mut t = fixture("smallest").templates[0].template.clone();
        t.containers[0].wakeup_probe.timeout_seconds = u32::MAX;
        assert!(template(&t).unwrap_err().contains("timeout"));
    }

    #[test]
    fn what_the_proto_says_the_server_writes_is_not_a_difference() {
        let want = template(&fixture("release-helper").templates[0].template).unwrap();
        let mut held = want.clone();
        let m = held.metadata.as_mut().unwrap();
        m.uid = "u-1".into();
        m.version = 3;
        m.create_time = Some(prost_types::Timestamp {
            seconds: 1,
            nanos: 0,
        });
        m.update_time = m.create_time;
        held.status = Some(ate::ActorTemplateStatus {
            golden_snapshot_status: Some(ate::GoldenSnapshotStatus {
                error_message: "x".into(),
                ..Default::default()
            }),
        });
        assert_eq!(differs(&want, &held), None);
        // An empty message is as good as none.
        held.worker_selector = Some(ate::Selector::default());
        held.containers[0].security_context = Some(ate::SecurityContext::default());
        assert_eq!(differs(&want, &held), None);

        let other = |change: fn(&mut ate::ActorTemplate), what: &str| {
            let mut held = want.clone();
            change(&mut held);
            let why = differs(&want, &held).unwrap_or_default();
            assert!(why.contains(what), "{what}: {why:?}");
        };
        other(|t| t.containers[0].image.push('0'), "image");
        other(
            |t| {
                t.resources
                    .as_mut()
                    .unwrap()
                    .limits
                    .as_mut()
                    .unwrap()
                    .cpu_millicores = 1;
            },
            "limits",
        );
        other(
            |t| t.containers[0].volume_mounts.pop().map(drop).unwrap(),
            "mounts",
        );
        other(|t| t.volumes[0].name = "keep-9".into(), "volumes");
        other(|t| t.containers[0].env.clear(), "container agent");
        other(
            |t| t.metadata.as_mut().unwrap().atespace = "support".into(),
            "atespace",
        );
        // What the file's template has no place for, set by someone else.
        other(
            |t| {
                t.worker_selector = Some(ate::Selector {
                    match_labels: [("class".to_owned(), "gvisor".to_owned())].into(),
                });
            },
            "worker selector",
        );
        other(
            |t| {
                t.containers[0].security_context = Some(ate::SecurityContext {
                    capabilities: Some(ate::Capabilities {
                        add: vec!["SETUID".into()],
                        drop: vec![],
                    }),
                });
            },
            "security context",
        );
        other(
            |t| {
                t.containers[0].resources = Some(ate::ResourceRequirements {
                    limits: Some(ate::Resources {
                        cpu_millicores: 1,
                        memory_bytes: 0,
                    }),
                });
            },
            "its own limits",
        );
        other(
            |t| t.snapshot_config.as_mut().unwrap().storage_location = "gs://x".into(),
            "gs://x",
        );
    }

    #[test]
    fn egress_rules_become_substrate_s() {
        let f = fixture("release-helper");
        let rules = egress_rules(&f.egress);
        assert_eq!(
            rules,
            [
                ate::EgressRule {
                    https: Some(ate::HttpsRule {
                        hostnames: vec!["api.openai.com".into()],
                        ports: None,
                        effects: Some(ate::HttpRuleEffects {
                            replace_headers: vec![ate::CredentialHeader {
                                header: "Authorization".into(),
                                prefix: "Bearer ".into(),
                                credential_uri:
                                    "ate-secret://k8s.io/default/tenir-runs-growth/growth-openai/key"
                                        .into(),
                                actor_jwt: None,
                            }],
                        }),
                    }),
                    ..Default::default()
                },
                ate::EgressRule {
                    tls_passthrough: Some(ate::TlsPassthroughRule {
                        hostnames: vec!["api.github.com".into()],
                        ports: Some(ate::Ports {
                            all: None,
                            numbers: vec![443],
                        }),
                    }),
                    ..Default::default()
                },
            ]
        );
    }
}
