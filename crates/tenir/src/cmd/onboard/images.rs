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
    /// its digest, its copy's in the mirror or else the published image's,
    /// and by the release's tag only when neither could be read.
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

/// Tenir's image in the mirror, pinned by the digest its copy there was
/// read with, else by the digest of the image its release publishes:
/// `tenir copy-images` copies that image under the digest the published tag
/// names, so both name the same image. By its tag when neither was read.
fn pinned_in_mirror(image: &str, in_mirror: &Seen, published: Option<&Seen>) -> String {
    match (in_mirror, published) {
        (Seen::There { .. }, _) | (_, None) => pinned(image, in_mirror),
        (_, Some(published)) => pinned(image, published),
    }
}

/// What the note says of Tenir's own image.
fn tenir_said(tenir_image: &str) -> String {
    if tenir_image.contains('@') {
        format!("Tenir's own is {tenir_image}")
    } else {
        format!("Tenir's own is {tenir_image}, by its tag: its digest could not be read from here")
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
                "{}; the cluster pulls every pack image from where the release pins it",
                tenir_said(&tenir_image)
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
    // A copy that could not be read is pinned by the digest of the image
    // its release publishes, which anyone may read in Tenir's own repository.
    let published_seen = match tenir_seen {
        Seen::Unread(_) if tenir != published => Some(seen(&published).await),
        _ => None,
    };
    Ok(ended(
        &registry,
        inputs.repository,
        wanted.len(),
        &missing,
        &unread,
        pinned_in_mirror(&tenir, &tenir_seen, published_seen.as_ref()),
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
    let tenir = tenir_said(&tenir_image);
    let note = if unread.is_empty() {
        format!("all {all} images are in the mirror {registry}; {tenir}")
    } else {
        format!(
            "{} of {all} images could not be read from here, which says nothing of the cluster, whose nodes pull them as they are set up to: {}; {tenir}",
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
    fn a_copy_that_cannot_be_read_is_pinned_by_the_published_image_s_digest() {
        let copy = "registry.example.com/acme/mirror/tenir:0.8.2";
        let published = Seen::There {
            digest: "sha256:1".into(),
        };
        assert_eq!(
            pinned_in_mirror(copy, &Seen::Unread("401".into()), Some(&published)),
            "registry.example.com/acme/mirror/tenir:0.8.2@sha256:1"
        );
        // The copy's own digest, when it was read, is the one pinned.
        assert_eq!(
            pinned_in_mirror(
                copy,
                &Seen::There {
                    digest: "sha256:2".into()
                },
                Some(&published)
            ),
            "registry.example.com/acme/mirror/tenir:0.8.2@sha256:2"
        );
        // Neither read: the tag, which the note says.
        let by_tag = pinned_in_mirror(
            copy,
            &Seen::Unread("401".into()),
            Some(&Seen::Unread("401".into())),
        );
        assert_eq!(by_tag, copy);
        assert!(tenir_said(&by_tag).contains("by its tag"));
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
