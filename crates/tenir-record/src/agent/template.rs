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
use crate::values::Quantity;

/// Hex digits of a template's hash in its name.
pub const TEMPLATE_HASH_DIGITS: usize = 8;

/// Where an agent without kept files has its empty durable directory.
pub const SESSION_DIR: &str = "/var/lib/tenir/session";

/// Where Substrate's trust bundle is mounted, as the file `bundle.pem`.
pub const TRUST_DIR: &str = "/run/ate/trust";

/// The name of the trust bundle's volume.
pub const TRUST_VOLUME: &str = "trust";

/// The file of the trust bundle in [`TRUST_DIR`].
pub const TRUST_FILE: &str = "bundle.pem";

/// The port an agent serves on, which `PORT` tells it: the router and the
/// wakeup probe reach it there.
pub const AGENT_PORT: u16 = 80;

/// What `SSL_CERT_FILE` holds: the trust bundle's file.
pub fn cert_file() -> String {
    format!("{TRUST_DIR}/{TRUST_FILE}")
}

/// The name of the template's one container.
pub const CONTAINER: &str = "agent";

// The bounds below are those `ateapi.proto` states for each field of the
// template (its `+k8s:maximum`, `+k8s:minimum`, `+k8s:maxItems` and
// `+k8s:maxLength`): both reads of the file refuse a number, a count or a
// length that Substrate would refuse. They do not mirror the proto's custom
// checks (the rules a validating function of Substrate's applies, such as
// how mounts name volumes, beyond those the read checks itself), so
// Substrate may still refuse a template both reads took; the driver then
// gives the version the verdict `Refused`, with Substrate's message.

/// The most CPU a template may ask for: `Resources.cpu_millicores` has
/// `+k8s:maximum=999999`, "less than 1000 cores".
pub const CPU_MILLICORES_MAX: u64 = 999_999;

/// The most memory a template may ask for: `Resources.memory_bytes` has no
/// maximum in the proto, and is an `int64`.
pub const MEMORY_BYTES_MAX: u64 = i64::MAX as u64;

/// The least memory an agent may ask for: 1 MiB. A smaller number is nearly
/// always a slip for a larger one: a bare `512` is a forgotten `Mi`.
pub const MEMORY_BYTES_MIN: u64 = 1024 * 1024;

/// The most characters of a container's image reference:
/// `Container.image` has `+k8s:maxLength=512`.
pub const IMAGE_CHARS_MAX: usize = 512;

/// The most characters of the wakeup probe's path:
/// `HTTPGetAction.path` has `+k8s:maxLength=1024`.
pub const READY_PATH_CHARS_MAX: usize = 1024;

/// The most volumes a template may have: `+k8s:maxItems=32`.
pub const VOLUMES_MAX: usize = 32;

/// The most directories an agent may keep: every template also has the trust
/// bundle's volume, so one of the [`VOLUMES_MAX`] is not for a directory.
pub const KEPT_DIRS_MAX: usize = VOLUMES_MAX - 1;

/// The most environment variables a container may have: `+k8s:maxItems=32`.
pub const ENV_VARS_MAX: usize = 32;

/// The most characters of an environment variable's name:
/// `EnvVar.name` has `+k8s:maxLength=256`.
pub const ENV_NAME_CHARS_MAX: usize = 256;

/// The environment variable that carries the port an agent serves on.
pub const ENV_PORT: &str = "PORT";

/// The environment variable that points at Substrate's trust bundle.
pub const ENV_CERT_FILE: &str = "SSL_CERT_FILE";

/// The value of a model credential's variable, in a task's render and in an
/// agent's template alike: the workload then sends the credential's header,
/// and the egress gateway replaces its value with the real key.
pub const CREDENTIAL_PLACEHOLDER: &str = "placeholder";

/// The shortest a probe's timeout may be: `WakeupProbe.timeout_seconds` has
/// `+k8s:minimum=1`.
pub const PROBE_SECONDS_MIN: u32 = 1;

/// The longest a probe's timeout may be: `WakeupProbe.timeout_seconds` has
/// `+k8s:maximum=3600`.
pub const PROBE_SECONDS_MAX: u32 = 3600;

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

    /// The values that Substrate's API refuses, by the bounds that
    /// `ateapi.proto` states for each field. `at` is the field path of the
    /// template.
    pub fn bound_errors(&self, at: &str) -> Vec<FieldError> {
        let mut errors = Errors::default();
        let limits = &self.resources.limits;
        if limits.cpu_millicores > CPU_MILLICORES_MAX {
            errors.push(
                format!("{at}.resources.limits.cpuMillicores"),
                format!("at most {CPU_MILLICORES_MAX}, as Substrate's API accepts"),
            );
        }
        if limits.memory_bytes > MEMORY_BYTES_MAX {
            errors.push(
                format!("{at}.resources.limits.memoryBytes"),
                format!("at most {MEMORY_BYTES_MAX}, which Substrate's API (int64) holds"),
            );
        }
        let e = &mut errors;
        most(
            e,
            format!("{at}.containers"),
            self.containers.len(),
            10,
            "containers",
        );
        most(
            e,
            format!("{at}.volumes"),
            self.volumes.len(),
            VOLUMES_MAX,
            "volumes",
        );
        for (i, c) in self.containers.iter().enumerate() {
            let at = format!("{at}.containers[{i}]");
            most(
                e,
                format!("{at}.image"),
                c.image.len(),
                IMAGE_CHARS_MAX,
                "characters",
            );
            most(
                e,
                format!("{at}.env"),
                c.env.len(),
                ENV_VARS_MAX,
                "variables",
            );
            for (j, v) in c.env.iter().enumerate() {
                most(
                    e,
                    format!("{at}.env[{j}].name"),
                    v.name.len(),
                    ENV_NAME_CHARS_MAX,
                    "characters",
                );
                let value = v.value.len();
                most(
                    e,
                    format!("{at}.env[{j}].value"),
                    value,
                    32768,
                    "characters",
                );
            }
            let probe = &c.wakeup_probe;
            if !(PROBE_SECONDS_MIN..=PROBE_SECONDS_MAX).contains(&probe.timeout_seconds) {
                e.push(
                    format!("{at}.wakeupProbe.timeoutSeconds"),
                    format!(
                        "from {PROBE_SECONDS_MIN} to {PROBE_SECONDS_MAX}, as Substrate's API accepts"
                    ),
                );
            }
            let path = probe.http_get.path.len();
            most(
                e,
                format!("{at}.wakeupProbe.httpGet.path"),
                path,
                READY_PATH_CHARS_MAX,
                "characters",
            );
            if probe.http_get.port == 0 {
                e.push(
                    format!("{at}.wakeupProbe.httpGet.port"),
                    "from 1 to 65535, as Substrate's API accepts",
                );
            }
            let mounts = c.volume_mounts.len();
            most(
                e,
                format!("{at}.volumeMounts"),
                mounts,
                VOLUMES_MAX,
                "mounts",
            );
            for (j, m) in c.volume_mounts.iter().enumerate() {
                let path = m.mount_path.len();
                most(
                    e,
                    format!("{at}.volumeMounts[{j}].mountPath"),
                    path,
                    4096,
                    "characters",
                );
            }
        }
        for (i, v) in self.volumes.iter().enumerate() {
            let Some(info) = &v.system_info else {
                continue;
            };
            let at = format!("{at}.volumes[{i}].systemInfo.dataSources");
            most(e, at.clone(), info.data_sources.len(), 8, "data sources");
            for (j, d) in info.data_sources.iter().enumerate() {
                let at = format!("{at}[{j}].trustBundle");
                let b = &d.trust_bundle;
                most(e, format!("{at}.names"), b.names.len(), 8, "names");
                for (k, n) in b.names.iter().enumerate() {
                    most(e, format!("{at}.names[{k}]"), n.len(), 253, "characters");
                }
                most(e, format!("{at}.path"), b.path.len(), 255, "characters");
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

/// The CPU limit of a template, in millicores, from the version's
/// quantity: more than zero (Substrate reads 0 as no limit) and within the
/// API's maximum. A quantity has whole millicores by its own parse, so this
/// never rounds.
pub fn cpu_millicores(cpu: &Quantity) -> Result<u64, String> {
    match u64::try_from(cpu.millis()) {
        Ok(0) => Err(format!(
            "cpu {} is no CPU, and Agent Substrate reads 0 as no limit: give more than zero",
            cpu.as_str()
        )),
        Ok(m) if m <= CPU_MILLICORES_MAX => Ok(m),
        _ => Err(format!(
            "cpu {} is more than the {CPU_MILLICORES_MAX} millicores that Substrate's API accepts",
            cpu.as_str()
        )),
    }
}

/// The memory limit of a template, in bytes, from the version's quantity:
/// a whole number of bytes, at least [`MEMORY_BYTES_MIN`], never written
/// with the `m` suffix, and within the API's maximum. Substrate reads the
/// limit as bytes and 0 as no limit, so `500m` (half a byte), `2000m` (two
/// bytes) and a bare `512` (512 bytes) are slips for MiB, not limits.
pub fn memory_bytes(memory: &Quantity) -> Result<u64, String> {
    let text = memory.as_str();
    let millis = memory.millis();
    if let Some(n) = text.strip_suffix('m') {
        let hint = if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) {
            if mebibytes_meant(n) {
                format!(". {text} is {n} thousandths of a byte: did you mean {n}Mi?")
            } else {
                format!(". {text} is {n} thousandths of a byte")
            }
        } else {
            String::new()
        };
        return Err(format!(
            "memory {text} is written with the m suffix, which means thousandths of a byte, and an agent's memory limit is a whole number of bytes, at least 1 MiB{hint}"
        ));
    }
    if !millis.is_multiple_of(1000) {
        return Err(format!(
            "memory {text} is not a whole number of bytes, and an agent's memory limit is a whole number of bytes, at least 1 MiB"
        ));
    }
    match u64::try_from(millis / 1000) {
        Ok(0) => Err(format!(
            "memory {text} is no memory, and Agent Substrate reads 0 as no limit: give at least 1 MiB"
        )),
        Ok(b) if b < MEMORY_BYTES_MIN => {
            let hint = if mebibytes_meant(text) {
                format!(": did you mean {text}Mi?")
            } else {
                String::new()
            };
            Err(format!(
                "memory {text} is {b} bytes, and an agent's memory limit is at least 1 MiB ({MEMORY_BYTES_MIN} bytes){hint}"
            ))
        }
        Ok(b) if b <= MEMORY_BYTES_MAX => Ok(b),
        _ => Err(format!(
            "memory {text} is more than the {MEMORY_BYTES_MAX} bytes that Substrate's API holds"
        )),
    }
}

/// The largest number of mebibytes that a slip for a limit in mebibytes
/// can plainly mean: 64 GiB. `1048575` is a byte short of 1 MiB and nobody
/// meant a tebibyte, so a larger number gets no "did you mean …Mi?".
const MEBIBYTES_MEANT_MAX: u64 = 65_536;

/// Whether `digits` is a whole number small enough that mebibytes were
/// plainly meant. Text that is not plain digits, such as `1e6` or `1.5`, is
/// not.
fn mebibytes_meant(digits: &str) -> bool {
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && digits
            .parse::<u64>()
            .is_ok_and(|n| (1..=MEBIBYTES_MEANT_MAX).contains(&n))
}

/// A list or a text longer than `ateapi.proto` lets the field be: its
/// `+k8s:maxItems` or `+k8s:maxLength`.
fn most(errors: &mut Errors, field: String, count: usize, max: usize, what: &str) {
    if count > max {
        errors.push(
            field,
            format!("at most {max} {what}, as Substrate's API accepts"),
        );
    }
}
