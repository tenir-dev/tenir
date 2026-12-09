// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An actor template, in the names of Agent Substrate's API as JSON (the
//! spec's section 5, and `ActorTemplate` in `ateapi.proto`). It holds what
//! Tenir's template holds and no more: one container, the durable
//! directories and the trust bundle, `VOLUMES` fidelity with no golden
//! snapshot, and limits. A field this release does not know is an error,
//! because the driver must create exactly what was rendered.
//!
//! The renderer builds it once and the driver creates it as it is, so the
//! name that carries a hash of the content is worked out here, by
//! [`ActorTemplate::name_for`], for both.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::name::Name;
use crate::parse::{Errors, FieldError};

/// Hex digits of a template's hash in its name.
pub const TEMPLATE_HASH_DIGITS: usize = 8;

/// Where an agent without kept files has its empty durable directory.
pub const SESSION_DIR: &str = "/var/lib/tenir/session";

/// Where Substrate's trust bundle is mounted, as the file `bundle.pem`.
pub const TRUST_DIR: &str = "/run/ate/trust";

/// The name of the trust bundle's volume.
pub const TRUST_VOLUME: &str = "trust";

/// The name of the template's one container.
pub const CONTAINER: &str = "agent";

/// The largest a limit may be: Substrate's API holds `cpuMillicores` and
/// `memoryBytes` as `int64`.
pub const LIMIT_MAX: u64 = i64::MAX as u64;

/// The largest a probe's timeout may be: `timeoutSeconds` is an `int32` in
/// Substrate's API.
pub const PROBE_SECONDS_MAX: u32 = i32::MAX as u32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ActorTemplate {
    pub metadata: TemplateMetadata,
    pub containers: Vec<Container>,
    pub volumes: Vec<Volume>,
    pub snapshot_config: SnapshotConfig,
    pub resources: ResourceRequirements,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct TemplateMetadata {
    /// The team's atespace.
    pub atespace: String,
    /// `<agent>-<8 hex>`: see [`ActorTemplate::name_for`]. Empty only while a
    /// template is being built, and then it is left out of the JSON.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Container {
    pub name: String,
    pub image: String,
    pub env: Vec<EnvVar>,
    pub wakeup_probe: WakeupProbe,
    pub volume_mounts: Vec<VolumeMount>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct EnvVar {
    pub name: String,
    pub value: String,
}

/// What Substrate polls at a resume until the agent answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WakeupProbe {
    pub http_get: HttpGet,
    pub timeout_seconds: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct HttpGet {
    pub path: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct VolumeMount {
    pub name: String,
    pub mount_path: String,
}

/// A volume: a durable directory or the trust bundle, one of the two.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Volume {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable_dir: Option<DurableDir>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_info: Option<SystemInfo>,
}

/// A directory that Substrate keeps across suspends. It has no setting.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurableDir {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SystemInfo {
    pub data_sources: Vec<DataSource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DataSource {
    pub trust_bundle: TrustBundle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct TrustBundle {
    pub names: Vec<String>,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SnapshotConfig {
    pub preferred_fidelity: SnapshotFidelity,
    pub golden_snapshot_config: GoldenSnapshotConfig,
}

/// The only fidelity Tenir uses: durable volumes only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapshotFidelity {
    #[serde(rename = "SNAPSHOT_FIDELITY_VOLUMES")]
    Volumes,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct GoldenSnapshotConfig {
    pub mode: GoldenSnapshotMode,
}

/// Tenir never takes a golden snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GoldenSnapshotMode {
    #[serde(rename = "GOLDEN_SNAPSHOT_MODE_DISABLED")]
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ResourceRequirements {
    pub limits: Limits,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Limits {
    pub cpu_millicores: u64,
    pub memory_bytes: u64,
}

impl ActorTemplate {
    /// The template's name: `<agent>-<8 hex>`.
    ///
    /// The hex digits are the first eight of the SHA-256 of the template's
    /// content as compact JSON: the bytes `serde_json::to_string` writes for
    /// this type with `metadata.name` left out and `metadata.atespace` in.
    /// Fields come in the order the types declare them, lists keep the order
    /// they have, and no map is involved, so the same content always gives the
    /// same bytes. A change to a field's name or position here changes every
    /// template's name, so it is a change to the record's generated files.
    pub fn name_for(&self, agent: &Name) -> String {
        let mut content = self.clone();
        content.metadata.name.clear();
        let json = serde_json::to_string(&content).expect("a template is JSON");
        let digest = Sha256::digest(json.as_bytes());
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        format!("{agent}-{}", &hex[..TEMPLATE_HASH_DIGITS])
    }

    /// The values that Substrate's API cannot hold: a limit above `int64` or a
    /// probe timeout above `int32`. `at` is the field path of the template.
    pub fn bound_errors(&self, at: &str) -> Vec<FieldError> {
        let mut errors = Errors::default();
        let limits = &self.resources.limits;
        for (field, value) in [
            ("cpuMillicores", limits.cpu_millicores),
            ("memoryBytes", limits.memory_bytes),
        ] {
            if value > LIMIT_MAX {
                errors.push(
                    format!("{at}.resources.limits.{field}"),
                    format!("at most {LIMIT_MAX}, which Substrate's API (int64) holds"),
                );
            }
        }
        for (i, c) in self.containers.iter().enumerate() {
            if c.wakeup_probe.timeout_seconds > PROBE_SECONDS_MAX {
                errors.push(
                    format!("{at}.containers[{i}].wakeupProbe.timeoutSeconds"),
                    format!("at most {PROBE_SECONDS_MAX}, which Substrate's API (int32) holds"),
                );
            }
        }
        errors.into_vec()
    }

    /// The mount paths of the durable directories, in the order of their
    /// volumes `keep-0`, `keep-1` and so on.
    pub fn durable_paths(&self) -> Vec<&str> {
        let Some(container) = self.containers.first() else {
            return Vec::new();
        };
        self.volumes
            .iter()
            .filter(|v| v.durable_dir.is_some())
            .filter_map(|v| {
                container
                    .volume_mounts
                    .iter()
                    .find(|m| m.name == v.name)
                    .map(|m| m.mount_path.as_str())
            })
            .collect()
    }
}
