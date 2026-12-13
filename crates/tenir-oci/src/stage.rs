// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The stage: an agent's image copied into the charter's registry by its
//! digest, with nothing added. An agent's image is never wrapped: Agent
//! Substrate runs it as it is, so what its owner accepts is what runs, from
//! a registry the cluster's nodes pull from.
//!
//! The image for the cluster's node architecture is read and inspected, as
//! the wrap reads it, then copied under the same digest to
//! `<registry path>/<the image's last name>`, beside a tag made from that
//! digest, so that the repository lists it. Staging twice copies nothing
//! the second time and gives the same reference.

use serde::{Deserialize, Serialize};

use crate::copy::{CopyError, ImageCopy};
use crate::inspect::CONFIG_BYTES_MAX;
use crate::inspect::{InspectError, Inspection};
use crate::registry::CredentialSource;
use crate::wrap::{Endpoint, WrapError, open_within};

/// Blobs copied at once.
const JOBS: usize = 4;

/// What to stage, and where.
#[derive(Debug, Clone)]
pub struct Stage<'a> {
    /// The owner's image, such as `ghcr.io/acme/release-helper:1.4`.
    pub image: &'a str,
    /// The charter's registry path, such as `ghcr.io/acme/tenir`.
    pub to: &'a str,
    /// The cluster's node architecture, such as `arm64`.
    pub architecture: &'a str,
    pub credentials: &'a CredentialSource,
    pub endpoints: &'a [Endpoint],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Staged {
    /// The owner's image for the architecture, pinned by digest.
    pub original: String,
    /// The staged image, as `<registry path>/<name>:<tag>@<digest>`: the
    /// same digest as `original`.
    pub staged: String,
    pub digest: String,
    /// How many blobs were copied into the charter's registry; the others
    /// were there already.
    pub copied: usize,
    /// The owner's image, as inspection reads it: its command, its ports,
    /// its volumes, its health check's path.
    pub inspection: Inspection,
}

#[derive(Debug, thiserror::Error)]
pub enum StageError {
    /// The registry answered, without the image: said once, with what the
    /// owner can act on.
    #[error(
        "The cluster could not find the image {reference} in the registry {registry}{at}: the registry answered that it has no such image. Push it there under that name, or declare a name the cluster's nodes can pull."
    )]
    Missing {
        /// The image as asked, with the tag it was asked by.
        reference: String,
        registry: String,
        /// Where the registry was reached, when an endpoint names it.
        at: String,
    },
    #[error(transparent)]
    Read(#[from] WrapError),
    #[error(transparent)]
    Inspect(#[from] InspectError),
    #[error(transparent)]
    Copy(#[from] CopyError),
}

/// The tag a staged image goes under beside its digest.
pub fn tag(digest: &str) -> String {
    let hex = digest.split_once(':').map_or(digest, |(_, hex)| hex);
    format!("stage-{}", &hex[..hex.len().min(16)])
}

/// Copies `stage.image`, for `stage.architecture`, into `stage.to` by its
/// digest.
pub async fn stage(stage: &Stage<'_>) -> Result<Staged, StageError> {
    let (_, original) = open_within(
        stage.image,
        stage.architecture,
        stage.credentials,
        stage.endpoints,
        CONFIG_BYTES_MAX,
    )
    .await
    .map_err(|e| missing(stage, e))?;
    // What the stage prints of the image, which the keeper reads from its
    // log, stays within the bounds of an agent's inspection.
    let inspection = original.inspection(stage.architecture)?.bounded();
    let name = original
        .name
        .repository()
        .rsplit('/')
        .next()
        .unwrap_or_default();
    let repository = format!("{}/{name}", stage.to.trim_end_matches('/'));
    let tag = tag(&original.digest);
    let copied = crate::copy::copy(&ImageCopy {
        image: &original.pinned(),
        to: &repository,
        tag: Some(&tag),
        credentials: stage.credentials,
        endpoints: stage.endpoints,
        jobs: JOBS,
    })
    .await?;
    Ok(Staged {
        original: original.pinned(),
        staged: format!("{repository}:{tag}@{}", copied.digest),
        digest: copied.digest,
        copied: copied.copied,
        inspection,
    })
}

/// A read the registry answered without the image, as
/// [`StageError::Missing`]; any other error as it is.
fn missing(stage: &Stage<'_>, error: WrapError) -> StageError {
    let WrapError::Unreadable {
        access: crate::registry::Access::Missing,
        ..
    } = &error
    else {
        return error.into();
    };
    let Ok(name) = stage.image.parse::<oci_client::Reference>() else {
        return error.into();
    };
    let registry = name.registry().to_owned();
    let at = stage
        .endpoints
        .iter()
        .find(|e| e.registry == registry)
        .map(|e| {
            let scheme = if e.plain_http { "http" } else { "https" };
            format!(", reached at {scheme}://{}", e.host)
        })
        .unwrap_or_default();
    StageError::Missing {
        reference: name.whole(),
        registry,
        at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_the_registry_does_not_have_is_said_once_with_what_to_do() {
        let endpoints = ["localhost:5001=http://kind-registry:5000"
            .parse::<Endpoint>()
            .expect("endpoint")];
        let credentials = CredentialSource::DockerConfig;
        let stage = Stage {
            image: "localhost:5001/tenir/samples/notes",
            to: "172.18.0.4:5000/tenir",
            architecture: "amd64",
            credentials: &credentials,
            endpoints: &endpoints,
        };
        let error = missing(
            &stage,
            WrapError::Unreadable {
                reference: stage.image.into(),
                access: crate::registry::Access::Missing,
            },
        );
        assert_eq!(
            error.to_string(),
            "The cluster could not find the image localhost:5001/tenir/samples/notes:latest in the registry localhost:5001, reached at http://kind-registry:5000: the registry answered that it has no such image. Push it there under that name, or declare a name the cluster's nodes can pull."
        );
        // Another refusal is said as it was.
        let denied = missing(
            &stage,
            WrapError::Unreadable {
                reference: stage.image.into(),
                access: crate::registry::Access::Denied {
                    reason: "no".into(),
                },
            },
        );
        assert!(matches!(denied, StageError::Read(_)), "{denied:?}");
    }

    #[test]
    fn the_tag_comes_from_the_digest() {
        assert_eq!(
            tag(&format!("sha256:{}", "ab".repeat(32))),
            "stage-abababababababab"
        );
    }
}
