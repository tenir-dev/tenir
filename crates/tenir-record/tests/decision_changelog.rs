// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

mod common;

use tenir_record::changelog::{Approval, CheckRecord, CheckResult, Outcome, Step, StepResult};
use tenir_record::decision::{Answer, Withdrawn};
use tenir_record::values::{Login, Timestamp};
use tenir_record::{ChangeClass, ChangelogEntry, Decision, Name};

/// A named edit of a record, keyed by the field it touches.
type Edit<T> = (&'static str, Box<dyn Fn(&mut T)>);

fn at(text: &str) -> Timestamp {
    Timestamp::parse(text).unwrap()
}

fn load<T: serde::de::DeserializeOwned + tenir_record::Validate>(dir: &str, file: &str) -> T {
    common::assert_all_load::<T>(dir)
        .into_iter()
        .find(|(path, _)| path.ends_with(file))
        .map(|(_, value)| value)
        .unwrap()
}

#[test]
fn decisions_load_and_fail_as_expected() {
    common::assert_all_load::<Decision>("decisions/valid");
    common::assert_all_fail_as_expected::<Decision>("decisions/invalid");
}

#[test]
fn changelog_entries_load_and_fail_as_expected() {
    common::assert_all_load::<ChangelogEntry>("changelog/valid");
    common::assert_all_fail_as_expected::<ChangelogEntry>("changelog/invalid");
}

#[test]
fn a_decision_may_only_be_answered() {
    let open: Decision = load("decisions/valid", "open.yaml");
    assert!(open.is_open());

    let mut answered = open.clone();
    answered.answer = Some(Answer {
        option: Name::new("raise-allocation").unwrap(),
        by: Login::parse("alice").unwrap(),
        at: at("2026-11-20T08:00:00Z"),
    });
    assert_eq!(open.check_edit(&answered), vec![], "answering is allowed");

    let forbidden: Vec<Edit<Decision>> = vec![
        ("question", Box::new(|d| d.question.push_str(" Really?"))),
        (
            "options",
            Box::new(|d| d.options.pop().map(|_| ()).unwrap()),
        ),
        ("owner", Box::new(|d| d.owner = tenir_record::Crew::Ops)),
        (
            "fallback",
            Box::new(|d| d.fallback = "Nothing runs.".into()),
        ),
        ("cause", Box::new(|d| d.cause = "other".into())),
        (
            "openedAt",
            Box::new(|d| d.opened_at = at("2026-11-21T00:00:00Z")),
        ),
    ];
    for (field, edit) in forbidden {
        let mut after = answered.clone();
        edit(&mut after);
        let errors = open.check_edit(&after);
        assert!(
            errors.iter().any(|e| e.field == field),
            "editing {field} must be refused: {errors:?}"
        );
    }

    let mut changed = answered.clone();
    changed.answer.as_mut().unwrap().option = Name::new("keep-limit").unwrap();
    assert_eq!(
        answered.check_edit(&changed)[0].field,
        "answer",
        "an answer is final"
    );
    let mut withdrawn = answered.clone();
    withdrawn.answer = None;
    assert_eq!(
        answered.check_edit(&withdrawn)[0].field,
        "answer",
        "an answer stays"
    );
}

#[test]
fn an_open_decision_may_be_withdrawn_once_and_then_not_answered() {
    let open: Decision = load("decisions/valid", "open.yaml");
    let mut withdrawn = open.clone();
    withdrawn.withdrawn = Some(Withdrawn {
        at: at("2026-11-20T09:40:00Z"),
        why: "The run release-notes-29420640 was not refused a host.".into(),
    });
    assert_eq!(
        open.check_edit(&withdrawn),
        vec![],
        "withdrawing is allowed"
    );
    assert!(open.withdraws(&withdrawn));
    assert!(!withdrawn.is_open());

    let answer = Answer {
        option: Name::new("raise-allocation").unwrap(),
        by: Login::parse("alice").unwrap(),
        at: at("2026-11-20T10:00:00Z"),
    };
    let mut answered_after = withdrawn.clone();
    answered_after.answer = Some(answer.clone());
    let mut reworded = withdrawn.clone();
    reworded.withdrawn.as_mut().unwrap().why = "Something else.".into();
    let mut taken_back = withdrawn.clone();
    taken_back.withdrawn = None;
    for (after, field, what) in [
        (
            &answered_after,
            "answer",
            "a withdrawn decision is not answered",
        ),
        (&reworded, "withdrawn", "a withdrawal does not change"),
        (&taken_back, "withdrawn", "a withdrawal is not taken back"),
    ] {
        let errors = withdrawn.check_edit(after);
        assert!(
            errors.iter().any(|e| e.field == field),
            "{what}: {errors:?}"
        );
        assert!(!withdrawn.withdraws(after), "{what}");
    }

    let mut answered = open.clone();
    answered.answer = Some(answer.clone());
    let mut both = answered.clone();
    both.withdrawn = withdrawn.withdrawn.clone();
    for (before, what) in [
        (&answered, "an answered decision is not withdrawn"),
        (&open, "an answer and a withdrawal are not written together"),
    ] {
        let errors = before.check_edit(&both);
        assert!(
            errors.iter().any(|e| e.field == "withdrawn"),
            "{what}: {errors:?}"
        );
        assert!(!before.withdraws(&both), "{what}");
    }
}

#[test]
fn a_changelog_entry_only_grows() {
    let before: ChangelogEntry = load("changelog/valid", "in-progress.yaml");

    let mut grown = before.clone();
    let step = &mut grown.steps[1];
    step.revision = Some("4d5e6f70".into());
    step.finished_at = Some(at("2026-11-20T07:09:00Z"));
    step.result = Some(StepResult::Passed);
    step.checks.push(CheckRecord {
        name: "control-plane-ready".into(),
        result: CheckResult::Passed,
        at: at("2026-11-20T07:08:59Z"),
        evidence: "9 of 9 deployments ready".into(),
    });
    grown.steps.push(Step {
        id: Name::new("worker-pool").unwrap(),
        summary: "The worker pool".into(),
        change: Some("acme/record#14".into()),
        revision: None,
        started_at: at("2026-11-20T07:09:01Z"),
        finished_at: None,
        result: None,
        checks: vec![],
    });
    grown.approvals.push(Approval {
        by: Login::parse("avery").unwrap(),
        at: at("2026-11-20T07:09:30Z"),
        change: Some("acme/record#14".into()),
    });
    assert_eq!(
        before.check_edit(&grown),
        vec![],
        "adding steps, checks, results and approvals is allowed"
    );

    let mut finished = grown.clone();
    finished.steps[2].finished_at = Some(at("2026-11-20T07:12:00Z"));
    finished.steps[2].result = Some(StepResult::Passed);
    finished.outcome = Some(Outcome::Done);
    assert_eq!(
        grown.check_edit(&finished),
        vec![],
        "setting the outcome is allowed"
    );

    let forbidden: Vec<Edit<ChangelogEntry>> = vec![
        ("class", Box::new(|e| e.class = ChangeClass::PlatformPatch)),
        (
            "rule",
            Box::new(|e| e.rule.field = "authority.platform-patch".into()),
        ),
        ("summary", Box::new(|e| e.summary = "Something else".into())),
        ("steps", Box::new(|e| e.steps.truncate(1))),
        (
            "steps[0].summary",
            Box::new(|e| e.steps[0].summary = "Other".into()),
        ),
        (
            "steps[0].result",
            Box::new(|e| e.steps[0].result = Some(StepResult::Failed)),
        ),
        (
            "steps[0].revision",
            Box::new(|e| e.steps[0].revision = Some("ffffffff".into())),
        ),
        (
            "steps[0].checks",
            Box::new(|e| e.steps[0].checks[0].result = CheckResult::Failed),
        ),
        ("steps[0].checks", Box::new(|e| e.steps[0].checks.clear())),
        ("approvals", Box::new(|e| e.approvals.clear())),
        ("outcome", Box::new(|e| e.outcome = Some(Outcome::Failed))),
    ];
    for (field, edit) in forbidden {
        let mut after = finished.clone();
        edit(&mut after);
        let errors = finished.check_edit(&after);
        assert!(
            errors.iter().any(|e| e.field == field),
            "rewriting {field} must be refused: {errors:?}"
        );
    }
}
