// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir engine-job`: one engine job, in its pod. It reads its evidence
//! from the keeper with the token it was given, runs the job's agent on the
//! model, and hands the answer back with the same token. The keeper
//! validates the answer; the pod has no cluster rights.

use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, bail};
use tenir_engine::adk::Adk;
use tenir_engine::{Engine, Job, Limits, Output};

#[derive(Debug, clap::Args)]
pub struct EngineJob {
    /// The keeper, as the pod reaches it.
    #[arg(long)]
    pub keeper: String,
    /// The job's id, which the keeper gave its pod.
    #[arg(long)]
    pub job: String,
    #[arg(long, default_value_t = 8)]
    pub turns: u32,
    #[arg(long, default_value_t = 20_000)]
    pub tokens: u32,
    #[arg(long, default_value_t = 120)]
    pub seconds: u64,
    /// The job's token, valid for this job only.
    #[arg(long, env = "TENIR_ENGINE_TOKEN", hide_env_values = true)]
    pub token: String,
    /// The model's key.
    #[arg(long, env = "TENIR_ENGINE_KEY", hide_env_values = true)]
    pub key: String,
    /// The model's OpenAI-compatible endpoint.
    #[arg(long, env = "TENIR_ENGINE_URL")]
    pub url: String,
    #[arg(long, env = "TENIR_ENGINE_MODEL")]
    pub model: String,
    /// `openai` for any endpoint that speaks OpenAI's API, or `anthropic`.
    #[arg(long, env = "TENIR_ENGINE_PROVIDER", default_value = "")]
    pub provider: String,
}

/// The job's document, without the tag that names the job.
fn document(output: &Output) -> serde_json::Result<String> {
    match output {
        Output::Draft(d) => serde_json::to_string(d),
        Output::Explain(e) => serde_json::to_string(e),
        Output::WordDecision(d) => serde_json::to_string(d),
        Output::ProposePatch(p) => serde_json::to_string(p),
    }
}

pub fn run(args: &EngineJob) -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    runtime.block_on(async {
        // The keeper and the model each answer within their time.
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(300))
            .build()
            .context("the engine Job's client")?;
        let at = format!(
            "{}/engine/jobs/{}",
            args.keeper.trim_end_matches('/'),
            args.job
        );
        let job: Job = client
            .get(&at)
            .bearer_auth(&args.token)
            .send()
            .await
            .with_context(|| format!("reaching the keeper at {at}"))?
            .error_for_status()?
            .json()
            .await
            .context("reading the job's evidence")?;
        let provider = tenir_engine::adk::Provider::parse(&args.provider)?;
        let engine = Adk::with(provider, &args.key, &args.url, &args.model)?;
        let limits = Limits {
            turns: args.turns,
            tokens: args.tokens,
            time: Duration::from_secs(args.seconds),
        };
        let Some(output) = engine.run(&job, limits).await? else {
            bail!("the engine gave no answer");
        };
        client
            .post(format!("{at}/answer"))
            .bearer_auth(&args.token)
            .body(document(&output)?)
            .send()
            .await
            .context("handing the answer to the keeper")?
            .error_for_status()?;
        println!("{} answered the {} job", args.job, job.name());
        Ok(ExitCode::SUCCESS)
    })
}
