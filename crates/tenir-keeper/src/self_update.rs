// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Tenir moves itself. A newer release of Tenir, found where the keeper's
//! own image comes from, is proposed as an upgrade of the `tenir` component,
//! under the charter's rule for platform upgrades. Its first step, which the
//! release the keeper runs renders, changes only the keeper's image. The
//! keeper then restarts on the new release, which continues the change from
//! its changelog entry and renders the rest of its own pack.

use std::future::Future;
use std::pin::Pin;

use tenir_packs::Index;
use tenir_record::platform::{Parameter, Phase, Platform};

use crate::plan::{Planned, PlannedStep};

/// A release of Tenir: its version, such as `0.4.0`, and its image, pinned
/// by digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub image: String,
}

/// Where the keeper finds Tenir's releases.
pub trait Releases: Send + Sync {
    fn list(&self) -> Pin<Box<dyn Future<Output = Result<Vec<Release>, String>> + Send + '_>>;
}

/// Releases as the registry that the keeper's image comes from holds them.
pub struct RegistryReleases {
    /// Such as `ghcr.io/tenir-dev/tenir`.
    pub repository: String,
    pub source: tenir_oci::registry::CredentialSource,
    /// Where the keeper reaches the registry, when that is not its name.
    pub via: Option<String>,
}

impl Releases for RegistryReleases {
    fn list(&self) -> Pin<Box<dyn Future<Output = Result<Vec<Release>, String>> + Send + '_>> {
        Box::pin(async move {
            let tagged =
                tenir_oci::releases::versions(&self.repository, &self.source, self.via.as_deref())
                    .await?;
            Ok(tagged
                .into_iter()
                .map(|t| Release {
                    version: t.tag,
                    image: t.image,
                })
                .collect())
        })
    }
}

/// The repository an image comes from, without its tag or digest.
pub fn repository_of(image: &str) -> String {
    let name = image.split('@').next().unwrap_or(image);
    match name.rsplit_once(':') {
        Some((repository, tag)) if !tag.contains('/') => repository.to_owned(),
        _ => name.to_owned(),
    }
}

/// The release a keeper's packs come from, such as `0.3.0`: what its `tenir`
/// pack pins.
pub fn this_release(packs: &Index) -> String {
    packs
        .get("tenir")
        .map(|pack| pack.pin.version().trim_start_matches('v').to_owned())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
}

fn version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.trim_start_matches('v').split('.');
    let found = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    parts.next().is_none().then_some(found)
}

/// The newest release after `this`, when there is one.
pub fn newer<'r>(this: &str, releases: &'r [Release]) -> Option<&'r Release> {
    let this = version(this)?;
    releases
        .iter()
        .filter(|r| version(&r.version).is_some_and(|v| v > this))
        .max_by_key(|r| version(&r.version))
}

/// The move to `release`: the `tenir` component at the new release, with its
/// image, through every step of the pack's upgrade, the first rendered by
/// this release.
pub fn planned(platform: &Platform, packs: &Index, release: &Release) -> Option<Planned> {
    let pack = packs.get("tenir")?;
    let found = platform.component("tenir").filter(|c| c.change.is_none())?;
    let mut component = found.clone();
    component.version = format!("v{}", release.version);
    component
        .parameters
        .insert("image".into(), Parameter::Text(release.image.clone()));
    component.reason = format!("Tenir {} is released.", release.version);
    let steps = pack
        .upgrade_steps(&found.version)
        .into_iter()
        .map(|s| PlannedStep {
            id: s.id.to_string(),
            class: s.class,
            undo: s.undo,
        })
        .collect();
    Some(Planned {
        component,
        phase: Phase::Upgrade,
        steps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(version: &str) -> Release {
        Release {
            version: version.into(),
            image: format!(
                "ghcr.io/tenir-dev/tenir:{version}@sha256:{}",
                "a".repeat(64)
            ),
        }
    }

    #[test]
    fn the_newest_newer_release_is_the_one_to_move_to() {
        let releases = [
            release("0.2.0"),
            release("0.10.0"),
            release("0.4.1"),
            release("0.3.0"),
        ];
        assert_eq!(newer("0.3.0", &releases).unwrap().version, "0.10.0");
        assert!(newer("0.10.0", &releases).is_none());
        assert!(newer("not-a-version", &releases).is_none());
    }

    #[test]
    fn an_image_s_repository_drops_its_tag_and_digest() {
        assert_eq!(
            repository_of("ghcr.io/tenir-dev/tenir:0.3.0@sha256:abc"),
            "ghcr.io/tenir-dev/tenir"
        );
        assert_eq!(
            repository_of("localhost:5001/tenir/tenir@sha256:abc"),
            "localhost:5001/tenir/tenir"
        );
        assert_eq!(
            repository_of("localhost:5001/tenir/tenir"),
            "localhost:5001/tenir/tenir"
        );
    }
}
