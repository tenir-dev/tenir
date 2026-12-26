// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The `tenir` command line.

// The commands' help is written in doc comments, where `<team>/<name>` is a
// placeholder the user fills in, not HTML.
#![allow(rustdoc::invalid_html_tags)]

use std::fmt::Write as _;
use std::process::ExitCode;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

mod cmd;

/// Tenir builds, runs and keeps an open platform for AI agents on Kubernetes.
#[derive(Debug, Parser)]
#[command(name = "tenir", version, about, after_help = START)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

/// What help ends with: where a person starts, and where each command's
/// flags are.
const START: &str = "\
Start with `tenir onboard discover`: it only reads, and prints the plan.
`tenir help <command>` shows a command's flags, and an example for most.
The quickstart: https://github.com/tenir-dev/tenir/blob/main/docs/quickstart.md";

/// The headings that `tenir --help` lists the commands under, in the order a
/// person meets them. Every command that help shows is under one of them; a
/// test holds that. The commands hidden from help are the ones Tenir's own
/// Jobs and pods run.
const GROUPS: &[(&str, &[&str])] = &[
    (
        "Start here",
        &["onboard", "preflight", "login", "logout", "whoami", "use"],
    ),
    (
        "Every day",
        &[
            "declare", "accept", "status", "run", "runs", "decide", "retire",
        ],
    ),
    ("Ops", &["hold", "release", "pin", "copy-images"]),
    (
        "The gate, and each step by hand",
        &[
            "init",
            "install",
            "verify",
            "render",
            "follows",
            "starts",
            "wrap",
            "check-wrap",
            "stage",
        ],
    ),
    (
        "Inside the cluster",
        &["keeper", "agent", "slack", "console"],
    ),
];

/// The command line, with help that lists the commands under [`GROUPS`].
/// clap lists every subcommand under one heading, so the list is written
/// here, from each command's own description, in clap's styles.
fn command() -> clap::Command {
    let command = Cli::command();
    let styles = command.get_styles().clone();
    let (header, literal) = (styles.get_header(), styles.get_literal());
    let width = GROUPS
        .iter()
        .flat_map(|(_, names)| names.iter())
        .map(|name| name.len())
        .max()
        .unwrap_or_default();
    let mut commands = String::new();
    for (heading, names) in GROUPS {
        let _ = writeln!(commands, "{header}{heading}:{header:#}");
        for name in *names {
            let about = command
                .find_subcommand(name)
                .and_then(clap::Command::get_about)
                .map(ToString::to_string)
                .unwrap_or_default();
            let _ = writeln!(commands, "  {literal}{name:width$}{literal:#}  {about}");
        }
        commands.push('\n');
    }
    command.help_template(format!(
        "{{about-with-newline}}\n{{usage-heading}} {{usage}}\n\n{commands}{header}Options:{header:#}\n{{options}}{{after-help}}"
    ))
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Accept a drafted workload: commit Tenir's draft, approve and merge it, in your name.
    #[command(after_help = "Example:\n  tenir accept growth/notes-agent")]
    Accept(cmd::accept::Accept),
    /// Answer a decision in your name, in a pull request of yours.
    #[command(after_help = "Example:\n  tenir decide upgrade-ax-28c414720e32-prove-check retry")]
    Decide(cmd::decide::Decide),
    /// Declare an image as a team's workload, in a pull request in your name.
    #[command(
        after_help = "Examples:\n  tenir declare ghcr.io/acme/notes-agent:1.0 --team growth\n  tenir declare ghcr.io/acme/notes-agent:1.0 --team growth --dry-run"
    )]
    Declare(cmd::declare::Declare),
    /// The release the gate judges a change with: the newest of the one
    /// given and those the record's platform files name at each revision.
    Follows(cmd::follows::Follows),
    /// The commit each change under way began from, at a revision.
    Starts(cmd::starts::Starts),
    /// Write the starting files of a record repository.
    Init(cmd::init::InitCommand),
    /// Print the bootstrap manifests that start Tenir on a cluster, or apply them.
    #[command(
        after_help = "Examples:\n  tenir install --cluster lab --record acme/record\n  tenir install --cluster lab --record acme/record --apply --context lab\n  tenir install --cluster lab --uninstall"
    )]
    Install(cmd::install::InstallCommand),
    /// Stop every change Tenir makes to a cluster, in your name; ops only.
    #[command(after_help = "Example:\n  tenir hold --cluster lab")]
    Hold(cmd::pin::Hold),
    /// Run the keeper, inside the cluster.
    Keeper(cmd::keeper::Keeper),
    /// Take your own cluster and registry, with a signed-in gh, to a task
    /// that Tenir keeps; `discover` first, which only reads.
    #[command(
        after_help = "Examples:\n  tenir onboard discover --context lab --registry registry.example.com/acme/agents\n  tenir onboard --context lab --registry registry.example.com/acme/agents --snapshot-setting storage.snapshotLocation=s3://acme-snapshots/ --snapshot-secret snapshot-keys\n  tenir onboard\n\nThe last one goes on from the step after the last one done, with what you chose before."
    )]
    Onboard(Box<cmd::onboard::Onboard>),
    /// Keep a component at a version, in your name; ops only.
    #[command(
        after_help = "Example:\n  tenir pin ax 28c414720e32 --cluster lab --until 2027-01-31"
    )]
    Pin(cmd::pin::Pin),
    /// Read what a cluster offers and judge it against what the platform needs.
    #[command(
        after_help = "Example:\n  tenir preflight --context lab --registry registry.example.com/acme/agents"
    )]
    Preflight(cmd::preflight::Preflight),
    /// Let Tenir change a held cluster again, in your name; ops only.
    #[command(after_help = "Example:\n  tenir release --cluster lab")]
    Release(cmd::pin::Hold),
    /// Render a cluster's generated tree from a record.
    Render(cmd::render::Render),
    /// Retire a workload, in your name; a placed agent that serves is not taken off yet.
    #[command(after_help = "Example:\n  tenir retire growth/notes-agent")]
    Retire(cmd::retire::Retire),
    /// Sign in through the `tenir` GitHub App's device flow.
    #[command(after_help = "Example:\n  tenir login")]
    Login(cmd::login::Login),
    /// Sign out: remove the sign-ins this machine keeps, or one cluster's.
    Logout(cmd::login::Logout),
    /// Who this machine is signed in as, which clusters it knows, and which
    /// one a command goes to when it names none.
    Whoami,
    /// Name the cluster that a command goes to when it names none.
    #[command(after_help = "Example:\n  tenir use prod")]
    Use(cmd::known::Use),
    /// Start a run of a workload, through the keeper.
    #[command(after_help = "Example:\n  tenir run growth/notes-agent")]
    Run(cmd::run::Run),
    /// List a workload's recent runs and their results, through the keeper.
    #[command(
        after_help = "Examples:\n  tenir runs growth/notes-agent\n  tenir runs growth/notes-agent --json"
    )]
    Runs(cmd::run::Runs),
    /// Show the platform, or one workload's card, state, runs and decisions,
    /// through the keeper.
    #[command(
        after_help = "Examples:\n  tenir status\n  tenir status --cluster lab\n  tenir status growth/notes-agent"
    )]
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
    /// Copy an agent's image into the charter's registry by its digest, as it is.
    Stage(cmd::wrap::Stage),
    /// Copy every image this release runs into the charter's registry, by digest.
    #[command(
        after_help = "Examples:\n  tenir copy-images --to registry.example.com/acme --list\n  tenir copy-images --to registry.example.com/acme --registry-config push.json"
    )]
    CopyImages(cmd::copy_images::CopyImages),
    /// Create a Secret with a random value when it is missing; run by a
    /// pack's Job.
    #[command(hide = true, name = "ensure-secret")]
    Ensure(cmd::ensure_secret::Ensure),
    /// Make Tenir's sample agent and push it; run by the Job that onboarding
    /// starts on the cluster.
    #[command(hide = true)]
    SampleImage(cmd::sample_image::SampleImage),
    /// Say whether a registry holds images; run by the Job that onboarding
    /// starts on the cluster to check a mirror with the read Secret.
    #[command(hide = true)]
    HeldImages(cmd::held_images::HeldImages),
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
    /// Run a declared agent's trial once through the door's candidate
    /// route; run by the keeper's Job in the team's runs namespace.
    #[command(hide = true)]
    AgentTrial(cmd::agent_trial::AgentTrial),
    /// Prove a placed agent with its scenarios through the door's candidate
    /// route; run by the keeper's Job in the team's runs namespace.
    #[command(hide = true)]
    AgentProof(cmd::agent_proof::AgentProof),
    /// Fetch a model's files into its volume; run by the keeper's Job in the
    /// namespace of the team's models.
    #[command(hide = true)]
    ModelFetch(cmd::model_fetch::ModelFetch),
    /// Measure a version of a model through the models' door; run by the
    /// keeper's Job in the namespace of the team's models.
    #[command(hide = true)]
    ModelProof(cmd::model_proof::ModelProof),
    /// Check a version of a service with its scenarios; run by a Job in the
    /// namespace of the team's services.
    #[command(hide = true)]
    ServiceProof(cmd::service_proof::ServiceProof),
    /// Restart a Deployment for a reason; run by the Job that follows a
    /// change of the credential provider's policy.
    #[command(hide = true)]
    RestartDeployment(cmd::restart::RestartDeployment),
    /// Run one engine job, in its pod: the keeper starts it.
    #[command(hide = true)]
    EngineJob(cmd::engine_job::EngineJob),
}

fn main() -> ExitCode {
    // reqwest is built without a crypto provider of its own; ring is the
    // workspace's only one.
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    // A command line that does not parse exits with 64, as sysexits' EX_USAGE,
    // so that 2 means only that a command waits on a person; help and the
    // version exit with 0.
    let parsed = command()
        .try_get_matches()
        .and_then(|matches| Cli::from_arg_matches(&matches));
    let cli = match parsed {
        Ok(cli) => cli,
        Err(e) => {
            let usage = e.use_stderr();
            let _ = e.print();
            return ExitCode::from(if usage { cmd::exit::USAGE } else { 0 });
        }
    };
    let given = std::env::args_os().map(|arg| arg.to_string_lossy().into_owned());
    for line in cmd::old_flags::notices(given) {
        eprintln!("{line}");
    }
    let result = match cli.command {
        // Without a command there is nothing to do but say what the commands
        // are and where to start: the same help as `tenir --help`.
        None => {
            let _ = command().print_help();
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
        Some(Command::Logout(args)) => cmd::login::logout(&args),
        Some(Command::Use(args)) => cmd::known::use_cluster(&args),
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
        Some(Command::HeldImages(args)) => cmd::held_images::run(&args),
        Some(Command::CopyImages(args)) => cmd::copy_images::run(&args),
        Some(Command::CheckWrap(args)) => cmd::wrap::run_check(&args),
        Some(Command::Stage(args)) => cmd::wrap::run_stage(&args),
        Some(Command::Ensure(args)) => cmd::ensure_secret::run(&args),
        Some(Command::RunDriver(args)) => cmd::run_driver::run(&args),
        Some(Command::SessionDriver(args)) => cmd::session_driver::run(&args),
        Some(Command::KeyRelay(args)) => cmd::key_relay::run(&args),
        Some(Command::AgentTrial(args)) => cmd::agent_trial::run(&args),
        Some(Command::AgentProof(args)) => cmd::agent_proof::run(&args),
        Some(Command::ModelFetch(args)) => cmd::model_fetch::run(&args),
        Some(Command::ModelProof(args)) => cmd::model_proof::run(&args),
        Some(Command::ServiceProof(args)) => cmd::service_proof::run(&args),
        Some(Command::RestartDeployment(args)) => cmd::restart::run(&args),
        Some(Command::EngineJob(args)) => cmd::engine_job::run(&args),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("tenir: {e:#}");
            ExitCode::from(cmd::exit::of(&e))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_that_help_shows_is_under_one_heading() {
        let command = Cli::command();
        let mut shown: Vec<&str> = command
            .get_subcommands()
            .filter(|sub| !sub.is_hide_set())
            .map(clap::Command::get_name)
            .collect();
        shown.sort_unstable();
        let mut grouped: Vec<&str> = GROUPS
            .iter()
            .flat_map(|(_, names)| names.iter().copied())
            .collect();
        grouped.sort_unstable();
        assert_eq!(
            grouped, shown,
            "GROUPS names each command that help shows once, and no other"
        );
        // The list is written into clap's help template, where a brace opens
        // a tag.
        for sub in command.get_subcommands() {
            let about = sub.get_about().map(ToString::to_string).unwrap_or_default();
            assert!(
                !about.contains(['{', '}']),
                "the description of {} holds a brace",
                sub.get_name()
            );
        }
    }

    #[test]
    fn every_example_in_help_parses() {
        let command = command();
        let mut examples = 0;
        for sub in command.get_subcommands() {
            let Some(after) = sub.get_after_help() else {
                continue;
            };
            let after = after.to_string();
            for example in after
                .lines()
                .filter_map(|line| line.strip_prefix("  tenir "))
            {
                let line = std::iter::once("tenir").chain(example.split_whitespace());
                if let Err(e) = command.clone().try_get_matches_from(line) {
                    panic!(
                        "`tenir {example}`, in the help of {}, does not parse: {e}",
                        sub.get_name()
                    );
                }
                examples += 1;
            }
        }
        assert!(examples >= 15, "found {examples} examples in help");
    }
}
