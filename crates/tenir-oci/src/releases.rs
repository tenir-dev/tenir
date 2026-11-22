// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Releases as a registry holds them: the tags of a repository that are
//! versions, such as `0.4.0`, each pinned by the digest it points at.

use oci_client::Reference;
use oci_client::secrets::RegistryAuth;

use crate::registry::{CredentialSource, client_for, client_with, credentials};

/// A version tag of a repository, and the image it names, pinned by digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tagged {
    pub tag: String,
    pub image: String,
}

fn is_version(tag: &str) -> bool {
    let parts: Vec<&str> = tag.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// The version tags of `repository`, such as `ghcr.io/tenir-dev/tenir`.
/// `via` is where to reach the registry when that is not its name, such as
/// `kind-registry:5000` for `localhost:5001` from inside kind, over plain
/// HTTP; the images keep the repository's own name.
pub async fn versions(
    repository: &str,
    source: &CredentialSource,
    via: Option<&str>,
) -> Result<Vec<Tagged>, String> {
    let named: Reference = format!("{repository}:latest")
        .parse()
        .map_err(|e| format!("{repository}: {e}"))?;
    let host = named.registry().to_owned();
    let (client, at) = match via {
        Some(via) => (client_with(via, true), via.to_owned()),
        None => (client_for(&host), host.clone()),
    };
    let (_, auth) = credentials(source, &host);
    let auth = auth.unwrap_or(RegistryAuth::Anonymous);
    let path = repository
        .strip_prefix(&format!("{host}/"))
        .unwrap_or(repository);
    let reach = |tag: &str| -> Result<Reference, String> {
        format!("{at}/{path}:{tag}")
            .parse()
            .map_err(|e| format!("{repository}:{tag}: {e}"))
    };
    let listed = client
        .list_tags(&reach("latest")?, &auth, None, None)
        .await
        .map_err(|e| format!("listing {repository}'s tags: {e}"))?;
    let mut found = Vec::new();
    for tag in listed.tags.into_iter().filter(|t| is_version(t)) {
        let digest = client
            .fetch_manifest_digest(&reach(&tag)?, &auth)
            .await
            .map_err(|e| format!("{repository}:{tag}: {e}"))?;
        found.push(Tagged {
            image: format!("{repository}:{tag}@{digest}"),
            tag,
        });
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::is_version;

    #[test]
    fn only_versions_are_releases() {
        for tag in ["0.4.0", "1.10.2"] {
            assert!(is_version(tag), "{tag}");
        }
        for tag in ["suite", "0.4", "v0.4.0", "0.4.0-rc.1", "latest", "0..1"] {
            assert!(!is_version(tag), "{tag}");
        }
    }
}
