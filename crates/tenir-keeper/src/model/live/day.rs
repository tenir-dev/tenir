// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How often a model was called in the last day, for whoever is about to
//! retire it.
//!
//! The door counts its answers by model, and by whether a call named its
//! class. No number of its says who called: that is in its log alone, which
//! nobody keeps.

use std::time::Duration;

use tenir_api::leaving::{self, Calls};
use tenir_record::Snapshot;
use tenir_record::values::{Timestamp, WorkloadRef};

use super::counted::{Looks, Page, pages};
use super::prometheus::{Prometheus, Series};
use super::{BLIND_AFTER, at, queries, time, until};

const DAY: Duration = Duration::from_secs(24 * 3_600);
/// Whoever asks waits for the answer, and gives up after ten seconds.
const WITHIN: Duration = Duration::from_secs(7);

/// The card of the retirement of `workload`, and none for one that is no
/// model.
pub async fn card(record: &Snapshot, workload: &WorkloadRef) -> Vec<String> {
    let calls = if leaving::answers(record, workload) {
        calls(record, workload).await
    } else {
        Calls::Unseen(String::new())
    };
    leaving::card(record, workload, &calls)
}

async fn calls(record: &Snapshot, workload: &WorkloadRef) -> Calls {
    let mut platforms = record.platforms.iter();
    let placed = platforms.find(|(_, p)| p.models.iter().any(|m| m.workload() == *workload));
    let address = placed.and_then(|(cluster, platform)| {
        crate::model::prometheus(record.charters.get(cluster)?, platform)
    });
    let Some(address) = address else {
        return Calls::Unseen("the cluster has no Prometheus that Tenir reads".into());
    };
    let prometheus = match Prometheus::at(&address) {
        Ok(prometheus) => prometheus,
        Err(why) => return Calls::Unseen(why.to_string()),
    };
    let look = async {
        let to = prometheus.now().await?;
        let back = DAY + Duration::from_millis(BLIND_AFTER.unsigned_abs());
        let query = queries::of_a_model(&workload.to_string(), back);
        Ok(count(pages(prometheus.ask(&query, &to).await?)?, &to))
    };
    match prometheus.in_time(WITHIN, look).await {
        Ok(calls) => calls,
        Err(blind) => Calls::Unseen(blind.why.to_string()),
    }
}

/// What the pods of the door counted in the day before `to`.
fn count(pages: Vec<(String, Page)>, to: &Timestamp) -> Calls {
    let end = at(to);
    let start = end - i64::try_from(DAY.as_millis()).unwrap_or(i64::MAX);
    let mut pages: Vec<Page> = pages.into_iter().map(|(_, page)| page).collect();
    let looks = Looks::of(pages.iter());
    for page in &mut pages {
        page.born = looks.came_after(page, start);
    }
    let last_read = pages.iter().filter_map(|page| page.reads.last()).max();
    if last_read.is_none_or(|last| end - last > BLIND_AFTER) {
        return Calls::Unseen("Prometheus cannot read the door".into());
    }
    let until = until(pages.iter(), &looks, end);
    let is = |series: &Series| series.name() == queries::ANSWERS;
    let (mut calls, mut last) = (0, None);
    for page in &pages {
        let Some((from, to)) = page.window(start, end) else {
            continue;
        };
        let rose = page.rises((from, to)).filter(|(series, _)| is(series));
        calls += rose.map(|(_, rose)| rose).sum::<u64>();
        let risen = page.risen(is);
        let before = |read: usize| match (read, from) {
            (0, _) => 0,
            (read, _) => risen[read - 1],
        };
        let first = from.map_or(0, |from| from + 1);
        let latest = (first..=to).rev().find(|read| risen[*read] > before(*read));
        last = last.max(latest.map(|read| page.reads[read]));
    }
    let began = pages
        .iter()
        .filter_map(|page| page.up.first())
        .map(|l| l.at);
    let began = began.min().filter(|began| *began > start);
    // One that was there before it could be read had counted some by then.
    let late = |page: &Page| !page.born && page.reads.first().is_none_or(|first| *first > start);
    let gaps = |page: &Page| !page.lapses(start, until, &looks).is_empty();
    Calls::Seen {
        calls,
        last: last.map(time),
        since: began.map(time),
        more: pages.iter().any(|page| late(page) || gaps(page)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{path, query_param, query_param_contains};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::super::prometheus::Sample;
    use super::*;

    const NOW: i64 = 1_800_000_000_000;
    const HOUR: i64 = 3_600_000;

    /// One pod of the door that was read each minute between these hours before
    /// now, with what it had counted by each read, which `level` says by the
    /// hours before now.
    fn pod(name: &str, from: i64, to: i64, level: impl Fn(f64) -> f64) -> Vec<Series> {
        let times = (NOW - from * HOUR..=NOW - to * HOUR).step_by(60_000);
        let series = |labels: &[(&str, &str)], value: &dyn Fn(i64) -> Option<f64>| Series {
            labels: [("namespace", "tenir-models"), ("pod", name)]
                .iter()
                .chain(labels)
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            samples: times
                .clone()
                .filter_map(|at| {
                    Some(Sample {
                        at,
                        value: value(at)?,
                    })
                })
                .collect(),
        };
        #[allow(clippy::cast_precision_loss)]
        let ago = |at: i64| (NOW - at) as f64 / HOUR as f64;
        vec![
            series(&[("__name__", queries::UP)], &|_| Some(1.0)),
            series(
                &[
                    ("__name__", queries::ANSWERS),
                    ("envoy_route", "support/assistant/named"),
                    ("envoy_response_code_class", "2"),
                ],
                // Envoy shows a counter from its first call on.
                &|at| Some(level(ago(at))).filter(|level| *level > 0.0),
            ),
        ]
    }

    fn counted(series: Vec<Series>) -> Calls {
        count(pages(series).unwrap(), &time(NOW))
    }

    fn seen(calls: u64, last: Option<i64>, since: Option<i64>, more: bool) -> Calls {
        let ago = |hours: i64| time(NOW - hours * HOUR);
        Calls::Seen {
            calls,
            last: last.map(ago),
            since: since.map(ago),
            more,
        }
    }

    #[test]
    fn a_day_of_calls_is_counted_over_the_doors_pods() {
        // One had 100 by the time the day began, and got 20 more, the last one
        // five hours ago. The other had one alone, two hours ago.
        let long = |ago: f64| if ago > 5.0 { 100.0 } else { 120.0 };
        let one = |ago: f64| if ago > 2.0 { 0.0 } else { 1.0 };
        let both = [pod("door-a", 25, 0, long), pod("door-b", 25, 0, one)].concat();
        assert_eq!(counted(both), seen(21, Some(2), None, false));
        // Nobody called.
        let quiet = pod("door-a", 25, 0, |_| 100.0);
        assert_eq!(counted(quiet), seen(0, None, None, false));
    }

    /// The card as the keeper gives it, from what a Prometheus has, and
    /// without one that answers.
    #[tokio::test]
    async fn the_card_says_who_still_calls() {
        let tree = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/models-serving");
        let mut record = Snapshot::from_dir(&tree).unwrap().0;
        let answers = WorkloadRef::parse("growth/answers").unwrap();
        let who = |card: Vec<String>| card[2].clone();
        let nobody = "Who still calls it: nobody can tell now: ";
        let said = who(card(&record, &answers).await);
        let without = "the cluster has no Prometheus that Tenir reads. These may call it: ";
        assert!(said.starts_with(&format!("{nobody}{without}")), "{said}");

        let server = MockServer::start().await;
        let at = tenir_record::values::PrometheusAddress::parse(&server.uri()).unwrap();
        for charter in record.charters.values_mut() {
            charter.must_reuse.prometheus = Some(at.clone());
        }
        // One that has no answer.
        let said = who(card(&record, &answers).await);
        assert!(said.starts_with(nobody), "{said}");
        assert!(said.contains("HTTP 404"), "{said}");

        let answer = |data| {
            ResponseTemplate::new(200).set_body_json(json!({ "status": "success", "data": data }))
        };
        let now = json!([NOW / 1_000, (NOW / 1_000).to_string()]);
        Mock::given(path("/api/v1/query"))
            .and(query_param("query", "time()"))
            .respond_with(answer(json!({ "resultType": "scalar", "result": now })))
            .mount(&server)
            .await;
        let series = pod("door-a", 25, 0, |ago| if ago > 2.0 { 0.0 } else { 3.0 });
        let result: Vec<_> = series
            .iter()
            .map(|s| {
                let values = s.samples.iter();
                let values: Vec<_> = values
                    .map(|s| json!([s.at / 1_000, s.value.to_string()]))
                    .collect();
                json!({ "metric": s.labels, "values": values })
            })
            .collect();
        Mock::given(path("/api/v1/query"))
            .and(query_param_contains("query", "growth/answers/named"))
            .respond_with(answer(json!({ "resultType": "matrix", "result": result })))
            .mount(&server)
            .await;
        let said = who(card(&record, &answers).await);
        let seen = "Who still calls it: 3 calls in the last 24 hours, the last one at 06:00 UTC on 2027-01-15. The numbers do not say whose they were. ";
        assert!(said.starts_with(seen), "{said}");
    }

    #[test]
    fn what_was_not_counted_is_said() {
        // The door is three hours old, or Prometheus is.
        let one = |ago: f64| if ago > 2.0 { 0.0 } else { 1.0 };
        let young = pod("door-a", 3, 0, one);
        assert_eq!(counted(young), seen(1, Some(2), Some(3), true));
        // A pod that is gone counted some that nobody read.
        let gone = [pod("door-a", 25, 4, |_| 7.0), pod("door-b", 25, 0, one)].concat();
        assert_eq!(counted(gone), seen(1, Some(2), None, true));
        // The door is not read, or not any more.
        let cannot = Calls::Unseen("Prometheus cannot read the door".into());
        assert_eq!(counted(Vec::new()), cannot);
        assert_eq!(counted(pod("door-a", 25, 1, one)), cannot);
    }
}
