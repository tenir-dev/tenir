// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::path::Path;

use tenir_record::charter::Credential;
use tenir_record::service::ServicePhase::{Held, Leaving, Proving, Raised, Serving};
use tenir_record::values::AnswerTime;

use super::*;
use crate::change::changes as all_changes;

fn tree(name: &str) -> Snapshot {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/records/trees")
        .join(name);
    let (record, errors) = Snapshot::from_dir(&root).unwrap();
    assert!(errors.is_empty(), "{name}: {errors:#?}");
    record
}

fn lab() -> Name {
    Name::new("lab").unwrap()
}

fn checkout() -> WorkloadRef {
    WorkloadRef::parse("shop/checkout").unwrap()
}

fn entry(record: &mut Snapshot) -> &mut PlacedService {
    &mut record.platforms.get_mut(&lab()).unwrap().services[0]
}

fn charter(record: &mut Snapshot) -> &mut Charter {
    record.charters.get_mut(&lab()).unwrap()
}

fn file(record: &mut Snapshot) -> &mut Workload {
    &mut record.workloads.get_mut(&checkout()).unwrap().workload
}

fn faults(base: &Snapshot, head: &Snapshot) -> Vec<String> {
    placements(base, head)
        .into_iter()
        .map(|e| e.message)
        .collect()
}

fn misplaced_in(record: &Snapshot, w: &WorkloadRef) -> Option<String> {
    let charter = &record.charters[&lab()];
    misplaced(charter, record, record, w, &record.workloads[w], false)
}

/// The version that a file asks for is the one that a person would write from
/// it, credentials included, and its id is of its own settings.
#[test]
fn the_version_that_a_file_asks_for_is_the_placed_one() {
    let record = tree("services-proving");
    let dir = &record.workloads[&checkout()];
    let asked = version_asked(&record.charters[&lab()], &checkout(), dir).unwrap();
    assert_eq!(
        asked,
        record.platforms[&lab()].services[0].versions[0],
        "a first version comes as it is asked for"
    );
    assert!(asked.promise.pass.is_some() && asked.phase == Proving);

    let mut incomplete = dir.clone();
    incomplete.workload.allocation = None;
    let why = version_asked(&record.charters[&lab()], &checkout(), &incomplete).unwrap_err();
    assert!(why.contains("it lacks an allocation"), "{why}");
}

/// A step from one phase to another is refused unless a version makes it on its
/// way, whatever the proof says.
#[test]
fn a_version_goes_one_way() {
    let base = tree("services-beside");
    let refused = |from: [ServicePhase; 2], to: [ServicePhase; 2]| {
        let mut base = base.clone();
        let mut head = base.clone();
        for (record, phases) in [(&mut base, from), (&mut head, to)] {
            for (version, phase) in entry(record).versions.iter_mut().zip(phases) {
                version.phase = phase;
            }
        }
        let was = &base.platforms[&lab()].services[0];
        let entry = &head.platforms[&lab()].services[0];
        move_faults(Some(was), entry, |_| None)
    };
    for (from, to) in [
        ([Serving, Proving], [Serving, Raised]),
        ([Serving, Raised], [Held, Serving]),
    ] {
        assert_eq!(refused(from, to), Vec::<String>::new(), "{from:?} {to:?}");
    }
    for (from, to, why) in [
        ([Serving, Proving], [Held, Serving], "it is raised first"),
        (
            [Serving, Raised],
            [Serving, Proving],
            "from raised to proving",
        ),
        ([Serving, Proving], [Serving, Held], "from proving to held"),
        (
            [Serving, Raised],
            [Leaving, Serving],
            "from serving to leaving",
        ),
        (
            [Serving, Proving],
            [Serving, Leaving],
            "from proving to leaving",
        ),
        ([Held, Serving], [Raised, Serving], "from held to raised"),
        ([Held, Serving], [Serving, Leaving], "is not built yet"),
        ([Held, Serving], [Serving, Held], "is not built yet"),
        (
            [Serving, Leaving],
            [Serving, Raised],
            "from leaving to raised",
        ),
    ] {
        let said = refused(from, to);
        assert!(
            said.iter().any(|s| s.contains(why)),
            "{from:?} {to:?}: {said:#?}"
        );
    }
}

/// The proof that lets the callers in is this version's of this service, over
/// in this change, and each scenario passed at its last try.
#[test]
fn callers_come_in_on_this_change_s_own_proof() {
    let base = tree("services-proving");
    let mut head = base.clone();
    entry(&mut head).versions[0].phase = Serving;
    let version = head.platforms[&lab()].services[0].versions[0].clone();
    let check = promise_check(&version.promise);
    let step = |id: &str, result: &str| {
        format!(
            "  - id: {id}\n    summary: a try\n    startedAt: 2026-11-21T08:00:00Z\n    finishedAt: 2026-11-21T08:01:00Z\n    result: {result}\n    checks: [{{ name: {check}, result: {result}, at: 2026-11-21T08:01:00Z, evidence: 5 of 5 rounds }}]\n"
        )
    };
    let text = |service: &str, steps: &[String], outcome: &str| {
        format!(
            "kind: ChangelogEntry\nversion: v1alpha1\nsummary: Prove it\nreason: It runs a new version\nclass: workload-same-version\nundo: none\nrule: {{ field: authority.workload-same-version, authority: alone }}\nworkloads: [{service}]\nopenedAt: 2026-11-21T08:00:00Z\nsteps:\n{}{outcome}",
            steps.concat()
        )
    };
    let entry = |text: &str| -> ChangelogEntry {
        tenir_record::parse::from_yaml(text).unwrap_or_else(|e| panic!("{e:#?}\n{text}"))
    };
    let both = [step("browse", "passed"), step("pay", "passed")];
    let done = "outcome: done\n";
    let stem = proof_stem(&checkout(), &version.id);
    let with = |entries: &[(String, ChangelogEntry)]| {
        let mut head = head.clone();
        for (id, entry) in entries {
            let key = (lab(), Id::new(id.clone()).unwrap());
            head.changelog.insert(key, entry.clone());
        }
        head
    };
    let good = entry(&text("shop/checkout", &both, done));
    let first = format!("{stem}1");
    let proven = with(&[(first.clone(), good.clone())]);
    assert_eq!(faults(&base, &proven), Vec::<String>::new());

    // A scenario that failed, and passed when it ran again.
    let again = [
        step("browse", "failed"),
        step("pay", "passed"),
        step("browse", "passed"),
    ];
    let again = entry(&text("shop/checkout", &again, done));
    assert_eq!(
        faults(&base, &with(&[(first.clone(), again)])),
        Vec::<String>::new()
    );

    // One that is over on the main branch was for an earlier stay of the
    // version, and one that is open there ends in this change.
    let mut before = base.clone();
    let key = (lab(), Id::new(first.clone()).unwrap());
    before.changelog.insert(key.clone(), good.clone());
    let said = faults(&before, &proven);
    assert_eq!(said.len(), 1, "{said:#?}");
    assert!(
        said[0].contains("was recorded by an earlier change"),
        "{said:#?}"
    );
    before.changelog.get_mut(&key).unwrap().outcome = None;
    assert_eq!(faults(&before, &proven), Vec::<String>::new());

    let failed = entry(&text(
        "shop/checkout",
        &[step("browse", "passed"), step("pay", "failed")],
        "outcome: failed\n",
    ));
    for (entries, why) in [
        // The last proof decides, by its number and not by its letters.
        (
            vec![
                (format!("{stem}9"), good.clone()),
                (format!("{stem}10"), failed.clone()),
            ],
            "10 did not pass",
        ),
        (
            vec![(first.clone(), entry(&text("shop/checkout", &both, "")))],
            "is not over",
        ),
        // Another version's, a number that is none, and another service's.
        (
            vec![("prove-shop-checkout-736c1c0e-1".to_owned(), good.clone())],
            "with no proof of it",
        ),
        (
            vec![(format!("{stem}01"), good.clone())],
            "with no proof of it",
        ),
        (
            vec![(first.clone(), entry(&text("shop/cart", &both, done)))],
            "with no proof of it",
        ),
    ] {
        let said = faults(&base, &with(&entries));
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(said[0].contains(why), "expected …{why}… in {said:#?}");
    }
}

/// A version that is stopped has no copies to answer anybody.
#[test]
fn a_stopped_version_takes_no_calls() {
    let mut base = tree("services-draft");
    entry(&mut base).versions[0].stopped = true;
    let mut head = base.clone();
    entry(&mut head).versions[0].phase = Serving;
    let said = faults(&base, &head);
    assert_eq!(said.len(), 1, "{said:#?}");
    assert!(said[0].contains("which is stopped"), "{said:#?}");
}

/// A version that ends is stopped in one change and goes in the next. One that
/// serves is not stopped, and neither is it on its way to being held.
#[test]
fn only_a_version_that_serves_nobody_is_stopped() {
    for (record, at) in [
        ("services-proving", 0),
        ("services-beside", 1),
        ("services-raised", 1),
        ("services-held", 0),
    ] {
        let base = tree(record);
        let mut head = base.clone();
        entry(&mut head).versions[at].stopped = true;
        assert_eq!(faults(&base, &head), Vec::<String>::new(), "{record}");
        let change = &all_changes(&base, &head)[0];
        assert!(matches!(change, Change::ServiceNoted { .. }), "{change}");
        if entry(&mut head).versions.len() == 1 {
            continue;
        }
        let stopped = head.clone();
        entry(&mut head).versions.remove(at);
        assert_eq!(faults(&stopped, &head), Vec::<String>::new(), "{record}");
        let change = &all_changes(&stopped, &head)[0];
        assert!(
            matches!(change, Change::ServiceVersionEnded { .. }),
            "{change}"
        );
    }
    let raised = tree("services-raised");
    let mut head = raised.clone();
    let versions = &mut entry(&mut head).versions;
    (versions[0].phase, versions[0].stopped) = (Held, true);
    versions[1].phase = Serving;
    assert!(faults(&raised, &head)[0].contains("which serves its callers"));
}

/// What Tenir notes by itself asks nobody. Whatever else changes in the same
/// entry makes the whole change one that the charter answers for.
#[test]
fn a_note_carries_nothing_else() {
    type Edit = fn(&mut PlacedService);
    let base = tree("services-beside");
    let of = |edit: Edit| {
        let mut head = base.clone();
        edit(entry(&mut head));
        let said = all_changes(&base, &head);
        assert_eq!(said.len(), 1, "{said:#?}");
        said[0].clone()
    };
    let notes: [Edit; 7] = [
        |s| s.versions[0].at_most = 3,
        |s| s.versions[1].at_least = 1,
        |s| s.versions[0].restart = Some(1),
        |s| s.versions[1].stopped = true,
        |s| s.versions[1].anyway = true,
        |s| s.scaling = Some(tenir_record::service::Scaling::Fixed),
        |s| s.versions[1].phase = Held,
    ];
    for edit in notes {
        let change = of(edit);
        assert!(matches!(change, Change::ServiceNoted { .. }), "{change}");
    }
    let change = of(|s| s.versions[1].phase = Raised);
    assert!(matches!(change, Change::ServiceRaised { .. }), "{change}");
    let change = of(|s| drop(s.versions.pop()));
    assert!(
        matches!(change, Change::ServiceVersionEnded { .. }),
        "{change}"
    );
    let classed: [Edit; 9] = [
        |s| s.callers.clear(),
        |s| s.at_once = 7,
        |s| s.check_every = None,
        |s| s.versions[0].cpu = Quantity::parse("2").unwrap(),
        |s| s.versions[0].memory = Quantity::parse("2Gi").unwrap(),
        |s| s.versions[0].hosts.clear(),
        |s| s.versions[0].architectures = vec!["arm64".to_owned()],
        |s| s.versions[0].promise.answer_within = AnswerTime::parse("9s").unwrap(),
        // Beside a step of its own, too.
        |s| {
            s.versions[1].phase = Raised;
            s.versions[1].settings.clear();
        },
    ];
    for edit in classed {
        let change = of(edit);
        assert!(
            matches!(change, Change::WorkloadReplaced { .. }),
            "{change}"
        );
    }
}

/// A restart is counted up, and an id does not stand for other settings.
#[test]
fn a_version_keeps_what_it_is() {
    let mut base = tree("services");
    entry(&mut base).versions[0].restart = Some(2);
    let mut head = base.clone();
    entry(&mut head).versions[0].restart = Some(1);
    assert!(faults(&base, &head)[0].contains("only goes up"));

    let mut head = base.clone();
    entry(&mut head).versions[0].settings.clear();
    let said = faults(&base, &head);
    assert_eq!(said.len(), 1, "{said:#?}");
    assert!(
        said[0].starts_with(
            "changes the settings of version a49eb7ec of shop/checkout and keeps its id"
        ),
        "{said:#?}"
    );
}

/// A service that comes back while its last policies are there is placed anew.
#[test]
fn a_service_that_left_can_come_back() {
    let base = tree("services-leaving");
    let proving = tree("services-proving");
    let mut head = proving.clone();
    assert_eq!(faults(&base, &head), Vec::<String>::new());
    let placed = all_changes(&base, &head).into_iter().any(|c| {
        matches!(
            c,
            Change::WorkloadPlaced {
                new_team: false,
                ..
            }
        )
    });
    assert!(placed, "its namespace is there still");
    entry(&mut head).versions[0].phase = Serving;
    assert!(faults(&base, &head)[0].contains("a version comes as proving"));

    // On its way out nothing else changes, and nothing is placed leaving.
    let retired = tree("services-retired");
    let mut head = base.clone();
    entry(&mut head).callers.clear();
    assert!(faults(&retired, &head)[0].contains("changes its callers too"));
    let mut without = retired.clone();
    without.platforms.get_mut(&lab()).unwrap().services.clear();
    assert!(faults(&without, &base)[0].contains("it was not on the platform"));
}

/// Ops may approve a file beyond the share, and then what the files allow
/// together is what the team has.
#[test]
fn a_file_that_ops_approved_beyond_the_share_can_be_placed() {
    let mut base = tree("services-accepted");
    let shop = Name::new("shop").unwrap();
    let share = charter(&mut base).allocations.get_mut(&shop).unwrap();
    share.cpu = Quantity::parse("1").unwrap();
    let mut head = base.clone();
    let placed = tree("services-proving").platforms[&lab()].clone();
    head.platforms.insert(lab(), placed);
    assert_eq!(faults(&base, &head), Vec::<String>::new());

    // A second version beside it is beyond both.
    let base = head.clone();
    let asked = tree("services-asked");
    head.workloads = asked.workloads.clone();
    let mut new = version_asked(
        &base.charters[&lab()],
        &checkout(),
        &asked.workloads[&checkout()],
    )
    .unwrap();
    entry(&mut head).versions[0].phase = Serving;
    let mut base = base;
    entry(&mut base).versions[0].phase = Serving;
    base.workloads = head.workloads.clone();
    new.at_most = 4;
    entry(&mut head).versions.push(new);
    let said = faults(&base, &head);
    assert_eq!(said.len(), 1, "{said:#?}");
    assert!(
        said[0].contains("the charter gives shop 1000m CPU and 12288Mi"),
        "{said:#?}"
    );
}

/// Ops give a credential its variable, and two for one service each need their
/// own.
#[test]
fn a_copy_can_read_every_credential_it_is_given() {
    let mut record = tree("services");
    let credential = |env: &str| -> Credential {
        serde_saphyr::from_str(&format!("{{ host: api.stripe.com, env: {env} }}")).unwrap()
    };
    let name = Name::new("shop-mail").unwrap();
    let mut why = |env: &str| {
        let charter = charter(&mut record);
        charter.credentials.insert(name.clone(), credential(env));
        misplaced_in(&record, &checkout())
    };
    assert_eq!(why("MAIL_KEY"), None);
    let port = why("PORT").unwrap();
    assert!(port.contains("which Tenir sets from serve.port"), "{port}");
    let twice = why("STRIPE_KEY").unwrap();
    assert!(
        twice.contains("credentials shop-mail and shop-stripe")
            && twice.contains("come as the one variable STRIPE_KEY"),
        "{twice}"
    );
}

/// A service and a workload of another type do not take each other's name while
/// one of them runs.
#[test]
fn a_name_that_runs_as_another_type_is_taken() {
    let models = tree("models-proving");
    let w = WorkloadRef::parse("growth/answers").unwrap();
    let platform = &models.platforms[&lab()];
    let service = &tree("services").workloads[&checkout()].workload;
    let why = placed_as_another(Some(platform), &w, service).unwrap();
    assert!(
        why.starts_with("growth/answers is on lab as a model, and a model cannot become a service"),
        "{why}"
    );
    let model = &models.workloads[&w].workload;
    assert_eq!(placed_as_another(Some(platform), &w, model), None);

    // What a trial leaves on the platform goes by itself.
    let mut agents = tree("agents-placed");
    let platform = agents.platforms.values_mut().next().unwrap();
    let agent = platform.agents[0].workload.clone();
    assert!(placed_as_another(Some(platform), &agent, service).is_some());
    platform.agents[0].trial = Some(7);
    assert_eq!(placed_as_another(Some(platform), &agent, service), None);
}

/// Ordinary variables are no secrets, and a value never gets into a sentence.
#[test]
fn a_secret_is_told_by_its_name_alone() {
    let mut record = tree("services");
    let set = |record: &mut Snapshot, name: &str, value: &str| {
        let service = file(record).service.as_mut().unwrap();
        service.settings = BTreeMap::from([(name.to_owned(), value.to_owned())]);
        misplaced_in(record, &checkout())
    };
    for (name, value) in [
        ("LOG_LEVEL", "info"),
        ("GOMEMLIMIT", "400MiB"),
        ("CACHE_KEY_PREFIX", "checkout"),
        (
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "http://otel.observe.svc:4317",
        ),
        ("FEATURE_FLAGS", "new-basket,fast-pay"),
        ("TOKEN_LIFETIME", "15m"),
        ("AUTH_URL", "https://auth.shop.example/login"),
        ("CURRENCY", "EUR"),
        ("EMPTY", ""),
    ] {
        assert_eq!(set(&mut record, name, value), None, "{name}");
    }
    let value = ["Zx81", "kQ7vLm2TnR9wYb4H"].concat();
    let why = set(&mut record, "DB_PASSWORD", &value).unwrap();
    assert!(why.starts_with("settings.DB_PASSWORD looks like a secret"));
    assert!(!why.contains(&value), "{why}");

    // Wherever else the file or a scenario could hold one.
    let hidden = format!("/x?api_key={value}");
    let path = || tenir_record::agent::UrlPath::parse(&hidden).unwrap();
    let mut ready = tree("services");
    let service = file(&mut ready).service.as_mut().unwrap();
    service.serve.ready = Some(path());
    let mut sent = tree("services");
    let mut judged = sent.clone();
    let scenario = |record: &mut Snapshot, edit: &dyn Fn(&mut tenir_record::Scenario)| {
        let dir = record.workloads.get_mut(&checkout()).unwrap();
        edit(dir.scenarios.values_mut().next().unwrap());
    };
    scenario(&mut sent, &|s| s.request.as_mut().unwrap().path = path());
    scenario(&mut judged, &|s| {
        if let Some(Check::Answer(answer)) = &mut s.check {
            answer.body = Some(format!("api_key={value}"));
        }
    });
    for (record, part) in [
        (ready, "serve.ready looks"),
        (sent, "request.path in scenario browse looks"),
        (judged, "check.answer.body in scenario browse looks"),
    ] {
        let why = misplaced_in(&record, &checkout()).unwrap();
        assert!(why.starts_with(part) && !why.contains(&value), "{why}");
    }
}

/// The cluster takes no larger object than one of all that the scenarios send.
#[test]
fn scenarios_that_are_too_large_together_are_refused() {
    let mut record = tree("services");
    let dir = record.workloads.get_mut(&checkout()).unwrap();
    for scenario in dir.scenarios.values_mut() {
        scenario.request.as_mut().unwrap().body = Some("order ".repeat(10_000));
    }
    let why = misplaced_in(&record, &checkout()).unwrap();
    assert!(
        why.starts_with("its scenarios are 118 KiB together, and those of a service may have 100"),
        "{why}"
    );
}

/// What ops approved for a service counts for that service, and not for a
/// workload of another type that takes its name.
#[test]
fn asked_once_is_for_a_service_that_stays_one() {
    let base = tree("services-accepted");
    let known = |head: &Snapshot| {
        let known = Known::of(&base.charters[&lab()], &base, head, &checkout());
        known.has_host(&Host::parse("api.partners.example").unwrap())
    };
    assert!(known(&base));
    let mut head = base.clone();
    let task = WorkloadRef::parse("shop/stock-report").unwrap();
    let task = tree("services").workloads[&task].clone();
    head.workloads.insert(checkout(), task);
    assert!(!known(&head));
}

/// Of the team's other services, each counts for its file, or for its bounds
/// when they allow more. The service that a file is judged for counts by that
/// file, so that lowering it asks nobody.
#[test]
fn others_count_for_the_larger_of_file_and_bounds() {
    let record = tree("services-beside");
    let known = |w: &str| {
        let w = WorkloadRef::parse(w).unwrap();
        Known::of(&record.charters[&lab()], &record, &record, &w).beside
    };
    // Six at half a CPU and four at one, and the file allows six at one.
    assert_eq!(known("shop/cart").cpu, 1_000);
    assert_eq!(known("shop/checkout"), Amount::default());
    assert_eq!(known("growth/ads"), Amount::default());
    // One that was retired and still runs has no file to count.
    let record = tree("services-retired");
    let w = WorkloadRef::parse("shop/cart").unwrap();
    let known = Known::of(&record.charters[&lab()], &record, &record, &w);
    assert_eq!(known.beside.cpu, 3_000);
}
