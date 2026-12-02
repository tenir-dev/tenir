// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Image inspection: what an owner's image is, read from its registry
//! without pulling its layers.
//!
//! A tag is resolved to a digest. From an image for several platforms the
//! one for the cluster's node architecture is taken. An image without that
//! architecture is refused, and so is one with neither an entrypoint nor a
//! command, because a task runs only the command it names.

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
}
