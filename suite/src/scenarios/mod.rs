// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The scenarios, by name.

mod adopt_existing;
mod agent_first;
mod argo_cd_reads;
mod build_fails_midway;
mod build_from_empty;
mod common;
mod conflict_allocation;
mod conflict_reach;
mod console;
mod console_live;
mod engine_eval;
mod fault_step;
mod fault_version;
mod fault_worker;
mod first_task;
mod hold;
mod killed_driver;
mod model;
mod model_first;
mod model_served;
mod reach_widened;
mod rebuild_from_record;
mod remove_keeper;
mod remove_tenir;
mod service;
mod service_cluster;
mod service_first;
mod slack_live;
mod substrate_upgrade;
mod task;
mod task_reaches_agent;
mod upgrade;

use anyhow::bail;

use crate::cluster::Cluster;

/// In the order a fresh cluster needs them: the hold before anything is
/// built, the removal of Tenir right after the build, whose AX it needs, the
/// failed build (which prunes AX), the adoption over the Agent Substrate the
/// build left, and the first task on the platform. A scenario that starts
/// from a fresh record starts without AX and the worker pool
/// (`common::take_the_task_side_away`); a scenario that goes on from
/// another's platform comes right after it.
pub const ALL: &[&str] = &[
    "argo-cd-reads-the-record",
    "hold",
    "build-from-empty",
    "remove-keeper",
    "build-fails-midway",
    "adopt-existing",
    "first-task",
    "fault-version",
    "fault-step",
    "fault-worker",
    "killed-driver",
    "conflict-allocation",
    "conflict-reach",
    "reach-widened",
    "substrate-upgrade",
    "upgrade",
    "remove-tenir",
    "rebuild-from-record",
    "engine-eval",
    "engine-allocation",
    "agent-first",
    "agent-remove-tenir",
    "agent-tried-once",
    "agent-fault-worker",
    "agent-refused",
    "agent-calls-agent",
    "agent-sessions",
    "agent-version",
    "agent-upgrade",
    "agent-called-by-task",
];

/// The scenarios whose platform needs more nodes than one, and how many.
/// A platform with an agent (Agent Substrate, the worker pool, the door and
/// a session driver) does not fit one node of a 4-CPU runner
/// (`suite/cluster/substrate-nodes.patch`, suite run 48725046672), and the
/// other scenarios stay on one node: on two, the scheduler sees twice the
/// host's CPU and every DaemonSet runs twice, so their verdicts would no
/// longer compare with those of runs before.
///
/// Each builds a platform of its own with an agent, but three, which run in
/// the same job on the platform the one before them leaves:
/// `agent-remove-tenir` on `agent-first`'s, `agent-fault-worker` on
/// `agent-tried-once`'s and `agent-sessions` on `agent-calls-agent`'s.
/// `agent-upgrade` builds its own at the previous release of Agent
/// Substrate, and `agent-called-by-task` one with AX too, for a task that
/// calls the agent.
const NODES: &[(&str, usize)] = &[
    ("agent-first", 2),
    ("agent-remove-tenir", 2),
    ("agent-tried-once", 2),
    ("agent-fault-worker", 2),
    ("agent-refused", 2),
    ("agent-calls-agent", 2),
    ("agent-sessions", 2),
    ("agent-version", 2),
    ("agent-upgrade", 2),
    ("agent-called-by-task", 2),
];

/// How many nodes the scenario's cluster needs: one for all but those of
/// [`NODES`].
pub fn nodes_needed(name: &str) -> usize {
    NODES
        .iter()
        .find(|(n, _)| *n == name)
        .map_or(1, |(_, nodes)| *nodes)
}

/// The scenarios of [`ALL`] a cluster of `nodes` nodes holds, in order, and
/// those it leaves out.
pub fn full_run(nodes: usize) -> (Vec<&'static str>, Vec<&'static str>) {
    ALL.iter().partition(|name| nodes_needed(name) <= nodes)
}

/// Why a scenario is not run on a cluster of `has` nodes, and how to run
/// it: one line.
pub fn too_few_nodes(name: &str, has: usize) -> String {
    let needs = nodes_needed(name);
    format!(
        "it needs a cluster of {needs} nodes and this one has {has}; run it alone on {needs}: TENIR_SUITE_NODES={needs} suite/run.sh {name}"
    )
}

/// What a scenario shows, in the words a release's acceptance reads it out
/// with.
pub fn says(name: &str) -> &'static str {
    match name {
        "argo-cd-reads-the-record" => {
            "Argo CD applies the record, and refuses what it may not hold"
        }
        "hold" => "Ops hold a build, and nothing moves until they let go",
        "build-from-empty" => "An empty cluster becomes a platform that runs a task",
        "remove-keeper" => "The platform runs a task with Tenir gone",
        "build-fails-midway" => "A build that fails midway is taken back whole",
        "adopt-existing" => "An Agent Substrate that was there first is taken over",
        "first-task" => "An image becomes a kept task",
        "fault-version" => "A version that does worse is refused, and the old one runs on",
        "fault-step" => "A component that fails its check is taken out again",
        "fault-worker" => "A run that loses its worker is run again",
        "killed-driver" => "A killed run leaves no task behind",
        "conflict-allocation" => "A task that outgrows its team's share asks the team",
        "conflict-reach" => "A call outside a task's reach fails, and ops are asked",
        "reach-widened" => "Ops widen the reach, and the question goes away",
        "substrate-upgrade" => "Agent Substrate is upgraded under a kept task",
        "upgrade" => "AX is upgraded, and both tasks stay kept",
        "remove-tenir" => "Tenir is uninstalled, and the next run still succeeds",
        "rebuild-from-record" => "The record alone brings the platform back on an empty cluster",
        "engine-eval" => "The faults and a refused call again, with the engine explaining them",
        "engine-allocation" => "The outgrown share again, with the engine explaining it",
        "agent-first" => "An agent is declared, kept and called",
        "agent-tried-once" => "An agent's image is tried once, and nothing of its trial is left",
        "agent-refused" => "An agent that fails its trial serves nobody until it is fixed",
        "agent-calls-agent" => "An agent calls another, and is refused once it is dropped",
        "agent-sessions" => "A session keeps its files while it sleeps, and ends when it should",
        "agent-fault-worker" => "A session outlives the worker it ran on",
        "agent-version" => "A new version takes over, and open sessions keep their files",
        "agent-remove-tenir" => "Tenir is uninstalled, and the agent still answers",
        "agent-upgrade" => "Agent Substrate is upgraded under an agent that is being called",
        "agent-called-by-task" => "A task calls an agent",
        _ => "",
    }
}

/// How the failure of a scenario begins when no platform came to stand for it
/// to try anything on: an acceptance then knows that the next one would meet
/// the same.
pub const NOT_BUILT: &str = "the platform was not built";

pub async fn run(name: &str, cluster: &Cluster) -> anyhow::Result<()> {
    crate::keeper::forget();
    crate::packs::forget_all();
    match name {
        "argo-cd-reads-the-record" => argo_cd_reads::run(cluster).await,
        "build-from-empty" => build_from_empty::run(cluster).await,
        "build-fails-midway" => build_fails_midway::run(cluster).await,
        "hold" => hold::run(cluster).await,
        "remove-keeper" => remove_keeper::run(cluster).await,
        "adopt-existing" => adopt_existing::run(cluster).await,
        "first-task" => first_task::run_scenario(cluster).await,
        "fault-version" => fault_version::run(cluster).await,
        "fault-step" => fault_step::run(cluster).await,
        "fault-worker" => fault_worker::run(cluster).await,
        "killed-driver" => killed_driver::run(cluster).await,
        "conflict-allocation" => conflict_allocation::run(cluster).await,
        "conflict-reach" => conflict_reach::run(cluster).await,
        "reach-widened" => reach_widened::run(cluster).await,
        "remove-tenir" => remove_tenir::run(cluster).await,
        "substrate-upgrade" => substrate_upgrade::run(cluster).await,
        "upgrade" => upgrade::run(cluster).await,
        "rebuild-from-record" => rebuild_from_record::run_scenario(cluster).await,
        "engine-eval" => engine_eval::run(cluster).await,
        "engine-allocation" => engine_eval::run_allocation(cluster).await,
        "agent-first" => agent_first::run(cluster).await,
        "agent-tried-once" => agent_first::tried_once::run(cluster).await,
        "agent-refused" => agent_first::refused::run(cluster).await,
        "agent-calls-agent" => agent_first::calling::run(cluster).await,
        "agent-sessions" => agent_first::sessions::run(cluster).await,
        "agent-fault-worker" => agent_first::fault_worker::run(cluster).await,
        "agent-version" => agent_first::version::run(cluster).await,
        "agent-remove-tenir" => agent_first::remove_tenir::run(cluster).await,
        "agent-upgrade" => agent_first::upgrade::run(cluster).await,
        "agent-called-by-task" => agent_first::called_by_task::run(cluster).await,
        // Not among ALL: models are off in what Tenir ships, and they run on
        // a cluster of their own kind (suite/cluster/models-up.sh).
        "model-served" => model_served::run(cluster).await,
        "model-first" => model_first::run(cluster).await,
        "model-refused" => model_first::refused::run(cluster).await,
        "model-switch" => model_first::switch::run(cluster).await,
        // Not among ALL: services are off in what Tenir ships, and whatever
        // starts with `service-` runs on a cluster of its own kind
        // (suite/cluster/services-up.sh). The first one shows that cluster and
        // the sample service alone.
        "service-cluster" => service_cluster::run(cluster).await,
        "service-first" => service_first::run(cluster).await,
        // Not among ALL: it needs a person in a Slack channel.
        "slack-live" => slack_live::run(cluster).await,
        // Not among ALL, so that a full run needs no Chrome: a release's
        // acceptance run (suite/acceptance.sh) names it after the live tests.
        "console" => console::run(cluster).await,
        // Not among ALL: it needs a person at a browser, the team's own
        // GitHub App and a model key.
        "console-live" => console_live::run(cluster).await,
        other => bail!("no scenario {other}; the scenarios are {}", ALL.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::{ALL, full_run, nodes_needed, too_few_nodes};

    #[test]
    fn the_agent_scenarios_alone_need_two_nodes() {
        for name in ALL {
            let nodes = if name.starts_with("agent-") { 2 } else { 1 };
            assert_eq!(nodes_needed(name), nodes, "{name}");
        }
        assert_eq!(nodes_needed("console"), 1);
    }

    /// Models are off in what Tenir ships, and `suite/run.sh` gives a run
    /// that names nothing a cluster with Agent Substrate.
    #[test]
    fn no_full_run_and_no_acceptance_has_a_scenario_of_models() {
        assert!(!ALL.iter().any(|name| name.starts_with("model-")));
    }

    /// Services are off in what Tenir ships too, and run on a plain cluster
    /// of three nodes.
    #[test]
    fn no_full_run_and_no_acceptance_has_a_scenario_of_services() {
        assert!(!ALL.iter().any(|name| name.starts_with("service-")));
    }

    #[test]
    fn a_full_run_on_one_node_leaves_out_the_agent_scenarios_alone() {
        let (run, left) = full_run(1);
        assert_eq!(
            left,
            [
                "agent-first",
                "agent-remove-tenir",
                "agent-tried-once",
                "agent-fault-worker",
                "agent-refused",
                "agent-calls-agent",
                "agent-sessions",
                "agent-version",
                "agent-upgrade",
                "agent-called-by-task"
            ]
        );
        let before: Vec<&str> = ALL
            .iter()
            .copied()
            .filter(|n| !n.starts_with("agent-"))
            .collect();
        assert_eq!(run, before, "the others run, in their order");
        let (run, left) = full_run(2);
        assert_eq!(run, ALL);
        assert!(left.is_empty());
    }

    #[test]
    fn the_reason_says_how_to_run_it() {
        assert_eq!(
            too_few_nodes("agent-first", 1),
            "it needs a cluster of 2 nodes and this one has 1; run it alone on 2: TENIR_SUITE_NODES=2 suite/run.sh agent-first"
        );
    }
}
