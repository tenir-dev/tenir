// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The registry probe: can the caller, and can anyone, pull from a registry
//! path, and can the caller push to it?
//!
//! The caller's credentials come from their Docker configuration, the way
//! `docker` finds them, helpers included. The report says which kind of
//! credential was found and never its value.

use std::fs::File;
use std::path::PathBuf;

use docker_credential::{CredentialRetrievalError, DockerCredential};
use oci_client::client::{ClientConfig, ClientProtocol, Config, ImageLayer};
use oci_client::errors::{OciDistributionError, OciErrorCode};
use oci_client::manifest::{IMAGE_CONFIG_MEDIA_TYPE, IMAGE_LAYER_MEDIA_TYPE};
use oci_client::secrets::RegistryAuth;
use oci_client::{Client, Reference};
use serde::{Deserialize, Serialize};

/// The image the probe pushes and pulls, under the registry path.
pub const PROBE_IMAGE: &str = "tenir-probe:probe";

/// Where to look for the caller's credentials.
#[derive(Debug, Clone)]
pub enum CredentialSource {
    /// `$DOCKER_CONFIG/config.json` or `~/.docker/config.json`, with its helpers.
    DockerConfig,
    /// A Docker configuration file at this path.
    File(PathBuf),
    /// No credentials: probe as anyone.
    None,
}

#[derive(Debug, Clone)]
pub struct Probe {
    /// The registry path, such as `ghcr.io/acme/agents`.
    pub repository: String,
    /// The image to pull, or `None` for the probe image under the path.
    pub image: Option<String>,
    /// Whether to push the probe image. Only when asked: it writes to the registry.
    pub push: bool,
    pub credentials: CredentialSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeReport {
    pub repository: String,
    /// The image the pulls asked for.
    pub image: String,
    pub credentials: Credentials,
    /// A pull without credentials, as a kind worker pulls.
    pub anonymous_pull: Access,
    /// A pull with the caller's credentials, when they have some.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull: Option<Access>,
    /// A push of the probe image, when asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<Access>,
}

impl ProbeReport {
    /// Whether the registry served an anonymous request: the image came, or
    /// the registry let the request through and said the image is missing.
    pub fn anonymous_pull_allowed(&self) -> bool {
        matches!(
            self.anonymous_pull,
            Access::Allowed { .. } | Access::Missing
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "found")]
pub enum Credentials {
    UsernameAndPassword,
    IdentityToken,
    None,
    /// The configuration names a helper or an entry that could not be used.
    Unusable {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "outcome")]
pub enum Access {
    Allowed {
        digest: String,
    },
    /// The registry answered, without the image.
    Missing,
    Denied {
        reason: String,
    },
    Unreachable {
        reason: String,
    },
    Failed {
        reason: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("{0:?} is not a registry path such as ghcr.io/acme/agents")]
    Repository(String),
    #[error("{reference:?} is not an image reference: {reason}")]
    Reference { reference: String, reason: String },
}

pub async fn probe(probe: &Probe) -> Result<ProbeReport, ProbeError> {
    let repository = probe.repository.trim_end_matches('/');
    let host = repository
        .split_once('/')
        .map(|(host, _)| host)
        .filter(|host| host.contains('.') || host.contains(':') || *host == "localhost")
        .ok_or_else(|| ProbeError::Repository(probe.repository.clone()))?;
    let image = probe
        .image
        .clone()
        .unwrap_or_else(|| format!("{repository}/{PROBE_IMAGE}"));
    let reference = parse(&image)?;
    let client = client_for(host);

    let (credentials, auth) = credentials(&probe.credentials, host);
    let anonymous_pull = pull(&client, &reference, &RegistryAuth::Anonymous).await;
    let pull_with_credentials = match &auth {
        Some(auth) => Some(pull(&client_for(host), &reference, auth).await),
        None => None,
    };
    let (push, anonymous_pull) = if probe.push {
        let target = parse(&format!("{repository}/{PROBE_IMAGE}"))?;
        let pushed = push_probe(
            &client_for(host),
            &target,
            auth.as_ref().unwrap_or(&RegistryAuth::Anonymous),
        )
        .await;
        let after = match (&pushed, &probe.image) {
            (Access::Allowed { .. }, None) => {
                pull(&client_for(host), &target, &RegistryAuth::Anonymous).await
            }
            _ => anonymous_pull,
        };
        (Some(pushed), after)
    } else {
        (None, anonymous_pull)
    };
    Ok(ProbeReport {
        repository: repository.to_owned(),
        image,
        credentials,
        anonymous_pull,
        pull: pull_with_credentials,
        push,
    })
}

fn parse(reference: &str) -> Result<Reference, ProbeError> {
    reference
        .parse()
        .map_err(|e: oci_client::ParseError| ProbeError::Reference {
            reference: reference.to_owned(),
            reason: e.to_string(),
        })
}

/// A fresh client, so that a token one call earned is not reused by the next.
pub(crate) fn client_for(host: &str) -> Client {
    client_with(
        host,
        host.starts_with("localhost") || host.starts_with("127.0.0.1"),
    )
}

/// A fresh client that speaks plain HTTP to `host` when `plain_http`.
pub(crate) fn client_with(host: &str, plain_http: bool) -> Client {
    // oci-client is built without a crypto provider of its own: it uses the process default, ring.
    let _ = rustls::crypto::ring::default_provider().install_default();
    // A registry that never answers ends in an error.
    Client::new(ClientConfig {
        protocol: if plain_http {
            ClientProtocol::HttpsExcept(vec![host.to_owned()])
        } else {
            ClientProtocol::Https
        },
        connect_timeout: Some(std::time::Duration::from_secs(10)),
        read_timeout: Some(std::time::Duration::from_secs(60)),
        ..ClientConfig::default()
    })
}

/// The key Docker files a registry's credentials under.
fn server_key(host: &str) -> &str {
    match host {
        "docker.io" | "index.docker.io" | "registry-1.docker.io" => "https://index.docker.io/v1/",
        other => other,
    }
}

pub(crate) fn credentials(
    source: &CredentialSource,
    host: &str,
) -> (Credentials, Option<RegistryAuth>) {
    let found = match source {
        CredentialSource::None => return (Credentials::None, None),
        CredentialSource::DockerConfig => docker_credential::get_credential(server_key(host)),
        CredentialSource::File(path) => match File::open(path) {
            Ok(file) => docker_credential::get_credential_from_reader(file, server_key(host)),
            Err(_) => Err(CredentialRetrievalError::ConfigReadError),
        },
    };
    match found {
        Ok(DockerCredential::UsernamePassword(user, password)) => (
            Credentials::UsernameAndPassword,
            Some(RegistryAuth::Basic(user, password)),
        ),
        Ok(DockerCredential::IdentityToken(token)) => (
            Credentials::IdentityToken,
            Some(RegistryAuth::Bearer(token)),
        ),
        Err(
            CredentialRetrievalError::NoCredentialConfigured
            | CredentialRetrievalError::ConfigNotFound,
        ) => (Credentials::None, None),
        Err(other) => (
            Credentials::Unusable {
                reason: other.to_string(),
            },
            None,
        ),
    }
}

async fn pull(client: &Client, reference: &Reference, auth: &RegistryAuth) -> Access {
    match client.fetch_manifest_digest(reference, auth).await {
        Ok(digest) => Access::Allowed { digest },
        Err(error) => access(&error),
    }
}

async fn push_probe(client: &Client, reference: &Reference, auth: &RegistryAuth) -> Access {
    let layer = ImageLayer::new(empty_layer(), IMAGE_LAYER_MEDIA_TYPE.to_owned(), None);
    let config = Config::new(
        br#"{"architecture":"amd64","os":"linux","rootfs":{"type":"layers","diff_ids":[]}}"#
            .to_vec(),
        IMAGE_CONFIG_MEDIA_TYPE.to_owned(),
        None,
    );
    match client.push(reference, &[layer], config, auth, None).await {
        Ok(response) => Access::Allowed {
            digest: response
                .manifest_url
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_owned(),
        },
        Err(error) => access(&error),
    }
}

/// An empty tar archive: two zero blocks.
fn empty_layer() -> Vec<u8> {
    vec![0; 1024]
}

/// What a registry's error says about access.
pub fn access(error: &OciDistributionError) -> Access {
    let reason = error.to_string();
    match error {
        OciDistributionError::ImageManifestNotFoundError(_) => Access::Missing,
        OciDistributionError::UnauthorizedError { .. }
        | OciDistributionError::AuthenticationFailure(_) => Access::Denied { reason },
        OciDistributionError::RegistryError { envelope, .. } => {
            let codes: Vec<&OciErrorCode> = envelope.errors.iter().map(|e| &e.code).collect();
            if codes
                .iter()
                .any(|c| matches!(c, OciErrorCode::Unauthorized | OciErrorCode::Denied))
            {
                Access::Denied { reason }
            } else if codes.iter().any(|c| {
                matches!(
                    c,
                    OciErrorCode::ManifestUnknown
                        | OciErrorCode::NameUnknown
                        | OciErrorCode::NotFound
                )
            }) {
                Access::Missing
            } else {
                Access::Failed { reason }
            }
        }
        OciDistributionError::ServerError { code: 404, .. } => Access::Missing,
        OciDistributionError::ServerError {
            code: 401 | 403, ..
        } => Access::Denied { reason },
        OciDistributionError::RequestError(e) if e.is_connect() || e.is_timeout() => {
            Access::Unreachable { reason }
        }
        _ => Access::Failed { reason },
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn config_file(contents: &str) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().expect("temp file");
        file.write_all(contents.as_bytes()).expect("write");
        file
    }

    #[test]
    fn finds_basic_credentials_without_showing_them() {
        // "probe:not-a-real-password" in base64.
        let file = config_file(
            r#"{"auths":{"registry.example.net":{"auth":"cHJvYmU6bm90LWEtcmVhbC1wYXNzd29yZA=="}}}"#,
        );
        let (found, auth) = credentials(
            &CredentialSource::File(file.path().to_owned()),
            "registry.example.net",
        );
        assert_eq!(found, Credentials::UsernameAndPassword);
        assert!(matches!(auth, Some(RegistryAuth::Basic(user, _)) if user == "probe"));
        let shown = serde_json::to_string(&found).expect("json");
        assert!(!shown.contains("not-a-real-password"), "{shown}");
    }

    #[test]
    fn no_entry_means_no_credentials() {
        let file = config_file(r#"{"auths":{"other.example.net":{"auth":"cHJvYmU6eA=="}}}"#);
        let (found, auth) = credentials(
            &CredentialSource::File(file.path().to_owned()),
            "registry.example.net",
        );
        assert_eq!(found, Credentials::None);
        assert!(auth.is_none());
        assert_eq!(
            credentials(&CredentialSource::None, "ghcr.io").0,
            Credentials::None
        );
    }

    #[test]
    fn docker_hub_is_filed_under_its_index() {
        assert_eq!(server_key("docker.io"), "https://index.docker.io/v1/");
        assert_eq!(server_key("ghcr.io"), "ghcr.io");
    }

    #[test]
    fn errors_say_what_access_was_given() {
        assert_eq!(
            access(&OciDistributionError::ImageManifestNotFoundError(
                "x".to_owned()
            )),
            Access::Missing
        );
        assert!(matches!(
            access(&OciDistributionError::UnauthorizedError {
                url: "https://ghcr.io/v2/".to_owned()
            }),
            Access::Denied { .. }
        ));
        assert!(matches!(
            access(&OciDistributionError::ServerError {
                code: 403,
                url: String::new(),
                message: "denied".to_owned()
            }),
            Access::Denied { .. }
        ));
        assert_eq!(
            access(&OciDistributionError::ServerError {
                code: 404,
                url: String::new(),
                message: String::new()
            }),
            Access::Missing
        );
    }

    #[tokio::test]
    async fn a_path_without_a_registry_is_refused() {
        let error = probe(&Probe {
            repository: "agents".to_owned(),
            image: None,
            push: false,
            credentials: CredentialSource::None,
        })
        .await
        .expect_err("no registry host");
        assert!(matches!(error, ProbeError::Repository(_)));
    }
}
