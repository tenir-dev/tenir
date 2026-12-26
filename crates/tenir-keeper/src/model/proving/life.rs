// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a team reads of its model from the day it declares it to the day it
//! retires it, in one snapshot: each sentence is made by the code that says it,
//! and stands beside its neighbours. A new state belongs here.
//!
//! What the cluster, Hugging Face or a proof's results put into a sentence has
//! snapshots of its own: `model_server__*`, `place_model__*` and
//! `prove_model__*` in `tests/snapshots`.

use std::path::Path;

use tenir_record::agent::Caller;
use tenir_record::decision::{Answer, Decision};
use tenir_record::model::{ModelPhase, PlacedModel};
use tenir_record::values::{Login, Timestamp};
use tenir_record::{Id, Name, Snapshot};

use super::super::beside;
use super::super::live::{
    Answered, Between, Blind, Gets, Hole, Looked, OfClass, Pods, Seen as Hour, Span, Stood, Target,
    Took, Verdict, Why,
};
use super::super::place::{Step, Words, by_the_record, of_its_file, proven_of};
use super::kept::Known;
use super::{Does, asked, just_opened, promise, ready};
use crate::state::{OpenWorkload, WorkloadState, workload_views};

const NOW: &str = "2026-12-24T14:50:00Z";

fn time(text: &str) -> Timestamp {
    Timestamp::parse(&format!("2026-12-24T{text}:00Z")).unwrap()
}

/// A record with one model, `support/support-assistant`, and its version in
/// this phase.
fn record(phase: ModelPhase) -> Snapshot {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/packs/models");
    let (mut record, _) = Snapshot::from_dir(&root).unwrap();
    let platform = record.platforms.values_mut().next().unwrap();
    platform.models.truncate(1);
    let model = &mut platform.models[0];
    model.versions.remove(0);
    model.versions[0].phase = phase;
    let workload = model.workload();
    let file = "kind: Workload\nversion: v1alpha1\ntype: model\nteam: support\nmodel:\n  source: hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5\n  name: support-assistant\nserve:\n  callers: [\"pod:support-apps/assistant\"]\ntraffic:\n  chat:\n    shape: { prompt: 2000, output: 300 }\n    slo: { ttft: 1s, tpot: 50ms, goodput: 99% }\nallocation: { gpus: { nvidia-h100-80gb: 1 } }\n";
    let path = format!("workloads/{workload}/workload.yaml");
    let files = [(path, file.as_bytes().to_vec())];
    let (with, _) = Snapshot::from_files(files.into_iter().collect());
    record.workloads = with.workloads;
    record
}

fn just<T: Copy>(n: T) -> Between<T> {
    Between { least: n, most: n }
}

/// What a class of `calls` got: these shares kept its two times.
fn class(name: &str, calls: u64, shares: [Between<u32>; 2], verdict: Option<Verdict>) -> OfClass {
    let took = |kept: Between<u32>, target: u64| Took {
        now: Some(Span {
            over: Some(target / 2),
            within: Some(target),
        }),
        promised: verdict.as_ref().map(|_| super::super::live::Against {
            target,
            calls: Between {
                least: calls * u64::from(kept.least) / 10_000,
                most: calls * u64::from(kept.most) / 10_000,
            },
            kept,
            edges: Span {
                over: None,
                within: Some(target),
            },
        }),
    };
    OfClass {
        class: Name::new(name).unwrap(),
        gets: Gets {
            calls: just(calls),
            failed: just(0),
            callers: just(0),
            not_streamed: 0,
            unended: 0,
            cut: 0,
            share: if verdict.is_some() { 9_900 } else { 9_500 },
            first: took(shares[0], 1_000_000),
            each: took(shares[1], 60_000),
        },
        verdict,
    }
}

/// The hour until `to`, in which the class chat did so and the others well.
fn hour(from: &str, to: &str, chat: OfClass) -> Hour {
    let well = [just(9_962), just(9_990)];
    Hour {
        from: time(from),
        to: time(to),
        hole: None,
        stood: Stood::Yes,
        classes: vec![
            chat,
            class("documents", 412, well, Some(Verdict::Kept)),
            class("batch", 250, well, None),
        ],
        door: Some(Answered {
            well: 1_866,
            callers: 12,
            failed: 0,
        }),
        door_itself: None,
    }
}

fn kept(from: &str, to: &str) -> Hour {
    let well = [just(9_941), just(9_970)];
    hour(from, to, class("chat", 1_204, well, Some(Verdict::Kept)))
}

fn missed(from: &str, to: &str) -> Hour {
    let slow = [just(9_620), just(9_970)];
    let verdict = Verdict::Missed(vec![Target::First]);
    hour(from, to, class("chat", 1_204, slow, Some(verdict)))
}

/// The hour until now, of which the class chat has this verdict.
fn now(calls: u64, verdict: Verdict) -> Hour {
    let well = [just(9_941), just(9_970)];
    let mut chat = class("chat", calls, well, Some(verdict));
    match &chat.verdict {
        Some(Verdict::Left(left)) => chat.gets.unended = *left,
        Some(Verdict::TooClose(_)) => {
            let (least, most) = (9_871, 9_922);
            chat.gets.first.promised.as_mut().unwrap().kept = Between { least, most };
        }
        _ => {}
    }
    hour("13:50", "14:50", chat)
}

struct Life {
    said: String,
}

impl Life {
    fn part(&mut self, title: &str) {
        self.said.push_str(&format!("\n## {title}\n\n"));
    }

    /// Once, however many ways lead to it.
    fn says(&mut self, line: &str) {
        let line = format!("{line}\n\n");
        if !self.said.contains(&format!("\n{line}")) {
            self.said.push_str(&line);
        }
    }

    /// A change of Tenir's: while it is made, in its pull request, while that
    /// waits, and once a person closed it.
    fn step(&mut self, step: Step) {
        let lab = Name::new("lab").unwrap();
        self.says(&step.now(&lab, None));
        self.says(&step.now(&lab, Some("#12")));
        self.says(&step.later(
            &lab,
            None,
            "after #11, which waits for ops (avery) to approve it",
        ));
        self.says(&step.closed(&lab, 12));
    }
}

/// The line of a model that serves, by what was looked at and asked.
fn line(looked: &Looked, questions: &[(Id, Decision)], changes: bool) -> String {
    shown(looked, questions, changes, None, true).0
}

/// The same, and the numbers behind it.
fn shown(
    looked: &Looked,
    questions: &[(Id, Decision)],
    changes: bool,
    of_its_file: Option<String>,
    is_as_asked: bool,
) -> (String, String) {
    let mut record = record(ModelPhase::Serving);
    let lab = Name::new("lab").unwrap();
    record.decisions = questions.iter().cloned().collect();
    let model = &record.platforms[&lab].models[0];
    let version = &model.versions[0];
    let known = Known {
        cluster: &lab,
        model,
        version,
        looked,
        is_as_asked,
        is_held: false,
        questions: promise::questions(&record, &lab, model, version),
        proof: Some("support/support-assistant@fa78ff25 keeps what support/support-assistant promises to the classes chat and documents, alone at its lowest load".to_owned()),
        of_its_file,
        now: Timestamp::parse(NOW).unwrap(),
    };
    let state = if known.is_kept() { "kept" } else { "unmet" };
    let card = known.card().into_iter();
    let card = card.map(|line| format!("    {}: {}", line.label, line.value));
    let numbers = card.collect::<Vec<_>>().join("\n");
    (format!("{state}: {}", known.line(changes)), numbers)
}

fn question(model: &PlacedModel, option: Option<&str>) -> (Id, Decision) {
    let record = Snapshot::default();
    let (lab, chat) = (Name::new("lab").unwrap(), Name::new("chat").unwrap());
    let of = (model, &model.versions[0]);
    let (id, mut asked) = promise::asks(&record, &lab, of, 1, &[&chat], "…").unwrap();
    asked.opened_at = time("14:20");
    asked.answer = option.map(|option| Answer {
        option: Name::new(option).unwrap(),
        by: Login::parse("alice").unwrap(),
        at: time("14:30"),
    });
    (id, asked)
}

/// The part of its life in which another version is tried beside the one that
/// serves, of which the status says `serves`.
fn another_version(life: &mut Life, serves: &str) {
    let lab = Name::new("lab").unwrap();
    let mut record = record(ModelPhase::Serving);
    let mut model = record.platforms[&lab].models[0].clone();
    let workload = model.workload();
    let mut version = model.versions[0].clone();
    version.max_model_len = 16_384;
    version.phase = ModelPhase::Fetching;
    version.weight = 0;
    version.replicas = 1;
    version.id = version.computed_id();
    let id = version.id.clone();
    model.versions.push(version);

    // One line says both: what serves, and how far the next version is.
    let both = |words: String| {
        let mut said = Words::default();
        said.serves(workload.clone(), serves.to_owned());
        said.tries(workload.clone(), &id);
        said.insert(workload.clone(), words);
        said.get(&workload).unwrap()
    };
    let next = |words: String| {
        let said = both(words);
        let said = said.strip_prefix(serves).unwrap();
        said.strip_prefix(". ").unwrap().to_owned()
    };
    let mut sayings = beside::sayings(&lab, &model).into_iter();
    for (title, said) in sayings.by_ref().take(3) {
        life.part(title);
        for (n, words) in said.into_iter().enumerate() {
            life.says(&if n == 0 { both(words) } else { next(words) });
        }
    }

    life.part("The new version is fetched, started and proven");
    for phase in [ModelPhase::Fetching, ModelPhase::Proving] {
        model.versions[1].phase = phase;
        life.says(&beside::by_the_record(&record, &model).unwrap());
    }
    life.says(&next(Step::Starts.now(&lab, Some("#12"))));
    life.says(&next(ready(&lab)));
    for does in [Does::Asks, Does::Renews, Does::Counts, Does::Opens] {
        life.says(&next(Step::Proof(does).now(&lab, Some("#12"))));
    }

    life.part("The new version is not proven");
    for step in [
        Step::Stops,
        Step::Proof(Does::Misses),
        Step::Proof(Does::Unmeasured),
        Step::Proof(Does::Never),
    ] {
        life.says(&next(step.now(&lab, Some("#12"))));
    }
    let view = model.only(&id).unwrap();
    let older = model.versions[0].id.clone();
    let file = record.workloads[&workload].workload.clone();
    let proven = proven_of(&view, &view.versions[0], &file).unwrap();
    let (asked, question) = {
        let about = asked::About {
            record: &record,
            cluster: &lab,
            charter: &record.charters[&lab],
            model: &view,
            version: &view.versions[0],
            file: &file,
            number: 1,
            of: &proven,
            serves: Some(&older),
        };
        let ends = asked::Ends::Untold("the load generator was held up".to_owned());
        about.after(&ends, None).unwrap()
    };
    life.says(&question.question);
    for option in &question.options {
        life.says(&format!(
            "{}: {} {}",
            option.id, option.summary, option.cost
        ));
    }
    life.says(&question.fallback);
    let mut left = question.clone();
    left.answer = Some(Answer {
        option: Name::new("leave").unwrap(),
        by: Login::parse("alice").unwrap(),
        at: time("14:30"),
    });
    for question in [question, left] {
        record.decisions.insert(asked.clone(), question);
        life.says(&beside::declined(&record, &lab, &view, &file, "image").unwrap());
    }

    let (title, said) = sayings.next().unwrap();
    life.part(title);
    for words in said {
        life.says(&words);
    }
}

#[test]
fn the_life_of_a_model() {
    let lab = Name::new("lab").unwrap();
    let mut life = Life {
        said: String::new(),
    };
    let by_record = |record: &Snapshot| {
        let workload = record.workloads.keys().next().unwrap();
        by_the_record(record, &lab, workload).unwrap()
    };

    life.part("It is declared");
    let mut before = record(ModelPhase::Fetching);
    let workload = before.workloads.keys().next().unwrap().clone();
    before.workloads.clear();
    let open = OpenWorkload {
        workload,
        change: 7,
        drafted: true,
        waits: None,
        said: None,
        card: Vec::new(),
        agent: false,
        kind: Some(tenir_record::charter::WorkloadType::Model),
    };
    for view in workload_views(&before, &lab, &[open], &[]) {
        assert_eq!(view.state, WorkloadState::Proposed);
        life.says(&view.because);
    }

    life.part("It is accepted, and placed");
    let mut accepted = record(ModelPhase::Fetching);
    accepted
        .platforms
        .values_mut()
        .next()
        .unwrap()
        .models
        .clear();
    life.says(&by_record(&accepted));
    life.step(Step::Places);
    life.step(Step::PlacesAgain);

    life.part("Its files are fetched, and its server starts");
    let phase = |phase| by_record(&record(phase));
    life.says(&phase(ModelPhase::Fetching));
    life.step(Step::Starts);
    life.says(&phase(ModelPhase::Proving));
    life.step(Step::Stops);
    life.step(Step::StartsAgain);
    for stopped in [true, false] {
        life.step(Step::Follows { stopped });
    }

    life.part("It is proven");
    life.says(&ready(&lab));
    for does in [
        Does::Asks,
        Does::Renews,
        Does::Counts,
        Does::Misses,
        Does::Untold,
        Does::Never,
        Does::Opens,
    ] {
        life.step(Step::Proof(does));
    }
    let serving = record(ModelPhase::Serving);
    let model = &serving.platforms[&lab].models[0];
    life.says(&just_opened(&lab, model));

    life.part("It serves");
    life.says(&by_record(&serving));
    // What a keeper holds that looked at all of it.
    let looked = |now: Hour, hours: &[Hour]| {
        let classes = now.classes.iter().map(|of| &of.class);
        let told = classes.filter(|class| now.says(class).is_some());
        Looked {
            told: told.map(|class| (class.clone(), now.clone())).collect(),
            now: Ok(now),
            hours: hours
                .iter()
                .map(|hour| (hour.to, Ok(hour.clone())))
                .collect(),
            whole: true,
        }
    };
    let before = [kept("13:00", "14:00"), kept("12:00", "13:00")];
    let says = |now| line(&looked(now, &before), &[], false);
    let well = looked(kept("13:50", "14:50"), &before);
    life.says(&line(&well, &[], false));
    life.says(&shown(&well, &[], false, None, true).1);
    let hole = Hole {
        of: Pods::Routers,
        from: time("14:10"),
        to: time("14:25"),
    };
    for (calls, verdict) in [
        (1_204, Verdict::Left(37)),
        (12, Verdict::TooFew),
        (0, Verdict::TooFew),
        (1_204, Verdict::TooClose(vec![Target::First])),
        (1_204, Verdict::BrokeOff(21)),
        (1_204, Verdict::Past(40)),
        (1_204, Verdict::Unseen(hole)),
    ] {
        life.says(&says(now(calls, verdict)));
    }
    // It has just opened.
    let opened = Hour {
        classes: vec![
            class("chat", 0, [just(0); 2], Some(Verdict::TooFew)),
            class("documents", 0, [just(0); 2], Some(Verdict::TooFew)),
            class("batch", 0, [just(0); 2], None),
        ],
        door: None,
        ..now(0, Verdict::TooFew)
    };
    let opened = |from| Hour {
        from: time(from),
        ..opened.clone()
    };
    life.says(&line(&looked(opened("14:29"), &[]), &[], false));
    // Whether somebody called in its first minutes is not known any more.
    life.says(&line(&looked(opened("13:50"), &[]), &[], false));
    let few = || now(12, Verdict::TooFew);
    life.says(&line(&looked(few(), &[]), &[], false));
    let first = Looked {
        whole: false,
        ..looked(few(), &[])
    };
    life.says(&line(&first, &[], false));
    // Its file asks for another caller by now, and then for another name too.
    let record = record(ModelPhase::Serving);
    let model = &record.platforms[&Name::new("lab").unwrap()].models[0];
    let mut file = record.workloads[&model.workload()].workload.clone();
    let other = Caller::parse("pod:elsewhere/web").unwrap();
    let other_name = Some(Name::new("helper").unwrap());
    for name in [None, other_name] {
        let of = file.model.as_mut().unwrap();
        of.callers = vec![other.clone()];
        if name.is_some() {
            of.name = name;
        }
        let asks = of_its_file(model, &file);
        life.says(&shown(&well, &[], false, asks, false).0);
    }

    life.part("A promise is not kept");
    let slow = [missed("13:00", "14:00"), missed("12:00", "13:00")];
    let once = looked(missed("13:50", "14:50"), &before);
    life.says(&line(&once, &[], false));
    life.says(&shown(&once, &[], false, None, true).1);
    for stood in [Stood::No, Stood::Unknown] {
        let went = Hour {
            stood,
            ..missed("13:50", "14:50")
        };
        life.says(&says(went));
    }
    // Hour after hour.
    let again = |stood| {
        let of = |hour: &Hour| Hour {
            stood,
            ..hour.clone()
        };
        let mut hours: Vec<Hour> = slow.iter().map(of).collect();
        hours.push(kept("11:00", "12:00"));
        looked(of(&missed("13:50", "14:50")), &hours)
    };
    for stood in [Stood::No, Stood::Unknown] {
        life.says(&line(&again(stood), &[], false));
    }
    let gone = Looked {
        now: Err(Blind {
            since: Some(time("14:20")),
            why: Why::NoRouter("support-assistant-fa78ff25".to_owned()),
        }),
        ..again(Stood::No)
    };
    life.says(&line(&gone, &[], false));
    life.says(&line(
        &looked(few(), &[slow[0].clone(), before[1].clone()]),
        &[],
        false,
    ));
    let since = [slow[0].clone(), slow[1].clone(), kept("11:00", "12:00")];
    let twice = looked(missed("13:50", "14:50"), &since);
    let asked = [question(model, None)];
    for (step, line) in [
        (Step::AsksTeam, line(&twice, &[], true)),
        (Step::TakesBack, line(&well, &asked, true)),
    ] {
        life.says(&format!("{line}. {}", step.now(&lab, Some("#12"))));
        life.says(&format!("{line}. {}", step.closed(&lab, 12)));
    }
    life.says(&line(&twice, &asked, false));
    life.says(&line(&looked(few(), &[]), &asked, false));
    life.says(&line(&well, &asked, false));
    for option in &asked[0].1.options {
        life.says(&format!(
            "{}: {} {}",
            option.id, option.summary, option.cost
        ));
        let answered = [question(model, Some(option.id.as_str()))];
        life.says(&line(&twice, &answered, false));
    }

    life.part("Tenir cannot see");
    let address = "http://prometheus.monitoring.svc:9090".to_owned();
    let model_of = "support-assistant-fa78ff25".to_owned();
    let blind = |why: Why, last: Looked, since| Looked {
        now: Err(Blind {
            since: Some(time(since)),
            why,
        }),
        ..last
    };
    let nothing = || Why::NoAnswer {
        address: address.clone(),
        why: "none came within 10 seconds".into(),
        detail: String::new(),
    };
    for why in [
        nothing(),
        Why::LetsNobodyIn {
            address: address.clone(),
            status: 401,
        },
        Why::Error("too many samples".into()),
        Why::InPart("a store is away".into()),
        Why::NoSense("counts of a router that do not fit each other".into()),
        Why::NoRouter(model_of.clone()),
        Why::RouterFails(model_of),
        Why::NotCounted(300),
        Why::NotKept("llm_d_epp_request_running"),
    ] {
        let last = looked(kept("13:20", "14:20"), &before);
        life.says(&line(&blind(why, last, "14:20"), &[], false));
    }
    let long = looked(kept("12:20", "13:20"), &before[1..]);
    life.says(&line(&blind(nothing(), long, "13:20"), &[], false));
    let last = || looked(missed("13:20", "14:20"), &slow);
    life.says(&line(&blind(nothing(), last(), "14:20"), &[], false));
    life.says(&line(&blind(nothing(), last(), "14:20"), &asked, false));
    let none = Looked {
        told: Vec::new(),
        hours: Vec::new(),
        whole: false,
        ..last()
    };
    life.says(&line(&blind(nothing(), none.clone(), "14:20"), &[], false));
    let never = Looked {
        now: Err(Blind {
            since: None,
            why: nothing(),
        }),
        ..none
    };
    life.says(&line(&never, &[], false));

    another_version(&mut life, &shown(&well, &[], false, None, false).0);

    life.part("It is retired");
    life.step(Step::TakesOff);

    let of = asked::withdrawn(&serving, &lab, &model.workload(), "");
    assert!(of.is_empty());
    // Whoever reads this never heard of what is inside.
    for line in life.said.lines() {
        for word in ["histogram", "verdict", "scrape", "window", "router"] {
            assert!(!line.contains(word), "{word}: {line}");
        }
    }
    insta::assert_snapshot!(life.said.trim());
}
