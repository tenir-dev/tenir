// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

mod common;

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use tenir_charter::evaluate::{verdict_as_if_models_were_served, verdict_as_if_served};
use tenir_charter::{Outcome, Report, Request, Revision, Step, verdict_of_steps};
use tenir_packs::Index;
use tenir_packs::render::ArgoCd;
use tenir_record::charter::{Authority, AuthorityClass, WorkloadType};
use tenir_record::{Name, RecordError, Snapshot};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    base: String,
    #[serde(default)]
    head: Option<String>,
    #[serde(default)]
    remove: Vec<String>,
    author: String,
    /// Who pushed to the pull request. Without it, the author alone.
    #[serde(default)]
    pushed: Option<Vec<String>>,
    /// The Git host cannot say who pushed, as for a pull request from a fork.
    #[serde(default, rename = "pushersUnknown")]
    pushers_unknown: bool,
    #[serde(default)]
    approvals: Vec<String>,
    passes: bool,
    expect: Vec<Expect>,
    /// Errors the head must have, each found in part in one error's message.
    /// Without it, the head must at least load without errors.
    #[serde(default)]
    errors: Vec<String>,
    /// The moment the change is judged at. Every case is judged at a fixed
    /// one, so that no verdict turns with the day the tests run.
    #[serde(default = "judged_at")]
    now: String,
    /// The case is about the rules of a model: it is judged as if this build
    /// served one, which only a test can ask for.
    #[serde(default, rename = "modelsServed")]
    models_served: bool,
    /// The same of a service. A case may say both.
    #[serde(default, rename = "servicesServed")]
    services_served: bool,
}

fn judged_at() -> String {
    "2026-11-21T09:00:00Z".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expect {
    change: String,
    outcome: String,
    #[serde(default)]
    from: Option<Vec<String>>,
    #[serde(default)]
    class: Option<String>,
    #[serde(default)]
    why: Option<String>,
}

fn run(name: &str) -> (Case, Report) {
    let dir = common::fixtures().join("gate").join(name);
    let text = std::fs::read_to_string(dir.join("case.yaml")).unwrap();
    let case: Case =
        serde_saphyr::from_str(&text).unwrap_or_else(|e| panic!("{name}/case.yaml: {e}"));
    let base_files = common::read_tree(&common::fixtures().join("records/trees").join(&case.base));
    let mut head_files = base_files.clone();
    for path in &case.remove {
        assert!(
            head_files.remove(path).is_some(),
            "{name}: {path} is not in the base"
        );
    }
    let overlay = common::fixtures()
        .join("gate")
        .join(case.head.as_deref().unwrap_or(name))
        .join("head");
    head_files.extend(common::read_tree(&overlay));
    let (base, base_errors) = Snapshot::from_files(base_files);
    let (head, mut head_errors) = Snapshot::from_files(head_files);
    assert!(base_errors.is_empty(), "{name}: base: {base_errors:#?}");
    assert!(
        head_errors.is_empty() || !case.errors.is_empty(),
        "{name}: head: {head_errors:#?}"
    );
    let packs = Index::builtin().expect("the packs in packs/ load");
    let mismatches = tenir_packs::render::check_change(&base, &head, &packs, &ArgoCd);
    let rendered = mismatches.is_empty();
    head_errors.extend(mismatches.into_iter().map(|m| RecordError {
        path: m.path,
        field: String::new(),
        message: m.message,
    }));
    head_errors.extend(tenir_charter::placements(&base, &head));
    head_errors.extend(tenir_packs::render::agent::back_faults(&base, &head));
    // No commit exists here: the base's commit is the id that a case's head
    // writes for it (fixtures/gate/README.md), as `tenir verify`'s matrix
    // makes it the base's own.
    head_errors.extend(tenir_charter::starts(
        &base,
        &head,
        "0000000000000000000000000000000000000000",
    ));
    let pushers = case
        .pushed
        .clone()
        .unwrap_or_else(|| vec![case.author.clone()]);
    assert!(
        !(case.pushers_unknown && case.pushed.is_some()),
        "{name}: pushed and pushersUnknown"
    );
    let served: Vec<WorkloadType> = [
        (case.models_served, WorkloadType::Model),
        (case.services_served, WorkloadType::Service),
    ]
    .into_iter()
    .filter_map(|(served, kind)| served.then_some(kind))
    .collect();
    let report = verdict_as_if_served(
        Revision {
            snapshot: &base,
            errors: &base_errors,
        },
        Revision {
            snapshot: &head,
            errors: &head_errors,
        },
        Request {
            actor: &case.author,
            pushers: (!case.pushers_unknown).then_some(pushers.as_slice()),
            approvals: &case.approvals,
            rendered,
            now: tenir_record::values::Timestamp::parse(&case.now)
                .unwrap_or_else(|e| panic!("{name}/case.yaml: now: {e}")),
        },
        &packs,
        &served,
    );
    (case, report)
}

fn cases() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(common::fixtures().join("gate"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.join("case.yaml").exists())
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn the_gate_matrix_holds() {
    let names = cases();
    assert!(names.len() >= 20, "the matrix has {} cases", names.len());
    for name in names {
        let (case, report) = run(&name);
        let text = report.to_text();
        assert_eq!(report.passed, case.passes, "{name}: passed\n{text}");
        for error in &case.errors {
            assert!(
                report
                    .errors
                    .iter()
                    .any(|e| e.revision == "head" && e.message.contains(error.as_str())),
                "{name}: no head error says …{error}…\n{text}"
            );
        }

        let by_change: BTreeMap<&str, _> = report
            .verdicts
            .iter()
            .map(|v| (v.change.as_str(), v))
            .collect();
        let expected: BTreeSet<&str> = case.expect.iter().map(|e| e.change.as_str()).collect();
        let got: BTreeSet<&str> = by_change.keys().copied().collect();
        assert_eq!(got, expected, "{name}: the changes\n{text}");

        for e in &case.expect {
            let v = by_change[e.change.as_str()];
            let (kind, whys): (&str, Vec<&str>) = match &v.outcome {
                Outcome::Allowed { why } => ("allowed", vec![why]),
                Outcome::Needs { from } => ("needs", from.iter().map(|r| r.why.as_str()).collect()),
                Outcome::Refused { why } => ("refused", vec![why]),
            };
            assert_eq!(kind, e.outcome, "{name}: {}\n{text}", e.change);
            if let Some(crews) = &e.from {
                let Outcome::Needs { from } = &v.outcome else {
                    unreachable!()
                };
                let got: Vec<&str> = from.iter().map(|r| r.crew.as_str()).collect();
                assert_eq!(&got, crews, "{name}: {}", e.change);
            }
            if let Some(class) = &e.class {
                let got = serde_json::to_value(v.class).unwrap();
                assert_eq!(got.as_str(), Some(class.as_str()), "{name}: {}", e.change);
            }
            if let Some(why) = &e.why {
                assert!(
                    whys.iter().any(|w| w.contains(why.as_str())),
                    "{name}: {} gave {whys:?}, expected …{why}…",
                    e.change
                );
            }
        }
    }
}

#[test]
fn the_report_reads_as_text_and_as_json() {
    let (_, report) = run("needs-ops");
    assert_eq!(
        report.to_text(),
        "tenir verify: failed: 3 of 10 changes are not allowed yet\n\
         author: tenir[bot]; approvals: none\n\
         \n\
         changes:\n  \
           allowed  changelog lab/20261121t090000-ax added: Tenir writes the changelog\n  \
           waiting  component lab/ax installed at 28c414720e32 [platform-install, undo revert]:\n             \
                      approval from ops (avery): authority.platform-install is ask\n  \
           waiting  component lab/ax at step database of its install [platform-install, undo revert]:\n             \
                      approval from ops (avery): authority.platform-install is ask\n  \
           waiting  component lab/ax at step server of its install [platform-install, undo revert]:\n             \
                      approval from ops (avery): authority.platform-install is ask\n  \
           allowed  generated platform/lab/REBUILD.md changed: it is what its sources render to, which the gate checked\n  \
           allowed  generated platform/lab/system/ax/namespace.yaml added: it is what its sources render to, which the gate checked\n  \
           allowed  generated platform/lab/system/ax/network-policy.yaml added: it is what its sources render to, which the gate checked\n  \
           allowed  generated platform/lab/system/ax/postgres.yaml added: it is what its sources render to, which the gate checked\n  \
           allowed  generated platform/lab/system/ax/rbac.yaml added: it is what its sources render to, which the gate checked\n  \
           allowed  generated platform/lab/system/ax/server.yaml added: it is what its sources render to, which the gate checked\n"
    );
    let json: serde_json::Value = serde_json::from_str(&report.to_json()).unwrap();
    assert_eq!(json["passed"], false);
    let install = &json["verdicts"][1];
    assert_eq!(
        install["change"],
        "component lab/ax installed at 28c414720e32"
    );
    assert_eq!(install["class"], "platform-install");
    assert_eq!(install["undo"], "revert");
    assert_eq!(install["outcome"], "needs");
    assert_eq!(install["from"][0]["crew"], "ops");
    assert_eq!(install["from"][0]["members"][0], "avery");
}

#[test]
fn the_charter_is_read_from_the_base_only() {
    // The head of charter-authorises-itself says platform-install: alone;
    // the base says ask, and the base decides.
    let (_, report) = run("charter-authorises-itself");
    let install = report
        .verdicts
        .iter()
        .find(|v| v.change.starts_with("component lab/ax installed"))
        .unwrap();
    assert!(
        matches!(install.outcome, Outcome::Needs { .. }),
        "{}",
        report.to_text()
    );
}

#[test]
fn the_report_says_who_pushed_only_when_others_did() {
    let (_, alone) = run("opener-pushes-everything");
    assert!(
        alone
            .to_text()
            .contains("\nauthor: alice; approvals: none\n"),
        "{}",
        alone.to_text()
    );
    let json: serde_json::Value = serde_json::from_str(&alone.to_json()).unwrap();
    assert!(json.get("pushedBy").is_none(), "{json}");
    assert!(json.get("pushersUnknown").is_none(), "{json}");

    let (_, others) = run("outsider-pushes-onto-a-declaration");
    assert!(
        others
            .to_text()
            .contains("\nauthor: alice; pushed by: alice, mallory; approvals: none\n"),
        "{}",
        others.to_text()
    );
    let json: serde_json::Value = serde_json::from_str(&others.to_json()).unwrap();
    assert_eq!(json["pushedBy"], serde_json::json!(["alice", "mallory"]));

    let (_, unknown) = run("a-fork-s-pushes-are-unknown");
    assert!(
        unknown
            .to_text()
            .contains("\nauthor: alice; pushed by: not known; approvals: none\n"),
        "{}",
        unknown.to_text()
    );
    let json: serde_json::Value = serde_json::from_str(&unknown.to_json()).unwrap();
    assert_eq!(json["pushersUnknown"], true);
}

/// A charter gives another size to the models that come after it, and moves
/// the volume of no model that is placed: ops read nothing of volumes, on the
/// way up and on the way back.
#[test]
fn a_charter_that_gives_other_volumes_speaks_of_none() {
    for name in [
        "model-charter-gives-larger-volumes",
        "model-charter-gives-smaller-volumes-again",
    ] {
        let (_, report) = run(name);
        assert!(!report.to_json().contains("volume"), "{}", report.to_text());
    }
}

fn models_tree(name: &str) -> Snapshot {
    let root = common::fixtures().join("records/trees").join(name);
    Snapshot::from_dir(&root).unwrap().0
}

/// What the gate says of the change that starts with `change`, as if this
/// build served models: the reasons that someone is asked, or `refused: `
/// and why, or nothing.
fn asked(base: &Snapshot, head: &Snapshot, actor: &str, change: &str) -> Vec<String> {
    let revision = |snapshot| Revision {
        snapshot,
        errors: &[],
    };
    // Tenir's changes are its own alone, and a person's authorship meets no
    // need, so that each is asked.
    let pushers = [actor.to_owned()];
    let report = verdict_as_if_models_were_served(
        revision(base),
        revision(head),
        Request {
            actor,
            pushers: actor.ends_with("[bot]").then_some(&pushers),
            approvals: &[],
            rendered: true,
            now: tenir_record::values::Timestamp::parse(&judged_at()).unwrap(),
        },
        &Index::builtin().expect("the packs in packs/ load"),
    );
    let found = report
        .verdicts
        .iter()
        .find(|v| v.change.starts_with(change));
    match &found.expect("the change is judged").outcome {
        Outcome::Needs { from } => from.iter().map(|r| r.why.clone()).collect(),
        Outcome::Allowed { .. } => Vec::new(),
        Outcome::Refused { why } => vec![format!("refused: {why}")],
    }
}

fn proving(what: &str) -> String {
    format!(
        "proving {what} takes GPU time, and the charter gives growth no budget for it (allocations.growth.proofs), so ops approve what is proven: each version, more copies of one on trial, and other classes for it. Another try of the same asks nobody"
    )
}

/// The note of a retired model is Tenir's: it goes by itself, and a person who
/// writes one, edits one or drops one reads who does. A caller added to it
/// calls nothing, whoever adds it.
#[test]
fn the_note_of_a_retired_model_is_tenir_s() {
    use tenir_record::agent::Caller;
    let lab = Name::new("lab").unwrap();
    let mut noted = models_tree("models-accepted");
    let placed = models_tree("models-proving");
    let note = |record: &mut Snapshot| {
        let platform = record.platforms.get_mut(&lab).unwrap();
        let mut off = platform.clone();
        off.models.clear();
        let day = tenir_record::values::Date::parse("2026-11-20").unwrap();
        off.note_retired(platform, &day, None);
        *platform = off;
    };
    noted.platforms = placed.platforms.clone();
    note(&mut noted);
    let mut plain = noted.clone();
    plain
        .platforms
        .get_mut(&lab)
        .unwrap()
        .retired_models
        .clear();
    let mut more = noted.clone();
    let slot = &mut more.platforms.get_mut(&lab).unwrap().retired_models[0];
    slot.callers
        .push(Caller::parse("pod:elsewhere/batch").unwrap());

    let change = "note of the retired model growth/answers on lab";
    for (base, head) in [(&noted, &more), (&plain, &noted), (&noted, &plain)] {
        let told = asked(base, head, "avery", change);
        assert!(
            told[0].starts_with("refused: Tenir writes the note of a retired model"),
            "{told:?}"
        );
    }
    let faults = |base: &Snapshot, head: &Snapshot| -> Vec<String> {
        let errors = tenir_charter::placements(base, head).into_iter();
        errors
            .map(|e| format!("{}: {}", e.field, e.message))
            .collect()
    };
    assert_eq!(
        faults(&noted, &more),
        [
            "retiredModels[0]: changes the note of growth/answers, which was retired: it stays as Tenir wrote it until Tenir drops it"
        ]
    );
    assert_eq!(
        faults(&plain, &noted),
        [
            "retiredModels[0]: notes growth/answers as retired, and no such model was on the platform: Tenir writes the note as it takes a model off"
        ]
    );

    // Tenir drops it with its next change of a model, such as the one that
    // places the name again.
    assert_eq!(faults(&noted, &plain), Vec::<String>::new());
    assert_eq!(faults(&noted, &placed), Vec::<String>::new());
    let tenir = |change| asked(&noted, &placed, "tenir[bot]", change);
    assert_eq!(tenir(change), Vec::<String>::new());
    assert_eq!(
        tenir("workload growth/answers placed"),
        ["authority.team is ask"]
    );
}

/// So is the note of a caller that a model dropped: it is of one that the model
/// had, from the day on that it was dropped, and lets nobody else in.
#[test]
fn the_note_of_a_former_caller_is_tenir_s() {
    use tenir_record::agent::Caller;
    let lab = Name::new("lab").unwrap();
    let day = |text: &str| tenir_record::values::Date::parse(text).unwrap();
    let base = models_tree("models-serving");
    let of = |record: &mut Snapshot, change: &dyn Fn(&mut tenir_record::Platform)| {
        change(record.platforms.get_mut(&lab).unwrap());
    };
    let pod = |c: &Caller| matches!(c, Caller::Pod { .. });
    let mut noted = base.clone();
    of(&mut noted, &|platform| {
        let before = platform.clone();
        platform.models[0].callers.retain(|c| !pod(c));
        platform.note_retired(&before, &day("2026-11-20"), None);
        assert!(!platform.former_callers.is_empty());
    });
    let with = |change: &dyn Fn(&mut tenir_record::model::FormerCaller)| {
        let mut other = noted.clone();
        of(&mut other, &|p| change(&mut p.former_callers[0]));
        other
    };
    let stranger = with(&|f| f.caller = Caller::parse("pod:elsewhere/batch").unwrap());
    let moved = with(&|f| f.dropped = day("2026-11-21"));
    let to_come = with(&|f| f.dropped = day("2099-01-01"));
    let mut plain = noted.clone();
    of(&mut plain, &|p| p.former_callers.clear());

    let change = "note of pod:";
    for (base, head) in [(&base, &noted), (&noted, &moved), (&noted, &plain)] {
        let told = asked(base, head, "avery", change);
        assert!(
            told[0].starts_with("refused: Tenir writes the note of a caller"),
            "{told:?}"
        );
    }
    assert_eq!(
        asked(&base, &noted, "tenir[bot]", change),
        Vec::<String>::new()
    );
    let told = asked(&base, &to_come, "tenir[bot]", change);
    assert!(
        told[0].contains("was not dropped yet on the day"),
        "{told:?}"
    );

    let fault = |base: &Snapshot, head: &Snapshot| -> String {
        let errors = tenir_charter::placements(base, head).into_iter();
        let of_notes = errors.filter(|e| e.field.starts_with("formerCallers"));
        of_notes.map(|e| e.message).collect()
    };
    assert_eq!(fault(&base, &noted), "");
    assert_eq!(fault(&noted, &plain), "");
    for (base, head, says) in [
        (
            &base,
            &stranger,
            "pod:elsewhere/batch as a former caller of growth/answers, which it could not call",
        ),
        (
            &noted,
            &moved,
            "it stays as Tenir wrote it until Tenir drops it",
        ),
    ] {
        let fault = fault(base, head);
        assert!(fault.contains(says), "{fault}");
    }

    // Of a model that was retired, it keeps the day.
    let mut retired = base.clone();
    of(&mut retired, &|platform| {
        let before = platform.clone();
        platform.models.clear();
        platform.note_retired(&before, &day("2026-11-20"), None);
    });
    assert_eq!(fault(&retired, &noted), "");
    let fault = fault(&retired, &moved);
    assert!(
        fault.contains("on another day than growth/answers was retired on, 2026-11-20"),
        "{fault}"
    );
}

/// A build that serves no model refuses the note of one too.
#[test]
fn no_model_is_noted_before_models_are_served() {
    let mut record = models_tree("models-accepted");
    record.workloads.clear();
    assert!(tenir_charter::models::refusals(&record).is_empty());
    let retired = common::fixtures().join("records/platforms/valid/model-retired.yaml");
    let text = std::fs::read_to_string(retired).unwrap();
    let platform = tenir_record::from_yaml(&text).unwrap();
    record.platforms.insert(Name::new("lab").unwrap(), platform);
    let refused = tenir_charter::models::refusals(&record);
    assert_eq!(refused.len(), 1, "{refused:#?}");
    assert_eq!(refused[0].field, "retiredModels");
}

/// The approval of a proof that no budget pays for is asked beside the one
/// that the placement needs, and no setting of the authority table takes it
/// away.
#[test]
fn ops_approve_a_proof_without_a_budget_whatever_the_table_says() {
    let (lab, growth) = (Name::new("lab").unwrap(), Name::new("growth").unwrap());
    let placed = |team: Authority, budget: bool| -> Vec<String> {
        let mut base = models_tree("models-accepted");
        let charter = base.charters.get_mut(&lab).unwrap();
        charter.authority.insert(AuthorityClass::Team, team);
        if !budget {
            charter.allocations.get_mut(&growth).unwrap().proofs = None;
        }
        let mut head = base.clone();
        head.platforms = models_tree("models-proving").platforms;
        let change = "workload growth/answers placed on lab";
        asked(&base, &head, "tenir[bot]", change)
    };
    let ask = "authority.team is ask";
    let proving = proving("version 5e4673b0");
    let proving = proving.as_str();
    assert_eq!(placed(Authority::Ask, true), [ask]);
    assert_eq!(placed(Authority::Ask, false), [ask, proving]);
    assert_eq!(placed(Authority::Alone, true), Vec::<String>::new());
    assert_eq!(placed(Authority::Alone, false), [proving]);
    assert_eq!(
        placed(Authority::Never, false),
        ["refused: authority.team is never"]
    );
}

/// Without a budget, ops are asked for what a version on trial is proven
/// with each time that changes, and not for another try of the same.
#[test]
fn ops_approve_what_is_proven_and_not_each_try() {
    use tenir_record::model::PlacedModel;
    let (lab, growth) = (Name::new("lab").unwrap(), Name::new("growth").unwrap());
    let judged = |budget: bool, from: &dyn Fn(&mut PlacedModel), to: &dyn Fn(&mut PlacedModel)| {
        let mut base = models_tree("models-proving");
        if !budget {
            let charter = base.charters.get_mut(&lab).unwrap();
            charter.allocations.get_mut(&growth).unwrap().proofs = None;
        }
        let mut head = base.clone();
        from(&mut base.platforms.get_mut(&lab).unwrap().models[0]);
        to(&mut head.platforms.get_mut(&lab).unwrap().models[0]);
        asked(&base, &head, "tenir[bot]", "workload growth/answers")
    };
    let copies = |n: u32| move |m: &mut PlacedModel| m.versions[0].replicas = n;
    let fewer = |m: &mut PlacedModel| {
        m.classes.pop();
    };
    let nobody = Vec::<String>::new();
    assert_eq!(
        judged(false, &copies(1), &copies(2)),
        [proving("version 5e4673b0 with 2 copies")]
    );
    assert_eq!(judged(true, &copies(1), &copies(2)), nobody);
    assert_eq!(judged(false, &copies(2), &copies(1)), nobody);
    assert_eq!(
        judged(false, &|_| {}, &fewer),
        [proving("version 5e4673b0 for other classes")]
    );
    assert_eq!(judged(true, &|_| {}, &fewer), nobody);
    let a_caller = |m: &mut PlacedModel| {
        m.callers.pop();
    };
    assert_eq!(judged(false, &|_| {}, &a_caller), nobody);
    // Other settings under the id of the one on trial are refused, and are
    // no version that ops approved.
    let mirror = |m: &mut PlacedModel| {
        m.versions[0].source =
            tenir_record::values::ModelSource::parse("s3://acme-mirror/m-1453966002").unwrap();
    };
    assert_eq!(
        judged(false, &|_| {}, &mirror),
        [proving("version 5e4673b0")]
    );

    // The entry stays, and the changelog says that a second proof started.
    let mut base = models_tree("models-proving");
    let charter = base.charters.get_mut(&lab).unwrap();
    charter.allocations.get_mut(&growth).unwrap().proofs = None;
    let mut head = base.clone();
    let proof = include_str!(
        "../../../fixtures/gate/model-lets-its-callers-in/head/changelog/lab/prove-growth-answers-5e4673b0-1.yaml"
    )
    .replace("outcome: done\n", "");
    head.changelog.insert(
        (
            lab.clone(),
            tenir_record::Id::new("prove-growth-answers-5e4673b0-2").unwrap(),
        ),
        tenir_record::parse::from_yaml(&proof).unwrap(),
    );
    let change = "changelog lab/prove-growth-answers-5e4673b0-2 added";
    assert_eq!(asked(&base, &head, "tenir[bot]", change), nobody);
}

/// A version whose files are fetched first is approved when it comes. Its
/// proof then begins without another word, whatever the authority table and
/// the budget say, and a copy more is asked for as on any trial.
#[test]
fn ops_approve_a_version_that_is_fetched_once() {
    let (lab, growth) = (Name::new("lab").unwrap(), Name::new("growth").unwrap());
    let without = |name: &str| {
        let mut record = models_tree(name);
        let charter = record.charters.get_mut(&lab).unwrap();
        charter.allocations.get_mut(&growth).unwrap().proofs = None;
        let classes = [AuthorityClass::Team, AuthorityClass::WorkloadSameVersion];
        for class in classes {
            charter.authority.insert(class, Authority::Ask);
        }
        record
    };
    let base = without("models-with-volumes");
    let mut fetching = base.clone();
    fetching.platforms = models_tree("models-fetching").platforms;
    let placed = "workload growth/answers placed on lab";
    assert_eq!(
        asked(&base, &fetching, "tenir[bot]", placed),
        ["authority.team is ask", &proving("version 5e4673b0")]
    );
    let mut begun = fetching.clone();
    begun.platforms = models_tree("models-proving").platforms;
    let models = |record: &mut Snapshot| record.platforms.remove(&lab).unwrap().models;
    let size = models(&mut fetching.clone())[0].volume_size.clone();
    begun.platforms.get_mut(&lab).unwrap().models[0].volume_size = size;
    let begins = "model growth/answers has the files of its version 5e4673b0";
    assert_eq!(
        asked(&fetching, &begun, "tenir[bot]", begins),
        Vec::<String>::new()
    );
    let said = asked(&fetching, &begun, "avery", begins);
    assert!(
        said[0].starts_with("refused: Tenir writes platform.yaml"),
        "{said:#?}"
    );

    let mut more = fetching.clone();
    more.platforms.get_mut(&lab).unwrap().models[0].versions[0].replicas = 2;
    let replaced = "workload growth/answers replaced";
    assert_eq!(
        asked(&fetching, &more, "tenir[bot]", replaced),
        [
            "authority.workload-same-version is ask",
            &proving("version 5e4673b0 with 2 copies"),
        ]
    );
}

/// The record says which charter a model is held to only when there is one.
#[test]
fn a_charter_answers_for_the_models_only_when_it_is_the_only_one() {
    let lab = Name::new("lab").unwrap();
    let judged = |others: bool, tree: &str| {
        let mut base = models_tree(tree);
        if others {
            let mut other = base.charters[&lab].clone();
            other.cluster = Name::new("prod").unwrap();
            base.charters.insert(other.cluster.clone(), other);
        }
        let mut head = base.clone();
        head.charters.get_mut(&lab).unwrap().gpus.clear();
        asked(&base, &head, "avery", "charter lab changed")
    };
    let alone = judged(false, "models-accepted");
    assert!(
        alone[0].starts_with("refused: the change would break what the record accepts"),
        "{alone:#?}"
    );
    // With another, the gate cannot tell which of them the model is held to.
    let both = judged(true, "models-accepted");
    assert_eq!(both, ["only ops change the charter"]);
    // One that is placed is written from the charter of its cluster.
    let placed = judged(true, "models-serving");
    assert!(
        placed[0].contains("gpus no longer describes nvidia-h100-80gb, which its version 5e4673b0 runs on. Ops can keep what the charter says there"),
        "{placed:#?}"
    );
}

/// What the gate says of each change that main gained by these commits, each
/// by whom and with the files that it left: `refused: ` and why, `needs`, or
/// `allowed`, by the change.
fn on_main(commits: &[(&str, &[(&str, String)])]) -> BTreeMap<String, String> {
    let files = common::read_tree(&common::fixtures().join("records/trees/models-leaving"));
    let mut after = files.clone();
    let mut paths = Vec::new();
    for (_, changed) in commits {
        paths.push(changed.iter().map(|(path, _)| (*path).to_owned()).collect());
        let changed = changed.iter().cloned();
        after.extend(changed.map(|(path, text)| (path.to_owned(), text.into_bytes())));
    }
    let (base, head) = (Snapshot::from_files(files), Snapshot::from_files(after));
    assert!(base.1.is_empty() && head.1.is_empty(), "{:#?}", head.1);
    let by: Vec<[String; 1]> = commits.iter().map(|(by, _)| [(*by).to_owned()]).collect();
    let decisions = BTreeMap::new();
    let requests = by.iter().map(|by| Request {
        actor: &by[0],
        pushers: Some(by),
        approvals: &[],
        rendered: true,
        now: tenir_record::values::Timestamp::parse(&judged_at()).unwrap(),
    });
    let requests: Vec<Request<'_>> = requests.collect();
    let paths: Vec<BTreeSet<String>> = paths;
    let steps = requests.iter().zip(&paths).map(|(request, paths)| Step {
        request: *request,
        paths,
        decisions: &decisions,
    });
    let steps: Vec<Step<'_>> = steps.collect();
    let revision = |snapshot| Revision {
        snapshot,
        errors: &[],
    };
    let packs = Index::builtin().expect("the packs in packs/ load");
    let last = *requests.last().unwrap();
    // This build refuses every model, which is an error of the head and no
    // word about a change.
    let report = verdict_of_steps(revision(&base.0), revision(&head.0), last, &steps, &packs);
    let said = report.verdicts.into_iter().map(|v| {
        let outcome = match v.outcome {
            Outcome::Allowed { .. } => "allowed".to_owned(),
            Outcome::Needs { .. } => "needs".to_owned(),
            Outcome::Refused { why } => format!("refused: {why}"),
        };
        (v.change, outcome)
    });
    said.collect()
}

/// Main gains the way back and what somebody else brought before the keeper
/// looks once: each is judged for itself, in whichever order they came. What
/// the way back brings beside itself is held against it all the same, and it
/// carries nothing through that was refused.
#[test]
fn the_way_back_is_held_to_its_own_commit_on_main() {
    const TENIR: &str = "tenir[bot]";
    const FILE: &str = "workloads/growth/answers/workload.yaml";
    const PLATFORM: &str = "platform/lab/platform.yaml";
    const BACK: &str = "model growth/answers takes its callers back to its version 5e4673b0 on lab";
    let root = common::fixtures();
    let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap();
    let file = read(&format!("records/trees/models-leaving/{FILE}"));
    assert!(file.contains("goodput: 99%"));
    let theirs = [(FILE, file.replace("goodput: 99%", "goodput: 98%"))];
    let back = |case: &str| read(&format!("gate/{case}/head/{PLATFORM}"));
    let alone = [(PLATFORM, back("model-takes-its-callers-back"))];
    let moves = "model-takes-its-callers-back-and-moves-the-release";
    let refused = "refused: the change that takes the callers of a model back holds nothing but";

    for commits in [
        [("alice", &theirs[..]), (TENIR, &alone[..])],
        [(TENIR, &alone[..]), ("alice", &theirs[..])],
    ] {
        let said = on_main(&commits);
        assert_eq!(said.len(), 2, "{said:#?}");
        assert!(said.values().all(|said| said == "allowed"), "{said:#?}");
    }

    // It brings another release, or a change of the file, in its own commit.
    let with_file = [alone[0].clone(), theirs[0].clone()];
    for more in [&[(PLATFORM, back(moves))][..], &with_file[..]] {
        for commits in [
            &[("alice", &theirs[..]), (TENIR, more)][..],
            &[(TENIR, more), ("alice", &theirs[..])][..],
            &[(TENIR, more)][..],
        ] {
            let said = on_main(commits);
            // Where a person's commit is the last, main is refused in the words
            // for that person, who may not write the platform's file.
            let last_is_tenirs = commits.last().is_some_and(|(by, _)| *by == TENIR);
            let why = if last_is_tenirs { refused } else { "refused: " };
            assert!(said[BACK].starts_with(why), "{said:#?}");
        }
    }

    // Nobody lets in what mallory wrote, before the way back or after it.
    for commits in [
        [("mallory", &theirs[..]), (TENIR, &alone[..])],
        [(TENIR, &alone[..]), ("mallory", &theirs[..])],
    ] {
        let mut said = on_main(&commits);
        assert_eq!(said.remove(BACK).as_deref(), Some("allowed"), "{said:#?}");
        let theirs: Vec<&String> = said.values().collect();
        assert!(theirs.len() == 1 && theirs[0] != "allowed", "{said:#?}");
    }
}
