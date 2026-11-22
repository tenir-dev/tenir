// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Pack images in the charter's registry. When the charter names a
//! registry, the generated tree pulls every pack image from there, under the
//! same digest: a cluster then pulls only from the registry its owners
//! chose, and its nodes need no credentials for Tenir's registry. Copying
//! the images in is ops' step before the build: `tenir render --copies`
//! lists them.

use tenir_record::platform::Platform;
use tenir_record::values::{ImageRef, RegistryPath};

use crate::Index;

/// One image to copy, by digest, into the charter's registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copy {
    pub from: String,
    pub to: String,
}

/// Where a pack image is pulled from: its copy in `registry` when there is
/// one, else where the pack pins it.
pub fn pulled(image: &ImageRef, registry: Option<&RegistryPath>) -> String {
    let Some(registry) = registry else {
        return image.to_string();
    };
    let base = image.name().rsplit('/').next().unwrap_or(image.name());
    let tag = image.tag().map(|t| format!(":{t}")).unwrap_or_default();
    let digest = image.digest().map(|d| format!("@{d}")).unwrap_or_default();
    format!(
        "{}/{base}{tag}{digest}",
        registry.as_str().trim_end_matches('/')
    )
}

/// Every image this release's packs pin, copied into `registry`. A record
/// that does not yet name a component still renders that component's images
/// once the build reaches it, and the registry has to hold them already.
pub fn release_copies(packs: &Index, registry: &RegistryPath) -> Vec<Copy> {
    let mut copies = Vec::new();
    for pack in packs.packs() {
        for image in pack.images.values() {
            let copy = Copy {
                from: image.to_string(),
                to: pulled(image, Some(registry)),
            };
            if !copies.contains(&copy) {
                copies.push(copy);
            }
        }
    }
    copies
}

/// The copies the platform's components need in `registry`, in order.
pub fn copies(packs: &Index, platform: &Platform, registry: &RegistryPath) -> Vec<Copy> {
    let mut copies: Vec<Copy> = Vec::new();
    for component in &platform.components {
        let Some(pack) = packs.get(component.pack.as_str()) else {
            continue;
        };
        for image in pack.images.values() {
            let copy = Copy {
                from: image.to_string(),
                to: pulled(image, Some(registry)),
            };
            if !copies.contains(&copy) {
                copies.push(copy);
            }
        }
    }
    copies
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_keeps_the_name_tag_and_digest() {
        let digest = format!("sha256:{}", "1".repeat(64));
        let image = ImageRef::parse(&format!(
            "ghcr.io/tenir-dev/tenir-packs/ax-server:c6299c34b8fc@{digest}"
        ))
        .unwrap();
        let registry = RegistryPath::parse("localhost:5001/tenir").unwrap();
        assert_eq!(
            pulled(&image, Some(&registry)),
            format!("localhost:5001/tenir/ax-server:c6299c34b8fc@{digest}")
        );
        assert_eq!(pulled(&image, None), image.to_string());
    }

    #[test]
    fn a_release_copies_images_no_current_component_renders() {
        let packs = Index::builtin().expect("the packs");
        let registry = RegistryPath::parse("localhost:5001/tenir").unwrap();
        let copies = release_copies(&packs, &registry);
        assert!(
            copies
                .iter()
                .any(|copy| copy.from.starts_with("registry.k8s.io/kubectl@")
                    || copy.from.contains("registry.k8s.io/kubectl:")),
            "the backup step's kubectl image is copied before any component renders it"
        );
    }
}
