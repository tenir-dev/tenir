// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the server of a version says of itself while a proof sends its calls:
//! how full its cache was, how much it found there, and whether requests had to
//! wait or to give their place. Prometheus has it, and the entry of the proof
//! keeps it beside what was measured.
//!
//! It judges nothing. A number that Prometheus does not have is left out, and
//! the entry says so.

use tenir_packs::needs::PROMETHEUS;
use tenir_packs::render::model_door::{models_namespace, version_name};
use tenir_record::changelog::{CheckRecord, CheckResult};
use tenir_record::charter::Charter;
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::platform::Platform;

use super::super::on_cluster::OnCluster;
use super::super::proof::{Done, Ran, Sent};

/// Where the pack `prometheus` answers. Its policy lets the keeper's pods in, by
/// their label, and nobody else.
const OWN: &str = "http://prometheus.tenir-prometheus.svc:9090";

/// The Prometheus that has the numbers of the servers: the one that the charter
/// names, or Tenir's own.
pub(crate) fn address(charter: &Charter, platform: &Platform) -> Option<String> {
    let named = charter.must_reuse.prometheus.as_ref();
    let own = || platform.component(PROMETHEUS).map(|_| OWN.to_owned());
    named.map(|at| at.as_str().to_owned()).or_else(own)
}

/// A number of the server's: what it is called, how its value is said, and the
/// query of it.
type Number = (&'static str, fn(f64) -> String, String);

/// The numbers of one stage, over `seconds` until it ended.
fn queries(of: &str, seconds: i64) -> [Number; 4] {
    // Counters are read at both ends: `increase` makes a guess between them.
    let grew = |metric: &str| format!("(sum({metric}{of}) - sum({metric}{of} offset {seconds}s))");
    let most = |metric: &str| format!("max(max_over_time({metric}{of}[{seconds}s]))");
    [
        (
            "the cache in use",
            |n| format!("{}% of its cache in use at most", percent(n)),
            most("vllm:kv_cache_usage_perc"),
        ),
        (
            "the hit rate",
            |n| format!("{}% of the prompts' tokens found there", percent(n)),
            format!(
                "{} / {}",
                grew("vllm:prefix_cache_hits_total"),
                grew("vllm:prefix_cache_queries_total")
            ),
        ),
        (
            "the preemptions",
            |n| format!("{n:.0} times a request gave its place to another"),
            grew("vllm:num_preemptions_total"),
        ),
        (
            "the queue",
            |n| format!("{n:.0} requests waiting on one copy at most"),
            most("vllm:num_requests_waiting"),
        ),
    ]
}

fn percent(share: f64) -> String {
    format!("{:.1}", share * 100.0)
}

/// What the server said over one stage, or that Prometheus does not answer.
async fn stage(
    on: &dyn OnCluster,
    address: &str,
    of: &str,
    sent: &Sent,
) -> Result<(CheckResult, String), String> {
    let seconds = sent.ended.as_jiff().duration_since(sent.began.as_jiff());
    let (mut said, mut without) = (Vec::new(), Vec::new());
    for (called, says, query) in queries(of, seconds.as_secs().max(1)) {
        // A counter that began again in between says less than nothing.
        match on.number(address, &query, sent.ended).await? {
            Some(number) if number >= 0.0 => said.push(says(number)),
            _ => without.push(called),
        }
    }
    let result = if said.is_empty() {
        CheckResult::Unknown
    } else {
        CheckResult::Passed
    };
    let mut evidence = said.join(", ");
    if !without.is_empty() {
        let lacks = format!("Prometheus has no number for {}", without.join(", "));
        evidence = if evidence.is_empty() {
            lacks
        } else {
            format!("{evidence}; {lacks}")
        };
    }
    Ok((result, evidence))
}

/// A check for each stage that `done` measured. An error says why Prometheus
/// does not answer now.
pub(super) async fn of(
    on: &dyn OnCluster,
    address: &str,
    model: &PlacedModel,
    version: &ModelVersion,
    ran: &Ran,
    done: &Done,
) -> Result<Vec<CheckRecord>, String> {
    let of = format!(
        "{{namespace=\"{}\",version=\"{}\"}}",
        models_namespace(&model.team),
        version_name(model, version)
    );
    let mut checks = Vec::new();
    for (n, sent) in done.stages.iter().enumerate() {
        let (result, evidence) = stage(on, address, &of, sent).await?;
        checks.push(CheckRecord {
            name: format!("server at stage {}", n + 1),
            result,
            at: ran.finished,
            evidence,
        });
    }
    Ok(checks)
}

/// The check that says that there are none, and `why`.
pub(super) fn none(ran: &Ran, why: &str) -> CheckRecord {
    CheckRecord {
        name: "server".to_owned(),
        result: CheckResult::Unknown,
        at: ran.finished,
        evidence: format!("without what the server says of itself: {why}"),
    }
}
