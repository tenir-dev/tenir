// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir copy-images`: every image this release runs, copied into the
//! charter's registry under its digest, so that a cluster that pulls only
//! from there has them before the build reaches them. The images the packs
//! pin go by their digest. Tenir's own image is named by its tag; its digest
//! is read once, and the copy names it for `tenir install --image`.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use anyhow::Context;
use serde::Serialize;
use tenir_oci::copy::{self, Copied, ImageCopy};
use tenir_oci::registry::CredentialSource;
use tenir_oci::wrap::Endpoint;
use tenir_packs::mirror;
use tenir_record::values::{ImageRef, RegistryPath};

#[derive(Debug, clap::Args)]
pub struct CopyImages {
    /// The charter's registry path, such as localhost:5001/acme.
    #[arg(long)]
    pub to: String,
    /// Print each image and where it goes, `from to` on each line, and copy
    /// nothing.
    #[arg(long)]
    pub list: bool,
    /// Blobs copied at once.
    #[arg(long, default_value_t = copy::JOBS)]
    pub jobs: usize,
    /// A Docker configuration file with the registries' credentials. Without
    /// it, $DOCKER_CONFIG/config.json or ~/.docker/config.json.
    #[arg(long, value_name = "FILE")]
    pub registry_config: Option<PathBuf>,
    /// Reach a registry elsewhere than at its name, such as
    /// localhost:5001=http://kind-registry:5000 from inside kind.
    #[arg(long, value_name = "REGISTRY=URL")]
    pub endpoint: Vec<Endpoint>,
    /// Print the result as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Failed {
    image: String,
    error: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    images: Vec<Copied>,
    failed: Vec<Failed>,
    /// Tenir's own image in the registry, pinned by digest, for `tenir
    /// install --image`.
    #[serde(skip_serializing_if = "Option::is_none")]
    tenir_image: Option<String>,
}

/// The repository an image goes to: where the packs' tree pulls it from,
/// without its tag and digest.
fn repository(to: &str) -> anyhow::Result<String> {
    Ok(ImageRef::parse(to)
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .name()
        .to_owned())
}

/// A size in bytes, for a person.
fn size(bytes: u64) -> String {
    let megabytes = bytes as f64 / 1_000_000.0;
    format!("{megabytes:.1} MB")
}

/// Exits with 0 when every image is in the registry, and 1 when any could
/// not be copied.
pub fn run(args: &CopyImages) -> anyhow::Result<ExitCode> {
    let registry = RegistryPath::parse(args.to.trim_end_matches('/'))
        .map_err(|e| anyhow::anyhow!("--to: {e}"))?;
    let packs = super::packs()?;
    let copies = mirror::release_copies(&packs, &registry);
    if args.list {
        for copy in &copies {
            println!("{} {}", copy.from, copy.to);
        }
        return Ok(ExitCode::SUCCESS);
    }
    let credentials = args
        .registry_config
        .clone()
        .map_or(CredentialSource::DockerConfig, CredentialSource::File);
    let tenir = mirror::tenir_image(&packs);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let mut report = Report {
        images: Vec::new(),
        failed: Vec::new(),
        tenir_image: None,
    };
    for wanted in &copies {
        let started = Instant::now();
        let done = runtime.block_on(async {
            let image = copy::pin(&wanted.from, &credentials, &args.endpoint).await?;
            copy::copy(&ImageCopy {
                image: &image,
                to: &repository(&wanted.to).map_err(|e| copy::CopyError::Reference {
                    reference: wanted.to.clone(),
                    reason: e.to_string(),
                })?,
                credentials: &credentials,
                endpoints: &args.endpoint,
                jobs: args.jobs,
            })
            .await
        });
        match done {
            Ok(copied) => {
                if !args.json {
                    if copied.already_there {
                        println!("there    {}", copied.to);
                    } else {
                        println!(
                            "copied   {}: {} of {} blobs, {}, in {:.1}s",
                            copied.to,
                            copied.copied,
                            copied.blobs,
                            size(copied.bytes_copied),
                            started.elapsed().as_secs_f64()
                        );
                    }
                }
                if tenir.as_deref() == Some(wanted.from.as_str()) {
                    report.tenir_image = Some(copied.to.clone());
                }
                report.images.push(copied);
            }
            Err(error) => {
                if !args.json {
                    println!("failed   {}: {error}", wanted.from);
                }
                report.failed.push(Failed {
                    image: wanted.from.clone(),
                    error: error.to_string(),
                });
            }
        }
    }
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        let there = report.images.iter().filter(|c| c.already_there).count();
        println!(
            "{} images: {} copied, {there} there already, {} failed.",
            copies.len(),
            report.images.len() - there,
            report.failed.len()
        );
        if let Some(image) = &report.tenir_image {
            println!("Tenir's own image is {image}: give it to tenir install --image.");
        }
    }
    Ok(if report.failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
