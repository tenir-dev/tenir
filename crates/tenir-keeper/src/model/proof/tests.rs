// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a proof reads, says and keeps. The reports are ones that inference-perf
//! v0.7.1 wrote, told what to send by the code under test, against a stand-in
//! for a model (`fixtures/model-proof`): their times say nothing of any model.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use tenir_packs::render::model_proof::load::{Here, LeftOut, configuration, gpu_seconds, proven};
use tenir_packs::render::model_proof::{GO, Plan};
use tenir_record::changelog::{CheckResult, Outcome, StepResult};
use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::traffic::{PlacedClass, Traffic};
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::{ChangelogEntry, Charter, Name, Snapshot};

use super::report::{MESSAGE_BYTES_MAX, RESULT_PREFIX, measured};
use super::verdict::{keeps, missed};
use super::*;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn report(name: &str) -> Vec<u8> {
    let file = fixtures().join(format!("model-proof/{name}.json"));
    std::fs::read(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()))
}

/// The model `growth/answers` of the record that the gate's cases about a
/// version on its proof start from, with its accepted classes.
struct Placed {
    model: PlacedModel,
    traffic: Traffic,
    charter: Charter,
}

impl Placed {
    /// The same model with these classes.
    fn with(classes: &str) -> Self {
        let mut placed = Self::new();
        placed.traffic = serde_saphyr::from_str(classes).unwrap();
        let classes = placed.traffic.iter().map(|(name, class)| PlacedClass {
            name: name.clone(),
            promise: class.promise.clone(),
        });
        placed.model.classes = classes.collect();
        placed
    }

    fn new() -> Self {
        let root = fixtures().join("records/trees/models-proving");
        let (record, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        let lab = Name::new("lab").unwrap();
        let w = WorkloadRef::parse("growth/answers").unwrap();
        let accepted = record.workloads[&w].workload.model.as_ref().unwrap();
        Self {
            model: record.platforms[&lab].models[0].clone(),
            traffic: accepted.traffic.clone(),
            charter: record.charters[&lab].clone(),
        }
    }

    fn version(&self) -> &ModelVersion {
        &self.model.versions[0]
    }

    fn of(&self) -> String {
        proven(&self.model, self.version(), &self.traffic).unwrap()
    }

    fn plans(&self) -> Vec<Plan> {
        Plan::all(&self.model, self.version(), &self.traffic, 1).unwrap()
    }

    /// What the fixture's reports say, as the three Jobs would: the class
    /// chat at two loads, of which it bears one, the class batch, and both.
    fn ran(&self) -> Vec<Ran> {
        let files: [&[&[&str]]; 3] = [
            &[&["chat-1"], &["chat-2"]],
            &[&["batch-1"]],
            &[&["together-chat", "together-batch"]],
        ];
        let plans = self.plans();
        assert_eq!(plans.len(), files.len());
        let mut at = Timestamp::parse("2026-11-21T06:00:00Z").unwrap();
        let mut ran = Vec::new();
        for (plan, files) in plans.iter().zip(files) {
            let stages: Vec<Vec<Measured>> = files
                .iter()
                .enumerate()
                .map(|(n, files)| {
                    let classes = plan.at(n).zip(*files);
                    classes
                        .map(|((class, stage), file)| {
                            measured(&report(file), None, class, stage).unwrap()
                        })
                        .collect()
                })
                .collect();
            let sent: u64 = (0..stages.len())
                .map(|n| plan.at(n).map(|(_, s)| s.seconds).max().unwrap())
                .sum();
            let ended = if stages.len() < plan.stages() {
                Ended::Missed
            } else {
                Ended::Whole
            };
            let raw: Vec<u8> = files
                .iter()
                .flat_map(|f| *f)
                .flat_map(|f| report(f))
                .collect();
            let done = Done {
                of: plan.of.clone(),
                number: plan.number,
                alone: plan.alone.clone(),
                stages,
                ended,
                without: Vec::new(),
                seconds: sent,
                reports: tenir_packs::render::model_proof::load::sha256(&raw),
            };
            // Its images took a minute, which it costs too.
            ran.push(ran_for(&mut at, sent + 60, done.alone.clone(), Ok(done)));
        }
        ran
    }

    fn proof<'a>(&'a self, ran: &'a [Ran]) -> Proof<'a> {
        Proof {
            model: &self.model,
            version: self.version(),
            traffic: &self.traffic,
            charter: &self.charter,
            number: 1,
            ran,
        }
    }

    fn entry(&self, ran: &[Ran]) -> Result<ChangelogEntry, String> {
        entry(&self.proof(ran))
    }
}

/// A Job that started at `at` and took so many seconds.
fn ran_for(
    at: &mut Timestamp,
    seconds: u64,
    class: Option<Name>,
    ended: Result<Done, Failed>,
) -> Ran {
    let started = *at;
    let took = jiff::SignedDuration::from_secs(i64::try_from(seconds).unwrap());
    *at = Timestamp::from_jiff(at.as_jiff() + took);
    Ran {
        class,
        ended,
        started,
        finished: *at,
    }
}

/// A class whose calls come in conversations, for the reports `talk-*`: its
/// answers may take 2.98 seconds, and a turn comes 8 seconds after the one
/// before it.
const TALK: &str = "
talk:
  shape: { prompt: 600, sharedPrefix: 400, output: 100, turns: 10, gap: 5s }
  slo: { ttft: 1s, tpot: 20ms, goodput: 99% }
";

const HERE: Here<'static> = Here {
    path: "/growth/answers@5e4673b0",
    token: "the-token",
    tokenizer: "/tokenizer",
    reports: "/proof/reports",
    start: "one",
};

/// What inference-perf was told for the reports in `fixtures/model-proof`: see
/// the README there.
#[test]
fn what_the_fixture_s_reports_were_made_with() {
    let plans = Placed::new().plans();
    let told = |plan: usize, class: &str, stage: usize| {
        configuration(&plans[plan], class, stage, &HERE).unwrap()
    };
    let all = json!({
        "chat-1": told(0, "chat", 0),
        "chat-2": told(0, "chat", 1),
        "chat-4": told(0, "chat", 3),
        "batch-1": told(1, "batch", 0),
        "together-chat": told(2, "chat", 0),
        "together-batch": told(2, "batch", 0),
        "talk": configuration(&Placed::with(TALK).plans()[0], "talk", 0, &HERE),
    });
    insta::assert_snapshot!(serde_json::to_string_pretty(&all).unwrap());
}

/// A report says what it measured, and every request that was sent counts.
#[test]
fn a_report_is_read_as_it_was_written() {
    let plans = Placed::new().plans();
    let read = |file: &str, plan: usize, n: usize, class: &str| {
        let (class, stage) = plans[plan]
            .at(n)
            .find(|(c, _)| c.name.as_str() == class)
            .unwrap();
        measured(&report(file), None, class, stage)
    };
    let all = [
        read("chat-1", 0, 0, "chat").unwrap(),
        read("chat-2", 0, 1, "chat").unwrap(),
        read("batch-1", 1, 0, "batch").unwrap(),
        read("together-chat", 2, 0, "chat").unwrap(),
        read("together-batch", 2, 0, "batch").unwrap(),
    ];
    insta::assert_snapshot!(serde_json::to_string_pretty(&all).unwrap());

    // One in ten was refused for want of room, or was never answered. Its own
    // share of good requests leaves them out, and says that all were good.
    for file in ["no-room", "no-answer"] {
        let raw: Value = serde_json::from_slice(&report(file)).unwrap();
        let own = &raw["successes"]["goodput_metrics"]["goodput_percentage"];
        assert_eq!(own.as_f64(), Some(100.0), "{file}");
        let read = read(file, 0, 3, "chat").unwrap();
        assert!(read.answered < read.sent, "{read:?}");
        assert_eq!(read.kept, Some(read.answered));
        assert_eq!(read.sent, plans[0].classes[0].stages[3].requests);
    }
}

/// What a report says of the load generator or the door, and not of the model,
/// is no measurement.
#[test]
fn a_report_that_says_nothing_of_the_model() {
    let plans = Placed::new().plans();
    let (class, stage) = plans[0].at(3).next().unwrap();
    let why = |report: &[u8]| {
        let failed = measured(report, None, class, stage).unwrap_err();
        (failed.kind, failed.why)
    };
    let sent = stage.requests;
    assert_eq!(
        why(&report("unreached")),
        (
            Kind::Unreached,
            "no request of the class chat reached the models' door".to_owned()
        )
    );
    assert_eq!(
        why(&report("refused")),
        (
            Kind::Unready,
            format!(
                "{sent} of {sent} requests of the class chat were turned away at the models' door (401 - other): it did not know the version yet, or the proof's account"
            )
        )
    );
    assert_eq!(why(b"{").0, Kind::Unread);

    let good: Value = serde_json::from_slice(&report("no-room")).unwrap();
    let edited = |at: &str, value: Value| {
        let mut report = good.clone();
        *report.pointer_mut(at).unwrap() = value;
        report.to_string().into_bytes()
    };
    let answered = good["successes"]["count"].as_u64().unwrap();
    assert_eq!(
        why(&edited("/successes/count", json!(answered - 1))),
        (
            Kind::Short,
            format!(
                "the load generator sent {} requests of the class chat, and was told to send {sent}",
                sent - 1
            )
        )
    );
    // One in ten that is sent later than the next one was due.
    #[allow(clippy::cast_precision_loss)]
    let apart = stage.seconds as f64 / sent as f64;
    let late = |by: f64| edited("/load_summary/schedule_delay/p90", json!(by));
    assert!(measured(&late(apart), None, class, stage).is_ok());
    let (kind, words) = why(&late(apart + 0.01));
    assert_eq!(kind, Kind::Late);
    assert!(
        words.starts_with(
            "the load generator did not keep up: one in ten requests of the class chat was sent"
        ),
        "{words}"
    );
    for at in ["/load_summary/schedule_delay", "/successes/goodput_metrics"] {
        assert_eq!(why(&edited(at, Value::Null)).0, Kind::Unread, "{at}");
    }
    let more = json!(answered + 1);
    assert_eq!(
        why(&edited("/successes/goodput_metrics/good_requests", more)).0,
        Kind::Unread
    );

    // What the door says while it does not know a version yet passes by
    // itself. What it says of the request does not, and settles it.
    let mut some = good.clone();
    let mut kind = |labels: Value| {
        some["failures"]["by_label"] = labels;
        why(some.to_string().as_bytes()).0
    };
    for status in ["401 - other", "403 - Forbidden", "404 - Not Found"] {
        assert_eq!(
            kind(json!({ status: { "count": 1 } })),
            Kind::Unready,
            "{status}"
        );
    }
    for status in ["400 - Bad Request", "413 - other", "422 - other"] {
        assert_eq!(
            kind(json!({ status: { "count": 1 } })),
            Kind::Refused,
            "{status}"
        );
        let both = json!({ "404 - Not Found": { "count": 1 }, status: { "count": 1 } });
        assert_eq!(kind(both), Kind::Refused, "{status}");
    }

    // An answer with fewer tokens than it was asked for is not whole. When
    // most are, they are the next time too.
    let mut cut = good.clone();
    cut["successes"]["output_tokens"]["min"] = json!(12);
    assert_eq!(
        why(cut.to_string().as_bytes()),
        (
            Kind::Cut,
            "an answer was shorter than the 300 tokens that the class chat asks for: one had 12"
                .to_owned()
        )
    );
    cut["successes"]["output_tokens"]["median"] = json!(299);
    assert_eq!(why(cut.to_string().as_bytes()).0, Kind::Refused);
    cut["successes"]["output_tokens"] = Value::Null;
    assert_eq!(why(cut.to_string().as_bytes()).0, Kind::Unread);

    // Some that the door never got are the version's to answer for: it was
    // there for the others.
    let mut some = good.clone();
    some["failures"]["by_label"] = json!({ "Connection Error": { "count": sent - answered } });
    assert!(measured(some.to_string().as_bytes(), None, class, stage).is_ok());
    // And so is a server that has an error of its own.
    some["failures"]["by_label"] =
        json!({ "503 - Service Unavailable": { "count": sent - answered } });
    assert!(measured(some.to_string().as_bytes(), None, class, stage).is_ok());
}

/// A turn of a conversation waits for the answer before it. A slow server is
/// late with those, and is judged for its answers. A generator that does not
/// keep up is late with the first turns too, and says nothing of the server.
#[test]
fn a_slow_server_is_no_late_generator() {
    let plan = Placed::with(TALK).plans().remove(0);
    let (class, stage) = plan.at(0).next().unwrap();
    #[allow(clippy::cast_precision_loss)]
    let apart = stage.seconds as f64 / stage.requests as f64;
    let p90 = |file: &str| {
        let report: Value = serde_json::from_slice(&report(file)).unwrap();
        let late = &report["load_summary"]["schedule_delay"]["p90"];
        late.as_f64().unwrap()
    };
    // Both reports have the same to say of all requests: one in ten was sent
    // later than the next one was due.
    assert!(p90("talk-slow") > apart && p90("talk-held-back") > apart);

    let turns = |file: &str| report(&format!("{file}-turns"));
    let slow = measured(
        &report("talk-slow"),
        Some(&turns("talk-slow")),
        class,
        stage,
    );
    let slow = slow.unwrap();
    assert_eq!((slow.sent, slow.answered, slow.kept), (100, 100, Some(0)));
    let [_, waited, _] = slow.waited.unwrap();
    #[allow(clippy::cast_precision_loss)]
    let waited = waited as f64 / 1e6;
    assert!((waited - p90("talk-slow")).abs() < 0.001, "{waited}");

    let held = (report("talk-held-back"), turns("talk-held-back"));
    let failed = measured(&held.0, Some(&held.1), class, stage).unwrap_err();
    assert_eq!(failed.kind, Kind::Late);
    assert!(
        failed.why.starts_with(
            "the load generator did not keep up: one in ten first requests of a conversation of the class talk was sent"
        ),
        "{}",
        failed.why
    );
    // Without its list of them, nobody can say which of the two it was.
    for none in [None, Some(b"[]".as_slice()), Some(b"{".as_slice())] {
        let failed = measured(&held.0, none, class, stage).unwrap_err();
        assert_eq!(failed.kind, Kind::Unread);
    }
}

/// A result of so many requests, of which so many kept the promise.
fn result(alone: Option<&str>, classes: &[(&str, u64, u64)], of: &str) -> Done {
    let stage = classes.iter().map(|(class, sent, kept)| Measured {
        class: Name::new(*class).unwrap(),
        sent: *sent,
        seconds: 60,
        flight: 100,
        enough: None,
        answered: *sent,
        kept: Some(*kept),
        ttft: None,
        tpot: None,
        waited: None,
    });
    Done {
        of: of.to_owned(),
        number: 1,
        alone: alone.map(|class| Name::new(class).unwrap()),
        stages: vec![stage.collect()],
        ended: Ended::Whole,
        without: Vec::new(),
        seconds: 60,
        reports: "sha256:0".to_owned(),
    }
}

/// The promised share is of the requests that were sent, and exactly that
/// share is enough.
#[test]
fn a_promise_is_kept_at_its_edge() {
    let keeps = |goodput: &str, sent: u64, kept: u64| {
        let slo = format!("{{ ttft: 1s, tpot: 50ms, goodput: {goodput} }}");
        let done = result(None, &[("chat", sent, kept)], "");
        keeps(&done.stages[0][0], &serde_saphyr::from_str(&slo).unwrap())
    };
    assert!(keeps("99%", 100, 99));
    assert!(!keeps("99%", 100, 98));
    // 99.95% of 1,000 is no whole number: one miss is already too many.
    assert!(keeps("99.95%", 1_000, 1_000));
    assert!(!keeps("99.95%", 1_000, 999));
    assert!(keeps("99.95%", 2_000, 1_999));
    assert!(keeps("100%", 1_000, 1_000));
    assert!(!keeps("100%", 1_000, 999));
    assert!(!keeps("1%", 0, 0));
    assert!(keeps("99%", u64::MAX, u64::MAX));
}

/// A version passes when each class with a promise keeps it alone and beside
/// the others. One that misses settles it, whatever is still to come.
#[test]
fn a_version_passes_with_every_class() {
    let model = Placed::new().model;
    let says = |results: &[Done]| {
        let results: Vec<&Done> = results.iter().collect();
        verdict(&model, &results)
    };
    let chat = |kept| result(Some("chat"), &[("chat", 100, kept)], "");
    // It promises nothing, so whatever it does is no miss.
    let batch = result(Some("batch"), &[("batch", 100, 0)], "");
    let both = |kept| result(None, &[("chat", 100, kept), ("batch", 100, 0)], "");
    assert_eq!(says(&[]), Verdict::Open);
    assert_eq!(says(&[chat(99)]), Verdict::Open);
    assert_eq!(says(&[chat(99), batch.clone()]), Verdict::Open);
    // Nothing waits for a class that promises nothing.
    assert_eq!(says(&[chat(99), both(99)]), Verdict::Passed);
    let without = result(None, &[("chat", 100, 99)], "");
    assert_eq!(says(&[chat(99), without]), Verdict::Passed);
    assert_eq!(says(&[chat(99), batch.clone(), both(99)]), Verdict::Passed);
    assert_eq!(says(&[chat(98)]), Verdict::Missed);
    assert_eq!(says(&[chat(99), batch.clone(), both(98)]), Verdict::Missed);
    // A run of all that lacks a class with a promise has not proven it.
    let short = result(None, &[("batch", 100, 0)], "");
    assert_eq!(says(&[chat(99), batch.clone(), short]), Verdict::Open);
    // A higher load that it does not bear says how much it does, and is no
    // miss of the version's.
    let mut more = chat(99);
    more.stages.push(chat(10).stages.remove(0));
    assert_eq!(says(&[more, batch.clone(), both(99)]), Verdict::Passed);

    let mut one = model.clone();
    one.classes.truncate(1);
    assert_eq!(verdict(&one, &[&chat(99)]), Verdict::Passed);
    let stage = [both(98).stages.remove(0)].concat();
    let missed: Vec<&str> = missed(&model, &stage)
        .iter()
        .map(|m| m.class.as_str())
        .collect();
    assert_eq!(missed, ["chat"]);
}

/// The entry of a proof that passed, and the gate's case that it opens a
/// version with. Both are what this code writes from the fixture's reports.
#[test]
fn the_entry_that_lets_a_version_s_callers_in() {
    let placed = Placed::new();
    let entry = placed.entry(&placed.ran()).unwrap();
    assert_eq!(entry.outcome, Some(Outcome::Done));
    let id = entry_id(&placed.model, placed.version(), 1).unwrap();
    assert_eq!(id.as_str(), "prove-growth-answers-5e4673b0-1");
    let written = serde_saphyr::to_string(&entry).unwrap();
    insta::assert_snapshot!(written);

    let case = fixtures().join("gate/model-lets-its-callers-in-on-a-measured-proof/head");
    let kept = std::fs::read_to_string(case.join(format!("changelog/lab/{id}.yaml")));
    assert_eq!(
        kept.unwrap(),
        written,
        "the gate's case is what this writes"
    );
    let read: ChangelogEntry = tenir_record::from_yaml(&written).unwrap();
    assert_eq!(read, entry);

    // The week's limit counts what it cost, from the entry alone.
    let cost: u64 = placed
        .ran()
        .iter()
        .map(|r| r.gpu_seconds(placed.version()))
        .sum();
    assert_eq!(gpu_seconds_of(&read), Some(cost));
    assert!(cost > 0);
    let mut silent = read;
    silent.steps.clear();
    assert_eq!(gpu_seconds_of(&silent), None);
}

/// A proof in which a class missed its promise is over with that Job, and its
/// entry says by how much. The gate opens no version with it.
#[test]
fn the_entry_of_a_proof_that_was_missed() {
    let placed = Placed::new();
    let ran = |done: Done| {
        let mut at = Timestamp::parse("2026-11-21T06:00:00Z").unwrap();
        ran_for(&mut at, 60, done.alone.clone(), Ok(done))
    };
    let of = placed.of();
    let chat = |sent, kept| result(Some("chat"), &[("chat", sent, kept)], &of);
    let miss = placed.entry(&[ran(chat(300, 296))]).unwrap();
    assert_eq!(miss.outcome, Some(Outcome::Failed));
    assert_eq!(
        miss.reason,
        "growth/answers@5e4673b0 misses what growth/answers promises, at the lowest load of a class"
    );
    assert_eq!(miss.steps.len(), 1);
    let step = &miss.steps[0];
    assert_eq!(
        (step.id.as_str(), step.result),
        ("chat", Some(StepResult::Failed))
    );
    // 98.67%, and never 99%.
    assert_eq!(
        step.summary,
        "chat: 98.66% within its times at the lowest load, 99% promised"
    );
    assert_eq!(step.checks[0].result, CheckResult::Failed);

    // One whose answers are so long that few fit is judged on those by the
    // same rule: at 99%, none of 36 may miss.
    let mut few = chat(36, 35);
    few.stages[0][0].enough = Some(100);
    let few = placed.entry(&[ran(few)]).unwrap();
    assert_eq!(
        few.steps[0].summary,
        "chat: 97.22% within its times at the lowest load, 99% promised, judged on 36 requests where its promise asks for 100, since no more fit"
    );
    assert_eq!(
        few.steps[0].checks[0].evidence,
        "36 a minute, 1 in flight: 36 sent, of 100 that the promise asks for, 36 answered, 35 within its times (97.22%); 99% promised"
    );

    let mut one = chat(1, 0);
    (one.stages[0][0].seconds, one.stages[0][0].enough) = (2_410, Some(100));
    let one = placed.entry(&[ran(one)]).unwrap();
    assert!(
        one.steps[0].checks[0]
            .evidence
            .starts_with("0.02 a minute, 1 in flight: 1 sent,"),
        "{:?}",
        one.steps[0].checks[0]
    );

    let refused = |ran: &[Ran]| placed.entry(ran).unwrap_err();
    assert_eq!(refused(&[]), "the proof is not over");
    assert_eq!(refused(&[ran(chat(100, 99))]), "the proof is not over");
    // What was measured before a setting or a promise changed is of
    // something else, and so is another proof of the same version.
    let mut other = chat(100, 98);
    other.of = "sha256:1".to_owned();
    assert_eq!(
        refused(&[ran(other)]),
        format!("a result is of sha256:1, and the record says {of} by now")
    );
    let mut second = chat(100, 98);
    second.number = 2;
    assert_eq!(
        refused(&[ran(second)]),
        "a result is of the proof 2 of the version, and this is its proof 1"
    );
    // Of two results the gate would read the later one alone.
    assert_eq!(
        refused(&[ran(chat(100, 98)), ran(chat(100, 99))]),
        "there are two results of the class chat"
    );
    let both = || ran(result(None, &[("chat", 100, 99)], &of));
    assert_eq!(
        refused(&[both(), both()]),
        "there are two results of all classes together"
    );
    let mut wrong = both();
    wrong.class = Some(Name::new("batch").unwrap());
    assert_eq!(
        refused(&[wrong]),
        "the Job of the class batch has a result of all classes together"
    );
}

/// A Job without a result held the version's GPUs all the same. Its step
/// stands before the one of the Job that was started in its place, so the
/// gate reads the later one, and the week's limit counts both.
#[test]
fn a_job_without_a_result_costs_what_it_took() {
    let placed = Placed::new();
    let whole = placed.ran();
    let mut at = Timestamp::parse("2026-11-21T04:00:00Z").unwrap();
    let silent = Failed {
        kind: Kind::Silent,
        why: "the Job's time was over, and its pod had said nothing".to_owned(),
    };
    let chat = whole[0].class.clone();
    let mut ran = vec![ran_for(&mut at, 3_600, chat.clone(), Err(silent.clone()))];
    ran.extend(whole.clone());
    // One of a class that promises nothing stops nobody.
    ran.retain(|r| r.class.as_ref().is_none_or(|c| c.as_str() != "batch"));
    let batch = Some(Name::new("batch").unwrap());
    ran.push(ran_for(&mut at, 1_800, batch, Err(silent.clone())));

    let entry = placed.entry(&ran).unwrap();
    assert_eq!(entry.outcome, Some(Outcome::Done));
    assert!(
        tenir_record::from_yaml::<ChangelogEntry>(&serde_saphyr::to_string(&entry).unwrap())
            .is_ok()
    );
    let steps: Vec<(&str, Option<StepResult>)> = entry
        .steps
        .iter()
        .map(|s| (s.id.as_str(), s.result))
        .collect();
    assert_eq!(
        steps,
        [
            ("chat", Some(StepResult::Failed)),
            ("chat", Some(StepResult::Passed)),
            ("batch", Some(StepResult::Failed)),
            (
                tenir_packs::render::model_proof::TOGETHER,
                Some(StepResult::Passed)
            ),
        ]
    );
    let first = &entry.steps[0];
    assert_eq!(
        first.summary,
        "chat: a Job without a result, which says nothing of the model"
    );
    assert_eq!(first.checks[0].result, CheckResult::Unknown);
    assert_eq!(first.checks[0].evidence, silent.why);
    let cost: u64 = ran.iter().map(|r| r.gpu_seconds(placed.version())).sum();
    assert_eq!(gpu_seconds_of(&entry), Some(cost));
    assert!(cost >= gpu_seconds(placed.version(), 5_400));

    // One that never has a result is given up, and costs what it took.
    let lost = &ran[..1];
    assert_eq!(placed.entry(lost).unwrap_err(), "the proof is not over");
    let given = given_up(&placed.proof(lost), "one Job of it had no result").unwrap();
    assert_eq!(given.outcome, Some(Outcome::Failed));
    assert_eq!(
        given.reason,
        "The proof of growth/answers@5e4673b0 is given up without a verdict: one Job of it had no result"
    );
    assert_eq!(
        gpu_seconds_of(&given),
        Some(gpu_seconds(placed.version(), 3_600))
    );
    assert_eq!(
        given_up(&placed.proof(&whole), "no").unwrap_err(),
        "the proof has a verdict"
    );
}

/// A class that promises nothing and cannot be sent is left out, and the entry
/// says so. The others are proven as if it were not there.
#[test]
fn the_entry_says_which_class_was_left_out() {
    let placed = Placed::with(
        "
chat: { shape: { prompt: 100, output: 100 }, slo: { ttft: 1s, tpot: 50ms, goodput: 99% } }
essays: { shape: { prompt: 100, output: 100000 }, sheddable: true }
",
    );
    let plans = placed.plans();
    assert_eq!(plans.len(), 2);
    let of = placed.of();
    let mut at = Timestamp::parse("2026-11-21T06:00:00Z").unwrap();
    let mut ran = |alone: Option<&str>| {
        let done = result(alone, &[("chat", 100, 100)], &of);
        ran_for(&mut at, 60, done.alone.clone(), Ok(done))
    };
    let mut ran = [ran(Some("chat")), ran(None)];
    let entry = placed.entry(&ran).unwrap();
    assert_eq!(entry.outcome, Some(Outcome::Done));
    assert_eq!(
        entry.reason,
        "growth/answers@5e4673b0 keeps what growth/answers promises to every class, at the lowest load of each. The class essays promises nothing and was left out: an answer of the class essays takes up to 1h 23m and keeps its promise, and a proof sends no class whose answers take more than an hour"
    );
    // One that had no result while it was sent beside the others.
    let done = ran[1].ended.as_mut().unwrap();
    done.without = vec![LeftOut {
        class: Name::new("essays").unwrap(),
        why: "the load generator ended with the status 1".to_owned(),
    }];
    let entry = placed.entry(&ran).unwrap();
    assert_eq!(
        entry.steps[1].summary,
        "every class keeps its promise while all are sent. The class essays promises nothing and was left out: the load generator ended with the status 1"
    );
}

/// The keeper reads a result from the termination message, which Kubernetes
/// cuts off, or from the log when it is longer than that.
#[test]
fn a_result_goes_through_the_termination_message() {
    let placed = Placed::new();
    for ran in placed.ran() {
        let said = Said::Done(ran.ended.unwrap());
        assert_eq!(said.message(), said.line());
        assert_eq!(Said::read(&said.message()), Some(said));
    }
    // The most stages that a class has, with long names and times.
    let name = "c".repeat(tenir_record::traffic::CLASS_NAME_MAX);
    let mut whole = result(Some(&name), &[(&name, 3_000, 2_999)], &placed.of());
    whole.reports = placed.of();
    whole.stages[0][0].ttft = Some([99_999_999; 3]);
    whole.stages[0][0].tpot = Some([99_999_999; 3]);
    whole.stages[0][0].waited = Some([99_999_999; 3]);
    whole.stages[0][0].flight = 51_200;
    whole.stages[0][0].enough = Some(1_000);
    let stage = whole.stages[0].clone();
    whole.stages = vec![stage.clone(); tenir_packs::render::model_proof::load::STAGES];
    let said = Said::Done(whole.clone());
    assert!(
        said.line().len() <= MESSAGE_BYTES_MAX,
        "{}",
        said.line().len()
    );
    assert_eq!(said.message(), said.line());

    // Many classes at once are more than it holds.
    whole.stages = vec![vec![stage[0].clone(); 40]];
    let said = Said::Done(whole);
    let message = said.message();
    assert!(message.len() <= MESSAGE_BYTES_MAX);
    let Some(Said::InLog(there)) = Said::read(&message) else {
        panic!("{message}");
    };
    assert_eq!(there.bytes, said.line().len());
    let log = format!(
        "stage 1: 100 requests\nreport chat 1 {{}}\n{}\n",
        said.line()
    );
    assert_eq!(Said::read(&log), Some(said));

    let failed = Failed::stopped();
    assert_eq!(failed.kind.exit(), 143);
    let said = Said::Failed(failed);
    assert_eq!(Said::read(&said.message()), Some(said));
    for other in [
        "",
        "a line for people",
        RESULT_PREFIX,
        "tenir-model-proof: {\"failed\":\"x\"}",
    ] {
        assert_eq!(Said::read(other), None, "{other}");
    }
}

/// Whether the same proof can pass when it is only run again. What was wrong
/// with the request itself is wrong the next time too.
#[test]
fn what_is_run_again() {
    let again = [
        Kind::Generator,
        Kind::Unread,
        Kind::Short,
        Kind::Late,
        Kind::Unreached,
        Kind::Unready,
        Kind::Cut,
        Kind::Stopped,
        Kind::Silent,
        Kind::Tenir,
    ];
    assert!(again.iter().all(|kind| kind.can_pass()));
    for kind in [Kind::Arguments, Kind::Refused] {
        assert!(!kind.can_pass());
        assert_eq!(kind.exit(), 75);
    }
}

/// A folder as a proof's two containers share it, with a stand-in for the
/// load generator that answers each stage with reports of the fixture's.
struct Shared {
    dir: tempfile::TempDir,
}

/// What the stand-in does for one class at one stage.
#[derive(Clone, Copy)]
enum Does {
    /// It ends well and leaves this report, for as many requests as asked.
    Leaves(&'static str),
    /// It ends with this status.
    Ends(i32),
    /// It ends well without a report.
    Forgets,
    /// It never ends.
    Hangs,
}

impl Shared {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("work")).unwrap();
        std::fs::write(dir.path().join("token"), "the-token\n").unwrap();
        Self { dir }
    }

    fn work(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    /// Runs `plan` with what the stand-in does at each stage, and gives the
    /// lines of its log beside its result.
    async fn run(&self, plan: &Plan, does: &[&[(&str, Does)]]) -> (Result<Done, Failed>, String) {
        let mut log = String::new();
        let token = self.dir.path().join("token");
        let work = self.work();
        let asked = Asked {
            version: "growth/answers@5e4673b0",
            plan,
            work: &work,
            token: &token,
            tokenizer: "/tokenizer",
            door_ca: "-----BEGIN CERTIFICATE-----",
        };
        let ran = tokio::select! {
            ran = run(asked, |line| { log.push_str(line); log.push('\n'); }) => ran,
            () = self.generate(does) => unreachable!("the stand-in never ends"),
        };
        (ran, log)
    }

    async fn generate(&self, does: &[&[(&str, Does)]]) {
        for (n, classes) in does.iter().enumerate() {
            let folder = self.work().join((n + 1).to_string());
            while !folder.join(GO).exists() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            for (class, does) in *classes {
                let config = std::fs::read(folder.join(format!("{class}.json"))).unwrap();
                let config: Value = serde_json::from_slice(&config).unwrap();
                let status = match does {
                    Does::Leaves(file) => {
                        let path = config["storage"]["local_storage"]["path"].as_str().unwrap();
                        std::fs::create_dir(path).unwrap();
                        let file = report(file);
                        std::fs::write(
                            Path::new(path).join("stage_0_lifecycle_metrics.json"),
                            file,
                        )
                        .unwrap();
                        0
                    }
                    Does::Ends(status) => {
                        std::fs::write(folder.join(format!("{class}.log")), "why it ended\n")
                            .unwrap();
                        *status
                    }
                    Does::Forgets => 0,
                    Does::Hangs => continue,
                };
                std::fs::write(folder.join(format!("{class}.exit")), format!("{status}\n"))
                    .unwrap();
            }
        }
        std::future::pending().await
    }
}

/// A proof goes up stage by stage and ends with the first that is missed. Its
/// log has the raw reports, and its result their digest.
#[tokio::test(start_paused = true)]
async fn a_proof_ends_with_the_first_stage_that_is_missed() {
    let plans = Placed::new().plans();
    let shared = Shared::new();
    let (ran, log) = shared
        .run(
            &plans[0],
            &[
                &[("chat", Does::Leaves("chat-1"))],
                &[("chat", Does::Leaves("chat-2"))],
            ],
        )
        .await;
    let done = ran.unwrap();
    assert_eq!(done.ended, Ended::Missed);
    assert_eq!(done.stages.len(), 2);
    assert!(plans[0].stages() > 2);
    assert_eq!((&done.of, &done.alone), (&plans[0].of, &plans[0].alone));
    let raw: String = log
        .lines()
        .filter(|l| l.starts_with("report "))
        .map(|l| format!("{l}\n"))
        .collect();
    assert_eq!(raw.lines().count(), 2);
    assert_eq!(
        done.reports,
        tenir_packs::render::model_proof::load::sha256(raw.as_bytes())
    );
    let first = raw
        .lines()
        .next()
        .unwrap()
        .strip_prefix("report chat 1 ")
        .unwrap();
    let first: Value = serde_json::from_str(first).unwrap();
    let file: Value = serde_json::from_slice(&report("chat-1")).unwrap();
    assert_eq!(first, file);
    assert!(!log.contains("the-token"), "{log}");
    let config = std::fs::read_to_string(shared.work().join("1/chat.json")).unwrap();
    let config: Value = serde_json::from_str(&config).unwrap();
    assert_eq!(
        config["server"]["base_url"],
        "https://door.tenir-models.svc/growth/answers@5e4673b0"
    );
    assert_eq!(config["server"]["api_key"], "the-token");
    assert!(shared.work().join("ca.pem").exists());

    let shared = Shared::new();
    let together: &[(&str, Does)] = &[
        ("chat", Does::Leaves("together-chat")),
        ("batch", Does::Leaves("together-batch")),
    ];
    let (ran, _) = shared.run(&plans[2], &[together]).await;
    let done = ran.unwrap();
    assert_eq!(
        (done.ended, done.alone, done.stages[0].len()),
        (Ended::Whole, None, 2)
    );
}

/// A class that promises nothing and has no result beside the others is left
/// out, and they are judged. One with a promise is not.
#[tokio::test(start_paused = true)]
async fn a_class_that_promises_nothing_stops_no_other() {
    let plans = Placed::new().plans();
    let chat = ("chat", Does::Leaves("together-chat"));
    let batch = ("batch", Does::Leaves("together-batch"));
    for does in [Does::Ends(1), Does::Hangs, Does::Forgets] {
        let (ran, log) = Shared::new()
            .run(&plans[2], &[&[chat, ("batch", does)]])
            .await;
        let done = ran.unwrap();
        assert_eq!((done.ended, done.stages[0].len()), (Ended::Whole, 1));
        assert_eq!(done.without[0].class.as_str(), "batch");
        assert!(
            log.contains("the class batch promises nothing, so the others are judged without it"),
            "{log}"
        );
        let (ran, _) = Shared::new()
            .run(&plans[2], &[&[("chat", does), batch]])
            .await;
        assert!(ran.is_err());
        // Alone, there is nothing else to say.
        let (ran, _) = Shared::new().run(&plans[1], &[&[("batch", does)]]).await;
        assert!(ran.is_err());
    }
}

/// A class may have any name that the record takes, that of a file of the
/// proof's own too.
#[tokio::test(start_paused = true)]
async fn a_class_is_proven_whatever_its_name_is() {
    for name in ["go", "begun", "exit", "made", "ca", "1"] {
        let placed = Placed::with(&format!(
            "{name}: {{ shape: {{ prompt: 2000, sharedPrefix: 1500, output: 300 }}, slo: {{ ttft: 1s, tpot: 50ms, goodput: 99% }} }}"
        ));
        let mut plan = placed.plans().remove(0);
        plan.classes[0].stages.truncate(1);
        let (ran, _) = Shared::new()
            .run(&plan, &[&[(name, Does::Leaves("chat-1"))]])
            .await;
        assert_eq!(ran.unwrap().stages[0][0].class.as_str(), name);
    }
}

/// A load generator that failed says nothing of the model. At the first stage
/// that is all there is to say, and at a later one what came before stands.
#[tokio::test(start_paused = true)]
async fn a_generator_that_fails_is_no_verdict() {
    let plans = Placed::new().plans();
    for (does, kind, words) in [
        (
            Does::Ends(1),
            Kind::Generator,
            "the load generator ended with the status 1 while it sent the class chat",
        ),
        (
            Does::Ends(137),
            Kind::Generator,
            "the load generator was killed, mostly for want of memory, while it sent the class chat",
        ),
        (
            Does::Forgets,
            Kind::Unread,
            "the load generator left no report on the class chat",
        ),
        (
            Does::Hangs,
            Kind::Generator,
            "the load generator was still sending the class chat when the time of its stage was over",
        ),
        (
            Does::Leaves("unreached"),
            Kind::Unreached,
            "no request of the class chat reached the models' door",
        ),
    ] {
        let (ran, log) = Shared::new().run(&plans[0], &[&[("chat", does)]]).await;
        let failed = ran.unwrap_err();
        assert_eq!(failed.kind, kind);
        assert!(failed.why.starts_with(words), "{}", failed.why);
        assert_eq!(
            log.contains("load generator: why it ended"),
            matches!(does, Does::Ends(_))
        );

        let first: &[(&str, Does)] = &[("chat", Does::Leaves("chat-1"))];
        let (ran, log) = Shared::new()
            .run(&plans[0], &[first, &[("chat", does)]])
            .await;
        let done = ran.unwrap();
        assert_eq!((done.ended, done.stages.len()), (Ended::NoFurther, 1));
        assert!(log.contains("stage 2 says nothing of the model"), "{log}");
        assert!(log.contains(words), "{log}");
    }
}

/// A command that is not the Job's sends nothing.
#[tokio::test]
async fn a_proof_that_is_started_wrong_sends_nothing() {
    let plan = Placed::new().plans().remove(0);
    let shared = Shared::new();
    let work = shared.work();
    let token = shared.dir.path().join("token");
    let mut empty = plan.clone();
    empty.classes.clear();
    let pem = "-----BEGIN CERTIFICATE-----";
    for (version, plan, door_ca) in [
        ("growth/answers", &plan, pem),
        ("growth/answers@5e4673b0/v1/../../other", &plan, pem),
        ("growth/@5e4673b0", &plan, pem),
        ("https://example.com/a@b", &plan, pem),
        ("growth/answers@5e4673b0", &empty, pem),
        ("growth/answers@5e4673b0", &plan, ""),
    ] {
        let asked = Asked {
            version,
            plan,
            work: &work,
            token: &token,
            tokenizer: "/tokenizer",
            door_ca,
        };
        let failed = run(asked, |_| {}).await.unwrap_err();
        assert_eq!(failed.kind, Kind::Arguments, "{version}");
        assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0, "{version}");
    }
}

/// Nothing in Tenir makes a proof's Job yet but the function that would, and
/// `tenir verify` refuses a record with a model in this build. Whoever changes
/// the first gives the keeper what it does with the results.
#[test]
fn nothing_starts_a_proof_yet() {
    fn sources(folder: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|e| e == "rs") {
                found.push(path);
            }
        }
    }
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for one in std::fs::read_dir(&crates).unwrap() {
        let src = one.unwrap().path().join("src");
        if src.is_dir() {
            sources(&src, &mut files);
        }
    }
    let makes: Vec<PathBuf> = files
        .into_iter()
        .filter(|path| {
            std::fs::read_to_string(path)
                .unwrap()
                .contains("proof_job(")
        })
        .filter(|path| !path.ends_with("tenir-packs/src/render/model_proof.rs"))
        .filter(|path| !path.ends_with("tenir-keeper/src/model/proof/tests.rs"))
        .collect();
    assert_eq!(makes, Vec::<PathBuf>::new());

    let root = fixtures().join("records/trees/models-proving");
    let (record, _) = Snapshot::from_dir(&root).unwrap();
    assert!(!tenir_charter::models::refusals(&record).is_empty());
}
