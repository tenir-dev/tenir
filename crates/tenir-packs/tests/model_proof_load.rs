// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a proof sends for each class of a model: how many requests over how
//! long, what that costs, and the configuration of inference-perf that sends
//! them. Nothing here sends anything.

#![allow(clippy::cast_precision_loss)]

use std::path::Path;

use serde_json::{Value, json};
use tenir_packs::render::model_proof::load::{
    ANSWERS_LONG, CLASSES_MOST, Here, JOB_SECONDS_MOST, MEMORY, RATE_MOST, REQUESTS_ENOUGH,
    REQUESTS_LEAST, REQUESTS_MOST, STAGE_SECONDS_LEAST, STAGE_SECONDS_MOST, STAGES,
    TALKS_IN_FLIGHT, configuration, left_out, micros, proven, unprovable,
};
use tenir_packs::render::model_proof::{Plan, TOGETHER};
use tenir_record::model::{ModelPhase, ModelVersion, PlacedModel};
use tenir_record::traffic::{CLASS_NAME_MAX, PlacedClass, Traffic};
use tenir_record::{Name, Snapshot};

/// The second model of the fixture `models` with these classes, as its
/// accepted file and its entry in `platform.yaml` have them.
fn model(classes: &str) -> (PlacedModel, Traffic) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/packs/models");
    let (record, errors) = Snapshot::from_dir(&root).expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    let traffic: Traffic = serde_saphyr::from_str(classes).unwrap();
    let mut model = record.platforms[&Name::new("lab").unwrap()].models[1].clone();
    model.classes = traffic
        .iter()
        .map(|(name, class)| PlacedClass {
            name: name.clone(),
            promise: class.promise.clone(),
        })
        .collect();
    (model, traffic)
}

fn plans(classes: &str) -> Result<Vec<Plan>, String> {
    let (model, traffic) = model(classes);
    Plan::all(&model, &model.versions[0], &traffic, 1)
}

/// The three classes that the documentation gives a model.
const THREE: &str = "
chat:
  shape: { prompt: 2300, sharedPrefix: 2000, output: 250, turns: 8, gap: 60s }
  slo: { ttft: 1s, tpot: 50ms, goodput: 99% }
documents:
  shape: { prompt: 30000-100000, output: 300 }
  slo: { ttft: 5s, tpot: 80ms, goodput: 95% }
batch:
  shape: { prompt: 1500, sharedPrefix: 400, output: 120 }
  sheddable: true
";

/// What comes out for each kind of promise. The time is that of a proof whose
/// every stage runs, and the GPU-hours are those of a version of one GPU: a
/// proof that finds the version's limit sooner costs less.
#[test]
fn what_each_promise_is_sent_and_costs() {
    let cases = [
        (
            "a short promise",
            "{ a: { shape: { prompt: 500, output: 50 }, slo: { ttft: 300ms, tpot: 20ms, goodput: 99% } } }",
        ),
        (
            "a long promise",
            "{ a: { shape: { prompt: 100000, output: 4000 }, slo: { ttft: 30s, tpot: 100ms, goodput: 95% } } }",
        ),
        (
            "an answer of a minute",
            "{ a: { shape: { prompt: 8000, output: 1000 }, slo: { ttft: 10s, tpot: 50ms, goodput: 90% } } }",
        ),
        (
            "an answer of forty minutes",
            "{ a: { shape: { prompt: 8000, output: 24000 }, slo: { ttft: 10s, tpot: 100ms, goodput: 90% } } }",
        ),
        (
            "a thousand answers a minute",
            "{ a: { shape: { prompt: 200, output: 1 }, slo: { ttft: 60ms, tpot: 20ms, goodput: 99% } } }",
        ),
        (
            "a strict promise",
            "{ a: { shape: { prompt: 500, output: 50 }, slo: { ttft: 300ms, tpot: 20ms, goodput: 99.9% } } }",
        ),
        (
            "a promise without a miss",
            "{ a: { shape: { prompt: 500, output: 50 }, slo: { ttft: 300ms, tpot: 20ms, goodput: 100% } } }",
        ),
        (
            "a strict promise on long prompts",
            "{ a: { shape: { prompt: 128000, output: 50 }, slo: { ttft: 10s, tpot: 20ms, goodput: 99.9% } } }",
        ),
        (
            "a conversation with long pauses",
            "{ a: { shape: { prompt: 2300, output: 250, turns: 8, gap: 10m }, slo: { ttft: 1s, tpot: 50ms, goodput: 99% } } }",
        ),
        (
            "short answers beside long ones",
            "{ short: { shape: { prompt: 200, output: 1 }, slo: { ttft: 60ms, tpot: 20ms, goodput: 99% } }, long: { shape: { prompt: 8000, output: 1000 }, slo: { ttft: 10s, tpot: 50ms, goodput: 90% } } }",
        ),
        ("three classes", THREE),
    ];
    let mut table = String::from(
        "class          stages  the lowest stage                            in flight  the last stage                              in flight  ktokens the time  GPU-hours\n",
    );
    for (what, classes) in cases {
        table.push_str(&format!("{what}\n"));
        let (model, _) = model(classes);
        for plan in plans(classes).unwrap() {
            assert!(plan.seconds() <= plan.most_seconds(), "{plan:#?}");
            assert!(plan.most_seconds() <= JOB_SECONDS_MOST);
            for class in &plan.classes {
                assert!(class.stages.iter().all(|s| s.requests <= REQUESTS_MOST));
                let (first, last) = (&class.stages[0], class.stages.last().unwrap());
                let sent = |stage: &tenir_packs::render::model_proof::load::Stage| {
                    let talks = stage
                        .talks
                        .map_or(String::new(), |t| format!(" in {t} talks"));
                    let rate = stage.requests as f64 * 60.0 / stage.seconds as f64;
                    let digits = if rate < 1.0 { 2 } else { 1 };
                    let rate = format!("{rate:.digits$}");
                    let of = stage
                        .enough
                        .map_or(String::new(), |enough| format!(" of {enough}"));
                    format!(
                        "{}{of} in {}s{talks}, {rate}/min",
                        stage.requests, stage.seconds
                    )
                };
                let flight = |stage: &tenir_packs::render::model_proof::load::Stage| {
                    format!("{}.{:02}", stage.flight / 100, stage.flight % 100)
                };
                let mix = plan.alone.is_none();
                table.push_str(&format!(
                    "{:<15}{:<8}{:<44}{:<11}{:<44}{:<11}{:<8}{:<10}{:.2}\n",
                    format!("{}{}", if mix { "+ " } else { "  " }, class.name),
                    class.stages.len(),
                    sent(first),
                    flight(first),
                    if class.stages.len() == 1 {
                        "the same".to_owned()
                    } else {
                        sent(last)
                    },
                    flight(last),
                    // The prompts of all its stages, in thousands of tokens.
                    class.stages.iter().map(|s| s.tokens).sum::<u64>() / 1_000,
                    format!(
                        "{}h {:02}m",
                        plan.seconds() / 3_600,
                        plan.seconds() % 3_600 / 60
                    ),
                    { plan.gpu_seconds(&model.versions[0]) as f64 / 3_600.0 },
                ));
            }
        }
    }
    insta::assert_snapshot!(table);
}

/// Every stage of every class has as many requests as its promise needs to be
/// judged, or says that no more fit into its hour. It lasts long enough, and
/// sends twice the load of the one before. The first has one answer in flight,
/// and no process is asked for more than it can send.
#[test]
fn every_stage_is_worth_judging() {
    for output in [1_u32, 2, 40, 300, 4_000, 20_000] {
        for ttft in ["50ms", "1s", "30s"] {
            for tpot in ["5ms", "100ms"] {
                for goodput in ["50%", "99%", "99.95%"] {
                    for talk in ["", ", turns: 2, gap: 1s", ", turns: 20, gap: 10m"] {
                        let class = format!(
                            "{{ a: {{ shape: {{ prompt: 500, output: {output}{talk} }}, slo: {{ ttft: {ttft}, tpot: {tpot}, goodput: {goodput} }} }} }}"
                        );
                        let plans = match plans(&class) {
                            Ok(plans) => plans,
                            Err(why) => {
                                assert!(why.contains("more than an hour"), "{class}: {why}");
                                continue;
                            }
                        };
                        assert_eq!(plans.len(), 1, "{class}");
                        assert!(plans[0].most_seconds() <= JOB_SECONDS_MOST);
                        let sent = &plans[0].classes[0];
                        let slo = sent.traffic.promise.slo().unwrap();
                        let answer = slo.ttft.micros() + u64::from(output - 1) * slo.tpot.micros();
                        assert!((1..=STAGES).contains(&sent.stages.len()), "{class}");
                        let misses = 10_000 - u64::from(slo.goodput.hundredths());
                        let turns = sent.traffic.shape.conversation.as_ref();
                        let turns = turns.map_or(1, |c| u64::from(c.turns));
                        let lowest = sent.stages[0].flight;
                        if turns > 1 {
                            assert!(lowest <= TALKS_IN_FLIGHT * 100 + 1, "{class}: {lowest}");
                        } else if RATE_MOST * answer >= 1_000_000 {
                            // To a hundredth, or to the second that it ends in.
                            assert!((98..=100).contains(&lowest), "{class}: {lowest}");
                        }
                        for stage in &sent.stages {
                            if let Some(enough) = stage.enough {
                                assert!(stage.requests < enough, "{class}: {stage:?}");
                                // One more would not fit into the hour, or
                                // into the memory of the load generator.
                                let more = stage.requests + turns;
                                let time = more * answer * 100 / stage.flight;
                                let output = u64::from(output);
                                let each = output * 500 + (500 + (turns - 1) * output / 2) * 80;
                                assert!(
                                    time >= STAGE_SECONDS_MOST * 990_000
                                        || more * each + 700_000_000 >= MEMORY,
                                    "{class}: {stage:?}"
                                );
                            } else {
                                assert!(stage.requests >= REQUESTS_LEAST, "{class}");
                                assert!(
                                    stage.requests * misses >= 10_000
                                        || stage.requests >= REQUESTS_ENOUGH,
                                    "{class}: {stage:?}"
                                );
                            }
                            assert!(stage.seconds <= STAGE_SECONDS_MOST, "{class}: {stage:?}");
                            assert!(stage.requests <= REQUESTS_MOST, "{class}: {stage:?}");
                            assert!(stage.seconds >= STAGE_SECONDS_LEAST, "{class}");
                            assert!(
                                stage.enough.is_some()
                                    || stage.seconds * 1_000_000
                                        >= (ANSWERS_LONG * answer).min(3_600_000_000),
                                "{class}: {stage:?}"
                            );
                            assert!(
                                stage.requests <= RATE_MOST * stage.seconds + 20,
                                "{class}: {stage:?}"
                            );
                            assert!(stage.within * 1_000_000 > answer, "{class}: {stage:?}");
                            assert_eq!(
                                stage.talks.map(|t| t * u64::from(
                                    sent.traffic.shape.conversation.as_ref().unwrap().turns
                                )),
                                stage.talks.map(|_| stage.requests)
                            );
                        }
                        let rates: Vec<f64> = sent
                            .stages
                            .iter()
                            .map(|s| s.requests as f64 / s.seconds as f64)
                            .collect();
                        for two in rates.windows(2) {
                            assert!(
                                (1.9..2.1).contains(&(two[1] / two[0])),
                                "{class}: {rates:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}

/// The lowest stage has one answer in flight whatever its length, and takes an
/// hour at most: with the longest answers, on as many requests as fit.
#[test]
fn the_lowest_stage_takes_an_hour_at_most() {
    let lowest = |output: u32| {
        let class = format!(
            "{{ a: {{ shape: {{ prompt: 500, output: {output} }}, slo: {{ ttft: 1s, tpot: 100ms, goodput: 99% }} }} }}"
        );
        plans(&class).unwrap()[0].classes[0].stages[0]
    };
    let told = |output| {
        let stage = lowest(output);
        (stage.requests, stage.enough, stage.seconds, stage.flight)
    };
    assert_eq!(told(1), (100, None, 100, 100));
    assert_eq!(told(91), (100, None, 1_000, 100));
    assert_eq!(told(341), (100, None, 3_500, 100));
    assert_eq!(told(991), (36, Some(100), 3_600, 100));
    // An answer of an hour, of which one fits.
    assert_eq!(told(35_991), (1, Some(100), 3_600, 100));
    // One of 34 minutes: a second would end after the hour.
    assert_eq!(told(20_001), (1, Some(100), 2_001, 100));
}

/// The turns of a conversation may be given up one after another, and the
/// limit of the stage and of the Job has room for it.
#[test]
fn a_conversation_has_the_time_for_turns_that_never_end() {
    let plan = plans(THREE).unwrap().remove(0);
    let stage = plan.classes[0].stages[0];
    let turns = stage.requests / stage.talks.unwrap();
    assert_eq!(turns, 8);
    assert!(plan.stage_most_seconds(0) >= stage.seconds + turns * stage.within);
    assert!(plan.most_seconds() >= plan.stage_most_seconds(0));
}

/// Making long prompts takes its time, which is in what a proof takes and in
/// what it may take at most.
#[test]
fn the_time_for_making_prompts_counts() {
    let plan = |prompt: u32| {
        let class = format!(
            "{{ a: {{ shape: {{ prompt: {prompt}, output: 50 }}, slo: {{ ttft: 1s, tpot: 20ms, goodput: 99% }} }} }}"
        );
        plans(&class).unwrap().remove(0)
    };
    let (short, long) = (plan(100), plan(30_000));
    let stage = |plan: &Plan| plan.classes[0].stages[0];
    assert_eq!(stage(&short).requests, stage(&long).requests);
    assert_eq!(stage(&long).tokens, 3_000_000);
    assert_eq!(
        long.stage_most_seconds(0) - short.stage_most_seconds(0),
        299
    );
    let mut one = long.clone();
    one.classes[0].stages.truncate(1);
    let mut other = short;
    other.classes[0].stages.truncate(1);
    assert_eq!(one.seconds() - other.seconds(), 50);
    // All classes make theirs on one processor, and none sends before all
    // have made theirs.
    let together = plans(THREE).unwrap().remove(3);
    let tokens: u64 = together.at(0).map(|(_, s)| s.tokens).sum();
    assert!(together.stage_most_seconds(0) >= tokens / 10_000);
    // That is the time in which its processes have to be ready, and what is
    // left of the stage's is for sending.
    assert!(together.ready_within(0) >= tokens / 10_000);
    let sent = together
        .at(0)
        .map(|(_, stage)| stage.seconds)
        .max()
        .unwrap();
    assert!(together.stage_most_seconds(0) >= together.ready_within(0) + sent);
}

/// A class that promises nothing and cannot be sent is left out, with the
/// reason, and the others are proven. One with a promise stops the proof.
#[test]
fn a_class_that_promises_nothing_stops_no_proof() {
    let chat = "chat: { shape: { prompt: 500, output: 50 }, slo: { ttft: 1s, tpot: 100ms, goodput: 99% } }";
    let long = "essay: { shape: { prompt: 500, output: 100000 }, sheddable: true }";
    let classes = format!("{{ {chat}, {long} }}");
    let names = |plans: &[Plan]| -> Vec<Vec<String>> {
        let of = |p: &Plan| p.classes.iter().map(|c| c.name.to_string()).collect();
        plans.iter().map(of).collect()
    };
    // The gate asks for the run of all classes of a model with two, so there
    // is one.
    assert_eq!(names(&plans(&classes).unwrap()), [["chat"], ["chat"]]);
    let (placed, traffic) = model(&classes);
    let left = left_out(&placed, &traffic).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].class.as_str(), "essay");
    assert!(left[0].why.contains("more than an hour"), "{}", left[0].why);

    // The load generator has the memory for as many classes at once as may
    // have a promise. Those that have one come first.
    let more: Vec<String> = (0..CLASSES_MOST + 2)
        .map(|n| format!("a{n}: {{ shape: {{ prompt: 500, output: 50 }}, sheddable: true }}"))
        .collect();
    let (placed, traffic) = model(&format!("{{ {}, {chat} }}", more.join(", ")));
    let left = left_out(&placed, &traffic).unwrap();
    assert_eq!(left.len(), 3);
    assert!(left.iter().all(|l| l.class.as_str() != "chat"));
    let all = Plan::all(&placed, &placed.versions[0], &traffic, 1).unwrap();
    assert_eq!(all.last().unwrap().classes.len(), CLASSES_MOST);
    assert_eq!(all.len(), CLASSES_MOST + 1);
}

/// One conversation that is larger than the load generator's memory would end
/// it, and take what the other classes measured with it.
#[test]
fn a_conversation_that_does_not_fit_is_not_sent() {
    let shape = "shape: { prompt: 200000, sharedPrefix: 1000, output: 10, turns: 100, gap: 1s }";
    let slo = "slo: { ttft: 1s, tpot: 10ms, goodput: 99% }";
    let why = plans(&format!("{{ talk: {{ {shape}, {slo} }} }}")).unwrap_err();
    assert!(
        why.starts_with("one conversation of the class talk takes ")
            && why.contains(" MB of the load generator's memory, and it has "),
        "{why}"
    );
    let chat = "chat: { shape: { prompt: 500, output: 50 }, slo: { ttft: 1s, tpot: 100ms, goodput: 99% } }";
    let (placed, traffic) = model(&format!(
        "{{ {chat}, talk: {{ {shape}, sheddable: true }} }}"
    ));
    let left = left_out(&placed, &traffic).unwrap();
    assert_eq!(left.len(), 1);
    assert!(
        left[0]
            .why
            .starts_with("one conversation of the class talk takes "),
        "{}",
        left[0].why
    );
    let all = Plan::all(&placed, &placed.versions[0], &traffic, 1).unwrap();
    assert!(all.iter().all(|plan| plan.classes.len() == 1));
}

/// What cannot be proven says why, and what somebody can do about it.
#[test]
fn a_class_that_takes_hours_has_no_proof() {
    let why = |classes: &str| {
        let traffic: Traffic = serde_saphyr::from_str(classes).unwrap();
        let why = plans(classes).unwrap_err();
        // The card, the gate and the keeper say the same before a proof.
        assert_eq!(unprovable(&traffic).unwrap().why, why);
        why
    };
    assert_eq!(unprovable(&serde_saphyr::from_str(THREE).unwrap()), None);
    assert_eq!(
        why(
            "{ essay: { shape: { prompt: 500, output: 100000 }, slo: { ttft: 1s, tpot: 100ms, goodput: 99% } } }"
        ),
        "an answer of the class essay takes up to 2h 46m and keeps its promise, and a proof sends no class whose answers take more than an hour"
    );
    assert_eq!(
        why(
            "{ talk: { shape: { prompt: 500, output: 1000, turns: 50, gap: 1s }, slo: { ttft: 1s, tpot: 100ms, goodput: 99% } } }"
        ),
        "a conversation of the class talk takes up to 1h 24m without a pause and keeps its promise, and a proof sends no conversation that takes more than an hour"
    );
    let (mut placed, traffic) = model(THREE);
    let version = placed.versions[0].clone();
    placed.classes[0].name = Name::new("other").unwrap();
    assert_eq!(
        Plan::all(&placed, &version, &traffic, 1).unwrap_err(),
        "the accepted file has no class other, and the model has"
    );
    let (mut placed, traffic) = model(THREE);
    placed.classes[0].promise = placed.classes[1].promise.clone();
    assert_eq!(
        Plan::all(&placed, &version, &traffic, 1).unwrap_err(),
        "the accepted file promises something else for the class chat than the model's entry"
    );
}

/// The Jobs of a proof: each class alone, then all of them. A model with one
/// class has no second kind, and a class that promises nothing one stage.
#[test]
fn each_class_alone_and_then_all_together() {
    let three = plans(THREE).unwrap();
    let alone: Vec<Option<&str>> = three
        .iter()
        .map(|p| p.alone.as_ref().map(Name::as_str))
        .collect();
    assert_eq!(
        alone,
        [Some("chat"), Some("documents"), Some("batch"), None]
    );
    let together = &three[3];
    assert_eq!(together.stages(), 1);
    // All are sent for the same time, each at its own lowest load.
    let seconds: Vec<u64> = together.at(0).map(|(_, s)| s.seconds).collect();
    let longest = three[..3]
        .iter()
        .map(|p| p.classes[0].stages[0].seconds)
        .max();
    for (seconds, plan) in seconds.iter().zip(&three) {
        assert!(
            seconds.abs_diff(longest.unwrap()) <= longest.unwrap() / 20,
            "{seconds} {plan:#?}"
        );
    }
    assert_eq!(three[2].stages(), 1);
    assert!(three[0].stages() > 1 && three[1].stages() > 1);
    let one = plans(
        "{ a: { shape: { prompt: 5, output: 5 }, slo: { ttft: 1s, tpot: 50ms, goodput: 99% } } }",
    );
    assert_eq!(one.unwrap().len(), 1);
    // No class can have the name of that step.
    assert!(TOGETHER.len() > CLASS_NAME_MAX);
    assert!(Name::new(TOGETHER).is_ok());
}

/// A plan is what its Job is told, and comes out of JSON as it went in.
#[test]
fn a_plan_is_read_as_it_is_written() {
    for plan in plans(THREE).unwrap() {
        let text = serde_json::to_string(&plan).unwrap();
        assert_eq!(serde_json::from_str::<Plan>(&text).unwrap(), plan);
        // The longest that a model can have fits into a command's argument.
        assert!(text.len() < 10_000);
    }
}

/// What a proof is of changes with every setting of the version, with its
/// copies, and with what a class promises or looks like. It does not change
/// with how far the version has come.
#[test]
fn a_proof_is_of_these_settings_and_classes() {
    let (placed, traffic) = model(THREE);
    let of = |edit: &dyn Fn(&mut ModelVersion)| {
        let mut version = placed.versions[0].clone();
        edit(&mut version);
        proven(&placed, &version, &traffic).unwrap()
    };
    let first = of(&|_| {});
    assert!(first.starts_with("sha256:") && first.len() == 71, "{first}");
    assert_eq!(of(&|v| v.weight = 10), first);
    for phase in [
        ModelPhase::Fetching,
        ModelPhase::Serving,
        ModelPhase::Leaving,
    ] {
        assert_eq!(of(&|v| v.phase = phase), first);
    }

    // Every setting that a version has, by its name in the file.
    let version = serde_json::to_value(&placed.versions[0]).unwrap();
    let with = |key: &str, value: Value| {
        let mut version = version.clone();
        version[key] = value;
        let version: ModelVersion = serde_json::from_value(version).unwrap();
        proven(&placed, &version, &traffic).unwrap()
    };
    let others = [
        ("id", json!("00000000")),
        ("source", json!("s3://acme-models/other")),
        ("gpu", json!({ "type": "nvidia-l4", "count": 2 })),
        ("maxModelLen", json!(1_024)),
        ("router", json!("cacheAware")),
        ("cpuTier", json!("60Gi")),
        ("kvCache", json!("fp8")),
        ("mtp", json!(1)),
        ("replicas", json!(3)),
    ];
    let mut seen = vec![first.clone()];
    for (key, value) in others {
        let of = with(key, value);
        assert!(!seen.contains(&of), "{key}");
        seen.push(of);
    }

    for edited in [
        THREE.replace("ttft: 1s", "ttft: 2s"),
        THREE.replace("99%", "98%"),
        THREE.replace("prompt: 1500", "prompt: 1501"),
        THREE.replace("gap: 60s", "gap: 61s"),
        THREE.replace("batch:", "lots:"),
    ] {
        let (placed, traffic) = model(&edited);
        let of = proven(&placed, &placed.versions[0], &traffic).unwrap();
        assert!(!seen.contains(&of), "{edited}");
        seen.push(of);
    }
    let mut renamed = placed.clone();
    renamed.served_name = Name::new("other").unwrap();
    assert!(!seen.contains(&proven(&renamed, &renamed.versions[0], &traffic).unwrap()));
    // It does not change by itself from one release of Tenir to the next
    // while a proof runs. One that changes it starts such proofs again.
    insta::assert_snapshot!(first);
}

const HERE: Here<'static> = Here {
    path: "/support/triage@9667cf89",
    token: "the-token",
    tokenizer: "/tokenizer",
    reports: "/proof/0/chat",
    start: "one",
};

/// What inference-perf is told, whole, for a class with a promise.
#[test]
fn the_configuration_of_one_class_at_one_stage() {
    let plans = plans(THREE).unwrap();
    let chat = configuration(&plans[0], "chat", 0, &HERE).unwrap();
    insta::assert_snapshot!(serde_json::to_string_pretty(&chat).unwrap());
    assert_eq!(configuration(&plans[0], "documents", 0, &HERE), None);
    assert_eq!(configuration(&plans[0], "chat", 99, &HERE), None);
}

/// What the prompts are made of, by the shape of the class.
#[test]
fn the_prompts_have_the_shape_of_the_class() {
    let data = |shape: &str| {
        let class =
            format!("{{ a: {{ shape: {shape}, slo: {{ ttft: 1s, tpot: 50ms, goodput: 99% }} }} }}");
        let plans = plans(&class).unwrap();
        let mut data = configuration(&plans[0], "a", 0, &HERE).unwrap()["data"].clone();
        let stage = plans[0].classes[0].stages[0];
        if let Some(shared) = data.get_mut("shared_prefix").and_then(Value::as_object_mut) {
            assert!(shared.remove("seed").unwrap().is_u64());
        }
        (data, stage)
    };
    let fixed = |n: u32| json!({ "type": "fixed", "min": n, "max": n, "mean": f64::from(n) });
    let between = |min: u32, max: u32| {
        let mean = f64::from(min + max) / 2.0;
        json!({ "type": "uniform", "min": min, "max": max, "mean": mean })
    };

    // Every prompt is made before the first is sent. The two tokens that all
    // of them share are what makes their length exact with every tokenizer.
    let (plain, stage) = data("{ prompt: 1000-3000, output: 200 }");
    assert_eq!(
        plain,
        json!({ "type": "shared_prefix", "shared_prefix": {
            "num_groups": 1,
            "num_prompts_per_group": stage.requests,
            "system_prompt_len": 2,
            "question_len": between(998, 2998),
            "output_len": 200,
        } })
    );
    let (short, _) = data("{ prompt: 1-5, output: 200 }");
    assert_eq!(short["shared_prefix"]["system_prompt_len"], 2);
    assert_eq!(short["shared_prefix"]["question_len"], between(1, 3));
    let (shared, stage) = data("{ prompt: 1000-3000, sharedPrefix: 400, output: 200 }");
    assert_eq!(
        shared,
        json!({ "type": "shared_prefix", "shared_prefix": {
            "num_groups": 1,
            "num_prompts_per_group": stage.requests,
            "system_prompt_len": 400,
            "question_len": between(600, 2600),
            "output_len": 200,
        } })
    );
    let (talk, stage) =
        data("{ prompt: 2300, sharedPrefix: 2000, output: 200, turns: 5, gap: 20s }");
    assert_eq!(
        talk,
        json!({ "type": "shared_prefix", "shared_prefix": {
            "num_groups": 1,
            "num_prompts_per_group": stage.talks.unwrap(),
            "system_prompt_len": 2000,
            "question_len": fixed(300),
            "output_len": 200,
            "enable_multi_turn_chat": true,
            "max_model_len": 32_968,
        } })
    );
    // A conversation may fill what the version reads: the generator keeps 200
    // tokens back, and gets them beside.
    let (own, stage) = data("{ prompt: 1000-3000, output: 200, turns: 5, gap: 20s }");
    assert_eq!(
        own,
        json!({ "type": "shared_prefix", "shared_prefix": {
            "num_groups": stage.talks.unwrap(),
            "num_prompts_per_group": 1,
            "system_prompt_len": between(999, 2999),
            "question_len": 1,
            "output_len": 200,
            "enable_multi_turn_chat": true,
            "max_model_len": 32_968,
        } })
    );
}

/// The promise goes to inference-perf in seconds. An answer of one token has no
/// time between two, and a class that promises nothing no limit.
#[test]
fn the_promise_is_what_a_good_request_keeps() {
    let limits = |class: &str| {
        let classes = format!(
            "{{ a: {class}, b: {{ shape: {{ prompt: 5, output: 5 }}, slo: {{ ttft: 1s, tpot: 50ms, goodput: 99% }} }} }}"
        );
        let plans = plans(&classes).unwrap();
        configuration(&plans[0], "a", 0, &HERE).unwrap()["report"]["goodput"]["constraints"].clone()
    };
    let slo = "slo: { ttft: 1500ms, tpot: 35ms, goodput: 99% }";
    assert_eq!(
        limits(&format!("{{ shape: {{ prompt: 5, output: 2 }}, {slo} }}")),
        json!({ "ttft": 1.5, "tpot": 0.035 })
    );
    assert_eq!(
        limits(&format!("{{ shape: {{ prompt: 5, output: 1 }}, {slo} }}")),
        json!({ "ttft": 1.5 })
    );
    assert_eq!(
        limits("{ shape: { prompt: 5, output: 2 }, sheddable: true }"),
        json!({})
    );
}

/// inference-perf sends the whole part of its rate times its seconds. No rate
/// that is written with a rounding makes that one request fewer.
#[test]
fn exactly_the_requests_of_a_stage_are_sent() {
    for (_, classes) in [("", THREE)] {
        for plan in plans(classes).unwrap() {
            for n in 0..plan.stages() {
                for (class, stage) in plan.at(n) {
                    let config = configuration(&plan, class.name.as_str(), n, &HERE).unwrap();
                    let told = &config["load"]["stages"][0];
                    // As it reads them, from the text and to the last digit.
                    let read = |key: &str| told[key].to_string().parse::<f64>().unwrap();
                    let (rate, seconds) = (read("rate"), read("duration"));
                    let requests = stage.requests as f64;
                    assert!(
                        ((rate * seconds).trunc() - requests).abs() < 0.5,
                        "{stage:?}"
                    );
                    assert_eq!(config["load"]["worker_max_concurrency"], stage.requests);
                }
            }
        }
    }
    let mut plan = plans(THREE).unwrap().remove(1);
    for requests in 100..3_000 {
        for seconds in [60, 61, 97, 1_800] {
            let stage = &mut plan.classes[0].stages[0];
            (stage.requests, stage.seconds) = (requests, seconds);
            let config = configuration(&plan, "documents", 0, &HERE).unwrap();
            let rate = config["load"]["stages"][0]["rate"].as_f64().unwrap();
            let (sent, told) = ((rate * seconds as f64).trunc(), requests as f64);
            assert!((sent - told).abs() < 0.5, "{requests} in {seconds}: {rate}");
        }
    }
}

/// Prompts that were sent before are in the server's cache, and would be
/// answered faster than any caller's. So no two processes have one seed, not
/// even where a pod starts the same Job again.
#[test]
fn no_two_processes_send_the_same_prompts() {
    let mut seeds = std::collections::BTreeSet::new();
    let mut processes = 0;
    for start in ["one", "another"] {
        let here = Here { start, ..HERE };
        for plan in plans(THREE).unwrap() {
            for n in 0..plan.stages() {
                for (class, _) in plan.at(n) {
                    let config = configuration(&plan, class.name.as_str(), n, &here).unwrap();
                    let seed = config["load"]["base_seed"].clone();
                    if let Some(shared) = config["data"].get("shared_prefix") {
                        assert_eq!(shared["seed"], seed);
                    }
                    seeds.insert(seed.as_u64().unwrap());
                    processes += 1;
                }
            }
        }
    }
    assert!(processes > 30);
    assert_eq!(seeds.len(), processes);
}

#[test]
fn a_time_is_read_in_millionths() {
    assert_eq!(micros(0.0210), Some(21_000));
    assert_eq!(micros(0.0), Some(0));
    for none in [f64::NAN, f64::INFINITY, -0.5, 1e12] {
        assert_eq!(micros(none), None);
    }
}
