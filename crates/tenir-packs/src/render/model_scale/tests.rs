// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the questions to Prometheus answer, on series that are made up here:
//! copies that come, go, fall silent and are never heard. The reader below knows
//! the part of Prometheus' language that they use, and stops at any other.

use std::collections::BTreeMap;

use super::*;

const OF: &str = "{namespace=\"tenir-models-growth\",version=\"answers-1\"}";
const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;
/// The time that each question is asked for.
const NOW: i64 = 48 * HOUR;
/// How long the last sample of a series stands for it.
const STANDS: i64 = 5 * MINUTE;

type Labels = BTreeMap<String, String>;

struct Series {
    labels: Labels,
    /// When and what. Not a number is what ends a series that is gone.
    samples: Vec<(i64, f64)>,
}

#[derive(Debug, Clone)]
enum Value {
    Number(f64),
    Each(Vec<(Labels, f64)>),
    Over(Vec<(Labels, Vec<f64>)>),
}

/// Reads a question from left to right and answers it for the time `at`.
struct Asks<'a> {
    all: &'a [Series],
    rest: &'a str,
    at: i64,
}

fn seconds(text: &str) -> i64 {
    let (number, unit) = text.split_at(text.len() - 1);
    let of = match unit {
        "s" => 1,
        "m" => MINUTE,
        "h" => HOUR,
        "d" => 24 * HOUR,
        other => panic!("a time in {other}"),
    };
    number.parse::<i64>().unwrap() * of
}

fn unnamed(mut labels: Labels) -> Labels {
    labels.remove("__name__");
    labels
}

impl<'a> Asks<'a> {
    fn eats(&mut self, word: &str) -> bool {
        let rest = self.rest.trim_start();
        let is = rest.starts_with(word);
        if is {
            self.rest = &rest[word.len()..];
        }
        is
    }

    fn until(&mut self, end: char) -> &'a str {
        let (text, rest) = self.rest.split_once(end).unwrap();
        self.rest = rest;
        text
    }

    /// The operators from the one that binds least.
    fn all(&mut self) -> Value {
        let mut left = self.both();
        while self.eats("or ") {
            let (Value::Each(mut a), Value::Each(b)) = (left, self.both()) else {
                panic!("`or` between numbers");
            };
            for (labels, value) in b {
                if !a
                    .iter()
                    .any(|(l, _)| unnamed(l.clone()) == unnamed(labels.clone()))
                {
                    a.push((labels, value));
                }
            }
            left = Value::Each(a);
        }
        left
    }

    fn both(&mut self) -> Value {
        let mut left = self.compared();
        while self.eats("and ") {
            let on = self.eats("on (").then(|| self.until(')').to_owned());
            let (Value::Each(mut a), Value::Each(b)) = (left, self.compared()) else {
                panic!("`and` between numbers");
            };
            let of = |labels: &Labels| match &on {
                Some(on) => labels.get(on).cloned().into_iter().collect::<Vec<_>>(),
                None => unnamed(labels.clone()).into_values().collect(),
            };
            a.retain(|(l, _)| b.iter().any(|(other, _)| of(l) == of(other)));
            left = Value::Each(a);
        }
        left
    }

    fn compared(&mut self) -> Value {
        let left = self.sum();
        if !self.eats("==") {
            return left;
        }
        let (Value::Each(mut each), Value::Number(is)) = (left, self.sum()) else {
            panic!("`==` that is no filter");
        };
        each.retain(|(_, value)| *value == is);
        Value::Each(each)
    }

    fn sum(&mut self) -> Value {
        let mut left = self.product();
        while self.eats("+") {
            let right = self.product();
            left = joined(left, right, |a, b| a + b);
        }
        left
    }

    fn product(&mut self) -> Value {
        let mut left = self.one();
        while self.eats("*") {
            let right = self.one();
            left = joined(left, right, |a, b| a * b);
        }
        left
    }

    fn one(&mut self) -> Value {
        for (name, does) in [
            ("sum(", (|all| all.iter().sum()) as fn(&[f64]) -> f64),
            ("count(", |all| all.len() as f64),
        ] {
            if self.eats(name) {
                let Value::Each(each) = self.all() else {
                    panic!("{name} of no series");
                };
                assert!(self.eats(")"), "{}", self.rest);
                let values: Vec<f64> = each.into_iter().map(|(_, value)| value).collect();
                let is = (!values.is_empty()).then(|| (Labels::new(), does(&values)));
                return Value::Each(is.into_iter().collect());
            }
        }
        for (name, does) in [
            (
                "avg_over_time(",
                (|all| all.iter().sum::<f64>() / all.len() as f64) as fn(&[f64]) -> f64,
            ),
            ("max_over_time(", |all| {
                all.iter().copied().fold(f64::MIN, f64::max)
            }),
            ("count_over_time(", |all| all.len() as f64),
        ] {
            if self.eats(name) {
                let Value::Over(over) = self.one() else {
                    panic!("{name} of no time");
                };
                assert!(self.eats(")"), "{}", self.rest);
                let each = over.into_iter().map(|(l, all)| (unnamed(l), does(&all)));
                return Value::Each(each.collect());
            }
        }
        if self.eats("vector(") {
            let number = self.until(')').parse().unwrap();
            return Value::Each(vec![(Labels::new(), number)]);
        }
        if self.eats("(") {
            return self.in_brackets();
        }
        let rest = self.rest.trim_start();
        let digits = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if digits > 0 {
            self.rest = &rest[digits..];
            return Value::Number(rest[..digits].parse().unwrap());
        }
        self.series()
    }

    fn in_brackets(&mut self) -> Value {
        let begins = self.rest;
        let now = self.all();
        assert!(self.eats(")"), "{}", self.rest);
        if !self.rest.starts_with('[') {
            return now;
        }
        self.eats("[");
        let (over, step) = self.until(']').split_once(':').unwrap();
        let (over, step) = (seconds(over), seconds(step));
        let mut found: BTreeMap<Labels, Vec<f64>> = BTreeMap::new();
        let mut at = (self.at - over).div_euclid(step) * step + step;
        while at <= self.at {
            let mut then = Asks {
                rest: begins,
                at,
                ..*self
            };
            let Value::Each(each) = then.all() else {
                panic!("numbers over a time");
            };
            for (labels, value) in each {
                found.entry(labels).or_default().push(value);
            }
            at += step;
        }
        Value::Over(found.into_iter().collect())
    }

    fn series(&mut self) -> Value {
        let name = self.until('{').trim();
        let wanted = self.until('}');
        let is = |series: &&Series| {
            let of = |label: &str| series.labels.get(label).map_or("", String::as_str);
            of("__name__") == name
                && wanted.split(',').all(|one| match one.split_once("!~") {
                    Some((label, "\".+-router-.+\"")) => !of(label).contains("-router-"),
                    Some(other) => panic!("the pattern {other:?}"),
                    None => {
                        let (label, value) = one.split_once('=').unwrap();
                        of(label) == value.trim_matches('"')
                    }
                })
        };
        let all = self.all.iter().filter(is);
        if self.eats("[") {
            let since = self.at - seconds(self.until(']'));
            let over = all.map(|series| {
                let samples = series.samples.iter();
                let within = samples.filter(|(at, _)| since < *at && *at <= self.at);
                let values = within.map(|(_, value)| *value).filter(|v| !v.is_nan());
                (series.labels.clone(), values.collect::<Vec<_>>())
            });
            return Value::Over(over.filter(|(_, all)| !all.is_empty()).collect());
        }
        let last = all.filter_map(|series| {
            let mut samples = series.samples.iter().rev();
            let (at, value) = samples.find(|(at, _)| *at <= self.at)?;
            let stands = self.at - at < STANDS && !value.is_nan();
            stands.then(|| (series.labels.clone(), *value))
        });
        Value::Each(last.collect())
    }
}

fn joined(a: Value, b: Value, does: fn(f64, f64) -> f64) -> Value {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => Value::Number(does(a, b)),
        (Value::Number(a), Value::Each(b)) => Value::Each(
            b.into_iter()
                .map(|(l, b)| (unnamed(l), does(a, b)))
                .collect(),
        ),
        (Value::Each(a), Value::Number(b)) => Value::Each(
            a.into_iter()
                .map(|(l, a)| (unnamed(l), does(a, b)))
                .collect(),
        ),
        (Value::Each(a), Value::Each(b)) => {
            let pairs = a.into_iter().filter_map(|(labels, a)| {
                let labels = unnamed(labels);
                let (_, b) = b
                    .iter()
                    .find(|(other, _)| unnamed(other.clone()) == labels)?;
                Some((labels, does(a, *b)))
            });
            Value::Each(pairs.collect())
        }
        other => panic!("{other:?}"),
    }
}

fn answers(all: &[Series], question: &str) -> Vec<(Labels, f64)> {
    let mut asks = Asks {
        all,
        rest: question,
        at: NOW,
    };
    let Value::Each(each) = asks.all() else {
        panic!("no series: {question}");
    };
    assert_eq!(asks.rest, "", "{question}");
    each
}

/// The one number that a question adds up to.
fn number(all: &[Series], question: &str) -> Option<f64> {
    let each = answers(all, question);
    assert!(each.len() <= 1, "{each:?}");
    each.first().map(|(_, value)| *value)
}

fn series(name: &str, pod: &str, value: impl Fn(i64) -> f64) -> Series {
    let labels = [
        ("__name__", name),
        ("namespace", "tenir-models-growth"),
        ("version", "answers-1"),
        ("pod", pod),
    ];
    let labels = labels.map(|(label, value)| (label.to_owned(), value.to_owned()));
    let times = (0..=NOW).step_by(15);
    Series {
        labels: labels.into_iter().collect(),
        samples: times.map(|at| (at, value(at))).collect(),
    }
}

/// A copy with so many calls, which Prometheus reaches no more since `silent`
/// and whose pod is gone since `gone`.
fn copy(pod: &str, (works_on, waits): (f64, f64), silent: i64, gone: i64) -> Vec<Series> {
    let says = move |value: f64| move |at| if at < silent { value } else { f64::NAN };
    vec![
        series("vllm:num_requests_running", pod, says(works_on)),
        series("vllm:num_requests_waiting", pod, says(waits)),
        series("up", pod, move |at| match at {
            _ if at >= gone => f64::NAN,
            _ if at >= silent => 0.0,
            _ => 1.0,
        }),
    ]
}

const NEVER: i64 = i64::MAX;

/// Two copies that answer, with 10 calls in all, and this one.
fn beside_two(third: Vec<Series>) -> Vec<Series> {
    let mut all = copy("answers-1-kserve-a", (4.0, 1.0), NEVER, NEVER);
    all.extend(copy("answers-1-kserve-b", (5.0, 0.0), NEVER, NEVER));
    all.extend(third);
    all
}

#[test]
fn every_call_that_a_copy_has_counts_and_a_silent_copy_is_full() {
    let counts = |third| number(&beside_two(third), &query(OF, 20));
    let third = |silent, gone| copy("answers-1-kserve-c", (6.0, 2.0), silent, gone);
    assert_eq!(counts(third(NEVER, NEVER)), Some(18.0));
    assert_eq!(counts(third(NOW - MINUTE, NEVER)), Some(30.0));
    assert_eq!(counts(third(NOW - 23 * HOUR, NEVER)), Some(30.0));
    // The limit: after a day nothing tells it from a pod that never served.
    assert_eq!(counts(third(NOW - 25 * HOUR, NEVER)), Some(10.0));
    // One that has gone counts no more.
    let gone = third(NOW - 2 * MINUTE, NOW - MINUTE);
    assert_eq!(counts(gone), Some(10.0));
    // The router of the version is no copy of it.
    let router = series("up", "answers-1-router-x", |_| 0.0);
    assert_eq!(counts(vec![router]), Some(10.0));
}

/// No number is no answer, and never that nobody calls.
#[test]
fn without_a_number_of_the_servers_there_is_no_answer() {
    let silent = |pod: &str| copy(pod, (4.0, 1.0), NOW - 10 * MINUTE, NEVER);
    let mut all = silent("answers-1-kserve-a");
    all.extend(silent("answers-1-kserve-b"));
    for question in [query(OF, 20), calls_lately(OF, 20)] {
        assert_eq!(number(&all, &question), None);
        assert_eq!(number(&[], &question), None);
        let mut half = copy("answers-1-kserve-a", (4.0, 1.0), NEVER, NEVER);
        half.retain(|s| s.labels["__name__"] != "vllm:num_requests_waiting");
        assert_eq!(number(&half, &question), None);
    }
}

/// A proof takes the average over its stage, and nothing from before it.
#[test]
fn a_proof_takes_the_average_of_a_stage() {
    let by = |at: i64| match at {
        at if at <= NOW - 10 * MINUTE => 90.0,
        at if at % 30 == 0 => 2.0,
        _ => 6.0,
    };
    let all = [
        series("vllm:num_requests_running", "answers-1-kserve-a", by),
        series("vllm:num_requests_waiting", "answers-1-kserve-a", |_| 1.0),
    ];
    assert_eq!(number(&all, &calls_over(OF, 600)), Some(5.0));
}

/// The callers move by the most calls of the last ten minutes, and not by those
/// of a quiet moment.
#[test]
fn the_calls_of_late_are_the_most_of_ten_minutes() {
    let by = |peak: i64| {
        move |at: i64| {
            let during = NOW - peak * MINUTE <= at && at < NOW - (peak - 1) * MINUTE;
            if during { 30.0 } else { 3.0 }
        }
    };
    let lately = |peak| {
        let all = [
            series("vllm:num_requests_running", "answers-1-kserve-a", by(peak)),
            series("vllm:num_requests_waiting", "answers-1-kserve-a", |_| 1.0),
        ];
        number(&all, &calls_lately(OF, 20))
    };
    assert_eq!(lately(8), Some(31.0));
    assert_eq!(lately(15), Some(4.0));
}

#[test]
fn a_copy_that_is_not_read_for_minutes_is_named() {
    let named = |silent, gone| {
        let mut all = beside_two(copy("answers-1-kserve-c", (6.0, 2.0), silent, gone));
        all.push(series("up", "answers-1-router-x", |_| 0.0));
        let each = answers(&all, &unread(OF)).into_iter();
        each.map(|(labels, _)| labels["pod"].clone())
            .collect::<Vec<_>>()
    };
    assert!(named(NEVER, NEVER).is_empty());
    assert!(named(NOW - 2 * MINUTE, NEVER).is_empty());
    assert_eq!(named(NOW - 6 * MINUTE, NEVER), ["answers-1-kserve-c"]);
    assert_eq!(named(NOW - 30 * HOUR, NEVER), ["answers-1-kserve-c"]);
    assert!(named(NOW - 6 * MINUTE, NOW - MINUTE).is_empty());
}
