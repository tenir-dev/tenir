// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The step `images`: Tenir's own image, pinned by digest for the step
//! `install`, and, when the person names a mirror, a check that the mirror
//! holds every image this release runs. Onboarding copies nothing: copying
//! into a mirror is the person's step, with `tenir copy-images` if they like.
//! It reads as anyone, so it needs no credential of the person's; an image
//! it cannot read from here is left for the cluster to pull with its own.

use serde::{Deserialize, Serialize};
use tenir_oci::registry::{Access, CredentialSource, Probe};
use tenir_packs::mirror;
use tenir_record::values::{ImageRef, RegistryPath};

/// What the step leaves for the step `install`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Made {
    /// Tenir's own image, as `tenir install --image` takes it: pinned by
    /// its digest when it could be read, else by the release's tag.
    pub tenir_image: String,
}

pub struct Inputs<'a> {
    /// The repository Tenir's own image is published in, under this
    /// release's tag.
    pub repository: &'a str,
    /// The mirror the charter names, which every pack image is pulled from.
    pub mirror: Option<&'a str>,
    /// Says what it reads, as it goes.
    pub say: &'a dyn Fn(&str),
}

/// How the step ended, for the run.
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    Done {
        made: Made,
        note: String,
    },
    /// The mirror lacks images: what the person copies before a run again.
    Waits(String),
}

/// What a read as anyone found of one image.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    There {
        digest: String,
    },
    Missing,
    /// It could not be read from here: a sign-in, or no answer.
    Unread(String),
}

async fn seen(image: &str) -> Seen {
    let Ok(parsed) = ImageRef::parse(image) else {
        return Seen::Unread(format!("{image} is not an image reference"));
    };
    let repository = parsed
        .name()
        .rsplit_once('/')
        .map_or(parsed.name(), |(repository, _)| repository)
        .to_owned();
    let probe = Probe {
        repository,
        image: Some(image.to_owned()),
        push: false,
        credentials: CredentialSource::None,
    };
    match tenir_oci::probe(&probe).await {
        Ok(report) => match report.anonymous_pull {
            Access::Allowed { digest } => Seen::There { digest },
            Access::Missing => Seen::Missing,
            Access::Denied { reason }
            | Access::Unreachable { reason }
            | Access::Failed { reason } => Seen::Unread(reason),
        },
        Err(e) => Seen::Unread(e.to_string()),
    }
}

/// Tenir's image pinned by the digest `seen` gives, or by its tag.
fn pinned(image: &str, seen: &Seen) -> String {
    match seen {
        Seen::There { digest } => format!("{image}@{digest}"),
        _ => image.to_owned(),
    }
}

pub async fn make(inputs: &Inputs<'_>) -> anyhow::Result<Ended> {
    let packs = crate::cmd::packs()?;
    let Some(published) = mirror::tenir_image(&packs, inputs.repository) else {
        anyhow::bail!(
            "this build's packs name no image of Tenir's own, so there is nothing to install"
        );
    };
    let Some(mirror_path) = inputs.mirror else {
        let seen = seen(&published).await;
        let tenir_image = pinned(&published, &seen);
        return Ok(Ended::Done {
            note: format!(
                "Tenir's own image is {tenir_image}; the cluster pulls every pack image from where the release pins it"
            ),
            made: Made { tenir_image },
        });
    };
    let registry = RegistryPath::parse(mirror_path.trim_end_matches('/'))
        .map_err(|e| anyhow::anyhow!("the mirror {mirror_path}: {e}"))?;
    let mut wanted: Vec<String> = mirror::release_copies(&packs, &registry)
        .into_iter()
        .map(|copy| copy.to)
        .collect();
    let tenir = mirror::tenir_copy(&packs, &registry, inputs.repository)
        .map(|copy| copy.to)
        .unwrap_or_else(|| published.clone());
    wanted.push(tenir.clone());
    (inputs.say)(&format!(
        "reading {} images in the mirror {registry}, as anyone",
        wanted.len()
    ));
    let mut missing = Vec::new();
    let mut unread = Vec::new();
    let mut tenir_seen = Seen::Missing;
    for image in &wanted {
        let found = seen(image).await;
        match &found {
            Seen::There { .. } => {}
            Seen::Missing => missing.push(image.clone()),
            Seen::Unread(why) => unread.push(format!("{image} ({why})")),
        }
        if *image == tenir {
            tenir_seen = found;
        }
    }
    Ok(ended(
        &registry,
        inputs.repository,
        wanted.len(),
        &missing,
        &unread,
        pinned(&tenir, &tenir_seen),
    ))
}

/// The step's end, from what the mirror holds.
fn ended(
    registry: &RegistryPath,
    repository: &str,
    all: usize,
    missing: &[String],
    unread: &[String],
    tenir_image: String,
) -> Ended {
    if !missing.is_empty() {
        let from = if repository == mirror::TENIR_REPOSITORY {
            String::new()
        } else {
            format!(" --image-repository {repository}")
        };
        return Ended::Waits(format!(
            "{} of {all} images this release runs are not in the mirror {registry}, which the charter has the cluster pull them from: {}. Copy them there, with credentials of yours that may push to it, such as with `tenir copy-images --to {registry}{from}`, then run tenir onboard again",
            missing.len(),
            missing.join(", ")
        ));
    }
    let note = if unread.is_empty() {
        format!("all {all} images are in the mirror {registry}; Tenir's own is {tenir_image}")
    } else {
        format!(
            "{} of {all} images could not be read from here, which says nothing of the cluster, whose nodes pull them as they are set up to: {}; Tenir's own is {tenir_image}",
            unread.len(),
            unread.join(", ")
        )
    };
    Ended::Done {
        made: Made { tenir_image },
        note,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mirror() -> RegistryPath {
        RegistryPath::parse("registry.example.com/acme/mirror").unwrap()
    }

    #[test]
    fn a_mirror_without_every_image_waits_for_the_person_s_copy() {
        let ended = ended(
            &mirror(),
            mirror::TENIR_REPOSITORY,
            3,
            &["registry.example.com/acme/mirror/redis@sha256:1".to_owned()],
            &[],
            "registry.example.com/acme/mirror/tenir:0.8.2".to_owned(),
        );
        let Ended::Waits(why) = ended else {
            panic!("{ended:?}")
        };
        assert!(why.starts_with("1 of 3 images"), "{why}");
        assert!(
            why.contains("`tenir copy-images --to registry.example.com/acme/mirror`"),
            "{why}"
        );
    }

    #[test]
    fn images_it_cannot_read_from_here_are_left_to_the_cluster() {
        let ended = ended(
            &mirror(),
            "registry.example.com/acme/builds/tenir",
            3,
            &[],
            &["registry.example.com/acme/mirror/redis@sha256:1 (sign-in)".to_owned()],
            "registry.example.com/acme/mirror/tenir:0.8.2".to_owned(),
        );
        let Ended::Done { made, note } = ended else {
            panic!("{ended:?}")
        };
        assert_eq!(
            made.tenir_image,
            "registry.example.com/acme/mirror/tenir:0.8.2"
        );
        assert!(note.contains("says nothing of the cluster"), "{note}");
    }

    #[test]
    fn tenir_s_image_is_pinned_by_the_digest_read() {
        assert_eq!(
            pinned(
                "ghcr.io/tenir-dev/tenir:0.8.2",
                &Seen::There {
                    digest: "sha256:1".into()
                }
            ),
            "ghcr.io/tenir-dev/tenir:0.8.2@sha256:1"
        );
        assert_eq!(
            pinned("ghcr.io/tenir-dev/tenir:0.8.2", &Seen::Unread("401".into())),
            "ghcr.io/tenir-dev/tenir:0.8.2"
        );
    }
}
