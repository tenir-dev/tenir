// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir wrap` appends the pack's runner layer to an owner's image without
//! a build and pushes the result to the charter's registry; the keeper runs
//! it as a Job that holds the push credential. `tenir check-wrap` checks that
//! a wrapped image is its original plus exactly that layer, reading only
//! manifests and configs. `tenir stage` copies an agent's image into the
//! charter's registry by its digest, with nothing added: an agent's image is
//! never wrapped. The keeper runs it as a Job too.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use tenir_oci::check::{self, Check};
use tenir_oci::registry::CredentialSource;
use tenir_oci::wrap::{self, Endpoint, Wrap as Request};

use super::exit::OrUnread as _;

#[derive(Debug, clap::Args)]
pub struct Wrap {
    /// The owner's image, such as ghcr.io/acme/agent:1.4.
    pub image: String,
    /// The runner layer's artifact: the pack's runnerLayer image, or its copy in the charter's registry.
    #[arg(long)]
    pub runner: String,
    /// The charter's registry path to push to, such as ghcr.io/acme/tenir.
    #[arg(long)]
    pub to: String,
    #[command(flatten)]
    pub common: Common,
}

#[derive(Debug, clap::Args)]
pub struct Stage {
    /// The owner's image, such as ghcr.io/acme/release-helper:1.4.
    pub image: String,
    /// The charter's registry path to copy to, such as ghcr.io/acme/tenir.
    #[arg(long)]
    pub to: String,
    #[command(flatten)]
    pub common: Common,
}

#[derive(Debug, clap::Args)]
pub struct CheckWrap {
    /// The wrapped image.
    pub wrapped: String,
    /// The owner's image it was made from.
    #[arg(long)]
    pub original: String,
    /// The runner layer's artifact it was made with.
    #[arg(long)]
    pub runner: String,
    #[command(flatten)]
    pub common: Common,
}

#[derive(Debug, clap::Args)]
pub struct Common {
    /// The cluster's node architecture, such as arm64. Without it, this machine's.
    #[arg(long)]
    pub arch: Option<String>,
    /// A Docker configuration file with the registries' credentials. Without
    /// it, $DOCKER_CONFIG/config.json or ~/.docker/config.json, read as a file:
    /// an entry left to a credential helper is refused.
    #[arg(long, value_name = "FILE")]
    pub registry_config: Option<PathBuf>,
    /// Reach a registry elsewhere than at its name, as the nodes' containerd
    /// does, such as localhost:5001=http://kind-registry:5000 in kind.
    #[arg(long, value_name = "REGISTRY=URL")]
    pub endpoint: Vec<Endpoint>,
    /// Print the result as JSON.
    #[arg(long)]
    pub json: bool,
}

impl Common {
    fn architecture(&self) -> String {
        self.arch.clone().unwrap_or_else(|| {
            match std::env::consts::ARCH {
                "x86_64" => "amd64",
                "aarch64" => "arm64",
                other => other,
            }
            .to_owned()
        })
    }

    fn credentials(&self) -> CredentialSource {
        self.registry_config
            .clone()
            .map_or(CredentialSource::DockerConfig, CredentialSource::File)
    }
}

fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")
}

pub fn run(args: &Wrap) -> anyhow::Result<ExitCode> {
    let (architecture, credentials) = (args.common.architecture(), args.common.credentials());
    let wrapped = runtime()?
        .block_on(wrap::wrap(&Request {
            image: &args.image,
            runner: &args.runner,
            to: &args.to,
            architecture: &architecture,
            credentials: &credentials,
            endpoints: &args.common.endpoint,
        }))
        .with_context(|| format!("wrapping {}", args.image))?;
    if args.common.json {
        println!("{}", serde_json::to_string_pretty(&wrapped)?);
    } else {
        println!("{}", wrapped.wrapped);
        eprintln!(
            "{} plus the runner layer {}; {} copied",
            wrapped.original,
            wrapped.layer,
            match wrapped.copied {
                1 => "1 blob".to_owned(),
                n => format!("{n} blobs"),
            }
        );
    }
    Ok(ExitCode::SUCCESS)
}

pub fn run_stage(args: &Stage) -> anyhow::Result<ExitCode> {
    let (architecture, credentials) = (args.common.architecture(), args.common.credentials());
    let staged = runtime()?
        .block_on(tenir_oci::stage(&tenir_oci::Stage {
            image: &args.image,
            to: &args.to,
            architecture: &architecture,
            credentials: &credentials,
            endpoints: &args.common.endpoint,
        }))
        .map_err(|e| match e {
            // It names the image and the registry already.
            tenir_oci::StageError::Missing { .. } => anyhow::Error::new(e),
            e => anyhow::Error::new(e).context(format!("staging {}", args.image)),
        })?;
    if args.common.json {
        println!("{}", serde_json::to_string_pretty(&staged)?);
    } else {
        println!("{}", staged.staged);
        eprintln!(
            "{} as it is; {} copied",
            staged.original,
            match staged.copied {
                1 => "1 blob".to_owned(),
                n => format!("{n} blobs"),
            }
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// Exits with 0 when the image is its original plus the runner layer, 1
/// when it is not, and 66 when an image cannot be read.
pub fn run_check(args: &CheckWrap) -> anyhow::Result<ExitCode> {
    judge(args).or_unread()
}

fn judge(args: &CheckWrap) -> anyhow::Result<ExitCode> {
    let (architecture, credentials) = (args.common.architecture(), args.common.credentials());
    let report = runtime()?
        .block_on(check::check(&Check {
            wrapped: &args.wrapped,
            original: &args.original,
            runner: &args.runner,
            architecture: &architecture,
            credentials: &credentials,
            endpoints: &args.common.endpoint,
        }))
        .with_context(|| format!("checking {}", args.wrapped))?;
    if args.common.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if report.holds() {
        println!(
            "{} is {} plus the runner layer {}",
            report.wrapped, report.original, report.layer
        );
    } else {
        println!(
            "{} is not {} plus exactly the runner layer {}:",
            report.wrapped, report.original, report.layer
        );
        for difference in &report.differences {
            println!("  - {difference}");
        }
    }
    Ok(if report.holds() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(super::exit::FAILED)
    })
}
