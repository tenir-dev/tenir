// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The actor template of one version of an agent (spec section 5, "What
//! Tenir renders"): the owner's image as it is, a durable directory for each
//! kept directory, Substrate's trust bundle at one path, `VOLUMES` fidelity
//! and no golden snapshot.
//!
//! The volumes and the volume mounts depend only on the kept directories,
//! sorted, so a session moves to any version that keeps the same ones (C8).
//! An agent that keeps no files gets one empty durable directory, because
//! Substrate cannot suspend an actor without one at `VOLUMES` fidelity (C1).

use prost::Message;
use tenir_record::Name;
use tenir_record::agent::SessionVersion;
use tenir_substrate::control::ate;

use crate::Error;
use crate::names::{kept_in_order, template_name};

/// Where an agent without `keep.files` has its empty durable directory.
pub const SESSION_DIR: &str = "/var/lib/tenir/session";

/// Where Substrate's trust bundle is mounted, as the file `bundle.pem`. The
/// record keeps kept directories clear of `/run/ate`.
pub const TRUST_DIR: &str = "/run/ate/trust";

/// The trust bundles that the egress gateway's interception and public
/// roots need, unified into one file.
pub const TRUST_NAMES: [&str; 2] = ["egress-mitm.ate.dev", "system-roots.ate.dev"];

/// The port every agent listens on.
pub const PORT: i32 = 80;

/// How long Substrate polls the ready path at a resume before it gives up.
/// The router answers a caller at 9 s, and the resume goes on.
pub const PROBE_SECONDS: i32 = 30;

const AGENT: &str = "agent";
const TRUST_VOLUME: &str = "trust";

/// A template, with the name that its content gives it.
#[derive(Debug, Clone, PartialEq)]
pub struct Built {
    pub name: String,
    pub template: ate::ActorTemplate,
}

/// The template of `version` of `agent`, in `atespace`.
pub fn build(atespace: &str, agent: &Name, version: &SessionVersion) -> Result<Built, Error> {
    let invalid =
        |what: String| Error::Invalid(format!("{agent} version {}: {what}", version.name));
    let cpu = i64::try_from(version.cpu.millis())
        .ok()
        .filter(|m| *m > 0)
        .ok_or_else(|| {
            invalid(format!(
                "the CPU limit {} is not usable",
                version.cpu.as_str()
            ))
        })?;
    let memory = i64::try_from(version.memory.millis() / 1000)
        .ok()
        .filter(|b| *b > 0)
        .ok_or_else(|| {
            invalid(format!(
                "the memory limit {} is not usable",
                version.memory.as_str()
            ))
        })?;
    let mut kept = kept_in_order(&version.files);
    if kept.is_empty() {
        kept.push(SESSION_DIR);
    }

    let mut volumes: Vec<ate::Volume> = Vec::new();
    let mut mounts: Vec<ate::VolumeMount> = Vec::new();
    for (i, dir) in kept.iter().enumerate() {
        let name = format!("keep-{i}");
        volumes.push(ate::Volume {
            name: name.clone(),
            durable_dir: Some(ate::DurableDirVolumeSource {}),
            ..ate::Volume::default()
        });
        mounts.push(ate::VolumeMount {
            name,
            mount_path: (*dir).to_owned(),
        });
    }
    volumes.push(ate::Volume {
        name: TRUST_VOLUME.into(),
        system_info: Some(ate::SystemInfoVolumeSource {
            data_sources: vec![ate::SystemInfoDataSource {
                trust_bundle: Some(ate::TrustBundleDataSource {
                    names: TRUST_NAMES.iter().map(|n| (*n).to_owned()).collect(),
                    path: "bundle.pem".into(),
                }),
                ..ate::SystemInfoDataSource::default()
            }],
        }),
        ..ate::Volume::default()
    });
    mounts.push(ate::VolumeMount {
        name: TRUST_VOLUME.into(),
        mount_path: TRUST_DIR.into(),
    });

    let env = |name: &str, value: String| ate::EnvVar {
        name: name.into(),
        value,
    };
    let container = ate::Container {
        name: AGENT.into(),
        image: version.image.as_str().to_owned(),
        env: vec![
            env("PORT", PORT.to_string()),
            env("SSL_CERT_FILE", format!("{TRUST_DIR}/bundle.pem")),
        ],
        // Without a ready path there is nothing to poll: a resume then
        // returns when the container has started.
        wakeup_probe: version.ready.as_ref().map(|path| ate::WakeupProbe {
            http_get: Some(ate::HttpGetAction {
                path: path.as_str().to_owned(),
                port: PORT,
            }),
            timeout_seconds: PROBE_SECONDS,
        }),
        volume_mounts: mounts,
        ..ate::Container::default()
    };
    let mut template = ate::ActorTemplate {
        metadata: None,
        containers: vec![container],
        volumes,
        snapshot_config: Some(ate::SnapshotConfig {
            preferred_fidelity: ate::SnapshotFidelity::Volumes as i32,
            golden_snapshot_config: Some(ate::GoldenSnapshotConfig {
                mode: ate::GoldenSnapshotMode::Disabled as i32,
            }),
            ..ate::SnapshotConfig::default()
        }),
        resources: Some(ate::ResourceRequirements {
            limits: Some(ate::Resources {
                cpu_millicores: cpu,
                memory_bytes: memory,
            }),
        }),
        ..ate::ActorTemplate::default()
    };
    let name = template_name(agent, &version.name, &template.encode_to_vec());
    template.metadata = Some(ate::ResourceMetadata {
        atespace: atespace.to_owned(),
        name: name.clone(),
        ..ate::ResourceMetadata::default()
    });
    Ok(Built { name, template })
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

#[cfg(test)]
mod tests {
    use tenir_record::values::{ImageRef, Quantity};

    use super::*;
    use crate::testing::version;

    fn agent() -> Name {
        Name::new("notes").unwrap()
    }

    #[test]
    fn a_template_is_the_image_its_mounts_and_its_limits() {
        let built = build("growth", &agent(), &version("v1", &["/data"])).unwrap();
        let t = &built.template;
        let meta = t.metadata.as_ref().unwrap();
        assert_eq!(meta.atespace, "growth");
        assert_eq!(meta.name, built.name);
        assert!(built.name.starts_with("notes-"));

        let c = &t.containers[0];
        assert_eq!(c.name, "agent");
        assert_eq!(
            c.image,
            format!("registry.example/agents/notes@sha256:{}", "1".repeat(64))
        );
        assert!(
            c.command.is_empty() && c.args.is_empty(),
            "the image's own entrypoint"
        );
        let env: Vec<_> = c
            .env
            .iter()
            .map(|e| (e.name.as_str(), e.value.as_str()))
            .collect();
        assert_eq!(
            env,
            [
                ("PORT", "80"),
                ("SSL_CERT_FILE", "/run/ate/trust/bundle.pem")
            ]
        );
        let probe = c.wakeup_probe.as_ref().unwrap();
        assert_eq!(probe.http_get.as_ref().unwrap().path, "/healthz");
        assert_eq!(probe.http_get.as_ref().unwrap().port, 80);
        assert_eq!(probe.timeout_seconds, 30);

        let mounts: Vec<_> = c
            .volume_mounts
            .iter()
            .map(|m| (m.name.as_str(), m.mount_path.as_str()))
            .collect();
        assert_eq!(mounts, [("keep-0", "/data"), ("trust", "/run/ate/trust")]);
        assert!(t.volumes[0].durable_dir.is_some());
        let trust = t.volumes[1].system_info.as_ref().unwrap().data_sources[0]
            .trust_bundle
            .as_ref()
            .unwrap();
        assert_eq!(trust.names, ["egress-mitm.ate.dev", "system-roots.ate.dev"]);
        assert_eq!(trust.path, "bundle.pem");

        let cfg = t.snapshot_config.as_ref().unwrap();
        assert_eq!(
            cfg.preferred_fidelity,
            ate::SnapshotFidelity::Volumes as i32
        );
        assert_eq!(
            cfg.golden_snapshot_config.as_ref().unwrap().mode,
            ate::GoldenSnapshotMode::Disabled as i32
        );
        let limits = t.resources.as_ref().unwrap().limits.as_ref().unwrap();
        assert_eq!(
            (limits.cpu_millicores, limits.memory_bytes),
            (1000, 2 << 30)
        );
    }

    #[test]
    fn an_agent_that_keeps_no_files_still_has_a_durable_directory() {
        // C1: without one a synchronous suspend fails.
        let built = build("growth", &agent(), &version("v1", &[])).unwrap();
        let t = &built.template;
        assert_eq!(
            t.volumes.iter().filter(|v| v.durable_dir.is_some()).count(),
            1
        );
        assert_eq!(
            t.containers[0].volume_mounts[0].mount_path,
            "/var/lib/tenir/session"
        );
    }

    #[test]
    fn versions_that_keep_the_same_directories_have_the_same_volumes_and_mounts() {
        let a = build("growth", &agent(), &version("v1", &["/data", "/cache"])).unwrap();
        let mut other = version("v2", &["/cache", "/data"]);
        other.image = ImageRef::parse(&format!(
            "registry.example/agents/notes@sha256:{}",
            "5c".repeat(32)
        ))
        .unwrap();
        other.cpu = Quantity::parse("500m").unwrap();
        other.ready = None;
        let b = build("growth", &agent(), &other).unwrap();
        assert!(same_files(&a.template, &b.template));
        assert_ne!(a.name, b.name);
        assert!(b.template.containers[0].wakeup_probe.is_none());

        let c = build("growth", &agent(), &version("v3", &["/data"])).unwrap();
        assert!(!same_files(&a.template, &c.template));
        let none = build("growth", &agent(), &version("v4", &[])).unwrap();
        assert!(!same_files(&c.template, &none.template));
    }

    #[test]
    fn a_template_is_named_for_its_content() {
        let a = build("growth", &agent(), &version("v1", &["/data"])).unwrap();
        let again = build("growth", &agent(), &version("v1", &["/data"])).unwrap();
        assert_eq!(a, again);
        // Anything in it changes the name: a limit, an image, a directory,
        // the version.
        let mut cpu = version("v1", &["/data"]);
        cpu.cpu = Quantity::parse("2").unwrap();
        let mut files = version("v1", &["/data", "/more"]);
        files.ready = None;
        for other in [cpu, files, version("v2", &["/data"])] {
            assert_ne!(a.name, build("growth", &agent(), &other).unwrap().name);
        }
        // The atespace is not part of the content.
        assert_eq!(
            a.name,
            build("support", &agent(), &version("v1", &["/data"]))
                .unwrap()
                .name
        );
    }

    #[test]
    fn limits_that_make_no_template_are_refused() {
        let mut v = version("v1", &["/data"]);
        v.cpu = Quantity::parse("0").unwrap();
        assert!(
            matches!(build("growth", &agent(), &v), Err(Error::Invalid(m)) if m.contains("CPU"))
        );
        let mut v = version("v1", &["/data"]);
        v.memory = Quantity::parse("0").unwrap();
        assert!(
            matches!(build("growth", &agent(), &v), Err(Error::Invalid(m)) if m.contains("memory"))
        );
    }
}
