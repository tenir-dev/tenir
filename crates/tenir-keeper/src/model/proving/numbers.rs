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
use tenir_record::model::scaling::{Held, IN_FLIGHT, in_flight};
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
/// Where it missed no load, one copy holds that many at least.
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
    let kept = |sent: &&Sent| missed(model, &sent.classes).is_empty();
    let kept = done.stages.iter().take_while(kept).count();
    let Some(sent) = kept.checked_sub(1).filter(|_| promises) else {
        return Ok(None);
    };
    let sent = &done.stages[sent];
    let seconds = sent.ended.as_jiff().duration_since(sent.began.as_jiff());
    let query = calls_over(of, seconds.as_secs().max(1));
    let all = on.number(address, &query, sent.ended).await?;
    let one = all.map(|all| all / f64::from(version.replicas.max(1)));
    let (result, evidence) = match one.filter(|one| *one > 0.0) {
        Some(one) if kept < done.stages.len() => {
            (CheckResult::Passed, in_flight(Held::Most(one), kept))
        }
        Some(one) => (CheckResult::Passed, in_flight(Held::AtLeast(one), kept)),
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

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use k8s_openapi::api::batch::v1::Job;
    use tenir_record::values::Timestamp;
    use tenir_record::{Name, Snapshot};

    use super::super::super::on_cluster::{Answer, Fetches, Server};
    use super::super::super::proof::{Ended, Measured};
    use super::*;

    /// A Prometheus that has a number for each time that it is asked for.
    struct At(Vec<(Timestamp, f64)>, Mutex<Vec<String>>);

    impl OnCluster for At {
        fn fetches<'a>(&'a self, _: &'a Name) -> Answer<'a, Fetches> {
            Box::pin(async { Ok(Fetches::default()) })
        }
        fn log<'a>(&'a self, _: &'a Name, _: &'a str) -> Answer<'a, String> {
            Box::pin(async { Ok(String::new()) })
        }
        fn start<'a>(&'a self, _: &'a Name, _: &'a Job) -> Answer<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn delete<'a>(&'a self, _: &'a Name, _: &'a str) -> Answer<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn node_answers<'a>(&'a self, _: &'a str) -> Answer<'a, Option<bool>> {
            Box::pin(async { Ok(None) })
        }
        fn server<'a>(&'a self, _: &'a Name, _: &'a str, _: u32) -> Answer<'a, Server> {
            Box::pin(async { Ok(Server::Ready) })
        }
        fn number<'a>(
            &'a self,
            _: &'a str,
            query: &'a str,
            at: Timestamp,
        ) -> Answer<'a, Option<f64>> {
            self.1.lock().unwrap().push(query.to_owned());
            let found = self.0.iter().find(|(then, _)| *then == at);
            Box::pin(async move { Ok(found.map(|(_, number)| *number)) })
        }
    }

    /// Which stage the number is of: the last that was kept before one was
    /// missed, over its own time.
    #[tokio::test]
    async fn one_copy_holds_what_it_had_at_the_last_load_that_it_bore() {
        let tree = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/models-serving");
        let record = Snapshot::from_dir(&tree).unwrap().0;
        let platform = record.platforms.values().next().unwrap();
        let model = &platform.models[0];
        let minute = |n: usize| Timestamp::parse(&format!("2026-12-05T10:{n:02}:00Z")).unwrap();
        let held = |class: &'static str, kept: &'static [u64]| async move {
            let stages = kept.iter().enumerate().map(|(n, kept)| Sent {
                // The stages last longer the higher the load is.
                began: minute(10 * n),
                ended: minute(10 * n + n + 1),
                classes: vec![Measured {
                    class: Name::new(class).unwrap(),
                    sent: 1_000,
                    seconds: 60,
                    flight: 100,
                    enough: None,
                    answered: 1_000,
                    kept: Some(*kept),
                    ttft: None,
                    tpot: None,
                    waited: None,
                }],
            });
            let done = Done {
                of: String::new(),
                number: 1,
                alone: Some(Name::new(class).unwrap()),
                stages: stages.collect(),
                ended: Ended::Whole,
                without: Vec::new(),
                seconds: 60,
                reports: String::new(),
            };
            let ran = Ran {
                class: done.alone.clone(),
                ended: Ok(done.clone()),
                started: minute(0),
                finished: minute(50),
                gpu_seconds: 60,
            };
            let on = At(
                (0..kept.len())
                    .map(|n| (minute(10 * n + n + 1), 10.0 * (n + 1) as f64))
                    .collect(),
                Mutex::default(),
            );
            let version = &model.versions[0];
            let check = held_at_once(&on, "http://here", "{a=\"b\"}", model, version, &ran, &done);
            let check = check.await.unwrap();
            let asked = on.1.lock().unwrap().join("; ");
            (check.map(|check| check.evidence), asked)
        };
        // 99 out of 100 are promised.
        let (said, asked) = held("chat", &[1_000, 995, 990, 989, 1_000]).await;
        let said = said.unwrap();
        assert!(
            said.starts_with("30.00 calls at a time on one copy, on average over stage 3"),
            "{said}"
        );
        assert!(asked.contains("[180s]"), "{asked}");
        // The first load was too much: that one is no proof that passed.
        assert_eq!(held("chat", &[989, 1_000]).await.0, None);
        let (said, _) = held("chat", &[1_000, 1_000]).await;
        let said = said.unwrap();
        assert!(
            said.starts_with("20.00 calls at a time on one copy at least"),
            "{said}"
        );
        // What promises nothing says nothing of it.
        assert_eq!(held("batch", &[1_000]).await.0, None);
    }
}
