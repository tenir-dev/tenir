// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir sample-image`: Tenir's sample agent echo, made as its build file
//! says and pushed; run by the Job that `tenir onboard` starts on the
//! cluster, with the push Secret mounted as a Docker configuration. It
//! prints one line of JSON: what it pushed, and on which base.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context as _;
use tenir_oci::registry::CredentialSource;
use tenir_oci::wrap::Endpoint;

#[derive(Debug, clap::Args)]
pub struct SampleImage {
    /// Where to push the sample, such as registry.example.com/acme/agents/echo:1.0.
    #[arg(long)]
    pub to: String,
    /// The nodes' architecture, such as amd64.
    #[arg(long)]
    pub arch: String,
    /// The Docker configuration to push with, such as a mounted
    /// kubernetes.io/dockerconfigjson Secret's.
    #[arg(long, value_name = "FILE")]
    pub registry_config: PathBuf,
    /// Where a registry is reached when not at its own name.
    #[arg(long)]
    pub endpoint: Vec<Endpoint>,
}

pub fn run(args: &SampleImage) -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let credentials = CredentialSource::File(args.registry_config.clone());
    let made = runtime.block_on(super::onboard::sample_here(
        &args.to,
        &args.arch,
        &credentials,
        &args.endpoint,
    ))?;
    println!(
        "{}",
        serde_json::json!({ "image": made.image, "base": made.base })
    );
    Ok(ExitCode::SUCCESS)
}
