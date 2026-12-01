// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! OCI image layouts as the copy's source: images saved as files, an
//! `index.json` and the blobs it names, read where no registry can be. A
//! folder is a layout, or holds layouts in the folders directly inside it,
//! one image each or several. An image is named by its reference
//! annotations, `io.containerd.image.name` or a whole reference in
//! `org.opencontainers.image.ref.name`, or by the `REFERENCE` file beside
//! the layout's `index.json`, as Tenir's own workflows write it; and it is
//! always found by its digest.
//!
//! Nothing here trusts the files: a digest that is not a SHA-256 digest is
//! refused before it names a path, and the copy checks every manifest and
//! blob it reads against its digest.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// The annotation of OCI's layout that names an image.
pub const REF_NAME: &str = "org.opencontainers.image.ref.name";
/// The annotation containerd and BuildKit put the image's whole name in.
pub const IMAGE_NAME: &str = "io.containerd.image.name";
/// The file beside a layout's `index.json` that Tenir's workflows write the
/// image's reference in.
pub const REFERENCE: &str = "REFERENCE";

/// An image of a layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// The layout it is in: the folder of its `index.json`.
    pub layout: PathBuf,
    /// The digest of its manifest or index.
    pub digest: String,
    /// The references it is named by, as written: `ghcr.io/acme/agent:1.4`,
    /// maybe with its digest.
    pub names: Vec<String>,
}

/// The images of a folder of layouts.
#[derive(Debug, Clone, Default)]
pub struct Layouts {
    pub images: Vec<Image>,
}

#[derive(Debug, thiserror::Error)]
pub enum LayoutError {
    #[error("{path}: {reason}")]
    Unreadable { path: String, reason: String },
    #[error(
        "{dir} holds no OCI image layout: there is no index.json in it or in a folder directly inside it"
    )]
    Empty { dir: String },
}

fn unreadable(path: &Path, reason: impl ToString) -> LayoutError {
    LayoutError::Unreadable {
        path: path.display().to_string(),
        reason: reason.to_string(),
    }
}

/// Whether `digest` is a SHA-256 digest, `sha256:` and 64 lowercase hex
/// digits: the only form that names a blob's path.
pub fn is_sha256(digest: &str) -> bool {
    digest.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// Where `digest`'s blob is in `layout`, or `None` for a digest that is not
/// a SHA-256 digest.
pub fn blob_path(layout: &Path, digest: &str) -> Option<PathBuf> {
    is_sha256(digest).then(|| layout.join("blobs").join("sha256").join(&digest[7..]))
}

/// A reference without its digest: `ghcr.io/acme/agent:1.4`.
fn without_digest(reference: &str) -> &str {
    reference
        .split_once('@')
        .map_or(reference, |(name, _)| name)
}

/// The digest a reference pins, if it pins one.
fn digest_of(reference: &str) -> Option<&str> {
    reference.split_once('@').map(|(_, digest)| digest)
}

impl Layouts {
    /// The images of `dir`: a layout, or a folder of layouts.
    pub fn open(dir: &Path) -> Result<Self, LayoutError> {
        let mut layouts = Vec::new();
        if dir.join("index.json").is_file() {
            layouts.push(dir.to_path_buf());
        } else {
            let entries = std::fs::read_dir(dir).map_err(|e| unreadable(dir, e))?;
            for entry in entries {
                let path = entry.map_err(|e| unreadable(dir, e))?.path();
                if path.join("index.json").is_file() {
                    layouts.push(path);
                }
            }
            layouts.sort();
        }
        if layouts.is_empty() {
            return Err(LayoutError::Empty {
                dir: dir.display().to_string(),
            });
        }
        let mut images = Vec::new();
        for layout in layouts {
            images.extend(read(&layout)?);
        }
        Ok(Self { images })
    }

    /// The image `reference` names: by the digest it pins, or else by its
    /// name and tag.
    pub fn find(&self, reference: &str) -> Option<&Image> {
        match digest_of(reference) {
            Some(digest) => self.images.iter().find(|image| image.digest == digest),
            None => self.images.iter().find(|image| {
                image
                    .names
                    .iter()
                    .any(|name| without_digest(name) == reference)
            }),
        }
    }
}

/// The images of one layout.
fn read(layout: &Path) -> Result<Vec<Image>, LayoutError> {
    let marker = layout.join("oci-layout");
    if marker.is_file() {
        let text = std::fs::read(&marker).map_err(|e| unreadable(&marker, e))?;
        let document: Value = serde_json::from_slice(&text).map_err(|e| unreadable(&marker, e))?;
        let version = document.get("imageLayoutVersion").and_then(Value::as_str);
        if version.is_none_or(|v| !v.starts_with("1.")) {
            return Err(unreadable(
                &marker,
                format!("layout version {version:?}, where Tenir reads 1.x"),
            ));
        }
    }
    let path = layout.join("index.json");
    let text = std::fs::read(&path).map_err(|e| unreadable(&path, e))?;
    let index: Value = serde_json::from_slice(&text).map_err(|e| unreadable(&path, e))?;
    let listed = index
        .get("manifests")
        .and_then(Value::as_array)
        .ok_or_else(|| unreadable(&path, "it lists no manifests"))?;
    let reference_file = layout.join(REFERENCE);
    let reference = if reference_file.is_file() {
        let text =
            std::fs::read_to_string(&reference_file).map_err(|e| unreadable(&reference_file, e))?;
        text.lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(str::to_owned)
    } else {
        None
    };
    let mut images = Vec::new();
    for descriptor in listed {
        let digest = descriptor
            .get("digest")
            .and_then(Value::as_str)
            .filter(|d| is_sha256(d))
            .ok_or_else(|| unreadable(&path, "it lists a manifest without a SHA-256 digest"))?;
        let annotations = descriptor.get("annotations");
        let annotation = |key: &str| {
            annotations
                .and_then(|a| a.get(key))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let mut names: Vec<String> = Vec::new();
        if let Some(name) = annotation(IMAGE_NAME) {
            names.push(name);
        }
        // OCI's annotation may hold a tag alone, which names no repository.
        if let Some(name) = annotation(REF_NAME).filter(|n| n.contains('/')) {
            names.push(name);
        }
        if let Some(reference) = &reference {
            let this_one = match digest_of(reference) {
                Some(pinned) => pinned == digest,
                None => listed.len() == 1,
            };
            if this_one {
                names.push(reference.clone());
            }
        }
        names.dedup();
        images.push(Image {
            layout: layout.to_path_buf(),
            digest: digest.to_owned(),
            names,
        });
    }
    Ok(images)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn layout(dir: &Path, index: Value, reference: Option<&str>) {
        std::fs::create_dir_all(dir).expect("folder");
        std::fs::write(dir.join("oci-layout"), r#"{"imageLayoutVersion":"1.0.0"}"#)
            .expect("oci-layout");
        std::fs::write(dir.join("index.json"), index.to_string()).expect("index.json");
        if let Some(reference) = reference {
            std::fs::write(dir.join(REFERENCE), format!("{reference}\n")).expect("REFERENCE");
        }
    }

    #[test]
    fn images_are_found_by_digest_by_annotation_and_by_reference_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        layout(
            &dir.path().join("several"),
            serde_json::json!({ "schemaVersion": 2, "manifests": [
                { "digest": A, "size": 1, "annotations": { IMAGE_NAME: "ghcr.io/acme/tenir:0.7.0", REF_NAME: "0.7.0" } },
                { "digest": B, "size": 1, "annotations": { REF_NAME: "ghcr.io/acme/agent@".to_owned() + B } },
            ]}),
            None,
        );
        let layouts = Layouts::open(dir.path()).expect("layouts");
        assert_eq!(layouts.images.len(), 2);
        assert_eq!(
            layouts
                .find("ghcr.io/acme/tenir:0.7.0")
                .map(|i| i.digest.as_str()),
            Some(A)
        );
        assert_eq!(
            layouts
                .find(&format!("anything/at:all@{B}"))
                .map(|i| i.digest.as_str()),
            Some(B)
        );
        assert!(layouts.find("ghcr.io/acme/tenir:0.6.0").is_none());

        let one = tempfile::tempdir().expect("temp dir");
        layout(
            one.path(),
            serde_json::json!({ "schemaVersion": 2, "manifests": [{ "digest": B, "size": 1 }] }),
            Some(&format!("ghcr.io/acme/tenir:0.7.1@{B}")),
        );
        let layouts = Layouts::open(one.path()).expect("one layout");
        assert_eq!(
            layouts
                .find("ghcr.io/acme/tenir:0.7.1")
                .map(|i| i.digest.as_str()),
            Some(B)
        );
    }

    #[test]
    fn a_digest_that_could_name_another_path_is_refused() {
        assert!(is_sha256(A));
        assert!(!is_sha256("sha256:../../etc/passwd"));
        assert!(!is_sha256(&A.to_uppercase()));
        assert!(blob_path(Path::new("/l"), "sha512:00").is_none());
        let dir = tempfile::tempdir().expect("temp dir");
        layout(
            dir.path(),
            serde_json::json!({ "manifests": [{ "digest": "sha256:../../x", "size": 1 }] }),
            None,
        );
        let error = Layouts::open(dir.path()).expect_err("refused");
        assert!(error.to_string().contains("SHA-256"), "{error}");
    }

    #[test]
    fn a_folder_without_a_layout_says_so() {
        let dir = tempfile::tempdir().expect("temp dir");
        let error = Layouts::open(dir.path()).expect_err("empty");
        assert!(matches!(error, LayoutError::Empty { .. }), "{error}");
    }
}
