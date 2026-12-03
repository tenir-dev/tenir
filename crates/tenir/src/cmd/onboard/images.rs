// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The step `images`: every image this release runs, copied into the
//! cluster's registry by digest, Tenir's own first, so that the cluster
//! pulls only from the registry its owners chose. An image there already is
//! left alone, so a run again copies only what is missing. With
//! `--images-from`, the images come from OCI image layouts on disk, for a
//! machine that cannot read the registries that hold them.

use std::path::Path;

use serde::{Deserialize, Serialize};
use tenir_oci::copy::JOBS;
use tenir_oci::registry::CredentialSource;
use tenir_record::values::RegistryPath;

use crate::cmd::copy_images::{self, Outcome, Report};

/// What the step leaves for the step `install`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Made {
    /// Tenir's own image in the cluster's registry, pinned by its digest,
    /// as `tenir install --image` takes it.
    pub tenir_image: String,
}

pub struct Inputs<'a> {
    /// The registry the person named, such as `ghcr.io/acme/agents`.
    pub registry: &'a str,
    /// The repository Tenir's own image is copied from, under this
    /// release's tag.
    pub repository: &'a str,
    /// What every registry is read and the person's pushed with: the
    /// Docker configuration of `--registry-auth`, read as a file alone.
    pub credentials: &'a CredentialSource,
    /// A folder of OCI image layouts the images are read from, when the
    /// person gave one: those it does not hold come from their registries.
    pub layouts: Option<&'a Path>,
    /// Says how each image ended, as it ends.
    pub say: &'a dyn Fn(&str),
}

/// How the copy ended, for the run.
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    /// Every image is in the registry.
    Done { made: Made, note: String },
    /// Registries refused images for want of the person's credentials, and
    /// nothing else failed: what the person does before a run again.
    Waits(String),
}

/// Copies the release into the cluster's registry, with the credentials of
/// the person's file for the registries it reads and the one it pushes to.
pub async fn make(inputs: &Inputs<'_>) -> anyhow::Result<Ended> {
    let registry = RegistryPath::parse(inputs.registry)
        .map_err(|e| anyhow::anyhow!("the cluster's registry: {e}"))?;
    let layouts = inputs.layouts.map(copy_images::open_layouts).transpose()?;
    let report = copy_images::copy_release(
        &registry,
        inputs.repository,
        inputs.credentials,
        &[],
        JOBS,
        layouts.as_ref(),
        |outcome| {
            (inputs.say)(&said(&outcome));
        },
    )
    .await?;
    ended(&report)
}

/// One line for an image, as it ends.
fn said(outcome: &Outcome<'_>) -> String {
    match outcome {
        Outcome::Copied { copied, .. } if copied.already_there => {
            format!("{} is there already", copied.to)
        }
        Outcome::Copied { copied, took } => format!(
            "copied {}: {} of {} blobs, {:.1} MB, in {:.1}s",
            copied.to,
            copied.copied,
            copied.blobs,
            copied.bytes_copied as f64 / 1_000_000.0,
            took.as_secs_f64()
        ),
        Outcome::Failed { error } => format!("not copied: {error}"),
    }
}

/// The registry an image is read from: its first name when that names a
/// host, else Docker Hub.
fn host(image: &str) -> &str {
    match image.split_once('/') {
        Some((first, _)) if first.contains(['.', ':']) || first == "localhost" => first,
        _ => "docker.io",
    }
}

/// The step's end, from what the copy reported.
pub fn ended(report: &Report) -> anyhow::Result<Ended> {
    let copied = report.images.len();
    let all = copied + report.failed.len();
    if report.failed.is_empty() {
        let Some(tenir_image) = report.tenir_image.clone() else {
            anyhow::bail!(
                "this build's packs name no image of Tenir's own, so there is nothing to install"
            );
        };
        let there = report.images.iter().filter(|c| c.already_there).count();
        return Ok(Ended::Done {
            note: format!(
                "{all} images: {} copied, {there} there already; Tenir's own is {tenir_image}",
                copied - there
            ),
            made: Made { tenir_image },
        });
    }
    let sign_in: Vec<String> = report
        .sign_in
        .iter()
        .map(|host| {
            format!(
                "give {host}'s credentials in the Docker configuration that --registry-auth names"
            )
        })
        .collect();
    let others: Vec<&str> = report
        .failed
        .iter()
        .filter(|f| !report.sign_in.iter().any(|h| h == host(&f.image)))
        .map(|f| f.error.as_str())
        .collect();
    let failed = report.failed.len();
    let files = if report
        .failed
        .iter()
        .any(|f| copy_images::tenir_s_own(&f.image))
    {
        format!(" {}.", copy_images::layouts_hint("--images-from"))
    } else {
        String::new()
    };
    if others.is_empty() {
        return Ok(Ended::Waits(format!(
            "{failed} of {all} images were refused without your credentials for their registry: {}, then run tenir onboard again. Tenir reads that file alone, never a credential helper or the keychain. The {copied} in the registry already are left alone.{files}",
            sign_in.join("; ")
        )));
    }
    let mut why = format!(
        "{failed} of {all} images could not be copied: {}",
        others.join("; ")
    );
    if !sign_in.is_empty() {
        why.push_str(&format!(". Also {}", sign_in.join("; ")));
    }
    anyhow::bail!(why)
}

#[cfg(test)]
mod tests {
    use tenir_oci::copy::Copied;

    use super::*;
    use crate::cmd::copy_images::Failed;

    fn copied(to: &str, there: bool) -> Copied {
        Copied {
            from: format!("ghcr.io/tenir-dev/{to}"),
            to: format!("localhost:5001/tenir/{to}"),
            digest: "sha256:0".to_owned(),
            already_there: there,
            manifests: 1,
            blobs: 3,
            copied: if there { 0 } else { 3 },
            bytes_copied: if there { 0 } else { 2_000_000 },
            tagged: None,
        }
    }

    fn failed(image: &str) -> Failed {
        Failed {
            image: image.to_owned(),
            error: format!("{image}: the registry did not give it"),
        }
    }

    #[test]
    fn every_image_in_the_registry_keeps_tenir_s_own_for_the_install() {
        let report = Report {
            images: vec![copied("tenir", false), copied("redis", true)],
            tenir_image: Some("localhost:5001/tenir/tenir:0.6.2@sha256:1".to_owned()),
            ..Report::default()
        };
        assert_eq!(
            ended(&report).expect("done"),
            Ended::Done {
                made: Made {
                    tenir_image: "localhost:5001/tenir/tenir:0.6.2@sha256:1".to_owned()
                },
                note: "2 images: 1 copied, 1 there already; Tenir's own is localhost:5001/tenir/tenir:0.6.2@sha256:1".to_owned(),
            }
        );
    }

    #[test]
    fn a_release_without_tenir_s_own_image_cannot_be_installed() {
        let report = Report {
            images: vec![copied("redis", true)],
            ..Report::default()
        };
        let error = ended(&report).expect_err("no image of Tenir's own");
        assert!(error.to_string().contains("nothing to install"), "{error}");
    }

    #[test]
    fn refusals_for_want_of_a_sign_in_wait_with_the_file_to_give() {
        let report = Report {
            images: vec![copied("redis", true)],
            failed: vec![
                failed("ghcr.io/tenir-dev/tenir:0.6.2"),
                failed("ghcr.io/tenir-dev/ax-server@sha256:2"),
            ],
            sign_in: vec!["ghcr.io".to_owned()],
            ..Report::default()
        };
        assert_eq!(
            ended(&report).expect("waits"),
            Ended::Waits(format!(
                "2 of 3 images were refused without your credentials for their registry: give ghcr.io's credentials in the Docker configuration that --registry-auth names, then run tenir onboard again. Tenir reads that file alone, never a credential helper or the keychain. The 1 in the registry already are left alone. Tenir's own images can be read as files instead: download the release's images, `gh run download --repo tenir-dev/tenir --name tenir-images-{v} --dir tenir-images`, and give that folder to --images-from.",
                v = env!("CARGO_PKG_VERSION")
            ))
        );
    }

    #[test]
    fn any_other_failure_fails_the_step_and_still_names_the_sign_in() {
        let report = Report {
            failed: vec![
                failed("ghcr.io/tenir-dev/tenir:0.6.2"),
                failed("redis:8@sha256:3"),
            ],
            sign_in: vec!["ghcr.io".to_owned()],
            ..Report::default()
        };
        let error = ended(&report).expect_err("fails").to_string();
        assert_eq!(
            error,
            "2 of 2 images could not be copied: redis:8@sha256:3: the registry did not give it. Also give ghcr.io's credentials in the Docker configuration that --registry-auth names"
        );
    }

    #[test]
    fn an_image_s_registry_is_its_first_name_or_docker_hub() {
        assert_eq!(host("ghcr.io/tenir-dev/tenir:0.6.2"), "ghcr.io");
        assert_eq!(host("localhost:5001/acme/tenir@sha256:0"), "localhost:5001");
        assert_eq!(host("postgres:18-alpine@sha256:0"), "docker.io");
        assert_eq!(host("postgres:18-alpine@sha256:0"), "docker.io");
    }
}
