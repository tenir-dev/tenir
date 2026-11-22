// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir ensure-secret`: run by a pack's Job, inside the cluster, with an
//! account that may create that one Secret. Creates it with a random value
//! when it is missing and leaves it alone when it exists.

use std::process::ExitCode;

use anyhow::Context;
use tenir_cluster::secret::{Ensured, ensure_random_in_cluster};

#[derive(Debug, clap::Args)]
pub struct EnsureSecret {
    #[arg(long)]
    pub namespace: String,
    #[arg(long)]
    pub name: String,
    /// The key that holds the random value.
    #[arg(long)]
    pub key: String,
}

pub fn run(args: &EnsureSecret) -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let ensured = runtime
        .block_on(ensure_random_in_cluster(
            &args.namespace,
            &args.name,
            &args.key,
        ))
        .with_context(|| format!("ensuring the Secret {}/{}", args.namespace, args.name))?;
    let what = match ensured {
        Ensured::Created => "created",
        Ensured::Existed => "exists",
    };
    println!("secret {}/{} {what}", args.namespace, args.name);
    Ok(ExitCode::SUCCESS)
}
