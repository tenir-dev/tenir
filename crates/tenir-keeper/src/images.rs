// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The plan's images in the charter's mirror. A charter that names a mirror
//! has the cluster pull every pack image from there, so a release's images
//! go there before its changes do: the user copies them, with `tenir
//! copy-images` if they like. The keeper opens no change of a component
//! until the mirror holds every image the plan pins, and until then it says
//! which are missing and how to copy them. It looks with the registry's read
//! credentials, which it reads the registry with already. An image it cannot
//! look for counts as missing: it waits, and says why. Without a mirror,
//! the cluster pulls each image from where the release pins it, and the
//! keeper waits for nothing.

use std::future::Future;
use std::pin::Pin;

use tenir_oci::registry::{Access, CredentialSource};
use tenir_oci::wrap::Endpoint;
use tenir_packs::mirror::Copy;
use tenir_record::Snapshot;

use crate::plan::Planned;
use crate::{Keeper, Status, self_update};

/// What the registry says of an image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held {
    There,
    Missing,
    /// The registry could not be asked, or did not say: why.
    Unknown(String),
}

/// Where the keeper looks for images.
pub trait Images: Send + Sync {
    /// What the registry says of `image`, pinned by digest.
    fn held<'a>(&'a self, image: &'a str) -> Pin<Box<dyn Future<Output = Held> + Send + 'a>>;
}

/// The charter's registry, read with the keeper's pull credentials for it,
/// at the endpoints the keeper reaches it by.
pub struct RegistryImages {
    pub credentials: CredentialSource,
    pub endpoints: Vec<Endpoint>,
}

impl Images for RegistryImages {
    fn held<'a>(&'a self, image: &'a str) -> Pin<Box<dyn Future<Output = Held> + Send + 'a>> {
        Box::pin(async move {
            match tenir_oci::copy::held(image, &self.credentials, &self.endpoints).await {
                Access::Allowed { .. } => Held::There,
                Access::Missing => Held::Missing,
                Access::Denied { reason }
                | Access::Unreachable { reason }
                | Access::Failed { reason } => Held::Unknown(reason),
            }
        })
    }
}

/// An image as the registry names it, without the registry or the digest:
/// `atelet:v1.0.1`.
fn short(image: &str, registry: &str) -> String {
    let name = image.split('@').next().unwrap_or(image);
    name.strip_prefix(registry)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(name)
        .to_owned()
}

/// What the keeper says while `registry` lacks images that the plan pins,
/// before `change`, such as `agent-substrate v1.0.1`, opens; `None` when it
/// holds them all. `looked` is each image as the tree pulls it, with what
/// the registry said, in order; `unlooked` are the images after one that
/// could not be looked for, which nobody asked about. `release` is the
/// keeper's, whose `tenir copy-images` copies these very images, those that
/// only models need with `charter`, the file that allows models.
pub fn waiting(
    change: &str,
    registry: &str,
    release: &str,
    charter: Option<&str>,
    looked: &[(String, Held)],
    unlooked: &[String],
) -> Option<Status> {
    let missing: Vec<&String> = looked
        .iter()
        .filter(|(_, held)| *held == Held::Missing)
        .map(|(image, _)| image)
        .collect();
    let unknown: Vec<(&String, &str)> = looked
        .iter()
        .filter_map(|(image, held)| match held {
            Held::Unknown(why) => Some((image, why.as_str())),
            _ => None,
        })
        .collect();
    if missing.is_empty() && unknown.is_empty() {
        return None;
    }
    let all = looked.len() + unlooked.len();
    let mut said = Vec::new();
    if !missing.is_empty() {
        let names: Vec<String> = missing.iter().map(|i| short(i, registry)).collect();
        said.push(format!(
            "{} of the {all} images this release's changes pin {} not in {registry}: {}",
            missing.len(),
            if missing.len() == 1 { "is" } else { "are" },
            crate::build::and_list(&names)
        ));
    }
    for (image, why) in &unknown {
        let after = match unlooked.len() {
            0 => String::new(),
            1 => ", nor for the one after it".to_owned(),
            n => format!(", nor for the {n} after it"),
        };
        let keeper = if said.is_empty() {
            "the keeper"
        } else {
            "The keeper"
        };
        said.push(format!(
            "{keeper} could not look for {} in {registry}{after}: {why}",
            short(image, registry)
        ));
    }
    let charter = charter
        .map(|file| format!(" --charter {file}"))
        .unwrap_or_default();
    said.push(format!(
        "Copy the release's images with tenir copy-images --to {registry}{charter}, from Tenir {release}; {change} starts once the keeper finds them all there"
    ));
    let mut missing: Vec<String> = missing.into_iter().cloned().collect();
    missing.extend(unknown.iter().map(|(image, _)| (*image).clone()));
    missing.extend(unlooked.iter().cloned());
    Some(Status::AwaitingImages {
        change: change.to_owned(),
        missing,
        why: said.join(". "),
    })
}

impl<H, S, G, C> Keeper<H, S, G, C> {
    /// What the keeper says, instead of opening `planned`, while the
    /// charter's mirror does not hold every image of `copies`, the plan's.
    /// It looks at them in order and stops at the first it cannot look for:
    /// a registry it cannot reach takes as long for each.
    pub(crate) async fn awaiting_images(
        &self,
        record: &Snapshot,
        planned: &Planned,
        copies: &[Copy],
    ) -> Option<Status> {
        let images = self.images.as_ref()?;
        let registry = record.charters.get(&self.cluster)?.registry()?;
        let registry = registry.mirror()?;
        let mut looked = Vec::new();
        let mut unlooked = Vec::new();
        let mut stopped = false;
        for copy in copies {
            if stopped {
                unlooked.push(copy.to.clone());
                continue;
            }
            let held = images.held(&copy.to).await;
            stopped = matches!(held, Held::Unknown(_));
            looked.push((copy.to.clone(), held));
        }
        let always = tenir_packs::mirror::release_copies(&self.packs, registry, false);
        let charter = copies
            .iter()
            .any(|copy| !always.contains(copy))
            .then(|| format!("charter/{}.yaml", self.cluster));
        waiting(
            &format!("{} {}", planned.component.name, planned.component.version),
            registry.as_str().trim_end_matches('/'),
            &self_update::this_release(&self.packs),
            charter.as_deref(),
            &looked,
            &unlooked,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REGISTRY: &str = "ghcr.io/acme/agents";

    fn image(name: &str) -> String {
        format!("{REGISTRY}/{name}:v1.0.1@sha256:{}", "1".repeat(64))
    }

    fn why(status: Option<Status>) -> (Vec<String>, String) {
        match status {
            Some(Status::AwaitingImages {
                change,
                missing,
                why,
            }) => {
                assert_eq!(change, "agent-substrate v1.0.1");
                (missing, why)
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn every_image_there_lets_the_change_open() {
        let looked = [
            (image("atelet"), Held::There),
            (image("atenet"), Held::There),
        ];
        assert_eq!(
            waiting(
                "agent-substrate v1.0.1",
                REGISTRY,
                "0.8.0",
                None,
                &looked,
                &[]
            ),
            None
        );
    }

    #[test]
    fn the_missing_images_are_named_with_the_copy_that_brings_them() {
        let looked = [
            (image("atelet"), Held::Missing),
            (image("atenet"), Held::There),
            (image("installer"), Held::Missing),
        ];
        let (missing, why) = why(waiting(
            "agent-substrate v1.0.1",
            REGISTRY,
            "0.8.0",
            None,
            &looked,
            &[],
        ));
        assert_eq!(missing, [image("atelet"), image("installer")]);
        assert_eq!(
            why,
            "2 of the 3 images this release's changes pin are not in ghcr.io/acme/agents: \
             atelet:v1.0.1 and installer:v1.0.1. Copy the release's images with tenir \
             copy-images --to ghcr.io/acme/agents, from Tenir 0.8.0; agent-substrate v1.0.1 \
             starts once the keeper finds them all there"
        );
    }

    /// Without the charter, the copy would leave out the very images that are
    /// missing.
    #[test]
    fn the_copy_of_what_only_models_need_names_the_charter() {
        let looked = [(image("cert-manager-controller"), Held::Missing)];
        let (_, why) = why(waiting(
            "agent-substrate v1.0.1",
            REGISTRY,
            "0.8.0",
            Some("charter/lab.yaml"),
            &looked,
            &[],
        ));
        assert!(
            why.contains(
                "with tenir copy-images --to ghcr.io/acme/agents --charter charter/lab.yaml, \
                 from Tenir 0.8.0;"
            ),
            "{why}"
        );
    }

    #[test]
    fn an_image_that_cannot_be_looked_for_is_never_taken_as_there() {
        let looked = [
            (image("atelet"), Held::There),
            (
                image("atenet"),
                Held::Unknown("ghcr.io refused the keeper's credentials".into()),
            ),
        ];
        let (missing, why) = why(waiting(
            "agent-substrate v1.0.1",
            REGISTRY,
            "0.8.0",
            None,
            &looked,
            &[image("installer"), image("worker")],
        ));
        assert_eq!(
            missing,
            [image("atenet"), image("installer"), image("worker")]
        );
        assert!(
            why.starts_with(
                "the keeper could not look for atenet:v1.0.1 in ghcr.io/acme/agents, nor for \
                 the 2 after it: ghcr.io refused the keeper's credentials. Copy"
            ),
            "{why}"
        );
    }

    #[test]
    fn what_is_missing_comes_before_what_could_not_be_looked_for() {
        let looked = [
            (image("atelet"), Held::Missing),
            (
                image("atenet"),
                Held::Unknown("the registry timed out".into()),
            ),
        ];
        let (missing, why) = why(waiting(
            "agent-substrate v1.0.1",
            REGISTRY,
            "0.8.0",
            None,
            &looked,
            &[image("installer")],
        ));
        assert_eq!(
            missing,
            [image("atelet"), image("atenet"), image("installer")]
        );
        assert!(
            why.starts_with(
                "1 of the 3 images this release's changes pin is not in ghcr.io/acme/agents: \
                 atelet:v1.0.1. The keeper could not look for atenet:v1.0.1 in \
                 ghcr.io/acme/agents, nor for the one after it: the registry timed out. Copy"
            ),
            "{why}"
        );
    }

    #[test]
    fn an_image_is_named_short_where_the_registry_is_said() {
        assert_eq!(short(&image("atelet"), REGISTRY), "atelet:v1.0.1");
        assert_eq!(
            short("quay.io/argoproj/argocd:v3.6.1@sha256:1", REGISTRY),
            "quay.io/argoproj/argocd:v3.6.1"
        );
    }
}
