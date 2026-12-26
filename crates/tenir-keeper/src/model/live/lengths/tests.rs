// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use tenir_record::model::PlacedModel;

use super::super::prometheus::{Sample, Series};
use super::super::queries::UP;
use super::super::tests::{MINUTE, model};
use super::*;

/// The end of the day in these tests: a midnight.
const END: i64 = 1_800_057_600_000;
const START: i64 = END - DAY;
/// Where the server of a version that takes 8,192 tokens has its edges.
const TOKENS: [u32; 12] = [1, 2, 5, 10, 20, 50, 100, 200, 500, 1_000, 2_000, 5_000];
const LONGEST: u32 = 8_192;
/// The router's edges go by the powers of two.
const BYTES: [u32; 11] = [
    64, 128, 256, 512, 1_024, 2_048, 4_096, 8_192, 16_384, 32_768, 65_536,
];

/// How many of `lengths` are within each edge.
fn up_to(edges: &[u32], lengths: &[u32]) -> BTreeMap<String, u64> {
    let within = |edge: u32| lengths.iter().filter(|l| **l <= edge).count() as u64;
    let edges = edges
        .iter()
        .map(|edge| (format!("{edge}.0"), within(*edge)));
    let all = ("+Inf".to_owned(), lengths.len() as u64);
    edges.chain([all]).collect()
}

fn histogram(lengths: &[u32]) -> Histogram {
    let sum = lengths.iter().map(|l| u64::from(*l)).sum();
    Histogram::of(&up_to(&TOKENS, lengths), sum, LONGEST.into()).unwrap()
}

/// What a length can be always has the one that it is, whatever they are.
#[test]
fn the_bounds_hold_every_length() {
    let mut dice = 88_172_645_463_325_252_u64;
    let mut roll = |most: u64| {
        dice ^= dice << 13;
        dice ^= dice >> 7;
        dice ^= dice << 17;
        dice % most
    };
    for _ in 0..500 {
        let (few, most) = (1 + roll(300), 1 + roll(u64::from(LONGEST)));
        let mut lengths: Vec<u32> = (0..few)
            .map(|_| u32::try_from(1 + roll(most)).unwrap())
            .collect();
        let counted = histogram(&lengths);
        lengths.sort_unstable();
        for percent in [1, 50, 99] {
            let nth = (lengths.len() * percent).div_ceil(100);
            let is = f64::from(lengths[nth - 1]);
            let of = counted.at(percent as u64);
            let near = 1e-6;
            assert!(
                of.least <= is + near && is <= of.most + near,
                "{percent}: {is} in {of:?}, of {lengths:?}"
            );
        }
    }
}

/// The sum narrows what the edges leave open.
#[test]
fn the_sum_narrows_a_step() {
    let counted = histogram(&[2_300; 200]);
    let half = counted.at(50);
    assert!(half.least >= 2_001.0 && half.most < 2_602.0, "{half:?}");
    let at_the_edge = histogram(&[5_000; 200]).at(50);
    assert_eq!((at_the_edge.least, at_the_edge.most), (5_000.0, 5_000.0));
    // No call is longer than the version takes.
    let beyond = histogram(&[8_000; 200]).at(99);
    assert_eq!(beyond.most, f64::from(LONGEST));
}

type Of<'a> = (&'a [(&'a str, &'a str)], &'a dyn Fn(i64) -> u64);

/// The page of a pod that was read each ten minutes `from` one time to another.
fn page(pod: &str, (from, to): (i64, i64), all: &[Of<'_>]) -> Vec<Series> {
    let series = |labels: &[(&str, &str)], level: &dyn Fn(i64) -> u64| Series {
        labels: [("pod", pod), ("version", "support-assistant-16079bba")]
            .iter()
            .chain(labels)
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        samples: (from..=to)
            .step_by(usize::try_from(10 * MINUTE).unwrap())
            .map(|at| Sample {
                at,
                value: float(level(at)),
            })
            .collect(),
    };
    let up = series(&[("__name__", UP)], &|_| 1);
    let all = all.iter().map(|(labels, level)| series(labels, level));
    std::iter::once(up).chain(all).collect()
}

/// A server that had answered `before` by the time the day began, each one of
/// the lengths of `sent` with an answer of 300 tokens, and then those `times`
/// over until `to`.
fn server(pod: &str, (from, to): (i64, i64), before: u64, sent: &[u32], times: u64) -> Vec<Series> {
    let done = move |at: i64| if at >= to { before + times } else { before };
    let sum: u64 = sent.iter().map(|l| u64::from(*l)).sum();
    let mut series = Vec::new();
    let mut add = |labels: &[(&str, &str)], each: u64| {
        series.extend(page(pod, (from, to), &[(labels, &|at| each * done(at))]).pop());
    };
    for (name, lengths) in [
        (queries::PROMPTS, sent.to_vec()),
        (queries::LENGTHS, vec![300; sent.len()]),
    ] {
        for (le, each) in up_to(&TOKENS, &lengths) {
            add(&[("__name__", name), ("le", &le)], each);
        }
    }
    add(&[("__name__", queries::PROMPTS_SUM)], sum);
    add(
        &[("__name__", queries::LENGTHS_SUM)],
        300 * sent.len() as u64,
    );
    series.extend(page(pod, (from, to), &[]));
    series
}

/// A router that got `sent` calls of so many bytes in the class of `priority`.
fn router(sent: &[(i32, u32, u64)]) -> Vec<Series> {
    let mut series = page("router", (START, END), &[]);
    for (priority, bytes, calls) in sent {
        let priority = priority.to_string();
        let done = |all: u64| move |at: i64| if at >= END { all } else { 0 };
        for (le, each) in up_to(&BYTES, &[*bytes]) {
            let labels = [("priority", priority.as_str()), ("le", le.as_str())];
            let of_it = done(each * calls);
            series.extend(page("router", (START, END), &[(&labels, &of_it)]).pop());
        }
        let labels = [("priority", priority.as_str())];
        let of_it = done(u64::from(*bytes) * calls);
        series.extend(page("router", (START, END), &[(&labels, &of_it)]).pop());
    }
    series
}

fn asked(classes: usize) -> Asked {
    let mut model: PlacedModel = model();
    model.classes.truncate(classes);
    Asked::of(&model, |_| None).unwrap()
}

#[test]
fn a_model_with_one_class_has_all_from_its_server() {
    let sent = [1_000, 2_000, 2_000, 5_000];
    let servers = server("a", (START, END), 7, &sent, 100);
    let day = count(&asked(1), LONGEST, servers, Vec::new(), END).unwrap();
    assert!(!day.estimated);
    let (class, prompts) = &day.prompts[0];
    let prompts = prompts.unwrap();
    // Those before the day are of another one.
    assert_eq!((class.as_str(), prompts.calls), ("chat", 400));
    assert!(prompts.half.least <= 2_000.0 && 2_000.0 <= prompts.half.most);
    let answers = day.answers.unwrap();
    assert!(answers.half.least <= 300.0 && 300.0 <= answers.half.most);
}

/// One call is enough, of any class, and none is longer than the version takes.
#[test]
fn the_longest_call_is_within_the_last_steps() {
    let of = |classes, sent: &[u32]| {
        let servers = server("a", (START, END), 7, sent, 1);
        let day = count(&asked(classes), LONGEST, servers, Vec::new(), END).unwrap();
        day.longest.map(|of| (of.least, of.most))
    };
    let mut sent = vec![900; 400];
    assert_eq!(of(1, &sent), Some((501.0, 1_500.0)));
    sent.push(4_000);
    assert_eq!(of(1, &sent), Some((2_001.0, 5_500.0)));
    assert_eq!(of(3, &sent), Some((2_001.0, 5_500.0)));
    sent.push(7_800);
    assert_eq!(of(1, &sent), Some((5_001.0, f64::from(LONGEST))));
}

/// What a process counted goes on from nothing in the next one, and a pod that
/// is gone counted too.
#[test]
fn a_server_that_started_again_loses_no_day() {
    let noon = START + DAY / 2;
    let mut servers = server("a", (START, noon), 0, &[2_000], 150);
    let after = server("a", (noon + 10 * MINUTE, END), 0, &[2_000], 100);
    for (series, more) in servers.iter_mut().zip(after) {
        assert_eq!(series.labels, more.labels);
        series.samples.extend(more.samples);
    }
    servers.extend(server("b", (START, noon), 40, &[2_000], 30));
    let day = count(&asked(1), LONGEST, servers, Vec::new(), END).unwrap();
    assert_eq!(day.prompts[0].1.unwrap().calls, 150 + 100 + 30);
}

/// Of three classes each has its own prompts, by the bytes of its calls.
#[test]
fn a_class_among_several_is_an_estimate() {
    // 100 calls with 8,000 bytes and 300 with 2,000, at four bytes a token.
    let servers = server("a", (START, END), 0, &[2_000, 500, 500, 500], 100);
    let routers = router(&[(100, 8_000, 100), (90, 2_000, 300)]);
    let day = count(&asked(3), LONGEST, servers.clone(), routers, END).unwrap();
    assert!(day.estimated);
    assert_eq!(day.answers, None);
    let of = |class: usize| day.prompts[class].1;
    let (chat, documents) = (of(0).unwrap(), of(1).unwrap());
    assert_eq!((chat.calls, documents.calls), (100, 300));
    assert!(chat.half.least <= 2_000.0 && 2_000.0 <= chat.half.most);
    assert!(documents.half.least <= 500.0 && 500.0 <= documents.half.most);
    assert!(documents.half.most < chat.half.least);
    assert_eq!((day.prompts[2].0.as_str(), of(2)), ("batch", None));

    // The two did not count the same calls, so a byte is no token of theirs.
    let routers = router(&[(100, 8_000, 100), (90, 2_000, 800)]);
    let day = count(&asked(3), LONGEST, servers, routers, END).unwrap();
    assert!(day.prompts.iter().all(|(_, of)| of.is_none()));
}

#[test]
fn a_day_without_numbers_tells_nothing() {
    for classes in [1, 3] {
        let day = count(&asked(classes), LONGEST, Vec::new(), Vec::new(), END).unwrap();
        assert!(day.prompts.iter().all(|(_, of)| of.is_none()));
        assert_eq!(day.longest, None);
        // It is read, and has no call.
        let quiet = server("a", (START, END), 70, &[2_000], 0);
        let day = count(&asked(classes), LONGEST, quiet, router(&[]), END).unwrap();
        assert!(day.prompts.iter().all(|(_, of)| of.is_none()));
    }
}
