// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The fault and conflict scenarios again, with the engine on, on a
//! stand-in for the model. Each scenario's outcome is checked as it is with
//! the engine off. Then: no planted secret reached the model, every job
//! stayed inside its limits, and none needed a correction. Whether each
//! explanation names the true cause needs a real model.

use anyhow::ensure;
use tenir_engine::Limits;
use tenir_engine::adk::CORRECTIONS;

use super::{conflict_allocation, conflict_reach, fault_step, fault_version, fault_worker};
use crate::cluster::Cluster;

pub async fn run(cluster: &Cluster) -> anyhow::Result<()> {
    let requests = crate::standin::start().await?;
    println!("== conflict-reach, with the engine");
    conflict_reach::run(cluster).await?;
    println!("== conflict-allocation, with the engine");
    conflict_allocation::run(cluster).await?;
    println!("== fault-version, with the engine");
    fault_version::run(cluster).await?;
    println!("== fault-step, with the engine");
    fault_step::run(cluster).await?;
    println!("== fault-worker, with the engine");
    fault_worker::run(cluster).await?;

    let requests = requests.0.lock().expect("the requests").clone();
    ensure!(!requests.is_empty(), "the engine was never asked");
    let planted = conflict_reach::planted();
    let mut corrections = 0;
    let mut longest = 0;
    // The line that held it did reach the model, with the secret taken
    // out: else "no planted secret reached it" holds of nothing.
    let mut redacted = 0;
    for request in &requests {
        let text = request.to_string();
        ensure!(
            !text.contains(&planted),
            "a planted secret reached the model"
        );
        if text.contains("nosy: GITHUB_TOKEN=[REDACTED_SECRET:") {
            redacted += 1;
        }
        let messages = request["messages"].as_array().cloned().unwrap_or_default();
        longest = longest.max(messages.iter().filter(|m| m["role"] == "assistant").count());
        if messages.iter().any(|m| {
            m["role"] == "user"
                && m["content"]
                    .as_str()
                    .is_some_and(|c| c.contains("did not match the required schema"))
        }) {
            corrections += 1;
        }
    }
    ensure!(
        redacted > 0,
        "the line that held the planted secret never reached the model"
    );
    println!("  the planted line reached the model {redacted} times, its secret taken out");
    let limits = Limits::default();
    println!(
        "  the engine was asked {} times; the longest job took {} answers, of {} turns and {CORRECTIONS} corrections at most; {corrections} corrections",
        requests.len(),
        longest + 1,
        limits.turns
    );
    ensure!(longest < limits.turns as usize, "a job went past its turns");
    ensure!(
        corrections == 0,
        "{corrections} answers needed a correction"
    );
    Ok(())
}
