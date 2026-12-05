// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The copy: an image pinned by digest goes from its registry into another
//! under the same digest. For an index, every manifest it lists goes too,
//! each with its config and layers, so that the index keeps its digest: the
//! blobs first, then each manifest, then the index, all by digest. The
//! digest of each manifest is checked as it is read, and each blob's as it
//! streams.
//!
//! An image that is there already is left alone, and a blob that is there
//! already is not copied again, so a second copy copies nothing. A tag
//! asked for, such as the release's own for Tenir's image, goes beside the
//! digest, even when the image was there already: a repository that holds
//! images by digest alone has no tags, and a registry answers that it does
//! not know such a repository when its tags are listed. Blobs
//! stream from one registry to the other a few at once, each in one request
//! as [`crate::push`] says: memory holds a few pieces, not the image. A read that the source registry
//! throttles, as public registries do to anonymous clients, is made again
//! after a wait.
//!
//! The image may come from an OCI image layout on disk instead of a
//! registry, as where no registry that holds it can be read: the same
//! digests are pushed, and every manifest and blob read from the files is
//! checked against its digest; a blob that is not its digest is never
//! committed.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::{Stream, StreamExt, TryStreamExt};
use oci_client::errors::{DigestError, OciDistributionError, OciErrorCode};
use oci_client::secrets::RegistryAuth;
use oci_client::{Client, Reference, RegistryOperation};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncReadExt as _;

use crate::layout;
use crate::push::{self, OpenError, PushError, Pusher};
use crate::registry::{self, Access, CredentialSource};
use crate::wrap::{self, Endpoint};

/// How much of a blob is read from a file or a registry at a time.
pub const CHUNK: usize = 4 * 1024 * 1024;

/// Blobs copied at once, unless the caller says otherwise.
pub const JOBS: usize = 4;

/// How many times a read that the registry throttles is made, and the wait
/// before the second; each wait after it is twice the one before.
const TRIES: u32 = 5;
const FIRST_WAIT: Duration = Duration::from_secs(1);

/// Whether the registry said that it is answering too many requests, as
/// ECR Public and Docker Hub do to anonymous clients.
fn throttled(error: &OciDistributionError) -> bool {
    match error {
        OciDistributionError::ServerError { code: 429, .. } => true,
        OciDistributionError::RegistryError { envelope, .. } => envelope.errors.iter().any(|e| {
            matches!(e.code, OciErrorCode::Toomanyrequests)
                || e.message.to_ascii_lowercase().contains("rate exceeded")
        }),
        _ => false,
    }
}

/// `call`, made again after a wait while the registry throttles it.
async fn patiently<T, F, R>(mut call: F) -> Result<T, OciDistributionError>
where
    F: FnMut() -> R,
    R: Future<Output = Result<T, OciDistributionError>>,
{
    let mut wait = FIRST_WAIT;
    let mut tries = 1;
    loop {
        match call().await {
            Err(error) if throttled(&error) && tries < TRIES => {
                tokio::time::sleep(wait).await;
                wait *= 2;
                tries += 1;
            }
            done => return done,
        }
    }
}

/// What to copy, and where.
#[derive(Debug, Clone)]
pub struct ImageCopy<'a> {
    /// The image, pinned by digest: `ghcr.io/acme/agent:1.4@sha256:…`.
    pub image: &'a str,
    /// The repository it goes to, such as `localhost:5001/acme/agent`.
    pub to: &'a str,
    /// A tag it also goes under in `to`, such as `0.6.2`, so that the
    /// repository lists it; by its digest alone when `None`.
    pub tag: Option<&'a str>,
    pub credentials: &'a CredentialSource,
    pub endpoints: &'a [Endpoint],
    /// Blobs copied at once; 0 counts as 1.
    pub jobs: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Copied {
    pub from: String,
    /// `<to>@<digest>`.
    pub to: String,
    pub digest: String,
    /// The image was there already under its digest: no blob or manifest
    /// was copied. The tag asked for may still have been written, as
    /// `tagged` says.
    pub already_there: bool,
    /// Manifests written: an index's entries, then the index; or the one
    /// manifest.
    pub manifests: usize,
    /// The blobs the manifests name, each counted once.
    pub blobs: usize,
    /// How many of them were copied; the others were there already.
    pub copied: usize,
    pub bytes_copied: u64,
    /// The tag the image was put under in `to`, when one was asked for and
    /// it did not name this digest already.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tagged: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum CopyError {
    #[error("{reference:?} is not an image reference: {reason}")]
    Reference { reference: String, reason: String },
    #[error("{reference} is not pinned by a digest; the copy copies an image by its digest")]
    NotPinned { reference: String },
    #[error("{reference}: the registry did not give it: {access:?}")]
    Unreadable { reference: String, access: Access },
    /// The credentials for the registry are there and cannot be used.
    #[error("{reference}: {reason}")]
    SignIn { reference: String, reason: String },
    #[error("{reference}: the registry refused the copy: {access:?}")]
    Unwritable { reference: String, access: Access },
    #[error("{reference}: the registry gave a manifest whose digest is {found}, not {wanted}")]
    Digest {
        reference: String,
        wanted: String,
        found: String,
    },
    #[error(
        "{reference}: its index lists another index, {entry}; Tenir copies an index of images, not an index of indexes"
    )]
    Nested { reference: String, entry: String },
    #[error("{reference}: {reason}")]
    Malformed { reference: String, reason: String },
}

fn parse(reference: &str) -> Result<Reference, CopyError> {
    reference
        .parse()
        .map_err(|e: oci_client::ParseError| CopyError::Reference {
            reference: reference.to_owned(),
            reason: e.to_string(),
        })
}

fn malformed(reference: &str, reason: impl Into<String>) -> CopyError {
    CopyError::Malformed {
        reference: reference.to_owned(),
        reason: reason.into(),
    }
}

/// A client for `name`'s registry with the caller's credentials for it, and
/// `name` where the registry is reached.
fn open(
    name: &Reference,
    credentials: &CredentialSource,
    endpoints: &[Endpoint],
) -> Result<(Client, RegistryAuth, Reference), CopyError> {
    let auth = registry::sign_in(credentials, name.resolve_registry()).map_err(|reason| {
        CopyError::SignIn {
            reference: name.to_string(),
            reason,
        }
    })?;
    match wrap::at_endpoint(name, endpoints) {
        Some((client, at)) => Ok((client, auth, parse(&at)?)),
        None => Ok((
            registry::client_for(name.resolve_registry()),
            auth,
            name.clone(),
        )),
    }
}

/// `image` pinned to the digest of the manifest its registry gives for it
/// now, keeping its tag: `ghcr.io/acme/agent:1.4@sha256:…`. An image that
/// names a digest already is given back as it is.
pub async fn pin(
    image: &str,
    credentials: &CredentialSource,
    endpoints: &[Endpoint],
) -> Result<String, CopyError> {
    let name = parse(image)?;
    if name.digest().is_some() {
        return Ok(image.to_owned());
    }
    let (client, auth, at) = open(&name, credentials, endpoints)?;
    let (bytes, _) = patiently(|| client.pull_manifest_raw(&at, &auth, wrap::ACCEPTED))
        .await
        .map_err(|error| CopyError::Unreadable {
            reference: image.to_owned(),
            access: registry::access(&error),
        })?;
    Ok(format!("{image}@{}", wrap::sha256(&bytes)))
}

/// Whether `image`'s registry holds it under the digest it is pinned by, as
/// a reader with `credentials` is answered: [`Access::Allowed`] when it
/// does, [`Access::Missing`] when the registry answered without it, and
/// otherwise why nobody can tell. An image named by its tag alone is a
/// failure: only a digest says that the registry holds that image.
pub async fn held(image: &str, credentials: &CredentialSource, endpoints: &[Endpoint]) -> Access {
    let name = match parse(image) {
        Ok(name) => name,
        Err(error) => {
            return Access::Failed {
                reason: error.to_string(),
            };
        }
    };
    let Some(digest) = name.digest().map(str::to_owned) else {
        return Access::Failed {
            reason: CopyError::NotPinned {
                reference: image.to_owned(),
            }
            .to_string(),
        };
    };
    let (client, auth, at) = match open(&name, credentials, endpoints) {
        Ok(opened) => opened,
        Err(error) => {
            return Access::Denied {
                reason: error.to_string(),
            };
        }
    };
    match patiently(|| client.fetch_manifest_digest(&at, &auth)).await {
        Ok(found) if found == digest => Access::Allowed { digest: found },
        Ok(found) => Access::Failed {
            reason: format!("{image}: the registry gave {found} for it"),
        },
        Err(error) => registry::access(&error),
    }
}

/// A manifest read by its digest.
struct Manifest {
    digest: String,
    bytes: bytes::Bytes,
    document: Value,
}

impl Manifest {
    fn is_index(&self) -> bool {
        self.document.get("manifests").is_some()
    }

    /// The media type it is pushed under: its own, else the descriptor's
    /// that listed it, else OCI's.
    fn media_type(&self, listed_as: Option<&str>) -> String {
        self.document
            .get("mediaType")
            .and_then(Value::as_str)
            .or(listed_as)
            .unwrap_or(if self.is_index() {
                wrap::OCI_INDEX
            } else {
                wrap::OCI_MANIFEST
            })
            .to_owned()
    }

    /// The config and the layers, as digest and size.
    fn blobs(&self, image: &str) -> Result<Vec<(String, u64)>, CopyError> {
        let descriptors = self.document.get("config").into_iter().chain(
            self.document
                .get("layers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten(),
        );
        descriptors
            .map(|descriptor| {
                let digest = descriptor.get("digest").and_then(Value::as_str);
                let size = descriptor.get("size").and_then(Value::as_u64);
                match (digest, size) {
                    (Some(digest), Some(size)) => Ok((digest.to_owned(), size)),
                    _ => Err(malformed(
                        image,
                        format!(
                            "manifest {} names a blob without a digest and a size",
                            self.digest
                        ),
                    )),
                }
            })
            .collect()
    }
}

/// Where the image is read from.
enum Source {
    Registry {
        client: Client,
        auth: RegistryAuth,
        at: Reference,
    },
    /// An OCI image layout: the folder of its `index.json`.
    Layout(PathBuf),
}

/// Reads the manifest `digest` from `source`, and checks that its bytes are
/// that digest.
async fn read_source(source: &Source, digest: &str, image: &str) -> Result<Manifest, CopyError> {
    let dir = match source {
        Source::Registry { client, auth, at } => {
            return read(client, auth, at, digest, image).await;
        }
        Source::Layout(dir) => dir,
    };
    let path = layout::blob_path(dir, digest)
        .ok_or_else(|| malformed(image, format!("{digest} is not a SHA-256 digest")))?;
    let bytes = tokio::fs::read(&path).await.map_err(|e| {
        malformed(
            image,
            format!("the layout {} has no manifest {digest}: {e}", dir.display()),
        )
    })?;
    checked(bytes::Bytes::from(bytes), digest, image)
}

/// `bytes` as the manifest `digest`, once they are found to be it.
fn checked(bytes: bytes::Bytes, digest: &str, image: &str) -> Result<Manifest, CopyError> {
    let found = wrap::sha256(&bytes);
    if found != digest {
        return Err(CopyError::Digest {
            reference: image.to_owned(),
            wanted: digest.to_owned(),
            found,
        });
    }
    let document = serde_json::from_slice(&bytes)
        .map_err(|e| malformed(image, format!("manifest {digest} is not JSON: {e}")))?;
    Ok(Manifest {
        digest: digest.to_owned(),
        bytes,
        document,
    })
}

/// Reads the manifest `digest` of `at`, and checks that its bytes are that
/// digest.
async fn read(
    client: &Client,
    auth: &RegistryAuth,
    at: &Reference,
    digest: &str,
    image: &str,
) -> Result<Manifest, CopyError> {
    let at = at.clone_with_digest(digest.to_owned());
    let (bytes, _) = patiently(|| client.pull_manifest_raw(&at, auth, wrap::ACCEPTED))
        .await
        .map_err(|error| match error {
            // oci-client checks a manifest read by digest too.
            OciDistributionError::DigestError(DigestError::VerificationError {
                expected,
                actual,
            }) => CopyError::Digest {
                reference: image.to_owned(),
                wanted: expected,
                found: actual,
            },
            error => CopyError::Unreadable {
                reference: image.to_owned(),
                access: registry::access(&error),
            },
        })?;
    checked(bytes, digest, image)
}

/// Copies `copy.image`, which must name a digest, to `copy.to`.
pub async fn copy(copy: &ImageCopy<'_>) -> Result<Copied, CopyError> {
    copy_from(copy, None).await
}

/// Copies `copy.image`, which must name a digest, to `copy.to`, reading it
/// from the OCI image layout `layout`, the folder of its `index.json`,
/// instead of its registry: no registry but `copy.to`'s is reached.
pub async fn copy_from_layout(copy: &ImageCopy<'_>, layout: &Path) -> Result<Copied, CopyError> {
    copy_from(copy, Some(layout)).await
}

async fn copy_from(copy: &ImageCopy<'_>, layout: Option<&Path>) -> Result<Copied, CopyError> {
    let image = copy.image;
    let name = parse(image)?;
    let digest = name
        .digest()
        .map(str::to_owned)
        .ok_or_else(|| CopyError::NotPinned {
            reference: image.to_owned(),
        })?;
    let target_text = format!("{}@{digest}", copy.to.trim_end_matches('/'));
    let target_name = parse(&target_text)?;
    let source = match layout {
        Some(dir) => Source::Layout(dir.to_path_buf()),
        None => {
            let (client, auth, at) = open(&name, copy.credentials, copy.endpoints)?;
            Source::Registry { client, auth, at }
        }
    };
    let (target_client, target_auth, target) =
        open(&target_name, copy.credentials, copy.endpoints)?;
    let unwritable = |error: OciDistributionError| CopyError::Unwritable {
        reference: target_text.clone(),
        access: registry::access(&error),
    };
    let mut copied = Copied {
        from: image.to_owned(),
        to: target_text.clone(),
        digest: digest.clone(),
        already_there: false,
        manifests: 0,
        blobs: 0,
        copied: 0,
        bytes_copied: 0,
        tagged: None,
    };
    target_client
        .auth(&target, &target_auth, RegistryOperation::Push)
        .await
        .map_err(unwritable)?;
    if target_client
        .fetch_manifest_digest(&target, &target_auth)
        .await
        .is_ok_and(|found| found == digest)
    {
        copied.already_there = true;
        if let Some(tag) = copy.tag
            && !tag_names(&target_client, &target_auth, &target, tag, &digest).await
        {
            // The manifest is read from where it is already, and checked.
            let there = read(&target_client, &target_auth, &target, &digest, &target_text).await?;
            push_manifest(&target_client, &at_tag(&target, tag), &there, None, image)
                .await
                .map_err(unwritable)?;
            copied.tagged = Some(tag.to_owned());
        }
        return Ok(copied);
    }

    // Every manifest is read, and checked, before anything is written.
    let top = read_source(&source, &digest, image).await?;
    let mut entries: Vec<(Manifest, Option<String>)> = Vec::new();
    if top.is_index() {
        let listed = top
            .document
            .get("manifests")
            .and_then(Value::as_array)
            .ok_or_else(|| malformed(image, "its index's manifests are not a list"))?;
        for descriptor in listed {
            let entry = descriptor
                .get("digest")
                .and_then(Value::as_str)
                .ok_or_else(|| malformed(image, "its index lists a manifest without a digest"))?;
            let media_type = descriptor
                .get("mediaType")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if matches!(
                media_type.as_deref(),
                Some(wrap::OCI_INDEX | wrap::DOCKER_LIST)
            ) {
                return Err(CopyError::Nested {
                    reference: image.to_owned(),
                    entry: entry.to_owned(),
                });
            }
            let manifest = read_source(&source, entry, image).await?;
            if manifest.is_index() {
                return Err(CopyError::Nested {
                    reference: image.to_owned(),
                    entry: entry.to_owned(),
                });
            }
            entries.push((manifest, media_type));
        }
    }

    // The blobs first: a registry refuses a manifest whose blobs it lacks.
    let mut blobs: Vec<(String, u64)> = Vec::new();
    let images: Vec<&Manifest> = if top.is_index() {
        entries.iter().map(|(manifest, _)| manifest).collect()
    } else {
        vec![&top]
    };
    for manifest in images {
        for blob in manifest.blobs(image)? {
            if !blobs.iter().any(|(digest, _)| *digest == blob.0) {
                blobs.push(blob);
            }
        }
    }
    copied.blobs = blobs.len();
    let pusher = Pusher::open(&target_name, copy.credentials, copy.endpoints)
        .await
        .map_err(|error| match error {
            OpenError::Reference(error) => malformed(&target_text, error.to_string()),
            OpenError::Refused(error) => unwritable(error),
        })?;
    let (count, bytes) = futures::stream::iter(blobs.iter().map(|(blob, size)| {
        copy_blob(
            Ends {
                source: &source,
                target: (&target_client, &target, &pusher),
                image,
                target_text: &target_text,
            },
            blob,
            *size,
        )
    }))
    .buffer_unordered(copy.jobs.max(1))
    .try_fold((0, 0), |(count, bytes), sent| async move {
        Ok(match sent {
            Some(size) => (count + 1, bytes + size),
            None => (count, bytes),
        })
    })
    .await?;
    copied.copied = count;
    copied.bytes_copied = bytes;

    // Then each manifest of the index, then the index: a registry refuses an
    // index whose manifests it lacks.
    for (manifest, listed_as) in &entries {
        push_manifest(
            &target_client,
            &target.clone_with_digest(manifest.digest.clone()),
            manifest,
            listed_as.as_deref(),
            image,
        )
        .await
        .map_err(unwritable)?;
        copied.manifests += 1;
    }
    push_manifest(
        &target_client,
        &target.clone_with_digest(top.digest.clone()),
        &top,
        None,
        image,
    )
    .await
    .map_err(unwritable)?;
    copied.manifests += 1;
    if let Some(tag) = copy.tag
        && !tag_names(&target_client, &target_auth, &target, tag, &digest).await
    {
        push_manifest(&target_client, &at_tag(&target, tag), &top, None, image)
            .await
            .map_err(unwritable)?;
        copied.tagged = Some(tag.to_owned());
    }
    Ok(copied)
}

/// Pushes `manifest` to `at`, a digest or a tag of the target's repository.
async fn push_manifest(
    client: &Client,
    at: &Reference,
    manifest: &Manifest,
    listed_as: Option<&str>,
    image: &str,
) -> Result<(), OciDistributionError> {
    let content_type = http::HeaderValue::from_str(&manifest.media_type(listed_as))
        .map_err(|e| OciDistributionError::GenericError(Some(format!("{image}: {e}"))))?;
    client
        .push_manifest_raw(at, manifest.bytes.clone(), content_type)
        .await
        .map(|_| ())
}

/// `tag` in the target's repository.
fn at_tag(target: &Reference, tag: &str) -> Reference {
    Reference::with_tag(
        target.registry().to_owned(),
        target.repository().to_owned(),
        tag.to_owned(),
    )
}

/// Whether `tag` in the target's repository names `digest` already.
async fn tag_names(
    client: &Client,
    auth: &RegistryAuth,
    target: &Reference,
    tag: &str,
    digest: &str,
) -> bool {
    client
        .fetch_manifest_digest(&at_tag(target, tag), auth)
        .await
        .is_ok_and(|named| named == digest)
}

/// The two registries of one copy.
#[derive(Clone, Copy)]
struct Ends<'a> {
    source: &'a Source,
    target: (&'a Client, &'a Reference, &'a Pusher),
    image: &'a str,
    target_text: &'a str,
}

impl Ends<'_> {
    /// Why the blob `digest` was not pushed.
    fn not_pushed(&self, error: PushError<CopyError>, digest: &str) -> CopyError {
        match error {
            PushError::Open(error) => error,
            PushError::Read(error) => match self.source {
                Source::Registry { .. } => CopyError::Unreadable {
                    reference: self.image.to_owned(),
                    access: registry::access(&OciDistributionError::IoError(error)),
                },
                Source::Layout(dir) => malformed(
                    self.image,
                    format!("reading blob {digest} in {}: {error}", dir.display()),
                ),
            },
            PushError::Digest { found } => CopyError::Digest {
                reference: self.image.to_owned(),
                wanted: digest.to_owned(),
                found,
            },
            PushError::Size { size } => malformed(
                self.image,
                format!("blob {digest} is not {size} bytes, as its manifest says"),
            ),
            PushError::Refused(error) => CopyError::Unwritable {
                reference: self.target_text.to_owned(),
                access: registry::access(&error),
            },
        }
    }
}

/// Streams one blob across, unless it is there already. Gives its size when
/// it was copied.
async fn copy_blob(ends: Ends<'_>, digest: &str, size: u64) -> Result<Option<u64>, CopyError> {
    let (target_client, target, _) = ends.target;
    let unwritable = |error: OciDistributionError| CopyError::Unwritable {
        reference: ends.target_text.to_owned(),
        access: registry::access(&error),
    };
    if target_client
        .blob_exists(target, digest)
        .await
        .map_err(unwritable)?
    {
        return Ok(None);
    }
    let (source_client, source) = match ends.source {
        Source::Registry { client, at, .. } => (client, at),
        Source::Layout(dir) => return copy_file(ends, dir, digest, size).await,
    };
    let open = || async {
        patiently(|| source_client.pull_blob_stream(source, digest))
            .await
            .map(|stream| stream.stream)
            .map_err(|error| CopyError::Unreadable {
                reference: ends.image.to_owned(),
                access: registry::access(&error),
            })
    };
    ends.target
        .2
        .blob(digest, Some(size), open)
        .await
        .map_err(|error| ends.not_pushed(error, digest))?;
    Ok(Some(size))
}

/// Streams one blob from the layout `dir` to the target, checking it
/// against its digest as it goes: a blob that is not its digest ends its
/// upload before the registry commits it.
async fn copy_file(
    ends: Ends<'_>,
    dir: &Path,
    digest: &str,
    size: u64,
) -> Result<Option<u64>, CopyError> {
    let image = ends.image;
    let path = layout::blob_path(dir, digest)
        .ok_or_else(|| malformed(image, format!("{digest} is not a SHA-256 digest")))?;
    let missing = |e: std::io::Error| {
        malformed(
            image,
            format!("the layout {} has no blob {digest}: {e}", dir.display()),
        )
    };
    let length = tokio::fs::metadata(&path).await.map_err(missing)?.len();
    if length != size {
        return Err(malformed(
            image,
            format!(
                "blob {digest} is {length} bytes in the layout, where its manifest says {size}"
            ),
        ));
    }
    let open = || async {
        let file = tokio::fs::File::open(&path).await.map_err(missing)?;
        Ok(file_stream(file))
    };
    ends.target
        .2
        .blob(digest, Some(size), open)
        .await
        .map_err(|error| ends.not_pushed(error, digest))?;
    Ok(Some(size))
}

/// `file` read in pieces.
fn file_stream(file: tokio::fs::File) -> push::Bytes {
    futures::stream::unfold(Some(file), |file| async move {
        let mut file = file?;
        let mut buffer = bytes::BytesMut::with_capacity(CHUNK);
        match file.read_buf(&mut buffer).await {
            Ok(0) => None,
            Ok(_) => Some((Ok(buffer.freeze()), Some(file))),
            Err(error) => Some((Err(error), None)),
        }
    })
    .boxed()
}

/// `stream` cut and joined into pieces of `size` bytes, the last one
/// shorter, holding no more than one piece. The last piece comes only once
/// the stream has ended well, so an error at its end keeps it back.
pub fn chunks<S>(
    stream: S,
    size: usize,
) -> impl Stream<Item = Result<bytes::Bytes, OciDistributionError>> + Send + 'static
where
    S: Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send + Unpin + 'static,
{
    let size = size.max(1);
    futures::stream::unfold(
        Some((stream, bytes::BytesMut::new())),
        move |state| async move {
            let (mut stream, mut buffer) = state?;
            loop {
                if buffer.len() > size {
                    let piece = buffer.split_to(size).freeze();
                    return Some((Ok(piece), Some((stream, buffer))));
                }
                match stream.next().await {
                    Some(Ok(bytes)) => buffer.extend_from_slice(&bytes),
                    Some(Err(error)) => {
                        return Some((Err(OciDistributionError::from(error)), None));
                    }
                    None if buffer.is_empty() => return None,
                    None => return Some((Ok(buffer.split().freeze()), None)),
                }
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces(sizes: &[usize]) -> Vec<Result<bytes::Bytes, std::io::Error>> {
        let mut next = 0u8;
        sizes
            .iter()
            .map(|size| {
                let piece: Vec<u8> = (0..*size)
                    .map(|_| {
                        next = next.wrapping_add(1);
                        next
                    })
                    .collect();
                Ok(bytes::Bytes::from(piece))
            })
            .collect()
    }

    async fn rechunked(sizes: &[usize], size: usize) -> (Vec<usize>, Vec<u8>) {
        let out: Vec<bytes::Bytes> = chunks(futures::stream::iter(pieces(sizes)), size)
            .try_collect()
            .await
            .expect("no error");
        (out.iter().map(bytes::Bytes::len).collect(), out.concat())
    }

    #[tokio::test]
    async fn a_blob_goes_in_whole_pieces_and_a_shorter_last_one() {
        let sizes = [3, 10, 1, 7, 0, 25];
        let (lengths, joined) = rechunked(&sizes, 8).await;
        assert_eq!(lengths, vec![8, 8, 8, 8, 8, 6]);
        let whole: Vec<u8> = pieces(&sizes)
            .into_iter()
            .flat_map(|p| p.expect("piece").to_vec())
            .collect();
        assert_eq!(joined, whole, "the bytes are the same, in the same order");
    }

    #[tokio::test]
    async fn an_exact_multiple_ends_without_an_empty_piece() {
        assert_eq!(rechunked(&[4, 4, 8], 8).await.0, vec![8, 8]);
        assert_eq!(rechunked(&[], 8).await.0, Vec::<usize>::new());
    }

    #[test]
    fn a_registry_that_answers_too_many_requests_is_waited_for() {
        let envelope = |code: &str, message: &str| OciDistributionError::RegistryError {
            envelope: serde_json::from_value(serde_json::json!({
                "errors": [{ "code": code, "message": message }]
            }))
            .expect("an envelope"),
            url: "https://public.ecr.aws/v2/x/manifests/sha256:0".to_owned(),
        };
        assert!(throttled(&envelope("TOOMANYREQUESTS", "Rate exceeded")));
        assert!(throttled(&envelope("THROTTLED", "Rate exceeded")));
        assert!(throttled(&OciDistributionError::ServerError {
            code: 429,
            url: String::new(),
            message: String::new(),
        }));
        assert!(!throttled(&envelope(
            "DENIED",
            "requested access to the resource is denied"
        )));
        assert!(!throttled(&OciDistributionError::ServerError {
            code: 404,
            url: String::new(),
            message: String::new(),
        }));
    }

    #[tokio::test(start_paused = true)]
    async fn a_throttled_read_is_made_again_and_then_given_up() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let calls = AtomicU32::new(0);
        let throttle = || OciDistributionError::ServerError {
            code: 429,
            url: String::new(),
            message: String::new(),
        };
        let done: Result<u32, _> = patiently(|| async {
            let n = calls.fetch_add(1, Ordering::Relaxed) + 1;
            if n < 3 { Err(throttle()) } else { Ok(n) }
        })
        .await;
        assert_eq!(done.expect("the third call"), 3);
        calls.store(0, Ordering::Relaxed);
        let given_up: Result<u32, _> = patiently(|| async {
            calls.fetch_add(1, Ordering::Relaxed);
            Err(throttle())
        })
        .await;
        assert!(given_up.is_err());
        assert_eq!(calls.load(Ordering::Relaxed), TRIES);
    }

    #[tokio::test]
    async fn a_read_error_ends_the_upload() {
        let stream = futures::stream::iter(vec![
            Ok(bytes::Bytes::from_static(b"abc")),
            Err(std::io::Error::other("the source went away")),
        ]);
        let out: Vec<_> = chunks(stream, 2).collect().await;
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(out[0].is_ok());
        assert!(out[1].is_err());
    }
}
