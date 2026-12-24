// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A release's acceptance: every check Tenir has, tried on a release or its
//! candidate, and one table that says how each ended. `suite/acceptance.sh`
//! calls this, on one machine or on one for each group.
//!
//! - `tenir-suite --acceptance groups [clusters|others|all]` lists the groups of
//!   `suite/acceptance/groups.yaml`, a name and its nodes a line.
//! - `tenir-suite --acceptance group <name> <logs>` runs one group on this
//!   machine and writes `<logs>/results-<name>.json` ([`run`]).
//! - `tenir-suite --acceptance table <dir>` reads every result under the
//!   directory and prints the table ([`table`]).
//! - `tenir-suite --acceptance clean <logs>` makes the logs of a group that was
//!   stopped fit to keep, as a group does with its own.
//!
//! What was not run counts. The table starts from the list of all checks, not
//! from the results it finds, and a group's results name each of its checks as
//! not run until it has run: a machine that stops halfway, or never starts,
//! leaves a gap that shows.

mod run;
mod story;
mod table;

pub use run::goes_on_from;
pub use story::cause;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::scenarios;

/// The checks besides the scenarios of [`scenarios::ALL`], and what each
/// shows.
const BESIDES: &[(&str, &str)] = &[
    (
        "live-tests",
        "Tenir's own parts, each against the real cluster",
    ),
    (
        "console",
        "Someone uses the console from sign-in to sign-out, by keyboard",
    ),
    (
        "gate-cases",
        "The gate gives the right verdict on every pull request it knows",
    ),
    ("gate-command", "`tenir verify` gives the same verdicts"),
    (
        "contract",
        "GitHub still answers Tenir's app the way Tenir expects",
    ),
    (
        "onboarding",
        "A new person goes from the install line to a kept task",
    ),
    ("onboarding-agent", "and on to an agent, kept and called"),
];

/// The table's last line: what the runs' logs hold, not a check of its own.
const LOGS: (&str, &str) = ("no-secret-in-logs", "The logs that are kept hold no secret");

/// What a check shows, in the words the table reads it out with.
fn says(name: &str) -> &'static str {
    BESIDES
        .iter()
        .chain([&LOGS])
        .find(|(n, _)| *n == name)
        .map_or_else(|| scenarios::says(name), |(_, says)| says)
}

/// Every check a release needs.
fn every_check() -> impl Iterator<Item = &'static str> {
    scenarios::ALL
        .iter()
        .copied()
        .chain(BESIDES.iter().map(|(name, _)| *name))
}

/// `suite/acceptance/groups.yaml`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Plan {
    runner: String,
    cpus: u32,
    #[serde(rename = "memoryGiB")]
    memory: f64,
    groups: Vec<Group>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Group {
    name: String,
    runner: Option<String>,
    cpus: Option<u32>,
    #[serde(rename = "memoryGiB")]
    memory: Option<f64>,
    /// The kind cluster's nodes; without it, the group needs no cluster.
    nodes: Option<usize>,
    /// The keys the group needs, which GitHub's runners do not hold.
    keys: Option<String>,
    minutes: u64,
    longest: u64,
    checks: Vec<String>,
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

impl Plan {
    fn read() -> anyhow::Result<Self> {
        let path = root().join("suite/acceptance/groups.yaml");
        let text = std::fs::read_to_string(&path).with_context(|| format!("{}", path.display()))?;
        let plan: Self =
            serde_saphyr::from_str(&text).with_context(|| format!("{}", path.display()))?;
        for group in &plan.groups {
            for check in &group.checks {
                ensure!(
                    every_check().any(|name| name == check),
                    "{}: group {} names {check}, which is no check",
                    path.display(),
                    group.name
                );
            }
        }
        Ok(plan)
    }

    fn group(&self, name: &str) -> anyhow::Result<&Group> {
        self.groups
            .iter()
            .find(|g| g.name == name)
            .with_context(|| {
                let names: Vec<&str> = self.groups.iter().map(|g| g.name.as_str()).collect();
                format!("no group {name}; the groups are {}", names.join(", "))
            })
    }

    fn runner<'a>(&'a self, group: &'a Group) -> &'a str {
        group.runner.as_deref().unwrap_or(&self.runner)
    }

    /// Why the machine is too small for the group, or None when it is not.
    fn too_small(&self, group: &Group, machine: &Machine) -> Option<String> {
        let cpus = group.cpus.unwrap_or(self.cpus);
        let memory = group.memory.unwrap_or(self.memory);
        (machine.cpus < cpus || machine.memory < memory).then(|| {
            format!(
                "the machine is too small: {} has {} and {:.1} GiB of memory, and this needs {cpus} and {memory:.0}",
                machine.name,
                some_cpus(machine.cpus),
                machine.memory
            )
        })
    }
}

fn some_cpus(count: u32) -> String {
    format!("{count} CPU{}", if count == 1 { "" } else { "s" })
}

/// A machine, as `suite/acceptance/machine.sh` describes it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Machine {
    name: String,
    cpus: u32,
    #[serde(rename = "memoryGiB")]
    memory: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Outcome {
    Passed,
    Failed,
    NotRun,
}

/// How one check ended.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Check {
    name: String,
    outcome: Outcome,
    /// Why it is not a pass: empty when it is one.
    why: String,
    seconds: u64,
}

/// What a group tried, and how each of its checks ended.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Results {
    group: String,
    tried: Tried,
    /// Which try of the workflow's run this is, counted from 1.
    attempt: u32,
    machine: Option<Machine>,
    /// The most memory in use at once, and the CPUs in use on average, on
    /// the whole machine.
    #[serde(rename = "peakMemoryGiB")]
    peak_memory: Option<f64>,
    busy_cpus: Option<f64>,
    seconds: u64,
    checks: Vec<Check>,
    /// Where the secret filter found something in the logs, by file, line and
    /// rule. Those files are not kept.
    leaks: Vec<String>,
}

/// What was tried: results of anything else do not count.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Tried {
    version: String,
    commit: String,
    /// The run of the release workflow that built it, for a candidate.
    candidate: String,
    /// The digest of Tenir's image, which the clusters ran; empty where a
    /// group ran no image.
    image: String,
}

impl Tried {
    fn from_env() -> Self {
        let read = |name: &str| std::env::var(name).unwrap_or_default();
        Self {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            commit: read("TENIR_ACCEPTANCE_COMMIT"),
            candidate: read("TENIR_ACCEPTANCE_CANDIDATE"),
            image: read("TENIR_ACCEPTANCE_DIGEST"),
        }
    }

    /// Whether both are the same release or candidate.
    fn same(&self, other: &Self) -> bool {
        self.version == other.version
            && self.commit == other.commit
            && self.candidate == other.candidate
            && (self.image == other.image || self.image.is_empty() || other.image.is_empty())
    }
}

/// The checks named in TENIR_ACCEPTANCE_SCENARIOS, for a run of those alone;
/// None for every check.
fn asked_for() -> Option<Vec<String>> {
    let named = std::env::var("TENIR_ACCEPTANCE_SCENARIOS").unwrap_or_default();
    let named: Vec<String> = named.split_whitespace().map(str::to_owned).collect();
    (!named.is_empty()).then_some(named)
}

pub fn main(args: &[String]) -> ExitCode {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome = match args.as_slice() {
        ["groups"] => groups("all"),
        ["groups", which] => groups(which),
        ["group", name, logs] => run::group(name, Path::new(logs)),
        ["clean", logs] => run::clean(Path::new(logs)).map(|_| ExitCode::SUCCESS),
        ["table", dir] => table::print(Path::new(dir)),
        _ => Err(anyhow::anyhow!(
            "usage: tenir-suite --acceptance groups [clusters|others|all] | group <name> <logs> | clean <logs> | table <dir>"
        )),
    };
    outcome.unwrap_or_else(|e| {
        eprintln!("{e:#}");
        ExitCode::from(2)
    })
}

fn groups(which: &str) -> anyhow::Result<ExitCode> {
    for group in Plan::read()?.groups {
        let cluster = group.nodes.is_some();
        match which {
            "all" => {}
            "clusters" if !cluster => continue,
            "others" if cluster => continue,
            "clusters" | "others" => {}
            other => bail!("{other} is not clusters, others or all"),
        }
        println!("{} {}", group.name, group.nodes.unwrap_or(0));
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::{BESIDES, Machine, Plan, every_check, says};
    use crate::scenarios;

    #[test]
    fn every_check_is_in_one_group_and_every_scenario_in_its_order() {
        let plan = Plan::read().unwrap();
        for name in every_check() {
            let groups: Vec<&str> = plan
                .groups
                .iter()
                .filter(|g| g.checks.iter().any(|c| c == name))
                .map(|g| g.name.as_str())
                .collect();
            assert_eq!(groups.len(), 1, "{name} is in the groups {groups:?}");
        }
        for group in &plan.groups {
            let places: Vec<usize> = group
                .checks
                .iter()
                .filter_map(|c| scenarios::ALL.iter().position(|n| n == c))
                .collect();
            assert!(places.is_sorted(), "{}: {:?}", group.name, group.checks);
        }
    }

    #[test]
    fn a_groups_cluster_has_the_nodes_its_scenarios_need() {
        for group in Plan::read().unwrap().groups {
            for check in &group.checks {
                let scenario = scenarios::ALL.contains(&check.as_str()) || check == "console";
                if scenario {
                    assert!(
                        group.nodes >= Some(scenarios::nodes_needed(check)),
                        "{check} in {}",
                        group.name
                    );
                }
                // What a check goes on from is in its group, before it.
                if let Some(first) = super::run::goes_on_from(check) {
                    let at = |name: &str| group.checks.iter().position(|c| c == name);
                    assert!(at(first).is_some_and(|f| Some(f) < at(check)), "{check}");
                }
            }
            assert!(group.longest < group.minutes, "{}", group.name);
        }
    }

    #[test]
    fn each_check_says_what_it_shows() {
        let mut said: Vec<&str> = every_check().map(says).collect();
        assert!(said.iter().all(|s| !s.is_empty()));
        said.sort_unstable();
        said.dedup();
        assert_eq!(said.len(), scenarios::ALL.len() + BESIDES.len());
    }

    #[test]
    fn a_runner_that_is_too_small_says_by_how_much() {
        let plan = Plan::read().unwrap();
        let build = plan.group("build").unwrap();
        let machine = |cpus, memory| Machine {
            name: "ubuntu-latest".into(),
            cpus,
            memory,
        };
        assert_eq!(plan.too_small(build, &machine(4, 15.6)), None);
        assert_eq!(
            plan.too_small(build, &machine(2, 7.7)).unwrap(),
            "the machine is too small: ubuntu-latest has 2 CPUs and 7.7 GiB of memory, and this needs 4 and 14"
        );
        assert!(plan.too_small(build, &machine(4, 7.7)).is_some());
        assert_eq!(
            plan.too_small(plan.group("gate").unwrap(), &machine(2, 7.7)),
            None
        );
    }
}
