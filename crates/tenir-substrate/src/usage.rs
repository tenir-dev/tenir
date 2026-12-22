// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One actor's use of CPU and memory, from the usage records its worker
//! writes to its own log (`docs/reference/upstream.md`, Usage records): an `initial` record
//! after resume, `periodic` ones on the worker's timer, and a `final` one
//! when the activation is torn down, which deleting the task does.
//!
//! CPU seconds are the highest `ate.stats.cpu.time` of each epoch, summed,
//! because the counter restarts with each `ate.actor.epoch`. Peak memory is
//! the highest `ate.stats.memory.peak`.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::logs::{ActorRef, stamped};

pub const USAGE_MESSAGE: &str = "Actor usage sampled";

#[derive(Debug, Clone, PartialEq)]
pub struct Usage {
    pub cpu_seconds: f64,
    pub peak_memory_bytes: u64,
    /// Whether the `final` record is there, so the figures are complete.
    pub complete: bool,
    pub records: usize,
}

pub fn usage(worker_log: &str, actor: &ActorRef) -> Usage {
    let mut by_epoch: BTreeMap<i64, f64> = BTreeMap::new();
    let mut peak = 0u64;
    let mut complete = false;
    let mut records = 0;
    for entry in worker_log
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(stamped(l).1).ok())
    {
        if entry["msg"].as_str() != Some(USAGE_MESSAGE) || !actor.matches(&entry) {
            continue;
        }
        records += 1;
        let epoch = entry["ate.actor.epoch"].as_i64().unwrap_or_default();
        let cpu = entry["ate.stats.cpu.time"].as_f64().unwrap_or_default();
        let highest = by_epoch.entry(epoch).or_insert(0.0);
        if cpu > *highest {
            *highest = cpu;
        }
        peak = peak.max(entry["ate.stats.memory.peak"].as_u64().unwrap_or_default());
        complete |= entry["ate.stats.kind"].as_str() == Some("final");
    }
    Usage {
        cpu_seconds: by_epoch.values().sum(),
        peak_memory_bytes: peak,
        complete,
        records,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(kind: &str, epoch: i64, cpu: f64, peak: u64) -> String {
        serde_json::json!({
            "time": "2026-11-17T13:21:28Z", "level": "INFO", "msg": USAGE_MESSAGE,
            "ate.atespace": "default", "ate.actor.uid": "37f96da5", "ate.template.name": "t-tmpl-1",
            "ate.stats.kind": kind, "ate.actor.epoch": epoch, "ate.stats.cpu.time": cpu,
            "ate.stats.memory.peak": peak,
        })
        .to_string()
    }

    #[test]
    fn cpu_adds_up_across_epochs_and_peak_memory_is_the_highest() {
        let log = [
            record("initial", 1, 0.05, 23_572_480),
            record("periodic", 1, 20.16, 107_298_816),
            "a line from another source".into(),
            record("initial", 2, 0.01, 30_000_000),
            record("final", 2, 4.5, 40_000_000),
        ]
        .join("\n");
        let actor = ActorRef {
            atespace: "default".into(),
            template: "t-tmpl-1".into(),
            uid: String::new(),
        };
        let got = usage(&log, &actor);
        assert!((got.cpu_seconds - 24.66).abs() < 1e-9, "{got:?}");
        assert_eq!(got.peak_memory_bytes, 107_298_816);
        assert!(got.complete);
        assert_eq!(got.records, 4);
    }
}
