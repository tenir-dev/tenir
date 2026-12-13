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
    /// The directories the image declares as volumes, by name: the image's
    /// config holds them in a map.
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
    /// Whether the health check asks an `https` address, whatever its port.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub health_tls: bool,
    /// What the bounds of an agent's inspection cut, one sentence for each
    /// bound, for the owner: see [`Inspection::bounded`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cut: Vec<String>,
}

/// The most bytes of an image's config read for an agent.
pub const CONFIG_BYTES_MAX: usize = 4 << 20;
/// The most volumes taken from an agent's image.
pub const VOLUMES_TAKEN_MAX: usize = 64;
/// The most exposed ports taken from an agent's image.
pub const PORTS_TAKEN_MAX: usize = 64;
/// The most labels taken from an agent's image.
pub const LABELS_TAKEN_MAX: usize = 128;
/// The most names of environment variables taken from an agent's image.
pub const ENV_NAMES_TAKEN_MAX: usize = 128;
/// The most arguments of its entrypoint and command, together, taken from
/// an agent's image.
pub const ARGS_TAKEN_MAX: usize = 64;
/// The most characters of any one value taken from an agent's image: a
/// volume, a port, a label's name or value, a variable's name, an
/// argument, the working directory, the user, the health check's path.
pub const VALUE_CHARS_MAX: usize = 1024;

/// The most platforms of an image's index that an error names.
const PLATFORMS_NAMED_MAX: usize = 16;

/// Adds a platform to the list an error names, up to
/// [`PLATFORMS_NAMED_MAX`]; the others are only counted in `more`.
fn name_platform(found: &mut Vec<String>, more: &mut usize, os: &str, arch: &str) {
    if found.len() < PLATFORMS_NAMED_MAX {
        found.push(format!("{}/{}", quoted(os), quoted(arch)));
    } else {
        *more += 1;
    }
}

/// Ends the list with how many platforms it leaves out.
fn close_platforms(found: &mut Vec<String>, more: usize) {
    if more > 0 {
        found.push(format!("and {more} more"));
    }
}

fn long(value: &str) -> bool {
    value.chars().count() > VALUE_CHARS_MAX
}

/// `items` without those longer than [`VALUE_CHARS_MAX`], and at most `max`
/// of the others, with a sentence in `cut` for each bound that cut.
/// `order` says in what order the first `max` are: "by name" for what the
/// image's config holds in a map, empty for what it lists.
fn bound_list(items: &mut Vec<String>, max: usize, what: &str, order: &str, cut: &mut Vec<String>) {
    let before = items.len();
    items.retain(|v| !long(v));
    if before > items.len() {
        cut.push(format!(
            "Tenir left out {} {what} of the image longer than {VALUE_CHARS_MAX} characters.",
            before - items.len()
        ));
    }
    if items.len() > max {
        cut.push(format!(
            "The image lists {} {what}, and Tenir takes at most {max}: it took the first {max}{order}.",
            items.len()
        ));
        items.truncate(max);
    }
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

    /// This inspection within the bounds that hold for an agent's image,
    /// whose values reach the card, the drafted file and the stage pod's
    /// log: at most [`VOLUMES_TAKEN_MAX`] volumes, [`PORTS_TAKEN_MAX`]
    /// ports, [`LABELS_TAKEN_MAX`] labels, [`ENV_NAMES_TAKEN_MAX`]
    /// variable names and [`ARGS_TAKEN_MAX`] arguments, and no value longer
    /// than [`VALUE_CHARS_MAX`] characters. Each bound that cuts adds a
    /// sentence to `cut`, which names no value of the image. Bounding twice
    /// cuts nothing more.
    #[must_use]
    pub fn bounded(mut self) -> Self {
        let mut cut = std::mem::take(&mut self.cut);
        bound_list(
            &mut self.volumes,
            VOLUMES_TAKEN_MAX,
            "volumes",
            " by name",
            &mut cut,
        );
        bound_list(
            &mut self.exposed_ports,
            PORTS_TAKEN_MAX,
            "exposed ports",
            " by name",
            &mut cut,
        );
        bound_list(
            &mut self.env_names,
            ENV_NAMES_TAKEN_MAX,
            "environment variables",
            "",
            &mut cut,
        );
        let before = self.labels.len();
        self.labels.retain(|k, v| !long(k) && !long(v));
        if before > self.labels.len() {
            cut.push(format!(
                "Tenir left out {} labels of the image longer than {VALUE_CHARS_MAX} characters.",
                before - self.labels.len()
            ));
        }
        if self.labels.len() > LABELS_TAKEN_MAX {
            cut.push(format!(
                "The image has {} labels, and Tenir takes at most {LABELS_TAKEN_MAX}: it took the first {LABELS_TAKEN_MAX} by name.",
                self.labels.len()
            ));
            self.labels = std::mem::take(&mut self.labels)
                .into_iter()
                .take(LABELS_TAKEN_MAX)
                .collect();
        }
        let args = self.entrypoint.len() + self.command.len();
        if args > ARGS_TAKEN_MAX || self.entrypoint.iter().chain(&self.command).any(|a| long(a)) {
            cut.push(format!(
                "The image's command is longer than Tenir keeps of an agent's, {ARGS_TAKEN_MAX} arguments of at most {VALUE_CHARS_MAX} characters, so it is not kept: an agent runs its image's own command."
            ));
            self.entrypoint.clear();
            self.command.clear();
        }
        for (value, what) in [
            (&mut self.working_dir, "working directory"),
            (&mut self.user, "user"),
            (&mut self.health_path, "health check's path"),
        ] {
            if value.as_deref().is_some_and(long) {
                cut.push(format!(
                    "The image's {what} is longer than {VALUE_CHARS_MAX} characters, so Tenir did not take it."
                ));
                *value = None;
            }
        }
        cut.dedup();
        self.cut = cut;
        self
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
/// one. An address with user information (`@`) or a port that is no
/// number is not on this machine, and `https` with no port is port 443.
/// `["NONE"]`, or a check that asks no such address, gives nothing.
pub fn health_path(test: &[String]) -> Option<(String, Option<u16>)> {
    health_address(test).map(|(path, port, _)| (path, port))
}

/// [`health_path`] with whether the address is `https`.
pub fn health_address(test: &[String]) -> Option<(String, Option<u16>, bool)> {
    let (form, rest) = test.split_first()?;
    let words: Vec<&str> = match form.as_str() {
        "CMD" => rest.iter().map(String::as_str).collect(),
        "CMD-SHELL" => rest.iter().flat_map(|s| s.split_whitespace()).collect(),
        _ => return None,
    };
    for word in &words {
        let word = word.trim_matches(|c| c == '\'' || c == '"');
        let (secure, after) = match (word.strip_prefix("http://"), word.strip_prefix("https://")) {
            (Some(after), _) => (false, after),
            (None, Some(after)) => (true, after),
            (None, None) => continue,
        };
        let (authority, path) = match after.find('/') {
            Some(at) => (&after[..at], &after[at..]),
            None => (after, "/"),
        };
        // An authority with user information is another host than the
        // one before the '@': `localhost:1@evil.example`.
        if authority.contains('@') {
            continue;
        }
        let (host, port) = match authority.rfind(':') {
            Some(at) if !authority[at..].contains(']') => {
                let Ok(port) = authority[at + 1..].parse::<u16>() else {
                    continue;
                };
                (&authority[..at], Some(port))
            }
            // No port: `https` runs on 443, over TLS.
            _ => (authority, secure.then_some(443)),
        };
        let local = matches!(
            host,
            "localhost" | "127.0.0.1" | "0.0.0.0" | "[::1]" | "[::]"
        );
        if !local {
            continue;
        }
        let path = path.split(['?', '#']).next().unwrap_or("/");
        return Some((path.to_owned(), port, secure));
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
    inspect_within(reference, architecture, credentials, endpoints, None).await
}

/// [`inspect`], for an agent's image: its config read only up to
/// [`CONFIG_BYTES_MAX`], refused past it, and the inspection
/// [bounded](Inspection::bounded).
pub async fn inspect_agent(
    reference: &str,
    architecture: &str,
    credentials: &CredentialSource,
    endpoints: &[Endpoint],
) -> Result<Inspection, InspectError> {
    inspect_within(
        reference,
        architecture,
        credentials,
        endpoints,
        Some(CONFIG_BYTES_MAX),
    )
    .await
    .map(Inspection::bounded)
}

async fn inspect_within(
    reference: &str,
    architecture: &str,
    credentials: &CredentialSource,
    endpoints: &[Endpoint],
    config_max: Option<usize>,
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
            let mut more = 0usize;
            let mut chosen = None;
            for entry in &index.manifests {
                let Some(platform) = &entry.platform else {
                    continue;
                };
                let (os, arch) = (platform.os.to_string(), platform.architecture.to_string());
                if os == "unknown" || arch == "unknown" {
                    continue;
                }
                name_platform(&mut found, &mut more, &os, &arch);
                if chosen.is_none() && os == "linux" && arch == architecture {
                    chosen = Some(entry.digest.clone());
                }
            }
            let Some(platform_digest) = chosen else {
                close_platforms(&mut found, more);
                return Err(InspectError::NoPlatform {
                    reference: reference.to_owned(),
                    wanted: architecture.to_owned(),
                    found,
                });
            };
            (parsed.clone_with_digest(platform_digest), Some(digest))
        }
    };

    let (manifest, digest, config) = match config_max {
        None => client
            .pull_manifest_and_config(&image, &auth)
            .await
            .map_err(unreadable)?,
        Some(max) => {
            let (manifest, digest) = client
                .pull_image_manifest(&image, &auth)
                .await
                .map_err(unreadable)?;
            let too_big = || InspectError::Malformed {
                reference: reference.to_owned(),
                reason: format!(
                    "its config is larger than the {max} bytes Tenir reads of an agent's image"
                ),
            };
            if usize::try_from(manifest.config.size).map_or(true, |size| size > max) {
                return Err(too_big());
            }
            let mut config = crate::wrap::Bounded::new(max);
            if let Err(e) = client
                .pull_blob(&image, &manifest.config, &mut config)
                .await
            {
                return Err(if config.over {
                    too_big()
                } else {
                    unreadable(e)
                });
            }
            let config = String::from_utf8(config.bytes).map_err(|_| InspectError::Malformed {
                reference: reference.to_owned(),
                reason: "its config is not UTF-8".into(),
            })?;
            (manifest, digest, config)
        }
    };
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

/// A value the image's own words gave, for an error that is said on a pull
/// request: as it is when it is a plain word within [`VALUE_CHARS_MAX`]
/// characters (`amd64`), otherwise in quotes with its escapes and cut there.
fn quoted(value: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    if value.chars().count() <= VALUE_CHARS_MAX && value.chars().all(plain) {
        return value.to_owned();
    }
    let cut: String = value.chars().take(VALUE_CHARS_MAX).collect();
    let mut text = format!("{cut:?}");
    if value.chars().count() > VALUE_CHARS_MAX {
        text.push('…');
    }
    text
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
            reason: format!(
                "its configuration is not an image configuration: {}",
                quoted(&e.to_string())
            ),
        })?;
    if config.os != "linux" || config.architecture != architecture {
        return Err(InspectError::NoPlatform {
            reference: reference.to_owned(),
            wanted: architecture.to_owned(),
            found: vec![format!(
                "{}/{}",
                quoted(&config.os),
                quoted(&config.architecture)
            )],
        });
    }
    let run = config.config;
    let health = run
        .healthcheck
        .as_ref()
        .and_then(|h| h.test.as_deref())
        .and_then(health_address);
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
        health_path: health.as_ref().map(|(path, _, _)| path.clone()),
        health_port: health.as_ref().and_then(|(_, port, _)| *port),
        health_tls: health.as_ref().is_some_and(|(_, _, tls)| *tls),
        cut: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_health_check_over_tls_is_known_on_any_port() {
        let ask = |word: &str| {
            health_address(&["CMD".into(), "curl".into(), word.into()]).map(|(_, _, tls)| tls)
        };
        assert_eq!(ask("https://localhost:80/healthz"), Some(true));
        assert_eq!(ask("https://localhost/healthz"), Some(true));
        assert_eq!(ask("http://localhost:80/healthz"), Some(false));
    }

    #[test]
    fn an_index_of_many_platforms_is_named_by_sixteen_and_a_count() {
        let (mut found, mut more) = (Vec::new(), 0);
        for n in 0..1000 {
            name_platform(&mut found, &mut more, "linux", &format!("arch{n}"));
        }
        close_platforms(&mut found, more);
        assert_eq!(found.len(), PLATFORMS_NAMED_MAX + 1);
        assert_eq!(found[0], "linux/arch0");
        assert_eq!(found[PLATFORMS_NAMED_MAX], "and 984 more");
        let (mut few, mut none) = (Vec::new(), 0);
        name_platform(&mut few, &mut none, "linux", "amd64");
        close_platforms(&mut few, none);
        assert_eq!(few, ["linux/amd64"]);
    }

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
            health_tls: false,
            cut: Vec::new(),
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
    fn a_health_check_with_user_information_or_tls_is_not_read_as_port_80() {
        let test = |word: &str| health_path(&["CMD".into(), "curl".into(), word.into()]);
        // The host is what follows the '@'.
        assert_eq!(test("http://localhost:1@evil.example/healthz"), None);
        assert_eq!(test("http://localhost@evil.example/healthz"), None);
        assert_eq!(test("http://localhost:x/healthz"), None);
        // `https` with no port runs on 443, over TLS.
        assert_eq!(
            test("https://localhost/healthz"),
            Some(("/healthz".into(), Some(443)))
        );
        assert_eq!(
            test("https://localhost:8443/healthz"),
            Some(("/healthz".into(), Some(8443)))
        );
        assert_eq!(
            test("http://localhost/healthz"),
            Some(("/healthz".into(), None))
        );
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

    #[test]
    fn an_agent_s_inspection_is_bounded_and_says_what_was_cut() {
        let long = "x".repeat(VALUE_CHARS_MAX + 1);
        let mut labels: BTreeMap<String, String> = (0..200)
            .map(|n| (format!("l{n:03}"), "v".to_owned()))
            .collect();
        labels.insert(long.clone(), "v".into());
        let inspection = Inspection {
            reference: "r:1".into(),
            pinned: "r@sha256:0".into(),
            digest: "sha256:0".into(),
            index_digest: None,
            os: "linux".into(),
            architecture: "arm64".into(),
            entrypoint: vec!["/agent".into(); 100],
            command: Vec::new(),
            working_dir: Some(long.clone()),
            user: None,
            env_names: (0..500).map(|n| format!("E{n}")).collect(),
            labels,
            layers: 1,
            size: 1,
            exposed_ports: vec!["80/tcp".into(), long.clone()],
            volumes: (0..1000).map(|n| format!("/v{n}")).collect(),
            health_check: true,
            health_path: Some(format!("/{long}")),
            health_port: None,
            health_tls: false,
            cut: Vec::new(),
        };
        let bounded = inspection.bounded();
        assert_eq!(bounded.volumes.len(), VOLUMES_TAKEN_MAX);
        assert_eq!(bounded.exposed_ports, ["80/tcp"]);
        assert_eq!(bounded.env_names.len(), ENV_NAMES_TAKEN_MAX);
        assert_eq!(bounded.labels.len(), LABELS_TAKEN_MAX);
        assert!(bounded.entrypoint.is_empty());
        assert_eq!(bounded.working_dir, None);
        assert_eq!(bounded.health_path, None);
        assert_eq!(bounded.cut.len(), 8, "{:#?}", bounded.cut);
        assert!(bounded.cut.iter().all(|c| !c.contains(&long)));
        // Bounding twice cuts nothing more.
        assert_eq!(bounded.clone().bounded(), bounded);
    }

    #[test]
    fn a_config_of_another_platform_is_quoted_and_cut_in_the_error() {
        let os = format!("li\nnux @team {}", "o".repeat(100_000));
        let config = serde_json::json!({"os": os, "architecture": "arm64"}).to_string();
        let e = from_config(
            "r:1",
            "r@sha256:0".into(),
            "sha256:0".into(),
            None,
            &config,
            &[1],
            "arm64",
        )
        .expect_err("another platform");
        let said = e.to_string();
        assert!(said.chars().count() < 3 * VALUE_CHARS_MAX, "{}", said.len());
        assert!(!said.contains('\n'), "{said}");
        assert!(said.contains("li\\nnux @team"), "{said}");
    }

    #[tokio::test]
    async fn a_bounded_buffer_refuses_what_passes_its_bound() {
        use tokio::io::AsyncWriteExt;
        let mut buffer = crate::wrap::Bounded::new(4);
        buffer.write_all(b"abcd").await.expect("within");
        assert!(buffer.write_all(b"e").await.is_err());
        assert!(buffer.over);
        assert_eq!(buffer.bytes, b"abcd");
    }
}
