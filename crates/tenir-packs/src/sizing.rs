// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The worker pool's size, from the accepted workloads and the draft
//! allocation, under which trials run: one worker for every run that may
//! exist at once, plus one, so that a run can start while another ends, and
//! each worker big enough for the largest run in CPU and in memory, with room
//! for the sandbox itself. Without workloads the pool still has one worker,
//! for AX's canary task.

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

const MIB_MILLIS: u128 = (1 << 20) * 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolSize {
    pub replicas: u32,
    pub cpu: Quantity,
    pub memory: Quantity,
}

pub fn worker_pool<'a>(allocations: impl IntoIterator<Item = &'a WorkloadAllocation>) -> PoolSize {
    let default = |text| Quantity::parse(text).expect("a valid default");
    let mut size = PoolSize {
        replicas: 1,
        cpu: default(DEFAULT_CPU),
        memory: default(DEFAULT_MEMORY),
    };
    for allocation in allocations {
        size.replicas = size.replicas.saturating_add(allocation.at_once);
        let cpu = allocation.cpu.millis() + OVERHEAD_CPU_MILLIS;
        if cpu > size.cpu.millis() {
            size.cpu = cores(cpu);
        }
        let memory = allocation.memory.millis().div_ceil(MIB_MILLIS) + OVERHEAD_MEMORY_MIB;
        if memory * MIB_MILLIS > size.memory.millis() {
            size.memory = mebibytes(memory);
        }
    }
    size
}

/// Millicores, as whole cores when they are.
fn cores(millis: u128) -> Quantity {
    let text = if millis.is_multiple_of(1000) {
        (millis / 1000).to_string()
    } else {
        format!("{millis}m")
    };
    Quantity::parse(&text).unwrap_or_else(|e| unreachable!("{text}: {e}"))
}

/// Mebibytes, as gibibytes when they are.
fn mebibytes(mib: u128) -> Quantity {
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
}
