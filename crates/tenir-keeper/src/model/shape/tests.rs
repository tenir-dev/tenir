// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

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

/// So many calls of which only that is known, as the steps of a histogram give
/// it.
fn known(calls: u64, half: (f64, f64), longest: (f64, f64)) -> Lengths {
    let of = |(least, most)| Between { least, most };
    Lengths {
        calls,
        shortest: of((1.0, half.1)),
        half: of(half),
        longest: of(longest),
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
    // Answers have between 311 and 500 tokens.
    let longest = prompts
        .iter()
        .filter_map(|(_, sent)| Some(sent.as_ref()?.longest));
    let longest = longest.reduce(|one, other| Between {
        least: one.least.max(other.least),
        most: one.most.max(other.most),
    });
    let longest = longest.map(|of| Between {
        most: of.most + 500.0,
        ..of
    });
    Day {
        from: at(ago + 1),
        to: at(ago),
        estimated: !one,
        answers: one.then(|| known(400, (311.0, 500.0), (311.0, 500.0))),
        longest,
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

/// The same on both days.
fn days(of: &[(&str, Lengths)]) -> [Day; 2] {
    [day(0, of), day(1, of)]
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
    let class = Name::new("chat").unwrap();
    let of = |fields: &str, last: Lengths, before: Lengths| {
        let days = [day(0, &[("chat", last)]), day(1, &[("chat", before)])];
        is(&class, &shape(fields), &days)
    };
    let number = "prompt: 2000, output: 300";
    let off = |n| matches!(of(number, all(100, n), all(100, n)), Is::Off(_));
    assert!(off(2_600.0) && off(1_400.0));
    assert!(!off(2_599.0) && !off(1_401.0));
    let near = of(number, all(100, 2_599.0), all(100, 1_401.0));
    assert_eq!(near, Is::AsTheFile);
    // One call less, on either day.
    let (enough, few) = (all(100, 9_000.0), all(99, 9_000.0));
    assert_eq!(of(number, few, enough), Is::Unclear);
    assert_eq!(of(number, enough, few), Is::Unclear);
    // One odd day, and two that are off in ways of their own.
    assert_eq!(of(number, enough, all(100, 2_000.0)), Is::Unclear);
    assert_eq!(of(number, enough, all(100, 900.0)), Is::Unclear);
    // One day is not two.
    let one = [day(0, &[("chat", enough)])];
    assert_eq!(is(&class, &shape(number), &one), Is::Unclear);

    // A number says no more than the half, and a range its ends.
    let long = sent(100, 1_900.0, 2_000.0, 30_000.0);
    assert_eq!(of(number, long, long), Is::AsTheFile);
    let range = "prompt: 1000-3000, output: 300";
    assert!(matches!(of(range, long, long), Is::Off(_)));
    let low = sent(100, 1_000.0, 1_100.0, 3_000.0);
    assert_eq!(of(range, low, low), Is::AsTheFile);
}

/// A file that the bounds hold is right, however wide they are, whatever the
/// long prompts are.
#[test]
fn a_file_that_may_be_right_stays() {
    let wide = known(4_000, (2_001.0, 5_000.0), (10_001.0, 20_000.0));
    let turn = |fields: &str, days: &[Day]| turn(&chat(fields), None, &[], days, MOST);
    let days = days(&[("chat", wide)]);
    for prompt in [2_400, 2_001, 5_000, 1_600, 7_000] {
        let fields = format!("prompt: {prompt}, output: 300");
        assert_eq!(turn(&fields, &days), Turn::Nothing, "{prompt}");
    }
    // Two classes that send the same, at 4.5 and at 2 bytes a token: each of
    // them seems 38% off, and an estimate cannot tell that.
    let main = traffic(&classes(&[
        ("chat", "prompt: 2000, output: 300"),
        ("code", "prompt: 2000, output: 300"),
    ]));
    let seem = [("chat", all(200, 2_769.0)), ("code", all(200, 1_231.0))];
    let seem = [day(0, &seem), day(1, &seem)];
    assert_eq!(super::turn(&main, None, &[], &seem, MOST), Turn::Nothing);
}

fn next(fields: &str, sent: Lengths, answers: Option<Lengths>) -> Option<String> {
    let next = proposed(&shape(fields), &sent, answers.as_ref(), 30, MOST)?;
    let shared = next.shared_prefix;
    let shared = shared.map_or_else(String::new, |n| format!(", sharedPrefix: {n}"));
    Some(format!(
        "prompt: {}{shared}, output: {}",
        next.prompt, next.output
    ))
}

/// A number stays one and a range stays one. Each takes the bound that is nearer
/// to the file, as a person writes it, and what is not wrong stays.
#[test]
fn what_is_proposed_is_known() {
    let of = |fields, sent| next(fields, sent, None);
    let is = |fields, sent, to: &str| assert_eq!(of(fields, sent).as_deref(), Some(to));
    let number = "prompt: 2000, output: 300";
    let up = known(200, (8_170.0, 10_000.0), (9_000.0, 10_000.0));
    is(number, up, "prompt: 8100, output: 300");
    let down = known(200, (5_001.0, 9_960.0), (9_000.0, 9_960.0));
    is(
        "prompt: 20000, output: 300",
        down,
        "prompt: 10000, output: 300",
    );

    let range = "prompt: 1000-3000, output: 300";
    let up = known(200, (4_000.0, 6_000.0), (20_001.0, 30_000.0));
    is(range, up, "prompt: 1000-20000, output: 300");
    is(
        range,
        sent(200, 5_080.0, 9_000.0, 12_920.0),
        "prompt: 5000-12000, output: 300",
    );
    // They are all alike, which no range says.
    is(range, all(200, 5_000.0), "prompt: 1000-5000, output: 300");
    assert_eq!(of("prompt: 4000-9000, output: 300", all(200, 900.0)), None);
}

/// Beside the prompt, an answer moves by the same rule, and a shared start only
/// where it has to.
#[test]
fn what_is_proposed_of_the_rest() {
    let fields = "prompt: 2000, sharedPrefix: 1500, output: 300";
    let long = all(200, 9_000.0);
    let answers = |least, most| Some(known(200, (least, most), (least, most)));
    let of = |answers| next(fields, long, answers).unwrap();
    let same = "prompt: 9000, sharedPrefix: 1500, output: 300";
    assert_eq!(of(None), same);
    assert_eq!(of(answers(201.0, 500.0)), same);
    assert_eq!(of(answers(389.0, 5_000.0)), same);
    let moved = "prompt: 9000, sharedPrefix: 1500, output: 510";
    assert_eq!(of(answers(511.0, 5_000.0)), moved);
    // A shorter prompt has a shorter start.
    let short = next(fields, all(200, 800.0), None);
    let short = short.unwrap();
    assert_eq!(short, "prompt: 800, sharedPrefix: 600, output: 300");
    // Of a conversation nobody knows whether its turns are what is wrong, and
    // answers alone are no reason to ask.
    let talk = "prompt: 2000, sharedPrefix: 1500, output: 300, turns: 9, gap: 60s";
    assert_eq!(next(talk, all(200, 20_000.0), None), None);
    assert_eq!(next(fields, all(200, 2_000.0), answers(900.0, 900.0)), None);
}

/// A proposal makes the longest call of a file shorter only where nobody sent a
/// longer one, and longer only as far as the version that serves takes it.
#[test]
fn no_call_gets_too_long_by_a_proposal() {
    // A team wrote its longest prompt, and half of them are far shorter.
    let main = chat("prompt: 8000, output: 300");
    let sent = known(200, (1_001.0, 2_000.0), (5_001.0, 10_000.0));
    let of_it = days(&[("chat", sent)]);
    assert_eq!(turn(&main, None, &[], &of_it, MOST), Turn::Nothing);
    // The card says it.
    let model = model(&main, &of_it);
    let card = words::card(&off(&model), &of_it[0]).unwrap();
    assert!(card.value.contains("1,000 to 2,000"), "{}", card.value);
    // One class has long calls, and the long ones of the file are another's. A
    // few of them are enough.
    let main = traffic(&classes(&[
        ("chat", "prompt: 2000, output: 300"),
        ("documents", "prompt: 4000-20000, output: 900"),
    ]));
    let documents = known(130, (960.0, 1_930.0), (3_850.0, 7_700.0));
    for (longest, is_asked) in [(15_400.0, false), (7_700.0, true)] {
        let chat = known(9, (1_001.0, 2_000.0), (3_850.0, longest));
        let of_it = days(&[("chat", chat), ("documents", documents)]);
        let turn = turn(&main, None, &[], &of_it, MOST);
        assert_eq!(turn != Turn::Nothing, is_asked, "{turn:?}");
    }
    // Three of 400 prompts are long, or a few of the answers.
    let few = known(400, (4_001.0, 4_800.0), (4_001.0, 4_800.0));
    for (file, longest, is_asked) in [
        ("prompt: 20000, output: 300", 20_500.0, false),
        ("prompt: 8000, output: 2000", 7_000.0, false),
        ("prompt: 8000, output: 2000", 5_300.0, true),
    ] {
        let mut of_it = days(&[("chat", few)]);
        of_it[1].longest = Some(exactly(longest));
        of_it[0].longest = Some(exactly(5_000.0));
        let turn = |days: &[Day]| turn(&chat(file), None, &[], days, MOST);
        assert_eq!(turn(&of_it) != Turn::Nothing, is_asked, "{file}");
        of_it[1].longest = None;
        assert_eq!(turn(&of_it), Turn::Nothing);
    }
    // A longer call than now is none that the next version refuses instead.
    let sent = known(200, (2_700.0, 5_000.0), (20_001.0, 30_000.0));
    let up = next("prompt: 2000, output: 300", sent, None).unwrap();
    assert_eq!(up, "prompt: 2700, output: 300");
    // The version that serves does not take these.
    let sent = all(200, 32_700.0);
    assert_eq!(next("prompt: 2000, output: 900", sent, None), None);
}

/// What a team accepts asks for nothing more, whatever the lengths are.
#[test]
fn what_was_accepted_is_not_asked_about_again() {
    let fields = [
        "prompt: 2000, sharedPrefix: 1500, output: 900",
        "prompt: 1000-3000, output: 900",
        "prompt: 20000-30000, output: 900",
    ];
    let lengths = [
        all(200, 12_345.0),
        all(200, 700.0),
        sent(200, 100.0, 4_000.0, 30_000.0),
        sent(200, 8_000.0, 9_000.0, 9_100.0),
        known(200, (2_700.0, 5_000.0), (20_001.0, 30_000.0)),
        known(200, (501.0, 1_000.0), (501.0, 1_000.0)),
    ];
    let mut asked = 0;
    for fields in fields {
        for sent in &lengths {
            let days = days(&[("chat", *sent)]);
            let main = chat(fields);
            let Turn::Proposes(next) = turn(&main, None, &[], &days, MOST) else {
                continue;
            };
            asked += 1;
            let class = &next[0].0;
            let text = workload(&classes(&[("chat", fields)]));
            let now = shape(fields);
            let accepted = file::with_shapes(&text, &[(class, &now, &next[0].1)]).unwrap();
            let accepted = traffic_of(&accepted).unwrap();
            let again = turn(&accepted, None, &[], &days, MOST);
            assert_eq!(again, Turn::Nothing, "{fields}, {sent:?}");
        }
    }
    assert!(asked >= 9, "{asked}");
}

/// Which way an open one goes.
#[test]
fn an_open_one_follows_the_numbers() {
    let class = Name::new("chat").unwrap();
    let to = |n: u32| (class.clone(), shape(&format!("prompt: {n}, output: 300")));
    let main = chat("prompt: 2000, output: 300");
    let open = [to(9_000)];
    let turn = |days: &[Day], declined: &[_]| turn(&main, Some(&open), declined, days, MOST);
    let of = |n: f64| days(&[("chat", all(200, n))]);
    assert_eq!(turn(&of(9_900.0), &[]), Turn::Nothing);
    assert!(matches!(turn(&of(12_000.0), &[]), Turn::Proposes(_)));
    assert!(matches!(turn(&of(5_000.0), &[]), Turn::Proposes(_)));
    assert_eq!(turn(&of(2_100.0), &[]), Turn::Closes);
    // They come back to what was declined before.
    assert_eq!(turn(&of(12_000.0), &[to(11_000)]), Turn::Closes);
    // One day is back, few came, or nothing is known.
    let mixed = [
        day(0, &[("chat", all(200, 2_000.0))]),
        day(1, &[("chat", all(200, 9_000.0))]),
    ];
    assert_eq!(turn(&mixed, &[]), Turn::Nothing);
    let few = [
        day(0, &[("chat", all(9, 2_000.0))]),
        day(1, &[("chat", all(200, 2_000.0))]),
    ];
    assert_eq!(turn(&few, &[]), Turn::Nothing);
    assert_eq!(turn(&[], &[]), Turn::Nothing);
}

/// What was declined of one class is not asked for beside another.
#[test]
fn a_class_that_was_declined_stays_out() {
    let main = traffic(&classes(&[
        ("chat", "prompt: 2000, output: 300"),
        ("code", "prompt: 2000, output: 300"),
    ]));
    let days = days(&[("chat", all(200, 9_000.0)), ("code", all(200, 5_000.0))]);
    let to = |class: &str, n: u32| {
        let shape = shape(&format!("prompt: {n}, output: 300"));
        (Name::new(class).unwrap(), shape)
    };
    let (chat, code) = (to("chat", 9_000), to("code", 5_000));
    let turn = |declined: &[_]| turn(&main, None, declined, &days, MOST);
    assert_eq!(turn(&[]), Turn::Proposes(vec![chat.clone(), code.clone()]));
    // Near enough to be the same one.
    assert_eq!(
        turn(&[to("chat", 8_000)]),
        Turn::Proposes(vec![code.clone()])
    );
    assert_eq!(turn(&[to("chat", 8_000), code.clone()]), Turn::Nothing);
    // It moved as far again as an estimate has to.
    let moved = Turn::Proposes(vec![chat, code]);
    assert_eq!(turn(&[to("chat", 5_000)]), moved);
    // The team wrote its own number, on the other side of what is sent, and no
    // call moved.
    let main = self::chat("prompt: 20000, output: 900");
    let sent = known(200, (2_700.0, 5_000.0), (2_700.0, 5_000.0));
    let same = self::days(&[("chat", sent)]);
    let turn = |declined: &[_]| super::turn(&main, None, declined, &same, MOST);
    assert!(matches!(turn(&[]), Turn::Proposes(_)));
    assert_eq!(turn(&[to("chat", 2_700)]), Turn::Nothing);
    let main = traffic(&classes(&[
        ("chat", "prompt: 2000, output: 300"),
        ("code", "prompt: 2000, output: 300"),
    ]));
    // Beside an open one it changes nothing.
    let open = [to("code", 5_000)];
    let turn = super::turn(&main, Some(&open), &[to("chat", 9_000)], &days, MOST);
    assert_eq!(turn, Turn::Nothing);
}

/// A pull request that is closed since the team wrote one shape itself is no
/// answer about the other one.
#[test]
fn an_edit_is_an_answer_about_its_class_alone() {
    let class = |name: &str| Name::new(name).unwrap();
    let (chat, code) = (class("chat"), class("code"));
    let edited = words::edited(&class("growth"), &[&chat]);
    assert!(!words::leaves_open(&edited, &chat));
    assert!(words::leaves_open(&edited, &code));
    let back = words::back(&days(&[("chat", all(200, 2_000.0))]));
    assert!(!words::leaves_open(&back, &code));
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
    let last = known(4_812, (8_170.0, 10_000.0), (10_001.0, 20_000.0));
    let before = known(5_003, (8_640.0, 10_000.0), (10_001.0, 20_000.0));
    let days = [day(0, &[("chat", last)]), day(1, &[("chat", before)])];
    insta::assert_snapshot!(text(&main, &days));
}

/// The same with three classes, two of which change.
#[test]
fn the_text_for_one_class_among_several() {
    let main = traffic(&classes(&[
        ("chat", "prompt: 2000, output: 300"),
        (
            "documents",
            "prompt: 4000-20000, sharedPrefix: 3000, output: 900",
        ),
        ("search", "prompt: 500, output: 20"),
    ]));
    let of = |calls| {
        [
            ("chat", known(calls, (3_810.0, 7_700.0), (3_850.0, 7_700.0))),
            (
                "documents",
                known(130, (960.0, 1_930.0), (3_850.0, 7_700.0)),
            ),
            ("search", all(9_000, 510.0)),
        ]
    };
    let days = [day(0, &of(4_812)), day(1, &of(5_003))];
    insta::assert_snapshot!(text(&main, &days));
}

/// Where the version cuts the numbers, the text says so.
#[test]
fn calls_that_are_refused_are_named() {
    let main = chat("prompt: 2000, output: 200");
    let most = f64::from(MOST);
    let days = days(&[("chat", known(200, (9_000.0, 10_000.0), (20_001.0, most)))]);
    let text = text(&main, &days);
    assert!(
        text.contains("Calls over 32,768 tokens are refused"),
        "{text}"
    );
}

fn model<'a>(traffic: &'a Traffic, days: &[Day]) -> Serves<'a> {
    Serves {
        workload: WorkloadRef::parse("growth/answers").unwrap(),
        traffic,
        most: MOST,
        days: days.to_vec(),
        may_ask: true,
        is_as_asked: true,
    }
}

/// The title, the text, the sentence that closes it, and the card's line.
fn text(main: &Traffic, days: &[Day]) -> String {
    let Turn::Proposes(next) = turn(main, None, &[], days, MOST) else {
        panic!("it proposes something")
    };
    let model = model(main, days);
    let path = path_of(&model.workload);
    let card = words::card(&off(&model), &days[0]).unwrap();
    assert!(card.value.split(' ').count() < 25, "{}", card.value);
    let changes = off(&model).into_iter().filter_map(|off| {
        let next = find(&next, off.class)?;
        Some(Change { off, next })
    });
    let changes: Vec<Change<'_>> = changes.collect();
    let answers = answers(days);
    let answers = answers.as_ref();
    let body = words::body(&model.workload, &path, main, &changes, days, answers, MOST);
    format!(
        "{}\n\n{body}\n\n# When it is over\n{CLOSED_BY_TENIR}: {}\n\n# The card\n{}: {}",
        words::title(&model.workload),
        words::back(days),
        card.label,
        card.value
    )
}
