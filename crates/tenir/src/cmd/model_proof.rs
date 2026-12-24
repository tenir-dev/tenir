// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir model-proof`: measures a version of a model, in the Job that
//! `tenir_packs::render::model_proof::proof_job` makes. The work is
//! [`tenir_keeper::model::proof`]'s. This gives it what the Job mounts and the
//! signal to stop, and says how it ended.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context as _;
use tenir_keeper::model::proof::{Asked, Failed, Kind, Said, run as prove};
use tenir_packs::render::model_proof::{DOOR_CA, Plan, TOKEN_DIR, TOKEN_FILE};

/// Where Kubernetes takes a container's termination message from.
const TERMINATION_LOG: &str = "/dev/termination-log";

#[derive(Debug, Clone, clap::Args)]
pub struct ModelProof {
    /// The version to call: `<team>/<model>@<id>`.
    #[arg(long)]
    pub version: String,
    /// What to send, as JSON.
    #[arg(long)]
    pub plan: String,
    /// The folder that is shared with the load generator.
    #[arg(long, default_value = tenir_packs::render::model_proof::WORK_DIR)]
    pub work: PathBuf,
    /// The folder with the token for the models' door.
    #[arg(long, default_value = TOKEN_DIR)]
    pub token: PathBuf,
    /// Where the load generator finds the model's tokenizer.
    #[arg(long, default_value = tenir_packs::render::model_proof::TOKENIZER_DIR)]
    pub tokenizer: String,
}

pub fn run(args: &ModelProof) -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let ended = runtime.block_on(async {
        let stop = super::stopped();
        tokio::select! {
            ended = proved(args) => ended,
            () = stop => Err(Failed::stopped()),
        }
    });
    let (said, exit) = match ended {
        Ok(done) => (done, ExitCode::SUCCESS),
        Err(failed) => {
            let exit = ExitCode::from(failed.kind.exit());
            (Said::Failed(failed), exit)
        }
    };
    // The file is there where Kubernetes runs this, and nowhere else.
    let message = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(TERMINATION_LOG);
    let _ = message.and_then(|mut file| file.write_all(said.message().as_bytes()));
    println!("{}", said.line());
    Ok(exit)
}

async fn proved(args: &ModelProof) -> Result<Said, Failed> {
    let plan: Plan = serde_json::from_str(&args.plan).map_err(|e| Failed {
        kind: Kind::Arguments,
        why: format!("the plan cannot be read: {e}"),
    })?;
    let asked = Asked {
        version: &args.version,
        plan: &plan,
        work: &args.work,
        token: &args.token.join(TOKEN_FILE),
        tokenizer: &args.tokenizer,
        door_ca: &std::env::var(DOOR_CA).unwrap_or_default(),
    };
    prove(asked, |line| println!("{line}"))
        .await
        .map(Said::Done)
}
