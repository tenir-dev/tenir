// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use tenir_record::traffic::Tokens;
use tenir_record::values::Timestamp;

use super::super::live::Between;
use super::super::live::lengths::Lengths;
use super::*;

const MOST: u32 = 32_768;

fn exactly(n: f64) -> Between<f64> {
    Between { least: n, most: n }
}

fn sent(calls: u64, shortest: f64, half: f64, longest: f64) -> Lengths {
    Lengths {
        calls,
        shortest: exactly(shortest),
        half: exactly(half),
        longest: exactly(longest),
    }
}

/// So many calls whose prompts all have `n` tokens.
fn all(calls: u64, n: f64) -> Lengths {
    sent(calls, n, n, n)
}

/// The day that ended so many days before 2026-12-26.
fn day(ago: i64, prompts: &[(&str, Lengths)]) -> Day {
    let at = |ago: i64| {
        let to: jiff::Timestamp = "2026-12-26T00:00:00Z".parse().unwrap();
        Timestamp::from_jiff(to - jiff::SignedDuration::from_hours(24 * ago))
    };
    let prompts = prompts.iter();
    let prompts: Vec<_> = prompts
        .map(|(class, sent)| (Name::new(*class).unwrap(), Some(*sent)))
        .collect();
    let one = prompts.len() == 1;
    Day {
        from: at(ago + 1),
        to: at(ago),
        estimated: !one,
        answers: one.then(|| all(400, 310.0)),
        cached: one.then_some(1_450.0),
        prompts,
    }
}

fn traffic(classes: &str) -> Traffic {
    traffic_of(&workload(classes)).expect("a file")
}

fn workload(classes: &str) -> String {
    format!(
        "kind: Workload\nversion: v1alpha1\ntype: model\nteam: growth\nmodel:\n  source: hf://a/b:9c925d64d72725edaf899c6cb9c377fd0709d9c5\n  name: answers\nserve:\n  callers: [\"pod:helpdesk/web\"]\n{classes}allocation: {{ gpus: {{ nvidia-h100-80gb: 1 }} }}\n"
    )
}

/// The classes of a file, each with the fields of its shape.
fn classes(of: &[(&str, &str)]) -> String {
    let of = of.iter().map(|(class, shape)| {
        format!("  {class}:\n    shape: {{ {shape} }}\n    slo: {{ ttft: 1s, tpot: 50ms, goodput: 99% }}\n")
    });
    format!("traffic:\n{}", of.collect::<String>())
}

fn chat(shape: &str) -> Traffic {
    traffic(&classes(&[("chat", shape)]))
}

fn shape(fields: &str) -> Shape {
    let traffic = chat(fields);
    traffic.get("chat").unwrap().shape.clone()
}

fn says(fields: &str) -> (f64, f64) {
    let says = told::Says::of(&shape(fields));
    (says.half, says.longest)
}

/// A shape is what a proof sends by it.
#[test]
fn a_shape_says_how_long_the_prompts_are() {
    assert_eq!(says("prompt: 2000, output: 300"), (2_000.0, 2_000.0));
    assert_eq!(says("prompt: 1000-3000, output: 300"), (2_000.0, 2_980.0));
    // Each turn adds an answer and what the first has of its own.
    let talk = "prompt: 2000, sharedPrefix: 1500, output: 300, turns: 9, gap: 60s";
    assert_eq!(says(talk), (2_000.0 + 4.0 * 800.0, 2_000.0 + 8.0 * 800.0));
    let talk = "prompt: 2000, output: 299, turns: 2, gap: 60s";
    assert_eq!(says(talk), (2_000.0, 2_300.0));
}

/// Both days are off by 30% or more, the same way, over 100 calls or more.
#[test]
fn the_edges_of_the_margin() {
    let file = shape("prompt: 2000, output: 300");
    let class = Name::new("chat").unwrap();
    let is = |last: Lengths, before: Lengths| {
        is(
            &class,
            &file,
            &[day(0, &[("chat", last)]), day(1, &[("chat", before)])],
        )
    };
    let off = |n| matches!(is(all(100, n), all(100, n)), Is::Off(_));
    assert!(off(2_600.0) && off(1_400.0));
    assert!(!off(2_599.0) && !off(1_401.0));
    assert_eq!(is(all(100, 2_599.0), all(100, 1_401.0)), Is::AsTheFile);
    // The longest alone.
    let long = sent(100, 1_900.0, 2_000.0, 2_600.0);
    assert_eq!(is(long, long), Is::Off(long));
    // One call less, on either day.
    let enough = all(100, 9_000.0);
    let few = all(99, 9_000.0);
    assert_eq!(is(few, enough), Is::Unclear);
    assert_eq!(is(enough, few), Is::Unclear);
    // One odd day, and two that are off in ways of their own.
    assert_eq!(is(enough, all(100, 2_000.0)), Is::Unclear);
    assert_eq!(is(enough, all(100, 900.0)), Is::Unclear);
    // What the edges of the histogram alone make is no difference.
    let mut wide = enough;
    wide.half.least = 2_001.0;
    wide.longest.least = 2_001.0;
    assert_eq!(is(wide, wide), Is::AsTheFile);
    // One day is not two.
    let one = [day(0, &[("chat", enough)])];
    assert_eq!(told::is(&class, &file, &one), Is::Unclear);
}

fn next(fields: &str, sent: &Lengths, beside: Beside) -> Option<String> {
    let next = proposed(&shape(fields), sent, beside, MOST)?;
    let shared = next.shared_prefix;
    let shared = shared.map_or_else(String::new, |n| format!(", sharedPrefix: {n}"));
    Some(format!(
        "prompt: {}{shared}, output: {}",
        next.prompt, next.output
    ))
}

/// A number stays one, a range stays one, and both are as a person writes them.
#[test]
fn what_is_proposed_keeps_the_form() {
    let none = Beside::default();
    let of = |fields: &str, sent: Lengths| next(fields, &sent, none).unwrap();
    let number = "prompt: 2000, output: 300";
    assert_eq!(of(number, all(200, 9_137.0)), "prompt: 9100, output: 300");
    assert_eq!(of(number, all(200, 87.0)), "prompt: 87, output: 300");
    // A number is the length of the half.
    let long = sent(200, 100.0, 4_000.0, 30_000.0);
    assert_eq!(of(number, long), "prompt: 4000, output: 300");
    let range = "prompt: 1000-3000, output: 300";
    let even = sent(200, 5_080.0, 9_000.0, 12_920.0);
    assert_eq!(of(range, even), "prompt: 5000-13000, output: 300");
    // Most are short and some are long, which no range says: its middle holds.
    let long = sent(200, 500.0, 4_000.0, 30_000.0);
    assert_eq!(of(range, long), "prompt: 430-7600, output: 300");
    // They are all alike.
    assert_eq!(
        of(range, all(200, 5_000.0)),
        "prompt: 4500-5500, output: 300"
    );
}

/// Beside the prompts, only what the numbers tell and what has to fit moves.
#[test]
fn what_is_proposed_of_the_rest() {
    let both = |answer, cached| Beside {
        answer: Some(answer),
        cached: Some(cached),
    };
    let fields = "prompt: 2000, sharedPrefix: 1500, output: 300";
    let sent = all(200, 9_000.0);
    let of = |beside| next(fields, &sent, beside).unwrap();
    let as_it_is = "prompt: 9000, sharedPrefix: 1500, output: 300";
    assert_eq!(of(Beside::default()), as_it_is);
    assert_eq!(of(both(389.0, 1_949.0)), as_it_is);
    let moved = "prompt: 9000, sharedPrefix: 7000, output: 450";
    assert_eq!(of(both(447.0, 7_020.0)), moved);
    // A cache that had nothing is no start of no length.
    assert_eq!(of(both(300.0, 0.0)), as_it_is);
    // A shorter prompt has a shorter start.
    let short = next(fields, &all(200, 800.0), Beside::default());
    assert_eq!(
        short.unwrap(),
        "prompt: 800, sharedPrefix: 600, output: 300"
    );
}

/// The first prompt of a conversation is the one whose turns are as long as
/// those that came.
#[test]
fn a_conversation_is_proposed_by_its_turns() {
    let fields = "prompt: 2000, sharedPrefix: 1500, output: 300, turns: 9, gap: 60s";
    let sent = sent(200, 3_000.0, 13_200.0, 25_000.0);
    let proposed = proposed(&shape(fields), &sent, Beside::default(), MOST).unwrap();
    assert_eq!(proposed.prompt, Tokens::Exactly(3_600));
    let says = told::Says::of(&proposed);
    assert!((says.half - 13_200.0).abs() < 400.0, "{says:?}");
    assert_eq!(proposed.conversation, shape(fields).conversation);
    // Shorter than the start that they share: with these turns that cannot be.
    assert_eq!(next(fields, &all(200, 900.0), Beside::default()), None);
}

/// The model that serves goes on being what its team accepted.
#[test]
fn no_call_is_proposed_that_the_version_does_not_take() {
    let of = |fields: &str, sent: Lengths| {
        proposed(&shape(fields), &sent, Beside::default(), MOST).unwrap()
    };
    let long = of("prompt: 2000, output: 300", all(200, 32_700.0));
    assert_eq!(long.prompt, Tokens::Exactly(32_000));
    let long = of(
        "prompt: 2000-3000, output: 300",
        sent(200, 20_000.0, 26_000.0, 32_700.0),
    );
    assert_eq!(long.prompt, Tokens::Between(20_000, 32_000));
    assert!(long.longest_call() <= u128::from(MOST));
}

/// What a team accepts asks for nothing more, whatever the lengths are.
#[test]
fn what_was_accepted_is_not_asked_about_again() {
    let fields = [
        "prompt: 2000, sharedPrefix: 1500, output: 300",
        "prompt: 1000-3000, output: 300",
        "prompt: 2000, sharedPrefix: 1500, output: 300, turns: 9, gap: 60s",
    ];
    let lengths = [
        all(200, 12_345.0),
        all(200, 700.0),
        sent(200, 100.0, 4_000.0, 30_000.0),
        sent(200, 8_000.0, 9_000.0, 9_100.0),
    ];
    for fields in fields {
        for sent in &lengths {
            let days = [day(0, &[("chat", *sent)]), day(1, &[("chat", *sent)])];
            let Turn::Proposes(next) = turn(&chat(fields), None, &days, MOST) else {
                continue;
            };
            let class = &next[0].0;
            let text = workload(&classes(&[("chat", fields)]));
            let now = shape(fields);
            let accepted = file::with_shapes(&text, &[(class, &now, &next[0].1)]).unwrap();
            let accepted = traffic_of(&accepted).unwrap();
            assert_eq!(
                turn(&accepted, None, &days, MOST),
                Turn::Nothing,
                "{fields}, {sent:?}"
            );
        }
    }
}

/// Which way an open one goes.
#[test]
fn an_open_one_follows_the_numbers() {
    let days = |n: f64| {
        [
            day(0, &[("chat", all(200, n))]),
            day(1, &[("chat", all(200, n))]),
        ]
    };
    let (main, open) = (
        chat("prompt: 2000, output: 300"),
        chat("prompt: 9000, output: 300"),
    );
    let turn = |days: &[Day]| turn(&main, Some(&open), days, MOST);
    assert_eq!(turn(&days(9_900.0)), Turn::Nothing);
    assert!(matches!(turn(&days(12_000.0)), Turn::Proposes(_)));
    assert!(matches!(turn(&days(5_000.0)), Turn::Proposes(_)));
    assert_eq!(turn(&days(2_100.0)), Turn::Closes);
    // One day is back, few came, or nothing is known.
    let mixed = [
        day(0, &[("chat", all(200, 2_000.0))]),
        day(1, &[("chat", all(200, 9_000.0))]),
    ];
    assert_eq!(turn(&mixed), Turn::Nothing);
    let few = [
        day(0, &[("chat", all(9, 2_000.0))]),
        day(1, &[("chat", all(200, 2_000.0))]),
    ];
    assert_eq!(turn(&few), Turn::Nothing);
    assert_eq!(turn(&[]), Turn::Nothing);
}

/// The file changes in its numbers alone, however its team wrote it.
#[test]
fn a_file_keeps_all_that_its_team_wrote() {
    let flow = classes(&[
        ("chat", "prompt: 2000, sharedPrefix: 1500, output: 300"),
        ("batch", "prompt: 2000, output: 300"),
    ]);
    let block = "traffic:   # prompt: 2000 was a guess\n  batch:\n    shape:\n      output: 300\n      prompt: \"2000\"   # like chat\n    sheddable: true\n  chat:\n    slo: { ttft: 1s, tpot: 50ms, goodput: 99% }\n    shape:\n      sharedPrefix: 1500\n      # prompt: 2000\n      prompt:   2000 # tokens\n      output: 300\n";
    let one_line = "traffic: { batch: { shape: { prompt: 2000, output: 300 }, sheddable: true }, chat: { shape: { \"prompt\": 2000, sharedPrefix: 1500, output: 300 }, slo: { ttft: 1s, tpot: 50ms, goodput: 99% } } }\n";
    let class = Name::new("chat").unwrap();
    let now = shape("prompt: 2000, sharedPrefix: 1500, output: 300");
    let next = shape("prompt: 900, sharedPrefix: 680, output: 300");
    let with = |classes: &str| file::with_shapes(&workload(classes), &[(&class, &now, &next)]);
    let written = |classes: &str, at: [usize; 2]| {
        let mut out = classes.to_owned();
        // From the back, so that the first place stays where it is.
        let mut places = [("2000", "900", at[0]), ("1500", "680", at[1])]
            .map(|(was, to, nth)| (classes.match_indices(was).nth(nth).unwrap().0, was, to));
        places.sort_by_key(|(at, ..)| std::cmp::Reverse(*at));
        for (at, was, to) in places {
            out.replace_range(at..at + was.len(), to);
        }
        workload(&out)
    };
    assert_eq!(with(&flow), Some(written(&flow, [0, 0])));
    assert_eq!(with(block), Some(written(block, [3, 0])));
    assert_eq!(with(one_line), Some(written(one_line, [1, 0])));
    let crlf = workload(&flow).replace('\n', "\r\n");
    let edited = file::with_shapes(&crlf, &[(&class, &now, &next)]).unwrap();
    assert_eq!(edited, written(&flow, [0, 0]).replace('\n', "\r\n"));
}

/// The pull request of a model with one class, as its team reads it.
#[test]
fn the_text_for_one_class() {
    let main = chat("prompt: 2000, sharedPrefix: 1500, output: 200");
    let sent = sent(4_812, 700.0, 8_930.0, 21_400.0);
    let days = [
        day(0, &[("chat", sent)]),
        day(1, &[("chat", all(5_003, 9_200.0))]),
    ];
    insta::assert_snapshot!(text(&main, &days));
}

/// The same with three classes, two of which are off: one is a conversation,
/// the other a range.
#[test]
fn the_text_for_one_class_among_several() {
    let main = traffic(&classes(&[
        (
            "chat",
            "prompt: 2000, sharedPrefix: 1500, output: 300, turns: 9, gap: 60s",
        ),
        (
            "documents",
            "prompt: 4000-20000, sharedPrefix: 3000, output: 300",
        ),
        ("search", "prompt: 500, output: 20"),
    ]));
    let of = |calls| {
        [
            ("chat", sent(calls, 3_000.0, 13_200.0, 25_000.0)),
            ("documents", sent(130, 1_500.0, 2_600.0, 9_000.0)),
            ("search", all(9_000, 510.0)),
        ]
    };
    let days = [day(0, &of(4_812)), day(1, &of(5_003))];
    insta::assert_snapshot!(text(&main, &days));
}

/// The title, the text, the sentence that closes it, and the card's line.
fn text(main: &Traffic, days: &[Day]) -> String {
    let Turn::Proposes(next) = turn(main, None, days, MOST) else {
        panic!("it proposes something")
    };
    let workload = WorkloadRef::parse("growth/answers").unwrap();
    let path = path_of(&workload);
    let next: Vec<(&Name, &Shape, &Shape)> = next
        .iter()
        .map(|(class, next)| (class, shape_of(main, class).unwrap(), next))
        .collect();
    let model = Serves {
        workload: workload.clone(),
        traffic: main,
        most: MOST,
        days: days.to_vec(),
        may_ask: true,
    };
    let off = off(&model);
    let card = words::card(&off, &days[0]);
    format!(
        "{}\n\n{}\n\n# When it is over\n{CLOSED_BY_TENIR}: {}\n\n# The card\n{}: {}",
        words::title(&workload),
        words::body(&workload, &path, &off, &next, days),
        words::back(days),
        card.label,
        card.value
    )
}
