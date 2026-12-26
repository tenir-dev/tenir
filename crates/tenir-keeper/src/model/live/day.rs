// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How often a model was called in the last day, for whoever is about to
//! retire it.
//!
//! The door counts by model what a server answered, and by whether the call
//! named its class. No number of its says who called: that is in its log alone,
//! which nobody keeps. A call that the model's router refused, or the door
//! itself, is counted for the whole door alone, and so is one for a model's
//! `/v1/models`. One whose caller left before a status is counted nowhere. The
//! router has a number of its own, which is not asked for: it has the calls of
//! the model's proof under the same name, and it goes with its version.

use std::time::Duration;

use tenir_api::leaving::{self, Calls};
use tenir_record::Snapshot;
use tenir_record::values::{Timestamp, WorkloadRef};

use super::counted::{Looks, Page, pages};
use super::prometheus::Series;
use super::{BLIND_AFTER, at, queries, time, until};
use crate::state::Shared;

const DAY: Duration = Duration::from_secs(24 * 3_600);
/// Whoever asks waits for the answer, and gives up after ten seconds.
const WITHIN: Duration = Duration::from_secs(7);

/// The card of the retirement of `workload`, and none for one that is no
/// model.
pub async fn card(shared: &Shared, record: &Snapshot, workload: &WorkloadRef) -> Vec<String> {
    let calls = if leaving::answers(record, workload) {
        calls(shared, record, workload).await
    } else {
        Calls::Unseen(String::new())
    };
    leaving::card(record, workload, &calls)
}

async fn calls(shared: &Shared, record: &Snapshot, workload: &WorkloadRef) -> Calls {
    let mut platforms = record.platforms.iter();
    let placed = platforms.find(|(_, p)| p.models.iter().any(|m| m.workload() == *workload));
    let address = placed.and_then(|(cluster, platform)| {
        crate::model::prometheus(record.charters.get(cluster)?, platform)
    });
    let Some(address) = address else {
        return Calls::Unseen("the cluster has no Prometheus that Tenir reads".into());
    };
    let prometheus = match shared.prometheus(&address) {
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
    let has = |is: &dyn Fn(&Series) -> bool| pages.iter().flat_map(|page| &page.series).any(is);
    let class = |series: &Series, class: &str| series.label("envoy_response_code_class") == class;
    let door_has = |of: &str| has(&|s| s.name() == queries::ALL_ANSWERS && class(s, of));
    let (well, all) = (door_has("2"), has(&|s| s.name() == queries::ALL_ANSWERS));
    // The door shows a number from the first call on that it counts there. It
    // counts one of `/v1/models`, which a server answers well, by no model: so
    // it may have none by model yet, or Prometheus does not keep it.
    if !has(&|s| s.name().is_empty()) && (well || !all) {
        return Calls::Unseen(format!(
            "Prometheus has no count of the calls of any model. The door counted none since it started, or Prometheus does not keep `{}`",
            queries::ANSWERS
        ));
    }
    let until = until(pages.iter(), &looks, end);
    let rose = |page: &Page, is: &dyn Fn(&Series) -> bool| -> u64 {
        let window = page.window(start, end);
        let rises = window.into_iter().flat_map(|reads| page.rises(reads));
        rises.filter(|(s, _)| is(s)).map(|(_, rose)| rose).sum()
    };
    let of_it = |series: &Series| series.name() == queries::ANSWERS;
    let (mut answered, mut failed, mut others, mut last) = (0, 0, 0, None);
    for page in &pages {
        answered += rose(page, &of_it);
        failed += rose(page, &|s| of_it(s) && class(s, "5"));
        for of in ["2", "4", "5"] {
            let all = rose(page, &|s| s.name() == queries::ALL_ANSWERS && class(s, of));
            others += all.saturating_sub(rose(page, &|s| s.name().is_empty() && class(s, of)));
        }
        let Some((from, to)) = page.window(start, end) else {
            continue;
        };
        let risen = page.risen(of_it);
        let before = |read: usize| read.checked_sub(1).map_or(0, |before| risen[before]);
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
        answered,
        failed,
        last: last.map(time),
        others,
        since: began.map(time),
        to: *to,
        more: !all || pages.iter().any(|page| late(page) || gaps(page)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{path, query_param, query_param_contains};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use k8s_openapi::api::batch::v1::Job;
    use tenir_record::Name;

    use super::super::Why;
    use super::super::prometheus::{Prometheus, Sample};
    use super::*;
    use crate::model::on_cluster::{Answer, Fetches, OnCluster, Server};

    const NOW: i64 = 1_800_000_000_000;
    const HOUR: i64 = 3_600_000;

    /// One pod of the door that was read each minute between these hours before
    /// now, with what the model's servers had answered by each read, which
    /// `level` says by the hours before now, and with so many calls that were
    /// refused before a server.
    fn pod(
        name: &str,
        (from, to): (i64, i64),
        level: impl Fn(f64) -> f64,
        refused: impl Fn(f64) -> f64,
    ) -> Vec<Series> {
        let times = (NOW - from * HOUR..=NOW - to * HOUR).step_by(60_000);
        #[allow(clippy::cast_precision_loss)]
        let ago = |at: i64| (NOW - at) as f64 / HOUR as f64;
        // Envoy shows a counter from its first call on.
        let series = |labels: &[(&str, &str)], value: &dyn Fn(f64) -> f64| Series {
            labels: [("namespace", "tenir-models"), ("pod", name)]
                .iter()
                .chain(labels)
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            samples: times
                .clone()
                .map(|at| Sample {
                    at,
                    value: value(ago(at)),
                })
                .filter(|sample| sample.value > 0.0)
                .collect(),
        };
        let class = "envoy_response_code_class";
        let all = ("__name__", queries::ALL_ANSWERS);
        let of_it = [
            ("__name__", queries::ANSWERS),
            ("envoy_route", "support/assistant/named"),
            (class, "2"),
        ];
        let mut page = vec![
            series(&[("__name__", queries::UP)], &|_| 1.0),
            series(&of_it, &level),
            series(&[(class, "2")], &level),
            series(&[all, (class, "2")], &level),
            // A server's own refusal, which a route counts too.
            series(&[(class, "5")], &|_| 2.0),
            series(&[all, (class, "5")], &|ago| 2.0 + refused(ago)),
        ];
        page.retain(|series| !series.samples.is_empty());
        page
    }

    fn none(_: f64) -> f64 {
        0.0
    }

    fn counted(series: Vec<Series>) -> Calls {
        count(pages(series).unwrap(), &time(NOW))
    }

    fn seen(answered: u64, last: Option<i64>, others: u64) -> Calls {
        Calls::Seen {
            answered,
            failed: 0,
            last: last.map(ago),
            others,
            since: None,
            to: time(NOW),
            more: false,
        }
    }

    fn ago(hours: i64) -> Timestamp {
        time(NOW - hours * HOUR)
    }

    #[test]
    fn a_day_of_calls_is_counted_over_the_doors_pods() {
        // One had 100 by the time the day began, and got 20 more, the last one
        // five hours ago. The other had one alone, two hours ago.
        let long = |ago: f64| if ago > 5.0 { 100.0 } else { 120.0 };
        let one = |ago: f64| if ago > 2.0 { 0.0 } else { 1.0 };
        let both = [
            pod("door-a", (25, 0), long, none),
            pod("door-b", (25, 0), one, none),
        ];
        assert_eq!(counted(both.concat()), seen(21, Some(2), 0));
        // No call got an answer.
        let quiet = pod("door-a", (25, 0), |_| 100.0, |_| 7.0);
        assert_eq!(counted(quiet), seen(0, None, 0));
    }

    /// The model's router had no server for any call, or no room: the door
    /// counts them for no route, and nobody is said not to have called.
    #[test]
    fn a_day_on_which_every_call_was_refused_is_no_quiet_one() {
        let refused = |ago: f64| if ago > 24.0 { 0.0 } else { 240.0 - 10.0 * ago };
        let before = pod("door-a", (25, 0), |_| 100.0, refused);
        assert_eq!(counted(before), seen(0, None, 240));
        // None was ever answered, by any model.
        let mut never = pod("door-a", (25, 0), none, refused);
        never.retain(|series| !series.name().is_empty());
        assert_eq!(counted(never), seen(0, None, 240));
    }

    /// `/v1/models` is a route of the model's that has no count of its own, so
    /// what a server answers there is in the door's alone.
    #[test]
    fn a_caller_that_only_asks_for_the_list_is_no_quiet_day() {
        let asked = |ago: f64| if ago > 24.0 { 1.0 } else { 241.0 - 10.0 * ago };
        let mut page = pod("door-a", (25, 0), |_| 100.0, none);
        let more = pod("door-a", (25, 0), asked, none);
        let of_the_door = |s: &Series| {
            s.name() == queries::ALL_ANSWERS && s.label("envoy_response_code_class") == "2"
        };
        page.retain(|s| !of_the_door(s));
        page.extend(more.into_iter().filter(of_the_door));
        assert_eq!(counted(page.clone()), seen(0, None, 240));
        // Nobody has asked a model anything else since the door started, and
        // that is not said of Prometheus.
        page.retain(|s| !["", queries::ANSWERS].contains(&s.name()));
        let Calls::Unseen(why) = counted(page) else {
            panic!("no number is there by model")
        };
        assert!(
            why.contains("The door counted none since it started, or "),
            "{why}"
        );
    }

    /// What a server answers with an error is no answer that anyone can use.
    #[test]
    fn a_day_of_errors_says_so() {
        let level = |ago: f64| 240.0 - 10.0 * ago;
        let mut page = pod("door-a", (24, 0), level, none);
        for series in &mut page {
            if let Some(class) = series.labels.get_mut("envoy_response_code_class") {
                "5".clone_into(class);
            }
        }
        let Calls::Seen {
            answered,
            failed,
            others,
            ..
        } = counted(page)
        else {
            panic!("it was counted")
        };
        assert_eq!((answered, failed, others), (240, 240, 0));
    }

    /// A Prometheus of the cluster may drop a number, which is not nobody's
    /// calls.
    #[test]
    fn a_number_that_is_not_kept_is_no_quiet_day() {
        let without = |gone: &[&str]| {
            let mut page = pod("door-a", (25, 0), |ago| 100.0 - ago, none);
            page.retain(|series| !gone.contains(&series.name()));
            counted(page)
        };
        let routes = [queries::ANSWERS, ""];
        let not_known = "Prometheus has no count of the calls of any model. The door counted none since it started, or Prometheus does not keep `envoy_vhost_route_upstream_rq_xx`";
        assert_eq!(without(&routes), Calls::Unseen(not_known.into()));
        let neither = [queries::ANSWERS, "", queries::ALL_ANSWERS];
        assert_eq!(without(&neither), Calls::Unseen(not_known.into()));
        // What the door refused is not known.
        let Calls::Seen {
            answered,
            others,
            more,
            ..
        } = without(&[queries::ALL_ANSWERS])
        else {
            panic!("the answers are known")
        };
        assert_eq!((answered, others, more), (24, 0, true));
    }

    /// Nothing but a way to a Prometheus, wherever that is said to be.
    struct Elsewhere(String);

    impl OnCluster for Elsewhere {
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
        fn prometheus(&self, _: &str) -> Option<Result<Prometheus, Why>> {
            Some(Prometheus::at(&self.0))
        }
    }

    /// The card as the keeper gives it, from what a Prometheus has, and
    /// without one that answers.
    #[tokio::test]
    async fn the_card_says_who_still_calls() {
        let tree = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/models-serving");
        let mut record = Snapshot::from_dir(&tree).unwrap().0;
        let answers = WorkloadRef::parse("growth/answers").unwrap();
        let shared = Shared::new("lab");
        let who = |card: Vec<String>| {
            let mut lines = card.into_iter();
            lines.find(|l| l.starts_with("Who still")).unwrap()
        };
        let nobody = "Who still calls it: nobody can tell: ";
        let said = who(card(&shared, &record, &answers).await);
        let without = "the cluster has no Prometheus that Tenir reads. These may call it: ";
        assert!(said.starts_with(&format!("{nobody}{without}")), "{said}");

        let server = MockServer::start().await;
        let at = tenir_record::values::PrometheusAddress::parse(&server.uri()).unwrap();
        for charter in record.charters.values_mut() {
            charter.must_reuse.prometheus = Some(at.clone());
        }
        // One that has no answer.
        let said = who(card(&shared, &record, &answers).await);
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
        let series = pod(
            "door-a",
            (25, 0),
            |ago| if ago > 2.0 { 0.0 } else { 3.0 },
            none,
        );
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
        let said = who(card(&shared, &record, &answers).await);
        let seen = "Who still calls it: 3 calls were answered in the 24 hours up to 08:00 UTC on 2027-01-15, the last one at 06:00 UTC on 2027-01-15. The numbers do not say whose they were. ";
        assert!(said.starts_with(seen), "{said}");

        // The keeper has a way of its own to the one that the charter names.
        let named = tenir_record::values::PrometheusAddress::parse("http://prometheus.test:9090");
        let named = named.unwrap();
        for charter in record.charters.values_mut() {
            charter.must_reuse.prometheus = Some(named.clone());
        }
        shared.asks_models_through(std::sync::Arc::new(Elsewhere(server.uri())));
        let said = who(card(&shared, &record, &answers).await);
        assert!(said.starts_with(seen), "{said}");
    }

    #[test]
    fn what_was_not_counted_is_said() {
        let missing = |calls: Calls, began: Option<i64>| {
            let Calls::Seen {
                answered,
                last,
                since,
                more,
                ..
            } = calls
            else {
                panic!("{calls:?}")
            };
            assert_eq!((answered, last, more), (1, Some(ago(2)), true));
            assert_eq!(since, began.map(ago));
        };
        // The door is three hours old, or Prometheus is.
        let one = |ago: f64| if ago > 2.0 { 0.0 } else { 1.0 };
        missing(counted(pod("door-a", (3, 0), one, none)), Some(3));
        // A pod that is gone counted some that nobody read.
        let gone = [
            pod("door-a", (25, 4), |_| 7.0, none),
            pod("door-b", (25, 0), one, none),
        ];
        missing(counted(gone.concat()), None);
        // The door is not read, or not any more.
        let cannot = Calls::Unseen("Prometheus cannot read the door".into());
        assert_eq!(counted(Vec::new()), cannot);
        assert_eq!(counted(pod("door-a", (25, 1), one, none)), cannot);
    }
}
