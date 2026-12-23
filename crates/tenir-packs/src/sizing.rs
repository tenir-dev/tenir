// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The worker pool's size, from the accepted workloads and the draft
//! allocation, under which trials run: one worker for every run that may
//! exist at once, plus one, so that a run can start while another ends, and
//! each worker big enough for the largest run in CPU and in memory, with room
//! for the sandbox itself. Without workloads the pool still has one worker,
//! for AX's canary task. Preflight, which runs before any workload is
//! accepted, sizes it from a charter's allocations instead.

use tenir_record::charter::Allocation;
use tenir_record::values::Quantity;
use tenir_record::workload::WorkloadAllocation;

/// What one worker gets when no workload says more: enough for the canary.
pub const DEFAULT_CPU: &str = "500m";
pub const DEFAULT_MEMORY: &str = "512Mi";
/// What a worker needs besides its run's limits: on the suite's kind
/// cluster a run as big as its worker finds no room, and one 100m and
/// 128Mi smaller does.
pub const OVERHEAD_CPU_MILLIS: u128 = 250;
pub const OVERHEAD_MEMORY_MIB: u128 = 256;

/// How much more than a trial used Tenir drafts a run's limits with: half
/// again, in memory and CPU. Preflight counts the worker pool with it too.
pub const HEADROOM: f64 = 1.5;
/// What a drafted run's memory is rounded up to, in bytes.
pub const MEMORY_STEP: u64 = 64 << 20;

pub(crate) const MIB_MILLIS: u128 = (1 << 20) * 1000;

/// The most memory Tenir drafts for a run whose trial ran under the draft
/// allocation's `memory_millis`: the trial's peak, at most that much, with
/// [`HEADROOM`], rounded up to [`MEMORY_STEP`]. In thousandths of a byte.
fn drafted_memory_millis(memory_millis: u128) -> u128 {
    let peak = memory_millis / 1000;
    let wanted = (peak as f64 * HEADROOM).ceil() as u128;
    let step = u128::from(MEMORY_STEP);
    wanted.div_ceil(step) * step * 1000
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolSize {
    pub replicas: u32,
    pub cpu: Quantity,
    pub memory: Quantity,
    /// Whether `replicas` is an estimate from a charter that lets agents run,
    /// where the planner counts each accepted agent's own `atOnce`. The
    /// count is the same either way; this says how far to trust it.
    pub estimated: bool,
}

pub fn worker_pool<'a>(allocations: impl IntoIterator<Item = &'a WorkloadAllocation>) -> PoolSize {
    sized(allocations.into_iter().map(|a| Runs {
        cpu_millis: a.cpu.millis(),
        memory_millis: a.memory.millis(),
        at_once: a.at_once,
    }))
}

/// The pool that a charter's allocations make room for, before any task is
/// accepted: one worker for AX's canary, one for each run that a team's
/// allocation allows at once, and one for each of the draft's. A team's
/// runs are counted as Tenir drafts a task from a trial under the draft
/// allocation: no more CPU than the draft's, and no more memory than the
/// trial's peak with headroom, so up to [`HEADROOM`] times the draft's,
/// rounded up. Neither is more than the team's allocation split evenly over
/// its runs. A task that asks for bigger runs, within its team's
/// allocation, makes every worker bigger.
pub fn charter_pool<'a>(
    teams: impl IntoIterator<Item = &'a Allocation>,
    draft: Option<&Allocation>,
) -> PoolSize {
    let teams = teams.into_iter().map(|team| {
        let runs = u128::from(team.at_once.max(1));
        let cap = |as_drafted: Option<u128>, share: u128| match as_drafted {
            Some(drafted) => (share / runs).min(drafted),
            None => share / runs,
        };
        Runs {
            cpu_millis: cap(draft.map(|d| d.cpu.millis()), team.cpu.millis()),
            memory_millis: cap(
                draft.map(|d| drafted_memory_millis(d.memory.millis())),
                team.memory.millis(),
            ),
            at_once: team.at_once,
        }
    });
    let trials = draft.map(|d| Runs {
        cpu_millis: d.cpu.millis(),
        memory_millis: d.memory.millis(),
        at_once: d.at_once,
    });
    sized(teams.chain(trials))
}

/// So many runs at once, each of this much CPU and memory, in thousandths.
struct Runs {
    cpu_millis: u128,
    memory_millis: u128,
    at_once: u32,
}

fn sized(runs: impl Iterator<Item = Runs>) -> PoolSize {
    let default = |text| Quantity::parse(text).expect("a valid default");
    let mut size = PoolSize {
        replicas: 1,
        cpu: default(DEFAULT_CPU),
        memory: default(DEFAULT_MEMORY),
        estimated: false,
    };
    for run in runs {
        size.replicas = size.replicas.saturating_add(run.at_once);
        let cpu = run.cpu_millis + OVERHEAD_CPU_MILLIS;
        if cpu > size.cpu.millis() {
            size.cpu = cores(cpu);
        }
        let memory = run.memory_millis.div_ceil(MIB_MILLIS) + OVERHEAD_MEMORY_MIB;
        if memory * MIB_MILLIS > size.memory.millis() {
            size.memory = mebibytes(memory);
        }
    }
    size
}

/// Millicores, as whole cores when they are.
pub(crate) fn cores(millis: u128) -> Quantity {
    let text = if millis.is_multiple_of(1000) {
        (millis / 1000).to_string()
    } else {
        format!("{millis}m")
    };
    Quantity::parse(&text).unwrap_or_else(|e| unreachable!("{text}: {e}"))
}

/// Mebibytes, as gibibytes when they are.
pub(crate) fn mebibytes(mib: u128) -> Quantity {
    let text = if mib.is_multiple_of(1024) {
        format!("{}Gi", mib / 1024)
    } else {
        format!("{mib}Mi")
    };
    Quantity::parse(&text).unwrap_or_else(|e| unreachable!("{text}: {e}"))
}

/// How many pods the door runs, and what each requests: Envoy's 100m and
/// 128Mi and the key relay's 10m and 32Mi (`packs/door/templates/door.yaml`,
/// which a test reads).
pub const DOOR_PODS: u128 = 2;
pub const DOOR_POD_CPU_MILLIS: u128 = 110;
pub const DOOR_POD_MEMORY_MIB: u128 = 160;

/// What the door and the teams' session drivers request, which no pack's
/// `room` counts: the door's pods when `door`, the door being in the build,
/// and a session driver's two pods for each of `teams`, the teams with an
/// accepted agent.
pub fn agents_parts<'a>(
    door: bool,
    teams: impl IntoIterator<Item = &'a tenir_record::Name>,
) -> Vec<crate::requirements::Part> {
    use crate::render::session_driver::{CPU_M, MEMORY_MI, REPLICAS};
    const MIB: u128 = 1 << 20;
    let pods = |n: u128, what: String, cpu: u128, mib: u128| crate::requirements::Part {
        what: format!("{what}, {n} pods of {cpu}m and {mib}Mi"),
        cpu_millis: n * cpu,
        memory_bytes: n * mib * MIB,
    };
    let drivers: Vec<_> = teams
        .into_iter()
        .map(|team| {
            pods(
                u128::from(REPLICAS),
                format!("the session driver of team {team}"),
                u128::from(CPU_M),
                u128::from(MEMORY_MI),
            )
        })
        .collect();
    let mut parts = Vec::new();
    if door {
        parts.push(pods(
            DOOR_PODS,
            "the door".to_owned(),
            DOOR_POD_CPU_MILLIS,
            DOOR_POD_MEMORY_MIB,
        ));
    }
    parts.extend(drivers);
    parts
}

/// The worker pool as a component's parameters size it, the pack's
/// defaults for those not given: how many workers, and what each requests.
/// Nothing when one cannot be read.
pub fn pool_of(
    component: &tenir_record::platform::Component,
    pack: &crate::Pack,
) -> Option<PoolSize> {
    use tenir_record::platform::Parameter;
    let value = |name: &str| match component.parameters.get(name) {
        Some(Parameter::Text(text)) => Some(text.clone()),
        Some(Parameter::Number(number)) => Some(number.to_string()),
        Some(_) => None,
        None => pack
            .parameters
            .iter()
            .find(|p| p.name == name)
            .and_then(|p| p.default.clone()),
    };
    Some(PoolSize {
        replicas: value("size")?.parse().ok()?,
        cpu: Quantity::parse(&value("workerCpu")?).ok()?,
        memory: Quantity::parse(&value("workerMemory")?).ok()?,
        estimated: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allocation(cpu: &str, memory: &str, at_once: u32) -> WorkloadAllocation {
        WorkloadAllocation {
            cpu: Quantity::parse(cpu).unwrap(),
            memory: Quantity::parse(memory).unwrap(),
            at_once,
        }
    }

    fn shown(size: &PoolSize) -> (u32, &str, &str) {
        (size.replicas, size.cpu.as_str(), size.memory.as_str())
    }

    #[test]
    fn no_workload_leaves_one_worker_for_the_canary() {
        assert_eq!(shown(&worker_pool([])), (1, "500m", "512Mi"));
    }

    #[test]
    fn one_workload_gets_a_worker_per_run_and_one_more() {
        let one = [allocation("1", "2Gi", 3)];
        assert_eq!(shown(&worker_pool(&one)), (4, "1250m", "2304Mi"));
    }

    #[test]
    fn several_workloads_add_up_and_the_largest_run_fits() {
        let several = [
            allocation("500m", "1Gi", 1),
            allocation("2", "512Mi", 2),
            allocation("1", "4Gi", 1),
        ];
        assert_eq!(shown(&worker_pool(&several)), (5, "2250m", "4352Mi"));
    }

    #[test]
    fn a_run_as_big_as_the_canary_s_worker_gets_a_bigger_one() {
        assert_eq!(
            shown(&worker_pool(&[allocation("250m", "256Mi", 1)])),
            (2, "500m", "512Mi")
        );
        assert_eq!(
            shown(&worker_pool(&[allocation("500m", "512Mi", 1)])),
            (2, "750m", "768Mi")
        );
        assert_eq!(
            shown(&worker_pool(&[allocation("750m", "768Mi", 1)])),
            (2, "1", "1Gi")
        );
    }

    fn share(cpu: &str, memory: &str, at_once: u32) -> Allocation {
        Allocation {
            cpu: Quantity::parse(cpu).unwrap(),
            memory: Quantity::parse(memory).unwrap(),
            at_once,
            expires_after: None,
            sessions: None,
            gpus: std::collections::BTreeMap::new(),
            proofs: None,
        }
    }

    /// `tenir onboard`'s charter: one team of one run at once, and a draft
    /// of 500m and 512Mi. The team's run is counted as Tenir drafts it from
    /// a trial that peaked at the draft's 512Mi: 500m, and 768Mi with
    /// headroom, which the team's 1Gi allows.
    #[test]
    fn the_quickstart_s_charter_makes_room_for_three_workers() {
        let team = share("1", "1Gi", 1);
        let draft = share("500m", "512Mi", 1);
        assert_eq!(
            shown(&charter_pool([&team], Some(&draft))),
            (3, "750m", "1Gi")
        );
    }

    /// A drafted run's memory is the trial's peak with headroom, rounded up
    /// to 64Mi, as `tenir-keeper`'s draft has it, and never more than the
    /// team's share of a run.
    #[test]
    fn a_drafted_run_s_memory_has_headroom_within_the_share() {
        let draft = share("500m", "300Mi", 1);
        let ample = share("1", "4Gi", 1);
        assert_eq!(
            shown(&charter_pool([&ample], Some(&draft))),
            (3, "750m", "768Mi"),
            "300Mi with headroom is 450Mi, rounded up to 512Mi"
        );
        let tight = share("1", "600Mi", 1);
        assert_eq!(
            shown(&charter_pool([&tight], Some(&share("500m", "512Mi", 1)))),
            (3, "750m", "856Mi"),
            "the share's 600Mi, not 768Mi"
        );
    }

    #[test]
    fn without_a_draft_a_team_s_share_is_split_over_its_runs() {
        let team = share("2", "4Gi", 2);
        assert_eq!(shown(&charter_pool([&team], None)), (3, "1250m", "2304Mi"));
    }

    #[test]
    fn a_small_share_and_a_large_draft_add_their_runs() {
        let small = share("200m", "256Mi", 2);
        let other = share("4", "8Gi", 1);
        let draft = share("1", "2Gi", 1);
        assert_eq!(
            shown(&charter_pool([&small, &other], Some(&draft))),
            (5, "1250m", "3328Mi")
        );
    }

    #[test]
    fn no_allocation_leaves_the_canary_s_worker() {
        assert_eq!(shown(&charter_pool([], None)), (1, "500m", "512Mi"));
    }

    /// Each pack's `room` is the sum of what its own pods request, and its
    /// `largestPod` the one of them that asks the most, as the pack's own
    /// manifests say: the templates of AX and Tenir, one pod's containers
    /// to a file, and for Agent Substrate, whose pods come from upstream's
    /// manifests, the table of `docs/reference/upstream.md` that its
    /// `room` cites.
    #[test]
    fn each_pack_s_largest_pod_is_what_its_own_manifests_request() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let index = crate::Index::builtin().unwrap();
        let declared = |pack: &str| {
            let pack = index.get(pack).unwrap();
            pack.requires
                .iter()
                .find_map(|r| match &r.check {
                    crate::Check::Room {
                        cpu,
                        memory,
                        largest_pod: Some(pod),
                    } => Some((
                        (cpu.millis(), memory.millis() / 1000 / (1 << 20)),
                        (
                            pod.name.clone(),
                            pod.cpu.millis(),
                            pod.memory.millis() / 1000 / (1 << 20),
                        ),
                    )),
                    _ => None,
                })
                .unwrap()
        };
        // (name, CPU in millicores, memory in MiB) of each pod.
        type Pods = Vec<(String, u128, u128)>;
        let mut pods: Vec<(&str, Pods)> = Vec::new();
        for pack in ["ax", "tenir"] {
            let mut found = Vec::new();
            let dir = root.join("packs").join(pack).join("templates");
            for file in std::fs::read_dir(dir).unwrap() {
                let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
                let (mut cpu, mut mib) = (0, 0);
                for line in text.lines() {
                    let Some(requests) = line.trim().strip_prefix("requests: { cpu: ") else {
                        continue;
                    };
                    let (c, rest) = requests.split_once("m, memory: ").unwrap();
                    cpu += c.parse::<u128>().unwrap();
                    mib += rest.trim_end_matches("Mi }").parse::<u128>().unwrap();
                }
                if cpu == 0 && mib == 0 {
                    continue;
                }
                let workload = text
                    .split("\n---")
                    .find(|d| d.contains("kind: Deployment") || d.contains("kind: StatefulSet"))
                    .unwrap();
                let name = workload
                    .lines()
                    .find_map(|l| l.strip_prefix("  name: "))
                    .unwrap();
                found.push((name.to_owned(), cpu, mib));
            }
            pods.push((pack, found));
        }
        let upstream = std::fs::read_to_string(root.join("docs/reference/upstream.md")).unwrap();
        let table = upstream
            .split("## Agent Substrate's requests as Tenir installs it")
            .nth(1)
            .and_then(|rest| rest.split("\n## ").next())
            .unwrap();
        let mut substrate = Vec::new();
        for row in table.lines().filter(|l| l.starts_with("| `")) {
            let cells: Vec<&str> = row.split('|').map(str::trim).collect();
            let (Some(cpu), Some(mib)) =
                (cells[2].strip_suffix('m'), cells[3].strip_suffix(" MiB"))
            else {
                continue;
            };
            let name = cells[1].split('`').nth(1).unwrap();
            substrate.push((name.to_owned(), cpu.parse().unwrap(), mib.parse().unwrap()));
        }
        pods.push(("agent-substrate", substrate));
        for (pack, pods) in pods {
            let (room, largest) = declared(pack);
            let sum = pods
                .iter()
                .fold((0, 0), |(c, m), (_, cpu, mib)| (c + cpu, m + mib));
            assert_eq!(sum, room, "{pack}'s room is its pods' sum: {pods:?}");
            let most = pods
                .iter()
                .max_by_key(|(_, cpu, mib)| (*cpu, *mib))
                .unwrap();
            assert!(
                pods.iter().all(|(_, _, mib)| mib <= &most.2),
                "{pack}: one pod asks the most of both"
            );
            assert_eq!(largest, most.clone(), "{pack}'s largest pod");
        }
    }

    /// The door's pods request what [`DOOR_POD_CPU_MILLIS`] and
    /// [`DOOR_POD_MEMORY_MIB`] say, and there are [`DOOR_PODS`] of them.
    #[test]
    fn the_door_s_room_is_what_its_template_requests() {
        let template = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../packs/door/templates/door.yaml"),
        )
        .unwrap();
        let mut cpu = 0;
        let mut mib = 0;
        for line in template.lines() {
            let Some(requests) = line.trim().strip_prefix("requests: { cpu: ") else {
                continue;
            };
            let (c, rest) = requests.split_once("m, memory: ").unwrap();
            cpu += c.parse::<u128>().unwrap();
            mib += rest.trim_end_matches("Mi }").parse::<u128>().unwrap();
        }
        assert_eq!((cpu, mib), (DOOR_POD_CPU_MILLIS, DOOR_POD_MEMORY_MIB));
        assert!(
            template.contains(&format!("  replicas: {DOOR_PODS}\n")),
            "the door's replicas"
        );
    }
}
