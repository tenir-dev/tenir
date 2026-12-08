// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir session-driver`: a team's session driver, a Deployment of two in the
//! team's runs namespace. The replica that holds the Lease creates the
//! templates of the team's agents in Agent Substrate, as the team's editor;
//! the other waits. The logic is in `tenir-sessions`; this reads the
//! command line, makes the clients and runs the loop until SIGTERM, when it
//! gives the lease back.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use tenir_cluster::{Reader, Scope, Writer};
use tenir_record::Name;
use tenir_sessions::{ConfigMaps, Driver, KubeLease, Leadership, Service, Tick, Timing};
use tenir_substrate::control::{Config, Control};

#[derive(Debug, clap::Args)]
pub struct SessionDriver {
    /// The team whose agents this driver serves, which is its atespace in
    /// Agent Substrate.
    #[arg(long, env = "TENIR_TEAM")]
    pub team: String,
    /// The namespace that holds the team's agents' ConfigMaps and the lease.
    /// Without it, the pod's own, else `tenir-runs-<team>`.
    #[arg(long, env = "POD_NAMESPACE")]
    pub namespace: Option<String>,
    /// Agent Substrate's namespace, where its API runs.
    #[arg(long, default_value = "ate-system")]
    pub substrate_namespace: String,
    /// The projected service account token for the API's audience, read
    /// again on every call.
    #[arg(long, default_value = "/var/run/secrets/ateapi/token")]
    pub token_file: PathBuf,
    /// Agent Substrate's `servicedns` trust bundle, which the API's
    /// certificate is verified against.
    #[arg(long, default_value = "/run/servicedns-ca/trust-bundle.pem")]
    pub ca_file: PathBuf,
    /// The name of the lease that the team's two replicas compete for.
    #[arg(long, default_value = "tenir-session-driver")]
    pub lease: String,
    /// How long the lease lasts without a renewal, in seconds. It is renewed
    /// every third of that, and the driver stops acting a sixth before it
    /// runs out.
    #[arg(long, default_value_t = 30)]
    pub lease_seconds: u64,
    /// Seconds between passes over the team's agents.
    #[arg(long, default_value_t = 30)]
    pub tick: u64,
}

impl SessionDriver {
    fn timing(&self) -> Timing {
        let duration = Duration::from_secs(self.lease_seconds.max(6));
        Timing {
            duration,
            renew_every: duration / 3,
            margin: duration / 6,
        }
    }

    fn namespace(&self) -> String {
        self.namespace
            .clone()
            .unwrap_or_else(|| format!("tenir-runs-{}", self.team))
    }
}

pub fn run(args: &SessionDriver) -> anyhow::Result<ExitCode> {
    let team = Name::new(&args.team).map_err(|e| anyhow::anyhow!("--team: {e}"))?;
    let namespace = args.namespace();
    let holder = std::env::var("POD_NAME").unwrap_or_else(|_| "tenir-session-driver".into());
    let timing = args.timing();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    runtime.block_on(async {
        let mut config = Config::in_cluster(&args.substrate_namespace);
        config.token_file = Some(args.token_file.clone());
        if let Some(tls) = config.tls.as_mut() {
            tls.ca_file = args.ca_file.clone();
        }
        let control = Control::connect(&config)
            .await
            .context("Agent Substrate's API")?;
        let writer = Writer::in_cluster(Scope::tenir())
            .await
            .context("the cluster, from inside")?;
        let reader = Reader::in_cluster().context("the cluster, from inside")?;
        let lease = KubeLease::new(writer, &namespace, &args.lease, &holder, timing);
        let leadership = Arc::new(Leadership::new(lease, timing));
        let driver = Arc::new(Driver::new(control, &team, leadership));
        let service = Service::new(driver, ConfigMaps::new(reader, &namespace));
        eprintln!(
            "tenir session-driver {} serves team {team} from {namespace}, a pass every {}s",
            env!("CARGO_PKG_VERSION"),
            args.tick
        );
        let mut said = Said::default();
        service
            .run(
                Duration::from_secs(args.tick),
                super::stopped(),
                |tick| match tick {
                    Ok(tick) => said.tick(&tick),
                    Err(e) => said.line(format!("a pass failed: {e}")),
                },
                |e| eprintln!("tenir session-driver: the lease: {e}"),
            )
            .await;
        anyhow::Ok(())
    })?;
    Ok(ExitCode::SUCCESS)
}

/// What the driver has said, so that a pass that finds the same as the
/// last one is silent.
#[derive(Default)]
struct Said {
    leading: Option<bool>,
    last: BTreeSet<String>,
}

impl Said {
    fn tick(&mut self, tick: &Tick) {
        if self.leading != Some(tick.leading) {
            self.leading = Some(tick.leading);
            eprintln!(
                "tenir session-driver: {}",
                if tick.leading {
                    "holds the lease and acts"
                } else {
                    "does not hold the lease and waits"
                }
            );
        }
        for line in lines(tick) {
            self.line(line);
        }
        // What is no longer true may be said again if it comes back.
        let now: BTreeSet<String> = lines(tick).collect();
        self.last = now;
    }

    fn line(&mut self, line: String) {
        if !self.last.contains(&line) {
            eprintln!("tenir session-driver: {line}");
            self.last.insert(line);
        }
    }
}

/// What a pass has to say: the templates it made, and what it could not do.
fn lines(tick: &Tick) -> impl Iterator<Item = String> + '_ {
    let refused = tick
        .refused
        .iter()
        .map(|r| format!("ConfigMap {} is not used: {}", r.config_map, r.reason));
    let agents = tick.agents.iter().flat_map(|a| match &a.templates {
        Ok(done) => done
            .iter()
            .filter(|t| t.made == tenir_sessions::Made::Created)
            .map(|t| {
                format!(
                    "created template {} for {} version {}",
                    t.template, a.agent, t.version
                )
            })
            .collect::<Vec<_>>(),
        Err(e) => vec![format!("{}: {e}", a.agent)],
    });
    refused.chain(agents)
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(flatten)]
        args: SessionDriver,
    }

    #[test]
    fn the_defaults_are_where_the_team_s_pod_mounts_things() {
        let cli = Cli::try_parse_from(["x", "--team", "growth"]).unwrap();
        let a = cli.args;
        assert_eq!(a.namespace(), "tenir-runs-growth");
        assert_eq!(a.substrate_namespace, "ate-system");
        assert_eq!(a.token_file, PathBuf::from("/var/run/secrets/ateapi/token"));
        assert_eq!(
            a.ca_file,
            PathBuf::from("/run/servicedns-ca/trust-bundle.pem")
        );
        let timing = a.timing();
        assert_eq!(timing.duration, Duration::from_secs(30));
        assert_eq!(timing.renew_every, Duration::from_secs(10));
        assert_eq!(timing.margin, Duration::from_secs(5));
        assert_eq!(a.tick, 30);
        // The pod's namespace, when it says one.
        let cli =
            Cli::try_parse_from(["x", "--team", "growth", "--namespace", "elsewhere"]).unwrap();
        assert_eq!(cli.args.namespace(), "elsewhere");
        assert!(Cli::try_parse_from(["x"]).is_err(), "a team is required");
    }

    #[test]
    fn a_lease_too_short_to_renew_is_made_workable() {
        let cli = Cli::try_parse_from(["x", "--team", "growth", "--lease-seconds", "1"]).unwrap();
        let t = cli.args.timing();
        assert_eq!(t.duration, Duration::from_secs(6));
        assert!(t.renew_every + t.margin < t.duration);
    }

    #[test]
    fn a_pass_is_silent_about_what_it_said_before() {
        use tenir_record::Name;
        use tenir_sessions::{Made, TemplateOutcome};
        let tick = |made: Made| Tick {
            leading: true,
            agents: vec![tenir_sessions::service::AgentTick {
                agent: Name::new("notes").unwrap(),
                templates: Ok(vec![TemplateOutcome {
                    version: Name::new("v1").unwrap(),
                    template: "notes-1a2b3c4d".into(),
                    made,
                }]),
            }],
            refused: Vec::new(),
        };
        assert_eq!(lines(&tick(Made::Created)).count(), 1);
        assert_eq!(lines(&tick(Made::Existed)).count(), 0);
        let mut said = Said::default();
        said.tick(&tick(Made::Created));
        assert_eq!(said.last.len(), 1);
        said.tick(&tick(Made::Existed));
        assert!(said.last.is_empty());
    }
}
