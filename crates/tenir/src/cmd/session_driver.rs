// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir session-driver`: a team's session driver, a Deployment of two in the
//! team's runs namespace. The replica that holds the Lease creates in Agent
//! Substrate the templates that the team's agents' files hold, as the team's
//! editor; the other waits. The logic is in `tenir-sessions`; this reads the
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
use tenir_sessions::{
    ConfigMaps, Driver, EgressOutcome, KubeLease, Leadership, Made, ReachOutcome, Service, Tick,
    Timing,
};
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

/// What a pass has to say: the templates it made, the versions it cannot
/// use and why, the files it could not read, and what it could not do. The
/// same line in two passes running is said once, so a verdict is logged when
/// it changes, not on every pass. Each line is what a later release writes
/// as an Event.
fn lines(tick: &Tick) -> impl Iterator<Item = String> + '_ {
    let refused = tick.refused.iter().map(|r| {
        let last = tick.agents.iter().find(|a| {
            a.from_last_file
                && (a.config_map == r.config_map || r.agent.as_deref() == Some(a.agent.as_str()))
        });
        match last {
            Some(a) => format!(
                "ConfigMap {} is not taken: {}. {} is served from the last file read, from ConfigMap {}",
                r.config_map, r.reason, a.agent, a.config_map
            ),
            None => format!(
                "ConfigMap {} is not taken: {}. Its agent is not served until a file of it can be taken",
                r.config_map, r.reason
            ),
        }
    });
    let agents = tick.agents.iter().flat_map(|a| {
        let mut said = Vec::new();
        if a.file.retire {
            said.push(format!(
                "{} is retiring: it gets no template and no new session",
                a.agent
            ));
        }
        for stray in &a.file.stray {
            said.push(format!("{}: {}: {}", a.agent, stray.field, stray.message));
        }
        match &a.templates {
            Ok(done) => {
                for t in done {
                    let template = t.template.as_deref().unwrap_or("with no name");
                    match &t.made {
                        Ok(Made::Created) => said.push(format!(
                            "created template {template} for {} version {}",
                            a.agent, t.version
                        )),
                        Ok(Made::Existed) => {}
                        Err(why) => said.push(format!(
                            "{} version {} (template {template}) cannot be used: {why}",
                            a.agent, t.version
                        )),
                    }
                    for warning in &t.warnings {
                        said.push(format!(
                            "{} version {} (template {template}): {warning}",
                            a.agent, t.version
                        ));
                    }
                }
            }
            Err(e) => said.push(format!("{}: {e}", a.agent)),
        }
        match &a.reach {
            Ok(done) => {
                for r in done {
                    match &r.outcome {
                        Ok(ReachOutcome::Policy(EgressOutcome::Unchanged) | ReachOutcome::Gone) => {}
                        Ok(ReachOutcome::Policy(EgressOutcome::Replaced)) => said.push(format!(
                            "brought the egress policy of {} session {} to the agent's rules",
                            a.agent, r.actor
                        )),
                        Ok(ReachOutcome::Policy(EgressOutcome::Created)) => said.push(format!(
                            "made the missing egress policy of {} session {}",
                            a.agent, r.actor
                        )),
                        Ok(ReachOutcome::Removed) => said.push(format!(
                            "removed {} session {}, which was half made and never ran: Agent Substrate refused its egress policy",
                            a.agent, r.actor
                        )),
                        Err(e) => said.push(format!(
                            "{} session {}: its egress policy: {e}",
                            a.agent, r.actor
                        )),
                    }
                }
            }
            Err(e) => said.push(format!(
                "{}: the sessions could not be listed to bring their egress policies to its rules: {e}",
                a.agent
            )),
        }
        said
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
        use std::sync::Arc;

        use tenir_record::agent::AgentFile;
        use tenir_sessions::service::AgentTick;
        use tenir_sessions::{TemplateOutcome, Unusable};

        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/agents/files/release-helper.yaml"
        ))
        .unwrap();
        let file = Arc::new(AgentFile::read_for_driver(&text).unwrap());
        let tick = |made: Result<Made, Unusable>| Tick {
            leading: true,
            agents: vec![AgentTick {
                agent: Name::new("release-helper").unwrap(),
                config_map: "release-helper".into(),
                file: file.clone(),
                from_last_file: false,
                templates: Ok(vec![TemplateOutcome {
                    version: Name::new("v1").unwrap(),
                    template: Some("release-helper-1a2b3c4d".into()),
                    made,
                    warnings: Vec::new(),
                }]),
                reach: Ok(Vec::new()),
            }],
            refused: Vec::new(),
        };
        assert_eq!(lines(&tick(Ok(Made::Created))).count(), 1);
        assert_eq!(lines(&tick(Ok(Made::Existed))).count(), 0);
        let mut said = Said::default();
        said.tick(&tick(Ok(Made::Created)));
        assert_eq!(said.last.len(), 1);
        said.tick(&tick(Ok(Made::Existed)));
        assert!(said.last.is_empty());
        // A version that cannot be used is said once while it lasts.
        let other = || {
            tick(Err(Unusable::OtherAtespace {
                atespace: "support".into(),
            }))
        };
        let line: Vec<String> = lines(&other()).collect();
        assert_eq!(line.len(), 1);
        assert!(
            line[0].contains("v1") && line[0].contains("release-helper-1a2b3c4d"),
            "{line:?}"
        );
        said.tick(&other());
        said.tick(&other());
        assert_eq!(said.last.len(), 1);
    }
}
