// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The `tenir` command line.

// The commands' help is written in doc comments, where `<team>/<name>` is a
// placeholder the user fills in, not HTML.
#![allow(rustdoc::invalid_html_tags)]

use std::process::ExitCode;

use clap::{Parser, Subcommand};

mod cmd;

/// Tenir builds, runs and keeps an open platform for AI agents on Kubernetes.
#[derive(Debug, Parser)]
#[command(name = "tenir", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Accept a drafted workload: commit Tenir's draft, approve and merge it, in your name.
    Accept(cmd::accept::Accept),
    /// Answer a decision in your name, in a pull request of yours.
    Decide(cmd::decide::Decide),
    /// Declare an image as a team's workload, in a pull request in your name.
    Declare(cmd::declare::Declare),
    /// The release the gate judges a change with: the newest of the one
    /// given and those the record's platform files name at each revision.
    Follows(cmd::follows::Follows),
    /// The commit each change under way began from, at a revision.
    Starts(cmd::starts::Starts),
    /// Write the starting files of a record repository.
    Init(cmd::init::InitCommand),
    /// Print the bootstrap manifests that start Tenir on a cluster, or apply them.
    Install(cmd::install::InstallCommand),
    /// Stop every change Tenir makes to a cluster, in your name; ops only.
    Hold(cmd::pin::Hold),
    /// Run the keeper, inside the cluster.
    Keeper(cmd::keeper::Keeper),
    /// Take your own cluster and registry, with a signed-in gh, to a task
    /// that Tenir keeps; `discover` first, which only reads.
    Onboard(cmd::onboard::Onboard),
    /// Keep a component at a version, in your name; ops only.
    Pin(cmd::pin::Pin),
    /// Read what a cluster offers and judge it against what every pack needs.
    Preflight(cmd::preflight::Preflight),
    /// Let Tenir change a held cluster again, in your name; ops only.
    Release(cmd::pin::Hold),
    /// Render a cluster's generated tree from a record.
    Render(cmd::render::Render),
    /// Retire a workload, in your name; Tenir takes it off the platform.
    Retire(cmd::retire::Retire),
    /// Sign in through the `tenir` GitHub App's device flow.
    Login(cmd::login::Login),
    /// Sign out: remove the sign-in this machine keeps.
    Logout,
    /// Who this machine is signed in as.
    Whoami,
    /// Start a run of a workload, through the keeper.
    Run(cmd::run::Run),
    /// List a workload's recent runs and their results, through the keeper.
    Runs(cmd::run::Runs),
    /// Show the platform, or one workload's card, state, runs and decisions,
    /// through the keeper.
    Status(cmd::status::Status),
    /// Check a change to a record repository against its charter.
    Verify(cmd::verify::Verify),
    /// Answer questions put to Tenir in Slack, with a model, inside the
    /// cluster.
    Agent(cmd::agent::Agent),
    /// Run Tenir's Slack process, inside the cluster; or print the manifest
    /// to create Tenir's Slack app from.
    Slack(cmd::slack::Slack),
    /// Run Tenir's console, inside the cluster: the pages where whoever can
    /// read the record signs in with GitHub and sees what Tenir keeps.
    Console(cmd::console::Console),
    /// Append the runner layer to an owner's image and push the result.
    Wrap(cmd::wrap::Wrap),
    /// Check that a wrapped image is its original plus exactly the runner layer.
    CheckWrap(cmd::wrap::CheckWrap),
    /// Copy every image this release runs into the charter's registry, by digest.
    CopyImages(cmd::copy_images::CopyImages),
    /// Create a Secret with a random value when it is missing; run by a
    /// pack's Job.
    #[command(hide = true)]
    EnsureSecret(cmd::ensure_secret::EnsureSecret),
    /// Make Tenir's sample agent and push it; run by the Job that onboarding
    /// starts on the cluster.
    #[command(hide = true)]
    SampleImage(cmd::sample_image::SampleImage),
    /// Run a workload's task once; run by the workload's Job.
    #[command(hide = true)]
    RunDriver(cmd::run_driver::RunDriver),
    /// Run a team's session driver, inside the cluster: it creates the
    /// templates and sessions of the team's agents in Agent Substrate.
    #[command(hide = true)]
    SessionDriver(cmd::session_driver::SessionDriver),
    /// Serve the API server's signing keys to the door's Envoy, beside it in
    /// the door's own pod; nothing else.
    #[command(hide = true)]
    KeyRelay(cmd::key_relay::KeyRelay),
    /// Restart a Deployment for a reason; run by the Job that follows a
    /// change of the credential provider's policy.
    #[command(hide = true)]
    RestartDeployment(cmd::restart::RestartDeployment),
    /// Run one engine job, in its pod: the keeper starts it.
    #[command(hide = true)]
    EngineJob(cmd::engine_job::EngineJob),
}

/// The exit status of a command line that does not parse.
const USAGE: u8 = 64;

fn main() -> ExitCode {
    // reqwest is built without a crypto provider of its own; ring is the
    // workspace's only one.
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    // A command line that does not parse exits with 64, as sysexits' EX_USAGE,
    // so that 2 means only that a command waits on a person; help and the
    // version exit with 0.
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            let usage = e.use_stderr();
            let _ = e.print();
            return ExitCode::from(if usage { USAGE } else { 0 });
        }
    };
    let result = match cli.command {
        None => {
            println!("tenir {}", env!("CARGO_PKG_VERSION"));
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Accept(args)) => cmd::accept::run(&args),
        Some(Command::Decide(args)) => cmd::decide::run(&args),
        Some(Command::Declare(args)) => cmd::declare::run(&args),
        Some(Command::Init(args)) => cmd::init::run(&args),
        Some(Command::Install(args)) => cmd::install::run(&args),
        Some(Command::Hold(args)) => cmd::pin::hold(&args),
        Some(Command::Keeper(args)) => cmd::keeper::run(&args),
        Some(Command::Onboard(args)) => cmd::onboard::run(&args),
        Some(Command::Pin(args)) => cmd::pin::pin(&args),
        Some(Command::Release(args)) => cmd::pin::release(&args),
        Some(Command::Preflight(args)) => cmd::preflight::run(&args),
        Some(Command::Render(args)) => cmd::render::run(&args),
        Some(Command::Retire(args)) => cmd::retire::run(&args),
        Some(Command::Login(args)) => cmd::login::run(&args),
        Some(Command::Logout) => cmd::login::logout(),
        Some(Command::Whoami) => cmd::login::whoami(),
        Some(Command::Run(args)) => cmd::run::run(&args),
        Some(Command::Runs(args)) => cmd::run::runs(&args),
        Some(Command::Status(args)) => cmd::status::run(&args),
        Some(Command::Verify(args)) => cmd::verify::run(&args),
        Some(Command::Slack(args)) => cmd::slack::run(&args),
        Some(Command::Console(args)) => cmd::console::run(&args),
        Some(Command::Agent(args)) => cmd::agent::run(&args),
        Some(Command::Follows(args)) => cmd::follows::run(&args),
        Some(Command::Starts(args)) => cmd::starts::run(&args),
        Some(Command::Wrap(args)) => cmd::wrap::run(&args),
        Some(Command::SampleImage(args)) => cmd::sample_image::run(&args),
        Some(Command::CopyImages(args)) => cmd::copy_images::run(&args),
        Some(Command::CheckWrap(args)) => cmd::wrap::run_check(&args),
        Some(Command::EnsureSecret(args)) => cmd::ensure_secret::run(&args),
        Some(Command::RunDriver(args)) => cmd::run_driver::run(&args),
        Some(Command::SessionDriver(args)) => cmd::session_driver::run(&args),
        Some(Command::KeyRelay(args)) => cmd::key_relay::run(&args),
        Some(Command::RestartDeployment(args)) => cmd::restart::run(&args),
        Some(Command::EngineJob(args)) => cmd::engine_job::run(&args),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("tenir: {e:#}");
            ExitCode::from(2)
        }
    }
}
