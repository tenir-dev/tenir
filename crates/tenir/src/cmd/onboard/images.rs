// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The step `images`: Tenir's own image, pinned by digest for the step
//! `install`, and, when the person names a mirror, a check that the mirror
//! holds every image this release runs. Onboarding copies nothing: copying
//! into a mirror is the person's step, with `tenir copy-images` if they like.
//! It reads as anyone first, so it needs no credential of the person's. A
//! mirror that asks for a sign-in is read on the cluster instead, as the
//! keeper reads it: a Job of Tenir's image, which the cluster pulls from the
//! mirror, reads the other images with the Secret the keeper reads the
//! registry with, so no credential leaves the cluster.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tenir_oci::registry::{Access, CredentialSource, Probe};
use tenir_oci::wrap::Endpoint;
use tenir_packs::mirror;
use tenir_packs::needs::Needs;
use tenir_record::values::{ImageRef, RegistryPath};

use super::job::{self, End};

/// How long the Job that reads the mirror may take, its image's pull
/// included.
const CHECK_LIMIT: Duration = Duration::from_secs(10 * 60);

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
    /// The packs that the cluster will run, and the record whose charter says
    /// so, on a cluster for models: tasks' images are not waited for there,
    /// and models' are copied by that charter.
    pub models: Option<ForModels<'a>>,
    /// Where the mirror is read when this machine cannot read it.
    pub cluster: Option<Cluster<'a>>,
    /// Says what it reads, as it goes.
    pub say: &'a (dyn Fn(&str) + Sync),
}

#[derive(Debug, Clone, Copy)]
pub struct ForModels<'a> {
    pub needs: &'a Needs,
    pub cluster: &'a str,
    /// `owner/name`.
    pub record: &'a str,
}

/// The cluster, through the person's context, and what its Job reads the
/// mirror with: what the keeper reads it with.
pub struct Cluster<'a> {
    pub context: &'a str,
    pub kubeconfig: Option<&'a Path>,
    /// The Secret the Job reads the mirror with: the read Secret, else the
    /// push Secret, as the keeper takes them.
    pub reader: &'a str,
    /// The Secret kubelet pulls Tenir's image with, when the charter names
    /// one.
    pub pull_secret: Option<&'a str>,
    /// Where the Job reaches a registry when not at its own name.
    pub endpoints: &'a [Endpoint],
}

/// What `tenir held-images` found, as it prints it: how many images the
/// registry holds, those it lacks, and those it could not be asked about.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Held {
    pub there: usize,
    #[serde(default)]
    pub missing: Vec<String>,
    #[serde(default)]
    pub unread: Vec<Unread>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unread {
    pub image: String,
    pub why: String,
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
    let packs = match inputs.models {
        None => packs,
        Some(models) => {
            let names = packs.packs().map(|pack| pack.name.as_str());
            let others: Vec<&str> = names.filter(|name| !models.needs.contains(name)).collect();
            packs.without(&others)
        }
    };
    let mut wanted: Vec<String> =
        mirror::release_copies(&packs, &registry, inputs.models.is_some())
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
            Seen::Unread(why) => unread.push(Unread {
                image: image.clone(),
                why: why.clone(),
            }),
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
    let tenir_image = pinned_in_mirror(&tenir, &tenir_seen, published_seen.as_ref());
    let copy = copy_command(&registry, inputs.repository, inputs.models);
    let all = wanted.len();
    if !missing.is_empty() || unread.is_empty() {
        return Ok(ended(&registry, &copy, all, &missing, &[], tenir_image));
    }
    let Some(cluster) = &inputs.cluster else {
        return Ok(ended(&registry, &copy, all, &[], &unread, tenir_image));
    };
    // The Job runs Tenir's own image, so its pod's pull reads that one.
    let images: Vec<String> = unread
        .into_iter()
        .map(|unread| unread.image)
        .filter(|image| *image != tenir)
        .collect();
    on_cluster(
        inputs,
        cluster,
        (&registry, &copy),
        all,
        &images,
        tenir_image,
    )
    .await
}

/// Reads `images` in the mirror on the cluster, with a Job of Tenir's image
/// as `tenir_image` names it in the mirror: a pod that cannot pull it is the
/// first thing the step waits for.
async fn on_cluster(
    inputs: &Inputs<'_>,
    cluster: &Cluster<'_>,
    (registry, copy): (&RegistryPath, &str),
    all: usize,
    images: &[String],
    tenir_image: String,
) -> anyhow::Result<Ended> {
    let say = inputs.say;
    let reader = cluster.reader;
    say(&format!(
        "this machine may not read the mirror {registry}, so the cluster reads it: a Job of Tenir's image {tenir_image}, pulled from the mirror, reads {} images there with the Secret {reader}",
        images.len()
    ));
    let mut args = vec![
        "held-images".to_owned(),
        "--registry-config".to_owned(),
        job::CREDENTIAL_FILE.to_owned(),
    ];
    for endpoint in cluster.endpoints {
        args.push("--endpoint".to_owned());
        args.push(endpoint.to_string());
    }
    args.extend(images.iter().cloned());
    let spec = job::Spec {
        what: "images",
        image: &tenir_image,
        args,
        mounted: reader,
        pull_secret: cluster.pull_secret,
        limit: CHECK_LIMIT,
    };
    let ran = job::run(
        &spec,
        cluster.kubeconfig,
        cluster.context,
        &|name, namespace| {
            say(&format!("the Job {name} in {namespace} reads the mirror"));
        },
    )
    .await?;
    let (name, namespace) = (&ran.name, &ran.namespace);
    let log = match ran.end {
        End::NotPulled(why) => {
            return Ok(Ended::Waits(format!(
                "The cluster could not pull Tenir's own image {tenir_image} from the mirror {registry} for the Job {name} in {namespace}: {why}. If the mirror lacks it, copy the images this release runs there, with credentials of yours that may push to it, such as with `{}`. If it holds it, set the cluster's nodes up to pull from the mirror, or name the Secret they pull Tenir's image with in --pull-secret. Then run tenir onboard again",
                copy
            )));
        }
        End::Ran {
            succeeded: true,
            log,
        } => log,
        End::Ran {
            succeeded: false,
            log,
        } => anyhow::bail!(
            "the Job {name} in {namespace} did not read the mirror {registry}{}: run tenir onboard again once it can",
            job::tail(&log)
                .map(|last| format!(", and its log ends: {last}"))
                .unwrap_or_default()
        ),
    };
    let Some(held) = log
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<Held>(line).ok())
    else {
        anyhow::bail!(
            "the Job {name} in {namespace} said nothing of the mirror {registry}{}: run tenir onboard again",
            job::tail(&log)
                .map(|last| format!(", and its log ends: {last}"))
                .unwrap_or_default()
        );
    };
    Ok(checked(registry, copy, all, reader, &held, tenir_image))
}

/// The step's end, from what the Job found with the Secret `reader`.
fn checked(
    registry: &RegistryPath,
    copy: &str,
    all: usize,
    reader: &str,
    held: &Held,
    tenir_image: String,
) -> Ended {
    if !held.missing.is_empty() {
        return ended(registry, copy, all, &held.missing, &[], tenir_image);
    }
    if !held.unread.is_empty() {
        return Ended::Waits(format!(
            "The Secret {reader} could not read {} of the {all} images this release runs in the mirror {registry}, on the cluster: {}. The keeper reads the mirror with it, and waits for every image it cannot read, so give it credentials that may read the mirror, then run tenir onboard again",
            held.unread.len(),
            said(&held.unread)
        ));
    }
    Ended::Done {
        note: format!(
            "all {all} images are in the mirror {registry}, as the cluster reads it with the Secret {reader}; {}",
            tenir_said(&tenir_image)
        ),
        made: Made { tenir_image },
    }
}

/// The command that copies the release's images into `registry`: for models by
/// the charter, which is in the record on GitHub.
fn copy_command(
    registry: &RegistryPath,
    repository: &str,
    models: Option<ForModels<'_>>,
) -> String {
    let from = if repository == mirror::TENIR_REPOSITORY {
        String::new()
    } else {
        format!(" --image-repository {repository}")
    };
    let copy = format!("tenir copy-images --to {registry}{from}");
    let Some(ForModels {
        record, cluster, ..
    }) = models
    else {
        return copy;
    };
    crate::cmd::for_models::with_the_charter(record, cluster, &copy)
}

/// Images that could not be read, each with why.
fn said(unread: &[Unread]) -> String {
    unread
        .iter()
        .map(|unread| format!("{} ({})", unread.image, unread.why))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The step's end, from what the mirror holds.
fn ended(
    registry: &RegistryPath,
    copy: &str,
    all: usize,
    missing: &[String],
    unread: &[Unread],
    tenir_image: String,
) -> Ended {
    if !missing.is_empty() {
        return Ended::Waits(format!(
            "{} of {all} images this release runs are not in the mirror {registry}, which the charter has the cluster pull them from: {}. Copy them there, with credentials of yours that may push to it, such as with `{}`, then run tenir onboard again",
            missing.len(),
            missing.join(", "),
            copy
        ));
    }
    let tenir = tenir_said(&tenir_image);
    let note = if unread.is_empty() {
        format!("all {all} images are in the mirror {registry}; {tenir}")
    } else {
        format!(
            "{} of {all} images could not be read from here, which says nothing of the cluster, whose nodes pull them as they are set up to: {}; {tenir}",
            unread.len(),
            said(unread)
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
            &copy_command(&mirror(), mirror::TENIR_REPOSITORY, None),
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

    /// A cluster for models waits for what models run on, and for nothing of
    /// tasks, and the command copies by its charter.
    #[tokio::test]
    async fn a_cluster_for_models_waits_for_its_own_images() {
        let empty = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .respond_with(
                wiremock::ResponseTemplate::new(404).set_body_json(serde_json::json!({
                    "errors": [{ "code": "MANIFEST_UNKNOWN", "message": "manifest unknown" }],
                })),
            )
            .mount(&empty)
            .await;
        let mirror = format!("localhost:{}/mirror", empty.address().port());
        let needs = Needs::by(
            tenir_packs::needs::as_if_models_were_served,
            [tenir_record::charter::WorkloadType::Model],
        );
        let mut inputs = Inputs {
            repository: mirror::TENIR_REPOSITORY,
            mirror: Some(&mirror),
            models: Some(ForModels {
                needs: &needs,
                cluster: "lab",
                record: "acme/tenir-record",
            }),
            cluster: None,
            say: &|_| {},
        };
        let Ended::Waits(why) = make(&inputs).await.expect("read") else {
            panic!("the mirror is empty")
        };
        assert!(
            why.contains("/llmisvc-controller:") && !why.contains("/atelet:"),
            "{why}"
        );
        assert!(
            why.contains(&format!("`gh api repos/acme/tenir-record/contents/charter/lab.yaml -H 'Accept: application/vnd.github.raw' > lab.yaml && tenir copy-images --to {mirror} --charter lab.yaml`")),
            "{why}"
        );
        inputs.models = None;
        let Ended::Waits(why) = make(&inputs).await.expect("read") else {
            panic!("the mirror is empty")
        };
        assert!(
            !why.contains("/llmisvc-controller:") && why.contains("/atelet:"),
            "{why}"
        );
        assert!(
            why.contains(&format!("`tenir copy-images --to {mirror}`")),
            "{why}"
        );
    }

    #[test]
    fn images_no_cluster_can_read_are_left_to_the_nodes() {
        let ended = ended(
            &mirror(),
            &copy_command(&mirror(), "registry.example.com/acme/builds/tenir", None),
            3,
            &[],
            &[Unread {
                image: "registry.example.com/acme/mirror/redis@sha256:1".to_owned(),
                why: "sign-in".to_owned(),
            }],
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

    const PINNED: &str = "registry.example.com/acme/mirror/tenir:0.8.3@sha256:1";

    #[test]
    fn a_mirror_the_cluster_finds_lacking_waits_for_the_person_s_copy() {
        let held = Held {
            there: 1,
            missing: vec!["registry.example.com/acme/mirror/redis@sha256:2".to_owned()],
            unread: Vec::new(),
        };
        let ended = checked(
            &mirror(),
            &copy_command(&mirror(), mirror::TENIR_REPOSITORY, None),
            3,
            "tenir-registry-read",
            &held,
            PINNED.to_owned(),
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
    fn a_secret_that_cannot_read_the_mirror_waits_as_the_keeper_would() {
        let held = Held {
            there: 1,
            missing: Vec::new(),
            unread: vec![Unread {
                image: "registry.example.com/acme/mirror/redis@sha256:2".to_owned(),
                why: "Not authorized".to_owned(),
            }],
        };
        let ended = checked(
            &mirror(),
            &copy_command(&mirror(), mirror::TENIR_REPOSITORY, None),
            3,
            "tenir-registry-read",
            &held,
            PINNED.to_owned(),
        );
        let Ended::Waits(why) = ended else {
            panic!("{ended:?}")
        };
        assert!(
            why.starts_with("The Secret tenir-registry-read could not read 1 of the 3 images"),
            "{why}"
        );
        assert!(
            why.contains("registry.example.com/acme/mirror/redis@sha256:2 (Not authorized)"),
            "{why}"
        );
    }

    #[test]
    fn a_mirror_the_cluster_reads_whole_is_done() {
        let held = Held {
            there: 2,
            ..Held::default()
        };
        let ended = checked(
            &mirror(),
            &copy_command(&mirror(), mirror::TENIR_REPOSITORY, None),
            3,
            "tenir-registry-read",
            &held,
            PINNED.to_owned(),
        );
        let Ended::Done { made, note } = ended else {
            panic!("{ended:?}")
        };
        assert_eq!(made.tenir_image, PINNED);
        assert_eq!(
            note,
            format!(
                "all 3 images are in the mirror registry.example.com/acme/mirror, as the cluster reads it with the Secret tenir-registry-read; Tenir's own is {PINNED}"
            )
        );
    }

    #[test]
    fn what_held_images_prints_reads_back() {
        let line = r#"{"there":20,"missing":["r/a@sha256:1"],"unread":[{"image":"r/b@sha256:2","why":"401"}]}"#;
        let held: Held = serde_json::from_str(line).expect("held");
        assert_eq!(held.there, 20);
        assert_eq!(held.missing, ["r/a@sha256:1"]);
        assert_eq!(held.unread[0].why, "401");
        assert_eq!(serde_json::to_string(&held).expect("JSON"), line);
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
