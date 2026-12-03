// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An image made without a builder: a base image, pinned by digest and read
//! as anyone for one architecture, with one file on top, its labels and its
//! command. It is what a build file of `FROM`, one `COPY`, `LABEL`s and an
//! `ENTRYPOINT` makes: the base's config is kept, and, as with a builder, an
//! `ENTRYPOINT` drops the base's `Cmd`.
//!
//! The whole base is read, each manifest, config and layer against its
//! digest, before anything is pushed. The file's layer has no times, and is
//! written here, so the same file on the same base always gives the same
//! digest.

use oci_client::RegistryOperation;
use oci_client::errors::{DigestError, OciDistributionError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::push::{OpenError, Pusher};
use crate::registry::{self, Access, CredentialSource};
use crate::wrap::{self, Endpoint, Image, WrapError};

/// What to make, and where it goes.
#[derive(Debug, Clone)]
pub struct Append<'a> {
    /// The base, pinned by digest: `alpine:3.22@sha256:…`. It is read
    /// without credentials.
    pub base: &'a str,
    /// Where the image is pushed, with its tag: `ghcr.io/acme/agent:1.0`.
    pub to: &'a str,
    /// The architecture the base is taken for, such as `amd64`.
    pub architecture: &'a str,
    pub file: File<'a>,
    /// In the build file's order.
    pub labels: &'a [(String, String)],
    pub entrypoint: &'a [String],
    /// The credentials the push is made with.
    pub credentials: &'a CredentialSource,
    pub endpoints: &'a [Endpoint],
}

/// The file the image holds over its base, root's.
#[derive(Debug, Clone, Copy)]
pub struct File<'a> {
    /// Its name where it comes from, as the history shows it.
    pub from: &'a str,
    /// Its absolute path in the image.
    pub path: &'a str,
    pub mode: u32,
    pub contents: &'a [u8],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Appended {
    /// The image, as `<repository>:<tag>@<digest>`.
    pub image: String,
    pub digest: String,
    /// The base for the architecture, pinned by digest.
    pub base: String,
    /// The digest of the file's layer.
    pub layer: String,
    /// How many of the image's blobs were pushed; the others were there.
    pub pushed: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum AppendError {
    #[error("{reference} is not pinned by a digest, which a base image must be")]
    NotPinned { reference: String },
    #[error("{reference} has no tag to push the image under")]
    NoTag { reference: String },
    #[error("{path} is not an absolute path of at most 99 bytes in the image")]
    Path { path: String },
    #[error("{reference}: {reason}")]
    Malformed { reference: String, reason: String },
    #[error("{reference}: the registry gave a blob that is {found}, not {wanted}")]
    Digest {
        reference: String,
        wanted: String,
        found: String,
    },
    #[error("{reference}: the registry refused the push: {access:?}")]
    Unwritable { reference: String, access: Access },
    /// The base could not be read, or has no image for the architecture.
    #[error(transparent)]
    Base(WrapError),
}

fn malformed(reference: &str, reason: impl Into<String>) -> AppendError {
    AppendError::Malformed {
        reference: reference.to_owned(),
        reason: reason.into(),
    }
}

/// Makes the image and pushes it, under its digest and its tag.
pub async fn append(append: &Append<'_>) -> Result<Appended, AppendError> {
    let base_name = wrap::parse(append.base).map_err(AppendError::Base)?;
    if base_name.digest().is_none() {
        return Err(AppendError::NotPinned {
            reference: append.base.to_owned(),
        });
    }
    let target_name = wrap::parse(append.to).map_err(AppendError::Base)?;
    if target_name.tag().is_none() || target_name.digest().is_some() {
        return Err(AppendError::NoTag {
            reference: append.to.to_owned(),
        });
    }
    let tar = tar(&append.file)?;
    let layer = gzip(&tar);

    // A manifest or a config that is not its digest is refused as it is read.
    let (base_client, base) = wrap::open(
        append.base,
        append.architecture,
        &CredentialSource::None,
        append.endpoints,
    )
    .await
    .map_err(AppendError::Base)?;
    let documents = documents(append, &base, &wrap::sha256(&tar), &layer)?;

    let (client, auth, target) = wrap::client(&target_name, append.credentials, append.endpoints)
        .map_err(AppendError::Base)?;
    let unwritable = |error: OciDistributionError| AppendError::Unwritable {
        reference: append.to.to_owned(),
        access: registry::access(&error),
    };
    client
        .auth(&target, &auth, RegistryOperation::Push)
        .await
        .map_err(unwritable)?;
    let pusher = Pusher::open(&target_name, append.credentials, append.endpoints)
        .await
        .map_err(|error| match error {
            OpenError::Reference(error) => AppendError::Base(error),
            OpenError::Refused(error) => unwritable(error),
        })?;

    // Every blob the registry lacks is read, and checked, before the first
    // is pushed.
    let mut blobs: Vec<(String, Vec<u8>)> = Vec::new();
    for digest in base.layer_digests() {
        if client
            .blob_exists(&target, digest)
            .await
            .map_err(unwritable)?
        {
            continue;
        }
        let mut blob = Vec::new();
        base_client
            .pull_blob(&base.reference, digest, &mut blob)
            .await
            .map_err(|error| match error {
                OciDistributionError::DigestError(DigestError::VerificationError {
                    expected,
                    actual,
                }) => AppendError::Digest {
                    reference: append.base.to_owned(),
                    wanted: expected,
                    found: actual,
                },
                error => AppendError::Base(WrapError::Unreadable {
                    reference: append.base.to_owned(),
                    access: registry::access(&error),
                }),
            })?;
        blobs.push((digest.to_owned(), blob));
    }
    let layer_digest = wrap::sha256(&layer);
    for (digest, blob) in [
        (layer_digest.clone(), layer),
        (wrap::sha256(&documents.config), documents.config),
    ] {
        if !client
            .blob_exists(&target, &digest)
            .await
            .map_err(unwritable)?
        {
            blobs.push((digest, blob));
        }
    }
    let pushed = blobs.len();
    for (digest, blob) in blobs {
        pusher.bytes(&digest, blob).await.map_err(unwritable)?;
    }
    let digest = wrap::sha256(&documents.manifest);
    let content_type = http::HeaderValue::from_str(documents.media_type)
        .map_err(|e| malformed(append.to, format!("its media type: {e}")))?;
    for at in [target.clone_with_digest(digest.clone()), target] {
        client
            .push_manifest_raw(&at, documents.manifest.clone(), content_type.clone())
            .await
            .map_err(unwritable)?;
    }
    Ok(Appended {
        image: format!("{}@{digest}", append.to),
        digest,
        base: base.pinned(),
        layer: layer_digest,
        pushed,
    })
}

struct Documents {
    config: Vec<u8>,
    manifest: Vec<u8>,
    media_type: &'static str,
}

/// The image's config and manifest, from the base's.
fn documents(
    append: &Append<'_>,
    base: &Image,
    diff_id: &str,
    layer: &[u8],
) -> Result<Documents, AppendError> {
    let wrong = |reason: &str| malformed(append.base, reason);
    let mut config = base.config.clone();
    let diff_ids = config
        .pointer_mut("/rootfs/diff_ids")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| wrong("its config lists no layers"))?;
    if diff_ids.len() != base.layers().len() {
        return Err(wrong(
            "its config and its manifest do not list as many layers",
        ));
    }
    diff_ids.push(Value::String(diff_id.to_owned()));
    let entrypoint = json!(append.entrypoint);
    // A history that is there says each layer; one that is not stays away.
    if let Some(history) = config.get_mut("history").and_then(Value::as_array_mut) {
        history.push(json!({
            "created_by": format!("COPY {} {}", append.file.from, append.file.path),
            "comment": "tenir",
        }));
        let empty = append
            .labels
            .iter()
            .map(|(key, value)| format!("LABEL {key}={value}"))
            .chain([format!("ENTRYPOINT {entrypoint}")]);
        history
            .extend(empty.map(
                |line| json!({ "created_by": line, "comment": "tenir", "empty_layer": true }),
            ));
    }
    let run = config
        .as_object_mut()
        .ok_or_else(|| wrong("its config is not an object"))?
        .entry("config")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| wrong("its config's config is not an object"))?;
    run.remove("Cmd");
    run.insert("Entrypoint".to_owned(), entrypoint);
    let labels = run.entry("Labels").or_insert(Value::Null);
    if labels.is_null() {
        *labels = json!({});
    }
    let labels = labels
        .as_object_mut()
        .ok_or_else(|| wrong("its labels are not an object"))?;
    for (key, value) in append.labels {
        labels.insert(key.clone(), Value::String(value.clone()));
    }
    let config = serde_json::to_vec(&config).map_err(|e| wrong(&e.to_string()))?;

    let docker = base.docker();
    let mut layers = base.layers().to_vec();
    layers.push(json!({
        "mediaType": if docker { wrap::DOCKER_GZIP } else { wrap::OCI_GZIP },
        "digest": wrap::sha256(layer),
        "size": layer.len(),
    }));
    let media_type = if docker {
        wrap::DOCKER_MANIFEST
    } else {
        wrap::OCI_MANIFEST
    };
    // Nothing else of the base's manifest is kept: its annotations say what
    // the base is.
    let manifest = json!({
        "schemaVersion": 2,
        "mediaType": media_type,
        "config": {
            "mediaType": if docker { wrap::DOCKER_CONFIG } else { wrap::OCI_CONFIG },
            "digest": wrap::sha256(&config),
            "size": config.len(),
        },
        "layers": layers,
    });
    let manifest = serde_json::to_vec(&manifest).map_err(|e| wrong(&e.to_string()))?;
    Ok(Documents {
        config,
        manifest,
        media_type,
    })
}

/// The file, under the folders that lead to it, as a tar archive: root's,
/// the folders 0755, with no times.
fn tar(file: &File<'_>) -> Result<Vec<u8>, AppendError> {
    let wrong = || AppendError::Path {
        path: file.path.to_owned(),
    };
    let path = file.path.strip_prefix('/').ok_or_else(wrong)?;
    if path.len() > 99 || path.split('/').any(|p| matches!(p, "" | "." | "..")) {
        return Err(wrong());
    }
    let mut out = Vec::new();
    for (at, _) in path.match_indices('/') {
        out.extend(header(&path[..=at], 0o755, 0, b'5'));
    }
    out.extend(header(path, file.mode, file.contents.len(), b'0'));
    out.extend(file.contents);
    out.resize(out.len().next_multiple_of(512) + 1024, 0);
    Ok(out)
}

/// An entry's header, in POSIX's ustar format.
fn header(name: &str, mode: u32, size: usize, kind: u8) -> [u8; 512] {
    let mut h = [0u8; 512];
    let mut put = |at: usize, bytes: &[u8]| h[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, name.as_bytes());
    put(100, format!("{:07o}\0", mode & 0o7777).as_bytes());
    put(108, b"0000000\0"); // uid
    put(116, b"0000000\0"); // gid
    put(124, format!("{size:011o}\0").as_bytes());
    put(136, b"00000000000\0"); // the time
    put(148, b"        "); // the checksum, as it is summed
    put(156, &[kind]);
    put(257, b"ustar\x0000");
    let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    h
}

/// `bytes` as a gzip stream of stored blocks (RFC 1951, 1952): a sample's
/// file is a few kilobytes, and its bytes stay the same with any version of
/// a compressor.
fn gzip(bytes: &[u8]) -> Vec<u8> {
    const MOST: usize = 0xffff;
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    let blocks = bytes.chunks(MOST).count();
    for (n, block) in bytes.chunks(MOST).enumerate() {
        out.push(u8::from(n + 1 == blocks));
        // At most MOST, and so a u16.
        let size = (block.len() as u16).to_le_bytes();
        out.extend(size);
        out.extend(size.map(|b| !b));
        out.extend(block);
    }
    out.extend(crc32(bytes).to_le_bytes());
    out.extend((bytes.len() as u32).to_le_bytes());
    out
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_crc_is_gzip_s() {
        // The check value of CRC-32/ISO-HDLC.
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    /// The system's own tar reads the layer back.
    #[test]
    fn the_layer_is_a_tar_gz_that_tar_reads() {
        use std::os::unix::fs::PermissionsExt as _;
        // Past one stored block, so that there are two.
        let contents: Vec<u8> = (0..70_000u32).map(|n| (n % 251) as u8).collect();
        let layer = gzip(
            &tar(&File {
                from: "agent",
                path: "/usr/local/bin/agent",
                mode: 0o755,
                contents: &contents,
            })
            .expect("tar"),
        );
        let dir = tempfile::tempdir().expect("temp dir");
        let archive = dir.path().join("layer.tar.gz");
        std::fs::write(&archive, layer).expect("layer");
        let run = |args: &[&str]| {
            let output = std::process::Command::new("tar")
                .args(args)
                .current_dir(dir.path())
                .output()
                .expect("tar");
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).expect("UTF-8")
        };
        assert_eq!(
            run(&["-tzf", "layer.tar.gz"]),
            "usr/\nusr/local/\nusr/local/bin/\nusr/local/bin/agent\n"
        );
        let listed = run(&["--numeric-owner", "-tvzf", "layer.tar.gz"]);
        let last = listed.lines().last().expect("a line");
        assert!(last.starts_with("-rwxr-xr-x"), "{last}");
        for line in listed.lines() {
            let zeros = line.split_whitespace().any(|w| w == "0/0")
                || line.split_whitespace().filter(|w| *w == "0").count() >= 2;
            assert!(zeros, "root's: {line}");
        }
        run(&["-xzf", "layer.tar.gz"]);
        let agent = dir.path().join("usr/local/bin/agent");
        assert_eq!(std::fs::read(&agent).expect("agent"), contents);
        let mode = agent.metadata().expect("agent").permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    #[test]
    fn a_path_that_is_not_a_plain_absolute_one_is_refused() {
        let long = format!("/{}", "a".repeat(100));
        for path in ["agent", "/", "/usr//agent", "/usr/../agent", long.as_str()] {
            let file = File {
                from: "agent",
                path,
                mode: 0o755,
                contents: b"",
            };
            assert!(
                matches!(tar(&file), Err(AppendError::Path { .. })),
                "{path}"
            );
        }
    }
}
