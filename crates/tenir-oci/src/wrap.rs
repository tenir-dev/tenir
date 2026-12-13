// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The wrap: an owner's image with the pack's runner layer appended, made
//! without a build. Tenir copies the image's blobs and the layer into the
//! charter's registry, writes the image's config and manifest with that one
//! layer added, and pushes them under a tag made from both digests.
//!
//! The same image and layer always give the same bytes, so wrapping twice
//! gives the same digest. Each blob passes through memory once, so whatever
//! runs the wrap needs memory for the image's largest layer.

use oci_client::secrets::RegistryAuth;
use oci_client::{Client, Reference, RegistryOperation};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::inspect::{InspectError, Inspection};
use crate::push::{OpenError, Pusher};
use crate::registry::{self, Access, CredentialSource};

pub(crate) const OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";
pub(crate) const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
pub(crate) const DOCKER_LIST: &str = "application/vnd.docker.distribution.manifest.list.v2+json";
pub(crate) const DOCKER_MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";
pub(crate) const DOCKER_CONFIG: &str = "application/vnd.docker.container.image.v1+json";
pub(crate) const OCI_CONFIG: &str = "application/vnd.oci.image.config.v1+json";
pub(crate) const OCI_GZIP: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
pub(crate) const DOCKER_GZIP: &str = "application/vnd.docker.image.rootfs.diff.tar.gzip";
pub(crate) const ACCEPTED: &[&str] = &[OCI_INDEX, OCI_MANIFEST, DOCKER_LIST, DOCKER_MANIFEST];

/// What to wrap, and where the result goes.
#[derive(Debug, Clone)]
pub struct Wrap<'a> {
    /// The owner's image, such as `ghcr.io/acme/agent:1.4`.
    pub image: &'a str,
    /// The runner layer's artifact: one image per architecture with that
    /// one layer, as the pack pins it or as its copy in the charter's registry.
    pub runner: &'a str,
    /// The charter's registry path, such as `ghcr.io/acme/tenir`.
    pub to: &'a str,
    /// The cluster's node architecture, such as `arm64`.
    pub architecture: &'a str,
    pub credentials: &'a CredentialSource,
    pub endpoints: &'a [Endpoint],
}

/// Where a registry is reached when not at its own name, as containerd's
/// `hosts.toml` says for the nodes: in kind, pods reach `localhost:5001` at
/// `http://kind-registry:5000`. References keep the registry's own name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub registry: String,
    pub host: String,
    pub plain_http: bool,
}

impl std::fmt::Display for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let scheme = if self.plain_http { "http" } else { "https" };
        write!(f, "{}={scheme}://{}", self.registry, self.host)
    }
}

/// As its text, `<registry>=http://<host>`, wherever a plan shows it.
impl Serialize for Endpoint {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl std::str::FromStr for Endpoint {
    type Err = String;

    /// `<registry>=http://<host>` or `<registry>=https://<host>`.
    fn from_str(text: &str) -> Result<Self, String> {
        let wrong =
            || format!("{text:?} is not <registry>=http://<host> or <registry>=https://<host>");
        let (registry, url) = text.split_once('=').ok_or_else(wrong)?;
        let (plain_http, host) = if let Some(host) = url.strip_prefix("http://") {
            (true, host)
        } else if let Some(host) = url.strip_prefix("https://") {
            (false, host)
        } else {
            return Err(wrong());
        };
        let host = host.trim_end_matches('/');
        if registry.is_empty() || host.is_empty() || host.contains('/') {
            return Err(wrong());
        }
        Ok(Self {
            registry: registry.to_owned(),
            host: host.to_owned(),
            plain_http,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Wrapped {
    /// The owner's image for the architecture, pinned by digest.
    pub original: String,
    /// The digest of the runner layer that was appended.
    pub layer: String,
    /// The wrapped image, as `<registry path>/<name>:<tag>@<digest>`.
    pub wrapped: String,
    pub digest: String,
    /// How many blobs were copied into the charter's registry; the others
    /// were there already.
    pub copied: usize,
    /// The owner's image, as inspection reads it: its command, the names of
    /// its environment, its labels.
    pub inspection: Inspection,
}

#[derive(Debug, thiserror::Error)]
pub enum WrapError {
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
    #[error("{reference}: {reason}")]
    Malformed { reference: String, reason: String },
    #[error("{reference} should hold the runner as its one layer, but it has {layers} layers")]
    NotOneLayer { reference: String, layers: usize },
    #[error("{reference} already ends with the runner layer {layer}")]
    AlreadyWrapped { reference: String, layer: String },
    #[error("{reference}: the registry refused the push: {access:?}")]
    Unwritable { reference: String, access: Access },
    #[error(transparent)]
    Inspect(#[from] InspectError),
}

/// One platform's image, as its registry holds it.
#[derive(Debug, Clone)]
pub(crate) struct Image {
    /// The reference as given.
    pub given: String,
    /// Pinned to the platform's manifest, under the registry's own name.
    pub name: Reference,
    /// The same, at the registry's endpoint.
    pub reference: Reference,
    pub digest: String,
    /// The index it was taken from, when the reference named one.
    pub index_digest: Option<String>,
    pub manifest: Value,
    pub config: Value,
}

impl Image {
    pub(crate) fn pinned(&self) -> String {
        format!(
            "{}/{}@{}",
            self.name.resolve_registry(),
            self.name.repository(),
            self.digest
        )
    }

    pub(crate) fn layers(&self) -> &[Value] {
        self.manifest
            .get("layers")
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice)
    }

    pub(crate) fn layer_digests(&self) -> Vec<&str> {
        self.layers()
            .iter()
            .filter_map(|l| l.get("digest").and_then(Value::as_str))
            .collect()
    }

    /// A Docker image rather than an OCI one, by its manifest's media type,
    /// else by its config's.
    pub(crate) fn docker(&self) -> bool {
        match self.manifest.get("mediaType").and_then(Value::as_str) {
            Some(media_type) => media_type == DOCKER_MANIFEST,
            None => {
                self.manifest
                    .pointer("/config/mediaType")
                    .and_then(Value::as_str)
                    == Some(DOCKER_CONFIG)
            }
        }
    }
}

/// The runner layer, as its artifact describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Layer {
    pub digest: String,
    pub size: u64,
    pub media_type: String,
    /// The digest of the layer uncompressed, which the image's config lists.
    pub diff_id: String,
}

pub(crate) fn parse(reference: &str) -> Result<Reference, WrapError> {
    reference
        .parse()
        .map_err(|e: oci_client::ParseError| WrapError::Reference {
            reference: reference.to_owned(),
            reason: e.to_string(),
        })
}

fn malformed(reference: &str, reason: impl Into<String>) -> WrapError {
    WrapError::Malformed {
        reference: reference.to_owned(),
        reason: reason.into(),
    }
}

fn document(reference: &str, bytes: &[u8], what: &str) -> Result<Value, WrapError> {
    serde_json::from_slice(bytes)
        .map_err(|e| malformed(reference, format!("{what} is not JSON: {e}")))
}

/// A client for `name`'s registry with the caller's credentials for it, and
/// `name` at the registry's endpoint.
pub(crate) fn client(
    name: &Reference,
    credentials: &CredentialSource,
    endpoints: &[Endpoint],
) -> Result<(Client, RegistryAuth, Reference), WrapError> {
    let auth = registry::sign_in(credentials, name.resolve_registry()).map_err(|reason| {
        WrapError::SignIn {
            reference: name.to_string(),
            reason,
        }
    })?;
    let Some((client, at)) = at_endpoint(name, endpoints) else {
        return Ok((
            registry::client_for(name.resolve_registry()),
            auth,
            name.clone(),
        ));
    };
    Ok((client, auth, parse(&at)?))
}

/// As [`client`], for uploads, whose requests may take as long as they need.
pub(crate) fn upload_client(
    name: &Reference,
    credentials: &CredentialSource,
    endpoints: &[Endpoint],
) -> Result<(Client, RegistryAuth, Reference), WrapError> {
    let (_, auth, at) = client(name, credentials, endpoints)?;
    let host = at.resolve_registry();
    let plain_http = endpoints
        .iter()
        .find(|e| e.registry == name.registry())
        .map_or_else(|| registry::on_this_machine(host), |e| e.plain_http);
    Ok((registry::upload_client(host, plain_http), auth, at))
}

/// Where `name` is read when `endpoints` names its registry: a client for
/// the endpoint's host, and `name` at that host. `None` when the registry
/// is reached at its own name.
pub(crate) fn at_endpoint(name: &Reference, endpoints: &[Endpoint]) -> Option<(Client, String)> {
    let endpoint = endpoints.iter().find(|e| e.registry == name.registry())?;
    let mut at = format!("{}/{}", endpoint.host, name.repository());
    if let Some(tag) = name.tag() {
        at.push(':');
        at.push_str(tag);
    }
    if let Some(digest) = name.digest() {
        at.push('@');
        at.push_str(digest);
    }
    Some((
        registry::client_with(&endpoint.host, endpoint.plain_http),
        at,
    ))
}

/// Reads `given` for linux on `architecture`, and gives the client that
/// read it, which may then pull its blobs. With no architecture, `given`
/// must name one image, whose own architecture is taken.
pub(crate) async fn open(
    given: &str,
    architecture: &str,
    credentials: &CredentialSource,
    endpoints: &[Endpoint],
) -> Result<(Client, Image), WrapError> {
    open_within(given, architecture, credentials, endpoints, usize::MAX).await
}

/// [`open`], with the image's config read up to `config_max` bytes and
/// refused past it.
pub(crate) async fn open_within(
    given: &str,
    architecture: &str,
    credentials: &CredentialSource,
    endpoints: &[Endpoint],
    config_max: usize,
) -> Result<(Client, Image), WrapError> {
    let name = parse(given)?;
    let (client, auth, at) = client(&name, credentials, endpoints)?;
    let image = read(&client, &auth, given, &name, &at, architecture, config_max).await?;
    Ok((client, image))
}

/// A buffer that takes at most `max` bytes, then refuses what is written.
pub(crate) struct Bounded {
    pub bytes: Vec<u8>,
    max: usize,
    /// Whether more than `max` bytes came.
    pub over: bool,
}

impl Bounded {
    pub fn new(max: usize) -> Self {
        Self {
            bytes: Vec::new(),
            max,
            over: false,
        }
    }
}

impl tokio::io::AsyncWrite for Bounded {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        if self.bytes.len().saturating_add(buf.len()) > self.max {
            self.over = true;
            return std::task::Poll::Ready(Err(std::io::Error::other(
                "more bytes than Tenir reads",
            )));
        }
        self.bytes.extend_from_slice(buf);
        std::task::Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// Reads `given` for linux on `architecture`: from an index, the entry for
/// that platform.
async fn read(
    client: &Client,
    auth: &RegistryAuth,
    given: &str,
    name: &Reference,
    parsed: &Reference,
    architecture: &str,
    config_max: usize,
) -> Result<Image, WrapError> {
    let unreadable = |error: oci_client::errors::OciDistributionError| WrapError::Unreadable {
        reference: given.to_owned(),
        access: registry::access(&error),
    };
    let (bytes, digest) = client
        .pull_manifest_raw(parsed, auth, ACCEPTED)
        .await
        .map_err(unreadable)?;
    let manifest = document(given, &bytes, "its manifest")?;
    let (reference, index_digest, digest, manifest) =
        match manifest.get("manifests").and_then(Value::as_array) {
            Some(entries) => {
                let chosen = platform(given, entries, architecture)?;
                let reference = parsed.clone_with_digest(chosen);
                let (bytes, platform_digest) = client
                    .pull_manifest_raw(&reference, auth, ACCEPTED)
                    .await
                    .map_err(unreadable)?;
                let manifest = document(given, &bytes, "its manifest")?;
                (reference, Some(digest), platform_digest, manifest)
            }
            None => (
                parsed.clone_with_digest(digest.clone()),
                None,
                digest,
                manifest,
            ),
        };
    let config_digest = manifest
        .pointer("/config/digest")
        .and_then(Value::as_str)
        .ok_or_else(|| malformed(given, "its manifest names no config"))?;
    let too_big = || {
        malformed(
            given,
            format!("its config is larger than the {config_max} bytes Tenir reads of it"),
        )
    };
    if manifest
        .pointer("/config/size")
        .and_then(Value::as_u64)
        .is_some_and(|size| usize::try_from(size).map_or(true, |size| size > config_max))
    {
        return Err(too_big());
    }
    let mut config = Bounded::new(config_max);
    if let Err(e) = client
        .pull_blob(&reference, config_digest, &mut config)
        .await
    {
        return Err(if config.over {
            too_big()
        } else {
            unreadable(e)
        });
    }
    let config = document(given, &config.bytes, "its config")?;
    let os = config.get("os").and_then(Value::as_str).unwrap_or_default();
    let arch = config
        .get("architecture")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if os != "linux" || (arch != architecture && !architecture.is_empty()) {
        return Err(WrapError::NoPlatform {
            reference: given.to_owned(),
            wanted: architecture.to_owned(),
            found: vec![format!("{os}/{arch}")],
        });
    }
    Ok(Image {
        given: given.to_owned(),
        name: name.clone_with_digest(digest.clone()),
        reference,
        digest,
        index_digest,
        manifest,
        config,
    })
}

impl Image {
    /// What inspection reads of this image.
    pub(crate) fn inspection(&self, architecture: &str) -> Result<Inspection, InspectError> {
        let sizes: Vec<u64> = self
            .layers()
            .iter()
            .filter_map(|l| l.get("size").and_then(Value::as_u64))
            .collect();
        crate::inspect::from_config(
            &self.given,
            self.pinned(),
            self.digest.clone(),
            self.index_digest.clone(),
            &self.config.to_string(),
            &sizes,
            architecture,
        )
    }
}

fn platform(given: &str, entries: &[Value], architecture: &str) -> Result<String, WrapError> {
    let mut found = Vec::new();
    for entry in entries {
        let os = entry.pointer("/platform/os").and_then(Value::as_str);
        let arch = entry
            .pointer("/platform/architecture")
            .and_then(Value::as_str);
        let (Some(os), Some(arch)) = (os, arch) else {
            continue;
        };
        if os == "unknown" || arch == "unknown" {
            continue;
        }
        if os == "linux"
            && arch == architecture
            && let Some(digest) = entry.get("digest").and_then(Value::as_str)
        {
            return Ok(digest.to_owned());
        }
        found.push(format!("{os}/{arch}"));
    }
    Err(WrapError::NoPlatform {
        reference: given.to_owned(),
        wanted: architecture.to_owned(),
        found,
    })
}

/// The runner layer from its artifact, which holds exactly that one layer.
pub(crate) fn runner_layer(runner: &Image) -> Result<Layer, WrapError> {
    let layers = runner.layers();
    let [layer] = layers else {
        return Err(WrapError::NotOneLayer {
            reference: runner.given.clone(),
            layers: layers.len(),
        });
    };
    let field = |name: &str| layer.get(name).and_then(Value::as_str).map(str::to_owned);
    let digest =
        field("digest").ok_or_else(|| malformed(&runner.given, "its layer has no digest"))?;
    let media_type = field("mediaType")
        .ok_or_else(|| malformed(&runner.given, "its layer has no media type"))?;
    let size = layer
        .get("size")
        .and_then(Value::as_u64)
        .ok_or_else(|| malformed(&runner.given, "its layer has no size"))?;
    let diff_id = match runner
        .config
        .pointer("/rootfs/diff_ids")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    {
        Some([diff_id]) => diff_id.as_str().map(str::to_owned),
        _ => None,
    }
    .ok_or_else(|| {
        malformed(
            &runner.given,
            "its config does not give the one layer's uncompressed digest",
        )
    })?;
    Ok(Layer {
        digest,
        size,
        media_type,
        diff_id,
    })
}

/// The history entry the wrap adds, when the image keeps a history. It has
/// no time, so that wrapping twice gives the same bytes.
pub(crate) fn history_entry(layer: &Layer) -> Value {
    json!({
        "created_by": format!("tenir wrap: the task runner, layer {}", layer.digest),
        "comment": "tenir",
    })
}

/// The original's config with the runner layer added.
pub(crate) fn wrapped_config(original: &Image, layer: &Layer) -> Result<Value, WrapError> {
    let mut config = original.config.clone();
    config
        .pointer_mut("/rootfs/diff_ids")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| malformed(&original.given, "its config lists no layers"))?
        .push(Value::String(layer.diff_id.clone()));
    if let Some(history) = config.get_mut("history").and_then(Value::as_array_mut) {
        history.push(history_entry(layer));
    }
    Ok(config)
}

/// The layer's media type in the original's family: Docker images take
/// only Docker's names for gzip layers.
fn layer_media_type(original: &Image, layer: &Layer) -> Result<String, WrapError> {
    if !original.docker() {
        return Ok(match layer.media_type.as_str() {
            DOCKER_GZIP => OCI_GZIP.to_owned(),
            other => other.to_owned(),
        });
    }
    match layer.media_type.as_str() {
        OCI_GZIP | DOCKER_GZIP => Ok(DOCKER_GZIP.to_owned()),
        other => Err(malformed(
            &original.given,
            format!("a Docker image takes only gzip layers, and the runner layer is {other}"),
        )),
    }
}

/// The wrapped image's documents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Documents {
    pub config: Vec<u8>,
    pub config_digest: String,
    pub manifest: Vec<u8>,
    pub manifest_digest: String,
    pub media_type: String,
}

pub(crate) fn documents(original: &Image, layer: &Layer) -> Result<Documents, WrapError> {
    let config = serde_json::to_vec(&wrapped_config(original, layer)?)
        .map_err(|e| malformed(&original.given, format!("its config: {e}")))?;
    let config_digest = sha256(&config);
    let mut manifest = original.manifest.clone();
    let descriptor = json!({
        "mediaType": layer_media_type(original, layer)?,
        "digest": layer.digest,
        "size": layer.size,
    });
    manifest
        .get_mut("layers")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| malformed(&original.given, "its manifest lists no layers"))?
        .push(descriptor);
    let config_descriptor = manifest
        .get_mut("config")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| malformed(&original.given, "its manifest names no config"))?;
    config_descriptor.insert("digest".to_owned(), Value::String(config_digest.clone()));
    config_descriptor.insert("size".to_owned(), Value::from(config.len()));
    let media_type = manifest
        .get("mediaType")
        .and_then(Value::as_str)
        .map_or_else(
            || {
                if original.docker() {
                    DOCKER_MANIFEST
                } else {
                    OCI_MANIFEST
                }
                .to_owned()
            },
            str::to_owned,
        );
    let manifest = serde_json::to_vec(&manifest)
        .map_err(|e| malformed(&original.given, format!("its manifest: {e}")))?;
    Ok(Documents {
        manifest_digest: sha256(&manifest),
        config,
        config_digest,
        manifest,
        media_type,
    })
}

pub(crate) fn sha256(bytes: &[u8]) -> String {
    let hex: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

/// The first 16 hexadecimal digits of a digest.
fn short(digest: &str) -> &str {
    let hex = digest.split_once(':').map_or(digest, |(_, hex)| hex);
    &hex[..hex.len().min(16)]
}

/// The tag of a wrapped image, from the original's digest and the layer's.
pub fn tag(original: &str, layer: &str) -> String {
    format!("wrap-{}-{}", short(original), short(layer))
}

/// Wraps `wrap.image` and pushes the result to `wrap.to`.
pub async fn wrap(wrap: &Wrap<'_>) -> Result<Wrapped, WrapError> {
    let (image_client, original) = open(
        wrap.image,
        wrap.architecture,
        wrap.credentials,
        wrap.endpoints,
    )
    .await?;
    let (runner_client, runner) = open(
        wrap.runner,
        wrap.architecture,
        wrap.credentials,
        wrap.endpoints,
    )
    .await?;
    let layer = runner_layer(&runner)?;
    if original.layer_digests().last() == Some(&layer.digest.as_str()) {
        return Err(WrapError::AlreadyWrapped {
            reference: wrap.image.to_owned(),
            layer: layer.digest,
        });
    }
    let inspection = original.inspection(wrap.architecture)?;
    let documents = documents(&original, &layer)?;

    let name = original
        .name
        .repository()
        .rsplit('/')
        .next()
        .unwrap_or_default();
    let repository = format!("{}/{name}", wrap.to.trim_end_matches('/'));
    let tag = tag(&original.digest, &layer.digest);
    let target_name = parse(&format!("{repository}:{tag}"))?;
    let (target_client, target_auth, target) =
        client(&target_name, wrap.credentials, wrap.endpoints)?;
    let unwritable = |error: oci_client::errors::OciDistributionError| WrapError::Unwritable {
        reference: format!("{repository}:{tag}"),
        access: registry::access(&error),
    };
    target_client
        .auth(&target, &target_auth, RegistryOperation::Push)
        .await
        .map_err(unwritable)?;
    let pusher = Pusher::open(&target_name, wrap.credentials, wrap.endpoints)
        .await
        .map_err(|error| match error {
            OpenError::Reference(error) => error,
            OpenError::Refused(error) => unwritable(error),
        })?;

    let mut copied = 0;
    let sources = original
        .layer_digests()
        .into_iter()
        .map(|digest| (&image_client, &original, digest))
        .chain([(&runner_client, &runner, layer.digest.as_str())]);
    for (source_client, source, digest) in sources {
        if target_client
            .blob_exists(&target, digest)
            .await
            .map_err(unwritable)?
        {
            continue;
        }
        let mut blob = Vec::new();
        source_client
            .pull_blob(&source.reference, digest, &mut blob)
            .await
            .map_err(|error| WrapError::Unreadable {
                reference: source.given.clone(),
                access: registry::access(&error),
            })?;
        pusher.bytes(digest, blob).await.map_err(unwritable)?;
        copied += 1;
    }
    if !target_client
        .blob_exists(&target, &documents.config_digest)
        .await
        .map_err(unwritable)?
    {
        pusher
            .bytes(&documents.config_digest, documents.config.clone())
            .await
            .map_err(unwritable)?;
    }
    let content_type = http::HeaderValue::from_str(&documents.media_type)
        .map_err(|e| malformed(wrap.image, format!("its media type: {e}")))?;
    target_client
        .push_manifest_raw(&target, documents.manifest.clone(), content_type)
        .await
        .map_err(unwritable)?;

    Ok(Wrapped {
        original: original.pinned(),
        layer: layer.digest,
        wrapped: format!("{repository}:{tag}@{}", documents.manifest_digest),
        digest: documents.manifest_digest,
        copied,
        inspection,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn image(layers: &[&str], history: bool, docker: bool) -> Image {
        let (manifest_type, config_type, layer_type) = if docker {
            (DOCKER_MANIFEST, DOCKER_CONFIG, DOCKER_GZIP)
        } else {
            (
                OCI_MANIFEST,
                "application/vnd.oci.image.config.v1+json",
                OCI_GZIP,
            )
        };
        let mut config = json!({
            "architecture": "arm64",
            "os": "linux",
            "config": { "Entrypoint": ["/agent"] },
            "rootfs": {
                "type": "layers",
                "diff_ids": layers.iter().map(|l| format!("sha256:{l}-uncompressed")).collect::<Vec<_>>(),
            },
        });
        if history {
            config["history"] = json!([{ "created_by": "COPY agent /agent" }]);
        }
        Image {
            given: "registry.test/acme/agent:1".to_owned(),
            name: "registry.test/acme/agent:1".parse().expect("reference"),
            reference: "registry.test/acme/agent:1".parse().expect("reference"),
            digest: format!("sha256:{}", "a".repeat(64)),
            index_digest: None,
            manifest: json!({
                "schemaVersion": 2,
                "mediaType": manifest_type,
                "config": { "mediaType": config_type, "digest": "sha256:config", "size": 10 },
                "layers": layers.iter().map(|l| json!({ "mediaType": layer_type, "digest": format!("sha256:{l}"), "size": 100 })).collect::<Vec<_>>(),
            }),
            config,
        }
    }

    pub(crate) fn layer() -> Layer {
        Layer {
            digest: format!("sha256:{}", "b".repeat(64)),
            size: 2048,
            media_type: OCI_GZIP.to_owned(),
            diff_id: format!("sha256:{}", "c".repeat(64)),
        }
    }

    #[test]
    fn the_same_image_and_layer_give_the_same_bytes() {
        let original = image(&["one", "two"], true, false);
        let first = documents(&original, &layer()).expect("documents");
        let second = documents(&original, &layer()).expect("documents");
        assert_eq!(first, second);
    }

    #[test]
    fn appends_the_layer_and_its_uncompressed_digest() {
        let original = image(&["one"], true, false);
        let documents = documents(&original, &layer()).expect("documents");
        let manifest: Value = serde_json::from_slice(&documents.manifest).expect("manifest");
        let layers = manifest["layers"].as_array().expect("layers");
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[1]["digest"], layer().digest);
        assert_eq!(layers[1]["mediaType"], OCI_GZIP);
        assert_eq!(manifest["config"]["digest"], documents.config_digest);
        assert_eq!(manifest["config"]["size"], documents.config.len());
        let config: Value = serde_json::from_slice(&documents.config).expect("config");
        assert_eq!(config["rootfs"]["diff_ids"][1], layer().diff_id);
        assert_eq!(config["history"].as_array().map(Vec::len), Some(2));
        assert_eq!(config["config"], original.config["config"]);
        assert_eq!(documents.media_type, OCI_MANIFEST);
    }

    #[test]
    fn a_docker_image_takes_the_layer_under_dockers_name() {
        let original = image(&["one"], false, true);
        let documents = documents(&original, &layer()).expect("documents");
        let manifest: Value = serde_json::from_slice(&documents.manifest).expect("manifest");
        assert_eq!(manifest["layers"][1]["mediaType"], DOCKER_GZIP);
        assert_eq!(documents.media_type, DOCKER_MANIFEST);
        let config: Value = serde_json::from_slice(&documents.config).expect("config");
        assert!(config.get("history").is_none());
    }

    #[test]
    fn an_endpoint_is_a_registry_and_where_it_is_reached() {
        let endpoint: Endpoint = "localhost:5001=http://kind-registry:5000/"
            .parse()
            .expect("endpoint");
        assert_eq!(
            endpoint,
            Endpoint {
                registry: "localhost:5001".to_owned(),
                host: "kind-registry:5000".to_owned(),
                plain_http: true,
            }
        );
        assert_eq!(
            endpoint.to_string(),
            "localhost:5001=http://kind-registry:5000"
        );
        let tls: Endpoint = "ghcr.io=https://mirror.example.net"
            .parse()
            .expect("endpoint");
        assert!(!tls.plain_http);
        assert_eq!(tls.to_string(), "ghcr.io=https://mirror.example.net");
        for wrong in [
            "localhost:5001",
            "localhost:5001=kind-registry:5000",
            "=http://x",
            "a=http://x/path",
        ] {
            assert!(wrong.parse::<Endpoint>().is_err(), "{wrong}");
        }
    }

    #[test]
    fn the_tag_is_made_from_both_digests() {
        let digest = format!("sha256:{}", "0123456789abcdef".repeat(4));
        let layer = format!("sha256:{}", "fedcba9876543210".repeat(4));
        assert_eq!(
            tag(&digest, &layer),
            "wrap-0123456789abcdef-fedcba9876543210"
        );
    }
}
