// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::time::Duration;

use tenir_record::model::PlacedModel;
use wiremock::matchers::{method, path, query_param, query_param_contains, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::prometheus::{Sample, Series, series_of};
use super::verdict::{Against, Counted, Histogram, Lost, Most, NO_END, Unread, judged};
use super::{
    Answered, Answers, Asked, Between, Blind, Hole, Judged, Looked, OfDoor, Pods, Prometheus, Seen,
    Span, Stood, Target, Verdict, Watch, Why, at, judge, queries, read, time,
};

/// The answers of a Prometheus v3.17.0, with the rules of the pack
/// `prometheus`, that read the pages which a router v0.10.0, a model server
/// and a door had on a cluster. The counts were made to grow, half of them a
/// second. The router's errors, the calls under the name that `KServe` adds and
/// how many of each the door has are ours.
const ROUTERS: &[u8] = include_bytes!("answers/routers.json");
const DOOR: &[u8] = include_bytes!("answers/door.json");
const SERVERS: &[u8] = include_bytes!("answers/servers.json");
const ANSWERED_AT: i64 = 1_798_170_608_000;

pub(super) const VERSION: &str = "support-assistant-16079bba";
pub(super) const MINUTE: i64 = 60_000;
/// The end of the hour in the tests that make their own samples.
pub(super) const NOW: i64 = 1_800_000_000_000;
pub(super) const START: i64 = NOW - 60 * MINUTE;

pub(super) fn model() -> PlacedModel {
    serde_saphyr::from_str(
        r#"
team: support
name: support-assistant
servedName: support-assistant
callers: ["pod:support-apps/assistant"]
classes:
  - { name: chat, slo: { ttft: 1s, tpot: 50ms, goodput: 99% } }
  - { name: documents, slo: { ttft: 5s, tpot: 80ms, goodput: 95% } }
  - { name: batch, sheddable: true }
versions:
  - id: 16079bba
    source: pvc://files/support-assistant
    gpu: { type: simulated, count: 1 }
    maxModelLen: 8192
    router: blind
    replicas: 1
    weight: 100
    phase: serving
"#,
    )
    .unwrap()
}

fn asked() -> Asked {
    Asked::of(&model(), |_| None).unwrap()
}

fn answers() -> Answers {
    let of = |answer| series_of(answer).unwrap();
    Answers {
        routers: of(ROUTERS),
        door: of(DOOR),
        servers: of(SERVERS),
    }
}

// The verdict.

/// Calls by the edge that each was within: `(seconds, calls up to it)`.
fn histogram(edges: &[(f64, u64)], all: u64) -> Histogram {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let edges = edges.iter().map(|(s, n)| ((s * 1e6).round() as u64, *n));
    Histogram(edges.chain([(NO_END, all)]).collect())
}

/// A class of `all` calls, `first` of them within a second to the first token
/// and `each` within 40, 60 and 80 ms for each one after.
fn counted(all: u64, first: u64, each: [u64; 3]) -> Counted {
    Counted {
        first: histogram(&[(0.8, first / 2), (1.0, first), (5.0, all)], all),
        each: histogram(&[(0.04, each[0]), (0.06, each[1]), (0.08, each[2])], all),
        begun: all,
        ..Counted::default()
    }
}

/// Nothing failed or broke off, and no answer had a single token.
const CLEAR: Most = Most {
    single: 0,
    callers: 0,
    failed: 0,
    cut: 0,
};

/// The verdict for the promise `{ ttft, tpot, goodput }`.
fn verdict(promise: &str, counted: &Counted, most: Most) -> Verdict {
    let slo = serde_saphyr::from_str(promise).unwrap();
    judged(Some(&slo), counted, most, &[], None).1.unwrap()
}

/// A number that is known.
fn just(number: u64) -> Between<u64> {
    Between {
        least: number,
        most: number,
    }
}

const CHAT: &str = "{ ttft: 1s, tpot: 50ms, goodput: 99% }";

#[test]
fn every_edge_of_the_verdict() {
    use Target::{Each, First};
    let of = |all, first, each| verdict(CHAT, &counted(all, first, each), CLEAR);
    // The lower edge has the promised share, to the call.
    assert_eq!(of(1_000, 990, [990, 1_000, 1_000]), Verdict::Kept);
    // The target of the first token is an edge: one call decides.
    assert_eq!(
        of(1_000, 989, [990, 1_000, 1_000]),
        Verdict::Missed(vec![First])
    );
    // That of each token is between two.
    assert_eq!(
        of(1_000, 990, [989, 990, 1_000]),
        Verdict::TooClose(vec![Each])
    );
    assert_eq!(
        of(1_000, 990, [989, 989, 1_000]),
        Verdict::Missed(vec![Each])
    );
    assert_eq!(
        of(1_000, 0, [0, 0, 1_000]),
        Verdict::Missed(vec![First, Each])
    );
    // One that is missed comes before one that is close.
    assert_eq!(
        of(1_000, 989, [989, 990, 1_000]),
        Verdict::Missed(vec![First])
    );
    // A hundred calls are enough, and 99 of them say nothing.
    assert_eq!(of(100, 99, [99, 99, 100]), Verdict::Kept);
    assert_eq!(of(99, 0, [0, 0, 0]), Verdict::TooFew);
    assert_eq!(of(0, 0, [0, 0, 0]), Verdict::TooFew);
    assert_eq!(verdict(CHAT, &Counted::default(), CLEAR), Verdict::TooFew);
}

#[test]
fn a_target_outside_the_edges_is_judged_from_the_side_that_is_there() {
    let calls = counted(1_000, 1_000, [1_000, 1_000, 1_000]);
    // Below the first edge, nothing is known to be so fast.
    let fast = "{ ttft: 1s, tpot: 10ms, goodput: 99% }";
    assert_eq!(
        verdict(fast, &calls, CLEAR),
        Verdict::TooClose(vec![Target::Each])
    );
    let slow = counted(1_000, 1_000, [980, 1_000, 1_000]);
    assert_eq!(
        verdict(fast, &slow, CLEAR),
        Verdict::Missed(vec![Target::Each])
    );
    // Above the last one, nothing is known to be so slow.
    let late = "{ ttft: 1s, tpot: 5s, goodput: 99% }";
    assert_eq!(verdict(late, &calls, CLEAR), Verdict::Kept);
    let slower = counted(1_000, 1_000, [0, 0, 980]);
    assert_eq!(
        verdict(late, &slower, CLEAR),
        Verdict::TooClose(vec![Target::Each])
    );
}

/// What a sentence about a missed promise is made from.
#[test]
fn a_verdict_comes_with_its_numbers() {
    let slo = serde_saphyr::from_str(CHAT).unwrap();
    let calls = counted(1_000, 995, [700, 925, 1_000]);
    let (gets, verdict) = judged(Some(&slo), &calls, CLEAR, &[], None);
    assert_eq!(verdict, Some(Verdict::Missed(vec![Target::Each])));
    assert_eq!((gets.calls, gets.share), (just(1_000), 9_900));
    assert_eq!(
        gets.each.promised,
        Some(Against {
            target: 50_000,
            calls: Between {
                least: 700,
                most: 925
            },
            kept: Between {
                least: 7_000,
                most: 9_250
            },
            edges: Span {
                over: Some(40_000),
                within: Some(60_000)
            },
        })
    );
    // Ninety-nine of a hundred calls take between 60 and 80 ms.
    assert_eq!(
        gets.each.now,
        Some(Span {
            over: Some(60_000),
            within: Some(80_000)
        })
    );
    let first = gets.first.promised.unwrap();
    assert_eq!(
        first.edges,
        Span {
            over: Some(1_000_000),
            within: Some(1_000_000)
        }
    );
    assert_eq!(
        first.kept,
        Between {
            least: 9_950,
            most: 9_950
        }
    );
}

#[test]
fn a_class_without_a_promise_has_numbers_and_no_verdict() {
    let (gets, verdict) = judged(
        None,
        &counted(1_000, 900, [940, 950, 990]),
        CLEAR,
        &[],
        None,
    );
    assert_eq!(verdict, None);
    assert_eq!((gets.calls, gets.share), (just(1_000), 9_500));
    assert_eq!(gets.each.promised, None);
    assert_eq!(
        gets.each.now,
        Some(Span {
            over: Some(40_000),
            within: Some(60_000)
        })
    );
}

/// `failed` calls of 1,000 with a first token at once and no time for each.
fn some_untimed(untimed: u64) -> Counted {
    let timed = 1_000 - untimed;
    let mut calls = counted(1_000, 1_000, [timed; 3]);
    calls.each = histogram(&[(0.04, timed), (0.06, timed)], timed);
    calls
}

#[test]
fn a_failed_call_never_counts_as_one_that_kept_its_promise() {
    let both = vec![Target::First, Target::Each];
    let failed = |failed| Most { failed, ..CLEAR };
    let of = |untimed, most| verdict(CHAT, &some_untimed(untimed), most);
    // All their first tokens came at once.
    assert_eq!(of(20, failed(20)), Verdict::Missed(both.clone()));
    assert_eq!(of(1_000, failed(1_000)), Verdict::Missed(both.clone()));
    assert_eq!(of(10, failed(10)), Verdict::Kept);
    // A server that said 200 and then broke off is in no status of the door's.
    assert_eq!(of(20, CLEAR), Verdict::Missed(both.clone()));
    // The router had no pod for them, so they have no time at all.
    let refused = Counted {
        refused: 150,
        ..Counted::default()
    };
    assert_eq!(verdict(CHAT, &refused, CLEAR), Verdict::Missed(both));
}

/// The door and the servers count all classes together. What they cannot say
/// of one class leaves its verdict open.
#[test]
fn what_only_the_model_can_be_told_decides_nothing_for_a_class() {
    let both = || Verdict::TooClose(BOTH.to_vec());
    let of = |untimed, single, callers, failed| {
        let most = Most {
            single,
            callers,
            failed,
            cut: 0,
        };
        verdict(CHAT, &some_untimed(untimed), most)
    };
    // Answers of one token are whole, and have no time for each token.
    assert_eq!(of(1_000, 1_000, 0, 0), Verdict::Kept);
    assert_eq!(of(20, 20, 0, 0), Verdict::Kept);
    // As many failed, of this class or of another.
    assert_eq!(of(20, 20, 0, 20), both());
    // What a caller did wrong is no miss of the model's.
    assert_eq!(of(500, 0, 500, 0), Verdict::Kept);
    assert_eq!(of(950, 0, 950, 0), Verdict::TooFew);
    assert_eq!(of(20, 0, 20, 20), both());
}

/// A pod of the door or of the servers was not read. What it can have counted
/// takes no call out of the count, and is told from a time between two edges.
#[test]
fn a_pod_that_was_not_read_is_named() {
    let slo = serde_saphyr::from_str(CHAT).unwrap();
    let hole = |of| Hole {
        of,
        from: time(START),
        to: time(NOW),
    };
    let (door, servers) = (hole(Pods::Door), hole(Pods::Servers));
    let of = |calls: &Counted, read, door_lost: u64, servers_lost: u64| {
        let lost = [
            Lost {
                hole: door,
                more: Most {
                    callers: door_lost,
                    failed: door_lost,
                    ..CLEAR
                },
            },
            Lost {
                hole: servers,
                more: Most {
                    single: servers_lost,
                    failed: servers_lost,
                    ..CLEAR
                },
            },
        ];
        judged(Some(&slo), calls, read, &lost, None)
    };
    let single = |single| Most { single, ..CLEAR };
    // 1,000 good answers of one token, all of them known to a server.
    let (gets, verdict) = of(&some_untimed(1_000), single(1_000), 1_000, 0);
    assert_eq!(verdict, Some(Verdict::Unseen(door)));
    let some = Between {
        least: 0,
        most: 1_000,
    };
    assert_eq!((gets.calls, gets.callers), (some, some));
    // The door knows of no error, so a server's numbers would settle it.
    let (gets, verdict) = of(&some_untimed(20), CLEAR, 0, 20);
    assert_eq!(verdict, Some(Verdict::Unseen(servers)));
    assert_eq!((gets.calls, gets.failed.most), (just(1_000), 20));
    // Too little was lost to matter.
    let (_, verdict) = of(&some_untimed(20), single(20), 4, 4);
    assert_eq!(verdict, Some(Verdict::Kept));
    // The promised time is between two edges, whatever was read.
    let close = counted(1_000, 1_000, [989, 1_000, 1_000]);
    let (_, verdict) = of(&close, CLEAR, 5, 5);
    assert_eq!(verdict, Some(Verdict::TooClose(vec![Target::Each])));
}

/// The router does not say which of the calls it refused were to be streamed.
#[test]
fn refused_calls_of_a_class_that_does_not_stream_all_are_known_from_two_sides() {
    let both = vec![Target::First, Target::Each];
    let of = |not_streamed| {
        let mut calls = counted(1_000, 1_000, [1_000; 3]);
        (calls.refused, calls.not_streamed) = (50, not_streamed);
        judged(
            Some(&serde_saphyr::from_str(CHAT).unwrap()),
            &calls,
            CLEAR,
            &[],
            None,
        )
    };
    let (gets, verdict) = of(0);
    assert_eq!(verdict, Some(Verdict::Missed(both.clone())));
    assert_eq!(gets.calls, just(1_050));
    // All fifty may have been among the others.
    let (gets, verdict) = of(400);
    assert_eq!(verdict, Some(Verdict::TooClose(both)));
    let some = Between {
        least: 1_000,
        most: 1_050,
    };
    let failed = Between { least: 0, most: 50 };
    assert_eq!((gets.calls, gets.failed), (some, failed));
}

/// A server that died, a server that hangs and a caller who has read enough
/// all leave an answer without an end.
#[test]
fn answers_that_broke_off_never_hide_behind_kept() {
    let of = |promise: &str, ended, first, unended, cut| {
        let slo = serde_saphyr::from_str(promise).unwrap();
        let mut calls = counted(ended, first, [ended; 3]);
        calls.unended = unended;
        let (gets, verdict) = judged(Some(&slo), &calls, Most { cut, ..CLEAR }, &[], None);
        (gets, verdict.unwrap())
    };
    let good = |ended, unended, cut| of(CHAT, ended, ended, unended, cut);
    let (gets, verdict) = good(800, 200, 200);
    assert_eq!(verdict, Verdict::BrokeOff(200));
    assert_eq!((gets.unended, gets.cut, gets.left().least), (200, 200, 0));
    assert_eq!(
        gets.failed,
        Between {
            least: 0,
            most: 200
        }
    );
    // No server closed a connection: callers left, for whatever reason. All
    // the others got what they were promised.
    let (gets, verdict) = good(800, 200, 0);
    assert_eq!(verdict, Verdict::Left(200));
    assert_eq!((gets.left(), gets.failed.most), (just(200), 0));
    let first = gets.first.promised.unwrap();
    assert_eq!((gets.calls, first.calls), (just(800), just(800)));
    // The servers cut too few to matter.
    assert_eq!(good(800, 200, 5).1, Verdict::Left(200));
    assert_eq!(good(800, 200, 5).0.left().least, 195);
    // The share is over all of them: 990 of 1,000 is enough, to the call.
    assert_eq!(good(990, 10, 10).1, Verdict::Kept);
    assert_eq!(good(990, 11, 11).1, Verdict::BrokeOff(11));
    // It is not that few called.
    assert_eq!(good(60, 60, 0).1, Verdict::Left(60));
    assert_eq!(good(0, 150, 150).1, Verdict::BrokeOff(150));
    assert_eq!(good(60, 30, 0).1, Verdict::TooFew);
    // But that is said of answers that kept the promise, and only where the
    // others could turn it.
    assert_eq!(of(CHAT, 95, 35, 6, 6).1, Verdict::TooFew);
    let lower = "{ ttft: 1s, tpot: 50ms, goodput: 90% }";
    assert_eq!(of(lower, 95, 95, 6, 6).1, Verdict::TooFew);
    // They prove no miss, and hide none.
    let missed = Verdict::Missed(vec![Target::First]);
    assert_eq!(of(CHAT, 1_000, 900, 500, 0).1, missed);
}

#[test]
fn calls_that_nobody_read_turn_no_verdict() {
    use Target::{Each, First};
    let slo = serde_saphyr::from_str(CHAT).unwrap();
    let hole = Hole {
        of: Pods::Routers,
        from: time(START),
        to: time(NOW),
    };
    let by = |all, first, each: u64, hole, unread| {
        let calls = counted(all, first, [each; 3]);
        let unread = Unread {
            hole,
            calls: unread,
        };
        judged(Some(&slo), &calls, CLEAR, &[], Some(unread))
            .1
            .unwrap()
    };
    let of = |first, each, unread| by(1_000, first, each, Some(hole), unread);
    // Nothing is missing, or not enough to matter: 1,000 of 1,010.
    assert_eq!(of(1_000, 1_000, Some(0)), Verdict::Kept);
    assert_eq!(of(1_000, 1_000, Some(10)), Verdict::Kept);
    assert_eq!(of(1_000, 1_000, Some(11)), Verdict::Unseen(hole));
    assert_eq!(of(1_000, 1_000, None), Verdict::Unseen(hole));
    // 890 of 1,000, and at best 100 more: 990 of 1,100.
    assert_eq!(of(890, 1_000, Some(100)), Verdict::Missed(vec![First]));
    // At best 9,890 of 10,000 of the first tokens, and all others in time.
    assert_eq!(of(880, 980, Some(9_000)), Verdict::Missed(vec![First]));
    assert_eq!(of(980, 980, Some(500)), Verdict::Missed(vec![First, Each]));
    assert_eq!(of(890, 1_000, Some(20_000)), Verdict::Unseen(hole));
    // Too few are too few when the others are among them.
    assert_eq!(by(40, 40, 40, Some(hole), Some(59)), Verdict::TooFew);
    assert_eq!(by(40, 40, 40, Some(hole), Some(60)), Verdict::Unseen(hole));
    assert_eq!(by(0, 0, 0, Some(hole), None), Verdict::Unseen(hole));
    // Every router was read, and the door sent some calls past one.
    let past = |calls| by(1_000, 1_000, 1_000, None, Some(calls));
    assert_eq!(past(300), Verdict::Past(300));
    assert_eq!(past(10), Verdict::Kept);
}

// The reading.

/// It is asked about a version that serves since the second scrape.
fn asked_of_the_real_one() -> Asked {
    Asked::of(&model(), |_| Some(time(ANSWERED_AT - 10_000))).unwrap()
}

#[test]
fn the_answers_of_a_real_prometheus() {
    let seen = read(&asked_of_the_real_one(), answers(), &time(ANSWERED_AT)).unwrap();
    assert_eq!(seen.hole, None);
    let [chat, documents, batch] = seen.classes.as_slice() else {
        panic!("{:?}", seen.classes);
    };
    // Eight seconds of four calls, each under two names, twice a second. The
    // servers were not read since, and all numbers end together.
    assert_eq!((chat.class.as_str(), chat.gets.calls), ("chat", just(128)));
    assert_eq!(chat.verdict, Some(Verdict::Kept));
    assert_eq!(chat.gets.failed, Between { least: 0, most: 0 });
    assert_eq!((chat.gets.unended, chat.gets.cut), (0, 0));
    let first = chat.gets.first;
    assert_eq!(
        first.now,
        Some(Span {
            over: Some(200_000),
            within: Some(400_000)
        })
    );
    // The edge that is stored as `1.0`.
    assert_eq!(first.promised.unwrap().edges.within, Some(1_000_000));
    assert_eq!(first.promised.unwrap().kept.least, 10_000);
    assert_eq!(
        chat.gets.each.promised.unwrap().edges,
        Span {
            over: Some(40_000),
            within: Some(60_000)
        }
    );
    // One call, and one that the router refused, twice a second.
    assert_eq!(documents.gets.calls, just(32 + 16));
    assert_eq!(documents.gets.failed, just(16));
    assert_eq!(documents.verdict, Some(Verdict::TooFew));
    assert_eq!((batch.gets.calls, &batch.verdict), (just(32), &None));
    // The door's numbers are of the whole hour, and Prometheus came late in it.
    assert_eq!((seen.door, seen.door_itself), (None, None));
    // Had it read the same all the time before, they are of ten seconds.
    let mut answers_before = answers();
    for series in &mut answers_before.door {
        let value = series.samples[0].value;
        let before = (1..=62).rev().map(|minute| Sample {
            at: ANSWERED_AT - minute * MINUTE,
            value,
        });
        series.samples = before.chain(series.samples.clone()).collect();
    }
    let asked_late = asked_of_the_real_one();
    let seen = read(&asked_late, answers_before, &time(ANSWERED_AT)).unwrap();
    let door = Answered {
        well: 240,
        ..Answered::default()
    };
    assert_eq!(seen.door, Some(door));
    // Those of the routers, and more of the door's own.
    let itself = OfDoor {
        callers: 60,
        failed: 40,
    };
    assert_eq!(seen.door_itself, Some(itself));

    // Of the hour before that it had read ten seconds. Nobody knows the rest.
    let seen = read(&asked(), answers(), &time(ANSWERED_AT)).unwrap();
    let hole = Hole {
        of: Pods::Routers,
        from: time(ANSWERED_AT - 60 * MINUTE),
        to: time(1_798_170_597_217),
    };
    assert_eq!(seen.hole, Some(hole));
    assert_eq!(seen.classes[0].verdict, Some(Verdict::Unseen(hole)));
}

pub(super) fn series(labels: &[(&str, &str)], samples: Vec<(i64, f64)>) -> Series {
    let labels = labels
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()));
    Series {
        labels: labels.collect(),
        samples: samples
            .into_iter()
            .map(|(at, value)| Sample { at, value })
            .collect(),
    }
}

/// One minute after the other, from `from` until `to`.
fn minutes(from: i64, to: i64) -> impl Iterator<Item = i64> {
    (from..=to).step_by(60_000)
}

const ROUTER: &str = "support-assistant-16079bba-router-a";

/// A router's page: `up`, and the class of priority 100 with `calls` at each
/// time, all of them fast and over.
fn router(pod: &str, up: Vec<(i64, f64)>, calls: &[(i64, f64)], le: &str) -> Vec<Series> {
    let of = |name: &str, more: &[(&str, &str)], samples: Vec<(i64, f64)>| {
        let mut all = vec![
            ("__name__", name),
            ("version", VERSION),
            ("pod", pod),
            ("job", "tenir-routers"),
        ];
        all.extend(more);
        series(&all, samples)
    };
    let mut page = vec![of(queries::UP, &[], up)];
    for edge in ["0.04", le, "+Inf"] {
        let first = [
            ("priority", "100"),
            ("streaming", "true"),
            ("model_name", "support-assistant"),
            ("le", edge),
        ];
        page.push(of(queries::FIRST, &first, calls.to_vec()));
        let each = [first[0], first[2], first[3]];
        page.push(of(queries::EACH, &each, calls.to_vec()));
    }
    let begun = [("priority", "100"), ("model_name", "support-assistant")];
    page.push(of(queries::BEGUN, &begun, calls.to_vec()));
    let none = calls.iter().map(|(at, _)| (*at, 0.0)).collect();
    page.push(of(queries::IN_FLIGHT, &begun, none));
    page
}

fn up(from: i64, to: i64) -> Vec<(i64, f64)> {
    minutes(from, to).map(|at| (at, 1.0)).collect()
}

/// A page of a pod of the door. `answers` are those to calls of a class of the
/// model, by their status, and `cut` the connections that a server closed under
/// a call.
fn door_pod(
    pod: &str,
    up: &[(i64, f64)],
    answers: &[(&str, Vec<(i64, f64)>)],
    cut: &[(i64, f64)],
) -> Vec<Series> {
    let of = |name, more: &[(&str, &str)], samples: &[(i64, f64)]| {
        let mut labels = vec![("__name__", name), ("pod", pod)];
        labels.extend(more);
        series(&labels, samples.to_vec())
    };
    let route = ("envoy_route", "support/support-assistant/named");
    let pods = (
        "envoy_cluster_name",
        "support/support-assistant-16079bba/pods",
    );
    let listener = ("envoy_http_conn_manager_prefix", "door");
    let mut page = vec![of(queries::UP, &[], up)];
    for (status, samples) in answers {
        let status = ("envoy_response_code_class", *status);
        page.push(of(queries::ANSWERS, &[route, status], samples));
        page.push(of(queries::ANSWERED, &[pods, status], samples));
        page.push(of(queries::ALL_ANSWERS, &[listener, status], samples));
    }
    page.push(of(queries::CUT, &[pods], cut));
    page
}

/// The door, read all the time, with `well` answers a minute.
fn door(from: i64, well: f64) -> Vec<Series> {
    let answers = [("2", calls(from, NOW, well, well))];
    door_pod("door-a", &up(from, NOW), &answers, &[])
}

/// A page of a server: `single` answers of one token, and `all`.
fn server(pod: &str, up: &[(i64, f64)], single: &[(i64, f64)], all: &[(i64, f64)]) -> Vec<Series> {
    let of = |name, more: &[(&str, &str)], samples: &[(i64, f64)]| {
        let mut labels = vec![("__name__", name), ("version", VERSION), ("pod", pod)];
        labels.extend(more);
        series(&labels, samples.to_vec())
    };
    vec![
        of(queries::UP, &[], up),
        of(queries::LENGTHS, &[("le", "1")], single),
        of(queries::LENGTHS, &[("le", "+Inf")], all),
    ]
}

/// The samples of a counter that is at `count` from `from` until `to`.
fn still(from: i64, to: i64, count: f64) -> Vec<(i64, f64)> {
    minutes(from, to).map(|at| (at, count)).collect()
}

/// Nothing until the hour began, and `count` in it.
fn in_the_hour(count: f64) -> Vec<(i64, f64)> {
    let mut samples = still(BEFORE, START, 0.0);
    samples.extend(still(START + MINUTE, NOW, count));
    samples
}

/// Before the hour, and as far back as Tenir asks.
const BEFORE: i64 = START - 5 * MINUTE;

/// What is seen of a router beside a door that is well read.
fn seen_of(routers: Vec<Series>) -> Judged {
    beside(routers, door(BEFORE, 0.0), Vec::new())
}

fn beside(routers: Vec<Series>, door: Vec<Series>, servers: Vec<Series>) -> Judged {
    let answers = Answers {
        routers,
        door,
        servers,
    };
    read(&asked(), answers, &time(NOW))
}

fn chat(judged: &Judged) -> (u64, Option<Verdict>) {
    let chat = &judged.as_ref().unwrap().classes[0];
    (chat.gets.calls.most, chat.verdict.clone())
}

/// `rate` calls a minute from `from`, on top of `before`.
fn calls(from: i64, to: i64, before: f64, rate: f64) -> Vec<(i64, f64)> {
    #[allow(clippy::cast_precision_loss)]
    minutes(from, to)
        .map(|at| (at, before + rate * ((at - from) / MINUTE) as f64))
        .collect()
}

#[test]
fn a_counter_that_starts_again_loses_nothing_that_was_read() {
    let whole = BEFORE;
    // The hour alone, and not the 5,000 calls and the five minutes before it.
    let steady = router(
        ROUTER,
        up(whole, NOW),
        &calls(whole, NOW, 5_000.0, 2.0),
        "1.0",
    );
    assert_eq!(chat(&seen_of(steady)), (120, Some(Verdict::Kept)));

    // Its process starts again after half an hour, and counts from 3.
    let again = START + 30 * MINUTE;
    let mut both = calls(whole, again - MINUTE, 5_000.0, 2.0);
    both.extend(calls(again, NOW, 3.0, 2.0));
    let started = router(ROUTER, up(whole, NOW), &both, "1.0");
    assert_eq!(chat(&seen_of(started)).0, 2 * 29 + 3 + 2 * 30);

    // It is another pod by then, and the numbers of the first end.
    let mut two = router(
        ROUTER,
        up(whole, again),
        &calls(whole, again, 5_000.0, 2.0),
        "1.0",
    );
    // The new one was read before it had a call: all of its calls count.
    two.extend(router(
        "support-assistant-16079bba-router-b",
        up(again, NOW),
        &calls(again + MINUTE, NOW, 7.0, 2.0),
        "1.0",
    ));
    assert_eq!(chat(&seen_of(two)).0, 2 * 30 + 7 + 2 * 29);
}

/// All of a page's counters start again at once, though one is already higher
/// than it was.
#[test]
fn a_counter_that_starts_again_takes_the_others_with_it() {
    let t = |minute: i64| START + minute * MINUTE;
    let mut page = router(ROUTER, up(t(0), t(4)), &[], "1.0");
    let samples = |of: &[(i64, f64)]| -> Vec<Sample> {
        of.iter()
            .map(|(minute, value)| Sample {
                at: t(*minute),
                value: *value,
            })
            .collect()
    };
    for series in &mut page {
        match (series.name(), series.label("le")) {
            // Every one was within a second until it started again: 2 calls,
            // and then 5 slow ones and 1 fast one.
            (queries::FIRST, "0.04" | "1.0") => {
                series.samples = samples(&[(0, 2.0), (1, 2.0), (3, 1.0)])
            }
            (queries::FIRST, _) | (queries::BEGUN, _) => {
                series.samples = samples(&[(0, 2.0), (1, 2.0), (3, 6.0)]);
            }
            (queries::EACH, _) => series.samples = samples(&[(0, 2.0), (1, 2.0), (3, 6.0)]),
            _ => {}
        }
    }
    let pages = super::counted::pages(page).unwrap();
    let page = &pages[0].1;
    let rose = page.rises(page.window(t(1), t(4)).unwrap());
    let rose: BTreeMap<(&str, &str), u64> = rose
        .map(|(series, rose)| ((series.name(), series.label("le")), rose))
        .collect();
    assert_eq!(rose[&(queries::FIRST, "1.0")], 1);
    assert_eq!(rose[&(queries::FIRST, "+Inf")], 6);
    assert_eq!(rose[&(queries::EACH, "+Inf")], 6);
}

#[test]
fn an_edge_is_a_number_however_it_is_written() {
    for le in ["1.0", "1", "1e0"] {
        let all = calls(START, NOW, 0.0, 2.0);
        let judged = seen_of(router(ROUTER, up(START, NOW), &all, le));
        assert_eq!(chat(&judged), (120, Some(Verdict::Kept)), "{le}");
        let first = judged.unwrap().classes[0].gets.first.promised.unwrap();
        assert_eq!(first.edges.over, Some(1_000_000), "{le}");
        assert_eq!(first.edges.within, Some(1_000_000), "{le}");
    }
}

/// Two jobs of a Prometheus of the cluster can read the same pod.
#[test]
fn a_pod_that_is_read_twice_counts_once() {
    let all = calls(START, NOW, 0.0, 2.0);
    let mut twice = router(ROUTER, up(START, NOW), &all, "1.0");
    let mut other = router(ROUTER, up(START, NOW), &all[..40], "1.0");
    for series in &mut other {
        series.labels.insert("job".into(), "all-pods".into());
    }
    twice.extend(other);
    assert_eq!(chat(&seen_of(twice)).0, 120);
}

/// The router counted the version's proof under the same classes.
#[test]
fn nothing_counts_before_the_version_serves() {
    let mut all = calls(START, START + 40 * MINUTE, 0.0, 1_000.0);
    all.extend(calls(START + 41 * MINUTE, NOW, 40_002.0, 2.0));
    let answers = || Answers {
        routers: router(ROUTER, up(START, NOW), &all, "1.0"),
        door: door(BEFORE, 0.0),
        servers: Vec::new(),
    };
    let since = |minute| Asked::of(&model(), |_| Some(time(START + minute * MINUTE))).unwrap();
    let judged = read(&since(40), answers(), &time(NOW));
    assert_eq!(chat(&judged), (40, Some(Verdict::TooFew)));
    let judged = read(&since(-500), answers(), &time(NOW));
    assert_eq!(chat(&judged).0, 40_040);
}

#[test]
fn a_router_that_cannot_be_read_is_not_too_little_traffic() {
    let last = NOW - 6 * MINUTE;
    let some = calls(START, last, 0.0, 1.0);
    let fails = |judged: Judged| judged.unwrap_err();
    // Its scrapes fail.
    let mut reads = up(START, last);
    reads.extend(minutes(last + MINUTE, NOW).map(|at| (at, 0.0)));
    assert_eq!(
        fails(seen_of(router(ROUTER, reads, &some, "1.0"))),
        Blind {
            since: Some(time(last)),
            why: Why::RouterFails(VERSION.into())
        }
    );
    // Nobody finds it any more.
    assert_eq!(
        fails(seen_of(router(ROUTER, up(START, last), &some, "1.0"))),
        Blind {
            since: Some(time(last)),
            why: Why::NoRouter(VERSION.into())
        }
    );
    // Or never did.
    assert_eq!(
        fails(seen_of(Vec::new())),
        Blind {
            since: None,
            why: Why::NoRouter(VERSION.into())
        }
    );
    // A scrape that fails now and then loses nothing.
    let mut reads = up(START, NOW - 4 * MINUTE);
    reads.extend(minutes(NOW - 3 * MINUTE, NOW).map(|at| (at, 0.0)));
    let judged = seen_of(router(ROUTER, reads, &some, "1.0"));
    assert_eq!(chat(&judged), (54, Some(Verdict::TooFew)));
}

#[test]
fn too_few_calls_that_were_seen_are_not_the_same_as_too_few() {
    let hole = |from: i64, to: i64| Hole {
        of: Pods::Routers,
        from: time(START + from * MINUTE),
        to: time(START + to * MINUTE),
    };
    // Nothing was read for twenty minutes in between.
    let mut reads = up(START, START + 20 * MINUTE);
    reads.extend(up(START + 40 * MINUTE, NOW));
    let mut few = calls(START, START + 20 * MINUTE, 0.0, 1.0);
    few.extend(calls(START + 40 * MINUTE, NOW, 40.0, 1.0));
    let judged = seen_of(router(ROUTER, reads.clone(), &few, "1.0"));
    // The same router was there before and after, and its counts went on.
    assert_eq!(chat(&judged), (60, Some(Verdict::TooFew)));
    let many: Vec<_> = few.iter().map(|(at, n)| (*at, n * 2.0)).collect();
    let read = |door| {
        beside(
            router(ROUTER, reads.clone(), &many, "1.0"),
            door,
            Vec::new(),
        )
    };
    let judged = read(door(BEFORE, 2.0));
    assert_eq!(chat(&judged), (120, Some(Verdict::Kept)));
    assert_eq!(judged.unwrap().hole, None);
    // The door had twice as many, so another router came and went.
    let judged = read(door(BEFORE, 4.0));
    assert_eq!(chat(&judged), (120, Some(Verdict::Unseen(hole(20, 40)))));

    // A router that came half an hour ago: Prometheus read the door before.
    let came = START + 30 * MINUTE;
    let young = || router(ROUTER, up(came, NOW), &calls(came, NOW, 0.0, 1.0), "1.0");
    assert_eq!(chat(&seen_of(young())), (30, Some(Verdict::TooFew)));
    // It read nothing at all before: that says nothing of the router.
    let judged = beside(young(), door(came, 0.0), Vec::new());
    assert_eq!(chat(&judged), (30, Some(Verdict::Unseen(hole(0, 30)))));
}

#[test]
fn answers_that_no_router_counted_are_not_too_little_traffic() {
    let idle = || router(ROUTER, up(START, NOW), &[], "1.0");
    let judged = beside(idle(), door(START, 5.0), Vec::new());
    assert_eq!(judged.unwrap_err().why, Why::NotCounted(300));
    let judged = beside(idle(), door(START, 1.0), Vec::new());
    assert_eq!(chat(&judged), (0, Some(Verdict::TooFew)));
}

/// `all` calls in the hour, `timed` of them with a time for each token.
fn some_timed(all: f64, timed: f64) -> Vec<Series> {
    let mut page = router(ROUTER, up(BEFORE, NOW), &in_the_hour(all), "1.0");
    for series in &mut page {
        if series.name() == queries::EACH {
            series.samples = to_samples(&in_the_hour(timed));
        }
    }
    page
}

fn to_samples(of: &[(i64, f64)]) -> Vec<Sample> {
    let sample = |(at, value): &(i64, f64)| Sample {
        at: *at,
        value: *value,
    };
    of.iter().map(sample).collect()
}

const BOTH: [Target; 2] = [Target::First, Target::Each];

/// That such a pod was not read, from and to these minutes of the hour.
fn unseen(of: Pods, from: i64, to: i64) -> Verdict {
    Verdict::Unseen(Hole {
        of,
        from: time(START + from * MINUTE),
        to: time(START + to * MINUTE),
    })
}

/// One of two servers has 25 of the 150 answers of a single token. Without
/// them, they would be 25 failures of 1,200 calls.
#[test]
fn a_server_that_was_not_read_makes_no_promise_missed() {
    let all_up = up(BEFORE, NOW);
    let of = |other: Vec<Series>| {
        let door = door_pod("door-a", &all_up, &[("2", in_the_hour(1_200.0))], &[]);
        let one = (in_the_hour(125.0), in_the_hour(700.0));
        let mut servers = server("a", &all_up, &one.0, &one.1);
        servers.extend(other);
        chat(&beside(some_timed(1_200.0, 1_050.0), door, servers)).1
    };
    let rest = (in_the_hour(25.0), in_the_hour(500.0));
    let unseen = |from, to| Some(unseen(Pods::Servers, from, to));
    assert_eq!(
        of(server("b", &all_up, &rest.0, &rest.1)),
        Some(Verdict::Kept)
    );
    // Never read, though it is tried.
    let fails = still(BEFORE, NOW, 0.0);
    assert_eq!(of(server("b", &fails, &[], &[])), unseen(-5, 60));
    // Not read since the hour began, and still tried.
    let last = START;
    let mut stops = up(BEFORE, last);
    stops.extend(still(last + MINUTE, NOW, 0.0));
    let stale = still(BEFORE, last, 0.0);
    assert_eq!(of(server("b", &stops, &stale, &stale)), unseen(0, 60));
    // It is gone, and nobody knows what it counted at last.
    let gone = server("b", &up(BEFORE, last), &stale, &stale);
    assert_eq!(of(gone), unseen(0, 1));
    // Its process started again.
    let mut again = still(BEFORE, START, 5.0);
    again.extend(still(START + MINUTE, NOW, 1.0));
    let none = still(BEFORE, NOW, 0.0);
    assert_eq!(of(server("b", &all_up, &none, &again)), unseen(0, 1));
    // Prometheus does not even look for it: 500 answers are nobody's.
    assert_eq!(of(Vec::new()), unseen(0, 60));

    // One that came in the hour had counted all this before its first scrape.
    let came = START + 30 * MINUTE;
    let new = server(
        "b",
        &up(came, NOW),
        &still(came, NOW, 25.0),
        &still(came, NOW, 500.0),
    );
    assert_eq!(of(new), Some(Verdict::Kept));
    // And one whose scrapes fail now and then is read.
    let mut now_and_then = all_up.clone();
    for (_, good) in now_and_then.iter_mut().step_by(3) {
        *good = 0.0;
    }
    assert_eq!(
        of(server("b", &now_and_then, &rest.0, &rest.1)),
        Some(Verdict::Kept)
    );
}

/// One of two pods of the door has 20 of the 120 calls refused with 4xx.
#[test]
fn a_door_that_was_not_read_makes_no_promise_missed() {
    let all_up = up(BEFORE, NOW);
    let servers = || {
        server(
            "a",
            &all_up,
            &still(BEFORE, NOW, 0.0),
            &in_the_hour(1_080.0),
        )
    };
    let one = || {
        let answers = [("2", in_the_hour(600.0)), ("4", in_the_hour(100.0))];
        door_pod("door-a", &all_up, &answers, &[])
    };
    let rest = [("2", in_the_hour(480.0)), ("4", in_the_hour(20.0))];
    let of = |other| {
        chat(&beside(
            some_timed(1_200.0, 1_080.0),
            [one(), other].concat(),
            servers(),
        ))
    };
    let read = of(door_pod("door-b", &all_up, &rest, &[]));
    assert_eq!(read, (1_080, Some(Verdict::Kept)));
    let fails = still(BEFORE, NOW, 0.0);
    let unseen = |from, to| Some(unseen(Pods::Door, from, to));
    assert_eq!(of(door_pod("door-b", &fails, &[], &[])).1, unseen(-5, 60));
    assert_eq!(of(Vec::new()).1, unseen(0, 60));
    // One that came in the hour had counted them before its first scrape.
    let came = START + 30 * MINUTE;
    let new = [
        ("2", still(came, NOW, 480.0)),
        ("4", still(came, NOW, 20.0)),
    ];
    let new = door_pod("door-b", &up(came, NOW), &new, &[]);
    assert_eq!(of(new).1, Some(Verdict::Kept));
}

/// One of two pods of the door has the 20 failures of a class's 1,000 calls,
/// and another class has 20 answers of a single token.
#[test]
fn a_door_that_was_not_read_makes_no_promise_kept() {
    let all_up = up(BEFORE, NOW);
    let servers = || server("a", &all_up, &in_the_hour(20.0), &in_the_hour(1_000.0));
    let of = |other| {
        let mut routers = some_timed(1_000.0, 980.0);
        for mut series in some_timed(20.0, 0.0) {
            if series.name() != queries::UP {
                series.labels.insert("priority".into(), "90".into());
                routers.push(series);
            }
        }
        let one = [("2", in_the_hour(600.0))];
        let door = [door_pod("door-a", &all_up, &one, &[]), other].concat();
        chat(&beside(routers, door, servers())).1
    };
    let rest = [("2", in_the_hour(400.0)), ("5", in_the_hour(20.0))];
    // Nobody can say whose failures they were, though all was read.
    let close = Some(Verdict::TooClose(BOTH.to_vec()));
    assert_eq!(of(door_pod("door-b", &all_up, &rest, &[])), close);
    let unseen = |from, to| Some(unseen(Pods::Door, from, to));
    let fails = still(BEFORE, NOW, 0.0);
    assert_eq!(of(door_pod("door-b", &fails, &[], &[])), unseen(-5, 60));
    assert_eq!(of(Vec::new()), unseen(0, 60));
}

/// 1,000 calls began. A server that died cut 200 of them, and the others were
/// fast.
#[test]
fn a_server_that_dies_shows_at_the_door() {
    let all_up = up(BEFORE, NOW);
    let of = |in_flight: Vec<(i64, f64)>| {
        let mut routers = some_timed(800.0, 800.0);
        for series in &mut routers {
            match series.name() {
                queries::BEGUN => series.samples = to_samples(&in_the_hour(1_000.0)),
                queries::IN_FLIGHT => series.samples = to_samples(&in_flight),
                _ => {}
            }
        }
        let answers = [("2", in_the_hour(1_000.0))];
        let door = door_pod("door-a", &all_up, &answers, &in_the_hour(200.0));
        let judged = beside(routers, door, Vec::new()).unwrap();
        let chat = judged.classes[0].clone();
        (chat.gets.unended, chat.gets.cut, chat.verdict.unwrap())
    };
    let none = still(BEFORE, NOW, 0.0);
    assert_eq!(of(none), (200, 200, Verdict::BrokeOff(200)));
    // Those that still run have not broken off.
    assert_eq!(of(in_the_hour(200.0)), (0, 0, Verdict::Kept));
    // As many ran when the hour began as run now: 200 are missing.
    let steady = still(BEFORE, NOW, 30.0);
    assert_eq!(of(steady), (200, 200, Verdict::BrokeOff(200)));
}

/// A router was not read for a while and is gone. The one after it has 600
/// calls, and the door knows how many there were.
#[test]
fn a_router_that_went_unread_is_not_forgotten() {
    let last = START + 10 * MINUTE;
    let came = START + 30 * MINUTE;
    // It took `lost` calls after its last read, and the next one had `first` by
    // the time it was read.
    let of = |lost: f64, first: f64| {
        let mut reads = up(BEFORE, last);
        reads.extend(still(last + MINUTE, came, 0.0));
        let mut routers = router(ROUTER, reads, &still(BEFORE, last, 7.0), "1.0");
        routers.extend(router(
            "support-assistant-16079bba-router-b",
            up(came, NOW),
            &calls(came, NOW, first, 20.0),
            "1.0",
        ));
        let mut answers = still(BEFORE, last, 7.0);
        answers.extend(still(last + MINUTE, came - MINUTE, 7.0 + lost));
        answers.extend(calls(came, NOW, 7.0 + lost + first, 20.0));
        let door = door_pod("door-a", &up(BEFORE, NOW), &[("2", answers)], &[]);
        let judged = beside(routers, door, Vec::new());
        (judged.as_ref().unwrap().hole, chat(&judged))
    };
    // Prometheus went round once more, and did not find it.
    let lost = Hole {
        of: Pods::Routers,
        from: time(last),
        to: time(came + MINUTE),
    };
    assert_eq!(of(0.0, 0.0), (Some(lost), (600, Some(Verdict::Kept))));
    let unseen = Some(Verdict::Unseen(lost));
    assert_eq!(of(100.0, 0.0), (Some(lost), (600, unseen)));
    // Prometheus looked before the new one came, so all that it ever counted is
    // of this hour.
    assert_eq!(of(0.0, 100.0), (Some(lost), (700, Some(Verdict::Kept))));
}

/// Another of the door's numbers, beside those of `door_pod`.
fn of_the_door(name: &str, labels: &[(&str, &str)], samples: Vec<(i64, f64)>) -> Series {
    let mut all = vec![("__name__", name), ("pod", "door-a")];
    all.extend([("envoy_http_conn_manager_prefix", "door")]);
    all.extend(labels);
    series(&all, samples)
}

/// 1,000 good answers of a single token, and a pod of the door that is gone.
/// It can have refused them all, for all that anybody knows.
#[test]
fn a_door_that_was_replaced_takes_no_call_out_of_the_count() {
    let all_up = up(BEFORE, NOW);
    let one = [("2", in_the_hour(500.0))];
    let mut door = door_pod("door-a", &all_up, &one, &[]);
    let none = still(BEFORE, START, 0.0);
    door.extend(door_pod("door-b", &up(BEFORE, START), &[("2", none)], &[]));
    let servers = server("a", &all_up, &in_the_hour(1_000.0), &in_the_hour(1_000.0));
    let judged = beside(some_timed(1_000.0, 0.0), door, servers);
    let gone = Some(unseen(Pods::Door, 0, 1));
    assert_eq!(chat(&judged), (1_000, gone));
    let gets = judged.unwrap().classes[0].gets;
    assert_eq!((gets.callers.least, gets.failed.least), (0, 0));
}

/// A number that is not there is one that Prometheus does not keep only when
/// nothing else explains it.
#[test]
fn a_number_that_nothing_happened_to_is_not_one_that_is_dropped() {
    let all_up = up(BEFORE, NOW);
    let without = |calls: f64, name: &str| {
        let mut routers = some_timed(calls, calls);
        routers.retain(|series| series.name() != name);
        routers
    };
    // 600 answers of a single token, and one that a server failed.
    let answers = [("2", in_the_hour(600.0)), ("5", in_the_hour(1.0))];
    let door = || door_pod("door-a", &all_up, &answers, &[]);
    let answered = || server("a", &all_up, &in_the_hour(600.0), &in_the_hour(600.0));
    let judged = beside(without(601.0, queries::EACH), door(), answered());
    assert_eq!(chat(&judged), (601, Some(Verdict::Kept)));
    // A server that still loads its model shows no number at all.
    let mut loads = server("b", &still(BEFORE, NOW, 0.0), &[], &[]);
    loads.retain(|series| series.name() == queries::UP);
    let judged = beside(some_timed(600.0, 600.0), door(), loads);
    assert_eq!(chat(&judged), (600, Some(Verdict::Kept)));
    // One that is gone had them, and the one after it has none yet.
    let mut servers = server("a", &up(BEFORE, START), &still(BEFORE, START, 0.0), &[]);
    let none = still(START, NOW, 0.0);
    servers.extend(server("b", &up(START, NOW), &none, &none));
    let judged = beside(without(601.0, queries::EACH), door(), servers);
    assert_eq!(chat(&judged).1, Some(unseen(Pods::Servers, 0, 1)));
}

/// The door sent 300 calls past a router that did not answer, and nobody knows
/// how they did.
#[test]
fn calls_past_a_router_hold_back_that_it_was_kept() {
    let of = |routers: Vec<Series>, past: f64| {
        let answers = [("2", in_the_hour(1_000.0 + past))];
        let mut door = door_pod("door-a", &up(BEFORE, NOW), &answers, &[]);
        door.push(of_the_door(queries::PAST, &[], in_the_hour(past)));
        chat(&beside(routers, door, Vec::new())).1
    };
    let routers = || some_timed(1_000.0, 1_000.0);
    assert_eq!(of(routers(), 300.0), Some(Verdict::Past(300)));
    assert_eq!(of(routers(), 5.0), Some(Verdict::Kept));
    // Nor is it said when a router is gone besides.
    let and_one_that_went = || {
        let mut routers = routers();
        let went = START + 30 * MINUTE;
        let none = still(BEFORE, went, 0.0);
        let other = "support-assistant-16079bba-router-b";
        routers.extend(router(other, up(BEFORE, went), &none, "1.0"));
        routers
    };
    let gone = Some(unseen(Pods::Routers, 30, 31));
    assert_eq!(of(and_one_that_went(), 300.0), gone);
    assert_eq!(of(and_one_that_went(), 5.0), Some(Verdict::Kept));
}

/// The door gave 700 answers with 2xx and 700 have a time for each token. So
/// none had a single one, and the 300 others failed, whatever the server that
/// died has counted.
#[test]
fn the_calls_of_a_server_that_died_are_missed_at_once() {
    let all_up = up(BEFORE, NOW);
    let answers = [("2", in_the_hour(700.0)), ("5", in_the_hour(300.0))];
    let door = door_pod("door-a", &all_up, &answers, &[]);
    let none = still(BEFORE, START, 0.0);
    let mut servers = server("a", &up(BEFORE, START), &none, &none);
    let rest = (still(BEFORE, NOW, 0.0), in_the_hour(400.0));
    servers.extend(server("b", &all_up, &rest.0, &rest.1));
    let judged = beside(some_timed(1_000.0, 700.0), door, servers);
    assert_eq!(chat(&judged).1, Some(Verdict::Missed(BOTH.to_vec())));
}

/// What the door refuses itself is no call that a router lost, unless it was
/// while no router was read.
#[test]
fn what_the_door_refused_for_others_holds_nothing_back() {
    let went = START + 30 * MINUTE;
    let of = |refused: Vec<(i64, f64)>| {
        let mut routers = some_timed(1_000.0, 1_000.0);
        let other = "support-assistant-16079bba-router-b";
        let none = still(BEFORE, went, 0.0);
        routers.extend(router(other, up(BEFORE, went), &none, "1.0"));
        let mut door = door(BEFORE, 0.0);
        let status = [("envoy_response_code_class", "4")];
        door.push(of_the_door(queries::ALL_ANSWERS, &status, refused));
        chat(&beside(routers, door, Vec::new())).1
    };
    assert_eq!(of(in_the_hour(300.0)), Some(Verdict::Kept));
    let mut then = still(BEFORE, went, 0.0);
    then.extend(still(went + MINUTE, NOW, 300.0));
    assert_eq!(of(then), Some(unseen(Pods::Routers, 30, 31)));
}

/// The server said 200, and failed after some tokens. The door has it as a good
/// answer, and only the server says that it was none.
#[test]
fn an_answer_that_failed_after_it_began_has_failed() {
    let all_up = up(BEFORE, NOW);
    let of = |failed: f64| {
        let answers = [("2", in_the_hour(1_000.0))];
        let door = door_pod("door-a", &all_up, &answers, &[]);
        let mut servers = server("a", &all_up, &in_the_hour(20.0), &in_the_hour(1_000.0));
        let of_it = [
            ("__name__", queries::FAILED),
            ("version", VERSION),
            ("pod", "a"),
            ("finished_reason", "error"),
        ];
        servers.push(series(&of_it, in_the_hour(failed)));
        let judged = beside(some_timed(1_000.0, 980.0), door, servers);
        let gets = judged.as_ref().unwrap().classes[0].gets;
        (gets.failed.most, chat(&judged).1.unwrap())
    };
    assert_eq!(of(0.0), (0, Verdict::Kept));
    assert_eq!(of(20.0), (20, Verdict::TooClose(BOTH.to_vec())));
}

/// The router writes its page while calls go on.
#[test]
fn numbers_a_few_calls_apart_still_make_sense() {
    let of = |timed| {
        let door = door(BEFORE, 0.0);
        beside(some_timed(1_000.0, timed), door, Vec::new())
    };
    assert_eq!(chat(&of(1_001.0)), (1_000, Some(Verdict::Kept)));
    assert_eq!(chat(&of(1_010.0)).1, Some(Verdict::Kept));
    assert!(matches!(of(1_011.0).unwrap_err().why, Why::NoSense(_)));
    // Of a hundred calls one may miss, and two are unknown.
    let few = beside(some_timed(100.0, 102.0), door(BEFORE, 0.0), Vec::new());
    assert_eq!(chat(&few).1, Some(Verdict::TooClose(vec![Target::First])));
}

/// What a Prometheus of the cluster drops is not what did not happen.
#[test]
fn a_number_that_is_not_kept_is_no_verdict() {
    let of = |name: &str, single: f64| {
        let mut routers = some_timed(600.0, 600.0);
        routers.retain(|series| series.name() != name);
        let all_up = up(BEFORE, NOW);
        let servers = server("a", &all_up, &in_the_hour(single), &in_the_hour(600.0));
        beside(routers, door(BEFORE, 10.0), servers)
    };
    for name in [
        queries::FIRST,
        queries::EACH,
        queries::BEGUN,
        queries::IN_FLIGHT,
    ] {
        assert_eq!(of(name, 0.0).unwrap_err().why, Why::NotKept(name));
    }
    // A model whose answers all have a single token has no time for each.
    assert_eq!(chat(&of(queries::EACH, 600.0)).1, Some(Verdict::Kept));

    // Without the door's number of all its answers, it is not said to be none.
    let mut whole = door(BEFORE, 10.0);
    let refused = |door| {
        let judged = beside(some_timed(600.0, 600.0), door, Vec::new());
        judged.unwrap().door_itself
    };
    assert_eq!(refused(whole.clone()), Some(OfDoor::default()));
    whole.retain(|series| series.name() != queries::ALL_ANSWERS);
    assert_eq!(refused(whole), None);
}

#[test]
fn an_answer_that_makes_no_sense_is_no_verdict() {
    let good = || router(ROUTER, up(START, NOW), &calls(START, NOW, 0.0, 2.0), "1.0");
    let why = |routers| match seen_of(routers).unwrap_err().why {
        Why::NoSense(why) => why,
        why => panic!("{why}"),
    };
    let with = |label: &str, value: &str| {
        let mut page = good();
        page[1].labels.insert(label.into(), value.into());
        page
    };
    assert_eq!(
        why(with("priority", "chat")),
        "a priority that is no number in `llm_d_epp_request_ttft_seconds_bucket` of a router"
    );
    assert_eq!(
        why(with("le", "fast")),
        "an edge that is no time in `llm_d_epp_request_ttft_seconds_bucket` of a router"
    );
    let mut nan = good();
    nan[1].samples[3].value = f64::NAN;
    assert_eq!(
        why(nan),
        "a count in `llm_d_epp_request_ttft_seconds_bucket` that is below zero or no number"
    );
    let mut more_below = good();
    for sample in &mut more_below[1].samples {
        sample.value *= 2.0;
    }
    let mismatch = "counts of a router that do not fit each other, for the class of priority 100";
    assert_eq!(why(more_below), mismatch);
    // The edge above all others is missing.
    let mut cut = good();
    cut.retain(|series| series.label("le") != "+Inf");
    assert_eq!(why(cut), mismatch);
}

#[test]
fn only_versions_that_serve_are_asked_about() {
    let mut model = model();
    let since = |_: &_| None;
    assert_eq!(Asked::of(&model, since).unwrap().versions[0].name, VERSION);
    let mut next = model.versions[0].clone();
    next.id = "5e4673b0".into();
    next.phase = tenir_record::model::ModelPhase::Leaving;
    model.versions.push(next);
    assert_eq!(Asked::of(&model, since).unwrap().versions.len(), 1);
    model.versions.remove(0);
    assert_eq!(Asked::of(&model, since), None);
}

// Prometheus itself.

async fn answering(answer: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/query"))
        .respond_with(answer)
        .mount(&server)
        .await;
    server
}

async fn why(answer: ResponseTemplate) -> Why {
    let server = answering(answer).await;
    let prometheus = Prometheus::at(&server.uri()).unwrap();
    let blind = judge(&prometheus, &asked(), None).await.unwrap_err();
    assert_eq!(blind.since, None);
    match blind.why {
        // Its port is another one each time.
        Why::NoAnswer { why, detail, .. } => Why::NoAnswer {
            address: "it".into(),
            why,
            detail,
        },
        Why::LetsNobodyIn { status, .. } => Why::LetsNobodyIn {
            address: "it".into(),
            status,
        },
        why => why,
    }
}

#[tokio::test]
async fn why_tenir_cannot_see() {
    let json = |text: &str| ResponseTemplate::new(200).set_body_string(text);
    let mut all = Vec::new();
    for answer in [
        ResponseTemplate::new(401),
        ResponseTemplate::new(302).insert_header("location", "http://sign-in.example.com"),
        ResponseTemplate::new(503).set_body_string("<html>no upstream</html>"),
        ResponseTemplate::new(422).set_body_string(
            r#"{"status":"error","errorType":"execution","error":"query processing would load too many samples into memory"}"#,
        ),
        json("<html>hello</html>"),
        json(r#"{"status":"success"}"#),
        json(r#"{"status":"success","data":{"resultType":"vector","result":[]}}"#),
        json(r#"{"status":"success","data":{"resultType":"scalar","result":[1.0,"1"]},"warnings":["a store is away"]}"#),
    ] {
        all.push(format!("Tenir cannot see how the model does: {}.", why(answer).await));
    }
    all.push(Why::NoRouter(VERSION.into()).to_string());
    all.push(Why::RouterFails(VERSION.into()).to_string());
    all.push(Why::NotCounted(300).to_string());
    all.push(Why::NotKept(queries::IN_FLIGHT).to_string());
    insta::assert_snapshot!(all.join("\n"));

    // No answer at all: the status has Tenir's words, and the log the rest.
    let breaks = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let there = breaks.local_addr().unwrap();
    std::thread::spawn(move || {
        for connection in breaks.incoming() {
            let mut asked = [0; 1_024];
            let _ = std::io::Read::read(&mut connection.unwrap(), &mut asked);
        }
    });
    for (address, says) in [
        ("http://127.0.0.1:1", "it refused the connection"),
        ("http://prometheus.invalid", "its name is not known"),
        (&format!("http://{there}"), "the connection broke off"),
    ] {
        let prometheus = Prometheus::at(address).unwrap();
        let blind = judge(&prometheus, &asked(), None).await.unwrap_err();
        let said = blind.why.to_string();
        let all = format!("Prometheus at {address} does not answer: {says}");
        assert_eq!(said, all);
        assert!(blind.why.in_full().len() > all.len(), "{blind:?}");
    }
}

/// A Prometheus with the real answers, under a path.
async fn real() -> MockServer {
    let server = MockServer::start().await;
    let at = "/metrics/api/v1/query";
    let clock = format!(
        r#"{{"status":"success","data":{{"resultType":"scalar","result":[{0},"{0}"]}}}}"#,
        ANSWERED_AT / 1_000
    );
    Mock::given(path(at))
        .and(query_param("query", "time()"))
        .and(query_param_is_missing("time"))
        .respond_with(ResponseTemplate::new(200).set_body_string(clock))
        .mount(&server)
        .await;
    for (name, answer) in [
        (queries::FIRST, ROUTERS),
        (queries::ALL_ANSWERS, DOOR),
        (queries::LENGTHS, SERVERS),
    ] {
        Mock::given(path(at))
            .and(query_param_contains("query", name))
            .and(query_param("time", time(ANSWERED_AT).to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(answer))
            .mount(&server)
            .await;
    }
    server
}

/// The hour ends when Prometheus says it is now, whatever the keeper's clock
/// says.
#[tokio::test]
async fn a_judgment_by_prometheus_own_time() {
    let server = real().await;
    let prometheus = Prometheus::at(&format!("{}/metrics", server.uri())).unwrap();
    let asked = asked_of_the_real_one();
    let seen: Seen = judge(&prometheus, &asked, None).await.unwrap();
    assert_eq!(at(&seen.to), ANSWERED_AT);
    assert_eq!(seen.classes[0].verdict, Some(Verdict::Kept));
    // An hour that is over is asked for by its end.
    let same = judge(&prometheus, &asked, Some(time(ANSWERED_AT))).await;
    assert_eq!(same, Ok(seen));
}

#[tokio::test(start_paused = true)]
async fn a_prometheus_that_hangs_holds_up_no_tick() {
    let server = answering(ResponseTemplate::new(200).set_delay(Duration::from_secs(86_400))).await;
    let prometheus = Prometheus::at(&server.uri()).unwrap();
    let mut watch = Watch::default();
    let before = tokio::time::Instant::now();
    let of = asked();
    assert_eq!(watch.look(&prometheus, &of, false).await, None);
    assert_eq!(watch.look(&prometheus, &of, false).await, None);
    assert!(before.elapsed() < Duration::from_secs(1));

    // It is known to hang within its limit. Since when Tenir does not see is
    // told by what it saw before.
    tokio::time::sleep(Duration::from_secs(60)).await;
    let blind = |looked: Option<&Looked>| looked.unwrap().now.clone().unwrap_err();
    let first = blind(watch.look(&prometheus, &of, false).await);
    assert!(
        matches!(&first.why, Why::NoAnswer { why, .. } if why == "none came within 10 seconds"),
        "{first:?}"
    );
    assert_eq!(first.since, None);
    // Neither does the next one that hangs say so.
    tokio::time::sleep(Duration::from_secs(60)).await;
    watch.look(&prometheus, &of, false).await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    let later = blind(watch.look(&prometheus, &of, false).await);
    assert_eq!(later.since, None);
}

/// Whether a server went away is read from what it counted, and never guessed:
/// a miss counts only when it surely did not.
#[test]
fn a_miss_counts_only_when_the_server_stood() {
    let calls = in_the_hour(1_000.0);
    // Each answer is over after the promised time.
    let slow = |samples: &[Series]| {
        let slow = |of: &Series| {
            let mut of = of.clone();
            if of.name() == queries::FIRST && of.labels["le"] != "+Inf" {
                of.samples.iter_mut().for_each(|sample| sample.value = 0.0);
            }
            of
        };
        samples.iter().map(slow).collect::<Vec<_>>()
    };
    let judged = |servers: Vec<Series>| {
        let routers = slow(&router(ROUTER, up(BEFORE, NOW), &calls, "1.0"));
        let door = door_pod(
            "door-a",
            &up(BEFORE, NOW),
            &[("2", calls.clone())],
            &still(BEFORE, NOW, 0.0),
        );
        let seen = beside(routers, door, servers).unwrap();
        let chat = seen.classes[0].class.clone();
        let verdict = seen.classes[0].verdict.clone();
        assert!(matches!(verdict, Some(Verdict::Missed(_))), "{seen:?}");
        (seen.stood, seen.says(&chat))
    };
    let of = |up: &[(i64, f64)], counts: &[(i64, f64)]| {
        let none: Vec<_> = counts.iter().map(|(at, _)| (*at, 0.0)).collect();
        server("server-a", up, &none, counts)
    };
    let half = START + 30 * MINUTE;
    let whole = up(BEFORE, NOW);
    let stood = (Stood::Yes, Some(false));
    let went = (Stood::No, None);
    let unknown = (Stood::Unknown, None);
    assert_eq!(judged(of(&whole, &calls)), stood);
    // Its process started again: what it counted begins with nothing.
    let mut again = calls.clone();
    let later = again.iter_mut().filter(|(at, _)| *at > half);
    later.for_each(|(_, count)| *count = 5.0);
    assert_eq!(judged(of(&whole, &again)), went);
    // Another pod came for it, and Prometheus no longer looks at the first.
    let part = |from, to| {
        let within = calls.iter().filter(|(at, _)| (from..=to).contains(at));
        within.copied().collect::<Vec<_>>()
    };
    let mut both = of(&up(BEFORE, half), &part(BEFORE, half));
    let mut second = of(&up(half + MINUTE, NOW), &part(half + MINUTE, NOW));
    for series in &mut second {
        series.labels.insert("pod".into(), "server-b".into());
    }
    both.extend(second);
    assert_eq!(judged(both), went);
    // Nobody reads it, or did not until now.
    assert_eq!(judged(Vec::new()), unknown);
    let fails: Vec<_> = whole
        .iter()
        .map(|(at, _)| (*at, f64::from(u8::from(*at <= half))))
        .collect();
    assert_eq!(judged(of(&fails, &part(BEFORE, half))), unknown);
}

/// A copy that is added, as in a switch or by what scales the model, and one
/// that is taken: neither says anything against the others. One that another
/// takes the place of was lost, and so was one that nobody took.
#[test]
fn a_copy_that_comes_or_goes_was_not_lost() {
    let copy = |pod: &str, from: i64, to: i64| {
        let counts = calls(from, to, 0.0, 5.0);
        let none: Vec<_> = counts.iter().map(|(at, _)| (*at, 0.0)).collect();
        server(pod, &up(from, to), &none, &counts)
    };
    let stood = |least: usize, copies: &[(&str, i64, i64)]| {
        let mut asked = asked();
        asked.versions[0].copies = least;
        let servers = copies
            .iter()
            .flat_map(|(pod, from, to)| copy(pod, *from, *to));
        let answers = Answers {
            routers: router(ROUTER, up(BEFORE, NOW), &in_the_hour(1_000.0), "1.0"),
            door: door(BEFORE, 1_000.0),
            servers: servers.collect(),
        };
        let seen = read(&asked, answers, &time(NOW)).unwrap();
        (seen.stood, seen.moved)
    };
    let at = |minute: i64| START + minute * MINUTE;
    let (a, b) = (("server-a", BEFORE, NOW), ("server-b", BEFORE, NOW));
    assert_eq!(stood(1, &[a]), (Stood::Yes, false));
    assert_eq!(
        stood(1, &[a, ("server-c", at(20), NOW)]),
        (Stood::Yes, true)
    );
    assert_eq!(
        stood(2, &[a, ("server-c", at(20), NOW)]),
        (Stood::Yes, true)
    );
    let taken = ("server-c", BEFORE, at(30));
    assert_eq!(stood(1, &[a, taken]), (Stood::Yes, true));
    assert_eq!(stood(2, &[a, b, taken]), (Stood::Yes, true));
    // It came, and went once fewer were enough: that takes ten minutes at least.
    let both = ("server-c", at(15), at(40));
    assert_eq!(stood(2, &[a, b, both]), (Stood::Yes, true));
    // Fewer are left than there are to be.
    assert_eq!(stood(2, &[a, taken]).0, Stood::No);
    // Another one came for it, while it ended its answers or right after.
    for came in [22, 32] {
        let another = ("server-d", at(came), NOW);
        assert_eq!(stood(1, &[a, taken, another]).0, Stood::No, "{came}");
    }
    // One that comes long after was called by the callers.
    let later = ("server-d", at(50), NOW);
    assert_eq!(stood(1, &[a, taken, later]), (Stood::Yes, true));
}
