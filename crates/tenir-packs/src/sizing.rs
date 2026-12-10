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

/// The smallest session that a team's share is counted against: the sandbox
/// overhead that every worker has besides its run's limits. A session whose
/// limits are smaller than this is not one that a worker is sized for, so
/// a team's CPU and memory cannot hold more sessions than
/// `share / smallest`, and the planner's count of workers cannot pass it.
pub const SMALLEST_SESSION_CPU_MILLIS: u128 = OVERHEAD_CPU_MILLIS;
pub const SMALLEST_SESSION_MEMORY_MIB: u128 = OVERHEAD_MEMORY_MIB;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolSize {
    pub replicas: u32,
    pub cpu: Quantity,
    pub memory: Quantity,
    /// Whether `replicas` is an estimate, not the planner's count: it is
    /// counted from a charter that lets agents run, where the planner counts
    /// each accepted agent's own `atOnce`.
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
    pool_of(teams, draft, false)
}

/// The pool for a charter that lets agents run, which is an estimate.
///
/// A team's `atOnce` counts its tasks' runs only. The planner counts each
/// accepted agent's own `atOnce`, in sessions, which the gate holds to the
/// team's CPU and memory alone (design 19.8): sixteen small sessions in a team
/// with `atOnce: 3` make 16 workers where the team's `atOnce` says 3. No
/// charter says how many agents there will be, but the team's CPU and
/// memory, against the [smallest session](SMALLEST_SESSION_CPU_MILLIS), and
/// its cap on sessions where it has one, bound the count the planner cannot
/// pass. A team's runs are counted at that bound where it is above the team's
/// `atOnce`, and the pool says that it is an estimate.
pub fn charter_pool_with_agents<'a>(
    teams: impl IntoIterator<Item = &'a Allocation>,
    draft: Option<&Allocation>,
) -> PoolSize {
    pool_of(teams, draft, true)
}

/// The most sessions that a team may have running at once under the
/// charter, as far as the charter says: its CPU and memory against the
/// smallest session, and its cap on sessions.
fn sessions_bound(team: &Allocation) -> u32 {
    let by_cpu = team.cpu.millis() / SMALLEST_SESSION_CPU_MILLIS;
    let by_memory = team.memory.millis() / (SMALLEST_SESSION_MEMORY_MIB * MIB_MILLIS);
    let bound = by_cpu.min(by_memory);
    let bound = team
        .sessions
        .map_or(bound, |cap| bound.min(u128::from(cap)));
    u32::try_from(bound).unwrap_or(u32::MAX)
}

fn pool_of<'a>(
    teams: impl IntoIterator<Item = &'a Allocation>,
    draft: Option<&Allocation>,
    agents: bool,
) -> PoolSize {
    let mut extra: u32 = 0;
    let teams = teams.into_iter().map(|team| {
        if agents {
            extra = extra.saturating_add(sessions_bound(team).saturating_sub(team.at_once));
        }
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
    let teams: Vec<Runs> = teams.collect();
    let mut size = sized(teams.into_iter().chain(trials));
    size.replicas = size.replicas.saturating_add(extra);
    size.estimated = agents;
    size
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
}
