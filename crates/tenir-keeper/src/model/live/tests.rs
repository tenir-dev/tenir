// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::time::Duration;

use tenir_record::model::PlacedModel;
use wiremock::matchers::{method, path, query_param, query_param_contains, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::prometheus::{Sample, Series, series_of};
use super::verdict::{Against, Counted, Elsewhere, Histogram, NO_END, judged};
use super::{
    Answered, Answers, Asked, Between, Blind, Hole, Judged, Prometheus, Seen, Span, Target,
    Verdict, Watch, Why, at, judge, queries, read, servers, time,
};

/// The answers of a Prometheus v3.17.0, with the rules of the pack
/// `prometheus`, that read the pages which a router v0.10.0, a model server
/// and a door had on a cluster. The counts were made to grow, half of them a
/// second. The router's errors and the calls under the name that `KServe` adds
/// are ours.
const ROUTERS: &[u8] = include_bytes!("answers/routers.json");
const DOOR: &[u8] = include_bytes!("answers/door.json");
const SERVERS: &[u8] = include_bytes!("answers/servers.json");
const ANSWERED_AT: i64 = 1_798_146_334_000;

const VERSION: &str = "support-assistant-16079bba";
const MINUTE: i64 = 60_000;
/// The end of the hour in the tests that make their own samples.
const NOW: i64 = 1_800_000_000_000;
const START: i64 = NOW - 60 * MINUTE;

fn model() -> PlacedModel {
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

/// Nothing failed, and no answer had a single token.
const CLEAR: Elsewhere = Elsewhere {
    single: Some(0),
    callers: Some(0),
    failed: Some(0),
};

/// The verdict for the promise `{ ttft, tpot, goodput }`.
fn verdict(promise: &str, counted: &Counted, elsewhere: Elsewhere) -> Verdict {
    let slo = serde_saphyr::from_str(promise).unwrap();
    judged(Some(&slo), counted, elsewhere, None).1.unwrap()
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
    let (gets, verdict) = judged(Some(&slo), &calls, CLEAR, None);
    assert_eq!(verdict, Some(Verdict::Missed(vec![Target::Each])));
    assert_eq!((gets.calls, gets.share), (1_000, 9_900));
    assert_eq!(
        gets.each.promised,
        Some(Against {
            target: 50_000,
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
    let (gets, verdict) = judged(None, &counted(1_000, 900, [940, 950, 990]), CLEAR, None);
    assert_eq!(verdict, None);
    assert_eq!((gets.calls, gets.share), (1_000, 9_500));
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
    let failed = |failed| Elsewhere {
        failed: Some(failed),
        ..CLEAR
    };
    let of = |untimed, elsewhere| verdict(CHAT, &some_untimed(untimed), elsewhere);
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
    let both = || Verdict::TooClose(vec![Target::First, Target::Each]);
    let of = |untimed, single, callers, failed| {
        let elsewhere = Elsewhere {
            single,
            callers,
            failed,
        };
        verdict(CHAT, &some_untimed(untimed), elsewhere)
    };
    // Answers of one token are whole, and have no time for each token.
    assert_eq!(of(1_000, Some(1_000), Some(0), Some(0)), Verdict::Kept);
    assert_eq!(of(20, Some(20), Some(0), Some(0)), Verdict::Kept);
    // As many failed, of this class or of another.
    assert_eq!(of(20, Some(20), Some(0), Some(20)), both());
    // What a caller did wrong is no miss of the model's.
    assert_eq!(of(500, Some(0), Some(500), Some(0)), Verdict::Kept);
    assert_eq!(of(950, Some(0), Some(950), Some(0)), Verdict::TooFew);
    assert_eq!(of(20, Some(0), Some(20), Some(20)), both());
    // Nobody could be asked.
    assert_eq!(of(20, None, None, None), both());
    assert_eq!(of(0, None, None, None), Verdict::Kept);
    assert_eq!(of(20, Some(0), None, Some(20)), both());
}

// The reading.

#[test]
fn the_answers_of_a_real_prometheus() {
    let seen = read(&asked(), answers(), &time(ANSWERED_AT)).unwrap();
    // It had read for ten seconds, so the hour before is not seen.
    let hole = Hole {
        from: time(ANSWERED_AT - 60 * MINUTE),
        to: time(1_798_146_323_217),
    };
    assert_eq!(seen.hole.as_ref(), Some(&hole));
    let [chat, documents, batch] = seen.classes.as_slice() else {
        panic!("{:?}", seen.classes);
    };
    // Eight seconds of four calls, each under two names, twice a second.
    assert_eq!((chat.class.as_str(), chat.gets.calls), ("chat", 128));
    assert_eq!(chat.verdict, Some(Verdict::Kept));
    assert_eq!(chat.gets.failed, Between { least: 0, most: 0 });
    assert_eq!(chat.gets.unended, 0);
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
    assert_eq!(documents.gets.calls, 32);
    let refused = Between {
        least: 16,
        most: 16,
    };
    assert_eq!(documents.gets.failed, refused);
    assert_eq!(documents.verdict, Some(Verdict::Unseen(hole)));
    assert_eq!((batch.gets.calls, &batch.verdict), (16, &None));
    assert_eq!(seen.door.map(|door| door.failed), Some(0));
    assert_eq!(seen.door.map(|door| door.well), Some(40));
}

fn series(labels: &[(&str, &str)], samples: Vec<(i64, f64)>) -> Series {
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
/// time, all of them fast.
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
    page
}

fn up(from: i64, to: i64) -> Vec<(i64, f64)> {
    minutes(from, to).map(|at| (at, 1.0)).collect()
}

/// The door, read all the time, with `well` answers a minute.
fn door(from: i64, well: f64) -> Vec<Series> {
    let mut count = 0.0;
    let answers = minutes(from, NOW).map(|at| {
        count += well;
        (at, count)
    });
    let of = |name| [("__name__", name), ("pod", "door-a")];
    let mut labels = of(queries::ANSWERS).to_vec();
    labels.extend([
        ("envoy_route", "support/support-assistant/named"),
        ("envoy_response_code_class", "2"),
    ]);
    vec![
        series(&labels, answers.collect()),
        series(&of(queries::UP), up(from, NOW)),
    ]
}

/// What is seen of a router beside a door that is well read.
fn seen_of(routers: Vec<Series>) -> Judged {
    let answers = Answers {
        routers,
        door: door(START - 5 * MINUTE, 0.0),
        servers: Vec::new(),
    };
    read(&asked(), answers, &time(NOW))
}

fn chat(judged: &Judged) -> (u64, Option<Verdict>) {
    let chat = &judged.as_ref().unwrap().classes[0];
    (chat.gets.calls, chat.verdict.clone())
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
    let whole = START - 5 * MINUTE;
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
    let rose: BTreeMap<(&str, &str), u64> = page
        .series
        .iter()
        .map(|series| (series.name(), series.label("le")))
        .zip(page.rises(t(1), t(4)))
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
        door: door(START - 5 * MINUTE, 0.0),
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
        from: time(START + from * MINUTE),
        to: time(START + to * MINUTE),
    };
    // Nothing was read for twenty minutes in between.
    let mut reads = up(START, START + 20 * MINUTE);
    reads.extend(up(START + 40 * MINUTE, NOW));
    let mut few = calls(START, START + 20 * MINUTE, 0.0, 1.0);
    few.extend(calls(START + 40 * MINUTE, NOW, 40.0, 1.0));
    let judged = seen_of(router(ROUTER, reads.clone(), &few, "1.0"));
    assert_eq!(chat(&judged), (60, Some(Verdict::Unseen(hole(20, 40)))));
    // The counts went on, and a hundred are enough.
    let many: Vec<_> = few.iter().map(|(at, n)| (*at, n * 2.0)).collect();
    let judged = seen_of(router(ROUTER, reads, &many, "1.0"));
    assert_eq!(chat(&judged), (120, Some(Verdict::Kept)));
    assert_eq!(judged.unwrap().hole, Some(hole(20, 40)));

    // A router that came half an hour ago: Prometheus read the door before.
    let came = START + 30 * MINUTE;
    let young = || router(ROUTER, up(came, NOW), &calls(came, NOW, 0.0, 1.0), "1.0");
    assert_eq!(chat(&seen_of(young())), (30, Some(Verdict::TooFew)));
    // It read nothing at all before: that says nothing of the router.
    let answers = Answers {
        routers: young(),
        door: door(came, 0.0),
        servers: Vec::new(),
    };
    let judged = read(&asked(), answers, &time(NOW));
    assert_eq!(chat(&judged), (30, Some(Verdict::Unseen(hole(0, 30)))));
}

#[test]
fn answers_that_no_router_counted_are_not_too_little_traffic() {
    let answers = |well| Answers {
        routers: router(ROUTER, up(START, NOW), &[], "1.0"),
        door: door(START, well),
        servers: Vec::new(),
    };
    let judged = read(&asked(), answers(5.0), &time(NOW));
    assert_eq!(judged.unwrap_err().why, Why::NotCounted(300));
    let judged = read(&asked(), answers(1.0), &time(NOW));
    assert_eq!(chat(&judged), (0, Some(Verdict::TooFew)));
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

// The servers' numbers.

#[test]
fn what_the_servers_said_over_a_stretch() {
    // Eight seconds of a real answer. This server has no cache of prompts.
    let said = servers::said_of(
        series_of(SERVERS).unwrap(),
        ANSWERED_AT - 10_000,
        ANSWERED_AT,
    );
    let said = said.unwrap();
    assert_eq!(said.copies, 1);
    assert_eq!(said.cache_used.map(|level| level.most), Some(0.0));
    assert_eq!((said.put_back, said.found), (Some(0), None));

    let of = |pod, name, samples| {
        series(
            &[("__name__", name), ("version", VERSION), ("pod", pod)],
            samples,
        )
    };
    let t = |minute: i64| START + minute * MINUTE;
    let answer = || {
        vec![
            of("a", queries::UP, up(t(0), t(4))),
            of("b", queries::UP, up(t(0), t(4))),
            of(
                "a",
                queries::CACHE_USED,
                vec![(t(1), 0.9), (t(2), 0.5), (t(3), 0.7)],
            ),
            of("b", queries::CACHE_USED, vec![(t(2), 0.2), (t(3), 0.2)]),
            of("a", queries::LOOKED_UP, calls(t(0), t(4), 100.0, 100.0)),
            of("a", queries::FOUND, calls(t(0), t(4), 100.0, 25.0)),
            of("b", queries::PUT_BACK, calls(t(0), t(4), 7.0, 1.0)),
        ]
    };
    let said = servers::said_of(answer(), t(1), t(3)).unwrap();
    assert_eq!(said.copies, 2);
    let used = said.cache_used.unwrap();
    assert!((used.mean - 0.4).abs() < 1e-9 && (used.most - 0.7).abs() < 1e-9);
    assert_eq!((said.found, said.put_back), (Some(0.25), Some(2)));
    assert_eq!((said.found_beside, said.waiting), (None, None));
    // Between two scrapes there is none, and nothing is made up.
    let none = servers::said_of(answer(), t(1) + 1, t(2) - 1).unwrap();
    assert_eq!(none, servers::Said::default());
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
        Why::NoAnswer { why, .. } => Why::NoAnswer {
            address: "it".into(),
            why,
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
    insta::assert_snapshot!(all.join("\n"));

    // Nobody listens there.
    let nobody = Prometheus::at("http://127.0.0.1:1").unwrap();
    let blind = judge(&nobody, &asked(), None).await.unwrap_err();
    assert!(
        matches!(&blind.why, Why::NoAnswer { why, .. } if why.contains("onnection refused")),
        "{blind:?}"
    );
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
        (queries::ANSWERS, DOOR),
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
    let seen: Seen = judge(&prometheus, &asked(), None).await.unwrap();
    assert_eq!(at(&seen.to), ANSWERED_AT);
    assert_eq!(seen.classes[0].verdict, Some(Verdict::Kept));
    let door = Answered {
        well: 40,
        ..Answered::default()
    };
    assert_eq!(seen.door, Some(door));
    // An hour that is over is asked for by its end.
    let same = judge(&prometheus, &asked(), Some(time(ANSWERED_AT))).await;
    assert_eq!(same, Ok(seen));
}

#[tokio::test(start_paused = true)]
async fn a_prometheus_that_hangs_holds_up_no_tick() {
    let server = answering(ResponseTemplate::new(200).set_delay(Duration::from_secs(86_400))).await;
    let prometheus = Prometheus::at(&server.uri()).unwrap();
    let mut watch = Watch::default();
    let now = |minute: i64| time(NOW + minute * MINUTE);
    let before = tokio::time::Instant::now();
    assert_eq!(watch.look(&prometheus, &asked(), &now(0)).await, None);
    assert_eq!(watch.look(&prometheus, &asked(), &now(0)).await, None);
    assert!(before.elapsed() < Duration::from_secs(1));

    // It is known to hang within its limit, and since when.
    tokio::time::sleep(Duration::from_secs(60)).await;
    let blind = |judged: Option<&Judged>| judged.unwrap().clone().unwrap_err();
    let first = blind(watch.look(&prometheus, &asked(), &now(1)).await);
    assert!(
        matches!(&first.why, Why::NoAnswer { why, .. } if why == "none came within 10 seconds"),
        "{first:?}"
    );
    assert_eq!(first.since, Some(now(1)));
    // The next one that hangs does not move it.
    tokio::time::sleep(Duration::from_secs(60)).await;
    watch.look(&prometheus, &asked(), &now(2)).await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    let later = blind(watch.look(&prometheus, &asked(), &now(3)).await);
    assert_eq!(later.since, Some(now(1)));
}
