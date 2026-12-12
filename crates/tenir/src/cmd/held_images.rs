// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir held-images`: whether a registry holds images, each pinned by
//! digest, as a Docker configuration's credentials read it; run by the Job
//! that `tenir onboard`'s step `images` starts on the cluster, with the
//! registry's read Secret mounted. It prints one line of JSON: the images
//! the registry lacks, and those it could not be asked about, with why.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context as _;
use tenir_oci::registry::{Access, CredentialSource};
use tenir_oci::wrap::Endpoint;

use super::onboard::{Held, Unread};

#[derive(Debug, clap::Args)]
pub struct HeldImages {
    /// The images, each pinned by digest.
    pub images: Vec<String>,
    /// The Docker configuration to read with, such as a mounted
    /// kubernetes.io/dockerconfigjson Secret's.
    #[arg(long, value_name = "FILE")]
    pub registry_config: PathBuf,
    /// Where a registry is reached when not at its own name.
    #[arg(long)]
    pub endpoint: Vec<Endpoint>,
}

pub fn run(args: &HeldImages) -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let credentials = CredentialSource::File(args.registry_config.clone());
    let held = runtime.block_on(async {
        let mut held = Held::default();
        for image in &args.images {
            match tenir_oci::copy::held(image, &credentials, &args.endpoint).await {
                Access::Allowed { .. } => held.there += 1,
                Access::Missing => held.missing.push(image.clone()),
                Access::Denied { reason }
                | Access::Unreachable { reason }
                | Access::Failed { reason } => held.unread.push(Unread {
                    image: image.clone(),
                    why: reason,
                }),
            }
        }
        held
    });
    println!("{}", serde_json::to_string(&held)?);
    Ok(ExitCode::SUCCESS)
}
