// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir copy-images`: every image this release runs, copied into the
//! charter's registry under its digest, so that a cluster that pulls only
//! from there has them before the build reaches them. The images the packs
//! pin go by their digest. Tenir's own image is named by its tag; its digest
//! is read once, and the copy names it for `tenir install --image`. It goes
//! under that tag too, the release's: the keeper reads newer releases from
//! the tags of the repository its image comes from, and a repository that
//! holds an image by digest alone has none. So Tenir's own image goes last:
//! a keeper that moves itself sees the release once the release's other
//! images are in, and the next keeper finds them there.
//!
//! With `--from-layouts`, the images come from OCI image layouts on disk
//! instead, as the release workflows export them, for a machine that
//! cannot read the registries that hold them; an image the layouts do not
//! hold is still read from its registry.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::Context;
use serde::Serialize;
use tenir_oci::copy::{self, Copied, CopyError, ImageCopy};
use tenir_oci::layout::Layouts;
use tenir_oci::registry::{Access, CredentialSource};
use tenir_oci::wrap::Endpoint;
use tenir_packs::{Index, mirror};
use tenir_record::values::{ImageRef, RegistryPath};

#[derive(Debug, clap::Args)]
pub struct CopyImages {
    /// The charter's registry path, such as localhost:5001/acme.
    #[arg(long)]
    pub to: String,
    /// The repository Tenir's own image is copied from, under this release's
    /// tag: another one serves a build of Tenir published before its release.
    #[arg(
        long,
        env = "TENIR_IMAGE_REPOSITORY",
        default_value = mirror::TENIR_REPOSITORY,
        value_name = "REPOSITORY"
    )]
    pub image_repository: String,
    /// The record's charter, such as charter/lab.yaml. When it allows models,
    /// the images that only models need are copied too. One of them alone,
    /// the model server, is larger than all the others together.
    #[arg(long, value_name = "FILE")]
    pub charter: Option<PathBuf>,
    /// Print each image and where it goes, `from to` on each line, and copy
    /// nothing.
    #[arg(long)]
    pub list: bool,
    /// Blobs copied at once.
    #[arg(long, default_value_t = copy::JOBS)]
    pub jobs: usize,
    /// A Docker configuration file whose "auths" hold the registries'
    /// credentials. Without it, $DOCKER_CONFIG/config.json or
    /// ~/.docker/config.json. Read as a file: an entry left to a
    /// credential helper is refused, and no helper or keychain is asked.
    #[arg(long, value_name = "FILE")]
    pub registry_config: Option<PathBuf>,
    /// A folder of OCI image layouts to read the images from instead of
    /// their registries: one layout, or a folder of them, each image named
    /// by its reference annotation or found by its digest, as the release's
    /// image export holds them (docs/contributing/releasing.md). An image
    /// the layouts do not hold is read from its registry.
    #[arg(long, value_name = "DIR")]
    pub from_layouts: Option<PathBuf>,
    /// Reach a registry elsewhere than at its name, such as
    /// localhost:5001=http://kind-registry:5000 from inside kind.
    #[arg(long, value_name = "REGISTRY=URL")]
    pub endpoint: Vec<Endpoint>,
    /// Print the result as JSON.
    #[arg(long)]
    pub json: bool,
}

/// An image that could not be copied, and why.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Failed {
    pub image: String,
    pub error: String,
}

/// What a copy of the release did.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub images: Vec<Copied>,
    pub failed: Vec<Failed>,
    /// Tenir's own image in the registry, pinned by digest, for `tenir
    /// install --image`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tenir_image: Option<String>,
    /// The registries that refused an image for want of the person's
    /// credentials for them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sign_in: Vec<String>,
}

/// How one image of the release ended, as it ends.
#[derive(Debug)]
pub enum Outcome<'a> {
    Copied {
        copied: &'a Copied,
        took: Duration,
    },
    /// The error names the image.
    Failed {
        error: &'a CopyError,
    },
}

/// The repository an image goes to: where the packs' tree pulls it from,
/// without its tag and digest.
fn target_repository(to: &str) -> Result<String, CopyError> {
    ImageRef::parse(to)
        .map(|image| image.name().to_owned())
        .map_err(|reason| CopyError::Reference {
            reference: to.to_owned(),
            reason,
        })
}

/// The registry an image is read from, by its reference.
fn host(image: &str) -> String {
    match image.split_once('/') {
        Some((first, _)) if first.contains(['.', ':']) || first == "localhost" => first.to_owned(),
        _ => "docker.io".to_owned(),
    }
}

/// Every image this release runs, copied into `registry`: each image the
/// packs pin, then Tenir's own from `repository`, last. The keeper reads
/// newer releases from the tags Tenir's own image goes under, so it sees
/// this release only once the others are copied. Those that only models need
/// are among them when `models` says so.
fn release(
    packs: &Index,
    registry: &RegistryPath,
    repository: &str,
    models: bool,
) -> Vec<mirror::Copy> {
    mirror::release_copies(packs, registry, models)
        .into_iter()
        .chain(mirror::tenir_copy(packs, registry, repository))
        .collect()
}

/// The tag an image also goes under in the registry: the release's own for
/// Tenir's image, `tenir`, and none for the images the packs pin, which go
/// by their digest alone.
fn tag_of(wanted: &mirror::Copy, tenir: Option<&str>) -> Option<String> {
    if tenir != Some(wanted.from.as_str()) {
        return None;
    }
    ImageRef::parse(&wanted.to).ok()?.tag().map(str::to_owned)
}

/// The repository of Tenir's own images.
const TENIR_IMAGES: &str = "ghcr.io/tenir-dev/";

/// Whether an image that failed is one of Tenir's own, which a person
/// without access to tenir-dev's packages cannot read.
pub fn tenir_s_own(image: &str) -> bool {
    image.starts_with(TENIR_IMAGES)
}

/// Where a person gets Tenir's images as files, for `flag`.
pub fn layouts_hint(flag: &str) -> String {
    let version = env!("CARGO_PKG_VERSION");
    format!(
        "Tenir's own images can be read as files instead: download the release's images, `gh run download --repo tenir-dev/tenir --name tenir-images-{version} --dir tenir-images`, and give that folder to {flag}"
    )
}

/// `wanted` in the layouts. When it is what the copy makes, Tenir's own image
/// in the repository it goes to, as a gate that pulls it from there has it
/// named, the layouts hold it under tenir-dev's name.
fn in_layouts<'a>(
    layouts: &'a Layouts,
    wanted: &str,
    to: &str,
) -> Option<&'a tenir_oci::layout::Image> {
    layouts.find(wanted).or_else(|| {
        let tag = wanted.strip_prefix(to)?.strip_prefix(':')?;
        layouts.find(&format!("{}:{tag}", mirror::TENIR_REPOSITORY))
    })
}

/// The image to copy from a layout: `wanted`, pinned to the digest the
/// layout holds it under.
fn pinned_to(wanted: &str, digest: &str) -> String {
    if wanted.contains('@') {
        wanted.to_owned()
    } else {
        format!("{wanted}@{digest}")
    }
}

/// A size in bytes, for a person.
fn size(bytes: u64) -> String {
    let megabytes = bytes as f64 / 1_000_000.0;
    format!("{megabytes:.1} MB")
}

/// Copies every image this release runs into `registry`: each image the
/// packs pin, then Tenir's own last, from `repository` under this release's
/// tag, such as [`mirror::TENIR_REPOSITORY`]. It uses the
/// credentials `credentials` gives for each registry, and tells `each` how
/// each image ended. An image that fails does not stop the others. An image
/// that `layouts` holds is read from there, not from its registry. `models`
/// says whether the charter allows models.
#[allow(clippy::too_many_arguments)]
pub async fn copy_release(
    registry: &RegistryPath,
    repository: &str,
    models: bool,
    credentials: &CredentialSource,
    endpoints: &[Endpoint],
    jobs: usize,
    layouts: Option<&Layouts>,
    mut each: impl FnMut(Outcome<'_>),
) -> anyhow::Result<Report> {
    let packs = super::packs()?;
    let tenir = mirror::tenir_image(&packs, repository);
    let mut report = Report::default();
    for wanted in release(&packs, registry, repository, models) {
        let started = Instant::now();
        let tag = tag_of(&wanted, tenir.as_deref());
        let done = copy_one(
            &wanted,
            tag.as_deref(),
            credentials,
            endpoints,
            jobs,
            layouts,
        )
        .await;
        match done {
            Ok(copied) => {
                each(Outcome::Copied {
                    copied: &copied,
                    took: started.elapsed(),
                });
                if tenir.as_deref() == Some(wanted.from.as_str()) {
                    report.tenir_image = Some(copied.to.clone());
                }
                report.images.push(copied);
            }
            Err(error) => {
                each(Outcome::Failed { error: &error });
                if let CopyError::Unreadable {
                    access: Access::Denied { .. },
                    ..
                } = &error
                {
                    let host = host(&wanted.from);
                    if !report.sign_in.contains(&host) {
                        report.sign_in.push(host);
                    }
                }
                report.failed.push(Failed {
                    image: wanted.from.clone(),
                    error: error.to_string(),
                });
            }
        }
    }
    Ok(report)
}

/// One image copied into the registry, from the layouts when they hold it.
async fn copy_one(
    wanted: &mirror::Copy,
    tag: Option<&str>,
    credentials: &CredentialSource,
    endpoints: &[Endpoint],
    jobs: usize,
    layouts: Option<&Layouts>,
) -> Result<Copied, CopyError> {
    let to = target_repository(&wanted.to)?;
    let found = layouts.and_then(|l| in_layouts(l, &wanted.from, &to));
    let image = match found {
        Some(found) => pinned_to(&wanted.from, &found.digest),
        None => copy::pin(&wanted.from, credentials, endpoints).await?,
    };
    let copy = ImageCopy {
        image: &image,
        to: &to,
        tag,
        credentials,
        endpoints,
        jobs,
    };
    match found {
        Some(found) => copy::copy_from_layout(&copy, &found.layout).await,
        None => copy::copy(&copy).await,
    }
}

/// The images of the layouts in `dir`.
pub fn open_layouts(dir: &Path) -> anyhow::Result<Layouts> {
    Layouts::open(dir).with_context(|| format!("reading the image layouts in {}", dir.display()))
}

/// Exits with 0 when every image is in the registry, and 1 when any could
/// not be copied.
pub fn run(args: &CopyImages) -> anyhow::Result<ExitCode> {
    let registry = RegistryPath::parse(args.to.trim_end_matches('/'))
        .map_err(|e| anyhow::anyhow!("--to: {e}"))?;
    let repository = args.image_repository.trim_end_matches('/');
    let named = ImageRef::parse(&format!("{repository}:tag"))
        .map_err(|e| anyhow::anyhow!("--image-repository: {e}"))?;
    if named.name() != repository || repository.contains('@') {
        anyhow::bail!(
            "--image-repository {repository:?} names an image; give its repository alone, such as {}",
            mirror::TENIR_REPOSITORY
        );
    }
    let charter = args
        .charter
        .as_deref()
        .map(super::preflight::read_charter)
        .transpose()?;
    let models = charter.as_ref().is_some_and(super::serves_models);
    if args.list {
        for copy in release(&super::packs()?, &registry, repository, models) {
            println!("{} {}", copy.from, copy.to);
        }
        return Ok(ExitCode::SUCCESS);
    }
    let layouts = args.from_layouts.as_deref().map(open_layouts).transpose()?;
    let credentials = args
        .registry_config
        .clone()
        .map_or(CredentialSource::DockerConfig, CredentialSource::File);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let report = runtime.block_on(copy_release(
        &registry,
        repository,
        models,
        &credentials,
        &args.endpoint,
        args.jobs,
        layouts.as_ref(),
        |outcome| {
            if args.json {
                return;
            }
            match outcome {
                Outcome::Copied { copied, .. } if copied.already_there => match &copied.tagged {
                    Some(tag) => println!("there    {}, now tagged {tag}", copied.to),
                    None => println!("there    {}", copied.to),
                },
                Outcome::Copied { copied, took } => println!(
                    "copied   {}: {} of {} blobs, {}, in {:.1}s{}",
                    copied.to,
                    copied.copied,
                    copied.blobs,
                    size(copied.bytes_copied),
                    took.as_secs_f64(),
                    copied
                        .tagged
                        .as_deref()
                        .map(|tag| format!(", tagged {tag}"))
                        .unwrap_or_default()
                ),
                Outcome::Failed { error } => println!("failed   {error}"),
            }
        },
    ))?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        let there = report.images.iter().filter(|c| c.already_there).count();
        println!(
            "{} images: {} copied, {there} there already, {} failed.",
            report.images.len() + report.failed.len(),
            report.images.len() - there,
            report.failed.len()
        );
        if let Some(image) = &report.tenir_image {
            println!("Tenir's own image is {image}: give it to tenir install --image.");
        }
        for host in &report.sign_in {
            println!(
                "{host} refused images without your credentials for it: give them in the Docker configuration that --registry-config names, as \"auths\": {{\"{host}\": {{\"auth\": \"<base64 of user:token>\"}}}}, then run this again. What is copied already is left alone."
            );
        }
        if report.failed.iter().any(|f| tenir_s_own(&f.image)) && args.from_layouts.is_none() {
            println!("{}.", layouts_hint("--from-layouts"));
        }
    }
    Ok(if report.failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    use super::{
        Outcome, copy_release, host, in_layouts, open_layouts, pinned_to, release, tag_of,
    };
    use tenir_oci::registry::CredentialSource;
    use tenir_packs::mirror;
    use tenir_record::values::RegistryPath;

    /// The images that only models need go before Tenir's own too, which
    /// stays the last: the keeper finds the release by it.
    #[test]
    fn a_charter_that_allows_models_adds_their_images_before_tenir_s_own() {
        let packs = crate::cmd::packs().expect("the packs");
        let registry = RegistryPath::parse("localhost:5001/acme").expect("a registry path");
        let of = |models| release(&packs, &registry, mirror::TENIR_REPOSITORY, models);
        let (without, with) = (of(false), of(true));
        assert!(with.len() > without.len());
        assert!(without.iter().all(|copy| with.contains(copy)));
        assert_eq!(with.last(), without.last());
    }

    #[test]
    fn tenir_s_own_image_goes_under_the_release_the_keeper_runs_and_the_packs_images_under_none() {
        let packs = crate::cmd::packs().expect("the packs");
        let registry = RegistryPath::parse("localhost:5001/acme").expect("a registry path");
        let tenir = mirror::tenir_image(&packs, mirror::TENIR_REPOSITORY);
        let copies = release(&packs, &registry, mirror::TENIR_REPOSITORY, false);
        assert!(copies.len() > 1, "{copies:?}");
        for wanted in &copies {
            let tag = tag_of(wanted, tenir.as_deref());
            if Some(wanted.from.as_str()) == tenir.as_deref() {
                // The keeper lists the release it runs, and nothing newer.
                assert_eq!(
                    tag,
                    Some(tenir_keeper::self_update::this_release(&packs)),
                    "{wanted:?}"
                );
            } else {
                assert_eq!(tag, None, "{wanted:?}");
            }
        }
        assert!(
            copies
                .iter()
                .any(|w| Some(w.from.as_str()) == tenir.as_deref()),
            "Tenir's own image is among the copies"
        );
    }

    /// The keeper finds a new release by the tag Tenir's own image goes
    /// under, so that image goes last, once the others are in. With a
    /// credentials file that is not there, each copy ends before it reads a
    /// registry, and says which image it was, in the order of the copy.
    #[tokio::test]
    async fn tenir_s_own_image_is_copied_last() {
        let dir = tempfile::tempdir().expect("temp dir");
        let credentials = CredentialSource::File(dir.path().join("not-there.json"));
        let registry = RegistryPath::parse("localhost:5001/acme").expect("a registry path");
        let mut ended = Vec::new();
        let report = copy_release(
            &registry,
            mirror::TENIR_REPOSITORY,
            false,
            &credentials,
            &[],
            1,
            None,
            |outcome| match outcome {
                Outcome::Failed { error } => ended.push(error.to_string()),
                Outcome::Copied { copied, .. } => panic!("{copied:?} was copied"),
            },
        )
        .await
        .expect("the copy runs");
        let packs = crate::cmd::packs().expect("the packs");
        let tenir = mirror::tenir_image(&packs, mirror::TENIR_REPOSITORY).expect("Tenir's image");
        assert_eq!(
            ended.len(),
            release(&packs, &registry, mirror::TENIR_REPOSITORY, false).len()
        );
        let (last, before) = ended.split_last().expect("images");
        assert!(last.starts_with(&format!("{tenir}:")), "{last}");
        assert!(
            !before
                .iter()
                .any(|e| e.contains("ghcr.io/tenir-dev/tenir:")),
            "{before:#?}"
        );
        assert_eq!(
            report.failed.last().map(|f| f.image.as_str()),
            Some(tenir.as_str())
        );
        assert_eq!(report.tenir_image, None);
    }

    #[test]
    fn an_image_from_a_layout_goes_by_the_digest_the_layout_holds() {
        assert_eq!(
            pinned_to("ghcr.io/tenir-dev/tenir:0.7.0", "sha256:1"),
            "ghcr.io/tenir-dev/tenir:0.7.0@sha256:1"
        );
        assert_eq!(
            pinned_to(
                "ghcr.io/tenir-dev/tenir-packs/ax-server:1@sha256:2",
                "sha256:2"
            ),
            "ghcr.io/tenir-dev/tenir-packs/ax-server:1@sha256:2"
        );
    }

    #[test]
    fn tenir_s_own_image_is_in_the_layouts_for_the_repository_it_goes_to() {
        let dir = tempfile::tempdir().expect("temp dir");
        let digest = format!("sha256:{}", "a".repeat(64));
        std::fs::write(
            dir.path().join("index.json"),
            format!(r#"{{"schemaVersion":2,"manifests":[{{"digest":"{digest}"}}]}}"#),
        )
        .expect("index");
        std::fs::write(
            dir.path().join("REFERENCE"),
            format!("ghcr.io/tenir-dev/tenir:0.7.0@{digest}\n"),
        )
        .expect("reference");
        let layouts = open_layouts(dir.path()).expect("the layouts");
        let to = "registry.test:5000/acme/tenir";
        let found = |wanted: &str| in_layouts(&layouts, wanted, to).map(|i| i.digest.clone());
        assert_eq!(
            found("ghcr.io/tenir-dev/tenir:0.7.0").as_deref(),
            Some(&*digest)
        );
        assert_eq!(
            found("registry.test:5000/acme/tenir:0.7.0").as_deref(),
            Some(&*digest)
        );
        // Another release, and another repository, which may hold another
        // image under the tag.
        for other in [
            "registry.test:5000/acme/tenir:0.7.1",
            "registry.test:5000/acme/tenirs:0.7.0",
            "ghcr.io/acme/tenir:0.7.0",
        ] {
            assert_eq!(found(other), None, "{other}");
        }
    }

    #[test]
    fn an_image_s_registry_is_its_first_name_or_docker_hub() {
        assert_eq!(host("ghcr.io/tenir-dev/tenir:0.6.2"), "ghcr.io");
        assert_eq!(host("localhost:5001/acme/tenir@sha256:0"), "localhost:5001");
        assert_eq!(host("postgres:18-alpine@sha256:0"), "docker.io");
        assert_eq!(host("postgres:18-alpine@sha256:0"), "docker.io");
    }
}
