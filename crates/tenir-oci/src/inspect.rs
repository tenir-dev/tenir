// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Image inspection: what an owner's image is, read from its registry
//! without pulling its layers.
//!
//! A tag is resolved to a digest. From an image for several platforms the
//! one for the cluster's node architecture is taken. An image without that
//! architecture is refused, and so is one with neither an entrypoint nor a
//! command, because a task runs only the command it names.
//!
//! For an agent it also reads, as code and with no model, what the image
//! says of how it serves: the ports it exposes, the directories it declares
//! as volumes, and the path its health check asks, which the draft of an
//! agent proposes as its ready path.

use std::collections::BTreeMap;

use oci_client::Reference;
use oci_client::manifest::OciManifest;
use serde::{Deserialize, Serialize};

use crate::registry::{self, Access, CredentialSource};
use crate::wrap::{Endpoint, at_endpoint};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Inspection {
    /// The reference as given, such as `ghcr.io/acme/agent:1.4`.
    pub reference: String,
    /// The image for the cluster's architecture, pinned by digest.
    pub pinned: String,
    /// The digest of that image's manifest.
    pub digest: String,
    /// The digest of the index it was taken from, when the reference named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_digest: Option<String>,
    pub os: String,
    pub architecture: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entrypoint: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// The names of the environment variables the image sets, without their values.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_names: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    pub layers: usize,
    /// The compressed size of the layers, in bytes.
    pub size: u64,
    /// The ports the image exposes, as its config lists them: `80/tcp`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exposed_ports: Vec<String>,
    /// The directories the image declares as volumes, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<String>,
    /// Whether the image declares a health check, `NONE` aside.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub health_check: bool,
    /// The path the image's health check asks, when it asks one in the one
    /// form whose meaning is known: an HTTP address on this machine in its
    /// command, such as `http://localhost/healthz`. Any other check gives
    /// none: an argument that looks like a path may be anything. The
    /// command itself is not kept: it may hold a secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_path: Option<String>,
    /// The port of the HTTP address the health check asks, when it names
    /// one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_port: Option<u16>,
}

impl Inspection {
    /// The command a task runs: the entrypoint followed by the command.
    pub fn argv(&self) -> Vec<String> {
        self.entrypoint
            .iter()
            .chain(&self.command)
            .cloned()
            .collect()
    }

    /// Whether the image exposes `port` over TCP.
    pub fn exposes(&self, port: u16) -> bool {
        self.exposed_ports.iter().any(|p| {
            let (number, protocol) = p.split_once('/').unwrap_or((p, "tcp"));
            number == port.to_string() && protocol.eq_ignore_ascii_case("tcp")
        })
    }
}

/// The path, and the port when it names one, that a health check's test
/// asks: `["CMD", …]` or `["CMD-SHELL", "…"]`, as an image's config holds
/// it. Only an HTTP address on this machine counts, the one form whose
/// meaning is known; a bare argument that looks like a path is not read as
/// one. `["NONE"]`, or a check that asks no such address, gives nothing.
pub fn health_path(test: &[String]) -> Option<(String, Option<u16>)> {
    let (form, rest) = test.split_first()?;
    let words: Vec<&str> = match form.as_str() {
        "CMD" => rest.iter().map(String::as_str).collect(),
        "CMD-SHELL" => rest.iter().flat_map(|s| s.split_whitespace()).collect(),
        _ => return None,
    };
    for word in &words {
        let word = word.trim_matches(|c| c == '\'' || c == '"');
        let Some(after) = word
            .strip_prefix("http://")
            .or_else(|| word.strip_prefix("https://"))
        else {
            continue;
        };
        let (authority, path) = match after.find('/') {
            Some(at) => (&after[..at], &after[at..]),
            None => (after, "/"),
        };
        let (host, port) = match authority.rfind(':') {
            Some(at) if !authority[at..].contains(']') => {
                (&authority[..at], authority[at + 1..].parse::<u16>().ok())
            }
            _ => (authority, None),
        };
        let local = matches!(
            host,
            "localhost" | "127.0.0.1" | "0.0.0.0" | "[::1]" | "[::]"
        );
        if !local {
            continue;
        }
        let path = path.split(['?', '#']).next().unwrap_or("/");
        return Some((path.to_owned(), port));
    }
    None
}

#[derive(Debug, thiserror::Error)]
pub enum InspectError {
    #[error("{reference:?} is not an image reference: {reason}")]
    Reference { reference: String, reason: String },
    #[error("{reference}: the registry did not give the image: {access:?}")]
    Unreadable { reference: String, access: Access },
    /// The credentials for the registry are there and cannot be used.
    #[error("{reference}: {reason}")]
    SignIn { reference: String, reason: String },
    #[error("{reference} has no image for linux/{wanted}; it has {}", found.join(", "))]
    NoPlatform {
        reference: String,
        wanted: String,
        found: Vec<String>,
    },
    #[error(
        "{reference} has neither an entrypoint nor a command, and a task runs only the command it names"
    )]
    NoCommand { reference: String },
    #[error("{reference}: {reason}")]
    Malformed { reference: String, reason: String },
}

/// The image's configuration, as far as inspection reads it.
#[derive(Debug, Default, Deserialize)]
struct ImageConfig {
    #[serde(default)]
    architecture: String,
    #[serde(default)]
    os: String,
    #[serde(default)]
    config: RunConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RunConfig {
    #[serde(default)]
    entrypoint: Option<Vec<String>>,
    #[serde(default)]
    cmd: Option<Vec<String>>,
    #[serde(default)]
    env: Option<Vec<String>>,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    working_dir: Option<String>,
    #[serde(default)]
    labels: Option<BTreeMap<String, String>>,
    #[serde(default)]
    exposed_ports: Option<BTreeMap<String, serde_json::Value>>,
    #[serde(default)]
    volumes: Option<BTreeMap<String, serde_json::Value>>,
    #[serde(default)]
    healthcheck: Option<Healthcheck>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Healthcheck {
    #[serde(default)]
    test: Option<Vec<String>>,
}

/// Reads `reference` for linux on `architecture`, such as `arm64`, with the
/// caller's credentials, at the registry's endpoint when `endpoints` names
/// one, as in kind, where pods reach `localhost:5001` at
/// `http://kind-registry:5000`. The pinned reference keeps the registry's
/// own name, which the nodes pull.
pub async fn inspect(
    reference: &str,
    architecture: &str,
    credentials: &CredentialSource,
    endpoints: &[Endpoint],
) -> Result<Inspection, InspectError> {
    let not_a_reference = |e: oci_client::ParseError| InspectError::Reference {
        reference: reference.to_owned(),
        reason: e.to_string(),
    };
    let named: Reference = reference.parse().map_err(not_a_reference)?;
    let host = named.resolve_registry().to_owned();
    let (client, parsed) = match at_endpoint(&named, endpoints) {
        Some((client, at)) => (client, at.parse().map_err(not_a_reference)?),
        None => (registry::client_for(&host), named.clone()),
    };
    let auth = registry::sign_in(credentials, &host).map_err(|reason| InspectError::SignIn {
        reference: reference.to_owned(),
        reason,
    })?;
    let unreadable = |error: oci_client::errors::OciDistributionError| InspectError::Unreadable {
        reference: reference.to_owned(),
        access: registry::access(&error),
    };

    let (manifest, digest) = client
        .pull_manifest(&parsed, &auth)
        .await
        .map_err(unreadable)?;
    let (image, index_digest) = match manifest {
        OciManifest::Image(_) => (parsed.clone_with_digest(digest), None),
        OciManifest::ImageIndex(index) => {
            let mut found = Vec::new();
            let mut chosen = None;
            for entry in &index.manifests {
                let Some(platform) = &entry.platform else {
                    continue;
                };
                let (os, arch) = (platform.os.to_string(), platform.architecture.to_string());
                if os == "unknown" || arch == "unknown" {
                    continue;
                }
                found.push(format!("{os}/{arch}"));
                if chosen.is_none() && os == "linux" && arch == architecture {
                    chosen = Some(entry.digest.clone());
                }
            }
            let Some(platform_digest) = chosen else {
                return Err(InspectError::NoPlatform {
                    reference: reference.to_owned(),
                    wanted: architecture.to_owned(),
                    found,
                });
            };
            (parsed.clone_with_digest(platform_digest), Some(digest))
        }
    };

    let (manifest, digest, config) = client
        .pull_manifest_and_config(&image, &auth)
        .await
        .map_err(unreadable)?;
    let pinned = format!(
        "{}/{}@{digest}",
        named.resolve_registry(),
        named.repository()
    );
    let sizes: Vec<u64> = manifest
        .layers
        .iter()
        .map(|l| u64::try_from(l.size).unwrap_or(0))
        .collect();
    from_config(
        reference,
        pinned,
        digest,
        index_digest,
        &config,
        &sizes,
        architecture,
    )
}

/// The inspection of an image from its configuration, as JSON text, and its
/// layers' sizes.
pub(crate) fn from_config(
    reference: &str,
    pinned: String,
    digest: String,
    index_digest: Option<String>,
    config: &str,
    sizes: &[u64],
    architecture: &str,
) -> Result<Inspection, InspectError> {
    let config: ImageConfig =
        serde_json::from_str(config).map_err(|e| InspectError::Malformed {
            reference: reference.to_owned(),
            reason: format!("its configuration is not an image configuration: {e}"),
        })?;
    if config.os != "linux" || config.architecture != architecture {
        return Err(InspectError::NoPlatform {
            reference: reference.to_owned(),
            wanted: architecture.to_owned(),
            found: vec![format!("{}/{}", config.os, config.architecture)],
        });
    }
    let run = config.config;
    let health = run
        .healthcheck
        .as_ref()
        .and_then(|h| h.test.as_deref())
        .and_then(health_path);
    let entrypoint = run.entrypoint.unwrap_or_default();
    let command = run.cmd.unwrap_or_default();
    if entrypoint.is_empty() && command.is_empty() {
        return Err(InspectError::NoCommand {
            reference: reference.to_owned(),
        });
    }
    Ok(Inspection {
        reference: reference.to_owned(),
        pinned,
        digest,
        index_digest,
        os: config.os,
        architecture: config.architecture,
        entrypoint,
        command,
        working_dir: run.working_dir.filter(|d| !d.is_empty()),
        user: run.user.filter(|u| !u.is_empty()),
        env_names: run
            .env
            .unwrap_or_default()
            .iter()
            .map(|e| {
                e.split_once('=')
                    .map_or(e.as_str(), |(name, _)| name)
                    .to_owned()
            })
            .collect(),
        labels: run.labels.unwrap_or_default(),
        layers: sizes.len(),
        size: sizes.iter().sum(),
        exposed_ports: run.exposed_ports.unwrap_or_default().into_keys().collect(),
        volumes: run.volumes.unwrap_or_default().into_keys().collect(),
        health_check: run
            .healthcheck
            .as_ref()
            .and_then(|h| h.test.as_deref())
            .and_then(|t| t.first())
            .is_some_and(|form| form != "NONE"),
        health_path: health.as_ref().map(|(path, _)| path.clone()),
        health_port: health.and_then(|(_, port)| port),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_is_the_entrypoint_then_the_command() {
        let inspection = Inspection {
            reference: "r".to_owned(),
            pinned: "r@sha256:0".to_owned(),
            digest: "sha256:0".to_owned(),
            index_digest: None,
            os: "linux".to_owned(),
            architecture: "arm64".to_owned(),
            entrypoint: vec!["/agent".to_owned()],
            command: vec!["--goal".to_owned(), "x".to_owned()],
            working_dir: None,
            user: None,
            env_names: Vec::new(),
            labels: BTreeMap::new(),
            layers: 1,
            size: 10,
            exposed_ports: Vec::new(),
            volumes: Vec::new(),
            health_check: false,
            health_path: None,
            health_port: None,
        };
        assert_eq!(inspection.argv(), ["/agent", "--goal", "x"]);
    }

    #[test]
    fn reads_only_the_names_of_the_environment() {
        let config: ImageConfig = serde_json::from_str(
            r#"{"architecture":"arm64","os":"linux","config":{"Env":["PATH=/usr/bin","TOKEN=not-shown"],"Cmd":["/agent"]}}"#,
        )
        .expect("config");
        assert_eq!(
            config.config.cmd.as_deref(),
            Some(&["/agent".to_owned()][..])
        );
        assert_eq!(config.config.env.as_ref().map(Vec::len), Some(2));
    }

    #[test]
    fn reads_the_ports_volumes_and_health_check_path_of_an_agent_s_image() {
        // The notes sample's config, as its Dockerfile makes it.
        let config = r#"{"architecture":"arm64","os":"linux","config":{
            "User":"10001:10001","Entrypoint":["/notes"],
            "ExposedPorts":{"80/tcp":{}},"Volumes":{"/data":{}},
            "Healthcheck":{"Test":["CMD","/notes","healthcheck","http://localhost/healthz"],"Interval":10000000000}}}"#;
        let inspection = from_config(
            "r:1",
            "r@sha256:0".into(),
            "sha256:0".into(),
            None,
            config,
            &[1],
            "arm64",
        )
        .expect("inspection");
        assert_eq!(inspection.exposed_ports, ["80/tcp"]);
        assert!(inspection.exposes(80) && !inspection.exposes(8080));
        assert_eq!(inspection.volumes, ["/data"]);
        assert!(inspection.health_check);
        assert_eq!(inspection.health_path.as_deref(), Some("/healthz"));
        assert_eq!(inspection.health_port, None);
    }

    #[test]
    fn a_health_check_gives_the_path_it_asks_and_nothing_else() {
        let test = |words: &[&str]| {
            health_path(&words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>())
        };
        assert_eq!(
            test(&["CMD", "curl", "-f", "http://localhost/healthz"]),
            Some(("/healthz".into(), None))
        );
        assert_eq!(
            test(&[
                "CMD-SHELL",
                "wget -qO- http://127.0.0.1:8080/ready?x=1 || exit 1"
            ]),
            Some(("/ready".into(), Some(8080)))
        );
        assert_eq!(
            test(&["CMD", "curl", "http://localhost:80"]),
            Some(("/".into(), Some(80)))
        );
        assert_eq!(
            test(&["CMD", "/notes", "healthcheck", "http://localhost/healthz"]),
            Some(("/healthz".into(), None))
        );
        // A bare argument that looks like a path is not read as one: it
        // may be a socket, a file or anything else (review finding 6).
        assert_eq!(test(&["CMD", "/notes", "healthcheck", "/healthz"]), None);
        assert_eq!(test(&["CMD", "/bin/probe", "/run/app/sock"]), None);
        // Another host, a file, the shell form's bare path, NONE: no path.
        assert_eq!(test(&["CMD", "curl", "http://example.com/healthz"]), None);
        assert_eq!(
            test(&["CMD", "/bin/check", "--config", "/etc/check.conf"]),
            None
        );
        assert_eq!(test(&["CMD-SHELL", "/bin/check /healthz"]), None);
        assert_eq!(test(&["NONE"]), None);
        assert_eq!(test(&[]), None);
    }

    #[test]
    fn an_image_that_says_nothing_of_serving_reads_as_before() {
        let inspection = from_config(
            "r:1",
            "r@sha256:0".into(),
            "sha256:0".into(),
            None,
            r#"{"architecture":"arm64","os":"linux","config":{"Cmd":["/agent"]}}"#,
            &[1],
            "arm64",
        )
        .expect("inspection");
        let json = serde_json::to_value(&inspection).expect("json");
        for field in [
            "exposedPorts",
            "volumes",
            "healthCheck",
            "healthPath",
            "healthPort",
        ] {
            assert!(json.get(field).is_none(), "{field} in {json}");
        }
    }
}
