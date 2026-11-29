// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Pack images in the charter's registry. When the charter names a
//! registry, the generated tree pulls every pack image from there, under the
//! same digest: a cluster then pulls only from the registry its owners
//! chose, and its nodes need no credentials for Tenir's registry. Copying
//! the images in is ops' step before the build: `tenir copy-images` copies
//! every image of the release, and `tenir render --copies` lists those a
//! record's components need.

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

/// Tenir's own image for the release the `tenir` pack pins, as `tenir
/// install` names it: by the release's tag, since an image cannot pin its
/// own digest.
pub fn tenir_image(packs: &Index) -> Option<String> {
    let version = packs.get("tenir")?.pin.version().to_owned();
    let version = version.strip_prefix('v').unwrap_or(&version);
    Some(format!("ghcr.io/tenir-dev/tenir:{version}"))
}

/// Every image this release runs, copied into `registry`: Tenir's own
/// first, then each image the packs pin. A record that does not yet name a
/// component still renders that component's images once the build reaches
/// it, and the registry has to hold them already. Tenir's own image is
/// named by its tag, which the copy reads once and copies under the digest
/// it names.
pub fn release_copies(packs: &Index, registry: &RegistryPath) -> Vec<Copy> {
    let mut copies = Vec::new();
    if let Some(image) = tenir_image(packs).and_then(|i| ImageRef::parse(&i).ok()) {
        copies.push(Copy {
            from: image.to_string(),
            to: pulled(&image, Some(registry)),
        });
    }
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

    #[test]
    fn a_release_copies_tenir_s_own_image_first_and_every_pinned_one_once() {
        let packs = Index::builtin().expect("the packs");
        let registry = RegistryPath::parse("localhost:5001/acme").unwrap();
        let copies = release_copies(&packs, &registry);
        let tenir = format!("ghcr.io/tenir-dev/tenir:{}", env!("CARGO_PKG_VERSION"));
        assert_eq!(
            copies.first(),
            Some(&Copy {
                from: tenir.clone(),
                to: format!("localhost:5001/acme/tenir:{}", env!("CARGO_PKG_VERSION")),
            })
        );
        let pinned: Vec<String> = packs
            .packs()
            .flat_map(|pack| pack.images.values().map(ToString::to_string))
            .collect();
        assert!(!pinned.is_empty());
        for image in &pinned {
            assert_eq!(
                copies.iter().filter(|copy| copy.from == *image).count(),
                1,
                "{image} is copied once"
            );
        }
        for copy in &copies[1..] {
            let image = ImageRef::parse(&copy.from).expect("an image");
            assert!(image.digest().is_some(), "{} is pinned", copy.from);
            assert!(copy.to.ends_with(image.digest().unwrap()), "{copy:?}");
            assert!(copy.to.starts_with("localhost:5001/acme/"), "{copy:?}");
        }
        let mut unique = pinned.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(copies.len(), unique.len() + 1, "nothing else is copied");
    }
}
