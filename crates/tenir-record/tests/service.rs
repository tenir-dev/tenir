// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A service as a workload: its file is written as it is read, says what it
//! still lacks, and its entry in the platform file holds what was accepted.

mod common;

use std::collections::BTreeMap;

use tenir_record::agent::Caller;
use tenir_record::charter::{Charter, Sandbox, WorkloadType};
use tenir_record::platform::Platform;
use tenir_record::service::{
    PlacedScenario, PlacedService, ServiceCredential, ServiceVersion, floor, proof_problem,
    scenarios_size_problem,
};
use tenir_record::values::AnswerTime;
use tenir_record::workload::{AskFirst, PassRule};
use tenir_record::{Completeness, Name, Scenario, Snapshot, Workload, from_yaml};

fn text(path: &str) -> String {
    std::fs::read_to_string(common::fixtures_dir().join(path)).unwrap()
}

/// The checkout's file, with each `from` as its `to`.
fn checkout(changes: &[(&str, &str)]) -> Workload {
    let mut file = text("workloads/valid/service.yaml");
    for (from, to) in changes {
        assert!(file.contains(from), "{from:?} is not in the file");
        file = file.replace(from, to);
    }
    from_yaml(&file).unwrap_or_else(|e| panic!("{e:#?}\n{file}"))
}

fn placed(path: &str) -> Vec<PlacedService> {
    from_yaml::<Platform>(&text(path)).unwrap().services
}

#[test]
fn a_service_runs_its_team_s_code_with_no_sandbox_and_has_no_sessions_and_no_runs() {
    assert_eq!(WorkloadType::Service.as_str(), "service");
    assert_eq!(WorkloadType::Service.sandbox(), Sandbox::None);
    assert!(!WorkloadType::Service.has_sessions());
    assert!(!WorkloadType::Service.has_runs());
    // Nothing that reads an agent's `serve` can take it for one.
    let file = checkout(&[]);
    assert!(file.serve.is_none() && file.service.is_some());
}

/// Tenir writes back what the team wrote, in the team's own units, and no
/// field that a service does not have.
#[test]
fn a_service_is_written_as_its_team_wrote_it() {
    for name in ["service.yaml", "service-with-every-field.yaml"] {
        let team_s = text(&format!("workloads/valid/{name}"));
        let file: Workload = from_yaml(&team_s).unwrap();
        let written = serde_saphyr::to_string(&file).unwrap();
        assert_eq!(from_yaml::<Workload>(&written).unwrap(), file, "{written}");
        let mut written: serde_json::Value = serde_saphyr::from_str(&written).unwrap();
        let read: serde_json::Value = serde_saphyr::from_str(&team_s).unwrap();
        // What every type but a model writes though the file left it out.
        for (key, value) in read.as_object().unwrap() {
            assert_eq!(&written[key], value, "{name}: {key}");
            written.as_object_mut().unwrap().remove(key);
        }
        let rest: Vec<&String> = written.as_object().unwrap().keys().collect();
        let implied = ["askFirst", "reach", "whileOpen"];
        assert!(
            rest.iter().all(|key| implied.contains(&key.as_str())),
            "{name}: {rest:?}"
        );
    }
}

/// The time to answer keeps its units, and an agent's is what it was.
#[test]
fn answer_within_reads_thousandths_for_a_service_alone() {
    for (said, millis) in [
        ("300ms", 300),
        ("2s", 2_000),
        ("1m30s", 90_000),
        ("1s500ms", 1_500),
    ] {
        let file = checkout(&[("300ms", said)]);
        let serve = file.service.unwrap().serve;
        let within = serve.answer_within.unwrap();
        assert_eq!(
            (within.millis(), within.to_string().as_str()),
            (millis, said)
        );
    }
    let agent = text("workloads/valid/agent.yaml");
    let agent: Workload = from_yaml(&agent).unwrap();
    let within = agent.serve.unwrap().answer_within.unwrap();
    assert_eq!((within.seconds(), within.to_string().as_str()), (120, "2m"));
}

#[test]
fn a_service_says_what_it_lacks_until_nothing_is_missing() {
    let declared: Workload = from_yaml(&text("workloads/valid/service-declared.yaml")).unwrap();
    assert_eq!(declared.completeness(0), Completeness::Declared);
    assert_eq!(
        declared.missing(0),
        [
            "an image pinned by digest",
            "an allocation",
            "a ready path (serve.ready)",
            "how long an answer may take (serve.answerWithin)",
            "a caller (serve.callers)",
        ]
    );
    let serve = declared.service.unwrap().serve;
    assert_eq!(serve.port(), 8080);
    assert_eq!(serve.check_every().to_string(), "10m");
    let asked = [AskFirst::Image, AskFirst::Hosts, AskFirst::Callers];
    assert_eq!(declared.ask_first, asked);

    let file = checkout(&[]);
    assert_eq!(file.completeness(0), Completeness::Draft);
    assert_eq!(file.completeness(2), Completeness::Complete);
    let unruled = checkout(&[("pass: 4 of 5\n", "")]);
    assert_eq!(unruled.completeness(0), Completeness::Draft);
    assert_eq!(unruled.missing(2), ["a pass rule for the scenarios"]);
}

/// A namespace that ops let call a team's workloads may be named whole for a
/// service, and no other may.
#[test]
fn the_charter_lets_a_namespace_call() {
    let charter: Charter = from_yaml(&text("charters/valid/services.yaml")).unwrap();
    let shop = Name::new("shop").unwrap();
    for (caller, may) in [
        ("shop/cart", true),
        ("namespace:web", true),
        ("namespace:batch", false),
        ("growth/triage", false),
    ] {
        let read = Caller::parse(caller).unwrap();
        assert_eq!(read.to_string(), caller);
        assert_eq!(charter.lets_call(&shop, &read), may, "{caller}");
    }
    assert!(Caller::parse("namespace:web/frontend").is_err());
    assert!(Caller::parse("namespace:").is_err());
}

/// What is wrong with a record of the checkout's file and three scenarios,
/// under another name.
fn of(service: &str) -> Vec<String> {
    let (team, name) = service.split_once('/').unwrap();
    let mut files = BTreeMap::from([(
        format!("workloads/{service}/workload.yaml"),
        text("workloads/valid/service.yaml")
            .replace("team: shop\n", &format!("team: {team}\n"))
            .replace("checkEvery: 10m", "checkEvery: 15m")
            .replace("300ms", "299s")
            .into_bytes(),
    )]);
    for n in ["one", "two", "three"] {
        files.insert(
            format!("workloads/{team}/{name}/scenarios/{n}/scenario.yaml"),
            b"kind: Scenario\nversion: v1alpha1\ngoal: Answer\nrequest: { path: /x }\ncheck: { answer: { status: 200 } }\n".to_vec(),
        );
    }
    let (_, errors) = Snapshot::from_files(files);
    errors.iter().map(ToString::to_string).collect()
}

/// What only a service's place in the repository tells: its folder names what
/// runs in the cluster.
#[test]
fn a_service_s_folder_is_a_name_that_the_cluster_takes() {
    let none = Vec::<String>::new();
    assert_eq!(of("shop/checkout"), none);
    assert_eq!(of(&format!("shop/{}", "a".repeat(40))), none);
    assert_eq!(of(&format!("{}/checkout", "t".repeat(48))), none);
    for (name, why) in [
        (
            "a".repeat(41),
            "is 41 characters: a service's name has at most 40",
        ),
        ("2-checkout".to_owned(), "starts with a digit"),
        ("checkout-candidate".to_owned(), "ends in -candidate"),
    ] {
        let errors = of(&format!("shop/{name}"));
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert!(errors[0].contains(why), "{errors:#?}");
    }
}

/// A round is over before the next one starts, whatever its answers take.
#[test]
fn the_scenarios_of_the_checks_fit_between_two_of_them() {
    let every = |minutes: &str, answer: &str, during: &str| {
        let files = [("checkEvery: 10m", minutes), ("300ms", answer)]
            .iter()
            .fold(text("workloads/valid/service.yaml"), |file, (from, to)| {
                file.replace(from, to)
            });
        let mut record = BTreeMap::from([(
            "workloads/shop/checkout/workload.yaml".to_owned(),
            files.into_bytes(),
        )]);
        for (n, during) in [("one", ""), ("two", ""), ("three", during)] {
            record.insert(
                format!("workloads/shop/checkout/scenarios/{n}/scenario.yaml"),
                format!("kind: Scenario\nversion: v1alpha1\ngoal: Answer\n{during}request: {{ path: /x }}\ncheck: {{ answer: {{ status: 200 }} }}\n").into_bytes(),
            );
        }
        let (_, errors) = Snapshot::from_files(record);
        errors.iter().map(ToString::to_string).collect::<Vec<_>>()
    };
    let none = Vec::<String>::new();
    assert_eq!(every("checkEvery: 1m", "19s", ""), none);
    assert_eq!(
        every("checkEvery: 1m", "19001ms", ""),
        [
            "workloads/shop/checkout/workload.yaml: serve.checkEvery: the 3 scenarios that run, one after another, every 1m may take 1m1s, since each may take serve.answerWithin and a second: write checkEvery: 2m, make serve.answerWithin shorter, or keep a scenario to the proofs with during: proof"
        ]
    );
    // One that is kept to the proofs does not count.
    assert_eq!(every("checkEvery: 1m", "29s", "during: proof\n"), none);
    // Without `checkEvery` they run every 10 minutes.
    let unsaid = every("port: 8080", "4m", "");
    assert_eq!(unsaid.len(), 1, "{unsaid:#?}");
    assert!(
        unsaid[0].contains("every 10m may take 12m3s") && unsaid[0].contains("checkEvery: 15m"),
        "{unsaid:#?}"
    );
}

/// A proof runs every scenario for as many rounds as the pass rule looks back
/// over, and all of it fits in two hours.
#[test]
fn a_proof_is_over_in_two_hours() {
    let problem = |scenarios: usize, answer: &str, pass: &str| {
        let answer = AnswerTime::parse(answer).unwrap();
        proof_problem(scenarios, &answer, &PassRule::parse(pass).unwrap())
    };
    assert_eq!(problem(20, "5m", "1 of 1"), None);
    assert_eq!(
        problem(20, "5m", "1 of 2").unwrap(),
        "the proof of a version runs its 20 scenarios, one after another, 2 times and may take 3h20m40s, since each may take serve.answerWithin and a second, and it has 2h at most: write a pass rule of one round, make serve.answerWithin shorter, or take a scenario out"
    );
    // 400 requests of 18 seconds are two hours to the second.
    assert_eq!(problem(20, "17s", "18 of 20"), None);
    let why = problem(20, "18s", "18 of 20").unwrap();
    assert!(
        why.contains("20 times and may take 2h6m40s") && why.contains("of 18 rounds or fewer"),
        "{why}"
    );
    assert_eq!(problem(0, "5m", "18 of 20"), None);
    assert_eq!([1, 2, 6].map(floor), [1, 2, 2]);
}

/// What a check says of each scenario has to fit into one message.
#[test]
fn a_service_has_twenty_scenarios_at_most() {
    let with = |many: usize| {
        let mut record = BTreeMap::from([(
            "workloads/shop/checkout/workload.yaml".to_owned(),
            text("workloads/valid/service.yaml").into_bytes(),
        )]);
        for n in 0..many {
            record.insert(
                format!("workloads/shop/checkout/scenarios/s{n}/scenario.yaml"),
                b"kind: Scenario\nversion: v1alpha1\ngoal: Answer\nrequest: { path: /x }\ncheck: { answer: { status: 200 } }\n".to_vec(),
            );
        }
        let (_, errors) = Snapshot::from_files(record);
        errors.iter().map(ToString::to_string).collect::<Vec<_>>()
    };
    assert_eq!(with(20), Vec::<String>::new());
    let errors = with(21);
    assert_eq!(errors.len(), 1, "{errors:#?}");
    let why = "it has 21 scenarios, and a service has at most 20: keep those that say most about whether its callers are served, and take the others out";
    assert!(errors[0].contains(why), "{errors:#?}");

    // The same of what is placed.
    let platform = text("platforms/valid/services.yaml");
    let mut platform: serde_json::Value = serde_saphyr::from_str(&platform).unwrap();
    let scenarios = &mut platform["services"][0]["versions"][0]["promise"]["scenarios"];
    let one = scenarios
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone();
    *scenarios = (0..21).map(|n| (format!("s{n}"), one.clone())).collect();
    let errors = from_yaml::<Platform>(&platform.to_string()).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|e| e.field == "services[0].versions[0].promise.scenarios" && e.message == why),
        "{errors:#?}"
    );
}

/// All scenarios of a service go into one object on the cluster.
#[test]
fn the_scenarios_of_a_service_are_of_a_bounded_size() {
    let with = |bytes: usize| {
        let mut scenarios = version().promise.scenarios;
        for scenario in scenarios.values_mut() {
            scenario.request.body = Some("a".repeat(bytes));
        }
        scenarios_size_problem(&scenarios)
    };
    assert_eq!(scenarios_size_problem(&BTreeMap::new()), None);
    assert_eq!(with(50_000), None);
    assert_eq!(
        with(60_000).unwrap(),
        "its scenarios are 118 KiB together, and those of a service may have 100 KiB at most, which is what the cluster takes: make the bodies that they send shorter, first that of pay, or take a scenario out"
    );
}

/// A request alone may be an agent's or a service's. What only one of them
/// may say is told by the type it sits next to.
#[test]
fn a_scenario_of_a_service_is_one_request() {
    let scenario = |body: &str| -> Scenario {
        let head = "kind: Scenario\nversion: v1alpha1\ngoal: Answer\n";
        from_yaml(&format!("{head}{body}")).unwrap_or_else(|e| panic!("{e:#?}"))
    };
    let answer = "check: { answer: { status: 200 } }\n";
    let service = |body: &str| scenario(body).misfit(WorkloadType::Service);
    let agent = |body: &str| scenario(body).misfit(WorkloadType::Agent);

    let plain = format!("request: {{ path: /x }}\n{answer}");
    assert_eq!((service(&plain), agent(&plain)), (None, None));
    for (body, why) in [
        (format!("during: proof\n{plain}"), "take during out"),
        (
            format!(
                "request: {{ method: POST, path: /x, body: a, contentType: text/csv }}\n{answer}"
            ),
            "take contentType out",
        ),
    ] {
        assert_eq!(service(&body), None);
        assert!(agent(&body).unwrap().contains(why), "{body}");
    }
    for (body, why) in [
        (format!("runs: 3\n{plain}"), "take runs out"),
        (
            "steps:\n  - request: { path: /x }\n    check: { answer: { status: 200 } }\n"
                .to_owned(),
            "a service keeps nothing between requests",
        ),
        ("check: { exitCode: 0 }\n".to_owned(), "it judges a run"),
        (
            "messages: [{ role: user, content: Hello }]\ncheck: { output: hello }\n".to_owned(),
            "it asks a model",
        ),
    ] {
        assert!(service(&body).unwrap().contains(why), "{body}");
    }
    for kind in [WorkloadType::Task, WorkloadType::Model] {
        assert!(scenario(&plain).misfit(kind).is_some());
    }
}

fn version() -> ServiceVersion {
    let path = "platforms/valid/services-taking-over.yaml";
    placed(path)[0].versions[1].clone()
}

/// The ids are in the names of what runs, and the digest is on each check: a
/// build that computes others starts and proves every service again.
#[test]
fn the_id_of_a_version_and_the_digest_of_its_promise_never_change() {
    let version = version();
    assert_eq!(version.computed_id(), "736c1c0e");
    assert_eq!(version.promise.digest(), "8f2a637f");
    let mut least = version.clone();
    least.settings.clear();
    least.credentials.clear();
    least.promise.pass = None;
    least.promise.scenarios.clear();
    assert_eq!(least.computed_id(), "7442c956");
    assert_eq!(least.promise.digest(), "97aea5d5");
}

/// Changes one thing of a version.
type Edit = fn(&mut ServiceVersion);

#[test]
fn what_a_copy_runs_by_makes_another_version_and_nothing_else_does() {
    let first = version();
    let (id, digest) = (first.computed_id(), first.promise.digest());
    let other = |platform: &str| placed(platform)[0].versions[0].clone();
    let by: [Edit; 9] = [
        |v| v.port = 3000,
        |v| v.ready = tenir_record::agent::UrlPath::parse("/ready").unwrap(),
        |v| {
            v.settings
                .insert("DEBUG".into(), String::new())
                .map_or((), drop)
        },
        |v| v.settings.clear(),
        |v| v.credentials.clear(),
        |v| v.credentials[0].name = Name::new("shop-other").unwrap(),
        |v| v.credentials[0].env = "STRIPE_TOKEN".into(),
        |v| v.credentials[0].key = "live".into(),
        |v| {
            v.settings
                .insert("LOG_LEVEL".into(), "debug".into())
                .map_or((), drop)
        },
    ];
    let mut ids = vec![
        id.clone(),
        other("platforms/valid/services.yaml").computed_id(),
    ];
    for edit in by {
        let mut changed = first.clone();
        edit(&mut changed);
        assert_eq!(changed.promise.digest(), digest);
        ids.push(changed.computed_id());
    }
    let several = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), several, "each is a version of its own");

    let beside: [Edit; 5] = [
        |v| v.hosts.clear(),
        |v| v.architectures.clear(),
        |v| v.at_most = 9,
        |v| v.restart = Some(3),
        |v| v.anyway = true,
    ];
    for edit in beside {
        let mut same = first.clone();
        edit(&mut same);
        assert_eq!(
            (same.computed_id(), same.promise.digest()),
            (id.clone(), digest.clone())
        );
    }
}

/// The order in which the entry lists the credentials says nothing, and they
/// are hashed in the order of their names: `a` before `a-b`.
#[test]
fn the_credentials_are_hashed_in_the_order_of_their_names() {
    let with = |names: [&str; 2]| {
        let mut version = version();
        let first = version.credentials[0].clone();
        version.credentials = names
            .map(|name| ServiceCredential {
                name: Name::new(name).unwrap(),
                env: name.replace('-', "_").to_uppercase(),
                ..first.clone()
            })
            .into();
        version.computed_id()
    };
    assert_eq!(with(["a", "a-b"]), "fb09463f");
    assert_eq!(with(["a-b", "a"]), "fb09463f");
}

/// A setting with a line break is one line of what is hashed.
#[test]
fn no_setting_reads_as_two() {
    let with = |settings: &[(&str, &str)]| {
        let mut version = version();
        let settings = settings.iter();
        version.settings = settings.map(|(k, v)| ((*k).into(), (*v).into())).collect();
        version.computed_id()
    };
    assert_ne!(
        with(&[("A", "1\nsettings.B=2")]),
        with(&[("A", "1"), ("B", "2")])
    );
    assert_ne!(with(&[("A", "1\\n2")]), with(&[("A", "1\n2")]));
}

#[test]
fn all_that_a_round_is_judged_by_makes_another_promise() {
    let promise = version().promise;
    let written = serde_saphyr::to_string(&promise).unwrap();
    let digest = |text: &str| {
        serde_saphyr::from_str::<tenir_record::service::ServicePromise>(text)
            .unwrap_or_else(|e| panic!("{e}\n{text}"))
            .digest()
    };
    assert_eq!(digest(&written), promise.digest(), "{written}");
    let mut digests = vec![promise.digest()];
    for (from, to) in [
        ("answerWithin: 2s", "answerWithin: 3s"),
        ("9 of 10", "8 of 10"),
        ("browse:", "list:"),
        ("during: proof", "during: null"),
        ("method: POST", "method: PUT"),
        ("/pay", "/orders"),
        ("test-0001", "test-0002"),
        ("application/json", "text/plain"),
        ("status: 200", "status: 201"),
        ("paid", "done"),
    ] {
        let changed = written.replace(from, to);
        assert_ne!(changed, written, "{from} is not in\n{written}");
        digests.push(digest(&changed));
    }
    let several = digests.len();
    digests.sort();
    digests.dedup();
    assert_eq!(digests.len(), several, "each is a promise of its own");
    // The same time in another unit is the same promise.
    assert_eq!(
        digest(&written.replace("answerWithin: 2s", "answerWithin: 2000ms")),
        promise.digest()
    );
}

/// The whole record of a service that serves: its entry holds what its file
/// and its scenarios say.
#[test]
fn a_record_with_a_service_that_serves_reads() {
    let root = common::fixtures_dir().join("trees/services-serving");
    let (record, errors) = Snapshot::from_dir(&root).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let dir = record.workload("shop", "checkout").unwrap();
    assert_eq!(
        dir.workload.completeness(dir.scenarios.len()),
        Completeness::Complete
    );
    for (name, scenario) in &dir.scenarios {
        assert_eq!(scenario.misfit(WorkloadType::Service), None, "{name}");
    }
    let platform = record.platforms.values().next().unwrap();
    let [entry] = platform.services.as_slice() else {
        panic!("{:#?}", platform.services)
    };
    let [version] = entry.versions.as_slice() else {
        panic!("{:#?}", entry.versions)
    };
    let service = dir.workload.service.as_ref().unwrap();
    assert_eq!(entry.callers, service.serve.callers);
    assert_eq!(entry.check_every, service.serve.check_every);
    assert_eq!(Some(&version.image), dir.workload.image.as_ref());
    assert_eq!(version.port, service.serve.port());
    assert_eq!(version.settings, service.settings);
    assert_eq!(version.hosts, dir.workload.reach.hosts);
    let promise = &version.promise;
    assert_eq!(
        Some(&promise.answer_within),
        service.serve.answer_within.as_ref()
    );
    assert_eq!(promise.pass, dir.workload.pass);
    let accepted: BTreeMap<Name, PlacedScenario> = dir
        .scenarios
        .iter()
        .map(|(name, s)| (name.clone(), PlacedScenario::of(s).unwrap()))
        .collect();
    assert_eq!(promise.scenarios, accepted);
}

/// An entry is written as it is read, and a platform without a service says
/// nothing of them.
#[test]
fn an_entry_is_written_as_it_is_read() {
    for name in ["services", "services-taking-over", "services-leaving"] {
        let text = text(&format!("platforms/valid/{name}.yaml"));
        let platform: Platform = from_yaml(&text).unwrap();
        let written: serde_json::Value =
            serde_saphyr::from_str(&serde_saphyr::to_string(&platform).unwrap()).unwrap();
        let read: serde_json::Value = serde_saphyr::from_str(&text).unwrap();
        assert_eq!(written["services"], read["services"], "{name}");
    }
    let without: Platform = from_yaml(&text("platforms/valid/models.yaml")).unwrap();
    assert!(
        !serde_saphyr::to_string(&without)
            .unwrap()
            .contains("services")
    );
}
