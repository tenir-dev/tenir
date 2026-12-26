// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the server of a version says of itself while a proof sends its calls:
//! how full its cache was, how much it found there, and whether requests had to
//! wait or to give their place. Prometheus has it, and the entry of the proof
//! keeps it beside what was measured.
//!
//! It judges nothing. A number that Prometheus does not have is left out, and
//! the entry says so.
//!
//! One of the numbers is used after the proof: how many calls a copy had at a
//! time under the highest load at which a class kept its promise. More copies
//! come by it ([`tenir_record::model::scaling`]), and without it none do.

pub(crate) use tenir_packs::render::model_scale::prometheus_address as address;
use tenir_packs::render::model_scale::{calls_over, series_of};
use tenir_record::changelog::{CheckRecord, CheckResult};
use tenir_record::model::scaling::{IN_FLIGHT, in_flight};
use tenir_record::model::{ModelVersion, PlacedModel};

use super::super::on_cluster::OnCluster;
use super::super::proof::verdict::missed;
use super::super::proof::{Done, Ran, Sent};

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
    let of = series_of(model, version);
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
    checks.extend(held_at_once(on, address, &of, model, version, ran, done).await?);
    Ok(checks)
}

/// How many calls one copy had at a time under the highest load at which the
/// class kept its promise, for a Job that sent one class with a promise alone.
/// The other Jobs say nothing of it: all classes together are sent at their
/// lowest load, and what promises nothing breaks nothing.
async fn held_at_once(
    on: &dyn OnCluster,
    address: &str,
    of: &str,
    model: &PlacedModel,
    version: &ModelVersion,
    ran: &Ran,
    done: &Done,
) -> Result<Option<CheckRecord>, String> {
    let mut classes = model.classes.iter();
    let promises = done
        .alone
        .as_ref()
        .is_some_and(|alone| classes.any(|c| c.name == *alone && c.promise.slo().is_some()));
    let kept = |(_, stage): &(usize, &Sent)| missed(model, &stage.classes).is_empty();
    let stages = done.stages.iter().enumerate().take_while(kept);
    let Some((n, sent)) = stages.last().filter(|_| promises) else {
        return Ok(None);
    };
    let seconds = sent.ended.as_jiff().duration_since(sent.began.as_jiff());
    let query = calls_over(of, seconds.as_secs().max(1));
    let all = on.number(address, &query, sent.ended).await?;
    let one = all.map(|all| all / f64::from(version.replicas.max(1)));
    let (result, evidence) = match one.filter(|one| *one > 0.0) {
        Some(one) => (CheckResult::Passed, in_flight(one, n + 1)),
        None => (
            CheckResult::Unknown,
            "Prometheus has no number for the calls that the server had at a time, so nothing says when one more copy is needed".to_owned(),
        ),
    };
    Ok(Some(CheckRecord {
        name: IN_FLIGHT.to_owned(),
        result,
        at: ran.finished,
        evidence,
    }))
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
