// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir model-fetch`: puts a model's files into its volume, in the Job that
//! `tenir_packs::render::model_fetch::fetch_job` makes. The work is
//! [`tenir_keeper::model::fetch`]'s. This gives it the token and the signal to
//! stop, and says how it ended.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context as _;
use tenir_keeper::model::fetch::{self, Asked, Failed};

/// Where Kubernetes takes a container's termination message from.
const TERMINATION_LOG: &str = "/dev/termination-log";
/// The key of the Hugging Face token in the Job's environment. It is no flag:
/// help shows what a flag is set to.
const TOKEN: &str = "HF_TOKEN";
/// How long a write under way may take to end once the fetch has.
const LAST_WRITE_WITHIN: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, clap::Args)]
pub struct ModelFetch {
    /// Where the model is: `hf://<owner>/<model>:<commit>`.
    #[arg(long)]
    pub source: String,
    /// The folder of the volume to fetch into: `/checkpoints/<folder>`.
    #[arg(long)]
    pub into: String,
    /// A folder of the volume to keep. Every other one that Tenir fetched
    /// into is removed.
    #[arg(long)]
    pub keep: Vec<String>,
    /// Where the volume is mounted.
    #[arg(long, default_value = tenir_packs::render::model_fetch::FETCH_DIR)]
    pub volume: PathBuf,
}

pub fn run(args: &ModelFetch) -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    // One that is no text is no token either, and is refused as one.
    let token = std::env::var_os(TOKEN).map(|t| t.to_string_lossy().into_owned());
    let ended = runtime.block_on(async {
        let stop = super::stopped();
        let asked = Asked {
            source: &args.source,
            into: &args.into,
            keep: &args.keep,
            volume: &args.volume,
            token: token.as_deref(),
        };
        tokio::select! {
            ended = fetch::fetch(asked, |line| println!("{line}")) => ended,
            () = stop => Err(Failed::stopped()),
        }
    });
    runtime.shutdown_timeout(LAST_WRITE_WITHIN);
    let Err(failed) = ended else {
        return Ok(ExitCode::SUCCESS);
    };
    let line = failed.line();
    // The file is there where Kubernetes runs this, and nowhere else.
    let message = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(TERMINATION_LOG);
    let _ = message.and_then(|mut file| file.write_all(line.as_bytes()));
    println!("{line}");
    Ok(ExitCode::from(failed.kind.exit()))
}
