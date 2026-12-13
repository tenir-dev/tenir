// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The registry probe: can the caller, and can anyone, pull from a registry
//! path, and can the caller push to it?
//!
//! The caller's credentials come from a Docker configuration file, read as
//! a file alone: an entry left to a credential helper is refused, and no
//! helper and no keychain is asked. The report says which kind of
//! credential was found and never its value.

use std::path::PathBuf;

use oci_client::client::{ClientConfig, ClientProtocol, Config, ImageLayer};
use oci_client::errors::{OciDistributionError, OciErrorCode};
use oci_client::manifest::{IMAGE_CONFIG_MEDIA_TYPE, IMAGE_LAYER_MEDIA_TYPE};
use oci_client::secrets::RegistryAuth;
use oci_client::{Client, Reference};
use serde::{Deserialize, Serialize};

use crate::auth::{self, AuthFile, Entry};

/// The image the probe pushes and pulls, under the registry path.
pub const PROBE_IMAGE: &str = "tenir-probe:probe";

/// Where to look for the caller's credentials.
#[derive(Debug, Clone)]
pub enum CredentialSource {
    /// `$DOCKER_CONFIG/config.json` or `~/.docker/config.json`, as a file:
    /// its helpers are refused, never asked.
    DockerConfig,
    /// A Docker configuration file at this path, which must be there.
    File(PathBuf),
    /// A Docker configuration file at this path, while it is there.
    FileWhenThere(PathBuf),
    /// A Docker configuration file at this path, while it is there, and
    /// another source while it is not. Looked for on each read, so a file
    /// that comes later counts from then on.
    FileElse {
        path: PathBuf,
        otherwise: Box<CredentialSource>,
    },
    /// A file of credentials given for the registry at `host` alone: a
    /// Docker configuration, or a token file, one line `<user>:<token>`.
    /// Any other registry is read without credentials.
    Registry { path: PathBuf, host: String },
    /// No credentials: probe as anyone.
    None,
}

impl CredentialSource {
    /// The source to read now: a file that gives way to another while it is
    /// missing is one of the two. A file that cannot be looked for is not a
    /// file that is missing.
    fn now(&self) -> &Self {
        match self {
            Self::FileElse { path, otherwise } if matches!(path.try_exists(), Ok(false)) => {
                otherwise.now()
            }
            found => found,
        }
    }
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
    #[error("{0:?} is not a registry path such as registry.example.com/acme/agents")]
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
    client_with(host, on_this_machine(host))
}

/// Whether the registry is on this machine, where it speaks plain HTTP.
pub(crate) fn on_this_machine(host: &str) -> bool {
    host.starts_with("localhost") || host.starts_with("127.0.0.1")
}

/// A fresh client that speaks plain HTTP to `host` when `plain_http`.
pub(crate) fn client_with(host: &str, plain_http: bool) -> Client {
    // A registry that never answers ends in an error.
    client_within(host, plain_http, Some(std::time::Duration::from_secs(60)))
}

/// A client whose requests may take as long as they need: the time limit on
/// an answer also counts the sending of a request's body, which may be a
/// whole blob.
pub(crate) fn upload_client(host: &str, plain_http: bool) -> Client {
    client_within(host, plain_http, None)
}

fn client_within(
    host: &str,
    plain_http: bool,
    read_timeout: Option<std::time::Duration>,
) -> Client {
    // oci-client is built without a crypto provider of its own: it uses the process default, ring.
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    Client::new(ClientConfig {
        protocol: if plain_http {
            ClientProtocol::HttpsExcept(vec![host.to_owned()])
        } else {
            ClientProtocol::Https
        },
        connect_timeout: Some(std::time::Duration::from_secs(10)),
        read_timeout,
        // A blob goes in one request: some registries take no pieces.
        use_monolithic_push: true,
        ..ClientConfig::default()
    })
}

/// The Docker configuration file that `docker` reads by default.
fn default_config() -> Option<PathBuf> {
    match std::env::var_os("DOCKER_CONFIG").filter(|d| !d.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir).join("config.json")),
        None => std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|home| PathBuf::from(home).join(".docker").join("config.json")),
    }
}

pub(crate) fn credentials(
    source: &CredentialSource,
    host: &str,
) -> (Credentials, Option<RegistryAuth>) {
    let source = source.now();
    let (path, given) = match source {
        CredentialSource::None => return (Credentials::None, None),
        CredentialSource::DockerConfig => match default_config() {
            Some(path) => (path, false),
            None => return (Credentials::None, None),
        },
        CredentialSource::File(path) | CredentialSource::FileElse { path, .. } => {
            (path.clone(), true)
        }
        CredentialSource::FileWhenThere(path) => (path.clone(), false),
        CredentialSource::Registry { path, host: given } if given == host => (path.clone(), true),
        CredentialSource::Registry { .. } => return (Credentials::None, None),
    };
    // Docker's default file may well be missing; a file given must be there.
    // A file that cannot be looked for is not a file that is missing.
    if !given && matches!(path.try_exists(), Ok(false)) {
        return (Credentials::None, None);
    }
    let unusable = |reason: String| (Credentials::Unusable { reason }, None);
    let file = match auth::read(&path) {
        Ok(file) => file,
        Err(e) => return unusable(e.to_string()),
    };
    if matches!(file, AuthFile::Token { .. })
        && !matches!(source, CredentialSource::Registry { .. })
    {
        return unusable(format!(
            "{} is a token file, which says no registry: give a Docker configuration whose \"auths\" name the registries",
            path.display()
        ));
    }
    // A store that Docker keeps every sign-in in says nothing of this
    // registry, unless the file was given for it.
    if !matches!(source, CredentialSource::Registry { .. }) && !file.names(host) {
        return (Credentials::None, None);
    }
    match file.entry(&path, host) {
        Ok(Some(Entry::Basic { user, password })) => (
            Credentials::UsernameAndPassword,
            Some(RegistryAuth::Basic(user, password)),
        ),
        Ok(Some(Entry::IdentityToken(token))) => (
            Credentials::IdentityToken,
            Some(RegistryAuth::Bearer(token)),
        ),
        Ok(None) => (Credentials::None, None),
        Err(e) => unusable(e.to_string()),
    }
}

/// What to ask the registry at `host` with: the credentials found for it,
/// or none where the source holds none. Credentials that are there and
/// cannot be used are an error, never a request without them.
pub(crate) fn sign_in(source: &CredentialSource, host: &str) -> Result<RegistryAuth, String> {
    match credentials(source, host) {
        (Credentials::Unusable { reason }, _) => Err(format!(
            "the sign-in for {host} cannot be used, so the registry was not asked: {reason}"
        )),
        (_, auth) => Ok(auth.unwrap_or(RegistryAuth::Anonymous)),
    }
}

/// Whether a sign-in was found for the registry of `reference`, and where,
/// for what a registry's refusal says. It shows no credential.
pub fn sign_in_found(source: &CredentialSource, reference: &str) -> Option<String> {
    let reference: Reference = reference.parse().ok()?;
    let host = reference.resolve_registry();
    let source = source.now();
    let place = match source {
        CredentialSource::None => None,
        CredentialSource::DockerConfig => default_config(),
        CredentialSource::File(path)
        | CredentialSource::FileWhenThere(path)
        | CredentialSource::FileElse { path, .. }
        | CredentialSource::Registry { path, .. } => Some(path.clone()),
    };
    let place = place.map_or_else(String::new, |path| format!(" in {}", path.display()));
    Some(match credentials(source, host).0 {
        Credentials::UsernameAndPassword | Credentials::IdentityToken => {
            format!("a sign-in for {host} was found{place} and used")
        }
        Credentials::None => {
            format!("no sign-in for {host} was found{place}, so it was asked without one")
        }
        Credentials::Unusable { reason } => {
            format!("the sign-in for {host} cannot be used: {reason}")
        }
    })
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

/// The most characters of a registry's answer kept in an [`Access`].
const ACCESS_REASON_CHARS_MAX: usize = 1024;

/// What a registry's error says about access.
pub fn access(error: &OciDistributionError) -> Access {
    // A registry's answer can hold a whole page: it is cut before it is
    // carried on.
    let reason: String = error
        .to_string()
        .chars()
        .take(ACCESS_REASON_CHARS_MAX)
        .collect();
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
        // A HEAD, which has no body to say why.
        OciDistributionError::RequestError(e)
            if e.status().is_some_and(|s| matches!(s.as_u16(), 401 | 403)) =>
        {
            Access::Denied { reason }
        }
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

    #[test]
    fn a_registry_s_long_answer_is_cut_before_it_is_carried() {
        let error = OciDistributionError::GenericError(Some("x".repeat(100_000)));
        let Access::Failed { reason } = access(&error) else {
            panic!("a generic error is a failure");
        };
        assert_eq!(reason.chars().count(), ACCESS_REASON_CHARS_MAX);
    }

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
        assert_eq!(auth::server_key("docker.io"), "https://index.docker.io/v1/");
        assert_eq!(auth::server_key("ghcr.io"), "ghcr.io");
    }

    #[test]
    fn a_token_file_given_for_a_registry_answers_for_it_alone() {
        let token = config_file("robot:not-a-real-token");
        let source = CredentialSource::Registry {
            path: token.path().to_owned(),
            host: "registry.example.net".to_owned(),
        };
        let (found, auth) = credentials(&source, "registry.example.net");
        assert_eq!(found, Credentials::UsernameAndPassword);
        assert!(matches!(auth, Some(RegistryAuth::Basic(user, _)) if user == "robot"));
        assert_eq!(credentials(&source, "ghcr.io"), (Credentials::None, None));
    }

    #[test]
    fn a_helper_is_unusable_and_a_token_file_names_no_registry() {
        let file = config_file(r#"{"auths":{"ghcr.io":{}},"credsStore":"desktop"}"#);
        let (found, auth) = credentials(&CredentialSource::File(file.path().to_owned()), "ghcr.io");
        assert!(matches!(found, Credentials::Unusable { .. }), "{found:?}");
        assert!(auth.is_none());
        let token = config_file("robot:not-a-real-token");
        let (found, auth) =
            credentials(&CredentialSource::File(token.path().to_owned()), "ghcr.io");
        assert!(matches!(found, Credentials::Unusable { .. }), "{found:?}");
        assert!(auth.is_none());
        assert!(
            !serde_json::to_string(&found)
                .expect("json")
                .contains("not-a-real-token")
        );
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
