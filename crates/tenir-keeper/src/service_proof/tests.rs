// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use serde_json::json;

use super::*;
use crate::request_proof::TERMINATION_BYTES_MAX;
use tenir_record::service::{ROUNDS_MAX, SCENARIOS_MAX};

fn scenario(pattern: Option<&str>) -> PlanScenario {
    serde_json::from_value(json!({
        "name": "pay", "method": "POST", "path": "/pay", "status": 200, "pattern": pattern,
    }))
    .unwrap()
}

fn answer(status: u16, body: &str, took_ms: u64) -> Came {
    Came::Answer {
        status,
        body: body.to_owned(),
        more: false,
        took_ms,
    }
}

/// The scenario `name` with these rounds, each failure one of `kind`.
fn rounds(name: &str, letters: &str, kind: Kind) -> ScenarioSeen {
    let mut seen = ScenarioSeen {
        name: name.to_owned(),
        ..ScenarioSeen::default()
    };
    for letter in letters.chars() {
        seen.add(
            None,
            match letter {
                'p' => Ended::Passed,
                'f' => Ended::Failed(kind, "POST `/pay` failed".to_owned()),
                _ => Ended::TellsNothing("its time was over".to_owned()),
            },
        );
    }
    seen
}

fn seen(must_pass: u32, scenarios: Vec<ScenarioSeen>) -> Seen {
    Seen {
        rounds: 5,
        must_pass,
        scenarios,
        ..Seen::default()
    }
}

#[test]
fn an_answer_passes_with_its_status_its_body_and_its_time() {
    let paid = scenario(Some("^paid$"));
    let kind = |came: &Came| match judge(&paid, 300, came, Waited::default()) {
        Ended::Failed(kind, _) => Some(kind),
        Ended::Passed => None,
        Ended::TellsNothing(why) => panic!("{why}"),
    };
    assert_eq!(kind(&answer(200, "thanks\npaid", 300)), None);
    assert_eq!(kind(&answer(200, "paid", 301)), Some(Kind::Late));
    assert_eq!(kind(&answer(200, "declined", 1)), Some(Kind::Body));
    // What is wrong with the answer is said before how long it took.
    assert_eq!(kind(&answer(503, "paid", 900)), Some(Kind::Status));
    assert_eq!(kind(&Came::Unfinished { status: 200 }), Some(Kind::Late));
    assert_eq!(kind(&Came::Unfinished { status: 503 }), Some(Kind::Status));
    assert_eq!(kind(&Came::BrokenOff { status: 200 }), Some(Kind::Body));
    let not_http = Came::NotHttp("invalid HTTP version parsed".to_owned());
    assert_eq!(kind(&not_http), Some(Kind::Body));
    assert_eq!(kind(&Came::Nothing), Some(Kind::Silent));
    assert_eq!(kind(&Came::HungUp), Some(Kind::Silent));
    assert_eq!(kind(&Came::Refused), Some(Kind::Refused));
    // What is Tenir's own fault fails nobody.
    let unread = scenario(Some("("));
    for (scenario, came) in [
        (&unread, answer(200, "paid", 1)),
        (&paid, Came::NotSent("no such header".to_owned())),
    ] {
        assert!(matches!(
            judge(scenario, 300, &came, Waited::default()),
            Ended::TellsNothing(_)
        ));
    }
}

/// A stall of the check's own node is not the service's.
#[test]
fn what_the_check_itself_may_have_missed_tells_nothing() {
    let one = scenario(None);
    let ended = |came: &Came, ms, held_ms| judge(&one, 300, came, Waited { ms, held_ms });
    let late = answer(200, "", 412);
    assert!(matches!(
        ended(&late, 412, 111),
        Ended::Failed(Kind::Late, _)
    ));
    assert_eq!(
        ended(&late, 412, 112),
        Ended::TellsNothing(
            "the check itself was held up for 112ms while it waited for POST `/pay`".to_owned()
        )
    );
    for came in [Came::Nothing, Came::Unfinished { status: 200 }] {
        assert!(matches!(ended(&came, 800, 499), Ended::Failed(..)));
        assert!(matches!(ended(&came, 800, 500), Ended::TellsNothing(_)));
    }
    // What has nothing to do with time fails all the same, and what is in
    // time passes.
    for came in [answer(503, "", 412), Came::HungUp, Came::Refused] {
        assert!(matches!(ended(&came, 412, 400), Ended::Failed(..)));
    }
    assert_eq!(ended(&answer(200, "", 300), 300, 250), Ended::Passed);
    // A time that is not the service's is no longest answer of it.
    let mut seen = ScenarioSeen::default();
    seen.add(Some(&late), ended(&late, 412, 112));
    assert_eq!((seen.rounds.as_str(), seen.longest_ms), ("n", None));
}

/// Where a body was cut, what needs its end does not match.
#[test]
fn a_cut_body_matches_only_before_its_end() {
    let passes = |pattern: &str, body: &str, more: bool| {
        let came = Came::Answer {
            status: 200,
            body: body.to_owned(),
            more,
            took_ms: 1,
        };
        judge(&scenario(Some(pattern)), 300, &came, Waited::default()) == Ended::Passed
    };
    for (pattern, cut) in [
        // The body went on as `total: 100`.
        ("total: 1$", false),
        (r"total: 1\b", false),
        (r"total: 1\z", false),
        ("total: 1", false),
        ("total:", true),
        ("total.*", true),
        ("^first$", true),
        ("(?s)first.*", true),
    ] {
        assert!(passes(pattern, "first\ntotal: 1", false), "{pattern}");
        assert_eq!(passes(pattern, "first\ntotal: 1", true), cut, "{pattern}");
    }
}

#[test]
fn a_late_answer_is_said_with_a_time_only_when_it_was_measured() {
    let one = scenario(None);
    let why = |came| match judge(&one, 300, &came, Waited::default()) {
        Ended::Failed(_, why) => why,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        why(answer(200, "", 412)),
        "POST `/pay` took 412ms to answer, over 300ms"
    );
    assert_eq!(
        why(Came::Unfinished { status: 200 }),
        "POST `/pay` took over 300ms for its whole answer"
    );
}

#[test]
fn a_scenario_keeps_its_longest_answer_and_the_first_failure_of_each_kind() {
    let one = scenario(None);
    let mut pay = ScenarioSeen {
        name: "pay".to_owned(),
        ..ScenarioSeen::default()
    };
    for came in [
        answer(200, "", 120),
        answer(503, "", 80),
        answer(502, "", 90),
        Came::Nothing,
    ] {
        pay.add(Some(&came), judge(&one, 300, &came, Waited::default()));
    }
    assert_eq!((pay.rounds.as_str(), pay.longest_ms), ("pfff", Some(120)));
    let kinds: Vec<(Kind, u32)> = pay.why.iter().map(|w| (w.kind, w.round)).collect();
    assert_eq!(kinds, [(Kind::Status, 2), (Kind::Silent, 4)]);
    assert!(pay.why[0].why.contains("503"));
    let line = line_within(&seen(4, vec![pay.clone()]));
    assert_eq!(
        line,
        r#"tenir-service-proof: {"rounds":5,"mustPass":4,"scenarios":[{"name":"pay","rounds":"pfff","longestMs":120,"why":[{"kind":"status","round":2,"why":"POST `/pay` answered 503, and the scenario wants 200"},{"kind":"silent","round":4,"why":"POST `/pay` got no answer, and waited over 300ms"}]}]}"#
    );
    assert_eq!(read(&line).unwrap(), seen(4, vec![pay]));
}

#[test]
fn the_line_fits_and_every_letter_stays() {
    let long = |name: String, letters: &str| {
        let mut one = rounds(&name, letters, Kind::Status);
        for kind in [Kind::Body, Kind::Late, Kind::Silent, Kind::Refused] {
            one.why.push(Why {
                kind,
                round: 9,
                why: String::new(),
            });
        }
        one.why
            .iter_mut()
            .for_each(|w| w.why = "\u{e9}\"".repeat(200));
        one
    };
    let letters = "pf".repeat(10);
    for many in [1, 3, 6, 12, 30] {
        let all = (0..many).map(|n| long(format!("scenario-{n}"), &letters));
        let line = line_within(&seen(18, all.collect()));
        assert!(line.len() <= TERMINATION_BYTES_MAX, "{}", line.len());
        let back = read(&line).unwrap();
        assert_eq!((back.scenarios.len(), back.unsaid), (many, 0));
        assert!(back.scenarios.iter().all(|s| s.rounds == letters));
        assert_eq!(back.cut, many > 1, "{many}");
        assert!(matches!(verdict(&back), Verdict::Unmet(_)));
    }
}

/// The most that a service may have, with the longest names, all of it lost.
#[test]
fn nothing_is_left_out_of_a_service_s_line() {
    let letters = "pf".repeat(ROUNDS_MAX as usize / 2);
    let all = (0..SCENARIOS_MAX).map(|n| {
        let mut one = rounds(&format!("{n:0>63}"), &letters, Kind::Refused);
        one.longest_ms = Some(300_500);
        one.untold = Some("x".repeat(300));
        one
    });
    let back = read(&line_within(&seen(18, all.collect()))).unwrap();
    assert_eq!((back.scenarios.len(), back.unsaid), (SCENARIOS_MAX, 0));
    for one in &back.scenarios {
        assert_eq!((one.rounds.as_str(), one.why.len()), (letters.as_str(), 1));
    }
}

/// Should there be more all the same, what failed goes last.
#[test]
fn a_line_that_is_too_long_leaves_out_what_passed_first() {
    let many = |name: &str, letter: &str, count: usize| {
        (0..count)
            .map(|n| rounds(&format!("{name}-{n}"), &letter.repeat(20), Kind::Late))
            .collect::<Vec<_>>()
    };
    let left = |all: Vec<ScenarioSeen>| {
        let count = all.len();
        let line = line_within(&seen(18, all));
        assert!(line.len() <= TERMINATION_BYTES_MAX);
        let back = read(&line).unwrap();
        assert_eq!(back.scenarios.len() + back.unsaid as usize, count);
        let of = |start: &str| {
            let all = back.scenarios.iter();
            all.filter(|s| s.name.starts_with(start)).count()
        };
        (of("passed"), of("open"), of("failed"))
    };
    let all = |passed, open| {
        [
            many("failed", "f", 5),
            many("open", "n", open),
            many("passed", "p", passed),
        ]
        .concat()
    };
    let (passed, open, failed) = left(all(150, 5));
    assert!(passed > 0 && passed < 150);
    assert_eq!((open, failed), (5, 5));
    let (passed, open, failed) = left(all(5, 150));
    assert!(open > 0 && open < 150);
    assert_eq!((passed, failed), (0, 5));
}

#[test]
fn a_verdict_counts_the_rounds_and_says_the_first_failure() {
    let of = |letters| verdict(&seen(4, vec![rounds("pay", letters, Kind::Late)]));
    assert_eq!(of("ppfpp"), Verdict::Kept);
    assert_eq!(
        of("pff"),
        Verdict::Unmet(
            "pay: 1 of 3 rounds passed, 4 needed (round 2: POST `/pay` failed)".to_owned()
        )
    );
    assert_eq!(
        of("pppnn"),
        Verdict::TellsNothing(
            "pay: 3 of 5 rounds passed, 4 needed, and 2 told nothing (its time was over)"
                .to_owned()
        )
    );
    // One that failed decides, whatever another left open.
    let both = seen(
        4,
        vec![
            rounds("browse", "nnnnn", Kind::Late),
            rounds("pay", "ff", Kind::Late),
        ],
    );
    assert!(matches!(verdict(&both), Verdict::Unmet(why) if why.starts_with("pay: ")));
    assert!(matches!(
        verdict(&seen(4, vec![])),
        Verdict::TellsNothing(_)
    ));
}

fn job(status: serde_json::Value) -> Job {
    serde_json::from_value(json!({ "metadata": { "name": "checkout-check-1" }, "status": status }))
        .unwrap()
}

#[test]
fn a_finished_job_is_read_with_its_message_or_without() {
    let running = job(json!({ "active": 1 }));
    let succeeded = job(json!({ "succeeded": 1 }));
    let failed = job(json!({ "failed": 1, "conditions": [{
        "type": "Failed", "status": "True", "reason": "DeadlineExceeded",
        "message": "Job was active longer than specified deadline",
    }]}));
    let good = seen(4, vec![rounds("pay", "ppfpp", Kind::Late)]);
    let bad = seen(4, vec![rounds("pay", "ff", Kind::Late)]);
    let could_not = Seen {
        error: Some("the address checkout was not found".to_owned()),
        ..seen(0, vec![])
    };
    let read = |job: &Job, seen: &Seen| read_job(job, Some(&line_within(seen)));

    assert_eq!(read_job(&running, None), JobSaid::NotYet);
    assert_eq!(read(&succeeded, &good), JobSaid::Passed(Some(good.clone())));
    // Its pod is gone, or what it left cannot be read: it passed all the same.
    assert_eq!(read_job(&succeeded, None), JobSaid::Passed(None));
    assert_eq!(read_job(&succeeded, Some("noise")), JobSaid::Passed(None));

    assert_eq!(read(&failed, &bad), JobSaid::Failed(bad.clone()));
    let nothing = JobSaid::Nothing(
        "the check ended without a result, and Kubernetes says DeadlineExceeded: Job was active longer than specified deadline"
            .to_owned(),
    );
    assert_eq!(read_job(&failed, None), nothing);
    assert_eq!(read_job(&failed, Some("tenir-service-proof: {")), nothing);
    // It said that all passed, and ended badly after it.
    assert_eq!(read(&failed, &good), nothing);
    assert_eq!(
        read(&failed, &could_not),
        JobSaid::Nothing("the address checkout was not found".to_owned())
    );
}
