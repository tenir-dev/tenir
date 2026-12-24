// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Whether the nodes' kernels count memory pressure (PSI), which two
//! scenarios need. Without it, Agent Substrate's gVisor worker keeps a
//! sandbox's `memory.max`: the kernel kills a run at its memory limit, and AX
//! says only that the sandbox exited. The run's recorded peak is then the
//! worker's last usage sample, taken once a minute, which reaches the limit
//! only when it lands in the seconds before the kill. So a scenario that
//! needs the keeper to learn of a run killed for memory passes or fails by
//! chance there, and the suite does not run it.

use std::process::Command;

use anyhow::{Context, bail};

use crate::cluster::Cluster;

/// The scenarios that need a run killed for memory to be known as such:
/// `conflict-allocation`, and `engine-allocation`, which replays it.
pub const NEEDED_BY: &[&str] = &["conflict-allocation", "engine-allocation"];

pub fn needed_by(scenario: &str) -> bool {
    NEEDED_BY.contains(&scenario)
}

/// Each node of the suite's kind cluster, and whether its kernel counts
/// memory pressure. A kind node is a Docker container of the node's name.
pub fn read(cluster: &Cluster) -> anyhow::Result<Vec<(String, bool)>> {
    let names = cluster.kubectl(&["get", "nodes", "-o", "jsonpath={.items[*].metadata.name}"])?;
    let mut nodes = Vec::new();
    for node in names.split_whitespace() {
        let out = Command::new("docker")
            .args([
                "exec",
                node,
                "sh",
                "-c",
                "if [ -r /proc/pressure/memory ]; then echo on; else echo off; fi",
            ])
            .output()
            .with_context(|| format!("docker exec {node}"))?;
        if !out.status.success() {
            bail!(
                "docker exec {node}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        nodes.push((
            node.to_owned(),
            counts(node, &String::from_utf8_lossy(&out.stdout))?,
        ));
    }
    if nodes.is_empty() {
        bail!("the cluster lists no node");
    }
    Ok(nodes)
}

/// What the node's shell answered: only `on` or `off` is an answer.
fn counts(node: &str, answer: &str) -> anyhow::Result<bool> {
    match answer.trim() {
        "on" => Ok(true),
        "off" => Ok(false),
        other => bail!("{node} answered {other:?} about /proc/pressure/memory"),
    }
}

/// Why the scenarios that need it are not run, or `None` when every node's
/// kernel counts memory pressure.
pub fn missing(nodes: &[(String, bool)]) -> Option<String> {
    let without: Vec<&str> = nodes
        .iter()
        .filter(|(_, on)| !on)
        .map(|(name, _)| name.as_str())
        .collect();
    if without.is_empty() {
        return None;
    }
    Some(format!(
        "the kernel of {} has no memory pressure counters (PSI), so a run killed at its memory limit is recorded as one only by chance. \
         A kernel that has them built in turns them on with psi=1 on its command line, as Rancher Desktop's VM does not by default",
        without.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::{NEEDED_BY, counts, missing, needed_by};
    use crate::scenarios::ALL;

    fn nodes(on: &[(&str, bool)]) -> Vec<(String, bool)> {
        on.iter().map(|(n, o)| ((*n).to_owned(), *o)).collect()
    }

    #[test]
    fn the_scenarios_that_need_it_run_where_every_node_counts_memory_pressure() {
        assert_eq!(missing(&nodes(&[("lab-control-plane", true)])), None);
        assert_eq!(
            missing(&nodes(&[("lab-control-plane", true), ("lab-worker", true)])),
            None
        );
    }

    #[test]
    fn a_node_without_memory_pressure_is_named_with_how_to_turn_it_on() {
        let why = missing(&nodes(&[
            ("lab-control-plane", true),
            ("lab-worker", false),
        ]))
        .expect("a node has no memory pressure counters");
        assert!(
            why.starts_with("the kernel of lab-worker has no memory pressure counters (PSI)"),
            "{why}"
        );
        assert!(!why.contains("lab-control-plane"), "{why}");
        assert!(why.contains("psi=1"), "{why}");
    }

    #[test]
    fn only_the_shells_own_answer_counts() {
        assert!(counts("n", "on\n").unwrap());
        assert!(!counts("n", "off\n").unwrap());
        // Anything else, such as Docker's own message, is not read as "off".
        assert!(counts("n", "").is_err());
        assert!(counts("n", "Error response from daemon: No such container: n").is_err());
    }

    #[test]
    fn the_scenarios_that_need_it_are_the_suites_own() {
        for name in NEEDED_BY {
            assert!(ALL.contains(name), "{name} is no scenario of a full run");
        }
        assert!(needed_by("conflict-allocation") && needed_by("engine-allocation"));
        assert!(!needed_by("hold") && !needed_by("engine-eval"));
    }
}
